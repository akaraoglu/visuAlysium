//! Common integer rasters. Samples stay at 16 bits until the float colour step.
use crate::{import::ProfilePolicy, FormatError};
use std::io::{Cursor, Read};
use visualysium_core::*;

const METADATA_LIMIT: usize = 16 << 20;

pub(crate) struct Raster {
    pub width: u32,
    pub height: u32,
    pub samples: limits::OwnedBuffer<u16>,
    pub profile: limits::OwnedBuffer<u8>,
    pub eight_bit: bool,
    pub gray: bool,
    pub orientation: u32,
    pub associated: bool,
    pub declared_srgb: bool,
    pub other_colour: bool,
    pub detail: String,
}

pub(crate) enum ViewingPixels {
    Integer(Raster),
    Srgb8(CompactSrgb8),
}

pub(crate) struct CompactSrgb8 {
    pub dimensions: [u32; 2],
    channels: usize,
    pub samples: limits::OwnedBuffer<u8>,
}

fn owned<T>(
    values: Vec<T>,
    charge: limits::Reservation,
) -> Result<limits::OwnedBuffer<T>, FormatError> {
    Ok(limits::OwnedBuffer::new(values, charge)?)
}

pub(crate) fn copy_profile(
    profile: &[u8],
    limits: &ResourceLimits,
) -> Result<limits::OwnedBuffer<u8>, FormatError> {
    if profile.len() > METADATA_LIMIT {
        return Err(FormatError::InvalidData("ICC profile exceeds 16 MiB"));
    }
    limits.check_buffer(profile.len())?;
    let charge = limits.resources().cpu.reserve(profile.len())?;
    owned(profile.to_vec(), charge)
}

/// Interpret orientation and, for JPEG, the one ExifIFD ColorSpace tag. Never
/// follow thumbnail/GPS/interoperability graphs or additional directories.
pub(crate) fn orientation(exif: &[u8]) -> Result<u32, FormatError> {
    Ok(exif_info(exif)?.0)
}
fn exif_info(exif: &[u8]) -> Result<(u32, Option<u16>), FormatError> {
    let exif = exif.strip_prefix(b"Exif\0\0").unwrap_or(exif);
    let invalid = || FormatError::InvalidData("EXIF orientation framing");
    let little = match exif.get(..4) {
        Some(b"II*\0") => true,
        Some(b"MM\0*") => false,
        _ => return Err(invalid()),
    };
    let u16_at = |at: usize| -> Result<u16, FormatError> {
        let b = exif
            .get(at..at.checked_add(2).ok_or_else(invalid)?)
            .ok_or_else(invalid)?;
        Ok(if little {
            u16::from_le_bytes(b.try_into().unwrap())
        } else {
            u16::from_be_bytes(b.try_into().unwrap())
        })
    };
    let u32_at = |at: usize| -> Result<u32, FormatError> {
        let b = exif
            .get(at..at.checked_add(4).ok_or_else(invalid)?)
            .ok_or_else(invalid)?;
        Ok(if little {
            u32::from_le_bytes(b.try_into().unwrap())
        } else {
            u32::from_be_bytes(b.try_into().unwrap())
        })
    };
    let at = u32_at(4)? as usize;
    let n = u16_at(at)? as usize;
    let mut found = None;
    let mut colour_ifd = None;
    for i in 0..n {
        let tag = at.checked_add(2 + i * 12).ok_or_else(invalid)?;
        if exif.get(tag..tag + 12).is_none() {
            return Err(invalid());
        }
        if u16_at(tag)? == 274 {
            if found.is_some() || u16_at(tag + 2)? != 3 {
                return Err(invalid());
            }
            let count = &exif[tag + 4..tag + 8];
            if count != if little { &[1, 0, 0, 0] } else { &[0, 0, 0, 1] } {
                return Err(invalid());
            }
            let value = u16_at(tag + 8)? as u32;
            if !(1..=8).contains(&value) {
                return Err(invalid());
            }
            found = Some(value);
        }
        if u16_at(tag)? == 34665 {
            if colour_ifd.is_some() || u16_at(tag + 2)? != 4 || u32_at(tag + 4)? != 1 {
                return Err(invalid());
            }
            colour_ifd = Some(u32_at(tag + 8)? as usize);
        }
    }
    let mut colour = None;
    if let Some(at) = colour_ifd.filter(|at| *at != 0) {
        for i in 0..u16_at(at)? as usize {
            let tag = at.checked_add(2 + i * 12).ok_or_else(invalid)?;
            if exif.get(tag..tag + 12).is_none() {
                return Err(invalid());
            }
            if u16_at(tag)? == 40961 {
                if colour.is_some() || u16_at(tag + 2)? != 3 || u32_at(tag + 4)? != 1 {
                    return Err(invalid());
                }
                colour = Some(u16_at(tag + 8)?);
            }
        }
    }
    Ok((found.unwrap_or(1), colour))
}

/// A cancellation-aware borrowed reader also covers compressed PNG rows/chunks.
struct CheckedRead<'a> {
    input: Cursor<&'a [u8]>,
    cancel: &'a CancelToken,
}
impl Read for CheckedRead<'_> {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        self.cancel.check().map_err(std::io::Error::other)?;
        self.input.read(out)
    }
}
impl std::io::BufRead for CheckedRead<'_> {
    fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
        self.cancel.check().map_err(std::io::Error::other)?;
        self.input.fill_buf()
    }
    fn consume(&mut self, n: usize) {
        self.input.consume(n);
    }
}
impl std::io::Seek for CheckedRead<'_> {
    fn seek(&mut self, position: std::io::SeekFrom) -> std::io::Result<u64> {
        self.cancel.check().map_err(std::io::Error::other)?;
        self.input.seek(position)
    }
}

fn png_error(error: png::DecodingError, cancel: &CancelToken, detail: &'static str) -> FormatError {
    if let Err(cancelled) = cancel.check() {
        return cancelled.into();
    }
    if matches!(error, png::DecodingError::LimitsExceeded) {
        CoreError::ResourceLimit(LimitKind::BufferBytes).into()
    } else {
        FormatError::InvalidData(detail)
    }
}

