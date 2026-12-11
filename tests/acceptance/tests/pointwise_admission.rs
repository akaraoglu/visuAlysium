//! T016/att-002: analytical witnesses and actual public ownership boundaries.
//! No production numerical helpers or Developer tests supply expected values.
use sha2::{Digest, Sha256};
use std::{
    alloc::{GlobalAlloc, Layout, System},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
        mpsc, Arc, Mutex,
    },
    time::Duration,
};
use visualysium_core::{
    limits::{ResourcePool, Resources},
    ops::{Curve, LutDomain, OperationKind as Op},
    *,
};

const TABLE_BYTES: usize = 32 * 32 * 32 * 3 * 4;
const SOURCE_SCRATCH: usize = 2_097_184;
const CURVE_SCRATCH: usize = 32_768;
const SESSION_BYTES: usize = 64 << 20;

// This separate test executable observes only table-sized allocations during
// two synchronous API calls. No worker exists while the observer is enabled.
struct TableAllocator;
#[global_allocator]
static ALLOCATOR: TableAllocator = TableAllocator;
static OBSERVING: AtomicBool = AtomicBool::new(false);
static OBSERVED_POOL: Mutex<Option<ResourcePool>> = Mutex::new(None);
static COUNT: AtomicUsize = AtomicUsize::new(0);
static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
static MIN_CHARGE: AtomicUsize = AtomicUsize::new(usize::MAX);

fn allocated(size: usize, ptr: *mut u8) {
    if size == TABLE_BYTES && !ptr.is_null() && OBSERVING.load(SeqCst) {
        COUNT.fetch_add(1, SeqCst);
        let live = LIVE.fetch_add(1, SeqCst) + 1;
        PEAK.fetch_max(live, SeqCst);
        // Pool bookkeeping allocates small guards, never TABLE_BYTES, so this
        // cannot recursively lock the observer on the allocation being watched.
        let pool = OBSERVED_POOL.lock().unwrap();
        MIN_CHARGE.fetch_min(pool.as_ref().unwrap().used(), SeqCst);
    }
}
unsafe impl GlobalAlloc for TableAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = System.alloc(layout);
        allocated(layout.size(), ptr);
        ptr
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let ptr = System.alloc_zeroed(layout);
        allocated(layout.size(), ptr);
        ptr
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if layout.size() == TABLE_BYTES && OBSERVING.load(SeqCst) {
            LIVE.fetch_sub(1, SeqCst);
        }
        System.dealloc(ptr, layout);
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        let next = System.realloc(ptr, layout, size);
        if !next.is_null() {
            if layout.size() == TABLE_BYTES && OBSERVING.load(SeqCst) {
                LIVE.fetch_sub(1, SeqCst);
            }
            allocated(size, next);
        }
        next
    }
}
struct Observation;
impl Observation {
    fn begin(pool: &ResourcePool) -> Self {
        assert!(!OBSERVING.load(SeqCst));
        *OBSERVED_POOL.lock().unwrap() = Some(pool.clone());
        COUNT.store(0, SeqCst);
        LIVE.store(0, SeqCst);
        PEAK.store(0, SeqCst);
        MIN_CHARGE.store(usize::MAX, SeqCst);
        OBSERVING.store(true, SeqCst);
        Self
    }
}
impl Drop for Observation {
    fn drop(&mut self) {
        OBSERVING.store(false, SeqCst);
        *OBSERVED_POOL.lock().unwrap() = None;
    }
}

