use std::{
    io::{Cursor, Read},
    sync::Arc,
};
use visualysium_core::*;

// Observe actual table allocations, including transient copies which disappear
// before a returned plan can be inspected. Only the test thread opts in.
struct TableAllocator;
struct TableObservation {
    pool: limits::ResourcePool,
    size: usize,
    charges: [usize; 4],
    pointers: [usize; 4],
    allocations: usize,
    live: usize,
    peak: usize,
}
thread_local! {
    static TABLE_OBSERVATION: std::cell::RefCell<Option<TableObservation>> = const { std::cell::RefCell::new(None) };
}
fn observe_table(pointer: *mut u8, size: usize, allocated: bool) {
    let _ = TABLE_OBSERVATION.try_with(|slot| {
        if let Ok(mut slot) = slot.try_borrow_mut() {
            if let Some(state) = slot.as_mut().filter(|s| s.size == size) {
                if allocated {
                    let at = state.allocations;
                    if at < state.charges.len() {
                        state.charges[at] = state.pool.used();
                        state.pointers[at] = pointer as usize;
                    }
                    state.allocations += 1;
                    state.live += 1;
                    state.peak = state.peak.max(state.live);
                } else if let Some(at) = state.pointers.iter().position(|&p| p == pointer as usize)
                {
                    state.pointers[at] = 0;
                    state.live -= 1;
                }
            }
        }
    });
}
// SAFETY: every allocation is delegated unchanged to System; observation never
// dereferences a pointer or allocates and cannot change allocation ownership.
unsafe impl std::alloc::GlobalAlloc for TableAllocator {
    unsafe fn alloc(&self, layout: std::alloc::Layout) -> *mut u8 {
        let pointer = unsafe { std::alloc::System.alloc(layout) };
        observe_table(pointer, layout.size(), true);
        pointer
    }
    unsafe fn dealloc(&self, pointer: *mut u8, layout: std::alloc::Layout) {
        observe_table(pointer, layout.size(), false);
        unsafe { std::alloc::System.dealloc(pointer, layout) };
    }
}
#[global_allocator]
static TABLE_ALLOCATOR: TableAllocator = TableAllocator;

fn pointwise_document(kind: ops::OperationKind) -> (Document, MemoryBlobStore) {
    let resources = limits::Resources::new(64 << 20, 128 << 20, 32 << 20, 1 << 20).unwrap();
    let store = MemoryBlobStore::with_resources(resources, 16 << 20, 0, None).unwrap();
    let frame = LinearFrame::new(1, 1, vec![0., 0., 0., 1.], &ResourceLimits::default()).unwrap();
    let source = stage_frame(
        &frame,
        None,
        "small".into(),
        &store,
        &CancelToken::default(),
    )
    .unwrap();
    let sources = Arc::new(SourceStore::new(vec![source.clone()], store.shared()).unwrap());
    let mut doc = Document::new(
        DocumentState::from_source(source.id(), &sources).unwrap(),
        sources,
        HistoryLimits::default(),
    )
    .unwrap();
    doc.apply(
        doc.revision(),
        EditCommand::SetOperation {
            layer: doc.snapshot().state.roots()[0],
            at: 0,
            operation: Operation::new(kind).unwrap(),
        },
    )
    .unwrap();
    (doc, store)
}
fn pointwise_request(doc: &Document) -> RenderRequest {
    let mut request = request(doc);
    request.roi.width = 1;
    request.roi.height = 1;
    request
}
fn identity_curves() -> ops::OperationKind {
    ops::OperationKind::Curves {
        scopes: Box::new(std::array::from_fn(|_| {
            std::array::from_fn(|_| ops::Curve::default())
        })),
    }
}

#[test]
fn pointwise_scratch_ceiling_rejects_before_any_backend_dispatch() {
    for session_exhausted in [false, true] {
        let (doc, store) = pointwise_document(identity_curves());
        let backend = Arc::new(AdmissionProbe(std::sync::atomic::AtomicUsize::new(0)));
        let resources = store.resources();
        let baseline = resources.cpu.used();
        let hold =
            session_exhausted.then(|| resources.scratch.reserve((128 << 20) - (1 << 20)).unwrap());
        let renderer = Renderer::new(
            RendererConfig {
                threads: 1,
                preference: BackendPreference::Gpu,
                scratch_bytes: if session_exhausted { 128 << 20 } else { 1 },
                ..Default::default()
            },
            store.shared(),
            Some(backend.clone()),
        )
        .unwrap();
        assert!(matches!(
            renderer.submit(pointwise_request(&doc)).unwrap().wait(),
            Err(RenderError::Core(CoreError::ResourceLimit(
                LimitKind::BufferBytes
            )))
        ));
        assert_eq!(backend.0.load(std::sync::atomic::Ordering::SeqCst), 0);
        drop(renderer);
        assert_eq!(resources.cpu.used(), baseline);
        drop(hold);
        assert_eq!(resources.scratch.used(), 0);
    }
}

struct ScratchAdmissionProbe(std::sync::atomic::AtomicUsize);
impl RenderBackend for ScratchAdmissionProbe {
    fn capabilities(&self) -> BackendCapabilities {
        AdmissionProbe(std::sync::atomic::AtomicUsize::new(0)).capabilities()
    }
    fn execute(
        &self,
        plan: &RenderPlan,
        context: &RenderContext,
    ) -> Result<RenderedTiles, RenderError> {
        let task = &plan.tasks[0];
        let expected = if matches!(task.stage, TileStage::Source) {
            2 * 1_048_592
        } else {
            32768
        };
        let resources = context.sources.blobs().resources();
        assert_eq!(
            resources.scratch.used(),
            expected,
            "prepaid before dispatch"
        );
        let output = context.execute_cpu(task)?;
        assert_eq!(
            resources.scratch.used(),
            expected,
            "CPU consumes prepaid capacity"
        );
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(RenderedTiles {
            generation: 1,
            tiles: vec![(task.output, task.coord, output)],
        })
    }
}

#[test]
fn pointwise_scratch_exact_ceiling_is_prepaid_without_double_charging() {
    let (doc, store) = pointwise_document(identity_curves());
    let backend = Arc::new(ScratchAdmissionProbe(std::sync::atomic::AtomicUsize::new(
        0,
    )));
    let baseline = store.resources().cpu.used();
    let renderer = Renderer::new(
        RendererConfig {
            threads: 1,
            preference: BackendPreference::Gpu,
            scratch_bytes: 2 * 1_048_592,
            ..Default::default()
        },
        store.shared(),
        Some(backend.clone()),
    )
    .unwrap();
    let output = renderer
        .submit(pointwise_request(&doc))
        .unwrap()
        .wait()
        .unwrap();
    assert_eq!(output.pixels.tiles[0].1.sample(0, 0), &[0., 0., 0., 1.]);
    assert_eq!(backend.0.load(std::sync::atomic::Ordering::SeqCst), 2);
    assert_eq!(store.resources().scratch.used(), 0);
    drop(output);
    drop(renderer);
    assert_eq!(store.resources().cpu.used(), baseline);
}

