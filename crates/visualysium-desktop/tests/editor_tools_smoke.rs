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
        for _ in 0..8 {
            if !context.iteration(false) {
                break;
            }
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
trait StepperEntryExt {
    fn value(&self) -> f64;
    fn set_value(&self, v: f64);
    fn update(&self);
    fn digits(&self) -> u32;
    fn adjustment(&self) -> gtk::Adjustment;
}
impl StepperEntryExt for gtk::Entry {
    fn value(&self) -> f64 {
        visualysium_desktop::workspace::stepper_value(self).unwrap()
    }
    fn set_value(&self, v: f64) {
        assert!(visualysium_desktop::workspace::set_stepper_value(self, v));
    }
    fn update(&self) {
        visualysium_desktop::workspace::stepper_update(self);
    }
    fn digits(&self) -> u32 {
        visualysium_desktop::workspace::stepper_digits(self).unwrap()
    }
    fn adjustment(&self) -> gtk::Adjustment {
        visualysium_desktop::workspace::stepper_adjustment(self).unwrap()
    }
}
fn spin(root: &impl IsA<gtk::Widget>, name: &str) -> gtk::Entry {
    named(root, name).downcast().unwrap()
}
fn mapped_photo_field(
    window: &adw::ApplicationWindow,
    family: u32,
    parameter: usize,
) -> gtk::Entry {
    let family_name = format!("photo-family-{family}");
    let name = format!("photo-value-{family}-{parameter}");
    let mut mapped = None;
    until(&format!("{name} mapped"), || {
        let Some(group) = descendants(window.upcast_ref())
            .into_iter()
            .find(|widget| widget.widget_name() == family_name)
        else {
            return false;
        };
        group
            .ancestor(gtk::Expander::static_type())
            .and_downcast::<gtk::Expander>()
            .unwrap()
            .set_expanded(true);
        for details in descendants(&group)
            .into_iter()
            .filter_map(|widget| widget.downcast::<gtk::Expander>().ok())
        {
            details.set_expanded(true);
        }
        mapped = descendants(&group)
            .into_iter()
            .find(|widget| widget.widget_name() == name && widget.is_mapped())
            .and_downcast::<gtk::Entry>();
        mapped.is_some()
    });
    mapped.unwrap()
}
fn button(root: &impl IsA<gtk::Widget>, label: &str) -> gtk::Button {
    descendants(root.as_ref())
        .into_iter()
        .filter_map(|w| w.downcast::<gtk::Button>().ok())
        .find(|b| b.label().as_deref() == Some(label))
        .unwrap()
}
fn escape(spin: &gtk::Entry) {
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
        canvas.texture().is_some()
            && status.text().contains('×')
            && status.tooltip_text().as_deref() == Some("Project saved")
    });
    let viewer_pixels = pixels(&canvas.texture().unwrap());
    let viewer_stamp = canvas.published_stamp();
    let opening_state = status.tooltip_text().unwrap();
    assert_eq!(opening_state, "Project saved");
    let rail = descendants(window.upcast_ref())
        .into_iter()
        .find(|w| w.has_css_class("tool-rail"))
        .unwrap();
    assert!(!rail.is_mapped());
    assert!(!descendants(window.upcast_ref())
        .iter()
        .any(|w| w.widget_name().starts_with("photo-value-")));
    let group = named(&rail, "edit-tool-group");
    assert!(
        descendants(&rail)
            .iter()
            .all(|w| !["edit-tool-divider", "rail-inspector"].contains(&w.widget_name().as_str())),
        "Inspector utility toggle must be removed from the left Edit rail"
    );
    let tools = descendants(&group)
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
    let view_image = named(&window, "workspace-back")
        .downcast::<gtk::Button>()
        .unwrap();
    let inspector = named(&window, "inspector-scroll");
    let enter_edit = || {
        assert!(view_image.is_mapped());
        activate(&window, "edit-image");
        until("Edit opens with the Photo Edit controls", || {
            rail.is_mapped()
                && view_image.is_mapped()
                && view_image.action_name().as_deref() == Some("win.viewer")
                && inspector.is_mapped()
                && spin(&window, "photo-value-0-0").is_mapped()
                && named(&rail, "photography").has_css_class("selected-action")
        });
        assert!(named(&rail, "navigate").is_mapped());
    };
    enter_edit();
    for id in ["histogram", "properties"] {
        assert_eq!(
            window.lookup_action(id).unwrap().state().unwrap().get(),
            Some(false)
        );
    }
    assert!(window.lookup_action("curve-visibility").is_none());
    assert_eq!(status.tooltip_text().as_ref(), Some(&opening_state));
    view_image.emit_clicked();
    until("View Image closes editing controls", || {
        !rail.is_mapped()
            && !descendants(window.upcast_ref())
                .iter()
                .any(|w| w.widget_name() == "photo-value-0-0" && w.is_mapped())
    });
    enter_edit();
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
            && canvas.texture().is_some()
            && status.text().ends_with("Saved")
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
    let target = named(&window, "photo-target");
    assert_eq!(
        target
            .first_child()
            .and_downcast::<gtk::Label>()
            .unwrap()
            .text(),
        "Photo Edit"
    );
    let reset = named(&window, "photo-reset-0")
        .downcast::<gtk::Button>()
        .unwrap();
    assert!(!reset.is_sensitive());
    for (family, parameter, value) in [
        (0, 0, 0.32123456789),
        (1, 0, 0.123456789),
        (2, 0, 1.375125),
        (3, 0, 1.375125),
        (4, 0, 1.375125),
        (5, 0, 0.125125),
        (6, 1, 0.234567891),
        (7, 1, 1.234567891),
        (9, 0, 27.125),
        (10, 0, 0.625125),
        (12, 0, 1.375125),
        (13, 0, 1.375125),
        (14, 2, 0.625125),
        (15, 5, -1.375125),
    ] {
        let field = mapped_photo_field(&window, family, parameter);
        let original = field.value();
        let scale = named(&window, &format!("photo-scale-{family}-{parameter}"))
            .downcast::<gtk::Scale>()
            .unwrap();
        let stamp = canvas.published_stamp();
        for next in [value, original, value] {
            scale.set_value(next);
            assert_eq!(field.value(), next);
            assert_eq!(canvas.published_stamp(), stamp);
            assert!(!window.lookup_action("undo").unwrap().is_enabled());
        }
        assert!(field
            .text()
            .split('.')
            .nth(1)
            .is_none_or(|fraction| fraction.len() <= 2));
        field.update();
        assert_eq!(
            field.value(),
            value,
            "display refresh preserves exact values"
        );
        escape(&field);
        assert_eq!(field.value(), original);
        assert_eq!(scale.value(), original);
        assert_eq!(canvas.published_stamp(), stamp);
    }
    let temperature = mapped_photo_field(&window, 8, 0);
    assert_eq!(temperature.digits(), 0);
    let initial_kelvin = temperature.value();
    temperature.set_text("6504");
    temperature.update();
    assert_eq!(temperature.value(), 6504.);
    escape(&temperature);
    assert_eq!(temperature.value(), initial_kelvin);
    let black = mapped_photo_field(&window, 5, 0);
    black.set_text("2");
    black.emit_by_name::<()>("activate", &[]);
    assert!(black.has_css_class("error"));
    assert_eq!(black.text(), "2");
    assert!(!window.lookup_action("undo").unwrap().is_enabled());
    escape(&black);
    assert_eq!(black.text(), "0");
    let exposure = spin(&window, "photo-value-0-0");
    assert!(exposure.grab_focus());
    exposure.set_value(1.25);
    assert!(
        !window.lookup_action("undo").unwrap().is_enabled(),
        "preview is transient"
    );
    escape(&exposure);
    assert_eq!(exposure.value(), 0.);
    assert!(!window.lookup_action("undo").unwrap().is_enabled());
    exposure.set_text("1.25");
    let first_commit_stamp = canvas.published_stamp();
    exposure.emit_by_name::<()>("activate", &[]);
    let refreshed = spin(&window, "photo-value-0-0");
    assert!(gtk::prelude::GtkWindowExt::focus(&window)
        .is_some_and(|focus| focus.is_ancestor(&refreshed)));
    canvas.grab_focus();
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
    assert!(canvas.published_stamp() > first_commit_stamp);
    let first_pixels = pixels(&canvas.texture().unwrap());
    named(&window, "image-undo")
        .downcast::<gtk::Button>()
        .unwrap()
        .emit_clicked();
    assert!(
        !gtk::Window::list_toplevels()
            .into_iter()
            .any(|window| window.widget_name() == "redo-branch-prompt"),
        "Undo must not open a redo-branch prompt when the focused field is retired"
    );
    let history = named(&window, "history-states")
        .downcast::<gtk::ListBox>()
        .unwrap();
    assert_eq!(spin(&window, "photo-value-0-0").value(), 0.);
    assert_eq!(
        history.selected_row().unwrap().index(),
        opening_cursor,
        "Undo restores the exact opening history entry"
    );
    until("focused numeric undo restores exact opening pixels", || {
        pixels(&canvas.texture().unwrap()) == opening_pixels
    });
    assert!(
        !window.lookup_action("undo").unwrap().is_enabled(),
        "retiring the focused numeric field must not commit after Undo"
    );
    named(&window, "image-redo")
        .downcast::<gtk::Button>()
        .unwrap()
        .emit_clicked();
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
    let boundary_keys = (0..controllers.n_items())
        .filter_map(|i| {
            controllers
                .item(i)
                .and_downcast::<gtk::EventControllerKey>()
        })
        .find(|keys| keys.propagation_phase() == gtk::PropagationPhase::Capture)
        .unwrap();
    let scale_key: [&dyn glib::value::ToValue; 3] =
        [&gdk::Key::Right, &114u32, &gdk::ModifierType::empty()];
    boundary_keys.emit_by_name::<bool>("key-pressed", &scale_key);
    let second_ev = f64::from(2.5432189f32);
    let stamp = canvas.published_stamp();
    for value in [1.501234567, 2.001234567, second_ev] {
        scale.set_value(value);
        assert_eq!(spin(&window, "photo-value-0-0").value(), value);
        assert_eq!(canvas.published_stamp(), stamp);
    }
    boundary_keys.emit_by_name::<()>("key-released", &scale_key);
    until("one rendered slider adjustment", || {
        canvas.published_stamp() > stamp
    });
    assert!(canvas.published_stamp() > stamp);
    assert_eq!(spin(&window, "photo-value-0-0").value(), second_ev);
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
        assert_eq!(row.height_request(), 34);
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
    let keep_invalid = || {
        assert!(!gtk::Window::list_toplevels()
            .iter()
            .any(|w| w.widget_name() == "draft-prompt" && w.is_mapped()));
        assert!(gtk::prelude::GtkWindowExt::focus(&window)
            .is_some_and(|focus| focus.is_ancestor(&exposure)));
    };
    activate(&window, "resize");
    keep_invalid();
    assert!(
        spin(&window, "photo-value-0-0").has_css_class("error"),
        "invalid input blocks switching"
    );
    activate(&window, "viewer");
    keep_invalid();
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
    assert_eq!(exposure.text(), "2.54");
    exposure.grab_focus();
    exposure.set_text("2.543");
    canvas.grab_focus();
    until(
        "invalid precision returns focus and describes the field",
        || {
            exposure.has_css_class("error")
                && gtk::prelude::GtkWindowExt::focus(&window)
                    .is_some_and(|focus| focus.is_ancestor(&exposure))
                && descendants(
                    &exposure
                        .parent()
                        .unwrap()
                        .parent()
                        .unwrap()
                        .parent()
                        .unwrap()
                        .parent()
                        .unwrap(),
                )
                .into_iter()
                .filter_map(|widget| widget.downcast::<gtk::Label>().ok())
                .any(|label| {
                    label.is_visible() && label.text().contains("at most 2 decimal places")
                })
        },
    );
    assert_eq!(exposure.value(), second_ev);
    exposure.set_text("2.54");
    escape(&exposure);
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
    activate(&window, "rotate");
    let rotate = named(&window, "panel-rotate");
    for orient_name in [
        "rotate-left-90",
        "rotate-right-90",
        "flip-horizontal",
        "flip-vertical",
    ] {
        assert!(
            named(&rotate, orient_name).is_mapped(),
            "large top orientation icon button {orient_name} must be visible"
        );
    }
    let angle = spin(&rotate, "Angle (degrees)");
    let slider = named(&rotate, "straighten-slider")
        .downcast::<gtk::Scale>()
        .unwrap();
    slider.set_value(12.5);
    assert_eq!(angle.value(), 12.5);
    assert!(button(&rotate, "Apply straighten").is_sensitive());
    angle.set_value(65.);
    assert_eq!(slider.value(), 45.);
    assert_eq!(angle.value(), 45.);
    let stamp = canvas.published_stamp();
    named(&rotate, "rotate-right-90")
        .downcast::<gtk::Button>()
        .unwrap()
        .emit_clicked();
    activate(&window, "photography");
    activate(&window, "transform");
    let affine = named(&window, "panel-transform");
    let apply = button(&affine, "Apply transform");
    assert!(!apply.is_sensitive());
    spin(&affine, "Scale x (%)").set_value(50.);
    assert!(apply.is_sensitive());
    until("quarter turn still published after tool switch", || {
        canvas.published_stamp() > stamp
            && canvas.texture().is_some_and(|texture| {
                (texture.width(), texture.height()) == (baseline.1, baseline.0)
            })
    });
    assert_ne!(pixels(&canvas.texture().unwrap()), baseline);
    assert!(apply.is_sensitive());
    button(&affine, "Reset").emit_clicked();
    assert_eq!(spin(&affine, "Scale x (%)").value(), 100.);
    assert!(!apply.is_sensitive());
    spin(&affine, "Scale x (%)").set_value(50.);
    let rotated = pixels(&canvas.texture().unwrap());
    let stamp = canvas.published_stamp();
    apply.emit_clicked();
    until("Affine transform changes the rendered pixels", || {
        canvas.published_stamp() > stamp
            && canvas
                .texture()
                .is_some_and(|texture| pixels(&texture) != rotated)
    });
    assert_eq!(canvas.published_stamp(), stamp + 1);
    activate(&window, "undo");
    activate(&window, "undo");
    until("undo restores the geometry baseline", || {
        canvas
            .texture()
            .is_some_and(|texture| pixels(&texture) == baseline)
    });
    activate(&window, "resize");
    let panel = named(&window, "panel-resize");
    let width = spin(&panel, "geometry-width");
    let original_width = width.value();
    width.set_value(original_width / 2.);
    button(&panel, "Cancel").emit_clicked();
    assert_eq!(width.value(), original_width);
    width.set_value(original_width / 2.);
    assert!(window.lookup_action("redo").unwrap().is_enabled());
    // Staging a resize value must NOT auto-commit until Apply resize is clicked.
    width.emit_by_name::<()>("activate", &[]);
    let branch_prompt_mapped = || {
        gtk::Window::list_toplevels()
            .iter()
            .any(|window| window.widget_name() == "redo-branch-prompt" && window.is_mapped())
    };
    assert!(
        !branch_prompt_mapped(),
        "staging resize must not auto-commit before clicking Apply resize"
    );
    button(&panel, "Apply resize").emit_clicked();
    gtk::Window::list_toplevels()
        .into_iter()
        .filter_map(|window| window.downcast::<adw::MessageDialog>().ok())
        .find(|dialog| dialog.widget_name() == "redo-branch-prompt" && dialog.is_mapped())
        .expect("resizing from an earlier state opens the redo-branch prompt")
        .response("continue");
    until("resize redo branch prompt closed", || {
        !branch_prompt_mapped()
    });
    assert!(!window.lookup_action("redo").unwrap().is_enabled());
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
    activate(&window, "redo");
    activate(&window, "photography");
    let history_cursor = || {
        named(&window, "history-states")
            .downcast::<gtk::ListBox>()
            .unwrap()
            .selected_row()
            .unwrap()
            .index()
    };
    for via_label in [false, true] {
        let exposure = spin(&window, "photo-value-0-0");
        let row = exposure
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        let reset = descendants(&row)
            .into_iter()
            .filter_map(|widget| widget.downcast::<gtk::Button>().ok())
            .find(|button| button.tooltip_text().as_deref() == Some("Reset values"))
            .unwrap();
        let cursor = history_cursor();
        let old_value = exposure.value();
        assert_ne!(old_value, 0.);
        if via_label {
            let label = row.first_child().and_downcast::<gtk::Label>().unwrap();
            let controllers = label.observe_controllers();
            let click = (0..controllers.n_items())
                .find_map(|index| controllers.item(index).and_downcast::<gtk::GestureClick>())
                .unwrap();
            click.emit_by_name::<()>("pressed", &[&1i32, &0f64, &0f64]);
            assert_eq!(history_cursor(), cursor);
            click.emit_by_name::<()>("pressed", &[&2i32, &0f64, &0f64]);
        } else {
            reset.emit_clicked();
        }
        assert_eq!(history_cursor(), cursor + 1);
        let neutral = spin(&window, "photo-value-0-0");
        assert_eq!(neutral.value(), 0.);
        let reset = descendants(
            &neutral
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .parent()
                .unwrap(),
        )
        .into_iter()
        .filter_map(|widget| widget.downcast::<gtk::Button>().ok())
        .find(|button| button.tooltip_text().as_deref() == Some("Reset values"))
        .unwrap();
        if reset.is_sensitive() {
            reset.emit_clicked();
        }
        assert_eq!(
            history_cursor(),
            cursor + 1,
            "no-op Reset never records history"
        );
        activate(&window, "undo");
        assert_eq!(
            spin(&window, "photo-value-0-0").value() as f32,
            old_value as f32
        );
        if !via_label {
            activate(&window, "redo");
            let exposure = spin(&window, "photo-value-0-0");
            exposure.set_value(old_value);
            exposure.emit_by_name::<()>("activate", &[]);
        }
    }
    activate(&window, "save");
    until("saved after reset checks", || {
        status.text().ends_with("Saved")
    });
    let reset_stamp = canvas.published_stamp();
    activate(&window, "redo");
    until("exposure reset redo publishes", || {
        canvas.published_stamp() > reset_stamp
    });
    for (family, parameter, value) in [
        (0, 0, 0.62),
        (1, 0, 0.12),
        (2, 0, 1.37),
        (3, 0, 1.37),
        (4, 0, 1.37),
        (5, 0, 0.12),
        (6, 0, 0.37),
        (7, 0, 0.12),
        (8, 0, 5901.),
        (9, 0, 27.12),
        (10, 0, 0.62),
        (11, 0, 0.12),
        (12, 0, 1.37),
        (13, 0, 1.37),
        (14, 2, 0.62),
        (15, 5, -0.62),
    ] {
        use visualysium_desktop::editor;
        let field = |window: &adw::ApplicationWindow| {
            if family == 11 {
                let field = spin(window, "curve-point-0-1");
                until("curve · Out field mapped", || field.is_mapped());
                field
            } else {
                mapped_photo_field(window, family, parameter)
            }
        };
        let published = |stamp| canvas.published_stamp() > stamp;
        if family == 11 {
            activate(&window, "curves");
            named(&window, "curve-points")
                .downcast::<gtk::Expander>()
                .unwrap()
                .set_expanded(true);
        }
        let before_cursor = history_cursor();
        let before = pixels(&canvas.texture().unwrap());
        let stamp = canvas.published_stamp();
        let control = field(&window);
        let baseline = control.value();
        let lower = control.adjustment().lower();
        control.set_value(lower);
        assert_eq!(control.value() as f32, lower as f32);
        escape(&control);
        assert_eq!(history_cursor(), before_cursor);
        control.set_text(&value.to_string());
        control.update();
        assert_eq!(control.value() as f32, value as f32);
        assert_eq!(canvas.published_stamp(), stamp);
        assert_eq!(history_cursor(), before_cursor);
        control.emit_by_name::<()>("activate", &[]);
        assert_eq!(history_cursor(), before_cursor + 1, "family {family}");
        until("matrix commit publishes", || published(stamp));
        let draft = pixels(&canvas.texture().unwrap());
        let stamp = canvas.published_stamp();
        activate(&window, "undo");
        until("matrix undo publishes", || published(stamp));
        assert_eq!(pixels(&canvas.texture().unwrap()), before);
        let stamp = canvas.published_stamp();
        activate(&window, "redo");
        until("matrix redo publishes", || published(stamp));
        assert_eq!(pixels(&canvas.texture().unwrap()), draft);
        activate(&window, "save");
        until("matrix saved", || status.text().ends_with("Saved"));
        let visualysium_desktop::worker::Opened::Editable(saved) =
            visualysium_desktop::worker::open(&native, &cancel).unwrap()
        else {
            panic!("matrix readback");
        };
        let (_, op) = saved.photo_operation(family, None).unwrap();
        if let visualysium_core::ops::OperationKind::Curves { scopes } = &op.kind {
            assert_eq!(scopes[0][0].nodes[0][1], value as f32);
        } else {
            assert_eq!(
                editor::parameters(&op.kind)[parameter].value,
                f64::from(value as f32)
            );
            assert_eq!(field(&window).value() as f32, value as f32);
        }
        let reset = descendants(&named(&window, &format!("photo-family-{family}")))
            .into_iter()
            .filter_map(|widget| widget.downcast::<gtk::Button>().ok())
            .find(|button| {
                matches!(
                    button.tooltip_text().as_deref(),
                    Some("Reset values" | "Reset all curves")
                )
            })
            .unwrap();
        let stamp = canvas.published_stamp();
        reset.emit_clicked();
        assert_eq!(history_cursor(), before_cursor + 2);
        until("matrix reset publishes", || published(stamp));
        assert_eq!(pixels(&canvas.texture().unwrap()), before);
        if family != 11 {
            assert_eq!(field(&window).value() as f32, baseline as f32);
        }
    }
    activate(&window, "save");
    until("matrix reset saved", || status.text().ends_with("Saved"));
    activate(&window, "curves");
    let plot = named(&window, "curve-canvas");
    until("Curves plot mapped", || plot.is_mapped());
    assert!(plot.grab_focus());
    let controllers = plot.observe_controllers();
    let keys = (0..controllers.n_items())
        .find_map(|index| {
            controllers
                .item(index)?
                .downcast::<gtk::EventControllerKey>()
                .ok()
        })
        .unwrap();
    let args: [&dyn glib::value::ToValue; 3] = [&gdk::Key::Up, &0u32, &gdk::ModifierType::empty()];
    let cursor = history_cursor();
    let stamp = canvas.published_stamp();
    assert!(keys.emit_by_name::<bool>("key-pressed", &args));
    keys.emit_by_name::<()>("key-released", &args);
    assert_eq!(history_cursor(), cursor + 1);
    assert_eq!(
        named(&window, "curve-canvas"),
        plot,
        "Key::Up must not rebuild curve-canvas"
    );
    named(&window, "curve-points")
        .downcast::<gtk::Expander>()
        .unwrap()
        .set_expanded(true);
    let mut readout = None;
    until("Curves point readout mapped", || {
        if canvas.published_stamp() <= stamp {
            return false;
        }
        let points = named(&window, "curve-points")
            .downcast::<gtk::Expander>()
            .unwrap();
        if !points.is_expanded() {
            return false;
        }
        let output = spin(&points, "curve-point-0-1");
        let summary = named(&points, "curve-point-summary-0")
            .downcast::<gtk::Label>()
            .unwrap();
        if !output.is_mapped() || !summary.is_mapped() {
            return false;
        }
        readout = Some((output, summary));
        true
    });
    assert_eq!(
        named(&window, "curve-canvas"),
        plot,
        "expanding curve-points / waiting for publish must not rebuild curve-canvas"
    );
    let (output, summary) = readout.unwrap();
    assert_eq!(output.value() as f32, 0.01);
    assert_eq!(output.text(), "0.01");
    assert_eq!(summary.text(), "Point 1 of 2 · In 0 · Out 0.01");
    output.set_text("5");
    output.update();
    assert!(output.has_css_class("error"));
    assert_eq!(output.value() as f32, 0.01);
    assert_eq!(history_cursor(), cursor + 1);
    output.set_text("0.01");
    output.update();
    assert!(!output.has_css_class("error"));
    assert_eq!(output.text(), "0.01");
    assert_eq!(summary.text(), "Point 1 of 2 · In 0 · Out 0.01");
    assert_eq!(history_cursor(), cursor + 1);
    assert_eq!(
        named(&window, "curve-canvas"),
        plot,
        "Curve edits must update in place without rebuilding the inspector"
    );
    {
        // T158: pressing and dragging on empty plot space creates and moves a knee point live before release.
        let mut settled_plot = None;
        until("curve plot allocated for empty-space knee drag", || {
            let p = named(&window, "curve-canvas");
            if !p.is_mapped() || p.width() <= 128 || p.height() <= 64 {
                return false;
            }
            settled_plot = Some(p);
            true
        });
        let live_plot = settled_plot.unwrap();
        assert_eq!(live_plot, plot);
        let controllers = live_plot.observe_controllers();
        let drag = (0..controllers.n_items())
            .find_map(|index| controllers.item(index).and_downcast::<gtk::GestureDrag>())
            .unwrap();
        let w = f64::from(live_plot.width() - 32);
        let h = f64::from(live_plot.height() - 24);
        let start_x = 24. + 0.5 * w;
        let start_y = 8. + 0.5 * h;
        let before_drag = history_cursor();
        drag.emit_by_name::<()>("drag-begin", &[&start_x, &start_y]);
        drag.emit_by_name::<()>("drag-update", &[&0.0f64, &(-0.25 * h)]);
        let live_summary = named(&window, "curve-selection-summary")
            .downcast::<gtk::Label>()
            .unwrap();
        assert!(
            live_summary.text().starts_with("Point 2 of 3"),
            "Dragging empty curve space must create and track a knee point live, got: {}",
            live_summary.text()
        );
        assert_eq!(
            history_cursor(),
            before_drag,
            "Release-to-apply must not commit while dragging a newly created knee point"
        );
        drag.emit_by_name::<()>("drag-end", &[&0.0f64, &(-0.25 * h)]);
        assert_eq!(history_cursor(), before_drag + 1);
        assert_eq!(
            named(&window, "curve-canvas"),
            plot,
            "Committing a dragged knee point must keep the curve plot intact without flashing"
        );
        let keys = (0..controllers.n_items())
            .find_map(|index| {
                controllers
                    .item(index)
                    .and_downcast::<gtk::EventControllerKey>()
            })
            .unwrap();
        assert!(keys.emit_by_name::<bool>(
            "key-pressed",
            &[&gdk::Key::Delete, &0u32, &gdk::ModifierType::empty()],
        ));
        assert_eq!(history_cursor(), before_drag + 2);
    }
    let plot_click = |button, count, x: f64, y: f64| {
        let mut settled_plot = None;
        until("current curve plot allocated", || {
            let plot = named(&window, "curve-canvas");
            let width = plot.width();
            if !plot.is_mapped() || width <= 32 || plot.height() != (width * 3 / 4).clamp(180, 210)
            {
                return false;
            }
            settled_plot = Some(plot);
            true
        });
        let plot = settled_plot.unwrap();
        let controllers = plot.observe_controllers();
        let click = (0..controllers.n_items())
            .filter_map(|index| controllers.item(index).and_downcast::<gtk::GestureClick>())
            .find(|gesture| gesture.button() == button)
            .unwrap();
        let x = 24. + x * f64::from(plot.width() - 32);
        let y = 8. + (1. - y) * f64::from(plot.height() - 24);
        click.emit_by_name::<()>("pressed", &[&count, &x, &y]);
        click.emit_by_name::<()>("released", &[&count, &x, &y]);
    };
    let inspector_scroll = inspector.clone().downcast::<gtk::ScrolledWindow>().unwrap();
    let viewport = inspector_scroll
        .child()
        .and_downcast::<gtk::Viewport>()
        .unwrap();
    let trace_pixel = || {
        let paintable = gtk::WidgetPaintable::new(gtk::Widget::NONE);
        let mut pixel = None;
        until("Curves plot snapshot ready", || {
            let plot = named(&window, "curve-canvas");
            let width = plot.width();
            let height = plot.height();
            if !plot.is_mapped() || width <= 32 || height != (width * 3 / 4).clamp(180, 210) {
                return false;
            }
            if paintable.widget().as_ref() != Some(&plot) {
                paintable.set_widget(Some(&plot));
                viewport.scroll_to(&plot, None);
                return false;
            }
            let snapshot = gtk::Snapshot::new();
            paintable.snapshot(&snapshot, f64::from(width), f64::from(height));
            let Some(node) = snapshot.to_node() else {
                return false;
            };
            let texture = window.renderer().unwrap().render_texture(
                &node,
                Some(&gtk::graphene::Rect::new(
                    0.,
                    0.,
                    width as f32,
                    height as f32,
                )),
            );
            let (_, _, data) = pixels(&texture);
            let x = (24. + 0.25 * f64::from(width - 32)).round() as usize;
            let curve = visualysium_core::ops::Curve {
                nodes: vec![[0., 0.01], [0.5, 0.8], [1., 1.]],
            };
            let y = f64::from(visualysium_core::ops::sample_curve(&curve, 0.25));
            let y = (8. + (1. - y) * f64::from(height - 24)).round() as usize;
            let offset = (y * width as usize + x) * 4;
            pixel = Some(data[offset..offset + 4].to_vec());
            true
        });
        pixel.unwrap()
    };
    let without_interior = trace_pixel();
    let cursor = history_cursor();
    for (mode, count) in [(3, 1), (1, 2), (0, 0)] {
        plot_click(1, 1i32, 0.5, 0.8);
        let summary = named(&window, "curve-point-summary-1")
            .downcast::<gtk::Label>()
            .unwrap();
        assert_eq!(summary.text(), "Point 2 of 3 · In 0.5 · Out 0.8");
        if mode == 3 {
            assert_ne!(
                trace_pixel(),
                without_interior,
                "spline draws away from the handles"
            );
        }
        if mode == 0 {
            let plot = named(&window, "curve-canvas");
            let controllers = plot.observe_controllers();
            let keys = (0..controllers.n_items())
                .find_map(|index| {
                    controllers
                        .item(index)
                        .and_downcast::<gtk::EventControllerKey>()
                })
                .unwrap();
            assert!(keys.emit_by_name::<bool>(
                "key-pressed",
                &[&gdk::Key::Delete, &0u32, &gdk::ModifierType::empty()],
            ));
        } else {
            plot_click(mode, count, 0.5, 0.8);
        }
        let summary = named(&window, "curve-point-summary-1")
            .downcast::<gtk::Label>()
            .unwrap();
        assert_eq!(summary.text(), "Point 2 of 2 · In 1 · Out 1");
    }
    assert_eq!(history_cursor(), cursor + 6);
    plot_click(1, 1i32, 0.5, 0.8);
    plot_click(1, 1i32, 0.25, 0.25);
    activate(&window, "undo");
    let branch_cursor = history_cursor();
    let curve_summary = |point| {
        named(&window, &format!("curve-point-summary-{point}"))
            .downcast::<gtk::Label>()
            .unwrap()
            .text()
    };
    let drag_over_redo = |response| {
        let mut settled_plot = None;
        until("plot allocated for diagonal drag", || {
            let plot = named(&window, "curve-canvas");
            if !plot.is_mapped() || plot.width() <= 128 || plot.height() <= 64 {
                return false;
            }
            settled_plot = Some(plot);
            true
        });
        let plot = settled_plot.unwrap();
        let controllers = plot.observe_controllers();
        let drag = (0..controllers.n_items())
            .find_map(|index| controllers.item(index).and_downcast::<gtk::GestureDrag>())
            .unwrap();
        let w = f64::from(plot.width() - 32);
        let h = f64::from(plot.height() - 24);
        let x = 24. + 0.5 * w + 12.;
        let y = 8. + (1. - f64::from(0.8_f32)) * h;
        let dx = 24. + 0.62 * w - x;
        let dy = 8. + (1. - 0.62) * h - y;
        drag.emit_by_name::<()>("drag-begin", &[&x, &y]);
        let stamp = canvas.published_stamp();
        drag.emit_by_name::<()>("drag-update", &[&dx, &dy]);
        assert_eq!(canvas.published_stamp(), stamp);
        assert_eq!(history_cursor(), branch_cursor);
        assert!(!branch_prompt_mapped());

        drag.emit_by_name::<()>("drag-end", &[&dx, &dy]);
        let branch = gtk::Window::list_toplevels()
            .into_iter()
            .filter_map(|window| window.downcast::<adw::MessageDialog>().ok())
            .find(|dialog| dialog.widget_name() == "redo-branch-prompt" && dialog.is_mapped())
            .unwrap();
        assert_eq!(history_cursor(), branch_cursor);
        assert!(!branch.has_css_class("error"));
        branch.response(response);
        until("redo branch prompt closed", || !branch_prompt_mapped());
    };
    drag_over_redo("cancel");
    assert_eq!(history_cursor(), branch_cursor);
    assert_eq!(curve_summary(1), "Point 2 of 3 · In 0.5 · Out 0.8");
    activate(&window, "redo");
    assert_eq!(curve_summary(1), "Point 2 of 4 · In 0.25 · Out 0.25");
    activate(&window, "undo");
    drag_over_redo("continue");
    assert_eq!(history_cursor(), branch_cursor + 1);
    assert_eq!(curve_summary(1), "Point 2 of 3 · In 0.62 · Out 0.62");
    assert!(!window.lookup_action("redo").unwrap().is_enabled());
    activate(&window, "save");
    until("Curves nudge saved", || status.text().ends_with("Saved"));
    let sharpen = mapped_photo_field(&window, 12, 1);
    let original_radius = sharpen.value();
    let adjustment = inspector
        .clone()
        .downcast::<gtk::ScrolledWindow>()
        .unwrap()
        .vadjustment();
    let channel = || {
        descendants(&named(&window, "photo-family-5"))
            .into_iter()
            .filter_map(|widget| widget.downcast::<gtk::DropDown>().ok())
            .find(|selector| selector.tooltip_text().as_deref() == Some("Levels channel"))
            .unwrap()
    };
    let disclosure = |name| named(&window, name).downcast::<gtk::Expander>().unwrap();
    disclosure("photo-operations").set_expanded(true);
    disclosure("photo-settings-15").set_expanded(true);
    // Enable Sharpen first so adjusting its radius records an operation.
    let amount = spin(&window, "photo-value-12-0");
    amount.set_value(0.5);
    amount.emit_by_name::<()>("activate", &[]);
    let sharpen = spin(&window, "photo-value-12-1");
    sharpen.set_value(3.);
    sharpen.emit_by_name::<()>("activate", &[]);
    assert_eq!(spin(&window, "photo-value-12-1").value(), 3.);
    let position = 450.;
    until(
        "expanded disclosures give the inspector vertical scroll",
        || adjustment.upper() - adjustment.page_size() > position + 10.,
    );
    adjustment.set_value(position);
    let check_state = |radius| {
        let started = Instant::now();
        until("disclosures, values and scroll survive a rebuild", || {
            started.elapsed() >= Duration::from_millis(75)
                && disclosure("photo-settings-12").is_expanded()
                && disclosure("photo-settings-15").is_expanded()
                && disclosure("photo-operations").is_expanded()
                && channel().selected() == 1
                && spin(&window, "photo-value-12-1").value() == radius
                && (adjustment.value() - position).abs() < 1.
        });
    };
    channel().set_selected(1);
    assert!(spin(&window, "photo-value-5-5").is_mapped());
    check_state(3.);
    activate(&window, "navigate");
    assert!(inspector.is_mapped());
    activate(&window, "photography");
    check_state(3.);
    activate(&window, "undo");
    check_state(original_radius);
    let test_redo_prompt = |response| {
        let scale = named(&window, "photo-scale-12-1")
            .downcast::<gtk::Scale>()
            .unwrap();
        scale.set_value(4.);
        let field = spin(&window, "photo-value-12-1");
        assert!(!field.has_css_class("error"));
        let notice = named(&window, "notice-bar");
        assert!(!descendants(&notice)
            .into_iter()
            .filter_map(|widget| widget.downcast::<gtk::Label>().ok())
            .any(|label| label.is_mapped() && label.text().starts_with("Value was not applied")));
        assert_eq!(scale.value(), 4.);
        assert_eq!(field.value(), 4.);
        field.emit_by_name::<()>("activate", &[]);
        let branch = gtk::Window::list_toplevels()
            .into_iter()
            .filter_map(|window| window.downcast::<adw::MessageDialog>().ok())
            .find(|dialog| dialog.widget_name() == "redo-branch-prompt")
            .unwrap();
        assert!(!branch.has_css_class("error"));
        branch.response(response);
    };
    test_redo_prompt("cancel");
    check_state(original_radius);
    activate(&window, "redo");
    check_state(3.);
    activate(&window, "undo");
    check_state(original_radius);
    test_redo_prompt("continue");
    check_state(4.);
    assert!(!window.lookup_action("redo").unwrap().is_enabled());
    activate(&window, "save");
    until("replacement slider edit saved", || {
        status.text().ends_with("Saved")
    });
    let replacement = std::env::temp_dir().join(format!("vlys-t145-{}.vlys", std::process::id()));
    std::fs::write(&replacement, initial_file).unwrap();
    activate(&window, "crop");
    let crop = named(&window, "panel-crop");
    let width = spin(&crop, "geometry-width").value();
    assert_ne!(width, spin(&crop, "geometry-height").value());
    descendants(&crop)
        .into_iter()
        .filter_map(|widget| widget.downcast::<gtk::DropDown>().ok())
        .find(|choice| choice.tooltip_text().as_deref() == Some("Aspect"))
        .unwrap()
        .set_selected(2);
    assert_eq!(spin(&crop, "geometry-width").value(), width);
    assert!(!button(&crop, "Apply crop").is_sensitive());
    let file = gio::File::for_path(&replacement);
    gtk::prelude::WidgetExt::activate_action(
        &window,
        "win.open-file",
        Some(&file.uri().to_variant()),
    )
    .unwrap();
    assert!(!gtk::Window::list_toplevels()
        .iter()
        .any(|widget| widget.widget_name() == "replacement-prompt" && widget.is_mapped()));
    let replacement_name = replacement
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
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
    until("replacement preserves Edit mode on the new project", || {
        active_title() == replacement_name
            && view_image.action_name().as_deref() == Some("win.viewer")
            && !window.lookup_action("edit-image").unwrap().is_enabled()
            && rail.is_mapped()
            && status.text().contains('×')
            && status.tooltip_text().as_deref() == Some("Project saved")
    });
    view_image.emit_clicked();
    until("Back to Viewer switches replacement into Viewer", || {
        view_image.action_name().as_deref() == Some("win.browser")
            && window.lookup_action("edit-image").unwrap().is_enabled()
            && !rail.is_mapped()
    });
    enter_edit();
    until("replacement has default inspector presentation", || {
        disclosure("photo-section-0").is_expanded()
            && !disclosure("photo-section-1").is_expanded()
            && !disclosure("photo-section-2").is_expanded()
            && !disclosure("photo-section-3").is_expanded()
            && !disclosure("photo-operations").is_expanded()
            && channel().selected() == 0
            && adjustment.value().abs() < 1.
    });
    disclosure("photo-section-2").set_expanded(true);
    disclosure("photo-section-3").set_expanded(true);
    assert!(!disclosure("photo-settings-12").is_expanded());
    assert!(!disclosure("photo-settings-15").is_expanded());
    window.close();
    until("closed", || app.windows().is_empty());
    app.quit();
    std::fs::remove_file(native).unwrap();
    std::fs::remove_file(replacement).unwrap();
}
