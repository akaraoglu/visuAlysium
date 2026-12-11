//! Developer numerical references: no production colour/operation helpers are
//! used to calculate expected values.
use std::sync::Arc;
use visualysium_core::{
    ops::{Curve, LevelChannel, LutDomain, OperationKind as Op},
    *,
};

fn mat(m: [[f64; 3]; 3], v: [f64; 3]) -> [f64; 3] {
    m.map(|r| r.into_iter().zip(v).map(|(a, b)| a * b).sum())
}
fn e(v: f64) -> f64 {
    v.signum()
        * if v.abs() <= 0.0031308 {
            v.abs() * 12.92
        } else {
            1.055 * v.abs().powf(1. / 2.4) - 0.055
        }
}
fn inv_e(v: f64) -> f64 {
    v.signum()
        * if v.abs() <= 0.04045 {
            v.abs() / 12.92
        } else {
            ((v.abs() + 0.055) / 1.055).powf(2.4)
        }
}
fn d(c: [f64; 3]) -> [f64; 3] {
    mat(
        [
            [1.6604910021084345, -0.5876411387885495, -0.0728498633198849],
            [-0.1245504745215907, 1.132899897125959, -0.0083494226043684],
            [-0.0181507633549052, -0.1005788980080074, 1.1187296613629126],
        ],
        c,
    )
    .map(e)
}
fn inv_d(c: [f64; 3]) -> [f64; 3] {
    mat(
        [
            [0.627403895934699, 0.3292830383778837, 0.0433130656874172],
            [0.0690972893582321, 0.9195403950754587, 0.0113623155663092],
            [0.0163914388751503, 0.0880133078772258, 0.8955952532476239],
        ],
        c.map(inv_e),
    )
}
fn weighted(c: [f64; 3], w: [f64; 3]) -> f64 {
    c.into_iter().zip(w).map(|(a, b)| a * b).sum()
}
fn weights(c: [f64; 3]) -> [f64; 3] {
    let q = e(weighted(c, [0.2627, 0.6780, 0.0593]).max(0.)).clamp(0., 1.);
    let smooth = |a: f64, b: f64| {
        let t = ((q - a) / (b - a)).clamp(0., 1.);
        t * t * (3. - 2. * t)
    };
    [1., 1. - smooth(0.15, 0.65), smooth(0.35, 0.85)]
}
fn signed_pow(v: f64, gamma: f32) -> f64 {
    v.signum() * v.abs().powf(1. / f64::from(gamma))
}
fn ref_level(v: f64, l: &LevelChannel) -> f64 {
    let normalized = (v - l.input_black as f64) / (l.input_white as f64 - l.input_black as f64);
    l.output_black as f64
        + signed_pow(normalized, l.gamma) * (l.output_white as f64 - l.output_black as f64)
}
fn reference(op: &Op, c: [f64; 3]) -> [f64; 3] {
    match op {
        Op::Exposure { ev } => c.map(|v| v * 2f64.powf(*ev as f64)),
        Op::RgbGain { gains } => std::array::from_fn(|i| c[i] * gains[i] as f64),
        Op::BlackWhite { black, white } => {
            c.map(|v| (v - *black as f64) / (*white as f64 - *black as f64))
        }
        Op::ShadowHighlight {
            shadow_ev,
            highlight_ev,
        } => {
            let [_, s, h] = weights(c);
            c.map(|v| v * 2f64.powf(*shadow_ev as f64 * s + *highlight_ev as f64 * h))
        }
        _ => {
            let mut p = d(c);
            match op {
                Op::Brightness { amount } => p = p.map(|v| v + *amount as f64),
                Op::Contrast { gain } => p = p.map(|v| (v - 0.5) * *gain as f64 + 0.5),
                Op::Gamma { gamma } => p = p.map(|v| signed_pow(v, *gamma)),
                Op::Levels { channels } => {
                    p = std::array::from_fn(|i| {
                        ref_level(ref_level(p[i], &channels[0]), &channels[i + 1])
                    });
                }
                Op::Vibrance { amount } => {
                    let mut sorted = p;
                    sorted.sort_by(f64::total_cmp);
                    let gain = 1. + *amount as f64 * (1. - (sorted[2] - sorted[0]).clamp(0., 1.));
                    let y = weighted(p, [0.2126, 0.7152, 0.0722]);
                    p = p.map(|v| y + (v - y) * gain);
                }
                _ => panic!("reference not defined for {}", op.tag()),
            }
            inv_d(p)
        }
    }
}
fn close(actual: &[f32], expected: &[f64], label: &str) {
    for (i, (&a, &b)) in actual.iter().zip(expected).enumerate() {
        assert!(
            (a as f64 - b).abs() <= 2e-5 + 2e-4 * b.abs(),
            "{label} channel {i}: actual {a}, expected {b}"
        );
    }
}
fn apply(op: &Op, c: [f64; 3]) -> [f32; 3] {
    let frame = LinearFrame::new(
        1,
        1,
        vec![c[0] as f32, c[1] as f32, c[2] as f32, 0.5],
        &ResourceLimits::default(),
    )
    .unwrap();
    op.apply(&frame, &ResourceLimits::default())
        .unwrap()
        .pixels()[..3]
        .try_into()
        .unwrap()
}
fn curves() -> Box<[[Curve; 4]; 3]> {
    Box::new(std::array::from_fn(|_| {
        std::array::from_fn(|_| Curve::default())
    }))
}

#[test]
fn constant_rgb_curves_retain_small_result_at_finite_hdr_endpoint_weights() {
    let mut scopes = curves();
    for curve in &mut scopes[0][1..] {
        curve.nodes = vec![[0., 1. / 32.], [1., 1. / 32.]];
    }
    let limits = ResourceLimits::default();
    let frame = LinearFrame::new(
        1,
        1,
        vec![2f32.powi(120); 3].into_iter().chain([1.]).collect(),
        &limits,
    )
    .unwrap();
    let output = Op::Curves { scopes }.apply(&frame, &limits).unwrap();
    let expected = (1. / 32. / 12.92) as f32;
    println!(
        "HDR constant curves: actual={:?}, expected_rgb={expected}",
        output.pixels()
    );
    for &value in &output.pixels()[..3] {
        assert!((value - expected).abs() < 1e-9, "{value} != {expected}");
    }
    assert_eq!(output.pixels()[3].to_bits(), 1f32.to_bits());
}