fn resources() -> Resources {
    Resources::new(SESSION_BYTES, SESSION_BYTES, SESSION_BYTES, 1 << 20).unwrap()
}
fn curves(constant: bool) -> Op {
    let mut scopes: Box<[[Curve; 4]; 3]> = Box::new(std::array::from_fn(|_| {
        std::array::from_fn(|_| Curve::default())
    }));
    if constant {
        for channel in 1..4 {
            scopes[0][channel].nodes = vec![[0., 1. / 32.], [1., 1. / 32.]];
        }
    }
    Op::Curves { scopes }
}
fn lut(edge: u16, entries: Vec<[f32; 3]>) -> Op {
    Op::CubeLut {
        edge,
        entries,
        shaper: None,
        min: [0.; 3],
        max: [1.; 3],
        domain: LutDomain::LinearWorking,
    }
}
fn fixture(pixels: Vec<f32>) -> (Document, MemoryBlobStore, LinearFrame) {
    let frame = LinearFrame::new(
        (pixels.len() / 4) as u32,
        1,
        pixels,
        &ResourceLimits::default(),
    )
    .unwrap();
    let store = MemoryBlobStore::with_resources(resources(), 16 << 20, 0, None).unwrap();
    let record = stage_frame(
        &frame,
        None,
        "T016 tiny independent witness".into(),
        &store,
        &CancelToken::default(),
    )
    .unwrap();
    let id = record.id();
    let sources = Arc::new(SourceStore::new(vec![record], store.shared()).unwrap());
    let doc = Document::new(
        DocumentState::from_source(id, &sources).unwrap(),
        sources,
        HistoryLimits::default(),
    )
    .unwrap();
    (doc, store, frame)
}
fn install(doc: &mut Document, op: Op) {
    doc.apply(
        doc.revision(),
        EditCommand::SetOperation {
            layer: doc.snapshot().state.roots()[0],
            at: 0,
            operation: Operation::new(op).unwrap(),
        },
    )
    .unwrap();
}
fn request(doc: &Document) -> RenderRequest {
    RenderRequest {
        snapshot: doc.snapshot(),
        preview: None,
        view_epoch: 16,
        roi: RectI {
            x: 0,
            y: 0,
            width: doc.snapshot().state.canvas().width,
            height: 1,
        },
        mip: 0,
        purpose: RenderPurpose::Export,
        quality: Quality::Full,
        colour: ColourPipeline::working(),
        cancel: CancelToken::default(),
    }
}
fn renderer(
    store: &MemoryBlobStore,
    scratch: usize,
    backend: Option<Arc<dyn RenderBackend>>,
) -> Renderer {
    Renderer::new(
        RendererConfig {
            threads: 1,
            scratch_bytes: scratch,
            preference: if backend.is_some() {
                BackendPreference::Gpu
            } else {
                BackendPreference::Cpu
            },
            ..Default::default()
        },
        store.shared(),
        backend,
    )
    .unwrap()
}

#[test]
fn hdr_constant_curves_keep_analytical_result_in_apply_render_and_merge() {
    let (mut doc, store, frame) = fixture(vec![2f32.powi(120), 2f32.powi(120), 2f32.powi(120), 1.]);
    let op = curves(true);
    // Neutral display RGB maps back to the same neutral working RGB; 1/32 is
    // in the inverse sRGB linear branch. This is an analytical expectation.
    let expected = (1. / 32. / 12.92) as f32;
    let check = |pixels: &[f32]| {
        for &channel in &pixels[..3] {
            assert!(
                (channel - expected).abs() <= 1e-9,
                "{channel} != {expected}"
            );
        }
        assert_eq!(pixels[3].to_bits(), 1f32.to_bits());
    };
    check(
        op.apply(&frame, &ResourceLimits::default())
            .unwrap()
            .pixels(),
    );
    install(&mut doc, op);
    let r = renderer(&store, SOURCE_SCRATCH, None);
    let rendered = r.render(&doc.snapshot(), &CancelToken::default()).unwrap();
    check(rendered.pixels());
    let record = stage_frame(
        &rendered,
        None,
        "analytically checked merge".into(),
        &store,
        &CancelToken::default(),
    )
    .unwrap();
    let id = record.id();
    doc.install_source(record).unwrap();
    let layer = doc.snapshot().state.roots()[0];
    let prepared = PreparedMerge::new(&doc.snapshot(), vec![layer], id).unwrap();
    doc.apply(
        doc.revision(),
        EditCommand::Merge {
            layers: vec![layer],
            rendered: prepared,
        },
    )
    .unwrap();
    check(
        r.render(&doc.snapshot(), &CancelToken::default())
            .unwrap()
            .pixels(),
    );
}

#[test]
fn affine_lut_exact_offsets_survive_all_axis_orders_ties_and_signed_extrapolation() {
    // For every ordered axis pair the affine function is 1-x_a+x_b.
    // Set x_a=x_b exactly, so the exact answer is 1 without subtracting
    // huge numbers in the expected-value calculation.
    for a in 0..3 {
        for b in 0..3 {
            if a == b {
                continue;
            }
            let c = 3 - a - b;
            let entries = (0..8)
                .map(|i| {
                    let p = [(i & 1) as f32, ((i >> 1) & 1) as f32, ((i >> 2) & 1) as f32];
                    [1. - p[a] + p[b], 0., 0.]
                })
                .collect();
            let op = lut(2, entries);
            let mut pixels = vec![];
            for equal in [2f32.powi(60), -2f32.powi(60)] {
                for unused in [0., equal, 2. * equal, -2. * equal] {
                    let mut p = [0.; 4];
                    p[a] = equal;
                    p[b] = equal;
                    p[c] = unused;
                    p[3] = 1.;
                    pixels.extend(p);
                }
            }
            let (mut doc, store, frame) = fixture(pixels);
            let check = |pixels: &[f32]| {
                for p in pixels.chunks_exact(4) {
                    assert_eq!(p, &[1., 0., 0., 1.], "axes {a}/{b}");
                }
            };
            check(
                op.apply(&frame, &ResourceLimits::default())
                    .unwrap()
                    .pixels(),
            );
            install(&mut doc, op);
            let r = renderer(&store, SOURCE_SCRATCH, None);
            check(
                r.render(&doc.snapshot(), &CancelToken::default())
                    .unwrap()
                    .pixels(),
            );
        }
    }
}

