use crate::{
    canvas::{display_pixel, rgba_to_bgra_in_place, DisplayFrame, MAX_DISPLAY_BYTES},
    view::RenderRegion,
};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::{
    collections::VecDeque,
    fs::{File, Metadata},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Instant,
};
use visualysium_core::{limits, CancelToken, CoreError, LimitKind, LinearFrame, ResourceLimits};
use visualysium_formats::{
    decode_for_viewing, decode_jpeg_detail_bgra8, decode_jpeg_fit_bgra8, decode_webp_fit_bgra8,
    FormatError, ViewingRaster,
};

pub(super) const VIEW_UI_BYTES: usize = 320 << 20;

#[derive(Debug)]
pub(crate) enum ViewError {
    BufferBytes,
    Other(String),
}

impl From<CoreError> for ViewError {
    fn from(error: CoreError) -> Self {
        match error {
            CoreError::ResourceLimit(LimitKind::BufferBytes) => Self::BufferBytes,
            error => Self::Other(error.to_string()),
        }
    }
}

impl From<FormatError> for ViewError {
    fn from(error: FormatError) -> Self {
        match error {
            FormatError::Core(error) => error.into(),
            error => Self::Other(error.to_string()),
        }
    }
}

impl From<String> for ViewError {
    fn from(message: String) -> Self {
        Self::Other(message)
    }
}

impl From<&str> for ViewError {
    fn from(message: &str) -> Self {
        Self::Other(message.into())
    }
}

const MAX_RETAINED_ENTRIES: usize = 16;
const MAX_RETAINED_BYTES: usize = 192 * 1024 * 1024;
const MIN_GPU_PIXELS: u64 = 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FileStamp {
    identity: [u64; 3],
    times: [i64; 4],
}

impl FileStamp {
    pub(crate) fn same_file(self, other: Self) -> bool {
        self.identity[..2] != [0, 0] && self.identity[..2] == other.identity[..2]
    }

    pub(crate) fn read(path: &Path) -> Option<Self> {
        let metadata = std::fs::metadata(path).ok()?;
        metadata.is_file().then(|| Self::from(metadata))
    }

    pub(crate) fn size_and_modified(self) -> (u64, Option<std::time::SystemTime>) {
        use std::time::{Duration, UNIX_EPOCH};
        let (seconds, nanos) = (self.times[0], self.times[1] as u64);
        let modified = if seconds >= 0 {
            UNIX_EPOCH.checked_add(Duration::from_secs(seconds as u64))
        } else {
            UNIX_EPOCH.checked_sub(Duration::from_secs(seconds.unsigned_abs()))
        }
        .and_then(|time| time.checked_add(Duration::from_nanos(nanos)));
        (self.identity[2], modified)
    }

    pub(crate) fn thumbnail_key(self, path: &Path) -> Vec<u8> {
        let mut key = path.as_os_str().as_encoded_bytes().to_vec();
        key.push(0);
        for value in self.identity {
            key.extend_from_slice(&value.to_le_bytes());
        }
        for value in self.times {
            key.extend_from_slice(&value.to_le_bytes());
        }
        key
    }

    pub(crate) fn validate(self, path: &Path, file: &File) -> Result<(), String> {
        let opened = Self::from(file.metadata().map_err(|e| e.to_string())?);
        if opened != self || Self::read(path) != Some(self) {
            return Err(
                "The photo changed on disk. Reopen the file to view its latest contents.".into(),
            );
        }
        Ok(())
    }
}

