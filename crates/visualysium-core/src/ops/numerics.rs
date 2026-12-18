//! Algorithm version 1 pointwise CPU reference. All intermediates are f64;
//! conversion to finite f32 happens only at the pixel boundary.
use super::{Curve, LevelChannel, LutDomain, OperationKind};
use crate::CoreError;
use std::sync::OnceLock;

type Matrix = [[f64; 3]; 3];
fn mv(m: Matrix, v: [f64; 3]) -> [f64; 3] {
    m.map(|r| r[0] * v[0] + r[1] * v[1] + r[2] * v[2])
}
fn mm(a: Matrix, b: Matrix) -> Matrix {
    std::array::from_fn(|i| std::array::from_fn(|j| (0..3).map(|k| a[i][k] * b[k][j]).sum()))
}
fn inverse(m: Matrix) -> Matrix {
    let [a, b, c] = m;
    let cof = [
        [
            b[1] * c[2] - b[2] * c[1],
            b[2] * c[0] - b[0] * c[2],
            b[0] * c[1] - b[1] * c[0],
        ],
        [
            c[1] * a[2] - c[2] * a[1],
            c[2] * a[0] - c[0] * a[2],
            c[0] * a[1] - c[1] * a[0],
        ],
        [
            a[1] * b[2] - a[2] * b[1],
            a[2] * b[0] - a[0] * b[2],
            a[0] * b[1] - a[1] * b[0],
        ],
    ];
    let det = a[0] * cof[0][0] + a[1] * cof[0][1] + a[2] * cof[0][2];
    std::array::from_fn(|i| std::array::from_fn(|j| cof[j][i] / det))
}
fn xyz(x: f64, y: f64) -> [f64; 3] {
    [x / y, 1., (1. - x - y) / y]
}
fn primaries(xy: [[f64; 2]; 3]) -> Matrix {
    let cols = xy.map(|[x, y]| xyz(x, y));
    let m = std::array::from_fn(|i| std::array::from_fn(|j| cols[j][i]));
    let s = mv(inverse(m), xyz(0.3127, 0.3290));
    std::array::from_fn(|i| std::array::from_fn(|j| m[i][j] * s[j]))
}
struct Spaces {
    working_xyz: Matrix,
    xyz_working: Matrix,
    working_display: Matrix,
    display_working: Matrix,
}
fn spaces() -> &'static Spaces {
    static SPACES: OnceLock<Spaces> = OnceLock::new();
    SPACES.get_or_init(|| {
        let w = primaries([[0.708, 0.292], [0.170, 0.797], [0.131, 0.046]]);
        let d = primaries([[0.64, 0.33], [0.30, 0.60], [0.15, 0.06]]);
        Spaces {
            working_xyz: w,
            xyz_working: inverse(w),
            working_display: mm(inverse(d), w),
            display_working: mm(inverse(w), d),
        }
    })
}
fn encode(v: f64) -> f64 {
    v.signum()
        * if v.abs() <= 0.0031308 {
            12.92 * v.abs()
        } else {
            1.055 * v.abs().powf(1. / 2.4) - 0.055
        }
}
fn decode(v: f64) -> f64 {
    v.signum()
        * if v.abs() <= 0.04045 {
            v.abs() / 12.92
        } else {
            ((v.abs() + 0.055) / 1.055).powf(2.4)
        }
}
pub(super) fn display(c: [f64; 3]) -> [f64; 3] {
    mv(spaces().working_display, c).map(encode)
}
pub(super) fn working(d: [f64; 3]) -> [f64; 3] {
    mv(spaces().display_working, d.map(decode))
}
fn luma(c: [f64; 3], weights: [f64; 3]) -> f64 {
    c.into_iter().zip(weights).map(|(v, w)| v * w).sum()
}
fn smooth(a: f64, b: f64, v: f64) -> f64 {
    let t = ((v - a) / (b - a)).clamp(0., 1.);
    t * t * (3. - 2. * t)
}
fn weights(c: [f64; 3]) -> [f64; 3] {
    let q = encode(luma(c, [0.2627, 0.6780, 0.0593]).max(0.)).clamp(0., 1.);
    [1., 1. - smooth(0.15, 0.65, q), smooth(0.35, 0.85, q)]
}
fn power(v: f64, gamma: f64) -> f64 {
    v.signum() * v.abs().powf(1. / gamma)
}
fn level(v: f64, l: &LevelChannel) -> f64 {
    let v = (v - f64::from(l.input_black)) / (f64::from(l.input_white) - f64::from(l.input_black));
    f64::from(l.output_black)
        + power(v, f64::from(l.gamma)) * (f64::from(l.output_white) - f64::from(l.output_black))
}
fn locus(t: f64) -> [f64; 2] {
    let x = if t <= 4000. {
        -0.2661239e9 / t.powi(3) - 0.2343580e6 / t.powi(2) + 0.8776956e3 / t + 0.179910
    } else {
        -3.0258469e9 / t.powi(3) + 2.1070379e6 / t.powi(2) + 0.2226347e3 / t + 0.240390
    };
    let y = if t <= 2222. {
        -1.1063814 * x.powi(3) - 1.34811020 * x.powi(2) + 2.18555832 * x - 0.20219683
    } else if t <= 4000. {
        -0.9549476 * x.powi(3) - 1.37418593 * x.powi(2) + 2.09137015 * x - 0.16748867
    } else {
        3.0817580 * x.powi(3) - 5.87338670 * x.powi(2) + 3.75112997 * x - 0.37001483
    };
    let den = -2. * x + 12. * y + 3.;
    [4. * x / den, 6. * y / den]
}
pub(super) fn white(t: f64, tint: f64) -> Result<[f64; 3], CoreError> {
    let [u, v] = locus(t);
    let before = locus(t - 1.);
    let after = locus(t + 1.);
    let tangent = [after[0] - before[0], after[1] - before[1]];
    let length = tangent[0].hypot(tangent[1]);
    let sign = if tangent[0] < 0. { -1. } else { 1. };
    let u = u - tint * sign * tangent[1] / length;
    let v = v + tint * sign * tangent[0] / length;
    let den = 2. * u - 8. * v + 4.;
    let x = 3. * u / den;
    let y = 2. * v / den;
    if !x.is_finite() || !y.is_finite() || x <= 0. || y <= 0. || x + y >= 1. {
        return Err(CoreError::InvalidParameter("TemperatureTint"));
    }
    Ok(xyz(x, y))
}
fn temperature(t: f32, tint: f32, baseline: f32, baseline_tint: f32) -> Result<Matrix, CoreError> {
    let cone = [
        [0.8951, 0.2664, -0.1614],
        [-0.7502, 1.7135, 0.0367],
        [0.0389, -0.0685, 1.0296],
    ];
    // M(T,t) * inverse(M(baseline)) cancels the shared D65 cone factors.
    let source = mv(cone, white(t as f64, tint as f64)?);
    let base = mv(cone, white(baseline as f64, baseline_tint as f64)?);
    let ratio = std::array::from_fn::<_, 3, _>(|i| base[i] / source[i]);
    let adapted = std::array::from_fn(|i| std::array::from_fn(|j| ratio[i] * cone[i][j]));
    Ok(mm(
        spaces().xyz_working,
        mm(inverse(cone), mm(adapted, spaces().working_xyz)),
    ))
}

