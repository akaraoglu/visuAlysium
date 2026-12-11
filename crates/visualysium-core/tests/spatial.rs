//! Developer references use direct monolithic sums and independently inverted
//! matrices. No production spatial helper computes an expected pixel.
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use visualysium_core::{
    ops::{OperationKind as Op, Sampling},
    *,
};

fn image(w: u32, h: u32) -> LinearFrame {
    LinearFrame::new(
        w,
        h,
        (0..w * h)
            .flat_map(|i| {
                [
                    ((i * 17) % 31) as f32 / 7. - 2.,
                    ((i * 3) % 17) as f32 / 5.,
                    4. - i as f32 / 1000.,
                    [0., 0.25, 0.75, 1.][i as usize % 4],
                ]
            })
            .collect(),
        &ResourceLimits::default(),
    )
    .unwrap()
}
fn document(
    frame: &LinearFrame,
    canvas: Option<CanvasSpec>,
    transform: Homography,
    ops: Vec<Op>,
) -> (Document, MemoryBlobStore) {
    let store = MemoryBlobStore::memory(128 << 20).unwrap();
    let record = stage_frame(
        frame,
        None,
        "spatial".into(),
        &store,
        &CancelToken::default(),
    )
    .unwrap();
    let sources = Arc::new(SourceStore::new(vec![record.clone()], store.shared()).unwrap());
    let mut layer = Layer::raster("spatial".into(), record.id());
    layer.transform = transform;
    if let LayerKind::Raster { ops: stack, .. } = &mut layer.kind {
        *stack = ops
            .into_iter()
            .map(|o| Operation::new(o).unwrap())
            .collect();
    }
    let state = DocumentState::new(
        canvas.unwrap_or(CanvasSpec::new(frame.width(), frame.height()).unwrap()),
        vec![layer.id],
        vec![layer],
        None,
        ProfileSet::default(),
        Metadata::default(),
        &sources,
    )
    .unwrap();
    (
        Document::new(state, sources, HistoryLimits::default()).unwrap(),
        store,
    )
}
fn request(doc: &Document) -> RenderRequest {
    let c = doc.snapshot().state.canvas().clone();
    RenderRequest {
        snapshot: doc.snapshot(),
        preview: None,
        view_epoch: 0,
        roi: RectI {
            x: 0,
            y: 0,
            width: c.width,
            height: c.height,
        },
        mip: 0,
        purpose: RenderPurpose::Export,
        quality: Quality::Full,
        colour: ColourPipeline::working(),
        cancel: CancelToken::default(),
    }
}
fn render(doc: &Document, store: &MemoryBlobStore) -> Arc<LinearFrame> {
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
    .render(&doc.snapshot(), &CancelToken::default())
    .unwrap()
}
fn close(a: &[f32], b: &[f32]) {
    assert_eq!(a.len(), b.len());
    for (i, (a, b)) in a.chunks_exact(4).zip(b.chunks_exact(4)).enumerate() {
        assert!(
            (a[3] - b[3]).abs() <= 1e-4 + 5e-4 * b[3].abs(),
            "alpha pixel {i}: {a:?} vs {b:?}"
        );
        for k in 0..3 {
            let (x, y) = (a[k] as f64 * a[3] as f64, b[k] as f64 * b[3] as f64);
            assert!(
                (x - y).abs() <= 1e-4 + 5e-4 * y.abs(),
                "premult pixel {i}: {a:?} vs {b:?}"
            );
            if a[3] > 1e-8 && b[3] > 1e-8 {
                assert!(
                    (a[k] - b[k]).abs() <= 1e-4 + 5e-4 * b[k].abs(),
                    "straight pixel {i}: {a:?} vs {b:?}"
                );
            }
        }
    }
}
fn at(f: &LinearFrame, x: i64, y: i64) -> [f64; 4] {
    let x = x.clamp(0, f.width() as i64 - 1) as usize;
    let y = y.clamp(0, f.height() as i64 - 1) as usize;
    std::array::from_fn(|k| f.pixels()[(y * f.width() as usize + x) * 4 + k] as f64)
}
fn gaussian(f: &LinearFrame, sigma: f64) -> Vec<f32> {
    if sigma == 0. {
        return f.pixels().to_vec();
    }
    let r = (3. * sigma).ceil() as i64;
    let weights: Vec<_> = (-r..=r)
        .map(|i| (-(i * i) as f64 / (2. * sigma * sigma)).exp())
        .collect();
    let norm = weights.iter().sum::<f64>().powi(2);
    let mut out = Vec::new();
    for y in 0..f.height() as i64 {
        for x in 0..f.width() as i64 {
            let mut sum = [0.; 4];
            for dy in -r..=r {
                for dx in -r..=r {
                    let p = at(f, x + dx, y + dy);
                    let w = weights[(dx + r) as usize] * weights[(dy + r) as usize] / norm;
                    for k in 0..3 {
                        sum[k] += w * p[3] * p[k];
                    }
                    sum[3] += w * p[3];
                }
            }
            if sum[3] > 1e-8 {
                out.extend(
                    [sum[0] / sum[3], sum[1] / sum[3], sum[2] / sum[3], sum[3]].map(|v| v as f32),
                );
            } else {
                out.extend([0.; 4]);
            }
        }
    }
    out
}
fn frame(w: u32, h: u32, p: Vec<f32>) -> LinearFrame {
    LinearFrame::new(w, h, p, &ResourceLimits::default()).unwrap()
}
fn inverse(matrix: [f64; 9]) -> [f64; 9] {
    // Gauss-Jordan, independently structured from the evaluator's cofactors.
    let mut a = [[0.; 6]; 3];
    for r in 0..3 {
        for c in 0..3 {
            a[r][c] = matrix[r * 3 + c];
        }
        a[r][r + 3] = 1.;
    }
    for c in 0..3 {
        let p = (c..3)
            .max_by(|i, j| a[*i][c].abs().total_cmp(&a[*j][c].abs()))
            .unwrap();
        a.swap(c, p);
        let d = a[c][c];
        for value in &mut a[c] {
            *value /= d;
        }
        let pivot = a[c];
        for (r, row) in a.iter_mut().enumerate() {
            if r != c {
                let factor = row[c];
                for (value, pivot_value) in row.iter_mut().zip(pivot) {
                    *value -= factor * pivot_value;
                }
            }
        }
    }
    std::array::from_fn(|i| a[i / 3][i % 3 + 3])
}
fn reconstruct(f: &LinearFrame, h: Homography, mode: Sampling, w: u32, height: u32) -> Vec<f32> {
    let m = inverse(*h.matrix());
    let kernel = |v: f64| match mode {
        Sampling::Nearest => {
            if (-0.5..0.5).contains(&v) {
                1.
            } else {
                0.
            }
        }
        Sampling::Bilinear => (1. - v.abs()).max(0.),
        Sampling::Lanczos3 => {
            if v == 0. {
                1.
            } else if v.abs() >= 3. {
                0.
            } else {
                let p = std::f64::consts::PI * v;
                p.sin() / p * (p / 3.).sin() / (p / 3.)
            }
        }
    };
    let radius = match mode {
        Sampling::Nearest => 0.5,
        Sampling::Bilinear => 1.,
        Sampling::Lanczos3 => 3.,
    };
    let mut out = Vec::new();
    for y in 0..height {
        for x in 0..w {
            let (x, y) = (x as f64 + 0.5, y as f64 + 0.5);
            let d = m[6] * x + m[7] * y + m[8];
            if d == 0. {
                out.extend([0.; 4]);
                continue;
            }
            let (sx, sy) = (
                (m[0] * x + m[1] * y + m[2]) / d,
                (m[3] * x + m[4] * y + m[5]) / d,
            );
            let ax = (((m[0] - m[6] * sx) / d).abs() + ((m[1] - m[7] * sx) / d).abs()).max(1.);
            let ay = (((m[3] - m[6] * sy) / d).abs() + ((m[4] - m[7] * sy) / d).abs()).max(1.);
            let mut sum = [0.; 4];
            let mut norm = 0.;
            for py in
                (sy - radius * ay - 0.5).ceil() as i64..=(sy + radius * ay - 0.5).floor() as i64
            {
                for px in
                    (sx - radius * ax - 0.5).ceil() as i64..=(sx + radius * ax - 0.5).floor() as i64
                {
                    let weight =
                        kernel((sx - px as f64 - 0.5) / ax) * kernel((sy - py as f64 - 0.5) / ay);
                    norm += weight;
                    if px >= 0 && py >= 0 && px < f.width() as i64 && py < f.height() as i64 {
                        let p = at(f, px, py);
                        for k in 0..3 {
                            sum[k] += weight * p[k] * p[3];
                        }
                        sum[3] += weight * p[3];
                    }
                }
            }
            let alpha = (sum[3] / norm).clamp(0., 1.);
            if alpha > 1e-8 {
                out.extend(
                    [
                        sum[0] / norm / alpha,
                        sum[1] / norm / alpha,
                        sum[2] / norm / alpha,
                        alpha,
                    ]
                    .map(|v| v as f32),
                );
            } else {
                out.extend([0.; 4]);
            }
        }
    }
    out
}

