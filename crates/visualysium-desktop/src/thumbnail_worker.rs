//! Optional previews own an independent shared budget and bounded channels.
use crate::{
    browser::Entry,
    canvas::{rgba_to_bgra_in_place, DisplayFrame},
    thumbnail_cache::{Cache, Stamp},
    worker::viewing::FileStamp,
};
use std::{
    collections::VecDeque,
    sync::{mpsc, Arc, Mutex},
    thread,
};
use visualysium_core::{
    limits::{Reservation, ResourcePool, Resources},
    CancelToken, CoreError, LimitKind, ResourceLimits,
};
use visualysium_formats::{Bgra8Fit, FormatError, FormatId, Srgb8Fit, ThumbnailSrgb8};

pub(crate) const UI_FULL: &str = "Browse thumbnail display budget is full";
// The caller supplies only tiles intersecting a mapped viewport.
pub(crate) fn visible_candidates(mut candidates: Vec<(u64, Arc<Entry>)>) -> Vec<Arc<Entry>> {
    candidates.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.path.cmp(&b.1.path)));
    let mut seen = std::collections::HashSet::new();
    candidates
        .into_iter()
        .filter_map(|(_, entry)| seen.insert(entry.path.clone()).then_some(entry))
        .collect()
}
pub(crate) struct Request {
    pub serial: u64,
    pub folder: u64,
    pub entry: Arc<Entry>,
    pub edge: Option<u32>,
    pub speculative: bool,
    pub cancel: CancelToken,
}
pub(crate) struct Finished {
    pub request: Request,
    pub result: Result<(DisplayFrame, [u32; 2], String), String>,
    pub observed: Option<FileStamp>,
}
pub(crate) struct ThumbnailWorker {
    wake: super::CompletionWake,
    send: Option<mpsc::SyncSender<(Work, Resources, Reservation, Reservation)>>,
    receive: mpsc::Receiver<(Work, Outcome)>,
    pending: VecDeque<Work>,
    active: Vec<(u64, CancelToken, bool)>,
    handles: Vec<thread::JoinHandle<()>>,
    count: usize,
    pub resources: Resources,
}

struct Work {
    request: Request,
    tier: Tier,
    queued: std::time::Instant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tier {
    CacheOnly,
    Light,
    Normal,
    Large,
}

impl Tier {
    fn initial(request: &Request) -> Self {
        if !is_native(request)
            && (request.entry.modified.is_some()
                || request.entry.size == crate::browser::UNKNOWN_SIZE)
        {
            Self::CacheOnly
        } else {
            Self::decode_start(request)
        }
    }

    fn decode_start(request: &Request) -> Self {
        let raster = request.entry.path.extension().is_some_and(|extension| {
            ["png", "tif", "tiff"]
                .iter()
                .any(|suffix| extension.eq_ignore_ascii_case(suffix))
        });
        let known_large =
            request.entry.size != crate::browser::UNKNOWN_SIZE && request.entry.size > 4 << 20;
        // Compressed PNG and TIFF sizes do not bound their decoded raster.
        if known_large || raster || is_native(request) {
            Self::Normal
        } else {
            Self::Light
        }
    }

