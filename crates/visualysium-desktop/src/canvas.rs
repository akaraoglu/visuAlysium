//! P0c cached texture seam. Workers own samples; only the GTK context owns textures.
use gtk::{gdk, glib, graphene, prelude::*, subclass::prelude::*};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};
use visualysium_core::*;

pub(crate) const MAX_DISPLAY_BYTES: usize = 64 * 1024 * 1024;

/// Immutable owned SDR bytes, encoded first then premultiplied; no checker pixels.
#[derive(Clone, Debug)]
pub struct DisplayFrame {
    width: u32,
    height: u32,
    stride: usize,
    bytes: glib::Bytes,
}

struct DisplayBytes {
    _reservation: visualysium_core::limits::Reservation,
    bytes: Vec<u8>,
}

impl AsRef<[u8]> for DisplayBytes {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

impl DisplayFrame {
    pub(crate) fn rgba_rows(&self) -> impl Iterator<Item = &[u8]> {
        self.bytes
            .chunks_exact(self.stride)
            .map(|row| &row[..self.width as usize * 4])
    }
    pub(crate) fn duplicate(&self) -> Result<Self, String> {
        let reservation = limits::Resources::default()
            .ui
            .reserve(self.bytes.len())
            .map_err(|e| e.to_string())?;
        Ok(Self {
            width: self.width,
            height: self.height,
            stride: self.stride,
            bytes: glib::Bytes::from_owned(DisplayBytes {
                _reservation: reservation,
                bytes: self.bytes.to_vec(),
            }),
        })
    }
    pub fn new(width: u32, height: u32, stride: usize, bytes: Vec<u8>) -> Result<Self, String> {
        let reservation = limits::Resources::default()
            .ui
            .reserve(bytes.len())
            .map_err(|e| e.to_string())?;
        Self::reserved(width, height, stride, bytes, reservation)
    }
    pub(crate) fn reserved(
        width: u32,
        height: u32,
        stride: usize,
        bytes: Vec<u8>,
        reservation: limits::Reservation,
    ) -> Result<Self, String> {
        let row = (width as usize).checked_mul(4).ok_or("row overflow")?;
        let size = stride.checked_mul(height as usize).ok_or("size overflow")?;
        if width == 0
            || height == 0
            || width > i32::MAX as u32
            || height > i32::MAX as u32
            || stride < row
            || size != bytes.len()
            || size > MAX_DISPLAY_BYTES
        {
            return Err("invalid or over-budget display frame".into());
        }
        for line in bytes.chunks_exact(stride) {
            if line[row..].iter().any(|v| *v != 0)
                || line[..row]
                    .chunks_exact(4)
                    .any(|p| p[..3].iter().any(|v| *v > p[3]))
            {
                return Err("nonzero padding or invalid premultiplication".into());
            }
        }
        Ok(Self {
            width,
            height,
            stride,
            bytes: glib::Bytes::from_owned(DisplayBytes {
                _reservation: reservation,
                bytes,
            }),
        })
    }
    pub fn from_tile(tile: &LinearFrame) -> Result<Self, String> {
        Self::tile_frame(tile, &limits::Resources::default(), false)
    }
    pub(crate) fn from_tile_with_resources(
        tile: &LinearFrame,
        resources: &limits::Resources,
    ) -> Result<Self, String> {
        Self::tile_frame(tile, resources, true)
    }
    fn tile_frame(
        tile: &LinearFrame,
        resources: &limits::Resources,
        thumbnail: bool,
    ) -> Result<Self, String> {
        if tile.pixels().len() > MAX_DISPLAY_BYTES {
            return Err("display frame budget exceeded".into());
        }
        let reservation = resources
            .ui
            .reserve(if thumbnail {
                (256 * 256 * 4).max(tile.pixels().len())
            } else {
                tile.pixels().len()
            })
            .map_err(|e| e.to_string())?;
        let mut bytes = Vec::with_capacity(tile.pixels().len());
        for p in tile.pixels().chunks_exact(4) {
            bytes.extend(display_pixel(p));
        }
        Self::reserved(
            tile.width(),
            tile.height(),
            tile.width() as usize * 4,
            bytes,
            reservation,
        )
    }
    pub(crate) fn dimensions(&self) -> [u32; 2] {
        [self.width, self.height]
    }
    pub(crate) fn pixel_rgb(&self, x: u32, y: u32) -> Option<[u8; 3]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let offset = (y as usize)
            .checked_mul(self.stride)?
            .checked_add((x as usize).checked_mul(4)?)?;
        let pixel = self.bytes.get(offset..offset + 4)?;
        let alpha = u32::from(pixel[3]);
        if alpha == 0 {
            return Some([0, 0, 0]);
        }
        if alpha == 255 {
            return Some([pixel[0], pixel[1], pixel[2]]);
        }
        Some([0, 1, 2].map(|c| ((u32::from(pixel[c]) * 255 + alpha / 2) / alpha).min(255) as u8))
    }
    pub fn texture(self) -> gdk::MemoryTexture {
        assert!(
            gtk::is_initialized_main_thread(),
            "texture creation belongs to GTK main thread"
        );
        let (width, height, stride) = (self.width as i32, self.height as i32, self.stride);
        gdk::MemoryTexture::new(
            width,
            height,
            gdk::MemoryFormat::R8g8b8a8Premultiplied,
            &self.bytes,
            stride,
        )
    }
}
pub(crate) fn display_pixel(p: &[f32]) -> [u8; 4] {
    display_srgb8(
        from_working([p[0], p[1], p[2]], RgbSpace::LinearRec709),
        p[3],
    )
}
impl AsRef<[u8]> for DisplayFrame {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}
/// Physical source pixels map to logical GTK units exactly once at actual zoom.
pub fn actual_logical_extent(width: u32, height: u32, scale: i32) -> Result<(f32, f32), String> {
    if scale <= 0 || width == 0 || height == 0 {
        return Err("invalid extent or scale".into());
    }
    Ok((width as f32 / scale as f32, height as f32 / scale as f32))
}
struct InspectionOverlay {
    texture: gdk::Texture,
    dimensions: [u32; 2],
    view: crate::view::View,
    region: Option<crate::view::RenderRegion>,
    opacity: f64,
}
mod imp {
    use super::*;
    #[derive(Default)]
    pub struct Canvas {
        pub selection: RefCell<Option<(gdk::Texture, crate::view::RenderRegion)>>,
        pub texture: RefCell<Option<gdk::Texture>>,
        pub before: RefCell<Option<gdk::Texture>>,
        pub fit_fallback: RefCell<Option<gdk::Texture>>,
        pub view: Cell<crate::view::View>,
        pub dimensions: Cell<Option<[u32; 2]>>,
        pub regions: Cell<[Option<crate::view::RenderRegion>; 2]>,
        pub comparison: Cell<u8>,
        pub wipe: Cell<f64>,
        pub wipe_horizontal: Cell<bool>,
        pub stamp: Cell<u64>,
        pub smoothing: Cell<bool>,
        pub(super) overlay: RefCell<Option<InspectionOverlay>>,
        pub(super) jobs: Rc<Jobs>,
    }
    #[glib::object_subclass]
    impl ObjectSubclass for Canvas {
        const NAME: &'static str = "VisualysiumFeasibilityCanvas";
        type Type = super::Canvas;
        type ParentType = gtk::Widget;
    }
    impl ObjectImpl for Canvas {}
    impl WidgetImpl for Canvas {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let obj = self.obj();
            let width = obj.width().max(0) as f32;
            let height = obj.height().max(0) as f32;
            // Dimensions can arrive before the first rendered frame. Keep that
            // waiting surface calm; checkerboarding belongs behind loaded pixels.
            if self.texture.borrow().is_none() {
                snapshot.append_color(
                    &gdk::RGBA::new(0.094, 0.102, 0.114, 1.),
                    &graphene::Rect::new(0., 0., width, height),
                );
                return;
            }
            if let Some(dimensions) = self.dimensions.get() {
                snapshot.push_clip(&graphene::Rect::new(0., 0., width, height));
                snapshot.append_color(
                    &gdk::RGBA::new(0.094, 0.102, 0.114, 1.),
                    &graphene::Rect::new(0., 0., width, height),
                );
                let rect = self.view.get().rect(
                    dimensions,
                    [f64::from(width), f64::from(height)],
                    obj.scale_factor(),
                );
                let bounds = graphene::Rect::new(
                    rect[0] as f32,
                    rect[1] as f32,
                    rect[2] as f32,
                    rect[3] as f32,
                );
                snapshot.push_clip(&bounds);
                for y in (0..height as i32).step_by(16) {
                    for x in (0..width as i32).step_by(16) {
                        let v = if (x / 16 + y / 16) % 2 == 0 {
                            0.22
                        } else {
                            0.30
                        };
                        snapshot.append_color(
                            &gdk::RGBA::new(v, v, v, 1.),
                            &graphene::Rect::new(x as f32, y as f32, 16., 16.),
                        );
                    }
                }
                let regions = self.regions.get();
                let texture_bounds = |region: Option<crate::view::RenderRegion>,
                                      texture: &gdk::Texture| {
                    let Some(region) = region else {
                        return bounds;
                    };
                    let roi = region.roi;
                    let factor = rect[2] / f64::from(dimensions[0]);
                    let step = f64::from(1u32 << region.mip);
                    graphene::Rect::new(
                        (rect[0] + roi.x as f64 * factor) as f32,
                        (rect[1] + roi.y as f64 * factor) as f32,
                        (f64::from(texture.width()) * step * factor) as f32,
                        (f64::from(texture.height()) * step * factor) as f32,
                    )
                };
                let comparing = self.comparison.get() != 0 && self.before.borrow().is_some();
                let edge = if self.comparison.get() == 1 {
                    if self.wipe_horizontal.get() {
                        height
                    } else {
                        width
                    }
                } else {
                    (if self.wipe_horizontal.get() {
                        height
                    } else {
                        width
                    }) * self.wipe.get() as f32
                };
                if let Some(texture) = self.texture.borrow().as_ref() {
                    // Clip current away from the reference side: transparent
                    // before pixels must reveal checker, never current pixels.
                    if comparing {
                        snapshot.push_clip(&if self.wipe_horizontal.get() {
                            graphene::Rect::new(0., edge, width, height - edge)
                        } else {
                            graphene::Rect::new(edge, 0., width - edge, height)
                        });
                    }
                    let filter = if self.smoothing.get() {
                        gtk::gsk::ScalingFilter::Linear
                    } else {
                        gtk::gsk::ScalingFilter::Nearest
                    };
                    let detail = texture_bounds(regions[0], texture);
                    if let Some(fit) = self
                        .fit_fallback
                        .borrow()
                        .as_ref()
                        .filter(|_| regions[0].is_some())
                    {
                        let bounds_right = bounds.x() + bounds.width();
                        let bounds_bottom = bounds.y() + bounds.height();
                        let x = detail.x().clamp(bounds.x(), bounds_right);
                        let y = detail.y().clamp(bounds.y(), bounds_bottom);
                        let right = (detail.x() + detail.width()).clamp(x, bounds_right);
                        let bottom = (detail.y() + detail.height()).clamp(y, bounds_bottom);
                        for clip in [
                            graphene::Rect::new(
                                bounds.x(),
                                bounds.y(),
                                bounds.width(),
                                y - bounds.y(),
                            ),
                            graphene::Rect::new(
                                bounds.x(),
                                bottom,
                                bounds.width(),
                                bounds_bottom - bottom,
                            ),
                            graphene::Rect::new(bounds.x(), y, x - bounds.x(), bottom - y),
                            graphene::Rect::new(right, y, bounds_right - right, bottom - y),
                        ] {
                            if clip.width() > 0.0 && clip.height() > 0.0 {
                                snapshot.push_clip(&clip);
                                snapshot.append_scaled_texture(fit, filter, &bounds);
                                snapshot.pop();
                            }
                        }
                    }
                    snapshot.append_scaled_texture(texture, filter, &detail);
                    if comparing {
                        snapshot.pop();
                    }
                }
                if comparing {
                    if let Some(before) = self.before.borrow().as_ref() {
                        snapshot.push_clip(&if self.wipe_horizontal.get() {
                            graphene::Rect::new(0., 0., width, edge)
                        } else {
                            graphene::Rect::new(0., 0., edge, height)
                        });
                        snapshot.append_scaled_texture(
                            before,
                            if self.smoothing.get() {
                                gtk::gsk::ScalingFilter::Linear
                            } else {
                                gtk::gsk::ScalingFilter::Nearest
                            },
                            &texture_bounds(regions[1], before),
                        );
                        snapshot.pop();
                    }
                }
                if let Some((texture, region)) = self.selection.borrow().as_ref() {
                    snapshot.append_texture(texture, &texture_bounds(Some(*region), texture));
                }
                snapshot.pop();
                // Comparator overlay owns its geometry; Editor reference modes
                // above retain their exact shared-coordinate contract.
                if let Some(overlay) = self.overlay.borrow().as_ref() {
                    let r = overlay.view.rect(
                        overlay.dimensions,
                        [f64::from(width), f64::from(height)],
                        obj.scale_factor(),
                    );
                    let factor = r[2] / f64::from(overlay.dimensions[0]);
                    let overlay_bounds = if let Some(region) = overlay.region {
                        let roi = region.roi;
                        let step = f64::from(1u32 << region.mip);
                        graphene::Rect::new(
                            (r[0] + roi.x as f64 * factor) as f32,
                            (r[1] + roi.y as f64 * factor) as f32,
                            (f64::from(overlay.texture.width()) * step * factor) as f32,
                            (f64::from(overlay.texture.height()) * step * factor) as f32,
                        )
                    } else {
                        graphene::Rect::new(r[0] as f32, r[1] as f32, r[2] as f32, r[3] as f32)
                    };
                    snapshot.push_opacity(overlay.opacity);
                    snapshot.append_scaled_texture(
                        &overlay.texture,
                        if self.smoothing.get() {
                            gtk::gsk::ScalingFilter::Linear
                        } else {
                            gtk::gsk::ScalingFilter::Nearest
                        },
                        &overlay_bounds,
                    );
                    snapshot.pop();
                }
                if self.comparison.get() == 2 {
                    let horizontal = self.wipe_horizontal.get();
                    let edge = (if horizontal { height } else { width }) * self.wipe.get() as f32;
                    snapshot.append_color(
                        &gdk::RGBA::new(0.58, 0.75, 1., 1.),
                        &if horizontal {
                            graphene::Rect::new(0., edge, width, 1.)
                        } else {
                            graphene::Rect::new(edge, 0., 1., height)
                        },
                    );
                    snapshot.append_color(
                        &gdk::RGBA::new(0.58, 0.75, 1., 1.),
                        &if horizontal {
                            graphene::Rect::new(width / 2. - 16., edge - 3., 32., 7.)
                        } else {
                            graphene::Rect::new(edge - 3., height / 2. - 16., 7., 32.)
                        },
                    );
                }
                snapshot.pop();
                return;
            }
            // Checker is a presentation layer behind the texture, never part of image data.
            for y in (0..height as i32).step_by(16) {
                for x in (0..width as i32).step_by(16) {
                    let v = if (x / 16 + y / 16) % 2 == 0 {
                        0.22
                    } else {
                        0.30
                    };
                    snapshot.append_color(
                        &gdk::RGBA::new(v, v, v, 1.0),
                        &graphene::Rect::new(
                            x as f32,
                            y as f32,
                            16.0f32.min(width - x as f32),
                            16.0f32.min(height - y as f32),
                        ),
                    );
                }
            }
            if let Some(texture) = self.texture.borrow().as_ref() {
                let (w, h) = actual_logical_extent(
                    texture.width() as u32,
                    texture.height() as u32,
                    obj.scale_factor(),
                )
                .unwrap();
                snapshot.append_texture(texture, &graphene::Rect::new(0.0, 0.0, w, h));
            }
        }
    }
}
glib::wrapper! { pub struct Canvas(ObjectSubclass<imp::Canvas>) @extends gtk::Widget, @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget; }
impl Default for Canvas {
    fn default() -> Self {
        let canvas: Self = glib::Object::builder().build();
        canvas.imp().smoothing.set(true);
        canvas
    }
}
impl Canvas {
    pub fn set_preview_smoothing(&self, smooth: bool) {
        self.imp().smoothing.set(smooth);
        self.queue_draw();
    }
    pub fn clear_image(&self) {
        self.imp().texture.take();
        self.imp().before.take();
        self.imp().fit_fallback.take();
        self.imp().dimensions.set(None);
        self.imp().overlay.take();
        self.queue_draw();
    }
    pub fn clear_inspection_overlay(&self) {
        self.imp().overlay.take();
        self.queue_draw();
    }
    pub fn set_inspection_overlay(
        &self,
        texture: gdk::Texture,
        dimensions: [u32; 2],
        view: crate::view::View,
        region: Option<crate::view::RenderRegion>,
        opacity: f64,
    ) {
        self.imp().overlay.replace(Some(InspectionOverlay {
            texture,
            dimensions,
            view,
            region,
            opacity,
        }));
        self.queue_draw();
    }
    pub fn inspection_view(&self) -> crate::view::View {
        self.imp().view.get()
    }

