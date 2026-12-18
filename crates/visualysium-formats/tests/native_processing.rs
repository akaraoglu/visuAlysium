use std::{
    io::{Cursor, Read},
    path::Path,
    sync::Arc,
    time::Instant,
};
use visualysium_core::{ops::OperationKind, *};
use visualysium_formats::{native::*, recovery::*};

struct Temp(std::path::PathBuf);
impl Temp {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("vlys-t015-processing-{}", uuid::Uuid::new_v4()));
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&p).unwrap();
        Self(p)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn document() -> (Document, MemoryBlobStore, LinearFrame) {
    let store = MemoryBlobStore::memory(128 << 20).unwrap();
    let pixels = (0..257)
        .flat_map(|i| {
            let v = -4. + i as f32 * 20. / 256.;
            [
                v,
                0.5 + v * 0.3,
                1. - v * 0.2,
                [0., 1e-9, 0.01, 0.5, 1.][i % 5],
            ]
        })
        .collect();
    let frame = LinearFrame::new(257, 1, pixels, &ResourceLimits::default()).unwrap();
    let r = stage_frame(
        &frame,
        None,
        "T015 native numeric".into(),
        &store,
        &CancelToken::default(),
    )
    .unwrap();
    let sources = Arc::new(SourceStore::new(vec![r.clone()], store.shared()).unwrap());
    let doc = Document::new(
        DocumentState::from_source(r.id(), &sources).unwrap(),
        sources,
        HistoryLimits::default(),
    )
    .unwrap();
    (doc, store, frame)
}
fn png_matches(path: &Path, frame: &LinearFrame) {
    let mut archive = zip::ZipArchive::new(std::fs::File::open(path).unwrap()).unwrap();
    let mut bytes = vec![];
    archive
        .by_name("preview/merged.png")
        .unwrap()
        .read_to_end(&mut bytes)
        .unwrap();
    let mut reader = png::Decoder::new(Cursor::new(bytes)).read_info().unwrap();
    assert_eq!(
        (reader.info().width, reader.info().height),
        (frame.width(), frame.height())
    );
    let mut actual = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut actual).unwrap();
    assert_eq!(info.color_type, png::ColorType::Rgba);
    assert_eq!(info.bit_depth, png::BitDepth::Eight);
    // Independent f64 SDR convenience-preview reference. Native previews
    // currently clip D rather than applying the export tone mapper.
    let matrix = [
        [1.6604910021, -0.5876411388, -0.0728498633],
        [-0.1245504745, 1.1328998971, -0.0083494226],
        [-0.0181507634, -0.1005788980, 1.1187296614],
    ];
    for (p, a) in frame.pixels().chunks_exact(4).zip(actual.chunks_exact(4)) {
        for c in 0..3 {
            let v: f64 = (0..3).map(|i| matrix[c][i] * p[i] as f64).sum();
            let encoded = v.signum()
                * if v.abs() <= 0.0031308 {
                    12.92 * v.abs()
                } else {
                    1.055 * v.abs().powf(1. / 2.4) - 0.055
                };
            let expected = (encoded.clamp(0., 1.) * 255.).round_ties_even() as u8;
            assert!(
                a[c].abs_diff(expected) <= 1,
                "preview RGB {a:?} expected channel {c}={expected}"
            );
        }
        assert_eq!(a[3], (p[3] * 255.).round_ties_even() as u8);
    }
}

