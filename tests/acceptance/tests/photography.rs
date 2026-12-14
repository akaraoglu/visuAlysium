//! T016 independent numerical/public-boundary acceptance. Expected pixels are
//! never obtained from a production colour, spline, LUT, or operation helper.
#[path = "support/photography_reference.rs"]
mod reference;
use reference::{display, linear, reference as expected, Rgb};
use sha2::{Digest, Sha256};
use std::{
    io::Read,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
};
use visualysium_core::{
    ops::{Curve, LevelChannel, LutDomain, OperationKind as Op},
    *,
};
use visualysium_formats::{native::*, recovery::*};

fn neutral_curves() -> Box<[[Curve; 4]; 3]> {
    Box::new(std::array::from_fn(|_| {
        std::array::from_fn(|_| Curve::default())
    }))
}
fn close(a: f64, b: f64, basic: bool, label: &str) {
    let (atol, rtol) = if basic { (2e-6, 2e-5) } else { (2e-5, 2e-4) };
    assert!(
        a.is_finite() && b.is_finite() && (a - b).abs() <= atol + rtol * b.abs(),
        "{label}: actual={a:.12e}, expected={b:.12e}, error={:.12e}",
        (a - b).abs()
    );
}
fn compare(actual: &[f32], source: &[f32], ops: &[Op], label: &str) {
    assert_eq!(actual.len(), source.len());
    let basic = ops
        .iter()
        .all(|o| matches!(o, Op::Exposure { .. } | Op::RgbGain { .. }));
    for (pixel, (a, s)) in actual
        .chunks_exact(4)
        .zip(source.chunks_exact(4))
        .enumerate()
    {
        let mut c = [s[0] as f64, s[1] as f64, s[2] as f64];
        for op in ops {
            c = expected(op, c).map(|x| x as f32 as f64);
        }
        assert_eq!(a[3].to_bits(), s[3].to_bits(), "{label} alpha {pixel}");
        for i in 0..3 {
            if s[3] > 1e-8 {
                close(
                    a[i] as f64,
                    c[i],
                    basic,
                    &format!("{label} straight {pixel}/{i}"),
                );
            }
            close(
                a[i] as f64 * s[3] as f64,
                c[i] * s[3] as f64,
                basic,
                &format!("{label} premultiplied {pixel}/{i}"),
            );
        }
    }
}
fn document(pixels: Vec<f32>, width: u32) -> (Document, MemoryBlobStore, LinearFrame) {
    let height = pixels.len() as u32 / 4 / width;
    let frame = LinearFrame::new(width, height, pixels, &ResourceLimits::default()).unwrap();
    // Canonical JSON admission for large parameters is intentionally separate
    // from the retained table charge; these are ceilings, not allocations/RSS.
    let resources = limits::Resources::new(512 << 20, 4usize << 30, 128 << 20, 1 << 20).unwrap();
    let store = MemoryBlobStore::with_resources(resources, 128 << 20, 0, None).unwrap();
    let record = stage_frame(
        &frame,
        None,
        "T016 immutable signed/HDR source".into(),
        &store,
        &CancelToken::default(),
    )
    .unwrap();
    let id = record.id();
    let sources = Arc::new(SourceStore::new(vec![record], store.shared()).unwrap());
    let doc = Document::new(
        DocumentState::from_source(id, &sources).unwrap(),
        sources,
        HistoryLimits::default(),
    )
    .unwrap();
    (doc, store, frame)
}
fn install(doc: &mut Document, at: usize, op: Op) {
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
fn request(doc: &Document, x: i64, width: u32, height: u32) -> RenderRequest {
    RenderRequest {
        snapshot: doc.snapshot(),
        preview: None,
        view_epoch: 16,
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
fn renderer(store: &MemoryBlobStore) -> Renderer {
    Renderer::new(
        RendererConfig {
            threads: 1,
            preference: BackendPreference::Cpu,
            ..Default::default()
        },
        store.shared(),
        None,
    )
    .unwrap()
}
fn probe(op: Op, colors: Vec<Rgb>) {
    drop(probe_frame(op, colors));
}
fn probe_frame(op: Op, colors: Vec<Rgb>) -> Arc<LinearFrame> {
    let pixels: Vec<f32> = colors
        .iter()
        .enumerate()
        .flat_map(|(i, c)| {
            [
                c[0] as f32,
                c[1] as f32,
                c[2] as f32,
                [0., 1e-9, 0.01, 0.5, 1.][i % 5],
            ]
        })
        .collect();
    // Repeat opaque observations so alpha-zero/tiny fixtures cannot hide a branch.
    let mut pixels = pixels;
    pixels.extend(
        colors
            .iter()
            .flat_map(|c| [c[0] as f32, c[1] as f32, c[2] as f32, 1.]),
    );
    let width = (pixels.len() / 4) as u32;
    let (mut doc, store, frame) = document(pixels, width);
    let direct = op.apply(&frame, &ResourceLimits::default()).unwrap();
    compare(
        direct.pixels(),
        frame.pixels(),
        std::slice::from_ref(&op),
        &format!("direct {}", op.tag()),
    );
    install(&mut doc, 0, op.clone());
    let r = renderer(&store);
    let actual = r.render(&doc.snapshot(), &CancelToken::default()).unwrap();
    compare(
        actual.pixels(),
        frame.pixels(),
        std::slice::from_ref(&op),
        &format!("public {}", op.tag()),
    );
    assert_eq!(actual.pixels(), direct.pixels(), "direct/tile {}", op.tag());
    actual
}
fn ramp(width: usize) -> Vec<Rgb> {
    (0..width)
        .map(|i| {
            let x = -4. + 20. * i as f64 / (width - 1) as f64;
            [x, 0.3 * x - 0.1, 1. - 0.2 * x]
        })
        .collect()
}
fn levels() -> [LevelChannel; 4] {
    [
        LevelChannel {
            input_black: -0.2,
            input_white: 1.4,
            gamma: 1.3,
            output_black: -0.1,
            output_white: 1.2,
        },
        LevelChannel {
            input_black: -0.1,
            input_white: 0.8,
            gamma: 0.7,
            output_black: 0.2,
            output_white: 1.3,
        },
        LevelChannel {
            input_black: -0.3,
            input_white: 1.1,
            gamma: 1.9,
            output_black: 1.1,
            output_white: -0.2,
        },
        LevelChannel {
            input_black: 0.1,
            input_white: 1.5,
            gamma: 0.9,
            output_black: -0.1,
            output_white: 0.7,
        },
    ]
}
fn table(edge: usize) -> Vec<[f32; 3]> {
    (0..edge.pow(3))
        .map(|i| {
            let r = (i % edge) as f32 / (edge - 1) as f32;
            let g = ((i / edge) % edge) as f32 / (edge - 1) as f32;
            let b = (i / (edge * edge)) as f32 / (edge - 1) as f32;
            [
                r * r + 0.2 * g - 0.1 * b,
                g * g + 0.3 * b + 0.1 * r,
                1.2 * b * b - 0.2 * r + 0.1 * g,
            ]
        })
        .collect()
}
fn lut(domain: LutDomain, shaper: bool, edge: usize) -> Op {
    Op::CubeLut {
        edge: edge as u16,
        shaper: shaper.then(|| vec![[-0.1, 0.1, 0.2], [0.4, 0.8, 0.3], [1.3, 1.1, 1.6]]),
        entries: table(edge),
        min: [-1., -0.5, -2.],
        max: [2., 1.5, 3.],
        domain,
    }
}
fn changed() -> Vec<Op> {
    let mut s = neutral_curves();
    for (scope, channels) in s.iter_mut().enumerate() {
        for (ch, c) in channels.iter_mut().enumerate() {
            c.nodes = vec![
                [0., 0.015 * (ch + 1) as f32],
                [0.23, 0.31],
                [0.71, 0.65 + scope as f32 * 0.03],
                [1., 1.02],
            ];
        }
    }
    vec![
        Op::Exposure { ev: 0.7 },
        Op::Brightness { amount: -0.13 },
        Op::Contrast { gain: 0.8 },
        Op::Gamma { gamma: 1.2 },
        Op::ShadowHighlight {
            shadow_ev: 1.3,
            highlight_ev: -0.8,
        },
        Op::BlackWhite {
            black: -0.2,
            white: 1.7,
        },
        Op::TemperatureTint {
            kelvin: 3500.,
            tint: -0.015,
            baseline_kelvin: 5200.,
            baseline_tint: 0.01,
        },
        Op::RgbGain {
            gains: [1.2, 0.7, 1.1],
        },
        Op::HueSaturation {
            degrees: 73.,
            saturation: 0.8,
        },
        Op::Vibrance { amount: 0.7 },
        Op::Levels { channels: levels() },
        Op::Curves { scopes: s },
        lut(LutDomain::LinearWorking, true, 3),
    ]
}
#[test]
fn all_photographic_controls_signed_hdr_endpoints_and_defaults() {
    let mut ops = vec![
        Op::Exposure { ev: -20. },
        Op::Exposure { ev: 20. },
        Op::Brightness { amount: -1. },
        Op::Brightness { amount: 1. },
        Op::Contrast { gain: 0. },
        Op::Contrast { gain: 4. },
        Op::Gamma { gamma: 0.05 },
        Op::Gamma { gamma: 10. },
        Op::ShadowHighlight {
            shadow_ev: -2.,
            highlight_ev: 2.,
        },
        Op::ShadowHighlight {
            shadow_ev: 2.,
            highlight_ev: -2.,
        },
        Op::BlackWhite {
            black: -16.,
            white: 16.,
        },
        Op::BlackWhite {
            black: 0.,
            white: 1e-5,
        },
        Op::RgbGain {
            gains: [0., 16., 1.],
        },
        Op::Vibrance { amount: -1. },
        Op::Vibrance { amount: 1. },
        Op::Levels { channels: levels() },
    ];
    for ch in 0..4 {
        for gamma in [0.05, 10.] {
            let mut channels = std::array::from_fn(|_| LevelChannel::default());
            channels[ch] = LevelChannel {
                input_black: -4.,
                input_white: 4.,
                gamma,
                output_black: 4.,
                output_white: -4.,
            };
            ops.push(Op::Levels { channels });
        }
    }
    ops.extend(changed().into_iter().take(11));
    for op in ops {
        probe(op, ramp(257));
    }
    let defaults = vec![
        Op::Exposure { ev: 0. },
        Op::Brightness { amount: 0. },
        Op::Contrast { gain: 1. },
        Op::Gamma { gamma: 1. },
        Op::ShadowHighlight {
            shadow_ev: 0.,
            highlight_ev: 0.,
        },
        Op::BlackWhite {
            black: 0.,
            white: 1.,
        },
        Op::RgbGain { gains: [1.; 3] },
        Op::HueSaturation {
            degrees: 0.,
            saturation: 1.,
        },
        Op::Vibrance { amount: 0. },
        Op::Levels {
            channels: std::array::from_fn(|_| LevelChannel::default()),
        },
        Op::Curves {
            scopes: neutral_curves(),
        },
    ];
    for op in defaults {
        for c in ramp(17) {
            let out = expected(&op, c);
            for i in 0..3 {
                close(out[i], c[i], false, "reference neutral");
            }
        }
        probe(op, ramp(257));
    }
    for domain in [LutDomain::LinearWorking, LutDomain::ExtendedDisplay] {
        let entries = (0..8)
            .map(|i| [(i & 1) as f32, ((i >> 1) & 1) as f32, ((i >> 2) & 1) as f32])
            .collect();
        probe(
            Op::CubeLut {
                edge: 2,
                shaper: Some(vec![[0.; 3], [1.; 3]]),
                entries,
                min: [0.; 3],
                max: [1.; 3],
                domain,
            },
            ramp(257),
        );
    }
}
#[test]
fn shadow_highlight_thresholds_overlap_and_signed_transfer_breakpoints() {
    let mut colors = vec![];
    for q in [-0.1, 0., 0.15, 0.35, 0.5, 0.65, 0.85, 1., 2.] {
        let c = [reference::decode(q); 3];
        let w = reference::weights(c);
        if q == 0.5 {
            assert!(w[1] > 0. && w[2] > 0.);
        }
        colors.push(c);
    }
    for q in [
        -0.040451, -0.04045, -0.040449, 0., 0.040449, 0.04045, 0.040451,
    ] {
        colors.push(linear([q, q * 0.5, q * 1.5]));
    }
    for x in [
        -0.00313081,
        -0.0031308,
        -0.00313079,
        0.00313079,
        0.0031308,
        0.00313081,
    ] {
        colors.push([x; 3]);
    }
    probe(
        Op::ShadowHighlight {
            shadow_ev: 1.7,
            highlight_ev: -1.1,
        },
        colors.clone(),
    );
    probe(Op::Brightness { amount: 0.01 }, colors.clone());
    probe(Op::Gamma { gamma: 1.4 }, colors);
}
#[test]
fn temperature_every_polynomial_branch_tint_normal_baseline_and_bradford_basis() {
    let mut invalid = 0;
    for t in [
        2000., 2221., 2222., 2223., 3999., 4000., 4001., 6504., 25000.,
    ] {
        for tint in [-0.1f32, -0.02, 0., 0.02, 0.1] {
            for (bt, bti) in [(6504., 0.), (3200., 0.013)] {
                let op = Op::TemperatureTint {
                    kelvin: t,
                    tint,
                    baseline_kelvin: bt,
                    baseline_tint: bti,
                };
                if reference::white(t as f64, tint as f64).is_none() {
                    invalid += 1;
                    assert!(matches!(op.validate(), Err(CoreError::InvalidParameter(_))));
                    continue;
                }
                let white = reference::solve(
                    reference::xyz(true),
                    reference::white(t as f64, tint as f64).unwrap(),
                );
                probe(
                    op,
                    vec![
                        [1., 0., 0.],
                        [0., 1., 0.],
                        [0., 0., 1.],
                        [-4., 16., 0.3],
                        white,
                    ],
                );
            }
        }
    }
    assert!(invalid > 0, "physical xy rejection is exercised");
    for (t, tint) in [
        (2000., -0.02),
        (2222., 0.),
        (4000., 0.02),
        (6504., 0.),
        (25000., 0.01),
    ] {
        let op = Op::TemperatureTint {
            kelvin: t,
            tint,
            baseline_kelvin: t,
            baseline_tint: tint,
        };
        probe(op.clone(), ramp(257));
        let frame =
            LinearFrame::new(1, 1, vec![-4., 16., 0.3, 0.5], &ResourceLimits::default()).unwrap();
        assert_eq!(
            op.apply(&frame, &ResourceLimits::default())
                .unwrap()
                .pixels(),
            frame.pixels(),
            "unchanged controls exact identity"
        );
    }
}
#[test]
fn hue_six_sectors_ties_wrap_grey_negative_value_and_chroma() {
    let wheel = [
        [1., 0., 0.],
        [1., 1., 0.],
        [0., 1., 0.],
        [0., 1., 1.],
        [0., 0., 1.],
        [1., 0., 1.],
    ];
    for degrees in [-180., -120., -60., -0.01, 0., 30., 60., 120., 180.] {
        for saturation in [0., 0.5, 1., 4.] {
            let mut colors = vec![];
            for offset in [-2., -1., 0., 2.] {
                for sector in 0..6 {
                    colors.push(linear(wheel[sector].map(|x| x + offset)));
                    colors.push(linear(std::array::from_fn(|i| {
                        offset + 0.5 * (wheel[sector][i] + wheel[(sector + 1) % 6][i])
                    })));
                }
            }
            colors.extend([-2., 0., 0.4, 3.].map(|x| linear([x; 3])));
            probe(
                Op::HueSaturation {
                    degrees,
                    saturation,
                },
                colors,
            );
        }
    }
}
#[test]
fn all_twelve_curves_knots_nonuniform_fc_shape_reversals_and_extrapolation() {
    let cases = vec![
        vec![[0., 0.], [0.13, 0.6], [0.51, 0.67], [1., 1.]],
        vec![[0., 0.], [0.5, 1.], [1., 0.]],
        vec![[0., 0.], [0.5, 0.], [1., 1.]],
        vec![[0.1, 0.], [0.3, 0.6], [1., 0.8]],
        vec![[0., 1.], [0.07, 0.2], [0.8, -0.3], [1., -1.]],
        vec![[0., -4.], [1., 4.]],
    ];
    // Exact analytical checks also validate the independently coded reference.
    let reversal = Curve {
        nodes: cases[1].clone(),
    };
    close(
        reference::curve(0.25, &reversal),
        0.625,
        false,
        "FC reversal reference",
    );
    let flat = Curve {
        nodes: cases[2].clone(),
    };
    assert_eq!(reference::curve(0.25, &flat), 0.);
    let limited = Curve {
        nodes: vec![[0., 0.], [0.5, 0.1], [1., 1.]],
    };
    close(
        reference::curve(0.25, &limited),
        0.05 - 0.05 * 3. / 26f64.sqrt(),
        false,
        "radius-three reference",
    );
    for scope in 0..3 {
        for channel in 0..4 {
            for nodes in &cases {
                let curve = Curve {
                    nodes: nodes.clone(),
                };
                // The normative no-overshoot/monotonic shape is checked densely,
                // separately from equality to the deterministic cubic recipe.
                let mut samples = vec![-1., 0., 0.025, 0.2, 0.4, 0.75, 1., 1.8];
                for pair in nodes.windows(2) {
                    let mut last = pair[0][1] as f64;
                    for step in 0..=32 {
                        let x = pair[0][0] as f64
                            + (pair[1][0] as f64 - pair[0][0] as f64) * step as f64 / 32.;
                        samples.push(x);
                        let y = reference::curve(x, &curve);
                        let lo = pair[0][1].min(pair[1][1]) as f64;
                        let hi = pair[0][1].max(pair[1][1]) as f64;
                        assert!(
                            y >= lo - 1e-12 && y <= hi + 1e-12,
                            "reference shape x={x}, y={y}, interval={pair:?}"
                        );
                        assert!((y - last) * (pair[1][1] - pair[0][1]) as f64 >= -1e-12);
                        last = y;
                    }
                }
                let mut scopes = neutral_curves();
                scopes[scope][channel] = curve;
                samples.extend(nodes.iter().map(|p| p[0] as f64));
                let colors: Vec<_> = samples
                    .iter()
                    .map(|&x| {
                        let mut d = [x; 3];
                        if scope > 0 {
                            // Force the local weight to one, including both
                            // extrapolation ends. Grey HDR would make the
                            // shadow curve invisible above its active range.
                            if channel > 0 {
                                d = [if scope == 1 { -4. } else { 4. }; 3];
                                d[channel - 1] = x;
                            } else {
                                d = [4., 8., 16., 32., 64.]
                                    .into_iter()
                                    .map(|size| {
                                        let red = if scope == 1 { -size } else { size };
                                        [red, (x - 0.2126 * red) / 0.7152, 0.]
                                    })
                                    .find(|&d| reference::weights(linear(d))[scope] > 0.999999)
                                    .expect("master fixture with active local scope");
                            }
                        }
                        let c = linear(d).map(|v| v as f32 as f64);
                        assert!(reference::weights(c)[scope] > 0.999999);
                        c
                    })
                    .collect();
                let actual = probe_frame(Op::Curves { scopes }, colors.clone());
                let opaque = &actual.pixels()[colors.len() * 4..];
                let observed: Vec<f64> = opaque
                    .chunks_exact(4)
                    .map(|p| {
                        let d = display([p[0] as f64, p[1] as f64, p[2] as f64]);
                        if channel == 0 {
                            reference::dot(d, [0.2126, 0.7152, 0.0722])
                        } else {
                            d[channel - 1]
                        }
                    })
                    .collect();
                // Public results also satisfy the shape requirement in D,
                // independently of agreement with the f64 cubic equation.
                for (pair, values) in nodes.windows(2).zip(observed[8..].chunks_exact(33)) {
                    let lo = pair[0][1].min(pair[1][1]) as f64;
                    let hi = pair[0][1].max(pair[1][1]) as f64;
                    for &value in values {
                        assert!(value >= lo - 2e-4 && value <= hi + 2e-4);
                    }
                    for adjacent in values.windows(2) {
                        assert!(
                            (adjacent[1] - adjacent[0]) * (pair[1][1] - pair[0][1]) as f64 >= -2e-4
                        );
                    }
                }
            }
        }
    }
    let mut scopes = neutral_curves();
    scopes[2][3].nodes = (0..64)
        .map(|i| [i as f32 / 63., 1. - 2. * i as f32 / 63.])
        .collect();
    probe(Op::Curves { scopes }, ramp(257));
}
#[test]
fn combined_curves_scope_order_and_once_per_scope_fixed_original_weights() {
    for active in 1..4 {
        let mut scopes = neutral_curves();
        for (s, channels) in scopes.iter_mut().enumerate() {
            channels[0].nodes = vec![[0., 0.05 * (s + 1) as f32], [1., 1.05 + 0.05 * s as f32]];
            channels[active].nodes = vec![[0., -0.04], [1., 1.3 + 0.1 * s as f32]];
        }
        let c = [0.12, 0.15, 0.18];
        let w = reference::weights(c);
        assert!(w[1] > 0. && w[2] > 0.);
        let correct = reference::curves(c, &scopes);
        // Explicit wrong-model witnesses: independent substep weighting,
        // dynamic weights, and reversed scope order all differ visibly.
        let mut sub = display(c);
        let mut dynamic = sub;
        let mut reverse = sub;
        for s in 0..3 {
            let y = reference::dot(sub, [0.2126, 0.7152, 0.0722]);
            let delta = reference::curve(y, &scopes[s][0]) - y;
            sub = sub.map(|x| x + w[s] * delta);
            for ch in 0..3 {
                sub[ch] += w[s] * (reference::curve(sub[ch], &scopes[s][ch + 1]) - sub[ch]);
            }
            let dw = reference::weights(linear(dynamic))[s];
            let next = reference::curve_scope(dynamic, &scopes[s]);
            dynamic = std::array::from_fn(|i| dynamic[i] + dw * (next[i] - dynamic[i]));
            let rs = 2 - s;
            let next = reference::curve_scope(reverse, &scopes[rs]);
            reverse = std::array::from_fn(|i| reverse[i] + w[rs] * (next[i] - reverse[i]));
        }
        for wrong in [sub, dynamic, reverse] {
            let wrong = linear(wrong);
            assert!(
                (0..3).any(|i| (wrong[i] - correct[i]).abs() > 0.001),
                "fixture must distinguish scope semantics"
            );
        }
        probe(
            Op::Curves { scopes },
            vec![c, [0.02, 0.04, 0.06], [0.8, 0.6, 0.9], [-4., 16., 2.]],
        );
    }
}
#[test]
fn tetrahedral_lut_six_orders_ties_corners_each_shaper_domain_and_boundary_cell() {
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
        [-0.2; 3],
        [1.2; 3],
    ];
    points.extend((0..8).map(|i| [(i & 1) as f64, ((i >> 1) & 1) as f64, ((i >> 2) & 1) as f64]));
    points.extend([[0.5, 0.5, 0.5], [1., 0.5, 0.], [-1., 2., 0.7]]);
    for domain in [LutDomain::LinearWorking, LutDomain::ExtendedDisplay] {
        for edge in [2, 3, 5] {
            for shaper in [false, true] {
                let colors = points
                    .iter()
                    .map(|p| {
                        let d = [-1. + 3. * p[0], -0.5 + 2. * p[1], -2. + 5. * p[2]];
                        if matches!(domain, LutDomain::ExtendedDisplay) {
                            linear(d)
                        } else {
                            d
                        }
                    })
                    .collect();
                probe(lut(domain, shaper, edge), colors);
            }
        }
    }
    // Nonlinear corner table distinguishes all tetrahedra from trilinear.
    let corner: Vec<_> = (0..8)
        .map(|i| {
            [
                i as f32 * i as f32 / 9.,
                (i as f32 * 0.7).sin(),
                2. - i as f32 / 3.,
            ]
        })
        .collect();
    for domain in [LutDomain::LinearWorking, LutDomain::ExtendedDisplay] {
        let colors = points
            .iter()
            .map(|&p| {
                if matches!(domain, LutDomain::ExtendedDisplay) {
                    linear(p)
                } else {
                    p
                }
            })
            .collect();
        probe(
            Op::CubeLut {
                edge: 2,
                shaper: None,
                entries: corner.clone(),
                min: [0.; 3],
                max: [1.; 3],
                domain,
            },
            colors,
        );
    }
}
fn blob_bytes(snapshot: &DocumentSnapshot) -> Vec<(ContentHash, Vec<u8>)> {
    snapshot
        .sources
        .records()
        .flat_map(|r| r.tiles())
        .map(|t| {
            let mut bytes = vec![];
            snapshot
                .sources
                .blobs()
                .open(t.hash)
                .unwrap()
                .read_to_end(&mut bytes)
                .unwrap();
            (t.hash, bytes)
        })
        .collect()
}
#[test]
fn ordered_public_stacks_fixed_seed_full_roi_cache_history_and_archival_source() {
    for width in [257u32, 513] {
        let mut seed = 0xf016_cafeu32;
        let pixels = (0..width * 3)
            .flat_map(|i| {
                let mut p = [0.; 4];
                for x in &mut p[..3] {
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    *x = -4. + 20. * seed as f32 / u32::MAX as f32;
                }
                p[3] = [0., 1e-9, 0.01, 0.5, 1.][i as usize % 5];
                p
            })
            .collect();
        let (mut doc, store, frame) = document(pixels, width);
        let original = doc.snapshot();
        let before = blob_bytes(&original);
        let r = renderer(&store);
        let ops = changed();
        for (at, op) in ops.iter().enumerate() {
            install(&mut doc, at, op.clone());
            let output = r.render(&doc.snapshot(), &CancelToken::default()).unwrap();
            compare(
                output.pixels(),
                frame.pixels(),
                &ops[..=at],
                "ordered mixed stack",
            );
        }
        let full = r.render(&doc.snapshot(), &CancelToken::default()).unwrap();
        let roi = r
            .submit(request(&doc, 256, width - 256, 3))
            .unwrap()
            .wait()
            .unwrap();
        for (coord, tile) in &roi.pixels.tiles {
            for y in 0..tile.height() {
                for x in 0..tile.width() {
                    let index = ((y * width + coord.x * 256 + x) * 4) as usize;
                    assert_eq!(tile.sample(x, y), &full.pixels()[index..index + 4]);
                }
            }
        }
        let old_keys = dependency_plan(request(&doc, 0, width, 3)).unwrap().outputs;
        let mut changed_ops = ops.clone();
        changed_ops[0] = Op::Exposure { ev: -0.8 };
        let prior = doc.snapshot().state_id;
        install(&mut doc, 0, changed_ops[0].clone());
        let new_keys = dependency_plan(request(&doc, 0, width, 3)).unwrap().outputs;
        assert_ne!(old_keys, new_keys);
        let changed = r.render(&doc.snapshot(), &CancelToken::default()).unwrap();
        compare(
            changed.pixels(),
            frame.pixels(),
            &changed_ops,
            "changed warm cache",
        );
        assert_ne!(changed.pixels(), full.pixels());
        let fresh = renderer(&store)
            .render(&doc.snapshot(), &CancelToken::default())
            .unwrap();
        assert_eq!(fresh.pixels(), changed.pixels());
        doc.undo().unwrap();
        assert_eq!(doc.snapshot().state_id, prior);
        assert_eq!(
            r.render(&doc.snapshot(), &CancelToken::default())
                .unwrap()
                .pixels(),
            full.pixels()
        );
        doc.redo().unwrap();
        assert_eq!(
            r.render(&doc.snapshot(), &CancelToken::default())
                .unwrap()
                .pixels(),
            changed.pixels()
        );
        assert_eq!(blob_bytes(&doc.snapshot()), before);
        assert_eq!(
            r.render(&original, &CancelToken::default())
                .unwrap()
                .pixels(),
            frame.pixels()
        );
        // Hidden RGB remains archival, even though its premultiplied
        // contribution and tiny-alpha contribution obey the visible oracle.
        assert!(frame
            .pixels()
            .chunks_exact(4)
            .any(|p| p[3] == 0. && p[..3].iter().any(|x| *x != 0.)));
    }
    // A direct numerical witness proves the selected stack is noncommutative.
    let c = [0.2, 0.4, 0.7];
    let a = Op::Brightness { amount: 0.2 };
    let b = Op::Gamma { gamma: 2. };
    let ab = expected(&b, expected(&a, c));
    let ba = expected(&a, expected(&b, c));
    assert!((0..3).any(|i| (ab[i] - ba[i]).abs() > 0.01));
}
struct InspectBackend {
    owners: Mutex<Vec<Arc<SharedOperation>>>,
    calls: AtomicUsize,
    fail: bool,
}
impl RenderBackend for InspectBackend {
    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            generation: 16,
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
        self.calls.fetch_add(1, Ordering::SeqCst);
        assert!(
            !self.fail,
            "rejecting budget must refuse before backend dispatch"
        );
        let mut out = vec![];
        for task in &plan.tasks {
            if let TileStage::SharedOperation(owner) = &task.stage {
                assert!(matches!(
                    owner.kind(),
                    Op::Curves { .. } | Op::CubeLut { .. }
                ));
                assert_eq!(task.dependencies.len(), 1);
                assert_eq!(task.dependencies[0].halo, 0);
                assert_eq!(
                    task.kernel,
                    if matches!(owner.kind(), Op::CubeLut { .. }) {
                        KernelKind::Lut
                    } else {
                        KernelKind::Colour
                    }
                );
                self.owners.lock().unwrap().push(owner.clone());
            }
            let tile = ctx.execute_cpu(task)?;
            out.push(ctx.publish(task, tile)?);
        }
        Ok(RenderedTiles {
            generation: 16,
            tiles: out,
        })
    }
}
#[test]
fn large_lut_multitile_parameter_admission_shared_owner_output_and_last_release() {
    let pixels = (0..513 * 257)
        .flat_map(|i| {
            [
                0.2 + (i % 7) as f32 * 0.01,
                0.3,
                0.4,
                [0., 1e-9, 0.01, 0.5, 1.][i % 5],
            ]
        })
        .collect();
    let (mut doc, store, frame) = document(pixels, 513);
    let op = lut(LutDomain::LinearWorking, true, 65);
    let table_bytes = 65usize.pow(3) * 12;
    install(&mut doc, 0, op.clone());
    let resources = store.resources();
    let baseline = resources.cpu.used();
    let plan = dependency_plan(request(&doc, 0, 513, 257)).unwrap();
    let owners: Vec<_> = plan
        .tasks
        .iter()
        .filter_map(|t| {
            if let TileStage::SharedOperation(o) = &t.stage {
                Some(o)
            } else {
                None
            }
        })
        .collect();
    assert_eq!(owners.len(), 6);
    assert!(owners.iter().all(|o| Arc::ptr_eq(o, owners[0])));
    assert_eq!(
        canonical_bytes_in(owners[0].kind(), &resources)
            .unwrap()
            .as_ref(),
        canonical_bytes_in(&op, &resources).unwrap().as_ref()
    );
    let retained = owners[0].clone();
    let weak = Arc::downgrade(&retained);
    let task = plan
        .tasks
        .iter()
        .find(|t| matches!(t.stage, TileStage::SharedOperation(_)))
        .unwrap()
        .clone();
    let delta = resources.cpu.used() - baseline;
    assert!(
        delta >= table_bytes && delta < table_bytes + 1_048_576,
        "retained delta {delta}, table {table_bytes}"
    );
    drop(plan);
    drop(retained);
    assert!(weak.upgrade().is_some());
    assert!(resources.cpu.used() >= baseline + table_bytes);
    drop(task);
    assert!(weak.upgrade().is_none());
    assert_eq!(resources.cpu.used(), baseline);
    let rejecting = Arc::new(InspectBackend {
        owners: Mutex::new(vec![]),
        calls: AtomicUsize::new(0),
        fail: true,
    });
    let rejected_renderer = Renderer::new(
        RendererConfig {
            threads: 1,
            preference: BackendPreference::Gpu,
            cpu_resident: 1024,
            ..Default::default()
        },
        store.shared(),
        Some(rejecting.clone()),
    )
    .unwrap();
    let error = rejected_renderer
        .submit(request(&doc, 0, 513, 257))
        .unwrap()
        .wait()
        .err()
        .unwrap();
    assert!(matches!(
        error,
        RenderError::Core(CoreError::ResourceLimit(_)) | RenderError::OutOfMemory
    ));
    assert_eq!(rejecting.calls.load(Ordering::SeqCst), 0);
    assert_eq!(resources.cpu.used(), baseline);
    drop(rejected_renderer);
    drop(rejecting);
    let backend = Arc::new(InspectBackend {
        owners: Mutex::new(vec![]),
        calls: AtomicUsize::new(0),
        fail: false,
    });
    let r = Renderer::new(
        RendererConfig {
            threads: 1,
            preference: BackendPreference::Gpu,
            cpu_resident: 128 << 20,
            ..Default::default()
        },
        store.shared(),
        Some(backend.clone()),
    )
    .unwrap();
    let result = r
        .submit(request(&doc, 0, 513, 257))
        .unwrap()
        .wait()
        .unwrap();
    let held = backend.owners.lock().unwrap();
    assert_eq!(held.len(), 6);
    assert!(held.iter().all(|o| Arc::ptr_eq(o, &held[0])));
    let weak = Arc::downgrade(&held[0]);
    drop(held);
    assert_eq!(result.pixels.tiles.len(), 6);
    for (coord, tile) in &result.pixels.tiles {
        for y in 0..tile.height() {
            for x in 0..tile.width() {
                let p = tile.sample(x, y);
                let index = (((coord.y * 256 + y) * 513 + coord.x * 256 + x) * 4) as usize;
                compare(
                    p,
                    &frame.pixels()[index..index + 4],
                    std::slice::from_ref(&op),
                    "large LUT public tile",
                );
            }
        }
    }
    let output_tile = result.pixels.tiles[0].1.clone();
    drop(r);
    drop(doc);
    drop(store);
    drop(frame);
    drop(result);
    assert!(
        weak.upgrade().is_some(),
        "external backend owner keeps actual parameter carrier alive"
    );
    assert!(resources.cpu.used() >= table_bytes + 1_048_576);
    backend.owners.lock().unwrap().clear();
    assert!(weak.upgrade().is_none());
    assert_eq!(
        resources.cpu.used(),
        1_048_576,
        "only externally retained output tile remains"
    );
    drop(output_tile);
    drop(backend);
    assert_eq!(resources.cpu.used(), 0);
    assert_eq!(resources.gpu.used(), 0);
    println!("T016 65^3 LUT six tiles: table={table_bytes}, retained plan delta={delta}, final CPU/GPU=0");
}
#[test]
fn curves_and_lut_backend_transport_rejecting_budget_and_precancel() {
    for op in [
        changed().remove(11),
        lut(LutDomain::ExtendedDisplay, true, 17),
    ] {
        let colors = ramp(257);
        let pixels = colors
            .iter()
            .flat_map(|c| [c[0] as f32, c[1] as f32, c[2] as f32, 1.])
            .collect();
        let (mut doc, store, frame) = document(pixels, 257);
        install(&mut doc, 0, op.clone());
        let backend = Arc::new(InspectBackend {
            owners: Mutex::new(vec![]),
            calls: AtomicUsize::new(0),
            fail: false,
        });
        let r = Renderer::new(
            RendererConfig {
                threads: 1,
                preference: BackendPreference::Gpu,
                ..Default::default()
            },
            store.shared(),
            Some(backend.clone()),
        )
        .unwrap();
        let out = r.render(&doc.snapshot(), &CancelToken::default()).unwrap();
        compare(
            out.pixels(),
            frame.pixels(),
            std::slice::from_ref(&op),
            "public shared backend",
        );
        assert_eq!(backend.owners.lock().unwrap().len(), 2);
        drop(r);
        backend.owners.lock().unwrap().clear();
        let fail = Arc::new(InspectBackend {
            owners: Mutex::new(vec![]),
            calls: AtomicUsize::new(0),
            fail: true,
        });
        let reject = Renderer::new(
            RendererConfig {
                threads: 1,
                preference: BackendPreference::Gpu,
                cpu_resident: 1024,
                ..Default::default()
            },
            store.shared(),
            Some(fail.clone()),
        )
        .unwrap();
        let base = store.resources().cpu.used();
        let error = reject
            .submit(request(&doc, 0, 257, 1))
            .unwrap()
            .wait()
            .err()
            .unwrap();
        assert!(
            matches!(
                error,
                RenderError::Core(CoreError::ResourceLimit(_)) | RenderError::OutOfMemory
            ),
            "{error:?}"
        );
        assert_eq!(fail.calls.load(Ordering::SeqCst), 0);
        assert_eq!(store.resources().cpu.used(), base);
        let q = request(&doc, 0, 257, 1);
        q.cancel.cancel();
        assert!(matches!(reject.submit(q), Err(CoreError::Cancelled)));
        assert_eq!(fail.calls.load(Ordering::SeqCst), 0);
    }
}
#[test]
fn typed_invalid_parameters_numeric_overflow_and_native_failure_visibility() {
    let mut invalid = vec![
        Op::Exposure { ev: 20.001 },
        Op::Brightness { amount: f32::NAN },
        Op::Contrast { gain: -0.01 },
        Op::Gamma { gamma: 0. },
        Op::ShadowHighlight {
            shadow_ev: 2.01,
            highlight_ev: 0.,
        },
        Op::BlackWhite {
            black: 1.,
            white: 0.,
        },
        Op::BlackWhite {
            black: 0.,
            white: 1e-6,
        },
        Op::TemperatureTint {
            kelvin: 1999.,
            tint: 0.,
            baseline_kelvin: 6504.,
            baseline_tint: 0.,
        },
        Op::TemperatureTint {
            kelvin: 6504.,
            tint: 0.101,
            baseline_kelvin: 6504.,
            baseline_tint: 0.,
        },
        Op::RgbGain {
            gains: [1., f32::INFINITY, 1.],
        },
        Op::HueSaturation {
            degrees: 181.,
            saturation: 1.,
        },
        Op::HueSaturation {
            degrees: 0.,
            saturation: 4.01,
        },
        Op::Vibrance { amount: -1.01 },
    ];
    for field in 0..5 {
        let mut channels = std::array::from_fn(|_| LevelChannel::default());
        match field {
            0 => channels[0].input_white = 0.,
            1 => channels[1].gamma = 10.01,
            2 => channels[2].output_black = -4.01,
            3 => channels[3].input_black = f32::NAN,
            _ => channels[0].output_white = 4.01,
        };
        invalid.push(Op::Levels { channels });
    }
    for nodes in [
        vec![[0.5, 0.], [0.5, 1.]],
        vec![[0., 0.], [1., 4.01]],
        vec![[0., 0.]],
        (0..65).map(|i| [i as f32 / 64., 0.]).collect(),
    ] {
        let mut s = neutral_curves();
        s[1][2].nodes = nodes;
        invalid.push(Op::Curves { scopes: s });
    }
    for mode in 0..5 {
        let mut op = lut(LutDomain::LinearWorking, true, 2);
        if let Op::CubeLut {
            edge,
            entries,
            min,
            max,
            shaper,
            ..
        } = &mut op
        {
            match mode {
                0 => *edge = 1,
                1 => {
                    entries.pop();
                }
                2 => min[0] = max[0],
                3 => entries[0][1] = f32::INFINITY,
                _ => *shaper = Some(vec![[0.; 3]]),
            }
        }
        invalid.push(op);
    }
    for op in invalid {
        assert!(
            matches!(op.validate(), Err(CoreError::InvalidParameter(_))),
            "{}",
            op.tag()
        );
        assert!(matches!(
            Operation::new(op),
            Err(CoreError::InvalidParameter(_))
        ));
    }
    let temp = Temp::new();
    for op in [
        Op::Exposure { ev: 20. },
        Op::RgbGain { gains: [16.; 3] },
        Op::Gamma { gamma: 0.05 },
    ] {
        let (mut doc, store, frame) = document(vec![f32::MAX, 1., 1., 1.], 1);
        let old = doc.snapshot();
        install(&mut doc, 0, op.clone());
        let project = doc.project_hash().unwrap();
        assert_eq!(
            op.apply(&frame, &ResourceLimits::default()).unwrap_err(),
            CoreError::NumericFailure
        );
        assert!(matches!(
            renderer(&store).render(&doc.snapshot(), &CancelToken::default()),
            Err(CoreError::NumericFailure)
        ));
        let path = temp.0.join(format!("overflow-{}.vlys", op.tag()));
        let error = save_native(
            &doc.capture_project().unwrap(),
            &path,
            &SaveOptions::default(),
            &CancelToken::default(),
        )
        .err()
        .unwrap();
        assert!(
            matches!(
                error,
                SaveError::BeforeReplace(visualysium_formats::FormatError::Core(
                    CoreError::NumericFailure
                ))
            ),
            "must not become unavailable: {error:?}"
        );
        assert!(!path.exists());
        assert_eq!(doc.project_hash().unwrap(), project);
        assert_eq!(blob_bytes(&old), blob_bytes(&doc.snapshot()));
    }
    let (mut doc, store, _) = document(vec![0.1, 0.2, 0.3, 1.], 1);
    install(&mut doc, 0, Op::Brightness { amount: 0.1 });
    let token = CancelToken::default();
    token.cancel();
    assert!(matches!(
        renderer(&store).render(&doc.snapshot(), &token),
        Err(CoreError::Cancelled)
    ));
    assert!(matches!(
        save_native(
            &doc.capture_project().unwrap(),
            &temp.0.join("cancel.vlys"),
            &SaveOptions::default(),
            &token
        ),
        Err(SaveError::BeforeReplace(
            visualysium_formats::FormatError::Core(CoreError::Cancelled)
        ))
    ));
}
struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        static N: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "vlys-T016-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .unwrap();
        Self(path)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}
