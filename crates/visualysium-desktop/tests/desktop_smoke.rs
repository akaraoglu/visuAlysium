use adw::prelude::*;
use gtk::{gio, glib};
use std::time::{Duration, Instant};

#[test]
fn initializes_resources_and_presents_native_window() {
    // Required test: a missing display is a failure, never an ignored pass.
    adw::init().expect("GTK/libadwaita must initialize on an isolated display");
    let application = visualysium_desktop::application();
    application
        .register(None::<&gio::Cancellable>)
        .expect("register native application");
    application.activate();
    let window = application
        .active_window()
        .expect("activation created window");
    let window = window
        .downcast::<adw::ApplicationWindow>()
        .expect("native AdwApplicationWindow");
    let context = glib::MainContext::default();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !window.is_mapped() && Instant::now() < deadline {
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(window.is_mapped(), "native window must be mapped");
    assert_eq!(window.title().as_deref(), Some("Visualysium"));
    assert!(window.content().is_some());
    assert_eq!(
        visualysium_desktop::app::resource_bytes()
            .expect("registered stylesheet")
            .as_ref(),
        include_bytes!("../resources/style.css"),
        "compiled resource must match the current source stylesheet"
    );
    let (major, minor, micro) = visualysium_desktop::app::gtk_runtime_version();
    assert_eq!(major, 4);
    assert!(minor >= 14);
    println!("GTK runtime {major}.{minor}.{micro}; native application window mapped");
    window.close();
    while context.pending() {
        context.iteration(false);
    }
    assert!(application.windows().is_empty(), "window released on close");
    application.quit();
}
