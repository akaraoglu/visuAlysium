//! One Developer-owned native Browser → compare → open → return smoke.
//! Compile in the worker; run once on the Lead's owned private display.
use adw::prelude::*;
use gtk::{gdk, gio, glib};
use std::{
    path::Path,
    time::{Duration, Instant},
};
use visualysium_desktop::canvas::Canvas;

fn until(description: &str, ready: impl FnMut() -> bool) {
    until_with_diagnostics(description, ready, String::new);
}
fn until_with_diagnostics(
    description: &str,
    mut ready: impl FnMut() -> bool,
    diagnostic: impl Fn() -> String,
) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let context = glib::MainContext::default();
        while context.pending() {
            context.iteration(false);
        }
        if ready() {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{description} timed out: {}",
            diagnostic()
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}
fn descendants(widget: &gtk::Widget) -> Vec<gtk::Widget> {
    let mut result = vec![widget.clone()];
    let mut child = widget.first_child();
    while let Some(widget) = child {
        result.extend(descendants(&widget));
        child = widget.next_sibling();
    }
    result
}
fn named(window: &adw::ApplicationWindow, name: &str) -> gtk::Widget {
    descendants(window.upcast_ref())
        .into_iter()
        .find(|w| w.widget_name() == name)
        .unwrap_or_else(|| panic!("missing {name}"))
}
fn activate(window: &adw::ApplicationWindow, id: &str) {
    gtk::prelude::WidgetExt::activate_action(window, &format!("win.{id}"), None).unwrap();
}
fn labels(window: &adw::ApplicationWindow) -> Vec<String> {
    descendants(window.upcast_ref())
        .into_iter()
        .filter_map(|w| w.downcast::<gtk::Label>().ok())
        .map(|label| label.text().to_string())
        .collect()
}
fn tabs(window: &adw::ApplicationWindow) -> usize {
    descendants(window.upcast_ref())
        .iter()
        .filter(|w| w.has_css_class("document-tab"))
        .count()
}
fn texture_content(texture: &gdk::Texture) -> (i32, i32, Vec<u8>) {
    let width = texture.width();
    let height = texture.height();
    let stride = width as usize * 4;
    let mut pixels = vec![0; stride * height as usize];
    texture.download(&mut pixels, stride);
    (width, height, pixels)
}

