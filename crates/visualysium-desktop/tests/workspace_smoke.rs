//! Developer UI smoke for an owned private display. No hardware probe or
//! independent integration expectation lives here.
use adw::prelude::*;
use gtk::{gdk, gio, glib};
use std::{
    path::Path,
    time::{Duration, Instant},
};
use visualysium_desktop::canvas::Canvas;

fn until(mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(15);
    let context = glib::MainContext::default();
    loop {
        while context.pending() {
            context.iteration(false);
        }
        if ready() {
            return;
        }
        assert!(Instant::now() < deadline, "workspace smoke timed out");
        std::thread::sleep(Duration::from_millis(5));
    }
}
fn descendants(widget: &gtk::Widget) -> Vec<gtk::Widget> {
    let mut widgets = vec![widget.clone()];
    let mut child = widget.first_child();
    while let Some(current) = child {
        widgets.extend(descendants(&current));
        child = current.next_sibling();
    }
    widgets
}
fn activate(window: &adw::ApplicationWindow, id: &str) {
    gtk::prelude::WidgetExt::activate_action(window, &format!("win.{id}"), None).unwrap();
}
fn status(window: &adw::ApplicationWindow) -> String {
    descendants(window.upcast_ref())
        .into_iter()
        .find(|w| w.widget_name() == "document-status")
        .expect("named document status")
        .downcast::<gtk::Label>()
        .unwrap()
        .text()
        .to_string()
}
fn status_unedited(window: &adw::ApplicationWindow) -> bool {
    descendants(window.upcast_ref())
        .into_iter()
        .find(|w| w.widget_name() == "document-status")
        .and_then(|w| w.downcast::<gtk::Label>().ok())
        .is_some_and(|l| l.text().contains('×') && l.tooltip_text().as_deref() == Some("Unedited"))
}

