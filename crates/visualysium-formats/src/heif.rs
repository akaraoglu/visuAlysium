use crate::{status, FormatError, NativeLibrary};
use std::ffi::CStr;
use visualysium_core::{
    from_working, to_working, CoreError, LinearFrame, ResourceLimits, RgbSpace,
};
extern "C" {
    fn vy_heif_decode(
        data: *const u8,
        length: usize,
        info: *mut u32,
        output: *mut u16,
        count: usize,
    ) -> i32;
    fn vy_heif_encode(
        data: *const u16,
        w: u32,
        h: u32,
        depth: u32,
        av1: i32,
        output: *mut u8,
        capacity: usize,
        length: *mut usize,
        name: *mut std::ffi::c_char,
        name_capacity: usize,
    ) -> i32;
}
#[derive(Debug, Clone)]
pub struct HeifObservation {
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub alpha: bool,
    pub primaries: u32,
    pub transfer: u32,
    pub matrix: u32,
    pub full_range: bool,
    pub distinct_codes: usize,
    pub off_eight_bit_grid: usize,
}
pub fn decode(
    bytes: &[u8],
    limits: &ResourceLimits,
) -> Result<(LinearFrame, HeifObservation), FormatError> {
    decode_cancel(bytes, limits, &visualysium_core::CancelToken::default())
}
pub fn decode_cancel(
    bytes: &[u8],
    limits: &ResourceLimits,
    cancel: &visualysium_core::CancelToken,
) -> Result<(LinearFrame, HeifObservation), FormatError> {
    let _permit = limits.resources().decode.acquire_cancel(cancel)?;
    limits.check_input(bytes.len())?;
    if bytes.is_empty() {
        return Err(FormatError::InvalidData("HEIF input"));
    }
    let mut info = [0u32; 9];
    let header = limits.resources().scratch.reserve(
        bytes
            .len()
            .checked_mul(2)
            .and_then(|n| n.checked_add(1_048_576))
            .ok_or(CoreError::SizeOverflow)?,
    )?;
    // SAFETY: header call writes exactly nine scalar fields; no native pointer escapes.
    status(NativeLibrary::Heif, unsafe {
        vy_heif_decode(
            bytes.as_ptr(),
            bytes.len(),
            info.as_mut_ptr(),
            std::ptr::null_mut(),
            0,
        )
    })?;
    drop(header);
    let count = limits.image_bytes(info[0], info[1], 4, 4)? / 4;
    let output = limits
        .resources()
        .cpu
        .reserve(count.checked_mul(4).ok_or(CoreError::SizeOverflow)?)?;
    let _native = limits
        .resources()
        .scratch
        .reserve(count.checked_mul(12).ok_or(CoreError::SizeOverflow)?)?;
    let mut encoded = vec![0u16; count];
    // SAFETY: output count is checked against header dimensions again in the bridge; plane strides are checked there.
    status(NativeLibrary::Heif, unsafe {
        vy_heif_decode(
            bytes.as_ptr(),
            bytes.len(),
            info.as_mut_ptr(),
            encoded.as_mut_ptr(),
            count,
        )
    })?;
    let space = match info[4] {
        1 => RgbSpace::LinearRec709,
        9 => RgbSpace::LinearRec2020,
        _ => return Err(FormatError::Unsupported("NCLX primaries")),
    };
    if !matches!(info[5], 1 | 6 | 8 | 13 | 14 | 15 | 16 | 18) {
        return Err(FormatError::Unsupported("NCLX transfer"));
    }
    if !matches!(info[6], 0 | 1 | 5 | 6 | 9) {
        return Err(FormatError::Unsupported("NCLX matrix coefficients"));
    }
    let scale = ((1u32 << info[2]) - 1) as f32;
    let mut pixels = Vec::with_capacity(count);
    for p in encoded.chunks_exact(4) {
        let rgb = [
            p[0] as f32 / scale,
            p[1] as f32 / scale,
            p[2] as f32 / scale,
        ]
        .map(|v| decode_transfer(v, info[5]));
        pixels.extend(to_working(rgb, space));
        pixels.push(if info[3] != 0 {
            p[3] as f32 / scale
        } else {
            1.0
        });
    }
    let observation = HeifObservation {
        width: info[0],
        height: info[1],
        depth: info[2],
        alpha: info[3] != 0,
        primaries: info[4],
        transfer: info[5],
        matrix: info[6],
        full_range: info[7] != 0,
        distinct_codes: encoded
            .iter()
            .copied()
            .collect::<std::collections::HashSet<_>>()
            .len(),
        off_eight_bit_grid: encoded
            .iter()
            .filter(|v| info[2] > 8 && **v % (1u16 << (info[2] - 8)) != 0)
            .count(),
    };
    Ok((
        LinearFrame::new(info[0], info[1], pixels, limits)?.with_reservation(output)?,
        observation,
    ))
}
fn decode_transfer(v: f32, t: u32) -> f32 {
    match t {
        8 => v,
        13 => visualysium_core::srgb_decode(v),
        // BT.2020 12-bit (NCLX 15); NCLX 14 uses the 10-bit/BT.709 curve below.
        15 => {
            if v < 4.5 * 0.0181 {
                v / 4.5
            } else {
                ((v + 0.0993) / 1.0993).powf(1.0 / 0.45)
            }
        }
        16 => {
            let n = v.powf(32.0 / 2523.0);
            10000.0
                * ((n - 3424.0 / 4096.0).max(0.0) / (2413.0 / 128.0 - 2392.0 / 128.0 * n))
                    .powf(16384.0 / 2610.0)
                / 203.0
        }
        18 => {
            let f = |x: f32| {
                if x <= 0.5 {
                    x * x / 3.0
                } else {
                    ((x - (0.5 - 0.17883277 * (4.0f32 * 0.17883277).ln())) / 0.17883277)
                        .exp()
                        .mul_add(1.0, 1.0 - 4.0 * 0.17883277)
                        / 12.0
                }
            };
            f(v) / f(0.75)
        }
        _ => {
            if v < 0.081 {
                v / 4.5
            } else {
                ((v + 0.099) / 1.099).powf(1.0 / 0.45)
            }
        }
    }
}
/// Explicit SDR clip, sRGB NCLX, straight alpha. Actual returned encoder name is evidence, never registration alone.
pub fn encode(
    tile: &LinearFrame,
    av1: bool,
    depth: u32,
    limits: &ResourceLimits,
) -> Result<(visualysium_core::limits::OwnedBuffer<u8>, String), FormatError> {
    if depth != 8 && depth != 10 {
        return Err(FormatError::Unsupported("HEIF encode depth"));
    }
    let cap = limits
        .image_bytes(tile.width(), tile.height(), 4, 4)?
        .checked_add(65536)
        .ok_or(FormatError::InvalidData("encode capacity"))?;
    limits.check_input(cap)?;
    limits.check_buffer(cap)?;
    let output = limits.resources().cpu.reserve(cap)?;
    let _native = limits.resources().scratch.reserve(
        limits
            .image_bytes(tile.width(), tile.height(), 4, 4)?
            .checked_mul(8)
            .ok_or(CoreError::SizeOverflow)?,
    )?;
    let max = ((1 << depth) - 1) as f32;
    let mut input = Vec::with_capacity(tile.pixels().len());
    for p in tile.pixels().chunks_exact(4) {
        input.extend(
            from_working([p[0], p[1], p[2]], RgbSpace::Srgb)
                .map(|v| (v.clamp(0.0, 1.0) * max).round_ties_even() as u16),
        );
        input.push((p[3] * max).round_ties_even() as u16);
    }
    let mut out = vec![0; cap];
    let mut n = 0;
    let mut name = [0u8; 256];
    // SAFETY: packed samples and output buffers match checked dimensions/capacity; callback writes within capacity.
    status(NativeLibrary::Heif, unsafe {
        vy_heif_encode(
            input.as_ptr(),
            tile.width(),
            tile.height(),
            depth,
            i32::from(av1),
            out.as_mut_ptr(),
            out.len(),
            &mut n,
            name.as_mut_ptr().cast(),
            name.len(),
        )
    })?;
    if n > out.len() {
        return Err(FormatError::InvalidData("HEIF encoded length"));
    }
    out.truncate(n);
    let name = CStr::from_bytes_until_nul(&name)
        .map_err(|_| FormatError::InvalidData("encoder name"))?
        .to_string_lossy()
        .into_owned();
    Ok((
        visualysium_core::limits::OwnedBuffer::new(out, output)?,
        name,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bt2020_12_bit_inverse_constants_and_boundary() {
        // Independently calculated f64 reference values, rounded here to f32.
        // Include both sides of 4.5 * beta = 0.08145, and a midtone
        // that differs from the BT.709/BT.2020 10-bit characteristic.
        for (encoded, linear) in [
            (0.0, 0.0),
            (0.081, 0.018),
            (0.08144, 0.018097778),
            (0.08145, 0.018100625),
            (0.08146, 0.018102849),
            (0.1, 0.022489518),
            (0.5, 0.25972083),
            (1.0, 1.0),
        ] {
            assert!(
                (decode_transfer(encoded, 15) - linear).abs() < 5e-8,
                "{encoded}"
            );
        }
        for transfer in [1, 6, 14] {
            assert!((decode_transfer(0.5, transfer) - 0.2595894).abs() < 5e-8);
            assert!((decode_transfer(0.081, transfer) - 0.017945023).abs() < 5e-8);
        }
    }
    #[test]
    fn hdr_transfer_reference_endpoints() {
        assert_eq!(decode_transfer(0.0, 16), 0.0);
        assert!((decode_transfer(1.0, 16) - 10000.0 / 203.0).abs() < 0.01);
        assert!((decode_transfer(0.5, 16) - 92.24571 / 203.0).abs() < 0.0001);
        assert!((decode_transfer(0.75, 18) - 1.0).abs() < 1e-6);
        assert_eq!(decode_transfer(0.0, 18), 0.0);
    }
}
