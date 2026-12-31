//! Route-local inspection of two to four pinned candidates on the bounded worker.
use super::info_overlay::{Data, ExifFacts, HistogramReadout, InfoModel, InfoOverlay};
use super::*;
use crate::{
    view::{RenderRegion, View},
    worker::viewing::FileStamp,
};

const IDS: [u64; 4] = [u64::MAX - 3, u64::MAX - 4, u64::MAX - 5, u64::MAX - 6];
pub(super) fn is_comparison(id: u64) -> bool {
    IDS.contains(&id)
}
pub(super) fn view_action(id: &str) -> bool {
    id.starts_with("compare-pane-")
        || [
            "fit",
            "actual",
            "toggle-actual",
            "zoom-in",
            "zoom-out",
            "zoom-200",
            "zoom-300",
            "zoom-400",
            "pan-left",
            "pan-right",
            "pan-up",
            "pan-down",
        ]
        .contains(&id)
}
/// Destination first, source second; reversing never changes pane membership.
fn overlay_pair(left: usize, right: usize, reverse: bool) -> (usize, usize) {
    if reverse {
        (right, left)
    } else {
        (left, right)
    }
}

#[derive(Clone, PartialEq, Eq)]
struct SourceStamp {
    size: u64,
    modified: Option<std::time::SystemTime>,
}
impl SourceStamp {
    fn read(path: &std::path::Path) -> Option<Self> {
        let metadata = std::fs::metadata(path).ok()?;
        Some(Self {
            size: metadata.len(),
            modified: metadata.modified().ok(),
        })
    }
}
#[derive(Default)]
struct PaneState {
    path: Option<PathBuf>,
    source: Option<SourceStamp>,
    serial: u64,
    source_generation: u64,
    shown_generation: u64,
    opened_file: Option<FileStamp>,
    cancel: CancelToken,
    snapshot: Option<DocumentSnapshot>,
    viewing: Option<ViewingTab>,
    preview: Option<PreviewId>,
    expected: Option<FrameIdentity>,
    view: View,
    inspection: Inspection,
    initial_fit: bool,
    texture: Option<gdk::Texture>,
    whole_frame: Option<crate::canvas::DisplayFrame>,
    readout: Data<Rc<HistogramReadout>>,
    exif: Data<ExifFacts>,
    dimensions: Option<[u32; 2]>,
    region: Option<RenderRegion>,
    shown_view: View,
    showing_previous_choice: bool,
    opening: bool,
    pending: bool,
    published: u64,
    error: Option<String>,
}
impl PaneState {
    fn begin_source(&mut self, path: PathBuf) {
        self.source_generation += 1;
        self.path = Some(path);
        self.whole_frame = None;
        self.readout = Data::Idle;
        self.exif = Data::Idle;
    }

    fn restart_render(&mut self) {
        self.cancel.cancel();
        self.cancel = CancelToken::default();
        self.serial += 1;
    }

    fn finish_histogram(&mut self, generation: u64, result: Data<Rc<HistogramReadout>>) -> bool {
        if generation != self.source_generation {
            return false;
        }
        self.readout = result;
        true
    }

    fn finish_exif(&mut self, generation: u64, result: Data<ExifFacts>) -> bool {
        if generation != self.source_generation {
            return false;
        }
        self.exif = result;
        true
    }

    fn caption(&self) -> &'static str {
        match (
            self.path.is_some(),
            self.showing_previous_choice && self.texture.is_some(),
            self.error.is_some(),
            self.opening,
            self.pending,
        ) {
            (false, ..) => "Drop an image",
            (_, true, true, ..) => "Previous image · Open failed",
            (_, _, true, ..) => "Couldn’t open image",
            (_, true, ..) => "Previous image · Opening…",
            (_, _, _, true, _) => "Opening…",
            (_, _, _, _, true) => "Preview updating…",
            _ => "",
        }
    }

    fn display_view(&self) -> View {
        if self.showing_previous_choice {
            self.shown_view
        } else {
            self.view
        }
    }
    fn accepts_open(&self, ticket: u64) -> bool {
        self.opening && self.serial == ticket && self.cancel.check().is_ok()
    }
    fn accepts_frame(&self, identity: &FrameIdentity) -> bool {
        self.cancel.check().is_ok() && self.expected.as_ref() == Some(identity)
    }
}
pub(super) struct Pane {
    pub canvas: Canvas,
    root: gtk::Box,
    label: gtk::Label,
    heading: gtk::Box,
    caption: gtk::Label,
    info: InfoOverlay,
    facts: gtk::Label,
    state: RefCell<PaneState>,
    size: Cell<(i32, i32, i32)>,
    grid_size: Cell<(i32, i32, i32)>,
    pointer: Cell<[f64; 2]>,
}
#[derive(Clone, Copy, Debug, PartialEq)]
struct Inspection {
    center: [f64; 2],
    scale: f64,
    fitted: bool,
    actual: bool,
}
impl Default for Inspection {
    fn default() -> Self {
        Self {
            center: [0.5; 2],
            scale: 1.,
            fitted: false,
            actual: true,
        }
    }
}
#[derive(Clone, Copy)]
struct Geometry {
    image: [u32; 2],
    viewport: [f64; 2],
    gtk: i32,
}
impl Geometry {
    fn extent(self, scale: f64) -> [f64; 2] {
        self.image
            .map(|n| f64::from(n) * scale / f64::from(self.gtk.max(1)))
    }
    fn fit(self) -> f64 {
        (self.viewport[0] / f64::from(self.image[0]))
            .min(self.viewport[1] / f64::from(self.image[1]))
            .mul_add(f64::from(self.gtk.max(1)), 0.)
            .clamp(0.01, 64.)
    }
}
impl Inspection {
    fn fit(geometry: Geometry) -> Self {
        Self {
            center: [0.5; 2],
            scale: geometry.fit(),
            fitted: true,
            actual: false,
        }
    }

    fn view(self, geometry: Geometry, epoch: u64) -> View {
        let extent = geometry.extent(self.scale);
        View {
            zoom: self.scale,
            pan: std::array::from_fn(|i| (0.5 - self.center[i]) * extent[i]),
            fit: false,
            epoch,
        }
    }
    fn resized_view(self, geometry: Geometry, previous: View, scale_changed: bool) -> View {
        let mut view = self.view(geometry, previous.epoch);
        if view != previous || scale_changed {
            view.epoch += 1;
        }
        view
    }
    fn clamp(&mut self, geometry: Geometry) {
        let extent = geometry.extent(self.scale);
        for (i, edge) in extent.into_iter().enumerate() {
            if edge <= geometry.viewport[i] {
                self.center[i] = 0.5;
            } else {
                self.center[i] = self.center[i].clamp(
                    geometry.viewport[i] / (2. * edge),
                    1. - geometry.viewport[i] / (2. * edge),
                );
            }
        }
    }
    fn zoom(&mut self, factor: f64, anchor: [f64; 2], geometry: Geometry) {
        let before = geometry.extent(self.scale);
        self.fitted = false;
        self.actual = false;
        self.scale = (self.scale * factor).clamp(0.01, 64.);
        let after = geometry.extent(self.scale);
        for i in 0..2 {
            self.center[i] +=
                (anchor[i] - 0.5) * geometry.viewport[i] * (1. / before[i] - 1. / after[i]);
        }
        self.clamp(geometry);
    }
    fn pan(&mut self, delta: [f64; 2], geometry: Geometry) {
        for (center, delta) in self.center.iter_mut().zip(delta) {
            *center += delta;
        }
        self.clamp(geometry);
    }
}
fn shared_factor(scales: impl Iterator<Item = f64>, requested: f64) -> f64 {
    let (mut low, mut high) = (0f64, f64::INFINITY);
    for scale in scales {
        low = low.max(0.01 / scale);
        high = high.min(64. / scale);
    }
    requested.clamp(low, high)
}
// Once a secondary drag crosses the threshold, returning to its origin
// must not turn the release into a context click.
fn pending_pane_click(pending: bool, x: f64, y: f64, threshold: i32) -> bool {
    pending && x.abs().max(y.abs()) < f64::from(threshold)
}

struct Drag {
    last: [f64; 2],
    single: bool,
    base: [Inspection; 4],
}
impl Drag {
    fn advance(&mut self, offset: [f64; 2], single: bool, current: [Inspection; 4]) -> [f64; 2] {
        if self.single != single {
            self.single = single;
            self.base = current;
        }
        let delta = [offset[0] - self.last[0], offset[1] - self.last[1]];
        self.last = offset;
        delta
    }
}
fn pane_only(linked: bool, ctrl: bool, right: bool) -> bool {
    !linked || ctrl || right
}
#[derive(Clone, Copy)]
enum Change {
    Zoom(f64, [f64; 2]),
    Preset(f64),
    Pan([f64; 2]),
    Fit,
    Actual,
    Align,
}

pub(super) fn scrollable_row(row: &gtk::Box, name: &str) -> gtk::Box {
    let bar = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    bar.set_widget_name(name);
    let viewport = gtk::Viewport::builder()
        .child(row)
        .scroll_to_focus(true)
        .build();
    let scroll = gtk::ScrolledWindow::builder()
        .child(&viewport)
        .hexpand(true)
        .hscrollbar_policy(gtk::PolicyType::External)
        .vscrollbar_policy(gtk::PolicyType::Never)
        .build();
    if name == "viewer-zoom-controls" {
        scroll.set_propagate_natural_width(true);
    }
    let adjustment = scroll.hadjustment();
    let arrow = |forward| {
        let (name, label, icon) = if forward {
            ("forward", "Scroll actions forward", "go-next-symbolic")
        } else {
            ("back", "Scroll actions backward", "go-previous-symbolic")
        };
        let button = gtk::Button::from_icon_name(icon);
        button.set_widget_name(&format!(
            "{bar_name}-scroll-{name}",
            bar_name = bar.widget_name()
        ));
        set_deferred_tooltip(&button, label);
        button.update_property(&[gtk::accessible::Property::Label(label)]);
        button.set_focusable(false);
        button.set_visible(false);
        let adjustment = adjustment.clone();
        let row = row.downgrade();
        button.connect_clicked(move |button| {
            let Some(row) = row.upgrade() else { return };
            let right = forward != (button.direction() == gtk::TextDirection::Rtl);
            let start = adjustment.value();
            let page = adjustment.page_size();
            let mut next = if right { adjustment.upper() - page } else { 0. };
            let mut child = row.first_child();
            while let Some(widget) = child {
                child = widget.next_sibling();
                if !widget.is_visible() {
                    continue;
                }
                if let Some(bounds) = widget.compute_bounds(&row) {
                    let left = f64::from(bounds.x());
                    let end = left + f64::from(bounds.width());
                    if right && end > start + page {
                        next = next.min(end - page);
                    } else if !right && left < start {
                        next = next.max(left);
                    }
                }
            }
            adjustment.set_value(next);
        });
        button
    };
    let back = arrow(false);
    let forward = arrow(true);
    bar.append(&back);
    bar.append(&scroll);
    bar.append(&forward);
    let back = back.downgrade();
    let forward = forward.downgrade();
    let update_edges = move |adjustment: &gtk::Adjustment| {
        if let (Some(back), Some(forward)) = (back.upgrade(), forward.upgrade()) {
            let left = adjustment.value() > 0.5;
            let right = adjustment.value() + adjustment.page_size() < adjustment.upper() - 0.5;
            let rtl = back.direction() == gtk::TextDirection::Rtl;
            back.set_sensitive(if rtl { right } else { left });
            forward.set_sensitive(if rtl { left } else { right });
        }
    };
    adjustment.connect_value_changed(update_edges.clone());
    let row = row.downgrade();
    let bar_ref = bar.downgrade();
    let layout_pending = Rc::new(Cell::new(false));
    adjustment.connect_changed(move |adjustment| {
        update_edges(adjustment);
        if layout_pending.replace(true) {
            return;
        }
        let (bar, row, adjustment) = (bar_ref.clone(), row.clone(), adjustment.downgrade());
        let layout_pending = layout_pending.clone();
        glib::idle_add_local_once(move || {
            layout_pending.set(false);
            let (Some(bar), Some(row), Some(adjustment)) =
                (bar.upgrade(), row.upgrade(), adjustment.upgrade())
            else {
                return;
            };
            let (_, natural, _, _) = row.measure(gtk::Orientation::Horizontal, -1);
            if let (Some(back), Some(forward)) = (bar.first_child(), bar.last_child()) {
                let arrows: i32 = [&back, &forward]
                    .into_iter()
                    .filter(|arrow| arrow.is_visible())
                    .map(|arrow| arrow.measure(gtk::Orientation::Horizontal, -1).1)
                    .sum();
                let overflow =
                    row_overflows(adjustment.page_size(), adjustment.upper(), natural, arrows);
                for arrow in [back, forward] {
                    if arrow.is_visible() != overflow {
                        arrow.set_visible(overflow);
                    }
                }
            }
            let Some(focus) = row
                .root()
                .and_then(|root| root.focus())
                .filter(|focus| focus.is_mapped() && focus.is_ancestor(&row))
            else {
                return;
            };
            if let Some(bounds) = focus.compute_bounds(&row) {
                let left = f64::from(bounds.x());
                adjustment.clamp_page(left, left + f64::from(bounds.width()));
            }
        });
    });
    bar
}

