#[path = "browser_worker.rs"]
pub(crate) mod browser_worker;
#[path = "thumbnail_worker.rs"]
pub(crate) mod thumbnail_worker;
#[path = "viewing.rs"]
pub(crate) mod viewing;
// Document lane preserves first-frame ordering independently of optional Browser work.
use crate::{
    canvas::{DisplayFrame, MAX_DISPLAY_BYTES},
    editor::{self, Session},
    view::RenderRegion,
};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex,
    },
    task::{Poll, Waker},
    thread,
};
use visualysium_core::*;
use visualysium_formats::{native::*, *};

pub type TabId = u64;
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrameIdentity {
    pub tab: TabId,
    pub serial: u64,
    pub document: DocumentId,
    pub revision: Revision,
    pub state: StateId,
    pub preview: Option<PreviewId>,
    pub view: u64,
    pub colour: ContentHash,
    pub region: crate::view::RenderRegion,
}
// Opt-in evidence for the existing native smoke harness. Keep normal operation
// free of retained probe records, and bound even explicitly enabled captures.
static LOADING_PUBLICATIONS: std::sync::Mutex<VecDeque<(FrameIdentity, [u32; 2], bool)>> =
    std::sync::Mutex::new(VecDeque::new());

pub fn take_loading_publications() -> Vec<(FrameIdentity, [u32; 2], bool)> {
    LOADING_PUBLICATIONS.lock().unwrap().drain(..).collect()
}

pub(crate) fn loading_publication(identity: &FrameIdentity, dimensions: [u32; 2], dirty: bool) {
    if std::env::var_os("VISUALYSIUM_OPEN_PROBE").is_some() {
        eprintln!(
            "open_probe publication identity={identity:?} dimensions={dimensions:?} dirty={dirty}"
        );
        let mut records = LOADING_PUBLICATIONS.lock().unwrap();
        if records.len() == 32 {
            records.pop_front();
        }
        records.push_back((identity.clone(), dimensions, dirty));
    }
}

pub(crate) fn loading_stage(stage: &str, started: std::time::Instant) {
    if std::env::var_os("VISUALYSIUM_OPEN_PROBE").is_some() {
        eprintln!(
            "open_probe stage={stage} us={}",
            started.elapsed().as_micros()
        );
    }
}
impl FrameIdentity {
    pub(crate) fn matches_pixels(&self, other: &Self) -> bool {
        self.tab == other.tab
            && self.document == other.document
            && self.revision == other.revision
            && self.state == other.state
            && self.preview == other.preview
            && self.colour == other.colour
            && self.region == other.region
    }

    pub fn new(
        tab: TabId,
        serial: u64,
        snapshot: &DocumentSnapshot,
        preview: Option<PreviewId>,
        view: u64,
    ) -> Self {
        Self {
            tab,
            serial,
            document: snapshot.document,
            revision: snapshot.revision,
            state: snapshot.state_id,
            preview,
            view,
            colour: ColourPipeline::working().hash(),
            region: crate::view::RenderRegion::full([
                snapshot.state.canvas().width,
                snapshot.state.canvas().height,
            ]),
        }
    }
}
pub enum Opened {
    Editable(Box<Session>),
    Viewing(Box<viewing::ViewedPhoto>),
    ReadOnly {
        frame: DisplayFrame,
        dimensions: [u32; 2],
        reason: String,
        opened_file: Option<viewing::FileStamp>,
    },
}
pub struct PreparedExport {
    pub capture: DocumentSnapshot,
    pub path: PathBuf,
    pub settings: export::ExportSettings,
    pub expected: FileFingerprint,
}
#[derive(Clone, Copy, Debug)]
pub struct PreservedDetail {
    pub view: crate::view::View,
    pub from_dimensions: [u32; 2],
    pub viewport: [f64; 2],
    pub scale: i32,
}

pub enum Task {
    Selection {
        identity: FrameIdentity,
        snapshot: DocumentSnapshot,
        request: crate::selection::Request,
        preview: bool,
    },
    SelectionDisplay {
        identity: FrameIdentity,
        snapshot: DocumentSnapshot,
        prepared: Option<Arc<PreparedMask>>,
    },
    Open(PathBuf),
    OpenFallback {
        path: PathBuf,
        stamp: viewing::FileStamp,
    },
    ViewOpen {
        path: PathBuf,
        edge: u32,
        use_warm_fit: bool,
        detail: Option<PreservedDetail>,
    },
    WarmFit {
        path: PathBuf,
        edge: u32,
    },
    ViewDetail {
        source: viewing::ViewSource,
        region: crate::view::RenderRegion,
        opening: bool,
    },
    PrepareViewing(viewing::ViewSource),
    New(u32, u32),
    Render {
        identity: FrameIdentity,
        current: DocumentSnapshot,
        opening: Option<DocumentSnapshot>,
    },
    Save {
        coordinator: SaveCoordinator,
        capture: ProjectSnapshot,
        path: PathBuf,
        options: SaveOptions,
    },
    Export {
        capture: DocumentSnapshot,
        path: PathBuf,
        policy: export::DestinationPolicy,
        settings: export::ExportSettings,
    },
    PrepareExport {
        capture: DocumentSnapshot,
        path: PathBuf,
        settings: export::ExportSettings,
    },
}
pub struct Job {
    pub tab: TabId,
    pub ticket: u64,
    pub cancel: CancelToken,
    pub task: Task,
}
pub enum Completion {
    WarmFit,
    ViewDetail {
        region: crate::view::RenderRegion,
        result: Result<DisplayFrame, String>,
    },
    PrepareViewing(Result<Box<Session>, String>),
    Selection {
        identity: FrameIdentity,
        preview: bool,
        result: Result<(Arc<PreparedMask>, crate::selection::Coverage), String>,
    },
    SelectionDisplay {
        identity: FrameIdentity,
        result: Result<
            (
                Option<crate::selection::Display>,
                Option<crate::selection::Coverage>,
            ),
            String,
        >,
    },
    List(Result<Vec<crate::browser::Entry>, String>),
    Thumbnail {
        path: PathBuf,
        result: Result<(DisplayFrame, [u32; 2], String), String>,
    },
    Open(Result<Opened, String>),
    Render {
        identity: FrameIdentity,
        frames: Result<(DisplayFrame, Option<DisplayFrame>), String>,
    },
    Save {
        coordinator: SaveCoordinator,
        result: Result<SaveReceipt, String>,
    },
    Export(Result<export::FileExportReceipt, export::FileExportError>),
    ExportPrepared(Result<Box<PreparedExport>, String>),
}
pub struct Finished {
    pub tab: TabId,
    pub ticket: u64,
    pub completion: Completion,
}
pub struct Worker {
    wake: CompletionWake,
    send: Option<mpsc::SyncSender<Job>>,
    receive: mpsc::Receiver<Finished>,
    pending: VecDeque<Job>,
    active: Option<ActiveJob>,
    handle: Option<thread::JoinHandle<()>>,
    views: ViewPool,
    hardware_gpu: Arc<AtomicBool>,
    vulkan_initialized: Arc<AtomicBool>,
}
#[derive(Clone, Default)]
pub(crate) struct CompletionWake(Arc<Mutex<(bool, Option<Waker>)>>);