struct ScratchBackend {
    calls: AtomicUsize,
    session: Resources,
    observed: Mutex<Vec<usize>>,
}
impl RenderBackend for ScratchBackend {
    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            generation: 16,
            hardware: false,
            kernels: vec![(KernelKind::Colour, 2)],
            max_tile_bytes: 1_048_576,
        }
    }
    fn execute(
        &self,
        plan: &RenderPlan,
        ctx: &RenderContext,
    ) -> Result<RenderedTiles, RenderError> {
        self.calls.fetch_add(1, SeqCst);
        let mut tiles = vec![];
        for task in &plan.tasks {
            let expected = match &task.stage {
                TileStage::Source => SOURCE_SCRATCH,
                TileStage::SharedOperation(owner) if matches!(owner.kind(), Op::Curves { .. }) => {
                    CURVE_SCRATCH
                }
                stage => panic!("unexpected stage {stage:?}"),
            };
            assert_eq!(
                self.session.scratch.used(),
                expected,
                "prepaid before backend"
            );
            let tile = ctx.execute_cpu(task)?;
            assert_eq!(
                self.session.scratch.used(),
                expected,
                "no duplicate scratch charge"
            );
            self.observed.lock().unwrap().push(expected);
            tiles.push(ctx.publish(task, tile)?);
        }
        Ok(RenderedTiles {
            generation: 16,
            tiles,
        })
    }
}
#[test]
fn renderer_and_session_scratch_reject_before_dispatch_and_exact_admission_releases() {
    for mode in 0..4 {
        let (mut doc, store, _) = fixture(vec![0.25, 0.5, 1., 1.]);
        install(&mut doc, curves(false));
        let session = store.resources();
        let baseline = session.cpu.used();
        let backend = Arc::new(ScratchBackend {
            calls: AtomicUsize::new(0),
            session: session.clone(),
            observed: Mutex::new(vec![]),
        });
        let ceiling = match mode {
            0 => 1,
            1 => SOURCE_SCRATCH - 1,
            _ => SOURCE_SCRATCH,
        };
        let r = renderer(&store, ceiling, Some(backend.clone()));
        // Leave enough session scratch for submit/snapshot validation. The
        // intended failure is execution admission, observed via wait().
        let hold = (mode == 2).then(|| session.scratch.reserve(SESSION_BYTES - (1 << 20)).unwrap());
        let job = r
            .submit(request(&doc))
            .expect("snapshot validation must succeed");
        let result = job.wait();
        if mode < 3 {
            assert!(matches!(
                result,
                Err(RenderError::Core(CoreError::ResourceLimit(
                    LimitKind::BufferBytes
                )))
            ));
            assert_eq!(backend.calls.load(SeqCst), 0);
        } else {
            let result = result.unwrap();
            assert_eq!(result.pixels.tiles[0].1.sample(0, 0), &[0.25, 0.5, 1., 1.]);
            assert_eq!(
                *backend.observed.lock().unwrap(),
                [SOURCE_SCRATCH, CURVE_SCRATCH]
            );
        }
        drop(hold);
        assert_eq!(session.scratch.used(), 0);
        assert_eq!(r.resources().scratch.used(), 0);
        drop(r);
        drop(backend);
        assert_eq!(session.cpu.used(), baseline);
        drop(doc);
        drop(store);
        assert_eq!(session.cpu.used(), 0);
    }
}

