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
    inspector: &gtk::ScrolledWindow,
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
        && canvas.width() >= 640
        && canvas.width() > client.width() / 2
        && (tools.width() - 128.).abs() <= 2.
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

fn instrument_option(host: &gtk::Widget, label: &str) {
    let menu = descendants(host)
        .into_iter()
        .filter_map(|w| w.downcast::<gtk::MenuButton>().ok())
        .find(|b| b.tooltip_text().as_deref() == Some("Instrument options"))
        .unwrap();
    let popover = menu.popover().unwrap();
    popover.popup();
    let command = descendants(popover.upcast_ref())
        .into_iter()
        .filter_map(|w| w.downcast::<gtk::Button>().ok())
        .find(|b| b.label().as_deref() == Some(label))
        .unwrap();
    command.emit_clicked();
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
    // The editor owns one scroll object, reparented between the pane's end
    // child and the split's sidebar. All three inspector pages share styling.
    let inspector_scroll = pane
        .end_child()
        .and_downcast::<gtk::ScrolledWindow>()
        .unwrap();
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
            geometry(inspector_scroll.upcast_ref()),
            inspector_scroll
                .parent()
                .map(|p| (p.type_().name(), p.widget_name())),
            pane.end_child().as_ref() == Some(inspector_scroll.upcast_ref()),
            split.sidebar().as_ref() == Some(inspector_scroll.upcast_ref()),
            geometry(pane.upcast_ref()),
            pane.position(),
            geometry(split.upcast_ref()),
            split.is_collapsed(),
            split.shows_sidebar(),
        )
    };
    window.present();
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/images/ramp16.tiff");
    let file = gio::File::for_path(path);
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
                    w.downcast_ref::<gtk::Label>()
                        .is_some_and(|l| l.text().contains("Current preview"))
                })
        },
        observed,
    );
    size_client(&window, &client, 1280, 800, observed);
    if let Ok(scale) = std::env::var("GDK_SCALE") {
        assert_eq!(canvas.scale_factor(), scale.parse::<i32>().unwrap());
    }
    let hud = descendants(&client)
        .into_iter()
        .find(|w| w.widget_name() == "zoom-hud")
        .unwrap();
    let zoom = descendants(&hud)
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
    until(
        "compact native header and navigation HUD",
        || header.height() <= 48 && hud.width() <= 440 && hud.height() <= 44,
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
        descendants(&hud)
            .iter()
            .filter(|w| w.is::<gtk::Button>() && w.is_ancestor(&zoom))
            .count(),
        2,
        "the native percentage control provides one stepper pair"
    );
    assert!(!descendants(&hud)
        .iter()
        .any(
            |w| w.downcast_ref::<gtk::Button>().is_some_and(|b| matches!(
                b.action_name().as_deref(),
                Some("win.zoom-in" | "win.zoom-out")
            ))
        ));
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
    let properties = descendants(&client)
        .into_iter()
        .find(|w| w.widget_name() == "properties-instrument")
        .unwrap();
    until("real properties host", || properties.is_mapped(), observed);
    assert!(descendants(&properties)
        .iter()
        .filter_map(|w| w.downcast_ref::<gtk::Label>())
        .any(|l| l.text().contains("pixels") && l.text().contains("ramp16.tiff")));
    // Explicit collapse survives hide/reopen and opening another instrument.
    // Hidden shells must retain the user's choice; reopening can still expose
    // the actual facts through Expand, rather than a title-only substitute.
    instrument_option(&properties, "Collapse");
    activate(&window, "properties");
    zoom.grab_focus();
    activate(&window, "properties");
    assert!(!descendants(&properties)
        .iter()
        .any(|w| w.widget_name() == "image-properties"));
    instrument_option(&properties, "Expand");
    until(
        "expanded properties expose real source facts",
        || {
            descendants(&properties).iter().any(|w| {
                w.widget_name() == "image-properties"
                    && w.is_mapped()
                    && w.downcast_ref::<gtk::Label>().is_some_and(|l| {
                        l.text().contains("pixels") && l.text().contains("ramp16.tiff")
                    })
            })
        },
        observed,
    );
    activate(&window, "properties");
    assert!(gtk::prelude::GtkWindowExt::focus(&window)
        .is_some_and(|w| w == zoom || w.is_ancestor(&zoom)));
    activate(&window, "properties");
    let canvas_bounds = bounds(&canvas, &client).unwrap();
    activate(&window, "focus-next");
    until(
        "F6 reveals HUD without moving photograph",
        || hud.is_mapped() && bounds(&canvas, &client) == Some(canvas_bounds),
        observed,
    );
    activate(&window, "properties");
    activate(&window, "histogram");
    activate(&window, "edit-image");
    until(
        "Edit Image shows Move with the inspector closed",
        || rail.is_mapped() && !inspector_scroll.is_mapped(),
        observed,
    );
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
    for (width, height, panel_width) in [(1280, 800, 304), (1919, 1080, 328), (1920, 1080, 328)] {
        size_client(&window, &client, width, height, observed);
        until(
            &format!("wide client {width}x{height}, inspector {panel_width}"),
            || {
                client.width() == width
                    && client.height() == height
                    && !split.is_collapsed()
                    && !split.shows_sidebar()
                    && dock_fills_width(&client, &canvas, &inspector_scroll, rail, panel_width)
            },
            observed,
        );
        println!("{width}x{height}: {}", observed());
        let switcher = descendants(inspector_scroll.upcast_ref())
            .into_iter()
            .find_map(|w| w.downcast::<gtk::StackSwitcher>().ok())
            .unwrap();
        let pages = switcher.stack().unwrap();
        let selected_action = pages
            .child_by_name("selected-action")
            .unwrap()
            .downcast::<gtk::Stack>()
            .unwrap();
        for page in ["tool", "photo", "layers"] {
            if page == "layers" {
                pages.set_visible_child_name("layers");
            } else {
                pages.set_visible_child_name("selected-action");
                selected_action.set_visible_child_name(page);
            }
            until(
                &format!("{page} inner controls fit {panel_width}px inspector at {width}"),
                || inspector_content_fits(&inspector_scroll),
                || {
                    let adjustment = inspector_scroll.hadjustment();
                    format!(
                        "{}; horizontal value={} upper={} page={}; controls={:?}",
                        observed(),
                        adjustment.value(),
                        adjustment.upper(),
                        adjustment.page_size(),
                        descendants(inspector_scroll.upcast_ref())
                            .iter()
                            .filter(|w| w.is_mapped()
                                && (w.is::<gtk::Button>()
                                    || w.is::<gtk::DropDown>()
                                    || w.is::<gtk::SpinButton>()))
                            .map(|w| (w.widget_name(), bounds(w, inspector_scroll.upcast_ref())))
                            .collect::<Vec<_>>()
                    )
                },
            );
            let tabs = descendants(switcher.upcast_ref())
                .into_iter()
                .filter_map(|w| w.downcast::<gtk::ToggleButton>().ok())
                .collect::<Vec<_>>();
            assert_eq!(tabs.len(), 2, "Selected action and History are the only tabs");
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
                .all(|tab| fits_horizontally(tab, inspector_scroll.upcast_ref())));
            if page == "photo" {
                let controls = descendants(inspector_scroll.upcast_ref());
                assert!(!controls.iter().any(|w| w.widget_name() == "adjustment-add"));
                for section in controls
                    .iter()
                    .filter_map(|w| w.downcast_ref::<gtk::Expander>())
                    .filter(|w| w.widget_name().starts_with("photo-section-"))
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
                        .filter_map(|w| w.downcast_ref::<gtk::Button>())
                        .filter(|b| b.is_mapped() && b.action_name().is_some())
                        .all(|b| fits_horizontally(b, &client))
                        && options.width() <= client.width()
                },
                observed,
            );
            let inspector_button = descendants(&options)
                .into_iter()
                .filter_map(|w| w.downcast::<gtk::Button>().ok())
                .find(|b| b.action_name().as_deref() == Some("win.inspector"))
                .unwrap();
            assert!(fits_horizontally(&inspector_button, &client));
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
        if width == 1280 || width == 1920 {
            // The viewport and its actual controls must both fit the dock.
            for id in [
                "crop",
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
                        dock_fills_width(&client, &canvas, &inspector_scroll, rail, panel_width)
                            && inspector_content_fits(&inspector_scroll)
                    },
                    observed,
                );
            }
        }
    }

    // The native handle changes actual allocations, and hiding/showing keeps it.
    pane.set_position(pane.position() - 40);
    until(
        "resized dock, inspector 368",
        || dock_fills_width(&client, &canvas, &inspector_scroll, rail, 368),
        observed,
    );
    activate(&window, "inspector");
    until(
        "hidden dock fills photo width",
        || !inspector_scroll.is_mapped() && photo_fills_width(&client, &canvas, rail),
        observed,
    );
    activate(&window, "inspector");
    until(
        "restored resized dock, inspector 368",
        || dock_fills_width(&client, &canvas, &inspector_scroll, rail, 368),
        observed,
    );
    for width in [1199, 1024] {
        size_client(&window, &client, width, 800, observed);
        until(
            &format!("narrow client {width}, photo fills width"),
            || {
                client.width() == width
                    && client.height() == 800
                    && split.is_collapsed()
                    && !split.shows_sidebar()
                    && photo_fills_width(&client, &canvas, rail)
            },
            observed,
        );
        activate(&window, "inspector");
        until(
            "inspector overlays photo, inspector 304",
            || {
                split.shows_sidebar()
                    && split.sidebar().as_ref() == Some(inspector_scroll.upcast_ref())
                    && pane.end_child().is_none()
                    && inspector_scroll.is_mapped()
                    && (inspector_scroll.width() - 304).abs() <= 2
                    && photo_fills_width(&client, &canvas, rail)
            },
            observed,
        );
        assert!(
            inspector_scroll.child_focus(gtk::DirectionType::TabForward),
            "overlay accepts focus: {}",
            observed()
        );
        let controllers = window.observe_controllers();
        let handled = (0..controllers.n_items())
            .filter_map(|i| {
                controllers
                    .item(i)?
                    .downcast::<gtk::EventControllerKey>()
                    .ok()
            })
            .any(|keys| {
                keys.emit_by_name::<bool>(
                    "key-pressed",
                    &[&gdk::Key::Escape, &0_u32, &gdk::ModifierType::empty()],
                )
            });
        assert!(handled, "Escape must dismiss the overlay: {}", observed());
        until(
            "Escape returns canvas focus",
            || !split.shows_sidebar() && canvas.has_focus(),
            observed,
        );
        activate(&window, "inspector");
        until("reopened overlay", || split.shows_sidebar(), observed);
        activate(&window, "inspector");
        until("action closes overlay", || !split.shows_sidebar(), observed);
    }
    // Returning wide used to expose an empty second sidebar beside the dock.
    for width in [1200, 1280] {
        size_client(&window, &client, width, 800, observed);
        if width == 1200 {
            until(
                "closed inspector stays closed when returning to wide mode",
                || !split.is_collapsed() && !inspector_scroll.is_mapped(),
                observed,
            );
            activate(&window, "photography");
        }
        until(
            &format!("wide client {width} after overlay, inspector 304"),
            || {
                client.width() == width
                    && client.height() == 800
                    && !split.is_collapsed()
                    && !split.shows_sidebar()
                    && dock_fills_width(&client, &canvas, &inspector_scroll, rail, 304)
            },
            observed,
        );
    }
    activate(&window, "panels");
    until(
        "all panels hidden",
        || {
            !rail.is_mapped()
                && !inspector_scroll.is_mapped()
                && photo_fills_width(&client, &canvas, rail)
        },
        observed,
    );
    activate(&window, "panels");
    until(
        "all panels restored, inspector 304",
        || dock_fills_width(&client, &canvas, &inspector_scroll, rail, 304),
        observed,
    );
    // Even a wide window must overlay if a resized dock would crowd the photo.
    pane.set_position(600);
    until(
        "dock leaves less than 640px for photo",
        || split.is_collapsed() && photo_fills_width(&client, &canvas, rail),
        observed,
    );
    activate(&window, "inspector");
    until(
        "crowded dock opens as overlay, inspector 304",
        || {
            split.shows_sidebar()
                && split.sidebar().as_ref() == Some(inspector_scroll.upcast_ref())
                && pane.end_child().is_none()
                && inspector_scroll.is_mapped()
                && (inspector_scroll.width() - 304).abs() <= 2
                && photo_fills_width(&client, &canvas, rail)
        },
        observed,
    );
    size_client(&window, &client, 1290, 800, observed);
    until(
        "resizing restores wide dock, inspector 304",
        || {
            client.width() == 1290
                && client.height() == 800
                && !split.is_collapsed()
                && !split.shows_sidebar()
                && dock_fills_width(&client, &canvas, &inspector_scroll, rail, 304)
        },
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
        Some(inspector_scroll.upcast_ref()),
        "inspector returns to the editor dock: {}",
        observed()
    );
    assert!(split.sidebar().is_none(), "{}", observed());
    activate(&window, "browser");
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
    for (width, height, left) in [(1280, 800, 280), (1920, 1080, 320), (1024, 700, 248)] {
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
                    && selection_bar.is_mapped()
                    && selection_bar.height() >= 36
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
    size_client(&window, &client, 960, 700, observed);
    until(
        "narrow Browser collapses the single sidebar",
        || !tree_preview.is_mapped(),
        observed,
    );
    activate(&window, "browser-nav");
    until(
        "narrow Browser reveals the same tree and preview",
        || tree_preview.is_mapped() && preview.is_mapped(),
        observed,
    );
    size_client(&window, &client, 1280, 800, observed);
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
    until("Move exposes the tool rail", || rail.is_mapped(), observed);
    activate(&window, "photography");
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
    exposure.set_text("1.25");
    exposure.emit_by_name::<()>("activate", &[]);
    until(
        "committed Photo edit is dirty",
        || {
            exposure.value() == 1.25
                && !exposure.has_css_class("error")
                && window.lookup_action("undo").unwrap().is_enabled()
                && status.text().ends_with("Unsaved")
                && status.tooltip_text().as_ref() != Some(&opening_state)
        },
        || format!("{}; status={}", observed(), status.text()),
    );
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
    app.quit();
}