impl CompletionWake {
    pub(crate) fn signal(&self) {
        let waker = {
            let mut ready = self.0.lock().expect("completion notification");
            ready.0 = true;
            ready.1.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    pub(crate) fn notification(&self) -> impl std::future::Future<Output = ()> + use<> {
        let wake = self.clone();
        std::future::poll_fn(move |context| {
            let mut ready = wake.0.lock().expect("completion notification");
            if std::mem::take(&mut ready.0) {
                Poll::Ready(())
            } else {
                ready.1 = Some(context.waker().clone());
                Poll::Pending
            }
        })
    }
}
struct ActiveJob {
    tab: TabId,
    cancel: CancelToken,
    kind: u8,
    fit: Option<(PathBuf, u32)>,
    adopted: Option<Job>,
    retries: u8,
    contended: bool,
}

impl ActiveJob {
    fn new(job: &Job, kind: u8) -> Self {
        let fit = fit_key(&job.task).map(|(path, edge)| (path.to_owned(), edge));
        Self {
            tab: job.tab,
            cancel: job.cancel.clone(),
            kind,
            fit,
            adopted: None,
            retries: 0,
            contended: false,
        }
    }

    fn cancel(&self) {
        self.cancel.cancel();
        if let Some(job) = &self.adopted {
            job.cancel.cancel();
        }
    }
}

const INTERACTIVE: u8 = 0;
const PANE_OPEN: u8 = 1;
const PANE_REFRESH: u8 = 2;
const WARM: u8 = 3;

fn view_kind(task: &Task) -> Option<u8> {
    match task {
        Task::ViewOpen {
            use_warm_fit: true, ..
        } => Some(INTERACTIVE),
        Task::ViewOpen { .. } | Task::ViewDetail { opening: true, .. } => Some(PANE_OPEN),
        Task::ViewDetail { .. } => Some(PANE_REFRESH),
        Task::WarmFit { .. } => Some(WARM),
        _ => None,
    }
}

fn fit_key(task: &Task) -> Option<(&Path, u32)> {
    match task {
        Task::WarmFit { path, edge } | Task::ViewOpen { path, edge, .. } => Some((path, *edge)),
        _ => None,
    }
}

struct ViewPool {
    pending: VecDeque<PendingView>,
    lanes: Vec<ViewLane>,
    warm_edge: Option<u32>,
    decoded: Arc<Mutex<viewing::DecodedPhotos>>,
    resources: limits::Resources,
}

struct PendingView {
    job: Job,
    retries: u8,
}

impl PendingView {
    fn serial_retry(&self) -> bool {
        self.retries > 0
    }
}

struct ViewLane {
    send: Option<mpsc::SyncSender<Job>>,
    receive: mpsc::Receiver<ViewDone>,
    active: Option<ActiveJob>,
    handle: Option<thread::JoinHandle<()>>,
}

enum ViewDone {
    Finished(Finished),
    BufferBytes(Job),
    Fallback(Job),
    WarmResult(Option<Box<viewing::ViewedPhoto>>),
}

#[cfg(all(test, debug_assertions))]
type JpegProbe = Arc<dyn Fn(TabId) + Send + Sync>;

impl ViewPool {
    fn foreground_lanes(count: usize) -> usize {
        2.min(count.saturating_sub(1))
    }

    fn warm_lanes(count: usize) -> usize {
        4.min(count - Self::foreground_lanes(count))
    }

    fn resources() -> limits::Resources {
        limits::Resources::new(768 << 20, 640 << 20, 1, viewing::VIEW_UI_BYTES)
            .expect("shared View budgets")
    }

    fn decode_limits(
        resources: &limits::Resources,
        foreground_lanes: usize,
        warm_lanes: usize,
    ) -> (ResourceLimits, Vec<ResourceLimits>) {
        resources
            .decode
            .configure(foreground_lanes)
            .expect("foreground decode permits");
        let mut warm = resources.clone();
        let warm_limits = (0..warm_lanes)
            .map(|index| {
                // Core permits at most two decodes per semaphore. Share the
                // byte pools across both semaphore groups.
                if index % 2 == 0 {
                    warm.decode = limits::Resources::new(1, 1, 1, 1)
                        .expect("WarmFit decode semaphore")
                        .decode;
                    warm.decode
                        .configure((warm_lanes - index).min(2))
                        .expect("WarmFit decode permits");
                }
                ResourceLimits::new(100_000_000, 1600 << 20, 128 << 20)
                    .expect("warm decode limits")
                    .with_resources(warm.clone())
            })
            .collect();
        (
            ResourceLimits::default().with_resources(resources.clone()),
            warm_limits,
        )
    }

    fn new(wake: CompletionWake) -> Self {
        let count = thread::available_parallelism()
            .map_or(2, usize::from)
            .clamp(2, 4);
        Self::spawn(
            count,
            wake,
            #[cfg(all(test, debug_assertions))]
            None,
        )
    }

    fn spawn(
        count: usize,
        wake: CompletionWake,
        #[cfg(all(test, debug_assertions))] jpeg_probe: Option<JpegProbe>,
    ) -> Self {
        let fits = Arc::new(Mutex::new(viewing::WarmFits::default()));
        let decoded = Arc::new(Mutex::new(viewing::DecodedPhotos::default()));
        let details = Arc::new(Mutex::new(viewing::DetailCache::default()));
        let resources = Self::resources();
        let (foreground_limits, warm_limits) = Self::decode_limits(
            &resources,
            Self::foreground_lanes(count),
            Self::warm_lanes(count),
        );
        let lanes = (0..count)
            .map(|index| {
                let wake = wake.clone();
                let (send, jobs) = mpsc::sync_channel::<Job>(1);
                let (finish, receive) = mpsc::sync_channel(1);
                let (fits, decoded, details) = (fits.clone(), decoded.clone(), details.clone());
                let warm_limits = index
                    .checked_sub(Self::foreground_lanes(count))
                    .and_then(|index| warm_limits.get(index))
                    .cloned();
                let foreground_limits = foreground_limits.clone();
                #[cfg(all(test, debug_assertions))]
                let jpeg_probe = jpeg_probe.clone();
                let handle = thread::Builder::new()
                    .name(format!("view-decode-{index}"))
                    .spawn(move || {
                        while let Ok(job) = jobs.recv() {
                            #[cfg(all(test, debug_assertions))]
                            if let Some(probe) = jpeg_probe.clone() {
                                let tab = job.tab;
                                ViewingRaster::probe_next_compact_jpeg_decode(move || probe(tab));
                            }
                            if finish
                                .send(Self::decode(
                                    job,
                                    &fits,
                                    &decoded,
                                    &details,
                                    &foreground_limits,
                                    warm_limits.as_ref(),
                                ))
                                .is_err()
                            {
                                break;
                            }
                            wake.signal();
                        }
                    })
                    .expect("view decode thread");
                ViewLane {
                    send: Some(send),
                    receive,
                    active: None,
                    handle: Some(handle),
                }
            })
            .collect();
        Self {
            lanes,
            pending: VecDeque::new(),
            warm_edge: None,
            decoded,
            resources,
        }
    }

    fn load_detail(
        source: &viewing::ViewSource,
        region: crate::view::RenderRegion,
        fits: &Mutex<viewing::WarmFits>,
        decoded: &Mutex<viewing::DecodedPhotos>,
        details: &Mutex<viewing::DetailCache>,
        foreground_limits: &ResourceLimits,
        cancel: &CancelToken,
    ) -> Result<DisplayFrame, viewing::ViewError> {
        let started = std::time::Instant::now();
        if let Some(frame) = details.lock().expect("detail cache").get(source, region) {
            source.open()?;
            cancel.check()?;
            loading_stage("viewer_detail_cache_hit", started);
            return Ok(frame);
        }
        let cached = decoded.lock().expect("decoded cache").get(source);
        if cached.is_some() {
            loading_stage("viewer_decoded_cache_hit", started);
        }
        let mut result = viewing::detail(source, region, cached.clone(), foreground_limits, cancel);
        if matches!(result, Err(viewing::ViewError::BufferBytes)) {
            let cleared_details = details.lock().expect("detail cache").clear();
            let cleared_fits = fits.lock().expect("Fit cache").clear();
            if cleared_details || cleared_fits {
                result = viewing::detail(source, region, cached, foreground_limits, cancel);
            }
        }
        let detail = result?;
        if let Some(pixels) = detail.decoded.filter(|_| cancel.check().is_ok()) {
            decoded
                .lock()
                .expect("decoded cache")
                .remember(source, pixels);
        }
        if cancel.check().is_ok() {
            details.lock().expect("detail cache").remember(
                source,
                region,
                detail.frame.clone(),
                &foreground_limits.resources().ui,
            );
        }
        Ok(detail.frame)
    }

    fn decode(
        job: Job,
        fits: &Mutex<viewing::WarmFits>,
        decoded: &Mutex<viewing::DecodedPhotos>,
        details: &Mutex<viewing::DetailCache>,
        foreground_limits: &ResourceLimits,
        warm_limits: Option<&ResourceLimits>,
    ) -> ViewDone {
        let started = std::time::Instant::now();
        let completion = match &job.task {
            Task::ViewOpen {
                path,
                edge,
                use_warm_fit,
                detail,
            } => {
                let result = viewing::WarmFits::pooled_open(
                    fits,
                    path,
                    *edge,
                    *use_warm_fit,
                    foreground_limits,
                    &job.cancel,
                );
                loading_stage("viewer_open", started);
                match result {
                    Ok(Ok(mut photo)) => {
                        if *use_warm_fit {
                            details
                                .lock()
                                .expect("detail cache")
                                .retain_folder(&photo.source.path);
                        }
                        if let Some(req) = *detail {
                            if !photo.source.camera_preview {
                                let next_view = req.view.preserved_for(
                                    req.from_dimensions,
                                    photo.source.dimensions,
                                    req.viewport,
                                    req.scale,
                                );
                                let physical = next_view.factor(
                                    photo.source.dimensions,
                                    req.viewport,
                                    req.scale,
                                ) * f64::from(req.scale.max(1));
                                let [fit_w, fit_h] = photo.fit.dimensions();
                                let available = f64::from(fit_w.max(fit_h))
                                    / f64::from(
                                        photo.source.dimensions[0].max(photo.source.dimensions[1]),
                                    );
                                if !next_view.fit && available < physical.min(1.0) {
                                    let region = next_view.render_region(
                                        photo.source.dimensions,
                                        req.viewport,
                                        req.scale,
                                    );
                                    let detail_started = std::time::Instant::now();
                                    match Self::load_detail(
                                        &photo.source,
                                        region,
                                        fits,
                                        decoded,
                                        details,
                                        foreground_limits,
                                        &job.cancel,
                                    ) {
                                        Ok(frame) => {
                                            loading_stage("viewer_open_detail", detail_started);
                                            photo.initial_detail = Some((region, frame));
                                        }
                                        Err(viewing::ViewError::BufferBytes) => {
                                            return ViewDone::BufferBytes(job);
                                        }
                                        Err(viewing::ViewError::Other(error))
                                            if job.cancel.check().is_err() =>
                                        {
                                            return ViewDone::Finished(Finished {
                                                tab: job.tab,
                                                ticket: job.ticket,
                                                completion: Completion::Open(Err(error)),
                                            });
                                        }
                                        Err(viewing::ViewError::Other(_)) => {}
                                    }
                                }
                            }
                        }
                        Self::opened(Box::new(photo), decoded, *use_warm_fit, &job.cancel)
                    }
                    Ok(Err(stamp)) => {
                        return ViewDone::Fallback(Job {
                            task: Task::OpenFallback {
                                path: path.clone(),
                                stamp,
                            },
                            ..job
                        })
                    }
                    Err(viewing::ViewError::BufferBytes) => return ViewDone::BufferBytes(job),
                    Err(viewing::ViewError::Other(error)) => Completion::Open(Err(error)),
                }
            }
            Task::ViewDetail {
                source,
                region,
                opening,
            } => {
                let result = Self::load_detail(
                    source,
                    *region,
                    fits,
                    decoded,
                    details,
                    foreground_limits,
                    &job.cancel,
                );
                loading_stage(
                    if *opening {
                        "comparison_open_detail"
                    } else {
                        "viewer_detail"
                    },
                    started,
                );
                let result = match result {
                    Ok(frame) => Ok(frame),
                    Err(viewing::ViewError::BufferBytes) => return ViewDone::BufferBytes(job),
                    Err(viewing::ViewError::Other(error)) => Err(error),
                };
                Completion::ViewDetail {
                    region: *region,
                    result,
                }
            }
            Task::WarmFit { path, edge } => {
                let photo = viewing::WarmFits::pooled_open(
                    fits,
                    path,
                    *edge,
                    true,
                    warm_limits.expect("warm lane"),
                    &job.cancel,
                )
                .ok()
                .and_then(Result::ok);
                if photo.is_some() {
                    loading_stage("viewer_warm_fit", started);
                }
                return ViewDone::WarmResult(photo.map(Box::new));
            }
            _ => unreachable!("document lane"),
        };
        ViewDone::Finished(Finished {
            tab: job.tab,
            ticket: job.ticket,
            completion,
        })
    }

    fn opened(
        mut photo: Box<viewing::ViewedPhoto>,
        decoded: &Mutex<viewing::DecodedPhotos>,
        interactive: bool,
        cancel: &CancelToken,
    ) -> Completion {
        if let Some(pixels) = photo.decoded.take().filter(|_| cancel.check().is_ok()) {
            let mut decoded = decoded.lock().expect("decoded cache");
            if interactive {
                decoded.retain_folder(&photo.source.path);
            }
            decoded.remember(&photo.source, pixels);
        }
        Completion::Open(Ok(Opened::Viewing(photo)))
    }

    fn enqueue(&mut self, job: Job) -> Result<(), (Box<Job>, String)> {
        let priority = Self::priority(&job);
        self.cancel_tab(job.tab);
        if let Task::ViewOpen {
            path,
            edge,
            use_warm_fit: true,
            detail,
        } = &job.task
        {
            if self.warm_edge.is_some_and(|old| old != *edge) {
                self.cancel_warm_fit();
            }
            if detail.is_none() {
                if let Some(active) = self
                    .lanes
                    .iter_mut()
                    .filter_map(|lane| lane.active.as_mut())
                    .find(|active| {
                        active.kind == WARM
                            && active.cancel.check().is_ok()
                            && job.cancel.check().is_ok()
                            && active
                                .fit
                                .as_ref()
                                .is_some_and(|fit| fit.0 == *path && fit.1 == *edge)
                    })
                {
                    active.tab = job.tab;
                    active.kind = INTERACTIVE;
                    active.adopted = Some(job);
                    return Ok(());
                }
            }
            self.pending.retain(|pending| {
                let pending = &pending.job;
                let duplicate = matches!(pending.task, Task::WarmFit { .. })
                    && fit_key(&pending.task) == Some((path.as_path(), *edge));
                if duplicate {
                    pending.cancel.cancel();
                }
                !duplicate
            });
        } else if priority == PANE_OPEN {
            self.cancel_warm_fit();
        }
        let limit = if priority == INTERACTIVE { 16 } else { 15 };
        // The five-entry itinerary has its own bound.
        if self
            .pending
            .iter()
            .filter(|pending| Self::priority(&pending.job) != WARM)
            .count()
            >= limit
        {
            return Err((
                Box::new(job),
                "Viewer queue is full. Wait for a decode and retry.".into(),
            ));
        }
        Self::insert_pending(&mut self.pending, job);
        self.dispatch();
        Ok(())
    }

    fn insert_pending(pending: &mut VecDeque<PendingView>, job: Job) {
        let priority = Self::priority(&job);
        let index = pending
            .iter()
            .position(|old| !old.serial_retry() && Self::priority(&old.job) > priority)
            .unwrap_or(pending.len());
        pending.insert(index, PendingView { job, retries: 0 });
    }

    fn priority(job: &Job) -> u8 {
        if matches!(job.task, Task::ViewDetail { .. }) && job.tab < (1 << 63) {
            INTERACTIVE
        } else {
            view_kind(&job.task).expect("read-only task")
        }
    }

    fn dispatch(&mut self) {
        // A serial retry owns the lanes until its completion is collected.
        if self
            .lanes
            .iter()
            .filter_map(|lane| lane.active.as_ref())
            .any(|active| active.retries > 0)
        {
            return;
        }
        let mut active_count = self
            .lanes
            .iter()
            .filter(|lane| lane.active.is_some())
            .count();
        let reserved = Self::foreground_lanes(self.lanes.len());
        let warm_slots = reserved..reserved + Self::warm_lanes(self.lanes.len());
        for (index, lane) in self.lanes.iter_mut().enumerate() {
            if lane.active.is_some() {
                continue;
            }
            let Some(send) = &lane.send else { continue };
            let Some(pending) = self.pending.front() else {
                break;
            };
            if pending.serial_retry() && active_count > 0 {
                break;
            }
            let kind = Self::priority(&pending.job);
            if kind == WARM {
                if self.resources.cpu.used() > 512 << 20
                    || self.resources.scratch.used() > 448 << 20
                {
                    break;
                }
                if !warm_slots.contains(&index) {
                    continue;
                }
            }
            let PendingView { job, retries } = self.pending.pop_front().expect("pending job");
            let mut active = ActiveJob::new(&job, kind);
            active.retries = retries;
            match send.try_send(job) {
                Ok(()) => {
                    lane.active = Some(active);
                    active_count += 1;
                    if retries > 0 {
                        break;
                    }
                }
                Err(mpsc::TrySendError::Full(job)) => {
                    self.pending.push_front(PendingView { job, retries });
                }
                Err(mpsc::TrySendError::Disconnected(_)) => lane.send = None,
            }
        }
        if active_count >= 2 {
            for active in self
                .lanes
                .iter_mut()
                .filter_map(|lane| lane.active.as_mut())
            {
                active.contended = true;
            }
        }
    }

    fn poll(&mut self) -> Option<ViewDone> {
        for index in 0..self.lanes.len() {
            let lane = &mut self.lanes[index];
            if let Some(active) = &lane.active {
                if active
                    .adopted
                    .as_ref()
                    .is_some_and(|job| job.cancel.check().is_err())
                {
                    active.cancel();
                }
            }
            if let Ok(done) = lane.receive.try_recv() {
                let active = lane.active.take().expect("completed view job");
                if active.cancel.check().is_err() {
                    continue;
                }
                if let ViewDone::WarmResult(photo) = done {
                    if let Some(job) = active.adopted {
                        let photo = photo.filter(|photo| {
                            viewing::FileStamp::read(&photo.source.path) == Some(photo.source.stamp)
                        });
                        if job.cancel.check().is_err() {
                            continue;
                        }
                        if let Some(photo) = photo {
                            return Some(ViewDone::Finished(Finished {
                                tab: job.tab,
                                ticket: job.ticket,
                                completion: Self::opened(photo, &self.decoded, true, &job.cancel),
                            }));
                        }
                        // Retry as foreground if the file changed or the warm
                        // attempt could not produce a Fit under its limits.
                        Self::insert_pending(&mut self.pending, job);
                    }
                } else if let ViewDone::BufferBytes(job) = done {
                    if active.retries == 0 && active.contended {
                        for warm in self.lanes.iter().filter_map(|lane| lane.active.as_ref()) {
                            if warm.kind == WARM {
                                warm.cancel();
                            }
                        }
                        self.pending.push_front(PendingView { job, retries: 1 });
                    } else {
                        let error = CoreError::ResourceLimit(LimitKind::BufferBytes).to_string();
                        let completion = match job.task {
                            Task::ViewOpen { .. } => Completion::Open(Err(error)),
                            Task::ViewDetail { region, .. } => Completion::ViewDetail {
                                region,
                                result: Err(error),
                            },
                            _ => unreachable!("foreground view task"),
                        };
                        return Some(ViewDone::Finished(Finished {
                            tab: job.tab,
                            ticket: job.ticket,
                            completion,
                        }));
                    }
                } else {
                    return Some(done);
                }
            }
        }
        self.dispatch();
        None
    }

    fn warm_fit(&mut self, mut paths: Vec<PathBuf>, edge: u32) {
        paths.truncate(5);
        let mut previous = self.pending.split_off(
            self.pending
                .iter()
                .position(|pending| matches!(pending.job.task, Task::WarmFit { .. }))
                .unwrap_or(self.pending.len()),
        );
        for active in self.lanes.iter().filter_map(|lane| lane.active.as_ref()) {
            if active.kind == WARM
                && !active
                    .fit
                    .as_ref()
                    .is_some_and(|(path, old_edge)| *old_edge == edge && paths.contains(path))
            {
                active.cancel();
            }
        }
        for path in paths {
            let key = Some((path.as_path(), edge));
            let already_scheduled = self
                .lanes
                .iter()
                .filter_map(|lane| lane.active.as_ref())
                .any(|active| {
                    active.cancel.check().is_ok()
                        && active
                            .fit
                            .as_ref()
                            .map(|(path, edge)| (path.as_path(), *edge))
                            == key
                })
                || self
                    .pending
                    .iter()
                    .any(|pending| fit_key(&pending.job.task) == key);
            if !already_scheduled {
                let prior = previous
                    .iter()
                    .position(|pending| fit_key(&pending.job.task) == key);
                let pending = prior
                    .and_then(|index| previous.remove(index))
                    .unwrap_or_else(|| PendingView {
                        job: Job {
                            tab: 0,
                            ticket: 0,
                            cancel: CancelToken::default(),
                            task: Task::WarmFit { path, edge },
                        },
                        retries: 0,
                    });
                self.pending.push_back(pending);
            }
        }
        for pending in previous {
            pending.job.cancel.cancel();
        }
        self.warm_edge = Some(edge);
        self.dispatch();
    }

    fn cancel_warm_fit(&mut self) {
        self.cancel_tab(0);
        self.warm_edge = None;
    }

    fn cancel_tab(&mut self, tab: TabId) {
        self.pending.retain(|pending| {
            let job = &pending.job;
            if job.tab == tab {
                job.cancel.cancel();
            }
            job.tab != tab
        });
        for active in self
            .lanes
            .iter()
            .filter_map(|lane| lane.active.as_ref())
            .filter(|active| active.tab == tab)
        {
            active.cancel();
        }
    }

    fn shutdown(&mut self) {
        self.pending.clear();
        for lane in &mut self.lanes {
            if let Some(active) = &lane.active {
                active.cancel();
            }
            lane.send.take();
            let (_, empty) = mpsc::sync_channel(1);
            lane.receive = empty;
        }
    }
}

fn force_cpu_env() -> bool {
    std::env::var_os("VISUALYSIUM_FORCE_CPU")
        .is_some_and(|v| !v.is_empty() && v != "0" && !v.eq_ignore_ascii_case("false"))
}

fn ensure_renderer<'a>(
    slot: &'a mut Option<Result<Renderer, CoreError>>,
    hardware_gpu: &AtomicBool,
    vulkan_initialized: &AtomicBool,
) -> Result<&'a Renderer, String> {
    slot.get_or_insert_with(|| create_edit_renderer(hardware_gpu, vulkan_initialized))
        .as_ref()
        .map_err(|e| e.to_string())
}

fn create_edit_renderer(
    hardware_gpu: &AtomicBool,
    vulkan_initialized: &AtomicBool,
) -> Result<Renderer, CoreError> {
    let storage = Arc::new(MemoryBlobStore::default());
    let threads = thread::available_parallelism().map_or(2, |n| n.get().clamp(2, 8));
    let (preference, backend): (BackendPreference, Option<Arc<dyn RenderBackend>>) =
        if force_cpu_env() {
            (BackendPreference::Cpu, None)
        } else {
            match visualysium_gpu::VulkanEditEngine::try_new(true) {
                Ok(engine) => {
                    vulkan_initialized.store(true, Ordering::Relaxed);
                    (BackendPreference::Auto, Some(Arc::new(engine)))
                }
                Err(_) => (BackendPreference::Cpu, None),
            }
        };
    let renderer = Renderer::new(
        RendererConfig {
            threads,
            export_jobs: 1,
            decode_jobs: 1,
            preference,
            ..Default::default()
        },
        storage,
        backend,
    )?;
    hardware_gpu.store(renderer.is_hardware_gpu_active(), Ordering::Relaxed);
    Ok(renderer)
}

