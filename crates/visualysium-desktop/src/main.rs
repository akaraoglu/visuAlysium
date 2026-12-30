#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use adw::prelude::*;

fn main() -> gtk::glib::ExitCode {
    let preferences = visualysium_desktop::preferences::Preferences::load();
    let inherited = std::env::var_os("GSK_RENDERER");
    if inherited.as_ref().is_none_or(|value| value.is_empty()) {
        // This runs before GTK or any worker threads start.
        match preferences.ui_renderer.startup_renderer(None) {
            Some(renderer) => {
                std::env::set_var("GSK_RENDERER", &renderer);
                if renderer == "cairo" {
                    // Prevent GDK from probing EGL/GLX/Vulkan on display open
                    // when the user chose the freeze-proof CPU UI renderer.
                    // wgpu in visualysium-gpu uses libvulkan directly and is unaffected.
                    if (gtk::major_version(), gtk::minor_version()) >= (4, 16) {
                        if std::env::var_os("GDK_DISABLE").is_none_or(|value| value.is_empty()) {
                            std::env::set_var("GDK_DISABLE", "gl,vulkan");
                        }
                    } else if std::env::var_os("GDK_DEBUG").is_none_or(|value| value.is_empty()) {
                        std::env::set_var("GDK_DEBUG", "gl-disable:vulkan-disable");
                    }
                }
            }
            None if inherited.is_some() => std::env::remove_var("GSK_RENDERER"),
            None => {}
        }
    }
    visualysium_desktop::app::application_with_preferences(preferences).run()
}
