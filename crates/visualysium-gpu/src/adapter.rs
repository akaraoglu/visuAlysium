//! Shared Vulkan device acquisition. No window surface or implicit CPU fallback.
use std::{
    future::Future,
    sync::Arc,
    task::{Context, Poll, Wake, Waker},
};

struct ThreadWake(std::thread::Thread);
impl Wake for ThreadWake {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}
/// Diagnostic worker bootstrap; never call from GTK's main context.
pub fn block_on<T>(future: impl Future<Output = T>) -> T {
    let waker = Waker::from(Arc::new(ThreadWake(std::thread::current())));
    let mut context = Context::from_waker(&waker);
    let mut future = std::pin::pin!(future);
    loop {
        match future.as_mut().poll(&mut context) {
            Poll::Ready(value) => return value,
            Poll::Pending => std::thread::park(),
        }
    }
}

pub struct VulkanDevice {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub info: wgpu::AdapterInfo,
    pub limits: wgpu::Limits,
    pub hardware: bool,
}
impl VulkanDevice {
    pub async fn request(require_hardware: bool) -> Result<Self, String> {
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends: crate::native_backends(),
            ..Default::default()
        });
        let adapters = instance.enumerate_adapters(crate::native_backends());
        let is_hardware = |a: &wgpu::Adapter| {
            matches!(
                a.get_info().device_type,
                wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
            )
        };
        let adapter = adapters
            .into_iter()
            .filter(|a| !require_hardware || is_hardware(a))
            .max_by_key(|a| u8::from(is_hardware(a)))
            .ok_or("no eligible Vulkan adapter (hardware required when requested)")?;
        let hardware = is_hardware(&adapter);
        let info = adapter.get_info();
        let limits = adapter.limits();
        let (device, queue) = adapter
            .request_device(
                &wgpu::DeviceDescriptor {
                    label: Some("P0c Vulkan compute"),
                    required_features: wgpu::Features::empty(),
                    required_limits: wgpu::Limits::default(),
                    memory_hints: wgpu::MemoryHints::MemoryUsage,
                },
                None,
            )
            .await
            .map_err(|e| e.to_string())?;
        Ok(Self {
            device,
            queue,
            info,
            limits,
            hardware,
        })
    }
}