impl Worker {
    pub fn new() -> Self {
        let wake = CompletionWake::default();
        let hardware_gpu = Arc::new(AtomicBool::new(false));
        let worker_gpu = Arc::clone(&hardware_gpu);
        let vulkan_initialized = Arc::new(AtomicBool::new(false));
        let worker_vulkan = Arc::clone(&vulkan_initialized);
        let (send, receive_job) = mpsc::sync_channel::<Job>(1);
        let (finish, receive) = mpsc::sync_channel(1);
        let handle = thread::Builder::new()
            .name("visualysium-workspace".into())
            .spawn(move || {
                let mut renderer: Option<Result<Renderer, CoreError>> = None;
                let mut last_edit_source: Option<visualysium_core::SourceId> = None;
                let scratch = MemoryBlobStore::spill_in(&std::env::temp_dir(), 32 << 20, 2 << 30, ResourceLimits::default().resources().clone());
                let owned_directory = scratch.as_ref().ok().and_then(MemoryBlobStore::directory);
                let mut selection_summaries: VecDeque<(StateId,crate::selection::Coverage)>=VecDeque::new();
                while let Ok(job) = receive_job.recv() {
                    let completion = match job.task {
                        Task::Selection { identity, snapshot, request, preview } => {
                            let result = (|| {
                                let renderer = ensure_renderer(&mut renderer, &worker_gpu, &worker_vulkan)?;
                                let scratch = scratch.as_ref().map_err(|e| e.to_string())?;
                                let c = snapshot.state.canvas();
                                let limits = ResourceLimits::default().with_resources(snapshot.sources.blobs().resources());
                                let prepared = prepare_selection(&snapshot, request.borrowed([c.width,c.height]), renderer, scratch, &limits, &job.cancel).map_err(|e| e.to_string())?;
                                let coverage = crate::selection::summarize(&prepared, &job.cancel).map_err(|e| e.to_string())?;
                                Ok((Arc::new(prepared), coverage))
                            })();
                            Completion::Selection { identity, preview, result }
                        }
                        Task::SelectionDisplay { identity, snapshot, prepared } => {
                            let result = (|| {
                                let coverage=if prepared.is_none() {
                                    if let Some((_,c))=selection_summaries.iter().find(|(state,_)|*state==snapshot.state_id) {Some(*c)} else {
                                        let c=crate::selection::committed_coverage(&snapshot,&job.cancel)?;
                                        if selection_summaries.len()==16 {selection_summaries.pop_front();}
                                        selection_summaries.push_back((snapshot.state_id,c));
                                        Some(c)
                                    }
                                } else {None};
                                Ok((crate::selection::display(&snapshot, prepared.as_deref(), identity.region, &job.cancel)?,coverage))
                            })();
                            Completion::SelectionDisplay { identity, result }
                        }
                        Task::Open(path) => {
                            let started = std::time::Instant::now();
                            let result = open(&path, &job.cancel);
                            loading_stage("worker_open", started);
                            Completion::Open(result)
                        },
                        Task::OpenFallback { path, stamp } => {
                            let started = std::time::Instant::now();
                            let result = open_fallback(&path, stamp, &job.cancel);
                            loading_stage("worker_open", started);
                            Completion::Open(result)
                        },
                        Task::ViewOpen { .. } | Task::WarmFit { .. } | Task::ViewDetail { .. } => unreachable!("read-only lane"),
                        Task::PrepareViewing(source) => Completion::PrepareViewing(prepare_viewing(&source, &job.cancel)),
                        Task::New(w, h) => Completion::Open(
                            editor::blank(w, h)
                                .map(|s| Opened::Editable(Box::new(s)))
                                .map_err(|e| e.to_string()),
                        ),
                        Task::Render {
                            identity,
                            current,
                            opening,
                        } => {
                            let frames = ensure_renderer(&mut renderer, &worker_gpu, &worker_vulkan).and_then(|renderer| {
                                let primary_source = current.sources.records().next().map(|r| r.id());
                                if last_edit_source.is_some() && last_edit_source != primary_source {
                                    renderer.clear_backend_cache();
                                }
                                last_edit_source = primary_source;
                                let res = render_pair(renderer, &current, opening.as_ref(), &identity, &job.cancel);
                                worker_gpu.store(renderer.is_hardware_gpu_active(), Ordering::Relaxed);
                                res
                            });
                            Completion::Render { identity, frames }
                        }
                        Task::Save {
                            mut coordinator,
                            capture,
                            path,
                            options,
                        } => {
                            let result = coordinator
                                .request(&capture, &path, &options)
                                .map_err(|e| e.to_string())
                                .and_then(|r| r.execute(&job.cancel).map_err(|e| format!("{e:?}")));
                            Completion::Save {
                                coordinator,
                                result,
                            }
                        }
                        Task::Export { capture, path, policy, settings } => {
                            Completion::Export(match ensure_renderer(&mut renderer, &worker_gpu, &worker_vulkan) {
                                Ok(renderer) => export::export_file(&capture, &path, &policy, &settings, renderer, &job.cancel),
                                Err(_) => Err(export::FileExportError::BeforePublication(FormatError::InvalidData("export renderer unavailable"))),
                            })
                        }
                        Task::PrepareExport { capture, path, settings } => {
                            let result = job.cancel.check().map_err(|e| e.to_string())
                                .and_then(|()| FileFingerprint::inspect(&path).map_err(|e| e.to_string()))
                                .and_then(|expected| expected.ok_or_else(|| "Replace requires an existing file. Choose Ask / Fail for a new destination.".to_owned()))
                                .map(|expected| Box::new(PreparedExport { capture, path, settings, expected }));
                            Completion::ExportPrepared(result)
                        }
                    };
                    if finish
                        .send(Finished {
                            tab: job.tab,
                            ticket: job.ticket,
                            completion,
                        })
                        .is_err()
                    {
                        break;
                    }
                }
                drop(renderer);
                drop(scratch);
                if let Some(directory) = owned_directory { let _ = std::fs::remove_dir_all(directory); }
            })
            .expect("desktop worker thread");
        Self {
            views: ViewPool::new(wake.clone()),
            wake,
            send: Some(send),
            receive,
            pending: VecDeque::new(),
            active: None,
            handle: Some(handle),
            hardware_gpu,
            vulkan_initialized,
        }
    }
    pub fn is_hardware_gpu_active(&self) -> bool {
        self.hardware_gpu.load(Ordering::Relaxed)
    }
    pub(crate) fn notification(&self) -> impl std::future::Future<Output = ()> + use<> {
        self.wake.notification()
    }
    pub fn enqueue(&mut self, job: Job) -> Result<(), String> {
        self.try_enqueue(job).map_err(|(_, error)| error)
    }
    /// A rejected side-effect job returns its coordinator to the GTK owner.
    pub fn try_enqueue(&mut self, job: Job) -> Result<(), (Box<Job>, String)> {
        if view_kind(&job.task).is_some() {
            return self.views.enqueue(job);
        }
        if matches!(job.task, Task::SelectionDisplay { .. }) {
            self.pending.retain(|old| {
                let remove =
                    old.tab == job.tab && matches!(old.task, Task::SelectionDisplay { .. });
                if remove {
                    old.cancel.cancel();
                }
                !remove
            });
        }
        if matches!(job.task, Task::Render { .. }) {
            self.pending.retain(|old| {
                let remove = old.tab == job.tab && matches!(old.task, Task::Render { .. });
                if remove {
                    old.cancel.cancel();
                }
                !remove
            });
        }
        if self.pending.len() >= 16 {
            return Err((
                Box::new(job),
                "Background queue is full. Wait for an operation to finish and retry.".into(),
            ));
        }
        self.pending.push_back(job);
        self.dispatch();
        Ok(())
    }
    fn dispatch(&mut self) {
        if self.send.is_none() {
            return;
        }
        if self.active.is_none() {
            if let Some(job) = self.pending.pop_front() {
                let active = ActiveJob::new(&job, 0);
                match self.send.as_ref().expect("live sender").try_send(job) {
                    Ok(()) => self.active = Some(active),
                    Err(mpsc::TrySendError::Full(job)) => self.pending.push_front(job),
                    Err(mpsc::TrySendError::Disconnected(_)) => {}
                }
            }
        }
    }
    pub fn poll(&mut self) -> Option<Finished> {
        let result = self.receive.try_recv().ok();
        if result.is_some() {
            self.active = None;
        }
        // The caller handles completion before a subsequent poll dispatches work.
        if result.is_none() {
            self.dispatch();
        }
        if result.is_some() {
            return result;
        }
        while let Some(done) = self.views.poll() {
            match done {
                ViewDone::Finished(done) => return Some(done),
                ViewDone::WarmResult(_) => unreachable!("warm result handled by ViewPool"),
                ViewDone::BufferBytes(..) => unreachable!("resource error handled by ViewPool"),
                ViewDone::Fallback(job) => {
                    let (tab, ticket) = (job.tab, job.ticket);
                    if let Err(error) = self.enqueue(job) {
                        return Some(Finished {
                            tab,
                            ticket,
                            completion: Completion::Open(Err(error)),
                        });
                    }
                }
            }
        }
        None
    }
    pub(crate) fn warm_fit(&mut self, paths: Vec<PathBuf>, edge: u32) {
        self.views.warm_fit(paths, edge);
    }
    pub(crate) fn cancel_warm_fit(&mut self) {
        self.views.cancel_warm_fit();
    }
    pub fn cancel_tab(&mut self, tab: TabId) {
        self.views.cancel_tab(tab);
        for j in self.pending.iter().filter(|j| j.tab == tab) {
            j.cancel.cancel();
        }
        self.pending.retain(|j| j.tab != tab);
        if let Some(active) = &self.active {
            if active.tab == tab {
                active.cancel();
            }
        }
    }
    pub fn shutdown(&mut self) {
        self.views.shutdown();
        for j in &self.pending {
            j.cancel.cancel();
        }
        self.pending.clear();
        if let Some(active) = &self.active {
            active.cancel();
        }
        self.send.take();
        let (_, empty) = mpsc::sync_channel(1);
        drop(std::mem::replace(&mut self.receive, empty));
        self.wake.signal();
        // Join the workspace thread before process exit whenever Vulkan was
        // initialized so vkDestroyDevice completes before libGLX/libnvidia
        // .fini_array destructors tear down driver state.
        if self.vulkan_initialized.load(Ordering::Relaxed) {
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }
    pub fn finished(&self) -> bool {
        self.handle.as_ref().is_none_or(|h| h.is_finished())
            && self.views.lanes.iter().all(|lane| {
                lane.handle
                    .as_ref()
                    .is_none_or(|handle| handle.is_finished())
            })
    }
}
impl Default for Worker {
    fn default() -> Self {
        Self::new()
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.shutdown();
        // Dropping JoinHandle detaches; GTK must never wait for native I/O.
        self.handle.take();
    }
}

pub fn open(path: &Path, cancel: &CancelToken) -> Result<Opened, String> {
    open_with_limits(path, cancel, ResourceLimits::default())
}
fn open_with_limits(
    path: &Path,
    cancel: &CancelToken,
    limits: ResourceLimits,
) -> Result<Opened, String> {
    cancel.check().map_err(|e| e.to_string())?;
    let native = path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("vlys"));
    if native {
        let stamp = viewing::FileStamp::read(path);
        let accepted_stamp = || stamp.filter(|_| viewing::FileStamp::read(path) == stamp);
        let blobs = MemoryBlobStore::default();
        match load_native(path, &LoadOptions::default(), &blobs, cancel) {
            Ok(project) => {
                let saves =
                    SaveCoordinator::for_loaded(&project, path).map_err(|e| e.to_string())?;
                let options = project.save_options();
                let warnings = project
                    .document
                    .snapshot()
                    .sources
                    .records()
                    .flat_map(|source| source.typed_provenance().warnings.iter().cloned())
                    .collect();
                let mut session = Session::new(
                    project.document,
                    saves,
                    options,
                    warnings,
                    "Native project · authoritative float sources and history".into(),
                );
                session.opened_file = accepted_stamp();
                Ok(Opened::Editable(Box::new(session)))
            }
            Err(FormatError::Unsupported(reason)) => {
                let preview =
                    load_native_preview(path, &LoadOptions::default(), &blobs.resources(), cancel)
                        .map_err(|e| format!("{reason}; convenience preview: {e}"))?;
                let dimensions = [preview.width, preview.height];
                let frame = preview_frame(preview.png.as_ref())?;
                Ok(Opened::ReadOnly {frame,dimensions,reason:format!("Read-only convenience preview · {reason}. Editable document semantics are unavailable; saving and editing are disabled."), opened_file: accepted_stamp()})
            }
            Err(e) => Err(e.to_string()),
        }
    } else {
        let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
        let stamp = file.metadata().ok().map(viewing::FileStamp::from);
        let mut session = open_raster(file, cancel, limits)?;
        session.opened_file = stamp.filter(|_| viewing::FileStamp::read(path) == stamp);
        Ok(Opened::Editable(session))
    }
}

fn open_fallback(
    path: &Path,
    stamp: viewing::FileStamp,
    cancel: &CancelToken,
) -> Result<Opened, String> {
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    stamp.validate(path, &file)?;
    let result = open_raster(
        file.try_clone().map_err(|e| e.to_string())?,
        cancel,
        ResourceLimits::default(),
    );
    stamp.validate(path, &file)?;
    let mut session = result?;
    session.opened_file = Some(stamp);
    Ok(Opened::Editable(session))
}

fn prepare_viewing(
    source: &viewing::ViewSource,
    cancel: &CancelToken,
) -> Result<Box<Session>, String> {
    let file = source.open()?;
    let session = open_raster(
        file.try_clone().map_err(|e| e.to_string())?,
        cancel,
        ResourceLimits::default(),
    )?;
    source.validate(&file)?;
    Ok(session)
}

