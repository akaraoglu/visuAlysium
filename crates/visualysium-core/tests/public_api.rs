use std::{io::Cursor, sync::Arc};
use visualysium_core::{ops::OperationKind, *};
fn document(w: u32, h: u32) -> Document {
    let store = MemoryBlobStore::default();
    let f = LinearFrame::new(
        w,
        h,
        (0..w * h)
            .flat_map(|i| [-2. + i as f32 / 1000., 2., 0.5, (i % 3) as f32 / 2.])
            .collect(),
        &ResourceLimits::default(),
    )
    .unwrap();
    let record = stage_frame(
        &f,
        None,
        "generated".into(),
        &store,
        &CancelToken::default(),
    )
    .unwrap();
    let id = record.id();
    let sources = Arc::new(SourceStore::new(vec![record], store.shared()).unwrap());
    Document::new(
        DocumentState::from_source(id, &sources).unwrap(),
        sources,
        HistoryLimits::default(),
    )
    .unwrap()
}
fn exposure(d: &Document, ev: f32) -> EditCommand {
    EditCommand::SetOperation {
        layer: d.snapshot().state.roots()[0],
        at: 0,
        operation: Operation::new(OperationKind::Exposure { ev }).unwrap(),
    }
}
#[test]
fn external_selection_preparation_one_undo_and_wrong_document_equal_revision() {
    let mut d = document(3, 2);
    let mut other = document(3, 2);
    let base = d.snapshot();
    let limits = ResourceLimits::default().with_resources(base.sources.blobs().resources());
    let scratch =
        MemoryBlobStore::with_resources(limits.resources().clone(), 4 << 20, 0, None).unwrap();
    let renderer = Renderer::new(
        RendererConfig {
            limits: limits.clone(),
            threads: 1,
            preference: BackendPreference::Cpu,
            ..Default::default()
        },
        scratch.shared(),
        None,
    )
    .unwrap();
    let cancel = CancelToken::default();
    let prepare = || {
        prepare_selection(
            &base,
            SelectionRequest::Shape {
                shape: SelectionShape::Rectangle {
                    min: [1., 0.],
                    max: [2., 2.],
                },
                combine: SelectionCombine::Replace,
                finish: SelectionFinish::default(),
            },
            &renderer,
            &scratch,
            &limits,
            &cancel,
        )
        .unwrap()
    };
    let original = other.project_hash().unwrap();
    assert!(matches!(
        other.apply_selection(prepare(), &cancel),
        Err(CoreError::StalePreimage)
    ));
    assert_eq!(other.project_hash().unwrap(), original);
    let prepared = prepare();
    let history = d.capture_project().unwrap().history().len();
    let tile = prepared
        .coverage_tile(TileCoord { x: 0, y: 0, mip: 0 }, &cancel)
        .unwrap()
        .unwrap();
    assert_eq!(tile.channels(), 1);
    assert_eq!(tile.sample(0, 0), &[0.]);
    assert_eq!(tile.sample(1, 0), &[1.]);
    assert_eq!(d.snapshot().state_id, base.state_id);
    assert!(!d.document_dirty());
    assert_eq!(d.capture_project().unwrap().history().len(), history);
    let mask = prepared.mask().unwrap().clone();
    assert_eq!(
        prepared.extent(),
        RectI {
            x: 0,
            y: 0,
            width: 3,
            height: 2
        }
    );
    assert!(d.snapshot().sources.record(mask.source).is_err());
    d.apply_selection(prepared, &cancel).unwrap();
    let selected = d.snapshot();
    assert_eq!(selected.state.selection().unwrap().source, mask.source);
    d.undo().unwrap();
    assert_eq!(d.snapshot().state_id, base.state_id);
    assert!(d.undo().is_err());
    d.redo().unwrap();
    assert_eq!(d.snapshot().state_id, selected.state_id);
    assert!(d.redo().is_err());
}
#[test]
fn atomic_revisions_transactions_snapshots_and_dirty_roots() {
    let mut d = document(257, 7);
    let base = d.snapshot();
    let root = d.project_hash().unwrap();
    let edit = exposure(&d, 1.);
    assert!(matches!(
        d.apply(Revision(9), edit),
        Err(CoreError::RevisionConflict { .. })
    ));
    assert_eq!(d.project_hash().unwrap(), root);
    let tx = d.begin(d.revision(), "gesture".into()).unwrap();
    assert!(matches!(
        d.begin(d.revision(), "nested".into()),
        Err(CoreError::TransactionConflict)
    ));
    let edit = exposure(&d, 1.);
    let preview = d.update(tx, edit).unwrap();
    assert_ne!(preview.snapshot.state_id, base.state_id);
    assert_eq!(d.snapshot().state_id, base.state_id);
    assert_eq!(d.project_hash().unwrap(), root);
    d.abort(tx).unwrap();
    assert_eq!(d.revision(), Revision(0));
    let edit = exposure(&d, 1.);
    d.apply(d.revision(), edit).unwrap();
    let edited = d.snapshot();
    d.undo().unwrap();
    assert_eq!(d.snapshot().state_id, base.state_id);
    assert_eq!(d.revision(), Revision(2));
    assert!(!d.document_dirty());
    assert!(d.project_dirty().unwrap());
    d.redo().unwrap();
    assert_eq!(d.snapshot().state_id, edited.state_id);
    let sid = d.name_snapshot(d.revision(), "named".into()).unwrap();
    d.mark_saved().unwrap();
    assert!(!d.project_dirty().unwrap());
    d.remove_snapshot(sid).unwrap();
    assert!(d.project_dirty().unwrap());
    d.undo().unwrap();
    d.restore_snapshot(d.revision(), sid).unwrap();
    d.undo().unwrap();
    let edit = exposure(&d, 2.);
    d.apply(d.revision(), edit).unwrap();
    assert!(d.redo().is_err());
    assert!(d.name_snapshot(d.revision(), "".into()).is_err());
}
#[test]
fn stale_patch_locks_graph_and_cow() {
    let mut d = document(257, 7);
    let snap = d.snapshot();
    let layer = snap.state.roots()[0];
    let hash = TileOverlay::default().hash();
    let patch = TilePatch {
        base: StateId(ContentHash([9; 32])),
        tiles: Default::default(),
    };
    assert_eq!(
        d.apply(
            d.revision(),
            EditCommand::PaintTiles {
                layer,
                before: hash,
                patch
            }
        )
        .unwrap_err(),
        CoreError::StalePreimage
    );
    d.apply(
        d.revision(),
        EditCommand::SetLayer {
            layer,
            patch: LayerPatch {
                locked: Some(true),
                ..Default::default()
            },
        },
    )
    .unwrap();
    let edit = exposure(&d, 1.);
    assert_eq!(
        d.apply(d.revision(), edit).unwrap_err(),
        CoreError::Locked(layer)
    );
    d.undo().unwrap();
    let before = d.project_hash().unwrap();
    assert!(d
        .apply(
            d.revision(),
            EditCommand::MoveLayer {
                layer,
                to: LayerPosition {
                    parent: Some(layer),
                    at: 0
                }
            }
        )
        .is_err());
    assert_eq!(d.project_hash().unwrap(), before);
    assert!(d
        .apply(
            d.revision(),
            EditCommand::SetLayer {
                layer,
                patch: LayerPatch {
                    clipped_to: Some(Some(layer)),
                    ..Default::default()
                }
            }
        )
        .is_err());
    let coord = TileCoord { x: 1, y: 0, mip: 0 };
    let tile = LinearTile::new(1, 7, vec![0.25; 28], &ResourceLimits::default()).unwrap();
    let bytes = tile.encode();
    let store = snap.sources.blobs();
    let new_hash = store
        .put(
            BlobKind::LinearPixels,
            &mut Cursor::new(&bytes),
            bytes.len() as u64,
            &CancelToken::default(),
        )
        .unwrap();
    let patch = TilePatch {
        base: d.snapshot().state_id,
        tiles: [(coord, new_hash)].into_iter().collect(),
    };
    d.apply(
        d.revision(),
        EditCommand::PaintTiles {
            layer,
            before: hash,
            patch,
        },
    )
    .unwrap();
    assert_ne!(d.snapshot().state_id, snap.state_id);
    let renderer = Renderer::cpu(ResourceLimits::default());
    let old = renderer.render(&snap, &CancelToken::default()).unwrap();
    let new = renderer
        .render(&d.snapshot(), &CancelToken::default())
        .unwrap();
    assert_ne!(
        &old.pixels()[256 * 4..257 * 4],
        &new.pixels()[256 * 4..257 * 4]
    );
    d.undo().unwrap();
    assert_eq!(d.snapshot().state_id, snap.state_id);
}
#[test]
fn tile_bytes_padding_and_mip_seams() {
    let mut d = document(513, 7);
    let edit = exposure(&d, 1.);
    d.apply(d.revision(), edit).unwrap();
    let snap = d.snapshot();
    let source = snap.sources.record(snap.state.source()).unwrap();
    let edge = snap
        .sources
        .tile(
            source.id(),
            TileCoord { x: 2, y: 0, mip: 0 },
            &CancelToken::default(),
        )
        .unwrap();
    assert_eq!((edge.width(), edge.height()), (1, 7));
    let bytes = edge.encode();
    assert_eq!(
        &bytes[..16],
        &[b'V', b'L', b'Y', b'S', b'T', b'I', b'L', b'E', 1, 0, 1, 0, 7, 0, 4, 1]
    );
    assert_eq!(edge.hash(), ContentHash::bytes(&bytes));
    assert_eq!(bytes.len(), 16 + 7 * 16);
    assert!(edge.padded_samples()[4..1024].iter().all(|v| *v == 0.));
    assert!(snap
        .sources
        .tile(
            source.id(),
            TileCoord { x: 3, y: 0, mip: 0 },
            &CancelToken::default()
        )
        .is_err());
    let renderer = Renderer::cpu(ResourceLimits::default());
    let frame = renderer.render(&snap, &CancelToken::default()).unwrap();
    let r = renderer
        .submit(RenderRequest {
            snapshot: snap,
            preview: None,
            view_epoch: 42,
            roi: RectI {
                x: 0,
                y: 0,
                width: 513,
                height: 7,
            },
            mip: 1,
            purpose: RenderPurpose::Export,
            quality: Quality::Full,
            colour: ColourPipeline::working(),
            cancel: CancelToken::default(),
        })
        .unwrap()
        .wait()
        .unwrap();
    assert_eq!(r.view_epoch, 42);
    assert_eq!(r.pixels.tiles.len(), 2);
    for (coord, tile) in r.pixels.tiles {
        for y in 0..tile.height() {
            for x in 0..tile.width() {
                let px = (coord.x * 256 + x) * 2;
                let py = y * 2;
                let mut sums = [0f64; 4];
                let mut count = 0.;
                for yy in py..(py + 2).min(7) {
                    for xx in px..(px + 2).min(513) {
                        let p = &frame.pixels()[((yy * 513 + xx) * 4) as usize..];
                        for k in 0..3 {
                            sums[k] += p[k] as f64 * p[3] as f64;
                        }
                        sums[3] += p[3] as f64;
                        count += 1.;
                    }
                }
                let p = tile.sample(x, y);
                assert!((p[3] as f64 - sums[3] / count).abs() < 1e-6);
                for k in 0..3 {
                    let expected = if sums[3] / count > 1e-8 {
                        sums[k] / sums[3]
                    } else {
                        0.
                    };
                    assert!((p[k] as f64 - expected).abs() < 1e-5);
                }
            }
        }
    }
}
#[test]
fn unsupported_and_cancel_are_explicit() {
    let mut d = document(1, 1);
    let id = d.snapshot().state.roots()[0];
    d.apply(
        d.revision(),
        EditCommand::SetOperation {
            layer: id,
            at: 0,
            operation: Operation::new(OperationKind::GaussianBlur { sigma_px: 0. }).unwrap(),
        },
    )
    .unwrap();
    let frame = Renderer::cpu(ResourceLimits::default())
        .render(&d.snapshot(), &CancelToken::default())
        .unwrap();
    assert_eq!(frame.pixels(), &[-2., 2., 0.5, 0.]);
    assert_eq!(
        OperationKind::GaussianBlur { sigma_px: 0. }
            .apply(&frame, &ResourceLimits::default())
            .unwrap()
            .pixels(),
        frame.pixels()
    );
    let mut future = Operation::new(OperationKind::Exposure { ev: 1. }).unwrap();
    future.algorithm_version = 2;
    assert!(matches!(
        d.apply(
            d.revision(),
            EditCommand::SetOperation {
                layer: id,
                at: 0,
                operation: future
            }
        ),
        Err(CoreError::UnsupportedAlgorithm {
            tag: "Exposure",
            version: 2
        })
    ));
    let cancel = CancelToken::default();
    cancel.cancel();
    assert!(matches!(
        Renderer::cpu(ResourceLimits::default()).render(&d.snapshot(), &cancel),
        Err(CoreError::Cancelled)
    ));
}