#[test]
fn native_compositor_preview_and_recovery_have_real_fractional_alpha_pixels() {
    let (original, store, input) = document();
    let snapshot = original.snapshot();
    let source = snapshot.state.source();
    let mut entries = vec![];
    for x in 0..2 {
        let width = if x == 0 { 256 } else { 1 };
        let tile = LinearTile::with_channels(
            width,
            1,
            1,
            &vec![0.5; width as usize],
            &ResourceLimits::default(),
        )
        .unwrap();
        let bytes = tile.encode();
        let hash = store
            .put(
                BlobKind::LinearPixels,
                &mut Cursor::new(&bytes),
                bytes.len() as u64,
                &CancelToken::default(),
            )
            .unwrap();
        entries.push(TileEntry {
            coord: TileCoord { x, y: 0, mip: 0 },
            hash,
            width: width as u16,
            height: 1,
            channels: 1,
            byte_length: bytes.len() as u32,
        });
    }
    let mask = SourceRecord::new(None, 257, 1, 1, entries, "C6 mask".into()).unwrap();
    let mask_ref = MaskRef {
        source: mask.id(),
        mask_to_owner: Homography::default(),
        enabled: true,
    };
    let sources = Arc::new(snapshot.sources.with_source(mask).unwrap());
    let mut text = Layer::raster("saved text".into(), source);
    text.kind = LayerKind::Text {
        fallback: source,
        spec: TextSpec {
            text: String::new(),
            runs: vec![],
            alignment: TextAlignment::Left,
            line_spacing: 1.,
            layout_width: 257.,
            transform: Homography::default(),
            engine: "saved fixture".into(),
            engine_version: "1".into(),
            fallback_hash: source.0,
        },
    };
    text.opacity = 0.5;
    text.mask = Some(mask_ref.clone());
    let mut raster = Layer::raster("clipped raster".into(), source);
    raster.clipped_to = Some(text.id);
    let mut clipped = Layer::raster("clipped adjustment".into(), source);
    clipped.kind = LayerKind::Adjustment {
        ops: vec![Operation::new(OperationKind::Exposure { ev: 1. }).unwrap()],
    };
    clipped.clipped_to = Some(text.id);
    clipped.opacity = 0.5;
    let mut group = Layer::raster("isolated".into(), source);
    group.kind = LayerKind::Group {
        children: vec![text.id, raster.id, clipped.id],
    };
    group.mask = Some(mask_ref);
    group.opacity = 0.5;
    let mut adjustment = Layer::raster("ordinary adjustment".into(), source);
    adjustment.kind = LayerKind::Adjustment {
        ops: vec![Operation::new(OperationKind::Exposure { ev: 1. }).unwrap()],
    };
    adjustment.opacity = 0.25;
    let state = DocumentState::new(
        CanvasSpec::new(257, 1).unwrap(),
        vec![group.id, adjustment.id],
        vec![text, raster, clipped, group, adjustment],
        None,
        ProfileSet::default(),
        Metadata::default(),
        &sources,
    )
    .unwrap();
    let mut doc = Document::new(state, sources, HistoryLimits::default()).unwrap();
    let expected = LinearFrame::new(
        257,
        1,
        input
            .pixels()
            .chunks_exact(4)
            .flat_map(|p| {
                let alpha = p[3] / 16.;
                let rgb = if alpha > 1e-8 {
                    [p[0] * 1.875, p[1] * 1.875, p[2] * 1.875]
                } else {
                    [0.; 3]
                };
                [rgb[0], rgb[1], rgb[2], alpha]
            })
            .collect(),
        &ResourceLimits::default(),
    )
    .unwrap();
    let dir = Temp::new();
    let path = dir.0.join("compositor.vlys");
    let capture = doc.capture_project().unwrap();
    let canonical = canonical_bytes(&capture).unwrap();
    save_native(
        &capture,
        &path,
        &SaveOptions::default(),
        &CancelToken::default(),
    )
    .unwrap();
    png_matches(&path, &expected);
    let sink = MemoryBlobStore::memory(128 << 20).unwrap();
    let loaded = load_native(
        &path,
        &LoadOptions::default(),
        &sink,
        &CancelToken::default(),
    )
    .unwrap();
    assert!(loaded.preview_available);
    assert_eq!(
        *canonical_bytes(&loaded.document.capture_project().unwrap()).unwrap(),
        *canonical
    );
    let recovery = Temp::new();
    let mut journal = RecoverySession::open_private(&recovery.0, SaveOptions::default()).unwrap();
    journal.replay(&store, &CancelToken::default()).unwrap();
    journal.queue(&capture, Instant::now()).unwrap();
    journal
        .flush(Instant::now(), &CancelToken::default())
        .unwrap();
    drop(journal);
    let mut journal = RecoverySession::open_private(&recovery.0, SaveOptions::default()).unwrap();
    let recovered = journal
        .replay(&sink, &CancelToken::default())
        .unwrap()
        .project
        .unwrap();
    assert!(recovered.preview_available);
    assert_eq!(
        *canonical_bytes(&recovered.document.capture_project().unwrap()).unwrap(),
        *canonical
    );
    // A prepared bake of this same native state remains one editable undo step.
    let before = doc.snapshot().state_id;
    let p = PreparedMerge::bake(
        &doc.snapshot(),
        doc.snapshot().state.roots().to_vec(),
        BakeAction::Merge,
        &CancelToken::default(),
    )
    .unwrap();
    doc.apply_bake(p, &CancelToken::default()).unwrap();
    doc.undo().unwrap();
    assert_eq!(doc.snapshot().state_id, before);
}

