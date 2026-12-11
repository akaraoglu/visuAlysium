//! C6 straight-alpha compositing. Working RGB is never clipped.
use super::numerics::{display, working};
use crate::{BlendMode, CoreError};

fn lum(c: [f64; 3]) -> f64 {
    0.3 * c[0] + 0.59 * c[1] + 0.11 * c[2]
}
fn sat(c: [f64; 3]) -> f64 {
    c.into_iter().fold(f64::NEG_INFINITY, f64::max) - c.into_iter().fold(f64::INFINITY, f64::min)
}
fn set_sat(c: [f64; 3], s: f64) -> [f64; 3] {
    let lo = c.into_iter().fold(f64::INFINITY, f64::min);
    let range = sat(c);
    if range == 0. {
        [0.; 3]
    } else {
        c.map(|v| (v - lo) * s / range)
    }
}
fn set_lum(c: [f64; 3], l: f64) -> [f64; 3] {
    let delta = l - lum(c);
    let mut c = c.map(|v| v + delta);
    let lo = c.into_iter().fold(f64::INFINITY, f64::min);
    if lo < 0. {
        c = if l == lo {
            [l; 3]
        } else {
            c.map(|v| l + (v - l) * l / (l - lo))
        };
    }
    let hi = c.into_iter().fold(f64::NEG_INFINITY, f64::max);
    if hi > 1. {
        c = if hi == l {
            [l; 3]
        } else {
            c.map(|v| l + (v - l) * (1. - l) / (hi - l))
        };
    }
    c
}
fn overlay(b: f64, s: f64) -> f64 {
    if b <= 0.5 {
        2. * b * s
    } else {
        1. - 2. * (1. - b) * (1. - s)
    }
}
fn colour(mode: BlendMode, b: [f64; 3], s: [f64; 3]) -> [f64; 3] {
    use BlendMode::*;
    if matches!(
        mode,
        Normal | Multiply | Screen | Darken | Lighten | Difference | Exclusion
    ) {
        return std::array::from_fn(|i| match mode {
            Normal => s[i],
            Multiply => b[i] * s[i],
            Screen => b[i] + s[i] - b[i] * s[i],
            Darken => b[i].min(s[i]),
            Lighten => b[i].max(s[i]),
            Difference => (b[i] - s[i]).abs(),
            Exclusion => b[i] + s[i] - 2. * b[i] * s[i],
            _ => unreachable!(),
        });
    }
    let db = display(b).map(|v| v.clamp(0., 1.));
    let ds = display(s).map(|v| v.clamp(0., 1.));
    let bounded = match mode {
        Hue => set_lum(set_sat(ds, sat(db)), lum(db)),
        Saturation => set_lum(set_sat(db, sat(ds)), lum(db)),
        Colour => set_lum(ds, lum(db)),
        Luminosity => set_lum(db, lum(ds)),
        _ => std::array::from_fn(|i| {
            let (b, s) = (db[i], ds[i]);
            match mode {
                Overlay => overlay(b, s),
                HardLight => overlay(s, b),
                SoftLight if s <= 0.5 => b - (1. - 2. * s) * b * (1. - b),
                SoftLight => {
                    let d = if b <= 0.25 {
                        ((16. * b - 12.) * b + 4.) * b
                    } else {
                        b.sqrt()
                    };
                    b + (2. * s - 1.) * (d - b)
                }
                ColourDodge if b == 0. => 0.,
                ColourDodge if s >= 1. => 1.,
                ColourDodge => (b / (1. - s)).min(1.),
                ColourBurn if b == 1. => 1.,
                ColourBurn if s <= 0. => 0.,
                ColourBurn => 1. - ((1. - b) / s).min(1.),
                _ => unreachable!(),
            }
        }),
    };
    let result = working(bounded);
    let baseline = working(ds);
    std::array::from_fn(|i| result[i] + s[i] - baseline[i])
}
fn finite(rgb: [f64; 3], alpha: f32) -> Result<[f32; 4], CoreError> {
    let rgb = if alpha <= 1e-8 {
        [0.; 3]
    } else {
        rgb.map(|v| v as f32)
    };
    if !alpha.is_finite() || rgb.iter().any(|v| !v.is_finite()) {
        return Err(CoreError::NumericFailure);
    }
    Ok([rgb[0], rgb[1], rgb[2], alpha])
}
pub(crate) fn composite(b: [f32; 4], s: [f32; 4], mode: BlendMode) -> Result<[f32; 4], CoreError> {
    if s[3] == 0. {
        return finite([b[0] as f64, b[1] as f64, b[2] as f64], b[3]);
    }
    if b[3] == 0. || (mode == BlendMode::Normal && s[3] == 1.) {
        return finite([s[0] as f64, s[1] as f64, s[2] as f64], s[3]);
    }
    let (ab, a) = (b[3] as f64, s[3] as f64);
    let alpha = a + ab * (1. - a);
    let blend = colour(
        mode,
        [b[0] as f64, b[1] as f64, b[2] as f64],
        [s[0] as f64, s[1] as f64, s[2] as f64],
    );
    finite(
        std::array::from_fn(|i| {
            if alpha > 1e-8 {
                (a * (1. - ab) * s[i] as f64 + a * ab * blend[i] + (1. - a) * ab * b[i] as f64)
                    / alpha
            } else {
                0.
            }
        }),
        alpha as f32,
    )
}
pub(crate) fn clip(b: [f32; 4], s: [f32; 4], mode: BlendMode) -> Result<[f32; 4], CoreError> {
    let blend = colour(
        mode,
        [b[0] as f64, b[1] as f64, b[2] as f64],
        [s[0] as f64, s[1] as f64, s[2] as f64],
    );
    finite(
        std::array::from_fn(|i| (1. - s[3] as f64) * b[i] as f64 + s[3] as f64 * blend[i]),
        b[3],
    )
}
pub(crate) fn adjustment(b: [f32; 4], f: [f32; 4], coverage: f32) -> Result<[f32; 4], CoreError> {
    if coverage == 0. || b == f {
        return Ok(b);
    }
    finite(
        std::array::from_fn(|i| {
            (1. - coverage as f64) * b[i] as f64 + coverage as f64 * f[i] as f64
        }),
        b[3],
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn extended_linear_equations_and_fractional_alpha() {
        let b = [-2., 0.3, 4., 0.5];
        let s = [3., -0.5, 2., 0.25];
        for mode in [
            BlendMode::Normal,
            BlendMode::Multiply,
            BlendMode::Screen,
            BlendMode::Darken,
            BlendMode::Lighten,
            BlendMode::Difference,
            BlendMode::Exclusion,
        ] {
            let p = composite(b, s, mode).unwrap();
            assert_eq!(p[3], 0.625);
            for i in 0..3 {
                let (x, y) = (b[i], s[i]);
                let v = match mode {
                    BlendMode::Normal => y,
                    BlendMode::Multiply => x * y,
                    BlendMode::Screen => x + y - x * y,
                    BlendMode::Darken => x.min(y),
                    BlendMode::Lighten => x.max(y),
                    BlendMode::Difference => (x - y).abs(),
                    _ => x + y - 2. * x * y,
                };
                assert!((p[i] - (0.125 * y + 0.125 * v + 0.375 * x) / 0.625).abs() < 2e-6);
            }
        }
    }
    #[test]
    fn artistic_residual_and_nonseparable_invariants() {
        for mode in [
            BlendMode::Overlay,
            BlendMode::HardLight,
            BlendMode::SoftLight,
            BlendMode::ColourDodge,
            BlendMode::ColourBurn,
            BlendMode::Hue,
            BlendMode::Saturation,
            BlendMode::Colour,
            BlendMode::Luminosity,
        ] {
            let p = composite([0.2, 0.2, 0.2, 0.5], [3., 3., 3., 0.25], mode).unwrap();
            assert_eq!(p[3], 0.625);
            assert!(p.iter().all(|v| v.is_finite()));
            assert!((p[0] - p[1]).abs() < 2e-5);
            let residual = colour(mode, [0.2; 3], [3.; 3]);
            let bounded = colour(mode, [0.2; 3], [1.; 3]);
            for i in 0..3 {
                assert!((residual[i] - bounded[i] - 2.).abs() < 2e-5);
            }
        }
        let c = set_lum([1., 0., 0.], 0.5);
        assert!((lum(c) - 0.5).abs() < 1e-14);
        assert_eq!(set_sat([0.4; 3], 0.8), [0.; 3]);
        assert_eq!(
            set_sat([0.2, 0.4, 0.6], 0.8),
            [0., 0.40000000000000013, 0.8]
        );
    }
    #[test]
    fn clipping_and_adjustment_preserve_intrinsic_alpha() {
        let b = [0.2, 0.4, 0.6, 0.5];
        assert_eq!(adjustment(b, b, 0.5).unwrap(), b);
        let p = clip(b, [1., 0., 0., 0.5], BlendMode::Normal).unwrap();
        assert_eq!(p, [0.6, 0.2, 0.3, 0.5]);
        assert_eq!(
            composite(b, [9., 9., 9., 0.], BlendMode::Multiply).unwrap(),
            b
        );
    }
    #[test]
    fn bounded_artistic_analytical_values_and_alpha_thresholds() {
        use BlendMode::*;
        // Values are independently evaluated in the specified bounded D domain.
        let cases = [
            (Overlay, 0.25, 0.75, 0.375),
            (Overlay, 0.75, 0.25, 0.625),
            (HardLight, 0.25, 0.75, 0.625),
            (HardLight, 0.75, 0.25, 0.375),
            (SoftLight, 0.25, 0.25, 0.15625),
            (SoftLight, 0.25, 0.75, 0.375),
            (SoftLight, 0.64, 0.75, 0.72),
            (ColourDodge, 0.25, 0.5, 0.5),
            (ColourDodge, 0.75, 0.75, 1.),
            (ColourBurn, 0.75, 0.5, 0.5),
            (ColourBurn, 0.25, 0.25, 0.),
            (Hue, 0.25, 0.75, 0.25),
            (Saturation, 0.25, 0.75, 0.25),
            (Colour, 0.25, 0.75, 0.25),
            (Luminosity, 0.25, 0.75, 0.75),
        ];
        for (mode, db, ds, expected) in cases {
            let b = working([db; 3]);
            let s = working([ds; 3]);
            let expected = working([expected; 3]);
            for alpha in [0., 1e-9, 0.01, 0.5, 1.] {
                let actual = composite(
                    [b[0] as f32, b[1] as f32, b[2] as f32, 0.5],
                    [s[0] as f32, s[1] as f32, s[2] as f32, alpha],
                    mode,
                )
                .unwrap();
                let a = alpha as f64;
                let ao = a + 0.5 * (1. - a);
                for i in 0..3 {
                    let reference =
                        (a * 0.5 * s[i] + a * 0.5 * expected[i] + (1. - a) * 0.5 * b[i]) / ao;
                    assert!(
                        (actual[i] as f64 - reference).abs() < 2e-5,
                        "{mode:?} alpha={alpha}"
                    );
                }
            }
        }
        let b = working([0.2, 0.4, 0.6]);
        let s = working([0.8, 0.1, 0.3]);
        for (mode, expected) in [
            (
                Hue,
                [0.6294285714285714, 0.2294285714285714, 0.3437142857142857],
            ),
            (Saturation, [0.0785, 0.4285, 0.7785]),
            (Colour, [0.83, 0.13, 0.33]),
            (Luminosity, [0.17, 0.37, 0.57]),
        ] {
            let actual = colour(mode, b, s);
            let reference = working(expected);
            for i in 0..3 {
                assert!(
                    (actual[i] - reference[i]).abs() < 1e-12,
                    "{mode:?} {actual:?} {reference:?}"
                );
            }
        }
        assert_eq!(
            composite([1., 1., 1., 1e-9], [1., 1., 1., 0.], Normal).unwrap(),
            [0., 0., 0., 1e-9]
        );
        assert!(matches!(
            composite([f32::MAX; 4], [f32::MAX; 4], Multiply),
            Err(CoreError::NumericFailure)
        ));
    }
}