#[test]
fn affine_lut_keeps_unit_offset_when_large_increments_cancel_in_all_axis_orders() {
    let large = 2f32.powi(60);
    for (negative, positive) in [(0, 1), (0, 2), (1, 0), (1, 2), (2, 0), (2, 1)] {
        let entries = (0..8)
            .map(|index| {
                let corner = [
                    (index & 1) as f32,
                    ((index >> 1) & 1) as f32,
                    ((index >> 2) & 1) as f32,
                ];
                [1. - corner[negative] + corner[positive], 0., 0.]
            })
            .collect();
        let op = Op::CubeLut {
            edge: 2,
            shaper: None,
            entries,
            min: [0.; 3],
            max: [1.; 3],
            domain: LutDomain::LinearWorking,
        };
        // Equal coordinates test stable tie ordering; the unused coordinate
        // exercises each of its possible positions in the sorted tetrahedron.
        for unused in [-large, 0., large, 2. * large] {
            let mut rgb = [unused; 3];
            rgb[negative] = large;
            rgb[positive] = large;
            let frame = LinearFrame::new(
                1,
                1,
                vec![rgb[0], rgb[1], rgb[2], 1.],
                &ResourceLimits::default(),
            )
            .unwrap();
            let output = op.apply(&frame, &ResourceLimits::default()).unwrap();
            if negative == 0 && positive == 1 && unused == 0. {
                println!(
                    "HDR affine LUT: actual={:?}, expected=[1, 0, 0, 1]",
                    output.pixels()
                );
            }
            assert_eq!(
                output.pixels(),
                &[1., 0., 0., 1.],
                "axes {negative},{positive}, unused {unused}"
            );
        }
    }
}
fn changed_operations() -> Vec<Op> {
    vec![
        Op::Exposure { ev: 0.75 },
        Op::Brightness { amount: 0.125 },
        Op::Contrast { gain: 1.3 },
        Op::Gamma { gamma: 1.7 },
        Op::ShadowHighlight {
            shadow_ev: 1.,
            highlight_ev: -0.75,
        },
        Op::BlackWhite {
            black: -0.25,
            white: 1.5,
        },
        Op::TemperatureTint {
            kelvin: 5600.,
            tint: 0.01,
            baseline_kelvin: 6504.,
            baseline_tint: 0.,
        },
        Op::RgbGain {
            gains: [1.2, 0.8, 1.1],
        },
        Op::HueSaturation {
            degrees: 73.,
            saturation: 0.7,
        },
        Op::Vibrance { amount: 0.5 },
        Op::Levels {
            channels: [
                LevelChannel {
                    input_black: -0.1,
                    gamma: 1.3,
                    ..Default::default()
                },
                LevelChannel {
                    output_white: 1.2,
                    ..Default::default()
                },
                LevelChannel {
                    input_white: 1.2,
                    gamma: 0.8,
                    ..Default::default()
                },
                LevelChannel {
                    output_black: 0.03,
                    ..Default::default()
                },
            ],
        },
        Op::Curves {
            scopes: {
                let mut s = curves();
                s[0][1].nodes = vec![[0., 0.02], [0.4, 0.6], [1., 1.1]];
                s[1][0].nodes = vec![[0., 0.1], [1., 1.]];
                s[2][3].nodes = vec![[0., 0.], [1., 0.8]];
                s
            },
        },
        Op::CubeLut {
            edge: 2,
            shaper: Some(vec![[0.; 3], [1.; 3]]),
            entries: (0..8)
                .map(|i| {
                    [
                        (i & 1) as f32 * 1.1,
                        ((i >> 1) & 1) as f32 * 0.9,
                        ((i >> 2) & 1) as f32 + 0.02,
                    ]
                })
                .collect(),
            min: [0.; 3],
            max: [1.; 3],
            domain: LutDomain::LinearWorking,
        },
    ]
}

#[test]
fn photographic_equations_signed_hdr_alpha_ranges_and_overlap() {
    let channels = [
        LevelChannel {
            input_black: -0.2,
            input_white: 1.2,
            gamma: 1.7,
            output_black: 0.1,
            output_white: 1.1,
        },
        LevelChannel {
            gamma: 0.7,
            ..Default::default()
        },
        LevelChannel {
            output_black: 0.2,
            output_white: 0.8,
            ..Default::default()
        },
        LevelChannel {
            input_black: -0.4,
            input_white: 0.7,
            ..Default::default()
        },
    ];
    let mut ops = vec![
        Op::Exposure { ev: -20. },
        Op::Exposure { ev: 20. },
        Op::Brightness { amount: -1. },
        Op::Brightness { amount: 1. },
        Op::Contrast { gain: 0. },
        Op::Contrast { gain: 4. },
        Op::Gamma { gamma: 0.05 },
        Op::Gamma { gamma: 10. },
        Op::BlackWhite {
            black: -16.,
            white: 16.,
        },
        Op::BlackWhite {
            black: 0.,
            white: 1e-5,
        },
        Op::ShadowHighlight {
            shadow_ev: -2.,
            highlight_ev: 2.,
        },
        Op::ShadowHighlight {
            shadow_ev: 2.,
            highlight_ev: -2.,
        },
        Op::RgbGain {
            gains: [0., 16., 1.],
        },
        Op::Vibrance { amount: -1. },
        Op::Vibrance { amount: 1. },
        Op::Levels { channels },
    ];
    ops.extend(changed_operations().into_iter().filter(|op| {
        !matches!(
            op,
            Op::TemperatureTint { .. }
                | Op::HueSaturation { .. }
                | Op::Curves { .. }
                | Op::CubeLut { .. }
        )
    }));
    let limits = ResourceLimits::default();
    for op in ops {
        let pixels: Vec<f32> = (0..257)
            .flat_map(|i| {
                let v = -4. + 20. * i as f32 / 256.;
                [v, v * 0.6, 0.2 - v * 0.1, [0., 1e-9, 0.01, 0.5, 1.][i % 5]]
            })
            .collect();
        let frame = LinearFrame::new(257, 1, pixels, &limits).unwrap();
        let output = op.apply(&frame, &limits).unwrap();
        for (input, actual) in frame
            .pixels()
            .chunks_exact(4)
            .zip(output.pixels().chunks_exact(4))
        {
            let c = [input[0] as f64, input[1] as f64, input[2] as f64];
            close(&actual[..3], &reference(&op, c), op.tag());
            assert_eq!(input[3].to_bits(), actual[3].to_bits());
        }
    }
    // Exercise both nonzero local weights in the overlap.
    let c = [inv_e(0.5); 3];
    let w = weights(c);
    assert!(w[1] > 0. && w[2] > 0.);
    let op = Op::ShadowHighlight {
        shadow_ev: 2.,
        highlight_ev: -1.,
    };
    close(
        &apply(&op, c),
        &reference(&op, c),
        "shadow/highlight overlap",
    );
}