#[test]
fn non_square_exact_geometry_crop_and_one_undo_keep_archival_bits() {
    let input = image(5, 3);
    let (mut doc, store) = document(&input, None, Homography::default(), vec![]);
    let original = doc.snapshot();
    for turn in 0..4 {
        doc.apply(
            doc.revision(),
            EditCommand::SetCanvas {
                geometry: CanvasEdit::Rotate {
                    quarter_turns: turn,
                },
            },
        )
        .unwrap();
        let output = render(&doc, &store);
        for y in 0..3 {
            for x in 0..5 {
                let (dx, dy) = match turn {
                    0 => (x, y),
                    1 => (2 - y, x),
                    2 => (4 - x, 2 - y),
                    _ => (y, 4 - x),
                };
                let i = ((y * 5 + x) * 4) as usize;
                let j = ((dy * output.width() + dx) * 4) as usize;
                assert_eq!(
                    input.pixels()[i..i + 4]
                        .iter()
                        .map(|v| v.to_bits())
                        .collect::<Vec<_>>(),
                    output.pixels()[j..j + 4]
                        .iter()
                        .map(|v| v.to_bits())
                        .collect::<Vec<_>>()
                );
            }
        }
        doc.undo().unwrap();
        assert_eq!(doc.snapshot().state_id, original.state_id);
    }
    for horizontal in [false, true] {
        let edit = CanvasEdit::flip(doc.snapshot().state.canvas(), horizontal).unwrap();
        doc.apply(doc.revision(), EditCommand::SetCanvas { geometry: edit })
            .unwrap();
        let output = render(&doc, &store);
        for y in 0..3 {
            for x in 0..5 {
                let (dx, dy) = if horizontal { (4 - x, y) } else { (x, 2 - y) };
                assert_eq!(
                    &input.pixels()[((y * 5 + x) * 4) as usize..][..4],
                    &output.pixels()[((dy * 5 + dx) * 4) as usize..][..4]
                );
            }
        }
        doc.undo().unwrap();
    }
    let crop =
        CanvasEdit::crop_rect(original.state.canvas(), [0.6, 0.4, 4.2, 2.8], Some(1.)).unwrap();
    match &crop {
        CanvasEdit::CropAt { canvas, x, y } => {
            assert_eq!((*x, *y, canvas.width, canvas.height), (1, 0, 3, 3))
        }
        _ => panic!(),
    }
    doc.apply(doc.revision(), EditCommand::SetCanvas { geometry: crop })
        .unwrap();
    let output = render(&doc, &store);
    for y in 0..3 {
        for x in 0..3 {
            assert_eq!(
                &output.pixels()[((y * 3 + x) * 4) as usize..][..4],
                &input.pixels()[((y * 5 + x + 1) * 4) as usize..][..4]
            );
        }
    }
    assert_eq!(doc.snapshot().state.source(), original.state.source());
    doc.undo().unwrap();
    assert_eq!(doc.snapshot().state_id, original.state_id);
    doc.redo().unwrap();
    assert_eq!(render(&doc, &store).pixels(), output.pixels());
    assert!(CanvasEdit::crop_rect(original.state.canvas(), [-0.1, 0., 2., 2.], None).is_err());
    doc.undo().unwrap();
    let mut target = CanvasSpec::new(3, 2).unwrap();
    target.dpi_x = 72.;
    target.dpi_y = 144.;
    doc.apply(
        doc.revision(),
        EditCommand::SetCanvas {
            geometry: CanvasEdit::Resize { canvas: target },
        },
    )
    .unwrap();
    let scale = Homography::new([0.6, 0., 0., 0., 2. / 3., 0., 0., 0., 1.]).unwrap();
    close(
        render(&doc, &store).pixels(),
        &reconstruct(&input, scale, Sampling::Lanczos3, 3, 2),
    );
    assert_eq!(doc.snapshot().state.canvas().dpi_x, 72.);
}