/// Explicit open -> correct, settled production texture. Run this exact case
/// alone on the Lead's existing private native display, with the retained pair
/// of executables; no folder listing or thumbnails are part of the interval.
#[test]
#[ignore = "requires private display and VISUALYSIUM_LOADING_INPUTS; manual T051 probe"]
fn native_individual_image_loading_probe() {
    use std::{cell::Cell, rc::Rc};
    use visualysium_core::CancelToken;
    use visualysium_desktop::worker::{take_loading_publications, Completion, Job, Opened, Task, Worker};
    assert_eq!(
        std::env::var("VISUALYSIUM_PRIVATE_DISPLAY").as_deref(),
        Ok("1")
    );
    assert!(std::env::var_os("VISUALYSIUM_OPEN_PROBE").is_some());
    let folder = std::env::var("VISUALYSIUM_LOADING_INPUTS").expect("probe inputs");
    adw::init().unwrap();
    let startup = Instant::now();
    let app = visualysium_desktop::application();
    app.register(None::<&gio::Cancellable>).unwrap();
    app.activate();
    let window = app
        .windows()
        .into_iter()
        .find_map(|w| w.downcast::<adw::ApplicationWindow>().ok())
        .unwrap();
    until("prepared native window", || window.is_mapped());
    let editor = named(&window, "editor-canvas")
        .downcast::<Canvas>()
        .unwrap();
    println!(
        "native_loading startup_us={}",
        startup.elapsed().as_micros()
    );
    let mut references = Vec::new();
    let mut oracle = Worker::new();
    let edge = (editor.width().max(editor.height()) * editor.scale_factor()).clamp(1440, 2560) as u32;
    for name in ["photo.jpg", "photo.png", "photo.tiff"] {
        oracle
            .enqueue(Job {
                tab: 100,
                ticket: 0,
                cancel: CancelToken::default(),
                task: Task::ViewOpen { path: Path::new(&folder).join(name), edge, use_warm_fit: false },
            })
            .unwrap();
        let mut opened = None;
        until("reference import", || {
            if let Some(done) = oracle.poll() {
                opened = Some(done.completion);
            }
            opened.is_some()
        });
        let Completion::Open(Ok(Opened::Viewing(photo))) = opened.unwrap() else {
            panic!("reference photograph")
        };
        assert_eq!(photo.source.dimensions, [2048, 1365]);
        references.push((name, texture_content(&photo.fit.texture().upcast())));
        oracle.cancel_tab(100);
    }
    drop(oracle);
    let previous_tick = Rc::new(Cell::new(Instant::now()));
    let max_gap = Rc::new(Cell::new(Duration::ZERO));
    let ticks = Rc::new(Cell::new(0u64));
    let heartbeat = glib::timeout_add_local(Duration::from_millis(10), {
        let previous_tick = previous_tick.clone();
        let max_gap = max_gap.clone();
        let ticks = ticks.clone();
        move || {
            let now = Instant::now();
            max_gap.set(max_gap.get().max(now.duration_since(previous_tick.get())));
            previous_tick.set(now);
            ticks.set(ticks.get() + 1);
            glib::ControlFlow::Continue
        }
    });
    for repetition in 0..4 {
        for (name, expected) in &references {
            assert_eq!(tabs(&window), 0, "previous untouched import closed");
            take_loading_publications();
            let old_texture = editor.texture();
            previous_tick.set(Instant::now());
            max_gap.set(Duration::ZERO);
            ticks.set(0);
            let started = Instant::now();
            let uri = gio::File::for_path(Path::new(&folder).join(name)).uri();
            window
                .lookup_action("open-file")
                .unwrap()
                .activate(Some(&uri.to_variant()));
            let mut matching = None;
            until_with_diagnostics(
                "fresh settled selected image",
                || {
                    let Some(texture) = editor.texture() else {
                        return false;
                    };
                    if !editor.is_mapped()
                        || tabs(&window) != 1
                        || editor.published_stamp() == 0
                        || Some(&texture) == old_texture.as_ref()
                    {
                        return false;
                    }
                    if texture.width() != expected.0 || texture.height() != expected.1 {
                        return false;
                    }
                    // Correct dimensions alone cannot reject wrong-image pixels.
                    if texture_content(&texture) != *expected {
                        return false;
                    }
                    matching = Some((editor.published_stamp(), texture));
                    true
                },
                || {
                    format!(
                        "name={name} canvas={}x{} stamp={}",
                        editor.width(),
                        editor.height(),
                        editor.published_stamp()
                    )
                },
            );
            let ready = started.elapsed();
            let (stamp, texture) = matching.unwrap();
            // Require the matching publication to remain current over two frame
            // clocks, rather than accepting an intermediate status/placeholder.
            let frame_ticks = Rc::new(Cell::new(0));
            let callback = editor.add_tick_callback({
                let frame_ticks = frame_ticks.clone();
                move |_, _| {
                    frame_ticks.set(frame_ticks.get() + 1);
                    glib::ControlFlow::Continue
                }
            });
            until("matching publication settles across frames", || {
                frame_ticks.get() >= 2
            });
            callback.remove();
            assert_eq!(editor.texture(), Some(texture));
            assert_eq!(editor.published_stamp(), stamp);
            assert!(take_loading_publications().is_empty(), "viewing prepares no editing document");
            assert!(!labels(&window).iter().any(|s| s.contains("Unsaved")));
            println!("native_loading rep={repetition} name={name} ready_us={} settled_us={} heartbeat_ticks={} max_gap_us={} viewer_stamp={stamp} rss={:?}",
                ready.as_micros(), started.elapsed().as_micros(), ticks.get(), max_gap.get().as_micros(),
                std::fs::read_to_string("/proc/self/status").unwrap().lines()
                    .filter(|line| line.starts_with("VmRSS:") || line.starts_with("VmHWM:"))
                    .collect::<Vec<_>>());
            activate(&window, "close");
            until("untouched image closes without prompt", || {
                tabs(&window) == 0
            });
        }
    }
    heartbeat.remove();
    window.close();
    app.quit();
}
fn key(window: &adw::ApplicationWindow, key: gdk::Key, modifiers: gdk::ModifierType) {
    let controllers = window.observe_controllers();
    let controller = (0..controllers.n_items())
        .find_map(|i| {
            controllers
                .item(i)
                .and_downcast::<gtk::EventControllerKey>()
        })
        .unwrap();
    let handled: bool = controller.emit_by_name("key-pressed", &[&key, &0u32, &modifiers]);
    assert!(handled, "comparison key {key:?} handled");
}
fn click(root: &impl IsA<gtk::Widget>, name: &str) {
    descendants(root.as_ref())
        .into_iter()
        .find(|w| w.widget_name() == name)
        .unwrap()
        .downcast::<gtk::Button>()
        .unwrap()
        .emit_clicked();
}
fn replace(canvas: &Canvas, path: &Path) {
    let controllers = canvas.observe_controllers();
    let controller = (0..controllers.n_items())
        .find_map(|i| controllers.item(i).and_downcast::<gtk::DropTarget>())
        .unwrap();
    let value = gdk::FileList::from_array(&[gio::File::for_path(path)]).to_value();
    assert!(controller.emit_by_name::<bool>("drop", &[&glib::BoxedValue(value), &0f64, &0f64]));
}
fn pinch(canvas: &Canvas, begin: bool, scale: f64) {
    let controllers = canvas.observe_controllers();
    let gesture = (0..controllers.n_items())
        .find_map(|i| controllers.item(i).and_downcast::<gtk::GestureZoom>())
        .unwrap();
    if begin {
        gesture.emit_by_name::<()>("begin", &[&None::<gdk::EventSequence>]);
    }
    gesture.emit_by_name::<()>("scale-changed", &[&scale]);
}
fn delete_candidate(window: &adw::ApplicationWindow, canvas: &Canvas, phase: &str, response: &str) {
    let diagnostics = || {
        let windows = gtk::Window::list_toplevels()
            .into_iter()
            .filter_map(|w| w.downcast::<gtk::Window>().ok())
            .filter(|w| w.is_mapped())
            .take(8)
            .map(|w| {
                format!(
                    "{} title={:?} modal={} owned={}",
                    w.type_().name(),
                    w.title(),
                    w.is_modal(),
                    w.transient_for().as_ref() == Some(window.upcast_ref())
                )
            })
            .collect::<Vec<_>>();
        format!(
            "{phase} response={response}; canvas={} mapped={} sensitive={} focusable={} has_focus={}; main active={} focus={:?}; mapped windows={windows:?}",
            canvas.widget_name(),
            canvas.is_mapped(),
            canvas.is_sensitive(),
            canvas.is_focusable(),
            canvas.has_focus(),
            window.is_active(),
            gtk::prelude::GtkWindowExt::focus(window).map(|w| (w.type_().name(), w.widget_name()))
        )
    };
    // Native activation must settle before requesting GTK focus on the target.
    if !window.is_active() {
        assert_eq!(
            std::env::var("VISUALYSIUM_PRIVATE_DISPLAY").as_deref(),
            Ok("1")
        );
        let search = std::process::Command::new("xdotool")
            .args([
                "search",
                "--all",
                "--onlyvisible",
                "--pid",
                &std::process::id().to_string(),
            ])
            .output()
            .unwrap();
        assert!(search.status.success(), "find owned native test window");
        let output = String::from_utf8(search.stdout).unwrap();
        let title = window.title().expect("main window has a native title");
        let ids = output
            .lines()
            .filter(|id| {
                let name = std::process::Command::new("xdotool")
                    .args(["getwindowname", id])
                    .output()
                    .unwrap();
                name.status.success()
                    && String::from_utf8(name.stdout).unwrap().trim_end() == title.as_str()
            })
            .collect::<Vec<_>>();
        assert_eq!(
            ids.len(),
            1,
            "unique owned native main window; {}",
            diagnostics()
        );
        assert!(std::process::Command::new("xdotool")
            .args(["windowfocus", "--sync", ids[0]])
            .status()
            .unwrap()
            .success());
    }
    until_with_diagnostics(
        "native main-window activation",
        || window.is_active(),
        diagnostics,
    );
    assert!(
        canvas.grab_focus(),
        "target accepts GTK focus; {}",
        diagnostics()
    );
    until_with_diagnostics(
        "actual owned native canvas focus",
        || canvas.has_focus(),
        diagnostics,
    );
    key(window, gdk::Key::Delete, gdk::ModifierType::empty());
    let dialog = gtk::Window::list_toplevels()
        .into_iter()
        .filter_map(|w| w.downcast::<adw::MessageDialog>().ok())
        .find(|w| w.is_mapped() && w.transient_for().as_ref() == Some(window.upcast_ref()))
        .unwrap();
    assert_eq!(dialog.default_response().as_deref(), Some("cancel"));
    // Use the response button's native close path, not just the response signal.
    let label = dialog.response_label(response);
    let button = descendants(dialog.upcast_ref())
        .into_iter()
        .filter_map(|w| w.downcast::<gtk::Button>().ok())
        .find(|button| button.label().as_deref() == Some(label.as_str()))
        .expect("requested deletion response button");
    button.emit_clicked();
    // A click alone does not prove the native modal has retired.
    until_with_diagnostics(
        "deletion dialog retirement",
        || !dialog.is_mapped() && !dialog.is_visible(),
        diagnostics,
    );
}
fn preview_node(node: &gtk::gsk::RenderNode) -> Option<gtk::gsk::RenderNode> {
    if node.is::<gtk::gsk::TextureScaleNode>() || node.is::<gtk::gsk::TextureNode>() {
        Some(node.clone())
    } else if let Some(container) = node.downcast_ref::<gtk::gsk::ContainerNode>() {
        (0..container.n_children()).find_map(|i| preview_node(&container.child(i)))
    } else if let Some(clip) = node.downcast_ref::<gtk::gsk::ClipNode>() {
        preview_node(&clip.child())
    } else if let Some(transform) = node.downcast_ref::<gtk::gsk::TransformNode>() {
        preview_node(&transform.child())
    } else {
        None
    }
}
fn painted_pixels(window: &adw::ApplicationWindow, canvas: &Canvas) -> Vec<u8> {
    let mut node = None;
    until("mapped comparison native snapshot", || {
        if !canvas.is_mapped() || canvas.width() <= 0 || canvas.height() <= 0 {
            return false;
        }
        let snapshot = gtk::Snapshot::new();
        gtk::WidgetPaintable::new(Some(canvas)).snapshot(
            &snapshot,
            canvas.width() as f64,
            canvas.height() as f64,
        );
        node = snapshot.to_node();
        node.is_some() && window.renderer().is_some()
    });
    let node = node.unwrap();
    let texture = window.renderer().unwrap().render_texture(&node, None);
    texture_content(&texture).2
}
#[test]
fn native_browser_opens_real_folder_compares_and_retains_dirty_documents() {
    assert_eq!(
        std::env::var("VISUALYSIUM_PRIVATE_DISPLAY").as_deref(),
        Ok("1"),
        "Run with the existing owned native_session.py wrapper."
    );
    adw::init().expect("owned private GTK display");
    let directory = std::env::temp_dir().join(format!("vlys-t024-native-{}", std::process::id()));
    std::fs::create_dir_all(directory.join("child")).unwrap();
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../visualysium-formats/tests/data/common-raster");
    std::fs::copy(fixtures.join("baseline.jpg"), directory.join("a.jpg")).unwrap();
    std::fs::copy(fixtures.join("rgba16.png"), directory.join("b.png")).unwrap();
    std::fs::write(directory.join("broken.jpg"), b"invalid photograph").unwrap();
    std::fs::write(directory.join("notes.txt"), b"folder notes").unwrap();
    let app = visualysium_desktop::application();
    app.register(None::<&gio::Cancellable>).unwrap();
    // Exercise HANDLES_OPEN with a real folder argument.
    app.open(&[gio::File::for_path(&directory)], "");
    let window = app
        .windows()
        .into_iter()
        .find_map(|w| w.downcast::<adw::ApplicationWindow>().ok())
        .expect("folder argument creates the production window");
    until("native window", || window.is_mapped());
    let grid = named(&window, "browser-grid")
        .downcast::<gtk::GridView>()
        .unwrap();
    until("nonrecursive folder list", || {
        grid.is_mapped() && grid.model().is_some_and(|m| m.n_items() == 5)
    });
    let pane = named(&window, "browser-tree-preview")
        .downcast::<gtk::Paned>()
        .unwrap();
    let tree = named(&window, "browser-folder-tree")
        .downcast::<gtk::ListView>()
        .unwrap();
    let check_allocation = |width: i32, height: i32, expected_preview: i32| {
        let surface = window.surface().expect("mapped Browser native surface");
        let transform = window.surface_transform();
        // GTK default size includes native CSD outsets; assertions below use the
        // requested content size and the corresponding measured surface size.
        let surface_size = (
            width + surface.width() - window.width(),
            height + surface.height() - window.height(),
        );
        window.set_default_size(surface_size.0, surface_size.1);
        until_with_diagnostics(
            "mapped tree and preview allocation",
            || {
                window.width() == width
                    && window.height() == height
                    && window
                        .surface()
                        .is_some_and(|s| (s.width(), s.height()) == surface_size)
                    && window.surface_transform() == transform
                    && pane.is_mapped()
                    && tree.is_mapped()
                    && tree.height() >= 64
                    && pane
                        .start_child()
                        .is_some_and(|w| w.is_mapped() && w.height() >= 120)
                    && pane.end_child().is_some_and(|w| {
                        w.is_mapped() && (w.height() - expected_preview).abs() <= 12
                    })
            },
            || {
                format!("requested content={width}x{height}, surface target={surface_size:?}; window={}x{}, surface={:?}, transform={:?}; pane={}x{} pos={}, tree viewport={} mapped={}, tree={:?}, preview={:?}, expected={expected_preview}",
            window.width(), window.height(), window.surface().map(|s| (s.width(), s.height())), window.surface_transform(), pane.width(), pane.height(), pane.position(), tree.height(), tree.is_mapped(),
            pane.start_child().map(|w| (w.is_mapped(), w.height())), pane.end_child().map(|w| (w.is_mapped(), w.height())))
            },
        );
    };
    // Exercise first Browser entry and both resize directions after real allocation.
    let (wide, tall) = if window.scale_factor() == 2 {
        (1900, 1060)
    } else {
        (1920, 1080)
    };
    check_allocation(1280, 800, 320);
    check_allocation(wide, tall, 352);
    check_allocation(1280, 800, 320);
    check_allocation(wide, tall, 352);
    check_allocation(1280, 800, 320);
    let marker = named(&window, "browser-current-folder")
        .downcast::<gtk::Label>()
        .unwrap();
    assert_eq!(marker.tooltip_text().as_deref(), directory.to_str());
    let tree_selection = tree
        .model()
        .unwrap()
        .downcast::<gtk::SingleSelection>()
        .unwrap();
    assert_eq!(
        tree_selection.selected(),
        0,
        "current folder root is selected instead of an unrelated filesystem root"
    );
    assert!(descendants(tree.upcast_ref()).iter().any(|w| w
        .downcast_ref::<gtk::Label>()
        .is_some_and(|l| l.tooltip_text().as_deref() == directory.to_str())));
    // Native handle keyboard intent preserves the user's chosen preview height.
    let divider_geometry = || {
        format!(
            "window={}x{}, pane={}x{}, position={}, start={:?}, end={:?}",
            window.width(),
            window.height(),
            pane.width(),
            pane.height(),
            pane.position(),
            pane.start_child()
                .map(|w| (w.height(), w.compute_bounds(&pane), w.is_mapped())),
            pane.end_child()
                .map(|w| (w.height(), w.compute_bounds(&pane), w.is_mapped()))
        )
    };
    let divider_is_allocated = || {
        pane.start_child().is_some_and(|w| {
            w.is_mapped()
                && w.compute_bounds(&pane)
                    .is_some_and(|bounds| bounds.height() == pane.position() as f32)
        }) && pane.end_child().is_some_and(|w| {
            w.is_mapped()
                && w.compute_bounds(&pane).is_some_and(|bounds| {
                    bounds.y() >= pane.position() as f32
                        && bounds.y() + bounds.height() == pane.height() as f32
                })
        })
    };
    until_with_diagnostics(
        "initial divider allocated",
        divider_is_allocated,
        divider_geometry,
    );
    let initial_position = pane.position();
    let initial_preview = pane.end_child().unwrap().height();
    let initial_end_allocation = pane.height() - initial_position;
    let requested_position = initial_position - 60;
    let expected_end_allocation = initial_end_allocation + 60;
    eprintln!("user divider initial: {}", divider_geometry());
    pane.emit_by_name::<bool>("move-handle", &[&gtk::ScrollType::StepUp]);
    pane.set_position(requested_position);
    assert_eq!(pane.position(), requested_position);
    // GTK can still resize the pane after the window reaches its requested
    // size. The end child does not resize with the pane, so its chosen size is
    // invariant while the absolute divider position follows the pane height.
    until_with_diagnostics(
        "user divider allocated",
        || {
            divider_is_allocated()
                && pane.position() == pane.height() - expected_end_allocation
                && pane
                    .end_child()
                    .is_some_and(|w| w.is_mapped() && w.height() == initial_preview + 60)
        },
        || {
            format!("initial position={initial_position}, initial preview={initial_preview}, initial end allocation={initial_end_allocation}, requested position={requested_position}, expected end allocation={expected_end_allocation}, expected preview={}; {}", initial_preview + 60, divider_geometry())
        },
    );
    // Widget content height excludes CSS padding. Measure the chosen content
    // height and paned end allocation separately instead of deriving one from
    // the other.
    let user_preview = pane.end_child().unwrap().height();
    let user_end_allocation = pane.height() - pane.position();
    for (width, height) in [(1280, 800), (wide, tall), (1280, 800)] {
        check_allocation(width, height, user_preview);
        let frame_clock = pane.frame_clock().expect("mapped Browser frame clock");
        let frame = frame_clock.frame_counter();
        pane.queue_draw();
        until("user divider survives frame synchronization", || {
            assert_eq!(
                pane.height() - pane.position(),
                user_end_allocation,
                "user paned end allocation survives synchronization at {width}x{height}"
            );
            assert_eq!(
                pane.end_child().unwrap().height(),
                user_preview,
                "user preview content height survives synchronization at {width}x{height}"
            );
            frame_clock.frame_counter() > frame
        });
        eprintln!(
            "user divider retained: content={}x{}, surface={:?}, transform={:?}, pane={}x{}, position={}, end allocation={}, preview content={}",
            window.width(), window.height(), window.surface().map(|s| (s.width(), s.height())),
            window.surface_transform(), pane.width(), pane.height(), pane.position(),
            user_end_allocation, user_preview
        );
    }
    let selection = grid.model().unwrap();
    selection.select_item(1, true);
    selection.select_item(2, false);
    let show = named(&window, "browser-show-menu")
        .downcast::<gtk::MenuButton>()
        .unwrap();
    let popover = show.popover().unwrap();
    let layouts = descendants(popover.upcast_ref())
        .into_iter()
        .find_map(|w| w.downcast::<gtk::ListView>().ok())
        .unwrap();
    for (mode, details) in [(1u32, false), (2, true)] {
        show.popup();
        layouts.emit_by_name::<()>("activate", &[&mode]);
        let rows = named(&window, "browser-rows")
            .downcast::<gtk::ListView>()
            .unwrap();
        until("requested file layout", || rows.is_mapped() && !popover.is_mapped());
        assert_eq!(rows.model().as_ref(), Some(&selection));
        assert!(selection.is_selected(1) && selection.is_selected(2));
        let heading = descendants(window.upcast_ref())
            .into_iter()
            .find(|w| w.has_css_class("browser-details-header"))
            .unwrap();
        assert_eq!(heading.is_mapped(), details);
    }
    show.popup();
    layouts.emit_by_name::<()>("activate", &[&0u32]);
    until("return to grid", || grid.is_mapped() && !popover.is_mapped());
    assert!(selection.is_selected(1) && selection.is_selected(2));
    selection.unselect_all();
    let navigation = descendants(window.upcast_ref())
        .into_iter()
        .find(|w| w.has_css_class("browser-navigation"))
        .expect("folder navigation");
    assert!(!descendants(&navigation)
        .into_iter()
        .filter_map(|w| w.downcast::<gtk::Label>().ok())
        .any(|label| label.text().starts_with("Recent locations")));
    assert!(
        navigation.width() <= 320,
        "folder pane must stay bounded at default allocation, got {}",
        navigation.width()
    );
    until("photograph grid dominates the Browser", || {
        grid.width() > navigation.width()
    });
    let location = named(&window, "browser-location")
        .downcast::<gtk::Entry>()
        .unwrap();
    assert_eq!(location.text().as_str(), directory.to_str().unwrap());
    let thumbnails = named(&window, "browser-grid-thumbnails")
        .downcast::<gtk::CheckButton>()
        .unwrap();
    thumbnails.set_active(false);
    let preview = named(&window, "browser-selected-preview")
        .downcast::<gtk::Picture>()
        .unwrap();
    let facts = named(&window, "browser-preview-facts")
        .downcast::<gtk::Label>()
        .unwrap();
    let preview_name = named(&window, "browser-preview-name")
        .downcast::<gtk::Label>()
        .unwrap();
    selection.select_item(1, true);
    until("selected preview with grid thumbnails disabled", || {
        preview.paintable().is_some()
    });
    assert_eq!(preview_name.text(), "a.jpg");
    let first_preview = texture_content(
        &preview
            .paintable()
            .unwrap()
            .downcast::<gdk::Texture>()
            .unwrap(),
    );
    grid.grab_focus();
    activate(&window, "focus-next");
    assert!(
        preview.has_focus(),
        "F6 action cycles to the selected preview"
    );
    activate(&window, "focus-prev");
    assert!(
        grid.has_focus()
            || gtk::prelude::GtkWindowExt::focus(&window).is_some_and(|w| w.is_ancestor(&grid))
    );
    selection.select_item(2, true);
    until("second selected preview", || {
        preview.paintable().is_some() && preview_name.text() == "b.png"
    });
    assert_ne!(
        texture_content(
            &preview
                .paintable()
                .unwrap()
                .downcast::<gdk::Texture>()
                .unwrap()
        ),
        first_preview,
        "selection replaces actual photograph pixels"
    );
    selection.select_item(1, true);
    assert_eq!(
        texture_content(
            &preview
                .paintable()
                .unwrap()
                .downcast::<gdk::Texture>()
                .unwrap()
        ),
        first_preview
    );
    let film = named(&window, "browser-filmstrip")
        .downcast::<gtk::ListView>()
        .unwrap();
    assert_eq!(
        film.model().unwrap().n_items(),
        3,
        "filmstrip excludes folders and unsupported files"
    );
    assert_eq!(tabs(&window), 0, "preview does not open documents");
    assert!(!labels(&window).iter().any(|s| s.contains("Unsaved")));
    assert!(descendants(grid.upcast_ref())
        .iter()
        .filter_map(|w| w.downcast_ref::<gtk::Picture>())
        .all(|p| p.paintable().is_none()));
    // Identity changes clear old pixels synchronously, including an unsupported file.
    selection.select_item(4, true);
    assert!(preview.paintable().is_none());
    assert!(facts.text().contains("Preview unavailable"));
    selection.select_item(2, true);
    selection.select_item(0, true);
    assert!(preview.paintable().is_none());
    let settled = Instant::now() + Duration::from_millis(500);
    until("stale preview cannot replace folder selection", || {
        Instant::now() >= settled
    });
    assert!(preview.paintable().is_none());
    assert!(preview_name.text() == "child");
    assert_eq!(tabs(&window), 0);
    // Activation uses the actual signal position, even with another file selected.
    selection.select_item(1, true);
    grid.emit_by_name::<()>("activate", &[&2u32]);
    let activated = named(&window, "editor-canvas")
        .downcast::<Canvas>()
        .unwrap();
    until("activated b.png opens alone", || {
        activated.is_mapped() && activated.texture().is_some() && tabs(&window) == 1
    });
    let zoom_range = named(&window, "viewer-zoom-range")
        .downcast::<gtk::Scale>()
        .unwrap();
    zoom_range.set_value(150f64.ln());
    until("Viewer zoom range applies", || {
        let view = activated.inspection_view();
        !view.fit && (view.zoom - 1.5).abs() < 1e-9
    });
    activate(&window, "fit");
    let source = directory.join("b.png").display().to_string();
    let tab = descendants(window.upcast_ref())
        .into_iter()
        .find(|w| w.has_css_class("document-tab"))
        .unwrap();
    assert!(
        descendants(&tab).iter().any(|w| w
            .downcast_ref::<gtk::Button>()
            .is_some_and(|b| b.tooltip_text().as_deref() == Some(source.as_str()))),
        "activated document source is b.png even though a.jpg is selected"
    );
    activate(&window, "close");
    until("clean activated document closes", || tabs(&window) == 0);
    activate(&window, "browser");
    // Import support determines the named activation target, even when that
    // file has no bounded thumbnail route. Keep this folder's counts isolated.
    let preview_directory = directory.with_extension("preview");
    std::fs::create_dir_all(&preview_directory).unwrap();
    let exr = preview_directory.join("a.exr");
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/images/signed-float.exr"),
        &exr,
    )
    .unwrap();
    std::fs::copy(directory.join("a.jpg"), preview_directory.join("b.jpg")).unwrap();
    assert!(visualysium_desktop::browser::thumbnail_route(&exr).is_err());
    location.set_text(preview_directory.to_str().unwrap());
    location.emit_by_name::<()>("activate", &[]);
    until("isolated EXR folder", || {
        grid.is_mapped()
            && location.text().as_str() == preview_directory.to_str().unwrap()
            && selection.n_items() == 2
    });
    for double_click in [false, true] {
        selection.select_item(0, true);
        assert_eq!(preview_name.text(), "a.exr");
        assert_eq!(preview_name.tooltip_text().as_deref(), exr.to_str());
        assert!(preview.paintable().is_none());
        assert!(facts.text().contains("Preview unavailable"));
        assert_eq!(tabs(&window), 0, "EXR selection creates no document");
        assert!(!labels(&window).iter().any(|s| s.contains("Unsaved")));
        selection.select_item(1, false);
        assert_eq!(selection.selection().size(), 2);
        assert_eq!(
            preview_name.text(),
            "a.exr",
            "a later thumbnail-capable selection must not replace the first supported image"
        );
        assert!(preview.paintable().is_none());
        assert_eq!(tabs(&window), 0, "mixed selection creates no document");
        assert!(preview.grab_focus());
        assert!(preview.has_focus());
        let controllers = preview.observe_controllers();
        if double_click {
            let gesture = (0..controllers.n_items())
                .find_map(|i| controllers.item(i).and_downcast::<gtk::GestureClick>())
                .unwrap();
            gesture.emit_by_name::<()>("released", &[&2i32, &0f64, &0f64]);
        } else {
            let controller = (0..controllers.n_items())
                .find_map(|i| {
                    controllers
                        .item(i)
                        .and_downcast::<gtk::EventControllerKey>()
                })
                .unwrap();
            assert!(controller.emit_by_name::<bool>(
                "key-pressed",
                &[&gdk::Key::Return, &0u32, &gdk::ModifierType::empty()]
            ));
        }
        until("named EXR preview activates the real opener", || {
            activated.is_mapped()
                && activated
                    .texture()
                    .is_some_and(|t| (t.width(), t.height()) == (8, 4))
                && tabs(&window) == 1
        });
        let tab = descendants(window.upcast_ref())
            .into_iter()
            .find(|w| w.has_css_class("document-tab"))
            .unwrap();
        assert!(descendants(&tab).iter().any(|w| w
            .downcast_ref::<gtk::Button>()
            .is_some_and(|b| b.tooltip_text().as_deref() == exr.to_str())));
        assert!(!labels(&window).iter().any(|s| s.contains("Unsaved")));
        activate(&window, "close");
        until("untouched EXR closes without a dirty prompt", || {
            tabs(&window) == 0
        });
        activate(&window, "browser");
    }
    location.set_text(directory.to_str().unwrap());
    location.emit_by_name::<()>("activate", &[]);
    until(
        "original mixed folder restored after EXR activation",
        || {
            grid.is_mapped()
                && location.text().as_str() == directory.to_str().unwrap()
                && selection.n_items() == 5
        },
    );
    std::fs::remove_dir_all(preview_directory).unwrap();
    // Folder activation stays in Browser and never attempts image decoding.
    grid.emit_by_name::<()>("activate", &[&0u32]);
    until("child directory activated", || {
        location.text().as_str() == directory.join("child").to_str().unwrap()
            && selection.n_items() == 0
    });
    assert_eq!(tabs(&window), 0);
    assert_eq!(
        marker.tooltip_text().as_deref(),
        directory.join("child").to_str()
    );
    assert_eq!(tree_selection.selected(), 0);
    activate(&window, "folder-up");
    until("parent mixed list restored", || {
        location.text().as_str() == directory.to_str().unwrap() && selection.n_items() == 5
    });
    selection.select_range(0, 3, true);
    assert_eq!(selection.selection().size(), 3);
    until("mixed selection previews first eligible file", || {
        preview.paintable().is_some() && preview_name.text() == "a.jpg"
    });
    assert!(
        window
            .lookup_action("compare-selected")
            .unwrap()
            .is_enabled(),
        "folder does not count toward comparison eligibility"
    );
    selection.unselect_item(0);
    assert_eq!(selection.selection().size(), 2);
    thumbnails.set_active(true);
    grid.grab_focus();
    key(&window, gdk::Key::p, gdk::ModifierType::empty());
    let a = named(&window, "comparison-a").downcast::<Canvas>().unwrap();
    let b = named(&window, "comparison-b").downcast::<Canvas>().unwrap();
    until("two real comparison previews", || {
        a.is_mapped() && b.is_mapped() && a.texture().is_some() && b.texture().is_some()
    });
    assert_eq!(
        tabs(&window),
        0,
        "comparison imports do not create or replace editor documents"
    );
    assert!(labels(&window)
        .iter()
        .any(|s| s.contains("no pixel alignment")));
    assert!(a.grab_focus(), "ready comparison pane A accepts focus");
    let actual = window
        .lookup_action("actual")
        .expect("Actual pixels action");
    assert!(
        actual.is_enabled(),
        "Actual disabled: A mapped={} stamp={}, B mapped={} stamp={}, focus={:?}, labels={:?}",
        a.is_mapped(),
        a.published_stamp(),
        b.is_mapped(),
        b.published_stamp(),
        gtk::prelude::GtkWindowExt::focus(&window).map(|w| w.widget_name()),
        labels(&window)
    );
    activate(&window, "actual");
    until_with_diagnostics(
        "comparison shows actual size",
        || [a.inspection_view(), b.inspection_view()].iter().all(|view| view.zoom == 1.),
        || {
            format!(
                "actual enabled={}, A mapped={} stamp={}, B mapped={} stamp={}, focus={:?}, pane labels={:?}",
                actual.is_enabled(),
                a.is_mapped(),
                a.published_stamp(),
                b.is_mapped(),
                b.published_stamp(),
                gtk::prelude::GtkWindowExt::focus(&window).map(|w| w.widget_name()),
                labels(&window)
            )
        },
    );
    // Shared controls address the remembered active pane, including Ctrl overrides.
    a.grab_focus();
    assert_eq!(a.inspection_view().zoom, 1.);
    assert_eq!(b.inspection_view().zoom, 1.);
    for (key_, zoom) in [
        (gdk::Key::_2, 1.),
        (gdk::Key::_3, 2.),
        (gdk::Key::_4, 3.),
        (gdk::Key::_5, 4.),
    ] {
        key(&window, key_, gdk::ModifierType::empty());
        assert_eq!(a.inspection_view().zoom, zoom);
        assert_eq!(b.inspection_view().zoom, zoom);
    }
    key(&window, gdk::Key::_1, gdk::ModifierType::empty());
    assert_eq!(a.inspection_view().pan, [0.; 2]);
    assert_eq!(b.inspection_view().pan, [0.; 2]);
    key(&window, gdk::Key::_2, gdk::ModifierType::empty());
    until("five-key journey returns both photos to actual size", || {
        [a.inspection_view(), b.inspection_view()].iter().all(|view| view.zoom == 1.)
    });
    let right_over_left = named(&window, "comparison-overlay-right")
        .downcast::<gtk::ToggleButton>()
        .unwrap();
    let left_over_right = named(&window, "comparison-overlay-left")
        .downcast::<gtk::ToggleButton>()
        .unwrap();
    let views = [a.inspection_view(), b.inspection_view()];
    let textures = [a.texture().unwrap(), b.texture().unwrap()];
    let base_a = painted_pixels(&window, &a);
    let base_b = painted_pixels(&window, &b);
    right_over_left.set_active(true);
    until("right source changes left native pixels", || {
        painted_pixels(&window, &a) != base_a
    });
    assert_eq!(painted_pixels(&window, &b), base_b);
    left_over_right.set_active(true);
    assert!(!right_over_left.is_active() && left_over_right.is_active());
    until("left source changes right native pixels", || {
        painted_pixels(&window, &b) != base_b
    });
    assert_eq!(painted_pixels(&window, &a), base_a);
    left_over_right.set_active(false);
    assert_eq!(a.inspection_view(), views[0]);
    assert_eq!(b.inspection_view(), views[1]);
    assert_eq!(a.texture().unwrap(), textures[0]);
    assert_eq!(b.texture().unwrap(), textures[1]);
    key(&window, gdk::Key::plus, gdk::ModifierType::empty());
    assert!((a.inspection_view().zoom - 2f64.sqrt()).abs() < 1e-9);
    assert_eq!(a.inspection_view().zoom, b.inspection_view().zoom);
    key(&window, gdk::Key::plus, gdk::ModifierType::CONTROL_MASK);
    assert!((a.inspection_view().zoom - 2.).abs() < 1e-9);
    assert!((b.inspection_view().zoom - 2f64.sqrt()).abs() < 1e-9);
    let linked = named(&window, "comparison-linked")
        .downcast::<gtk::ToggleButton>()
        .unwrap();
    linked.set_active(false);
    key(&window, gdk::Key::plus, gdk::ModifierType::CONTROL_MASK);
    assert!(
        (b.inspection_view().zoom - 2f64.sqrt()).abs() < 1e-9,
        "Ctrl never inverts Independent"
    );
    click(&window, "comparison-reset");
    assert!(linked.is_active());
    assert_eq!(a.inspection_view().zoom, 1.);
    let zoom_range = named(&window, "comparison-zoom-range")
        .downcast::<gtk::Scale>()
        .unwrap();
    zoom_range.set_value(175f64.ln());
    until("comparison zoom range applies to both panes", || {
        [a.inspection_view(), b.inspection_view()]
            .iter()
            .all(|v| (v.zoom - 1.75).abs() < 1e-9)
    });
    click(&window, "comparison-reset");
    a.grab_focus();
    pinch(&a, true, 1.5);
    assert_eq!(a.inspection_view().zoom, 1.5);
    assert_eq!(b.inspection_view().zoom, 1.5);
    key(&window, gdk::Key::Escape, gdk::ModifierType::empty());
    assert_eq!(
        a.inspection_view().zoom,
        1.,
        "Escape cancels only the active gesture segment"
    );
    assert!(a.is_mapped() && b.is_mapped());
    pinch(&a, true, 2.);
    let controllers = a.observe_controllers();
    let focus = (0..controllers.n_items())
        .find_map(|i| {
            controllers
                .item(i)
                .and_downcast::<gtk::EventControllerFocus>()
        })
        .unwrap();
    focus.emit_by_name::<()>("leave", &[]);
    pinch(&a, false, 3.);
    assert_eq!(
        a.inspection_view().zoom,
        2.,
        "focus loss ends gesture; late deltas are ignored"
    );
    click(&window, "comparison-reset");
    click(&window, "comparison-fullscreen");
    until("single candidate fullscreen", || {
        a.is_mapped() && !b.is_mapped()
    });
    key(&window, gdk::Key::_2, gdk::ModifierType::CONTROL_MASK);
    until("numbered fullscreen switch", || {
        !a.is_mapped() && b.is_mapped()
    });
    key(&window, gdk::Key::Escape, gdk::ModifierType::empty());
    until("fullscreen return restores grid", || {
        a.is_mapped() && b.is_mapped()
    });
    assert_eq!(b.inspection_view().zoom, 1.);
    // Add across folders through the production URI route; slots remain numbered.
    let third = directory.join("child/c.jpg");
    let fourth = directory.join("child/d.jpg");
    std::fs::copy(directory.join("a.jpg"), &third).unwrap();
    std::fs::copy(directory.join("a.jpg"), &fourth).unwrap();
    let uri = gio::File::for_path(&third).uri();
    window
        .lookup_action("open-file")
        .unwrap()
        .activate(Some(&uri.to_variant()));
    let c = named(&window, "comparison-c").downcast::<Canvas>().unwrap();
    until("three candidate layout", || {
        c.is_mapped() && c.texture().is_some()
    });
    let uri = gio::File::for_path(&fourth).uri();
    window
        .lookup_action("open-file")
        .unwrap()
        .activate(Some(&uri.to_variant()));
    let d = named(&window, "comparison-d").downcast::<Canvas>().unwrap();
    until("four candidate layout", || {
        d.is_mapped() && d.texture().is_some()
    });
    assert_eq!(tabs(&window), 0);
    let panes = [&a, &b, &c, &d];
    for (i, key_) in [gdk::Key::_1, gdk::Key::_2, gdk::Key::_3, gdk::Key::_4]
        .into_iter()
        .enumerate()
    {
        key(&window, key_, gdk::ModifierType::CONTROL_MASK);
        assert!(panes[i].parent().unwrap().has_css_class("active"));
    }
    key(&window, gdk::Key::_1, gdk::ModifierType::CONTROL_MASK);
    let pane_diagnostics = || {
        panes
            .iter()
            .enumerate()
            .map(|(i, pane)| {
                let facts = named(&window, &format!("comparison-pane-{}-facts", i + 1))
                    .downcast::<gtk::Label>()
                    .unwrap();
                let view = pane.inspection_view();
                format!(
                    "{}: mapped={} {}×{}@{} stamp={} zoom={} pan={:?} facts={:?}",
                    i + 1,
                    pane.is_mapped(),
                    pane.width(),
                    pane.height(),
                    pane.scale_factor(),
                    pane.published_stamp(),
                    view.zoom,
                    view.pan,
                    facts.text()
                )
            })
            .collect::<Vec<_>>()
            .join("; ")
    };
    until_with_diagnostics(
        "four candidate canvases allocated in the two-by-two grid",
        || {
            if !panes.iter().all(|pane| {
                pane.is_mapped()
                    && pane.texture().is_some()
                    && pane.width() > 0
                    && pane.height() > 0
            }) {
                return false;
            }
            let [Some(a), Some(b), Some(c), Some(d)] =
                panes.map(|pane| pane.compute_bounds(&window))
            else {
                return false;
            };
            (a.x() - c.x()).abs() <= 1.
                && (b.x() - d.x()).abs() <= 1.
                && (a.y() - b.y()).abs() <= 1.
                && (c.y() - d.y()).abs() <= 1.
                && b.x() >= a.x() + a.width()
                && c.y() >= a.y() + a.height()
                && [b, c, d].iter().all(|bounds| {
                    (bounds.width() - a.width()).abs() <= 1.
                        && (bounds.height() - a.height()).abs() <= 1.
                })
        },
        pane_diagnostics,
    );
    let sources = [
        directory.join("a.jpg"),
        directory.join("b.png"),
        third.clone(),
        fourth.clone(),
    ];
    let dimensions = sources.each_ref().map(|path| {
        let image = gdk::Texture::from_file(&gio::File::for_path(path)).unwrap();
        [image.width() as u32, image.height() as u32]
    });
    click(&window, "comparison-fit");
    until_with_diagnostics(
        "four current Fit previews (queued or stale work must finish)",
        || {
            panes.iter().enumerate().all(|(i, pane)| {
                let facts = named(&window, &format!("comparison-pane-{}-facts", i + 1))
                    .downcast::<gtk::Label>()
                    .unwrap()
                    .text();
                pane.is_mapped()
                    && pane.width() > 0
                    && pane.height() > 0
                    && facts.starts_with("Fit · ")
                    && !facts.contains("Updating")
                    && !facts.contains("unavailable")
            })
        },
        pane_diagnostics,
    );
    for (i, pane) in panes.iter().enumerate() {
        let image = dimensions[i];
        let viewport = [f64::from(pane.width()), f64::from(pane.height())];
        let scale = f64::from(pane.scale_factor());
        let expected = ((viewport[0] / f64::from(image[0])).min(viewport[1] / f64::from(image[1]))
            * scale)
            .clamp(0.01, 64.);
        let view = pane.inspection_view();
        assert!(
            (view.zoom - expected).abs() < 1e-9,
            "pane {} Fit scale",
            i + 1
        );
        assert_eq!(view.pan, [0.; 2], "pane {} Fit center", i + 1);
        let rect = view.rect(image, viewport, pane.scale_factor());
        assert!(
            rect[0] >= -0.01 && rect[1] >= -0.01,
            "Fit must show the whole source"
        );
        // Inspect the native drawing after current publication, rather than
        // treating a requested transform or a fixed-delay capture as readiness.
        until_with_diagnostics(
            "current Fit preview drawing matches its transform",
            || {
                let snapshot = gtk::Snapshot::new();
                gtk::WidgetPaintable::new(Some(*pane)).snapshot(
                    &snapshot,
                    viewport[0],
                    viewport[1],
                );
                let Some(node) = snapshot.to_node().and_then(|n| preview_node(&n)) else {
                    return false;
                };
                let drawn_texture = node
                    .downcast_ref::<gtk::gsk::TextureScaleNode>()
                    .map(|n| n.texture())
                    .or_else(|| {
                        node.downcast_ref::<gtk::gsk::TextureNode>()
                            .map(|n| n.texture())
                    });
                if drawn_texture != pane.texture() {
                    return false;
                }
                let bounds = node.bounds();
                [bounds.x(), bounds.y(), bounds.width(), bounds.height()]
                    .into_iter()
                    .zip(rect)
                    .all(|(actual, expected)| (f64::from(actual) - expected).abs() <= 1.)
            },
            || {
                format!(
                    "pane {} expected drawing {rect:?}; {}",
                    i + 1,
                    pane_diagnostics()
                )
            },
        );
    }
    // Grid pixel remainders can give panes unequal viewports; each pane's
    // independently fitted scale is verified above.
    // Stale opening work must not publish after two rapid replacements.
    let stamp = c.published_stamp();
    replace(&c, &directory.join("broken.jpg"));
    replace(&c, &third);
    until("replacement rejects stale open result", || {
        c.published_stamp() > stamp && c.texture().is_some()
    });
    let bytes = std::fs::read(&third).unwrap();
    delete_candidate(&window, &c, "cancel deletion", "cancel");
    assert_eq!(std::fs::read(&third).unwrap(), bytes);
    // Deterministic source-removal failure: a nonempty generated directory occupies
    // the same named path after replacement; only generated inputs are touched.
    std::fs::remove_file(&third).unwrap();
    std::fs::create_dir(&third).unwrap();
    std::fs::write(third.join("owned"), b"owned").unwrap();
    delete_candidate(&window, &c, "filesystem deletion error", "delete");
    assert!(third.is_dir());
    assert!(c.texture().is_some());
    std::fs::remove_dir_all(&third).unwrap();
    std::fs::write(&third, &bytes).unwrap();
    let stamp = c.published_stamp();
    replace(&c, &third);
    until("candidate reloaded before deletion", || {
        c.published_stamp() > stamp
    });
    delete_candidate(&window, &c, "successful deletion", "delete");
    assert!(!third.exists());
    assert!(
        c.is_mapped(),
        "successful file deletion preserves numbered slot"
    );
    assert!(labels(&window).iter().any(|s| s.contains("File deleted")));
    assert_eq!(
        std::fs::read(directory.join("a.jpg")).unwrap(),
        std::fs::read(fixtures.join("baseline.jpg")).unwrap()
    );
    activate(&window, "browser");
    until("return to Browser", || grid.is_mapped());
    assert_eq!(selection.selection().size(), 2);
    assert_eq!(location.text().as_str(), directory.to_str().unwrap());
    // Invalid locations retain the previous successful folder and selection.
    location.set_text(directory.join("missing-folder").to_str().unwrap());
    location.emit_by_name::<()>("activate", &[]);
    until("honest folder error", || {
        labels(&window)
            .iter()
            .any(|s| s.contains("Folder unavailable:"))
    });
    assert_eq!(selection.n_items(), 5);
    assert_eq!(selection.selection().size(), 2);
    assert_eq!(location.text().as_str(), directory.to_str().unwrap());
    activate(&window, "open-selected");
    let editor = named(&window, "editor-canvas")
        .downcast::<Canvas>()
        .unwrap();
    until("selected images in Editor", || {
        editor.is_mapped() && editor.texture().is_some() && tabs(&window) == 2
    });
    let edit_stamp = editor.published_stamp();
    activate(&window, "edit-image");
    until("photograph is prepared for editing", || {
        window.lookup_action("add-adjustment").unwrap().is_enabled()
    });
    activate(&window, "add-adjustment");
    until("edited image", || {
        editor.published_stamp() > edit_stamp
            && editor.texture().is_some()
            && labels(&window)
                .iter()
                .any(|s| s.contains("Current preview") && s.contains("Unsaved"))
    });
    let expected_content = texture_content(&editor.texture().unwrap());
    activate(&window, "browser");
    let compare_stamp = a.published_stamp();
    activate(&window, "compare-selected");
    until("comparison from open snapshots", || {
        a.is_mapped()
            && a.texture().is_some()
            && b.texture().is_some()
            && a.published_stamp() > compare_stamp
    });
    a.grab_focus();
    key(&window, gdk::Key::w, gdk::ModifierType::CONTROL_MASK);
    until("Ctrl-W closes comparison route", || grid.is_mapped());
    assert_eq!(tabs(&window), 2, "route close retains dirty tabs");
    activate(&window, "editor");
    until("dirty Editor retained", || {
        editor.is_mapped()
            && editor.texture().is_some()
            && labels(&window)
                .iter()
                .any(|s| s.contains("Current preview") && s.contains("Unsaved"))
    });
    assert_eq!(tabs(&window), 2);
    assert_eq!(
        texture_content(&editor.texture().unwrap()),
        expected_content,
        "route return retains edited image dimensions and pixels"
    );
    assert!(labels(&window).iter().any(|s| s.contains("Unsaved")));
    // A multi-file open keeps both successes when the third file fails.
    activate(&window, "browser");
    selection.select_all();
    activate(&window, "open-selected");
    until("individual decode error", || {
        tabs(&window) == 3
            && labels(&window)
                .iter()
                .any(|s| s.contains("could not be opened"))
    });
    activate(&window, "browser");
    selection.select_item(2, true);
    activate(&window, "open-selected");
    until("successful document survives failed sibling", || {
        editor.is_mapped() && editor.texture().is_some()
    });
    assert_eq!(
        tabs(&window),
        3,
        "existing dirty tabs are selected, never replaced"
    );
    assert!(labels(&window).iter().any(|s| s.contains("Unsaved")));
    // Browser selection of five is explicitly refused, with no silent truncation.
    activate(&window, "browser");
    std::fs::copy(directory.join("a.jpg"), directory.join("d.jpg")).unwrap();
    std::fs::copy(directory.join("b.png"), directory.join("e.png")).unwrap();
    activate(&window, "folder-refresh");
    until("five images plus folder and text file", || {
        selection.n_items() == 7
    });
    selection.select_all();
    until("five-selection Compare disabled", || {
        !window
            .lookup_action("compare-selected")
            .unwrap()
            .is_enabled()
    });
    assert_eq!(selection.selection().size(), 7);
    assert!(grid.is_mapped());
    // Removing the last selected type must publish All types with matching files.
    let types_menu = named(&window, "browser-types-menu")
        .downcast::<gtk::MenuButton>()
        .unwrap();
    let types_popup = types_menu.popover().unwrap();
    let types_list = descendants(types_popup.upcast_ref())
        .into_iter()
        .find_map(|w| w.downcast::<gtk::ListView>().ok())
        .expect("Browser type choices");
    let types = types_list
        .model()
        .and_downcast::<gtk::SingleSelection>()
        .unwrap();
    let jpg = (0..types.n_items())
        .find(|at| {
            types
                .item(*at)
                .and_downcast::<gtk::StringObject>()
                .is_some_and(|s| s.string() == "JPG")
        })
        .unwrap();
    types_menu.popup();
    types_list.emit_by_name::<()>("activate", &[&jpg]);
    assert!(!types_popup.is_mapped());
    until("JPG files and navigable folder published", || {
        selection.n_items() == 4
    });
    for name in ["a.jpg", "broken.jpg", "d.jpg"] {
        std::fs::remove_file(directory.join(name)).unwrap();
    }
    activate(&window, "folder-refresh");
    until("missing type falls back with PNG files", || {
        selection.n_items() == 4
            && types
                .selected_item()
                .and_downcast::<gtk::StringObject>()
                .is_some_and(|s| s.string() == "All types")
    });
    window.close();
    until("owned dirty-close cleanup", || {
        if let Some(dialog) = gtk::Window::list_toplevels()
            .into_iter()
            .find_map(|w| w.downcast::<adw::MessageDialog>().ok())
        {
            dialog.response("discard");
        }
        app.windows().is_empty()
    });
    let retired = Instant::now() + Duration::from_millis(100);
    until("worker retirement", || Instant::now() >= retired);
    app.quit();
    std::fs::remove_dir_all(directory).unwrap();
}