    /// Workspace publication. The caller has already verified all work identity.
    pub(crate) fn set_fit_fallback(&self, frame: Option<gdk::Texture>) {
        self.imp().fit_fallback.replace(frame);
        self.queue_draw();
    }

    pub(crate) fn clear_editor(&self) {
        let state = self.imp();
        state.texture.take();
        state.before.take();
        state.fit_fallback.take();
        state.dimensions.set(None);
        state.regions.set([None; 2]);
        self.queue_draw();
    }

    pub fn install_editor(
        &self,
        stamp: u64,
        texture: Option<gdk::Texture>,
        before: Option<gdk::Texture>,
        dimensions: [u32; 2],
        view: crate::view::View,
        regions: [Option<crate::view::RenderRegion>; 2],
    ) {
        self.imp().texture.replace(texture);
        self.imp().before.replace(before);
        self.imp().dimensions.set(Some(dimensions));
        self.imp().view.set(view);
        self.imp().regions.set(regions);
        self.imp().stamp.set(stamp);
        self.queue_draw();
    }
    /// 0 = current, 1 = opening reference, 2 = wipe; presentation only.
    pub fn set_comparison(&self, mode: u8, position: f64) {
        self.imp().comparison.set(mode);
        self.imp().wipe.set(position.clamp(0., 1.));
        self.queue_draw();
    }
    pub fn set_wipe_horizontal(&self, horizontal: bool) {
        self.imp().wipe_horizontal.set(horizontal);
        self.queue_draw();
    }
    fn publish(&self, stamp: u64, frame: DisplayFrame) {
        self.imp().texture.replace(Some(frame.texture().upcast()));
        self.imp().stamp.set(stamp);
        self.queue_draw();
    }
    pub fn texture(&self) -> Option<gdk::Texture> {
        self.imp().texture.borrow().clone()
    }
    pub fn published_stamp(&self) -> u64 {
        self.imp().stamp.get()
    }
}
#[derive(Default)]
struct Jobs {
    generation: Cell<u64>,
    pending: Cell<u8>,
    discarded: Cell<u64>,
    error: RefCell<Option<String>>,
}
/// Small feasibility mailbox, not the later scheduler. At most three outstanding jobs.
#[derive(Clone)]
pub struct Presenter {
    canvas: Canvas,
    jobs: Rc<Jobs>,
}
impl Presenter {
    pub fn new(canvas: &Canvas) -> Self {
        Self {
            canvas: canvas.clone(),
            jobs: canvas.imp().jobs.clone(),
        }
    }
    pub fn cancel(&self) {
        self.jobs.generation.set(
            self.jobs
                .generation
                .get()
                .checked_add(1)
                .expect("presentation generation"),
        );
    }
    pub fn pending(&self) -> u8 {
        self.jobs.pending.get()
    }
    pub fn discarded(&self) -> u64 {
        self.jobs.discarded.get()
    }
    pub fn error(&self) -> Option<String> {
        self.jobs.error.borrow().clone()
    }
    pub fn submit(
        &self,
        work: impl FnOnce() -> Result<DisplayFrame, String> + Send + 'static,
    ) -> Result<u64, String> {
        if self.pending() >= 3 {
            return Err("presentation mailbox full".into());
        }
        self.cancel();
        let stamp = self.jobs.generation.get();
        self.jobs.pending.set(self.pending() + 1);
        let (send, recv) = std::sync::mpsc::sync_channel(1);
        std::thread::spawn(move || {
            let _ = send.send(work());
        });
        let this = self.clone();
        glib::timeout_add_local(Duration::from_millis(5), move || {
            match recv.try_recv() {
                Err(std::sync::mpsc::TryRecvError::Empty) => return glib::ControlFlow::Continue,
                result => {
                    this.jobs.pending.set(this.pending() - 1);
                    if this.jobs.generation.get() != stamp {
                        this.jobs.discarded.set(this.discarded() + 1);
                    } else {
                        match result {
                            Ok(Ok(frame)) => {
                                this.jobs.error.replace(None);
                                this.canvas.publish(stamp, frame);
                            }
                            Ok(Err(e)) => {
                                this.jobs.error.replace(Some(e));
                            }
                            Err(e) => {
                                this.jobs.error.replace(Some(e.to_string()));
                            }
                        }
                    }
                }
            }
            glib::ControlFlow::Break
        });
        Ok(stamp)
    }
}
pub fn ramp() -> Result<DisplayFrame, String> {
    let limits = ResourceLimits::new(65536, 1048576, 1048576).map_err(|e| e.to_string())?;
    let mut samples = Vec::new();
    for y in 0..64 {
        for x in 0..513 {
            let v = x as f32 / 512.0;
            samples.extend_from_slice(&[v, 1.0 - v, 0.25, y as f32 / 63.0]);
        }
    }
    DisplayFrame::from_tile(
        &LinearFrame::new(513, 64, samples, &limits).map_err(|e| e.to_string())?,
    )
}
/// Import and CPU renderer are the same path used by the headless example.
pub fn reference(path: &std::path::Path) -> Result<DisplayFrame, String> {
    use visualysium_formats::{metadata::MetadataPolicy, raw::RawSettings, *};
    let limits =
        ResourceLimits::new(4_000_000, 64_000_000, 64_000_000).map_err(|e| e.to_string())?;
    let cancel = CancelToken::default();
    let imported = import(
        &mut std::fs::File::open(path).map_err(|e| e.to_string())?,
        &ImportOptions {
            limits: limits.clone(),
            profile_policy: ProfilePolicy::HonorEmbedded,
            raw: RawSettings::default(),
            metadata: MetadataPolicy::Keep,
            strict_nonfinite: true,
        },
        &MemoryBlobStore::default(),
        &cancel,
    )
    .map_err(|e| e.to_string())?;
    let snapshot = Document::new(imported.initial, imported.sources, HistoryLimits::default())
        .map_err(|e| e.to_string())?
        .snapshot();
    let tile = Renderer::cpu(limits)
        .render(&snapshot, &cancel)
        .map_err(|e| e.to_string())?;
    DisplayFrame::from_tile(&tile)
}
impl Canvas {
    pub fn set_selection_display(
        &self,
        display: Option<(gdk::Texture, crate::view::RenderRegion)>,
    ) {
        *self.imp().selection.borrow_mut() = display;
        self.queue_draw();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_matches_scalar_srgb_quantization() {
        for rgb in [
            [0.5; 3],
            [0.03, 0.6, 0.25],
            [1.3, 0.26, -0.2],
            [0.0, 0.15, 2.1],
        ] {
            for alpha in [0.0, 0.5, 0.9999, 1.0] {
                let [r, g, b] = from_working(rgb, RgbSpace::Srgb)
                    .map(|v| (v.clamp(0.0, 1.0) * alpha * 255.0).round_ties_even() as u8);
                assert_eq!(
                    display_pixel(&[rgb[0], rgb[1], rgb[2], alpha]),
                    [r, g, b, (alpha * 255.0).round_ties_even() as u8]
                );
            }
        }
    }

    #[test]
    fn reference_import_to_display_matches_encoded_srgb_within_one_code() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/images/ramp16.tiff");
        let frame = reference(&path).unwrap();
        let limits = ResourceLimits::new(4_000_000, 64_000_000, 64_000_000).unwrap();
        let (width, height, original) =
            visualysium_formats::decode_tiff16(&std::fs::read(path).unwrap(), &limits).unwrap();
        assert_eq!((frame.width, frame.height), (width, height));
        assert_eq!(frame.bytes.len(), width as usize * height as usize * 4);
        for (actual, source) in frame.bytes.chunks_exact(4).zip(original.chunks_exact(4)) {
            let alpha = source[3] as f32 / 65535.0;
            for c in 0..3 {
                let expected = (source[c] as f32 / 65535.0 * alpha * 255.0).round_ties_even() as u8;
                assert!(actual[c].abs_diff(expected) <= 1);
            }
            assert_eq!(actual[3], (alpha * 255.0).round_ties_even() as u8);
        }
    }

