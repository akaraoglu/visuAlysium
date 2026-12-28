use crate::{status, FormatError, NativeLibrary};
use visualysium_core::{ColourPipeline, ColourTransformSpec};
extern "C" {
    fn vy_lcms_float(
        a: *const u8,
        an: usize,
        b: *const u8,
        bn: usize,
        p: *const u8,
        pn: usize,
        intent: u32,
        proof: u32,
        bpc: i32,
        input: *const f32,
        output: *mut f32,
        n: u32,
    ) -> i32;
}
/// Worker-local LCMS float path, with RGB only. Alpha is deliberately absent and bypasses it.
pub fn transform_float(
    spec: &ColourTransformSpec,
    input: &[[f32; 3]],
) -> Result<visualysium_core::limits::OwnedBuffer<[f32; 3]>, FormatError> {
    transform_float_in(spec, input, &visualysium_core::limits::Resources::default())
}
pub fn transform_float_in(
    spec: &ColourTransformSpec,
    input: &[[f32; 3]],
    resources: &visualysium_core::limits::Resources,
) -> Result<visualysium_core::limits::OwnedBuffer<[f32; 3]>, FormatError> {
    let output_charge = resources.cpu.reserve(
        input
            .len()
            .checked_mul(12)
            .ok_or(visualysium_core::CoreError::SizeOverflow)?,
    )?;
    let _scratch = resources.scratch.reserve(
        input
            .len()
            .checked_mul(24)
            .and_then(|n| {
                n.checked_add(
                    spec.input
                        .len()
                        .checked_add(spec.output.len())?
                        .checked_add(spec.proof.as_ref().map_or(0, |p| p.len()))?
                        .checked_mul(4)?,
                )
            })
            .and_then(|n| n.checked_add(4 * 1024 * 1024))
            .ok_or(visualysium_core::CoreError::SizeOverflow)?,
    )?;
    if input.is_empty()
        || input.len() > u32::MAX as usize
        || input.iter().flatten().any(|v| !v.is_finite())
        || spec.input.is_empty()
        || spec.output.is_empty()
    {
        return Err(FormatError::InvalidData("ICC transform inputs"));
    }
    let mut output = vec![[0.0f32; 3]; input.len()];
    let (p, pn) = spec
        .proof
        .as_ref()
        .map(|p| (p.as_ptr(), p.len()))
        .unwrap_or((std::ptr::null(), 0));
    // SAFETY: all packed RGB arrays/profiles are live, outputs have the exact pixel count; handles are call-local RAII.
    status(NativeLibrary::LittleCms, unsafe {
        vy_lcms_float(
            spec.input.as_ptr(),
            spec.input.len(),
            spec.output.as_ptr(),
            spec.output.len(),
            p,
            pn,
            spec.intent as u32,
            spec.proof_intent as u32,
            i32::from(spec.black_point_compensation),
            input.as_ptr().cast(),
            output.as_mut_ptr().cast(),
            input.len() as u32,
        )
    })?;
    if output.iter().flatten().any(|v| !v.is_finite()) {
        return Err(FormatError::InvalidData("ICC nonfinite output"));
    }
    Ok(visualysium_core::limits::OwnedBuffer::new(
        output,
        output_charge,
    )?)
}
pub fn compile_colour(request: &ColourTransformSpec) -> Result<ColourPipeline, FormatError> {
    compile_colour_in(request, &visualysium_core::limits::Resources::default())
}
pub fn compile_colour_in(
    request: &ColourTransformSpec,
    resources: &visualysium_core::limits::Resources,
) -> Result<ColourPipeline, FormatError> {
    let _scratch = resources
        .scratch
        .reserve(65 * 65 * 65 * 24 + 4 * 1024 * 1024)?;
    let mut input = Vec::with_capacity(65 * 65 * 65);
    for b in 0..65 {
        for g in 0..65 {
            for r in 0..65 {
                input.push([r as f32 / 64.0, g as f32 / 64.0, b as f32 / 64.0]);
            }
        }
    }
    let pipeline = ColourPipeline::new_in(
        transform_float_in(request, &input, resources)?.to_vec(),
        request.clone(),
        resources,
    )?;
    let mut samples = vec![[0.0; 3], [1.0; 3], [0.18; 3]];
    for i in 0..1021u32 {
        samples.push([
            ((i * 37) % 1021) as f32 / 1020.0,
            ((i * 71) % 1021) as f32 / 1020.0,
            ((i * 131) % 1021) as f32 / 1020.0,
        ]);
    }
    let reference = transform_float_in(request, &samples, resources)?;
    let actual = samples
        .into_iter()
        .map(|rgb| pipeline.evaluate(rgb))
        .collect::<Result<Vec<_>, _>>()?;
    let (mean, max) = compare_delta_e(&request.output, &reference, &actual)?;
    if mean > 1.0 || max > 2.0 {
        return Err(FormatError::InvalidData(
            "ICC LUT exceeds DeltaE00 validation gate",
        ));
    }
    Ok(pipeline)
}