#[test]
fn neutral_controls_are_identity_and_invalid_or_overflow_is_explicit() {
    let mut ops = vec![
        Op::Exposure { ev: 0. },
        Op::Brightness { amount: 0. },
        Op::Contrast { gain: 1. },
        Op::Gamma { gamma: 1. },
        Op::BlackWhite {
            black: 0.,
            white: 1.,
        },
        Op::ShadowHighlight {
            shadow_ev: 0.,
            highlight_ev: 0.,
        },
        Op::RgbGain { gains: [1.; 3] },
        Op::Vibrance { amount: 0. },
        Op::HueSaturation {
            degrees: 0.,
            saturation: 1.,
        },
        Op::Levels {
            channels: std::array::from_fn(|_| LevelChannel::default()),
        },
        Op::Curves { scopes: curves() },
    ];
    for (kelvin, tint) in [
        (2000., -0.02),
        (2222., 0.),
        (4000., 0.02),
        (6504., 0.),
        (25000., 0.01),
    ] {
        ops.push(Op::TemperatureTint {
            kelvin,
            tint,
            baseline_kelvin: kelvin,
            baseline_tint: tint,
        });
    }
    for op in ops {
        for c in [[-4., 16., 0.003], [0.; 3], [-0.0031308, 0.0031308, 1.]] {
            close(&apply(&op, c), &c, op.tag());
        }
    }
    for op in [
        Op::Gamma { gamma: 0. },
        Op::Brightness { amount: f32::NAN },
        Op::BlackWhite {
            black: 1.,
            white: 1.,
        },
        Op::BlackWhite {
            black: 0.,
            white: 0.000001,
        },
        Op::TemperatureTint {
            kelvin: 1999.,
            tint: 0.,
            baseline_kelvin: 6504.,
            baseline_tint: 0.,
        },
        Op::RgbGain {
            gains: [1., f32::INFINITY, 1.],
        },
        Op::Curves {
            scopes: {
                let mut s = curves();
                s[2][3].nodes = vec![[0.5, 0.], [0.5, 1.]];
                s
            },
        },
        Op::CubeLut {
            edge: 2,
            shaper: None,
            entries: vec![[0.; 3]; 7],
            min: [0.; 3],
            max: [1.; 3],
            domain: LutDomain::LinearWorking,
        },
    ] {
        assert!(
            matches!(op.validate(), Err(CoreError::InvalidParameter(_))),
            "{}",
            op.tag()
        );
    }
    let frame =
        LinearFrame::new(1, 1, vec![f32::MAX, 1., 1., 1.], &ResourceLimits::default()).unwrap();
    for op in [
        Op::Exposure { ev: 20. },
        Op::RgbGain { gains: [16.; 3] },
        Op::Gamma { gamma: 0.05 },
    ] {
        assert_eq!(
            op.apply(&frame, &ResourceLimits::default()).unwrap_err(),
            CoreError::NumericFailure
        );
    }
}

#[test]
fn extended_hue_all_sectors_wrap_grey_and_saturation_without_value_division() {
    // Analytic hexcone vertices and edge points, with negative V included.
    let wheel = [
        [1., 0., 0.],
        [1., 1., 0.],
        [0., 1., 0.],
        [0., 1., 1.],
        [0., 0., 1.],
        [1., 0., 1.],
    ];
    for offset in [-2., -1., 0., 2.] {
        for sector in 0..6 {
            let a = wheel[sector].map(|v| v + offset);
            for degrees in [-180., -120., -60., 0., 60., 120., 180.] {
                let target = (sector as i32 + (degrees / 60.) as i32).rem_euclid(6) as usize;
                let expected = inv_d(wheel[target].map(|v| v + offset));
                let op = Op::HueSaturation {
                    degrees,
                    saturation: 1.,
                };
                close(&apply(&op, inv_d(a)), &expected, "hue sector");
            }
            let next = wheel[(sector + 1) % 6].map(|v| v + offset);
            let midpoint = std::array::from_fn(|i| (a[i] + next[i]) / 2.);
            let rotated = Op::HueSaturation {
                degrees: 30.,
                saturation: 1.,
            };
            close(
                &apply(&rotated, inv_d(a)),
                &inv_d(midpoint),
                "hue half-sector",
            );
            for saturation in [0., 0.5, 4.] {
                let hi = 1. + offset;
                let expected = inv_d(a.map(|v| hi - (hi - v) * saturation as f64));
                close(
                    &apply(
                        &Op::HueSaturation {
                            degrees: 0.,
                            saturation,
                        },
                        inv_d(a),
                    ),
                    &expected,
                    "saturation around V",
                );
            }
        }
    }
    for grey in [-2., 0., 0.4, 3.] {
        close(
            &apply(
                &Op::HueSaturation {
                    degrees: 179.,
                    saturation: 4.,
                },
                inv_d([grey; 3]),
            ),
            &inv_d([grey; 3]),
            "grey",
        );
    }
}