#[test]
fn inscribed_straighten_and_exact_angle_lowering() {
    let c = CanvasSpec::new(8, 4).unwrap();
    assert!(matches!(
        CanvasEdit::straighten(&c, 90., true).unwrap(),
        CanvasEdit::Rotate { quarter_turns: 1 }
    ));
    let CanvasEdit::Transform { canvas, transform } =
        CanvasEdit::straighten(&c, 30., true).unwrap()
    else {
        panic!()
    };
    assert_eq!((canvas.width, canvas.height), (4, 2));
    let inv = inverse(*transform.matrix());
    for (x, y) in [(0., 0.), (4., 0.), (0., 2.), (4., 2.)] {
        let px = inv[0] * x + inv[1] * y + inv[2];
        let py = inv[3] * x + inv[4] * y + inv[5];
        assert!((-1e-12..=8. + 1e-12).contains(&px));
        assert!((-1e-12..=4. + 1e-12).contains(&py));
    }
    assert!(CanvasEdit::straighten(&c, f64::NAN, false).is_err());
    let CanvasEdit::Transform { canvas, .. } = CanvasEdit::straighten(&c, 30., false).unwrap()
    else {
        panic!()
    };
    assert_eq!((canvas.width, canvas.height), (10, 8));
}

#[test]
fn all_sampling_modes_projective_jacobian_transparency_and_nearly_exact() {
    let input = image(7, 5);
    for h in [
        Homography::new([0.45, 0.13, 0.2, 0.04, 0.65, -0.1, 0., 0., 1.]).unwrap(),
        Homography::new([1., 0.2, -0.4, 0.1, 1., 0.3, 0.025, -0.01, 1.]).unwrap(),
        Homography::new([1e-9, -1., 5., 1., 1e-9, 0., 0., 0., 1.]).unwrap(),
    ] {
        for mode in [Sampling::Nearest, Sampling::Bilinear, Sampling::Lanczos3] {
            let expected = reconstruct(&input, h, mode, 7, 5);
            let op = Op::Resample {
                transform: h,
                sampling: mode,
            };
            close(
                op.apply(&input, &ResourceLimits::default())
                    .unwrap()
                    .pixels(),
                &expected,
            );
            let (doc, store) = document(&input, None, Homography::default(), vec![op]);
            close(render(&doc, &store).pixels(), &expected);
        }
        let (doc, store) = document(&input, Some(CanvasSpec::new(9, 6).unwrap()), h, vec![]);
        close(
            render(&doc, &store).pixels(),
            &reconstruct(&input, h, Sampling::Lanczos3, 9, 6),
        );
    }
    let h = Homography::new([1., 0., 0.5, 0., 1., 0., 0., 0., 1.]).unwrap();
    let opaque = frame(1, 1, vec![8., -4., 2., 1.]);
    let out = Op::Resample {
        transform: h,
        sampling: Sampling::Bilinear,
    }
    .apply(&opaque, &ResourceLimits::default())
    .unwrap();
    assert_eq!(out.pixels(), &[8., -4., 2., 0.5]);
}

#[test]
fn gaussian_impulse_energy_alpha_sigma_zero_and_maximum_support() {
    let mut p = vec![0.; 19 * 19 * 4];
    let center = (9 * 19 + 9) * 4;
    p[center..center + 4].copy_from_slice(&[8., -2., 1., 0.75]);
    let input = frame(19, 19, p);
    let out = Op::GaussianBlur { sigma_px: 2. }
        .apply(&input, &ResourceLimits::default())
        .unwrap();
    close(out.pixels(), &gaussian(&input, 2.));
    let energy: f64 = out.pixels().chunks_exact(4).map(|p| p[3] as f64).sum();
    assert!((energy - 0.75).abs() < 1e-4);
    assert_eq!(
        Op::GaussianBlur { sigma_px: 0. }
            .apply(&input, &ResourceLimits::default())
            .unwrap()
            .pixels(),
        input.pixels()
    );
    let tiny = frame(1, 1, vec![-8., 32., 0.5, 0.25]);
    for op in [
        Op::GaussianBlur { sigma_px: 128. },
        Op::Unsharp {
            amount: 5.,
            sigma_px: 32.,
            threshold: 0.,
        },
        Op::BilateralDenoise {
            spatial_px: 16.,
            range: 4.,
            strength: 1.,
        },
    ] {
        close(
            op.apply(&tiny, &ResourceLimits::default())
                .unwrap()
                .pixels(),
            tiny.pixels(),
        );
        let (doc, store) = document(&tiny, None, Homography::default(), vec![op]);
        close(render(&doc, &store).pixels(), tiny.pixels());
    }
}

#[test]
fn stacked_prefixes_cross_255_256_257_and_preserve_roi_mip_keys() {
    for width in [255, 256, 257, 513] {
        let input = image(width, 3);
        let exposed = frame(
            width,
            3,
            input
                .pixels()
                .chunks_exact(4)
                .flat_map(|p| [p[0] * 2., p[1] * 2., p[2] * 2., p[3]])
                .collect(),
        );
        let first = frame(width, 3, gaussian(&exposed, 0.6f32 as f64));
        let expected = gaussian(&first, 0.8f32 as f64);
        let (doc, store) = document(
            &input,
            None,
            Homography::default(),
            vec![
                Op::Exposure { ev: 1. },
                Op::GaussianBlur { sigma_px: 0.6 },
                Op::GaussianBlur { sigma_px: 0.8 },
            ],
        );
        let renderer = Renderer::new(
            RendererConfig {
                threads: 1,
                preference: BackendPreference::Cpu,
                ..Default::default()
            },
            store.shared(),
            None,
        )
        .unwrap();
        let full = renderer
            .render(&doc.snapshot(), &CancelToken::default())
            .unwrap();
        close(full.pixels(), &expected);
        let full_keys = dependency_plan(request(&doc)).unwrap().outputs;
        let mut req = request(&doc);
        req.roi.x = if width > 256 { 256 } else { 0 };
        req.roi.width = width - req.roi.x as u32;
        let roi_keys = dependency_plan(req.clone()).unwrap().outputs;
        for key in &roi_keys {
            assert!(full_keys.contains(key));
        }
        let roi = renderer.submit(req).unwrap().wait().unwrap();
        for (coord, tile) in roi.pixels.tiles {
            for y in 0..tile.height() {
                for x in 0..tile.width() {
                    let i = ((y * width + coord.x * 256 + x) * 4) as usize;
                    assert_eq!(tile.sample(x, y), &full.pixels()[i..i + 4]);
                }
            }
        }
        let mut mip = request(&doc);
        mip.mip = 2;
        let mip = renderer.submit(mip).unwrap().wait().unwrap();
        for (coord, tile) in mip.pixels.tiles {
            for x in 0..tile.width() {
                let mut sum = [0.; 4];
                let mut count = 0.;
                for y in 0..3 {
                    for xx in (coord.x * 256 + x) * 4..((coord.x * 256 + x) * 4 + 4).min(width) {
                        let p = &full.pixels()[((y * width + xx) * 4) as usize..];
                        count += 1.;
                        for k in 0..3 {
                            sum[k] += p[k] as f64 * p[3] as f64;
                        }
                        sum[3] += p[3] as f64;
                    }
                }
                let alpha = sum[3] / count;
                let reference = if alpha > 1e-8 {
                    [sum[0] / sum[3], sum[1] / sum[3], sum[2] / sum[3], alpha].map(|v| v as f32)
                } else {
                    [0.; 4]
                };
                close(tile.sample(x, 0), &reference);
            }
        }
    }
}

