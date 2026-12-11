//! Backend protocol, cache and scheduler evidence through the public boundary.
//! Controlled channels establish ordering; no sleep is an execution oracle.
use std::{
    sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering},
        mpsc, Arc, Mutex,
    },
    time::Duration,
};
use visualysium_core::{ops::OperationKind, *};
fn document(width: u32) -> (Document, MemoryBlobStore) {
    let resources = limits::Resources::new(64 << 20, 64 << 20, 64 << 20, 1 << 20).unwrap();
    let store = MemoryBlobStore::with_resources(resources, 32 << 20, 0, None).unwrap();
    let frame = LinearFrame::new(
        width,
        3,
        (0..width * 3)
            .flat_map(|i| {
                [
                    -2. + i as f32 / 64.,
                    2.,
                    0.5,
                    [0., 1e-9, 0.25, 0.5, 1.][i as usize % 5],
                ]
            })
            .collect(),
        &ResourceLimits::default(),
    )
    .unwrap();
    let record = stage_frame(
        &frame,
        None,
        "backend independent".into(),
        &store,
        &CancelToken::default(),
    )
    .unwrap();
    let id = record.id();
    let sources = Arc::new(SourceStore::new(vec![record], store.shared()).unwrap());
    (
        Document::new(
            DocumentState::from_source(id, &sources).unwrap(),
            sources,
            HistoryLimits::default(),
        )
        .unwrap(),
        store,
    )
}

struct RetainedRejectedOutput {
    mode: u8,
    retained: Arc<Mutex<Vec<Arc<LinearTile>>>>,
}
impl RenderBackend for RetainedRejectedOutput {
    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            generation: 11,
            hardware: false,
            kernels: vec![(KernelKind::Colour, 3)],
            max_tile_bytes: 1_048_576,
        }
    }
    fn execute(
        &self,
        plan: &RenderPlan,
        ctx: &RenderContext,
    ) -> Result<RenderedTiles, RenderError> {
        let task = &plan.tasks[0];
        let tile = if self.mode == 1 {
            ctx.allocate_output(
                task,
                &vec![1.; (task.bounds.width * task.bounds.height * 4) as usize],
            )?
        } else {
            ctx.execute_cpu(task)?
        };
        self.retained.lock().unwrap().push(tile.clone());
        match self.mode {
            0 => Err(RenderError::DeviceLost),
            1 => Err(CoreError::NumericFailure.into()),
            _ => Ok(RenderedTiles {
                generation: 12,
                tiles: vec![ctx.publish(task, tile)?],
            }),
        }
    }
}

#[test]
fn failed_and_stale_backend_allocations_charge_session_until_last_external_owner() {
    for mode in 0..3 {
        let (d, store) = document(1);
        let resources = store.resources();
        let baseline = resources.cpu.used();
        let retained = Arc::new(Mutex::new(Vec::new()));
        let r = renderer(
            &store,
            Arc::new(RetainedRejectedOutput {
                mode,
                retained: retained.clone(),
            }),
            BackendPreference::Auto,
        );
        let result = r.submit(request(&d, 1)).unwrap().wait();
        if mode == 1 {
            assert!(result.is_err());
        } else {
            assert!(result.as_ref().unwrap().stats.cpu_fallback);
        }
        drop(result);
        drop(r);
        assert_eq!(retained.lock().unwrap().len(), 1);
        assert_eq!(resources.cpu.used(), baseline + 1_048_576);
        let last = retained.lock().unwrap()[0].clone();
        retained.lock().unwrap().clear();
        assert_eq!(resources.cpu.used(), baseline + 1_048_576);
        drop(last);
        assert_eq!(resources.cpu.used(), baseline);
        drop(d);
        drop(store);
        assert_eq!(resources.cpu.used(), 0);
    }
}

struct AdmissionProbe(AtomicUsize);
impl RenderBackend for AdmissionProbe {
    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            generation: 1,
            hardware: false,
            kernels: vec![(KernelKind::Colour, 3)],
            max_tile_bytes: 1_048_576,
        }
    }
    fn execute(&self, _: &RenderPlan, _: &RenderContext) -> Result<RenderedTiles, RenderError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Err(RenderError::OutOfMemory)
    }
}