// Independent monolithic oracle for this one-row native fixture. Vertical
// detail clamping duplicates the same row and cancels in normalization.
fn spatial_reference(kind: &OperationKind, input: &LinearFrame) -> Option<Vec<f32>> {
    use OperationKind::*;
    let width = input.width() as i64;
    let sample = |x: i64| -> [f64; 4] {
        let at = x.clamp(0, width - 1) as usize * 4;
        std::array::from_fn(|k| input.pixels()[at + k] as f64)
    };
    let sinc = |v: f64| {
        if v == 0. {
            1.
        } else {
            let p = std::f64::consts::PI * v;
            p.sin() / p
        }
    };
    let lanczos = |v: f64| {
        if v.abs() < 3. {
            sinc(v) * sinc(v / 3.)
        } else {
            0.
        }
    };
    let mut out = Vec::new();
    for x in 0..width {
        let center = sample(x);
        let mut result = center;
        match kind {
            GaussianBlur { sigma_px } | Unsharp { sigma_px, .. } => {
                if *sigma_px == 0. {
                    out.extend(center.map(|v| v as f32));
                    continue;
                }
                let r = (3. * *sigma_px as f64).ceil() as i64;
                let mut sum = [0.; 4];
                let mut norm = 0.;
                for dx in -r..=r {
                    let w = (-(dx * dx) as f64 / (2. * (*sigma_px as f64).powi(2))).exp();
                    let p = sample(x + dx);
                    norm += w;
                    for k in 0..3 {
                        sum[k] += w * p[3] * p[k];
                    }
                    sum[3] += w * p[3];
                }
                let colour: [f64; 3] = std::array::from_fn(|k| {
                    if sum[3] / norm > 1e-8 {
                        sum[k] / sum[3]
                    } else {
                        0.
                    }
                });
                if let Unsharp {
                    amount, threshold, ..
                } = kind
                {
                    if center[3] == 0. {
                        result = [0.; 4];
                    } else {
                        let dy = [0.2627, 0.6780, 0.0593]
                            .into_iter()
                            .enumerate()
                            .map(|(k, w)| w * (center[k] - colour[k]))
                            .sum::<f64>();
                        if dy.abs() >= *threshold as f64 {
                            for k in 0..3 {
                                result[k] += *amount as f64 * (center[k] - colour[k]);
                            }
                        }
                    }
                } else {
                    result = if sum[3] / norm > 1e-8 {
                        [colour[0], colour[1], colour[2], sum[3] / norm]
                    } else {
                        [0.; 4]
                    };
                }
            }
            BilateralDenoise {
                spatial_px,
                range,
                strength,
            } => {
                if center[3] == 0. {
                    result = [0.; 4];
                } else {
                    let r = (3. * *spatial_px as f64).ceil() as i64;
                    let mut sum = [0.; 4];
                    for dx in -r..=r {
                        let p = sample(x + dx);
                        let distance = (0..3).map(|k| (p[k] - center[k]).powi(2)).sum::<f64>();
                        let w = (-(dx * dx) as f64 / (2. * (*spatial_px as f64).powi(2))
                            - distance / (2. * (*range as f64).powi(2)))
                        .exp()
                            * p[3];
                        for k in 0..3 {
                            sum[k] += w * p[k];
                        }
                        sum[3] += w;
                    }
                    for k in 0..3 {
                        result[k] += *strength as f64
                            * ((if sum[3] > 1e-8 { sum[k] / sum[3] } else { 0. }) - center[k]);
                    }
                }
            }
            Vignette {
                center: origin,
                radii,
                softness,
                ev,
            } => {
                if center[3] == 0. {
                    result = [0.; 4];
                } else {
                    let d = ((((x as f64 + 0.5) / width as f64 - origin[0] as f64)
                        / radii[0] as f64)
                        .powi(2)
                        + ((0.5 - origin[1] as f64) / radii[1] as f64).powi(2))
                    .sqrt();
                    let t = ((d - 1. + *softness as f64) / *softness as f64).clamp(0., 1.);
                    let gain = 2f64.powf(*ev as f64 * t * t * (3. - 2. * t));
                    for value in result.iter_mut().take(3) {
                        *value *= gain;
                    }
                }
            }
            Resample {
                transform,
                sampling: ops::Sampling::Lanczos3,
            } => {
                // The persisted fixture is a translation; assert its exact
                // parameters so future fixture changes cannot use this oracle.
                assert_eq!(transform.matrix(), &[1., 0., 0.25, 0., 1., 0.5, 0., 0., 1.]);
                let (sx, sy) = (x as f64 + 0.25, 0.);
                let mut sum = [0.; 4];
                let mut norm = 0.;
                for py in -4i64..=4 {
                    for px in x - 4..=x + 4 {
                        let w = lanczos(sx - px as f64 - 0.5) * lanczos(sy - py as f64 - 0.5);
                        norm += w;
                        if py == 0 && (0..width).contains(&px) {
                            let p = sample(px);
                            for k in 0..3 {
                                sum[k] += w * p[k] * p[3];
                            }
                            sum[3] += w * p[3];
                        }
                    }
                }
                let a = (sum[3] / norm).clamp(0., 1.);
                result = if a > 1e-8 {
                    [sum[0] / norm / a, sum[1] / norm / a, sum[2] / norm / a, a]
                } else {
                    [0.; 4]
                };
            }
            _ => return None,
        }
        out.extend(result.map(|v| v as f32));
    }
    Some(out)
}

