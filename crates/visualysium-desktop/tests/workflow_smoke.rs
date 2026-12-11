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
            && status.text().contains("Current preview")
            && status.text().ends_with("Saved")
    });
    let state = status.tooltip_text().unwrap();
    assert!(state.contains("Committed revision") && state.contains("native baseline saved"));
    for (id, title, expected) in [
        ("history", "History / Named Snapshots", "no named snapshots"),
        ("presets", "Presets", "No preset store"),
        ("batch", "Batch queue", "No inputs selected"),
        ("export", "Export photograph", "revision"),
        ("preferences", "Preferences", "Theme and layout changes"),
        ("shortcuts", "Shortcuts", "Persistence"),
        ("recovery", "Recovery", "not scanned"),
        (
            "about",
            "About / Build and capabilities",
            "Runtime registrations",
        ),
        ("help", "Editor keyboard and capabilities", "Native text"),
    ] {
        activate(&window, id);
        let d = utility(title);
        until(title, || d.is_mapped());
        assert!(text(&d).contains(expected), "{title}: {}", text(&d));
        assert!(descendants(d.upcast_ref())
            .iter()
            .any(|w| w.is::<gtk::ScrolledWindow>()));
        assert_eq!(status.tooltip_text().as_ref(), Some(&state));
        assert!(status.text().ends_with("Saved"));
        assert!(!window.lookup_action("undo").unwrap().is_enabled());
        assert_eq!(std::fs::read(&path).unwrap(), original);
        emit_key(&d, gdk::Key::Escape, gdk::ModifierType::empty());
        until("Escape closes utility", || !d.is_visible());
    }
    activate(&window, "preferences");
    let prefs = utility("Preferences");
    named(&prefs, "preferences-category")
        .downcast::<gtk::DropDown>()
        .unwrap()
        .set_selected(1);
    let theme = named(&prefs, "preferences-theme")
        .downcast::<gtk::DropDown>()
        .unwrap();
    for (at, scheme, class) in [
        (2, adw::ColorScheme::ForceLight, "theme-light"),
        (1, adw::ColorScheme::ForceDark, "theme-gray"),
        (3, adw::ColorScheme::Default, "theme-system"),
    ] {
        theme.set_selected(at);
        assert_eq!(adw::StyleManager::default().color_scheme(), scheme);
        assert!(window.content().unwrap().has_css_class(class));
    }
    theme.set_selected(0);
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
    for spin in descendants(export.upcast_ref())
        .iter()
        .filter_map(|w| w.downcast_ref::<gtk::SpinButton>())
    {
        if spin.is_sensitive() {
            spin.set_value(spin.value() + 1.);
        }
    }
    assert_eq!(status.tooltip_text().as_ref(), Some(&state));
    assert!(!button(&export, "Export").is_sensitive());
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
    activate(&window, "edit-image");
    // Real edits and history navigation prove Cancel retains the redo branch.
    activate(&window, "add-adjustment");
    activate(&window, "undo");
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
    activate(&window, "redo");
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
    button(&window, "Curves…").emit_clicked();
    let host = named(&window, "curve-instrument");
    until("direct Curves mapped", || host.is_mapped());
    let output = descendants(&host)
        .into_iter()
        .filter_map(|w| w.downcast::<gtk::SpinButton>().ok())
        .find(|w| {
            w.tooltip_text().as_deref()
                == Some("New point output · no interpolation is performed by the UI")
        })
        .unwrap();
    output.set_value(0.75);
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
