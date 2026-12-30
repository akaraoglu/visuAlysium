//! P0c cached texture seam. Workers own samples; only the GTK context owns textures.
use gtk::{gdk, glib, graphene, prelude::*, subclass::prelude::*};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};
use visualysium_core::*;

pub(crate) const MAX_DISPLAY_BYTES: usize = 64 * 1024 * 1024;

/// Immutable premultiplied BGRA8 sRGB pixels in display byte order.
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
    pub(crate) fn bgra_rows(&self) -> impl Iterator<Item = &[u8]> {
        self.bytes
            .chunks_exact(self.stride)
            .map(|row| &row[..self.width as usize * 4])
    }
    /// Box-downscale an already-decoded premultiplied SDR frame to fit within `edge`.
    pub(crate) fn downscale_box(&self, edge: u32) -> Option<Self> {
        let edge = edge.max(1);
        let sw = self.width;
        let sh = self.height;
        if sw == 0 || sh == 0 {
            return None;
        }
        let (dw, dh) = if sw.max(sh) <= edge {
            (sw, sh)
        } else if sw >= sh {
            (
                edge,
                ((u64::from(sh) * u64::from(edge) + u64::from(sw) / 2) / u64::from(sw)).max(1)
                    as u32,
            )
        } else {
            (
                ((u64::from(sw) * u64::from(edge) + u64::from(sh) / 2) / u64::from(sh)).max(1)
                    as u32,
                edge,
            )
        };
        let size = (dw as usize).checked_mul(dh as usize)?.checked_mul(4)?;
        let reservation = limits::Resources::default().ui.reserve(size).ok()?;
        let src = self.bytes.as_ref();
        let mut out = vec![0u8; size];
        for dy in 0..dh as usize {
            let y0 = dy * sh as usize / dh as usize;
            let y1 = ((dy + 1) * sh as usize / dh as usize)
                .max(y0 + 1)
                .min(sh as usize);
            let dst_row = &mut out[dy * dw as usize * 4..(dy + 1) * dw as usize * 4];
            for dx in 0..dw as usize {
                let x0 = dx * sw as usize / dw as usize;
                let x1 = ((dx + 1) * sw as usize / dw as usize)
                    .max(x0 + 1)
                    .min(sw as usize);
                let mut sum = [0u32; 4];
                let count = ((y1 - y0) * (x1 - x0)) as u32;
                for sy in y0..y1 {
                    let row = &src[sy * self.stride..sy * self.stride + sw as usize * 4];
                    for sx in x0..x1 {
                        let p = &row[sx * 4..sx * 4 + 4];
                        sum[0] += u32::from(p[0]);
                        sum[1] += u32::from(p[1]);
                        sum[2] += u32::from(p[2]);
                        sum[3] += u32::from(p[3]);
                    }
                }
                let half = count / 2;
                let a = ((sum[3] + half) / count).min(255) as u8;
                let b = (((sum[0] + half) / count).min(u32::from(a))) as u8;
                let g = (((sum[1] + half) / count).min(u32::from(a))) as u8;
                let r = (((sum[2] + half) / count).min(u32::from(a))) as u8;
                dst_row[dx * 4..dx * 4 + 4].copy_from_slice(&[b, g, r, a]);
            }
        }
        Self::reserved_premultiplied(dw, dh, dw as usize * 4, out, reservation).ok()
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
    /// Validate premultiplied BGRA8 pixels and optional zero row padding.
    pub fn new(width: u32, height: u32, stride: usize, bytes: Vec<u8>) -> Result<Self, String> {
        let reservation = limits::Resources::default()
            .ui
            .reserve(bytes.len())
            .map_err(|e| e.to_string())?;
        Self::reserved(width, height, stride, bytes, reservation)
    }
    /// Adopt tightly packed BGRA8 bytes from a producer that premultiplies its output.
    pub(crate) fn reserved_premultiplied(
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
            || stride != row
            || size != bytes.len()
            || size > MAX_DISPLAY_BYTES
        {
            return Err("invalid or over-budget display frame".into());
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
        Self::reserved_premultiplied(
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
            return Some([pixel[2], pixel[1], pixel[0]]);
        }
        Some([2, 1, 0].map(|c| ((u32::from(pixel[c]) * 255 + alpha / 2) / alpha).min(255) as u8))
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
            gdk::MemoryFormat::B8g8r8a8Premultiplied,
            &self.bytes,
            stride,
        )
    }
}
pub(crate) fn display_pixel(p: &[f32]) -> [u8; 4] {
    let [r, g, b, a] = display_srgb8(
        from_working([p[0], p[1], p[2]], RgbSpace::LinearRec709),
        p[3],
    );
    [b, g, r, a]
}

