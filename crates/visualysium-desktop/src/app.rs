use adw::prelude::*;
use gtk::{gio, glib};

pub const APPLICATION_ID: &str = "io.github.visualysium.Visualysium";
pub const STYLE_RESOURCE: &str = "/io/github/visualysium/Visualysium/style.css";

pub(crate) const THEME_CLASSES: [&str; 4] =
    ["theme-dark", "theme-gray", "theme-light", "theme-system"];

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
        "#141618", "#1B1D20", "#24272B", "#2C3035", "#F2F4F6", "#BCC4CD", "#454C55", "#7D8793",
        "#30445E", "#F2F4F6", "#94BFFF", "#A9CAFF", "#94BFFF", "#141618", "#FFAEAA", "#A6DAB8",
    ],
    [
        "#2B2C2E", "#333537", "#3C3E40", "#46484B", "#F4F4F4", "#D0D2D4", "#626568", "#A1A5AB",
        "#46566B", "#F4F4F4", "#B1D0FF", "#B1D0FF", "#B1D0FF", "#20262D", "#FFBDBA", "#B6E6C5",
    ],
    [
        "#DCE0E4", "#EBEEF1", "#F4F6F8", "#FFFFFF", "#20262D", "#515D69", "#C9D0D8", "#727D89",
        "#DCE9FA", "#20262D", "#174F94", "#174F94", "#174F94", "#FFFFFF", "#9D2929", "#226344",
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

fn system_contrast(
    colors: &mut [&'static str; 21],
    dark: bool,
    native: impl Fn(&str) -> Option<gtk::gdk::RGBA>,
) {
    let custom = CUSTOM_PALETTES[if dark { 0 } else { 2 }];
    let resolve = |value: &str| match value.strip_prefix('@') {
        Some(name) => native(name),
        None => gtk::gdk::RGBA::parse(value).ok(),
    };
    let passes = |ink, fill, threshold| {
        resolve(ink)
            .zip(resolve(fill))
            .is_some_and(|(ink, fill)| fill.alpha() == 1. && contrast_ratio(ink, fill) >= threshold)
    };
    for (fill, ink, fallback_ink) in [(0, 16, 4), (2, 17, 4), (3, 4, 4), (8, 9, 9), (12, 13, 13)] {
        if !passes(colors[ink], colors[fill], 4.5) {
            colors[ink] = custom[fallback_ink];
            if !passes(colors[ink], colors[fill], 4.5) {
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
    let mut colors = [
        "@view_bg_color",
        "@window_bg_color",
        "@headerbar_bg_color",
        "@window_bg_color",
        "@window_fg_color",
        "@window_fg_color",
        "@borders",
        "@window_fg_color",
        "@accent_bg_color",
        "@accent_fg_color",
        "@accent_color",
        "@accent_color",
        "@accent_bg_color",
        "@accent_fg_color",
        "@error_color",
        "@success_color",
        "@view_fg_color",
        "@headerbar_fg_color",
        "@accent_fg_color",
        "@accent_fg_color",
        "rgba(0, 0, 0, .24)",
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
        refresh_palette(0);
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
            assert!(css.contains("@define-color v_card @window_bg_color;"));
        }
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
}
