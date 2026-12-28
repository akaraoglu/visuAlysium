//! Developer-owned small raster tests with independently constructed/decoded data.
use std::{
    io::{Cursor, Read},
    path::PathBuf,
};
use visualysium_core::*;
use visualysium_formats::{export::RasterDepth, metadata::MetadataPolicy, raw::RawSettings, *};
fn data(name: &str) -> Vec<u8> {
    std::fs::read(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/data/common-raster")
            .join(name),
    )
    .unwrap()
}
fn options(policy: ProfilePolicy) -> ImportOptions {
    ImportOptions {
        limits: ResourceLimits::default(),
        profile_policy: policy,
        raw: RawSettings::default(),
        metadata: MetadataPolicy::Keep,
        strict_nonfinite: true,
    }
}
fn load(bytes: &[u8], policy: ProfilePolicy) -> ImportedDocument {
    import(
        &mut Cursor::new(bytes),
        &options(policy),
        &MemoryBlobStore::default(),
        &CancelToken::default(),
    )
    .unwrap()
}
fn frame(doc: &ImportedDocument) -> LinearFrame {
    doc.sources
        .assemble(
            doc.initial.source(),
            &ResourceLimits::default(),
            &CancelToken::default(),
        )
        .unwrap()
}
fn snapshot(doc: ImportedDocument) -> DocumentSnapshot {
    Document::new(doc.initial, doc.sources, HistoryLimits::default())
        .unwrap()
        .snapshot()
}
fn close(actual: &[f32], expected: &[f32], epsilon: f32) {
    assert_eq!(actual.len(), expected.len());
    for (i, (a, b)) in actual.iter().zip(expected).enumerate() {
        assert!(
            (a - b).abs() <= epsilon,
            "sample {i}: {a} != {b} tolerance {epsilon}"
        );
    }
}
fn assigned(name: &str) -> LinearFrame {
    frame(&load(
        &data(name),
        ProfilePolicy::Assign(RgbSpace::LinearRec2020),
    ))
}
fn export_bytes(snapshot: &DocumentSnapshot, format: ExportFormat) -> (Vec<u8>, ExportReceipt) {
    let limits = ResourceLimits::default();
    let mut output = Cursor::new(Vec::new());
    let receipt = export(
        snapshot,
        &mut output,
        &ExportSettings {
            format,
            metadata: MetadataPolicy::default(),
            limits: limits.clone(),
        },
        &Renderer::cpu(limits),
        &CancelToken::default(),
    )
    .unwrap();
    assert_eq!(receipt.bytes, output.get_ref().len());
    (output.into_inner(), receipt)
}
#[test]
fn png16_and_tiff16_independent_samples_keep_off_grid_precision_and_original() {
    let expected = [12345, 23456, 45678, 32769, 1, 257, 65534, 65535].map(|v| v as f32 / 65535.0);
    for name in [
        "rgba16.png",
        "rgba16.tiff",
        "bigendian16.tiff",
        "compression-5.tiff",
        "compression-8.tiff",
        "compression-32773.tiff",
    ] {
        let bytes = data(name);
        let doc = load(&bytes, ProfilePolicy::Assign(RgbSpace::LinearRec2020));
        let f = frame(&doc);
        let mut want = expected;
        if name == "rgba16.tiff" {
            want[7] = 32769. / 65535.;
        }
        if !name.starts_with("rgba") {
            want[3] = 1.0;
            want[7] = 1.0;
        }
        close(f.pixels(), &want, 1e-7);
        let record = doc.sources.record(doc.initial.source()).unwrap();
        let mut original = Vec::new();
        doc.sources
            .blobs()
            .open(record.original().unwrap())
            .unwrap()
            .read_to_end(&mut original)
            .unwrap();
        assert_eq!(original, bytes);
        assert_eq!(record.typed_provenance().orientation, 1);
    }
}
#[test]
fn png_palette_trns_gray_and_tiff_gray_rgb_alpha_are_exact() {
    for bits in [1, 2, 4, 8] {
        let f = assigned(&format!("palette{bits}.png"));
        let expected = if bits == 1 {
            vec![1., 0., 0., 0., 0., 1., 0., 128. / 255.]
        } else {
            vec![1., 0., 0., 0., 0., 1., 0., 128. / 255., 0., 0., 1., 1.]
        };
        close(f.pixels(), &expected, 1e-7);
    }
    close(
        assigned("rgb8.png").pixels(),
        &[128. / 255., 64. / 255., 32. / 255., 1., 0., 0., 0., 0.],
        1e-7,
    );
    close(
        assigned("trns-gray16.png").pixels(),
        &[
            12345. / 65535.,
            12345. / 65535.,
            12345. / 65535.,
            0.,
            45678. / 65535.,
            45678. / 65535.,
            45678. / 65535.,
            1.,
        ],
        1e-7,
    );
    close(
        assigned("trns-rgb16.png").pixels(),
        &[
            12345. / 65535.,
            23456. / 65535.,
            45678. / 65535.,
            0.,
            1. / 65535.,
            257. / 65535.,
            65534. / 65535.,
            1.,
        ],
        1e-7,
    );
    for bits in [8, 16] {
        let max = if bits == 8 { 255. } else { 65535. };
        let values = if bits == 8 {
            [31., 127.]
        } else {
            [12345., 45678.]
        };
        for family in ["png", "tiff"] {
            for alpha in [false, true] {
                let name = format!(
                    "{}{}{}.{}",
                    "gray",
                    if alpha {
                        if family == "png" {
                            "alpha"
                        } else {
                            "a"
                        }
                    } else {
                        ""
                    },
                    bits,
                    family
                );
                let f = assigned(&name);
                let mut want = Vec::new();
                for (i, v) in values.into_iter().enumerate() {
                    want.extend([v / max; 3]);
                    let a = if !alpha {
                        1.
                    } else if family == "png" && i == 0 {
                        0.
                    } else {
                        (if bits == 8 { 127. } else { 32769. }) / max
                    };
                    want.push(a);
                }
                close(f.pixels(), &want, 1e-7);
            }
        }
        for alpha in [false, true] {
            let f = assigned(&format!("rgb{}{}.tiff", if alpha { "a" } else { "" }, bits));
            let rgb = if bits == 8 {
                [128., 64., 32., 10., 20., 30.]
            } else {
                [12345., 23456., 45678., 1., 257., 65534.]
            };
            let a = if alpha {
                if bits == 8 {
                    127. / 255.
                } else {
                    32769. / 65535.
                }
            } else {
                1.
            };
            close(
                f.pixels(),
                &[
                    rgb[0] / max,
                    rgb[1] / max,
                    rgb[2] / max,
                    a,
                    rgb[3] / max,
                    rgb[4] / max,
                    rgb[5] / max,
                    a,
                ],
                1e-7,
            );
        }
    }
    close(
        assigned("white16.tiff").pixels(),
        &[
            1. - 12345. / 65535.,
            1. - 12345. / 65535.,
            1. - 12345. / 65535.,
            1.,
            1. - 45678. / 65535.,
            1. - 45678. / 65535.,
            1. - 45678. / 65535.,
            1.,
        ],
        1e-7,
    );
    close(
        assigned("associated16.tiff").pixels(),
        &[0.25, 0.125, 0.0625, 32768. / 65535., 0., 0., 0., 0.],
        1e-7,
    );
}
#[test]
fn jpeg_baseline_progressive_and_gray_match_direct_native_reference() {
    for name in ["baseline.jpg", "progressive.jpg", "gray.jpg"] {
        let expected = data(&format!("{name}.rgb"));
        let at = expected.iter().position(|b| *b == b'\n').unwrap() + 1;
        assert_eq!(&expected[..at], b"8 8\n");
        let f = assigned(name);
        assert_eq!((f.width(), f.height()), (8, 8));
        for (actual, want) in f
            .pixels()
            .chunks_exact(4)
            .zip(expected[at..].chunks_exact(3))
        {
            close(
                &actual[..3],
                &want.iter().map(|v| *v as f32 / 255.).collect::<Vec<_>>(),
                1e-7,
            );
            assert_eq!(actual[3], 1.);
        }
        let mut input = Cursor::new(data(name));
        input.set_position(0);
        assert_eq!(
            probe(&mut input, &ResourceLimits::default())
                .unwrap()
                .format,
            FormatId::Jpeg
        );
        assert_eq!(input.position(), 0);
    }
}
#[test]
fn embedded_profiles_visible_srgb_fallback_and_deliberate_assignment() {
    for name in ["tagged16.png", "tagged16.tiff", "tagged.jpg"] {
        let bytes = data(name);
        let honor = load(&bytes, ProfilePolicy::HonorEmbedded);
        let default = load(&bytes, ProfilePolicy::ExplicitDefaultSRgb);
        assert!(default.warnings.is_empty());
        assert!(default.provenance.detail.contains("embedded ICC"));
        close(frame(&honor).pixels(), frame(&default).pixels(), 0.);
        let assigned = frame(&load(
            &bytes,
            ProfilePolicy::Assign(RgbSpace::LinearRec2020),
        ));
        let source = assigned.pixels();
        let transformed = frame(&honor);
        // Independent Rec.709 -> Rec.2020 matrix, linear input ICC.
        for (p, a) in source
            .chunks_exact(4)
            .zip(transformed.pixels().chunks_exact(4))
        {
            let expected = [
                0.6274039 * p[0] + 0.329283 * p[1] + 0.0433131 * p[2],
                0.0690973 * p[0] + 0.9195404 * p[1] + 0.0113623 * p[2],
                0.0163914 * p[0] + 0.0880133 * p[1] + 0.8955953 * p[2],
                p[3],
            ];
            close(a, &expected, 0.0002);
        }
    }
    for name in ["rgba16.png", "rgb16.tiff", "baseline.jpg"] {
        let bytes = data(name);
        let doc = load(&bytes, ProfilePolicy::ExplicitDefaultSRgb);
        let honor = load(&bytes, ProfilePolicy::HonorEmbedded);
        close(frame(&honor).pixels(), frame(&doc).pixels(), 0.);
        let encoded = frame(&load(
            &bytes,
            ProfilePolicy::Assign(RgbSpace::LinearRec2020),
        ));
        for imported in [&doc, &honor] {
            assert_eq!(imported.warnings.len(), 1);
            assert!(imported.warnings[0].contains("defaulted to sRGB"));
            assert!(imported.provenance.detail.contains("explicit default sRGB"));
            let record = imported.sources.record(imported.initial.source()).unwrap();
            let provenance = record.typed_provenance();
            assert_eq!(provenance.warnings, imported.warnings);
            let mut profile = Vec::new();
            imported
                .sources
                .blobs()
                .open(provenance.input_profile.unwrap())
                .unwrap()
                .read_to_end(&mut profile)
                .unwrap();
            validate_icc_profile(&profile).unwrap();
            let mut original = Vec::new();
            imported
                .sources
                .blobs()
                .open(record.original().unwrap())
                .unwrap()
                .read_to_end(&mut original)
                .unwrap();
            assert_eq!(original, bytes);
            for (actual, source) in frame(imported)
                .pixels()
                .chunks_exact(4)
                .zip(encoded.pixels().chunks_exact(4))
            {
                // Independent sRGB EOTF and Rec.709 -> Rec.2020 matrix.
                let rgb = [source[0], source[1], source[2]].map(|v| {
                    if v <= 0.04045 {
                        v / 12.92
                    } else {
                        ((v + 0.055) / 1.055).powf(2.4)
                    }
                });
                close(
                    actual,
                    &[
                        0.6274039 * rgb[0] + 0.329283 * rgb[1] + 0.0433131 * rgb[2],
                        0.0690973 * rgb[0] + 0.9195404 * rgb[1] + 0.0113623 * rgb[2],
                        0.0163914 * rgb[0] + 0.0880133 * rgb[1] + 0.8955953 * rgb[2],
                        source[3],
                    ],
                    0.00002,
                );
            }
        }
    }
    let exif = load(&data("exif-srgb.jpg"), ProfilePolicy::HonorEmbedded);
    assert!(exif.warnings.is_empty());
    assert!(exif.provenance.detail.contains("declared sRGB"));
    assert!(matches!(
        import(
            &mut Cursor::new(data("exif-uncalibrated.jpg")),
            &options(ProfilePolicy::ExplicitDefaultSRgb),
            &MemoryBlobStore::default(),
            &CancelToken::default()
        ),
        Err(FormatError::Unsupported(_))
    ));
    let srgb = load(&data("srgb.png"), ProfilePolicy::HonorEmbedded);
    assert!(srgb.warnings.is_empty());
    // Known sRGB EOTF and Rec.709->2020 matrix applied to RGB(128,64,32).
    close(
        frame(&srgb).pixels(),
        &[0.15293949, 0.06222383, 0.0209865, 1.],
        0.00002,
    );
    for name in ["gamma.png", "hdr.png"] {
        assert!(matches!(
            import(
                &mut Cursor::new(data(name)),
                &options(ProfilePolicy::ExplicitDefaultSRgb),
                &MemoryBlobStore::default(),
                &CancelToken::default()
            ),
            Err(FormatError::Unsupported(_))
        ));
        assert!(
            load(&data(name), ProfilePolicy::Assign(RgbSpace::LinearRec2020))
                .warnings
                .is_empty()
        );
    }
}
#[test]
fn true_gray_icc_profiles_use_gray_colour_transform_and_preserve_alpha() {
    for name in ["gray-tagged.png", "gray-tagged.tiff", "gray-tagged.jpg"] {
        let f = frame(&load(&data(name), ProfilePolicy::HonorEmbedded));
        for (i, p) in f.pixels().chunks_exact(4).enumerate() {
            let code = if name.ends_with("jpg") {
                128. / 255.
            } else if i == 0 {
                12345. / 65535.
            } else {
                45678. / 65535.
            };
            let expected = f32::powf(code, 2.2);
            close(p, &[expected, expected, expected, 1.], 0.0002);
        }
    }
}
#[test]
fn orientation_all_eight_and_normalized_export_do_not_double_rotate() {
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
        let doc = load(
            &data(&format!("orientation{o}.png")),
            ProfilePolicy::Assign(RgbSpace::LinearRec2020),
        );
        let f = frame(&doc);
        assert_eq!(
            (f.width(), f.height()),
            if o >= 5 { (3, 2) } else { (2, 3) }
        );
        for (p, v) in f.pixels().chunks_exact(4).zip(expected[o - 1]) {
            close(
                p,
                &[v as f32 / 255., v as f32 / 255., v as f32 / 255., 1.],
                1e-7,
            );
        }
        assert_eq!(
            doc.sources
                .record(doc.initial.source())
                .unwrap()
                .typed_provenance()
                .orientation,
            1
        );
    }
    for name in [
        "private-oriented.png",
        "oriented.tiff",
        "oriented-private.jpg",
    ] {
        let doc = load(&data(name), ProfilePolicy::ExplicitDefaultSRgb);
        let before = frame(&doc);
        if !name.ends_with("jpg") {
            assert_eq!((before.width(), before.height()), (1, 2));
        }
        let s = snapshot(doc);
        for format in [
            ExportFormat::Png {
                space: RgbSpace::LinearRec2020,
                depth: RasterDepth::Sixteen,
                alpha: true,
            },
            ExportFormat::Tiff {
                space: RgbSpace::LinearRec2020,
                depth: RasterDepth::Sixteen,
                alpha: true,
            },
        ] {
            let (bytes, _) = export_bytes(&s, format);
            let after = frame(&load(&bytes, ProfilePolicy::HonorEmbedded));
            assert_eq!(
                (after.width(), after.height()),
                (before.width(), before.height())
            );
            close(after.pixels(), before.pixels(), 0.00003);
            assert!(!bytes
                .windows(b"PRIVATE-LOCATION".len())
                .any(|s| s == b"PRIVATE-LOCATION"));
        }
    }
}
fn png_samples(bytes: &[u8]) -> (png::OutputInfo, Vec<u8>) {
    let mut reader = png::Decoder::new(Cursor::new(bytes)).read_info().unwrap();
    assert!(reader.info().icc_profile.is_some());
    assert!(reader.info().exif_metadata.is_none());
    assert!(reader.info().uncompressed_latin1_text.is_empty());
    let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut pixels).unwrap();
    reader.finish().unwrap();
    (info, pixels)
}
fn tiff_tags(bytes: &[u8]) -> Vec<(u16, u16, u32, u32)> {
    assert_eq!(&bytes[..4], b"II*\0");
    let u16_at = |i| u16::from_le_bytes(bytes[i..i + 2].try_into().unwrap());
    let u32_at = |i| u32::from_le_bytes(bytes[i..i + 4].try_into().unwrap());
    let at = u32_at(4) as usize;
    let n = u16_at(at) as usize;
    (0..n)
        .map(|i| {
            let p = at + 2 + i * 12;
            (u16_at(p), u16_at(p + 2), u32_at(p + 4), u32_at(p + 8))
        })
        .collect()
}
#[test]
fn export_png_and_tiff_depth_alpha_icc_and_actual_metadata_are_explicit() {
    let s = snapshot(load(
        &data("private-oriented.png"),
        ProfilePolicy::Assign(RgbSpace::LinearRec2020),
    ));
    for depth in [RasterDepth::Eight, RasterDepth::Sixteen] {
        let bits = if matches!(depth, RasterDepth::Eight) {
            8
        } else {
            16
        };
        let (png, receipt) = export_bytes(
            &s,
            ExportFormat::Png {
                space: RgbSpace::LinearRec2020,
                depth,
                alpha: true,
            },
        );
        assert!(receipt.detail.contains("explicit clip"));
        let (info, pixels) = png_samples(&png);
        assert_eq!(info.color_type, png::ColorType::Rgba);
        assert_eq!(
            info.bit_depth,
            if bits == 8 {
                png::BitDepth::Eight
            } else {
                png::BitDepth::Sixteen
            }
        );
        let wanted = [12345, 23456, 45678, 32769, 1, 257, 65534, 65535];
        if bits == 16 {
            assert_eq!(
                pixels,
                wanted
                    .into_iter()
                    .flat_map(u16::to_be_bytes)
                    .collect::<Vec<_>>()
            );
        } else {
            assert_eq!(
                pixels,
                wanted.map(|v| ((v as f32 / 65535. * 255.).round_ties_even()) as u8)
            );
        }
        let (tiff, _) = export_bytes(
            &s,
            ExportFormat::Tiff {
                space: RgbSpace::LinearRec2020,
                depth,
                alpha: true,
            },
        );
        let tags = tiff_tags(&tiff);
        assert!(tags.iter().any(|t| t.0 == 34675));
        assert!(!tags
            .iter()
            .any(|t| [270, 315, 33723, 34665, 34853, 700, 513, 514].contains(&t.0)));
        let strips = tags.iter().find(|t| t.0 == 273).unwrap();
        let counts = tags.iter().find(|t| t.0 == 279).unwrap();
        let u32_at = |i| u32::from_le_bytes(tiff[i..i + 4].try_into().unwrap()) as usize;
        let values = |tag: &(u16, u16, u32, u32)| {
            if tag.2 == 1 {
                vec![tag.3 as usize]
            } else if tag.1 == 3 && tag.2 == 2 {
                vec![(tag.3 & 65535) as usize, (tag.3 >> 16) as usize]
            } else {
                (0..tag.2 as usize)
                    .map(|i| {
                        if tag.1 == 3 {
                            u16::from_le_bytes(
                                tiff[tag.3 as usize + i * 2..tag.3 as usize + i * 2 + 2]
                                    .try_into()
                                    .unwrap(),
                            ) as usize
                        } else {
                            u32_at(tag.3 as usize + i * 4)
                        }
                    })
                    .collect()
            }
        };
        let offsets = values(strips);
        let lengths = values(counts);
        let raw = offsets
            .into_iter()
            .zip(lengths)
            .flat_map(|(at, n)| tiff[at..at + n].iter().copied())
            .collect::<Vec<_>>();
        if bits == 16 {
            assert_eq!(
                raw,
                wanted
                    .into_iter()
                    .flat_map(u16::to_le_bytes)
                    .collect::<Vec<_>>()
            );
        } else {
            assert_eq!(raw, pixels);
        }
    }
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
            export(
                &s,
                &mut Cursor::new(Vec::new()),
                &ExportSettings {
                    format,
                    metadata: MetadataPolicy::default(),
                    limits: ResourceLimits::default()
                },
                &Renderer::cpu(ResourceLimits::default()),
                &CancelToken::default()
            ),
            Err(FormatError::Unsupported(_))
        ));
    }
    let opaque = snapshot(load(
        &data("gray16.tiff"),
        ProfilePolicy::Assign(RgbSpace::LinearRec2020),
    ));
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
        let (bytes, _) = export_bytes(&opaque, format);
        assert_eq!(
            frame(&load(&bytes, ProfilePolicy::HonorEmbedded)).pixels()[3],
            1.
        );
    }
}
#[test]
fn jpeg_export_is_lossy_explicit_matte_quality_and_icc_without_private_payloads() {
    let doc = load(
        &data("private-oriented.png"),
        ProfilePolicy::Assign(RgbSpace::LinearRec2020),
    );
    let source = frame(&doc);
    let s = snapshot(doc);
    let matte = [0.2, 0.3, 0.4];
    let (bytes, receipt) = export_bytes(
        &s,
        ExportFormat::Jpeg {
            space: RgbSpace::LinearRec2020,
            quality: 100,
            matte,
        },
    );
    assert!(receipt.detail.contains("lossy"));
    assert!(receipt.detail.contains("quality=100"));
    assert!(receipt.detail.contains("matte="));
    assert!(!bytes
        .windows(b"PRIVATE-LOCATION".len())
        .any(|s| s == b"PRIVATE-LOCATION"));
    let reopened = load(&bytes, ProfilePolicy::HonorEmbedded);
    assert!(reopened.provenance.detail.contains("embedded ICC"));
    let f = frame(&reopened);
    for (src, actual) in source
        .pixels()
        .chunks_exact(4)
        .zip(f.pixels().chunks_exact(4))
    {
        let expected =
            std::array::from_fn::<_, 3, _>(|c| src[c] * src[3] + matte[c] * (1. - src[3]));
        close(&actual[..3], &expected, 0.02);
        assert_eq!(actual[3], 1.);
    }
    for quality in [0, 101] {
        assert!(export(
            &s,
            &mut Cursor::new(Vec::new()),
            &ExportSettings {
                format: ExportFormat::Jpeg {
                    space: RgbSpace::Srgb,
                    quality,
                    matte
                },
                metadata: MetadataPolicy::default(),
                limits: ResourceLimits::default()
            },
            &Renderer::cpu(ResourceLimits::default()),
            &CancelToken::default()
        )
        .is_err());
    }
}
#[test]
fn malformed_unsupported_limits_and_cancellation_release_charges() {
    for name in ["associated16.tiff", "oriented.tiff"] {
        assert!(matches!(
            decode_tiff16(&data(name), &ResourceLimits::default()),
            Err(FormatError::Unsupported(_))
        ));
    }
    let mut precision = data("baseline.jpg");
    let sof = precision
        .windows(2)
        .position(|marker| marker == [255, 192])
        .unwrap();
    precision[sof + 4] = 12;
    assert!(
        matches!(import(&mut Cursor::new(precision), &options(ProfilePolicy::ExplicitDefaultSRgb), &MemoryBlobStore::default(), &CancelToken::default()),
        Err(FormatError::Unsupported(reason)) if reason.contains("8-bit"))
    );
    for name in [
        "rgba16.png",
        "baseline.jpg",
        "progressive.jpg",
        "rgb16.tiff",
    ] {
        let bytes = data(name);
        for length in [0, 8, bytes.len() / 2, bytes.len() - 2] {
            let blobs = MemoryBlobStore::default();
            let resources = blobs.resources();
            let cpu = resources.cpu.used();
            let scratch = resources.scratch.used();
            assert!(
                import(
                    &mut Cursor::new(&bytes[..length]),
                    &options(ProfilePolicy::ExplicitDefaultSRgb),
                    &blobs,
                    &CancelToken::default()
                )
                .is_err(),
                "accepted truncation {name} {length}"
            );
            assert_eq!(resources.cpu.used(), cpu);
            assert_eq!(resources.scratch.used(), scratch);
        }
        let mut opt = options(ProfilePolicy::ExplicitDefaultSRgb);
        opt.limits = ResourceLimits::new(1, 64, 1 << 20).unwrap();
        assert!(matches!(
            import(
                &mut Cursor::new(&bytes),
                &opt,
                &MemoryBlobStore::default(),
                &CancelToken::default()
            ),
            Err(FormatError::Core(CoreError::ResourceLimit(_)))
        ));
        let cancel = CancelToken::default();
        cancel.cancel();
        let blobs = MemoryBlobStore::default();
        assert!(matches!(
            import(
                &mut Cursor::new(&bytes),
                &options(ProfilePolicy::ExplicitDefaultSRgb),
                &blobs,
                &cancel
            ),
            Err(FormatError::Core(CoreError::Cancelled))
        ));
        assert_eq!(blobs.resources().scratch.used(), 0);
    }
    for name in [
        "cmyk.jpg",
        "float.tiff",
        "planar.tiff",
        "unspecified-alpha.tiff",
    ] {
        assert!(
            matches!(
                import(
                    &mut Cursor::new(data(name)),
                    &options(ProfilePolicy::ExplicitDefaultSRgb),
                    &MemoryBlobStore::default(),
                    &CancelToken::default()
                ),
                Err(FormatError::Unsupported(_))
            ),
            "{name}"
        );
    }
    let s = snapshot(load(
        &data("rgba16.png"),
        ProfilePolicy::Assign(RgbSpace::LinearRec2020),
    ));
    let cancel = CancelToken::default();
    cancel.cancel();
    let mut out = Cursor::new(Vec::new());
    assert!(matches!(
        export(
            &s,
            &mut out,
            &ExportSettings {
                format: ExportFormat::Png {
                    space: RgbSpace::Srgb,
                    depth: RasterDepth::Eight,
                    alpha: true
                },
                metadata: MetadataPolicy::default(),
                limits: ResourceLimits::default()
            },
            &Renderer::cpu(ResourceLimits::default()),
            &cancel
        ),
        Err(FormatError::Core(CoreError::Cancelled))
    ));
    assert!(out.get_ref().is_empty());
}

