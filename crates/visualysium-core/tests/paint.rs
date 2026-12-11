use std::sync::Arc;
use visualysium_core::{ops::OperationKind, *};

const ONE: [PressureKnot; 2] = [
    PressureKnot {
        pressure: 0.,
        value: 1.,
    },
    PressureKnot {
        pressure: 1.,
        value: 1.,
    },
];
const IDENTITY: [PressureKnot; 2] = [
    PressureKnot {
        pressure: 0.,
        value: 0.,
    },
    PressureKnot {
        pressure: 1.,
        value: 1.,
    },
];
fn tip(radius: f64, opacity: f64) -> BrushTip<'static> {
    BrushTip {
        radius,
        hardness: 1.,
        opacity,
        flow: 1.,
        radius_curve: &ONE,
        opacity_curve: &ONE,
    }
}
struct Fixture {
    d: DocumentSession,
    store: MemoryBlobStore,
    renderer: Renderer,
    limits: ResourceLimits,
    target: PaintTarget,
}
impl Fixture {
    fn new(w: u32, h: u32, pixels: Vec<f32>) -> Self {
        Self::in_store(
            MemoryBlobStore::memory(64 << 20).unwrap(),
            w,
            h,
            pixels,
            HistoryLimits::default(),
        )
    }
    fn in_store(
        store: MemoryBlobStore,
        w: u32,
        h: u32,
        pixels: Vec<f32>,
        history: HistoryLimits,
    ) -> Self {
        let limits = ResourceLimits::default().with_resources(store.resources());
        let record = stage_frame(
            &LinearFrame::new(w, h, pixels, &limits).unwrap(),
            None,
            "paint fixture".into(),
            &store,
            &CancelToken::default(),
        )
        .unwrap();
        let source = record.id();
        let sources = Arc::new(SourceStore::new(vec![record], store.shared()).unwrap());
        let state = DocumentState::from_source(source, &sources).unwrap();
        let layer = state.roots()[0];
        let d = DocumentSession::new(state, sources, history).unwrap();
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
        Self {
            d,
            store,
            renderer,
            limits,
            target: PaintTarget { layer, source },
        }
    }
    fn prepare(&self, input: PaintInput<'_>) -> Result<PreparedStroke, CoreError> {
        prepare_stroke(
            &self.d.snapshot(),
            StrokeSpec {
                target: self.target,
                input,
                seed: 123,
            },
            &self.renderer,
            &self.store,
            &self.limits,
            &CancelToken::default(),
        )
    }
    fn apply(&mut self, input: PaintInput<'_>) {
        let p = self.prepare(input).unwrap();
        self.d.apply_stroke(p, &CancelToken::default()).unwrap();
    }
    fn raw(&self, x: u32, y: u32) -> [f32; 4] {
        raw(&self.d.snapshot(), self.target.layer, x, y)
    }
    fn set(&mut self, patch: LayerPatch) {
        self.d
            .apply(
                self.d.revision(),
                EditCommand::SetLayer {
                    layer: self.target.layer,
                    patch,
                },
            )
            .unwrap();
    }
    fn exposure(&mut self, ev: f32) {
        self.d
            .apply(
                self.d.revision(),
                EditCommand::SetOperation {
                    layer: self.target.layer,
                    at: 0,
                    operation: Operation::new(OperationKind::Exposure { ev }).unwrap(),
                },
            )
            .unwrap();
    }
}
fn raw(s: &DocumentSnapshot, id: LayerId, x: u32, y: u32) -> [f32; 4] {
    let LayerKind::Raster { source, edits, .. } = &s.state.layer(id).unwrap().kind else {
        panic!("raster")
    };
    let c = TileCoord {
        x: x / 256,
        y: y / 256,
        mip: 0,
    };
    let tile = match edits.0.get(&c) {
        Some(h) => s.sources.load(*h).unwrap(),
        None => s.sources.tile(*source, c, &CancelToken::default()).unwrap(),
    };
    tile.sample(x % 256, y % 256).try_into().unwrap()
}
fn sample(x: f64, y: f64, pressure: f64) -> PathSample {
    PathSample {
        document: [x, y],
        pressure,
    }
}
fn brush<'a>(path: &'a [PathSample], radius: f64, opacity: f64) -> PaintInput<'a> {
    PaintInput::Brush {
        path,
        tip: tip(radius, opacity),
        rgb: [-2., 4., 0.5],
    }
}
fn gradient_stops(a: [f64; 4], b: [f64; 4]) -> [GradientStop; 2] {
    [
        GradientStop { at: 0., rgba: a },
        GradientStop { at: 1., rgba: b },
    ]
}
#[test]
fn seam_partial_edge_untouched_samples_overlay_and_one_undo() {
    let pixels: Vec<_> = (0..259 * 2)
        .flat_map(|i| [i as f32, -2., 7., if i % 2 == 0 { 0. } else { 0.5 }])
        .collect();
    let mut f = Fixture::new(259, 2, pixels);
    let old = f.d.snapshot();
    let path = [sample(256., 0.5, 1.)];
    let p = f.prepare(brush(&path, 1., 1.)).unwrap();
    assert_eq!(
        p.bounds(),
        Some(RectI {
            x: 255,
            y: 0,
            width: 2,
            height: 2
        })
    );
    assert_eq!(f.d.snapshot().state_id, old.state_id);
    f.d.apply_stroke(p, &CancelToken::default()).unwrap();
    assert_eq!(f.raw(255, 0), [-2., 4., 0.5, 1.]);
    assert_eq!(f.raw(256, 0), [-2., 4., 0.5, 1.]);
    for (x, y) in [(0, 0), (254, 0), (258, 0), (256, 1), (258, 1)] {
        assert_eq!(f.raw(x, y), raw(&old, f.target.layer, x, y));
    }
    let s = f.d.snapshot();
    let LayerKind::Raster { edits, .. } = &s.state.layer(f.target.layer).unwrap().kind else {
        unreachable!()
    };
    assert_eq!(edits.0.len(), 2);
    let edge = s
        .sources
        .load(edits.0[&TileCoord { x: 1, y: 0, mip: 0 }])
        .unwrap();
    assert_eq!((edge.width(), edge.height()), (3, 2));
    assert_eq!(edge.sample(3, 0), &[0.; 4]);
    assert_eq!(edge.sample(0, 2), &[0.; 4]);
    let painted = s.state_id;
    assert_eq!(f.d.capture_project().unwrap().history().len(), 1);
    f.d.undo().unwrap();
    assert_eq!(f.d.snapshot().state_id, old.state_id);
    f.d.redo().unwrap();
    assert_eq!(f.d.snapshot().state_id, painted);
    // A later patch retains the other edited tile.
    f.apply(brush(&[sample(1.5, 0.5, 1.)], 0.5, 1.));
    assert_eq!(f.raw(256, 0), [-2., 4., 0.5, 1.]);
}
#[test]
fn low_pressure_radius_floor_zero_transitions_and_coincident_last_pressure() {
    let mut f = Fixture::new(5, 1, vec![0.; 20]);
    let path = [sample(0.5, 0.5, 0.1), sample(4.5, 0.5, 0.1)];
    let mut t = tip(8., 1.);
    t.radius_curve = &IDENTITY;
    f.apply(PaintInput::Brush {
        path: &path,
        tip: t,
        rgb: [1., 0., 0.],
    });
    for x in 0..5 {
        assert_eq!(f.raw(x, 0), [1., 0., 0., 1.]);
    }
    let mut z = Fixture::new(3, 1, vec![0.; 12]);
    let zero = [
        sample(0.5, 0.5, 1.),
        sample(1.5, 0.5, 1.),
        sample(1.5, 0.5, 0.),
        sample(2.5, 0.5, 1.),
    ];
    t = tip(0.5, 0.5);
    t.radius_curve = &IDENTITY;
    z.apply(PaintInput::Brush {
        path: &zero,
        tip: t,
        rgb: [1., 0., 0.],
    });
    assert!(z.raw(0, 0)[3] > 0.);
    assert!(z.raw(2, 0)[3] > 0.);
    let mut single = Fixture::new(1, 1, vec![0.; 4]);
    single.apply(brush(
        &[sample(0.5, 0.5, 0.), sample(0.5, 0.5, 1.)],
        0.5,
        0.5,
    ));
    assert_eq!(single.raw(0, 0)[3], 0.5);
    let count = single.d.capture_project().unwrap().history().len();
    single.apply(brush(&[], 0.5, 1.));
    assert_eq!(
        single.d.capture_project().unwrap().history().len(),
        count + 1
    );
}
#[test]
fn tiny_alpha_eraser_retains_straight_rgb_and_zero_is_canonical() {
    let mut f = Fixture::new(1, 1, vec![-2., 8., 3., 1e-9]);
    let path = [sample(0.5, 0.5, 1.)];
    f.apply(PaintInput::Eraser {
        path: &path,
        tip: tip(0.5, 0.5),
    });
    assert_eq!(f.raw(0, 0), [-2., 8., 3., 5e-10]);
    f.apply(PaintInput::Eraser {
        path: &path,
        tip: tip(0.5, 1.),
    });
    assert_eq!(f.raw(0, 0), [0.; 4]);
    f.apply(brush(&path, 0.5, 1e-9));
    assert_eq!(f.raw(0, 0), [0., 0., 0., 1e-9]);
    let mut under = Fixture::new(1, 1, vec![1., -2., 3., f32::from_bits(1)]);
    under.apply(PaintInput::Eraser {
        path: &path,
        tip: tip(0.5, 0.75),
    });
    assert_eq!(under.raw(0, 0), [0.; 4]);
}
#[test]
fn gradients_duplicate_repeat_zero_vector_premultiplied_hdr_and_tiny_alpha() {
    let mut f = Fixture::new(3, 1, vec![0.; 12]);
    let stops = [
        GradientStop {
            at: 0.,
            rgba: [-2., 4., 1., 1.],
        },
        GradientStop {
            at: 0.5,
            rgba: [1., 0., 0., 1.],
        },
        GradientStop {
            at: 0.5,
            rgba: [0., 0., 8., 1.],
        },
        GradientStop {
            at: 1.,
            rgba: [0., 4., 0., 1.],
        },
    ];
    f.apply(PaintInput::Gradient {
        kind: GradientKind::Linear,
        start: [0.5, 0.5],
        end: [2.5, 0.5],
        stops: &stops,
        extend: GradientExtend::Clamp,
        opacity: 1.,
    });
    assert_eq!(f.raw(0, 0), [-2., 4., 1., 1.]);
    assert_eq!(f.raw(1, 0), [0., 0., 8., 1.]);
    assert_eq!(f.raw(2, 0), [0., 4., 0., 1.]);
    f.apply(PaintInput::Gradient {
        kind: GradientKind::Linear,
        start: [1.5, 0.5],
        end: [2.5, 0.5],
        stops: &stops,
        extend: GradientExtend::Repeat,
        opacity: 1.,
    });
    for x in 0..3 {
        assert_eq!(f.raw(x, 0), [-2., 4., 1., 1.]);
    }
    let tiny = gradient_stops([8., -2., 1., 0.], [2., 8., -4., 2e-9]);
    let mut g = Fixture::new(1, 1, vec![0.; 4]);
    g.apply(PaintInput::Gradient {
        kind: GradientKind::Radial,
        start: [0., 0.5],
        end: [1., 0.5],
        stops: &tiny,
        extend: GradientExtend::Clamp,
        opacity: 1.,
    });
    assert_eq!(g.raw(0, 0), [0., 0., 0., 1e-9]);
    let hdr = gradient_stops([-3., 9., 1., 1.], [4., 1., 1., 1.]);
    g.apply(PaintInput::Gradient {
        kind: GradientKind::Radial,
        start: [0.5, 0.5],
        end: [0.5, 0.5],
        stops: &hdr,
        extend: GradientExtend::Repeat,
        opacity: 1.,
    });
    assert_eq!(g.raw(0, 0), [-3., 9., 1., 1.]);
}
#[test]
fn transformed_target_and_direct_selection_once_layer_mask_only_render() {
    let mut f = Fixture::new(3, 1, vec![0.; 12]);
    f.set(LayerPatch {
        transform: Some(Homography::new([2., 0., 0., 0., 1., 0., 0., 0., 1.]).unwrap()),
        ..Default::default()
    });
    f.apply(brush(&[sample(1., 0.5, 1.)], 0.5, 1.));
    assert_eq!(f.raw(0, 0)[3], 1.);
    assert_eq!(f.raw(1, 0)[3], 0.);
    let mut half = Fixture::new(1, 1, vec![0.; 4]);
    let selection = prepare_selection(
        &half.d.snapshot(),
        SelectionRequest::Shape {
            shape: SelectionShape::Rectangle {
                min: [0., 0.],
                max: [0.5, 1.],
            },
            combine: SelectionCombine::Replace,
            finish: Default::default(),
        },
        &half.renderer,
        &half.store,
        &half.limits,
        &CancelToken::default(),
    )
    .unwrap();
    half.d
        .apply_selection(selection, &CancelToken::default())
        .unwrap();
    let mask = half.d.snapshot().state.selection().cloned().unwrap();
    half.set(LayerPatch {
        mask: Some(Some(mask)),
        ..Default::default()
    });
    half.apply(brush(&[sample(0.5, 0.5, 1.)], 0.5, 1.));
    assert_eq!(half.raw(0, 0)[3], 0.5);
    let frame = half
        .renderer
        .render(&half.d.snapshot(), &CancelToken::default())
        .unwrap();
    assert_eq!(frame.pixels(), &[-2., 4., 0.5, 0.25]);
}
#[test]
fn frozen_clone_overlap_transformed_source_and_off_canvas_content() {
    let mut f = Fixture::new(
        4,
        1,
        vec![
            1., 0., 0., 1., 0., 1., 0., 1., 0., 0., 1., 1., 0., 0., 0., 1.,
        ],
    );
    let path = [
        sample(1.5, 0.5, 1.),
        sample(2.5, 0.5, 1.),
        sample(3.5, 0.5, 1.),
    ];
    f.apply(PaintInput::Clone {
        path: &path,
        tip: tip(0.5, 1.),
        sampling: CloneSampling::CurrentLayerRaw {
            layer: f.target.layer,
            source: f.target.source,
        },
        offset_document: [-1., 0.],
        aligned: false,
    });
    assert_eq!(f.raw(1, 0), [1., 0., 0., 1.]);
    // Every dab reads the original lattice, including interpolation between it.
    assert!(f.raw(2, 0)[1] > f.raw(2, 0)[0]);
    assert!(f.raw(3, 0)[2] > f.raw(3, 0)[0]);
    let mut off = Fixture::new(3, 1, vec![1., 0., 0., 1., 0., 1., 0., 1., 0., 0., 8., 1.]);
    off.set(LayerPatch {
        transform: Some(Homography::new([1., 0., -2., 0., 1., 0., 0., 0., 1.]).unwrap()),
        ..Default::default()
    });
    // Destination q=2.5 is document .5; document -1.5 is source q=.5.
    off.apply(PaintInput::Clone {
        path: &[sample(0.5, 0.5, 1.)],
        tip: tip(0.5, 1.),
        sampling: CloneSampling::CurrentLayerRaw {
            layer: off.target.layer,
            source: off.target.source,
        },
        offset_document: [-2., 0.],
        aligned: true,
    });
    assert_eq!(off.raw(2, 0), [1., 0., 0., 1.]);
    assert_eq!(off.raw(0, 0), [1., 0., 0., 1.]);
}
#[test]
fn raw_clone_precedes_operations_merged_clone_bakes_and_reprocesses() {
    for merged in [false, true] {
        let mut f = Fixture::new(1, 1, vec![0.25, -0.5, 2., 1.]);
        f.exposure(1.);
        let mode = if merged {
            CloneSampling::MergedAppearanceToRaw
        } else {
            CloneSampling::CurrentLayerRaw {
                layer: f.target.layer,
                source: f.target.source,
            }
        };
        f.apply(PaintInput::Clone {
            path: &[sample(0.5, 0.5, 1.)],
            tip: tip(0.5, 1.),
            sampling: mode,
            offset_document: [0., 0.],
            aligned: true,
        });
        let factor = if merged { 2. } else { 1. };
        assert_eq!(f.raw(0, 0), [0.25 * factor, -0.5 * factor, 2. * factor, 1.]);
        let frame = f
            .renderer
            .render(&f.d.snapshot(), &CancelToken::default())
            .unwrap();
        assert_eq!(frame.pixels(), &[0.5 * factor, -factor, 4. * factor, 1.]);
        assert!(f
            .d
            .capture_project()
            .unwrap()
            .history()
            .last()
            .unwrap()
            .label()
            .contains(if merged {
                "MergedAppearanceToRaw"
            } else {
                "CurrentLayerRaw"
            }));
    }
}
#[test]
fn forged_wrong_document_undo_back_transactions_locks_and_cancel_are_atomic() {
    let mut f = Fixture::new(1, 1, vec![0.; 4]);
    let path = [sample(0.5, 0.5, 1.)];
    let input = brush(&path, 0.5, 1.);
    let mut forged = f.d.snapshot();
    forged.document = DocumentId::new();
    assert!(matches!(
        prepare_stroke(
            &forged,
            StrokeSpec {
                target: f.target,
                input,
                seed: 0
            },
            &f.renderer,
            &f.store,
            &f.limits,
            &CancelToken::default()
        ),
        Err(CoreError::StalePreimage)
    ));
    let mut other = Fixture::new(1, 1, vec![0.; 4]);
    assert!(matches!(
        other
            .d
            .apply_stroke(f.prepare(input).unwrap(), &CancelToken::default()),
        Err(CoreError::StalePreimage)
    ));
    let p = f.prepare(input).unwrap();
    f.apply(input);
    f.d.undo().unwrap();
    assert!(matches!(
        f.d.apply_stroke(p, &CancelToken::default()),
        Err(CoreError::RevisionConflict { .. })
    ));
    let p = f.prepare(input).unwrap();
    let tx = f.d.begin(f.d.revision(), "pending".into()).unwrap();
    assert!(matches!(
        f.d.apply_stroke(p, &CancelToken::default()),
        Err(CoreError::TransactionConflict)
    ));
    f.d.abort(tx).unwrap();
    let p = f.prepare(input).unwrap();
    let cancel = CancelToken::default();
    cancel.cancel();
    let before = f.d.project_hash().unwrap();
    assert_eq!(
        f.d.apply_stroke(p, &cancel).unwrap_err(),
        CoreError::Cancelled
    );
    assert_eq!(f.d.project_hash().unwrap(), before);
    assert!(matches!(
        prepare_stroke(
            &f.d.snapshot(),
            StrokeSpec {
                target: f.target,
                input,
                seed: 0
            },
            &f.renderer,
            &f.store,
            &f.limits,
            &cancel
        ),
        Err(CoreError::Cancelled)
    ));
    f.set(LayerPatch {
        locked: Some(true),
        ..Default::default()
    });
    assert!(matches!(f.prepare(input), Err(CoreError::Locked(_))));
}
#[test]
fn prepared_drop_pins_collector_quota_and_history_failure_release_ownership() {
    let mut f = Fixture::new(1, 1, vec![0.; 4]);
    let path = [sample(0.5, 0.5, 1.)];
    let input = brush(&path, 0.5, 1.);
    let cpu_before = f.store.resources().cpu.used();
    let scratch_before = f.store.resources().scratch.used();
    let p = f.prepare(input).unwrap();
    assert!(f.store.resources().cpu.used() > cpu_before);
    assert!(f.store.resources().scratch.used() > scratch_before);
    assert_eq!(f.store.collect(&[]).unwrap(), 0);
    drop(p);
    assert_eq!(f.store.resources().scratch.used(), scratch_before);
    assert!(f.store.collect(&[]).unwrap() >= 1);
    assert_eq!(f.store.resources().cpu.used(), cpu_before);
    let mut fail = Fixture::in_store(
        MemoryBlobStore::memory(64 << 20).unwrap(),
        1,
        1,
        vec![0.; 4],
        HistoryLimits {
            roots: 1,
            snapshots: 1,
        },
    );
    fail.exposure(1.);
    let original = fail.d.project_hash().unwrap();
    let p = fail.prepare(input).unwrap();
    assert_eq!(
        fail.d.apply_stroke(p, &CancelToken::default()).unwrap_err(),
        CoreError::ResourceLimit(LimitKind::History)
    );
    assert_eq!(fail.d.project_hash().unwrap(), original);
    let constrained = ResourceLimits::new(10, 16, 1024)
        .unwrap()
        .with_resources(f.store.resources());
    assert!(matches!(
        prepare_stroke(
            &f.d.snapshot(),
            StrokeSpec {
                target: f.target,
                input,
                seed: 0
            },
            &f.renderer,
            &f.store,
            &constrained,
            &CancelToken::default()
        ),
        Err(CoreError::ResourceLimit(LimitKind::BufferBytes))
    ));
    // Output owned by history survives collection, undo and redo.
    f.apply(input);
    f.store.collect(&[]).unwrap();
    f.d.undo().unwrap();
    f.store.collect(&[]).unwrap();
    f.d.redo().unwrap();
    assert_eq!(f.raw(0, 0), [-2., 4., 0.5, 1.]);
}
#[test]
fn managed_spill_matches_ordinary_execution_and_releases_scratch() {
    let store = MemoryBlobStore::spill(std::path::Path::new("/tmp"), 1 << 20, 32 << 20).unwrap();
    let directory = store.directory().unwrap();
    // 4,112 pixels: crosses a tile seam and more than two work pages.
    let (w, h) = (257, 16);
    let mut spill = Fixture::in_store(
        store,
        w,
        h,
        vec![0.; (w * h * 4) as usize],
        HistoryLimits::default(),
    );
    let mut ordinary = Fixture::new(w, h, vec![0.; (w * h * 4) as usize]);
    let s = gradient_stops([-2., 8., 1., 0.5], [4., -1., 3., 1.]);
    let input = PaintInput::Gradient {
        kind: GradientKind::Linear,
        start: [0.5, 0.5],
        end: [256.5, 0.5],
        stops: &s,
        extend: GradientExtend::Clamp,
        opacity: 0.75,
    };
    let scratch_before = spill.store.resources().scratch.used();
    let disk_before = spill.store.disk_bytes();
    let p = spill.prepare(input).unwrap();
    assert!(spill.store.spill_bytes() > 0);
    assert!(spill.store.disk_bytes() > disk_before);
    spill.d.apply_stroke(p, &CancelToken::default()).unwrap();
    ordinary.apply(input);
    assert_eq!(spill.store.resources().scratch.used(), scratch_before);
    for (x, y) in [(0, 0), (128, 8), (255, 15), (256, 15)] {
        assert_eq!(spill.raw(x, y), ordinary.raw(x, y));
    }
    let a = spill
        .renderer
        .render(&spill.d.snapshot(), &CancelToken::default())
        .unwrap();
    let b = ordinary
        .renderer
        .render(&ordinary.d.snapshot(), &CancelToken::default())
        .unwrap();
    assert_eq!(a.pixels(), b.pixels());
    drop(a);
    drop(b);
    drop(spill);
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn corrupt_input_and_prepared_output_are_reauthenticated_without_publication() {
    use std::io::Cursor;
    for corrupt_output in [false, true] {
        let store =
            MemoryBlobStore::spill(std::path::Path::new("/tmp"), 1 << 20, 16 << 20).unwrap();
        let directory = store.directory().unwrap();
        let mut f = Fixture::in_store(store, 1, 1, vec![0.; 4], HistoryLimits::default());
        let path = [sample(0.5, 0.5, 1.)];
        let input = brush(&path, 0.5, 1.);
        let before = f.d.project_hash().unwrap();
        let prepared = corrupt_output.then(|| f.prepare(input).unwrap());
        let hash = if corrupt_output {
            LinearTile::new(1, 1, vec![-2., 4., 0.5, 1.], &f.limits)
                .unwrap()
                .hash()
        } else {
            f.d.snapshot()
                .sources
                .record(f.target.source)
                .unwrap()
                .tiles()[0]
                .hash
        };
        f.store.flush().unwrap();
        // Two distinct half-budget blobs evict the durable pixel payloads
        // while leaving room for the preparation's still-owned recipe page.
        for byte in [41, 42] {
            let filler = vec![byte; 512 << 10];
            f.store
                .put(
                    BlobKind::Original,
                    &mut Cursor::new(&filler),
                    filler.len() as u64,
                    &CancelToken::default(),
                )
                .unwrap();
        }
        let name: String = hash.0.iter().map(|b| format!("{b:02x}")).collect();
        let file = directory.join(name);
        let mut bytes = std::fs::read(&file).unwrap();
        *bytes.last_mut().unwrap() ^= 1;
        std::fs::write(&file, bytes).unwrap();
        let error = if let Some(prepared) = prepared {
            f.d.apply_stroke(prepared, &CancelToken::default())
                .unwrap_err()
        } else {
            f.prepare(input).err().unwrap()
        };
        assert_eq!(error, CoreError::StorageFailure(StorageError::Corrupt));
        assert_eq!(f.d.project_hash().unwrap(), before);
        assert_eq!(f.d.capture_project().unwrap().history().len(), 0);
        drop(f);
        std::fs::remove_dir_all(directory).unwrap();
    }
}

#[test]
fn cancellation_during_streamed_dabs_and_managed_quota_failure_release_work() {
    let f = Fixture::new(1, 1, vec![0.; 4]);
    let path = [sample(0.5, 0.5, 1.), sample(1e7, 0.5, 1.)];
    let cancel = CancelToken::default();
    let worker_cancel = cancel.clone();
    let before = f.d.project_hash().unwrap();
    let scratch_before = f.store.resources().scratch.used();
    let worker = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(5));
        worker_cancel.cancel();
    });
    let result = prepare_stroke(
        &f.d.snapshot(),
        StrokeSpec {
            target: f.target,
            input: brush(&path, 0.5, 1.),
            seed: 0,
        },
        &f.renderer,
        &f.store,
        &f.limits,
        &cancel,
    );
    worker.join().unwrap();
    assert!(matches!(result, Err(CoreError::Cancelled)));
    assert_eq!(f.store.resources().scratch.used(), scratch_before);
    assert_eq!(f.d.project_hash().unwrap(), before);
    let store = MemoryBlobStore::spill(std::path::Path::new("/tmp"), 1 << 20, 96 << 10).unwrap();
    let directory = store.directory().unwrap();
    let f = Fixture::in_store(store, 1, 16, vec![0.; 64], HistoryLimits::default());
    let before = f.d.project_hash().unwrap();
    let cpu_before = f.store.resources().cpu.used();
    let scratch_before = f.store.resources().scratch.used();
    let disk_before = f.store.disk_bytes();
    let stops = gradient_stops([1.; 4], [1.; 4]);
    assert!(matches!(
        f.prepare(PaintInput::Gradient {
            kind: GradientKind::Linear,
            start: [0., 0.],
            end: [1., 0.],
            stops: &stops,
            extend: GradientExtend::Clamp,
            opacity: 1.
        }),
        Err(CoreError::ResourceLimit(LimitKind::Spill))
    ));
    assert_eq!(f.d.project_hash().unwrap(), before);
    assert_eq!(f.store.resources().cpu.used(), cpu_before);
    assert_eq!(f.store.resources().scratch.used(), scratch_before);
    assert_eq!(f.store.disk_bytes(), disk_before);
    drop(f);
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn invalid_requests_numeric_overflow_empty_selection_and_accounting_roots() {
    let mut f = Fixture::new(1, 1, vec![0.; 4]);
    let path = [sample(0.5, 0.5, 1.)];
    let before = f.d.project_hash().unwrap();
    assert!(matches!(
        f.prepare(PaintInput::Brush {
            path: &path,
            tip: tip(0.5, 1.),
            rgb: [f64::MAX, 0., 0.]
        }),
        Err(CoreError::NumericFailure)
    ));
    let invalid = [
        PressureKnot {
            pressure: 0.,
            value: 1.,
        },
        PressureKnot {
            pressure: 0.,
            value: 1.,
        },
    ];
    let mut bad = tip(1., 1.);
    bad.radius_curve = &invalid;
    assert!(matches!(
        f.prepare(PaintInput::Eraser {
            path: &path,
            tip: bad
        }),
        Err(CoreError::InvalidParameter(_))
    ));
    let input = brush(&path, 0.5, 1.);
    let mut target = f.target;
    target.source = SourceId(ContentHash([0; 32]));
    assert!(matches!(
        prepare_stroke(
            &f.d.snapshot(),
            StrokeSpec {
                target,
                input,
                seed: 0
            },
            &f.renderer,
            &f.store,
            &f.limits,
            &CancelToken::default()
        ),
        Err(CoreError::StalePreimage)
    ));
    let unrelated = MemoryBlobStore::with_resources(
        limits::Resources::new(16 << 20, 16 << 20, 1 << 20, 1 << 20).unwrap(),
        1 << 20,
        0,
        None,
    )
    .unwrap();
    assert!(matches!(
        prepare_stroke(
            &f.d.snapshot(),
            StrokeSpec {
                target: f.target,
                input,
                seed: 0
            },
            &f.renderer,
            &unrelated,
            &f.limits,
            &CancelToken::default()
        ),
        Err(CoreError::InvalidParameter("paint accounting roots"))
    ));
    assert_eq!(f.d.project_hash().unwrap(), before);
    let empty = prepare_selection(
        &f.d.snapshot(),
        SelectionRequest::Shape {
            shape: SelectionShape::Rectangle {
                min: [0., 0.],
                max: [0., 0.],
            },
            combine: SelectionCombine::Replace,
            finish: Default::default(),
        },
        &f.renderer,
        &f.store,
        &f.limits,
        &CancelToken::default(),
    )
    .unwrap();
    f.d.apply_selection(empty, &CancelToken::default()).unwrap();
    f.apply(input);
    assert_eq!(f.raw(0, 0), [0.; 4]);
    let mask = f.d.snapshot().state.selection().cloned().unwrap();
    f.d.apply(
        f.d.revision(),
        EditCommand::SetSelection {
            mask: Some(MaskRef {
                enabled: false,
                ..mask
            }),
        },
    )
    .unwrap();
    f.apply(input);
    assert_eq!(f.raw(0, 0), [-2., 4., 0.5, 1.]);
}

