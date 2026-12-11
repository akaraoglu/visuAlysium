//! Independent C5 public-boundary acceptance, T019/att-001.
#[path = "support/geometry_detail_reference.rs"]
mod reference;
use reference::{Image, ID};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    io::{Cursor, Read},
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        atomic::{AtomicUsize, Ordering::SeqCst},
        mpsc, Arc, Mutex,
    },
    time::{Duration, Instant},
};
use visualysium_core::{
    limits::Resources,
    ops::{OperationKind as Op, Sampling},
    *,
};
use visualysium_formats::{native::*, recovery::*};

fn fixture(w: usize, h: usize) -> Image {
    Image {
        w,
        h,
        p: (0..w * h)
            .map(|i| {
                [
                    (i % 19) as f32 * 0.375 - 2.,
                    3. - (i % 11) as f32 / 8.,
                    ((i * 7) % 13) as f32 / 4.,
                    [0., 0.125, 0.5, 1.][i % 4],
                ]
            })
            .collect(),
    }
}
fn frame(f: &Image) -> LinearFrame {
    LinearFrame::new(
        f.w as u32,
        f.h as u32,
        f.packed(),
        &ResourceLimits::default(),
    )
    .unwrap()
}
fn document_with(
    f: &Image,
    canvas: [usize; 2],
    matrix: [f64; 9],
    ops: &[Op],
    bytes: usize,
) -> (Document, MemoryBlobStore) {
    let store = MemoryBlobStore::with_resources(
        Resources::new(bytes, 128 << 20, 64 << 20, 1 << 20).unwrap(),
        32 << 20,
        0,
        None,
    )
    .unwrap();
    let r = stage_frame(
        &frame(f),
        None,
        "T019 analytical source".into(),
        &store,
        &CancelToken::default(),
    )
    .unwrap();
    let sources = Arc::new(SourceStore::new(vec![r.clone()], store.shared()).unwrap());
    let mut layer = Layer::raster("T019".into(), r.id());
    layer.transform = Homography::new(matrix).unwrap();
    if let LayerKind::Raster { ops: stack, .. } = &mut layer.kind {
        *stack = ops
            .iter()
            .cloned()
            .map(|op| Operation::new(op).unwrap())
            .collect();
    }
    let state = DocumentState::new(
        CanvasSpec::new(canvas[0] as u32, canvas[1] as u32).unwrap(),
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
fn document(f: &Image, ops: &[Op]) -> (Document, MemoryBlobStore) {
    document_with(f, [f.w, f.h], ID, ops, 256 << 20)
}
fn renderer(
    store: &MemoryBlobStore,
    backend: Option<Arc<dyn RenderBackend>>,
    preference: BackendPreference,
) -> Renderer {
    Renderer::new(
        RendererConfig {
            threads: 1,
            preference,
            ..Default::default()
        },
        store.shared(),
        backend,
    )
    .unwrap()
}
fn request(d: &Document) -> RenderRequest {
    let s = d.snapshot();
    RenderRequest {
        roi: RectI {
            x: 0,
            y: 0,
            width: s.state.canvas().width,
            height: s.state.canvas().height,
        },
        snapshot: s,
        preview: None,
        view_epoch: 19,
        mip: 0,
        purpose: RenderPurpose::Export,
        quality: Quality::Full,
        colour: ColourPipeline::working(),
        cancel: CancelToken::default(),
    }
}
fn close(a: f64, b: f64, label: &str) {
    assert!(
        a.is_finite() && b.is_finite() && (a - b).abs() <= 1e-4 + 5e-4 * b.abs(),
        "{label}: actual={a:e} expected={b:e}"
    );
}
fn compare(actual: &[f32], expected: &Image, label: &str) {
    assert_eq!(actual.len(), expected.p.len() * 4, "{label}");
    for (i, (a, b)) in actual.chunks_exact(4).zip(&expected.p).enumerate() {
        close(a[3] as f64, b[3] as f64, &format!("{label} alpha {i}"));
        for k in 0..3 {
            close(
                a[k] as f64 * a[3] as f64,
                b[k] as f64 * b[3] as f64,
                &format!("{label} premult {i}/{k}"),
            );
            if b[3] > 1e-8 {
                close(
                    a[k] as f64,
                    b[k] as f64,
                    &format!("{label} straight {i}/{k}"),
                );
            }
        }
    }
}
fn compare_tiles(result: &RenderResult, expected: &Image) {
    for (c, t) in &result.pixels.tiles {
        let mut p = vec![];
        for y in 0..t.height() {
            for x in 0..t.width() {
                p.push(
                    expected.p[(c.y as usize * 256 + y as usize) * expected.w
                        + c.x as usize * 256
                        + x as usize],
                );
            }
        }
        compare(
            &tile_pixels(t),
            &Image {
                w: t.width() as usize,
                h: t.height() as usize,
                p,
            },
            "global tile",
        );
    }
}
fn tile_pixels(t: &LinearTile) -> Vec<f32> {
    (0..t.height())
        .flat_map(|y| (0..t.width()).flat_map(move |x| t.sample(x, y).iter().copied()))
        .collect()
}
fn bits(a: &[f32], b: &[f32]) {
    assert_eq!(
        a.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
        b.iter().map(|v| v.to_bits()).collect::<Vec<_>>()
    );
}
fn install(d: &mut Document, at: usize, kind: Op) {
    d.apply(
        d.revision(),
        EditCommand::SetOperation {
            layer: d.snapshot().state.roots()[0],
            at,
            operation: Operation::new(kind).unwrap(),
        },
    )
    .unwrap();
}
fn render_compare(f: &Image, ops: &[Op], placement: [f64; 9], canvas: [usize; 2]) {
    let prefix = reference::stack(f, ops, placement, canvas);
    let expected =
        reference::resample(&prefix, placement, Sampling::Lanczos3, canvas[0], canvas[1]);
    let (d, store) = document_with(f, canvas, placement, ops, 256 << 20);
    let r = renderer(&store, None, BackendPreference::Cpu);
    compare(
        r.render(&d.snapshot(), &CancelToken::default())
            .unwrap()
            .pixels(),
        &expected,
        "public Renderer",
    );
    compare_tiles(&r.submit(request(&d)).unwrap().wait().unwrap(), &expected);
}

#[test]
fn standalone_detail_equations_alpha_cutoff_hidden_rgb_and_maximum_supports() {
    let f = fixture(5, 3);
    let ops = [
        Op::GaussianBlur { sigma_px: 0. },
        Op::GaussianBlur { sigma_px: 0.7 },
        Op::Unsharp {
            amount: 1.7,
            sigma_px: 0.8,
            threshold: 0.,
        },
        Op::Unsharp {
            amount: 2.,
            sigma_px: 0.8,
            threshold: 1.,
        },
        Op::BilateralDenoise {
            spatial_px: 1.2,
            range: 0.6,
            strength: 0.7,
        },
        Op::BilateralDenoise {
            spatial_px: 0.1,
            range: 1e-4,
            strength: 0.,
        },
        Op::Vignette {
            center: [0.3, 0.7],
            radii: [0.4, 0.6],
            softness: 0.6,
            ev: -2.,
        },
    ];
    for op in ops {
        let actual = op.apply(&frame(&f), &ResourceLimits::default()).unwrap();
        compare(
            actual.pixels(),
            &reference::operation(&f, &op, ID, [f.w, f.h]),
            op.tag(),
        );
        if matches!(op, Op::GaussianBlur { sigma_px: 0. }) {
            bits(actual.pixels(), &f.packed());
        }
        render_compare(&f, &[op], ID, [f.w, f.h]);
    }
    // A constant tiny-alpha HDR image makes both denominator branches
    // analytical, independent of the spatial sum implementation.
    for alpha in [1e-12f32, 4e-9, 2e-8, 0.25] {
        let f = Image {
            w: 1,
            h: 1,
            p: vec![[65536., -8192., 2., alpha]],
        };
        for op in [
            Op::Unsharp {
                amount: 1.,
                sigma_px: 0.1,
                threshold: 0.,
            },
            Op::BilateralDenoise {
                spatial_px: 0.1,
                range: 4.,
                strength: 1.,
            },
        ] {
            let a = op.apply(&frame(&f), &ResourceLimits::default()).unwrap();
            assert_eq!(a.pixels()[3].to_bits(), alpha.to_bits());
            let gain = if alpha > 1e-8 {
                1.
            } else if matches!(op, Op::Unsharp { .. }) {
                2.
            } else {
                0.
            };
            for k in 0..3 {
                close(
                    a.pixels()[k] as f64,
                    f.p[0][k] as f64 * gain,
                    "cutoff straight",
                );
                close(
                    a.pixels()[k] as f64 * alpha as f64,
                    f.p[0][k] as f64 * gain * alpha as f64,
                    "cutoff HDR premult",
                );
            }
            let (d, store) = document(&f, std::slice::from_ref(&op));
            let rendered = renderer(&store, None, BackendPreference::Cpu)
                .render(&d.snapshot(), &CancelToken::default())
                .unwrap();
            bits(rendered.pixels(), a.pixels());
        }
    }
    let mut hidden = fixture(3, 1);
    hidden.p[0] = [1e20, -1e20, 1e20, 0.];
    let mut zero = hidden.clone();
    zero.p[0] = [0.; 4];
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
        let a = op
            .apply(&frame(&hidden), &ResourceLimits::default())
            .unwrap();
        let b = op.apply(&frame(&zero), &ResourceLimits::default()).unwrap();
        bits(a.pixels(), b.pixels());
        compare(
            a.pixels(),
            &reference::operation(&zero, &op, ID, [3, 1]),
            "maximum support",
        );
        render_compare(&hidden, &[op], ID, [3, 1]);
    }
}

#[test]
fn gaussian_impulse_energy_clamped_edges_and_geometric_transparency() {
    let mut f = Image {
        w: 13,
        h: 13,
        p: vec![[0., 0., 0., 1.]; 169],
    };
    f.p[6 * 13 + 6] = [1., 1., 1., 1.];
    let op = Op::GaussianBlur { sigma_px: 1. };
    let a = op.apply(&frame(&f), &ResourceLimits::default()).unwrap();
    let energy: f64 = a.pixels().chunks_exact(4).map(|p| p[0] as f64).sum();
    assert!((energy - 1.).abs() <= 1e-4);
    compare(
        a.pixels(),
        &reference::operation(&f, &op, ID, [13, 13]),
        "impulse",
    );
    let one = Image {
        w: 1,
        h: 1,
        p: vec![[2., -1., 4., 0.5]],
    };
    let b = op.apply(&frame(&one), &ResourceLimits::default()).unwrap();
    bits(b.pixels(), &one.packed());
    let h = Homography::new([1., 0., 0.5, 0., 1., 0., 0., 0., 1.]).unwrap();
    let op = Op::Resample {
        transform: h,
        sampling: Sampling::Bilinear,
    };
    let b = op.apply(&frame(&one), &ResourceLimits::default()).unwrap();
    assert_eq!(
        b.pixels()[3],
        0.25,
        "out-of-domain geometric tap retains its weight"
    );
    compare(
        b.pixels(),
        &reference::operation(&one, &op, ID, [1, 1]),
        "transparent exterior",
    );
}

#[test]
fn explicit_samplers_projective_jacobian_minification_and_near_lattice() {
    let checker = Image {
        w: 8,
        h: 1,
        p: (0..8)
            .map(|i| [f32::from(i % 2 != 0); 4])
            .map(|mut p| {
                p[3] = 1.;
                p
            })
            .collect(),
    };
    let box_op = Op::Resample {
        transform: Homography::new([0.25, 0., 0., 0., 1., 0., 0., 0., 1.]).unwrap(),
        sampling: Sampling::Nearest,
    };
    let boxed = box_op
        .apply(&frame(&checker), &ResourceLimits::default())
        .unwrap();
    bits(
        &boxed.pixels()[..8],
        &[0.5, 0.5, 0.5, 1., 0.5, 0.5, 0.5, 1.],
    );
    render_compare(&checker, &[box_op], ID, [2, 1]);
    let tie = Image {
        w: 3,
        h: 1,
        p: vec![[1., 0., 0., 1.], [2., 0., 0., 1.], [3., 0., 0., 1.]],
    };
    let op = Op::Resample {
        transform: Homography::new([1., 0., -0.5, 0., 1., 0., 0., 0., 1.]).unwrap(),
        sampling: Sampling::Nearest,
    };
    bits(
        op.apply(&frame(&tie), &ResourceLimits::default())
            .unwrap()
            .pixels(),
        &[2., 0., 0., 1., 3., 0., 0., 1., 0., 0., 0., 0.],
    );
    let f = fixture(11, 7);
    let transforms = [
        [1., 0.2, 0.37, -0.1, 1., -0.21, 0., 0., 1.],
        [0.42, 0., 0.1, 0., 0.61, 0.2, 0., 0., 1.],
        [0.9, 0.05, 0.3, -0.03, 1.1, 0.2, 0.017, -0.009, 1.],
        [1., -0.0001, 0.001, 0.0001, 1., -0.001, 0., 0., 1.],
    ];
    for m in transforms {
        for sampling in [Sampling::Nearest, Sampling::Bilinear, Sampling::Lanczos3] {
            let op = Op::Resample {
                transform: Homography::new(m).unwrap(),
                sampling,
            };
            let e = reference::operation(&f, &op, ID, [f.w, f.h]);
            compare(
                op.apply(&frame(&f), &ResourceLimits::default())
                    .unwrap()
                    .pixels(),
                &e,
                "standalone sampler",
            );
            render_compare(&f, &[op], ID, [f.w, f.h]);
        }
    }
    let m = transforms[3];
    let e = reference::resample(&f, m, Sampling::Lanczos3, f.w, f.h);
    assert!(
        e.p.iter()
            .zip(&f.p)
            .any(|(a, b)| a[3] > 0.1 && (a[0] - b[0]).abs() > 0.001),
        "near-lattice fixture must distinguish reconstruction from snapping"
    );
    render_compare(&f, &[], m, [13, 9]);
    // Wide footprint crosses many nonadjacent source tiles successfully.
    let f = fixture(2049, 2);
    for m in [
        [1. / 400., 0., 0., 0., 1., 0., 0., 0., 1.],
        [0.003, 0.0003, 0.1, 0., 1., 0., 0.0002, 0., 1.],
    ] {
        render_compare(&f, &[], m, [5, 2]);
        let (d, _) = document_with(&f, [5, 2], m, &[], 256 << 20);
        let plan = dependency_plan(request(&d)).unwrap();
        let placement = plan
            .tasks
            .iter()
            .find(|t| matches!(t.stage, TileStage::Transform { .. }))
            .unwrap();
        assert!(placement.dependencies.len() >= 4);
        assert!(
            placement
                .dependencies
                .iter()
                .map(|d| d.coord.x)
                .max()
                .unwrap()
                >= 3
        );
    }
}

#[test]
fn ordered_prefixes_seams_roi_odd_mips_and_intermediate_clipping() {
    let resample = |dx, mode| Op::Resample {
        transform: Homography::new([1., 0., dx, 0., 1., 0., 0., 0., 1.]).unwrap(),
        sampling: mode,
    };
    let stacks = [
        vec![
            Op::Exposure { ev: 1. },
            Op::GaussianBlur { sigma_px: 0.7 },
            Op::GaussianBlur { sigma_px: 1.1 },
        ],
        vec![
            Op::GaussianBlur { sigma_px: 0.8 },
            resample(0.4, Sampling::Lanczos3),
            Op::BilateralDenoise {
                spatial_px: 0.6,
                range: 0.9,
                strength: 0.7,
            },
        ],
        vec![
            resample(2., Sampling::Nearest),
            Op::Exposure { ev: -1. },
            resample(-2., Sampling::Nearest),
        ],
    ];
    for width in [255, 256, 257, 513] {
        let f = fixture(width, 3);
        for ops in &stacks {
            let e = reference::stack(&f, ops, ID, [width, 3]);
            let (d, store) = document(&f, ops);
            let r = renderer(&store, None, BackendPreference::Cpu);
            compare(
                r.render(&d.snapshot(), &CancelToken::default())
                    .unwrap()
                    .pixels(),
                &e,
                "monolithic vs tiles",
            );
            let full = r.submit(request(&d)).unwrap().wait().unwrap();
            for x in [0, 254, 255, 256, 512].into_iter().filter(|x| *x < width) {
                let mut q = request(&d);
                q.roi.x = x as i64;
                q.roi.width = 1;
                let roi = r.submit(q).unwrap().wait().unwrap();
                compare_tiles(&roi, &e);
                for (coord, tile) in roi.pixels.tiles {
                    let matching = full.pixels.tiles.iter().find(|(c, _)| c == &coord).unwrap();
                    bits(&tile_pixels(&tile), &tile_pixels(&matching.1));
                }
            }
            let mut q = request(&d);
            q.mip = 1;
            compare_tiles(&r.submit(q).unwrap().wait().unwrap(), &reference::mip(&e));
        }
    }
    let f = Image {
        w: 5,
        h: 1,
        p: vec![[1., 2., 3., 1.]; 5],
    };
    let e = reference::stack(&f, &stacks[2], ID, [5, 1]);
    assert_eq!(
        &e.p[3..],
        &[[0.; 4]; 2],
        "clipped first-prefix pixels cannot reappear"
    );
}

#[test]
fn vignette_uses_document_after_placement_crop_and_roi() {
    let f = fixture(513, 3);
    let ops = [Op::Vignette {
        center: [0.2, 0.75],
        radii: [0.6, 0.8],
        softness: 0.9,
        ev: -3.,
    }];
    let (mut d, store) = document_with(
        &f,
        [519, 7],
        [1., 0., 3., 0., 1., 2., 0., 0., 1.],
        &ops,
        256 << 20,
    );
    d.apply(
        d.revision(),
        EditCommand::SetCanvas {
            geometry: CanvasEdit::CropAt {
                canvas: CanvasSpec::new(509, 4).unwrap(),
                x: 4,
                y: 1,
            },
        },
    )
    .unwrap();
    let placement = [1., 0., -1., 0., 1., 1., 0., 0., 1.];
    let prefix = reference::stack(&f, &ops, placement, [509, 4]);
    let e = reference::resample(&prefix, placement, Sampling::Lanczos3, 509, 4);
    let r = renderer(&store, None, BackendPreference::Cpu);
    compare(
        r.render(&d.snapshot(), &CancelToken::default())
            .unwrap()
            .pixels(),
        &e,
        "placed vignette",
    );
    let mut q = request(&d);
    q.roi.x = 256;
    q.roi.width = 1;
    compare_tiles(&r.submit(q).unwrap().wait().unwrap(), &e);
}

fn source_bytes(s: &DocumentSnapshot) -> Vec<(ContentHash, Vec<u8>)> {
    s.sources
        .record(s.state.source())
        .unwrap()
        .tiles()
        .iter()
        .map(|t| {
            let mut bytes = vec![];
            s.sources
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
fn canvas_fractional_aspect_turns_flips_resize_straighten_and_history() {
    let mut f = fixture(7, 4);
    // Exact paths retain archival hidden RGB and signed-zero bits.
    f.p[0] = [-0., -4., 16., 0.];
    let (mut d, store) = document(&f, &[]);
    let initial = d.snapshot();
    let original = source_bytes(&initial);
    let r = renderer(&store, None, BackendPreference::Cpu);
    for (edit, matrix, size) in [
        (
            CanvasEdit::Rotate { quarter_turns: 1 },
            [0., -1., 4., 1., 0., 0., 0., 0., 1.],
            [4, 7],
        ),
        (
            CanvasEdit::Rotate { quarter_turns: 2 },
            [-1., 0., 7., 0., -1., 4., 0., 0., 1.],
            [7, 4],
        ),
        (
            CanvasEdit::Rotate { quarter_turns: 3 },
            [0., 1., 0., -1., 0., 7., 0., 0., 1.],
            [4, 7],
        ),
        (
            CanvasEdit::flip(initial.state.canvas(), true).unwrap(),
            [-1., 0., 7., 0., 1., 0., 0., 0., 1.],
            [7, 4],
        ),
        (
            CanvasEdit::flip(initial.state.canvas(), false).unwrap(),
            [1., 0., 0., 0., -1., 4., 0., 0., 1.],
            [7, 4],
        ),
    ] {
        d.apply(d.revision(), EditCommand::SetCanvas { geometry: edit })
            .unwrap();
        let changed = d.snapshot().state_id;
        let e = reference::resample(&f, matrix, Sampling::Lanczos3, size[0], size[1]);
        bits(
            r.render(&d.snapshot(), &CancelToken::default())
                .unwrap()
                .pixels(),
            &e.packed(),
        );
        assert_eq!(source_bytes(&d.snapshot()), original);
        d.undo().unwrap();
        assert_eq!(d.snapshot().state_id, initial.state_id);
        d.redo().unwrap();
        assert_eq!(d.snapshot().state_id, changed);
        d.undo().unwrap();
    }
    // Continuous [1.2,.4,6.1,3.7], aspect 1.5 -> width4.9,height3.2666,
    // center(3.65,2.05), then outward edges [1,0,7,4].
    let edit =
        CanvasEdit::crop_rect(initial.state.canvas(), [1.2, 0.4, 6.1, 3.7], Some(1.5)).unwrap();
    match &edit {
        CanvasEdit::CropAt { canvas, x, y } => {
            assert_eq!((*x, *y, canvas.width, canvas.height), (1, 0, 6, 4))
        }
        _ => panic!("expected translated crop"),
    }
    d.apply(d.revision(), EditCommand::SetCanvas { geometry: edit })
        .unwrap();
    let e = reference::resample(
        &f,
        [1., 0., -1., 0., 1., 0., 0., 0., 1.],
        Sampling::Lanczos3,
        6,
        4,
    );
    bits(
        r.render(&d.snapshot(), &CancelToken::default())
            .unwrap()
            .pixels(),
        &e.packed(),
    );
    d.undo().unwrap();
    let constrained =
        CanvasEdit::crop_rect(initial.state.canvas(), [1.2, 0.4, 6.1, 3.7], Some(0.75)).unwrap();
    match constrained {
        CanvasEdit::CropAt { canvas, x, y } => {
            assert_eq!((x, y, canvas.width, canvas.height), (2, 0, 3, 4))
        }
        _ => panic!("width-constrained aspect crop"),
    }
    let outward = CanvasEdit::crop_rect(
        initial.state.canvas(),
        [1. - f64::EPSILON, 0., 2., 1.],
        None,
    )
    .unwrap();
    match outward {
        CanvasEdit::Crop { canvas } => assert_eq!((canvas.width, canvas.height), (2, 1)),
        CanvasEdit::CropAt { canvas, x, y } => {
            assert_eq!((x, y, canvas.width, canvas.height), (0, 0, 2, 1))
        }
        _ => panic!("outward numeric rounding"),
    }
    assert!(CanvasEdit::straighten(&CanvasSpec::new(1, 1).unwrap(), 45., true).is_err());
    for rect in [[-0.01, 0., 2., 2.], [0., 0., 0., 1.], [0., 0., 8., 1.]] {
        assert!(CanvasEdit::crop_rect(initial.state.canvas(), rect, None).is_err());
    }
    let target = CanvasSpec {
        width: 5,
        height: 3,
        dpi_x: 144.,
        dpi_y: 72.,
    };
    d.apply(
        d.revision(),
        EditCommand::SetCanvas {
            geometry: CanvasEdit::Resize { canvas: target },
        },
    )
    .unwrap();
    let matrix = [5. / 7., 0., 0., 0., 3. / 4., 0., 0., 0., 1.];
    assert_eq!(
        d.snapshot()
            .state
            .layer(initial.state.roots()[0])
            .unwrap()
            .transform
            .matrix(),
        &matrix
    );
    compare(
        r.render(&d.snapshot(), &CancelToken::default())
            .unwrap()
            .pixels(),
        &reference::resample(&f, matrix, Sampling::Lanczos3, 5, 3),
        "resize",
    );
    assert_eq!(d.snapshot().state.canvas().dpi_x, 144.);
    d.undo().unwrap();
    for inscribed in [false, true] {
        let edit = CanvasEdit::straighten(initial.state.canvas(), 30., inscribed).unwrap();
        let CanvasEdit::Transform { canvas, transform } = &edit else {
            panic!("free rotation")
        };
        let (w, h, m) = (
            canvas.width as usize,
            canvas.height as usize,
            *transform.matrix(),
        );
        // Derive maximum centered rectangle by checking the stationary point
        // and feasible intersection, independently from the returned transform.
        if inscribed {
            let (a, b) = (30f64.to_radians().cos(), 0.5);
            let candidates = [
                (
                    (3.5 * a - 2. * b) / (a * a - b * b),
                    (2. * a - 3.5 * b) / (a * a - b * b),
                ),
                (3.5 / (2. * a), 3.5 / (2. * b)),
                (2. / (2. * b), 2. / (2. * a)),
            ];
            let best = candidates
                .into_iter()
                .filter(|(u, v)| {
                    *u > 0.
                        && *v > 0.
                        && a * u + b * v <= 3.5 + 1e-12
                        && b * u + a * v <= 2. + 1e-12
                })
                .max_by(|a, b| (a.0 * a.1).total_cmp(&(b.0 * b.1)))
                .unwrap();
            assert_eq!(
                (w, h),
                (
                    (2. * best.0).floor() as usize,
                    (2. * best.1).floor() as usize
                )
            );
            for (x, y) in [
                (0., 0.),
                (w as f64, 0.),
                (0., h as f64),
                (w as f64, h as f64),
            ] {
                let p = reference::point(reference::inverse(m), x, y);
                assert!(
                    p[0] >= -1e-12 && p[0] <= 7. + 1e-12 && p[1] >= -1e-12 && p[1] <= 4. + 1e-12
                );
            }
        } else {
            assert_eq!((w, h), (9, 8));
        }
        let (a, b) = (30f64.to_radians().cos(), 30f64.to_radians().sin());
        let (tx, ty) = if inscribed {
            (w as f64 / 2. - 3.5, h as f64 / 2. - 2.)
        } else {
            (1., 2.)
        };
        let expected_matrix = [
            a,
            -b,
            3.5 - a * 3.5 + b * 2. + tx,
            b,
            a,
            2. - b * 3.5 - a * 2. + ty,
            0.,
            0.,
            1.,
        ];
        for i in 0..9 {
            assert!(
                (m[i] - expected_matrix[i]).abs() < 1e-12,
                "straighten matrix coefficient {i}"
            );
        }
        d.apply(d.revision(), EditCommand::SetCanvas { geometry: edit })
            .unwrap();
        compare(
            r.render(&d.snapshot(), &CancelToken::default())
                .unwrap()
                .pixels(),
            &reference::resample(&f, expected_matrix, Sampling::Lanczos3, w, h),
            "straighten",
        );
        assert_eq!(source_bytes(&d.snapshot()), original);
        d.undo().unwrap();
        assert_eq!(d.snapshot().state_id, initial.state_id);
    }
}

#[test]
fn root_selection_transform_once_child_masks_fixed_and_locks_atomic() {
    let (base, store) = document(&fixture(3, 2), &[]);
    let snapshot = base.snapshot();
    let encoded = LinearTile::with_channels(1, 1, 1, &[0.5], &ResourceLimits::default())
        .unwrap()
        .encode();
    let hash = store
        .put(
            BlobKind::LinearPixels,
            &mut Cursor::new(&encoded),
            encoded.len() as u64,
            &CancelToken::default(),
        )
        .unwrap();
    let mask_record = SourceRecord::new(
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
            byte_length: encoded.len() as u32,
        }],
        "T019 own-plane mask".into(),
    )
    .unwrap();
    let mask = MaskRef {
        source: mask_record.id(),
        mask_to_owner: Homography::new([1., 0., 0., 0., 1., 0., -0.6, 0., 1.]).unwrap(),
        enabled: true,
    };
    let sources = Arc::new(
        SourceStore::new(
            vec![
                snapshot
                    .sources
                    .record(snapshot.state.source())
                    .unwrap()
                    .clone(),
                mask_record,
            ],
            store.shared(),
        )
        .unwrap(),
    );
    let mut child = snapshot
        .state
        .layer(snapshot.state.roots()[0])
        .unwrap()
        .clone();
    child.transform = Homography::new([1., 0., 1., 0., 1., 0., 0., 0., 1.]).unwrap();
    child.mask = Some(mask.clone());
    let mut group = Layer::raster("T019 group".into(), snapshot.state.source());
    group.kind = LayerKind::Group {
        children: vec![child.id],
    };
    group.transform = Homography::new([1., 0., 2., 0., 1., 1., 0., 0., 1.]).unwrap();
    let mut adjustment = Layer::raster("T019 adjustment".into(), snapshot.state.source());
    adjustment.kind = LayerKind::Adjustment { ops: vec![] };
    let state = DocumentState::new(
        CanvasSpec::new(9, 5).unwrap(),
        vec![group.id, adjustment.id],
        vec![group.clone(), child.clone(), adjustment.clone()],
        Some(mask.clone()),
        ProfileSet::default(),
        Metadata::default(),
        &sources,
    )
    .unwrap();
    let mut d = Document::new(state, sources.clone(), HistoryLimits::default()).unwrap();
    let before = d.snapshot().state_id;
    let m = [1.25, 0.1, 1., 0., 1.5, 2., 0., 0., 1.];
    d.apply(
        d.revision(),
        EditCommand::SetCanvas {
            geometry: CanvasEdit::Transform {
                canvas: CanvasSpec::new(16, 12).unwrap(),
                transform: Homography::new(m).unwrap(),
            },
        },
    )
    .unwrap();
    let s = d.snapshot();
    assert_eq!(
        s.state.layer(group.id).unwrap().transform.matrix(),
        &reference::multiply(m, *group.transform.matrix())
    );
    assert_eq!(s.state.layer(child.id).unwrap().transform, child.transform);
    assert_eq!(
        s.state
            .layer(child.id)
            .unwrap()
            .mask
            .as_ref()
            .unwrap()
            .mask_to_owner,
        mask.mask_to_owner
    );
    assert_eq!(
        s.state.layer(adjustment.id).unwrap().transform.matrix(),
        &ID
    );
    let v = serde_json::to_value(&*s.state).unwrap();
    let selected: Vec<f64> = v["selection"]["mask_to_owner"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_f64().unwrap())
        .collect();
    assert_eq!(
        selected,
        reference::multiply(m, *mask.mask_to_owner.matrix())
    );
    d.undo().unwrap();
    assert_eq!(d.snapshot().state_id, before);
    d.redo().unwrap();
    assert_eq!(d.snapshot().state_id, s.state_id);
    d.undo().unwrap();
    for locked in [child.id, group.id] {
        d.apply(
            d.revision(),
            EditCommand::SetLayer {
                layer: locked,
                patch: LayerPatch {
                    locked: Some(true),
                    ..Default::default()
                },
            },
        )
        .unwrap();
        let before = d.snapshot();
        let history = d.capture_project().unwrap().cursor();
        assert!(d
            .apply(
                d.revision(),
                EditCommand::SetCanvas {
                    geometry: CanvasEdit::flip(before.state.canvas(), true).unwrap()
                }
            )
            .is_err());
        assert_eq!(d.snapshot().state_id, before.state_id);
        assert_eq!(d.revision(), before.revision);
        assert_eq!(d.capture_project().unwrap().cursor(), history);
        d.undo().unwrap();
    }
    // A mask pole is judged on its one-pixel source, not nine-pixel canvas.
    let mut bad_child = child.clone();
    bad_child.mask.as_mut().unwrap().mask_to_owner =
        Homography::new([1., 0., 0., 0., 1., 0., -2., 0., 1.]).unwrap();
    assert!(DocumentState::new(
        CanvasSpec::new(9, 5).unwrap(),
        vec![bad_child.id],
        vec![bad_child],
        None,
        ProfileSet::default(),
        Metadata::default(),
        &sources
    )
    .is_err());
    // Each local mapping is valid; composition sends the source across the
    // ancestor pole at x=4 and must reject before publication.
    let mut group2 = group;
    group2.transform = Homography::new([1., 0., 0., 0., 1., 0., -0.25, 0., 1.]).unwrap();
    let mut child2 = child;
    child2.transform = Homography::new([1., 0., 3., 0., 1., 0., 0., 0., 1.]).unwrap();
    child2.mask = None;
    assert!(DocumentState::new(
        CanvasSpec::new(2, 2).unwrap(),
        vec![group2.id],
        vec![group2, child2],
        None,
        ProfileSet::default(),
        Metadata::default(),
        &sources
    )
    .is_err());
}

#[test]
fn actual_source_domains_forward_poles_and_valid_inverse_exterior() {
    let f = fixture(9, 2);
    // A forward pole at x=5 is outside the canvas, inside the source.
    let (mut d, store) = document_with(&f, [2, 2], ID, &[], 256 << 20);
    let before = d.snapshot();
    let result = d.apply(
        d.revision(),
        EditCommand::SetLayer {
            layer: before.state.roots()[0],
            patch: LayerPatch {
                transform: Some(Homography::new([1., 0., 0., 0., 1., 0., -0.2, 0., 1.]).unwrap()),
                ..Default::default()
            },
        },
    );
    assert!(matches!(
        result,
        Err(CoreError::InvalidParameter("projective pole"))
    ));
    assert_eq!(d.snapshot().state_id, before.state_id);
    assert_eq!(d.revision(), before.revision);
    // Smaller source; pole at x=5 outside source remains valid on a wide canvas.
    let small = fixture(3, 2);
    render_compare(&small, &[], [1., 0., 0., 0., 1., 0., -0.2, 0., 1.], [12, 4]);
    // Inverse denominator is exactly zero at destination center x=.5,
    // beyond the valid finite forward image. That output is transparent.
    render_compare(&small, &[], [1., 0., -4., 0., 1., 0., 2., 0., 1.], [7, 3]);
    render_compare(&f, &[], ID, [2, 2]);
    render_compare(&small, &[], ID, [9, 4]);
    assert_eq!(source_bytes(&d.snapshot()), source_bytes(&before));
    drop(store);
}

#[test]
fn global_content_keys_ignore_roi_revision_and_operation_uuid_but_bind_semantics() {
    let f = fixture(513, 3);
    let op = Op::GaussianBlur { sigma_px: 0.6 };
    let (mut d, store) = document(&f, std::slice::from_ref(&op));
    let baseline = dependency_plan(request(&d)).unwrap().outputs;
    let (independent_doc, _) = document(&f, std::slice::from_ref(&op));
    assert_eq!(
        dependency_plan(request(&independent_doc)).unwrap().outputs,
        baseline,
        "equal content survives new document/layer/operation UUIDs"
    );
    let r = renderer(&store, None, BackendPreference::Cpu);
    let first = r.submit(request(&d)).unwrap().wait().unwrap();
    let mut roi = request(&d);
    roi.roi.x = 256;
    roi.roi.width = 1;
    let plan = dependency_plan(roi).unwrap();
    assert_eq!(plan.outputs[0], baseline[1]);
    // Installing an equal typed operation creates a new operation UUID and revision.
    install(&mut d, 0, op.clone());
    assert_eq!(dependency_plan(request(&d)).unwrap().outputs, baseline);
    let second = r.submit(request(&d)).unwrap().wait().unwrap();
    assert!(Arc::ptr_eq(
        &first.pixels.tiles[1].1,
        &second.pixels.tiles[1].1
    ));
    let mut approximate = request(&d);
    approximate.quality = Quality::Approximate;
    assert_ne!(
        dependency_plan(approximate.clone()).unwrap().outputs,
        baseline
    );
    let approx = r.submit(approximate).unwrap().wait().unwrap();
    assert!(matches!(approx.quality, Quality::Approximate));
    for ((_, a), (_, b)) in first.pixels.tiles.iter().zip(&approx.pixels.tiles) {
        bits(&tile_pixels(a), &tile_pixels(b));
    }
    let layer = d.snapshot().state.roots()[0];
    d.apply(
        d.revision(),
        EditCommand::SetLayer {
            layer,
            patch: LayerPatch {
                name: Some("cosmetic UUID/revision".into()),
                ..Default::default()
            },
        },
    )
    .unwrap();
    assert_eq!(dependency_plan(request(&d)).unwrap().outputs, baseline);
    d.apply(
        d.revision(),
        EditCommand::SetLayer {
            layer,
            patch: LayerPatch {
                transform: Some(Homography::new([1., 0., 0.1, 0., 1., 0., 0., 0., 1.]).unwrap()),
                ..Default::default()
            },
        },
    )
    .unwrap();
    assert_ne!(dependency_plan(request(&d)).unwrap().outputs, baseline);
    d.undo().unwrap();
    d.apply(
        d.revision(),
        EditCommand::SetCanvas {
            geometry: CanvasEdit::Crop {
                canvas: CanvasSpec::new(512, 3).unwrap(),
            },
        },
    )
    .unwrap();
    assert_ne!(dependency_plan(request(&d)).unwrap().outputs, baseline);
    d.undo().unwrap();
    install(&mut d, 0, Op::GaussianBlur { sigma_px: 0.7 });
    assert_ne!(dependency_plan(request(&d)).unwrap().outputs, baseline);
    let mut keys = BTreeSet::new();
    for sampling in [Sampling::Nearest, Sampling::Bilinear, Sampling::Lanczos3] {
        install(
            &mut d,
            0,
            Op::Resample {
                transform: Homography::new([1., 0., 0.3, 0., 1., 0., 0., 0., 1.]).unwrap(),
                sampling,
            },
        );
        assert!(keys.insert(dependency_plan(request(&d)).unwrap().outputs[0].0));
    }
    let (other, _) = document(&fixture(512, 3), &[op]);
    assert_ne!(
        dependency_plan(request(&other)).unwrap().outputs[0].0,
        baseline[0].0
    );
}

fn kernels(version: u16) -> Vec<(KernelKind, u16)> {
    [
        KernelKind::Colour,
        KernelKind::Convolve,
        KernelKind::Resample,
        KernelKind::MaskBlend,
        KernelKind::Lut,
    ]
    .map(|k| (k, version))
    .to_vec()
}
struct CpuBackend {
    calls: AtomicUsize,
    version: u16,
}
impl CpuBackend {
    fn new(version: u16) -> Self {
        Self {
            calls: AtomicUsize::new(0),
            version,
        }
    }
}
impl RenderBackend for CpuBackend {
    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            generation: 19,
            hardware: false,
            kernels: kernels(self.version),
            max_tile_bytes: 1_048_576,
        }
    }
    fn execute(&self, p: &RenderPlan, c: &RenderContext) -> Result<RenderedTiles, RenderError> {
        self.calls.fetch_add(1, SeqCst);
        let mut tiles = vec![];
        for t in &p.tasks {
            assert_eq!(t.version, 3);
            let before = c.sources.blobs().resources().scratch.used();
            assert_eq!(
                before,
                t.scratch_bytes.max(1),
                "prepaid scratch (one-byte empty-pool sentinel)"
            );
            let tile = c.execute_cpu(t)?;
            assert_eq!(c.sources.blobs().resources().scratch.used(), before);
            tiles.push(c.publish(t, tile)?);
        }
        Ok(RenderedTiles {
            generation: 19,
            tiles,
        })
    }
}

