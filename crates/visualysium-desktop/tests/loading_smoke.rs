//! Narrow native loading smoke. Compile in the worker; Lead runs on its
//! existing owned private display. No timing threshold is a performance claim.
use adw::prelude::*;
use gtk::{gdk, gio, glib};
use std::time::{Duration, Instant};
use visualysium_desktop::canvas::Canvas;

fn descendants(widget: &gtk::Widget) -> Vec<gtk::Widget> {
    let mut widgets = vec![widget.clone()];
    let mut child = widget.first_child();
    while let Some(widget) = child {
        widgets.extend(descendants(&widget));
        child = widget.next_sibling();
    }
    widgets
}
fn named(window: &adw::ApplicationWindow, name: &str) -> gtk::Widget {
    descendants(window.upcast_ref())
        .into_iter()
        .find(|widget| widget.widget_name() == name)
        .unwrap_or_else(|| panic!("missing {name}"))
}
fn until(description: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let context = glib::MainContext::default();
        while context.pending() {
            context.iteration(false);
        }
        if ready() {
            return;
        }
        assert!(Instant::now() < deadline, "{description} timed out");
        std::thread::sleep(Duration::from_millis(5));
    }
}
fn activate(window: &adw::ApplicationWindow, action: &str) {
    gtk::prelude::WidgetExt::activate_action(window, &format!("win.{action}"), None).unwrap();
}