#[test]
fn unsharp_normalized_alpha_threshold_and_bilateral_edges() {
    let input = frame(
        3,
        1,
        vec![8., -2., 4., 1., 1e5, -1e5, 1e5, 0., 2., 3., -4., 0.5],
    );
    let blur = gaussian(&input, 1.);
    let mut expected = input.pixels().to_vec();
    for (p, b) in expected.chunks_exact_mut(4).zip(blur.chunks_exact(4)) {
        if p[3] == 0. {
            p.fill(0.);
            continue;
        }
        let delta: f64 = [0.2627, 0.6780, 0.0593]
            .into_iter()
            .enumerate()
            .map(|(k, w)| w * (p[k] - b[k]) as f64)
            .sum();
        if delta.abs() >= 0.2 {
            for k in 0..3 {
                p[k] += (p[k] - b[k]) * 0.75;
            }
        }
    }
    close(
        Op::Unsharp {
            amount: 0.75,
            sigma_px: 1.,
            threshold: 0.2,
        }
        .apply(&input, &ResourceLimits::default())
        .unwrap()
        .pixels(),
        &expected,
    );
    let op = Op::BilateralDenoise {
        spatial_px: 1.,
        range: 0.01,
        strength: 1.,
    };
    let output = op.apply(&input, &ResourceLimits::default()).unwrap();
    assert_eq!(&output.pixels()[..4], &input.pixels()[..4]);
    assert_eq!(&output.pixels()[4..8], &[0.; 4]);
    assert_eq!(&output.pixels()[8..], &input.pixels()[8..]);
}

#[test]
fn ordered_resample_clips_and_vignette_uses_document_mapping() {
    let input = image(257, 3);
    let right = Homography::new([1., 0., 2., 0., 1., 0., 0., 0., 1.]).unwrap();
    let left = Homography::new([1., 0., -2., 0., 1., 0., 0., 0., 1.]).unwrap();
    let mut expected = input.pixels().to_vec();
    for y in 0..3 {
        expected[((y * 257 + 255) * 4) as usize..((y + 1) * 257 * 4) as usize].fill(0.);
    }
    let (doc, store) = document(
        &input,
        None,
        Homography::default(),
        vec![
            Op::Resample {
                transform: right,
                sampling: Sampling::Nearest,
            },
            Op::Exposure { ev: 0. },
            Op::Resample {
                transform: left,
                sampling: Sampling::Bilinear,
            },
        ],
    );
    assert_eq!(render(&doc, &store).pixels(), expected);
    let placement = Homography::new([1., 0., 3., 0., 1., 2., 0., 0., 1.]).unwrap();
    let canvas = CanvasSpec::new(263, 7).unwrap();
    let vignette = Op::Vignette {
        center: [0.3, 0.6],
        radii: [0.7, 0.5],
        softness: 0.4,
        ev: -2.,
    };
    let (doc, store) = document(&input, Some(canvas), placement, vec![vignette]);
    let output = render(&doc, &store);
    for y in 0..3 {
        for x in 0..257 {
            let p = &input.pixels()[((y * 257 + x) * 4) as usize..][..4];
            let d = ((((x as f64 + 3.5) / 263. - 0.3f32 as f64) / 0.7f32 as f64).powi(2)
                + (((y as f64 + 2.5) / 7. - 0.6f32 as f64) / 0.5f32 as f64).powi(2))
            .sqrt();
            let t = ((d - (1. - 0.4f32 as f64)) / 0.4f32 as f64).clamp(0., 1.);
            let gain = 2f64.powf(-2. * t * t * (3. - 2. * t));
            let expected = if p[3] <= 1e-8 {
                [0.; 4]
            } else {
                [
                    p[0] * gain as f32,
                    p[1] * gain as f32,
                    p[2] * gain as f32,
                    p[3],
                ]
            };
            close(
                &output.pixels()[(((y + 2) * 263 + x + 3) * 4) as usize..][..4],
                &expected,
            );
        }
    }
}

#[test]
fn actual_source_domain_poles_and_destination_inverse_pole() {
    let input = image(2, 2);
    let h = Homography::new([1., 0., 0., 0., 1., 0., 0.1, 0., 1.]).unwrap();
    let (doc, store) = document(&input, Some(CanvasSpec::new(20, 2).unwrap()), h, vec![]);
    close(
        render(&doc, &store).pixels(),
        &reconstruct(&input, h, Sampling::Lanczos3, 20, 2),
    );
    let h = Homography::new([1., 0., 0., 0., 1., 0., 2., 0., 1.]).unwrap();
    let (doc, store) = document(&input, None, h, vec![]);
    close(
        render(&doc, &store).pixels(),
        &reconstruct(&input, h, Sampling::Lanczos3, 2, 2),
    );
    let h = Homography::new([1., 0., 0., 0., 1., 0., -0.25, 0., 1.]).unwrap();
    let (doc, store) = document(&input, Some(CanvasSpec::new(20, 2).unwrap()), h, vec![]);
    close(
        render(&doc, &store).pixels(),
        &reconstruct(&input, h, Sampling::Lanczos3, 20, 2),
    );
    let input = image(8, 2);
    let (mut doc, _) = document(
        &input,
        Some(CanvasSpec::new(2, 2).unwrap()),
        Homography::default(),
        vec![],
    );
    let before = doc.snapshot().state_id;
    let invalid = Homography::new([1., 0., 0., 0., 1., 0., -0.25, 0., 1.]).unwrap();
    assert!(doc
        .apply(
            doc.revision(),
            EditCommand::SetLayer {
                layer: doc.snapshot().state.roots()[0],
                patch: LayerPatch {
                    transform: Some(invalid),
                    ..Default::default()
                }
            }
        )
        .is_err());
    assert_eq!(doc.snapshot().state_id, before);
    let valid = Homography::new([1., 0., 0., 0., 1., 0., -0.05, 0., 1.]).unwrap();
    doc.apply(
        doc.revision(),
        EditCommand::SetLayer {
            layer: doc.snapshot().state.roots()[0],
            patch: LayerPatch {
                transform: Some(valid),
                ..Default::default()
            },
        },
    )
    .unwrap();
}