#[test]
fn task2_domains_dependency_coverage_halos_and_separate_peak_declarations() {
    let f = fixture(513, 3);
    let ops = [
        Op::Exposure { ev: 1. },
        Op::GaussianBlur { sigma_px: 2. },
        Op::GaussianBlur { sigma_px: 3. },
    ];
    let (d, store) = document(&f, &ops);
    let mut q = request(&d);
    q.roi.x = 256;
    q.roi.width = 256;
    let plan = dependency_plan(q).unwrap();
    for (i, t) in plan.tasks.iter().enumerate() {
        assert_eq!(t.version, 3);
        assert_eq!(
            t.domain.extent,
            RectI {
                x: 0,
                y: 0,
                width: 513,
                height: 3
            }
        );
        assert_eq!(t.domain.to_document.matrix(), &ID);
        assert_eq!(t.output_channels, 4);
        assert_eq!(t.output_bytes, 1_048_576);
        assert_eq!(
            t.peak_bytes,
            if matches!(t.stage, TileStage::Source) {
                2_097_152
            } else {
                1_048_576
            }
        );
        let unique: BTreeSet<_> = t
            .dependencies
            .iter()
            .map(|d| d.key)
            .chain(t.inputs.iter().map(|d| d.key))
            .collect();
        let workspace = if matches!(t.stage, TileStage::Source) {
            0
        } else {
            t.scratch_bytes
        };
        assert_eq!(t.gpu_peak_bytes, (unique.len() + 2) * 1_048_576 + workspace);
        let mut row = 0;
        for strip in &t.strips {
            assert_eq!(strip.first_row, row);
            assert!(strip.rows > 0);
            assert!(strip.peak_bytes <= t.peak_bytes);
            row += strip.rows;
        }
        assert_eq!(row, t.bounds.height);
        for dep in &t.dependencies {
            let preceding = plan.tasks[..i]
                .iter()
                .find(|p| p.output == dep.key)
                .unwrap();
            assert_eq!(dep.domain, preceding.domain);
            assert_eq!(dep.bounds, preceding.bounds);
            assert_eq!(dep.channels, 4);
        }
        if let TileStage::Operation(Op::GaussianBlur { sigma_px }) = &t.stage {
            let radius = (3. * sigma_px).ceil() as usize;
            assert_eq!(
                t.scratch_bytes,
                (2 * radius + 1) * t.bounds.width as usize * 4 * 8 + (2 * radius + 1) * 8 + 4096
            );
            let x = t.bounds.x;
            let left = (x - radius as i64).max(0) as u32 / 256;
            let right = ((x + t.bounds.width as i64 - 1 + radius as i64).min(512)) as u32 / 256;
            assert_eq!(
                t.dependencies.iter().map(|d| d.coord.x).collect::<Vec<_>>(),
                (left..=right).collect::<Vec<_>>()
            );
            if t.coord.x == 1 {
                assert_eq!((left, right), (0, 2));
            }
            assert!(t.dependencies.iter().all(|d| d.halo == radius as u32));
            if *sigma_px == 3. {
                for dep in &t.dependencies {
                    assert!(matches!(
                        plan.tasks
                            .iter()
                            .find(|p| p.output == dep.key)
                            .unwrap()
                            .stage,
                        TileStage::Operation(Op::GaussianBlur { sigma_px: 2. })
                    ));
                }
            }
        }
    }
    drop(plan);
    let backend = Arc::new(CpuBackend::new(3));
    let r = renderer(&store, Some(backend.clone()), BackendPreference::Gpu);
    compare_tiles(
        &r.submit(request(&d)).unwrap().wait().unwrap(),
        &reference::stack(&f, &ops, ID, [513, 3]),
    );
    assert!(backend.calls.load(SeqCst) > 0);
}

