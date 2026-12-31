//! Production GTK workspace. Authoritative state lives in Core, display state here.
mod browser;
mod comparison;
mod context_menu;
mod controller;
mod dialogs;
mod export;
mod floating;
mod info_overlay;
mod input;
mod inspector;
mod instruments;

pub(crate) fn is_document_render_tab(tab: crate::worker::TabId) -> bool {
    tab != instruments::HISTOGRAM_RENDER_TAB && !comparison::is_comparison(tab)
}

pub(crate) fn initial_view_fit_edge(scale: i32) -> u32 {
    controller::initial_view_fit_edge(scale)
}

mod photo;
mod preferences;
#[path = "workspace/canvas.rs"]
mod progressive_canvas;
mod selection;
mod shortcuts;
mod stepper;
mod tools;
mod workflows;

use crate::{
    actions::{self, INVENTORY},
    canvas::Canvas,
    editor,
    tabs::{PrepareAction, Tab, Tabs, ViewingTab},
    worker::*,
};
use adw::prelude::*;
use gtk::{gdk, gio, glib};
use std::{
    cell::{Cell, OnceCell, RefCell},
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};
use visualysium_core::*;

pub(crate) fn set_tooltip_if_changed(widget: &impl IsA<gtk::Widget>, text: Option<&str>) {
    if widget.tooltip_text().as_deref() != text {
        widget.set_tooltip_text(text);
    }
}

pub(crate) fn set_deferred_tooltip(widget: &impl IsA<gtk::Widget>, text: &str) {
    if widget.is_mapped() {
        set_tooltip_if_changed(widget, Some(text));
    } else {
        let pending = Rc::new(Cell::new(Some(text.to_owned())));
        let explicit = pending.clone();
        let notify = Cell::new(Some(widget.connect_notify_local(
            Some("tooltip-text"),
            move |_, _| {
                explicit.take();
            },
        )));
        widget.connect_map(move |widget| {
            if let Some(notify) = notify.take() {
                widget.disconnect(notify);
            }
            if let Some(text) = pending.take().filter(|_| widget.tooltip_text().is_none()) {
                set_tooltip_if_changed(widget, Some(&text));
            }
        });
    }
}

/// Returns true when `widget` is the editable center entry of a `CenteredStepper`.
pub fn is_stepper(widget: &impl IsA<gtk::Widget>) -> bool {
    let w = widget.upcast_ref::<gtk::Widget>();
    w.has_css_class("stepper-entry") && stepper::from_widget(w).is_some()
}

/// Read the underlying numeric value of a `CenteredStepper` from its entry or root widget.
pub fn stepper_value(widget: &impl IsA<gtk::Widget>) -> Option<f64> {
    stepper::from_widget(widget.upcast_ref::<gtk::Widget>()).map(|s| s.value())
}

/// Set the underlying numeric value of a `CenteredStepper` (matching `SpinButton::set_value`).
pub fn set_stepper_value(widget: &impl IsA<gtk::Widget>, value: f64) -> bool {
    let Some(s) = stepper::from_widget(widget.upcast_ref::<gtk::Widget>()) else {
        return false;
    };
    s.set_value(value);
    true
}

/// Commit pending typed text on a `CenteredStepper` (matching `SpinButton::update`).
pub fn stepper_update(widget: &impl IsA<gtk::Widget>) {
    if let Some(s) = stepper::from_widget(widget.upcast_ref::<gtk::Widget>()) {
        s.update();
    }
}

/// Read the decimal digits configured on a `CenteredStepper`.
pub fn stepper_digits(widget: &impl IsA<gtk::Widget>) -> Option<u32> {
    stepper::from_widget(widget.upcast_ref::<gtk::Widget>()).map(|s| s.digits())
}

/// Read the underlying `gtk::Adjustment` of a `CenteredStepper`.
pub fn stepper_adjustment(widget: &impl IsA<gtk::Widget>) -> Option<gtk::Adjustment> {
    stepper::from_widget(widget.upcast_ref::<gtk::Widget>()).map(|s| s.adjustment())
}

fn constrain_dropdown(dropdown: &gtk::DropDown) {
    // The selected item must not impose the longest choice's minimum width.
    // Keep a separate popup factory so all choices remain readable in full.
    for selected in [true, false] {
        let factory = gtk::SignalListItemFactory::new();
        factory.connect_setup(move |_, item| {
            let item = item.downcast_ref::<gtk::ListItem>().unwrap();
            let label = gtk::Label::new(None);
            label.set_xalign(0.);
            if selected {
                label.set_ellipsize(gtk::pango::EllipsizeMode::End);
                label.set_width_chars(1);
                label.set_max_width_chars(18);
            }
            item.set_child(Some(&label));
        });
        factory.connect_bind(|_, item| {
            let item = item.downcast_ref::<gtk::ListItem>().unwrap();
            let value = item.item().and_downcast::<gtk::StringObject>().unwrap();
            let label = item.child().and_downcast::<gtk::Label>().unwrap();
            label.set_text(&value.string());
            set_tooltip_if_changed(&label, Some(&value.string()));
        });
        if selected {
            dropdown.set_factory(Some(&factory));
        } else {
            dropdown.set_list_factory(Some(&factory));
        }
    }
}

fn fit_inspector_controls(widget: &gtk::Widget) {
    if let Some(dropdown) = widget.downcast_ref::<gtk::DropDown>() {
        dropdown.set_hexpand(true);
        constrain_dropdown(dropdown);
        return;
    }
    if let Some(label) = widget.downcast_ref::<gtk::Label>() {
        // Include labels inside native check buttons and expander headers.
        // Ellipsized list labels already have a bounded minimum.
        if label.ellipsize() == gtk::pango::EllipsizeMode::None {
            label.set_wrap(true);
            label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        }
    }
    if let Some(scale) = widget.downcast_ref::<gtk::Scale>() {
        scale.set_hexpand(true);
    }
    let mut child = widget.first_child();
    while let Some(current) = child {
        fit_inspector_controls(&current);
        child = current.next_sibling();
    }
}

#[derive(Clone)]
enum Replacement {
    Photo(PathBuf),
    Target(PathBuf, Option<&'static str>),
    Canvas(u32, u32),
}

#[derive(PartialEq, Eq)]
struct ReplacementSource {
    tab: TabId,
    document: Option<(DocumentId, Revision, u64, StateId)>,
    saved_path: Option<PathBuf>,
    dirty: bool,
    saving: bool,
    drafts: [bool; 6],
    selection_serial: u64,
    selection_preview: bool,
    polygon: Vec<[u64; 2]>,
}

// GTK widgets without a resize signal can read the completed allocation from
// their frame clock. Connecting to after-paint does not request any frames.
fn observe_layout<W: IsA<gtk::Widget> + Clone + 'static>(
    widget: &W,
    update: impl Fn(&W) + 'static,
) {
    let update = Rc::new(update);
    let handler = Rc::new(RefCell::new(
        None::<(gdk::FrameClock, glib::SignalHandlerId)>,
    ));
    let attach = {
        let handler = handler.clone();
        let update = update.clone();
        move |widget: &W| {
            if let Some((clock, signal)) = handler.take() {
                clock.disconnect(signal);
            }
            if let Some(clock) = widget.frame_clock() {
                let weak = widget.downgrade();
                let update = update.clone();
                let signal = clock.connect_after_paint(move |_| {
                    if let Some(widget) = weak.upgrade().filter(|widget| widget.is_mapped()) {
                        update(&widget);
                    }
                });
                handler.replace(Some((clock, signal)));
            }
            let weak = widget.downgrade();
            let update = update.clone();
            glib::idle_add_local_once(move || {
                if let Some(widget) = weak.upgrade().filter(|widget| widget.is_mapped()) {
                    update(&widget);
                }
            });
        }
    };
    if widget.is_mapped() {
        attach(widget);
    }
    widget.connect_map(attach);
    widget.connect_unmap(move |_| {
        if let Some((clock, signal)) = handler.take() {
            clock.disconnect(signal);
        }
    });
}

#[derive(Default)]
struct OpenGate {
    value: Cell<bool>,
    workspace: std::rc::Weak<Workspace>,
}

impl OpenGate {
    fn get(&self) -> bool {
        self.value.get()
    }

    fn set(&self, value: bool) {
        if self.value.replace(value) && !value {
            if let Some(ui) = self.workspace.upgrade() {
                ui.schedule_queued_open();
            }
        }
    }
}