#[test]
fn transformed_selection_is_sampled_directly_at_target_document_point() {
    let mut f = Fixture::new(2, 1, vec![0.; 8]);
    let prepared = prepare_selection(
        &f.d.snapshot(),
        SelectionRequest::Shape {
            shape: SelectionShape::Rectangle {
                min: [0., 0.],
                max: [0.5, 1.],
            },
            combine: SelectionCombine::Replace,
            finish: Default::default(),
        },
        &f.renderer,
        &f.store,
        &f.limits,
        &CancelToken::default(),
    )
    .unwrap();
    f.d.apply_selection(prepared, &CancelToken::default())
        .unwrap();
    let mut mask = f.d.snapshot().state.selection().cloned().unwrap();
    let translation = Homography::new([1., 0., 0.25, 0., 1., 0., 0., 0., 1.]).unwrap();
    mask.mask_to_owner = translation;
    f.d.apply(
        f.d.revision(),
        EditCommand::SetSelection { mask: Some(mask) },
    )
    .unwrap();
    f.set(LayerPatch {
        transform: Some(translation),
        ..Default::default()
    });
    f.apply(brush(&[sample(0.75, 0.5, 1.)], 0.5, 1.));
    // Direct inverse mapping lands on mask center .5, which is exactly .5.
    // Sampling an intermediate document mask would produce .3125 instead.
    assert_eq!(f.raw(0, 0)[3], 0.5);
    assert_eq!(f.raw(1, 0)[3], 0.);
}