#[test]
fn legacy_backend_refusal_auto_fallback_and_topological_resource_refusal() {
    let f = fixture(3, 2);
    for preference in [BackendPreference::Gpu, BackendPreference::Auto] {
        let (d, store) = document(&f, &[Op::GaussianBlur { sigma_px: 0.8 }]);
        let b = Arc::new(CpuBackend::new(1));
        let r = renderer(&store, Some(b.clone()), preference);
        let out = r.submit(request(&d)).unwrap().wait();
        if preference == BackendPreference::Gpu {
            assert!(matches!(out, Err(RenderError::UnsupportedKernel(_))));
        } else {
            let out = out.unwrap();
            assert!(out.stats.cpu_fallback);
            compare_tiles(
                &out,
                &reference::operation(&f, &Op::GaussianBlur { sigma_px: 0.8 }, ID, [3, 2]),
            );
        }
        assert_eq!(b.calls.load(SeqCst), 0);
    }
    // A large local minification needs eight source tiles concurrently.
    // Each individual source would fit 4MiB; the complete schedule cannot.
    let f = fixture(2049, 1);
    let (d, store) = document_with(
        &f,
        [5, 1],
        [1. / 400., 0., 0., 0., 1., 0., 0., 0., 1.],
        &[],
        256 << 20,
    );
    let b = Arc::new(CpuBackend::new(3));
    let r = Renderer::new(
        RendererConfig {
            threads: 1,
            preference: BackendPreference::Gpu,
            cpu_resident: 4 << 20,
            ..Default::default()
        },
        store.shared(),
        Some(b.clone()),
    )
    .unwrap();
    assert!(matches!(
        r.submit(request(&d)).unwrap().wait(),
        Err(RenderError::Core(CoreError::ResourceLimit(
            LimitKind::BufferBytes
        )))
    ));
    assert_eq!(
        b.calls.load(SeqCst),
        0,
        "known impossible complete schedule refused before source dispatch"
    );
}

