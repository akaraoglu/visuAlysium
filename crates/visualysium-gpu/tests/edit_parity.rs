//! CPU-vs-GPU parity and RTX 5090 latency verification for `VulkanEditEngine`.
use std::{sync::Arc, time::Instant};
use visualysium_core::{
    ops::{Curve, LevelChannel, LutDomain, OperationKind, Sampling},
    BackendPreference, BlendMode, BlobStore, CancelToken, CanvasSpec, ColourPipeline, Document,
    DocumentState, EditCommand, Homography, Layer, LayerId, LayerKind, LinearTile, MemoryBlobStore,
    Operation, Quality, RectI, RenderPurpose, RenderRequest, Renderer, RendererConfig,
    ResourceLimits, SourceRecord, SourceStore, TileCoord, TileEntry,
};
use visualysium_gpu::VulkanEditEngine;

fn make_source_record(
    store: &Arc<MemoryBlobStore>,
    width: u32,
    height: u32,
    seed: f32,
) -> SourceRecord {
    let limits = ResourceLimits::default();
    let tx_count = width.div_ceil(256);
    let ty_count = height.div_ceil(256);
    let mut entries = Vec::with_capacity((tx_count * ty_count) as usize);
    for ty in 0..ty_count {
        for tx in 0..tx_count {
            let tw = (width - tx * 256).min(256);
            let th = (height - ty * 256).min(256);
            let mut pixels = vec![0.0f32; tw as usize * th as usize * 4];
            for y in 0..th {
                for x in 0..tw {
                    let gx = tx * 256 + x;
                    let gy = ty * 256 + y;
                    let i = (y * tw + x) as usize * 4;
                    let fx = gx as f32 / width.max(1) as f32;
                    let fy = gy as f32 / height.max(1) as f32;
                    let wave =
                        ((gx as f32 * 0.13 + seed).sin() * (gy as f32 * 0.17 + seed).cos()) * 0.15;
                    pixels[i] = (0.08 + 0.82 * fx + wave).clamp(0.0, 1.2);
                    pixels[i + 1] = (0.06 + 0.78 * fy - wave * 0.5).clamp(0.0, 1.2);
                    pixels[i + 2] =
                        (0.12 + 0.72 * (1.0 - 0.5 * (fx + fy)) + wave * 0.3).clamp(0.0, 1.2);
                    pixels[i + 3] = if gx < 16 && gy < 16 { 0.5 } else { 1.0 };
                }
            }
            let tile = LinearTile::new(tw, th, pixels, &limits).expect("tile");
            let bytes = tile.encode();
            let hash = store
                .put(
                    visualysium_core::BlobKind::LinearPixels,
                    &mut &bytes[..],
                    bytes.len() as u64,
                    &CancelToken::default(),
                )
                .expect("put");
            entries.push(TileEntry {
                coord: TileCoord {
                    x: tx,
                    y: ty,
                    mip: 0,
                },
                hash,
                width: tw as u16,
                height: th as u16,
                channels: 4,
                byte_length: bytes.len() as u32,
            });
        }
    }
    SourceRecord::new(None, width, height, 4, entries, "parity-test".into()).expect("source")
}

fn make_doc(
    store: Arc<MemoryBlobStore>,
    width: u32,
    height: u32,
    ops: Vec<OperationKind>,
    extra_layer: Option<(BlendMode, f32)>,
) -> (Document, LayerId) {
    let base_src = make_source_record(&store, width, height, 0.0);
    let mut records = vec![base_src.clone()];
    let mut base = Layer::raster("Background".into(), base_src.id());
    if let LayerKind::Raster { ops: layer_ops, .. } = &mut base.kind {
        for kind in ops {
            layer_ops.push(Operation::new(kind).expect("op"));
        }
    }
    let root_id = base.id;
    let mut order = vec![base.id];
    let mut layers = vec![base];

    if let Some((blend, opacity)) = extra_layer {
        let top_src = make_source_record(&store, width, height, 1.7);
        records.push(top_src.clone());
        let mut top = Layer::raster("Top".into(), top_src.id());
        top.blend = blend;
        top.opacity = opacity;
        order.push(top.id);
        layers.push(top);
    }

    let sources = Arc::new(SourceStore::new(records, store).expect("sources"));
    let state = DocumentState::new(
        CanvasSpec::new(width, height).expect("canvas"),
        order,
        layers,
        None,
        Default::default(),
        Default::default(),
        &sources,
    )
    .expect("state");
    let doc = Document::new(state, sources, Default::default()).expect("doc");
    (doc, root_id)
}

