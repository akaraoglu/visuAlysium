//! Independent P0b public-consumer assertions. Expectations come from numerics.md,
//! persistence.md and the frozen fixture formulas, never captured product output.
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Cursor, Read},
    os::unix::fs::DirBuilderExt,
    path::PathBuf,
    process::Command,
    sync::OnceLock,
};
use visualysium_core::{ops::OperationKind, *};
use visualysium_formats::{metadata::MetadataPolicy, raw::RawSettings, *};
fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}
fn headless_edit() -> PathBuf {
    let target = std::env::var_os("CARGO_TARGET_DIR").unwrap_or_else(|| "target".into());
    root().join(target).join("debug/examples/headless_edit")
}
fn data(p: &str) -> Vec<u8> {
    fs::read(root().join("fixtures").join(p)).unwrap()
}
fn run_dir() -> &'static PathBuf {
    static DIRECTORY: OnceLock<PathBuf> = OnceLock::new();
    DIRECTORY.get_or_init(|| {
        let parent = std::env::var_os("VISUALYSIUM_TEST_RUN_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .canonicalize()
            .unwrap();
        assert!(!parent.starts_with(root().canonicalize().unwrap()));
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        for attempt in 0..100 {
            let path = parent.join(format!(
                "visualysium-pixels-{}-{nonce}-{attempt}",
                std::process::id()
            ));
            match fs::DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => {
                    println!("pixel runtime directory: {}", path.display());
                    return path;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("create private pixel runtime directory: {e}"),
            }
        }
        panic!("could not allocate a fresh pixel runtime directory");
    })
}
fn temp(p: &str) -> PathBuf {
    let p = run_dir().join(p);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    p
}
fn limits() -> ResourceLimits {
    ResourceLimits::new(100_000_000, 1_600_000_000, 512_000_000).unwrap()
}
fn options(space: ProfilePolicy) -> ImportOptions {
    ImportOptions {
        limits: limits(),
        profile_policy: space,
        raw: RawSettings::default(),
        metadata: MetadataPolicy::Keep,
        strict_nonfinite: true,
    }
}
fn read(
    b: &[u8],
    o: &ImportOptions,
    store: &MemoryBlobStore,
) -> Result<ImportedDocument, FormatError> {
    import(&mut Cursor::new(b), o, store, &CancelToken::default())
}
fn near(a: f32, b: f64, t: f64) {
    assert!(
        (a as f64 - b).abs() <= t,
        "actual {a}, reference {b}, tolerance {t}"
    );
}
fn run(c: &mut Command) -> Vec<u8> {
    let o = c.output().unwrap();
    assert!(
        o.status.success(),
        "{c:?}: {}",
        String::from_utf8_lossy(&o.stderr)
    );
    o.stdout
}
fn reference() -> PathBuf {
    static BUILT: OnceLock<PathBuf> = OnceLock::new();
    BUILT
        .get_or_init(|| {
            if let Some(path) = std::env::var_os("VISUALYSIUM_REFERENCE_BINARY") {
                let path = PathBuf::from(path).canonicalize().unwrap();
                assert!(path.is_file());
                assert!(!path.starts_with(root().canonicalize().unwrap()));
                return path;
            }
            let flags = run(Command::new("pkg-config")
                .args(["--cflags", "--libs", "libraw", "libheif", "lcms2"]));
            let target = temp("reference-pixels");
            run(Command::new("c++")
                .args([
                    "-std=c++17",
                    "-Wall",
                    "-Wextra",
                    "-Werror",
                    "-Wno-register",
                    "-fopenmp",
                ])
                .arg(root().join("tests/acceptance/reference_pixels.cpp"))
                .args(String::from_utf8(flags).unwrap().split_whitespace())
                .arg("-o")
                .arg(&target));
            target
        })
        .clone()
}
fn native(mode: &str, input: &std::path::Path, name: &str) -> Vec<u8> {
    let p = temp(name);
    let o = run(Command::new(reference()).args([mode]).arg(input).arg(&p));
    println!("{}", String::from_utf8_lossy(&o));
    fs::read(p).unwrap()
}
fn word(b: &[u8], n: usize) -> u32 {
    u32::from_le_bytes(b[n..n + 4].try_into().unwrap())
}
fn floats(b: &[u8]) -> Vec<f32> {
    b.chunks_exact(4)
        .map(|v| f32::from_le_bytes(v.try_into().unwrap()))
        .collect()
}
// Derive RGB->XYZ from the approved xy coordinates, then solve for target RGB.
// This does not use the product's matrices or colour functions.
fn solve(mut a: [[f64; 3]; 3], mut b: [f64; 3]) -> [f64; 3] {
    for i in 0..3 {
        let d = a[i][i];
        for value in a[i].iter_mut().skip(i) {
            *value /= d;
        }
        b[i] /= d;
        for k in 0..3 {
            if k != i {
                let d = a[k][i];
                let pivot = a[i];
                for (value, pivot_value) in a[k].iter_mut().zip(pivot).skip(i) {
                    *value -= d * pivot_value;
                }
                b[k] -= d * b[i];
            }
        }
    }
    b
}
fn rgb_xyz(p: [[f64; 2]; 3]) -> [[f64; 3]; 3] {
    let mut m = [[0.; 3]; 3];
    for c in 0..3 {
        m[0][c] = p[c][0] / p[c][1];
        m[1][c] = 1.;
        m[2][c] = (1. - p[c][0] - p[c][1]) / p[c][1];
    }
    let s = solve(m, [0.3127 / 0.329, 1., (1. - 0.3127 - 0.329) / 0.329]);
    for row in &mut m {
        for c in 0..3 {
            row[c] *= s[c];
        }
    }
    m
}
fn working(v: [f64; 3]) -> [f64; 3] {
    static MATRIX: OnceLock<[[f64; 3]; 3]> = OnceLock::new();
    let m = MATRIX.get_or_init(|| {
        let a = rgb_xyz([[0.64, 0.33], [0.30, 0.60], [0.15, 0.06]]);
        let b = rgb_xyz([[0.708, 0.292], [0.170, 0.797], [0.131, 0.046]]);
        let cols: [[f64; 3]; 3] = std::array::from_fn(|c| solve(b, [a[0][c], a[1][c], a[2][c]]));
        std::array::from_fn(|r| std::array::from_fn(|c| cols[c][r]))
    });
    m.map(|row| (0..3).map(|c| row[c] * v[c]).sum())
}
fn inverse(v: f64) -> f64 {
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}
fn snapshot(i: ImportedDocument, ev: f32) -> DocumentSnapshot {
    let mut document = Document::new(i.initial, i.sources, HistoryLimits::default()).unwrap();
    let layer = document.snapshot().state.roots()[0];
    document
        .apply(
            document.revision(),
            EditCommand::SetOperation {
                layer,
                at: 0,
                operation: Operation::new(OperationKind::Exposure { ev }).unwrap(),
            },
        )
        .unwrap();
    document.snapshot()
}
fn output(s: &DocumentSnapshot, f: ExportFormat) -> Vec<u8> {
    let mut o = Cursor::new(Vec::new());
    export(
        s,
        &mut o,
        &ExportSettings {
            format: f,
            metadata: MetadataPolicy::StripAll,
            limits: limits(),
        },
        &Renderer::cpu(limits()),
        &CancelToken::default(),
    )
    .unwrap();
    o.into_inner()
}
fn ffmpeg(b: &[u8], name: &str, pix: &str) -> Vec<f32> {
    let p = temp(name);
    fs::write(&p, b).unwrap();
    floats(&run(Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(p)
        .args([
            "-f", "rawvideo", "-pix_fmt", pix, "-threads", "1", "-",
        ])))
}
fn typed_hash(kind: &[u8], bytes: &[u8]) -> ContentHash {
    let mut h = Sha256::new();
    h.update((kind.len() as u64).to_le_bytes());
    h.update(kind);
    h.update(bytes);
    ContentHash(h.finalize().into())
}
fn source_frame(i: &ImportedDocument) -> LinearFrame {
    i.sources
        .assemble(i.initial.source(), &limits(), &CancelToken::default())
        .unwrap()
}
fn original(i: &ImportedDocument, store: &MemoryBlobStore, b: &[u8]) {
    let r = i.sources.record(i.initial.source()).unwrap();
    let mut retained = Vec::new();
    store
        .open(r.original().expect("imported original"))
        .unwrap()
        .read_to_end(&mut retained)
        .unwrap();
    assert_eq!(retained, b);
    assert_eq!(r.original(), Some(typed_hash(b"original-v1", b)));
    let frame = source_frame(i);
    for entry in r.tiles() {
        let mut bytes = Vec::new();
        store
            .open(entry.hash)
            .unwrap()
            .read_to_end(&mut bytes)
            .unwrap();
        let mut expected = b"VLYSTILE".to_vec();
        expected.extend(1u16.to_le_bytes());
        expected.extend(entry.width.to_le_bytes());
        expected.extend(entry.height.to_le_bytes());
        expected.extend([4, 1]);
        for y in 0..u32::from(entry.height) {
            for x in 0..u32::from(entry.width) {
                let at = (((entry.coord.y * 256 + y) * r.width() + entry.coord.x * 256 + x) * 4)
                    as usize;
                for sample in &frame.pixels()[at..at + 4] {
                    expected.extend(sample.to_le_bytes());
                }
            }
        }
        assert_eq!(bytes, expected);
        assert_eq!(entry.hash, ContentHash(Sha256::digest(&expected).into()));
    }
}