extern "C" {
    fn vy_lcms_compare(
        profile: *const u8,
        length: usize,
        a: *const f32,
        b: *const f32,
        count: u32,
        statistics: *mut f64,
    ) -> i32;
}
/// Compare output RGB through its actual ICC profile into D50 Lab, using CIEDE2000.
pub fn compare_delta_e(
    profile: &[u8],
    a: &[[f32; 3]],
    b: &[[f32; 3]],
) -> Result<(f64, f64), FormatError> {
    if a.len() != b.len()
        || a.is_empty()
        || a.len() > u32::MAX as usize
        || a.iter().chain(b).flatten().any(|v| !v.is_finite())
    {
        return Err(FormatError::InvalidData("colour comparison input"));
    }
    let mut stats = [0.0; 2];
    // SAFETY: packed RGB arrays have equal checked count, two output doubles are live, native handles remain local.
    status(NativeLibrary::LittleCms, unsafe {
        vy_lcms_compare(
            profile.as_ptr(),
            profile.len(),
            a.as_ptr().cast(),
            b.as_ptr().cast(),
            a.len() as u32,
            stats.as_mut_ptr(),
        )
    })?;
    if stats.iter().any(|v| !v.is_finite()) {
        return Err(FormatError::InvalidData("colour comparison nonfinite"));
    }
    Ok((stats[0], stats[1]))
}

extern "C" {
    fn vy_lcms_rgb_profile(space: i32, output: *mut u8, capacity: usize, length: *mut usize)
        -> i32;
}
pub fn rgb_profile(
    space: visualysium_core::RgbSpace,
) -> Result<visualysium_core::limits::OwnedBuffer<u8>, FormatError> {
    rgb_profile_in(space, &visualysium_core::limits::Resources::default())
}
pub fn rgb_profile_in(
    space: visualysium_core::RgbSpace,
    resources: &visualysium_core::limits::Resources,
) -> Result<visualysium_core::limits::OwnedBuffer<u8>, FormatError> {
    let space = match space {
        visualysium_core::RgbSpace::LinearRec2020 => 0,
        visualysium_core::RgbSpace::LinearRec709 => 1,
        visualysium_core::RgbSpace::Srgb => 2,
    };
    let output = resources.cpu.reserve(16384)?;
    let _scratch = resources.scratch.reserve(4 * 1024 * 1024)?;
    let mut bytes = vec![0u8; 16384];
    let mut n = 0;
    // SAFETY: native serializes its call-local profile into the bounded live output.
    status(NativeLibrary::LittleCms, unsafe {
        vy_lcms_rgb_profile(space, bytes.as_mut_ptr(), bytes.len(), &mut n)
    })?;
    if n > bytes.len() {
        return Err(FormatError::InvalidData("ICC serialized length"));
    }
    // LCMS keeps the supplied capacity in n on the write call. The serialized
    // ICC header carries the actual length; discard the unused zero-filled tail.
    let length = u32::from_be_bytes(bytes[..4].try_into().expect("ICC size")) as usize;
    if !(128..=n).contains(&length) {
        return Err(FormatError::InvalidData("generated ICC length"));
    }
    bytes.truncate(length);
    // Generated standard-space profiles have no source creation date. Keep their
    // identity stable across imports while preserving embedded profiles verbatim.
    for (field, value) in bytes[24..36]
        .chunks_exact_mut(2)
        .zip([2000u16, 1, 1, 0, 0, 0])
    {
        field.copy_from_slice(&value.to_be_bytes());
    }
    visualysium_core::validate_icc_profile(&bytes)
        .map_err(|_| FormatError::InvalidData("generated ICC profile"))?;
    Ok(visualysium_core::limits::OwnedBuffer::new(bytes, output)?)
}