#[allow(clippy::too_many_arguments)]
fn render_cpu_and_gpu(
    store: Arc<MemoryBlobStore>,
    doc: &Document,
    engine: Arc<VulkanEditEngine>,
    roi: RectI,
    mip: u8,
    max_channel_diff: f32,
    max_display_diff: i16,
    label: &str,
) {
    let limits = ResourceLimits::default();
    let cpu_renderer = Renderer::new(
        RendererConfig {
            threads: 1,
            export_jobs: 1,
            decode_jobs: 1,
            cpu_resident: 256 * 1024 * 1024,
            preference: BackendPreference::Cpu,
            limits: limits.clone(),
            ..Default::default()
        },
        store.clone(),
        None,
    )
    .expect("cpu renderer");
    let gpu_renderer = Renderer::new(
        RendererConfig {
            threads: 1,
            export_jobs: 1,
            decode_jobs: 1,
            cpu_resident: 256 * 1024 * 1024,
            preference: BackendPreference::Gpu,
            limits,
            ..Default::default()
        },
        store,
        Some(engine),
    )
    .expect("gpu renderer");

    let snap = doc.snapshot();
    let req = |cancel: CancelToken| RenderRequest {
        snapshot: snap.clone(),
        preview: None,
        view_epoch: 1,
        roi,
        mip,
        purpose: RenderPurpose::Interactive,
        quality: Quality::Full,
        colour: ColourPipeline::working(),
        cancel,
    };

    let cpu = cpu_renderer
        .submit(req(CancelToken::default()))
        .expect("cpu submit")
        .wait()
        .expect("cpu wait");
    let gpu = gpu_renderer
        .submit(req(CancelToken::default()))
        .expect("gpu submit")
        .wait()
        .expect("gpu wait");

    assert!(!gpu.stats.cpu_fallback, "{label}: expected GPU execution");
    assert_eq!(
        cpu.pixels.tiles.len(),
        gpu.pixels.tiles.len(),
        "{label}: tile count"
    );

    let mut worst_f32: f32 = 0.0;
    let mut worst_info = (0u32, 0u32, [0.0f32; 4], [0.0f32; 4]);
    for ((cc, ct), (gc, gt)) in cpu.pixels.tiles.iter().zip(&gpu.pixels.tiles) {
        assert_eq!(cc, gc, "{label}: coord mismatch");
        assert_eq!((ct.width(), ct.height()), (gt.width(), gt.height()));
        for y in 0..ct.height() {
            for x in 0..ct.width() {
                let cp = ct.sample(x, y);
                let gp = gt.sample(x, y);
                // Compare alpha directly and premultiplied RGB (for straight RGB when alpha ~ 0,
                // tiny f32 vs f64 Lanczos ringing gets divided by alpha ~ 1e-4 before premultiply).
                let da = (cp[3] - gp[3]).abs();
                if da > worst_f32 {
                    worst_f32 = da;
                    worst_info = (
                        cc.x * 256 + x,
                        cc.y * 256 + y,
                        [cp[0], cp[1], cp[2], cp[3]],
                        [gp[0], gp[1], gp[2], gp[3]],
                    );
                }
                for ch in 0..3 {
                    let d = (cp[ch] * cp[3] - gp[ch] * gp[3]).abs();
                    if d > worst_f32 {
                        worst_f32 = d;
                        worst_info = (
                            cc.x * 256 + x,
                            cc.y * 256 + y,
                            [cp[0], cp[1], cp[2], cp[3]],
                            [gp[0], gp[1], gp[2], gp[3]],
                        );
                    }
                }
            }
        }
    }
    assert!(
        worst_f32 <= max_channel_diff,
        "{label}: worst premul/alpha f32 diff {worst_f32} > tolerance {max_channel_diff} at ({},{}) cpu={:?} gpu={:?}",
        worst_info.0, worst_info.1, worst_info.2, worst_info.3
    );

    let gpu_disp = gpu_renderer
        .render_display(req(CancelToken::default()))
        .expect("gpu render_display")
        .expect("gpu display returned Some");
    let d = 1u32 << mip;
    let w = roi.width.div_ceil(d);
    let h = roi.height.div_ceil(d);
    assert_eq!((gpu_disp.width, gpu_disp.height), (w, h));
    assert_eq!(gpu_disp.bytes.len(), (w * h * 4) as usize);

    let origin = [roi.x as u32 / d, roi.y as u32 / d];
    let mut cpu_bytes = vec![0u8; (w * h * 4) as usize];
    for (coord, tile) in &cpu.pixels.tiles {
        let tx = coord.x * 256;
        let ty = coord.y * 256;
        for y in ty.max(origin[1])..(ty + tile.height()).min(origin[1] + h) {
            for x in tx.max(origin[0])..(tx + tile.width()).min(origin[0] + w) {
                let p = tile.sample(x - tx, y - ty);
                let srgb = visualysium_core::display_srgb8(
                    visualysium_core::from_working(
                        [p[0], p[1], p[2]],
                        visualysium_core::RgbSpace::LinearRec709,
                    ),
                    p[3],
                );
                let dst = ((y - origin[1]) * w + (x - origin[0])) as usize * 4;
                cpu_bytes[dst..dst + 4].copy_from_slice(&srgb);
            }
        }
    }
    let mut worst_u8: i16 = 0;
    for (&c, &g) in cpu_bytes.iter().zip(&gpu_disp.bytes) {
        let diff = (i16::from(c) - i16::from(g)).abs();
        if diff > worst_u8 {
            worst_u8 = diff;
        }
    }
    assert!(
        worst_u8 <= max_display_diff,
        "{label}: worst RGBA8 diff {worst_u8} > {max_display_diff}"
    );
    eprintln!("  PASS {label:<22} worst_f32={worst_f32:.2e}  worst_u8={worst_u8}");
}

