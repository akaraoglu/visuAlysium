use crate::{status, FormatError, NativeLibrary};
use visualysium_core::{to_working, LinearFrame, ResourceLimits, RgbSpace};
#[derive(Debug, Clone, Copy)]
pub struct RawSettings {
    pub exposure_ev: f32,
}
impl Default for RawSettings {
    fn default() -> Self {
        Self { exposure_ev: 0.0 }
    }
}
extern "C" {
    fn vy_raw_develop(
        data: *const u8,
        length: usize,
        width: *mut u32,
        height: *mut u32,
        output: *mut u16,
        count: usize,
        fallback: *mut u32,
    ) -> i32;
}
/// Standard LibRaw linear RGB16. Fixed settings are included in import provenance.
pub fn develop_rgb16(
    bytes: &[u8],
    limits: &ResourceLimits,
) -> Result<(u32, u32, visualysium_core::limits::OwnedBuffer<u16>, bool), FormatError> {
    develop_rgb16_cancel(bytes, limits, &visualysium_core::CancelToken::default())
}
pub fn develop_rgb16_cancel(
    bytes: &[u8],
    limits: &ResourceLimits,
    cancel: &visualysium_core::CancelToken,
) -> Result<(u32, u32, visualysium_core::limits::OwnedBuffer<u16>, bool), FormatError> {
    let _permit = limits.resources().decode.acquire_cancel(cancel)?;
    limits.check_input(bytes.len())?;
    if bytes.is_empty() {
        return Err(FormatError::InvalidData("RAW input"));
    }
    let (mut w, mut h, mut fallback) = (0, 0, 0);
    let header = limits.resources().scratch.reserve(
        bytes
            .len()
            .checked_add(4 * 1_048_576)
            .ok_or(visualysium_core::CoreError::SizeOverflow)?,
    )?;
    // SAFETY: borrowed input and scalar outputs remain live; null bitmap requests header dimensions only.
    status(NativeLibrary::LibRaw, unsafe {
        vy_raw_develop(
            bytes.as_ptr(),
            bytes.len(),
            &mut w,
            &mut h,
            std::ptr::null_mut(),
            0,
            &mut fallback,
        )
    })?;
    drop(header);
    limits.image_bytes(w, h, 4, 4)?;
    let count = limits.image_bytes(w, h, 3, 2)? / 2;
    let output = limits.resources().cpu.reserve(
        count
            .checked_mul(2)
            .ok_or(visualysium_core::CoreError::SizeOverflow)?,
    )?;
    // Unpacked sensor/working RGB plus RGB16 bridge output; output RGBA f32
    // is separately charged when normalization begins.
    let _native = limits
        .resources()
        .scratch
        .reserve(limits.image_bytes(w, h, 3, 8)?)?;
    let mut out = vec![0u16; count];
    // SAFETY: bridge revalidates dimensions/count before writing this exact-sized u16 buffer.
    status(NativeLibrary::LibRaw, unsafe {
        vy_raw_develop(
            bytes.as_ptr(),
            bytes.len(),
            &mut w,
            &mut h,
            out.as_mut_ptr(),
            count,
            &mut fallback,
        )
    })?;
    Ok((
        w,
        h,
        visualysium_core::limits::OwnedBuffer::new(out, output)?,
        fallback != 0,
    ))
}
pub fn develop(
    bytes: &[u8],
    settings: RawSettings,
    limits: &ResourceLimits,
) -> Result<(LinearFrame, String), FormatError> {
    develop_cancel(
        bytes,
        settings,
        limits,
        &visualysium_core::CancelToken::default(),
    )
}
pub fn develop_cancel(
    bytes: &[u8],
    settings: RawSettings,
    limits: &ResourceLimits,
    cancel: &visualysium_core::CancelToken,
) -> Result<(LinearFrame, String), FormatError> {
    if !settings.exposure_ev.is_finite() || !(-32.0..=32.0).contains(&settings.exposure_ev) {
        return Err(FormatError::InvalidData("RAW EV"));
    }
    let (w, h, channels, fallback) = develop_rgb16_cancel(bytes, limits, cancel)?;
    cancel.check()?;
    let tile = normalize_rgb16(w, h, &channels, settings.exposure_ev, limits)?;
    let provenance=format!("LibRaw {}; OpenMP_threads=1 output_bps=16 gamma=1,1 no_auto_bright=1 bright=1 output_color=1 half_size=0 exp_correc=0 use_auto_wb=0 camera_wb={} daylight_fallback={} highlight=3 user_qual=3 user_flip=0 black/white=camera EV={} applied once after normalization; linear Rec709 /65535 to Rec2020; RGB16 quantization and decoder headroom clipping",crate::native_capabilities()?.libraw_version,!fallback,fallback,settings.exposure_ev);
    Ok((tile, provenance))
}

/// Checked standard developed RGB16 boundary shared by real and synthetic inputs.
pub fn normalize_rgb16(
    w: u32,
    h: u32,
    channels: &[u16],
    exposure_ev: f32,
    limits: &ResourceLimits,
) -> Result<LinearFrame, FormatError> {
    if channels.len() != limits.image_bytes(w, h, 3, 2)? / 2
        || !exposure_ev.is_finite()
        || !(-32.0..=32.0).contains(&exposure_ev)
    {
        return Err(FormatError::InvalidData("RAW developed samples/EV"));
    }
    limits.image_bytes(w, h, 4, 4)?;
    let output = limits
        .resources()
        .cpu
        .reserve(limits.image_bytes(w, h, 4, 4)?)?;
    let _scratch = limits
        .resources()
        .scratch
        .reserve(limits.image_bytes(w, h, 3, 2)?)?;
    let mut pixels = Vec::with_capacity(w as usize * h as usize * 4);
    for rgb in channels.chunks_exact(3) {
        let rgb = to_working(
            [
                rgb[0] as f32 / 65535.0,
                rgb[1] as f32 / 65535.0,
                rgb[2] as f32 / 65535.0,
            ],
            RgbSpace::LinearRec709,
        );
        pixels.extend(rgb.map(|v| v * exposure_ev.exp2()));
        pixels.push(1.0);
    }
    Ok(LinearFrame::new(w, h, pixels, limits)?.with_reservation(output)?)
}
