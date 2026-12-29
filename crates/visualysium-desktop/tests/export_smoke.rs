//! Real native screen/queue journey. Execute only on the owned host display.
use adw::prelude::*;
use gtk::{gio, glib};
use std::{
    fs,
    path::Path,
    time::{Duration, Instant},
};
use visualysium_core::*;
use visualysium_desktop::{canvas::Canvas, worker};
use visualysium_formats::{self as formats, *};

fn descendants(widget: &gtk::Widget) -> Vec<gtk::Widget> {
    let mut all = vec![widget.clone()];
    let mut child = widget.first_child();
    while let Some(w) = child {
        all.extend(descendants(&w));
        child = w.next_sibling();
    }
    all
}
fn named<T: IsA<gtk::Widget> + glib::object::Cast>(root: &impl IsA<gtk::Widget>, name: &str) -> T {
    descendants(root.as_ref())
        .into_iter()
        .find(|w| w.widget_name() == name)
        .unwrap_or_else(|| panic!("missing {name}"))
        .downcast::<T>()
        .expect("widget type")
}
fn until(name: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let context = glib::MainContext::default();
        while context.pending() {
            context.iteration(false);
        }
        if ready() {
            return;
        }
        assert!(Instant::now() < deadline, "{name} timed out");
        std::thread::sleep(Duration::from_millis(5));
    }
}
fn activate(window: &adw::ApplicationWindow, id: &str) {
    let action = window.lookup_action(id).unwrap();
    assert!(action.is_enabled(), "{id} disabled");
    action.activate(None);
}
fn dialog() -> adw::Window {
    gtk::Window::list_toplevels()
        .into_iter()
        .filter_map(|w| w.downcast::<adw::Window>().ok())
        .find(|w| w.title().as_deref() == Some("Export photograph"))
        .unwrap()
}
fn receipt(dialog: &adw::Window) -> gtk::Label {
    let details: gtk::Expander = named(dialog, "export-details");
    assert!(!details.is_expanded());
    until("export receipt mapped", || {
        descendants(dialog.upcast_ref())
            .iter()
            .any(|w| w.widget_name() == "export-receipt" && w.is_mapped())
    });
    named(dialog, "export-receipt")
}
fn assert_height_contract(dialog: &adw::Window) {
    for widget in descendants(dialog.upcast_ref())
        .into_iter()
        .filter(|w| w.is_mapped() && w.is::<gtk::Box>())
    {
        let width = widget.measure(gtk::Orientation::Horizontal, -1).0;
        let minimum = widget.measure(gtk::Orientation::Vertical, -1).0;
        let wide_minimum = widget.measure(gtk::Orientation::Vertical, 1_048_576).0;
        assert!(
            minimum >= wide_minimum,
            "{} minimum height {minimum} (minimum width {width}) is below \
             height {wide_minimum} at unlimited width; children={:?}",
            widget.widget_name(),
            descendants(&widget)
                .iter()
                .filter_map(|w| w.downcast_ref::<gtk::Label>())
                .map(|l| l.text())
                .collect::<Vec<_>>()
        );
    }
}
fn supported(
    dialog: &adw::Window,
    directory: &Path,
    filename: &str,
    format: u32,
    depth: u32,
    alpha: u32,
) {
    named::<gtk::Entry>(dialog, "export-folder").set_text(directory.to_str().unwrap());
    named::<gtk::Entry>(dialog, "export-filename").set_text(filename);
    named::<gtk::DropDown>(dialog, "export-format").set_selected(format);
    named::<gtk::DropDown>(dialog, "export-depth").set_selected(depth);
    named::<gtk::DropDown>(dialog, "export-alpha").set_selected(alpha);
    named::<gtk::CheckButton>(dialog, "export-matte-confirm").set_active(true);
}
fn pixels(path: &Path) -> Vec<f32> {
    let store = MemoryBlobStore::default();
    let image = formats::import(
        &mut fs::File::open(path).unwrap(),
        &ImportOptions {
            limits: ResourceLimits::default(),
            profile_policy: ProfilePolicy::HonorEmbedded,
            raw: raw::RawSettings::default(),
            metadata: metadata::MetadataPolicy::Keep,
            strict_nonfinite: true,
        },
        &store,
        &CancelToken::default(),
    )
    .unwrap();
    assert!(image.provenance.detail.contains("embedded ICC"));
    image
        .sources
        .assemble(
            image.initial.source(),
            &ResourceLimits::default(),
            &CancelToken::default(),
        )
        .unwrap()
        .pixels()
        .to_vec()
}

