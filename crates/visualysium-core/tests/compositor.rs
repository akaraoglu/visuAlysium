//! Small public-API C6 regressions. Expected pixels use direct arithmetic.
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use visualysium_core::{ops::OperationKind as Op, *};

fn translation(x: f64, y: f64) -> Homography {
    Homography::new([1., 0., x, 0., 1., y, 0., 0., 1.]).unwrap()
}
fn source(store: &MemoryBlobStore, w: u32, h: u32, pixels: Vec<f32>) -> SourceRecord {
    stage_frame(
        &LinearFrame::new(w, h, pixels, &ResourceLimits::default()).unwrap(),
        None,
        "C6 test".into(),
        store,
        &CancelToken::default(),
    )
    .unwrap()
}
fn mask(store: &MemoryBlobStore, w: u32, h: u32, value: f32) -> SourceRecord {
    let mut entries = vec![];
    for y in 0..h.div_ceil(256) {
        for x in 0..w.div_ceil(256) {
            let (tw, th) = ((w - x * 256).min(256), (h - y * 256).min(256));
            let tile = LinearTile::with_channels(
                tw,
                th,
                1,
                &vec![value; (tw * th) as usize],
                &ResourceLimits::default(),
            )
            .unwrap();
            let bytes = tile.encode();
            let hash = store
                .put(
                    BlobKind::LinearPixels,
                    &mut std::io::Cursor::new(&bytes),
                    bytes.len() as u64,
                    &CancelToken::default(),
                )
                .unwrap();
            entries.push(TileEntry {
                coord: TileCoord { x, y, mip: 0 },
                hash,
                width: tw as u16,
                height: th as u16,
                channels: 1,
                byte_length: bytes.len() as u32,
            });
        }
    }
    SourceRecord::new(None, w, h, 1, entries, "mask".into()).unwrap()
}
fn document(
    store: &MemoryBlobStore,
    records: Vec<SourceRecord>,
    canvas: (u32, u32),
    roots: Vec<LayerId>,
    layers: Vec<Layer>,
) -> Document {
    let sources = Arc::new(SourceStore::new(records, store.shared()).unwrap());
    let state = DocumentState::new(
        CanvasSpec::new(canvas.0, canvas.1).unwrap(),
        roots,
        layers,
        None,
        ProfileSet::default(),
        Metadata::default(),
        &sources,
    )
    .unwrap();
    Document::new(state, sources, HistoryLimits::default()).unwrap()
}
fn renderer(store: &MemoryBlobStore) -> Renderer {
    Renderer::new(
        RendererConfig {
            threads: 1,
            preference: BackendPreference::Cpu,
            ..Default::default()
        },
        store.shared(),
        None,
    )
    .unwrap()
}
fn pixels(doc: &Document, store: &MemoryBlobStore) -> Vec<f32> {
    renderer(store)
        .render(&doc.snapshot(), &CancelToken::default())
        .unwrap()
        .pixels()
        .to_vec()
}
fn close(a: &[f32], b: &[f32]) {
    assert_eq!(a.len(), b.len());
    for (i, (a, b)) in a.iter().zip(b).enumerate() {
        assert!((a - b).abs() <= 1e-4 + 5e-4 * b.abs(), "{i}: {a} vs {b}");
    }
}
fn adjustment(ops: Vec<Op>, source: SourceId) -> Layer {
    let mut l = Layer::raster("adjustment".into(), source);
    l.kind = LayerKind::Adjustment {
        ops: ops
            .into_iter()
            .map(|k| Operation::new(k).unwrap())
            .collect(),
    };
    l
}
fn group(children: Vec<LayerId>, source: SourceId) -> Layer {
    let mut l = Layer::raster("group".into(), source);
    l.kind = LayerKind::Group { children };
    l
}
fn request(doc: &Document) -> RenderRequest {
    let c = doc.snapshot().state.canvas().clone();
    RenderRequest {
        snapshot: doc.snapshot(),
        preview: None,
        view_epoch: 0,
        roi: RectI {
            x: 0,
            y: 0,
            width: c.width,
            height: c.height,
        },
        mip: 0,
        purpose: RenderPurpose::Export,
        quality: Quality::Full,
        colour: ColourPipeline::working(),
        cancel: CancelToken::default(),
    }
}

#[test]
fn intrinsic_clip_alpha_and_base_coverage_are_applied_once() {
    let store = MemoryBlobStore::memory(64 << 20).unwrap();
    let b = source(&store, 1, 1, vec![0.2, 0.4, 0.6, 0.5]);
    let s = source(&store, 1, 1, vec![1., 0., 0., 0.5]);
    let m = mask(&store, 1, 1, 0.5);
    let mut base = Layer::raster("base".into(), b.id());
    base.opacity = 0.5;
    base.mask = Some(MaskRef {
        source: m.id(),
        mask_to_owner: Homography::default(),
        enabled: true,
    });
    let mut clip = Layer::raster("clip".into(), s.id());
    clip.clipped_to = Some(base.id);
    let doc = document(
        &store,
        vec![b, s, m],
        (1, 1),
        vec![base.id, clip.id],
        vec![base, clip],
    );
    close(&pixels(&doc, &store), &[0.6, 0.2, 0.3, 0.125]);
    let plan = dependency_plan(request(&doc)).unwrap();
    assert!(plan.tasks.iter().all(|t| t.version == 3));
    assert!(plan
        .tasks
        .iter()
        .any(|t| t.output_channels == 1 && t.output_bytes == 262144));
    for task in &plan.tasks {
        assert_eq!(
            task.dependency_spans.iter().map(|s| s.count).sum::<usize>(),
            task.dependencies.len()
        );
    }
}