#[test]
fn every_new_supported_operation_roundtrips_float_results_png_history_and_recovery() {
    #[derive(serde::Deserialize)]
    struct Fixture {
        operations: Vec<OperationKind>,
    }
    let fixture: Fixture = serde_json::from_str(include_str!(
        "../../../results/T013-evidence/operations-v1.json"
    ))
    .unwrap();
    let temp = Temp::new();
    let mut count = 0;
    for (case, kind) in fixture.operations.into_iter().enumerate() {
        let (mut doc, store, source) = document();
        let original = doc.snapshot().state_id;
        let expected = kind.apply(&source, &ResourceLimits::default()).unwrap();
        if let Some(reference) = spatial_reference(&kind, &source) {
            for (i, (a, b)) in expected
                .pixels()
                .chunks_exact(4)
                .zip(reference.chunks_exact(4))
                .enumerate()
            {
                assert!((a[3] - b[3]).abs() <= 1e-4, "case {case}, alpha {i}");
                for k in 0..3 {
                    assert!(
                        (a[k] * a[3] - b[k] * b[3]).abs() <= 1e-4 + 5e-4 * (b[k] * b[3]).abs(),
                        "case {case}, premult {i}"
                    );
                    if a[3] > 1e-8 && b[3] > 1e-8 {
                        assert!(
                            (a[k] - b[k]).abs() <= 1e-4 + 5e-4 * b[k].abs(),
                            "case {case}, straight {i}"
                        );
                    }
                }
            }
        }
        doc.apply(
            doc.revision(),
            EditCommand::SetOperation {
                layer: doc.snapshot().state.roots()[0],
                at: 0,
                operation: Operation::new(kind).unwrap(),
            },
        )
        .unwrap();
        let current = doc.snapshot().state_id;
        let capture = doc.capture_project().unwrap();
        let canonical = canonical_bytes(&capture).unwrap();
        let renderer = Renderer::new(RendererConfig::default(), store.shared(), None).unwrap();
        let rendered = renderer
            .render(&doc.snapshot(), &CancelToken::default())
            .unwrap();
        assert_eq!(rendered.pixels(), expected.pixels(), "case {case}");
        let path = temp.0.join(format!("op-{case}.vlys"));
        save_native(
            &capture,
            &path,
            &SaveOptions::default(),
            &CancelToken::default(),
        )
        .unwrap();
        png_matches(&path, &expected);
        let recovery_dir = Temp::new();
        let mut session =
            RecoverySession::open_private(&recovery_dir.0, SaveOptions::default()).unwrap();
        session.replay(&store, &CancelToken::default()).unwrap();
        session.queue(&capture, Instant::now()).unwrap();
        session
            .flush(Instant::now(), &CancelToken::default())
            .unwrap();
        drop(session);
        drop(capture);
        drop(renderer);
        drop(doc);
        drop(store);
        let sink = MemoryBlobStore::memory(128 << 20).unwrap();
        let mut loaded = load_native(
            &path,
            &LoadOptions::default(),
            &sink,
            &CancelToken::default(),
        )
        .unwrap();
        assert!(loaded.preview_available, "case {case}");
        assert_eq!(
            *canonical_bytes(&loaded.document.capture_project().unwrap()).unwrap(),
            *canonical
        );
        let renderer = Renderer::new(RendererConfig::default(), sink.shared(), None).unwrap();
        assert_eq!(
            renderer
                .render(&loaded.document.snapshot(), &CancelToken::default())
                .unwrap()
                .pixels(),
            expected.pixels()
        );
        loaded.document.undo().unwrap();
        assert_eq!(loaded.document.snapshot().state_id, original);
        assert_eq!(
            renderer
                .render(&loaded.document.snapshot(), &CancelToken::default())
                .unwrap()
                .pixels(),
            source.pixels()
        );
        loaded.document.redo().unwrap();
        assert_eq!(loaded.document.snapshot().state_id, current);
        assert_eq!(
            renderer
                .render(&loaded.document.snapshot(), &CancelToken::default())
                .unwrap()
                .pixels(),
            expected.pixels()
        );
        let recovery_sink = MemoryBlobStore::memory(128 << 20).unwrap();
        let mut session =
            RecoverySession::open_private(&recovery_dir.0, SaveOptions::default()).unwrap();
        let replay = session
            .replay(&recovery_sink, &CancelToken::default())
            .unwrap();
        assert_eq!(replay.status, ReplayStatus::Complete);
        let recovered = replay.project.unwrap();
        assert!(recovered.preview_available);
        assert_eq!(
            *canonical_bytes(&recovered.document.capture_project().unwrap()).unwrap(),
            *canonical
        );
        let renderer =
            Renderer::new(RendererConfig::default(), recovery_sink.shared(), None).unwrap();
        assert_eq!(
            renderer
                .render(&recovered.document.snapshot(), &CancelToken::default())
                .unwrap()
                .pixels(),
            expected.pixels()
        );
        count += 1;
    }
    assert_eq!(count, 18);
}

