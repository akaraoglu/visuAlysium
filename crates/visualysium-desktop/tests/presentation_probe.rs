//! One GTK case per process: libtest thread serialization is not thread affinity.
use adw::prelude::*;
use gtk::{gdk, gio, glib, graphene};
use std::{
    cell::Cell,
    process::Command,
    rc::Rc,
    time::{Duration, Instant},
};
use visualysium_desktop::{
    canvas::{Canvas, DisplayFrame, Presenter},
    clipboard,
};

fn until(mut ready: impl FnMut() -> bool) {
    let context = glib::MainContext::default();
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        while context.pending() {
            context.iteration(false);
        }
        if ready() {
            break;
        }
        assert!(Instant::now() < deadline, "native probe timed out");
        std::thread::sleep(Duration::from_millis(5));
    }
}
fn settle() {
    let end = Instant::now() + Duration::from_millis(100);
    until(|| Instant::now() >= end);
}
fn input(args: &[&str]) -> String {
    // Explicit opt-in is supplied ONLY inside the documented private xvfb-run command.
    assert_eq!(
        std::env::var("VISUALYSIUM_PRIVATE_DISPLAY").as_deref(),
        Ok("1")
    );
    assert_eq!(std::env::var("GDK_BACKEND").as_deref(), Ok("x11"));
    let args: Vec<_> = args.iter().map(|s| s.to_string()).collect();
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let _ = tx.send(Command::new("xdotool").args(args).output());
    });
    let mut result = None;
    until(|| match rx.try_recv() {
        Ok(r) => {
            result = Some(r);
            true
        }
        Err(_) => false,
    });
    let result = result.unwrap().expect("private-display xdotool");
    assert!(
        result.status.success(),
        "xdotool: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    settle();
    String::from_utf8(result.stdout).expect("xdotool UTF-8 output")
}
fn rgba(texture: &gdk::Texture) -> (Vec<u8>, usize) {
    let mut downloader = gdk::TextureDownloader::new(texture);
    downloader.set_format(gdk::MemoryFormat::R8g8b8a8Premultiplied);
    let (bytes, stride) = downloader.download_bytes();
    (bytes.to_vec(), stride)
}
#[test]
fn native_texture_async_clipboard_scale_and_text_focus() {
    // Check before initialization or clipboard access, not just before key injection.
    assert_eq!(
        std::env::var("VISUALYSIUM_PRIVATE_DISPLAY").as_deref(),
        Ok("1"),
        "run only via the documented private Xvfb command"
    );
    assert_eq!(std::env::var("GDK_BACKEND").as_deref(), Ok("x11"));
    adw::init().expect("required native private display");
    let app = visualysium_desktop::application();
    app.register(None::<&gio::Cancellable>).unwrap();
    let window = visualysium_desktop::create_window(&app);
    window.set_title(Some("Visualysium P0c private input probe"));
    let container = window.content().unwrap().downcast::<gtk::Box>().unwrap();
    let canvas = Canvas::default();
    canvas.set_size_request(200, 128);
    container.append(&canvas);
    let reference = Canvas::default();
    reference.set_size_request(200, 64);
    container.append(&reference);
    let entry = gtk::Entry::builder().enable_undo(true).build();
    let next = gtk::Button::with_label("Next native focus target");
    container.append(&entry);
    container.append(&next);
    let activated = Rc::new(Cell::new(false));
    entry.connect_activate({
        let a = activated.clone();
        move |_| a.set(true)
    });
    window.present();
    until(|| window.is_mapped());
    let scale: i32 = std::env::var("GDK_SCALE")
        .expect("explicit scale 1 or 2")
        .parse()
        .unwrap();
    assert!([1, 2].contains(&scale));
    assert_eq!(canvas.scale_factor(), scale);
    let presenter = Presenter::new(&canvas);
    let ticks = Rc::new(Cell::new(0));
    let ticker = glib::timeout_add_local(Duration::from_millis(5), {
        let t = ticks.clone();
        move || {
            t.set(t.get() + 1);
            glib::ControlFlow::Continue
        }
    });
    // Real delayed worker completes after a newer worker. Also cancel a third completion.
    presenter
        .submit(|| {
            std::thread::sleep(Duration::from_millis(200));
            DisplayFrame::new(1, 1, 4, vec![255, 0, 0, 255])
        })
        .unwrap();
    let alternate = Presenter::new(&canvas);
    let latest = alternate.submit(visualysium_desktop::canvas::ramp).unwrap();
    until(|| presenter.pending() == 0);
    assert_eq!(canvas.published_stamp(), latest);
    assert_eq!(presenter.discarded(), 1);
    assert!(ticks.get() > 2, "main loop continued during worker delay");
    assert_eq!(canvas.texture().unwrap().width(), 513);
    let (pixels, stride) = rgba(&canvas.texture().unwrap());
    assert!(
        pixels[..513 * 4].iter().all(|v| *v == 0),
        "transparent row has zero premultiplied RGB"
    );
    assert!(pixels[63 * stride..63 * stride + 513 * 4]
        .chunks_exact(4)
        .all(|p| p[3] == 255));
    presenter
        .submit(|| {
            std::thread::sleep(Duration::from_millis(30));
            DisplayFrame::new(1, 1, 4, vec![0; 4])
        })
        .unwrap();
    presenter.cancel();
    until(|| presenter.pending() == 0);
    assert_eq!(canvas.published_stamp(), latest);
    assert_eq!(presenter.discarded(), 2);
    // Pending completion ownership remains bounded, including cancelled work.
    for _ in 0..3 {
        presenter
            .submit(|| {
                std::thread::sleep(Duration::from_millis(30));
                DisplayFrame::new(1, 1, 4, vec![0; 4])
            })
            .unwrap();
    }
    assert!(presenter
        .submit(|| DisplayFrame::new(1, 1, 4, vec![0; 4]))
        .is_err());
    presenter.cancel();
    until(|| presenter.pending() == 0);
    assert_eq!(canvas.published_stamp(), latest);
    assert_eq!(presenter.discarded(), 5);
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/images/ramp16.tiff");
    let ref_presenter = Presenter::new(&reference);
    ref_presenter
        .submit(move || visualysium_desktop::canvas::reference(&path))
        .unwrap();
    until(|| ref_presenter.pending() == 0);
    assert_eq!(ref_presenter.error(), None);
    assert!(reference.texture().is_some());
    // Actual Vulkan readback bytes become the immutable MemoryTexture backing.
    presenter
        .submit(|| {
            let out =
                visualysium_gpu::adapter::block_on(visualysium_gpu::compute_probe_frame(true))?;
            println!("GPU to GTK: {}", out.report);
            DisplayFrame::new(out.width, out.height, out.width as usize * 4, out.rgba8)
        })
        .unwrap();
    until(|| presenter.pending() == 0);
    assert_eq!(
        presenter.error(),
        None,
        "hardware compute is required, never skipped"
    );
    assert_eq!(canvas.texture().unwrap().width(), 257);
    // Actual 100% mapping: 65 source pixels cover 65 physical framebuffer pixels at both scales.
    // DisplayFrame stores Cairo-native premultiplied BGRA8, so opaque red is [0, 0, 255, 255].
    presenter
        .submit(|| DisplayFrame::new(65, 8, 260, [0, 0, 255, 255].repeat(65 * 8)))
        .unwrap();
    until(|| presenter.pending() == 0);
    settle();
    let snapshot = gtk::Snapshot::new();
    snapshot.scale(scale as f32, scale as f32);
    gtk::WidgetPaintable::new(Some(&canvas)).snapshot(
        &snapshot,
        canvas.width() as f64,
        canvas.height() as f64,
    );
    let node = snapshot.to_node().expect("canvas snapshot node");
    let renderer = window.renderer().expect("realized native renderer");
    let shot = renderer.render_texture(
        &node,
        Some(&graphene::Rect::new(
            0.0,
            0.0,
            (canvas.width() * scale) as f32,
            (canvas.height() * scale) as f32,
        )),
    );
    let (shot_pixels, shot_stride) = rgba(&shot);
    assert_eq!(
        &shot_pixels[shot_stride + 4 * 63..shot_stride + 4 * 64],
        &[255, 0, 0, 255]
    );
    let beyond = &shot_pixels[shot_stride + 4 * 67..shot_stride + 4 * 68];
    assert_eq!(beyond[0], beyond[1]);
    assert_eq!(beyond[1], beyond[2]);
    assert_ne!(beyond[0], 255);
    let clipboard = gdk::Display::default().unwrap().clipboard();
    let texture = canvas.texture().unwrap();
    let png = texture.save_to_png_bytes().to_vec();
    let async_done = Rc::new(Cell::new(false));
    glib::MainContext::default().spawn_local({
        let done = async_done.clone();
        let cb = clipboard.clone();
        let png = png.clone();
        let texture = texture.clone();
        async move {
            let provider = clipboard::png_provider(png.clone()).unwrap();
            let stream = gio::MemoryOutputStream::new_resizable();
            provider
                .write_mime_type_future("image/png", &stream, glib::Priority::DEFAULT)
                .await
                .unwrap();
            stream.close_future(glib::Priority::DEFAULT).await.unwrap();
            assert_eq!(stream.steal_as_bytes().as_ref(), png);
            clipboard::write_png(&cb, png.clone()).unwrap();
            assert_eq!(
                clipboard::read_png(&cb).await.unwrap(),
                png,
                "PNG MIME bytes preserved exactly"
            );
            cb.set_texture(&texture);
            let fallback = clipboard::read_texture_fallback(&cb).await.unwrap();
            assert_eq!((fallback.width(), fallback.height()), (65, 8));
            assert_eq!(rgba(&fallback).0, rgba(&texture).0);
            done.set(true);
        }
    });
    until(|| async_done.get());
    // Observe input at capture phase without handling it or bypassing GtkEntry.
    let keys = Rc::new(Cell::new(0_u32));
    let controller = gtk::EventControllerKey::new();
    controller.set_propagation_phase(gtk::PropagationPhase::Capture);
    controller.connect_key_pressed({
        let keys = keys.clone();
        move |_, key, _, modifiers| {
            let count = keys.get() + 1;
            keys.set(count);
            if count <= 16 {
                eprintln!("native key #{count}: {key:?} modifiers={modifiers:?}");
            }
            glib::Propagation::Proceed
        }
    });
    window.add_controller(controller);
    let focus_state = || {
        let focus = GtkWindowExt::focus(&window);
        format!(
            "active={} mapped={} entry(mapped={}, visible={}, sensitive={}, bounds={:?}) root_focus={:?} entry_owns_focus={} keys={}",
            window.is_active(),
            window.is_mapped(),
            entry.is_mapped(),
            WidgetExt::is_visible(&entry),
            entry.is_sensitive(),
            entry.compute_bounds(&window),
            focus.as_ref().map(|w| w.type_().name()),
            focus.as_ref().is_some_and(|w| w == entry.upcast_ref::<gtk::Widget>() || w.is_ancestor(&entry)),
            keys.get(),
        )
    };
    // Record the old setup's outcome, including any focus replaced by activation.
    let before_activation = entry.grab_focus();
    settle();
    eprintln!(
        "native before X11 focus: grab_focus={before_activation}; {}",
        focus_state()
    );
    // Xvfb has no window manager: request X11 focus, then widget focus, and
    // verify both before sending XTest events to the current native focus.
    input(&[
        "search",
        "--onlyvisible",
        "--name",
        "^Visualysium P0c private input probe$",
        "windowfocus",
        "--sync",
    ]);
    eprintln!(
        "native X11 focus/geometry: {}",
        input(&["getwindowfocus", "getwindowgeometry", "--shell"])
    );
    eprintln!("native after X11 focus: {}", focus_state());
    assert!(
        entry.grab_focus(),
        "entry rejected focus: {}",
        focus_state()
    );
    settle();
    eprintln!("native before typing: {}", focus_state());
    assert!(window.is_active(), "{}", focus_state());
    assert!(
        entry.is_mapped() && entry.is_sensitive(),
        "{}",
        focus_state()
    );
    let focus = GtkWindowExt::focus(&window).expect("native root focus before typing");
    assert!(
        focus == *entry.upcast_ref::<gtk::Widget>() || focus.is_ancestor(&entry),
        "entry must own root focus: {}",
        focus_state()
    );
    // Verify native Undo on one edit without assuming typing/paste history groups.
    assert_eq!(entry.text(), "", "{}", focus_state());
    input(&["type", "--clearmodifiers", "x"]);
    assert_eq!(entry.text(), "x", "{}", focus_state());
    input(&["key", "ctrl+z"]);
    assert_eq!(
        entry.text(),
        "",
        "native single-character Undo; {}",
        focus_state()
    );
    input(&["type", "--clearmodifiers", "abc123"]);
    assert_eq!(entry.text(), "abc123", "{}", focus_state());
    input(&["key", "ctrl+a"]);
    assert_eq!(entry.selection_bounds(), Some((0, 6)));
    input(&["key", "ctrl+c"]);
    input(&["key", "End"]);
    input(&["key", "ctrl+v"]);
    until(|| entry.text() == "abc123abc123");
    input(&["key", "Return"]);
    assert!(activated.get());
    input(&["key", "Tab"]);
    assert!(next.has_focus(), "native Tab traversal");
    println!("native scale={scale}; session=X11/private Xvfb; renderer={:?}; profile=sRGB assumption; monitor transform/compositor colour acceptance pending",renderer.type_());
    ticker.remove();
    window.close();
    until(|| !window.is_mapped());
    app.quit();
}