pub fn temperature_matrix(
    kelvin: f32,
    tint: f32,
    baseline_kelvin: f32,
    baseline_tint: f32,
) -> Result<[[f32; 3]; 3], CoreError> {
    if kelvin == baseline_kelvin && tint == baseline_tint {
        return Ok([[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]]);
    }
    let m = temperature(kelvin, tint, baseline_kelvin, baseline_tint)?;
    Ok(m.map(|row| row.map(|v| v as f32)))
}

pub fn curve_spline_table(curve: &Curve) -> (Vec<[f32; 2]>, Vec<f32>) {
    let s = Spline::new(curve);
    (
        s.nodes.iter().map(|n| [n[0] as f32, n[1] as f32]).collect(),
        s.slopes.iter().map(|&v| v as f32).collect(),
    )
}

pub(crate) struct Spline {
    nodes: Vec<[f64; 2]>,
    slopes: Vec<f64>,
}
impl Spline {
    pub(crate) fn new(curve: &Curve) -> Self {
        let nodes: Vec<_> = curve.nodes.iter().map(|p| p.map(f64::from)).collect();
        let secants: Vec<_> = nodes
            .windows(2)
            .map(|p| (p[1][1] - p[0][1]) / (p[1][0] - p[0][0]))
            .collect();
        // Deterministic Fritsch–Carlson: endpoint secants, arithmetic interior
        // means, zero at reversals/flat intervals, then left-to-right radius-3
        // limiting. This is deliberately not the weighted-harmonic PCHIP rule.
        let mut slopes = vec![secants[0]];
        slopes.extend(secants.windows(2).map(|d| {
            if d[0] * d[1] <= 0. {
                0.
            } else {
                (d[0] + d[1]) / 2.
            }
        }));
        slopes.push(*secants.last().expect("validated curve"));
        for (i, &d) in secants.iter().enumerate() {
            if d == 0. {
                slopes[i] = 0.;
                slopes[i + 1] = 0.;
            } else {
                let a = slopes[i] / d;
                let b = slopes[i + 1] / d;
                let norm = a.hypot(b);
                if norm > 3. {
                    let tau = 3. / norm;
                    slopes[i] = tau * a * d;
                    slopes[i + 1] = tau * b * d;
                }
            }
        }
        Self { nodes, slopes }
    }
    pub(crate) fn at(&self, v: f64) -> f64 {
        let last = self.nodes.len() - 1;
        if v <= self.nodes[0][0] {
            return self.nodes[0][1] + (v - self.nodes[0][0]) * self.slopes[0];
        }
        if v >= self.nodes[last][0] {
            return self.nodes[last][1] + (v - self.nodes[last][0]) * self.slopes[last];
        }
        let i = self.nodes.partition_point(|p| p[0] <= v) - 1;
        let [x, y] = self.nodes[i];
        let [end_x, end_y] = self.nodes[i + 1];
        let h = end_x - x;
        let t = (v - x) / h;
        let t2 = t * t;
        let t3 = t2 * t;
        (2. * t3 - 3. * t2 + 1.) * y
            + (t3 - 2. * t2 + t) * h * self.slopes[i]
            + (-2. * t3 + 3. * t2) * end_y
            + (t3 - t2) * h * self.slopes[i + 1]
    }
}
fn cell(v: f64, count: usize) -> (usize, f64) {
    let scaled = v * (count - 1) as f64;
    let base = scaled.floor().clamp(0., (count - 2) as f64) as usize;
    (base, scaled - base as f64)
}
fn lut(
    mut c: [f64; 3],
    edge: usize,
    shaper: Option<&[[f32; 3]]>,
    entries: &[[f32; 3]],
    min: [f32; 3],
    max: [f32; 3],
) -> [f64; 3] {
    c = std::array::from_fn(|i| {
        (c[i] - f64::from(min[i])) / (f64::from(max[i]) - f64::from(min[i]))
    });
    if let Some(table) = shaper {
        c = std::array::from_fn(|i| {
            let (base, f) = cell(c[i], table.len());
            f64::from(table[base][i])
                + f * (f64::from(table[base + 1][i]) - f64::from(table[base][i]))
        });
    }
    let cells = c.map(|v| cell(v, edge));
    let mut p = cells.map(|(base, _)| base);
    let mut axes = [0, 1, 2];
    // Stable sorting fixes equal-coordinate boundaries deterministically.
    axes.sort_by(|&a, &b| cells[b].1.total_cmp(&cells[a].1));
    // .cube entries: red varies fastest, followed by green, then blue.
    let at = |p: [usize; 3]| entries[(p[2] * edge + p[1]) * edge + p[0]].map(f64::from);
    let mut previous = at(p);
    let mut out = previous;
    let mut correction = [0.; 3];
    for axis in axes {
        p[axis] += 1;
        let next = at(p);
        for i in 0..3 {
            let term = cells[axis].1 * (next[i] - previous[i]);
            // Neumaier summation retains a small affine offset when extended
            // coordinates produce large, cancelling tetrahedral increments.
            let sum = out[i] + term;
            correction[i] += if out[i].abs() >= term.abs() {
                (out[i] - sum) + term
            } else {
                (term - sum) + out[i]
            };
            out[i] = sum;
        }
        previous = next;
    }
    std::array::from_fn(|i| out[i] + correction[i])
}