#[test]
fn hidden_base_and_hidden_members_keep_persisted_stack_partition() {
    let store = MemoryBlobStore::memory(64 << 20).unwrap();
    let r = source(&store, 1, 1, vec![1., 0.5, -1., 0.5]);
    let mut base = Layer::raster("hidden".into(), r.id());
    base.visible = false;
    let mut clip = Layer::raster("visible clip".into(), r.id());
    clip.clipped_to = Some(base.id);
    let doc = document(
        &store,
        vec![r],
        (1, 1),
        vec![base.id, clip.id],
        vec![base, clip],
    );
    assert_eq!(pixels(&doc, &store), [0.; 4]);
}

#[test]
fn nested_negative_group_planes_place_once_and_keep_hidden_geometry() {
    let store = MemoryBlobStore::memory(64 << 20).unwrap();
    let r = source(&store, 2, 1, vec![2., -1., 0.5, 0.5, 4., 0., 1., 1.]);
    let mut child = Layer::raster("negative".into(), r.id());
    child.transform = translation(-2., -1.);
    let mut hidden = Layer::raster("bounds".into(), r.id());
    hidden.transform = translation(1., 0.);
    hidden.visible = false;
    let mut inner = group(vec![child.id, hidden.id], r.id());
    inner.transform = translation(1., 1.);
    let mut outer = group(vec![inner.id], r.id());
    outer.transform = translation(1., 0.);
    let doc = document(
        &store,
        vec![r],
        (3, 1),
        vec![outer.id],
        vec![child, hidden, inner, outer],
    );
    close(
        &pixels(&doc, &store),
        &[2., -1., 0.5, 0.5, 4., 0., 1., 1., 0., 0., 0., 0.],
    );
}

#[test]
fn adjustment_interpolates_colour_and_preserves_fractional_alpha() {
    let store = MemoryBlobStore::memory(64 << 20).unwrap();
    let r = source(&store, 1, 1, vec![0.2, -1., 4., 0.5]);
    let base = Layer::raster("base".into(), r.id());
    let mut a = adjustment(vec![Op::Exposure { ev: 1. }], r.id());
    a.opacity = 0.25;
    let mut clip = Layer::raster("clip on adjustment".into(), r.id());
    clip.clipped_to = Some(a.id);
    clip.opacity = 0.5;
    let doc = document(
        &store,
        vec![r],
        (1, 1),
        vec![base.id, a.id, clip.id],
        vec![base, a, clip],
    );
    // F=2B; clipped source alpha=.25; stack=1.75B; outer=.75B+.25*1.75B.
    close(&pixels(&doc, &store), &[0.2375, -1.1875, 4.75, 0.5]);
}

#[test]
fn spatial_adjustment_reads_complete_prefix_across_256_and_restores_alpha() {
    let store = MemoryBlobStore::memory(64 << 20).unwrap();
    let mut data = vec![0.; 257 * 4];
    data[255 * 4..256 * 4].copy_from_slice(&[4., 2., -1., 0.5]);
    let r = source(&store, 257, 1, data.clone());
    let base = Layer::raster("impulse".into(), r.id());
    let a = adjustment(
        vec![Op::GaussianBlur { sigma_px: 1. }, Op::Exposure { ev: 1. }],
        r.id(),
    );
    let doc = document(
        &store,
        vec![r],
        (257, 1),
        vec![base.id, a.id],
        vec![base, a],
    );
    let result = pixels(&doc, &store);
    // The blurred intrinsic has one colour everywhere it has alpha; exposure doubles it.
    close(&result[255 * 4..256 * 4], &[8., 4., -2., 0.5]);
    assert_eq!(result[256 * 4 + 3], 0.);
    let mut roi = request(&doc);
    roi.roi = RectI {
        x: 256,
        y: 0,
        width: 1,
        height: 1,
    };
    let result_roi = renderer(&store).submit(roi).unwrap().wait().unwrap();
    close(
        result_roi.pixels.tiles[0].1.sample(0, 0),
        &result[256 * 4..257 * 4],
    );
}

#[test]
fn mask_sampling_is_bilinear_zero_exterior_after_group_placement() {
    let store = MemoryBlobStore::memory(64 << 20).unwrap();
    let r = source(&store, 2, 1, vec![2., 1., -1., 1., 2., 1., -1., 1.]);
    let m = mask(&store, 1, 1, 1.);
    let child = Layer::raster("child".into(), r.id());
    let mut g = group(vec![child.id], r.id());
    g.transform = translation(1., 0.);
    g.mask = Some(MaskRef {
        source: m.id(),
        mask_to_owner: translation(0.5, 0.),
        enabled: true,
    });
    let doc = document(&store, vec![r, m], (3, 1), vec![g.id], vec![child, g]);
    close(
        &pixels(&doc, &store),
        &[0., 0., 0., 0., 2., 1., -1., 0.5, 2., 1., -1., 0.5],
    );
}

#[test]
fn prepared_range_closure_merge_and_one_undo_redo_are_headless() {
    let store = MemoryBlobStore::memory(64 << 20).unwrap();
    let r = source(&store, 1, 1, vec![0.2; 4]);
    let base = Layer::raster("base".into(), r.id());
    let a = adjustment(vec![Op::Exposure { ev: 1. }], r.id());
    let aid = a.id;
    let mut doc = document(&store, vec![r], (1, 1), vec![base.id, a.id], vec![base, a]);
    let before = doc.snapshot();
    let range = PreparedMerge::required_range(&before, &[aid]).unwrap();
    assert_eq!(
        range,
        MergeRange {
            parent: None,
            first: 0,
            count: 2
        }
    );
    assert!(matches!(
        PreparedMerge::bake(
            &before,
            vec![aid],
            BakeAction::Merge,
            &CancelToken::default()
        ),
        Err(CoreError::InvalidGraph("merge requires backdrop closure"))
    ));
    let expected = pixels(&doc, &store);
    let prepared = PreparedMerge::bake(
        &before,
        before.state.roots().to_vec(),
        BakeAction::Merge,
        &CancelToken::default(),
    )
    .unwrap();
    assert_eq!(doc.snapshot().sources.records().len(), 1);
    doc.apply_bake(prepared, &CancelToken::default()).unwrap();
    assert_eq!(doc.snapshot().state.roots().len(), 1);
    close(&pixels(&doc, &store), &expected);
    let after = doc.snapshot().state_id;
    doc.undo().unwrap();
    assert_eq!(doc.snapshot().state_id, before.state_id);
    doc.redo().unwrap();
    assert_eq!(doc.snapshot().state_id, after);
}