fn open_raster(
    mut file: std::fs::File,
    cancel: &CancelToken,
    limits: ResourceLimits,
) -> Result<Box<Session>, String> {
    let blobs = MemoryBlobStore::default();
    let started = std::time::Instant::now();
    let imported=import(&mut file,&ImportOptions {
            limits,profile_policy:ProfilePolicy::ExplicitDefaultSRgb,
            raw:raw::RawSettings::default(),metadata:metadata::MetadataPolicy::Keep,strict_nonfinite:true
        },&blobs,cancel).map_err(|e|format!("{e}. Available imports: JPEG/JPG (gray/RGB), PNG (8/16-bit, palette/transparency), common 8/16-bit TIFF, OpenEXR, RAW and HEIF; native projects: .vlys. Embedded ICC and supported source declarations are honored; untagged common photographs explicitly default to sRGB with a retained warning. CMYK requires prior conversion. Other unsupported RGB/gray colour declarations require conversion or explicit library assignment."))?;
    loading_stage("read_decode_colour_stage", started);
    let started = std::time::Instant::now();
    let provenance = format!(
        "{:?} · {}",
        imported.provenance.format, imported.provenance.detail
    );
    let document = Document::new(imported.initial, imported.sources, HistoryLimits::default())
        .map_err(|e| e.to_string())?;
    let mut session = Session::new(
        document,
        SaveCoordinator::default(),
        SaveOptions::default(),
        imported.warnings,
        provenance,
    );
    session.clean_opening = true;
    loading_stage("document_session", started);
    Ok(Box::new(session))
}
#[cfg(test)]
fn thumbnail(
    _renderer: &Renderer,
    path: &Path,
    cancel: &CancelToken,
) -> Result<(DisplayFrame, [u32; 2], String), String> {
    thumbnail_with_resources(
        path,
        cancel,
        limits::Resources::new(128 << 20, 64 << 20, 1, 32 << 20).map_err(|e| e.to_string())?,
    )
}
#[cfg(test)]
fn thumbnail_with_resources(
    path: &Path,
    cancel: &CancelToken,
    resources: limits::Resources,
) -> Result<(DisplayFrame, [u32; 2], String), String> {
    cancel.check().map_err(|e| e.to_string())?;
    crate::browser::thumbnail_route(path)?;
    if path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("vlys"))
    {
        return native_thumbnail(path, cancel, &resources);
    }
    let limits = ResourceLimits::new(40_000_000, 768_000_000, 128_000_000)
        .map_err(|e| e.to_string())?
        .with_resources(resources.clone());
    legacy_thumbnail(
        &mut std::fs::File::open(path).map_err(|e| e.to_string())?,
        &limits,
        256,
        cancel,
    )
    .map_err(|error| error.to_string())
}
fn legacy_thumbnail(
    file: &mut dyn ReadSeek,
    limits: &ResourceLimits,
    edge: u32,
    cancel: &CancelToken,
) -> Result<(DisplayFrame, [u32; 2], String), FormatError> {
    let preview = preview(
        file,
        &ProfilePolicy::ExplicitDefaultSRgb,
        limits,
        edge,
        cancel,
    )?;
    cancel.check()?;
    Ok((
        DisplayFrame::from_tile_with_resources(&preview.frame, limits.resources())
            .map_err(FormatError::Io)?,
        preview.original_dimensions,
        format!(
            "{:?} · {}\n{}",
            preview.provenance.format,
            preview.provenance.detail,
            preview.warnings.join("\n")
        ),
    ))
}
fn native_thumbnail(
    path: &Path,
    cancel: &CancelToken,
    resources: &limits::Resources,
) -> Result<(DisplayFrame, [u32; 2], String), String> {
    let preview = load_native_preview(path, &LoadOptions::default(), resources, cancel)
        .map_err(|error| format!("Native thumbnail unavailable: {error}"))?;
    let dimensions = [preview.width, preview.height];
    use gtk::gdk_pixbuf::{prelude::*, PixbufLoader};
    let _permit = resources
        .decode
        .acquire_cancel(cancel)
        .map_err(|error| error.to_string())?;
    let _scratch = resources
        .scratch
        .reserve(9 << 20)
        .map_err(|error| error.to_string())?;
    let _pixels = resources
        .cpu
        .reserve(512 * 512 * 4)
        .map_err(|error| error.to_string())?;
    let loader = PixbufLoader::new();
    loader.connect_size_prepared(|loader, width, height| {
        let factor = (256. / f64::from(width.max(height).max(1))).min(1.);
        loader.set_size(
            (f64::from(width) * factor).max(1.) as i32,
            (f64::from(height) * factor).max(1.) as i32,
        );
    });
    loader
        .write(preview.png.as_ref())
        .map_err(|error| error.to_string())?;
    loader.close().map_err(|error| error.to_string())?;
    let pixbuf = loader.pixbuf().ok_or("No native preview pixels")?;
    cancel.check().map_err(|error| error.to_string())?;
    Ok((
        pixbuf_frame_with_resources(&pixbuf, resources, true)?,
        dimensions,
        "Native convenience preview · metadata unknown".into(),
    ))
}
fn preview_frame(bytes: &[u8]) -> Result<DisplayFrame, String> {
    use gtk::gdk_pixbuf::prelude::*;
    let loader = gtk::gdk_pixbuf::PixbufLoader::new();
    loader.write(bytes).map_err(|e| e.to_string())?;
    loader.close().map_err(|e| e.to_string())?;
    let pixbuf = loader.pixbuf().ok_or("No convenience preview pixels")?;
    pixbuf_frame(&pixbuf)
}
fn pixbuf_frame(pixbuf: &gtk::gdk_pixbuf::Pixbuf) -> Result<DisplayFrame, String> {
    pixbuf_frame_with_resources(pixbuf, &limits::Resources::default(), false)
}
fn pixbuf_frame_with_resources(
    pixbuf: &gtk::gdk_pixbuf::Pixbuf,
    resources: &limits::Resources,
    thumbnail: bool,
) -> Result<DisplayFrame, String> {
    let w = pixbuf.width() as usize;
    let h = pixbuf.height() as usize;
    if w.checked_mul(h).is_none_or(|n| n > 4_000_000) {
        return Err("Convenience preview exceeds display budget".into());
    }
    let bytes = pixbuf.read_pixel_bytes();
    let stride = pixbuf.rowstride() as usize;
    let channels = pixbuf.n_channels() as usize;
    let reservation = resources
        .ui
        .reserve(if thumbnail {
            (256 * 256 * 4).max(w * h * 4)
        } else {
            w * h * 4
        })
        .map_err(|e| e.to_string())?;
    let mut rgba = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        for x in 0..w {
            let at = y * stride + x * channels;
            let alpha = if channels == 4 { bytes[at + 3] } else { 255 };
            for c in 0..3 {
                rgba.push(((u16::from(bytes[at + c]) * u16::from(alpha) + 127) / 255) as u8);
            }
            rgba.push(alpha);
        }
    }
    DisplayFrame::reserved_premultiplied(w as u32, h as u32, w * 4, rgba, reservation)
}
fn render(
    renderer: &Renderer,
    snapshot: &DocumentSnapshot,
    identity: &FrameIdentity,
    cancel: &CancelToken,
) -> Result<DisplayFrame, String> {
    cancel.check().map_err(|e| e.to_string())?;
    let mip = identity.region.mip;
    let roi = identity.region.roi;
    let d = 1u32 << mip;
    let w = roi.width.div_ceil(d);
    let h = roi.height.div_ceil(d);
    let stride = w as usize * 4;
    let size = stride * h as usize;
    if size > MAX_DISPLAY_BYTES {
        return Err("display frame budget exceeded".into());
    }
    let reservation = limits::Resources::default()
        .ui
        .reserve(size)
        .map_err(|e| e.to_string())?;
    let started = std::time::Instant::now();
    if let Some(display) = renderer
        .render_display(RenderRequest {
            snapshot: snapshot.clone(),
            preview: identity.preview,
            view_epoch: identity.view,
            roi,
            mip,
            purpose: RenderPurpose::Interactive,
            quality: Quality::Full,
            colour: ColourPipeline::working(),
            cancel: cancel.clone(),
        })
        .map_err(|e| format!("{e:?}"))?
    {
        loading_stage("render_display_gpu", started);
        if display.width != w || display.height != h || display.bytes.len() != size {
            return Err("Render attribution mismatch".into());
        }
        cancel.check().map_err(|e| e.to_string())?;
        return DisplayFrame::reserved_premultiplied(w, h, stride, display.bytes, reservation);
    }
    let request = RenderRequest {
        snapshot: snapshot.clone(),
        preview: identity.preview,
        view_epoch: identity.view,
        roi,
        mip,
        purpose: RenderPurpose::Interactive,
        quality: Quality::Full,
        colour: ColourPipeline::working(),
        cancel: cancel.clone(),
    };
    let output = renderer
        .submit(request)
        .map_err(|e| e.to_string())?
        .wait()
        .map_err(|e| format!("{e:?}"))?;
    loading_stage("render_wait", started);
    let started = std::time::Instant::now();
    if output.document != snapshot.document
        || output.revision != snapshot.revision
        || output.state != snapshot.state_id
        || output.preview != identity.preview
        || output.view_epoch != identity.view
        || output.colour != identity.colour
        || output.roi != roi
        || output.mip != mip
    {
        return Err("Render attribution mismatch".into());
    }
    let mut bytes = vec![0; size];
    let origin = [roi.x as u32 / d, roi.y as u32 / d];
    for (coord, tile) in output.pixels.tiles {
        let tile_x = coord.x * TILE_SIDE;
        let tile_y = coord.y * TILE_SIDE;
        let start_x = tile_x.max(origin[0]);
        let end_x = (tile_x + tile.width()).min(origin[0] + w);
        if end_x <= start_x {
            continue;
        }
        let row_width = (end_x - start_x) as usize * 4;
        for y in tile_y.max(origin[1])..(tile_y + tile.height()).min(origin[1] + h) {
            cancel.check().map_err(|e| e.to_string())?;
            let dest = (y - origin[1]) as usize * stride + (start_x - origin[0]) as usize * 4;
            let source = ((y - tile_y) * TILE_SIDE + start_x - tile_x) as usize * 4;
            for (output, pixel) in bytes[dest..dest + row_width]
                .chunks_exact_mut(4)
                .zip(tile.padded_samples()[source..source + row_width].chunks_exact(4))
            {
                output.copy_from_slice(&crate::canvas::display_pixel(pixel));
            }
        }
    }
    cancel.check().map_err(|e| e.to_string())?;
    let display = DisplayFrame::reserved_premultiplied(w, h, stride, bytes, reservation);
    loading_stage("display_conversion_from_tiles", started);
    display
}

pub(crate) fn opening_region(
    current: [u32; 2],
    opening: [u32; 2],
    current_region: RenderRegion,
) -> RenderRegion {
    if current == opening {
        return current_region;
    }
    // Keep a reusable reference in opening coordinates across zoom and pan.
    let mut region = RenderRegion::full(opening);
    let [width, height] = opening.map(u64::from);
    while width.div_ceil(1 << region.mip) * height.div_ceil(1 << region.mip)
        > (MAX_DISPLAY_BYTES / 4) as u64
    {
        region.mip += 1;
    }
    region
}

fn render_pair(
    renderer: &Renderer,
    current: &DocumentSnapshot,
    opening: Option<&DocumentSnapshot>,
    identity: &FrameIdentity,
    cancel: &CancelToken,
) -> Result<(DisplayFrame, Option<DisplayFrame>), String> {
    let frame = render(renderer, current, identity, cancel)?;
    let before = opening
        .map(|opening| {
            cancel.check().map_err(|e| e.to_string())?;
            if opening.document == current.document
                && opening.state_id == current.state_id
                && identity.preview.is_none()
            {
                frame.duplicate()
            } else {
                let current_canvas = current.state.canvas();
                let opening_canvas = opening.state.canvas();
                let mut reference =
                    FrameIdentity::new(identity.tab, identity.serial, opening, None, identity.view);
                reference.region = opening_region(
                    [current_canvas.width, current_canvas.height],
                    [opening_canvas.width, opening_canvas.height],
                    identity.region,
                );
                render(renderer, opening, &reference, cancel)
            }
        })
        .transpose()?;
    Ok((frame, before))
}
#[cfg(test)]
mod tests {
    #[test]
    fn view_lane_wakes_a_waiting_consumer_without_polling() {
        struct Notify(mpsc::Sender<()>);
        impl std::task::Wake for Notify {
            fn wake(self: Arc<Self>) {
                self.0.send(()).unwrap();
            }
        }

        let (send, ready) = mpsc::channel();
        let waker = Waker::from(Arc::new(Notify(send)));
        let mut context = std::task::Context::from_waker(&waker);
        let mut worker = Worker::new();
        let jpeg = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../visualysium-formats/tests/data/common-raster/baseline.jpg");
        for (ticket, use_warm_fit) in [false, true].into_iter().enumerate() {
            let mut notification = std::pin::pin!(worker.notification());
            assert!(std::future::Future::poll(notification.as_mut(), &mut context).is_pending());
            worker
                .enqueue(Job {
                    tab: 1,
                    ticket: ticket as u64,
                    task: Task::ViewOpen {
                        path: jpeg.clone(),
                        edge: 1440,
                        use_warm_fit,
                        detail: None,
                    },
                    cancel: CancelToken::default(),
                })
                .unwrap();
            ready
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap();
            assert!(std::future::Future::poll(notification.as_mut(), &mut context).is_ready());
            assert_eq!(worker.poll().unwrap().ticket, ticket as u64);
        }
    }

    fn controlled_worker() -> (Worker, mpsc::Receiver<Job>, mpsc::SyncSender<Finished>) {
        let (send, jobs) = mpsc::sync_channel(1);
        let (finish, receive) = mpsc::sync_channel(1);
        (
            Worker {
                wake: CompletionWake::default(),
                send: Some(send),
                receive,
                pending: VecDeque::new(),
                active: None,
                handle: None,
                hardware_gpu: Arc::new(AtomicBool::new(false)),
                vulkan_initialized: Arc::new(AtomicBool::new(false)),
                views: ViewPool {
                    pending: VecDeque::new(),
                    lanes: Vec::new(),
                    warm_edge: None,
                    decoded: Arc::default(),
                    resources: ViewPool::resources(),
                },
            },
            jobs,
            finish,
        )
    }

    #[test]
    fn rapid_photo_render_retains_latest_job_and_rejects_stale_completion() {
        let (mut worker, jobs, finish) = controlled_worker();
        let mut tab = crate::tabs::Tab::loading(7, "Photo".into(), None);
        let mut session = editor::blank(16, 16).unwrap();
        let mut tokens = Vec::new();
        let mut identities = Vec::new();
        for ticket in 1..=24 {
            session
                .preview_photo(
                    0,
                    None,
                    ops::OperationKind::Exposure {
                        ev: ticket as f32 / 8.,
                    },
                )
                .unwrap();
            let current = session.snapshot();
            let preview = session.preview.as_ref().map(|draft| draft.preview);
            let identity = FrameIdentity::new(tab.id, ticket, &current, preview, 0);
            tab.render_cancel.cancel();
            tab.render_cancel = CancelToken::default();
            tab.expected = Some(identity.clone());
            tokens.push(tab.render_cancel.clone());
            identities.push(identity.clone());
            worker
                .enqueue(Job {
                    tab: tab.id,
                    ticket,
                    cancel: tab.render_cancel.clone(),
                    task: Task::Render {
                        identity,
                        current,
                        opening: None,
                    },
                })
                .unwrap();
        }
        let active = jobs.try_recv().unwrap();
        assert_eq!(active.ticket, 1);
        assert_eq!(worker.pending.len(), 1);
        assert!(tokens[..23].iter().all(|token| token.check().is_err()));
        let stale = identities.remove(0);
        finish
            .send(Finished {
                tab: tab.id,
                ticket: 1,
                completion: Completion::Render {
                    identity: stale,
                    frames: Err("superseded".into()),
                },
            })
            .unwrap();
        let Completion::Render { identity, .. } = worker.poll().unwrap().completion else {
            panic!("render completion");
        };
        assert!(!tab.accepts(&identity));
        worker.dispatch();
        let latest = jobs.try_recv().unwrap();
        assert_eq!(latest.ticket, 24);
        assert!(latest.cancel.check().is_ok());
        let Task::Render {
            identity, current, ..
        } = latest.task
        else {
            panic!("latest render");
        };
        assert!(tab.accepts(&identity));
        assert_eq!(current.state_id, session.snapshot().state_id);
    }

