//! Persistent Vulkan compute edit engine with VRAM tile caching and single-submit
//! whole-plan execution (both full linear tile readback and direct RGBA8 viewport packing).
use crate::{
    adapter::{block_on, VulkanDevice},
    readback::with_mapped_bytes,
};
use bytemuck::{Pod, Zeroable};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    num::NonZeroU64,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use visualysium_core::{
    ops::{
        curve_spline_table, reconstruction_inverse, temperature_matrix, LutDomain, OperationKind,
        Sampling,
    },
    BackendCapabilities, BlendMode, ContentHash, CoreError, InputRole, KernelKind, PlanContext,
    RectI, RenderBackend, RenderContext, RenderError, RenderPlan, RenderedDisplay, RenderedTiles,
    TileDependency, TileStage, TileTask,
};

const RGBA_TILE_BYTES: u64 = 256 * 256 * 4 * 4; // 1 MiB
const MASK_TILE_BYTES: u64 = 256 * 256 * 4; // 256 KiB
const DEFAULT_VRAM_CACHE_BYTES: usize = 512 * 1024 * 1024; // 512 MiB working tile cache
const MAX_POOLED_BUFFERS: usize = 32;
const WORKGROUP: u32 = 16;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct PointwiseUniform {
    width: u32,
    height: u32,
    op: u32,
    flags: u32,
    v0: [f32; 4],
    v1: [f32; 4],
    v2: [f32; 4],
    v3: [f32; 4],
    v4: [f32; 4],
    v5: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct StitchUniform {
    tile_w: u32,
    tile_h: u32,
    dst_x: u32,
    dst_y: u32,
    region_w: u32,
    region_h: u32,
    _pad0: u32,
    _pad1: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct SpatialUniform {
    out_w: u32,
    out_h: u32,
    region_w: u32,
    region_h: u32,
    out_x: i32,
    out_y: i32,
    region_x: i32,
    region_y: i32,
    extent_x: i32,
    extent_y: i32,
    extent_x1: i32,
    extent_y1: i32,
    radius: i32,
    mode: u32,
    exact: u32,
    _pad: u32,
    f0: [f32; 4],
    f1: [f32; 4],
    f2: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct BlendUniform {
    width: u32,
    height: u32,
    stage: u32,
    blend_mode: u32,
    opacity: f32,
    has_mask: u32,
    _pad0: u32,
    _pad1: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct MipUniform {
    out_w: u32,
    out_h: u32,
    tile_x: u32,
    tile_y: u32,
    canvas_w: u32,
    canvas_h: u32,
    scale: u32,
    _pad: u32,
    child_dims: [[u32; 4]; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct PackUniform {
    copy_w: u32,
    copy_h: u32,
    src_x0: u32,
    src_y0: u32,
    dst_x0: u32,
    dst_y0: u32,
    viewport_w: u32,
    bgra: u32,
}

struct CachedTile {
    buffer: Arc<wgpu::Buffer>,
    channels: u8,
    bytes: usize,
}

struct DisplayBuffers {
    width: u32,
    height: u32,
    gpu: wgpu::Buffer,
    readback: wgpu::Buffer,
}

struct EngineState {
    cache: HashMap<ContentHash, CachedTile>,
    lru: VecDeque<ContentHash>,
    cached_bytes: usize,
    max_cache_bytes: usize,
    free_rgba: Vec<Arc<wgpu::Buffer>>,
    free_mask: Vec<Arc<wgpu::Buffer>>,
    scratch_region: Option<(Arc<wgpu::Buffer>, u64)>,
    scratch_tmp: Option<(Arc<wgpu::Buffer>, u64)>,
    uniform_slab: Option<(Arc<wgpu::Buffer>, u64)>,
    display: Option<DisplayBuffers>,
    generation: u64,
}

impl EngineState {
    fn new(max_cache_bytes: usize) -> Self {
        Self {
            cache: HashMap::new(),
            lru: VecDeque::new(),
            cached_bytes: 0,
            max_cache_bytes,
            free_rgba: Vec::new(),
            free_mask: Vec::new(),
            scratch_region: None,
            scratch_tmp: None,
            uniform_slab: None,
            display: None,
            generation: 1,
        }
    }

    fn get_cached(&mut self, key: &ContentHash) -> Option<Arc<wgpu::Buffer>> {
        self.cache.get(key).map(|entry| entry.buffer.clone())
    }

    fn release_tile_buffer(&mut self, channels: u8, buffer: Arc<wgpu::Buffer>) {
        let pool = if channels == 4 {
            &mut self.free_rgba
        } else {
            &mut self.free_mask
        };
        if pool.len() < MAX_POOLED_BUFFERS {
            pool.push(buffer);
        }
    }

    fn ensure_scratch_region(
        &mut self,
        device: &wgpu::Device,
        min_bytes: u64,
    ) -> Arc<wgpu::Buffer> {
        if let Some((buf, cap)) = &self.scratch_region {
            if *cap >= min_bytes {
                return buf.clone();
            }
        }
        let alloc = min_bytes.next_power_of_two().max(4 * 1024 * 1024);
        let buf = Arc::new(device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("spatial_region_scratch"),
            size: alloc,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        }));
        self.scratch_region = Some((buf.clone(), alloc));
        buf
    }

    fn ensure_scratch_tmp(&mut self, device: &wgpu::Device, min_bytes: u64) -> Arc<wgpu::Buffer> {
        if let Some((buf, cap)) = &self.scratch_tmp {
            if *cap >= min_bytes {
                return buf.clone();
            }
        }
        let alloc = min_bytes.next_power_of_two().max(2 * 1024 * 1024);
        let buf = Arc::new(device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("blur_tmp_scratch"),
            size: alloc,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        }));
        self.scratch_tmp = Some((buf.clone(), alloc));
        buf
    }

    fn ensure_uniform_slab(
        &mut self,
        device: &wgpu::Device,
        min_bytes: u64,
    ) -> (Arc<wgpu::Buffer>, u64) {
        if let Some((buf, cap)) = &self.uniform_slab {
            if *cap >= min_bytes {
                return (buf.clone(), *cap);
            }
        }
        let alloc = min_bytes.next_power_of_two().max(1024 * 1024);
        let buf = Arc::new(device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("uniform_slab"),
            size: alloc,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        }));
        self.uniform_slab = Some((buf.clone(), alloc));
        (buf, alloc)
    }

    fn acquire_tile_buffer(&mut self, device: &wgpu::Device, channels: u8) -> Arc<wgpu::Buffer> {
        let pool = if channels == 4 {
            &mut self.free_rgba
        } else {
            &mut self.free_mask
        };
        if let Some(buf) = pool.pop() {
            return buf;
        }
        let size = if channels == 4 {
            RGBA_TILE_BYTES
        } else {
            MASK_TILE_BYTES
        };
        Arc::new(device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("edit_tile"),
            size,
            usage: wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::COPY_DST
                | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        }))
    }

    fn insert_cached(
        &mut self,
        key: ContentHash,
        channels: u8,
        buffer: Arc<wgpu::Buffer>,
        pinned: &HashSet<ContentHash>,
    ) {
        let bytes = if channels == 4 {
            RGBA_TILE_BYTES as usize
        } else {
            MASK_TILE_BYTES as usize
        };
        if let Some(prev) = self.cache.insert(
            key,
            CachedTile {
                buffer,
                channels,
                bytes,
            },
        ) {
            self.cached_bytes = self.cached_bytes.saturating_sub(prev.bytes);
            if let Some(pos) = self.lru.iter().position(|k| *k == key) {
                self.lru.remove(pos);
            }
        }
        self.cached_bytes += bytes;
        self.lru.push_back(key);
        self.evict_excess(pinned);
    }

    fn evict_excess(&mut self, pinned: &HashSet<ContentHash>) {
        let mut attempts = self.lru.len();
        while self.cached_bytes > self.max_cache_bytes && attempts > 0 {
            attempts -= 1;
            let Some(oldest) = self.lru.pop_front() else {
                break;
            };
            if pinned.contains(&oldest) {
                self.lru.push_back(oldest);
                continue;
            }
            if let Some(entry) = self.cache.remove(&oldest) {
                self.cached_bytes = self.cached_bytes.saturating_sub(entry.bytes);
                let pool = if entry.channels == 4 {
                    &mut self.free_rgba
                } else {
                    &mut self.free_mask
                };
                if pool.len() < MAX_POOLED_BUFFERS && Arc::strong_count(&entry.buffer) == 1 {
                    pool.push(entry.buffer);
                }
            }
        }
    }
}