#[test]
fn child_bake_retains_full_signed_parent_extent_and_ancestor_effects() {
    let store = MemoryBlobStore::memory(64 << 20).unwrap();
    let r = source(&store, 2, 1, vec![2., 1., -1., 0.5, 4., 2., 0., 1.]);
    let mut c = Layer::raster("child".into(), r.id());
    c.transform = translation(-2., 0.);
    let cid = c.id;
    if let LayerKind::Raster { ops, .. } = &mut c.kind {
        ops.push(
            Operation::new(Op::Vignette {
                center: [0.5, 0.5],
                radii: [0.5, 0.5],
                softness: 0.5,
                ev: -1.,
            })
            .unwrap(),
        );
    }
    let mut g = group(vec![cid], r.id());
    g.transform = translation(2., 0.);
    g.opacity = 0.5;
    let gid = g.id;
    let mut doc = document(&store, vec![r], (3, 1), vec![gid], vec![c, g]);
    let expected = pixels(&doc, &store);
    let p = PreparedMerge::bake(
        &doc.snapshot(),
        vec![cid],
        BakeAction::Merge,
        &CancelToken::default(),
    )
    .unwrap();
    assert_eq!(
        p.extent(),
        RectI {
            x: -2,
            y: 0,
            width: 2,
            height: 1
        }
    );
    assert_eq!(p.source_record().width(), 2);
    doc.apply_bake(p, &CancelToken::default()).unwrap();
    let snap = doc.snapshot();
    let LayerKind::Group { children } = &snap.state.layer(gid).unwrap().kind else {
        panic!()
    };
    assert_eq!(
        snap.state.layer(children[0]).unwrap().transform,
        translation(-2., 0.)
    );
    close(&pixels(&doc, &store), &expected);
}

#[test]
fn flatten_removes_hidden_roots_and_preserves_off_canvas_pixels() {
    let store = MemoryBlobStore::memory(64 << 20).unwrap();
    let r = source(&store, 2, 1, vec![3., 1., 0., 1., 4., 2., 1., 0.5]);
    let mut c = Layer::raster("offcanvas".into(), r.id());
    c.transform = translation(-1., 0.);
    let mut hidden = Layer::raster("hidden".into(), r.id());
    hidden.visible = false;
    hidden.transform = translation(3., 0.);
    let mut doc = document(
        &store,
        vec![r],
        (1, 1),
        vec![c.id, hidden.id],
        vec![c, hidden],
    );
    let before = doc.snapshot();
    let p = PreparedMerge::bake(
        &before,
        before.state.roots().to_vec(),
        BakeAction::Merge,
        &CancelToken::default(),
    )
    .unwrap();
    assert_eq!(
        p.extent(),
        RectI {
            x: -1,
            y: 0,
            width: 6,
            height: 1
        }
    );
    let record = p.source_record();
    let e = &record.tiles()[0];
    let mut bytes = vec![];
    store.open(e.hash).unwrap().read_to_end(&mut bytes).unwrap();
    let tile = LinearTile::decode(&bytes, &ResourceLimits::default()).unwrap();
    assert_eq!(tile.sample(0, 0), [3., 1., 0., 1.]);
    let expected = pixels(&doc, &store);
    doc.apply_bake(p, &CancelToken::default()).unwrap();
    assert_eq!(doc.snapshot().state.roots().len(), 1);
    close(&pixels(&doc, &store), &expected);
}

#[test]
fn raster_copy_reads_locked_originals_but_commits_hidden_and_checks_parent_locks() {
    let store = MemoryBlobStore::memory(64 << 20).unwrap();
    let r = source(&store, 1, 1, vec![2., 1., -1., 0.5]);
    let mut c = Layer::raster("locked".into(), r.id());
    c.locked = true;
    let cid = c.id;
    let g = group(vec![cid], r.id());
    let gid = g.id;
    let mut doc = document(&store, vec![r], (1, 1), vec![gid], vec![c, g]);
    assert!(matches!(
        PreparedMerge::bake(
            &doc.snapshot(),
            vec![cid],
            BakeAction::Merge,
            &CancelToken::default()
        ),
        Err(CoreError::Locked(_))
    ));
    let expected = pixels(&doc, &store);
    let p = PreparedMerge::bake(
        &doc.snapshot(),
        vec![cid],
        BakeAction::RasterCopy,
        &CancelToken::default(),
    )
    .unwrap();
    let copy = p.raster_copy_layer();
    assert!(!copy.visible);
    assert_eq!(copy.id, p.raster_copy_layer().id);
    doc.apply_bake(p, &CancelToken::default()).unwrap();
    close(&pixels(&doc, &store), &expected);
    let snap = doc.snapshot();
    assert!(snap.state.layer(cid).unwrap().locked);
    assert!(snap.state.layer(copy.id).is_ok());
    doc.apply(
        doc.revision(),
        EditCommand::SetLayer {
            layer: gid,
            patch: LayerPatch {
                locked: Some(true),
                ..Default::default()
            },
        },
    )
    .unwrap();
    let before = doc.snapshot();
    let p = PreparedMerge::bake(
        &before,
        vec![cid],
        BakeAction::RasterCopy,
        &CancelToken::default(),
    )
    .unwrap();
    assert!(
        matches!(doc.apply_bake(p,&CancelToken::default()),Err(CoreError::Locked(id)) if id==gid)
    );
    assert_eq!(doc.snapshot().state_id, before.state_id);
    assert_eq!(doc.revision(), before.revision);
}