struct Workspace {
    weak_self: std::rc::Weak<Self>,
    replacement_pending: OpenGate,
    secondary_opens: RefCell<std::collections::VecDeque<PathBuf>>,
    queued_open_scheduled: Cell<bool>,
    replacement_save: RefCell<Option<(TabId, Replacement)>>,
    replacement_load: Cell<Option<TabId>>,
    replacement_source: RefCell<Option<ReplacementSource>>,
    window: adw::ApplicationWindow,
    tabs: RefCell<Tabs>,
    fit_frame: RefCell<Option<controller::FitFrame>>,
    opening_photo: Cell<Option<(TabId, Instant)>>,
    provisional: progressive_canvas::Provisional,
    replacement_origin: RefCell<Option<progressive_canvas::Origin>>,
    replacement_edge: Cell<Option<(TabId, u32)>>,
    replacement_preserved_view: Cell<Option<(crate::view::View, [u32; 2])>>,
    replacement_tool: Cell<Option<&'static str>>,
    warmed_for: Cell<Option<(TabId, u64, u32)>>,
    navigation_forward: Cell<bool>,
    held_viewer_arrow: Cell<Option<gdk::Key>>,
    deferred_viewer_arrow: Cell<Option<gdk::Key>>,
    viewer_arrow_release_pending: Cell<Option<(gdk::Key, Instant, u64)>>,
    viewer_arrow_release_source: RefCell<Option<glib::SourceId>>,
    viewer_arrow_release_gen: Cell<u64>,
    viewer_image_painted_at: Cell<Option<Instant>>,
    viewer_hold_timer: RefCell<Option<glib::SourceId>>,
    open_progress: gtk::ProgressBar,
    open_progress_pulse: Cell<Option<Instant>>,
    open_progress_folder: Cell<Option<bool>>,
    preview_status_since: Cell<Option<Instant>>,
    pulse: RefCell<Option<(Instant, glib::SourceId)>>,
    edit_backend_status: glib::WeakRef<gtk::Label>,
    selection_timer: Cell<bool>,
    worker_listener: RefCell<Option<glib::JoinHandle<()>>>,
    thumbnail_listener: RefCell<Option<glib::JoinHandle<()>>>,
    worker: RefCell<Worker>,
    browser_worker: RefCell<LazyWorker<crate::worker::browser_worker::BrowserWorker>>,
    thumbnail_worker: RefCell<LazyWorker<crate::worker::thumbnail_worker::ThumbnailWorker>>,
    canvas: Canvas,
    canvas_overlay: gtk::Overlay,
    draft_overlay: gtk::DrawingArea,
    comparison_grip: gtk::Button,
    before_chip: gtk::Label,
    after_chip: gtk::Label,
    image_info: info_overlay::InfoOverlay,
    histogram_visible: Cell<bool>,
    properties_visible: Cell<bool>,
    image_histogram: gtk::ToggleButton,
    image_exif: gtk::ToggleButton,
    viewer: Cell<bool>,
    hud: gtk::Revealer,
    hud_activity: Cell<Instant>,
    hud_hover: Cell<bool>,
    fullscreen_exit: gtk::Button,
    fullscreen_focus: RefCell<Option<glib::WeakRef<gtk::Widget>>>,
    fullscreen_rail: Cell<bool>,
    actual_tabs: RefCell<std::collections::HashSet<TabId>>,
    workspace_back: gtk::Button,
    back_label: gtk::Label,
    viewer_hint: gtk::Label,
    hint_shown: Cell<Option<TabId>>,
    context_menu: context_menu::ContextMenu,
    window_title: gtk::Stack,
    header_document_title: gtk::Label,
    local: RefCell<instruments::LocalDraft>,
    local_drag: Cell<Option<[f64; 2]>>,
    local_handle: Cell<Option<usize>>,
    local_before: RefCell<Option<instruments::LocalDraft>>,
    coordinates: gtk::Label,
    wipe_horizontal: Cell<bool>,
    stack: gtk::Stack,
    pages: gtk::Stack,
    stage_pages: gtk::Stack,
    back_forward_mode: Cell<Option<&'static str>>,
    navigation_epoch: Cell<u64>,
    browser: browser::Browser,
    comparison: comparison::Comparison,
    welcome_backdrop: gtk::DrawingArea,
    welcome_hero_slot: gtk::Box,
    welcome_logo: gtk::DrawingArea,
    welcome_wordmark: gtk::Label,
    welcome_status_box: gtk::Box,
    welcome_status_title: gtk::Label,
    welcome_status_desc: gtk::Label,
    welcome_status_active: Rc<Cell<bool>>,
    welcome_drag_state: Rc<Cell<u8>>,
    welcome_drop_cue: gtk::Label,
    welcome_theme_cell: Rc<Cell<u32>>,
    inspector: gtk::Box,
    rebuilding_inspector: Cell<bool>,
    histogram: RefCell<instruments::HistogramState>,
    image_smoothing: gtk::ToggleButton,
    preview_smoothing: Cell<bool>,
    image_keep_view: gtk::ToggleButton,
    keep_view: Cell<bool>,
    welcome_open: gtk::Button,
    recents_group: adw::Clamp,
    history_revision: Cell<Option<(TabId, Revision)>>,
    layers: gtk::Box,
    inspector_pages: gtk::Stack,
    selected_action_pages: gtk::Stack,
    tool_pages: gtk::Stack,
    active_tool: Cell<&'static str>,
    curve_scope: Cell<u32>,
    curve_channel: Cell<u32>,
    curve_extended: Cell<bool>,
    curve_selected_point: Rc<Cell<usize>>,
    levels_channel: Cell<u32>,
    gains_linked: Cell<bool>,
    photo_disclosures: RefCell<photo::PhotoDisclosures>,
    photo_scroll: Cell<f64>,
    photo_presentation_tab: Cell<Option<TabId>>,
    photo_scroll_restore: Cell<photo::PhotoScrollRestore>,
    photo_instances: RefCell<std::collections::BTreeMap<(TabId, LayerId, u32), OperationId>>,
    geometry_buttons: RefCell<Vec<gtk::Button>>,
    temporary_pan: Cell<bool>,
    tool_label: gtk::Label,
    geometry_gesture: Cell<Option<tools::GeometryBinding>>,
    geometry_field: glib::WeakRef<gtk::Widget>,
    geometry_rebase_pending: Cell<Option<(&'static str, TabId, Revision)>>,
    inspector_transition: Cell<bool>,
    boundary_release: Rc<inspector::EditBoundaryQueue>,
    geometry_initializing: Cell<bool>,
    split: adw::OverlaySplitView,
    paned: gtk::Paned,
    inspector_scroll: gtk::ScrolledWindow,
    inspector_pane: gtk::Box,
    inspector_tabs: gtk::StackSwitcher,
    history_footer: gtk::Box,
    dock_visible: Cell<bool>,
    drawer_opener: RefCell<Option<glib::WeakRef<gtk::Widget>>>,
    manual_dock_width: Cell<Option<i32>>,
    dock_allocation: Cell<Option<(i32, i32)>>,
    dock_width: Cell<i32>,
    setting_pane: Cell<bool>,
    rail: gtk::Box,
    header: adw::HeaderBar,
    action_bar: gtk::CenterBox,
    action_bar_start: gtk::Stack,
    comparison_tools_revealer: gtk::Revealer,
    comparison_filenames_revealer: gtk::Revealer,
    image_actions: gtk::Box,
    edit_actions: gtk::Box,
    status: gtk::Label,
    status_row: gtk::Box,
    status_flash_until: Cell<Option<Instant>>,
    notice: gtk::Label,
    notice_bar: gtk::Box,
    notice_generation: Cell<u64>,
    comparison_notice: Cell<Option<(usize, u64)>>,
    replacement_notice_generation: Cell<u64>,
    pending_numeric: Cell<Option<inspector::PendingNumeric>>,
    live_preview_dirty: Cell<bool>,
    numeric_error: Cell<Option<inspector::NumericTarget>>,
    zoom: stepper::CenteredStepper,
    adjust_kind: Cell<u32>,
    collapsed_operation: Cell<Option<OperationId>>,
    buttons: RefCell<Vec<(String, gtk::Button)>>,
    actions: RefCell<Vec<(String, gio::SimpleAction)>>,
    closed: Cell<bool>,
    quit_pending: Cell<bool>,
    export_cancel: RefCell<Option<CancelToken>>,
    export_result: RefCell<String>,
    main_menu: OnceCell<gio::Menu>,
    menu_command: Cell<Option<&'static str>>,
    search_button: OnceCell<gtk::Button>,
    menu_host: gtk::Overlay,
    close_prompt: OpenGate,
    panels_hidden: Cell<bool>,
    zoom_sync: Cell<bool>,
    wipe_sync: Cell<bool>,
    last_size: Cell<(i32, i32, i32)>,
    last_canvas: Cell<(i32, i32, i32)>,
    drag_origin: Cell<[f64; 2]>,
    drag_wipe: Cell<bool>,
    drag_active: Cell<bool>,
    drag_wipe_origin: Cell<f64>,
    holding_before: Cell<bool>,
    pointer: Cell<Option<[f64; 2]>>,
    shortcut_overrides: RefCell<std::collections::BTreeMap<&'static str, Vec<String>>>,
    batch_inputs: RefCell<Vec<PathBuf>>,
    batch_destination: RefCell<String>,
    batch_naming: RefCell<String>,
    batch_format: Cell<u32>,
    batch_policy: Cell<u32>,
    reviewed_redo: Cell<Option<(TabId, Revision)>>,
    redo_prompt: Cell<bool>,
    selection_mode: Cell<u32>,
    selection_phase: Cell<bool>,
}
pub fn create_window(application: &adw::Application) -> adw::ApplicationWindow {
    create_window_with_predecode(application, None)
}

pub(crate) fn create_window_with_predecode(
    application: &adw::Application,
    predecode: Option<Predecode>,
) -> adw::ApplicationWindow {
    build_workspace(application, predecode).window.clone()
}

fn build_workspace(application: &adw::Application, predecode: Option<Predecode>) -> Rc<Workspace> {
    let cold_open = predecode.is_some();
    let window = adw::ApplicationWindow::builder()
        .application(application)
        .title("Visualysium")
        .default_width(1280)
        .default_height(800)
        .build();
    crate::app::apply_window_identity(&window);
    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    root.add_css_class("editor");
    let header = adw::HeaderBar::new();
    header.add_css_class("workspace-header");
    header.set_show_title(true);
    header.set_centering_policy(adw::CenteringPolicy::Strict);
    let window_title = gtk::Stack::new();
    window_title.add_css_class("workspace-document-title");
    window_title.set_transition_type(gtk::StackTransitionType::None);
    window_title.set_hhomogeneous(false);
    window_title.set_vhomogeneous(true);
    let header_brand = gtk::Label::new(Some("VISUALYSIUM"));
    header_brand.add_css_class("brand-wordmark");
    header_brand.add_css_class("header-brand-wordmark");
    header_brand.set_single_line_mode(true);
    header_brand.update_property(&[gtk::accessible::Property::Label("Visualysium")]);
    let header_document_title = gtk::Label::new(None);
    header_document_title.add_css_class("header-document-title");
    header_document_title.set_single_line_mode(true);
    header_document_title.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    header_document_title.set_max_width_chars(48);
    window_title.add_named(&header_brand, Some("brand"));
    window_title.add_named(&header_document_title, Some("document"));
    window_title.set_visible_child_name("brand");
    header.set_title_widget(Some(&window_title));
    // Measure both titles even when one is hidden. Larger text can raise the shared minimum.
    header.set_height_request(48);
    header.set_direction(gtk::TextDirection::Ltr);
    root.append(&header);
    let comparison = comparison::Comparison::new();
    let tool = gtk::Label::new(Some("Choose a tool"));
    tool.set_widget_name("active-tool");
    tool.add_css_class("muted");
    tool.set_max_width_chars(52);
    tool.set_ellipsize(gtk::pango::EllipsizeMode::End);
    tool.set_visible(false);
    let image_actions = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    let edit_actions = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    edit_actions.append(&tool);
    let action_bar_start = gtk::Stack::new();
    action_bar_start.set_transition_type(gtk::StackTransitionType::Crossfade);
    action_bar_start.set_transition_duration(180);
    action_bar_start.set_hhomogeneous(false);
    action_bar_start.set_vhomogeneous(false);
    let viewer_start = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    let image_keep_view = gtk::ToggleButton::with_label("Keep zoom & pan");
    viewer_start.append(&image_keep_view);
    action_bar_start.add_named(&viewer_start, Some("viewer"));
    action_bar_start.add_named(&edit_actions, Some("edit"));
    action_bar_start.set_visible_child_name("viewer");
    let comparison_tools_revealer = gtk::Revealer::builder()
        .transition_type(gtk::RevealerTransitionType::Crossfade)
        .transition_duration(180)
        .reveal_child(false)
        .visible(false)
        .child(&comparison.topbar)
        .build();
    comparison_tools_revealer.connect_child_revealed_notify(|r| {
        if !r.reveals_child() && !r.is_child_revealed() {
            r.set_visible(false);
        }
    });
    let comparison_filenames_revealer = gtk::Revealer::builder()
        .transition_type(gtk::RevealerTransitionType::Crossfade)
        .transition_duration(180)
        .reveal_child(false)
        .visible(false)
        .child(&comparison.names)
        .build();
    comparison_filenames_revealer.connect_child_revealed_notify(|r| {
        if !r.reveals_child() && !r.is_child_revealed() {
            r.set_visible(false);
        }
    });
    let action_bar = gtk::CenterBox::new();
    action_bar.set_widget_name("image-action-bar");
    action_bar.add_css_class("secondary-action-bar");
    action_bar.add_css_class("tool-options");
    action_bar.set_start_widget(Some(&action_bar_start));
    action_bar.set_center_widget(Some(&comparison_tools_revealer));
    action_bar.set_end_widget(Some(&image_actions));
    action_bar.set_visible(false);
    let image_smoothing = gtk::ToggleButton::with_label("Smoothing");
    root.append(&action_bar);
    let bench = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    bench.set_vexpand(true);
    let rail = gtk::Box::new(gtk::Orientation::Vertical, 4);
    rail.set_hexpand(false);
    rail.set_width_request(44);
    rail.add_css_class("tool-rail");
    rail.add_css_class("rail");
    bench.append(&rail);
    let canvas = Canvas::default();
    canvas.set_widget_name("editor-canvas");
    canvas.set_hexpand(true);
    canvas.set_vexpand(true);
    canvas.set_focusable(true);
    canvas.update_property(&[gtk::accessible::Property::Label("Photograph canvas")]);
    let welcome = gtk::Overlay::new();
    welcome.set_hexpand(true);
    welcome.set_vexpand(true);
    welcome.add_css_class("workspace-welcome");
    welcome.add_css_class("welcome-standard");
    let welcome_backdrop = gtk::DrawingArea::new();
    welcome_backdrop.set_hexpand(true);
    welcome_backdrop.set_vexpand(true);
    welcome_backdrop.set_can_target(false);
    welcome_backdrop.set_focusable(false);
    welcome_backdrop.set_accessible_role(gtk::AccessibleRole::Presentation);
    welcome.set_child(Some(&welcome_backdrop));

    let welcome_status_active = Rc::new(Cell::new(false));
    let welcome_drag_state = Rc::new(Cell::new(0u8));
    let welcome_theme_cell = Rc::new(Cell::new(crate::preferences::CURRENT.get().theme as u32));

    let welcome_plate = gtk::Box::new(gtk::Orientation::Vertical, 0);
    welcome_plate.add_css_class("welcome-plate");
    welcome_plate.set_halign(gtk::Align::Center);
    welcome_plate.set_valign(gtk::Align::Start);

    let welcome_hero_slot = gtk::Box::new(gtk::Orientation::Vertical, 0);
    welcome_hero_slot.set_halign(gtk::Align::Center);

    let app_emblem = OnceCell::new();
    let welcome_logo = gtk::DrawingArea::new();
    welcome_logo.set_widget_name("welcome-logo");
    welcome_logo.add_css_class("welcome-emblem");
    welcome_logo.set_halign(gtk::Align::Center);
    welcome_logo.set_content_width(152);
    welcome_logo.set_content_height(152);
    welcome_logo.set_can_target(false);
    welcome_logo.set_focusable(false);
    welcome_logo.set_accessible_role(gtk::AccessibleRole::Presentation);
    welcome_logo.set_draw_func(move |_, cr, width, height| {
        if width <= 0 || height <= 0 {
            return;
        }
        let app_emblem = app_emblem.get_or_init(|| {
            gtk::gdk_pixbuf::Pixbuf::from_resource(crate::app::APP_ICON_RESOURCE)
                .expect("bundled visuAlysium emblem")
        });
        let (w, h) = (f64::from(width), f64::from(height));
        let (pw, ph) = (
            f64::from(app_emblem.width()),
            f64::from(app_emblem.height()),
        );
        let scale = (w / pw).min(h / ph);
        let dx = (w - pw * scale) * 0.5;
        let dy = (h - ph * scale) * 0.5;
        cr.translate(dx, dy);
        cr.scale(scale, scale);
        cr.set_source_pixbuf(app_emblem, 0.0, 0.0);
        cr.source().set_filter(gtk::cairo::Filter::Best);
        let _ = cr.paint();
    });

    let welcome_wordmark = gtk::Label::new(Some("VISUALYSIUM"));
    welcome_wordmark.add_css_class("brand-wordmark");
    welcome_wordmark.add_css_class("welcome-wordmark");
    welcome_wordmark.set_halign(gtk::Align::Center);
    welcome_wordmark.set_valign(gtk::Align::Center);
    welcome_wordmark.set_height_request(66);
    welcome_wordmark.set_single_line_mode(true);
    welcome_wordmark.update_property(&[gtk::accessible::Property::Label("Visualysium")]);

    let welcome_status_box = gtk::Box::new(gtk::Orientation::Vertical, 8);
    welcome_status_box.add_css_class("welcome-status-box");
    welcome_status_box.set_halign(gtk::Align::Center);
    welcome_status_box.set_valign(gtk::Align::Center);
    welcome_status_box.set_visible(false);
    let welcome_status_title = gtk::Label::new(None);
    welcome_status_title.add_css_class("welcome-status-title");
    welcome_status_title.set_halign(gtk::Align::Center);
    welcome_status_title.set_wrap(true);
    welcome_status_title.set_justify(gtk::Justification::Center);
    let welcome_status_desc = gtk::Label::new(None);
    welcome_status_desc.add_css_class("welcome-status-desc");
    welcome_status_desc.set_halign(gtk::Align::Center);
    welcome_status_desc.set_wrap(true);
    welcome_status_desc.set_justify(gtk::Justification::Center);
    welcome_status_desc.set_max_width_chars(46);
    welcome_status_box.append(&welcome_status_title);
    welcome_status_box.append(&welcome_status_desc);

    welcome_hero_slot.append(&welcome_logo);
    welcome_hero_slot.append(&welcome_wordmark);
    welcome_hero_slot.append(&welcome_status_box);
    welcome_plate.append(&welcome_hero_slot);

    let open = gtk::Button::with_label("Open Photo…");
    open.set_widget_name("welcome-open-photo");
    open.add_css_class("suggested-action");
    open.add_css_class("welcome-primary");
    open.set_action_name(Some("win.open"));
    set_deferred_tooltip(&open, "Open Photo… · Ctrl+O");
    open.set_halign(gtk::Align::Center);
    open.set_size_request(224, 44);
    open.set_margin_top(22);
    welcome_plate.append(&open);

    let welcome_actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    welcome_actions.set_widget_name("welcome-actions");
    welcome_actions.add_css_class("welcome-secondary-row");
    welcome_actions.set_halign(gtk::Align::Center);
    welcome_actions.set_margin_top(12);
    let pictures = gtk::Button::with_label("Browse Pictures");
    pictures.set_size_request(160, 36);
    set_deferred_tooltip(&pictures, "Browse Pictures");
    let open_folder = gtk::Button::with_label("Open Folder…");
    open_folder.set_action_name(Some("win.open-folder"));
    open_folder.set_size_request(152, 36);
    set_deferred_tooltip(&open_folder, "Open Folder… · Ctrl+Shift+O");
    let create = gtk::Button::with_label("New Canvas");
    create.set_action_name(Some("win.new"));
    create.set_size_request(136, 36);
    set_deferred_tooltip(&create, "New Canvas · Ctrl+N");
    welcome_actions.append(&pictures);
    welcome_actions.append(&open_folder);
    welcome_actions.append(&create);
    welcome_plate.append(&welcome_actions);

    let welcome_drop_cue = gtk::Label::new(Some("Drop a photo or folder anywhere in this window"));
    welcome_drop_cue.add_css_class("welcome-drop-cue");
    welcome_drop_cue.set_halign(gtk::Align::Center);
    welcome_drop_cue.set_height_request(20);
    welcome_drop_cue.set_margin_top(12);
    welcome_plate.append(&welcome_drop_cue);

    let browser = browser::Browser::new();
    let recents_heading = gtk::Label::new(Some("Recent Locations"));
    recents_heading.set_xalign(0.);
    recents_heading.set_height_request(20);
    recents_heading.add_css_class("recents-heading");
    let recent_viewport = gtk::Viewport::builder()
        .child(&browser.welcome_recents)
        .scroll_to_focus(true)
        .build();
    let recent_scroll = gtk::ScrolledWindow::builder()
        .child(&recent_viewport)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vscrollbar_policy(gtk::PolicyType::Automatic)
        .max_content_height(180)
        .propagate_natural_height(true)
        .build();
    recent_scroll.add_css_class("recents-card");
    let recents = gtk::Box::new(gtk::Orientation::Vertical, 8);
    recents.append(&recents_heading);
    recents.append(&recent_scroll);
    let recents_group = adw::Clamp::builder()
        .maximum_size(464)
        .tightening_threshold(464)
        .margin_start(0)
        .margin_end(0)
        .margin_top(24)
        .child(&recents)
        .build();
    welcome_plate.append(&recents_group);

    welcome.add_overlay(&welcome_plate);
    welcome.set_measure_overlay(&welcome_plate, false);

    // Draw ambient darkroom wash, photographic registration ticks, and active drag corner marks.
    {
        let logo_weak = welcome_logo.downgrade();
        let status_flag = welcome_status_active.clone();
        let drag_flag = welcome_drag_state.clone();
        let theme_flag = welcome_theme_cell.clone();
        #[allow(deprecated)]
        welcome_backdrop.set_draw_func(move |area, cr, width, height| {
            if width <= 0 || height <= 0 {
                return;
            }
            let (w, h) = (f64::from(width), f64::from(height));
            let hc = crate::app::effective_high_contrast();
            let drag = drag_flag.get();
            let status_mode = status_flag.get();
            let style_ctx = area.style_context();

            if drag == 1 {
                let rule = style_ctx
                    .lookup_color("v_rule")
                    .unwrap_or_else(|| gtk::gdk::RGBA::new(0.59, 0.71, 0.82, 1.0));
                cr.set_source_rgba(
                    f64::from(rule.red()),
                    f64::from(rule.green()),
                    f64::from(rule.blue()),
                    if hc { 1.0 } else { f64::from(rule.alpha()) },
                );
                cr.set_line_width(2.0);
                let inset = 14.0;
                let arm = 18.0;
                for (x0, y0, dx, dy) in [
                    (inset, inset, arm, arm),
                    (w - inset, inset, -arm, arm),
                    (inset, h - inset, arm, -arm),
                    (w - inset, h - inset, -arm, -arm),
                ] {
                    cr.move_to(x0 + dx, y0);
                    cr.line_to(x0, y0);
                    cr.line_to(x0, y0 + dy);
                    let _ = cr.stroke();
                }
                return;
            }

            if status_mode || hc {
                return;
            }

            let Some(logo) = logo_weak.upgrade() else {
                return;
            };
            let Some(bounds) = logo.compute_bounds(area) else {
                return;
            };
            let side = f64::from(bounds.width()).max(96.0);
            let cx = f64::from(bounds.x()) + f64::from(bounds.width()) * 0.5;
            let cy = f64::from(bounds.y()) + f64::from(bounds.height()) * 0.5;

            let wash = match theme_flag.get() {
                0 => Some((245.0 / 255.0, 121.0 / 255.0, 59.0 / 255.0, 0.09)),
                1 => Some((245.0 / 255.0, 121.0 / 255.0, 59.0 / 255.0, 0.06)),
                2 => Some((1.0, 1.0, 1.0, 0.32)),
                _ => None,
            };
            if let Some((r, g, b, peak)) = wash {
                let rx = 1.55 * side;
                let ry = 0.50 * side;
                let _ = cr.save();
                cr.translate(cx, cy);
                cr.scale(rx, ry);
                let pat = gtk::cairo::RadialGradient::new(0.0, 0.0, 0.0, 0.0, 0.0, 1.0);
                pat.add_color_stop_rgba(0.0, r, g, b, peak);
                pat.add_color_stop_rgba(0.55, r, g, b, peak * 0.40);
                pat.add_color_stop_rgba(1.0, r, g, b, 0.0);
                let _ = cr.set_source(&pat);
                cr.arc(0.0, 0.0, 1.0, 0.0, std::f64::consts::TAU);
                let _ = cr.fill();
                let _ = cr.restore();
            }

            if w >= side + 192.0 {
                let line = style_ctx
                    .lookup_color("v_line")
                    .unwrap_or_else(|| gtk::gdk::RGBA::new(0.35, 0.38, 0.42, 1.0));
                cr.set_source_rgba(
                    f64::from(line.red()),
                    f64::from(line.green()),
                    f64::from(line.blue()),
                    f64::from(line.alpha()) * 0.55,
                );
                cr.set_line_width(1.0);
                let y = cy.floor() + 0.5;
                let half = side * 0.5;
                let inner_gap = 24.0;
                let len = 48.0;
                let lx_inner = (cx - half - inner_gap).floor() + 0.5;
                let lx_outer = (lx_inner - len).floor() + 0.5;
                let rx_inner = (cx + half + inner_gap).floor() + 0.5;
                let rx_outer = (rx_inner + len).floor() + 0.5;
                cr.move_to(lx_inner, y);
                cr.line_to(lx_outer, y);
                cr.move_to(lx_outer, y - 2.5);
                cr.line_to(lx_outer, y + 2.5);
                cr.move_to(rx_inner, y);
                cr.line_to(rx_outer, y);
                cr.move_to(rx_outer, y - 2.5);
                cr.line_to(rx_outer, y + 2.5);
                let _ = cr.stroke();
            }
        });
    }

    // Adapt Compact / Standard / Wide landing proportions & optical vertical centering live.
    {
        let plate = welcome_plate.clone();
        let logo = welcome_logo.clone();
        let wordmark = welcome_wordmark.clone();
        let status_box = welcome_status_box.clone();
        let open_btn = open.clone();
        let actions_row = welcome_actions.clone();
        let cue = welcome_drop_cue.clone();
        let recents_clamp = recents_group.clone();
        let recents_box = browser.welcome_recents.clone();
        let backdrop = welcome_backdrop.clone();
        let status_flag = welcome_status_active.clone();
        let last_layout = Cell::new((0i32, 0i32, 0u32, false, 255u8));
        let recents = recents_box.observe_children();
        observe_layout(&welcome, move |overlay| {
            let sw = overlay.width();
            let sh = overlay.height();
            if sw <= 0 || sh <= 0 {
                return;
            }
            let recents_count = if recents_clamp.is_visible() {
                recents.n_items()
            } else {
                0
            };
            let status_mode = status_flag.get();
            let preset: u8 = if sw >= 1520 && sh >= 880 {
                2 // Wide
            } else if sw >= 1040 && sh >= 680 {
                1 // Standard
            } else {
                0 // Compact
            };
            let key = (sw, sh, recents_count, status_mode, preset);
            if last_layout.get() != key {
                last_layout.set(key);
                for (idx, cls) in [
                    (0u8, "welcome-compact"),
                    (1u8, "welcome-standard"),
                    (2u8, "welcome-wide"),
                ] {
                    if preset == idx {
                        overlay.add_css_class(cls);
                    } else {
                        overlay.remove_css_class(cls);
                    }
                }
                let (emblem_side, wordmark_h, gap_open, open_w, open_h, gap_sec, gap_cue, gap_rec) =
                    match preset {
                        2 => (176, 76, 28, 240, 46, 12, 14, 32),
                        1 => (152, 66, 22, 224, 44, 12, 12, 24),
                        _ => (128, 58, 18, 208, 42, 10, 12, 20),
                    };
                logo.set_content_width(emblem_side);
                logo.set_content_height(emblem_side);
                status_box.set_height_request(emblem_side);
                wordmark.set_height_request(wordmark_h);
                open_btn.set_size_request(open_w, open_h);
                open_btn.set_margin_top(gap_open);
                actions_row.set_margin_top(gap_sec);
                cue.set_margin_top(gap_cue);
                recents_clamp.set_margin_top(gap_rec);
                let recents_h = if recents_count > 0 {
                    gap_rec + 20 + 8 + 36 * (recents_count.min(5) as i32)
                } else {
                    0
                };
                let block_h = emblem_side
                    + wordmark_h
                    + gap_open
                    + open_h
                    + gap_sec
                    + 36
                    + gap_cue
                    + 20
                    + recents_h;
                let top = ((sh - block_h) / 2 - 8).max(16);
                plate.set_margin_top(top);
                backdrop.queue_draw();
            }
        });
    }
    let stack = gtk::Stack::new();
    stack.set_hexpand(true);
    stack.set_vexpand(true);
    stack.add_named(&welcome, Some("welcome"));
    let photo_surface = gtk::Overlay::new();
    photo_surface.set_child(Some(&canvas));
    let provisional = progressive_canvas::Provisional::mount(&photo_surface);
    stack.add_named(&photo_surface, Some("canvas"));
    let canvas_overlay = gtk::Overlay::new();
    canvas_overlay.set_child(Some(&stack));
    let comparison_grip = gtk::Button::new();
    let before_chip = gtk::Label::new(Some("Before: Opening"));
    let after_chip = gtk::Label::new(Some("After: Current"));
    canvas_overlay.add_overlay(&comparison_grip);
    canvas_overlay.add_overlay(&before_chip);
    canvas_overlay.add_overlay(&after_chip);
    let image_info = info_overlay::InfoOverlay::mount(&canvas_overlay);
    let hud = gtk::Revealer::new();
    hud.set_widget_name("zoom-hud");
    hud.set_halign(gtk::Align::Center);
    hud.set_valign(gtk::Align::End);
    hud.set_margin_bottom(16);
    hud.set_transition_duration(140);
    hud.set_reveal_child(true);
    canvas_overlay.add_overlay(&hud);
    canvas_overlay.set_measure_overlay(&hud, false);
    let fullscreen_exit = gtk::Button::from_icon_name("view-restore-symbolic");
    fullscreen_exit.set_action_name(Some("win.fullscreen"));
    set_tooltip_if_changed(&fullscreen_exit, Some("Exit fullscreen (F11 or Escape)"));
    fullscreen_exit.set_halign(gtk::Align::Center);
    fullscreen_exit.set_valign(gtk::Align::Start);
    fullscreen_exit.set_visible(false);
    canvas_overlay.add_overlay(&fullscreen_exit);
    let workspace_back = gtk::Button::new();
    workspace_back.set_widget_name("workspace-back");
    workspace_back.add_css_class("header-control");
    workspace_back.add_css_class("workspace-back");
    workspace_back.set_visible(false);
    workspace_back.set_focus_on_click(false);
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    content.append(&gtk::Image::from_icon_name("go-previous-symbolic"));
    let back_label = gtk::Label::new(Some("Browse"));
    content.append(&back_label);
    workspace_back.set_child(Some(&content));
    let header_height = gtk::SizeGroup::new(gtk::SizeGroupMode::Vertical);
    header_height.add_widget(&window_title);
    header_height.add_widget(&workspace_back);
    let inspector = gtk::Box::new(gtk::Orientation::Vertical, 6);
    inspector.add_css_class("inspector");
    let layers = gtk::Box::new(gtk::Orientation::Vertical, 12);
    layers.add_css_class("inspector");
    let tool_pages = gtk::Stack::new();
    tool_pages.set_widget_name("tool-panels");
    tool_pages.set_hhomogeneous(false);
    tool_pages.set_vhomogeneous(false);
    tool_pages.add_css_class("inspector");
    let selected_action_pages = gtk::Stack::new();
    selected_action_pages.set_hhomogeneous(false);
    selected_action_pages.set_vhomogeneous(false);
    selected_action_pages.add_named(&inspector, Some("photo"));
    let tool_host = gtk::Box::new(gtk::Orientation::Vertical, 0);
    tool_host.append(&tool_pages);
    selected_action_pages.add_named(&tool_host, Some("tool"));
    let page_scroll = |name: &str, child: &gtk::Widget| {
        child.set_margin_start(10);
        child.set_margin_end(14);
        let viewport = gtk::Viewport::builder()
            .child(child)
            .scroll_to_focus(true)
            .build();
        gtk::ScrolledWindow::builder()
            .name(name)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vscrollbar_policy(gtk::PolicyType::Automatic)
            .propagate_natural_width(false)
            .overlay_scrolling(true)
            .hexpand(true)
            .vexpand(true)
            .child(&viewport)
            .build()
    };
    let scroll = page_scroll("inspector-scroll", selected_action_pages.upcast_ref());
    let history_scroll = page_scroll("history-scroll", layers.upcast_ref());
    let history_footer = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    history_footer.set_widget_name("history-footer");
    let history_page = gtk::Box::new(gtk::Orientation::Vertical, 0);
    history_page.append(&history_scroll);
    history_page.append(&history_footer);
    let inspector_pages = gtk::Stack::new();
    inspector_pages.set_hhomogeneous(false);
    inspector_pages.set_vhomogeneous(false);
    inspector_pages.set_vexpand(true);
    inspector_pages.add_titled(&scroll, Some("selected-action"), "Selected action");
    inspector_pages.add_titled(&history_page, Some("layers"), "History");
    let inspector_tabs = gtk::StackSwitcher::new();
    inspector_tabs.set_widget_name("inspector-tabs");
    inspector_tabs.add_css_class("inspector-tabs");
    inspector_tabs.set_stack(Some(&inspector_pages));
    let tab_keys = gtk::EventControllerKey::new();
    tab_keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let pages_ref = inspector_pages.downgrade();
    tab_keys.connect_key_pressed(move |keys, key, _, modifiers| {
        if matches!(key, gdk::Key::Left | gdk::Key::Right)
            && (modifiers & gtk::accelerator_get_default_mod_mask()).is_empty()
        {
            if let Some(pages) = pages_ref.upgrade() {
                let selected = pages.visible_child_name().as_deref() == Some("selected-action");
                pages.set_visible_child_name(if selected {
                    "layers"
                } else {
                    "selected-action"
                });
                if let Some(button) = keys.widget().and_then(|switcher| {
                    std::iter::successors(switcher.first_child(), gtk::Widget::next_sibling)
                        .filter_map(|widget| widget.downcast::<gtk::ToggleButton>().ok())
                        .find(|button| button.is_active())
                }) {
                    button.grab_focus();
                }
                return glib::Propagation::Stop;
            }
        }
        glib::Propagation::Proceed
    });
    inspector_tabs.add_controller(tab_keys);
    let tabs_size = gtk::SizeGroup::new(gtk::SizeGroupMode::Horizontal);
    for tab in std::iter::successors(inspector_tabs.first_child(), gtk::Widget::next_sibling) {
        tab.set_hexpand(true);
        tabs_size.add_widget(&tab);
        if let Some(label) = tab.first_child().and_downcast::<gtk::Label>() {
            label.set_wrap(true);
            label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        }
    }
    let last_tab_metrics = Cell::new(None);
    observe_layout(&inspector_tabs, move |switcher| {
        let metrics = (switcher.width(), switcher.pango_context().serial());
        if last_tab_metrics.replace(Some(metrics)) == Some(metrics) {
            return;
        }
        let longest = ["Selected action", "History"]
            .iter()
            .map(|title| switcher.create_pango_layout(Some(title)).pixel_size().0)
            .max()
            .unwrap_or(0);
        let orientation = if switcher.width() < (longest + 20) * 2 {
            gtk::Orientation::Vertical
        } else {
            gtk::Orientation::Horizontal
        };
        if switcher.orientation() != orientation {
            switcher.set_orientation(orientation);
        }
    });
    let tabs_band = gtk::Box::new(gtk::Orientation::Vertical, 0);
    tabs_band.add_css_class("inspector-tab-band");
    tabs_band.append(&inspector_tabs);
    let inspector_pane = gtk::Box::new(gtk::Orientation::Vertical, 0);
    inspector_pane.set_widget_name("inspector-pane");
    inspector_pane.append(&tabs_band);
    inspector_pane.append(&inspector_pages);
    let split = adw::OverlaySplitView::new();
    split.set_hexpand(true);
    split.set_vexpand(true);
    split.set_sidebar_position(gtk::PackType::End);
    // Wide mode docks the inspector in Paned. Do not automatically reveal the
    // empty split-view sidebar when returning from the narrow overlay.
    split.set_pin_sidebar(true);
    split.set_sidebar_width_unit(adw::LengthUnit::Px);
    split.set_min_sidebar_width(304.);
    split.set_max_sidebar_width(336.);
    split.set_sidebar_width_fraction(1.);
    let paned = gtk::Paned::new(gtk::Orientation::Horizontal);
    paned.set_widget_name("image-bench");
    let stage = gtk::Box::new(gtk::Orientation::Vertical, 0);
    stage.set_widget_name("image-stage");
    canvas_overlay.set_vexpand(true);
    let stage_pages = gtk::Stack::new();
    stage_pages.set_widget_name("stage-pages");
    stage_pages.set_transition_type(gtk::StackTransitionType::Crossfade);
    stage_pages.set_transition_duration(170);
    stage_pages.set_hhomogeneous(false);
    stage_pages.set_vhomogeneous(false);
    stage_pages.set_hexpand(true);
    stage_pages.set_vexpand(true);
    stage_pages.add_named(&canvas_overlay, Some("single"));
    stage_pages.add_named(&comparison.root, Some("compare"));
    stage_pages.set_visible_child_name("single");
    stage.append(&stage_pages);
    stage.append(&browser.filmstrip_dock);
    paned.set_start_child(Some(&stage));
    paned.set_end_child(Some(&inspector_pane));
    paned.set_resize_start_child(true);
    paned.set_resize_end_child(false);
    paned.set_shrink_start_child(true);
    paned.set_shrink_end_child(false);
    paned.set_position(922);
    inspector_pane.set_width_request(312);
    split.set_show_sidebar(false);
    split.set_content(Some(&paned));
    bench.append(&split);
    let editor_page = gtk::Box::new(gtk::Orientation::Vertical, 0);
    editor_page.append(&bench);
    let pages = gtk::Stack::new();
    pages.set_hhomogeneous(false);
    pages.set_vhomogeneous(false);
    pages.set_vexpand(true);
    pages.set_hexpand(true);
    pages.add_named(&editor_page, Some("editor"));
    pages.add_named(&browser.root, Some("browser"));
    let route_overlay = gtk::Overlay::new();
    route_overlay.set_child(Some(&pages));
    route_overlay.set_vexpand(true);
    let open_progress = gtk::ProgressBar::new();
    open_progress.set_widget_name("photo-opening-progress");
    open_progress.add_css_class("photo-opening-progress");
    open_progress.set_size_request(128, -1);
    open_progress.set_halign(gtk::Align::Center);
    open_progress.set_valign(gtk::Align::Start);
    open_progress.set_margin_top(5);
    open_progress.set_can_target(false);
    open_progress.set_visible(false);
    open_progress.update_property(&[gtk::accessible::Property::Label("Opening photograph")]);
    route_overlay.add_overlay(&open_progress);
    root.append(&route_overlay);
    let notice_bar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    notice_bar.add_css_class("notice-bar");
    notice_bar.set_widget_name("notice-bar");
    notice_bar.set_visible(false);
    let notice = gtk::Label::new(None);
    notice.set_wrap(false);
    notice.set_ellipsize(gtk::pango::EllipsizeMode::End);
    notice.set_width_chars(1);
    notice.set_xalign(0.);
    notice.set_hexpand(true);
    notice.set_selectable(true);
    notice_bar.append(&notice);
    let dismiss = gtk::Button::from_icon_name("window-close-symbolic");
    set_deferred_tooltip(&dismiss, "Dismiss notification");
    notice_bar.append(&dismiss);
    root.append(&notice_bar);
    let status_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    status_row.add_css_class("status-bar");
    status_row.set_widget_name("status-bar");
    let status = gtk::Label::new(None);
    status.set_widget_name("document-status");
    status.set_xalign(0.);
    status.set_hexpand(true);
    status.set_ellipsize(gtk::pango::EllipsizeMode::End);
    status_row.append(&status);
    let viewer_hint = gtk::Label::new(None);
    viewer_hint.add_css_class("dim-label");
    viewer_hint.set_widget_name("viewer-hint");
    viewer_hint.set_ellipsize(gtk::pango::EllipsizeMode::End);
    viewer_hint.set_visible(false);
    status_row.append(&viewer_hint);
    let coordinates = gtk::Label::new(None);
    coordinates.set_widget_name("pointer-coordinates");
    coordinates.add_css_class("numeric");
    coordinates.set_visible(false);
    status_row.append(&coordinates);
    status_row.append(&browser.selection_revealer);
    status_row.append(&browser.thumb_zoom_box);
    status.add_css_class("numeric");
    let zoom = stepper::CenteredStepper::with_suffix(1., 6400., 10., "%");
    zoom.set_digits(0);
    zoom.set_width_chars(4);
    zoom.set_deferred_tooltip(
        "Zoom percentage · 100% maps source pixels to physical display pixels",
    );
    zoom.set_accessible_label("Zoom percent");

    root.append(&status_row);
    let adjust_kind = Cell::new(0);
    window.set_content(Some(&root));
    let worker = Worker::with_predecode(crate::preferences::LAUNCH_ACCELERATION.get(), predecode);
    worker.set_edit_viewport(None);
    let ui = Rc::new_cyclic(|weak| Workspace {
        weak_self: weak.clone(),
        window: window.clone(),
        tabs: RefCell::new(Tabs::default()),
        fit_frame: RefCell::new(None),
        opening_photo: Cell::new(None),
        warmed_for: Cell::new(None),
        navigation_forward: Cell::new(true),
        provisional,
        replacement_origin: RefCell::new(None),
        replacement_edge: Cell::new(None),
        replacement_preserved_view: Cell::new(None),
        replacement_tool: Cell::new(None),
        held_viewer_arrow: Cell::new(None),
        deferred_viewer_arrow: Cell::new(None),
        viewer_arrow_release_pending: Cell::new(None),
        viewer_arrow_release_source: RefCell::new(None),
        viewer_arrow_release_gen: Cell::new(0),
        viewer_image_painted_at: Cell::new(None),
        viewer_hold_timer: RefCell::new(None),
        open_progress,
        open_progress_pulse: Cell::new(None),
        open_progress_folder: Cell::new(None),
        preview_status_since: Cell::new(None),
        pulse: RefCell::default(),
        edit_backend_status: glib::WeakRef::new(),
        selection_timer: Cell::new(false),
        worker_listener: RefCell::default(),
        thumbnail_listener: RefCell::default(),
        worker: RefCell::new(worker),
        browser_worker: RefCell::default(),
        thumbnail_worker: RefCell::default(),
        canvas,
        canvas_overlay,
        draft_overlay: gtk::DrawingArea::new(),
        comparison_grip,
        before_chip,
        after_chip,
        image_info,
        histogram_visible: Cell::new(false),
        properties_visible: Cell::new(false),
        image_histogram: gtk::ToggleButton::with_label("Histogram"),
        image_exif: gtk::ToggleButton::with_label("EXIF"),
        viewer: Cell::new(false),
        replacement_pending: OpenGate {
            value: Cell::new(false),
            workspace: weak.clone(),
        },
        secondary_opens: RefCell::default(),
        queued_open_scheduled: Cell::new(false),
        replacement_save: RefCell::new(None),
        replacement_load: Cell::new(None),
        replacement_source: RefCell::new(None),
        hud,
        hud_activity: Cell::new(Instant::now()),
        hud_hover: Cell::new(false),
        fullscreen_exit,
        fullscreen_focus: RefCell::new(None),
        fullscreen_rail: Cell::new(false),
        actual_tabs: RefCell::new(Default::default()),
        workspace_back,
        back_label,
        viewer_hint,
        hint_shown: Cell::new(None),
        context_menu: context_menu::ContextMenu::default(),
        window_title,
        header_document_title,
        local: RefCell::new(Default::default()),
        local_drag: Cell::new(None),
        local_handle: Cell::new(None),
        local_before: RefCell::new(None),
        coordinates,
        wipe_horizontal: Cell::new(false),
        stack,
        pages,
        stage_pages,
        back_forward_mode: Cell::new(None),
        navigation_epoch: Cell::new(0),
        browser,
        comparison,
        welcome_backdrop,
        welcome_hero_slot,
        welcome_logo,
        welcome_wordmark,
        welcome_status_box,
        welcome_status_title,
        welcome_status_desc,
        welcome_status_active,
        welcome_drag_state,
        welcome_drop_cue,
        welcome_theme_cell,
        histogram: RefCell::new(instruments::HistogramState::default()),
        image_smoothing,
        preview_smoothing: Cell::new(true),
        image_keep_view,
        keep_view: Cell::new(false),
        welcome_open: open,
        recents_group,
        inspector,
        layers,
        inspector_pages,
        selected_action_pages,
        tool_pages,
        active_tool: Cell::new("navigate"),
        curve_scope: Cell::new(0),
        curve_channel: Cell::new(0),
        curve_extended: Cell::new(false),
        curve_selected_point: Rc::new(Cell::new(0)),
        levels_channel: Cell::new(0),
        gains_linked: Cell::new(false),
        photo_disclosures: RefCell::new(photo::PhotoDisclosures::default()),
        photo_scroll: Cell::new(0.),
        photo_presentation_tab: Cell::new(None),
        photo_scroll_restore: Cell::new(Default::default()),
        photo_instances: RefCell::new(Default::default()),
        geometry_buttons: RefCell::new(vec![]),
        temporary_pan: Cell::new(false),
        tool_label: tool,
        geometry_gesture: Cell::new(None),
        geometry_field: glib::WeakRef::new(),
        geometry_rebase_pending: Cell::new(None),
        inspector_transition: Cell::new(false),
        boundary_release: Rc::default(),
        geometry_initializing: Cell::new(false),
        split,
        paned,
        inspector_scroll: scroll,
        inspector_pane,
        inspector_tabs,
        history_footer,
        dock_visible: Cell::new(false),
        drawer_opener: RefCell::new(None),
        manual_dock_width: Cell::new(None),
        dock_allocation: Cell::new(None),
        dock_width: Cell::new(300),
        setting_pane: Cell::new(false),
        rail,
        header,
        action_bar,
        action_bar_start,
        comparison_tools_revealer,
        comparison_filenames_revealer,
        image_actions,
        edit_actions,
        status,
        status_row,
        status_flash_until: Cell::new(None),
        notice,
        notice_bar,
        notice_generation: Cell::new(0),
        comparison_notice: Cell::new(None),
        replacement_notice_generation: Cell::new(0),
        pending_numeric: Cell::new(None),
        live_preview_dirty: Cell::new(false),
        numeric_error: Cell::new(None),
        zoom,
        adjust_kind,
        collapsed_operation: Cell::new(None),
        rebuilding_inspector: Cell::new(false),
        history_revision: Cell::new(None),
        buttons: RefCell::new(vec![]),
        actions: RefCell::new(vec![]),
        closed: Cell::new(false),
        quit_pending: Cell::new(false),
        export_cancel: RefCell::new(None),
        export_result: RefCell::new(String::new()),
        main_menu: OnceCell::new(),
        menu_command: Cell::new(None),
        search_button: OnceCell::new(),
        menu_host: route_overlay,
        close_prompt: OpenGate {
            value: Cell::new(false),
            workspace: weak.clone(),
        },
        panels_hidden: Cell::new(false),
        zoom_sync: Cell::new(false),
        wipe_sync: Cell::new(false),
        last_size: Cell::new((0, 0, 0)),
        last_canvas: Cell::new((0, 0, 0)),
        drag_origin: Cell::new([0.; 2]),
        drag_wipe: Cell::new(false),
        drag_active: Cell::new(false),
        drag_wipe_origin: Cell::new(0.5),
        holding_before: Cell::new(false),
        pointer: Cell::new(None),
        shortcut_overrides: RefCell::new(Default::default()),
        batch_inputs: RefCell::new(vec![]),
        batch_destination: RefCell::new(String::new()),
        batch_naming: RefCell::new("{name}".into()),
        batch_format: Cell::new(0),
        batch_policy: Cell::new(0),
        reviewed_redo: Cell::new(None),
        redo_prompt: Cell::new(false),
        selection_mode: Cell::new(0),
        selection_phase: Cell::new(false),
    });
    ui.install_actions();
    ui.install_context_actions();
    let align = gio::SimpleAction::new("compare-align-centers", None);
    align.set_enabled(false);
    let weak = Rc::downgrade(&ui);
    align.connect_activate(move |_, _| {
        if let Some(ui) = weak.upgrade() {
            ui.comparison_align_centers();
        }
    });
    ui.window.add_action(&align);
    ui.populate_chrome();
    ui.connect_input();
    ui.connect_instruments();
    ui.build_floating_controls();
    ui.connect_browser();
    let weak = Rc::downgrade(&ui);
    ui.pages.connect_visible_child_name_notify(move |_| {
        if let Some(ui) = weak.upgrade() {
            ui.coordinates.set_visible(false);
            if !ui.is_single_view() {
                ui.clear_viewer_arrow_hold();
            }
            if ui.is_browser() {
                ui.reset_notice();
            }
            if ui.is_single_view() {
                ui.update_instrument_actions();
                ui.refresh_image_info();
                ui.update_pointer_coordinates();
            }
        }
    });
    let weak = Rc::downgrade(&ui);
    ui.stage_pages.connect_visible_child_name_notify(move |_| {
        if let Some(ui) = weak.upgrade() {
            ui.coordinates.set_visible(false);
            if !ui.is_single_view() {
                ui.clear_viewer_arrow_hold();
            } else {
                ui.update_instrument_actions();
                ui.refresh_image_info();
                ui.update_pointer_coordinates();
            }
        }
    });
    if cold_open {
        let weak = Rc::downgrade(&ui);
        glib::idle_add_local_once(move || {
            if let Some(ui) = weak.upgrade().filter(|ui| !ui.closed.get()) {
                ui.refresh_recents();
            }
        });
    } else {
        ui.refresh_recents();
    }
    let weak = Rc::downgrade(&ui);
    pictures.connect_clicked(move |_| {
        if let Some(ui) = weak.upgrade() {
            ui.browse_pictures();
        }
    });
    ui.connect_comparison();
    ui.set_mode("editor");
    ui.set_viewer(true);
    ui.refresh_theme_widgets();
    let weak = Rc::downgrade(&ui);
    adw::StyleManager::default().connect_high_contrast_notify(move |_| {
        if let Some(ui) = weak.upgrade() {
            ui.refresh_theme();
        }
    });
    let weak = Rc::downgrade(&ui);
    adw::StyleManager::default().connect_dark_notify(move |style| {
        if let Some(ui) = weak.upgrade() {
            if style.is_high_contrast()
                || crate::preferences::CURRENT.get().theme == crate::preferences::Theme::System
            {
                ui.refresh_theme();
            }
        }
    });
    let weak = Rc::downgrade(&ui);
    if let Some(settings) = gtk::Settings::default() {
        settings.connect_gtk_theme_name_notify(move |_| {
            if let Some(ui) = weak.upgrade().filter(|_| {
                crate::preferences::CURRENT.get().theme == crate::preferences::Theme::System
            }) {
                ui.refresh_theme();
            }
        });
    }
    let weak = Rc::downgrade(&ui);
    ui.inspector_scroll
        .vadjustment()
        .connect_value_changed(move |adjustment| {
            if let Some(ui) = weak.upgrade() {
                if ui.inspector.is_mapped()
                    && !ui.rebuilding_inspector.get()
                    && ui.photo_presentation_tab.get() == ui.tabs.borrow().active
                    && ui.photo_scroll_restore.get() == photo::PhotoScrollRestore::Idle
                {
                    ui.photo_scroll.set(adjustment.value());
                }
            }
        });
    let weak = Rc::downgrade(&ui);
    ui.inspector.connect_map(move |_| {
        if let Some(ui) = weak.upgrade() {
            ui.restore_photo_scroll();
        }
    });
    let weak = Rc::downgrade(&ui);
    ui.inspector_pane.connect_unmap(move |_| {
        if let Some(ui) = weak.upgrade() {
            ui.dock_allocation.set(None);
        }
    });
    let weak = Rc::downgrade(&ui);
    ui.paned.connect_position_notify(move |pane| {
        if let Some(ui) = weak.upgrade() {
            if !ui.setting_pane.get()
                && !ui.split.is_collapsed()
                && ui.inspector_pane.is_mapped()
                && ui.dock_allocation.get() == Some((ui.client_width(), pane.width()))
            {
                let requested = pane.width() - pane.position() - ui.pane_separator_width();
                if requested != ui.dock_width.get() {
                    let width = requested.clamp(312, 344);
                    ui.manual_dock_width.set(Some(width));
                    ui.dock_width.set(width);
                    ui.allocate_dock();
                }
            }
        }
    });
    let weak = Rc::downgrade(&ui);
    dismiss.connect_clicked(move |_| {
        if let Some(ui) = weak.upgrade() {
            ui.clear_notice();
        }
    });
    let focus_weak = Rc::downgrade(&ui);
    window.connect_fullscreened_notify(move |_| {
        if let Some(ui) = focus_weak.upgrade() {
            ui.sync_fullscreen_chrome();
        }
    });
    let focus_weak = Rc::downgrade(&ui);
    window.connect_is_active_notify(move |window| {
        if !window.is_active() {
            if let Some(ui) = focus_weak.upgrade() {
                ui.clear_viewer_arrow_hold();
                ui.comparison_reset_interaction();
            }
        }
    });
    // The window owns the controller through its lifecycle handlers. On
    // approved close, move that ownership to the retirement source.
    let owner = Rc::new(RefCell::new(Some(ui.clone())));
    let close_owner = owner.clone();
    window.connect_close_request(move |_| {
        let controller = close_owner.borrow().clone();
        if let Some(ui) = controller {
            if ui.is_compare() && !ui.quit_pending.get() {
                ui.comparison_fullscreen(false);
                ui.set_mode("browser");
                return glib::Propagation::Stop;
            }
            if let Some(cancel) = ui.export_cancel.borrow().as_ref() {
                cancel.cancel();
                ui.quit_pending.set(false);
                ui.message("Cancelling export… Review the result before closing.");
                return glib::Propagation::Stop;
            }
            if ui.tabs.borrow().items.iter().any(Tab::dirty) {
                ui.quit_pending.set(true);
                ui.continue_quit();
                return glib::Propagation::Stop;
            }
            close_owner.take();
            let application = ui.window.application();
            ui.retire(application);
        }
        glib::Propagation::Proceed
    });
    let app = application.downgrade();
    window.connect_application_notify(move |window| {
        if window.application().is_none() {
            if let Some(ui) = owner.take() {
                ui.retire(app.upgrade().map(|app| app.upcast()));
            }
        }
    });
    let weak = Rc::downgrade(&ui);
    let listener = glib::MainContext::default().spawn_local_with_priority(
        glib::Priority::HIGH_IDLE,
        async move {
            while let Some(notification) =
                weak.upgrade().map(|ui| ui.worker.borrow().notification())
            {
                notification.await;
                let Some(ui) = weak.upgrade().filter(|ui| !ui.closed.get()) else {
                    break;
                };
                ui.drain_worker();
                ui.warm_adjacent_photos();
                ui.schedule_browser_thumbnails();
                ui.update_status();
            }
        },
    );
    ui.worker_listener.replace(Some(listener));
    let weak = Rc::downgrade(&ui);
    observe_layout(&window, move |_| {
        if let Some(ui) = weak.upgrade().filter(|ui| !ui.closed.get()) {
            ui.responsive();
            ui.sync_selection_timer();
        }
    });
    for property in ["default-width", "default-height", "scale-factor"] {
        let weak = Rc::downgrade(&ui);
        window.connect_notify_local(Some(property), move |_, _| {
            if let Some(ui) = weak.upgrade().filter(|ui| ui.window.is_mapped()) {
                ui.responsive();
            }
        });
    }
    ui
}
fn set_visible(widget: &impl IsA<gtk::Widget>, visible: bool) {
    if widget.is_visible() != visible {
        widget.set_visible(visible);
    }
}

fn header_back(
    page: &str,
    photo: bool,
    viewer: bool,
) -> Option<(&'static str, &'static str, &'static str)> {
    match page {
        "editor" if photo && !viewer => Some(("win.viewer", "Viewer", "Back to Viewer")),
        "compare" => Some(("win.browser", "Browse", "Back to Browse")),
        "editor" if photo => Some(("win.browser", "Browse", "Back to Browse")),
        _ => None,
    }
}

fn set_label(label: &gtk::Label, text: &str) {
    if label.text() != text {
        label.set_text(text);
    }
}

impl Workspace {
    fn retire(self: Rc<Self>, application: Option<gtk::Application>) {
        let hold = application.map(|application| application.hold());
        self.closed.set(true);
        self.context_menu.teardown();
        self.schedule_pulse();
        self.clear_viewer_arrow_hold();
        for listener in [&self.worker_listener, &self.thumbnail_listener] {
            if let Some(listener) = listener.take() {
                listener.abort();
            }
        }
        self.close_browser();
        self.worker.borrow_mut().shutdown();
        self.browser_worker
            .borrow_mut()
            .shutdown(browser_worker::BrowserWorker::shutdown);
        self.thumbnail_worker
            .borrow_mut()
            .shutdown(thumbnail_worker::ThumbnailWorker::shutdown);
        glib::timeout_add_local(Duration::from_millis(16), move || {
            let _hold = &hold;
            if self.retire_browser_models()
                && self.worker.borrow().finished()
                && self
                    .browser_worker
                    .borrow()
                    .finished(browser_worker::BrowserWorker::finished)
                && self
                    .thumbnail_worker
                    .borrow()
                    .finished(thumbnail_worker::ThumbnailWorker::finished)
            {
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            }
        });
    }