fn row_overflows(page: f64, upper: f64, natural: i32, visible_chevrons: i32) -> bool {
    let full_page = page + f64::from(visible_chevrons);
    page > 0. && upper.max(f64::from(natural)) > full_page + 0.5
}

pub(super) fn action_spacer() -> gtk::Box {
    gtk::Box::builder().hexpand(true).build()
}

fn overlay_direction_icon(right_to_left: bool) -> gtk::DrawingArea {
    let icon = gtk::DrawingArea::builder()
        .content_width(28)
        .content_height(16)
        .valign(gtk::Align::Center)
        .build();
    icon.set_can_target(false);
    icon.set_draw_func(move |area, cr, width, height| {
        let color = area.color();
        let w = f64::from(width);
        let h = f64::from(height);
        let r = 2.0;
        let frame = |x: f64, y: f64, fw: f64, fh: f64| {
            cr.new_sub_path();
            cr.arc(x + fw - r, y + r, r, -std::f64::consts::FRAC_PI_2, 0.0);
            cr.arc(x + fw - r, y + fh - r, r, 0.0, std::f64::consts::FRAC_PI_2);
            cr.arc(
                x + r,
                y + fh - r,
                r,
                std::f64::consts::FRAC_PI_2,
                std::f64::consts::PI,
            );
            cr.arc(
                x + r,
                y + r,
                r,
                std::f64::consts::PI,
                1.5 * std::f64::consts::PI,
            );
            cr.close_path();
        };
        let fw = 10.5;
        let fh = (h - 4.0).max(8.0);
        let y = (h - fh) / 2.0;
        let lx = 1.5;
        let rx = (w - fw - 1.5).max(lx + fw + 2.0);
        let dest_x = if right_to_left { lx } else { rx };
        let src_x = if right_to_left { rx } else { lx };

        // Destination pane receives translucent fill to show active overlay target.
        frame(dest_x, y, fw, fh);
        cr.set_source_rgba(
            f64::from(color.red()),
            f64::from(color.green()),
            f64::from(color.blue()),
            f64::from(color.alpha()) * 0.28,
        );
        let _ = cr.fill_preserve();
        cr.set_source_rgba(
            f64::from(color.red()),
            f64::from(color.green()),
            f64::from(color.blue()),
            f64::from(color.alpha()) * 0.92,
        );
        cr.set_line_width(1.35);
        let _ = cr.stroke();

        // Source pane outline.
        frame(src_x, y, fw, fh);
        cr.set_source_rgba(
            f64::from(color.red()),
            f64::from(color.green()),
            f64::from(color.blue()),
            f64::from(color.alpha()) * 0.58,
        );
        cr.set_line_width(1.2);
        let _ = cr.stroke();

        // Bold directional arrow across the two frames.
        let cy = h / 2.0;
        let (x0, x1) = if right_to_left {
            (src_x + fw * 0.48, dest_x + fw * 0.48)
        } else {
            (src_x + fw * 0.52, dest_x + fw * 0.52)
        };
        let dir = if x1 > x0 { 1.0 } else { -1.0 };
        cr.set_source_rgba(
            f64::from(color.red()),
            f64::from(color.green()),
            f64::from(color.blue()),
            f64::from(color.alpha()),
        );
        cr.set_line_width(1.75);
        cr.set_line_cap(gtk::cairo::LineCap::Round);
        cr.set_line_join(gtk::cairo::LineJoin::Round);
        cr.move_to(x0, cy);
        cr.line_to(x1, cy);
        let _ = cr.stroke();

        cr.move_to(x1 - dir * 3.6, cy - 3.2);
        cr.line_to(x1, cy);
        cr.line_to(x1 - dir * 3.6, cy + 3.2);
        let _ = cr.stroke();
    });
    icon
}

fn overlay_button_content(right_to_left: bool, text: &str) -> gtk::Box {
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    content.set_halign(gtk::Align::Center);
    content.set_valign(gtk::Align::Center);
    content.append(&overlay_direction_icon(right_to_left));
    let label = gtk::Label::new(Some(text));
    label.add_css_class("comparison-overlay-label");
    content.append(&label);
    content
}

fn opacity_glyph() -> gtk::DrawingArea {
    let icon = gtk::DrawingArea::builder()
        .content_width(14)
        .content_height(14)
        .valign(gtk::Align::Center)
        .build();
    icon.set_can_target(false);
    icon.set_draw_func(|area, cr, width, height| {
        let color = area.color();
        let cx = f64::from(width) / 2.0;
        let cy = f64::from(height) / 2.0;
        let r = (cx.min(cy) - 1.5).max(3.0);
        cr.set_source_rgba(
            f64::from(color.red()),
            f64::from(color.green()),
            f64::from(color.blue()),
            f64::from(color.alpha()) * 0.9,
        );
        cr.set_line_width(1.3);
        cr.arc(cx, cy, r, 0.0, std::f64::consts::TAU);
        let _ = cr.stroke();
        // Half-filled semicircle suggesting opacity/alpha blending.
        cr.arc(
            cx,
            cy,
            r - 0.6,
            -std::f64::consts::FRAC_PI_2,
            std::f64::consts::FRAC_PI_2,
        );
        cr.close_path();
        let _ = cr.fill();
    });
    icon
}
pub(super) struct Comparison {
    readouts_scheduled: Cell<bool>,
    pub root: gtk::Box,
    pub panes: [Pane; 4],
    grid: gtk::Grid,
    pub topbar: gtk::Box,
    targets: gtk::Box,
    hud: gtk::Box,
    pub(super) linked: gtk::ToggleButton,
    pub names: gtk::ToggleButton,
    pub smoothing: gtk::ToggleButton,
    pub details: gtk::ToggleButton,
    pub histogram: gtk::ToggleButton,
    pub(super) percent: stepper::CenteredStepper,
    syncing: Cell<bool>,
    temporary_single: Cell<bool>,
    quick_overlay: Cell<bool>,
    quick_overlay_saved: Cell<Option<(bool, bool)>>,
    quick_overlay_release_source: RefCell<Option<glib::SourceId>>,
    pub(super) overlay: gtk::ToggleButton,
    pub(super) overlay_reverse: gtk::ToggleButton,
    overlay_divider: gtk::Separator,
    overlay_group: gtk::Box,
    opacity_menu: gtk::MenuButton,
    opacity_menu_label: gtk::Label,
    opacity: gtk::Scale,
    opacity_value: gtk::Label,
    pub count: Cell<usize>,
    pub entry_origin: Cell<&'static str>,
    pub(super) fullscreen: Cell<bool>,
    layout: Cell<(usize, bool, usize)>,
    drag: RefCell<Option<Drag>>,
    pub(super) active: Cell<usize>,
}
impl Comparison {
    fn overlay_active(&self) -> bool {
        self.overlay.is_active() || self.overlay_reverse.is_active()
    }

    pub(super) fn occupied(&self) -> usize {
        self.panes[..self.count.get()]
            .iter()
            .filter(|pane| pane.state.borrow().path.is_some())
            .count()
    }

    pub(super) fn rtl(&self) -> bool {
        self.grid.direction() == gtk::TextDirection::Rtl
    }

    pub(super) fn overlay_ready(&self) -> bool {
        self.panes[..2].iter().all(|pane| {
            let state = pane.state.borrow();
            state.path.is_some()
                && state.error.is_none()
                && !state.showing_previous_choice
                && !state.opening
                && !state.pending
                && state.texture.is_some()
        })
    }

    pub fn new() -> Self {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let tools = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        tools.append(&action_spacer());
        let linked = gtk::ToggleButton::with_label("Link views");
        linked.add_css_class("flat");
        linked.add_css_class("bar-toggle");
        linked.set_active(true);
        linked.set_widget_name("comparison-linked");
        linked.update_property(&[gtk::accessible::Property::Label("Link views")]);
        let help = "Link zoom and pan · hold Ctrl to operate on one image · View only; does not do pixel alignment";
        set_tooltip_if_changed(&linked, Some(help));
        linked.update_property(&[gtk::accessible::Property::Description(help)]);
        let targets = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        for slot in 1..=4 {
            let button = gtk::Button::with_label(&slot.to_string());
            button.set_widget_name(&format!("comparison-slot-{slot}"));
            set_deferred_tooltip(&button, &format!("Select image {slot}"));
            targets.append(&button);
        }
        let names = gtk::ToggleButton::with_label("Filenames");
        names.add_css_class("flat");
        names.add_css_class("bar-toggle");
        names.set_active(true);
        let details = gtk::ToggleButton::with_label("EXIF");
        details.add_css_class("flat");
        details.add_css_class("bar-toggle");
        set_deferred_tooltip(&details, "Show EXIF and image facts");
        let histogram = gtk::ToggleButton::with_label("Histogram");
        histogram.add_css_class("flat");
        histogram.add_css_class("bar-toggle");
        let smoothing = gtk::ToggleButton::with_label("Smoothing");
        smoothing.add_css_class("flat");
        smoothing.add_css_class("bar-toggle");
        set_deferred_tooltip(&smoothing, "Smooth preview interpolation");
        smoothing.set_active(true);

        // Centered comparison tools: R→L (left) | L→R (right) + compact Opacity menu + Link views.
        let overlay = gtk::ToggleButton::new();
        overlay.set_child(Some(&overlay_button_content(true, "R → L")));
        overlay.add_css_class("comparison-overlay-btn");
        overlay.set_widget_name("comparison-overlay-right");
        set_deferred_tooltip(&overlay,
            "Overlay right image onto left pane (hold Ctrl+Tab for quick check); no pixel alignment",
        );
        overlay.update_property(&[gtk::accessible::Property::Label("Right over left")]);

        let overlay_reverse = gtk::ToggleButton::new();
        overlay_reverse.set_child(Some(&overlay_button_content(false, "L → R")));
        overlay_reverse.add_css_class("comparison-overlay-btn");
        overlay_reverse.set_widget_name("comparison-overlay-left");
        set_deferred_tooltip(
            &overlay_reverse,
            "Overlay left image onto right pane; no pixel alignment",
        );
        overlay_reverse.update_property(&[gtk::accessible::Property::Label("Left over right")]);

        let directions = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        directions.add_css_class("linked");
        directions.add_css_class("comparison-overlay-directions");
        // R→L on the left, L→R on the right.
        directions.append(&overlay);
        directions.append(&overlay_reverse);

        let opacity = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0., 100., 1.);
        opacity.set_widget_name("comparison-overlay-opacity");
        opacity.set_width_request(164);
        opacity.set_value(100.);
        opacity.set_draw_value(false);
        opacity.set_sensitive(false);
        opacity.update_property(&[
            gtk::accessible::Property::Label("Overlay Opacity"),
            gtk::accessible::Property::ValueText("100%"),
        ]);
        for widget in instruments::widgets(opacity.upcast_ref()) {
            let controllers = widget.observe_controllers();
            for index in 0..controllers.n_items() {
                if let Some(wheel) = controllers
                    .item(index)
                    .and_downcast::<gtk::EventControllerScroll>()
                {
                    wheel.set_propagation_phase(gtk::PropagationPhase::None);
                }
            }
        }
        let opacity_value = gtk::Label::new(Some("100%"));
        opacity_value.set_widget_name("comparison-overlay-opacity-value");
        opacity_value.set_width_chars(4);
        opacity_value.set_xalign(1.);

        let opacity_popover_body = gtk::Box::new(gtk::Orientation::Vertical, 8);
        opacity_popover_body.add_css_class("comparison-opacity-popover");
        let opacity_header = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let opacity_title = gtk::Label::new(Some("Overlay Opacity"));
        opacity_title.add_css_class("heading");
        opacity_title.set_hexpand(true);
        opacity_title.set_xalign(0.);
        opacity_header.append(&opacity_title);
        opacity_header.append(&opacity_value);
        opacity_popover_body.append(&opacity_header);
        opacity_popover_body.append(&opacity);
        let presets = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        presets.set_homogeneous(true);
        for pct in [25, 50, 75, 100] {
            let btn = gtk::Button::with_label(&format!("{pct}%"));
            btn.add_css_class("flat");
            btn.add_css_class("comparison-opacity-preset");
            let scale_weak = opacity.downgrade();
            btn.connect_clicked(move |_| {
                if let Some(scale) = scale_weak.upgrade() {
                    scale.set_value(f64::from(pct));
                }
            });
            presets.append(&btn);
        }
        opacity_popover_body.append(&presets);
        let opacity_popover = gtk::Popover::builder().child(&opacity_popover_body).build();
        opacity_popover.set_widget_name("comparison-overlay-opacity-popover");

