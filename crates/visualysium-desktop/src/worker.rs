#[path = "browser_worker.rs"]
pub(crate) mod browser_worker;
#[path = "thumbnail_worker.rs"]
pub(crate) mod thumbnail_worker;
#[path = "viewing.rs"]
pub(crate) mod viewing;
// Document lane preserves first-frame ordering independently of optional Browser work.
use crate::{
    canvas::DisplayFrame,
    editor::{self, Session},
};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{mpsc, Arc},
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

fn loading_stage(stage: &str, started: std::time::Instant) {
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
    },
}
pub struct PreparedExport {
    pub capture: DocumentSnapshot,
    pub path: PathBuf,
    pub settings: export::ExportSettings,
    pub expected: FileFingerprint,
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
    ViewOpen { path: PathBuf, edge: u32, use_warm_fit: bool },
    WarmFit { path: PathBuf, edge: u32 },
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
    send: Option<mpsc::SyncSender<Job>>,
    receive: mpsc::Receiver<Finished>,
    pending: VecDeque<Job>,
    active: Option<ActiveJob>,
    handle: Option<thread::JoinHandle<()>>,
}
struct ActiveJob {
    tab: TabId,
    cancel: CancelToken,
    warm_fit: Option<(PathBuf, u32)>,
}

impl Worker {
    pub fn new() -> Self {
        let (send, receive_job) = mpsc::sync_channel::<Job>(1);
        let (finish, receive) = mpsc::sync_channel(1);
        let handle = thread::Builder::new()
            .name("visualysium-workspace".into())
            .spawn(move || {
                let storage = Arc::new(MemoryBlobStore::default());
                let renderer = Renderer::new(
                    RendererConfig {
                        threads: 1,
                        export_jobs: 1,
                        decode_jobs: 1,
                        preference: BackendPreference::Cpu,
                        ..Default::default()
                    },
                    storage,
                    None,
                );
                let scratch = MemoryBlobStore::spill_in(&std::env::temp_dir(), 32 << 20, 2 << 30, ResourceLimits::default().resources().clone());
                let owned_directory = scratch.as_ref().ok().and_then(MemoryBlobStore::directory);
                let mut selection_summaries: VecDeque<(StateId,crate::selection::Coverage)>=VecDeque::new();
                let mut warm_fits = viewing::WarmFits::default();
                let mut decoded_photos = viewing::DecodedPhotos::default();
                let mut fit_renderer = viewing::FitRenderer::new();
                while let Ok(job) = receive_job.recv() {
                    let completion = match job.task {
                        Task::Selection { identity, snapshot, request, preview } => {
                            let result = (|| {
                                let renderer = renderer.as_ref().map_err(|e| e.to_string())?;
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
                        Task::ViewOpen { path, edge, use_warm_fit } => {
                            let started = std::time::Instant::now();
                            let result = warm_fits.open(&path, edge, use_warm_fit, &mut fit_renderer, &job.cancel).and_then(|image| {
                                if let Some(mut image) = image {
                                    job.cancel.check().map_err(|error| error.to_string())?;
                                    if use_warm_fit {
                                        decoded_photos.retain_folder(&path);
                                    }
                                    if let Some(pixels) = image.decoded.take() {
                                        decoded_photos.remember(&image.source, pixels);
                                    }
                                    Ok(Opened::Viewing(Box::new(image)))
                                } else {
                                    open(&path, &job.cancel)
                                }
                            });
                            loading_stage("viewer_open", started);
                            Completion::Open(result)
                        }
                        Task::WarmFit { path, edge } => {
                            let started = std::time::Instant::now();
                            warm_fits.warm(&path, edge, &job.cancel);
                            if job.cancel.check().is_err() {
                                loading_stage("viewer_warm_fit_cancelled", started);
                            }
                            Completion::WarmFit
                        }
                        Task::ViewDetail { source, region, opening } => {
                            let started = std::time::Instant::now();
                            let cached = decoded_photos.get(&source);
                            if cached.is_some() {
                                loading_stage("viewer_decoded_cache_hit", started);
                            }
                            let result = viewing::detail(&source, region, cached, &job.cancel).map(|mut detail| {
                                if let Some(pixels) = detail.decoded.take() {
                                    decoded_photos.remember(&source, pixels);
                                }
                                detail.frame
                            });
                            loading_stage(
                                if opening { "comparison_open_detail" } else { "viewer_detail" },
                                started,
                            );
                            Completion::ViewDetail { region, result }
                        }
                        Task::PrepareViewing(source) => {
                            decoded_photos.remove(&source.path);
                            Completion::PrepareViewing(prepare_viewing(&source, &job.cancel))
                        }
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
                            let frames =
                                renderer
                                    .as_ref()
                                    .map_err(|e| e.to_string())
                                    .and_then(|renderer| {
                                        render_pair(renderer, &current, opening.as_ref(), &identity, &job.cancel)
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
                            Completion::Export(match &renderer {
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
            send: Some(send),
            receive,
            pending: VecDeque::new(),
            active: None,
            handle: Some(handle),
        }
    }
    pub fn enqueue(&mut self, job: Job) -> Result<(), String> {
        self.try_enqueue(job).map_err(|(_, error)| error)
    }
    /// A rejected side-effect job returns its coordinator to the GTK owner.
    pub fn try_enqueue(&mut self, job: Job) -> Result<(), (Box<Job>, String)> {
        if !matches!(job.task, Task::WarmFit { .. }) {
            let keep = match &job.task {
                Task::ViewOpen {
                    path,
                    edge,
                    use_warm_fit: true,
                } => Some((path.as_path(), *edge)),
                _ => None,
            };
            self.preempt_warm_fit(keep);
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
        if matches!(job.task, Task::ViewDetail { .. }) {
            self.pending.retain(|old| {
                let remove = old.tab == job.tab && matches!(old.task, Task::ViewDetail { .. });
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
        if matches!(job.task, Task::ViewDetail { opening: true, .. }) {
            // Finish this pane while the opening decode is still in hand.
            self.pending.push_front(job);
        } else {
            self.pending.push_back(job);
        }
        self.dispatch();
        Ok(())
    }
    fn dispatch(&mut self) {
        if self.send.is_none() {
            return;
        }
        if self.active.is_none() {
            if let Some(job) = self.pending.pop_front() {
                let warm_fit = match &job.task {
                    Task::WarmFit { path, edge } => Some((path.clone(), *edge)),
                    _ => None,
                };
                let active = ActiveJob {
                    tab: job.tab,
                    cancel: job.cancel.clone(),
                    warm_fit,
                };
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
        result
    }
    pub(crate) fn warm_fit(&mut self, paths: Vec<PathBuf>, edge: u32) -> bool {
        if paths.is_empty() || self.active.is_some() || !self.pending.is_empty() {
            return false;
        }
        self.pending.extend(paths.into_iter().map(|path| Job {
            tab: 0,
            ticket: 0,
            cancel: CancelToken::default(),
            task: Task::WarmFit { path, edge },
        }));
        self.dispatch();
        true
    }
    pub(crate) fn cancel_warm_fit(&mut self) {
        self.preempt_warm_fit(None);
    }
    fn preempt_warm_fit(&mut self, keep: Option<(&Path, u32)>) {
        self.pending.retain(|job| !matches!(job.task, Task::WarmFit { .. }));
        if let Some(active) = &self.active {
            if active
                .warm_fit
                .as_ref()
                .is_some_and(|(path, edge)| Some((path.as_path(), *edge)) != keep)
            {
                active.cancel.cancel();
            }
        }
    }
    pub fn cancel_tab(&mut self, tab: TabId) {
        for j in self.pending.iter().filter(|j| j.tab == tab) {
            j.cancel.cancel();
        }
        self.pending.retain(|j| j.tab != tab);
        if let Some(active) = &self.active {
            if active.tab == tab {
                active.cancel.cancel();
            }
        }
    }
    pub fn shutdown(&mut self) {
        for j in &self.pending {
            j.cancel.cancel();
        }
        self.pending.clear();
        if let Some(active) = &self.active {
            active.cancel.cancel();
        }
        self.send.take();
        let (_, empty) = mpsc::sync_channel(1);
        drop(std::mem::replace(&mut self.receive, empty));
    }
    pub fn finished(&self) -> bool {
        self.handle.as_ref().is_none_or(|h| h.is_finished())
    }
}
impl Default for Worker {
    fn default() -> Self {
        Self::new()
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        for j in &self.pending {
            j.cancel.cancel();
        }
        if let Some(active) = &self.active {
            active.cancel.cancel();
        }
        self.send.take();
        // Dropping the completion receiver first releases a worker waiting to
        // publish. The worker exits and drops its renderer after cancellation.
        let (_, empty) = mpsc::sync_channel(1);
        let old = std::mem::replace(&mut self.receive, empty);
        drop(old);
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
                Ok(Opened::Editable(Box::new(Session::new(
                    project.document,
                    saves,
                    options,
                    warnings,
                    "Native project · authoritative float sources and history".into(),
                ))))
            }
            Err(FormatError::Unsupported(reason)) => {
                let preview =
                    load_native_preview(path, &LoadOptions::default(), &blobs.resources(), cancel)
                        .map_err(|e| format!("{reason}; convenience preview: {e}"))?;
                let dimensions = [preview.width, preview.height];
                let frame = preview_frame(preview.png.as_ref())?;
                Ok(Opened::ReadOnly {frame,dimensions,reason:format!("Read-only convenience preview · {reason}. Editable document semantics are unavailable; saving and editing are disabled.")})
            }
            Err(e) => Err(e.to_string()),
        }
    } else {
        let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
        open_raster(file, cancel, limits).map(Opened::Editable)
    }
}

fn prepare_viewing(
    source: &viewing::ViewSource,
    cancel: &CancelToken,
) -> Result<Box<Session>, String> {
    let file = source.open()?;
    let session = open_raster(file.try_clone().map_err(|e| e.to_string())?, cancel, ResourceLimits::default())?;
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
pub(super) fn thumbnail_with_resources(
    path: &Path,
    cancel: &CancelToken,
    resources: limits::Resources,
) -> Result<(DisplayFrame, [u32; 2], String), String> {
    cancel.check().map_err(|e| e.to_string())?;
    crate::browser::thumbnail_route(path)?;
    // Native projects use their existing convenience preview; do not load the
    // authoritative project just to decorate a Browser tile.
    if path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("vlys"))
    {
        let preview = load_native_preview(path, &LoadOptions::default(), &resources, cancel)
            .map_err(|e| format!("Native thumbnail unavailable: {e}"))?;
        let dimensions = [preview.width, preview.height];
        use gtk::gdk_pixbuf::{prelude::*, PixbufLoader};
        let _permit = resources
            .decode
            .acquire_cancel(cancel)
            .map_err(|e| e.to_string())?;
        let _scratch = resources
            .scratch
            .reserve(9 << 20)
            .map_err(|e| e.to_string())?;
        let _pixels = resources
            .cpu
            .reserve(512 * 512 * 4)
            .map_err(|e| e.to_string())?;
        let loader = PixbufLoader::new();
        loader.connect_size_prepared(|loader, w, h| {
            let factor = (256. / f64::from(w.max(h).max(1))).min(1.);
            loader.set_size(
                (f64::from(w) * factor).max(1.) as i32,
                (f64::from(h) * factor).max(1.) as i32,
            );
        });
        loader
            .write(preview.png.as_ref())
            .map_err(|e| e.to_string())?;
        loader.close().map_err(|e| e.to_string())?;
        let pixbuf = loader.pixbuf().ok_or("No native preview pixels")?;
        cancel.check().map_err(|e| e.to_string())?;
        return Ok((
            pixbuf_frame_with_resources(&pixbuf, &resources, true)?,
            dimensions,
            "Native convenience preview · metadata unknown".into(),
        ));
    }
    let limits = ResourceLimits::new(40_000_000, 768_000_000, 128_000_000)
        .map_err(|e| e.to_string())?
        .with_resources(resources.clone());
    let preview = preview(
        &mut std::fs::File::open(path).map_err(|e| e.to_string())?,
        &ProfilePolicy::ExplicitDefaultSRgb,
        &limits,
        256,
        cancel,
    )
    .map_err(|e| format!("Thumbnail unavailable: {e}"))?;
    cancel.check().map_err(|e| e.to_string())?;
    Ok((
        DisplayFrame::from_tile_with_resources(&preview.frame, &resources)?,
        preview.original_dimensions,
        format!(
            "{:?} · {}\n{}",
            preview.provenance.format,
            preview.provenance.detail,
            preview.warnings.join("\n")
        ),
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
    DisplayFrame::reserved(w as u32, h as u32, w * 4, rgba, reservation)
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
    let started = std::time::Instant::now();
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
    let stride = w as usize * 4;
    let size = stride * h as usize;
    if size > crate::canvas::MAX_DISPLAY_BYTES {
        return Err("display frame budget exceeded".into());
    }
    let reservation = limits::Resources::default()
        .ui
        .reserve(size)
        .map_err(|e| e.to_string())?;
    let mut bytes = vec![0; size];
    let origin = [roi.x as u32 / d, roi.y as u32 / d];
    for (coord, tile) in output.pixels.tiles {
        let tile_x = coord.x * TILE_SIDE;
        let tile_y = coord.y * TILE_SIDE;
        let start_x = tile_x.max(origin[0]);
        let end_x = (tile_x + tile.width()).min(origin[0] + w);
        for y in tile_y.max(origin[1])..(tile_y + tile.height()).min(origin[1] + h) {
            cancel.check().map_err(|e| e.to_string())?;
            let row = (y - origin[1]) as usize * stride;
            for x in start_x..end_x {
                let at = row + (x - origin[0]) as usize * 4;
                bytes[at..at + 4].copy_from_slice(&crate::canvas::display_pixel(
                    tile.sample(x - tile_x, y - tile_y),
                ));
            }
        }
    }
    cancel.check().map_err(|e| e.to_string())?;
    let display = DisplayFrame::reserved(w, h, stride, bytes, reservation);
    loading_stage("display_conversion_from_tiles", started);
    display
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
                render(renderer, opening, identity, cancel)
            }
        })
        .transpose()?;
    Ok((frame, before))
}
#[cfg(test)]
mod tests {
    fn controlled_worker() -> (Worker, mpsc::Receiver<Job>, mpsc::SyncSender<Finished>) {
        let (send, jobs) = mpsc::sync_channel(1);
        let (finish, receive) = mpsc::sync_channel(1);
        (
            Worker {
                send: Some(send),
                receive,
                pending: VecDeque::new(),
                active: None,
                handle: None,
            },
            jobs,
            finish,
        )
    }

    #[test]
    fn foreground_open_keeps_only_an_exact_active_fit_warmup() {
        for (path, edge, use_warm_fit, reused) in [
            ("next.tiff", 1440, true, true),
            ("next.tiff", 2560, true, false),
            ("next.tiff", 1440, false, false),
            ("previous.png", 1440, true, false),
        ] {
            let (mut worker, jobs, done) = controlled_worker();
            assert!(worker.warm_fit(vec!["next.tiff".into(), "previous.png".into()], 1440));
            let warming = jobs.try_recv().unwrap();
            assert!(
                matches!(warming.task, Task::WarmFit { path, .. } if path == Path::new("next.tiff"))
            );
            worker
                .enqueue(Job {
                    tab: 7,
                    ticket: 0,
                    cancel: CancelToken::default(),
                    task: Task::ViewOpen {
                        path: path.into(),
                        edge,
                        use_warm_fit,
                    },
                })
                .unwrap();
            assert_eq!(warming.cancel.check().is_ok(), reused);
            assert_eq!(worker.pending.len(), 1);

            done.send(Finished {
                tab: 0,
                ticket: 0,
                completion: Completion::WarmFit,
            })
            .unwrap();
            assert!(worker.poll().is_some());
            assert!(worker.poll().is_none());
            assert_eq!(jobs.try_recv().unwrap().tab, 7);
        }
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
                println!("production_image rep={repetition} name={name} tab={tab} document={:?} open_us={} total_us={} rss={:?}",
                    identity.document, opened.as_micros(), started.elapsed().as_micros(),
                    std::fs::read_to_string("/proc/self/status").unwrap().lines()
                        .filter(|line| line.starts_with("VmRSS:") || line.starts_with("VmHWM:"))
                        .collect::<Vec<_>>());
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
    fn browser_thumbnails_use_real_formats_pixels_and_cancel_without_raw_decode() {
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
        assert!(thumbnail(
            &renderer,
            Path::new("must-not-decode.NEF"),
            &CancelToken::default()
        )
        .unwrap_err()
        .contains("no bounded"));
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
}