    #[test]
    #[ignore = "opt-in CPU timing probe"]
    fn editing_latency_probe() {
        use std::time::Instant;
        for (width, height) in [(640, 400), (1600, 1000)] {
            let cancel = CancelToken::default();
            let samples = (0..width * height)
                .flat_map(|index| {
                    let x = (index % width) as f32 / width as f32;
                    let y = (index / width) as f32 / height as f32;
                    [x, y * 0.8, (x + y) * 0.35, 0.75]
                })
                .collect();
            let frame =
                LinearFrame::new(width, height, samples, &ResourceLimits::default()).unwrap();
            let blobs = Arc::new(MemoryBlobStore::default());
            let source = stage_frame(
                &frame,
                None,
                "Editing timing".into(),
                blobs.as_ref(),
                &cancel,
            )
            .unwrap();
            let source_id = source.id();
            let sources = Arc::new(SourceStore::new(vec![source], blobs.clone()).unwrap());
            let renderer = Renderer::new(
                RendererConfig {
                    threads: 1,
                    preference: BackendPreference::Cpu,
                    ..Default::default()
                },
                blobs,
                None,
            )
            .unwrap();
            for history in [0, 24] {
                for family in 0..20 {
                    let state = DocumentState::from_source(source_id, &sources).unwrap();
                    let document =
                        Document::new(state, sources.clone(), HistoryLimits::default()).unwrap();
                    let mut session = Session::new(
                        document,
                        SaveCoordinator::default(),
                        SaveOptions::default(),
                        Vec::new(),
                        "CPU probe".into(),
                    );
                    for step in 0..history {
                        session
                            .preview_photo(
                                0,
                                None,
                                ops::OperationKind::Exposure {
                                    ev: (step % 3 + 1) as f32 / 16.,
                                },
                            )
                            .unwrap();
                        session.commit().unwrap();
                    }
                    let start_snapshot = session.snapshot();
                    let draw = |snapshot: &DocumentSnapshot, preview| {
                        let identity = FrameIdentity::new(1, 1, snapshot, preview, 0);
                        render(&renderer, snapshot, &identity, &cancel).unwrap()
                    };
                    let original = draw(&start_snapshot, None);
                    let input;
                    let mut preview_ms = None;
                    let started = Instant::now();
                    let final_frame = if family < 16 {
                        let (_, op) = session.photo_operation(family, None).unwrap();
                        let mut edit = op.kind;
                        if let ops::OperationKind::Curves { scopes } = &mut edit {
                            scopes[0][0].nodes.insert(1, [0.5, 0.625]);
                        } else {
                            let (parameter, value) = match family {
                                5 | 7 => (0, 0.125),
                                8 => (0, 5900.5),
                                9 => (0, 27.125),
                                14 => (2, 0.625),
                                15 => (5, -0.625),
                                _ => (0, 0.625),
                            };
                            editor::set_parameter(&mut edit, parameter, value).unwrap();
                        }
                        session.preview_photo(family, None, edit).unwrap();
                        input = started.elapsed();
                        let preview_start = Instant::now();
                        let preview = draw(
                            &session.snapshot(),
                            session.preview.as_ref().map(|draft| draft.preview),
                        );
                        preview_ms = Some(preview_start.elapsed().as_secs_f64() * 1000.);
                        let apply_start = Instant::now();
                        session.commit().unwrap();
                        let committed = draw(&session.snapshot(), None);
                        assert_eq!(preview.as_ref(), committed.as_ref());
                        (committed, apply_start.elapsed())
                    } else {
                        let canvas = start_snapshot.state.canvas();
                        match family {
                            16 => session.apply_canvas(
                                CanvasEdit::crop_rect(
                                    canvas,
                                    [8., 8., f64::from(width - 8), f64::from(height - 8)],
                                    None,
                                )
                                .unwrap(),
                            ),
                            17 => session.apply_canvas(CanvasEdit::Rotate { quarter_turns: 1 }),
                            18 => {
                                let mut resized = canvas.clone();
                                resized.width /= 2;
                                resized.height /= 2;
                                session.apply_canvas(CanvasEdit::Resize { canvas: resized })
                            }
                            _ => session.apply_transform(
                                Homography::new([1., 0., 7.25, 0., 1., 3.5, 0., 0., 1.]).unwrap(),
                            ),
                        }
                        .unwrap();
                        input = started.elapsed();
                        let committed = draw(&session.snapshot(), None);
                        (committed, started.elapsed())
                    };
                    assert_eq!(
                        session.document.capture_project().unwrap().cursor(),
                        history + 1
                    );
                    session.undo(false).unwrap();
                    assert_eq!(session.snapshot().state_id, start_snapshot.state_id);
                    assert_eq!(draw(&session.snapshot(), None).as_ref(), original.as_ref());
                    session.undo(true).unwrap();
                    assert_eq!(
                        draw(&session.snapshot(), None).as_ref(),
                        final_frame.0.as_ref()
                    );
                    let label = editor::ADJUSTMENTS
                        .get(family as usize)
                        .copied()
                        .unwrap_or_else(|| {
                            ["Crop", "Rotate", "Resize", "Transform"][(family - 16) as usize]
                        });
                    eprintln!("{width}x{height} history={history:02} {label}: model_input_ms={:.3} preview_ms={preview_ms:?} apply_ms={:.3}", input.as_secs_f64() * 1000., final_frame.1.as_secs_f64() * 1000.);
                }
            }
        }
    }

    struct ControlledViewLane {
        jobs: mpsc::Receiver<Job>,
        finish: mpsc::SyncSender<ViewDone>,
    }

    fn controlled_view_pool() -> (ViewPool, Vec<ControlledViewLane>) {
        let mut jobs = Vec::new();
        let lanes = (0..2)
            .map(|_| {
                let (send, receive_job) = mpsc::sync_channel(1);
                let (finish, receive) = mpsc::sync_channel(1);
                jobs.push(ControlledViewLane {
                    jobs: receive_job,
                    finish,
                });
                ViewLane {
                    send: Some(send),
                    receive,
                    active: None,
                    handle: None,
                }
            })
            .collect();
        (
            ViewPool {
                lanes,
                pending: VecDeque::new(),
                warm_edge: None,
                decoded: Arc::default(),
                resources: ViewPool::resources(),
            },
            jobs,
        )
    }

    fn view_job(tab: TabId, ticket: u64, interactive: bool) -> Job {
        Job {
            tab,
            ticket,
            cancel: CancelToken::default(),
            task: Task::ViewOpen {
                path: "same.jpg".into(),
                edge: 1440,
                use_warm_fit: interactive,
                detail: None,
            },
        }
    }

    fn wait_for_open(worker: &mut Worker, ticket: u64) -> Result<Opened, String> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if let Some(Finished {
                ticket: actual,
                completion: Completion::Open(result),
                ..
            }) = worker.poll()
            {
                assert_eq!(actual, ticket);
                return result;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "document open stalled"
            );
            thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    #[cfg(debug_assertions)]
    #[test]
    fn jpeg_decode_overlap_survives_document_setup_and_running_warm_fit() {
        use std::time::Duration;

        let mut worker = Worker::new();
        worker
            .enqueue(Job {
                task: Task::New(1, 1),
                ..view_job(1, 1, false)
            })
            .unwrap();
        assert!(matches!(
            wait_for_open(&mut worker, 1),
            Ok(Opened::Editable(_))
        ));

        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../visualysium-formats/tests/data/common-raster");
        let (entered, inside) = mpsc::channel();
        worker.views.shutdown();
        worker.views = ViewPool::spawn(
            3,
            worker.wake.clone(),
            Some(Arc::new(move |tab| {
                let (release, gate) = mpsc::channel();
                if entered.send((tab, release)).is_ok() {
                    let _ = gate.recv_timeout(Duration::from_secs(15));
                }
            })),
        );
        let wait_inside = |expected| {
            let (tab, release) = inside
                .recv_timeout(Duration::from_secs(3))
                .expect("lane did not enter the Formats JPEG decode boundary");
            assert_eq!(tab, expected);
            release
        };
        worker.warm_fit(vec![root.join("baseline.jpg")], 1440);
        let warm = wait_inside(0);
        let mut foreground = Vec::new();
        for (tab, name) in [(2, "baseline.jpg"), (3, "progressive.jpg")] {
            worker
                .enqueue(Job {
                    task: Task::ViewOpen {
                        path: root.join(name),
                        edge: 1440,
                        use_warm_fit: false,
                        detail: None,
                    },
                    ..view_job(tab, 1, false)
                })
                .unwrap();
            foreground.push(wait_inside(tab));
        }
        for release in foreground {
            release.send(()).unwrap();
        }
        for _ in 0..2 {
            assert!(matches!(
                wait_for_open(&mut worker, 1),
                Ok(Opened::Viewing(_))
            ));
        }
        warm.send(()).unwrap();
    }