#[test]
fn stale_cancel_wrong_document_and_generic_merge_guards_preserve_registry() {
    let store = MemoryBlobStore::memory(64 << 20).unwrap();
    let r = source(&store, 1, 1, vec![1., 2., 3., 1.]);
    let l = Layer::raster("base".into(), r.id());
    let id = l.id;
    let mut doc = document(&store, vec![r], (1, 1), vec![id], vec![l]);
    for action in [BakeAction::Merge, BakeAction::RasterCopy] {
        let before = doc.snapshot();
        let p = PreparedMerge::bake(&before, vec![id], action, &CancelToken::default()).unwrap();
        let cancel = CancelToken::default();
        cancel.cancel();
        assert!(matches!(
            doc.apply_bake(p, &cancel),
            Err(CoreError::Cancelled)
        ));
        assert_eq!(doc.snapshot().state_id, before.state_id);
        assert_eq!(
            doc.snapshot().sources.records().len(),
            before.sources.records().len()
        );
        let p = PreparedMerge::bake(&before, vec![id], action, &CancelToken::default()).unwrap();
        let mut other = Document::new(
            before.state.try_clone_in(&store.resources()).unwrap(),
            before.sources.clone(),
            HistoryLimits::default(),
        )
        .unwrap();
        assert!(matches!(
            other.apply_bake(p, &CancelToken::default()),
            Err(CoreError::StalePreimage)
        ));
    }
    let p = PreparedMerge::bake(
        &doc.snapshot(),
        vec![id],
        BakeAction::RasterCopy,
        &CancelToken::default(),
    )
    .unwrap();
    assert!(matches!(
        doc.apply(
            doc.revision(),
            EditCommand::Merge {
                layers: vec![id],
                rendered: p
            }
        ),
        Err(CoreError::StalePreimage)
    ));
    let p = PreparedMerge::bake(
        &doc.snapshot(),
        vec![id],
        BakeAction::Merge,
        &CancelToken::default(),
    )
    .unwrap();
    doc.apply(
        doc.revision(),
        EditCommand::SetLayer {
            layer: id,
            patch: LayerPatch {
                name: Some("changed".into()),
                ..Default::default()
            },
        },
    )
    .unwrap();
    let before = doc.snapshot();
    assert!(matches!(
        doc.apply_bake(p, &CancelToken::default()),
        Err(CoreError::RevisionConflict { .. })
    ));
    assert_eq!(doc.snapshot().state_id, before.state_id);
}

struct OldBackend(Arc<AtomicUsize>);
impl RenderBackend for OldBackend {
    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            generation: 1,
            hardware: false,
            kernels: vec![
                (KernelKind::Colour, 2),
                (KernelKind::MaskBlend, 2),
                (KernelKind::Resample, 2),
            ],
            max_tile_bytes: 1_048_576,
        }
    }
    fn execute(&self, _: &RenderPlan, _: &RenderContext) -> Result<RenderedTiles, RenderError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Err(RenderError::DeviceLost)
    }
}
#[test]
fn task2_only_backends_get_zero_task3_calls() {
    let store = MemoryBlobStore::memory(64 << 20).unwrap();
    let r = source(&store, 1, 1, vec![2., 1., 0., 0.5]);
    let l = Layer::raster("base".into(), r.id());
    let doc = document(&store, vec![r], (1, 1), vec![l.id], vec![l]);
    let calls = Arc::new(AtomicUsize::new(0));
    for preference in [BackendPreference::Auto, BackendPreference::Gpu] {
        let renderer = Renderer::new(
            RendererConfig {
                threads: 1,
                preference,
                ..Default::default()
            },
            store.shared(),
            Some(Arc::new(OldBackend(calls.clone()))),
        )
        .unwrap();
        let result = renderer.submit(request(&doc)).unwrap().wait();
        if preference == BackendPreference::Auto {
            assert!(result.unwrap().stats.cpu_fallback);
        } else {
            assert!(matches!(result, Err(RenderError::UnsupportedKernel(_))));
        }
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }
}

use std::io::Read;

#[test]
fn every_valid_adjustment_operation_runs_with_outer_alpha_restoration() {
    #[derive(serde::Deserialize)]
    struct Fixture {
        operations: Vec<Op>,
    }
    let fixture: Fixture = serde_json::from_str(include_str!(
        "../../../results/T013-evidence/operations-v1.json"
    ))
    .unwrap();
    let data = vec![0.1, 0.2, 0.3, 0.25, 0.4, 0.2, 0.1, 0.5, 0.3, 0.5, 0.7, 1.];
    let input = LinearFrame::new(3, 1, data.clone(), &ResourceLimits::default()).unwrap();
    for op in fixture
        .operations
        .into_iter()
        .filter(|o| !matches!(o, Op::Resample { .. }))
    {
        let expected = op.apply(&input, &ResourceLimits::default()).unwrap();
        let store = MemoryBlobStore::memory(64 << 20).unwrap();
        let r = source(&store, 3, 1, data.clone());
        let base = Layer::raster("base".into(), r.id());
        let mut a = adjustment(vec![op.clone()], r.id());
        a.opacity = 0.5;
        let doc = document(&store, vec![r], (3, 1), vec![base.id, a.id], vec![base, a]);
        let actual = pixels(&doc, &store);
        for (i, (before, filtered)) in data
            .chunks_exact(4)
            .zip(expected.pixels().chunks_exact(4))
            .enumerate()
        {
            close(
                &actual[i * 4..i * 4 + 4],
                &[
                    (before[0] + filtered[0]) * 0.5,
                    (before[1] + filtered[1]) * 0.5,
                    (before[2] + filtered[2]) * 0.5,
                    before[3],
                ],
            );
        }
    }
}

