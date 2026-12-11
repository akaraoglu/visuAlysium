use std::{io::Cursor, sync::Arc};
use visualysium_core::*;

fn fixture(
    w: u32,
    h: u32,
    pixels: Vec<f32>,
) -> (DocumentSession, MemoryBlobStore, Renderer, ResourceLimits) {
    let store = MemoryBlobStore::memory(64 << 20).unwrap();
    let limits = ResourceLimits::default().with_resources(store.resources());
    let frame = LinearFrame::new(w, h, pixels, &limits).unwrap();
    let record = stage_frame(
        &frame,
        None,
        "selection fixture".into(),
        &store,
        &CancelToken::default(),
    )
    .unwrap();
    let id = record.id();
    let sources = Arc::new(SourceStore::new(vec![record], store.shared()).unwrap());
    let session = DocumentSession::new(
        DocumentState::from_source(id, &sources).unwrap(),
        sources,
        HistoryLimits::default(),
    )
    .unwrap();
    let renderer = Renderer::new(
        RendererConfig {
            limits: limits.clone(),
            threads: 1,
            preference: BackendPreference::Cpu,
            ..Default::default()
        },
        store.shared(),
        None,
    )
    .unwrap();
    (session, store, renderer, limits)
}
fn blank(w: u32, h: u32) -> (DocumentSession, MemoryBlobStore, Renderer, ResourceLimits) {
    fixture(w, h, vec![0.; w as usize * h as usize * 4])
}
fn request(shape: SelectionShape<'_>) -> SelectionRequest<'_> {
    SelectionRequest::Shape {
        shape,
        combine: SelectionCombine::Replace,
        finish: SelectionFinish::default(),
    }
}
fn evaluate(
    d: &mut DocumentSession,
    store: &MemoryBlobStore,
    renderer: &Renderer,
    limits: &ResourceLimits,
    request: SelectionRequest<'_>,
) -> Vec<f32> {
    let cancel = CancelToken::default();
    let prepared =
        prepare_selection(&d.snapshot(), request, renderer, store, limits, &cancel).unwrap();
    let mask = prepared.mask().cloned();
    d.apply_selection(prepared, &cancel).unwrap();
    match mask {
        None => vec![],
        Some(mask) => {
            let snap = d.snapshot();
            let c = snap.state.canvas();
            let mut result = vec![0.; c.width as usize * c.height as usize];
            for ty in 0..c.height.div_ceil(256) {
                for tx in 0..c.width.div_ceil(256) {
                    let tile = snap
                        .sources
                        .tile(
                            mask.source,
                            TileCoord {
                                x: tx,
                                y: ty,
                                mip: 0,
                            },
                            &cancel,
                        )
                        .unwrap();
                    assert_eq!(tile.channels(), 1);
                    assert_eq!(tile.width(), (c.width - tx * 256).min(256));
                    assert_eq!(tile.height(), (c.height - ty * 256).min(256));
                    for y in 0..tile.height() {
                        for x in 0..tile.width() {
                            result[((ty * 256 + y) * c.width + tx * 256 + x) as usize] =
                                tile.sample(x, y)[0];
                        }
                    }
                }
            }
            result
        }
    }
}
#[test]
fn fixed_coverage_ties_degenerate_polygons_and_tile_seams() {
    let (mut d, s, r, l) = blank(257, 2);
    let v = evaluate(
        &mut d,
        &s,
        &r,
        &l,
        request(SelectionShape::Rectangle {
            min: [255.125, 0.125],
            max: [256.625, 1.125],
        }),
    );
    assert_eq!(v[255], 1.);
    assert_eq!(v[256], 0.5);
    assert_eq!(v[257 + 255], 0.);
    let (mut d, s, r, l) = blank(2, 2);
    let v = evaluate(
        &mut d,
        &s,
        &r,
        &l,
        request(SelectionShape::Ellipse {
            min: [0., 0.],
            max: [1., 1.],
        }),
    );
    assert_eq!(v, vec![0.75, 0., 0., 0.]);
    let v = evaluate(
        &mut d,
        &s,
        &r,
        &l,
        request(SelectionShape::Ellipse {
            min: [-0.125, 0.125],
            max: [0.375, 0.625],
        }),
    );
    assert_eq!(v, vec![0.25, 0., 0., 0.]); // three exact boundary samples and the center
    let triangle = [[0., 0.], [1., 0.], [0., 1.]];
    let v = evaluate(
        &mut d,
        &s,
        &r,
        &l,
        request(SelectionShape::Polygon(&triangle)),
    );
    assert_eq!(v, vec![0.375, 0., 0., 0.]);
    let bowtie = [[0., 0.], [2., 2.], [0., 2.], [2., 0.]];
    let v = evaluate(
        &mut d,
        &s,
        &r,
        &l,
        request(SelectionShape::Polygon(&bowtie)),
    );
    assert_eq!(v, vec![0.625, 0.375, 0.625, 0.375]);
    for shape in [
        SelectionShape::Polygon(&[[0., 0.], [1., 1.]]),
        SelectionShape::Polygon(&[]),
        SelectionShape::Rectangle {
            min: [1., 0.],
            max: [1., 2.],
        },
        SelectionShape::Ellipse {
            min: [0., 1.],
            max: [2., 1.],
        },
    ] {
        assert_eq!(evaluate(&mut d, &s, &r, &l, request(shape)), vec![0.; 4]);
    }
}
#[test]
fn algebra_none_empty_full_disabled_and_transformed_prior() {
    let (mut d, s, r, l) = blank(3, 1);
    assert_eq!(
        evaluate(
            &mut d,
            &s,
            &r,
            &l,
            SelectionRequest::Modify(SelectionFinish {
                invert: true,
                ..Default::default()
            })
        ),
        vec![1.; 3]
    );
    assert!(d.snapshot().state.selection().unwrap().enabled);
    assert_eq!(
        evaluate(&mut d, &s, &r, &l, SelectionRequest::Clear),
        Vec::<f32>::new()
    );
    for combine in [SelectionCombine::Subtract, SelectionCombine::Intersect] {
        assert_eq!(
            evaluate(
                &mut d,
                &s,
                &r,
                &l,
                SelectionRequest::Shape {
                    shape: SelectionShape::Rectangle {
                        min: [0., 0.],
                        max: [3., 1.]
                    },
                    combine,
                    finish: Default::default()
                }
            ),
            vec![0.; 3]
        );
        assert!(d.snapshot().state.selection().is_some());
        evaluate(&mut d, &s, &r, &l, SelectionRequest::Clear);
    }
    let shape = SelectionShape::Rectangle {
        min: [0., 0.],
        max: [0.5, 1.],
    };
    assert_eq!(
        evaluate(&mut d, &s, &r, &l, request(shape)),
        vec![0.5, 0., 0.]
    );
    let mask_snapshot = d.snapshot();
    let mut mask = d.snapshot().state.selection().unwrap().clone();
    mask.mask_to_owner = Homography::new([1., 0., 0.5, 0., 1., 0., 0., 0., 1.]).unwrap();
    d.apply(
        d.revision(),
        EditCommand::SetSelection {
            mask: Some(mask.clone()),
        },
    )
    .unwrap();
    assert_eq!(
        evaluate(
            &mut d,
            &s,
            &r,
            &l,
            SelectionRequest::Modify(Default::default())
        ),
        vec![0.25, 0.25, 0.]
    );
    let b = SelectionShape::Rectangle {
        min: [1., 0.],
        max: [1.5, 1.],
    };
    let base = d.snapshot().state.selection().unwrap().clone();
    for (combine, expected) in [
        (SelectionCombine::Add, vec![0.25, 0.5, 0.]),
        (SelectionCombine::Subtract, vec![0.25, 0., 0.]),
        (SelectionCombine::Intersect, vec![0., 0.25, 0.]),
        (SelectionCombine::Replace, vec![0., 0.5, 0.]),
    ] {
        d.apply(
            d.revision(),
            EditCommand::SetSelection {
                mask: Some(base.clone()),
            },
        )
        .unwrap();
        assert_eq!(
            evaluate(
                &mut d,
                &s,
                &r,
                &l,
                SelectionRequest::Shape {
                    shape: b,
                    combine,
                    finish: Default::default()
                }
            ),
            expected
        );
        d.undo().unwrap();
    }
    mask.enabled = false;
    d.install_source(mask_snapshot.sources.record(mask.source).unwrap().clone())
        .unwrap();
    d.apply(d.revision(), EditCommand::SetSelection { mask: Some(mask) })
        .unwrap();
    assert_eq!(
        evaluate(
            &mut d,
            &s,
            &r,
            &l,
            SelectionRequest::Modify(Default::default())
        ),
        vec![0.; 3]
    );
}
fn gaussian_reference(values: &[f32], w: usize, h: usize, sigma: f64) -> Vec<f32> {
    let radius = (3. * sigma).ceil() as isize;
    let mut weights: Vec<f64> = (-radius..=radius)
        .map(|i| (-(i * i) as f64 / (2. * sigma * sigma)).exp())
        .collect();
    let sum: f64 = weights.iter().sum();
    for v in &mut weights {
        *v /= sum;
    }
    let mut pass = vec![0f32; w * h];
    let mut out = vec![0f32; w * h];
    for y in 0..h {
        for x in 0..w {
            let mut v = 0f64;
            for (i, k) in weights.iter().enumerate() {
                let xx = x as isize + i as isize - radius;
                if (0..w as isize).contains(&xx) {
                    v += values[y * w + xx as usize] as f64 * k;
                }
            }
            pass[y * w + x] = v as f32;
        }
    }
    for y in 0..h {
        for x in 0..w {
            let mut v = 0f64;
            for (i, k) in weights.iter().enumerate() {
                let yy = y as isize + i as isize - radius;
                if (0..h as isize).contains(&yy) {
                    v += pass[yy as usize * w + x] as f64 * k;
                }
            }
            out[y * w + x] = v as f32;
        }
    }
    out
}
#[test]
fn circular_morphology_gaussian_exterior_and_fixed_finish_order() {
    let (mut d, s, r, l) = blank(257, 3);
    let shape = SelectionShape::Rectangle {
        min: [255., 1.],
        max: [256., 2.],
    };
    let grown = evaluate(
        &mut d,
        &s,
        &r,
        &l,
        SelectionRequest::Shape {
            shape,
            combine: SelectionCombine::Replace,
            finish: SelectionFinish {
                radius: 1,
                ..Default::default()
            },
        },
    );
    assert_eq!(grown.iter().sum::<f32>(), 5.);
    for at in [255, 257 + 254, 257 + 255, 257 + 256, 514 + 255] {
        assert_eq!(grown[at], 1.);
    }
    let feathered = evaluate(
        &mut d,
        &s,
        &r,
        &l,
        SelectionRequest::Shape {
            shape,
            combine: SelectionCombine::Replace,
            finish: SelectionFinish {
                radius: 1,
                feather_sigma: 0.8,
                invert: false,
            },
        },
    );
    let expected = gaussian_reference(&grown, 257, 3, 0.8);
    for (a, b) in feathered.iter().zip(expected) {
        assert!((a - b).abs() < 2e-7);
    }
    let (mut d, s, r, l) = blank(3, 3);
    let full = SelectionShape::Rectangle {
        min: [0., 0.],
        max: [3., 3.],
    };
    assert_eq!(
        evaluate(
            &mut d,
            &s,
            &r,
            &l,
            SelectionRequest::Shape {
                shape: full,
                combine: SelectionCombine::Replace,
                finish: SelectionFinish {
                    radius: -1,
                    ..Default::default()
                }
            }
        ),
        vec![0., 0., 0., 0., 1., 0., 0., 0., 0.]
    );
    let shape = SelectionShape::Rectangle {
        min: [1., 1.],
        max: [2., 2.],
    };
    let v = evaluate(
        &mut d,
        &s,
        &r,
        &l,
        SelectionRequest::Shape {
            shape,
            combine: SelectionCombine::Replace,
            finish: SelectionFinish {
                invert: true,
                radius: 1,
                feather_sigma: 0.,
            },
        },
    );
    assert_eq!(v, vec![1.; 9]); // inversion must precede growth
    assert_eq!(
        evaluate(
            &mut d,
            &s,
            &r,
            &l,
            SelectionRequest::Shape {
                shape: full,
                combine: SelectionCombine::Replace,
                finish: SelectionFinish {
                    radius: -512,
                    ..Default::default()
                }
            }
        ),
        vec![0.; 9]
    );
    assert_eq!(
        evaluate(
            &mut d,
            &s,
            &r,
            &l,
            SelectionRequest::Shape {
                shape,
                combine: SelectionCombine::Replace,
                finish: SelectionFinish {
                    radius: 512,
                    ..Default::default()
                }
            }
        ),
        vec![1.; 9]
    );
    let v = evaluate(
        &mut d,
        &s,
        &r,
        &l,
        SelectionRequest::Shape {
            shape: full,
            combine: SelectionCombine::Replace,
            finish: SelectionFinish {
                feather_sigma: 128.,
                ..Default::default()
            },
        },
    );
    assert!(v.iter().all(|x| *x > 0. && *x < 0.001));
    assert_eq!(
        evaluate(
            &mut d,
            &s,
            &r,
            &l,
            SelectionRequest::Shape {
                shape,
                combine: SelectionCombine::Replace,
                finish: SelectionFinish {
                    feather_sigma: f64::from_bits(1),
                    ..Default::default()
                },
            }
        ),
        vec![0., 0., 0., 0., 1., 0., 0., 0., 0.]
    );
}
fn contiguous(
    seed: [u32; 2],
    tolerance: f32,
    sampling: SelectionSampling,
) -> SelectionRequest<'static> {
    request(SelectionShape::Contiguous {
        seed,
        tolerance,
        sampling,
    })
}
#[test]
fn flood_fixed_seed_four_connectivity_alpha_and_hidden_rgb() {
    let pixels = (0..5).flat_map(|i| [0., 0., 0., i as f32 * 0.2]).collect();
    let (mut d, s, r, l) = fixture(5, 1, pixels);
    assert_eq!(
        evaluate(
            &mut d,
            &s,
            &r,
            &l,
            contiguous([0, 0], 0.11, SelectionSampling::Merged)
        ),
        vec![1., 1., 0., 0., 0.]
    );
    let pixels = vec![
        0., 0., 0., 1., 1., 1., 1., 1., 1., 1., 1., 1., 0., 0., 0., 1.,
    ];
    let (mut d, s, r, l) = fixture(2, 2, pixels);
    assert_eq!(
        evaluate(
            &mut d,
            &s,
            &r,
            &l,
            contiguous([0, 0], 0., SelectionSampling::Merged)
        ),
        vec![1., 0., 0., 0.]
    );
    let (mut d, s, r, l) = fixture(2, 1, vec![0., 0., 0., 0., 1., 1., 1., 0.]);
    assert_eq!(
        evaluate(
            &mut d,
            &s,
            &r,
            &l,
            contiguous([0, 0], 0.1, SelectionSampling::Merged)
        ),
        vec![1., 0.]
    );
    let (mut d, s, r, l) = fixture(2, 1, vec![0.1, 0.1, 0.1, 1., 0.2, 0.2, 0.2, 1.]);
    assert_eq!(
        evaluate(
            &mut d,
            &s,
            &r,
            &l,
            contiguous([0, 0], 0.1, SelectionSampling::Merged)
        ),
        vec![1., 0.] // linear RGB distance would incorrectly include the second pixel
    );
}
#[test]
fn sampling_current_isolated_hidden_locked_processed_and_merged() {
    let (mut d, s, r, l) = fixture(2, 1, vec![0., 0., 0., 1., 1., 1., 1., 1.]);
    let id = d.snapshot().state.roots()[0];
    d.apply(
        d.revision(),
        EditCommand::SetLayer {
            layer: id,
            patch: LayerPatch {
                visible: Some(false),
                locked: Some(true),
                ..Default::default()
            },
        },
    )
    .unwrap();
    assert_eq!(
        evaluate(
            &mut d,
            &s,
            &r,
            &l,
            contiguous([0, 0], 0., SelectionSampling::Merged)
        ),
        vec![1., 1.]
    );
    assert_eq!(
        evaluate(
            &mut d,
            &s,
            &r,
            &l,
            contiguous([0, 0], 0., SelectionSampling::CurrentLayer(id))
        ),
        vec![1., 0.]
    );
    let mut adjustment = Layer::raster("adjustment".into(), d.snapshot().state.source());
    adjustment.kind = LayerKind::Adjustment { ops: vec![] };
    let aid = adjustment.id;
    d.apply(
        d.revision(),
        EditCommand::InsertLayer {
            parent: None,
            at: 1,
            layer: Box::new(adjustment),
        },
    )
    .unwrap();
    assert!(matches!(
        prepare_selection(
            &d.snapshot(),
            contiguous([0, 0], 0., SelectionSampling::CurrentLayer(aid)),
            &r,
            &s,
            &l,
            &CancelToken::default()
        ),
        Err(CoreError::UnsupportedConfiguration(_))
    ));
    assert!(matches!(
        prepare_selection(
            &d.snapshot(),
            contiguous([0, 0], 0., SelectionSampling::CurrentLayer(LayerId::new())),
            &r,
            &s,
            &l,
            &CancelToken::default()
        ),
        Err(CoreError::InvalidGraph("missing layer"))
    ));
}
#[test]
fn guarded_commit_history_collection_and_forged_snapshot_preserve_live_state() {
    let (mut d, s, r, l) = blank(2, 1);
    let cancel = CancelToken::default();
    let before = d.snapshot();
    let prepared = prepare_selection(
        &before,
        SelectionRequest::Modify(SelectionFinish {
            invert: true,
            ..Default::default()
        }),
        &r,
        &s,
        &l,
        &cancel,
    )
    .unwrap();
    let result = prepared.mask().unwrap().source;
    assert!(matches!(
        d.snapshot().sources.record(result),
        Err(CoreError::MissingSource(_))
    ));
    s.collect(&[]).unwrap();
    d.apply_selection(prepared, &cancel).unwrap();
    assert_eq!(d.revision(), Revision(1));
    s.collect(&[]).unwrap();
    let selected = d.snapshot().state_id;
    d.undo().unwrap();
    assert_eq!(d.snapshot().state_id, before.state_id);
    s.collect(&[]).unwrap();
    d.redo().unwrap();
    assert_eq!(d.snapshot().state_id, selected);
    assert!(d.snapshot().sources.record(result).is_ok());
    let old = d.snapshot();
    let prepared = prepare_selection(&old, SelectionRequest::Clear, &r, &s, &l, &cancel).unwrap();
    d.undo().unwrap();
    d.redo().unwrap();
    assert!(matches!(
        d.apply_selection(prepared, &cancel),
        Err(CoreError::RevisionConflict { .. })
    ));
    let p = prepare_selection(&d.snapshot(), SelectionRequest::Clear, &r, &s, &l, &cancel).unwrap();
    let tx = d.begin(d.revision(), "hold".into()).unwrap();
    assert!(matches!(
        d.apply_selection(p, &cancel),
        Err(CoreError::TransactionConflict)
    ));
    d.abort(tx).unwrap();
    let mut forged = d.snapshot();
    forged.document = DocumentId::new();
    assert!(matches!(
        prepare_selection(&forged, SelectionRequest::Clear, &r, &s, &l, &cancel),
        Err(CoreError::StalePreimage)
    ));
    let original = d.project_hash().unwrap();
    let revision = d.revision();
    let p = prepare_selection(&d.snapshot(), SelectionRequest::Clear, &r, &s, &l, &cancel).unwrap();
    let canceled = CancelToken::default();
    canceled.cancel();
    assert!(matches!(
        d.apply_selection(p, &canceled),
        Err(CoreError::Cancelled)
    ));
    assert_eq!(d.project_hash().unwrap(), original);
    assert_eq!(d.revision(), revision);
    s.collect(&[]).unwrap();
    let retained = prepare_selection(
        &d.snapshot(),
        request(SelectionShape::Rectangle {
            min: [0., 0.],
            max: [0.5, 1.],
        }),
        &r,
        &s,
        &l,
        &cancel,
    )
    .unwrap();
    assert_eq!(s.collect(&[]).unwrap(), 0);
    drop(retained);
    assert!(s.collect(&[]).unwrap() > 0);
}
#[test]
fn validation_and_unrelated_pools_are_typed_without_mutation() {
    let (d, s, r, l) = blank(2, 1);
    for req in [
        request(SelectionShape::Rectangle {
            min: [f64::NAN, 0.],
            max: [1., 1.],
        }),
        request(SelectionShape::Rectangle {
            min: [2., 0.],
            max: [1., 1.],
        }),
        request(SelectionShape::Polygon(&[[1e8, 0.], [0., 0.], [1., 1.]])),
        contiguous([2, 0], 0., SelectionSampling::Merged),
        contiguous([0, 0], f32::NAN, SelectionSampling::Merged),
        SelectionRequest::Modify(SelectionFinish {
            radius: 513,
            ..Default::default()
        }),
        SelectionRequest::Modify(SelectionFinish {
            feather_sigma: 129.,
            ..Default::default()
        }),
    ] {
        assert!(matches!(
            prepare_selection(&d.snapshot(), req, &r, &s, &l, &CancelToken::default()),
            Err(CoreError::InvalidParameter(_))
        ));
    }
    let unrelated = MemoryBlobStore::with_resources(
        limits::Resources::new(1 << 20, 1 << 20, 1 << 20, 1 << 20).unwrap(),
        1 << 20,
        0,
        None,
    )
    .unwrap();
    assert!(matches!(
        prepare_selection(
            &d.snapshot(),
            SelectionRequest::Clear,
            &r,
            &unrelated,
            &l,
            &CancelToken::default()
        ),
        Err(CoreError::InvalidParameter("selection accounting roots"))
    ));
    let canceled = CancelToken::default();
    canceled.cancel();
    assert!(matches!(
        prepare_selection(
            &d.snapshot(),
            SelectionRequest::Clear,
            &r,
            &s,
            &l,
            &canceled
        ),
        Err(CoreError::Cancelled)
    ));
    assert_eq!(d.revision(), Revision(0));
}
#[test]
fn managed_low_resident_flood_spills_matches_normal_and_cleans_pages() {
    let (mut d, s, r, l) = blank(513, 257);
    let snapshot = d.snapshot();
    let scratch = MemoryBlobStore::spill_in(
        std::path::Path::new("/tmp"),
        512 << 10,
        16 << 20,
        s.resources(),
    )
    .unwrap();
    let cancel = CancelToken::default();
    let before_cpu = s.resources().cpu.used();
    let normal = prepare_selection(
        &snapshot,
        contiguous([0, 0], 0., SelectionSampling::Merged),
        &r,
        &s,
        &l,
        &cancel,
    )
    .unwrap();
    let spilled = prepare_selection(
        &snapshot,
        contiguous([0, 0], 0., SelectionSampling::Merged),
        &r,
        &scratch,
        &l,
        &cancel,
    )
    .unwrap();
    assert_eq!(
        normal.mask().unwrap().source,
        spilled.mask().unwrap().source
    );
    assert_eq!(scratch.spill_bytes(), 0);
    assert_eq!(scratch.resident_bytes(), 0);
    assert_eq!(
        std::fs::read_dir(scratch.directory().unwrap())
            .unwrap()
            .count(),
        0
    );
    d.apply_selection(spilled, &cancel).unwrap();
    assert!(s.resources().cpu.used() >= before_cpu);
    let tight = MemoryBlobStore::with_resources(s.resources(), 512 << 10, 0, None).unwrap();
    let before = d.project_hash().unwrap();
    assert!(matches!(
        prepare_selection(
            &d.snapshot(),
            contiguous([0, 0], 0., SelectionSampling::Merged),
            &r,
            &tight,
            &l,
            &cancel
        ),
        Err(CoreError::ResourceLimit(_))
    ));
    assert_eq!(tight.resident_bytes(), 0);
    assert_eq!(d.project_hash().unwrap(), before);
    drop(normal);
}

