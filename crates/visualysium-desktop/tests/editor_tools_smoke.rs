//! Developer smoke; execution belongs to the Lead's owned native display.
use adw::prelude::*;
use gtk::{gdk, gio, glib};
use std::time::{Duration, Instant};
use visualysium_desktop::canvas::Canvas;

fn descendants(widget: &gtk::Widget) -> Vec<gtk::Widget> {
    let mut all = vec![widget.clone()];
    let mut child = widget.first_child();
    while let Some(w) = child {
        all.extend(descendants(&w));
        child = w.next_sibling();
    }
    all
}
fn named(root: &impl IsA<gtk::Widget>, name: &str) -> gtk::Widget {
    descendants(root.as_ref())
        .into_iter()
        .find(|w| w.widget_name() == name)
        .unwrap_or_else(|| panic!("missing {name}"))
}
fn until(description: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let context = glib::MainContext::default();
        while context.pending() {
            context.iteration(false);
        }
        if ready() {
            return;
        }
        assert!(Instant::now() < deadline, "{description} timed out");
        std::thread::sleep(Duration::from_millis(5));
    }
}
fn activate(window: &adw::ApplicationWindow, id: &str) {
    let action = window.lookup_action(id).unwrap();
    assert!(action.is_enabled(), "{id} disabled");
    action.activate(None);
}
fn pixels(texture: &gdk::Texture) -> (i32, i32, Vec<u8>) {
    let stride = texture.width() as usize * 4;
    let mut pixels = vec![0; stride * texture.height() as usize];
    texture.download(&mut pixels, stride);
    (texture.width(), texture.height(), pixels)
}
fn spin(root: &impl IsA<gtk::Widget>, name: &str) -> gtk::SpinButton {
    named(root, name).downcast().unwrap()
}
fn button(root: &impl IsA<gtk::Widget>, label: &str) -> gtk::Button {
    descendants(root.as_ref())
        .into_iter()
        .filter_map(|w| w.downcast::<gtk::Button>().ok())
        .find(|b| b.label().as_deref() == Some(label))
        .unwrap()
}
fn escape(spin: &gtk::SpinButton) {
    let controllers = spin.observe_controllers();
    assert!((0..controllers.n_items())
        .filter_map(|i| controllers
            .item(i)?
            .downcast::<gtk::EventControllerKey>()
            .ok())
        .any(|keys| keys.emit_by_name::<bool>(
            "key-pressed",
            &[&gdk::Key::Escape, &0u32, &gdk::ModifierType::empty()]
        )));
}
#[test]
fn native_direct_photo_and_six_tools_commit_cancel_and_undo() {
    assert_eq!(
        std::env::var("VISUALYSIUM_PRIVATE_DISPLAY").as_deref(),
        Ok("1")
    );
    adw::init().unwrap();
    let app = visualysium_desktop::application();
    app.register(None::<&gio::Cancellable>).unwrap();
    let window = visualysium_desktop::create_window(&app);
    window.present();
    until("window", || window.is_mapped());
    let fixture =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/images/ramp16.tiff");
    let cancel = visualysium_core::CancelToken::default();
    let visualysium_desktop::worker::Opened::Editable(session) =
        visualysium_desktop::worker::open(&fixture, &cancel).unwrap()
    else {
        panic!("editable fixture")
    };
    let opening_project = session.document.capture_project().unwrap();
    let opening_cursor = i32::try_from(opening_project.cursor()).unwrap();
    let opening_history = opening_project
        .history()
        .map(|h| (h.id(), h.label().to_owned(), h.committed_at_ms()))
        .collect::<Vec<_>>();
    let native = std::env::temp_dir().join(format!("vlys-t049-{}.vlys", std::process::id()));
    visualysium_formats::save_native(
        &opening_project,
        &native,
        &visualysium_formats::SaveOptions::default(),
        &cancel,
    )
    .unwrap();
    let initial_file = std::fs::read(&native).unwrap();
    let file = gio::File::for_path(&native);
    gtk::prelude::WidgetExt::activate_action(
        &window,
        "win.open-file",
        Some(&file.uri().to_variant()),
    )
    .unwrap();
    let canvas = named(&window, "editor-canvas")
        .downcast::<Canvas>()
        .unwrap();
    let status = named(&window, "document-status")
        .downcast::<gtk::Label>()
        .unwrap();
    until("saved photo", || {
        canvas.texture().is_some() && status.text().ends_with("Saved")
    });
    let viewer_pixels = pixels(&canvas.texture().unwrap());
    let viewer_stamp = canvas.published_stamp();
    let opening_state = status.tooltip_text().unwrap();
    let rail = descendants(window.upcast_ref())
        .into_iter()
        .find(|w| w.has_css_class("tool-rail"))
        .unwrap();
    assert!(!rail.is_mapped());
    assert!(!descendants(window.upcast_ref())
        .iter()
        .any(|w| w.widget_name().starts_with("photo-value-")));
    let tools = descendants(&rail)
        .iter()
        .filter_map(|w| w.downcast_ref::<gtk::Button>())
        .filter_map(|b| b.action_name())
        .map(|a| a.to_string())
        .collect::<Vec<_>>();
    assert_eq!(
        tools,
        [
            "win.navigate",
            "win.photography",
            "win.crop",
            "win.rotate",
            "win.resize",
            "win.transform"
        ]
    );
    let edit_image = named(&window, "edit-image")
        .downcast::<gtk::Button>()
        .unwrap();
    let view_image = named(&window, "view-image")
        .downcast::<gtk::Button>()
        .unwrap();
    let inspector = named(&window, "inspector-scroll");
    let enter_edit = || {
        assert!(edit_image.is_mapped());
        edit_image.emit_clicked();
        until("Edit opens in Move with the inspector closed", || {
            rail.is_mapped()
                && view_image.is_mapped()
                && !inspector.is_mapped()
                && named(&rail, "navigate").has_css_class("suggested-action")
        });
        assert!(named(&window, "active-tool").is_mapped());
    };
    let photo_edit = named(&rail, "photography")
        .downcast::<gtk::Button>()
        .unwrap();
    enter_edit();
    for id in ["histogram", "properties", "curve-visibility", "hud-pin"] {
        assert_eq!(
            window.lookup_action(id).unwrap().state().unwrap().get(),
            Some(false)
        );
    }
    photo_edit.emit_clicked();
    until("explicit Photo Edit", || {
        rail.is_mapped() && spin(&window, "photo-value-0-0").is_mapped()
    });
    assert_eq!(status.tooltip_text().as_ref(), Some(&opening_state));
    view_image.emit_clicked();
    until("View Image closes editing controls", || {
        !rail.is_mapped()
            && !descendants(window.upcast_ref())
                .iter()
                .any(|w| w.widget_name() == "photo-value-0-0" && w.is_mapped())
    });
    enter_edit();
    photo_edit.emit_clicked();
    until("Photo Edit opens its controls", || {
        rail.is_mapped() && spin(&window, "photo-value-0-0").is_mapped()
    });
    assert_eq!(status.tooltip_text().as_ref(), Some(&opening_state));
    let history = named(&window, "history-states")
        .downcast::<gtk::ListBox>()
        .unwrap();
    assert_eq!(history.selected_row().unwrap().index(), opening_cursor);
    assert_eq!(
        history.observe_children().n_items() as usize,
        opening_history.len() + 1,
        "opening native history survives"
    );
    assert!(!descendants(window.upcast_ref())
        .iter()
        .any(|w| w.widget_name() == "adjustment-add"));
    for section in descendants(window.upcast_ref())
        .into_iter()
        .filter_map(|w| w.downcast::<gtk::Expander>().ok())
        .filter(|w| w.widget_name().starts_with("photo-section-"))
    {
        section.set_expanded(true);
    }
    until("all photo sections mapped", || {
        descendants(window.upcast_ref())
            .iter()
            .filter(|w| w.widget_name().starts_with("photo-family-") && w.is_mapped())
            .count()
            == 16
    });
    let mut settled = (canvas.width(), canvas.height(), canvas.published_stamp());
    let mut stable_since = Instant::now();
    until("settled editing viewport before pixel baseline", || {
        let current = (canvas.width(), canvas.height(), canvas.published_stamp());
        if current != settled {
            settled = current;
            stable_since = Instant::now();
        }
        canvas.published_stamp() > viewer_stamp
            && status.text().contains("Current preview")
            && stable_since.elapsed() >= Duration::from_millis(100)
    });
    assert_eq!(status.tooltip_text().as_ref(), Some(&opening_state));
    let opening_pixels = pixels(&canvas.texture().unwrap());
    eprintln!(
        "Pixel baseline: Viewer={}x{} / {} bytes / stamp {viewer_stamp}; \
         Edit={}x{} / {} bytes / stamp {} / viewport {}x{} / view {:?}; bytes_equal={}",
        viewer_pixels.0,
        viewer_pixels.1,
        viewer_pixels.2.len(),
        opening_pixels.0,
        opening_pixels.1,
        opening_pixels.2.len(),
        canvas.published_stamp(),
        canvas.width(),
        canvas.height(),
        canvas.inspection_view(),
        viewer_pixels == opening_pixels
    );
    assert_eq!(
        descendants(window.upcast_ref())
            .iter()
            .filter(|w| w.widget_name().starts_with("photo-family-"))
            .map(|w| w.widget_name().to_string())
            .collect::<std::collections::BTreeSet<_>>(),
        (0..16).map(|i| format!("photo-family-{i}")).collect()
    );
    assert!(!window.lookup_action("undo").unwrap().is_enabled());
    // Native scale motion is fractional even when its step is 0.01/0.001.
    // Each displayed value must identify the same f32 that changed the image.
    for (family, parameter, value) in [
        (0, 0, 0.32123456789),
        (1, 0, 0.123456789),
        (6, 1, 0.234567891),
        (7, 1, 1.234567891),
    ] {
        let value_field = spin(&window, &format!("photo-value-{family}-{parameter}"));
        let original = value_field.value();
        let scale = named(&window, &format!("photo-scale-{family}-{parameter}"))
            .downcast::<gtk::Scale>()
            .unwrap();
        let stamp = canvas.published_stamp();
        scale.set_value(value);
        assert!(
            !value_field.text().is_empty(),
            "family {family} fractional output"
        );
        assert_eq!(value_field.text().parse::<f32>().unwrap(), value as f32);
        assert_eq!(value_field.value() as f32, value as f32);
        assert!(value_field.is_numeric());
        assert!(!value_field.has_css_class("error"));
        assert!(!window.lookup_action("undo").unwrap().is_enabled());
        until("fractional preview changes pixels", || {
            canvas.published_stamp() > stamp && pixels(&canvas.texture().unwrap()) != opening_pixels
        });
        escape(&value_field);
        assert_eq!(value_field.value(), original);
        until("fractional cancel restores exact pixels", || {
            pixels(&canvas.texture().unwrap()) == opening_pixels
        });
    }
    let black_white = spin(&window, "photo-value-7-0");
    let black_scale = named(&window, "photo-scale-7-0")
        .downcast::<gtk::Scale>()
        .unwrap();
    let white_scale = named(&window, "photo-scale-7-1")
        .downcast::<gtk::Scale>()
        .unwrap();
    black_white.set_text("2");
    black_white.emit_by_name::<()>("activate", &[]);
    assert!(black_white.has_css_class("error"));
    let rejection = descendants(window.upcast_ref())
        .into_iter()
        .filter_map(|w| w.downcast::<gtk::Label>().ok())
        .find(|l| l.text().starts_with("Value was not applied:"))
        .unwrap();
    assert!(rejection.is_mapped());
    black_scale.set_value(20.);
    assert!(!black_white.has_css_class("error"));
    assert!(1f32 - black_white.value() as f32 >= 1e-5);
    assert_eq!(
        black_white.text().parse::<f32>().unwrap(),
        black_white.value() as f32
    );
    assert!(
        !rejection.is_mapped(),
        "recovered edit clears its rejection"
    );
    escape(&black_white);
    white_scale.set_value(2.);
    assert!(black_scale.adjustment().upper() > 1.9, "peer limit expands");
    black_scale.set_value(1.5);
    assert_eq!(black_white.value(), 1.5);
    assert!(!black_white.has_css_class("error"));
    escape(&black_white);
    // Escape cancels the entire preview; retire the other synthetic field
    // just as its native focus completion would before the next gesture.
    escape(&spin(&window, "photo-value-7-1"));
    assert!(!window.lookup_action("undo").unwrap().is_enabled());
    for family in [5, 12] {
        for settings in descendants(&named(&window, &format!("photo-family-{family}")))
            .into_iter()
            .filter_map(|w| w.downcast::<gtk::Expander>().ok())
        {
            settings.set_expanded(true);
        }
    }
    let radius = spin(&window, "photo-value-12-1");
    let original_radius = radius.value();
    radius.grab_focus();
    radius.set_value(7.);
    escape(&radius);
    assert_eq!(radius.value(), original_radius);
    let amount = spin(&window, "photo-value-12-0");
    amount.set_value(1.);
    assert_eq!(spin(&window, "photo-value-12-1").value(), original_radius);
    escape(&amount);
    assert!(!window.lookup_action("undo").unwrap().is_enabled());
    let black = spin(&window, "photo-value-5-0");
    black.grab_focus();
    black.set_text("2");
    for _ in 0..2 {
        black.emit_by_name::<()>("activate", &[]);
        assert!(
            black.has_css_class("error"),
            "Levels ordering remains invalid"
        );
        assert_eq!(black.text(), "2", "retain the rejected joint-order input");
    }
    canvas.grab_focus();
    assert!(
        black.has_css_class("error"),
        "focus completion revalidates Levels"
    );
    activate(&window, "resize");
    assert!(
        !named(&window, "panel-resize").is_mapped(),
        "semantic error blocks switching"
    );
    escape(&black);
    assert_eq!(black.value(), 0.);
    assert_eq!(black.text(), "0");
    assert!(!black.has_css_class("error"));
    black.set_text("2");
    black.emit_by_name::<()>("activate", &[]);
    assert!(black.has_css_class("error"));
    black.set_text("0");
    black.emit_by_name::<()>("activate", &[]);
    assert!(
        !black.has_css_class("error"),
        "valid correction clears the error"
    );
    assert!(!window.lookup_action("undo").unwrap().is_enabled());
    let exposure = spin(&window, "photo-value-0-0");
    exposure.grab_focus();
    exposure.set_value(1.25);
    assert!(
        !window.lookup_action("undo").unwrap().is_enabled(),
        "preview is transient"
    );
    escape(&exposure);
    assert_eq!(exposure.value(), 0.);
    assert!(!window.lookup_action("undo").unwrap().is_enabled());
    exposure.set_text("1.25");
    let numeric_focus = gtk::prelude::GtkWindowExt::focus(&window);
    exposure.emit_by_name::<()>("activate", &[]);
    assert_eq!(gtk::prelude::GtkWindowExt::focus(&window), numeric_focus);
    assert_eq!(spin(&window, "photo-value-0-0"), exposure);
    let history = named(&window, "history-states")
        .downcast::<gtk::ListBox>()
        .unwrap();
    assert_eq!(history.selected_row().unwrap().index(), opening_cursor + 1);
    assert_eq!(
        history.observe_children().n_items() as usize,
        opening_history.len() + 2,
        "History updates immediately on numeric commit, before Undo"
    );
    assert!(window.lookup_action("undo").unwrap().is_enabled());
    until("first committed exposure pixels", || {
        pixels(&canvas.texture().unwrap()) != opening_pixels
    });
    let first_pixels = pixels(&canvas.texture().unwrap());
    activate(&window, "undo");
    assert_eq!(spin(&window, "photo-value-0-0").value(), 0.);
    assert_eq!(
        status.tooltip_text().unwrap().split(" · ").nth(1),
        opening_state.split(" · ").nth(1),
        "Undo restores the exact committed opening StateId"
    );
    until("focused numeric undo restores exact opening pixels", || {
        pixels(&canvas.texture().unwrap()) == opening_pixels
    });
    assert!(
        !window.lookup_action("undo").unwrap().is_enabled(),
        "retiring the focused numeric field must not commit after Undo"
    );
    activate(&window, "redo");
    assert_eq!(spin(&window, "photo-value-0-0").value(), 1.25);
    until(
        "focused numeric redo restores exact exposure pixels",
        || pixels(&canvas.texture().unwrap()) == first_pixels,
    );
    let scale = descendants(&named(&window, "photo-family-0"))
        .into_iter()
        .find_map(|w| w.downcast::<gtk::Scale>().ok())
        .unwrap();
    let controllers = scale.observe_controllers();
    let keys = (0..controllers.n_items())
        .find_map(|i| {
            controllers
                .item(i)
                .and_downcast::<gtk::EventControllerKey>()
        })
        .unwrap();
    scale.grab_focus();
    keys.emit_by_name::<bool>(
        "key-pressed",
        &[&gdk::Key::Right, &0u32, &gdk::ModifierType::empty()],
    );
    let second_ev = f64::from(2.5432189f32);
    for value in [1.501234567, 2.001234567, second_ev] {
        scale.set_value(value);
        assert_eq!(
            spin(&window, "photo-value-0-0")
                .text()
                .parse::<f32>()
                .unwrap(),
            value as f32
        );
    }
    assert_eq!(spin(&window, "photo-value-0-0").value(), second_ev);
    keys.emit_by_name::<()>(
        "key-released",
        &[&gdk::Key::Right, &0u32, &gdk::ModifierType::empty()],
    );
    activate(&window, "undo");
    assert_eq!(
        spin(&window, "photo-value-0-0").value(),
        1.25,
        "one slider gesture has one undo step"
    );
    activate(&window, "redo");
    assert_eq!(spin(&window, "photo-value-0-0").value(), second_ev);
    until("second committed exposure pixels", || {
        pixels(&canvas.texture().unwrap()) != first_pixels
    });
    let second_pixels = pixels(&canvas.texture().unwrap());
    let tool_pages = named(&window, "tool-panels")
        .downcast::<gtk::Stack>()
        .unwrap();
    let built_pages = tool_pages.pages().n_items();
    let inspector_pages = named(&window, "inspector-tabs")
        .downcast::<gtk::StackSwitcher>()
        .unwrap()
        .stack()
        .unwrap();
    assert_eq!(inspector_pages.pages().n_items(), 2);
    assert_eq!(
        inspector_pages.visible_child_name().as_deref(),
        Some("selected-action")
    );
    inspector_pages.set_visible_child_name("layers");
    let history = named(&window, "history-states")
        .downcast::<gtk::ListBox>()
        .unwrap();
    assert_eq!(history.selected_row().unwrap().index(), opening_cursor + 2);
    assert_eq!(
        history.observe_children().n_items() as usize,
        opening_history.len() + 3,
        "two direct edits append to the fixture history"
    );
    for (at, value, expected) in [
        (opening_cursor, 0., &opening_pixels),
        (opening_cursor + 1, 1.25, &first_pixels),
        (opening_cursor + 2, second_ev, &second_pixels),
    ] {
        let history = named(&window, "history-states")
            .downcast::<gtk::ListBox>()
            .unwrap();
        let row = history.row_at_index(at).unwrap();
        assert!(row.height_request() == 32);
        history.emit_by_name::<()>("row-activated", &[&row]);
        assert_eq!(spin(&window, "photo-value-0-0").value(), value);
        until("history restores exact rendered state", || {
            pixels(&canvas.texture().unwrap()) == *expected
        });
        assert_eq!(
            named(&window, "history-states")
                .downcast::<gtk::ListBox>()
                .unwrap()
                .selected_row()
                .unwrap()
                .index(),
            at
        );
    }
    for (action, at, value, expected) in [
        ("undo", opening_cursor + 1, 1.25, &first_pixels),
        ("undo", opening_cursor, 0., &opening_pixels),
        ("redo", opening_cursor + 1, 1.25, &first_pixels),
        ("redo", opening_cursor + 2, second_ev, &second_pixels),
    ] {
        activate(&window, action);
        assert_eq!(spin(&window, "photo-value-0-0").value(), value);
        assert_eq!(
            named(&window, "history-states")
                .downcast::<gtk::ListBox>()
                .unwrap()
                .selected_row()
                .unwrap()
                .index(),
            at
        );
        until("undo/redo restores exact rendered state", || {
            pixels(&canvas.texture().unwrap()) == *expected
        });
    }
    let second_state = status.tooltip_text().unwrap();
    for _ in 0..2 {
        activate(&window, "viewer");
        until("View hides editing", || !rail.is_mapped());
        assert_eq!(status.tooltip_text().as_ref(), Some(&second_state));
        enter_edit();
        photo_edit.emit_clicked();
        until("Photo Edit reopens the current adjustment values", || {
            spin(&window, "photo-value-0-0").is_mapped()
        });
        assert_eq!(
            tool_pages.pages().n_items(),
            built_pages,
            "tool pages are built once"
        );
        assert_eq!(status.tooltip_text().as_ref(), Some(&second_state));
    }
    assert_eq!(std::fs::read(&native).unwrap(), initial_file);
    let exposure = spin(&window, "photo-value-0-0");
    exposure.grab_focus();
    assert!(exposure.is_numeric());
    exposure.set_text("-");
    let rejected_text = exposure.text();
    assert_eq!(rejected_text, "-");
    for _ in 0..2 {
        exposure.emit_by_name::<()>("activate", &[]);
        assert!(exposure.has_css_class("error"));
        assert_eq!(
            exposure.text(),
            rejected_text,
            "retain rejected lexical input"
        );
        assert_eq!(
            exposure.value(),
            second_ev,
            "retain the last valid adjustment"
        );
    }
    canvas.grab_focus();
    assert!(exposure.has_css_class("error"));
    assert_eq!(
        exposure.text(),
        rejected_text,
        "focus completion retains rejected input"
    );
    activate(&window, "resize");
    assert!(
        spin(&window, "photo-value-0-0").has_css_class("error"),
        "invalid input blocks switching"
    );
    activate(&window, "viewer");
    assert!(rail.is_mapped(), "invalid input blocks leaving editing");
    assert!(!window
        .lookup_action("viewer")
        .unwrap()
        .state()
        .unwrap()
        .get::<bool>()
        .unwrap());
    escape(&exposure);
    assert!(!exposure.has_css_class("error"));
    assert_eq!(exposure.text(), (second_ev as f32).to_string());
    activate(&window, "save");
    until("saved direct edit", || status.text().ends_with("Saved"));
    let visualysium_desktop::worker::Opened::Editable(saved) =
        visualysium_desktop::worker::open(&native, &cancel).unwrap()
    else {
        panic!("saved project")
    };
    let saved_project = saved.document.capture_project().unwrap();
    assert_eq!(
        visualysium_desktop::editor::parameters(&saved.operations().unwrap()[0].kind)[0].value,
        second_ev
    );
    assert_eq!(saved_project.cursor(), opening_project.cursor() + 2);
    assert_eq!(saved_project.history().len(), opening_history.len() + 2);
    assert_eq!(
        saved_project
            .history()
            .take(opening_history.len())
            .map(|h| (h.id(), h.label().to_owned(), h.committed_at_ms()))
            .collect::<Vec<_>>(),
        opening_history,
        "saving direct edits preserves the fixture's existing history"
    );
    assert_eq!(
        saved.operations().unwrap().len(),
        1,
        "no neutral default operations persisted"
    );
    let stored = saved.operations().unwrap()[0].id;
    let baseline = pixels(&canvas.texture().unwrap());
    for id in ["crop", "rotate", "resize", "transform"] {
        activate(&window, id);
        let panel = named(&window, &format!("panel-{id}"));
        until("geometry panel", || panel.is_mapped());
        button(&panel, "Cancel").emit_clicked();
        assert_eq!(pixels(&canvas.texture().unwrap()), baseline);
        assert!(status.text().ends_with("Saved"));
    }
    activate(&window, "resize");
    let panel = named(&window, "panel-resize");
    let width = spin(&panel, "geometry-width");
    let original_width = width.value();
    width.set_value(original_width / 2.);
    button(&panel, "Cancel").emit_clicked();
    assert_eq!(width.value(), original_width);
    width.set_value(original_width / 2.);
    button(&panel, "Apply resize").emit_clicked();
    activate(&window, "save");
    until("saved resize", || status.text().ends_with("Saved"));
    let visualysium_desktop::worker::Opened::Editable(resized) =
        visualysium_desktop::worker::open(&native, &cancel).unwrap()
    else {
        panic!("resize project")
    };
    assert_eq!(
        resized.snapshot().state.canvas().width,
        original_width as u32 / 2
    );
    assert_eq!(resized.operations().unwrap()[0].id, stored);
    activate(&window, "undo");
    activate(&window, "save");
    until("saved undo", || status.text().ends_with("Saved"));
    let visualysium_desktop::worker::Opened::Editable(restored) =
        visualysium_desktop::worker::open(&native, &cancel).unwrap()
    else {
        panic!("restored")
    };
    assert_eq!(
        restored.snapshot().state.canvas().width,
        original_width as u32
    );
    assert_ne!(std::fs::read(&native).unwrap(), initial_file);
    window.close();
    until("closed", || app.windows().is_empty());
    app.quit();
    std::fs::remove_file(native).unwrap();
}