#[test]
fn clipped_spatial_adjustment_uses_intrinsic_neighbor_colours() {
    let store = MemoryBlobStore::memory(64 << 20).unwrap();
    let b = source(&store, 257, 1, [1., 0., 0., 0.5].repeat(257));
    let mut impulse = vec![0.; 257 * 4];
    impulse[255 * 4..256 * 4].copy_from_slice(&[0., 1., 0., 1.]);
    let c = source(&store, 257, 1, impulse);
    let m = mask(&store, 257, 1, 0.5);
    let mut base = Layer::raster("base".into(), b.id());
    base.opacity = 0.5;
    base.mask = Some(MaskRef {
        source: m.id(),
        mask_to_owner: Homography::default(),
        enabled: true,
    });
    let mut clip = Layer::raster("impulse".into(), c.id());
    clip.clipped_to = Some(base.id);
    let mut a = adjustment(vec![Op::GaussianBlur { sigma_px: 1. }], b.id());
    a.opacity = 0.5;
    a.clipped_to = Some(base.id);
    let doc = document(
        &store,
        vec![b, c, m],
        (257, 1),
        vec![base.id, clip.id, a.id],
        vec![base, clip, a],
    );
    let actual = pixels(&doc, &store);
    let weights: Vec<f64> = (-3..=3).map(|x| (-(x * x) as f64 / 2.).exp()).collect();
    let green = (0.5 * weights[2] / weights.iter().sum::<f64>()) as f32;
    close(&actual[256 * 4..257 * 4], &[1. - green, green, 0., 0.125]);
    let mut roi = request(&doc);
    roi.roi = RectI {
        x: 256,
        y: 0,
        width: 1,
        height: 1,
    };
    close(
        renderer(&store)
            .submit(roi)
            .unwrap()
            .wait()
            .unwrap()
            .pixels
            .tiles[0]
            .1
            .sample(0, 0),
        &actual[256 * 4..257 * 4],
    );
}

#[test]
fn staged_tiles_remain_pinned_until_drop_and_history_takes_ownership() {
    let store = MemoryBlobStore::memory(64 << 20).unwrap();
    let r = source(&store, 1, 1, vec![0.1, 0.2, 0.3, 0.5]);
    let mut l = Layer::raster("exposed".into(), r.id());
    let id = l.id;
    if let LayerKind::Raster { ops, .. } = &mut l.kind {
        ops.push(Operation::new(Op::Exposure { ev: 1. }).unwrap());
    }
    let mut doc = document(&store, vec![r], (1, 1), vec![id], vec![l]);
    let p = PreparedMerge::bake(
        &doc.snapshot(),
        vec![id],
        BakeAction::Merge,
        &CancelToken::default(),
    )
    .unwrap();
    let hash = p.source_record().tiles()[0].hash;
    store.collect(&[]).unwrap();
    assert!(store.open(hash).is_ok());
    drop(p);
    store.collect(&[]).unwrap();
    assert!(store.open(hash).is_err());
    let p = PreparedMerge::bake(
        &doc.snapshot(),
        vec![id],
        BakeAction::Merge,
        &CancelToken::default(),
    )
    .unwrap();
    let hash = p.source_record().tiles()[0].hash;
    doc.apply_bake(p, &CancelToken::default()).unwrap();
    doc.undo().unwrap();
    store.collect(&[]).unwrap();
    assert!(store.open(hash).is_ok());
    doc.redo().unwrap();
    store.collect(&[]).unwrap();
    assert!(store.open(hash).is_ok());
    drop(doc);
    store.collect(&[]).unwrap();
    assert!(store.open(hash).is_err());
}

#[test]
fn old_authentication_and_generic_merge_admit_only_the_candidate_source() {
    let store = MemoryBlobStore::memory(64 << 20).unwrap();
    let r = source(&store, 1, 1, vec![0.1, 0.2, 0.3, 0.5]);
    let base = Layer::raster("base".into(), r.id());
    let id = base.id;
    let mut doc = document(&store, vec![r], (1, 1), vec![id], vec![base]);
    let p = PreparedMerge::bake(
        &doc.snapshot(),
        vec![id],
        BakeAction::Merge,
        &CancelToken::default(),
    )
    .unwrap();
    let record = p.source_record().clone();
    let staged = record.id();
    drop(p);
    doc.install_source(record).unwrap();
    let p = PreparedMerge::new_cancel(&doc.snapshot(), vec![id], staged, &CancelToken::default())
        .unwrap();
    doc.apply(
        doc.revision(),
        EditCommand::Merge {
            layers: vec![id],
            rendered: p,
        },
    )
    .unwrap();
    close(&pixels(&doc, &store), &[0.1, 0.2, 0.3, 0.5]);
}

#[test]
fn empty_parent_domain_and_split_clip_range_have_explicit_errors() {
    let store = MemoryBlobStore::memory(64 << 20).unwrap();
    let r = source(&store, 1, 1, vec![1.; 4]);
    let a = adjustment(vec![], r.id());
    let aid = a.id;
    let g = group(vec![aid], r.id());
    let doc = document(&store, vec![r], (1, 1), vec![g.id], vec![a, g]);
    assert!(matches!(
        PreparedMerge::bake(
            &doc.snapshot(),
            vec![aid],
            BakeAction::RasterCopy,
            &CancelToken::default()
        ),
        Err(CoreError::InvalidParameter("empty bake domain"))
    ));
    let store = MemoryBlobStore::memory(64 << 20).unwrap();
    let r = source(&store, 1, 1, vec![1.; 4]);
    let b = Layer::raster("base".into(), r.id());
    let bid = b.id;
    let mut c = Layer::raster("clip".into(), r.id());
    c.clipped_to = Some(bid);
    let cid = c.id;
    let doc = document(&store, vec![r], (1, 1), vec![bid, cid], vec![b, c]);
    for ids in [vec![bid], vec![cid], vec![bid, bid]] {
        assert!(PreparedMerge::required_range(&doc.snapshot(), &ids).is_err());
    }
}

