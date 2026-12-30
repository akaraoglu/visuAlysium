use crate::{
    preferences::{Preferences, CURRENT, LAUNCH_ACCELERATION},
    worker::Predecode,
};
use adw::prelude::*;
use gtk::{gdk, gio, glib};

pub const APPLICATION_ID: &str = "io.github.visualysium.Visualysium";
pub const STYLE_RESOURCE: &str = "/io/github/visualysium/Visualysium/style.css";
pub const ICON_THEME_RESOURCE_PATH: &str = "/io/github/visualysium/Visualysium/icons";
pub const APP_ICON_RESOURCE: &str =
    "/io/github/visualysium/Visualysium/icons/512x512/apps/io.github.visualysium.Visualysium.png";
pub const WELCOME_LOGO_DARK_RESOURCE: &str =
    "/io/github/visualysium/Visualysium/brand/main_logo_black.png";
pub const WELCOME_LOGO_SLATE_RESOURCE: &str =
    "/io/github/visualysium/Visualysium/brand/main_logo.png";

pub(crate) const THEME_CLASSES: [&str; 4] =
    ["theme-dark", "theme-gray", "theme-light", "theme-system"];
pub(crate) const SMALL_APP_ICON_RESOURCE: &str =
    "/io/github/visualysium/Visualysium/icons/32x32/apps/io.github.visualysium.Visualysium.png";
const WINDOW_ICON_SIZES: [i32; 5] = [32, 48, 64, 128, 256];

fn window_icon_resource(size: i32) -> String {
    format!("{ICON_THEME_RESOURCE_PATH}/{size}x{size}/apps/{APPLICATION_ID}.png")
}

thread_local! {
    static WINDOW_ICONS: Vec<gtk::gdk::Texture> = WINDOW_ICON_SIZES
        .map(|size| gtk::gdk::Texture::from_resource(&window_icon_resource(size)))
        .into();
}

const ROLES: [&str; 21] = [
    "stage",
    "window",
    "dock",
    "card",
    "ink",
    "quiet",
    "line",
    "edge",
    "selected",
    "selected_ink",
    "rule",
    "focus",
    "primary",
    "primary_ink",
    "danger",
    "success",
    "stage_ink",
    "dock_ink",
    "selected_rule",
    "selected_focus",
    "lift",
];

const CUSTOM_PALETTES: [[&str; 16]; 3] = [
    [
        "#141618", "#1B1D20", "#24272B", "#2C3035", "#F2F4F6", "#BCC4CD", "#454C55", "#818C98",
        "#334558", "#F2F4F6", "#97B6D1", "#B7D6F2", "#90B1CE", "#141618", "#FFAEAA", "#A6DAB8",
    ],
    [
        "#2B2C2E", "#333537", "#3C3E40", "#46484B", "#F4F4F4", "#D0D2D4", "#626568", "#A6ACB2",
        "#49596A", "#F4F4F4", "#B2C9DE", "#C7E1F6", "#AFCBE4", "#20262D", "#FFBDBA", "#B6E6C5",
    ],
    [
        "#DCE0E4", "#EBEEF1", "#F4F6F8", "#FFFFFF", "#20262D", "#515D69", "#C9D0D8", "#606D7B",
        "#DCE8F2", "#20262D", "#365E83", "#204F7B", "#345D80", "#FFFFFF", "#9D2929", "#226344",
    ],
];