#[test]
fn pointwise_table_copies_are_admitted_before_allocation_in_dag_and_merge() {
    let payload = 32usize.pow(3) * 12;
    for merge in [false, true] {
        let (doc, store) = pointwise_document(ops::OperationKind::CubeLut {
            edge: 32,
            shaper: None,
            entries: vec![[0.; 3]; 32usize.pow(3)],
            min: [0.; 3],
            max: [1.; 3],
            domain: ops::LutDomain::LinearWorking,
        });
        let pool = store.resources().cpu;
        let hold = pool.reserve((64 << 20) - pool.used() - 600 * 1024).unwrap();
        let baseline = pool.used();
        TABLE_OBSERVATION.with(|slot| {
            *slot.borrow_mut() = Some(TableObservation {
                pool: pool.clone(),
                size: payload,
                charges: [0; 4],
                pointers: [0; 4],
                allocations: 0,
                live: 0,
                peak: 0,
            })
        });
        if merge {
            let snapshot = doc.snapshot();
            assert!(matches!(
                PreparedMerge::new(
                    &snapshot,
                    snapshot.state.roots().to_vec(),
                    snapshot.state.source()
                ),
                Err(CoreError::ResourceLimit(LimitKind::BufferBytes))
            ));
        } else {
            // Canonical serialization may reject after the single admitted
            // carrier copy; it must never create an uncharged planning copy.
            drop(dependency_plan(pointwise_request(&doc)));
        }
        let observation = TABLE_OBSERVATION.with(|slot| slot.borrow_mut().take().unwrap());
        assert_eq!(observation.allocations, 1, "merge={merge}");
        assert_eq!(observation.peak, 1, "merge={merge}");
        assert_eq!(observation.live, 0, "merge={merge}");
        assert!(
            observation.charges[0] >= baseline + payload,
            "merge={merge}"
        );
        println!(
            "table admission: merge={merge}, payload={payload}, headroom=614400, copies={}, peak_live={}, first_allocation_charge_delta={}",
            observation.allocations, observation.peak, observation.charges[0] - baseline,
        );
        assert_eq!(pool.used(), baseline);
        drop(hold);
    }
}

#[test]
fn pointwise_apply_and_shared_tasks_retain_charge_until_last_owner() {
    let resources = limits::Resources::new(1024, 1024, 1, 1).unwrap();
    let limits = ResourceLimits::default().with_resources(resources.clone());
    let frame = LinearFrame::new(1, 1, vec![1., 2., 3., 0.5], &limits).unwrap();
    let output = ops::OperationKind::Exposure { ev: 1. }
        .apply(&frame, &limits)
        .unwrap();
    assert_eq!(resources.cpu.used(), 16);
    let alias = output.clone();
    drop(output);
    assert_eq!(resources.cpu.used(), 16);
    drop(alias);
    assert_eq!(resources.cpu.used(), 0);
    let hold = resources.cpu.reserve(1023).unwrap();
    assert!(matches!(
        ops::OperationKind::Exposure { ev: 0. }.apply(&frame, &limits),
        Err(CoreError::ResourceLimit(LimitKind::BufferBytes))
    ));
    drop(hold);
    let (doc, store) = pointwise_document(identity_curves());
    let resources = store.resources();
    let baseline = resources.cpu.used();
    let plan = dependency_plan(pointwise_request(&doc)).unwrap();
    let task = plan
        .tasks
        .iter()
        .find(|t| matches!(t.stage, TileStage::SharedOperation(_)))
        .unwrap()
        .clone();
    drop(plan);
    assert!(resources.cpu.used() > baseline);
    let alias = task.clone();
    drop(task);
    assert!(resources.cpu.used() > baseline);
    drop(alias);
    assert_eq!(resources.cpu.used(), baseline);
}

#[test]
fn pointwise_isolated_hash_render_and_merge_ignore_exhausted_default_scratch() {
    let (doc, store) = pointwise_document(identity_curves());
    let snapshot = doc.snapshot();
    let resources = store.resources();
    let mut overlay = TileOverlay::default();
    overlay
        .0
        .insert(TileCoord { x: 1, y: 0, mip: 0 }, ContentHash([7; 32]));
    overlay
        .0
        .insert(TileCoord { x: 0, y: 1, mip: 2 }, ContentHash([9; 32]));
    let canonical = br#"[[{"mip":2,"x":0,"y":1},"0909090909090909090909090909090909090909090909090909090909090909"],[{"mip":0,"x":1,"y":0},"0707070707070707070707070707070707070707070707070707070707070707"]]"#;
    assert_eq!(
        &*canonical_bytes_in(&overlay, &resources).unwrap(),
        canonical
    );
    let expected = ContentHash::digest(b"tile-overlay-v1", canonical);
    let baseline = resources.cpu.used();
    let renderer = Renderer::new(
        RendererConfig {
            threads: 1,
            preference: BackendPreference::Cpu,
            ..Default::default()
        },
        store.shared(),
        None,
    )
    .unwrap();
    {
        // Accounting only: no 512 MiB allocation. RUST_TEST_THREADS=1 is required.
        let global = limits::Resources::default();
        let _full = global.scratch.reserve(512 << 20).unwrap();
        assert_eq!(overlay.hash_in(&resources).unwrap(), expected);
        let output = renderer
            .submit(pointwise_request(&doc))
            .unwrap()
            .wait()
            .unwrap();
        assert_eq!(output.pixels.tiles[0].1.sample(0, 0), &[0., 0., 0., 1.]);
        let prepared = PreparedMerge::new(
            &snapshot,
            snapshot.state.roots().to_vec(),
            snapshot.state.source(),
        )
        .unwrap();
        drop(prepared);
    }
    drop(renderer);
    assert_eq!(resources.cpu.used(), baseline);
    assert_eq!(resources.scratch.used(), 0);
    let tiny = limits::Resources::new(1024, 1, 1, 1).unwrap();
    assert!(matches!(
        overlay.hash_in(&tiny),
        Err(CoreError::ResourceLimit(LimitKind::BufferBytes))
    ));
}

struct AwaitCancellation(std::sync::mpsc::SyncSender<()>);
impl RenderBackend for AwaitCancellation {
    fn capabilities(&self) -> BackendCapabilities {
        AdmissionProbe(std::sync::atomic::AtomicUsize::new(0)).capabilities()
    }
    fn execute(
        &self,
        _: &RenderPlan,
        context: &RenderContext,
    ) -> Result<RenderedTiles, RenderError> {
        self.0.send(()).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            context.cancel.check()?;
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        Err(RenderError::BackendUnavailable)
    }
}

#[test]
fn pointwise_completed_success_and_error_retire_before_shutdown() {
    let (doc, store) = pointwise_document(identity_curves());
    for purpose in [RenderPurpose::Interactive, RenderPurpose::Export] {
        for failed in [false, true] {
            for _ in 0..16 {
                let renderer = Renderer::new(
                    RendererConfig {
                        threads: 1,
                        preference: if failed {
                            BackendPreference::Gpu
                        } else {
                            BackendPreference::Cpu
                        },
                        ..Default::default()
                    },
                    store.shared(),
                    failed.then(|| {
                        Arc::new(AdmissionProbe(std::sync::atomic::AtomicUsize::new(0)))
                            as Arc<dyn RenderBackend>
                    }),
                )
                .unwrap();
                let mut request = pointwise_request(&doc);
                request.purpose = purpose;
                let caller = request.cancel.clone();
                let result = renderer.submit(request).unwrap().wait();
                if failed {
                    assert!(matches!(result, Err(RenderError::OutOfMemory)));
                } else {
                    assert!(result.is_ok());
                }
                drop(renderer);
                assert_eq!(caller.check(), Ok(()));
            }
        }
    }
}

#[test]
fn pointwise_explicit_cancel_abandoned_job_and_shutdown_cancel_unfinished_work() {
    let (doc, store) = pointwise_document(identity_curves());
    for purpose in [RenderPurpose::Interactive, RenderPurpose::Export] {
        for mode in 0..3 {
            let (started, received) = std::sync::mpsc::sync_channel(1);
            let renderer = Renderer::new(
                RendererConfig {
                    threads: 1,
                    preference: BackendPreference::Gpu,
                    ..Default::default()
                },
                store.shared(),
                Some(Arc::new(AwaitCancellation(started))),
            )
            .unwrap();
            let mut request = pointwise_request(&doc);
            request.purpose = purpose;
            let caller = request.cancel.clone();
            let active = renderer.submit(request).unwrap();
            received
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap();
            let mut queued_request = pointwise_request(&doc);
            queued_request.purpose = purpose;
            let queued_caller = queued_request.cancel.clone();
            let queued = renderer.submit(queued_request).unwrap();
            match mode {
                0 => {
                    queued.cancel();
                    assert!(matches!(
                        queued.wait(),
                        Err(RenderError::Core(CoreError::Cancelled))
                    ));
                    active.cancel();
                    assert!(matches!(
                        active.wait(),
                        Err(RenderError::Core(CoreError::Cancelled))
                    ));
                    drop(renderer);
                }
                1 => {
                    queued.cancel();
                    assert!(matches!(
                        queued.wait(),
                        Err(RenderError::Core(CoreError::Cancelled))
                    ));
                    drop(active);
                    drop(renderer);
                }
                _ => {
                    drop(renderer);
                    assert!(matches!(
                        active.wait(),
                        Err(RenderError::Core(CoreError::Cancelled))
                    ));
                    assert!(matches!(
                        queued.wait(),
                        Err(RenderError::Core(CoreError::Cancelled))
                    ));
                }
            }
            assert_eq!(caller.check(), Err(CoreError::Cancelled));
            assert_eq!(queued_caller.check(), Err(CoreError::Cancelled));
            assert_eq!(store.resources().scratch.used(), 0);
            assert_eq!(store.resources().gpu.used(), 0);
        }
    }
}