#[test]
fn ancestor_lock_rejects_edit_but_locked_hidden_transformed_clone_source_is_readable() {
    let mut f = Fixture::new(2, 1, vec![1., -2., 8., 1., 0., 0., 0., 0.]);
    let mut source = Layer::raster("frozen source".into(), f.target.source);
    source.locked = true;
    source.visible = false;
    source.transform = Homography::new([2., 0., 0., 0., 1., 0., 0., 0., 1.]).unwrap();
    let source_layer = source.id;
    f.d.apply(
        f.d.revision(),
        EditCommand::InsertLayer {
            parent: None,
            at: 0,
            layer: Box::new(source),
        },
    )
    .unwrap();
    f.apply(PaintInput::Clone {
        path: &[sample(1.5, 0.5, 1.)],
        tip: tip(0.5, 1.),
        sampling: CloneSampling::CurrentLayerRaw {
            layer: source_layer,
            source: f.target.source,
        },
        offset_document: [-0.5, 0.],
        aligned: true,
    });
    assert_eq!(f.raw(1, 0), [1., -2., 8., 1.]);
    let mut group = Layer::raster("parent".into(), f.target.source);
    group.kind = LayerKind::Group { children: vec![] };
    let parent = group.id;
    f.d.apply(
        f.d.revision(),
        EditCommand::InsertLayer {
            parent: None,
            at: 0,
            layer: Box::new(group),
        },
    )
    .unwrap();
    f.d.apply(
        f.d.revision(),
        EditCommand::MoveLayer {
            layer: f.target.layer,
            to: LayerPosition {
                parent: Some(parent),
                at: 0,
            },
        },
    )
    .unwrap();
    f.d.apply(
        f.d.revision(),
        EditCommand::SetLayer {
            layer: parent,
            patch: LayerPatch {
                locked: Some(true),
                ..Default::default()
            },
        },
    )
    .unwrap();
    assert!(
        matches!(f.prepare(brush(&[sample(0.5, 0.5, 1.)], 0.5, 1.)), Err(CoreError::Locked(id)) if id == parent)
    );
}