pub(crate) struct Prepared<'a> {
    kind: &'a OperationKind,
    matrix: Option<Matrix>,
    curves: Vec<Spline>,
}
impl<'a> Prepared<'a> {
    pub(crate) fn scratch_bytes(kind: &OperationKind) -> usize {
        // Twelve splines, at most 64 f64 xy pairs + slopes each, including
        // Vec growth and headers. Other pointwise kernels use stack storage.
        if matches!(kind, OperationKind::Curves { .. }) {
            32 * 1024
        } else {
            0
        }
    }
    pub(crate) fn new(kind: &'a OperationKind) -> Result<Self, CoreError> {
        kind.validate()?;
        let mut result = Self {
            kind,
            matrix: None,
            curves: vec![],
        };
        match kind {
            OperationKind::TemperatureTint {
                kelvin,
                tint,
                baseline_kelvin,
                baseline_tint,
            } => {
                if kelvin != baseline_kelvin || tint != baseline_tint {
                    result.matrix = Some(temperature(
                        *kelvin,
                        *tint,
                        *baseline_kelvin,
                        *baseline_tint,
                    )?);
                }
            }
            OperationKind::Curves { scopes } => {
                result.curves = scopes.iter().flatten().map(Spline::new).collect();
            }
            OperationKind::GaussianBlur { .. }
            | OperationKind::Unsharp { .. }
            | OperationKind::BilateralDenoise { .. }
            | OperationKind::Vignette { .. }
            | OperationKind::Resample { .. } => {
                return Err(CoreError::UnsupportedAlgorithm {
                    tag: kind.tag(),
                    version: 1,
                })
            }
            _ => {}
        }
        Ok(result)
    }
    pub(crate) fn pixel(&self, p: [f32; 4]) -> Result<[f32; 4], CoreError> {
        let c = [p[0] as f64, p[1] as f64, p[2] as f64];
        use OperationKind::*;
        let out = match self.kind {
            Exposure { ev } => c.map(|v| v * f64::from(*ev).exp2()),
            BlackWhite { black, white } => {
                c.map(|v| (v - f64::from(*black)) / (f64::from(*white) - f64::from(*black)))
            }
            ShadowHighlight {
                shadow_ev,
                highlight_ev,
            } => {
                let w = weights(c);
                c.map(|v| {
                    v * (f64::from(*shadow_ev) * w[1] + f64::from(*highlight_ev) * w[2]).exp2()
                })
            }
            TemperatureTint { .. } => self.matrix.map_or(c, |m| mv(m, c)),
            RgbGain { gains } => std::array::from_fn(|i| c[i] * f64::from(gains[i])),
            CubeLut {
                edge,
                shaper,
                entries,
                min,
                max,
                domain,
            } => {
                let d = match domain {
                    LutDomain::LinearWorking => c,
                    LutDomain::ExtendedDisplay => display(c),
                };
                let out = lut(
                    d,
                    usize::from(*edge),
                    shaper.as_deref(),
                    entries,
                    *min,
                    *max,
                );
                match domain {
                    LutDomain::LinearWorking => out,
                    LutDomain::ExtendedDisplay => working(out),
                }
            }
            _ => {
                let mut d = display(c);
                match self.kind {
                    Brightness { amount } => d = d.map(|v| v + f64::from(*amount)),
                    Contrast { gain } => d = d.map(|v| 0.5 + f64::from(*gain) * (v - 0.5)),
                    Gamma { gamma } => d = d.map(|v| power(v, f64::from(*gamma))),
                    HueSaturation {
                        degrees,
                        saturation,
                    } => {
                        let hi = d.into_iter().fold(f64::NEG_INFINITY, f64::max);
                        let lo = d.into_iter().fold(f64::INFINITY, f64::min);
                        let chroma = hi - lo;
                        let hue = if chroma == 0. {
                            0.
                        } else if hi == d[0] {
                            (d[1] - d[2]) / chroma
                        } else if hi == d[1] {
                            (d[2] - d[0]) / chroma + 2.
                        } else {
                            (d[0] - d[1]) / chroma + 4.
                        };
                        let h = (hue + f64::from(*degrees) / 60.).rem_euclid(6.);
                        let chroma = chroma * f64::from(*saturation);
                        let x = chroma * (1. - (h.rem_euclid(2.) - 1.).abs());
                        let rgb = match h as u8 {
                            0 => [chroma, x, 0.],
                            1 => [x, chroma, 0.],
                            2 => [0., chroma, x],
                            3 => [0., x, chroma],
                            4 => [x, 0., chroma],
                            _ => [chroma, 0., x],
                        };
                        d = rgb.map(|v| v + hi - chroma);
                    }
                    Vibrance { amount } => {
                        let chroma = d.into_iter().fold(f64::NEG_INFINITY, f64::max)
                            - d.into_iter().fold(f64::INFINITY, f64::min);
                        let gain = 1. + f64::from(*amount) * (1. - chroma.clamp(0., 1.));
                        let y = luma(d, [0.2126, 0.7152, 0.0722]);
                        d = d.map(|v| y + gain * (v - y));
                    }
                    Levels { channels } => {
                        d = std::array::from_fn(|i| {
                            level(level(d[i], &channels[0]), &channels[i + 1])
                        });
                    }
                    Curves { .. } => {
                        let w = weights(c);
                        for (scope, &weight) in w.iter().enumerate() {
                            let before = d;
                            let curves = &self.curves[scope * 4..scope * 4 + 4];
                            let y = luma(d, [0.2126, 0.7152, 0.0722]);
                            let delta = curves[0].at(y) - y;
                            d = d.map(|v| v + delta);
                            for i in 0..3 {
                                d[i] = curves[i + 1].at(d[i]);
                            }
                            d = match weight {
                                0. => before,
                                1. => d,
                                _ => std::array::from_fn(|i| {
                                    (1. - weight) * before[i] + weight * d[i]
                                }),
                            };
                        }
                    }
                    _ => unreachable!("prepared supported pointwise operation"),
                }
                working(d)
            }
        };
        let rgb = out.map(|v| v as f32);
        if rgb.iter().any(|v| !v.is_finite()) {
            return Err(CoreError::NumericFailure);
        }
        Ok([rgb[0], rgb[1], rgb[2], p[3]])
    }
}