#[test]
fn actual_group_rectangle_rejects_pole_in_transparent_gap() {
    let store = MemoryBlobStore::memory(64 << 20).unwrap();
    let r = source(&store, 1, 1, vec![1.; 4]);
    let a = Layer::raster("left".into(), r.id());
    let mut b = Layer::raster("right".into(), r.id());
    b.transform = translation(10., 0.);
    let mut g = group(vec![a.id, b.id], r.id());
    g.transform = Homography::new([1., 0., 0., 0., 1., 0., 0.2, 0., -1.]).unwrap();
    let sources = Arc::new(SourceStore::new(vec![r], store.shared()).unwrap());
    assert!(matches!(
        DocumentState::new(
            CanvasSpec::new(1, 1).unwrap(),
            vec![g.id],
            vec![a, b, g],
            None,
            ProfileSet::default(),
            Metadata::default(),
            &sources
        ),
        Err(CoreError::InvalidParameter("projective pole"))
    ));
}

struct ForgingBackend(Arc<AtomicUsize>);
impl RenderBackend for ForgingBackend {
    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            generation: 1,
            hardware: false,
            kernels: vec![
                (KernelKind::Colour, 3),
                (KernelKind::MaskBlend, 3),
                (KernelKind::Resample, 3),
            ],
            max_tile_bytes: 1_048_576,
        }
    }
    fn execute(
        &self,
        plan: &RenderPlan,
        ctx: &RenderContext,
    ) -> Result<RenderedTiles, RenderError> {
        let t = &plan.tasks[0];
        for mode in 0..9 {
            let mut forged = t.clone();
            match mode {
                0 => forged.version = 2,
                1 => forged.domain.extent.x = i64::MIN,
                2 => forged.output_channels = if t.output_channels == 1 { 4 } else { 1 },
                3 => forged.output_bytes = 1,
                4 => forged.output = ContentHash([0; 32]),
                5 => forged.dependency_spans.push(DependencySpan {
                    role: InputRole::Mask,
                    first: usize::MAX,
                    count: 10,
                }),
                6 => {
                    if let Some(s) = forged.dependency_spans.first_mut() {
                        s.role = InputRole::Source;
                    } else {
                        forged.kernel = KernelKind::Lut;
                    }
                }
                7 => {
                    if let Some(d) = forged.dependencies.first_mut() {
                        d.channels = if d.channels == 1 { 4 } else { 1 };
                    } else {
                        forged.inputs[0].channels =
                            if forged.inputs[0].channels == 1 { 4 } else { 1 };
                    }
                }
                _ => forged.stage = TileStage::Transparent,
            }
            assert!(ctx.execute_cpu(&forged).is_err());
        }
        if let Some(d) = t.dependencies.first() {
            let mut bad = d.clone();
            bad.domain.extent.x += 1;
            assert!(ctx.input(&bad).is_err());
        }
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(RenderedTiles {
            generation: 1,
            tiles: vec![ctx.publish(t, ctx.execute_cpu(t)?)?],
        })
    }
}
#[test]
fn forged_task3_spans_roles_domains_channels_and_output_are_rejected() {
    let store = MemoryBlobStore::memory(64 << 20).unwrap();
    let r = source(&store, 1, 1, vec![1.; 4]);
    let m = mask(&store, 1, 1, 0.5);
    let mut l = Layer::raster("covered".into(), r.id());
    l.mask = Some(MaskRef {
        source: m.id(),
        mask_to_owner: Homography::default(),
        enabled: true,
    });
    let doc = document(&store, vec![r, m], (1, 1), vec![l.id], vec![l]);
    let calls = Arc::new(AtomicUsize::new(0));
    let renderer = Renderer::new(
        RendererConfig {
            threads: 1,
            preference: BackendPreference::Gpu,
            ..Default::default()
        },
        store.shared(),
        Some(Arc::new(ForgingBackend(calls.clone()))),
    )
    .unwrap();
    renderer.submit(request(&doc)).unwrap().wait().unwrap();
    assert!(calls.load(Ordering::SeqCst) >= 4);
}

#[test]
fn root_adjustment_reads_off_canvas_backdrop_before_final_crop() {
    let store = MemoryBlobStore::memory(64 << 20).unwrap();
    let r = source(
        &store,
        3,
        1,
        vec![1., 0., 0., 1., 0., 0., 0., 1., 0., 0., 0., 1.],
    );
    let mut l = Layer::raster("off canvas impulse".into(), r.id());
    l.transform = translation(-1., 0.);
    let a = adjustment(vec![Op::GaussianBlur { sigma_px: 1. }], r.id());
    let doc = document(&store, vec![r], (1, 1), vec![l.id, a.id], vec![l, a]);
    let weights: Vec<f64> = (-3..=3).map(|x| (-(x * x) as f64 / 2.).exp()).collect();
    let red = (weights[..3].iter().sum::<f64>() / weights.iter().sum::<f64>()) as f32;
    close(&pixels(&doc, &store), &[red, 0., 0., 1.]);
}

