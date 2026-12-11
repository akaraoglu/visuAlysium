//! Independent contract equations. Only public parameter types are shared with
//! Core. All arithmetic here is f64; RGB/XYZ comes from the accepted xy values.
use visualysium_core::ops::{Curve, LevelChannel, LutDomain, OperationKind as Op};
pub type Rgb = [f64; 3];
type Matrix = [[f64; 3]; 3];
pub fn dot(a: Rgb, b: Rgb) -> f64 {
    (0..3).map(|i| a[i] * b[i]).sum()
}
pub fn mv(m: Matrix, v: Rgb) -> Rgb {
    m.map(|r| dot(r, v))
}
// Pivoted row reduction, independent of the production adjugate inverse.
pub fn solve(m: Matrix, v: Rgb) -> Rgb {
    let mut a: [[f64; 4]; 3] = std::array::from_fn(|i| [m[i][0], m[i][1], m[i][2], v[i]]);
    for col in 0..3 {
        let pivot = (col..3)
            .max_by(|&i, &j| a[i][col].abs().total_cmp(&a[j][col].abs()))
            .unwrap();
        a.swap(col, pivot);
        let scale = a[col][col];
        for x in &mut a[col] {
            *x /= scale;
        }
        let row = a[col];
        for (i, r) in a.iter_mut().enumerate() {
            if i != col {
                let k = r[col];
                for j in 0..4 {
                    r[j] -= k * row[j];
                }
            }
        }
    }
    [a[0][3], a[1][3], a[2][3]]
}
pub fn xyz(working: bool) -> Matrix {
    let xy = if working {
        [[0.708, 0.292], [0.170, 0.797], [0.131, 0.046]]
    } else {
        [[0.64, 0.33], [0.30, 0.60], [0.15, 0.06]]
    };
    let p: Matrix = std::array::from_fn(|r| {
        std::array::from_fn(|c| match r {
            0 => xy[c][0] / xy[c][1],
            1 => 1.,
            _ => (1. - xy[c][0] - xy[c][1]) / xy[c][1],
        })
    });
    let s = solve(p, [0.3127 / 0.3290, 1., (1. - 0.3127 - 0.3290) / 0.3290]);
    std::array::from_fn(|r| std::array::from_fn(|c| p[r][c] * s[c]))
}
pub fn encode(x: f64) -> f64 {
    x.signum()
        * if x.abs() <= 0.0031308 {
            12.92 * x.abs()
        } else {
            1.055 * x.abs().powf(1. / 2.4) - 0.055
        }
}
pub fn decode(x: f64) -> f64 {
    x.signum()
        * if x.abs() <= 0.04045 {
            x.abs() / 12.92
        } else {
            ((x.abs() + 0.055) / 1.055).powf(2.4)
        }
}
pub fn display(c: Rgb) -> Rgb {
    solve(xyz(false), mv(xyz(true), c)).map(encode)
}
pub fn linear(d: Rgb) -> Rgb {
    solve(xyz(true), mv(xyz(false), d.map(decode)))
}
pub fn weights(c: Rgb) -> [f64; 3] {
    let q = encode(dot(c, [0.2627, 0.6780, 0.0593]).max(0.)).clamp(0., 1.);
    let smooth = |lo: f64, hi: f64| {
        let t = ((q - lo) / (hi - lo)).clamp(0., 1.);
        t * t * (3. - 2. * t)
    };
    [1., 1. - smooth(0.15, 0.65), smooth(0.35, 0.85)]
}
fn power(x: f64, g: f32) -> f64 {
    x.signum() * x.abs().powf(1. / f64::from(g))
}
fn level(x: f64, l: &LevelChannel) -> f64 {
    f64::from(l.output_black)
        + power(
            (x - f64::from(l.input_black)) / (f64::from(l.input_white) - f64::from(l.input_black)),
            l.gamma,
        ) * (f64::from(l.output_white) - f64::from(l.output_black))
}
pub fn white(t: f64, tint: f64) -> Option<Rgb> {
    let uv = |k: f64| {
        let x = if k <= 4000. {
            -0.2661239e9 / k.powi(3) - 0.2343580e6 / k.powi(2) + 0.8776956e3 / k + 0.179910
        } else {
            -3.0258469e9 / k.powi(3) + 2.1070379e6 / k.powi(2) + 0.2226347e3 / k + 0.240390
        };
        let y = if k <= 2222. {
            -1.1063814 * x.powi(3) - 1.34811020 * x * x + 2.18555832 * x - 0.20219683
        } else if k <= 4000. {
            -0.9549476 * x.powi(3) - 1.37418593 * x * x + 2.09137015 * x - 0.16748867
        } else {
            3.0817580 * x.powi(3) - 5.87338670 * x * x + 3.75112997 * x - 0.37001483
        };
        let den = -2. * x + 12. * y + 3.;
        [4. * x / den, 6. * y / den]
    };
    let a = uv(t - 1.);
    let b = uv(t + 1.);
    let mut n = [a[1] - b[1], b[0] - a[0]];
    if n[1] < 0. {
        n = n.map(|x| -x);
    }
    let norm = n[0].hypot(n[1]);
    let p = uv(t);
    let u = p[0] + tint * n[0] / norm;
    let v = p[1] + tint * n[1] / norm;
    let den = 2. * u - 8. * v + 4.;
    let x = 3. * u / den;
    let y = 2. * v / den;
    (x.is_finite() && y.is_finite() && x > 0. && y > 0. && x + y < 1.).then_some([
        x / y,
        1.,
        (1. - x - y) / y,
    ])
}
pub fn temperature(c: Rgb, t: f64, tint: f64, bt: f64, bti: f64) -> Rgb {
    if t == bt && tint == bti {
        return c;
    }
    let cone = [
        [0.8951, 0.2664, -0.1614],
        [-0.7502, 1.7135, 0.0367],
        [0.0389, -0.0685, 1.0296],
    ];
    // M(T)*inverse(M(baseline)): D65 cancels in the common cone basis.
    let src = mv(cone, white(t, tint).unwrap());
    let base = mv(cone, white(bt, bti).unwrap());
    let p = mv(cone, mv(xyz(true), c));
    solve(
        xyz(true),
        solve(cone, std::array::from_fn(|i| p[i] * base[i] / src[i])),
    )
}
pub fn hue(d: Rgb, degrees: f32, saturation: f32) -> Rgb {
    let lo = d.into_iter().fold(f64::INFINITY, f64::min);
    let hi = d.into_iter().fold(f64::NEG_INFINITY, f64::max);
    let c = hi - lo;
    let angle = if c == 0. {
        0.
    } else if hi == d[0] {
        (d[1] - d[2]) / c
    } else if hi == d[1] {
        2. + (d[2] - d[0]) / c
    } else {
        4. + (d[0] - d[1]) / c
    };
    let h = (angle + f64::from(degrees) / 60.).rem_euclid(6.);
    let c = c * f64::from(saturation);
    let x = c * (1. - (h.rem_euclid(2.) - 1.).abs());
    let a = match h.floor() as u32 {
        0 => [c, x, 0.],
        1 => [x, c, 0.],
        2 => [0., c, x],
        3 => [0., x, c],
        4 => [x, 0., c],
        _ => [c, 0., x],
    };
    a.map(|x| x + hi - c)
}
// Accepted deterministic FC recipe: endpoint secants, arithmetic interior
// means, zero reversals/flat neighbors, then left-to-right radius-3 limiting.
// Interpolation below uses Bernstein/Bezier form of the Hermite polynomial.
pub fn curve(x: f64, c: &Curve) -> f64 {
    let p: Vec<[f64; 2]> = c.nodes.iter().map(|p| p.map(f64::from)).collect();
    let n = p.len();
    let sec: Vec<f64> = p
        .windows(2)
        .map(|a| (a[1][1] - a[0][1]) / (a[1][0] - a[0][0]))
        .collect();
    let mut m = vec![0.; n];
    m[0] = sec[0];
    m[n - 1] = sec[n - 2];
    for i in 1..n - 1 {
        m[i] = if sec[i - 1] * sec[i] <= 0. {
            0.
        } else {
            (sec[i - 1] + sec[i]) / 2.
        };
    }
    for i in 0..n - 1 {
        if sec[i] == 0. {
            m[i] = 0.;
            m[i + 1] = 0.;
        } else {
            let a = m[i] / sec[i];
            let b = m[i + 1] / sec[i];
            let radius = a.hypot(b);
            if radius > 3. {
                m[i] *= 3. / radius;
                m[i + 1] *= 3. / radius;
            }
        }
    }
    if x <= p[0][0] {
        return p[0][1] + (x - p[0][0]) * m[0];
    }
    if x >= p[n - 1][0] {
        return p[n - 1][1] + (x - p[n - 1][0]) * m[n - 1];
    }
    let i = (0..n - 1).find(|&i| x <= p[i + 1][0]).unwrap();
    let h = p[i + 1][0] - p[i][0];
    let t = (x - p[i][0]) / h;
    let u = 1. - t;
    u * u * u * p[i][1]
        + 3. * u * u * t * (p[i][1] + h * m[i] / 3.)
        + 3. * u * t * t * (p[i + 1][1] - h * m[i + 1] / 3.)
        + t * t * t * p[i + 1][1]
}
pub fn curve_scope(mut d: Rgb, s: &[Curve; 4]) -> Rgb {
    let y = dot(d, [0.2126, 0.7152, 0.0722]);
    let delta = curve(y, &s[0]) - y;
    d = d.map(|x| x + delta);
    std::array::from_fn(|i| curve(d[i], &s[i + 1]))
}
pub fn curves(c: Rgb, s: &[[Curve; 4]; 3]) -> Rgb {
    let w = weights(c);
    let mut d = display(c);
    for scope in 0..3 {
        let next = curve_scope(d, &s[scope]);
        d = std::array::from_fn(|i| d[i] + w[scope] * (next[i] - d[i]));
    }
    linear(d)
}
fn cell(x: f64, size: usize) -> (usize, f64) {
    let v = x * (size - 1) as f64;
    let i = v.floor().clamp(0., (size - 2) as f64) as usize;
    (i, v - i as f64)
}
pub fn lut(
    mut p: Rgb,
    edge: usize,
    shaper: Option<&[[f32; 3]]>,
    table: &[[f32; 3]],
    min: [f32; 3],
    max: [f32; 3],
) -> Rgb {
    for c in 0..3 {
        p[c] = (p[c] - f64::from(min[c])) / (f64::from(max[c]) - f64::from(min[c]));
    }
    if let Some(s) = shaper {
        for c in 0..3 {
            let (i, t) = cell(p[c], s.len());
            p[c] = (1. - t) * f64::from(s[i][c]) + t * f64::from(s[i + 1][c]);
        }
    }
    let cells = p.map(|x| cell(x, edge));
    let [r, g, b] = cells.map(|(_, t)| t);
    // Explicit barycentric tetrahedra; no production sort/edge-difference code.
    let (offsets, w) = if r >= g && g >= b {
        ([0, 1, 3, 7], [1. - r, r - g, g - b, b])
    } else if r >= b && b >= g {
        ([0, 1, 5, 7], [1. - r, r - b, b - g, g])
    } else if g >= r && r >= b {
        ([0, 2, 3, 7], [1. - g, g - r, r - b, b])
    } else if g >= b && b >= r {
        ([0, 2, 6, 7], [1. - g, g - b, b - r, r])
    } else if b >= r && r >= g {
        ([0, 4, 5, 7], [1. - b, b - r, r - g, g])
    } else {
        ([0, 4, 6, 7], [1. - b, b - g, g - r, r])
    };
    std::array::from_fn(|c| {
        (0..4)
            .map(|j| {
                let k = offsets[j];
                let idx = (cells[0].0 + (k & 1))
                    + edge * (cells[1].0 + ((k >> 1) & 1))
                    + edge * edge * (cells[2].0 + ((k >> 2) & 1));
                w[j] * f64::from(table[idx][c])
            })
            .sum()
    })
}
pub fn reference(op: &Op, c: Rgb) -> Rgb {
    match op {
        Op::Exposure { ev } => c.map(|x| x * 2f64.powf(f64::from(*ev))),
        Op::RgbGain { gains } => std::array::from_fn(|i| c[i] * f64::from(gains[i])),
        Op::BlackWhite { black, white } => {
            c.map(|x| (x - f64::from(*black)) / (f64::from(*white) - f64::from(*black)))
        }
        Op::ShadowHighlight {
            shadow_ev,
            highlight_ev,
        } => {
            let w = weights(c);
            c.map(|x| x * 2f64.powf(f64::from(*shadow_ev) * w[1] + f64::from(*highlight_ev) * w[2]))
        }
        Op::TemperatureTint {
            kelvin,
            tint,
            baseline_kelvin,
            baseline_tint,
        } => temperature(
            c,
            f64::from(*kelvin),
            f64::from(*tint),
            f64::from(*baseline_kelvin),
            f64::from(*baseline_tint),
        ),
        Op::Curves { scopes } => curves(c, scopes),
        Op::CubeLut {
            edge,
            shaper,
            entries,
            min,
            max,
            domain,
        } => {
            let extended = matches!(domain, LutDomain::ExtendedDisplay);
            let p = if extended { display(c) } else { c };
            let p = lut(p, *edge as usize, shaper.as_deref(), entries, *min, *max);
            if extended {
                linear(p)
            } else {
                p
            }
        }
        _ => {
            let d = display(c);
            linear(match op {
                Op::Brightness { amount } => d.map(|x| x + f64::from(*amount)),
                Op::Contrast { gain } => d.map(|x| 0.5 + f64::from(*gain) * (x - 0.5)),
                Op::Gamma { gamma } => d.map(|x| power(x, *gamma)),
                Op::HueSaturation {
                    degrees,
                    saturation,
                } => hue(d, *degrees, *saturation),
                Op::Vibrance { amount } => {
                    let lo = d.into_iter().fold(f64::INFINITY, f64::min);
                    let hi = d.into_iter().fold(f64::NEG_INFINITY, f64::max);
                    let k = 1. + f64::from(*amount) * (1. - (hi - lo).clamp(0., 1.));
                    let y = dot(d, [0.2126, 0.7152, 0.0722]);
                    d.map(|x| y + k * (x - y))
                }
                Op::Levels { channels } => {
                    std::array::from_fn(|i| level(level(d[i], &channels[0]), &channels[i + 1]))
                }
                _ => panic!("out of scope {}", op.tag()),
            })
        }
    }
}
pub fn supported(op: &Op) -> bool {
    matches!(
        op,
        Op::Exposure { .. }
            | Op::Brightness { .. }
            | Op::Contrast { .. }
            | Op::Gamma { .. }
            | Op::ShadowHighlight { .. }
            | Op::BlackWhite { .. }
            | Op::TemperatureTint { .. }
            | Op::RgbGain { .. }
            | Op::HueSaturation { .. }
            | Op::Vibrance { .. }
            | Op::Levels { .. }
            | Op::Curves { .. }
            | Op::CubeLut { .. }
    )
}