fn record(store: &MemoryBlobStore, width: u32, value: f32) -> SourceRecord {
    let frame = LinearFrame::new(
        width,
        3,
        (0..width * 3)
            .flat_map(|i| {
                [
                    value + i as f32 / 1024.,
                    2.,
                    -1.,
                    if i % 2 == 0 { 0. } else { 0.75 },
                ]
            })
            .collect(),
        &ResourceLimits::default(),
    )
    .unwrap();
    stage_frame(&frame, None, "test".into(), store, &CancelToken::default()).unwrap()
}
fn document() -> (Document, MemoryBlobStore) {
    let resources =
        limits::Resources::new(64 * 1_048_576, 128 * 1_048_576, 32 * 1_048_576, 1_048_576).unwrap();
    let store = MemoryBlobStore::with_resources(resources, 16 * 1_048_576, 0, None).unwrap();
    let r = record(&store, 513, 0.25);
    let id = r.id();
    let sources = Arc::new(SourceStore::new(vec![r], store.shared()).unwrap());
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
#[test]
fn malformed_layer_identity_is_rejected_before_any_recursive_edit() {
    let (doc, _) = document();
    let snapshot = doc.snapshot();
    let mut value = serde_json::to_value(&*snapshot.state).unwrap();
    let id = snapshot.state.roots()[0];
    let key = serde_json::to_value(id)
        .unwrap()
        .as_str()
        .unwrap()
        .to_owned();
    value["layers"][&key]["id"] = serde_json::to_value(LayerId::new()).unwrap();
    value["layers"][&key]["kind"] = serde_json::json!({"Group": {"children": []}});
    let malformed: DocumentState = serde_json::from_value(value).unwrap();
    assert!(matches!(
        Document::new(
            malformed,
            snapshot.sources.clone(),
            HistoryLimits::default()
        ),
        Err(CoreError::InvalidGraph("layer key differs from identity"))
    ));
    assert_eq!(doc.snapshot().state_id, snapshot.state_id);
    // Duplicate serialized keys must not disappear into BTreeMap::insert.
    let layer = snapshot.state.layer(id).unwrap();
    let state = String::from_utf8(canonical_bytes(&*snapshot.state).unwrap().to_vec()).unwrap();
    let pair = format!("\"{key}\":{}", serde_json::to_string(layer).unwrap());
    let duplicated = state.replacen("\"layers\":{", &format!("\"layers\":{{{pair},"), 1);
    assert!(serde_json::from_str::<DocumentState>(&duplicated).is_err());
}

#[test]
fn live_frame_ownership_cannot_be_replaced_and_spare_capacity_is_charged() {
    let pool = limits::ResourcePool::new(4096).unwrap();
    let other = limits::ResourcePool::new(4096).unwrap();
    let frame = LinearFrame::new(1, 1, vec![0., 0., 0., 1.], &ResourceLimits::default())
        .unwrap()
        .with_reservation(pool.reserve(16).unwrap())
        .unwrap();
    let alias = frame.clone();
    assert!(frame
        .clone()
        .with_reservation(pool.reserve(0).unwrap())
        .is_err());
    assert_eq!(pool.used(), 16);
    assert!(frame
        .clone()
        .with_reservation(other.reserve(16).unwrap())
        .is_err());
    assert_eq!(
        other.used(),
        0,
        "rejected transfer must not acknowledge a new charge"
    );
    assert_eq!(pool.used(), 16);
    drop(frame);
    assert_eq!(alias.pixels(), [0., 0., 0., 1.]);
    assert_eq!(pool.used(), 16);
    drop(alias);
    assert_eq!(pool.used(), 0);
    let mut pixels = Vec::with_capacity(128);
    pixels.extend([0., 0., 0., 1.]);
    let capacity = pixels.capacity() * 4;
    let frame = LinearFrame::new(1, 1, pixels, &ResourceLimits::default()).unwrap();
    assert!(frame
        .clone()
        .with_reservation(pool.reserve(16).unwrap())
        .is_err());
    let frame = frame
        .with_reservation(pool.reserve(capacity).unwrap())
        .unwrap();
    assert_eq!(pool.used(), capacity);
    drop(frame);
    assert_eq!(pool.used(), 0);
}

#[test]
fn state_charge_exceeds_independent_metadata_structure_and_capacity_lower_bound() {
    let (doc, store) = document();
    let snapshot = doc.snapshot();
    let layer = snapshot
        .state
        .layer(snapshot.state.roots()[0])
        .unwrap()
        .clone();
    let mut metadata = Metadata::default();
    for i in 0..10000 {
        metadata.fields.insert(format!("{i:04x}"), String::new());
    }
    let mut spare = String::with_capacity(65536);
    spare.push('x');
    metadata.fields.insert("0000".into(), spare);
    let lower = metadata.fields.len() * 2 * std::mem::size_of::<String>()
        + metadata
            .fields
            .iter()
            .map(|(k, v)| k.capacity() + v.capacity())
            .sum::<usize>();
    let before = store.resources().cpu.used();
    let state = DocumentState::new(
        snapshot.state.canvas().clone(),
        vec![layer.id],
        vec![layer],
        None,
        ProfileSet::default(),
        metadata,
        &snapshot.sources,
    )
    .unwrap();
    assert!(state.retained_bytes().unwrap() >= lower);
    assert!(store.resources().cpu.used() >= before + lower);
    let detached = Arc::new(state);
    drop(snapshot);
    drop(doc);
    assert!(store.resources().cpu.used() >= lower);
    let clone = detached.try_clone_in(&store.resources()).unwrap();
    assert!(clone.retained_bytes().unwrap() >= 480000);
    drop(clone);
    drop(detached);
    drop(store);
}

#[test]
fn typed_archive_decode_peak_covers_nested_vectors_text_trees_and_spare_capacity() {
    let (base, store) = document();
    let snapshot = base.snapshot();
    let source = snapshot.state.source();
    let mut raster = Layer::raster("raster".into(), source);
    let mut entries = Vec::with_capacity(32);
    entries.resize(8, [0.5; 3]);
    let mut shaper = Vec::with_capacity(16);
    shaper.extend([[0.; 3], [1.; 3]]);
    if let LayerKind::Raster { ops, .. } = &mut raster.kind {
        ops.push(
            Operation::new(ops::OperationKind::CubeLut {
                edge: 2,
                shaper: Some(shaper),
                entries,
                min: [0.; 3],
                max: [1.; 3],
                domain: ops::LutDomain::LinearWorking,
            })
            .unwrap(),
        );
        ops.push(
            Operation::new(ops::OperationKind::Curves {
                scopes: Box::new(std::array::from_fn(|_| {
                    std::array::from_fn(|_| ops::Curve::default())
                })),
            })
            .unwrap(),
        );
    }
    let mut text = Layer::raster("text".into(), source);
    text.kind = LayerKind::Text {
        fallback: source,
        spec: TextSpec {
            text: "a".into(),
            runs: vec![TextRun {
                start: 0,
                end: 1,
                family: "Sans".into(),
                style: "Regular".into(),
                weight: 400,
                stretch: 1.,
                size_px: 12.,
                colour: [0., 0., 0., 1.],
                language: "en".into(),
                direction: TextDirection::Auto,
                font: FontIdentity {
                    postscript_name: "Sans".into(),
                    file_hash: None,
                },
            }],
            alignment: TextAlignment::Left,
            line_spacing: 1.,
            layout_width: 513.,
            transform: Homography::default(),
            engine: "test".into(),
            engine_version: "1".into(),
            fallback_hash: source.0,
        },
    };
    let mut group = Layer::raster("group".into(), source);
    group.kind = LayerKind::Group {
        children: vec![raster.id, text.id],
    };
    let group_id = group.id;
    let mut metadata = Metadata::default();
    let mut value = String::with_capacity(32768);
    value.push('x');
    metadata.fields.insert("spare".into(), value);
    let state = DocumentState::new(
        snapshot.state.canvas().clone(),
        vec![group.id],
        vec![group, raster, text],
        None,
        ProfileSet::default(),
        metadata,
        &snapshot.sources,
    )
    .unwrap();
    let mut doc = Document::new(state, snapshot.sources.clone(), HistoryLimits::default()).unwrap();
    let original = doc.snapshot().state_id;
    doc.apply(
        doc.revision(),
        EditCommand::SetLayer {
            layer: group_id,
            patch: LayerPatch {
                name: Some("new".into()),
                ..Default::default()
            },
        },
    )
    .unwrap();
    doc.undo().unwrap();
    assert_eq!(doc.snapshot().state_id, original);
    doc.redo().unwrap();
    let capture = doc.capture_project().unwrap();
    let index = serde_json::from_slice(&serde_json::to_vec(&capture).unwrap()).unwrap();
    let mut restored = Document::from_project(index, snapshot.sources.clone()).unwrap();
    restored.undo().unwrap();
    assert_eq!(restored.snapshot().state_id, original);
    restored.redo().unwrap();
    assert_eq!(restored.snapshot().state_id, capture.current().state_id);
    drop(store);
}

#[test]
fn borrowed_overlay_and_history_serialization_preserve_bytes_and_refuse_unadmitted_output() {
    let mut overlay = TileOverlay::default();
    overlay
        .0
        .insert(TileCoord { x: 1, y: 0, mip: 0 }, ContentHash([1; 32]));
    overlay
        .0
        .insert(TileCoord { x: 0, y: 2, mip: 0 }, ContentHash([2; 32]));
    let expected = format!(
        "[[{{\"mip\":0,\"x\":0,\"y\":2}},\"{}\"],[{{\"mip\":0,\"x\":1,\"y\":0}},\"{}\"]]",
        "02".repeat(32),
        "01".repeat(32),
    );
    assert_eq!(&*canonical_bytes(&overlay).unwrap(), expected.as_bytes());
    serde_json::to_writer(std::io::sink(), &overlay).unwrap();
    let tiny = limits::Resources::new(8, 1024, 1, 1).unwrap();
    assert!(canonical_bytes_in(&overlay, &tiny).is_err());
    assert_eq!(tiny.cpu.used(), 0);
    assert_eq!(tiny.scratch.used(), 0);

    let resources = limits::Resources::new(8 * 1_048_576, 8 * 1_048_576, 1, 1).unwrap();
    let store = MemoryBlobStore::with_resources(resources.clone(), 2 * 1_048_576, 0, None).unwrap();
    let record = record(&store, 1, 0.);
    let source = record.id();
    let sources = Arc::new(SourceStore::new(vec![record], store.shared()).unwrap());
    let mut doc = Document::new(
        DocumentState::from_source(source, &sources).unwrap(),
        sources,
        HistoryLimits::default(),
    )
    .unwrap();
    for i in 0..32 {
        doc.name_snapshot(doc.revision(), format!("{i:02}{}", "x".repeat(238)))
            .unwrap();
    }
    let state = doc.snapshot().state_id;
    let revision = doc.revision();
    let before = resources.cpu.used();
    assert!(matches!(
        doc.project_hash(),
        Err(CoreError::ResourceLimit(_))
    ));
    assert!(matches!(
        doc.capture_project(),
        Err(CoreError::ResourceLimit(_))
    ));
    assert_eq!(doc.revision(), revision);
    assert_eq!(doc.snapshot().state_id, state);
    assert_eq!(resources.cpu.used(), before);
    assert_eq!(resources.scratch.used(), 0);
}

#[test]
fn captured_project_preserves_history_names_sources_cursor_and_late_save_baseline() {
    let (mut doc, store) = document();
    let first = doc.snapshot();
    let layer = first.state.roots()[0];
    let named = doc
        .name_snapshot(doc.revision(), "initial named root".into())
        .unwrap();
    let early = doc.capture_project().unwrap();
    doc.apply(
        doc.revision(),
        EditCommand::SetLayer {
            layer,
            patch: LayerPatch {
                name: Some("committed".into()),
                ..Default::default()
            },
        },
    )
    .unwrap();
    doc.acknowledge_saved(&early).unwrap();
    assert!(doc.document_dirty());
    assert!(doc.project_dirty().unwrap());

    let next = record(&store, 513, 0.5);
    let next_id = next.id();
    doc.install_source(next).unwrap();
    let second = Layer::raster("replacement".into(), next_id);
    let second_id = second.id;
    doc.apply(
        doc.revision(),
        EditCommand::InsertLayer {
            parent: None,
            at: 1,
            layer: Box::new(second),
        },
    )
    .unwrap();
    doc.apply(doc.revision(), EditCommand::RemoveLayer { layer })
        .unwrap();
    let named_second = doc
        .name_snapshot(doc.revision(), "new source".into())
        .unwrap();
    doc.undo().unwrap();
    let committed = doc.snapshot();
    let tx = doc.begin(doc.revision(), "uncommitted".into()).unwrap();
    let preview = doc
        .update(
            tx,
            EditCommand::SetLayer {
                layer: second_id,
                patch: LayerPatch {
                    name: Some("preview only".into()),
                    ..Default::default()
                },
            },
        )
        .unwrap();
    assert_ne!(preview.snapshot.state_id, committed.state_id);
    let capture = doc.capture_project().unwrap();
    assert_eq!(capture.current().state_id, committed.state_id);
    assert_eq!(capture.history().len(), 5);
    assert_eq!(capture.cursor(), 4);
    assert_eq!(
        capture
            .current_page()
            .named()
            .map(|(id, _, _)| id)
            .collect::<Vec<_>>(),
        [named]
    );
    let bytes = serde_json::to_vec(&capture).unwrap();
    let mut records = std::collections::BTreeMap::new();
    for root in capture.roots() {
        assert!(store.open(root.blob()).is_ok());
        for record in root.sources().records() {
            records.entry(record.id()).or_insert_with(|| record.clone());
            for hash in record.blob_roots() {
                assert!(capture.blobs().open(hash).is_ok());
            }
        }
        for hash in root.blob_roots() {
            assert!(capture.blobs().open(*hash).is_ok());
        }
    }
    let registry =
        Arc::new(SourceStore::new(records.into_values().collect(), store.shared()).unwrap());
    let index: ProjectIndex = serde_json::from_slice(&bytes).unwrap();
    let times: Vec<_> = capture
        .history()
        .map(|e| (e.id(), e.committed_at_ms()))
        .collect();
    assert!(times
        .iter()
        .all(|(_, time)| *time > 0 && *time <= MAX_COMMIT_TIME_MS));
    drop(first);
    drop(early);
    drop(preview);
    drop(committed);
    drop(doc);
    assert_eq!(
        store.collect(&[]).unwrap(),
        1,
        "only the excluded transaction preview is collectible"
    );
    for root in capture.roots() {
        assert!(store.open(root.blob()).is_ok());
        for source in root.sources().records() {
            for blob in source.blob_roots() {
                assert!(store.open(blob).is_ok());
            }
        }
    }
    let mut restored = Document::from_project(index, registry).unwrap();
    assert_eq!(restored.snapshot().document, capture.current().document);
    assert_eq!(restored.revision(), capture.current().revision);
    assert_eq!(restored.generation(), capture.generation());
    assert_eq!(restored.project_hash().unwrap(), capture.project_hash());
    assert_eq!(
        serde_json::to_vec(&restored.capture_project().unwrap()).unwrap(),
        bytes
    );
    assert!(!restored.document_dirty());
    assert!(!restored.project_dirty().unwrap());
    assert_eq!(
        restored
            .capture_project()
            .unwrap()
            .history()
            .map(|e| (e.id(), e.committed_at_ms()))
            .collect::<Vec<_>>(),
        times
    );
    restored.undo().unwrap();
    restored.redo().unwrap();
    assert_eq!(restored.snapshot().state_id, capture.current().state_id);
    restored.redo().unwrap();
    assert!(restored
        .capture_project()
        .unwrap()
        .current_page()
        .named()
        .any(|(id, _, _)| id == named_second));
    restored
        .restore_snapshot(restored.revision(), named)
        .unwrap();
    assert_ne!(restored.snapshot().state_id, capture.current().state_id);
    restored.undo().unwrap();
    drop(capture);
    assert_eq!(store.collect(&[]).unwrap(), 0);
    let resources = store.resources();
    drop(restored);
    assert!(store.collect(&[]).unwrap() > 0);
    drop(store);
    assert_eq!(resources.cpu.used(), 0);
}

#[test]
fn committed_capture_excludes_an_unused_staged_source_registry() {
    let (mut doc, store) = document();
    let staged = record(&store, 513, 0.75);
    let staged_id = staged.id();
    let hashes: Vec<_> = staged.blob_roots().collect();
    doc.install_source(staged).unwrap();
    assert!(doc.snapshot().sources.record(staged_id).is_ok());
    let capture = doc.capture_project().unwrap();
    assert!(capture.current().sources.record(staged_id).is_err());
    drop(doc);
    assert!(store.collect(&[]).unwrap() > 0);
    for hash in hashes {
        assert!(store.open(hash).is_err());
    }
    for root in capture.roots() {
        assert!(store.open(root.blob()).is_ok());
    }
}

#[test]
fn project_reconstruction_rejects_tampered_roots_identity_chain_cursor_and_missing_sources() {
    let (mut doc, store) = document();
    let layer = doc.snapshot().state.roots()[0];
    doc.name_snapshot(doc.revision(), "stable".into()).unwrap();
    doc.apply(
        doc.revision(),
        EditCommand::SetLayer {
            layer,
            patch: LayerPatch {
                name: Some("changed".into()),
                ..Default::default()
            },
        },
    )
    .unwrap();
    doc.undo().unwrap();
    let capture = doc.capture_project().unwrap();
    let bytes = serde_json::to_vec(&capture).unwrap();
    let sources = doc.snapshot().sources.clone();
    let state = doc.snapshot().state_id;
    for case in 0..12 {
        let mut index: ProjectIndex = serde_json::from_slice(&bytes).unwrap();
        match case {
            0 => index.cursor = index.history.len() + 1,
            1 => index.cursor = index.history.len(),
            2 => index.history[1].id = index.history[0].id,
            3 => index.current.root.state = StateId(ContentHash([7; 32])),
            4 => index.project_hash = ContentHash([8; 32]),
            5 => index.generation += 1,
            6 => index.history[0].committed_at_ms = MAX_COMMIT_TIME_MS + 1,
            7 => index.current.names.values_mut().next().unwrap().label = "reused identity".into(),
            8 => index.history[1].before.names.clear(),
            9 => index.document = DocumentId::new(),
            10 => {
                index.generation += 1;
                index.revision.0 += 1;
            }
            11 => {
                index.generation -= 2;
                index.revision.0 -= 2;
            }
            _ => unreachable!(),
        }
        assert!(
            Document::from_project(index, sources.clone()).is_err(),
            "tamper case {case}"
        );
        assert_eq!(doc.snapshot().state_id, state);
    }
    // Even a caller that recomputes the index checksum cannot bypass semantic
    // cursor/chain, named-identity, time or state/project hash validation.
    for case in 0..10 {
        let mut index: ProjectIndex = serde_json::from_slice(&bytes).unwrap();
        match case {
            0 => index.cursor = index.history.len(),
            1 => index.history[1].id = index.history[0].id,
            2 => index.current.root.state = StateId(ContentHash([7; 32])),
            3 => index.project_hash = ContentHash([8; 32]),
            4 => index.generation += 1,
            5 => index.history[0].committed_at_ms = MAX_COMMIT_TIME_MS + 1,
            6 => index.current.names.values_mut().next().unwrap().label = "reused identity".into(),
            7 => index.history[1].before.names.clear(),
            8 => {
                index.generation += 1;
                index.revision.0 += 1;
            }
            9 => {
                index.generation -= 2;
                index.revision.0 -= 2;
            }
            _ => unreachable!(),
        }
        index.index_hash = index.computed_index_hash_in(&store.resources()).unwrap();
        assert!(
            Document::from_project(index, sources.clone()).is_err(),
            "rechecksummed tamper {case}"
        );
    }
    let empty = Arc::new(SourceStore::new(vec![], store.shared()).unwrap());
    assert!(matches!(
        Document::from_project(serde_json::from_slice(&bytes).unwrap(), empty),
        Err(CoreError::MissingSource(_))
    ));
    let (mut foreign, _) = document();
    assert!(foreign.acknowledge_saved(&capture).is_err());
}

#[test]
fn reconstruction_rejects_disappeared_authoritative_source_original_profile_and_page() {
    let store =
        MemoryBlobStore::spill(&std::env::temp_dir(), 2 * 1_048_576, 8 * 1_048_576).unwrap();
    let cancel = CancelToken::default();
    let original = store
        .put(
            BlobKind::Original,
            &mut Cursor::new(b"source original"),
            15,
            &cancel,
        )
        .unwrap();
    let mut icc = vec![0u8; 128];
    icc[..4].copy_from_slice(&128u32.to_be_bytes());
    icc[36..40].copy_from_slice(b"acsp");
    let profile = store
        .put(BlobKind::Original, &mut Cursor::new(&icc), 128, &cancel)
        .unwrap();
    let frame = LinearFrame::new(1, 1, vec![0., 0., 0., 1.], &ResourceLimits::default()).unwrap();
    let record = stage_frame(
        &frame,
        Some(original),
        "reconstruction".into(),
        &store,
        &cancel,
    )
    .unwrap();
    let mut provenance = record.typed_provenance().clone();
    provenance.input_profile = Some(profile);
    let record = record.with_provenance(provenance).unwrap();
    let source = record.id();
    let tile = record.tiles()[0].hash;
    let sources = Arc::new(SourceStore::new(vec![record], store.shared()).unwrap());
    let doc = Document::new(
        DocumentState::from_source(source, &sources).unwrap(),
        sources.clone(),
        HistoryLimits::default(),
    )
    .unwrap();
    let capture = doc.capture_project().unwrap();
    let page = capture.current_page().root().blob();
    let index_bytes = serde_json::to_vec(&capture).unwrap();
    store.flush().unwrap();
    let directory = store.directory().unwrap();
    let reopened = MemoryBlobStore::reopen(&directory, 2 * 1_048_576, 8 * 1_048_576).unwrap();
    let disk_sources = Arc::new(
        SourceStore::new(sources.records().cloned().collect(), reopened.shared()).unwrap(),
    );
    for target in [tile, original, profile, page] {
        let name = target
            .0
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        let path = directory.join(name);
        let bytes = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!(matches!(
            Document::from_project(
                serde_json::from_slice(&index_bytes).unwrap(),
                disk_sources.clone()
            ),
            Err(CoreError::StorageFailure(_))
        ));
        assert_eq!(doc.snapshot().state_id, capture.current().state_id);
        std::fs::write(path, bytes).unwrap();
    }
    drop(capture);
    drop(doc);
    drop(disk_sources);
    drop(reopened);
    drop(sources);
    drop(store);
    std::fs::remove_dir_all(directory).unwrap();
}

struct RetainingFailure {
    retained: Arc<std::sync::Mutex<Vec<Arc<LinearTile>>>>,
    mode: u8,
}
impl RenderBackend for RetainingFailure {
    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            generation: 3,
            hardware: false,
            kernels: vec![(KernelKind::Colour, 3)],
            max_tile_bytes: 1_048_576,
        }
    }
    fn execute(
        &self,
        plan: &RenderPlan,
        context: &RenderContext,
    ) -> Result<RenderedTiles, RenderError> {
        let task = &plan.tasks[0];
        let resources = context.sources.blobs().resources();
        let admitted = resources.cpu.used();
        assert!(admitted >= task.peak_bytes);
        assert!(resources.gpu.used() >= task.peak_bytes);
        let tile = if self.mode == 1 {
            context.allocate_output(
                task,
                &vec![1.; task.bounds.width as usize * task.bounds.height as usize * 4],
            )?
        } else {
            context.execute_cpu(task)?
        };
        assert_eq!(
            resources.cpu.used(),
            admitted,
            "allocation consumes admission"
        );
        self.retained.lock().unwrap().push(tile.clone());
        if self.mode == 0 {
            return Err(RenderError::DeviceLost);
        }
        if self.mode == 1 {
            return Err(RenderError::Core(CoreError::NumericFailure));
        }
        if self.mode == 4 {
            context.cancel.cancel();
        }
        Ok(RenderedTiles {
            generation: if self.mode == 2 { 4 } else { 3 },
            tiles: vec![(
                if self.mode == 3 {
                    ContentHash([9; 32])
                } else {
                    task.output
                },
                task.coord,
                tile,
            )],
        })
    }
}
#[test]
fn failed_or_rejected_backend_output_stays_in_session_pool_until_last_owner() {
    for (mode, preference) in [BackendPreference::Auto, BackendPreference::Gpu]
        .into_iter()
        .flat_map(|preference| (0..6).map(move |mode| (mode, preference)))
    {
        let (doc, store) = document();
        let resources = store.resources();
        let baseline = resources.cpu.used();
        let retained = Arc::new(std::sync::Mutex::new(Vec::new()));
        let renderer = Renderer::new(
            RendererConfig {
                threads: 1,
                cpu_resident: 8 * 1_048_576,
                preference,
                ..Default::default()
            },
            store.shared(),
            Some(Arc::new(RetainingFailure {
                retained: retained.clone(),
                mode,
            })),
        )
        .unwrap();
        let result = renderer.submit(request(&doc)).unwrap().wait();
        if ((mode == 0 || mode == 2) && preference == BackendPreference::Auto) || mode == 5 {
            let result = result.unwrap();
            assert_eq!(result.stats.cpu_fallback, mode != 5);
            assert_eq!(result.state, doc.snapshot().state_id);
            let expected = doc
                .snapshot()
                .sources
                .tile(
                    doc.snapshot().state.source(),
                    TileCoord { x: 0, y: 0, mip: 0 },
                    &CancelToken::default(),
                )
                .unwrap();
            assert_eq!(result.pixels.tiles[0].1.hash(), expected.hash());
        } else {
            assert!(result.is_err());
        }
        drop(renderer);
        assert_eq!(retained.lock().unwrap().len(), 1);
        assert_eq!(resources.cpu.used(), baseline + 1_048_576, "mode {mode}");
        let last = retained.lock().unwrap()[0].clone();
        retained.lock().unwrap().clear();
        assert_eq!(resources.cpu.used(), baseline + 1_048_576, "mode {mode}");
        drop(last);
        assert_eq!(resources.cpu.used(), baseline, "mode {mode}");
        assert_eq!(resources.gpu.used(), 0, "mode {mode}");
    }
}