#[test]
fn geometry_spatial_merge_authentication_cancel_and_undo() {
    let input = image(257, 3);
    let (mut doc, store) = document(
        &input,
        None,
        Homography::default(),
        vec![Op::GaussianBlur { sigma_px: 0.7 }],
    );
    doc.apply(
        doc.revision(),
        EditCommand::SetCanvas {
            geometry: CanvasEdit::flip(doc.snapshot().state.canvas(), true).unwrap(),
        },
    )
    .unwrap();
    let before = doc.snapshot();
    let output = render(&doc, &store);
    let merged = stage_frame(
        &output,
        None,
        "merged".into(),
        &store,
        &CancelToken::default(),
    )
    .unwrap();
    let merged_id = merged.id();
    doc.install_source(merged).unwrap();
    let layer = doc.snapshot().state.roots()[0];
    let cancelled = CancelToken::default();
    cancelled.cancel();
    assert!(matches!(
        PreparedMerge::new_cancel(&doc.snapshot(), vec![layer], merged_id, &cancelled),
        Err(CoreError::Cancelled)
    ));
    assert_eq!(doc.snapshot().state_id, before.state_id);
    let merge = PreparedMerge::new(&doc.snapshot(), vec![layer], merged_id).unwrap();
    doc.apply(
        doc.revision(),
        EditCommand::Merge {
            layers: vec![layer],
            rendered: merge,
        },
    )
    .unwrap();
    assert_eq!(render(&doc, &store).pixels(), output.pixels());
    doc.undo().unwrap();
    assert_eq!(doc.snapshot().state_id, before.state_id);
    assert_eq!(doc.snapshot().state.source(), before.state.source());
}

struct Counting(Arc<AtomicUsize>, u16);
impl RenderBackend for Counting {
    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            generation: 1,
            hardware: false,
            kernels: vec![
                (KernelKind::Colour, self.1),
                (KernelKind::Convolve, self.1),
                (KernelKind::Resample, self.1),
            ],
            max_tile_bytes: 1_048_576,
        }
    }
    fn execute(&self, p: &RenderPlan, c: &RenderContext) -> Result<RenderedTiles, RenderError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        let task = &p.tasks[0];
        Ok(RenderedTiles {
            generation: 1,
            tiles: vec![c.publish(task, c.execute_cpu(task)?)?],
        })
    }
}
fn cache_document(budget: usize, operations: Vec<Op>) -> (Document, MemoryBlobStore) {
    let resources = limits::Resources::new(budget, 64 << 20, 16 << 20, 1 << 20).unwrap();
    let store = MemoryBlobStore::with_resources(resources, 8 << 20, 0, None).unwrap();
    let frame =
        LinearFrame::new(1, 1, vec![0.25, 0.5, 1., 1.], &ResourceLimits::default()).unwrap();
    let record = stage_frame(
        &frame,
        None,
        "cache admission".into(),
        &store,
        &CancelToken::default(),
    )
    .unwrap();
    let source = record.id();
    let sources = Arc::new(SourceStore::new(vec![record], store.shared()).unwrap());
    let mut doc = Document::new(
        DocumentState::from_source(source, &sources).unwrap(),
        sources,
        HistoryLimits::default(),
    )
    .unwrap();
    let layer = doc.snapshot().state.roots()[0];
    for (at, kind) in operations.into_iter().enumerate() {
        doc.apply(
            doc.revision(),
            EditCommand::SetOperation {
                layer,
                at,
                operation: Operation::new(kind).unwrap(),
            },
        )
        .unwrap();
    }
    (doc, store)
}

#[test]
fn cache_admission_long_prefixes_render_and_authenticate_with_session_budget() {
    for exposure in [false, true] {
        for budget in [16 << 20, 2 << 20] {
            // Exercise merge, shared CPU rendering, and external dispatch.
            for route in 0..3 {
                let (doc, store) = cache_document(
                    budget,
                    (0..32)
                        .map(|i| {
                            if exposure {
                                Op::Exposure {
                                    ev: if i % 2 == 0 { 1. } else { -1. },
                                }
                            } else {
                                Op::GaussianBlur { sigma_px: 0. }
                            }
                        })
                        .collect(),
                );
                let resources = store.resources();
                let baseline = resources.cpu.used();
                let succeeds = budget == 16 << 20;
                if route == 0 {
                    let snapshot = doc.snapshot();
                    let result = PreparedMerge::new(
                        &snapshot,
                        vec![snapshot.state.roots()[0]],
                        snapshot.state.source(),
                    );
                    if succeeds {
                        result.unwrap();
                    } else {
                        assert!(matches!(
                            result,
                            Err(CoreError::ResourceLimit(LimitKind::BufferBytes))
                        ));
                    }
                } else {
                    let calls = Arc::new(AtomicUsize::new(0));
                    let renderer = Renderer::new(
                        RendererConfig {
                            threads: 1,
                            preference: if route == 1 {
                                BackendPreference::Cpu
                            } else {
                                BackendPreference::Gpu
                            },
                            ..Default::default()
                        },
                        store.shared(),
                        Some(Arc::new(Counting(calls.clone(), 3))),
                    )
                    .unwrap();
                    let result = renderer.submit(request(&doc)).unwrap().wait();
                    if succeeds {
                        let result = result.unwrap();
                        assert_eq!(result.pixels.tiles.len(), 1);
                        assert_eq!(result.pixels.tiles[0].1.sample(0, 0), &[0.25, 0.5, 1., 1.]);
                        if route == 2 {
                            assert!(calls.load(Ordering::SeqCst) >= 32);
                        }
                    } else {
                        assert!(matches!(
                            result,
                            Err(RenderError::Core(CoreError::ResourceLimit(
                                LimitKind::BufferBytes
                            )))
                        ));
                        assert_eq!(calls.load(Ordering::SeqCst), 0);
                    }
                }
                assert_eq!(resources.cpu.used(), baseline);
                assert_eq!(resources.scratch.used(), 0);
                assert_eq!(resources.gpu.used(), 0);
                assert!(resources.cpu.peak() <= budget);
                eprintln!(
                    "exposure={exposure} budget={budget} route={route} baseline={baseline} peak={} after={}",
                    resources.cpu.peak(),
                    resources.cpu.used()
                );
                drop(doc);
                drop(store);
                assert_eq!(resources.cpu.used(), 0);
            }
        }
    }
}

