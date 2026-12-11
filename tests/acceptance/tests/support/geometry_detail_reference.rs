//! T019 independent, small monolithic oracle. Only typed operation parameters
//! are shared with the product. No production colour/spatial/kernel helpers.
use visualysium_core::ops::{OperationKind as Op, Sampling};

#[derive(Clone, Debug)]
pub struct Image {
    pub w: usize,
    pub h: usize,
    pub p: Vec<[f32; 4]>,
}
impl Image {
    pub fn packed(&self) -> Vec<f32> {
        self.p.iter().flatten().copied().collect()
    }
    pub fn at(&self, x: i64, y: i64, clamp: bool) -> [f64; 4] {
        let (x, y) = if clamp {
            (x.clamp(0, self.w as i64 - 1), y.clamp(0, self.h as i64 - 1))
        } else if x < 0 || y < 0 || x >= self.w as i64 || y >= self.h as i64 {
            return [0.; 4];
        } else {
            (x, y)
        };
        self.p[y as usize * self.w + x as usize].map(f64::from)
    }
}
pub const ID: [f64; 9] = [1., 0., 0., 0., 1., 0., 0., 0., 1.];
pub fn multiply(a: [f64; 9], b: [f64; 9]) -> [f64; 9] {
    std::array::from_fn(|i| (0..3).map(|k| a[i / 3 * 3 + k] * b[k * 3 + i % 3]).sum())
}
pub fn inverse(a: [f64; 9]) -> [f64; 9] {
    // General minors and adjugate, evaluated in f64.
    let cof: [f64; 9] = std::array::from_fn(|i| {
        let r: Vec<_> = (0..3).filter(|r| *r != i / 3).collect();
        let c: Vec<_> = (0..3).filter(|c| *c != i % 3).collect();
        let minor =
            a[r[0] * 3 + c[0]] * a[r[1] * 3 + c[1]] - a[r[0] * 3 + c[1]] * a[r[1] * 3 + c[0]];
        minor * if (i / 3 + i % 3) % 2 == 0 { 1. } else { -1. }
    });
    let d: f64 = (0..3).map(|c| a[c] * cof[c]).sum();
    assert!(d.abs() > 1e-10);
    std::array::from_fn(|i| cof[i % 3 * 3 + i / 3] / d)
}
pub fn point(m: [f64; 9], x: f64, y: f64) -> [f64; 2] {
    let z = m[6] * x + m[7] * y + m[8];
    [
        (m[0] * x + m[1] * y + m[2]) / z,
        (m[3] * x + m[4] * y + m[5]) / z,
    ]
}
fn kernel(mode: Sampling, x: f64) -> f64 {
    match mode {
        Sampling::Nearest => f64::from((-0.5..0.5).contains(&x)),
        Sampling::Bilinear => (1. - x.abs()).max(0.),
        Sampling::Lanczos3 if x == 0. => 1.,
        Sampling::Lanczos3 if x.abs() >= 3. => 0.,
        Sampling::Lanczos3 => {
            let t = x * std::f64::consts::PI;
            t.sin() / t * (t / 3.).sin() / (t / 3.)
        }
    }
}
fn lattice(m: [f64; 9]) -> bool {
    if m[6] != 0. || m[7] != 0. || m[8] == 0. {
        return false;
    }
    let n = m.map(|v| v / m[8]);
    n[2].fract() == 0.
        && n[5].fract() == 0.
        && [0, 1, 3, 4].iter().all(|i| [0., -1., 1.].contains(&n[*i]))
        && n[0].abs() + n[1].abs() == 1.
        && n[3].abs() + n[4].abs() == 1.
        && n[0].abs() + n[3].abs() == 1.
}
fn from_premult(s: [f64; 4], norm: f64) -> [f32; 4] {
    let a = (s[3] / norm).clamp(0., 1.);
    if a <= 1e-8 {
        [0.; 4]
    } else {
        [
            (s[0] / norm / a) as f32,
            (s[1] / norm / a) as f32,
            (s[2] / norm / a) as f32,
            a as f32,
        ]
    }
}
pub fn resample(f: &Image, forward: [f64; 9], mode: Sampling, w: usize, h: usize) -> Image {
    let m = inverse(forward);
    let mut out = Image {
        w,
        h,
        p: Vec::with_capacity(w * h),
    };
    for y in 0..h {
        for x in 0..w {
            let (px, py) = (x as f64 + 0.5, y as f64 + 0.5);
            let z = m[6] * px + m[7] * py + m[8];
            if z == 0. {
                out.p.push([0.; 4]);
                continue;
            }
            let s = point(m, px, py);
            if lattice(forward) {
                out.p.push(
                    f.at(s[0].floor() as i64, s[1].floor() as i64, false)
                        .map(|v| v as f32),
                );
                continue;
            }
            // Quotient-rule inverse Jacobian at this global output center.
            let ax = (((m[0] - s[0] * m[6]) / z).abs() + ((m[1] - s[0] * m[7]) / z).abs()).max(1.);
            let ay = (((m[3] - s[1] * m[6]) / z).abs() + ((m[4] - s[1] * m[7]) / z).abs()).max(1.);
            if matches!(mode, Sampling::Nearest) && ax == 1. && ay == 1. {
                let p = f.at(s[0].floor() as i64, s[1].floor() as i64, false);
                out.p.push(if p[3] > 1e-8 {
                    p.map(|v| v as f32)
                } else {
                    [0.; 4]
                });
                continue;
            }
            let r = match mode {
                Sampling::Nearest => 0.5,
                Sampling::Bilinear => 1.,
                Sampling::Lanczos3 => 3.,
            };
            let mut sum = [0.; 4];
            let mut total = 0.;
            for j in (s[1] - r * ay - 0.5).floor() as i64..=(s[1] + r * ay).ceil() as i64 {
                for i in (s[0] - r * ax - 0.5).floor() as i64..=(s[0] + r * ax).ceil() as i64 {
                    let weight = kernel(mode, (s[0] - i as f64 - 0.5) / ax)
                        * kernel(mode, (s[1] - j as f64 - 0.5) / ay);
                    total += weight;
                    let p = f.at(i, j, false);
                    for k in 0..3 {
                        sum[k] += weight * p[k] * p[3];
                    }
                    sum[3] += weight * p[3];
                }
            }
            assert!(total.is_finite() && total.abs() > 1e-15);
            out.p.push(from_premult(sum, total));
        }
    }
    out
}
fn gaussian_at(f: &Image, x: i64, y: i64, sigma: f64) -> [f64; 4] {
    let r = (3. * sigma).ceil() as i64;
    let weights: Vec<f64> = (-r..=r)
        .map(|i| (-(i * i) as f64 / (2. * sigma * sigma)).exp())
        .collect();
    let norm: f64 = weights.iter().sum();
    let mut s = [0.; 4];
    // Direct 2D convolution, deliberately no production separable ring routine.
    for (j, wy) in (-r..=r).zip(&weights) {
        for (i, wx) in (-r..=r).zip(&weights) {
            let p = f.at(x + i, y + j, true);
            let w = wx * wy / (norm * norm);
            for k in 0..3 {
                s[k] += w * p[k] * p[3];
            }
            s[3] += w * p[3];
        }
    }
    s
}
pub fn operation(f: &Image, op: &Op, placement: [f64; 9], canvas: [usize; 2]) -> Image {
    if let Op::Resample {
        transform,
        sampling,
    } = op
    {
        return resample(f, *transform.matrix(), *sampling, f.w, f.h);
    }
    if matches!(op, Op::GaussianBlur { sigma_px: 0. }) {
        return f.clone();
    }
    let mut result = f.clone();
    for y in 0..f.h {
        for x in 0..f.w {
            let p = f.at(x as i64, y as i64, true);
            let mut c = p;
            match op {
                Op::Exposure { ev } => {
                    for v in &mut c[..3] {
                        *v *= 2f64.powf(*ev as f64);
                    }
                }
                Op::GaussianBlur { sigma_px } => {
                    result.p[y * f.w + x] =
                        from_premult(gaussian_at(f, x as i64, y as i64, *sigma_px as f64), 1.);
                    continue;
                }
                Op::Unsharp {
                    amount,
                    sigma_px,
                    threshold,
                } => {
                    let b = gaussian_at(f, x as i64, y as i64, *sigma_px as f64);
                    let colour: [f64; 3] =
                        std::array::from_fn(|k| if b[3] > 1e-8 { b[k] / b[3] } else { 0. });
                    let delta = 0.2627 * (p[0] - colour[0])
                        + 0.6780 * (p[1] - colour[1])
                        + 0.0593 * (p[2] - colour[2]);
                    if delta.abs() >= *threshold as f64 {
                        for k in 0..3 {
                            c[k] += *amount as f64 * (p[k] - colour[k]);
                        }
                    }
                }
                Op::BilateralDenoise {
                    spatial_px,
                    range,
                    strength,
                } => {
                    let r = (3. * *spatial_px as f64).ceil() as i64;
                    let mut sum = [0.; 4];
                    if p[3] > 0. {
                        for dy in -r..=r {
                            for dx in -r..=r {
                                let a = f.at(x as i64 + dx, y as i64 + dy, true);
                                if a[3] == 0. {
                                    continue;
                                }
                                let distance: f64 = (0..3).map(|k| (p[k] - a[k]).powi(2)).sum();
                                let w = (-(dx * dx + dy * dy) as f64
                                    / (2. * (*spatial_px as f64).powi(2))
                                    - distance / (2. * (*range as f64).powi(2)))
                                .exp()
                                    * a[3];
                                for k in 0..3 {
                                    sum[k] += w * a[k];
                                }
                                sum[3] += w;
                            }
                        }
                    }
                    for k in 0..3 {
                        let b = if sum[3] > 1e-8 { sum[k] / sum[3] } else { 0. };
                        c[k] += *strength as f64 * (b - p[k]);
                    }
                }
                Op::Vignette {
                    center,
                    radii,
                    softness,
                    ev,
                } => {
                    let q = point(placement, x as f64 + 0.5, y as f64 + 0.5);
                    let d = ((q[0] / canvas[0] as f64 - center[0] as f64) / radii[0] as f64)
                        .hypot((q[1] / canvas[1] as f64 - center[1] as f64) / radii[1] as f64);
                    let t = ((d - (1. - *softness as f64)) / *softness as f64).clamp(0., 1.);
                    let gain = 2f64.powf(*ev as f64 * t * t * (3. - 2. * t));
                    for v in &mut c[..3] {
                        *v *= gain;
                    }
                }
                _ => panic!("unowned reference operation {}", op.tag()),
            }
            // Detail preserves positive center alpha, including <=1e-8.
            if c[3] == 0. && !matches!(op, Op::Exposure { .. }) {
                c = [0.; 4];
            }
            result.p[y * f.w + x] = c.map(|v| v as f32);
        }
    }
    result
}
pub fn stack(f: &Image, ops: &[Op], placement: [f64; 9], canvas: [usize; 2]) -> Image {
    ops.iter()
        .fold(f.clone(), |f, op| operation(&f, op, placement, canvas))
}
pub fn mip(f: &Image) -> Image {
    let (w, h) = (f.w.div_ceil(2), f.h.div_ceil(2));
    let mut p = vec![];
    for y in 0..h {
        for x in 0..w {
            let mut sum = [0.; 4];
            let mut n = 0.;
            for j in y * 2..(y * 2 + 2).min(f.h) {
                for i in x * 2..(x * 2 + 2).min(f.w) {
                    let a = f.at(i as i64, j as i64, false);
                    for k in 0..3 {
                        sum[k] += a[k] * a[3];
                    }
                    sum[3] += a[3];
                    n += 1.;
                }
            }
            p.push(from_premult(sum, n));
        }
    }
    Image { w, h, p }
}