#[test]
fn public_planning_and_prepared_merge_admit_the_only_edge32_table_copy() {
    for merge in [false, true] {
        let (mut doc, store, _) = fixture(vec![0., 0., 0., 1.]);
        install(&mut doc, lut(32, vec![[0.; 3]; 32usize.pow(3)]));
        let session = store.resources();
        let hold = session
            .cpu
            .reserve(SESSION_BYTES - session.cpu.used() - 600 * 1024)
            .unwrap();
        let baseline = session.cpu.used();
        let mut q = Some(request(&doc));
        let snapshot = doc.snapshot();
        let layer = snapshot.state.roots()[0];
        let observation = Observation::begin(&session.cpu);
        let outcome = if merge {
            PreparedMerge::new(&snapshot, vec![layer], snapshot.state.source()).map(drop)
        } else {
            dependency_plan(q.take().unwrap()).map(drop)
        };
        drop(observation);
        println!(
            "boundary={} count={} peak_live={} admitted_delta={} outcome={outcome:?}",
            if merge {
                "PreparedMerge"
            } else {
                "dependency_plan"
            },
            COUNT.load(SeqCst),
            PEAK.load(SeqCst),
            MIN_CHARGE.load(SeqCst).saturating_sub(baseline)
        );
        assert_eq!(
            COUNT.load(SeqCst),
            1,
            "exactly one library table allocation"
        );
        assert_eq!(PEAK.load(SeqCst), 1, "no uncharged transient second copy");
        assert_eq!(LIVE.load(SeqCst), 0, "all observed copies released");
        assert!(
            MIN_CHARGE.load(SeqCst) >= baseline + TABLE_BYTES,
            "charge must exist when allocator runs"
        );
        assert!(
            outcome.is_ok()
                || matches!(
                    outcome,
                    Err(CoreError::ResourceLimit(LimitKind::BufferBytes))
                )
        );
        assert_eq!(session.cpu.used(), baseline);
        drop(q);
        drop(snapshot);
        drop(hold);
        drop(doc);
        drop(store);
        assert_eq!(session.cpu.used(), 0);
    }
}

#[test]
fn returned_apply_frames_and_shared_task_clones_retain_charge_until_final_owner() {
    let session = resources();
    let limits = ResourceLimits::default().with_resources(session.clone());
    let frame = LinearFrame::new(1, 1, vec![0.25, 0.5, 1., 0.5], &limits).unwrap();
    assert_eq!(session.cpu.used(), 0, "caller-created input");
    let output = Op::Exposure { ev: 1. }.apply(&frame, &limits).unwrap();
    assert_eq!(output.pixels(), &[0.5, 1., 2., 0.5]);
    assert_eq!(session.cpu.used(), 16);
    let alias = output.clone();
    drop(output);
    assert_eq!(session.cpu.used(), 16);
    drop(alias);
    assert_eq!(session.cpu.used(), 0);
    let hold = session.cpu.reserve(SESSION_BYTES - 15).unwrap();
    assert!(matches!(
        Op::Exposure { ev: 1. }.apply(&frame, &limits),
        Err(CoreError::ResourceLimit(LimitKind::BufferBytes))
    ));
    drop(hold);

    let (mut doc, store, _) = fixture(vec![0., 0., 0., 1.]);
    install(&mut doc, lut(32, vec![[0.; 3]; 32usize.pow(3)]));
    let pool = store.resources().cpu;
    let baseline = pool.used();
    let plan = dependency_plan(request(&doc)).unwrap();
    let task = plan
        .tasks
        .iter()
        .find(|t| matches!(t.stage, TileStage::SharedOperation(_)))
        .unwrap()
        .clone();
    let owner = match &task.stage {
        TileStage::SharedOperation(owner) => owner.clone(),
        _ => unreachable!(),
    };
    let charge = pool.used();
    assert!(charge >= baseline + TABLE_BYTES);
    let alias = task.clone();
    assert_eq!(pool.used(), charge, "task clones share admitted table");
    drop(plan);
    drop(task);
    assert!(pool.used() >= baseline + TABLE_BYTES);
    drop(alias);
    assert!(
        pool.used() >= baseline + TABLE_BYTES,
        "explicit owner is last"
    );
    drop(owner);
    assert_eq!(pool.used(), baseline);
    drop(doc);
    drop(store);
    assert_eq!(pool.used(), 0);
}