    #[test]
    fn shared_display_bytes_hold_one_reservation_until_the_last_frame_drops() {
        let pool = limits::ResourcePool::new(4).unwrap();
        let frame = DisplayFrame::reserved(1, 1, 4, vec![0; 4], pool.reserve(4).unwrap()).unwrap();
        let cached = frame.clone();
        assert_eq!(frame.as_ref().as_ptr(), cached.as_ref().as_ptr());
        drop(frame);
        assert_eq!(pool.used(), 4);
        drop(cached);
        assert_eq!(pool.used(), 0);
    }

    #[test]
    fn frame_bounds_alpha_hidden_rgb_and_scale() {
        assert!(DisplayFrame::new(0, 1, 4, vec![0; 4]).is_err());
        assert!(DisplayFrame::new(2, 1, 4, vec![0; 4]).is_err());
        assert!(DisplayFrame::new(1, 1, 4, vec![255, 0, 0, 128]).is_err());
        assert!(DisplayFrame::new(1, 1, 8, vec![0, 0, 0, 0, 1, 0, 0, 0]).is_err());
        let limits = ResourceLimits::new(1, 16, 16).unwrap();
        let tile = LinearFrame::new(1, 1, vec![16.0, -4.0, 0.5, 0.0], &limits).unwrap();
        assert_eq!(DisplayFrame::from_tile(&tile).unwrap().as_ref(), &[0; 4]);
        assert_eq!(tile.pixels(), &[16.0, -4.0, 0.5, 0.0]);
        assert_eq!(
            actual_logical_extent(6000, 4000, 2).unwrap(),
            (3000.0, 2000.0)
        );
        assert!(actual_logical_extent(1, 1, 0).is_err());
    }

    #[test]
    fn pixel_rgb_reads_opaque_unpremultiplies_alpha_and_checks_bounds() {
        let frame = DisplayFrame::new(
            2,
            2,
            8,
            vec![
                12, 34, 56, 255, // (0,0) opaque
                64, 32, 0, 128, // (1,0) ~50% premultiplied -> (128, 64, 0)
                0, 0, 0, 0, // (0,1) transparent
                200, 100, 50, 255, // (1,1) opaque
            ],
        )
        .unwrap();
        assert_eq!(frame.pixel_rgb(0, 0), Some([12, 34, 56]));
        assert_eq!(frame.pixel_rgb(1, 0), Some([128, 64, 0]));
        assert_eq!(frame.pixel_rgb(0, 1), Some([0, 0, 0]));
        assert_eq!(frame.pixel_rgb(1, 1), Some([200, 100, 50]));
        assert_eq!(frame.pixel_rgb(2, 0), None);
        assert_eq!(frame.pixel_rgb(0, 2), None);
    }
}