struct Pipelines {
    pointwise: wgpu::ComputePipeline,
    stitch_rgba: wgpu::ComputePipeline,
    stitch_mask: wgpu::ComputePipeline,
    blur_h: wgpu::ComputePipeline,
    blur_v: wgpu::ComputePipeline,
    unsharp_v: wgpu::ComputePipeline,
    bilateral: wgpu::ComputePipeline,
    resample: wgpu::ComputePipeline,
    mask_sample: wgpu::ComputePipeline,
    blend: wgpu::ComputePipeline,
    mip: wgpu::ComputePipeline,
    pack_display: wgpu::ComputePipeline,
}

/// Persistent Vulkan compute engine implementing `visualysium_core::RenderBackend`.
pub struct VulkanEditEngine {
    gpu: VulkanDevice,
    pipelines: Pipelines,
    display_bgra: bool,
    dummy_rgba: wgpu::Buffer,
    dummy_mask: wgpu::Buffer,
    dummy_extra: wgpu::Buffer,
    dummy_weights: wgpu::Buffer,
    lost: Arc<AtomicBool>,
    out_of_memory: Arc<AtomicBool>,
    compute_elapsed_ns: AtomicU64,
    state: Mutex<EngineState>,
}

enum UniformRef {
    Slab(u64, NonZeroU64),
    Owned(wgpu::Buffer),
}

impl UniformRef {
    fn as_binding<'a>(&'a self, slab: &'a wgpu::Buffer) -> wgpu::BindingResource<'a> {
        match self {
            Self::Slab(offset, size) => wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                buffer: slab,
                offset: *offset,
                size: Some(*size),
            }),
            Self::Owned(buf) => buf.as_entire_binding(),
        }
    }
}

struct PlanScratch {
    slab: Arc<wgpu::Buffer>,
    slab_cap: u64,
    align: u64,
    uniform_cpu: Vec<u8>,
    gauss_weights: HashMap<u32, Arc<wgpu::Buffer>>,
    extra_bufs: HashMap<u64, Arc<wgpu::Buffer>>,
    transient: HashMap<ContentHash, u8>,
    ephemeral: Vec<wgpu::Buffer>,
}

impl PlanScratch {
    fn new(device: &wgpu::Device, state: &mut EngineState, estimated_slots: usize) -> Self {
        let align = u64::from(device.limits().min_uniform_buffer_offset_alignment).max(256);
        let min_bytes = (estimated_slots.max(64) as u64).saturating_mul(align);
        let (slab, slab_cap) = state.ensure_uniform_slab(device, min_bytes);
        Self {
            slab,
            slab_cap,
            align,
            uniform_cpu: Vec::with_capacity((estimated_slots.min(16_384)) * align as usize),
            gauss_weights: HashMap::new(),
            extra_bufs: HashMap::new(),
            transient: HashMap::new(),
            ephemeral: Vec::new(),
        }
    }

    fn push_uniform<T: Pod>(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        value: &T,
    ) -> UniformRef {
        let bytes = bytemuck::bytes_of(value);
        let offset = self.uniform_cpu.len() as u64;
        let padded = (bytes.len() as u64).div_ceil(self.align) * self.align;
        if offset + padded <= self.slab_cap {
            if let Some(nz) = NonZeroU64::new(bytes.len() as u64) {
                self.uniform_cpu.extend_from_slice(bytes);
                self.uniform_cpu.resize((offset + padded) as usize, 0u8);
                return UniformRef::Slab(offset, nz);
            }
        }
        let buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("uniform_overflow"),
            size: bytes.len() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        queue.write_buffer(&buf, 0, bytes);
        UniformRef::Owned(buf)
    }

    fn finish_uniform(&mut self, uref: UniformRef) {
        if let UniformRef::Owned(buf) = uref {
            self.ephemeral.push(buf);
        }
    }

    fn flush_uniforms(&self, queue: &wgpu::Queue) {
        if !self.uniform_cpu.is_empty() {
            queue.write_buffer(&self.slab, 0, &self.uniform_cpu);
        }
    }

    fn recycle_remaining(
        &mut self,
        state: &mut EngineState,
        plan_tiles: &mut HashMap<ContentHash, Arc<wgpu::Buffer>>,
    ) {
        for (hash, channels) in self.transient.drain() {
            if let Some(buf) = plan_tiles.remove(&hash) {
                state.release_tile_buffer(channels, buf);
            }
        }
    }
}