    fn schedule_pulse(&self) {
        let next = if self.closed.get() {
            None
        } else {
            self.next_pulse()
        };
        let mut pulse = self.pulse.borrow_mut();
        if let Some((current, _)) = pulse.as_ref() {
            if next.is_some_and(|next| *current <= next) {
                return;
            }
        }
        if let Some((_, source)) = pulse.take() {
            source.remove();
        }
        if let Some(next) = next {
            let weak = self.weak_self.clone();
            // Round up so deadline-based work never wakes early and rearms.
            let remaining = next.saturating_duration_since(Instant::now());
            let delay = Duration::from_millis(remaining.as_millis() as u64 + 1);
            let source = glib::timeout_add_local_once(delay, move || {
                let Some(ui) = weak.upgrade().filter(|ui| !ui.closed.get()) else {
                    return;
                };
                ui.pulse.take();
                ui.browser_pulse();
                ui.pulse_hud();
                ui.update_status();
            });
            *pulse = Some((next, source));
        }
    }

    fn next_pulse(&self) -> Option<Instant> {
        let tabs = self.tabs.borrow();
        let tab = tabs.active();
        let now = Instant::now();
        let photo = self.opening_photo.get().and_then(|(id, started)| {
            (self.replacement_load.get() == Some(id)
                || tab.is_some_and(|tab| self.photo_is_opening(tab)))
            .then_some(started)
        });
        let folder = self
            .browser
            .recent_folder_open
            .borrow()
            .as_ref()
            .map(|(_, started)| *started);
        let reveal_progress = match self.open_progress_folder.get() {
            None => [photo, folder].into_iter().flatten().min(),
            Some(false) => folder,
            Some(true) => None,
        }
        .map(|started| started + Duration::from_millis(240));
        let animate_progress = if (photo.is_some() || folder.is_some())
            && self.open_progress.settings().is_gtk_enable_animations()
        {
            self.open_progress_pulse
                .get()
                .map(|last| last + Duration::from_millis(90))
        } else {
            None
        };
        let preview = tab
            .filter(|_| self.is_single_view())
            .and_then(|tab| tab.pending_since)
            .filter(|started| self.preview_status_since.get() != Some(*started))
            .map(|started| started + Duration::from_millis(150));
        drop(tabs);
        [
            reveal_progress,
            animate_progress,
            preview,
            self.hud_deadline(),
            self.browser_deadline(now),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    fn drain_worker(self: &Rc<Self>) {
        while !self.closed.get() {
            let done = self.worker.borrow_mut().poll();
            let Some(done) = done else { break };
            self.completed(done);
            self.apply_ready_selection();
        }
    }

    fn button(&self, id: &str, icon: Option<&str>) -> gtk::Button {
        let a = actions::get(id);
        let b = if let Some(icon) = icon {
            gtk::Button::from_icon_name(icon)
        } else {
            gtk::Button::with_label(a.label)
        };
        b.set_action_name(Some(&format!("win.{id}")));
        let weak = self.weak_self.clone();
        b.connect_map(move |button| {
            if let Some(ui) = weak.upgrade() {
                ui.update_action_hint(a.id, button);
            }
        });
        self.buttons.borrow_mut().push((id.into(), b.clone()));
        b
    }
    fn action_hint(&self, action: &actions::Action) -> String {
        let binding = if matches!(action.id, "undo" | "redo") {
            self.binding_label(action).into()
        } else {
            action.shortcut_label()
        };
        if binding.is_empty() {
            action.label.into()
        } else {
            format!("{} · {binding}", action.label)
        }
    }
    fn populate_chrome(self: &Rc<Self>) {
        let brand = gtk::Image::from_resource(crate::app::SMALL_APP_ICON_RESOURCE);
        brand.set_widget_name("workspace-brand-icon");
        brand.add_css_class("workspace-brand-icon");
        brand.set_pixel_size(20);
        brand.set_accessible_role(gtk::AccessibleRole::Presentation);
        set_deferred_tooltip(&brand, "Visualysium");
        self.header.pack_start(&brand);
        self.header.pack_start(&self.workspace_back);
        let actions = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        actions.set_widget_name("header-actions");
        actions.set_direction(gtk::TextDirection::Ltr);
        actions.add_css_class("header-actions");
        actions.set_valign(gtk::Align::Center);
        let search = gtk::Button::from_icon_name("system-search-symbolic");
        search.set_widget_name("search");
        search.set_action_name(Some("win.search"));
        search.set_tooltip_text(Some("Search actions · Ctrl+K"));
        search.update_property(&[gtk::accessible::Property::Label("Search actions")]);
        let menu = gtk::MenuButton::builder()
            .icon_name("open-menu-symbolic")
            .build();
        menu.set_widget_name("main-menu");
        menu.set_tooltip_text(Some("Main menu"));
        menu.update_property(&[gtk::accessible::Property::Label("Main menu")]);
        let weak = Rc::downgrade(self);
        menu.set_create_popup_func(move |button| {
            if let Some(ui) = weak.upgrade() {
                if button.menu_model().is_some() {
                    return;
                }
                let model = ui.main_menu.get_or_init(gio::Menu::new);
                ui.refresh_main_menu();
                button.set_menu_model(Some(model));
            }
        });
        for control in [search.upcast_ref::<gtk::Widget>(), menu.upcast_ref()] {
            control.set_size_request(32, 32);
            control.add_css_class("header-control");
            actions.append(control);
        }
        self.search_button.set(search).unwrap();
        self.header.pack_end(&actions);
        // GTK layout containers can follow the global RTL default independently.
        for container in std::iter::successors(actions.parent(), gtk::Widget::parent)
            .take_while(|w| w != self.header.upcast_ref::<gtk::Widget>())
        {
            container.set_direction(gtk::TextDirection::Ltr);
        }
        self.populate_tool_chrome();
    }

    fn has_retained_photo(&self) -> bool {
        self.tabs
            .borrow()
            .active()
            .is_some_and(|tab| tab.dimensions().is_some())
    }

    fn first_command(&self) -> Option<(&'static str, &'static str)> {
        match self.active_page() {
            "compare" => Some(("close", "Exit Compare")),
            "browser" if self.has_retained_photo() => Some(("editor", "Return to Photo")),
            "editor" if !self.viewer.get() && self.has_retained_photo() => {
                Some(("viewer", "Return to Viewer"))
            }
            "editor" if self.viewer.get() && self.editable_photo_ready() => {
                Some(("edit-image", "Edit Image"))
            }
            _ => None,
        }
    }

    fn update_viewer_hint(&self) {
        let key = self.binding_label(actions::get("edit-image"));
        let mut text = String::from("Right-click for tools");
        if !key.is_empty() {
            text.push_str(&format!(" · {key} to edit"));
        }
        set_label(&self.viewer_hint, &text);
    }

    fn refresh_main_menu(&self) {
        self.update_viewer_hint();
        for (id, button) in self.buttons.borrow().iter() {
            if matches!(id.as_str(), "undo" | "redo") {
                self.update_action_hint(id, button);
            }
        }
        let action_section = |ids: &str| {
            let section = gio::Menu::new();
            for id in ids.split_whitespace() {
                let action = actions::get(id);
                let item = gio::MenuItem::new(Some(action.label), Some(&format!("win.{id}")));
                if let Some(accel) = self.action_keys(action).first() {
                    item.set_attribute_value("accel", Some(&accel.to_variant()));
                }
                section.append_item(&item);
            }
            section
        };
        let Some(menu) = self.main_menu.get() else {
            return;
        };
        menu.remove_all();
        let first = self.first_command();
        self.menu_command.set(first.map(|(id, _)| id));
        let opening = action_section("new open open-folder");
        if let Some((id, label)) = first {
            let item = gio::MenuItem::new(Some(label), Some(&format!("win.{id}")));
            if let Some(key) = self.action_keys(actions::get(id)).first() {
                item.set_attribute_value("accel", Some(&key.to_variant()));
            }
            if id == "edit-image" {
                item.set_attribute_value("hidden-when", Some(&"action-disabled".to_variant()));
            }
            opening.prepend_item(&item);
        }
        menu.append_section(None, &opening);
        menu.append_section(
            None,
            &action_section(if self.is_compare() {
                "copy-active-image save save-as export"
            } else {
                "copy-active-image save save-as export close"
            }),
        );
        let navigation = gio::Menu::new();
        for (label, groups) in [
            (
                "Browser",
                &[
                    (
                        "Navigate",
                        "browser location folder-up folder-refresh browser-nav",
                    ),
                    (
                        "Photographs",
                        "open-selected compare-selected comparison filmstrip previous-image next-image",
                    ),
                ][..],
            ),
            (
                "View",
                &[
                    (
                        "Canvas",
                        "fit actual toggle-actual zoom-in zoom-out zoom-200 zoom-300 zoom-400 pan pan-left pan-right pan-up pan-down",
                    ),
                    (
                        "Compare",
                        "before wipe hold-before compare-pane-1 compare-pane-2 compare-pane-3 compare-pane-4",
                    ),
                    ("Display", "histogram properties smoothing fullscreen"),
                ],
            ),
            (
                "Edit",
                &[
                    (
                        "Tools",
                        "undo redo navigate photography crop rotate resize transform masks marquee freehand contiguous",
                    ),
                    (
                        "Selection",
                        "select-all deselect selection-invert selection-apply selection-cancel selection-copy",
                    ),
                    (
                        "Layers and adjustments",
                        "rename duplicate delete-layer layer-up layer-down add-adjustment reset-adjustment remove-adjustment duplicate-adjustment adjustment-up adjustment-down",
                    ),
                ],
            ),
            (
                "Workspace",
                &[
                    ("Navigation", "search panels focus-next focus-prev"),
                    (
                        "Workflow",
                        "retry cancel-work history presets batch recovery",
                    ),
                ],
            ),
        ] {
            let submenu = gio::Menu::new();
            for &(heading, ids) in groups {
                let section = action_section(ids);
                if label == "View" && heading == "Compare" {
                    let align = gio::MenuItem::new(
                        Some("Align centers"),
                        Some("win.compare-align-centers"),
                    );
                    align.set_attribute_value("hidden-when", Some(&"action-disabled".to_variant()));
                    section.append_item(&align);
                }
                submenu.append_section(Some(heading), &section);
            }
            navigation.append_submenu(Some(label), &submenu);
        }
        menu.append_section(None, &navigation);
        menu.append_section(
            None,
            &action_section("preferences shortcuts help about quit"),
        );
    }

    fn populate_tool_chrome(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.split.connect_show_sidebar_notify(move |split| {
            if let Some(ui) = weak.upgrade() {
                if split.is_collapsed() && !split.shows_sidebar() && !ui.setting_pane.get() {
                    ui.dock_visible.set(false);
                    let previous = ui.inspector_transition.replace(true);
                    ui.cancel_inspector_input();
                    ui.restore_drawer_focus();
                    ui.inspector_transition.set(previous);
                }
            }
        });
        self.comparison_controls();
        self.populate_image_action_bar();
        let tool_list = gtk::Box::new(gtk::Orientation::Vertical, 0);
        tool_list.set_margin_top(8);
        let group = gtk::Box::new(gtk::Orientation::Vertical, 4);
        group.set_widget_name("edit-tool-group");
        tool_list.append(&group);
        for &(id, _, icon) in tools::TOOLS
            .iter()
            .filter(|(id, _, _)| tools::RAIL.contains(id))
        {
            let button = self.button(id, Some(icon));
            button.set_widget_name(id);
            button.add_css_class("flat");
            button.set_halign(gtk::Align::Center);
            let image = gtk::Image::from_icon_name(icon);
            image.set_pixel_size(18);
            let accent = gtk::Box::new(gtk::Orientation::Vertical, 0);
            accent.add_css_class("rail-accent");
            accent.set_halign(gtk::Align::Start);
            accent.set_valign(gtk::Align::Center);
            accent.set_can_target(false);
            let face = gtk::Overlay::new();
            face.set_child(Some(&image));
            face.add_overlay(&accent);
            face.set_measure_overlay(&accent, false);
            button.update_property(&[gtk::accessible::Property::Label(actions::get(id).label)]);
            button.set_child(Some(&face));
            group.append(&button);
        }
        let history_steps = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        history_steps.set_homogeneous(true);
        history_steps.set_hexpand(true);
        self.history_footer.append(&history_steps);
        for (id, icon) in [
            ("undo", "edit-undo-symbolic"),
            ("redo", "edit-redo-symbolic"),
            ("history", "document-open-recent-symbolic"),
        ] {
            let button = self.button(id, Some(icon));
            button.set_widget_name(&format!("history-{id}"));
            button.update_property(&[gtk::accessible::Property::Label(actions::get(id).label)]);
            if id == "history" {
                self.history_footer.append(&button);
            } else {
                history_steps.append(&button);
            }
        }
        self.update_tool_presentation();
        let tool_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vscrollbar_policy(gtk::PolicyType::Automatic)
            .vexpand(true)
            .child(&tool_list)
            .build();
        self.rail.append(&tool_scroll);
        self.refresh(true);
    }
    fn install_actions(self: &Rc<Self>) {
        for a in INVENTORY {
            let action = if [
                "viewer",
                "histogram",
                "properties",
                "smoothing",
                "keep-view",
                "filmstrip",
            ]
            .contains(&a.id)
            {
                gio::SimpleAction::new_stateful(
                    a.id,
                    None,
                    &matches!(a.id, "filmstrip" | "smoothing").to_variant(),
                )
            } else {
                gio::SimpleAction::new(a.id, None)
            };
            let id = a.id;
            let weak = Rc::downgrade(self);
            action.connect_activate(move |_, _| {
                if let Some(ui) = weak.upgrade() {
                    ui.dispatch_with_zoom_policy(id);
                }
            });
            if id == "filmstrip" {
                let weak = Rc::downgrade(self);
                action.connect_change_state(move |_, state| {
                    if let (Some(ui), Some(requested)) =
                        (weak.upgrade(), state.and_then(|value| value.get::<bool>()))
                    {
                        ui.browser.filmstrip_requested.set(requested);
                        ui.sync_filmstrip();
                    }
                });
            }
            self.window.add_action(&action);
            self.actions.borrow_mut().push((id.into(), action));
        }
        let open = gio::SimpleAction::new("open-file", Some(glib::VariantTy::STRING));
        let weak = Rc::downgrade(self);
        open.connect_activate(move |_, p| {
            if let (Some(ui), Some(uri)) = (weak.upgrade(), p.and_then(|v| v.get::<String>())) {
                if let Some(path) = gio::File::for_uri(&uri).path() {
                    let cold_open = ui.worker.borrow_mut().take_initial_open(&path);
                    if cold_open {
                        ui.open_path(path);
                        ui.worker.borrow_mut().discard_unadopted_predecode();
                        if ui.replacement_load.get().is_some() {
                            ui.set_welcome_status(Some((
                                "Opening your photograph…",
                                "Decode and metadata run in the background. You can open another document while this one loads.",
                            )));
                        }
                    } else if ui.is_compare() {
                        ui.comparison_add_paths(vec![path]);
                    } else {
                        ui.queue_secondary_open(path);
                    }
                } else {
                    ui.message(
                        "Choose a local file. Download or copy remote files to this device first.",
                    );
                }
            }
        });
        self.window.add_action(&open);
    }
    fn reset_notice(&self) {
        self.notice_generation
            .set(self.notice_generation.get().wrapping_add(1));
        self.clear_notice();
    }

    fn clear_notice(&self) {
        self.comparison_notice.set(None);
        self.notice_bar.set_visible(false);
        self.notice.set_text("");
        set_tooltip_if_changed(&self.notice, None);
    }

    fn message(&self, text: &str) {
        self.viewer_hint.set_visible(false);
        self.comparison_notice.set(None);
        self.numeric_error.set(None);
        self.notice.set_text(text);
        set_tooltip_if_changed(&self.notice, Some(text));
        self.notice_bar.set_visible(true);
    }
    /// Resolve a native numeric field before changing its document or target.
    fn finish_input(self: &Rc<Self>) -> bool {
        let mut focused = gtk::prelude::GtkWindowExt::focus(&self.window);
        while let Some(widget) = focused {
            if let Some(spin) = stepper::from_widget(&widget) {
                spin.update();
                break;
            }
            focused = widget.parent();
        }
        if self.has_invalid_photo_input() {
            self.message("Correct or cancel the invalid value before leaving editing.");
            return false;
        }
        let tool = self.active_tool.get();
        let geometry = ["crop", "rotate", "resize", "transform"].contains(&tool);
        let fields = if geometry {
            self.tool_pages
                .child_by_name(tool)
                .map_or_else(Vec::new, |panel| self.geometry_fields(tool, &panel))
        } else {
            stepper::steppers_in(self.tool_pages.upcast_ref())
        };
        if !self.viewer.get() && fields.iter().any(|spin| spin.has_css_class("error")) {
            self.message("Correct or cancel the invalid tool value before leaving editing.");
            return false;
        }
        // A file dialog can leave its parent insensitive. Explicitly clear the
        // old field even when grabbing canvas focus cannot yet succeed.
        gtk::prelude::GtkWindowExt::set_focus(&self.window, None::<&gtk::Widget>);
        self.canvas.grab_focus();
        if self
            .tabs
            .borrow()
            .active()
            .and_then(|t| t.session.as_ref())
            .is_some_and(|s| s.has_draft())
        {
            let applied = Rc::new(Cell::new(false));
            let success = applied.clone();
            self.edit(
                move |s| {
                    if geometry {
                        s.cancel()?;
                    } else {
                        s.commit()?;
                    }
                    success.set(true);
                    Ok(())
                },
                false,
            );
            if !applied.get() {
                return false;
            }
        }
        !self.redo_prompt.get()
            && !self.has_invalid_photo_input()
            && !self
                .tabs
                .borrow()
                .active()
                .and_then(|t| t.session.as_ref())
                .is_some_and(|s| s.has_draft())
    }
    fn has_invalid_photo_input(&self) -> bool {
        stepper::steppers_in(self.inspector.upcast_ref())
            .into_iter()
            .any(|spin| spin.has_css_class("error"))
    }
    fn refresh(self: &Rc<Self>, rebuild: bool) {
        self.sync_canvas();
        self.reveal_open_photo();
        self.update_status();
        self.refresh_image_info();
        self.sync_selection_display();
        self.update_actions();
        if rebuild {
            self.rebuild_inspector();
        } else if !self.viewer.get() {
            let current = self.tabs.borrow().active().and_then(|tab| {
                tab.session
                    .as_ref()
                    .map(|session| (tab.id, session.document.revision()))
            });
            if current != self.history_revision.get() {
                if let Some((tab, _)) = current {
                    self.rebuild_history(tab);
                    self.update_actions();
                }
            }
        }
        self.update_local_overlay();
        self.update_pointer_coordinates();
        self.resume_prepared_action();
    }
    fn sync_canvas(&self) {
        if self.provisional.ticket().is_some() {
            self.stack.set_visible_child_name("canvas");
            return;
        }
        self.sync_selection_display();
        {
            let mut tabs = self.tabs.borrow_mut();
            if let Some(tab) = tabs.active_mut() {
                if let Some(dimensions) = tab.dimensions() {
                    tab.view_mut().reconcile(
                        dimensions,
                        [
                            self.canvas.width().max(1) as f64,
                            self.canvas.height().max(1) as f64,
                        ],
                        self.canvas.scale_factor(),
                    );
                }
            }
        }
        let tabs = self.tabs.borrow();
        drop(
            self.fit_frame
                .borrow_mut()
                .take_if(|frame| Some(frame.identity.tab) != tabs.active),
        );
        if let Some(tab) = tabs.active() {
            if self.photo_is_opening(tab) {
                return;
            }
            if let Some(d) = tab.dimensions() {
                self.canvas
                    .update_property(&[gtk::accessible::Property::Label(&format!(
                        "Image canvas, {} · {} × {}",
                        tab.title, d[0], d[1]
                    ))]);
                self.stack.set_visible_child_name("canvas");
                let fit = tab.viewing.as_ref().map(|v| &v.fit);
                let show_fit = fit.is_some() && tab.session.is_none() && tab.view().fit;
                let fallback = fit.cloned().or_else(|| {
                    self.fit_frame
                        .borrow()
                        .as_ref()
                        .filter(|frame| frame.identity.tab == tab.id)
                        .map(|frame| frame.current.clone())
                });
                self.canvas.set_fit_fallback(fallback);
                self.canvas.install_editor(
                    tab.current_stamp,
                    if show_fit {
                        fit.cloned()
                    } else {
                        tab.current.clone()
                    },
                    tab.before.clone(),
                    d,
                    tab.view(),
                    [
                        if show_fit { None } else { tab.current_region },
                        tab.before_region,
                    ],
                );
                self.canvas.set_comparison(
                    if self.holding_before.get() {
                        1
                    } else {
                        tab.comparison
                    },
                    tab.wipe,
                );
                self.wipe_sync.set(true);
                if let Some(toggle) =
                    find_named_widget(self.edit_actions.upcast_ref(), "comparison-toggle")
                        .and_then(|w| w.downcast::<gtk::ToggleButton>().ok())
                {
                    toggle.set_active(tab.comparison != 0);
                    toggle.set_label(if tab.comparison == 1 {
                        "Full Before"
                    } else {
                        "Before / after"
                    });
                }
                self.wipe_sync.set(false);
                self.update_comparison_overlay();
                return;
            }
            self.set_welcome_status(Some((
                if tab.opening {
                    "Opening your photograph…"
                } else {
                    "The document could not be opened"
                },
                if tab.opening {
                    "Decode and metadata run in the background. You can open another document while this one loads."
                } else {
                    tab.error
                        .as_deref()
                        .unwrap_or("Retry Open or choose another local file.")
                },
            )));
        } else {
            self.canvas.clear_editor();
            self.set_welcome_status(None);
        }
        self.stack.set_visible_child_name("welcome");
        self.comparison_grip.set_visible(false);
        self.before_chip.set_visible(false);
        self.after_chip.set_visible(false);
    }

    fn set_welcome_status(&self, status: Option<(&str, &str)>) {
        let active = status.is_some();
        if self.welcome_status_active.replace(active) != active {
            self.welcome_logo.set_visible(!active);
            self.welcome_status_box.set_visible(active);
            if active {
                self.welcome_hero_slot
                    .reorder_child_after(&self.welcome_status_box, Some(&self.welcome_wordmark));
            } else {
                self.welcome_hero_slot
                    .reorder_child_after(&self.welcome_wordmark, Some(&self.welcome_logo));
            }
            self.welcome_backdrop.queue_draw();
        }
        if let Some((title, desc)) = status {
            self.welcome_status_title.set_text(title);
            self.welcome_status_desc.set_text(desc);
        }
    }

    pub(super) fn set_welcome_drag_state(&self, state: u8) {
        if self.welcome_drag_state.replace(state) != state {
            match state {
                1 => {
                    self.welcome_drop_cue.set_text("Release to open");
                    self.welcome_drop_cue.add_css_class("drag-valid");
                }
                2 => {
                    self.welcome_drop_cue
                        .set_text("Choose a local photo or folder");
                    self.welcome_drop_cue.remove_css_class("drag-valid");
                }
                _ => {
                    self.welcome_drop_cue
                        .set_text("Drop a photo or folder anywhere in this window");
                    self.welcome_drop_cue.remove_css_class("drag-valid");
                }
            }
            self.welcome_backdrop.queue_draw();
        }
    }

    fn photo_is_opening(&self, tab: &Tab) -> bool {
        self.opening_photo.get().is_some_and(|(id, _)| id == tab.id)
            && tab.current.is_none()
            && tab.error.is_none()
    }

    fn begin_photo_open(&self, id: TabId) {
        let started = self
            .opening_photo
            .get()
            .map_or_else(Instant::now, |(_, start)| start);
        self.opening_photo.set(Some((id, started)));
    }

    fn reveal_open_photo(self: &Rc<Self>) {
        if self.replacement_load.get().is_some() {
            return;
        }
        let Some((id, _)) = self.opening_photo.get() else {
            return;
        };
        let path = {
            let tabs = self.tabs.borrow();
            let Some(tab) = tabs.active().filter(|tab| tab.id == id) else {
                self.opening_photo.set(None);
                return;
            };
            if self.photo_is_opening(tab) {
                return;
            }
            tab.current.as_ref().and_then(|_| tab.source.clone())
        };
        self.opening_photo.set(None);
        if let Some(path) = path {
            if !self.is_single_view() {
                self.set_mode("editor");
                self.index_image_folder_after_paint(path);
            }
        }
    }

    pub(super) fn active_page(&self) -> &'static str {
        if self.pages.visible_child_name().as_deref() == Some("browser") {
            "browser"
        } else if self.stage_pages.visible_child_name().as_deref() == Some("compare") {
            "compare"
        } else {
            "editor"
        }
    }

    pub(super) fn is_browser(&self) -> bool {
        self.active_page() == "browser"
    }

    pub(super) fn is_compare(&self) -> bool {
        self.active_page() == "compare"
    }

    pub(super) fn is_single_view(&self) -> bool {
        self.active_page() == "editor"
    }

    pub(super) fn is_viewing_stage(&self) -> bool {
        !self.is_browser()
    }

    fn update_open_progress(&self, opening: bool) {
        let folder = self
            .browser
            .recent_folder_open
            .borrow()
            .as_ref()
            .is_some_and(|(_, started)| started.elapsed() >= Duration::from_millis(240));
        let photo = opening
            && self
                .opening_photo
                .get()
                .is_some_and(|(_, started)| started.elapsed() >= Duration::from_millis(240));
        if !folder && !photo {
            set_visible(&self.open_progress, false);
            self.open_progress_folder.set(None);
            self.open_progress_pulse.set(None);
            return;
        }
        let animations = self.open_progress.settings().is_gtk_enable_animations();
        if self
            .open_progress_pulse
            .get()
            .is_none_or(|last| animations && last.elapsed() >= Duration::from_millis(90))
        {
            self.open_progress.pulse();
            self.open_progress_pulse.set(Some(Instant::now()));
        }
        if self.open_progress_folder.replace(Some(folder)) != Some(folder) {
            self.open_progress
                .update_property(&[gtk::accessible::Property::Label(if folder {
                    "Opening recent folder"
                } else {
                    "Opening photograph"
                })]);
        }
        set_visible(&self.open_progress, true);
    }

    pub(super) fn sync_header(&self) {
        let tabs = self.tabs.borrow();
        let page = self.active_page();
        let on_photo =
            page == "editor" && self.stack.visible_child_name().as_deref() == Some("canvas");
        let photo = tabs
            .active()
            .filter(|tab| on_photo && tab.dimensions().is_some());
        self.update_header(page, photo);
    }

    fn update_header(&self, page: &str, photo: Option<&Tab>) {
        let back = header_back(page, photo.is_some(), self.viewer.get());
        set_visible(&self.workspace_back, back.is_some());
        if let Some((action, label, description)) = back {
            if self.workspace_back.action_name().as_deref() != Some(action) {
                self.workspace_back.set_action_name(Some(action));
                self.back_label.set_text(label);
                self.workspace_back.set_tooltip_text(Some(description));
                self.workspace_back
                    .update_property(&[gtk::accessible::Property::Label(description)]);
            }
        }
        let title = if page == "compare" {
            Some(format!("Compare · {} photos", self.comparison.occupied()))
        } else if page == "browser" {
            Some(self.browser.folder_title())
        } else {
            photo.map(|tab| tab.title.clone())
        };
        if let Some(title) = title {
            if self.header_document_title.text() != title {
                self.header_document_title.set_text(&title);
                self.header_document_title
                    .update_property(&[gtk::accessible::Property::Label(&title)]);
            }
            set_tooltip_if_changed(&self.header_document_title, Some(&title));
            if self.window_title.visible_child_name().as_deref() != Some("document") {
                self.window_title.set_visible_child_name("document");
            }
        } else {
            if self.window_title.visible_child_name().as_deref() != Some("brand") {
                self.window_title.set_visible_child_name("brand");
                set_tooltip_if_changed(&self.header_document_title, None);
            }
        }
    }

    fn update_status(&self) {
        let mut tooltip = None;
        if let Some(label) = self.edit_backend_status.upgrade() {
            set_label(&label, self.worker.borrow().edit_backend_state().label());
        }
        let tabs = self.tabs.borrow();
        let page = self.active_page();
        let on_photo = page == "editor";
        let editing = on_photo && !self.viewer.get();
        self.worker
            .borrow()
            .set_edit_viewport(tabs.active.filter(|_| editing));
        let comparing = page == "compare";
        if let Some(align) = self
            .window
            .lookup_action("compare-align-centers")
            .and_downcast::<gio::SimpleAction>()
        {
            if align.is_enabled() != comparing {
                align.set_enabled(comparing);
            }
        }
        let show_photo_bar = on_photo
            && !self.window.is_fullscreen()
            && self.stack.visible_child_name().as_deref() == Some("canvas");
        let show_compare_bar = comparing && !self.comparison.fullscreen.get();
        let show_action_bar = show_photo_bar || show_compare_bar;
        set_visible(&self.action_bar, show_action_bar);
        set_visible(&self.action_bar_start, !comparing);
        let action_page = if editing { "edit" } else { "viewer" };
        if self.action_bar_start.visible_child_name().as_deref() != Some(action_page) {
            self.action_bar_start.set_visible_child_name(action_page);
        }
        if comparing {
            set_visible(&self.comparison_tools_revealer, true);
            set_visible(&self.comparison_filenames_revealer, true);
        }
        for revealer in [
            &self.comparison_tools_revealer,
            &self.comparison_filenames_revealer,
        ] {
            if revealer.reveals_child() != comparing {
                revealer.set_reveal_child(comparing);
            }
        }
        if !comparing {
            if !self.comparison_tools_revealer.is_child_revealed() {
                set_visible(&self.comparison_tools_revealer, false);
            }
            if !self.comparison_filenames_revealer.is_child_revealed() {
                set_visible(&self.comparison_filenames_revealer, false);
            }
        }
        set_visible(&self.comparison.topbar, true);
        set_visible(&self.edit_actions, editing);
        let photo = tabs
            .active()
            .filter(|tab| on_photo && tab.dimensions().is_some());
        self.update_header(page, photo);
        let opening = self.opening_photo.get().is_some() && self.replacement_load.get().is_some()
            || tabs.active().is_some_and(|tab| self.photo_is_opening(tab));
        self.update_open_progress(opening);
        let displayed = photo.filter(|t| {
            !editing
                && !opening
                && t.current.is_some()
                && t.error.is_none()
                && self.editable_photo_ready()
        });
        if let Some(tab) = displayed {
            if self.hint_shown.get().is_none() && !self.notice_bar.is_visible() {
                self.hint_shown.set(Some(tab.id));
                self.update_viewer_hint();
                self.viewer_hint.set_visible(true);
                let hint = self.viewer_hint.downgrade();
                glib::timeout_add_local_once(Duration::from_secs(4), move || {
                    if let Some(hint) = hint.upgrade() {
                        hint.set_visible(false);
                    }
                });
            }
        }
        if displayed.map(|t| t.id) != self.hint_shown.get() {
            set_visible(&self.viewer_hint, false);
        }
        self.preview_status_since.set(
            tabs.active()
                .and_then(|tab| tab.pending_since)
                .filter(|started| started.elapsed() >= Duration::from_millis(150)),
        );
        drop(tabs);
        self.schedule_pulse();
        let tabs = self.tabs.borrow();
        let on_browser = page == "browser";
        self.browser.sync_thumb_zoom(on_browser);
        if on_browser {
            self.set_status_text(&self.browser.status(), None);
            return;
        }
        if comparing {
            self.set_status_text(&self.comparison_status(), None);
            return;
        }
        let mut text = if let Some(t) = tabs.active() {
            let state = if opening {
                "Opening photograph…"
            } else if t.viewing.as_ref().is_some_and(|v| v.preparing.is_some()) {
                "Preparing photograph…"
            } else if t.saving {
                "Saving your project…"
            } else if t.error.is_some() {
                "Error · see notification"
            } else if t
                .pending_since
                .is_some_and(|t| t.elapsed() >= Duration::from_millis(150))
            {
                "Preview updating…"
            } else {
                ""
            };
            if let Some(d) = t.dimensions() {
                let size = [
                    f64::from(self.canvas.width()),
                    f64::from(self.canvas.height()),
                ];
                let percent = t.view().factor(d, size, self.canvas.scale_factor())
                    * f64::from(self.canvas.scale_factor())
                    * 100.;
                if !self.zoom_has_draft() && self.zoom.value() != percent.clamp(1., 6400.) {
                    self.zoom_sync.set(true);
                    self.zoom.set_value(percent);
                    self.zoom_sync.set(false);
                }
                let saved_state = if t.readonly.is_some() {
                    "Read only"
                } else if t.dirty() {
                    "Unsaved"
                } else if t.session.as_ref().is_none_or(|s| s.path().is_none()) {
                    "Unedited"
                } else {
                    "Saved"
                };
                tooltip = Some(match saved_state {
                    "Saved" => "Project saved",
                    "Unsaved" => "Unsaved changes",
                    "Read only" => "Read only",
                    _ => "Unedited",
                });
                if self.viewer.get() {
                    let exif_state = self.histogram.borrow();
                    let ready_exif = exif_state
                        .exif
                        .as_ref()
                        .filter(|(id, path, _)| *id == t.id && t.source.as_ref() == Some(path))
                        .and_then(|(_, _, data)| match data {
                            info_overlay::Data::Ready(facts) => Some(facts),
                            _ => None,
                        });
                    let fallback_format = t
                        .source
                        .as_deref()
                        .and_then(info_overlay::short_format_from_path);
                    let format = ready_exif
                        .and_then(|facts| facts.short_format())
                        .or(fallback_format.as_deref());
                    let size_bytes =
                        ready_exif.and_then(|facts| facts.size_bytes()).or_else(|| {
                            t.source
                                .as_deref()
                                .and_then(|path| self.browser.entry_size(path))
                        });
                    let filename = t
                        .source
                        .as_deref()
                        .and_then(|path| path.file_name())
                        .and_then(|name| name.to_str())
                        .or(Some(t.title.as_str()));
                    let folder_position = t
                        .source
                        .as_deref()
                        .and_then(|path| self.browser.viewer_position(path));
                    let camera_preview = t.session.is_none()
                        && t.viewing
                            .as_ref()
                            .is_some_and(|view| view.source.camera_preview);
                    let mut footer =
                        info_overlay::format_viewer_footer(&info_overlay::ViewerFooterInput {
                            dimensions: d,
                            bits_per_pixel: ready_exif.and_then(|facts| facts.bits_per_pixel()),
                            format,
                            size_bytes,
                            date: ready_exif.and_then(|facts| facts.footer_date()),
                            filename,
                            folder_position,
                            zoom_percent: percent,
                            camera_preview,
                            state,
                            window_width: self.window.width(),
                        });
                    drop(exif_state);
                    if matches!(saved_state, "Unsaved" | "Read only") {
                        footer.push_str(" · ");
                        footer.push_str(saved_state);
                    }
                    footer
                } else {
                    let mut text = format!("{} × {}", d[0], d[1]);
                    if t.session.is_none()
                        && t.viewing
                            .as_ref()
                            .is_some_and(|view| view.source.camera_preview)
                    {
                        text.push_str(" · Camera JPEG preview");
                    }
                    if let Some(draft) = self.geometry_draft_status() {
                        text.push_str(" · ");
                        text.push_str(draft);
                    }
                    if !state.is_empty() {
                        text.push_str(" · ");
                        text.push_str(state);
                    }
                    use crate::worker::EditBackendState::*;
                    let indicator = match self.worker.borrow().edit_backend_state() {
                        CpuFallbackBusy => Some("Edit: CPU fallback (GPU busy)"),
                        CpuFallbackFault => Some("Edit: CPU fallback (GPU fault)"),
                        GpuUnavailable => Some("Edit: GPU unavailable"),
                        _ => None,
                    };
                    if let Some(indicator) = indicator {
                        text.push_str(" · ");
                        text.push_str(indicator);
                    }
                    format!("{text} · {saved_state}")
                }
            } else {
                if state.is_empty() {
                    "Opening photograph…".into()
                } else {
                    state.into()
                }
            }
        } else {
            "Open a photograph to begin".into()
        };
        if self.image_info.suppressed() {
            text.push_str(info_overlay::ENLARGE_READOUTS);
        }
        self.set_status_text(&text, tooltip);
        let can_zoom = tabs.active().is_some_and(|t| t.dimensions().is_some());
        if self.zoom.root().get_sensitive() != can_zoom {
            self.zoom.set_sensitive(can_zoom);
        }
    }
    fn set_status_text(&self, text: &str, tooltip: Option<&str>) {
        if self
            .status_flash_until
            .get()
            .is_some_and(|until| Instant::now() < until)
        {
            return;
        }
        set_label(&self.status, text);
        set_tooltip_if_changed(&self.status, tooltip);
    }
    fn update_actions(&self) {
        let geometry_reason = self
            .tabs
            .borrow()
            .active()
            .and_then(|t| t.session.as_ref())
            .map(|s| {
                let state = s.snapshot().state;
                editor::tree(&state)
                    .into_iter()
                    .any(|(id, _)| editor::effectively_locked(&state, id))
            });
        for button in self.geometry_buttons.borrow().iter() {
            button.set_sensitive(geometry_reason == Some(false));
            set_tooltip_if_changed(button, Some(match geometry_reason {
                None => "Open an editable document before applying geometry.",
                Some(true) => {
                    "Canvas geometry affects locked content. Explicitly unlock it before applying."
                }
                Some(false) => {
                    "Apply one typed, validated canvas edit; prior pixels are retained if rejected."
                }
            }));
        }
        self.update_geometry_actions();
        self.sync_context_actions(geometry_reason == Some(true));
        if self.main_menu.get().is_some()
            && self.first_command().map(|(id, _)| id) != self.menu_command.get()
        {
            self.refresh_main_menu();
        }
        self.sync_filmstrip();

        for (id, a) in self.actions.borrow().iter() {
            a.set_enabled(self.reason(id).is_none());
        }
        for (id, button) in self.buttons.borrow().iter() {
            self.update_action_hint(id, button);
        }
    }
    fn update_action_hint(&self, id: &str, button: &gtk::Button) {
        if !button.is_mapped() {
            return;
        }
        let action = actions::get(id);
        let tip = if let Some(reason) = self.reason(id) {
            format!("{} — {reason}", action.label)
        } else {
            self.action_hint(action)
        };
        set_tooltip_if_changed(button, Some(&tip));
    }
    fn change_view(
        self: &Rc<Self>,
        change: impl FnOnce(&mut crate::view::View, [u32; 2], [f64; 2], i32),
    ) {
        let size = [
            f64::from(self.canvas.width()),
            f64::from(self.canvas.height()),
        ];
        let scale = self.canvas.scale_factor();
        let editable = {
            let mut tabs = self.tabs.borrow_mut();
            let Some(t) = tabs.active_mut() else {
                return;
            };
            let Some(d) = t.dimensions() else {
                return;
            };
            let before = (t.view().fit, t.view().zoom);
            change(t.view_mut(), d, size, scale);
            if t.session.is_none() && !t.view().fit {
                if let Some(view) = t.viewing.as_ref().filter(|view| view.source.camera_preview) {
                    let limit = f64::from(view.fit.width().max(view.fit.height()))
                        / f64::from(d[0].max(d[1]));
                    t.view_mut().zoom = t.view().zoom.min(limit);
                }
            }
            t.view_mut().reconcile(d, size, scale);
            if before != (t.view().fit, t.view().zoom) {
                self.actual_tabs.borrow_mut().remove(&t.id);
            }
            t.session.is_some()
        };
        if editable {
            self.schedule_view_render();
        } else {
            self.schedule_view_detail();
        }
        self.sync_canvas();
        self.update_pointer_coordinates();
        self.update_status();
        self.sync_zoom_presets();
        self.warm_adjacent_photos();
    }
    fn zoom_to(self: &Rc<Self>, zoom: f64) {
        if let Some(id) = self.tabs.borrow().active {
            self.actual_tabs.borrow_mut().remove(&id);
        }
        self.change_view(|v, d, size, scale| {
            v.zoom_at(zoom, [size[0] / 2., size[1] / 2.], d, size, scale)
        });
    }
    fn dispatch_with_zoom_policy(self: &Rc<Self>, id: &str) {
        let actual = self.is_single_view()
            && (id == "actual"
                || (id == "toggle-actual"
                    && self
                        .tabs
                        .borrow()
                        .active()
                        .is_some_and(|tab| tab.view().fit)));
        self.dispatch(id);
        if actual {
            if let Some(id) = self.tabs.borrow().active {
                self.actual_tabs.borrow_mut().insert(id);
            }
        }
        self.sync_zoom_presets();
    }

    fn zoom_has_draft(&self) -> bool {
        editable_focus(&self.window)
            .is_some_and(|focus| focus == *self.zoom.root() || focus.is_ancestor(self.zoom.root()))
            && self.zoom.text().trim().trim_end_matches('%') != format!("{:.0}", self.zoom.value())
    }
    fn hold_before(&self, held: bool) {
        let next = held && !self.viewer.get();
        if self.holding_before.replace(next) != next {
            self.sync_canvas();
        }
    }
    fn responsive(self: &Rc<Self>) {
        let size = (
            self.client_width(),
            self.window.height(),
            self.window.scale_factor(),
        );
        let canvas_size = (
            self.canvas.width(),
            self.canvas.height(),
            self.canvas.scale_factor(),
        );
        let size_changed = self.last_size.replace(size) != size;
        let canvas_changed = self.last_canvas.replace(canvas_size) != canvas_size;
        if !size_changed && !canvas_changed {
            if !self.split.is_collapsed()
                && self.inspector_pane.is_mapped()
                && self.dock_allocation.get().is_none()
            {
                self.layout_inspector();
            }
            return;
        }
        if size_changed {
            self.browser_responsive();
            self.compact_action_bar(size.0);
        }
        self.layout_inspector();
        self.allocate_image_info();
        self.sync_canvas();
        self.reissue_pending_fit();
        if canvas_changed && !self.browser.filmstrip_resizing.get() {
            let editable = self
                .tabs
                .borrow()
                .active()
                .is_some_and(|t| t.session.is_some());
            if editable {
                if let Some(t) = self.tabs.borrow_mut().active_mut() {
                    t.view_mut().epoch += 1;
                }
                self.schedule_active();
            } else {
                self.schedule_view_detail();
            }
        }
        self.warm_adjacent_photos();
        self.update_pointer_coordinates();
        self.update_status();
    }
    fn client_width(&self) -> i32 {
        self.window
            .content()
            .map_or(self.window.width(), |content| content.width())
    }
    fn default_dock_width(width: i32) -> i32 {
        match width {
            1600.. => 344,
            1400..=1599 => 336,
            1200..=1399 => 320,
            _ => 312,
        }
    }
    fn pane_separator_width(&self) -> i32 {
        std::iter::successors(self.paned.first_child(), gtk::Widget::next_sibling)
            .find(|child| child.css_name() == "separator")
            .map_or(0, |separator| {
                separator.measure(gtk::Orientation::Horizontal, -1).0
            })
    }
    fn allocate_dock(&self) {
        self.setting_pane.set(true);
        self.paned.set_position(
            (self.paned.width() - self.pane_separator_width() - self.dock_width.get()).max(0),
        );
        self.setting_pane.set(false);
    }
    fn layout_inspector(&self) {
        let width = self.client_width();
        let collapsed = width < 900;
        if collapsed != self.split.is_collapsed() {
            self.dock_allocation.set(None);
            let focus = gtk::prelude::GtkWindowExt::focus(&self.window)
                .filter(|focus| focus.is_ancestor(&self.inspector_pane));
            let previous = self.inspector_transition.replace(true);
            self.cancel_inspector_input();
            self.setting_pane.set(true);
            self.split.set_show_sidebar(false);
            if collapsed {
                self.paned.set_end_child(gtk::Widget::NONE);
                self.inspector_pane.set_width_request(-1);
                self.inspector_pane.set_visible(true);
                self.split.set_collapsed(true);
                self.split.set_sidebar(Some(&self.inspector_pane));
                if focus.is_some() {
                    self.canvas.grab_focus();
                }
            } else {
                self.split.set_sidebar(gtk::Widget::NONE);
                self.split.set_collapsed(false);
                self.inspector_pane.set_width_request(312);
                self.paned.set_end_child(Some(&self.inspector_pane));
                let visible = !self.viewer.get() && !self.is_compare();
                self.dock_visible.set(visible);
                self.inspector_pane.set_visible(visible);
                if let Some(focus) = focus {
                    focus.grab_focus();
                }
            }
            self.setting_pane.set(false);
            self.inspector_transition.set(previous);
        }
        if collapsed {
            let drawer_width = f64::from((self.split.width() - 16).clamp(0, 320));
            if self.split.min_sidebar_width() != drawer_width {
                self.split.set_min_sidebar_width(0.);
                self.split.set_max_sidebar_width(drawer_width);
                self.split.set_min_sidebar_width(drawer_width);
            }
        } else {
            self.dock_width.set(
                self.manual_dock_width
                    .get()
                    .unwrap_or_else(|| Self::default_dock_width(width)),
            );
            let allocation = (width, self.paned.width());
            if self.inspector_pane.is_mapped() && allocation.1 > 0 {
                // GtkPaned may adjust its position on the first allocation after
                // a resize or reveal. Record manual changes once the dock settles.
                if self.inspector_pane.width() == self.dock_width.get() {
                    self.dock_allocation.set(Some(allocation));
                } else {
                    self.dock_allocation.set(None);
                    self.allocate_dock();
                }
            }
        }
    }
    fn inspector_shown(&self) -> bool {
        if self.split.is_collapsed() {
            self.split.shows_sidebar()
        } else {
            self.inspector_pane.get_visible()
        }
    }
    fn restore_drawer_focus(&self) {
        if !self
            .drawer_opener
            .take()
            .and_then(|opener| opener.upgrade())
            .is_some_and(|opener| opener.is_mapped() && opener.grab_focus())
        {
            self.canvas.grab_focus();
        }
    }
    fn show_inspector(&self, shown: bool) {
        self.dock_visible.set(shown);
        let previous = self.inspector_transition.replace(true);
        if !shown && self.inspector_shown() {
            self.cancel_inspector_input();
        }
        if self.split.is_collapsed() {
            if shown && !self.split.shows_sidebar() {
                self.drawer_opener.replace(
                    gtk::prelude::GtkWindowExt::focus(&self.window)
                        .map(|widget| widget.downgrade()),
                );
            }
            self.split.set_show_sidebar(shown);
            if shown
                && !gtk::prelude::GtkWindowExt::focus(&self.window)
                    .is_some_and(|focus| focus.is_ancestor(&self.inspector_pane))
            {
                self.inspector_tabs
                    .child_focus(gtk::DirectionType::TabForward);
            }
        } else {
            if shown != self.inspector_pane.get_visible() {
                self.dock_allocation.set(None);
                self.inspector_pane.set_visible(shown);
            }
        }
        self.inspector_transition.set(previous);
    }
    fn focus_region(&self, reverse: bool) {
        if self.is_browser() {
            self.browser
                .focus_region(gtk::prelude::GtkWindowExt::focus(&self.window), reverse);
            return;
        }
        self.reveal_hud();
        let regions: Vec<gtk::Widget> = if self.is_compare() {
            let mut regions = vec![
                self.header.clone().upcast(),
                self.action_bar.clone().upcast(),
            ];
            regions.extend(
                self.comparison
                    .panes
                    .iter()
                    .filter(|p| p.canvas.is_mapped())
                    .map(|p| p.canvas.clone().upcast::<gtk::Widget>()),
            );
            regions.push(self.comparison.percent.root().clone().upcast());
            regions.push(self.browser.filmstrip.clone().upcast());
            regions
        } else {
            let mut regions = vec![self.header.clone().upcast()];
            regions.extend([
                self.action_bar.clone().upcast(),
                self.rail.clone().upcast(),
                self.canvas.clone().upcast(),
                self.inspector_pane.clone().upcast(),
                self.zoom.root().clone().upcast(),
                self.browser.filmstrip.clone().upcast(),
            ]);
            regions
        };
        let focus = gtk::prelude::GtkWindowExt::focus(&self.window);
        if self.split.is_collapsed() && self.split.shows_sidebar() {
            self.inspector_pane.child_focus(if reverse {
                gtk::DirectionType::TabBackward
            } else {
                gtk::DirectionType::TabForward
            });
            return;
        }
        let at = regions
            .iter()
            .position(|r| focus.as_ref().is_some_and(|f| f == r || f.is_ancestor(r)))
            .unwrap_or(0);
        for offset in 1..=regions.len() {
            let next = if reverse {
                (at + regions.len() - offset % regions.len()) % regions.len()
            } else {
                (at + offset) % regions.len()
            };
            if regions[next].is_mapped()
                && (regions[next].grab_focus()
                    || regions[next].child_focus(gtk::DirectionType::TabForward))
            {
                break;
            }
        }
    }
}
fn clear_box(c: &gtk::Box) {
    while let Some(child) = c.first_child() {
        c.remove(&child);
    }
}
pub(super) fn find_named_widget(root: &gtk::Widget, name: &str) -> Option<gtk::Widget> {
    if root.widget_name() == name {
        return Some(root.clone());
    }
    let mut child = root.first_child();
    while let Some(widget) = child {
        if let Some(found) = find_named_widget(&widget, name) {
            return Some(found);
        }
        child = widget.next_sibling();
    }
    None
}
fn editable_focus(window: &adw::ApplicationWindow) -> Option<gtk::Widget> {
    let mut current = gtk::prelude::GtkWindowExt::focus(window);
    while let Some(w) = current {
        if w.is::<gtk::Editable>() || w.is::<gtk::TextView>() || stepper::from_widget(&w).is_some()
        {
            return Some(w);
        }
        current = w.parent();
    }
    None
}

#[cfg(test)]
mod layout_tests {
    use super::Workspace;

