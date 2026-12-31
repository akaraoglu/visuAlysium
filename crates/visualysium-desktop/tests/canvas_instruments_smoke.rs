//! Developer-owned native smoke. Execute only on the Lead's owned display.
use adw::prelude::*;
use gtk::{gdk, gio, glib};
use std::time::{Duration, Instant};
use visualysium_desktop::{canvas::Canvas, worker};

trait StepperEntryExt {
    fn value(&self) -> f64;
    fn set_value(&self, v: f64);
}
impl StepperEntryExt for gtk::Entry {
    fn value(&self) -> f64 {
        visualysium_desktop::workspace::stepper_value(self).unwrap()
    }
    fn set_value(&self, v: f64) {
        assert!(visualysium_desktop::workspace::set_stepper_value(self, v));
    }
}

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
        canvas.texture().is_some()
            && status.text().contains('×')
            && status.tooltip_text().as_deref() == Some("Project saved")
    });
    let histogram = named(&window, "image-histogram")
        .downcast::<gtk::ToggleButton>()
        .unwrap();
    assert!(histogram.grab_focus());
    histogram.emit_clicked();
    let histogram_card = named(&window, "info-histogram-card");
    until("direct Histogram toggle shows the readout", || {
        histogram_card.is_mapped() && histogram.is_active() && histogram.has_focus()
    });
    histogram.emit_clicked();
    until("Histogram hides without moving focus", || {
        !histogram_card.is_mapped() && !histogram.is_active() && histogram.has_focus()
    });
    let properties = named(&window, "image-properties-toggle")
        .downcast::<gtk::ToggleButton>()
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
        .downcast::<gtk::Entry>()
        .unwrap()
        .set_value(4.);
    named(&crop, "geometry-width")
        .downcast::<gtk::Entry>()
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
            .downcast::<gtk::Entry>()
            .unwrap()
            .set_value(value);
        let state = status.tooltip_text().unwrap();
        activate(&window, "viewer");
        let prompt = gtk::Window::list_toplevels()
            .into_iter()
            .filter_map(|w| w.downcast::<adw::MessageDialog>().ok())
            .find(|d| d.widget_name() == "draft-prompt")
            .unwrap();
        assert_eq!(
            prompt.heading().as_deref(),
            Some("Finish the current edit?")
        );
        assert_eq!(prompt.default_response().as_deref(), Some("keep"));
        assert_eq!(prompt.close_response(), "keep");
        assert!(prompt.has_response("apply"));
        assert!(panel.is_mapped());
        button(&prompt, "Discard Preview").emit_clicked();
        until("View clears geometry overlay", || {
            !panel.is_mapped() && draft_strip_is_clear(&window) == Some(true)
        });
        key(canvas.upcast_ref(), gdk::Key::Return);
        key(canvas.upcast_ref(), gdk::Key::Right);
        let controllers = canvas.observe_controllers();
        let drag = (0..controllers.n_items())
            .filter_map(|i| controllers.item(i).and_downcast::<gtk::GestureDrag>())
            .find(|drag| drag.button() != gdk::BUTTON_SECONDARY)
            .unwrap();
        drag.emit_by_name::<()>("drag-begin", &[&100f64, &100f64]);
        drag.emit_by_name::<()>("drag-update", &[&20f64, &10f64]);
        drag.emit_by_name::<()>("drag-end", &[&20f64, &10f64]);
        assert_eq!(status.tooltip_text().as_ref(), Some(&state));
        assert!(!window.lookup_action("undo").unwrap().is_enabled());
        assert_eq!(std::fs::read(&path).unwrap(), original);
        activate(&window, "edit-image");
        until("Edit enters Move", || {
            named(&window, "workspace-back")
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
            .filter_map(|i| controllers.item(i).and_downcast::<gtk::GestureDrag>())
            .find(|drag| drag.button() != gdk::BUTTON_SECONDARY)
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
                .downcast::<gtk::Entry>()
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
                        .downcast::<gtk::Entry>()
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
                            .downcast::<gtk::Entry>()
                            .unwrap()
                            .value(),
                        original_value
                    );
                    assert!(!window.lookup_action("undo").unwrap().is_enabled());
                    assert_eq!(std::fs::read(&path).unwrap(), untouched_file);
                } else {
                    drag.emit_by_name::<()>("drag-end", &[&offset[0], &offset[1]]);
                    // Cycle 12 staging contract: pointer release MUST NOT auto-commit geometry!
                    // Frame/handles/angle remain visibly staged until Apply is clicked.
                    assert!(
                        !window.lookup_action("undo").unwrap().is_enabled(),
                        "{tool} must NOT auto-commit on pointer release"
                    );
                    assert!(
                        button(&panel, apply).is_sensitive(),
                        "{tool} stays staged after pointer release until explicit Apply"
                    );
                    button(&panel, apply).emit_clicked();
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
                    } else if tool == "rotate" {
                        // Straighten defaults to Auto-fill (keep size): MUST NOT shrink the image!
                        assert_eq!(
                            [
                                changed.snapshot().state.canvas().width,
                                changed.snapshot().state.canvas().height,
                            ],
                            dimensions,
                            "Straighten Auto-fill must preserve exact dimensions without shrinking"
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
    for removed in [
        "sampler",
        "brush",
        "eraser",
        "gradient",
        "clone",
        "heal",
        "text",
        "curve-visibility",
        "browser-metadata",
    ] {
        assert!(
            window.lookup_action(removed).is_none(),
            "removed action {removed} must stay absent"
        );
    }
    assert!(
        window.lookup_action("guides").is_none()
            && descendants(window.upcast_ref()).iter().all(|w| ![
                "image-guides",
                "panel-guides",
                "session-guides"
            ]
            .contains(&w.widget_name().as_str())),
        "Session Guides feature must be completely removed"
    );
    activate(&window, "photography");
    let exposure = named(&window, "photo-value-0-0");
    until("Photo Edit mapped", || exposure.is_mapped());
    // Crop retains its local composition guide selector even though Session Guides is dropped.
    activate(&window, "crop");
    let crop = named(&window, "panel-crop");
    until("Crop mapped with local Crop guides", || {
        crop.is_mapped()
            && descendants(&crop).iter().any(|w| {
                w.downcast_ref::<gtk::Label>()
                    .is_some_and(|l| l.text() == "Crop guides")
            })
    });
    let crop_width = named(&crop, "geometry-width")
        .downcast::<gtk::Entry>()
        .unwrap();
    let original_width = crop_width.value();
    let width = original_width - 1.;
    crop_width.set_value(width);
    button(&crop, "Apply crop").emit_clicked();
    until("Crop renders its committed width and settles", || {
        !button(&crop, "Apply crop").is_sensitive()
            && canvas
                .texture()
                .is_some_and(|texture| texture.width() == width as i32)
    });
    assert!(window.lookup_action("undo").unwrap().is_enabled());
    activate(&window, "undo");
    until("Undo restores original canvas", || {
        canvas
            .texture()
            .is_some_and(|texture| texture.width() == original_width as i32)
    });
    activate(&window, "navigate");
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
    assert!(window.lookup_action("curve-visibility").is_none());
    assert!(curve_section().is_expanded());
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
        .downcast::<gtk::Entry>()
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
    let popup = || {
        descendants(window.upcast_ref())
            .into_iter()
            .find(|w| w.widget_name() == "workspace-context-menu")
            .and_downcast::<gtk::PopoverMenu>()
    };
    assert!(popup().is_none());
    let observed = || {
        let controllers = grip.observe_controllers();
        let toplevels: Vec<_> = gtk::Window::list_toplevels()
            .into_iter()
            .filter_map(|w| w.downcast::<gtk::Window>().ok())
            .map(|w| {
                format!(
                    "{}(mapped={},active={})",
                    w.widget_name(),
                    w.is_mapped(),
                    w.is_active()
                )
            })
            .collect();
        format!(
            "grip mapped={} realized={} size={}x{} focus={}; win_active={} toplevels={:?} window focus={:?} surface={:?}; \
             key controllers={:?}; popover mapped={:?}",
            grip.is_mapped(),
            grip.is_realized(),
            grip.width(),
            grip.height(),
            grip.has_focus(),
            window.is_active(),
            toplevels,
            gtk::prelude::GtkWindowExt::focus(&window).map(|w| w.widget_name()),
            window.surface().map(|s| s.is_mapped()),
            (0..controllers.n_items())
                .filter_map(|i| controllers
                    .item(i)
                    .and_downcast::<gtk::EventControllerKey>())
                .map(|c| c.propagation_phase())
                .collect::<Vec<_>>(),
            popup().map(|p| p.is_mapped())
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
    until_observed(
        "handle orientation menu",
        || popup().is_some_and(|p| p.is_mapped()),
        observed,
    );
    let popover = popup().unwrap();
    assert_eq!(popover.menu_model().unwrap().n_items(), 2);
    let reference = window.lookup_action("reference-mode").unwrap();
    reference.activate(Some(&"horizontal".to_variant()));
    assert_eq!(reference.state().unwrap().str(), Some("horizontal"));
    popover.popdown();
    until("comparison popup closed", || !popover.is_mapped());
    assert!(key(&grip, gdk::Key::End), "End is handled");
    assert!(grip.tooltip_text().unwrap().contains("100"));
    assert!(key(&grip, gdk::Key::Home), "Home is handled");
    assert!(grip.tooltip_text().unwrap().contains("0"));
    let controllers = grip.observe_controllers();
    let drag = (0..controllers.n_items())
        .filter_map(|i| controllers.item(i).and_downcast::<gtk::GestureDrag>())
        .find(|drag| drag.button() != gdk::BUTTON_SECONDARY)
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
            .downcast::<gtk::Entry>()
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
    let source_dims = [
        source.snapshot().state.canvas().width,
        source.snapshot().state.canvas().height,
    ];
    geometry_smoke();
    cycle12_usability_and_visual_qa(&window, &canvas, source_dims);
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

fn capture_window(window: &adw::ApplicationWindow, filename: &str) {
    let Ok(dir) = std::env::var("VISUALYSIUM_CYCLE12_CAPTURE_DIR") else {
        return;
    };
    let _ = std::fs::create_dir_all(&dir);
    let c = glib::MainContext::default();
    for _ in 0..24 {
        while c.iteration(false) {}
        std::thread::sleep(Duration::from_millis(8));
    }
    let w = window.width().max(1);
    let h = window.height().max(1);
    let paintable = gtk::WidgetPaintable::new(Some(window));
    let snapshot = gtk::Snapshot::new();
    paintable.snapshot(&snapshot, f64::from(w), f64::from(h));
    if let Some(node) = snapshot.to_node() {
        let texture = window.renderer().unwrap().render_texture(
            &node,
            Some(&gtk::graphene::Rect::new(0., 0., w as f32, h as f32)),
        );
        let out = std::path::Path::new(&dir).join(filename);
        texture.save_to_png(&out).unwrap();
    }
}

fn cycle12_usability_and_visual_qa(
    window: &adw::ApplicationWindow,
    canvas: &Canvas,
    dims: [u32; 2],
) {
    window.set_default_size(1280, 800);
    let c = glib::MainContext::default();
    for _ in 0..16 {
        while c.iteration(false) {}
        std::thread::sleep(Duration::from_millis(5));
    }
    let controllers = canvas.observe_controllers();
    let drag = (0..controllers.n_items())
        .filter_map(|i| controllers.item(i).and_downcast::<gtk::GestureDrag>())
        .find(|drag| drag.button() != gdk::BUTTON_SECONDARY)
        .unwrap();

    // 1. Crop: guides work + cycle with 'O', interior drag moves sub-rect (never collapses to 0x0),
    //    aspect chips work, stays staged until Apply.
    activate(window, "crop");
    let crop = named(window, "panel-crop");
    until("Cycle 12 crop mapped", || crop.is_mapped());
    let guides = named(&crop, "crop-guides")
        .downcast::<gtk::DropDown>()
        .unwrap();
    assert_eq!(
        guides.model().unwrap().n_items(),
        5,
        "all 5 Crop guides exist"
    );
    assert_eq!(guides.selected(), 0, "Rule of thirds default");
    let cx = (f64::from(dims[0]) * 0.125).round().max(1.);
    let cy = (f64::from(dims[1]) * 0.125).round().max(1.);
    let cw = (f64::from(dims[0]) * 0.5625).round().max(4.);
    let ch = (f64::from(dims[1]) * 0.5625).round().max(4.);
    named(&crop, "X (px)")
        .downcast::<gtk::Entry>()
        .unwrap()
        .set_value(cx);
    named(&crop, "Y (px)")
        .downcast::<gtk::Entry>()
        .unwrap()
        .set_value(cy);
    named(&crop, "geometry-width")
        .downcast::<gtk::Entry>()
        .unwrap()
        .set_value(cw);
    named(&crop, "geometry-height")
        .downcast::<gtk::Entry>()
        .unwrap()
        .set_value(ch);
    assert!(button(&crop, "Apply crop").is_sensitive());
    assert!(!window.lookup_action("undo").unwrap().is_enabled());
    capture_window(window, "01-crop-staged-guides.png");

    // Cycle guides with 'O' through all 5 modes: 0->1->2->3->4->0
    for expected in [1u32, 2, 3, 4, 0] {
        assert!(key(canvas.upcast_ref(), gdk::Key::o));
        assert_eq!(guides.selected(), expected, "'O' cycles Crop guides");
    }
    guides.set_selected(2); // Diagonal
                            // Dragging inside the active sub-rect crop moves it cleanly while preserving W & H!
    let view = canvas.inspection_view();
    let vp = [f64::from(canvas.width()), f64::from(canvas.height())];
    let rect = view.rect(dims, vp, canvas.scale_factor());
    let center = [
        rect[0] + rect[2] * ((cx + cw * 0.5) / f64::from(dims[0])),
        rect[1] + rect[3] * ((cy + ch * 0.5) / f64::from(dims[1])),
    ];
    let shifted = [center[0] + rect[2] * 0.125, center[1] + rect[3] * 0.125];
    drag.emit_by_name::<()>("drag-begin", &[&center[0], &center[1]]);
    let origin = drag.start_point().unwrap_or((0., 0.));
    let offset = [shifted[0] - origin.0, shifted[1] - origin.1];
    drag.emit_by_name::<()>("drag-update", &[&offset[0], &offset[1]]);
    drag.emit_by_name::<()>("drag-end", &[&offset[0], &offset[1]]);
    let moved_x = named(&crop, "X (px)")
        .downcast::<gtk::Entry>()
        .unwrap()
        .value();
    let moved_w = named(&crop, "geometry-width")
        .downcast::<gtk::Entry>()
        .unwrap()
        .value();
    assert!(
        moved_x > cx + 0.5,
        "interior crop drag must shift X (was {cx}, got {moved_x})"
    );
    assert!(
        (moved_w - cw).abs() <= 1.1,
        "interior crop drag must preserve width (expected {cw}, got {moved_w})"
    );
    assert!(
        !window.lookup_action("undo").unwrap().is_enabled(),
        "interior crop move must stay staged without auto-cropping"
    );
    capture_window(window, "02-crop-diagonal-moved.png");
    key(canvas.upcast_ref(), gdk::Key::Escape);
    assert!(!button(&crop, "Apply crop").is_sensitive());

    // 2. Rotate / Flip / Straighten: 4 large icon buttons at TOP + live Straighten preview
    activate(window, "rotate");
    let rotate = named(window, "panel-rotate");
    until("Cycle 12 rotate mapped", || rotate.is_mapped());
    let rot_left = named(&rotate, "rotate-left-90");
    let slider = named(&rotate, "straighten-slider")
        .downcast::<gtk::Scale>()
        .unwrap();
    let rot_pos = rot_left
        .compute_point(&rotate, &gtk::graphene::Point::zero())
        .unwrap();
    let slider_pos = slider
        .compute_point(&rotate, &gtk::graphene::Point::zero())
        .unwrap();
    assert!(
        rot_pos.y() < slider_pos.y(),
        "Rotate/Flip buttons must sit at the TOP above Straighten"
    );
    assert!(
        rot_left.height() >= 48,
        "Rotate/Flip icon buttons must be large (>=48px, got {})",
        rot_left.height()
    );
    slider.set_value(12.5);
    assert!(button(&rotate, "Apply straighten").is_sensitive());
    assert!(!window.lookup_action("undo").unwrap().is_enabled());
    capture_window(window, "03-rotate-flip-straighten.png");
    key(canvas.upcast_ref(), gdk::Key::Escape);
    assert!(!button(&rotate, "Apply straighten").is_sensitive());

    // 3. Resize: Current->Target summary card, quick presets, Upscaling warning, staged
    activate(window, "resize");
    let resize = named(window, "panel-resize");
    until("Cycle 12 resize mapped", || resize.is_mapped());
    let warning = named(&resize, "resize-upscale-warning");
    assert!(!warning.is_visible(), "upscale warning hidden at 100%");
    button(&resize, "200%").emit_clicked();
    assert!(warning.is_visible(), "upscale warning visible at 200%");
    assert!(button(&resize, "Apply resize").is_sensitive());
    assert!(!window.lookup_action("undo").unwrap().is_enabled());
    capture_window(window, "04-resize-pro.png");
    key(canvas.upcast_ref(), gdk::Key::Escape);
    assert!(!button(&resize, "Apply resize").is_sensitive());

    // 4. Transform: interactive on-canvas anchors for BOTH Affine AND Perspective!
    activate(window, "transform");
    let transform = named(window, "panel-transform");
    until("Cycle 12 transform mapped", || transform.is_mapped());
    let mode = descendants(&transform)
        .into_iter()
        .filter_map(|w| w.downcast::<gtk::DropDown>().ok())
        .find(|d| d.tooltip_text().as_deref() == Some("Transform"))
        .unwrap();
    // 4a. Affine mode (0) on-canvas top-left corner anchor drag
    mode.set_selected(0);
    let view = canvas.inspection_view();
    let rect = view.rect(dims, vp, canvas.scale_factor());
    let tl = [rect[0], rect[1]];
    let tl_in = [rect[0] + rect[2] * 0.14, rect[1] + rect[3] * 0.12];
    drag.emit_by_name::<()>("drag-begin", &[&tl[0], &tl[1]]);
    let origin = drag.start_point().unwrap_or((0., 0.));
    let offset = [tl_in[0] - origin.0, tl_in[1] - origin.1];
    drag.emit_by_name::<()>("drag-update", &[&offset[0], &offset[1]]);
    drag.emit_by_name::<()>("drag-end", &[&offset[0], &offset[1]]);
    let sx = named(&transform, "Scale x (%)")
        .downcast::<gtk::Entry>()
        .unwrap()
        .value();
    assert!(
        (sx - 100.).abs() > 1.,
        "Affine on-canvas corner anchor drag must adjust Scale x (got {sx})"
    );
    assert!(button(&transform, "Apply transform").is_sensitive());
    assert!(!window.lookup_action("undo").unwrap().is_enabled());
    capture_window(window, "05-transform-affine-anchors.png");
    button(&transform, "Reset").emit_clicked();

    // 4b. Perspective mode (1) on-canvas 4-corner pin drag
    mode.set_selected(1);
    drag.emit_by_name::<()>("drag-begin", &[&tl[0], &tl[1]]);
    let origin = drag.start_point().unwrap_or((0., 0.));
    let offset = [tl_in[0] - origin.0, tl_in[1] - origin.1];
    drag.emit_by_name::<()>("drag-update", &[&offset[0], &offset[1]]);
    drag.emit_by_name::<()>("drag-end", &[&offset[0], &offset[1]]);
    let tl_x = named(&transform, "Top left x")
        .downcast::<gtk::Entry>()
        .unwrap()
        .value();
    assert!(
        tl_x.abs() > 0.5,
        "Perspective on-canvas corner pin drag must adjust Top left x (got {tl_x})"
    );
    assert!(button(&transform, "Apply transform").is_sensitive());
    assert!(!window.lookup_action("undo").unwrap().is_enabled());
    capture_window(window, "06-transform-perspective-anchors.png");
    key(canvas.upcast_ref(), gdk::Key::Escape);
    assert!(!button(&transform, "Apply transform").is_sensitive());

    // 5. Before / After split vertical + clean release/Escape (never stuck)
    activate(window, "photography");
    activate(window, "redo");
    activate(window, "wipe");
    assert!(named(window, "comparison-control").is_mapped());
    assert!(named(window, "comparison-mode-menu").is_mapped());
    capture_window(window, "07-before-after-split.png");
    activate(window, "wipe");
    activate(window, "undo");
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
        canvas.texture().is_some()
            && status.text().contains('×')
            && status.tooltip_text().as_deref() == Some("Project saved")
    });
    activate(&window, "photography");
    let exposure = named(&window, "photo-value-0-0")
        .downcast::<gtk::Entry>()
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
    until("wipe grip ready for context command", || {
        grip.is_mapped() && grip.width() > 0
    });
    assert!(grip.grab_focus() && key(&grip, gdk::Key::Menu));
    let menu = named(&window, "workspace-context-menu")
        .downcast::<gtk::PopoverMenu>()
        .unwrap();
    until("orientation menu", || menu.is_mapped());
    window
        .lookup_action("reference-mode")
        .unwrap()
        .activate(Some(&"horizontal".to_variant()));
    menu.popdown();
    until("orientation menu closed", || menu.menu_model().is_none());
    let controllers = grip.observe_controllers();
    let drag = (0..controllers.n_items())
        .filter_map(|index| controllers.item(index).and_downcast::<gtk::GestureDrag>())
        .find(|drag| drag.button() != gdk::BUTTON_SECONDARY)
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

    let toggle = named(&window, "workspace-back")
        .downcast::<gtk::Button>()
        .unwrap();
    let before = named(&window, "comparison-before-chip");
    let after = named(&window, "comparison-after-chip");
    toggle.emit_clicked();
    until("Viewer resets comparison overlays", || {
        toggle.action_name().as_deref() == Some("win.browser")
            && !grip.is_mapped()
            && !before.is_mapped()
            && !after.is_mapped()
    });
    assert!(!window.lookup_action("wipe").unwrap().is_enabled());
    activate(&window, "edit-image");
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
