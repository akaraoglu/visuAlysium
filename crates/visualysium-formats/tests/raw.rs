use std::{collections::HashSet, path::PathBuf, process::Command};
use visualysium_core::*;
use visualysium_formats::raw::*;
use visualysium_formats::{import, metadata::MetadataPolicy, ImportOptions, ProfilePolicy};
fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}
#[test]
fn both_real_cameras_match_direct_libraw_rgb16_reference() {
    let limits = ResourceLimits::new(100_000_000, 1_600_000_000, 512_000_000).unwrap();
    let flags = Command::new("pkg-config")
        .args(["--cflags", "--libs", "libraw"])
        .output()
        .unwrap();
    assert!(flags.status.success());
    let binary = std::env::temp_dir().join(format!("t007-reference-raw-{}", std::process::id()));
    let built = Command::new("c++")
        .arg("-std=c++17")
        .arg(root().join("crates/visualysium-formats/native/reference_raw.cpp"))
        .args(String::from_utf8(flags.stdout).unwrap().split_whitespace())
        .args(["-o"])
        .arg(&binary)
        .output()
        .unwrap();
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    for name in ["nikon-d70s-bayer.nef", "fujifilm-xe1-xtrans.raf"] {
        let path = root().join("fixtures/raw").join(name);
        let bytes = std::fs::read(&path).unwrap();
        let (w, h, rgb, fallback) = develop_rgb16(&bytes, &limits).unwrap();
        let reference = Command::new(&binary)
            .arg(&path)
            .env("OMP_NUM_THREADS", "1")
            .output()
            .unwrap();
        assert!(
            reference.status.success(),
            "{name}: {}",
            String::from_utf8_lossy(&reference.stderr)
        );
        assert_eq!(reference.stdout.len(), rgb.len() * 2);
        for (actual, expected) in rgb.iter().zip(reference.stdout.chunks_exact(2)) {
            assert_eq!(*actual, u16::from_ne_bytes(expected.try_into().unwrap()));
        }
        let codes: HashSet<_> = rgb.iter().copied().collect();
        assert!(codes.len() > 256);
        assert!(codes.iter().any(|v| v % 257 != 0));
        let blobs = MemoryBlobStore::default();
        let document = import(
            &mut std::io::Cursor::new(&bytes),
            &ImportOptions {
                limits: limits.clone(),
                profile_policy: ProfilePolicy::HonorEmbedded,
                raw: RawSettings::default(),
                metadata: MetadataPolicy::Keep,
                strict_nonfinite: true,
            },
            &blobs,
            &CancelToken::default(),
        )
        .unwrap();
        let record = document.sources.record(document.initial.source()).unwrap();
        let tile = document
            .sources
            .assemble(document.initial.source(), &limits, &CancelToken::default())
            .unwrap();
        let provenance = &document.provenance.detail;
        let mut retained = Vec::new();
        std::io::Read::read_to_end(
            &mut blobs.open(record.original().unwrap()).unwrap(),
            &mut retained,
        )
        .unwrap();
        assert_eq!(retained, bytes);
        for (p, rgb) in tile.pixels().chunks_exact(4).zip(rgb.chunks_exact(3)) {
            let expected = to_working(
                [
                    rgb[0] as f32 / 65535.0,
                    rgb[1] as f32 / 65535.0,
                    rgb[2] as f32 / 65535.0,
                ],
                RgbSpace::LinearRec709,
            );
            assert_eq!(&p[..3], expected);
            assert_eq!(p[3], 1.0);
        }
        println!("{name}: {w}x{h} RGB16, {} distinct codes, daylight fallback={fallback}; all channels bit-exact against independent direct LibRaw; {provenance}",codes.len());
    }
    std::fs::remove_file(binary).unwrap();
}
#[test]
fn synthetic_rgb16_normalization_has_no_eight_bit_intermediate() {
    let limits = ResourceLimits::new(65536, 65536 * 16, 65536 * 16).unwrap();
    let channels: Vec<_> = (0u16..=65535).flat_map(|v| [v, v, v]).collect();
    extern "C" {
        fn vy_raw_copy_rgb16(data: *const u8, length: usize, output: *mut u16, count: usize)
            -> i32;
    }
    let bytes: Vec<u8> = channels.iter().flat_map(|v| v.to_ne_bytes()).collect();
    let mut bridged = vec![0u16; channels.len()];
    // SAFETY: synthetic native-endian source bytes and destination are exact checked channel lengths.
    assert_eq!(
        unsafe {
            vy_raw_copy_rgb16(
                bytes.as_ptr(),
                bytes.len(),
                bridged.as_mut_ptr(),
                bridged.len(),
            )
        },
        0
    );
    assert_eq!(bridged, channels);
    let tile = normalize_rgb16(65536, 1, &bridged, 0.0, &limits).unwrap();
    for (v, p) in (0u16..=65535).zip(tile.pixels().chunks_exact(4)) {
        for c in &p[..3] {
            assert!((*c - v as f32 / 65535.0).abs() < 2e-7);
        }
        assert_eq!(p[3], 1.0);
    }
    assert!(normalize_rgb16(65536, 1, &channels[..3], 0.0, &limits).is_err());
    let extended = to_working([-4.0, 2.0, 0.5], RgbSpace::LinearRec709);
    assert!(extended.iter().any(|v| *v < 0.0));
    assert!(extended.iter().any(|v| *v > 1.0));
}
