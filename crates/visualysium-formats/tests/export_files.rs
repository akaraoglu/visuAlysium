//! Public file-export contract; small retained common-raster fixtures.
use std::{fs, io::Cursor, path::PathBuf, sync::Arc};
use visualysium_core::*;
use visualysium_formats::{export::*, metadata::MetadataPolicy, native::*, *};

fn options() -> ImportOptions {
    ImportOptions {
        limits: ResourceLimits::default(),
        profile_policy: ProfilePolicy::ExplicitDefaultSRgb,
        raw: raw::RawSettings::default(),
        metadata: MetadataPolicy::Keep,
        strict_nonfinite: true,
    }
}
fn document(alpha: bool) -> Document {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data/common-raster")
        .join(if alpha { "rgba16.png" } else { "rgb16.tiff" });
    let store = MemoryBlobStore::default();
    let imported = import(
        &mut fs::File::open(path).unwrap(),
        &options(),
        &store,
        &CancelToken::default(),
    )
    .unwrap();
    Document::new(imported.initial, imported.sources, HistoryLimits::default()).unwrap()
}
fn renderer() -> Renderer {
    Renderer::new(
        RendererConfig {
            threads: 1,
            preference: BackendPreference::Cpu,
            ..Default::default()
        },
        Arc::new(MemoryBlobStore::default()),
        None,
    )
    .unwrap()
}
fn settings(format: ExportFormat) -> ExportSettings {
    ExportSettings {
        format,
        metadata: MetadataPolicy::StripAll,
        limits: ResourceLimits::default(),
    }
}
fn directory() -> PathBuf {
    let path = std::env::temp_dir().join(format!("vlys-export-files-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&path).unwrap();
    path
}
fn png() -> ExportSettings {
    settings(ExportFormat::Png {
        space: RgbSpace::Srgb,
        depth: RasterDepth::Sixteen,
        alpha: true,
    })
}
fn tiff_tag(bytes: &[u8], tag: u16) -> (u16, u32, usize) {
    let le = bytes.starts_with(b"II");
    let u16_at = |i| {
        if le {
            u16::from_le_bytes(bytes[i..i + 2].try_into().unwrap())
        } else {
            u16::from_be_bytes(bytes[i..i + 2].try_into().unwrap())
        }
    };
    let u32_at = |i| {
        if le {
            u32::from_le_bytes(bytes[i..i + 4].try_into().unwrap())
        } else {
            u32::from_be_bytes(bytes[i..i + 4].try_into().unwrap())
        }
    };
    let ifd = u32_at(4) as usize;
    for i in 0..u16_at(ifd) as usize {
        let at = ifd + 2 + i * 12;
        if u16_at(at) == tag {
            return (u16_at(at + 2), u32_at(at + 4), at + 8);
        }
    }
    panic!("missing TIFF tag {tag}")
}

#[test]
fn real_common_files_have_selected_depth_alpha_icc_and_readable_pixels() {
    let dir = directory();
    let renderer = renderer();
    for alpha in [false, true] {
        let doc = document(alpha);
        for depth in [RasterDepth::Eight, RasterDepth::Sixteen] {
            let bits = if matches!(depth, RasterDepth::Eight) {
                8
            } else {
                16
            };
            for tiff in [false, true] {
                let format = if tiff {
                    ExportFormat::Tiff {
                        space: RgbSpace::Srgb,
                        depth,
                        alpha,
                    }
                } else {
                    ExportFormat::Png {
                        space: RgbSpace::Srgb,
                        depth,
                        alpha,
                    }
                };
                let path = dir.join(format!("{alpha}-{bits}-{tiff}"));
                let capture = doc.snapshot();
                let receipt = export_file(
                    &capture,
                    &path,
                    &DestinationPolicy::Fail,
                    &settings(format),
                    &renderer,
                    &CancelToken::default(),
                )
                .unwrap();
                let bytes = fs::read(&path).unwrap();
                assert_eq!(receipt.bytes, bytes.len());
                assert_eq!(receipt.state, capture.state_id);
                assert!(receipt.matches_destination().unwrap());
                if tiff {
                    assert!(bytes.starts_with(b"II*\0") || bytes.starts_with(b"MM\0*"));
                    let (_, count, at) = tiff_tag(&bytes, 258);
                    let le = bytes.starts_with(b"II");
                    let offset = if count * 2 > 4 {
                        (if le {
                            u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
                        } else {
                            u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap())
                        }) as usize
                    } else {
                        at
                    };
                    let value = if le {
                        u16::from_le_bytes(bytes[offset..offset + 2].try_into().unwrap())
                    } else {
                        u16::from_be_bytes(bytes[offset..offset + 2].try_into().unwrap())
                    };
                    assert_eq!(value, bits);
                    assert!(tiff_tag(&bytes, 34675).1 > 100);
                    let (_, channels, samples_at) = tiff_tag(&bytes, 277);
                    assert_eq!(channels, 1);
                    let samples = if le {
                        u16::from_le_bytes(bytes[samples_at..samples_at + 2].try_into().unwrap())
                    } else {
                        u16::from_be_bytes(bytes[samples_at..samples_at + 2].try_into().unwrap())
                    };
                    assert_eq!(samples, if alpha { 4 } else { 3 });
                } else {
                    let decoded = png::Decoder::new(Cursor::new(&bytes)).read_info().unwrap();
                    assert_eq!(
                        decoded.info().bit_depth,
                        if bits == 8 {
                            png::BitDepth::Eight
                        } else {
                            png::BitDepth::Sixteen
                        }
                    );
                    assert_eq!(
                        decoded.info().color_type,
                        if alpha {
                            png::ColorType::Rgba
                        } else {
                            png::ColorType::Rgb
                        }
                    );
                    assert!(decoded.info().icc_profile.as_ref().unwrap().len() > 100);
                }
                let store = MemoryBlobStore::default();
                let imported = import(
                    &mut Cursor::new(&bytes),
                    &options(),
                    &store,
                    &CancelToken::default(),
                )
                .unwrap();
                assert!(imported.provenance.detail.contains("embedded ICC"));
                assert!(imported.warnings.is_empty());
                let frame = imported
                    .sources
                    .assemble(
                        imported.initial.source(),
                        &ResourceLimits::default(),
                        &CancelToken::default(),
                    )
                    .unwrap();
                let original = renderer.render(&capture, &CancelToken::default()).unwrap();
                assert_eq!(
                    (frame.width(), frame.height()),
                    (original.width(), original.height())
                );
                for (a, b) in frame.pixels().iter().zip(original.pixels()) {
                    assert!((a - b).abs() < 0.015, "{a} != {b}");
                }
            }
        }
    }
    let doc = document(true);
    let path = dir.join("matte.jpg");
    let receipt = export_file(
        &doc.snapshot(),
        &path,
        &DestinationPolicy::Fail,
        &settings(ExportFormat::Jpeg {
            space: RgbSpace::Srgb,
            quality: 92,
            matte: [1.; 3],
        }),
        &renderer,
        &CancelToken::default(),
    )
    .unwrap();
    let bytes = fs::read(path).unwrap();
    assert!(bytes.starts_with(&[0xff, 0xd8, 0xff]));
    assert!(bytes.windows(12).any(|w| w == b"ICC_PROFILE\0"));
    let sof = bytes.windows(2).position(|w| w == [0xff, 0xc0]).unwrap();
    assert_eq!(bytes[sof + 4], 8);
    assert_eq!(bytes[sof + 9], 3);
    for at in [sof + 11, sof + 14, sof + 17] {
        assert_eq!(bytes[at], 0x11);
    }
    let store = MemoryBlobStore::default();
    let imported = import(
        &mut Cursor::new(bytes),
        &options(),
        &store,
        &CancelToken::default(),
    )
    .unwrap();
    assert!(imported.provenance.detail.contains("embedded ICC"));
    let frame = imported
        .sources
        .assemble(
            imported.initial.source(),
            &ResourceLimits::default(),
            &CancelToken::default(),
        )
        .unwrap();
    assert!(frame.pixels().chunks_exact(4).all(|p| p[3] == 1.));
    let original = renderer
        .render(&doc.snapshot(), &CancelToken::default())
        .unwrap();
    for (source, decoded) in original
        .pixels()
        .chunks_exact(4)
        .zip(frame.pixels().chunks_exact(4))
    {
        let composited = std::array::from_fn(|c| source[c] * source[3] + 1. - source[3]);
        let expected = to_working(
            from_working(composited, RgbSpace::Srgb).map(|v| v.clamp(0., 1.)),
            RgbSpace::Srgb,
        );
        for c in 0..3 {
            assert!(
                (expected[c] - decoded[c]).abs() < 0.04,
                "JPEG matte: {} != {}",
                expected[c],
                decoded[c]
            );
        }
    }
    assert!(receipt.detail.contains("quality=92"));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn policies_cancellation_and_invalid_settings_preserve_existing_files() {
    let dir = directory();
    let path = dir.join("image.png");
    fs::write(&path, b"old").unwrap();
    let snapshot = document(false).snapshot();
    let renderer = renderer();
    let run = |policy: &DestinationPolicy, settings: &ExportSettings, cancel: &CancelToken| {
        export_file(&snapshot, &path, policy, settings, &renderer, cancel)
    };
    let old = FileFingerprint::inspect(&path).unwrap().unwrap();
    assert!(matches!(
        run(&DestinationPolicy::Fail, &png(), &CancelToken::default()),
        Err(FileExportError::Conflict { .. })
    ));
    let receipt = run(
        &DestinationPolicy::UniqueName,
        &png(),
        &CancelToken::default(),
    )
    .unwrap();
    assert_eq!(receipt.destination, dir.join("image (1).png"));
    assert_eq!(fs::read(&path).unwrap(), b"old");
    assert!(matches!(
        run(
            &DestinationPolicy::Replace {
                confirmed: false,
                expected: old.clone()
            },
            &png(),
            &CancelToken::default()
        ),
        Err(FileExportError::BeforePublication(_))
    ));
    fs::write(&path, b"changed").unwrap();
    assert!(matches!(
        run(
            &DestinationPolicy::Replace {
                confirmed: true,
                expected: old
            },
            &png(),
            &CancelToken::default()
        ),
        Err(FileExportError::Conflict { .. })
    ));
    let policy = DestinationPolicy::Replace {
        confirmed: true,
        expected: FileFingerprint::inspect(&path).unwrap().unwrap(),
    };
    let cancelled = CancelToken::default();
    cancelled.cancel();
    assert!(matches!(
        run(&policy, &png(), &cancelled),
        Err(FileExportError::Cancelled)
    ));
    for metadata in [MetadataPolicy::Keep, MetadataPolicy::RemoveLocation] {
        let mut unsupported = png();
        unsupported.metadata = metadata;
        assert!(matches!(
            run(&policy, &unsupported, &CancelToken::default()),
            Err(FileExportError::BeforePublication(_))
        ));
    }
    let invalid = settings(ExportFormat::Jpeg {
        space: RgbSpace::Srgb,
        quality: 0,
        matte: [1.; 3],
    });
    assert!(matches!(
        run(&policy, &invalid, &CancelToken::default()),
        Err(FileExportError::BeforePublication(_))
    ));
    let mut limited = png();
    limited.limits = ResourceLimits::new(1, 1 << 20, 1 << 20).unwrap();
    assert!(matches!(
        run(&policy, &limited, &CancelToken::default()),
        Err(FileExportError::BeforePublication(_))
    ));
    let transparent = document(true).snapshot();
    for format in [
        ExportFormat::Png {
            space: RgbSpace::Srgb,
            depth: RasterDepth::Eight,
            alpha: false,
        },
        ExportFormat::Tiff {
            space: RgbSpace::Srgb,
            depth: RasterDepth::Sixteen,
            alpha: false,
        },
    ] {
        assert!(matches!(
            export_file(
                &transparent,
                &path,
                &policy,
                &settings(format),
                &renderer,
                &CancelToken::default()
            ),
            Err(FileExportError::BeforePublication(_))
        ));
    }
    assert_eq!(fs::read(&path).unwrap(), b"changed");
    let receipt = run(&policy, &png(), &CancelToken::default()).unwrap();
    assert_eq!(receipt.destination, path);
    assert!(receipt.matches_destination().unwrap());
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn captured_old_state_does_not_change_history_dirty_or_native_baseline() {
    let dir = directory();
    let mut doc = document(false);
    let native = dir.join("baseline.vlys");
    save_native(
        &doc.capture_project().unwrap(),
        &native,
        &SaveOptions::default(),
        &CancelToken::default(),
    )
    .unwrap();
    doc.mark_saved().unwrap();
    let baseline = fs::read(native).unwrap();
    let captured = doc.snapshot();
    let layer = captured.state.roots()[0];
    doc.apply(
        doc.revision(),
        EditCommand::SetLayer {
            layer,
            patch: LayerPatch {
                visible: Some(false),
                ..Default::default()
            },
        },
    )
    .unwrap();
    let before = doc.capture_project().unwrap();
    let receipt = export_file(
        &captured,
        &dir.join("old.png"),
        &DestinationPolicy::Fail,
        &png(),
        &renderer(),
        &CancelToken::default(),
    )
    .unwrap();
    assert_eq!(receipt.revision, captured.revision);
    assert_ne!(receipt.state, doc.snapshot().state_id);
    assert!(doc.document_dirty());
    assert!(doc.project_dirty().unwrap());
    let after = doc.capture_project().unwrap();
    assert_eq!(before.project_hash(), after.project_hash());
    assert_eq!(before.history().len(), after.history().len());
    assert_eq!(before.cursor(), after.cursor());
    assert_eq!(fs::read(dir.join("baseline.vlys")).unwrap(), baseline);
    let store = MemoryBlobStore::default();
    let imported = import(
        &mut fs::File::open(dir.join("old.png")).unwrap(),
        &options(),
        &store,
        &CancelToken::default(),
    )
    .unwrap();
    let pixels = imported
        .sources
        .assemble(
            imported.initial.source(),
            &ResourceLimits::default(),
            &CancelToken::default(),
        )
        .unwrap();
    assert!(pixels.pixels().chunks_exact(4).any(|p| p[3] > 0.));
    fs::remove_dir_all(dir).unwrap();
}
