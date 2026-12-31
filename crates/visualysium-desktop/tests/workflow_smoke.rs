//! Developer-owned workflow navigation; compile here, execute on Lead's private display.
use adw::prelude::*;
use gtk::{gdk, gio, glib};
use std::time::{Duration, Instant};
use visualysium_desktop::{canvas::Canvas, worker};

fn descendants(widget: &gtk::Widget) -> Vec<gtk::Widget> {
    let mut all = vec![widget.clone()];
    let mut child = widget.first_child();
    while let Some(w) = child {
        all.extend(descendants(&w));
        child = w.next_sibling();
    }
    all
}
fn until(name: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let c = glib::MainContext::default();
        while c.pending() {
            c.iteration(false);
        }
        if ready() {
            return;
        }
        assert!(Instant::now() < deadline, "{name} timed out");
        std::thread::sleep(Duration::from_millis(5));
    }
}
fn named(root: &impl IsA<gtk::Widget>, name: &str) -> gtk::Widget {
    descendants(root.as_ref())
        .into_iter()
        .find(|w| w.widget_name() == name)
        .unwrap_or_else(|| panic!("missing {name}"))
}
fn text(root: &impl IsA<gtk::Widget>) -> String {
    descendants(root.as_ref())
        .iter()
        .filter_map(|w| w.downcast_ref::<gtk::Label>())
        .map(|l| l.text().to_string())
        .collect::<Vec<_>>()
        .join("\n")
}
fn activate(window: &adw::ApplicationWindow, id: &str) {
    let a = window.lookup_action(id).unwrap();
    assert!(a.is_enabled(), "{id} disabled");
    a.activate(None);
}
fn utility(title: &str) -> adw::Window {
    gtk::Window::list_toplevels()
        .into_iter()
        .filter_map(|w| w.downcast::<adw::Window>().ok())
        .find(|w| w.title().as_deref() == Some(title))
        .unwrap_or_else(|| panic!("missing utility {title}"))
}
fn button(root: &impl IsA<gtk::Widget>, label: &str) -> gtk::Button {
    descendants(root.as_ref())
        .into_iter()
        .filter_map(|w| w.downcast::<gtk::Button>().ok())
        .find(|b| b.label().as_deref() == Some(label))
        .unwrap_or_else(|| panic!("missing button {label}"))
}
fn emit_key(window: &impl IsA<gtk::Widget>, key: gdk::Key, mods: gdk::ModifierType) {
    let controllers = window.as_ref().observe_controllers();
    let keys = (0..controllers.n_items())
        .filter_map(|i| {
            controllers
                .item(i)
                .and_downcast::<gtk::EventControllerKey>()
        })
        .next()
        .expect("native key controller");
    let _: bool = keys.emit_by_name("key-pressed", &[&key, &0u32, &mods]);
}