#[test]
fn dead_prefix_cache_witness_32_identity_and_nonidentity_under_16mib() {
    let one = Image {
        w: 1,
        h: 1,
        p: vec![[0.25, 0.5, 1., 1.]],
    };
    for alternating in [false, true] {
        for bytes in [16usize << 20, 2usize << 20] {
            for merge in [false, true] {
                let (mut d, store) = document_with(&one, [1, 1], ID, &[], bytes);
                let source = d.snapshot().state.source();
                let resources = store.resources();
                for at in 0..32 {
                    install(
                        &mut d,
                        at,
                        if alternating {
                            Op::Exposure {
                                ev: if at % 2 == 0 { 1. } else { -1. },
                            }
                        } else {
                            Op::GaussianBlur { sigma_px: 0. }
                        },
                    );
                }
                let baseline = resources.cpu.used();
                let b = Arc::new(CpuBackend::new(3));
                if merge {
                    let result = PreparedMerge::new(
                        &d.snapshot(),
                        vec![d.snapshot().state.roots()[0]],
                        source,
                    );
                    if bytes == 16 << 20 {
                        assert!(
                            result.is_ok(),
                            "32-prefix feasible authentication: {alternating}"
                        );
                    } else {
                        assert!(matches!(
                            result,
                            Err(CoreError::ResourceLimit(LimitKind::BufferBytes))
                        ));
                    }
                    drop(result);
                } else {
                    let r = renderer(&store, Some(b.clone()), BackendPreference::Gpu);
                    let result = r.submit(request(&d)).unwrap().wait();
                    if bytes == 16 << 20 {
                        let out = result.unwrap();
                        bits(&tile_pixels(&out.pixels.tiles[0].1), &one.packed());
                        assert!(b.calls.load(SeqCst) >= 33);
                    } else {
                        assert!(matches!(
                            result,
                            Err(RenderError::Core(CoreError::ResourceLimit(
                                LimitKind::BufferBytes
                            )))
                        ));
                        assert_eq!(b.calls.load(SeqCst), 0);
                    }
                    drop(r);
                    // Also exercise the standalone public CPU Renderer sharing
                    // the very same session pool and executor.
                    let r = renderer(&store, None, BackendPreference::Cpu);
                    let result = r.render(&d.snapshot(), &CancelToken::default());
                    if bytes == 16 << 20 {
                        bits(result.unwrap().pixels(), &one.packed());
                    } else {
                        assert!(matches!(
                            result,
                            Err(CoreError::ResourceLimit(LimitKind::BufferBytes))
                        ));
                    }
                }
                assert_eq!(resources.cpu.used(), baseline);
                assert_eq!(resources.scratch.used(), 0);
                assert_eq!(resources.gpu.used(), 0);
                println!("T019 cache alternating={alternating} merge={merge} bytes={bytes} baseline={baseline} peak={}",resources.cpu.peak());
                assert!(resources.cpu.peak() <= bytes);
                drop(d);
                drop(store);
                assert_eq!(resources.cpu.used(), 0);
            }
        }
    }
}