extern "C" {
    fn vy_lcms_float_cancel(
        a: *const u8,
        an: usize,
        b: *const u8,
        bn: usize,
        p: *const u8,
        pn: usize,
        intent: u32,
        proof: u32,
        bpc: i32,
        input: *const f32,
        output: *mut f32,
        n: u32,
        cancel: extern "C" fn(*const std::ffi::c_void) -> i32,
        cancel_ctx: *const std::ffi::c_void,
    ) -> i32;
    fn vy_lcms_gray_float_cancel(
        input_profile: *const u8,
        input_len: usize,
        output_profile: *const u8,
        output_len: usize,
        input: *const f32,
        output: *mut f32,
        pixels: u32,
        cancel: extern "C" fn(*const std::ffi::c_void) -> i32,
        cancel_ctx: *const std::ffi::c_void,
    ) -> i32;
    fn vy_lcms_rgba8_to_srgb(
        input_profile: *const u8,
        input_len: usize,
        gray: i32,
        rgba: *mut u8,
        pixels: u32,
        cancel: extern "C" fn(*const std::ffi::c_void) -> i32,
        cancel_ctx: *const std::ffi::c_void,
    ) -> i32;
}

const VY_CANCELLED: i32 = -2_000_000_004;

extern "C" fn lcms_cancelled(context: *const std::ffi::c_void) -> i32 {
    // SAFETY: context points to the live CancelToken for the duration of the FFI call.
    i32::from(
        unsafe { &*context.cast::<visualysium_core::CancelToken>() }
            .check()
            .is_err(),
    )
}

fn lcms_status(code: i32, cancel: &visualysium_core::CancelToken) -> Result<(), FormatError> {
    if code == VY_CANCELLED {
        cancel.check()?;
        return Err(visualysium_core::CoreError::Cancelled.into());
    }
    status(NativeLibrary::LittleCms, code)
}

