//! View coordinates are logical GTK units; zoom is physical source pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RenderRegion {
    pub roi: visualysium_core::RectI,
    pub mip: u8,
}
impl RenderRegion {
    // GTK can reframe a covering texture without changing its source samples.
    pub(crate) fn covers(self, region: Self) -> bool {
        let outer = self.roi;
        let inner = region.roi;
        self.mip == region.mip
            && outer.x <= inner.x
            && outer.y <= inner.y
            && outer.x.saturating_add(i64::from(outer.width))
                >= inner.x.saturating_add(i64::from(inner.width))
            && outer.y.saturating_add(i64::from(outer.height))
                >= inner.y.saturating_add(i64::from(inner.height))
    }

    pub fn full(dimensions: [u32; 2]) -> Self {
        Self {
            roi: visualysium_core::RectI {
                x: 0,
                y: 0,
                width: dimensions[0],
                height: dimensions[1],
            },
            mip: 0,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    pub zoom: f64,
    pub pan: [f64; 2],
    pub fit: bool,
    pub epoch: u64,
}
impl Default for View {
    fn default() -> Self {
        Self {
            zoom: 1.0,
            pan: [0.0; 2],
            fit: true,
            epoch: 0,
        }
    }
}
impl View {
    /// Tile-aligned visible source pixels plus one tile of pan margin. At actual
    /// zoom mip zero is selected; only very large physical viewports hit the
    /// explicit 16 MP display budget.
    pub fn render_region(&self, image: [u32; 2], viewport: [f64; 2], scale: i32) -> RenderRegion {
        let physical = self.factor(image, viewport, scale) * f64::from(scale.max(1));
        let mut mip = if physical < 1. {
            (-physical.log2()).floor().clamp(0., 17.) as u8
        } else {
            0
        };
        let a = self.image_point([0., 0.], image, viewport, scale);
        let b = self.image_point(viewport, image, viewport, scale);
        loop {
            let tile = 256u32 << mip;
            let start = std::array::from_fn::<_, 2, _>(|i| {
                let edge = a[i].floor().clamp(0., f64::from(image[i] - 1)) as u32;
                (edge / tile).saturating_sub(1) * tile
            });
            let end = std::array::from_fn::<_, 2, _>(|i| {
                let edge = b[i].ceil().clamp(1., f64::from(image[i])) as u32;
                edge.div_ceil(tile)
                    .saturating_add(1)
                    .saturating_mul(tile)
                    .min(image[i])
            });
            let region = RenderRegion {
                roi: visualysium_core::RectI {
                    x: i64::from(start[0]),
                    y: i64::from(start[1]),
                    width: end[0].saturating_sub(start[0]).max(1),
                    height: end[1].saturating_sub(start[1]).max(1),
                },
                mip,
            };
            if u64::from(region.roi.width.div_ceil(1 << mip))
                * u64::from(region.roi.height.div_ceil(1 << mip))
                <= 16_000_000
            {
                return region;
            }
            mip += 1;
        }
    }
    pub fn factor(&self, image: [u32; 2], viewport: [f64; 2], scale: i32) -> f64 {
        if self.fit {
            let margin = if viewport[0] >= 1400.0 { 32.0 } else { 20.0 };
            ((viewport[0] - margin * 2.0).max(1.0) / f64::from(image[0]))
                .min((viewport[1] - margin * 2.0).max(1.0) / f64::from(image[1]))
                .min(64.0 / f64::from(scale.max(1)))
        } else {
            self.zoom / f64::from(scale.max(1))
        }
    }
    pub fn rect(&self, image: [u32; 2], viewport: [f64; 2], scale: i32) -> [f64; 4] {
        let factor = self.factor(image, viewport, scale);
        let w = f64::from(image[0]) * factor;
        let h = f64::from(image[1]) * factor;
        [
            (viewport[0] - w) / 2.0 + self.bounded_pan(image, viewport, scale)[0],
            (viewport[1] - h) / 2.0 + self.bounded_pan(image, viewport, scale)[1],
            w,
            h,
        ]
    }
    pub fn image_point(
        &self,
        point: [f64; 2],
        image: [u32; 2],
        viewport: [f64; 2],
        scale: i32,
    ) -> [f64; 2] {
        let r = self.rect(image, viewport, scale);
        let f = self.factor(image, viewport, scale);
        [(point[0] - r[0]) / f, (point[1] - r[1]) / f]
    }
    pub fn can_pan(&self, image: [u32; 2], viewport: [f64; 2], scale: i32) -> bool {
        let rect = self.rect(image, viewport, scale);
        rect[2] > viewport[0] || rect[3] > viewport[1]
    }
    pub fn zoom_at(
        &mut self,
        zoom: f64,
        anchor: [f64; 2],
        image: [u32; 2],
        viewport: [f64; 2],
        scale: i32,
    ) {
        let point = self.image_point(anchor, image, viewport, scale);
        self.zoom = zoom.clamp(0.01, 64.0);
        self.fit = false;
        self.pan = [0.0; 2];
        let r = self.rect(image, viewport, scale);
        let f = self.factor(image, viewport, scale);
        self.pan = [
            anchor[0] - r[0] - point[0] * f,
            anchor[1] - r[1] - point[1] * f,
        ];
        self.reconcile(image, viewport, scale);
        self.epoch += 1;
    }
    fn bounded_pan(&self, image: [u32; 2], viewport: [f64; 2], scale: i32) -> [f64; 2] {
        let factor = self.factor(image, viewport, scale);
        std::array::from_fn(|axis| {
            let limit = if self.fit {
                0.
            } else {
                ((f64::from(image[axis]) * factor - viewport[axis]) / 2.).max(0.)
            };
            self.pan[axis].clamp(-limit, limit)
        })
    }
    /// Reconcile stored navigation after zoom, allocation or document geometry changes.
    pub fn reconcile(&mut self, image: [u32; 2], viewport: [f64; 2], scale: i32) {
        let pan = self.bounded_pan(image, viewport, scale);
        if pan != self.pan {
            self.pan = pan;
            self.epoch += 1;
        }
    }
    pub fn fit(&mut self) {
        self.fit = true;
        self.pan = [0.0; 2];
        self.epoch += 1;
    }
    pub fn pan_by(&mut self, delta: [f64; 2]) {
        self.pan[0] += delta[0];
        self.pan[1] += delta[1];
        self.epoch += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn navigation_centers_small_axes_and_keeps_zoomed_edges_covering_viewport() {
        for scale in [1, 2] {
            let mut v = View::default();
            v.pan_by([10000., -10000.]);
            v.reconcile([1200, 300], [800., 600.], scale);
            assert_eq!(v.pan, [0.; 2]);
            assert!(!v.can_pan([1200, 300], [800., 600.], scale));
            v.zoom_at(2., [400., 300.], [1200, 300], [800., 600.], scale);
            assert!(v.can_pan([1200, 300], [800., 600.], scale));
            v.pan_by([10000., -10000.]);
            v.reconcile([1200, 300], [800., 600.], scale);
            let r = v.rect([1200, 300], [800., 600.], scale);
            assert!(r[0] <= 0. && r[0] + r[2] >= 800.);
            assert_eq!(v.pan[1], 0.);
            v.reconcile([1200, 300], [3000., 1000.], scale);
            assert_eq!(v.pan, [0.; 2], "resize centers newly smaller axes");
            v.reconcile([120, 30], [800., 600.], scale);
            assert_eq!(v.pan, [0.; 2], "geometry shrink centers the image");
            v.fit();
            assert_eq!(v.pan, [0.; 2]);
        }
    }
    #[test]
    fn physical_actual_and_inverse_apply_scale_once() {
        let v = View {
            fit: false,
            ..View::default()
        };
        assert_eq!(
            v.rect([800, 600], [1000., 700.], 2),
            [300., 200., 400., 300.]
        );
        assert_eq!(
            v.image_point([400., 250.], [800, 600], [1000., 700.], 2),
            [200., 100.]
        );
    }
    #[test]
    fn anchored_zoom_keeps_source_point_at_pointer() {
        let mut v = View::default();
        let before = v.image_point([251., 322.], [6000, 4000], [900., 700.], 2);
        v.zoom_at(4., [251., 322.], [6000, 4000], [900., 700.], 2);
        let after = v.image_point([251., 322.], [6000, 4000], [900., 700.], 2);
        assert!((before[0] - after[0]).abs() < 1e-8);
        assert!((before[1] - after[1]).abs() < 1e-8);
        v.zoom_at(100., [0., 0.], [6000, 4000], [900., 700.], 2);
        assert_eq!(v.zoom, 64.);
    }
    #[test]
    fn actual_zoom_requests_visible_source_detail_at_both_scales() {
        let mut view = View {
            fit: false,
            ..View::default()
        };
        for scale in [1, 2] {
            let r = view.render_region([10000, 8000], [1536., 850.], scale);
            assert_eq!(r.mip, 0);
            assert_eq!(r.roi.x % 256, 0);
            assert_eq!(r.roi.y % 256, 0);
            let point = view.image_point([0., 0.], [10000, 8000], [1536., 850.], scale);
            assert!(r.roi.x as f64 <= point[0] && r.roi.y as f64 <= point[1]);
            assert!((r.roi.x + r.roi.width as i64) as f64 >= point[0] + 1536. * scale as f64);
        }
        view.pan_by([400., 200.]);
        let panned = view.render_region([10000, 8000], [1536., 850.], 1);
        assert!(panned.roi.width < 10000);
        assert!(panned.roi.height < 8000);
    }
}
