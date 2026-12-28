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
    assert!(!descendants(window.upcast_ref()).iter().any(|widget| {
        widget.has_css_class("document-tab") || widget.has_css_class("document-tabs")
    }));
    usize::from(
        named(window, "editor-canvas")
            .downcast::<Canvas>()
            .unwrap()
            .texture()
            .is_some(),
    )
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
    use visualysium_desktop::worker::{
        take_loading_publications, Completion, Job, Opened, Task, Worker,
    };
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
    let edge =
        (editor.width().max(editor.height()) * editor.scale_factor()).clamp(1440, 2560) as u32;
    for name in ["photo.jpg", "photo.png", "photo.tiff"] {
        oracle
            .enqueue(Job {
                tab: 100,
                ticket: 0,
                cancel: CancelToken::default(),
                task: Task::ViewOpen {
                    path: Path::new(&folder).join(name),
                    edge,
                    use_warm_fit: false,
                    detail: None,
                },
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
            assert!(
                take_loading_publications().is_empty(),
                "viewing prepares no editing document"
            );
            assert!(!labels(&window).iter().any(|s| s.contains("Unsaved")));
            println!(
                "native_loading rep={repetition} name={name} ready_us={} settled_us={} heartbeat_ticks={} max_gap_us={} viewer_stamp={stamp} rss={:?}",
                ready.as_micros(),
                started.elapsed().as_micros(),
                ticks.get(),
                max_gap.get().as_micros(),
                std::fs::read_to_string("/proc/self/status")
                    .unwrap()
                    .lines()
                    .filter(|line| line.starts_with("VmRSS:") || line.starts_with("VmHWM:"))
                    .collect::<Vec<_>>()
            );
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
#[test]
fn native_welcome_recent_locations() {
    assert_eq!(
        std::env::var("VISUALYSIUM_PRIVATE_DISPLAY").as_deref(),
        Ok("1")
    );
    let state = std::env::temp_dir().join(glib::uuid_string_random().as_str());
    let store = state.join("visualysium");
    std::fs::create_dir_all(&store).unwrap();
    let locations = (0..8)
        .map(|index| {
            let folder = state.join(format!("{index}-{}", "long photograph folder ".repeat(6)));
            std::fs::create_dir(&folder).unwrap();
            format!("\"{}\"", gio::File::for_path(folder).uri())
        })
        .collect::<Vec<_>>();
    std::fs::write(
        store.join("recent_locations.json"),
        format!(r#"{{"version":1,"locations":[{}]}}"#, locations.join(",")),
    )
    .unwrap();
    let status = std::process::Command::new("dbus-run-session")
        .arg("--")
        .arg(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            "native_welcome_recent_locations_isolated",
            "--nocapture",
        ])
        .env("XDG_STATE_HOME", &state)
        .status()
        .unwrap();
    std::fs::remove_dir_all(state).unwrap();
    assert!(status.success(), "recent locations smoke: {status}");
}

#[test]
#[ignore = "launched by native_welcome_recent_locations with isolated persisted state"]
fn native_welcome_recent_locations_isolated() {
    adw::init().expect("owned private GTK display");
    let app = visualysium_desktop::application();
    app.register(None::<&gio::Cancellable>).unwrap();
    let window = visualysium_desktop::create_window(&app);
    window.present();
    let recents = named(&window, "welcome-recents");
    let scroll = recents
        .ancestor(gtk::ScrolledWindow::static_type())
        .and_downcast::<gtk::ScrolledWindow>()
        .unwrap();
    let group = scroll.ancestor(adw::Clamp::static_type()).unwrap();
    let viewport = scroll.child().and_downcast::<gtk::Viewport>().unwrap();
    let rows = recents.observe_children();
    assert_eq!(rows.n_items(), 8);
    until("compact eight-entry recents", || {
        scroll.is_mapped()
            && scroll.width() <= 464
            && viewport.height() == 5 * 36
            && recents.height() == 8 * 36
    });
    let actions = descendants(&named(&window, "welcome-actions"))
        .into_iter()
        .filter_map(|widget| widget.downcast::<gtk::Button>().ok())
        .collect::<Vec<_>>();
    let group_bounds = group.compute_bounds(&window).unwrap();
    let labels = ["Browse Pictures", "Open Folder…", "New Canvas"];
    assert_eq!(actions.len(), labels.len());
    for (button, label) in actions.into_iter().zip(labels) {
        assert_eq!(button.label().as_deref(), Some(label));
        assert!(button.is_mapped(), "{label} is visible");
        let bounds = button.compute_bounds(&window).unwrap();
        assert!(
            bounds.y() + bounds.height() <= group_bounds.y(),
            "{label} overlaps Recent Locations: {bounds:?}, {group_bounds:?}"
        );
    }
    assert_eq!(recents.first_child().unwrap().height(), 36);
    let recent_scroll = scroll.vadjustment();
    recent_scroll.set_value(108.);
    until("scroll reaches the three rows beyond the viewport", || {
        recent_scroll.value() == 108.
            && recent_scroll.page_size() == 180.
            && recent_scroll.upper() == 288.
    });
    recent_scroll.set_value(0.);
    assert_eq!(scroll.hscrollbar_policy(), gtk::PolicyType::Never);
    let focus = || gtk::prelude::GtkWindowExt::focus(&window);
    let window_id = native_window_id(&window);
    assert!(recents
        .first_child()
        .unwrap()
        .first_child()
        .unwrap()
        .grab_focus());
    xdotool(&["key", "--window", &window_id, "Tab"]);
    let first_remove = recents.first_child().unwrap().last_child().unwrap();
    until("Tab reaches the first row's Remove", || {
        focus().as_ref() == Some(&first_remove)
    });
    xdotool(&["key", "--window", &window_id, "Down"]);
    let second_remove = rows
        .item(1)
        .and_downcast::<gtk::Widget>()
        .unwrap()
        .last_child()
        .unwrap();
    until("Down preserves the Remove column", || {
        focus().as_ref() == Some(&second_remove)
    });
    for remaining in (0..8).rev() {
        let remove = recents
            .first_child()
            .unwrap()
            .last_child()
            .and_downcast::<gtk::Button>()
            .unwrap();
        remove.emit_clicked();
        assert_eq!(rows.n_items(), remaining);
        if let Some(next) = recents.first_child() {
            assert_eq!(focus(), next.last_child());
            until_with_diagnostics(
                "recent viewport follows the visible row count",
                || {
                    viewport.height() == remaining.min(5) as i32 * 36
                        && recents.height() == remaining as i32 * 36
                },
                || {
                    format!("rows={remaining}, scroll={}, viewport={}, content={}, first={}, page={}, upper={}",
                    scroll.height(), viewport.height(), recents.height(), next.height(),
                    scroll.vadjustment().page_size(), scroll.vadjustment().upper())
                },
            );
        } else {
            assert_eq!(focus(), Some(named(&window, "welcome-open-photo")));
            assert!(!group.is_visible());
        }
    }
    window.close();
    app.quit();
}

fn key(window: &adw::ApplicationWindow, key: gdk::Key, modifiers: gdk::ModifierType) {
    let controllers = window.observe_controllers();
    let handled = (0..controllers.n_items())
        .filter_map(|i| {
            controllers
                .item(i)
                .and_downcast::<gtk::EventControllerKey>()
        })
        .any(|controller| {
            controller.emit_by_name::<bool>("key-pressed", &[&key, &0u32, &modifiers])
        });
    assert!(handled, "comparison key {key:?} handled");
}

#[test]
#[ignore = "run separately on the owned private GTK display"]
fn native_escape_cancels_pending_location_and_restores_filter() {
    assert_eq!(
        std::env::var("VISUALYSIUM_PRIVATE_DISPLAY").as_deref(),
        Ok("1")
    );
    adw::init().unwrap();
    let folder = std::env::temp_dir().join(format!("vlys-t105-filter-{}", std::process::id()));
    let target = folder.join("target");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::write(folder.join("keep.txt"), "kept").unwrap();
    std::fs::write(folder.join("hide.txt"), "hidden").unwrap();
    std::fs::write(target.join("target.txt"), "not published").unwrap();

    let app = visualysium_desktop::application();
    app.register(None::<&gio::Cancellable>).unwrap();
    app.open(&[gio::File::for_path(&folder)], "");
    let window = app.windows()[0]
        .clone()
        .downcast::<adw::ApplicationWindow>()
        .unwrap();
    let grid = named(&window, "browser-grid")
        .downcast::<gtk::GridView>()
        .unwrap();
    let search = named(&window, "browser-search")
        .downcast::<gtk::SearchEntry>()
        .unwrap();
    let location = named(&window, "browser-location")
        .downcast::<gtk::Entry>()
        .unwrap();
    until("confirmed source folder", || {
        grid.is_mapped()
            && location.text().as_str() == folder.to_str().unwrap()
            && grid.model().is_some_and(|model| model.n_items() == 3)
    });
    search.set_text("keep");
    until("confirmed filename filter", || {
        grid.model().unwrap().n_items() == 1
    });
    let selection = grid.model().and_downcast::<gtk::MultiSelection>().unwrap();
    let filtered = selection.model().unwrap();
    assert!(selection.select_item(0, true));

    key(&window, gdk::Key::l, gdk::ModifierType::CONTROL_MASK);
    assert!(location.is_mapped());
    location.set_text(target.to_str().unwrap());
    location.emit_by_name::<()>("activate", &[]);
    assert!(location.is_mapped());
    let controllers = location.observe_controllers();
    let handled = (0..controllers.n_items())
        .filter_map(|index| {
            controllers
                .item(index)
                .and_downcast::<gtk::EventControllerKey>()
        })
        .any(|controller| {
            controller.emit_by_name::<bool>(
                "key-pressed",
                &[&gdk::Key::Escape, &0u32, &gdk::ModifierType::empty()],
            )
        });
    assert!(handled);
    assert_eq!(search.text(), "keep");
    assert_eq!(location.text().as_str(), folder.to_str().unwrap());
    assert_eq!(selection.model(), Some(filtered));
    assert_eq!(selection.n_items(), 1);
    assert!(selection.is_selected(0));
    until("restored folder view", || !location.is_mapped());
    assert_eq!(search.text(), "keep");
    assert_eq!(selection.n_items(), 1);
    window.close();
    app.quit();
    std::fs::remove_dir_all(folder).unwrap();
}

#[test]
fn native_viewer_escape_reuses_the_warmed_folder() {
    assert_eq!(
        std::env::var("VISUALYSIUM_PRIVATE_DISPLAY").as_deref(),
        Ok("1")
    );
    if std::env::var_os("VISUALYSIUM_T136_SMOKE_CHILD").is_none() {
        let status = std::process::Command::new("dbus-run-session")
            .arg("--")
            .arg(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "native_viewer_escape_reuses_the_warmed_folder",
                "--nocapture",
            ])
            .env("VISUALYSIUM_T136_SMOKE_CHILD", "1")
            .status()
            .unwrap();
        assert!(status.success(), "Viewer to Browse smoke: {status}");
        return;
    }

    adw::init().unwrap();
    let folder = std::env::temp_dir().join(format!("vlys-t136-{}", std::process::id()));
    std::fs::create_dir(&folder).unwrap();
    let image = folder.join("photo.jpg");
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../visualysium-formats/tests/data/common-raster/baseline.jpg");
    std::fs::copy(fixture, &image).unwrap();
    let app = visualysium_desktop::application();
    app.register(None::<&gio::Cancellable>).unwrap();
    app.open(&[gio::File::for_path(&image)], "");
    let window = app.windows()[0]
        .clone()
        .downcast::<adw::ApplicationWindow>()
        .unwrap();
    let canvas = named(&window, "editor-canvas")
        .downcast::<Canvas>()
        .unwrap();
    let grid = named(&window, "browser-grid")
        .downcast::<gtk::GridView>()
        .unwrap();
    let selection = grid.model().and_downcast::<gtk::MultiSelection>().unwrap();
    until("Viewer fit and warmed parent folder", || {
        canvas.is_mapped() && canvas.texture().is_some() && selection.n_items() == 1
    });
    assert!(!grid.is_mapped());
    let warmed = selection.model().unwrap();
    let late = folder.join("added-after-warmup.txt");
    std::fs::write(late, "visible only after a refresh").unwrap();

    key(&window, gdk::Key::Escape, gdk::ModifierType::empty());
    assert!(grid.is_mapped());
    assert_eq!(selection.model().as_ref(), Some(&warmed));
    until("mapped photo tile paints its ready texture", || {
        assert_eq!(selection.model().as_ref(), Some(&warmed));
        assert_eq!(selection.n_items(), 1);
        descendants(grid.upcast_ref()).into_iter().any(|tile| {
            if !tile.is_mapped() || !tile.has_css_class("browser-tile") {
                return false;
            }
            descendants(&tile).into_iter().any(|widget| {
                let Ok(picture) = widget.downcast::<gtk::Picture>() else {
                    return false;
                };
                assert!(!picture.has_css_class("thumbnail-reveal"));
                picture.paintable().is_some()
            })
        })
    });

    activate(&window, "folder-refresh");
    until("explicit refresh discovers the new file", || {
        selection.n_items() == 2
    });
    window.close();
    app.quit();
    std::fs::remove_dir_all(folder).unwrap();
}

#[test]
fn native_slice_a_browse_in_isolated_process() {
    assert_eq!(
        std::env::var("VISUALYSIUM_PRIVATE_DISPLAY").as_deref(),
        Ok("1")
    );
    let status = std::process::Command::new("dbus-run-session")
        .arg("--")
        .arg(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            "native_slice_a_browse_controls_and_thousand_row_open",
            "--nocapture",
        ])
        .status()
        .unwrap();
    assert!(status.success(), "Slice A smoke: {status}");
}

#[test]
#[ignore = "run separately on the owned private GTK display"]
fn native_slice_a_browse_controls_and_thousand_row_open() {
    assert_eq!(
        std::env::var("VISUALYSIUM_PRIVATE_DISPLAY").as_deref(),
        Ok("1")
    );
    adw::init().unwrap();
    let fixture = std::env::temp_dir().join(format!("vlys-t115-{}", std::process::id()));
    let large = fixture.join("large");
    std::fs::create_dir_all(&large).unwrap();
    std::fs::create_dir_all(large.join("nested")).unwrap();
    for index in 0..999 {
        std::fs::write(large.join(format!("row-{index:04}.txt")), b"facts").unwrap();
    }
    let photo =
        gtk::gdk_pixbuf::Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, false, 8, 1536, 1024)
            .unwrap();
    photo.fill(0x305080ff);
    photo.savev(fixture.join("photo.png"), "png", &[]).unwrap();
    let fixture = fixture.canonicalize().unwrap();
    let large = fixture.join("large");

    let app = visualysium_desktop::application();
    app.register(None::<&gio::Cancellable>).unwrap();
    app.open(&[gio::File::for_path(&fixture)], "");
    let window = app.windows()[0]
        .clone()
        .downcast::<adw::ApplicationWindow>()
        .unwrap();
    let grid = named(&window, "browser-grid")
        .downcast::<gtk::GridView>()
        .unwrap();
    let search = named(&window, "browser-search")
        .downcast::<gtk::SearchEntry>()
        .unwrap();
    let location = named(&window, "browser-location")
        .downcast::<gtk::Entry>()
        .unwrap();
    let tree = named(&window, "browser-folder-tree")
        .downcast::<gtk::ListView>()
        .unwrap();
    let picture = named(&window, "browser-selected-preview")
        .downcast::<gtk::Picture>()
        .unwrap();
    let find_row = |path: &Path| {
        descendants(tree.upcast_ref())
            .into_iter()
            .filter_map(|widget| widget.downcast::<gtk::TreeExpander>().ok())
            .find(|row| {
                row.is_mapped()
                    && row
                        .child()
                        .and_then(|body| body.last_child())
                        .is_some_and(|label| label.tooltip_text().as_deref() == path.to_str())
            })
    };
    until_with_diagnostics(
        "initial directory and grid",
        || {
            window.is_mapped()
                && grid
                    .model()
                    .expect("permanently attached Grid selection")
                    .n_items()
                    == 2
                && location.text().as_str() == fixture.to_str().unwrap()
        },
        || {
            format!(
                "location={}, grid={}, tree={}, current row mapped={}",
                location.text(),
                grid.model().map_or(0, |model| model.n_items()),
                tree.model().map_or(0, |model| model.n_items()),
                find_row(&fixture).is_some(),
            )
        },
    );
    let selection = grid.model().unwrap();
    let tree_model = tree
        .model()
        .and_downcast::<gtk::NoSelection>()
        .unwrap()
        .model()
        .and_downcast::<gtk::TreeListModel>()
        .unwrap();
    let mut fixture_row = tree_model.child_row(0).unwrap();
    for folder in fixture
        .ancestors()
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .skip(1)
    {
        let siblings =
            visualysium_desktop::browser::list(folder.parent().unwrap(), &Default::default())
                .unwrap();
        let index = visualysium_desktop::browser::ordered(
            &siblings,
            "",
            "",
            visualysium_desktop::browser::Sort::Name,
            false,
        )
        .into_iter()
        .filter(|entry| entry.directory)
        .position(|entry| entry.path == folder)
        .unwrap() as u32;
        fixture_row.set_expanded(true);
        until_with_diagnostics(
            "fixture ancestor loads target child",
            || fixture_row.child_row(index).is_some(),
            || format!("{} at sibling index {index}", folder.display()),
        );
        fixture_row = fixture_row.child_row(index).unwrap();
    }
    let tree_scroll = tree
        .ancestor(gtk::ScrolledWindow::static_type())
        .and_downcast::<gtk::ScrolledWindow>()
        .expect("folder tree scroll viewport");
    let show_row = |row: &gtk::TreeListRow, path: &Path| {
        until_with_diagnostics(
            "folder tree row is realized",
            || {
                let viewport = tree_scroll.vadjustment();
                if !tree.is_mapped() || viewport.page_size() <= 0.0 {
                    return false;
                }
                if find_row(path).is_some_and(|expander| {
                    expander.list_row().as_ref() == Some(row)
                        && expander.compute_bounds(&tree).is_some_and(|bounds| {
                            bounds.height() > 0.0
                                && bounds.y() >= 0.0
                                && bounds.y() + bounds.height() <= tree.height() as f32 + 1.0
                        })
                }) {
                    return true;
                }
                let position = row.position();
                if position < tree_model.n_items() {
                    tree.scroll_to(position, gtk::ListScrollFlags::NONE, None);
                }
                false
            },
            || {
                let viewport = tree_scroll.vadjustment();
                format!(
                    "{} at tree position {} of {}, viewport y={} page={} upper={}",
                    path.display(),
                    row.position(),
                    tree_model.n_items(),
                    viewport.value(),
                    viewport.page_size(),
                    viewport.upper(),
                )
            },
        );
    };
    show_row(&fixture_row, &fixture);
    fixture_row.set_expanded(true);
    until("current tree row lazily loads its first child", || {
        fixture_row.child_row(0).is_some()
    });
    let large_tree_row = fixture_row.child_row(0).unwrap();
    show_row(&large_tree_row, &large);
    let native = native_window_id(&window);
    xdotool(&["windowfocus", &native]);
    assert_eq!(search.placeholder_text().as_deref(), Some("Search"));
    assert!(!search.hexpands());
    assert!(
        (112..=200).contains(&search.width()),
        "Search width {}",
        search.width()
    );
    let search_idle_width = search.width();
    let view_modes = named(&window, "browser-view-modes");
    let sort_menu = named(&window, "browser-sort-menu");
    let sort_bounds = sort_menu.compute_bounds(&window).unwrap();
    let search_bounds = search.compute_bounds(&window).unwrap();
    let modes_bounds = view_modes.compute_bounds(&window).unwrap();
    let grid_bounds = grid.compute_bounds(&window).unwrap();
    assert!(
        (search_bounds.y() - modes_bounds.y()).abs() <= 8.0
            && modes_bounds.y() < grid_bounds.y()
            && sort_bounds.x() > modes_bounds.x()
            && search_bounds.x() > sort_bounds.x(),
        "Single-bar native-explorer Browse header places View/Sort split and Search on one row directly above the grid (search={search_bounds:?}, modes={modes_bounds:?}, sort={sort_bounds:?}, grid={grid_bounds:?})",
    );
    assert!(!picture.is_focusable(), "empty Preview is not a tab stop");
    grid.grab_focus();
    xdotool(&["key", "ctrl+f"]);
    until("Ctrl+F focuses and expands Search", || {
        gtk::prelude::GtkWindowExt::focus(&window).is_some_and(|focus| {
            &focus == search.upcast_ref::<gtk::Widget>() || focus.is_ancestor(&search)
        }) && search.has_css_class("search-active")
            && search.width() > search_idle_width + 40
    });
    xdotool(&["type", "photo"]);
    until("filtered to photo", || grid.model().unwrap().n_items() == 1);
    xdotool(&["key", "ctrl+f"]);
    until("Ctrl+F selects current query", || {
        search.selection_bounds() == Some((0, 5))
    });
    xdotool(&["key", "Escape"]);
    until("Escape clears, shrinks Search, and focuses grid", || {
        search.text().is_empty()
            && !search.has_css_class("search-active")
            && search.width() <= search_idle_width + 8
            && grid.model().unwrap().n_items() == 2
            && gtk::prelude::GtkWindowExt::focus(&window).is_some_and(|focus| {
                focus == grid.clone().upcast::<gtk::Widget>() || focus.is_ancestor(&grid)
            })
    });

    let before = gtk::prelude::GtkWindowExt::focus(&window).unwrap();
    activate(&window, "search");
    let get_dialog = || {
        gtk::Window::list_toplevels()
            .into_iter()
            .filter_map(|widget| widget.downcast::<gtk::Window>().ok())
            .find(|candidate| candidate.title().as_deref() == Some("Search editor actions"))
    };
    let mut action_entry = None;
    until("action search entry", || {
        action_entry = get_dialog().and_then(|dialog| {
            descendants(dialog.upcast_ref())
                .into_iter()
                .find_map(|widget| widget.downcast::<gtk::SearchEntry>().ok())
        });
        action_entry.as_ref().is_some_and(WidgetExt::is_mapped)
    });
    let dialog = get_dialog().unwrap();
    assert!(descendants(dialog.upcast_ref())
        .iter()
        .any(|widget| widget.is::<adw::HeaderBar>()));
    assert!(descendants(dialog.upcast_ref())
        .iter()
        .any(|widget| widget.has_css_class("close") && widget.is_mapped()));
    let action_entry = action_entry.unwrap();
    action_entry.set_text("not a matching app command");
    let dialog_native = native_window_id(&dialog);
    xdotool(&["windowfocus", &dialog_native]);
    assert!(action_entry.grab_focus());
    xdotool(&["key", "Escape"]);
    until("dismissal restores focus", || {
        !dialog.is_mapped() && gtk::prelude::GtkWindowExt::focus(&window).as_ref() == Some(&before)
    });
    xdotool(&["windowfocus", &native]);

    let folders = named(&window, "browser-folders-disclosure")
        .downcast::<gtk::ToggleButton>()
        .unwrap();
    let favorites = named(&window, "browser-places-disclosure")
        .downcast::<gtk::ToggleButton>()
        .unwrap();
    assert!(
        !favorites.is_ancestor(&folders) && favorites.is_active() && folders.is_active(),
        "Favorites and Folders are independent sibling disclosure sections"
    );
    let preview = named(&window, "browser-preview-toggle")
        .downcast::<gtk::ToggleButton>()
        .unwrap();
    let pane = named(&window, "browser-tree-preview")
        .downcast::<gtk::Paned>()
        .unwrap();
    selection.select_item(1, true);
    until("small preview", || {
        picture.paintable().is_some() && picture.height() > 0
    });
    let selection_bar = named(&window, "browser-selection-actions");
    until("selection bar maps in status bar", || {
        selection_bar.is_mapped() && selection_bar.width() > 0
    });
    let open_btn = descendants(&selection_bar)
        .into_iter()
        .filter_map(|w| w.downcast::<gtk::Button>().ok())
        .find(|b| b.action_name().as_deref() == Some("win.open-selected"))
        .expect("Open selected action");
    assert_eq!(open_btn.label().as_deref(), Some("Open"));
    let compare_btn = descendants(&selection_bar)
        .into_iter()
        .filter_map(|w| w.downcast::<gtk::Button>().ok())
        .find(|b| b.label().as_deref() == Some("Compare (P)"))
        .expect("Compare button");
    let status_bar = named(&window, "status-bar");
    let open_bounds = open_btn.compute_bounds(&status_bar).unwrap();
    let compare_bounds = compare_btn.compute_bounds(&status_bar).unwrap();
    assert!(
        selection_bar.is_ancestor(&status_bar) && compare_bounds.x() > open_bounds.x(),
        "Open and Compare (P) sit inside status-bar (open_x={}, compare_x={})",
        open_bounds.x(),
        compare_bounds.x(),
    );
    assert!(picture.is_focusable());
    assert!(picture.grab_focus());
    selection.select_item(0, true);
    assert!(!picture.is_focusable(), "folder Preview is not a tab stop");
    assert!(
        gtk::prelude::GtkWindowExt::focus(&window).is_some_and(|focus| {
            &focus == grid.upcast_ref::<gtk::Widget>() || focus.is_ancestor(&grid)
        })
    );
    selection.select_item(1, true);
    until("photo preview returns", || picture.paintable().is_some());
    let initial_height = picture.height();
    let handle = descendants(pane.upcast_ref())
        .into_iter()
        .find(|widget| {
            widget.css_name() == "separator" && widget.parent().as_ref() == Some(pane.upcast_ref())
        })
        .expect("vertical preview divider");
    move_pointer(&window, &native, &handle);
    xdotool(&["mousedown", "1"]);
    xdotool(&["mousemove_relative", "--", "0", "-48"]);
    xdotool(&["mouseup", "1"]);
    until("vertical divider drag enlarges Preview", || {
        picture.height() > initial_height
    });
    let short_height = picture.height();
    favorites.set_active(false);
    folders.set_active(false);
    until("reclaimed sidebar space gives larger preview", || {
        !tree.is_mapped() && picture.height() > short_height
    });
    let mut ancestor = pane.parent();
    let sidebar_split = loop {
        let widget = ancestor.expect("horizontal Browser sidebar split");
        if let Some(split) = widget.downcast_ref::<gtk::Paned>() {
            if split.orientation() == gtk::Orientation::Horizontal {
                break split.clone();
            }
        }
        ancestor = widget.parent();
    };
    sidebar_split.set_position(600);
    let preview_texture_width = || {
        picture
            .paintable()
            .and_downcast::<gdk::Texture>()
            .map_or(0, |texture| texture.width())
    };
    until_with_diagnostics(
        "selected preview receives a larger decode",
        || preview_texture_width() > 256,
        || {
            format!(
                "sidebar position={}, preview={}x{}, texture width={}",
                sidebar_split.position(),
                picture.width(),
                picture.height(),
                preview_texture_width(),
            )
        },
    );
    assert_eq!(picture.content_fit(), gtk::ContentFit::Contain);
    preview.set_active(false);
    until("collapsed preview is unmapped", || !picture.is_mapped());
    assert!(!folders.is_active());
    preview.set_active(true);
    favorites.set_active(true);
    folders.set_active(true);

    until("Folders is mapped after reopening", || tree.is_mapped());
    show_row(&large_tree_row, &large);
    let large_row = find_row(&large).unwrap();
    let chevron = descendants(large_row.upcast_ref())
        .into_iter()
        .find(|widget| {
            widget != large_row.upcast_ref::<gtk::Widget>()
                && widget.css_name() == "expander"
                && widget.width() > 0
        })
        .expect("native row expander");
    move_pointer(&window, &native, &chevron);
    xdotool(&["click", "1"]);
    until("chevron lazily expands without opening", || {
        large_tree_row.is_expanded() && large_tree_row.child_row(0).is_some()
    });
    assert_eq!(location.text().as_str(), fixture.to_str().unwrap());

    for dismiss in [true, false] {
        show_row(&large_tree_row, &large);
        assert!(selection.select_item(1, true));
        key(&window, gdk::Key::l, gdk::ModifierType::CONTROL_MASK);
        assert!(location.is_mapped());
        location.set_text("unsubmitted draft");
        assert!(tree.grab_focus());
        tree.emit_by_name::<()>("activate", &[&large_tree_row.position()]);
        assert_eq!(selection.n_items(), 0);
        if dismiss {
            key(&window, gdk::Key::Escape, gdk::ModifierType::empty());
            assert!(!location.is_mapped());
            assert_eq!(selection.n_items(), 0, "Escape restored the old rows");
        }
        until(
            "tree navigation commits while a location draft exists",
            || {
                !location.is_mapped()
                    && location.text().as_str() == large.to_str().unwrap()
                    && selection.n_items() == 1000
            },
        );
        assert!(
            gtk::prelude::GtkWindowExt::focus(&window).is_some_and(|focus| {
                &focus == tree.upcast_ref::<gtk::Widget>() || focus.is_ancestor(&tree)
            })
        );
        show_row(&fixture_row, &fixture);
        tree.emit_by_name::<()>("activate", &[&fixture_row.position()]);
        until(
            "tree returns to the parent after the draft regression",
            || location.text().as_str() == fixture.to_str().unwrap() && selection.n_items() == 2,
        );
    }

    let clock = window.frame_clock().unwrap();
    let mut switched = Vec::new();
    let mut actionable = Vec::new();
    let mut click_command = Vec::new();
    for _ in 0..20 {
        show_row(&large_tree_row, &large);
        let clicked = std::rc::Rc::new(std::cell::Cell::new(Instant::now()));
        let samples = std::rc::Rc::new(std::cell::Cell::new((None::<Duration>, None::<Duration>)));
        let crumbs = named(&window, "browser-breadcrumbs");
        let desired = large.clone();
        let reference = samples.clone();
        let timer = clicked.clone();
        let painted_grid = grid.clone();
        let watch = clock.connect_after_paint(move |_| {
            let (mut marker, mut rows) = reference.get();
            if marker.is_none()
                && descendants(&crumbs).iter().any(|crumb| {
                    crumb.has_css_class("crumb-leaf")
                        && crumb.tooltip_text().as_deref() == desired.to_str()
                })
            {
                marker = Some(timer.get().elapsed());
            }
            if marker.is_some()
                && rows.is_none()
                && painted_grid
                    .model()
                    .is_some_and(|model| model.n_items() >= 20)
            {
                rows = Some(timer.get().elapsed());
            }
            reference.set((marker, rows));
        });
        move_pointer(
            &window,
            &native,
            &find_row(&large).unwrap().child().unwrap(),
        );
        clicked.set(Instant::now());
        xdotool(&["mousedown", "1", "mouseup", "1"]);
        click_command.push(clicked.get().elapsed());
        until("single row click opens the 1,000-entry folder", || {
            assert_eq!(grid.model().as_ref(), Some(&selection));
            samples.get().1.is_some()
                && location.text().as_str() == large.to_str().unwrap()
                && grid.model().is_some_and(|model| model.n_items() == 1000)
        });
        assert!(
            gtk::prelude::GtkWindowExt::focus(&window).is_some_and(|focus| &focus
                == tree.upcast_ref::<gtk::Widget>()
                || focus.is_ancestor(&tree))
        );
        clock.disconnect(watch);
        switched.push(samples.get().0.unwrap());
        actionable.push(samples.get().1.unwrap());
        show_row(&fixture_row, &fixture);
        move_pointer(
            &window,
            &native,
            &find_row(&fixture).unwrap().child().unwrap(),
        );
        xdotool(&["mousedown", "1", "mouseup", "1"]);
        until("return to parent by one row click", || {
            location.text().as_str() == fixture.to_str().unwrap()
                && grid.model().is_some_and(|model| model.n_items() == 2)
        });
    }
    switched.sort_unstable();
    actionable.sort_unstable();
    click_command.sort_unstable();
    eprintln!(
        "T115 20 local warm-grid samples: xdotool command p95={:?}; first switched paint p95={:?}; first actionable paint p95={:?}",
        click_command[18], switched[18], actionable[18]
    );
    assert!(switched[18] < Duration::from_millis(100));
    assert!(actionable[18] < Duration::from_millis(100));
    window.close();
    app.quit();
    std::fs::remove_dir_all(fixture).unwrap();
}

