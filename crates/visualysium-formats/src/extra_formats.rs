//! Decoders and encoders for WebP, BMP, GIF, JPEG XL, and SVG (still images).
use crate::{
    export::RasterDepth,
    raster::{copy_profile, CompactSrgb8, Raster, ViewingPixels},
    status, FormatError, NativeLibrary,
};
use std::{
    io::Cursor,
    sync::{Arc, OnceLock},
};
use visualysium_core::{
    from_working, limits, CancelToken, CoreError, LimitKind, LinearFrame, ResourceLimits, RgbSpace,
};

const METADATA_LIMIT: usize = 16 << 20;
const SVG_MAX_EDGE: u32 = 8192;

extern "C" {
    fn vy_webp_probe(
        bytes: *const u8,
        length: usize,
        width: *mut u32,
        height: *mut u32,
        has_alpha: *mut u32,
        icc_length: *mut usize,
    ) -> i32;
    fn vy_webp_read_icc(
        bytes: *const u8,
        length: usize,
        output: *mut u8,
        capacity: usize,
        written: *mut usize,
    ) -> i32;
    fn vy_webp_decode_rgba8(
        bytes: *const u8,
        length: usize,
        width: u32,
        height: u32,
        output: *mut u8,
        output_length: usize,
    ) -> i32;
    fn vy_webp_decode_bgra8(
        bytes: *const u8,
        length: usize,
        width: u32,
        height: u32,
        premultiply: u32,
        output: *mut u8,
        output_length: usize,
    ) -> i32;
    fn vy_webp_encode(
        pixels: *const u8,
        width: u32,
        height: u32,
        channels: u32,
        quality: u32,
        lossless: u32,
        output: *mut u8,
        capacity: usize,
        written: *mut usize,
    ) -> i32;
}

fn owned<T>(
    values: Vec<T>,
    charge: limits::Reservation,
) -> Result<limits::OwnedBuffer<T>, FormatError> {
    Ok(limits::OwnedBuffer::new(values, charge)?)
}