#[test]
fn streamed_records_are_authenticated_and_edge_padding_is_zero() {
    let (mut d, s, r, l) = blank(257, 1);
    evaluate(
        &mut d,
        &s,
        &r,
        &l,
        SelectionRequest::Modify(SelectionFinish {
            invert: true,
            ..Default::default()
        }),
    );
    let snap = d.snapshot();
    let source = snap.state.selection().unwrap().source;
    let record = snap.sources.record(source).unwrap();
    assert_eq!(record.channels(), 1);
    let tile = snap
        .sources
        .tile(
            source,
            TileCoord { x: 1, y: 0, mip: 0 },
            &CancelToken::default(),
        )
        .unwrap();
    assert_eq!(tile.sample(0, 0), &[1.]);
    assert_eq!(tile.sample(1, 0), &[0.]);
    assert_eq!(tile.sample(0, 1), &[0.]);
    let bytes = tile.encode();
    assert_eq!(
        s.put(
            BlobKind::LinearPixels,
            &mut Cursor::new(&bytes),
            bytes.len() as u64,
            &CancelToken::default()
        )
        .unwrap(),
        record.tiles()[1].hash
    );
}

#[test]
fn current_child_uses_ancestor_geometry_ignores_ancestor_participation_and_text_uses_fallback() {
    let (mut original, s, r, l) = fixture(2, 1, vec![0., 0., 0., 1., 1., 1., 1., 1.]);
    evaluate(
        &mut original,
        &s,
        &r,
        &l,
        SelectionRequest::Modify(Default::default()),
    );
    let snapshot = original.snapshot();
    let zero = snapshot.state.selection().unwrap().clone();
    let source = snapshot.state.source();
    let mut child = Layer::raster("child".into(), source);
    child.transform = Homography::new([1., 0., 1., 0., 1., 0., 0., 0., 1.]).unwrap();
    let id = child.id;
    let mut group = Layer::raster("hidden group".into(), source);
    group.kind = LayerKind::Group { children: vec![id] };
    group.transform = child.transform;
    group.opacity = 0.;
    group.mask = Some(zero);
    group.visible = false;
    group.locked = true;
    let gid = group.id;
    let state = DocumentState::new(
        CanvasSpec::new(4, 1).unwrap(),
        vec![gid],
        vec![group, child.clone()],
        None,
        Default::default(),
        Default::default(),
        &snapshot.sources,
    )
    .unwrap();
    let mut d = DocumentSession::new(state, snapshot.sources.clone(), Default::default()).unwrap();
    assert_eq!(
        evaluate(
            &mut d,
            &s,
            &r,
            &l,
            contiguous([2, 0], 0., SelectionSampling::CurrentLayer(id))
        ),
        vec![0., 0., 1., 0.]
    );
    assert_eq!(
        evaluate(
            &mut d,
            &s,
            &r,
            &l,
            contiguous([2, 0], 0., SelectionSampling::Merged)
        ),
        vec![1.; 4]
    );
    child.transform = Homography::default();
    child.kind = LayerKind::Text {
        fallback: source,
        spec: TextSpec {
            text: String::new(),
            runs: vec![],
            alignment: TextAlignment::Left,
            line_spacing: 1.,
            layout_width: 2.,
            transform: Homography::default(),
            engine: "saved".into(),
            engine_version: "1".into(),
            fallback_hash: source.0,
        },
    };
    let state = DocumentState::new(
        CanvasSpec::new(2, 1).unwrap(),
        vec![id],
        vec![child],
        None,
        Default::default(),
        Default::default(),
        &snapshot.sources,
    )
    .unwrap();
    let mut d = DocumentSession::new(state, snapshot.sources.clone(), Default::default()).unwrap();
    assert_eq!(
        evaluate(
            &mut d,
            &s,
            &r,
            &l,
            contiguous([0, 0], 0., SelectionSampling::CurrentLayer(id))
        ),
        vec![1., 0.]
    );
}