#[test]
fn tiff_formula_public_import_and_independent_16bit_export() {
    let b = data("images/ramp16.tiff");
    let store = MemoryBlobStore::default();
    let i = read(&b, &options(ProfilePolicy::HonorEmbedded), &store).unwrap();
    original(&i, &store, &b);
    assert!(i
        .warnings
        .iter()
        .any(|warning| warning.contains("untagged photograph explicitly defaulted to sRGB")));
    let frame = source_frame(&i);
    let p = frame.pixels();
    for (j, p) in p.chunks_exact(4).enumerate() {
        let v = [127 * j, 65535 - 127 * j, (313 * j) % 65536];
        let expected = working(v.map(|v| inverse(v as f64 / 65535.)));
        for c in 0..3 {
            near(p[c], expected[c], 3e-7);
        }
        near(p[3], ((197 * j) % 65536) as f64 / 65535., 5e-8);
    }
    let out = output(
        &snapshot(i, 0.),
        ExportFormat::Tiff16 {
            space: RgbSpace::Srgb,
        },
    );
    let path = temp("export-ramp.tiff");
    fs::write(&path, out).unwrap();
    let raw = run(Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(path)
        .args([
            "-f", "rawvideo", "-pix_fmt", "rgba64le", "-threads", "1", "-",
        ]));
    assert_eq!(raw.len(), 512 * 8);
    let mut distinct = std::collections::HashSet::new();
    for (j, p) in raw.chunks_exact(8).enumerate() {
        let want = [
            127 * j,
            65535 - 127 * j,
            (313 * j) % 65536,
            (197 * j) % 65536,
        ];
        for (c, v) in p.chunks_exact(2).enumerate() {
            let actual = u16::from_le_bytes(v.try_into().unwrap());
            assert!(
                (actual as i32 - want[c] as i32).abs() <= 1,
                "sample {j}/{c}"
            );
            if c == 0 {
                distinct.insert(actual);
            }
        }
    }
    assert_eq!(distinct.len(), 512);
    assert!(distinct.iter().any(|v| v % 257 != 0));
    println!("TIFF: all 2048 input/output samples; 512 distinct red codes, export rgba64le");
}
#[test]
fn exr_all_signed_extended_and_alpha_survive_float_export() {
    let b = data("images/signed-float.exr");
    let store = MemoryBlobStore::default();
    let i = read(
        &b,
        &options(ProfilePolicy::Assign(RgbSpace::LinearRec2020)),
        &store,
    )
    .unwrap();
    original(&i, &store, &b);
    let frame = source_frame(&i);
    let p = frame.pixels();
    for (j, p) in p.chunks_exact(4).enumerate() {
        let x = (j % 8) as f64;
        let e = [(x - 2.) / 4., x / 4., 2. - x / 4., (j % 4) as f64 / 4.];
        for c in 0..4 {
            near(p[c], e[c], 0.);
        }
    }
    let s = snapshot(i, 1.);
    let out = ffmpeg(
        &output(&s, ExportFormat::ExrFloat),
        "float-export.exr",
        "gbrapf32le",
    );
    assert_eq!(out.len(), 128);
    // ffmpeg planar order is G,B,R,A. Hidden RGB is archival in this P0b path.
    for j in 0..32 {
        let x = (j % 8) as f64;
        let e = [x / 2., 4. - x / 2., (x - 2.) / 2., (j % 4) as f64 / 4.];
        for c in 0..4 {
            near(out[c * 32 + j], e[c], 1e-6);
        }
    }
    println!(
        "EXR: all 128 samples, signed/extended RGB, fractional/zero alpha, +1 EV FLOAT export"
    );
}
#[test]
fn real_cameras_match_direct_developed_rgb16_and_exposure_once() {
    for (camera, name) in [
        ("nikon-d70s-bayer.nef", "nikon"),
        ("fujifilm-xe1-xtrans.raf", "fuji"),
    ] {
        let path = root().join("fixtures/raw").join(camera);
        let b = fs::read(&path).unwrap();
        let r = native("raw", &path, &format!("{name}.rgb16"));
        let (w, h) = (word(&r, 0), word(&r, 4));
        let reference: Vec<u16> = r[8..]
            .chunks_exact(2)
            .map(|v| u16::from_le_bytes(v.try_into().unwrap()))
            .collect();
        let resources = limits().resources().clone();
        let prior_cpu = resources.cpu.used();
        let prior_scratch = resources.scratch.used();
        let (aw, ah, actual, _) = raw::develop_rgb16(&b, &limits()).unwrap();
        assert!(resources.cpu.used() >= prior_cpu + actual.len() * 2);
        assert_eq!(resources.scratch.used(), prior_scratch);
        assert_eq!((aw, ah), (w, h));
        assert_eq!(&*actual, reference, "all developed RGB16 samples {camera}");
        drop(actual);
        assert_eq!(resources.cpu.used(), prior_cpu);
        let distinct: std::collections::HashSet<_> = reference.iter().copied().collect();
        assert!(distinct.len() > 256);
        assert!(reference.iter().any(|v| v % 257 != 0));
        let mut o = options(ProfilePolicy::HonorEmbedded);
        o.raw.exposure_ev = 1.;
        let store = MemoryBlobStore::default();
        let i = read(&b, &o, &store).unwrap();
        original(&i, &store, &b);
        let record = i.sources.record(i.initial.source()).unwrap();
        assert_eq!(record.typed_provenance().orientation, 1);
        assert_eq!(record.typed_provenance().warnings, i.warnings);
        assert!(record.typed_provenance().input_profile.is_some());
        assert!(record.typed_provenance().decode.as_ref().unwrap().version > 0);
        for text in [
            "output_bps=16",
            "gamma=1,1",
            "no_auto_bright=1",
            "exp_correc=0",
            "highlight=3",
            "user_qual=3",
            "RGB16 quantization",
            "EV=1 applied once",
        ] {
            assert!(record.provenance().contains(text), "{text}");
        }
        // Every float sample, not only a few representative pixels.
        let frame = source_frame(&i);
        for (p, v) in frame
            .pixels()
            .chunks_exact(4)
            .zip(reference.chunks_exact(3))
        {
            let e = working([
                v[0] as f64 / 65535.,
                v[1] as f64 / 65535.,
                v[2] as f64 / 65535.,
            ]);
            for c in 0..3 {
                near(p[c], e[c] * 2., 3e-7);
            }
            assert_eq!(p[3], 1.);
        }
        println!("{camera}: {w}x{h}, {} RGB16 samples exact; {} distinct codes; all float RGB +1 EV/alpha/provenance/original checked",reference.len(),distinct.len());
    }
}
fn compare_heif(path: &std::path::Path, tag: &str, transfer15: bool) {
    let b = fs::read(path).unwrap();
    let imported = read(
        &b,
        &options(ProfilePolicy::HonorEmbedded),
        &MemoryBlobStore::default(),
    )
    .unwrap();
    let r = native("heif", path, &format!("{tag}.rgba16"));
    let (tile, obs) = heif::decode(&b, &limits()).unwrap();
    assert_eq!(
        (tile.width(), tile.height(), obs.depth),
        (word(&r, 0), word(&r, 4), word(&r, 8))
    );
    assert!(obs.alpha);
    assert_eq!(source_frame(&imported).pixels(), tile.pixels());
    if transfer15 {
        assert_eq!(obs.transfer, 15);
    }
    let scale = ((1 << obs.depth) - 1) as f64;
    let samples: Vec<u16> = r[12..]
        .chunks_exact(2)
        .map(|v| u16::from_le_bytes(v.try_into().unwrap()))
        .collect();
    for (p, v) in tile.pixels().chunks_exact(4).zip(samples.chunks_exact(4)) {
        let rgb = [v[0], v[1], v[2]].map(|v| {
            let x = v as f64 / scale;
            if transfer15 {
                if x < 4.5 * 0.0181 {
                    x / 4.5
                } else {
                    ((x + 0.0993) / 1.0993).powf(1. / 0.45)
                }
            } else {
                inverse(x)
            }
        });
        let e = if obs.primaries == 9 {
            rgb
        } else {
            working(rgb)
        };
        for c in 0..3 {
            near(p[c], e[c], 4e-7);
        }
        near(p[3], v[3] as f64 / scale, 6e-8);
    }
    println!("{tag}: {obs:?}; every decoded RGB/alpha sample matched independent codes + inverse transfer");
}
#[test]
fn heif_actual_pixels_depth_alpha_and_reference_encoded_transfer15() {
    for name in ["ramp10.heic", "ramp10.avif"] {
        compare_heif(&root().join("fixtures/images").join(name), name, false);
    }
    let p = temp("reference-transfer15.avif");
    let o = run(
        Command::new("/tmp/visualysium-reference-tools/usr/bin/heif-enc")
            .args([
                "-A",
                "-b",
                "10",
                "-q",
                "90",
                "-p",
                "threads=1",
                "--colour_primaries",
                "9",
                "--transfer_characteristic",
                "15",
                "--matrix_coefficients",
                "9",
                "-o",
            ])
            .arg(&p)
            .arg(root().join("fixtures/images/ramp16.png")),
    );
    println!("{}", String::from_utf8_lossy(&o));
    compare_heif(&p, "transfer15", true);
}
fn encode_case(av1: bool, depth: u32) {
    let store = MemoryBlobStore::default();
    let i = read(
        &data("images/ramp16.tiff"),
        &options(ProfilePolicy::HonorEmbedded),
        &store,
    )
    .unwrap();
    let s = snapshot(i, 0.);
    let mut out = Cursor::new(Vec::new());
    let result = export(
        &s,
        &mut out,
        &ExportSettings {
            format: ExportFormat::Heif { av1, depth },
            metadata: MetadataPolicy::StripAll,
            limits: limits(),
        },
        &Renderer::cpu(limits()),
        &CancelToken::default(),
    );
    // Required rows fail visibly if plugins or requested depth do not work.
    let receipt = result.unwrap_or_else(|e| panic!("encode av1={av1} depth={depth}: {e}"));
    let name = format!("encoded-{av1}-{depth}.heif");
    let p = temp(&name);
    fs::write(&p, out.into_inner()).unwrap();
    let r = native("heif", &p, &format!("{name}.rgba"));
    assert_eq!(word(&r, 8), depth);
    assert_eq!((word(&r, 0), word(&r, 4)), (32, 16));
    let samples: Vec<u16> = r[12..]
        .chunks_exact(2)
        .map(|v| u16::from_le_bytes(v.try_into().unwrap()))
        .collect();
    assert_eq!(samples.len(), 2048);
    let scale = ((1 << depth) - 1) as f64;
    // Codec lossless mode still performs YCbCr/chroma conversion. Compare every code
    // to a separate CLI encoding of the mathematically derived exact encoder input.
    // Measure the input/output RGB loss separately; no fidelity acceptance is implied.
    let mut max: f64 = 0.;
    for (j, p) in samples.chunks_exact(4).enumerate() {
        let e = [
            127 * j,
            65535 - 127 * j,
            (313 * j) % 65536,
            (197 * j) % 65536,
        ];
        for c in 0..3 {
            max = max.max((p[c] as f64 / scale - e[c] as f64 / 65535.).abs());
        }
        assert!((p[3] as f64 / scale - e[3] as f64 / 65535.).abs() <= 1. / scale);
    }
    static REFERENCES: OnceLock<()> = OnceLock::new();
    REFERENCES.get_or_init(|| {
        run(Command::new("python3")
            .arg(root().join("tests/acceptance/reference_encode.py"))
            .arg("--run-dir")
            .arg(run_dir())
            .arg("--reference-binary")
            .arg(reference())
            .arg("--output")
            .arg(temp("encoder-reference.json")));
    });
    let reference_path = temp(&format!(
        "ref-{av1_title}-{depth}.heif.rgba",
        av1_title = if av1 { "True" } else { "False" }
    ));
    let reference = fs::read(reference_path).unwrap();
    assert_eq!(
        r, reference,
        "all independently encoded/decoded samples must match exact mathematical encoder codes"
    );
    println!(
        "encode av1={av1} requested={depth} actual={} encoder={} max encoded RGB error={max}",
        word(&r, 8),
        receipt.detail
    );
}
#[test]
fn encode_heic8() {
    encode_case(false, 8);
}
#[test]
fn encode_heic10() {
    encode_case(false, 10);
}
#[test]
fn encode_avif8() {
    encode_case(true, 8);
}
#[test]
fn encode_avif10() {
    encode_case(true, 10);
}
#[test]
fn lcms_direct_float_profile_proof_intents_and_extended_matrix_route() {
    let profile = data("icc/linear-rec2020.icc");
    let srgb = icc::rgb_profile(RgbSpace::Srgb).unwrap();
    let srgb_path = temp("srgb.icc");
    fs::write(&srgb_path, &srgb).unwrap();
    let samples = [
        [0., 0., 0.],
        [1., 1., 1.],
        [0.18; 3],
        [0.7, 0.2, 0.1],
        [0.2, 0.4, 0.6],
        [-0.1, 0.2, 1.5],
    ];
    let p = temp("icc-input.f32");
    fs::write(
        &p,
        samples
            .iter()
            .flatten()
            .flat_map(|v: &f32| v.to_le_bytes())
            .collect::<Vec<_>>(),
    )
    .unwrap();
    for intent in [
        RenderingIntent::Perceptual,
        RenderingIntent::Relative,
        RenderingIntent::Saturation,
        RenderingIntent::Absolute,
    ] {
        for proof in [false, true] {
            let path = temp("icc-reference.f32");
            run(Command::new(reference())
                .arg("icc")
                .arg(&p)
                .arg(&path)
                .arg(root().join("fixtures/icc/linear-rec2020.icc"))
                .arg((intent as u32).to_string())
                .arg(if proof { "1" } else { "0" })
                .arg(&srgb_path));
            let expected = floats(&fs::read(path).unwrap());
            let spec = ColourTransformSpec {
                input: profile.clone().into(),
                output: srgb.to_vec().into(),
                proof: proof.then(|| srgb.to_vec().into()),
                intent,
                proof_intent: RenderingIntent::Absolute,
                black_point_compensation: true,
            };
            let actual = icc::transform_float(&spec, &samples).unwrap();
            for (a, e) in actual.iter().flatten().zip(expected) {
                near(*a, e as f64, 1e-6);
            }
            let lut = compile_colour(&spec).unwrap();
            for p in &samples[..5] {
                let direct = icc::transform_float(&spec, &[*p]).unwrap();
                let value = lut.evaluate(*p).unwrap();
                let (mean, max) = icc::compare_delta_e(&srgb, &direct, &[value]).unwrap();
                assert!(mean <= 1. && max <= 2.);
            }
            assert!(lut.evaluate(samples[5]).is_err());
            if !proof && intent == RenderingIntent::Relative {
                assert!(actual[5].iter().any(|v| *v > 1.));
                assert!(actual[5].iter().any(|v| *v < 0.));
                for value in actual[2] {
                    near(value, 1.055 * 0.18f64.powf(1. / 2.4) - 0.055, 3e-4);
                }
            }
        }
    }
    println!("LCMS direct float/profile/proof: 8 configurations x 6 RGB values, 65-cube SDR checks, extended float route");
}
#[test]
fn errors_limits_and_nonfinite_snapshot_disclosure() {
    let b = data("images/signed-float.exr");
    let store = MemoryBlobStore::default();
    let mut o = options(ProfilePolicy::HonorEmbedded);
    for (name, bytes) in [
        ("tiff", data("images/ramp16.tiff")),
        ("exr", b.clone()),
        ("raw", data("raw/nikon-d70s-bayer.nef")),
        ("heif", data("images/ramp10.avif")),
    ] {
        let mut small = o.clone();
        small.limits = ResourceLimits::new(1, 16, bytes.len()).unwrap();
        assert!(
            matches!(
                read(&bytes, &small, &store),
                Err(FormatError::Core(CoreError::ResourceLimit(_)))
            ),
            "{name} pixel preflight"
        );
        small.limits = ResourceLimits::new(100_000_000, 1_600_000_000, bytes.len() - 1).unwrap();
        assert!(matches!(
            read(&bytes, &small, &store),
            Err(FormatError::Core(CoreError::ResourceLimit(
                LimitKind::InputBytes
            )))
        ));
        assert!(
            read(&bytes[..bytes.len().min(16)], &o, &store).is_err(),
            "{name} truncated"
        );
    }
    let cancel = CancelToken::default();
    cancel.cancel();
    assert!(matches!(
        import(&mut Cursor::new(&b), &o, &store, &cancel),
        Err(FormatError::Core(CoreError::Cancelled))
    ));
    // Frozen EXR is uncompressed: locate first scanline via header framing and offset table.
    let mut at = 8;
    while b[at] != 0 {
        while b[at] != 0 {
            at += 1;
        }
        at += 1;
        while b[at] != 0 {
            at += 1;
        }
        at += 1;
        let n = word(&b, at) as usize;
        at += 4 + n;
    }
    at += 1;
    let line = u64::from_le_bytes(b[at..at + 8].try_into().unwrap()) as usize;
    // Frozen channels are A,B,G,R. First B sample becomes NaN, first R +infinity.
    let mut bad = b.clone();
    bad[line + 8 + 32..line + 8 + 36].copy_from_slice(&f32::NAN.to_le_bytes());
    bad[line + 8 + 96..line + 8 + 100].copy_from_slice(&f32::INFINITY.to_le_bytes());
    assert!(matches!(
        read(&bad, &o, &store),
        Err(FormatError::InvalidData("nonfinite RGB"))
    ));
    o.strict_nonfinite = false;
    let i = read(&bad, &o, &store).unwrap();
    assert_eq!(i.provenance.replaced_nonfinite, 2);
    assert!(i.warnings.iter().any(|v| v.contains("replaced 2")));
    let r = i.sources.record(i.initial.source()).unwrap();
    for text in [
        "replaced_nonfinite=2",
        "replaced 2 nonfinite",
        "untagged EXR assumed linear Rec709",
    ] {
        assert!(r.provenance().contains(text), "{text}");
    }
    let e = working([0., 0., 0.]);
    for (a, e) in source_frame(&i).pixels()[..3].iter().zip(e) {
        near(*a, e, 0.);
    }
    original(&i, &store, &bad);
    let mut alpha = b.clone();
    alpha[line + 8..line + 12].copy_from_slice(&f32::NAN.to_le_bytes());
    assert!(matches!(
        read(&alpha, &o, &store),
        Err(FormatError::InvalidData("EXR alpha"))
    ));
    alpha[line + 8..line + 12].copy_from_slice(&1.5f32.to_le_bytes());
    assert!(matches!(
        read(&alpha, &o, &store),
        Err(FormatError::InvalidData("EXR alpha"))
    ));
    for preview in [false, true] {
        let mut header = vec![0x76, 0x2f, 0x31, 1, 2, 0, 0, 0];
        header.extend(b"evil\0");
        header.extend(if preview {
            b"preview\0".as_slice()
        } else {
            b"string\0".as_slice()
        });
        header.extend((if preview { 8i32 } else { 4096 }).to_le_bytes());
        if preview {
            header.extend(1000u32.to_le_bytes());
            header.extend(1000u32.to_le_bytes());
        }
        o.limits = ResourceLimits::new(1000, 256, 8192).unwrap();
        assert!(matches!(
            read(&header, &o, &store),
            Err(FormatError::Core(CoreError::ResourceLimit(
                LimitKind::BufferBytes
            )))
        ));
    }
    println!("errors: four real formats input/pixel preflight and truncation, cancellation, strict/permissive RGB, NaN/range alpha, attribute/preview budget");
}
#[test]
fn actual_headless_executable_pixels_and_existing_file_protection() {
    let input = root().join("fixtures/images/signed-float.exr");
    let output_path = temp("example.exr");
    let executable = headless_edit();
    run(Command::new(&executable)
        .arg(&input)
        .arg(&output_path)
        .arg("1"));
    let result = ffmpeg(
        &fs::read(&output_path).unwrap(),
        "example-inspect.exr",
        "gbrapf32le",
    );
    for j in 0..32 {
        let x = (j % 8) as f64;
        let e = working([(x - 2.) / 4., x / 4., 2. - x / 4.]);
        for (plane, c) in [(0, 1), (1, 2), (2, 0)] {
            near(result[plane * 32 + j], e[c] * 2., 8e-7);
        }
        near(result[96 + j], (j % 4) as f64 / 4., 0.);
    }
    let before = fs::read(&output_path).unwrap();
    let status = Command::new(&executable)
        .arg(&input)
        .arg(&output_path)
        .arg("1")
        .output()
        .unwrap();
    assert!(!status.status.success());
    assert_eq!(fs::read(&output_path).unwrap(), before);
    let copy = temp("same-file.exr");
    let original = fs::read(&input).unwrap();
    fs::write(&copy, &original).unwrap();
    let status = Command::new(executable)
        .arg(&copy)
        .arg(&copy)
        .arg("1")
        .output()
        .unwrap();
    assert!(!status.status.success());
    assert_eq!(fs::read(copy).unwrap(), original);
    println!("actual headless_edit: all FLOAT output pixels +1 EV, existing output and same input/output reject with byte preservation");
}