fn hash_f32_slice(slice: &[f32]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &v in slice {
        h ^= u64::from(v.to_bits());
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

impl VulkanEditEngine {
    pub fn try_new(require_hardware: bool) -> Result<Self, String> {
        Self::new_with_display_order(require_hardware, false)
    }

    /// Use premultiplied BGRA8 for viewport readback. Tile rendering stays in working colour.
    pub fn try_new_bgra8(require_hardware: bool) -> Result<Self, String> {
        Self::new_with_display_order(require_hardware, true)
    }

    fn new_with_display_order(require_hardware: bool, display_bgra: bool) -> Result<Self, String> {
        if std::env::var_os("VISUALYSIUM_FORCE_CPU")
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        {
            return Err("GPU edit engine disabled by VISUALYSIUM_FORCE_CPU".into());
        }
        let gpu = block_on(VulkanDevice::request(require_hardware))?;
        Self::with_device(gpu, DEFAULT_VRAM_CACHE_BYTES, display_bgra)
    }

    pub fn adapter_name(&self) -> &str {
        &self.gpu.info.name
    }

    pub fn is_hardware(&self) -> bool {
        self.gpu.hardware
    }

    pub fn clear_cache(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.cache.clear();
            state.lru.clear();
            state.cached_bytes = 0;
            state.free_rgba.clear();
            state.free_mask.clear();
            state.scratch_region = None;
            state.scratch_tmp = None;
            state.uniform_slab = None;
            state.display = None;
        }
    }

    fn with_device(
        gpu: VulkanDevice,
        max_cache_bytes: usize,
        display_bgra: bool,
    ) -> Result<Self, String> {
        let lost = Arc::new(AtomicBool::new(false));
        let lost_err = lost.clone();
        let out_of_memory = Arc::new(AtomicBool::new(false));
        let oom = out_of_memory.clone();
        gpu.device.on_uncaptured_error(Box::new(move |error| {
            if matches!(error, wgpu::Error::OutOfMemory { .. }) {
                oom.store(true, Ordering::Relaxed);
            } else if !oom.load(Ordering::Relaxed) {
                lost_err.store(true, Ordering::Relaxed);
            }
        }));
        let lost_dev = lost.clone();
        gpu.device.set_device_lost_callback(move |_, _| {
            lost_dev.store(true, Ordering::Relaxed);
        });

        let pipelines = compile_pipelines(&gpu.device)?;
        let dummy_rgba = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("dummy_rgba"),
            size: 16,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let dummy_mask = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("dummy_mask"),
            size: 4,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let dummy_extra = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("dummy_extra"),
            size: 16,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let dummy_weights = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("dummy_weights"),
            size: 4,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        Ok(Self {
            gpu,
            pipelines,
            display_bgra,
            dummy_rgba,
            dummy_mask,
            dummy_extra,
            dummy_weights,
            lost,
            out_of_memory,
            compute_elapsed_ns: AtomicU64::new(0),
            state: Mutex::new(EngineState::new(max_cache_bytes)),
        })
    }

    /// Most recent GPU submission through CPU readback, consumed by the serial edit lane.
    pub fn take_compute_elapsed(&self) -> Option<Duration> {
        self.compute_elapsed_ns
            .swap(0, Ordering::Relaxed)
            .checked_sub(1)
            .map(Duration::from_nanos)
    }

    fn record_compute_elapsed(&self, submitted: Instant) {
        let elapsed = u64::try_from(submitted.elapsed().as_nanos()).unwrap_or(u64::MAX);
        self.compute_elapsed_ns
            .store(elapsed.saturating_add(1), Ordering::Relaxed);
    }

    fn readback_fault(&self) -> RenderError {
        self.lost.store(true, Ordering::Relaxed);
        RenderError::DeviceLost
    }

    pub fn is_faulted(&self) -> bool {
        self.lost.load(Ordering::Relaxed)
    }

    fn check_alive(&self) -> Result<(), RenderError> {
        if self.out_of_memory.swap(false, Ordering::Relaxed) {
            Err(RenderError::OutOfMemory)
        } else if self.is_faulted() {
            Err(RenderError::DeviceLost)
        } else {
            Ok(())
        }
    }

    fn create_storage_bytes(&self, label: &str, bytes: &[u8]) -> wgpu::Buffer {
        let size = (bytes.len() as u64).max(16);
        let buf = self.gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label),
            size,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        if !bytes.is_empty() {
            self.gpu.queue.write_buffer(&buf, 0, bytes);
        }
        buf
    }

    /// Encode all tasks of `plan` into one `CommandEncoder`, populating `plan_tiles`.
    /// Returns `Ok(None)` if any task exceeds Vulkan limits and should fall back to CPU.
    fn encode_plan(
        &self,
        plan: &RenderPlan,
        ctx: &PlanContext<'_>,
        state: &mut EngineState,
        encoder: &mut wgpu::CommandEncoder,
        plan_tiles: &mut HashMap<ContentHash, Arc<wgpu::Buffer>>,
        scratch: &mut PlanScratch,
    ) -> Result<Option<()>, RenderError> {
        let device = &self.gpu.device;
        let queue = &self.gpu.queue;
        let max_binding = u64::from(device.limits().max_storage_buffer_binding_size);
        let mut pinned: HashSet<ContentHash> = HashSet::new();

        // Count downstream consumers so intermediate tiles can recycle into the tile pool
        // the instant their last consumer is encoded (avoiding thousands of vkAllocateMemory
        // calls and keeping Source/MaskSource tiles pinned in VRAM across slider drags).
        let mut remaining_uses: HashMap<ContentHash, usize> =
            HashMap::with_capacity(plan.tasks.len());
        for task in &plan.tasks {
            for dep in &task.dependencies {
                *remaining_uses.entry(dep.key).or_insert(0) += 1;
            }
        }
        for (hash, _) in &plan.outputs {
            *remaining_uses.entry(*hash).or_insert(0) += 1;
        }

        // Pre-upload any uncached Source/MaskSource tiles before compute passes begin so
        // queue.write_buffer never races with mid-frame transient buffer recycling.
        for task in &plan.tasks {
            if !matches!(task.stage, TileStage::Source | TileStage::MaskSource) {
                continue;
            }
            ctx.cancel.check()?;
            if plan_tiles.contains_key(&task.output) {
                continue;
            }
            if let Some(cached) = state.get_cached(&task.output) {
                pinned.insert(task.output);
                plan_tiles.insert(task.output, cached);
                continue;
            }
            let tile = ctx.load_source_tile(&task.inputs[0])?;
            if tile.channels() != task.output_channels
                || tile.width() != task.bounds.width
                || tile.height() != task.bounds.height
            {
                return Err(CoreError::InvalidParameter("source format/bounds").into());
            }
            let buf = state.acquire_tile_buffer(device, task.output_channels);
            queue.write_buffer(&buf, 0, bytemuck::cast_slice(tile.padded_samples()));
            pinned.insert(task.output);
            state.insert_cached(task.output, task.output_channels, buf.clone(), &pinned);
            plan_tiles.insert(task.output, buf);
        }

        for task in &plan.tasks {
            ctx.cancel.check()?;
            if plan_tiles.contains_key(&task.output) {
                continue;
            }
            if let Some(cached) = state.get_cached(&task.output) {
                pinned.insert(task.output);
                plan_tiles.insert(task.output, cached);
                continue;
            }

            let is_source = matches!(task.stage, TileStage::Source | TileStage::MaskSource);
            let out_buf = match &task.stage {
                TileStage::Source | TileStage::MaskSource => {
                    unreachable!("source tiles are pre-uploaded before compute encoding")
                }
                TileStage::Transparent => {
                    let buf = state.acquire_tile_buffer(device, task.output_channels);
                    let u = BlendUniform {
                        width: task.bounds.width,
                        height: task.bounds.height,
                        stage: 0,
                        blend_mode: 0,
                        opacity: 1.0,
                        has_mask: 0,
                        _pad0: 0,
                        _pad1: 0,
                    };
                    let uref = scratch.push_uniform(device, queue, &u);
                    let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: Some("transparent_bg"),
                        layout: &self.pipelines.blend.get_bind_group_layout(0),
                        entries: &[
                            wgpu::BindGroupEntry {
                                binding: 0,
                                resource: self.dummy_rgba.as_entire_binding(),
                            },
                            wgpu::BindGroupEntry {
                                binding: 1,
                                resource: self.dummy_rgba.as_entire_binding(),
                            },
                            wgpu::BindGroupEntry {
                                binding: 2,
                                resource: self.dummy_mask.as_entire_binding(),
                            },
                            wgpu::BindGroupEntry {
                                binding: 3,
                                resource: buf.as_entire_binding(),
                            },
                            wgpu::BindGroupEntry {
                                binding: 4,
                                resource: uref.as_binding(&scratch.slab),
                            },
                        ],
                    });
                    dispatch_2d(
                        encoder,
                        &self.pipelines.blend,
                        &bg,
                        task.bounds.width,
                        task.bounds.height,
                    );
                    scratch.finish_uniform(uref);
                    buf
                }
                TileStage::Operation(kind) => {
                    let Some(buf) = self.encode_operation(
                        task,
                        kind,
                        state,
                        encoder,
                        plan_tiles,
                        scratch,
                        max_binding,
                    )?
                    else {
                        return Ok(None);
                    };
                    buf
                }
                TileStage::SharedOperation(owner) => {
                    let Some(buf) = self.encode_operation(
                        task,
                        owner.kind(),
                        state,
                        encoder,
                        plan_tiles,
                        scratch,
                        max_binding,
                    )?
                    else {
                        return Ok(None);
                    };
                    buf
                }
                TileStage::Transform { forward, sampling } => {
                    let Some(buf) = self.encode_resample(
                        task,
                        *forward,
                        *sampling,
                        state,
                        encoder,
                        plan_tiles,
                        scratch,
                        max_binding,
                    )?
                    else {
                        return Ok(None);
                    };
                    buf
                }
                TileStage::MaskSample { forward } => {
                    let Some(buf) = self.encode_mask_sample(
                        task,
                        *forward,
                        state,
                        encoder,
                        plan_tiles,
                        scratch,
                        max_binding,
                    )?
                    else {
                        return Ok(None);
                    };
                    buf
                }
                TileStage::Mip => {
                    let buf = state.acquire_tile_buffer(device, 4);
                    let mut child_bufs: [Option<&wgpu::Buffer>; 4] = [None; 4];
                    let mut child_dims = [[0u32; 4]; 4];
                    for dep in &task.dependencies {
                        let q = (dep.coord.y % 2 * 2 + dep.coord.x % 2) as usize;
                        let Some(cbuf) = plan_tiles.get(&dep.key) else {
                            return Err(CoreError::InvalidParameter("missing mip dep").into());
                        };
                        child_bufs[q] = Some(cbuf.as_ref());
                        child_dims[q] = [dep.bounds.width, dep.bounds.height, 0, 0];
                    }
                    let scale = 1u32 << (task.coord.mip - 1);
                    let u = MipUniform {
                        out_w: task.bounds.width,
                        out_h: task.bounds.height,
                        tile_x: task.coord.x,
                        tile_y: task.coord.y,
                        canvas_w: task.parameters.canvas.width,
                        canvas_h: task.parameters.canvas.height,
                        scale,
                        _pad: 0,
                        child_dims,
                    };
                    let uref = scratch.push_uniform(device, queue, &u);
                    let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: Some("mip_bg"),
                        layout: &self.pipelines.mip.get_bind_group_layout(0),
                        entries: &[
                            wgpu::BindGroupEntry {
                                binding: 0,
                                resource: child_bufs[0]
                                    .unwrap_or(&self.dummy_rgba)
                                    .as_entire_binding(),
                            },
                            wgpu::BindGroupEntry {
                                binding: 1,
                                resource: child_bufs[1]
                                    .unwrap_or(&self.dummy_rgba)
                                    .as_entire_binding(),
                            },
                            wgpu::BindGroupEntry {
                                binding: 2,
                                resource: child_bufs[2]
                                    .unwrap_or(&self.dummy_rgba)
                                    .as_entire_binding(),
                            },
                            wgpu::BindGroupEntry {
                                binding: 3,
                                resource: child_bufs[3]
                                    .unwrap_or(&self.dummy_rgba)
                                    .as_entire_binding(),
                            },
                            wgpu::BindGroupEntry {
                                binding: 4,
                                resource: buf.as_entire_binding(),
                            },
                            wgpu::BindGroupEntry {
                                binding: 5,
                                resource: uref.as_binding(&scratch.slab),
                            },
                        ],
                    });
                    dispatch_2d(
                        encoder,
                        &self.pipelines.mip,
                        &bg,
                        task.bounds.width,
                        task.bounds.height,
                    );
                    scratch.finish_uniform(uref);
                    buf
                }
                TileStage::Coverage { opacity } => {
                    let intrinsic = role_first(task, InputRole::Intrinsic, plan_tiles)?;
                    let mask = role_opt(task, InputRole::Mask, plan_tiles);
                    self.encode_blend(
                        task,
                        1,
                        BlendMode::Normal,
                        *opacity,
                        intrinsic,
                        &self.dummy_rgba,
                        mask,
                        state,
                        encoder,
                        scratch,
                    )
                }
                TileStage::Composite { blend } => {
                    let backdrop = role_first(task, InputRole::Backdrop, plan_tiles)?;
                    let source = role_first(task, InputRole::Source, plan_tiles)?;
                    self.encode_blend(
                        task, 2, *blend, 1.0, backdrop, source, None, state, encoder, scratch,
                    )
                }
                TileStage::ClipColour { blend } => {
                    let intrinsic = role_first(task, InputRole::Intrinsic, plan_tiles)?;
                    let source = role_first(task, InputRole::Source, plan_tiles)?;
                    self.encode_blend(
                        task, 3, *blend, 1.0, intrinsic, source, None, state, encoder, scratch,
                    )
                }
                TileStage::AdjustmentFinish { coverage_opacity } => {
                    let backdrop = role_first(task, InputRole::Backdrop, plan_tiles)?;
                    let adjusted = role_first(task, InputRole::Adjusted, plan_tiles)?;
                    let mask = role_opt(task, InputRole::Mask, plan_tiles);
                    self.encode_blend(
                        task,
                        4,
                        BlendMode::Normal,
                        *coverage_opacity,
                        backdrop,
                        adjusted,
                        mask,
                        state,
                        encoder,
                        scratch,
                    )
                }
                TileStage::ClipAdjustmentFinish { coverage_opacity } => {
                    let intrinsic = role_first(task, InputRole::Intrinsic, plan_tiles)?;
                    let adjusted = role_first(task, InputRole::Adjusted, plan_tiles)?;
                    let mask = role_opt(task, InputRole::Mask, plan_tiles);
                    self.encode_blend(
                        task,
                        4,
                        BlendMode::Normal,
                        *coverage_opacity,
                        intrinsic,
                        adjusted,
                        mask,
                        state,
                        encoder,
                        scratch,
                    )
                }
            };

            if is_source {
                pinned.insert(task.output);
                state.insert_cached(task.output, task.output_channels, out_buf.clone(), &pinned);
            } else {
                scratch.transient.insert(task.output, task.output_channels);
            }
            plan_tiles.insert(task.output, out_buf);

            // Recycle any transient dependency whose final consumer has now been encoded.
            for dep in &task.dependencies {
                if let Some(left) = remaining_uses.get_mut(&dep.key) {
                    *left = left.saturating_sub(1);
                    if *left == 0 {
                        if let Some(channels) = scratch.transient.remove(&dep.key) {
                            if let Some(buf) = plan_tiles.remove(&dep.key) {
                                state.release_tile_buffer(channels, buf);
                            }
                        }
                    }
                }
            }
        }
        Ok(Some(()))
    }

    #[allow(clippy::too_many_arguments)]
    fn encode_blend(
        &self,
        task: &TileTask,
        stage: u32,
        blend: BlendMode,
        opacity: f32,
        in_a: &wgpu::Buffer,
        in_b: &wgpu::Buffer,
        mask: Option<&wgpu::Buffer>,
        state: &mut EngineState,
        encoder: &mut wgpu::CommandEncoder,
        scratch: &mut PlanScratch,
    ) -> Arc<wgpu::Buffer> {
        let device = &self.gpu.device;
        let queue = &self.gpu.queue;
        let out_buf = state.acquire_tile_buffer(device, 4);
        let u = BlendUniform {
            width: task.bounds.width,
            height: task.bounds.height,
            stage,
            blend_mode: blend_mode_code(blend),
            opacity,
            has_mask: u32::from(mask.is_some()),
            _pad0: 0,
            _pad1: 0,
        };
        let uref = scratch.push_uniform(device, queue, &u);
        let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("blend_bg"),
            layout: &self.pipelines.blend.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: in_a.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: in_b.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: mask.unwrap_or(&self.dummy_mask).as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: out_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: uref.as_binding(&scratch.slab),
                },
            ],
        });
        dispatch_2d(
            encoder,
            &self.pipelines.blend,
            &bg,
            task.bounds.width,
            task.bounds.height,
        );
        scratch.finish_uniform(uref);
        out_buf
    }

    #[allow(clippy::too_many_arguments)]
    fn encode_operation(
        &self,
        task: &TileTask,
        kind: &OperationKind,
        state: &mut EngineState,
        encoder: &mut wgpu::CommandEncoder,
        plan_tiles: &HashMap<ContentHash, Arc<wgpu::Buffer>>,
        scratch: &mut PlanScratch,
        max_binding: u64,
    ) -> Result<Option<Arc<wgpu::Buffer>>, RenderError> {
        kind.validate()?;
        match kind {
            OperationKind::GaussianBlur { sigma_px } => {
                if *sigma_px == 0.0 {
                    let src = role_first(task, InputRole::Prefix, plan_tiles)?;
                    let out = state.acquire_tile_buffer(&self.gpu.device, 4);
                    encoder.copy_buffer_to_buffer(src, 0, &out, 0, RGBA_TILE_BYTES);
                    return Ok(Some(out));
                }
                return self.encode_gaussian_or_unsharp(
                    task,
                    *sigma_px,
                    None,
                    state,
                    encoder,
                    plan_tiles,
                    scratch,
                    max_binding,
                );
            }
            OperationKind::Unsharp {
                sigma_px,
                amount,
                threshold,
            } => {
                return self.encode_gaussian_or_unsharp(
                    task,
                    *sigma_px,
                    Some((*amount, *threshold)),
                    state,
                    encoder,
                    plan_tiles,
                    scratch,
                    max_binding,
                );
            }
            OperationKind::BilateralDenoise {
                spatial_px,
                range,
                strength,
            } => {
                return self.encode_bilateral(
                    task,
                    *spatial_px,
                    *range,
                    *strength,
                    state,
                    encoder,
                    plan_tiles,
                    scratch,
                    max_binding,
                );
            }
            OperationKind::Resample {
                transform,
                sampling,
            } => {
                return self.encode_resample(
                    task,
                    *transform,
                    *sampling,
                    state,
                    encoder,
                    plan_tiles,
                    scratch,
                    max_binding,
                );
            }
            _ => {}
        }

        // Pointwise (and Vignette) operations: 1 input tile -> 1 output tile.
        let src = role_first(task, InputRole::Prefix, plan_tiles)?;
        let mut u = PointwiseUniform {
            width: task.bounds.width,
            height: task.bounds.height,
            op: 0,
            flags: 0,
            v0: [0.0; 4],
            v1: [0.0; 4],
            v2: [0.0; 4],
            v3: [0.0; 4],
            v4: [0.0; 4],
            v5: [0.0; 4],
        };
        let mut extra_buf: Option<Arc<wgpu::Buffer>> = None;

        match kind {
            OperationKind::Exposure { ev } => {
                u.op = 0;
                u.v0[0] = *ev;
            }
            OperationKind::BlackWhite { black, white } => {
                u.op = 1;
                u.v0 = [*black, *white, 0.0, 0.0];
            }
            OperationKind::ShadowHighlight {
                shadow_ev,
                highlight_ev,
            } => {
                u.op = 2;
                u.v0 = [*shadow_ev, *highlight_ev, 0.0, 0.0];
            }
            OperationKind::TemperatureTint {
                kelvin,
                tint,
                baseline_kelvin,
                baseline_tint,
            } => {
                u.op = 3;
                let m = temperature_matrix(*kelvin, *tint, *baseline_kelvin, *baseline_tint)?;
                u.v0 = [m[0][0], m[0][1], m[0][2], 0.0];
                u.v1 = [m[1][0], m[1][1], m[1][2], 0.0];
                u.v2 = [m[2][0], m[2][1], m[2][2], 0.0];
            }
            OperationKind::RgbGain { gains } => {
                u.op = 4;
                u.v0 = [gains[0], gains[1], gains[2], 0.0];
            }
            OperationKind::Brightness { amount } => {
                u.op = 5;
                u.v0[0] = *amount;
            }
            OperationKind::Contrast { gain } => {
                u.op = 6;
                u.v0[0] = *gain;
            }
            OperationKind::Gamma { gamma } => {
                u.op = 7;
                u.v0[0] = *gamma;
            }
            OperationKind::HueSaturation {
                degrees,
                saturation,
            } => {
                u.op = 8;
                u.v0 = [*degrees, *saturation, 0.0, 0.0];
            }
            OperationKind::Vibrance { amount } => {
                u.op = 9;
                u.v0[0] = *amount;
            }
            OperationKind::Levels { channels } => {
                u.op = 10;
                let mut table = Vec::with_capacity(8);
                for ch in channels {
                    table.push([ch.input_black, ch.input_white, ch.gamma, ch.output_black]);
                    table.push([ch.output_white, 0.0, 0.0, 0.0]);
                }
                let raw: &[f32] = bytemuck::cast_slice(&table);
                let key = hash_f32_slice(raw) ^ 0x1010_0001;
                let buf = scratch
                    .extra_bufs
                    .entry(key)
                    .or_insert_with(|| {
                        Arc::new(
                            self.create_storage_bytes("levels_extra", bytemuck::cast_slice(&table)),
                        )
                    })
                    .clone();
                extra_buf = Some(buf);
            }
            OperationKind::Curves { scopes } => {
                u.op = 11;
                let mut table: Vec<[f32; 4]> = vec![[0.0; 4]; 12];
                for (i, curve) in scopes.iter().flatten().enumerate() {
                    let (nodes, slopes) = curve_spline_table(curve);
                    let offset = table.len() as f32;
                    let count = nodes.len() as f32;
                    table[i] = [offset, count, 0.0, 0.0];
                    for (node, slope) in nodes.into_iter().zip(slopes) {
                        table.push([node[0], node[1], slope, 0.0]);
                    }
                }
                let raw: &[f32] = bytemuck::cast_slice(&table);
                let key = hash_f32_slice(raw) ^ 0x1111_0001;
                let buf = scratch
                    .extra_bufs
                    .entry(key)
                    .or_insert_with(|| {
                        Arc::new(
                            self.create_storage_bytes("curves_extra", bytemuck::cast_slice(&table)),
                        )
                    })
                    .clone();
                extra_buf = Some(buf);
            }
            OperationKind::CubeLut {
                edge,
                shaper,
                entries,
                min,
                max,
                domain,
            } => {
                u.op = 12;
                u.flags = u32::from(matches!(domain, LutDomain::ExtendedDisplay));
                let shaper_len = shaper.as_ref().map_or(0, Vec::len);
                u.v0 = [min[0], min[1], min[2], f32::from(*edge)];
                u.v1 = [max[0], max[1], max[2], shaper_len as f32];
                let total = shaper_len + entries.len();
                if (total as u64) * 16 > max_binding {
                    return Ok(None);
                }
                let mut table = Vec::with_capacity(total);
                if let Some(s) = shaper {
                    for p in s {
                        table.push([p[0], p[1], p[2], 0.0]);
                    }
                }
                for p in entries {
                    table.push([p[0], p[1], p[2], 0.0]);
                }
                let raw: &[f32] = bytemuck::cast_slice(&table);
                let key = hash_f32_slice(raw) ^ 0x2222_0002;
                let buf = scratch
                    .extra_bufs
                    .entry(key)
                    .or_insert_with(|| {
                        Arc::new(
                            self.create_storage_bytes("lut_extra", bytemuck::cast_slice(&table)),
                        )
                    })
                    .clone();
                extra_buf = Some(buf);
            }
            OperationKind::Vignette {
                center,
                radii,
                softness,
                ev,
            } => {
                u.op = 13;
                let m = task.domain.to_document.matrix();
                u.v0 = [m[0] as f32, m[1] as f32, m[2] as f32, task.bounds.x as f32];
                u.v1 = [m[3] as f32, m[4] as f32, m[5] as f32, task.bounds.y as f32];
                u.v2 = [
                    m[6] as f32,
                    m[7] as f32,
                    m[8] as f32,
                    task.parameters.canvas.width as f32,
                ];
                u.v3 = [center[0], center[1], radii[0], radii[1]];
                u.v4 = [*softness, *ev, task.parameters.canvas.height as f32, 0.0];
            }
            OperationKind::GaussianBlur { .. }
            | OperationKind::Unsharp { .. }
            | OperationKind::BilateralDenoise { .. }
            | OperationKind::Resample { .. } => unreachable!(),
        }

        let device = &self.gpu.device;
        let queue = &self.gpu.queue;
        let out_buf = state.acquire_tile_buffer(device, 4);
        let uref = scratch.push_uniform(device, queue, &u);
        let extra_ref: &wgpu::Buffer = extra_buf.as_deref().unwrap_or(&self.dummy_extra);
        let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("pointwise_bg"),
            layout: &self.pipelines.pointwise.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: src.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: out_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: uref.as_binding(&scratch.slab),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: extra_ref.as_entire_binding(),
                },
            ],
        });
        dispatch_2d(
            encoder,
            &self.pipelines.pointwise,
            &bg,
            task.bounds.width,
            task.bounds.height,
        );
        scratch.finish_uniform(uref);
        Ok(Some(out_buf))
    }

    /// Stitch dependency tiles into a reusable contiguous VRAM region scratch buffer.
    #[allow(clippy::too_many_arguments)]
    fn stitch_region(
        &self,
        deps: &[TileDependency],
        channels: u8,
        state: &mut EngineState,
        plan_tiles: &HashMap<ContentHash, Arc<wgpu::Buffer>>,
        encoder: &mut wgpu::CommandEncoder,
        scratch: &mut PlanScratch,
        max_binding: u64,
    ) -> Result<Option<(RectI, Arc<wgpu::Buffer>)>, RenderError> {
        let mut x0 = i64::MAX;
        let mut y0 = i64::MAX;
        let mut x1 = i64::MIN;
        let mut y1 = i64::MIN;
        for d in deps {
            x0 = x0.min(d.bounds.x);
            y0 = y0.min(d.bounds.y);
            x1 = x1.max(d.bounds.x + i64::from(d.bounds.width));
            y1 = y1.max(d.bounds.y + i64::from(d.bounds.height));
        }
        let Ok(rw) = u32::try_from(x1 - x0) else {
            return Ok(None);
        };
        let Ok(rh) = u32::try_from(y1 - y0) else {
            return Ok(None);
        };
        let pixel_bytes = if channels == 4 { 16u64 } else { 4u64 };
        let Some(region_bytes) = u64::from(rw)
            .checked_mul(u64::from(rh))
            .and_then(|n| n.checked_mul(pixel_bytes))
        else {
            return Ok(None);
        };
        if region_bytes == 0 || region_bytes > max_binding {
            return Ok(None);
        }
        let device = &self.gpu.device;
        let queue = &self.gpu.queue;
        let region_buf = state.ensure_scratch_region(device, region_bytes);
        let pipeline = if channels == 4 {
            &self.pipelines.stitch_rgba
        } else {
            &self.pipelines.stitch_mask
        };
        for d in deps {
            let Some(src) = plan_tiles.get(&d.key) else {
                return Err(CoreError::InvalidParameter("missing spatial dep").into());
            };
            let u = StitchUniform {
                tile_w: d.bounds.width,
                tile_h: d.bounds.height,
                dst_x: (d.bounds.x - x0) as u32,
                dst_y: (d.bounds.y - y0) as u32,
                region_w: rw,
                region_h: rh,
                _pad0: 0,
                _pad1: 0,
            };
            let uref = scratch.push_uniform(device, queue, &u);
            let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("stitch_bg"),
                layout: &pipeline.get_bind_group_layout(0),
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: src.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: region_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: uref.as_binding(&scratch.slab),
                    },
                ],
            });
            dispatch_2d(encoder, pipeline, &bg, d.bounds.width, d.bounds.height);
            scratch.finish_uniform(uref);
        }
        Ok(Some((
            RectI {
                x: x0,
                y: y0,
                width: rw,
                height: rh,
            },
            region_buf,
        )))
    }

    #[allow(clippy::too_many_arguments)]
    fn encode_gaussian_or_unsharp(
        &self,
        task: &TileTask,
        sigma_px: f32,
        unsharp: Option<(f32, f32)>,
        state: &mut EngineState,
        encoder: &mut wgpu::CommandEncoder,
        plan_tiles: &HashMap<ContentHash, Arc<wgpu::Buffer>>,
        scratch: &mut PlanScratch,
        max_binding: u64,
    ) -> Result<Option<Arc<wgpu::Buffer>>, RenderError> {
        let deps = role_slice(task, InputRole::Prefix);
        if deps.is_empty() {
            return Ok(None);
        }
        let extent = deps[0].domain.extent;
        let radius = ((3.0 * f64::from(sigma_px)).ceil() as i32).max(1);
        let Some((region, region_buf)) =
            self.stitch_region(deps, 4, state, plan_tiles, encoder, scratch, max_binding)?
        else {
            return Ok(None);
        };
        let weights_buf = scratch
            .gauss_weights
            .entry(sigma_px.to_bits())
            .or_insert_with(|| {
                let sigma = f64::from(sigma_px);
                let raw: Vec<f64> = (-radius..=radius)
                    .map(|i| (-(f64::from(i) * f64::from(i)) / (2.0 * sigma * sigma)).exp())
                    .collect();
                let total: f64 = raw.iter().sum();
                let weights: Vec<f32> = raw.iter().map(|w| (*w / total) as f32).collect();
                Arc::new(self.create_storage_bytes("gauss_w", bytemuck::cast_slice(&weights)))
            })
            .clone();

        let tmp_h = task.bounds.height + 2 * (radius as u32);
        let tmp_bytes = u64::from(task.bounds.width) * u64::from(tmp_h) * 16;
        if tmp_bytes > max_binding {
            return Ok(None);
        }
        let device = &self.gpu.device;
        let queue = &self.gpu.queue;
        let tmp_buf = state.ensure_scratch_tmp(device, tmp_bytes);
        let out_buf = state.acquire_tile_buffer(device, 4);
        let (amount, threshold) = unsharp.unwrap_or((0.0, 0.0));
        let Some(u) = spatial_uniform(
            task.bounds,
            region,
            extent,
            radius,
            0,
            0,
            [amount, threshold, 0.0, 0.0],
            [0.0; 4],
            [0.0; 4],
        ) else {
            return Ok(None);
        };
        let uref = scratch.push_uniform(device, queue, &u);

        // Pass 1: Horizontal
        let bg_h = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("blur_h_bg"),
            layout: &self.pipelines.blur_h.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: region_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: self.dummy_rgba.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: tmp_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: uref.as_binding(&scratch.slab),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: weights_buf.as_entire_binding(),
                },
            ],
        });
        dispatch_2d(
            encoder,
            &self.pipelines.blur_h,
            &bg_h,
            task.bounds.width,
            tmp_h,
        );

        // Pass 2: Vertical (blur_v or unsharp_v)
        let v_pipe = if unsharp.is_some() {
            &self.pipelines.unsharp_v
        } else {
            &self.pipelines.blur_v
        };
        let bg_v = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("blur_v_bg"),
            layout: &v_pipe.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: region_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: tmp_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: out_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: uref.as_binding(&scratch.slab),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: weights_buf.as_entire_binding(),
                },
            ],
        });
        dispatch_2d(
            encoder,
            v_pipe,
            &bg_v,
            task.bounds.width,
            task.bounds.height,
        );
        scratch.finish_uniform(uref);
        Ok(Some(out_buf))
    }

    #[allow(clippy::too_many_arguments)]
    fn encode_bilateral(
        &self,
        task: &TileTask,
        spatial_px: f32,
        range: f32,
        strength: f32,
        state: &mut EngineState,
        encoder: &mut wgpu::CommandEncoder,
        plan_tiles: &HashMap<ContentHash, Arc<wgpu::Buffer>>,
        scratch: &mut PlanScratch,
        max_binding: u64,
    ) -> Result<Option<Arc<wgpu::Buffer>>, RenderError> {
        let deps = role_slice(task, InputRole::Prefix);
        if deps.is_empty() {
            return Ok(None);
        }
        let extent = deps[0].domain.extent;
        let radius = ((3.0 * f64::from(spatial_px)).ceil() as i32).max(1);
        let Some((region, region_buf)) =
            self.stitch_region(deps, 4, state, plan_tiles, encoder, scratch, max_binding)?
        else {
            return Ok(None);
        };
        let device = &self.gpu.device;
        let queue = &self.gpu.queue;
        let out_buf = state.acquire_tile_buffer(device, 4);
        let inv_sp = (1.0 / (2.0 * f64::from(spatial_px).powi(2))) as f32;
        let inv_rng = (1.0 / (2.0 * f64::from(range).powi(2))) as f32;
        let Some(u) = spatial_uniform(
            task.bounds,
            region,
            extent,
            radius,
            0,
            0,
            [inv_sp, inv_rng, strength, 0.0],
            [0.0; 4],
            [0.0; 4],
        ) else {
            return Ok(None);
        };
        let uref = scratch.push_uniform(device, queue, &u);
        let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("bilateral_bg"),
            layout: &self.pipelines.bilateral.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: region_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: self.dummy_rgba.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: out_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: uref.as_binding(&scratch.slab),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: self.dummy_weights.as_entire_binding(),
                },
            ],
        });
        dispatch_2d(
            encoder,
            &self.pipelines.bilateral,
            &bg,
            task.bounds.width,
            task.bounds.height,
        );
        scratch.finish_uniform(uref);
        Ok(Some(out_buf))
    }

    #[allow(clippy::too_many_arguments)]
    fn encode_resample(
        &self,
        task: &TileTask,
        forward: visualysium_core::Homography,
        sampling: Sampling,
        state: &mut EngineState,
        encoder: &mut wgpu::CommandEncoder,
        plan_tiles: &HashMap<ContentHash, Arc<wgpu::Buffer>>,
        scratch: &mut PlanScratch,
        max_binding: u64,
    ) -> Result<Option<Arc<wgpu::Buffer>>, RenderError> {
        let deps = role_slice(task, InputRole::Prefix);
        let device = &self.gpu.device;
        let queue = &self.gpu.queue;
        if deps.is_empty() {
            let out_buf = state.acquire_tile_buffer(device, 4);
            encoder.clear_buffer(&out_buf, 0, None);
            return Ok(Some(out_buf));
        }
        let extent = deps[0].domain.extent;
        let (inv, exact) = reconstruction_inverse(forward, sampling)?;
        let Some((region, region_buf)) =
            self.stitch_region(deps, 4, state, plan_tiles, encoder, scratch, max_binding)?
        else {
            return Ok(None);
        };
        let mode = match sampling {
            Sampling::Nearest => 0,
            Sampling::Bilinear => 1,
            Sampling::Lanczos3 => 2,
        };
        let Some(u) = spatial_uniform(
            task.bounds,
            region,
            extent,
            0,
            mode,
            u32::from(exact),
            [inv[0] as f32, inv[1] as f32, inv[2] as f32, 0.0],
            [inv[3] as f32, inv[4] as f32, inv[5] as f32, 0.0],
            [inv[6] as f32, inv[7] as f32, inv[8] as f32, 0.0],
        ) else {
            return Ok(None);
        };
        let out_buf = state.acquire_tile_buffer(device, 4);
        let uref = scratch.push_uniform(device, queue, &u);
        let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("resample_bg"),
            layout: &self.pipelines.resample.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: region_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: self.dummy_rgba.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: out_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: uref.as_binding(&scratch.slab),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: self.dummy_weights.as_entire_binding(),
                },
            ],
        });
        dispatch_2d(
            encoder,
            &self.pipelines.resample,
            &bg,
            task.bounds.width,
            task.bounds.height,
        );
        scratch.finish_uniform(uref);
        Ok(Some(out_buf))
    }

    #[allow(clippy::too_many_arguments)]
    fn encode_mask_sample(
        &self,
        task: &TileTask,
        forward: visualysium_core::Homography,
        state: &mut EngineState,
        encoder: &mut wgpu::CommandEncoder,
        plan_tiles: &HashMap<ContentHash, Arc<wgpu::Buffer>>,
        scratch: &mut PlanScratch,
        max_binding: u64,
    ) -> Result<Option<Arc<wgpu::Buffer>>, RenderError> {
        let deps = role_slice(task, InputRole::Prefix);
        let device = &self.gpu.device;
        let queue = &self.gpu.queue;
        if deps.is_empty() {
            let out_buf = state.acquire_tile_buffer(device, 1);
            encoder.clear_buffer(&out_buf, 0, None);
            return Ok(Some(out_buf));
        }
        let extent = deps[0].domain.extent;
        let (inv, exact) = reconstruction_inverse(forward, Sampling::Bilinear)?;
        let Some((region, region_buf)) =
            self.stitch_region(deps, 1, state, plan_tiles, encoder, scratch, max_binding)?
        else {
            return Ok(None);
        };
        let Some(u) = spatial_uniform(
            task.bounds,
            region,
            extent,
            0,
            1,
            u32::from(exact),
            [inv[0] as f32, inv[1] as f32, inv[2] as f32, 0.0],
            [inv[3] as f32, inv[4] as f32, inv[5] as f32, 0.0],
            [inv[6] as f32, inv[7] as f32, inv[8] as f32, 0.0],
        ) else {
            return Ok(None);
        };
        let out_buf = state.acquire_tile_buffer(device, 1);
        let uref = scratch.push_uniform(device, queue, &u);
        let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("mask_sample_bg"),
            layout: &self.pipelines.mask_sample.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: region_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: out_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: uref.as_binding(&scratch.slab),
                },
            ],
        });
        dispatch_2d(
            encoder,
            &self.pipelines.mask_sample,
            &bg,
            task.bounds.width,
            task.bounds.height,
        );
        scratch.finish_uniform(uref);
        Ok(Some(out_buf))
    }
}