thread_local! {
    static PALETTE: gtk::CssProvider = {
        let provider = gtk::CssProvider::new();
        gtk::style_context_add_provider_for_display(
            &gtk::gdk::Display::default().expect("GTK display"),
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        provider
    };
}

#[allow(deprecated)] // GTK 4.14 still exposes named theme colors through GtkStyleContext.
pub(crate) fn refresh_palette(theme: usize) {
    let style = adw::StyleManager::default();
    let legacy = legacy_high_contrast();
    style.set_color_scheme(color_scheme(theme, legacy));
    PALETTE.with(|provider| {
        let native = (theme == 3).then(|| gtk::Box::new(gtk::Orientation::Vertical, 0));
        let context = native.as_ref().map(|widget| widget.style_context());
        provider.load_from_string(&resolved_palette_css(
            theme,
            style.is_high_contrast(),
            legacy,
            style.is_dark(),
            |name| {
                context
                    .as_ref()
                    .and_then(|context| context.lookup_color(name))
            },
        ));
    });
}

#[derive(Clone, Copy)]
pub(crate) enum LegacyContrast {
    Light,
    Dark,
}

pub(crate) fn legacy_high_contrast() -> Option<LegacyContrast> {
    legacy_contrast(std::env::var("GTK_THEME").ok().as_deref())
}

fn legacy_contrast(theme: Option<&str>) -> Option<LegacyContrast> {
    match theme?.split(':').next()? {
        "HighContrast" => Some(LegacyContrast::Light),
        "HighContrastInverse" => Some(LegacyContrast::Dark),
        _ => None,
    }
}

pub(crate) fn effective_high_contrast() -> bool {
    high_contrast_override(
        adw::StyleManager::default().is_high_contrast(),
        legacy_high_contrast(),
    )
}

fn high_contrast_override(native: bool, legacy: Option<LegacyContrast>) -> bool {
    native || legacy.is_some()
}

fn color_scheme(theme: usize, legacy: Option<LegacyContrast>) -> adw::ColorScheme {
    match (legacy, theme) {
        (Some(LegacyContrast::Dark), _) => adw::ColorScheme::ForceDark,
        (Some(LegacyContrast::Light), _) | (None, 2) => adw::ColorScheme::ForceLight,
        (None, 3) => adw::ColorScheme::Default,
        (None, _) => adw::ColorScheme::ForceDark,
    }
}

fn contrast_ratio(foreground: gtk::gdk::RGBA, background: gtk::gdk::RGBA) -> f32 {
    let luminance = |rgb: [f32; 3]| {
        rgb.into_iter()
            .zip([0.2126, 0.7152, 0.0722])
            .map(|(channel, weight)| {
                let linear = if channel <= 0.04045 {
                    channel / 12.92
                } else {
                    ((channel + 0.055) / 1.055).powf(2.4)
                };
                weight * linear
            })
            .sum::<f32>()
    };
    let background = [background.red(), background.green(), background.blue()];
    let alpha = foreground.alpha();
    let foreground = [foreground.red(), foreground.green(), foreground.blue()];
    let foreground = luminance(std::array::from_fn(|i| {
        foreground[i] * alpha + background[i] * (1. - alpha)
    }));
    let background = luminance(background);
    (foreground.max(background) + 0.05) / (foreground.min(background) + 0.05)
}

fn composite_over(fg: gtk::gdk::RGBA, bg: gtk::gdk::RGBA) -> gtk::gdk::RGBA {
    let a = fg.alpha().clamp(0., 1.);
    gtk::gdk::RGBA::new(
        fg.red() * a + bg.red() * (1. - a),
        fg.green() * a + bg.green() * (1. - a),
        fg.blue() * a + bg.blue() * (1. - a),
        1.,
    )
}

fn system_contrast(
    colors: &mut [&'static str; 21],
    dark: bool,
    native: impl Fn(&str) -> Option<gtk::gdk::RGBA>,
) {
    let custom = CUSTOM_PALETTES[if dark { 0 } else { 2 }];
    let base_bg = native("window_bg_color")
        .filter(|c| c.alpha() == 1.)
        .unwrap_or_else(|| gtk::gdk::RGBA::parse(custom[1]).unwrap());
    let resolve = |value: &str| -> Option<gtk::gdk::RGBA> {
        if let Some(inner) = value
            .strip_prefix("alpha(")
            .and_then(|s| s.strip_suffix(')'))
        {
            let (color_expr, factor_str) = inner.split_once(',')?;
            let factor = factor_str.trim().parse::<f32>().ok()?.clamp(0., 1.);
            let c = match color_expr.trim().strip_prefix('@') {
                Some(name) => native(name)?,
                None => gtk::gdk::RGBA::parse(color_expr.trim()).ok()?,
            };
            return Some(gtk::gdk::RGBA::new(
                c.red(),
                c.green(),
                c.blue(),
                c.alpha() * factor,
            ));
        }
        match value.strip_prefix('@') {
            Some(name) => native(name),
            None => gtk::gdk::RGBA::parse(value).ok(),
        }
    };
    let resolve_surface = |value: &str| -> Option<gtk::gdk::RGBA> {
        let c = resolve(value)?;
        Some(if c.alpha() < 1. {
            composite_over(c, base_bg)
        } else {
            c
        })
    };
    let passes = |ink, fill, threshold| {
        resolve(ink)
            .zip(resolve_surface(fill))
            .is_some_and(|(ink, fill)| contrast_ratio(ink, fill) >= threshold)
    };
    for (fill, ink, fallback_ink, threshold) in [
        (0, 16, 4, 4.5),
        (2, 17, 4, 4.5),
        (3, 4, 4, 4.5),
        (8, 9, 9, 4.5),
        (12, 13, 13, 3.0),
    ] {
        if !passes(colors[ink], colors[fill], threshold) {
            colors[ink] = custom[fallback_ink];
            if !passes(colors[ink], colors[fill], threshold) {
                colors[fill] = custom[fill];
            }
        }
    }
    for (ink, threshold) in [(5, 4.5), (10, 3.), (11, 3.), (14, 4.5), (15, 4.5)] {
        let passes_dock = |value| {
            [2, 3]
                .into_iter()
                .all(|fill| passes(value, colors[fill], threshold))
        };
        if !passes_dock(colors[ink]) {
            colors[ink] = if passes_dock(custom[ink]) {
                custom[ink]
            } else {
                colors[4]
            };
            if ![2, 3]
                .into_iter()
                .all(|fill| passes(colors[ink], colors[fill], threshold))
            {
                // Use a complete role set when the host's surfaces cannot share one readable cue.
                colors[..custom.len()].copy_from_slice(&custom);
                colors[16..20].copy_from_slice(&["@v_ink", "@v_ink", "@v_rule", "@v_focus"]);
                return;
            }
        }
    }
    for (selected_role, cue) in [(18, 10), (19, 11)] {
        colors[selected_role] = if passes(colors[cue], colors[8], 3.) {
            colors[cue]
        } else {
            "@v_selected_ink"
        };
    }
}

#[cfg(test)]
fn palette_css(
    theme: usize,
    native_contrast: bool,
    legacy: Option<LegacyContrast>,
    dark: bool,
) -> String {
    resolved_palette_css(theme, native_contrast, legacy, dark, |_| None)
}

fn resolved_palette_css(
    theme: usize,
    native_contrast: bool,
    legacy: Option<LegacyContrast>,
    dark: bool,
    native: impl Fn(&str) -> Option<gtk::gdk::RGBA>,
) -> String {
    let card_token = if native("card_bg_color").is_some() {
        "@card_bg_color"
    } else {
        "@window_bg_color"
    };
    let mut colors = [
        "@view_bg_color",
        "@window_bg_color",
        "@headerbar_bg_color",
        card_token,
        "@window_fg_color",
        "alpha(@window_fg_color, 0.68)",
        "@borders",
        "alpha(@window_fg_color, 0.18)",
        "alpha(@accent_bg_color, 0.20)",
        "@window_fg_color",
        "@accent_color",
        "@accent_color",
        "@accent_bg_color",
        "@accent_fg_color",
        "@error_color",
        "@success_color",
        "@view_fg_color",
        "@headerbar_fg_color",
        "@accent_color",
        "@accent_color",
        "rgba(0, 0, 0, .14)",
    ];
    if high_contrast_override(native_contrast, legacy) {
        let (base, ink) = match legacy {
            Some(LegacyContrast::Dark) => ("#000000", "#FFFFFF"),
            Some(LegacyContrast::Light) => ("#FFFFFF", "#000000"),
            None if dark => ("#000000", "#FFFFFF"),
            None => ("#FFFFFF", "#000000"),
        };
        colors[..4].fill(base);
        colors[4..8].fill(ink);
        colors[8..10].copy_from_slice(&[ink, base]);
        colors[10..12].fill(ink);
        colors[12..14].copy_from_slice(&[ink, base]);
        colors[14..18].fill(ink);
        colors[18..20].fill(base);
        colors[20] = "transparent";
    } else if let Some(custom) = CUSTOM_PALETTES.get(theme) {
        colors[..custom.len()].copy_from_slice(custom);
        colors[16..20].copy_from_slice(&["@v_ink", "@v_ink", "@v_rule", "@v_focus"]);
    } else if native("window_bg_color").is_some() {
        system_contrast(&mut colors, dark, native);
    }
    ROLES
        .iter()
        .zip(colors)
        .map(|(role, color)| format!("@define-color v_{role} {color};\n"))
        .collect()
}

pub fn application() -> adw::Application {
    application_with_preferences(Preferences::load())
}

pub fn application_with_preferences(preferences: Preferences) -> adw::Application {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        glib::set_prgname(Some(APPLICATION_ID));
        glib::set_application_name("Visualysium");
    });
    let application = adw::Application::builder()
        .application_id(APPLICATION_ID)
        .flags(gio::ApplicationFlags::HANDLES_OPEN)
        .build();
    application.connect_startup(move |_| {
        CURRENT.set(preferences);
        LAUNCH_ACCELERATION.set(preferences.edit_acceleration);
        gio::resources_register_include!("visualysium.gresource")
            .expect("compiled application resources");
        let display = gtk::gdk::Display::default().expect("GTK display");
        gtk::IconTheme::for_display(&display).add_resource_path(ICON_THEME_RESOURCE_PATH);
        gtk::Window::set_default_icon_name(APPLICATION_ID);
        let css = gtk::CssProvider::new();
        css.load_from_resource(STYLE_RESOURCE);
        gtk::style_context_add_provider_for_display(
            &display,
            &css,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        refresh_palette(preferences.theme as usize);
    });
    application.connect_open(|app, files, _| {
        let is_workspace = |window: &gtk::Window| {
            window
                .downcast_ref::<adw::ApplicationWindow>()
                .is_some_and(|window| window.lookup_action("open-file").is_some())
        };
        let mut files = files.iter();
        let window = app
            .active_window()
            .filter(is_workspace)
            .or_else(|| app.windows().into_iter().find(is_workspace))
            .unwrap_or_else(|| {
                let predecode = files
                    .clone()
                    .next()
                    .and_then(gio::File::path)
                    .filter(|path| path.is_file())
                    .and_then(|path| Predecode::start(path, initial_fit_edge()));
                let cold_open = predecode.is_some();
                let window = crate::workspace::create_window_with_predecode(app, predecode);
                if cold_open {
                    let file = files.next().expect("pre-decode target");
                    window
                        .lookup_action("open-file")
                        .expect("workspace open action")
                        .activate(Some(&file.uri().to_variant()));
                }
                window.upcast()
            });
        window.present();
        for file in files {
            let _ = gtk::prelude::WidgetExt::activate_action(
                &window,
                "win.open-file",
                Some(&file.uri().to_variant()),
            );
        }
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

fn initial_fit_edge() -> u32 {
    // Match the exact edge requested by the workspace before window allocation,
    // including HiDPI scale factor inherited from the default display.
    let scale = gdk::Display::default()
        .and_then(|display| display.monitors().item(0))
        .and_downcast::<gdk::Monitor>()
        .map_or(1, |monitor| monitor.scale_factor());
    crate::workspace::initial_view_fit_edge(scale)
}

pub(crate) fn apply_window_identity(window: &impl IsA<gtk::Window>) {
    let window = window.as_ref();
    window.set_icon_name(Some(APPLICATION_ID));
    window.connect_realize(|window| {
        let window = window.downgrade();
        glib::idle_add_local_once(move || {
            if let Some(toplevel) = window
                .upgrade()
                .filter(|window| window.is_realized())
                .and_then(|window| window.surface())
                .and_downcast::<gdk::Toplevel>()
            {
                WINDOW_ICONS.with(|textures| toplevel.set_icon_list(textures));
            }
        });
    });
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

#[cfg(test)]
mod tests {
    #[test]
    fn effective_contrast_accepts_both_legacy_themes_and_native_mode() {
        assert!(high_contrast_override(
            false,
            legacy_contrast(Some("HighContrastInverse"))
        ));
        assert!(high_contrast_override(
            false,
            legacy_contrast(Some("HighContrast:dark"))
        ));
        assert!(high_contrast_override(
            true,
            legacy_contrast(Some("Adwaita"))
        ));
        assert!(!high_contrast_override(
            false,
            legacy_contrast(Some("Adwaita:dark"))
        ));
        assert!(!high_contrast_override(false, None));
    }

    use super::*;

    #[test]
    fn palette_roles_follow_theme_and_high_contrast_takes_precedence() {
        let high_contrast = palette_css(0, true, None, true);
        for (theme, stage) in ["#141618", "#2B2C2E", "#DCE0E4", "@view_bg_color"]
            .into_iter()
            .enumerate()
        {
            let css = palette_css(theme, false, None, true);
            assert!(css.contains(&format!("@define-color v_stage {stage};")));
            assert_eq!(css.lines().count(), ROLES.len());
            assert_eq!(palette_css(theme, true, None, true), high_contrast);
        }
        assert!(high_contrast.contains("@define-color v_line #FFFFFF;"));
        assert!(high_contrast.contains("@define-color v_lift transparent;"));
        assert!(high_contrast.contains("@define-color v_stage #000000;"));
    }

    #[test]
    fn system_palette_repairs_low_contrast_pairs_in_both_polarities() {
        for (dark, fill, fallback) in [(true, "#252525", 0), (false, "#EEEEEE", 2)] {
            let fill = gtk::gdk::RGBA::parse(fill).unwrap();
            let css = resolved_palette_css(3, false, None, dark, |_| Some(fill));
            let custom = CUSTOM_PALETTES[fallback];
            for (role, expected) in [
                ("ink", custom[4]),
                ("dock_ink", custom[4]),
                ("stage_ink", custom[4]),
                ("rule", custom[10]),
                ("danger", custom[14]),
                ("selected_ink", custom[9]),
            ] {
                assert!(
                    css.contains(&format!("@define-color v_{role} {expected};")),
                    "{css}"
                );
            }
            assert!(css.contains("@define-color v_card @card_bg_color;"));
        }
    }

    #[test]
    fn system_palette_preserves_native_adwaita_light_and_dark_tokens() {
        let parse = |s: &str| gtk::gdk::RGBA::parse(s).ok();
        // Realistic Adwaita Light native colors
        let light_css = resolved_palette_css(3, false, None, false, |name| match name {
            "window_bg_color" => parse("#fafafa"),
            "window_fg_color" => parse("#242424"),
            "view_bg_color" => parse("#ffffff"),
            "view_fg_color" => parse("#242424"),
            "headerbar_bg_color" => parse("#ffffff"),
            "headerbar_fg_color" => parse("#242424"),
            "card_bg_color" => parse("#ffffff"),
            "accent_bg_color" => parse("#3584e4"),
            "accent_fg_color" => parse("#ffffff"),
            "accent_color" => parse("#1c71d8"),
            "error_color" => parse("#c01c28"),
            "success_color" => parse("#1b8553"),
            "borders" => parse("rgba(0, 0, 0, 0.12)"),
            _ => None,
        });
        assert!(light_css.contains("@define-color v_window @window_bg_color;"));
        assert!(light_css.contains("@define-color v_card @card_bg_color;"));
        assert!(light_css.contains("@define-color v_selected alpha(@accent_bg_color, 0.20);"));
        assert!(light_css.contains("@define-color v_primary @accent_bg_color;"));
        assert!(light_css.contains("@define-color v_dock @headerbar_bg_color;"));

        // Realistic Adwaita Dark native colors (translucent card_bg_color!)
        let dark_css = resolved_palette_css(3, false, None, true, |name| match name {
            "window_bg_color" => parse("#242424"),
            "window_fg_color" => parse("#ffffff"),
            "view_bg_color" => parse("#1e1e1e"),
            "view_fg_color" => parse("#ffffff"),
            "headerbar_bg_color" => parse("#303030"),
            "headerbar_fg_color" => parse("#ffffff"),
            "card_bg_color" => parse("rgba(255, 255, 255, 0.08)"),
            "accent_bg_color" => parse("#3584e4"),
            "accent_fg_color" => parse("#ffffff"),
            "accent_color" => parse("#78aeed"),
            "error_color" => parse("#ff7b63"),
            "success_color" => parse("#8ff0a4"),
            "borders" => parse("rgba(255, 255, 255, 0.15)"),
            _ => None,
        });
        assert!(dark_css.contains("@define-color v_window @window_bg_color;"));
        assert!(dark_css.contains("@define-color v_card @card_bg_color;"));
        assert!(dark_css.contains("@define-color v_selected alpha(@accent_bg_color, 0.20);"));
        assert!(dark_css.contains("@define-color v_dock @headerbar_bg_color;"));
    }

    #[test]
    fn legacy_contrast_pins_scheme_and_chrome_pair_across_preferences() {
        for (name, scheme, dock, ink) in [
            (
                "HighContrastInverse",
                adw::ColorScheme::ForceDark,
                "#000000",
                "#FFFFFF",
            ),
            (
                "HighContrast",
                adw::ColorScheme::ForceLight,
                "#FFFFFF",
                "#000000",
            ),
        ] {
            let legacy = legacy_contrast(Some(name));
            for theme in 0..THEME_CLASSES.len() {
                assert_eq!(color_scheme(theme, legacy), scheme);
                let css = palette_css(theme, false, legacy, true);
                assert!(css.contains(&format!("@define-color v_dock {dock};")));
                assert!(css.contains(&format!("@define-color v_dock_ink {ink};")));
                assert!(css.contains(&format!("@define-color v_selected {ink};")));
                assert!(css.contains(&format!("@define-color v_selected_ink {dock};")));
                assert!(css.contains(&format!("@define-color v_primary {ink};")));
                assert!(css.contains(&format!("@define-color v_primary_ink {dock};")));
                assert!(css.contains(&format!("@define-color v_window {dock};")));
                assert_eq!(palette_css(theme, true, legacy, false), css);
            }
        }
        for (dark, background, foreground) in
            [(true, "#000000", "#FFFFFF"), (false, "#FFFFFF", "#000000")]
        {
            let css = palette_css(3, true, None, dark);
            for role in ["stage", "dock", "card", "selected_ink", "selected_rule"] {
                assert!(css.contains(&format!("@define-color v_{role} {background};")));
            }
            for role in [
                "ink", "quiet", "line", "edge", "rule", "focus", "selected", "danger",
            ] {
                assert!(css.contains(&format!("@define-color v_{role} {foreground};")));
            }
        }
        assert_eq!(color_scheme(0, None), adw::ColorScheme::ForceDark);
        assert_eq!(color_scheme(2, None), adw::ColorScheme::ForceLight);
        assert_eq!(color_scheme(3, None), adw::ColorScheme::Default);
        assert_eq!(
            color_scheme(0, legacy_contrast(Some("HighContrast:dark"))),
            adw::ColorScheme::ForceLight
        );
    }

    #[test]
    #[ignore = "requires an isolated display and XDG configuration directory"]
    fn native_performance_dialog_reports_active_renderer_and_persists_choices() {
        adw::init().unwrap();
        let app = application();
        app.register(None::<&gio::Cancellable>).unwrap();
        app.activate();
        let window = app
            .active_window()
            .unwrap()
            .downcast::<adw::ApplicationWindow>()
            .unwrap();
        let root = window.content().unwrap();
        assert!(root.has_css_class("theme-dark"));
        window.lookup_action("preferences").unwrap().activate(None);
        let dialog = gtk::Window::list_toplevels()
            .into_iter()
            .find(|window| window.widget_name() == "workflow-preferences")
            .unwrap();

        fn widget(root: &gtk::Widget, name: &str) -> Option<gtk::Widget> {
            if root.widget_name() == name {
                return Some(root.clone());
            }
            let mut child = root.first_child();
            while let Some(w) = child {
                if let Some(found) = widget(&w, name) {
                    return Some(found);
                }
                child = w.next_sibling();
            }
            None
        }

        let category = widget(dialog.upcast_ref(), "preferences-category")
            .unwrap()
            .downcast::<gtk::DropDown>()
            .unwrap();
        category.set_selected(3);
        let renderer = widget(dialog.upcast_ref(), "preferences-ui-renderer")
            .unwrap()
            .downcast::<gtk::DropDown>()
            .unwrap();
        let renderer_status = widget(dialog.upcast_ref(), "preferences-ui-renderer-status")
            .unwrap()
            .downcast::<gtk::Label>()
            .unwrap();
        let acceleration = widget(dialog.upcast_ref(), "preferences-edit-acceleration")
            .unwrap()
            .downcast::<gtk::DropDown>()
            .unwrap();
        let edit_status = widget(dialog.upcast_ref(), "preferences-edit-backend-status")
            .unwrap()
            .downcast::<gtk::Label>()
            .unwrap();
        assert_eq!((renderer.selected(), acceleration.selected()), (0, 0));
        renderer.set_selected(3);
        acceleration.set_selected(2);
        let context = glib::MainContext::default();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while renderer_status.text().is_empty() && std::time::Instant::now() < deadline {
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(
            renderer_status.text(),
            "Requested: Vulkan (Hardware) · Active: Cairo (CPU)"
        );
        assert_eq!(edit_status.text(), "Idle");

        category.set_selected(0);
        let theme = widget(dialog.upcast_ref(), "preferences-theme")
            .unwrap()
            .downcast::<gtk::DropDown>()
            .unwrap();
        theme.set_selected(1);
        assert!(root.has_css_class("theme-gray"));
        assert_eq!(
            Preferences::load(),
            Preferences {
                theme: crate::preferences::Theme::Gray,
                ui_renderer: crate::preferences::UiRenderer::Vulkan,
                edit_acceleration: crate::preferences::EditAcceleration::Cpu,
            }
        );
        dialog.downcast::<gtk::Window>().unwrap().close();
        window.close();
    }

    #[test]
    fn bundled_brand_and_icon_resources_resolve_as_pngs() {
        static INIT: std::sync::Once = std::sync::Once::new();
        INIT.call_once(|| {
            gio::resources_register_include!("visualysium.gresource")
                .expect("compiled application resources");
        });
        for size in WINDOW_ICON_SIZES.into_iter().chain([512]) {
            let path = window_icon_resource(size);
            let pixbuf = gtk::gdk_pixbuf::Pixbuf::from_resource(&path)
                .unwrap_or_else(|err| panic!("missing bundled resource {path}: {err}"));
            assert_eq!((pixbuf.width(), pixbuf.height()), (size, size));
        }
        assert_eq!(window_icon_resource(32), SMALL_APP_ICON_RESOURCE);
        assert_eq!(window_icon_resource(512), APP_ICON_RESOURCE);
        for path in [
            APP_ICON_RESOURCE,
            WELCOME_LOGO_DARK_RESOURCE,
            WELCOME_LOGO_SLATE_RESOURCE,
        ] {
            let bytes = gio::resources_lookup_data(path, gio::ResourceLookupFlags::NONE)
                .unwrap_or_else(|err| panic!("missing bundled resource {path}: {err}"));
            assert!(
                bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
                "resource {path} is not a PNG"
            );
        }
    }
}