fn native_window_id(window: &impl IsA<gtk::Window>) -> String {
    let search = std::process::Command::new("xdotool")
        .args([
            "search",
            "--all",
            "--onlyvisible",
            "--pid",
            &std::process::id().to_string(),
        ])
        .output()
        .expect("native window lookup");
    let title = window.title().expect("native window title");
    String::from_utf8(search.stdout)
        .unwrap()
        .lines()
        .find(|id| {
            let name = std::process::Command::new("xdotool")
                .args(["getwindowname", id])
                .output()
                .unwrap();
            name.status.success()
                && String::from_utf8_lossy(&name.stdout).trim_end() == title.as_str()
        })
        .expect("owned native main window")
        .to_string()
}

fn xdotool(args: &[&str]) {
    let status = std::process::Command::new("xdotool")
        .args(args)
        .status()
        .unwrap();
    assert!(status.success(), "xdotool {args:?}");
}

fn move_pointer(window: &adw::ApplicationWindow, id: &str, widget: &impl IsA<gtk::Widget>) {
    let center = gtk::graphene::Point::new(widget.width() as f32 / 2., widget.height() as f32 / 2.);
    let native = widget.native().expect("native pointer surface");
    let point = widget
        .compute_point(native.dynamic_cast_ref::<gtk::Widget>().unwrap(), &center)
        .expect("native pointer target");
    let (left, top) = native.surface_transform();
    let (horizontal, vertical) = if let Some(popup) = native.surface().and_downcast::<gdk::Popup>()
    {
        assert_eq!(popup.parent(), window.surface());
        (
            f64::from(point.x()) - left + f64::from(popup.position_x()),
            f64::from(point.y()) - top + f64::from(popup.position_y()),
        )
    } else {
        (f64::from(point.x()) + left, f64::from(point.y()) + top)
    };
    let scale = f64::from(window.scale_factor());
    let horizontal = (horizontal * scale) as i32;
    let vertical = (vertical * scale) as i32;
    xdotool(&[
        "mousemove",
        "--window",
        id,
        &horizontal.to_string(),
        &vertical.to_string(),
    ]);
}
fn check_opacity_wheel(
    window: &adw::ApplicationWindow,
    native: &str,
    direction: &gtk::ToggleButton,
    opacity_menu: &gtk::MenuButton,
    opacity: &gtk::Scale,
) {
    use std::{cell::Cell, cell::RefCell, process::Command, rc::Rc};

    let prior_focus = gtk::prelude::GtkWindowExt::focus(window);
    direction.set_active(true);
    assert!(opacity_menu.is_sensitive());
    assert!(opacity.is_sensitive());
    opacity.set_value(50.);
    opacity_menu.popup();
    until("opacity popover maps for wheel test", || {
        opacity.is_mapped() && opacity.width() > 0 && opacity.height() > 0
    });
    assert!(opacity.grab_focus());
    let motion = gtk::EventControllerMotion::new();
    motion.set_propagation_phase(gtk::PropagationPhase::Capture);
    opacity.add_controller(motion.clone());

    let trace_scroll = |widget: &gtk::Widget, phase| {
        let observed = Rc::new(Cell::new((0, 0., 0.)));
        let probe = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::BOTH_AXES);
        probe.set_propagation_phase(phase);
        let seen = observed.clone();
        probe.connect_scroll(move |_, dx, dy| {
            seen.set((seen.get().0 + 1, dx, dy));
            glib::Propagation::Proceed
        });
        widget.add_controller(probe.clone());
        (probe, observed)
    };
    let parent = opacity.parent().unwrap();
    let (win_probe, win_scroll) = trace_scroll(window.upcast_ref(), gtk::PropagationPhase::Capture);
    let (parent_probe, parent_scroll) = trace_scroll(&parent, gtk::PropagationPhase::Bubble);

    let surface = window.surface().unwrap();
    let surface_events = Rc::new(RefCell::new(Vec::new()));
    let seen = surface_events.clone();
    let handler = surface.connect_event(move |_, event| {
        let mut events = seen.borrow_mut();
        if events.len() < 32 {
            events.push(event.event_type());
        }
        false
    });
    let diagnostic = || {
        let xdotool_output = |args: &[&str]| match Command::new("xdotool").args(args).output() {
            Ok(output) => format!(
                "{}: {}{}",
                output.status,
                String::from_utf8_lossy(&output.stdout).trim(),
                String::from_utf8_lossy(&output.stderr).trim()
            ),
            Err(error) => error.to_string(),
        };
        format!(
            "getmouselocation={}, getwindowgeometry={}, surface_events={:?}, win_scroll={:?}, parent_scroll={:?}, opacity={}",
            xdotool_output(&["getmouselocation"]),
            xdotool_output(&["getwindowgeometry", native]),
            surface_events.borrow(),
            win_scroll.get(),
            parent_scroll.get(),
            opacity.value()
        )
    };
    move_pointer(window, native, opacity);
    until_with_diagnostics(
        "GTK sees the pointer over opacity",
        || motion.contains_pointer(),
        diagnostic,
    );
    xdotool(&["click", "5"]);
    until_with_diagnostics(
        "native vertical wheel bubbles past opacity without editing it",
        || parent_scroll.get().2 != 0. && opacity.value() == 50.,
        diagnostic,
    );

    surface.disconnect(handler);
    window.remove_controller(&win_probe);
    parent.remove_controller(&parent_probe);
    opacity.remove_controller(&motion);
    opacity.set_value(100.);
    opacity_menu.popdown();
    direction.set_active(false);
    if let Some(focus) = prior_focus {
        focus.grab_focus();
    }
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
    assert!(drop_paths(canvas, &[path]));
}

