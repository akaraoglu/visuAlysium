//! Vulkan viewport display conversion and diagnostic compute.
#![forbid(unsafe_code)]

/// The approved native backend selection for adapter enumeration.
pub fn native_backends() -> wgpu::Backends {
    #[cfg(target_os = "windows")]
    {
        wgpu::Backends::DX12 | wgpu::Backends::VULKAN
    }
    #[cfg(target_os = "macos")]
    {
        wgpu::Backends::METAL
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        wgpu::Backends::VULKAN
    }
}

/// Reuse core's allocation arithmetic at the future readback boundary.
pub fn rgba8_readback_bytes(
    limits: &visualysium_core::ResourceLimits,
    width: u32,
    height: u32,
) -> Result<usize, visualysium_core::CoreError> {
    limits.image_bytes(width, height, 4, 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_selection_and_readback_budget() {
        #[cfg(target_os = "windows")]
        assert_eq!(
            native_backends(),
            wgpu::Backends::DX12 | wgpu::Backends::VULKAN
        );
        #[cfg(target_os = "macos")]
        assert_eq!(native_backends(), wgpu::Backends::METAL);
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        assert_eq!(native_backends(), wgpu::Backends::VULKAN);
        let limits = visualysium_core::ResourceLimits::new(4, 16, 16).unwrap();
        assert_eq!(rgba8_readback_bytes(&limits, 2, 2), Ok(16));
        assert!(rgba8_readback_bytes(&limits, 3, 2).is_err());
    }
}

pub mod adapter;
pub mod edit_engine;
mod executor;
pub mod readback;
mod viewport;
pub use edit_engine::VulkanEditEngine;
pub use executor::{compute_probe, compute_probe_frame, ProbeOutput};
pub use viewport::{FitPacker, PackedFit};
