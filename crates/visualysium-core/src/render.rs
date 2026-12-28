use crate::limits::{Reservation, ResourcePool};
use crate::*;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    io::Read,
    sync::{mpsc, Arc, Condvar, Mutex},
    thread,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RectI {
    pub x: i64,
    pub y: i64,
    pub width: u32,
    pub height: u32,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum RenderPurpose {
    Interactive,
    Export,
    Merge,
}
#[derive(Debug, Clone, Copy, Serialize)]
pub enum Quality {
    Full,
    Approximate,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendPreference {
    Auto,
    Cpu,
    Gpu,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum KernelKind {
    Colour,
    Lut,
    Resample,
    MaskBlend,
    Convolve,
    Histogram,
}
#[derive(Debug, Clone)]
pub struct BackendCapabilities {
    pub generation: u64,
    pub hardware: bool,
    pub kernels: Vec<(KernelKind, u16)>,
    pub max_tile_bytes: usize,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenderError {
    Core(CoreError),
    BackendUnavailable,
    DeviceLost,
    UnsupportedKernel(KernelKind),
    OutOfMemory,
}
impl From<CoreError> for RenderError {
    fn from(e: CoreError) -> Self {
        Self::Core(e)
    }
}
pub struct RenderedDisplay {
    pub generation: u64,
    pub width: u32,
    pub height: u32,
    pub bytes: Vec<u8>,
}

/// Whole-plan execution context passed to GPU backends that keep intermediate
/// tiles resident in VRAM across an entire `RenderPlan`.
pub struct PlanContext<'a> {
    pub sources: &'a Arc<SourceStore>,
    pub cancel: &'a CancelToken,
    pub roi: RectI,
    pub mip: u8,
    pool: &'a ResourcePool,
    scratch: &'a ResourcePool,
    limits: ResourceLimits,
}

impl<'a> PlanContext<'a> {
    fn new(shared: &'a Shared, request: &'a RenderRequest) -> Self {
        Self {
            sources: &request.snapshot.sources,
            cancel: &request.cancel,
            roi: request.roi,
            mip: request.mip,
            pool: &shared.pool,
            scratch: &shared.resources.scratch,
            limits: shared
                .config
                .limits
                .clone()
                .with_resources(shared.resources.clone()),
        }
    }

    pub fn load_source_tile(&self, input: &InputBinding) -> Result<Arc<LinearTile>, CoreError> {
        self.cancel.check()?;
        load_source_from(self.sources, self.pool, self.scratch, &self.limits, input)
    }

    pub fn allocate_tile_from_padded(
        &self,
        task: &TileTask,
        padded: &[f32],
    ) -> Result<Arc<LinearTile>, CoreError> {
        self.cancel.check()?;
        if ![1, 4].contains(&task.output_channels)
            || task.output_bytes != 256 * 256 * usize::from(task.output_channels) * 4
            || padded.len() != 256 * 256 * usize::from(task.output_channels)
        {
            return Err(CoreError::InvalidParameter(
                "backend padded tile allocation",
            ));
        }
        let w = task.bounds.width as usize;
        let h = task.bounds.height as usize;
        let ch = usize::from(task.output_channels);
        let mut valid = Vec::with_capacity(w * h * ch);
        let stride = 256 * ch;
        for y in 0..h {
            valid.extend_from_slice(&padded[y * stride..y * stride + w * ch]);
        }
        let charge = self.pool.reserve(task.output_bytes)?;
        let tile = LinearTile::with_channels(
            task.bounds.width,
            task.bounds.height,
            task.output_channels,
            &valid,
            &self.limits,
        )?
        .reserved(charge)?;
        Ok(Arc::new(tile))
    }
}

pub trait RenderBackend: Send + Sync {
    fn capabilities(&self) -> BackendCapabilities;
    fn execute(&self, plan: &RenderPlan, ctx: &RenderContext)
        -> Result<RenderedTiles, RenderError>;
    /// Optional whole-plan execution path keeping source & intermediate tiles in VRAM.
    fn execute_plan(
        &self,
        _plan: &RenderPlan,
        _ctx: &PlanContext<'_>,
    ) -> Option<Result<RenderedTiles, RenderError>> {
        None
    }
    /// Optional whole-plan interactive viewport path: runs the entire DAG in VRAM
    /// and packs the final ROI directly into premultiplied sRGB RGBA8 bytes.
    fn execute_plan_display(
        &self,
        _plan: &RenderPlan,
        _ctx: &PlanContext<'_>,
    ) -> Option<Result<RenderedDisplay, RenderError>> {
        None
    }
    /// Release cached tile allocations retained across documents.
    fn clear_cache(&self) {}
}
#[derive(Clone)]
pub struct RenderRequest {
    pub snapshot: DocumentSnapshot,
    pub preview: Option<PreviewId>,
    pub view_epoch: u64,
    pub roi: RectI,
    pub mip: u8,
    pub purpose: RenderPurpose,
    pub quality: Quality,
    pub colour: Arc<ColourPipeline>,
    pub cancel: CancelToken,
}
#[derive(Debug, Clone, Serialize)]
pub struct InputBinding {
    pub key: ContentHash,
    pub source: SourceId,
    pub blob: ContentHash,
    pub coord: TileCoord,
    pub halo: u32,
    pub bounds: RectI,
    pub channels: u8,
}
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct StageDomain {
    pub extent: RectI,
    pub to_document: Homography,
}
#[derive(Debug, Clone, Serialize)]
pub struct PlanLayer {
    pub source_extent: RectI,
    pub local_to_document: Homography,
    pub source: SourceId,
    pub edits: TileOverlay,
    pub operations: Vec<Operation>,
    pub opacity: f32,
}
#[derive(Debug, Clone, Serialize)]
pub struct TileParameters {
    pub canvas: CanvasSpec,
    pub layers: Vec<PlanLayer>,
    pub quality: Quality,
}
#[derive(Debug, Clone, Serialize)]
pub enum TileStage {
    Transform {
        forward: Homography,
        sampling: crate::ops::Sampling,
    },
    Source,
    Operation(crate::ops::OperationKind),
    /// Vector parameters have one immutable charged owner across all tiles.
    SharedOperation(Arc<SharedOperation>),
    MaskSource,
    MaskSample {
        forward: Homography,
    },
    Coverage {
        opacity: f32,
    },
    Composite {
        blend: BlendMode,
    },
    ClipColour {
        blend: BlendMode,
    },
    AdjustmentFinish {
        coverage_opacity: f32,
    },
    ClipAdjustmentFinish {
        coverage_opacity: f32,
    },
    Mip,
    Transparent,
}
/// Curves/LUT parameters retained by a plan or a backend task clone.
/// Serialization binds the same typed operation data, excluding its charge.
#[derive(Debug)]
pub struct SharedOperation {
    kind: crate::ops::OperationKind,
    _reservation: Reservation,
}
impl SharedOperation {
    pub fn kind(&self) -> &crate::ops::OperationKind {
        &self.kind
    }
}
impl Serialize for SharedOperation {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.kind.serialize(serializer)
    }
}
#[derive(Debug, Clone, Serialize)]
pub struct TileDependency {
    pub domain: StageDomain,
    pub key: ContentHash,
    pub coord: TileCoord,
    pub bounds: RectI,
    pub channels: u8,
    /// Input coordinates are in the child's mip space. Image edges are clamped.
    pub halo: u32,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum InputRole {
    Prefix,
    Backdrop,
    Source,
    Intrinsic,
    Adjusted,
    Mask,
}
#[derive(Debug, Clone, Copy, Serialize)]
pub struct DependencySpan {
    pub role: InputRole,
    pub first: usize,
    pub count: usize,
}
#[derive(Debug, Clone, Copy, Serialize)]
pub struct TileStrip {
    pub first_row: u32,
    pub rows: u32,
    pub peak_bytes: usize,
}
#[derive(Debug, Clone, Serialize)]
pub struct TileTask {
    pub domain: StageDomain,
    pub scratch_bytes: usize,
    pub gpu_peak_bytes: usize,
    pub id: u64,
    pub kernel: KernelKind,
    pub version: u16,
    pub inputs: Vec<InputBinding>,
    pub output: ContentHash,
    pub coord: TileCoord,
    pub bounds: RectI,
    pub peak_bytes: usize,
    pub output_bytes: usize,
    pub output_channels: u8,
    pub parameters: TileParameters,
    pub stage: TileStage,
    pub dependencies: Vec<TileDependency>,
    pub dependency_spans: Vec<DependencySpan>,
    pub strips: Vec<TileStrip>,
}
pub struct RenderPlan {
    pub tasks: Vec<TileTask>,
    pub outputs: Vec<(ContentHash, TileCoord)>,
    request: RenderRequest,
    _reservation: Arc<Vec<Reservation>>,
}
pub struct RenderContext {
    pub sources: Arc<SourceStore>,
    pub cancel: CancelToken,
    pool: ResourcePool,
    scratch: ResourcePool,
    limits: ResourceLimits,
    inputs: BTreeMap<ContentHash, Arc<LinearTile>>,
    contract: ContentHash,
    bindings: BTreeMap<ContentHash, TileDependency>,
    _input_metadata: Reservation,
}
impl Drop for RenderContext {
    fn drop(&mut self) {
        self.pool.release_admission();
        self.scratch.release_admission();
    }
}
impl RenderContext {
    fn for_task(
        shared: &Shared,
        request: &RenderRequest,
        task: &TileTask,
        inputs: &BTreeMap<ContentHash, Arc<LinearTile>>,
    ) -> Result<Self, CoreError> {
        validate_task(task)?;
        let input_metadata = shared.pool.reserve(
            inputs
                .len()
                .checked_mul(512)
                .ok_or(CoreError::SizeOverflow)?
                + 4096,
        )?;
        let contract = task_contract(task)?;
        let pool = ResourcePool::admitted_by(task.peak_bytes, shared.pool.clone())?;
        let scratch = match ResourcePool::admitted_by(
            task_scratch_bytes(task).max(1),
            shared.resources.scratch.clone(),
        ) {
            Ok(scratch) => scratch,
            Err(error) => {
                pool.release_admission();
                return Err(error);
            }
        };
        Ok(Self {
            sources: request.snapshot.sources.clone(),
            cancel: request.cancel.clone(),
            pool,
            scratch,
            limits: shared
                .config
                .limits
                .clone()
                .with_resources(shared.resources.clone()),
            inputs: inputs.clone(),
            contract,
            bindings: task
                .dependencies
                .iter()
                .map(|d| (d.key, d.clone()))
                .collect(),
            _input_metadata: input_metadata,
        })
    }
    fn check_contract(&self, task: &TileTask) -> Result<(), CoreError> {
        if task_contract(task)? != self.contract {
            return Err(CoreError::InvalidParameter("task contract changed"));
        }
        Ok(())
    }
    fn load_source(&self, input: &InputBinding) -> Result<Arc<LinearTile>, CoreError> {
        load_source_from(
            &self.sources,
            &self.pool,
            &self.scratch,
            &self.limits,
            input,
        )
    }
    /// Construct a backend output under the session charge before allocation.
    /// A backend retaining this tile on failure also retains that charge.
    pub fn allocate_output(
        &self,
        task: &TileTask,
        valid: &[f32],
    ) -> Result<Arc<LinearTile>, CoreError> {
        self.cancel.check()?;
        self.check_contract(task)?;
        if ![1, 4].contains(&task.output_channels)
            || task.output_bytes != 256 * 256 * usize::from(task.output_channels) * 4
        {
            return Err(CoreError::InvalidParameter("backend output allocation"));
        }
        let charge = self.pool.reserve(task.output_bytes)?;
        let tile = LinearTile::with_channels(
            task.bounds.width,
            task.bounds.height,
            task.output_channels,
            valid,
            &self.limits,
        )?
        .reserved(charge)?;
        Ok(Arc::new(tile))
    }
    pub fn input(&self, dependency: &TileDependency) -> Result<&LinearTile, CoreError> {
        let expected = self
            .bindings
            .get(&dependency.key)
            .ok_or(CoreError::InvalidParameter("unbound dependency"))?;
        if expected.domain != dependency.domain
            || expected.bounds != dependency.bounds
            || expected.coord != dependency.coord
            || expected.channels != dependency.channels
            || expected.halo != dependency.halo
        {
            return Err(CoreError::InvalidParameter("input binding changed"));
        }
        let tile = self
            .inputs
            .get(&dependency.key)
            .ok_or(CoreError::InvalidParameter("missing task dependency"))?;
        if tile.width() != dependency.bounds.width
            || tile.height() != dependency.bounds.height
            || tile.channels() != dependency.channels
        {
            return Err(CoreError::InvalidParameter("dependency format/bounds"));
        }
        Ok(tile)
    }
    /// Backends use this sink to bind a computed allocation to the declared output.
    pub fn publish(
        &self,
        task: &TileTask,
        tile: Arc<LinearTile>,
    ) -> Result<(ContentHash, TileCoord, Arc<LinearTile>), CoreError> {
        self.cancel.check()?;
        self.check_contract(task)?;
        if tile.width() != task.bounds.width
            || tile.height() != task.bounds.height
            || tile.channels() != task.output_channels
            || task.output_bytes != tile.padded_samples().len() * 4
        {
            return Err(CoreError::InvalidParameter("backend tile bounds"));
        }
        tile.admit_in(&self.pool)?;
        Ok((task.output, task.coord, tile))
    }
    /// Execute the same typed task contract used by an external backend.
    pub fn execute_cpu(&self, task: &TileTask) -> Result<Arc<LinearTile>, CoreError> {
        self.check_contract(task)?;
        execute_stage(self, task)
    }
}
pub struct RenderedTiles {
    pub generation: u64,
    pub tiles: Vec<(ContentHash, TileCoord, Arc<LinearTile>)>,
}
pub struct RenderResult {
    pub document: DocumentId,
    pub revision: Revision,
    pub preview: Option<PreviewId>,
    pub view_epoch: u64,
    pub state: StateId,
    pub roi: RectI,
    pub mip: u8,
    pub quality: Quality,
    pub colour: ContentHash,
    pub pixels: TileSet,
    pub stats: RenderStats,
}
pub struct TileSet {
    pub tiles: Vec<(TileCoord, Arc<LinearTile>)>,
    _snapshot: DocumentSnapshot,
}
pub struct RenderStats {
    pub tiles: usize,
    pub resident_peak: usize,
    pub backend_generation: Option<u64>,
    pub cpu_fallback: bool,
}
pub struct RenderJob {
    id: uuid::Uuid,
    shared: std::sync::Weak<Shared>,
    completed: bool,
    cancel: CancelToken,
    completion: mpsc::Receiver<Result<RenderResult, RenderError>>,
}
impl RenderJob {
    pub fn cancel(&self) {
        self.cancel.cancel();
        if let Some(shared) = self.shared.upgrade() {
            if let Ok(mut q) = shared.queue.lock() {
                let Queue {
                    visible, exports, ..
                } = &mut *q;
                for queue in [visible, exports] {
                    if let Some(index) = queue.iter().position(|w| w.id == self.id) {
                        if let Some(work) = queue.remove(index) {
                            let _ = work.completion.send(Err(CoreError::Cancelled.into()));
                        }
                    }
                }
            }
            shared.ready.notify_all();
        }
    }
    pub fn wait(mut self) -> Result<RenderResult, RenderError> {
        let result = self
            .completion
            .recv()
            .map_err(|_| RenderError::BackendUnavailable)?;
        self.completed = true;
        result
    }
}
impl Drop for RenderJob {
    fn drop(&mut self) {
        if !self.completed {
            self.cancel();
        }
    }
}
#[derive(Clone)]
pub struct RendererConfig {
    pub limits: ResourceLimits,
    pub preference: BackendPreference,
    pub threads: usize,
    pub export_jobs: usize,
    pub decode_jobs: usize,
    pub cpu_resident: usize,
    pub gpu_bytes: usize,
    pub scratch_bytes: usize,
    pub ui_bytes: usize,
    pub spill_bytes: usize,
}
impl Default for RendererConfig {
    fn default() -> Self {
        Self {
            limits: ResourceLimits::default(),
            preference: BackendPreference::Auto,
            threads: thread::available_parallelism().map_or(1, |n| n.get().min(8)),
            export_jobs: 2,
            decode_jobs: 2,
            cpu_resident: 2 * 1024 * 1024 * 1024,
            gpu_bytes: 512 * 1024 * 1024,
            scratch_bytes: 512 * 1024 * 1024,
            ui_bytes: 256 * 1024 * 1024,
            spill_bytes: 20 * 1024 * 1024 * 1024,
        }
    }
}
struct Work {
    id: uuid::Uuid,
    request: RenderRequest,
    completion: mpsc::SyncSender<Result<RenderResult, RenderError>>,
}
struct Queue {
    active_tokens: BTreeMap<uuid::Uuid, CancelToken>,
    visible: VecDeque<Work>,
    exports: VecDeque<Work>,
    active: BTreeSet<DocumentId>,
    active_exports: usize,
    shutdown: bool,
}
struct Shared {
    queue: Mutex<Queue>,
    ready: Condvar,
    pool: ResourcePool,
    resources: crate::limits::Resources,
    config: RendererConfig,
    backend: Option<Arc<dyn RenderBackend>>,
    cache: Mutex<VecDeque<(ContentHash, Arc<LinearTile>)>>,
}
pub struct Renderer {
    shared: Arc<Shared>,
    workers: Vec<thread::JoinHandle<()>>,
}
impl Drop for Renderer {
    fn drop(&mut self) {
        if let Ok(mut q) = self.shared.queue.lock() {
            q.shutdown = true;
            for token in q.active_tokens.values() {
                token.cancel();
            }
            let Queue {
                visible, exports, ..
            } = &mut *q;
            for w in visible.drain(..).chain(exports.drain(..)) {
                w.request.cancel.cancel();
                let _ = w.completion.send(Err(CoreError::Cancelled.into()));
            }
        }
        self.shared.ready.notify_all();
        for h in self.workers.drain(..) {
            let _ = h.join();
        }
    }
}
impl Renderer {
    pub fn cpu(limits: ResourceLimits) -> Self {
        let storage = MemoryBlobStore::with_resources(
            limits.resources().clone(),
            2 * 1024 * 1024 * 1024,
            0,
            None,
        )
        .expect("CPU storage");
        Self::new(
            RendererConfig {
                limits: limits.clone(),
                preference: BackendPreference::Cpu,
                ..RendererConfig::default()
            },
            Arc::new(storage),
            None,
        )
        .expect("CPU renderer")
    }
    pub fn new(
        config: RendererConfig,
        storage: Arc<dyn BlobStore>,
        backend: Option<Arc<dyn RenderBackend>>,
    ) -> Result<Self, CoreError> {
        if config.threads == 0
            || config.threads > 8
            || config.export_jobs == 0
            || config.export_jobs > 2
            || config.decode_jobs == 0
            || config.decode_jobs > 2
        {
            return Err(CoreError::InvalidParameter("scheduler concurrency"));
        }
        let base = storage.resources();
        base.decode.configure(config.decode_jobs)?;
        let pool = ResourcePool::bounded_by(config.cpu_resident, base.cpu)?;
        let resources = crate::limits::Resources {
            cpu: pool.clone(),
            scratch: ResourcePool::bounded_by(config.scratch_bytes, base.scratch)?,
            gpu: ResourcePool::bounded_by(config.gpu_bytes, base.gpu)?,
            ui: ResourcePool::bounded_by(config.ui_bytes, base.ui)?,
            decode: base.decode,
        };
        let shared = Arc::new(Shared {
            cache: Mutex::new(VecDeque::new()),
            queue: Mutex::new(Queue {
                active_tokens: BTreeMap::new(),
                visible: VecDeque::new(),
                exports: VecDeque::new(),
                active: BTreeSet::new(),
                active_exports: 0,
                shutdown: false,
            }),
            ready: Condvar::new(),
            pool,
            resources,
            config,
            backend,
        });
        let mut workers = vec![];
        for _ in 0..shared.config.threads {
            let s = shared.clone();
            workers.push(thread::spawn(move || loop {
                let work = {
                    let mut q = s.queue.lock().expect("queue");
                    loop {
                        if q.shutdown {
                            return;
                        }
                        if let Some(i) = q
                            .visible
                            .iter()
                            .position(|w| !q.active.contains(&w.request.snapshot.document))
                        {
                            let w = q.visible.remove(i).expect("queued");
                            q.active.insert(w.request.snapshot.document);
                            q.active_tokens.insert(w.id, w.request.cancel.clone());
                            break w;
                        }
                        if q.active_exports < s.config.export_jobs {
                            if let Some(w) = q.exports.pop_front() {
                                q.active_exports += 1;
                                q.active_tokens.insert(w.id, w.request.cancel.clone());
                                break w;
                            }
                        }
                        q = s.ready.wait(q).expect("queue");
                    }
                };
                let document = work.request.snapshot.document;
                let job = work.id;
                let interactive = work.request.purpose == RenderPurpose::Interactive;
                let result = execute(&s, work.request);
                let mut q = s.queue.lock().expect("queue");
                q.active_tokens.remove(&job);
                if interactive {
                    q.active.remove(&document);
                } else {
                    q.active_exports -= 1;
                }
                drop(q);
                let _ = work.completion.send(result);
                s.ready.notify_all();
            }));
        }
        Ok(Self { shared, workers })
    }
    pub fn is_hardware_gpu_active(&self) -> bool {
        self.shared.config.preference != BackendPreference::Cpu
            && self
                .shared
                .backend
                .as_ref()
                .is_some_and(|b| b.capabilities().hardware)
    }
    pub fn clear_backend_cache(&self) {
        if let Some(backend) = self.shared.backend.as_ref() {
            backend.clear_cache();
        }
    }
    /// Interactive GPU fast path: runs the entire render DAG in VRAM and packs
    /// the requested ROI directly into premultiplied sRGB RGBA8 bytes.
    /// Returns `Ok(None)` when CPU rendering or fallback should handle the request.
    pub fn render_display(
        &self,
        request: RenderRequest,
    ) -> Result<Option<RenderedDisplay>, RenderError> {
        if self.shared.config.preference == BackendPreference::Cpu {
            return Ok(None);
        }
        let Some(backend) = self.shared.backend.as_ref() else {
            return Ok(None);
        };
        validate_request(&request)?;
        request.cancel.check()?;
        let plan = dependency_plan(request)?;
        let _execution_metadata = self.shared.pool.reserve(
            plan.tasks
                .len()
                .checked_mul(1024)
                .ok_or(CoreError::SizeOverflow)?
                + 4096,
        )?;
        preflight(&self.shared, &plan, 4)?;
        let ctx = PlanContext::new(&self.shared, &plan.request);
        match backend.execute_plan_display(&plan, &ctx) {
            Some(Ok(display)) => Ok(Some(display)),
            Some(Err(err))
                if self.shared.config.preference == BackendPreference::Auto
                    && matches!(
                        err,
                        RenderError::DeviceLost
                            | RenderError::OutOfMemory
                            | RenderError::UnsupportedKernel(_)
                    ) =>
            {
                Ok(None)
            }
            Some(Err(err)) => Err(err),
            None => Ok(None),
        }
    }
    pub fn submit(&self, request: RenderRequest) -> Result<RenderJob, CoreError> {
        validate_request(&request)?;
        request.cancel.check()?;
        let (tx, rx) = mpsc::sync_channel(1);
        let cancel = request.cancel.clone();
        let id = uuid::Uuid::new_v4();
        let mut q = self
            .shared
            .queue
            .lock()
            .map_err(|_| CoreError::InvalidParameter("queue"))?;
        let queue = if request.purpose == RenderPurpose::Interactive {
            &mut q.visible
        } else {
            &mut q.exports
        };
        if queue.len() >= 2 {
            return Err(CoreError::ResourceLimit(LimitKind::Queue));
        }
        queue.push_back(Work {
            id,
            request,
            completion: tx,
        });
        drop(q);
        self.shared.ready.notify_all();
        Ok(RenderJob {
            id,
            shared: Arc::downgrade(&self.shared),
            completed: false,
            cancel,
            completion: rx,
        })
    }
    /// Checked full-frame boundary assembled from the same CPU tile evaluator.
    pub fn render(
        &self,
        snapshot: &DocumentSnapshot,
        cancel: &CancelToken,
    ) -> Result<Arc<LinearFrame>, CoreError> {
        snapshot.validate()?;
        let c = snapshot.state.canvas();
        let bytes = self
            .shared
            .config
            .limits
            .image_bytes(c.width, c.height, 4, 4)?;
        let reservation = self.shared.pool.reserve(bytes)?;
        let mut pixels = vec![0.; bytes / 4];
        for y in 0..c.height.div_ceil(256) {
            for x in 0..c.width.div_ceil(256) {
                cancel.check()?;
                let result = execute(
                    &self.shared,
                    RenderRequest {
                        snapshot: snapshot.clone(),
                        preview: None,
                        view_epoch: 0,
                        roi: RectI {
                            x: i64::from(x * 256),
                            y: i64::from(y * 256),
                            width: (c.width - x * 256).min(256),
                            height: (c.height - y * 256).min(256),
                        },
                        mip: 0,
                        purpose: RenderPurpose::Export,
                        quality: Quality::Full,
                        colour: ColourPipeline::working(),
                        cancel: cancel.clone(),
                    },
                )
                .map_err(|error| match error {
                    RenderError::Core(core) => core,
                    _ => CoreError::UnsupportedConfiguration("full-frame backend failure"),
                })?;
                let tile = &result.pixels.tiles[0].1;
                for row in 0..tile.height() {
                    for col in 0..tile.width() {
                        let at = (((y * 256 + row) * c.width + x * 256 + col) * 4) as usize;
                        pixels[at..at + 4].copy_from_slice(tile.sample(col, row));
                    }
                }
            }
        }
        Ok(Arc::new(
            LinearFrame::new(c.width, c.height, pixels, &self.shared.config.limits)?
                .reserved(reservation)?,
        ))
    }
    pub fn resident_peak(&self) -> usize {
        self.shared.pool.peak()
    }
    pub fn resources(&self) -> crate::limits::Resources {
        self.shared.resources.clone()
    }
}
fn validate_request(r: &RenderRequest) -> Result<crate::model::PlaneBounds, CoreError> {
    let c = r.snapshot.state.canvas();
    if r.mip > 17
        || r.roi.width == 0
        || r.roi.height == 0
        || r.roi.x < 0
        || r.roi.y < 0
        || r.roi
            .x
            .checked_add(r.roi.width as i64)
            .is_none_or(|x| x > c.width as i64)
        || r.roi
            .y
            .checked_add(r.roi.height as i64)
            .is_none_or(|y| y > c.height as i64)
    {
        return Err(CoreError::InvalidParameter("render ROI"));
    }
    r.snapshot.validate_with_bounds()
}
pub fn dependency_plan(request: RenderRequest) -> Result<RenderPlan, CoreError> {
    let bounds = validate_request(&request)?;
    let d = 1u32 << request.mip;
    let start_x = request.roi.x as u32 / d / 256;
    let start_y = request.roi.y as u32 / d / 256;
    let end_x = (request.roi.x as u32 + request.roi.width)
        .div_ceil(d)
        .div_ceil(256);
    let end_y = (request.roi.y as u32 + request.roi.height)
        .div_ceil(d)
        .div_ceil(256);
    let count = (end_x - start_x) as usize * (end_y - start_y) as usize;
    let metadata = request.snapshot.sources.blobs().resources().cpu.reserve(
        count
            .checked_mul(128)
            .and_then(|n| n.checked_add(request.snapshot.state.roots().len() * 512 + 4096))
            .ok_or(CoreError::SizeOverflow)?,
    )?;
    let mut builder = DagBuilder::new(&request, metadata, None, Some(bounds), None)?;
    let mut outputs = Vec::with_capacity(count);
    for y in start_y..end_y {
        for x in start_x..end_x {
            let coord = TileCoord {
                x,
                y,
                mip: request.mip,
            };
            outputs.push((builder.tile(coord)?, coord));
        }
    }
    let tasks = builder.tasks;
    let reservations = builder.reservations;
    Ok(RenderPlan {
        tasks,
        outputs,
        request,
        _reservation: Arc::new(reservations),
    })
}
// Fixed C6 stages form a borrowed, charged index; pixels are demand planned.
struct StageNode<'a> {
    domain: StageDomain,
    stage: TileStage,
    parents: Vec<(InputRole, usize)>,
    source: Option<(SourceId, Option<&'a TileOverlay>)>,
}
#[derive(Clone, Copy)]
pub(crate) struct BakeTarget {
    pub parent: Option<LayerId>,
    pub first: usize,
    pub count: usize,
}
#[derive(Clone, Copy)]
pub(crate) enum SelectionTarget {
    Merged,
    Current(LayerId),
    Raw(LayerId),
    Prior,
}
struct DagBuilder<'a> {
    request: &'a RenderRequest,
    nodes: Vec<StageNode<'a>>,
    root: usize,
    tasks: Vec<TileTask>,
    tiles: BTreeMap<TileCoord, ContentHash>,
    reservations: Vec<Reservation>,
    prefixes: BTreeMap<(usize, TileCoord), ContentHash>,
}
impl<'a> DagBuilder<'a> {
    fn new(
        request: &'a RenderRequest,
        metadata: Reservation,
        target: Option<BakeTarget>,
        bounds: Option<crate::model::PlaneBounds>,
        selection: Option<SelectionTarget>,
    ) -> Result<Self, CoreError> {
        let mut b = Self {
            request,
            nodes: vec![],
            root: 0,
            tasks: vec![],
            tiles: BTreeMap::new(),
            reservations: vec![metadata],
            prefixes: BTreeMap::new(),
        };
        let bounds = match bounds {
            Some(bounds) => bounds,
            None => request
                .snapshot
                .state
                .plane_bounds(&request.snapshot.sources)?,
        };
        let state = &request.snapshot.state;
        if let Some(target) = selection {
            let canvas = state.canvas();
            let canvas_domain = StageDomain {
                extent: RectI {
                    x: 0,
                    y: 0,
                    width: canvas.width,
                    height: canvas.height,
                },
                to_document: Homography::default(),
            };
            b.root = match target {
                SelectionTarget::Raw(id) => {
                    let layer = state.layer(id)?;
                    let LayerKind::Raster { source, edits, .. } = &layer.kind else {
                        return Err(CoreError::InvalidParameter(
                            "clone source: choose or rasterize a raster layer",
                        ));
                    };
                    b.node(
                        StageDomain {
                            extent: bounds.layers[&id],
                            to_document: b.ancestor_map(id)?,
                        },
                        TileStage::Source,
                        &[],
                        Some((*source, Some(edits))),
                    )?
                }
                SelectionTarget::Prior => {
                    let m = state
                        .selection
                        .as_ref()
                        .filter(|m| m.enabled)
                        .ok_or(CoreError::InvalidParameter("missing prior mask"))?;
                    let r = request.snapshot.sources.record(m.source)?;
                    let source = b.node(
                        StageDomain {
                            extent: RectI {
                                x: 0,
                                y: 0,
                                width: r.width(),
                                height: r.height(),
                            },
                            to_document: m.mask_to_owner,
                        },
                        TileStage::MaskSource,
                        &[],
                        Some((m.source, None)),
                    )?;
                    b.node(
                        canvas_domain,
                        TileStage::MaskSample {
                            forward: m.mask_to_owner,
                        },
                        &[(InputRole::Prefix, source)],
                        None,
                    )?
                }
                SelectionTarget::Merged => {
                    let domain = StageDomain {
                        extent: bounds.root,
                        to_document: Homography::default(),
                    };
                    let root = b.siblings(state.roots(), domain, &bounds)?;
                    b.node(
                        canvas_domain,
                        TileStage::Transform {
                            forward: Homography::default(),
                            sampling: crate::ops::Sampling::Lanczos3,
                        },
                        &[(InputRole::Prefix, root)],
                        None,
                    )?
                }
                SelectionTarget::Current(id) => {
                    let layer = state.layer(id)?;
                    if matches!(layer.kind, LayerKind::Adjustment { .. }) {
                        return Err(CoreError::UnsupportedConfiguration(
                            "current adjustment selection",
                        ));
                    }
                    let parent = |id| {
                        state.layers.values().find(|l|
                        matches!(&l.kind, LayerKind::Group { children } if children.contains(&id)))
                    };
                    let domain = match parent(id) {
                        Some(p) => StageDomain {
                            extent: bounds.layers[&p.id],
                            to_document: b.ancestor_map(p.id)?,
                        },
                        None => StageDomain {
                            extent: bounds.root,
                            to_document: Homography::default(),
                        },
                    };
                    let intrinsic = b.intrinsic(layer, domain, &bounds)?;
                    let mut root = b.covered(intrinsic, layer, domain)?;
                    let mut current = id;
                    while let Some(p) = parent(current) {
                        request.cancel.check()?;
                        let domain = match parent(p.id) {
                            Some(g) => StageDomain {
                                extent: bounds.layers[&g.id],
                                to_document: b.ancestor_map(g.id)?,
                            },
                            None => StageDomain {
                                extent: bounds.root,
                                to_document: Homography::default(),
                            },
                        };
                        root = b.node(
                            domain,
                            TileStage::Transform {
                                forward: p.transform,
                                sampling: crate::ops::Sampling::Lanczos3,
                            },
                            &[(InputRole::Prefix, root)],
                            None,
                        )?;
                        current = p.id;
                    }
                    b.node(
                        canvas_domain,
                        TileStage::Transform {
                            forward: Homography::default(),
                            sampling: crate::ops::Sampling::Lanczos3,
                        },
                        &[(InputRole::Prefix, root)],
                        None,
                    )?
                }
            };
            return Ok(b);
        }
        let (ids, domain) = if let Some(t) = target {
            let (ids, extent, map) = if let Some(id) = t.parent {
                let LayerKind::Group { children } = &state.layer(id)?.kind else {
                    return Err(CoreError::InvalidGraph("bake parent"));
                };
                (children.as_slice(), bounds.layers[&id], b.ancestor_map(id)?)
            } else {
                (state.roots(), bounds.root, Homography::default())
            };
            let end = t
                .first
                .checked_add(t.count)
                .ok_or(CoreError::SizeOverflow)?;
            (
                ids.get(t.first..end)
                    .ok_or(CoreError::InvalidGraph("bake range"))?,
                StageDomain {
                    extent,
                    to_document: map,
                },
            )
        } else {
            (
                state.roots(),
                StageDomain {
                    extent: bounds.root,
                    to_document: Homography::default(),
                },
            )
        };
        b.root = b.siblings(ids, domain, &bounds)?;
        Ok(b)
    }
    fn ancestor_map(&self, id: LayerId) -> Result<Homography, CoreError> {
        fn map(state: &DocumentState, id: LayerId, depth: usize) -> Result<Homography, CoreError> {
            if depth >= 64 {
                return Err(CoreError::InvalidGraph("group depth"));
            }
            let layer = state.layer(id)?;
            let parent = state
                .layers
                .values()
                .find(|l| matches!(&l.kind,LayerKind::Group{children} if children.contains(&id)));
            match parent {
                Some(p) => map(state, p.id, depth + 1)?.compose(layer.transform),
                None => Ok(layer.transform),
            }
        }
        // Match rendering's ancestor-to-child association exactly in f64.
        map(&self.request.snapshot.state, id, 0)
    }
    fn charge(&mut self, n: usize) -> Result<(), CoreError> {
        self.request.cancel.check()?;
        self.reservations.push(
            self.request
                .snapshot
                .sources
                .blobs()
                .resources()
                .cpu
                .reserve(n)?,
        );
        Ok(())
    }
    fn node(
        &mut self,
        domain: StageDomain,
        stage: TileStage,
        parents: &[(InputRole, usize)],
        source: Option<(SourceId, Option<&'a TileOverlay>)>,
    ) -> Result<usize, CoreError> {
        self.charge(2048 + parents.len() * 128)?;
        let id = self.nodes.len();
        self.nodes.push(StageNode {
            domain,
            stage,
            parents: parents.to_vec(),
            source,
        });
        Ok(id)
    }
    fn operations(&mut self, mut prefix: usize, ops: &[Operation]) -> Result<usize, CoreError> {
        for op in ops.iter().filter(|o| o.enabled) {
            let bytes = match &op.kind {
                crate::ops::OperationKind::CubeLut {
                    entries, shaper, ..
                } => entries.len() * 12 + shaper.as_ref().map_or(0, |s| s.len() * 12),
                crate::ops::OperationKind::Curves { scopes } => {
                    std::mem::size_of_val(&**scopes)
                        + scopes
                            .iter()
                            .flatten()
                            .map(|c| c.nodes.len() * 8)
                            .sum::<usize>()
                }
                _ => 0,
            };
            let stage = if bytes > 0 {
                let reservation = self
                    .request
                    .snapshot
                    .sources
                    .blobs()
                    .resources()
                    .cpu
                    .reserve(bytes + 1024)?;
                TileStage::SharedOperation(Arc::new(SharedOperation {
                    kind: op.kind.clone(),
                    _reservation: reservation,
                }))
            } else {
                TileStage::Operation(op.kind.clone())
            };
            prefix = self.node(
                self.nodes[prefix].domain,
                stage,
                &[(InputRole::Prefix, prefix)],
                None,
            )?;
        }
        Ok(prefix)
    }
    fn mask(&mut self, layer: &Layer, domain: StageDomain) -> Result<Option<usize>, CoreError> {
        let Some(m) = layer.mask.as_ref().filter(|m| m.enabled) else {
            return Ok(None);
        };
        let forward = layer.transform.compose(m.mask_to_owner)?;
        let r = self.request.snapshot.sources.record(m.source)?;
        let local = StageDomain {
            extent: RectI {
                x: 0,
                y: 0,
                width: r.width(),
                height: r.height(),
            },
            to_document: domain.to_document.compose(forward)?,
        };
        let source = self.node(local, TileStage::MaskSource, &[], Some((m.source, None)))?;
        Ok(Some(self.node(
            domain,
            TileStage::MaskSample { forward },
            &[(InputRole::Prefix, source)],
            None,
        )?))
    }
    fn covered(
        &mut self,
        intrinsic: usize,
        layer: &Layer,
        domain: StageDomain,
    ) -> Result<usize, CoreError> {
        let mask = self.mask(layer, domain)?;
        if layer.opacity == 1. && mask.is_none() {
            return Ok(intrinsic);
        }
        let mut parents = [(InputRole::Intrinsic, intrinsic), (InputRole::Mask, 0)];
        let count = if let Some(m) = mask {
            parents[1].1 = m;
            2
        } else {
            1
        };
        self.node(
            domain,
            TileStage::Coverage {
                opacity: layer.opacity,
            },
            &parents[..count],
            None,
        )
    }
    fn intrinsic(
        &mut self,
        layer: &'a Layer,
        domain: StageDomain,
        bounds: &crate::model::PlaneBounds,
    ) -> Result<usize, CoreError> {
        let local = StageDomain {
            extent: bounds.layers[&layer.id],
            to_document: domain.to_document.compose(layer.transform)?,
        };
        if local.extent.width == 0 || local.extent.height == 0 {
            return self.node(domain, TileStage::Transparent, &[], None);
        }
        let prefix = match &layer.kind {
            LayerKind::Raster { source, edits, ops } => {
                let n = self.node(local, TileStage::Source, &[], Some((*source, Some(edits))))?;
                self.operations(n, ops)?
            }
            LayerKind::Text { fallback, .. } => {
                self.node(local, TileStage::Source, &[], Some((*fallback, None)))?
            }
            LayerKind::Group { children } => self.siblings(children, local, bounds)?,
            LayerKind::Adjustment { .. } => unreachable!(),
        };
        if layer.transform == Homography::default() && local == domain {
            return Ok(prefix);
        }
        self.node(
            domain,
            TileStage::Transform {
                forward: layer.transform,
                sampling: crate::ops::Sampling::Lanczos3,
            },
            &[(InputRole::Prefix, prefix)],
            None,
        )
    }
    fn finish(
        &mut self,
        original: usize,
        adjusted: usize,
        layer: &Layer,
        domain: StageDomain,
        clipped: bool,
    ) -> Result<usize, CoreError> {
        let mask = self.mask(layer, domain)?;
        let mut parents = [
            (InputRole::Backdrop, original),
            (InputRole::Adjusted, adjusted),
            (InputRole::Mask, 0),
        ];
        if clipped {
            parents[0].0 = InputRole::Intrinsic;
        }
        let n = if let Some(m) = mask {
            parents[2].1 = m;
            3
        } else {
            2
        };
        let stage = if clipped {
            TileStage::ClipAdjustmentFinish {
                coverage_opacity: layer.opacity,
            }
        } else {
            TileStage::AdjustmentFinish {
                coverage_opacity: layer.opacity,
            }
        };
        self.node(domain, stage, &parents[..n], None)
    }
    fn siblings(
        &mut self,
        ids: &[LayerId],
        domain: StageDomain,
        bounds: &crate::model::PlaneBounds,
    ) -> Result<usize, CoreError> {
        let mut backdrop = self.node(domain, TileStage::Transparent, &[], None)?;
        let state = &self.request.snapshot.state;
        let mut i = 0;
        let mut initial = true;
        while i < ids.len() {
            let base = state.layer(ids[i])?;
            let mut end = i + 1;
            while end < ids.len() && state.layer(ids[end])?.clipped_to.is_some() {
                end += 1;
            }
            if base.visible {
                let adjustment = matches!(base.kind, LayerKind::Adjustment { .. });
                if let LayerKind::Adjustment { ops } = &base.kind {
                    if !ops.iter().any(|o| o.enabled)
                        && ids[i + 1..end]
                            .iter()
                            .all(|id| state.layer(*id).is_ok_and(|l| !l.visible))
                    {
                        i = end;
                        continue;
                    }
                }
                let mut stack = if let LayerKind::Adjustment { ops } = &base.kind {
                    let f = self.operations(backdrop, ops)?;
                    // Restore intrinsic alpha before clipped members while retaining F colour.
                    self.node(
                        domain,
                        TileStage::ClipAdjustmentFinish {
                            coverage_opacity: 1.,
                        },
                        &[(InputRole::Intrinsic, backdrop), (InputRole::Adjusted, f)],
                        None,
                    )?
                } else {
                    self.intrinsic(base, domain, bounds)?
                };
                for id in &ids[i + 1..end] {
                    let l = state.layer(*id)?;
                    if !l.visible {
                        continue;
                    }
                    stack = if let LayerKind::Adjustment { ops } = &l.kind {
                        let f = self.operations(stack, ops)?;
                        self.finish(stack, f, l, domain, true)?
                    } else {
                        let intrinsic = self.intrinsic(l, domain, bounds)?;
                        let covered = self.covered(intrinsic, l, domain)?;
                        self.node(
                            domain,
                            TileStage::ClipColour { blend: l.blend },
                            &[(InputRole::Intrinsic, stack), (InputRole::Source, covered)],
                            None,
                        )?
                    };
                }
                backdrop = if adjustment {
                    self.finish(backdrop, stack, base, domain, false)?
                } else {
                    let covered = self.covered(stack, base, domain)?;
                    // Transparent-start Normal is an exact copy, including hidden RGB.
                    if initial && base.blend == BlendMode::Normal {
                        covered
                    } else {
                        self.node(
                            domain,
                            TileStage::Composite { blend: base.blend },
                            &[
                                (InputRole::Backdrop, backdrop),
                                (InputRole::Source, covered),
                            ],
                            None,
                        )?
                    }
                };
                initial = false;
            }
            i = end;
        }
        Ok(backdrop)
    }
    fn binding(&self, key: ContentHash) -> TileDependency {
        let t = self
            .tasks
            .iter()
            .find(|t| t.output == key)
            .expect("earlier DAG node");
        TileDependency {
            domain: t.domain,
            key,
            coord: t.coord,
            bounds: t.bounds,
            channels: t.output_channels,
            halo: 0,
        }
    }
    fn push(
        &mut self,
        coord: TileCoord,
        domain: StageDomain,
        stage: TileStage,
        dependencies: Vec<TileDependency>,
        inputs: Vec<InputBinding>,
        dependency_spans: Vec<DependencySpan>,
    ) -> Result<ContentHash, CoreError> {
        self.request.cancel.check()?;
        let canvas = self.request.snapshot.state.canvas();
        let (w, h) = tile_extent(domain.extent.width, domain.extent.height, coord)?;
        let bounds = RectI {
            x: domain.extent.x + i64::from(coord.x * 256),
            y: domain.extent.y + i64::from(coord.y * 256),
            width: w,
            height: h,
        };
        // Reserve task, vector capacities, indices, strips and canonicalization
        // metadata before allocating the task's owned storage.
        self.reservations.push(
            self.request
                .snapshot
                .sources
                .blobs()
                .resources()
                .cpu
                .reserve(
                    16384
                        + dependencies.capacity() * (std::mem::size_of::<TileDependency>() + 256)
                        + inputs.capacity() * (std::mem::size_of::<InputBinding>() + 256)
                        + h as usize * std::mem::size_of::<TileStrip>() * 2,
                )?,
        );
        let output = ContentHash([0; 32]);
        let kind = match &stage {
            TileStage::Operation(kind) => Some(kind),
            TileStage::SharedOperation(owner) => Some(owner.kind()),
            _ => None,
        };
        let kernel = match &stage {
            TileStage::Composite { .. }
            | TileStage::ClipColour { .. }
            | TileStage::Coverage { .. }
            | TileStage::AdjustmentFinish { .. }
            | TileStage::ClipAdjustmentFinish { .. }
            | TileStage::MaskSource
            | TileStage::MaskSample { .. }
            | TileStage::Transparent => KernelKind::MaskBlend,
            TileStage::Mip | TileStage::Transform { .. } => KernelKind::Resample,
            _ => match kind {
                Some(
                    crate::ops::OperationKind::GaussianBlur { .. }
                    | crate::ops::OperationKind::Unsharp { .. }
                    | crate::ops::OperationKind::BilateralDenoise { .. },
                ) => KernelKind::Convolve,
                Some(crate::ops::OperationKind::Resample { .. }) => KernelKind::Resample,
                Some(crate::ops::OperationKind::CubeLut { .. }) => KernelKind::Lut,
                _ => KernelKind::Colour,
            },
        };
        // Kernels write directly into the padded output, one bounded row at a time.
        // A source task additionally loads one immutable provider tile.
        let channels = if matches!(stage, TileStage::MaskSource | TileStage::MaskSample { .. }) {
            1
        } else {
            4
        };
        let output_bytes = 256 * 256 * channels as usize * 4;
        let peak_bytes = output_bytes
            * if matches!(stage, TileStage::Source | TileStage::MaskSource) {
                2
            } else {
                1
            };
        let scratch_bytes = stage_scratch_bytes(&stage, w);
        let gpu_peak_bytes = gpu_peak(
            &dependencies,
            &inputs,
            if matches!(stage, TileStage::Source | TileStage::MaskSource) {
                0
            } else {
                scratch_bytes
            },
            output_bytes,
        )?;
        let mut task = TileTask {
            domain,
            scratch_bytes,
            gpu_peak_bytes,
            id: self.tasks.len() as u64,
            kernel,
            version: 3,
            inputs,
            output,
            coord,
            bounds,
            peak_bytes,
            output_bytes,
            output_channels: channels,
            parameters: TileParameters {
                canvas: canvas.clone(),
                layers: vec![],
                quality: self.request.quality,
            },
            stage,
            dependencies,
            dependency_spans,
            strips: (0..h)
                .map(|first_row| TileStrip {
                    first_row,
                    rows: 1,
                    peak_bytes,
                })
                .collect(),
        };
        task.output = task_output_key(&task, self.request)?;
        let output = task.output;
        if !self.tasks.iter().any(|t| t.output == output) {
            self.tasks.push(task);
        }
        Ok(output)
    }

    fn node_tile(&mut self, index: usize, coord: TileCoord) -> Result<ContentHash, CoreError> {
        if let Some(k) = self.prefixes.get(&(index, coord)) {
            return Ok(*k);
        }
        self.charge(4096)?;
        let domain = self.nodes[index].domain;
        let stage = self.nodes[index].stage.clone();
        let bounds = domain_bounds(domain, coord)?;
        let mut inputs = vec![];
        if let Some((source, edits)) = self.nodes[index].source {
            let r = self.request.snapshot.sources.record(source)?;
            let e = r
                .tiles()
                .iter()
                .find(|e| e.coord == coord)
                .ok_or(CoreError::MissingTile(coord))?;
            let blob = edits
                .and_then(|e| e.0.get(&coord))
                .copied()
                .unwrap_or(e.hash);
            inputs.push(InputBinding {
                key: blob,
                source,
                blob,
                coord,
                halo: 0,
                bounds,
                channels: r.channels(),
            });
        }
        let kind = stage_kind(&stage);
        let spatial = matches!(
            stage,
            TileStage::Transform { .. } | TileStage::MaskSample { .. }
        ) || kind.is_some();
        let halo = kind.map_or(0, |k| k.halo());
        let mut dependencies = Vec::new();
        let mut spans = Vec::new();
        for pi in 0..self.nodes[index].parents.len() {
            let (role, parent) = self.nodes[index].parents[pi];
            let pd = self.nodes[parent].domain;
            let footprint = if spatial {
                match &stage {
                    TileStage::Transform { forward, sampling } => reconstruction_footprint(
                        *forward,
                        *sampling,
                        bounds,
                        pd.extent,
                        &self.request.cancel,
                        &ResourceLimits::default(),
                    )?,
                    TileStage::MaskSample { forward } => {
                        mask_footprint(*forward, bounds, pd.extent, &self.request.cancel)?
                    }
                    _ => {
                        if let Some(crate::ops::OperationKind::Resample {
                            transform,
                            sampling,
                        }) = kind
                        {
                            reconstruction_footprint(
                                *transform,
                                *sampling,
                                bounds,
                                pd.extent,
                                &self.request.cancel,
                                &ResourceLimits::default(),
                            )?
                        } else {
                            Some(halo_bounds(bounds, pd.extent, halo))
                        }
                    }
                }
            } else {
                Some(bounds)
            };
            let first = dependencies.len();
            if let Some(f) = footprint {
                let (xs, ys, xe, ye) = relative_tiles(f, pd.extent)?;
                let count = ((xe - xs) as usize)
                    .checked_mul((ye - ys) as usize)
                    .ok_or(CoreError::SizeOverflow)?;
                self.charge(count.checked_mul(512).ok_or(CoreError::SizeOverflow)? + 512)?;
                dependencies.reserve(count);
                for y in ys..ye {
                    for x in xs..xe {
                        let key = self.node_tile(parent, TileCoord { x, y, mip: 0 })?;
                        let mut d = self.binding(key);
                        d.halo = halo;
                        dependencies.push(d);
                    }
                }
            }
            spans.push(DependencySpan {
                role,
                first,
                count: dependencies.len() - first,
            });
        }
        let key = self.push(coord, domain, stage, dependencies, inputs, spans)?;
        self.prefixes.insert((index, coord), key);
        Ok(key)
    }
    fn document_domain(&self) -> StageDomain {
        let c = self.request.snapshot.state.canvas();
        StageDomain {
            extent: RectI {
                x: 0,
                y: 0,
                width: c.width,
                height: c.height,
            },
            to_document: Homography::default(),
        }
    }
    fn tile(&mut self, coord: TileCoord) -> Result<ContentHash, CoreError> {
        if let Some(k) = self.tiles.get(&coord) {
            return Ok(*k);
        }
        let document = self.document_domain();
        let key = if coord.mip > 0 {
            self.charge(4096)?;
            let mut deps = vec![];
            for dy in 0..2 {
                for dx in 0..2 {
                    let child = TileCoord {
                        x: coord.x * 2 + dx,
                        y: coord.y * 2 + dy,
                        mip: coord.mip - 1,
                    };
                    if tile_extent(document.extent.width, document.extent.height, child).is_ok() {
                        let key = self.tile(child)?;
                        deps.push(self.binding(key));
                    }
                }
            }
            let n = deps.len();
            self.push(
                coord,
                document,
                TileStage::Mip,
                deps,
                vec![],
                vec![DependencySpan {
                    role: InputRole::Prefix,
                    first: 0,
                    count: n,
                }],
            )?
        } else if self.nodes[self.root].domain == document {
            self.node_tile(self.root, coord)?
        } else {
            let root = self.root;
            let crop = self.node(
                document,
                TileStage::Transform {
                    forward: Homography::default(),
                    sampling: crate::ops::Sampling::Lanczos3,
                },
                &[(InputRole::Prefix, root)],
                None,
            )?;
            self.node_tile(crop, coord)?
        };
        self.tiles.insert(coord, key);
        Ok(key)
    }
}
fn stage_kind(stage: &TileStage) -> Option<&crate::ops::OperationKind> {
    match stage {
        TileStage::Operation(k) => Some(k),
        TileStage::SharedOperation(o) => Some(o.kind()),
        _ => None,
    }
}
fn domain_bounds(domain: StageDomain, coord: TileCoord) -> Result<RectI, CoreError> {
    let (w, h) = tile_extent(domain.extent.width, domain.extent.height, coord)?;
    Ok(RectI {
        x: domain
            .extent
            .x
            .checked_add(coord.x as i64 * 256)
            .ok_or(CoreError::SizeOverflow)?,
        y: domain
            .extent
            .y
            .checked_add(coord.y as i64 * 256)
            .ok_or(CoreError::SizeOverflow)?,
        width: w,
        height: h,
    })
}
fn halo_bounds(b: RectI, e: RectI, halo: u32) -> RectI {
    let (x, y) = ((b.x - halo as i64).max(e.x), (b.y - halo as i64).max(e.y));
    RectI {
        x,
        y,
        width: ((b.x + b.width as i64 + halo as i64).min(e.x + e.width as i64) - x) as u32,
        height: ((b.y + b.height as i64 + halo as i64).min(e.y + e.height as i64) - y) as u32,
    }
}
fn relative_tiles(f: RectI, e: RectI) -> Result<(u32, u32, u32, u32), CoreError> {
    let (x, y) = (
        u32::try_from(f.x - e.x).map_err(|_| CoreError::InvalidParameter("domain origin"))?,
        u32::try_from(f.y - e.y).map_err(|_| CoreError::InvalidParameter("domain origin"))?,
    );
    if x.checked_add(f.width).is_none_or(|r| r > e.width)
        || y.checked_add(f.height).is_none_or(|r| r > e.height)
    {
        return Err(CoreError::InvalidParameter("footprint domain"));
    }
    Ok((
        x / 256,
        y / 256,
        (x + f.width).div_ceil(256),
        (y + f.height).div_ceil(256),
    ))
}
fn mask_footprint(
    forward: Homography,
    b: RectI,
    e: RectI,
    cancel: &CancelToken,
) -> Result<Option<RectI>, CoreError> {
    // Bilinear mask coverage has fixed support, independent of minification.
    let inverse =
        crate::ops::spatial::Reconstruction::new(forward, crate::ops::Sampling::Bilinear)?;
    let mut result: Option<RectI> = None;
    for y in b.y..b.y + b.height as i64 {
        cancel.check()?;
        for x in b.x..b.x + b.width as i64 {
            if let Some((sx, sy)) = inverse.point(x as f64 + 0.5, y as f64 + 0.5)? {
                let (left, top) = ((sx - 0.5).floor() as i64, (sy - 0.5).floor() as i64);
                let (x0, y0, x1, y1) = (
                    left.max(e.x),
                    top.max(e.y),
                    (left + 2).min(e.x + e.width as i64),
                    (top + 2).min(e.y + e.height as i64),
                );
                if x0 < x1 && y0 < y1 {
                    let r = RectI {
                        x: x0,
                        y: y0,
                        width: (x1 - x0) as u32,
                        height: (y1 - y0) as u32,
                    };
                    result = Some(if let Some(a) = result {
                        let x = a.x.min(r.x);
                        let y = a.y.min(r.y);
                        RectI {
                            x,
                            y,
                            width: ((a.x + a.width as i64).max(r.x + r.width as i64) - x) as u32,
                            height: ((a.y + a.height as i64).max(r.y + r.height as i64) - y) as u32,
                        }
                    } else {
                        r
                    });
                }
            }
        }
    }
    Ok(result)
}

fn role_dependencies(task: &TileTask, role: InputRole) -> &[TileDependency] {
    if let Some(s) = task.dependency_spans.iter().find(|s| s.role == role) {
        &task.dependencies[s.first..s.first + s.count]
    } else {
        &[]
    }
}
fn execute_stage(ctx: &RenderContext, task: &TileTask) -> Result<Arc<LinearTile>, CoreError> {
    ctx.cancel.check()?;
    validate_task(task)?;
    let kind = stage_kind(&task.stage);
    let _scratch = ctx.scratch.reserve(
        if matches!(task.stage, TileStage::Source | TileStage::MaskSource) {
            0
        } else {
            task.scratch_bytes
        },
    )?;
    for d in &task.dependencies {
        ctx.input(d)?;
    }
    if matches!(task.stage, TileStage::Source | TileStage::MaskSource) {
        let tile = ctx.load_source(&task.inputs[0])?;
        if tile.channels() != task.output_channels
            || tile.width() != task.bounds.width
            || tile.height() != task.bounds.height
        {
            return Err(CoreError::InvalidParameter("source format/bounds"));
        }
        ctx.cancel.check()?;
        return Ok(tile);
    }
    let output = ctx.pool.reserve(task.output_bytes)?;
    if let TileStage::MaskSample { forward } = task.stage {
        let sampler =
            crate::ops::spatial::Reconstruction::new(forward, crate::ops::Sampling::Bilinear)?;
        let deps = role_dependencies(task, InputRole::Prefix);
        return Ok(Arc::new(LinearTile::mask_rows(
            task.bounds.width,
            task.bounds.height,
            |x, y| {
                ctx.cancel.check()?;
                if deps.is_empty() {
                    return Ok(0.);
                }
                let Some((sx, sy)) = sampler.point(
                    (task.bounds.x + x as i64) as f64 + 0.5,
                    (task.bounds.y + y as i64) as f64 + 0.5,
                )?
                else {
                    return Ok(0.);
                };
                let e = deps[0].domain.extent;
                crate::ops::spatial::point_mask(sx, sy, |px, py| {
                    if px < e.x
                        || py < e.y
                        || px >= e.x + e.width as i64
                        || py >= e.y + e.height as i64
                    {
                        return Ok(0.);
                    }
                    let d = deps
                        .iter()
                        .find(|d| {
                            px >= d.bounds.x
                                && py >= d.bounds.y
                                && px < d.bounds.x + d.bounds.width as i64
                                && py < d.bounds.y + d.bounds.height as i64
                        })
                        .ok_or(CoreError::InvalidParameter("missing mask dependency"))?;
                    Ok(ctx
                        .input(d)?
                        .sample((px - d.bounds.x) as u32, (py - d.bounds.y) as u32)[0]
                        as f64)
                })
                .map(|sum| sum as f32)
            },
            output,
        )?));
    }
    if matches!(task.stage, TileStage::Transform { .. })
        || kind.is_some_and(crate::ops::spatial::is_spatial)
    {
        let deps = role_dependencies(task, InputRole::Prefix);
        let mut read = |px: i64, py: i64| -> Result<[f32; 4], CoreError> {
            let d = deps
                .iter()
                .find(|d| {
                    px >= d.bounds.x
                        && py >= d.bounds.y
                        && px < d.bounds.x + d.bounds.width as i64
                        && py < d.bounds.y + d.bounds.height as i64
                })
                .ok_or(CoreError::InvalidParameter("missing spatial dependency"))?;
            Ok(ctx
                .input(d)?
                .sample((px - d.bounds.x) as u32, (py - d.bounds.y) as u32)
                .try_into()
                .expect("RGBA"))
        };
        let tile = if let TileStage::Transform { forward, sampling } = task.stage {
            let sampler = crate::ops::spatial::Reconstruction::new(forward, sampling)?;
            LinearTile::from_rows(
                task.bounds.width,
                task.bounds.height,
                |x, y| {
                    ctx.cancel.check()?;
                    if deps.is_empty() {
                        return Ok([0.; 4]);
                    }
                    sampler.pixel(
                        (task.bounds.x + x as i64) as f64 + 0.5,
                        (task.bounds.y + y as i64) as f64 + 0.5,
                        deps[0].domain.extent,
                        &ctx.cancel,
                        &mut read,
                    )
                },
                output,
            )?
        } else {
            let mut evaluator = crate::ops::spatial::Evaluator::new(
                kind.expect("spatial"),
                task.domain.extent,
                task.bounds,
                task.domain.to_document,
                &task.parameters.canvas,
            )?;
            LinearTile::from_rows(
                task.bounds.width,
                task.bounds.height,
                |x, y| {
                    evaluator.pixel(
                        task.bounds.x + x as i64,
                        task.bounds.y + y as i64,
                        &ctx.cancel,
                        &mut read,
                    )
                },
                output,
            )?
        };
        return Ok(Arc::new(tile));
    }
    let mut mip_children = [None; 4];
    if matches!(task.stage, TileStage::Mip) {
        for dep in &task.dependencies {
            let quadrant = (dep.coord.y % 2 * 2 + dep.coord.x % 2) as usize;
            mip_children[quadrant] = Some(ctx.input(dep)?);
        }
    }
    let kernel = kind.map(crate::ops::Prepared::new).transpose()?;
    let tile = LinearTile::from_rows(
        task.bounds.width,
        task.bounds.height,
        |x, y| {
            ctx.cancel.check()?;
            let read = |role| -> Result<[f32; 4], CoreError> {
                let d = role_dependencies(task, role)
                    .first()
                    .ok_or(CoreError::InvalidParameter("missing role"))?;
                Ok(ctx.input(d)?.sample(x, y).try_into().expect("RGBA"))
            };
            let mask = || -> Result<f32, CoreError> {
                match role_dependencies(task, InputRole::Mask).first() {
                    Some(d) => Ok(ctx.input(d)?.sample(x, y)[0]),
                    None => Ok(1.),
                }
            };
            Ok(match &task.stage {
                TileStage::Transparent => [0.; 4],
                TileStage::Operation(_) | TileStage::SharedOperation(_) => kernel
                    .as_ref()
                    .expect("prepared")
                    .pixel(read(InputRole::Prefix)?)?,
                TileStage::Coverage { opacity } => {
                    let mut p = read(InputRole::Intrinsic)?;
                    p[3] *= opacity * mask()?;
                    if p[3] <= 1e-8 {
                        p[..3].fill(0.);
                    }
                    p
                }
                TileStage::Composite { blend } => crate::ops::blend::composite(
                    read(InputRole::Backdrop)?,
                    read(InputRole::Source)?,
                    *blend,
                )?,
                TileStage::ClipColour { blend } => crate::ops::blend::clip(
                    read(InputRole::Intrinsic)?,
                    read(InputRole::Source)?,
                    *blend,
                )?,
                TileStage::AdjustmentFinish { coverage_opacity } => crate::ops::blend::adjustment(
                    read(InputRole::Backdrop)?,
                    read(InputRole::Adjusted)?,
                    coverage_opacity * mask()?,
                )?,
                TileStage::ClipAdjustmentFinish { coverage_opacity } => {
                    crate::ops::blend::adjustment(
                        read(InputRole::Intrinsic)?,
                        read(InputRole::Adjusted)?,
                        coverage_opacity * mask()?,
                    )?
                }
                TileStage::Mip => {
                    let c = &task.parameters.canvas;
                    let scale = 1u64 << (task.coord.mip - 1);
                    let mut sum = [crate::ops::spatial::Sum::default(); 4];
                    let mut area = 0.;
                    let quadrant = (y / 128 * 2 + x / 128) as usize;
                    let child = mip_children[quadrant]
                        .ok_or(CoreError::InvalidParameter("mip child coverage"))?;
                    let base_x = x * 2 % 256;
                    let base_y = y * 2 % 256;
                    for dy in 0..2 {
                        for dx in 0..2 {
                            if base_x + dx >= child.width() || base_y + dy >= child.height() {
                                continue;
                            }
                            let px = (task.coord.x * 256 + x) * 2 + dx;
                            let py = (task.coord.y * 256 + y) * 2 + dy;
                            let p = child.sample(base_x + dx, base_y + dy);
                            let weight = ((u64::from(c.width) - u64::from(px) * scale).min(scale)
                                * (u64::from(c.height) - u64::from(py) * scale).min(scale))
                                as f64;
                            for k in 0..3 {
                                sum[k].add(p[k] as f64 * p[3] as f64 * weight);
                            }
                            sum[3].add(p[3] as f64 * weight);
                            area += weight;
                        }
                    }
                    if area == 0. {
                        return Err(CoreError::InvalidParameter("mip child coverage"));
                    }
                    let sum = sum.map(crate::ops::spatial::Sum::get);
                    let alpha = sum[3] / area;
                    let mut p = [0.; 4];
                    for k in 0..3 {
                        p[k] = if alpha > 1e-8 {
                            (sum[k] / sum[3]) as f32
                        } else {
                            0.
                        };
                    }
                    p[3] = alpha as f32;
                    p
                }

                TileStage::Source
                | TileStage::MaskSource
                | TileStage::Transform { .. }
                | TileStage::MaskSample { .. } => unreachable!(),
            })
        },
        output,
    )?;
    Ok(Arc::new(tile))
}
fn stage_scratch_bytes(stage: &TileStage, width: u32) -> usize {
    match stage {
        TileStage::Source | TileStage::MaskSource => 2 * 1_048_592,
        TileStage::Operation(kind) => crate::ops::spatial::scratch_bytes(kind, width),
        TileStage::SharedOperation(owner) => {
            crate::ops::spatial::scratch_bytes(owner.kind(), width)
        }
        TileStage::Transform { .. } | TileStage::MaskSample { .. } => 4096,
        _ => 0,
    }
}
fn task_scratch_bytes(task: &TileTask) -> usize {
    stage_scratch_bytes(&task.stage, task.bounds.width)
}
fn gpu_peak(
    dependencies: &[TileDependency],
    inputs: &[InputBinding],
    scratch: usize,
    output: usize,
) -> Result<usize, CoreError> {
    let mut unique = BTreeMap::new();
    for d in dependencies {
        unique.insert(d.key, 256 * 256 * usize::from(d.channels) * 4);
    }
    for i in inputs {
        unique.insert(i.key, 256 * 256 * usize::from(i.channels) * 4);
    }
    unique.values().try_fold(
        output
            .checked_mul(2)
            .and_then(|n| n.checked_add(scratch))
            .ok_or(CoreError::SizeOverflow)?,
        |n, b| n.checked_add(*b).ok_or(CoreError::SizeOverflow),
    )
}
fn task_output_key(task: &TileTask, request: &RenderRequest) -> Result<ContentHash, CoreError> {
    Ok(ContentHash::digest(
        b"render-stage-v3",
        &canonical_bytes_in(
            &(
                task.version,
                1u16,
                task.domain,
                task.bounds,
                &task.stage,
                &task.dependencies,
                &task.dependency_spans,
                &task.inputs,
                task.coord,
                &task.parameters.canvas,
                task.parameters.quality,
                request.colour.hash(),
                task.output_channels,
            ),
            &request.snapshot.sources.blobs().resources(),
        )?,
    ))
}
fn task_contract(task: &TileTask) -> Result<ContentHash, CoreError> {
    use sha2::Digest;
    struct HashWriter(sha2::Sha256);
    impl std::io::Write for HashWriter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.update(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    // Shared vector data has one admitted immutable owner. Bind its identity
    // here without copying or serializing a potentially large LUT on dispatch.
    // This process-local seal is separate from the persisted content key.
    let stage = match &task.stage {
        TileStage::SharedOperation(owner) => (Some(Arc::as_ptr(owner) as usize), None),
        stage => (None, Some(stage)),
    };
    let mut writer = HashWriter(sha2::Sha256::new());
    serde_json::to_writer(
        &mut writer,
        &(
            stage,
            (
                task.id,
                task.kernel,
                task.version,
                task.output,
                task.coord,
                task.bounds,
                task.domain,
            ),
            (
                task.peak_bytes,
                task.scratch_bytes,
                task.gpu_peak_bytes,
                task.output_bytes,
                task.output_channels,
            ),
            (
                &task.inputs,
                &task.dependencies,
                &task.dependency_spans,
                &task.strips,
                &task.parameters.canvas,
                task.parameters.quality,
                task.parameters.layers.len(),
            ),
        ),
    )
    .map_err(|_| CoreError::InvalidParameter("task contract"))?;
    Ok(ContentHash(writer.0.finalize().into()))
}
fn validate_task(task: &TileTask) -> Result<(), CoreError> {
    task.parameters.canvas.validate()?;
    let e = task.domain.extent;
    let source = matches!(task.stage, TileStage::Source | TileStage::MaskSource);
    let channels = if matches!(
        task.stage,
        TileStage::MaskSource | TileStage::MaskSample { .. }
    ) {
        1
    } else {
        4
    };
    let bytes = 256 * 256 * channels as usize * 4;
    if e.width == 0
        || e.height == 0
        || e.x.unsigned_abs() > 10_000_000
        || e.y.unsigned_abs() > 10_000_000
        || (e.x + e.width as i64).abs() > 10_000_000
        || (e.y + e.height as i64).abs() > 10_000_000
        || task.version != 3
        || task.output_channels != channels
        || task.output_bytes != bytes
        || task.scratch_bytes != task_scratch_bytes(task)
        || !task.parameters.layers.is_empty()
        || task.bounds != domain_bounds(task.domain, task.coord)?
        || task.peak_bytes != bytes * if source { 2 } else { 1 }
        || task.gpu_peak_bytes
            != gpu_peak(
                &task.dependencies,
                &task.inputs,
                if source { 0 } else { task.scratch_bytes },
                bytes,
            )?
    {
        return Err(CoreError::InvalidParameter(
            "task version/format/domain/scratch",
        ));
    }
    task.domain.to_document.validate_rect(e)?;
    let kind = stage_kind(&task.stage);
    if let Some(k) = kind {
        k.validate()?;
    }
    let kernel = match task.stage {
        TileStage::MaskSource
        | TileStage::MaskSample { .. }
        | TileStage::Coverage { .. }
        | TileStage::Composite { .. }
        | TileStage::ClipColour { .. }
        | TileStage::AdjustmentFinish { .. }
        | TileStage::ClipAdjustmentFinish { .. }
        | TileStage::Transparent => KernelKind::MaskBlend,
        TileStage::Transform { .. } | TileStage::Mip => KernelKind::Resample,
        _ => match kind {
            Some(
                crate::ops::OperationKind::GaussianBlur { .. }
                | crate::ops::OperationKind::Unsharp { .. }
                | crate::ops::OperationKind::BilateralDenoise { .. },
            ) => KernelKind::Convolve,
            Some(crate::ops::OperationKind::Resample { .. }) => KernelKind::Resample,
            Some(crate::ops::OperationKind::CubeLut { .. }) => KernelKind::Lut,
            _ => KernelKind::Colour,
        },
    };
    if task.kernel != kernel {
        return Err(CoreError::InvalidParameter("task kernel"));
    }
    match task.stage {
        TileStage::Transform { forward, .. } | TileStage::MaskSample { forward } => {
            forward.validate()?
        }
        TileStage::Coverage { opacity }
        | TileStage::AdjustmentFinish {
            coverage_opacity: opacity,
        }
        | TileStage::ClipAdjustmentFinish {
            coverage_opacity: opacity,
        } if !opacity.is_finite() || !(0. ..=1.).contains(&opacity) => {
            return Err(CoreError::InvalidParameter("task opacity"));
        }
        _ => {}
    }
    let expected: &[InputRole] = match task.stage {
        TileStage::Source | TileStage::MaskSource | TileStage::Transparent => &[],
        TileStage::Operation(_)
        | TileStage::SharedOperation(_)
        | TileStage::Transform { .. }
        | TileStage::MaskSample { .. }
        | TileStage::Mip => &[InputRole::Prefix],
        TileStage::Coverage { .. } => &[InputRole::Intrinsic],
        TileStage::Composite { .. } => &[InputRole::Backdrop, InputRole::Source],
        TileStage::ClipColour { .. } => &[InputRole::Intrinsic, InputRole::Source],
        TileStage::AdjustmentFinish { .. } => &[InputRole::Backdrop, InputRole::Adjusted],
        TileStage::ClipAdjustmentFinish { .. } => &[InputRole::Intrinsic, InputRole::Adjusted],
    };
    let optional_mask = matches!(
        task.stage,
        TileStage::Coverage { .. }
            | TileStage::AdjustmentFinish { .. }
            | TileStage::ClipAdjustmentFinish { .. }
    );
    if task.dependency_spans.len() < expected.len()
        || task.dependency_spans.len() > expected.len() + usize::from(optional_mask)
        || task.inputs.len() != usize::from(source)
    {
        return Err(CoreError::InvalidParameter("task roles/bindings"));
    }
    let spatial = matches!(
        task.stage,
        TileStage::Transform { .. } | TileStage::MaskSample { .. }
    ) || kind.is_some();
    let mut first = 0;
    for (i, span) in task.dependency_spans.iter().enumerate() {
        let role = expected.get(i).copied().unwrap_or(InputRole::Mask);
        let end = span
            .first
            .checked_add(span.count)
            .ok_or(CoreError::SizeOverflow)?;
        if span.role != role
            || span.first != first
            || end > task.dependencies.len()
            || (!spatial && !matches!(task.stage, TileStage::Mip) && span.count != 1)
            || (matches!(task.stage, TileStage::Mip) && !(1..=4).contains(&span.count))
        {
            return Err(CoreError::InvalidParameter("task dependency spans"));
        }
        for d in &task.dependencies[first..end] {
            let ch =
                if role == InputRole::Mask || matches!(task.stage, TileStage::MaskSample { .. }) {
                    1
                } else {
                    4
                };
            if d.domain.extent.x.unsigned_abs() > 10_000_000
                || d.domain.extent.y.unsigned_abs() > 10_000_000
                || d.channels != ch
                || d.bounds != domain_bounds(d.domain, d.coord)?
            {
                return Err(CoreError::InvalidParameter(
                    "dependency domain/bounds/channels",
                ));
            }
            d.domain.to_document.validate_rect(d.domain.extent)?;
            if !spatial
                && !matches!(task.stage, TileStage::Mip)
                && (d.domain != task.domain || d.bounds != task.bounds || d.coord != task.coord)
            {
                return Err(CoreError::InvalidParameter("same plane role"));
            }
        }
        first = end;
    }
    if matches!(task.stage, TileStage::Mip) {
        if task.coord.mip == 0
            || task.domain.to_document != Homography::default()
            || e.x != 0
            || e.y != 0
        {
            return Err(CoreError::InvalidParameter("mip output plane"));
        }
        let mut at = 0;
        for dy in 0..2 {
            for dx in 0..2 {
                let c = TileCoord {
                    x: task.coord.x * 2 + dx,
                    y: task.coord.y * 2 + dy,
                    mip: task.coord.mip - 1,
                };
                if tile_extent(e.width, e.height, c).is_ok() {
                    if task
                        .dependencies
                        .get(at)
                        .is_none_or(|d| d.domain != task.domain || d.coord != c || d.halo != 0)
                    {
                        return Err(CoreError::InvalidParameter("mip dependency coverage"));
                    }
                    at += 1;
                }
            }
        }
        if at != task.dependencies.len() {
            return Err(CoreError::InvalidParameter("mip dependency count"));
        }
    } else if task.coord.mip != 0 {
        return Err(CoreError::InvalidParameter("internal mip"));
    }
    if first != task.dependencies.len() {
        return Err(CoreError::InvalidParameter("unassigned dependencies"));
    }
    if source {
        let i = &task.inputs[0];
        if i.channels != channels
            || i.bounds != task.bounds
            || i.coord != task.coord
            || i.key != i.blob
            || i.halo != 0
            || e.x != 0
            || e.y != 0
        {
            return Err(CoreError::InvalidParameter("source task binding"));
        }
    }
    let mut covered = 0u32;
    for strip in &task.strips {
        if strip.first_row != covered || strip.rows == 0 || strip.peak_bytes != task.peak_bytes {
            return Err(CoreError::InvalidParameter("task strip coverage"));
        }
        covered = covered
            .checked_add(strip.rows)
            .ok_or(CoreError::SizeOverflow)?;
    }
    if covered != task.bounds.height {
        return Err(CoreError::InvalidParameter("task strip coverage"));
    }
    Ok(())
}
fn validate_support(
    task: &TileTask,
    cancel: &CancelToken,
    limits: &ResourceLimits,
) -> Result<(), CoreError> {
    let kind = stage_kind(&task.stage);
    if !matches!(
        task.stage,
        TileStage::Transform { .. } | TileStage::MaskSample { .. }
    ) && kind.is_none()
    {
        return Ok(());
    }
    let deps = role_dependencies(task, InputRole::Prefix);
    let Some(d) = deps.first() else { return Ok(()) };
    let (footprint, halo) = match task.stage {
        TileStage::Transform { forward, sampling } => {
            forward.validate_rect(d.domain.extent)?;
            if task.domain.to_document.compose(forward)? != d.domain.to_document {
                return Err(CoreError::InvalidParameter("placement domain mapping"));
            }
            (
                reconstruction_footprint(
                    forward,
                    sampling,
                    task.bounds,
                    d.domain.extent,
                    cancel,
                    limits,
                )?,
                0,
            )
        }
        TileStage::MaskSample { forward } => {
            forward.validate_rect(d.domain.extent)?;
            if task.domain.to_document.compose(forward)? != d.domain.to_document {
                return Err(CoreError::InvalidParameter("mask domain mapping"));
            }
            (
                mask_footprint(forward, task.bounds, d.domain.extent, cancel)?,
                0,
            )
        }
        _ => {
            if d.domain != task.domain {
                return Err(CoreError::InvalidParameter("prefix plane"));
            }
            if let Some(crate::ops::OperationKind::Resample {
                transform,
                sampling,
            }) = kind
            {
                transform.validate_rect(task.domain.extent)?;
                (
                    reconstruction_footprint(
                        *transform,
                        *sampling,
                        task.bounds,
                        task.domain.extent,
                        cancel,
                        limits,
                    )?,
                    0,
                )
            } else {
                let halo = kind.expect("operation").halo();
                (
                    Some(halo_bounds(task.bounds, task.domain.extent, halo)),
                    halo,
                )
            }
        }
    };
    for dep in deps {
        if dep.domain != d.domain || dep.coord.mip != 0 || dep.halo != halo {
            return Err(CoreError::InvalidParameter(
                "spatial dependency domain/halo",
            ));
        }
    }
    let mut at = 0;
    if let Some(f) = footprint {
        let (xs, ys, xe, ye) = relative_tiles(f, d.domain.extent)?;
        for y in ys..ye {
            cancel.check()?;
            for x in xs..xe {
                if deps
                    .get(at)
                    .is_none_or(|d| d.coord != TileCoord { x, y, mip: 0 })
                {
                    return Err(CoreError::InvalidParameter(
                        "spatial dependency coverage/order",
                    ));
                }
                at += 1;
            }
        }
    }
    if at != deps.len() {
        return Err(CoreError::InvalidParameter("excess spatial dependencies"));
    }
    Ok(())
}
/// Simulate the declared topological schedule, retaining requested outputs and
/// releasing a prefix only after its last dependent task.
fn preflight(s: &Shared, plan: &RenderPlan, output_channels: u8) -> Result<(), CoreError> {
    let mut uses = BTreeMap::<ContentHash, usize>::new();
    let mut produced = BTreeMap::new();
    for task in &plan.tasks {
        validate_task(task)?;
        let c = plan.request.snapshot.state.canvas();
        if task.id != produced.len() as u64
            || task.parameters.canvas.width != c.width
            || task.parameters.canvas.height != c.height
            || task.parameters.canvas.dpi_x != c.dpi_x
            || task.parameters.canvas.dpi_y != c.dpi_y
            || task.output != task_output_key(task, &plan.request)?
        {
            return Err(CoreError::InvalidParameter(
                "task identity/output key/canvas",
            ));
        }
        validate_support(task, &plan.request.cancel, &s.config.limits)?;
        if matches!(task.stage, TileStage::Source | TileStage::MaskSource) {
            if task.inputs.len() != 1 {
                return Err(CoreError::InvalidParameter("source bindings"));
            }
            let binding = &task.inputs[0];
            let record = plan.request.snapshot.sources.record(binding.source)?;
            if task.domain.extent.width != record.width()
                || task.domain.extent.height != record.height()
                || task.coord != binding.coord
                || task.bounds != binding.bounds
                || binding.channels != task.output_channels
            {
                return Err(CoreError::InvalidParameter("source domain binding"));
            }
        }
        for d in &task.dependencies {
            let child: &TileTask = produced
                .get(&d.key)
                .copied()
                .ok_or(CoreError::InvalidParameter("DAG ordering"))?;
            if d.domain != child.domain
                || d.bounds != child.bounds
                || d.coord != child.coord
                || d.channels != child.output_channels
            {
                return Err(CoreError::InvalidParameter("DAG dependency contract"));
            }
            *uses.entry(d.key).or_default() += 1;
        }
        produced.insert(task.output, task);
    }
    for (key, coord) in &plan.outputs {
        if produced
            .get(key)
            .is_none_or(|t| t.coord != *coord || t.output_channels != output_channels)
        {
            return Err(CoreError::InvalidParameter("plan output"));
        }
    }
    let mut resident = 0usize;
    let mut peak = 0;
    let mut live_tiles = 0usize;
    for task in &plan.tasks {
        plan.request.cancel.check()?;
        let metadata = 4096 + live_tiles * 512;
        let partition = if s.backend.is_some() && s.config.preference != BackendPreference::Cpu {
            std::mem::size_of::<TileTask>()
                + task.dependencies.capacity() * std::mem::size_of::<TileDependency>()
                + task.inputs.capacity() * std::mem::size_of::<InputBinding>()
                + task.dependency_spans.capacity() * std::mem::size_of::<DependencySpan>()
                + task.strips.capacity() * std::mem::size_of::<TileStrip>()
                + 1024
        } else {
            0
        };
        peak = peak.max(
            resident
                .checked_add(task.peak_bytes)
                .and_then(|n| n.checked_add(metadata + partition))
                .ok_or(CoreError::SizeOverflow)?,
        );
        live_tiles += 1;
        resident = resident
            .checked_add(task.output_bytes)
            .ok_or(CoreError::SizeOverflow)?;
        for d in &task.dependencies {
            let count = uses.get_mut(&d.key).expect("planned dependency");
            *count -= 1;
            if *count == 0 && !plan.outputs.iter().any(|(key, _)| *key == d.key) {
                resident -= 256 * 256 * usize::from(d.channels) * 4;
                live_tiles -= 1;
            }
        }
    }
    let scratch = plan.tasks.iter().map(task_scratch_bytes).max().unwrap_or(0);
    drop(s.resources.scratch.reserve(scratch)?);
    match s.pool.reserve(peak) {
        Ok(guard) => drop(guard),
        Err(_) => {
            // Unpinned cache entries are expendable; caller-retained tiles keep
            // their allocation charge and still participate in admission.
            s.cache
                .lock()
                .map_err(|_| CoreError::InvalidParameter("cache"))?
                .clear();
            drop(s.pool.reserve(peak)?);
        }
    }
    Ok(())
}
fn reconstruction_footprint(
    forward: Homography,
    sampling: crate::ops::Sampling,
    bounds: RectI,
    extent: RectI,
    cancel: &CancelToken,
    limits: &ResourceLimits,
) -> Result<Option<RectI>, CoreError> {
    let sampler = crate::ops::spatial::Reconstruction::new(forward, sampling)?;
    let (mut x0, mut y0, mut x1, mut y1) = (
        extent.x + extent.width as i64,
        extent.y + extent.height as i64,
        extent.x,
        extent.y,
    );
    for y in bounds.y..bounds.y + bounds.height as i64 {
        cancel.check()?;
        for x in bounds.x..bounds.x + bounds.width as i64 {
            if x.rem_euclid(64) == 0 {
                cancel.check()?;
            }
            if let Some(s) = sampler.support(x as f64 + 0.5, y as f64 + 0.5)? {
                s.check_work(limits)?;
                let (left, top, right, bottom) = (
                    s.x0.max(extent.x),
                    s.y0.max(extent.y),
                    s.x1.min(extent.x + extent.width as i64),
                    s.y1.min(extent.y + extent.height as i64),
                );
                if left < right && top < bottom {
                    x0 = x0.min(left);
                    y0 = y0.min(top);
                    x1 = x1.max(right);
                    y1 = y1.max(bottom);
                }
            }
        }
    }
    Ok(if x0 < x1 && y0 < y1 {
        Some(RectI {
            x: x0,
            y: y0,
            width: (x1 - x0) as u32,
            height: (y1 - y0) as u32,
        })
    } else {
        None
    })
}
fn execute(s: &Shared, request: RenderRequest) -> Result<RenderResult, RenderError> {
    request.cancel.check()?;
    let plan = dependency_plan(request)?;
    execute_plan(s, plan)
}
fn execute_plan(s: &Shared, plan: RenderPlan) -> Result<RenderResult, RenderError> {
    execute_plan_channels(s, plan, 4)
}
fn load_source_from(
    sources: &Arc<SourceStore>,
    pool: &ResourcePool,
    scratch: &ResourcePool,
    limits: &ResourceLimits,
    input: &InputBinding,
) -> Result<Arc<LinearTile>, CoreError> {
    let record = sources.record(input.source)?;
    let (width, height) = tile_extent(record.width(), record.height(), input.coord)?;
    if input.coord.mip != 0 {
        return Err(CoreError::InvalidParameter("authoritative mip"));
    }
    let output = pool.reserve(256 * 256 * usize::from(record.channels()) * 4)?;
    let _scratch = scratch.reserve(2 * 1_048_592)?;
    let mut bytes = Vec::new();
    sources
        .blobs()
        .open(input.blob)?
        .take(1_048_593)
        .read_to_end(&mut bytes)
        .map_err(|_| CoreError::StorageFailure(StorageError::Io))?;
    if ContentHash::bytes(&bytes) != input.blob {
        return Err(CoreError::StorageFailure(StorageError::Corrupt));
    }
    let tile = LinearTile::decode(&bytes, limits)?.reserved(output)?;
    if (tile.width(), tile.height(), tile.channels()) != (width, height, record.channels()) {
        return Err(CoreError::InvalidParameter("tile extent/domain"));
    }
    Ok(Arc::new(tile))
}

fn execute_plan_channels(
    s: &Shared,
    plan: RenderPlan,
    output_channels: u8,
) -> Result<RenderResult, RenderError> {
    // Check the entire plan before any backend call. Each dispatched task then
    // owns prepaid scratch capacity, consumed by its CPU/decode allocations.
    let _execution_metadata = s.pool.reserve(
        plan.tasks
            .len()
            .checked_mul(1024)
            .ok_or(CoreError::SizeOverflow)?
            + 4096,
    )?;
    preflight(s, &plan, output_channels)?;
    if s.config.preference == BackendPreference::Gpu {
        let backend = s.backend.as_ref().ok_or(RenderError::BackendUnavailable)?;
        let cap = backend.capabilities();
        for task in &plan.tasks {
            if cap.max_tile_bytes < task.output_bytes
                || !cap.kernels.contains(&(task.kernel, task.version))
            {
                return Err(RenderError::UnsupportedKernel(task.kernel));
            }
        }
        drop(
            s.resources.gpu.reserve(
                plan.tasks
                    .iter()
                    .map(|t| t.gpu_peak_bytes)
                    .max()
                    .unwrap_or(0),
            )?,
        );
    }
    let mut tiles = vec![];
    let mut generation = None;
    let mut fallback = false;
    let mut backend_lost = false;
    if s.config.preference != BackendPreference::Cpu {
        if let Some(backend) = s.backend.as_ref() {
            let plan_ctx = PlanContext::new(s, &plan.request);
            match backend.execute_plan(&plan, &plan_ctx) {
                Some(Ok(rendered)) => {
                    if rendered.tiles.len() == plan.outputs.len()
                        && rendered
                            .tiles
                            .iter()
                            .zip(&plan.outputs)
                            .all(|((h, c, _), (eh, ec))| h == eh && c == ec)
                    {
                        let capacity = (s.config.cpu_resident / (8 * 1_048_576)).clamp(1, 256);
                        let mut cache = s
                            .cache
                            .lock()
                            .map_err(|_| CoreError::InvalidParameter("cache"))?;
                        for (hash, coord, tile) in rendered.tiles {
                            tile.admit_in(&s.pool)?;
                            while cache.len() >= capacity {
                                cache.pop_front();
                            }
                            cache.push_back((hash, tile.clone()));
                            tiles.push((coord, tile));
                        }
                        drop(cache);
                        let r = plan.request;
                        r.cancel.check()?;
                        let count = tiles.len();
                        return Ok(RenderResult {
                            document: r.snapshot.document,
                            revision: r.snapshot.revision,
                            preview: r.preview,
                            view_epoch: r.view_epoch,
                            state: r.snapshot.state_id,
                            roi: r.roi,
                            mip: r.mip,
                            quality: r.quality,
                            colour: r.colour.hash(),
                            pixels: TileSet {
                                tiles,
                                _snapshot: r.snapshot,
                            },
                            stats: RenderStats {
                                tiles: count,
                                resident_peak: s.pool.peak(),
                                backend_generation: Some(rendered.generation),
                                cpu_fallback: false,
                            },
                        });
                    }
                    if s.config.preference == BackendPreference::Gpu {
                        return Err(
                            CoreError::InvalidParameter("backend plan output mismatch").into()
                        );
                    }
                    fallback = true;
                }
                Some(Err(err))
                    if s.config.preference == BackendPreference::Auto
                        && matches!(
                            err,
                            RenderError::DeviceLost
                                | RenderError::OutOfMemory
                                | RenderError::UnsupportedKernel(_)
                        ) =>
                {
                    fallback = true;
                    if matches!(err, RenderError::DeviceLost) {
                        backend_lost = true;
                    }
                }
                Some(Err(err)) => return Err(err),
                None => {}
            }
        }
    }
    let mut resolved = BTreeMap::new();
    let mut remaining = BTreeMap::<ContentHash, usize>::new();
    for task in &plan.tasks {
        for input in &task.dependencies {
            *remaining.entry(input.key).or_default() += 1;
        }
    }
    for task in &plan.tasks {
        plan.request.cancel.check()?;
        let cached = {
            let mut cache = s
                .cache
                .lock()
                .map_err(|_| CoreError::InvalidParameter("cache"))?;
            cache
                .iter()
                .position(|(key, _)| *key == task.output)
                .and_then(|at| {
                    let entry = cache.remove(at)?;
                    let tile = entry.1.clone();
                    cache.push_back(entry);
                    Some(tile)
                })
        };
        let tile = if let Some(tile) = cached {
            tile
        } else {
            // Evict retained cache owners before reserving the next task peak.
            let capacity = (s.config.cpu_resident / (8 * 1_048_576)).clamp(1, 256);
            {
                let mut cache = s
                    .cache
                    .lock()
                    .map_err(|_| CoreError::InvalidParameter("cache"))?;
                while cache.len() >= capacity {
                    cache.pop_front();
                }
                // Count-based retention is only an upper bound. The session
                // may be smaller (notably for merge) or have other live owners.
                // Admit the same task/metadata/partition working set before
                // dispatch, shedding oldest cache owners only as needed.
                let partition = if s.backend.is_some()
                    && s.config.preference != BackendPreference::Cpu
                    && !backend_lost
                {
                    std::mem::size_of::<TileTask>()
                        + task.dependencies.capacity() * std::mem::size_of::<TileDependency>()
                        + task.inputs.capacity() * std::mem::size_of::<InputBinding>()
                        + task.dependency_spans.capacity() * std::mem::size_of::<DependencySpan>()
                        + task.strips.capacity() * std::mem::size_of::<TileStrip>()
                        + 1024
                } else {
                    0
                };
                let admission = resolved
                    .len()
                    .checked_mul(512)
                    .and_then(|n| n.checked_add(4096))
                    .and_then(|n| n.checked_add(task.peak_bytes))
                    .and_then(|n| n.checked_add(partition))
                    .ok_or(CoreError::SizeOverflow)?;
                loop {
                    match s.pool.reserve(admission) {
                        Ok(guard) => {
                            drop(guard);
                            break;
                        }
                        Err(CoreError::ResourceLimit(LimitKind::BufferBytes))
                            if !cache.is_empty() =>
                        {
                            cache.pop_front();
                        }
                        Err(error) => return Err(error.into()),
                    }
                }
            }
            let mut backend_tile = None;
            if s.config.preference != BackendPreference::Cpu && !backend_lost {
                if let Some(backend) = &s.backend {
                    let cap = backend.capabilities();
                    if cap.max_tile_bytes >= task.output_bytes
                        && cap.kernels.contains(&(task.kernel, task.version))
                    {
                        // The task partition charges every allocation to the
                        // session from creation, including retained failures.
                        let gpu_admission = s.resources.gpu.reserve(task.gpu_peak_bytes);
                        if gpu_admission.is_err() && s.config.preference == BackendPreference::Auto
                        {
                            fallback = true;
                            backend_lost = true;
                        } else {
                            let _gpu_peak = gpu_admission?;
                            let _partition = s.pool.reserve(
                                std::mem::size_of::<TileTask>()
                                    + task.dependencies.capacity()
                                        * std::mem::size_of::<TileDependency>()
                                    + task.inputs.capacity() * std::mem::size_of::<InputBinding>()
                                    + task.dependency_spans.capacity()
                                        * std::mem::size_of::<DependencySpan>()
                                    + task.strips.capacity() * std::mem::size_of::<TileStrip>()
                                    + 1024,
                            )?;
                            let partition = RenderPlan {
                                tasks: vec![task.clone()],
                                outputs: vec![(task.output, task.coord)],
                                request: plan.request.clone(),
                                _reservation: plan._reservation.clone(),
                            };
                            plan.request.cancel.check()?;
                            let context =
                                RenderContext::for_task(s, &plan.request, task, &resolved)?;
                            let result = backend.execute(&partition, &context);
                            plan.request.cancel.check()?;
                            match result {
                                Ok(output)
                                    if output.generation != cap.generation
                                        || backend.capabilities().generation != cap.generation =>
                                {
                                    if s.config.preference == BackendPreference::Gpu {
                                        return Err(RenderError::DeviceLost);
                                    }
                                    fallback = true;
                                    backend_lost = true;
                                }
                                Ok(mut output) => {
                                    if output.tiles.len() != 1 {
                                        return Err(CoreError::InvalidParameter(
                                            "backend output count",
                                        )
                                        .into());
                                    }
                                    let (key, coord, tile) = output.tiles.remove(0);
                                    if key != task.output
                                        || coord != task.coord
                                        || tile.width() != task.bounds.width
                                        || tile.height() != task.bounds.height
                                        || tile.channels() != task.output_channels
                                    {
                                        return Err(CoreError::InvalidParameter(
                                            "backend tile bounds",
                                        )
                                        .into());
                                    }
                                    context.publish(task, tile.clone())?;
                                    backend_tile = Some(tile);
                                    generation = Some(cap.generation);
                                }
                                Err(
                                    RenderError::DeviceLost
                                    | RenderError::BackendUnavailable
                                    | RenderError::UnsupportedKernel(_),
                                ) if s.config.preference == BackendPreference::Auto => {
                                    fallback = true;
                                    backend_lost = true;
                                }
                                Err(error) => return Err(error),
                            }
                        }
                    } else if s.config.preference == BackendPreference::Gpu {
                        return Err(RenderError::UnsupportedKernel(task.kernel));
                    } else {
                        fallback = true;
                    }
                } else if s.config.preference == BackendPreference::Gpu {
                    return Err(RenderError::BackendUnavailable);
                }
            }
            let tile = if let Some(tile) = backend_tile {
                tile
            } else {
                let context = RenderContext::for_task(s, &plan.request, task, &resolved)?;
                let tile = context.execute_cpu(task)?;
                context.publish(task, tile.clone())?;
                tile
            };
            let mut cache = s
                .cache
                .lock()
                .map_err(|_| CoreError::InvalidParameter("cache"))?;
            cache.push_back((task.output, tile.clone()));
            tile
        };
        if plan.outputs.contains(&(task.output, task.coord)) {
            tiles.push((task.coord, tile.clone()));
        }
        if remaining.get(&task.output).copied().unwrap_or(0) > 0 {
            resolved.insert(task.output, tile);
        }
        for dependency in &task.dependencies {
            let count = remaining
                .get_mut(&dependency.key)
                .expect("dependency use count");
            *count -= 1;
            if *count == 0 {
                resolved.remove(&dependency.key);
            }
        }
    }
    let r = plan.request;
    r.cancel.check()?;
    let count = tiles.len();
    Ok(RenderResult {
        document: r.snapshot.document,
        revision: r.snapshot.revision,
        preview: r.preview,
        view_epoch: r.view_epoch,
        state: r.snapshot.state_id,
        roi: r.roi,
        mip: r.mip,
        quality: r.quality,
        colour: r.colour.hash(),
        pixels: TileSet {
            tiles,
            _snapshot: r.snapshot,
        },
        stats: RenderStats {
            tiles: count,
            resident_peak: s.pool.peak(),
            backend_generation: generation,
            cpu_fallback: fallback,
        },
    })
}
pub(crate) fn cpu_bake_tile(
    snapshot: &DocumentSnapshot,
    target: BakeTarget,
    coord: TileCoord,
    cancel: &CancelToken,
    pool: &ResourcePool,
) -> Result<Arc<LinearTile>, CoreError> {
    cpu_preparation_tile(snapshot, Some(target), None, coord, cancel, pool, None)
}
impl Renderer {
    pub(crate) fn selection_tile(
        &self,
        snapshot: &DocumentSnapshot,
        target: SelectionTarget,
        coord: TileCoord,
        cancel: &CancelToken,
    ) -> Result<Arc<LinearTile>, CoreError> {
        cpu_preparation_tile(
            snapshot,
            None,
            Some(target),
            coord,
            cancel,
            &self.shared.pool,
            Some(self),
        )
    }
}
fn cpu_preparation_tile(
    snapshot: &DocumentSnapshot,
    target: Option<BakeTarget>,
    selection: Option<SelectionTarget>,
    coord: TileCoord,
    cancel: &CancelToken,
    pool: &ResourcePool,
    renderer: Option<&Renderer>,
) -> Result<Arc<LinearTile>, CoreError> {
    let roi = RectI {
        x: 0,
        y: 0,
        width: 1,
        height: 1,
    };
    let mut resources = renderer.map_or_else(
        || snapshot.sources.blobs().resources(),
        |r| r.shared.resources.clone(),
    );
    resources.cpu = pool.clone();
    let config = RendererConfig {
        preference: BackendPreference::Cpu,
        threads: 1,
        limits: renderer
            .map_or_else(ResourceLimits::default, |r| r.shared.config.limits.clone())
            .with_resources(resources.clone()),
        ..RendererConfig::default()
    };
    let shared = Shared {
        pool: pool.clone(),
        resources,
        config,
        backend: None,
        cache: Mutex::new(VecDeque::new()),
        ready: Condvar::new(),
        queue: Mutex::new(Queue {
            active_tokens: BTreeMap::new(),
            visible: VecDeque::new(),
            exports: VecDeque::new(),
            active: BTreeSet::new(),
            active_exports: 0,
            shutdown: false,
        }),
    };
    let request = RenderRequest {
        snapshot: snapshot.clone(),
        preview: None,
        view_epoch: 0,
        roi,
        mip: 0,
        purpose: RenderPurpose::Merge,
        quality: Quality::Full,
        colour: ColourPipeline::working(),
        cancel: cancel.clone(),
    };
    let metadata = pool.reserve(4096)?;
    let mut builder = DagBuilder::new(&request, metadata, target, None, selection)?;
    let key = builder.node_tile(builder.root, coord)?;
    let plan = RenderPlan {
        tasks: builder.tasks,
        outputs: vec![(key, coord)],
        request: request.clone(),
        _reservation: Arc::new(builder.reservations),
    };
    let channels = if matches!(selection, Some(SelectionTarget::Prior)) {
        1
    } else {
        4
    };
    let result = execute_plan_channels(&shared, plan, channels).map_err(|e| match e {
        RenderError::Core(e) => e,
        _ => CoreError::UnsupportedConfiguration("CPU merge execution"),
    })?;
    result
        .pixels
        .tiles
        .into_iter()
        .next()
        .map(|(_, tile)| tile)
        .ok_or(CoreError::MissingTile(coord))
}

#[cfg(test)]
mod compositor_contract_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn selection_current_ignores_external_clip_and_keeps_own_coverage_and_operations() {
        let store = MemoryBlobStore::memory(64 << 20).unwrap();
        let limits = ResourceLimits::default().with_resources(store.resources());
        let cancel = CancelToken::default();
        let mut records = vec![];
        for pixels in [vec![0.; 4], vec![0.1, 0.1, 0.1, 1.]] {
            records.push(
                stage_frame(
                    &LinearFrame::new(1, 1, pixels, &limits).unwrap(),
                    None,
                    "selection witness".into(),
                    &store,
                    &cancel,
                )
                .unwrap(),
            );
        }
        let mask = LinearTile::mask_rows(
            1,
            1,
            |_, _| Ok(0.5),
            store.resources().cpu.reserve(262144).unwrap(),
        )
        .unwrap();
        let bytes = mask.encode();
        let hash = store
            .put(
                BlobKind::LinearPixels,
                &mut std::io::Cursor::new(&bytes),
                bytes.len() as u64,
                &cancel,
            )
            .unwrap();
        let mask_record = SourceRecord::new(
            None,
            1,
            1,
            1,
            vec![TileEntry {
                coord: TileCoord { x: 0, y: 0, mip: 0 },
                hash,
                width: 1,
                height: 1,
                channels: 1,
                byte_length: bytes.len() as u32,
            }],
            "selection own mask".into(),
        )
        .unwrap();
        let base = Layer::raster("transparent base".into(), records[0].id());
        let mut current = Layer::raster("current".into(), records[1].id());
        current.mask = Some(MaskRef {
            source: mask_record.id(),
            mask_to_owner: Homography::default(),
            enabled: true,
        });
        records.push(mask_record);
        current.clipped_to = Some(base.id);
        current.opacity = 0.5;
        current.blend = BlendMode::Multiply;
        if let LayerKind::Raster { ops, .. } = &mut current.kind {
            ops.push(Operation::new(crate::ops::OperationKind::Exposure { ev: 1. }).unwrap());
        }
        let id = current.id;
        let sources = Arc::new(SourceStore::new(records, store.shared()).unwrap());
        let state = DocumentState::new(
            CanvasSpec::new(1, 1).unwrap(),
            vec![base.id, id],
            vec![base, current],
            None,
            Default::default(),
            Default::default(),
            &sources,
        )
        .unwrap();
        let d = Document::new(state, sources, Default::default()).unwrap();
        let renderer = Renderer::new(
            RendererConfig {
                limits,
                threads: 1,
                preference: BackendPreference::Cpu,
                ..Default::default()
            },
            store.shared(),
            None,
        )
        .unwrap();
        let coord = TileCoord { x: 0, y: 0, mip: 0 };
        let isolated = renderer
            .selection_tile(&d.snapshot(), SelectionTarget::Current(id), coord, &cancel)
            .unwrap();
        let merged = renderer
            .selection_tile(&d.snapshot(), SelectionTarget::Merged, coord, &cancel)
            .unwrap();
        let raw = renderer
            .selection_tile(&d.snapshot(), SelectionTarget::Raw(id), coord, &cancel)
            .unwrap();
        assert_eq!(raw.sample(0, 0), &[0.1, 0.1, 0.1, 1.]);
        assert_eq!(isolated.sample(0, 0), &[0.2, 0.2, 0.2, 0.25]);
        assert_eq!(merged.sample(0, 0), &[0.; 4]);
    }

    struct Backend(Arc<AtomicUsize>);
    impl RenderBackend for Backend {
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
        fn execute(&self, _: &RenderPlan, _: &RenderContext) -> Result<RenderedTiles, RenderError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Err(RenderError::DeviceLost)
        }
    }

    #[test]
    fn malformed_complete_task3_plans_fail_before_dispatch() {
        let store = MemoryBlobStore::memory(64 << 20).unwrap();
        let frame = LinearFrame::new(1, 1, vec![1.; 4], &ResourceLimits::default()).unwrap();
        let record = stage_frame(
            &frame,
            None,
            "contract".into(),
            &store,
            &CancelToken::default(),
        )
        .unwrap();
        let source = record.id();
        let sources = Arc::new(SourceStore::new(vec![record], store.shared()).unwrap());
        let mut layer = Layer::raster("covered".into(), source);
        layer.opacity = 0.5;
        let state = DocumentState::new(
            CanvasSpec::new(1, 1).unwrap(),
            vec![layer.id],
            vec![layer],
            None,
            ProfileSet::default(),
            Metadata::default(),
            &sources,
        )
        .unwrap();
        let doc = Document::new(state, sources, HistoryLimits::default()).unwrap();
        let request = RenderRequest {
            snapshot: doc.snapshot(),
            preview: None,
            view_epoch: 0,
            roi: RectI {
                x: 0,
                y: 0,
                width: 1,
                height: 1,
            },
            mip: 0,
            purpose: RenderPurpose::Export,
            quality: Quality::Full,
            colour: ColourPipeline::working(),
            cancel: CancelToken::default(),
        };
        let calls = Arc::new(AtomicUsize::new(0));
        let renderer = Renderer::new(
            RendererConfig {
                threads: 1,
                preference: BackendPreference::Gpu,
                ..Default::default()
            },
            store.shared(),
            Some(Arc::new(Backend(calls.clone()))),
        )
        .unwrap();
        for mode in 0..12 {
            let mut plan = dependency_plan(request.clone()).unwrap();
            let last = plan.tasks.len() - 1;
            let task = &mut plan.tasks[last];
            match mode {
                0 => task.version = 2,
                1 => task.domain.extent.x = i64::MIN,
                2 => task.dependency_spans[0].first = usize::MAX,
                3 => task.dependency_spans[0].role = InputRole::Mask,
                4 => task.dependencies[0].channels = 1,
                5 => task.dependencies[0].coord.x = u32::MAX,
                6 => task.output_channels = 1,
                7 => task.output = ContentHash([0; 32]),
                8 => {
                    task.stage = TileStage::Composite {
                        blend: BlendMode::Normal,
                    }
                }
                9 => plan.tasks.swap(0, last),
                10 => plan.outputs[0].0 = ContentHash([0; 32]),
                _ => task.id = u64::MAX,
            }
            assert!(
                execute_plan(&renderer.shared, plan).is_err(),
                "forgery {mode}"
            );
            assert_eq!(calls.load(Ordering::SeqCst), 0);
        }
    }
}