    fn next(self, request: &Request) -> Option<Self> {
        match self {
            Self::CacheOnly => Some(Self::decode_start(request)),
            Self::Light => Some(Self::Normal),
            Self::Normal => Some(Self::Large),
            Self::Large => None,
        }
    }
    fn budget(self, edge: Option<u32>) -> (usize, usize) {
        match self {
            Self::CacheOnly => {
                // Larger selected previews need room for the cached JPEG and
                // its padded decode buffers, bounded by the format's edge limit.
                let side = (edge.unwrap_or(256).min(2560) as usize).next_multiple_of(32);
                let pixels = side * side;
                (
                    (4 << 20).max(3 * pixels),
                    (8 << 20).max(12 * pixels + (2 << 20)),
                )
            }
            Self::Light => (32 << 20, 48 << 20),
            Self::Normal => (128 << 20, 160 << 20),
            Self::Large => (768 << 20, 768 << 20),
        }
    }
}

type Decoded = Result<(DisplayFrame, [u32; 2], String), String>;
const CPU_BUDGET: usize = 1024 << 20;
const SCRATCH_BUDGET: usize = 1024 << 20;
const PENDING_MULT: usize = 8;

type Observed = Option<FileStamp>;

enum Outcome {
    Complete(Decoded, Observed),
    Promote(Option<Tier>),
}

impl ThumbnailWorker {
    pub fn new() -> Self {
        let count = std::env::var("VISUALYSIUM_THUMB_THREADS")
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
            .filter(|count| (2..=16).contains(count))
            .unwrap_or_else(|| {
                thread::available_parallelism()
                    .map_or(2, |n| n.get())
                    .clamp(2, 8)
            });
        Self::spawn(count, Arc::new(decode_with_pool))
    }
    fn spawn(count: usize, decoder: Arc<Decoder>) -> Self {
        let wake = super::CompletionWake::default();
        let resources =
            Resources::new(CPU_BUDGET, SCRATCH_BUDGET, 1, 256 << 20).expect("thumbnail resources");
        let (send, jobs) = mpsc::sync_channel::<(Work, Resources, Reservation, Reservation)>(count);
        let jobs = Arc::new(Mutex::new(jobs));
        let (finish, receive) = mpsc::sync_channel(count * 2);
        let handles = (0..count)
            .map(|i| {
                let wake = wake.clone();
                let jobs = jobs.clone();
                let finish = finish.clone();
                let decoder = decoder.clone();
                let pool = resources.clone();
                thread::Builder::new()
                    .name(format!("visualysium-thumbnail-{i}"))
                    .spawn(move || loop {
                        let (work, lane, cpu, scratch) =
                            match jobs.lock().expect("thumbnail receive").recv() {
                                Ok(r) => r,
                                Err(_) => break,
                            };
                        super::loading_stage("browse_queue_wait", work.queued);
                        let started = std::time::Instant::now();
                        let result = decoder(&work.request, &lane, &pool, work.tier);
                        super::loading_stage("browse_worker", started);
                        drop((lane, cpu, scratch));
                        if finish.send((work, result)).is_err() {
                            break;
                        }
                        wake.signal();
                    })
                    .expect("thumbnail worker")
            })
            .collect();
        Self {
            wake,
            send: Some(send),
            receive,
            pending: VecDeque::new(),
            active: Vec::new(),
            handles,
            count,
            resources,
        }
    }
    pub fn notification(&self) -> impl std::future::Future<Output = ()> + use<> {
        self.wake.notification()
    }
    fn max_speculative(&self) -> usize {
        (self.count / 3).clamp(1, 4)
    }
    fn active_speculative(&self) -> usize {
        self.active
            .iter()
            .filter(|(_, token, speculative)| *speculative && token.check().is_ok())
            .count()
            + self
                .pending
                .iter()
                .filter(|work| work.request.speculative && work.request.cancel.check().is_ok())
                .count()
    }
    pub fn prune_cancelled(&mut self) -> Vec<Request> {
        let mut removed = Vec::new();
        let mut kept = VecDeque::with_capacity(self.pending.len());
        while let Some(work) = self.pending.pop_front() {
            if work.request.cancel.check().is_err() {
                removed.push(work.request);
            } else {
                kept.push_back(work);
            }
        }
        self.pending = kept;
        removed
    }
    pub fn promote_speculative(&mut self, serial: u64) {
        for work in &mut self.pending {
            if work.request.serial == serial {
                work.request.speculative = false;
                break;
            }
        }
        for (id, _, speculative) in &mut self.active {
            if *id == serial {
                *speculative = false;
                break;
            }
        }
    }
    pub fn enqueue(&mut self, request: Request) -> bool {
        if self.handles.iter().all(|handle| handle.is_finished()) {
            self.send.take();
        }
        let tier = Tier::initial(&request);
        if self.send.is_none()
            || self.pending.len() >= PENDING_MULT * self.count
            || (request.speculative
                && (!self.can_speculate() || !self.has_speculative_capacity(tier, request.edge)))
        {
            return false;
        }
        self.pending.push_back(Work {
            request,
            tier,
            queued: std::time::Instant::now(),
        });
        self.dispatch();
        true
    }
    pub fn can_start_visible(&self) -> bool {
        self.send.is_some() && self.pending.len() < PENDING_MULT * self.count
    }
    pub fn can_speculate(&self) -> bool {
        self.send.is_some()
            && !self
                .pending
                .iter()
                .any(|work| !work.request.speculative && work.request.cancel.check().is_ok())
            && self.active_speculative() < self.max_speculative()
            && self.has_speculative_capacity(Tier::CacheOnly, None)
    }
    fn has_speculative_capacity(&self, tier: Tier, edge: Option<u32>) -> bool {
        if tier == Tier::Large || self.active.len() + 1 >= self.count {
            return false;
        }
        let (cpu, scratch) = tier.budget(edge);
        let (visible_cpu, visible_scratch) = Tier::Normal.budget(None);
        self.resources.cpu.used() + cpu + visible_cpu <= CPU_BUDGET
            && self.resources.scratch.used() + scratch + visible_scratch <= SCRATCH_BUDGET
    }
    fn dispatch(&mut self) {
        while self.active.len() < self.count {
            let cpu_available = CPU_BUDGET - self.resources.cpu.used();
            let scratch_available = SCRATCH_BUDGET - self.resources.scratch.used();
            let can_admit = |work: &Work| {
                let (cpu, scratch) = work.tier.budget(work.request.edge);
                cpu <= cpu_available
                    && scratch <= scratch_available
                    && (!work.request.speculative
                        || self.has_speculative_capacity(work.tier, work.request.edge))
            };
            let pending = || {
                self.pending
                    .iter()
                    .enumerate()
                    .filter(|(_, work)| work.request.cancel.check().is_ok())
            };
            let priority = |(_, work): &(usize, &Work)| {
                (work.request.speculative, work.request.edge.is_some())
            };
            let Some((position, work)) = pending()
                .min_by_key(priority)
                .filter(|(_, work)| can_admit(work))
                .or_else(|| {
                    // A waiting decode must not block cache reads in spare lanes.
                    pending()
                        .filter(|(_, work)| work.tier == Tier::CacheOnly && can_admit(work))
                        .min_by_key(priority)
                })
            else {
                break;
            };
            let Some(send) = &self.send else { break };
            let (cpu_bytes, scratch_bytes) = work.tier.budget(work.request.edge);
            let Ok(cpu) = self.resources.cpu.reserve(cpu_bytes) else {
                break;
            };
            let Ok(scratch) = self.resources.scratch.reserve(scratch_bytes) else {
                break;
            };
            let mut resources =
                Resources::new(cpu_bytes, scratch_bytes, 1, 1).expect("Browse lane");
            resources.ui = self.resources.ui.clone();
            resources
                .decode
                .configure(1)
                .expect("one Browse decode permit");
            let work = self.pending.remove(position).expect("pending Browse job");
            let active = (
                work.request.serial,
                work.request.cancel.clone(),
                work.request.speculative,
            );
            match send.try_send((work, resources, cpu, scratch)) {
                Ok(()) => self.active.push(active),
                Err(mpsc::TrySendError::Full((work, ..))) => {
                    self.pending.insert(position, work);
                    break;
                }
                Err(mpsc::TrySendError::Disconnected((work, ..))) => {
                    work.request.cancel.cancel();
                    self.send.take();
                    self.cancel();
                    break;
                }
            }
            if std::env::var_os("VISUALYSIUM_OPEN_PROBE").is_some() {
                eprintln!(
                    "open_probe stage=browse_dispatch active={}",
                    self.active.len()
                );
            }
        }
    }
    pub fn poll(&mut self) -> Option<Finished> {
        if let Some(position) = self
            .pending
            .iter()
            .position(|work| work.request.cancel.check().is_err())
        {
            let work = self.pending.remove(position).expect("cancelled job");
            return Some(Finished {
                request: work.request,
                result: Err("Thumbnail cancelled".into()),
                observed: None,
            });
        }
        while let Ok((mut work, outcome)) = self.receive.try_recv() {
            self.active.retain(|(id, ..)| *id != work.request.serial);
            let (result, observed) = match outcome {
                Outcome::Complete(result, observed) => (result, observed),
                Outcome::Promote(_) if work.request.cancel.check().is_err() => {
                    (Err("Thumbnail cancelled".into()), None)
                }
                Outcome::Promote(next_tier) => match next_tier
                    .or_else(|| work.tier.next(&work.request))
                    .filter(|tier| !work.request.speculative || *tier != Tier::Large)
                {
                    Some(tier) => {
                        work.tier = tier;
                        work.queued = std::time::Instant::now();
                        let deferred = if self.pending.len() == PENDING_MULT * self.count {
                            self.pending.pop_back()
                        } else {
                            None
                        };
                        self.pending.push_front(work);
                        self.dispatch();
                        if let Some(deferred) = deferred {
                            deferred.request.cancel.cancel();
                            return Some(Finished {
                                request: deferred.request,
                                result: Err("Thumbnail deferred".into()),
                                observed: None,
                            });
                        }
                        continue;
                    }
                    _ => (
                        Err("Thumbnail exceeds the available Browse decode budget".into()),
                        None,
                    ),
                },
            };
            return Some(Finished {
                request: work.request,
                result,
                observed,
            });
        }
        self.dispatch();
        None
    }
    pub fn cancel(&mut self) {
        for r in self.pending.drain(..) {
            r.request.cancel.cancel();
        }
        for (_, cancel, _) in &self.active {
            cancel.cancel();
        }
    }
    pub fn shutdown(&mut self) {
        let was_open = self.send.is_some();
        self.cancel();
        self.send.take();
        let (_, empty) = mpsc::sync_channel(1);
        drop(std::mem::replace(&mut self.receive, empty));
        self.wake.signal();
        if was_open {
            crate::thumbnail_cache::flush_writes();
        }
    }
    pub fn finished(&self) -> bool {
        self.handles.iter().all(|h| h.is_finished())
    }
}
impl Drop for ThumbnailWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}
type Decoder = dyn Fn(&Request, &Resources, &Resources, Tier) -> Outcome + Send + Sync;

fn is_native(request: &Request) -> bool {
    request
        .entry
        .path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("vlys"))
}

enum DecodeStep {
    Complete(DecodedThumbnail, FileStamp),
    Promote(Option<Tier>),
}