#[test]
fn useful_cache_reuse_pinned_caller_survives_eviction_and_genuine_shortage() {
    let one = Image {
        w: 1,
        h: 1,
        p: vec![[0.25, 0.5, 1., 1.]],
    };
    let (mut d, store) = document_with(&one, [1, 1], ID, &[], 16 << 20);
    let resources = store.resources();
    let b = Arc::new(CpuBackend::new(3));
    let r = renderer(&store, Some(b.clone()), BackendPreference::Gpu);
    let first = r.submit(request(&d)).unwrap().wait().unwrap();
    let count = b.calls.load(SeqCst);
    let second = r.submit(request(&d)).unwrap().wait().unwrap();
    let held = first.pixels.tiles[0].1.clone();
    assert!(Arc::ptr_eq(&held, &second.pixels.tiles[0].1));
    assert_eq!(b.calls.load(SeqCst), count, "useful cache remains enabled");
    drop(first);
    drop(second);
    for at in 0..32 {
        install(
            &mut d,
            at,
            Op::Exposure {
                ev: if at % 2 == 0 { 1. } else { -1. },
            },
        );
    }
    let out = r.submit(request(&d)).unwrap().wait().unwrap();
    bits(&tile_pixels(&out.pixels.tiles[0].1), &one.packed());
    bits(&tile_pixels(&held), &one.packed());
    drop(out);
    // Caller reservations cannot be evicted along with cache references.
    install(&mut d, 0, Op::Exposure { ev: 0.5 });
    let pinned = resources
        .cpu
        .reserve((16 << 20) - resources.cpu.used() - 4096)
        .unwrap();
    let count = b.calls.load(SeqCst);
    let result = r.submit(request(&d));
    let error = match result {
        Ok(job) => job.wait().err().unwrap(),
        Err(e) => RenderError::Core(e),
    };
    assert!(matches!(
        error,
        RenderError::Core(CoreError::ResourceLimit(LimitKind::BufferBytes))
    ));
    assert_eq!(b.calls.load(SeqCst), count);
    drop(pinned);
    drop(r);
    drop(d);
    drop(store);
    assert_eq!(resources.cpu.used(), 1_048_576);
    bits(&tile_pixels(&held), &one.packed());
    drop(held);
    assert_eq!(resources.cpu.used(), 0);
}

