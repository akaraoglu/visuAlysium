use adw::prelude::*;
use gtk::{gio, glib};
use std::time::{Duration, Instant};

fn find_widget(root: &gtk::Widget, name: &str) -> Option<gtk::Widget> {
    if root.widget_name() == name {
        return Some(root.clone());
    }
    let mut child = root.first_child();
    while let Some(widget) = child {
        if let Some(found) = find_widget(&widget, name) {
            return Some(found);
        }
        child = widget.next_sibling();
    }
    None
}

#[test]
#[allow(deprecated)]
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
    assert_eq!(
        glib::prgname().as_deref(),
        Some(visualysium_desktop::app::APPLICATION_ID)
    );
    assert_eq!(
        window.icon_name().as_deref(),
        Some(visualysium_desktop::app::APPLICATION_ID)
    );
    assert!(window.content().is_some());
    assert!(find_widget(window.upcast_ref(), "welcome-logo").is_some());
    assert!(find_widget(window.upcast_ref(), "workspace-brand-icon").is_some());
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
    window.lookup_action("preferences").unwrap().activate(None);
    let preferences = gtk::Window::list_toplevels()
        .into_iter()
        .filter_map(|widget| widget.downcast::<adw::Window>().ok())
        .find(|utility| utility.widget_name() == "workflow-preferences")
        .unwrap();
    assert_eq!(
        preferences.icon_name().as_deref(),
        Some(visualysium_desktop::app::APPLICATION_ID)
    );
    let root = window.content().unwrap();
    let utility = preferences.content().unwrap();
    let theme = find_widget(&utility, "preferences-theme")
        .unwrap()
        .downcast::<gtk::DropDown>()
        .unwrap();
    let themes = ["theme-dark", "theme-gray", "theme-light", "theme-system"];
    assert!(root.has_css_class("theme-system"));
    for (index, color) in [(0, "#1B1D20"), (1, "#333537"), (2, "#EBEEF1"), (3, "")] {
        theme.set_selected(index as u32);
        for widget in [&root, &utility] {
            for (marker, class) in themes.iter().enumerate() {
                assert_eq!(widget.has_css_class(class), marker == index);
            }
            let css = widget.style_context();
            let legacy_high_contrast = std::env::var("GTK_THEME").ok().is_some_and(|theme| {
                matches!(
                    theme.split(':').next(),
                    Some("HighContrast" | "HighContrastInverse")
                )
            });
            let expected = if color.is_empty()
                || legacy_high_contrast
                || adw::StyleManager::default().is_high_contrast()
            {
                css.lookup_color("window_bg_color").unwrap()
            } else {
                gtk::gdk::RGBA::parse(color).unwrap()
            };
            assert_eq!(
                css.lookup_color("v_window"),
                Some(expected),
                "{}",
                themes[index]
            );
        }
    }
    preferences.close();
    window.close();
    while context.pending() {
        context.iteration(false);
    }
    assert!(application.windows().is_empty(), "window released on close");
    application.quit();
}