impl From<Metadata> for FileStamp {
    fn from(meta: Metadata) -> Self {
        #[cfg(unix)]
        {
            Self {
                identity: [meta.dev(), meta.ino(), meta.len()],
                times: [
                    meta.mtime(),
                    meta.mtime_nsec(),
                    meta.ctime(),
                    meta.ctime_nsec(),
                ],
            }
        }
        #[cfg(not(unix))]
        {
            let (secs, nanos) = meta
                .modified()
                .ok()
                .map(|time| match time.duration_since(std::time::UNIX_EPOCH) {
                    Ok(d) => (d.as_secs() as i64, d.subsec_nanos() as i64),
                    Err(e) => {
                        let d = e.duration();
                        if d.subsec_nanos() == 0 {
                            (-(d.as_secs() as i64), 0)
                        } else {
                            (
                                -(d.as_secs() as i64) - 1,
                                (1_000_000_000 - d.subsec_nanos()) as i64,
                            )
                        }
                    }
                })
                .unwrap_or((0, 0));
            Self {
                identity: [0, 0, meta.len()],
                times: [secs, nanos, 0, 0],
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewSource {
    pub path: PathBuf,
    pub dimensions: [u32; 2],
    pub(crate) stamp: FileStamp,
    pub(crate) camera_preview: bool,
}

impl ViewSource {
    pub fn open(&self) -> Result<File, String> {
        let file = File::open(&self.path).map_err(|e| e.to_string())?;
        self.validate(&file)?;
        Ok(file)
    }

    pub fn validate(&self, file: &File) -> Result<(), String> {
        self.stamp.validate(&self.path, file)
    }
}

pub struct ViewedPhoto {
    pub source: ViewSource,
    pub fit: DisplayFrame,
    pub decoded: Option<Arc<ViewingRaster>>,
    pub initial_detail: Option<(RenderRegion, DisplayFrame)>,
}

pub(crate) struct FitRenderer {
    try_gpu: bool,
    gpu: Option<visualysium_gpu::FitPacker>,
}

impl FitRenderer {
    #[cfg(test)]
    pub(crate) fn new() -> Self {
        Self {
            try_gpu: std::env::var_os("VISUALYSIUM_WGPU_VIEW").is_some_and(|value| value == "1"),
            gpu: None,
        }
    }

    fn ready(&mut self, dimensions: [u32; 2], edge: u32) -> bool {
        if !self.try_gpu && self.gpu.is_none() {
            return false;
        }
        let [width, height] = dimensions.map(u64::from);
        let longest = width.max(height);
        let edge = u64::from(edge).min(longest);
        if edge * (width.min(height) * edge / longest).max(1) < MIN_GPU_PIXELS {
            return false;
        }
        if std::mem::take(&mut self.try_gpu) {
            let started = Instant::now();
            match visualysium_gpu::FitPacker::new() {
                Ok(gpu) => {
                    if std::env::var_os("VISUALYSIUM_OPEN_PROBE").is_some() {
                        eprintln!("open_probe viewer_gpu_adapter={}", gpu.adapter_name());
                    }
                    self.gpu = Some(gpu);
                }
                Err(error) => report_gpu_fallback(&error),
            }
            super::loading_stage("viewer_gpu_init", started);
        }
        self.gpu.is_some()
    }

    fn pack(&mut self, frame: &LinearFrame, cancel: &CancelToken) -> Option<DisplayFrame> {
        if ((frame.pixels().len() / 4) as u64) < MIN_GPU_PIXELS || cancel.check().is_err() {
            return None;
        }
        let gpu = self.gpu.as_ref()?;
        let result = gpu
            .pack(frame, &limits::Resources::default(), cancel)
            .and_then(|packed| {
                if std::env::var_os("VISUALYSIUM_OPEN_PROBE").is_some() {
                    for (stage, elapsed) in [
                        ("viewer_gpu_upload", packed.upload),
                        ("viewer_gpu_compute_copy", packed.compute_and_copy),
                        ("viewer_gpu_readback", packed.readback),
                    ] {
                        eprintln!("open_probe stage={stage} us={}", elapsed.as_micros());
                    }
                }
                DisplayFrame::reserved_premultiplied(
                    frame.width(),
                    frame.height(),
                    frame.width() as usize * 4,
                    packed.bgra,
                    packed.reservation,
                )
            });
        match result {
            Ok(display) => Some(display),
            Err(error) => {
                if cancel.check().is_ok() {
                    report_gpu_fallback(&error);
                    self.gpu = None;
                }
                None
            }
        }
    }
}

fn report_gpu_fallback(error: &str) {
    if std::env::var_os("VISUALYSIUM_OPEN_PROBE").is_some() {
        eprintln!("open_probe viewer_gpu_fallback={error}");
    }
}

#[derive(Default)]
pub(crate) struct WarmFits(VecDeque<(u32, ViewedPhoto)>);

impl WarmFits {
    const CACHE_BYTES: usize = 192 << 20;
    const CACHE_ENTRIES: usize = 24;

    pub(crate) fn pooled_open(
        cache: &Mutex<Self>,
        path: &Path,
        edge: u32,
        remember: bool,
        limits: &ResourceLimits,
        cancel: &CancelToken,
    ) -> Result<Result<ViewedPhoto, FileStamp>, ViewError> {
        cancel.check()?;
        let started = Instant::now();
        let stamp = FileStamp::read(path);
        let needed = (edge as usize)
            .saturating_mul(edge as usize)
            .saturating_mul(4)
            .min(MAX_DISPLAY_BYTES);
        let ui = &limits.resources().ui;
        let cached = {
            let mut cache = cache.lock().expect("Fit cache");
            let cached = cache.take_stamp(path, edge, stamp);
            if cached.is_none() {
                cache.evict_for_ui_headroom(needed, Some(ui));
            }
            cached
        };
        if let Some(photo) = cached {
            photo.source.open()?;
            cancel.check()?;
            cache.lock().expect("Fit cache").remember(
                edge,
                photo.source.clone(),
                photo.fit.clone(),
            );
            super::loading_stage("viewer_warm_fit_hit", started);
            return Ok(Ok(photo));
        }
        let mut result = open_with_limits(path, edge, limits, None, cancel);
        if matches!(result, Err(ViewError::BufferBytes))
            && VIEW_UI_BYTES.saturating_sub(ui.used()) < needed
        {
            let evicted = {
                let mut cache = cache.lock().expect("Fit cache");
                let evicted = !cache.0.is_empty();
                cache.0.clear();
                evicted
            };
            if evicted {
                result = open_with_limits(path, edge, limits, None, cancel);
            }
        }
        let result = result?;
        if let Ok(photo) = &result {
            if remember {
                let mut cache = cache.lock().expect("Fit cache");
                cancel.check()?;
                cache.remember(edge, photo.source.clone(), photo.fit.clone());
            }
        }
        Ok(result)
    }

    #[cfg(test)]
    pub(crate) fn open(
        &mut self,
        path: &Path,
        edge: u32,
        viewer_open: bool,
        renderer: &mut FitRenderer,
        cancel: &CancelToken,
    ) -> Result<Option<ViewedPhoto>, ViewError> {
        cancel.check()?;
        let started = Instant::now();
        if let Some(cached) = self.take_current(path, edge) {
            cancel.check()?;
            if viewer_open {
                self.0
                    .retain(|(_, photo)| photo.source.path.parent() == path.parent());
            }
            self.remember(edge, cached.source.clone(), cached.fit.clone());
            super::loading_stage("viewer_warm_fit_hit", started);
            return Ok(Some(cached));
        }
        let photo = open_with_limits(
            path,
            edge,
            &ResourceLimits::default(),
            Some(renderer),
            cancel,
        )?
        .ok();
        if let Some(photo) = photo.as_ref().filter(|_| viewer_open) {
            cancel.check()?;
            self.0
                .retain(|(_, cached)| cached.source.path.parent() == path.parent());
            self.remember(edge, photo.source.clone(), photo.fit.clone());
        }
        Ok(photo)
    }

    fn total_bytes(&self) -> usize {
        self.0
            .iter()
            .map(|(_, photo)| photo.fit.as_ref().len())
            .sum()
    }

    fn evict_for_ui_headroom(&mut self, bytes: usize, ui: Option<&limits::ResourcePool>) {
        while !self.0.is_empty()
            && (self.total_bytes() + bytes > Self::CACHE_BYTES
                || ui.is_some_and(|ui| VIEW_UI_BYTES.saturating_sub(ui.used()) < bytes))
        {
            self.0.pop_front();
        }
    }

    fn remember(&mut self, edge: u32, source: ViewSource, fit: DisplayFrame) {
        let bytes = fit.as_ref().len();
        if bytes > Self::CACHE_BYTES {
            return;
        }
        self.0.retain(|(cached_edge, photo)| {
            *cached_edge != edge || photo.source.path != source.path
        });
        self.evict_for_ui_headroom(bytes, None);
        if self.0.len() >= Self::CACHE_ENTRIES {
            self.0.pop_front();
        }
        self.0.push_back((
            edge,
            ViewedPhoto {
                source,
                fit,
                decoded: None,
                initial_detail: None,
            },
        ));
    }

    fn take_stamp(
        &mut self,
        path: &Path,
        edge: u32,
        stamp: Option<FileStamp>,
    ) -> Option<ViewedPhoto> {
        let index = self
            .0
            .iter()
            .position(|(cached_edge, photo)| *cached_edge == edge && photo.source.path == path)?;
        let (_, photo) = self.0.remove(index)?;
        (Some(photo.source.stamp) == stamp).then_some(photo)
    }

    #[cfg(test)]
    fn take_current(&mut self, path: &Path, edge: u32) -> Option<ViewedPhoto> {
        self.take_stamp(path, edge, FileStamp::read(path))
    }

    pub(crate) fn clear(&mut self) -> bool {
        let had = !self.0.is_empty();
        self.0.clear();
        had
    }

    #[cfg(test)]
    fn warm(&mut self, path: &Path, edge: u32, cancel: &CancelToken) {
        if let Ok(Some(photo)) = open(path, edge, cancel) {
            self.remember(edge, photo.source, photo.fit);
        }
    }
}

struct CachedDetail {
    path: PathBuf,
    stamp: FileStamp,
    region: RenderRegion,
    frame: DisplayFrame,
}

#[derive(Default)]
pub(crate) struct DetailCache(VecDeque<CachedDetail>);

impl DetailCache {
    const CACHE_BYTES: usize = 64 << 20;
    const CACHE_ENTRIES: usize = 16;

    pub(crate) fn get(
        &mut self,
        source: &ViewSource,
        region: RenderRegion,
    ) -> Option<DisplayFrame> {
        let index = self.0.iter().position(|entry| {
            entry.path == source.path && entry.stamp == source.stamp && entry.region == region
        })?;
        let entry = self.0.remove(index)?;
        let frame = entry.frame.clone();
        self.0.push_back(entry);
        Some(frame)
    }

    pub(crate) fn remember(
        &mut self,
        source: &ViewSource,
        region: RenderRegion,
        frame: DisplayFrame,
        ui: &limits::ResourcePool,
    ) {
        let bytes = frame.as_ref().len();
        if bytes > Self::CACHE_BYTES {
            return;
        }
        self.0
            .retain(|entry| entry.path != source.path || entry.region != region);
        while !self.0.is_empty()
            && (self.total_bytes() + bytes > Self::CACHE_BYTES
                || VIEW_UI_BYTES.saturating_sub(ui.used()) < bytes)
        {
            self.0.pop_front();
        }
        if self.0.len() >= Self::CACHE_ENTRIES {
            self.0.pop_front();
        }
        self.0.push_back(CachedDetail {
            path: source.path.clone(),
            stamp: source.stamp,
            region,
            frame,
        });
    }

    pub(crate) fn retain_folder(&mut self, path: &Path) {
        self.0.retain(|entry| entry.path.parent() == path.parent());
    }

    pub(crate) fn clear(&mut self) -> bool {
        let had = !self.0.is_empty();
        self.0.clear();
        had
    }

    fn total_bytes(&self) -> usize {
        self.0.iter().map(|entry| entry.frame.as_ref().len()).sum()
    }
}

#[derive(Default)]
pub(crate) struct DecodedPhotos(VecDeque<(ViewSource, Arc<ViewingRaster>)>);

impl DecodedPhotos {
    pub(crate) fn get(&mut self, source: &ViewSource) -> Option<Arc<ViewingRaster>> {
        let index = self.0.iter().position(|(cached, _)| cached == source)?;
        let entry = self.0.remove(index)?;
        let pixels = entry.1.clone();
        self.0.push_back(entry);
        Some(pixels)
    }

    pub(crate) fn remember(&mut self, source: &ViewSource, pixels: Arc<ViewingRaster>) {
        let bytes = pixels.retained_bytes();
        if bytes > MAX_RETAINED_BYTES {
            return;
        }
        self.remove(&source.path);
        while self.0.len() >= MAX_RETAINED_ENTRIES
            || self
                .0
                .iter()
                .map(|(_, pixels)| pixels.retained_bytes())
                .sum::<usize>()
                + bytes
                > MAX_RETAINED_BYTES
        {
            self.0.pop_front();
        }
        self.0.push_back((source.clone(), pixels));
    }

    pub(crate) fn remove(&mut self, path: &Path) {
        self.0.retain(|(source, _)| source.path != path);
    }

    pub(crate) fn retain_folder(&mut self, path: &Path) {
        self.0
            .retain(|(source, _)| source.path.parent() == path.parent());
    }
}

pub(crate) fn supports(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            [
                "jpg", "jpeg", "jpe", "jfif", "png", "tif", "tiff", "webp", "bmp", "gif", "jxl",
                "svg", "nef", "raf",
            ]
            .iter()
            .any(|supported| ext.eq_ignore_ascii_case(supported))
        })
}

#[cfg(test)]
fn open(path: &Path, edge: u32, cancel: &CancelToken) -> Result<Option<ViewedPhoto>, ViewError> {
    open_with_limits(path, edge, &ResourceLimits::default(), None, cancel).map(Result::ok)
}

fn open_with_limits(
    path: &Path,
    edge: u32,
    limits: &ResourceLimits,
    renderer: Option<&mut FitRenderer>,
    cancel: &CancelToken,
) -> Result<Result<ViewedPhoto, FileStamp>, ViewError> {
    cancel.check()?;
    let mut file = File::open(path).map_err(|e| e.to_string())?;
    let stamp = FileStamp::from(file.metadata().map_err(|e| e.to_string())?);
    let started = Instant::now();
    let native = decode_webp_fit_bgra8(&mut file, edge, limits, cancel)?;
    let native = if native.is_none()
        && renderer
            .as_ref()
            .is_none_or(|r| !r.try_gpu && r.gpu.is_none())
    {
        decode_jpeg_fit_bgra8(&mut file, edge, limits, cancel)?
    } else {
        native
    };
    if let Some((packed, dimensions)) = native {
        let source = ViewSource {
            path: path.to_owned(),
            dimensions,
            stamp,
            camera_preview: false,
        };
        let [width, height] = packed.dimensions;
        let display = DisplayFrame::reserved_premultiplied(
            width,
            height,
            width as usize * 4,
            packed.bgra,
            packed.reservation,
        )?;
        cancel.check()?;
        source.validate(&file)?;
        super::loading_stage("viewer_native_fit_bgra8", started);
        return Ok(Ok(ViewedPhoto {
            source,
            fit: display,
            decoded: None,
            initial_detail: None,
        }));
    }
    let started = Instant::now();
    let Some(decoded) = decode_for_viewing(&mut file, Some(edge), limits, cancel)? else {
        cancel.check()?;
        stamp.validate(path, &file)?;
        return Ok(Err(stamp));
    };
    super::loading_stage("viewer_decode", started);
    let source = ViewSource {
        path: path.to_owned(),
        dimensions: decoded.dimensions,
        stamp,
        camera_preview: decoded.preview_detail().is_some(),
    };
    let display = fit_display(&decoded, edge, limits, renderer, cancel)?;
    cancel.check()?;
    source.validate(&file)?;
    let decoded = keep(decoded);
    Ok(Ok(ViewedPhoto {
        source,
        fit: display,
        decoded,
        initial_detail: None,
    }))
}

fn fit_display(
    decoded: &ViewingRaster,
    edge: u32,
    limits: &ResourceLimits,
    renderer: Option<&mut FitRenderer>,
    cancel: &CancelToken,
) -> Result<DisplayFrame, ViewError> {
    cancel.check()?;
    let renderer =
        renderer.and_then(|renderer| renderer.ready(decoded.dimensions, edge).then_some(renderer));
    cancel.check()?;
    if renderer.is_none() {
        let started = Instant::now();
        if let Some(mut packed) = decoded.fit_srgb8(edge, limits, cancel)? {
            rgba_to_bgra_in_place(&mut packed.rgba);
            cancel.check()?;
            let [width, height] = packed.dimensions;
            let display = DisplayFrame::reserved_premultiplied(
                width,
                height,
                width as usize * 4,
                packed.rgba,
                packed.reservation,
            )?;
            super::loading_stage("viewer_srgb8_fit", started);
            return Ok(display);
        }
    }
    let started = Instant::now();
    let fit = decoded.fit(edge, limits, cancel)?;
    super::loading_stage("viewer_reduce_fit", started);
    let started = Instant::now();
    let display = match renderer.and_then(|renderer| renderer.pack(&fit, cancel)) {
        Some(display) => display,
        None => display_region(
            &fit,
            RenderRegion::full([fit.width(), fit.height()]),
            limits,
            cancel,
        )?,
    };
    super::loading_stage("viewer_pack_fit", started);
    Ok(display)
}

pub struct Detail {
    pub frame: DisplayFrame,
    pub decoded: Option<Arc<ViewingRaster>>,
}

pub(crate) fn detail(
    source: &ViewSource,
    region: RenderRegion,
    cached: Option<Arc<ViewingRaster>>,
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<Detail, ViewError> {
    if source.camera_preview {
        return Err("Sensor-resolution detail is unavailable in the camera JPEG preview.".into());
    }
    let mut file = source.open()?;
    if let Some(frame) = cached {
        let rendered = encode_detail(&frame, region, limits, cancel)?;
        source.validate(&file)?;
        return Ok(Detail {
            frame: rendered,
            decoded: Some(frame),
        });
    }
    let started = Instant::now();
    if let Some(packed) = decode_jpeg_detail_bgra8(
        &mut file,
        source.dimensions,
        region.roi,
        region.mip,
        limits,
        cancel,
    )? {
        let [width, height] = packed.dimensions;
        let frame = DisplayFrame::reserved_premultiplied(
            width,
            height,
            width as usize * 4,
            packed.bgra,
            packed.reservation,
        )?;
        cancel.check()?;
        source.validate(&file)?;
        super::loading_stage("viewer_jpeg_roi_detail", started);
        return Ok(Detail {
            frame,
            decoded: None,
        });
    }
    let decoded = decode_for_viewing(&mut file, None, limits, cancel)?
        .filter(|image| image.dimensions == source.dimensions)
        .ok_or("The photo no longer matches the displayed source.")?;
    let frame = encode_detail(&decoded, region, limits, cancel)?;
    source.validate(&file)?;
    Ok(Detail {
        frame,
        decoded: keep(decoded),
    })
}

fn keep(frame: ViewingRaster) -> Option<Arc<ViewingRaster>> {
    (frame.is_full_resolution() && frame.retained_bytes() <= MAX_RETAINED_BYTES)
        .then(|| Arc::new(frame))
}

fn encode_detail(
    source: &ViewingRaster,
    region: RenderRegion,
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<DisplayFrame, ViewError> {
    if region.mip == 0 && source.supports_srgb8_detail() {
        let roi = region.roi;
        let stride = roi.width as usize * 4;
        let size = stride
            .checked_mul(roi.height as usize)
            .filter(|n| *n <= MAX_DISPLAY_BYTES)
            .ok_or("Display frame budget exceeded.")?;
        let reservation = limits.resources().ui.reserve(size)?;
        let mut bytes = vec![0; size];
        source.copy_srgb8_detail(roi, &mut bytes, limits, cancel)?;
        rgba_to_bgra_in_place(&mut bytes);
        cancel.check()?;
        return Ok(DisplayFrame::reserved_premultiplied(
            roi.width,
            roi.height,
            stride,
            bytes,
            reservation,
        )?);
    }
    let frame = source.region(region.roi, limits, cancel)?;
    let mut local = RenderRegion::full([frame.width(), frame.height()]);
    local.mip = region.mip;
    display_region(&frame, local, limits, cancel)
}

fn display_region(
    source: &LinearFrame,
    region: RenderRegion,
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<DisplayFrame, ViewError> {
    let roi = region.roi;
    let x0 = u32::try_from(roi.x).map_err(|_| "Invalid view region")?;
    let y0 = u32::try_from(roi.y).map_err(|_| "Invalid view region")?;
    let x1 = x0.checked_add(roi.width).filter(|x| *x <= source.width());
    let y1 = y0.checked_add(roi.height).filter(|y| *y <= source.height());
    let (Some(x1), Some(y1)) = (x1, y1) else {
        return Err("View region exceeds image bounds.".into());
    };
    let step = 1u32 << region.mip;
    let width = roi.width.div_ceil(step);
    let height = roi.height.div_ceil(step);
    let stride = width as usize * 4;
    let size = stride
        .checked_mul(height as usize)
        .filter(|n| *n <= MAX_DISPLAY_BYTES)
        .ok_or("Display frame budget exceeded.")?;
    let reservation = limits.resources().ui.reserve(size)?;
    let mut bytes = Vec::with_capacity(size);
    if step == 1 {
        let source_stride = source.width() as usize * 4;
        for y in y0..y1 {
            cancel.check()?;
            let start = y as usize * source_stride + x0 as usize * 4;
            for pixel in source.pixels()[start..start + stride].chunks_exact(4) {
                bytes.extend(display_pixel(pixel));
            }
        }
        return Ok(DisplayFrame::reserved_premultiplied(
            width,
            height,
            stride,
            bytes,
            reservation,
        )?);
    }
    let pixel = |x: u32, y: u32| {
        let at = (y as usize * source.width() as usize + x as usize) * 4;
        &source.pixels()[at..at + 4]
    };
    for y in (y0..y1).step_by(step as usize) {
        cancel.check()?;
        for x in (x0..x1).step_by(step as usize) {
            let end_x = (x + step).min(x1);
            let end_y = (y + step).min(y1);
            let mut sum = [0.0; 4];
            for sy in y..end_y {
                if sy % 16 == 0 {
                    cancel.check()?;
                }
                for sx in x..end_x {
                    let p = pixel(sx, sy);
                    for channel in 0..3 {
                        sum[channel] += p[channel] * p[3];
                    }
                    sum[3] += p[3];
                }
            }
            if sum[3] > 0.0 {
                for channel in 0..3 {
                    sum[channel] /= sum[3];
                }
            }
            sum[3] /= ((end_x - x) * (end_y - y)) as f32;
            bytes.extend(display_pixel(&sum));
        }
    }
    Ok(DisplayFrame::reserved_premultiplied(
        width,
        height,
        stride,
        bytes,
        reservation,
    )?)
}

#[cfg(test)]
mod tests {
    #[test]
    fn twelve_large_viewer_fits_open_within_the_cache_budget() {
        use gtk::gdk_pixbuf::{Colorspace, Pixbuf};

        const EDGE: u32 = 2560;
        let root = std::env::temp_dir().join(format!("vlys-fit-cache-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let original = root.join("original.png");
        let pixels = Pixbuf::new(Colorspace::Rgb, false, 8, EDGE as i32, EDGE as i32).unwrap();
        pixels.fill(0x305080ff);
        pixels.savev(&original, "png", &[]).unwrap();
        drop(pixels);

        let resources = limits::Resources::new(768 << 20, 640 << 20, 1, VIEW_UI_BYTES).unwrap();
        let resource_limits = ResourceLimits::default().with_resources(resources.clone());
        let cache = Mutex::new(WarmFits::default());
        let cancel = CancelToken::default();
        for index in 0..12 {
            let path = root.join(format!("{index}.png"));
            std::fs::copy(&original, &path).unwrap();
            let photo = WarmFits::pooled_open(&cache, &path, EDGE, true, &resource_limits, &cancel)
                .unwrap_or_else(|error| panic!("Fit {index} failed: {error:?}"))
                .unwrap();
            assert_eq!(photo.source.path, path);
            assert_eq!(photo.fit.as_ref().len(), 25 << 20);
            assert!(cache.lock().unwrap().total_bytes() <= WarmFits::CACHE_BYTES);
        }
        assert_eq!(cache.lock().unwrap().total_bytes(), 175 << 20);

        // A live display allocation can leave less headroom than the cache cap.
        let _display = resources.ui.reserve(140 << 20).unwrap();
        let path = root.join("under-pressure.png");
        std::fs::copy(&original, &path).unwrap();
        WarmFits::pooled_open(&cache, &path, EDGE, true, &resource_limits, &cancel)
            .unwrap()
            .unwrap();
        assert!(cache.lock().unwrap().total_bytes() <= WarmFits::CACHE_BYTES);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pooled_raw_fit_reuses_preview_and_edit_develops_authoritative_pixels() {
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/raw/nikon-d70s-bayer.nef");
        let cache = Mutex::new(WarmFits::default());
        let limits = ResourceLimits::default();
        let cancel = CancelToken::default();
        let photo = WarmFits::pooled_open(&cache, &path, 1440, true, &limits, &cancel)
            .unwrap()
            .unwrap();
        assert!(photo.source.camera_preview);
        let reused = WarmFits::pooled_open(&cache, &path, 1440, true, &limits, &cancel)
            .unwrap()
            .unwrap();
        assert_eq!(reused.source, photo.source);
        assert_eq!(reused.fit.as_ref().as_ptr(), photo.fit.as_ref().as_ptr());
        assert!(detail(
            &photo.source,
            RenderRegion::full(photo.source.dimensions),
            None,
            &limits,
            &cancel
        )
        .is_err());
        let session = super::super::prepare_viewing(&photo.source, &cancel).unwrap();
        let shape = session.snapshot();
        let canvas = shape.state.canvas();
        assert_eq!([canvas.width, canvas.height], photo.source.dimensions);
    }

    use super::*;

    #[test]
    fn profiled_and_high_depth_viewing_matches_editable_import_and_warm_fit() {
        use super::super::{render, FrameIdentity, Opened};
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../visualysium-formats/tests/data/common-raster");
        let cancel = CancelToken::default();
        let renderer = visualysium_core::render::Renderer::cpu(ResourceLimits::default());
        let mut packer = FitRenderer {
            try_gpu: false,
            gpu: None,
        };
        let mut warm = WarmFits::default();
        for (fixture, dimensions, has_alpha) in [
            ("tagged.jpg", [8, 8], false),
            ("tagged16.png", [2, 1], true),
            ("tagged16.tiff", [2, 1], true),
            ("private-oriented.png", [1, 2], true),
            ("oriented.tiff", [1, 2], true),
            ("pattern-oriented.jpg", [3, 2], false),
        ] {
            let path = fixtures.join(fixture);
            let Opened::Editable(session) = super::super::open(&path, &cancel).unwrap() else {
                panic!("editable {fixture}");
            };
            let snapshot = session.snapshot();
            let identity = FrameIdentity::new(1, 1, &snapshot, None, 0);
            let reference = render(&renderer, &snapshot, &identity, &cancel).unwrap();
            let cold = warm
                .open(&path, 1440, true, &mut packer, &cancel)
                .unwrap()
                .unwrap();
            assert_eq!(cold.source.dimensions, dimensions, "{fixture}");
            assert_eq!(cold.fit.as_ref(), reference.as_ref(), "cold {fixture}");
            match fixture {
                "tagged16.png" | "tagged16.tiff" => {
                    assert_eq!(cold.fit.as_ref(), [109, 81, 60, 128, 255, 13, 0, 255]);
                }
                "private-oriented.png" | "oriented.tiff" => {
                    assert_eq!(cold.fit.as_ref(), [89, 46, 24, 128, 255, 1, 0, 255]);
                }
                _ => {}
            }
            assert_eq!(
                cold.fit.as_ref().chunks_exact(4).any(|p| p[3] < 255),
                has_alpha,
                "{fixture}"
            );
            let hot = warm
                .open(&path, 1440, true, &mut packer, &cancel)
                .unwrap()
                .unwrap();
            assert!(
                hot.decoded.is_none(),
                "warm Fit should not decode {fixture}"
            );
            assert_eq!(
                hot.fit.as_ref().as_ptr(),
                cold.fit.as_ref().as_ptr(),
                "{fixture}"
            );
            let region = RenderRegion::full(dimensions);
            let fresh = detail(
                &cold.source,
                region,
                None,
                &ResourceLimits::default(),
                &cancel,
            )
            .unwrap();
            let cached = detail(
                &cold.source,
                region,
                cold.decoded,
                &ResourceLimits::default(),
                &cancel,
            )
            .unwrap();
            assert_eq!(fresh.frame.as_ref(), reference.as_ref(), "detail {fixture}");
            assert_eq!(
                cached.frame.as_ref(),
                reference.as_ref(),
                "cached {fixture}"
            );
        }
    }

    #[test]
    fn direct_srgb8_fit_matches_colour_pipeline() {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../visualysium-formats/tests/data/common-raster");
        let limits = ResourceLimits::default();
        let cancel = CancelToken::default();
        for (fixture, direct) in [
            ("baseline.jpg", true),
            ("srgb.png", true),
            ("grayalpha8.png", true),
            ("rgb8.tiff", true),
            ("rgba8.tiff", true),
            ("orientation6.png", true),
            ("rgba16.png", true),
            ("associated16.tiff", false),
            ("tagged.jpg", true),
        ] {
            let mut file = File::open(fixtures.join(fixture)).unwrap();
            let source = decode_for_viewing(&mut file, None, &limits, &cancel)
                .unwrap()
                .unwrap();
            for edge in [1, source.dimensions[0].max(source.dimensions[1])] {
                let packed = source.fit_srgb8(edge, &limits, &cancel).unwrap();
                assert_eq!(packed.is_some(), direct, "{fixture}");
                let reference = source.fit(edge, &limits, &cancel).unwrap();
                let dimensions = [reference.width(), reference.height()];
                let reference = display_region(
                    &reference,
                    RenderRegion::full(dimensions),
                    &ResourceLimits::default(),
                    &cancel,
                )
                .unwrap();
                if let Some(packed) = packed {
                    assert_eq!(packed.dimensions, dimensions, "{fixture}");
                    assert_eq!(packed.rgba.len(), reference.as_ref().len(), "{fixture}");
                }
                let actual = fit_display(&source, edge, &limits, None, &cancel).unwrap();
                assert_eq!(actual.as_ref().len(), reference.as_ref().len(), "{fixture}");
                for (a, b) in actual
                    .as_ref()
                    .chunks_exact(4)
                    .zip(reference.as_ref().chunks_exact(4))
                {
                    assert_eq!(a[3], b[3], "{fixture}");
                    for c in 0..3 {
                        assert!(a[c].abs_diff(b[c]) <= u8::from(direct), "{fixture}");
                    }
                }
            }
        }
    }

    #[test]
    fn srgb8_detail_matches_colour_pipeline() {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../visualysium-formats/tests/data/common-raster");
        let limits = ResourceLimits::default();
        let cancel = CancelToken::default();
        for (fixture, direct) in [
            ("baseline.jpg", true),
            ("srgb.png", true),
            ("orientation6.png", true),
            ("grayalpha8.png", true),
            ("rgb8.tiff", true),
            ("rgba8.tiff", true),
            ("rgba16.png", false),
            ("associated16.tiff", false),
            ("tagged16.png", false),
            ("tagged.jpg", false),
        ] {
            let mut file = File::open(fixtures.join(fixture)).unwrap();
            let source = decode_for_viewing(&mut file, None, &limits, &cancel)
                .unwrap()
                .unwrap();
            assert_eq!(source.supports_srgb8_detail(), direct, "{fixture}");
            let region = RenderRegion::full(source.dimensions);
            let expected = source.region(region.roi, &limits, &cancel).unwrap();
            assert_eq!(
                encode_detail(&source, region, &ResourceLimits::default(), &cancel)
                    .unwrap()
                    .as_ref(),
                display_region(&expected, region, &ResourceLimits::default(), &cancel)
                    .unwrap()
                    .as_ref(),
                "{fixture}"
            );
        }
    }

    #[test]
    fn replaced_file_is_refused_during_edit_preparation() {
        let dir = std::env::temp_dir().join(format!(
            "visualysium-view-source-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("photo.jpg");
        let replacement = dir.join("new.jpg");
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../visualysium-formats/tests/data/common-raster/baseline.jpg");
        std::fs::copy(&fixture, &path).unwrap();
        let viewed = open(&path, 1440, &CancelToken::default()).unwrap().unwrap();
        assert!(viewed.decoded.is_none());
        let source = viewed.source;
        assert!(source.open().is_ok());
        let mut warm_fits = WarmFits::default();
        let cancel = CancelToken::default();
        warm_fits.warm(&path, 1440, &cancel);
        let mut renderer = FitRenderer {
            try_gpu: false,
            gpu: None,
        };
        let cached = warm_fits
            .open(&path, 1440, false, &mut renderer, &cancel)
            .unwrap()
            .unwrap();
        assert_eq!(cached.source, source);
        assert!(cached.decoded.is_none());
        warm_fits.warm(&path, 1440, &cancel);
        std::fs::copy(&fixture, &replacement).unwrap();
        std::fs::rename(&replacement, &path).unwrap();
        assert!(warm_fits.take_current(&path, 1440).is_none());
        warm_fits.warm(&path, 1440, &cancel);
        let unrelated =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/images/ramp16.tiff");
        assert!(warm_fits
            .open(&unrelated, 1440, false, &mut renderer, &cancel)
            .unwrap()
            .is_some());
        assert!(warm_fits.take_current(&path, 1440).is_some());
        let result = source.open().unwrap_err();
        let zoom = detail(
            &source,
            RenderRegion::full(source.dimensions),
            viewed.decoded,
            &ResourceLimits::default(),
            &cancel,
        );
        assert!(matches!(zoom, Err(ViewError::Other(error)) if error.contains("changed on disk")));
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
        assert!(result.contains("changed on disk"));
    }

    #[test]
    fn recent_fit_frames_survive_more_than_two_separate_switches() {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../visualysium-formats/tests/data/common-raster/baseline.jpg");
        let cancel = CancelToken::default();
        let photo = open(&fixture, 1440, &cancel).unwrap().unwrap();
        let mut cache = WarmFits::default();
        for index in 0..(WarmFits::CACHE_ENTRIES + 1) {
            let mut source = photo.source.clone();
            source.path = fixture.with_file_name(format!("photo-{index}.jpg"));
            cache.remember(1440, source, photo.fit.clone());
        }
        assert_eq!(cache.0.len(), WarmFits::CACHE_ENTRIES);
        assert!(cache
            .0
            .front()
            .unwrap()
            .1
            .source
            .path
            .ends_with("photo-1.jpg"));
        assert!(cache
            .0
            .back()
            .unwrap()
            .1
            .source
            .path
            .ends_with(format!("photo-{}.jpg", WarmFits::CACHE_ENTRIES)));
    }

    #[test]
    fn decoded_cache_uses_file_identity_and_drops_other_folders() {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../visualysium-formats/tests/data/common-raster/srgb.png");
        let cancel = CancelToken::default();
        let photo = open(&fixture, 1440, &cancel).unwrap().unwrap();
        let pixels = photo.decoded.unwrap();
        let mut cache = DecodedPhotos::default();
        cache.remember(&photo.source, pixels.clone());
        assert!(Arc::ptr_eq(&cache.get(&photo.source).unwrap(), &pixels));
        let mut replaced = photo.source.clone();
        replaced.stamp.times[1] += 1;
        assert!(cache.get(&replaced).is_none());
        cache.remember(&replaced, pixels.clone());
        assert!(cache.get(&photo.source).is_none());
        let mut different_folder = replaced.clone();
        different_folder.path = fixture.parent().unwrap().join("other/photo.png");
        cache.remember(&different_folder, pixels);
        cache.retain_folder(&different_folder.path);
        assert!(cache.get(&replaced).is_none());
        assert!(cache.get(&different_folder).is_some());
    }

    #[test]
    fn detail_cache_hits_evicts_and_invalidates_by_stamp_and_folder() {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../visualysium-formats/tests/data/common-raster/baseline.jpg");
        let cancel = CancelToken::default();
        let photo = open(&fixture, 1440, &cancel).unwrap().unwrap();
        let region = RenderRegion {
            roi: visualysium_core::RectI {
                x: 0,
                y: 0,
                width: photo.source.dimensions[0],
                height: photo.source.dimensions[1],
            },
            mip: 0,
        };
        let limits = limits::ResourcePool::new(VIEW_UI_BYTES).unwrap();
        let mut cache = DetailCache::default();
        assert!(cache.get(&photo.source, region).is_none());
        cache.remember(&photo.source, region, photo.fit.clone(), &limits);
        assert_eq!(
            cache.get(&photo.source, region).unwrap().as_ref(),
            photo.fit.as_ref()
        );
        // Changed file stamp invalidates the cached detail entry.
        let mut replaced = photo.source.clone();
        replaced.stamp.times[1] += 1;
        assert!(cache.get(&replaced, region).is_none());
        // Folder retention drops entries outside the active folder.
        let other = fixture.parent().unwrap().join("other/photo.jpg");
        cache.retain_folder(&other);
        assert!(cache.get(&photo.source, region).is_none());
    }
}
