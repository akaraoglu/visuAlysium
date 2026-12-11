//! Dedicated P0c diagnostic consumer; not a RenderBackend or a second renderer.
use crate::{
    adapter::VulkanDevice,
    readback::{mapped_bytes, RgbaLayout},
};
use visualysium_core::{ops::OperationKind, LinearFrame, ResourceLimits};
use wgpu::util::DeviceExt;

pub struct ProbeOutput {
    _reservation: visualysium_core::limits::Reservation,
    pub report: String,
    pub width: u32,
    pub height: u32,
    pub rgba8: Vec<u8>,
}
pub async fn compute_probe(require_hardware: bool) -> Result<String, String> {
    Ok(compute_probe_frame(require_hardware).await?.report)
}
pub async fn compute_probe_frame(require_hardware: bool) -> Result<ProbeOutput, String> {
    let gpu = VulkanDevice::request(require_hardware).await?;
    let mut executor = ProbeExecutor(gpu);
    let mut report = format!(
        "adapter={:?}\nhardware={}\nadapter_limits={:?}\ndevice_limits={:?}\nstaging_slots=1\n",
        executor.0.info,
        executor.0.hardware,
        executor.0.limits,
        executor.0.device.limits()
    );
    let mut rgba8 = Vec::new();
    for width in [1, 63, 64, 65, 257] {
        let (row, bytes) = executor.run(width, 7)?;
        report.push_str(&row);
        rgba8 = bytes;
    }
    Ok(ProbeOutput {
        _reservation: visualysium_core::limits::Resources::default()
            .ui
            .reserve(rgba8.len())
            .map_err(|e| e.to_string())?,
        report,
        width: 257,
        height: 7,
        rgba8,
    })
}
struct ProbeExecutor(VulkanDevice);
impl ProbeExecutor {
    fn run(&mut self, width: u32, height: u32) -> Result<(String, Vec<u8>), String> {
        let started = std::time::Instant::now();
        let limits = ResourceLimits::new(4096, 65536, 65536).map_err(|e| e.to_string())?;
        let count = width * height;
        let resources = visualysium_core::limits::Resources::default();
        let gpu_peak = (count as usize)
            .checked_mul(48)
            .and_then(|n| {
                n.checked_add((width as usize * 4).div_ceil(256) * 256 * height as usize * 3)
            })
            .ok_or("GPU reservation overflow")?;
        let _gpu = resources.gpu.reserve(gpu_peak).map_err(|e| e.to_string())?;
        let _scratch = resources
            .scratch
            .reserve(count as usize * 16 * 10)
            .map_err(|e| e.to_string())?;
        let mut samples = Vec::with_capacity(count as usize * 4);
        for i in 0..count {
            let x = i as f32 / (count.max(2) - 1) as f32;
            samples.extend_from_slice(&[
                -4.0 + x * 20.0,
                x,
                16.0 - x * 20.0,
                [0.0, 1e-9, 0.01, 0.5, 1.0][i as usize % 5],
            ]);
        }
        let tile = LinearFrame::new(width, height, samples, &limits).map_err(|e| e.to_string())?;
        let reference = OperationKind::Exposure { ev: 1.0 }
            .apply(&tile, &limits)
            .map_err(|e| e.to_string())?;
        let input: Vec<u8> = tile.pixels().iter().flat_map(|v| v.to_le_bytes()).collect();
        let device = &self.0.device;
        let source = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("signed ramp"),
            contents: &input,
            usage: wgpu::BufferUsages::STORAGE,
        });
        let output = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("f32 exposure"),
            size: input.len() as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let staging = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("single pinned readback"),
            size: input.len() as u64,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("exposure"),
            source: wgpu::ShaderSource::Wgsl(include_str!("../shaders/colour.wgsl").into()),
        });
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("P0c"),
            layout: None,
            module: &shader,
            entry_point: Some("exposure"),
            compilation_options: Default::default(),
            cache: None,
        });
        let bindings = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: source.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: output.as_entire_binding(),
                },
            ],
        });
        let mut encoder = device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_compute_pass(&Default::default());
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, &bindings, &[]);
            pass.dispatch_workgroups(count.div_ceil(64), 1, 1);
        }
        encoder.copy_buffer_to_buffer(&output, 0, &staging, 0, input.len() as u64);
        self.0.queue.submit([encoder.finish()]);
        let bytes = mapped_bytes(device, &staging)?;
        let actual: Vec<f32> = bytes
            .chunks_exact(4)
            .map(|b| f32::from_le_bytes(b.try_into().unwrap()))
            .collect();
        let mut max_abs = 0.0f32;
        let mut max_rel = 0.0f32;
        let mut max_premult_abs = 0.0f32;
        for (p, r) in actual
            .chunks_exact(4)
            .zip(reference.pixels().chunks_exact(4))
        {
            if p[3].to_bits() != r[3].to_bits() {
                return Err("alpha changed in exposure".into());
            }
            for c in 0..3 {
                let error = (p[c] - r[c]).abs();
                max_abs = max_abs.max(error);
                max_rel = max_rel.max(error / r[c].abs().max(1e-8));
                let premult_error = (p[c] * p[3] - r[c] * r[3]).abs();
                max_premult_abs = max_premult_abs.max(premult_error);
                if !p[c].is_finite()
                    || error > 2e-6 + 2e-5 * r[c].abs()
                    || premult_error > 2e-6 + 2e-5 * (r[c] * r[3]).abs()
                {
                    return Err(format!("f32 mismatch: {} vs {}", p[c], r[c]));
                }
            }
        }
        // The exact core display conversion is intentionally CPU-side until C2.
        let mut rgba = Vec::with_capacity(count as usize * 4);
        for p in actual.chunks_exact(4) {
            let rgb = visualysium_core::from_working(
                [p[0], p[1], p[2]],
                visualysium_core::RgbSpace::Srgb,
            );
            rgba.extend(rgb.map(|v| (v.clamp(0.0, 1.0) * p[3] * 255.0).round_ties_even() as u8));
            rgba.push((p[3] * 255.0).round_ties_even() as u8);
        }
        let layout = RgbaLayout::new(width, height, 65536)?;
        let extent = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("encoded premultiplied SDR"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        self.0.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &rgba,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(width * 4),
                rows_per_image: Some(height),
            },
            extent,
        );
        // Release the completed float slot before acquiring the byte slot; no recycling while mapped.
        drop(staging);
        let staging = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("zero initialized padded byte slot"),
            size: layout.size,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&Default::default());
        encoder.clear_buffer(&staging, 0, None);
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &staging,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(layout.stride),
                    rows_per_image: Some(height),
                },
            },
            extent,
        );
        self.0.queue.submit([encoder.finish()]);
        let packed = layout.strip(&mapped_bytes(device, &staging)?)?;
        if packed != rgba {
            return Err("RGBA8 transfer changed samples".into());
        }
        Ok((format!("extent={width}x{height} stride={} transfer_bytes={} f32_readback_bytes={} rgba8_upload_bytes={} f32_content_hash={:?} rgba8_content_hash={:?} max_abs={max_abs:e} max_rel={max_rel:e} max_premult_abs={max_premult_abs:e} alpha=bit_exact elapsed_us={}\n",layout.stride,layout.size,bytes.len(),rgba.len(),visualysium_core::ContentHash::digest(b"P0c-f32", &bytes),visualysium_core::ContentHash::digest(b"P0c-rgba8", &packed),started.elapsed().as_micros()), packed))
    }
}