#[test]
fn adam7_png16_uses_independent_pass_values_and_bad_profiles_never_default() {
    let f = assigned("adam7-rgba16.png");
    assert_eq!((f.width(), f.height()), (7, 5));
    for (i, p) in f.pixels().chunks_exact(4).enumerate() {
        close(
            p,
            &[1234 + i * 123, 65535 - i * 257, i * 619, 65535 - i * 127].map(|v| v as f32 / 65535.),
            1e-7,
        );
    }
    for name in ["bad-icc.png", "animated.png"] {
        assert!(import(
            &mut Cursor::new(data(name)),
            &options(ProfilePolicy::ExplicitDefaultSRgb),
            &MemoryBlobStore::default(),
            &CancelToken::default()
        )
        .is_err());
    }
    let doc = load(
        &data("ignored-compressed-location.png"),
        ProfilePolicy::ExplicitDefaultSRgb,
    );
    let s = snapshot(doc);
    let (out, _) = export_bytes(
        &s,
        ExportFormat::Png {
            space: RgbSpace::Srgb,
            depth: RasterDepth::Eight,
            alpha: true,
        },
    );
    let mut reader = png::Decoder::new(Cursor::new(out)).read_info().unwrap();
    let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
    reader.next_frame(&mut pixels).unwrap();
    reader.finish().unwrap();
    assert!(reader.info().compressed_latin1_text.is_empty());
    assert!(reader.info().utf8_text.is_empty());
    assert!(reader.info().uncompressed_latin1_text.is_empty());
}
#[test]
fn signed_hdr_export_clips_selected_depth_and_propagates_stream_failure() {
    let bytes = std::fs::read(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/images/signed-float.exr"),
    )
    .unwrap();
    let s = snapshot(load(&bytes, ProfilePolicy::Assign(RgbSpace::LinearRec2020)));
    let rendered = Renderer::cpu(ResourceLimits::default())
        .render(&s, &CancelToken::default())
        .unwrap();
    assert!(rendered.pixels().iter().any(|v| *v < 0.));
    assert!(rendered.pixels().iter().any(|v| *v > 1.));
    for depth in [RasterDepth::Eight, RasterDepth::Sixteen] {
        let (encoded, _) = export_bytes(
            &s,
            ExportFormat::Png {
                space: RgbSpace::LinearRec2020,
                depth,
                alpha: true,
            },
        );
        let (_, actual) = png_samples(&encoded);
        let mut expected = Vec::new();
        for &value in rendered.pixels() {
            if matches!(depth, RasterDepth::Eight) {
                expected.push((value.clamp(0., 1.) * 255.).round_ties_even() as u8);
            } else {
                expected.extend(
                    ((value.clamp(0., 1.) * 65535.).round_ties_even() as u16).to_be_bytes(),
                );
            }
        }
        assert_eq!(actual, expected);
    }
    struct FailingOutput(Cursor<Vec<u8>>);
    impl std::io::Write for FailingOutput {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("deliberate stream failure"))
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    impl std::io::Seek for FailingOutput {
        fn seek(&mut self, at: std::io::SeekFrom) -> std::io::Result<u64> {
            std::io::Seek::seek(&mut self.0, at)
        }
    }
    for format in [
        ExportFormat::Png {
            space: RgbSpace::Srgb,
            depth: RasterDepth::Eight,
            alpha: true,
        },
        ExportFormat::Tiff {
            space: RgbSpace::Srgb,
            depth: RasterDepth::Sixteen,
            alpha: true,
        },
        ExportFormat::Jpeg {
            space: RgbSpace::Srgb,
            quality: 80,
            matte: [0.; 3],
        },
    ] {
        let result = export(
            &s,
            &mut FailingOutput(Cursor::new(Vec::new())),
            &ExportSettings {
                format,
                metadata: MetadataPolicy::default(),
                limits: ResourceLimits::default(),
            },
            &Renderer::cpu(ResourceLimits::default()),
            &CancelToken::default(),
        );
        assert!(
            matches!(result,Err(FormatError::Io(message)) if message.contains("deliberate stream failure"))
        );
    }
}