#[test]
fn actual_prior_unavailable_v1_brightness_file_loads_and_current_resave_renders() {
    let temp = Temp::new();
    let prior = temp.0.join("prior.vlys");
    // Generated by the preserved pre-T015 writer, not by modifying today's
    // archive or synthesizing a stale status onto a supported save.
    let bytes =
        include_bytes!("../../../results/T015-evidence/pre-t015-brightness-unavailable-v1.vlys");
    std::fs::write(&prior, bytes).unwrap();
    let sink = MemoryBlobStore::memory(64 << 20).unwrap();
    let loaded = load_native(
        &prior,
        &LoadOptions::default(),
        &sink,
        &CancelToken::default(),
    )
    .unwrap();
    assert!(!loaded.preview_available);
    assert!(
        matches!(&loaded.preview_status,PreviewStatus::Unavailable(PreviewUnavailableReason::UnimplementedOperation {tag,version:1}) if tag=="Brightness")
    );
    let capture = loaded.document.capture_project().unwrap();
    let before = canonical_bytes(&capture).unwrap();
    let renderer = Renderer::new(RendererConfig::default(), sink.shared(), None).unwrap();
    let current_result = renderer
        .render(&loaded.document.snapshot(), &CancelToken::default())
        .unwrap();
    let resaved = temp.0.join("current.vlys");
    save_native(
        &capture,
        &resaved,
        &loaded.save_options(),
        &CancelToken::default(),
    )
    .unwrap();
    png_matches(&resaved, &current_result);
    let second_sink = MemoryBlobStore::memory(64 << 20).unwrap();
    let current = load_native(
        &resaved,
        &LoadOptions::default(),
        &second_sink,
        &CancelToken::default(),
    )
    .unwrap();
    assert!(current.preview_available);
    assert_eq!(
        *canonical_bytes(&current.document.capture_project().unwrap()).unwrap(),
        *before
    );
    assert_eq!(std::fs::read(prior).unwrap(), bytes);
}