#[test]
fn selection_history_admission_failure_keeps_registry_revision_dirty_and_history() {
    let (original, s, r, l) = blank(2, 1);
    let snap = original.snapshot();
    let state = DocumentState::from_source(snap.state.source(), &snap.sources).unwrap();
    let mut d = DocumentSession::new(
        state,
        snap.sources.clone(),
        HistoryLimits {
            roots: 1,
            snapshots: 1,
        },
    )
    .unwrap();
    evaluate(
        &mut d,
        &s,
        &r,
        &l,
        SelectionRequest::Modify(Default::default()),
    );
    d.mark_saved().unwrap();
    let before = d.project_hash().unwrap();
    let revision = d.revision();
    let prepared = prepare_selection(
        &d.snapshot(),
        SelectionRequest::Modify(SelectionFinish {
            invert: true,
            ..Default::default()
        }),
        &r,
        &s,
        &l,
        &CancelToken::default(),
    )
    .unwrap();
    let source = prepared.mask().unwrap().source;
    assert!(d.snapshot().sources.record(source).is_err());
    assert!(matches!(
        d.apply_selection(prepared, &CancelToken::default()),
        Err(CoreError::ResourceLimit(LimitKind::History))
    ));
    assert!(d.snapshot().sources.record(source).is_err());
    assert_eq!(d.project_hash().unwrap(), before);
    assert_eq!(d.revision(), revision);
    assert!(!d.document_dirty());
    assert!(!d.project_dirty().unwrap());
    d.undo().unwrap();
    assert!(d.undo().is_err());
}