impl RenderBackend for VulkanEditEngine {
    fn capabilities(&self) -> BackendCapabilities {
        let generation = self.state.lock().map(|s| s.generation).unwrap_or(1);
        BackendCapabilities {
            generation,
            hardware: self.gpu.hardware && !self.lost.load(Ordering::Relaxed),
            kernels: vec![
                (KernelKind::Colour, 3),
                (KernelKind::Lut, 3),
                (KernelKind::Resample, 3),
                (KernelKind::MaskBlend, 3),
                (KernelKind::Convolve, 3),
            ],
            max_tile_bytes: RGBA_TILE_BYTES as usize,
        }
    }

    fn execute(
        &self,
        plan: &RenderPlan,
        ctx: &RenderContext,
    ) -> Result<RenderedTiles, RenderError> {
        // Fallback single-task path if a caller bypasses whole-plan execution.
        let mut tiles = Vec::with_capacity(plan.tasks.len());
        for task in &plan.tasks {
            let tile = ctx.execute_cpu(task)?;
            tiles.push(ctx.publish(task, tile)?);
        }
        Ok(RenderedTiles {
            generation: self.capabilities().generation,
            tiles,
        })
    }

    fn execute_plan(
        &self,
        plan: &RenderPlan,
        ctx: &PlanContext<'_>,
    ) -> Option<Result<RenderedTiles, RenderError>> {
        if let Err(err) = self.check_alive() {
            return Some(Err(err));
        }
        let Ok(mut state) = self.state.lock() else {
            return Some(Err(RenderError::DeviceLost));
        };
        let device = &self.gpu.device;
        let queue = &self.gpu.queue;
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("edit_plan_tiles"),
        });
        let mut plan_tiles: HashMap<ContentHash, Arc<wgpu::Buffer>> = HashMap::new();
        let estimated_slots = plan.tasks.len().saturating_mul(6) + plan.outputs.len() + 16;
        let mut scratch = PlanScratch::new(device, &mut state, estimated_slots);
        match self.encode_plan(
            plan,
            ctx,
            &mut state,
            &mut encoder,
            &mut plan_tiles,
            &mut scratch,
        ) {
            Ok(Some(())) => {}
            Ok(None) => {
                scratch.recycle_remaining(&mut state, &mut plan_tiles);
                return None;
            }
            Err(err) => {
                scratch.recycle_remaining(&mut state, &mut plan_tiles);
                return Some(Err(err));
            }
        }

        let task_by_output: HashMap<ContentHash, &TileTask> =
            plan.tasks.iter().map(|t| (t.output, t)).collect();
        let mut total_bytes: u64 = 0;
        let mut offsets = Vec::with_capacity(plan.outputs.len());
        for (hash, _) in &plan.outputs {
            let Some(task) = task_by_output.get(hash) else {
                scratch.recycle_remaining(&mut state, &mut plan_tiles);
                return Some(Err(
                    CoreError::InvalidParameter("missing output task").into()
                ));
            };
            offsets.push((total_bytes, task.output_bytes as u64, *task));
            total_bytes += task.output_bytes as u64;
        }
        if total_bytes == 0 {
            scratch.recycle_remaining(&mut state, &mut plan_tiles);
            return Some(Ok(RenderedTiles {
                generation: state.generation,
                tiles: Vec::new(),
            }));
        }
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("tiles_readback"),
            size: total_bytes,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        for ((hash, _), (offset, size, _)) in plan.outputs.iter().zip(&offsets) {
            let Some(src) = plan_tiles.get(hash) else {
                scratch.recycle_remaining(&mut state, &mut plan_tiles);
                return Some(Err(CoreError::InvalidParameter("missing gpu output").into()));
            };
            encoder.copy_buffer_to_buffer(src, 0, &readback, *offset, *size);
        }
        scratch.flush_uniforms(queue);
        let commands = encoder.finish();
        let submitted = Instant::now();
        queue.submit([commands]);
        let raw_result = with_mapped_bytes(device, &readback, |mapped| {
            let mut out = Vec::with_capacity(plan.outputs.len());
            for ((hash, coord), (offset, size, task)) in plan.outputs.iter().zip(&offsets) {
                let start = *offset as usize;
                let end = start + *size as usize;
                let floats: &[f32] = bytemuck::cast_slice(&mapped[start..end]);
                let tile = ctx.allocate_tile_from_padded(task, floats)?;
                out.push((*hash, *coord, tile));
            }
            Ok::<_, CoreError>(out)
        });
        self.record_compute_elapsed(submitted);
        let generation = state.generation;
        scratch.recycle_remaining(&mut state, &mut plan_tiles);
        drop(scratch);
        drop(state);

        if let Err(error) = self.check_alive() {
            return Some(Err(error));
        }
        match raw_result {
            Ok(Ok(tiles)) => Some(Ok(RenderedTiles { generation, tiles })),
            Ok(Err(core_err)) => Some(Err(core_err.into())),
            Err(_) => Some(Err(self.readback_fault())),
        }
    }

    /// Pack premultiplied display pixels in the engine’s configured byte order.
    fn execute_plan_display(
        &self,
        plan: &RenderPlan,
        ctx: &PlanContext<'_>,
    ) -> Option<Result<RenderedDisplay, RenderError>> {
        if let Err(err) = self.check_alive() {
            return Some(Err(err));
        }
        let d = 1u32.checked_shl(u32::from(ctx.mip))?;
        let w = ctx.roi.width.div_ceil(d);
        let h = ctx.roi.height.div_ceil(d);
        if w == 0 || h == 0 {
            return None;
        }
        let byte_len = u64::from(w).checked_mul(u64::from(h))?.checked_mul(4)?;
        let max_binding = u64::from(self.gpu.device.limits().max_storage_buffer_binding_size);
        if byte_len > max_binding {
            return None;
        }

        let Ok(mut state) = self.state.lock() else {
            return Some(Err(RenderError::DeviceLost));
        };
        let device = &self.gpu.device;
        let queue = &self.gpu.queue;
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("edit_plan_display"),
        });
        let mut plan_tiles: HashMap<ContentHash, Arc<wgpu::Buffer>> = HashMap::new();
        let estimated_slots = plan.tasks.len().saturating_mul(6) + plan.outputs.len() + 16;
        let mut scratch = PlanScratch::new(device, &mut state, estimated_slots);
        match self.encode_plan(
            plan,
            ctx,
            &mut state,
            &mut encoder,
            &mut plan_tiles,
            &mut scratch,
        ) {
            Ok(Some(())) => {}
            Ok(None) => {
                scratch.recycle_remaining(&mut state, &mut plan_tiles);
                return None;
            }
            Err(err) => {
                scratch.recycle_remaining(&mut state, &mut plan_tiles);
                return Some(Err(err));
            }
        }

        // Reuse viewport display + readback buffers when dimensions are unchanged.
        let need_alloc = state
            .display
            .as_ref()
            .is_none_or(|d| d.width != w || d.height != h);
        if need_alloc {
            state.display = Some(DisplayBuffers {
                width: w,
                height: h,
                gpu: device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("display_srgb8_gpu"),
                    size: byte_len,
                    usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
                    mapped_at_creation: false,
                }),
                readback: device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("display_srgb8_readback"),
                    size: byte_len,
                    usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                }),
            });
        }
        let display_bufs = state.display.as_ref().expect("allocated display buffers");

        let origin_x = (ctx.roi.x as u32) / d;
        let origin_y = (ctx.roi.y as u32) / d;
        let task_by_output: HashMap<ContentHash, &TileTask> =
            plan.tasks.iter().map(|t| (t.output, t)).collect();
        for (hash, coord) in &plan.outputs {
            let Some(src) = plan_tiles.get(hash) else {
                scratch.recycle_remaining(&mut state, &mut plan_tiles);
                return Some(Err(CoreError::InvalidParameter("missing gpu output").into()));
            };
            let Some(task) = task_by_output.get(hash) else {
                scratch.recycle_remaining(&mut state, &mut plan_tiles);
                return Some(Err(
                    CoreError::InvalidParameter("missing output task").into()
                ));
            };
            let tile_x = coord.x * 256;
            let tile_y = coord.y * 256;
            let start_x = tile_x.max(origin_x);
            let end_x = (tile_x + task.bounds.width).min(origin_x + w);
            let start_y = tile_y.max(origin_y);
            let end_y = (tile_y + task.bounds.height).min(origin_y + h);
            if end_x <= start_x || end_y <= start_y {
                continue;
            }
            let copy_w = end_x - start_x;
            let copy_h = end_y - start_y;
            let u = PackUniform {
                copy_w,
                copy_h,
                src_x0: start_x - tile_x,
                src_y0: start_y - tile_y,
                dst_x0: start_x - origin_x,
                dst_y0: start_y - origin_y,
                viewport_w: w,
                bgra: u32::from(self.display_bgra),
            };
            let uref = scratch.push_uniform(device, queue, &u);
            let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("pack_bg"),
                layout: &self.pipelines.pack_display.get_bind_group_layout(0),
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: src.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: display_bufs.gpu.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: uref.as_binding(&scratch.slab),
                    },
                ],
            });
            dispatch_2d(
                &mut encoder,
                &self.pipelines.pack_display,
                &bg,
                copy_w,
                copy_h,
            );
            scratch.finish_uniform(uref);
        }

        encoder.copy_buffer_to_buffer(&display_bufs.gpu, 0, &display_bufs.readback, 0, byte_len);
        scratch.flush_uniforms(queue);
        let commands = encoder.finish();
        // Document scheduling, plan construction, encoding, and engine lock wait
        // have already completed when this GPU submission is timed.
        let submitted = Instant::now();
        queue.submit([commands]);
        let read_res = with_mapped_bytes(device, &display_bufs.readback, <[u8]>::to_vec);
        self.record_compute_elapsed(submitted);
        let generation = state.generation;
        scratch.recycle_remaining(&mut state, &mut plan_tiles);
        drop(scratch);
        drop(state);

        if let Err(error) = self.check_alive() {
            return Some(Err(error));
        }
        match read_res {
            Ok(bytes) => Some(Ok(RenderedDisplay {
                generation,
                width: w,
                height: h,
                bytes,
            })),
            Err(_) => Some(Err(self.readback_fault())),
        }
    }

    fn clear_cache(&self) {
        VulkanEditEngine::clear_cache(self);
    }
}