#[test]
#[ignore = "requires hardware Vulkan GPU"]
fn gpu_pointwise_and_spatial_ops_match_cpu_reference() {
    let engine = Arc::new(VulkanEditEngine::try_new(true).expect("hardware Vulkan GPU"));
    eprintln!("Testing VulkanEditEngine on: {}", engine.adapter_name());

    let roi = RectI {
        x: 0,
        y: 0,
        width: 320,
        height: 300,
    };

    let mut custom_curves = std::array::from_fn(|_| std::array::from_fn(|_| Curve::default()));
    custom_curves[0][0] = Curve {
        nodes: vec![[0.0, 0.02], [0.25, 0.18], [0.65, 0.78], [1.0, 0.98]],
    };
    custom_curves[0][1] = Curve {
        nodes: vec![[0.0, 0.0], [0.5, 0.56], [1.0, 1.0]],
    };
    custom_curves[1][0] = Curve {
        nodes: vec![[0.0, 0.05], [0.5, 0.55], [1.0, 1.0]],
    };

    let mut lut_entries = Vec::with_capacity(8);
    for b in 0..2 {
        for g in 0..2 {
            for r in 0..2 {
                lut_entries.push([
                    (r as f32 * 0.9 + 0.05).min(1.0),
                    (g as f32 * 0.95 + 0.02).min(1.0),
                    (b as f32 * 0.85 + 0.08).min(1.0),
                ]);
            }
        }
    }

    let pointwise_cases: Vec<(&str, OperationKind)> = vec![
        ("Exposure", OperationKind::Exposure { ev: 0.75 }),
        (
            "BlackWhite",
            OperationKind::BlackWhite {
                black: 0.04,
                white: 0.94,
            },
        ),
        (
            "ShadowHighlight",
            OperationKind::ShadowHighlight {
                shadow_ev: 0.8,
                highlight_ev: -0.6,
            },
        ),
        (
            "TemperatureTint",
            OperationKind::TemperatureTint {
                kelvin: 5200.0,
                tint: 0.02,
                baseline_kelvin: 6504.0,
                baseline_tint: 0.0,
            },
        ),
        (
            "RgbGain",
            OperationKind::RgbGain {
                gains: [1.1, 0.95, 1.05],
            },
        ),
        ("Brightness", OperationKind::Brightness { amount: 0.08 }),
        ("Contrast", OperationKind::Contrast { gain: 1.28 }),
        ("Gamma", OperationKind::Gamma { gamma: 1.25 }),
        (
            "HueSaturation",
            OperationKind::HueSaturation {
                degrees: 24.0,
                saturation: 1.3,
            },
        ),
        ("Vibrance", OperationKind::Vibrance { amount: 0.45 }),
        (
            "Levels",
            OperationKind::Levels {
                channels: [
                    LevelChannel {
                        input_black: 0.05,
                        input_white: 0.92,
                        gamma: 1.15,
                        output_black: 0.02,
                        output_white: 0.98,
                    },
                    LevelChannel::default(),
                    LevelChannel::default(),
                    LevelChannel::default(),
                ],
            },
        ),
        (
            "Curves",
            OperationKind::Curves {
                scopes: Box::new(custom_curves),
            },
        ),
        (
            "CubeLutLinear",
            OperationKind::CubeLut {
                edge: 2,
                shaper: None,
                entries: lut_entries.clone(),
                min: [0.0; 3],
                max: [1.0; 3],
                domain: LutDomain::LinearWorking,
            },
        ),
        (
            "CubeLutDisplay",
            OperationKind::CubeLut {
                edge: 2,
                shaper: Some(vec![[0.0; 3], [0.5; 3], [1.0; 3]]),
                entries: lut_entries,
                min: [0.0; 3],
                max: [1.0; 3],
                domain: LutDomain::ExtendedDisplay,
            },
        ),
        (
            "Vignette",
            OperationKind::Vignette {
                center: [0.5, 0.5],
                radii: [0.65, 0.65],
                softness: 0.45,
                ev: -1.1,
            },
        ),
    ];

    for (name, op) in pointwise_cases {
        let store = Arc::new(MemoryBlobStore::default());
        let (doc, _) = make_doc(store.clone(), 320, 300, vec![op], None);
        render_cpu_and_gpu(store, &doc, engine.clone(), roi, 0, 2e-4, 1, name);
    }

    let spatial_cases: Vec<(&str, OperationKind, f32)> = vec![
        (
            "GaussianBlur",
            OperationKind::GaussianBlur { sigma_px: 2.5 },
            3e-4,
        ),
        (
            "Unsharp",
            OperationKind::Unsharp {
                sigma_px: 1.8,
                amount: 1.1,
                threshold: 0.01,
            },
            5e-4,
        ),
        (
            "BilateralDenoise",
            OperationKind::BilateralDenoise {
                spatial_px: 2.0,
                range: 0.15,
                strength: 0.8,
            },
            3e-4,
        ),
        (
            "ResampleBilinear",
            OperationKind::Resample {
                transform: Homography::new([
                    0.996, -0.087, 15.0, 0.087, 0.996, -8.0, 0.0, 0.0, 1.0,
                ])
                .expect("rot"),
                sampling: Sampling::Bilinear,
            },
            3e-4,
        ),
        (
            "ResampleLanczos3",
            OperationKind::Resample {
                transform: Homography::new([
                    0.98, 0.05, 8.0, -0.04, 0.97, 6.0, 0.00015, -0.0001, 1.0,
                ])
                .expect("persp"),
                sampling: Sampling::Lanczos3,
            },
            5e-4,
        ),
    ];
    for (name, op, tol) in spatial_cases {
        let store = Arc::new(MemoryBlobStore::default());
        let (doc, _) = make_doc(store.clone(), 320, 300, vec![op], None);
        render_cpu_and_gpu(store, &doc, engine.clone(), roi, 0, tol, 1, name);
    }

    for (name, mode) in [
        ("CompositeNormal", BlendMode::Normal),
        ("CompositeOverlay", BlendMode::Overlay),
        ("CompositeLuminosity", BlendMode::Luminosity),
    ] {
        let store = Arc::new(MemoryBlobStore::default());
        let (doc, _) = make_doc(
            store.clone(),
            600,
            400,
            vec![OperationKind::Exposure { ev: 0.3 }],
            Some((mode, 0.65)),
        );
        let full_roi = RectI {
            x: 0,
            y: 0,
            width: 600,
            height: 400,
        };
        render_cpu_and_gpu(store, &doc, engine.clone(), full_roi, 1, 5e-4, 1, name);
    }
}