#[derive(Clone)]
struct FaultStore {
    inner: MemoryBlobStore,
    mode: Arc<std::sync::atomic::AtomicU8>,
}
impl BlobStore for FaultStore {
    fn resources(&self) -> limits::Resources {
        self.inner.resources()
    }
    fn shared(&self) -> Arc<dyn BlobStore> {
        Arc::new(self.clone())
    }
    fn open(&self, h: ContentHash) -> Result<Box<dyn ReadSeekSend>, CoreError> {
        self.inner.open(h)
    }
    fn pin(&self, roots: &[ContentHash]) -> Result<BlobLease, CoreError> {
        if self
            .mode
            .compare_exchange(
                1,
                0,
                std::sync::atomic::Ordering::SeqCst,
                std::sync::atomic::Ordering::SeqCst,
            )
            .is_ok()
        {
            // Model a collector winning the put/pin race.
            self.inner.collect(&[])?;
            return Err(CoreError::StorageFailure(StorageError::Missing));
        }
        self.inner.pin(roots)
    }
    fn put(
        &self,
        k: BlobKind,
        input: &mut dyn std::io::Read,
        n: u64,
        c: &CancelToken,
    ) -> Result<ContentHash, CoreError> {
        let h = self.inner.put(k, input, n, c)?;
        match self.mode.load(std::sync::atomic::Ordering::SeqCst) {
            2 => {
                self.mode.store(0, std::sync::atomic::Ordering::SeqCst);
                return Err(CoreError::StorageFailure(StorageError::Io));
            }
            3 => {
                self.mode.store(0, std::sync::atomic::Ordering::SeqCst);
                c.cancel();
            }
            _ => {}
        }
        Ok(h)
    }
}
#[test]
fn collector_put_failure_and_mid_staging_cancel_preserve_live_owners() {
    let (original, s, r, l) = blank(2, 1);
    let old = original.snapshot();
    let fault = FaultStore {
        inner: s.clone(),
        mode: Arc::new(std::sync::atomic::AtomicU8::new(0)),
    };
    let sources = Arc::new(
        SourceStore::new(
            vec![old.sources.record(old.state.source()).unwrap().clone()],
            fault.shared(),
        )
        .unwrap(),
    );
    let d = DocumentSession::new(
        DocumentState::from_source(old.state.source(), &sources).unwrap(),
        sources,
        Default::default(),
    )
    .unwrap();
    let before = d.project_hash().unwrap();
    for mode in 1..=3 {
        fault.mode.store(mode, std::sync::atomic::Ordering::SeqCst);
        let token = CancelToken::default();
        let error = prepare_selection(
            &d.snapshot(),
            SelectionRequest::Modify(SelectionFinish {
                invert: true,
                ..Default::default()
            }),
            &r,
            &s,
            &l,
            &token,
        )
        .err()
        .unwrap();
        assert_eq!(
            error,
            match mode {
                1 => CoreError::StorageFailure(StorageError::Missing),
                2 => CoreError::StorageFailure(StorageError::Io),
                _ => CoreError::Cancelled,
            }
        );
        assert_eq!(d.revision(), Revision(0));
        assert_eq!(d.project_hash().unwrap(), before);
        assert!(!d.document_dirty());
        assert!(!d.project_dirty().unwrap());
        s.collect(&[]).unwrap();
        assert!(d
            .snapshot()
            .sources
            .tile(
                old.state.source(),
                TileCoord { x: 0, y: 0, mip: 0 },
                &CancelToken::default()
            )
            .is_ok());
    }
}
#[test]
fn cancellation_during_managed_flood_and_spill_failure_clean_ephemeral_owners() {
    let (d, s, r, l) = blank(513, 513);
    let before = d.project_hash().unwrap();
    let scratch = MemoryBlobStore::spill_in(
        std::path::Path::new("/tmp"),
        512 << 10,
        8 << 20,
        s.resources(),
    )
    .unwrap();
    let token = CancelToken::default();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            for _ in 0..2000 {
                if scratch.spill_bytes() > 0 {
                    token.cancel();
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            token.cancel();
        });
        assert!(matches!(
            prepare_selection(
                &d.snapshot(),
                contiguous([0, 0], 0., SelectionSampling::Merged),
                &r,
                &scratch,
                &l,
                &token
            ),
            Err(CoreError::Cancelled)
        ));
    });
    assert_eq!(scratch.spill_bytes(), 0);
    assert_eq!(scratch.resident_bytes(), 0);
    assert_eq!(
        std::fs::read_dir(scratch.directory().unwrap())
            .unwrap()
            .count(),
        0
    );
    let tiny = MemoryBlobStore::spill_in(
        std::path::Path::new("/tmp"),
        512 << 10,
        65536,
        s.resources(),
    )
    .unwrap();
    assert!(matches!(
        prepare_selection(
            &d.snapshot(),
            contiguous([0, 0], 0., SelectionSampling::Merged),
            &r,
            &tiny,
            &l,
            &CancelToken::default()
        ),
        Err(CoreError::ResourceLimit(LimitKind::Spill))
    ));
    assert_eq!(tiny.spill_bytes(), 0);
    assert_eq!(tiny.resident_bytes(), 0);
    assert_eq!(d.project_hash().unwrap(), before);
    assert_eq!(d.revision(), Revision(0));
}
