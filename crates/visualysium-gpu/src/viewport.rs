use crate::{
    adapter::{block_on, VulkanDevice},
    readback::mapped_bytes,
};
use std::{
    num::NonZeroU64,
    time::{Duration, Instant},
};
use visualysium_core::{
    limits::{Reservation, Resources},
    CancelToken, LinearFrame,
};

const WORKGROUP: u32 = 128;

pub struct PackedFit {
    pub rgba: Vec<u8>,
    pub reservation: Reservation,
    pub upload: Duration,
    pub compute_and_copy: Duration,
    pub readback: Duration,
}

/// Worker-local conversion of prepared linear Rec.2020 pixels to GTK's
/// premultiplied SDR bytes. The GPU device is reused across viewport frames.
pub struct FitPacker {
    gpu: VulkanDevice,
    pipeline: wgpu::ComputePipeline,
}

impl FitPacker {
    pub fn new() -> Result<Self, String> {
        let gpu = block_on(VulkanDevice::request(true))?;
        let device = &gpu.device;
        let pipeline = scoped(device, || {
            let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("Viewer Fit display conversion"),
                source: wgpu::ShaderSource::Wgsl(
                    include_str!("../shaders/fit_display.wgsl").into(),
                ),
            });
            Ok(
                device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                    label: Some("Viewer Fit display conversion"),
                    layout: None,
                    module: &shader,
                    entry_point: Some("pack_fit"),
                    compilation_options: Default::default(),
                    cache: None,
                }),
            )
        })?;
        Ok(Self { gpu, pipeline })
    }

    pub fn adapter_name(&self) -> &str {
        &self.gpu.info.name
    }

    pub fn pack(
        &self,
        frame: &LinearFrame,
        resources: &Resources,
        cancel: &CancelToken,
    ) -> Result<PackedFit, String> {
        cancel.check().map_err(|e| e.to_string())?;
        let device = &self.gpu.device;
        let queue = &self.gpu.queue;
        let limits = device.limits();
        let rgba = frame.pixels();
        let pixels = u32::try_from(rgba.len() / 4).map_err(|_| "viewport is too large")?;
        let groups = pixels.div_ceil(WORKGROUP);
        let src_size = std::mem::size_of_val(rgba) as u64;
        let dst_size = rgba.len() as u64;
        if groups == 0
            || groups > limits.max_compute_workgroups_per_dimension
            || src_size > u64::from(limits.max_storage_buffer_binding_size)
            || src_size > limits.max_buffer_size
        {
            return Err("viewport exceeds GPU buffer or dispatch size".into());
        }
        // Input plus upload staging, packed output plus readback staging.
        let gpu_size =
            usize::try_from(2 * (src_size + dst_size)).map_err(|_| "viewport is too large")?;
        let _gpu = resources.gpu.reserve(gpu_size).map_err(|e| e.to_string())?;
        let reservation = resources
            .ui
            .reserve(dst_size as usize)
            .map_err(|e| e.to_string())?;
        scoped(device, || {
            let upload_started = Instant::now();
            let buffer = |label, size, usage| {
                device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some(label),
                    size,
                    usage,
                    mapped_at_creation: false,
                })
            };
            let source = buffer(
                "Viewer linear pixels",
                src_size,
                wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            );
            {
                let mut staging = queue
                    .write_buffer_with(
                        &source,
                        0,
                        NonZeroU64::new(src_size).expect("checked viewport size"),
                    )
                    .ok_or("GPU upload staging is unavailable")?;
                for (batch, output) in rgba.chunks(65536).zip(staging.chunks_mut(65536 * 4)) {
                    cancel.check().map_err(|e| e.to_string())?;
                    if cfg!(target_endian = "little") {
                        output.copy_from_slice(bytemuck::cast_slice(batch));
                    } else {
                        for (&value, bytes) in batch.iter().zip(output.chunks_exact_mut(4)) {
                            bytes.copy_from_slice(&value.to_le_bytes());
                        }
                    }
                }
            }
            let upload = upload_started.elapsed();
            let output = buffer(
                "Viewer premultiplied RGBA",
                dst_size,
                wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            );
            let staging = buffer(
                "Viewer readback",
                dst_size,
                wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            );
            let bindings = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("Viewer Fit display conversion"),
                layout: &self.pipeline.get_bind_group_layout(0),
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
            let gpu_started = Instant::now();
            let mut encoder = device.create_command_encoder(&Default::default());
            {
                let mut pass = encoder.begin_compute_pass(&Default::default());
                pass.set_pipeline(&self.pipeline);
                pass.set_bind_group(0, &bindings, &[]);
                pass.dispatch_workgroups(groups, 1, 1);
            }
            encoder.copy_buffer_to_buffer(&output, 0, &staging, 0, dst_size);
            let submission = queue.submit([encoder.finish()]);
            let _ = device.poll(wgpu::Maintain::WaitForSubmissionIndex(submission));
            let compute_and_copy = gpu_started.elapsed();
            cancel.check().map_err(|e| e.to_string())?;
            let readback_started = Instant::now();
            let rgba = mapped_bytes(device, &staging)?;
            let readback = readback_started.elapsed();
            cancel.check().map_err(|e| e.to_string())?;
            Ok(PackedFit {
                rgba,
                reservation,
                upload,
                compute_and_copy,
                readback,
            })
        })
    }
}

fn scoped<T>(device: &wgpu::Device, work: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    let filters = [
        wgpu::ErrorFilter::Internal,
        wgpu::ErrorFilter::OutOfMemory,
        wgpu::ErrorFilter::Validation,
    ];
    for filter in filters {
        device.push_error_scope(filter);
    }
    let result = work();
    let mut error = None;
    for _ in filters {
        if let Some(failure) = block_on(device.pop_error_scope()) {
            error = Some(failure.to_string());
        }
    }
    error.map_or(result, Err)
}

#[cfg(test)]
mod tests {
    use super::*;
    use visualysium_core::{from_working, ResourceLimits, RgbSpace};

    #[test]
    #[ignore = "requires a hardware Vulkan adapter"]
    fn hardware_fit_packing_matches_cpu_bytes() {
        let limits = ResourceLimits::default();
        let mut rgba = Vec::new();
        for i in 0..(3073 * 5) {
            let value = i as f32 / (3073.0 * 5.0);
            rgba.extend_from_slice(&[
                value * 2.0 - 0.25,
                value,
                1.0 - value * 2.0,
                [0.0, 0.001, 0.24, 0.5, 1.0][i % 5],
            ]);
        }
        let input = LinearFrame::new(3073, 5, rgba, &limits).unwrap();
        let gpu = FitPacker::new().unwrap();
        let packed = gpu
            .pack(&input, limits.resources(), &CancelToken::default())
            .unwrap();
        assert_eq!(packed.rgba.len(), input.pixels().len());
        for (pixel, actual) in input
            .pixels()
            .chunks_exact(4)
            .zip(packed.rgba.chunks_exact(4))
        {
            let rgb = from_working([pixel[0], pixel[1], pixel[2]], RgbSpace::Srgb)
                .map(|v| (v.clamp(0.0, 1.0) * pixel[3] * 255.0).round_ties_even() as u8);
            assert_eq!(actual[3], (pixel[3] * 255.0).round_ties_even() as u8);
            for c in 0..3 {
                assert!(actual[c].abs_diff(rgb[c]) <= 1 && actual[c] <= actual[3]);
            }
        }
    }
}
