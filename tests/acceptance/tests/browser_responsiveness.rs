#![cfg(feature = "native")]
//! T042: owned native input acknowledgement, separate from preview completion.
//! Compile in the worker; execute only in the Lead's private native_session.py.
use adw::prelude::*;
use gtk::{gio, glib};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    cell::Cell,
    fs,
    io::Read,
    os::unix::fs::{DirBuilderExt, MetadataExt},
    panic::{catch_unwind, resume_unwind, AssertUnwindSafe},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    rc::Rc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use visualysium_desktop::canvas::Canvas;

const WAIT: Duration = Duration::from_secs(20);

// Bound each burst even if a source continuously marks the context pending.
fn pump() {
    let context = glib::MainContext::default();
    let end = Instant::now() + Duration::from_millis(1);
    for _ in 0..8 {
        if !context.pending() {
            break;
        }
        context.iteration(false);
        if Instant::now() >= end {
            break;
        }
    }
}

fn until(description: &str, timeout: Duration, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    loop {
        if ready() {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{description}: deadline exceeded"
        );
        pump();
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn observe_for(duration: Duration, mut observe: impl FnMut()) {
    let end = Instant::now() + duration;
    while Instant::now() < end {
        observe();
        pump();
        std::thread::sleep(Duration::from_millis(1));
    }
    observe();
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
        .unwrap_or_else(|| panic!("missing native widget {name}"))
}

fn sha(path: &Path) -> String {
    let mut file = fs::File::open(path).unwrap();
    let mut hash = Sha256::new();
    let mut buffer = [0; 65536];
    loop {
        let read = file.read(&mut buffer).unwrap();
        if read == 0 {
            break;
        }
        hash.update(&buffer[..read]);
    }
    format!("{:x}", hash.finalize())
}

struct Evidence {
    path: PathBuf,
    data: Value,
}

impl Evidence {
    fn save(&self) {
        fs::write(&self.path, serde_json::to_vec_pretty(&self.data).unwrap()).unwrap();
    }

    fn phase(&mut self, name: &str, observation: Value) {
        self.data["phases"][name] = observation;
        // Actual whole-process observations; never equate RSS with preview accounting.
        self.data["resources"][name] = json!({
            "proc_self_status": fs::read_to_string("/proc/self/status").ok(),
            "proc_self_io": fs::read_to_string("/proc/self/io").ok(),
        });
        self.save();
    }
}

struct OwnedData {
    root: PathBuf,
    browse: PathBuf,
    obsolete: PathBuf,
    latest: PathBuf,
    compare: PathBuf,
    close: PathBuf,
}

impl OwnedData {
    fn create(root: PathBuf, repo: &Path, evidence: &mut Evidence) -> Self {
        fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        let data = Self {
            browse: root.join("browse"),
            obsolete: root.join("obsolete"),
            latest: root.join("latest"),
            compare: root.join("compare"),
            close: root.join("close"),
            root,
        };
        for folder in [
            &data.browse,
            &data.obsolete,
            &data.latest,
            &data.compare,
            &data.close,
        ] {
            fs::create_dir(folder).unwrap();
        }
        let common = repo.join("crates/visualysium-formats/tests/data/common-raster");
        let medium = Path::new("/tmp/visualysium-medium-loading-i3h5p0tq/images");
        let jpg = medium.join("photo.jpg");
        let png = medium.join("photo.png");
        let sources = [
            common.join("baseline.jpg"),
            common.join("srgb.png"),
            common.join("rgb8.tiff"),
            if jpg.is_file() {
                jpg
            } else {
                common.join("baseline.jpg")
            },
            if png.is_file() {
                png
            } else {
                common.join("srgb.png")
            },
            repo.join("fixtures/images/signed-float.exr"),
        ];
        let identities: Vec<_> = sources
            .iter()
            .map(|path| {
                let m = fs::metadata(path).unwrap();
                json!({"path": path, "sha256": sha(path), "bytes": m.len(),
                       "dev": m.dev(), "inode": m.ino()})
            })
            .collect();
        let mut links = Vec::new();
        let mut link = |folder: &Path, name: String, source: usize| {
            let target = folder.join(name);
            fs::hard_link(&sources[source], &target).expect("same-filesystem owned hardlink");
            let metadata = fs::metadata(&target).unwrap();
            links.push(json!({"path": target, "source_index": source,
                              "dev": metadata.dev(), "inode": metadata.ino()}));
        };
        for i in 0..999 {
            let source = i % 5;
            let extension = sources[source].extension().unwrap().to_str().unwrap();
            link(&data.browse, format!("image-{i:04}.{extension}"), source);
            link(&data.close, format!("close-{i:04}.{extension}"), source);
        }
        link(&data.browse, "unsupported-0999.exr".into(), 5);
        link(&data.close, "unsupported-0999.exr".into(), 5);
        for i in 0..7 {
            link(&data.obsolete, format!("obsolete-{i:02}.jpg"), 0);
        }
        for i in 0..3 {
            link(&data.latest, format!("latest-{i:02}.png"), 1);
        }
        let comparison_folder = std::env::var_os("VISUALYSIUM_COMPARE_INPUTS").map(PathBuf::from);
        let comparison_sources = comparison_folder
            .map(|p| [p.join("photo.png"), p.join("photo.tiff")])
            .unwrap_or_else(|| [sources[1].clone(), sources[2].clone()]);
        for (name, source) in ["a.png", "b.tiff"].into_iter().zip(&comparison_sources) {
            fs::hard_link(source, data.compare.join(name)).expect("owned comparison hardlink");
        }
        evidence.data["comparison_sources"] =
            json!(comparison_sources.map(|p| json!({"sha256": sha(&p), "path": p})));
        evidence.data["inputs"] = json!({
            "owned_root": data.root, "browse_entries": 1000, "sources": identities,
            "links": links,
            "limitation": "Repeated hardlinks of existing synthetic fixtures and, when present, two medium images; not a diverse corpus. No media generation or network.",
        });
        evidence.save();
        data
    }

    fn cleanup(&self) {
        // This path was created exclusively with create(), never create_dir_all().
        assert!(self
            .root
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("vlys-t042-"));
        fs::remove_dir_all(&self.root).unwrap();
        assert!(!self.root.exists());
    }
}

// Run only against the guarded private display. No implicit settle delay.
fn x11(args: &[&str]) -> String {
    let mut child = Command::new("xdotool")
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("private-session xdotool");
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if child.try_wait().unwrap().is_some() {
            let out = child.wait_with_output().unwrap();
            assert!(
                out.status.success(),
                "xdotool {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            return String::from_utf8(out.stdout).unwrap().trim().to_owned();
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("xdotool {args:?}: bounded command deadline");
        }
        pump();
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn owned_window(window: &adw::ApplicationWindow) -> String {
    let pid = std::process::id().to_string();
    let title = window.title().unwrap();
    let ids = x11(&["search", "--all", "--onlyvisible", "--pid", &pid]);
    let matching: Vec<_> = ids
        .lines()
        .filter(|id| x11(&["getwindowname", id]) == title.as_str())
        .collect();
    assert_eq!(
        matching.len(),
        1,
        "unique PID-and-title-owned native window"
    );
    let id = matching[0].to_owned();
    x11(&["windowfocus", "--sync", &id]);
    until("owned main-window activation", WAIT, || window.is_active());
    assert_eq!(x11(&["getwindowfocus"]), id, "actual X11 focus");
    id
}

fn focus(window: &adw::ApplicationWindow, widget: &impl IsA<gtk::Widget>, id: &str) {
    assert!(widget.grab_focus(), "widget accepts focus");
    until("actual native widget focus", WAIT, || {
        window.is_active()
            && gtk::prelude::GtkWindowExt::focus(window)
                .is_some_and(|w| w == *widget.as_ref() || w.is_ancestor(widget))
    });
    assert_eq!(x11(&["getwindowfocus"]), id);
}

fn entry_count(grid: &gtk::GridView) -> u32 {
    grid.model().map_or(0, |model| model.n_items())
}

fn tile_filename(tooltip: &str) -> Option<&str> {
    Path::new(tooltip.split_once('\n')?.0).file_name()?.to_str()
}

fn tile_names(grid: &gtk::GridView) -> Vec<String> {
    descendants(grid.upcast_ref())
        .into_iter()
        .filter(|w| w.has_css_class("browser-tile") && w.is_mapped())
        .filter_map(|w| Some(tile_filename(&w.tooltip_text()?)?.to_owned()))
        .collect()
}

fn selected_name(window: &adw::ApplicationWindow) -> glib::GString {
    named(window, "browser-preview-name")
        .downcast::<gtk::Label>()
        .unwrap()
        .text()
}

fn previews(grid: &gtk::GridView, selected: &str) -> Value {
    let viewport = grid.ancestor(gtk::ScrolledWindow::static_type()).unwrap();
    let mut tiles: Vec<_> = descendants(grid.upcast_ref())
        .into_iter()
        .filter(|w| w.has_css_class("browser-tile") && w.is_mapped())
        .filter(|tile| {
            tile.compute_bounds(&viewport).is_some_and(|b| {
                b.x() + b.width() > 0.
                    && b.y() + b.height() > 0.
                    && b.x() < viewport.width() as f32
                    && b.y() < viewport.height() as f32
            })
        })
        .map(|tile| {
            let has_texture = descendants(&tile).iter().any(|w| {
                w.downcast_ref::<gtk::Picture>()
                    .is_some_and(|p| p.paintable().is_some())
            });
            json!({"tooltip": tile.tooltip_text().map(|t| t.to_string()),
                   "texture": has_texture})
        })
        .collect();
    let textures = tiles.iter().filter(|t| t["texture"] == true).count();
    let loading = tiles
        .iter()
        .filter(|t| {
            t["tooltip"]
                .as_str()
                .is_some_and(|s| s.contains("Loading preview"))
        })
        .count();
    let visible = tiles.len();
    // Keep the selected cold-image assertion observable even after truncation.
    tiles.sort_by_key(|t| t["tooltip"].as_str().and_then(tile_filename) != Some(selected));
    tiles.truncate(8);
    json!({"viewport_tiles": visible, "textures": textures, "loading_markers": loading,
           "placeholders": visible - textures, "tiles": tiles,
           "tile_sample_limit": 8, "tile_sample_selected_first": true})
}

fn widget_state(widget: &gtk::Widget) -> Value {
    json!({"class": widget.type_().name(), "name": widget.widget_name().to_string(),
           "mapped": widget.is_mapped(), "visible": widget.is_visible(),
           "sensitive": widget.is_sensitive()})
}

// Read-only failure evidence: no X11 subprocess, focus changes or dialog response.
fn ui_state(window: &adw::ApplicationWindow) -> Value {
    let widgets = descendants(window.upcast_ref());
    let mut ancestry = Vec::new();
    let mut current = gtk::prelude::GtkWindowExt::focus(window);
    while let Some(widget) = current {
        ancestry.push(widget_state(&widget));
        if ancestry.len() == 12 {
            break;
        }
        current = widget.parent();
    }
    let searches: Vec<_> = widgets
        .iter()
        .filter_map(|w| w.downcast_ref::<gtk::SearchEntry>())
        .filter(|s| s.is_mapped() && s.is_visible())
        .map(|s| {
            json!({"widget": widget_state(s.upcast_ref()),
                       "placeholder": s.placeholder_text().map(|s| s.to_string()),
                       "text": s.text().to_string()})
        })
        .collect();
    let model = widgets
        .iter()
        .find(|w| w.widget_name() == "browser-grid")
        .and_then(|w| w.downcast_ref::<gtk::GridView>())
        .map(|grid| {
            let selection = grid.model().unwrap().selection();
            json!({"count": entry_count(grid),
                   "first_names": tile_names(grid).into_iter().take(8).collect::<Vec<_>>(),
                   "selected_count": selection.size(),
                   "selected_name": selected_name(window).as_str()})
        });
    let stacks: Vec<_> = widgets
        .iter()
        .filter_map(|w| w.downcast_ref::<gtk::Stack>())
        .filter(|s| s.is_mapped())
        .take(8)
        .map(|s| {
            json!({"name": s.widget_name().to_string(),
                        "visible_child": s.visible_child_name().map(|s| s.to_string())})
        })
        .collect();
    // GTK toplevels belong to this test process, including transient dialogs
    // which need not be registered in Application::windows().
    let toplevels: Vec<_> = gtk::Window::list_toplevels()
        .into_iter()
        .filter_map(|w| w.downcast::<gtk::Window>().ok())
        .filter(|w| w.is_mapped())
        .take(8)
        .map(|w| {
            let message = w.downcast_ref::<adw::MessageDialog>().map(|d| {
                json!({"heading": d.heading().map(|s| s.to_string()),
                       "body": d.body().to_string()})
            });
            let labels: Vec<_> = descendants(w.upcast_ref())
                .iter()
                .filter_map(|w| w.downcast_ref::<gtk::Label>())
                .filter(|l| l.is_mapped() && !l.text().is_empty())
                .take(8)
                .map(|l| l.text().chars().take(160).collect::<String>())
                .collect();
            json!({"widget": widget_state(w.upcast_ref()),
                   "title": w.title().map(|s| s.to_string()), "modal": w.is_modal(),
                   "active": w.is_active(), "message": message, "labels": labels,
                   "transient_for": w.transient_for().map(|p| json!({
                       "title": p.title().map(|s| s.to_string()),
                       "is_main_window": p == *window.upcast_ref::<gtk::Window>()})),
                   "focus": gtk::prelude::GtkWindowExt::focus(&w).as_ref().map(widget_state)})
        })
        .collect();
    json!({"window": widget_state(window.upcast_ref()), "active": window.is_active(),
           "focus_ancestry": ancestry, "mapped_visible_search_count": searches.len(),
           "mapped_visible_search_entries": searches.into_iter().take(8).collect::<Vec<_>>(),
           "browser_model": model, "mapped_stacks": stacks, "owned_toplevels": toplevels,
           "status": widgets.iter().find(|w| w.widget_name() == "document-status")
               .and_then(|w| w.downcast_ref::<gtk::Label>()).map(|l| l.text().to_string()),
           "status_tooltip": widgets.iter().find(|w| w.widget_name() == "document-status")
               .and_then(|w| w.tooltip_text()).map(|s| s.to_string())})
}

fn point(window: &adw::ApplicationWindow, widget: &impl IsA<gtk::Widget>) -> (String, String) {
    let bounds = widget.compute_bounds(window).expect("mapped target bounds");
    // Match native_bridge: add the GTK native-surface offset before scaling.
    let (tx, ty) = window.surface_transform();
    let scale = f64::from(window.scale_factor());
    (
        ((f64::from(bounds.x() + bounds.width() / 2.) + tx) * scale)
            .round()
            .to_string(),
        ((f64::from(bounds.y() + bounds.height() / 2.) + ty) * scale)
            .round()
            .to_string(),
    )
}

fn click(window: &adw::ApplicationWindow, widget: &impl IsA<gtk::Widget>, id: &str) {
    let (x, y) = point(window, widget);
    x11(&["mousemove", "--window", id, &x, &y, "click", "1"]);
}

fn activate(window: &adw::ApplicationWindow, action: &str) {
    gtk::prelude::WidgetExt::activate_action(window, &format!("win.{action}"), None).unwrap();
}

fn input_sample(args: &[&str], mut acknowledged: impl FnMut() -> bool) -> f64 {
    struct InputChild(Child);
    impl Drop for InputChild {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    assert!(!acknowledged(), "sample must begin before state change");
    let start = Instant::now();
    // Includes process dispatch overhead. A successful child exit is not the ack.
    let mut child = InputChild(Command::new("xdotool").args(args).spawn().unwrap());
    let deadline = start + Duration::from_secs(3);
    let mut ack = None;
    let mut exit = None;
    loop {
        if ack.is_none() && acknowledged() {
            ack = Some(start.elapsed().as_secs_f64() * 1000.);
        }
        if exit.is_none() {
            exit = child.0.try_wait().unwrap();
        }
        if ack.is_some() && exit.is_some() {
            break;
        }
        if Instant::now() >= deadline {
            panic!("native input {args:?}: no state acknowledgement or command retirement");
        }
        pump();
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(exit.unwrap().success(), "native dispatch failed");
    ack.unwrap()
}

fn scroll_settled(adjustment: &gtk::Adjustment) {
    let mut last = adjustment.value();
    let mut stable_since = Instant::now();
    until(
        "previous scroll animation settles outside sample",
        WAIT,
        || {
            let value = adjustment.value();
            if (value - last).abs() > 0.01 {
                last = value;
                stable_since = Instant::now();
            }
            stable_since.elapsed() >= Duration::from_millis(100)
        },
    );
}

fn type_filter(
    window: &adw::ApplicationWindow,
    grid: &gtk::GridView,
    id: &str,
    text: &str,
    count: u32,
    evidence: &mut Evidence,
) {
    // Browser source identifies this entry by its placeholder. Hidden editor or
    // popover entries must not silently become the keyboard target.
    let searches: Vec<_> = descendants(window.upcast_ref())
        .into_iter()
        .filter_map(|w| w.downcast::<gtk::SearchEntry>().ok())
        .filter(|s| {
            s.is_mapped()
                && s.is_visible()
                && s.widget_name() == "browser-search"
                && s.placeholder_text().as_deref() == Some("Search")
        })
        .collect();
    evidence.phase(
        "filter_before_input",
        json!({
            "intended_text": text, "expected_count": count,
            "matching_entry_count": searches.len(), "ui": ui_state(window),
        }),
    );
    assert_eq!(searches.len(), 1, "unique visible native filename filter");
    let search = &searches[0];
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        focus(window, search, id);
        x11(&[
            "key",
            "--clearmodifiers",
            "--delay",
            "0",
            "ctrl+a",
            "BackSpace",
        ]);
        if !text.is_empty() {
            x11(&["type", "--clearmodifiers", "--delay", "0", "--", text]);
        }
        until("filtered model", WAIT, || {
            let names = tile_names(grid);
            search.text() == text
                && entry_count(grid) == count
                && !names.is_empty()
                && names.iter().all(|name| name.contains(text))
        });
    }));
    evidence.phase(
        if outcome.is_ok() {
            "filter_after_input"
        } else {
            "filter_failure"
        },
        json!({"intended_text": text, "actual_text": search.text().to_string(),
               "expected_count": count, "ui": ui_state(window)}),
    );
    if let Err(panic) = outcome {
        resume_unwind(panic);
    }
}

fn image_ready(
    window: &adw::ApplicationWindow,
    previous_texture: Option<&gtk::gdk::Texture>,
    started: Instant,
) -> (Canvas, f64, f64) {
    let canvas = named(window, "editor-canvas").downcast::<Canvas>().unwrap();
    let status = named(window, "document-status")
        .downcast::<gtk::Label>()
        .unwrap();
    until("authoritative Canvas first frame", WAIT, || {
        canvas.is_mapped()
            && canvas.texture().is_some()
            && canvas.texture().as_ref() != previous_texture
            && canvas.published_stamp() > 0
            && !status.text().contains("Loading")
    });
    let first_frame_ms = started.elapsed().as_secs_f64() * 1000.;
    activate(window, "actual");
    until("usable Actual view action", WAIT, || {
        let view = canvas.inspection_view();
        !view.fit && view.zoom == 1.
    });
    let usable_view_ms = started.elapsed().as_secs_f64() * 1000. - first_frame_ms;
    (canvas, first_frame_ms, usable_view_ms)
}

fn exercise_comparison(
    app: &adw::Application,
    window: &adw::ApplicationWindow,
    grid: &gtk::GridView,
    id: &str,
    folder: &Path,
    evidence: &mut Evidence,
) {
    let a = named(window, "comparison-a").downcast::<Canvas>().unwrap();
    let b = named(window, "comparison-b").downcast::<Canvas>().unwrap();
    let facts = ["comparison-pane-1-facts", "comparison-pane-2-facts"]
        .map(|name| named(window, name).downcast::<gtk::Label>().unwrap());
    let canvas = named(window, "editor-canvas").downcast::<Canvas>().unwrap();
    let progress = named(window, "photo-opening-progress");
    let old_texture = canvas.texture();
    let opening_started = Instant::now();
    let mut progress_seen = false;
    app.open(&[gio::File::for_path(folder.join("a.png"))], "");
    assert!(
        grid.is_mapped(),
        "Browse remains visible while the photo opens"
    );
    assert!(!progress.is_mapped(), "loading feedback is delayed");
    until(
        "direct-opened photo and its indexed parent folder",
        WAIT,
        || {
            if canvas.texture() == old_texture {
                assert!(
                    grid.is_mapped(),
                    "Browse remains until a new frame is ready"
                );
                progress_seen |= progress.is_mapped();
            }
            canvas.is_mapped()
                && canvas.texture().is_some()
                && canvas.texture() != old_texture
                && window.lookup_action("next-image").unwrap().is_enabled()
        },
    );
    let browse_open_ms = opening_started.elapsed().as_secs_f64() * 1000.;
    if browse_open_ms > 340.0 {
        assert!(progress_seen, "slow photo opening shows loading feedback");
    }
    assert!(
        !progress.is_mapped(),
        "loading feedback clears on publication"
    );
    let ready = canvas.texture().unwrap();
    let preview = named(window, "browser-preview-name")
        .downcast::<gtk::Label>()
        .unwrap();
    let mut switches = Vec::new();
    for (key, expected) in [("Right", "b.tiff"), ("Left", "a.png")] {
        let previous = canvas.texture().unwrap();
        let started = Instant::now();
        let mut progress_seen = false;
        x11(&["key", "--clearmodifiers", "--delay", "0", key]);
        until("Viewer arrow selects and opens its neighbour", WAIT, || {
            assert!(
                canvas.is_mapped(),
                "the Viewer stays mapped during navigation"
            );
            assert!(
                canvas.texture().is_some(),
                "the Viewer retains a photograph"
            );
            progress_seen |= progress.is_mapped();
            canvas.texture().is_some_and(|texture| texture != previous)
                && preview.text() == expected
        });
        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.;
        if elapsed_ms < 240.0 {
            assert!(
                !progress_seen,
                "a quick image switch skips the progress bar"
            );
        }
        assert!(!progress.is_mapped());
        switches.push(
            json!({"key": key, "target": expected, "elapsed_ms": elapsed_ms,
                             "progress_seen": progress_seen}),
        );
    }
    assert_eq!(
        canvas.texture().as_ref(),
        Some(&ready),
        "return to the original photograph"
    );
    let started = Instant::now();
    x11(&[
        "key",
        "--clearmodifiers",
        "--delay",
        "0",
        "Right",
        "Left",
        "Right",
    ]);
    until(
        "rapid arrows settle on the last requested image",
        WAIT,
        || {
            assert!(canvas.is_mapped() && canvas.texture().is_some());
            canvas.texture().as_ref() != Some(&ready) && preview.text() == "b.tiff"
        },
    );
    let rapid_ms = started.elapsed().as_secs_f64() * 1000.;
    x11(&["key", "--clearmodifiers", "--delay", "0", "Left"]);
    until(
        "return to the retained first photo before warmup",
        WAIT,
        || canvas.texture().as_ref() == Some(&ready) && preview.text() == "a.png",
    );
    observe_for(Duration::from_millis(1500), || {
        assert!(canvas.texture().as_ref() == Some(&ready) && !progress.is_mapped());
    });
    let started = Instant::now();
    let mut warm_progress_seen = false;
    x11(&["key", "--clearmodifiers", "--delay", "0", "Right"]);
    until("Viewer opens the ready neighbour after idle", WAIT, || {
        assert!(canvas.is_mapped() && canvas.texture().is_some());
        warm_progress_seen |= progress.is_mapped();
        canvas.texture().as_ref() != Some(&ready) && preview.text() == "b.tiff"
    });
    let warm_ms = started.elapsed().as_secs_f64() * 1000.;
    assert!(
        !warm_progress_seen,
        "the warmed switch stays below the loading bar delay"
    );
    evidence.phase(
        "photo_open_transition",
        json!({"browse_open_ms": browse_open_ms, "browse_progress_seen": progress_seen,
               "switches": switches, "rapid_right_left_right_ms": rapid_ms,
               "warm_switch_ms": warm_ms, "warm_progress_seen": warm_progress_seen}),
    );
    activate(window, "browser");
    until("comparison source folder restored", WAIT, || {
        grid.is_mapped() && tile_names(grid) == ["a.png", "b.tiff"]
    });
    focus(window, grid, id);
    x11(&[
        "key",
        "--clearmodifiers",
        "--delay",
        "0",
        "Home",
        "shift+Right",
    ]);
    until("compare action ready for two selected files", WAIT, || {
        grid.model().unwrap().selection().size() == 2
            && window
                .lookup_action("compare-selected")
                .unwrap()
                .is_enabled()
    });
    let started = Instant::now();
    x11(&["key", "--clearmodifiers", "--delay", "0", "p"]);
    let mut first_ms = [None; 2];
    until(
        "both comparison panes settle at their opening zoom",
        WAIT,
        || {
            [&a, &b]
                .into_iter()
                .zip(&facts)
                .enumerate()
                .filter(|(i, (pane, facts))| {
                    if !pane.is_mapped() || pane.texture().is_none() || pane.published_stamp() == 0
                    {
                        return false;
                    }
                    first_ms[*i].get_or_insert_with(|| started.elapsed().as_secs_f64() * 1000.);
                    facts
                        .text()
                        .split_once(" · ")
                        .is_some_and(|(zoom, dimensions)| {
                            zoom == "100%"
                                && dimensions.contains(" × ")
                                && !dimensions.contains(" · ")
                        })
                })
                .count()
                == 2
        },
    );
    evidence.phase(
        "comparison_open",
        json!({
            "method": "Physical P key to each mapped Canvas texture and both panes settled",
            "first_texture_ms": first_ms,
            "both_settled_ms": started.elapsed().as_secs_f64() * 1000.,
            "facts": facts.each_ref().map(|label| label.text().to_string()),
            "arrows": "Direct file open, Right to TIFF, Left back to PNG",
        }),
    );
    focus(window, &a, id);
    let mut zoom_steps = Vec::new();
    for (key, percent) in [("3", "200%"), ("4", "300%"), ("5", "400%"), ("2", "100%")] {
        let prior = [&a, &b].map(Canvas::texture);
        let started = Instant::now();
        x11(&["key", "--clearmodifiers", "--delay", "0", key]);
        until(
            "linked physical zoom keys settle both Comparison panes",
            WAIT,
            || {
                [&a, &b].into_iter().zip(&facts).all(|(canvas, facts)| {
                    let text = facts.text();
                    assert!(canvas.is_mapped() && canvas.texture().is_some());
                    text.split_once(" · ").is_some_and(|(zoom, dimensions)| {
                        zoom == percent && dimensions.contains(" × ") && !dimensions.contains(" · ")
                    })
                })
            },
        );
        let new_textures = [&a, &b]
            .into_iter()
            .zip(prior)
            .filter(|(pane, before)| pane.texture() != *before)
            .count();
        assert_eq!(
            new_textures, 0,
            "linked centered zoom reuses the 100% textures"
        );
        zoom_steps.push(json!({
            "key": key, "percent": percent, "settled_ms": started.elapsed().as_secs_f64() * 1000.,
            "new_textures": new_textures,
        }));
    }
    evidence.phase("comparison_zoom_steps", json!(zoom_steps));
}

fn exercise(
    app: &adw::Application,
    window: &adw::ApplicationWindow,
    data: &OwnedData,
    evidence: &mut Evidence,
    folder_started: Instant,
) {
    until("native window", WAIT, || window.is_mapped());
    let grid = named(window, "browser-grid")
        .downcast::<gtk::GridView>()
        .unwrap();
    let selection = grid.model().unwrap();
    let preview = named(window, "browser-preview-name")
        .downcast::<gtk::Label>()
        .unwrap();
    let current_previews = || previews(&grid, preview.text().as_str());
    until("first 1000-entry filename model", WAIT, || {
        grid.is_mapped()
            && entry_count(&grid) == 1000
            && descendants(grid.upcast_ref()).iter().any(|w| {
                w.is_mapped()
                    && w.downcast_ref::<gtk::Label>()
                        .is_some_and(|l| l.text() == "image-0000.jpg")
            })
    });
    assert!(
        current_previews()["placeholders"].as_u64().unwrap() > 0,
        "filename model is usable with initial placeholders"
    );
    evidence.phase(
        "folder_model_ready",
        json!({
            "ms_from_application_open": folder_started.elapsed().as_secs_f64() * 1000.,
            "entries": entry_count(&grid), "previews": current_previews(),
        }),
    );
    let id = owned_window(window);
    focus(window, &grid, &id);
    evidence.phase("native_focus", json!({
        "pid": std::process::id(), "title": window.title().map(|s| s.to_string()),
        "owned_x11_window": id, "x11_focus": x11(&["getwindowfocus"]),
        "gtk_focus": gtk::prelude::GtkWindowExt::focus(window).map(|w| w.widget_name().to_string()),
        "window_active": window.is_active(),
    }));
    x11(&["key", "--clearmodifiers", "--delay", "0", "Home"]);
    until("native Home selection", WAIT, || {
        selection.selection().size() == 1
    });
    let selected_preview = named(window, "browser-selected-preview");
    x11(&["key", "--clearmodifiers", "F6"]);
    until("native F6 focuses the selected preview", WAIT, || {
        selected_preview.has_focus()
    });
    x11(&["key", "--clearmodifiers", "shift+F6"]);
    until("native Shift+F6 returns to the files", WAIT, || {
        gtk::prelude::GtkWindowExt::focus(window).is_some_and(|focus| {
            &focus == grid.upcast_ref::<gtk::Widget>() || focus.is_ancestor(&grid)
        })
    });

    let scroll = grid
        .ancestor(gtk::ScrolledWindow::static_type())
        .unwrap()
        .downcast::<gtk::ScrolledWindow>()
        .unwrap();
    let adjustment = scroll.vadjustment();
    let mut samples = Vec::new();
    let mut processing_seen = false;
    let mut loading_seen = false;
    let mut previous_textures = current_previews()["textures"].as_u64().unwrap();
    for i in 0..32 {
        // Allow real idle work periodically. This wait is OUTSIDE the sample.
        if i % 4 == 0 {
            observe_for(Duration::from_millis(320), || {
                let state = current_previews();
                let count = state["textures"].as_u64().unwrap();
                processing_seen |= count > previous_textures;
                loading_seen |= state["loading_markers"].as_u64().unwrap() > 0;
                previous_textures = count;
            });
        }
        assert!(window.is_active());
        if i >= 24 {
            // Otherwise an earlier wheel/Home animation could falsely acknowledge
            // this dispatch before its own X11 event has been processed.
            scroll_settled(&adjustment);
        }
        let before_selection = selection.selection().minimum();
        let before_scroll = adjustment.value();
        let preview_before = current_previews();
        let (kind, elapsed) = if i < 24 {
            let key = if i % 2 == 0 { "Right" } else { "Left" };
            (
                "selection",
                input_sample(&["key", "--clearmodifiers", "--delay", "0", key], || {
                    selection.selection().minimum() != before_selection
                }),
            )
        } else {
            let (x, y) = point(window, &scroll);
            x11(&["mousemove", "--window", &id, &x, &y]);
            (
                "viewport",
                input_sample(&["click", "--delay", "0", "5"], || {
                    (adjustment.value() - before_scroll).abs() > 0.5
                }),
            )
        };
        samples.push(json!({
            "index": i, "kind": kind, "ack_ms": elapsed,
            "selection_before": before_selection, "selection_after": selection.selection().minimum(),
            "viewport_before": before_scroll, "viewport_after": adjustment.value(),
            "previews_before_dispatch": preview_before,
        }));
        evidence.data["input_samples"] = json!(samples);
        evidence.save();
    }
    let mut times: Vec<f64> = samples
        .iter()
        .map(|s| s["ack_ms"].as_f64().unwrap())
        .collect();
    times.sort_by(f64::total_cmp);
    let median = (times[15] + times[16]) / 2.;
    let p95 = times[(times.len() * 95).div_ceil(100) - 1];
    let maximum = *times.last().unwrap();
    evidence.phase("input_acknowledgement", json!({
        "valid_samples": times.len(), "median_ms": median, "p95_ms": p95, "max_ms": maximum,
        "method": "Instant before xdotool spawn to observed actual GtkSelectionModel/vertical-adjustment change; command retirement checked separately; no settle in samples",
        "real_texture_publication_observed": processing_seen,
        "loading_marker_observed": loading_seen,
        "decoder_overlap": if loading_seen { "UI pending marker observed; exact decoder overlap remains uninstrumented" }
            else { "inconclusive: no native active-work marker observed; real publication observations retained" },
    }));
    assert!(times.len() >= 20, "T042 minimum valid native samples");
    // Approved AC-10 controlled-run budgets, independent of preview throughput.
    assert!(
        p95 < 100.,
        "product responsiveness: native input p95={p95}ms"
    );
    assert!(
        maximum <= 250.,
        "product responsiveness: native input max={maximum}ms"
    );

    focus(window, &grid, &id);
    // Open a cold far-end medium JPEG (or its recorded baseline fallback).
    x11(&["key", "--clearmodifiers", "--delay", "0", "End", "Left"]);
    until("selected cold image", WAIT, || {
        selection.selection().size() == 1 && preview.text() == "image-0998.jpg"
    });
    let retained = preview.text();
    let is_cold_tile =
        |tile: &Value| tile["tooltip"].as_str().and_then(tile_filename) == Some(retained.as_str());
    until("cold selected tile is mapped", WAIT, || {
        current_previews()["tiles"]
            .as_array()
            .unwrap()
            .iter()
            .any(is_cold_tile)
    });
    let preview_before_open = current_previews();
    // Preserve the original full mapped-grid completion assertion independently
    // of the corrected viewport-only diagnostic counts.
    let mapped_textures = descendants(grid.upcast_ref())
        .iter()
        .filter(|w| w.has_css_class("browser-tile") && w.is_mapped())
        .filter(|tile| {
            descendants(tile).iter().any(|w| {
                w.downcast_ref::<gtk::Picture>()
                    .is_some_and(|p| p.paintable().is_some())
            })
        })
        .count();
    assert!(
        preview_before_open["tiles"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tile| is_cold_tile(tile) && tile["texture"] == false),
        "selected image opens from an actual native placeholder"
    );
    assert!(
        mapped_textures < 999,
        "open precedes full-grid preview completion"
    );
    let started = Instant::now();
    x11(&["key", "--clearmodifiers", "--delay", "0", "Return"]);
    let (canvas, first_image_ms, usable_view_ms) = image_ready(window, None, started);
    evidence.phase("selected_image", json!({
        "ms_to_authoritative_first_frame": first_image_ms,
        "ms_from_frame_to_usable_view_action": usable_view_ms, "selection": retained.as_str(),
        "texture_dimensions": [canvas.texture().unwrap().width(), canvas.texture().unwrap().height()],
        "stamp": canvas.published_stamp(), "previews_before_open": preview_before_open,
        "mapped_textures_before_open": mapped_textures,
    }));
    activate(window, "browser");
    until("retained Browser", WAIT, || {
        grid.is_mapped() && entry_count(&grid) == 1000 && preview.text() == retained
    });

    type_filter(window, &grid, &id, "image-09", 99, evidence);
    let options = descendants(window.upcast_ref())
        .into_iter()
        .filter_map(|w| w.downcast::<gtk::MenuButton>().ok())
        .find(|b| b.label().as_deref() == Some("Sort By"))
        .unwrap();
    click(window, &options, &id);
    let popover = options.popover().unwrap();
    until("sort menu", WAIT, || popover.is_mapped());
    let sort_list = descendants(popover.upcast_ref())
        .into_iter()
        .find_map(|widget| widget.downcast::<gtk::ListView>().ok())
        .unwrap();
    let sort = sort_list
        .model()
        .and_downcast::<gtk::SingleSelection>()
        .unwrap();
    x11(&[
        "key",
        "--clearmodifiers",
        "--delay",
        "0",
        "Home",
        "Down",
        "Down",
        "Return",
    ]);
    until("Type sort chosen", WAIT, || {
        sort.selected() == 2 && !popover.is_mapped()
    });
    until("Type sort published", WAIT, || {
        let kinds: Vec<_> = tile_names(&grid)
            .iter()
            .map(|s| s.rsplit('.').next().unwrap().to_owned())
            .collect();
        kinds.len() == 99 && kinds.windows(2).all(|p| p[0] <= p[1])
    });
    evidence.phase(
        "filter_sort_retention",
        json!({
            "filter": "image-09", "sort": "Type ascending", "names": tile_names(&grid),
            "selected": preview.text().as_str(), "retained_before_filter": retained.as_str(),
        }),
    );
    assert_eq!(preview.text(), retained, "filter/sort retain selected path");
    popover.popdown();

    type_filter(window, &grid, &id, "unsupported-0999", 1, evidence);
    focus(window, &grid, &id);
    x11(&["key", "--clearmodifiers", "--delay", "0", "Home"]);
    until("unsupported entry selectable", WAIT, || {
        selection.selection().size() == 1 && preview.text() == "unsupported-0999.exr"
    });
    let reason = named(window, "browser-preview-facts")
        .downcast::<gtk::Label>()
        .unwrap();
    until("unsupported-preview placeholder", WAIT, || {
        reason.text().contains("Preview unavailable")
    });
    let error_changes = Rc::new(Cell::new(0));
    reason.connect_label_notify({
        let count = error_changes.clone();
        move |_| count.set(count.get() + 1)
    });
    let unsupported_before = current_previews();
    observe_for(Duration::from_millis(1000), || {
        assert_eq!(tile_names(&grid), ["unsupported-0999.exr"]);
        assert_eq!(preview.text(), "unsupported-0999.exr");
        assert!(reason.text().contains("Preview unavailable"));
        assert!(!app.windows().iter().any(|w| w.is_modal() && w.is_mapped()));
    });
    assert_eq!(
        error_changes.get(),
        0,
        "no repeated native unsupported-preview error notifications during idle"
    );
    let old_texture = canvas.texture().unwrap();
    let started = Instant::now();
    x11(&["key", "--clearmodifiers", "--delay", "0", "Return"]);
    let (unsupported_canvas, unsupported_first_ms, unsupported_view_ms) =
        image_ready(window, Some(&old_texture), started);
    evidence.phase("unsupported_preview", json!({
        "source": "fixtures/images/signed-float.exr", "selectable": true,
        "editor_texture_ready": unsupported_canvas.texture().is_some(),
        "ms_to_authoritative_first_frame": unsupported_first_ms,
        "ms_from_frame_to_usable_view_action": unsupported_view_ms,
        "quiet_observation_ms": 1000, "error_label_notifications": error_changes.get(),
        "previews_before_open": unsupported_before,
        "limitation": "Visible error label/modal quietness, not a private decoder retry counter or full stderr audit",
    }));
    activate(window, "browser");
    until("Browser after unsupported import", WAIT, || {
        grid.is_mapped()
    });

    // Real application open entrypoints in rapid succession, with no waits/setters.
    for folder in [&data.browse, &data.obsolete, &data.latest] {
        app.open(&[gio::File::for_path(folder)], "");
    }
    let location = named(window, "browser-location")
        .downcast::<gtk::Entry>()
        .unwrap();
    until("latest folder wins", WAIT, || {
        entry_count(&grid) == 3
            && tile_names(&grid) == ["latest-00.png", "latest-01.png", "latest-02.png"]
            && location.text() == data.latest.to_str().unwrap()
    });
    focus(window, &grid, &id);
    x11(&["key", "--clearmodifiers", "--delay", "0", "Home"]);
    until("latest selection", WAIT, || {
        preview.text() == "latest-00.png"
    });
    observe_for(Duration::from_millis(1000), || {
        assert_eq!(
            tile_names(&grid),
            ["latest-00.png", "latest-01.png", "latest-02.png"],
            "stale completion replaced latest model"
        );
        assert_eq!(
            preview.text(),
            "latest-00.png",
            "stale completion replaced latest selection"
        );
        assert_eq!(location.text(), data.latest.to_str().unwrap());
    });
    evidence.phase(
        "latest_folder",
        json!({
            "location": location.text().to_string(), "names": tile_names(&grid),
            "selection": preview.text().as_str(),
            "stable_observation_ms": 1000, "previews": current_previews(),
        }),
    );

    exercise_comparison(app, window, &grid, &id, &data.compare, evidence);
    activate(window, "browser");
    until(
        "leave Comparison before opening the next folder",
        WAIT,
        || grid.is_mapped(),
    );
    let progress = named(window, "photo-opening-progress");
    let canvas = named(window, "editor-canvas").downcast::<Canvas>().unwrap();
    let previous = canvas.texture();
    let missing = data.compare.join("retry-photo.png");
    let retry = window.lookup_action("retry").unwrap();
    assert!(!retry.is_enabled());
    app.open(&[gio::File::for_path(&missing)], "");
    until(
        "missing photo stays in Browse and enables Retry",
        WAIT,
        || {
            assert!(grid.is_mapped());
            assert_eq!(canvas.texture(), previous);
            retry.is_enabled()
        },
    );
    assert!(!progress.is_mapped());
    fs::hard_link(data.compare.join("a.png"), &missing).unwrap();
    let retry_started = Instant::now();
    activate(window, "retry");
    assert!(
        grid.is_mapped(),
        "Retry waits for the photo before showing Viewer"
    );
    until("Retry reveals the newly available photo", WAIT, || {
        canvas.is_mapped() && canvas.texture().is_some() && canvas.texture() != previous
    });
    assert!(!progress.is_mapped() && !retry.is_enabled());
    evidence.phase("photo_open_retry", json!({
        "failed_open_kept_browse": true, "retry_first_frame_ms": retry_started.elapsed().as_secs_f64() * 1000.
    }));
    if std::env::var_os("VISUALYSIUM_COMPARE_INPUTS").is_some() {
        fs::hard_link(
            data.compare.join("b.tiff"),
            data.latest.join("preempt-b.tiff"),
        )
        .unwrap();
        let previous = canvas.texture();
        app.open(
            &[gio::File::for_path(data.latest.join("latest-02.png"))],
            "",
        );
        until(
            "small Viewer photo with a large next neighbour",
            WAIT,
            || {
                canvas.is_mapped()
                    && canvas.texture() != previous
                    && window.lookup_action("next-image").unwrap().is_enabled()
            },
        );
        let previous = canvas.texture().unwrap();
        observe_for(Duration::from_millis(320), || {
            assert_eq!(canvas.texture().as_ref(), Some(&previous));
        });
        let started = Instant::now();
        eprintln!("open_probe preempt_warm_fit foreground_request");
        app.open(
            &[gio::File::for_path(data.latest.join("latest-00.png"))],
            "",
        );
        let mut progress_seen = false;
        until(
            "foreground open replaces the photo during speculative decoding",
            WAIT,
            || {
                assert!(canvas.is_mapped() && canvas.texture().is_some());
                progress_seen |= progress.is_mapped();
                canvas.texture().as_ref() != Some(&previous)
            },
        );
        evidence.phase(
            "photo_open_preempt_warm_fit",
            json!({
                "foreground_first_frame_ms": started.elapsed().as_secs_f64() * 1000.,
                "progress_seen": progress_seen,
            }),
        );
    }
    if let Some(fixtures) = std::env::var_os("VISUALYSIUM_COMPARE_INPUTS")
        .map(PathBuf::from)
        .filter(|fixtures| fixtures.join("photo.jpg").is_file())
    {
        sort.set_selected(0);
        let root = data.root.join("navigation");
        fs::create_dir(&root).unwrap();
        let names = ["0.jpg", "1.tiff", "2.png", "3.jpg", "4.tiff", "5.png"];
        for name in names {
            let extension = Path::new(name).extension().unwrap().to_str().unwrap();
            fs::hard_link(fixtures.join(format!("photo.{extension}")), root.join(name)).unwrap();
        }
        let previous = canvas.texture();
        app.open(&[gio::File::for_path(root.join(names[0]))], "");
        until(
            "first photo of the six-photo navigation folder",
            WAIT,
            || {
                canvas.is_mapped()
                    && canvas.texture().is_some()
                    && canvas.texture() != previous
                    && location.text() == root.to_str().unwrap()
                    && window.lookup_action("next-image").unwrap().is_enabled()
            },
        );
        focus(window, &canvas, &id);
        let title = descendants(window.upcast_ref())
            .into_iter()
            .find_map(|widget| widget.downcast::<adw::WindowTitle>().ok())
            .expect("Viewer window title");
        let mut samples = Vec::new();
        let steps = [
            (&["Right"][..], 1, 420),
            (&["Right"][..], 2, 420),
            (&["Right"][..], 3, 420),
            (&["Right"][..], 4, 420),
            (&["Left"][..], 3, 30),
            (&["Right", "Right", "Left", "Right"][..], 5, 30),
        ];
        for (keys, index, pause_ms) in steps {
            let previous = canvas.texture().unwrap();
            observe_for(Duration::from_millis(pause_ms), || {
                assert_eq!(canvas.texture().as_ref(), Some(&previous));
            });
            let mut command = vec!["key", "--clearmodifiers", "--delay", "0"];
            command.extend(keys);
            let started = Instant::now();
            eprintln!("open_probe folder_navigation target={}", names[index]);
            x11(&command);
            let mut progress_seen = false;
            until(
                &format!("folder navigation publishes {}", names[index]),
                WAIT,
                || {
                    assert!(canvas.is_mapped() && canvas.texture().is_some());
                    progress_seen |= progress.is_mapped();
                    title.title() == names[index] && canvas.texture().as_ref() != Some(&previous)
                },
            );
            samples.push(json!({
                "keys": keys, "target": names[index], "pause_ms": pause_ms,
                "settled_ms": started.elapsed().as_secs_f64() * 1000.,
                "progress_seen": progress_seen,
            }));
        }
        evidence.phase("six_photo_navigation", json!(samples));

        assert!(Command::new("xset")
            .args(["r", "rate", "160", "32"])
            .status()
            .expect("private-session xset")
            .success());
        let mut holds = Vec::new();
        for key in ["Left", "Right"] {
            let mut shown = canvas.texture();
            let mut frames = Vec::new();
            let started = Instant::now();
            x11(&["keydown", key]);
            observe_for(Duration::from_millis(1800), || {
                let current = canvas.texture();
                assert!(canvas.is_mapped() && current.is_some());
                if current != shown {
                    shown = current;
                    frames.push(started.elapsed().as_millis());
                }
            });
            x11(&["keyup", key]);
            let mut frames_after_release = 0;
            observe_for(Duration::from_millis(700), || {
                let current = canvas.texture();
                if current != shown {
                    shown = current;
                    frames_after_release += 1;
                }
            });
            assert!(
                frames.len() >= 3,
                "{key} only published at {frames:?} ms during the hold"
            );
            assert!(
                frames_after_release <= 1,
                "{key} kept navigating after release"
            );
            holds.push(json!({
                "key": key, "frame_ms": frames, "frames_after_release": frames_after_release,
            }));
        }
        evidence.phase("held_arrow_navigation", json!(holds));
    }
    activate(window, "browser");
    app.open(&[gio::File::for_path(&data.close)], "");
    until("fresh close-work folder", WAIT, || {
        let current_names = tile_names(&grid);
        entry_count(&grid) == 1000
            && location.text() == data.close.to_str().unwrap()
            && !current_names.is_empty()
            && current_names
                .iter()
                .all(|name| name.starts_with("close-") || name == "unsupported-0999.exr")
    });
    let mut close_processing = false;
    let mut close_loading = false;
    let initial = current_previews()["textures"].as_u64().unwrap();
    let end = Instant::now() + Duration::from_millis(600);
    until("bounded preview observation before close", WAIT, || {
        let state = current_previews();
        close_loading |= state["loading_markers"].as_u64().unwrap() > 0;
        close_processing |= state["textures"].as_u64().unwrap() > initial;
        close_loading || close_processing || Instant::now() >= end
    });
    evidence.phase("before_close", json!({
        "previews": current_previews(), "real_publication_observed": close_processing,
        "loading_marker_observed": close_loading,
        "pending_decoder_proof": if close_loading { "UI pending marker only; exact decoder state uninstrumented" }
            else { "inconclusive; no active native preview marker at close" },
    }));
}

#[test]
fn native_browse_input_open_stale_and_close() {
    assert_eq!(
        std::env::var("VISUALYSIUM_PRIVATE_DISPLAY").as_deref(),
        Ok("1")
    );
    assert_eq!(std::env::var("GDK_BACKEND").as_deref(), Ok("x11"));
    let scale: i32 = std::env::var("GDK_SCALE").unwrap().parse().unwrap();
    assert!(matches!(scale, 1 | 2));
    assert_eq!(std::env::var("GSK_RENDERER").as_deref(), Ok("cairo"));
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let unique = format!(
        "{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let evidence_dir = repo
        .join("tests/acceptance/T042-evidence/att002")
        .join(format!("native-{unique}"));
    fs::create_dir(&evidence_dir).expect("T042 evidence parent exists");
    let mut evidence = Evidence {
        path: evidence_dir.join("observations.json"),
        data: json!({
            "version": 1, "task": "T042", "attempt": "att-002",
            "status": "running", "phases": {}, "resources": {}, "input_samples": [],
            "session": {"private": true, "backend": "X11", "scale": scale,
                        "scheduling": "inherited; no affinity or priority changes"},
            "limitations": [
                "Real background processing; no blocked-decoder backdoor. Native overlap may be inconclusive.",
                "RSS/HWM are whole-process samples, not preview CPU/scratch/display accounting.",
                "No full Integration, dirty-document journey, broad RAW/GPU/100MP or diverse-corpus claim."
            ]
        }),
    };
    let mut source_hashes = serde_json::Map::new();
    for path in [
        "crates/visualysium-desktop/src/worker.rs",
        "crates/visualysium-desktop/src/browser_worker.rs",
        "crates/visualysium-desktop/src/thumbnail_worker.rs",
        "crates/visualysium-desktop/src/canvas.rs",
        "crates/visualysium-desktop/src/browser.rs",
        "crates/visualysium-desktop/src/workspace.rs",
        "crates/visualysium-desktop/src/workspace/browser.rs",
        "crates/visualysium-desktop/src/workspace/comparison.rs",
        "crates/visualysium-desktop/tests/loading_smoke.rs",
        "crates/visualysium-desktop/tests/browser_smoke.rs",
        "tests/acceptance/tests/native_bridge.rs",
        "tests/acceptance/tests/browser_responsiveness.rs",
        "tests/acceptance/Cargo.toml",
        "tests/acceptance/Cargo.lock",
    ] {
        source_hashes.insert(path.into(), json!(sha(&repo.join(path))));
    }
    let executable = std::env::current_exe().unwrap();
    evidence.data["sources_sha256"] = json!(source_hashes);
    evidence.data["executable"] = json!({"path": executable, "sha256": sha(&executable)});
    evidence.phase("before_fixtures", json!({}));
    let data = OwnedData::create(
        std::env::temp_dir().join(format!("vlys-t042-{unique}")),
        &repo,
        &mut evidence,
    );
    adw::init().expect("Lead-owned private GTK session");
    let app = visualysium_desktop::application();
    app.register(None::<&gio::Cancellable>).unwrap();
    assert!(!app.is_remote(), "must own this application registration");
    let started = Instant::now();
    app.open(&[gio::File::for_path(&data.browse)], "");
    let window = app
        .windows()
        .into_iter()
        .find_map(|w| w.downcast::<adw::ApplicationWindow>().ok())
        .unwrap();
    assert_eq!(window.scale_factor(), scale);
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        exercise(&app, &window, &data, &mut evidence, started)
    }));
    evidence.data["exercise_status"] = json!(if outcome.is_ok() {
        "passed"
    } else {
        "failed; classify from panic and retained observations"
    });
    if let Err(panic) = &outcome {
        evidence.data["exercise_panic"] = json!(panic
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| panic.downcast_ref::<&str>().copied())
            .unwrap_or("non-string panic"));
    }
    evidence.phase("after_exercise_before_cleanup", ui_state(&window));
    let weak = window.downgrade();
    let closed = Instant::now();
    let close_outcome = catch_unwind(AssertUnwindSafe(|| {
        let mut discarded = 0;
        let mut retiring_dialog: Option<adw::MessageDialog> = None;
        window.close();
        until("native window close", WAIT, || {
            if let Some(dialog) = retiring_dialog.as_ref() {
                if dialog.is_mapped() || dialog.is_visible() {
                    return false;
                }
                retiring_dialog = None;
            }
            let dialog = gtk::Window::list_toplevels()
                .into_iter()
                .filter_map(|w| w.downcast::<adw::MessageDialog>().ok())
                .find(|d| d.is_mapped() && d.transient_for().as_ref() == Some(window.upcast_ref()));
            if let Some(dialog) = dialog {
                assert!(discarded < 2, "at most two owned unsaved-import prompts");
                assert!(
                    matches!(
                        dialog.heading().as_deref(),
                        Some("Save changes to “image-0998.jpg”?")
                            | Some("Save changes to “unsupported-0999.exr”?")
                    ),
                    "only discard the two test-owned imported documents"
                );
                assert_eq!(
                    dialog.body().as_str(),
                    "Save the complete native project, discard this document, or return to editing."
                );
                let label = dialog.response_label("discard");
                assert_eq!(label.as_str(), "Discard");
                let button = descendants(dialog.upcast_ref())
                    .into_iter()
                    .filter_map(|w| w.downcast::<gtk::Button>().ok())
                    .find(|b| b.is_mapped() && b.label().as_deref() == Some(label.as_str()))
                    .expect("mapped owned save-changes Discard response button");
                assert!(button.is_sensitive(), "Discard response accepts a click");
                // Retire the actual response button's dialog before handling another.
                button.emit_clicked();
                discarded += 1;
                retiring_dialog = Some(dialog);
                return false;
            }
            !window.is_mapped() && app.windows().is_empty()
        });
    }));
    if let Err(panic) = close_outcome {
        evidence.data["status"] = json!("failed native window close; owned fixtures retained");
        evidence.phase("close_failure", ui_state(&window));
        resume_unwind(panic);
    }
    drop(window);
    // The production lifecycle source owns the UI until all three lanes and
    // staged-model retirement finish. Weak-window release observes that boundary.
    let retirement = catch_unwind(AssertUnwindSafe(|| {
        until("native controller/worker retirement", WAIT, || {
            weak.upgrade().is_none()
        })
    }));
    if let Err(panic) = retirement {
        evidence.data["status"] =
            json!("failed native controller/worker retirement; owned fixtures retained");
        evidence.phase(
            "retirement_failure",
            weak.upgrade().map(|w| ui_state(&w)).unwrap_or(Value::Null),
        );
        resume_unwind(panic);
    }
    app.quit();
    evidence.phase(
        "retired",
        json!({
            "close_and_retirement_ms": closed.elapsed().as_secs_f64() * 1000.,
            "weak_window_released": true, "application_windows": app.windows().len(),
        }),
    );
    data.cleanup();
    evidence.data["owned_fixture_cleanup"] = json!("completed after lifecycle retirement");
    evidence.data["status"] = json!(if outcome.is_ok() {
        "passed focused native assertions"
    } else {
        "failed; see panic"
    });
    evidence.save();
    println!("T042 native evidence={}", evidence.path.display());
    if let Err(panic) = outcome {
        resume_unwind(panic);
    }
}