#[test]
fn independent_middle_merge_preserves_unrequested_lower_and_upper_layers() {
    let store = MemoryBlobStore::memory(64 << 20).unwrap();
    let a = source(&store, 1, 1, vec![1., 0., 0., 0.5]);
    let b = source(&store, 1, 1, vec![0., 1., 0., 0.25]);
    let lower = Layer::raster("lower".into(), a.id());
    let middle = Layer::raster("middle".into(), b.id());
    let upper = Layer::raster("upper".into(), a.id());
    let (lid, mid, uid) = (lower.id, middle.id, upper.id);
    let mut doc = document(
        &store,
        vec![a, b],
        (1, 1),
        vec![lid, mid, uid],
        vec![lower, middle, upper],
    );
    let expected = pixels(&doc, &store);
    let range = PreparedMerge::required_range(&doc.snapshot(), &[mid]).unwrap();
    assert_eq!(
        range,
        MergeRange {
            parent: None,
            first: 1,
            count: 1
        }
    );
    let p = PreparedMerge::bake(
        &doc.snapshot(),
        vec![mid],
        BakeAction::Merge,
        &CancelToken::default(),
    )
    .unwrap();
    doc.apply_bake(p, &CancelToken::default()).unwrap();
    let snap = doc.snapshot();
    assert_eq!(snap.state.roots()[0], lid);
    assert_eq!(snap.state.roots()[2], uid);
    close(&pixels(&doc, &store), &expected);
}

#[derive(Clone)]
struct CommitFaultStore {
    inner: MemoryBlobStore,
    mode: Arc<AtomicUsize>,
    cancel: CancelToken,
}
impl BlobStore for CommitFaultStore {
    fn resources(&self) -> limits::Resources {
        self.inner.resources()
    }
    fn shared(&self) -> Arc<dyn BlobStore> {
        Arc::new(self.clone())
    }
    fn put(
        &self,
        kind: BlobKind,
        input: &mut dyn Read,
        limit: u64,
        cancel: &CancelToken,
    ) -> Result<ContentHash, CoreError> {
        let mode = self.mode.load(Ordering::SeqCst);
        if matches!(kind, BlobKind::State) && mode == 3 {
            return Err(CoreError::StorageFailure(StorageError::Io));
        }
        let hash = self.inner.put(kind, input, limit, cancel)?;
        if matches!(kind, BlobKind::State) && mode == 4 {
            self.cancel.cancel();
        }
        Ok(hash)
    }
    fn open(&self, hash: ContentHash) -> Result<Box<dyn ReadSeekSend>, CoreError> {
        self.inner.open(hash)
    }
    fn pin(&self, roots: &[ContentHash]) -> Result<BlobLease, CoreError> {
        let mode = self.mode.load(Ordering::SeqCst);
        if mode == 1 {
            return Err(CoreError::StorageFailure(StorageError::Io));
        }
        let lease = self.inner.pin(roots)?;
        if mode == 2 {
            self.cancel.cancel();
        }
        Ok(lease)
    }
}
#[test]
fn admission_history_and_cancellation_faults_publish_no_candidate_registry() {
    for mode in 1..=5 {
        for action in [BakeAction::Merge, BakeAction::RasterCopy] {
            let inner = MemoryBlobStore::memory(64 << 20).unwrap();
            let cancel = CancelToken::default();
            let store = CommitFaultStore {
                inner: inner.clone(),
                mode: Arc::new(AtomicUsize::new(0)),
                cancel: cancel.clone(),
            };
            let r = source(&inner, 1, 1, vec![0.1, 0.2, 0.3, 0.5]);
            let mut l = Layer::raster("base".into(), r.id());
            let id = l.id;
            if let LayerKind::Raster { ops, .. } = &mut l.kind {
                ops.push(Operation::new(Op::Exposure { ev: 1. }).unwrap());
            }
            let sources = Arc::new(SourceStore::new(vec![r], store.shared()).unwrap());
            let state = DocumentState::new(
                CanvasSpec::new(1, 1).unwrap(),
                vec![id],
                vec![l],
                None,
                ProfileSet::default(),
                Metadata::default(),
                &sources,
            )
            .unwrap();
            let mut doc = Document::new(
                state,
                sources,
                HistoryLimits {
                    roots: 1,
                    snapshots: 1,
                },
            )
            .unwrap();
            // Exhaust the history limit only in the final fault case.
            if mode == 5 {
                doc.apply(
                    doc.revision(),
                    EditCommand::SetLayer {
                        layer: id,
                        patch: LayerPatch {
                            name: Some("edited".into()),
                            ..Default::default()
                        },
                    },
                )
                .unwrap();
            }
            let before = doc.capture_project().unwrap();
            let before_bytes = canonical_bytes(&before).unwrap();
            let dirty = (doc.document_dirty(), doc.project_dirty());
            let prepared =
                PreparedMerge::bake(&doc.snapshot(), vec![id], action, &CancelToken::default())
                    .unwrap();
            store.mode.store(mode, Ordering::SeqCst);
            let result = doc.apply_bake(prepared, &cancel);
            if mode == 2 || mode == 4 {
                assert!(matches!(result, Err(CoreError::Cancelled)));
            } else if mode == 5 {
                assert!(matches!(
                    result,
                    Err(CoreError::ResourceLimit(LimitKind::History))
                ));
            } else {
                assert!(matches!(result, Err(CoreError::StorageFailure(_))));
            }
            store.mode.store(0, Ordering::SeqCst);
            assert_eq!(
                *canonical_bytes(&doc.capture_project().unwrap()).unwrap(),
                *before_bytes
            );
            assert_eq!((doc.document_dirty(), doc.project_dirty()), dirty);
            assert_eq!(doc.snapshot().sources.records().len(), 1);
        }
    }
}