fn dispatch_2d(
    encoder: &mut wgpu::CommandEncoder,
    pipeline: &wgpu::ComputePipeline,
    bind_group: &wgpu::BindGroup,
    width: u32,
    height: u32,
) {
    if width == 0 || height == 0 {
        return;
    }
    let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
    pass.set_pipeline(pipeline);
    pass.set_bind_group(0, bind_group, &[]);
    pass.dispatch_workgroups(width.div_ceil(WORKGROUP), height.div_ceil(WORKGROUP), 1);
}

fn role_slice(task: &TileTask, role: InputRole) -> &[TileDependency] {
    task.dependency_spans
        .iter()
        .find(|s| s.role == role)
        .map_or(&[], |s| &task.dependencies[s.first..s.first + s.count])
}

fn role_first<'a>(
    task: &TileTask,
    role: InputRole,
    plan_tiles: &'a HashMap<ContentHash, Arc<wgpu::Buffer>>,
) -> Result<&'a wgpu::Buffer, RenderError> {
    let dep = role_slice(task, role)
        .first()
        .ok_or(CoreError::InvalidParameter("missing role dep"))?;
    plan_tiles
        .get(&dep.key)
        .map(|b| b.as_ref())
        .ok_or_else(|| CoreError::InvalidParameter("missing gpu dep").into())
}