#[test]
fn unrelated_default_scratch_exhaustion_preserves_isolated_hash_render_and_merge() {
    let (mut doc, store, _) = fixture(vec![0.25, 0.5, 1., 1.]);
    install(&mut doc, curves(false));
    let session = store.resources();
    let overlay = TileOverlay(std::collections::BTreeMap::from([(
        TileCoord { x: 2, y: 3, mip: 0 },
        ContentHash([0x11; 32]),
    )]));
    let literal = br#"[[{"mip":0,"x":2,"y":3},"1111111111111111111111111111111111111111111111111111111111111111"]]"#;
    let mut hasher = Sha256::new();
    hasher.update(15u64.to_le_bytes());
    hasher.update(b"tile-overlay-v1");
    hasher.update(literal);
    let expected = ContentHash(hasher.finalize().into());
    assert_eq!(
        overlay.hash(),
        expected,
        "unchanged legacy framing and digest"
    );
    let default = Resources::default();
    assert_eq!(default.scratch.used(), 0);
    // Accounting only: no 512 MiB backing allocation.
    let global_hold = default.scratch.reserve(512 << 20).unwrap();
    assert_eq!(default.scratch.used(), 512 << 20);
    {
        let canonical = canonical_bytes_in(&overlay, &session).unwrap();
        assert_eq!(&*canonical, literal);
    }
    assert_eq!(overlay.hash_in(&session).unwrap(), expected);
    let r = renderer(&store, SOURCE_SCRATCH, None);
    assert_eq!(
        r.render(&doc.snapshot(), &CancelToken::default())
            .unwrap()
            .pixels(),
        &[0.25, 0.5, 1., 1.]
    );
    PreparedMerge::new(
        &doc.snapshot(),
        vec![doc.snapshot().state.roots()[0]],
        doc.snapshot().state.source(),
    )
    .unwrap();
    drop(global_hold);
    assert_eq!(default.scratch.used(), 0);
    let own_hold = session.scratch.reserve(SESSION_BYTES).unwrap();
    assert!(matches!(
        overlay.hash_in(&session),
        Err(CoreError::ResourceLimit(LimitKind::BufferBytes))
    ));
    drop(own_hold);
    drop(r);
    drop(doc);
    drop(store);
    assert_eq!(session.cpu.used(), 0);
    assert_eq!(session.scratch.used(), 0);
}

#[test]
fn completed_public_errors_preserve_caller_tokens_after_shutdown() {
    // Existing independent tests already cover successful completion (256
    // cycles), native save (128), drop cancellation and queue scheduling.
    for _ in 0..32 {
        let (mut doc, store, _) = fixture(vec![f32::MAX, 1., 1., 1.]);
        install(&mut doc, Op::Exposure { ev: 1. });
        let r = renderer(&store, SOURCE_SCRATCH, None);
        let q = request(&doc);
        let caller = q.cancel.clone();
        assert!(matches!(
            r.submit(q).unwrap().wait(),
            Err(RenderError::Core(CoreError::NumericFailure))
        ));
        assert_eq!(caller.check(), Ok(()));
        drop(r);
        assert_eq!(caller.check(), Ok(()));
    }
}

struct ActiveUntilCancelled(mpsc::Sender<()>);
impl RenderBackend for ActiveUntilCancelled {
    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            generation: 16,
            hardware: false,
            kernels: vec![(KernelKind::Colour, 2)],
            max_tile_bytes: 1_048_576,
        }
    }
    fn execute(&self, _: &RenderPlan, ctx: &RenderContext) -> Result<RenderedTiles, RenderError> {
        self.0.send(()).unwrap();
        // Timed receive yields the CPU; cancellation is the outcome oracle.
        let (_sender, receiver) = mpsc::channel::<()>();
        loop {
            ctx.cancel.check()?;
            let _ = receiver.recv_timeout(Duration::from_millis(10));
        }
    }
}
#[test]
fn explicit_active_queued_cancel_and_shutdown_return_typed_cancellation() {
    for shutdown in [false, true] {
        let (doc, store, _) = fixture(vec![0.25, 0.5, 1., 1.]);
        let (entered, arrival) = mpsc::channel();
        let r = renderer(
            &store,
            SOURCE_SCRATCH,
            Some(Arc::new(ActiveUntilCancelled(entered))),
        );
        let q = request(&doc);
        let active_token = q.cancel.clone();
        let active = r.submit(q).unwrap();
        arrival.recv_timeout(Duration::from_secs(5)).unwrap();
        let q = request(&doc);
        let queued_token = q.cancel.clone();
        let queued = r.submit(q).unwrap();
        if !shutdown {
            queued.cancel();
            active.cancel();
        }
        drop(r);
        assert!(matches!(
            active.wait(),
            Err(RenderError::Core(CoreError::Cancelled))
        ));
        assert!(matches!(
            queued.wait(),
            Err(RenderError::Core(CoreError::Cancelled))
        ));
        assert_eq!(active_token.check(), Err(CoreError::Cancelled));
        assert_eq!(queued_token.check(), Err(CoreError::Cancelled));
        assert!(
            arrival.try_recv().is_err(),
            "cancelled queued work never dispatches"
        );
    }
}
