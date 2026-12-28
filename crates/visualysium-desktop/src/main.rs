#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use adw::prelude::*;

fn main() -> gtk::glib::ExitCode {
    gtk::glib::set_prgname(Some(visualysium_desktop::app::APPLICATION_ID));
    gtk::glib::set_application_name("Visualysium");
    // Report native startup failure through the process exit status.
    // Registration probes do not imply image decode or GPU execution.
    if let Err(error) = visualysium_formats::native_capabilities() {
        eprintln!("Native initialization failed: {error}");
        return gtk::glib::ExitCode::FAILURE;
    }
    visualysium_desktop::application().run()
}