// Independent temperature reference: Horner polynomials, fixed working XYZ
// coefficients, and Gaussian elimination rather than production's constructed
// primary matrices / adjugate inverses / precomposed RGB adaptation.
fn ref_white(t: f64, tint: f64) -> Option<[f64; 3]> {
    let uv = |t: f64| {
        let r = 1. / t;
        let x = if t <= 4000. {
            ((-266123900. * r - 234358.) * r + 877.6956) * r + 0.179910
        } else {
            ((-3025846900. * r + 2107037.9) * r + 222.6347) * r + 0.240390
        };
        let y = if t <= 2222. {
            ((-1.1063814 * x - 1.34811020) * x + 2.18555832) * x - 0.20219683
        } else if t <= 4000. {
            ((-0.9549476 * x - 1.37418593) * x + 2.09137015) * x - 0.16748867
        } else {
            ((3.0817580 * x - 5.87338670) * x + 3.75112997) * x - 0.37001483
        };
        [
            4. * x / (3. - 2. * x + 12. * y),
            6. * y / (3. - 2. * x + 12. * y),
        ]
    };
    let before = uv(t - 1.);
    let after = uv(t + 1.);
    let du = after[0] - before[0];
    let dv = after[1] - before[1];
    let mut normal = [-dv, du];
    if normal[1] < 0. {
        normal = normal.map(|v| -v);
    }
    let length = (du * du + dv * dv).sqrt();
    let point = uv(t);
    let u = point[0] + tint * normal[0] / length;
    let v = point[1] + tint * normal[1] / length;
    let x = 3. * u / (4. + 2. * u - 8. * v);
    let y = 2. * v / (4. + 2. * u - 8. * v);
    (x > 0. && y > 0. && x + y < 1.).then_some([x / y, 1., (1. - x - y) / y])
}
fn solve(m: [[f64; 3]; 3], v: [f64; 3]) -> [f64; 3] {
    let mut a: [[f64; 4]; 3] = std::array::from_fn(|i| [m[i][0], m[i][1], m[i][2], v[i]]);
    for i in 0..3 {
        let pivot = a[i][i];
        for value in &mut a[i][i..] {
            *value /= pivot;
        }
        let pivot_row = a[i];
        for (j, row) in a.iter_mut().enumerate() {
            if j == i {
                continue;
            }
            let factor = row[i];
            for (value, pivot) in row[i..].iter_mut().zip(&pivot_row[i..]) {
                *value -= factor * pivot;
            }
        }
    }
    [a[0][3], a[1][3], a[2][3]]
}
#[test]
fn temperature_planck_branches_tint_normals_baseline_and_full_bradford_matrix() {
    let w = [
        [0.6369580483012914, 0.1446169035862083, 0.1688809751641721],
        [0.2627002120112671, 0.6779980715188708, 0.0593017164698620],
        [0., 0.0280726930490874, 1.060985057710791],
    ];
    let bradford = [
        [0.8951, 0.2664, -0.1614],
        [-0.7502, 1.7135, 0.0367],
        [0.0389, -0.0685, 1.0296],
    ];
    let mut rejected_xy = 0;
    for kelvin in [2000., 2222., 2223., 4000., 4001., 6504., 25000.] {
        for tint in [-0.1, -0.02, 0., 0.02, 0.1] {
            for (baseline_kelvin, baseline_tint) in [(6504., 0.), (3200., 0.01)] {
                let op = Op::TemperatureTint {
                    kelvin,
                    tint,
                    baseline_kelvin,
                    baseline_tint,
                };
                let source = ref_white(kelvin as f64, tint as f64);
                let base = ref_white(baseline_kelvin as f64, baseline_tint as f64).unwrap();
                let Some(source) = source else {
                    rejected_xy += 1;
                    assert!(op.validate().is_err());
                    continue;
                };
                let source_cones = mat(bradford, source);
                let base_cones = mat(bradford, base);
                for c in [
                    [1., 0., 0.],
                    [0., 1., 0.],
                    [0., 0., 1.],
                    [-4., 16., 0.3],
                    solve(w, source),
                ] {
                    let c = c.map(|v| v as f32 as f64);
                    let cones = mat(bradford, mat(w, c));
                    let scaled =
                        std::array::from_fn(|i| cones[i] * base_cones[i] / source_cones[i]);
                    let expected = solve(w, solve(bradford, scaled));
                    close(&apply(&op, c), &expected, "temperature independent f64");
                }
                // Swapping target and baseline is the mathematical inverse.
                let c = [-0.3, 0.7, 2.];
                let forward = apply(&op, c).map(f64::from);
                let inverse = Op::TemperatureTint {
                    kelvin: baseline_kelvin,
                    tint: baseline_tint,
                    baseline_kelvin: kelvin,
                    baseline_tint: tint,
                };
                close(
                    &apply(&inverse, forward),
                    &c,
                    "temperature baseline inverse",
                );
            }
        }
    }
    assert!(rejected_xy > 0, "invalid tint xy branch exercised");
}

#[test]
fn all_twelve_curves_master_channel_order_and_original_local_weights() {
    for scope in 0..3 {
        for channel in 0..4 {
            for original in [
                [0.02, 0.04, 0.06],
                [0.17, 0.12, 0.2],
                [0.8, 0.6, 0.9],
                [-4., 16., 2.],
            ] {
                let c = original.map(|v| v as f32 as f64);
                let mut s = curves();
                // Exact affine curve and endpoint extrapolation; independently
                // known result for every master and RGB channel in every scope.
                s[scope][channel].nodes = vec![[0., 0.125], [1., 1.625]];
                let mut expected = d(c);
                let w = weights(c)[scope];
                if channel == 0 {
                    let y = weighted(expected, [0.2126, 0.7152, 0.0722]);
                    expected = expected.map(|v| v + w * (0.125 + 0.5 * y));
                } else {
                    expected[channel - 1] += w * (0.125 + 0.5 * expected[channel - 1]);
                }
                close(
                    &apply(&Op::Curves { scopes: s }, c),
                    &inv_d(expected),
                    "curve scope/channel",
                );
            }
        }
    }
    let c = [0.12, 0.15, 0.18].map(|v| v as f32 as f64);
    let w = weights(c);
    assert!(w[1] > 0. && w[2] > 0.);
    let mut s = curves();
    let mut expected = d(c);
    for scope in 0..3 {
        s[scope][0].nodes = vec![[0., 0.2], [1., 1.2]];
        s[scope][1].nodes = vec![[0., 0.], [1., 2.]];
        let mut scoped = expected.map(|v| v + 0.2);
        scoped[0] *= 2.;
        expected = std::array::from_fn(|i| expected[i] + w[scope] * (scoped[i] - expected[i]));
    }
    close(
        &apply(&Op::Curves { scopes: s }, c),
        &inv_d(expected),
        "fixed weights and master before red",
    );
}

