//! Independent native acceptance. Required hardware/display failures are never skips.
// Include the display-free public contract checks in the required native gate too.
#[path = "bridge_contract.rs"]
mod contract;
use adw::prelude::*;
use contract::reference;
use gtk::{gdk, gio, glib};
use sha2::{Digest, Sha256};
use std::{
    cell::Cell,
    fs,
    path::{Path, PathBuf},
    process::{Child, Command, Output},
    rc::Rc,
    time::{Duration, Instant},
};
use visualysium_desktop::{
    canvas::{Canvas, DisplayFrame, Presenter},
    clipboard,
};

fn until(mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let context = glib::MainContext::default();
        for _ in 0..8 {
            if !context.iteration(false) {
                break;
            }
        }
        if ready() {
            return;
        }
        assert!(Instant::now() < deadline, "native acceptance timed out");
        std::thread::sleep(Duration::from_millis(5));
    }
}
fn settle() {
    let end = Instant::now() + Duration::from_millis(150);
    until(|| Instant::now() >= end);
}
fn run(program: &str, args: &[&str]) -> Output {
    assert_eq!(
        std::env::var("VISUALYSIUM_PRIVATE_DISPLAY").as_deref(),
        Ok("1")
    );
    assert_eq!(std::env::var("GDK_BACKEND").as_deref(), Ok("x11"));
    let program = program.to_owned();
    let args: Vec<_> = args.iter().map(|s| s.to_string()).collect();
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let _ = tx.send(Command::new(program).args(args).output());
    });
    let mut output = None;
    until(|| match rx.try_recv() {
        Ok(r) => {
            output = Some(r.unwrap());
            true
        }
        Err(_) => false,
    });
    output.unwrap()
}
fn input(args: &[&str]) -> String {
    let o = run("xdotool", args);
    assert!(
        o.status.success(),
        "xdotool: {}",
        String::from_utf8_lossy(&o.stderr)
    );
    settle();
    String::from_utf8(o.stdout).unwrap()
}
fn rgba_to_bgra(mut bytes: Vec<u8>) -> Vec<u8> {
    for pixel in bytes.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    bytes
}

fn rgba(texture: &gdk::Texture) -> Vec<u8> {
    let mut d = gdk::TextureDownloader::new(texture);
    d.set_format(gdk::MemoryFormat::R8g8b8a8Premultiplied);
    let (b, stride) = d.download_bytes();
    b.chunks_exact(stride)
        .flat_map(|r| r[..texture.width() as usize * 4].iter().copied())
        .collect()
}
fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

// XWD reads the actual private X server framebuffer, independently of WidgetPaintable,
// actual_logical_extent and GSK render_texture. No product coordinate helper is called.
struct Screen {
    bytes: Vec<u8>,
    width: usize,
    height: usize,
    stride: usize,
    little: bool,
    start: usize,
    masks: [u32; 3],
}
impl Screen {
    fn capture(id: &str) -> Self {
        let o = run("xwd", &["-silent", "-id", id]);
        assert!(
            o.status.success(),
            "xwd: {}",
            String::from_utf8_lossy(&o.stderr)
        );
        let b = o.stdout;
        assert!(b.len() >= 100);
        let word = |i: usize| u32::from_be_bytes(b[i * 4..i * 4 + 4].try_into().unwrap());
        assert_eq!(word(1), 7, "XWD file version");
        assert_eq!(word(2), 2, "ZPixmap");
        assert_eq!(word(11), 32, "private Xvfb pixel storage");
        assert_eq!(word(13), 4, "TrueColor visual");
        let start = word(0) as usize + word(19) as usize * 12;
        let (width, height, stride) = (word(4) as usize, word(5) as usize, word(12) as usize);
        let little = word(7) == 0;
        let masks = [word(14), word(15), word(16)];
        assert!(b.len() >= start + stride * height);
        Self {
            bytes: b,
            width,
            height,
            stride,
            little,
            start,
            masks,
        }
    }
    fn pixel(&self, x: usize, y: usize) -> [u8; 3] {
        assert!(x < self.width && y < self.height);
        let i = self.start + y * self.stride + x * 4;
        let p = self.bytes[i..i + 4].try_into().unwrap();
        let p = if self.little {
            u32::from_le_bytes(p)
        } else {
            u32::from_be_bytes(p)
        };
        self.masks.map(|m| {
            let value = (p & m) >> m.trailing_zeros();
            let maximum = m >> m.trailing_zeros();
            ((value * 255 + maximum / 2) / maximum) as u8
        })
    }
}
struct Running(Child);
impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn surface_origin(widget_origin: [f64; 2], native_offset: [f64; 2], scale: usize) -> [f64; 2] {
    // GTK 4.14.5 gtk_native_update_opaque_region adds the reported native offset
    // to widget rectangles before passing them to GdkSurface (GNOME/gtk commit
    // 0dab41a33db7faad2335a76a96c9180645ca1fc3, gtk/gtknative.c).
    // Follow that implementation and the independent XWD evidence, despite the
    // API comment's surface-to-widget wording; then scale to physical pixels.
    std::array::from_fn(|i| (widget_origin[i] + native_offset[i]) * scale as f64)
}