/// Compile one LittleCMS transform for the whole raster while still checking
/// cancellation between 65,536-pixel chunks.
pub(crate) fn transform_raster_cancel_in(
    spec: &ColourTransformSpec,
    input: &[[f32; 3]],
    gray: bool,
    resources: &visualysium_core::limits::Resources,
    cancel: &visualysium_core::CancelToken,
) -> Result<visualysium_core::limits::OwnedBuffer<[f32; 3]>, FormatError> {
    cancel.check()?;
    if input.is_empty()
        || input.len() > u32::MAX as usize
        || input.iter().flatten().any(|v| !v.is_finite())
        || spec.input.is_empty()
        || spec.output.is_empty()
    {
        return Err(FormatError::InvalidData("ICC transform inputs"));
    }
    let is_gray_icc = spec.input.get(16..20) == Some(b"GRAY");
    if is_gray_icc && !gray {
        return Err(FormatError::InvalidData(
            "gray ICC requires grayscale samples",
        ));
    }
    let output_charge = resources.cpu.reserve(
        input
            .len()
            .checked_mul(12)
            .ok_or(visualysium_core::CoreError::SizeOverflow)?,
    )?;
    let chunk_pixels = input.len().min(65536);
    let _scratch = resources.scratch.reserve(
        chunk_pixels
            .checked_mul(24)
            .and_then(|n| {
                n.checked_add(
                    spec.input
                        .len()
                        .checked_add(spec.output.len())?
                        .checked_add(spec.proof.as_ref().map_or(0, |p| p.len()))?
                        .checked_mul(4)?,
                )
            })
            .and_then(|n| n.checked_add(4 * 1024 * 1024))
            .ok_or(visualysium_core::CoreError::SizeOverflow)?,
    )?;
    let mut output = vec![[0.0f32; 3]; input.len()];
    let code = if is_gray_icc {
        // SAFETY: input/output slices and CancelToken stay live across the call.
        unsafe {
            vy_lcms_gray_float_cancel(
                spec.input.as_ptr(),
                spec.input.len(),
                spec.output.as_ptr(),
                spec.output.len(),
                input.as_ptr().cast(),
                output.as_mut_ptr().cast(),
                input.len() as u32,
                lcms_cancelled,
                std::ptr::from_ref(cancel).cast(),
            )
        }
    } else {
        let (p, pn) = spec
            .proof
            .as_ref()
            .map(|p| (p.as_ptr(), p.len()))
            .unwrap_or((std::ptr::null(), 0));
        // SAFETY: input/output slices, profiles, and CancelToken stay live across the call.
        unsafe {
            vy_lcms_float_cancel(
                spec.input.as_ptr(),
                spec.input.len(),
                spec.output.as_ptr(),
                spec.output.len(),
                p,
                pn,
                spec.intent as u32,
                spec.proof_intent as u32,
                i32::from(spec.black_point_compensation),
                input.as_ptr().cast(),
                output.as_mut_ptr().cast(),
                input.len() as u32,
                lcms_cancelled,
                std::ptr::from_ref(cancel).cast(),
            )
        }
    };
    lcms_status(code, cancel)?;
    if output.iter().flatten().any(|v| !v.is_finite()) {
        return Err(FormatError::InvalidData("ICC nonfinite output"));
    }
    Ok(visualysium_core::limits::OwnedBuffer::new(
        output,
        output_charge,
    )?)
}

/// Fast 8-bit viewing colour transform from an embedded RGB/GRAY ICC profile
/// directly into display sRGB, preserving alpha in-place.
pub(crate) fn transform_rgba8_to_srgb_in(
    input_profile: &[u8],
    gray: bool,
    rgba: &mut [u8],
    resources: &visualysium_core::limits::Resources,
    cancel: &visualysium_core::CancelToken,
) -> Result<(), FormatError> {
    cancel.check()?;
    if input_profile.is_empty() || rgba.is_empty() || !rgba.len().is_multiple_of(4) {
        return Err(FormatError::InvalidData(
            "ICC 8-bit viewing transform inputs",
        ));
    }
    let pixels = u32::try_from(rgba.len() / 4)
        .map_err(|_| FormatError::InvalidData("ICC 8-bit viewing pixel count"))?;
    let _scratch = resources.scratch.reserve(
        input_profile
            .len()
            .checked_mul(4)
            .and_then(|n| n.checked_add(4 * 1024 * 1024))
            .ok_or(visualysium_core::CoreError::SizeOverflow)?,
    )?;
    // SAFETY: input_profile, rgba buffer, and CancelToken remain live across the call.
    let code = unsafe {
        vy_lcms_rgba8_to_srgb(
            input_profile.as_ptr(),
            input_profile.len(),
            i32::from(gray),
            rgba.as_mut_ptr(),
            pixels,
            lcms_cancelled,
            std::ptr::from_ref(cancel).cast(),
        )
    };
    lcms_status(code, cancel)
}
