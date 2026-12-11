//! Developer UI smoke for an owned private display. No hardware probe or
//! independent integration expectation lives here.
use adw::prelude::*;
use gtk::{gio, glib};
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
    until(|| window.is_mapped());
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
    until(|| canvas.texture().is_some() && status(&window).contains("Current preview"));
    let opening = canvas.texture().unwrap();
    activate(&window, "actual");
    activate(&window, "pan-right");
    until(|| {
        let view = canvas.inspection_view();
        !view.fit && view.zoom == 1. && status(&window).contains("Current preview")
    });
    assert!(!window.lookup_action("wipe").unwrap().is_enabled());
    assert!(!window.lookup_action("undo").unwrap().is_enabled());
    activate(&window, "edit-image");
    until(|| {
        descendants(window.upcast_ref())
            .iter()
            .any(|w| w.widget_name() == "view-image" && w.is_mapped())
    });
    activate(&window, "photography");
    until(|| {
        descendants(window.upcast_ref())
            .into_iter()
            .any(|w| w.widget_name() == "photo-value-0-0" && w.is_mapped())
    });
    assert_eq!(canvas.inspection_view().zoom, 1.);
    until(|| window.lookup_action("wipe").unwrap().is_enabled());
    activate(&window, "wipe");
    let exposure = descendants(window.upcast_ref())
        .into_iter()
        .filter(|w| w.widget_name() == "photo-value-0-0" && w.is_mapped())
        .filter_map(|w| w.downcast::<gtk::SpinButton>().ok())
        .next()
        .unwrap();
    exposure.set_value(1.25);
    assert!(status(&window).contains("Unsaved"));
    exposure.emit_by_name::<()>("activate", &[]);
    until(|| status(&window).contains("Current preview"));
    assert_ne!(
        canvas.texture().unwrap(),
        opening,
        "committed Core edit must publish a fresh texture"
    );
    activate(&window, "duplicate");
    until(|| status(&window).contains("Current preview"));
    activate(&window, "undo");
    activate(&window, "redo");
    until(|| status(&window).contains("Current preview"));
    activate(&window, "fit");
    activate(&window, "search");
    let search = gtk::Window::list_toplevels()
        .into_iter()
        .filter_map(|widget| widget.downcast::<gtk::Window>().ok())
        .find(|w| w.title().as_deref() == Some("Search editor actions"))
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
    app.quit();
}