fn rgba8_to_raster(
    width: u32,
    height: u32,
    rgba: &[u8],
    icc: &[u8],
    detail: String,
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<Raster, FormatError> {
    let size16 = limits.image_bytes(width, height, 4, 2)?;
    let charge = limits.resources().cpu.reserve(size16)?;
    let mut samples = Vec::with_capacity(size16 / 2);
    for row in rgba.chunks_exact(width as usize * 4) {
        cancel.check()?;
        for &v in row {
            samples.push(u16::from(v) * 257);
        }
    }
    let profile = copy_profile(icc, limits)?;
    Ok(Raster {
        width,
        height,
        samples: owned(samples, charge)?,
        profile,
        eight_bit: true,
        gray: false,
        orientation: 1,
        associated: false,
        declared_srgb: icc.is_empty(),
        other_colour: false,
        detail,
    })
}

fn quantize_rgba8(
    tile: &LinearFrame,
    space: RgbSpace,
    alpha: bool,
    matte: [f32; 3],
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<Vec<u8>, FormatError> {
    if matte
        .iter()
        .any(|v| !v.is_finite() || !(0.0..=1.0).contains(v))
    {
        return Err(FormatError::InvalidData(
            "finite SDR linear Rec2020 matte required",
        ));
    }
    let channels = if alpha { 4 } else { 3 };
    let size = limits.image_bytes(tile.width(), tile.height(), channels, 1)?;
    let mut out = Vec::with_capacity(size);
    for row in tile.pixels().chunks(tile.width() as usize * 4) {
        cancel.check()?;
        for p in row.chunks_exact(4) {
            let mut rgb = [p[0], p[1], p[2]];
            if !alpha {
                rgb = std::array::from_fn(|c| rgb[c] * p[3] + matte[c] * (1.0 - p[3]));
            }
            for v in from_working(rgb, space) {
                out.push((v.clamp(0.0, 1.0) * 255.0).round_ties_even() as u8);
            }
            if alpha {
                out.push((p[3].clamp(0.0, 1.0) * 255.0).round_ties_even() as u8);
            }
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// WebP (libwebp + libwebpdemux)
// ---------------------------------------------------------------------------

struct DecodedWebp {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
    charge: limits::Reservation,
    icc: Vec<u8>,
}

fn webp_header(bytes: &[u8], cancel: &CancelToken) -> Result<([u32; 2], usize), FormatError> {
    cancel.check()?;
    let mut w = 0u32;
    let mut h = 0u32;
    let mut has_alpha = 0u32;
    let mut icc_len = 0usize;
    // SAFETY: pointers are valid stack outputs and bytes slice is valid for its length.
    status(NativeLibrary::Webp, unsafe {
        vy_webp_probe(
            bytes.as_ptr(),
            bytes.len(),
            &mut w,
            &mut h,
            &mut has_alpha,
            &mut icc_len,
        )
    })?;
    if icc_len > METADATA_LIMIT {
        return Err(FormatError::InvalidData("WebP ICC profile exceeds 16 MiB"));
    }
    Ok(([w, h], icc_len))
}

fn webp_icc(bytes: &[u8], icc_len: usize) -> Result<Vec<u8>, FormatError> {
    let mut icc = Vec::new();
    if icc_len > 0 {
        icc.resize(icc_len, 0);
        let mut written = 0usize;
        // SAFETY: icc buffer matches icc_len capacity.
        status(NativeLibrary::Webp, unsafe {
            vy_webp_read_icc(
                bytes.as_ptr(),
                bytes.len(),
                icc.as_mut_ptr(),
                icc.len(),
                &mut written,
            )
        })?;
        icc.truncate(written);
    }
    Ok(icc)
}

fn decode_webp_raw(
    bytes: &[u8],
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<DecodedWebp, FormatError> {
    let _permit = limits.resources().decode.acquire_cancel(cancel)?;
    let ([w, h], icc_len) = webp_header(bytes, cancel)?;
    let out_bytes = limits.image_bytes(w, h, 4, 1)?;
    let _scratch = limits.resources().scratch.reserve(out_bytes)?;
    let charge = limits.resources().cpu.reserve(out_bytes)?;
    let _icc_charge = limits.resources().scratch.reserve(icc_len)?;
    let icc = webp_icc(bytes, icc_len)?;
    cancel.check()?;
    let mut rgba = vec![0u8; out_bytes];
    // SAFETY: rgba buffer has exact w * h * 4 bytes.
    status(NativeLibrary::Webp, unsafe {
        vy_webp_decode_rgba8(
            bytes.as_ptr(),
            bytes.len(),
            w,
            h,
            rgba.as_mut_ptr(),
            rgba.len(),
        )
    })?;
    cancel.check()?;
    Ok(DecodedWebp {
        width: w,
        height: h,
        rgba,
        charge,
        icc,
    })
}

pub(crate) fn decode_webp_fit_bgra8(
    bytes: &[u8],
    edge: u32,
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<Option<(crate::Bgra8Fit, [u32; 2])>, FormatError> {
    let _permit = limits.resources().decode.acquire_cancel(cancel)?;
    let (source @ [src_w, src_h], icc_len) = webp_header(bytes, cancel)?;
    let native_size = limits.image_bytes(src_w, src_h, 4, 1)?;
    let dimensions @ [width, height] = crate::raster::fit_dimensions(source, edge)?;
    let size = limits.image_bytes(width, height, 4, 1)?;
    let reservation = limits.resources().ui.reserve(size)?;
    let _icc_charge = limits.resources().scratch.reserve(icc_len)?;
    let icc = webp_icc(bytes, icc_len)?;
    let scaled = dimensions != source;
    let premultiply = !scaled && icc.is_empty();
    let bgra = if !scaled {
        let mut bgra = vec![0; size];
        let code = {
            let _native = limits.resources().scratch.reserve(native_size)?;
            cancel.check()?;
            // SAFETY: input and output are live. Output has exactly src_w * src_h * 4 bytes.
            unsafe {
                vy_webp_decode_bgra8(
                    bytes.as_ptr(),
                    bytes.len(),
                    src_w,
                    src_h,
                    u32::from(premultiply),
                    bgra.as_mut_ptr(),
                    bgra.len(),
                )
            }
        };
        cancel.check()?;
        status(NativeLibrary::Webp, code)?;
        if !icc.is_empty() {
            match crate::raster::transform_bgra8_to_srgb(&icc, false, &mut bgra, limits, cancel) {
                Ok(()) => {}
                Err(error @ FormatError::Core(CoreError::Cancelled)) => return Err(error),
                Err(_) => return Ok(None),
            }
            for row in bgra.chunks_exact_mut(width as usize * 4) {
                cancel.check()?;
                for pixel in row.chunks_exact_mut(4) {
                    let alpha = u16::from(pixel[3]);
                    for channel in &mut pixel[..3] {
                        *channel = ((u16::from(*channel) * alpha + 127) / 255) as u8;
                    }
                }
            }
        }
        bgra
    } else {
        let _native = limits.resources().scratch.reserve(native_size)?;
        let mut full = vec![0; native_size];
        cancel.check()?;
        // SAFETY: input and output are live. Output has exactly src_w * src_h * 4 bytes.
        let code = unsafe {
            vy_webp_decode_bgra8(
                bytes.as_ptr(),
                bytes.len(),
                src_w,
                src_h,
                0,
                full.as_mut_ptr(),
                full.len(),
            )
        };
        cancel.check()?;
        status(NativeLibrary::Webp, code)?;
        if !icc.is_empty() {
            match crate::raster::transform_bgra8_to_srgb(&icc, false, &mut full, limits, cancel) {
                Ok(()) => {}
                Err(error @ FormatError::Core(CoreError::Cancelled)) => return Err(error),
                Err(_) => return Ok(None),
            }
        }
        crate::raster::pack_reduced_bgra8_from_straight_bgra(
            source, dimensions, size, &full, cancel,
        )?
    };
    Ok(Some((
        crate::Bgra8Fit {
            dimensions,
            bgra,
            reservation,
        },
        source,
    )))
}

pub(crate) fn decode_webp_viewing(
    bytes: &[u8],
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<(ViewingPixels, [u32; 2]), FormatError> {
    let decoded = decode_webp_raw(bytes, limits, cancel)?;
    let dims = [decoded.width, decoded.height];
    if decoded.icc.is_empty() {
        let compact = CompactSrgb8::from_rgba8(dims, decoded.rgba, decoded.charge)?;
        Ok((ViewingPixels::Srgb8(compact), dims))
    } else {
        let raster = rgba8_to_raster(
            decoded.width,
            decoded.height,
            &decoded.rgba,
            &decoded.icc,
            "WebP 8-bit RGBA".into(),
            limits,
            cancel,
        )?;
        Ok((ViewingPixels::Integer(raster), dims))
    }
}

pub(crate) fn decode_webp_raster(
    bytes: &[u8],
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<Raster, FormatError> {
    let decoded = decode_webp_raw(bytes, limits, cancel)?;
    rgba8_to_raster(
        decoded.width,
        decoded.height,
        &decoded.rgba,
        &decoded.icc,
        "WebP 8-bit RGBA".into(),
        limits,
        cancel,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn encode_webp(
    tile: &LinearFrame,
    space: RgbSpace,
    quality: u8,
    lossless: bool,
    alpha: bool,
    matte: [f32; 3],
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<(limits::OwnedBuffer<u8>, String), FormatError> {
    if !lossless && !(1..=100).contains(&quality) {
        return Err(FormatError::InvalidData("WebP quality must be 1..=100"));
    }
    let channels = if alpha { 4 } else { 3 };
    let pixels = quantize_rgba8(tile, space, alpha, matte, limits, cancel)?;
    let raw_size = pixels.len();
    let cap = raw_size
        .checked_mul(2)
        .and_then(|n| n.checked_add(65_536))
        .ok_or(CoreError::SizeOverflow)?;
    limits.check_input(cap)?;
    limits.check_buffer(cap)?;
    let charge = limits.resources().cpu.reserve(cap)?;
    let _scratch = limits.resources().scratch.reserve(cap)?;
    let mut out = vec![0u8; cap];
    let mut written = 0usize;
    cancel.check()?;
    // SAFETY: pixels matches width*height*channels and out has capacity cap.
    status(NativeLibrary::Webp, unsafe {
        vy_webp_encode(
            pixels.as_ptr(),
            tile.width(),
            tile.height(),
            channels as u32,
            u32::from(quality),
            u32::from(lossless),
            out.as_mut_ptr(),
            cap,
            &mut written,
        )
    })?;
    if written > cap {
        return Err(FormatError::InvalidData("WebP output length"));
    }
    out.truncate(written);
    let mode = if lossless {
        "lossless".to_string()
    } else {
        format!("lossy quality {quality}")
    };
    let kind = if alpha {
        "RGBA8 straight"
    } else {
        "RGB8 matte"
    };
    Ok((
        owned(out, charge)?,
        format!("WebP {mode} {kind}; {space:?}; metadata removed"),
    ))
}

// ---------------------------------------------------------------------------
// BMP (pure Rust: 1/4/8/16/24/32-bit BI_RGB, BI_RLE4/8, BI_BITFIELDS)
// ---------------------------------------------------------------------------

fn mask_shift_and_bits(mask: u32) -> (u32, u32) {
    if mask == 0 {
        return (0, 0);
    }
    let shift = mask.trailing_zeros();
    let shifted = mask >> shift;
    let bits = shifted.trailing_ones();
    (shift, bits)
}

fn extract_masked_u8(pixel: u32, mask: u32, shift: u32, bits: u32) -> u8 {
    if mask == 0 || bits == 0 {
        return 0;
    }
    let v = (pixel & mask) >> shift;
    let max = (1u64 << bits) - 1;
    ((u64::from(v) * 255 + max / 2) / max).min(255) as u8
}

fn decode_bmp_rgba8(
    bytes: &[u8],
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<(u32, u32, Vec<u8>, limits::Reservation), FormatError> {
    cancel.check()?;
    let _permit = limits.resources().decode.acquire_cancel(cancel)?;
    if bytes.len() < 26 || &bytes[0..2] != b"BM" {
        return Err(FormatError::InvalidData("BMP header"));
    }
    let pixel_offset = u32::from_le_bytes(bytes[10..14].try_into().unwrap()) as usize;
    let dib_size = u32::from_le_bytes(bytes[14..18].try_into().unwrap()) as usize;
    if pixel_offset > bytes.len() || dib_size < 12 || 14 + dib_size > bytes.len() {
        return Err(FormatError::InvalidData("BMP DIB header bounds"));
    }

    let (w, h, top_down, bpp, compression, colors_used, masks, palette_offset, palette_entry_size) =
        if dib_size == 12 {
            // BITMAPCOREHEADER
            let w = u32::from(u16::from_le_bytes(bytes[18..20].try_into().unwrap()));
            let h = u32::from(u16::from_le_bytes(bytes[20..22].try_into().unwrap()));
            let planes = u16::from_le_bytes(bytes[22..24].try_into().unwrap());
            let bpp = u16::from_le_bytes(bytes[24..26].try_into().unwrap());
            if planes != 1 {
                return Err(FormatError::InvalidData("BMP plane count"));
            }
            (w, h, false, bpp, 0u32, 0u32, None, 14 + dib_size, 3usize)
        } else {
            if dib_size < 40 {
                return Err(FormatError::Unsupported("unsupported BMP DIB header size"));
            }
            let w_i = i32::from_le_bytes(bytes[18..22].try_into().unwrap());
            let h_i = i32::from_le_bytes(bytes[22..26].try_into().unwrap());
            let planes = u16::from_le_bytes(bytes[26..28].try_into().unwrap());
            let bpp = u16::from_le_bytes(bytes[28..30].try_into().unwrap());
            let compression = u32::from_le_bytes(bytes[30..34].try_into().unwrap());
            let colors_used = u32::from_le_bytes(bytes[46..50].try_into().unwrap());
            if w_i <= 0 || h_i == 0 || h_i == i32::MIN || planes != 1 {
                return Err(FormatError::InvalidData("BMP dimensions or planes"));
            }
            let masks = if compression == 3 || compression == 6 {
                let mask_start = 54usize;
                let mask_count = if compression == 6 || dib_size >= 56 {
                    4
                } else {
                    3
                };
                if mask_start + mask_count * 4 > bytes.len() {
                    return Err(FormatError::InvalidData("BMP bitfields masks"));
                }
                let r = u32::from_le_bytes(bytes[mask_start..mask_start + 4].try_into().unwrap());
                let g =
                    u32::from_le_bytes(bytes[mask_start + 4..mask_start + 8].try_into().unwrap());
                let b =
                    u32::from_le_bytes(bytes[mask_start + 8..mask_start + 12].try_into().unwrap());
                let a = if mask_count == 4 {
                    u32::from_le_bytes(bytes[mask_start + 12..mask_start + 16].try_into().unwrap())
                } else {
                    0
                };
                Some([r, g, b, a])
            } else {
                None
            };
            (
                w_i as u32,
                h_i.unsigned_abs(),
                h_i < 0,
                bpp,
                compression,
                colors_used,
                masks,
                14 + dib_size,
                4usize,
            )
        };

    if w == 0 || h == 0 {
        return Err(FormatError::InvalidData("BMP zero dimensions"));
    }
    let out_bytes = limits.image_bytes(w, h, 4, 1)?;
    let charge = limits.resources().cpu.reserve(out_bytes)?;
    let mut rgba = vec![0u8; out_bytes];
    let pixel_data = &bytes[pixel_offset..];

    let read_palette = |bpp: u16| -> Result<Vec<[u8; 4]>, FormatError> {
        let default_count = 1usize << bpp;
        let count = if colors_used > 0 {
            (colors_used as usize).min(default_count)
        } else {
            default_count
        };
        let mut pal = Vec::with_capacity(count);
        for i in 0..count {
            let at = palette_offset + i * palette_entry_size;
            if at + 3 > bytes.len() {
                break;
            }
            pal.push([bytes[at + 2], bytes[at + 1], bytes[at], 255]);
        }
        if pal.is_empty() {
            return Err(FormatError::InvalidData("BMP missing palette"));
        }
        Ok(pal)
    };

    match compression {
        0 | 3 | 6 => {
            if !matches!(bpp, 1 | 4 | 8 | 16 | 24 | 32) {
                return Err(FormatError::Unsupported("unsupported BMP bit depth"));
            }
            let row_bits = (w as usize)
                .checked_mul(usize::from(bpp))
                .ok_or(CoreError::SizeOverflow)?;
            let row_stride = row_bits.checked_add(31).ok_or(CoreError::SizeOverflow)? / 32 * 4;
            let needed = row_stride
                .checked_mul(h as usize)
                .ok_or(CoreError::SizeOverflow)?;
            if needed > pixel_data.len() {
                return Err(FormatError::InvalidData("BMP truncated pixel data"));
            }
            let palette = if bpp <= 8 {
                Some(read_palette(bpp)?)
            } else {
                None
            };
            let [rm, gm, bm, am] = masks.unwrap_or(if bpp == 16 {
                [0x7c00, 0x03e0, 0x001f, 0]
            } else {
                [0x00ff_0000, 0x0000_ff00, 0x0000_00ff, 0xff00_0000]
            });
            let (rs, rb) = mask_shift_and_bits(rm);
            let (gs, gb) = mask_shift_and_bits(gm);
            let (bs, bb) = mask_shift_and_bits(bm);
            let (as_, ab) = mask_shift_and_bits(am);
            let mut any_nonzero_alpha = false;

            for src_y in 0..h as usize {
                cancel.check()?;
                let dst_y = if top_down {
                    src_y
                } else {
                    h as usize - 1 - src_y
                };
                let src_row = &pixel_data[src_y * row_stride..(src_y + 1) * row_stride];
                let dst_row = &mut rgba[dst_y * w as usize * 4..(dst_y + 1) * w as usize * 4];
                match bpp {
                    1 => {
                        let pal = palette.as_ref().unwrap();
                        for x in 0..w as usize {
                            let idx = usize::from((src_row[x / 8] >> (7 - (x % 8))) & 1);
                            let c = pal.get(idx).copied().unwrap_or([0, 0, 0, 255]);
                            dst_row[x * 4..x * 4 + 4].copy_from_slice(&c);
                        }
                    }
                    4 => {
                        let pal = palette.as_ref().unwrap();
                        for x in 0..w as usize {
                            let byte = src_row[x / 2];
                            let idx = usize::from(if x % 2 == 0 { byte >> 4 } else { byte & 0x0f });
                            let c = pal.get(idx).copied().unwrap_or([0, 0, 0, 255]);
                            dst_row[x * 4..x * 4 + 4].copy_from_slice(&c);
                        }
                    }
                    8 => {
                        let pal = palette.as_ref().unwrap();
                        for x in 0..w as usize {
                            let c = pal
                                .get(usize::from(src_row[x]))
                                .copied()
                                .unwrap_or([0, 0, 0, 255]);
                            dst_row[x * 4..x * 4 + 4].copy_from_slice(&c);
                        }
                    }
                    16 => {
                        for x in 0..w as usize {
                            let v =
                                u32::from(u16::from_le_bytes([src_row[x * 2], src_row[x * 2 + 1]]));
                            let a = if am != 0 {
                                let av = extract_masked_u8(v, am, as_, ab);
                                if av != 0 {
                                    any_nonzero_alpha = true;
                                }
                                av
                            } else {
                                255
                            };
                            dst_row[x * 4] = extract_masked_u8(v, rm, rs, rb);
                            dst_row[x * 4 + 1] = extract_masked_u8(v, gm, gs, gb);
                            dst_row[x * 4 + 2] = extract_masked_u8(v, bm, bs, bb);
                            dst_row[x * 4 + 3] = a;
                        }
                    }
                    24 => {
                        for x in 0..w as usize {
                            dst_row[x * 4] = src_row[x * 3 + 2];
                            dst_row[x * 4 + 1] = src_row[x * 3 + 1];
                            dst_row[x * 4 + 2] = src_row[x * 3];
                            dst_row[x * 4 + 3] = 255;
                        }
                    }
                    32 => {
                        for x in 0..w as usize {
                            let v = u32::from_le_bytes([
                                src_row[x * 4],
                                src_row[x * 4 + 1],
                                src_row[x * 4 + 2],
                                src_row[x * 4 + 3],
                            ]);
                            let a = if am != 0 {
                                let av = extract_masked_u8(v, am, as_, ab);
                                if av != 0 {
                                    any_nonzero_alpha = true;
                                }
                                av
                            } else {
                                255
                            };
                            dst_row[x * 4] = extract_masked_u8(v, rm, rs, rb);
                            dst_row[x * 4 + 1] = extract_masked_u8(v, gm, gs, gb);
                            dst_row[x * 4 + 2] = extract_masked_u8(v, bm, bs, bb);
                            dst_row[x * 4 + 3] = a;
                        }
                    }
                    _ => unreachable!(),
                }
            }
            // Classic 32-bit BI_RGB BGRX BMPs store 0 in the unused X byte.
            if bpp == 32 && compression == 0 && !any_nonzero_alpha {
                for px in rgba.chunks_exact_mut(4) {
                    px[3] = 255;
                }
            }
        }
        1 | 2 => {
            // BI_RLE8 (1) and BI_RLE4 (2)
            if (compression == 1 && bpp != 8) || (compression == 2 && bpp != 4) {
                return Err(FormatError::InvalidData("BMP RLE bit depth mismatch"));
            }
            let pal = read_palette(bpp)?;
            for px in rgba.chunks_exact_mut(4) {
                px[3] = 255;
            }
            let mut x = 0usize;
            let mut y = 0usize;
            let mut i = 0usize;
            let put = |rgba: &mut [u8], px: usize, py: usize, idx: u8| {
                if px < w as usize && py < h as usize {
                    let dst_y = if top_down { py } else { h as usize - 1 - py };
                    let at = (dst_y * w as usize + px) * 4;
                    let c = pal.get(usize::from(idx)).copied().unwrap_or([0, 0, 0, 255]);
                    rgba[at..at + 4].copy_from_slice(&c);
                }
            };
            while i + 1 < pixel_data.len() && y < h as usize {
                cancel.check()?;
                let count = pixel_data[i];
                let val = pixel_data[i + 1];
                i += 2;
                if count > 0 {
                    for k in 0..usize::from(count) {
                        let idx = if compression == 1 {
                            val
                        } else if k % 2 == 0 {
                            val >> 4
                        } else {
                            val & 0x0f
                        };
                        put(&mut rgba, x, y, idx);
                        x += 1;
                    }
                } else {
                    match val {
                        0 => {
                            x = 0;
                            y += 1;
                        }
                        1 => break,
                        2 => {
                            if i + 1 >= pixel_data.len() {
                                break;
                            }
                            x = x.saturating_add(usize::from(pixel_data[i]));
                            y = y.saturating_add(usize::from(pixel_data[i + 1]));
                            i += 2;
                        }
                        n => {
                            let n = usize::from(n);
                            if compression == 1 {
                                if i + n > pixel_data.len() {
                                    return Err(FormatError::InvalidData("BMP RLE8 truncated"));
                                }
                                for k in 0..n {
                                    put(&mut rgba, x, y, pixel_data[i + k]);
                                    x += 1;
                                }
                                i += n + (n % 2);
                            } else {
                                let byte_count = n.div_ceil(2);
                                if i + byte_count > pixel_data.len() {
                                    return Err(FormatError::InvalidData("BMP RLE4 truncated"));
                                }
                                for k in 0..n {
                                    let b = pixel_data[i + k / 2];
                                    let idx = if k % 2 == 0 { b >> 4 } else { b & 0x0f };
                                    put(&mut rgba, x, y, idx);
                                    x += 1;
                                }
                                i += byte_count + (byte_count % 2);
                            }
                        }
                    }
                }
            }
        }
        _ => return Err(FormatError::Unsupported("unsupported BMP compression")),
    }
    Ok((w, h, rgba, charge))
}

pub(crate) fn decode_bmp_viewing(
    bytes: &[u8],
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<(ViewingPixels, [u32; 2]), FormatError> {
    let (w, h, rgba, charge) = decode_bmp_rgba8(bytes, limits, cancel)?;
    let compact = CompactSrgb8::from_rgba8([w, h], rgba, charge)?;
    Ok((ViewingPixels::Srgb8(compact), [w, h]))
}

pub(crate) fn decode_bmp_raster(
    bytes: &[u8],
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<Raster, FormatError> {
    let (w, h, rgba, _charge) = decode_bmp_rgba8(bytes, limits, cancel)?;
    rgba8_to_raster(w, h, &rgba, &[], "BMP 8-bit sRGB".into(), limits, cancel)
}

pub(crate) fn encode_bmp(
    tile: &LinearFrame,
    space: RgbSpace,
    alpha: bool,
    matte: [f32; 3],
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<(limits::OwnedBuffer<u8>, String), FormatError> {
    let w = tile.width();
    let h = tile.height();
    let pixels = quantize_rgba8(tile, space, alpha, matte, limits, cancel)?;
    let (dib_size, bpp, row_stride): (u32, u16, usize) = if alpha {
        let stride = (w as usize).checked_mul(4).ok_or(CoreError::SizeOverflow)?;
        (108, 32, stride)
    } else {
        let raw = (w as usize).checked_mul(3).ok_or(CoreError::SizeOverflow)?;
        (40, 24, (raw + 3) & !3)
    };
    let pixel_offset = 14usize + dib_size as usize;
    let image_size = row_stride
        .checked_mul(h as usize)
        .ok_or(CoreError::SizeOverflow)?;
    let total_size = pixel_offset
        .checked_add(image_size)
        .ok_or(CoreError::SizeOverflow)?;
    let total_u32 = u32::try_from(total_size).map_err(|_| CoreError::SizeOverflow)?;
    let image_u32 = u32::try_from(image_size).map_err(|_| CoreError::SizeOverflow)?;
    limits.check_input(total_size)?;
    limits.check_buffer(total_size)?;
    let charge = limits.resources().cpu.reserve(total_size)?;
    let mut out = Vec::with_capacity(total_size);
    // BITMAPFILEHEADER (14 bytes)
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&total_u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(pixel_offset as u32).to_le_bytes());
    // DIB Header
    out.extend_from_slice(&dib_size.to_le_bytes());
    out.extend_from_slice(&(w as i32).to_le_bytes());
    out.extend_from_slice(&(h as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // planes
    out.extend_from_slice(&bpp.to_le_bytes());
    out.extend_from_slice(&(if alpha { 3u32 } else { 0u32 }).to_le_bytes()); // BI_BITFIELDS or BI_RGB
    out.extend_from_slice(&image_u32.to_le_bytes());
    out.extend_from_slice(&2835i32.to_le_bytes()); // 72 DPI X
    out.extend_from_slice(&2835i32.to_le_bytes()); // 72 DPI Y
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    if alpha {
        // BITMAPV4HEADER extension (68 bytes): RGBA masks + LCS_sRGB + endpoints/gamma zeros
        out.extend_from_slice(&0x00ff_0000u32.to_le_bytes()); // R
        out.extend_from_slice(&0x0000_ff00u32.to_le_bytes()); // G
        out.extend_from_slice(&0x0000_00ffu32.to_le_bytes()); // B
        out.extend_from_slice(&0xff00_0000u32.to_le_bytes()); // A
        out.extend_from_slice(b"BGRs"); // LCS_sRGB
        out.resize(pixel_offset, 0);
    }
    let ch = if alpha { 4 } else { 3 };
    let pad = row_stride - w as usize * ch;
    // Bottom-up rows
    for y in (0..h as usize).rev() {
        cancel.check()?;
        let row = &pixels[y * w as usize * ch..(y + 1) * w as usize * ch];
        if alpha {
            for px in row.chunks_exact(4) {
                out.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
            }
        } else {
            for px in row.chunks_exact(3) {
                out.extend_from_slice(&[px[2], px[1], px[0]]);
            }
            out.resize(out.len() + pad, 0);
        }
    }
    let kind = if alpha {
        "32-bit BGRA V4"
    } else {
        "24-bit BGR matte"
    };
    Ok((
        owned(out, charge)?,
        format!("BMP {kind}; {space:?}; metadata removed"),
    ))
}

// ---------------------------------------------------------------------------
// GIF (still image = first frame via `gif` crate)
// ---------------------------------------------------------------------------

fn decode_gif_rgba8(
    bytes: &[u8],
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<(u32, u32, Vec<u8>, limits::Reservation), FormatError> {
    cancel.check()?;
    let _permit = limits.resources().decode.acquire_cancel(cancel)?;
    let mut opts = gif::DecodeOptions::new();
    opts.set_color_output(gif::ColorOutput::RGBA);
    opts.check_frame_consistency(true);
    let mut decoder = opts
        .read_info(Cursor::new(bytes))
        .map_err(|_| FormatError::InvalidData("GIF header"))?;
    let w = u32::from(decoder.width());
    let h = u32::from(decoder.height());
    if w == 0 || h == 0 {
        return Err(FormatError::InvalidData("GIF zero dimensions"));
    }
    let out_bytes = limits.image_bytes(w, h, 4, 1)?;
    let _scratch = limits.resources().scratch.reserve(out_bytes)?;
    let charge = limits.resources().cpu.reserve(out_bytes)?;
    cancel.check()?;
    let frame = decoder
        .read_next_frame()
        .map_err(|_| FormatError::InvalidData("GIF first frame decode"))?
        .ok_or(FormatError::InvalidData("GIF contains no frames"))?;
    let mut canvas = vec![0u8; out_bytes];
    let fw = usize::from(frame.width);
    let fh = usize::from(frame.height);
    let fx = usize::from(frame.left);
    let fy = usize::from(frame.top);
    let expected = fw
        .checked_mul(fh)
        .and_then(|n| n.checked_mul(4))
        .ok_or(CoreError::SizeOverflow)?;
    if frame.buffer.len() < expected {
        return Err(FormatError::InvalidData("GIF frame buffer truncated"));
    }
    for row in 0..fh {
        cancel.check()?;
        let dy = fy + row;
        if dy >= h as usize {
            break;
        }
        let max_cols = (w as usize).saturating_sub(fx).min(fw);
        let src_start = row * fw * 4;
        let dst_start = (dy * w as usize + fx) * 4;
        canvas[dst_start..dst_start + max_cols * 4]
            .copy_from_slice(&frame.buffer[src_start..src_start + max_cols * 4]);
    }
    Ok((w, h, canvas, charge))
}

pub(crate) fn decode_gif_viewing(
    bytes: &[u8],
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<(ViewingPixels, [u32; 2]), FormatError> {
    let (w, h, rgba, charge) = decode_gif_rgba8(bytes, limits, cancel)?;
    let compact = CompactSrgb8::from_rgba8([w, h], rgba, charge)?;
    Ok((ViewingPixels::Srgb8(compact), [w, h]))
}

pub(crate) fn decode_gif_raster(
    bytes: &[u8],
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<Raster, FormatError> {
    let (w, h, rgba, _charge) = decode_gif_rgba8(bytes, limits, cancel)?;
    rgba8_to_raster(
        w,
        h,
        &rgba,
        &[],
        "GIF first frame 8-bit sRGB".into(),
        limits,
        cancel,
    )
}

pub(crate) fn encode_gif(
    tile: &LinearFrame,
    space: RgbSpace,
    matte: [f32; 3],
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<(limits::OwnedBuffer<u8>, String), FormatError> {
    let w = u16::try_from(tile.width())
        .map_err(|_| FormatError::Unsupported("GIF dimensions must fit in 16-bit (<= 65535)"))?;
    let h = u16::try_from(tile.height())
        .map_err(|_| FormatError::Unsupported("GIF dimensions must fit in 16-bit (<= 65535)"))?;
    if matte
        .iter()
        .any(|v| !v.is_finite() || !(0.0..=1.0).contains(v))
    {
        return Err(FormatError::InvalidData(
            "finite SDR linear Rec2020 matte required",
        ));
    }
    let size = limits.image_bytes(tile.width(), tile.height(), 4, 1)?;
    let _scratch = limits.resources().scratch.reserve(size * 2)?;
    let mut rgba = Vec::with_capacity(size);
    for row in tile.pixels().chunks(tile.width() as usize * 4) {
        cancel.check()?;
        for p in row.chunks_exact(4) {
            if p[3] < 0.5 {
                rgba.extend_from_slice(&[0, 0, 0, 0]);
            } else {
                let rgb = std::array::from_fn(|c| p[c] * p[3] + matte[c] * (1.0 - p[3]));
                for v in from_working(rgb, space) {
                    rgba.push((v.clamp(0.0, 1.0) * 255.0).round_ties_even() as u8);
                }
                rgba.push(255);
            }
        }
    }
    cancel.check()?;
    let frame = gif::Frame::from_rgba_speed(w, h, &mut rgba, 10);
    let mut out = Vec::new();
    {
        let mut encoder = gif::Encoder::new(&mut out, w, h, &[])
            .map_err(|_| FormatError::InvalidData("GIF encoder init"))?;
        encoder
            .write_frame(&frame)
            .map_err(|_| FormatError::InvalidData("GIF frame encode"))?;
    }
    out.shrink_to_fit();
    limits.check_input(out.len())?;
    limits.check_buffer(out.capacity())?;
    let charge = limits.resources().cpu.reserve(out.capacity())?;
    Ok((
        owned(out, charge)?,
        format!("GIF89a single frame 256-colour palette; {space:?}; metadata removed"),
    ))
}

// ---------------------------------------------------------------------------
// JPEG XL (decode via `jxl-oxide`, modular lossless encode via `zune-jpegxl`)
// ---------------------------------------------------------------------------

struct DecodedJxl {
    width: u32,
    height: u32,
    pixel_format: jxl_oxide::PixelFormat,
    fb: jxl_oxide::FrameBuffer,
    icc: Vec<u8>,
    cicp: Option<[u8; 4]>,
}

fn decode_jxl_framebuffer(
    bytes: &[u8],
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<DecodedJxl, FormatError> {
    cancel.check()?;
    let _permit = limits.resources().decode.acquire_cancel(cancel)?;
    let image = jxl_oxide::JxlImage::builder()
        .read(Cursor::new(bytes))
        .map_err(|_| FormatError::InvalidData("JPEG XL header"))?;
    let w = image.width();
    let h = image.height();
    if w == 0 || h == 0 {
        return Err(FormatError::InvalidData("JPEG XL zero dimensions"));
    }
    let f32_bytes = limits.image_bytes(w, h, 4, 4)?;
    let _scratch = limits.resources().scratch.reserve(f32_bytes)?;
    let pixel_format = image.pixel_format();
    let icc = image.rendered_icc();
    let cicp = image.rendered_cicp();
    cancel.check()?;
    let render = image
        .render_frame(0)
        .map_err(|_| FormatError::InvalidData("JPEG XL frame decode"))?;
    cancel.check()?;
    let fb = render.image_all_channels();
    Ok(DecodedJxl {
        width: w,
        height: h,
        pixel_format,
        fb,
        icc,
        cicp,
    })
}

fn jxl_pixel_to_rgba(
    pixel_format: jxl_oxide::PixelFormat,
    px: &[f32],
) -> Result<[f32; 4], FormatError> {
    use jxl_oxide::PixelFormat;
    match pixel_format {
        PixelFormat::Gray => Ok([px[0], px[0], px[0], 1.0]),
        PixelFormat::Graya => Ok([px[0], px[0], px[0], px[1]]),
        PixelFormat::Rgb => Ok([px[0], px[1], px[2], 1.0]),
        PixelFormat::Rgba => Ok([px[0], px[1], px[2], px[3]]),
        PixelFormat::Cmyk | PixelFormat::Cmyka => {
            Err(FormatError::Unsupported("CMYK JPEG XL is not supported"))
        }
    }
}

fn jxl_is_srgb(cicp: Option<[u8; 4]>, icc: &[u8]) -> bool {
    matches!(cicp, Some([1, 13, 0, 1])) || (cicp.is_none() && icc.is_empty())
}

pub(crate) fn decode_jxl_viewing(
    bytes: &[u8],
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<(ViewingPixels, [u32; 2]), FormatError> {
    let decoded = decode_jxl_framebuffer(bytes, limits, cancel)?;
    let dims = [decoded.width, decoded.height];
    let ch = decoded.fb.channels();
    let buf = decoded.fb.buf();
    if jxl_is_srgb(decoded.cicp, &decoded.icc) {
        let out_bytes = limits.image_bytes(decoded.width, decoded.height, 4, 1)?;
        let charge = limits.resources().cpu.reserve(out_bytes)?;
        let mut rgba = Vec::with_capacity(out_bytes);
        for row in buf.chunks_exact(decoded.width as usize * ch) {
            cancel.check()?;
            for px in row.chunks_exact(ch) {
                let p = jxl_pixel_to_rgba(decoded.pixel_format, px)?;
                for v in p {
                    rgba.push((v.clamp(0.0, 1.0) * 255.0).round_ties_even() as u8);
                }
            }
        }
        let compact = CompactSrgb8::from_rgba8(dims, rgba, charge)?;
        Ok((ViewingPixels::Srgb8(compact), dims))
    } else {
        let raster = jxl_fb_to_raster(&decoded, limits, cancel)?;
        Ok((ViewingPixels::Integer(raster), dims))
    }
}

fn jxl_fb_to_raster(
    decoded: &DecodedJxl,
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<Raster, FormatError> {
    let size16 = limits.image_bytes(decoded.width, decoded.height, 4, 2)?;
    let charge = limits.resources().cpu.reserve(size16)?;
    let ch = decoded.fb.channels();
    let buf = decoded.fb.buf();
    let mut samples = Vec::with_capacity(size16 / 2);
    for row in buf.chunks_exact(decoded.width as usize * ch) {
        cancel.check()?;
        for px in row.chunks_exact(ch) {
            let p = jxl_pixel_to_rgba(decoded.pixel_format, px)?;
            for v in p {
                samples.push((v.clamp(0.0, 1.0) * 65535.0).round_ties_even() as u16);
            }
        }
    }
    let srgb = jxl_is_srgb(decoded.cicp, &decoded.icc);
    let profile = if srgb {
        copy_profile(&[], limits)?
    } else {
        copy_profile(&decoded.icc, limits)?
    };
    Ok(Raster {
        width: decoded.width,
        height: decoded.height,
        samples: owned(samples, charge)?,
        profile,
        eight_bit: false,
        gray: decoded.pixel_format.is_grayscale(),
        orientation: 1,
        associated: false,
        declared_srgb: srgb,
        other_colour: false,
        detail: "JPEG XL first frame".into(),
    })
}

pub(crate) fn decode_jxl_raster(
    bytes: &[u8],
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<Raster, FormatError> {
    let decoded = decode_jxl_framebuffer(bytes, limits, cancel)?;
    jxl_fb_to_raster(&decoded, limits, cancel)
}

pub(crate) fn encode_jxl(
    tile: &LinearFrame,
    space: RgbSpace,
    depth: RasterDepth,
    alpha: bool,
    matte: [f32; 3],
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<(limits::OwnedBuffer<u8>, String), FormatError> {
    use zune_core::{
        bit_depth::BitDepth,
        colorspace::{ColorCharacteristics, ColorPrimaries, ColorSpace, SingleColorPrimary},
        options::EncoderOptions,
    };
    if matte
        .iter()
        .any(|v| !v.is_finite() || !(0.0..=1.0).contains(v))
    {
        return Err(FormatError::InvalidData(
            "finite SDR linear Rec2020 matte required",
        ));
    }
    let channels = if alpha { 4 } else { 3 };
    let bps = if depth.bits() == 16 { 2 } else { 1 };
    let raw_size = limits.image_bytes(tile.width(), tile.height(), channels, bps)?;
    let _scratch = limits.resources().scratch.reserve(raw_size * 2)?;
    let mut raw = Vec::with_capacity(raw_size);
    let max = if depth.bits() == 16 { 65535.0 } else { 255.0 };
    for row in tile.pixels().chunks(tile.width() as usize * 4) {
        cancel.check()?;
        for p in row.chunks_exact(4) {
            let mut rgb = [p[0], p[1], p[2]];
            if !alpha {
                rgb = std::array::from_fn(|c| rgb[c] * p[3] + matte[c] * (1.0 - p[3]));
            }
            for v in from_working(rgb, space) {
                let q = (v.clamp(0.0, 1.0) * max).round_ties_even();
                if depth.bits() == 16 {
                    raw.extend_from_slice(&(q as u16).to_ne_bytes());
                } else {
                    raw.push(q as u8);
                }
            }
            if alpha {
                let a = (p[3].clamp(0.0, 1.0) * max).round_ties_even();
                if depth.bits() == 16 {
                    raw.extend_from_slice(&(a as u16).to_ne_bytes());
                } else {
                    raw.push(a as u8);
                }
            }
        }
    }
    cancel.check()?;
    let cs = if alpha {
        ColorSpace::RGBA
    } else {
        ColorSpace::RGB
    };
    let bd = if depth.bits() == 16 {
        BitDepth::Sixteen
    } else {
        BitDepth::Eight
    };
    let opts = EncoderOptions::new(tile.width() as usize, tile.height() as usize, cs, bd);
    let mut encoder = zune_jpegxl::JxlSimpleEncoder::new(&raw, opts);
    match space {
        RgbSpace::Srgb => {
            encoder.set_color_characteristics(ColorCharacteristics::sRGB);
        }
        RgbSpace::LinearRec709 => {
            encoder.set_color_characteristics(ColorCharacteristics::Linear);
        }
        RgbSpace::LinearRec2020 => {
            encoder.set_color_primaries(ColorPrimaries {
                red: SingleColorPrimary {
                    x: 0.708,
                    y: 0.292,
                    z: 0.0,
                },
                green: SingleColorPrimary {
                    x: 0.170,
                    y: 0.797,
                    z: 0.0,
                },
                blue: SingleColorPrimary {
                    x: 0.131,
                    y: 0.046,
                    z: 0.0,
                },
                white_point: SingleColorPrimary {
                    x: 0.3127,
                    y: 0.3290,
                    z: 0.0,
                },
            });
            encoder.set_color_characteristics(ColorCharacteristics::Linear);
        }
    }
    let mut out = Vec::new();
    encoder
        .encode(&mut out)
        .map_err(|_| FormatError::InvalidData("JPEG XL encode"))?;
    out.shrink_to_fit();
    limits.check_input(out.len())?;
    limits.check_buffer(out.capacity())?;
    let charge = limits.resources().cpu.reserve(out.capacity())?;
    let kind = if alpha { "RGBA" } else { "RGB matte" };
    Ok((
        owned(out, charge)?,
        format!(
            "JPEG XL modular lossless {}-bit {kind}; {space:?}; metadata removed",
            depth.bits()
        ),
    ))
}

// ---------------------------------------------------------------------------
// SVG (pure Rust rasterization via `resvg`)
// ---------------------------------------------------------------------------

fn svg_fontdb() -> Arc<resvg::usvg::fontdb::Database> {
    static FONTDB: OnceLock<Arc<resvg::usvg::fontdb::Database>> = OnceLock::new();
    Arc::clone(FONTDB.get_or_init(|| {
        let mut db = resvg::usvg::fontdb::Database::new();
        db.load_system_fonts();
        Arc::new(db)
    }))
}

fn unpremultiply_rgba8(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    for px in data.chunks_exact(4) {
        let a = px[3];
        if a == 0 {
            out.extend_from_slice(&[0, 0, 0, 0]);
        } else if a == 255 {
            out.extend_from_slice(px);
        } else {
            let a16 = u16::from(a);
            let half = a16 / 2;
            let r = ((u16::from(px[0]) * 255 + half) / a16).min(255) as u8;
            let g = ((u16::from(px[1]) * 255 + half) / a16).min(255) as u8;
            let b = ((u16::from(px[2]) * 255 + half) / a16).min(255) as u8;
            out.extend_from_slice(&[r, g, b, a]);
        }
    }
    out
}

struct DecodedSvg {
    source_dims: [u32; 2],
    width: u32,
    height: u32,
    rgba: Vec<u8>,
    charge: limits::Reservation,
}

fn decode_svg_rgba8(
    bytes: &[u8],
    fit_edge: Option<u32>,
    allow_upscale: bool,
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<DecodedSvg, FormatError> {
    cancel.check()?;
    let _permit = limits.resources().decode.acquire_cancel(cancel)?;
    let opts = resvg::usvg::Options {
        fontdb: svg_fontdb(),
        resources_dir: None,
        ..resvg::usvg::Options::default()
    };
    let tree = resvg::usvg::Tree::from_data(bytes, &opts)
        .map_err(|_| FormatError::InvalidData("SVG parse"))?;
    let size = tree.size();
    let sw = size.width();
    let sh = size.height();
    if !sw.is_finite() || !sh.is_finite() || sw <= 0.0 || sh <= 0.0 {
        return Err(FormatError::InvalidData("SVG zero dimensions"));
    }
    let nat_scale = (SVG_MAX_EDGE as f32 / sw.max(sh)).min(1.0);
    let nat_w = ((sw * nat_scale).ceil() as u32).clamp(1, SVG_MAX_EDGE);
    let nat_h = ((sh * nat_scale).ceil() as u32).clamp(1, SVG_MAX_EDGE);
    let (rw, rh) = if let Some(edge) = fit_edge {
        let target_edge = edge.clamp(1, SVG_MAX_EDGE);
        let max_side = sw.max(sh);
        if max_side > target_edge as f32 || allow_upscale {
            let capped = if allow_upscale && max_side < target_edge as f32 {
                target_edge.min(512)
            } else {
                target_edge
            };
            let scale = capped as f32 / max_side;
            (
                ((sw * scale).round() as u32).clamp(1, capped),
                ((sh * scale).round() as u32).clamp(1, capped),
            )
        } else {
            (nat_w, nat_h)
        }
    } else {
        (nat_w, nat_h)
    };
    let out_bytes = limits.image_bytes(rw, rh, 4, 1)?;
    let _scratch = limits.resources().scratch.reserve(out_bytes)?;
    let charge = limits.resources().cpu.reserve(out_bytes)?;
    cancel.check()?;
    let mut pixmap = resvg::tiny_skia::Pixmap::new(rw, rh)
        .ok_or(CoreError::ResourceLimit(LimitKind::BufferBytes))?;
    let transform = resvg::tiny_skia::Transform::from_scale(rw as f32 / sw, rh as f32 / sh);
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    cancel.check()?;
    let rgba = unpremultiply_rgba8(pixmap.data());
    Ok(DecodedSvg {
        source_dims: [nat_w, nat_h],
        width: rw,
        height: rh,
        rgba,
        charge,
    })
}

pub(crate) fn decode_svg_viewing(
    bytes: &[u8],
    fit_edge: Option<u32>,
    allow_upscale: bool,
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<(ViewingPixels, [u32; 2]), FormatError> {
    let decoded = decode_svg_rgba8(bytes, fit_edge, allow_upscale, limits, cancel)?;
    let compact = CompactSrgb8::from_rgba8(
        [decoded.width, decoded.height],
        decoded.rgba,
        decoded.charge,
    )?;
    Ok((ViewingPixels::Srgb8(compact), decoded.source_dims))
}

pub(crate) fn decode_svg_raster(
    bytes: &[u8],
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<Raster, FormatError> {
    let decoded = decode_svg_rgba8(bytes, None, false, limits, cancel)?;
    rgba8_to_raster(
        decoded.width,
        decoded.height,
        &decoded.rgba,
        &[],
        "SVG rasterized 8-bit sRGB".into(),
        limits,
        cancel,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lossless_webp(dimensions: [u32; 2], rgba: &[u8]) -> Vec<u8> {
        let mut bytes = vec![0; 4096];
        let mut written = 0;
        // SAFETY: the input is exactly width * height * 4 and the output is live.
        let code = unsafe {
            vy_webp_encode(
                rgba.as_ptr(),
                dimensions[0],
                dimensions[1],
                4,
                100,
                1,
                bytes.as_mut_ptr(),
                bytes.len(),
                &mut written,
            )
        };
        assert_eq!(code, 0);
        bytes.truncate(written);
        bytes
    }

    fn attach_icc(webp: &[u8], [width, height]: [u32; 2], profile: &[u8]) -> Vec<u8> {
        let mut bytes = b"RIFF\0\0\0\0WEBPVP8X\x0a\0\0\0\x30\0\0\0".to_vec();
        bytes.extend(&(width - 1).to_le_bytes()[..3]);
        bytes.extend(&(height - 1).to_le_bytes()[..3]);
        bytes.extend(b"ICCP");
        bytes.extend((profile.len() as u32).to_le_bytes());
        bytes.extend(profile);
        if !profile.len().is_multiple_of(2) {
            bytes.push(0);
        }
        bytes.extend(&webp[12..]);
        let length = (bytes.len() - 8) as u32;
        bytes[4..8].copy_from_slice(&length.to_le_bytes());
        bytes
    }

    #[test]
    fn webp_bgra_fit_preserves_opaque_translucent_scaled_and_profiled_colours() {
        let limits = ResourceLimits::default();
        let cancel = CancelToken::default();
        let source = [8, 4];
        let rgba: Vec<_> = (0..32)
            .flat_map(|i| {
                if i % 8 < 4 {
                    [220, 44, 10, 255]
                } else {
                    [20, 60, 200, 128]
                }
            })
            .collect();
        let bytes = lossless_webp(source, &rgba);
        let raster = decode_webp_raster(&bytes, &limits, &cancel).unwrap();
        assert_eq!(
            &raster.samples[..],
            &rgba.iter().map(|&v| u16::from(v) * 257).collect::<Vec<_>>()
        );
        let (native, original) = decode_webp_fit_bgra8(&bytes, 8, &limits, &cancel)
            .unwrap()
            .unwrap();
        assert_eq!(native.dimensions, source);
        assert_eq!(original, source);
        for (pixel, rgba) in native.bgra.chunks_exact(4).zip(rgba.chunks_exact(4)) {
            assert_eq!(pixel[3], rgba[3]);
            for c in 0..3 {
                let expected = ((u16::from(rgba[2 - c]) * u16::from(rgba[3]) + 127) / 255) as u8;
                assert!(pixel[c].abs_diff(expected) <= u8::from(rgba[3] != 255));
            }
        }
        let (scaled, original) = decode_webp_fit_bgra8(&bytes, 3, &limits, &cancel)
            .unwrap()
            .unwrap();
        assert_eq!(original, source);
        assert_eq!(scaled.dimensions, [3, 1]);
        assert_eq!(&scaled.bgra[..4], &native.bgra[..4]);
        assert_eq!(scaled.bgra[11], native.bgra[19]);
        for (scaled, full) in scaled.bgra[8..11].iter().zip(&native.bgra[16..19]) {
            assert!(scaled.abs_diff(*full) <= 1);
        }
        assert!((128..255).contains(&scaled.bgra[7]));

        let profile = crate::icc::rgb_profile(RgbSpace::LinearRec2020).unwrap();
        let bytes = attach_icc(&bytes, source, &profile);
        let raster = decode_webp_raster(&bytes, &limits, &cancel).unwrap();
        assert_eq!(&raster.profile[..], &profile[..]);
        let (tagged, _) = decode_webp_fit_bgra8(&bytes, 8, &limits, &cancel)
            .unwrap()
            .unwrap();
        let expected = crate::raster::pack_srgb8_fit(&raster, source, rgba.len(), &limits, &cancel)
            .unwrap()
            .unwrap();
        assert_ne!(tagged.bgra, native.bgra);
        for (pixel, rgba) in tagged.bgra.chunks_exact(4).zip(expected.chunks_exact(4)) {
            assert_eq!(pixel, [rgba[2], rgba[1], rgba[0], rgba[3]]);
        }
        let (scaled_tagged, _) = decode_webp_fit_bgra8(&bytes, 3, &limits, &cancel)
            .unwrap()
            .unwrap();
        assert_eq!(scaled_tagged.dimensions, [3, 1]);
        assert_eq!(&scaled_tagged.bgra[..4], &tagged.bgra[..4]);
        assert_eq!(scaled_tagged.bgra[11], tagged.bgra[19]);
        for (scaled, full) in scaled_tagged.bgra[8..11].iter().zip(&tagged.bgra[16..19]) {
            assert!(scaled.abs_diff(*full) <= 1);
        }
        assert_eq!(scaled_tagged.bgra[7], scaled.bgra[7]);
    }

    #[test]
    fn webp_bgra_fit_downscales_high_contrast_in_linear_light() {
        let limits = ResourceLimits::default();
        let cancel = CancelToken::default();
        // 2x2 black/white vertical stripes average to 0.5 linear (~188 sRGB), not 128 sRGB.
        let rgba = [
            0, 0, 0, 255, 255, 255, 255, 255, 0, 0, 0, 255, 255, 255, 255, 255,
        ];
        let bytes = lossless_webp([2, 2], &rgba);
        let (fit, source) = decode_webp_fit_bgra8(&bytes, 1, &limits, &cancel)
            .unwrap()
            .unwrap();
        assert_eq!(source, [2, 2]);
        assert_eq!(fit.dimensions, [1, 1]);
        let (viewing, _) = decode_webp_viewing(&bytes, &limits, &cancel).unwrap();
        let expected = match viewing {
            ViewingPixels::Srgb8(compact) => compact.pack_fit([1, 1], 4, &cancel).unwrap(),
            ViewingPixels::Integer(_) => unreachable!(),
        };
        assert_eq!(
            fit.bgra,
            [expected[2], expected[1], expected[0], expected[3]]
        );
        assert_eq!(fit.bgra, [188, 188, 188, 255]);
    }
}