/// Area of represented original pixels, including odd edges, is propagated
/// through each f32 mip boundary rather than averaging mip cells uniformly.
pub fn next_mip(f: &Image, original: [usize; 2], level: u32) -> Image {
    let (w, h) = (f.w.div_ceil(2), f.h.div_ceil(2));
    let scale = 1usize << level;
    let mut p = vec![];
    for y in 0..h {
        for x in 0..w {
            let mut sum = [0.; 4];
            let mut area = 0.;
            for j in y * 2..(y * 2 + 2).min(f.h) {
                for i in x * 2..(x * 2 + 2).min(f.w) {
                    let weight = ((original[0] - i * scale).min(scale)
                        * (original[1] - j * scale).min(scale))
                        as f64;
                    let a = f.at(i as i64, j as i64, false);
                    for k in 0..3 {
                        sum[k] += a[k] * a[3] * weight;
                    }
                    sum[3] += a[3] * weight;
                    area += weight;
                }
            }
            p.push(from_premult(sum, area));
        }
    }
    Image { w, h, p }
}

/// Required in-domain source tile coordinates for the contract's taps.
/// Conservative extra planner dependencies are permitted by the design.
pub fn required_tiles(
    source: [usize; 2],
    forward: [f64; 9],
    mode: Sampling,
    bounds: [usize; 4],
) -> std::collections::BTreeSet<(u32, u32)> {
    let m = inverse(forward);
    let mut result = std::collections::BTreeSet::new();
    for y in bounds[1]..bounds[1] + bounds[3] {
        for x in bounds[0]..bounds[0] + bounds[2] {
            let (x, y) = (x as f64 + 0.5, y as f64 + 0.5);
            let z = m[6] * x + m[7] * y + m[8];
            if z == 0. {
                continue;
            }
            let p = point(m, x, y);
            let ax = (((m[0] - p[0] * m[6]) / z).abs() + ((m[1] - p[0] * m[7]) / z).abs()).max(1.);
            let ay = (((m[3] - p[1] * m[6]) / z).abs() + ((m[4] - p[1] * m[7]) / z).abs()).max(1.);
            let r = match mode {
                Sampling::Nearest => 0.5,
                Sampling::Bilinear => 1.,
                Sampling::Lanczos3 => 3.,
            };
            for j in (p[1] - r * ay - 0.5).floor() as i64..=(p[1] + r * ay).ceil() as i64 {
                for i in (p[0] - r * ax - 0.5).floor() as i64..=(p[0] + r * ax).ceil() as i64 {
                    if i >= 0
                        && j >= 0
                        && i < source[0] as i64
                        && j < source[1] as i64
                        && kernel(mode, (p[0] - i as f64 - 0.5) / ax) != 0.
                        && kernel(mode, (p[1] - j as f64 - 0.5) / ay) != 0.
                    {
                        result.insert((i as u32 / 256, j as u32 / 256));
                    }
                }
            }
        }
    }
    result
}
