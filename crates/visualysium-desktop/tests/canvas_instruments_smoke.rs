//! Developer-owned native smoke. Execute only on the Lead's owned display.
use adw::prelude::*;
use gtk::{gdk, gio, glib};
use std::time::{Duration, Instant};
use visualysium_desktop::{canvas::Canvas, worker};

fn descendants(root: &gtk::Widget) -> Vec<gtk::Widget> {
    let mut all = vec![root.clone()];
    let mut child = root.first_child();
    while let Some(w) = child {
        all.extend(descendants(&w));
        child = w.next_sibling();
    }
    all
}
fn named(root: &impl IsA<gtk::Widget>, name: &str) -> gtk::Widget {
    descendants(root.as_ref())
        .into_iter()
        .find(|w| w.widget_name() == name)
        .unwrap_or_else(|| panic!("missing {name}"))
}
fn button(root: &impl IsA<gtk::Widget>, label: &str) -> gtk::Button {
    let button = descendants(root.as_ref())
        .into_iter()
        .filter_map(|w| w.downcast::<gtk::Button>().ok())
        .find(|b| b.label().as_deref() == Some(label))
        .unwrap_or_else(|| panic!("missing {label}"));
    if !button.is_mapped() {
        if let Some(popover) = button
            .ancestor(gtk::Popover::static_type())
            .and_downcast::<gtk::Popover>()
        {
            popover.popup();
        }
    }
    button
}
fn until(name: &str, condition: impl FnMut() -> bool) {
    until_observed(name, condition, String::new);
}
fn until_observed(name: &str, mut condition: impl FnMut() -> bool, observed: impl Fn() -> String) {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let c = glib::MainContext::default();
        for _ in 0..8 {
            if !c.iteration(false) {
                break;
            }
        }
        if condition() {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{name} timed out: {}",
            observed()
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}
fn activate(window: &adw::ApplicationWindow, id: &str) {
    let action = window.lookup_action(id).unwrap();
    assert!(action.is_enabled(), "{id} disabled");
    action.activate(None);
}
fn key(widget: &gtk::Widget, key: gdk::Key) -> bool {
    let controllers = widget.observe_controllers();
    let keys = (0..controllers.n_items())
        .filter_map(|i| {
            controllers
                .item(i)
                .and_downcast::<gtk::EventControllerKey>()
        })
        .collect::<Vec<_>>();
    assert!(!keys.is_empty(), "missing key controller");
    // The grip registers navigation and popup handlers separately. Deliver
    // synthetic keys to registered handlers until one consumes the key.
    keys.into_iter().any(|controller| {
        controller.emit_by_name("key-pressed", &[&key, &0u32, &gdk::ModifierType::empty()])
    })
}

fn pixels(texture: &gdk::Texture) -> (i32, i32, Vec<u8>) {
    let stride = texture.width() as usize * 4;
    let mut data = vec![0; stride * texture.height() as usize];
    texture.download(&mut data, stride);
    (texture.width(), texture.height(), data)
}

fn canvas_pixels(
    window: &adw::ApplicationWindow,
    canvas: &Canvas,
    paintable: &gtk::WidgetPaintable,
) -> Option<(i32, i32, Vec<u8>)> {
    let snapshot = gtk::Snapshot::new();
    paintable.snapshot(
        &snapshot,
        f64::from(canvas.width()),
        f64::from(canvas.height()),
    );
    let node = snapshot.to_node()?;
    Some(pixels(&window.renderer().unwrap().render_texture(
        &node,
        Some(&gtk::graphene::Rect::new(
            0.,
            0.,
            canvas.width() as f32,
            canvas.height() as f32,
        )),
    )))
}

fn horizontal_wipe_matches(
    actual: &(i32, i32, Vec<u8>),
    before: &(i32, i32, Vec<u8>),
    after: &(i32, i32, Vec<u8>),
    position: f64,
) -> bool {
    if (actual.0, actual.1) != (before.0, before.1) || (actual.0, actual.1) != (after.0, after.1) {
        return false;
    }
    let edge = f64::from(actual.1) * position;
    let stride = actual.0 as usize * 4;
    // Canvas paints a one-pixel line and a seven-pixel handle at the edge.
    // Compare every row outside that presentation mark and endpoint marks.
    (5..actual.1 - 5)
        .filter(|y| (f64::from(*y) - edge).abs() > 5.)
        .all(|y| {
            let row = y as usize * stride..(y as usize + 1) * stride;
            let expected = if f64::from(y) < edge {
                &before.2[row.clone()]
            } else {
                &after.2[row.clone()]
            };
            // GSK Cairo can round linearly scaled, clipped pixels differently
            // from the endpoint raster by three RGB levels. Keep alpha exact.
            actual.2[row]
                .chunks_exact(4)
                .zip(expected.chunks_exact(4))
                .all(|(a, b)| {
                    a[3] == b[3] && a[..3].iter().zip(&b[..3]).all(|(a, b)| a.abs_diff(*b) <= 3)
                })
        })
}

fn draft_strip_is_clear(window: &adw::ApplicationWindow) -> Option<bool> {
    let overlay = named(window, "canvas-draft-overlay");
    let canvas = named(window, "editor-canvas");
    if !overlay.is_mapped() || canvas.width() <= 334 || canvas.height() <= 28 {
        return None;
    }
    let origin = canvas.compute_point(&overlay, &gtk::graphene::Point::zero())?;
    let snapshot = gtk::Snapshot::new();
    gtk::WidgetPaintable::new(Some(&overlay)).snapshot(
        &snapshot,
        f64::from(overlay.width()),
        f64::from(overlay.height()),
    );
    let Some(node) = snapshot.to_node() else {
        return Some(true);
    };
    let texture = window.renderer().unwrap().render_texture(
        &node,
        Some(&gtk::graphene::Rect::new(
            origin.x() + 24.,
            origin.y() + (canvas.height() - 28) as f32,
            310.,
            24.,
        )),
    );
    let stride = texture.width() as usize * 4;
    let mut pixels = vec![0; stride * texture.height() as usize];
    texture.download(&mut pixels, stride);
    Some(pixels.chunks_exact(4).all(|pixel| pixel[3] == 0))
}

#[test]
fn native_canvas_drafts_curves_and_comparison_preserve_owned_file() {
    assert_eq!(
        std::env::var("VISUALYSIUM_PRIVATE_DISPLAY").as_deref(),
        Ok("1"),
        "Use the existing owned native_session.py wrapper"
    );
    adw::init().unwrap();
    let fixture =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/images/ramp16.tiff");
    let cancel = visualysium_core::CancelToken::default();
    let worker::Opened::Editable(source) = worker::open(&fixture, &cancel).unwrap() else {
        panic!("editable fixture")
    };
    let path = std::env::temp_dir().join(format!("vlys-t027-canvas-{}.vlys", std::process::id()));
    visualysium_formats::save_native(
        &source.document.capture_project().unwrap(),
        &path,
        &visualysium_formats::SaveOptions::default(),
        &cancel,
    )
    .unwrap();
    let original = std::fs::read(&path).unwrap();
    let app = visualysium_desktop::application();
    app.register(None::<&gio::Cancellable>).unwrap();
    let window = visualysium_desktop::create_window(&app);
    window.present();
    gtk::prelude::WidgetExt::activate_action(
        &window,
        "win.open-file",
        Some(&gio::File::for_path(&path).uri().to_variant()),
    )
    .unwrap();
    let canvas = named(&window, "editor-canvas")
        .downcast::<Canvas>()
        .unwrap();
    let status = named(&window, "document-status")
        .downcast::<gtk::Label>()
        .unwrap();
    until("native clean preview", || {
        canvas.texture().is_some() && status.text().ends_with("Saved")
    });
    let histogram = named(&window, "image-histogram")
        .downcast::<gtk::CheckButton>()
        .unwrap();
    assert!(histogram.grab_focus());
    histogram.activate();
    let histogram_card = named(&window, "info-histogram-card");
    until("direct Histogram toggle shows the readout", || {
        histogram_card.is_mapped() && histogram.is_active() && histogram.has_focus()
    });
    histogram.activate();
    until("Histogram hides without moving focus", || {
        !histogram_card.is_mapped() && !histogram.is_active() && histogram.has_focus()
    });
    let properties = named(&window, "image-properties-toggle")
        .downcast::<gtk::CheckButton>()
        .unwrap();
    assert_eq!(properties.label().as_deref(), Some("EXIF"));
    let action = window.lookup_action("properties").unwrap();
    for _ in 0..2 {
        let expected = !properties.is_active();
        action.activate(None);
        assert_eq!(action.state().and_then(|state| state.get()), Some(expected));
        assert_eq!(properties.is_active(), expected);
    }
    until("Navigate has no idle diagnostic strip", || {
        draft_strip_is_clear(&window) == Some(true)
    });
    let opening_state = status.tooltip_text().unwrap();
    let viewer_stamp = canvas.published_stamp();
    activate(&window, "crop");
    let crop = named(&window, "panel-crop");
    // Viewer -> editing changes the viewport and legitimately renders its new
    // region. The save state alone does not identify a published frame.
    // Wait for that publication and stable allocation before testing a draft.
    let mut settled = (canvas.width(), canvas.height(), canvas.published_stamp());
    let mut stable_since = Instant::now();
    until_observed(
        "editing viewport preview settles before crop draft",
        || {
            let current = (canvas.width(), canvas.height(), canvas.published_stamp());
            if current != settled {
                settled = current;
                stable_since = Instant::now();
            }
            crop.is_mapped()
                && canvas.published_stamp() > viewer_stamp
                && canvas.texture().is_some()
                && status.text().ends_with("Saved")
                && stable_since.elapsed() >= Duration::from_millis(100)
        },
        || {
            format!(
                "canvas={}x{}, stamp={} (Viewer {}), status={}",
                canvas.width(),
                canvas.height(),
                canvas.published_stamp(),
                viewer_stamp,
                status.text()
            )
        },
    );
    assert_eq!(status.tooltip_text().as_ref(), Some(&opening_state));
    assert!(status.text().ends_with("Saved"));
    assert!(!window.lookup_action("undo").unwrap().is_enabled());
    assert!(!button(&crop, "Apply crop").is_sensitive());
    assert_eq!(std::fs::read(&path).unwrap(), original);
    let stamp = canvas.published_stamp();
    let settled_pixels = pixels(&canvas.texture().unwrap());
    named(&crop, "X (px)")
        .downcast::<gtk::SpinButton>()
        .unwrap()
        .set_value(4.);
    named(&crop, "geometry-width")
        .downcast::<gtk::SpinButton>()
        .unwrap()
        .set_value(20.);
    assert!(button(&crop, "Apply crop").is_sensitive());
    until("actual crop draft is drawn", || {
        draft_strip_is_clear(&window) == Some(false)
    });
    assert!(status.text().ends_with("Saved"));
    assert_eq!(status.tooltip_text().as_ref(), Some(&opening_state));
    assert_eq!(canvas.published_stamp(), stamp);
    assert_eq!(pixels(&canvas.texture().unwrap()), settled_pixels);
    key(canvas.upcast_ref(), gdk::Key::Escape);
    until("cancel clears the draft strip", || {
        draft_strip_is_clear(&window) == Some(true)
    });
    assert!(!button(&crop, "Apply crop").is_sensitive());
    for (tool, field, value) in [
        ("crop", "geometry-width", 20.),
        ("transform", "Translation x (px)", 3.),
    ] {
        activate(&window, tool);
        let panel = named(&window, &format!("panel-{tool}"));
        named(&panel, field)
            .downcast::<gtk::SpinButton>()
            .unwrap()
            .set_value(value);
        let state = status.tooltip_text().unwrap();
        activate(&window, "viewer");
        until("View clears geometry overlay", || {
            !panel.is_mapped() && draft_strip_is_clear(&window) == Some(true)
        });
        key(canvas.upcast_ref(), gdk::Key::Return);
        key(canvas.upcast_ref(), gdk::Key::Right);
        let controllers = canvas.observe_controllers();
        let drag = (0..controllers.n_items())
            .find_map(|i| controllers.item(i).and_downcast::<gtk::GestureDrag>())
            .unwrap();
        drag.emit_by_name::<()>("drag-begin", &[&100f64, &100f64]);
        drag.emit_by_name::<()>("drag-update", &[&20f64, &10f64]);
        drag.emit_by_name::<()>("drag-end", &[&20f64, &10f64]);
        assert_eq!(status.tooltip_text().as_ref(), Some(&state));
        assert!(!window.lookup_action("undo").unwrap().is_enabled());
        assert_eq!(std::fs::read(&path).unwrap(), original);
        activate(&window, "edit-image");
        until("Edit enters Move", || {
            named(&window, "edit-image")
                .downcast::<gtk::Button>()
                .unwrap()
                .action_name()
                .as_deref()
                == Some("win.viewer")
        });
        activate(&window, "photography");
        until("Photo Edit opens the inspector", || {
            named(&window, "photo-value-0-0").is_mapped()
        });
    }
    // Use the existing native gesture-signal route and the displayed view to
    // exercise pointer synchronization and Apply.
    let geometry_smoke = || {
        let controllers = canvas.observe_controllers();
        let drag = (0..controllers.n_items())
            .find_map(|i| controllers.item(i).and_downcast::<gtk::GestureDrag>())
            .unwrap();
        for (tool, apply, field) in [
            ("crop", "Apply crop", "geometry-width"),
            ("rotate", "Apply straighten", "Angle (degrees)"),
            ("transform", "Apply transform", "Top left x"),
        ] {
            activate(&window, tool);
            let panel = named(&window, &format!("panel-{tool}"));
            until("geometry allocation", || panel.is_mapped());
            assert!(
                !button(&panel, apply).is_sensitive(),
                "{tool} starts neutral"
            );
            let dimensions = [
                source.snapshot().state.canvas().width,
                source.snapshot().state.canvas().height,
            ];
            let view = canvas.inspection_view();
            let viewport = [f64::from(canvas.width()), f64::from(canvas.height())];
            let rect = view.rect(dimensions, viewport, canvas.scale_factor());
            let start = if tool == "transform" {
                [rect[0], rect[1]]
            } else {
                [rect[0] + rect[2] * 0.25, rect[1] + rect[3] * 0.25]
            };
            let end = [start[0] + rect[2] * 0.2, start[1] + rect[3] * 0.1];
            let perspective = (tool == "transform").then(|| {
                descendants(&panel)
                    .into_iter()
                    .filter_map(|widget| widget.downcast::<gtk::DropDown>().ok())
                    .find(|dropdown| dropdown.tooltip_text().as_deref() == Some("Transform"))
                    .unwrap()
            });
            let original_value = named(&panel, field)
                .downcast::<gtk::SpinButton>()
                .unwrap()
                .value();
            for completion in 0..3 {
                if let Some(mode) = &perspective {
                    mode.set_selected(1);
                }
                let untouched_file = std::fs::read(&path).unwrap();
                drag.emit_by_name::<()>("drag-begin", &[&start[0], &start[1]]);
                // Emitting drag-begin does not establish GTK's private event
                // sequence. Match the input callback's observed origin, then
                // pass offsets to update/end, including the synthetic case.
                let origin = drag.start_point().unwrap_or((0., 0.));
                let offset = [end[0] - origin.0, end[1] - origin.1];
                drag.emit_by_name::<()>("drag-update", &[&offset[0], &offset[1]]);
                assert!(
                    button(&panel, apply).is_sensitive(),
                    "{tool} pointer enables Apply"
                );
                assert_ne!(
                    named(&panel, field)
                        .downcast::<gtk::SpinButton>()
                        .unwrap()
                        .value(),
                    original_value,
                    "{tool}/{field}: view={view:?}, viewport={viewport:?}, rect={rect:?}, \
                     start={start:?}, origin={origin:?}, offset={offset:?}, \
                     document_end={:?}, coordinates={}",
                    view.image_point(end, dimensions, viewport, canvas.scale_factor()),
                    named(&window, "pointer-coordinates")
                        .downcast::<gtk::Label>()
                        .unwrap()
                        .text()
                );
                if completion < 2 {
                    if completion == 0 {
                        key(canvas.upcast_ref(), gdk::Key::Escape);
                    } else {
                        button(&panel, "Cancel").emit_clicked();
                        drag.emit_by_name::<()>("drag-end", &[&offset[0], &offset[1]]);
                    }
                    assert!(!button(&panel, apply).is_sensitive());
                    assert_eq!(
                        named(&panel, field)
                            .downcast::<gtk::SpinButton>()
                            .unwrap()
                            .value(),
                        original_value
                    );
                    assert!(!window.lookup_action("undo").unwrap().is_enabled());
                    assert_eq!(std::fs::read(&path).unwrap(), untouched_file);
                } else {
                    drag.emit_by_name::<()>("drag-end", &[&offset[0], &offset[1]]);
                    for dialog in gtk::Window::list_toplevels()
                        .into_iter()
                        .filter_map(|w| w.downcast::<adw::MessageDialog>().ok())
                        .filter(|w| w.widget_name() == "redo-branch-prompt")
                    {
                        dialog.response("continue");
                    }
                    assert!(window.lookup_action("undo").unwrap().is_enabled());
                    activate(&window, "save");
                    until("saved pointer geometry", || {
                        status.text().ends_with("Saved")
                    });
                    let worker::Opened::Editable(changed) = worker::open(&path, &cancel).unwrap()
                    else {
                        panic!("geometry readback")
                    };
                    if tool == "transform" {
                        assert_ne!(
                            changed.selected_layer().unwrap().transform,
                            source.selected_layer().unwrap().transform
                        );
                        assert_eq!(
                            changed.selected_layer().unwrap().id,
                            source.selected_layer().unwrap().id
                        );
                    } else {
                        assert_ne!(
                            [
                                changed.snapshot().state.canvas().width,
                                changed.snapshot().state.canvas().height,
                            ],
                            dimensions
                        );
                    }
                    activate(&window, "undo");
                    assert!(
                        !window.lookup_action("undo").unwrap().is_enabled(),
                        "single geometry commit"
                    );
                    activate(&window, "save");
                    until("saved pointer undo", || status.text().ends_with("Saved"));
                    let worker::Opened::Editable(restored) = worker::open(&path, &cancel).unwrap()
                    else {
                        panic!("geometry undo readback")
                    };
                    assert_eq!(
                        [
                            restored.snapshot().state.canvas().width,
                            restored.snapshot().state.canvas().height,
                        ],
                        dimensions
                    );
                    assert_eq!(
                        (
                            restored.snapshot().state.canvas().dpi_x,
                            restored.snapshot().state.canvas().dpi_y,
                        ),
                        (
                            source.snapshot().state.canvas().dpi_x,
                            source.snapshot().state.canvas().dpi_y,
                        )
                    );
                    assert_eq!(
                        restored.selected_layer().unwrap().transform,
                        source.selected_layer().unwrap().transform
                    );
                }
            }
        }
    };
    activate(&window, "sampler");
    let sampler = named(&window, "panel-sampler");
    named(&sampler, "Sample x (document px)")
        .downcast::<gtk::SpinButton>()
        .unwrap()
        .set_value(7.);
    named(&sampler, "Sample y (document px)")
        .downcast::<gtk::SpinButton>()
        .unwrap()
        .set_value(9.);
    assert!(named(&window, "pointer-coordinates")
        .downcast::<gtk::Label>()
        .unwrap()
        .text()
        .contains("x 7 y 9 ·"));
    assert!(!button(&sampler, "Sample / Pin / Remove").is_sensitive());
    let guide_menu = named(&window, "image-guides")
        .downcast::<gtk::MenuButton>()
        .unwrap();
    activate(&window, "photography");
    let exposure = named(&window, "photo-value-0-0");
    until("Photo Edit mapped before Guides", || exposure.is_mapped());
    activate(&window, "guides");
    until("Guides mapped over Photo Edit", || {
        named(&window, "panel-guides").is_mapped()
    });
    assert!(exposure.is_mapped());
    assert_eq!(exposure, named(&window, "photo-value-0-0"));
    guide_menu.popdown();
    activate(&window, "crop");
    let crop = named(&window, "panel-crop");
    until("Crop mapped before Guides", || crop.is_mapped());
    let crop_parent = crop.parent().unwrap();
    guide_menu.popup();
    until("Guides mapped over Crop", || {
        named(&window, "panel-guides").is_mapped()
    });
    assert!(crop.is_mapped());
    assert_eq!(crop.parent().as_ref(), Some(&crop_parent));
    guide_menu.popdown();
    let crop_width = named(&crop, "geometry-width")
        .downcast::<gtk::SpinButton>()
        .unwrap();
    let original_width = crop_width.value();
    let width = original_width - 1.;
    crop_width.set_value(width);
    assert!(button(&crop, "Apply crop").is_sensitive());
    guide_menu.popup();
    until("direct Guides preserves the in-flight Crop", || {
        guide_menu.popover().unwrap().is_mapped()
    });
    assert_eq!(crop_width.value(), width);
    assert!(button(&crop, "Apply crop").is_sensitive());
    guide_menu.popdown();

    let search_guides = || {
        activate(&window, "search");
        let search = gtk::Window::list_toplevels()
            .into_iter()
            .filter_map(|widget| widget.downcast::<gtk::Window>().ok())
            .find(|window| window.title().as_deref() == Some("Search editor actions"))
            .unwrap();
        until("modal Search deactivates the editor", || {
            search.is_active() && !window.is_active()
        });
        let entry = descendants(search.upcast_ref())
            .into_iter()
            .find_map(|widget| widget.downcast::<gtk::SearchEntry>().ok())
            .unwrap();
        entry.set_text("Guides");
        entry.emit_by_name::<()>("activate", &[]);
        until("Search Actions maps Guides over Crop", || {
            guide_menu.popover().unwrap().is_mapped()
        });
        assert!(crop.is_mapped());
        assert_eq!(crop.parent().as_ref(), Some(&crop_parent));
    };
    search_guides();
    assert_eq!(crop_width.value(), original_width);
    assert!(!button(&crop, "Apply crop").is_sensitive());
    assert!(!window.lookup_action("undo").unwrap().is_enabled());
    guide_menu.popdown();

    crop_width.set_value(width);
    button(&crop, "Apply crop").emit_clicked();
    until("Crop renders its committed width and settles", || {
        !button(&crop, "Apply crop").is_sensitive()
            && canvas
                .texture()
                .is_some_and(|texture| texture.width() == width as i32)
    });
    search_guides();
    assert_eq!(crop_width.value(), width);
    assert!(!button(&crop, "Apply crop").is_sensitive());
    assert!(window.lookup_action("undo").unwrap().is_enabled());
    guide_menu.popdown();
    activate(&window, "undo");
    until("Undo restores original canvas", || {
        canvas
            .texture()
            .is_some_and(|texture| texture.width() == original_width as i32)
    });
    activate(&window, "navigate");
    guide_menu.popup();
    let navigate = named(&window, "panel-guides");
    let guide_details = named(&navigate, "session-guides-details")
        .downcast::<gtk::Expander>()
        .unwrap();
    guide_details.set_expanded(true);
    until("guide fields mapped", || {
        named(&navigate, "Guide position (document px)").is_mapped()
    });
    named(&navigate, "Guide position (document px)")
        .downcast::<gtk::SpinButton>()
        .unwrap()
        .set_value(8.);
    button(&navigate, "Add guide").emit_clicked();
    let guides = named(&navigate, "session-guides")
        .downcast::<gtk::DropDown>()
        .unwrap();
    assert_eq!(guides.model().unwrap().n_items(), 1);
    let position = named(&navigate, "Guide position (document px)")
        .downcast::<gtk::SpinButton>()
        .unwrap();
    position.set_value(10.);
    button(&navigate, "Update selected guide").emit_clicked();
    let guide_text = || {
        guides
            .model()
            .unwrap()
            .item(0)
            .unwrap()
            .downcast::<gtk::StringObject>()
            .unwrap()
            .string()
    };
    assert!(guide_text().contains("10 px"));
    guide_menu.popdown();
    until("Guides popover closed", || !navigate.is_mapped());
    canvas.grab_focus();
    key(canvas.upcast_ref(), gdk::Key::Right);
    assert!(guide_text().contains("11 px"));
    let rulers = descendants(&navigate)
        .into_iter()
        .filter_map(|w| w.downcast::<gtk::CheckButton>().ok())
        .find(|w| w.label().as_deref() == Some("Session rulers / guides"))
        .unwrap();
    rulers.set_active(true);
    let dimensions = [
        source.snapshot().state.canvas().width,
        source.snapshot().state.canvas().height,
    ];
    let rect = canvas.inspection_view().rect(
        dimensions,
        [canvas.width() as f64, canvas.height() as f64],
        canvas.scale_factor(),
    );
    let x = rect[0] + 11. / dimensions[0] as f64 * rect[2];
    let y = rect[1] + rect[3] / 2.;
    let offset = 3. / dimensions[0] as f64 * rect[2];
    let controllers = canvas.observe_controllers();
    let drag = (0..controllers.n_items())
        .find_map(|i| controllers.item(i).and_downcast::<gtk::GestureDrag>())
        .unwrap();
    drag.emit_by_name::<()>("drag-begin", &[&x, &y]);
    // Synthetic gestures do not supply GTK's private start_point.
    drag.emit_by_name::<()>("drag-update", &[&(x + offset), &y]);
    drag.emit_by_name::<()>("drag-end", &[&offset, &0f64]);
    assert!(guide_text().contains("14 px"));
    key(canvas.upcast_ref(), gdk::Key::Delete);
    assert_eq!(guides.model().unwrap().n_items(), 0);
    button(&navigate, "Add guide").emit_clicked();
    button(&navigate, "Remove selected guide").emit_clicked();
    assert_eq!(guides.model().unwrap().n_items(), 0);
    assert_eq!(std::fs::read(&path).unwrap(), original);
    assert!(!window.lookup_action("undo").unwrap().is_enabled());
    activate(&window, "photography");
    activate(&window, "curves");
    let curve_section = || {
        named(&window, "photo-section-curves")
            .downcast::<gtk::Expander>()
            .unwrap()
    };
    assert!(curve_section().is_expanded());
    for scope in 0..3 {
        named(&window, "curve-scope")
            .downcast::<gtk::DropDown>()
            .unwrap()
            .set_selected(scope);
        for channel in 0..4 {
            let channel_name = format!("curve-channel-{channel}");
            named(&window, &channel_name)
                .downcast::<gtk::ToggleButton>()
                .unwrap()
                .set_active(true);
            assert!(named(&window, &channel_name)
                .downcast::<gtk::ToggleButton>()
                .unwrap()
                .is_active());
            let mut settled_plot = None;
            until("inline curve graph allocated", || {
                let plot = named(&window, "curve-canvas");
                let width = plot.width();
                if !plot.is_mapped()
                    || width <= 0
                    || plot.height() != (width * 3 / 4).clamp(180, 210)
                {
                    return false;
                }
                settled_plot = Some(plot);
                true
            });
            let plot = settled_plot.unwrap();
            assert!(plot.width() <= 280);
            assert_eq!(plot.height(), (plot.width() * 3 / 4).clamp(180, 210));
            assert!(plot.is_ancestor(&curve_section()));
            assert!(!window.lookup_action("undo").unwrap().is_enabled());
        }
    }
    let plot = named(&window, "curve-canvas");
    let summary = named(&window, "curve-selection-summary")
        .downcast::<gtk::Label>()
        .unwrap();
    let original_point = summary.text();
    let controllers = plot.observe_controllers();
    let keys = (0..controllers.n_items())
        .find_map(|i| {
            controllers
                .item(i)
                .and_downcast::<gtk::EventControllerKey>()
        })
        .unwrap();
    let drag = (0..controllers.n_items())
        .find_map(|i| controllers.item(i).and_downcast::<gtk::GestureDrag>())
        .unwrap();
    let stamp = canvas.published_stamp();
    let args: [&dyn glib::value::ToValue; 3] =
        [&gdk::Key::Up, &111u32, &gdk::ModifierType::empty()];
    assert!(keys.emit_by_name::<bool>("key-pressed", &args));
    assert_ne!(summary.text(), original_point);
    assert!(key(&plot, gdk::Key::Escape));
    assert!(keys.emit_by_name::<bool>("key-pressed", &args));
    keys.emit_by_name::<()>("key-released", &args);
    assert_eq!(summary.text(), original_point);
    let x = 24.;
    let y = f64::from(plot.height() - 16);
    drag.emit_by_name::<()>("drag-begin", &[&x, &y]);
    assert!(key(&plot, gdk::Key::Escape));
    drag.emit_by_name::<()>("drag-update", &[&10f64, &-10f64]);
    drag.emit_by_name::<()>("drag-end", &[&10f64, &-10f64]);
    assert_eq!(summary.text(), original_point);
    assert_eq!(canvas.published_stamp(), stamp);
    assert!(!window.lookup_action("undo").unwrap().is_enabled());
    let visibility = window.lookup_action("curve-visibility").unwrap();
    activate(&window, "curve-visibility");
    assert!(!curve_section().is_expanded());
    assert_eq!(
        visibility.state().and_then(|state| state.get()),
        Some(false)
    );
    activate(&window, "curve-visibility");
    assert!(curve_section().is_expanded());
    assert_eq!(visibility.state().and_then(|state| state.get()), Some(true));
    assert!(descendants(window.upcast_ref())
        .iter()
        .all(|widget| !matches!(
            widget.widget_name().as_str(),
            "curve-instrument" | "instrument-dock" | "image-curves"
        )));
    until("reference ready", || {
        window.lookup_action("wipe").unwrap().is_enabled()
    });
    let original_pixels = pixels(&canvas.texture().unwrap());
    let exposure = named(&window, "photo-value-0-0")
        .downcast::<gtk::SpinButton>()
        .unwrap();
    exposure.set_value(1.25);
    exposure.emit_by_name::<()>("activate", &[]);
    let branch = gtk::Window::list_toplevels()
        .into_iter()
        .filter_map(|widget| widget.downcast::<adw::MessageDialog>().ok())
        .find(|dialog| dialog.widget_name() == "redo-branch-prompt")
        .expect("exposure replaces the undone Crop history");
    assert!(!branch.has_css_class("error"));
    branch.response("continue");
    until("distinct edited comparison pixels", || {
        pixels(&canvas.texture().unwrap()) != original_pixels
    });
    activate(&window, "wipe");
    let toggle = named(&window, "comparison-toggle")
        .downcast::<gtk::ToggleButton>()
        .unwrap();
    assert!(toggle.is_active());
    assert!(!descendants(window.upcast_ref())
        .iter()
        .any(|w| w.widget_name() == "wipe-percent"));
    let grip = named(&window, "comparison-wipe-grip");
    assert!(grip.is_mapped() && grip.is_focusable());
    let popover = descendants(&grip)
        .into_iter()
        .find_map(|w| w.downcast::<gtk::Popover>().ok())
        .unwrap();
    let observed = || {
        let controllers = grip.observe_controllers();
        format!(
            "grip mapped={} realized={} size={}x{} focus={}; window focus={:?} surface={:?}; \
             key controllers={:?}; popover mapped={} realized={} size={}x{}",
            grip.is_mapped(),
            grip.is_realized(),
            grip.width(),
            grip.height(),
            grip.has_focus(),
            gtk::prelude::GtkWindowExt::focus(&window).map(|w| w.widget_name()),
            window.surface().map(|s| s.is_mapped()),
            (0..controllers.n_items())
                .filter_map(|i| controllers
                    .item(i)
                    .and_downcast::<gtk::EventControllerKey>())
                .map(|c| c.propagation_phase())
                .collect::<Vec<_>>(),
            popover.is_mapped(),
            popover.is_realized(),
            popover.width(),
            popover.height()
        )
    };
    until_observed(
        "wipe grip allocated",
        || grip.is_mapped() && grip.width() > 0 && grip.height() > 0,
        observed,
    );
    assert!(grip.grab_focus(), "{}", observed());
    until_observed("wipe grip focused", || grip.has_focus(), observed);
    assert!(
        key(&grip, gdk::Key::Menu),
        "Menu reaches a registered handler: {}",
        observed()
    );
    until_observed("handle orientation menu", || popover.is_mapped(), observed);
    let orientation = named(&popover, "wipe-orientation")
        .downcast::<gtk::DropDown>()
        .unwrap();
    orientation.set_selected(1);
    popover.popdown();
    until("comparison popup closed", || !popover.is_mapped());
    assert!(key(&grip, gdk::Key::End), "End is handled");
    assert!(grip.tooltip_text().unwrap().contains("100"));
    assert!(key(&grip, gdk::Key::Home), "Home is handled");
    assert!(grip.tooltip_text().unwrap().contains("0"));
    let controllers = grip.observe_controllers();
    let drag = (0..controllers.n_items())
        .find_map(|i| controllers.item(i).and_downcast::<gtk::GestureDrag>())
        .unwrap();
    // Await live paint publication at both endpoints before using their
    // pixels as the exact reference for rapid divider motion.
    let paintable = gtk::WidgetPaintable::new(Some(&canvas));
    let endpoint_started = Instant::now();
    until("edited endpoint paint settles", || {
        endpoint_started.elapsed() >= Duration::from_millis(100)
    });
    let current_texture = pixels(&canvas.texture().unwrap());
    let stamp = canvas.published_stamp();
    let view = canvas.inspection_view();
    let state = status.tooltip_text();
    let history = window.lookup_action("undo").unwrap().is_enabled();
    until("live edited canvas snapshot available", || {
        canvas_pixels(&window, &canvas, &paintable).is_some()
    });
    let after = canvas_pixels(&window, &canvas, &paintable).unwrap();
    key(&grip, gdk::Key::End);
    until("opening side publishes", || {
        canvas_pixels(&window, &canvas, &paintable).is_some_and(|p| p != after)
    });
    let before = canvas_pixels(&window, &canvas, &paintable).unwrap();
    key(&grip, gdk::Key::Home);
    until("edited side publishes", || {
        canvas_pixels(&window, &canvas, &paintable)
            .is_some_and(|p| horizontal_wipe_matches(&p, &before, &after, 0.))
    });
    let overlay = canvas.parent().unwrap();
    let grip_origin = grip
        .compute_point(&overlay, &gtk::graphene::Point::zero())
        .unwrap();
    drag.emit_by_name::<()>("drag-begin", &[&0f64, &0f64]);
    for position in [0.125, 0.25, 0.375, 0.5, 0.625, 0.75, 0.875, 1., 0.] {
        let local_origin = grip
            .compute_point(&overlay, &gtk::graphene::Point::zero())
            .unwrap();
        let local_y =
            f64::from(canvas.height()) * position - f64::from(local_origin.y() - grip_origin.y());
        drag.emit_by_name::<()>("drag-update", &[&0f64, &local_y]);
        until_observed(
            "rapid wipe preserves side pixels",
            || {
                canvas_pixels(&window, &canvas, &paintable)
                    .is_some_and(|p| horizontal_wipe_matches(&p, &before, &after, position))
            },
            || {
                let mut mismatches = Vec::new();
                let mut max_delta = 0;
                if let Some(actual) = canvas_pixels(&window, &canvas, &paintable) {
                    let edge = actual.1 as f64 * position;
                    for y in 5..actual.1 - 5 {
                        if (y as f64 - edge).abs() <= 5. {
                            continue;
                        }
                        let reference = if (y as f64) < edge { &before } else { &after };
                        for x in 0..actual.0 {
                            let at = ((y * actual.0 + x) * 4) as usize;
                            let a = &actual.2[at..at + 4];
                            let b = &reference.2[at..at + 4];
                            max_delta = max_delta
                                .max(a.iter().zip(b).map(|(a, b)| a.abs_diff(*b)).max().unwrap());
                            if a != b && mismatches.len() < 8 {
                                mismatches.push((x, y, a.to_vec(), b.to_vec()));
                            }
                        }
                    }
                }
                format!(
                    "position={position} grip={:?} canvas={}x{} local_y={local_y} origin={grip_origin:?} current_origin={local_origin:?} max_delta={max_delta} first_mismatches={mismatches:?}",
                    grip.tooltip_text(),
                    canvas.width(),
                    canvas.height()
                )
            },
        );
        assert_eq!(
            canvas.published_stamp(),
            stamp,
            "wipe must not schedule image work"
        );
        assert_eq!(canvas.inspection_view(), view);
        assert_eq!(pixels(&canvas.texture().unwrap()), current_texture);
        assert_eq!(status.tooltip_text(), state, "wipe does not edit");
        assert_eq!(window.lookup_action("undo").unwrap().is_enabled(), history);
    }
    drag.emit_by_name::<()>("drag-end", &[&0f64, &0f64]);
    drag.emit_by_name::<()>("drag-begin", &[&0f64, &0f64]);
    drag.emit_by_name::<()>("drag-update", &[&0f64, &100f64]);
    assert!(!grip.tooltip_text().unwrap().contains("· 0%"));
    drag.emit_by_name::<()>("cancel", &[&None::<gdk::EventSequence>]);
    assert!(grip.tooltip_text().unwrap().contains("· 0%"));
    assert_eq!(std::fs::read(&path).unwrap(), original);
    activate(&window, "wipe");
    until("comparison off restores edited view", || {
        canvas_pixels(&window, &canvas, &paintable)
            .is_some_and(|p| horizontal_wipe_matches(&p, &before, &after, 0.))
    });
    let history_cursor = || {
        named(&window, "history-states")
            .downcast::<gtk::ListBox>()
            .unwrap()
            .selected_row()
            .unwrap()
            .index()
    };
    let committed_cursor = history_cursor();
    let live_exposure = || {
        named(&window, "photo-value-0-0")
            .downcast::<gtk::SpinButton>()
            .unwrap()
    };
    let exposure = live_exposure();
    assert_eq!(exposure.value(), 1.25);
    exposure.set_text("2.0");
    assert_eq!(exposure.text(), "2.0");
    assert_eq!(history_cursor(), committed_cursor);
    assert!(key(exposure.upcast_ref(), gdk::Key::Escape));
    let exposure = live_exposure();
    assert_eq!(exposure.value(), 1.25);
    assert_eq!(exposure.text(), "1.25");
    assert_eq!(history_cursor(), committed_cursor);
    assert!(window.lookup_action("undo").unwrap().is_enabled());
    let edited_stamp = canvas.published_stamp();
    activate(&window, "undo");
    assert!(!window.lookup_action("undo").unwrap().is_enabled());
    until("Undo restores the pre-Exposure preview", || {
        canvas.published_stamp() > edited_stamp
    });
    geometry_smoke();
    // Restore a dirty cursor for the close check without saving over the fixture.
    activate(&window, "redo");
    assert!(status.text().ends_with("Unsaved"));
    window.close();
    until("owned dirty close", || {
        for w in gtk::Window::list_toplevels() {
            if let Ok(d) = w.downcast::<adw::MessageDialog>() {
                d.response("discard");
            }
        }
        app.windows().is_empty()
    });
    transparent_wipe_stress(&app, &path);
    app.quit();
    std::fs::remove_file(path).unwrap();
}

fn transparent_wipe_stress(app: &adw::Application, other: &std::path::Path) {
    let stem = format!("t094-wipe-{}", std::process::id());
    let png = std::env::temp_dir().join(format!("{stem}.png"));
    let project = png.with_extension("vlys");
    let (width, height) = (384, 320);
    let rgba = (0..height)
        .flat_map(|y| {
            (0..width).flat_map(move |x| {
                [
                    64,
                    96,
                    144,
                    if x < 128 {
                        0
                    } else if y < 160 {
                        128
                    } else {
                        255
                    },
                ]
            })
        })
        .collect::<Vec<u8>>();
    gdk::MemoryTexture::new(
        width,
        height,
        gdk::MemoryFormat::R8g8b8a8,
        &glib::Bytes::from_owned(rgba),
        width as usize * 4,
    )
    .save_to_png(&png)
    .unwrap();
    let cancel = visualysium_core::CancelToken::default();
    let worker::Opened::Editable(source) = worker::open(&png, &cancel).unwrap() else {
        panic!("transparent PNG");
    };
    visualysium_formats::save_native(
        &source.document.capture_project().unwrap(),
        &project,
        &Default::default(),
        &cancel,
    )
    .unwrap();
    let window = visualysium_desktop::create_window(app);
    window.present();
    let open = |path: &std::path::Path| {
        gtk::prelude::WidgetExt::activate_action(
            &window,
            "win.open-file",
            Some(&gio::File::for_path(path).uri().to_variant()),
        )
        .unwrap();
    };
    open(&project);
    let canvas = named(&window, "editor-canvas")
        .downcast::<Canvas>()
        .unwrap();
    let status = named(&window, "document-status")
        .downcast::<gtk::Label>()
        .unwrap();
    until("transparent project ready", || {
        canvas.texture().is_some() && status.text().ends_with("Saved")
    });
    activate(&window, "photography");
    let exposure = named(&window, "photo-value-0-0")
        .downcast::<gtk::SpinButton>()
        .unwrap();
    let stamp = canvas.published_stamp();
    exposure.set_value(1.25);
    exposure.emit_by_name::<()>("activate", &[]);
    until("transparent edit publishes", || {
        canvas.published_stamp() > stamp && status.text().ends_with("Unsaved")
    });
    let cursor = || {
        named(&window, "history-states")
            .downcast::<gtk::ListBox>()
            .unwrap()
            .selected_row()
            .unwrap()
            .index()
    };
    let history = cursor();
    let dirty = status.tooltip_text();
    let paintable = gtk::WidgetPaintable::new(Some(&canvas));
    let grip = named(&window, "comparison-wipe-grip");
    activate(&window, "wipe");
    let popover = descendants(&grip)
        .into_iter()
        .find_map(|w| w.downcast::<gtk::Popover>().ok())
        .unwrap();
    named(&popover, "wipe-orientation")
        .downcast::<gtk::DropDown>()
        .unwrap()
        .set_selected(1);
    let controllers = grip.observe_controllers();
    let drag = (0..controllers.n_items())
        .find_map(|index| controllers.item(index).and_downcast::<gtk::GestureDrag>())
        .unwrap();
    for fit in [true, false] {
        if fit {
            activate(&window, "fit");
        } else {
            activate(&window, "zoom-400");
            let view = canvas.inspection_view();
            activate(&window, "pan-right");
            assert_ne!(canvas.inspection_view(), view);
        }
        assert_eq!(canvas.inspection_view().fit, fit);
        until("comparison reference ready", || {
            grip.is_mapped()
                && grip.height() > 0
                && window.lookup_action("wipe").unwrap().is_enabled()
        });
        key(&grip, gdk::Key::Home);
        let started = Instant::now();
        until("edited endpoint settles", || {
            started.elapsed() >= Duration::from_millis(120)
                && canvas_pixels(&window, &canvas, &paintable).is_some()
        });
        let after = canvas_pixels(&window, &canvas, &paintable).unwrap();
        assert!(key(&grip, gdk::Key::End));
        assert!(grip.tooltip_text().unwrap().contains("· 100%"));
        until("transparent original endpoint", || {
            canvas_pixels(&window, &canvas, &paintable).is_some_and(|pixels| pixels != after)
        });
        let before = canvas_pixels(&window, &canvas, &paintable).unwrap();
        let stamp = canvas.published_stamp();
        let overlay = canvas.parent().unwrap();
        let point = || {
            grip.compute_point(&overlay, &gtk::graphene::Point::zero())
                .unwrap()
        };
        let reversals = [0.95, 0.05, 0.85, 0.15, 0.75, 0.25, 0.625];
        let verify_fraction = |fraction| {
            until(
                &format!("transparent wipe paints {fraction} (fit={fit})"),
                || {
                    canvas_pixels(&window, &canvas, &paintable).is_some_and(|pixels| {
                        horizontal_wipe_matches(&pixels, &before, &after, fraction)
                    })
                },
            );
        };
        for paint_each_reversal in [true, false] {
            let start_fraction = 1.;
            assert!(key(&grip, gdk::Key::End));
            verify_fraction(start_fraction);
            let origin = point();
            drag.emit_by_name::<()>("drag-begin", &[&0f64, &0f64]);
            for fraction in reversals {
                let overlay_delta = (fraction - start_fraction) * f64::from(canvas.height());
                let local_delta = overlay_delta - f64::from(point().y() - origin.y());
                drag.emit_by_name::<()>("drag-update", &[&0f64, &local_delta]);
                if paint_each_reversal {
                    verify_fraction(fraction);
                }
            }
            drag.emit_by_name::<()>("drag-end", &[&0f64, &0f64]);
            verify_fraction(*reversals.last().unwrap());
        }
        if fit {
            let bounds = canvas.inspection_view().rect(
                [width as u32, height as u32],
                [f64::from(after.0), f64::from(after.1)],
                canvas.scale_factor(),
            );
            let mut checker = std::collections::BTreeSet::new();
            for y in (bounds[1] + 12.) as i32..(bounds[1] + bounds[3] - 12.) as i32 {
                let x = (bounds[0] + bounds[2] / 6.) as i32;
                let index = ((y * after.0 + x) * 4) as usize;
                assert_eq!(&before.2[index..index + 4], &after.2[index..index + 4]);
                checker.insert(after.2[index..index + 4].to_vec());
            }
            assert!(
                checker.len() >= 2,
                "transparent stripe exposes both checker tones"
            );
        }
        assert_eq!(canvas.published_stamp(), stamp);
        assert_eq!(cursor(), history);
        assert_eq!(status.tooltip_text(), dirty);
    }
    let view = canvas.inspection_view();
    let saved_wipe = grip.tooltip_text();
    open(other);
    let prompt = gtk::Window::list_toplevels()
        .into_iter()
        .filter_map(|widget| widget.downcast::<adw::MessageDialog>().ok())
        .find(|dialog| dialog.is_mapped() && dialog.widget_name() == "replacement-prompt")
        .unwrap();
    assert_eq!(prompt.default_response().as_deref(), Some("cancel"));
    assert_eq!(prompt.close_response(), "cancel");
    prompt.close();
    until("cancel retains the dirty document and wipe", || {
        !prompt.is_mapped() && status.text().ends_with("Unsaved") && grip.is_mapped()
    });
    assert_eq!(canvas.inspection_view(), view);
    assert_eq!(grip.tooltip_text(), saved_wipe);
    assert_eq!(status.tooltip_text(), dirty);
    assert_eq!(cursor(), history);

    let toggle = named(&window, "edit-image")
        .downcast::<gtk::Button>()
        .unwrap();
    let before = named(&window, "comparison-before-chip");
    let after = named(&window, "comparison-after-chip");
    toggle.emit_clicked();
    until("Viewer resets comparison overlays", || {
        toggle.action_name().as_deref() == Some("win.edit-image")
            && !grip.is_mapped()
            && !before.is_mapped()
            && !after.is_mapped()
    });
    assert!(!window.lookup_action("wipe").unwrap().is_enabled());
    toggle.emit_clicked();
    until("Editor starts in Normal", || {
        toggle.action_name().as_deref() == Some("win.viewer")
            && !grip.is_mapped()
            && !before.is_mapped()
            && !after.is_mapped()
    });
    activate(&window, "wipe");
    until("new wipe is centered", || {
        grip.is_mapped()
            && grip
                .tooltip_text()
                .is_some_and(|text| text.contains("· 50%"))
    });
    activate(&window, "photography");
    assert_eq!(cursor(), history);
    assert_eq!(status.tooltip_text(), dirty);
    window.close();
    until("wipe documents close", || {
        for top in gtk::Window::list_toplevels() {
            if let Ok(dialog) = top.downcast::<adw::MessageDialog>() {
                dialog.response("discard");
            }
        }
        app.windows().is_empty()
    });
    std::fs::remove_file(png).unwrap();
    std::fs::remove_file(project).unwrap();
}