    #[test]
    fn header_back_tracks_the_visible_page_even_with_a_hidden_edit() {
        use super::header_back;
        assert_eq!(header_back("editor", false, true), None);
        assert_eq!(header_back("browser", true, false), None);
        let browse = Some(("win.browser", "Browse", "Back to Browse"));
        assert_eq!(header_back("editor", true, true), browse);
        assert_eq!(header_back("compare", true, false), browse);
        assert_eq!(
            header_back("editor", true, false),
            Some(("win.viewer", "Viewer", "Back to Viewer"))
        );
    }

    #[test]
    fn default_dock_width_uses_the_client_width_bands() {
        for (client, dock) in [
            (900, 312),
            (1199, 312),
            (1200, 320),
            (1399, 320),
            (1400, 336),
            (1599, 336),
            (1600, 344),
            (1920, 344),
        ] {
            assert_eq!(Workspace::default_dock_width(client), dock);
        }
    }
}

#[cfg(test)]
mod startup_tests {
    use super::*;

    #[test]
    #[ignore = "requires an owned private display"]
    fn tooltips_defer_until_map_and_preserve_explicit_updates() {
        gtk::test_synced(|| {
            let deferred = gtk::Button::new();
            let explicit = gtk::Button::new();
            let cleared = gtk::Button::new();
            let box_ = gtk::Box::new(gtk::Orientation::Vertical, 0);
            box_.append(&deferred);
            box_.append(&explicit);
            box_.append(&cleared);
            let window = gtk::Window::new();
            window.set_child(Some(&box_));
            let notifications = Rc::new(Cell::new(0));
            let observed = notifications.clone();
            explicit.connect_notify_local(Some("tooltip-text"), move |_, _| {
                observed.set(observed.get() + 1);
            });

            set_deferred_tooltip(&deferred, "Initial");
            set_deferred_tooltip(&explicit, "Default");
            assert!(deferred.tooltip_text().is_none() && explicit.tooltip_text().is_none());
            set_tooltip_if_changed(&explicit, Some("Live"));
            let writes = notifications.get();
            assert!(writes > 0);
            set_tooltip_if_changed(&explicit, Some("Live"));
            assert_eq!(notifications.get(), writes);
            set_deferred_tooltip(&cleared, "Default");
            set_tooltip_if_changed(&cleared, Some("Live"));
            set_tooltip_if_changed(&cleared, None);

            window.present();
            assert!(deferred.is_mapped() && explicit.is_mapped());
            assert_eq!(deferred.tooltip_text().as_deref(), Some("Initial"));
            assert_eq!(explicit.tooltip_text().as_deref(), Some("Live"));
            assert!(cleared.is_mapped() && cleared.tooltip_text().is_none());
            assert_eq!(notifications.get(), writes);
            deferred.set_visible(false);
            set_tooltip_if_changed(&deferred, None);
            deferred.set_visible(true);
            assert!(deferred.tooltip_text().is_none());
            set_deferred_tooltip(&deferred, "Already mapped");
            assert_eq!(deferred.tooltip_text().as_deref(), Some("Already mapped"));
            window.close();
        });
    }