#[test]
fn real_folder_thumbnails_open_first_frame_and_respond_to_input() {
    assert_eq!(
        std::env::var("VISUALYSIUM_PRIVATE_DISPLAY").as_deref(),
        Ok("1"),
        "Run once through the existing owned native_session.py wrapper"
    );
    adw::init().expect("owned private display");
    // Snapshot the same canvas while empty, after dimensions arrive, and
    // after transparent pixels load. Only the last state should show a grid.
    let waiting = Canvas::default();
    let surface = gtk::Window::builder()
        .default_width(160)
        .default_height(160)
        .child(&waiting)
        .build();
    surface.present();
    until("waiting canvas", || {
        waiting.is_mapped() && waiting.width() > 0
    });
    let pixels = || {
        let snapshot = gtk::Snapshot::new();
        // Call snapshot directly to avoid reusing WidgetPaintable's cached frame.
        surface.snapshot_child(&waiting, &snapshot);
        let node = snapshot.to_node().expect("canvas background");
        let texture = surface.renderer().unwrap().render_texture(&node, None);
        let stride = texture.width() as usize * 4;
        let mut bytes = vec![0; stride * texture.height() as usize];
        texture.download(&mut bytes, stride);
        bytes
    };
    let empty = pixels();
    assert!(empty.chunks_exact(4).all(|p| p == &empty[..4]));
    waiting.install_editor(0, None, None, [64, 64], Default::default(), [None; 2]);
    assert_eq!(
        pixels(),
        empty,
        "dimensions alone must not expose checkerboard"
    );
    let transparent =
        visualysium_desktop::canvas::DisplayFrame::new(64, 64, 64 * 4, vec![0; 64 * 64 * 4])
            .unwrap()
            .texture();
    waiting.install_editor(
        1,
        Some(transparent.upcast()),
        None,
        [64, 64],
        Default::default(),
        [None; 2],
    );
    let loaded = pixels();
    let levels = loaded
        .chunks_exact(4)
        .filter(|p| p[0] == p[1] && p[1] == p[2])
        .map(|p| p[0])
        .collect::<std::collections::BTreeSet<_>>();
    assert!(
        levels.len() >= 2,
        "transparent loaded pixels reveal checkerboard"
    );
    waiting.install_editor(0, None, None, [128, 96], Default::default(), [None; 2]);
    assert_eq!(
        pixels(),
        empty,
        "document switch clears loaded checkerboard"
    );
    waiting.clear_image();
    assert_eq!(pixels(), empty);
    surface.close();
    let folder = std::env::temp_dir().join(format!("vlys-t037-smoke-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../visualysium-formats/tests/data/common-raster");
    for i in 0..8 {
        std::fs::copy(
            fixtures.join("baseline.jpg"),
            folder.join(format!("{i:02}.jpg")),
        )
        .unwrap();
    }
    let app = visualysium_desktop::application();
    app.register(None::<&gio::Cancellable>).unwrap();
    app.open(&[gio::File::for_path(&folder)], "");
    let window = app
        .windows()
        .into_iter()
        .find_map(|w| w.downcast::<adw::ApplicationWindow>().ok())
        .unwrap();
    until("window", || window.is_mapped());
    let grid = named(&window, "browser-grid")
        .downcast::<gtk::GridView>()
        .unwrap();
    until("folder model", || {
        grid.model().is_some_and(|m| m.n_items() == 8)
    });
    // Selection and Open must work while optional previews are still absent.
    grid.model().unwrap().select_item(0, true);
    activate(&window, "open-selected");
    let canvas = named(&window, "editor-canvas")
        .downcast::<Canvas>()
        .unwrap();
    until("authoritative selected-image texture", || {
        canvas.is_mapped() && canvas.texture().is_some()
    });
    let status = named(&window, "document-status")
        .downcast::<gtk::Label>()
        .unwrap();
    assert!(!status.text().contains("Loading"));
    assert!(canvas.grab_focus(), "ready canvas responds to focus");
    activate(&window, "actual");
    until("view responds at actual size", || {
        let view = canvas.inspection_view();
        !view.fit && view.zoom == 1.
    });
    activate(&window, "browser");
    until("return to retained folder", || {
        grid.is_mapped() && grid.model().is_some_and(|m| m.n_items() == 8)
    });
    let thumbnails = || {
        descendants(grid.upcast_ref())
            .iter()
            .filter(|widget| {
                widget.is_mapped()
                    && widget
                        .downcast_ref::<gtk::Picture>()
                        .is_some_and(|picture| picture.paintable().is_some())
            })
            .count()
    };
    until("all eight real thumbnail textures", || thumbnails() == 8);
    for (width, height) in [(1024, 700), (1280, 800), (1100, 740)] {
        let previous = window.surface().unwrap().width();
        window.set_default_size(width, height);
        until("layout changes while retaining thumbnails", || {
            window.surface().unwrap().width() != previous && thumbnails() == 8
        });
    }
    activate(&window, "folder-refresh");
    until("refresh retains all real previews", || thumbnails() == 8);
    let profiled = folder.join("08-profiled.png");
    let oriented = folder.join("09-oriented.tiff");
    std::fs::copy(fixtures.join("tagged16.png"), &profiled).unwrap();
    std::fs::copy(fixtures.join("oriented.tiff"), &oriented).unwrap();
    activate(&window, "folder-refresh");
    until("16-bit fixtures listed", || {
        grid.model().unwrap().n_items() == 10
    });

    let expect_pixels = |label, width, height, rgba: Vec<u8>| {
        let expected =
            visualysium_desktop::canvas::DisplayFrame::new(width, height, width as usize * 4, rgba)
                .unwrap()
                .texture();
        let stride = width as usize * 4;
        let mut reference = vec![0; stride * height as usize];
        expected.download(&mut reference, stride);
        until(label, || {
            canvas.is_mapped()
                && canvas.texture().is_some_and(|texture| {
                    if texture.width() != width as i32 || texture.height() != height as i32 {
                        return false;
                    }
                    let mut pixels = vec![0; reference.len()];
                    texture.download(&mut pixels, stride);
                    pixels == reference
                })
        });
    };
    let profiled_pixels = [60, 81, 109, 128, 0, 13, 255, 255];
    let oriented_pixels = [24, 46, 89, 128, 0, 1, 255, 255];
    grid.model().unwrap().select_item(8, true);
    activate(&window, "open-selected");
    expect_pixels("Browser profiled PNG", 2, 1, profiled_pixels.to_vec());
    activate(&window, "next-image");
    expect_pixels("Next oriented 16-bit TIFF", 1, 2, oriented_pixels.to_vec());
    activate(&window, "previous-image");
    expect_pixels("Previous profiled PNG", 2, 1, profiled_pixels.to_vec());
    let uri = gio::File::for_path(&oriented).uri();
    window
        .lookup_action("open-file")
        .unwrap()
        .activate(Some(&uri.to_variant()));
    expect_pixels(
        "Direct win.open-file dispatch: oriented TIFF",
        1,
        2,
        oriented_pixels.to_vec(),
    );
    app.open(&[gio::File::for_path(&profiled)], "");
    expect_pixels(
        "Application file-open profiled PNG",
        2,
        1,
        profiled_pixels.to_vec(),
    );
    held_arrow_navigation(&app, &window, &status, &folder);

    let large = folder.join("large");
    std::fs::create_dir(&large).unwrap();
    for index in 0..5_000 {
        std::fs::copy(
            fixtures.join("baseline.jpg"),
            large.join(format!("{index:04}.jpg")),
        )
        .unwrap();
    }
    app.open(&[gio::File::for_path(&large)], "");
    until(
        "5,000-image folder publishes rows and paints visible thumbnails",
        || {
            grid.is_mapped()
                && grid.model().is_some_and(|model| model.n_items() == 5_000)
                && thumbnails() >= 2
        },
    );
    app.open(&[gio::File::for_path(&folder)], "");
    until("Browse switches away from the large folder", || {
        grid.is_mapped() && grid.model().is_some_and(|model| model.n_items() == 12)
    });
    window.close();
    std::fs::remove_dir_all(folder).unwrap();
}

fn held_arrow_navigation(
    app: &adw::Application,
    window: &adw::ApplicationWindow,
    status: &gtk::Label,
    folder: &std::path::Path,
) {
    let folder = folder.join("held-arrows");
    std::fs::create_dir(&folder).unwrap();
    for (index, width) in [320, 6000, 322, 5999, 324].into_iter().enumerate() {
        let height = if width > 1_000 { 4000 } else { 120 };
        let image =
            gtk::gdk_pixbuf::Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, false, 8, width, height)
                .unwrap();
        image.fill(0x305080ff);
        image
            .savev(folder.join(format!("{index}.png")), "png", &[])
            .unwrap();
    }
    app.open(&[gio::File::for_path(folder.join("0.png"))], "");
    until("first held-arrow photograph", || {
        window.is_active()
            && status.text().starts_with("320 × 120")
            && window
                .lookup_action("next-image")
                .is_some_and(|action| action.is_enabled())
    });
    let controllers = window.observe_controllers();
    let key = |key: gdk::Key, pressed: bool| {
        let modifiers = gdk::ModifierType::empty();
        let controllers = (0..controllers.n_items()).filter_map(|index| {
            controllers
                .item(index)
                .and_downcast::<gtk::EventControllerKey>()
        });
        if pressed {
            assert!(controllers.into_iter().any(|controller| {
                controller.emit_by_name::<bool>("key-pressed", &[&key, &0u32, &modifiers])
            }));
        } else {
            for controller in controllers {
                controller.emit_by_name::<()>("key-released", &[&key, &0u32, &modifiers]);
            }
        }
    };
    let observed = std::rc::Rc::new(std::cell::Cell::new(false));
    let observe = observed.clone();
    let handler = status.connect_label_notify(move |status| {
        if status.text().starts_with("6000 × 4000") {
            observe.set(true);
        }
    });
    for _ in 0..4 {
        key(gdk::Key::Right, true);
    }
    until("held Right resumes after the cold image commits", || {
        status.text().starts_with("322 × 120")
    });
    assert!(observed.get(), "the cold intermediate image must commit");
    key(gdk::Key::Right, false);

    // Refresh 3.png so parallel lookahead prefetch does not make it an instant warm hit
    // before exercising the in-flight key-release cancellation path.
    let cold = gtk::gdk_pixbuf::Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, false, 8, 5999, 4000)
        .unwrap();
    cold.fill(0x315181ff);
    cold.savev(folder.join("3.png"), "png", &[]).unwrap();

    key(gdk::Key::Right, true);
    key(gdk::Key::Right, true);
    key(gdk::Key::Right, false);
    until("released Right commits only the in-flight image", || {
        status.text().starts_with("5999 × 4000")
    });
    let released = Instant::now();
    until("released Right queues no extra step", || {
        assert!(status.text().starts_with("5999 × 4000"));
        released.elapsed() >= Duration::from_millis(200)
    });
    key(gdk::Key::Left, true);
    key(gdk::Key::Left, false);
    until("distinct Left tap still navigates immediately", || {
        status.text().starts_with("322 × 120")
    });

    observed.set(false);
    key(gdk::Key::Left, true);
    key(gdk::Key::Left, true);
    until("held Left resumes after the cold image commits", || {
        status.text().starts_with("320 × 120")
    });
    key(gdk::Key::Left, false);
    assert!(observed.get(), "the reverse cold step must commit");

    // X11 synthetic auto-repeat emits KeyRelease immediately before KeyPress.
    // Coalescing that pair must keep advancing frames without stalling until real key lift.
    observed.set(false);
    key(gdk::Key::Right, true);
    for _ in 0..3 {
        key(gdk::Key::Right, false);
        key(gdk::Key::Right, true);
    }
    until(
        "X11 synthetic repeat advances continuously past intermediate frame",
        || status.text().starts_with("322 × 120"),
    );
    assert!(
        observed.get(),
        "synthetic auto-repeat must still present the intermediate image"
    );
    key(gdk::Key::Right, false);
    status.disconnect(handler);
}