        let opacity_menu_content = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        opacity_menu_content.set_valign(gtk::Align::Center);
        opacity_menu_content.append(&opacity_glyph());
        let opacity_menu_label = gtk::Label::new(Some("100%"));
        opacity_menu_label.set_widget_name("comparison-overlay-opacity-button-label");
        opacity_menu_label.add_css_class("numeric");
        opacity_menu_content.append(&opacity_menu_label);
        opacity_menu_content.append(&gtk::Image::from_icon_name("pan-down-symbolic"));

        let opacity_menu = gtk::MenuButton::builder()
            .child(&opacity_menu_content)
            .popover(&opacity_popover)
            .sensitive(false)
            .build();
        set_deferred_tooltip(&opacity_menu, "Overlay opacity");
        opacity_menu.set_widget_name("comparison-overlay-opacity-menu");
        opacity_menu.add_css_class("flat");
        opacity_menu.add_css_class("comparison-opacity-menu");
        opacity_menu.update_property(&[gtk::accessible::Property::Label("Overlay opacity")]);

        let overlay_group = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        overlay_group.set_widget_name("comparison-overlay-group");
        overlay_group.append(&directions);
        overlay_group.append(&opacity_menu);

        let overlay_divider = gtk::Separator::new(gtk::Orientation::Vertical);
        let center_tools = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        center_tools.set_widget_name("comparison-tools-center");
        center_tools.append(&overlay_group);
        center_tools.append(&overlay_divider);
        center_tools.append(&linked);
        names.set_widget_name("comparison-filenames");
        histogram.set_widget_name("comparison-histogram");
        details.set_widget_name("comparison-exif");
        smoothing.set_widget_name("comparison-smoothing");
        let settings = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        settings.set_widget_name("comparison-settings");
        settings.append(&center_tools);
        let topbar = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        topbar.set_widget_name("comparison-tools-scroller");
        topbar.append(&settings);
        let _ = tools;
        let grid = gtk::Grid::builder()
            .column_homogeneous(true)
            .row_homogeneous(true)
            .column_spacing(12)
            .row_spacing(12)
            .hexpand(true)
            .vexpand(true)
            .build();
        for side in ["start", "end", "top", "bottom"] {
            grid.set_property(&format!("margin-{side}"), 12i32);
        }
        let panes = std::array::from_fn(|side| {
            let pane = gtk::Box::new(gtk::Orientation::Vertical, 0);
            pane.set_hexpand(true);
            pane.set_vexpand(true);
            pane.add_css_class("comparison-pane");
            let label = gtk::Label::new(None);
            label.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
            label.set_width_chars(1);
            label.set_max_width_chars(36);
            label.set_xalign(0.);
            label.add_css_class("comparison-label");
            let heading = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            heading.add_css_class("comparison-heading");
            heading.set_widget_name(&format!("comparison-pane-{}-heading", side + 1));
            let letter = gtk::Label::new(Some(["A", "B", "C", "D"][side]));
            letter.set_widget_name(&format!("comparison-pane-{}-letter", side + 1));
            letter.add_css_class("comparison-letter-badge");
            heading.append(&letter);
            label.set_hexpand(true);
            heading.append(&label);
            pane.append(&heading);
            let canvas = Canvas::default();
            canvas.set_widget_name(
                [
                    "comparison-a",
                    "comparison-b",
                    "comparison-c",
                    "comparison-d",
                ][side],
            );
            canvas.set_focusable(true);
            canvas.set_hexpand(true);
            canvas.set_vexpand(true);
            let host = gtk::Overlay::new();
            host.set_child(Some(&canvas));
            let caption = gtk::Label::new(None);
            caption.add_css_class("info-card");
            caption.set_widget_name("comparison-pane-state");
            caption.set_can_target(false);
            caption.set_halign(gtk::Align::Start);
            caption.set_valign(gtk::Align::End);
            caption.set_ellipsize(gtk::pango::EllipsizeMode::End);
            caption.set_margin_start(8);
            caption.set_margin_end(8);
            caption.set_margin_bottom(8);
            host.add_overlay(&caption);
            host.set_clip_overlay(&caption, true);
            let info = InfoOverlay::mount(&host);
            pane.append(&host);
            let facts = gtk::Label::new(None);
            facts.set_widget_name(&format!("comparison-pane-{}-facts", side + 1));
            facts.add_css_class("comparison-facts");
            facts.add_css_class("numeric");
            facts.set_halign(gtk::Align::End);
            facts.set_ellipsize(gtk::pango::EllipsizeMode::End);
            heading.append(&facts);
            grid.attach(&pane, side as i32, 0, 1, 1);
            Pane {
                root: pane,
                canvas,
                label,
                heading,
                caption,
                info,
                facts,
                state: RefCell::new(PaneState::default()),
                size: Cell::new((0, 0, 0)),
                grid_size: Cell::new((0, 0, 0)),
                pointer: Cell::new([0.5; 2]),
            }
        });
        let stage = gtk::Box::new(gtk::Orientation::Vertical, 0);
        stage.append(&grid);
        let overlay_host = gtk::Overlay::new();
        overlay_host.set_vexpand(true);
        overlay_host.set_child(Some(&stage));
        root.append(&overlay_host);
        let shelf = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        shelf.set_widget_name("comparison-zoom-bar");
        shelf.add_css_class("comparison-hud");
        shelf.set_halign(gtk::Align::Center);
        shelf.append(&targets);
        let percent = stepper::CenteredStepper::with_suffix(1., 6400., 1., "%");
        percent.set_digits(0);
        percent.set_width_chars(4);
        percent.set_widget_name("comparison-percent");
        percent.set_value(100.);
        percent.set_accessible_label("Active image zoom percent");
        percent.dec_button().set_widget_name("comparison-out");
        percent.inc_button().set_widget_name("comparison-in");
        shelf.append(percent.root());
        shelf.append(&gtk::Separator::new(gtk::Orientation::Vertical));
        for (name, text) in [
            ("fit", "Fit"),
            ("actual", "100%"),
            ("fullscreen", "Fullscreen"),
        ] {
            let b = gtk::Button::with_label(text);
            b.set_widget_name(&format!("comparison-{name}"));
            set_deferred_tooltip(&b, text);
            b.update_property(&[gtk::accessible::Property::Label(text)]);
            if name == "fullscreen" {
                b.set_icon_name("view-fullscreen-symbolic");
            }
            shelf.append(&b);
        }
        root.append(&shelf);
        Self {
            readouts_scheduled: Cell::new(false),
            root,
            panes,
            grid,
            topbar,
            targets,
            hud: shelf,
            linked,
            names,
            smoothing,
            details,
            histogram,
            percent,
            syncing: Cell::new(false),
            temporary_single: Cell::new(false),
            quick_overlay: Cell::new(false),
            quick_overlay_saved: Cell::new(None),
            quick_overlay_release_source: RefCell::new(None),
            overlay,
            overlay_reverse,
            overlay_divider,
            overlay_group,
            opacity_menu,
            opacity_menu_label,
            opacity,
            opacity_value,
            count: Cell::new(2),
            entry_origin: Cell::new("browser"),
            fullscreen: Cell::new(false),
            layout: Cell::new((0, false, 0)),
            drag: RefCell::new(None),
            active: Cell::new(0),
        }
    }
}
impl Workspace {
    pub(super) fn connect_comparison(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        let last = Cell::new(None);
        observe_layout(&self.window, move |_| {
            let Some(ui) = weak
                .upgrade()
                .filter(|ui| ui.is_compare() && !ui.closed.get())
            else {
                last.set(None);
                return;
            };
            let layout = ui.comparison.panes.each_ref().map(|pane| {
                (
                    pane.canvas.is_mapped(),
                    pane.canvas.width(),
                    pane.canvas.height(),
                    pane.canvas.scale_factor(),
                )
            });
            if last.replace(Some(layout)) != Some(layout) {
                ui.layout_comparison();
            }
        });
        for (side, pane) in self.comparison.panes.iter().enumerate() {
            let focus = gtk::EventControllerFocus::new();
            let weak = Rc::downgrade(self);
            focus.connect_enter(move |_| {
                if let Some(ui) = weak.upgrade() {
                    ui.comparison.active.set(side);
                    ui.sync_comparison();
                }
            });
            let weak = Rc::downgrade(self);
            focus.connect_leave(move |_| {
                if let Some(ui) = weak.upgrade() {
                    ui.comparison_reset_interaction();
                }
            });
            pane.canvas.add_controller(focus);
            let header = gtk::GestureClick::new();
            let weak = Rc::downgrade(self);
            header.connect_pressed(move |_, _, _, _| {
                if let Some(ui) = weak.upgrade() {
                    ui.comparison.panes[side].canvas.grab_focus();
                }
            });
            pane.heading.add_controller(header);
            let motion = gtk::EventControllerMotion::new();
            let weak = Rc::downgrade(self);
            motion.connect_motion(move |_, x, y| {
                if let Some(ui) = weak.upgrade() {
                    let c = &ui.comparison.panes[side];
                    c.pointer.set([
                        x / f64::from(c.canvas.width().max(1)),
                        y / f64::from(c.canvas.height().max(1)),
                    ]);
                }
            });
            pane.canvas.add_controller(motion);
            let click = gtk::GestureClick::new();
            click.set_button(1);
            let double_click = Rc::new(Cell::new(false));
            let pressed = double_click.clone();
            click.connect_pressed(move |_, count, _, _| pressed.set(count == 2));
            let stopped = double_click.clone();
            click.connect_stopped(move |_| stopped.set(false));
            let cancelled = double_click.clone();
            click.connect_cancel(move |_, _| cancelled.set(false));
            let weak = Rc::downgrade(self);
            click.connect_released(move |gesture, presses, _, _| {
                if double_click.replace(false) && presses == 2 {
                    if let Some(ui) = weak.upgrade() {
                        let pane = &ui.comparison.panes[side];
                        let state = pane.state.borrow();
                        let occupied = state.path.is_some()
                            && state.texture.is_some()
                            && state.error.is_none()
                            && !state.showing_previous_choice;
                        drop(state);
                        if !pane.canvas.is_mapped() || !occupied {
                            return;
                        }
                        ui.comparison.active.set(side);
                        pane.canvas.grab_focus();
                        gesture.reset();
                        ui.comparison_fullscreen(!ui.comparison.fullscreen.get());
                    }
                }
            });
            pane.canvas.add_controller(click.clone());
            let drag = gtk::GestureDrag::new();
            drag.set_button(0);
            let pending = Rc::new(Cell::new(None));
            let begin = pending.clone();
            let cancel = pending.clone();
            pane.canvas.connect_unmap(move |_| cancel.set(None));
            let cancel = pending.clone();
            self.window.connect_is_active_notify(move |window| {
                if !window.is_active() {
                    cancel.set(None);
                }
            });
            let weak = Rc::downgrade(self);
            drag.connect_drag_begin(move |g, x, y| {
                if let Some(ui) = weak.upgrade() {
                    begin.set((g.current_button() == 3).then_some((x, y)));
                    if ![1, 3].contains(&g.current_button()) {
                        g.set_state(gtk::EventSequenceState::Denied);
                        return;
                    }
                    if begin.get().is_none() {
                        ui.comparison.active.set(side);
                        ui.comparison.panes[side].canvas.grab_focus();
                    }
                    if begin.get().is_none()
                        && !ui.comparison_geometry(side).is_some_and(|geometry| {
                            ui.comparison.panes[side].state.borrow().view.can_pan(
                                geometry.image,
                                geometry.viewport,
                                geometry.gtk,
                            )
                        })
                    {
                        g.set_state(gtk::EventSequenceState::Denied);
                        return;
                    }
                    let ctrl = g
                        .current_event_state()
                        .contains(gdk::ModifierType::CONTROL_MASK);
                    let single = pane_only(
                        ui.comparison.linked.is_active(),
                        ctrl,
                        g.current_button() == 3,
                    );
                    ui.comparison.drag.replace(Some(Drag {
                        last: [0.; 2],
                        single,
                        base: ui
                            .comparison
                            .panes
                            .each_ref()
                            .map(|p| p.state.borrow().inspection),
                    }));
                    ui.comparison_control_modifier(ctrl);
                }
            });
            let weak = Rc::downgrade(self);
            let click_for_drag = click.downgrade();
            let motion = pending.clone();
            drag.connect_drag_update(move |g, x, y| {
                if let Some(ui) = weak.upgrade() {
                    let canvas = &ui.comparison.panes[side].canvas;
                    if pending_pane_click(
                        motion.get().is_some(),
                        x,
                        y,
                        canvas.settings().gtk_dnd_drag_threshold(),
                    ) {
                        return;
                    }
                    motion.set(None);
                    if canvas.drag_check_threshold(0, 0, x as i32, y as i32) {
                        if let Some(click) = click_for_drag.upgrade() {
                            click.reset();
                        }
                    }
                    let single = pane_only(
                        ui.comparison.linked.is_active(),
                        g.current_event_state()
                            .contains(gdk::ModifierType::CONTROL_MASK),
                        g.current_button() == 3,
                    );
                    let delta = {
                        let mut gesture = ui.comparison.drag.borrow_mut();
                        let Some(d) = gesture.as_mut() else { return };
                        d.advance(
                            [x, y],
                            single,
                            ui.comparison
                                .panes
                                .each_ref()
                                .map(|p| p.state.borrow().inspection),
                        )
                    };
                    ui.comparison_change(side, Change::Pan(delta), single);
                }
            });
            let weak = Rc::downgrade(self);
            let release = pending.clone();
            drag.connect_drag_end(move |gesture, x, y| {
                if let Some(ui) = weak.upgrade() {
                    let start = release
                        .take()
                        .filter(|_| ui.comparison.drag.borrow().is_some());
                    ui.comparison_reset_drag();
                    if let Some((sx, sy)) = start {
                        let canvas = &ui.comparison.panes[side].canvas;
                        if pending_pane_click(
                            true,
                            x,
                            y,
                            canvas.settings().gtk_dnd_drag_threshold(),
                        ) {
                            if context_menu::secondary_release(gesture)
                                && canvas.is_mapped()
                                && canvas.contains(sx + x, sy + y)
                                && ui.window.is_active()
                            {
                                ui.show_pane_menu(side, Some((sx + x, sy + y)));
                            }
                        } else {
                            // A coalesced release can be the first event over the threshold.
                            ui.comparison_change(side, Change::Pan([x, y]), true);
                        }
                    }
                }
            });
            let weak = Rc::downgrade(self);
            drag.connect_cancel(move |_, _| {
                pending.set(None);
                if let Some(ui) = weak.upgrade() {
                    ui.comparison_reset_drag();
                }
            });
            pane.canvas.add_controller(drag);
            let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
            let weak = Rc::downgrade(self);
            scroll.connect_scroll(move |event, _, dy| {
                if let Some(ui) = weak.upgrade() {
                    ui.comparison.active.set(side);
                    ui.comparison_change(
                        side,
                        Change::Zoom(2f64.powf(-dy / 2.), ui.comparison.panes[side].pointer.get()),
                        event
                            .current_event_state()
                            .contains(gdk::ModifierType::CONTROL_MASK),
                    );
                }
                glib::Propagation::Stop
            });
            pane.canvas.add_controller(scroll);
            let zoom = gtk::GestureZoom::new();
            let weak = Rc::downgrade(self);
            let click_for_zoom = click.downgrade();
            zoom.connect_begin(move |g, _| {
                if let Some(ui) = weak.upgrade() {
                    if let Some(click) = click_for_zoom.upgrade() {
                        click.reset();
                    }
                    ui.comparison.active.set(side);
                    ui.comparison.drag.replace(Some(Drag {
                        last: [1., 0.],
                        single: pane_only(
                            ui.comparison.linked.is_active(),
                            g.current_event_state()
                                .contains(gdk::ModifierType::CONTROL_MASK),
                            false,
                        ),
                        base: ui
                            .comparison
                            .panes
                            .each_ref()
                            .map(|p| p.state.borrow().inspection),
                    }));
                }
            });
            let weak = Rc::downgrade(self);
            zoom.connect_scale_changed(move |g, scale| {
                if let Some(ui) = weak.upgrade() {
                    let single = pane_only(
                        ui.comparison.linked.is_active(),
                        g.current_event_state()
                            .contains(gdk::ModifierType::CONTROL_MASK),
                        false,
                    );
                    let factor = {
                        let mut gesture = ui.comparison.drag.borrow_mut();
                        let Some(gesture) = gesture.as_mut() else {
                            return;
                        };
                        let factor = scale / gesture.last[0];
                        gesture.advance(
                            [scale, 0.],
                            single,
                            ui.comparison
                                .panes
                                .each_ref()
                                .map(|p| p.state.borrow().inspection),
                        );
                        factor
                    };
                    ui.comparison_change(
                        side,
                        Change::Zoom(factor, ui.comparison.panes[side].pointer.get()),
                        single,
                    );
                }
            });
            let weak = Rc::downgrade(self);
            zoom.connect_end(move |_, _| {
                if let Some(ui) = weak.upgrade() {
                    ui.comparison_reset_interaction();
                }
            });
            let weak = Rc::downgrade(self);
            zoom.connect_cancel(move |_, _| {
                if let Some(ui) = weak.upgrade() {
                    ui.comparison_reset_interaction();
                }
            });
            pane.canvas.add_controller(zoom);
            let drop = gtk::DropTarget::new(gdk::FileList::static_type(), gdk::DragAction::COPY);
            let weak = Rc::downgrade(self);
            drop.connect_drop(move |_, value, _, _| {
                let (Some(ui), Ok(files)) = (weak.upgrade(), value.get::<gdk::FileList>()) else {
                    return false;
                };
                let paths = files
                    .files()
                    .iter()
                    .filter_map(|file| file.path())
                    .collect::<Vec<_>>();
                if paths.len() != 1 {
                    ui.message("Drop one local image to replace this numbered candidate.");
                    let generation = ui.comparison.panes[side].state.borrow().shown_generation;
                    ui.comparison_notice.set(Some((side, generation)));
                    return false;
                }
                ui.comparison.active.set(side);
                ui.choose_comparison(side, paths[0].clone());
                true
            });
            pane.canvas.add_controller(drop);
        }
        // Buttons keep the remembered pane even while a native field owns focus.
        for container in [&self.comparison.targets, &self.comparison.hud] {
            let mut child = container.first_child();
            while let Some(widget) = child {
                child = widget.next_sibling();
                if let Ok(button) = widget.downcast::<gtk::Button>() {
                    let name = button.widget_name().to_string();
                    let weak = Rc::downgrade(self);
                    button.connect_clicked(move |_| {
                        if let Some(ui) = weak.upgrade() {
                            ui.comparison_control(&name);
                        }
                    });
                }
            }
        }
        let weak = Rc::downgrade(self);
        self.comparison.percent.connect_value_changed(move |s| {
            if let Some(ui) = weak.upgrade() {
                if !ui.comparison.syncing.get() {
                    let side = ui.comparison.active.get();
                    let scale = ui.comparison.panes[side].state.borrow().inspection.scale;
                    ui.comparison_change(
                        side,
                        Change::Zoom(s.value() / 100. / scale, [0.5; 2]),
                        false,
                    );
                }
            }
        });
        let weak = Rc::downgrade(self);
        self.comparison.linked.connect_toggled(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.sync_comparison();
            }
        });
        for toggle in [
            &self.comparison.names,
            &self.comparison.details,
            &self.comparison.histogram,
            &self.comparison.smoothing,
        ] {
            let weak = Rc::downgrade(self);
            toggle.connect_toggled(move |_| {
                if let Some(ui) = weak.upgrade() {
                    ui.sync_comparison();
                }
            });
        }
        for (toggle, opposite) in [
            (&self.comparison.overlay, &self.comparison.overlay_reverse),
            (&self.comparison.overlay_reverse, &self.comparison.overlay),
        ] {
            let other = opposite.downgrade();
            let weak = Rc::downgrade(self);
            toggle.connect_toggled(move |toggle| {
                if let Some(ui) = weak.upgrade() {
                    if ui.comparison.syncing.get() {
                        return;
                    }
                    ui.cancel_comparison_quick_overlay_timer();
                    ui.comparison.quick_overlay.set(false);
                    ui.comparison.quick_overlay_saved.set(None);
                    if ui.comparison.count.get() != 2 {
                        ui.reset_comparison_overlay();
                        return;
                    }
                    if toggle.is_active() {
                        if let Some(other) = other.upgrade() {
                            other.set_active(false);
                        }
                    }
                    ui.sync_comparison();
                }
            });
        }
        let weak = Rc::downgrade(self);
        self.comparison.opacity.connect_value_changed(move |scale| {
            if let Some(ui) = weak.upgrade() {
                if !ui.comparison.syncing.get() && ui.comparison.count.get() != 2 {
                    ui.reset_comparison_overlay();
                    return;
                }
                let text = format!("{:.0}%", scale.value());
                ui.comparison.opacity_value.set_text(&text);
                ui.comparison.opacity_menu_label.set_text(&text);
                scale.update_property(&[gtk::accessible::Property::ValueText(&text)]);
                if !ui.comparison.syncing.get() {
                    ui.sync_comparison();
                }
            }
        });
    }
    pub(super) fn comparison_align_centers(self: &Rc<Self>) {
        self.comparison_change(self.comparison.active.get(), Change::Align, false);
    }
    fn comparison_control(self: &Rc<Self>, name: &str) {
        let side = self.comparison.active.get();
        match name {
            name if name.starts_with("comparison-slot-") => {
                let target = name
                    .trim_start_matches("comparison-slot-")
                    .parse::<usize>()
                    .expect("numbered button")
                    - 1;
                if target < self.comparison.count.get() {
                    self.comparison.active.set(target);
                    self.sync_comparison();
                    self.comparison.panes[target].canvas.grab_focus();
                }
            }
            "comparison-fullscreen" => {
                self.comparison_fullscreen(!self.comparison.fullscreen.get())
            }
            "comparison-fit" => self.comparison_change(side, Change::Fit, false),
            "comparison-actual" => self.comparison_change(side, Change::Actual, false),
            "comparison-in" => {
                self.comparison_change(side, Change::Zoom(2f64.sqrt(), [0.5; 2]), false)
            }
            "comparison-out" => {
                self.comparison_change(side, Change::Zoom(1. / 2f64.sqrt(), [0.5; 2]), false)
            }
            _ => {}
        }
    }
    pub(super) fn comparison_member_paths(&self) -> Vec<PathBuf> {
        let count = self.comparison.count.get().min(4);
        (0..count)
            .filter_map(|i| self.comparison.panes[i].state.borrow().path.clone())
            .collect()
    }

    pub(super) fn pane_image(
        &self,
        side: usize,
    ) -> Option<(PathBuf, Option<DocumentSnapshot>, Option<FileStamp>)> {
        let state = self.comparison.panes.get(side)?.state.borrow();
        if side >= self.comparison.count.get()
            || state.opening
            || state.showing_previous_choice
            || state.texture.is_none()
        {
            return None;
        }
        Some((
            state.path.clone()?,
            state.snapshot.clone(),
            state.opened_file,
        ))
    }

    pub(super) fn pane_path(&self, side: usize) -> Option<PathBuf> {
        self.comparison.panes.get(side)?.state.borrow().path.clone()
    }

    pub(super) fn comparison_active_path(&self) -> Option<PathBuf> {
        let active = self.comparison.active.get().min(3);
        self.comparison.panes[active]
            .state
            .borrow()
            .path
            .clone()
            .or_else(|| self.comparison_member_paths().into_iter().next())
    }

    pub(super) fn compare_paths(self: &Rc<Self>, paths: Vec<PathBuf>, origin: &'static str) {
        if paths.iter().any(|path| self.move_reserved(path)) || self.transition_blocked() {
            return;
        }
        if !(2..=4).contains(&paths.len()) {
            self.message("Select 2–4 files to compare. More than four are never truncated.");
            return;
        }
        let already_comparing = self.is_compare();
        let current = self.comparison_member_paths();
        if already_comparing && current == paths {
            self.sync_filmstrip();
            return;
        }
        self.comparison_reset_interaction();
        if !already_comparing {
            self.comparison.entry_origin.set(origin);
            self.comparison.active.set(0);
            self.comparison.linked.set_active(true);
            self.comparison.names.set_active(true);
            self.comparison.details.set_active(false);
            self.reset_notice();
            self.comparison.histogram.set_active(false);
            self.comparison.smoothing.set_active(true);
            for pane in &self.comparison.panes {
                pane.state.borrow_mut().inspection = Inspection::default();
            }
        } else {
            self.reset_comparison_overlay();
            self.reset_notice();
            self.comparison
                .active
                .set(self.comparison.active.get().min(paths.len() - 1));
        }
        self.comparison.count.set(paths.len());
        for side in 0..4 {
            let existing = self.comparison.panes[side].state.borrow().path.clone();
            match paths.get(side) {
                Some(path) if already_comparing && existing.as_ref() == Some(path) => {}
                Some(path) => self.choose_comparison(side, path.clone()),
                None => self.reset_comparison_slot(side),
            }
        }
        if !already_comparing {
            self.set_mode("compare");
        }
        self.sync_comparison();
        self.sync_filmstrip();
        if already_comparing {
            self.comparison.panes[self.comparison.active.get()]
                .canvas
                .grab_focus();
        }
    }

    pub(super) fn compare_selected(self: &Rc<Self>) {
        if self.is_browser() {
            let paths = self.browser.selected_images();
            if paths.len() != self.browser.selected().len() {
                self.message("Only photos can be compared.");
                return;
            }
            self.compare_paths(paths, "browser");
            return;
        }
        let paths = self.film_selected_paths();
        if !(2..=4).contains(&paths.len()) {
            self.message("Select 2–4 photos in the filmstrip to compare.");
            return;
        }
        if self.is_compare() && self.comparison_member_paths() == paths {
            let target = self
                .comparison_active_path()
                .unwrap_or_else(|| paths[0].clone());
            self.isolate_film_photo(target);
            return;
        }
        let origin = if self.is_compare() {
            self.comparison.entry_origin.get()
        } else if self.viewer.get() {
            "viewer"
        } else {
            "edit"
        };
        self.compare_paths(paths, origin);
    }
    fn choose_comparison(self: &Rc<Self>, side: usize, path: PathBuf) {
        if self.move_reserved(&path) {
            return;
        }
        self.reset_comparison_overlay();
        self.worker.borrow_mut().cancel_tab(IDS[side]);
        self.comparison
            .count
            .set(self.comparison.count.get().max(side + 1));
        let pinned = self
            .tabs
            .borrow()
            .items
            .iter()
            .find(|t| t.source.as_ref() == Some(&path))
            .and_then(|t| {
                t.session.as_ref().map(|s| {
                    (
                        s.snapshot(),
                        s.preview.as_ref().map(|p| p.preview),
                        t.opened_file,
                    )
                })
            });
        let snapshot = pinned.as_ref().map(|(snapshot, _, _)| snapshot.clone());
        let view_task = if crate::worker::viewing::supports(&path) {
            let pane_edge = (self.view_fit_edge() / 2).max(800);
            Task::ViewOpen {
                path: path.clone(),
                edge: pane_edge,
                use_warm_fit: false,
                detail: None,
            }
        } else {
            Task::Open(path.clone())
        };
        let direct_view = matches!(&view_task, Task::ViewOpen { .. });
        let (ticket, cancel) = {
            let mut state = self.comparison.panes[side].state.borrow_mut();
            state.restart_render();
            state.begin_source(path.clone());
            state.opened_file = pinned.as_ref().and_then(|(_, _, stamp)| *stamp);
            state.source = if snapshot.is_some() || direct_view {
                None
            } else {
                SourceStamp::read(&path)
            };
            state.snapshot = snapshot.clone();
            state.viewing = None;
            state.preview = pinned.and_then(|(_, preview, _)| preview);
            let fitted = state.inspection.fitted;
            state.inspection = Inspection::default();
            state.initial_fit = fitted;
            state.view = View {
                fit: false,
                ..View::default()
            };
            state.showing_previous_choice = true;
            state.expected = None;
            state.opening = snapshot.is_none();
            state.pending = snapshot.is_some();
            state.error = None;
            (state.serial, state.cancel.clone())
        };
        if snapshot.is_some() {
            self.schedule_comparison(side, false);
        } else if let Err(e) = self.worker.borrow_mut().enqueue(Job {
            tab: IDS[side],
            ticket,
            cancel,
            task: view_task,
        }) {
            let mut state = self.comparison.panes[side].state.borrow_mut();
            state.opening = false;
            state.error = Some(e);
        }
        self.sync_comparison();
    }
    fn comparison_geometry(&self, side: usize) -> Option<Geometry> {
        let pane = &self.comparison.panes[side];
        let state = pane.state.borrow();
        let image = state
            .snapshot
            .as_ref()
            .map(|s| {
                let c = s.state.canvas();
                [c.width, c.height]
            })
            .or(state.dimensions)?;
        Some(Geometry {
            image,
            viewport: [
                f64::from(pane.canvas.width().max(1)),
                f64::from(pane.canvas.height().max(1)),
            ],
            gtk: pane.canvas.scale_factor(),
        })
    }
    fn comparison_change(self: &Rc<Self>, side: usize, change: Change, single: bool) {
        let origin = self.comparison_geometry(side);
        let all = matches!(change, Change::Align);
        let targets = (0..self.comparison.count.get())
            .filter(|i| all || *i == side || (!single && self.comparison.linked.is_active()))
            .filter(|i| self.comparison_geometry(*i).is_some())
            .collect::<Vec<_>>();
        let active = self.comparison.panes[side].state.borrow().inspection;
        let zoom = if let Change::Zoom(factor, _) = change {
            shared_factor(
                targets
                    .iter()
                    .map(|i| self.comparison.panes[*i].state.borrow().inspection.scale),
                factor,
            )
        } else {
            1.
        };
        let delta = if let Change::Pan(delta) = change {
            let Some(origin) = origin else { return };
            let extent = origin.extent(active.scale);
            [-delta[0] / extent[0], -delta[1] / extent[1]]
        } else {
            [0.; 2]
        };
        for i in targets {
            let geometry = self.comparison_geometry(i).unwrap();
            if matches!(change, Change::Fit) {
                // Fit consumes this allocation now; the pulse must only
                // invalidate one-shot Fit after a subsequent real resize.
                self.comparison.panes[i].size.set((
                    geometry.viewport[0] as i32,
                    geometry.viewport[1] as i32,
                    geometry.gtk,
                ));
                if !self.comparison.fullscreen.get() {
                    self.comparison.panes[i]
                        .grid_size
                        .set(self.comparison.panes[i].size.get());
                }
            }
            let changed = {
                let mut state = self.comparison.panes[i].state.borrow_mut();
                if matches!(change, Change::Pan(_))
                    && (state.inspection.fitted
                        || !state
                            .view
                            .can_pan(geometry.image, geometry.viewport, geometry.gtk))
                {
                    false
                } else {
                    match change {
                        Change::Zoom(_, anchor) => state.inspection.zoom(zoom, anchor, geometry),
                        Change::Preset(scale) => {
                            let factor = scale / state.inspection.scale;
                            state.inspection.zoom(factor, [0.5; 2], geometry);
                        }
                        Change::Pan(_) => state.inspection.pan(delta, geometry),
                        Change::Fit => {
                            state.inspection = Inspection::fit(geometry);
                        }
                        Change::Actual => {
                            state.inspection.scale = 1.;
                            state.inspection.fitted = false;
                            state.inspection.actual = true;
                        }
                        Change::Align => {
                            state.inspection.center = active.center;
                            state.inspection.clamp(geometry);
                        }
                    }
                    if !state.inspection.fitted {
                        if let Some(view) = state
                            .viewing
                            .as_ref()
                            .filter(|view| view.source.camera_preview)
                        {
                            let limit = f64::from(view.fit.width().max(view.fit.height()))
                                / f64::from(geometry.image[0].max(geometry.image[1]));
                            state.inspection.scale = state.inspection.scale.min(limit);
                            state.inspection.clamp(geometry);
                        }
                    }
                    state.view = state.inspection.view(geometry, state.view.epoch + 1);
                    if state.snapshot.is_none() {
                        state.shown_view = state.view;
                    }
                    true
                }
            };
            if changed {
                self.schedule_comparison(i, false);
            }
        }
        self.sync_comparison();
    }
    fn schedule_comparison(self: &Rc<Self>, side: usize, opening: bool) {
        let pane = &self.comparison.panes[side];
        let canvas = &pane.canvas;
        if pane.state.borrow().viewing.is_some() {
            self.schedule_comparison_detail(side, opening);
            self.sync_comparison();
            return;
        }
        let job = {
            let mut state = pane.state.borrow_mut();
            let Some(snapshot) = state.snapshot.clone() else {
                return;
            };
            state.restart_render();
            let c = snapshot.state.canvas();
            let geometry = Geometry {
                image: [c.width, c.height],
                viewport: [canvas.width().max(1) as f64, canvas.height().max(1) as f64],
                gtk: canvas.scale_factor(),
            };
            if state.initial_fit {
                state.inspection = Inspection::fit(geometry);
                state.initial_fit = false;
            }
            state.view = state.inspection.view(geometry, state.view.epoch);
            let mut identity = FrameIdentity::new(
                IDS[side],
                state.serial,
                &snapshot,
                state.preview,
                state.view.epoch,
            );
            identity.region = state.view.render_region(
                [c.width, c.height],
                [canvas.width().max(1) as f64, canvas.height().max(1) as f64],
                canvas.scale_factor(),
            );
            state.expected = Some(identity.clone());
            state.pending = true;
            Job {
                tab: IDS[side],
                ticket: state.serial,
                cancel: state.cancel.clone(),
                task: Task::Render {
                    identity,
                    current: snapshot,
                    opening: None,
                },
            }
        };
        if let Err(e) = self.worker.borrow_mut().enqueue(job) {
            let mut state = pane.state.borrow_mut();
            state.pending = false;
            state.error = Some(e);
        }
        self.sync_comparison();
    }

    fn schedule_comparison_detail(&self, side: usize, opening: bool) {
        let pane = &self.comparison.panes[side];
        let job = {
            let mut state = pane.state.borrow_mut();
            let viewport = [
                pane.canvas.width().max(1) as f64,
                pane.canvas.height().max(1) as f64,
            ];
            let scale = pane.canvas.scale_factor();
            let fitted = state.inspection.fitted;
            let view = state.view;
            let current_region = state.region;
            let Some(image) = state.viewing.as_mut() else {
                return;
            };
            let dimensions = image.source.dimensions;
            let available = f64::from(image.fit.width().max(image.fit.height()))
                / f64::from(dimensions[0].max(dimensions[1]));
            let zoom = view.factor(dimensions, viewport, scale) * f64::from(scale.max(1));
            if image.source.camera_preview || fitted || available >= zoom.min(1.0) {
                if image.requested.take().is_some() {
                    state.cancel.cancel();
                    state.pending = false;
                }
                return;
            }
            let region = view.render_region(dimensions, viewport, scale);
            let needs_detail = !current_region.is_some_and(|current| current.covers(region));
            if needs_detail
                && image
                    .requested
                    .is_some_and(|pending| pending.covers(region))
            {
                return;
            }
            let source = image.source.clone();
            image.requested = needs_detail.then_some(region);
            state.pending = needs_detail;
            if !needs_detail {
                state.cancel.cancel();
                return;
            }
            state.restart_render();
            state.error = None;
            Job {
                tab: IDS[side],
                ticket: state.serial,
                cancel: state.cancel.clone(),
                task: Task::ViewDetail {
                    source,
                    region,
                    opening,
                },
            }
        };
        if let Err(error) = self.worker.borrow_mut().enqueue(job) {
            let mut state = pane.state.borrow_mut();
            state.pending = false;
            state.error = Some(error);
            if let Some(image) = state.viewing.as_mut() {
                image.requested = None;
            }
        }
    }

    pub(super) fn comparison_completed(self: &Rc<Self>, done: Finished) {
        let side = IDS
            .iter()
            .position(|id| *id == done.tab)
            .expect("comparison id");
        let pane = &self.comparison.panes[side];
        let mut state = pane.state.borrow_mut();
        if state.serial != done.ticket || state.cancel.check().is_err() {
            return;
        }
        let mut render = false;
        let mut opening = false;
        let replacing = state.showing_previous_choice;
        match done.completion {
            Completion::Open(result) => {
                if !state.accepts_open(done.ticket) {
                    return;
                }
                state.opening = false;
                if state.source.is_some()
                    && state.path.as_ref().and_then(|p| SourceStamp::read(p)) != state.source
                {
                    state.error = Some("The source changed or vanished while opening. Drop the file again or return to Browser and compare again.".into());
                } else {
                    match result {
                        Ok(Opened::Editable(session)) => {
                            state.opened_file = session.opened_file;
                            state.snapshot = Some(session.snapshot());
                            state.preview = session.preview.as_ref().map(|p| p.preview);
                            state.error = None;
                            render = true;
                        }
                        Ok(Opened::Viewing(photo)) => {
                            let viewing::ViewedPhoto { source, fit, .. } = *photo;
                            state.opened_file = Some(source.stamp);
                            let dimensions = source.dimensions;
                            state.whole_frame = Some(fit.clone());
                            let fit_frame = fit.clone();
                            let fit: gdk::Texture = fit.texture().upcast();
                            state.texture = Some(fit.clone());
                            state.viewing = Some(ViewingTab {
                                source,
                                fit,
                                fit_frame,
                                requested: None,
                                preparing: None,
                            });
                            opening = true;
                            state.dimensions = Some(dimensions);
                            state.region = None;
                            let geometry = Geometry {
                                image: dimensions,
                                viewport: [
                                    pane.canvas.width().max(1) as f64,
                                    pane.canvas.height().max(1) as f64,
                                ],
                                gtk: pane.canvas.scale_factor(),
                            };
                            if state.initial_fit {
                                state.inspection = Inspection::fit(geometry);
                                state.initial_fit = false;
                            }
                            state.view = state.inspection.view(geometry, state.view.epoch);
                            state.shown_view = state.view;
                            state.showing_previous_choice = false;
                            state.error = None;
                            state.published = done.ticket;
                            render = true;
                        }
                        Ok(Opened::ReadOnly {
                            opened_file,
                            frame,
                            dimensions,
                            ..
                        }) => {
                            state.opened_file = opened_file;
                            state.whole_frame = Some(frame.clone());
                            state.texture = Some(frame.texture().upcast());
                            state.dimensions = Some(dimensions);
                            state.region = Some(RenderRegion::full(dimensions));
                            let geometry = Geometry {
                                image: dimensions,
                                viewport: [
                                    pane.canvas.width().max(1) as f64,
                                    pane.canvas.height().max(1) as f64,
                                ],
                                gtk: pane.canvas.scale_factor(),
                            };
                            if state.initial_fit {
                                state.inspection = Inspection::fit(geometry);
                                state.initial_fit = false;
                            }
                            state.view = state.inspection.view(geometry, state.view.epoch);
                            state.shown_view = state.view;
                            state.showing_previous_choice = false;
                            state.error = None;
                            state.published = done.ticket;
                        }
                        Err(e) => state.error = Some(e),
                    }
                }
            }
            Completion::ViewDetail { region, result } => {
                let Some(image) = state.viewing.as_mut() else {
                    return;
                };
                if image.requested.take() != Some(region) {
                    return;
                }
                state.pending = false;
                match result {
                    Ok(frame) => {
                        state.texture = Some(frame.texture().upcast());
                        state.region = Some(region);
                        state.shown_view = state.view;
                        state.error = None;
                        state.published = done.ticket;
                    }
                    Err(error) => state.error = Some(error),
                }
            }
            Completion::Render { identity, frames } => {
                if !state.accepts_frame(&identity) {
                    return;
                }
                if state.source.is_some()
                    && state.path.as_ref().and_then(|p| SourceStamp::read(p)) != state.source
                {
                    state.pending = false;
                    state.error =
                        Some("Source changed or vanished. Drop the file again or return to Browser and compare again.".into());
                    drop(state);
                    self.sync_comparison();
                    return;
                }
                state.pending = false;
                match frames {
                    Ok((frame, _)) => {
                        let c = state.snapshot.as_ref().expect("snapshot").state.canvas();
                        let d = [c.width, c.height];
                        state.dimensions = Some(d);
                        if state.whole_frame.is_none()
                            && identity.region.roi == RenderRegion::full(d).roi
                        {
                            state.whole_frame = Some(frame.clone());
                        }
                        state.texture = Some(frame.texture().upcast());
                        state.region = Some(identity.region);
                        state.shown_view = state.view;
                        state.showing_previous_choice = false;
                        state.error = None;
                        state.published = identity.serial;
                    }
                    Err(e) => {
                        state.error =
                            Some(format!("Preview failed: {e}. Last valid pixels retained."))
                    }
                }
            }
            _ => {}
        }
        let outgoing = if replacing && !state.showing_previous_choice {
            let outgoing = state.shown_generation;
            state.shown_generation = state.source_generation;
            Some(outgoing)
        } else {
            None
        };
        drop(state);
        if outgoing
            .is_some_and(|generation| self.comparison_notice.get() == Some((side, generation)))
        {
            self.clear_notice();
        }
        if render {
            self.schedule_comparison(side, opening);
        }
        self.sync_comparison();
        self.update_actions();
    }
    fn sync_comparison(&self) {
        let comparison = &self.comparison;
        let side = comparison.active.get();
        let layout = (
            comparison.count.get(),
            comparison.fullscreen.get(),
            if comparison.fullscreen.get() { side } else { 0 },
        );
        if comparison.layout.replace(layout) != layout {
            while let Some(child) = comparison.grid.first_child() {
                comparison.grid.remove(&child);
            }
            for (i, pane) in comparison.panes.iter().enumerate() {
                if i >= comparison.count.get() || (comparison.fullscreen.get() && i != side) {
                    continue;
                }
                let (x, y, w, h) = if comparison.fullscreen.get() {
                    (0, 0, 1, 1)
                } else if comparison.count.get() == 3 {
                    if i == 0 {
                        (0, 0, 1, 2)
                    } else {
                        (1, i as i32 - 1, 1, 1)
                    }
                } else {
                    (i as i32 % 2, i as i32 / 2, 1, 1)
                };
                comparison.grid.attach(&pane.root, x, y, w, h);
            }
        }
        let has_pair = comparison.count.get() == 2;
        if !has_pair {
            if gtk::prelude::GtkWindowExt::focus(&self.window)
                .is_some_and(|focus| focus.is_ancestor(&comparison.overlay_group))
            {
                comparison.linked.grab_focus();
            }
            self.reset_comparison_overlay();
        }
        comparison.overlay_group.set_visible(has_pair);
        comparison
            .overlay_group
            .set_sensitive(has_pair && comparison.overlay_ready());
        comparison.overlay_divider.set_visible(has_pair);
        for (i, pane) in comparison.panes.iter().enumerate() {
            let state = pane.state.borrow();
            let name = state
                .path
                .as_ref()
                .map(|p| {
                    p.file_name()
                        .unwrap_or(p.as_os_str())
                        .to_string_lossy()
                        .into_owned()
                })
                .unwrap_or_default();
            let status = state.caption();
            let active = if i == side { " · Active image" } else { "" };
            let dimensions = state
                .dimensions
                .map_or_else(|| "—".into(), |d| format!("{} × {}", d[0], d[1]));
            let zoom = if state.texture.is_some() {
                format!("{:.0}%", state.display_view().zoom * 100.)
            } else {
                "—".into()
            };
            let camera = if state
                .viewing
                .as_ref()
                .is_some_and(|view| view.source.camera_preview)
            {
                " · Camera JPEG preview"
            } else {
                ""
            };
            let facts = format!("{zoom} · {dimensions}{camera}");
            pane.label.set_text(&name);
            pane.label
                .set_visible(comparison.names.is_active() && !name.is_empty());
            pane.facts.set_hexpand(!pane.label.is_visible());
            let heading_width = pane.heading.width();
            let facts_width = pane.facts.create_pango_layout(Some(&facts)).pixel_size().0;
            let label_reserve = if pane.label.is_visible() { 16 } else { 0 };
            pane.facts.set_text(
                if heading_width > 0 && facts_width > heading_width - 16 - label_reserve {
                    &zoom
                } else {
                    &facts
                },
            );
            pane.caption.set_text(status);
            pane.caption.set_visible(!status.is_empty());
            let path = state
                .path
                .as_ref()
                .map_or_else(String::new, |path| path.display().to_string());
            let description = format!(
                "{path}\n{facts}\n{status}\n{}",
                state.error.as_deref().unwrap_or("")
            );
            set_tooltip_if_changed(&pane.heading, Some(&format!("{path}\n{facts}")));
            set_tooltip_if_changed(
                &pane.canvas,
                (!status.is_empty()).then_some(description.as_str()),
            );
            pane.canvas.update_property(&[
                gtk::accessible::Property::Label(&format!("Image {}{active} · {name}", i + 1)),
                gtk::accessible::Property::Description(&description),
            ]);
            pane.info.set_checks(
                comparison.histogram.is_active(),
                comparison.details.is_active(),
            );
            let waiting = Data::Waiting;
            let unavailable = Data::Unavailable;
            let withheld = if state.error.is_some() {
                Some(&unavailable)
            } else if state.opening || state.showing_previous_choice {
                Some(&waiting)
            } else {
                None
            };
            let exif_waiting = Data::Waiting;
            let exif_unavailable = Data::Unavailable;
            pane.info.present(&InfoModel {
                source: state.source_generation,
                histogram: withheld.unwrap_or(&state.readout),
                exif: if state.error.is_some() {
                    &exif_unavailable
                } else if state.opening || state.showing_previous_choice {
                    &exif_waiting
                } else {
                    &state.exif
                },
                dimensions: if state.showing_previous_choice {
                    None
                } else {
                    state.dimensions
                },
            });
            pane.info
                .allocate(pane.canvas.width(), pane.canvas.height());
            if i == side {
                pane.root.add_css_class("active");
            } else {
                pane.root.remove_css_class("active");
            }
            pane.canvas
                .set_preview_smoothing(comparison.smoothing.is_active());
            pane.canvas.clear_inspection_overlay();
            let fit = state.viewing.as_ref().map(|image| &image.fit);
            let show_fit = fit.is_some() && state.inspection.fitted;
            pane.canvas.set_fit_fallback(fit.cloned());
            if let Some(d) = state.dimensions {
                pane.canvas.install_editor(
                    state.published,
                    if show_fit {
                        fit.cloned()
                    } else {
                        state.texture.clone()
                    },
                    None,
                    d,
                    state.display_view(),
                    [if show_fit { None } else { state.region }, None],
                );
                pane.canvas.set_comparison(0, 0.5);
            } else {
                pane.canvas.clear_image();
            }
        }
        comparison.targets.set_visible(comparison.fullscreen.get());
        let mut button = comparison.targets.first_child();
        while let Some(widget) = button {
            button = widget.next_sibling();
            if let Some(number) = widget
                .widget_name()
                .strip_prefix("comparison-slot-")
                .and_then(|s| s.parse::<usize>().ok())
            {
                let occupied = number <= comparison.count.get()
                    && comparison.panes[number - 1].state.borrow().path.is_some();
                widget.set_visible(occupied);
                widget.set_sensitive(occupied);
            }
        }
        let mut button = comparison.hud.first_child();
        let inspection = comparison.panes[side].state.borrow().inspection;
        while let Some(widget) = button {
            button = widget.next_sibling();
            let checked = match widget.widget_name().as_str() {
                "comparison-fit" => Some(inspection.fitted),
                "comparison-actual" => Some(inspection.actual),
                _ => None,
            };
            if let Some(checked) = checked {
                if checked {
                    widget.add_css_class("checked-preset");
                } else {
                    widget.remove_css_class("checked-preset");
                }
                widget.update_state(&[gtk::accessible::State::Pressed(if checked {
                    gtk::AccessibleTristate::True
                } else {
                    gtk::AccessibleTristate::False
                })]);
            }
            if widget.widget_name() == "comparison-fullscreen" {
                if let Some(button) = widget.downcast_ref::<gtk::Button>() {
                    let title = if comparison.fullscreen.get() {
                        "Return to comparison"
                    } else {
                        "Fullscreen active image"
                    };
                    button.set_icon_name(if comparison.fullscreen.get() {
                        "view-restore-symbolic"
                    } else {
                        "view-fullscreen-symbolic"
                    });
                    set_tooltip_if_changed(button, Some(title));
                    button.update_property(&[gtk::accessible::Property::Label(title)]);
                }
            }
        }
        comparison.syncing.set(true);
        comparison
            .percent
            .set_value(comparison.panes[side].state.borrow().inspection.scale * 100.);
        comparison.syncing.set(false);
        if self.is_compare() {
            for (id, action) in self.actions.borrow().iter() {
                match id.as_str() {
                    "copy-active-image" => action.set_enabled(self.active_image().is_ok()),
                    "properties" => action.set_state(&comparison.details.is_active().to_variant()),
                    "histogram" => action.set_state(&comparison.histogram.is_active().to_variant()),
                    "smoothing" => action.set_state(&comparison.smoothing.is_active().to_variant()),
                    _ => {}
                }
            }
        }
        let overlay_on = has_pair && comparison.overlay_active();
        let overlay_ready = overlay_on && comparison.overlay_ready();
        if (comparison.opacity.has_focus() || comparison.opacity_menu.has_focus()) && !overlay_ready
        {
            comparison.overlay.grab_focus();
        }
        if !overlay_ready {
            comparison.opacity_menu.popdown();
        }
        comparison.opacity.set_sensitive(overlay_ready);
        comparison.opacity_menu.set_sensitive(overlay_ready);
        if overlay_ready {
            let rtl = comparison.rtl();
            let (destination, source) =
                overlay_pair(0, 1, rtl != comparison.overlay_reverse.is_active());
            let source = comparison.panes[source].state.borrow();
            let fit = source.viewing.as_ref().filter(|_| source.inspection.fitted);
            let (texture, region) = fit.map_or_else(
                || (source.texture.clone(), source.region),
                |view| (Some(view.fit.clone()), None),
            );
            if let (Some(texture), Some(image)) = (texture, source.dimensions) {
                let canvas = &comparison.panes[destination].canvas;
                let geometry = Geometry {
                    image,
                    viewport: [canvas.width().max(1) as f64, canvas.height().max(1) as f64],
                    gtk: canvas.scale_factor(),
                };
                canvas.set_inspection_overlay(
                    texture,
                    image,
                    source.inspection.view(geometry, 0),
                    region,
                    comparison.opacity.value() / 100.,
                );
            }
        }
        if self.is_compare() {
            self.sync_header();
            self.sync_target_actions();
            self.set_status_text(&self.comparison_status(), None);
            self.schedule_comparison_readouts();
        }
    }

    fn schedule_comparison_readouts(&self) {
        if !(self.comparison.histogram.is_active() || self.comparison.details.is_active())
            || self.comparison.readouts_scheduled.replace(true)
        {
            return;
        }
        let weak = self.weak_self.clone();
        glib::idle_add_local_once(move || {
            let Some(ui) = weak.upgrade() else { return };
            ui.comparison.readouts_scheduled.set(false);
            if ui.closed.get() || !ui.is_compare() {
                return;
            }
            for side in 0..ui.comparison.count.get() {
                if ui.comparison.panes[side].canvas.is_mapped() {
                    ui.request_comparison_readouts(side);
                }
            }
        });
    }

    fn cancel_comparison_quick_overlay_timer(&self) {
        if let Some(source) = self
            .comparison
            .quick_overlay_release_source
            .borrow_mut()
            .take()
        {
            source.remove();
        }
    }

    pub(super) fn has_comparison(&self) -> bool {
        self.comparison.panes[0].state.borrow().path.is_some()
    }

    pub(super) fn comparison_quick_overlay_press(self: &Rc<Self>) {
        self.cancel_comparison_quick_overlay_timer();
        if self.comparison.count.get() != 2 {
            return;
        }
        if self.comparison.quick_overlay.get() {
            return;
        }
        let saved = (
            self.comparison.overlay.is_active(),
            self.comparison.overlay_reverse.is_active(),
        );
        self.comparison.quick_overlay_saved.set(Some(saved));
        self.comparison.quick_overlay.set(true);
        self.comparison.syncing.set(true);
        self.comparison.overlay.set_active(true);
        self.comparison.overlay_reverse.set_active(false);
        self.comparison.syncing.set(false);
        self.sync_comparison();
    }

    pub(super) fn comparison_quick_overlay_release_now(&self) {
        self.cancel_comparison_quick_overlay_timer();
        if !self.comparison.quick_overlay.replace(false) {
            return;
        }
        let (prev_overlay, prev_reverse) = self
            .comparison
            .quick_overlay_saved
            .take()
            .unwrap_or((false, false));
        self.comparison.syncing.set(true);
        self.comparison.overlay.set_active(prev_overlay);
        self.comparison.overlay_reverse.set_active(prev_reverse);
        self.comparison.syncing.set(false);
        self.sync_comparison();
    }

    pub(super) fn comparison_quick_overlay_tab_released(self: &Rc<Self>) {
        if !self.comparison.quick_overlay.get() {
            return;
        }
        self.cancel_comparison_quick_overlay_timer();
        let weak = Rc::downgrade(self);
        let source = glib::timeout_add_local_once(input::SYNTHETIC_KEY_REPEAT_WINDOW, move || {
            let Some(ui) = weak.upgrade().filter(|ui| !ui.closed.get()) else {
                return;
            };
            ui.comparison
                .quick_overlay_release_source
                .borrow_mut()
                .take();
            ui.comparison_quick_overlay_release_now();
        });
        self.comparison
            .quick_overlay_release_source
            .borrow_mut()
            .replace(source);
    }

    fn reset_comparison_overlay(&self) {
        self.cancel_comparison_quick_overlay_timer();
        self.comparison.quick_overlay.set(false);
        self.comparison.quick_overlay_saved.set(None);
        let comparison = &self.comparison;
        comparison.syncing.set(true);
        comparison.overlay.set_active(false);
        comparison.overlay_reverse.set_active(false);
        comparison.opacity.set_value(100.);
        comparison.syncing.set(false);
        for pane in &comparison.panes {
            pane.canvas.clear_inspection_overlay();
        }
    }
    pub(super) fn comparison_status(&self) -> String {
        let comparison = &self.comparison;
        let mut scales = comparison
            .panes
            .iter()
            .take(comparison.count.get())
            .map(|pane| pane.state.borrow().inspection);
        let state = comparison.panes[comparison.active.get()].state.borrow();
        let active = state.inspection;
        let mixed = comparison.linked.is_active()
            && active.fitted
            && scales.clone().all(|inspection| inspection.fitted)
            && scales.any(|inspection| (inspection.scale - active.scale).abs() > 0.00001);
        format!(
            "Image {} · {}{}{}{}{}",
            comparison.active.get() + 1,
            self.comparison_policy(),
            if mixed { " · Fit scales differ" } else { "" },
            if comparison.count.get() == 2
                && comparison.overlay_active()
                && !comparison.overlay_ready()
            {
                " · Overlay waiting for two ready images"
            } else {
                ""
            },
            if state.caption().is_empty() {
                String::new()
            } else {
                format!(" · {}", state.caption())
            },
            if comparison
                .panes
                .iter()
                .any(|pane| pane.canvas.is_mapped() && pane.info.suppressed())
            {
                info_overlay::ENLARGE_READOUTS
            } else {
                ""
            },
        )
    }
    fn layout_comparison(self: &Rc<Self>) {
        if !self.is_compare() {
            return;
        }
        self.schedule_comparison_readouts();
        for side in 0..self.comparison.count.get() {
            let pane = &self.comparison.panes[side];
            if !pane.canvas.is_mapped() {
                continue;
            }
            let size = (
                pane.canvas.width(),
                pane.canvas.height(),
                pane.canvas.scale_factor(),
            );
            let grid_resized =
                !self.comparison.fullscreen.get() && pane.grid_size.replace(size) != size;
            let previous_size = pane.size.replace(size);
            let was_suppressed = pane.info.suppressed();
            pane.info.allocate(size.0, size.1);
            if was_suppressed != pane.info.suppressed() {
                self.set_status_text(&self.comparison_status(), None);
            }
            if size != previous_size {
                if let Some(geometry) = self.comparison_geometry(side) {
                    {
                        let mut state = pane.state.borrow_mut();
                        if grid_resized {
                            state.inspection.fitted = false;
                            state.inspection.clamp(geometry);
                        }
                        state.view = state.inspection.resized_view(
                            geometry,
                            state.view,
                            previous_size.2 > 0 && size.2 != previous_size.2,
                        );
                    }
                    self.schedule_comparison(side, false);
                }
            }
        }
    }
    fn request_comparison_readouts(self: &Rc<Self>, side: usize) {
        let (generation, histogram, exif, exif_changed) = {
            let mut state = self.comparison.panes[side].state.borrow_mut();
            if state.error.is_some() || state.opening || state.showing_previous_choice {
                return;
            }
            let histogram =
                if self.comparison.histogram.is_active() && matches!(state.readout, Data::Idle) {
                    state.whole_frame.clone().map(|frame| {
                        state.readout = Data::Waiting;
                        (frame, state.snapshot.is_some())
                    })
                } else {
                    None
                };
            let exif_changed =
                self.comparison.details.is_active() && matches!(state.exif, Data::Idle);
            let exif = if exif_changed {
                let input = state.path.clone().zip(state.opened_file);
                state.exif = if input.is_some() {
                    Data::Waiting
                } else {
                    Data::Unavailable
                };
                input
            } else {
                None
            };
            (state.source_generation, histogram, exif, exif_changed)
        };
        if histogram.is_some() || exif_changed {
            self.sync_comparison();
        }
        if let Some((frame, edited)) = histogram {
            let weak = Rc::downgrade(self);
            glib::MainContext::default().spawn_local(async move {
                let result =
                    gio::spawn_blocking(move || HistogramReadout::calculate(&frame, edited)).await;
                if let Some(ui) = weak.upgrade() {
                    let result = match result {
                        Ok(Data::Ready(readout)) => Data::Ready(Rc::new(readout)),
                        Ok(Data::Empty) => Data::Empty,
                        _ => Data::Unavailable,
                    };
                    if ui.comparison.panes[side]
                        .state
                        .borrow_mut()
                        .finish_histogram(generation, result)
                    {
                        ui.sync_comparison();
                    }
                }
            });
        }
        if let Some((path, stamp)) = exif {
            let weak = Rc::downgrade(self);
            glib::MainContext::default().spawn_local(async move {
                let result = ExifFacts::read(path, stamp).await;
                if let Some(ui) = weak.upgrade() {
                    if ui.comparison.panes[side]
                        .state
                        .borrow_mut()
                        .finish_exif(generation, result)
                    {
                        ui.sync_comparison();
                    }
                }
            });
        }
    }
    pub(super) fn comparison_view_reason(&self) -> Option<String> {
        self.comparison_geometry(self.comparison.active.get())
            .is_none()
            .then(|| "Drop an image onto this pane first.".into())
    }
    pub(super) fn comparison_action(self: &Rc<Self>, id: &str) {
        self.comparison_action_modified(id, gdk::ModifierType::empty());
    }
    fn comparison_action_modified(self: &Rc<Self>, id: &str, modifiers: gdk::ModifierType) {
        if let Some(slot) = id
            .strip_prefix("compare-pane-")
            .and_then(|s| s.parse::<usize>().ok())
        {
            let side = slot - 1;
            if side < self.comparison.count.get() {
                self.comparison.active.set(side);
                self.sync_comparison();
                self.comparison.panes[side].canvas.grab_focus();
            } else {
                self.message("That comparison pane is empty.");
            }
            return;
        }
        if id == "properties" {
            self.comparison
                .details
                .set_active(!self.comparison.details.is_active());
            return;
        }
        if id == "histogram" {
            self.comparison
                .histogram
                .set_active(!self.comparison.histogram.is_active());
            return;
        }
        if id == "smoothing" {
            self.comparison
                .smoothing
                .set_active(!self.comparison.smoothing.is_active());
            return;
        }
        if ["previous-image", "next-image"].contains(&id) {
            let count = self.comparison.count.get();
            let side = if id == "next-image" {
                (self.comparison.active.get() + 1) % count
            } else {
                (self.comparison.active.get() + count - 1) % count
            };
            self.comparison.active.set(side);
            self.sync_comparison();
            self.comparison.panes[side].canvas.grab_focus();
            return;
        }
        let side = self.comparison.active.get();
        let step = if modifiers.contains(gdk::ModifierType::SHIFT_MASK) {
            128.
        } else {
            32.
        };
        let change = match id {
            "pan-left" => Change::Pan([step, 0.]),
            "pan-right" => Change::Pan([-step, 0.]),
            "pan-up" => Change::Pan([0., step]),
            "pan-down" => Change::Pan([0., -step]),
            "fit" => Change::Fit,
            "toggle-actual" if !self.comparison.panes[side].state.borrow().inspection.fitted => {
                Change::Fit
            }
            "toggle-actual" | "actual" => Change::Actual,
            "zoom-in" => Change::Zoom(2f64.sqrt(), [0.5; 2]),
            "zoom-out" => Change::Zoom(1. / 2f64.sqrt(), [0.5; 2]),
            "zoom-200" => Change::Preset(2.),
            "zoom-300" => Change::Preset(3.),
            "zoom-400" => Change::Preset(4.),
            _ => return,
        };
        self.comparison_change(
            side,
            change,
            id != "fit" && modifiers.contains(gdk::ModifierType::CONTROL_MASK),
        );
    }
    pub(super) fn comparison_reset_interaction(&self) {
        self.comparison.temporary_single.set(false);
        self.comparison_quick_overlay_release_now();
        self.comparison_reset_drag();
    }
    fn comparison_reset_drag(&self) {
        self.comparison.drag.borrow_mut().take();
        self.sync_comparison();
    }
    pub(super) fn comparison_escape(self: &Rc<Self>) -> bool {
        if self.comparison.quick_overlay.get() {
            self.comparison_quick_overlay_release_now();
            return true;
        }
        let gesture = self.comparison.drag.borrow_mut().take();
        if let Some(d) = gesture {
            for i in 0..self.comparison.count.get() {
                if let Some(g) = self.comparison_geometry(i) {
                    {
                        let mut state = self.comparison.panes[i].state.borrow_mut();
                        state.inspection = d.base[i];
                        state.view = state.inspection.view(g, state.view.epoch + 1);
                    }
                    self.schedule_comparison(i, false);
                }
            }
            return true;
        }
        if self.comparison.fullscreen.get() {
            self.comparison_fullscreen(false);
            return true;
        }
        if self.comparison.entry_origin.get() == "viewer" {
            if let Some(path) = self.comparison_active_path() {
                self.isolate_film_photo(path);
                return true;
            }
        }
        self.set_mode("browser");
        true
    }
    pub(super) fn comparison_fullscreen(self: &Rc<Self>, enabled: bool) {
        self.comparison_reset_interaction();
        self.comparison.fullscreen.set(enabled);
        self.header.set_visible(!enabled);
        self.action_bar.set_visible(!enabled && self.is_compare());
        if enabled {
            self.window.fullscreen();
        } else {
            self.window.unfullscreen();
        }
        self.sync_filmstrip();
        self.sync_comparison();
        self.comparison.panes[self.comparison.active.get()]
            .canvas
            .grab_focus();
    }
    pub(super) fn comparison_modifier_released(&self) {
        self.comparison_quick_overlay_release_now();
        self.comparison_control_modifier(false);
    }
    pub(super) fn comparison_control_modifier(&self, down: bool) {
        self.comparison.temporary_single.set(down);
        if self.is_compare() {
            self.set_status_text(&self.comparison_status(), None);
        }
    }
    fn comparison_policy(&self) -> &'static str {
        let comparison = &self.comparison;
        let gesture = comparison
            .drag
            .borrow()
            .as_ref()
            .is_some_and(|drag| drag.single);
        if !comparison.linked.is_active() {
            "Independent"
        } else if comparison.temporary_single.get() {
            "Ctrl · This pane"
        } else if gesture {
            "This pane"
        } else {
            "Linked"
        }
    }
    pub(super) fn comparison_key(
        self: &Rc<Self>,
        key: gdk::Key,
        modifiers: gdk::ModifierType,
    ) -> bool {
        if modifiers.intersects(gdk::ModifierType::ALT_MASK | gdk::ModifierType::SUPER_MASK) {
            return false;
        }
        let modifiers =
            modifiers & (gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK);
        self.comparison_control_modifier(
            modifiers.contains(gdk::ModifierType::CONTROL_MASK)
                || matches!(key, gdk::Key::Control_L | gdk::Key::Control_R),
        );
        for action in INVENTORY {
            let pan = action.id.starts_with("pan-");
            let gesture = pan || ["zoom-in", "zoom-out"].contains(&action.id);
            let gesture_modifiers = if pan {
                modifiers & !(gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK)
            } else {
                modifiers & !gdk::ModifierType::CONTROL_MASK
            };
            if view_action(action.id)
                && self.action_keys(action).iter().any(|s| {
                    gtk::accelerator_parse(s).is_some_and(|(k, m)| {
                        k.to_lower() == key.to_lower()
                            && (m == modifiers || (gesture && m == gesture_modifiers))
                    })
                })
            {
                self.comparison_action_modified(action.id, modifiers);
                return true;
            }
        }
        match key {
            gdk::Key::Return | gdk::Key::KP_Enter
                if !self.comparison.panes.iter().any(|p| p.canvas.has_focus()) =>
            {
                false
            }
            gdk::Key::Return | gdk::Key::KP_Enter | gdk::Key::F11 => {
                self.comparison_fullscreen(!self.comparison.fullscreen.get());
                true
            }
            _ => false,
        }
    }
    fn reset_comparison_slot(&self, side: usize) {
        self.reset_comparison_overlay();
        self.worker.borrow_mut().cancel_tab(IDS[side]);
        let mut state = self.comparison.panes[side].state.borrow_mut();
        state.cancel.cancel();
        let serial = state.serial + 1;
        *state = PaneState {
            serial,
            source_generation: state.source_generation + 1,
            ..Default::default()
        };
        drop(state);
        self.sync_comparison();
        self.sync_filmstrip();
    }
    pub(super) fn comparison_add_paths(self: &Rc<Self>, paths: Vec<PathBuf>) -> bool {
        let slots = (0..4)
            .filter(|i| {
                *i >= self.comparison.count.get()
                    || self.comparison.panes[*i].state.borrow().path.is_none()
            })
            .collect::<Vec<_>>();
        if paths.is_empty() {
            return false;
        }
        if paths.len() > slots.len() {
            self.message("Comparison holds at most four images. No dropped files were added; replace a numbered candidate or drop fewer files.");
            return false;
        }
        for (side, path) in slots.into_iter().zip(paths) {
            self.choose_comparison(side, path);
        }
        self.sync_filmstrip();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn right_click_never_pans_or_rearms_after_crossing_threshold() {
        let pending = pending_pane_click(true, -7., 7., 8);
        assert!(pending);
        let dragging = pending_pane_click(pending, 0., -8., 8);
        assert!(!dragging);
        assert!(!pending_pane_click(dragging, 0., 0., 8));
        assert!(!pending_pane_click(true, 9., 0., 8));
        assert!(pane_only(true, false, true));
    }

    #[test]
    fn delayed_readouts_survive_view_cancellation_but_not_source_switch() {
        let mut pane = PaneState::default();
        pane.restart_render();
        pane.begin_source("first.jpg".into());
        let generation = pane.source_generation;
        pane.readout = Data::Waiting;
        pane.exif = Data::Waiting;

        let render = pane.serial;
        let cancel = pane.cancel.clone();
        pane.restart_render();
        assert_ne!(pane.serial, render);
        assert!(cancel.check().is_err());
        assert!(pane.finish_histogram(generation, Data::Empty));
        assert!(pane.finish_exif(generation, Data::Unavailable));
        assert!(matches!(pane.readout, Data::Empty));
        assert!(matches!(pane.exif, Data::Unavailable));

        pane.restart_render();
        pane.begin_source("replacement.jpg".into());
        assert!(matches!(pane.readout, Data::Idle));
        assert!(matches!(pane.exif, Data::Idle));
        pane.readout = Data::Waiting;
        pane.exif = Data::Waiting;
        assert!(!pane.finish_histogram(generation, Data::Empty));
        assert!(!pane.finish_exif(generation, Data::Unavailable));
        assert!(matches!(pane.readout, Data::Waiting));
        assert!(matches!(pane.exif, Data::Waiting));
    }

    #[test]
    fn overflow_uses_the_viewport_and_ignores_space_consumed_by_chevrons() {
        assert!(row_overflows(1061., 1078., 1058, 0));
        assert!(row_overflows(997., 1078., 1058, 64));
        assert!(!row_overflows(1061., 1078., 1058, 64));
        assert!(!row_overflows(1125., 1125., 1058, 0));
        assert!(row_overflows(1061., 1061., 1078, 0));
        assert!(!row_overflows(1061., 1061.5, 1061, 0));
    }

    #[test]
    fn replacement_cancel_and_every_frame_stamp_reject_stale_pixels() {
        let session = editor::blank(12, 8).unwrap();
        let dirty = session.dirty();
        let revision = session.document.revision();
        let snapshot = session.snapshot();
        let identity = FrameIdentity::new(IDS[0], 4, &snapshot, None, 2);
        let mut pane = PaneState {
            opening: true,
            serial: 4,
            expected: Some(identity.clone()),
            ..Default::default()
        };
        assert!(pane.accepts_open(4));
        assert!(!pane.accepts_open(3));
        assert!(pane.accepts_frame(&identity));
        let mut stale = identity.clone();
        stale.view += 1;
        assert!(!pane.accepts_frame(&stale));
        stale = identity.clone();
        stale.tab = IDS[1];
        assert!(!pane.accepts_frame(&stale));
        stale = identity.clone();
        stale.region.mip += 1;
        assert!(!pane.accepts_frame(&stale));
        stale = identity.clone();
        stale.preview = Some(PreviewId::new());
        assert!(!pane.accepts_frame(&stale));
        stale = identity.clone();
        stale.serial += 1;
        assert!(!pane.accepts_frame(&stale));
        pane.cancel.cancel();
        assert!(!pane.accepts_open(4));
        assert!(!pane.accepts_frame(&identity));
        pane.cancel = CancelToken::default();
        pane.serial += 1;
        pane.expected = None;
        assert!(!pane.accepts_frame(&identity));
        assert_eq!(
            session.dirty(),
            dirty,
            "comparison acceptance cannot alter dirty state"
        );
        assert_eq!(session.document.revision(), revision);
    }
}