pub(crate) fn decode_png(
    bytes: &[u8],
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<Raster, FormatError> {
    let ViewingPixels::Integer(raster) = decode_png_inner(bytes, false, limits, cancel)? else {
        unreachable!("PNG import requests integer raster");
    };
    Ok(raster)
}

pub(crate) fn decode_png_viewing(
    bytes: &[u8],
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<ViewingPixels, FormatError> {
    decode_png_inner(bytes, true, limits, cancel)
}

fn decode_png_inner(
    bytes: &[u8],
    compact: bool,
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<ViewingPixels, FormatError> {
    let _permit = limits.resources().decode.acquire_cancel(cancel)?;
    // IHDR dimensions are fixed before any decoder allocation or decompression.
    if bytes.get(12..16) != Some(b"IHDR")
        || bytes.get(8..12) != Some(&13u32.to_be_bytes())
        || bytes.len() < 33
    {
        return Err(FormatError::InvalidData("PNG IHDR"));
    }
    let width = u32::from_be_bytes(bytes[16..20].try_into().unwrap());
    let height = u32::from_be_bytes(bytes[20..24].try_into().unwrap());
    let size = limits.image_bytes(width, height, 4, 2)?;
    let declarations = preflight_png(bytes, cancel)?;
    // The pinned decoder unfilters/expands rows into our admitted output.
    // Bound its own metadata/row allocations separately from that full raster.
    let scratch_size = (width as usize)
        .checked_mul(64)
        .and_then(|n| n.checked_add(2 * METADATA_LIMIT + (1 << 20)))
        .ok_or(CoreError::SizeOverflow)?;
    let _scratch = limits.resources().scratch.reserve(scratch_size)?;
    let mut decoder = png::Decoder::new_with_limits(
        CheckedRead {
            input: Cursor::new(bytes),
            cancel,
        },
        png::Limits {
            bytes: scratch_size,
        },
    );
    decoder.set_ignore_text_chunk(true);
    decoder.set_transformations(png::Transformations::EXPAND);
    let mut reader = decoder
        .read_info()
        .map_err(|error| png_error(error, cancel, "PNG header/metadata"))?;
    if reader.info().animation_control.is_some() {
        return Err(FormatError::Unsupported("animated PNG"));
    }
    let gray = matches!(
        reader.info().color_type,
        png::ColorType::Grayscale | png::ColorType::GrayscaleAlpha
    );
    let output_size = reader.output_buffer_size().ok_or(CoreError::SizeOverflow)?;
    if output_size > size {
        return Err(FormatError::InvalidData("PNG decoded byte count"));
    }
    let decoded_charge = limits.resources().scratch.reserve(output_size)?;
    let mut decoded = vec![0; output_size];
    let (color_type, bit_depth) = reader.output_color_type();
    let line_size = reader
        .output_line_size(width)
        .ok_or(CoreError::SizeOverflow)?;
    let info = png::OutputInfo {
        width,
        height,
        color_type,
        bit_depth,
        line_size,
    };
    let pixel_error = |error| png_error(error, cancel, "PNG pixels");
    if reader.info().interlaced {
        while let Some(row) = reader.next_interlaced_row().map_err(pixel_error)? {
            cancel.check()?;
            let png::InterlaceInfo::Adam7(pass) = row.interlace() else {
                return Err(FormatError::InvalidData("PNG interlace pass"));
            };
            png::expand_interlaced_row(
                &mut decoded,
                line_size,
                row.data(),
                pass,
                color_type.samples() as u8 * bit_depth as u8,
            );
        }
    } else {
        if info.buffer_size() != decoded.len() {
            return Err(FormatError::InvalidData("PNG row count"));
        }
        for row in decoded.chunks_exact_mut(line_size) {
            cancel.check()?;
            if reader.read_row(row).map_err(pixel_error)?.is_none() {
                return Err(FormatError::InvalidData("PNG incomplete rows"));
            }
        }
        if reader.next_row().map_err(pixel_error)?.is_some() {
            return Err(FormatError::InvalidData("PNG excess rows"));
        }
    }
    reader
        .finish()
        .map_err(|error| png_error(error, cancel, "PNG end/chunks"))?;
    cancel.check()?;
    let meta = reader.info();
    // png 0.18.1 deliberately ignores malformed iCCP payloads. A declared
    // profile must never turn into a silent untagged/default-sRGB import.
    if (declarations & 1 != 0 && meta.icc_profile.is_none())
        || (declarations & 2 != 0 && meta.srgb.is_none())
        || (declarations & 4 != 0 && meta.gama_chunk.is_none())
        || (declarations & 8 != 0 && meta.chrm_chunk.is_none())
        || (declarations & 16 != 0 && meta.coding_independent_code_points.is_none())
    {
        return Err(FormatError::InvalidData(
            "PNG declared colour metadata is malformed",
        ));
    }
    let profile = copy_profile(meta.icc_profile.as_deref().unwrap_or_default(), limits)?;
    let orientation = meta
        .exif_metadata
        .as_deref()
        .map(orientation)
        .transpose()?
        .unwrap_or(1);
    let declared_srgb = meta.srgb.is_some();
    // An ICC or sRGB declaration is authoritative. Other explicit colourimetry
    // needs an assignment rather than an invented transfer/primary combination.
    let other_colour = meta.coding_independent_code_points.is_some()
        || (!declared_srgb
            && profile.is_empty()
            && (meta.gama_chunk.is_some() || meta.chrm_chunk.is_some()));
    let channels = info.color_type.samples();
    let depth = match info.bit_depth {
        png::BitDepth::Eight => 1,
        png::BitDepth::Sixteen => 2,
        _ => return Err(FormatError::Unsupported("PNG expanded sample depth")),
    };
    if compact && depth == 1 && orientation == 1 && profile.is_empty() && !other_colour {
        let charge = limits.resources().cpu.reserve(decoded.len())?;
        let samples = owned(decoded, charge)?;
        drop(decoded_charge);
        return Ok(ViewingPixels::Srgb8(CompactSrgb8 {
            dimensions: [width, height],
            channels,
            samples,
        }));
    }
    let charge = limits.resources().cpu.reserve(size)?;
    let mut samples = Vec::with_capacity(size / 2);
    for row in decoded[..info.buffer_size()].chunks(info.line_size) {
        cancel.check()?;
        for p in row.chunks_exact(channels * depth) {
            let at = |i: usize| {
                if depth == 1 {
                    p[i] as u16 * 257
                } else {
                    u16::from_be_bytes([p[i * 2], p[i * 2 + 1]])
                }
            };
            let (rgb, alpha) = match info.color_type {
                png::ColorType::Grayscale => ([at(0); 3], 65535),
                png::ColorType::GrayscaleAlpha => ([at(0); 3], at(1)),
                png::ColorType::Rgb => ([at(0), at(1), at(2)], 65535),
                png::ColorType::Rgba => ([at(0), at(1), at(2)], at(3)),
                _ => return Err(FormatError::InvalidData("PNG palette expansion")),
            };
            samples.extend(rgb);
            samples.push(alpha);
        }
    }
    if samples.len() != size / 2 {
        return Err(FormatError::InvalidData("PNG sample count"));
    }
    Ok(ViewingPixels::Integer(Raster {
        width,
        height,
        samples: owned(samples, charge)?,
        profile,
        eight_bit: depth == 1,
        gray,
        orientation,
        associated: false,
        declared_srgb,
        other_colour,
        detail: format!(
            "PNG {:?} {:?}; palette/tRNS expanded without stripping 16-bit precision",
            info.color_type, info.bit_depth
        ),
    }))
}

fn preflight_png(bytes: &[u8], cancel: &CancelToken) -> Result<u8, FormatError> {
    let mut at = 8usize;
    let mut total = 0usize;
    let mut declarations = 0;
    while at < bytes.len() {
        cancel.check()?;
        let header = bytes
            .get(at..at.checked_add(8).ok_or(CoreError::SizeOverflow)?)
            .ok_or(FormatError::InvalidData("PNG chunk header"))?;
        let n = u32::from_be_bytes(header[..4].try_into().unwrap()) as usize;
        let end = at
            .checked_add(12)
            .and_then(|at| at.checked_add(n))
            .ok_or(CoreError::SizeOverflow)?;
        if end > bytes.len() {
            return Err(FormatError::InvalidData("PNG chunk length"));
        }
        if &header[4..] != b"IDAT" {
            total = total.checked_add(n).ok_or(CoreError::SizeOverflow)?;
            if total > METADATA_LIMIT {
                return Err(FormatError::InvalidData("PNG metadata exceeds 16 MiB"));
            }
        }
        let declaration = match &header[4..] {
            b"iCCP" => 1,
            b"sRGB" => 2,
            b"gAMA" => 4,
            b"cHRM" => 8,
            b"cICP" => 16,
            _ => 0,
        };
        if declarations & declaration != 0 {
            return Err(FormatError::InvalidData("PNG duplicate colour declaration"));
        }
        declarations |= declaration;
        at = end;
        if &header[4..] == b"IEND" {
            if n != 0 || at != bytes.len() {
                return Err(FormatError::InvalidData("PNG IEND/trailing bytes"));
            }
            return Ok(declarations);
        }
    }
    Err(FormatError::InvalidData("PNG missing IEND"))
}

pub(crate) fn normalize(
    raster: &Raster,
    policy: &ProfilePolicy,
    limits: &ResourceLimits,
    cancel: &CancelToken,
    warnings: &mut Vec<String>,
) -> Result<(LinearFrame, limits::OwnedBuffer<u8>, String), FormatError> {
    let assigned = match policy {
        ProfilePolicy::Assign(space) => Some(*space),
        _ => None,
    };
    let embedded = assigned.is_none() && !raster.profile.is_empty();
    if assigned.is_none() && raster.other_colour {
        return Err(FormatError::Unsupported(
            "raster colour declaration requires explicit Assign; ICC/sRGB supported",
        ));
    }
    let space = assigned.unwrap_or(RgbSpace::Srgb);
    if !embedded && assigned.is_none() && !raster.declared_srgb {
        warnings.push(
            "untagged photograph explicitly defaulted to sRGB; original encoded source retained"
                .into(),
        );
    }
    let profile = if embedded {
        copy_profile(&raster.profile, limits)?
    } else {
        crate::icc::rgb_profile_in(space, limits.resources())?
    };
    let size = limits.image_bytes(raster.width, raster.height, 4, 4)?;
    let source_rgb = |sample: &[u16]| {
        let rgb = [sample[0], sample[1], sample[2]].map(|v| v as f32 / 65535.0);
        if !raster.associated {
            rgb
        } else if sample[3] != 0 {
            let alpha = sample[3] as f32 / 65535.0;
            rgb.map(|v| v / alpha)
        } else {
            [0.0; 3]
        }
    };
    let converted = if embedded {
        let _input_charge = limits.resources().scratch.reserve(
            size.checked_add(profile.len())
                .and_then(|n| n.checked_add(16384))
                .ok_or(CoreError::SizeOverflow)?,
        )?;
        let mut input = Vec::with_capacity(raster.samples.len() / 4);
        for row in raster.samples.chunks(raster.width as usize * 4) {
            cancel.check()?;
            input.extend(row.chunks_exact(4).map(source_rgb));
        }
        let spec = ColourTransformSpec {
            input: profile.to_vec().into(),
            output: crate::icc::rgb_profile_in(RgbSpace::LinearRec2020, limits.resources())?
                .to_vec()
                .into(),
            proof: None,
            intent: RenderingIntent::Relative,
            proof_intent: RenderingIntent::Relative,
            black_point_compensation: false,
        };
        let charge = limits.resources().cpu.reserve(input.len() * 12)?;
        let mut values = Vec::with_capacity(input.len());
        // Keep the established native transform's scratch admission bounded and
        // allow cancellation between float colour batches.
        for batch in input.chunks(65536) {
            cancel.check()?;
            values.extend_from_slice(&crate::icc::transform_raster_in(
                &spec,
                batch,
                raster.gray,
                limits.resources(),
            )?);
        }
        Some(owned(values, charge)?)
    } else {
        None
    };
    cancel.check()?;
    let rotated = raster.orientation >= 5;
    let (w, h) = if rotated {
        (raster.height, raster.width)
    } else {
        (raster.width, raster.height)
    };
    let output_charge = limits.resources().cpu.reserve(size)?;
    let mut pixels = vec![0.0; size / 4];
    for y in 0..raster.height {
        cancel.check()?;
        for x in 0..raster.width {
            let (dx, dy) = match raster.orientation {
                1 => (x, y),
                2 => (w - 1 - x, y),
                3 => (w - 1 - x, h - 1 - y),
                4 => (x, h - 1 - y),
                5 => (y, x),
                6 => (w - 1 - y, x),
                7 => (w - 1 - y, h - 1 - x),
                8 => (y, h - 1 - x),
                _ => return Err(FormatError::InvalidData("raster orientation")),
            };
            let src = (y as usize * raster.width as usize + x as usize) * 4;
            let dst = (dy as usize * w as usize + dx as usize) * 4;
            let sample = &raster.samples[src..src + 4];
            let rgb = converted.as_ref().map_or_else(
                || to_working(source_rgb(sample), space),
                |values| values[src / 4],
            );
            pixels[dst..dst + 3].copy_from_slice(&rgb);
            pixels[dst + 3] = sample[3] as f32 / 65535.0;
        }
    }
    let colour = if embedded {
        "embedded ICC via LCMS float".to_owned()
    } else if assigned.is_some() {
        format!("assigned {space:?}")
    } else if raster.declared_srgb {
        "declared sRGB".into()
    } else {
        "explicit default sRGB".into()
    };
    let detail = format!("{}; {colour}; orientation {} applied once; straight scene-linear Rec2020 alpha; associated={}", raster.detail, raster.orientation, raster.associated);
    Ok((
        LinearFrame::new(w, h, pixels, limits)?.with_reservation(output_charge)?,
        profile,
        detail,
    ))
}

pub(crate) extern "C" fn cancelled(token: *const std::ffi::c_void) -> i32 {
    // SAFETY: every call passes a live CancelToken for the synchronous native call.
    i32::from(unsafe { &*token.cast::<CancelToken>() }.check().is_err())
}
extern "C" {
    fn vy_tiff_common_read(
        data: *const u8,
        length: usize,
        directory: u32,
        info: *mut u32,
        output: *mut std::ffi::c_void,
        count: usize,
        compact: i32,
        cancelled: extern "C" fn(*const std::ffi::c_void) -> i32,
        token: *const std::ffi::c_void,
    ) -> i32;
    fn vy_jpeg_read(
        data: *const u8,
        length: usize,
        width: u32,
        height: u32,
        scale: u32,
        output: *mut u16,
        count: usize,
        cancelled: extern "C" fn(*const std::ffi::c_void) -> i32,
        token: *const std::ffi::c_void,
    ) -> i32;
}
fn codec_status(
    code: i32,
    cancel: &CancelToken,
    invalid: &'static str,
    unsupported: &'static str,
) -> Result<(), FormatError> {
    cancel.check()?;
    match code {
        0 => Ok(()),
        -2 => Err(FormatError::Unsupported(unsupported)),
        _ => Err(FormatError::InvalidData(invalid)),
    }
}
pub(crate) fn decode_tiff(
    bytes: &[u8],
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<Raster, FormatError> {
    let (ViewingPixels::Integer(raster), _) =
        decode_tiff_inner(bytes, false, None, limits, cancel)?
    else {
        unreachable!("TIFF import requests integer raster");
    };
    Ok(raster)
}

pub(crate) fn decode_tiff_viewing(
    bytes: &[u8],
    fit_edge: Option<u32>,
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<(ViewingPixels, [u32; 2]), FormatError> {
    decode_tiff_inner(bytes, true, fit_edge, limits, cancel)
}

fn decode_tiff_inner(
    bytes: &[u8],
    prefer_compact: bool,
    fit_edge: Option<u32>,
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<(ViewingPixels, [u32; 2]), FormatError> {
    let _permit = limits.resources().decode.acquire_cancel(cancel)?;
    limits.check_input(bytes.len())?;
    let main = preflight_tiff(bytes, None, limits)?
        .ok_or(FormatError::InvalidData("TIFF primary directory"))?;
    let preview = if main.next != 0 {
        preflight_tiff(bytes, Some(main.next), limits)?.map(|directory| (main.next, directory))
    } else if fit_edge.is_some() {
        main.sub_ifd.and_then(|offset| {
            preflight_tiff(bytes, Some(offset), limits)
                .ok()
                .flatten()
                .map(|directory| (offset, directory))
        })
    } else {
        None
    };
    let _header = limits.resources().scratch.reserve(
        bytes
            .len()
            .checked_add(main.metadata)
            .and_then(|n| n.checked_add(1 << 20))
            .ok_or(CoreError::SizeOverflow)?,
    )?;
    let token = std::ptr::from_ref(cancel).cast();
    let unsupported = "TIFF requires one primary contiguous uint8/16 gray/RGB image with optional declared alpha; supported compression: none/LZW/deflate/PackBits; white-is-zero associated alpha unsupported";
    let read_samples = |directory, info: &mut [u32; 8], compact, output, count| {
        // SAFETY: validated directory, eight output scalars, and an exact live pixel buffer
        // or a null pointer for a header-only query.
        let code = unsafe {
            vy_tiff_common_read(
                bytes.as_ptr(),
                bytes.len(),
                directory,
                info.as_mut_ptr(),
                output,
                count,
                i32::from(compact),
                cancelled,
                token,
            )
        };
        codec_status(code, cancel, "TIFF pixel or header data", unsupported)
    };
    let mut info = [0; 8];
    read_samples(0, &mut info, false, std::ptr::null_mut(), 0)?;
    let size = limits.image_bytes(info[0], info[1], 4, 2)?;
    limits.image_bytes(info[0], info[1], 4, 4)?;
    let profile = crate::import::tiff_profile(bytes, limits)?;
    let dimensions = [info[0], info[1]];
    let compact = prefer_compact
        && info[2] == 1
        && info[4] == 0
        && info[5] == 8
        && info[6] == 0
        && profile.is_empty();
    let scratch = |size: usize, tile_scratch| {
        limits
            .resources()
            .scratch
            .reserve(
                size.checked_add(1 << 20)
                    .and_then(|bytes| bytes.checked_add(tile_scratch))
                    .ok_or(CoreError::SizeOverflow)?,
            )
            .map_err(FormatError::from)
    };
    let compact_pixels = |offset, mut header: [u32; 8], tile_scratch| {
        let dimensions = [header[0], header[1]];
        let channels = header[7] as usize;
        let bytes = limits.image_bytes(header[0], header[1], channels, 1)?;
        let _native = scratch(
            limits.image_bytes(header[0], header[1], 4, 2)?,
            tile_scratch,
        )?;
        let charge = limits.resources().cpu.reserve(bytes)?;
        let mut samples = vec![0u8; bytes];
        read_samples(
            offset,
            &mut header,
            true,
            samples.as_mut_ptr().cast(),
            samples.len(),
        )?;
        Ok::<_, FormatError>(ViewingPixels::Srgb8(CompactSrgb8 {
            dimensions,
            channels,
            samples: owned(samples, charge)?,
        }))
    };
    if compact {
        if let (Some(edge), Some((offset, directory))) = (fit_edge, preview) {
            let [w, h] = dimensions.map(u64::from);
            let [pw, ph] = directory.dimensions.map(u64::from);
            if !directory.has_profile
                && pw < w
                && ph < h
                && pw.max(ph) >= u64::from(edge)
                && (w * ph).abs_diff(h * pw) <= w.max(h)
            {
                if let Ok(_metadata) = limits.resources().scratch.reserve(directory.metadata) {
                    let mut header = [0; 8];
                    if read_samples(offset, &mut header, false, std::ptr::null_mut(), 0).is_ok()
                        && header[..2] == directory.dimensions
                        && header[2..] == info[2..]
                    {
                        if let Ok(pixels) = compact_pixels(offset, header, directory.tile_scratch) {
                            return Ok((pixels, dimensions));
                        }
                    }
                }
                cancel.check()?;
            }
        }
        return Ok((compact_pixels(0, info, main.tile_scratch)?, dimensions));
    }
    let _native = scratch(size, main.tile_scratch)?;
    let charge = limits.resources().cpu.reserve(size)?;
    let mut samples = vec![0u16; size / 2];
    read_samples(
        0,
        &mut info,
        false,
        samples.as_mut_ptr().cast(),
        samples.len(),
    )?;
    let other_colour = info[6] != 0 && profile.is_empty();
    Ok((
        ViewingPixels::Integer(Raster {
            width: info[0],
            height: info[1],
            samples: owned(samples, charge)?,
            profile,
            eight_bit: info[5] == 8,
            gray: info[3] != 0,
            orientation: info[2],
            associated: info[4] != 0,
            declared_srgb: false,
            other_colour,
            detail: format!(
                "TIFF {}-bit {}; native decode",
                info[5],
                if info[3] != 0 { "gray" } else { "RGB" }
            ),
        }),
        dimensions,
    ))
}

struct TiffDirectory {
    next: u32,
    sub_ifd: Option<u32>,
    dimensions: [u32; 2],
    has_profile: bool,
    metadata: usize,
    tile_scratch: usize,
}

/// Bound all directory payloads (including overlapping malicious offsets) before
/// libtiff allocates tag arrays, and admit dimensions before codec allocations.
fn preflight_tiff(
    bytes: &[u8],
    directory_offset: Option<u32>,
    limits: &ResourceLimits,
) -> Result<Option<TiffDirectory>, FormatError> {
    let invalid = || FormatError::InvalidData("TIFF directory/tag bounds");
    let little = bytes.starts_with(b"II*\0");
    if !little && !bytes.starts_with(b"MM\0*") {
        return Err(invalid());
    }
    let u16_at = |at: usize| -> Result<u16, FormatError> {
        let b = bytes
            .get(at..at.checked_add(2).ok_or_else(invalid)?)
            .ok_or_else(invalid)?;
        Ok(if little {
            u16::from_le_bytes(b.try_into().unwrap())
        } else {
            u16::from_be_bytes(b.try_into().unwrap())
        })
    };
    let u32_at = |at: usize| -> Result<u32, FormatError> {
        let b = bytes
            .get(at..at.checked_add(4).ok_or_else(invalid)?)
            .ok_or_else(invalid)?;
        Ok(if little {
            u32::from_le_bytes(b.try_into().unwrap())
        } else {
            u32::from_be_bytes(b.try_into().unwrap())
        })
    };
    let at = directory_offset.unwrap_or(u32_at(4)?) as usize;
    let n = u16_at(at)? as usize;
    let next = at.checked_add(2 + n * 12).ok_or_else(invalid)?;
    let next = u32_at(next)?;
    if directory_offset.is_some() {
        let mut markers = (0..n)
            .map(|i| at + 2 + i * 12)
            .filter(|&entry| u16_at(entry).ok() == Some(254));
        let reduced = markers.next().is_some_and(|entry| {
            u16_at(entry + 2).ok() == Some(4)
                && u32_at(entry + 4).ok() == Some(1)
                && u32_at(entry + 8).ok() == Some(1)
        }) && markers.next().is_none();
        if !reduced || next != 0 {
            return Err(FormatError::Unsupported("TIFF multiple pages"));
        }
    }
    let directory = (|| {
        let mut seen = [false; 65536];
        let mut total = 0usize;
        let mut dimensions = [0; 2];
        let mut tile_dimensions = [0; 2];
        let mut segments = [None; 4];
        let mut sub_ifd = None;
        for i in 0..n {
            let entry = at + 2 + i * 12;
            let tag = u16_at(entry)? as usize;
            if seen[tag] {
                return Err(FormatError::InvalidData("duplicate TIFF tag"));
            }
            seen[tag] = true;
            let kind = u16_at(entry + 2)?;
            let count = u32_at(entry + 4)? as usize;
            let size = match kind {
                1 | 2 | 6 | 7 => 1,
                3 | 8 => 2,
                4 | 9 | 11 | 13 => 4,
                5 | 10 | 12 | 16 | 17 | 18 => 8,
                _ => return Err(FormatError::Unsupported("TIFF tag field type")),
            };
            let length = count.checked_mul(size).ok_or(CoreError::SizeOverflow)?;
            total = total.checked_add(length).ok_or(CoreError::SizeOverflow)?;
            if total > METADATA_LIMIT {
                return Err(FormatError::InvalidData(
                    "TIFF directory payloads exceed 16 MiB",
                ));
            }
            let value_at = if length > 4 {
                u32_at(entry + 8)? as usize
            } else {
                entry + 8
            };
            if bytes
                .get(value_at..value_at.checked_add(length).ok_or_else(invalid)?)
                .is_none()
            {
                return Err(invalid());
            }
            if tag == 330 && count == 1 && [4, 13].contains(&kind) {
                sub_ifd = Some(u32_at(value_at)?).filter(|&offset| offset >= 8);
            }
            if let Some(dimension) = match tag {
                256 | 257 => Some(&mut dimensions[tag - 256]),
                322 | 323 => Some(&mut tile_dimensions[tag - 322]),
                _ => None,
            } {
                if count != 1 || ![3, 4].contains(&kind) {
                    return Err(invalid());
                }
                *dimension = if kind == 3 {
                    u16_at(value_at)? as u32
                } else {
                    u32_at(value_at)?
                };
            }
            if let Some(segment) = match tag {
                273 => Some(&mut segments[0]),
                279 => Some(&mut segments[1]),
                324 => Some(&mut segments[2]),
                325 => Some(&mut segments[3]),
                _ => None,
            } {
                if count == 0 || ![3, 4].contains(&kind) {
                    return Err(invalid());
                }
                *segment = Some((value_at, count, kind));
            }
        }
        limits.image_bytes(dimensions[0], dimensions[1], 4, 4)?;
        let tiled = (322..=325).any(|tag| seen[tag]);
        let (offsets, counts, tile_scratch) = if tiled {
            if segments[..2].iter().any(Option::is_some)
                || tile_dimensions
                    .iter()
                    .any(|&edge| edge == 0 || !edge.is_multiple_of(16))
            {
                return Err(invalid());
            }
            let tile_bytes = u64::from(tile_dimensions[0])
                .checked_mul(u64::from(tile_dimensions[1]))
                .and_then(|pixels| pixels.checked_mul(8))
                .filter(|&bytes| bytes <= 8 << 20)
                .ok_or(FormatError::Unsupported("TIFF decoded tile exceeds 8 MiB"))?;
            let offsets = segments[2].ok_or_else(invalid)?;
            let expected = u64::from(dimensions[0].div_ceil(tile_dimensions[0]))
                * u64::from(dimensions[1].div_ceil(tile_dimensions[1]));
            if expected != offsets.1 as u64 {
                return Err(invalid());
            }
            (
                offsets,
                segments[3].ok_or_else(invalid)?,
                tile_bytes as usize,
            )
        } else {
            (
                segments[0].ok_or_else(invalid)?,
                segments[1].ok_or_else(invalid)?,
                0,
            )
        };
        let (offset_at, offset_count, offset_type) = offsets;
        let (count_at, count_count, count_type) = counts;
        if offset_count != count_count {
            return Err(invalid());
        }
        let value = |at: usize, kind, i| -> Result<usize, FormatError> {
            Ok(if kind == 3 {
                u16_at(at + i * 2)? as usize
            } else {
                u32_at(at + i * 4)? as usize
            })
        };
        for i in 0..offset_count {
            let start = value(offset_at, offset_type, i)?;
            let length = value(count_at, count_type, i)?;
            if length == 0
                || bytes
                    .get(start..start.checked_add(length).ok_or(CoreError::SizeOverflow)?)
                    .is_none()
            {
                return Err(invalid());
            }
        }
        Ok(TiffDirectory {
            next,
            sub_ifd,
            dimensions,
            has_profile: seen[34675],
            metadata: total,
            tile_scratch,
        })
    })();
    if directory_offset.is_some() {
        Ok(directory.ok())
    } else {
        directory.map(Some)
    }
}

pub(crate) fn decode_jpeg(
    bytes: &[u8],
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<Raster, FormatError> {
    Ok(decode_jpeg_inner(bytes, limits, cancel, None)?.0)
}
pub(crate) fn decode_jpeg_preview(
    bytes: &[u8],
    limits: &ResourceLimits,
    cancel: &CancelToken,
    edge: u32,
) -> Result<(Raster, [u32; 2]), FormatError> {
    decode_jpeg_inner(bytes, limits, cancel, Some(edge))
}
fn decode_jpeg_inner(
    bytes: &[u8],
    limits: &ResourceLimits,
    cancel: &CancelToken,
    edge: Option<u32>,
) -> Result<(Raster, [u32; 2]), FormatError> {
    let _permit = limits.resources().decode.acquire_cancel(cancel)?;
    let invalid = || FormatError::InvalidData("JPEG marker/header framing");
    let mut at = 2usize;
    let mut dimensions = None;
    let mut exif_orientation = None;
    let mut exif_colour = None;
    let mut icc = [None; 256];
    let mut parts = 0usize;
    let mut icc_size = 0usize;
    loop {
        cancel.check()?;
        if bytes.get(at) != Some(&255) {
            return Err(invalid());
        }
        while bytes.get(at) == Some(&255) {
            at += 1;
        }
        let marker = *bytes.get(at).ok_or_else(invalid)?;
        at += 1;
        if marker == 0xda {
            break;
        }
        if marker == 0xd9 || marker == 0 || marker == 0xd8 || (0xd0..=0xd7).contains(&marker) {
            return Err(invalid());
        }
        let length_bytes = bytes.get(at..at + 2).ok_or_else(invalid)?;
        let length = u16::from_be_bytes(length_bytes.try_into().unwrap()) as usize;
        if length < 2 {
            return Err(invalid());
        }
        let data = bytes
            .get(at + 2..at.checked_add(length).ok_or_else(invalid)?)
            .ok_or_else(invalid)?;
        at += length;
        if (0xc0..=0xcf).contains(&marker) && ![0xc4, 0xc8, 0xcc].contains(&marker) {
            if ![0xc0, 0xc1, 0xc2].contains(&marker) {
                return Err(FormatError::Unsupported(
                    "JPEG coding requires 8-bit baseline/sequential/progressive Huffman",
                ));
            }
            if dimensions.is_some() || data.len() < 6 {
                return Err(invalid());
            }
            if data[0] != 8 {
                return Err(FormatError::Unsupported(
                    "JPEG sample precision requires 8-bit",
                ));
            }
            let height = u16::from_be_bytes(data[1..3].try_into().unwrap()) as u32;
            let width = u16::from_be_bytes(data[3..5].try_into().unwrap()) as u32;
            let components = data[5];
            if ![1, 3].contains(&components) {
                return Err(FormatError::Unsupported(
                    "JPEG CMYK/YCCK or non-gray/RGB components",
                ));
            }
            limits.image_bytes(width, height, 4, 4)?;
            dimensions = Some((width, height, components == 1, marker == 0xc2));
        }
        if marker == 0xe1 && data.starts_with(b"Exif\0\0") {
            if exif_orientation.is_some() {
                return Err(FormatError::InvalidData("duplicate JPEG EXIF"));
            }
            let (orientation, colour) = exif_info(data)?;
            exif_orientation = Some(orientation);
            exif_colour = colour;
        }
        if marker == 0xe2 && data.starts_with(b"ICC_PROFILE\0") {
            if data.len() < 14 {
                return Err(invalid());
            }
            let (seq, total) = (data[12] as usize, data[13] as usize);
            if seq == 0
                || total == 0
                || seq > total
                || (parts != 0 && total != parts)
                || icc[seq].is_some()
            {
                return Err(FormatError::InvalidData("JPEG ICC sequence"));
            }
            parts = total;
            icc[seq] = Some(&data[14..]);
            icc_size = icc_size
                .checked_add(data.len() - 14)
                .ok_or(CoreError::SizeOverflow)?;
            if icc_size > METADATA_LIMIT {
                return Err(FormatError::InvalidData("JPEG ICC length"));
            }
        }
    }
    let (width, height, gray, progressive) = dimensions.ok_or_else(invalid)?;
    let original = [width, height];
    let mut scale = 1;
    if let Some(edge) = edge {
        while scale < 8 && width.max(height).div_ceil(scale * 2) >= edge {
            scale *= 2;
        }
    }
    let (decoded_width, decoded_height) = (width.div_ceil(scale), height.div_ceil(scale));
    let profile_charge = limits.resources().cpu.reserve(icc_size)?;
    let mut profile = Vec::with_capacity(icc_size);
    for part in icc.iter().take(parts + 1).skip(1) {
        profile
            .extend_from_slice(part.ok_or(FormatError::InvalidData("JPEG missing ICC segment"))?);
    }
    let profile = owned(profile, profile_charge)?;
    let size = limits.image_bytes(decoded_width, decoded_height, 4, 2)?;
    let charge = limits.resources().cpu.reserve(size)?;
    let padded_width = (width as usize).div_ceil(32) * 32;
    let padded_height = (height as usize).div_ceil(32) * 32;
    let _native = limits.resources().scratch.reserve(
        padded_width
            .checked_mul(padded_height)
            .and_then(|n| n.checked_mul(8))
            .and_then(|n| n.checked_add(1 << 20))
            .ok_or(CoreError::SizeOverflow)?,
    )?;
    let mut samples = vec![0; size / 2];
    // SAFETY: header dimensions were admitted before allocation; native validates
    // them again and writes only the exact sample count, with scanline cancellation.
    let code = unsafe {
        vy_jpeg_read(
            bytes.as_ptr(),
            bytes.len(),
            width,
            height,
            scale,
            samples.as_mut_ptr(),
            samples.len(),
            cancelled,
            std::ptr::from_ref(cancel).cast(),
        )
    };
    codec_status(
        code,
        cancel,
        "JPEG truncated/malformed pixel data",
        "JPEG unsupported colour/coding",
    )?;
    let other_colour = profile.is_empty() && exif_colour.is_some_and(|colour| colour != 1);
    Ok((
        Raster {
            width: decoded_width,
            height: decoded_height,
            samples: owned(samples, charge)?,
            profile,
            eight_bit: true,
            gray,
            orientation: exif_orientation.unwrap_or(1),
            associated: false,
            declared_srgb: exif_colour == Some(1),
            other_colour,
            detail: format!(
                "JPEG 8-bit {}; progressive={progressive}; libjpeg-turbo; native scale 1/{scale}",
                if gray { "gray" } else { "RGB" }
            ),
        },
        original,
    ))
}

/// Integer box footprints partition the entire oriented frame. Average in
/// premultiplied linear light, then return straight alpha, avoiding transparent
/// colour bleed. This is only a convenience preview, never an editable source.
pub(crate) fn preview_frame(
    frame: LinearFrame,
    edge: u32,
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<LinearFrame, FormatError> {
    if frame.width().max(frame.height()) <= edge {
        return Ok(frame);
    }
    let width = frame.width() as usize;
    reduce_preview(
        [frame.width(), frame.height()],
        edge,
        RgbSpace::LinearRec2020,
        |x, y| {
            let at = (y * width + x) * 4;
            frame.pixels()[at..at + 4].try_into().expect("RGBA pixel")
        },
        limits,
        cancel,
    )
}

/// Average in linear sRGB and transform only the reduced pixels to working space.
/// The caller has already verified orientation, sRGB and straight 8-bit samples.
pub(crate) fn preview_srgb8(
    raster: &Raster,
    edge: u32,
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<LinearFrame, FormatError> {
    reduce_preview(
        [raster.width, raster.height],
        edge,
        RgbSpace::LinearRec709,
        srgb8_sampler(raster),
        limits,
        cancel,
    )
}

fn srgb8_sampler(raster: &Raster) -> impl Fn(usize, usize) -> [f32; 4] + '_ {
    let linear = srgb8_linear_table();
    let width = raster.width as usize;
    move |x, y| {
        let at = (y * width + x) * 4;
        let pixel = &raster.samples[at..at + 4];
        let [r, g, b] = [pixel[0], pixel[1], pixel[2]].map(|v| linear[usize::from(v >> 8)]);
        [r, g, b, f32::from(pixel[3]) / 65535.0]
    }
}

fn srgb8_linear_table() -> [f32; 256] {
    std::array::from_fn(|v| srgb_decode((v * 257) as f32 / 65535.0))
}

impl CompactSrgb8 {
    fn rgba(&self, pixel: &[u8]) -> [u8; 4] {
        match pixel {
            [g] => [*g, *g, *g, 255],
            [g, a] => [*g, *g, *g, *a],
            [r, g, b] => [*r, *g, *b, 255],
            [r, g, b, a] => [*r, *g, *b, *a],
            _ => unreachable!("admitted sRGB channel count"),
        }
    }

    fn sampler<const RGB: bool>(&self) -> impl Fn(usize, usize) -> [f32; 4] + '_ {
        let linear = srgb8_linear_table();
        let width = self.dimensions[0] as usize;
        let channels = if RGB { 3 } else { self.channels };
        move |x, y| {
            let at = (y * width + x) * channels;
            let pixel = &self.samples[at..at + channels];
            if RGB {
                return [
                    linear[pixel[0] as usize],
                    linear[pixel[1] as usize],
                    linear[pixel[2] as usize],
                    1.0,
                ];
            }
            let [r, g, b, a] = self.rgba(pixel);
            [
                linear[r as usize],
                linear[g as usize],
                linear[b as usize],
                a as f32 / 255.0,
            ]
        }
    }

    fn full_region(&self) -> RectI {
        RectI {
            x: 0,
            y: 0,
            width: self.dimensions[0],
            height: self.dimensions[1],
        }
    }

    pub fn pack_fit(
        &self,
        dimensions: [u32; 2],
        size: usize,
        cancel: &CancelToken,
    ) -> Result<Vec<u8>, FormatError> {
        if self.dimensions == dimensions {
            let mut bytes = Vec::with_capacity(size);
            self.visit_region(self.full_region(), cancel, |pixel| {
                bytes.extend_from_slice(&premultiply_srgb8(pixel));
            })?;
            return Ok(bytes);
        }
        if self.channels == 3 {
            pack_reduced_srgb8(
                self.dimensions,
                dimensions,
                size,
                self.sampler::<true>(),
                cancel,
            )
        } else {
            pack_reduced_srgb8(
                self.dimensions,
                dimensions,
                size,
                self.sampler::<false>(),
                cancel,
            )
        }
    }

    pub fn fit(
        &self,
        edge: u32,
        limits: &ResourceLimits,
        cancel: &CancelToken,
    ) -> Result<LinearFrame, FormatError> {
        if self.dimensions[0].max(self.dimensions[1]) <= edge {
            return self.region(self.full_region(), limits, cancel);
        }
        if self.channels == 3 {
            reduce_preview(
                self.dimensions,
                edge,
                RgbSpace::LinearRec709,
                self.sampler::<true>(),
                limits,
                cancel,
            )
        } else {
            reduce_preview(
                self.dimensions,
                edge,
                RgbSpace::LinearRec709,
                self.sampler::<false>(),
                limits,
                cancel,
            )
        }
    }

    pub fn region(
        &self,
        region: RectI,
        limits: &ResourceLimits,
        cancel: &CancelToken,
    ) -> Result<LinearFrame, FormatError> {
        let size = limits.image_bytes(region.width, region.height, 4, 4)?;
        let charge = limits.resources().cpu.reserve(size)?;
        let linear = srgb8_linear_table();
        let mut pixels = Vec::with_capacity(size / 4);
        self.visit_region(region, cancel, |[r, g, b, a]| {
            let rgb = [r, g, b].map(|v| linear[v as usize]);
            pixels.extend_from_slice(&to_working(rgb, RgbSpace::LinearRec709));
            pixels.push(a as f32 / 255.0);
        })?;
        Ok(
            LinearFrame::new(region.width, region.height, pixels, limits)?
                .with_reservation(charge)?,
        )
    }

    pub fn copy_detail(
        &self,
        region: RectI,
        bytes: &mut [u8],
        limits: &ResourceLimits,
        cancel: &CancelToken,
    ) -> Result<(), FormatError> {
        if bytes.len() != limits.image_bytes(region.width, region.height, 4, 1)? {
            return Err(CoreError::InvalidParameter("sRGB display buffer size").into());
        }
        let mut pixels = bytes.chunks_exact_mut(4);
        self.visit_region(region, cancel, |pixel| {
            pixels
                .next()
                .expect("validated display length")
                .copy_from_slice(&premultiply_srgb8(pixel));
        })
    }

    fn visit_region(
        &self,
        region: RectI,
        cancel: &CancelToken,
        mut write: impl FnMut([u8; 4]),
    ) -> Result<(), FormatError> {
        let [x0, y0, x1, y1] = region_bounds(region, self.dimensions)?.map(|v| v as usize);
        let stride = self.dimensions[0] as usize * self.channels;
        for row in self.samples[y0 * stride..y1 * stride].chunks_exact(stride) {
            cancel.check()?;
            for pixel in row[x0 * self.channels..x1 * self.channels].chunks_exact(self.channels) {
                write(self.rgba(pixel));
            }
        }
        Ok(())
    }
}

pub(crate) fn pack_srgb8_fit(
    raster: &Raster,
    dimensions: [u32; 2],
    size: usize,
    cancel: &CancelToken,
) -> Result<Vec<u8>, FormatError> {
    let source = [raster.width, raster.height];
    if source == dimensions {
        let mut bytes = vec![0; size];
        copy_srgb8(raster, &mut bytes, cancel)?;
        return Ok(bytes);
    }
    pack_reduced_srgb8(source, dimensions, size, srgb8_sampler(raster), cancel)
}

fn pack_reduced_srgb8(
    source: [u32; 2],
    dimensions: [u32; 2],
    size: usize,
    sample: impl Fn(usize, usize) -> [f32; 4],
    cancel: &CancelToken,
) -> Result<Vec<u8>, FormatError> {
    let mut bytes = Vec::with_capacity(size);
    write_reduced_preview(
        source,
        dimensions,
        sample,
        |rgb, alpha| bytes.extend_from_slice(&display_srgb8(rgb, alpha)),
        cancel,
    )?;
    Ok(bytes)
}

fn premultiply_srgb8([r, g, b, a]: [u8; 4]) -> [u8; 4] {
    if a == 255 {
        return [r, g, b, a];
    }
    let [r, g, b] = [r, g, b].map(|v| ((u16::from(v) * u16::from(a) + 127) / 255) as u8);
    [r, g, b, a]
}

pub(crate) fn copy_srgb8(
    raster: &Raster,
    bytes: &mut [u8],
    cancel: &CancelToken,
) -> Result<(), FormatError> {
    if bytes.len() != raster.samples.len() {
        return Err(CoreError::InvalidParameter("sRGB display buffer size").into());
    }
    let stride = raster.width as usize * 4;
    for (src, dst) in raster
        .samples
        .chunks_exact(stride)
        .zip(bytes.chunks_exact_mut(stride))
    {
        cancel.check()?;
        for (sample, pixel) in src.chunks_exact(4).zip(dst.chunks_exact_mut(4)) {
            // Decoders expand 8-bit samples by 257. Display bytes use premultiplied sRGB.
            let [r, g, b, a] = [sample[0], sample[1], sample[2], sample[3]].map(|v| (v >> 8) as u8);
            pixel.copy_from_slice(&premultiply_srgb8([r, g, b, a]));
        }
    }
    Ok(())
}

fn region_bounds(roi: RectI, [width, height]: [u32; 2]) -> Result<[u32; 4], FormatError> {
    let invalid = || FormatError::InvalidData("view region exceeds image bounds");
    let x0 = u32::try_from(roi.x).map_err(|_| invalid())?;
    let y0 = u32::try_from(roi.y).map_err(|_| invalid())?;
    let x1 = x0
        .checked_add(roi.width)
        .filter(|x| *x <= width)
        .ok_or_else(invalid)?;
    let y1 = y0
        .checked_add(roi.height)
        .filter(|y| *y <= height)
        .ok_or_else(invalid)?;
    Ok([x0, y0, x1, y1])
}

pub(crate) fn crop_oriented(
    raster: &Raster,
    roi: RectI,
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<Raster, FormatError> {
    let [w, h] = [raster.width, raster.height];
    let dimensions = if raster.orientation >= 5 {
        [h, w]
    } else {
        [w, h]
    };
    let [x0, y0, x1, y1] = region_bounds(roi, dimensions)?;
    let size = limits.image_bytes(roi.width, roi.height, 4, 2)?;
    let charge = limits.resources().cpu.reserve(size)?;
    let mut samples = Vec::with_capacity(size / 2);
    let offset = |x, y| (y as usize * w as usize + x as usize) * 4;
    for y in y0..y1 {
        cancel.check()?;
        if raster.orientation == 1 {
            samples.extend_from_slice(&raster.samples[offset(x0, y)..offset(x1, y)]);
            continue;
        }
        for x in x0..x1 {
            let (sx, sy) = match raster.orientation {
                2 => (w - 1 - x, y),
                3 => (w - 1 - x, h - 1 - y),
                4 => (x, h - 1 - y),
                5 => (y, x),
                6 => (y, h - 1 - x),
                7 => (w - 1 - y, h - 1 - x),
                8 => (w - 1 - y, x),
                _ => return Err(FormatError::InvalidData("raster orientation")),
            };
            let at = offset(sx, sy);
            samples.extend_from_slice(&raster.samples[at..at + 4]);
        }
    }
    Ok(Raster {
        width: roi.width,
        height: roi.height,
        samples: owned(samples, charge)?,
        profile: copy_profile(&raster.profile, limits)?,
        eight_bit: raster.eight_bit,
        gray: raster.gray,
        orientation: 1,
        associated: raster.associated,
        declared_srgb: raster.declared_srgb,
        other_colour: raster.other_colour,
        detail: raster.detail.clone(),
    })
}

fn reduce_preview(
    source: [u32; 2],
    edge: u32,
    input_space: RgbSpace,
    sample: impl Fn(usize, usize) -> [f32; 4],
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<LinearFrame, FormatError> {
    let [w, h] = fit_dimensions(source, edge)?;
    let size = limits.image_bytes(w, h, 4, 4)?;
    let charge = limits.resources().cpu.reserve(size)?;
    let mut pixels = Vec::with_capacity(size / 4);
    write_reduced_preview(
        source,
        [w, h],
        sample,
        |rgb, alpha| {
            // A linear primary matrix commutes with the alpha-weighted average.
            pixels.extend_from_slice(&to_working(rgb, input_space));
            pixels.push(alpha);
        },
        cancel,
    )?;
    Ok(LinearFrame::new(w, h, pixels, limits)?.with_reservation(charge)?)
}

pub(crate) fn fit_dimensions(
    [width, height]: [u32; 2],
    edge: u32,
) -> Result<[u32; 2], FormatError> {
    let longest = width.max(height);
    if edge == 0 {
        return Err(CoreError::InvalidParameter("preview edge must be positive").into());
    }
    let edge = edge.min(longest);
    let w = ((u64::from(width) * u64::from(edge)) / u64::from(longest)).max(1) as u32;
    let h = ((u64::from(height) * u64::from(edge)) / u64::from(longest)).max(1) as u32;
    Ok([w, h])
}

fn write_reduced_preview(
    [width, height]: [u32; 2],
    [w, h]: [u32; 2],
    sample: impl Fn(usize, usize) -> [f32; 4],
    mut write: impl FnMut([f32; 3], f32),
    cancel: &CancelToken,
) -> Result<(), FormatError> {
    let horizontal_step = width / w;
    let horizontal_remainder = width % w;
    for y in 0..h {
        cancel.check()?;
        let y0 = u64::from(y) * u64::from(height) / u64::from(h);
        let y1 = u64::from(y + 1) * u64::from(height) / u64::from(h);
        let mut x0 = 0;
        let mut remainder = 0u64;
        for _ in 0..w {
            let mut x1 = x0 + horizontal_step;
            remainder += u64::from(horizontal_remainder);
            if remainder >= u64::from(w) {
                remainder -= u64::from(w);
                x1 += 1;
            }
            let mut sum = [0f64; 4];
            for sy in y0..y1 {
                for sx in x0..x1 {
                    let p = sample(sx as usize, sy as usize);
                    for c in 0..3 {
                        sum[c] += f64::from(p[c]) * f64::from(p[3]);
                    }
                    sum[3] += f64::from(p[3]);
                }
            }
            let rgb = if sum[3] > 0. {
                [sum[0], sum[1], sum[2]].map(|v| (v / sum[3]) as f32)
            } else {
                [0.0; 3]
            };
            let alpha = (sum[3] / (u64::from(x1 - x0) * (y1 - y0)) as f64) as f32;
            write(rgb, alpha);
            x0 = x1;
        }
    }
    Ok(())
}

#[cfg(test)]
mod viewing_tests {
    use super::*;

    #[test]
    fn compact_png_preserves_fit_and_detail() {
        let limits = ResourceLimits::default();
        let cancel = CancelToken::default();
        for bytes in [
            include_bytes!("../tests/data/common-raster/srgb.png").as_slice(),
            include_bytes!("../tests/data/common-raster/grayalpha8.png").as_slice(),
        ] {
            let reference = decode_png(bytes, &limits, &cancel).unwrap();
            let ViewingPixels::Srgb8(actual) = decode_png_viewing(bytes, &limits, &cancel).unwrap()
            else {
                panic!("expected compact sRGB");
            };
            let [w, h] = actual.dimensions;
            assert!(actual.samples.len() <= w as usize * h as usize * 4);
            for edge in [1, w.max(h)] {
                let dimensions = fit_dimensions([w, h], edge).unwrap();
                let size = (dimensions[0] * dimensions[1] * 4) as usize;
                assert_eq!(
                    actual.pack_fit(dimensions, size, &cancel).unwrap(),
                    pack_srgb8_fit(&reference, dimensions, size, &cancel).unwrap()
                );
            }
            let roi = RectI {
                x: i64::from(w / 2),
                y: i64::from(h / 2),
                width: w - w / 2,
                height: h - h / 2,
            };
            let reference_crop = crop_oriented(&reference, roi, &limits, &cancel).unwrap();
            let mut detail = vec![0; reference_crop.samples.len()];
            let mut expected = detail.clone();
            actual
                .copy_detail(roi, &mut detail, &limits, &cancel)
                .unwrap();
            copy_srgb8(&reference_crop, &mut expected, &cancel).unwrap();
            assert_eq!(detail, expected);
        }
        for bytes in [
            include_bytes!("../tests/data/common-raster/orientation6.png").as_slice(),
            include_bytes!("../tests/data/common-raster/adam7-rgba16.png").as_slice(),
            include_bytes!("../tests/data/common-raster/tagged16.png").as_slice(),
        ] {
            assert!(matches!(
                decode_png_viewing(bytes, &limits, &cancel).unwrap(),
                ViewingPixels::Integer(_)
            ));
        }
    }

    #[test]
    fn compact_tiff_scanlines_preserve_source_samples() {
        let limits = ResourceLimits::default();
        let cancel = CancelToken::default();
        for bytes in [
            include_bytes!("../tests/data/common-raster/rgb8.tiff").as_slice(),
            include_bytes!("../tests/data/common-raster/rgba8.tiff").as_slice(),
            include_bytes!("../tests/data/common-raster/graya8.tiff").as_slice(),
        ] {
            let reference = decode_tiff(bytes, &limits, &cancel).unwrap();
            let (ViewingPixels::Srgb8(actual), _) =
                decode_tiff_viewing(bytes, None, &limits, &cancel).unwrap()
            else {
                panic!("expected compact sRGB");
            };
            assert_eq!(actual.dimensions, [reference.width, reference.height]);
            assert_eq!(
                actual.samples.len() / actual.channels,
                reference.samples.len() / 4
            );
            for (raw, rgba16) in actual
                .samples
                .chunks_exact(actual.channels)
                .zip(reference.samples.chunks_exact(4))
            {
                assert_eq!(
                    actual.rgba(raw).map(|v| u16::from(v) * 257).as_slice(),
                    rgba16
                );
            }
        }
        for bytes in [
            include_bytes!("../tests/data/common-raster/associated16.tiff").as_slice(),
            include_bytes!("../tests/data/common-raster/compression-8.tiff").as_slice(),
            include_bytes!("../tests/data/common-raster/oriented.tiff").as_slice(),
            include_bytes!("../tests/data/common-raster/tagged16.tiff").as_slice(),
        ] {
            assert!(matches!(
                decode_tiff_viewing(bytes, None, &limits, &cancel)
                    .unwrap()
                    .0,
                ViewingPixels::Integer(_)
            ));
        }
    }

    fn append_tiled_tiff_ifd(
        image: &mut Vec<u8>,
        dimensions: [u32; 2],
        bits: u32,
        orientation: u32,
        subfile: u32,
    ) -> usize {
        let [width, height] = dimensions;
        let grid = dimensions.map(|length| length.div_ceil(16));
        let tiles = grid[0] * grid[1];
        let tile_bytes = 16 * 16 * 3 * (bits / 8);
        let metadata_bytes = if subfile == 1 { 4096 } else { 0 };
        let tag_count = 14 + u32::from(metadata_bytes != 0);
        let next_slot = image.len() as u32 + 2 + tag_count * 12;
        let bits_offset = next_slot + 4;
        let offsets = bits_offset + 6;
        let counts = offsets + if tiles > 1 { tiles * 4 } else { 0 };
        let metadata = counts + if tiles > 1 { tiles * 4 } else { 0 };
        let pixels = metadata + metadata_bytes;
        image.extend((tag_count as u16).to_le_bytes());
        for (tag, kind, count, value) in [
            (254u16, 4u16, 1u32, subfile),
            (256, 4, 1, width),
            (257, 4, 1, height),
            (258, 3, 3, bits_offset),
            (259, 3, 1, 1),
            (262, 3, 1, 2),
            (274, 3, 1, orientation),
            (277, 3, 1, 3),
            (284, 3, 1, 1),
            (322, 4, 1, 16),
            (323, 4, 1, 16),
            (324, 4, tiles, if tiles == 1 { pixels } else { offsets }),
            (325, 4, tiles, if tiles == 1 { tile_bytes } else { counts }),
            (339, 3, 1, 1),
        ] {
            image.extend(tag.to_le_bytes());
            image.extend(kind.to_le_bytes());
            image.extend(count.to_le_bytes());
            image.extend(value.to_le_bytes());
        }
        if metadata_bytes != 0 {
            image.extend(700u16.to_le_bytes());
            image.extend(1u16.to_le_bytes());
            image.extend(metadata_bytes.to_le_bytes());
            image.extend(metadata.to_le_bytes());
        }
        image.extend(0u32.to_le_bytes());
        for _ in 0..3 {
            image.extend((bits as u16).to_le_bytes());
        }
        if tiles > 1 {
            for tile in 0..tiles {
                image.extend((pixels + tile * tile_bytes).to_le_bytes());
            }
            for _ in 0..tiles {
                image.extend(tile_bytes.to_le_bytes());
            }
        }
        image.resize(image.len() + metadata_bytes as usize, 0);
        for tile in 0..tiles {
            for y in 0..16 {
                for x in 0..16 {
                    let (x, y) = (tile % grid[0] * 16 + x, tile / grid[0] * 16 + y);
                    for value in [x + subfile * 32, y, x ^ y] {
                        if bits == 8 {
                            image.push(value as u8);
                        } else {
                            image.extend((value as u16 * 257 + 3).to_le_bytes());
                        }
                    }
                }
            }
        }
        next_slot as usize
    }

    #[test]
    fn tiled_tiff_copies_partial_tiles_at_both_bit_depths() {
        let limits = ResourceLimits::default();
        let cancel = CancelToken::default();
        for (bits, orientation) in [(8u32, 1u32), (16, 6)] {
            let mut image = b"II*\0\x08\0\0\0".to_vec();
            append_tiled_tiff_ifd(&mut image, [19, 17], bits, orientation, 0);
            let raster = decode_tiff(&image, &limits, &cancel).unwrap();
            assert_eq!(
                (raster.width, raster.height, raster.orientation),
                (19, 17, orientation)
            );
            for (position, pixel) in raster.samples.chunks_exact(4).enumerate() {
                let (x, y) = ((position % 19) as u16, (position / 19) as u16);
                let mut expected =
                    [x, y, x ^ y, 0].map(|v| v * 257 + if bits == 16 { 3 } else { 0 });
                expected[3] = u16::MAX;
                assert_eq!(pixel, expected);
            }
            if bits == 8 {
                let (ViewingPixels::Srgb8(compact), _) =
                    decode_tiff_viewing(&image, None, &limits, &cancel).unwrap()
                else {
                    panic!("expected compact tiled pixels");
                };
                assert_eq!(compact.dimensions, [19, 17]);
                for (rgb, rgba) in compact
                    .samples
                    .chunks_exact(3)
                    .zip(raster.samples.chunks_exact(4))
                {
                    assert_eq!(rgb, &[rgba[0] as u8, rgba[1] as u8, rgba[2] as u8]);
                }
            }
            image.pop();
            assert!(decode_tiff(&image, &limits, &cancel).is_err());
        }
    }

    #[test]
    fn embedded_tiff_preview_keeps_full_source_dimensions_and_detail() {
        let limits = ResourceLimits::default();
        let cancel = CancelToken::default();
        let mut image = b"II*\0\x08\0\0\0".to_vec();
        let next = append_tiled_tiff_ifd(&mut image, [19, 17], 8, 1, 0);
        let preview = image.len() as u32;
        image[next..next + 4].copy_from_slice(&preview.to_le_bytes());
        append_tiled_tiff_ifd(&mut image, [10, 9], 8, 1, 1);
        for (edge, expected, first_red) in [
            (Some(8), [10, 9], 32),
            (Some(11), [19, 17], 0),
            (None, [19, 17], 0),
        ] {
            let image =
                crate::import::decode_for_viewing(&mut Cursor::new(&image), edge, &limits, &cancel)
                    .unwrap()
                    .unwrap();
            assert_eq!(image.dimensions, [19, 17]);
            assert_eq!(image.is_full_resolution(), expected == [19, 17]);
            assert_eq!(image.supports_srgb8_detail(), expected == [19, 17]);
            let fit = image.fit_srgb8(19, &limits, &cancel).unwrap().unwrap();
            assert_eq!(fit.dimensions, expected);
            assert_eq!(fit.rgba[0], first_red);
        }
        let raster = decode_tiff(&image, &limits, &cancel).unwrap();
        assert_eq!(
            (raster.width, raster.height, raster.samples[0]),
            (19, 17, 0)
        );
        let mut truncated = image.clone();
        truncated.pop();
        let (ViewingPixels::Srgb8(fallback), _) =
            decode_tiff_viewing(&truncated, Some(8), &limits, &cancel).unwrap()
        else {
            panic!("expected the valid primary image");
        };
        assert_eq!(fallback.dimensions, [19, 17]);
        assert!(decode_tiff(&truncated, &limits, &cancel).is_ok());

        let primary = preflight_tiff(&image, None, &limits).unwrap().unwrap();
        let primary_scratch =
            image.len() + primary.metadata + (2 << 20) + primary.tile_scratch + 19 * 17 * 8;
        let mut resources = limits::Resources::default();
        resources.scratch =
            limits::ResourcePool::bounded_by(primary_scratch, resources.scratch).unwrap();
        let bounded = ResourceLimits::default().with_resources(resources);
        for edge in [8, 19] {
            let (ViewingPixels::Srgb8(fallback), _) =
                decode_tiff_viewing(&image, Some(edge), &bounded, &cancel).unwrap()
            else {
                panic!("expected the primary image within its scratch budget");
            };
            assert_eq!(fallback.dimensions, [19, 17]);
        }

        let flag = preview as usize + 2 + 8;
        image[flag..flag + 4].copy_from_slice(&0u32.to_le_bytes());
        assert!(matches!(
            decode_tiff(&image, &limits, &cancel),
            Err(FormatError::Unsupported("TIFF multiple pages"))
        ));
    }
    #[test]
    fn srgb8_fit_matches_box_filter_after_full_normalization() {
        let limits = ResourceLimits::default();
        let cancel = CancelToken::default();
        for raster in [
            decode_png(
                include_bytes!("../tests/data/common-raster/grayalpha8.png"),
                &limits,
                &cancel,
            )
            .unwrap(),
            decode_tiff(
                include_bytes!("../tests/data/common-raster/rgba8.tiff"),
                &limits,
                &cancel,
            )
            .unwrap(),
        ] {
            let (full, _, _) = normalize(
                &raster,
                &ProfilePolicy::ExplicitDefaultSRgb,
                &limits,
                &cancel,
                &mut Vec::new(),
            )
            .unwrap();
            let edge = full.width().max(full.height()) / 2;
            let reduced = preview_frame(full, edge, &limits, &cancel).unwrap();
            let streamed = preview_srgb8(&raster, edge, &limits, &cancel).unwrap();
            assert_eq!(
                [streamed.width(), streamed.height()],
                [reduced.width(), reduced.height()]
            );
            for (actual, expected) in streamed
                .pixels()
                .chunks_exact(4)
                .zip(reduced.pixels().chunks_exact(4))
            {
                assert_eq!(actual[3], expected[3]);
                // The new order rounds after the average instead of before it.
                for c in 0..3 {
                    assert!((actual[c] - expected[c]).abs() <= f32::EPSILON);
                }
            }
        }
    }

    #[test]
    fn oriented_region_matches_full_normalization_with_alpha() {
        let limits = ResourceLimits::default();
        let cancel = CancelToken::default();
        let policy = ProfilePolicy::ExplicitDefaultSRgb;
        for orientation in 1..=8 {
            let samples = (0..6)
                .flat_map(|i| [i * 4000 + 300, i * 2300, i * 847 + 657, i * 6000])
                .collect::<Vec<u16>>();
            let charge = limits
                .resources()
                .cpu
                .reserve(samples.capacity() * 2)
                .unwrap();
            let raster = Raster {
                width: 3,
                height: 2,
                samples: owned(samples, charge).unwrap(),
                profile: copy_profile(&[], &limits).unwrap(),
                eight_bit: false,
                gray: false,
                orientation,
                associated: true,
                declared_srgb: true,
                other_colour: false,
                detail: "region fixture".into(),
            };
            let (full, _, _) =
                normalize(&raster, &policy, &limits, &cancel, &mut Vec::new()).unwrap();
            let roi = RectI {
                x: 1,
                y: 1,
                width: full.width() - 1,
                height: full.height() - 1,
            };
            let region = crop_oriented(&raster, roi, &limits, &cancel).unwrap();
            let (region, _, _) =
                normalize(&region, &policy, &limits, &cancel, &mut Vec::new()).unwrap();
            for y in 0..roi.height {
                let start = (y * roi.width * 4) as usize;
                let expected = (((y + 1) * full.width() + 1) * 4) as usize;
                let length = (roi.width * 4) as usize;
                assert_eq!(
                    region.pixels()[start..start + length],
                    full.pixels()[expected..expected + length],
                    "orientation {orientation}"
                );
            }
        }
    }
}
