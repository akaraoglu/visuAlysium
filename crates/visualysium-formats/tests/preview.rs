//! Developer-owned convenience-preview contract tests.
use std::io::{Cursor, Read, Seek, SeekFrom};
use visualysium_core::*;
use visualysium_formats::*;

fn data(name: &str) -> Vec<u8> {
    std::fs::read(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/data/common-raster")
            .join(name),
    )
    .unwrap()
}
fn load(name: &str, edge: u32, policy: ProfilePolicy) -> RasterPreview {
    preview(
        &mut Cursor::new(data(name)),
        &policy,
        &ResourceLimits::default(),
        edge,
        &CancelToken::default(),
    )
    .unwrap()
}
fn close(a: &[f32], b: &[f32], epsilon: f32) {
    assert_eq!(a.len(), b.len());
    for (a, b) in a.iter().zip(b) {
        assert!((a - b).abs() <= epsilon, "{a} != {b}");
    }
}

#[test]
fn original_oriented_dimensions_no_upscale_and_known_samples() {
    let expected = [
        [10, 20, 30, 40, 50, 60],
        [20, 10, 40, 30, 60, 50],
        [60, 50, 40, 30, 20, 10],
        [50, 60, 30, 40, 10, 20],
        [10, 30, 50, 20, 40, 60],
        [50, 30, 10, 60, 40, 20],
        [60, 40, 20, 50, 30, 10],
        [20, 40, 60, 10, 30, 50],
    ];
    for o in 1..=8 {
        let p = load(
            &format!("orientation{o}.png"),
            256,
            ProfilePolicy::Assign(RgbSpace::LinearRec2020),
        );
        let dimensions = if o >= 5 { [3, 2] } else { [2, 3] };
        assert_eq!(p.original_dimensions, dimensions);
        assert_eq!([p.frame.width(), p.frame.height()], dimensions);
        for (pixel, value) in p.frame.pixels().chunks_exact(4).zip(expected[o - 1]) {
            close(
                pixel,
                &[
                    value as f32 / 255.,
                    value as f32 / 255.,
                    value as f32 / 255.,
                    1.,
                ],
                1e-7,
            );
        }
    }
    let p = load(
        "pattern-oriented.jpg",
        256,
        ProfilePolicy::Assign(RgbSpace::LinearRec2020),
    );
    assert_eq!(p.original_dimensions, [3, 2]);
    assert_eq!([p.frame.width(), p.frame.height()], [3, 2]);
}

#[test]
fn reduction_averages_linear_premultiplied_colour_and_returns_straight_alpha() {
    // Red is fully transparent; green has alpha 128/255. Red must not bleed.
    let p = load(
        "palette1.png",
        1,
        ProfilePolicy::Assign(RgbSpace::LinearRec2020),
    );
    assert_eq!(p.original_dimensions, [2, 1]);
    assert_eq!([p.frame.width(), p.frame.height()], [1, 1]);
    close(p.frame.pixels(), &[0., 1., 0., 64. / 255.], 1e-7);
    let p = load(
        "rgba16.png",
        256,
        ProfilePolicy::Assign(RgbSpace::LinearRec2020),
    );
    close(
        p.frame.pixels(),
        &[12345., 23456., 45678., 32769., 1., 257., 65534., 65535.].map(|v| v / 65535.),
        1e-7,
    );
    let associated = load(
        "associated16.tiff",
        256,
        ProfilePolicy::Assign(RgbSpace::LinearRec2020),
    );
    close(
        associated.frame.pixels(),
        &[0.25, 0.125, 0.0625, 32768. / 65535., 0., 0., 0., 0.],
        1e-7,
    );
}

#[test]
fn embedded_icc_default_warning_and_typed_unsupported_colour_match_import() {
    for name in ["tagged16.png", "tagged16.tiff", "tagged.jpg"] {
        let p = load(name, 256, ProfilePolicy::HonorEmbedded);
        assert!(p.warnings.is_empty());
        assert!(p.provenance.detail.contains("embedded ICC"));
        let encoded = load(name, 256, ProfilePolicy::Assign(RgbSpace::LinearRec2020));
        for (input, actual) in encoded
            .frame
            .pixels()
            .chunks_exact(4)
            .zip(p.frame.pixels().chunks_exact(4))
        {
            close(
                actual,
                &[
                    0.6274039 * input[0] + 0.329283 * input[1] + 0.0433131 * input[2],
                    0.0690973 * input[0] + 0.9195404 * input[1] + 0.0113623 * input[2],
                    0.0163914 * input[0] + 0.0880133 * input[1] + 0.8955953 * input[2],
                    input[3],
                ],
                0.0002,
            );
        }
    }
    for name in ["gray-tagged.png", "gray-tagged.tiff", "gray-tagged.jpg"] {
        let p = load(name, 256, ProfilePolicy::HonorEmbedded);
        for (i, pixel) in p.frame.pixels().chunks_exact(4).enumerate() {
            let code: f32 = if name.ends_with("jpg") {
                128. / 255.
            } else if i == 0 {
                12345. / 65535.
            } else {
                45678. / 65535.
            };
            let expected = code.powf(2.2);
            close(pixel, &[expected, expected, expected, 1.], 0.0002);
        }
    }
    let p = load("baseline.jpg", 256, ProfilePolicy::ExplicitDefaultSRgb);
    assert_eq!(p.warnings.len(), 1);
    assert!(p.warnings[0].contains("defaulted to sRGB"));
    assert!(!p.warnings[0].contains("source retained"));
    assert!(matches!(
        preview(
            &mut Cursor::new(data("cmyk.jpg")),
            &ProfilePolicy::ExplicitDefaultSRgb,
            &ResourceLimits::default(),
            256,
            &CancelToken::default()
        ),
        Err(FormatError::Unsupported(_))
    ));
}