#[test]
fn native_surface_offset_is_added_before_physical_scaling() {
    // Arithmetic regression only, independent of decoration size. This helper
    // test does not prove the sign: the raw framebuffer comparisons do.
    for scale in [1, 2] {
        for (widget, offset, expected) in [
            ([12., 40.], [0., 0.], [12., 40.]),
            ([12., 40.], [-3., -7.], [9., 33.]),
            ([12., 40.], [3., 7.], [15., 47.]),
        ] {
            assert_eq!(
                surface_origin(widget, offset, scale),
                expected.map(|v| v * scale as f64)
            );
        }
    }
    assert_eq!(surface_origin([0.5, 4.5], [1.5, 2.5], 2), [4., 14.]);
}

fn check_screen(
    window: &adw::ApplicationWindow,
    canvas: &Canvas,
    id: &str,
    scale: usize,
    source: &[u8],
    case: (&str, usize, usize),
    artifacts: &Path,
) {
    let (name, width, height) = case;
    settle();
    let bounds = canvas.compute_bounds(window).unwrap();
    let surface = window.surface().unwrap();
    let (tx, ty) = window.surface_transform();
    let origin = surface_origin([bounds.x() as f64, bounds.y() as f64], [tx, ty], scale);
    let shot = Screen::capture(id);
    // Preserve the captured bytes and measured geometry before any comparison,
    // including extent/origin checks, so a failed oracle is diagnosable.
    let path = artifacts.join(format!("{name}-scale{scale}.xwd"));
    fs::write(&path, &shot.bytes).unwrap();
    fs::write(artifacts.join(format!("{name}-scale{scale}.rgba")), source).unwrap();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let attribution = serde_json::json!({
        "source": name, "scale": scale, "source_size": [width, height],
        "origin_physical": origin, "window_size_physical": [shot.width, shot.height],
        "widget_size_logical": [window.width(), window.height()],
        "surface_size_logical": [surface.width(), surface.height()],
        "surface_scale_factor": surface.scale_factor(),
        "native_surface_offset_logical": [tx, ty],
        "origin_transform": "(canvas widget origin + reported native offset) * scale",
        "gtk_runtime_version": [gtk::major_version(), gtk::minor_version(), gtk::micro_version()],
        "canvas_bounds_widget_logical": [bounds.x(), bounds.y(), bounds.width(), bounds.height()],
        "source_rgba_sha256": sha(source), "framebuffer_sha256": sha(&shot.bytes),
        "oracle_source_sha256": sha(&fs::read(root.join("tests/acceptance/tests/native_bridge.rs")).unwrap()),
        "reference_source_sha256": sha(&fs::read(root.join("tests/acceptance/tests/support/bridge_reference.rs")).unwrap()),
        "session": "private Xvfb 3840x2160x24 / X11 / Cairo",
        "colour": "approximate sRGB assumption, no physical monitor ICC proof",
        "source_tolerance_codes": 1, "framebuffer_composition_tolerance_codes": 2,
        "phase": "captured before comparisons; not a pass record"
    });
    fs::write(
        artifacts.join(format!("{name}-scale{scale}.json")),
        serde_json::to_vec_pretty(&attribution).unwrap(),
    )
    .unwrap();
    println!(
        "native capture={} attribution={attribution}",
        path.display()
    );
    assert_eq!(surface.scale_factor() as usize, scale);
    assert!(surface.width() > 0 && surface.height() > 0);
    assert_eq!(
        (shot.width, shot.height),
        (
            surface.width() as usize * scale,
            surface.height() as usize * scale
        ),
        "XWD must match the native surface extent, including GTK decorations"
    );
    let [x0, y0] = origin.map(|v| {
        assert!(
            v.is_finite() && v >= 0.,
            "invalid surface origin {origin:?}"
        );
        assert_eq!(v, v.round(), "physical source origin must be pixel aligned");
        v as usize
    });
    assert!(
        x0 + width + 2 < shot.width && y0 + height + 2 < shot.height,
        "source and outside-source probes must fit in the captured surface"
    );
    let checker = |x: usize, y: usize| {
        if (x / (16 * scale) + y / (16 * scale)).is_multiple_of(2) {
            56.
        } else {
            77.
        }
    };
    for y in 0..height {
        for x in 0..width {
            let p = &source[(y * width + x) * 4..][..4];
            let got = shot.pixel(x0 + x, y0 + y);
            for c in 0..3 {
                let expected =
                    (p[c] as f64 + checker(x, y) * (1. - p[3] as f64 / 255.)).round() as u8;
                assert!(
                    got[c].abs_diff(expected) <= 2,
                    "{name} physical ({x},{y}) channel {c}: {} vs {expected}",
                    got[c]
                );
            }
        }
    }
    // First physical pixel outside the source must be checkerboard at BOTH scales.
    for (x, y) in [(width + 2, 1), (1, height + 2)] {
        let got = shot.pixel(x0 + x, y0 + y);
        let expected = checker(x, y) as u8;
        assert!(
            got.iter().all(|v| v.abs_diff(expected) <= 1),
            "{name} physical boundary ({x},{y}): {got:?}"
        );
    }
    println!("native source={name} source_rgba_sha256={} scale={scale} origin={x0},{y0} physical_source={width}x{height} window={}x{} framebuffer_sha256={} capture={}",sha(source),shot.width,shot.height,sha(&shot.bytes),path.display());
}

