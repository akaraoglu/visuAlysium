//! Shared finite-domain spatial kernels. Readers must reject missing in-domain
//! pixels; only this module implements geometric exterior and filter clamping.
use super::{OperationKind as Op, Sampling};
use crate::{CancelToken, CanvasSpec, CoreError, Homography, RectI};

#[derive(Clone, Copy, Default)]
pub(crate) struct Sum {
    value: f64,
    correction: f64,
}
impl Sum {
    pub(crate) fn add(&mut self, value: f64) {
        let next = self.value + value;
        self.correction += if self.value.abs() >= value.abs() {
            (self.value - next) + value
        } else {
            (value - next) + self.value
        };
        self.value = next;
    }
    pub(crate) fn get(self) -> f64 {
        self.value + self.correction
    }
}
pub(crate) fn is_spatial(op: &Op) -> bool {
    matches!(
        op,
        Op::GaussianBlur { .. }
            | Op::Unsharp { .. }
            | Op::BilateralDenoise { .. }
            | Op::Vignette { .. }
            | Op::Resample { .. }
    )
}
pub(crate) fn scratch_bytes(op: &Op, width: u32) -> usize {
    match op {
        Op::GaussianBlur { sigma_px } if *sigma_px == 0. => 0,
        Op::GaussianBlur { .. } | Op::Unsharp { .. } => {
            let rows = 2 * op.halo() as usize + 1;
            rows * width.min(256) as usize * 4 * 8 + rows * 8 + 4096
        }
        _ if is_spatial(op) => 4096,
        _ => super::Prepared::scratch_bytes(op),
    }
}
fn checked_pixel(p: [f64; 4]) -> Result<[f32; 4], CoreError> {
    let out = p.map(|v| v as f32);
    if out.iter().any(|v| !v.is_finite()) {
        Err(CoreError::NumericFailure)
    } else {
        Ok(out)
    }
}
fn unpremultiply_colour(sum: [f64; 4], alpha: f64) -> [f64; 3] {
    std::array::from_fn(|k| if alpha > 1e-8 { sum[k] / alpha } else { 0. })
}
/// Point tools retain tiny positive coverage; reconstruction's existing
/// threshold policy below is deliberately unchanged.
pub(crate) fn point_straight(sum: [f64; 4]) -> Result<[f64; 4], CoreError> {
    if sum.iter().any(|v| !v.is_finite()) || !(0. ..=1.).contains(&sum[3]) {
        return Err(CoreError::NumericFailure);
    }
    let rgb = unpremultiply_colour(sum, sum[3]);
    let p = [rgb[0], rgb[1], rgb[2], sum[3]];
    if p.iter().any(|v| !v.is_finite()) {
        Err(CoreError::NumericFailure)
    } else {
        Ok(p)
    }
}
fn point_taps(x: f64, y: f64) -> impl Iterator<Item = (i64, i64, f64, f64)> {
    let (left, top) = ((x - 0.5).floor() as i64, (y - 0.5).floor() as i64);
    let (fx, fy) = (x - 0.5 - left as f64, y - 0.5 - top as f64);
    (0..2).flat_map(move |dy| {
        (0..2).map(move |dx| {
            (
                left + dx,
                top + dy,
                if dx == 0 { 1. - fx } else { fx },
                if dy == 0 { 1. - fy } else { fy },
            )
        })
    })
}
pub(crate) fn point_mask(
    x: f64,
    y: f64,
    mut read: impl FnMut(i64, i64) -> Result<f64, CoreError>,
) -> Result<f64, CoreError> {
    let mut sum = 0.;
    for (x, y, wx, wy) in point_taps(x, y) {
        sum += read(x, y)? * wx * wy;
    }
    Ok(sum.clamp(0., 1.))
}
pub(crate) fn point_rgba(
    x: f64,
    y: f64,
    mut read: impl FnMut(i64, i64) -> Result<[f32; 4], CoreError>,
) -> Result<[f64; 4], CoreError> {
    let mut sum = [0.; 4];
    for (x, y, wx, wy) in point_taps(x, y) {
        let p = read(x, y)?;
        for k in 0..3 {
            sum[k] += p[k] as f64 * p[3] as f64 * wx * wy;
        }
        sum[3] += p[3] as f64 * wx * wy;
    }
    // Bilinear weights are nonnegative and sum to one. Bound roundoff only.
    sum[3] = sum[3].clamp(0., 1.);
    point_straight(sum)
}
fn unpremultiply(sum: [f64; 4], weight: f64) -> Result<[f32; 4], CoreError> {
    if !weight.is_finite() || weight == 0. {
        return Err(CoreError::NumericFailure);
    }
    let alpha = (sum[3] / weight).clamp(0., 1.);
    if alpha <= 1e-8 {
        return Ok([0.; 4]);
    }
    let rgb = unpremultiply_colour(
        [sum[0] / weight, sum[1] / weight, sum[2] / weight, alpha],
        alpha,
    );
    checked_pixel([rgb[0], rgb[1], rgb[2], alpha])
}
fn project(m: &[f64; 9], x: f64, y: f64) -> Option<[f64; 2]> {
    let d = m[6] * x + m[7] * y + m[8];
    if d == 0. {
        None
    } else {
        Some([
            (m[0] * x + m[1] * y + m[2]) / d,
            (m[3] * x + m[4] * y + m[5]) / d,
        ])
    }
}
pub(crate) struct Reconstruction {
    inverse: [f64; 9],
    sampling: Sampling,
    exact: bool,
}
#[derive(Clone, Copy)]
pub(crate) struct Support {
    pub x0: i64,
    pub y0: i64,
    pub x1: i64,
    pub y1: i64,
    sx: f64,
    sy: f64,
    ax: f64,
    ay: f64,
}
impl Support {
    pub(crate) fn check_work(&self, limits: &crate::ResourceLimits) -> Result<(), CoreError> {
        let width = u32::try_from(self.x1 - self.x0).map_err(|_| CoreError::SizeOverflow)?;
        let height = u32::try_from(self.y1 - self.y0).map_err(|_| CoreError::SizeOverflow)?;
        // A streamed kernel still has a finite admitted work envelope. Apply
        // the caller's checked axis/product/buffer limits to its tap lattice
        // before dispatch; this never clips or substitutes kernel support.
        limits.image_bytes(width, height, 1, 8)?;
        Ok(())
    }
}
fn integer(value: f64) -> Result<i64, CoreError> {
    // Keep all integer centers and loop arithmetic exactly representable.
    if !value.is_finite() || value.abs() >= (1u64 << 52) as f64 {
        Err(CoreError::SizeOverflow)
    } else {
        Ok(value as i64)
    }
}
pub fn reconstruction_inverse(
    forward: Homography,
    sampling: Sampling,
) -> Result<([f64; 9], bool), CoreError> {
    let r = Reconstruction::new(forward, sampling)?;
    Ok((r.inverse, r.exact))
}

