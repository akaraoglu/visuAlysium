//! Developer allocation regression for the owned native display, at GDK_SCALE=1
//! or 2. Checks logical GTK bounds, never screenshot colour counts.
use adw::prelude::*;
use gtk::{gdk, gio, glib};
use std::{
    path::Path,
    time::{Duration, Instant},
};
use visualysium_desktop::canvas::Canvas;

fn until(description: &str, mut ready: impl FnMut() -> bool, observed: impl Fn() -> String) {
    let deadline = Instant::now() + Duration::from_secs(15);
    let context = glib::MainContext::default();
    // Require the condition to hold through allocation and sidebar animation.
    let mut stable = None;
    loop {
        while context.pending() {
            context.iteration(false);
        }
        if ready() {
            if stable.get_or_insert_with(Instant::now).elapsed() >= Duration::from_millis(300) {
                return;
            }
        } else {
            stable = None;
        }
        assert!(
            Instant::now() < deadline,
            "{description} timed out: {}",
            observed()
        );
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

fn bounds(widget: &impl IsA<gtk::Widget>, client: &gtk::Widget) -> Option<gtk::graphene::Rect> {
    // compute_bounds() describes drawing bounds, which can include CSS outside
    // the content box. Translate the content origin and use content dimensions.
    let origin = widget.compute_point(client, &gtk::graphene::Point::zero())?;
    Some(gtk::graphene::Rect::new(
        origin.x(),
        origin.y(),
        widget.width() as f32,
        widget.height() as f32,
    ))
}

fn size_client(
    window: &adw::ApplicationWindow,
    client: &gtk::Widget,
    width: i32,
    height: i32,
    observed: impl Fn() -> String,
) {
    // GTK's default size and the editor's allocated client content need not
    // include the same decoration/CSS extents. Use the measured offset once,
    // then require the exact requested client allocation, without a retry loop.
    let (default_width, default_height) = window.default_size();
    window.set_default_size(
        width + default_width - client.width(),
        height + default_height - client.height(),
    );
    until(
        &format!("client allocation {width}x{height}"),
        || client.width() == width && client.height() == height,
        observed,
    );
}

fn dock_fills_width(
    client: &gtk::Widget,
    canvas: &Canvas,
    inspector: &gtk::Widget,
    rail: &gtk::Widget,
    expected_inspector: i32,
) -> bool {
    let (Some(photo), Some(panel), Some(tools)) = (
        bounds(canvas, client),
        bounds(inspector, client),
        bounds(rail, client),
    ) else {
        return false;
    };
    canvas.is_mapped()
        && inspector.is_mapped()
        && rail.is_mapped()
        && (inspector.width() - expected_inspector).abs() <= 2
        && canvas.width() > client.width() / 2
        && (tools.width() - 56.).abs() <= 2.
        && tools.x().abs() <= 2.
        && (photo.x() - tools.x() - tools.width()).abs() <= 2.
        && (panel.x() - photo.x() - photo.width() - 6.).abs() <= 2.
        && (panel.x() + panel.width() - client.width() as f32).abs() <= 2.
}

fn photo_fills_width(client: &gtk::Widget, canvas: &Canvas, rail: &gtk::Widget) -> bool {
    let Some(photo) = bounds(canvas, client) else {
        return false;
    };
    let left = if rail.is_mapped() {
        let Some(tools) = bounds(rail, client) else {
            return false;
        };
        tools.x() + tools.width()
    } else {
        0.
    };
    canvas.is_mapped()
        && canvas.width() >= 640
        && (photo.x() - left).abs() <= 2.
        && (photo.x() + photo.width() - client.width() as f32).abs() <= 2.
}

fn fits_horizontally(widget: &impl IsA<gtk::Widget>, viewport: &gtk::Widget) -> bool {
    bounds(widget, viewport).is_some_and(|r| {
        widget.is_mapped()
            && r.width() > 0.
            && r.x() >= -1.
            && r.x() + r.width() <= viewport.width() as f32 + 1.
    })
}

fn named(root: &gtk::Widget, name: &str) -> gtk::Widget {
    descendants(root)
        .into_iter()
        .find(|widget| widget.widget_name() == name)
        .unwrap_or_else(|| panic!("missing {name}"))
}

fn check_secondary_strip(
    window: &adw::ApplicationWindow,
    bar: &gtk::Widget,
    first: &gtk::Widget,
    previous: &gtk::Widget,
    last: &gtk::Widget,
) -> bool {
    let scroll = first
        .ancestor(gtk::ScrolledWindow::static_type())
        .and_downcast::<gtk::ScrolledWindow>()
        .unwrap();
    let viewport = scroll.child().unwrap();
    let settings = scroll.parent().unwrap();
    let adjustment = scroll.hadjustment();
    let arrow = |direction| {
        named(bar, &format!("{}-scroll-{direction}", bar.widget_name()))
            .downcast::<gtk::Button>()
            .unwrap()
    };
    let (back, forward) = (arrow("back"), arrow("forward"));
    let pinned =
        (bar.widget_name() == "comparison-topbar").then(|| named(bar, "comparison-return"));
    let client = window.content().unwrap();
    let observed = || {
        format!(
            "client={} bar={} pinned={:?} settings_content={} settings_bounds={:?} viewport={} value={} upper={} page={} chevrons={:?} focus={:?}",
            client.width(),
            bar.width(),
            pinned.as_ref().and_then(|button| bounds(button, bar)).map(|rect| rect.width()),
            settings.width(),
            bounds(&settings, bar).map(|rect| rect.width()),
            viewport.width(),
            adjustment.value(),
            adjustment.upper(),
            adjustment.page_size(),
            (back.is_mapped(), forward.is_mapped()),
            gtk::prelude::GtkWindowExt::focus(window).map(|widget| widget.widget_name())
        )
    };
    let traverse = |direction, target: &gtk::Widget| {
        for _ in 0..16 {
            assert!(bar.child_focus(direction), "{direction:?}: {}", observed());
            let focused = gtk::prelude::GtkWindowExt::focus(window).expect("strip focus target");
            until(
                "Tab fully reveals the focused strip control",
                || focused.has_focus() && fits_horizontally(&focused, &viewport),
                observed,
            );
            if &focused == target {
                return;
            }
        }
        panic!(
            "{direction:?} did not reach {}: {}",
            target.widget_name(),
            observed()
        );
    };
    use gtk::DirectionType::{TabBackward, TabForward};
    let (forward_sign, to_last, to_previous) = if bar.direction() == gtk::TextDirection::Rtl {
        (-1., TabBackward, TabForward)
    } else {
        (1., TabForward, TabBackward)
    };
    let mut exercised_overflow = false;
    for width in [900, 1024, 1280, 900] {
        let had_focus = last.has_focus();
        size_client(window, &client, width, 800, observed);
        until(
            "chevrons and viewport finish reallocating after resize",
            || {
                let visible = back.is_visible();
                if forward.is_visible() != visible
                    || back.is_mapped() != visible
                    || forward.is_mapped() != visible
                {
                    return false;
                }
                let mut allocated_width = viewport.width() as f32;
                if visible {
                    let (Some(back), Some(forward)) =
                        (bounds(&back, &settings), bounds(&forward, &settings))
                    else {
                        return false;
                    };
                    allocated_width += back.width() + forward.width();
                }
                let settings_content_width = settings.width() as f32;
                (allocated_width - settings_content_width).abs() <= 1.
                    && (adjustment.page_size() - f64::from(viewport.width())).abs() <= 1.
            },
            observed,
        );
        assert!((38. ..=42.).contains(&bar.compute_bounds(&client).unwrap().height()));
        if had_focus {
            until(
                "end focus preserved and fully exposed after resize",
                || last.has_focus() && fits_horizontally(last, &viewport),
                observed,
            );
        }
        adjustment.set_value(if forward_sign > 0. {
            adjustment.lower()
        } else {
            adjustment.upper() - adjustment.page_size()
        });
        until(
            "leading endpoint fully exposed",
            || fits_horizontally(first, &viewport),
            observed,
        );
        let pinned_bounds = pinned.as_ref().map(|button| {
            assert_eq!(button.parent().as_ref(), Some(bar));
            assert!(fits_horizontally(button, bar));
            let button = bounds(button, bar).unwrap();
            let settings = bounds(&viewport, bar).unwrap();
            if forward_sign > 0. {
                assert!(button.x() + button.width() <= settings.x());
            } else {
                assert!(settings.x() + settings.width() <= button.x());
            }
            button
        });
        if !fits_horizontally(last, &viewport) {
            exercised_overflow = true;
            assert!(
                forward.is_mapped() && forward.is_sensitive(),
                "{}",
                observed()
            );
            for (arrow, endpoint, sign) in [
                (&forward, last, forward_sign),
                (&back, first, -forward_sign),
            ] {
                let mut steps = 0;
                while arrow.is_sensitive() {
                    let before = adjustment.value();
                    arrow.emit_clicked();
                    until(
                        "chevron advances",
                        || (adjustment.value() - before) * sign > 0.5,
                        observed,
                    );
                    steps += 1;
                    assert!(steps < 32, "chevron stalled: {}", observed());
                }
                assert!(fits_horizontally(endpoint, &viewport), "{}", observed());
            }
        } else {
            assert!(!back.is_mapped() && !forward.is_mapped(), "{}", observed());
            let end = bounds(last, &viewport).unwrap();
            if forward_sign > 0. {
                assert!((end.x() + end.width() - viewport.width() as f32).abs() <= 1.);
            } else {
                assert!(end.x().abs() <= 1.);
            }
        }
        assert!(previous.grab_focus(), "{}", observed());
        traverse(to_last, last);
        if let (Some(pinned), Some(before)) = (&pinned, pinned_bounds) {
            assert_eq!(bounds(pinned, bar), Some(before));
        }
        traverse(to_previous, previous);
        traverse(to_last, last);
    }
    exercised_overflow
}

fn inspector_content_fits(scroll: &gtk::ScrolledWindow) -> bool {
    let adjustment = scroll.hadjustment();
    adjustment.value().abs() <= 1.
        && adjustment.upper() <= adjustment.page_size() + 1.
        && descendants(scroll.upcast_ref())
            .iter()
            .filter(|w| {
                w.is_mapped()
                    && (w.is::<gtk::Button>()
                        || w.is::<gtk::CheckButton>()
                        || w.is::<gtk::DropDown>()
                        || w.is::<gtk::SpinButton>())
            })
            .all(|w| fits_horizontally(w, scroll.upcast_ref()))
}

fn viewer_window(app: &adw::Application) -> (adw::ApplicationWindow, Canvas, gtk::Revealer) {
    let window = visualysium_desktop::create_window(app);
    let widgets = descendants(window.upcast_ref());
    let comparison_topbar = widgets
        .iter()
        .find(|widget| widget.widget_name() == "comparison-topbar")
        .unwrap();
    let comparison_zoom = widgets
        .iter()
        .find(|widget| widget.widget_name() == "comparison-zoom-bar")
        .unwrap();
    let image_bar = widgets
        .iter()
        .find(|widget| widget.widget_name() == "image-action-bar")
        .unwrap();
    assert!(!image_bar.is_visible());
    assert!(image_bar.has_css_class("secondary-action-bar"));
    let image_controls = descendants(image_bar);
    for name in [
        "image-undo",
        "image-redo",
        "image-histogram",
        "image-properties-toggle",
        "image-guides",
        "image-inspector-toggle",
    ] {
        assert_eq!(
            image_controls
                .iter()
                .filter(|widget| widget.widget_name() == name)
                .count(),
            1,
            "{name} must appear exactly once in the image action bar",
        );
    }
    assert!(comparison_topbar.has_css_class("secondary-action-bar"));
    assert!(!comparison_topbar.is_visible());
    assert_eq!(comparison_zoom.halign(), gtk::Align::Center);
    assert!(comparison_zoom.has_css_class("comparison-hud"));
    assert!(descendants(comparison_topbar)
        .into_iter()
        .all(|widget| !widget.is::<gtk::MenuButton>()));
    for retired in [
        "comparison-add",
        "comparison-reset",
        "comparison-reset-fit",
        "comparison-align",
        "comparison-zoom-menu",
        "comparison-zoom-range",
        "instruments-menu",
        "image-curves",
        "curve-instrument",
        "instrument-dock",
        "viewer-zoom-menu",
        "viewer-zoom-range",
    ] {
        assert!(widgets.iter().all(|widget| widget.widget_name() != retired));
    }
    let canvas = widgets
        .iter()
        .find(|widget| widget.widget_name() == "editor-canvas")
        .and_then(|widget| widget.clone().downcast::<Canvas>().ok())
        .unwrap();
    let hud = widgets
        .iter()
        .find(|widget| widget.widget_name() == "zoom-hud")
        .cloned()
        .and_downcast::<gtk::Revealer>()
        .unwrap();
    window.present();
    let file = gio::File::for_path(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/images/ramp16.tiff"),
    );
    gtk::prelude::WidgetExt::activate_action(
        &window,
        "win.open-file",
        Some(&file.uri().to_variant()),
    )
    .unwrap();
    until(
        "Viewer preview",
        || canvas.texture().is_some(),
        || format!("mapped={}", canvas.is_mapped()),
    );
    assert!(image_bar.is_mapped());
    assert!(descendants(image_bar)
        .iter()
        .filter(|widget| matches!(
            widget.widget_name().as_str(),
            "image-guides" | "image-inspector-toggle"
        ))
        .all(|widget| !widget.is_mapped()));
    (window, canvas, hud)
}

fn check_edit_and_compare_secondary_strips(app: &adw::Application) {
    let original_direction = gtk::Widget::default_direction();
    if std::env::var_os("VISUALYSIUM_T112_RTL").is_some() {
        gtk::Widget::set_default_direction(gtk::TextDirection::Rtl);
    }
    let (window, _, _) = viewer_window(app);
    let root = window.upcast_ref();
    let bar = named(root, "image-action-bar");
    let first = named(root, "image-undo");
    let histogram = named(root, "image-histogram");
    let exif = named(root, "image-properties-toggle");
    let before_after = named(root, "comparison-toggle");
    let client = window.content().unwrap();
    size_client(&window, &client, 900, 800, || {
        format!("Viewer client={}x{}", client.width(), client.height())
    });
    assert!(!before_after.is_mapped());
    assert!(histogram.is::<gtk::CheckButton>());
    let undo = bounds(&first, &bar).unwrap();
    let settings = bounds(&histogram, &bar).unwrap();
    let filmstrip = named(root, "image-filmstrip-toggle");
    until(
        "compact Filmstrip settles at 32 px",
        || {
            filmstrip.has_css_class("compact-toggle")
                && bounds(&filmstrip, &bar).is_some_and(|bounds| (bounds.width() - 32.).abs() <= 1.)
        },
        || {
            format!(
                "Filmstrip width={}, classes={:?}",
                filmstrip.width(),
                filmstrip.css_classes()
            )
        },
    );
    let trailing = bounds(&filmstrip, &bar).unwrap();
    let exif_bounds = bounds(&exif, &bar).unwrap();
    assert!((trailing.width() - 32.).abs() <= 1.);
    if bar.direction() == gtk::TextDirection::Rtl {
        assert!(bar.width() as f32 - undo.x() - undo.width() <= 9.);
        assert!(undo.x() - settings.x() - settings.width() > 32.);
        assert!(trailing.x().abs() <= 9.);
        assert!(trailing.x() + trailing.width() <= exif_bounds.x() + 1.);
    } else {
        assert!(undo.x().abs() <= 9.);
        assert!(settings.x() - undo.x() - undo.width() > 32.);
        assert!(bar.width() as f32 - trailing.x() - trailing.width() <= 9.);
        assert!(exif_bounds.x() + exif_bounds.width() <= trailing.x() + 1.);
    }
    activate(&window, "edit-image");
    let inspector = named(root, "image-inspector-toggle");
    until(
        "Edit secondary strip",
        || inspector.is_mapped(),
        || "inspector action not mapped".into(),
    );
    assert!(
        before_after.is_mapped(),
        "Before / after stays out of the closed options popover"
    );
    check_secondary_strip(&window, &bar, &first, &exif, &inspector);
    exif.clone().downcast::<gtk::CheckButton>().unwrap().set_label(Some(
        "Show all embedded source metadata and photograph facts, including format, dimensions and camera settings",
    ));
    assert!(
        check_secondary_strip(&window, &bar, &first, &exif, &inspector),
        "long Edit label must exercise overflow"
    );

    activate(&window, "browser");
    activate(&window, "location");
    let location = named(root, "browser-location")
        .downcast::<gtk::Entry>()
        .unwrap();
    let folder = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/images")
        .canonicalize()
        .unwrap();
    location.set_text(folder.to_str().unwrap());
    location.emit_by_name::<()>("activate", &[]);
    let grid = named(root, "browser-grid")
        .downcast::<gtk::GridView>()
        .unwrap();
    until(
        "Compare fixtures loaded",
        || {
            location.text().as_str() == folder.to_str().unwrap()
                && grid.model().is_some_and(|model| model.n_items() >= 5)
        },
        || location.text().to_string(),
    );
    let selection = grid.model().unwrap();
    assert!(selection.select_range(2, 2, true));
    until(
        "Compare action ready",
        || {
            window
                .lookup_action("compare-selected")
                .unwrap()
                .is_enabled()
        },
        || format!("selection={:?}", selection.selection()),
    );
    activate(&window, "compare-selected");
    let direction = named(root, "comparison-overlay-right")
        .downcast::<gtk::ToggleButton>()
        .unwrap();
    until(
        "two Compare previews ready",
        || direction.is_mapped() && direction.is_sensitive(),
        || "opacity direction unavailable".into(),
    );
    let bar = named(root, "comparison-topbar");
    let first = named(root, "comparison-linked");
    assert!(first.is::<gtk::CheckButton>());
    let previous = named(root, "comparison-exif");
    let smoothing = named(root, "comparison-smoothing")
        .downcast::<gtk::CheckButton>()
        .unwrap();
    check_secondary_strip(&window, &bar, &first, &previous, smoothing.upcast_ref());
    smoothing.set_label(Some(
        "Smooth preview interpolation for all photos in this comparison",
    ));
    assert!(
        check_secondary_strip(&window, &bar, &first, &previous, smoothing.upcast_ref()),
        "long Compare label must exercise overflow"
    );
    window.close();
    gtk::Widget::set_default_direction(original_direction);
}

fn check_viewer_zoom_enter_and_idle_hud(
    window: &adw::ApplicationWindow,
    canvas: &Canvas,
    hud: &gtk::Revealer,
) {
    let widgets = descendants(hud.upcast_ref());
    let zoom = widgets
        .iter()
        .find_map(|widget| widget.downcast_ref::<gtk::SpinButton>())
        .unwrap();
    let preset = |action| {
        widgets
            .iter()
            .find_map(|widget| {
                let button = widget.downcast_ref::<gtk::Button>()?;
                (button.action_name().as_deref() == Some(action)).then_some(button)
            })
            .unwrap()
    };
    let canvas_focused =
        || gtk::prelude::GtkWindowExt::focus(window).is_some_and(|focus| focus == *canvas);
    for (action, draft, selected) in [("fit", "0", "win.fit"), ("actual", "100", "win.actual")] {
        activate(window, action);
        assert!(canvas.grab_focus());
        activate(window, "focus-next");
        until(
            "HUD revealed",
            || hud.is_child_revealed(),
            || hud.reveals_child().to_string(),
        );
        assert!(zoom.grab_focus());
        let previous = canvas.inspection_view();
        assert_eq!(previous.fit, action == "fit");
        assert!(preset(selected).has_css_class("checked-preset"));
        let formatted = zoom.text();
        zoom.set_text(draft);
        assert_eq!(zoom.text(), draft);
        zoom.emit_by_name::<()>("activate", &[]);
        assert_eq!(canvas.inspection_view(), previous);
        assert_eq!(zoom.text(), formatted);
        assert!(preset(selected).has_css_class("checked-preset"));
        assert!(canvas_focused());
    }
    activate(window, "focus-next");
    assert!(zoom.grab_focus());
    zoom.set_text("150");
    zoom.emit_by_name::<()>("activate", &[]);
    assert_eq!(canvas.inspection_view().zoom, 1.5);
    assert!(!canvas.inspection_view().fit);
    assert!(canvas_focused());
    assert!(hud.reveals_child());
    until(
        "unfocused, unhovered Viewer HUD hides after idle timeout",
        || !hud.reveals_child() && !hud.is_child_revealed(),
        || {
            format!(
                "canvas focus={}, HUD revealed={}",
                canvas_focused(),
                hud.is_child_revealed()
            )
        },
    );
    activate(window, "fit");
    activate(window, "focus-next");
    assert!(canvas.grab_focus());
}

fn check_viewer_fullscreen_edge_exit_restores_focus(app: &adw::Application) {
    let (window, canvas, hud) = viewer_window(app);
    until(
        "window manager activates the Viewer",
        || window.is_active(),
        || {
            format!(
                "mapped={}, active={}",
                window.is_mapped(),
                window.is_active()
            )
        },
    );
    let zoom = descendants(hud.upcast_ref())
        .into_iter()
        .find_map(|widget| widget.downcast::<gtk::SpinButton>().ok())
        .unwrap();
    activate(&window, "focus-next");
    until(
        "HUD revealed",
        || hud.is_child_revealed(),
        || hud.reveals_child().to_string(),
    );
    assert!(zoom.grab_focus());
    let prior_focus = gtk::prelude::GtkWindowExt::focus(&window).unwrap();
    let overlay = canvas.ancestor(gtk::Overlay::static_type()).unwrap();
    let exit = descendants(&overlay)
        .into_iter()
        .filter_map(|widget| widget.downcast::<gtk::Button>().ok())
        .find(|button| button.tooltip_text().as_deref() == Some("Exit fullscreen (F11 or Escape)"))
        .unwrap();
    let controllers = overlay.observe_controllers();
    let motion = (0..controllers.n_items())
        .find_map(|index| {
            controllers
                .item(index)
                .and_downcast::<gtk::EventControllerMotion>()
        })
        .unwrap();
    activate(&window, "fullscreen");
    until(
        "fullscreen state and canvas focus",
        || window.is_fullscreen() && canvas.has_focus() && !exit.is_visible(),
        || {
            format!(
                "fullscreen={}, canvas focus={}",
                window.is_fullscreen(),
                canvas.has_focus()
            )
        },
    );
    let center = f64::from(overlay.width()) / 2.;
    motion.emit_by_name::<()>("motion", &[&center, &6f64]);
    assert!(exit.is_visible());
    exit.emit_clicked();
    until(
        "fullscreen edge exit restores pre-fullscreen focus",
        || {
            !window.is_fullscreen()
                && !exit.is_visible()
                && gtk::prelude::GtkWindowExt::focus(&window).as_ref() == Some(&prior_focus)
        },
        || {
            format!(
                "fullscreen={}, focus={:?}",
                window.is_fullscreen(),
                gtk::prelude::GtkWindowExt::focus(&window)
            )
        },
    );
    window.close();
}

#[test]
fn native_workspace_allocates_one_inspector_and_preserves_overlay_transitions() {
    assert_eq!(
        std::env::var("VISUALYSIUM_PRIVATE_DISPLAY").as_deref(),
        Ok("1"),
        "Use the owned native_session.py wrapper with --scale 1 or --scale 2."
    );
    adw::init().expect("private GTK display");
    let app = visualysium_desktop::application();
    app.register(None::<&gio::Cancellable>).unwrap();
    let window = visualysium_desktop::create_window(&app);
    let widgets = descendants(window.upcast_ref());
    let canvas = widgets
        .iter()
        .filter(|w| w.widget_name() == "editor-canvas")
        .find_map(|w| w.clone().downcast::<Canvas>().ok())
        .unwrap();
    // Browser owns another split; keep these editor allocation assertions
    // attached to the split that actually contains the photograph.
    let split = canvas
        .ancestor(adw::OverlaySplitView::static_type())
        .and_downcast::<adw::OverlaySplitView>()
        .unwrap();
    let pane = split.content().and_downcast::<gtk::Paned>().unwrap();
    let inspector_pane = named(window.upcast_ref(), "inspector-pane");
    let inspector_scroll = named(&inspector_pane, "inspector-scroll")
        .downcast::<gtk::ScrolledWindow>()
        .unwrap();
    let history_scroll = named(&inspector_pane, "history-scroll")
        .downcast::<gtk::ScrolledWindow>()
        .unwrap();
    let footer = named(&inspector_pane, "history-footer");
    let switcher = named(&inspector_pane, "inspector-tabs")
        .downcast::<gtk::StackSwitcher>()
        .unwrap();
    for scroll in [&inspector_scroll, &history_scroll] {
        assert_eq!(scroll.hscrollbar_policy(), gtk::PolicyType::Never);
        assert_eq!(scroll.vscrollbar_policy(), gtk::PolicyType::Automatic);
        assert!(!scroll.propagates_natural_width());
        assert!(!switcher.is_ancestor(scroll));
    }
    assert!(!footer.is_ancestor(&history_scroll));
    let rail = widgets
        .iter()
        .find(|w| w.has_css_class("tool-rail"))
        .unwrap();
    let client = window.content().expect("editor client");
    let geometry = |w: &gtk::Widget| {
        format!(
            "{}x{} content={:?} draw={:?} mapped={} visible={}",
            w.width(),
            w.height(),
            bounds(w, &client),
            w.compute_bounds(&client),
            w.is_mapped(),
            w.is_visible()
        )
    };
    let observed = || {
        format!(
            "default={:?}, window={}x{}, client={}x{} in-window={:?}, surface={:?}, \
             surface_transform={:?}, scale={}; canvas [{}] texture={} focus={}; \
             rail [{}]; inspector [{}] parent={:?} docked={} overlay={}; pane [{}] position={}; \
             split [{}] collapsed={} sidebar={}",
            window.default_size(),
            window.width(),
            window.height(),
            client.width(),
            client.height(),
            bounds(&client, window.upcast_ref()),
            window.surface().map(|s| (s.width(), s.height())),
            window.surface_transform(),
            canvas.scale_factor(),
            geometry(canvas.upcast_ref()),
            canvas.texture().is_some(),
            canvas.has_focus(),
            geometry(rail),
            geometry(&inspector_pane),
            inspector_pane
                .parent()
                .map(|p| (p.type_().name(), p.widget_name())),
            pane.end_child().as_ref() == Some(&inspector_pane),
            split.sidebar().as_ref() == Some(&inspector_pane),
            geometry(pane.upcast_ref()),
            pane.position(),
            geometry(split.upcast_ref()),
            split.is_collapsed(),
            split.shows_sidebar(),
        )
    };
    window.present();
    let folder = std::env::temp_dir().join(glib::uuid_string_random().as_str());
    std::fs::create_dir(&folder).unwrap();
    let path = folder.join("ramp16.tiff");
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/images/ramp16.tiff"),
        &path,
    )
    .unwrap();
    let file = gio::File::for_path(&path);
    gtk::prelude::WidgetExt::activate_action(
        &window,
        "win.open-file",
        Some(&file.uri().to_variant()),
    )
    .unwrap();
    until(
        "bounded TIFF preview",
        || {
            canvas.texture().is_some()
                && descendants(window.upcast_ref()).iter().any(|w| {
                    w.widget_name() == "document-status"
                        && w.downcast_ref::<gtk::Label>()
                            .is_some_and(|l| l.text().ends_with("Unedited"))
                })
        },
        observed,
    );
    assert!(descendants(&client)
        .iter()
        .all(|w| !w.has_css_class("document-tab")));
    assert!(!descendants(&client)
        .iter()
        .any(|w| { w.has_css_class("document-tabs") && w.is_mapped() }));
    size_client(&window, &client, 1280, 800, observed);
    if let Ok(scale) = std::env::var("GDK_SCALE") {
        assert_eq!(canvas.scale_factor(), scale.parse::<i32>().unwrap());
    }
    let hud = descendants(&client)
        .into_iter()
        .find(|w| w.widget_name() == "zoom-hud")
        .and_downcast::<gtk::Revealer>()
        .unwrap();
    let zoom = descendants(hud.upcast_ref())
        .into_iter()
        .find_map(|w| w.downcast::<gtk::SpinButton>().ok())
        .unwrap();
    assert!(
        zoom.is_ancestor(&hud),
        "real zoom control must belong to the canvas HUD"
    );
    let header = widgets
        .iter()
        .find(|w| w.has_css_class("workspace-header"))
        .unwrap();
    let status_bar = widgets
        .iter()
        .find(|w| w.has_css_class("status-bar"))
        .unwrap();
    until(
        "compact native header and navigation HUD",
        || {
            let gap = bounds(status_bar, &client).unwrap().y()
                - (bounds(&hud, &client).unwrap().y() + hud.height() as f32);
            header.height() <= 48
                && hud.width() <= 440
                && (42..=44).contains(&hud.height())
                && (gap - 16.).abs() <= 1.
                && descendants(hud.upcast_ref())
                    .iter()
                    .filter(|widget| {
                        widget.is_mapped()
                            && (widget.is::<gtk::Button>()
                                || widget == &&zoom.clone().upcast::<gtk::Widget>())
                    })
                    .all(|widget| widget.width() >= 32 && widget.height() >= 32)
        },
        || {
            format!(
                "header={}x{} HUD={}x{}",
                header.width(),
                header.height(),
                hud.width(),
                hud.height()
            )
        },
    );
    assert_eq!(
        descendants(hud.upcast_ref())
            .iter()
            .filter(|w| w.is::<gtk::Button>() && w.is_ancestor(&zoom))
            .count(),
        2,
        "the native percentage control provides one stepper pair"
    );
    assert!(!descendants(hud.upcast_ref()).iter().any(|w| w
        .downcast_ref::<gtk::Button>()
        .is_some_and(|b| matches!(
            b.action_name().as_deref(),
            Some("win.zoom-in" | "win.zoom-out")
        ))));
    check_viewer_zoom_enter_and_idle_hud(&window, &canvas, &hud);
    let filmstrip_toggle = named(&client, "image-filmstrip-toggle")
        .downcast::<gtk::ToggleButton>()
        .unwrap();
    assert!(filmstrip_toggle.is_active());
    assert!(!filmstrip_toggle.is_sensitive());
    assert_eq!(
        filmstrip_toggle.tooltip_text().as_deref(),
        Some("Needs two photos in this folder")
    );
    assert!(!named(&client, "browser-filmstrip").is_mapped());
    let undo = window.lookup_action("undo").unwrap().is_enabled();
    let tab_count = descendants(&client)
        .iter()
        .filter(|w| w.has_css_class("document-tab"))
        .count();
    until(
        "default Viewer hides editing chrome",
        || !rail.is_mapped() && !inspector_scroll.is_mapped(),
        observed,
    );
    assert!(window
        .lookup_action("viewer")
        .unwrap()
        .state()
        .unwrap()
        .get::<bool>()
        .unwrap());
    assert!(
        !descendants(&client).iter().any(|w| {
            w.widget_name().starts_with("photo-value-") || w.widget_name().starts_with("panel-")
        }),
        "Viewer does not build hidden editing widgets"
    );
    let viewer_width = canvas.width();
    assert_eq!(window.lookup_action("undo").unwrap().is_enabled(), undo);
    activate(&window, "histogram");
    activate(&window, "properties");
    let overlay = named(&client, "image-info-overlay");
    let histogram = named(&overlay, "info-histogram-card");
    let exif = named(&overlay, "info-exif-card");
    until(
        "shared overlay shows both readouts",
        || {
            named(&histogram, "info-histogram-plot").is_mapped()
                && named(&exif, "info-exif-grid").is_mapped()
        },
        observed,
    );
    let histogram_bounds = bounds(&histogram, &client).unwrap();
    let exif_bounds = bounds(&exif, &client).unwrap();
    assert!(histogram_bounds.y() + histogram_bounds.height() <= exif_bounds.y());
    assert!(descendants(&overlay).iter().all(|widget| {
        !widget.can_target() && !widget.is_focusable() && !widget.is::<gtk::ScrolledWindow>()
    }));
    let canvas_bounds = bounds(&canvas, &client).unwrap();
    activate(&window, "focus-next");
    until(
        "F6 reveals HUD without moving photograph",
        || hud.is_mapped() && bounds(&canvas, &client) == Some(canvas_bounds),
        observed,
    );
    activate(&window, "edit-image");
    until(
        "Edit Image opens Photo Edit and the inspector",
        || {
            rail.is_mapped()
                && inspector_scroll.is_mapped()
                && named(inspector_scroll.upcast_ref(), "photo-value-0-0").is_mapped()
        },
        observed,
    );
    assert!(histogram.is_mapped() && exif.is_mapped());
    activate(&window, "properties");
    activate(&window, "histogram");
    activate(&window, "photography");
    until(
        "Photo Edit reveals the inspector",
        || inspector_scroll.is_mapped(),
        observed,
    );
    assert!(
        canvas.width() < viewer_width,
        "Viewer gives the canvas more width"
    );
    assert_eq!(
        descendants(&client)
            .iter()
            .filter(|w| w.has_css_class("document-tab"))
            .count(),
        tab_count
    );
    assert_eq!(window.lookup_action("undo").unwrap().is_enabled(), undo);
    let (wide, tall) = if window.scale_factor() == 2 {
        (1900, 1060)
    } else {
        (1920, 1080)
    };
    for (width, height, panel_width) in [
        (900, 800, 312),
        (1200, 800, 320),
        (1280, 800, 320),
        (1440, 800, 336),
        (wide, tall, 344),
    ] {
        size_client(&window, &client, width, height, observed);
        until(
            &format!("wide client {width}x{height}, inspector {panel_width}"),
            || {
                client.width() == width
                    && client.height() == height
                    && !split.is_collapsed()
                    && !split.shows_sidebar()
                    && dock_fills_width(&client, &canvas, &inspector_pane, rail, panel_width)
            },
            observed,
        );
        println!("{width}x{height}: {}", observed());
        assert!(
            (34..=38).contains(&switcher.height()),
            "36px inspector tabs"
        );
        for tool in descendants(rail)
            .into_iter()
            .filter(|widget| widget.is::<gtk::Button>() && widget.is_mapped())
        {
            assert!(fits_horizontally(&tool, rail));
            assert!((39.0..=41.0).contains(&bounds(&tool, rail).unwrap().height()));
        }
        let pages = switcher.stack().unwrap();
        let selected_action = inspector_scroll
            .child()
            .and_downcast::<gtk::Viewport>()
            .unwrap()
            .child()
            .and_downcast::<gtk::Stack>()
            .unwrap();
        for page in ["tool", "photo", "layers"] {
            if page == "layers" {
                pages.set_visible_child_name("layers");
            } else {
                pages.set_visible_child_name("selected-action");
                selected_action.set_visible_child_name(page);
            }
            let scroll = if page == "layers" {
                &history_scroll
            } else {
                &inspector_scroll
            };
            until(
                &format!("{page} inner controls fit {panel_width}px inspector at {width}"),
                || scroll.is_mapped() && inspector_content_fits(scroll),
                observed,
            );
            if page == "layers" {
                let bar = bounds(&footer, &inspector_pane).unwrap();
                let view = bounds(&history_scroll, &inspector_pane).unwrap();
                assert!(bar.height() >= 48.);
                assert!((bar.y() - view.y() - view.height()).abs() <= 1.);
                assert!((bar.y() + bar.height() - inspector_pane.height() as f32).abs() <= 1.);
            }
            let tabs = descendants(switcher.upcast_ref())
                .into_iter()
                .filter_map(|w| w.downcast::<gtk::ToggleButton>().ok())
                .collect::<Vec<_>>();
            assert_eq!(
                tabs.len(),
                2,
                "Selected action and History are the only tabs"
            );
            assert_eq!(
                pages
                    .page(&pages.child_by_name("selected-action").unwrap())
                    .title()
                    .as_deref(),
                Some("Selected action")
            );
            assert_eq!(
                pages
                    .page(&pages.child_by_name("layers").unwrap())
                    .title()
                    .as_deref(),
                Some("History")
            );
            assert!(tabs
                .iter()
                .all(|tab| fits_horizontally(tab, &inspector_pane)));
            if page == "photo" {
                let controls = descendants(inspector_scroll.upcast_ref());
                assert!(!controls.iter().any(|w| w.widget_name() == "adjustment-add"));
                for section in controls
                    .iter()
                    .filter_map(|w| w.downcast_ref::<gtk::Expander>())
                    .filter(|w| w.widget_name().starts_with("photo-"))
                {
                    section.set_expanded(true);
                }
                until(
                    "all photo sections mapped",
                    || {
                        descendants(inspector_scroll.upcast_ref())
                            .iter()
                            .filter(|w| {
                                w.widget_name().starts_with("photo-family-") && w.is_mapped()
                            })
                            .count()
                            == 16
                    },
                    observed,
                );
                assert_eq!(
                    descendants(inspector_scroll.upcast_ref())
                        .iter()
                        .filter(|w| w.widget_name().starts_with("photo-family-"))
                        .map(|w| w.widget_name().to_string())
                        .collect::<std::collections::BTreeSet<_>>(),
                    (0..16).map(|i| format!("photo-family-{i}")).collect()
                );
                until(
                    "direct controls fit",
                    || inspector_content_fits(&inspector_scroll),
                    observed,
                );
                if width == 1280 {
                    let light = controls
                        .iter()
                        .find(|w| w.widget_name() == "photo-section-0")
                        .unwrap();
                    let scalars = descendants(light)
                        .into_iter()
                        .filter(|w| w.has_css_class("parameter-row"))
                        .take(8)
                        .collect::<Vec<_>>();
                    assert_eq!(scalars.len(), 8);
                    for row in scalars {
                        assert!(
                            (48..=64).contains(&row.height()),
                            "approved compact scalar rhythm, got {}px",
                            row.height()
                        );
                        assert!(fits_horizontally(&row, inspector_scroll.upcast_ref()));
                        let scale = descendants(&row)
                            .into_iter()
                            .find(|widget| widget.is::<gtk::Scale>())
                            .unwrap();
                        assert!(
                            scale.height() >= 32
                                && fits_horizontally(&scale, inspector_scroll.upcast_ref())
                        );
                    }
                    let target = controls
                        .iter()
                        .find(|w| w.widget_name() == "photo-target")
                        .unwrap();
                    assert!(target.height() <= 40, "target stays in one compact row");
                }
            }
        }
        pages.set_visible_child_name("selected-action");
        selected_action.set_visible_child_name("photo");
        if width == 1280 {
            let options = descendants(&client)
                .into_iter()
                .find(|w| w.has_css_class("tool-options"))
                .unwrap();
            activate(&window, "wipe");
            until(
                "comparison actions and Inspector fit the 1280px client with wipe active",
                || {
                    descendants(&options)
                        .iter()
                        .filter(|widget| {
                            widget.is_mapped()
                                && widget
                                    .dynamic_cast_ref::<gtk::Actionable>()
                                    .is_some_and(|actionable| actionable.action_name().is_some())
                        })
                        .all(|widget| fits_horizontally(widget, &client))
                        && options.width() <= client.width()
                },
                observed,
            );
            let inspector_check = descendants(&options)
                .into_iter()
                .filter_map(|widget| widget.downcast::<gtk::CheckButton>().ok())
                .find(|check| check.action_name().as_deref() == Some("win.inspector"))
                .unwrap();
            assert_eq!(inspector_check.widget_name(), "image-inspector-toggle");
            assert!(fits_horizontally(&inspector_check, &client));
            let toggle = descendants(&options)
                .into_iter()
                .find(|w| w.widget_name() == "comparison-toggle")
                .unwrap();
            assert!(toggle.is_mapped() && fits_horizontally(&toggle, &client));
            let grip = descendants(&client)
                .into_iter()
                .find(|w| w.widget_name() == "comparison-wipe-grip")
                .unwrap();
            assert!(grip.is_mapped() && fits_horizontally(&grip, &client));
            activate(&window, "wipe");
        }
        {
            // The viewport and its actual controls must both fit the dock.
            for id in [
                "crop",
                "rotate",
                "resize",
                "transform",
                "marquee",
                "freehand",
                "contiguous",
                "brush",
                "text",
                "photography",
            ] {
                activate(&window, id);
                until(
                    &format!("{id} retains {panel_width}px inspector at {width}"),
                    || {
                        dock_fills_width(&client, &canvas, &inspector_pane, rail, panel_width)
                            && inspector_content_fits(&inspector_scroll)
                    },
                    observed,
                );
            }
        }
    }

    pane.set_position(pane.position() + 100);
    until(
        "splitter clamps at a 312px dock",
        || dock_fills_width(&client, &canvas, &inspector_pane, rail, 312),
        observed,
    );
    pane.set_position(pane.position() - 100);
    until(
        "splitter clamps at a 344px dock",
        || dock_fills_width(&client, &canvas, &inspector_pane, rail, 344),
        observed,
    );
    activate(&window, "crop");
    let crop_width = named(&inspector_pane, "geometry-width")
        .downcast::<gtk::SpinButton>()
        .unwrap();
    let original_crop_width = crop_width.value();
    assert!(crop_width.grab_focus());
    crop_width.set_text(&(original_crop_width - 1.).to_string());
    assert_eq!(crop_width.value(), original_crop_width - 1.);
    size_client(&window, &client, 899, 800, observed);
    until(
        "899px closes the drawer and reclaims stage width",
        || {
            split.is_collapsed()
                && !split.shows_sidebar()
                && split.sidebar().as_ref() == Some(&inspector_pane)
                && pane.end_child().is_none()
                && photo_fills_width(&client, &canvas, rail)
        },
        observed,
    );
    assert_eq!(crop_width.value(), original_crop_width);
    assert_eq!(window.lookup_action("undo").unwrap().is_enabled(), undo);
    activate(&window, "photography");
    size_client(&window, &client, 900, 800, observed);
    until(
        "900px restores the visible dock and manual width",
        || !split.is_collapsed() && dock_fills_width(&client, &canvas, &inspector_pane, rail, 344),
        observed,
    );
    size_client(&window, &client, 899, 800, observed);
    until(
        "the drawer is closed on crossing down again",
        || split.is_collapsed() && !split.shows_sidebar(),
        observed,
    );
    canvas.grab_focus();
    activate(&window, "inspector");
    until(
        "inspector overlays the stage at 320px",
        || {
            split.shows_sidebar()
                && (inspector_pane.width() - 320).abs() <= 2
                && photo_fills_width(&client, &canvas, rail)
        },
        observed,
    );
    let controllers = window.observe_controllers();
    let handled = (0..controllers.n_items())
        .filter_map(|i| {
            controllers
                .item(i)
                .and_downcast::<gtk::EventControllerKey>()
        })
        .any(|keys| {
            keys.emit_by_name::<bool>(
                "key-pressed",
                &[&gdk::Key::Escape, &0_u32, &gdk::ModifierType::empty()],
            )
        });
    assert!(handled);
    until(
        "Escape restores canvas focus",
        || !split.shows_sidebar() && canvas.has_focus(),
        observed,
    );
    size_client(&window, &client, 1280, 800, observed);
    until(
        "the explicitly closed drawer keeps the dock closed",
        || !split.is_collapsed() && !inspector_pane.is_mapped(),
        observed,
    );
    activate(&window, "inspector");
    until(
        "the retained manual width can be reopened",
        || dock_fills_width(&client, &canvas, &inspector_pane, rail, 344),
        observed,
    );
    assert_eq!(
        descendants(window.upcast_ref())
            .into_iter()
            .filter_map(|w| w.downcast::<gtk::ScrolledWindow>().ok())
            .filter(|scroll| {
                descendants(scroll.upcast_ref())
                    .iter()
                    .any(|w| w.widget_name() == "tool-panels")
            })
            .collect::<Vec<_>>(),
        vec![inspector_scroll.clone()],
        "the same single editor inspector survives reparenting: {}",
        observed()
    );
    assert_eq!(
        pane.end_child().as_ref(),
        Some(&inspector_pane),
        "inspector returns to the editor dock: {}",
        observed()
    );
    assert!(split.sidebar().is_none(), "{}", observed());
    activate(&window, "browser");
    assert!(descendants(window.upcast_ref())
        .iter()
        .any(|w| w.widget_name() == "browser-view-modes" && w.is_mapped()));
    let grid = descendants(window.upcast_ref())
        .into_iter()
        .find(|w| w.widget_name() == "browser-grid")
        .unwrap();
    let tree_preview = descendants(window.upcast_ref())
        .into_iter()
        .find(|w| w.widget_name() == "browser-tree-preview")
        .unwrap();
    let preview = descendants(window.upcast_ref())
        .into_iter()
        .find(|w| w.widget_name() == "browser-selected-preview")
        .unwrap();
    let selection_bar = descendants(window.upcast_ref())
        .into_iter()
        .find(|w| w.widget_name() == "browser-selection-actions")
        .unwrap();
    let model = grid
        .clone()
        .downcast::<gtk::GridView>()
        .unwrap()
        .model()
        .unwrap();
    model.unselect_all();
    assert!(!preview.is_focusable());
    for (width, height, left) in [
        (1280, 800, 280),
        (wide, tall, 320),
        (1024, 700, 248),
        (960, 700, 248),
    ] {
        size_client(&window, &client, width, height, observed);
        until(
            "Browser native tree over preview and compact grid",
            || {
                tree_preview.is_mapped()
                    && (tree_preview.width() - left).abs() <= 2
                    && grid.is_mapped()
                    && grid.width() > tree_preview.width()
                    && preview.is_mapped()
                    && fits_horizontally(&preview, &tree_preview)
                    && !selection_bar.is_mapped()
            },
            || {
                format!(
                    "left={} target={left}, grid={}, preview={}, bar={}",
                    tree_preview.width(),
                    grid.width(),
                    geometry(&preview),
                    geometry(&selection_bar)
                )
            },
        );
    }
    until(
        "Browser indexes the open photograph's folder",
        || model.n_items() > 0,
        observed,
    );
    let open_selected = window.lookup_action("open-selected").unwrap();
    assert!(
        (0..model.n_items()).any(|position| {
            model.select_item(position, true);
            open_selected.is_enabled() && preview.is_focusable()
        }),
        "eligible photograph in Browser model"
    );
    until(
        "Selection dock maps for an image",
        || selection_bar.is_mapped() && selection_bar.height() >= 36 && preview.is_focusable(),
        observed,
    );
    let sidebar_toggle = descendants(window.upcast_ref())
        .into_iter()
        .filter_map(|widget| widget.downcast::<gtk::Button>().ok())
        .find(|button| button.action_name().as_deref() == Some("win.browser-nav"))
        .expect("Browser sidebar toggle");
    assert!(preview.is_focusable());
    assert!(preview.grab_focus());
    activate(&window, "browser-nav");
    until(
        "narrow Browser collapses the sidebar and focuses its toggle",
        || {
            !tree_preview.is_mapped()
                && sidebar_toggle.is_mapped()
                && gtk::prelude::GtkWindowExt::focus(&window)
                    .is_some_and(|focus| focus == sidebar_toggle)
        },
        observed,
    );
    model.unselect_all();
    assert!(!preview.is_focusable());
    size_client(&window, &client, 1280, 800, observed);
    assert!(
        !tree_preview.is_mapped(),
        "an explicitly hidden sidebar stays hidden"
    );
    activate(&window, "browser-nav");
    until(
        "wider Browser reveals the same tree and preview",
        || tree_preview.is_mapped() && preview.is_mapped(),
        observed,
    );
    activate(&window, "editor");
    // Imports are clean. Commit a real Photo edit before exercising the owned
    // Discard prompt, after preserving the whole allocation/focus journey.
    let status = descendants(window.upcast_ref())
        .into_iter()
        .find(|w| w.widget_name() == "document-status")
        .unwrap()
        .downcast::<gtk::Label>()
        .unwrap();
    assert!(status.text().ends_with("Unedited"), "{}", status.text());
    let opening_state = status.tooltip_text().unwrap();
    activate(&window, "edit-image");
    until(
        "Photo Edit exposes the tool rail",
        || rail.is_mapped(),
        observed,
    );
    let exposure_candidates = || {
        descendants(window.upcast_ref())
            .into_iter()
            .filter(|w| w.widget_name() == "photo-value-0-0")
            .filter_map(|w| w.downcast::<gtk::SpinButton>().ok())
            .collect::<Vec<_>>()
    };
    let initial_exposure = exposure_candidates().into_iter().next();
    let mut current_exposure = None;
    until(
        "Photo edit mapped",
        || {
            current_exposure = exposure_candidates()
                .into_iter()
                .find(|w| w.is_mapped() && w.is_ancestor(&inspector_scroll));
            current_exposure.is_some()
        },
        || {
            format!(
                "{}; initial Photo control={:?}; current candidates={:?}",
                observed(),
                initial_exposure.as_ref().map(|w| (
                    w.as_ptr(),
                    w.is_mapped(),
                    w.parent().map(|p| (p.type_().name(), p.widget_name()))
                )),
                exposure_candidates()
                    .iter()
                    .map(|w| (
                        w.as_ptr(),
                        w.is_mapped(),
                        w.is_visible(),
                        w.parent().map(|p| (p.type_().name(), p.widget_name())),
                        w.is_ancestor(&inspector_scroll)
                    ))
                    .collect::<Vec<_>>()
            )
        },
    );
    let exposure = current_exposure.unwrap();
    println!(
        "Photo control readiness: initial={:?}, current={:?}, current parent={:?}",
        initial_exposure.as_ref().map(|w| (
            w.as_ptr(),
            w.is_mapped(),
            w.parent().map(|p| (p.type_().name(), p.widget_name()))
        )),
        exposure.as_ptr(),
        exposure
            .parent()
            .map(|p| (p.type_().name(), p.widget_name()))
    );
    exposure.grab_focus();
    // Exercise GTK normalizing valid input during focus loss.
    exposure.set_text("01.25");
    assert_eq!(exposure.text(), "01.25");
    assert!(canvas.grab_focus());
    assert!(canvas.has_focus());
    assert!(!window.lookup_action("undo").unwrap().is_enabled());
    until(
        "Photo text commits on ordinary focus transfer",
        || {
            exposure_candidates().into_iter().any(|spin| {
                spin.is_mapped()
                    && spin.is_ancestor(&inspector_scroll)
                    && spin.value() == 1.25
                    && spin.text() == "1.25"
                    && !spin.has_css_class("error")
            }) && window.lookup_action("undo").unwrap().is_enabled()
                && status.text().ends_with("Unsaved")
                && status.tooltip_text().as_ref() != Some(&opening_state)
        },
        || format!("{}; status={}", observed(), status.text()),
    );
    activate(&window, "undo");
    size_client(&window, &client, 900, 800, observed);
    pane.set_position(pane.position() + 100);
    let inspector_stack = switcher.stack().unwrap();
    inspector_stack.set_visible_child_name("layers");
    let larger_text = gtk::CssProvider::new();
    larger_text.load_from_string(".history-list label { font-size: 26px; }");
    let display = gtk::prelude::WidgetExt::display(&window);
    gtk::style_context_add_provider_for_display(
        &display,
        &larger_text,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 1,
    );
    until(
        "future History metadata wraps under its title at larger text size",
        || {
            let Some(history_row) = descendants(&inspector_pane)
                .into_iter()
                .find(|widget| widget.widget_name() == "history-state-1" && widget.is_mapped())
            else {
                return false;
            };
            let Some(metadata) = descendants(&history_row)
                .into_iter()
                .filter_map(|widget| widget.downcast::<gtk::Label>().ok())
                .find(|label| label.has_css_class("history-metadata") && label.is_mapped())
            else {
                return false;
            };
            inspector_pane.width() == 312
                && metadata.text().contains("+1 step")
                && metadata
                    .prev_sibling()
                    .and_then(|title| bounds(&title, &history_row))
                    .zip(bounds(&metadata, &history_row))
                    .is_some_and(|(title, meta)| meta.y() >= title.y() + title.height())
        },
        observed,
    );
    gtk::style_context_remove_provider_for_display(&display, &larger_text);
    inspector_stack.set_visible_child_name("selected-action");
    activate(&window, "redo");
    window.close();
    let mut prompt = None;
    until(
        "owned dirty-close prompt",
        || {
            prompt = gtk::Window::list_toplevels()
                .into_iter()
                .filter_map(|w| w.downcast::<adw::MessageDialog>().ok())
                .find(|dialog| dialog.transient_for().as_ref() == Some(window.upcast_ref()));
            prompt.is_some()
        },
        observed,
    );
    prompt.take().unwrap().response("discard");
    until("workspace closes", || app.windows().is_empty(), observed);
    check_edit_and_compare_secondary_strips(&app);
    if std::env::var_os("VISUALYSIUM_TEST_FULLSCREEN_WM").is_some() {
        check_viewer_fullscreen_edge_exit_restores_focus(&app);
    }
    app.quit();
    std::fs::remove_dir_all(folder).unwrap();
}