fn check_history_shortcut(window: &adw::ApplicationWindow, undo: &gtk::Button) {
    let toplevel = |title| {
        gtk::Window::list_toplevels()
            .into_iter()
            .filter_map(|widget| widget.downcast::<gtk::Window>().ok())
            .find(|window| window.title().as_deref() == Some(title) && window.is_visible())
            .unwrap()
    };
    let label = |key, modifiers| format!("Undo · {}", gtk::accelerator_get_label(key, modifiers));
    let control = gdk::ModifierType::CONTROL_MASK;
    let assert_hint = |operation, expected: &str| {
        assert_eq!(
            undo.tooltip_text().as_deref(),
            Some(expected),
            "Undo tooltip after {operation}"
        );
    };
    let default_hint = label(gdk::Key::z, control);
    assert_hint("opening history", &default_hint);
    activate(window, "shortcuts");
    let shortcuts = toplevel("Shortcuts");
    let action_button = |caption| {
        descendants(shortcuts.upcast_ref())
            .into_iter()
            .filter_map(|widget| widget.downcast::<gtk::ListBoxRow>().ok())
            .find_map(|row| {
                let widgets = descendants(row.upcast_ref());
                widgets
                    .iter()
                    .any(|widget| {
                        widget
                            .downcast_ref::<gtk::Label>()
                            .is_some_and(|text| text.text() == "Undo")
                    })
                    .then(|| {
                        widgets
                            .into_iter()
                            .filter_map(|widget| widget.downcast::<gtk::Button>().ok())
                            .find(|button| button.label().as_deref() == Some(caption))
                            .unwrap()
                    })
            })
            .unwrap()
    };
    action_button("Record / Edit…").emit_clicked();
    let capture_dialog = gtk::Window::list_toplevels()
        .into_iter()
        .filter_map(|widget| widget.downcast::<adw::MessageDialog>().ok())
        .find(|dialog| dialog.heading().as_deref() == Some("Press shortcut") && dialog.is_visible())
        .unwrap();
    let capture = capture_dialog.observe_controllers();
    let key = gdk::Key::F9;
    let modifiers = control | gdk::ModifierType::ALT_MASK;
    assert!(gtk::accelerator_valid(key, modifiers));
    assert!((0..capture.n_items()).any(|index| {
        capture
            .item(index)
            .and_downcast::<gtk::EventControllerKey>()
            .is_some_and(|keys| {
                keys.propagation_phase() == gtk::PropagationPhase::Capture
                    && keys.emit_by_name::<bool>("key-pressed", &[&key, &0u32, &modifiers])
            })
    }));
    assert!(
        !capture_dialog.is_visible(),
        "shortcut capture stayed open: {:?}",
        capture_dialog.body()
    );
    assert_hint("recording Ctrl+Alt+F9", &label(key, modifiers));
    action_button("Clear").emit_clicked();
    assert_hint("clearing the binding", "Undo");
    action_button("Reset action").emit_clicked();
    assert_hint("resetting the binding", &default_hint);
    shortcuts.close();
}
#[test]
fn native_workspace_opens_compares_edits_and_cancels_dirty_close() {
    assert_eq!(
        std::env::var("VISUALYSIUM_PRIVATE_DISPLAY").as_deref(),
        Ok("1"),
        "Use the owned native_session.py wrapper on the configured host."
    );
    adw::init().expect("private GTK display");
    let app = visualysium_desktop::application();
    app.register(None::<&gio::Cancellable>).unwrap();
    let window = visualysium_desktop::create_window(&app);
    window.present();
    until(|| window.is_mapped() && window.width() > 0);
    let named = |name: &str| {
        descendants(window.upcast_ref())
            .into_iter()
            .find(|widget| widget.widget_name() == name)
            .unwrap()
    };
    let header = descendants(window.upcast_ref())
        .into_iter()
        .find(|w| w.has_css_class("workspace-header"))
        .unwrap();
    let actions = named("header-actions").downcast::<gtk::Box>().unwrap();
    let search = named("search");
    let menu = named("main-menu").downcast::<gtk::MenuButton>().unwrap();
    let back = named("workspace-back").downcast::<gtk::Button>().unwrap();
    assert_eq!(actions.spacing(), 4);
    assert_eq!(actions.first_child().unwrap(), search);
    assert_eq!(actions.last_child().unwrap(), menu);
    assert_eq!(
        search.tooltip_text().as_deref(),
        Some("Search actions · Ctrl+K")
    );
    assert!(menu.menu_model().is_none() && menu.popover().is_none());
    assert!(!back.is_visible());
    assert!(!window.lookup_action("edit-image").unwrap().is_enabled());
    assert!(descendants(header.upcast_ref())
        .iter()
        .all(|w| !w.has_css_class("workspace-modes") && w.widget_name() != "edit-image"));
    let header_bounds = || {
        assert_eq!(header.height(), 48);
        [search.clone(), menu.clone().upcast()].map(|control| {
            let bounds = control.compute_bounds(&header).unwrap();
            assert_eq!((bounds.width(), bounds.height()), (32., 32.));
            (bounds.x(), bounds.width())
        })
    };
    until(|| header.height() > 0 && search.width() > 0);
    let welcome = header_bounds();
    let film = window.lookup_action("filmstrip").unwrap();
    assert_eq!(film.state().and_then(|state| state.get()), Some(true));
    assert!(!film.is_enabled(), "Welcome has no eligible image set");
    let image_bar = descendants(window.upcast_ref())
        .into_iter()
        .find(|widget| widget.widget_name() == "image-action-bar")
        .unwrap();
    assert!(!image_bar.is_mapped());
    assert!(!window
        .lookup_action("compare-align-centers")
        .unwrap()
        .is_enabled());
    let canvas = descendants(window.upcast_ref())
        .into_iter()
        .filter(|w| w.widget_name() == "editor-canvas")
        .find_map(|w| w.downcast::<Canvas>().ok())
        .unwrap();
    assert!(
        canvas.texture().is_none(),
        "welcome must not install sample pixels"
    );
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/images/ramp16.tiff");
    let file = gio::File::for_path(path);
    gtk::prelude::WidgetExt::activate_action(
        &window,
        "win.open-file",
        Some(&file.uri().to_variant()),
    )
    .unwrap();
    until(|| canvas.texture().is_some() && status_unedited(&window));
    assert_eq!(header_bounds(), welcome);
    assert_eq!(back.tooltip_text().as_deref(), Some("Back to Browse"));
    assert!(window.lookup_action("edit-image").unwrap().is_enabled());
    assert!(named("viewer-hint").is_visible());
    assert!(!descendants(canvas.upcast_ref())
        .iter()
        .any(|w| w.is::<gtk::PopoverMenu>()));
    let show_menu = |command: Option<&str>| {
        assert!(canvas.grab_focus());
        let controllers = canvas.observe_controllers();
        assert!((0..controllers.n_items())
            .filter_map(|i| controllers
                .item(i)
                .and_downcast::<gtk::EventControllerKey>())
            .any(|keys| keys.emit_by_name::<bool>(
                "key-pressed",
                &[&gdk::Key::Menu, &0u32, &gdk::ModifierType::empty()]
            )));
        let popup = named("workspace-context-menu")
            .downcast::<gtk::PopoverMenu>()
            .unwrap();
        assert!(popup.parent().is_some_and(|host| host.is::<gtk::Overlay>()));
        until(|| popup.is_mapped());
        assert!(!popup.has_arrow());
        let model = popup.menu_model().unwrap();
        if let Some(id) = command {
            assert!(window.lookup_action(id).unwrap().is_enabled());
            activate(&window, id);
        }
        popup.popdown();
        until(|| !popup.is_mapped() && popup.menu_model().is_none());
        if command != Some("quick-rotate-ccw") {
            assert!(canvas.has_focus());
        }
        model
    };
    assert_eq!(show_menu(Some("copy-path")).n_items(), 4);
    assert!(!named("viewer-hint").is_visible());
    for id in [
        "quick-rotate-ccw",
        "quick-rotate-cw",
        "quick-flip-h",
        "quick-flip-v",
        "copy-image",
        "open-with",
        "show-in-files",
        "copy-path",
    ] {
        assert!(!window.lookup_action(id).unwrap().is_enabled(), "{id}");
    }
    assert!(
        !window.lookup_action("trash-file").unwrap().is_enabled(),
        "trash-file stays disabled outside an open context menu"
    );
    assert_eq!(status(&window), "Path copied");
    let copied = glib::MainContext::default()
        .block_on(window.clipboard().read_text_future())
        .unwrap()
        .unwrap();
    assert_eq!(Path::new(copied.as_str()), file.path().unwrap());
    menu.popup();
    until(|| menu.popover().is_some_and(|p| p.is_mapped()));
    let top = menu.menu_model().unwrap().item_link(0, "section").unwrap();
    assert_eq!(
        top.item_attribute_value(0, "action", None).unwrap().str(),
        Some("win.edit-image")
    );
    assert_eq!(
        top.item_attribute_value(0, "hidden-when", None)
            .unwrap()
            .str(),
        Some("action-disabled")
    );
    menu.popdown();
    until(|| !menu.popover().unwrap().is_mapped());
    let opening = canvas.texture().unwrap();
    let notice = descendants(window.upcast_ref())
        .into_iter()
        .find(|widget| widget.widget_name() == "notice-bar")
        .unwrap();
    let footbar = descendants(window.upcast_ref())
        .into_iter()
        .find(|widget| widget.widget_name() == "status-bar")
        .unwrap();
    let open = |path: &Path| {
        gtk::prelude::WidgetExt::activate_action(
            &window,
            "win.open-file",
            Some(&gio::File::for_path(path).uri().to_variant()),
        )
        .unwrap()
    };
    let runtime = std::path::PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap());
    open(&runtime.join("missing-photo.tiff"));
    until(|| notice.is_mapped());
    assert!(
        footbar.is_mapped(),
        "the notice does not replace the status footbar"
    );
    let clean = runtime.join("clean-photo.tiff");
    let original_path = file.path().unwrap();
    std::fs::copy(&original_path, &clean).unwrap();
    open(&clean);
    until(|| {
        !notice.is_mapped()
            && canvas.texture().is_some_and(|texture| texture != opening)
            && status_unedited(&window)
    });
    let label = notice.first_child().and_downcast::<gtk::Label>().unwrap();
    assert!(label.text().is_empty() && label.tooltip_text().is_none());
    let original_bytes = std::fs::read(&clean).unwrap();
    show_menu(Some("quick-rotate-ccw"));
    until(|| {
        back.action_name().as_deref() == Some("win.viewer")
            && window.lookup_action("undo").unwrap().is_enabled()
    });
    assert_eq!(std::fs::read(&clean).unwrap(), original_bytes);
    activate(&window, "undo");
    until(|| !window.lookup_action("undo").unwrap().is_enabled());
    back.emit_clicked();
    until(|| back.action_name().as_deref() == Some("win.browser"));
    open(&runtime.join("second-missing-photo.tiff"));
    until(|| notice.is_mapped());
    activate(&window, "browser");
    until(|| !notice.is_mapped() && !canvas.is_mapped());
    assert!(footbar.is_mapped());
    assert_eq!(header_bounds(), welcome);
    assert!(!back.is_visible());
    assert!(!window.lookup_action("edit-image").unwrap().is_enabled());
    activate(&window, "comparison");
    until(|| back.is_mapped());
    assert_eq!(header_bounds(), welcome);
    assert_eq!(back.action_name().as_deref(), Some("win.browser"));
    assert!(!window.lookup_action("edit-image").unwrap().is_enabled());
    assert!(!descendants(window.upcast_ref())
        .iter()
        .any(|w| w.widget_name() == "comparison-return"));
    back.emit_clicked();
    until(|| !back.is_mapped());
    open(&original_path);
    until(|| canvas.is_mapped() && status_unedited(&window));
    assert!(!named("viewer-hint").is_visible());
    let opening = canvas.texture().unwrap();
    activate(&window, "actual");
    activate(&window, "pan-right");
    until(|| {
        let view = canvas.inspection_view();
        !view.fit && view.zoom == 1. && canvas.texture().is_some() && status_unedited(&window)
    });
    assert!(!window.lookup_action("wipe").unwrap().is_enabled());
    assert!(!window.lookup_action("undo").unwrap().is_enabled());
    assert!(
        window.lookup_action("guides").is_none() && window.lookup_action("inspector").is_none(),
        "Guides and Inspector actions must be completely removed"
    );
    assert!(
        descendants(window.upcast_ref()).iter().all(|w| ![
            "image-guides",
            "image-inspector-toggle",
            "rail-inspector"
        ]
        .contains(&w.widget_name().as_str())),
        "Guides and Inspector controls must be completely removed"
    );
    let viewer_undo = descendants(window.upcast_ref())
        .into_iter()
        .find(|w| w.widget_name() == "image-undo")
        .unwrap();
    let viewer_redo = descendants(window.upcast_ref())
        .into_iter()
        .find(|w| w.widget_name() == "image-redo")
        .unwrap();
    assert!(
        !viewer_undo.is_mapped() && !viewer_redo.is_mapped(),
        "Undo and Redo buttons must be hidden in Image Viewer"
    );
    let viewer_smoothing = descendants(window.upcast_ref())
        .into_iter()
        .find(|w| w.widget_name() == "image-smoothing")
        .unwrap()
        .downcast::<gtk::ToggleButton>()
        .unwrap();
    assert!(viewer_smoothing.is_mapped() && viewer_smoothing.is_active());
    let coordinates = descendants(window.upcast_ref())
        .into_iter()
        .find(|w| w.widget_name() == "pointer-coordinates")
        .unwrap()
        .downcast::<gtk::Label>()
        .unwrap();
    let controllers = canvas.observe_controllers();
    let motion = (0..controllers.n_items())
        .filter_map(|i| {
            controllers
                .item(i)?
                .downcast::<gtk::EventControllerMotion>()
                .ok()
        })
        .next()
        .unwrap();
    motion.emit_by_name::<()>("leave", &[]);
    assert!(!coordinates.is_mapped(), "idle Viewer has no RGB readout");
    let center = (
        f64::from(canvas.width()) / 2.,
        f64::from(canvas.height()) / 2.,
    );
    motion.emit_by_name::<()>("motion", &[&center.0, &center.1]);
    assert!(
        coordinates.is_mapped(),
        "hovering the Viewer canvas shows pixel RGB"
    );
    let rgb_text = coordinates.text();
    let rgb_channels: Vec<u8> = rgb_text
        .strip_prefix("RGB ")
        .expect("Viewer bottom-right readout must start with 'RGB '")
        .split(", ")
        .map(|part| part.parse::<u8>().expect("valid u8 RGB channel"))
        .collect();
    assert_eq!(rgb_channels.len(), 3, "expected 3 RGB channels: {rgb_text}");
    motion.emit_by_name::<()>("leave", &[]);
    assert!(
        !coordinates.is_mapped(),
        "leaving Viewer canvas hides RGB readout"
    );
    assert!(canvas.grab_focus());
    let keys = window.observe_controllers();
    assert!((0..keys.n_items())
        .filter_map(|i| keys.item(i).and_downcast::<gtk::EventControllerKey>())
        .any(|key| key.emit_by_name::<bool>(
            "key-pressed",
            &[&gdk::Key::e, &0u32, &gdk::ModifierType::empty()]
        )));
    until(|| {
        descendants(window.upcast_ref()).iter().any(|w| {
            w.widget_name() == "workspace-back"
                && w.is_mapped()
                && w.downcast_ref::<gtk::Button>()
                    .is_some_and(|button| button.action_name().as_deref() == Some("win.viewer"))
        })
    });
    motion.emit_by_name::<()>("leave", &[]);
    assert!(!coordinates.is_mapped(), "idle Edit has no coordinates");
    motion.emit_by_name::<()>("motion", &[&center.0, &center.1]);
    assert!(
        coordinates.is_mapped(),
        "hovering the Edit canvas shows coordinates"
    );
    assert!(coordinates.text().starts_with("x ") && coordinates.text().contains(" · y "));
    motion.emit_by_name::<()>("leave", &[]);
    assert!(
        !coordinates.is_mapped(),
        "leaving Edit canvas unmaps coordinates"
    );
    until(|| {
        descendants(window.upcast_ref())
            .into_iter()
            .any(|w| w.widget_name() == "photo-value-0-0" && w.is_mapped())
    });
    assert_eq!(header_bounds(), welcome);
    assert_eq!(back.tooltip_text().as_deref(), Some("Back to Viewer"));
    assert!(!window.lookup_action("edit-image").unwrap().is_enabled());
    assert_eq!(show_menu(None).n_items(), 4);
    assert_eq!(canvas.inspection_view().zoom, 1.);
    until(|| window.lookup_action("wipe").unwrap().is_enabled());
    activate(&window, "wipe");
    let exposure = descendants(window.upcast_ref())
        .into_iter()
        .filter(|w| w.widget_name() == "photo-value-0-0" && w.is_mapped())
        .filter_map(|w| w.downcast::<gtk::Entry>().ok())
        .next()
        .unwrap();
    visualysium_desktop::workspace::set_stepper_value(&exposure, 1.25);
    assert!(status(&window).ends_with("Unedited"));
    exposure.emit_by_name::<()>("activate", &[]);
    until(|| {
        canvas.texture().is_some_and(|texture| texture != opening)
            && status(&window).ends_with("Unsaved")
    });
    assert_ne!(
        canvas.texture().unwrap(),
        opening,
        "committed Core edit must publish a fresh texture"
    );
    let toggle = back;
    let grip = named("comparison-wipe-grip");
    let before = named("comparison-before-chip");
    let after = named("comparison-after-chip");
    let image_bar = named("image-action-bar");
    let undo = named("image-undo").downcast::<gtk::Button>().unwrap();
    let redo = named("image-redo").downcast::<gtk::Button>().unwrap();
    let smoothing = named("image-smoothing")
        .downcast::<gtk::ToggleButton>()
        .unwrap();
    let inspector_pane = named("inspector-pane");
    assert!(image_bar.is_mapped() && undo.is_mapped() && redo.is_mapped());
    assert!(smoothing.is_mapped() && smoothing.is_active());
    assert!(
        inspector_pane.is_mapped(),
        "Edit inspector pane is always visible"
    );
    assert!(descendants(&image_bar).iter().all(|widget| ![
        "image-curves",
        "image-guides",
        "image-inspector-toggle"
    ]
    .contains(&widget.widget_name().as_str())));
    let heading = named("photo-target")
        .first_child()
        .and_downcast::<gtk::Label>()
        .unwrap();
    assert_eq!(heading.text(), "Photo Edit");
    for removed in ["hud-pin", "reset-layout", "guides", "inspector"] {
        assert!(window.lookup_action(removed).is_none());
    }
    assert!(descendants(&image_bar).iter().all(|widget| {
        !["image-pin-zoom", "image-reset-layout"].contains(&widget.widget_name().as_str())
    }));
    let smoothing_action = window.lookup_action("smoothing").unwrap();
    assert!(smoothing.grab_focus());
    for _ in 0..2 {
        let expected = !smoothing.is_active();
        smoothing.emit_clicked();
        assert_eq!(smoothing.is_active(), expected);
        assert_eq!(
            smoothing_action.state().and_then(|state| state.get()),
            Some(expected)
        );
    }
    // Verify Edit-mode zooming (zoom-in, zoom-out, Fit, 100%, HUD stepper) renders cleanly.
    let zoom_before = canvas.inspection_view().zoom;
    activate(&window, "zoom-in");
    until(|| canvas.inspection_view().zoom > zoom_before && canvas.texture().is_some());
    let zoomed_in = canvas.inspection_view().zoom;
    assert!(zoomed_in > zoom_before);
    activate(&window, "zoom-out");
    until(|| canvas.inspection_view().zoom < zoomed_in && canvas.texture().is_some());
    activate(&window, "fit");
    until(|| canvas.inspection_view().fit && canvas.texture().is_some());
    activate(&window, "actual");
    until(|| !canvas.inspection_view().fit && (canvas.inspection_view().zoom - 1.).abs() < 1e-6);
    assert!(undo.is_sensitive() && !redo.is_sensitive());
    check_history_shortcut(&window, &undo);
    let controllers = canvas.observe_controllers();
    let click = (0..controllers.n_items())
        .filter_map(|index| controllers.item(index).and_downcast::<gtk::GestureClick>())
        .find(|gesture| gesture.name().as_deref() == Some("viewer-double-click"))
        .unwrap();
    let click_canvas = |count| {
        let center_x = f64::from(canvas.width()) / 2.;
        let center_y = f64::from(canvas.height()) / 2.;
        assert!(
            canvas.contains(center_x, center_y),
            "canvas must be allocated"
        );
        click.emit_by_name::<()>("pressed", &[&count, &center_x, &center_y]);
        click.emit_by_name::<()>("released", &[&count, &center_x, &center_y]);
    };
    click_canvas(2i32);
    assert!(
        canvas.is_mapped() && grip.is_mapped(),
        "Edit ignores double-click navigation"
    );
    assert!(grip.is_mapped() && before.is_mapped() && after.is_mapped());
    toggle.emit_clicked();
    until(|| toggle.action_name().as_deref() == Some("win.browser"));
    assert!(image_bar.is_mapped());
    assert!(!inspector_pane.is_mapped());
    assert!(!undo.is_mapped() && !redo.is_mapped());
    assert!(!undo.is_sensitive() && !redo.is_sensitive());
    assert!(!grip.is_mapped() && !before.is_mapped() && !after.is_mapped());
    for action in ["before", "wipe", "hold-before"] {
        assert!(
            !window.lookup_action(action).unwrap().is_enabled(),
            "{action}"
        );
    }
    assert_eq!(canvas.inspection_view().zoom, 1.);
    assert!(status(&window).ends_with("Unsaved"));
    click_canvas(1i32);
    assert!(canvas.is_mapped());
    click_canvas(2i32);
    let browser_modes = named("browser-view-modes");
    assert!(!canvas.is_mapped(), "Viewer double-click leaves the canvas");
    until(|| browser_modes.is_mapped());
    assert!(!image_bar.is_mapped());
    activate(&window, "editor");
    until(|| {
        canvas.is_mapped()
            && !browser_modes.is_mapped()
            && toggle.action_name().as_deref() == Some("win.browser")
            && status(&window).ends_with("Unsaved")
    });
    assert!(canvas.grab_focus());
    let controllers = window.observe_controllers();
    assert!((0..controllers.n_items())
        .filter_map(|index| controllers
            .item(index)
            .and_downcast::<gtk::EventControllerKey>())
        .filter(|controller| controller.propagation_phase() == gtk::PropagationPhase::Capture)
        .any(|controller| {
            controller.emit_by_name::<bool>(
                "key-pressed",
                &[&gdk::Key::Escape, &0u32, &gdk::ModifierType::empty()],
            )
        }));
    assert!(!canvas.is_mapped(), "Viewer Escape leaves the canvas");
    until(|| browser_modes.is_mapped());
    activate(&window, "editor");
    until(|| toggle.is_mapped() && toggle.action_name().as_deref() == Some("win.browser"));
    activate(&window, "edit-image");
    until(|| toggle.action_name().as_deref() == Some("win.viewer"));
    assert!(!grip.is_mapped() && !before.is_mapped() && !after.is_mapped());
    activate(&window, "wipe");
    until(|| grip.is_mapped());
    assert!(grip.tooltip_text().is_some_and(|text| text.contains("50%")));
    activate(&window, "duplicate");
    until(|| canvas.texture().is_some() && status(&window).ends_with("Unsaved"));
    undo.emit_clicked();
    until(|| redo.is_sensitive());
    redo.emit_clicked();
    until(|| canvas.texture().is_some() && status(&window).ends_with("Unsaved"));
    activate(&window, "fit");
    activate(&window, "search");
    let search = gtk::Window::list_toplevels()
        .into_iter()
        .filter_map(|widget| widget.downcast::<gtk::Window>().ok())
        .find(|w| w.title().as_deref() == Some("Search actions"))
        .unwrap();
    search.close();
    // Quit cancellation retains the actual document and its live canvas.
    window.close();
    let mut prompt = None;
    until(|| {
        prompt = gtk::Window::list_toplevels()
            .into_iter()
            .find_map(|w| w.downcast::<adw::MessageDialog>().ok());
        prompt.is_some()
    });
    prompt.take().unwrap().response("cancel");
    assert!(window.is_mapped());
    assert!(canvas.texture().is_some());
    window.close();
    until(|| {
        prompt = gtk::Window::list_toplevels()
            .into_iter()
            .find_map(|w| w.downcast::<adw::MessageDialog>().ok());
        prompt.is_some()
    });
    prompt.take().unwrap().response("discard");
    until(|| app.windows().is_empty());
    let retired = Instant::now() + Duration::from_millis(100);
    until(|| Instant::now() >= retired);
    let raw_window = visualysium_desktop::create_window(&app);
    raw_window.present();
    let raw_canvas = descendants(raw_window.upcast_ref())
        .into_iter()
        .find(|widget| widget.widget_name() == "editor-canvas")
        .unwrap()
        .downcast::<Canvas>()
        .unwrap();
    let raw = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/raw/nikon-d70s-bayer.nef");
    let file = gio::File::for_path(&raw);
    gtk::prelude::WidgetExt::activate_action(
        &raw_window,
        "win.open-file",
        Some(&file.uri().to_variant()),
    )
    .unwrap();
    until(|| {
        raw_canvas.is_mapped() && raw_canvas.texture().is_some() && status_unedited(&raw_window)
    });
    assert!(!raw_window
        .lookup_action("add-adjustment")
        .unwrap()
        .is_enabled());
    assert!(status(&raw_window).contains("Camera JPEG preview"));
    let preview = raw_canvas.texture().unwrap();
    activate(&raw_window, "edit-image");
    until(|| {
        raw_window
            .lookup_action("add-adjustment")
            .unwrap()
            .is_enabled()
            && raw_canvas
                .texture()
                .is_some_and(|texture| texture != preview)
    });
    raw_window.close();
    app.quit();
}