#[test]
fn external_paint_brush_erase_gradient_clone_one_undo_each() {
    let mut d = document(1, 1);
    let snapshot = d.snapshot();
    let layer = snapshot.state.roots()[0];
    let LayerKind::Raster { source, .. } = snapshot.state.layer(layer).unwrap().kind else {
        unreachable!()
    };
    let target = PaintTarget { layer, source };
    let limits = ResourceLimits::default().with_resources(snapshot.sources.blobs().resources());
    let scratch =
        MemoryBlobStore::with_resources(limits.resources().clone(), 8 << 20, 0, None).unwrap();
    let renderer = Renderer::new(
        RendererConfig {
            limits: limits.clone(),
            threads: 1,
            preference: BackendPreference::Cpu,
            ..Default::default()
        },
        scratch.shared(),
        None,
    )
    .unwrap();
    let curve = [
        PressureKnot {
            pressure: 0.,
            value: 1.,
        },
        PressureKnot {
            pressure: 1.,
            value: 1.,
        },
    ];
    let tip = BrushTip {
        radius: 0.5,
        hardness: 1.,
        opacity: 1.,
        flow: 1.,
        radius_curve: &curve,
        opacity_curve: &curve,
    };
    let path = [PathSample {
        document: [0.5, 0.5],
        pressure: 1.,
    }];
    let stops = [
        GradientStop {
            at: 0.,
            rgba: [-2., 8., 0.5, 1.],
        },
        GradientStop {
            at: 1.,
            rgba: [0., 0., 0., 0.],
        },
    ];
    let cancel = CancelToken::default();
    for input in [
        PaintInput::Brush {
            path: &path,
            tip,
            rgb: [-1., 2., 0.25],
        },
        PaintInput::Eraser { path: &path, tip },
        PaintInput::Gradient {
            kind: GradientKind::Linear,
            start: [0.5, 0.5],
            end: [0.5, 0.5],
            stops: &stops,
            extend: GradientExtend::Clamp,
            opacity: 1.,
        },
        PaintInput::Clone {
            path: &path,
            tip,
            sampling: CloneSampling::CurrentLayerRaw { layer, source },
            offset_document: [0., 0.],
            aligned: true,
        },
        PaintInput::Clone {
            path: &path,
            tip,
            sampling: CloneSampling::MergedAppearanceToRaw,
            offset_document: [0., 0.],
            aligned: false,
        },
    ] {
        let before = d.snapshot().state_id;
        let entries = d.capture_project().unwrap().history().len();
        let prepared = prepare_stroke(
            &d.snapshot(),
            StrokeSpec {
                target,
                input,
                seed: 42,
            },
            &renderer,
            &scratch,
            &limits,
            &cancel,
        )
        .unwrap();
        d.apply_stroke(prepared, &cancel).unwrap();
        let after = d.snapshot().state_id;
        assert_eq!(d.capture_project().unwrap().history().len(), entries + 1);
        d.undo().unwrap();
        assert_eq!(d.snapshot().state_id, before);
        d.redo().unwrap();
        assert_eq!(d.snapshot().state_id, after);
    }
    assert_eq!(
        renderer.render(&d.snapshot(), &cancel).unwrap().pixels(),
        &[-2., 8., 0.5, 1.]
    );
}
