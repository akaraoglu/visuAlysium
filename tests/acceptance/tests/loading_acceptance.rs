//! Independent external-consumer checks for the read-only loading preview.
use std::io::Cursor;
use visualysium_core::CancelToken;
use visualysium_core::{limits::Resources, ResourceLimits, RgbSpace};
use visualysium_formats::{preview, FormatError, FormatId, ProfilePolicy, RasterPreview};

fn data(name: &str) -> Vec<u8> {
    std::fs::read(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../crates/visualysium-formats/tests/data/common-raster")
            .join(name),
    )
    .unwrap()
}

fn limits() -> ResourceLimits {
    // PNG admits two 16 MiB metadata ceilings plus row work, even for tiny input.
    ResourceLimits::default()
        .with_resources(Resources::new(1_000_000, 64 * 1024 * 1024, 1, 1).unwrap())
}

fn assigned(name: &str, edge: u32, limits: &ResourceLimits) -> RasterPreview {
    preview(
        &mut Cursor::new(data(name)),
        &ProfilePolicy::Assign(RgbSpace::LinearRec2020),
        limits,
        edge,
        &CancelToken::default(),
    )
    .unwrap()
}

#[test]
fn nonsquare_jpeg_reduction_keeps_original_oriented_extent() {
    // Reference RGB header says 2x3; generate.py adds EXIF orientation 6.
    let limits = limits();
    let p = assigned("pattern-oriented.jpg", 2, &limits);
    assert_eq!(p.original_dimensions, [3, 2]);
    assert_eq!([p.frame.width(), p.frame.height()], [2, 1]);
    assert_eq!(p.provenance.format, FormatId::Jpeg);
    // Half-scale rounds the encoded 2x3 extent to 1x2 before rotation.
    assert!(p.provenance.detail.contains("native scale 1/2"));
    assert!(p.frame.pixels().iter().all(|v| v.is_finite()));
    assert!(p.frame.pixels().chunks_exact(4).all(|p| p[3] == 1.));
    assert_eq!(limits.resources().scratch.used(), 0);
    drop(p);
    assert_eq!(limits.resources().cpu.used(), 0);
}

#[test]
fn transparent_16bit_preview_frame_outlives_input_without_upscaling() {
    let limits = limits();
    let frame = {
        let mut input = Cursor::new(data("trns-rgb16.png"));
        let p = preview(
            &mut input,
            &ProfilePolicy::Assign(RgbSpace::LinearRec2020),
            &limits,
            256,
            &CancelToken::default(),
        )
        .unwrap();
        assert_eq!(p.original_dimensions, [2, 1]);
        p.frame
    };
    assert_eq!([frame.width(), frame.height()], [2, 1]);
    // generate.py: tRNS matches only pixel zero; opaque RGB is 1,257,65534.
    assert_eq!(frame.pixels()[3], 0.);
    for (actual, expected) in frame.pixels()[4..]
        .iter()
        .zip([1., 257., 65534., 65535.].map(|v| v / 65535.))
    {
        assert!((actual - expected).abs() <= 1e-7);
    }
    assert_eq!(limits.resources().cpu.used(), 2 * 4 * 4);
    assert_eq!(limits.resources().scratch.used(), 0);
    drop(frame);
    assert_eq!(limits.resources().cpu.used(), 0);
}

#[test]
fn colour_rejection_releases_work_budget_and_preserves_live_output() {
    let limits = limits();
    let retained = assigned("trns-rgb16.png", 256, &limits).frame;
    let before = retained.pixels().to_vec();
    // gamma.png declares gAMA without supported ICC/sRGB; explicit Assign
    // resolves that policy error. Exercise failure after raster decoding.
    assert!(matches!(
        preview(
            &mut Cursor::new(data("gamma.png")),
            &ProfilePolicy::HonorEmbedded,
            &limits,
            256,
            &CancelToken::default()
        ),
        Err(FormatError::Unsupported(_))
    ));
    assert_eq!(limits.resources().cpu.used(), 32);
    assert_eq!(limits.resources().scratch.used(), 0);
    let recovered = assigned("gamma.png", 256, &limits);
    assert_eq!([recovered.frame.width(), recovered.frame.height()], [1, 1]);
    for (actual, expected) in recovered.frame.pixels().iter().zip([128., 64., 32., 255.]) {
        assert!((actual - expected / 255.).abs() <= 1e-7);
    }
    assert_eq!(limits.resources().cpu.used(), 32 + 16);
    drop(recovered);
    assert_eq!(retained.pixels(), before);
    assert_eq!(limits.resources().cpu.used(), 32);
    drop(retained);
    assert_eq!(limits.resources().cpu.used(), 0);
    assert_eq!(limits.resources().scratch.used(), 0);
}
