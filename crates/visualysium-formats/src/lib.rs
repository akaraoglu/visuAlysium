//! Headless image import/export with formats-owned native handles.
#![deny(unsafe_op_in_unsafe_fn)]

pub mod error;
pub use error::{FormatError, NativeLibrary};
mod extra_formats;
pub mod native;
mod raster;
pub mod recovery;
pub use native::{load_native, save_native, LoadOptions, LoadedProject, SaveOptions, SaveReceipt};

use std::ffi::{c_char, CStr};
use visualysium_core::{CoreError, ResourceLimits};

/// Move a local file only if the filesystem can atomically exclude an existing destination.
pub fn rename_noreplace(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        use rustix::fs::{renameat_with, RenameFlags, CWD};
        use rustix::io::Errno;
        renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE).map_err(|error| match error {
            Errno::NOSYS | Errno::INVAL | Errno::OPNOTSUPP => {
                std::io::ErrorKind::Unsupported.into()
            }
            other => other.into(),
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (from, to);
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn rename_noreplace_preserves_competing_creation() {
    use std::fs;
    let dir = std::env::temp_dir().join(format!("visualysium-rename-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let from = dir.join("source");
    let to = dir.join("destination");
    fs::write(&from, b"photo").unwrap();
    assert!(!to.exists());
    std::thread::scope(|scope| {
        scope.spawn(|| fs::write(&to, b"competitor").unwrap());
    });
    assert_eq!(
        rename_noreplace(&from, &to).unwrap_err().kind(),
        std::io::ErrorKind::AlreadyExists
    );
    assert_eq!(fs::read(&from).unwrap(), b"photo");
    assert_eq!(fs::read(&to).unwrap(), b"competitor");
    fs::remove_file(&to).unwrap();
    rename_noreplace(&from, &to).unwrap();
    assert_eq!(fs::read(&to).unwrap(), b"photo");
    fs::remove_file(to).unwrap();
    fs::remove_dir(dir).unwrap();
}

mod ffi {
    use std::ffi::c_char;
    extern "C" {
        pub fn vy_raw_version(output: *mut c_char, capacity: usize) -> i32;
        pub fn vy_raw_camera_count() -> i32;
        pub fn vy_raw_open(data: *const u8, length: usize) -> i32;
        pub fn vy_heif_version(output: *mut c_char, capacity: usize) -> i32;
        pub fn vy_heif_capabilities(flags: *mut u32) -> i32;
        pub fn vy_heif_open(data: *const u8, length: usize) -> i32;
        pub fn vy_metadata_version() -> i32;
        pub fn vy_metadata_open(data: *const u8, length: usize) -> i32;
        pub fn vy_lcms_version() -> i32;
        pub fn vy_lcms_roundtrip() -> i32;
    }
}

#[cfg(test)]
const BRIDGE_INVALID: i32 = -2_000_000_000;

fn status(library: NativeLibrary, code: i32) -> Result<(), FormatError> {
    match code {
        0 => Ok(()),
        -2_000_000_003..=-2_000_000_000 => Err(FormatError::Bridge { library, code }),
        _ => Err(FormatError::Native { library, code }),
    }
}

fn version(
    library: NativeLibrary,
    read: unsafe extern "C" fn(*mut c_char, usize) -> i32,
) -> Result<String, FormatError> {
    let mut bytes = [0u8; 128];
    // SAFETY: writable buffer has exactly the supplied capacity. The ABI checks
    // capacity before copying, includes a NUL, and never retains this pointer.
    status(library, unsafe {
        read(bytes.as_mut_ptr().cast(), bytes.len())
    })?;
    let text = CStr::from_bytes_until_nul(&bytes)
        .ok()
        .and_then(|s| s.to_str().ok())
        .filter(|s| !s.is_empty())
        .ok_or(FormatError::InvalidVersion(library))?;
    Ok(text.to_owned())
}

/// Runtime registrations only; none of these flags proves successful pixel decode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeCapabilities {
    pub libraw_version: String,
    pub libraw_camera_count: u32,
    pub heif_version: String,
    /// GExiv2 runtime version encoded as major*10000 + minor*100 + micro.
    pub metadata_version: u32,
    /// LittleCMS runtime version encoded by cmsGetEncodedCMMversion.
    pub lcms_version: u32,
    pub hevc_decoder_registered: bool,
    pub av1_decoder_registered: bool,
    pub hevc_encoder_registered: bool,
    pub av1_encoder_registered: bool,
}

/// Explicit diagnostic for installed native codecs, including HEIF plugin registration.
///
/// Import and export enter their own native libraries on demand. Callers can
/// open common raster formats without running this diagnostic at startup.
pub fn native_capabilities() -> Result<NativeCapabilities, FormatError> {
    let mut flags = 0;
    // SAFETY: output is writable for one uint32_t and not retained. The bridge
    // owns its context and serializes runtime initialization.
    status(NativeLibrary::Heif, unsafe {
        ffi::vy_heif_capabilities(&mut flags)
    })?;
    // SAFETY: these version/count functions take no pointers and own no Rust data.
    let (cameras, metadata, lcms) = unsafe {
        (
            ffi::vy_raw_camera_count(),
            ffi::vy_metadata_version(),
            ffi::vy_lcms_version(),
        )
    };
    if cameras <= 0 || metadata <= 0 || lcms <= 0 {
        return Err(FormatError::InvalidVersion(if cameras <= 0 {
            NativeLibrary::LibRaw
        } else if metadata <= 0 {
            NativeLibrary::Metadata
        } else {
            NativeLibrary::LittleCms
        }));
    }
    Ok(NativeCapabilities {
        libraw_version: version(NativeLibrary::LibRaw, ffi::vy_raw_version)?,
        libraw_camera_count: cameras as u32,
        heif_version: version(NativeLibrary::Heif, ffi::vy_heif_version)?,
        metadata_version: metadata as u32,
        lcms_version: lcms as u32,
        hevc_decoder_registered: flags & 1 != 0,
        av1_decoder_registered: flags & 2 != 0,
        hevc_encoder_registered: flags & 4 != 0,
        av1_encoder_registered: flags & 8 != 0,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeaderKind {
    Raw,
    Heif,
    Metadata,
}

/// Opens a borrowed buffer with the selected native parser, then closes it.
///
/// Success means only that the native header/open call accepted the input.
/// This does not decode pixels, extract metadata, or validate the entire file.
/// The input ceiling bounds the supplied bytes, not all native parser allocations.
pub fn probe_header(
    kind: HeaderKind,
    bytes: &[u8],
    limits: &ResourceLimits,
) -> Result<(), FormatError> {
    limits.check_input(bytes.len())?;
    if bytes.is_empty() || bytes.len() > isize::MAX as usize {
        return Err(CoreError::InvalidParameter("native input length").into());
    }
    let (library, open): (_, unsafe extern "C" fn(*const u8, usize) -> i32) = match kind {
        HeaderKind::Raw => (NativeLibrary::LibRaw, ffi::vy_raw_open),
        HeaderKind::Heif => (NativeLibrary::Heif, ffi::vy_heif_open),
        HeaderKind::Metadata => (NativeLibrary::Metadata, ffi::vy_metadata_open),
    };
    // SAFETY: slice is live throughout the call. Native RAII closes the handle
    // before return; no handle or borrowed byte pointer escapes this boundary.
    status(library, unsafe { open(bytes.as_ptr(), bytes.len()) })
}

/// Serializes and reopens a native sRGB profile, then closes both owned profiles.
/// This proves LittleCMS linkage and profile ownership, not colour transform parity.
pub fn probe_icc_roundtrip() -> Result<(), FormatError> {
    // SAFETY: bridge owns and releases both profiles and its temporary byte vector.
    status(NativeLibrary::LittleCms, unsafe {
        ffi::vy_lcms_roundtrip()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use visualysium_core::LimitKind;

    #[test]
    fn reports_runtime_versions_and_profile_roundtrip() {
        let capabilities = native_capabilities().unwrap();
        assert!(capabilities.libraw_version.starts_with("0."));
        assert!(!capabilities.heif_version.is_empty());
        assert!(capabilities.libraw_camera_count > 0);
        assert!(capabilities.metadata_version >= 1402);
        assert!(capabilities.lcms_version >= 2140);
        probe_icc_roundtrip().unwrap();
        println!("native capabilities: {capabilities:?}");
    }

    #[test]
    fn rejects_empty_and_over_budget_before_native_parser() {
        let limits = ResourceLimits::new(1, 4, 4).unwrap();
        for kind in [HeaderKind::Raw, HeaderKind::Heif, HeaderKind::Metadata] {
            assert!(matches!(
                probe_header(kind, &[], &limits),
                Err(FormatError::Core(CoreError::InvalidParameter(_)))
            ));
            assert_eq!(
                probe_header(kind, &[0; 5], &limits),
                Err(FormatError::Core(CoreError::ResourceLimit(
                    LimitKind::InputBytes
                )))
            );
        }
    }

    #[test]
    fn native_abi_checks_lengths_without_touching_output() {
        let mut sentinel = [b'x'; 128];
        for read in [ffi::vy_raw_version, ffi::vy_heif_version] {
            // SAFETY: short output still points to valid memory; native must
            // reject its stated capacity before writing any bytes.
            assert_eq!(
                unsafe { read(sentinel.as_mut_ptr().cast(), 1) },
                -2_000_000_001
            );
            assert_eq!(sentinel, [b'x'; 128]);
            assert_eq!(unsafe { read(std::ptr::null_mut(), 0) }, BRIDGE_INVALID);
        }
        for open in [ffi::vy_raw_open, ffi::vy_heif_open, ffi::vy_metadata_open] {
            // SAFETY: these argument combinations must be rejected before reads.
            assert_eq!(unsafe { open(std::ptr::null(), 1) }, BRIDGE_INVALID);
            assert_eq!(unsafe { open(sentinel.as_ptr(), 0) }, BRIDGE_INVALID);
            assert_eq!(
                unsafe { open(sentinel.as_ptr(), usize::MAX) },
                BRIDGE_INVALID
            );
        }
    }

    #[test]
    fn repeated_native_rejection_and_success_release_owned_handles() {
        let limits = ResourceLimits::new(100, 400, 128).unwrap();
        let invalid = b"not an image container";
        // A 1x1 PNG container; only metadata opening is exercised.
        let png = [
            0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x04, 0x00, 0x00,
            0x00, 0xb5, 0x1c, 0x0c, 0x02, 0x00, 0x00, 0x00, 0x0b, 0x49, 0x44, 0x41, 0x54, 0x78,
            0xda, 0x63, 0xfc, 0xff, 0x1f, 0x00, 0x03, 0x03, 0x02, 0x00, 0xef, 0xa2, 0xa7, 0x5b,
            0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
        ];
        for _ in 0..16 {
            for kind in [HeaderKind::Raw, HeaderKind::Heif, HeaderKind::Metadata] {
                assert!(
                    matches!(probe_header(kind, invalid, &limits), Err(FormatError::Native { code, .. }) if code != 0)
                );
            }
            probe_header(HeaderKind::Metadata, &png, &limits).unwrap();
            probe_icc_roundtrip().unwrap();
        }
    }
}

pub mod export;
pub mod heif;
pub mod icc;
pub mod import;
pub mod metadata;
pub mod raw;
pub use export::*;
pub use icc::compile_colour;
pub use import::*;
pub use raster::{decode_thumbnail_jpeg, encode_thumbnail_jpeg};