fn hardware() -> visualysium_gpu::ProbeOutput {
    let out = visualysium_gpu::adapter::block_on(visualysium_gpu::compute_probe_frame(true))
        .expect("strict hardware Vulkan execution is required");
    assert!(out.report.contains("\nhardware=true\n"));
    for field in [
        "backend: Vulkan",
        "vendor:",
        "device:",
        "driver:",
        "driver_info:",
        "adapter_limits=",
        "device_limits=",
        "staging_slots=1",
    ] {
        assert!(
            out.report.contains(field),
            "missing adapter/workload attribution: {field}"
        );
    }
    let rows: Vec<_> = out
        .report
        .lines()
        .filter(|s| s.starts_with("extent="))
        .collect();
    assert_eq!(rows.len(), 5);
    for ((width, stride), row) in [(1, 256), (63, 256), (64, 256), (65, 512), (257, 1280)]
        .into_iter()
        .zip(rows)
    {
        let samples = reference::exposure(width);
        let bytes: Vec<u8> = samples.iter().flat_map(|v| v.to_le_bytes()).collect();
        for field in [
            format!("extent={width}x7 "),
            format!("stride={stride} "),
            format!("transfer_bytes={} ", stride * 7),
            format!("f32_readback_bytes={} ", width * 7 * 16),
            format!("rgba8_upload_bytes={} ", width * 7 * 4),
            format!(
                "f32_content_hash={} ",
                reference::content_hash(b"P0c-f32", &bytes)
            ),
            "alpha=bit_exact".to_owned(),
        ] {
            assert!(
                row.contains(&field),
                "independent exposure/transfer oracle: missing {field} in {row}"
            );
        }
        for name in ["max_abs", "max_rel", "max_premult_abs"] {
            let value: f32 = row
                .split_whitespace()
                .find_map(|s| s.strip_prefix(&format!("{name}=")))
                .unwrap()
                .parse()
                .unwrap();
            // +1 EV is exact binary scaling for these finite f32 samples.
            assert_eq!(value, 0., "{name} for width {width}");
        }
    }
    assert_eq!(
        (out.width, out.height, out.rgba8.len()),
        (257, 7, 257 * 7 * 4)
    );
    assert!(out.report.contains(&format!(
        "rgba8_content_hash={}",
        reference::content_hash(b"P0c-rgba8", &out.rgba8)
    )));
    let expected: Vec<u8> = reference::exposure(257)
        .chunks_exact(4)
        .flat_map(reference::display)
        .collect();
    reference::near(&out.rgba8, &expected, 1);
    println!("independently verified GPU report:\n{}", out.report);
    out
}