#[test]
fn fritsch_carlson_knots_reversals_flats_limiter_and_tangent_extrapolation() {
    let cases = [
        // x=.25, slopes [2,0,-2]: Hermite yields .625, not .5.
        (
            vec![[0., 0.], [0.5, 1.], [1., 0.]],
            vec![
                (-0.5, -1.),
                (0., 0.),
                (0.25, 0.625),
                (0.5, 1.),
                (0.75, 0.625),
                (1., 0.),
                (1.5, -1.),
            ],
        ),
        // Flat secant forces both adjacent derivatives to zero.
        (
            vec![[0., 0.], [0.5, 0.], [1., 1.]],
            vec![(0.25, 0.), (0.5, 0.), (0.75, 0.375), (1.5, 2.)],
        ),
        // Secants .2 and 1.8; initial m=[.2,1,1.8], first
        // interval limits by 3/sqrt(26).
        (
            vec![[0., 0.], [0.5, 0.1], [1., 1.]],
            vec![(0.25, 0.05 - 0.05 * 3. / 26f64.sqrt())],
        ),
    ];
    for (nodes, samples) in cases {
        let mut s = curves();
        s[0][1].nodes = nodes.clone();
        for (x, expected_y) in samples {
            let source = inv_d([x, 0.3, 0.5]);
            let expected = inv_d([expected_y, 0.3, 0.5]);
            close(
                &apply(&Op::Curves { scopes: s.clone() }, source),
                &expected,
                "FC fixed analytical fixture",
            );
        }
        for [x, y] in nodes {
            close(
                &apply(
                    &Op::Curves { scopes: s.clone() },
                    inv_d([x as f64, 0.3, 0.5]),
                ),
                &inv_d([y as f64, 0.3, 0.5]),
                "curve knot",
            );
        }
    }
    let mut scopes = curves();
    scopes[0][2].nodes = vec![[0.1, 0.], [0.3, 0.6], [1., 0.8]];
    let limited_middle = (23. / 14.) * 3. / ((23f64 / 4.).powi(2) + 1.).sqrt();
    close(
        &apply(&Op::Curves { scopes }, inv_d([0.4, 0.2, 0.7])),
        &inv_d([0.4, 0.3 + 0.025 * (3. - limited_middle), 0.7]),
        "nonuniform FC intervals",
    );
    let mut scopes = curves();
    scopes[0][3].nodes = (0..64)
        .map(|i| [i as f32 / 63., 1. - 2. * i as f32 / 63.])
        .collect();
    close(
        &apply(
            &Op::Curves {
                scopes: scopes.clone(),
            },
            inv_d([0.2, 0.3, 1.5]),
        ),
        &inv_d([0.2, 0.3, -2.]),
        "64 node decreasing extrapolation",
    );
    scopes[0][3].nodes.push([1., 0.]);
    assert!(Op::Curves { scopes }.validate().is_err());
}

fn tetra_reference(p: [f64; 3], table: &[[f32; 3]]) -> [f64; 3] {
    let [r, g, b] = p;
    // Explicit six tetrahedra, barycentric corner weights (independent of
    // production's sorted edge-difference implementation).
    let (corners, weights) = if r >= g && g >= b {
        ([0, 1, 3, 7], [1. - r, r - g, g - b, b])
    } else if r >= b && b >= g {
        ([0, 1, 5, 7], [1. - r, r - b, b - g, g])
    } else if b >= r && r >= g {
        ([0, 4, 5, 7], [1. - b, b - r, r - g, g])
    } else if g >= r && r >= b {
        ([0, 2, 3, 7], [1. - g, g - r, r - b, b])
    } else if g >= b && b >= r {
        ([0, 2, 6, 7], [1. - g, g - b, b - r, r])
    } else {
        ([0, 4, 6, 7], [1. - b, b - g, g - r, r])
    };
    std::array::from_fn(|c| {
        (0..4)
            .map(|j| table[corners[j]][c] as f64 * weights[j])
            .sum()
    })
}

#[test]
fn lut_all_tetrahedra_equal_boundaries_corners_domains_shapers_and_extrapolation() {
    let entries: Vec<[f32; 3]> = (0..8)
        .map(|i| {
            [
                i as f32 * i as f32 / 13.,
                (i as f32 * 1.7).sin(),
                2. - i as f32 / 3.,
            ]
        })
        .collect();
    let mut points = vec![
        [0.8, 0.5, 0.2],
        [0.8, 0.2, 0.5],
        [0.5, 0.2, 0.8],
        [0.5, 0.8, 0.2],
        [0.2, 0.8, 0.5],
        [0.2, 0.5, 0.8],
        [0.4, 0.4, 0.1],
        [0.4, 0.1, 0.4],
        [0.1, 0.4, 0.4],
        [0.4; 3],
        [-4., 0.3, 16.],
        [-0.5; 3],
        [2.; 3],
    ];
    points.extend((0..8).map(|i| [(i & 1) as f64, ((i >> 1) & 1) as f64, ((i >> 2) & 1) as f64]));
    for domain in [LutDomain::LinearWorking, LutDomain::ExtendedDisplay] {
        for shaper in [
            None,
            Some(vec![[0., 0.1, -0.2], [0.2, 0.8, 0.1], [1.1, 1.2, 1.5]]),
        ] {
            let op = Op::CubeLut {
                edge: 2,
                shaper: shaper.clone(),
                entries: entries.clone(),
                min: [-1., 0., -2.],
                max: [1., 4., 2.],
                domain,
            };
            for &p in &points {
                let coordinates: [f64; 3] = [p[0] * 2. - 1., p[1] * 4., p[2] * 4. - 2.];
                let source = match domain {
                    LutDomain::LinearWorking => coordinates,
                    LutDomain::ExtendedDisplay => inv_d(coordinates),
                };
                let mut shaped = p;
                if let Some(table) = &shaper {
                    for i in 0..3 {
                        let j = usize::from(p[i] >= 0.5);
                        let t = p[i] * 2. - j as f64;
                        shaped[i] = (1. - t) * table[j][i] as f64 + t * table[j + 1][i] as f64;
                    }
                }
                let expected = tetra_reference(shaped, &entries);
                let expected = match domain {
                    LutDomain::LinearWorking => expected,
                    LutDomain::ExtendedDisplay => inv_d(expected),
                };
                close(
                    &apply(&op, source),
                    &expected,
                    "LUT tetrahedron/shaper/domain",
                );
            }
        }
    }
    // Edge >2 verifies nonzero boundary-cell indexing, not just one cube.
    let edge = 5;
    let table = (0..edge * edge * edge)
        .map(|i| {
            let r = (i % edge) as f32 / (edge - 1) as f32;
            let g = ((i / edge) % edge) as f32 / (edge - 1) as f32;
            let b = (i / (edge * edge)) as f32 / (edge - 1) as f32;
            [r + 2. * g, g - b, b * 3.]
        })
        .collect();
    let op = Op::CubeLut {
        edge,
        shaper: None,
        entries: table,
        min: [0.; 3],
        max: [1.; 3],
        domain: LutDomain::LinearWorking,
    };
    for [r, g, b] in [[-4., 16., 0.3], [0.7, 0.8, 0.9], [1., 1., 1.]] {
        close(
            &apply(&op, [r, g, b]),
            &[r + 2. * g, g - b, 3. * b],
            "multi-cell affine extrapolation",
        );
    }
}