fn oracle(path: &Path) -> serde_json::Value {
    let output = Command::new("python3")
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .arg(root().join("tests/acceptance/native_archive_oracle.py"))
        .arg("inspect")
        .arg(path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}
fn png_reference(path: &Path, source: &[f32], ops: &[Op]) {
    let inspected = oracle(path);
    let actual = inspected["preview"]["rgba"].as_array().unwrap();
    assert_eq!(actual.len(), source.len());
    for (p, (s, a)) in source
        .chunks_exact(4)
        .zip(actual.chunks_exact(4))
        .enumerate()
    {
        let mut c = [s[0] as f64, s[1] as f64, s[2] as f64];
        for op in ops {
            c = expected(op, c).map(|x| x as f32 as f64);
        }
        let d = display(c);
        for i in 0..3 {
            let e = (d[i].clamp(0., 1.) * 255.).round_ties_even() as i64;
            let v = a[i].as_i64().unwrap();
            assert!((v - e).abs() <= 1, "PNG {p}/{i}: actual {v}, expected {e}");
        }
        assert_eq!(
            a[3].as_u64().unwrap(),
            (s[3] as f64 * 255.).round_ties_even() as u64
        );
    }
}
fn native_operation_case(case: usize) {
    let temp = Temp::new();
    let ops = changed();
    assert_eq!(ops.len(), 13);
    assert!(ops.iter().all(reference::supported));
    let op = ops.into_iter().nth(case).unwrap();
    let pixels = ramp(257)
        .iter()
        .enumerate()
        .flat_map(|(i, c)| {
            [
                c[0] as f32,
                c[1] as f32,
                c[2] as f32,
                [0., 1e-9, 0.01, 0.5, 1.][i % 5],
            ]
        })
        .collect();
    let (mut doc, store, frame) = document(pixels, 257);
    let initial = doc.snapshot().state_id;
    let sources = blob_bytes(&doc.snapshot());
    install(&mut doc, 0, op.clone());
    let current = doc.snapshot().state_id;
    let capture = doc.capture_project().unwrap();
    let canonical = canonical_bytes(&capture).unwrap();
    let path = temp.0.join(format!("op-{case}.vlys"));
    save_native(
        &capture,
        &path,
        &SaveOptions::default(),
        &CancelToken::default(),
    )
    .unwrap();
    png_reference(&path, frame.pixels(), std::slice::from_ref(&op));
    let recovery = Temp::new();
    let mut session = RecoverySession::open_private(&recovery.0, SaveOptions::default()).unwrap();
    session.replay(&store, &CancelToken::default()).unwrap();
    session.queue(&capture, std::time::Instant::now()).unwrap();
    session
        .flush(std::time::Instant::now(), &CancelToken::default())
        .unwrap();
    drop(session);
    let sink = MemoryBlobStore::memory(128 << 20).unwrap();
    let mut loaded = load_native(
        &path,
        &LoadOptions::default(),
        &sink,
        &CancelToken::default(),
    )
    .unwrap();
    assert!(loaded.preview_available);
    assert_eq!(
        canonical_bytes(&loaded.document.capture_project().unwrap())
            .unwrap()
            .as_ref(),
        canonical.as_ref()
    );
    assert_eq!(blob_bytes(&loaded.document.snapshot()), sources);
    let r = renderer(&sink);
    compare(
        r.render(&loaded.document.snapshot(), &CancelToken::default())
            .unwrap()
            .pixels(),
        frame.pixels(),
        std::slice::from_ref(&op),
        "native reload reference",
    );
    loaded.document.undo().unwrap();
    assert_eq!(loaded.document.snapshot().state_id, initial);
    assert_eq!(
        r.render(&loaded.document.snapshot(), &CancelToken::default())
            .unwrap()
            .pixels(),
        frame.pixels()
    );
    loaded.document.redo().unwrap();
    assert_eq!(loaded.document.snapshot().state_id, current);
    compare(
        r.render(&loaded.document.snapshot(), &CancelToken::default())
            .unwrap()
            .pixels(),
        frame.pixels(),
        std::slice::from_ref(&op),
        "native redo reference",
    );
    let recovered_store = MemoryBlobStore::memory(128 << 20).unwrap();
    let mut reopened = RecoverySession::open_private(&recovery.0, SaveOptions::default()).unwrap();
    let replay = reopened
        .replay(&recovered_store, &CancelToken::default())
        .unwrap();
    assert_eq!(replay.status, ReplayStatus::Complete);
    let recovered = replay.project.unwrap();
    assert_eq!(
        canonical_bytes(&recovered.document.capture_project().unwrap())
            .unwrap()
            .as_ref(),
        canonical.as_ref()
    );
    compare(
        renderer(&recovered_store)
            .render(&recovered.document.snapshot(), &CancelToken::default())
            .unwrap()
            .pixels(),
        frame.pixels(),
        std::slice::from_ref(&op),
        "recovery reference",
    );
    println!(
        "T016 native {}: {}",
        op.tag(),
        oracle(&path)["archive_sha256"]
    );
}
macro_rules! native_cases {
    ($($name:ident: $index:expr),+ $(,)?) => {$(
        #[test]
        fn $name() { native_operation_case($index); }
    )+};
}
native_cases! {
    native_exposure: 0,
    native_brightness: 1,
    native_contrast: 2,
    native_gamma: 3,
    native_shadow_highlight: 4,
    native_black_white: 5,
    native_temperature_tint: 6,
    native_rgb_gain: 7,
    native_hue_saturation: 8,
    native_vibrance: 9,
    native_levels: 10,
    native_curves: 11,
    native_cube_lut: 12,
}
#[test]
fn prior_unavailable_v1_is_read_verbatim_and_resaved_with_independent_png() {
    let prior = root().join("results/T015-evidence/pre-t015-brightness-unavailable-v1.vlys");
    let bytes = std::fs::read(&prior).unwrap();
    assert_eq!(bytes.len(), 4915);
    assert_eq!(
        format!("{:x}", Sha256::digest(&bytes)),
        "6d33fb6caaa2f18b0dacfe489cf9c5b5f83d35d9cf52f8ed8f74e5e9121775fc"
    );
    let inspected = oracle(&prior);
    assert!(inspected["preview"].is_null());
    let sink = MemoryBlobStore::memory(128 << 20).unwrap();
    let loaded = load_native(
        &prior,
        &LoadOptions::default(),
        &sink,
        &CancelToken::default(),
    )
    .unwrap();
    assert!(!loaded.preview_available);
    assert!(
        matches!(&loaded.preview_status,PreviewStatus::Unavailable(PreviewUnavailableReason::UnimplementedOperation{tag,version:1}) if tag=="Brightness")
    );
    let capture = loaded.document.capture_project().unwrap();
    let canonical = canonical_bytes(&capture).unwrap();
    let state = loaded.document.snapshot();
    // Read the fixture's persisted typed operation and native float source;
    // expectation math still uses only this suite's independent equations.
    let layer = state.state.layer(state.state.roots()[0]).unwrap();
    let LayerKind::Raster { ops, .. } = &layer.kind else {
        panic!("prior fixture must be raster");
    };
    assert_eq!(ops.len(), 1);
    let op = ops[0].kind.clone();
    assert!(matches!(op, Op::Brightness { .. }));
    let source = blob_bytes(&state);
    assert_eq!(source.len(), 1);
    let raw = &source[0].1;
    let pixels: Vec<f32> = raw[16..]
        .chunks_exact(4)
        .map(|x| f32::from_le_bytes(x.try_into().unwrap()))
        .collect();
    let temp = Temp::new();
    let path = temp.0.join("supported.vlys");
    save_native(
        &capture,
        &path,
        &loaded.save_options(),
        &CancelToken::default(),
    )
    .unwrap();
    png_reference(&path, &pixels, std::slice::from_ref(&op));
    let second = MemoryBlobStore::memory(128 << 20).unwrap();
    let current = load_native(
        &path,
        &LoadOptions::default(),
        &second,
        &CancelToken::default(),
    )
    .unwrap();
    assert!(current.preview_available);
    assert_eq!(
        canonical_bytes(&current.document.capture_project().unwrap())
            .unwrap()
            .as_ref(),
        canonical.as_ref()
    );
    assert_eq!(blob_bytes(&current.document.snapshot()), source);
    assert_eq!(std::fs::read(prior).unwrap(), bytes);
}

#[test]
fn prepared_merge_authenticates_independently_checked_public_results() {
    for op in changed() {
        let pixels = ramp(257)
            .iter()
            .enumerate()
            .flat_map(|(i, c)| {
                [
                    c[0] as f32,
                    c[1] as f32,
                    c[2] as f32,
                    [0., 1e-9, 0.01, 0.5, 1.][i % 5],
                ]
            })
            .collect();
        let (mut doc, store, frame) = document(pixels, 257);
        let old_source = doc.snapshot().state.source();
        let layer = doc.snapshot().state.roots()[0];
        install(&mut doc, 0, op.clone());
        let before = doc.snapshot().state_id;
        assert!(matches!(
            PreparedMerge::new(&doc.snapshot(), vec![layer], old_source),
            Err(CoreError::StalePreimage)
        ));
        let r = renderer(&store);
        let actual = r.render(&doc.snapshot(), &CancelToken::default()).unwrap();
        compare(
            actual.pixels(),
            frame.pixels(),
            std::slice::from_ref(&op),
            "pre-merge independent reference",
        );
        // Exact public output authenticates the internal evaluator only after
        // it has passed the independent numerical reference above.
        let staged = stage_frame(
            &actual,
            None,
            "T016 verified merge".into(),
            &store,
            &CancelToken::default(),
        )
        .unwrap();
        let source = staged.id();
        doc.install_source(staged).unwrap();
        let prepared = PreparedMerge::new(&doc.snapshot(), vec![layer], source).unwrap();
        doc.apply(
            doc.revision(),
            EditCommand::Merge {
                layers: vec![layer],
                rendered: prepared,
            },
        )
        .unwrap();
        let merged = doc.snapshot().state_id;
        assert_eq!(
            r.render(&doc.snapshot(), &CancelToken::default())
                .unwrap()
                .pixels(),
            actual.pixels()
        );
        doc.undo().unwrap();
        assert_eq!(doc.snapshot().state_id, before);
        doc.redo().unwrap();
        assert_eq!(doc.snapshot().state_id, merged);
        compare(
            r.render(&doc.snapshot(), &CancelToken::default())
                .unwrap()
                .pixels(),
            frame.pixels(),
            std::slice::from_ref(&op),
            "merge redo reference",
        );
    }
}

#[test]
fn native_save_never_cancels_an_uncancelled_caller_token() {
    let temp = Temp::new();
    let mut observations = vec![];
    for (tag, op) in [
        ("brightness", Op::Brightness { amount: 0.1 }),
        ("blur-blend", Op::GaussianBlur { sigma_px: 2. }),
    ] {
        let (mut doc, _store, _frame) = document(vec![0.1, 0.2, 0.3, 1.], 1);
        install(&mut doc, 0, op);
        if tag == "blur-blend" {
            doc.apply(
                doc.revision(),
                EditCommand::SetLayer {
                    layer: doc.snapshot().state.roots()[0],
                    patch: LayerPatch {
                        blend: Some(BlendMode::Multiply),
                        ..Default::default()
                    },
                },
            )
            .unwrap();
        }
        let capture = doc.capture_project().unwrap();
        for iteration in 0..64 {
            let token = CancelToken::default();
            assert!(token.check().is_ok());
            let path = temp.0.join(format!("{tag}-{iteration}.vlys"));
            let result = save_native(&capture, &path, &SaveOptions::default(), &token);
            observations.push(format!(
                "{tag} iteration {iteration}: result={result:?}, caller={:?}",
                token.check()
            ));
            assert!(
                result.is_ok() && token.check().is_ok(),
                "save must succeed without self-cancelling caller; {}",
                observations.join("\n")
            );
            let inspected = oracle(&path);
            assert!(
                !inspected["preview"].is_null(),
                "{tag} iteration {iteration}"
            );
        }
    }
}

#[test]
fn completed_public_jobs_preserve_caller_token_after_renderer_shutdown() {
    let (mut doc, store, _frame) = document(vec![0.1, 0.2, 0.3, 1.], 1);
    install(&mut doc, 0, Op::Brightness { amount: 0.1 });
    for iteration in 0..256 {
        let r = renderer(&store);
        let q = request(&doc, 0, 1, 1);
        let caller = q.cancel.clone();
        let result = r.submit(q).unwrap().wait().unwrap();
        assert!(
            caller.check().is_ok(),
            "iteration {iteration}: completed job changed caller token before shutdown"
        );
        drop(result);
        drop(r);
        assert!(
            caller.check().is_ok(),
            "iteration {iteration}: successful completed job was cancelled by renderer shutdown"
        );
    }
}

#[test]
fn valid_table_size_endpoints_and_smallest_levels_interval() {
    let mut channels = std::array::from_fn(|_| LevelChannel::default());
    channels[0].input_white = 1e-5;
    probe(
        Op::Levels { channels },
        vec![[-4., 16., 0.3], [0., 0.5, 1.]],
    );
    // Public direct-library boundary avoids a huge unrelated JSON admission
    // merely to prove the accepted table size endpoints. The many-tile public
    // request and retained resource behavior are covered separately at 65^3.
    let edge = 128usize;
    let shaper = (0..65536)
        .map(|i| {
            let x = i as f32 / 65535.;
            [x * x, 0.1 + 0.8 * x, 1.2 * x - 0.1]
        })
        .collect();
    let op = Op::CubeLut {
        edge: edge as u16,
        shaper: Some(shaper),
        entries: table(edge),
        min: [0.; 3],
        max: [1.; 3],
        domain: LutDomain::LinearWorking,
    };
    assert!(op.validate().is_ok());
    let pixels = vec![-4., 16., 0.3, 1., 0.7, 0.5, 0.2, 0.5, 0., 1., 0.5, 0.01];
    let frame = LinearFrame::new(3, 1, pixels, &ResourceLimits::default()).unwrap();
    let actual = op.apply(&frame, &ResourceLimits::default()).unwrap();
    compare(
        actual.pixels(),
        frame.pixels(),
        &[op],
        "128^3 LUT / 65536-entry shaper endpoints",
    );
}
#[test]
fn vibrance_muted_saturated_chroma_boundary_and_grey() {
    for amount in [-1., 0., 1.] {
        probe(
            Op::Vibrance { amount },
            vec![
                linear([0.2, 0.25, 0.3]),
                linear([0., 1., 0.5]),
                linear([-1., 1., 0.]),
                linear([-0.5; 3]),
                linear([2.; 3]),
            ],
        );
    }
}
