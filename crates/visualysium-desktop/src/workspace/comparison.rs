//! Route-local inspection of two to four pinned candidates on the bounded worker.
use super::*;
use crate::view::{RenderRegion, View};

const IDS: [u64; 4] = [u64::MAX - 3, u64::MAX - 4, u64::MAX - 5, u64::MAX - 6];
type HistogramBins = [u32; 64];

fn preview_histogram(bytes: &[u8], stride: usize, width: usize, height: usize) -> HistogramBins {
    let mut bins = [0; 64];
    for row in bytes.chunks(stride).take(height) {
        for pixel in row.chunks_exact(4).take(width) {
            if pixel[3] != 0 {
                let luma = (54 * usize::from(pixel[0])
                    + 183 * usize::from(pixel[1])
                    + 19 * usize::from(pixel[2]))
                    >> 10;
                bins[luma] += 1;
            }
        }
    }
    bins
}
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
    cancel: CancelToken,
    snapshot: Option<DocumentSnapshot>,
    viewing: Option<ViewingTab>,
    preview: Option<PreviewId>,
    expected: Option<FrameIdentity>,
    view: View,
    inspection: Inspection,
    initial_fit: bool,
    texture: Option<gdk::Texture>,
    histogram_cache: Option<(gdk::Texture, HistogramBins)>,
    dimensions: Option<[u32; 2]>,
    region: Option<RenderRegion>,
    shown: String,
    shown_view: View,
    showing_previous_choice: bool,
    opening: bool,
    pending: bool,
    published: u64,
    error: Option<String>,
}
impl PaneState {
    fn histogram(&mut self) -> Option<HistogramBins> {
        if self.showing_previous_choice || self.error.is_some() || self.opening {
            return None;
        }
        let texture = if let Some(view) = &self.viewing {
            &view.fit
        } else {
            let dimensions = self.dimensions?;
            if self.region?.roi != RenderRegion::full(dimensions).roi {
                return None;
            }
            self.texture.as_ref()?
        };
        if let Some((cached, bins)) = &self.histogram_cache {
            if cached == texture {
                return Some(*bins);
            }
        }
        let (width, height) = (texture.width() as usize, texture.height() as usize);
        if width.saturating_mul(height) > 4_194_304 {
            return None;
        }
        let mut download = gdk::TextureDownloader::new(texture);
        download.set_format(gdk::MemoryFormat::R8g8b8a8);
        let (bytes, stride) = download.download_bytes();
        let bins = preview_histogram(&bytes, stride, width, height);
        self.histogram_cache = Some((texture.clone(), bins));
        Some(bins)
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
    active_cue: gtk::Label,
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
        button.set_tooltip_text(Some(label));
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
    adjustment.connect_changed(move |adjustment| {
        if let (Some(bar), Some(row)) = (bar_ref.upgrade(), row.upgrade()) {
            let (_, natural, _, _) = row.measure(gtk::Orientation::Horizontal, -1);
            let overflow = natural > bar.width() && bar.width() > 0;
            if let (Some(back), Some(forward)) = (bar.first_child(), bar.last_child()) {
                back.set_visible(overflow);
                forward.set_visible(overflow);
            }
            let row = row.downgrade();
            let adjustment = adjustment.downgrade();
            glib::idle_add_local_once(move || {
                let (Some(row), Some(adjustment)) = (row.upgrade(), adjustment.upgrade()) else {
                    return;
                };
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
        }
        update_edges(adjustment);
    });
    bar
}
pub(super) struct Comparison {
    pub root: gtk::Box,
    pub panes: [Pane; 4],
    grid: gtk::Grid,
    pub topbar: gtk::Box,
    back: gtk::Button,
    targets: gtk::Box,
    hud: gtk::Box,
    policy: gtk::Label,
    linked: gtk::ToggleButton,
    names: gtk::CheckButton,
    smoothing: gtk::CheckButton,
    details: gtk::CheckButton,
    histogram: gtk::CheckButton,
    histogram_plot: gtk::DrawingArea,
    histogram_bins: Rc<Cell<HistogramBins>>,
    info: gtk::Label,
    info_scroll: gtk::ScrolledWindow,
    pub(super) percent: gtk::SpinButton,
    syncing: Cell<bool>,
    temporary_single: Cell<bool>,
    overlay: gtk::ToggleButton,
    overlay_reverse: gtk::ToggleButton,
    overlay_divider: gtk::Separator,
    overlay_group: gtk::Box,
    opacity: gtk::Scale,
    opacity_value: gtk::Label,
    frozen: RefCell<Vec<PathBuf>>,
    count: Cell<usize>,
    pub(super) fullscreen: Cell<bool>,
    layout: Cell<(usize, bool, usize)>,
    drag: RefCell<Option<Drag>>,
    pub(super) active: Cell<usize>,
}
impl Comparison {
    fn overlay_active(&self) -> bool {
        self.overlay.is_active() || self.overlay_reverse.is_active()
    }

    fn overlay_ready(&self) -> bool {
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
        let back = gtk::Button::with_label("Back to Browser");
        let back_content = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        back_content.append(&gtk::Image::from_icon_name("go-previous-symbolic"));
        back_content.append(&gtk::Label::new(Some("Back to Browser")));
        back.set_child(Some(&back_content));
        back.update_property(&[gtk::accessible::Property::Label("Back to Browser")]);
        back.set_widget_name("comparison-return");
        tools.append(&back);
        let linked = gtk::ToggleButton::new();
        let link_content = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        link_content.append(&gtk::Image::from_icon_name("insert-link-symbolic"));
        link_content.append(&gtk::Label::new(Some("Link views")));
        linked.set_child(Some(&link_content));
        linked.set_active(true);
        linked.set_widget_name("comparison-linked");
        tools.append(&linked);
        linked.set_tooltip_text(Some(
            "Link zoom and pan · hold Ctrl to operate on one image",
        ));
        linked.update_property(&[gtk::accessible::Property::Label("Link views")]);
        let policy = gtk::Label::new(Some("Linked"));
        policy.set_widget_name("comparison-policy");
        policy.add_css_class("comparison-policy");
        policy.set_width_chars("Ctrl · This pane".chars().count() as i32);
        let help = "Hold Ctrl to zoom or pan one image. Linked view does not do pixel alignment.";
        policy.set_tooltip_text(Some(help));
        policy.update_property(&[gtk::accessible::Property::Description(help)]);
        tools.append(&policy);
        let targets = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        for slot in 0..4 {
            let b = gtk::Button::with_label(&(slot + 1).to_string());
            b.set_widget_name(&format!("comparison-slot-{}", slot + 1));
            b.set_tooltip_text(Some(&format!("Select image {}", slot + 1)));
            targets.append(&b);
        }
        let names = gtk::CheckButton::with_label("Filenames");
        names.set_active(true);
        let details = gtk::CheckButton::with_label("EXIF");
        details.set_tooltip_text(Some("Properties and EXIF for the active image"));
        let histogram = gtk::CheckButton::with_label("Histogram");
        let smoothing = gtk::CheckButton::with_label("Smoothing");
        smoothing.set_tooltip_text(Some("Smooth preview interpolation"));
        smoothing.set_active(true);
        let overlay = gtk::ToggleButton::with_label("R→L");
        overlay.set_widget_name("comparison-overlay-right");
        overlay.set_tooltip_text(Some(
            "Overlay the right image on the left image; no pixel alignment",
        ));
        overlay.update_property(&[gtk::accessible::Property::Label("Right over left")]);
        let overlay_reverse = gtk::ToggleButton::with_label("L→R");
        overlay_reverse.set_widget_name("comparison-overlay-left");
        overlay_reverse.set_tooltip_text(Some(
            "Overlay the left image on the right image; no pixel alignment",
        ));
        overlay_reverse.update_property(&[gtk::accessible::Property::Label("Left over right")]);
        let directions = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        directions.add_css_class("linked");
        directions.append(&overlay_reverse);
        directions.append(&overlay);
        let overlay_divider = gtk::Separator::new(gtk::Orientation::Vertical);
        tools.append(&overlay_divider);
        let overlay_group = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        overlay_group.set_widget_name("comparison-overlay-group");
        overlay_group.append(&directions);
        overlay_group.append(&gtk::Label::new(Some("Overlay Opacity")));
        let opacity = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0., 100., 1.);
        opacity.set_widget_name("comparison-overlay-opacity");
        opacity.set_width_request(96);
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
        overlay_group.append(&opacity);
        let opacity_value = gtk::Label::new(Some("100%"));
        opacity_value.set_widget_name("comparison-overlay-opacity-value");
        opacity_value.set_width_chars(4);
        overlay_group.append(&opacity_value);
        tools.append(&overlay_group);
        tools.append(&gtk::Separator::new(gtk::Orientation::Vertical));
        for (name, check) in [
            ("comparison-filenames", &names),
            ("comparison-exif", &details),
            ("comparison-histogram", &histogram),
            ("comparison-smoothing", &smoothing),
        ] {
            check.set_widget_name(name);
            tools.append(check);
        }
        let topbar = scrollable_row(&tools, "comparison-topbar");
        topbar.add_css_class("secondary-action-bar");
        topbar.set_visible(false);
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
            let pane = gtk::Box::new(gtk::Orientation::Vertical, 4);
            pane.set_hexpand(true);
            pane.set_vexpand(true);
            pane.add_css_class("comparison-pane");
            let label = gtk::Label::new(None);
            label.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
            label.set_width_chars(1);
            label.set_max_width_chars(36);
            label.set_xalign(0.);
            label.add_css_class("comparison-label");
            let heading = gtk::Box::new(gtk::Orientation::Horizontal, 4);
            heading.add_css_class("comparison-heading");
            heading.append(&gtk::Label::new(Some(&(side + 1).to_string())));
            let active_cue = gtk::Label::new(Some("Active"));
            active_cue.add_css_class("comparison-policy");
            heading.append(&active_cue);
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
            pane.append(&canvas);
            let footer = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            footer.add_css_class("comparison-facts");
            let facts = gtk::Label::new(None);
            facts.set_widget_name(&format!("comparison-pane-{}-facts", side + 1));
            facts.set_xalign(0.);
            facts.set_hexpand(true);
            facts.set_ellipsize(gtk::pango::EllipsizeMode::End);
            footer.append(&facts);
            pane.append(&footer);
            grid.attach(&pane, side as i32, 0, 1, 1);
            Pane {
                root: pane,
                canvas,
                label,
                active_cue,
                facts,
                state: RefCell::new(PaneState::default()),
                size: Cell::new((0, 0, 0)),
                grid_size: Cell::new((0, 0, 0)),
                pointer: Cell::new([0.5; 2]),
            }
        });
        let stage = gtk::Box::new(gtk::Orientation::Vertical, 0);
        stage.append(&grid);
        let info = gtk::Label::new(None);
        info.set_wrap(true);
        info.set_selectable(true);
        let info_content = gtk::Box::new(gtk::Orientation::Vertical, 4);
        info_content.append(&info);
        let histogram_plot = gtk::DrawingArea::new();
        histogram_plot.set_widget_name("comparison-histogram-plot");
        histogram_plot.set_content_height(56);
        histogram_plot.set_halign(gtk::Align::Center);
        histogram_plot.set_content_width(256);
        histogram_plot.set_visible(false);
        histogram_plot.update_property(&[gtk::accessible::Property::Label(
            "Whole-image preview luminance histogram",
        )]);
        let histogram_bins = Rc::new(Cell::new([0; 64]));
        let plotted = histogram_bins.clone();
        histogram_plot.set_draw_func(move |plot, cairo, width, height| {
            let bins = plotted.get();
            let peak = f64::from(bins.iter().copied().max().unwrap_or(0).max(1));
            let bar = f64::from(width) / bins.len() as f64;
            let ink = plot.color();
            cairo.set_source_rgb(
                f64::from(ink.red()),
                f64::from(ink.green()),
                f64::from(ink.blue()),
            );
            for (index, count) in bins.into_iter().enumerate() {
                let extent = f64::from(height) * f64::from(count) / peak;
                cairo.rectangle(index as f64 * bar, f64::from(height) - extent, bar, extent);
            }
            let _ = cairo.fill();
        });
        info_content.append(&histogram_plot);
        let info_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .max_content_height(120)
            .visible(false)
            .child(&info_content)
            .build();
        stage.append(&info_scroll);
        let overlay_host = gtk::Overlay::new();
        overlay_host.set_vexpand(true);
        overlay_host.set_child(Some(&stage));
        root.append(&overlay_host);
        let shelf = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        shelf.set_widget_name("comparison-zoom-bar");
        shelf.add_css_class("comparison-hud");
        shelf.set_halign(gtk::Align::Center);
        shelf.append(&targets);
        let percent = gtk::SpinButton::with_range(1., 6400., 1.);
        percent.set_widget_name("comparison-percent");
        percent.set_value(100.);
        percent.update_property(&[gtk::accessible::Property::Label(
            "Active image zoom percent",
        )]);
        shelf.append(&percent);
        shelf.append(&gtk::Label::new(Some("%")));
        // Keep one native percentage model and its accessible −/+ pair.
        let mut child = percent.first_child();
        while let Some(widget) = child {
            child = widget.next_sibling();
            if widget.has_css_class("down") {
                widget.set_widget_name("comparison-out");
            } else if widget.has_css_class("up") {
                widget.set_widget_name("comparison-in");
            }
        }
        shelf.append(&gtk::Separator::new(gtk::Orientation::Vertical));
        for (name, text) in [
            ("fit", "Fit"),
            ("actual", "100%"),
            ("fullscreen", "Fullscreen"),
        ] {
            let b = gtk::Button::with_label(text);
            b.set_widget_name(&format!("comparison-{name}"));
            b.set_tooltip_text(Some(text));
            b.update_property(&[gtk::accessible::Property::Label(text)]);
            if name == "fullscreen" {
                b.set_icon_name("view-fullscreen-symbolic");
            }
            shelf.append(&b);
        }
        root.append(&shelf);
        Self {
            root,
            panes,
            grid,
            topbar,
            back,
            targets,
            hud: shelf,
            policy,
            linked,
            names,
            smoothing,
            details,
            histogram,
            histogram_plot,
            histogram_bins,
            info,
            info_scroll,
            percent,
            syncing: Cell::new(false),
            temporary_single: Cell::new(false),
            overlay,
            overlay_reverse,
            overlay_divider,
            overlay_group,
            opacity,
            opacity_value,
            frozen: RefCell::new(Vec::new()),
            count: Cell::new(2),
            fullscreen: Cell::new(false),
            layout: Cell::new((0, false, 0)),
            drag: RefCell::new(None),
            active: Cell::new(0),
        }
    }
}
impl Workspace {
    pub(super) fn connect_comparison(self: &Rc<Self>) {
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
                    ui.comparison.active.set(side);
                    ui.sync_comparison();
                }
            });
            pane.label.add_controller(header);
            let heading = pane
                .label
                .parent()
                .and_downcast::<gtk::Box>()
                .expect("comparison heading");
            let controls = gtk::Box::new(gtk::Orientation::Vertical, 4);
            for (id, text) in [
                ("choose", "Replace…"),
                ("retry", "Retry"),
                ("cancel", "Cancel pending load"),
                ("remove", "Remove from comparison"),
                ("candidate-prev", "Previous candidate"),
                ("candidate-next", "Next candidate"),
                ("delete", "Delete file…"),
                ("full", "Fullscreen"),
            ] {
                let b = gtk::Button::with_label(text);
                b.set_widget_name(&format!("comparison-pane-{}-{id}", side + 1));
                if id == "full" {
                    b.set_icon_name("view-fullscreen-symbolic");
                }
                if id == "delete" {
                    b.set_icon_name("user-trash-symbolic");
                }
                b.update_property(&[gtk::accessible::Property::Label(&format!(
                    "{text} · image {}",
                    side + 1
                ))]);
                b.set_tooltip_text(Some(&format!("{text} · image {}", side + 1)));
                let weak = Rc::downgrade(self);
                b.connect_clicked(move |_| {
                    if let Some(ui) = weak.upgrade() {
                        ui.comparison.active.set(side);
                        match id {
                            "choose" => ui.comparison_choose_dialog(side),
                            "retry" => {
                                let path = ui.comparison.panes[side].state.borrow().path.clone();
                                if let Some(path) = path {
                                    ui.choose_comparison(side, path);
                                }
                            }
                            "cancel" => {
                                ui.worker.borrow_mut().cancel_tab(IDS[side]);
                                let mut state=ui.comparison.panes[side].state.borrow_mut();
                                state.cancel.cancel();state.serial+=1;state.expected=None;state.opening=false;state.pending=false;
                                state.error=Some("Cancelled · valid pixels retained; Retry or Replace to continue".into());
                                drop(state);ui.sync_comparison();
                            }
                            "remove" => ui.comparison_remove(side, "Removed from comparison"),
                            "delete" => ui.comparison_delete(side),
                            "candidate-prev" | "candidate-next" => {
                                if let Some(path) =
                                    ui.comparison_candidate_path(side, id == "candidate-next")
                                {
                                    ui.choose_comparison(side, path);
                                }
                            }
                            _ => ui.comparison_fullscreen(true),
                        }
                    }
                });
                if ["full", "delete"].contains(&id) {
                    heading.append(&b);
                } else {
                    controls.append(&b);
                }
            }
            let menu = gtk::MenuButton::builder()
                .icon_name("open-menu-symbolic")
                .build();
            menu.set_tooltip_text(Some(&format!("Image {} actions", side + 1)));
            let popover = gtk::Popover::new();
            popover.set_child(Some(&controls));
            menu.set_popover(Some(&popover));
            heading.append(&menu);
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
            let weak = Rc::downgrade(self);
            drag.connect_drag_begin(move |g, _, _| {
                if let Some(ui) = weak.upgrade() {
                    if ![1, 3].contains(&g.current_button()) {
                        g.set_state(gtk::EventSequenceState::Denied);
                        return;
                    }
                    ui.comparison.active.set(side);
                    ui.comparison.panes[side].canvas.grab_focus();
                    if !ui.comparison_geometry(side).is_some_and(|geometry| {
                        ui.comparison.panes[side].state.borrow().view.can_pan(
                            geometry.image,
                            geometry.viewport,
                            geometry.gtk,
                        )
                    }) {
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
            drag.connect_drag_update(move |g, x, y| {
                if let Some(ui) = weak.upgrade() {
                    let canvas = &ui.comparison.panes[side].canvas;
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
            drag.connect_drag_end(move |_, _, _| {
                if let Some(ui) = weak.upgrade() {
                    ui.comparison_reset_drag();
                }
            });
            let weak = Rc::downgrade(self);
            drag.connect_cancel(move |_, _| {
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
                    return false;
                }
                ui.comparison.active.set(side);
                ui.choose_comparison(side, paths[0].clone());
                true
            });
            pane.canvas.add_controller(drop);
        }
        // Buttons keep the remembered pane even while a native field owns focus.
        let weak = Rc::downgrade(self);
        self.comparison.back.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.set_mode("browser");
            }
        });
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
    pub(super) fn compare_selected(self: &Rc<Self>) {
        let paths = self.browser.selected_images();
        if !(2..=4).contains(&paths.len()) {
            self.message("Select 2–4 files to compare. More than four are never truncated.");
            return;
        }
        self.comparison_reset_interaction();
        self.comparison
            .frozen
            .replace(self.browser.comparison_candidates());
        self.comparison.count.set(paths.len());
        self.comparison.active.set(0);
        self.comparison.linked.set_active(true);
        for pane in &self.comparison.panes {
            pane.state.borrow_mut().inspection = Inspection::default();
        }
        for side in 0..4 {
            if let Some(path) = paths.get(side) {
                self.choose_comparison(side, path.clone());
            } else {
                self.comparison_remove(side, "Choose a photograph");
            }
        }
        self.set_mode("compare");
        self.sync_comparison();
    }
    fn comparison_choose_dialog(self: &Rc<Self>, side: usize) {
        self.comparison_reset_interaction();
        let dialog = gtk::FileDialog::builder()
            .title(format!(
                "{} image {}",
                if side >= self.comparison.count.get()
                    || self.comparison.panes[side].state.borrow().path.is_none()
                {
                    "Add"
                } else {
                    "Replace"
                },
                side + 1
            ))
            .modal(true)
            .build();
        let weak = Rc::downgrade(self);
        dialog.open(
            Some(&self.window),
            None::<&gio::Cancellable>,
            move |result| {
                if let Some(ui) = weak.upgrade() {
                    match result {
                        Ok(file) => {
                            if let Some(path) = file.path() {
                                ui.choose_comparison(side, path);
                            }
                        }
                        Err(e)
                            if e.matches(gtk::DialogError::Dismissed)
                                || e.matches(gtk::DialogError::Cancelled) => {}
                        Err(e) => ui.message(&format!("Comparison chooser: {e}")),
                    }
                }
            },
        );
    }
    fn choose_comparison(self: &Rc<Self>, side: usize, path: PathBuf) {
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
                t.session
                    .as_ref()
                    .map(|s| (s.snapshot(), s.preview.as_ref().map(|p| p.preview)))
            });
        let snapshot = pinned.as_ref().map(|(snapshot, _)| snapshot.clone());
        let view_task = self.view_open_task(path.clone(), false);
        let direct_view = matches!(&view_task, Task::ViewOpen { .. });
        let (ticket, cancel) = {
            let mut state = self.comparison.panes[side].state.borrow_mut();
            state.cancel.cancel();
            state.cancel = CancelToken::default();
            state.serial += 1;
            state.path = Some(path.clone());
            state.histogram_cache = None;
            state.source = if snapshot.is_some() || direct_view {
                None
            } else {
                SourceStamp::read(&path)
            };
            state.snapshot = snapshot.clone();
            state.viewing = None;
            state.preview = pinned.and_then(|(_, preview)| preview);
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
    fn comparison_candidate_path(&self, side: usize, forward: bool) -> Option<PathBuf> {
        let frozen = self.comparison.frozen.borrow();
        let path = self.comparison.panes[side].state.borrow().path.clone()?;
        let at = frozen.iter().position(|p| *p == path)?;
        let mut candidates = frozen
            .iter()
            .enumerate()
            .filter(|(i, _)| if forward { *i > at } else { *i < at })
            .filter(|(_, path)| {
                !self
                    .comparison
                    .panes
                    .iter()
                    .enumerate()
                    .any(|(other, pane)| {
                        other != side && pane.state.borrow().path.as_ref() == Some(*path)
                    })
            });
        if forward {
            candidates.next()
        } else {
            candidates.next_back()
        }
        .map(|(_, path)| path.clone())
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
            {
                let mut state = self.comparison.panes[i].state.borrow_mut();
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
                state.view = state.inspection.view(geometry, state.view.epoch + 1);
                if state.snapshot.is_none() {
                    state.shown_view = state.view;
                }
            }
            self.schedule_comparison(i, false);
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
            state.cancel.cancel();
            state.cancel = CancelToken::default();
            state.serial += 1;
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
            if fitted || available >= zoom.min(1.0) {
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
            state.cancel.cancel();
            state.pending = needs_detail;
            if !state.pending {
                return;
            }
            state.cancel = CancelToken::default();
            state.serial += 1;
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
        match done.completion {
            Completion::Open(result) => {
                if !state.accepts_open(done.ticket) {
                    return;
                }
                state.opening = false;
                if state.source.is_some()
                    && state.path.as_ref().and_then(|p| SourceStamp::read(p)) != state.source
                {
                    state.error = Some("The source changed or vanished while opening. Retained pixels are from the previous choice. Retry to import the new file.".into());
                } else {
                    match result {
                        Ok(Opened::Editable(session)) => {
                            state.snapshot = Some(session.snapshot());
                            state.preview = session.preview.as_ref().map(|p| p.preview);
                            state.error = None;
                            render = true;
                        }
                        Ok(Opened::Viewing(photo)) => {
                            let viewing::ViewedPhoto { source, fit, .. } = *photo;
                            let dimensions = source.dimensions;
                            let fit: gdk::Texture = fit.texture().upcast();
                            state.texture = Some(fit.clone());
                            state.viewing = Some(ViewingTab {
                                source,
                                fit,
                                requested: None,
                                preparing: None,
                            });
                            opening = true;
                            state.dimensions = Some(dimensions);
                            state.region = None;
                            state.shown = format!(
                                "{} · {} × {}",
                                state.path.as_ref().expect("source").display(),
                                dimensions[0],
                                dimensions[1]
                            );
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
                            frame,
                            dimensions,
                            reason,
                        }) => {
                            state.texture = Some(frame.texture().upcast());
                            state.dimensions = Some(dimensions);
                            state.region = Some(RenderRegion::full(dimensions));
                            state.shown = format!(
                                "{} · {reason}",
                                state.path.as_ref().expect("source").display()
                            );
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
                        Some("Source changed or vanished. Retry to import it again.".into());
                    drop(state);
                    self.sync_comparison();
                    return;
                }
                state.pending = false;
                match frames {
                    Ok((frame, _)) => {
                        state.texture = Some(frame.texture().upcast());
                        let c = state.snapshot.as_ref().expect("snapshot").state.canvas();
                        let d = [c.width, c.height];
                        state.dimensions = Some(d);
                        state.region = Some(identity.region);
                        state.shown = format!(
                            "{} · {} × {} · pinned current snapshot",
                            state.path.as_ref().expect("source").display(),
                            d[0],
                            d[1]
                        );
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
        drop(state);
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
        self.sync_comparison_policy();
        let has_pair = comparison.count.get() == 2;
        if !has_pair {
            self.reset_comparison_overlay();
            if comparison.overlay_group.focus_child().is_some() {
                comparison.linked.grab_focus();
            }
        }
        comparison.overlay_group.set_visible(has_pair);
        comparison.overlay_group.set_sensitive(has_pair);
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
                .unwrap_or_else(|| "Choose a photograph".into());
            let status = state.error.as_deref().unwrap_or(if state.opening {
                "Opening…"
            } else if state.pending {
                "Preview pending…"
            } else {
                ""
            });
            let active = if i == side { " · Active image" } else { "" };
            let dimensions = state.dimensions.map_or_else(
                || "Dimensions unknown".into(),
                |d| format!("{} × {}", d[0], d[1]),
            );
            let shown_scale = state.display_view().zoom * 100.;
            pane.facts.set_text(&format!(
                "{}{shown_scale:.0}% · {dimensions}{}",
                if state.inspection.fitted && !state.showing_previous_choice {
                    "Fit · "
                } else {
                    ""
                },
                if state.showing_previous_choice {
                    " · Previous image"
                } else if state.opening || state.pending {
                    " · Updating…"
                } else if state.error.is_some() {
                    " · Preview unavailable"
                } else {
                    ""
                },
            ));
            pane.active_cue.set_visible(i == side);
            pane.label.set_text(&format!(
                "{}{}",
                if comparison.names.is_active() {
                    name.clone()
                } else {
                    String::new()
                },
                if status.is_empty() {
                    String::new()
                } else {
                    format!(" · {status}")
                }
            ));
            pane.label.set_tooltip_text(Some(&format!(
                "{}\n{status}\n{}",
                state
                    .path
                    .as_ref()
                    .map_or_else(|| "No source".into(), |p| p.display().to_string()),
                state.shown
            )));
            pane.canvas
                .update_property(&[gtk::accessible::Property::Label(&format!(
                    "Image {}{active} · {} · {status}",
                    i + 1,
                    state
                        .path
                        .as_ref()
                        .map_or_else(|| name.clone(), |p| p.display().to_string())
                ))]);
            let heading = pane.label.parent().expect("comparison heading");
            let mut control = heading.first_child();
            while let Some(widget) = control {
                control = widget.next_sibling();
                if widget.widget_name().ends_with("-delete") {
                    widget.set_sensitive(state.path.is_some());
                    let title = format!(
                        "Delete file {}…",
                        state
                            .path
                            .as_ref()
                            .map_or_else(|| name.clone(), |p| p.display().to_string())
                    );
                    widget.set_tooltip_text(Some(&title));
                    widget.update_property(&[gtk::accessible::Property::Label(&title)]);
                }
            }
            if i == side {
                pane.root.add_css_class("active");
            } else {
                pane.root.remove_css_class("active");
            }
            for widget in instruments::widgets(pane.root.upcast_ref()) {
                if widget.widget_name().ends_with("-retry")
                    || widget.widget_name().ends_with("-remove")
                {
                    widget.set_sensitive(state.path.is_some());
                }
                if widget.widget_name().ends_with("-cancel") {
                    widget.set_sensitive(state.opening || state.pending);
                }
                if widget.widget_name().ends_with("-candidate-prev") {
                    widget.set_sensitive(self.comparison_candidate_path(i, false).is_some());
                }
                if widget.widget_name().ends_with("-candidate-next") {
                    widget.set_sensitive(self.comparison_candidate_path(i, true).is_some());
                }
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
                    button.set_tooltip_text(Some(title));
                    button.update_property(&[gtk::accessible::Property::Label(title)]);
                }
            }
        }
        let mut state = comparison.panes[side].state.borrow_mut();
        comparison.syncing.set(true);
        comparison.percent.set_value(state.inspection.scale * 100.);
        comparison.syncing.set(false);
        comparison
            .info_scroll
            .set_visible(comparison.details.is_active() || comparison.histogram.is_active());
        let dimension = state
            .dimensions
            .map_or_else(|| "Unknown".into(), |d| format!("{} × {}", d[0], d[1]));
        let bytes = state
            .path
            .as_ref()
            .and_then(|p| std::fs::metadata(p).ok())
            .map_or_else(|| "Unknown".into(), |m| format!("{} bytes", m.len()));
        let mut facts = format!("Image {}", side + 1);
        if comparison.details.is_active() {
            facts.push_str(&format!(" · {}\nDimensions: {dimension} · File size: {bytes}\nSource: {} · EXIF camera / exposure: Unknown",state.path.as_ref().map_or_else(||"Unknown".into(),|p|p.display().to_string()),if state.snapshot.is_some(){"Current document snapshot"}else if state.texture.is_some(){"Read-only preview"}else{"Unknown"}));
        }
        let bins = comparison
            .histogram
            .is_active()
            .then(|| state.histogram())
            .flatten();
        comparison.histogram_plot.set_visible(bins.is_some());
        if let Some(bins) = bins {
            comparison.histogram_bins.set(bins);
            comparison.histogram_plot.queue_draw();
            let total: u32 = bins.iter().sum();
            if total == 0 {
                facts.push_str("\nWhole-image histogram: No visible preview pixels");
            } else {
                let dark: u32 = bins[..21].iter().sum();
                let light: u32 = bins[43..].iter().sum();
                facts.push_str(&format!(
                    "\nWhole-image preview luminance: {:.0}% dark · {:.0}% midtone · {:.0}% light",
                    100. * f64::from(dark) / f64::from(total),
                    100. * f64::from(total - dark - light) / f64::from(total),
                    100. * f64::from(light) / f64::from(total)
                ));
            }
        } else if comparison.histogram.is_active() {
            facts.push_str(if state.opening || state.pending {
                "\nWhole-image histogram: Updating…"
            } else {
                "\nWhole-image histogram: Unavailable"
            });
        }
        comparison.info.set_text(&facts);
        if self.pages.visible_child_name().as_deref() == Some("compare") {
            for (id, action) in self.actions.borrow().iter() {
                match id.as_str() {
                    "properties" => action.set_state(&comparison.details.is_active().to_variant()),
                    "histogram" => action.set_state(&comparison.histogram.is_active().to_variant()),
                    _ => {}
                }
            }
        }
        drop(state);
        let overlay_on = has_pair && comparison.overlay_active();
        let overlay_ready = overlay_on && comparison.overlay_ready();
        if comparison.opacity.has_focus() && !overlay_ready {
            comparison.overlay_reverse.grab_focus();
        }
        comparison.opacity.set_sensitive(overlay_ready);
        if overlay_ready {
            let rtl = comparison.grid.direction() == gtk::TextDirection::Rtl;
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
        if self.pages.visible_child_name().as_deref() == Some("compare") {
            self.status.set_text(&self.comparison_status());
        }
    }
    fn reset_comparison_overlay(&self) {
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
        let active = comparison.panes[comparison.active.get()]
            .state
            .borrow()
            .inspection;
        let mixed = comparison.linked.is_active()
            && active.fitted
            && scales.clone().all(|inspection| inspection.fitted)
            && scales.any(|inspection| (inspection.scale - active.scale).abs() > 0.00001);
        format!(
            "{} · Active image {} · View only · no pixel alignment{}{}",
            comparison.policy.text(),
            comparison.active.get() + 1,
            if mixed { " · Fit scales differ" } else { "" },
            if comparison.count.get() == 2
                && comparison.overlay_active()
                && !comparison.overlay_ready()
            {
                " · Overlay waiting for two ready images"
            } else {
                ""
            },
        )
    }
    pub(super) fn comparison_pulse(self: &Rc<Self>) {
        if self.pages.visible_child_name().as_deref() != Some("compare") {
            return;
        }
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
    pub(super) fn comparison_view_reason(&self) -> Option<String> {
        self.comparison_geometry(self.comparison.active.get())
            .is_none()
            .then(|| "Choose a photograph for this numbered pane first.".into())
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
        self.comparison_reset_drag();
    }
    fn comparison_reset_drag(&self) {
        self.comparison.drag.borrow_mut().take();
        self.sync_comparison();
    }
    pub(super) fn comparison_escape(self: &Rc<Self>) -> bool {
        let gesture = self.comparison.drag.borrow_mut().take();
        if let Some(d) = gesture {
            self.sync_comparison_policy();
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
        self.set_mode("browser");
        true
    }
    pub(super) fn comparison_fullscreen(self: &Rc<Self>, enabled: bool) {
        self.comparison_reset_interaction();
        self.comparison.fullscreen.set(enabled);
        self.header.set_visible(!enabled);
        if let Some(host) = self.header.parent() {
            host.set_visible(!enabled);
        }
        self.comparison
            .topbar
            .set_visible(!enabled && self.pages.visible_child_name().as_deref() == Some("compare"));
        if enabled {
            self.window.fullscreen();
        } else {
            self.window.unfullscreen();
        }
        self.sync_comparison();
        self.comparison.panes[self.comparison.active.get()]
            .canvas
            .grab_focus();
    }
    pub(super) fn comparison_modifier_released(&self) {
        self.comparison_control_modifier(false);
    }
    pub(super) fn comparison_control_modifier(&self, down: bool) {
        self.comparison.temporary_single.set(down);
        self.sync_comparison_policy();
    }
    fn sync_comparison_policy(&self) {
        let comparison = &self.comparison;
        let gesture = comparison
            .drag
            .borrow()
            .as_ref()
            .is_some_and(|drag| drag.single);
        comparison
            .policy
            .set_text(if !comparison.linked.is_active() {
                "Independent"
            } else if comparison.temporary_single.get() {
                "Ctrl · This pane"
            } else if gesture {
                "This pane"
            } else {
                "Linked"
            });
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
        let side = self.comparison.active.get();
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
            gdk::Key::Delete if !self.comparison.panes.iter().any(|p| p.canvas.has_focus()) => {
                false
            }
            gdk::Key::Return | gdk::Key::KP_Enter | gdk::Key::F11 => {
                self.comparison_fullscreen(!self.comparison.fullscreen.get());
                true
            }
            gdk::Key::Delete => {
                self.comparison_delete(side);
                true
            }
            _ => false,
        }
    }
    fn comparison_remove(&self, side: usize, reason: &str) {
        self.reset_comparison_overlay();
        self.worker.borrow_mut().cancel_tab(IDS[side]);
        let mut state = self.comparison.panes[side].state.borrow_mut();
        state.cancel.cancel();
        let serial = state.serial + 1;
        *state = PaneState {
            serial,
            error: Some(reason.into()),
            ..Default::default()
        };
        drop(state);
        self.sync_comparison();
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
        true
    }
    fn comparison_delete(self: &Rc<Self>, side: usize) {
        if self.text_dirty.get() && !self.resolving_text.get() {
            let weak = Rc::downgrade(self);
            self.resolve_text(move || {
                if let Some(ui) = weak.upgrade() {
                    ui.comparison_delete(side);
                }
            });
            return;
        }
        self.comparison_delete_review(side, false);
    }
    fn comparison_delete_review(self: &Rc<Self>, side: usize, reviewed: bool) {
        self.comparison_reset_interaction();
        let Some(path) = self.comparison.panes[side].state.borrow().path.clone() else {
            return;
        };
        let dirty_id = self
            .tabs
            .borrow()
            .items
            .iter()
            .find(|t| t.source.as_ref() == Some(&path) && t.dirty())
            .map(|t| t.id);
        let dirty = dirty_id.is_some();
        if dirty && !reviewed {
            let review = adw::MessageDialog::new(
                Some(&self.window),
                Some("Review unsaved document"),
                Some(&format!(
                    "{}\nAn open editable document has unsaved work. Save it before deleting, keep it open and continue, or cancel.",
                    path.display()
                )),
            );
            review.add_responses(&[
                ("cancel", "Cancel"),
                ("save", "Save document…"),
                ("keep", "Keep document open and continue"),
            ]);
            review.set_default_response(Some("cancel"));
            review.set_close_response("cancel");
            let weak = Rc::downgrade(self);
            review.connect_response(None, move |_, response| {
                if let Some(ui) = weak.upgrade() {
                    match response {
                        "save" => {
                            if let Some(id) = dirty_id {
                                ui.save_tab(id, false);
                                ui.message("Finish saving, then choose Delete file again to review the named source.");
                            }
                        }
                        "keep" => ui.comparison_delete_review(side, true),
                        _ => {}
                    }
                }
            });
            review.present();
            return;
        }
        let dialog = adw::MessageDialog::new(
            Some(&self.window),
            Some("Permanently delete this file?"),
            Some(&format!(
                "{}\nThis permanently removes the file. The numbered slot remains.{}",
                path.display(),
                if dirty {
                    "\nAn open document has unsaved changes. Continuing keeps the editable document and its unsaved work open; its source will be missing."
                } else {
                    "\nAny open document remains editable."
                }
            )),
        );
        dialog.add_responses(&[("cancel", "Cancel"), ("delete", "Permanently delete file")]);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        dialog.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
        let stamp = SourceStamp::read(&path);
        let serial = self.comparison.panes[side].state.borrow().serial;
        let weak = Rc::downgrade(self);
        dialog.connect_response(None, move |_, response| {
            if response != "delete" { return; }
            if let Some(ui) = weak.upgrade() {
                let current = ui.comparison.panes[side].state.borrow();
                if current.serial != serial || current.path.as_ref() != Some(&path) {
                    ui.message("Candidate changed during confirmation. File retained.");
                    return;
                }
                drop(current);
                if SourceStamp::read(&path) != stamp {
                    ui.message("Source changed during confirmation. File retained; inspect it again.");
                    return;
                }
                match std::fs::remove_file(&path) {
                    Ok(()) => {
                        ui.comparison_remove(side, "File deleted · Replace to add an image");
                        for tab in &mut ui.tabs.borrow_mut().items {
                            if tab.source.as_ref() == Some(&path) {
                                tab.error = Some("Source file deleted. Editable document and unsaved work retained; save to a new path.".into());
                            }
                        }
                        ui.browser_source_removed(&path);
                        ui.update_actions();
                    }
                    Err(error) => ui.message(&format!("File could not be deleted: {} · {error}. File and comparison retained.", path.display())),
                }
            }
        });
        dialog.present();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preview_histogram_excludes_transparent_pixels_and_row_padding() {
        let bytes = [
            0, 0, 0, 255, 255, 255, 255, 0, 1, 2, 3, 255, 255, 255, 255, 255, 128, 128, 128, 128,
            4, 5, 6, 255,
        ];
        let bins = preview_histogram(&bytes, 12, 2, 2);
        assert_eq!(bins.iter().sum::<u32>(), 3);
        assert_eq!((bins[0], bins[32], bins[63]), (1, 1, 1));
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