fn role_opt<'a>(
    task: &TileTask,
    role: InputRole,
    plan_tiles: &'a HashMap<ContentHash, Arc<wgpu::Buffer>>,
) -> Option<&'a wgpu::Buffer> {
    role_slice(task, role)
        .first()
        .and_then(|dep| plan_tiles.get(&dep.key))
        .map(|b| b.as_ref())
}

#[allow(clippy::too_many_arguments)]
fn spatial_uniform(
    bounds: RectI,
    region: RectI,
    extent: RectI,
    radius: i32,
    mode: u32,
    exact: u32,
    f0: [f32; 4],
    f1: [f32; 4],
    f2: [f32; 4],
) -> Option<SpatialUniform> {
    Some(SpatialUniform {
        out_w: bounds.width,
        out_h: bounds.height,
        region_w: region.width,
        region_h: region.height,
        out_x: i32::try_from(bounds.x).ok()?,
        out_y: i32::try_from(bounds.y).ok()?,
        region_x: i32::try_from(region.x).ok()?,
        region_y: i32::try_from(region.y).ok()?,
        extent_x: i32::try_from(extent.x).ok()?,
        extent_y: i32::try_from(extent.y).ok()?,
        extent_x1: i32::try_from(extent.x + i64::from(extent.width)).ok()?,
        extent_y1: i32::try_from(extent.y + i64::from(extent.height)).ok()?,
        radius,
        mode,
        exact,
        _pad: 0,
        f0,
        f1,
        f2,
    })
}