fn document(frame: &LinearFrame) -> (Document, MemoryBlobStore) {
    // Large tables also exercise existing conservative canonical-JSON scratch
    // admission (128 times serialized bytes), independently of retained data.
    let resources = limits::Resources::new(512 << 20, 4usize << 30, 128 << 20, 1 << 20).unwrap();
    let store = MemoryBlobStore::with_resources(resources, 128 << 20, 0, None).unwrap();
    let r = stage_frame(
        frame,
        None,
        "numerical source".into(),
        &store,
        &CancelToken::default(),
    )
    .unwrap();
    let sources = Arc::new(SourceStore::new(vec![r.clone()], store.shared()).unwrap());
    (
        Document::new(
            DocumentState::from_source(r.id(), &sources).unwrap(),
            sources,
            HistoryLimits::default(),
        )
        .unwrap(),
        store,
    )
}
fn request(snapshot: DocumentSnapshot, x: i64, width: u32, height: u32) -> RenderRequest {
    RenderRequest {
        snapshot,
        preview: None,
        view_epoch: 7,
        roi: RectI {
            x,
            y: 0,
            width,
            height,
        },
        mip: 0,
        purpose: RenderPurpose::Export,
        quality: Quality::Full,
        colour: ColourPipeline::working(),
        cancel: CancelToken::default(),
    }
}

#[test]
fn ordered_real_stacks_tiles_roi_history_cache_and_source_preservation() {
    for width in [257, 513] {
        let mut seed = 0x4d595df4d0f33173u64;
        let input: Vec<f32> = (0..width * 3)
            .flat_map(|i| {
                let mut rgb = [0.; 3];
                for v in &mut rgb {
                    seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                    *v = -4. + 20. * ((seed >> 40) as f32 / 16777215.);
                }
                [
                    rgb[0],
                    rgb[1],
                    rgb[2],
                    [0., 1e-9, 0.01, 0.5, 1.][i as usize % 5],
                ]
            })
            .collect();
        let frame = LinearFrame::new(width, 3, input.clone(), &ResourceLimits::default()).unwrap();
        let (mut doc, store) = document(&frame);
        let original = doc.snapshot();
        let renderer = Renderer::new(
            RendererConfig {
                preference: BackendPreference::Cpu,
                ..Default::default()
            },
            store.shared(),
            None,
        )
        .unwrap();
        let mut expected = frame.clone();
        for (at, kind) in changed_operations().into_iter().enumerate() {
            let previous = doc.snapshot();
            expected = kind.apply(&expected, &ResourceLimits::default()).unwrap();
            doc.apply(
                doc.revision(),
                EditCommand::SetOperation {
                    layer: doc.snapshot().state.roots()[0],
                    at,
                    operation: Operation::new(kind).unwrap(),
                },
            )
            .unwrap();
            let output = renderer
                .render(&doc.snapshot(), &CancelToken::default())
                .unwrap();
            assert_eq!(output.pixels(), expected.pixels(), "stack stage {at}");
            let plan = dependency_plan(request(doc.snapshot(), 0, width, 3)).unwrap();
            assert!(plan
                .tasks
                .iter()
                .all(|t| t.dependencies.iter().all(|d| d.halo == 0)));
            let roi = renderer
                .submit(request(doc.snapshot(), 256, width - 256, 3))
                .unwrap()
                .wait()
                .unwrap();
            for (coord, tile) in roi.pixels.tiles {
                for y in 0..tile.height() {
                    for x in 0..tile.width() {
                        let at = ((y * width + coord.x * 256 + x) * 4) as usize;
                        assert_eq!(tile.sample(x, y), &expected.pixels()[at..at + 4]);
                    }
                }
            }
            let current = doc.snapshot().state_id;
            doc.undo().unwrap();
            assert_eq!(doc.snapshot().state_id, previous.state_id);
            doc.redo().unwrap();
            assert_eq!(doc.snapshot().state_id, current);
        }
        let original_render = renderer.render(&original, &CancelToken::default()).unwrap();
        assert_eq!(original_render.pixels(), input);
        // Replace the first parameter after caches were populated.
        let before = dependency_plan(request(doc.snapshot(), 0, width, 3))
            .unwrap()
            .outputs;
        doc.apply(
            doc.revision(),
            EditCommand::SetOperation {
                layer: doc.snapshot().state.roots()[0],
                at: 0,
                operation: Operation::new(Op::Exposure { ev: -1. }).unwrap(),
            },
        )
        .unwrap();
        let after = dependency_plan(request(doc.snapshot(), 0, width, 3))
            .unwrap()
            .outputs;
        assert_ne!(before, after);
    }
}