#[test]
fn tiff_embedded_profile_and_explicit_assignment_are_distinct() {
    let b = data("images/ramp16.tiff");
    let store = MemoryBlobStore::default();
    let i = read(
        &b,
        &options(ProfilePolicy::Assign(RgbSpace::LinearRec2020)),
        &store,
    )
    .unwrap();
    let out = output(
        &snapshot(i, 0.),
        ExportFormat::Tiff16 {
            space: RgbSpace::LinearRec2020,
        },
    );
    let honored = read(&out, &options(ProfilePolicy::HonorEmbedded), &store).unwrap();
    let assigned = read(
        &out,
        &options(ProfilePolicy::Assign(RgbSpace::Srgb)),
        &store,
    )
    .unwrap();
    let hp = honored.sources.record(honored.initial.source()).unwrap();
    let ap = assigned.sources.record(assigned.initial.source()).unwrap();
    assert!(hp.provenance().contains("embedded ICC via LCMS float"));
    assert!(ap.provenance().contains("assigned Srgb"));
    let hf = source_frame(&honored);
    let af = source_frame(&assigned);
    for (j, (h, a)) in hf
        .pixels()
        .chunks_exact(4)
        .zip(af.pixels().chunks_exact(4))
        .enumerate()
    {
        let codes = [127 * j, 65535 - 127 * j, 313 * j % 65536];
        let expected = working(codes.map(|v| inverse(v as f64 / 65535.)));
        for c in 0..3 {
            near(h[c], codes[c] as f64 / 65535., 3e-4);
            near(a[c], expected[c], 3e-7);
        }
        assert_eq!(h[3], a[3]);
    }
}

#[test]
fn actual_headless_tiff_executable_preserves_all_linear_float_samples() {
    let input = root().join("fixtures/images/ramp16.tiff");
    let output_path = temp("example-tiff.exr");
    run(Command::new(headless_edit())
        .arg(input)
        .arg(&output_path)
        .arg("1"));
    let pixels = ffmpeg(
        &fs::read(output_path).unwrap(),
        "example-tiff-inspect.exr",
        "gbrapf32le",
    );
    assert_eq!(pixels.len(), 2048);
    for j in 0..512 {
        let expected = working(
            [127 * j, 65535 - 127 * j, (313 * j) % 65536].map(|v| inverse(v as f64 / 65535.)),
        );
        for (plane, c) in [(0, 1), (1, 2), (2, 0)] {
            near(pixels[plane * 512 + j], expected[c] * 2., 8e-7);
        }
        near(pixels[1536 + j], ((197 * j) % 65536) as f64 / 65535., 5e-8);
    }
}