fn decode_with_pool(
    request: &Request,
    resources: &Resources,
    pool: &Resources,
    tier: Tier,
) -> Outcome {
    match decode_image_observed(request, resources, Some(pool), tier) {
        Ok(DecodeStep::Complete(result, observed)) => Outcome::Complete(Ok(result), Some(observed)),
        Ok(DecodeStep::Promote(next)) => Outcome::Promote(next),
        Err(error) => Outcome::Complete(Err(error), None),
    }
}

#[cfg(test)]
fn decode_image(
    request: &Request,
    resources: &Resources,
    tier: Tier,
) -> Result<Option<(DisplayFrame, [u32; 2], String)>, String> {
    match decode_image_observed(request, resources, None, tier)? {
        DecodeStep::Complete(result, _) => Ok(Some(result)),
        DecodeStep::Promote(_) => Ok(None),
    }
}

type DecodedThumbnail = (DisplayFrame, [u32; 2], String);

fn decode_image_observed(
    request: &Request,
    resources: &Resources,
    pool: Option<&Resources>,
    tier: Tier,
) -> Result<DecodeStep, String> {
    use std::{
        fs,
        io::{Cursor, Read, Seek},
    };
    let path = &request.entry.path;
    request.cancel.check().map_err(|error| error.to_string())?;
    crate::browser::thumbnail_route(path)?;
    let expected_size =
        (request.entry.size != crate::browser::UNKNOWN_SIZE).then_some(request.entry.size);
    let expected_modified = request.entry.modified;
    const CHANGED: &str = "File changed during preview. Refresh to retry.";
    // On warm CacheOnly lookups, avoid opening the source image file when it
    // is a regular file; stat is enough to compute the exact cache stamp.
    let (canonical, mut file, observed) = if tier == Tier::CacheOnly {
        let lmeta = fs::symlink_metadata(path).map_err(|error| error.to_string())?;
        if lmeta.file_type().is_symlink() {
            let canonical = fs::canonicalize(path).map_err(|error| error.to_string())?;
            let observed = fs::metadata(&canonical).map_err(|error| error.to_string())?;
            (canonical, None, observed)
        } else {
            let canonical = if path.is_absolute() {
                path.to_path_buf()
            } else {
                fs::canonicalize(path).map_err(|error| error.to_string())?
            };
            (canonical, None, lmeta)
        }
    } else {
        let canonical = fs::canonicalize(path).map_err(|error| error.to_string())?;
        let file = fs::File::open(&canonical).map_err(|error| error.to_string())?;
        let observed = file.metadata().map_err(|error| error.to_string())?;
        (canonical, Some(file), observed)
    };
    let observed_len = observed.len();
    let observed_modified = observed.modified().ok();
    let source_stamp = FileStamp::from(observed.clone());
    let matches =
        |meta: &fs::Metadata| meta.is_file() && FileStamp::from(meta.clone()) == source_stamp;
    if request
        .entry
        .stamp
        .is_some_and(|stamp| stamp != source_stamp)
        || expected_size.is_some_and(|size| size != observed_len)
        || expected_modified.is_some() && expected_modified != observed_modified
    {
        return Err(CHANGED.into());
    }
    let path_valid =
        || request.cancel.check().is_ok() && fs::metadata(path).is_ok_and(|meta| matches(&meta));
    let valid = |file: &fs::File| file.metadata().is_ok_and(|meta| matches(&meta)) && path_valid();
    if !matches(&observed) || (tier != Tier::CacheOnly && !path_valid()) {
        return Err(CHANGED.into());
    }
    if is_native(request) {
        let file = file.as_ref().expect("native thumbnail opens file");
        let result = super::native_thumbnail(&canonical, &request.cancel, resources)?;
        return valid(file)
            .then_some(DecodeStep::Complete(result, source_stamp))
            .ok_or_else(|| CHANGED.into());
    }
    let edge = request.edge.unwrap_or(256);
    let stamp = observed_modified.and_then(|time| Stamp::new(time, observed_len));
    let cache = stamp.and_then(|stamp| Some((Cache::new(&canonical, source_stamp)?, stamp)));
    let make_limits = |lane: &Resources| -> Result<ResourceLimits, String> {
        let mut work = lane.clone();
        work.ui = ResourcePool::bounded_by(edge as usize * edge as usize * 4, work.scratch.clone())
            .map_err(|error| error.to_string())?;
        Ok(ResourceLimits::new(40_000_000, 768_000_000, 128_000_000)
            .map_err(|error| error.to_string())?
            .with_resources(work))
    };

    // Track inline upgrade reservations so resource accounting stays exact.
    let mut _inline_upgrade: Option<(Reservation, Reservation)> = None;
    let mut active_tier = tier;
    let mut active_lane = resources.clone();
    let mut cache_hit = None;

    if tier == Tier::CacheOnly {
        let limits = make_limits(&active_lane)?;
        let started = std::time::Instant::now();
        let result = cache
            .as_ref()
            .and_then(|(cache, stamp)| cache.read(*stamp, edge, &limits, &request.cancel));
        super::loading_stage(
            if result.is_some() {
                "browse_disk_hit"
            } else {
                "browse_disk_miss"
            },
            started,
        );
        if let Some(image) = result {
            cache_hit = Some(image);
        } else {
            // Single-hop cold miss: reserve incremental decode budget inline on
            // this worker thread to avoid bouncing back through GTK main thread.
            let target = Tier::decode_start(request);
            if request.speculative && target == Tier::Large {
                return Ok(DecodeStep::Promote(None));
            }
            let Some(pool) = pool else {
                return Ok(DecodeStep::Promote(Some(target)));
            };
            let (cur_cpu, cur_scratch) = Tier::CacheOnly.budget(request.edge);
            let (need_cpu, need_scratch) = target.budget(request.edge);
            let Ok(extra_cpu) = pool.cpu.reserve(need_cpu.saturating_sub(cur_cpu)) else {
                return Ok(DecodeStep::Promote(Some(target)));
            };
            let Ok(extra_scratch) = pool
                .scratch
                .reserve(need_scratch.saturating_sub(cur_scratch))
            else {
                return Ok(DecodeStep::Promote(Some(target)));
            };
            let mut upgraded =
                Resources::new(need_cpu, need_scratch, 1, 1).expect("inline decode lane");
            upgraded.ui = resources.ui.clone();
            upgraded
                .decode
                .configure(1)
                .expect("one Browse decode permit");
            let opened = fs::File::open(&canonical).map_err(|error| error.to_string())?;
            if !valid(&opened) {
                return Err(CHANGED.into());
            }
            _inline_upgrade = Some((extra_cpu, extra_scratch));
            file = Some(opened);
            active_tier = target;
            active_lane = upgraded;
        }
    }

    let mut persist_cache = false;
    let (image, source_dimensions, detail) = if let Some(image) = cache_hit {
        unpack_thumbnail(image)
    } else {
        let limits = make_limits(&active_lane)?;
        let file = file.as_mut().expect("decode opens file");
        let mut prefix = [0; 1024];
        let prefix_len = file.read(&mut prefix).map_err(|error| error.to_string())?;
        file.rewind().map_err(|error| error.to_string())?;
        let format = visualysium_formats::probe(&mut Cursor::new(&prefix[..prefix_len]), &limits)
            .map_err(|error| format!("Thumbnail unavailable: {error}"))?
            .format;
        let raw_extension = path.extension().is_some_and(|extension| {
            extension.eq_ignore_ascii_case("raf") || extension.eq_ignore_ascii_case("nef")
        });
        if raw_extension != (format == visualysium_formats::FormatId::Raw) {
            return Err("Thumbnail unavailable: RAW filename and content disagree".into());
        }
        let started = std::time::Instant::now();
        let decoded = if format == FormatId::WebP && (1..=2560).contains(&edge) {
            visualysium_formats::decode_webp_fit_bgra8(file, edge, &limits, &request.cancel)
        } else {
            Ok(None)
        };
        let decoded = decoded.and_then(|fast| {
            if let Some((fit, source_dimensions)) = fast {
                Ok((
                    ThumbnailPixels::Bgra(fit),
                    source_dimensions,
                    "WebP 8-bit sRGB Fit".into(),
                ))
            } else {
                visualysium_formats::thumbnail_srgb8(file, edge, &limits, &request.cancel)
                    .map(unpack_thumbnail)
            }
        });
        super::loading_stage("browse_thumbnail_fit", started);
        match decoded {
            Ok((pixels, source, detail)) => {
                let tiny_jpeg = format == FormatId::Jpeg
                    && observed_len <= 64 * 1024
                    && source.into_iter().all(|side| side <= edge);
                persist_cache = !tiny_jpeg;
                (pixels, source, detail)
            }
            Err(FormatError::Core(CoreError::ResourceLimit(LimitKind::BufferBytes)))
                if active_tier != Tier::Large && request.cancel.check().is_ok() =>
            {
                return Ok(DecodeStep::Promote(active_tier.next(request)));
            }
            Err(FormatError::Unsupported("no bounded thumbnail route")) if edge <= 256 => {
                file.rewind().map_err(|error| error.to_string())?;
                let fallback_limits = limits.clone().with_resources(active_lane.clone());
                match super::legacy_thumbnail(file, &fallback_limits, edge, &request.cancel) {
                    Ok(fallback) => {
                        return valid(file)
                            .then_some(DecodeStep::Complete(fallback, source_stamp))
                            .ok_or_else(|| CHANGED.into());
                    }
                    Err(FormatError::Core(CoreError::ResourceLimit(LimitKind::BufferBytes)))
                        if active_tier != Tier::Large && request.cancel.check().is_ok() =>
                    {
                        return Ok(DecodeStep::Promote(active_tier.next(request)));
                    }
                    Err(error) => return Err(format!("Thumbnail unavailable: {error}")),
                }
            }
            Err(error) => return Err(format!("Thumbnail unavailable: {error}")),
        }
    };
    let (dimensions, mut pixels, reservation, native_bgra) = match image {
        ThumbnailPixels::Bgra(Bgra8Fit {
            dimensions,
            bgra,
            reservation,
        }) => (dimensions, bgra, reservation, true),
        ThumbnailPixels::Rgba(Srgb8Fit {
            dimensions,
            rgba,
            reservation,
        }) => (dimensions, rgba, reservation, false),
    };
    let [width, height] = dimensions;
    let display = resources
        .ui
        .reserve(pixels.len())
        .map_err(|_| UI_FULL.to_string())?;
    drop(reservation);
    let still_valid = if let Some(file) = file.as_ref() {
        valid(file)
    } else {
        path_valid()
    };
    if !still_valid {
        return Err(CHANGED.into());
    }
    if persist_cache {
        if let Some((cache, stamp)) = cache {
            let mut rgba = pixels.clone();
            if native_bgra {
                rgba_to_bgra_in_place(&mut rgba);
            }
            cache.write_async(
                stamp,
                edge,
                source_dimensions,
                dimensions,
                detail.clone(),
                rgba,
            );
        }
    }
    if !native_bgra {
        rgba_to_bgra_in_place(&mut pixels);
    }
    request.cancel.check().map_err(|error| error.to_string())?;
    let frame =
        DisplayFrame::reserved_premultiplied(width, height, width as usize * 4, pixels, display)?;
    Ok(DecodeStep::Complete(
        (frame, source_dimensions, detail),
        source_stamp,
    ))
}