fn drop_paths(canvas: &Canvas, paths: &[&Path]) -> bool {
    let controllers = canvas.observe_controllers();
    let controller = (0..controllers.n_items())
        .find_map(|i| controllers.item(i).and_downcast::<gtk::DropTarget>())
        .unwrap();
    let files = paths.iter().map(gio::File::for_path).collect::<Vec<_>>();
    let value = gdk::FileList::from_array(&files).to_value();
    controller.emit_by_name::<bool>("drop", &[&glib::BoxedValue(value), &0f64, &0f64])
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
    until("only the broken photograph shows a warning", || {
        let warnings: Vec<_> = descendants(grid.upcast_ref())
            .into_iter()
            .filter(|widget| {
                widget.widget_name() == "browser-thumbnail-warning" && widget.is_mapped()
            })
            .collect();
        warnings.len() == 1 && warnings[0].tooltip_text().is_some()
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
                format!(
                    "requested content={width}x{height}, surface target={surface_size:?}; window={}x{}, surface={:?}, transform={:?}; pane={}x{} pos={}, tree viewport={} mapped={}, tree={:?}, preview={:?}, expected={expected_preview}",
                    window.width(),
                    window.height(),
                    window.surface().map(|s| (s.width(), s.height())),
                    window.surface_transform(),
                    pane.width(),
                    pane.height(),
                    pane.position(),
                    tree.height(),
                    tree.is_mapped(),
                    pane.start_child().map(|w| (w.is_mapped(), w.height())),
                    pane.end_child().map(|w| (w.is_mapped(), w.height()))
                )
            },
        );
    };
    // Exercise first Browser entry and both resize directions after real allocation.
    let (wide, tall) = if window.scale_factor() == 2 {
        (1900, 1060)
    } else {
        (1920, 1080)
    };
    check_allocation(1280, 800, 252);
    check_allocation(960, 700, 228);
    check_allocation(wide, tall, 280);
    check_allocation(1280, 800, 252);
    check_allocation(wide, tall, 280);
    check_allocation(1280, 800, 252);
    let crumbs = named(&window, "browser-breadcrumbs");
    assert!(descendants(&crumbs)
        .iter()
        .any(|widget| widget.has_css_class("crumb-leaf")
            && widget.tooltip_text().as_deref() == directory.to_str()));
    let folders_disc = named(&window, "browser-folders-disclosure");
    let favorites_disc = named(&window, "browser-places-disclosure");
    assert!(
        !favorites_disc.is_ancestor(&folders_disc) && named(&window, "browser-places").is_mapped(),
        "Favorites and Folders are independent sibling sections and both are mapped"
    );
    until("current folder ancestor chain", || {
        descendants(tree.upcast_ref())
            .iter()
            .any(|widget| widget.has_css_class("current-folder"))
    });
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
            format!(
                "initial position={initial_position}, initial preview={initial_preview}, initial end allocation={initial_end_allocation}, requested position={requested_position}, expected end allocation={expected_end_allocation}, expected preview={}; {}",
                initial_preview + 60,
                divider_geometry()
            )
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
            window.width(),
            window.height(),
            window.surface().map(|s| (s.width(), s.height())),
            window.surface_transform(),
            pane.width(),
            pane.height(),
            pane.position(),
            user_end_allocation,
            user_preview
        );
    }
    let selection = grid.model().unwrap();
    selection.select_item(1, true);
    selection.select_item(2, false);
    let sort = named(&window, "browser-sort-menu")
        .downcast::<gtk::MenuButton>()
        .unwrap();
    let popup = sort.popover().unwrap();
    let all_view_sort_rows: Vec<_> = descendants(popup.upcast_ref())
        .into_iter()
        .filter_map(|widget| widget.downcast::<gtk::ToggleButton>().ok())
        .collect();
    assert_eq!(all_view_sort_rows.len(), 9);
    let layouts = &all_view_sort_rows[0..3];
    let view_switch = named(&window, "browser-view-switch")
        .downcast::<gtk::Button>()
        .unwrap();
    view_switch.emit_clicked();
    until("primary view switch toggles Grid to List", || {
        layouts[1].is_active()
    });
    view_switch.emit_clicked();
    until("primary view switch toggles List back to Grid", || {
        layouts[0].is_active() && grid.is_mapped()
    });
    let native = native_window_id(&window);
    xdotool(&["windowfocus", "--sync", &native]);
    let scroll = grid
        .ancestor(gtk::ScrolledWindow::static_type())
        .expect("file surface");
    move_pointer(&window, &native, &scroll);
    let actual_width = || {
        descendants(grid.upcast_ref())
            .into_iter()
            .find(|widget| widget.has_css_class("browser-tile") && widget.is_mapped())
            .map(|widget| widget.width_request() + 12)
    };
    let notch = |button: &str| {
        xdotool(&[
            "keydown",
            "Control_L",
            "click",
            button,
            "keyup",
            "Control_L",
        ])
    };
    for width in [176, 224, 272, 320] {
        notch("4");
        until("Ctrl-wheel grows Grid", || actual_width() == Some(width));
    }
    notch("4");
    xdotool(&["click", "5"]);
    assert_eq!(actual_width(), Some(320));
    for width in [272, 224, 176, 144, 112, 96] {
        notch("5");
        until("Ctrl-wheel shrinks Grid", || actual_width() == Some(width));
    }
    notch("5");
    until("Ctrl-wheel enters List", || layouts[1].is_active());
    notch("5");
    until("Ctrl-wheel enters Details", || layouts[2].is_active());
    notch("5");
    assert!(layouts[2].is_active());
    notch("4");
    until("Ctrl-wheel returns to List", || layouts[1].is_active());
    notch("4");
    until("Ctrl-wheel returns to Grid at 96", || {
        layouts[0].is_active() && actual_width() == Some(96)
    });
    for width in [112, 144] {
        notch("4");
        until("restore starting Grid width", || {
            actual_width() == Some(width)
        });
    }
    for (mode, details) in [(1, false), (2, true)] {
        layouts[mode].emit_clicked();
        let rows = named(&window, "browser-rows")
            .downcast::<gtk::ListView>()
            .unwrap();
        until("requested file layout", || {
            rows.is_mapped() && layouts[mode].is_active()
        });
        assert_eq!(rows.model().as_ref(), Some(&selection));
        assert!(selection.is_selected(1) && selection.is_selected(2));
        let heading = descendants(window.upcast_ref())
            .into_iter()
            .find(|w| w.has_css_class("browser-details-header"))
            .unwrap();
        assert_eq!(heading.is_mapped(), details);
        if details {
            let edges = |container: &gtk::Widget| {
                let mut column = container.first_child().unwrap().next_sibling();
                std::array::from_fn::<_, 3, _>(|_| {
                    let cell = column.take().expect("Details column");
                    column = cell.next_sibling();
                    let left = cell
                        .compute_point(&window, &gtk::graphene::Point::zero())
                        .unwrap()
                        .x();
                    (left, left + cell.width() as f32)
                })
            };
            let aligned = || {
                let rendered = descendants(rows.upcast_ref())
                    .into_iter()
                    .filter(|widget| {
                        widget.is_mapped()
                            && widget.has_css_class("browser-file-row")
                            && widget.width() > 0
                    })
                    .collect::<Vec<_>>();
                !rendered.is_empty()
                    && rendered.iter().all(|row| {
                        edges(&heading).iter().zip(edges(row)).all(|(header, row)| {
                            (header.0 - row.0).abs() <= 1. && (header.1 - row.1).abs() <= 1.
                        })
                    })
            };
            until(
                "Details Type/Size/Modified edges align at default font",
                aligned,
            );
            let css = gtk::CssProvider::new();
            css.load_from_string(".browser-details-header, .browser-rows { font-size: 25px; }");
            let display = gtk::prelude::WidgetExt::display(&window);
            gtk::style_context_add_provider_for_display(
                &display,
                &css,
                gtk::STYLE_PROVIDER_PRIORITY_USER,
            );
            until("Details edges align with enlarged font", || {
                heading
                    .pango_context()
                    .font_description()
                    .is_some_and(|font| font.size() >= 24 * gtk::pango::SCALE)
                    && aligned()
            });
            gtk::style_context_remove_provider_for_display(&display, &css);
        }
    }
    layouts[0].emit_clicked();
    until("return to grid", || {
        grid.is_mapped() && layouts[0].is_active()
    });
    assert!(selection.is_selected(1) && selection.is_selected(2));
    selection.unselect_all();
    let sort_rows = &all_view_sort_rows[3..9];
    assert_eq!(sort_rows.len(), 6);
    sort.popup();
    until("Sort popup rows are allocated", || {
        sort_rows[1].is_mapped() && sort_rows[1].width() > 0 && sort_rows[1].height() > 0
    });
    move_pointer(&window, &native, &sort_rows[1]);
    until("pointer hovers the Size sort row", || {
        sort_rows[1]
            .state_flags()
            .contains(gtk::StateFlags::PRELIGHT)
    });
    assert!(sort_rows[0].is_active() && sort_rows[4].is_active());
    assert!(sort_rows[1].grab_focus());
    xdotool(&["key", "Down", "Tab"]);
    until("focus travels without changing Sort", || {
        sort_rows[3].has_focus()
    });
    assert!(sort_rows[0].is_active() && sort_rows[4].is_active());
    sort_rows[1].emit_clicked();
    sort_rows[5].emit_clicked();
    assert!(sort_rows[1].is_active() && sort_rows[5].is_active() && popup.is_mapped());
    sort_rows[0].emit_clicked();
    sort_rows[4].emit_clicked();
    xdotool(&["key", "Escape"]);
    until("Sort Escape dismisses and restores focus", || {
        !popup.is_mapped()
            && gtk::prelude::GtkWindowExt::focus(&window)
                .is_some_and(|focus| focus == sort || focus.is_ancestor(&sort))
    });
    assert_eq!(tabs(&window), 0);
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
    let preview = named(&window, "browser-selected-preview")
        .downcast::<gtk::Picture>()
        .unwrap();
    assert!(
        descendants(window.upcast_ref()).iter().all(|w| ![
            "browser-preview-name",
            "browser-preview-facts"
        ]
        .contains(&w.widget_name().as_str())),
        "Preview pane must not repeat file name/metadata already shown in the footnote bar"
    );
    selection.select_item(1, true);
    until("selected preview with grid thumbnails enabled", || {
        preview.paintable().is_some()
    });
    assert_eq!(preview.tooltip_text().as_deref(), Some("a.jpg"));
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
        preview.paintable().is_some() && preview.tooltip_text().as_deref() == Some("b.png")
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
        0,
        "hidden filmstrip does not build a duplicate model"
    );
    assert_eq!(tabs(&window), 0, "preview does not open documents");
    assert!(!labels(&window).iter().any(|s| s.contains("Unsaved")));
    let tiff = directory.join("c.tiff");
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/images/ramp16.tiff"),
        &tiff,
    )
    .unwrap();
    activate(&window, "folder-refresh");
    until(
        "all three images load while other tiles keep their icons",
        || {
            let tiles = descendants(grid.upcast_ref());
            [
                "a.jpg",
                "b.png",
                "c.tiff",
                "child",
                "broken.jpg",
                "notes.txt",
            ]
            .into_iter()
            .all(|name| {
                tiles.iter().any(|tile| {
                    if !tile.is_mapped() || !tile.has_css_class("browser-tile") {
                        return false;
                    }
                    let Some(inset) = tile.first_child().and_downcast::<gtk::Overlay>() else {
                        return false;
                    };
                    let Some(label) = inset.next_sibling().and_downcast::<gtk::Label>() else {
                        return false;
                    };
                    if label.text() != name {
                        return false;
                    }
                    let picture = inset.child().and_downcast::<gtk::Picture>().unwrap();
                    let icon = picture.next_sibling().and_downcast::<gtk::Image>().unwrap();
                    if matches!(name, "a.jpg" | "b.png" | "c.tiff") {
                        picture.paintable().and_downcast::<gdk::Texture>().is_some()
                            && !icon.is_visible()
                    } else {
                        picture.paintable().is_none()
                            && icon.is_mapped()
                            && (icon.gicon().is_some() || icon.icon_name().is_some())
                            && inset.last_child().is_some_and(|warning| {
                                warning.widget_name() == "browser-thumbnail-warning"
                                    && warning.is_mapped() == (name == "broken.jpg")
                            })
                    }
                })
            })
        },
    );
    std::fs::remove_file(tiff).unwrap();
    activate(&window, "folder-refresh");
    until("original folder fixtures restored", || {
        selection.n_items() == 5
    });
    let preview_empty = named(&window, "browser-preview-empty")
        .downcast::<gtk::Label>()
        .unwrap();
    // Identity changes clear old pixels synchronously, including an unsupported file.
    selection.select_item(4, true);
    assert!(preview.paintable().is_none());
    assert!(preview_empty.text().contains("Preview unavailable"));
    selection.select_item(2, true);
    selection.select_item(0, true);
    assert!(preview.paintable().is_none());
    let settled = Instant::now() + Duration::from_millis(500);
    until("stale preview cannot replace folder selection", || {
        Instant::now() >= settled
    });
    assert!(preview.paintable().is_none());
    assert_eq!(preview.tooltip_text().as_deref(), Some("child"));
    assert_eq!(preview_empty.text(), "Folder");
    assert_eq!(tabs(&window), 0);
    // Activation uses the actual signal position, even with another file selected.
    selection.select_item(2, true);
    until("b.png Preview is warm before activation", || {
        preview.paintable().is_some()
    });
    selection.select_item(1, true);
    grid.emit_by_name::<()>("activate", &[&2u32]);
    let provisional = named(&window, "viewer-provisional-canvas")
        .downcast::<Canvas>()
        .unwrap();
    let activated = named(&window, "editor-canvas")
        .downcast::<Canvas>()
        .unwrap();
    assert!(provisional.is_mapped() && provisional.texture().is_some());
    assert!(provisional.inspection_view().fit);
    assert!(activated.texture().is_none());
    until("activated b.png opens alone", || {
        activated.is_mapped()
            && !provisional.is_mapped()
            && activated.texture().is_some()
            && tabs(&window) == 1
    });
    let expected = texture_content(&activated.texture().unwrap());
    assert!(activated.grab_focus());
    key(&window, gdk::Key::Left, gdk::ModifierType::empty());
    assert!(window.lookup_action("cancel-work").unwrap().is_enabled());
    key(&window, gdk::Key::Right, gdk::ModifierType::empty());
    until("rapid reversal retains the correct final Fit", || {
        !provisional.is_mapped()
            && activated
                .texture()
                .is_some_and(|texture| texture_content(&texture) == expected)
    });
    let zoom_percent = named(&window, "zoom-percent")
        .downcast::<gtk::Entry>()
        .unwrap();
    assert!(zoom_percent.grab_focus());
    xdotool(&["key", "ctrl+a", "1", "5", "0"]);
    until("Viewer digits edit the native spin draft", || {
        zoom_percent.text() == "150"
    });
    xdotool(&["key", "Return"]);
    until("Viewer zoom percent applies", || {
        let view = activated.inspection_view();
        !view.fit && (view.zoom - 1.5).abs() < 1e-9
    });
    assert!(activated.grab_focus());
    xdotool(&["key", "1"]);
    until("Viewer 1 returns custom zoom to Fit", || {
        activated.inspection_view().fit
    });
    for (binding, zoom) in [("1", 1.), ("2", 2.), ("3", 3.), ("4", 4.), ("5", 4.)] {
        xdotool(&["key", binding]);
        until("Viewer zoom keyboard preset", || {
            let view = activated.inspection_view();
            !view.fit && (view.zoom - zoom).abs() < 1e-9
        });
    }
    xdotool(&["key", "ctrl+0"]);
    until("Viewer Ctrl+0 fits", || activated.inspection_view().fit);
    let current_selection = [selection.is_selected(1), selection.is_selected(2)];
    move_pointer(&window, &native, &activated);
    xdotool(&["click", "--repeat", "2", "--delay", "75", "1"]);
    until("Viewer double-click returns to Browser", || {
        grid.is_mapped()
    });
    assert_eq!(tabs(&window), 1);
    assert_eq!(
        current_selection,
        [selection.is_selected(1), selection.is_selected(2)]
    );
    activate(&window, "editor");
    assert!(labels(&window).iter().any(|label| label == "b.png"));
    assert!(window.lookup_action("close").unwrap().is_enabled());
    activate(&window, "close");
    until("clean activated document closes", || {
        tabs(&window) == 0
            && !window.lookup_action("close").unwrap().is_enabled()
            && !activated.is_mapped()
            && named(&window, "welcome-open-photo").is_mapped()
            && labels(&window).iter().any(|label| label == "VISUALYSIUM")
    });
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
    xdotool(&["key", "ctrl+l"]);
    until("Ctrl+L swaps breadcrumbs for the full path", || {
        location.is_mapped() && location.selection_bounds().is_some()
    });
    location.set_text(preview_directory.to_str().unwrap());
    location.emit_by_name::<()>("activate", &[]);
    until("isolated EXR folder", || {
        grid.is_mapped()
            && location.text().as_str() == preview_directory.to_str().unwrap()
            && selection.n_items() == 2
    });
    {
        selection.select_item(0, true);
        assert_eq!(preview.tooltip_text().as_deref(), Some("a.exr"));
        assert!(preview.paintable().is_none());
        assert!(preview_empty.text().contains("Preview unavailable"));
        assert!(!preview.is_focusable());
        assert_eq!(tabs(&window), 0, "EXR selection creates no document");
        assert!(!labels(&window).iter().any(|s| s.contains("Unsaved")));
        selection.select_item(1, false);
        assert_eq!(selection.selection().size(), 2);
        assert_eq!(
            preview.tooltip_text().as_deref(),
            Some("a.exr"),
            "a later thumbnail-capable selection must not replace the first supported image"
        );
        assert!(preview.paintable().is_none());
        assert_eq!(tabs(&window), 0, "mixed selection creates no document");
        assert!(!preview.is_focusable());
        selection.select_item(1, true);
        assert!(preview.is_focusable());
        assert!(preview.grab_focus());
        assert!(preview.has_focus());
        grid.emit_by_name::<()>("activate", &[&0u32]);
        until(
            "unsupported EXR preview does not prevent opening from the grid",
            || {
                activated.is_mapped()
                    && activated
                        .texture()
                        .is_some_and(|t| (t.width(), t.height()) == (8, 4))
                    && tabs(&window) == 1
            },
        );
        assert!(labels(&window).iter().any(|label| label == "a.exr"));
        assert!(!labels(&window).iter().any(|s| s.contains("Unsaved")));
        activate(&window, "close");
        until("untouched EXR closes without a dirty prompt", || {
            tabs(&window) == 0
        });
        activate(&window, "browser");
    }
    activate(&window, "location");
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
    assert!(descendants(&crumbs)
        .iter()
        .any(|widget| widget.has_css_class("crumb-leaf")
            && widget.tooltip_text().as_deref() == directory.join("child").to_str()));
    key(&window, gdk::Key::Left, gdk::ModifierType::ALT_MASK);
    until("browser Back retains parent", || {
        location.text().as_str() == directory.to_str().unwrap() && selection.n_items() == 5
    });
    key(&window, gdk::Key::Right, gdk::ModifierType::ALT_MASK);
    until("browser Forward returns to child", || {
        location.text().as_str() == directory.join("child").to_str().unwrap()
            && selection.n_items() == 0
    });
    move_pointer(&window, &native, &grid);
    xdotool(&["click", "8"]);
    until("Mouse Back navigates Browser history to parent", || {
        location.text().as_str() == directory.to_str().unwrap() && selection.n_items() == 5
    });
    xdotool(&["click", "9"]);
    until("Mouse Forward navigates Browser history to child", || {
        location.text().as_str() == directory.join("child").to_str().unwrap()
            && selection.n_items() == 0
    });
    let parent_crumb = descendants(&crumbs)
        .into_iter()
        .find_map(|widget| {
            widget.downcast::<gtk::Button>().ok().filter(|button| {
                button.tooltip_text().as_deref() == directory.to_str() && button.is_mapped()
            })
        })
        .expect("wide window exposes the parent breadcrumb");
    parent_crumb.emit_clicked();
    until("parent breadcrumb navigates", || {
        location.text().as_str() == directory.to_str().unwrap() && selection.n_items() == 5
    });
    key(&window, gdk::Key::Left, gdk::ModifierType::ALT_MASK);
    until("Back retains child after breadcrumb navigation", || {
        location.text().as_str() == directory.join("child").to_str().unwrap()
            && selection.n_items() == 0
    });
    activate(&window, "folder-up");
    until("parent mixed list restored", || {
        location.text().as_str() == directory.to_str().unwrap() && selection.n_items() == 5
    });
    selection.select_range(0, 3, true);
    assert_eq!(selection.selection().size(), 3);
    until("mixed selection clears the single-image preview", || {
        preview.paintable().is_none() && preview_empty.text().contains("3 items selected")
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
    assert!(!descendants(window.upcast_ref())
        .iter()
        .any(|widget| widget.widget_name() == "comparison-policy"));
    let status = named(&window, "document-status")
        .downcast::<gtk::Label>()
        .unwrap();
    assert!(status.text().contains("Linked"));
    assert!(named(&window, "comparison-linked")
        .tooltip_text()
        .unwrap()
        .contains("does not do pixel alignment"));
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
        || {
            [a.inspection_view(), b.inspection_view()]
                .iter()
                .all(|view| view.zoom == 1.)
        },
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
    for (key_, zoom) in [(gdk::Key::_2, 2.), (gdk::Key::_3, 3.), (gdk::Key::_4, 4.)] {
        key(&window, key_, gdk::ModifierType::empty());
        assert_eq!(a.inspection_view().zoom, zoom);
        assert_eq!(b.inspection_view().zoom, zoom);
    }
    key(&window, gdk::Key::_1, gdk::ModifierType::empty());
    assert!(named(&window, "comparison-fit").has_css_class("checked-preset"));
    assert_eq!(a.inspection_view().pan, [0.; 2]);
    assert_eq!(b.inspection_view().pan, [0.; 2]);
    key(&window, gdk::Key::_1, gdk::ModifierType::empty());
    until(
        "second press of 1 returns both photos to actual size",
        || {
            [a.inspection_view(), b.inspection_view()]
                .iter()
                .all(|view| view.zoom == 1.)
                && named(&window, "comparison-actual").has_css_class("checked-preset")
        },
    );
    let right_over_left = named(&window, "comparison-overlay-right")
        .downcast::<gtk::ToggleButton>()
        .unwrap();
    let left_over_right = named(&window, "comparison-overlay-left")
        .downcast::<gtk::ToggleButton>()
        .unwrap();
    assert!(!right_over_left.is_active() && !left_over_right.is_active());
    let topbar = named(&window, "image-action-bar");
    let overlay_group = named(&window, "comparison-overlay-group");
    let opacity_menu = named(&window, "comparison-overlay-opacity-menu")
        .downcast::<gtk::MenuButton>()
        .unwrap();
    let opacity_btn_label = named(&window, "comparison-overlay-opacity-button-label")
        .downcast::<gtk::Label>()
        .unwrap();
    let opacity = named(&window, "comparison-overlay-opacity")
        .downcast::<gtk::Scale>()
        .unwrap();
    let opacity_value = named(&window, "comparison-overlay-opacity-value")
        .downcast::<gtk::Label>()
        .unwrap();
    until("comparison overlay buttons mapped and allocated", || {
        topbar.is_mapped()
            && overlay_group.is_mapped()
            && opacity_menu.is_mapped()
            && right_over_left.width() > 0
            && left_over_right.width() > 0
    });
    // R→L must sit to the left of L→R, and comparison tools sit centered between Back and right toggles.
    let rl_bounds = right_over_left.compute_bounds(&topbar).unwrap();
    let lr_bounds = left_over_right.compute_bounds(&topbar).unwrap();
    assert!(
        rl_bounds.x() < lr_bounds.x(),
        "R→L button must sit to the left of L→R button (rl_x={}, lr_x={})",
        rl_bounds.x(),
        lr_bounds.x()
    );
    assert!(
        rl_bounds.width() >= 76. && rl_bounds.height() >= 28.,
        "Refurbished overlay buttons should be generously sized (w={}, h={})",
        rl_bounds.width(),
        rl_bounds.height()
    );
    assert!(window
        .lookup_action("compare-align-centers")
        .unwrap()
        .is_enabled());
    let zoom_bar = named(&window, "comparison-zoom-bar");
    let stage = zoom_bar.parent().unwrap();
    let zoom_bounds = zoom_bar.compute_bounds(&stage).unwrap();
    assert!((zoom_bounds.x() * 2. + zoom_bounds.width() - stage.width() as f32).abs() <= 2.);
    assert_eq!(opacity.value(), 100.);
    assert_eq!(opacity_value.text(), "100%");
    assert_eq!(opacity_btn_label.text(), "100%");
    assert!(!opacity.is_sensitive());
    assert!(!opacity_menu.is_sensitive());
    for slot in 1..=2 {
        let heading = named(&window, &format!("comparison-pane-{slot}-heading"));
        let facts = named(&window, &format!("comparison-pane-{slot}-facts"));
        assert_eq!(facts.parent().as_ref(), Some(&heading));
        assert!(!heading.is_focusable());
        assert!(!descendants(&heading)
            .iter()
            .any(|widget| { widget.is::<gtk::Button>() || widget.is::<gtk::MenuButton>() }));
    }
    for (name, default) in [
        ("comparison-filenames", true),
        ("image-histogram", false),
        ("image-properties-toggle", false),
        ("image-smoothing", true),
    ] {
        let check = named(&window, name)
            .downcast::<gtk::ToggleButton>()
            .unwrap();
        assert!(check.is_mapped());
        assert_eq!(check.is_active(), default);
        check.emit_clicked();
        assert_eq!(check.is_active(), !default);
        if name == "image-histogram" {
            until("histogram shows a real whole-preview plot", || {
                [&a, &b].into_iter().all(|canvas| {
                    descendants(&canvas.parent().unwrap())
                        .into_iter()
                        .any(|widget| {
                            widget.widget_name() == "info-histogram-plot"
                                && widget.is_mapped()
                                && !widget.can_target()
                        })
                })
            });
        }
        check.emit_clicked();
        assert_eq!(check.is_active(), default);
    }
    let histogram = named(&window, "image-histogram")
        .downcast::<gtk::ToggleButton>()
        .unwrap();
    let exif = named(&window, "image-properties-toggle")
        .downcast::<gtk::ToggleButton>()
        .unwrap();
    let compare_film_revealer = named(&window, "browser-filmstrip")
        .ancestor(gtk::Revealer::static_type())
        .and_downcast::<gtk::Revealer>()
        .unwrap();
    until("comparison filmstrip revealer settled", || {
        compare_film_revealer.is_mapped() && compare_film_revealer.is_child_revealed()
    });
    let canvas_size = (a.width(), a.height(), b.width(), b.height());
    histogram.emit_clicked();
    exif.emit_clicked();
    until_with_diagnostics(
        "both readouts stack on each owning canvas without taking its allocation",
        || {
            (a.width(), a.height(), b.width(), b.height()) == canvas_size
                && [&a, &b].into_iter().all(|canvas| {
                    let host = canvas.parent().unwrap();
                    let widgets = descendants(&host);
                    let mapped_card = |name| {
                        widgets
                            .iter()
                            .find(|widget| widget.widget_name() == name && widget.is_mapped())
                    };
                    let (Some(plot), Some(facts)) = (
                        mapped_card("info-histogram-plot"),
                        mapped_card("info-exif-grid"),
                    ) else {
                        return false;
                    };
                    let hits_canvas = |widget: &gtk::Widget| {
                        let bounds = widget.compute_bounds(&host).unwrap();
                        host.pick(
                            f64::from(bounds.x() + bounds.width() / 2.),
                            f64::from(bounds.y() + bounds.height() / 2.),
                            gtk::PickFlags::DEFAULT,
                        )
                        .as_ref()
                            == Some(canvas.upcast_ref())
                    };
                    plot.compute_bounds(&host).unwrap().y()
                        < facts.compute_bounds(&host).unwrap().y()
                        && hits_canvas(plot)
                        && hits_canvas(facts)
                })
        },
        || {
            let cur = (a.width(), a.height(), b.width(), b.height());
            let a_widgets = descendants(&a.parent().unwrap());
            let a_plot = a_widgets
                .iter()
                .find(|w| w.widget_name() == "info-histogram-plot")
                .map(|w| (w.is_mapped(), w.compute_bounds(&a.parent().unwrap())));
            let a_exif = a_widgets
                .iter()
                .find(|w| w.widget_name() == "info-exif-grid")
                .map(|w| (w.is_mapped(), w.compute_bounds(&a.parent().unwrap())));
            format!(
                "canvas_size={canvas_size:?} cur={cur:?} hist_active={} exif_active={} a_plot={a_plot:?} a_exif={a_exif:?}",
                histogram.is_active(),
                exif.is_active(),
            )
        },
    );
    histogram.emit_clicked();
    exif.emit_clicked();
    until("active information closes before the pixel checks", || {
        (a.width(), a.height(), b.width(), b.height()) == canvas_size
    });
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
    assert!(opacity.is_sensitive() && opacity_menu.is_sensitive());
    opacity.set_value(0.);
    assert_eq!(opacity_value.text(), "0%");
    assert_eq!(opacity_btn_label.text(), "0%");
    assert!(left_over_right.is_active());
    until("zero opacity leaves destination unchanged", || {
        painted_pixels(&window, &b) == base_b
    });
    opacity.set_value(35.);
    assert_eq!(opacity_value.text(), "35%");
    assert_eq!(opacity_btn_label.text(), "35%");
    until("partial opacity paints only the destination", || {
        painted_pixels(&window, &b) != base_b && painted_pixels(&window, &a) == base_a
    });
    opacity.set_value(100.);
    assert_eq!(opacity_btn_label.text(), "100%");
    left_over_right.set_active(false);
    check_opacity_wheel(&window, &native, &right_over_left, &opacity_menu, &opacity);
    assert_eq!(a.inspection_view(), views[0]);
    assert_eq!(b.inspection_view(), views[1]);
    assert_eq!(a.texture().unwrap(), textures[0]);
    assert_eq!(b.texture().unwrap(), textures[1]);
    // Hold Ctrl+Tab for quick R->L overlay check; release returns Comparison to normal.
    xdotool(&["windowfocus", "--sync", &native]);
    a.grab_focus();
    xdotool(&["keydown", "Control_L", "keydown", "Tab"]);
    until(
        "holding Ctrl+Tab activates quick R->L overlay in Comparison",
        || right_over_left.is_active() && painted_pixels(&window, &a) != base_a,
    );
    assert_eq!(painted_pixels(&window, &b), base_b);
    xdotool(&["keyup", "Tab", "keyup", "Control_L"]);
    until("releasing Ctrl+Tab restores Comparison to normal", || {
        !right_over_left.is_active()
            && !left_over_right.is_active()
            && painted_pixels(&window, &a) == base_a
    });
    // BackSpace and Mouse Back/Forward navigate cleanly between Comparison and Browser.
    xdotool(&["key", "BackSpace"]);
    until("BackSpace returns from Comparison to Browser", || {
        grid.is_mapped()
    });
    move_pointer(&window, &native, &grid);
    xdotool(&["click", "9"]);
    until("Mouse Forward returns from Browser to Comparison", || {
        a.is_mapped() && b.is_mapped()
    });
    move_pointer(&window, &native, &a);
    xdotool(&["click", "8"]);
    until("Mouse Back returns from Comparison to Browser", || {
        grid.is_mapped()
    });
    move_pointer(&window, &native, &grid);
    xdotool(&["click", "9"]);
    until("Mouse Forward restores Comparison", || {
        a.is_mapped() && b.is_mapped()
    });
    a.grab_focus();
    key(&window, gdk::Key::plus, gdk::ModifierType::empty());
    assert!((a.inspection_view().zoom - 2f64.sqrt()).abs() < 1e-9);
    assert_eq!(a.inspection_view().zoom, b.inspection_view().zoom);
    key(&window, gdk::Key::plus, gdk::ModifierType::CONTROL_MASK);
    assert!(status.text().contains("Ctrl · This pane"));
    assert!((a.inspection_view().zoom - 2.).abs() < 1e-9);
    assert!((b.inspection_view().zoom - 2f64.sqrt()).abs() < 1e-9);
    let controllers = a.observe_controllers();
    let pan = (0..controllers.n_items())
        .filter_map(|index| controllers.item(index).and_downcast::<gtk::GestureDrag>())
        .find(|drag| drag.button() == 0)
        .unwrap();
    pan.emit_by_name::<()>("drag-end", &[&0f64, &0f64]);
    assert!(status.text().contains("Ctrl · This pane"));
    let controllers = window.observe_controllers();
    let controller = (0..controllers.n_items())
        .find_map(|index| {
            controllers
                .item(index)
                .and_downcast::<gtk::EventControllerKey>()
        })
        .unwrap();
    let views_after_ctrl = [a.inspection_view(), b.inspection_view()];
    controller.emit_by_name::<()>(
        "key-released",
        &[&gdk::Key::Control_L, &0u32, &gdk::ModifierType::empty()],
    );
    assert!(status.text().contains("Linked"));
    assert_eq!([a.inspection_view(), b.inspection_view()], views_after_ctrl);
    let linked = named(&window, "comparison-linked")
        .downcast::<gtk::ToggleButton>()
        .unwrap();
    assert_eq!(linked.label().as_deref(), Some("Link views"));
    assert!(linked.is_active());
    linked.emit_clicked();
    assert!(status.text().contains("Independent"));
    key(&window, gdk::Key::plus, gdk::ModifierType::CONTROL_MASK);
    assert!(
        (b.inspection_view().zoom - 2f64.sqrt()).abs() < 1e-9,
        "Ctrl never inverts Independent"
    );
    linked.set_active(true);
    click(&window, "comparison-actual");
    assert_eq!(a.inspection_view().zoom, 1.);
    let percent = named(&window, "comparison-percent")
        .downcast::<gtk::Entry>()
        .unwrap();
    assert!(visualysium_desktop::workspace::set_stepper_value(
        &percent, 175.
    ));
    until("comparison percent applies to both panes", || {
        [a.inspection_view(), b.inspection_view()]
            .iter()
            .all(|v| (v.zoom - 1.75).abs() < 1e-9)
    });
    click(&window, "comparison-actual");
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
    click(&window, "comparison-actual");
    move_pointer(&window, &native, &b);
    xdotool(&["click", "--repeat", "2", "--delay", "75", "1"]);
    until_with_diagnostics(
        "double-click isolates and focuses the clicked image",
        || !a.is_mapped() && b.is_mapped() && b.has_focus() && !topbar.is_mapped(),
        || {
            format!(
                "a.mapped={} b.mapped={} b.focus={} topbar.mapped={} focus={:?}",
                a.is_mapped(),
                b.is_mapped(),
                b.has_focus(),
                topbar.is_mapped(),
                gtk::prelude::GtkWindowExt::focus(&window).map(|w| w.widget_name())
            )
        },
    );
    move_pointer(&window, &native, &b);
    xdotool(&["click", "--repeat", "2", "--delay", "75", "1"]);
    until(
        "second double-click restores the grid and pane focus",
        || a.is_mapped() && b.is_mapped() && b.has_focus() && topbar.is_mapped(),
    );
    a.grab_focus();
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
        a.is_mapped() && b.is_mapped() && b.has_focus() && topbar.is_mapped()
    });
    assert_eq!(b.inspection_view().zoom, 1.);
    // Add across folders through the production URI route; slots remain numbered.
    let third = directory.join("child/c.jpg");
    let fourth = directory.join("child/d.jpg");
    std::fs::copy(directory.join("a.jpg"), &third).unwrap();
    right_over_left.set_active(true);
    opacity.set_value(35.);
    assert!(opacity.grab_focus());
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
    assert!(!overlay_group.is_visible() && !overlay_group.is_sensitive());
    let bar = named(&window, "image-action-bar");
    until(
        "Link views receives and reveals focus when overlay hides",
        || {
            linked.has_focus()
                && linked.compute_bounds(&bar).is_some_and(|bounds| {
                    bounds.x() >= -1. && bounds.x() + bounds.width() <= bar.width() as f32 + 1.
                })
        },
    );
    assert!(!right_over_left.is_active() && !left_over_right.is_active());
    assert_eq!(opacity.value(), 100.);
    assert_eq!(opacity_value.text(), "100%");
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
        let mut ancestor = panes[i].parent();
        let pane = loop {
            let widget = ancestor.expect("Comparison canvas has a .comparison-pane ancestor");
            if widget.has_css_class("comparison-pane") {
                break widget;
            }
            ancestor = widget.parent();
        };
        assert!(pane.has_css_class("active"));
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
                    && facts.contains("% · ")
                    && facts.ends_with(&format!("{} × {}", dimensions[i][0], dimensions[i][1]))
                    && descendants(&pane.parent().unwrap())
                        .into_iter()
                        .any(|widget| {
                            widget.widget_name() == "comparison-pane-state" && !widget.is_visible()
                        })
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
    let banner = named(&window, "notice-bar");
    let notice = banner
        .first_child()
        .unwrap()
        .downcast::<gtk::Label>()
        .unwrap();
    assert!(!drop_paths(&c, &[&third, &third]));
    assert!(banner.is_visible());
    assert!(notice.text().contains("Drop one local image"));
    assert_eq!(
        notice.tooltip_text().as_deref(),
        Some(notice.text().as_str())
    );
    replace(&c, &directory.join("broken.jpg"));
    replace(&c, &third);
    assert!(
        banner.is_visible(),
        "retain the warning until accepted pixels"
    );
    until("replacement rejects stale open result", || {
        c.published_stamp() > stamp && c.texture().is_some()
    });
    assert!(!banner.is_visible());
    assert!(notice.text().is_empty());
    assert!(notice.tooltip_text().is_none());
    assert!(named(&window, "status-bar").is_mapped());
    assert_eq!(
        std::fs::read(&third).unwrap(),
        std::fs::read(fixtures.join("baseline.jpg")).unwrap()
    );
    assert!(!exif.is_active());
    let published = c.published_stamp();
    let incoming = third.with_extension("incoming");
    std::fs::copy(&third, &incoming).unwrap();
    std::fs::rename(&incoming, &third).unwrap();
    exif.emit_clicked();
    until("EXIF checks the previously accepted pane source", || {
        descendants(&c.parent().unwrap()).into_iter().any(|widget| {
            widget.is_mapped()
                && widget
                    .downcast::<gtk::Label>()
                    .is_ok_and(|label| label.text() == "EXIF unavailable")
        })
    });
    assert_eq!(c.published_stamp(), published);
    exif.emit_clicked();
    activate(&window, "browser");
    until("return to Browser", || grid.is_mapped());
    assert_eq!(selection.selection().size(), 2);
    assert_eq!(location.text().as_str(), directory.to_str().unwrap());
    // Invalid locations retain the previous successful folder and selection.
    activate(&window, "location");
    location.set_text(directory.join("missing-folder").to_str().unwrap());
    location.emit_by_name::<()>("activate", &[]);
    until("honest folder error", || {
        labels(&window)
            .iter()
            .any(|s| s.contains("Folder unavailable:"))
    });
    assert_eq!(selection.n_items(), 5);
    assert_eq!(selection.selection().size(), 2);
    assert_eq!(
        location.text().as_str(),
        directory.join("missing-folder").to_str().unwrap()
    );
    key(&window, gdk::Key::Escape, gdk::ModifierType::empty());
    assert_eq!(location.text().as_str(), directory.to_str().unwrap());
    activate(&window, "open-selected");
    let editor = named(&window, "editor-canvas")
        .downcast::<Canvas>()
        .unwrap();
    until("selected images in Editor", || {
        editor.is_mapped() && editor.texture().is_some() && tabs(&window) == 1
    });
    let tab = named(&window, "filmstrip-toggle-tab")
        .downcast::<gtk::Button>()
        .unwrap();
    let collapsed_strip = named(&window, "filmstrip-collapsed-strip");
    let action = window.lookup_action("filmstrip").unwrap();
    let strip = film
        .ancestor(gtk::ScrolledWindow::static_type())
        .and_downcast::<gtk::ScrolledWindow>()
        .unwrap();
    let dock = named(&window, "filmstrip-dock");
    let resize_handle = named(&window, "filmstrip-resize-handle");
    let stage = named(&window, "image-stage");
    let hud = named(&window, "zoom-hud");
    let hud_gap = || {
        hud.compute_bounds(&stage)
            .map(|bounds| stage.height() as f32 - bounds.y() - bounds.height())
    };
    until(
        "Viewer shows the default +25% (88px) border-tab filmstrip dock",
        || {
            strip.is_mapped()
                && dock.is_mapped()
                && tab.is_mapped()
                && tab.has_css_class("expanded")
                && resize_handle.is_mapped()
                && film.model().is_some_and(|model| model.n_items() >= 2)
                && strip.height() == 88
                && hud_gap().is_some_and(|gap| (gap - (dock.height() as f32 + 16.)).abs() <= 2.)
        },
    );
    // Filmstrip multi-selection in Viewer smoothly enters Comparison in place with A/B badges.
    let keep_view = named(&window, "image-keep-view")
        .downcast::<gtk::ToggleButton>()
        .unwrap();
    assert!(
        keep_view.is_mapped() && !keep_view.is_active(),
        "Viewer exposes Keep zoom & pan unchecked by default"
    );
    assert!(window.lookup_action("keep-view").unwrap().is_enabled());
    let film_selection = film.model().unwrap();
    assert!(film_selection.select_range(0, 2, true));
    let compare_overlay = named(&window, "comparison-overlay-right");
    until(
        "Filmstrip 2-photo multi-selection transitions seamlessly into Comparison",
        || {
            compare_overlay.is_mapped()
                && !keep_view.is_mapped()
                && strip.is_mapped()
                && descendants(film.upcast_ref()).iter().any(|w| {
                    w.widget_name() == "film-compare-badge"
                        && w.is_mapped()
                        && w.downcast_ref::<gtk::Label>()
                            .is_some_and(|l| l.text() == "A")
                })
        },
    );
    // Activating a filmstrip tile (Enter/double-click or single-select) isolates back to Viewer.
    film.emit_by_name::<()>("activate", &[&0u32]);
    until(
        "activating a filmstrip tile isolates back into Viewer",
        || editor.is_mapped() && !compare_overlay.is_mapped(),
    );
    let viewer_canvas_height = editor.height();
    // Drag filmstrip top handle upward to verify vertical resizing up to 3x (<=210px) limit.
    move_pointer(&window, &native, &resize_handle);
    xdotool(&["mousedown", "1"]);
    xdotool(&["mousemove_relative", "--", "0", "-80"]);
    xdotool(&["mouseup", "1"]);
    until(
        "dragging filmstrip handle enlarges the filmstrip vertically",
        || strip.height() > 120 && strip.height() <= 210,
    );
    // Double-click handle resets back to default 88px.
    move_pointer(&window, &native, &resize_handle);
    xdotool(&["click", "--repeat", "2", "--delay", "40", "1"]);
    until(
        "double-clicking filmstrip handle resets height to default 88px",
        || strip.height() == 88,
    );
    key(&window, gdk::Key::F9, gdk::ModifierType::empty());
    until(
        "F9 collapses filmstrip into the 34px border-tab strip",
        || {
            !strip.is_mapped()
                && collapsed_strip.is_mapped()
                && tab.is_mapped()
                && tab.has_css_class("collapsed")
                && editor.height() > viewer_canvas_height + 40
                && hud_gap().is_some_and(|gap| (gap - (dock.height() as f32 + 16.)).abs() <= 2.)
        },
    );
    assert_eq!(action.state().and_then(|state| state.get()), Some(false));
    tab.emit_clicked();
    until("clicking the border tab restores Viewer filmstrip", || {
        strip.is_mapped() && tab.has_css_class("expanded")
    });
    // Viewer BackSpace and Mouse Back/Forward return to Browser and back to Viewer.
    xdotool(&["windowfocus", "--sync", &native]);
    editor.grab_focus();
    xdotool(&["key", "BackSpace"]);
    until("BackSpace returns from Viewer to Browser", || {
        grid.is_mapped()
    });
    move_pointer(&window, &native, &grid);
    xdotool(&["click", "9"]);
    until("Mouse Forward returns from Browser to Viewer", || {
        editor.is_mapped()
    });
    move_pointer(&window, &native, &editor);
    xdotool(&["click", "8"]);
    until("Mouse Back returns from Viewer to Browser", || {
        grid.is_mapped()
    });
    move_pointer(&window, &native, &grid);
    xdotool(&["click", "9"]);
    until("Mouse Forward restores Viewer", || editor.is_mapped());
    assert!(
        keep_view.is_mapped() && !keep_view.is_active(),
        "Keep zoom & pan is visible in Viewer"
    );
    activate(&window, "edit-image");
    until("photograph is prepared for editing", || {
        window.lookup_action("add-adjustment").unwrap().is_enabled()
    });
    assert!(
        !window.lookup_action("keep-view").unwrap().is_enabled(),
        "Keep zoom & pan action is disabled in Edit mode"
    );
    until("Keep zoom & pan hides after Edit bar crossfade", || {
        !keep_view.is_mapped()
    });
    // Selecting another photo in the Filmstrip while in Edit mode stays in Edit mode.
    assert!(film_selection.select_item(1, true));
    until(
        "Filmstrip selection switches photo while remaining in Edit mode",
        || {
            editor.texture().is_some()
                && labels(&window).iter().any(|s| s == "b.png")
                && window.lookup_action("add-adjustment").unwrap().is_enabled()
                && named(&window, "inspector-pane").is_mapped()
                && !keep_view.is_mapped()
        },
    );
    assert!(film_selection.select_item(0, true));
    until(
        "Filmstrip returns to first photo while remaining in Edit mode",
        || {
            editor.texture().is_some()
                && labels(&window).iter().any(|s| s == "a.jpg")
                && window.lookup_action("add-adjustment").unwrap().is_enabled()
                && named(&window, "inspector-pane").is_mapped()
        },
    );
    let edit_stamp = editor.published_stamp();
    assert!(
        strip.is_mapped() && tab.has_css_class("expanded"),
        "Edit shares the Viewer request"
    );
    activate(&window, "filmstrip");
    until("menu action hides the Edit filmstrip", || {
        !strip.is_mapped() && tab.has_css_class("collapsed")
    });
    activate(&window, "filmstrip");
    until("menu action restores the Edit filmstrip", || {
        strip.is_mapped() && tab.has_css_class("expanded")
    });
    activate(&window, "add-adjustment");
    until("edited image", || {
        editor.published_stamp() > edit_stamp
            && editor.texture().is_some()
            && labels(&window).iter().any(|s| s.ends_with("Unsaved"))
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
    assert_eq!(tabs(&window), 1, "route close retains the dirty document");
    activate(&window, "editor");
    until("dirty Editor retained", || {
        editor.is_mapped()
            && editor.texture().is_some()
            && labels(&window).iter().any(|s| s.ends_with("Unsaved"))
    });
    assert_eq!(tabs(&window), 1);
    assert_eq!(
        texture_content(&editor.texture().unwrap()),
        expected_content,
        "route return retains edited image dimensions and pixels"
    );
    assert!(labels(&window).iter().any(|s| s.contains("Unsaved")));
    // The dirty source stays intact when a specifically authorized target fails.
    activate(&window, "browser");
    let broken = gio::File::for_path(directory.join("broken.jpg"));
    for response in ["cancel", "discard"] {
        gtk::prelude::WidgetExt::activate_action(
            &window,
            "win.open-file",
            Some(&broken.uri().to_variant()),
        )
        .unwrap();
        let prompt = gtk::Window::list_toplevels()
            .into_iter()
            .filter_map(|widget| widget.downcast::<adw::MessageDialog>().ok())
            .find(|dialog| dialog.is_mapped() && dialog.widget_name() == "replacement-prompt")
            .unwrap();
        assert_eq!(prompt.default_response().as_deref(), Some("cancel"));
        prompt.response(response);
        assert!(grid.is_mapped());
        assert_eq!(
            texture_content(&editor.texture().unwrap()),
            expected_content
        );
    }
    until("individual decode error", || {
        descendants(window.upcast_ref())
            .into_iter()
            .filter_map(|widget| widget.downcast::<gtk::Label>().ok())
            .any(|label| {
                label.is_mapped()
                    && label.text().contains("“broken.jpg” could not be opened")
                    && label
                        .parent()
                        .is_some_and(|parent| parent.has_css_class("notice-bar"))
            })
    });
    assert!(grid.is_mapped());
    activate(&window, "editor");
    assert_eq!(tabs(&window), 1);
    assert!(labels(&window).iter().any(|s| s.contains("Unsaved")));
    assert_eq!(
        texture_content(&editor.texture().unwrap()),
        expected_content
    );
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
    for name in ["a.jpg", "broken.jpg", "d.jpg"] {
        std::fs::remove_file(directory.join(name)).unwrap();
    }
    activate(&window, "folder-refresh");
    until("refresh publishes remaining file types", || {
        selection.n_items() == 4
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

#[test]
fn native_keyboard_mouse_navigation_quick_overlay_and_panning() {
    assert_eq!(
        std::env::var("VISUALYSIUM_PRIVATE_DISPLAY").as_deref(),
        Ok("1"),
        "Run inside tests/acceptance/native_session.py"
    );
    let status = std::process::Command::new("dbus-run-session")
        .arg("--")
        .arg(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            "native_keyboard_mouse_navigation_quick_overlay_and_panning_isolated",
            "--nocapture",
        ])
        .status()
        .unwrap();
    assert!(
        status.success(),
        "navigation/overlay/panning smoke: {status}"
    );
}

#[test]
#[ignore = "launched by native_keyboard_mouse_navigation_quick_overlay_and_panning in its own GTK process"]
fn native_keyboard_mouse_navigation_quick_overlay_and_panning_isolated() {
    assert_eq!(
        std::env::var("VISUALYSIUM_PRIVATE_DISPLAY").as_deref(),
        Ok("1"),
        "Run inside tests/acceptance/native_session.py"
    );
    let directory =
        std::env::temp_dir().join(format!("visualysium-nav-pan-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).unwrap();
    let save_solid = |path: &Path, rgba: [u8; 4]| {
        let (w, h) = (1600i32, 1200i32);
        let mut pixels = Vec::with_capacity((w * h * 4) as usize);
        for _ in 0..(w * h) {
            pixels.extend_from_slice(&rgba);
        }
        let tex = gdk::MemoryTexture::new(
            w,
            h,
            gdk::MemoryFormat::R8g8b8a8,
            &glib::Bytes::from_owned(pixels),
            (w * 4) as usize,
        );
        tex.save_to_png(path).unwrap();
    };
    save_solid(&directory.join("a.png"), [210, 40, 40, 255]);
    save_solid(&directory.join("b.png"), [40, 90, 210, 255]);

    adw::init().unwrap();
    let app = visualysium_desktop::application();
    app.register(None::<&gio::Cancellable>).unwrap();
    app.activate();
    let window = app
        .windows()
        .into_iter()
        .find_map(|w| w.downcast::<adw::ApplicationWindow>().ok())
        .unwrap();
    until("window mapped", || window.is_mapped());
    let native = native_window_id(&window);
    xdotool(&["windowfocus", "--sync", &native]);

    activate(&window, "browser");
    let grid = named(&window, "browser-grid")
        .downcast::<gtk::GridView>()
        .unwrap();
    let location = named(&window, "browser-location")
        .downcast::<gtk::Entry>()
        .unwrap();
    until("browser mapped", || grid.is_mapped());
    activate(&window, "location");
    location.set_text(directory.to_str().unwrap());
    location.emit_by_name::<()>("activate", &[]);
    let selection = grid.model().unwrap();
    until("two 1600x1200 images listed", || {
        location.text().as_str() == directory.to_str().unwrap() && selection.n_items() == 2
    });
    assert!(
        selection.is_selected(0),
        "opening a new folder genuinely selects the first item"
    );

    // Open the auto-selected first image directly via Enter and verify Ctrl+Direction zoom-only panning + clamping.
    grid.grab_focus();
    xdotool(&["key", "Return"]);
    let editor = named(&window, "editor-canvas")
        .downcast::<Canvas>()
        .unwrap();
    until("1600x1200 Viewer image ready", || {
        editor.is_mapped() && editor.texture().is_some()
    });
    activate(&window, "fit");
    until("Viewer at Fit", || editor.inspection_view().pan == [0., 0.]);
    editor.grab_focus();
    xdotool(&["key", "ctrl+Right", "ctrl+Down"]);
    assert_eq!(
        editor.inspection_view().pan,
        [0., 0.],
        "Ctrl+Direction must be a no-op when not zoomed (Fit)"
    );
    activate(&window, "zoom-200");
    until("Viewer zoomed to 200%", || {
        (editor.inspection_view().zoom - 2.).abs() < 1e-6
    });
    editor.grab_focus();
    xdotool(&["key", "ctrl+Right", "ctrl+Down"]);
    until("Ctrl+Direction pans zoomed Viewer image", || {
        let pan = editor.inspection_view().pan;
        pan[0] < 0. && pan[1] < 0.
    });
    let step_pan = editor.inspection_view().pan;
    // Pressing Ctrl+Shift+Right repeatedly clamps strictly at the drag bound.
    for _ in 0..30 {
        xdotool(&["key", "ctrl+shift+Right"]);
    }
    until("Ctrl+Shift+Right reaches Viewer pan clamp", || {
        editor.inspection_view().pan[0] < step_pan[0]
    });
    let clamped_x = editor.inspection_view().pan[0];
    xdotool(&["key", "ctrl+shift+Right"]);
    assert!(
        (editor.inspection_view().pan[0] - clamped_x).abs() < 1e-6,
        "Viewer pan must stay clamped at mouse-drag limit"
    );
    xdotool(&["key", "ctrl+Left", "ctrl+Up"]);
    until("Ctrl+Left/Up reverses Viewer pan", || {
        let pan = editor.inspection_view().pan;
        pan[0] > clamped_x && pan[1] > step_pan[1]
    });

    // BackSpace inside an editable Zoom entry edits text and stays in Viewer.
    let zoom_entry = named(&window, "zoom-percent")
        .downcast::<gtk::Entry>()
        .unwrap();
    zoom_entry.grab_focus();
    let zoom_text_before = zoom_entry.text().to_string();
    zoom_entry.set_position(-1);
    xdotool(&["key", "BackSpace"]);
    until("BackSpace edits zoom entry without leaving Viewer", || {
        zoom_entry.text().as_str() != zoom_text_before
    });
    assert!(
        editor.is_mapped() && !grid.is_mapped(),
        "BackSpace inside editable entry must not leave Viewer"
    );
    zoom_entry.set_text(&zoom_text_before);
    editor.grab_focus();

    // Viewer Keep zoom & pan: OFF resets to Fit; ON preserves exact zoom & pan across switches.
    let keep_view = named(&window, "image-keep-view")
        .downcast::<gtk::ToggleButton>()
        .unwrap();
    assert!(keep_view.is_mapped() && !keep_view.is_active());
    activate(&window, "next-image");
    until(
        "next photo resets to Fit when Keep zoom & pan is OFF",
        || {
            labels(&window).iter().any(|s| s == "b.png")
                && editor.texture().is_some()
                && editor.inspection_view().fit
                && editor.inspection_view().pan == [0., 0.]
        },
    );
    keep_view.emit_clicked();
    assert!(keep_view.is_active());
    activate(&window, "zoom-200");
    until("Viewer zoomed to 200% on b.png", || {
        !editor.inspection_view().fit && (editor.inspection_view().zoom - 2.).abs() < 1e-6
    });
    editor.grab_focus();
    xdotool(&["key", "ctrl+Right", "ctrl+Down"]);
    until("Viewer panned off-center on b.png", || {
        let pan = editor.inspection_view().pan;
        pan[0] < 0. && pan[1] < 0.
    });
    let saved_view = editor.inspection_view();
    activate(&window, "previous-image");
    until(
        "previous photo preserves zoom & pan when Keep zoom & pan is ON",
        || {
            labels(&window).iter().any(|s| s == "a.png")
                && editor.texture().is_some()
                && !editor.inspection_view().fit
        },
    );
    let restored_view = editor.inspection_view();
    assert!(
        (restored_view.zoom - saved_view.zoom).abs() < 1e-6,
        "expected zoom {} to be preserved, got {}",
        saved_view.zoom,
        restored_view.zoom
    );
    assert!(
        (restored_view.pan[0] - saved_view.pan[0]).abs() < 1e-6
            && (restored_view.pan[1] - saved_view.pan[1]).abs() < 1e-6,
        "expected pan {:?} to be preserved, got {:?}",
        saved_view.pan,
        restored_view.pan
    );
    keep_view.emit_clicked();
    assert!(!keep_view.is_active());
    editor.grab_focus();

    // Enter Edit with Crop tool active: Ctrl+Direction still pans zoomed image.
    activate(&window, "edit-image");
    until("Edit ready", || {
        window.lookup_action("add-adjustment").unwrap().is_enabled()
    });
    activate(&window, "crop");
    activate(&window, "zoom-200");
    until("Edit zoomed to 200%", || {
        (editor.inspection_view().zoom - 2.).abs() < 1e-6
    });
    editor.grab_focus();
    let edit_before = editor.inspection_view().pan;
    xdotool(&["key", "ctrl+Right", "ctrl+Down"]);
    until(
        "Ctrl+Direction pans zoomed Edit image even with Crop tool",
        || {
            let pan = editor.inspection_view().pan;
            pan[0] < edit_before[0] && pan[1] < edit_before[1]
        },
    );

    // BackSpace returns from Edit to Browser.
    xdotool(&["key", "BackSpace"]);
    until("BackSpace returns from Edit to Browser", || {
        grid.is_mapped()
    });

    // Open 2-image Comparison and verify Ctrl+Tab Tab-release + Ctrl+Direction zoom-panning.
    selection.select_all();
    activate(&window, "compare-selected");
    let a = named(&window, "comparison-a").downcast::<Canvas>().unwrap();
    let b = named(&window, "comparison-b").downcast::<Canvas>().unwrap();
    let right_over_left = named(&window, "comparison-overlay-right")
        .downcast::<gtk::ToggleButton>()
        .unwrap();
    until("1600x1200 Comparison ready", || {
        a.is_mapped() && b.is_mapped() && a.texture().is_some() && b.texture().is_some()
    });
    let base_a = painted_pixels(&window, &a);
    let base_b = painted_pixels(&window, &b);
    a.grab_focus();
    // Hold Ctrl+Tab, release ONLY Tab while Ctrl stays down: must return to normal!
    xdotool(&["keydown", "Control_L", "keydown", "Tab"]);
    until("Ctrl+Tab activates R->L overlay", || {
        right_over_left.is_active() && painted_pixels(&window, &a) != base_a
    });
    assert_eq!(painted_pixels(&window, &b), base_b);
    xdotool(&["keyup", "Tab"]);
    until_with_diagnostics(
        "releasing Tab alone clears quick R->L overlay",
        || !right_over_left.is_active() && painted_pixels(&window, &a) == base_a,
        || {
            format!(
                "right_over_left={}, pixels_equal={}",
                right_over_left.is_active(),
                painted_pixels(&window, &a) == base_a
            )
        },
    );
    xdotool(&["keyup", "Control_L"]);

    // Comparison Ctrl+Direction: no-op at Fit, pans when zoomed to 200%, respects clamp.
    click(&window, "comparison-fit");
    until("Comparison at Fit", || a.inspection_view().pan == [0., 0.]);
    a.grab_focus();
    xdotool(&["key", "ctrl+Right", "ctrl+Down"]);
    assert_eq!(
        a.inspection_view().pan,
        [0., 0.],
        "Ctrl+Direction must not pan Comparison at Fit"
    );
    key(&window, gdk::Key::_2, gdk::ModifierType::empty());
    until("Comparison zoomed to 200%", || {
        (a.inspection_view().zoom - 2.).abs() < 1e-6
    });
    a.grab_focus();
    xdotool(&["key", "ctrl+Right", "ctrl+Down"]);
    until("Ctrl+Direction pans zoomed Comparison pane", || {
        let pan = a.inspection_view().pan;
        pan[0] < 0. && pan[1] < 0.
    });
    let comp_pan = a.inspection_view().pan;
    for _ in 0..30 {
        xdotool(&["key", "ctrl+shift+Right"]);
    }
    until("Ctrl+Shift+Right clamps Comparison pan", || {
        a.inspection_view().pan[0] < comp_pan[0]
    });
    let comp_clamped_x = a.inspection_view().pan[0];
    xdotool(&["key", "ctrl+shift+Right"]);
    assert!(
        (a.inspection_view().pan[0] - comp_clamped_x).abs() < 1e-6,
        "Comparison pan must stay clamped at mouse-drag limit"
    );

    activate(&window, "browser");
    until("return to Browser before closing", || grid.is_mapped());
    grid.grab_focus();
    xdotool(&["key", "BackSpace"]);
    until(
        "BackSpace in Browser navigates back in browse history",
        || location.text().as_str() != directory.to_str().unwrap(),
    );
    window.close();
    until("cleanup", || {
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
    let _ = std::fs::remove_dir_all(directory);
}