    #[test]
    #[ignore = "requires an owned private display"]
    fn cold_application_open_publishes_first_viewer_frame() {
        gtk::test_synced(|| {
            let app = crate::app::application_with_preferences(
                crate::preferences::Preferences::default(),
            );
            app.set_flags(app.flags() | gio::ApplicationFlags::NON_UNIQUE);
            app.register(None::<&gio::Cancellable>).unwrap();
            assert!(app.windows().is_empty());
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../visualysium-formats/tests/data/common-raster/baseline.jpg");
            app.open(&[gio::File::for_path(path)], "");
            let window = app.active_window().expect("cold open creates a window");
            let logo = find_named_widget(window.upcast_ref(), "welcome-logo").unwrap();
            assert!(
                !logo.is_visible(),
                "the pending photo hides the Welcome logo"
            );
            let canvas = find_named_widget(window.upcast_ref(), "editor-canvas")
                .and_downcast::<Canvas>()
                .unwrap();
            let status = find_named_widget(window.upcast_ref(), "document-status").unwrap();
            let context = glib::MainContext::default();
            let deadline = Instant::now() + Duration::from_secs(10);
            while !canvas.is_mapped() || canvas.texture().is_none() {
                context.iteration(false);
                assert!(Instant::now() < deadline, "first Viewer frame timed out");
                std::thread::sleep(Duration::from_millis(1));
            }
            assert_eq!(status.tooltip_text().as_deref(), Some("Unedited"));
            assert!(!logo.is_mapped());
            window.close();
            assert!(app.windows().is_empty());
        });
    }
}