struct AdmissionProbe(std::sync::atomic::AtomicUsize);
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
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Err(RenderError::OutOfMemory)
    }
}
#[test]
fn insufficient_renderer_or_session_cpu_peak_rejects_before_backend_dispatch() {
    for session_exhausted in [false, true] {
        let (doc, store) = document();
        let resources = store.resources();
        let baseline = resources.cpu.used();
        let hold = session_exhausted.then(|| {
            resources
                .cpu
                .reserve(64 * 1_048_576 - baseline - 128 * 1024)
                .unwrap()
        });
        let before = resources.cpu.used();
        let backend = Arc::new(AdmissionProbe(std::sync::atomic::AtomicUsize::new(0)));
        let renderer = Renderer::new(
            RendererConfig {
                threads: 1,
                preference: BackendPreference::Gpu,
                cpu_resident: if session_exhausted {
                    8 * 1_048_576
                } else {
                    1024
                },
                ..Default::default()
            },
            store.shared(),
            Some(backend.clone()),
        )
        .unwrap();
        assert!(matches!(
            renderer.submit(request(&doc)).unwrap().wait(),
            Err(RenderError::Core(CoreError::ResourceLimit(
                LimitKind::BufferBytes
            )))
        ));
        assert_eq!(backend.0.load(std::sync::atomic::Ordering::SeqCst), 0);
        drop(renderer);
        assert_eq!(resources.cpu.used(), before);
        assert_eq!(resources.gpu.used(), 0);
        drop(hold);
        assert_eq!(resources.cpu.used(), baseline);
    }
}
fn request(d: &Document) -> RenderRequest {
    RenderRequest {
        snapshot: d.snapshot(),
        preview: None,
        view_epoch: 1,
        roi: RectI {
            x: 0,
            y: 0,
            width: 256,
            height: 3,
        },
        mip: 0,
        purpose: RenderPurpose::Export,
        quality: Quality::Full,
        colour: ColourPipeline::working(),
        cancel: CancelToken::default(),
    }
}
#[test]
fn blob_declarations_are_bound_before_graph_entry() {
    let store = MemoryBlobStore::default();
    let tile = LinearTile::with_channels(1, 1, 1, &[0.5], &ResourceLimits::default()).unwrap();
    let bytes = tile.encode();
    let hash = store
        .put(
            BlobKind::LinearPixels,
            &mut Cursor::new(&bytes),
            bytes.len() as u64,
            &CancelToken::default(),
        )
        .unwrap();
    let forged = SourceRecord::new(
        None,
        1,
        1,
        4,
        vec![TileEntry {
            coord: TileCoord { x: 0, y: 0, mip: 0 },
            hash,
            width: 1,
            height: 1,
            channels: 4,
            byte_length: 32,
        }],
        "forged".into(),
    )
    .unwrap();
    assert!(matches!(
        SourceStore::new(vec![forged], store.shared()),
        Err(CoreError::StorageFailure(StorageError::Corrupt))
    ));
    assert!(SourceRecord::new(
        None,
        1,
        1,
        1,
        vec![TileEntry {
            coord: TileCoord { x: 0, y: 0, mip: 1 },
            hash,
            width: 1,
            height: 1,
            channels: 1,
            byte_length: 20
        }],
        "invalid mip".into()
    )
    .is_err());
}
#[test]
fn readers_retain_charges_and_persistent_index_reopens_exact_bytes() {
    let store = MemoryBlobStore::spill(&std::env::temp_dir(), 32, 4096).unwrap();
    let bytes = vec![42; 100];
    let hash = store
        .put(
            BlobKind::Original,
            &mut Cursor::new(&bytes),
            100,
            &CancelToken::default(),
        )
        .unwrap();
    let mut reader = store.open(hash).unwrap();
    assert_eq!(store.collect(&[]).unwrap(), 0);
    assert_eq!(store.spill_bytes(), 100);
    let mut observed = Vec::new();
    reader.read_to_end(&mut observed).unwrap();
    assert_eq!(observed, bytes);
    let directory = store.directory().unwrap();
    let reopened = MemoryBlobStore::reopen(&directory, 32, 4096).unwrap();
    let mut observed = Vec::new();
    reopened
        .open(hash)
        .unwrap()
        .read_to_end(&mut observed)
        .unwrap();
    assert_eq!(observed, bytes);
    drop(reader);
    assert_eq!(store.collect(&[]).unwrap(), 1);
    assert_eq!(store.spill_bytes(), 0);
    drop(reopened);
    drop(store);
    std::fs::remove_dir_all(directory).unwrap();
}
#[test]
fn forged_snapshot_cache_geometry_and_successful_wait() {
    let (mut doc, _) = document();
    let renderer = Renderer::cpu(ResourceLimits::default());
    let req = request(&doc);
    let cancel = req.cancel.clone();
    let first = renderer.submit(req).unwrap().wait().unwrap();
    assert_eq!(cancel.check(), Ok(()));
    let tile = Arc::downgrade(&first.pixels.tiles[0].1);
    drop(first);
    assert!(
        tile.upgrade().is_some(),
        "LRU retains a charged output after the result drops"
    );
    let mut forged = request(&doc);
    forged.snapshot.revision = Revision(99);
    assert!(matches!(
        renderer.submit(forged),
        Err(CoreError::StalePreimage)
    ));
    doc.apply(
        doc.revision(),
        EditCommand::SetCanvas {
            geometry: CanvasEdit::Crop {
                canvas: CanvasSpec::new(512, 3).unwrap(),
            },
        },
    )
    .unwrap();
    let mut crop_request = request(&doc);
    crop_request.roi.width = 512;
    let cropped = renderer.submit(crop_request).unwrap().wait().unwrap();
    assert_eq!(cropped.pixels.tiles.len(), 2);
    let original = doc
        .snapshot()
        .sources
        .assemble(
            doc.snapshot().state.source(),
            &ResourceLimits::default(),
            &CancelToken::default(),
        )
        .unwrap();
    for (coord, tile) in cropped.pixels.tiles {
        for y in 0..tile.height() {
            for x in 0..tile.width() {
                let at = ((y * 513 + coord.x * 256 + x) * 4) as usize;
                assert_eq!(tile.sample(x, y), &original.pixels()[at..at + 4]);
            }
        }
    }
}
#[test]
fn arbitrary_merge_and_stale_revision_are_rejected() {
    let (mut doc, store) = document();
    let wrong = record(&store, 513, 0.5);
    let wrong_id = wrong.id();
    doc.install_source(wrong).unwrap();
    let layer = doc.snapshot().state.roots()[0];
    assert!(matches!(
        PreparedMerge::new(&doc.snapshot(), vec![layer], wrong_id),
        Err(CoreError::StalePreimage)
    ));
    let snapshot = doc.snapshot();
    let source = snapshot.state.source();
    let prepared = PreparedMerge::new(&snapshot, vec![layer], source).unwrap();
    doc.apply(
        doc.revision(),
        EditCommand::SetMetadata {
            patch: Metadata::default(),
        },
    )
    .unwrap();
    let before = doc.project_hash().unwrap();
    assert_eq!(
        doc.apply(
            doc.revision(),
            EditCommand::Merge {
                layers: vec![layer],
                rendered: prepared
            }
        )
        .unwrap_err(),
        CoreError::StalePreimage
    );
    assert_eq!(doc.project_hash().unwrap(), before);
}
#[test]
fn source_mips_cross_seams_and_preserve_premultiplied_areas() {
    let (doc, _) = document();
    let s = doc.snapshot();
    let source = s.state.source();
    let full = s
        .sources
        .assemble(source, &ResourceLimits::default(), &CancelToken::default())
        .unwrap();
    let mip = s
        .sources
        .tile(
            source,
            TileCoord { x: 0, y: 0, mip: 2 },
            &CancelToken::default(),
        )
        .unwrap();
    assert_eq!(mip.width(), 129);
    for x in [0, 63, 64, 127, 128] {
        let mut sums = [0f64; 4];
        let mut area = 0.;
        for y in 0..3 {
            for px in x * 4..((x + 1) * 4).min(513) {
                let at = ((y * 513 + px) * 4) as usize;
                let p = &full.pixels()[at..at + 4];
                for k in 0..3 {
                    sums[k] += p[k] as f64 * p[3] as f64;
                }
                sums[3] += p[3] as f64;
                area += 1.;
            }
        }
        let p = mip.sample(x, 0);
        assert!((p[3] as f64 - sums[3] / area).abs() < 1e-6);
        if sums[3] > 0. {
            for k in 0..3 {
                assert!((p[k] as f64 - sums[k] / sums[3]).abs() < 1e-6);
            }
        } else {
            assert_eq!(&p[..3], &[0.; 3]);
        }
    }
}
struct ExecutableBackend;
impl RenderBackend for ExecutableBackend {
    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            generation: 4,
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
        assert_eq!(plan.tasks.len(), 1);
        let task = &plan.tasks[0];
        assert_eq!(task.inputs.len(), 1);
        assert_eq!(task.inputs[0].blob, task.inputs[0].key);
        Ok(RenderedTiles {
            generation: 4,
            tiles: vec![(task.output, task.coord, ctx.execute_cpu(task)?)],
        })
    }
}
#[test]
fn backend_executes_public_typed_parameters_and_preflight_refuses_dispatch() {
    let (doc, store) = document();
    let renderer = Renderer::new(
        RendererConfig {
            threads: 1,
            ..Default::default()
        },
        store.shared(),
        Some(Arc::new(ExecutableBackend)),
    )
    .unwrap();
    let actual = renderer.submit(request(&doc)).unwrap().wait().unwrap();
    assert_eq!(actual.stats.backend_generation, Some(4));
    let expected = doc
        .snapshot()
        .sources
        .tile(
            doc.snapshot().state.source(),
            TileCoord { x: 0, y: 0, mip: 0 },
            &CancelToken::default(),
        )
        .unwrap();
    assert_eq!(actual.pixels.tiles[0].1.hash(), expected.hash());
    let renderer = Renderer::new(
        RendererConfig {
            threads: 1,
            cpu_resident: 1024,
            ..Default::default()
        },
        store.shared(),
        Some(Arc::new(ExecutableBackend)),
    )
    .unwrap();
    assert!(matches!(
        renderer.submit(request(&doc)).unwrap().wait(),
        Err(RenderError::Core(CoreError::ResourceLimit(
            LimitKind::BufferBytes
        )))
    ));
}
#[test]
fn canonical_parameter_zero_and_archival_tile_bits_are_distinct() {
    assert_eq!(
        canonical_bytes(&[-0.0f32, 1.0]).unwrap(),
        canonical_bytes(&[0.0f32, 1.0]).unwrap()
    );
    let a = LinearTile::new(1, 1, vec![-0., -2., 3., 0.], &ResourceLimits::default()).unwrap();
    let b = LinearTile::new(1, 1, vec![0., -2., 3., 0.], &ResourceLimits::default()).unwrap();
    assert_ne!(a.hash(), b.hash());
    assert_eq!(
        LinearTile::decode(&a.encode(), &ResourceLimits::default())
            .unwrap()
            .sample(0, 0)[0]
            .to_bits(),
        (-0.0f32).to_bits()
    );
}
#[test]
fn attaching_an_output_charge_covers_preexisting_allocation_aliases() {
    let pool = limits::ResourcePool::new(64).unwrap();
    let frame = LinearFrame::new(1, 1, vec![0., 0., 0., 1.], &ResourceLimits::default()).unwrap();
    let alias = frame.clone();
    let frame = frame.with_reservation(pool.reserve(16).unwrap()).unwrap();
    drop(frame);
    assert_eq!(pool.used(), 16);
    drop(alias);
    assert_eq!(pool.used(), 0);
}
#[test]
fn history_pages_spill_and_failed_publication_keeps_exact_root() {
    let resources = limits::Resources::new(128 * 1024, 8 * 1_048_576, 1024, 1024).unwrap();
    let store =
        MemoryBlobStore::spill_in(&std::env::temp_dir(), 1024, 128 * 1024, resources.clone())
            .unwrap();
    let source = record(&store, 1, 0.25);
    let id = source.id();
    let sources = Arc::new(SourceStore::new(vec![source], store.shared()).unwrap());
    let mut doc = Document::new(
        DocumentState::from_source(id, &sources).unwrap(),
        sources,
        HistoryLimits::default(),
    )
    .unwrap();
    let mut roots = vec![doc.snapshot().state_id];
    for i in 0..8 {
        doc.apply(
            doc.revision(),
            EditCommand::SetMetadata {
                patch: Metadata {
                    fields: [("label".into(), format!("{i}{}", "x".repeat(4096)))].into(),
                    ..Default::default()
                },
            },
        )
        .unwrap();
        roots.push(doc.snapshot().state_id);
    }
    assert!(store.spill_bytes() > 32000);
    for expected in roots[..roots.len() - 1].iter().rev() {
        doc.undo().unwrap();
        assert_eq!(doc.snapshot().state_id, *expected);
    }
    for expected in &roots[1..] {
        doc.redo().unwrap();
        assert_eq!(doc.snapshot().state_id, *expected);
    }
    let before = doc.project_hash().unwrap();
    assert!(doc
        .apply(
            doc.revision(),
            EditCommand::SetMetadata {
                patch: Metadata {
                    fields: [("too large".into(), "x".repeat(200000))].into(),
                    ..Default::default()
                }
            }
        )
        .is_err());
    assert_eq!(doc.project_hash().unwrap(), before);
    let directory = store.directory().unwrap();
    drop(doc);
    drop(store);
    assert_eq!(resources.cpu.used(), 0);
    std::fs::remove_dir_all(directory).unwrap();
}
#[test]
fn abandoned_staged_sources_are_collectible_but_retained_snapshots_pin_them() {
    let (mut doc, store) = document();
    let staged = record(&store, 513, 0.5);
    let staged_id = staged.id();
    doc.install_source(staged).unwrap();
    let snapshot = doc.snapshot();
    let next = record(&store, 513, 0.75);
    doc.install_source(next).unwrap();
    assert!(matches!(
        doc.snapshot().sources.record(staged_id),
        Err(CoreError::MissingSource(_))
    ));
    let roots = snapshot.sources.record(staged_id).unwrap().roots();
    assert_eq!(store.collect(&[]).unwrap(), 0);
    drop(snapshot);
    assert!(store.collect(&[]).unwrap() > 0);
    assert!(roots.into_iter().any(|hash| store.open(hash).is_err()));
}
#[test]
fn canvas_edits_preserve_adjustment_identity_and_check_locked_descendants() {
    let (doc, _) = document();
    let snapshot = doc.snapshot();
    let mut raster = snapshot
        .state
        .layer(snapshot.state.roots()[0])
        .unwrap()
        .clone();
    raster.locked = true;
    let mut group = Layer::raster("group".into(), snapshot.state.source());
    group.kind = LayerKind::Group {
        children: vec![raster.id],
    };
    let group_id = group.id;
    let mut adjustment = Layer::raster("adjustment".into(), snapshot.state.source());
    adjustment.kind = LayerKind::Adjustment { ops: vec![] };
    let adjustment_id = adjustment.id;
    let state = DocumentState::new(
        snapshot.state.canvas().clone(),
        vec![group.id, adjustment.id],
        vec![group, raster.clone(), adjustment],
        None,
        ProfileSet::default(),
        Metadata::default(),
        &snapshot.sources,
    )
    .unwrap();
    let mut doc = Document::new(state, snapshot.sources.clone(), HistoryLimits::default()).unwrap();
    let before = doc.project_hash().unwrap();
    assert_eq!(
        doc.apply(doc.revision(), EditCommand::RemoveLayer { layer: group_id })
            .unwrap_err(),
        CoreError::Locked(raster.id)
    );
    assert_eq!(doc.project_hash().unwrap(), before);
    assert!(doc
        .apply(
            doc.revision(),
            EditCommand::SetCanvas {
                geometry: CanvasEdit::Resize {
                    canvas: CanvasSpec::new(256, 2).unwrap()
                }
            }
        )
        .is_err());
    for geometry in [
        CanvasEdit::flip(doc.snapshot().state.canvas(), true).unwrap(),
        CanvasEdit::straighten(doc.snapshot().state.canvas(), 2., true).unwrap(),
        CanvasEdit::Transform {
            canvas: doc.snapshot().state.canvas().clone(),
            transform: Homography::default(),
        },
    ] {
        assert_eq!(
            doc.apply(doc.revision(), EditCommand::SetCanvas { geometry })
                .unwrap_err(),
            CoreError::Locked(raster.id)
        );
        assert_eq!(doc.project_hash().unwrap(), before);
    }
    doc.apply(
        doc.revision(),
        EditCommand::SetLayer {
            layer: raster.id,
            patch: LayerPatch {
                locked: Some(false),
                ..Default::default()
            },
        },
    )
    .unwrap();
    doc.apply(
        doc.revision(),
        EditCommand::SetCanvas {
            geometry: CanvasEdit::Rotate { quarter_turns: 1 },
        },
    )
    .unwrap();
    assert_eq!(
        doc.snapshot().state.layer(adjustment_id).unwrap().transform,
        Homography::default()
    );
    assert_eq!(
        (
            doc.snapshot().state.canvas().width,
            doc.snapshot().state.canvas().height
        ),
        (3, 513)
    );
}
#[test]
fn parallel_stage_frame_preserves_tile_order_and_pixels() {
    let store = MemoryBlobStore::default();
    let limits = ResourceLimits::default();
    let cancel = CancelToken::default();
    let (w, h) = (600u32, 520u32);
    let mut pixels = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            pixels.extend_from_slice(&[
                (x as f32) / (w as f32),
                (y as f32) / (h as f32),
                ((x ^ y) as f32) / 1024.0,
                1.0,
            ]);
        }
    }
    let frame = LinearFrame::new(w, h, pixels.clone(), &limits).unwrap();
    let staged = stage_frame(&frame, None, "parallel-check".into(), &store, &cancel).unwrap();
    let coords: Vec<(u32, u32)> = staged
        .tiles()
        .iter()
        .map(|t| (t.coord.x, t.coord.y))
        .collect();
    assert_eq!(
        coords,
        vec![
            (0, 0),
            (0, 1),
            (0, 2),
            (1, 0),
            (1, 1),
            (1, 2),
            (2, 0),
            (2, 1),
            (2, 2),
        ]
    );
    let id = staged.id();
    let sources = SourceStore::new(vec![staged], store.shared()).unwrap();
    let roundtrip = sources.assemble(id, &limits, &cancel).unwrap();
    assert_eq!(roundtrip.pixels(), pixels.as_slice());
}
#[test]
fn renderer_clear_backend_cache_invokes_backend_hook() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct ClearCountingBackend(Arc<AtomicUsize>);
    impl RenderBackend for ClearCountingBackend {
        fn capabilities(&self) -> BackendCapabilities {
            BackendCapabilities {
                generation: 1,
                hardware: false,
                kernels: vec![],
                max_tile_bytes: 1_048_576,
            }
        }
        fn execute(
            &self,
            _plan: &RenderPlan,
            _ctx: &RenderContext,
        ) -> Result<RenderedTiles, RenderError> {
            Err(RenderError::BackendUnavailable)
        }
        fn clear_cache(&self) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }
    let clears = Arc::new(AtomicUsize::new(0));
    let store = MemoryBlobStore::default();
    let renderer = Renderer::new(
        RendererConfig {
            threads: 1,
            ..Default::default()
        },
        store.shared(),
        Some(Arc::new(ClearCountingBackend(clears.clone()))),
    )
    .unwrap();
    renderer.clear_backend_cache();
    assert_eq!(clears.load(Ordering::Relaxed), 1);
}