#[test]
fn fixed_seed_mixed_stack_matches_independent_f64_references_at_storage_boundaries() {
    let width = 513;
    let mut seed = 0x51a7d00du32;
    let pixels = (0..width)
        .flat_map(|i| {
            let mut p = [0.; 4];
            for v in &mut p[..3] {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                *v = -4. + 20. * seed as f32 / u32::MAX as f32;
            }
            p[3] = [0., 1e-9, 0.01, 0.5, 1.][i as usize % 5];
            p
        })
        .collect();
    let frame = LinearFrame::new(width, 1, pixels, &ResourceLimits::default()).unwrap();
    let (mut doc, store) = document(&frame);
    let mut expected = frame.pixels().to_vec();
    let stack = [
        Op::Brightness { amount: -0.1 },
        Op::Gamma { gamma: 1.3 },
        Op::Contrast { gain: 0.8 },
        Op::ShadowHighlight {
            shadow_ev: 1.2,
            highlight_ev: -0.8,
        },
        Op::Vibrance { amount: -0.3 },
        Op::Levels {
            channels: [
                LevelChannel {
                    input_black: -0.1,
                    input_white: 1.2,
                    gamma: 0.8,
                    output_black: 0.02,
                    output_white: 0.9,
                },
                LevelChannel {
                    gamma: 1.2,
                    ..Default::default()
                },
                LevelChannel {
                    output_white: 0.8,
                    ..Default::default()
                },
                LevelChannel {
                    input_white: 1.4,
                    ..Default::default()
                },
            ],
        },
        Op::RgbGain {
            gains: [1.1, 0.7, 1.2],
        },
        Op::BlackWhite {
            black: -0.2,
            white: 2.,
        },
        Op::Exposure { ev: 0.7 },
    ];
    for (at, op) in stack.into_iter().enumerate() {
        for p in expected.chunks_exact_mut(4) {
            let out = reference(&op, [p[0] as f64, p[1] as f64, p[2] as f64]);
            for i in 0..3 {
                p[i] = out[i] as f32;
            }
        }
        doc.apply(
            doc.revision(),
            EditCommand::SetOperation {
                layer: doc.snapshot().state.roots()[0],
                at,
                operation: Operation::new(op).unwrap(),
            },
        )
        .unwrap();
    }
    let renderer = Renderer::new(RendererConfig::default(), store.shared(), None).unwrap();
    let actual = renderer
        .render(&doc.snapshot(), &CancelToken::default())
        .unwrap();
    for (p, r) in actual
        .pixels()
        .chunks_exact(4)
        .zip(expected.chunks_exact(4))
    {
        close(
            &p[..3],
            &r[..3].iter().map(|v| *v as f64).collect::<Vec<_>>(),
            "independent mixed stack straight",
        );
        close(
            &p[..3].iter().map(|v| v * p[3]).collect::<Vec<_>>(),
            &r[..3]
                .iter()
                .map(|v| *v as f64 * r[3] as f64)
                .collect::<Vec<_>>(),
            "independent mixed stack premultiplied",
        );
        assert_eq!(p[3].to_bits(), r[3].to_bits());
    }
}

#[test]
fn multi_tile_large_lut_has_one_charged_owner_retained_by_task_clones() {
    let frame = LinearFrame::new(
        513,
        257,
        vec![0.25; 513 * 257 * 4],
        &ResourceLimits::default(),
    )
    .unwrap();
    let (mut doc, store) = document(&frame);
    let edge = 65usize;
    let entries: Vec<_> = (0..edge.pow(3))
        .map(|i| {
            [
                (i % edge) as f32 / 64.,
                ((i / edge) % edge) as f32 / 64.,
                (i / (edge * edge)) as f32 / 64.,
            ]
        })
        .collect();
    let bytes = entries.len() * 12;
    doc.apply(
        doc.revision(),
        EditCommand::SetOperation {
            layer: doc.snapshot().state.roots()[0],
            at: 0,
            operation: Operation::new(Op::CubeLut {
                edge: edge as u16,
                shaper: None,
                entries,
                min: [0.; 3],
                max: [1.; 3],
                domain: LutDomain::LinearWorking,
            })
            .unwrap(),
        },
    )
    .unwrap();
    let resources = store.resources();
    let baseline = resources.cpu.used();
    let plan = dependency_plan(request(doc.snapshot(), 0, 513, 257)).unwrap();
    let owners: Vec<_> = plan
        .tasks
        .iter()
        .filter_map(|t| match &t.stage {
            TileStage::SharedOperation(owner) => Some(owner),
            _ => None,
        })
        .collect();
    assert_eq!(owners.len(), 6);
    assert!(owners.iter().all(|o| Arc::ptr_eq(o, owners[0])));
    let owner = owners[0].clone();
    assert!(resources.cpu.used() >= baseline + bytes);
    assert!(
        resources.cpu.used() < baseline + bytes + 1_048_576,
        "no per-tile table retention"
    );
    let cloned_task = plan
        .tasks
        .iter()
        .find(|t| matches!(t.stage, TileStage::SharedOperation(_)))
        .unwrap()
        .clone();
    drop(plan);
    assert!(resources.cpu.used() >= baseline + bytes);
    drop(owner);
    assert!(
        resources.cpu.used() >= baseline + bytes,
        "backend task still owns parameter charge"
    );
    drop(cloned_task);
    assert_eq!(resources.cpu.used(), baseline);
    let renderer = Renderer::new(
        RendererConfig {
            preference: BackendPreference::Cpu,
            ..Default::default()
        },
        store.shared(),
        None,
    )
    .unwrap();
    let output = renderer
        .render(&doc.snapshot(), &CancelToken::default())
        .unwrap();
    for p in output.pixels().chunks_exact(4) {
        assert_eq!(p, [0.25; 4]);
    }
}