impl Reconstruction {
    pub(crate) fn new(forward: Homography, sampling: Sampling) -> Result<Self, CoreError> {
        forward.validate()?;
        let m = forward.matrix();
        let mut inverse = [
            m[4] * m[8] - m[5] * m[7],
            m[2] * m[7] - m[1] * m[8],
            m[1] * m[5] - m[2] * m[4],
            m[5] * m[6] - m[3] * m[8],
            m[0] * m[8] - m[2] * m[6],
            m[2] * m[3] - m[0] * m[5],
            m[3] * m[7] - m[4] * m[6],
            m[1] * m[6] - m[0] * m[7],
            m[0] * m[4] - m[1] * m[3],
        ];
        let det = m[0] * inverse[0] + m[1] * inverse[3] + m[2] * inverse[6];
        for v in &mut inverse {
            *v /= det;
        }
        let n = m.map(|v| v / m[8]);
        let signed_unit = |v: f64| v == 0. || v == 1. || v == -1.;
        let exact = m[6] == 0.
            && m[7] == 0.
            && m[8] != 0.
            && [n[0], n[1], n[3], n[4]].into_iter().all(signed_unit)
            && n[0].abs() + n[1].abs() == 1.
            && n[3].abs() + n[4].abs() == 1.
            && n[0].abs() + n[3].abs() == 1.
            && n[1].abs() + n[4].abs() == 1.
            && n[2].fract() == 0.
            && n[5].fract() == 0.;
        Ok(Self {
            inverse,
            sampling,
            exact,
        })
    }
    pub(crate) fn point(&self, x: f64, y: f64) -> Result<Option<(f64, f64)>, CoreError> {
        project(&self.inverse, x, y)
            .map(|[x, y]| {
                if !x.is_finite()
                    || !y.is_finite()
                    || x.abs() > i64::MAX as f64 - 4.
                    || y.abs() > i64::MAX as f64 - 4.
                {
                    Err(CoreError::SizeOverflow)
                } else {
                    Ok((x, y))
                }
            })
            .transpose()
    }
    pub(crate) fn support(&self, x: f64, y: f64) -> Result<Option<Support>, CoreError> {
        let m = &self.inverse;
        let Some([sx, sy]) = project(m, x, y) else {
            return Ok(None);
        };
        if !sx.is_finite() || !sy.is_finite() {
            return Err(CoreError::NumericFailure);
        }
        if self.exact {
            let (x0, y0) = (integer(sx.floor())?, integer(sy.floor())?);
            return Ok(Some(Support {
                x0,
                y0,
                x1: x0 + 1,
                y1: y0 + 1,
                sx,
                sy,
                ax: 1.,
                ay: 1.,
            }));
        }
        let d = m[6] * x + m[7] * y + m[8];
        let ax = (((m[0] - sx * m[6]) / d).abs() + ((m[1] - sx * m[7]) / d).abs()).max(1.);
        let ay = (((m[3] - sy * m[6]) / d).abs() + ((m[4] - sy * m[7]) / d).abs()).max(1.);
        let radius = match self.sampling {
            Sampling::Nearest => 0.5,
            Sampling::Bilinear => 1.,
            Sampling::Lanczos3 => 3.,
        };
        let (x0, x1, y0, y1) = (
            integer((sx - radius * ax - 0.5).ceil())?,
            integer((sx + radius * ax - 0.5).floor())?
                .checked_add(1)
                .ok_or(CoreError::SizeOverflow)?,
            integer((sy - radius * ay - 0.5).ceil())?,
            integer((sy + radius * ay - 0.5).floor())?
                .checked_add(1)
                .ok_or(CoreError::SizeOverflow)?,
        );
        if (x1 - x0).checked_mul(y1 - y0).is_none() {
            return Err(CoreError::SizeOverflow);
        }
        Ok(Some(Support {
            x0,
            y0,
            x1,
            y1,
            sx,
            sy,
            ax,
            ay,
        }))
    }
    fn weight(&self, t: f64) -> f64 {
        match self.sampling {
            Sampling::Nearest => {
                if (-0.5..0.5).contains(&t) {
                    1.
                } else {
                    0.
                }
            }
            Sampling::Bilinear => (1. - t.abs()).max(0.),
            Sampling::Lanczos3 => {
                if t == 0. {
                    1.
                } else if t.abs() >= 3. {
                    0.
                } else {
                    let p = std::f64::consts::PI * t;
                    (p.sin() / p) * ((p / 3.).sin() / (p / 3.))
                }
            }
        }
    }
    pub(crate) fn pixel(
        &self,
        x: f64,
        y: f64,
        extent: RectI,
        cancel: &CancelToken,
        read: &mut impl FnMut(i64, i64) -> Result<[f32; 4], CoreError>,
    ) -> Result<[f32; 4], CoreError> {
        let Some(s) = self.support(x, y)? else {
            return Ok([0.; 4]);
        };
        let mut finite_read = |px, py| {
            if px < extent.x
                || py < extent.y
                || px >= extent.x + extent.width as i64
                || py >= extent.y + extent.height as i64
            {
                Ok([0.; 4])
            } else {
                read(px, py)
            }
        };
        if self.exact {
            return finite_read(s.x0, s.y0);
        }
        let mut sums = [Sum::default(); 5];
        for py in s.y0..s.y1 {
            cancel.check()?;
            let wy = self.weight((s.sy - (py as f64 + 0.5)) / s.ay);
            if wy == 0. {
                continue;
            }
            for px in s.x0..s.x1 {
                if (px - s.x0) % 256 == 0 {
                    cancel.check()?;
                }
                let w = wy * self.weight((s.sx - (px as f64 + 0.5)) / s.ax);
                if w == 0. {
                    continue;
                }
                sums[4].add(w);
                let p = finite_read(px, py)?;
                for k in 0..3 {
                    sums[k].add(w * p[3] as f64 * p[k] as f64);
                }
                sums[3].add(w * p[3] as f64);
            }
        }
        unpremultiply(std::array::from_fn(|k| sums[k].get()), sums[4].get())
    }
}