#[test]
fn real_export_controls_queue_common_files_and_keep_receipt_after_source_close() {
    assert_eq!(
        std::env::var("VISUALYSIUM_PRIVATE_DISPLAY").as_deref(),
        Ok("1"),
        "Use the owned native_session.py host wrapper"
    );
    adw::init().unwrap();
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../visualysium-formats/tests/data/common-raster/rgb16.tiff");
    let worker::Opened::Editable(source) = worker::open(&fixture, &CancelToken::default()).unwrap()
    else {
        panic!("editable fixture")
    };
    let directory = std::env::temp_dir().join(format!("vlys-t028-native-{}", std::process::id()));
    fs::create_dir(&directory).unwrap();
    let native = directory.join("baseline.vlys");
    save_native(
        &source.document.capture_project().unwrap(),
        &native,
        &SaveOptions::default(),
        &CancelToken::default(),
    )
    .unwrap();
    let baseline = fs::read(&native).unwrap();
    let app = visualysium_desktop::application();
    app.register(None::<&gio::Cancellable>).unwrap();
    let window = visualysium_desktop::create_window(&app);
    window.present();
    let status: gtk::Label = named(&window, "document-status");
    let canvas: Canvas = named(&window, "editor-canvas");
    let original = fs::read(&fixture).unwrap();
    let photo = gio::File::for_path(&fixture);
    gtk::prelude::WidgetExt::activate_action(
        &window,
        "win.open-file",
        Some(&photo.uri().to_variant()),
    )
    .unwrap();
    until("clean TIFF viewer", || {
        canvas.texture().is_some()
            && status.text().contains('×')
            && status.text().ends_with('%')
            && status.tooltip_text().as_deref() == Some("Unedited")
    });
    assert!(!window.lookup_action("undo").unwrap().is_enabled());
    activate(&window, "export");
    until("viewer-originated export dialog", || {
        gtk::Window::list_toplevels().iter().any(|w| {
            w.downcast_ref::<adw::Window>().is_some_and(|dialog| {
                dialog.title().as_deref() == Some("Export photograph") && dialog.is_mapped()
            })
        })
    });
    let viewer_export = dialog();
    supported(&viewer_export, &directory, "viewer", 1, 1, 0);
    let submit = named::<gtk::Button>(&viewer_export, "export-submit");
    until("authoritative export from viewer", || submit.is_sensitive());
    submit.emit_clicked();
    let viewer_receipt = receipt(&viewer_export);
    until("viewer export receipt", || {
        viewer_receipt.text().starts_with("Export complete:")
    });
    assert!(!pixels(&directory.join("viewer.png")).is_empty());
    assert_eq!(fs::read(&fixture).unwrap(), original);
    viewer_export.close();
    activate(&window, "close");
    let file = gio::File::for_path(&native);
    gtk::prelude::WidgetExt::activate_action(
        &window,
        "win.open-file",
        Some(&file.uri().to_variant()),
    )
    .unwrap();
    until("saved native document", || {
        canvas.texture().is_some()
            && status.text().contains('×')
            && status.tooltip_text().as_deref() == Some("Project saved")
    });
    let saved_state = status.tooltip_text().unwrap();
    assert_eq!(saved_state, "Project saved");
    // All nine supported codec/depth/alpha cells activate real screen controls.
    for (format, depth, alpha, name, ext) in [
        (0, 0, 2, "jpeg", "jpg"),
        (1, 0, 0, "png8a", "png"),
        (1, 0, 1, "png8", "png"),
        (1, 1, 0, "png16a", "png"),
        (1, 1, 1, "png16", "png"),
        (2, 0, 0, "tiff8a", "tiff"),
        (2, 0, 1, "tiff8", "tiff"),
        (2, 1, 0, "tiff16a", "tiff"),
        (2, 1, 1, "tiff16", "tiff"),
    ] {
        activate(&window, "export");
        let d = dialog();
        until("export screen", || d.is_mapped());
        assert!(!named::<gtk::Button>(&d, "export-submit").is_sensitive());
        supported(&d, &directory, name, format, depth, alpha);
        let submit: gtk::Button = named(&d, "export-submit");
        until("validated supported options", || submit.is_sensitive());
        let output = directory.join(format!("{name}.{ext}"));
        submit.emit_clicked();
        let receipt = receipt(&d);
        until("published worker receipt", || {
            receipt.text().starts_with("Export complete:")
                && receipt.text().contains(output.to_str().unwrap())
        });
        assert_eq!(
            named::<gtk::Box>(&d, "export-columns").orientation(),
            gtk::Orientation::Vertical
        );
        assert_height_contract(&d);
        let notice = descendants(window.upcast_ref())
            .into_iter()
            .find(|w| w.has_css_class("notice-bar"))
            .expect("main notice bar");
        until("main export notice layout", || {
            notice.is_mapped()
                && notice
                    .compute_bounds(&window)
                    .is_some_and(|r| r.height() > 0.)
        });
        let minimum = notice.measure(gtk::Orientation::Vertical, -1).0;
        let wide = notice.measure(gtk::Orientation::Vertical, 1_048_576).0;
        assert!(
            minimum >= wide,
            "main notice min {minimum} must cover wide minimum {wide}"
        );
        assert!(
            notice
                .compute_bounds(&window)
                .is_some_and(|r| r.height() >= minimum as f32),
            "main notice allocation covers its native minimum"
        );
        let text = descendants(&notice)
            .into_iter()
            .find_map(|w| w.downcast::<gtk::Label>().ok())
            .unwrap()
            .text();
        assert!(text.starts_with("Export complete."));
        assert!(
            !text.contains("captured revision"),
            "detailed receipt belongs in Export"
        );
        let details: gtk::Expander = named(&d, "export-details");
        assert!(!details.is_expanded(), "receipts do not open Diagnostics");
        details.set_expanded(true);
        assert!(descendants(details.upcast_ref()).iter().any(|widget| widget
            .downcast_ref::<gtk::Label>()
            .is_some_and(|label| label.text() == "Export doesn’t save the project.")));
        assert!(!pixels(&output).is_empty());
        let bytes = fs::read(output).unwrap();
        assert!(match format {
            0 => bytes.starts_with(&[255, 216, 255]),
            1 => bytes.starts_with(b"\x89PNG"),
            _ => bytes.starts_with(b"II*\0") || bytes.starts_with(b"MM\0*"),
        });
        assert_eq!(status.tooltip_text().as_ref(), Some(&saved_state));
        assert!(status.text().contains('×'));
        assert!(!window.lookup_action("undo").unwrap().is_enabled());
        assert_eq!(fs::read(&native).unwrap(), baseline);
        d.close();
    }
    activate(&window, "export");
    let validation_dialog = dialog();
    until("compact export dialog", || validation_dialog.is_mapped());
    assert_eq!(validation_dialog.default_size(), (640, 600));
    assert_eq!(
        named::<gtk::DropDown>(&validation_dialog, "export-format")
            .model()
            .unwrap()
            .n_items(),
        10
    );
    assert_eq!(
        named::<gtk::DropDown>(&validation_dialog, "export-depth")
            .model()
            .unwrap()
            .n_items(),
        2
    );
    supported(&validation_dialog, &directory, "../invalid", 1, 1, 0);
    let submit: gtk::Button = named(&validation_dialog, "export-submit");
    let reason: gtk::Label = named(&validation_dialog, "export-validation");
    until("invalid basename blocks export", || {
        !submit.is_sensitive() && reason.text().contains("filename")
    });
    supported(&validation_dialog, &directory, "png16a", 1, 1, 0);
    let collision_bytes = fs::read(directory.join("png16a.png")).unwrap();
    until("collision uses the existing Fail policy", || {
        submit.is_sensitive()
    });
    submit.emit_clicked();
    let validation_receipt = receipt(&validation_dialog);
    until("existing destination refuses publication", || {
        validation_receipt.text().contains("failed")
    });
    assert_eq!(
        validation_receipt.text(),
        "Export failed: ‘png16a.png’ already exists or changed. Choose a new name or try again."
    );
    assert_eq!(
        fs::read(directory.join("png16a.png")).unwrap(),
        collision_bytes
    );
    let policy: gtk::DropDown = named(&validation_dialog, "export-policy");
    policy.set_selected(2);
    until("replace requires explicit choice", || {
        !submit.is_sensitive()
    });
    named::<gtk::CheckButton>(&validation_dialog, "export-replace").set_active(true);
    until("replace preparation enabled", || submit.is_sensitive());
    submit.emit_clicked();
    until("exact fingerprint confirmation", || {
        gtk::Window::list_toplevels().iter().any(|w| {
            w.downcast_ref::<adw::MessageDialog>()
                .is_some_and(|d| d.widget_name() == "export-replace-prompt")
        })
    });
    for w in gtk::Window::list_toplevels() {
        if let Some(prompt) = w.downcast_ref::<adw::MessageDialog>() {
            if prompt.widget_name() == "export-replace-prompt" {
                assert_eq!(prompt.heading().as_deref(), Some("Replace ‘png16a.png’?"));
                assert_eq!(
                    prompt.body(),
                    format!(
                        "A file with this name is already in {}. Replacing it can’t be undone.",
                        directory.display()
                    )
                );
                prompt.response("cancel");
            }
        }
    }
    until("replacement cancellation receipt", || {
        validation_receipt.text() == "Export cancelled. No file written."
    });
    assert_eq!(
        fs::read(directory.join("png16a.png")).unwrap(),
        collision_bytes
    );
    assert_eq!(status.tooltip_text().as_ref(), Some(&saved_state));
    assert_eq!(fs::read(&native).unwrap(), baseline);
    validation_dialog.close();
    activate(&window, "export");
    let d = dialog();
    until("old-state screen", || d.is_mapped());
    let _captured_receipt = receipt(&d);
    supported(&d, &directory, "captured-old", 1, 1, 0);
    let attribution = named::<gtk::Label>(&d, "export-identity")
        .text()
        .to_string();
    activate(&window, "add-adjustment");
    until("edited after capture", || status.text().contains("Unsaved"));
    let stale: gtk::Label = named(&d, "export-stale");
    until("stale capture is explicit", || {
        stale.text() == "Changes since this export was prepared."
    });
    // Refresh a second utility while the first retains its older sealed capture.
    activate(&window, "export");
    let refreshed = gtk::Window::list_toplevels()
        .into_iter()
        .filter_map(|w| w.downcast::<adw::Window>().ok())
        .find(|w| w.title().as_deref() == Some("Export photograph") && w != &d)
        .unwrap();
    let _refreshed_receipt = receipt(&refreshed);
    let prior = named::<gtk::Label>(&refreshed, "export-identity").text();
    activate(&window, "add-adjustment");
    let refresh_stale: gtk::Label = named(&refreshed, "export-stale");
    until("second capture becomes stale", || {
        refresh_stale.text() == "Changes since this export was prepared."
    });
    descendants(refreshed.upcast_ref())
        .into_iter()
        .filter_map(|w| w.downcast::<gtk::Button>().ok())
        .find(|b| b.label().as_deref() == Some("Refresh preview"))
        .unwrap()
        .emit_clicked();
    until("Refresh captures the current revision", || {
        named::<gtk::Label>(&refreshed, "export-identity").text() != prior
            && !refresh_stale.is_visible()
    });
    refreshed.close();
    assert!(window.lookup_action("undo").unwrap().is_enabled());
    let submit: gtk::Button = named(&d, "export-submit");
    until("old-state submit", || submit.is_sensitive());
    submit.emit_clicked();
    activate(&window, "close");
    for w in gtk::Window::list_toplevels() {
        if let Ok(prompt) = w.downcast::<adw::MessageDialog>() {
            prompt.response("discard");
        }
    }
    let receipt = receipt(&d);
    let output = directory.join("captured-old.png");
    until("receipt survives source removal", || {
        receipt.text().starts_with("Export complete:")
            && receipt.text().contains("captured-old.png")
    });
    assert_eq!(
        named::<gtk::Label>(&d, "export-identity").text(),
        attribution
    );
    assert!(!named::<gtk::Expander>(&d, "export-details").is_expanded());
    assert_eq!(pixels(&output), pixels(&directory.join("png16a.png")));
    assert_eq!(fs::read(&native).unwrap(), baseline);
    d.close();
    window.close();
    until("window closes", || app.windows().is_empty());
    app.quit();
    fs::remove_dir_all(directory).unwrap();
}