#[test]
fn standalone_renderer_authenticated_merge_agree_and_refuse_forgery_stale_cancel() {
    let f = fixture(9, 3);
    for op in [
        Op::GaussianBlur { sigma_px: 0.8 },
        Op::Unsharp {
            amount: 1.4,
            sigma_px: 1.,
            threshold: 0.2,
        },
        Op::BilateralDenoise {
            spatial_px: 0.6,
            range: 1.2,
            strength: 0.7,
        },
        Op::Resample {
            transform: Homography::new([1., 0.1, 0.3, 0., 1., 0.1, 0.002, 0., 1.]).unwrap(),
            sampling: Sampling::Lanczos3,
        },
        Op::Vignette {
            center: [0.2, 0.7],
            radii: [0.5, 0.6],
            softness: 0.6,
            ev: -2.,
        },
    ] {
        let (mut d, store) = document(&f, std::slice::from_ref(&op));
        let layer = d.snapshot().state.roots()[0];
        let before = d.snapshot();
        let e = reference::operation(&f, &op, ID, [9, 3]);
        let direct = op.apply(&frame(&f), &ResourceLimits::default()).unwrap();
        compare(direct.pixels(), &e, "standalone");
        let r = renderer(&store, None, BackendPreference::Cpu);
        let actual = r.render(&before, &CancelToken::default()).unwrap();
        compare(actual.pixels(), &e, "merge independent expected");
        bits(actual.pixels(), direct.pixels());
        let record = stage_frame(
            &actual,
            None,
            "T019 actual float merge".into(),
            &store,
            &CancelToken::default(),
        )
        .unwrap();
        let rendered = record.id();
        d.install_source(record.clone()).unwrap();
        assert!(matches!(
            PreparedMerge::new(&d.snapshot(), vec![layer], before.state.source()),
            Err(CoreError::StalePreimage)
        ));
        let cancelled = CancelToken::default();
        cancelled.cancel();
        assert!(matches!(
            PreparedMerge::new_cancel(&d.snapshot(), vec![layer], rendered, &cancelled),
            Err(CoreError::Cancelled)
        ));
        let mut forged = d.snapshot();
        forged.revision = Revision(forged.revision.0 + 1);
        assert!(matches!(
            PreparedMerge::new(&forged, vec![layer], rendered),
            Err(CoreError::StalePreimage)
        ));
        assert_eq!(d.snapshot().state_id, before.state_id);
        let prepared = PreparedMerge::new(&d.snapshot(), vec![layer], rendered).unwrap();
        install(&mut d, 0, Op::Exposure { ev: 0.5 });
        let changed = d.snapshot().state_id;
        assert!(d
            .apply(
                d.revision(),
                EditCommand::Merge {
                    layers: vec![layer],
                    rendered: prepared
                }
            )
            .is_err());
        assert_eq!(d.snapshot().state_id, changed);
        d.undo().unwrap();
        // Source staging is transient; undo restores the old root's source store.
        d.install_source(record).unwrap();
        let prepared = PreparedMerge::new(&d.snapshot(), vec![layer], rendered).unwrap();
        d.apply(
            d.revision(),
            EditCommand::Merge {
                layers: vec![layer],
                rendered: prepared,
            },
        )
        .unwrap();
        compare(
            r.render(&d.snapshot(), &CancelToken::default())
                .unwrap()
                .pixels(),
            &e,
            "authenticated merge",
        );
        d.undo().unwrap();
        assert_eq!(d.snapshot().state_id, before.state_id);
        d.redo().unwrap();
        compare(
            r.render(&d.snapshot(), &CancelToken::default())
                .unwrap()
                .pixels(),
            &e,
            "merge redo",
        );
    }
}

struct Temp(PathBuf);
impl Temp {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let p = std::env::temp_dir().join(format!(
            "vlys-T019-{tag}-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            NEXT.fetch_add(1, SeqCst)
        ));
        std::fs::DirBuilder::new().mode(0o700).create(&p).unwrap();
        Self(p)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn oracle(path: &Path) -> serde_json::Value {
    let out = Command::new("python3")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("native_archive_oracle.py"))
        .arg("inspect")
        .arg(path)
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}
fn png_expected(path: &Path, e: &Image) {
    let v = oracle(path);
    let rgba = v["preview"]["rgba"].as_array().unwrap();
    assert_eq!(rgba.len(), e.p.len() * 4);
    // Native merged-srgb8-v1 uses the preserved direct primaries conversion,
    // sRGB encoding and final clip, as in the accepted T016 PNG oracle.
    let matrix = [
        [1.6604910021084345, -0.5876411387885495, -0.0728498633198849],
        [-0.1245504745215907, 1.1328998971259599, -0.0083494226043692],
        [-0.0181507633549053, -0.1005788980080074, 1.1187296613629127],
    ];
    for (i, p) in e.p.iter().enumerate() {
        let c = p[..3].iter().map(|x| *x as f64).collect::<Vec<_>>();
        for (k, row) in matrix.iter().enumerate() {
            let linear: f64 = row.iter().zip(&c).map(|(m, x)| m * x).sum();
            let encoded = if linear.abs() <= 0.0031308 {
                12.92 * linear
            } else {
                linear.signum() * (1.055 * linear.abs().powf(1. / 2.4) - 0.055)
            };
            let wanted = (encoded.clamp(0., 1.) * 255.).round_ties_even() as i64;
            let actual = rgba[i * 4 + k].as_i64().unwrap();
            assert!(
                (actual - wanted).abs() <= 1,
                "PNG pixel {i}/{k} actual={actual} expected={wanted}"
            );
        }
        assert_eq!(
            rgba[i * 4 + 3].as_u64().unwrap(),
            (p[3] as f64 * 255.).round_ties_even() as u64
        );
    }
}

#[test]
fn native_spatial_png_canonical_source_history_snapshot_and_recovery() {
    let f = fixture(9, 3);
    for op in [
        Op::GaussianBlur { sigma_px: 0.8 },
        Op::Unsharp {
            amount: 1.2,
            sigma_px: 0.7,
            threshold: 0.1,
        },
        Op::BilateralDenoise {
            spatial_px: 0.8,
            range: 0.9,
            strength: 0.7,
        },
        Op::Vignette {
            center: [0.2, 0.7],
            radii: [0.5, 0.6],
            softness: 0.8,
            ev: -1.,
        },
        Op::Resample {
            transform: Homography::new([1., 0.1, 0.3, 0., 1., 0., 0.003, 0., 1.]).unwrap(),
            sampling: Sampling::Bilinear,
        },
    ] {
        let temp = Temp::new("native");
        let recovery = Temp::new("recovery");
        let (mut d, store) = document(&f, &[]);
        let initial = d.snapshot().state_id;
        let source = source_bytes(&d.snapshot());
        install(&mut d, 0, op.clone());
        let named = d
            .name_snapshot(d.revision(), "T019 C5 pre-crop".into())
            .unwrap();
        d.apply(
            d.revision(),
            EditCommand::SetCanvas {
                geometry: CanvasEdit::CropAt {
                    canvas: CanvasSpec::new(7, 3).unwrap(),
                    x: 1,
                    y: 0,
                },
            },
        )
        .unwrap();
        let placement = [1., 0., -1., 0., 1., 0., 0., 0., 1.];
        let e = reference::resample(
            &reference::operation(&f, &op, placement, [7, 3]),
            placement,
            Sampling::Lanczos3,
            7,
            3,
        );
        let current = d.snapshot().state_id;
        let capture = d.capture_project().unwrap();
        let canonical = canonical_bytes(&capture).unwrap().to_vec();
        let path = temp.0.join("spatial-v1.vlys");
        let token = CancelToken::default();
        save_native(&capture, &path, &SaveOptions::default(), &token).unwrap();
        assert_eq!(token.check(), Ok(()));
        png_expected(&path, &e);
        let archive_hash = format!("{:x}", Sha256::digest(std::fs::read(&path).unwrap()));
        let mut session =
            RecoverySession::open_private(&recovery.0, SaveOptions::default()).unwrap();
        session.replay(&store, &CancelToken::default()).unwrap();
        session.queue(&capture, Instant::now()).unwrap();
        session
            .flush(Instant::now(), &CancelToken::default())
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
            canonical
        );
        assert_eq!(source_bytes(&loaded.document.snapshot()), source);
        compare(
            renderer(&sink, None, BackendPreference::Cpu)
                .render(&loaded.document.snapshot(), &CancelToken::default())
                .unwrap()
                .pixels(),
            &e,
            "native",
        );
        loaded.document.undo().unwrap();
        loaded.document.undo().unwrap();
        loaded.document.undo().unwrap();
        assert_eq!(loaded.document.snapshot().state_id, initial);
        loaded.document.redo().unwrap();
        loaded.document.redo().unwrap();
        loaded.document.redo().unwrap();
        assert_eq!(loaded.document.snapshot().state_id, current);
        loaded
            .document
            .restore_snapshot(loaded.document.revision(), named)
            .unwrap();
        compare(
            renderer(&sink, None, BackendPreference::Cpu)
                .render(&loaded.document.snapshot(), &CancelToken::default())
                .unwrap()
                .pixels(),
            &reference::operation(&f, &op, ID, [9, 3]),
            "named native snapshot",
        );
        let sink2 = MemoryBlobStore::memory(128 << 20).unwrap();
        let mut session =
            RecoverySession::open_private(&recovery.0, SaveOptions::default()).unwrap();
        let replay = session.replay(&sink2, &CancelToken::default()).unwrap();
        assert_eq!(replay.status, ReplayStatus::Complete);
        let recovered = replay.project.unwrap();
        assert_eq!(
            canonical_bytes(&recovered.document.capture_project().unwrap())
                .unwrap()
                .as_ref(),
            canonical
        );
        assert_eq!(source_bytes(&recovered.document.snapshot()), source);
        compare(
            renderer(&sink2, None, BackendPreference::Cpu)
                .render(&recovered.document.snapshot(), &CancelToken::default())
                .unwrap()
                .pixels(),
            &e,
            "recovered",
        );
        println!("T019 native {} archive_sha256={archive_hash}", op.tag());
    }
}