/// One output block, at most 256 pixels wide. The Gaussian ring retains
/// premultiplied f64 horizontal rows; it never rounds through an RGBA tile.
pub(crate) struct Evaluator<'a> {
    op: &'a Op,
    extent: RectI,
    block: RectI,
    mapping: Homography,
    canvas: &'a CanvasSpec,
    weights: Vec<f64>,
    ring: Vec<[f64; 4]>,
    row: Option<i64>,
    reconstruction: Option<Reconstruction>,
}
impl<'a> Evaluator<'a> {
    pub(crate) fn new(
        op: &'a Op,
        extent: RectI,
        block: RectI,
        mapping: Homography,
        canvas: &'a CanvasSpec,
    ) -> Result<Self, CoreError> {
        op.validate()?;
        if block.width > 256 {
            return Err(CoreError::InvalidParameter("spatial block width"));
        }
        let sigma = match op {
            Op::GaussianBlur { sigma_px } | Op::Unsharp { sigma_px, .. } => *sigma_px as f64,
            _ => 0.,
        };
        let mut weights = Vec::new();
        let mut ring = Vec::new();
        if sigma > 0. {
            let r = op.halo() as i64;
            weights = (-r..=r)
                .map(|i| (-(i * i) as f64 / (2. * sigma * sigma)).exp())
                .collect();
            let mut sum = Sum::default();
            for w in &weights {
                sum.add(*w);
            }
            let total = sum.get();
            for w in &mut weights {
                *w /= total;
            }
            ring = vec![[0.; 4]; weights.len() * block.width as usize];
        }
        let reconstruction = match op {
            Op::Resample {
                transform,
                sampling,
            } => Some(Reconstruction::new(*transform, *sampling)?),
            _ => None,
        };
        Ok(Self {
            op,
            extent,
            block,
            mapping,
            canvas,
            weights,
            ring,
            row: None,
            reconstruction,
        })
    }
    pub(crate) fn pixel(
        &mut self,
        x: i64,
        y: i64,
        cancel: &CancelToken,
        read: &mut impl FnMut(i64, i64) -> Result<[f32; 4], CoreError>,
    ) -> Result<[f32; 4], CoreError> {
        cancel.check()?;
        if let Some(r) = &self.reconstruction {
            return r.pixel(x as f64 + 0.5, y as f64 + 0.5, self.extent, cancel, read);
        }
        let center = read(x, y)?;
        match self.op {
            Op::GaussianBlur { sigma_px } if *sigma_px == 0. => Ok(center),
            Op::GaussianBlur { .. } | Op::Unsharp { .. } => {
                let radius = self.op.halo() as i64;
                let rows = self.weights.len() as i64;
                let width = self.block.width as usize;
                if self.row != Some(y) {
                    let first = if self.row == Some(y - 1) {
                        y + radius
                    } else {
                        y - radius
                    };
                    for ry in first..=y + radius {
                        cancel.check()?;
                        let slot = ry.rem_euclid(rows) as usize;
                        let py =
                            ry.clamp(self.extent.y, self.extent.y + self.extent.height as i64 - 1);
                        for bx in 0..width {
                            let px = self.block.x + bx as i64;
                            let mut sums = [Sum::default(); 4];
                            for dx in -radius..=radius {
                                if (dx + radius) % 128 == 0 {
                                    cancel.check()?;
                                }
                                let p = read(
                                    (px + dx).clamp(
                                        self.extent.x,
                                        self.extent.x + self.extent.width as i64 - 1,
                                    ),
                                    py,
                                )?;
                                let w = self.weights[(dx + radius) as usize];
                                for k in 0..3 {
                                    sums[k].add(w * p[3] as f64 * p[k] as f64);
                                }
                                sums[3].add(w * p[3] as f64);
                            }
                            self.ring[slot * width + bx] = sums.map(Sum::get);
                        }
                    }
                    self.row = Some(y);
                }
                let mut sum = [Sum::default(); 4];
                for dy in -radius..=radius {
                    let p = self.ring
                        [(y + dy).rem_euclid(rows) as usize * width + (x - self.block.x) as usize];
                    for k in 0..4 {
                        sum[k].add(self.weights[(dy + radius) as usize] * p[k]);
                    }
                }
                let sum = sum.map(Sum::get);
                if let Op::Unsharp {
                    amount, threshold, ..
                } = self.op
                {
                    if center[3] == 0. {
                        return Ok([0.; 4]);
                    }
                    let blur: [f64; 3] =
                        std::array::from_fn(|k| if sum[3] > 1e-8 { sum[k] / sum[3] } else { 0. });
                    let mut original_y = Sum::default();
                    let mut blurred_y = Sum::default();
                    for (k, w) in [0.2627, 0.6780, 0.0593].into_iter().enumerate() {
                        original_y.add(w * center[k] as f64);
                        blurred_y.add(w * blur[k]);
                    }
                    let delta = original_y.get() - blurred_y.get();
                    let mut out = center.map(f64::from);
                    if delta.abs() >= *threshold as f64 {
                        for k in 0..3 {
                            out[k] += *amount as f64 * (out[k] - blur[k]);
                        }
                    }
                    checked_pixel(out)
                } else {
                    unpremultiply(sum, 1.)
                }
            }
            Op::BilateralDenoise {
                spatial_px,
                range,
                strength,
            } => {
                if center[3] == 0. {
                    return Ok([0.; 4]);
                }
                let radius = self.op.halo() as i64;
                let mut sums = [Sum::default(); 4];
                let spatial = 2. * (*spatial_px as f64).powi(2);
                let range = 2. * (*range as f64).powi(2);
                for dy in -radius..=radius {
                    cancel.check()?;
                    for dx in -radius..=radius {
                        let p = read(
                            (x + dx)
                                .clamp(self.extent.x, self.extent.x + self.extent.width as i64 - 1),
                            (y + dy).clamp(
                                self.extent.y,
                                self.extent.y + self.extent.height as i64 - 1,
                            ),
                        )?;
                        if p[3] == 0. {
                            continue;
                        }
                        let mut distance = Sum::default();
                        for k in 0..3 {
                            distance.add((p[k] as f64 - center[k] as f64).powi(2));
                        }
                        let w = (-(dx * dx + dy * dy) as f64 / spatial - distance.get() / range)
                            .exp()
                            * p[3] as f64;
                        for k in 0..3 {
                            sums[k].add(w * p[k] as f64);
                        }
                        sums[3].add(w);
                    }
                }
                let denominator = sums[3].get();
                let mut out = center.map(f64::from);
                for k in 0..3 {
                    let filtered = if denominator > 1e-8 {
                        sums[k].get() / denominator
                    } else {
                        0.
                    };
                    out[k] += *strength as f64 * (filtered - out[k]);
                }
                checked_pixel(out)
            }
            Op::Vignette {
                center: origin,
                radii,
                softness,
                ev,
            } => {
                if center[3] == 0. {
                    return Ok([0.; 4]);
                }
                let q = project(self.mapping.matrix(), x as f64 + 0.5, y as f64 + 0.5)
                    .ok_or(CoreError::NumericFailure)?;
                let d = (((q[0] / self.canvas.width as f64 - origin[0] as f64) / radii[0] as f64)
                    .powi(2)
                    + ((q[1] / self.canvas.height as f64 - origin[1] as f64) / radii[1] as f64)
                        .powi(2))
                .sqrt();
                let t = ((d - (1. - *softness as f64)) / *softness as f64).clamp(0., 1.);
                let gain = 2f64.powf(*ev as f64 * t * t * (3. - 2. * t));
                checked_pixel([
                    center[0] as f64 * gain,
                    center[1] as f64 * gain,
                    center[2] as f64 * gain,
                    center[3] as f64,
                ])
            }
            _ => Err(CoreError::InvalidParameter("spatial operation")),
        }
    }
}
