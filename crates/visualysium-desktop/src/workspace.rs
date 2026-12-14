//! Production GTK workspace. Authoritative state lives in Core, display state here.
mod browser;
mod comparison;
mod controller;
mod dialogs;
mod export;
mod floating;
mod input;
mod inspector;
mod instruments;
mod photo;
mod preferences;
mod selection;
mod shortcuts;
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
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};
use visualysium_core::*;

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
            label.set_tooltip_text(Some(&value.string()));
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
    let mut child = widget.first_child();
    while let Some(current) = child {
        fit_inspector_controls(&current);
        child = current.next_sibling();
    }
}

#[derive(Clone)]
enum Replacement {
    Photo(PathBuf),
    Canvas(u32, u32),
}

#[derive(PartialEq, Eq)]
struct ReplacementSource {
    tab: TabId,
    document: Option<(DocumentId, Revision, u64, StateId)>,
    saved_path: Option<PathBuf>,
    dirty: bool,
    saving: bool,
    drafts: [bool; 5],
}

struct Workspace {
    replacement_pending: Cell<bool>,
    replacement_save: RefCell<Option<(TabId, Replacement)>>,
    replacement_load: Cell<Option<TabId>>,
    replacement_source: RefCell<Option<ReplacementSource>>,
    window: adw::ApplicationWindow,
    tabs: RefCell<Tabs>,
    fit_frame: RefCell<Option<controller::FitFrame>>,
    opening_photo: Cell<Option<(TabId, Instant)>>,
    warmed_for: Cell<Option<(TabId, u64, u32)>>,
    navigation_forward: Cell<bool>,
    held_viewer_arrow: Cell<Option<gdk::Key>>,
    open_progress: gtk::ProgressBar,
    open_progress_pulse: Cell<Option<Instant>>,
    worker: RefCell<Worker>,
    browser_worker: RefCell<crate::worker::browser_worker::BrowserWorker>,
    thumbnail_worker: RefCell<crate::worker::thumbnail_worker::ThumbnailWorker>,
    canvas: Canvas,
    canvas_overlay: gtk::Overlay,
    draft_overlay: gtk::DrawingArea,
    comparison_grip: gtk::Button,
    before_chip: gtk::Label,
    after_chip: gtk::Label,
    curve_host: gtk::Box,
    instruments: [floating::Instrument; 3],
    placing_instruments: Cell<bool>,
    last_instrument: Cell<usize>,
    instrument_dock: gtk::Box,
    viewer: Cell<bool>,
    hud: gtk::Revealer,
    hud_pinned: Cell<[bool; 2]>,
    hud_activity: Cell<Instant>,
    hud_hover: Cell<bool>,
    fullscreen_exit: gtk::Button,
    fullscreen_focus: RefCell<Option<glib::WeakRef<gtk::Widget>>>,
    fullscreen_rail: Cell<bool>,
    actual_tabs: RefCell<std::collections::HashSet<TabId>>,
    edit_image: gtk::Button,
    window_title: adw::WindowTitle,
    local: RefCell<instruments::LocalDraft>,
    local_drag: Cell<Option<[f64; 2]>>,
    local_handle: Cell<Option<usize>>,
    local_before: RefCell<Option<instruments::LocalDraft>>,
    coordinates: gtk::Label,
    wipe_horizontal: Cell<bool>,
    stack: gtk::Stack,
    pages: gtk::Stack,
    browser: browser::Browser,
    comparison: comparison::Comparison,
    welcome: adw::StatusPage,
    inspector: gtk::Box,
    rebuilding_inspector: Cell<bool>,
    histogram: RefCell<instruments::HistogramState>,
    properties_source: RefCell<Option<(TabId, PathBuf)>>,
    properties_info: RefCell<Option<gio::FileInfo>>,
    image_curves: gtk::ToggleButton,
    image_guides: gtk::MenuButton,
    history_revision: Cell<Option<(TabId, Revision)>>,
    layers: gtk::Box,
    inspector_pages: gtk::Stack,
    selected_action_pages: gtk::Stack,
    tool_pages: gtk::Stack,
    active_tool: Cell<&'static str>,
    curve_scope: Cell<u32>,
    curve_channel: Cell<u32>,
    curve_selected_point: Rc<Cell<usize>>,
    levels_channel: Cell<u32>,
    gains_linked: Cell<bool>,
    photo_sections: Cell<[bool; 4]>,
    photo_instances: RefCell<std::collections::BTreeMap<(TabId, LayerId, u32), OperationId>>,
    geometry_buttons: RefCell<Vec<gtk::Button>>,
    temporary_pan: Cell<bool>,
    tool_label: gtk::Label,
    geometry_initializing: Cell<bool>,
    split: adw::OverlaySplitView,
    paned: gtk::Paned,
    inspector_scroll: gtk::ScrolledWindow,
    dock_width: Cell<i32>,
    setting_pane: Cell<bool>,
    rail: gtk::Box,
    header: adw::HeaderBar,
    header_slot: gtk::Box,
    options: gtk::Box,
    options_slot: gtk::Box,
    image_actions: gtk::Box,
    edit_actions: gtk::Box,
    options_panel: gtk::Box,
    options_overflow: gtk::MenuButton,
    options_popover: gtk::Popover,
    status: gtk::Label,
    status_row: gtk::Box,
    notice: gtk::Label,
    notice_bar: gtk::Box,
    numeric_error: Cell<Option<inspector::NumericTarget>>,
    zoom: gtk::SpinButton,
    wipe: gtk::Scale,
    reference: gtk::Label,
    adjust_kind: Cell<u32>,
    collapsed_operation: Cell<Option<OperationId>>,
    draft_controls: RefCell<Vec<(bool, gtk::Box)>>,
    draft_opacity: Cell<bool>,
    buttons: RefCell<Vec<(String, gtk::Button)>>,
    actions: RefCell<Vec<(String, gio::SimpleAction)>>,
    closed: Cell<bool>,
    quit_pending: Cell<bool>,
    export_cancel: RefCell<Option<CancelToken>>,
    export_result: RefCell<String>,
    main_menu: gio::Menu,
    close_prompt: Cell<bool>,
    panels_hidden: Cell<bool>,
    zoom_sync: Cell<bool>,
    wipe_sync: Cell<bool>,
    last_size: Cell<(i32, i32, i32)>,
    last_canvas: Cell<(i32, i32)>,
    drag_origin: Cell<[f64; 2]>,
    drag_wipe: Cell<bool>,
    drag_active: Cell<bool>,
    drag_wipe_origin: Cell<f64>,
    holding_before: Cell<bool>,
    pointer: Cell<Option<[f64; 2]>>,
    theme: Cell<u32>,
    shortcut_overrides: RefCell<std::collections::BTreeMap<&'static str, Vec<String>>>,
    batch_inputs: RefCell<Vec<PathBuf>>,
    batch_destination: RefCell<String>,
    batch_naming: RefCell<String>,
    batch_format: Cell<u32>,
    batch_policy: Cell<u32>,
    text_drafts: RefCell<std::collections::BTreeMap<(TabId, Option<LayerId>), tools::TextDraft>>,
    text_target: Cell<Option<(TabId, Option<LayerId>)>>,
    text_hydrating: Cell<bool>,
    text_dirty: Cell<bool>,
    resolving_text: Cell<bool>,
    text_prompt_pending: Cell<bool>,
    reviewed_redo: Cell<Option<(TabId, Revision)>>,
    redo_prompt: Cell<bool>,
    selection_mode: Cell<u32>,
    selection_phase: Cell<bool>,
}
pub fn create_window(application: &adw::Application) -> adw::ApplicationWindow {
    let window = adw::ApplicationWindow::builder()
        .application(application)
        .title("Visualysium")
        .default_width(1280)
        .default_height(800)
        .build();
    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    root.add_css_class("editor");
    let header = adw::HeaderBar::new();
    header.add_css_class("workspace-header");
    header.set_show_title(true);
    let window_title = adw::WindowTitle::new("Visualysium", "");
    window_title.add_css_class("workspace-document-title");
    header.set_title_widget(Some(&window_title));
    let header_overlay = gtk::Overlay::new();
    let header_slot = gtk::Box::new(gtk::Orientation::Vertical, 0);
    header_slot.set_height_request(48);
    header_overlay.set_child(Some(&header_slot));
    header.set_halign(gtk::Align::Fill);
    header.set_valign(gtk::Align::Fill);
    header_overlay.add_overlay(&header);
    header_overlay.set_measure_overlay(&header, false);
    root.append(&header_overlay);
    let comparison = comparison::Comparison::new();
    root.append(&comparison.topbar);
    let options = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    let tool = gtk::Label::new(Some("Choose a tool"));
    tool.set_widget_name("active-tool");
    tool.add_css_class("muted");
    tool.set_max_width_chars(52);
    tool.set_ellipsize(gtk::pango::EllipsizeMode::End);
    tool.set_visible(false);
    options.append(&tool);
    let reference = gtk::Label::new(Some("Opening reference"));
    reference.add_css_class("muted");
    reference.set_ellipsize(gtk::pango::EllipsizeMode::End);
    reference.set_max_width_chars(18);
    reference.set_visible(false);
    let options_popover = gtk::Popover::new();
    let options_overflow = gtk::MenuButton::builder()
        .label("Tool options")
        .popover(&options_popover)
        .visible(false)
        .build();
    let image_actions = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    let options_slot = comparison::scrollable_row(&image_actions, "image-action-bar");
    options_slot.add_css_class("secondary-action-bar");
    options_slot.add_css_class("tool-options");
    options_slot.set_visible(false);
    let edit_actions = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    edit_actions.set_visible(false);
    let options_panel = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    options_panel.append(&options);
    edit_actions.append(&options_panel);
    edit_actions.append(&options_overflow);
    let image_curves = gtk::ToggleButton::with_label("Curves");
    let image_guides = gtk::MenuButton::builder()
        .name("image-guides")
        .label("Guides")
        .build();
    root.append(&options_slot);
    let bench = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    bench.set_vexpand(true);
    let rail = gtk::Box::new(gtk::Orientation::Vertical, 8);
    // Labels expand within the rail, but must not request spare bench width.
    rail.set_hexpand(false);
    rail.add_css_class("tool-rail");
    bench.append(&rail);
    let canvas = Canvas::default();
    canvas.set_widget_name("editor-canvas");
    canvas.set_hexpand(true);
    canvas.set_vexpand(true);
    canvas.set_focusable(true);
    canvas.update_property(&[gtk::accessible::Property::Label("Photograph canvas")]);
    let welcome = adw::StatusPage::builder()
        .title("Open a photo…")
        .description("Choose a photo or browse a folder.")
        .hexpand(true)
        .vexpand(true)
        .build();
    welcome.add_css_class("workspace-welcome");
    let welcome_actions = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    welcome_actions.set_halign(gtk::Align::Center);
    let open = gtk::Button::with_label("Open Photo…");
    open.add_css_class("suggested-action");
    open.set_action_name(Some("win.open"));
    let create = gtk::Button::with_label("New Canvas");
    create.set_action_name(Some("win.new"));
    let pictures = gtk::Button::with_label("Browse Pictures");
    welcome_actions.append(&pictures);
    let open_folder = gtk::Button::with_label("Open Folder…");
    open_folder.set_action_name(Some("win.open-folder"));
    welcome_actions.append(&open_folder);
    welcome_actions.append(&create);
    let browser = browser::Browser::new();
    let welcome_content = gtk::Box::new(gtk::Orientation::Vertical, 12);
    let mat = gtk::DrawingArea::new();
    mat.set_widget_name("welcome-registration-mat");
    mat.set_halign(gtk::Align::Center);
    mat.set_content_width(192);
    mat.set_content_height(96);
    mat.set_draw_func(|area, context, width, height| {
        let ink = area.color();
        let (width, height) = (f64::from(width), f64::from(height));
        context.set_source_rgba(
            ink.red().into(),
            ink.green().into(),
            ink.blue().into(),
            0.55,
        );
        context.set_line_width(1.);
        for inset in [4.5, 8.5] {
            context.rectangle(inset, inset, width - 2. * inset, height - 2. * inset);
        }
        for (x, direction_x) in [(14., 1.), (width - 14., -1.)] {
            for (y, direction_y) in [(14., 1.), (height - 14., -1.)] {
                context.move_to(x + 10. * direction_x, y);
                context.line_to(x, y);
                context.line_to(x, y + 10. * direction_y);
            }
        }
        let _ = context.stroke();
    });
    welcome_content.append(&mat);
    open.set_halign(gtk::Align::Center);
    welcome_content.append(&open);
    welcome_content.append(&welcome_actions);
    let recent_scroll = gtk::ScrolledWindow::builder()
        .child(&browser.welcome_recents)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .max_content_height(220)
        .propagate_natural_height(true)
        .build();
    welcome_content.append(&recent_scroll);
    welcome.set_child(Some(&welcome_content));
    let stack = gtk::Stack::new();
    stack.set_hexpand(true);
    stack.set_vexpand(true);
    stack.add_named(&welcome, Some("welcome"));
    stack.add_named(&canvas, Some("canvas"));
    let canvas_overlay = gtk::Overlay::new();
    stack.set_margin_bottom(64);
    canvas_overlay.set_child(Some(&stack));
    let comparison_grip = gtk::Button::new();
    let before_chip = gtk::Label::new(Some("Before: Opening"));
    let after_chip = gtk::Label::new(Some("After: Current"));
    canvas_overlay.add_overlay(&comparison_grip);
    canvas_overlay.add_overlay(&before_chip);
    canvas_overlay.add_overlay(&after_chip);
    let instruments = [
        floating::Instrument::new("curve-instrument", false),
        floating::Instrument::new("histogram-instrument", false),
        floating::Instrument::new("properties-instrument", false),
    ];
    let curve_host = instruments[0].host.clone();
    for instrument in &instruments {
        canvas_overlay.add_overlay(&instrument.host);
        canvas_overlay.set_measure_overlay(&instrument.host, false);
    }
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
    fullscreen_exit.set_tooltip_text(Some("Exit fullscreen (F11 or Escape)"));
    fullscreen_exit.set_halign(gtk::Align::Center);
    fullscreen_exit.set_valign(gtk::Align::Start);
    fullscreen_exit.set_visible(false);
    canvas_overlay.add_overlay(&fullscreen_exit);
    let edit_image = gtk::Button::new();
    edit_image.set_widget_name("edit-image");
    edit_image.add_css_class("header-control");
    edit_image.set_width_request(132);
    edit_image.set_action_name(Some("win.edit-image"));
    edit_image.set_visible(false);
    header.pack_end(&edit_image);
    let inspector = gtk::Box::new(gtk::Orientation::Vertical, 12);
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
    let inspector_pages = gtk::Stack::new();
    inspector_pages.set_hhomogeneous(false);
    inspector_pages.set_vhomogeneous(false);
    inspector_pages.add_titled(
        &selected_action_pages,
        Some("selected-action"),
        "Selected action",
    );
    inspector_pages.add_titled(&layers, Some("layers"), "History");
    let inspector_tabs = gtk::StackSwitcher::new();
    inspector_tabs.set_widget_name("inspector-tabs");
    inspector_tabs.add_css_class("inspector-tabs");
    inspector_tabs.set_stack(Some(&inspector_pages));
    inspector_tabs.set_halign(gtk::Align::Fill);
    let sidebar = gtk::Box::new(gtk::Orientation::Vertical, 6);
    sidebar.append(&inspector_tabs);
    let instrument_dock = gtk::Box::new(gtk::Orientation::Vertical, 8);
    instrument_dock.set_widget_name("instrument-dock");
    sidebar.append(&instrument_dock);
    sidebar.append(&inspector_pages);
    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Automatic)
        .vscrollbar_policy(gtk::PolicyType::Automatic)
        .child(&sidebar)
        .build();
    scroll.set_widget_name("inspector-scroll");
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
    split.set_sidebar_width_fraction(0.24);
    let paned = gtk::Paned::new(gtk::Orientation::Horizontal);
    paned.set_start_child(Some(&canvas_overlay));
    paned.set_end_child(Some(&scroll));
    paned.set_resize_start_child(true);
    paned.set_resize_end_child(false);
    paned.set_shrink_start_child(true);
    paned.set_shrink_end_child(false);
    paned.set_position(922);
    scroll.set_width_request(304);
    split.set_show_sidebar(false);
    split.set_content(Some(&paned));
    bench.append(&split);
    let editor_page = gtk::Box::new(gtk::Orientation::Vertical, 0);
    editor_page.append(&bench);
    editor_page.append(&browser.filmstrip);
    let pages = gtk::Stack::new();
    pages.set_hhomogeneous(false);
    pages.set_vhomogeneous(false);
    pages.set_vexpand(true);
    pages.set_hexpand(true);
    pages.add_named(&editor_page, Some("editor"));
    pages.add_named(&browser.root, Some("browser"));
    pages.add_named(&comparison.root, Some("compare"));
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
    dismiss.set_tooltip_text(Some("Dismiss notification"));
    notice_bar.append(&dismiss);
    root.append(&notice_bar);
    let status_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    status_row.add_css_class("status-bar");
    let status = gtk::Label::new(None);
    status.set_xalign(0.);
    status.set_hexpand(true);
    status.set_ellipsize(gtk::pango::EllipsizeMode::End);
    status_row.append(&status);
    let coordinates = gtk::Label::new(None);
    coordinates.set_widget_name("canvas-coordinates");
    coordinates.add_css_class("numeric");
    coordinates.set_visible(false);
    status_row.append(&coordinates);
    status.add_css_class("numeric");
    let zoom = gtk::SpinButton::with_range(1., 6400., 1.);
    zoom.set_digits(0);
    zoom.set_width_chars(4);
    zoom.set_tooltip_text(Some(
        "Zoom percentage · 100% maps source pixels to physical display pixels",
    ));
    zoom.update_property(&[gtk::accessible::Property::Label("Zoom percent")]);

    root.append(&status_row);
    let wipe = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0., 100., 1.);
    wipe.set_value(50.);
    wipe.set_draw_value(false);
    wipe.set_width_request(100);
    wipe.set_visible(false);
    wipe.set_tooltip_text(Some(
        "Wipe position · arrow keys adjust the opening/current split",
    ));
    wipe.update_property(&[gtk::accessible::Property::Label(
        "Before after wipe position",
    )]);
    let adjust_kind = Cell::new(0);
    window.set_content(Some(&root));
    let ui = Rc::new(Workspace {
        window: window.clone(),
        tabs: RefCell::new(Tabs::default()),
        fit_frame: RefCell::new(None),
        opening_photo: Cell::new(None),
        warmed_for: Cell::new(None),
        navigation_forward: Cell::new(true),
        held_viewer_arrow: Cell::new(None),
        open_progress,
        open_progress_pulse: Cell::new(None),
        worker: RefCell::new(Worker::new()),
        browser_worker: RefCell::new(crate::worker::browser_worker::BrowserWorker::new()),
        thumbnail_worker: RefCell::new(crate::worker::thumbnail_worker::ThumbnailWorker::new()),
        canvas,
        canvas_overlay,
        draft_overlay: gtk::DrawingArea::new(),
        comparison_grip,
        before_chip,
        after_chip,
        curve_host,
        instruments,
        placing_instruments: Cell::new(false),
        last_instrument: Cell::new(0),
        instrument_dock,
        viewer: Cell::new(false),
        replacement_pending: Cell::new(false),
        replacement_save: RefCell::new(None),
        replacement_load: Cell::new(None),
        replacement_source: RefCell::new(None),
        hud,
        hud_pinned: Cell::new([false, false]),
        hud_activity: Cell::new(Instant::now()),
        hud_hover: Cell::new(false),
        fullscreen_exit,
        fullscreen_focus: RefCell::new(None),
        fullscreen_rail: Cell::new(false),
        actual_tabs: RefCell::new(Default::default()),
        edit_image,
        window_title,
        local: RefCell::new(Default::default()),
        local_drag: Cell::new(None),
        local_handle: Cell::new(None),
        local_before: RefCell::new(None),
        coordinates,
        wipe_horizontal: Cell::new(false),
        stack,
        pages,
        browser,
        comparison,
        welcome,
        histogram: RefCell::new(instruments::HistogramState::default()),
        properties_source: RefCell::new(None),
        properties_info: RefCell::new(None),
        image_curves,
        image_guides,
        inspector,
        layers,
        inspector_pages,
        selected_action_pages,
        tool_pages,
        active_tool: Cell::new("navigate"),
        curve_scope: Cell::new(0),
        curve_channel: Cell::new(0),
        curve_selected_point: Rc::new(Cell::new(0)),
        levels_channel: Cell::new(0),
        gains_linked: Cell::new(false),
        photo_sections: Cell::new([true, false, false, false]),
        photo_instances: RefCell::new(Default::default()),
        geometry_buttons: RefCell::new(vec![]),
        temporary_pan: Cell::new(false),
        tool_label: tool,
        geometry_initializing: Cell::new(false),
        split,
        paned,
        inspector_scroll: scroll,
        dock_width: Cell::new(304),
        setting_pane: Cell::new(false),
        rail,
        header,
        header_slot,
        options,
        options_slot,
        image_actions,
        edit_actions,
        options_panel,
        options_overflow,
        options_popover,
        status,
        status_row,
        notice,
        notice_bar,
        numeric_error: Cell::new(None),
        zoom,
        wipe,
        reference,
        adjust_kind,
        collapsed_operation: Cell::new(None),
        draft_controls: RefCell::new(vec![]),
        draft_opacity: Cell::new(false),
        rebuilding_inspector: Cell::new(false),
        history_revision: Cell::new(None),
        buttons: RefCell::new(vec![]),
        actions: RefCell::new(vec![]),
        closed: Cell::new(false),
        quit_pending: Cell::new(false),
        export_cancel: RefCell::new(None),
        export_result: RefCell::new(String::new()),
        main_menu: gio::Menu::new(),
        close_prompt: Cell::new(false),
        panels_hidden: Cell::new(false),
        zoom_sync: Cell::new(false),
        wipe_sync: Cell::new(false),
        last_size: Cell::new((0, 0, 0)),
        last_canvas: Cell::new((0, 0)),
        drag_origin: Cell::new([0.; 2]),
        drag_wipe: Cell::new(false),
        drag_active: Cell::new(false),
        drag_wipe_origin: Cell::new(0.5),
        holding_before: Cell::new(false),
        pointer: Cell::new(None),
        theme: Cell::new(0),
        shortcut_overrides: RefCell::new(Default::default()),
        batch_inputs: RefCell::new(vec![]),
        batch_destination: RefCell::new(String::new()),
        batch_naming: RefCell::new("{name}".into()),
        batch_format: Cell::new(0),
        batch_policy: Cell::new(0),
        text_drafts: RefCell::new(Default::default()),
        text_target: Cell::new(None),
        text_hydrating: Cell::new(false),
        text_dirty: Cell::new(false),
        resolving_text: Cell::new(false),
        text_prompt_pending: Cell::new(false),
        reviewed_redo: Cell::new(None),
        redo_prompt: Cell::new(false),
        selection_mode: Cell::new(0),
        selection_phase: Cell::new(false),
    });
    ui.install_actions();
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
    ui.refresh_recents();
    let weak = Rc::downgrade(&ui);
    pictures.connect_clicked(move |_| {
        if let Some(ui) = weak.upgrade() {
            ui.browse_pictures();
        }
    });
    ui.connect_comparison();
    ui.set_mode("editor");
    ui.set_viewer(true);
    ui.refresh_theme();
    let weak = Rc::downgrade(&ui);
    adw::StyleManager::default().connect_high_contrast_notify(move |_| {
        if let Some(ui) = weak.upgrade() {
            ui.refresh_theme();
        }
    });
    let weak = Rc::downgrade(&ui);
    ui.paned.connect_position_notify(move |pane| {
        if let Some(ui) = weak.upgrade() {
            if !ui.setting_pane.get()
                && !ui.split.is_collapsed()
                && ui.inspector_scroll.is_visible()
                && pane.width() > 0
            {
                ui.dock_width
                    .set((pane.width() - pane.position() - 6).max(304));
            }
        }
    });
    let weak = Rc::downgrade(&ui);
    dismiss.connect_clicked(move |_| {
        if let Some(ui) = weak.upgrade() {
            ui.notice_bar.set_visible(false);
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
                ui.held_viewer_arrow.set(None);
                ui.comparison_reset_interaction();
            }
        }
    });
    let weak = Rc::downgrade(&ui);
    window.connect_close_request(move |_| {
        if let Some(ui) = weak.upgrade() {
            if ui.pages.visible_child_name().as_deref() == Some("compare") && !ui.quit_pending.get()
            {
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
            if ui.text_dirty.get() && !ui.resolving_text.get() {
                let weak = Rc::downgrade(&ui);
                ui.resolve_text(move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.window.close();
                    }
                });
                return glib::Propagation::Stop;
            }
            if ui.tabs.borrow().items.iter().any(Tab::dirty) {
                ui.quit_pending.set(true);
                ui.continue_quit();
                return glib::Propagation::Stop;
            }
            ui.closed.set(true);
            ui.close_browser();
            ui.worker.borrow_mut().shutdown();
            ui.browser_worker.borrow_mut().shutdown();
            ui.thumbnail_worker.borrow_mut().shutdown();
        }
        glib::Propagation::Proceed
    });
    let weak = Rc::downgrade(&ui);
    window.connect_destroy(move |_| {
        if let Some(ui) = weak.upgrade() {
            ui.closed.set(true);
            ui.close_browser();
            ui.worker.borrow_mut().shutdown();
            ui.browser_worker.borrow_mut().shutdown();
            ui.thumbnail_worker.borrow_mut().shutdown();
        }
    });
    // Signals retain Weak references. This one source owns the controller until
    // the window closes and the cancelled worker has retired without blocking GTK.
    glib::timeout_add_local(Duration::from_millis(16), move || {
        if ui.closed.get() {
            let retired = ui.retire_browser_models();
            return if retired
                && ui.worker.borrow().finished()
                && ui.browser_worker.borrow().finished()
                && ui.thumbnail_worker.borrow().finished()
            {
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            };
        }
        loop {
            let done = ui.worker.borrow_mut().poll();
            let Some(done) = done else {
                break;
            };
            ui.completed(done);
        }
        ui.responsive();
        ui.browser_pulse();
        ui.warm_adjacent_photos();
        ui.comparison_pulse();
        ui.update_status();
        glib::ControlFlow::Continue
    });
    window
}
impl Workspace {
    fn button(&self, id: &str, icon: Option<&str>) -> gtk::Button {
        let a = actions::get(id);
        let b = if let Some(icon) = icon {
            gtk::Button::from_icon_name(icon)
        } else {
            gtk::Button::with_label(a.label)
        };
        b.set_action_name(Some(&format!("win.{id}")));
        b.set_tooltip_text(Some(&self.action_hint(a)));
        self.buttons.borrow_mut().push((id.into(), b.clone()));
        b
    }
    fn action_hint(&self, action: &actions::Action) -> String {
        let binding = if matches!(action.id, "undo" | "redo") {
            self.binding_label(action).into()
        } else {
            std::borrow::Cow::Borrowed(action.shortcut)
        };
        if binding.is_empty() {
            action.label.into()
        } else {
            format!("{} · {binding}", action.label)
        }
    }
    fn populate_chrome(self: &Rc<Self>) {
        let modes = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        modes.add_css_class("workspace-modes");
        modes.append(&self.button("browser", None));
        modes.append(&self.button("editor", None));
        for item in instruments::widgets(modes.upcast_ref()) {
            if item.is::<gtk::Button>() {
                item.add_css_class("header-control");
            }
        }
        self.header.pack_start(&modes);
        self.refresh_main_menu();
        let menu = gtk::MenuButton::builder()
            .icon_name("open-menu-symbolic")
            .menu_model(&self.main_menu)
            .tooltip_text("Main menu")
            .build();
        menu.set_widget_name("main-menu");
        self.header.pack_end(&menu);
        self.populate_tool_chrome();
    }