struct ForgingBackend {
    fault: usize,
    refused: AtomicUsize,
    held: Mutex<Vec<Arc<LinearTile>>>,
}
impl RenderBackend for ForgingBackend {
    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            generation: 19,
            hardware: false,
            kernels: kernels(3),
            max_tile_bytes: 1_048_576,
        }
    }
    fn execute(&self, p: &RenderPlan, c: &RenderContext) -> Result<RenderedTiles, RenderError> {
        let t = &p.tasks[0];
        if !matches!(t.stage, TileStage::Operation(Op::GaussianBlur { .. })) {
            return Ok(RenderedTiles {
                generation: 19,
                tiles: vec![c.publish(t, c.execute_cpu(t)?)?],
            });
        }
        if self.fault < 17 {
            let mut forged = t.clone();
            match self.fault {
                0 => forged.version = 1,
                1 => forged.scratch_bytes -= 1,
                2 => forged.gpu_peak_bytes -= 1,
                3 => forged.domain.extent.width -= 1,
                4 => {
                    forged.domain.to_document =
                        Homography::new([1., 0., 1., 0., 1., 0., 0., 0., 1.]).unwrap()
                }
                5 => forged.dependencies[0].domain.extent.height += 1,
                6 => forged.dependencies[0].bounds.width -= 1,
                7 => forged.dependencies[0].halo += 1,
                8 => forged.dependencies[0].channels = 1,
                9 => forged.dependencies[0].key = ContentHash([42; 32]),
                10 => {
                    forged.dependencies.pop();
                }
                11 => forged.output_channels = 1,
                12 => forged.output = ContentHash([42; 32]),
                13 => forged.output_bytes -= 4,
                14 => forged.strips[0].first_row += 1,
                15 => forged.stage = TileStage::Operation(Op::GaussianBlur { sigma_px: 1. }),
                16 => forged.peak_bytes += 1,
                _ => unreachable!(),
            }
            assert!(
                matches!(c.execute_cpu(&forged), Err(CoreError::InvalidParameter(_))),
                "forged task {}",
                self.fault
            );
            assert!(matches!(
                c.publish(&forged, c.execute_cpu(t)?),
                Err(CoreError::InvalidParameter(_))
            ));
            self.refused.fetch_add(1, SeqCst);
            return Err(CoreError::InvalidParameter("T019 refused task forgery").into());
        }
        let tile = c.execute_cpu(t)?;
        self.held.lock().unwrap().push(tile.clone());
        let mut output = c.publish(t, tile)?;
        let mut generation = 19;
        let mut tiles = vec![];
        match self.fault {
            17 => output.0 = ContentHash([42; 32]),
            18 => output.1.x += 1,
            19 => generation = 20,
            20 => tiles.push(output.clone()),
            21 => return Ok(RenderedTiles { generation, tiles }),
            22 => {
                let wrong = Arc::new(LinearTile::new(
                    1,
                    1,
                    vec![0.; 4],
                    &ResourceLimits::default(),
                )?);
                assert!(matches!(
                    c.publish(t, wrong),
                    Err(CoreError::InvalidParameter(_))
                ));
                return Err(CoreError::InvalidParameter("T019 wrong output bounds").into());
            }
            _ => unreachable!(),
        }
        tiles.push(output);
        Ok(RenderedTiles { generation, tiles })
    }
}

#[test]
fn task2_metadata_domain_dependency_and_output_forgery_refused_with_retained_charge() {
    for fault in 0..23 {
        let (d, store) = document(&fixture(3, 2), &[Op::GaussianBlur { sigma_px: 0.7 }]);
        let resources = store.resources();
        let baseline = resources.cpu.used();
        let backend = Arc::new(ForgingBackend {
            fault,
            refused: AtomicUsize::new(0),
            held: Mutex::new(vec![]),
        });
        let r = renderer(&store, Some(backend.clone()), BackendPreference::Gpu);
        assert!(
            r.submit(request(&d)).unwrap().wait().is_err(),
            "forgery {fault}"
        );
        drop(r);
        assert_eq!(resources.scratch.used(), 0);
        assert_eq!(resources.gpu.used(), 0);
        if fault < 17 {
            assert_eq!(backend.refused.load(SeqCst), 1);
            assert_eq!(resources.cpu.used(), baseline);
        } else {
            assert_eq!(backend.held.lock().unwrap().len(), 1);
            assert_eq!(resources.cpu.used(), baseline + 1_048_576);
        }
        backend.held.lock().unwrap().clear();
        assert_eq!(resources.cpu.used(), baseline);
        drop(d);
        drop(store);
        assert_eq!(resources.cpu.used(), 0);
    }
}

#[test]
fn spatial_cpu_scratch_gpu_admission_are_independent_and_apply_owners_live() {
    let f = fixture(2, 2);
    let op = Op::GaussianBlur { sigma_px: 1. };
    let resources = Resources::new(1 << 20, 1 << 20, 1 << 20, 1 << 20).unwrap();
    let limits = ResourceLimits::default().with_resources(resources.clone());
    let output = Arc::new(op.apply(&frame(&f), &limits).unwrap());
    let held = output.clone();
    drop(output);
    assert_eq!(resources.cpu.used(), 64);
    assert_eq!(resources.scratch.used(), 0);
    assert_eq!(resources.scratch.peak(), 7 * 2 * 4 * 8 + 7 * 8 + 4096);
    compare(
        held.pixels(),
        &reference::operation(&f, &op, ID, [2, 2]),
        "retained apply frame",
    );
    drop(held);
    assert_eq!(resources.cpu.used(), 0);

    // Configure independently constraining pools while using the same valid
    // source and task schedule. Auto has a CPU route when only GPU is scarce.
    for mode in 0..4 {
        let (d, store) = document(&f, std::slice::from_ref(&op));
        let resources = store.resources();
        let before = resources.cpu.used();
        let b = Arc::new(CpuBackend::new(3));
        let r = Renderer::new(
            RendererConfig {
                threads: 1,
                preference: if mode == 3 {
                    BackendPreference::Auto
                } else {
                    BackendPreference::Gpu
                },
                cpu_resident: if mode == 0 { 2 << 20 } else { 64 << 20 },
                scratch_bytes: if mode == 1 { 2_097_183 } else { 64 << 20 },
                gpu_bytes: if mode >= 2 { 1 << 20 } else { 64 << 20 },
                ..Default::default()
            },
            store.shared(),
            Some(b.clone()),
        )
        .unwrap();
        let out = r.submit(request(&d)).unwrap().wait();
        if mode == 3 {
            let out = out.unwrap();
            assert!(out.stats.cpu_fallback);
            compare_tiles(&out, &reference::operation(&f, &op, ID, [2, 2]));
        } else {
            assert!(matches!(
                out,
                Err(RenderError::Core(CoreError::ResourceLimit(_)))
            ));
        }
        assert_eq!(
            b.calls.load(SeqCst),
            0,
            "admission or fallback before external dispatch mode={mode}"
        );
        drop(r);
        assert_eq!(resources.cpu.used(), before);
        assert_eq!(resources.scratch.used(), 0);
        assert_eq!(resources.gpu.used(), 0);
    }
    // An operation ring, rather than source decode, determines scratch peak.
    let f = fixture(256, 1);
    let (d, store) = document(&f, &[Op::GaussianBlur { sigma_px: 128. }]);
    let plan = dependency_plan(request(&d)).unwrap();
    let scratch = plan
        .tasks
        .iter()
        .find(|t| t.kernel == KernelKind::Convolve)
        .unwrap()
        .scratch_bytes;
    assert_eq!(scratch, 769 * 256 * 4 * 8 + 769 * 8 + 4096);
    assert!(scratch > 2_097_184);
    drop(plan);
    let b = Arc::new(CpuBackend::new(3));
    let r = Renderer::new(
        RendererConfig {
            threads: 1,
            preference: BackendPreference::Gpu,
            scratch_bytes: scratch - 1,
            ..Default::default()
        },
        store.shared(),
        Some(b.clone()),
    )
    .unwrap();
    assert!(matches!(
        r.submit(request(&d)).unwrap().wait(),
        Err(RenderError::Core(CoreError::ResourceLimit(
            LimitKind::BufferBytes
        )))
    ));
    assert_eq!(b.calls.load(SeqCst), 0);
}