#[test]
fn jpeg_orientation_and_quality_match_independent_reference_and_real_tables() {
    let reference = data("pattern.jpg.rgb");
    let at = reference.iter().position(|b| *b == b'\n').unwrap() + 1;
    assert_eq!(&reference[..at], b"2 3\n");
    let doc = load(
        &data("pattern-oriented.jpg"),
        ProfilePolicy::Assign(RgbSpace::LinearRec2020),
    );
    let f = frame(&doc);
    assert_eq!((f.width(), f.height()), (3, 2));
    for y in 0..3 {
        for x in 0..2 {
            let src = (y * 2 + x) * 3;
            let dst = (x * 3 + (2 - y)) * 4;
            close(
                &f.pixels()[dst..dst + 3],
                &reference[at + src..at + src + 3]
                    .iter()
                    .map(|v| *v as f32 / 255.)
                    .collect::<Vec<_>>(),
                1e-7,
            );
        }
    }
    let s = snapshot(doc);
    fn tables(bytes: &[u8]) -> Vec<u8> {
        let mut at = 2;
        let mut out = Vec::new();
        while at < bytes.len() {
            assert_eq!(bytes[at], 255);
            let marker = bytes[at + 1];
            if marker == 0xda {
                break;
            }
            let length = u16::from_be_bytes(bytes[at + 2..at + 4].try_into().unwrap()) as usize;
            assert!(
                ![0xe1, 0xed].contains(&marker),
                "EXIF/XMP/IPTC must not be copied"
            );
            if marker == 0xdb {
                out.extend_from_slice(&bytes[at + 4..at + 2 + length]);
            }
            at += 2 + length;
        }
        out
    }
    let (best, _) = export_bytes(
        &s,
        ExportFormat::Jpeg {
            space: RgbSpace::Srgb,
            quality: 100,
            matte: [0.; 3],
        },
    );
    let (medium, _) = export_bytes(
        &s,
        ExportFormat::Jpeg {
            space: RgbSpace::Srgb,
            quality: 50,
            matte: [0.; 3],
        },
    );
    let best = tables(&best);
    let medium = tables(&medium);
    assert!(!best.is_empty());
    assert_ne!(best, medium);
    assert!(best
        .chunks_exact(65)
        .all(|t| t[1..].iter().all(|v| *v == 1)));
}
#[test]
fn png_and_jpeg_share_cancellable_decode_admission_and_release_failed_allocations() {
    use std::{sync::mpsc, time::Duration};
    struct Input {
        bytes: Cursor<Vec<u8>>,
        done: Option<mpsc::SyncSender<()>>,
    }
    impl Read for Input {
        fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
            let n = self.bytes.read(out)?;
            if n == 0 {
                if let Some(done) = self.done.take() {
                    done.send(()).unwrap();
                }
            }
            Ok(n)
        }
    }
    impl std::io::Seek for Input {
        fn seek(&mut self, at: std::io::SeekFrom) -> std::io::Result<u64> {
            std::io::Seek::seek(&mut self.bytes, at)
        }
    }
    for name in ["rgba16.png", "progressive.jpg"] {
        let resources = limits::Resources::new(8 << 20, 64 << 20, 1, 1).unwrap();
        let blobs = MemoryBlobStore::with_resources(resources.clone(), 4 << 20, 0, None).unwrap();
        let first = resources.decode.acquire().unwrap();
        let second = resources.decode.acquire().unwrap();
        let cancel = CancelToken::default();
        let worker_cancel = cancel.clone();
        let (done, read) = mpsc::sync_channel(1);
        let (send, result) = mpsc::sync_channel(1);
        let mut input = Input {
            bytes: Cursor::new(data(name)),
            done: Some(done),
        };
        let worker = std::thread::spawn(move || {
            let r = import(
                &mut input,
                &options(ProfilePolicy::ExplicitDefaultSRgb),
                &blobs,
                &worker_cancel,
            );
            send.send(r.map(|_| ())).unwrap();
        });
        read.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(matches!(
            result.recv_timeout(Duration::from_millis(40)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        cancel.cancel();
        let value = result.recv_timeout(Duration::from_secs(1));
        drop(first);
        drop(second);
        worker.join().unwrap();
        assert_eq!(value.unwrap(), Err(FormatError::Core(CoreError::Cancelled)));
        assert_eq!(resources.cpu.used(), 0);
        assert_eq!(resources.scratch.used(), 0);
    }
    let resources = limits::Resources::new(8 << 20, 8 << 20, 1, 1).unwrap();
    let store = MemoryBlobStore::with_resources(resources.clone(), 4 << 20, 0, None).unwrap();
    assert!(matches!(
        import(
            &mut Cursor::new(data("rgba16.png")),
            &options(ProfilePolicy::ExplicitDefaultSRgb),
            &store,
            &CancelToken::default()
        ),
        Err(FormatError::Core(CoreError::ResourceLimit(_)))
    ));
    assert_eq!(resources.cpu.used(), 0);
    assert_eq!(resources.scratch.used(), 0);
}

#[test]
fn common_tiff_large_single_strip_uses_admitted_pixel_budget_not_metadata_cap() {
    // A normal 3 MP RGB16 single strip exceeds the metadata cap. Pixel codec
    // allocations must instead follow the preflighted/admitted image budget.
    let mut bytes = data("rgb16.tiff");
    let tags = tiff_tags(&bytes);
    let pixel_at = tags.iter().find(|t| t.0 == 273).unwrap().3 as usize;
    let (width, height) = (2048u32, 1536u32);
    let length = width as usize * height as usize * 6;
    let directory = u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize;
    for i in 0..tags.len() {
        let at = directory + 2 + i * 12;
        let tag = u16::from_le_bytes(bytes[at..at + 2].try_into().unwrap());
        let value = match tag {
            256 => Some(width),
            257 | 278 => Some(height),
            279 => Some(length as u32),
            _ => None,
        };
        if let Some(value) = value {
            bytes[at + 8..at + 12].copy_from_slice(&value.to_le_bytes());
        }
    }
    bytes.truncate(pixel_at);
    bytes.resize(pixel_at + length, 0);
    let pixel = [12345u16, 23456, 45678]
        .into_iter()
        .flat_map(u16::to_le_bytes)
        .collect::<Vec<_>>();
    for p in bytes[pixel_at..].chunks_exact_mut(6) {
        p.copy_from_slice(&pixel);
    }
    let resources = limits::Resources::new(32 << 20, 64 << 20, 1, 1).unwrap();
    let limits = ResourceLimits::new(4_000_000, 64 << 20, 24 << 20)
        .unwrap()
        .with_resources(resources.clone());
    let (w, h, samples) = decode_tiff16(&bytes, &limits).unwrap();
    assert_eq!((w, h), (width, height));
    assert!(samples
        .chunks_exact(4)
        .all(|p| p == [12345, 23456, 45678, 65535]));
    assert_eq!(resources.scratch.used(), 0);
    assert!(resources.cpu.used() >= samples.len() * 2);
    drop(samples);
    assert_eq!(resources.cpu.used(), 0);
}

#[test]
fn embedded_icc_import_streams_row_strips_under_tight_scratch_budget() {
    // Build a 2048x2048 PNG with an embedded LinearRec2020 ICC profile.
    // PNG decode peaks at ~45 MiB scratch (2 * 16 MiB metadata + 1 MiB + 12 MiB RGB8),
    // whereas whole-frame float32 ICC normalization would require ~54 MiB scratch
    // (48 MiB float32 RGB input + 5.5 MiB LCMS chunk/native). Row-strip streaming
    // stays well inside a 48 MiB scratch budget.
    let (width, height) = (2048u32, 2048u32);
    let mut pixels = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            pixels.extend_from_slice(&[
                (x as f32) / (width as f32),
                (y as f32) / (height as f32),
                0.35,
                1.0,
            ]);
        }
    }
    let store = MemoryBlobStore::default();
    let frame_in = LinearFrame::new(width, height, pixels, &ResourceLimits::default()).unwrap();
    let source = stage_frame(
        &frame_in,
        None,
        "icc-stream".into(),
        &store,
        &CancelToken::default(),
    )
    .unwrap();
    let source_id = source.id();
    let sources = std::sync::Arc::new(SourceStore::new(vec![source], store.shared()).unwrap());
    let state = DocumentState::from_source(source_id, &sources).unwrap();
    let doc = Document::new(state, sources, HistoryLimits::default()).unwrap();
    let (encoded, _) = export_bytes(
        &doc.snapshot(),
        ExportFormat::Png {
            space: RgbSpace::LinearRec2020,
            depth: RasterDepth::Eight,
            alpha: false,
        },
    );

    let full = frame(&load(&encoded, ProfilePolicy::HonorEmbedded));

    // 48 MiB scratch fits PNG decode (~45 MiB) and row-strip ICC normalization,
    // while remaining strictly below whole-frame float32 ICC scratch (~54 MiB).
    let resources = limits::Resources::new(512 << 20, 48 << 20, 1, 1).unwrap();
    let tight_store =
        MemoryBlobStore::with_resources(resources.clone(), 256 << 20, 0, None).unwrap();
    let mut opt = options(ProfilePolicy::HonorEmbedded);
    opt.limits = ResourceLimits::default().with_resources(resources.clone());
    let streamed = import(
        &mut Cursor::new(&encoded),
        &opt,
        &tight_store,
        &CancelToken::default(),
    )
    .expect("row-strip ICC normalization must succeed under tight scratch");
    let got = frame(&streamed);
    assert_eq!((got.width(), got.height()), (width, height));
    assert_eq!(got.pixels(), full.pixels());
    assert_eq!(resources.scratch.used(), 0);
}