#[test]
fn channel_correct_mask_working_set_fits_three_mib_and_rejects_two() {
    let store = MemoryBlobStore::memory(64 << 20).unwrap();
    let r = source(&store, 1, 1, vec![1.; 4]);
    let m = mask(&store, 1, 1, 0.5);
    let mut l = Layer::raster("mask budget".into(), r.id());
    l.mask = Some(MaskRef {
        source: m.id(),
        mask_to_owner: Homography::default(),
        enabled: true,
    });
    let doc = document(&store, vec![r, m], (1, 1), vec![l.id], vec![l]);
    for budget in [2 << 20, 3 << 20] {
        let renderer = Renderer::new(
            RendererConfig {
                threads: 1,
                preference: BackendPreference::Cpu,
                cpu_resident: budget,
                ..Default::default()
            },
            store.shared(),
            None,
        )
        .unwrap();
        let result = renderer.submit(request(&doc)).unwrap().wait();
        if budget == 2 << 20 {
            assert!(matches!(
                result,
                Err(RenderError::Core(CoreError::ResourceLimit(_)))
            ));
        } else {
            assert_eq!(
                result.unwrap().pixels.tiles[0].1.sample(0, 0),
                [1., 1., 1., 0.5]
            );
        }
        assert!(renderer.resident_peak() <= budget);
    }
}

#[test]
fn prepared_staging_and_commit_use_the_session_hashing_pool() {
    let resources = limits::Resources::new(64 << 20, 16 << 20, 16 << 20, 1 << 20).unwrap();
    let store = MemoryBlobStore::with_resources(resources.clone(), 64 << 20, 0, None).unwrap();
    let r = source(&store, 1, 1, vec![0.1, 0.2, 0.3, 0.5]);
    let l = Layer::raster("isolated".into(), r.id());
    let id = l.id;
    let mut doc = document(&store, vec![r], (1, 1), vec![id], vec![l]);
    let global = limits::Resources::default();
    // Accounting only; this does not allocate a 512 MiB buffer.
    let _exhausted = global.scratch.reserve(512 << 20).unwrap();
    let p = PreparedMerge::bake(
        &doc.snapshot(),
        vec![id],
        BakeAction::Merge,
        &CancelToken::default(),
    )
    .unwrap();
    doc.apply_bake(p, &CancelToken::default()).unwrap();
    close(&pixels(&doc, &store), &[0.1, 0.2, 0.3, 0.5]);
    assert_eq!(resources.scratch.used(), 0);
}

#[test]
fn hidden_lower_stacks_and_identity_adjustments_preserve_exact_copies() {
    let store = MemoryBlobStore::memory(64 << 20).unwrap();
    let data = vec![-2., 4., 0.5, 0., 1., 2., 3., 1e-9, 0.2, 0.3, 0.4, 0.5];
    let r = source(&store, 3, 1, data.clone());
    let mut hidden = Layer::raster("hidden lower".into(), r.id());
    hidden.visible = false;
    let base = Layer::raster("copy".into(), r.id());
    let a = adjustment(vec![Op::Exposure { ev: 0. }], r.id());
    let doc = document(
        &store,
        vec![r],
        (3, 1),
        vec![hidden.id, base.id, a.id],
        vec![hidden, base, a],
    );
    assert_eq!(pixels(&doc, &store), data);
}

#[test]
fn streamed_source_identity_matches_canonical_schema_with_decode_provenance() {
    let store = MemoryBlobStore::memory(64 << 20).unwrap();
    let r = source(&store, 257, 1, [0.1, 0.2, 0.3, 0.5].repeat(257))
        .with_provenance(SourceProvenance {
            engine: "test ö \"engine\"".into(),
            engine_version: "1\\2".into(),
            decode: Some(DecodeSettings {
                format: "test".into(),
                version: 2,
                parameters: vec![0, 1, 127, 255],
            }),
            input_profile: None,
            orientation: 1,
            warnings: vec!["line\nbreak".into(), "雪".into()],
        })
        .unwrap();
    let canonical = canonical_bytes(&(
        r.original(),
        r.width(),
        r.height(),
        r.channels(),
        r.tiles(),
        r.provenance(),
        r.typed_provenance(),
    ))
    .unwrap();
    assert_eq!(
        r.id(),
        SourceId(ContentHash::digest(b"source-v1", &canonical))
    );
}

#[test]
fn deeply_nested_child_bake_preserves_ancestor_geometry_and_vignette() {
    let store = MemoryBlobStore::memory(64 << 20).unwrap();
    let r = source(&store, 3, 3, [2., 0.5, -1., 0.5].repeat(9));
    let mut child = Layer::raster("nested source".into(), r.id());
    child.transform = translation(-1., 0.);
    let cid = child.id;
    if let LayerKind::Raster { ops, .. } = &mut child.kind {
        ops.push(
            Operation::new(Op::Vignette {
                center: [0.4, 0.6],
                radii: [0.4, 0.3],
                softness: 0.6,
                ev: -2.,
            })
            .unwrap(),
        );
    }
    let mut inner = group(vec![cid], r.id());
    inner.transform = translation(0.25, 0.5);
    let mut middle = group(vec![inner.id], r.id());
    middle.transform = Homography::new([1.2, 0.1, 2., 0., 0.9, 1., 0., 0., 1.]).unwrap();
    let mut outer = group(vec![middle.id], r.id());
    outer.transform = Homography::new([1., 0.15, 0.3, 0.1, 1., 0.2, 0., 0., 1.]).unwrap();
    outer.opacity = 0.75;
    let mut doc = document(
        &store,
        vec![r],
        (6, 6),
        vec![outer.id],
        vec![child, inner, middle, outer],
    );
    let expected = pixels(&doc, &store);
    let p = PreparedMerge::bake(
        &doc.snapshot(),
        vec![cid],
        BakeAction::Merge,
        &CancelToken::default(),
    )
    .unwrap();
    doc.apply_bake(p, &CancelToken::default()).unwrap();
    close(&pixels(&doc, &store), &expected);
}