struct InnerCancelBackend {
    started: mpsc::Sender<CancelToken>,
    finished: Arc<AtomicUsize>,
}
impl RenderBackend for InnerCancelBackend {
    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            generation: 19,
            hardware: false,
            kernels: kernels(3),
            max_tile_bytes: 1_048_576,
        }
    }
    fn execute(&self, p: &RenderPlan, c: &RenderContext) -> Result<RenderedTiles, RenderError> {
        let t = &p.tasks[0];
        if t.kernel == KernelKind::Convolve {
            self.started.send(c.cancel.clone()).unwrap();
            let result = c.execute_cpu(t);
            self.finished.store(1, SeqCst);
            assert!(
                matches!(result, Err(CoreError::Cancelled)),
                "actual spatial CPU loop must observe cancellation"
            );
            return Err(CoreError::Cancelled.into());
        }
        Ok(RenderedTiles {
            generation: 19,
            tiles: vec![c.publish(t, c.execute_cpu(t)?)?],
        })
    }
}

#[test]
fn active_spatial_support_cancellation_returns_typed_error_and_releases_owners() {
    // Large support, modest 2048-pixel fixture, no scale/benchmark sweep.
    let (d, store) = document(
        &fixture(256, 8),
        &[Op::BilateralDenoise {
            spatial_px: 16.,
            range: 4.,
            strength: 1.,
        }],
    );
    let resources = store.resources();
    let baseline = resources.cpu.used();
    let (send, receive) = mpsc::channel();
    let finished = Arc::new(AtomicUsize::new(0));
    let r = renderer(
        &store,
        Some(Arc::new(InnerCancelBackend {
            started: send,
            finished: finished.clone(),
        })),
        BackendPreference::Gpu,
    );
    let job = r.submit(request(&d)).unwrap();
    let token = receive.recv_timeout(Duration::from_secs(5)).unwrap();
    // The signal names the real spatial dispatch. A short delay gives the
    // splittable support loop work; success is never inferred from timing.
    std::thread::sleep(Duration::from_millis(10));
    assert_eq!(
        finished.load(SeqCst),
        0,
        "fixture must still be active at cancellation"
    );
    let tick = Instant::now();
    token.cancel();
    assert!(matches!(
        job.wait(),
        Err(RenderError::Core(CoreError::Cancelled))
    ));
    println!(
        "T019 active bilateral cancellation elapsed_ms={:.3}",
        tick.elapsed().as_secs_f64() * 1000.
    );
    assert_eq!(finished.load(SeqCst), 1);
    assert!(
        tick.elapsed() < Duration::from_secs(2),
        "bounded inner-loop cancellation"
    );
    drop(r);
    assert_eq!(resources.cpu.used(), baseline);
    assert_eq!(resources.scratch.used(), 0);
    assert_eq!(resources.gpu.used(), 0);
    assert_eq!(d.snapshot().state.canvas().width, 256);
}

#[test]
fn vertical_and_two_dimensional_seams_multiple_odd_area_mips() {
    let ops = [
        Op::Exposure { ev: -1. },
        Op::GaussianBlur { sigma_px: 0.6 },
        Op::GaussianBlur { sigma_px: 0.8 },
    ];
    for (w, h) in [(3, 255), (3, 256), (3, 257), (3, 513), (257, 257)] {
        let f = fixture(w, h);
        let (d, store) = document(&f, &ops);
        let r = renderer(&store, None, BackendPreference::Cpu);
        let full = r.submit(request(&d)).unwrap().wait().unwrap();
        let e = reference::stack(&f, &ops, ID, [w, h]);
        compare_tiles(&full, &e);
        for y in [254, 255, 256, 512].into_iter().filter(|y| *y < h) {
            let mut q = request(&d);
            q.roi.y = y as i64;
            q.roi.height = 1;
            let roi = r.submit(q).unwrap().wait().unwrap();
            compare_tiles(&roi, &e);
            for (c, t) in &roi.pixels.tiles {
                bits(
                    &tile_pixels(t),
                    &tile_pixels(&full.pixels.tiles.iter().find(|(cc, _)| cc == c).unwrap().1),
                );
            }
        }
        let mut expected = e;
        for level in 0..3 {
            expected = reference::next_mip(&expected, [w, h], level);
            let mut q = request(&d);
            q.mip = level as u8 + 1;
            compare_tiles(&r.submit(q).unwrap().wait().unwrap(), &expected);
        }
    }
}

#[test]
fn normalized_weighted_alpha_cutoff_is_not_a_center_alpha_test() {
    let f = Image {
        w: 1,
        h: 1,
        p: vec![[1048576., -262144., 2., 4e-9]],
    };
    for spatial in [0.1f32, 1.] {
        let r = (3. * spatial).ceil() as i32;
        let sum: f64 = (-r..=r)
            .map(|i| (-(i * i) as f64 / (2. * (spatial as f64).powi(2))).exp())
            .sum();
        let weighted_alpha = sum * sum * f.p[0][3] as f64;
        assert_eq!(weighted_alpha > 1e-8, spatial == 1.);
        let op = Op::BilateralDenoise {
            spatial_px: spatial,
            range: 4.,
            strength: 1.,
        };
        let direct = op.apply(&frame(&f), &ResourceLimits::default()).unwrap();
        let (d, store) = document(&f, std::slice::from_ref(&op));
        let actual = renderer(&store, None, BackendPreference::Cpu)
            .render(&d.snapshot(), &CancelToken::default())
            .unwrap();
        for p in [direct.pixels(), actual.pixels()] {
            assert_eq!(p[3].to_bits(), f.p[0][3].to_bits());
            for k in 0..3 {
                let e = if weighted_alpha > 1e-8 {
                    f.p[0][k] as f64
                } else {
                    0.
                };
                close(p[k] as f64, e, "analytical weighted cutoff straight");
                close(
                    p[k] as f64 * p[3] as f64,
                    e * f.p[0][3] as f64,
                    "HDR tiny-alpha premult",
                );
            }
        }
    }
    let mut impulse = Image {
        w: 13,
        h: 13,
        p: vec![[65536., -1., 2., 0.]; 169],
    };
    impulse.p[84] = [2., -1., 4., 1.];
    let op = Op::GaussianBlur { sigma_px: 1. };
    let output = op
        .apply(&frame(&impulse), &ResourceLimits::default())
        .unwrap();
    let energy: f64 = output.pixels().chunks_exact(4).map(|p| p[3] as f64).sum();
    assert!((energy - 1.).abs() <= 1e-4);
    let premult: f64 = output
        .pixels()
        .chunks_exact(4)
        .map(|p| p[0] as f64 * p[3] as f64)
        .sum();
    assert!((premult - 2.).abs() <= 1e-4);
    compare(
        output.pixels(),
        &reference::operation(&impulse, &op, ID, [13, 13]),
        "alpha impulse",
    );
}

#[test]
fn projective_dependency_footprints_cover_actual_global_taps_and_resample_domains() {
    let f = fixture(2049, 3);
    let m = [0.003, 0.0003, 0.1, 0., 1., 0., 0.0002, 0., 1.];
    let (d, _) = document_with(&f, [6, 3], m, &[], 256 << 20);
    let p = dependency_plan(request(&d)).unwrap();
    for t in p
        .tasks
        .iter()
        .filter(|t| matches!(t.stage, TileStage::Transform { .. }))
    {
        assert_eq!(t.domain.extent.width, 6);
        assert_eq!(t.domain.to_document.matrix(), &ID);
        let needed = reference::required_tiles(
            [f.w, f.h],
            m,
            Sampling::Lanczos3,
            [
                t.bounds.x as usize,
                t.bounds.y as usize,
                t.bounds.width as usize,
                t.bounds.height as usize,
            ],
        );
        let actual: BTreeSet<_> = t
            .dependencies
            .iter()
            .map(|d| (d.coord.x, d.coord.y))
            .collect();
        assert!(
            needed.is_subset(&actual),
            "{needed:?} not covered by {actual:?}"
        );
        assert!(needed.len() >= 4);
        for d in &t.dependencies {
            assert_eq!(d.domain.extent.width, 2049);
            assert_eq!(d.domain.extent.height, 3);
            assert_eq!(d.domain.to_document.matrix(), &m);
            assert_eq!(d.halo, 0, "reconstruction bounds replace scalar halo");
        }
    }
    let f = fixture(9, 2);
    let (mut d, _) = document_with(&f, [2, 2], ID, &[], 256 << 20);
    let op = Op::Resample {
        transform: Homography::new([1., 0., 0., 0., 1., 0., -0.2, 0., 1.]).unwrap(),
        sampling: Sampling::Bilinear,
    };
    // Operation construction has no source domain; publication supplies it.
    let operation = Operation::new(op.clone()).unwrap();
    let before = d.snapshot();
    assert!(matches!(
        d.apply(
            d.revision(),
            EditCommand::SetOperation {
                layer: before.state.roots()[0],
                at: 0,
                operation
            }
        ),
        Err(CoreError::InvalidParameter("projective pole"))
    ));
    assert_eq!(d.snapshot().state_id, before.state_id);
    let small = fixture(3, 2);
    render_compare(&small, std::slice::from_ref(&op), ID, [12, 4]);
    for sampling in [Sampling::Nearest, Sampling::Bilinear, Sampling::Lanczos3] {
        let op = Op::Resample {
            transform: Homography::new([0.004, 0., 0., 0., 1., 0., 0., 0., 1.]).unwrap(),
            sampling,
        };
        let (d, _) = document_with(&fixture(1025, 1), [3, 1], ID, &[op], 256 << 20);
        let p = dependency_plan(request(&d)).unwrap();
        let t = p
            .tasks
            .iter()
            .find(|t| matches!(t.stage, TileStage::Operation(Op::Resample { .. })))
            .unwrap();
        let needed = reference::required_tiles(
            [1025, 1],
            [0.004, 0., 0., 0., 1., 0., 0., 0., 1.],
            sampling,
            [
                t.bounds.x as usize,
                t.bounds.y as usize,
                t.bounds.width as usize,
                t.bounds.height as usize,
            ],
        );
        assert!(needed.is_subset(
            &t.dependencies
                .iter()
                .map(|d| (d.coord.x, d.coord.y))
                .collect()
        ));
        assert!(t.dependencies.iter().all(|d| d.halo == 0));
        assert_eq!(t.domain.extent.width, 1025);
    }
}
