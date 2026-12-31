//! Developer-owned native journey. Compile here; Lead executes on its private display.
use adw::prelude::*;
use gtk::{gdk, gio, glib};
use std::{
    path::Path,
    time::{Duration, Instant},
};
use visualysium_core::*;
use visualysium_desktop::{canvas::Canvas, worker};
fn descendants(root: &gtk::Widget) -> Vec<gtk::Widget> {
    let mut all = vec![root.clone()];
    let mut child = root.first_child();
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
fn button(root: &impl IsA<gtk::Widget>, label: &str) -> gtk::Button {
    descendants(root.as_ref())
        .into_iter()
        .filter_map(|w| w.downcast::<gtk::Button>().ok())
        .find(|b| b.label().as_deref() == Some(label))
        .unwrap_or_else(|| panic!("missing {label}"))
}
fn spin(root: &impl IsA<gtk::Widget>, name: &str, value: f64) {
    let w = named(root, name);
    assert!(visualysium_desktop::workspace::set_stepper_value(&w, value));
}
fn choice(root: &impl IsA<gtk::Widget>, label: &str, value: u32) {
    descendants(root.as_ref())
        .into_iter()
        .filter_map(|w| w.downcast::<gtk::DropDown>().ok())
        .find(|d| d.tooltip_text().as_deref() == Some(label))
        .unwrap()
        .set_selected(value);
}
fn until(name: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let c = glib::MainContext::default();
        while c.pending() {
            c.iteration(false);
        }
        if ready() {
            return;
        }
        assert!(Instant::now() < deadline, "{name} timeout");
        std::thread::sleep(Duration::from_millis(5));
    }
}
fn activate(window: &adw::ApplicationWindow, id: &str) {
    let action = window.lookup_action(id).unwrap();
    assert!(action.is_enabled(), "{id} disabled");
    action.activate(None);
}
fn key(widget: &impl IsA<gtk::Widget>, key: gdk::Key, modifiers: gdk::ModifierType) {
    let controllers = widget.observe_controllers();
    let controller = (0..controllers.n_items())
        .find_map(|i| {
            controllers
                .item(i)
                .and_downcast::<gtk::EventControllerKey>()
        })
        .unwrap();
    let _: bool = controller.emit_by_name("key-pressed", &[&key, &0u32, &modifiers]);
}
fn saved(window: &adw::ApplicationWindow, path: &Path) -> Option<Vec<f32>> {
    until("Apply before save", || {
        window.lookup_action("save").unwrap().is_enabled()
    });
    activate(window, "save");
    until("native save receipt", || {
        window.lookup_action("save").unwrap().is_enabled()
    });
    let worker::Opened::Editable(s) = worker::open(path, &CancelToken::default()).unwrap() else {
        panic!("native session")
    };
    let snap = s.document.snapshot();
    let mask = snap.state.selection()?;
    let c = snap.state.canvas();
    let mut values = Vec::new();
    for y in 0..c.height {
        for x in 0..c.width {
            let tile = snap
                .sources
                .tile(
                    mask.source,
                    TileCoord {
                        x: x / 256,
                        y: y / 256,
                        mip: 0,
                    },
                    &CancelToken::default(),
                )
                .unwrap();
            values.push(tile.sample(x % 256, y % 256)[0]);
        }
    }
    Some(values)
}
fn selected(window: &adw::ApplicationWindow, panel: &gtk::Widget) {
    until("selection commit", || {
        window.lookup_action("undo").unwrap().is_enabled()
            && !named(panel, "selection-legend")
                .downcast::<gtk::Label>()
                .unwrap()
                .text()
                .contains("Preparing")
    });
}
#[test]
fn native_selection_numeric_pointer_keys_preview_and_saved_coverage() {
    assert_eq!(
        std::env::var("VISUALYSIUM_PRIVATE_DISPLAY").as_deref(),
        Ok("1"),
        "Lead must use the owned native wrapper"
    );
    adw::init().unwrap();
    let cancel = CancelToken::default();
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/images/ramp16.tiff");
    let worker::Opened::Editable(source) = worker::open(&fixture, &cancel).unwrap() else {
        panic!("fixture")
    };
    let width = source.document.snapshot().state.canvas().width as usize;
    let path = std::env::temp_dir().join(format!("vlys-t031-native-{}.vlys", std::process::id()));
    visualysium_formats::save_native(
        &source.document.capture_project().unwrap(),
        &path,
        &Default::default(),
        &cancel,
    )
    .unwrap();
    let app = visualysium_desktop::application();
    app.register(None::<&gio::Cancellable>).unwrap();
    let window = visualysium_desktop::create_window(&app);
    window.present();
    gtk::prelude::WidgetExt::activate_action(
        &window,
        "win.open-file",
        Some(&gio::File::for_path(&path).uri().to_variant()),
    )
    .unwrap();
    let canvas = named(&window, "editor-canvas")
        .downcast::<Canvas>()
        .unwrap();
    until("open editable native", || {
        canvas.texture().is_some() && window.lookup_action("save").unwrap().is_enabled()
    });
    key(&window, gdk::Key::m, gdk::ModifierType::empty());
    let marquee = named(&window, "panel-marquee");
    for (mode, expected) in [
        (0, [0., 1., 1.]),
        (1, [1., 1., 1.]),
        (2, [1., 0., 0.]),
        (3, [0., 1., 0.]),
    ] {
        choice(&marquee, "Combination", 0);
        spin(&marquee, "Selection x / seed x", 1.);
        spin(&marquee, "Selection y / seed y", 1.);
        spin(&marquee, "Selection width", 3.);
        spin(&marquee, "Selection height", 3.);
        button(&marquee, "Select shape / seed").emit_clicked();
        selected(&window, &marquee);
        choice(&marquee, "Combination", mode);
        spin(&marquee, "Selection x / seed x", 3.);
        button(&marquee, "Select shape / seed").emit_clicked();
        selected(&window, &marquee);
        let values = saved(&window, &path).unwrap();
        assert_eq!(
            [
                values[2 * width + 2],
                values[2 * width + 3],
                values[2 * width + 5]
            ],
            expected
        );
    }
    choice(&marquee, "Combination", 0);
    choice(&marquee, "Shape", 1);
    button(&marquee, "Select shape / seed").emit_clicked();
    selected(&window, &marquee);
    let ellipse = saved(&window, &path).unwrap();
    assert!(ellipse[2 * width + 4] > 0.);
    assert_eq!(ellipse[0], 0.);
    // The pointer route uses the same inverse pan/zoom/scale mapping. A synthetic
    // drag exercises the production gesture signals without desktop input injection.
    choice(&marquee, "Shape", 0);
    let controllers = canvas.observe_controllers();
    let drag = (0..controllers.n_items())
        .find_map(|i| controllers.item(i).and_downcast::<gtk::GestureDrag>())
        .unwrap();
    let x = f64::from(canvas.width()) / 2.;
    let y = f64::from(canvas.height()) / 2.;
    drag.emit_by_name::<()>("drag-begin", &[&x, &y]);
    drag.emit_by_name::<()>("drag-update", &[&30f64, &20f64]);
    let pointer_geometry = [
        "Selection x / seed x",
        "Selection y / seed y",
        "Selection width",
        "Selection height",
    ]
    .map(|name| {
        let w = named(&marquee, name);
        visualysium_desktop::workspace::stepper_value(&w).unwrap()
    });
    assert!(pointer_geometry[2] > 0. && pointer_geometry[3] > 0.);
    drag.emit_by_name::<()>("drag-end", &[&30f64, &20f64]);
    selected(&window, &marquee);
    let pointer = saved(&window, &path).unwrap();
    assert!(pointer.iter().any(|v| *v > 0.));
    for (name, value) in [
        "Selection x / seed x",
        "Selection y / seed y",
        "Selection width",
        "Selection height",
    ]
    .into_iter()
    .zip(pointer_geometry)
    {
        // Re-enter the same document geometry through the numeric controls.
        spin(&marquee, name, value);
    }
    button(&marquee, "Select shape / seed").emit_clicked();
    selected(&window, &marquee);
    assert_eq!(
        saved(&window, &path).unwrap(),
        pointer,
        "equivalent pointer and numeric geometry must save identical coverage"
    );
    key(&window, gdk::Key::l, gdk::ModifierType::empty());
    let freehand = named(&window, "panel-freehand");
    choice(&freehand, "Path", 1);
    let points_expander = descendants(&freehand)
        .into_iter()
        .filter_map(|w| w.downcast::<gtk::Expander>().ok())
        .find(|w| w.label().as_deref() == Some("Ordered selection points"))
        .unwrap();
    points_expander.set_expanded(true);
    until("ordered point Add control mapped", || {
        descendants(&freehand)
            .into_iter()
            .filter_map(|w| w.downcast::<gtk::Button>().ok())
            .find(|b| b.label().as_deref() == Some("Add point"))
            .is_some_and(|add| {
                add.is_mapped() && add.is_sensitive() && add.width() > 0 && add.height() > 0
            })
    });
    for p in [[1., 1.], [5., 1.], [5., 4.], [1., 4.]] {
        button(&freehand, "Add point").emit_clicked();
        let xs = descendants(&freehand)
            .into_iter()
            .filter(visualysium_desktop::workspace::is_stepper)
            .filter(|s| s.widget_name() == "Point x")
            .collect::<Vec<_>>();
        let ys = descendants(&freehand)
            .into_iter()
            .filter(visualysium_desktop::workspace::is_stepper)
            .filter(|s| s.widget_name() == "Point y")
            .collect::<Vec<_>>();
        visualysium_desktop::workspace::set_stepper_value(xs.last().unwrap(), p[0]);
        visualysium_desktop::workspace::set_stepper_value(ys.last().unwrap(), p[1]);
    }
    let inspector = named(&window, "inspector-scroll");
    until("populated point controls allocated", || {
        let controls = descendants(&freehand)
            .into_iter()
            .filter(|w| matches!(w.widget_name().as_str(), "Point x" | "Point y"))
            .collect::<Vec<_>>();
        controls.len() == 8
            && controls
                .iter()
                .all(|w| w.is_mapped() && w.width() > 0 && w.height() > 0)
    });
    for control in descendants(&freehand).into_iter().filter(|w| {
        w.is_mapped() && (visualysium_desktop::workspace::is_stepper(w) || w.is::<gtk::Button>())
    }) {
        let bounds = control.compute_bounds(&inspector).unwrap();
        assert!(
            bounds.x() >= -1. && bounds.x() + bounds.width() <= inspector.width() as f32 + 1.,
            "point control clipped: {} {:?}, inspector width {}",
            control.widget_name(),
            bounds,
            inspector.width()
        );
    }
    key(&canvas, gdk::Key::BackSpace, gdk::ModifierType::empty());
    button(&freehand, "Add point").emit_clicked();
    key(&canvas, gdk::Key::Return, gdk::ModifierType::empty());
    selected(&window, &freehand);
    assert!(saved(&window, &path).unwrap().iter().any(|v| *v > 0.));
    choice(&freehand, "Path", 0);
    drag.emit_by_name::<()>("drag-begin", &[&x, &y]);
    for (dx, dy) in [(30., 0.), (30., 30.), (0., 30.)] {
        drag.emit_by_name::<()>("drag-update", &[&dx, &dy]);
    }
    drag.emit_by_name::<()>("drag-end", &[&0f64, &30f64]);
    selected(&window, &freehand);
    assert!(saved(&window, &path).unwrap().iter().any(|v| *v > 0.));
    key(&window, gdk::Key::w, gdk::ModifierType::empty());
    let contiguous = named(&window, "panel-contiguous");
    spin(&contiguous, "Selection x / seed x", 0.);
    spin(&contiguous, "Selection y / seed y", 0.);
    for sampling in [0, 1] {
        choice(&contiguous, "Sample source", sampling);
        button(&contiguous, "Select shape / seed").emit_clicked();
        selected(&window, &contiguous);
        assert_eq!(saved(&window, &path).unwrap()[0], 1.);
    }
    let mut before = std::fs::read(&path).unwrap();
    for modification in 0..6 {
        choice(&contiguous, "Modify", modification);
        spin(&contiguous, "Feather σ (px)", 0.5);
        spin(&contiguous, "Grow / Shrink radius (px)", 1.);
        button(&contiguous, "Preview modification").emit_clicked();
        until("prepared preview", || {
            window
                .lookup_action("selection-apply")
                .unwrap()
                .is_enabled()
        });
        assert_eq!(
            std::fs::read(&path).unwrap(),
            before,
            "preview cannot write native content"
        );
        activate(&window, "selection-cancel");
        assert!(!window
            .lookup_action("selection-apply")
            .unwrap()
            .is_enabled());
        for widget in gtk::Window::list_toplevels() {
            if widget.widget_name() == "selection-modification-window" {
                widget.downcast::<gtk::Window>().unwrap().close();
            }
        }
        button(&contiguous, "Preview modification").emit_clicked();
        until("preview ready for Apply", || {
            window
                .lookup_action("selection-apply")
                .unwrap()
                .is_enabled()
        });
        activate(&window, "selection-apply");
        let values = saved(&window, &path);
        if modification == 4 {
            assert!(values.unwrap().iter().all(|v| *v == 1.));
        } else if modification == 5 {
            assert!(values.is_none());
        }
        for widget in gtk::Window::list_toplevels() {
            if widget.widget_name() == "selection-modification-window" {
                widget.downcast::<gtk::Window>().unwrap().close();
            }
        }
        before = std::fs::read(&path).unwrap();
    }
    button(&contiguous, "Select shape / seed").emit_clicked();
    selected(&window, &contiguous);
    choice(&contiguous, "Modify", 0);
    button(&contiguous, "Preview modification").emit_clicked();
    until("preview Apply", || {
        window
            .lookup_action("selection-apply")
            .unwrap()
            .is_enabled()
    });
    activate(&window, "selection-apply");
    let modified = saved(&window, &path).unwrap();
    assert!(modified.iter().any(|v| *v > 0. && *v < 1.));
    activate(&window, "undo");
    activate(&window, "redo");
    assert_eq!(saved(&window, &path).unwrap(), modified);
    key(&window, gdk::Key::a, gdk::ModifierType::CONTROL_MASK);
    selected(&window, &contiguous);
    assert!(saved(&window, &path).unwrap().iter().all(|v| *v == 1.));
    activate(&window, "selection-invert");
    selected(&window, &contiguous);
    assert!(saved(&window, &path).unwrap().iter().all(|v| *v == 0.));
    assert!(!window.lookup_action("selection-copy").unwrap().is_enabled());
    activate(&window, "deselect");
    selected(&window, &contiguous);
    assert!(saved(&window, &path).is_none());
    // Cancelled and stale selection work must not affect a replacement image.
    activate(&window, "contiguous");
    button(&contiguous, "Preview modification").emit_clicked();
    if window
        .lookup_action("selection-cancel")
        .unwrap()
        .is_enabled()
    {
        activate(&window, "selection-cancel");
    }
    let other = path.with_file_name(format!(
        "vlys-t031-native-other-{}.vlys",
        std::process::id()
    ));
    std::fs::copy(&path, &other).unwrap();
    button(&contiguous, "Preview modification").emit_clicked();
    until("prepared preview before guarded replacement", || {
        window
            .lookup_action("selection-apply")
            .unwrap()
            .is_enabled()
    });
    let title_stack = descendants(window.upcast_ref())
        .into_iter()
        .find_map(|widget| {
            widget
                .has_css_class("workspace-document-title")
                .then(|| widget.downcast::<gtk::Stack>().ok())
                .flatten()
        })
        .unwrap();
    let active_title = || {
        title_stack
            .visible_child()
            .and_downcast::<gtk::Label>()
            .map(|label| label.text().to_string())
            .unwrap_or_default()
    };
    let open = |source: &Path, expect_prompt: bool| {
        gtk::prelude::WidgetExt::activate_action(
            &window,
            "win.open-file",
            Some(&gio::File::for_path(source).uri().to_variant()),
        )
        .unwrap();
        if expect_prompt {
            until("selection replacement prompt", || {
                gtk::Window::list_toplevels()
                    .into_iter()
                    .any(|w| w.widget_name() == "replacement-prompt" && w.is_visible())
            });
            let dialog = gtk::Window::list_toplevels()
                .into_iter()
                .filter_map(|w| w.downcast::<adw::MessageDialog>().ok())
                .find(|w| w.widget_name() == "replacement-prompt" && w.is_visible())
                .unwrap();
            dialog.response("discard");
            dialog.close();
            until("replacement prompt closed", || !dialog.is_visible());
        }
        let filename = source.file_name().unwrap().to_string_lossy();
        until(&format!("replacement {filename} ready"), || {
            active_title().as_str() == filename
                && window.lookup_action("save").unwrap().is_enabled()
        });
    };
    open(&other, true);
    assert!(!window
        .lookup_action("selection-apply")
        .unwrap()
        .is_enabled());
    assert!(saved(&window, &other).is_none());
    open(&path, false);
    assert!(saved(&window, &path).is_none());
    std::fs::remove_file(other).unwrap();
    let unsupported_before = std::fs::read(&path).unwrap();
    assert_eq!(
        window.lookup_action("viewer").unwrap().state(),
        Some(false.to_variant()),
        "opening a replacement project from Edit keeps the editor active"
    );
    assert!(!window.lookup_action("edit-image").unwrap().is_enabled());
    assert!(
        window.lookup_action("brush").is_none(),
        "removed brush stub action must remain absent"
    );
    assert_eq!(std::fs::read(&path).unwrap(), unsupported_before);
    window.close();
    until("close", || !window.is_visible());
    std::fs::remove_file(path).unwrap();
}