enum ThumbnailPixels {
    Bgra(Bgra8Fit),
    Rgba(Srgb8Fit),
}

fn unpack_thumbnail(image: ThumbnailSrgb8) -> (ThumbnailPixels, [u32; 2], String) {
    (
        ThumbnailPixels::Rgba(image.pixels),
        image.source_dimensions,
        image.detail,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worker::{browser_worker as bw, Completion, Job, Task, Worker};
    use std::time::{Duration, Instant};
    type TestDecoder = dyn Fn(&Request, &Resources) -> Decoded + Send + Sync;
    impl ThumbnailWorker {
        fn with_decoder(decoder: Arc<TestDecoder>) -> Self {
            Self::spawn(
                2,
                Arc::new(move |request, resources, _, _| {
                    Outcome::Complete(decoder(request, resources), None)
                }),
            )
        }
    }
    fn request(serial: u64) -> Request {
        Request {
            serial,
            folder: 1,
            edge: None,
            speculative: false,
            entry: Arc::new(Entry {
                stamp: None,
                path: format!("{serial}.jpg").into(),
                name: format!("{serial}.jpg"),
                kind: "JPG".into(),
                directory: false,
                size: 0,
                modified: None,
            }),
            cancel: CancelToken::default(),
        }
    }

    #[test]
    fn thumbnail_completion_wakes_a_waiting_consumer_without_polling() {
        struct Notify(mpsc::Sender<()>);
        impl std::task::Wake for Notify {
            fn wake(self: Arc<Self>) {
                let _ = self.0.send(());
            }
        }

        let (send, ready) = mpsc::channel();
        let waker = std::task::Waker::from(Arc::new(Notify(send)));
        let mut context = std::task::Context::from_waker(&waker);
        let mut worker =
            ThumbnailWorker::with_decoder(Arc::new(|_, _| Err("test completion".into())));
        let mut notification = std::pin::pin!(worker.notification());
        assert!(std::future::Future::poll(notification.as_mut(), &mut context).is_pending());
        assert!(worker.enqueue(request(1)));
        ready.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(std::future::Future::poll(notification.as_mut(), &mut context).is_ready());
        assert_eq!(worker.poll().unwrap().request.serial, 1);
    }

    fn isolated_cache_root(test: &str) -> Option<std::path::PathBuf> {
        const CHILD: &str = "VISUALYSIUM_TEST_THUMB_CACHE_POLICY";
        let Some(root) = std::env::var_os(CHILD).map(std::path::PathBuf::from) else {
            let root = std::env::temp_dir().join(format!("vlys-{test}-{}", std::process::id()));
            std::fs::create_dir(&root).unwrap();
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    &format!("worker::thumbnail_worker::tests::{test}"),
                    "--nocapture",
                ])
                .env(CHILD, &root)
                .env("VISUALYSIUM_THUMB_CACHE_DIR", root.join("cache"))
                .output()
                .unwrap();
            std::fs::remove_dir_all(root).unwrap();
            assert!(
                output.status.success()
                    && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return None;
        };
        Some(root)
    }

    #[test]
    fn tiny_jpeg_skips_disk_cache_but_larger_jpegs_and_png_persist() {
        let Some(root) =
            isolated_cache_root("tiny_jpeg_skips_disk_cache_but_larger_jpegs_and_png_persist")
        else {
            return;
        };
        use std::io::Write;
        for (name, codec, width, padded, persists) in [
            ("tiny.jpg", "jpeg", 96, false, false),
            ("wide.jpg", "jpeg", 320, false, true),
            ("heavy.jpg", "jpeg", 96, true, true),
            ("small.png", "png", 96, false, true),
        ] {
            let path = root.join(name);
            let pixbuf =
                gtk::gdk_pixbuf::Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, false, 8, width, 64)
                    .unwrap();
            pixbuf.fill(0x305080ff);
            pixbuf.savev(&path, codec, &[]).unwrap();
            if padded {
                std::fs::OpenOptions::new()
                    .append(true)
                    .open(&path)
                    .unwrap()
                    .write_all(&[0; 64 * 1024])
                    .unwrap();
            }
            let meta = std::fs::metadata(&path).unwrap();
            let stamp = Stamp::new(meta.modified().unwrap(), meta.len()).unwrap();
            let cache = Cache::new(&path.canonicalize().unwrap(), meta.clone().into()).unwrap();
            let request = Request {
                entry: Arc::new(Entry {
                    stamp: None,
                    path,
                    name: name.into(),
                    kind: codec.to_uppercase(),
                    directory: false,
                    size: meta.len(),
                    modified: meta.modified().ok(),
                }),
                ..request(1)
            };
            let (_, dimensions, _) = decode_image(&request, &Resources::default(), Tier::Light)
                .unwrap()
                .unwrap();
            crate::thumbnail_cache::flush_writes();
            assert_eq!(dimensions, [width as u32, 64]);
            assert_eq!(
                cache
                    .read(stamp, 256, &ResourceLimits::default(), &request.cancel)
                    .is_some(),
                persists,
                "{name}"
            );
        }
    }

    #[test]
    fn webp_thumbnail_vyt_round_trip_keeps_red_and_blue_in_opaque_and_alpha_records() {
        let Some(root) = isolated_cache_root(
            "webp_thumbnail_vyt_round_trip_keeps_red_and_blue_in_opaque_and_alpha_records",
        ) else {
            return;
        };
        // Lossless 32×16 WebPs with an opaque red left half and blue right half.
        let opaque = b"RIFF&\0\0\0WEBPVP8L\x19\0\0\0/\x1f\xc0\x03\0\x0f\x10\xf3\xbf\xff\xf3\x1f\x0e\x04\x02I\xfe\xd2\x03,\x10\xd1\xff(^\0";
        let translucent = b"RIFF&\0\0\0WEBPVP8L\x1a\0\0\0/\x1f\xc0\x03\x10\x0f\x10\xfb?\xff\x0f\xfc\x8f\x0a\x02\x81$\x7f\xe9\x01\x16\x88\xe8\x7fP/";
        for (name, bytes, alpha) in [
            ("opaque.webp", opaque, 255),
            ("translucent.webp", translucent, 128),
        ] {
            let path = root.join(name);
            std::fs::write(&path, bytes).unwrap();
            let meta = std::fs::metadata(&path).unwrap();
            let request = Request {
                entry: Arc::new(Entry {
                    stamp: None,
                    path,
                    name: name.into(),
                    kind: "WEBP".into(),
                    directory: false,
                    size: meta.len(),
                    modified: meta.modified().ok(),
                }),
                ..request(1)
            };
            let photo = super::super::viewing::WarmFits::default()
                .open(
                    &request.entry.path,
                    16,
                    true,
                    &mut super::super::viewing::FitRenderer::new(),
                    &request.cancel,
                )
                .unwrap()
                .expect("scaled WebP viewer fit");
            assert_eq!(photo.source.dimensions, [32, 16]);
            assert_eq!(photo.fit.dimensions(), [16, 8]);
            assert_eq!(photo.fit.pixel_rgb(3, 4), Some([255, 0, 0]));
            assert_eq!(photo.fit.pixel_rgb(13, 4), Some([0, 0, 255]));
            assert!(photo.decoded.is_none());
            let resources = Resources::default();
            let (cold, source, _) = decode_image(&request, &resources, Tier::Light)
                .unwrap()
                .expect("cold WebP thumbnail");
            assert_eq!(source, [32, 16]);
            assert_eq!(cold.pixel_rgb(6, 8), Some([255, 0, 0]));
            assert_eq!(cold.pixel_rgb(25, 8), Some([0, 0, 255]));
            assert_eq!(cold.bgra_rows().nth(8).unwrap()[25 * 4 + 3], alpha);
            crate::thumbnail_cache::flush_writes();
            let (warm, _, _) = decode_image(&request, &resources, Tier::CacheOnly)
                .unwrap()
                .expect("persisted .vyt cache hit");
            if alpha == 128 {
                assert_eq!(warm.as_ref(), cold.as_ref());
            }
            for x in [6, 25] {
                let cold = cold.pixel_rgb(x, 8).unwrap();
                let warm = warm.pixel_rgb(x, 8).unwrap();
                assert!(cold.into_iter().zip(warm).all(|(a, b)| a.abs_diff(b) <= 3));
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn thumbnail_disk_misses_replacement_with_same_size_and_mtime() {
        let Some(root) =
            isolated_cache_root("thumbnail_disk_misses_replacement_with_same_size_and_mtime")
        else {
            return;
        };
        let path = root.join("photo.png");
        let replacement = root.join("replacement.png");
        let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../visualysium-formats/tests/data/common-raster/rgba16.png");
        std::fs::copy(&source, &path).unwrap();
        let mut request = request(1);
        let entry = Arc::make_mut(&mut request.entry);
        entry.path = path.clone();
        entry.stamp = FileStamp::read(&path);
        (entry.size, entry.modified) = entry.stamp.unwrap().size_and_modified();
        let resources = Resources::default();
        decode_image(&request, &resources, Tier::Normal)
            .unwrap()
            .unwrap();
        crate::thumbnail_cache::flush_writes();
        assert!(decode_image(&request, &resources, Tier::CacheOnly)
            .unwrap()
            .is_some());
        std::fs::copy(&source, &replacement).unwrap();
        std::fs::File::open(&replacement)
            .unwrap()
            .set_modified(request.entry.modified.unwrap())
            .unwrap();
        std::fs::rename(replacement, &path).unwrap();
        assert!(decode_image(&request, &resources, Tier::CacheOnly).is_err());
        Arc::make_mut(&mut request.entry).stamp = FileStamp::read(&path);
        assert!(decode_image(&request, &resources, Tier::CacheOnly)
            .unwrap()
            .is_none());
    }

    #[test]
    fn warm_large_file_completes_in_cache_only_lane() {
        let Some(root) = isolated_cache_root("warm_large_file_completes_in_cache_only_lane") else {
            return;
        };
        let path = root.join("large.jpg");
        let pixels =
            gtk::gdk_pixbuf::Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, false, 8, 320, 64)
                .unwrap();
        pixels.fill(0x305080ff);
        pixels.savev(&path, "jpeg", &[]).unwrap();
        let size = (4 << 20) + 1;
        std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(size)
            .unwrap();
        let entry = Arc::new(Entry {
            modified: std::fs::metadata(&path).unwrap().modified().ok(),
            path,
            size,
            ..(*request(0).entry).clone()
        });
        let (started, starts) = mpsc::channel();
        let mut worker = ThumbnailWorker::spawn(
            2,
            Arc::new(move |request, resources, pool, tier| {
                started.send(tier).unwrap();
                decode_with_pool(request, resources, pool, tier)
            }),
        );
        for serial in 0..2 {
            assert!(worker.enqueue(Request {
                entry: entry.clone(),
                ..request(serial)
            }));
            let deadline = Instant::now() + Duration::from_secs(5);
            let finished = loop {
                if let Some(done) = worker.poll() {
                    break done;
                }
                assert!(Instant::now() < deadline, "thumbnail did not complete");
                thread::sleep(Duration::from_millis(1));
            };
            let (frame, dimensions, _) = finished.result.unwrap();
            assert_eq!(dimensions, [320, 64]);
            assert_eq!(frame.bgra_rows().next().unwrap().len(), 256 * 4);
            let tiers: Vec<_> = starts.try_iter().collect();
            if serial == 0 {
                // Single-hop cold miss upgrades inline without returning through GTK.
                assert_eq!(tiers, [Tier::CacheOnly]);
                crate::thumbnail_cache::flush_writes();
            } else {
                assert_eq!(tiers, [Tier::CacheOnly]);
                assert_eq!(tiers[0].budget(None), (4 << 20, 8 << 20));
            }
        }
    }

    #[test]
    fn selected_preview_decodes_above_the_tile_edge() {
        let root = std::env::temp_dir().join(format!("vlys-preview-edge-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("photo.png");
        let pixels =
            gtk::gdk_pixbuf::Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, false, 8, 768, 512)
                .unwrap();
        pixels.fill(0x305080ff);
        pixels.savev(&path, "png", &[]).unwrap();
        let metadata = std::fs::metadata(&path).unwrap();
        let request = Request {
            edge: Some(384),
            entry: Arc::new(Entry {
                stamp: None,
                path,
                name: "photo.png".into(),
                kind: "PNG".into(),
                directory: false,
                size: metadata.len(),
                modified: metadata.modified().ok(),
            }),
            ..request(1)
        };
        let result = decode_image(&request, &Resources::default(), Tier::Normal);
        std::fs::remove_dir_all(root).unwrap();
        let (frame, original, _) = result.unwrap().unwrap();
        assert_eq!(original, [768, 512]);
        assert_eq!(frame.bgra_rows().next().unwrap().len(), 384 * 4);
        assert_eq!(frame.bgra_rows().count(), 256);
    }

    #[test]
    fn large_rgba16_png_produces_a_browse_tile() {
        use gtk::gio::{self, prelude::*};
        use std::io::Write;

        fn png_chunk(file: &mut std::fs::File, kind: &[u8; 4], data: &[u8]) {
            file.write_all(&(data.len() as u32).to_be_bytes()).unwrap();
            file.write_all(kind).unwrap();
            file.write_all(data).unwrap();
            let mut crc = !0u32;
            for &byte in kind.iter().chain(data) {
                crc ^= u32::from(byte);
                for _ in 0..8 {
                    crc = (crc >> 1) ^ (0xedb8_8320 * (crc & 1));
                }
            }
            file.write_all(&(!crc).to_be_bytes()).unwrap();
        }

        let Some(root) = isolated_cache_root("large_rgba16_png_produces_a_browse_tile") else {
            return;
        };
        let path = root.join("rgba16.png");
        let [width, height] = [6000u32, 4000u32];
        let memory = gio::MemoryOutputStream::new_resizable();
        let compressor = gio::ZlibCompressor::new(gio::ZlibCompressorFormat::Zlib, 1);
        let mut writer = gio::ConverterOutputStream::new(&memory, &compressor).into_write();
        let mut row = vec![0; 1 + width as usize * 8];
        for pixel in row[1..].chunks_exact_mut(8) {
            pixel.copy_from_slice(&[0xff, 0xff, 0, 0, 0, 0, 0xff, 0xff]);
        }
        for _ in 0..height {
            writer.write_all(&row).unwrap();
        }
        writer
            .into_output_stream()
            .close(gio::Cancellable::NONE)
            .unwrap();
        let compressed = memory.steal_as_bytes();
        let mut file = std::fs::File::create(&path).unwrap();
        file.write_all(b"\x89PNG\r\n\x1a\n").unwrap();
        let mut header = [0; 13];
        header[..4].copy_from_slice(&width.to_be_bytes());
        header[4..8].copy_from_slice(&height.to_be_bytes());
        header[8..10].copy_from_slice(&[16, 6]); // 16-bit RGBA
        png_chunk(&mut file, b"IHDR", &header);
        png_chunk(&mut file, b"IDAT", &compressed);
        png_chunk(&mut file, b"IEND", &[]);
        drop(file);

        let mut worker = ThumbnailWorker::new();
        let metadata = std::fs::metadata(&path).unwrap();
        assert!(worker.enqueue(Request {
            entry: Arc::new(Entry {
                size: metadata.len(),
                modified: metadata.modified().ok(),
                path,
                name: "rgba16.png".into(),
                kind: "PNG".into(),
                ..(*request(0).entry).clone()
            }),
            ..request(1)
        }));
        let deadline = Instant::now() + Duration::from_secs(60);
        let finished = loop {
            if let Some(done) = worker.poll() {
                break done;
            }
            assert!(Instant::now() < deadline, "high-depth thumbnail stalled");
            thread::sleep(Duration::from_millis(1));
        };
        assert_eq!(finished.request.serial, 1);
        let (frame, dimensions, _) = finished.result.unwrap();
        assert_eq!(dimensions, [width, height]);
        assert_eq!(frame.bgra_rows().count(), 170);
        let row = frame.bgra_rows().next().unwrap();
        assert_eq!(row.len(), 256 * 4);
        assert_eq!(&row[..4], &[0, 0, 255, 255]);
    }

    #[test]
    fn two_normal_lanes_decode_24mp_jpeg_png_and_tiff() {
        let root = std::env::temp_dir().join(format!("vlys-preview-large-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let pixels =
            gtk::gdk_pixbuf::Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, false, 8, 6000, 4000)
                .unwrap();
        pixels.fill(0x305080ff);
        for codec in ["jpeg", "png", "tiff"] {
            let path = root.join(format!("large.{codec}"));
            pixels.savev(&path, codec, &[]).unwrap();
            let metadata = std::fs::metadata(&path).unwrap();
            if codec == "jpeg" {
                let resources = Resources::new(128 << 20, 32 << 20, 1, 8 << 20).unwrap();
                let limits = ResourceLimits::default().with_resources(resources);
                let mut file = std::fs::File::open(&path).unwrap();
                let image = visualysium_formats::thumbnail_srgb8(
                    &mut file,
                    256,
                    &limits,
                    &CancelToken::default(),
                )
                .unwrap();
                assert_eq!(image.source_dimensions, [6000, 4000]);
            }
            let (started, starts) = mpsc::channel();
            let (release, gate) = mpsc::channel();
            let gate = Mutex::new(gate);
            let mut pool = ThumbnailWorker::spawn(
                2,
                Arc::new(move |request, resources, pool, tier| {
                    if matches!(tier, Tier::CacheOnly | Tier::Light) {
                        return Outcome::Promote(None);
                    }
                    if tier == Tier::Normal {
                        started.send(()).unwrap();
                        gate.lock()
                            .unwrap()
                            .recv_timeout(Duration::from_secs(5))
                            .unwrap();
                    }
                    let outcome = decode_with_pool(request, resources, pool, tier);
                    if tier == Tier::Normal && matches!(codec, "jpeg" | "png") {
                        assert!(matches!(outcome, Outcome::Complete(Ok(_), _)));
                    }
                    outcome
                }),
            );
            for serial in 0..2 {
                assert!(pool.enqueue(Request {
                    entry: Arc::new(Entry {
                        stamp: None,
                        path: path.clone(),
                        name: format!("large.{codec}"),
                        kind: codec.into(),
                        directory: false,
                        size: metadata.len(),
                        modified: metadata.modified().ok()
                    }),
                    ..request(serial)
                }));
            }
            let deadline = Instant::now() + Duration::from_secs(10);
            let mut admitted = 0;
            while admitted < 2 {
                assert!(pool.poll().is_none());
                admitted += starts.try_iter().count();
                assert!(
                    Instant::now() < deadline,
                    "{codec} two normal lane admission"
                );
                thread::sleep(Duration::from_millis(1));
            }
            assert_eq!(pool.resources.scratch.used(), 320 << 20);
            assert_eq!(pool.resources.cpu.used(), 256 << 20);
            release.send(()).unwrap();
            release.send(()).unwrap();
            for _ in 0..2 {
                let deadline = Instant::now() + Duration::from_secs(15);
                loop {
                    if let Some(done) = pool.poll() {
                        let (frame, dimensions, _) = done
                            .result
                            .unwrap_or_else(|error| panic!("{codec}: {error}"));
                        assert_eq!(dimensions, [6000, 4000]);
                        assert_eq!(frame.bgra_rows().next().unwrap().len(), 256 * 4);
                        break;
                    }
                    assert!(Instant::now() < deadline, "{codec} decode completion");
                    thread::sleep(Duration::from_millis(1));
                }
            }
            assert_eq!(pool.resources.scratch.used(), 0);
            assert_eq!(pool.resources.cpu.used(), 0);
            assert_eq!(pool.resources.ui.used(), 0);
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn six_normal_lanes_run_simultaneously_in_an_eight_thread_pool() {
        let (started, starts) = mpsc::channel();
        let gate = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let mut worker = ThumbnailWorker::spawn(
            8,
            Arc::new({
                let gate = gate.clone();
                move |request, _, _, tier| {
                    started.send(request.serial).unwrap();
                    if tier == Tier::CacheOnly {
                        return Outcome::Complete(Err("test cache completion".into()), None);
                    }
                    assert_eq!(tier, Tier::Normal);
                    let (released, wake) = &*gate;
                    let (released, _) = wake
                        .wait_timeout_while(
                            released.lock().unwrap(),
                            Duration::from_secs(5),
                            |released| !*released,
                        )
                        .unwrap();
                    assert!(*released, "test did not release the Normal lanes");
                    Outcome::Complete(Err("test completion".into()), None)
                }
            }),
        );
        for serial in 0..8 {
            assert!(worker.enqueue(Request {
                entry: Arc::new(Entry {
                    size: 24_000_000 * 3,
                    ..(*request(serial).entry).clone()
                }),
                ..request(serial)
            }));
        }
        for serial in 0..6 {
            starts
                .recv_timeout(Duration::from_secs(2))
                .unwrap_or_else(|_| panic!("Normal lane {} did not start", serial + 1));
        }
        assert_eq!(worker.pending.len(), 2);
        assert_eq!(worker.resources.cpu.used(), 768 << 20);
        assert_eq!(worker.resources.scratch.used(), 960 << 20);
        assert!(worker.enqueue(Request {
            entry: Arc::new(Entry {
                modified: Some(std::time::SystemTime::UNIX_EPOCH),
                ..(*request(8).entry).clone()
            }),
            ..request(8)
        }));
        assert_eq!(starts.recv_timeout(Duration::from_secs(2)).unwrap(), 8);
        let (released, wake) = &*gate;
        *released.lock().unwrap() = true;
        wake.notify_all();
    }

    #[test]
    fn only_supplied_visible_items_are_scheduled_selected_first_once() {
        let selected = request(3).entry;
        let visible = request(1).entry;
        let offscreen = request(2).entry;
        let ordered = visible_candidates(vec![
            (1, visible.clone()),
            (2, selected.clone()),
            (0, selected.clone()),
        ]);
        assert_eq!(ordered.len(), 2);
        assert_eq!(ordered[0].path, selected.path);
        assert_eq!(ordered[1].path, visible.path);
        assert!(!ordered.iter().any(|e| e.path == offscreen.path));
    }
    #[test]
    fn speculative_admission_leaves_the_second_lane_for_visible_work() {
        let (started, starts) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        let gate = Mutex::new(gate);
        let mut worker = ThumbnailWorker::spawn(
            2,
            Arc::new(move |request, _, _, tier| {
                if tier == Tier::Light {
                    return Outcome::Promote(None);
                }
                started.send(request.serial).unwrap();
                if request.serial == 1 {
                    let _ = gate.lock().unwrap().recv_timeout(Duration::from_secs(5));
                }
                Outcome::Complete(Err("test completion".into()), None)
            }),
        );
        let wait_for_normal = |worker: &mut ThumbnailWorker| {
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                if let Ok(serial) = starts.try_recv() {
                    return serial;
                }
                worker.poll();
                assert!(
                    Instant::now() < deadline,
                    "visible job never entered Normal"
                );
                thread::yield_now();
            }
        };
        assert!(worker.can_speculate());
        assert!(worker.enqueue(request(1)));
        assert_eq!(wait_for_normal(&mut worker), 1);
        let speculative = Request {
            speculative: true,
            ..request(2)
        };
        assert!(!worker.can_speculate());
        assert!(!worker.enqueue(speculative));
        assert!(!worker.has_speculative_capacity(Tier::Normal, None));
        assert!(worker.enqueue(request(3)));
        assert_eq!(wait_for_normal(&mut worker), 3);
        release.send(()).unwrap();
    }

    #[test]
    fn saturated_worker_defers_each_visible_request_until_a_slot_drains() {
        let (started, starts) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        let gate = Mutex::new(gate);
        let mut worker = ThumbnailWorker::with_decoder(Arc::new(move |request, _| {
            started.send(request.serial).unwrap();
            gate.lock().unwrap().recv().unwrap();
            request.cancel.check().unwrap();
            Err("test completion".into())
        }));
        let mut visible: VecDeque<_> = (0..((PENDING_MULT + 1) * worker.count) as u64 + 1)
            .map(request)
            .collect();
        let mut finished = std::collections::HashSet::new();
        let expected = visible.len();
        while finished.len() != expected {
            while worker.can_start_visible() {
                let Some(next) = visible.pop_front() else {
                    break;
                };
                assert!(worker.enqueue(next));
            }
            starts
                .recv_timeout(Duration::from_secs(2))
                .expect("accepted decode starts");
            if !visible.is_empty() {
                assert!(
                    !worker.can_start_visible(),
                    "visible demand stays with the caller while full"
                );
            }
            release.send(()).unwrap();
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                if let Some(done) = worker.poll() {
                    assert!(done.request.cancel.check().is_ok());
                    assert!(finished.insert(done.request.serial));
                    break;
                }
                assert!(Instant::now() < deadline);
                thread::sleep(Duration::from_millis(1));
            }
        }
        assert!(visible.is_empty());
    }
    #[test]
    fn blocked_thumbnail_does_not_block_browser_or_document_and_queues_retire_on_close() {
        let (started, starts) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        let gate = Arc::new(Mutex::new(gate));
        let mut thumbnails = ThumbnailWorker::with_decoder(Arc::new(move |request, resources| {
            let _permit = resources
                .decode
                .acquire_cancel(&request.cancel)
                .map_err(|e| e.to_string())?;
            let _reservation = resources.cpu.reserve(1024).map_err(|e| e.to_string())?;
            started.send(()).unwrap();
            gate.lock().unwrap().recv().unwrap();
            Err("controlled decoder failure".into())
        }));
        for serial in 0..thumbnails.count as u64 {
            assert!(thumbnails.enqueue(request(serial)));
            starts.recv_timeout(Duration::from_secs(2)).unwrap();
        }
        assert_eq!(
            thumbnails.resources.cpu.used(),
            thumbnails.count * (32 << 20)
        );
        for serial in 10..10 + (PENDING_MULT * thumbnails.count) as u64 {
            assert!(thumbnails.enqueue(request(serial)));
        }
        assert!(!thumbnails.enqueue(request(99)));
        assert_eq!(thumbnails.pending.len(), PENDING_MULT * thumbnails.count);
        let mut browser = bw::BrowserWorker::new();
        let root =
            std::env::temp_dir().join(format!("vlys-t041-independent-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("photo.jpg"), b"facts").unwrap();
        browser.enqueue(bw::Request {
            serial: 1,
            folder: 1,
            path: root.clone(),
            cancel: CancelToken::default(),
            task: bw::Task::View {
                refresh: true,
                view: bw::View::default(),
            },
        });
        let mut document = Worker::new();
        document
            .enqueue(Job {
                tab: 1,
                ticket: 1,
                cancel: CancelToken::default(),
                task: Task::New(2, 2),
            })
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let (mut browsed, mut opened) = (false, false);
        while !browsed || !opened {
            if let Some(done) = browser.poll() {
                assert!(done.result.is_ok());
                browsed = true;
            }
            if let Some(done) = document.poll() {
                assert!(matches!(done.completion, Completion::Open(Ok(_))));
                opened = true;
            }
            assert!(Instant::now() < deadline, "independent dispatch timeout");
            thread::sleep(Duration::from_millis(1));
        }
        assert!(
            thumbnails.poll().is_none(),
            "decoder remains deliberately blocked"
        );
        thumbnails.cancel();
        assert!(thumbnails.pending.is_empty());
        assert_eq!(
            thumbnails.active.len(),
            thumbnails.count,
            "cancellation does not free executing slots"
        );
        let started = Instant::now();
        thumbnails.shutdown();
        browser.shutdown();
        document.shutdown();
        assert!(started.elapsed() < Duration::from_millis(100));
        for _ in 0..thumbnails.count {
            release.send(()).unwrap();
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while !thumbnails.finished() || !browser.finished() || !document.finished() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(thumbnails.resources.cpu.used(), 0);
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn thumbnail_decode_pool_is_independent_and_display_admission_retains_charges() {
        let resources = Resources::new(128 << 20, 64 << 20, 1, 32 << 20).unwrap();
        let document = Resources::default();
        document.decode.configure(1).unwrap();
        let _document_permit = document.decode.acquire().unwrap();
        let token = CancelToken::default();
        let _independent = resources.decode.acquire_cancel(&token).unwrap();
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../visualysium-formats/tests/data/common-raster/baseline.jpg");
        let frame = super::super::thumbnail_with_resources(&root, &token, resources.clone())
            .unwrap()
            .0;
        assert_eq!(resources.ui.used(), 256 * 256 * 4);
        drop(frame);
        assert_eq!(resources.ui.used(), 0);
        let all = resources.ui.reserve(32 << 20).unwrap();
        assert!(super::super::thumbnail_with_resources(&root, &token, resources.clone()).is_err());
        drop(all);
        assert_eq!(resources.cpu.used(), 0);
        assert_eq!(resources.scratch.used(), 0);
    }

    #[test]
    fn unknown_size_entry_decodes_with_observed_metadata_and_hits_warm_cache() {
        let Some(root) = isolated_cache_root(
            "unknown_size_entry_decodes_with_observed_metadata_and_hits_warm_cache",
        ) else {
            return;
        };
        let path = root.join("photo.jpg");
        let pixels =
            gtk::gdk_pixbuf::Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, false, 8, 320, 160)
                .unwrap();
        pixels.fill(0x4080c0ff);
        pixels.savev(&path, "jpeg", &[]).unwrap();
        let meta = std::fs::metadata(&path).unwrap();
        let entry = Arc::new(Entry {
            stamp: None,
            path,
            name: "photo.jpg".into(),
            kind: "JPG".into(),
            directory: false,
            size: crate::browser::UNKNOWN_SIZE,
            modified: None,
        });
        let (started, starts) = mpsc::channel();
        let mut worker = ThumbnailWorker::spawn(
            2,
            Arc::new(move |request, resources, pool, tier| {
                started.send(tier).unwrap();
                decode_with_pool(request, resources, pool, tier)
            }),
        );
        for serial in 0..2 {
            assert!(worker.enqueue(Request {
                entry: entry.clone(),
                ..request(serial)
            }));
            let deadline = Instant::now() + Duration::from_secs(5);
            let done = loop {
                if let Some(done) = worker.poll() {
                    break done;
                }
                assert!(Instant::now() < deadline, "thumbnail did not finish");
                thread::sleep(Duration::from_millis(1));
            };
            let (_, dims, _) = done.result.unwrap();
            assert_eq!(dims, [320, 160]);
            let (obs_size, obs_mod) = done
                .observed
                .expect("observed metadata returned")
                .size_and_modified();
            assert_eq!(obs_size, meta.len());
            assert_eq!(obs_mod, meta.modified().ok());
            let tiers: Vec<_> = starts.try_iter().collect();
            if serial == 0 {
                assert_eq!(tiers, [Tier::CacheOnly]);
                crate::thumbnail_cache::flush_writes();
            } else {
                assert_eq!(tiers, [Tier::CacheOnly]);
            }
        }
    }

    #[test]
    fn prune_cancelled_frees_queue_slots_and_promotes_speculative() {
        let (started, starts) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        let gate = Mutex::new(gate);
        let mut worker = ThumbnailWorker::with_decoder(Arc::new(move |request, _| {
            started.send(request.serial).unwrap();
            let _ = gate.lock().unwrap().recv_timeout(Duration::from_secs(5));
            Err("test completion".into())
        }));
        for serial in 0..worker.count as u64 {
            assert!(worker.enqueue(request(serial)));
            starts.recv_timeout(Duration::from_secs(2)).unwrap();
        }
        let mut tokens = Vec::new();
        for serial in 10..10 + (PENDING_MULT * worker.count) as u64 {
            let req = request(serial);
            tokens.push(req.cancel.clone());
            assert!(worker.enqueue(req));
        }
        assert!(!worker.can_start_visible());
        for token in &tokens {
            token.cancel();
        }
        let pruned = worker.prune_cancelled();
        assert_eq!(pruned.len(), PENDING_MULT * worker.count);
        assert!(worker.can_start_visible());
        let mut spec = request(200);
        spec.speculative = true;
        worker.pending.push_back(Work {
            request: spec,
            tier: Tier::Light,
            queued: Instant::now(),
        });
        worker.promote_speculative(200);
        assert!(!worker.pending.back().unwrap().request.speculative);
        for _ in 0..worker.count {
            let _ = release.send(());
        }
    }
}
