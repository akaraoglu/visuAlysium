use adw::prelude::*;
use gtk::{gio, glib};

pub const APPLICATION_ID: &str = "io.github.visualysium.Visualysium";
pub const STYLE_RESOURCE: &str = "/io/github/visualysium/Visualysium/style.css";

pub fn application() -> adw::Application {
    let application = adw::Application::builder()
        .application_id(APPLICATION_ID)
        .flags(gio::ApplicationFlags::HANDLES_OPEN)
        .build();
    application.connect_startup(|_| {
        gio::resources_register_include!("visualysium.gresource")
            .expect("compiled application resources");
        let display = gtk::gdk::Display::default().expect("GTK display");
        let css = gtk::CssProvider::new();
        css.load_from_resource(STYLE_RESOURCE);
        gtk::style_context_add_provider_for_display(
            &display,
            &css,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        adw::StyleManager::default().set_color_scheme(adw::ColorScheme::PreferDark);
    });
    application.connect_open(|app, files, _| {
        let window = app
            .active_window()
            .unwrap_or_else(|| create_window(app).upcast());
        for file in files {
            let _ = gtk::prelude::WidgetExt::activate_action(
                &window,
                "win.open-file",
                Some(&file.uri().to_variant()),
            );
        }
        window.present();
    });
    application.connect_activate(|app| {
        if let Some(window) = app.active_window() {
            window.present();
        } else {
            create_window(app).present();
        }
    });
    application
}

pub fn create_window(application: &adw::Application) -> adw::ApplicationWindow {
    crate::workspace::create_window(application)
}

/// Versions linked by GTK at runtime, useful to the native smoke test.
pub fn gtk_runtime_version() -> (u32, u32, u32) {
    (
        gtk::major_version(),
        gtk::minor_version(),
        gtk::micro_version(),
    )
}

pub fn resource_bytes() -> Result<glib::Bytes, glib::Error> {
    gio::resources_lookup_data(STYLE_RESOURCE, gio::ResourceLookupFlags::NONE)
}