pub(crate) fn rgba_to_bgra_in_place(bytes: &mut [u8]) {
    for pixel in bytes.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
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
        pub preview_transform: Cell<Option<([f64; 9], bool)>>,
        pub preview_src_cache: RefCell<Option<super::PreviewSrcCache>>,
        pub preview_warp_cache: RefCell<Option<super::PreviewWarpCache>>,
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
                let preview_xform = self.preview_transform.get();
                let clip_bounds = preview_xform.is_none_or(|(_, clip)| clip);
                if clip_bounds {
                    snapshot.push_clip(&bounds);
                }
                for y in (0..height as i32).step_by(16) {
                    for x in (0..width as i32).step_by(16) {
                        if !clip_bounds
                            && (x as f32 + 16. < bounds.x()
                                || x as f32 > bounds.x() + bounds.width()
                                || y as f32 + 16. < bounds.y()
                                || y as f32 > bounds.y() + bounds.height())
                        {
                            continue;
                        }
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
                    let active_warp = preview_xform
                        .filter(|(m, _)| !super::is_near_identity_homography(m))
                        .and_then(|(m, _)| {
                            let src_tex = if regions[0].is_some() {
                                self.fit_fallback
                                    .borrow()
                                    .clone()
                                    .unwrap_or_else(|| texture.clone())
                            } else {
                                texture.clone()
                            };
                            super::cached_warped_preview(
                                &self.preview_src_cache,
                                &self.preview_warp_cache,
                                &src_tex,
                                dimensions,
                                m,
                            )
                        });
                    if let Some(warped) = active_warp {
                        snapshot.append_scaled_texture(&warped, filter, &bounds);
                    } else {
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
                    }
                    if comparing {
                        snapshot.pop();
                    }
                }
                if comparing {
                    if let Some(before) = self.before.borrow().as_ref() {
                        let before_rect = {
                            let raw = texture_bounds(regions[1], before);
                            if regions[1].is_none() && before.width() > 0 && before.height() > 0 {
                                let opening_aspect =
                                    f64::from(before.width()) / f64::from(before.height());
                                let current_aspect = f64::from(dimensions[0].max(1))
                                    / f64::from(dimensions[1].max(1));
                                if (opening_aspect - current_aspect).abs() > 0.005 {
                                    // When geometry changed (Crop/Rotate/Resize), fit the opening
                                    // reference proportionally inside the current photo bounds so
                                    // it never stretches or clips awkwardly.
                                    let bw = bounds.width();
                                    let bh = bounds.height();
                                    let box_aspect = f64::from(bw) / f64::from(bh.max(1.));
                                    let (fw, fh) = if opening_aspect >= box_aspect {
                                        (bw, (f64::from(bw) / opening_aspect) as f32)
                                    } else {
                                        ((f64::from(bh) * opening_aspect) as f32, bh)
                                    };
                                    graphene::Rect::new(
                                        bounds.x() + (bw - fw) * 0.5,
                                        bounds.y() + (bh - fh) * 0.5,
                                        fw,
                                        fh,
                                    )
                                } else {
                                    raw
                                }
                            } else {
                                raw
                            }
                        };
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
                            &before_rect,
                        );
                        snapshot.pop();
                    }
                }
                if let Some((texture, region)) = self.selection.borrow().as_ref() {
                    snapshot.append_texture(texture, &texture_bounds(Some(*region), texture));
                }
                if clip_bounds {
                    snapshot.pop();
                }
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
                if self.comparison.get() == 2 && self.before.borrow().is_some() {
                    let horizontal = self.wipe_horizontal.get();
                    let edge = (if horizontal { height } else { width }) * self.wipe.get() as f32;
                    // Crisp darkroom 1px white divider over a 3px dark underlay so it reads on any photo.
                    snapshot.append_color(
                        &gdk::RGBA::new(0., 0., 0., 0.72),
                        &if horizontal {
                            graphene::Rect::new(0., (edge - 1.).max(0.), width, 3.)
                        } else {
                            graphene::Rect::new((edge - 1.).max(0.), 0., 3., height)
                        },
                    );
                    snapshot.append_color(
                        &gdk::RGBA::new(1., 1., 1., 0.96),
                        &if horizontal {
                            graphene::Rect::new(0., edge, width, 1.)
                        } else {
                            graphene::Rect::new(edge, 0., 1., height)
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
    pub fn set_preview_transform(&self, transform: Option<([f64; 9], bool)>) {
        if self.imp().preview_transform.replace(transform) != transform {
            if transform.is_none() {
                self.imp().preview_warp_cache.take();
            }
            self.queue_draw();
        }
    }
    pub fn clear_image(&self) {
        self.imp().texture.take();
        self.imp().before.take();
        self.imp().fit_fallback.take();
        self.imp().dimensions.set(None);
        self.imp().preview_transform.set(None);
        self.imp().preview_src_cache.take();
        self.imp().preview_warp_cache.take();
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
        state.preview_src_cache.take();
        state.preview_warp_cache.take();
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
        self.imp().preview_src_cache.take();
        self.imp().preview_warp_cache.take();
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
        self.imp().preview_src_cache.take();
        self.imp().preview_warp_cache.take();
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
fn is_near_identity_homography(m: &[f64; 9]) -> bool {
    const ID: [f64; 9] = [1., 0., 0., 0., 1., 0., 0., 0., 1.];
    m.iter().zip(ID.iter()).all(|(a, b)| (a - b).abs() < 1e-6)
}

fn invert_homography(m: [f64; 9]) -> Option<[f64; 9]> {
    let [a, b, c, d, e, f, g, h, i] = m;
    let c00 = e * i - f * h;
    let c01 = -(d * i - f * g);
    let c02 = d * h - e * g;
    let c10 = -(b * i - c * h);
    let c11 = a * i - c * g;
    let c12 = -(a * h - b * g);
    let c20 = b * f - c * e;
    let c21 = -(a * f - c * d);
    let c22 = a * e - b * d;
    let det = a * c00 + b * c01 + c * c02;
    if !det.is_finite() || det.abs() < 1e-12 {
        return None;
    }
    let inv_det = 1.0 / det;
    Some([
        c00 * inv_det,
        c10 * inv_det,
        c20 * inv_det,
        c01 * inv_det,
        c11 * inv_det,
        c21 * inv_det,
        c02 * inv_det,
        c12 * inv_det,
        c22 * inv_det,
    ])
}

type PreviewSrcCache = (usize, i32, i32, Vec<u8>);
type PreviewWarpCache = (usize, [u64; 9], gdk::MemoryTexture);

/// Fast renderer-agnostic bilinear inverse-homography warp cached per `(texture, matrix)`.
/// Avoids GSK Cairo's hot-pink `#FF69B4` fallback on 4x4 projective transforms so live
/// Straighten, Affine, and Perspective previews render accurately across GL, Vulkan, and Cairo.
fn cached_warped_preview(
    src_cache: &RefCell<Option<PreviewSrcCache>>,
    warp_cache: &RefCell<Option<PreviewWarpCache>>,
    texture: &gdk::Texture,
    dimensions: [u32; 2],
    m: [f64; 9],
) -> Option<gdk::MemoryTexture> {
    let tw = texture.width();
    let th = texture.height();
    if tw <= 0 || th <= 0 || dimensions[0] == 0 || dimensions[1] == 0 {
        return None;
    }
    let tex_key = texture.as_ptr() as usize;
    let m_bits = m.map(f64::to_bits);
    if let Some((cached_key, cached_bits, cached_tex)) = warp_cache.borrow().as_ref() {
        if *cached_key == tex_key && *cached_bits == m_bits {
            return Some(cached_tex.clone());
        }
    }
    let inv = invert_homography(m)?;

    // Cache the downloaded source bytes so interactive 60fps dragging never re-downloads.
    let need_download = src_cache
        .borrow()
        .as_ref()
        .is_none_or(|(k, w, h, _)| *k != tex_key || *w != tw || *h != th);
    if need_download {
        let stride = (tw as usize).checked_mul(4)?;
        let len = stride.checked_mul(th as usize)?;
        let mut buf = vec![0u8; len];
        texture.download(&mut buf, stride);
        src_cache.replace(Some((tex_key, tw, th, buf)));
    }
    let src_borrow = src_cache.borrow();
    let (_, sw_i, sh_i, src) = src_borrow.as_ref()?;
    let sw = *sw_i as usize;
    let sh = *sh_i as usize;

    // Cap live preview proxy to 768px long edge (~1-2 ms per frame on CPU, crisp at fit zoom).
    const MAX_PREVIEW_EDGE: u32 = 768;
    let doc_w = f64::from(dimensions[0]);
    let doc_h = f64::from(dimensions[1]);
    let long = dimensions[0].max(dimensions[1]);
    let (out_w, out_h) = if long > MAX_PREVIEW_EDGE {
        let scale = f64::from(MAX_PREVIEW_EDGE) / f64::from(long);
        (
            (doc_w * scale).round().max(1.) as usize,
            (doc_h * scale).round().max(1.) as usize,
        )
    } else {
        (dimensions[0] as usize, dimensions[1] as usize)
    };

    let out_stride = out_w * 4;
    let mut out = vec![0u8; out_stride * out_h];
    let dx_step = doc_w / out_w as f64;
    let dy_step = doc_h / out_h as f64;
    let sx_scale = sw as f64 / doc_w;
    let sy_scale = sh as f64 / doc_h;
    let max_x = sw.saturating_sub(1);
    let max_y = sh.saturating_sub(1);

    for oy in 0..out_h {
        let dy = (oy as f64 + 0.5) * dy_step;
        let row_x = inv[1] * dy + inv[2];
        let row_y = inv[4] * dy + inv[5];
        let row_w = inv[7] * dy + inv[8];
        let dst_row = &mut out[oy * out_stride..(oy + 1) * out_stride];
        for ox in 0..out_w {
            let dx = (ox as f64 + 0.5) * dx_step;
            let w = inv[6] * dx + row_w;
            if w.abs() < 1e-9 {
                continue;
            }
            let inv_w = 1.0 / w;
            let sx = (inv[0] * dx + row_x) * inv_w;
            let sy = (inv[3] * dx + row_y) * inv_w;
            if sx < 0.0 || sx >= doc_w || sy < 0.0 || sy >= doc_h {
                continue;
            }
            let ux = (sx * sx_scale - 0.5).clamp(0.0, max_x as f64);
            let uy = (sy * sy_scale - 0.5).clamp(0.0, max_y as f64);
            let x0 = ux.floor() as usize;
            let y0 = uy.floor() as usize;
            let x1 = (x0 + 1).min(max_x);
            let y1 = (y0 + 1).min(max_y);
            let fx = ux - x0 as f64;
            let fy = uy - y0 as f64;
            let w00 = (1.0 - fx) * (1.0 - fy);
            let w10 = fx * (1.0 - fy);
            let w01 = (1.0 - fx) * fy;
            let w11 = fx * fy;
            let i00 = (y0 * sw + x0) * 4;
            let i10 = (y0 * sw + x1) * 4;
            let i01 = (y1 * sw + x0) * 4;
            let i11 = (y1 * sw + x1) * 4;
            let o = ox * 4;
            for c in 0..4 {
                let v = f64::from(src[i00 + c]) * w00
                    + f64::from(src[i10 + c]) * w10
                    + f64::from(src[i01 + c]) * w01
                    + f64::from(src[i11 + c]) * w11;
                dst_row[o + c] = v.round().clamp(0.0, 255.0) as u8;
            }
        }
    }

    #[cfg(target_endian = "little")]
    let fmt = gdk::MemoryFormat::B8g8r8a8Premultiplied;
    #[cfg(target_endian = "big")]
    let fmt = gdk::MemoryFormat::A8r8g8b8Premultiplied;
    let mem = gdk::MemoryTexture::new(
        out_w as i32,
        out_h as i32,
        fmt,
        &glib::Bytes::from_owned(out),
        out_stride,
    );
    warp_cache.replace(Some((tex_key, m_bits, mem.clone())));
    Some(mem)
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
                    [b, g, r, (alpha * 255.0).round_ties_even() as u8]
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
                assert!(actual[2 - c].abs_diff(expected) <= 1);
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
    fn opaque_red_uses_bgra_bytes_and_rgb_cursor_readout() {
        let bytes = display_pixel(&[1.0, 0.0, 0.0, 1.0]);
        assert_eq!(bytes, [0, 0, 255, 255]);
        let frame = DisplayFrame::new(1, 1, 4, bytes.to_vec()).unwrap();
        assert_eq!(frame.pixel_rgb(0, 0), Some([255, 0, 0]));
    }

    #[test]
    fn pixel_rgb_reads_opaque_unpremultiplies_alpha_and_checks_bounds() {
        let frame = DisplayFrame::new(
            2,
            2,
            8,
            vec![
                56, 34, 12, 255, // (0,0) opaque
                0, 32, 64, 128, // (1,0) ~50% premultiplied -> (128, 64, 0)
                0, 0, 0, 0, // (0,1) transparent
                50, 100, 200, 255, // (1,1) opaque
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