#[cfg(test)]
mod inspection_tests {
    use super::*;
    fn close(actual: f64, expected: f64) {
        assert!((actual - expected).abs() < 1e-9, "{actual} != {expected}");
    }
    fn landscape() -> Geometry {
        Geometry {
            image: [4000, 2000],
            viewport: [800., 600.],
            gtk: 2,
        }
    }
    #[test]
    fn resize_revises_the_view_only_when_its_transform_changes() {
        let geometry = landscape();
        let resized = Geometry {
            viewport: [1000., 700.],
            ..geometry
        };
        let mut inspection = Inspection::default();
        let centered = inspection.view(geometry, 10);
        assert_eq!(inspection.resized_view(resized, centered, false), centered);

        inspection.center = [0.2, 0.5];
        let panned = inspection.view(geometry, 10);
        inspection.clamp(resized);
        let clamped = inspection.resized_view(resized, panned, false);
        assert_ne!(clamped.pan, panned.pan);
        assert_eq!(clamped.epoch, 11);

        let scaled = Geometry { gtk: 2, ..resized };
        assert_eq!(
            Inspection::default()
                .resized_view(scaled, centered, true)
                .epoch,
            11
        );
    }

    #[test]
    fn oriented_landscape_and_portrait_keep_pointer_source_and_physical_actual() {
        let g = landscape();
        let mut a = Inspection::default();
        assert_eq!(
            a.view(g, 0).rect(g.image, g.viewport, g.gtk),
            [-600., -200., 2000., 1000.]
        );
        let source = a
            .view(g, 0)
            .image_point([600., 150.], g.image, g.viewport, g.gtk);
        a.zoom(2., [0.75, 0.25], g);
        close(a.center[0], 0.55);
        close(a.center[1], 0.425);
        let after = a
            .view(g, 0)
            .image_point([600., 150.], g.image, g.viewport, g.gtk);
        close(source[0], after[0]);
        close(source[1], after[1]);
        let portrait = Geometry {
            image: [2000, 4000],
            viewport: [600., 800.],
            gtk: 1,
        };
        let mut b = Inspection::default();
        b.zoom(2., [0.75, 0.25], portrait);
        close(b.center[0], 0.5375);
        close(b.center[1], 0.475);
        close(g.fit(), 0.4);
        close(portrait.fit(), 0.2);
    }
    #[test]
    fn shared_factor_intersection_preserves_deliberate_relative_scales() {
        close(shared_factor([0.02, 32.].into_iter(), 4.), 2.);
        close(shared_factor([0.02, 32.].into_iter(), 0.1), 0.5);
        let mut a = Inspection {
            center: [0.4, 0.6],
            scale: 2.,
            fitted: false,
            actual: false,
        };
        let mut b = Inspection {
            center: [0.6, 0.4],
            scale: 4.,
            fitted: false,
            actual: false,
        };
        a.zoom(2f64.sqrt(), [0.5; 2], landscape());
        b.zoom(2f64.sqrt(), [0.5; 2], landscape());
        assert_eq!(a.center, [0.4, 0.6]);
        assert_eq!(b.center, [0.6, 0.4]);
        close(b.scale / a.scale, 2.);
    }
    #[test]
    fn normalized_pan_and_clamp_reverse_without_pointer_debt() {
        let mut a = Inspection::default();
        a.pan([-0.05, 0.05], landscape());
        assert_eq!(a.center, [0.45, 0.55]);
        let g = Geometry {
            image: [1000, 1000],
            viewport: [200., 200.],
            gtk: 1,
        };
        let mut b = Inspection::default();
        b.pan([100., 0.], g);
        close(b.center[0], 0.9);
        b.pan([-0.01, 0.], g);
        close(b.center[0], 0.89);
        let mut fit = Inspection {
            center: [0.9, 0.1],
            scale: g.fit(),
            fitted: true,
            actual: false,
        };
        fit.pan([10., 10.], g);
        assert_eq!(fit.center, [0.5; 2]);
    }
    #[test]
    fn reciprocal_overlay_mapping_and_resize_keep_membership_and_image_coverage() {
        assert_eq!(overlay_pair(0, 2, false), (0, 2));
        assert_eq!(overlay_pair(0, 2, true), (2, 0));
        let mut inspection = Inspection {
            center: [9., -9.],
            ..Default::default()
        };
        let g = landscape();
        inspection.clamp(g);
        let r = inspection.view(g, 0).rect(g.image, g.viewport, g.gtk);
        assert!(r[0] <= 0. && r[0] + r[2] >= g.viewport[0]);
        assert!(r[1] <= 0. && r[1] + r[3] >= g.viewport[1]);
        inspection.clamp(Geometry {
            viewport: [10000.; 2],
            ..g
        });
        assert_eq!(inspection.center, [0.5; 2]);
    }
    #[test]
    fn ctrl_never_inverts_independent_and_modifier_segment_has_no_replay() {
        assert!(!pane_only(true, false, false));
        assert!(pane_only(true, true, false));
        assert!(pane_only(true, false, true));
        assert!(pane_only(false, false, false));
        assert!(pane_only(false, true, false));
        let base = [Inspection::default(); 4];
        let mut d = Drag {
            last: [0.; 2],
            single: false,
            base,
        };
        assert_eq!(d.advance([20., 5.], false, base), [20., 5.]);
        let mut current = base;
        current[0].center = [0.4, 0.6];
        assert_eq!(d.advance([23., 7.], true, current), [3., 2.]);
        assert_eq!(d.base, current);
        assert_eq!(d.advance([25., 6.], false, current), [2., -1.]);
        assert_eq!(
            d.base[0].center,
            [0.4, 0.6],
            "Escape restores the current segment base, rather than the pre-Ctrl transform"
        );
    }
}