#[test]
fn native_jpeg_reduction_still_admits_full_source_and_preserves_known_constant() {
    let p = load(
        "baseline.jpg",
        1,
        ProfilePolicy::Assign(RgbSpace::LinearRec2020),
    );
    assert_eq!(p.original_dimensions, [8, 8]);
    assert_eq!([p.frame.width(), p.frame.height()], [1, 1]);
    assert!(p.provenance.detail.contains("native scale 1/8"));
    let full = load(
        "baseline.jpg",
        256,
        ProfilePolicy::Assign(RgbSpace::LinearRec2020),
    );
    close(p.frame.pixels(), &full.frame.pixels()[..4], 1. / 255.);
    for name in ["baseline.jpg", "rgba16.png", "rgb16.tiff"] {
        let limits = ResourceLimits::new(1, 1_000_000, 1_000_000)
            .unwrap()
            .with_resources(limits::Resources::new(1_000_000, 64_000_000, 1, 1).unwrap());
        assert!(matches!(
            preview(
                &mut Cursor::new(data(name)),
                &ProfilePolicy::ExplicitDefaultSRgb,
                &limits,
                1,
                &CancelToken::default()
            ),
            Err(FormatError::Core(CoreError::ResourceLimit(_)))
        ));
        assert_eq!(limits.resources().cpu.used(), 0);
        assert_eq!(limits.resources().scratch.used(), 0);
    }
}

#[test]
fn unsupported_content_cancel_limits_and_owned_output_release_resources() {
    let limits = ResourceLimits::default()
        .with_resources(limits::Resources::new(64_000_000, 64_000_000, 1, 1).unwrap());
    for bytes in [
        b"FUJIFILM renamed RAW".as_slice(),
        b"\x76\x2f\x31\x01 renamed EXR",
        b"\0\0\0\x18ftypheic renamed HEIF",
    ] {
        assert!(matches!(
            preview(
                &mut Cursor::new(bytes),
                &ProfilePolicy::ExplicitDefaultSRgb,
                &limits,
                256,
                &CancelToken::default()
            ),
            Err(FormatError::Unsupported(_))
        ));
        assert_eq!(limits.resources().scratch.used(), 0);
    }
    for edge in [0, 257, u32::MAX] {
        assert!(preview(
            &mut Cursor::new(data("baseline.jpg")),
            &ProfilePolicy::ExplicitDefaultSRgb,
            &limits,
            edge,
            &CancelToken::default()
        )
        .is_err());
    }
    let p = preview(
        &mut Cursor::new(data("rgba16.png")),
        &ProfilePolicy::ExplicitDefaultSRgb,
        &limits,
        1,
        &CancelToken::default(),
    )
    .unwrap();
    assert_eq!(limits.resources().cpu.used(), 16);
    assert_eq!(limits.resources().scratch.used(), 0);
    drop(p);
    assert_eq!(limits.resources().cpu.used(), 0);
    let cancel = CancelToken::default();
    cancel.cancel();
    assert!(matches!(
        preview(
            &mut Cursor::new(data("baseline.jpg")),
            &ProfilePolicy::ExplicitDefaultSRgb,
            &limits,
            256,
            &cancel
        ),
        Err(FormatError::Core(CoreError::Cancelled))
    ));
    let tiny_input = ResourceLimits::new(1000, 1_000_000, 8)
        .unwrap()
        .with_resources(limits::Resources::new(1_000_000, 1_000_000, 1, 1).unwrap());
    assert!(matches!(
        preview(
            &mut Cursor::new(data("baseline.jpg")),
            &ProfilePolicy::ExplicitDefaultSRgb,
            &tiny_input,
            1,
            &CancelToken::default()
        ),
        Err(FormatError::Core(CoreError::ResourceLimit(
            LimitKind::InputBytes
        )))
    ));
    assert_eq!(tiny_input.resources().cpu.used(), 0);
    assert_eq!(tiny_input.resources().scratch.used(), 0);
}

struct CancelOnRead {
    input: Cursor<Vec<u8>>,
    cancel: CancelToken,
    reads: usize,
}
impl Read for CancelOnRead {
    fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
        self.reads += 1;
        self.cancel.cancel();
        self.input.read(bytes)
    }
}
impl Seek for CancelOnRead {
    fn seek(&mut self, at: SeekFrom) -> std::io::Result<u64> {
        self.input.seek(at)
    }
}
#[test]
fn caller_token_covers_the_single_input_read_without_an_uncancellable_probe() {
    let limits = ResourceLimits::default()
        .with_resources(limits::Resources::new(64_000_000, 64_000_000, 1, 1).unwrap());
    let cancel = CancelToken::default();
    let mut input = CancelOnRead {
        input: Cursor::new(data("baseline.jpg")),
        cancel: cancel.clone(),
        reads: 0,
    };
    assert!(matches!(
        preview(
            &mut input,
            &ProfilePolicy::ExplicitDefaultSRgb,
            &limits,
            256,
            &cancel
        ),
        Err(FormatError::Core(CoreError::Cancelled))
    ));
    assert_eq!(input.reads, 1);
    assert_eq!(limits.resources().cpu.used(), 0);
    assert_eq!(limits.resources().scratch.used(), 0);
}