#[test]
#[ignore = "requires hardware Vulkan GPU"]
fn benchmark_24mp_and_50mp_edit_latency_cpu_vs_gpu() {
    let engine = Arc::new(VulkanEditEngine::try_new(true).expect("hardware Vulkan GPU"));
    eprintln!(
        "=== RTX 5090 Edit Benchmark ({}) ===",
        engine.adapter_name()
    );

    for (label, width, height, mip) in [
        (
            "24 MP (6000x4000) viewport mip=2 (1500x1000)",
            6000u32,
            4000u32,
            2u8,
        ),
        (
            "50 MP (8640x5760) viewport mip=2 (2160x1440)",
            8640u32,
            5760u32,
            2u8,
        ),
        (
            "24 MP (6000x4000) 100% zoom crop (1920x1080) mip=0",
            6000u32,
            4000u32,
            0u8,
        ),
    ] {
        let store = Arc::new(MemoryBlobStore::default());
        let mut curves = std::array::from_fn(|_| std::array::from_fn(|_| Curve::default()));
        curves[0][0] = Curve {
            nodes: vec![[0.0, 0.0], [0.3, 0.24], [0.7, 0.78], [1.0, 1.0]],
        };
        let (mut doc, root) = make_doc(
            store.clone(),
            width,
            height,
            vec![
                OperationKind::Exposure { ev: 0.45 },
                OperationKind::ShadowHighlight {
                    shadow_ev: 0.6,
                    highlight_ev: -0.5,
                },
                OperationKind::TemperatureTint {
                    kelvin: 5800.0,
                    tint: 0.01,
                    baseline_kelvin: 6504.0,
                    baseline_tint: 0.0,
                },
                OperationKind::Vibrance { amount: 0.35 },
                OperationKind::Curves {
                    scopes: Box::new(curves),
                },
                OperationKind::Unsharp {
                    sigma_px: 1.5,
                    amount: 0.8,
                    threshold: 0.01,
                },
                OperationKind::Vignette {
                    center: [0.5, 0.5],
                    radii: [0.75, 0.75],
                    softness: 0.5,
                    ev: -0.6,
                },
            ],
            None,
        );
        let roi = if mip == 0 {
            RectI {
                x: 1024,
                y: 768,
                width: 1920,
                height: 1080,
            }
        } else {
            RectI {
                x: 0,
                y: 0,
                width,
                height,
            }
        };

        let limits = ResourceLimits::default();
        let cpu = Renderer::new(
            RendererConfig {
                threads: 4,
                export_jobs: 1,
                decode_jobs: 1,
                cpu_resident: 512 * 1024 * 1024,
                preference: BackendPreference::Cpu,
                limits: limits.clone(),
                ..Default::default()
            },
            store.clone(),
            None,
        )
        .expect("cpu");
        let gpu = Renderer::new(
            RendererConfig {
                threads: 4,
                export_jobs: 1,
                decode_jobs: 1,
                cpu_resident: 512 * 1024 * 1024,
                preference: BackendPreference::Auto,
                limits,
                ..Default::default()
            },
            store.clone(),
            Some(engine.clone()),
        )
        .expect("gpu");

        let mk_req = |snap| RenderRequest {
            snapshot: snap,
            preview: None,
            view_epoch: 1,
            roi,
            mip,
            purpose: RenderPurpose::Interactive,
            quality: Quality::Full,
            colour: ColourPipeline::working(),
            cancel: CancelToken::default(),
        };

        let snap0 = doc.snapshot();
        let t_gpu_cold = Instant::now();
        let _ = gpu
            .render_display(mk_req(snap0.clone()))
            .expect("gpu cold")
            .expect("some");
        let gpu_cold_ms = t_gpu_cold.elapsed().as_secs_f64() * 1000.0;

        let t_cpu_cold = Instant::now();
        let _ = cpu
            .submit(mk_req(snap0))
            .expect("cpu")
            .wait()
            .expect("cpu wait");
        let cpu_cold_ms = t_cpu_cold.elapsed().as_secs_f64() * 1000.0;

        let rev = doc.snapshot().revision;
        doc.apply(
            rev,
            EditCommand::SetOperation {
                layer: root,
                at: 0,
                operation: Operation::new(OperationKind::Exposure { ev: 0.62 }).expect("exp"),
            },
        )
        .expect("update exposure");
        let snap1 = doc.snapshot();

        let t_gpu_drag = Instant::now();
        let _ = gpu
            .render_display(mk_req(snap1.clone()))
            .expect("gpu drag")
            .expect("some");
        let gpu_drag_ms = t_gpu_drag.elapsed().as_secs_f64() * 1000.0;

        let t_cpu_drag = Instant::now();
        let _ = cpu
            .submit(mk_req(snap1))
            .expect("cpu drag")
            .wait()
            .expect("cpu drag wait");
        let cpu_drag_ms = t_cpu_drag.elapsed().as_secs_f64() * 1000.0;

        eprintln!(
            "{label}:\n  cold: CPU={cpu_cold_ms:.1} ms  GPU={gpu_cold_ms:.1} ms ({:.1}x)\n  drag: CPU={cpu_drag_ms:.1} ms  GPU={gpu_drag_ms:.1} ms ({:.1}x)",
            cpu_cold_ms / gpu_cold_ms.max(0.01),
            cpu_drag_ms / gpu_drag_ms.max(0.01),
        );
        assert!(
            gpu_drag_ms < cpu_drag_ms,
            "{label}: GPU drag should beat CPU drag"
        );
    }
}