type RecordedKernels = Arc<std::sync::Mutex<Vec<(KernelKind, Vec<u8>)>>>;
struct TypedBackend(RecordedKernels);
impl RenderBackend for TypedBackend {
    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            generation: 15,
            hardware: false,
            kernels: vec![(KernelKind::Colour, 3), (KernelKind::Lut, 3)],
            max_tile_bytes: 1_048_576,
        }
    }
    fn execute(
        &self,
        plan: &RenderPlan,
        ctx: &RenderContext,
    ) -> Result<RenderedTiles, RenderError> {
        assert_eq!(plan.tasks.len(), 1);
        let task = &plan.tasks[0];
        let kind = match &task.stage {
            TileStage::Operation(kind) => Some(kind),
            TileStage::SharedOperation(owner) => Some(owner.kind()),
            _ => None,
        };
        if let Some(kind) = kind {
            assert_eq!(task.dependencies.len(), 1);
            assert_eq!(task.dependencies[0].halo, 0);
            let expected_kernel = if matches!(kind, Op::CubeLut { .. }) {
                KernelKind::Lut
            } else {
                KernelKind::Colour
            };
            assert_eq!(task.kernel, expected_kernel);
            self.0
                .lock()
                .unwrap()
                .push((task.kernel, canonical_bytes(kind)?.to_vec()));
        }
        let tile = ctx.execute_cpu(task)?;
        Ok(RenderedTiles {
            generation: 15,
            tiles: vec![ctx.publish(task, tile)?],
        })
    }
}
#[test]
fn public_backend_receives_real_pointwise_parameters_and_shared_tables() {
    let frame = LinearFrame::new(
        257,
        1,
        (0..257)
            .flat_map(|i| [i as f32 / 128. - 0.5, 0.3, 0.8, 0.5])
            .collect(),
        &ResourceLimits::default(),
    )
    .unwrap();
    let (mut doc, store) = document(&frame);
    let seen = Arc::new(std::sync::Mutex::new(vec![]));
    // This is a diagnostic public backend executing the CPU reference. It
    // establishes parameter transport, not hardware or GPU math agreement.
    let renderer = Renderer::new(
        RendererConfig {
            preference: BackendPreference::Gpu,
            ..Default::default()
        },
        store.shared(),
        Some(Arc::new(TypedBackend(seen.clone()))),
    )
    .unwrap();
    let mut expected = frame.clone();
    let operations = changed_operations();
    for (at, op) in operations.iter().enumerate() {
        expected = op.apply(&expected, &ResourceLimits::default()).unwrap();
        doc.apply(
            doc.revision(),
            EditCommand::SetOperation {
                layer: doc.snapshot().state.roots()[0],
                at,
                operation: Operation::new(op.clone()).unwrap(),
            },
        )
        .unwrap();
    }
    let output = renderer
        .render(&doc.snapshot(), &CancelToken::default())
        .unwrap();
    assert_eq!(output.pixels(), expected.pixels());
    let recorded = seen.lock().unwrap();
    for op in &operations {
        let bytes = canonical_bytes(op).unwrap();
        assert_eq!(
            recorded
                .iter()
                .filter(|(_, value)| value == &bytes.to_vec())
                .count(),
            2,
            "each tile receives {}",
            op.tag()
        );
    }
}

#[test]
fn prepared_merge_authenticates_all_pointwise_results_through_internal_tile_evaluator() {
    let frame = LinearFrame::new(
        257,
        1,
        (0..257)
            .flat_map(|i| {
                [
                    i as f32 / 128. - 0.5,
                    0.3,
                    0.8,
                    [0., 1e-9, 0.01, 0.5, 1.][i % 5],
                ]
            })
            .collect(),
        &ResourceLimits::default(),
    )
    .unwrap();
    for op in changed_operations() {
        let expected = op.apply(&frame, &ResourceLimits::default()).unwrap();
        let (mut doc, store) = document(&frame);
        let layer = doc.snapshot().state.roots()[0];
        let original_source = doc.snapshot().state.source();
        doc.apply(
            doc.revision(),
            EditCommand::SetOperation {
                layer,
                at: 0,
                operation: Operation::new(op).unwrap(),
            },
        )
        .unwrap();
        let before = doc.snapshot().state_id;
        assert!(matches!(
            PreparedMerge::new(&doc.snapshot(), vec![layer], original_source),
            Err(CoreError::StalePreimage)
        ));
        let result = stage_frame(
            &expected,
            None,
            "expected numerical merge".into(),
            &store,
            &CancelToken::default(),
        )
        .unwrap();
        let source = result.id();
        doc.install_source(result).unwrap();
        let rendered = PreparedMerge::new(&doc.snapshot(), vec![layer], source).unwrap();
        doc.apply(
            doc.revision(),
            EditCommand::Merge {
                layers: vec![layer],
                rendered,
            },
        )
        .unwrap();
        let renderer = Renderer::new(RendererConfig::default(), store.shared(), None).unwrap();
        assert_eq!(
            renderer
                .render(&doc.snapshot(), &CancelToken::default())
                .unwrap()
                .pixels(),
            expected.pixels()
        );
        doc.undo().unwrap();
        assert_eq!(doc.snapshot().state_id, before);
        doc.redo().unwrap();
        assert_eq!(
            renderer
                .render(&doc.snapshot(), &CancelToken::default())
                .unwrap()
                .pixels(),
            expected.pixels()
        );
    }
}

#[test]
fn level_endpoints_reversed_outputs_shadow_thresholds_and_finite_failure_paths() {
    for gamma in [0.05, 10.] {
        let op = Op::Levels {
            channels: [
                LevelChannel {
                    input_black: -4.,
                    input_white: 4.,
                    gamma,
                    output_black: 4.,
                    output_white: -4.,
                },
                LevelChannel {
                    input_black: -4.,
                    input_white: 4.,
                    gamma: 1.,
                    output_black: -4.,
                    output_white: 4.,
                },
                LevelChannel::default(),
                LevelChannel::default(),
            ],
        };
        for c in [[-4., 0., 16.], [0.1, 0.2, 0.3], [-0.2, -0.1, 0.]] {
            close(&apply(&op, c), &reference(&op, c), "levels range endpoints");
        }
    }
    for q in [0., 0.15, 0.35, 0.5, 0.65, 0.85, 1.] {
        let c = [inv_e(q); 3];
        let op = Op::ShadowHighlight {
            shadow_ev: 2.,
            highlight_ev: -2.,
        };
        close(
            &apply(&op, c),
            &reference(&op, c),
            "shadow/highlight thresholds",
        );
    }
    let frame = LinearFrame::new(
        1,
        1,
        vec![f32::MAX, 1., 1., 0.5],
        &ResourceLimits::default(),
    )
    .unwrap();
    let mut s = curves();
    s[0][1].nodes = vec![[0., 0.], [1., 4.]];
    for op in [
        Op::Contrast { gain: 4. },
        Op::Curves { scopes: s },
        Op::CubeLut {
            edge: 2,
            shaper: None,
            entries: vec![[f32::MAX; 3]; 8],
            min: [0.; 3],
            max: [1.; 3],
            domain: LutDomain::ExtendedDisplay,
        },
    ] {
        assert_eq!(
            op.apply(&frame, &ResourceLimits::default()).unwrap_err(),
            CoreError::NumericFailure,
            "{}",
            op.tag()
        );
    }
}