    fn refresh_main_menu(&self) {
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
        let menu = &self.main_menu;
        menu.remove_all();
        menu.append_section(None, &action_section("new open open-folder"));
        menu.append_section(None, &action_section("save save-as export close"));
        let navigation = gio::Menu::new();
        for (label, groups) in [
            ("Browser", &[("Navigate", "browser editor location folder-up folder-refresh browser-nav browser-metadata"), ("Photographs", "open-selected compare-selected comparison filmstrip previous-image next-image")][..]),
            ("View", &[("Canvas", "viewer edit-image fit actual toggle-actual zoom-in zoom-out zoom-200 zoom-300 zoom-400 pan pan-left pan-right pan-up pan-down"), ("Compare", "before wipe hold-before compare-pane-1 compare-pane-2 compare-pane-3 compare-pane-4"), ("Display", "guides histogram properties curve-visibility hud-pin reset-layout fullscreen")]),
            ("Edit", &[("Tools", "undo redo navigate photography curves crop rotate resize transform masks marquee freehand contiguous brush eraser gradient clone heal sampler text"), ("Selection", "select-all deselect selection-invert selection-apply selection-cancel selection-copy"), ("Layers and adjustments", "rename duplicate delete-layer layer-up layer-down add-adjustment reset-adjustment remove-adjustment duplicate-adjustment adjustment-up adjustment-down")]),
            ("Workspace", &[("Navigation", "search inspector panels focus-next focus-prev"), ("Workflow", "retry cancel-work history presets batch recovery")]),
        ] {
            let submenu = gio::Menu::new();
            for &(heading, ids) in groups {
                let section = action_section(ids);
                if label == "View" && heading == "Compare" {
                    let align = gio::MenuItem::new(Some("Align centers"), Some("win.compare-align-centers"));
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
        let search = self.button("search", Some("system-search-symbolic"));
        search.add_css_class("header-control");
        self.header.pack_end(&search);
        let close_inspector = gtk::Button::from_icon_name("sidebar-hide-symbolic");
        close_inspector.set_widget_name("close-inspector-overlay");
        close_inspector.add_css_class("header-control");
        close_inspector.set_tooltip_text(Some("Close inspector"));
        close_inspector.update_property(&[gtk::accessible::Property::Label("Close inspector")]);
        close_inspector.set_action_name(Some("win.inspector"));
        close_inspector.set_visible(false);
        self.header.pack_end(&close_inspector);
        let close = close_inspector.downgrade();
        self.split.connect_show_sidebar_notify(move |split| {
            if let Some(close) = close.upgrade() {
                close.set_visible(split.is_collapsed() && split.shows_sidebar());
            }
        });
        self.comparison_controls();
        self.populate_image_action_bar();
        let tool_list = gtk::Box::new(gtk::Orientation::Vertical, 12);
        tool_list.set_margin_start(8);
        tool_list.set_margin_end(8);
        let mut group = gtk::Box::new(gtk::Orientation::Vertical, 4);
        tool_list.append(&group);
        for &(id, _, icon) in tools::TOOLS
            .iter()
            .filter(|(id, _, _)| tools::RAIL.contains(id))
        {
            let button = self.button(id, Some(icon));
            button.set_widget_name(id);
            button.add_css_class("flat");
            let contents = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let image = gtk::Image::from_icon_name(icon);
            image.set_pixel_size(16);
            contents.append(&image);
            let labels = gtk::Box::new(gtk::Orientation::Horizontal, 4);
            labels.set_hexpand(true);
            let name = gtk::Label::new(Some(tools::rail_label(id)));
            name.set_xalign(0.);
            name.set_ellipsize(gtk::pango::EllipsizeMode::End);
            name.set_width_chars(1);
            name.set_hexpand(true);
            labels.append(&name);
            button.update_property(&[gtk::accessible::Property::Label(actions::get(id).label)]);
            contents.append(&labels);
            button.set_child(Some(&contents));
            if ["marquee", "brush"].contains(&id) {
                group = gtk::Box::new(gtk::Orientation::Vertical, 4);
                tool_list.append(&group);
            }
            group.append(&button);
        }
        self.update_tool_presentation();
        let tool_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vscrollbar_policy(gtk::PolicyType::Automatic)
            .vexpand(true)
            .child(&tool_list)
            .build();
        self.rail.append(&tool_scroll);
        let weak = Rc::downgrade(self);
        self.wipe.connect_value_changed(move |s| {
            if let Some(ui) = weak.upgrade() {
                if ui.wipe_sync.get() {
                    return;
                }
                if let Some(t) = ui.tabs.borrow_mut().active_mut() {
                    t.wipe = s.value() / 100.;
                    ui.canvas.set_comparison(t.comparison, t.wipe);
                }
                ui.update_comparison_overlay();
            }
        });
        if let Some((_, button)) = self
            .buttons
            .borrow()
            .iter()
            .find(|(id, _)| id == "hold-before")
        {
            let gesture = gtk::GestureClick::new();
            gesture.set_propagation_phase(gtk::PropagationPhase::Capture);
            let weak = Rc::downgrade(self);
            gesture.connect_pressed(move |g, _, _, _| {
                g.set_state(gtk::EventSequenceState::Claimed);
                if let Some(ui) = weak.upgrade() {
                    ui.hold_before(true);
                }
            });
            let weak = Rc::downgrade(self);
            gesture.connect_released(move |_, _, _, _| {
                if let Some(ui) = weak.upgrade() {
                    ui.hold_before(false);
                }
            });
            let weak = Rc::downgrade(self);
            gesture.connect_cancel(move |_, _| {
                if let Some(ui) = weak.upgrade() {
                    ui.hold_before(false);
                }
            });
            button.add_controller(gesture);
            let keys = gtk::EventControllerKey::new();
            keys.set_propagation_phase(gtk::PropagationPhase::Capture);
            let weak = Rc::downgrade(self);
            keys.connect_key_pressed(move |_, key, _, _| {
                if matches!(key, gdk::Key::space | gdk::Key::Return) {
                    if let Some(ui) = weak.upgrade() {
                        ui.hold_before(true);
                    }
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            });
            let weak = Rc::downgrade(self);
            keys.connect_key_released(move |_, key, _, _| {
                if matches!(key, gdk::Key::space | gdk::Key::Return) {
                    if let Some(ui) = weak.upgrade() {
                        ui.hold_before(false);
                    }
                }
            });
            button.add_controller(keys);
        }
        self.refresh(true);
    }
    fn install_actions(self: &Rc<Self>) {
        for a in INVENTORY {
            let action = if [
                "viewer",
                "histogram",
                "properties",
                "curve-visibility",
                "hud-pin",
            ]
            .contains(&a.id)
            {
                gio::SimpleAction::new_stateful(a.id, None, &false.to_variant())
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
            self.window.add_action(&action);
            self.actions.borrow_mut().push((id.into(), action));
        }
        let open = gio::SimpleAction::new("open-file", Some(glib::VariantTy::STRING));
        let weak = Rc::downgrade(self);
        open.connect_activate(move |_, p| {
            if let (Some(ui), Some(uri)) = (weak.upgrade(), p.and_then(|v| v.get::<String>())) {
                if let Some(path) = gio::File::for_uri(&uri).path() {
                    if ui.pages.visible_child_name().as_deref() == Some("compare") {
                        ui.comparison_add_paths(vec![path]);
                    } else {
                        ui.open_path(path);
                    }
                } else {
                    ui.message("Only local files can be opened.");
                }
            }
        });
        self.window.add_action(&open);
    }
    fn message(&self, text: &str) {
        self.numeric_error.set(None);
        self.notice.set_text(text);
        self.notice.set_tooltip_text(Some(text));
        self.notice_bar.set_visible(true);
    }
    /// Resolve a native numeric field before changing its document or target.
    fn finish_input(self: &Rc<Self>) -> bool {
        let mut focused = gtk::prelude::GtkWindowExt::focus(&self.window);
        while let Some(widget) = focused {
            if let Some(spin) = widget.downcast_ref::<gtk::SpinButton>() {
                spin.update();
                break;
            }
            focused = widget.parent();
        }
        if self.has_invalid_photo_input() {
            self.message("Correct or cancel the invalid value before leaving editing.");
            return false;
        }
        if !self.viewer.get()
            && tools::spins(self.tool_pages.upcast_ref())
                .iter()
                .any(|spin| spin.has_css_class("error"))
        {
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
            let geometry =
                ["crop", "rotate", "resize", "transform"].contains(&self.active_tool.get());
            self.edit(
                move |s| if geometry { s.cancel() } else { s.commit() },
                false,
            );
        }
        !self
            .tabs
            .borrow()
            .active()
            .and_then(|t| t.session.as_ref())
            .is_some_and(|s| s.has_draft())
    }
    fn has_invalid_photo_input(&self) -> bool {
        fn invalid(widget: &gtk::Widget) -> bool {
            if widget.is::<gtk::SpinButton>() && widget.has_css_class("error") {
                return true;
            }
            let mut child = widget.first_child();
            while let Some(w) = child {
                if invalid(&w) {
                    return true;
                }
                child = w.next_sibling();
            }
            false
        }
        invalid(self.inspector.upcast_ref()) || invalid(self.curve_host.upcast_ref())
    }
    fn refresh(self: &Rc<Self>, rebuild: bool) {
        self.hydrate_text();
        self.sync_canvas();
        self.reveal_open_photo();
        self.update_status();
        self.refresh_histogram();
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
                self.canvas.set_fit_fallback(fit.cloned());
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
                self.wipe.set_value(tab.wipe * 100.);
                self.wipe_sync.set(false);
                self.wipe.set_visible(false);
                if let Some(toggle) = self.options.first_child() {
                    let mut widget = Some(toggle);
                    while let Some(w) = widget {
                        if w.widget_name() == "comparison-toggle" {
                            if let Some(button) = w.downcast_ref::<gtk::ToggleButton>() {
                                button.set_active(tab.comparison == 2);
                            }
                        }
                        widget = w.next_sibling();
                    }
                }
                self.reference
                    .set_text(if self.holding_before.get() || tab.comparison == 1 {
                        "Opening reference"
                    } else if tab.comparison == 2 {
                        "Opening  |  Current"
                    } else {
                        "Current"
                    });
                self.update_comparison_overlay();
                return;
            }
            self.welcome.set_title(if tab.opening {
                "Opening your photograph…"
            } else {
                "The document could not be opened"
            });
            self.welcome.set_description(Some(if tab.opening{"Decode and metadata run in the background. You can open another document while this one loads."}else{tab.error.as_deref().unwrap_or("Retry Open or choose another local file.")}));
        } else {
            self.canvas.clear_editor();
            self.welcome.set_title("Open a photo…");
            self.welcome
                .set_description(Some("Choose a photo or browse a folder."));
        }
        self.stack.set_visible_child_name("welcome");
        self.wipe.set_visible(false);
        self.comparison_grip.set_visible(false);
        self.before_chip.set_visible(false);
        self.after_chip.set_visible(false);
        self.reference.set_text("Opening reference");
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
            if self.pages.visible_child_name().as_deref() != Some("editor") {
                self.set_mode("editor");
                self.index_image_folder(&path);
            }
        }
    }

    fn update_open_progress(&self, opening: bool) {
        let show = opening
            && self
                .opening_photo
                .get()
                .is_some_and(|(_, started)| started.elapsed() >= Duration::from_millis(240));
        if !show {
            self.open_progress.set_visible(false);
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
        self.open_progress.set_visible(true);
    }

    fn update_status(&self) {
        self.status.set_widget_name("document-status");
        self.update_pointer_coordinates();
        self.status.set_tooltip_text(None);
        let tabs = self.tabs.borrow();
        let page = self.pages.visible_child_name();
        let on_photo = page.as_deref() == Some("editor");
        let editing = on_photo && !self.viewer.get();
        let comparing = page.as_deref() == Some("compare");
        self.comparison
            .topbar
            .set_visible(comparing && !self.comparison.fullscreen.get());
        if let Some(align) = self
            .window
            .lookup_action("compare-align-centers")
            .and_downcast::<gio::SimpleAction>()
        {
            align.set_enabled(comparing);
        }
        let show_image_actions = on_photo
            && !self.window.is_fullscreen()
            && self.stack.visible_child_name().as_deref() == Some("canvas");
        if !editing || !show_image_actions {
            self.options_overflow.popdown();
        }
        if !show_image_actions {
            self.image_guides.popdown();
        }
        self.options_slot.set_visible(show_image_actions);
        self.image_curves.set_visible(editing);
        self.edit_actions.set_visible(editing);
        self.update_options_placement();
        self.edit_image
            .set_visible(on_photo && tabs.active().is_some_and(|tab| tab.dimensions().is_some()));
        if let Some(tab) = tabs.active() {
            self.window_title.set_title(&tab.title);
        } else {
            self.window_title.set_title("Visualysium");
        }
        let opening = self.opening_photo.get().is_some() && self.replacement_load.get().is_some()
            || tabs.active().is_some_and(|tab| self.photo_is_opening(tab));
        self.update_open_progress(opening);
        if page.as_deref() == Some("browser") {
            self.status.set_text(&self.browser.status());
            return;
        }
        if page.as_deref() == Some("compare") {
            self.status.set_text(&self.comparison_status());
            return;
        }
        let text = if let Some(t) = tabs.active() {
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
                if !self.zoom_has_draft() {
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
                self.status.set_tooltip_text(Some(match saved_state {
                    "Saved" => "Project saved",
                    "Unsaved" => "Unsaved changes",
                    "Read only" => "Read only",
                    _ => "Unedited",
                }));
                let mut text = format!("{} × {}", d[0], d[1]);
                if !state.is_empty() {
                    text.push_str(" · ");
                    text.push_str(state);
                }
                format!("{text} · {saved_state}")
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
        self.status.set_text(&text);
        self.zoom
            .set_sensitive(tabs.active().is_some_and(|t| t.dimensions().is_some()));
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
            button.set_tooltip_text(Some(match geometry_reason {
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

        for (id, a) in self.actions.borrow().iter() {
            a.set_enabled(self.reason(id).is_none());
        }
        self.image_guides
            .set_sensitive(self.reason("guides").is_none());
        for (id, button) in self.buttons.borrow().iter() {
            self.update_action_hint(id, button);
        }
        let draft = self
            .tabs
            .borrow()
            .active()
            .and_then(|t| t.session.as_ref())
            .is_some_and(|s| s.has_draft());
        for (opacity, controls) in self.draft_controls.borrow().iter() {
            controls.set_visible(draft && *opacity == self.draft_opacity.get());
        }
    }
    fn update_action_hint(&self, id: &str, button: &gtk::Button) {
        let action = actions::get(id);
        let tip = if let Some(reason) = self.reason(id) {
            format!("{} — {reason}", action.label)
        } else {
            self.action_hint(action)
        };
        button.set_tooltip_text(Some(&tip));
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
        self.update_status();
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
        let actual = self.pages.visible_child_name().as_deref() == Some("editor")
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
            .is_some_and(|focus| focus == self.zoom || focus.is_ancestor(&self.zoom))
            && self.zoom.text() != format!("{:.0}", self.zoom.value())
    }
    fn update_image_toggle(&self) {
        let (action, icon, label) = if self.viewer.get() {
            ("win.edit-image", "document-edit-symbolic", "Edit Image")
        } else {
            ("win.viewer", "image-x-generic-symbolic", "View Image")
        };
        let compact = (1..760).contains(&self.window.width());
        self.edit_image
            .set_width_request(if compact { 32 } else { 132 });
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        content.set_halign(gtk::Align::Center);
        content.append(&gtk::Image::from_icon_name(icon));
        if !compact {
            content.append(&gtk::Label::new(Some(label)));
        }
        self.edit_image.set_child(Some(&content));
        self.edit_image.set_action_name(Some(action));
        self.edit_image.set_tooltip_text(Some(label));
        self.edit_image
            .update_property(&[gtk::accessible::Property::Label(label)]);
    }

    fn update_options_placement(&self) {
        if !self.edit_actions.is_visible() || !self.options_slot.is_visible() {
            return;
        }
        let natural = |widget: &gtk::Widget| widget.measure(gtk::Orientation::Horizontal, -1).1;
        let in_popover = self.options_popover.child().is_some();
        let inline_width = natural(self.image_actions.upcast_ref())
            + if in_popover {
                natural(self.options_panel.upcast_ref())
                    - natural(self.options_overflow.upcast_ref())
            } else {
                0
            };
        let compact = self.window.width() < 1100 || inline_width + 16 > self.options_slot.width();
        if compact == in_popover {
            return;
        }
        let focus = gtk::prelude::GtkWindowExt::focus(&self.window).filter(|focus| {
            focus.is_ancestor(&self.options_panel) || focus.is_ancestor(&self.options_overflow)
        });
        if compact {
            self.edit_actions.remove(&self.options_panel);
            self.options_popover.set_child(Some(&self.options_panel));
            self.options_overflow.set_visible(true);
            if focus.is_some() {
                self.options_overflow.grab_focus();
            }
        } else {
            self.options_overflow.popdown();
            self.options_popover.set_child(gtk::Widget::NONE);
            self.edit_actions.insert_child_after(
                &self.options_panel,
                self.edit_actions.first_child().as_ref(),
            );
            self.options_overflow.set_visible(false);
            if let Some(focus) = focus {
                if (!focus.is_mapped() || !focus.grab_focus())
                    && !self
                        .options_panel
                        .child_focus(gtk::DirectionType::TabForward)
                {
                    self.canvas.grab_focus();
                }
            }
        }
    }
    fn hold_before(&self, held: bool) {
        self.holding_before.set(held);
        self.sync_canvas();
    }
    fn responsive(self: &Rc<Self>) {
        self.place_instruments();
        self.pulse_hud();
        self.update_properties();
        let size = (
            self.window.width(),
            self.window.height(),
            self.window.scale_factor(),
        );
        let canvas_size = (self.canvas.width(), self.canvas.height());
        let size_changed = self.last_size.replace(size) != size;
        let canvas_changed = self.last_canvas.replace(canvas_size) != canvas_size;
        if !size_changed && !canvas_changed {
            return;
        }
        if size_changed {
            self.update_image_toggle();
            self.update_options_placement();
            self.browser_responsive();
            self.dock_width.set(if size.0 >= 1600 { 328 } else { 304 });
        }
        let collapsed = size.0 < 1200 || size.0 - 128 - self.dock_width.get() - 6 < 640;
        let was = self.split.is_collapsed();
        if collapsed && !was {
            self.paned.set_end_child(None::<&gtk::Widget>);
            self.inspector_scroll.set_width_request(304);
            self.split.set_sidebar(Some(&self.inspector_scroll));
            self.split.set_collapsed(true);
            self.split.set_show_sidebar(false);
        }
        if !collapsed && was {
            let shown = self.inspector_shown();
            self.split.set_show_sidebar(false);
            self.split.set_sidebar(None::<&gtk::Widget>);
            self.split.set_collapsed(false);
            self.paned.set_end_child(Some(&self.inspector_scroll));
            self.show_inspector(shown);
        }
        let w = if size.0 >= 1600 { 328. } else { 304. };
        self.split.set_min_sidebar_width(w);
        self.split.set_max_sidebar_width(w);
        if size_changed && !collapsed {
            self.inspector_scroll.set_width_request(w as i32);
            self.setting_pane.set(true);
            self.paned
                .set_position((size.0 - 128 - self.dock_width.get() - 6).max(1));
            self.setting_pane.set(false);
        }
        self.sync_canvas();
        if canvas_changed {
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
    }
    fn inspector_shown(&self) -> bool {
        if self.split.is_collapsed() {
            self.split.shows_sidebar()
        } else {
            self.inspector_scroll.get_visible()
        }
    }
    fn show_inspector(&self, shown: bool) {
        if self.split.is_collapsed() {
            let was_shown = self.split.shows_sidebar();
            self.inspector_scroll.set_visible(true);
            self.split.set_show_sidebar(shown);
            if was_shown && !shown {
                self.canvas.grab_focus();
            }
        } else {
            self.inspector_scroll.set_visible(shown);
            if shown {
                self.setting_pane.set(true);
                self.paned
                    .set_position((self.paned.width() - self.dock_width.get() - 6).max(1));
                self.setting_pane.set(false);
            }
        }
    }
    fn focus_region(&self, reverse: bool) {
        if self.pages.visible_child_name().as_deref() == Some("browser") {
            self.browser
                .focus_region(gtk::prelude::GtkWindowExt::focus(&self.window), reverse);
            return;
        }
        self.reveal_hud();
        let regions: Vec<gtk::Widget> =
            if self.pages.visible_child_name().as_deref() == Some("compare") {
                let mut regions = vec![self.header.clone().upcast()];
                regions.extend(
                    self.comparison
                        .panes
                        .iter()
                        .filter(|p| p.canvas.is_mapped())
                        .map(|p| p.canvas.clone().upcast::<gtk::Widget>()),
                );
                regions.push(self.comparison.percent.clone().upcast());
                regions
            } else {
                let mut regions = vec![self.header.clone().upcast()];
                regions.extend([
                    self.canvas.clone().upcast(),
                    self.inspector_scroll.clone().upcast(),
                    self.zoom.clone().upcast(),
                ]);
                regions
            };
        let focus = gtk::prelude::GtkWindowExt::focus(&self.window);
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
fn editable_focus(window: &adw::ApplicationWindow) -> Option<gtk::Widget> {
    let mut current = gtk::prelude::GtkWindowExt::focus(window);
    while let Some(w) = current {
        if w.is::<gtk::Editable>() || w.is::<gtk::TextView>() || w.is::<gtk::SpinButton>() {
            return Some(w);
        }
        current = w.parent();
    }
    None
}