#[test]
fn cache_admission_preserves_reuse_and_caller_pinned_output() {
    let budget = 16 << 20;
    let (mut doc, store) = cache_document(budget, vec![]);
    let resources = store.resources();
    let calls = Arc::new(AtomicUsize::new(0));
    let renderer = Renderer::new(
        RendererConfig {
            threads: 1,
            preference: BackendPreference::Gpu,
            ..Default::default()
        },
        store.shared(),
        Some(Arc::new(Counting(calls.clone(), 3))),
    )
    .unwrap();
    let first = renderer.submit(request(&doc)).unwrap().wait().unwrap();
    let pinned = first.pixels.tiles[0].1.clone();
    let dispatched = calls.load(Ordering::SeqCst);
    assert!(dispatched > 0);
    let second = renderer.submit(request(&doc)).unwrap().wait().unwrap();
    assert!(Arc::ptr_eq(&pinned, &second.pixels.tiles[0].1));
    assert_eq!(calls.load(Ordering::SeqCst), dispatched);
    drop(first);
    drop(second);
    // Keep an old result allocation while a different long stack evicts cache
    // owners. Its contents and charge must survive successful pressure relief.
    for at in 0..32 {
        doc.apply(
            doc.revision(),
            EditCommand::SetOperation {
                layer: doc.snapshot().state.roots()[0],
                at,
                operation: Operation::new(Op::Exposure {
                    ev: if at % 2 == 0 { 1. } else { -1. },
                })
                .unwrap(),
            },
        )
        .unwrap();
    }
    let processed = renderer.submit(request(&doc)).unwrap().wait().unwrap();
    assert_eq!(
        processed.pixels.tiles[0].1.sample(0, 0),
        pinned.sample(0, 0)
    );
    assert_eq!(pinned.sample(0, 0), &[0.25, 0.5, 1., 1.]);
    drop(processed);
    let dispatched = calls.load(Ordering::SeqCst);
    doc.apply(
        doc.revision(),
        EditCommand::SetOperation {
            layer: doc.snapshot().state.roots()[0],
            at: 0,
            operation: Operation::new(Op::Exposure { ev: 2. }).unwrap(),
        },
    )
    .unwrap();
    let hold = resources
        .cpu
        .reserve(budget - resources.cpu.used() - 128 * 1024)
        .unwrap();
    assert!(matches!(
        renderer.submit(request(&doc)).unwrap().wait(),
        Err(RenderError::Core(CoreError::ResourceLimit(
            LimitKind::BufferBytes
        )))
    ));
    assert_eq!(calls.load(Ordering::SeqCst), dispatched);
    assert_eq!(pinned.sample(0, 0), &[0.25, 0.5, 1., 1.]);
    drop(hold);
    drop(renderer);
    drop(doc);
    drop(store);
    assert_eq!(resources.cpu.used(), 1_048_576);
    drop(pinned);
    assert_eq!(resources.cpu.used(), 0);
}

#[test]
fn task_v3_scratch_resident_predispatch_and_backend_v1_routing() {
    let input = image(257, 1);
    let (doc, store) = document(
        &input,
        None,
        Homography::default(),
        vec![Op::GaussianBlur { sigma_px: 128. }],
    );
    let plan = dependency_plan(request(&doc)).unwrap();
    assert!(plan.tasks.iter().all(|t| t.version == 3));
    let task = plan
        .tasks
        .iter()
        .find(|t| t.kernel == KernelKind::Convolve)
        .unwrap();
    assert_eq!(task.scratch_bytes, 769 * 256 * 4 * 8 + 769 * 8 + 4096);
    assert!(task.gpu_peak_bytes > task.peak_bytes);
    let calls = Arc::new(AtomicUsize::new(0));
    for config in [
        RendererConfig {
            threads: 1,
            preference: BackendPreference::Gpu,
            scratch_bytes: task.scratch_bytes - 1,
            ..Default::default()
        },
        RendererConfig {
            threads: 1,
            preference: BackendPreference::Gpu,
            cpu_resident: 2 << 20,
            ..Default::default()
        },
    ] {
        let renderer = Renderer::new(
            config,
            store.shared(),
            Some(Arc::new(Counting(calls.clone(), 3))),
        )
        .unwrap();
        assert!(matches!(
            renderer.submit(request(&doc)).unwrap().wait(),
            Err(RenderError::Core(CoreError::ResourceLimit(_)))
        ));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }
    let (doc, store) = document(&image(2, 1), None, Homography::default(), vec![]);
    let renderer = Renderer::new(
        RendererConfig {
            threads: 1,
            preference: BackendPreference::Gpu,
            ..Default::default()
        },
        store.shared(),
        Some(Arc::new(Counting(calls.clone(), 1))),
    )
    .unwrap();
    assert!(matches!(
        renderer.submit(request(&doc)).unwrap().wait(),
        Err(RenderError::UnsupportedKernel(_))
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let renderer = Renderer::new(
        RendererConfig {
            threads: 1,
            gpu_bytes: 1,
            ..Default::default()
        },
        store.shared(),
        Some(Arc::new(Counting(calls.clone(), 3))),
    )
    .unwrap();
    let result = renderer.submit(request(&doc)).unwrap().wait().unwrap();
    assert!(result.stats.cpu_fallback);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

struct SpatialBackend(std::sync::mpsc::Sender<()>, bool);
impl RenderBackend for SpatialBackend {
    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            generation: 1,
            hardware: false,
            kernels: vec![
                (KernelKind::Colour, 3),
                (KernelKind::Convolve, 3),
                (KernelKind::Resample, 3),
            ],
            max_tile_bytes: 1_048_576,
        }
    }
    fn execute(&self, p: &RenderPlan, c: &RenderContext) -> Result<RenderedTiles, RenderError> {
        let task = &p.tasks[0];
        if self.1 {
            for change in 0..7 {
                let mut forged = task.clone();
                match change {
                    0 => forged.domain.extent.width += 1,
                    1 => {
                        forged.domain.to_document =
                            Homography::new([1., 0., 1., 0., 1., 0., 0., 0., 1.]).unwrap()
                    }
                    2 => forged.scratch_bytes += 1,
                    3 => forged.gpu_peak_bytes += 1,
                    4 => forged.bounds.x += 1,
                    5 => forged.version = 1,
                    _ => forged.stage = TileStage::Operation(Op::Exposure { ev: 3. }),
                }
                assert!(matches!(
                    c.execute_cpu(&forged),
                    Err(CoreError::InvalidParameter("task contract changed"))
                ));
                assert!(c.allocate_output(&forged, &[0.; 4]).is_err());
            }
        } else if task.kernel == KernelKind::Convolve {
            self.0.send(()).unwrap();
        }
        Ok(RenderedTiles {
            generation: 1,
            tiles: vec![c.publish(task, c.execute_cpu(task)?)?],
        })
    }
}
#[test]
fn spatial_task_domain_forgery_and_active_inner_loop_cancellation() {
    let (doc, store) = document(
        &image(3, 1),
        None,
        Homography::default(),
        vec![Op::GaussianBlur { sigma_px: 0.6 }],
    );
    let (tx, _) = std::sync::mpsc::channel();
    let renderer = Renderer::new(
        RendererConfig {
            threads: 1,
            preference: BackendPreference::Gpu,
            ..Default::default()
        },
        store.shared(),
        Some(Arc::new(SpatialBackend(tx, true))),
    )
    .unwrap();
    let result = renderer.submit(request(&doc)).unwrap().wait().unwrap();
    close(
        result.pixels.tiles[0].1.sample(1, 0),
        &gaussian(&image(3, 1), 0.6f32 as f64)[4..8],
    );
    let (doc, store) = document(
        &image(256, 1),
        None,
        Homography::default(),
        vec![Op::GaussianBlur { sigma_px: 128. }],
    );
    let (tx, rx) = std::sync::mpsc::channel();
    let renderer = Renderer::new(
        RendererConfig {
            threads: 1,
            preference: BackendPreference::Gpu,
            ..Default::default()
        },
        store.shared(),
        Some(Arc::new(SpatialBackend(tx, false))),
    )
    .unwrap();
    let req = request(&doc);
    let cancel = req.cancel.clone();
    let job = renderer.submit(req).unwrap();
    rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(10));
    let start = std::time::Instant::now();
    cancel.cancel();
    assert!(matches!(
        job.wait(),
        Err(RenderError::Core(CoreError::Cancelled))
    ));
    assert!(start.elapsed() < std::time::Duration::from_secs(1));
    assert_eq!(renderer.resources().scratch.used(), 0);
}