    #[test]
    fn fallback_rejects_replacement_between_view_and_document_lanes() {
        let root =
            std::env::temp_dir().join(format!("vlys-preview-fallback-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("photo.nef");
        let replacement = root.join("replacement.nef");
        let fixture =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/images/signed-float.exr");
        std::fs::copy(&fixture, &path).unwrap();
        std::fs::copy(&fixture, &replacement).unwrap();

        let mut worker = Worker::new();
        let job = |ticket| Job {
            task: Task::ViewOpen {
                path: path.clone(),
                edge: 1440,
                use_warm_fit: true,
                detail: None,
            },
            ..view_job(1, ticket, true)
        };
        worker.enqueue(job(1)).unwrap();
        let Ok(Opened::Editable(session)) = wait_for_open(&mut worker, 1) else {
            panic!("unchanged optional-preview miss must open an editable session");
        };
        assert_eq!(session.opened_file, viewing::FileStamp::read(&path));

        worker.enqueue(job(2)).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let fallback = loop {
            if let Some(ViewDone::Fallback(job)) = worker.views.poll() {
                break job;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "view lane did not produce a fallback"
            );
            thread::sleep(std::time::Duration::from_millis(1));
        };
        std::fs::rename(replacement, &path).unwrap();
        worker.enqueue(fallback).unwrap();
        let rejected = wait_for_open(&mut worker, 2);
        std::fs::remove_dir_all(root).unwrap();
        assert!(rejected.is_err_and(|error| error.contains("changed on disk")));
    }

    #[test]
    fn foreground_never_waits_for_unrelated_warm_fit_and_coalesces() {
        let (mut pool, jobs) = controlled_view_pool();
        pool.warm_fit(vec!["unrelated.jpg".into(), "next.jpg".into()], 1440);
        let warm = jobs[1].jobs.try_recv().unwrap();
        assert!(pool.enqueue(view_job(7, 1, true)).is_ok());
        assert!(warm.cancel.check().is_ok());
        let first = jobs[0].jobs.try_recv().unwrap();
        assert!(pool.enqueue(view_job(7, 2, true)).is_ok());
        assert!(pool.enqueue(view_job(7, 3, true)).is_ok());
        assert!(first.cancel.check().is_err());
        assert_eq!(pool.pending[0].job.ticket, 3);
        assert!(matches!(pool.pending[1].job.task, Task::WarmFit { .. }));
    }

    #[test]
    fn worker_defers_edit_renderer_and_honors_force_cpu_fallback() {
        let worker = Worker::new();
        assert!(
            !worker.is_hardware_gpu_active(),
            "browse/viewer startup must not eagerly initialize Vulkan"
        );
        let prev = std::env::var_os("VISUALYSIUM_FORCE_CPU");
        std::env::set_var("VISUALYSIUM_FORCE_CPU", "1");
        let gpu_flag = AtomicBool::new(true);
        let vk_flag = AtomicBool::new(false);
        let renderer = create_edit_renderer(&gpu_flag, &vk_flag).expect("CPU fallback renderer");
        match prev {
            Some(v) => std::env::set_var("VISUALYSIUM_FORCE_CPU", v),
            None => std::env::remove_var("VISUALYSIUM_FORCE_CPU"),
        }
        assert!(!gpu_flag.load(Ordering::Relaxed));
        assert!(!vk_flag.load(Ordering::Relaxed));
        assert!(!renderer.is_hardware_gpu_active());

        let session = editor::blank(64, 48).expect("blank session");
        let snapshot = session.snapshot();
        let identity = FrameIdentity::new(1, 1, &snapshot, None, 0);
        let cancel = CancelToken::default();
        let (current, before) = render_pair(&renderer, &snapshot, None, &identity, &cancel)
            .expect("CPU fallback render");
        let rows: Vec<&[u8]> = current.rgba_rows().collect();
        assert_eq!(rows.len(), 48);
        assert_eq!(rows[0].len(), 64 * 4);
        assert!(before.is_none());
    }

    #[cfg(debug_assertions)]
    type JpegGates = mpsc::Receiver<(TabId, mpsc::Sender<()>)>;

    #[cfg(debug_assertions)]
    fn gated_jpeg_pool(count: usize) -> (Worker, JpegGates) {
        let mut worker = Worker::new();
        let (entered, gates) = mpsc::channel();
        worker.views.shutdown();
        worker.views = ViewPool::spawn(
            count,
            worker.wake.clone(),
            Some(Arc::new(move |tab| {
                let (release, gate) = mpsc::channel();
                if entered.send((tab, release)).is_ok() {
                    let _ = gate.recv_timeout(std::time::Duration::from_secs(10));
                }
            })),
        );
        (worker, gates)
    }

    #[cfg(debug_assertions)]
    fn jpeg_fixture(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../visualysium-formats/tests/data/common-raster")
            .join(name)
    }

    #[cfg(debug_assertions)]
    fn gated_decode(gates: &JpegGates, expected: TabId) -> mpsc::Sender<()> {
        let (tab, release) = gates
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        assert_eq!(tab, expected);
        release
    }

    #[cfg(debug_assertions)]
    fn jpeg_open(path: PathBuf, tab: TabId, ticket: u64) -> Job {
        Job {
            task: Task::ViewOpen {
                path,
                edge: 1440,
                use_warm_fit: true,
                detail: None,
            },
            ..view_job(tab, ticket, true)
        }
    }

    #[cfg(debug_assertions)]
    #[test]
    fn four_warm_decodes_run_while_both_reserved_foreground_lanes_are_busy() {
        let (mut worker, gates) = gated_jpeg_pool(8);
        let foreground = jpeg_fixture("baseline.jpg");
        worker.enqueue(jpeg_open(foreground.clone(), 1, 1)).unwrap();
        let mut releases = vec![gated_decode(&gates, 1)];
        let alternate_baseline = foreground
            .parent()
            .unwrap()
            .join("../common-raster/baseline.jpg");
        worker.warm_fit(
            vec![
                jpeg_fixture("progressive.jpg"),
                jpeg_fixture("gray.jpg"),
                jpeg_fixture("exif-srgb.jpg"),
                alternate_baseline,
            ],
            1440,
        );
        for _ in 0..4 {
            releases.push(gated_decode(&gates, 0));
        }
        worker.enqueue(jpeg_open(foreground, 2, 1)).unwrap();
        releases.push(gated_decode(&gates, 2));
        assert_eq!(worker.views.lanes[0].active.as_ref().unwrap().tab, 1);
        assert_eq!(worker.views.lanes[1].active.as_ref().unwrap().tab, 2);
        assert!(worker.views.lanes[2..6]
            .iter()
            .all(|lane| lane.active.as_ref().unwrap().kind == WARM));
        for release in releases {
            release.send(()).unwrap();
        }
        for _ in 0..2 {
            assert!(matches!(
                wait_for_open(&mut worker, 1),
                Ok(Opened::Viewing(_))
            ));
        }
    }

    #[cfg(debug_assertions)]
    #[test]
    fn matching_in_flight_warm_fit_delivers_the_adopted_open() {
        let (mut worker, gates) = gated_jpeg_pool(4);
        let path = jpeg_fixture("baseline.jpg");
        worker.warm_fit(vec![path.clone()], 1440);
        let release = gated_decode(&gates, 0);
        worker.enqueue(jpeg_open(path.clone(), 7, 42)).unwrap();
        worker.warm_fit(Vec::new(), 1440);
        assert!(worker.views.lanes[0].active.is_none());
        let active = worker.views.lanes[2].active.as_ref().unwrap();
        assert_eq!(active.tab, 7);
        assert!(active.cancel.check().is_ok());
        release.send(()).unwrap();
        assert!(matches!(wait_for_open(&mut worker, 42),
            Ok(Opened::Viewing(photo)) if photo.source.path == path));
        assert!(gates.try_recv().is_err());
    }

    #[cfg(debug_assertions)]
    #[test]
    fn adopted_warm_fit_reopens_a_file_replaced_before_delivery() {
        use std::time::Duration;

        let (mut worker, gates) = gated_jpeg_pool(4);
        let folder =
            std::env::temp_dir().join(format!("vlys-adopt-replaced-{}", std::process::id()));
        std::fs::create_dir(&folder).unwrap();
        let path = folder.join("photo.jpg");
        let replacement = folder.join("replacement.jpg");
        std::fs::copy(jpeg_fixture("baseline.jpg"), &path).unwrap();
        std::fs::copy(jpeg_fixture("gray.jpg"), &replacement).unwrap();
        let original_stamp = viewing::FileStamp::read(&path).unwrap();
        worker.warm_fit(vec![path.clone()], 1440);
        gated_decode(&gates, 0).send(()).unwrap();

        let lane = &mut worker.views.lanes[2];
        let warm = lane.receive.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(
            matches!(&warm, ViewDone::WarmResult(Some(photo)) if photo.source.stamp == original_stamp)
        );
        let (send, receive) = mpsc::sync_channel(1);
        send.send(warm).unwrap();
        lane.receive = receive;

        std::fs::rename(replacement, &path).unwrap();
        worker.enqueue(jpeg_open(path.clone(), 7, 42)).unwrap();
        assert!(worker.poll().is_none());
        gated_decode(&gates, 7).send(()).unwrap();
        assert!(matches!(wait_for_open(&mut worker, 42),
            Ok(Opened::Viewing(photo)) if Some(photo.source.stamp) == viewing::FileStamp::read(&path)
                && photo.source.stamp != original_stamp));
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[cfg(debug_assertions)]
    #[test]
    fn cancelling_the_foreground_tab_cancels_the_adopted_decode() {
        let (mut worker, gates) = gated_jpeg_pool(4);
        let path = jpeg_fixture("baseline.jpg");
        worker.warm_fit(vec![path.clone()], 1440);
        let release = gated_decode(&gates, 0);
        let job = jpeg_open(path, 7, 42);
        let foreground = job.cancel.clone();
        worker.enqueue(job).unwrap();
        let decode = worker.views.lanes[2]
            .active
            .as_ref()
            .unwrap()
            .cancel
            .clone();
        worker.cancel_tab(7);
        assert!(foreground.check().is_err());
        assert!(decode.check().is_err());
        release.send(()).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while worker.views.lanes[2].active.is_some() {
            assert!(
                worker.poll().is_none(),
                "cancelled open published a completion"
            );
            assert!(std::time::Instant::now() < deadline);
            thread::yield_now();
        }
    }

    #[cfg(debug_assertions)]
    #[test]
    fn replacing_an_itinerary_keeps_matching_active_and_pending_fits() {
        let (mut worker, gates) = gated_jpeg_pool(4);
        let b = jpeg_fixture("baseline.jpg");
        let old = jpeg_fixture("progressive.jpg");
        let c = jpeg_fixture("gray.jpg");
        let d = jpeg_fixture("exif-srgb.jpg");
        worker.warm_fit(vec![b.clone(), old, c.clone()], 1440);
        let releases = [gated_decode(&gates, 0), gated_decode(&gates, 0)];
        let token = |index: usize| {
            worker.views.lanes[index]
                .active
                .as_ref()
                .unwrap()
                .cancel
                .clone()
        };
        let (keep, retire) = (token(2), token(3));
        let pending = worker.views.pending[0].job.cancel.clone();
        worker.warm_fit(vec![b, c.clone(), d.clone()], 1440);
        assert!(keep.check().is_ok());
        assert!(retire.check().is_err());
        assert_eq!(worker.views.pending.len(), 2);
        assert!(
            matches!(&worker.views.pending[0].job.task, Task::WarmFit { path, .. } if *path == c)
        );
        assert!(
            matches!(&worker.views.pending[1].job.task, Task::WarmFit { path, .. } if *path == d)
        );
        worker.views.pending[0].job.cancel.cancel();
        assert!(
            pending.check().is_err(),
            "matching pending job was replaced"
        );
        for release in releases {
            release.send(()).unwrap();
        }
    }

    #[test]
    fn comparison_panes_dispatch_concurrently() {
        let (mut pool, jobs) = controlled_view_pool();
        assert!(pool.enqueue(view_job(7, 1, false)).is_ok());
        assert!(pool.enqueue(view_job(8, 1, false)).is_ok());
        assert_eq!(jobs[0].jobs.try_recv().unwrap().tab, 7);
        assert_eq!(jobs[1].jobs.try_recv().unwrap().tab, 8);
        assert!(pool.pending.is_empty());
    }

    #[test]
    fn foreground_and_all_warm_lanes_share_byte_budgets() {
        let resources = ViewPool::resources();
        let (foreground, warm) = ViewPool::decode_limits(&resources, 2, 4);
        let foreground = foreground.resources();
        let _cpu = foreground.cpu.reserve(768 << 20).unwrap();
        let _scratch = foreground.scratch.reserve(640 << 20).unwrap();
        let _ui = foreground.ui.reserve(320 << 20).unwrap();

        for limits in warm {
            let warm = limits.resources();
            for pool in [&warm.cpu, &warm.scratch, &warm.ui] {
                assert!(matches!(
                    pool.reserve(1),
                    Err(CoreError::ResourceLimit(LimitKind::BufferBytes))
                ));
            }
        }
    }

    #[test]
    fn contended_buffer_limit_retries_once_after_warm_lane_drains() {
        let (mut pool, lanes) = controlled_view_pool();
        let pressure = pool.resources.scratch.reserve((448 << 20) + 1).unwrap();
        pool.warm_fit(vec!["warm.jpg".into()], 1440);
        assert!(lanes[1].jobs.try_recv().is_err());
        drop(pressure);
        pool.dispatch();
        let warm = lanes[1].jobs.try_recv().unwrap();

        assert!(pool.enqueue(view_job(7, 1, true)).is_ok());
        let foreground = lanes[0].jobs.try_recv().unwrap();
        assert!(lanes[0]
            .finish
            .send(ViewDone::BufferBytes(foreground))
            .is_ok());
        assert!(pool.poll().is_none());
        assert!(warm.cancel.check().is_err());
        assert!(lanes[0].jobs.try_recv().is_err());

        assert!(lanes[1].finish.send(ViewDone::WarmResult(None)).is_ok());
        assert!(pool.poll().is_none());
        let retry = lanes[0].jobs.try_recv().unwrap();
        assert_eq!((retry.tab, retry.ticket), (7, 1));
        assert!(pool.enqueue(view_job(8, 2, true)).is_ok());
        assert!(lanes[1].jobs.try_recv().is_err());

        assert!(lanes[0].finish.send(ViewDone::BufferBytes(retry)).is_ok());
        assert!(matches!(
            pool.poll(),
            Some(ViewDone::Finished(Finished {
                tab: 7,
                ticket: 1,
                completion: Completion::Open(Err(_)),
            }))
        ));
        assert!(pool.poll().is_none());
        assert_eq!(lanes[0].jobs.try_recv().unwrap().ticket, 2);
    }

    #[test]
    fn cold_24mp_uncompressed_tiff_comparison_opens_both_panes() {
        use gtk::gdk_pixbuf::{Colorspace, Pixbuf};
        use std::time::{Duration, Instant};

        let root = std::env::temp_dir().join(format!("vlys-pane-tiff-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let paths = [root.join("left.tiff"), root.join("right.tiff")];
        let pixels = Pixbuf::new(Colorspace::Rgb, false, 8, 6000, 4000).unwrap();
        pixels.fill(0x305080ff);
        pixels
            .savev(&paths[0], "tiff", &[("compression", "1")])
            .unwrap();
        assert!(std::fs::metadata(&paths[0]).unwrap().len() >= 6000 * 4000 * 3);
        std::fs::copy(&paths[0], &paths[1]).unwrap();
        drop(pixels);

        let mut pool = ViewPool::spawn(
            3,
            CompletionWake::default(),
            #[cfg(debug_assertions)]
            None,
        );
        for (index, path) in paths.iter().enumerate() {
            let tab = (1 << 63) + index as u64;
            let job = Job {
                task: Task::ViewOpen {
                    path: path.clone(),
                    edge: 1440,
                    use_warm_fit: false,
                    detail: None,
                },
                ..view_job(tab, index as u64, false)
            };
            assert!(pool.enqueue(job).is_ok());
        }
        assert!(pool.lanes[..2]
            .iter()
            .all(|lane| lane.active.as_ref().unwrap().contended));

        let deadline = Instant::now() + Duration::from_secs(30);
        let mut opened = [false; 2];
        while opened.contains(&false) {
            if let Some(ViewDone::Finished(done)) = pool.poll() {
                let index = done.ticket as usize;
                assert!(!opened[index]);
                let Completion::Open(result) = done.completion else {
                    panic!("expected a pane open");
                };
                let Opened::Viewing(photo) = result.unwrap() else {
                    panic!("expected a viewing photo");
                };
                assert_eq!(photo.source.path, paths[index]);
                assert_eq!(photo.source.dimensions, [6000, 4000]);
                opened[index] = true;
            } else {
                assert!(Instant::now() < deadline, "Comparison opens stalled");
                thread::sleep(Duration::from_millis(1));
            }
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn document_completion_owner_schedules_first_render_before_dispatch() {
        let (mut worker, jobs, finish) = controlled_worker();
        worker
            .enqueue(Job {
                tab: 7,
                ticket: 0,
                cancel: CancelToken::default(),
                task: Task::Open("selected.png".into()),
            })
            .unwrap();
        jobs.try_recv().unwrap();
        finish
            .send(Finished {
                tab: 7,
                ticket: 0,
                completion: Completion::Open(Err("controlled completion".into())),
            })
            .unwrap();
        assert!(worker.poll().is_some());
        assert!(worker.active.is_none());
        assert!(jobs.try_recv().is_err());
        let session = editor::blank(2, 2).unwrap();
        let current = session.snapshot();
        worker
            .enqueue(Job {
                tab: 7,
                ticket: 1,
                cancel: CancelToken::default(),
                task: Task::Render {
                    identity: FrameIdentity::new(7, 1, &current, None, 0),
                    current,
                    opening: None,
                },
            })
            .unwrap();
        assert!(matches!(jobs.try_recv().unwrap().task, Task::Render { .. }));
    }

    #[test]
    fn identical_opening_reuses_pixels_and_edits_keep_an_independent_reference() {
        let renderer = Renderer::cpu(ResourceLimits::default());
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../visualysium-formats/tests/data/common-raster/baseline.jpg");
        let Opened::Editable(mut session) = open(&fixture, &CancelToken::default()).unwrap() else {
            panic!("editable photograph");
        };
        let current = session.snapshot();
        let identity = FrameIdentity::new(7, 1, &current, None, 0);
        let (a, b) = render_pair(
            &renderer,
            &current,
            Some(&session.opening),
            &identity,
            &CancelToken::default(),
        )
        .unwrap();
        assert_eq!(a.as_ref(), b.unwrap().as_ref());
        session
            .add_operation(ops::OperationKind::Exposure { ev: 1. })
            .unwrap();
        let changed = session.snapshot();
        assert_ne!(changed.state_id, session.opening.state_id);
        let identity = FrameIdentity::new(7, 2, &changed, None, 0);
        let (changed_pixels, b) = render_pair(
            &renderer,
            &changed,
            Some(&session.opening),
            &identity,
            &CancelToken::default(),
        )
        .unwrap();
        let expected = render(
            &renderer,
            &session.opening,
            &identity,
            &CancelToken::default(),
        )
        .unwrap();
        let before = b.unwrap();
        assert_ne!(
            changed_pixels.as_ref(),
            before.as_ref(),
            "a visible edit must not reuse current pixels as the opening reference"
        );
        assert_eq!(before.as_ref(), expected.as_ref());
    }

    #[test]
    fn render_pair_after_non_square_quarter_turn() {
        assert_render_pair_after_canvas_edit(
            editor::blank(32, 16).unwrap(),
            CanvasEdit::Rotate { quarter_turns: 1 },
            [16, 32],
        );
    }

    #[test]
    fn render_pair_after_resize_growing_both_axes() {
        let session = editor::blank(32, 16).unwrap();
        let mut canvas = session.opening.state.canvas().clone();
        canvas.width = 48;
        canvas.height = 36;
        assert_render_pair_after_canvas_edit(session, CanvasEdit::Resize { canvas }, [48, 36]);
    }

    #[test]
    fn view_open_with_preserved_detail_returns_initial_detail_atomically() {
        use gtk::gdk_pixbuf::{Colorspace, Pixbuf};
        use std::time::{Duration, Instant};

        let root = std::env::temp_dir().join(format!("vlys-keep-detail-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir(&root).unwrap();
        let path = root.join("large.jpg");
        let pixels = Pixbuf::new(Colorspace::Rgb, false, 8, 2400, 1800).unwrap();
        pixels.fill(0x2060a0ff);
        pixels.savev(&path, "jpeg", &[("quality", "90")]).unwrap();
        drop(pixels);

        let mut pool = ViewPool::spawn(
            2,
            CompletionWake::default(),
            #[cfg(debug_assertions)]
            None,
        );
        let preserved = PreservedDetail {
            view: crate::view::View {
                zoom: 2.0,
                pan: [0.0, 0.0],
                fit: false,
                epoch: 1,
            },
            from_dimensions: [2400, 1800],
            viewport: [800.0, 600.0],
            scale: 1,
        };
        for ticket in [1u64, 2] {
            assert!(pool
                .enqueue(Job {
                    tab: 42,
                    ticket,
                    cancel: CancelToken::default(),
                    task: Task::ViewOpen {
                        path: path.clone(),
                        edge: 800,
                        use_warm_fit: true,
                        detail: Some(preserved),
                    },
                })
                .is_ok());
            let deadline = Instant::now() + Duration::from_secs(10);
            let photo = loop {
                if let Some(ViewDone::Finished(done)) = pool.poll() {
                    let Completion::Open(Ok(Opened::Viewing(photo))) = done.completion else {
                        panic!("expected viewing open");
                    };
                    break photo;
                }
                assert!(Instant::now() < deadline, "view open stalled");
                thread::sleep(Duration::from_millis(1));
            };
            let (region, frame) = photo
                .initial_detail
                .expect("zoomed ViewOpen must deliver initial_detail atomically");
            assert_eq!(region.mip, 0);
            assert_eq!(frame.dimensions(), [region.roi.width, region.roi.height]);
            assert!(
                region.roi.width < 2400 && region.roi.height < 1800,
                "ROI should be cropped to visible viewport tiles"
            );
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    fn assert_render_pair_after_canvas_edit(
        mut session: Session,
        edit: CanvasEdit,
        [width, height]: [usize; 2],
    ) {
        let renderer = Renderer::cpu(ResourceLimits::default());
        let cancel = CancelToken::default();
        let opening_identity = FrameIdentity::new(7, 1, &session.opening, None, 0);
        let expected = render(&renderer, &session.opening, &opening_identity, &cancel).unwrap();
        session.apply_canvas(edit).unwrap();
        let current = session.snapshot();
        let identity = FrameIdentity::new(7, 2, &current, None, 0);
        let (after, before) = render_pair(
            &renderer,
            &current,
            Some(&session.opening),
            &identity,
            &cancel,
        )
        .unwrap();
        let before = before.unwrap();
        assert_eq!(after.rgba_rows().count(), height);
        assert_eq!(after.rgba_rows().next().unwrap().len(), width * 4);
        assert_eq!(before.rgba_rows().count(), 16);
        assert_eq!(before.rgba_rows().next().unwrap().len(), 32 * 4);
        assert_eq!(before.as_ref(), expected.as_ref());
    }

    #[test]
    fn opening_region_keeps_shared_detail_and_bounds_large_references() {
        let opening = [8193, 2049];
        let detail = RenderRegion {
            roi: RectI {
                x: 512,
                y: 256,
                width: 512,
                height: 256,
            },
            mip: 1,
        };
        assert_eq!(opening_region(opening, opening, detail), detail);

        let current = [2049, 8193];
        let before = opening_region(current, opening, detail);
        assert_eq!(before.roi, RenderRegion::full(opening).roi);
        assert_eq!(before.mip, 1);
        assert_eq!(
            opening_region(current, opening, RenderRegion::full(current)),
            before,
            "the opening frame is reusable across edited-canvas region changes"
        );
    }

    #[test]
    fn odd_fit_edges_and_offset_detail_survive_edit_and_undo() {
        let (width, height) = (515, 259);
        let limits = ResourceLimits::default();
        let cancel = CancelToken::default();
        let sample = |x: u32, y: u32| {
            [
                (x % 5) as f32 / 16.,
                (y % 7) as f32 / 16.,
                0.125,
                [0.25, 0.5, 1., 0.][(x + y) as usize % 4],
            ]
        };
        let pixels = (0..height)
            .flat_map(|y| (0..width).flat_map(move |x| sample(x, y)))
            .collect();
        let frame = LinearFrame::new(width, height, pixels, &limits).unwrap();
        let blobs = Arc::new(MemoryBlobStore::default());
        let record = stage_frame(
            &frame,
            None,
            "Odd tile bounds".into(),
            blobs.as_ref(),
            &cancel,
        )
        .unwrap();
        let id = record.id();
        let sources = Arc::new(SourceStore::new(vec![record], blobs.clone()).unwrap());
        let state = DocumentState::from_source(id, &sources).unwrap();
        let document = Document::new(state, sources, HistoryLimits::default()).unwrap();
        let mut session = Session::new(
            document,
            SaveCoordinator::default(),
            SaveOptions::default(),
            Vec::new(),
            "Test".into(),
        );
        let renderer = Renderer::new(
            RendererConfig {
                preference: BackendPreference::Cpu,
                ..Default::default()
            },
            blobs,
            None,
        )
        .unwrap();
        for (view_epoch, edited) in [(1, false), (2, true), (3, false)] {
            if edited {
                session
                    .add_operation(ops::OperationKind::Exposure { ev: 1. })
                    .unwrap();
            } else if view_epoch == 3 {
                session.undo(false).unwrap();
            }
            let snapshot = session.snapshot();
            let sample = |x, y| {
                let mut pixel = sample(x, y);
                if edited {
                    for value in &mut pixel[..3] {
                        *value *= 2.;
                    }
                }
                pixel
            };
            let mut identity = FrameIdentity::new(view_epoch, view_epoch, &snapshot, None, 0);
            identity.region.mip = 1;
            let fit = render(&renderer, &snapshot, &identity, &cancel).unwrap();
            let expected: Vec<_> = (0..height)
                .step_by(2)
                .flat_map(|y| {
                    (0..width).step_by(2).flat_map(move |x| {
                        let mut sum = [0.; 4];
                        let mut count = 0;
                        for row in y..(y + 2).min(height) {
                            for col in x..(x + 2).min(width) {
                                let pixel = sample(col, row);
                                for channel in 0..3 {
                                    sum[channel] += f64::from(pixel[channel]) * f64::from(pixel[3]);
                                }
                                sum[3] += f64::from(pixel[3]);
                                count += 1;
                            }
                        }
                        let rgb = |channel: usize| {
                            if sum[3] == 0. {
                                0.
                            } else {
                                (sum[channel] / sum[3]) as f32
                            }
                        };
                        crate::canvas::display_pixel(&[
                            rgb(0),
                            rgb(1),
                            rgb(2),
                            (sum[3] / f64::from(count)) as f32,
                        ])
                    })
                })
                .collect();
            assert_eq!(fit.as_ref(), expected);
            identity.region = crate::view::RenderRegion {
                mip: 0,
                roi: visualysium_core::RectI {
                    x: 253,
                    y: 253,
                    width: 262,
                    height: 6,
                },
            };
            let detail = render(&renderer, &snapshot, &identity, &cancel).unwrap();
            let expected: Vec<_> = (253..height)
                .flat_map(|y| {
                    (253..width).flat_map(move |x| crate::canvas::display_pixel(&sample(x, y)))
                })
                .collect();
            assert_eq!(detail.as_ref(), expected);
        }
    }

    #[test]
    #[ignore = "requires VISUALYSIUM_LOADING_INPUTS/photo.png; developer timing probe"]
    fn large_view_stage_probe() {
        let folder = std::env::var_os("VISUALYSIUM_LOADING_INPUTS").expect("probe folder");
        let edge = std::env::var("VISUALYSIUM_FIT_EDGE")
            .map_or(1440, |value| value.parse::<u32>().unwrap());
        let path = Path::new(&folder).join("photo.png");
        let cancel = CancelToken::default();
        let mut cache = viewing::WarmFits::default();
        let mut fit = viewing::FitRenderer::new();
        let started = std::time::Instant::now();
        let photo = cache
            .open(&path, edge, false, &mut fit, &cancel)
            .unwrap()
            .unwrap();
        loading_stage("probe_cold_fit", started);
        let started = std::time::Instant::now();
        let mut region = crate::view::RenderRegion::full(photo.source.dimensions);
        region.roi.width = region.roi.width.min(edge);
        region.roi.height = region.roi.height.min(edge * 2 / 3);
        let detail = viewing::detail(
            &photo.source,
            region,
            photo.decoded,
            &ResourceLimits::default(),
            &cancel,
        )
        .unwrap();
        loading_stage("probe_first_detail", started);
        assert!(detail
            .frame
            .as_ref()
            .chunks_exact(4)
            .any(|pixel| pixel[3] < 255));
        if std::env::var_os("VISUALYSIUM_FIT_ONLY").is_some() {
            return;
        }
        let Opened::Editable(mut session) = open(&path, &cancel).unwrap() else {
            panic!("editable photograph");
        };
        for edited in [false, true] {
            if edited {
                session
                    .add_operation(ops::OperationKind::Exposure { ev: 1. })
                    .unwrap();
            }
            let snapshot = session.snapshot();
            for fit in [false, true] {
                let renderer = Renderer::cpu(ResourceLimits::default());
                let mut identity = FrameIdentity::new(1, 1, &snapshot, None, 0);
                if fit {
                    while photo.source.dimensions[0]
                        .max(photo.source.dimensions[1])
                        .div_ceil(1 << identity.region.mip)
                        > edge
                    {
                        identity.region.mip += 1;
                    }
                } else {
                    identity.region = region;
                }
                eprintln!(
                    "large_view edited={edited} fit={fit} mip={}",
                    identity.region.mip
                );
                let frame = render(&renderer, &snapshot, &identity, &cancel).unwrap();
                println!("pixels={}", frame.as_ref().len() / 4);
            }
        }
    }

    #[test]
    #[ignore = "requires VISUALYSIUM_LOADING_INPUTS/{photo,settle-0,settle-1,settle-2}.png"]
    fn large_png_worker_burst_probe() {
        use std::time::{Duration, Instant};
        let folder = std::env::var_os("VISUALYSIUM_LOADING_INPUTS").expect("probe folder");
        let folder = Path::new(&folder);
        let edge = std::env::var("VISUALYSIUM_FIT_EDGE")
            .map_or(1440, |value| value.parse::<u32>().unwrap());
        let mut worker = Worker::new();
        for burst in 0..3 {
            for tap in 0..4 {
                let tab = (burst * 5 + tap + 1) as TabId;
                if tap != 0 {
                    worker.cancel_tab(tab - 1);
                }
                let path = if tap == 3 {
                    folder.join(format!("settle-{burst}.png"))
                } else {
                    folder.join("photo.png")
                };
                let started = Instant::now();
                worker
                    .enqueue(Job {
                        tab,
                        ticket: 0,
                        cancel: CancelToken::default(),
                        task: Task::ViewOpen {
                            path: path.clone(),
                            edge,
                            use_warm_fit: true,
                            detail: None,
                        },
                    })
                    .unwrap();
                if tap != 3 {
                    std::thread::sleep(Duration::from_millis(8));
                    let _ = worker.poll();
                    continue;
                }
                loop {
                    assert!(
                        started.elapsed() < Duration::from_secs(10),
                        "final worker open timed out"
                    );
                    match worker.poll() {
                        Some(done) if done.tab == tab => {
                            let Completion::Open(Ok(Opened::Viewing(photo))) = done.completion
                            else {
                                panic!("last tap must open the requested photo");
                            };
                            assert_eq!(photo.source.path, path);
                            assert!(photo.fit.as_ref().chunks_exact(4).any(|p| p[3] < 255));
                            loading_stage("probe_burst_settle", started);
                            break;
                        }
                        Some(_) => {}
                        None => std::thread::sleep(Duration::from_millis(1)),
                    }
                }
            }
        }
    }

    /// Manual stage probe, deliberately without CI timing thresholds.
    #[test]
    #[ignore = "requires VISUALYSIUM_LOADING_INPUTS; records measured stage times"]
    fn loading_stage_probe() {
        use std::time::Instant;
        let folder = std::env::var("VISUALYSIUM_LOADING_INPUTS").expect("probe folder");
        let legacy = std::env::var_os("VISUALYSIUM_LOADING_LEGACY").is_some();
        for repetition in 0..4 {
            let started = Instant::now();
            let entries =
                crate::browser::list(Path::new(&folder), &CancelToken::default()).unwrap();
            let listed = started.elapsed();
            let started = Instant::now();
            let ordered =
                crate::browser::ordered(&entries, "", "", crate::browser::Sort::Name, false);
            println!(
                "folder rep={repetition} entries={} list_us={} model_us={}",
                ordered.len(),
                listed.as_micros(),
                started.elapsed().as_micros()
            );
            for name in ["photo.jpg", "photo.png"] {
                let renderer = Renderer::cpu(ResourceLimits::default());
                let path = Path::new(&folder).join(name);
                let cancel = CancelToken::default();
                let started = Instant::now();
                let (frame, dimensions, _) = if legacy {
                    // Retained only for the same-binary path comparison. This
                    // reproduces the replaced probe/import/mip thumbnail path.
                    let limits = ResourceLimits::new(40_000_000, 768_000_000, 128_000_000).unwrap();
                    probe(&mut std::fs::File::open(&path).unwrap(), &limits).unwrap();
                    let Opened::Editable(session) =
                        open_with_limits(&path, &cancel, limits).unwrap()
                    else {
                        panic!("editable")
                    };
                    let snapshot = session.snapshot();
                    let dimensions = [
                        snapshot.state.canvas().width,
                        snapshot.state.canvas().height,
                    ];
                    let mut identity = FrameIdentity::new(0, 0, &snapshot, None, 0);
                    while dimensions[0]
                        .max(dimensions[1])
                        .div_ceil(1 << identity.region.mip)
                        > 256
                    {
                        identity.region.mip += 1;
                    }
                    (
                        render(&renderer, &snapshot, &identity, &cancel).unwrap(),
                        dimensions,
                        String::new(),
                    )
                } else {
                    thumbnail(&renderer, &path, &cancel).unwrap()
                };
                let thumbnail_time = started.elapsed();
                drop(frame);
                // Isolate selected-image readiness from thumbnail cache warming.
                drop(renderer);
                let renderer = Renderer::cpu(ResourceLimits::default());
                let started = Instant::now();
                let Opened::Editable(session) = open(&path, &cancel).unwrap() else {
                    panic!("editable photograph");
                };
                let import_time = started.elapsed();
                let snapshot = session.snapshot();
                let mut identity = FrameIdentity::new(0, 0, &snapshot, None, 0);
                while dimensions[0]
                    .max(dimensions[1])
                    .div_ceil(1 << identity.region.mip)
                    > 1024
                {
                    identity.region.mip += 1;
                }
                let started = Instant::now();
                let current = render(&renderer, &snapshot, &identity, &cancel).unwrap();
                let first_render = started.elapsed();
                let started = Instant::now();
                let before = if legacy {
                    render(&renderer, &session.opening, &identity, &cancel).unwrap()
                } else {
                    current.duplicate().unwrap()
                };
                println!("image rep={repetition} name={name} dimensions={dimensions:?} thumbnail_us={} import_us={} first_render_us={} opening_render_us={}",
                    thumbnail_time.as_micros(), import_time.as_micros(),
                    first_render.as_micros(), started.elapsed().as_micros());
                drop((current, before));
                println!(
                    "resources rep={repetition} name={name} cpu_peak={} scratch_peak={} ui_peak={}",
                    renderer.resources().cpu.peak(),
                    renderer.resources().scratch.peak(),
                    renderer.resources().ui.peak()
                );
            }
        }
    }
    use super::*;
    /// Uses the production Worker configuration, without folder/thumbnail work.
    #[test]
    #[ignore = "requires VISUALYSIUM_LOADING_INPUTS; manual production-worker stage probe"]
    fn production_loading_stage_probe() {
        use std::time::{Duration, Instant};
        fn finished(worker: &mut Worker) -> Finished {
            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                if let Some(done) = worker.poll() {
                    return done;
                }
                assert!(Instant::now() < deadline, "production Worker timeout");
                thread::sleep(Duration::from_millis(1));
            }
        }
        let folder = std::env::var("VISUALYSIUM_LOADING_INPUTS").expect("probe folder");
        let mut worker = Worker::new();
        let mut documents = Vec::new();
        for repetition in 0..4 {
            for (index, name) in ["photo.jpg", "photo.png", "photo.tiff"].iter().enumerate() {
                let tab = (repetition * 3 + index + 1) as u64;
                let started = Instant::now();
                worker
                    .enqueue(Job {
                        tab,
                        ticket: 0,
                        cancel: CancelToken::default(),
                        task: Task::Open(Path::new(&folder).join(name)),
                    })
                    .unwrap();
                let Completion::Open(Ok(Opened::Editable(session))) =
                    finished(&mut worker).completion
                else {
                    panic!("editable photograph")
                };
                let opened = started.elapsed();
                assert!(!session.dirty());
                let current = session.snapshot();
                assert!(!documents.contains(&current.document), "fresh document");
                documents.push(current.document);
                let canvas = current.state.canvas();
                assert_eq!([canvas.width, canvas.height], [2048, 1365]);
                let mut identity = FrameIdentity::new(tab, 1, &current, None, 0);
                identity.region.mip = 1;
                worker
                    .enqueue(Job {
                        tab,
                        ticket: 1,
                        cancel: CancelToken::default(),
                        task: Task::Render {
                            identity: identity.clone(),
                            current,
                            opening: Some(session.opening.clone()),
                        },
                    })
                    .unwrap();
                let Completion::Render {
                    identity: published,
                    frames: Ok((current, Some(before))),
                } = finished(&mut worker).completion
                else {
                    panic!("matching render pair")
                };
                assert_eq!(published, identity);
                assert_eq!(current.as_ref(), before.as_ref());
                assert_eq!(current.as_ref().len(), 1024 * 683 * 4);
                // A baseline byte oracle is retained outside the product tree.
                // Candidate runs must match every output byte.
                if let Some(directory) = std::env::var_os("VISUALYSIUM_LOADING_ORACLES") {
                    let path = Path::new(&directory).join(format!("{name}.rgba"));
                    if path.exists() {
                        assert_eq!(current.as_ref(), std::fs::read(path).unwrap());
                    } else {
                        std::fs::write(path, current.as_ref()).unwrap();
                    }
                }
                let rss_status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
                println!(
                    "production_image rep={repetition} name={name} tab={tab} document={:?} open_us={} total_us={} rss={:?}",
                    identity.document,
                    opened.as_micros(),
                    started.elapsed().as_micros(),
                    rss_status
                        .lines()
                        .filter(|line| line.starts_with("VmRSS:") || line.starts_with("VmHWM:"))
                        .collect::<Vec<_>>()
                );
                worker.cancel_tab(tab);
                drop((session, current, before));
            }
        }
    }
    #[test]
    fn queued_export_keeps_capture_and_outcome_after_source_cancellation() {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../visualysium-formats/tests/data/common-raster/rgba16.png");
        let Opened::Editable(mut session) = open(&fixture, &CancelToken::default()).unwrap() else {
            panic!("editable source")
        };
        let capture = session.document.snapshot();
        session.add_operation(editor::default_operation(0)).unwrap();
        let project = session.document.capture_project().unwrap();
        let mut worker = Worker::new();
        let path =
            std::env::temp_dir().join(format!("vlys-worker-export-{}.png", std::process::id()));
        let cancel = CancelToken::default();
        worker
            .enqueue(Job {
                tab: u64::MAX - 3,
                ticket: 0,
                cancel,
                task: Task::Export {
                    capture: capture.clone(),
                    path: path.clone(),
                    policy: export::DestinationPolicy::Fail,
                    settings: export::ExportSettings {
                        format: export::ExportFormat::Png {
                            space: RgbSpace::Srgb,
                            depth: export::RasterDepth::Sixteen,
                            alpha: true,
                        },
                        metadata: metadata::MetadataPolicy::StripAll,
                        limits: ResourceLimits::default(),
                    },
                },
            })
            .unwrap();
        worker.cancel_tab(1);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let completion = loop {
            if let Some(done) = worker.poll() {
                break done.completion;
            }
            assert!(std::time::Instant::now() < deadline);
            thread::sleep(std::time::Duration::from_millis(2));
        };
        let Completion::Export(Ok(receipt)) = completion else {
            panic!("export failed")
        };
        assert_eq!(receipt.revision, capture.revision);
        assert_eq!(receipt.state, capture.state_id);
        assert!(receipt.matches_destination().unwrap());
        assert!(std::fs::read(&path).unwrap().starts_with(b"\x89PNG"));
        assert!(session.dirty());
        assert!(session.path().is_none());
        assert_eq!(
            project.project_hash(),
            session.document.capture_project().unwrap().project_hash()
        );
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn legacy_thumbnail_probe_uses_real_formats_pixels_and_cancellation() {
        let storage = Arc::new(MemoryBlobStore::default());
        let renderer = Renderer::new(
            RendererConfig {
                threads: 1,
                preference: BackendPreference::Cpu,
                ..Default::default()
            },
            storage,
            None,
        )
        .unwrap();
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../visualysium-formats/tests/data/common-raster");
        for (name, dimensions) in [
            ("baseline.jpg", [8, 8]),
            ("rgba16.png", [2, 1]),
            ("rgb16.tiff", [2, 1]),
        ] {
            let (frame, d, metadata) =
                thumbnail(&renderer, &root.join(name), &CancelToken::default()).unwrap();
            assert_eq!(d, dimensions);
            assert!(!frame.as_ref().is_empty());
            assert!(metadata.contains("sRGB"));
        }
        let renamed_raw =
            std::env::temp_dir().join(format!("vlys-t024-raw-{}.jpg", std::process::id()));
        std::fs::write(&renamed_raw, b"FUJIFILM raw admission test").unwrap();
        assert!(thumbnail(&renderer, &renamed_raw, &CancelToken::default())
            .unwrap_err()
            .contains("no bounded Browser"));
        std::fs::remove_file(renamed_raw).unwrap();
        let cancel = CancelToken::default();
        cancel.cancel();
        assert!(thumbnail(&renderer, &root.join("baseline.jpg"), &cancel).is_err());
    }
    #[test]
    fn common_photographs_open_editable_from_content_with_retained_default_warnings() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../visualysium-formats/tests/data/common-raster");
        for (fixture, name, dimensions) in [
            ("baseline.jpg", "PHOTO.JPG", (8, 8)),
            ("progressive.jpg", "renamed-photo.bin", (8, 8)),
            ("rgba16.png", "PHOTO.PNG", (2, 1)),
            ("rgb16.tiff", "PHOTO.TIFF", (2, 1)),
        ] {
            let directory =
                std::env::temp_dir().join(format!("vlys-t023-open-{}", std::process::id()));
            std::fs::create_dir_all(&directory).unwrap();
            let path = directory.join(name);
            std::fs::copy(root.join(fixture), &path).unwrap();
            let Opened::Editable(mut session) = open(&path, &CancelToken::default()).unwrap()
            else {
                panic!("common photograph must be an editable float document")
            };
            let snapshot = session.snapshot();
            let frame = snapshot
                .sources
                .assemble(
                    snapshot.state.source(),
                    &ResourceLimits::default(),
                    &CancelToken::default(),
                )
                .unwrap();
            assert_eq!((frame.width(), frame.height()), dimensions);
            assert!(session
                .warnings
                .iter()
                .any(|w| w.contains("explicitly defaulted to sRGB")));
            assert!(session.provenance.contains("explicit default sRGB"));
            assert!(!session.dirty(), "an untouched raster closes cleanly");
            assert!(session.saves.needs_save(&session.document).unwrap());
            session.add_operation(editor::default_operation(0)).unwrap();
            assert!(session.dirty());
            std::fs::remove_file(path).unwrap();
            std::fs::remove_dir(directory).unwrap();
        }
        let path = root.join("tagged16.png");
        let Opened::Editable(session) = open(&path, &CancelToken::default()).unwrap() else {
            panic!("tagged photograph must be editable")
        };
        assert!(session.warnings.is_empty());
        assert!(session.provenance.contains("embedded ICC"));
    }
    #[test]
    fn stale_identity_includes_every_display_domain() {
        let s = editor::blank(24, 24).unwrap();
        let snapshot = s.snapshot();
        let id = FrameIdentity::new(1, 1, &snapshot, None, 0);
        assert_ne!(id, FrameIdentity::new(2, 1, &snapshot, None, 0));
        assert_ne!(id, FrameIdentity::new(1, 2, &snapshot, None, 0));
        assert_ne!(id, FrameIdentity::new(1, 1, &snapshot, None, 1));
        assert_ne!(
            id,
            FrameIdentity::new(1, 1, &snapshot, Some(PreviewId::new()), 0)
        );
        let mut other_region = id.clone();
        other_region.region.mip = 1;
        assert_ne!(id, other_region);
        let mut other_roi = id.clone();
        other_roi.region.roi.width = 12;
        assert_ne!(id, other_roi);
    }
    #[test]
    fn queue_runs_real_new_render_and_native_save_reopen() {
        let mut worker = Worker::new();
        worker
            .enqueue(Job {
                tab: 7,
                ticket: 0,
                cancel: CancelToken::default(),
                task: Task::New(12, 8),
            })
            .unwrap();
        let wait = |worker: &mut Worker| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            loop {
                if let Some(r) = worker.poll() {
                    break r;
                }
                assert!(std::time::Instant::now() < deadline, "worker timeout");
                thread::sleep(std::time::Duration::from_millis(2));
            }
        };
        let result = wait(&mut worker);
        assert_eq!(result.tab, 7);
        let Completion::Open(Ok(Opened::Editable(mut session))) = result.completion else {
            panic!("new failed")
        };
        session.add_operation(editor::default_operation(0)).unwrap();
        let capture = session.document.capture_project().unwrap();
        let path = std::env::temp_dir().join(format!("vlys-t022-{}.vlys", std::process::id()));
        worker
            .enqueue(Job {
                tab: 7,
                ticket: 0,
                cancel: CancelToken::default(),
                task: Task::Save {
                    coordinator: std::mem::take(&mut session.saves),
                    capture,
                    path: path.clone(),
                    options: SaveOptions::default(),
                },
            })
            .unwrap();
        // An edit after capture must survive acknowledgement as dirty.
        session.add_operation(editor::default_operation(2)).unwrap();
        let Completion::Save {
            mut coordinator,
            result: Ok(receipt),
        } = wait(&mut worker).completion
        else {
            panic!("save failed")
        };
        assert!(coordinator
            .acknowledge(&mut session.document, &receipt)
            .unwrap());
        assert!(session.document.project_dirty().unwrap());
        let Opened::Editable(reopened) = open(&path, &CancelToken::default()).unwrap() else {
            panic!("not editable")
        };
        assert_eq!(reopened.operations().unwrap().len(), 1);
        assert!(!reopened.dirty());
        let snapshot = reopened.snapshot();
        worker
            .enqueue(Job {
                tab: 9,
                ticket: 0,
                cancel: CancelToken::default(),
                task: Task::Render {
                    identity: FrameIdentity::new(9, 1, &snapshot, None, 0),
                    current: snapshot,
                    opening: Some(reopened.opening.clone()),
                },
            })
            .unwrap();
        let Completion::Render {
            frames: Ok((frame, Some(before))),
            ..
        } = wait(&mut worker).completion
        else {
            panic!("render failed")
        };
        assert_eq!(frame.as_ref().len(), 12 * 8 * 4);
        assert_eq!(frame.as_ref(), before.as_ref());
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn unsupported_and_cancelled_open_are_real_errors() {
        let path = std::env::temp_dir().join(format!("vlys-t022-{}.png", std::process::id()));
        std::fs::write(&path, b"not an implemented photograph").unwrap();
        let Err(e) = open(&path, &CancelToken::default()) else {
            panic!("unsupported succeeded")
        };
        assert!(e.contains("Available imports: JPEG/JPG"));
        let cancel = CancelToken::default();
        cancel.cancel();
        assert!(open(&path, &cancel).is_err());
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn tiled_visible_regions_match_whole_frame_at_nonzero_origins_and_mips() {
        let limits = ResourceLimits::default();
        let cancel = CancelToken::default();
        let samples = (0..600 * 320)
            .flat_map(|i| [(i % 600) as f32 / 1200., (i / 600) as f32 / 640., 0.1, 0.75])
            .collect();
        let frame = LinearFrame::new(600, 320, samples, &limits).unwrap();
        let blobs = Arc::new(MemoryBlobStore::default());
        let source = stage_frame(
            &frame,
            None,
            "Developer ROI seam fixture".into(),
            blobs.as_ref(),
            &cancel,
        )
        .unwrap();
        let source_id = source.id();
        let sources = Arc::new(SourceStore::new(vec![source], blobs.clone()).unwrap());
        let state = DocumentState::from_source(source_id, &sources).unwrap();
        let document = Document::new(state, sources, HistoryLimits::default()).unwrap();
        let snapshot = document.snapshot();
        let renderer = Renderer::new(
            RendererConfig {
                threads: 1,
                preference: BackendPreference::Cpu,
                ..Default::default()
            },
            blobs,
            None,
        )
        .unwrap();
        for mip in [0, 1] {
            let mut whole_id = FrameIdentity::new(1, 1, &snapshot, None, 1);
            whole_id.region.mip = mip;
            let whole = render(&renderer, &snapshot, &whole_id, &cancel).unwrap();
            let mut crop_id = whole_id.clone();
            let origin = 256u32 << mip;
            crop_id.region.roi = RectI {
                x: i64::from(origin),
                y: 0,
                width: 600 - origin,
                height: 320,
            };
            let crop = render(&renderer, &snapshot, &crop_id, &cancel).unwrap();
            let d = 1u32 << mip;
            let w = 600u32.div_ceil(d) as usize;
            let x = (origin / d) as usize;
            let expected = whole
                .as_ref()
                .chunks_exact(w * 4)
                .flat_map(|row| row[x * 4..].iter().copied())
                .collect::<Vec<_>>();
            assert_eq!(crop.as_ref(), expected);
        }
    }
    #[test]
    fn failed_save_keeps_baseline_history_and_unsaved_session() {
        let mut session = editor::blank(12, 8).unwrap();
        session.add_operation(editor::default_operation(0)).unwrap();
        let before = session.document.snapshot();
        let history = session.document.capture_project().unwrap().history().len();
        let mut coordinator = SaveCoordinator::default();
        let path = std::env::temp_dir().join(format!(
            "vlys-t022-missing-{}/photo.vlys",
            std::process::id()
        ));
        let capture = session.document.capture_project().unwrap();
        let result = coordinator
            .request(&capture, &path, &SaveOptions::default())
            .map_err(|e| e.to_string())
            .and_then(|r| {
                r.execute(&CancelToken::default())
                    .map_err(|e| format!("{e:?}"))
            });
        assert!(result.is_err());
        assert!(coordinator.active_path().is_none());
        assert!(session.dirty());
        assert_eq!(session.document.revision(), before.revision);
        assert_eq!(session.document.snapshot().state_id, before.state_id);
        assert_eq!(
            session.document.capture_project().unwrap().history().len(),
            history
        );
    }
    #[test]
    fn native_reopen_exposes_retained_import_warnings() {
        let cancel = CancelToken::default();
        let limits = ResourceLimits::default();
        let blobs = Arc::new(MemoryBlobStore::default());
        let frame = LinearFrame::new(2, 2, [0.2, 0.3, 0.4, 1.].repeat(4), &limits).unwrap();
        let source = stage_frame(
            &frame,
            None,
            "Developer warning persistence fixture".into(),
            blobs.as_ref(),
            &cancel,
        )
        .unwrap();
        let mut provenance = source.typed_provenance().clone();
        provenance.warnings.push("Retained source warning".into());
        let source = source.with_provenance(provenance).unwrap();
        let id = source.id();
        let sources = Arc::new(SourceStore::new(vec![source], blobs).unwrap());
        let state = DocumentState::from_source(id, &sources).unwrap();
        let document = Document::new(state, sources, HistoryLimits::default()).unwrap();
        let path =
            std::env::temp_dir().join(format!("vlys-t022-warnings-{}.vlys", std::process::id()));
        save_native(
            &document.capture_project().unwrap(),
            &path,
            &SaveOptions::default(),
            &cancel,
        )
        .unwrap();
        let Opened::Editable(session) = open(&path, &cancel).unwrap() else {
            panic!("editable native project required")
        };
        assert!(session
            .warnings
            .iter()
            .any(|w| w == "Retained source warning"));
        assert_eq!(
            session
                .snapshot()
                .sources
                .record(id)
                .unwrap()
                .typed_provenance()
                .warnings,
            vec!["Retained source warning"]
        );
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn cancelled_queue_and_shutdown_retire_the_owned_worker() {
        let mut worker = Worker::new();
        let token = CancelToken::default();
        worker
            .enqueue(Job {
                tab: 2,
                ticket: 1,
                cancel: token.clone(),
                task: Task::New(12, 8),
            })
            .unwrap();
        worker.cancel_tab(2);
        assert!(token.check().is_err());
        worker.shutdown();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !worker.finished() {
            assert!(std::time::Instant::now() < deadline);
            thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    #[test]
    fn warm_fit_limits_admit_50mp_and_pool_caps_warm_lanes() {
        let resources = ViewPool::resources();
        let (_fg, warm) = ViewPool::decode_limits(&resources, 2, 2);
        assert_eq!(warm.len(), 2);
        // 50 MP RGBA16 buffer (8 bytes/pixel = 384 MiB) must be admitted by WarmFit.
        assert!(warm[0].image_bytes(8192, 6144, 4, 2).is_ok());
        let mut pool = ViewPool::new(CompletionWake::default());
        assert!((2..=4).contains(&pool.lanes.len()));
        pool.shutdown();
    }
}