fn blend_mode_code(mode: BlendMode) -> u32 {
    match mode {
        BlendMode::Normal => 0,
        BlendMode::Multiply => 1,
        BlendMode::Screen => 2,
        BlendMode::Overlay => 3,
        BlendMode::Darken => 4,
        BlendMode::Lighten => 5,
        BlendMode::ColourDodge => 6,
        BlendMode::ColourBurn => 7,
        BlendMode::HardLight => 8,
        BlendMode::SoftLight => 9,
        BlendMode::Difference => 10,
        BlendMode::Exclusion => 11,
        BlendMode::Hue => 12,
        BlendMode::Saturation => 13,
        BlendMode::Colour => 14,
        BlendMode::Luminosity => 15,
    }
}

fn compile_pipelines(device: &wgpu::Device) -> Result<Pipelines, String> {
    device.push_error_scope(wgpu::ErrorFilter::Validation);
    device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);

    let pw_mod = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("edit_pointwise"),
        source: wgpu::ShaderSource::Wgsl(include_str!("../shaders/edit_pointwise.wgsl").into()),
    });
    let sp_mod = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("edit_spatial"),
        source: wgpu::ShaderSource::Wgsl(include_str!("../shaders/edit_spatial.wgsl").into()),
    });
    let bl_mod = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("edit_blend"),
        source: wgpu::ShaderSource::Wgsl(include_str!("../shaders/edit_blend.wgsl").into()),
    });

    let spatial_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("spatial_bgl"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: false },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 3,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 4,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
        ],
    });
    let spatial_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("spatial_pl"),
        bind_group_layouts: &[&spatial_bgl],
        push_constant_ranges: &[],
    });

    let pipe = |module: &wgpu::ShaderModule, entry: &str, layout: Option<&wgpu::PipelineLayout>| {
        device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some(entry),
            layout,
            module,
            entry_point: Some(entry),
            compilation_options: Default::default(),
            cache: None,
        })
    };

    let pipelines = Pipelines {
        pointwise: pipe(&pw_mod, "main", None),
        stitch_rgba: pipe(&sp_mod, "stitch_rgba", None),
        stitch_mask: pipe(&sp_mod, "stitch_mask", None),
        blur_h: pipe(&sp_mod, "blur_h", Some(&spatial_pl)),
        blur_v: pipe(&sp_mod, "blur_v", Some(&spatial_pl)),
        unsharp_v: pipe(&sp_mod, "unsharp_v", Some(&spatial_pl)),
        bilateral: pipe(&sp_mod, "bilateral", Some(&spatial_pl)),
        resample: pipe(&sp_mod, "resample", Some(&spatial_pl)),
        mask_sample: pipe(&sp_mod, "mask_sample", None),
        blend: pipe(&bl_mod, "blend_main", None),
        mip: pipe(&bl_mod, "mip_downsample", None),
        pack_display: pipe(&bl_mod, "pack_display_tile", None),
    };

    let oom = block_on(device.pop_error_scope());
    let val = block_on(device.pop_error_scope());
    if let Some(err) = oom.or(val) {
        return Err(err.to_string());
    }
    Ok(pipelines)
}
