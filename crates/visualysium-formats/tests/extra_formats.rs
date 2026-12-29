use std::io::Cursor;
use visualysium_core::{
    BlobStore, CancelToken, Document, HistoryLimits, LinearFrame, MemoryBlobStore, Renderer,
    RendererConfig, ResourceLimits, RgbSpace, SourceStore, ValidatedDocumentState,
};
use visualysium_formats::{
    export::{export, export_file, DestinationPolicy, ExportFormat, ExportSettings, RasterDepth},
    import::{
        decode_for_viewing, import, probe, thumbnail_srgb8, FormatId, ImportOptions, ProfilePolicy,
    },
    metadata::MetadataPolicy,
    native_capabilities,
    raw::RawSettings,
};

struct TempDir(std::path::PathBuf);
impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("vy-extra-fmt-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn path(&self) -> &std::path::Path {
        &self.0
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn test_snapshot(
    width: u32,
    height: u32,
    alpha: bool,
) -> (visualysium_core::DocumentSnapshot, Renderer) {
    let limits = ResourceLimits::default();
    let cancel = CancelToken::default();
    let mut pixels = Vec::with_capacity(width as usize * height as usize * 4);
    for y in 0..height {
        for x in 0..width {
            let r = (x as f32 + 0.5) / width as f32;
            let g = (y as f32 + 0.5) / height as f32;
            let b = 0.25;
            let a = if alpha && x < width / 2 && y < height / 2 {
                0.5
            } else {
                1.0
            };
            pixels.extend_from_slice(&[r, g, b, a]);
        }
    }
    let frame = LinearFrame::new(width, height, pixels, &limits).unwrap();
    let store = MemoryBlobStore::memory(64 << 20).unwrap();
    let record =
        visualysium_core::stage_frame(&frame, None, "test".into(), &store, &cancel).unwrap();
    let id = record.id();
    let sources = std::sync::Arc::new(SourceStore::new(vec![record], store.shared()).unwrap());
    let state = ValidatedDocumentState::from_source(id, &sources).unwrap();
    let renderer = Renderer::new(RendererConfig::default(), store.shared(), None).unwrap();
    (
        Document::new(state, sources, HistoryLimits::default())
            .unwrap()
            .snapshot(),
        renderer,
    )
}

fn default_import_options() -> ImportOptions {
    ImportOptions {
        limits: ResourceLimits::default(),
        profile_policy: ProfilePolicy::ExplicitDefaultSRgb,
        raw: RawSettings::default(),
        metadata: MetadataPolicy::StripAll,
        strict_nonfinite: false,
    }
}

fn assert_full_pipeline(bytes: &[u8], expected_format: FormatId, expected_dims: [u32; 2]) {
    let limits = ResourceLimits::default();
    let cancel = CancelToken::default();
    let info = probe(&mut Cursor::new(bytes), &limits).expect("probe");
    assert_eq!(info.format, expected_format);

    let viewing = decode_for_viewing(&mut Cursor::new(bytes), Some(128), &limits, &cancel)
        .expect("decode_for_viewing")
        .expect("viewing raster present");
    assert_eq!(viewing.dimensions, expected_dims);
    let fit = viewing
        .fit_srgb8(64, &limits, &cancel)
        .expect("fit_srgb8")
        .expect("srgb8 fit");
    assert!(fit.dimensions[0] <= 64 && fit.dimensions[1] <= 64);
    assert_eq!(
        fit.rgba.len(),
        fit.dimensions[0] as usize * fit.dimensions[1] as usize * 4
    );

    let thumb = thumbnail_srgb8(&mut Cursor::new(bytes), 64, &limits, &cancel).expect("thumbnail");
    assert_eq!(thumb.source_dimensions, expected_dims);
    assert_eq!(
        thumb.pixels.rgba.len(),
        thumb.pixels.dimensions[0] as usize * thumb.pixels.dimensions[1] as usize * 4
    );

    let store = MemoryBlobStore::memory(64 << 20).unwrap();
    let imported = import(
        &mut Cursor::new(bytes),
        &default_import_options(),
        &store,
        &cancel,
    )
    .expect("import");
    assert_eq!(imported.provenance.format, expected_format);
    assert_eq!(imported.initial.canvas().width, expected_dims[0]);
    assert_eq!(imported.initial.canvas().height, expected_dims[1]);
}

#[test]
fn webp_lossy_and_lossless_roundtrip_and_export_file() {
    let (snap, renderer) = test_snapshot(24, 16, true);
    let cancel = CancelToken::default();

    for (lossless, alpha) in [(false, false), (false, true), (true, true)] {
        let mut out = Cursor::new(Vec::new());
        let receipt = export(
            &snap,
            &mut out,
            &ExportSettings {
                format: ExportFormat::WebP {
                    space: RgbSpace::Srgb,
                    quality: 90,
                    lossless,
                    alpha,
                    matte: [1.0, 1.0, 1.0],
                },
                metadata: MetadataPolicy::StripAll,
                limits: ResourceLimits::default(),
            },
            &renderer,
            &cancel,
        )
        .expect("webp export");
        assert!(receipt.bytes > 12);
        assert_full_pipeline(&out.into_inner(), FormatId::WebP, [24, 16]);
    }

    let dir = TempDir::new();
    let dst = dir.path().join("photo.webp");
    let file_receipt = export_file(
        &snap,
        &dst,
        &DestinationPolicy::Fail,
        &ExportSettings {
            format: ExportFormat::WebP {
                space: RgbSpace::Srgb,
                quality: 85,
                lossless: false,
                alpha: true,
                matte: [1.0, 1.0, 1.0],
            },
            metadata: MetadataPolicy::StripAll,
            limits: ResourceLimits::default(),
        },
        &renderer,
        &cancel,
    )
    .expect("webp export_file");
    assert_eq!(file_receipt.destination, dst);
    let disk = std::fs::read(&dst).unwrap();
    assert_full_pipeline(&disk, FormatId::WebP, [24, 16]);
}

#[test]
fn bmp_24_and_32_roundtrip_and_bgrx_zero_alpha_fix() {
    let (snap, renderer) = test_snapshot(19, 13, true); // non-multiple-of-4 width tests BMP row padding!
    let cancel = CancelToken::default();

    for alpha in [false, true] {
        let mut out = Cursor::new(Vec::new());
        export(
            &snap,
            &mut out,
            &ExportSettings {
                format: ExportFormat::Bmp {
                    space: RgbSpace::Srgb,
                    alpha,
                    matte: [1.0, 1.0, 1.0],
                },
                metadata: MetadataPolicy::StripAll,
                limits: ResourceLimits::default(),
            },
            &renderer,
            &cancel,
        )
        .expect("bmp export");
        let bytes = out.into_inner();
        assert_full_pipeline(&bytes, FormatId::Bmp, [19, 13]);
    }

    // Classic 32-bit BI_RGB BGRX BMP with alpha byte == 0 should decode as opaque (255).
    let mut bgrx = vec![0u8; 54 + 4];
    bgrx[0..2].copy_from_slice(b"BM");
    bgrx[2..6].copy_from_slice(&(58u32).to_le_bytes());
    bgrx[10..14].copy_from_slice(&(54u32).to_le_bytes());
    bgrx[14..18].copy_from_slice(&(40u32).to_le_bytes());
    bgrx[18..22].copy_from_slice(&(1i32).to_le_bytes());
    bgrx[22..26].copy_from_slice(&(-1i32).to_le_bytes()); // top-down
    bgrx[26..28].copy_from_slice(&(1u16).to_le_bytes());
    bgrx[28..30].copy_from_slice(&(32u16).to_le_bytes());
    bgrx[54..58].copy_from_slice(&[0x10, 0x20, 0x30, 0x00]); // B, G, R, X=0
    let limits = ResourceLimits::default();
    let thumb = thumbnail_srgb8(&mut Cursor::new(&bgrx), 16, &limits, &cancel).unwrap();
    assert_eq!(thumb.pixels.rgba, vec![0x30, 0x20, 0x10, 255]);
}

#[test]
fn gif_single_and_multiframe_first_frame_roundtrip() {
    let (snap, renderer) = test_snapshot(20, 14, true);
    let cancel = CancelToken::default();

    let mut out = Cursor::new(Vec::new());
    export(
        &snap,
        &mut out,
        &ExportSettings {
            format: ExportFormat::Gif {
                space: RgbSpace::Srgb,
                matte: [1.0, 1.0, 1.0],
            },
            metadata: MetadataPolicy::StripAll,
            limits: ResourceLimits::default(),
        },
        &renderer,
        &cancel,
    )
    .expect("gif export");
    let bytes = out.into_inner();
    assert!(bytes.starts_with(b"GIF89a"));
    assert_full_pipeline(&bytes, FormatId::Gif, [20, 14]);

    // Multi-frame animated GIF: verify still-image decode renders frame 1 (red, not frame 2 blue).
    let mut anim = Vec::new();
    {
        let mut enc = gif::Encoder::new(&mut anim, 2, 2, &[]).unwrap();
        let mut f1 = vec![
            255, 0, 0, 255, 255, 0, 0, 255, 255, 0, 0, 255, 255, 0, 0, 255,
        ];
        enc.write_frame(&gif::Frame::from_rgba_speed(2, 2, &mut f1, 1))
            .unwrap();
        let mut f2 = vec![
            0, 0, 255, 255, 0, 0, 255, 255, 0, 0, 255, 255, 0, 0, 255, 255,
        ];
        enc.write_frame(&gif::Frame::from_rgba_speed(2, 2, &mut f2, 1))
            .unwrap();
    }
    let limits = ResourceLimits::default();
    let thumb = thumbnail_srgb8(&mut Cursor::new(&anim), 16, &limits, &cancel).unwrap();
    assert_eq!(thumb.source_dimensions, [2, 2]);
    assert!(thumb.pixels.rgba[0] > 200 && thumb.pixels.rgba[2] < 40);
}

#[test]
fn jxl_8bit_and_16bit_lossless_roundtrip_and_export_file() {
    let (snap, renderer) = test_snapshot(16, 12, true);
    let cancel = CancelToken::default();

    for (depth, alpha) in [
        (RasterDepth::Eight, false),
        (RasterDepth::Eight, true),
        (RasterDepth::Sixteen, true),
    ] {
        let mut out = Cursor::new(Vec::new());
        export(
            &snap,
            &mut out,
            &ExportSettings {
                format: ExportFormat::Jxl {
                    space: RgbSpace::Srgb,
                    depth,
                    alpha,
                    matte: [1.0, 1.0, 1.0],
                },
                metadata: MetadataPolicy::StripAll,
                limits: ResourceLimits::default(),
            },
            &renderer,
            &cancel,
        )
        .expect("jxl export");
        assert_full_pipeline(&out.into_inner(), FormatId::Jxl, [16, 12]);
    }

    let dir = TempDir::new();
    let dst = dir.path().join("photo.jxl");
    export_file(
        &snap,
        &dst,
        &DestinationPolicy::Fail,
        &ExportSettings {
            format: ExportFormat::Jxl {
                space: RgbSpace::Srgb,
                depth: RasterDepth::Eight,
                alpha: true,
                matte: [1.0, 1.0, 1.0],
            },
            metadata: MetadataPolicy::StripAll,
            limits: ResourceLimits::default(),
        },
        &renderer,
        &cancel,
    )
    .expect("jxl export_file");
    let disk = std::fs::read(&dst).unwrap();
    assert_full_pipeline(&disk, FormatId::Jxl, [16, 12]);
}

#[test]
fn svg_probe_view_thumbnail_import_and_reject_invalid_xml() {
    let svg = br#"<?xml version="1.0" encoding="UTF-8"?>
<svg xmlns="http://www.w3.org/2000/svg" width="32" height="24" viewBox="0 0 32 24">
  <rect x="0" y="0" width="16" height="24" fill="rgb(220, 40, 20)" />
  <circle cx="24" cy="12" r="8" fill="rgb(30, 120, 240)" fill-opacity="0.5" />
</svg>"#;
    assert_full_pipeline(svg, FormatId::Svg, [32, 24]);

    // Verify tiny SVG scales cleanly for Browser thumbnails while keeping declared source dims.
    let limits = ResourceLimits::default();
    let cancel = CancelToken::default();
    let thumb = thumbnail_srgb8(&mut Cursor::new(svg.as_slice()), 128, &limits, &cancel).unwrap();
    assert_eq!(thumb.source_dimensions, [32, 24]);
    assert_eq!(thumb.pixels.dimensions, [128, 96]);

    // Non-SVG XML is rejected cleanly.
    let html = b"<html><body>not an svg</body></html>";
    assert!(probe(&mut Cursor::new(html.as_slice()), &limits).is_err());
}

#[test]
fn exr_and_heif_thumbnails_and_export_file() {
    let limits = ResourceLimits::default();
    let cancel = CancelToken::default();
    let exr_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/images/signed-float.exr");
    let exr_bytes = std::fs::read(&exr_path).expect("fixture exr");
    let thumb =
        thumbnail_srgb8(&mut Cursor::new(&exr_bytes), 64, &limits, &cancel).expect("EXR thumbnail");
    assert_eq!(thumb.source_dimensions, [8, 4]);
    assert_eq!(
        thumb.pixels.rgba.len(),
        thumb.pixels.dimensions[0] as usize * thumb.pixels.dimensions[1] as usize * 4
    );

    // Export EXR through export_file
    let (snap, renderer) = test_snapshot(12, 8, true);
    let dir = TempDir::new();
    let dst = dir.path().join("hdr.exr");
    export_file(
        &snap,
        &dst,
        &DestinationPolicy::Fail,
        &ExportSettings {
            format: ExportFormat::ExrFloat,
            metadata: MetadataPolicy::StripAll,
            limits: ResourceLimits::default(),
        },
        &renderer,
        &cancel,
    )
    .expect("exr export_file");
    let exported_exr = std::fs::read(&dst).unwrap();
    let exr_thumb = thumbnail_srgb8(&mut Cursor::new(&exported_exr), 64, &limits, &cancel).unwrap();
    assert_eq!(exr_thumb.source_dimensions, [12, 8]);

    // If HEVC or AV1 encoder is registered on this host, verify HEIF/AVIF export_file + thumbnail.
    let caps = native_capabilities().unwrap();
    for (av1, registered, ext) in [
        (
            false,
            caps.hevc_encoder_registered && caps.hevc_decoder_registered,
            "heif",
        ),
        (
            true,
            caps.av1_encoder_registered && caps.av1_decoder_registered,
            "avif",
        ),
    ] {
        if !registered {
            continue;
        }
        let dst = dir.path().join(format!("photo.{ext}"));
        export_file(
            &snap,
            &dst,
            &DestinationPolicy::Fail,
            &ExportSettings {
                format: ExportFormat::Heif { av1, depth: 8 },
                metadata: MetadataPolicy::StripAll,
                limits: ResourceLimits::default(),
            },
            &renderer,
            &cancel,
        )
        .expect("heif/avif export_file");
        let bytes = std::fs::read(&dst).unwrap();
        let thumb = thumbnail_srgb8(&mut Cursor::new(&bytes), 64, &limits, &cancel)
            .expect("heif/avif thumbnail");
        assert_eq!(thumb.source_dimensions, [12, 8]);
    }
}