#[test]
fn support_work_limits_fail_before_any_backend_call_and_cache_invalidates() {
    let input = image(2, 2);
    let h = Homography::new([1., 0., 0., 0., 1., 0., 2.001, 0., 1.]).unwrap();
    let (doc, store) = document(&input, None, h, vec![]);
    let calls = Arc::new(AtomicUsize::new(0));
    let renderer = Renderer::new(
        RendererConfig {
            threads: 1,
            ..Default::default()
        },
        store.shared(),
        Some(Arc::new(Counting(calls.clone(), 3))),
    )
    .unwrap();
    assert!(matches!(
        renderer.submit(request(&doc)).unwrap().wait(),
        Err(RenderError::Core(
            CoreError::ResourceLimit(_) | CoreError::SizeOverflow
        ))
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let (mut doc, store) = document(
        &input,
        None,
        Homography::default(),
        vec![Op::GaussianBlur { sigma_px: 0.5 }],
    );
    let renderer = Renderer::new(
        RendererConfig {
            threads: 1,
            preference: BackendPreference::Cpu,
            ..Default::default()
        },
        store.shared(),
        None,
    )
    .unwrap();
    let first = renderer.submit(request(&doc)).unwrap().wait().unwrap();
    let second = renderer.submit(request(&doc)).unwrap().wait().unwrap();
    assert!(Arc::ptr_eq(
        &first.pixels.tiles[0].1,
        &second.pixels.tiles[0].1
    ));
    let keys = dependency_plan(request(&doc)).unwrap().outputs;
    doc.apply(
        doc.revision(),
        EditCommand::SetCanvas {
            geometry: CanvasEdit::flip(doc.snapshot().state.canvas(), true).unwrap(),
        },
    )
    .unwrap();
    assert_ne!(dependency_plan(request(&doc)).unwrap().outputs, keys);
    let changed = renderer.submit(request(&doc)).unwrap().wait().unwrap();
    assert!(!Arc::ptr_eq(
        &first.pixels.tiles[0].1,
        &changed.pixels.tiles[0].1
    ));
    let independent = gaussian(&input, 0.5);
    for y in 0..2 {
        for x in 0..2 {
            close(
                changed.pixels.tiles[0].1.sample(x, y),
                &independent[((y * 2 + 1 - x) * 4) as usize..][..4],
            );
        }
    }
}

#[test]
fn spatial_apply_retains_output_charge_and_exact_scratch_until_last_owner() {
    let resources = limits::Resources::new(1 << 20, 1 << 20, 1 << 20, 1 << 20).unwrap();
    let limits = ResourceLimits::default().with_resources(resources.clone());
    let input = image(2, 2);
    let output = Op::GaussianBlur { sigma_px: 1. }
        .apply(&input, &limits)
        .unwrap();
    assert_eq!(resources.cpu.used(), 64);
    assert_eq!(resources.scratch.used(), 0);
    assert_eq!(resources.scratch.peak(), 7 * 2 * 4 * 8 + 7 * 8 + 4096);
    let output = Arc::new(output);
    let clone = output.clone();
    drop(output);
    assert_eq!(resources.cpu.used(), 64);
    drop(clone);
    assert_eq!(resources.cpu.used(), 0);
}

#[test]
fn roots_selection_child_masks_and_composed_poles_use_their_actual_planes() {
    let (base, store) = document(&image(2, 2), None, Homography::default(), vec![]);
    let original = base.snapshot();
    let tile = LinearTile::with_channels(1, 1, 1, &[0.5], &ResourceLimits::default()).unwrap();
    let bytes = tile.encode();
    let hash = store
        .put(
            BlobKind::LinearPixels,
            &mut std::io::Cursor::new(&bytes),
            bytes.len() as u64,
            &CancelToken::default(),
        )
        .unwrap();
    let mask_source = SourceRecord::new(
        None,
        1,
        1,
        1,
        vec![TileEntry {
            coord: TileCoord { x: 0, y: 0, mip: 0 },
            hash,
            width: 1,
            height: 1,
            channels: 1,
            byte_length: 20,
        }],
        "mask".into(),
    )
    .unwrap();
    let mask = MaskRef {
        source: mask_source.id(),
        mask_to_owner: Homography::new([1., 0., 0., 0., 1., 0., -0.75, 0., 1.]).unwrap(),
        enabled: true,
    };
    let sources = Arc::new(
        SourceStore::new(
            vec![
                original
                    .sources
                    .record(original.state.source())
                    .unwrap()
                    .clone(),
                mask_source,
            ],
            store.shared(),
        )
        .unwrap(),
    );
    let mut child = original
        .state
        .layer(original.state.roots()[0])
        .unwrap()
        .clone();
    child.mask = Some(mask.clone());
    let child_id = child.id;
    let mut group = Layer::raster("group".into(), original.state.source());
    group.kind = LayerKind::Group {
        children: vec![child_id],
    };
    let group_id = group.id;
    let mut adjustment = Layer::raster("adjustment".into(), original.state.source());
    adjustment.kind = LayerKind::Adjustment { ops: vec![] };
    let adjustment_id = adjustment.id;
    let state = DocumentState::new(
        CanvasSpec::new(8, 4).unwrap(),
        vec![group_id, adjustment_id],
        vec![group.clone(), child.clone(), adjustment],
        Some(mask.clone()),
        ProfileSet::default(),
        Metadata::default(),
        &sources,
    )
    .unwrap();
    let mut doc = Document::new(state, sources.clone(), HistoryLimits::default()).unwrap();
    let before = doc.snapshot().state_id;
    doc.apply(
        doc.revision(),
        EditCommand::SetCanvas {
            geometry: CanvasEdit::flip(doc.snapshot().state.canvas(), true).unwrap(),
        },
    )
    .unwrap();
    let state = doc.snapshot().state;
    assert_eq!(
        state.layer(group_id).unwrap().transform.matrix(),
        &[-1., 0., 8., 0., 1., 0., 0., 0., 1.]
    );
    assert_eq!(
        state.layer(child_id).unwrap().transform,
        Homography::default()
    );
    assert_eq!(
        state
            .layer(child_id)
            .unwrap()
            .mask
            .as_ref()
            .unwrap()
            .mask_to_owner,
        mask.mask_to_owner
    );
    assert_eq!(
        state.layer(adjustment_id).unwrap().transform,
        Homography::default()
    );
    let serialized = serde_json::to_value(&*state).unwrap();
    assert_eq!(
        serialized["selection"]["mask_to_owner"],
        serde_json::json!([-7., 0., 8., 0., 1., 0., -0.75, 0., 1.])
    );
    doc.undo().unwrap();
    assert_eq!(doc.snapshot().state_id, before);
    group.transform = Homography::new([1., 0., 0., 0., 1., 0., -0.25, 0., 1.]).unwrap();
    child.transform = Homography::new([1., 0., 3., 0., 1., 0., 0., 0., 1.]).unwrap();
    child.mask = None;
    assert!(matches!(
        DocumentState::new(
            CanvasSpec::new(2, 2).unwrap(),
            vec![group_id],
            vec![group, child],
            None,
            ProfileSet::default(),
            Metadata::default(),
            &sources
        ),
        Err(CoreError::InvalidParameter("projective pole"))
    ));
}

#[test]
fn blur_resample_bilateral_stack_matches_monolithic_across_seam() {
    let input = image(257, 3);
    let first = frame(257, 3, gaussian(&input, 0.6f32 as f64));
    let h = Homography::new([0.8, 0.2, 0.25, 0., 1., 0.1, 0.0004, 0., 1.]).unwrap();
    let second = frame(257, 3, reconstruct(&first, h, Sampling::Bilinear, 257, 3));
    let (sigma, range, strength) = (0.7f32, 0.8f32, 0.6f32);
    let radius = (3. * sigma as f64).ceil() as i64;
    let mut expected = Vec::new();
    for y in 0..3 {
        for x in 0..257 {
            let center = at(&second, x, y);
            if center[3] == 0. {
                expected.extend([0.; 4]);
                continue;
            }
            let mut sum = [0.; 4];
            for dy in -radius..=radius {
                for dx in -radius..=radius {
                    let p = at(&second, x + dx, y + dy);
                    let distance = (0..3).map(|k| (p[k] - center[k]).powi(2)).sum::<f64>();
                    let w = (-(dx * dx + dy * dy) as f64 / (2. * (sigma as f64).powi(2))
                        - distance / (2. * (range as f64).powi(2)))
                    .exp()
                        * p[3];
                    for k in 0..3 {
                        sum[k] += w * p[k];
                    }
                    sum[3] += w;
                }
            }
            let mut out = center;
            for k in 0..3 {
                out[k] += strength as f64
                    * ((if sum[3] > 1e-8 { sum[k] / sum[3] } else { 0. }) - center[k]);
            }
            expected.extend(out.map(|v| v as f32));
        }
    }
    let (doc, store) = document(
        &input,
        None,
        Homography::default(),
        vec![
            Op::GaussianBlur { sigma_px: 0.6 },
            Op::Resample {
                transform: h,
                sampling: Sampling::Bilinear,
            },
            Op::BilateralDenoise {
                spatial_px: sigma,
                range,
                strength,
            },
        ],
    );
    close(render(&doc, &store).pixels(), &expected);
    let sigma = 1f32 / 3.;
    let op = Op::GaussianBlur { sigma_px: sigma };
    assert_eq!(
        op.halo(),
        2,
        "support rounding must use the stored f32 value in f64"
    );
    close(
        op.apply(&input, &ResourceLimits::default())
            .unwrap()
            .pixels(),
        &gaussian(&input, sigma as f64),
    );
}

#[test]
fn nearest_minification_ties_hdr_mip_reduction_and_vignette_overflow() {
    let input = frame(
        8,
        1,
        (0..8)
            .flat_map(|x| [if x % 2 == 0 { 0. } else { 1. }, 2., -1., 1.])
            .collect(),
    );
    let reduced = Op::Resample {
        transform: Homography::new([0.25, 0., 0., 0., 1., 0., 0., 0., 1.]).unwrap(),
        sampling: Sampling::Nearest,
    }
    .apply(&input, &ResourceLimits::default())
    .unwrap();
    assert_eq!(
        &reduced.pixels()[..8],
        &[0.5, 2., -1., 1., 0.5, 2., -1., 1.]
    );
    assert!(reduced.pixels()[8..].iter().all(|v| *v == 0.));
    let translated = Op::Resample {
        transform: Homography::new([1., 0., 0.5, 0., 1., 0., 0., 0., 1.]).unwrap(),
        sampling: Sampling::Nearest,
    }
    .apply(&input, &ResourceLimits::default())
    .unwrap();
    assert_eq!(
        &translated.pixels()[4..8],
        &input.pixels()[4..8],
        "integer inverse edge chooses floor"
    );
    let almost = Op::Resample {
        transform: Homography::new([1., 1e-4, 0., 0., 1., 0., 0., 0., 1.]).unwrap(),
        sampling: Sampling::Bilinear,
    }
    .apply(&input, &ResourceLimits::default())
    .unwrap();
    assert_ne!(
        almost.pixels(),
        input.pixels(),
        "nearly lattice transforms must reconstruct"
    );
    let input = frame(
        2,
        2,
        [f32::MAX, 1., -f32::MAX, 0.]
            .into_iter()
            .flat_map(|r| [r, 0., 0., 1.])
            .collect(),
    );
    let (doc, store) = document(&input, None, Homography::default(), vec![]);
    let renderer = Renderer::new(
        RendererConfig {
            threads: 1,
            preference: BackendPreference::Cpu,
            ..Default::default()
        },
        store.shared(),
        None,
    )
    .unwrap();
    let mut req = request(&doc);
    req.mip = 1;
    let out = renderer.submit(req).unwrap().wait().unwrap();
    assert_eq!(out.pixels.tiles[0].1.sample(0, 0), &[0.25, 0., 0., 1.]);
    let input = frame(1, 1, vec![f32::MAX, 0., 0., 1.]);
    assert!(matches!(
        Op::Vignette {
            center: [0., 0.],
            radii: [1e-4, 1e-4],
            softness: 0.001,
            ev: 8.
        }
        .apply(&input, &ResourceLimits::default()),
        Err(CoreError::NumericFailure)
    ));
}