#[test]
#[ignore = "run separately on the owned private GTK display"]
fn native_replacement_retains_new_edits_and_honors_save_decisions() {
    assert_eq!(
        std::env::var("VISUALYSIUM_PRIVATE_DISPLAY").as_deref(),
        Ok("1")
    );
    adw::init().unwrap();
    let fixture =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/images/ramp16.tiff");
    let cancel = visualysium_core::CancelToken::default();
    let worker::Opened::Editable(source) = worker::open(&fixture, &cancel).unwrap() else {
        panic!("editable fixture");
    };
    let path = std::env::temp_dir().join(format!("vlys-t105-source-{}.vlys", std::process::id()));
    visualysium_formats::save_native(
        &source.document.capture_project().unwrap(),
        &path,
        &visualysium_formats::SaveOptions::default(),
        &cancel,
    )
    .unwrap();
    let app = visualysium_desktop::application();
    app.register(None::<&gio::Cancellable>).unwrap();
    let window = visualysium_desktop::create_window(&app);
    window.present();
    let open = |path: &std::path::Path| {
        gtk::prelude::WidgetExt::activate_action(
            &window,
            "win.open-file",
            Some(&gio::File::for_path(path).uri().to_variant()),
        )
        .unwrap();
    };
    let respond = |response: &str| {
        let dialog = gtk::Window::list_toplevels()
            .into_iter()
            .filter_map(|widget| widget.downcast::<adw::MessageDialog>().ok())
            .find(|dialog| dialog.is_visible() && dialog.widget_name() == "replacement-prompt")
            .expect("dirty source must prompt");
        dialog.response(response);
    };
    let status = named(&window, "document-status")
        .downcast::<gtk::Label>()
        .unwrap();
    let canvas = named(&window, "editor-canvas")
        .downcast::<Canvas>()
        .unwrap();
    let image_settled =
        || canvas.texture().is_some() && !status.text().contains("Opening photograph");
    let undo_enabled = || window.lookup_action("undo").unwrap().is_enabled();
    open(&path);
    until("clean source", || {
        image_settled()
            && status.text().contains('×')
            && status.tooltip_text().as_deref() == Some("Project saved")
    });
    activate(&window, "edit-image");
    assert!(!undo_enabled());

    open(&fixture);
    activate(&window, "add-adjustment");
    until("stale authorization rejected", || {
        image_settled() && text(&window).contains("The current image changed while opening")
    });
    assert!(status.text().contains("Unsaved"));
    assert!(undo_enabled());

    open(&fixture);
    respond("save");
    until("Save receipt permits replacement", || {
        image_settled()
            && status.text().contains('×')
            && status.tooltip_text().as_deref() == Some("Unedited")
            && text(&window).contains("ramp16.tiff")
    });
    let worker::Opened::Editable(saved) = worker::open(&path, &cancel).unwrap() else {
        panic!("saved source readback");
    };
    assert!(saved
        .document
        .capture_project()
        .unwrap()
        .history()
        .next()
        .is_some());

    activate(&window, "edit-image");
    until("import prepared for editing", || {
        image_settled() && window.lookup_action("add-adjustment").unwrap().is_enabled()
    });
    activate(&window, "add-adjustment");
    until("modified import", || {
        image_settled() && status.text().ends_with("Unsaved") && undo_enabled()
    });
    open(&path);
    respond("save");
    let chooser = || {
        gtk::Window::list_toplevels()
            .into_iter()
            .filter_map(|widget| widget.downcast::<gtk::Window>().ok())
            .find(|widget| {
                widget.is_visible()
                    && widget.title().as_deref() == Some("Save native Visualysium project")
            })
    };
    until("Save As opened for import", || chooser().is_some());
    chooser().unwrap().close();
    until("Save As cancelled", || chooser().is_none());
    assert!(text(&window).contains("ramp16.tiff") && status.text().contains("Unsaved"));
    assert!(undo_enabled());
    open(&path);
    respond("discard");
    until("replacement can be retried after Save As cancel", || {
        image_settled()
            && status.text().contains('×')
            && status.tooltip_text().as_deref() == Some("Project saved")
    });
    window.close();
    app.quit();
    std::fs::remove_file(path).unwrap();
}