#[test]
fn hardware_bytes_native_framebuffer_clipboard_input_and_entrypoint() {
    assert_eq!(
        std::env::var("VISUALYSIUM_PRIVATE_DISPLAY").as_deref(),
        Ok("1")
    );
    assert_eq!(std::env::var("GDK_BACKEND").as_deref(), Ok("x11"));
    assert_eq!(std::env::var("GSK_RENDERER").as_deref(), Ok("cairo"));
    let scale: usize = std::env::var("GDK_SCALE").unwrap().parse().unwrap();
    assert!([1, 2].contains(&scale));
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let artifacts = std::env::temp_dir().join(format!(
        "visualysium-t010-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    assert!(!artifacts.starts_with(&root));
    std::os::unix::fs::DirBuilderExt::mode(&mut fs::DirBuilder::new(), 0o700)
        .create(&artifacts)
        .unwrap();
    println!("private runtime artifacts={}", artifacts.display());

    // Execute the real main.rs binary in its own D-Bus registration lifetime.
    let binary =
        PathBuf::from(std::env::var_os("CARGO_TARGET_DIR").expect("explicit target directory"))
            .join("debug/visualysium");
    let photo = root.join("fixtures/images/ramp16.tiff");
    let log_path = artifacts.join("entrypoint.log");
    let log = fs::File::create(&log_path).unwrap();
    let mut child = Running(
        Command::new(&binary)
            .arg(&photo)
            .env("VISUALYSIUM_OPEN_PROBE", "1")
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .expect("built visualysium entry point"),
    );
    let mut id = String::new();
    until(|| {
        assert!(
            child.0.try_wait().unwrap().is_none(),
            "entry point exited before mapping"
        );
        let o = run(
            "xdotool",
            &[
                "search",
                "--onlyvisible",
                "--pid",
                &child.0.id().to_string(),
                "--name",
                "^Visualysium$",
            ],
        );
        if o.status.success() {
            id = String::from_utf8(o.stdout)
                .unwrap()
                .lines()
                .next()
                .unwrap()
                .to_owned();
            true
        } else {
            false
        }
    });
    until(|| {
        assert!(child.0.try_wait().unwrap().is_none(), "entry point exited");
        fs::read_to_string(&log_path)
            .unwrap()
            .lines()
            .any(|line| line.contains("viewer_fit tab=") && line.contains("Some([32, 16])"))
    });
    settle();
    let screen = Screen::capture(&id);
    fs::write(
        artifacts.join(format!("entrypoint-scale{scale}.xwd")),
        &screen.bytes,
    )
    .unwrap();
    let attribution = serde_json::json!({
        "source": "actual visualysium entrypoint",
        "photo_sha256": sha(&fs::read(&photo).unwrap()),
        "binary": binary, "binary_sha256": sha(&fs::read(&binary).unwrap()),
        "scale": scale, "window_size_physical": [screen.width, screen.height],
        "expected_size_physical": [1280 * scale, 800 * scale],
        "framebuffer_sha256": sha(&screen.bytes),
        "phase": "captured before comparisons; not a pass record"
    });
    fs::write(
        artifacts.join(format!("entrypoint-scale{scale}.json")),
        serde_json::to_vec_pretty(&attribution).unwrap(),
    )
    .unwrap();
    println!("entrypoint capture attribution={attribution}");
    assert_eq!((screen.width, screen.height), (1280 * scale, 800 * scale));
    let coloured = (screen.height / 3..screen.height * 2 / 3)
        .flat_map(|y| (screen.width / 4..screen.width * 3 / 4).map(move |x| (x, y)))
        .filter(|(x, y)| {
            let p = screen.pixel(*x, *y);
            p[0].abs_diff(p[1]) > 30 || p[1].abs_diff(p[2]) > 30
        })
        .count();
    assert!(coloured > 1000, "entry point photograph absent");
    println!(
        "entrypoint={} scale={scale} window={}x{} coloured_pixels={coloured} framebuffer_sha256={}",
        binary.display(),
        screen.width,
        screen.height,
        sha(&screen.bytes)
    );
    child.0.kill().unwrap();
    child.0.wait().unwrap();

    adw::init().unwrap();
    // The GLib owned byte owner must keep display capacity charged through every
    // GDK texture alias, including after the original texture handle is dropped.
    let ui = visualysium_core::limits::Resources::default().ui;
    let baseline = ui.used();
    let owned_texture = DisplayFrame::new(1, 1, 4, rgba_to_bgra(vec![1, 2, 3, 255]))
        .unwrap()
        .texture();
    assert_eq!(ui.used(), baseline + 4);
    let alias = owned_texture.clone();
    drop(owned_texture);
    assert_eq!(ui.used(), baseline + 4);
    assert_eq!(rgba(alias.upcast_ref()), [1, 2, 3, 255]);
    drop(alias);
    assert_eq!(ui.used(), baseline);
    let app = visualysium_desktop::application();
    app.register(None::<&gio::Cancellable>).unwrap();
    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let canvas = Canvas::default();
    canvas.set_vexpand(true);
    content.append(&canvas);
    let entry = gtk::Entry::builder().enable_undo(true).build();
    let next = gtk::Button::with_label("T010 next focus");
    content.append(&entry);
    content.append(&next);
    let window = adw::ApplicationWindow::builder()
        .application(&app)
        .title("T010 independent native acceptance")
        .default_width(1280)
        .default_height(800)
        .content(&content)
        .build();
    let activated = Rc::new(Cell::new(false));
    entry.connect_activate({
        let a = activated.clone();
        move |_| a.set(true)
    });
    window.present();
    let presenter = Presenter::new(&canvas);
    presenter.submit(visualysium_desktop::canvas::ramp).unwrap();
    until(|| window.is_mapped() && canvas.texture().is_some());
    assert_eq!(canvas.scale_factor() as usize, scale);
    let id = input(&[
        "search",
        "--onlyvisible",
        "--name",
        "^T010 independent native acceptance$",
    ])
    .trim()
    .to_owned();
    assert!(!id.contains('\n'), "one private test window");
    let initial: Vec<u8> = (0..64)
        .flat_map(|y| {
            (0..513).flat_map(move |x| {
                reference::display(&[x as f32 / 512., 1. - x as f32 / 512., 0.25, y as f32 / 63.])
            })
        })
        .collect();
    reference::near(&rgba(&canvas.texture().unwrap()), &initial, 1);
    check_screen(
        &window,
        &canvas,
        &id,
        scale,
        &rgba(&canvas.texture().unwrap()),
        ("transparency-ramp", 513, 64),
        &artifacts,
    );

    let path = root.join("fixtures/images/ramp16.tiff");
    let original = fs::read(&path).unwrap();
    let hash = sha(&original);
    presenter
        .submit(move || visualysium_desktop::canvas::reference(&path))
        .unwrap();
    until(|| presenter.pending() == 0);
    assert_eq!(presenter.error(), None);
    let expected: Vec<u8> = (0..512)
        .flat_map(|i| {
            let a = ((197 * i) % 65536) as f64 / 65535.;
            [127 * i, 65535 - 127 * i, (313 * i) % 65536]
                .map(|v| (v as f64 / 65535. * a * 255.).round_ties_even() as u8)
                .into_iter()
                .chain([(a * 255.).round_ties_even() as u8])
        })
        .collect();
    let texture = canvas.texture().unwrap();
    assert_eq!((texture.width(), texture.height()), (32, 16));
    reference::near(&rgba(&texture), &expected, 1);
    check_screen(
        &window,
        &canvas,
        &id,
        scale,
        &rgba(&texture),
        ("immutable-tiff", 32, 16),
        &artifacts,
    );
    assert_eq!(
        sha(&fs::read(root.join("fixtures/images/ramp16.tiff")).unwrap()),
        hash
    );
    println!("immutable TIFF sha256={hash}");

    // Hardware compute runs on a real worker; the GTK loop remains live.
    let ticks = Rc::new(Cell::new(0));
    let ticker = glib::timeout_add_local(Duration::from_millis(5), {
        let t = ticks.clone();
        move || {
            t.set(t.get() + 1);
            glib::ControlFlow::Continue
        }
    });
    let (send, recv) = std::sync::mpsc::sync_channel(1);
    presenter
        .submit(move || {
            let out = hardware();
            send.send((out.rgba8.clone(), out.report.clone())).unwrap();
            DisplayFrame::new(
                out.width,
                out.height,
                out.width as usize * 4,
                rgba_to_bgra(out.rgba8),
            )
        })
        .unwrap();
    until(|| presenter.pending() == 0);
    assert_eq!(presenter.error(), None);
    let (gpu_bytes, gpu_report) = recv.recv().unwrap();
    fs::write(artifacts.join("hardware-report.txt"), gpu_report).unwrap();
    let texture = canvas.texture().unwrap();
    assert_eq!(
        rgba(&texture),
        gpu_bytes,
        "owned readback survives producer drop"
    );
    check_screen(
        &window,
        &canvas,
        &id,
        scale,
        &gpu_bytes,
        ("hardware-readback", 257, 7),
        &artifacts,
    );

    // Real padded input with distinctive RGBA channels and an exact physical boundary.
    let mut padded = vec![0; 512 * 8];
    for row in padded.chunks_exact_mut(512) {
        for p in row[..65 * 4].chunks_exact_mut(4) {
            p.copy_from_slice(&[71, 17, 203, 255]);
        }
    }
    let expected = [203, 17, 71, 255].repeat(65 * 8);
    let latest = presenter
        .submit(move || DisplayFrame::new(65, 8, 512, padded))
        .unwrap();
    until(|| presenter.pending() == 0);
    assert_eq!(rgba(&canvas.texture().unwrap()), expected);
    check_screen(
        &window,
        &canvas,
        &id,
        scale,
        &expected,
        ("padded-rgba", 65, 8),
        &artifacts,
    );

    let (release, hold) = std::sync::mpsc::sync_channel(1);
    let before = ticks.get();
    presenter
        .submit(move || {
            hold.recv().unwrap();
            DisplayFrame::new(1, 1, 4, vec![255, 0, 0, 255])
        })
        .unwrap();
    let newest = Presenter::new(&canvas)
        .submit(|| DisplayFrame::new(1, 1, 4, vec![0, 255, 0, 255]))
        .unwrap();
    until(|| canvas.published_stamp() == newest);
    settle();
    assert!(
        ticks.get() > before + 2,
        "main context must respond while worker waits"
    );
    release.send(()).unwrap();
    until(|| presenter.pending() == 0);
    assert_eq!(canvas.published_stamp(), newest);
    assert_eq!(presenter.discarded(), 1);
    assert!(newest > latest);
    let mut releases = Vec::new();
    for _ in 0..3 {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        releases.push(tx);
        presenter
            .submit(move || {
                rx.recv().unwrap();
                DisplayFrame::new(1, 1, 4, vec![0; 4])
            })
            .unwrap();
    }
    assert_eq!(presenter.pending(), 3);
    assert!(Presenter::new(&canvas)
        .submit(|| DisplayFrame::new(1, 1, 4, vec![0; 4]))
        .is_err());
    presenter.cancel();
    for tx in releases {
        tx.send(()).unwrap();
    }
    until(|| presenter.pending() == 0);
    assert_eq!(presenter.discarded(), 4);
    assert_eq!(canvas.published_stamp(), newest);
    assert_eq!(rgba(&canvas.texture().unwrap()), [0, 255, 0, 255]);
    presenter
        .submit(|| Err("T010 controlled worker failure".into()))
        .unwrap();
    until(|| presenter.pending() == 0);
    assert_eq!(
        presenter.error().as_deref(),
        Some("T010 controlled worker failure")
    );
    assert_eq!(canvas.published_stamp(), newest);
    presenter
        .submit(|| DisplayFrame::new(1, 1, 4, vec![0, 0, 255, 255]))
        .unwrap();
    until(|| presenter.pending() == 0);
    assert_eq!(presenter.error(), None);

    let cb = gdk::Display::default().unwrap().clipboard();
    let png = fs::read(root.join("fixtures/images/ramp16.png")).unwrap();
    let done = Rc::new(Cell::new(false));
    glib::MainContext::default().spawn_local({
        let done = done.clone();
        let texture = texture.clone();
        async move {
            let provider = clipboard::png_provider(png.clone()).unwrap();
            let stream = gio::MemoryOutputStream::new_resizable();
            provider.write_mime_type_future("image/png",&stream,glib::Priority::DEFAULT).await.unwrap();
            stream.close_future(glib::Priority::DEFAULT).await.unwrap();
            assert_eq!(stream.steal_as_bytes().as_ref(), png);
            clipboard::write_png(&cb,png.clone()).unwrap();
            assert_eq!(clipboard::read_png(&cb).await.unwrap(),png);
            cb.set_texture(&texture);
            let fallback = clipboard::read_texture_fallback(&cb).await.unwrap();
            assert_eq!((fallback.width(),fallback.height()),(257,7));
            assert_eq!(rgba(&fallback),rgba(&texture));
            println!("clipboard=same-process PNG-stream exact fixture bytes; texture fallback exact RGBA");
            done.set(true);
        }
    });
    until(|| done.get());
    assert!(clipboard::png_provider(vec![0; 8]).is_err());

    input(&["windowfocus", "--sync", &id]);
    assert!(entry.grab_focus());
    settle();
    assert!(window.is_active());
    let focus = GtkWindowExt::focus(&window).unwrap();
    assert!(focus == *entry.upcast_ref::<gtk::Widget>() || focus.is_ancestor(&entry));
    assert_eq!(entry.text(), "");
    input(&["type", "--clearmodifiers", "x"]);
    assert_eq!(entry.text(), "x");
    input(&["key", "ctrl+z"]);
    assert_eq!(entry.text(), "", "single native edit Undo");
    input(&["type", "--clearmodifiers", "abc123"]);
    assert_eq!(entry.text(), "abc123");
    input(&["key", "ctrl+a"]);
    assert_eq!(entry.selection_bounds(), Some((0, 6)));
    input(&["key", "ctrl+c"]);
    input(&["key", "End"]);
    input(&["key", "ctrl+v"]);
    until(|| entry.text() == "abc123abc123");
    input(&["key", "Return"]);
    assert!(activated.get());
    input(&["key", "Tab"]);
    assert!(next.has_focus());
    let mut sources = serde_json::Map::new();
    for relative in [
        "crates/visualysium-gpu/src/executor.rs",
        "crates/visualysium-gpu/src/readback.rs",
        "crates/visualysium-gpu/shaders/colour.wgsl",
        "crates/visualysium-desktop/src/canvas.rs",
        "crates/visualysium-desktop/src/clipboard.rs",
        "crates/visualysium-desktop/src/app.rs",
        "crates/visualysium-desktop/src/main.rs",
        "tests/acceptance/tests/native_bridge.rs",
        "tests/acceptance/tests/support/bridge_reference.rs",
        "fixtures/images/ramp16.tiff",
        "fixtures/images/ramp16.png",
    ] {
        sources.insert(
            relative.into(),
            sha(&fs::read(root.join(relative)).unwrap()).into(),
        );
    }
    let observations = serde_json::json!({
        "schema_version": 1, "scale": scale,
        "entrypoint_binary_sha256": sha(&fs::read(&binary).unwrap()),
        "sources_sha256": sources,
        "session": "private Xvfb 3840x2160x24 / X11",
        "renderer": window.renderer().unwrap().type_().name(),
        "input": "XTest, simple IM, native GtkEntry",
        "clipboard": "same-process provider/GDK, exact PNG stream bytes, texture fallback",
        "physical_display_colour": "unverified; approximate sRGB assumption",
        "wayland": "unverified",
        "checks": "completed; see source and hardware-report.txt for assertions"
    });
    fs::write(
        artifacts.join("observations.json"),
        serde_json::to_vec_pretty(&observations).unwrap(),
    )
    .unwrap();
    println!("input=real private XTest letters/numbers/Ctrl+A/C/V/Z/Enter/Tab; scale={scale}; session=X11/private Xvfb 3840x2160x24; renderer={:?}; IM=simple; ICC=sRGB assumption approximate; physical monitor and Wayland unverified",window.renderer().unwrap().type_());
    ticker.remove();
    window.close();
    until(|| !window.is_mapped());
    app.quit();
}
