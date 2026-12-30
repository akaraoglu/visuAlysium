use crate::{
    adapter::{block_on, VulkanDevice},
    readback::with_mapped_bytes,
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
const BATCH_PIXELS: usize = 1024 * 1024;

pub struct PackedFit {
    pub bgra: Vec<u8>,
    pub reservation: Reservation,
    pub upload: Duration,
    pub compute_and_copy: Duration,
    pub readback: Duration,
}

/// Worker-local conversion of prepared linear Rec.2020 pixels to GTK's
/// premultiplied BGRA8 bytes. The GPU device is reused across viewport frames.
pub struct FitPacker {
    gpu: VulkanDevice,
    pipeline: wgpu::ComputePipeline,
    #[cfg(test)]
    cancel_after_batch: std::cell::Cell<bool>,
}

impl FitPacker {
    pub fn new() -> Result<Self, String> {
        Self::with_device(block_on(VulkanDevice::request(true))?)
    }

    fn with_device(gpu: VulkanDevice) -> Result<Self, String> {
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
        Ok(Self {
            gpu,
            pipeline,
            #[cfg(test)]
            cancel_after_batch: std::cell::Cell::default(),
        })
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
        let pixels = (rgba.len() / 4).min(BATCH_PIXELS) as u32;
        let groups = pixels.div_ceil(WORKGROUP);
        let src_size = u64::from(pixels) * 16;
        let dst_size = u64::from(pixels) * 4;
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
            .reserve(rgba.len())
            .map_err(|e| e.to_string())?;
        scoped(device, || {
            let mut packed = PackedFit {
                bgra: Vec::with_capacity(rgba.len()),
                reservation,
                upload: Duration::ZERO,
                compute_and_copy: Duration::ZERO,
                readback: Duration::ZERO,
            };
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
            let output = buffer(
                "Viewer premultiplied BGRA",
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
            packed.upload = upload_started.elapsed();
            for batch in rgba.chunks(BATCH_PIXELS * 4) {
                cancel.check().map_err(|e| e.to_string())?;
                let upload_started = Instant::now();
                {
                    let mut staging = queue
                        .write_buffer_with(
                            &source,
                            0,
                            NonZeroU64::new(std::mem::size_of_val(batch) as u64)
                                .expect("nonempty batch"),
                        )
                        .ok_or("GPU upload staging is unavailable")?;
                    if cfg!(target_endian = "little") {
                        staging.copy_from_slice(bytemuck::cast_slice(batch));
                    } else {
                        for (&value, bytes) in batch.iter().zip(staging.chunks_exact_mut(4)) {
                            bytes.copy_from_slice(&value.to_le_bytes());
                        }
                    }
                }
                packed.upload += upload_started.elapsed();
                let gpu_started = Instant::now();
                let mut encoder = device.create_command_encoder(&Default::default());
                {
                    let mut pass = encoder.begin_compute_pass(&Default::default());
                    pass.set_pipeline(&self.pipeline);
                    pass.set_bind_group(0, &bindings, &[]);
                    pass.dispatch_workgroups((batch.len() as u32 / 4).div_ceil(WORKGROUP), 1, 1);
                }
                encoder.copy_buffer_to_buffer(&output, 0, &staging, 0, batch.len() as u64);
                let submission = queue.submit([encoder.finish()]);
                let _ = device.poll(wgpu::Maintain::WaitForSubmissionIndex(submission));
                packed.compute_and_copy += gpu_started.elapsed();
                cancel.check().map_err(|e| e.to_string())?;
                let readback_started = Instant::now();
                with_mapped_bytes(device, &staging, |bytes| {
                    packed.bgra.extend_from_slice(&bytes[..batch.len()]);
                })?;
                packed.readback += readback_started.elapsed();
                #[cfg(test)]
                if self.cancel_after_batch.replace(false) {
                    cancel.cancel();
                }
            }
            source.destroy();
            output.destroy();
            staging.destroy();
            cancel.check().map_err(|e| e.to_string())?;
            Ok(packed)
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
    use visualysium_core::{from_working, CoreError, ResourceLimits, RgbSpace};

    fn odd_two_batch_frame(limits: &ResourceLimits) -> LinearFrame {
        let samples = (0..1025_usize * 1025)
            .flat_map(|index| match (index < BATCH_PIXELS, index % 2) {
                (true, 0) => [1.0, 0.0, 0.0, 0.25],
                (true, _) => [1.0, 1.0, 0.0, 0.375],
                (false, 0) => [0.0, 0.0, 1.0, 0.75],
                (false, _) => [0.0, 1.0, 1.0, 1.0],
            })
            .collect();
        LinearFrame::new(1025, 1025, samples, limits).unwrap()
    }

    fn cpu_fit_pixel(pixel: &[f32]) -> [u8; 4] {
        let quantize = |value: f32| (value * 255.0).round_ties_even() as u8;
        let [red, green, blue] = from_working([pixel[0], pixel[1], pixel[2]], RgbSpace::Srgb)
            .map(|value| quantize(value.clamp(0.0, 1.0) * pixel[3]));
        [blue, green, red, quantize(pixel[3])]
    }

    fn assert_exact_cpu_parity(frame: &LinearFrame, packed: &PackedFit) {
        assert_eq!(packed.bgra.len(), frame.pixels().len());
        for (index, (pixel, actual)) in frame
            .pixels()
            .chunks_exact(4)
            .zip(packed.bgra.chunks_exact(4))
            .enumerate()
        {
            assert_eq!(actual, cpu_fit_pixel(pixel), "pixel {index}");
        }
    }

    #[test]
    #[ignore = "requires Vulkan; software adapters are allowed"]
    fn fit_batches_preserve_odd_tail_and_bound_transfer_reservation() {
        let limits = ResourceLimits::default();
        let mut resources = limits.resources().clone();
        let budget = BATCH_PIXELS * 40;
        resources.gpu = visualysium_core::limits::ResourcePool::new(budget).unwrap();
        let frame = odd_two_batch_frame(&limits);
        let gpu = FitPacker::with_device(block_on(VulkanDevice::request(false)).unwrap()).unwrap();
        let packed = gpu
            .pack(&frame, &resources, &CancelToken::default())
            .unwrap();
        assert_exact_cpu_parity(&frame, &packed);
        assert_eq!(resources.gpu.peak(), budget);
        assert_eq!(resources.gpu.used(), 0);
        let cancelled = CancelToken::default();
        cancelled.cancel();
        assert!(gpu.pack(&frame, &resources, &cancelled).is_err());
        assert_eq!(resources.gpu.used(), 0);
    }

    #[test]
    #[ignore = "requires Vulkan; software adapters are allowed"]
    fn fit_batches_cancellation_releases_reservations_and_allows_reuse() {
        let limits = ResourceLimits::default();
        let resources = Resources::new(128 << 20, 128 << 20, 128 << 20, 128 << 20).unwrap();
        let frame = odd_two_batch_frame(&limits);
        let gpu = FitPacker::with_device(block_on(VulkanDevice::request(false)).unwrap()).unwrap();
        let _existing_gpu = resources.gpu.reserve(64).unwrap();
        let _existing_ui = resources.ui.reserve(128).unwrap();
        let usage = || (resources.gpu.used(), resources.ui.used());
        let baseline = usage();

        let cancel = CancelToken::default();
        gpu.cancel_after_batch.set(true);
        assert_eq!(
            gpu.pack(&frame, &resources, &cancel).err().as_deref(),
            Some(CoreError::Cancelled.to_string().as_str())
        );
        assert_eq!(usage(), baseline);

        let packed = gpu
            .pack(&frame, &resources, &CancelToken::default())
            .unwrap();
        assert_exact_cpu_parity(&frame, &packed);
        assert_eq!(usage(), (baseline.0, baseline.1 + packed.bgra.len()));
        drop(packed);
        assert_eq!(usage(), baseline);
    }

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
        assert_eq!(packed.bgra.len(), input.pixels().len());
        for (pixel, actual) in input
            .pixels()
            .chunks_exact(4)
            .zip(packed.bgra.chunks_exact(4))
        {
            let expected = cpu_fit_pixel(pixel);
            assert_eq!(actual[3], expected[3]);
            for c in 0..3 {
                assert!(actual[c].abs_diff(expected[c]) <= 1 && actual[c] <= actual[3]);
            }
        }

        let frame = odd_two_batch_frame(&limits);
        let packed = gpu
            .pack(&frame, limits.resources(), &CancelToken::default())
            .unwrap();
        assert_exact_cpu_parity(&frame, &packed);
    }
}