#[test]
fn canvas_geometry_has_real_png_preview_and_reloaded_history_keeps_sources() {
    let (mut doc, store, source) = document();
    let original = doc.snapshot().state_id;
    let source_id = doc.snapshot().state.source();
    doc.apply(
        doc.revision(),
        EditCommand::SetCanvas {
            geometry: CanvasEdit::Rotate { quarter_turns: 1 },
        },
    )
    .unwrap();
    let flip = CanvasEdit::flip(doc.snapshot().state.canvas(), true).unwrap();
    doc.apply(doc.revision(), EditCommand::SetCanvas { geometry: flip })
        .unwrap();
    let crop = CanvasEdit::crop_rect(doc.snapshot().state.canvas(), [0., 64.25, 1., 192.75], None)
        .unwrap();
    doc.apply(doc.revision(), EditCommand::SetCanvas { geometry: crop })
        .unwrap();
    doc.apply(
        doc.revision(),
        EditCommand::SetCanvas {
            geometry: CanvasEdit::Resize {
                canvas: CanvasSpec::new(2, 17).unwrap(),
            },
        },
    )
    .unwrap();
    let renderer = Renderer::new(
        RendererConfig {
            threads: 1,
            ..Default::default()
        },
        store.shared(),
        None,
    )
    .unwrap();
    let expected = renderer
        .render(&doc.snapshot(), &CancelToken::default())
        .unwrap();
    assert_eq!((expected.width(), expected.height()), (2, 17));
    let capture = doc.capture_project().unwrap();
    let bytes = canonical_bytes(&capture).unwrap();
    let temp = Temp::new();
    let path = temp.0.join("canvas-geometry.vlys");
    save_native(
        &capture,
        &path,
        &SaveOptions::default(),
        &CancelToken::default(),
    )
    .unwrap();
    png_matches(&path, &expected);
    let sink = MemoryBlobStore::memory(128 << 20).unwrap();
    let mut loaded = load_native(
        &path,
        &LoadOptions::default(),
        &sink,
        &CancelToken::default(),
    )
    .unwrap();
    assert!(loaded.preview_available);
    assert_eq!(
        *canonical_bytes(&loaded.document.capture_project().unwrap()).unwrap(),
        *bytes
    );
    let renderer = Renderer::new(
        RendererConfig {
            threads: 1,
            ..Default::default()
        },
        sink.shared(),
        None,
    )
    .unwrap();
    assert_eq!(
        renderer
            .render(&loaded.document.snapshot(), &CancelToken::default())
            .unwrap()
            .pixels(),
        expected.pixels()
    );
    assert_eq!(loaded.document.snapshot().state.source(), source_id);
    for _ in 0..4 {
        loaded.document.undo().unwrap();
    }
    assert_eq!(loaded.document.snapshot().state_id, original);
    assert_eq!(
        renderer
            .render(&loaded.document.snapshot(), &CancelToken::default())
            .unwrap()
            .pixels(),
        source.pixels()
    );
}