#[test]
fn irreducible_cpu_output_is_rejected_before_external_backend_dispatch() {
    let (d, store) = document(1);
    let backend = Arc::new(AdmissionProbe(AtomicUsize::new(0)));
    let r = Renderer::new(
        RendererConfig {
            threads: 1,
            preference: BackendPreference::Gpu,
            cpu_resident: 1024,
            ..Default::default()
        },
        store.shared(),
        Some(backend.clone()),
    )
    .unwrap();
    assert!(r.submit(request(&d, 0)).unwrap().wait().is_err());
    assert_eq!(
        backend.0.load(Ordering::SeqCst),
        0,
        "a 1 MiB irreducible output cannot be dispatched into a 1 KiB CPU budget"
    );
}
fn request(d: &Document, epoch: u64) -> RenderRequest {
    RenderRequest {
        snapshot: d.snapshot(),
        preview: None,
        view_epoch: epoch,
        roi: RectI {
            x: 0,
            y: 0,
            width: d.snapshot().state.canvas().width,
            height: 3,
        },
        mip: 0,
        purpose: RenderPurpose::Export,
        quality: Quality::Full,
        colour: ColourPipeline::working(),
        cancel: CancelToken::default(),
    }
}
fn exposure(d: &mut Document, ev: f32) {
    let layer = d.snapshot().state.roots()[0];
    d.apply(
        d.revision(),
        EditCommand::SetOperation {
            layer,
            at: 0,
            operation: Operation::new(OperationKind::Exposure { ev }).unwrap(),
        },
    )
    .unwrap();
}
#[derive(Clone, Copy)]
enum Fault {
    None,
    Lost,
    Unsupported,
    Corrupt,
    Generation,
    Cancel,
}
struct FormulaBackend {
    calls: Mutex<Vec<TileTask>>,
    fault: Fault,
    generation: AtomicU64,
}
impl FormulaBackend {
    fn new(fault: Fault) -> Self {
        Self {
            calls: Mutex::new(vec![]),
            fault,
            generation: AtomicU64::new(11),
        }
    }
}
impl RenderBackend for FormulaBackend {
    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            generation: self.generation.load(Ordering::SeqCst),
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
        assert_eq!(plan.tasks.len(), 1);
        let t = &plan.tasks[0];
        assert_eq!(plan.outputs, [(t.output, t.coord)]);
        assert!(t.peak_bytes >= t.output_bytes);
        assert!(
            ctx.sources.blobs().resources().cpu.used() >= t.peak_bytes,
            "shared reservation precedes dispatch"
        );
        assert!(ctx.sources.blobs().resources().gpu.used() >= t.gpu_peak_bytes);
        assert_eq!(t.output_bytes, 1_048_576);
        assert_eq!(t.output_channels, 4);
        assert_eq!(t.version, 3);
        assert_eq!(
            t.strips.iter().map(|s| s.rows).sum::<u32>(),
            t.bounds.height
        );
        self.calls.lock().unwrap().push(t.clone());
        match self.fault {
            Fault::Lost => return Err(RenderError::DeviceLost),
            Fault::Unsupported => return Err(RenderError::UnsupportedKernel(t.kernel)),
            Fault::Cancel => ctx.cancel.cancel(),
            _ => {}
        }
        let w = t.bounds.width;
        let h = t.bounds.height;
        let mut values = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                let p = match &t.stage {
                    TileStage::Source => {
                        assert_eq!(t.inputs.len(), 1);
                        let binding = &t.inputs[0];
                        assert_eq!(binding.halo, 0);
                        assert_eq!(binding.channels, 4);
                        let tile = ctx.sources.load(binding.blob)?;
                        let p = tile.sample(x, y);
                        [p[0], p[1], p[2], p[3]]
                    }
                    TileStage::Operation(OperationKind::Exposure { ev }) => {
                        assert_eq!(t.dependencies.len(), 1);
                        let p = ctx.input(&t.dependencies[0])?.sample(x, y);
                        let g = 2f64.powf(*ev as f64);
                        [
                            (p[0] as f64 * g) as f32,
                            (p[1] as f64 * g) as f32,
                            (p[2] as f64 * g) as f32,
                            p[3],
                        ]
                    }
                    TileStage::Coverage { opacity } => {
                        // This fixture has no mask: coverage scales intrinsic alpha once.
                        assert_eq!(t.dependencies.len(), 1);
                        assert_eq!(t.dependency_spans.len(), 1);
                        let span = &t.dependency_spans[0];
                        assert_eq!(span.role, InputRole::Intrinsic);
                        assert_eq!((span.first, span.count), (0, 1));
                        let p = ctx.input(&t.dependencies[0])?.sample(x, y);
                        let a = p[3] * opacity;
                        [
                            if a > 1e-8 { p[0] } else { 0. },
                            if a > 1e-8 { p[1] } else { 0. },
                            if a > 1e-8 { p[2] } else { 0. },
                            a,
                        ]
                    }
                    TileStage::Composite { blend } => {
                        assert_eq!(*blend, BlendMode::Normal);
                        assert_eq!(t.dependencies.len(), 2);
                        assert_eq!(t.dependency_spans.len(), 2);
                        for (i, role) in [InputRole::Backdrop, InputRole::Source].iter().enumerate()
                        {
                            let span = &t.dependency_spans[i];
                            assert_eq!(span.role, *role);
                            assert_eq!((span.first, span.count), (i, 1));
                        }
                        let b = ctx.input(&t.dependencies[0])?.sample(x, y);
                        let s = ctx.input(&t.dependencies[1])?.sample(x, y);
                        // Coverage already supplied effective alpha to both inputs.
                        let ab = b[3] as f64;
                        let a = s[3] as f64;
                        let out = a + ab * (1. - a);
                        std::array::from_fn(|c| {
                            if c == 3 {
                                out as f32
                            } else if out > 1e-8 {
                                ((s[c] as f64 * a + b[c] as f64 * ab * (1. - a)) / out) as f32
                            } else {
                                0.
                            }
                        })
                    }
                    TileStage::Mip => {
                        let xx = (t.coord.x * 256 + x) * 2;
                        let yy = (t.coord.y * 256 + y) * 2;
                        let mut sum = [0f64; 4];
                        let mut count = 0.;
                        for dy in 0..2 {
                            for dx in 0..2 {
                                let px = xx + dx;
                                let py = yy + dy;
                                let child = t.dependencies.iter().find(|d| {
                                    px >= d.coord.x * 256
                                        && px < d.coord.x * 256 + d.bounds.width
                                        && py >= d.coord.y * 256
                                        && py < d.coord.y * 256 + d.bounds.height
                                });
                                if let Some(d) = child {
                                    let p = ctx
                                        .input(d)?
                                        .sample(px - d.coord.x * 256, py - d.coord.y * 256);
                                    for c in 0..3 {
                                        sum[c] += p[c] as f64 * p[3] as f64;
                                    }
                                    sum[3] += p[3] as f64;
                                    count += 1.;
                                }
                            }
                        }
                        assert!(count > 0.);
                        std::array::from_fn(|c| {
                            if c == 3 {
                                (sum[3] / count) as f32
                            } else if sum[3] / count > 1e-8 {
                                (sum[c] / sum[3]) as f32
                            } else {
                                0.
                            }
                        })
                    }
                    _ => return Err(RenderError::UnsupportedKernel(t.kernel)),
                };
                values.extend(p);
            }
        }
        let tile = Arc::new(LinearTile::new(w, h, values, &ResourceLimits::default())?);
        let mut output = ctx.publish(t, tile)?;
        if matches!(self.fault, Fault::Corrupt) {
            output.0 = ContentHash([77; 32]);
        }
        if matches!(self.fault, Fault::Generation) {
            self.generation.fetch_add(1, Ordering::SeqCst);
        }
        Ok(RenderedTiles {
            generation: 11,
            tiles: vec![output],
        })
    }
}
fn renderer(
    store: &MemoryBlobStore,
    backend: Arc<dyn RenderBackend>,
    preference: BackendPreference,
) -> Renderer {
    Renderer::new(
        RendererConfig {
            threads: 1,
            preference,
            cpu_resident: 64 * 1_048_576,
            ..Default::default()
        },
        store.shared(),
        Some(backend),
    )
    .unwrap()
}
#[test]
fn external_backend_evaluates_real_parameters_composition_mips_and_overlay() {
    let (mut d, store) = document(257);
    exposure(&mut d, 1.);
    let s = d.snapshot();
    let source = s.state.source();
    let mut top = Layer::raster("overlay".into(), source);
    top.opacity = 0.5;
    let mut lower = s.state.layer(s.state.roots()[0]).unwrap().clone();
    lower.opacity = 0.75;
    d = Document::new(
        DocumentState::new(
            s.state.canvas().clone(),
            vec![lower.id, top.id],
            vec![lower, top],
            None,
            ProfileSet::default(),
            Metadata::default(),
            &s.sources,
        )
        .unwrap(),
        s.sources.clone(),
        HistoryLimits::default(),
    )
    .unwrap();
    let backend = Arc::new(FormulaBackend::new(Fault::None));
    let gpu = renderer(&store, backend.clone(), BackendPreference::Gpu);
    let cpu = Renderer::new(
        RendererConfig {
            threads: 1,
            preference: BackendPreference::Cpu,
            ..Default::default()
        },
        store.shared(),
        None,
    )
    .unwrap();
    let mut r = request(&d, 1);
    r.mip = 1;
    let before = d.project_hash().unwrap();
    let actual = gpu.submit(r.clone()).unwrap().wait().unwrap();
    let reference = cpu.submit(r).unwrap().wait().unwrap();
    assert_eq!(actual.stats.backend_generation, Some(11));
    assert!(!actual.stats.cpu_fallback);
    assert_eq!(actual.pixels.tiles.len(), reference.pixels.tiles.len());
    for ((c, a), (cc, b)) in actual.pixels.tiles.iter().zip(&reference.pixels.tiles) {
        assert_eq!(c, cc);
        for (a, b) in a.padded_samples().iter().zip(b.padded_samples()) {
            assert!((*a - *b).abs() < 3e-6);
        }
    }
    let calls = backend.calls.lock().unwrap();
    assert!(calls.iter().any(|t| matches!(
        t.stage,
        TileStage::Operation(OperationKind::Exposure { ev: 1. })
    )));
    for opacity in [0.75, 0.5] {
        assert!(calls.iter().any(|t| matches!(
            t.stage,
            TileStage::Coverage { opacity: value } if value == opacity
        )));
    }
    let composites: Vec<_> = calls
        .iter()
        .filter(|t| matches!(t.stage, TileStage::Composite { .. }))
        .collect();
    assert!(!composites.is_empty());
    for composite in composites {
        assert!(matches!(
            composite.stage,
            TileStage::Composite {
                blend: BlendMode::Normal
            }
        ));
        for (dependency, opacity) in composite.dependencies.iter().zip([0.75, 0.5]) {
            assert!(calls.iter().any(|t| t.output == dependency.key
                && matches!(t.stage, TileStage::Coverage { opacity: value } if value == opacity)));
        }
    }
    assert!(calls.iter().any(|t| matches!(t.stage, TileStage::Mip)));
    assert_eq!(d.project_hash().unwrap(), before);
    drop(calls);
    // Paint a real edge tile. The backend must receive that blob, not the archival tile.
    let tile = LinearTile::new(1, 3, vec![0.25; 12], &ResourceLimits::default()).unwrap();
    let bytes = tile.encode();
    let hash = store
        .put(
            BlobKind::LinearPixels,
            &mut std::io::Cursor::new(&bytes),
            bytes.len() as u64,
            &CancelToken::default(),
        )
        .unwrap();
    let layer = d.snapshot().state.roots()[0];
    d.apply(
        d.revision(),
        EditCommand::PaintTiles {
            layer,
            before: TileOverlay::default().hash(),
            patch: TilePatch {
                base: d.snapshot().state_id,
                tiles: [(TileCoord { x: 1, y: 0, mip: 0 }, hash)]
                    .into_iter()
                    .collect(),
            },
        },
    )
    .unwrap();
    gpu.submit(request(&d, 2)).unwrap().wait().unwrap();
    assert!(backend
        .calls
        .lock()
        .unwrap()
        .iter()
        .flat_map(|t| &t.inputs)
        .any(|i| i.blob == hash));
}
#[test]
fn injected_faults_fallback_generation_cancel_and_cpu_partition() {
    for fault in [Fault::Lost, Fault::Unsupported, Fault::Generation] {
        let (d, store) = document(1);
        let backend = Arc::new(FormulaBackend::new(fault));
        let r = renderer(&store, backend, BackendPreference::Auto);
        let before = d.project_hash().unwrap();
        let result = r.submit(request(&d, 0)).unwrap().wait().unwrap();
        assert!(result.stats.cpu_fallback);
        assert_eq!(result.pixels.tiles[0].1.sample(0, 0), [-2., 2., 0.5, 0.]);
        assert_eq!(d.project_hash().unwrap(), before);
    }
    for fault in [
        Fault::Lost,
        Fault::Corrupt,
        Fault::Generation,
        Fault::Cancel,
    ] {
        let (d, store) = document(1);
        let backend = Arc::new(FormulaBackend::new(fault));
        let r = renderer(&store, backend, BackendPreference::Gpu);
        let before = d.project_hash().unwrap();
        assert!(r.submit(request(&d, 0)).unwrap().wait().is_err());
        assert_eq!(d.project_hash().unwrap(), before);
    }
    let (d, store) = document(1);
    let backend = Arc::new(FormulaBackend::new(Fault::Lost));
    let r = renderer(&store, backend.clone(), BackendPreference::Cpu);
    let request = request(&d, 0);
    let token = request.cancel.clone();
    r.submit(request).unwrap().wait().unwrap();
    assert!(
        token.check().is_ok(),
        "successful wait must not cancel caller token"
    );
    assert!(backend.calls.lock().unwrap().is_empty());
}
#[test]
fn retained_cache_survives_result_drop_and_invalidates_semantic_changes() {
    let (mut d, store) = document(257);
    let backend = Arc::new(FormulaBackend::new(Fault::None));
    let r = renderer(&store, backend.clone(), BackendPreference::Gpu);
    let first = r.submit(request(&d, 0)).unwrap().wait().unwrap();
    let bytes: Vec<_> = first.pixels.tiles.iter().map(|(_, t)| t.encode()).collect();
    drop(first);
    let count = backend.calls.lock().unwrap().len();
    let warm = r.submit(request(&d, 1)).unwrap().wait().unwrap();
    assert_eq!(backend.calls.lock().unwrap().len(), count);
    assert_eq!(
        warm.pixels
            .tiles
            .iter()
            .map(|(_, t)| t.encode())
            .collect::<Vec<_>>(),
        bytes
    );
    drop(warm);
    let layer = d.snapshot().state.roots()[0];
    d.apply(
        d.revision(),
        EditCommand::SetLayer {
            layer,
            patch: LayerPatch {
                name: Some("renamed".into()),
                ..Default::default()
            },
        },
    )
    .unwrap();
    r.submit(request(&d, 2)).unwrap().wait().unwrap();
    assert_eq!(backend.calls.lock().unwrap().len(), count);
    exposure(&mut d, 1.);
    let changed = r.submit(request(&d, 3)).unwrap().wait().unwrap();
    assert!(backend.calls.lock().unwrap().len() > count);
    assert_ne!(changed.pixels.tiles[0].1.encode(), bytes[0]);
    drop(changed);
    // Quality and colour attribution participate in keys; fresh/warm results agree.
    let mut q = request(&d, 4);
    q.quality = Quality::Approximate;
    let count = backend.calls.lock().unwrap().len();
    let p = r.submit(q.clone()).unwrap().wait().unwrap();
    assert!(backend.calls.lock().unwrap().len() > count);
    let fresh = renderer(
        &store,
        Arc::new(FormulaBackend::new(Fault::None)),
        BackendPreference::Gpu,
    );
    let f = fresh.submit(q).unwrap().wait().unwrap();
    assert_eq!(p.pixels.tiles[0].1.encode(), f.pixels.tiles[0].1.encode());
    d.apply(
        d.revision(),
        EditCommand::SetCanvas {
            geometry: CanvasEdit::Crop {
                canvas: CanvasSpec::new(256, 3).unwrap(),
            },
        },
    )
    .unwrap();
    let old = r.submit(request(&d, 5)).unwrap().wait();
    let fresh = renderer(
        &store,
        Arc::new(FormulaBackend::new(Fault::None)),
        BackendPreference::Gpu,
    );
    let new = fresh.submit(request(&d, 5)).unwrap().wait();
    assert!(
        old.is_err() && new.is_err(),
        "warm geometry must reject same unsupported transform as fresh"
    );
}
// Each backend dispatch acknowledges its arrival and waits on the test's channel.
struct GatedBackend {
    entered: mpsc::Sender<()>,
    release: Mutex<mpsc::Receiver<()>>,
    calls: AtomicUsize,
}
impl RenderBackend for GatedBackend {
    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            generation: 1,
            hardware: false,
            kernels: vec![(KernelKind::Colour, 3)],
            max_tile_bytes: 1_048_576,
        }
    }
    fn execute(&self, _: &RenderPlan, ctx: &RenderContext) -> Result<RenderedTiles, RenderError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.entered.send(()).unwrap();
        loop {
            ctx.cancel.check()?;
            match self
                .release
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_millis(10))
            {
                Ok(()) => return Err(RenderError::DeviceLost),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(_) => return Err(RenderError::DeviceLost),
            }
        }
    }
}
#[test]
fn channel_ordered_queue_bound_dropped_jobs_and_shutdown_release() {
    let (d, store) = document(1);
    let resources = store.resources();
    let (entered, arrived) = mpsc::channel();
    let (release, gate) = mpsc::channel();
    let backend = Arc::new(GatedBackend {
        entered,
        release: Mutex::new(gate),
        calls: AtomicUsize::new(0),
    });
    let r = renderer(&store, backend.clone(), BackendPreference::Auto);
    let mut first = request(&d, 1);
    first.purpose = RenderPurpose::Interactive;
    let first_token = first.cancel.clone();
    let active = r.submit(first).unwrap();
    arrived.recv_timeout(Duration::from_secs(5)).unwrap();
    let mut queued = request(&d, 2);
    queued.purpose = RenderPurpose::Interactive;
    let (queued_doc, queued_store) = document(1);
    let queued_resources = queued_store.resources();
    let unique = request(&queued_doc, 20);
    let weak = Arc::downgrade(&unique.snapshot.state);
    let lifetime_job = r.submit(unique).unwrap();
    let dropped = r
        .submit(RenderRequest {
            cancel: CancelToken::default(),
            ..queued.clone()
        })
        .unwrap();
    drop(queued_doc);
    drop(queued_store);
    let last = r
        .submit(RenderRequest {
            cancel: CancelToken::default(),
            ..queued.clone()
        })
        .unwrap();
    assert!(matches!(
        r.submit(RenderRequest {
            cancel: CancelToken::default(),
            ..queued.clone()
        }),
        Err(CoreError::ResourceLimit(LimitKind::Queue))
    ));
    let before = queued_resources.cpu.used();
    drop(lifetime_job);
    drop(dropped);
    assert!(
        weak.upgrade().is_none(),
        "queue must promptly drop the last snapshot owner"
    );
    assert!(
        queued_resources.cpu.used() < before,
        "queued last-owner drop releases charged state"
    );
    let replacement = r.submit(queued).unwrap();
    drop(active);
    assert!(matches!(first_token.check(), Err(CoreError::Cancelled)));
    // Active cancellation is observed in the backend loop, then the queued work enters.
    arrived.recv_timeout(Duration::from_secs(5)).unwrap();
    drop(r);
    assert!(last.wait().is_err());
    assert!(replacement.wait().is_err());
    drop(release);
    drop(backend);
    drop(d);
    drop(store);
    assert_eq!(resources.cpu.used(), 0);
    assert_eq!(resources.gpu.used(), 0);
}
struct OrderedBackend {
    entered: mpsc::Sender<u32>,
    release: Mutex<mpsc::Receiver<()>>,
}
impl RenderBackend for OrderedBackend {
    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            generation: 1,
            hardware: false,
            kernels: vec![(KernelKind::Colour, 3)],
            max_tile_bytes: 1_048_576,
        }
    }
    fn execute(
        &self,
        plan: &RenderPlan,
        ctx: &RenderContext,
    ) -> Result<RenderedTiles, RenderError> {
        self.entered
            .send(plan.tasks[0].parameters.canvas.width)
            .unwrap();
        loop {
            ctx.cancel.check()?;
            match self
                .release
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_millis(10))
            {
                Ok(()) => return Err(RenderError::DeviceLost),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(_) => return Err(RenderError::DeviceLost),
            }
        }
    }
}
#[test]
fn interactive_work_precedes_older_export_queue_by_channel_order() {
    let (active_doc, store) = document(1);
    let (export_doc, _export_store) = document(2);
    let (interactive_doc, _interactive_store) = document(3);
    let (entered, arrival) = mpsc::channel();
    let (release, gate) = mpsc::channel();
    let backend = Arc::new(OrderedBackend {
        entered,
        release: Mutex::new(gate),
    });
    let r = renderer(&store, backend, BackendPreference::Auto);
    let active = r.submit(request(&active_doc, 0)).unwrap();
    assert_eq!(arrival.recv_timeout(Duration::from_secs(5)).unwrap(), 1);
    let export = r.submit(request(&export_doc, 1)).unwrap();
    let mut interactive = request(&interactive_doc, 2);
    interactive.purpose = RenderPurpose::Interactive;
    let interactive = r.submit(interactive).unwrap();
    release.send(()).unwrap();
    active.wait().unwrap();
    assert_eq!(
        arrival.recv_timeout(Duration::from_secs(5)).unwrap(),
        3,
        "interactive queue has priority at the next scheduling boundary"
    );
    release.send(()).unwrap();
    interactive.wait().unwrap();
    assert_eq!(arrival.recv_timeout(Duration::from_secs(5)).unwrap(), 2);
    release.send(()).unwrap();
    export.wait().unwrap();
}
#[test]
fn retained_lru_eviction_and_output_owners_keep_shared_charges() {
    let (mut d, store) = document(1);
    let resources = store.resources();
    let backend = Arc::new(FormulaBackend::new(Fault::None));
    let r = Renderer::new(
        RendererConfig {
            threads: 1,
            preference: BackendPreference::Gpu,
            cpu_resident: 8 * 1_048_576,
            ..Default::default()
        },
        store.shared(),
        Some(backend),
    )
    .unwrap();
    let initial = r.submit(request(&d, 0)).unwrap().wait().unwrap();
    let weak = Arc::downgrade(&initial.pixels.tiles[0].1);
    drop(initial);
    assert!(weak.upgrade().is_some());
    exposure(&mut d, 1.);
    let output = r.submit(request(&d, 1)).unwrap().wait().unwrap();
    assert!(
        weak.upgrade().is_none(),
        "bounded retained LRU evicts the old allocation"
    );
    let held = output.pixels.tiles[0].1.clone();
    drop(output);
    let before = resources.cpu.used();
    drop(r);
    assert!(
        resources.cpu.used() >= 1_048_576,
        "external output alias keeps its allocation charged"
    );
    assert!(resources.cpu.used() <= before);
    drop(d);
    drop(store);
    assert_eq!(resources.cpu.used(), 1_048_576);
    assert_eq!(held.sample(0, 0), [-4., 4., 1., 0.]);
    drop(held);
    assert_eq!(resources.cpu.used(), 0);
    assert_eq!(resources.gpu.used(), 0);
}
#[test]
fn typed_halo_plan_binds_three_neighbor_prefixes_and_real_mip_children() {
    let (mut d, _store) = document(513);
    exposure(&mut d, 1.);
    let layer = d.snapshot().state.roots()[0];
    d.apply(
        d.revision(),
        EditCommand::SetOperation {
            layer,
            at: 1,
            operation: Operation::new(OperationKind::GaussianBlur { sigma_px: 2. }).unwrap(),
        },
    )
    .unwrap();
    let mut r = request(&d, 0);
    r.roi = RectI {
        x: 256,
        y: 0,
        width: 256,
        height: 3,
    };
    let plan = dependency_plan(r).unwrap();
    let blur = plan
        .tasks
        .iter()
        .find(|t| {
            matches!(
                t.stage,
                TileStage::Operation(OperationKind::GaussianBlur { .. })
            )
        })
        .unwrap();
    assert_eq!(blur.kernel, KernelKind::Convolve);
    assert_eq!(blur.dependencies.len(), 3);
    assert_eq!(
        blur.dependencies
            .iter()
            .map(|i| i.coord.x)
            .collect::<Vec<_>>(),
        [0, 1, 2]
    );
    for dep in &blur.dependencies {
        assert_eq!(dep.halo, 6);
        assert_eq!(dep.channels, 4);
        let prefix = plan.tasks.iter().find(|t| t.output == dep.key).unwrap();
        assert!(matches!(
            prefix.stage,
            TileStage::Operation(OperationKind::Exposure { ev: 1. })
        ));
        assert_eq!(prefix.coord, dep.coord);
    }
    // C5 now executes this exact declared halo. Compare the same global tile
    // from full and ROI requests; independent pixel math lives in geometry_detail.
    let cpu = Renderer::cpu(ResourceLimits::default());
    let full = cpu.submit(request(&d, 1)).unwrap().wait().unwrap();
    let roi = cpu
        .submit(RenderRequest {
            roi: RectI {
                x: 256,
                y: 0,
                width: 256,
                height: 3,
            },
            ..request(&d, 2)
        })
        .unwrap()
        .wait()
        .unwrap();
    let tile = full.pixels.tiles.iter().find(|(c, _)| c.x == 1).unwrap();
    for y in 0..tile.1.height() {
        for x in 0..tile.1.width() {
            assert_eq!(tile.1.sample(x, y), roi.pixels.tiles[0].1.sample(x, y));
        }
    }
    d.undo().unwrap();
    let mut r = request(&d, 2);
    r.mip = 1;
    let plan = dependency_plan(r).unwrap();
    for (at, t) in plan.tasks.iter().enumerate() {
        for dep in &t.dependencies {
            assert!(plan.tasks[..at].iter().any(|p| p.output == dep.key));
        }
        if matches!(t.stage, TileStage::Mip) {
            assert!(t
                .dependencies
                .iter()
                .all(|dep| dep.coord.mip + 1 == t.coord.mip));
            assert!(t.dependencies.iter().all(|dep| dep.halo == 0));
        }
    }
}
#[test]
fn colour_pipeline_identity_changes_cache_attribution_with_shared_lut_ownership() {
    let (d, store) = document(1);
    let resources = store.resources();
    let profile = visualysium_formats::icc::rgb_profile(RgbSpace::LinearRec2020).unwrap();
    let spec = ColourTransformSpec {
        input: profile.to_vec().into(),
        output: profile.to_vec().into(),
        proof: None,
        intent: RenderingIntent::Relative,
        proof_intent: RenderingIntent::Relative,
        black_point_compensation: false,
    };
    let samples: Vec<_> = (0..65)
        .flat_map(|b| {
            (0..65).flat_map(move |g| {
                (0..65).map(move |r| [r as f32 / 64., g as f32 / 64., b as f32 / 64.])
            })
        })
        .collect();
    let before = resources.cpu.used();
    let pipeline = Arc::new(ColourPipeline::new_in(samples, spec, &resources).unwrap());
    assert!(resources.cpu.used() >= before + 65 * 65 * 65 * 12);
    let alias = pipeline.clone();
    let backend = Arc::new(FormulaBackend::new(Fault::None));
    let r = renderer(&store, backend.clone(), BackendPreference::Gpu);
    r.submit(request(&d, 0)).unwrap().wait().unwrap();
    let count = backend.calls.lock().unwrap().len();
    let mut q = request(&d, 1);
    q.colour = pipeline;
    let hash = q.colour.hash();
    let output = r.submit(q.clone()).unwrap().wait().unwrap();
    assert_eq!(output.colour, hash);
    assert!(backend.calls.lock().unwrap().len() > count);
    let fresh = renderer(
        &store,
        Arc::new(FormulaBackend::new(Fault::None)),
        BackendPreference::Gpu,
    );
    let reference = fresh.submit(q).unwrap().wait().unwrap();
    assert_eq!(
        output.pixels.tiles[0].1.encode(),
        reference.pixels.tiles[0].1.encode()
    );
    drop(alias);
    drop(profile);
    drop(reference);
    drop(output);
    drop(fresh);
    drop(r);
    drop(d);
    drop(store);
    assert_eq!(resources.cpu.used(), 0);
}
struct InvalidBackend(u8);
impl RenderBackend for InvalidBackend {
    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            generation: 1,
            hardware: false,
            kernels: vec![(KernelKind::Colour, 3)],
            max_tile_bytes: 1_048_576,
        }
    }
    fn execute(
        &self,
        plan: &RenderPlan,
        ctx: &RenderContext,
    ) -> Result<RenderedTiles, RenderError> {
        let t = &plan.tasks[0];
        let tile = Arc::new(LinearTile::new(
            1,
            3,
            vec![0.; 12],
            &ResourceLimits::default(),
        )?);
        let mut output = ctx.publish(t, tile)?;
        let tiles = match self.0 {
            0 => {
                let wrong = Arc::new(LinearTile::new(
                    2,
                    3,
                    vec![0.; 24],
                    &ResourceLimits::default(),
                )?);
                assert!(ctx.publish(t, wrong.clone()).is_err());
                vec![(t.output, t.coord, wrong)]
            }
            1 => vec![],
            2 => {
                output.1.x += 1;
                vec![output]
            }
            3 => {
                ctx.cancel.cancel();
                vec![output]
            }
            4 => {
                let mask = Arc::new(LinearTile::with_channels(
                    1,
                    3,
                    1,
                    &[0.; 3],
                    &ResourceLimits::default(),
                )?);
                assert!(ctx.publish(t, mask.clone()).is_err());
                vec![(t.output, t.coord, mask)]
            }
            _ => vec![output.clone(), output],
        };
        Ok(RenderedTiles {
            generation: 1,
            tiles,
        })
    }
}
#[test]
fn invalid_backend_outputs_and_cancellation_after_backend_return_are_rejected() {
    for mode in 0..6 {
        let (d, store) = document(1);
        let r = renderer(
            &store,
            Arc::new(InvalidBackend(mode)),
            BackendPreference::Gpu,
        );
        let before = d.project_hash().unwrap();
        let error = r
            .submit(request(&d, mode as u64))
            .unwrap()
            .wait()
            .err()
            .unwrap();
        if mode == 3 {
            assert_eq!(error, RenderError::Core(CoreError::Cancelled));
        } else {
            assert!(matches!(
                error,
                RenderError::Core(CoreError::InvalidParameter(_))
            ));
        }
        assert_eq!(d.project_hash().unwrap(), before);
    }
}
#[test]
fn resource_exhaustion_and_precancel_fail_before_backend_dispatch_without_leaks() {
    for (cpu, gpu) in [(1, 64 * 1_048_576), (64 * 1_048_576, 1)] {
        let (d, store) = document(1);
        let resources = store.resources();
        let backend = Arc::new(FormulaBackend::new(Fault::None));
        let r = Renderer::new(
            RendererConfig {
                threads: 1,
                preference: BackendPreference::Gpu,
                cpu_resident: cpu,
                gpu_bytes: gpu,
                ..Default::default()
            },
            store.shared(),
            Some(backend.clone()),
        )
        .unwrap();
        let before = resources.cpu.used();
        assert!(r.submit(request(&d, 0)).unwrap().wait().is_err());
        assert!(backend.calls.lock().unwrap().is_empty());
        assert_eq!(resources.cpu.used(), before);
        assert_eq!(resources.gpu.used(), 0);
    }
    let (d, store) = document(1);
    let backend = Arc::new(FormulaBackend::new(Fault::None));
    let r = renderer(&store, backend.clone(), BackendPreference::Gpu);
    let q = request(&d, 0);
    q.cancel.cancel();
    assert!(matches!(r.submit(q), Err(CoreError::Cancelled)));
    assert!(backend.calls.lock().unwrap().is_empty());
}