#[test]
fn native_workflow_forms_are_reachable_truthful_and_preserve_saved_document() {
    assert_eq!(
        std::env::var("VISUALYSIUM_PRIVATE_DISPLAY").as_deref(),
        Ok("1"),
        "Run with the existing owned native_session.py wrapper"
    );
    adw::init().unwrap();
    let fixture =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/images/ramp16.tiff");
    let cancel = visualysium_core::CancelToken::default();
    let worker::Opened::Editable(source) = worker::open(&fixture, &cancel).unwrap() else {
        panic!("editable fixture");
    };
    let path = std::env::temp_dir().join(format!("vlys-t026-workflow-{}.vlys", std::process::id()));
    visualysium_formats::save_native(
        &source.document.capture_project().unwrap(),
        &path,
        &visualysium_formats::SaveOptions::default(),
        &cancel,
    )
    .unwrap();
    let original = std::fs::read(&path).unwrap();
    let app = visualysium_desktop::application();
    app.register(None::<&gio::Cancellable>).unwrap();
    let window = visualysium_desktop::create_window(&app);
    window.present();
    let file = gio::File::for_path(&path);
    gtk::prelude::WidgetExt::activate_action(
        &window,
        "win.open-file",
        Some(&file.uri().to_variant()),
    )
    .unwrap();
    let status = named(&window, "document-status")
        .downcast::<gtk::Label>()
        .unwrap();
    let canvas = named(&window, "editor-canvas")
        .downcast::<Canvas>()
        .unwrap();
    until("clean native preview", || {
        canvas.texture().is_some()
            && status.text().contains('×')
            && status.tooltip_text().as_deref() == Some("Project saved")
    });
    let state = status.tooltip_text().unwrap();
    assert_eq!(state, "Project saved");
    for (id, title, expected) in [
        ("history", "History / Named Snapshots", "no named snapshots"),
        ("presets", "Presets", "No preset store"),
        ("batch", "Batch queue", "No inputs selected"),
        ("export", "Export photograph", "Editor preview"),
        (
            "preferences",
            "Preferences",
            "Your theme is saved across launches.",
        ),
        ("shortcuts", "Shortcuts", "Changes apply until you quit."),
        ("recovery", "Recovery", "Recovery hasn’t been checked yet."),
        (
            "about",
            "About Visualysium",
            "A desktop editor for photographs",
        ),
        ("help", "Keyboard shortcuts and help", "Native text"),
    ] {
        activate(&window, id);
        let d = utility(title);
        until(title, || d.is_mapped());
        assert!(text(&d).contains(expected), "{title}: {}", text(&d));
        if id == "about" {
            let diagnostics = descendants(d.upcast_ref())
                .into_iter()
                .filter_map(|widget| widget.downcast::<gtk::Expander>().ok())
                .find(|expander| expander.label().as_deref() == Some("Diagnostics"))
                .unwrap();
            assert!(!diagnostics.is_expanded());
            let details = diagnostics.child().unwrap();
            assert!(!details.is_mapped());
            diagnostics.set_expanded(true);
            until("diagnostics disclosure", || details.is_mapped());
            assert!(text(&details).contains("Runtime registrations"));
        }
        assert!(descendants(d.upcast_ref())
            .iter()
            .any(|w| w.is::<gtk::ScrolledWindow>()));
        assert_eq!(status.tooltip_text().as_ref(), Some(&state));
        assert!(status.text().contains('×'));
        assert!(!window.lookup_action("undo").unwrap().is_enabled());
        assert_eq!(std::fs::read(&path).unwrap(), original);
        emit_key(&d, gdk::Key::Escape, gdk::ModifierType::empty());
        until("Escape closes utility", || !d.is_visible());
    }
    activate(&window, "preferences");
    let prefs = utility("Preferences");
    let category = named(&prefs, "preferences-category")
        .downcast::<gtk::DropDown>()
        .unwrap();
    let theme = named(&prefs, "preferences-theme")
        .downcast::<gtk::DropDown>()
        .unwrap();
    prefs.set_default_size(640, 540);
    until("compact appearance by default", || {
        category.is_mapped() && theme.is_mapped()
    });
    assert_eq!(category.selected(), 0);
    let categories = category.model().and_downcast::<gtk::StringList>().unwrap();
    assert_eq!(categories.n_items(), 4);
    for (index, name) in ["Appearance", "Shortcuts", "Recovery", "Performance"]
        .into_iter()
        .enumerate()
    {
        assert_eq!(categories.string(index as u32).as_deref(), Some(name));
    }
    category.set_selected(1);
    assert!(button(&prefs, "Open shortcut editor…").is_mapped());
    category.set_selected(2);
    assert!(button(&prefs, "Inspect recovery…").is_mapped());
    category.set_selected(3);
    assert!(named(&prefs, "preferences-ui-renderer").is_mapped());
    assert!(named(&prefs, "preferences-edit-acceleration").is_mapped());
    category.set_selected(0);
    assert_eq!(theme.selected(), 3);
    for (at, scheme, class) in [
        (0, adw::ColorScheme::ForceDark, "theme-dark"),
        (2, adw::ColorScheme::ForceLight, "theme-light"),
        (1, adw::ColorScheme::ForceDark, "theme-gray"),
        (3, adw::ColorScheme::Default, "theme-system"),
    ] {
        theme.set_selected(at);
        assert_eq!(adw::StyleManager::default().color_scheme(), scheme);
        assert!(window.content().unwrap().has_css_class(class));
    }
    prefs.close();
    activate(&window, "shortcuts");
    let shortcuts = utility("Shortcuts");
    let search = descendants(shortcuts.upcast_ref())
        .into_iter()
        .find_map(|w| w.downcast::<gtk::SearchEntry>().ok())
        .unwrap();
    search.set_text("Export");
    until("shortcut filter", || {
        !text(&shortcuts).contains("Default: Ctrl+N")
    });
    button(&shortcuts, "Record / Edit…").emit_clicked();
    let capture = gtk::Window::list_toplevels()
        .into_iter()
        .find_map(|w| w.downcast::<adw::MessageDialog>().ok())
        .unwrap();
    emit_key(&capture, gdk::Key::n, gdk::ModifierType::CONTROL_MASK);
    let conflict = gtk::Window::list_toplevels()
        .into_iter()
        .filter_map(|w| w.downcast::<adw::MessageDialog>().ok())
        .find(|w| w.heading().as_deref() == Some("Shortcut conflict"))
        .expect("native conflict");
    assert!(conflict.body().contains("New document"));
    conflict.response("cancel");
    assert!(!text(&shortcuts).contains("Custom"));
    button(&shortcuts, "Clear").emit_clicked();
    assert!(text(&shortcuts).contains("Current: Unbound · Custom"));
    button(&shortcuts, "Reset action").emit_clicked();
    assert!(!text(&shortcuts).contains("Custom"));
    shortcuts.close();
    activate(&window, "export");
    let export = utility("Export photograph");
    let folder = named(&export, "export-folder")
        .downcast::<gtk::Entry>()
        .unwrap();
    folder.set_text("");
    for spin in descendants(export.upcast_ref())
        .iter()
        .filter(|w| visualysium_desktop::workspace::is_stepper(*w))
    {
        if spin.is_sensitive() {
            let cur = visualysium_desktop::workspace::stepper_value(spin).unwrap();
            visualysium_desktop::workspace::set_stepper_value(spin, cur + 1.);
        }
    }
    assert_eq!(status.tooltip_text().as_ref(), Some(&state));
    until("empty destination blocks export", || {
        !button(&export, "Export").is_sensitive()
    });
    export.close();
    // Exercise actual Browser selections and local remove/clear without a job.
    let folder = gio::File::for_path(fixture.parent().unwrap());
    gtk::prelude::WidgetExt::activate_action(
        &window,
        "win.open-file",
        Some(&folder.uri().to_variant()),
    )
    .unwrap();
    let grid = named(&window, "browser-grid")
        .downcast::<gtk::GridView>()
        .unwrap();
    until("folder inputs", || {
        grid.model().is_some_and(|m| m.n_items() > 0)
            && named(&window, "browser-breadcrumbs").is_mapped()
    });
    grid.model().unwrap().select_item(0, true);
    activate(&window, "batch");
    let batch = utility("Batch queue");
    let inputs = named(&batch, "batch-inputs")
        .downcast::<gtk::ListBox>()
        .unwrap();
    assert!(inputs.row_at_index(0).is_some());
    inputs.select_row(inputs.row_at_index(0).as_ref());
    button(&batch, "Remove selected").emit_clicked();
    let batch = utility("Batch queue");
    assert!(text(&batch).contains("No inputs selected"));
    batch.close();
    activate(&window, "editor");
    assert_eq!(status.tooltip_text().as_ref(), Some(&state));
    assert_eq!(std::fs::read(&path).unwrap(), original);
    // Real edits and history navigation prove Cancel retains the redo branch.
    activate(&window, "editor");
    let mode_toggle = named(&window, "workspace-back")
        .downcast::<gtk::Button>()
        .unwrap();
    assert_eq!(mode_toggle.action_name().as_deref(), Some("win.browser"));
    assert!(!window.lookup_action("undo").unwrap().is_enabled());
    activate(&window, "add-adjustment");
    assert_eq!(mode_toggle.action_name().as_deref(), Some("win.viewer"));
    assert!(window.lookup_action("undo").unwrap().is_enabled());
    named(&window, "image-undo")
        .downcast::<gtk::Button>()
        .unwrap()
        .emit_clicked();
    assert!(window.lookup_action("redo").unwrap().is_enabled());
    activate(&window, "add-adjustment");
    let branch = gtk::Window::list_toplevels()
        .into_iter()
        .filter_map(|w| w.downcast::<adw::MessageDialog>().ok())
        .find(|w| w.widget_name() == "redo-branch-prompt")
        .unwrap();
    branch.response("cancel");
    assert!(window.lookup_action("redo").unwrap().is_enabled());
    assert_eq!(std::fs::read(&path).unwrap(), original);
    // Cancel retained the real branch: redo restores its Exposure adjustment.
    named(&window, "image-redo")
        .downcast::<gtk::Button>()
        .unwrap()
        .emit_clicked();
    activate(&window, "save");
    until("save retained redo content", || {
        status.text().ends_with("Saved")
    });
    let worker::Opened::Editable(retained) = worker::open(&path, &cancel).unwrap() else {
        panic!("native redo readback");
    };
    assert!(retained.operations().unwrap().iter().any(|op| matches!(
        op.kind,
        visualysium_core::ops::OperationKind::Exposure { .. }
    )));
    let saved_history = retained.document.capture_project().unwrap();
    assert!(saved_history.history().len() > 0);
    assert_eq!(saved_history.cursor(), saved_history.history().len());
    activate(&window, "undo");
    // Branch to a different committed operation so readback can distinguish it.
    let pre_branch_file = std::fs::read(&path).unwrap();
    activate(&window, "photography");
    let host = named(&window, "photo-section-curves")
        .downcast::<gtk::Expander>()
        .unwrap();
    host.set_expanded(true);
    until("direct Curves mapped", || {
        named(&host, "curve-canvas").is_mapped()
    });
    let points = descendants(host.upcast_ref())
        .into_iter()
        .filter_map(|widget| widget.downcast::<gtk::Expander>().ok())
        .find(|expander| expander.label().as_deref() == Some("Points"))
        .unwrap();
    points.set_expanded(true);
    let output = descendants(host.upcast_ref())
        .into_iter()
        .filter(visualysium_desktop::workspace::is_stepper)
        .find(|w| {
            w.tooltip_text().as_deref()
                == Some("New point output · no interpolation is performed by the UI")
        })
        .unwrap();
    visualysium_desktop::workspace::set_stepper_value(&output, 0.75);
    button(&host, "Add Point").emit_clicked();
    let branch = gtk::Window::list_toplevels()
        .into_iter()
        .filter_map(|w| w.downcast::<adw::MessageDialog>().ok())
        .find(|w| w.widget_name() == "redo-branch-prompt")
        .unwrap();
    branch.response("continue");
    assert!(!window.lookup_action("redo").unwrap().is_enabled());
    assert_eq!(std::fs::read(&path).unwrap(), pre_branch_file);
    activate(&window, "save");
    until("save replacement branch", || {
        status.text().ends_with("Saved")
    });
    let worker::Opened::Editable(replacement) = worker::open(&path, &cancel).unwrap() else {
        panic!("native replacement readback");
    };
    let operations = replacement.operations().unwrap();
    assert!(operations.iter().any(|op| {
        if let visualysium_core::ops::OperationKind::Curves { scopes } = &op.kind {
            scopes[0][0].nodes.contains(&[0.5, 0.75])
        } else {
            false
        }
    }));
    assert!(!operations.iter().any(|op| matches!(
        op.kind,
        visualysium_core::ops::OperationKind::Exposure { .. }
    )));
    window.close();
    until("owned dirty close", || {
        for w in gtk::Window::list_toplevels() {
            if let Ok(d) = w.downcast::<adw::MessageDialog>() {
                d.response("discard");
            }
        }
        app.windows().is_empty()
    });
    app.quit();
    std::fs::remove_file(path).unwrap();
}
