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
    Ok(exif_info(exif)?.0.unwrap_or(1))
}
fn exif_info(exif: &[u8]) -> Result<(Option<u32>, Option<u16>), FormatError> {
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
    Ok((found, colour))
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
    let mut samples = vec![0u16; size / 2];
    let row_u16s = width as usize * 4;
    let src_bytes = &decoded[..info.buffer_size()];
    let line_size = info.line_size;
    let color_type = info.color_type;
    let expand_band = |start_row: usize, dst: &mut [u16]| -> Result<(), FormatError> {
        for (offset, dst_row) in dst.chunks_exact_mut(row_u16s).enumerate() {
            cancel.check()?;
            let src_start = (start_row + offset) * line_size;
            let row = &src_bytes[src_start..src_start + line_size];
            let mut out = dst_row.chunks_exact_mut(4);
            for p in row.chunks_exact(channels * depth) {
                let at = |i: usize| {
                    if depth == 1 {
                        p[i] as u16 * 257
                    } else {
                        u16::from_be_bytes([p[i * 2], p[i * 2 + 1]])
                    }
                };
                let (rgb, alpha) = match color_type {
                    png::ColorType::Grayscale => ([at(0); 3], 65535),
                    png::ColorType::GrayscaleAlpha => ([at(0); 3], at(1)),
                    png::ColorType::Rgb => ([at(0), at(1), at(2)], 65535),
                    png::ColorType::Rgba => ([at(0), at(1), at(2)], at(3)),
                    _ => return Err(FormatError::InvalidData("PNG palette expansion")),
                };
                let pixel = out
                    .next()
                    .ok_or(FormatError::InvalidData("PNG sample count"))?;
                pixel[0] = rgb[0];
                pixel[1] = rgb[1];
                pixel[2] = rgb[2];
                pixel[3] = alpha;
            }
        }
        Ok(())
    };
    let workers = if u64::from(width) * u64::from(height) >= 1_000_000 && height >= 32 {
        std::thread::available_parallelism()
            .map_or(1, usize::from)
            .min(8)
            .min(height as usize)
    } else {
        1
    };
    if workers <= 1 {
        expand_band(0, &mut samples)?;
    } else {
        let rows_per_band = (height as usize).div_ceil(workers);
        let results: Vec<Result<(), FormatError>> = std::thread::scope(|scope| {
            let handles: Vec<_> = samples
                .chunks_mut(rows_per_band * row_u16s)
                .enumerate()
                .map(|(idx, band)| {
                    let expand = &expand_band;
                    scope.spawn(move || expand(idx * rows_per_band, band))
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().expect("PNG expansion worker panicked"))
                .collect()
        });
        for res in results {
            res?;
        }
    }
    drop(decoded);
    drop(decoded_charge);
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
    if !(1..=8).contains(&raster.orientation) {
        return Err(FormatError::InvalidData("raster orientation"));
    }
    cancel.check()?;
    let rotated = raster.orientation >= 5;
    let (w, h) = if rotated {
        (raster.height, raster.width)
    } else {
        (raster.width, raster.height)
    };
    let output_charge = limits.resources().cpu.reserve(size)?;
    let mut pixels = vec![0.0f32; size / 4];
    let dst_w = w as usize;
    let dst_h = h as usize;
    let src_w = raster.width as usize;
    let src_h = raster.height as usize;
    let orientation = raster.orientation;
    let total_pixels = dst_w.saturating_mul(dst_h);
    let workers = if total_pixels >= 262_144 && dst_h >= 16 {
        std::thread::available_parallelism()
            .map_or(1, usize::from)
            .min(8)
            .min(dst_h)
    } else {
        1
    };
    if embedded {
        let output_profile =
            crate::icc::rgb_profile_in(RgbSpace::LinearRec2020, limits.resources())?;
        let spec = ColourTransformSpec {
            input: profile.to_vec().into(),
            output: output_profile.to_vec().into(),
            proof: None,
            intent: RenderingIntent::Relative,
            proof_intent: RenderingIntent::Relative,
            black_point_compensation: false,
        };
        // Stream LCMS transforms in bounded row strips so 50 MP+ ICC rasters never
        // allocate whole-frame float scratch buffers, and bound worker concurrency
        // to the remaining scratch budget (each LCMS call reserves 4 MiB native scratch).
        let strip_rows = (65_536 / dst_w.max(1)).clamp(1, dst_h);
        let strip_pixels = strip_rows.saturating_mul(dst_w);
        let per_worker_scratch = strip_pixels
            .saturating_mul(36)
            .saturating_add((profile.len() + output_profile.len()).saturating_mul(5))
            .saturating_add(16384)
            .saturating_add(4 << 20);
        let available_scratch = limits.resources().scratch.available();
        let icc_workers = workers.min((available_scratch / per_worker_scratch.max(1)).max(1));
        let process_band = |start_y: usize, band: &mut [f32]| -> Result<(), FormatError> {
            let band_rows = band.len() / (dst_w * 4);
            let mut row_off = 0usize;
            while row_off < band_rows {
                cancel.check()?;
                let chunk_rows = (band_rows - row_off).min(strip_rows);
                let chunk_pixels = chunk_rows * dst_w;
                let _input_charge = limits.resources().scratch.reserve(
                    chunk_pixels
                        .checked_mul(12)
                        .and_then(|n| n.checked_add(profile.len()))
                        .and_then(|n| n.checked_add(16384))
                        .ok_or(CoreError::SizeOverflow)?,
                )?;
                let mut input = Vec::with_capacity(chunk_pixels);
                for r in 0..chunk_rows {
                    cancel.check()?;
                    let dy = start_y + row_off + r;
                    if orientation == 1 {
                        let base = dy * src_w * 4;
                        for sample in raster.samples[base..base + src_w * 4].chunks_exact(4) {
                            input.push(source_rgb(sample));
                        }
                    } else {
                        for dx in 0..dst_w {
                            let (sx, sy) = unorient_xy(dx, dy, src_w, src_h, orientation);
                            let src = (sy * src_w + sx) * 4;
                            input.push(source_rgb(&raster.samples[src..src + 4]));
                        }
                    }
                }
                let converted = crate::icc::transform_raster_cancel_in(
                    &spec,
                    &input,
                    raster.gray,
                    limits.resources(),
                    cancel,
                )?;
                drop(input);
                drop(_input_charge);
                let dst_slice = &mut band[row_off * dst_w * 4..(row_off + chunk_rows) * dst_w * 4];
                for r in 0..chunk_rows {
                    let dy = start_y + row_off + r;
                    let row_dst = &mut dst_slice[r * dst_w * 4..(r + 1) * dst_w * 4];
                    let row_rgb = &converted[r * dst_w..(r + 1) * dst_w];
                    if orientation == 1 {
                        let src_row = &raster.samples[dy * src_w * 4..(dy + 1) * src_w * 4];
                        for ((out, rgb), sample) in row_dst
                            .chunks_exact_mut(4)
                            .zip(row_rgb.iter())
                            .zip(src_row.chunks_exact(4))
                        {
                            out[..3].copy_from_slice(rgb);
                            out[3] = sample[3] as f32 / 65535.0;
                        }
                    } else {
                        for (dx, (out, rgb)) in
                            row_dst.chunks_exact_mut(4).zip(row_rgb.iter()).enumerate()
                        {
                            let (sx, sy) = unorient_xy(dx, dy, src_w, src_h, orientation);
                            let src = (sy * src_w + sx) * 4;
                            out[..3].copy_from_slice(rgb);
                            out[3] = raster.samples[src + 3] as f32 / 65535.0;
                        }
                    }
                }
                row_off += chunk_rows;
            }
            Ok(())
        };
        if icc_workers <= 1 {
            process_band(0, &mut pixels)?;
        } else {
            let rows_per_worker = dst_h.div_ceil(icc_workers);
            let results: Vec<Result<(), FormatError>> = std::thread::scope(|scope| {
                let handles: Vec<_> = pixels
                    .chunks_mut(rows_per_worker * dst_w * 4)
                    .enumerate()
                    .map(|(idx, band)| {
                        let run = &process_band;
                        scope.spawn(move || run(idx * rows_per_worker, band))
                    })
                    .collect();
                handles
                    .into_iter()
                    .map(|h| h.join().expect("ICC normalize worker panicked"))
                    .collect()
            });
            for res in results {
                res?;
            }
        }
    } else {
        let srgb_lut = (space == RgbSpace::Srgb && !raster.associated).then(srgb16_linear_table);
        let process_band = |start_y: usize, band: &mut [f32]| -> Result<(), FormatError> {
            let band_rows = band.len() / (dst_w * 4);
            for r in 0..band_rows {
                cancel.check()?;
                let dy = start_y + r;
                let row_dst = &mut band[r * dst_w * 4..(r + 1) * dst_w * 4];
                if orientation == 1 {
                    let src_row = &raster.samples[dy * src_w * 4..(dy + 1) * src_w * 4];
                    if let Some(lut) = srgb_lut {
                        for (out, sample) in
                            row_dst.chunks_exact_mut(4).zip(src_row.chunks_exact(4))
                        {
                            let linear = [
                                lut[sample[0] as usize],
                                lut[sample[1] as usize],
                                lut[sample[2] as usize],
                            ];
                            let rgb = to_working(linear, RgbSpace::LinearRec709);
                            out[..3].copy_from_slice(&rgb);
                            out[3] = sample[3] as f32 / 65535.0;
                        }
                    } else {
                        for (out, sample) in
                            row_dst.chunks_exact_mut(4).zip(src_row.chunks_exact(4))
                        {
                            let rgb = to_working(source_rgb(sample), space);
                            out[..3].copy_from_slice(&rgb);
                            out[3] = sample[3] as f32 / 65535.0;
                        }
                    }
                } else {
                    for (dx, out) in row_dst.chunks_exact_mut(4).enumerate() {
                        let (sx, sy) = unorient_xy(dx, dy, src_w, src_h, orientation);
                        let src = (sy * src_w + sx) * 4;
                        let sample = &raster.samples[src..src + 4];
                        let rgb = if let Some(lut) = srgb_lut {
                            let linear = [
                                lut[sample[0] as usize],
                                lut[sample[1] as usize],
                                lut[sample[2] as usize],
                            ];
                            to_working(linear, RgbSpace::LinearRec709)
                        } else {
                            to_working(source_rgb(sample), space)
                        };
                        out[..3].copy_from_slice(&rgb);
                        out[3] = sample[3] as f32 / 65535.0;
                    }
                }
            }
            Ok(())
        };
        if workers <= 1 {
            process_band(0, &mut pixels)?;
        } else {
            let rows_per_worker = dst_h.div_ceil(workers);
            let results: Vec<Result<(), FormatError>> = std::thread::scope(|scope| {
                let handles: Vec<_> = pixels
                    .chunks_mut(rows_per_worker * dst_w * 4)
                    .enumerate()
                    .map(|(idx, band)| {
                        let run = &process_band;
                        scope.spawn(move || run(idx * rows_per_worker, band))
                    })
                    .collect();
                handles
                    .into_iter()
                    .map(|h| h.join().expect("normalize worker panicked"))
                    .collect()
            });
            for res in results {
                res?;
            }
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
    let detail = format!(
        "{}; {colour}; orientation {} applied once; straight scene-linear Rec2020 alpha; associated={}",
        raster.detail, raster.orientation, raster.associated
    );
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
pub(crate) type CodecCancel = extern "C" fn(*const std::ffi::c_void) -> i32;
extern "C" {
    fn vy_jpeg_read_rgb8(
        data: *const u8,
        length: usize,
        width: u32,
        height: u32,
        scale: u32,
        output: *mut u8,
        count: usize,
        cancelled: CodecCancel,
        token: *const std::ffi::c_void,
    ) -> i32;
    fn vy_jpeg_read_region_rgb8(
        data: *const u8,
        length: usize,
        width: u32,
        height: u32,
        scale: u32,
        roi_x: u32,
        roi_y: u32,
        roi_width: u32,
        roi_height: u32,
        output: *mut u8,
        count: usize,
        cancelled: CodecCancel,
        token: *const std::ffi::c_void,
    ) -> i32;
    fn vy_jpeg_read_bgra8(
        data: *const u8,
        length: usize,
        width: u32,
        height: u32,
        scale: u32,
        output: *mut u8,
        count: usize,
        cancelled: CodecCancel,
        token: *const std::ffi::c_void,
    ) -> i32;
    fn vy_jpeg_read_region_bgra8(
        data: *const u8,
        length: usize,
        width: u32,
        height: u32,
        scale: u32,
        roi_x: u32,
        roi_y: u32,
        roi_width: u32,
        roi_height: u32,
        output: *mut u8,
        count: usize,
        cancelled: CodecCancel,
        token: *const std::ffi::c_void,
    ) -> i32;
    fn vy_lcms_bgra8_to_srgb(
        profile: *const u8,
        length: usize,
        gray: i32,
        pixels: *mut u8,
        count: u32,
        cancelled: CodecCancel,
        token: *const std::ffi::c_void,
    ) -> i32;
    fn vy_jpeg_write_thumb(
        rgb: *const u8,
        rgb_bytes: usize,
        width: u32,
        height: u32,
        out: *mut u8,
        capacity: usize,
        written: *mut usize,
        cancelled: CodecCancel,
        token: *const std::ffi::c_void,
    ) -> i32;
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
struct JpegHeader<'a> {
    dimensions: [u32; 2],
    gray: bool,
    progressive: bool,
    multiscan: bool,
    orientation: Option<u32>,
    colour: Option<u16>,
    exif: Option<&'a [u8]>,
    icc: [Option<&'a [u8]>; 256],
    parts: usize,
    icc_size: usize,
    fast_metadata: bool,
}

impl JpegHeader<'_> {
    fn srgb(&self) -> bool {
        self.fast_metadata && self.parts == 0 && matches!(self.colour, None | Some(1))
    }
}

fn jpeg_header<'a>(
    bytes: &'a [u8],
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<JpegHeader<'a>, FormatError> {
    let invalid = || FormatError::InvalidData("JPEG marker/header framing");
    if !bytes.starts_with(&[0xff, 0xd8]) {
        return Err(invalid());
    }
    let mut at = 2usize;
    let mut dimensions = None;
    let mut exif = None;
    let mut exif_orientation = None;
    let mut exif_colour = None;
    let mut fast_metadata = true;
    let mut adobe = None;
    let mut jfif = false;
    let mut component_ids = [0; 3];
    let mut component_count = 0;
    let mut icc = [None; 256];
    let mut parts = 0usize;
    let mut icc_size = 0usize;
    let multiscan = loop {
        cancel.check()?;
        if bytes.get(at) != Some(&255) {
            return Err(invalid());
        }
        while bytes.get(at) == Some(&255) {
            at += 1;
        }
        let marker = *bytes.get(at).ok_or_else(invalid)?;
        at += 1;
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
        if marker == 0xda {
            fast_metadata &= data.first().is_some_and(|&count| {
                let count = usize::from(count);
                if count == 0 || count > component_count || data.len() != 4 + 2 * count {
                    return false;
                }
                let mut seen = 0;
                for scan in data[1..1 + 2 * count].chunks_exact(2) {
                    let Some(index) = component_ids[..component_count]
                        .iter()
                        .position(|id| *id == scan[0])
                    else {
                        return false;
                    };
                    if seen & (1 << index) != 0 || scan[1] >> 4 > 3 || scan[1] & 15 > 3 {
                        return false;
                    }
                    seen |= 1 << index;
                }
                true
            });
            break data.first().copied().map(usize::from) != Some(component_count);
        }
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
            component_count = usize::from(components);
            fast_metadata &= data.len() == 6 + component_count * 3;
            for (index, component) in data[6..].chunks_exact(3).take(component_count).enumerate() {
                fast_metadata &= !component_ids[..index].contains(&component[0])
                    && (1..=4).contains(&(component[1] >> 4))
                    && (1..=4).contains(&(component[1] & 15))
                    && component[2] <= 3;
                component_ids[index] = component[0];
            }
            dimensions = Some((width, height, components == 1, marker == 0xc2));
        }
        if marker == 0xe1 && data.starts_with(b"Exif\0\0") {
            if exif.is_some() {
                return Err(FormatError::InvalidData("duplicate JPEG EXIF"));
            }
            let (orientation, colour) = exif_info(data)?;
            exif = Some(data);
            exif_orientation = orientation;
            exif_colour = colour;
        }
        if marker == 0xe1 && data.starts_with(b"Exif") && !data.starts_with(b"Exif\0\0") {
            fast_metadata = false;
        }
        if marker == 0xee && data.starts_with(b"Adobe") {
            fast_metadata &= adobe.is_none() && data.get(11).is_some_and(|value| *value <= 1);
            adobe = data.get(11).copied();
        }
        if marker == 0xe0 && data.starts_with(b"JFIF\0") {
            fast_metadata &= !jfif && data.len() >= 14;
            jfif = true;
        }
        if marker == 0xe2 && data.starts_with(b"ICC_PROFILE") && !data.starts_with(b"ICC_PROFILE\0")
        {
            fast_metadata = false;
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
    };
    let (width, height, gray, progressive) = dimensions.ok_or_else(invalid)?;
    Ok(JpegHeader {
        dimensions: [width, height],
        gray,
        progressive,
        multiscan,
        orientation: exif_orientation,
        colour: exif_colour,
        exif,
        icc,
        parts,
        icc_size,
        fast_metadata: fast_metadata && !(component_count == 3 && jfif && adobe == Some(0)),
    })
}

fn jpeg_scale([width, height]: [u32; 2], edge: Option<u32>) -> u32 {
    let mut scale = 1;
    if let Some(edge) = edge {
        while scale < 8 && width.max(height).div_ceil(scale * 2) >= edge {
            scale *= 2;
        }
    }
    scale
}

fn jpeg_scratch(
    [width, height]: [u32; 2],
    full_frame: bool,
    limits: &ResourceLimits,
) -> Result<limits::Reservation, FormatError> {
    let padded_width = (width as usize).div_ceil(32) * 32;
    // Progressive and multiscan sequential JPEGs buffer coefficients.
    // A single sequential scan only needs MCU-row scratch.
    let padded_height = if full_frame {
        (height as usize).div_ceil(32) * 32
    } else {
        32
    };
    Ok(limits.resources().scratch.reserve(
        padded_width
            .checked_mul(padded_height)
            .and_then(|n| n.checked_mul(8))
            .and_then(|n| n.checked_add(1 << 20))
            .ok_or(CoreError::SizeOverflow)?,
    )?)
}

fn decode_jpeg_inner(
    bytes: &[u8],
    limits: &ResourceLimits,
    cancel: &CancelToken,
    edge: Option<u32>,
) -> Result<(Raster, [u32; 2]), FormatError> {
    decode_jpeg_integer(
        bytes,
        jpeg_header(bytes, limits, cancel)?,
        limits,
        cancel,
        edge,
    )
}

fn decode_jpeg_integer(
    bytes: &[u8],
    header: JpegHeader<'_>,
    limits: &ResourceLimits,
    cancel: &CancelToken,
    edge: Option<u32>,
) -> Result<(Raster, [u32; 2]), FormatError> {
    let _permit = limits.resources().decode.acquire_cancel(cancel)?;
    let JpegHeader {
        dimensions: original @ [width, height],
        gray,
        progressive,
        multiscan,
        orientation: exif_orientation,
        colour: exif_colour,
        icc,
        parts,
        icc_size,
        ..
    } = header;
    let scale = jpeg_scale(original, edge);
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
    let _native = jpeg_scratch(original, progressive || multiscan, limits)?;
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

pub(crate) fn decode_jpeg_viewing(
    bytes: &[u8],
    limits: &ResourceLimits,
    cancel: &CancelToken,
    edge: Option<u32>,
) -> Result<(ViewingPixels, [u32; 2]), FormatError> {
    let header = jpeg_header(bytes, limits, cancel)?;
    let dimensions = header.dimensions;
    if header.srgb() && matches!(header.orientation, None | Some(1)) {
        let compact = decode_jpeg_rgb8(bytes, &header, edge, limits, cancel)?;
        return Ok((ViewingPixels::Srgb8(compact), dimensions));
    }
    let (raster, dimensions) = decode_jpeg_integer(bytes, header, limits, cancel, edge)?;
    Ok((ViewingPixels::Integer(raster), dimensions))
}

#[cfg(debug_assertions)]
thread_local! {
    static JPEG_DECODE_PROBE: std::cell::Cell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(debug_assertions)]
impl crate::ViewingRaster {
    #[doc(hidden)]
    pub fn probe_next_compact_jpeg_decode(probe: impl FnOnce() + 'static) {
        JPEG_DECODE_PROBE.set(Some(Box::new(probe)));
    }
}

fn decode_jpeg_rgb8(
    bytes: &[u8],
    header: &JpegHeader<'_>,
    edge: Option<u32>,
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<CompactSrgb8, FormatError> {
    let scale = jpeg_scale(header.dimensions, edge);
    let dimensions = header.dimensions.map(|n| n.div_ceil(scale));
    let size = limits.image_bytes(dimensions[0], dimensions[1], 3, 1)?;
    let charge = limits.resources().cpu.reserve(size)?;
    let mut samples = vec![0; size];
    read_jpeg_8::<false>(bytes, header, scale, &mut samples, limits, cancel)?;
    Ok(CompactSrgb8 {
        dimensions,
        channels: 3,
        samples: owned(samples, charge)?,
    })
}

fn read_jpeg_8<const BGRA: bool>(
    bytes: &[u8],
    header: &JpegHeader<'_>,
    scale: u32,
    samples: &mut [u8],
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<(), FormatError> {
    let _permit = limits.resources().decode.acquire_cancel(cancel)?;
    let _native = jpeg_scratch(
        header.dimensions,
        header.progressive || header.multiscan,
        limits,
    )?;
    #[cfg(debug_assertions)]
    if let Some(probe) = JPEG_DECODE_PROBE.take() {
        probe();
    }
    let [width, height] = header.dimensions;
    let read = if BGRA {
        vy_jpeg_read_bgra8
    } else {
        vy_jpeg_read_rgb8
    };
    codec_status(
        // SAFETY: slices and the cancellation token remain live; the bridge checks dimensions and length.
        unsafe {
            read(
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
        },
        cancel,
        "JPEG truncated/malformed pixel data",
        "JPEG unsupported colour/coding",
    )
}

pub(crate) fn transform_bgra8_to_srgb(
    profile: &[u8],
    gray: bool,
    pixels: &mut [u8],
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<(), FormatError> {
    cancel.check()?;
    let count = u32::try_from(pixels.len() / 4).map_err(|_| CoreError::SizeOverflow)?;
    let scratch = profile
        .len()
        .checked_mul(4)
        .and_then(|size| size.checked_add(4 << 20))
        .ok_or(CoreError::SizeOverflow)?;
    let _scratch = limits.resources().scratch.reserve(scratch)?;
    // SAFETY: all buffers and the cancellation token remain live; count is in four-byte pixels.
    let code = unsafe {
        vy_lcms_bgra8_to_srgb(
            profile.as_ptr(),
            profile.len(),
            i32::from(gray),
            pixels.as_mut_ptr(),
            count,
            cancelled,
            std::ptr::from_ref(cancel).cast(),
        )
    };
    cancel.check()?;
    crate::status(crate::NativeLibrary::LittleCms, code)
}

fn jpeg_display_profile<const BGRA: bool>(
    profile: &[u8],
    gray: bool,
    bytes: &mut [u8],
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<bool, FormatError> {
    if profile.is_empty() {
        return Ok(true);
    }
    let transformed = if BGRA {
        transform_bgra8_to_srgb(profile, gray, bytes, limits, cancel)
    } else {
        crate::icc::transform_rgba8_to_srgb_in(profile, gray, bytes, limits.resources(), cancel)
    };
    match transformed {
        Ok(()) => Ok(true),
        Err(error @ FormatError::Core(CoreError::Cancelled)) => Err(error),
        Err(_) => Ok(false),
    }
}

fn assemble_jpeg_icc(
    header: &JpegHeader<'_>,
    limits: &ResourceLimits,
) -> Result<limits::OwnedBuffer<u8>, FormatError> {
    let profile_charge = limits.resources().cpu.reserve(header.icc_size)?;
    let mut profile = Vec::with_capacity(header.icc_size);
    for part in header.icc.iter().take(header.parts + 1).skip(1) {
        profile
            .extend_from_slice(part.ok_or(FormatError::InvalidData("JPEG missing ICC segment"))?);
    }
    owned(profile, profile_charge)
}

fn raw_roi_bounds(
    out_x: u32,
    out_y: u32,
    out_w: u32,
    out_h: u32,
    raw_w: u32,
    raw_h: u32,
    orientation: u32,
) -> [u32; 4] {
    let corners = [
        (out_x as usize, out_y as usize),
        ((out_x + out_w - 1) as usize, out_y as usize),
        (out_x as usize, (out_y + out_h - 1) as usize),
        ((out_x + out_w - 1) as usize, (out_y + out_h - 1) as usize),
    ];
    let mut min_x = usize::MAX;
    let mut min_y = usize::MAX;
    let mut max_x = 0usize;
    let mut max_y = 0usize;
    for (dx, dy) in corners {
        let (sx, sy) = unorient_xy(dx, dy, raw_w as usize, raw_h as usize, orientation);
        min_x = min_x.min(sx);
        min_y = min_y.min(sy);
        max_x = max_x.max(sx);
        max_y = max_y.max(sy);
    }
    [
        min_x as u32,
        min_y as u32,
        (max_x - min_x + 1) as u32,
        (max_y - min_y + 1) as u32,
    ]
}

pub(crate) fn decode_jpeg_detail_srgb8(
    bytes: &[u8],
    expected_dimensions: [u32; 2],
    roi: RectI,
    mip: u8,
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<Option<crate::Srgb8Fit>, FormatError> {
    Ok(
        decode_jpeg_detail_8::<false>(bytes, expected_dimensions, roi, mip, limits, cancel)?.map(
            |(dimensions, pixels, reservation)| crate::Srgb8Fit {
                dimensions,
                rgba: pixels,
                reservation,
            },
        ),
    )
}

pub(crate) fn decode_jpeg_detail_bgra8(
    bytes: &[u8],
    expected_dimensions: [u32; 2],
    roi: RectI,
    mip: u8,
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<Option<crate::Bgra8Fit>, FormatError> {
    Ok(
        decode_jpeg_detail_8::<true>(bytes, expected_dimensions, roi, mip, limits, cancel)?.map(
            |(dimensions, pixels, reservation)| crate::Bgra8Fit {
                dimensions,
                bgra: pixels,
                reservation,
            },
        ),
    )
}

pub(crate) fn decode_jpeg_fit_srgb8(
    bytes: &[u8],
    edge: u32,
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<Option<(crate::Srgb8Fit, [u32; 2])>, FormatError> {
    Ok(
        decode_jpeg_fit_8::<false>(bytes, edge, limits, cancel)?.map(
            |((dimensions, pixels, reservation), source)| {
                (
                    crate::Srgb8Fit {
                        dimensions,
                        rgba: pixels,
                        reservation,
                    },
                    source,
                )
            },
        ),
    )
}

pub(crate) fn decode_jpeg_fit_bgra8(
    bytes: &[u8],
    edge: u32,
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<Option<(crate::Bgra8Fit, [u32; 2])>, FormatError> {
    Ok(decode_jpeg_fit_8::<true>(bytes, edge, limits, cancel)?.map(
        |((dimensions, pixels, reservation), source)| {
            (
                crate::Bgra8Fit {
                    dimensions,
                    bgra: pixels,
                    reservation,
                },
                source,
            )
        },
    ))
}

type JpegDisplay8 = ([u32; 2], Vec<u8>, limits::Reservation);

fn decode_jpeg_detail_8<const BGRA: bool>(
    bytes: &[u8],
    expected_dimensions: [u32; 2],
    roi: RectI,
    mip: u8,
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<Option<JpegDisplay8>, FormatError> {
    if mip > 3 || roi.x < 0 || roi.y < 0 || roi.width == 0 || roi.height == 0 {
        return Ok(None);
    }
    let header = jpeg_header(bytes, limits, cancel)?;
    let orientation = header.orientation.unwrap_or(1);
    let other_colour = header.parts == 0 && header.colour.is_some_and(|c| c != 1);
    if !header.fast_metadata || other_colour || !(1..=8).contains(&orientation) {
        return Ok(None);
    }
    let oriented_full = crate::import::oriented_dimensions(header.dimensions, orientation);
    if oriented_full != expected_dimensions {
        return Ok(None);
    }
    let scale = 1u32 << mip;
    let (Ok(x0), Ok(y0)) = (u32::try_from(roi.x), u32::try_from(roi.y)) else {
        return Ok(None);
    };
    if x0 % scale != 0
        || y0 % scale != 0
        || x0
            .checked_add(roi.width)
            .is_none_or(|x| x > oriented_full[0])
        || y0
            .checked_add(roi.height)
            .is_none_or(|y| y > oriented_full[1])
    {
        return Ok(None);
    }
    let scaled_raw = [
        header.dimensions[0].div_ceil(scale),
        header.dimensions[1].div_ceil(scale),
    ];
    let scaled_oriented = crate::import::oriented_dimensions(scaled_raw, orientation);
    let out_x = x0 / scale;
    let out_y = y0 / scale;
    let out_w = roi.width.div_ceil(scale);
    let out_h = roi.height.div_ceil(scale);
    if out_x + out_w > scaled_oriented[0] || out_y + out_h > scaled_oriented[1] {
        return Ok(None);
    }
    let [raw_x, raw_y, raw_w, raw_h] = raw_roi_bounds(
        out_x,
        out_y,
        out_w,
        out_h,
        scaled_raw[0],
        scaled_raw[1],
        orientation,
    );
    let profile = assemble_jpeg_icc(&header, limits)?;
    let channels = if BGRA { 4 } else { 3 };
    let read_region = |samples: &mut [u8]| {
        let _permit = limits.resources().decode.acquire_cancel(cancel)?;
        let _native = jpeg_scratch(
            header.dimensions,
            header.progressive || header.multiscan,
            limits,
        )?;
        let read = if BGRA {
            vy_jpeg_read_region_bgra8
        } else {
            vy_jpeg_read_region_rgb8
        };
        codec_status(
            // SAFETY: slices and cancel token stay live; C++ validates all bounds.
            unsafe {
                read(
                    bytes.as_ptr(),
                    bytes.len(),
                    header.dimensions[0],
                    header.dimensions[1],
                    scale,
                    raw_x,
                    raw_y,
                    raw_w,
                    raw_h,
                    samples.as_mut_ptr(),
                    samples.len(),
                    cancelled,
                    std::ptr::from_ref(cancel).cast(),
                )
            },
            cancel,
            "JPEG truncated/malformed pixel data",
            "JPEG unsupported colour/coding",
        )?;
        Ok::<_, FormatError>(())
    };
    let rgba_size = limits.image_bytes(out_w, out_h, 4, 1)?;
    let reservation = limits.resources().ui.reserve(rgba_size)?;
    let mut pixels = vec![0; rgba_size];
    if BGRA && orientation == 1 {
        read_region(&mut pixels)?;
    } else {
        let size = limits.image_bytes(raw_w, raw_h, channels, 1)?;
        let _charge = limits.resources().cpu.reserve(size)?;
        let mut samples = vec![0; size];
        read_region(&mut samples)?;
        let raw_stride = raw_w as usize * channels;
        for (dy, row) in pixels.chunks_exact_mut(out_w as usize * 4).enumerate() {
            cancel.check()?;
            for (dx, dst) in row.chunks_exact_mut(4).enumerate() {
                let (sx, sy) = unorient_xy(
                    out_x as usize + dx,
                    out_y as usize + dy,
                    scaled_raw[0] as usize,
                    scaled_raw[1] as usize,
                    orientation,
                );
                let at = (sy - raw_y as usize) * raw_stride + (sx - raw_x as usize) * channels;
                dst[..channels].copy_from_slice(&samples[at..at + channels]);
                dst[3] = 255;
            }
        }
    }
    if !jpeg_display_profile::<BGRA>(&profile, header.gray, &mut pixels, limits, cancel)? {
        return Ok(None);
    }
    Ok(Some(([out_w, out_h], pixels, reservation)))
}

fn decode_jpeg_fit_8<const BGRA: bool>(
    bytes: &[u8],
    edge: u32,
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<Option<(JpegDisplay8, [u32; 2])>, FormatError> {
    let header = jpeg_header(bytes, limits, cancel)?;
    let orientation = header.orientation.unwrap_or(1);
    let other_colour = header.parts == 0 && header.colour.is_some_and(|c| c != 1);
    if !header.fast_metadata || other_colour || !(1..=8).contains(&orientation) {
        return Ok(None);
    }
    let oriented_full = crate::import::oriented_dimensions(header.dimensions, orientation);
    // Keep small full-resolution JPEGs on the standard retained viewing path.
    if !BGRA && oriented_full[0].max(oriented_full[1]) <= edge {
        return Ok(None);
    }
    let profile = assemble_jpeg_icc(&header, limits)?;
    let scale = jpeg_scale(header.dimensions, Some(edge));
    let raw = header.dimensions.map(|n| n.div_ceil(scale));
    let source = crate::import::oriented_dimensions(raw, orientation);
    let dimensions = fit_dimensions(source, edge)?;
    let size = limits.image_bytes(dimensions[0], dimensions[1], 4, 1)?;
    let reservation = limits.resources().ui.reserve(size)?;
    let mut pixels = if BGRA && source == dimensions && orientation == 1 {
        let mut pixels = vec![0; size];
        read_jpeg_8::<true>(bytes, &header, scale, &mut pixels, limits, cancel)?;
        pixels
    } else {
        let compact = decode_jpeg_rgb8(bytes, &header, Some(edge), limits, cancel)?;
        let [r, g, b] = if BGRA { [2, 1, 0] } else { [0, 1, 2] };
        let raw_w = raw[0] as usize;
        let raw_h = raw[1] as usize;
        let samples = &compact.samples[..];
        if source == dimensions {
            let mut pixels = vec![0; size];
            for (dy, row) in pixels
                .chunks_exact_mut(dimensions[0] as usize * 4)
                .enumerate()
            {
                cancel.check()?;
                for (dx, dst) in row.chunks_exact_mut(4).enumerate() {
                    let (sx, sy) = unorient_xy(dx, dy, raw_w, raw_h, orientation);
                    let at = (sy * raw_w + sx) * 3;
                    dst.copy_from_slice(&[samples[at + r], samples[at + g], samples[at + b], 255]);
                }
            }
            pixels
        } else {
            let linear = srgb8_linear_table();
            let oriented_sample = |dx, dy| {
                let (sx, sy) = unorient_xy(dx, dy, raw_w, raw_h, orientation);
                let at = (sy * raw_w + sx) * 3;
                [
                    linear[samples[at] as usize],
                    linear[samples[at + 1] as usize],
                    linear[samples[at + 2] as usize],
                    1.0,
                ]
            };
            let linear_sample = compact.sampler::<true>();
            if orientation == 1 {
                pack_reduced_display8::<true, false, BGRA>(
                    source,
                    dimensions,
                    size,
                    linear_sample,
                    cancel,
                )?
            } else {
                pack_reduced_display8::<true, false, BGRA>(
                    source,
                    dimensions,
                    size,
                    oriented_sample,
                    cancel,
                )?
            }
        }
    };
    if !jpeg_display_profile::<BGRA>(&profile, header.gray, &mut pixels, limits, cancel)? {
        return Ok(None);
    }
    Ok(Some(((dimensions, pixels, reservation), oriented_full)))
}

fn exif_thumbnail(exif: &[u8]) -> Option<&[u8]> {
    let tiff = exif.strip_prefix(b"Exif\0\0")?;
    let little = tiff.get(..4)? == b"II*\0";
    let short = |at: usize| {
        let bytes = tiff.get(at..at.checked_add(2)?)?.try_into().ok()?;
        Some(if little {
            u16::from_le_bytes(bytes)
        } else {
            u16::from_be_bytes(bytes)
        })
    };
    let long = |at: usize| {
        let bytes = tiff.get(at..at.checked_add(4)?)?.try_into().ok()?;
        Some(if little {
            u32::from_le_bytes(bytes)
        } else {
            u32::from_be_bytes(bytes)
        })
    };
    let ifd0 = long(4)? as usize;
    let next = ifd0.checked_add(2 + usize::from(short(ifd0)?) * 12)?;
    let ifd1 = long(next)? as usize;
    if ifd0 < 8 || ifd1 < 8 || (ifd0..next + 4).contains(&ifd1) {
        return None;
    }
    let mut offset = None;
    let mut length = None;
    let entries = usize::from(short(ifd1)?);
    let dir_end = ifd1.checked_add(2 + entries * 12 + 4)?;
    if long(dir_end - 4)? != 0 || (ifd1 < next + 4 && ifd0 < dir_end) {
        return None;
    }
    for index in 0..entries {
        let at = ifd1.checked_add(2 + index * 12)?;
        tiff.get(at..at.checked_add(12)?)?;
        let field = match short(at)? {
            0x0201 => &mut offset,
            0x0202 => &mut length,
            _ => continue,
        };
        if field.is_some() || short(at + 2)? != 4 || long(at + 4)? != 1 {
            return None;
        }
        *field = Some(long(at + 8)? as usize);
    }
    let offset = offset?;
    let end = offset.checked_add(length?)?;
    if offset < 8 || (offset < next + 4 && ifd0 < end) || (offset < dir_end && ifd1 < end) {
        return None;
    }
    tiff.get(offset..end)
}

fn preview_aspect([tw, th]: [u32; 2], [sw, sh]: [u32; 2]) -> bool {
    let lhs = u128::from(tw) * u128::from(sh);
    let rhs = u128::from(th) * u128::from(sw);
    lhs.abs_diff(rhs) * 100 <= 2 * rhs
}

pub(crate) fn decode_camera_jpeg(
    jpeg: &[u8],
    visible: [u32; 2],
    flip: u32,
    edge: Option<u32>,
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<Option<(CompactSrgb8, [u32; 2])>, FormatError> {
    use crate::import::oriented_dimensions;
    let raw_orientation = match flip {
        0 => 1,
        3 => 3,
        5 => 8,
        6 => 6,
        _ => return Ok(None),
    };
    limits.image_bytes(visible[0], visible[1], 4, 4)?;
    let header = jpeg_header(jpeg, limits, cancel)?;
    let source = oriented_dimensions(visible, raw_orientation);
    let orientation = match header.orientation {
        Some(orientation) => orientation,
        None if raw_orientation == 1 => 1,
        // If the stored aspect matches only the unrotated sensor, the camera
        // JPEG cannot already have received the quarter turn.
        None if raw_orientation >= 5
            && preview_aspect(header.dimensions, visible)
            && !preview_aspect(header.dimensions, source) =>
        {
            raw_orientation
        }
        None => return Ok(None),
    };
    if !header.srgb()
        || header.dimensions[0].max(header.dimensions[1]) < 160
        || !preview_aspect(oriented_dimensions(header.dimensions, orientation), source)
    {
        return Ok(None);
    }
    let compact = decode_jpeg_rgb8(jpeg, &header, edge, limits, cancel)?;
    Ok(Some((
        compact.oriented(orientation, limits, cancel)?,
        source,
    )))
}

pub(crate) fn embedded_exif_jpeg(
    prefix: &[u8],
    edge: u32,
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<Option<(CompactSrgb8, [u32; 2])>, FormatError> {
    use crate::import::oriented_dimensions;
    let main = jpeg_header(prefix, limits, cancel)?;
    let Some(jpeg) = main.exif.filter(|_| main.srgb()).and_then(exif_thumbnail) else {
        return Ok(None);
    };
    let child = jpeg_header(jpeg, limits, cancel)?;
    let orientation = main.orientation.unwrap_or(1);
    let source = oriented_dimensions(main.dimensions, orientation);
    let sampled = oriented_dimensions(child.dimensions, orientation);
    let min_edge = if edge > 256 {
        edge.min(source[0].max(source[1])).max(160)
    } else {
        160
    };
    if !child.srgb()
        || child.orientation.is_some_and(|value| value != orientation)
        || sampled[0].max(sampled[1]) < min_edge
        || sampled[0] > source[0]
        || sampled[1] > source[1]
        || !preview_aspect(sampled, source)
    {
        return Ok(None);
    }
    let compact = decode_jpeg_rgb8(jpeg, &child, Some(edge), limits, cancel)?;
    Ok(Some((
        compact.oriented(orientation, limits, cancel)?,
        source,
    )))
}

pub(crate) fn fit_compact(
    compact: &CompactSrgb8,
    edge: u32,
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<crate::Srgb8Fit, FormatError> {
    let dimensions = fit_dimensions(compact.dimensions, edge)?;
    let size = limits.image_bytes(dimensions[0], dimensions[1], 4, 1)?;
    let reservation = limits.resources().ui.reserve(size)?;
    let rgba = compact.pack_fit(dimensions, size, cancel)?;
    Ok(crate::Srgb8Fit {
        dimensions,
        rgba,
        reservation,
    })
}

fn cache_jpeg_bound(
    [width, height]: [u32; 2],
    limits: &ResourceLimits,
) -> Result<usize, FormatError> {
    if width.max(height) > 2560 {
        return Err(FormatError::InvalidData("cache JPEG dimensions"));
    }
    Ok(limits
        .image_bytes(width, height, 4, 1)?
        .checked_add(65_536)
        .ok_or(CoreError::SizeOverflow)?)
}

/// Encode opaque RGBA8 to the bounded Q82 4:2:0 disk-cache payload (not an export).
pub fn encode_thumbnail_jpeg(
    rgba: &[u8],
    dimensions: [u32; 2],
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<limits::OwnedBuffer<u8>, FormatError> {
    cancel.check()?;
    let [width, height] = dimensions;
    let capacity = cache_jpeg_bound(dimensions, limits)?;
    limits.check_buffer(capacity)?;
    if rgba.len() != capacity - 65_536 {
        return Err(FormatError::InvalidData("cache JPEG RGBA length"));
    }
    let _permit = limits.resources().decode.acquire_cancel(cancel)?;
    let rgb_size = limits.image_bytes(width, height, 3, 1)?;
    let _rgb = limits.resources().scratch.reserve(rgb_size)?;
    let _native = limits.resources().scratch.reserve(1 << 20)?;
    let charge = limits.resources().scratch.reserve(capacity)?;
    let mut rgb = Vec::with_capacity(rgb_size);
    for row in rgba.chunks_exact(width as usize * 4) {
        cancel.check()?;
        for pixel in row.chunks_exact(4) {
            if pixel[3] != 255 {
                return Err(FormatError::InvalidData("cache JPEG requires opaque RGBA"));
            }
            rgb.extend_from_slice(&pixel[..3]);
        }
    }
    let mut output = vec![0; capacity];
    let mut written = 0;
    codec_status(
        // SAFETY: charged buffers remain live for this bounded synchronous call.
        unsafe {
            vy_jpeg_write_thumb(
                rgb.as_ptr(),
                rgb.len(),
                width,
                height,
                output.as_mut_ptr(),
                capacity,
                &mut written,
                cancelled,
                std::ptr::from_ref(cancel).cast(),
            )
        },
        cancel,
        "cache JPEG encoding failed",
        "cache JPEG encoding unsupported",
    )?;
    if written == 0 || written > capacity {
        return Err(FormatError::InvalidData("cache JPEG output length"));
    }
    output.truncate(written);
    owned(output, charge)
}

/// Decode a bounded cache payload to exactly the expected dimensions, never applying metadata.
pub fn decode_thumbnail_jpeg(
    jpeg: &[u8],
    dimensions: [u32; 2],
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<crate::Srgb8Fit, FormatError> {
    cancel.check()?;
    limits.check_input(jpeg.len())?;
    if jpeg.len() > cache_jpeg_bound(dimensions, limits)? {
        return Err(FormatError::InvalidData("cache JPEG length"));
    }
    let header = jpeg_header(jpeg, limits, cancel)?;
    if header.dimensions != dimensions
        || !header.srgb()
        || !matches!(header.orientation, None | Some(1))
    {
        return Err(FormatError::InvalidData("cache JPEG header"));
    }
    let compact = decode_jpeg_rgb8(jpeg, &header, None, limits, cancel)?;
    fit_compact(&compact, dimensions[0].max(dimensions[1]), limits, cancel)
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

fn srgb8_sampler(raster: &Raster) -> impl Fn(usize, usize) -> [f32; 4] + Sync + '_ {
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

fn srgb16_linear_table() -> &'static [f32; 65536] {
    static TABLE: std::sync::OnceLock<Box<[f32; 65536]>> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        let mut table = vec![0.0f32; 65536].into_boxed_slice();
        for (i, slot) in table.iter_mut().enumerate() {
            *slot = srgb_decode(i as f32 / 65535.0);
        }
        table.try_into().expect("65536 entries")
    })
}

fn srgb16_sampler(raster: &Raster) -> impl Fn(usize, usize) -> [f32; 4] + Sync + '_ {
    let linear = srgb16_linear_table();
    let width = raster.width as usize;
    move |x, y| {
        let at = (y * width + x) * 4;
        let pixel = &raster.samples[at..at + 4];
        [
            linear[pixel[0] as usize],
            linear[pixel[1] as usize],
            linear[pixel[2] as usize],
            f32::from(pixel[3]) / 65535.0,
        ]
    }
}

fn oriented_srgb16_sampler(raster: &Raster) -> impl Fn(usize, usize) -> [f32; 4] + Sync + '_ {
    let linear = srgb16_linear_table();
    let width = raster.width as usize;
    let height = raster.height as usize;
    let orientation = raster.orientation;
    move |dx, dy| {
        let (sx, sy) = unorient_xy(dx, dy, width, height, orientation);
        let at = (sy * width + sx) * 4;
        let pixel = &raster.samples[at..at + 4];
        [
            linear[pixel[0] as usize],
            linear[pixel[1] as usize],
            linear[pixel[2] as usize],
            f32::from(pixel[3]) / 65535.0,
        ]
    }
}

impl CompactSrgb8 {
    pub(crate) fn from_rgba8(
        dimensions: [u32; 2],
        samples: Vec<u8>,
        charge: limits::Reservation,
    ) -> Result<Self, FormatError> {
        let expected = (dimensions[0] as usize)
            .checked_mul(dimensions[1] as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or(CoreError::SizeOverflow)?;
        if samples.len() != expected {
            return Err(FormatError::InvalidData("sRGB8 sample length mismatch"));
        }
        Ok(Self {
            dimensions,
            channels: 4,
            samples: owned(samples, charge)?,
        })
    }

    fn oriented(
        self,
        orientation: u32,
        limits: &ResourceLimits,
        cancel: &CancelToken,
    ) -> Result<Self, FormatError> {
        cancel.check()?;
        if orientation == 1 {
            return Ok(self);
        }
        let [w, h] = self.dimensions;
        let dimensions = crate::import::oriented_dimensions(self.dimensions, orientation);
        let charge = limits.resources().cpu.reserve(self.samples.len())?;
        let mut samples = Vec::with_capacity(self.samples.len());
        for y in 0..dimensions[1] {
            cancel.check()?;
            for x in 0..dimensions[0] {
                let (sx, sy) = match orientation {
                    2 => (w - 1 - x, y),
                    3 => (w - 1 - x, h - 1 - y),
                    4 => (x, h - 1 - y),
                    5 => (y, x),
                    6 => (y, h - 1 - x),
                    7 => (w - 1 - y, h - 1 - x),
                    8 => (w - 1 - y, x),
                    _ => return Err(FormatError::InvalidData("JPEG orientation")),
                };
                let at = (sy as usize * w as usize + sx as usize) * self.channels;
                samples.extend_from_slice(&self.samples[at..at + self.channels]);
            }
        }
        Ok(Self {
            dimensions,
            channels: self.channels,
            samples: owned(samples, charge)?,
        })
    }
    fn rgba(&self, pixel: &[u8]) -> [u8; 4] {
        match pixel {
            [g] => [*g, *g, *g, 255],
            [g, a] => [*g, *g, *g, *a],
            [r, g, b] => [*r, *g, *b, 255],
            [r, g, b, a] => [*r, *g, *b, *a],
            _ => unreachable!("admitted sRGB channel count"),
        }
    }

    fn sampler<const RGB: bool>(&self) -> impl Fn(usize, usize) -> [f32; 4] + Sync + '_ {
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
            pack_reduced_srgb8::<true, false>(
                self.dimensions,
                dimensions,
                size,
                self.sampler::<true>(),
                cancel,
            )
        } else {
            pack_reduced_srgb8::<false, false>(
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

fn unorient_xy(
    dx: usize,
    dy: usize,
    width: usize,
    height: usize,
    orientation: u32,
) -> (usize, usize) {
    match orientation {
        1 => (dx, dy),
        2 => (width - 1 - dx, dy),
        3 => (width - 1 - dx, height - 1 - dy),
        4 => (dx, height - 1 - dy),
        5 => (dy, dx),
        6 => (dy, height - 1 - dx),
        7 => (width - 1 - dy, height - 1 - dx),
        8 => (width - 1 - dy, dx),
        _ => (dx, dy),
    }
}

fn oriented_srgb8_sampler(raster: &Raster) -> impl Fn(usize, usize) -> [f32; 4] + Sync + '_ {
    let linear = srgb8_linear_table();
    let width = raster.width as usize;
    let height = raster.height as usize;
    let orientation = raster.orientation;
    move |dx, dy| {
        let (sx, sy) = unorient_xy(dx, dy, width, height, orientation);
        let at = (sy * width + sx) * 4;
        let pixel = &raster.samples[at..at + 4];
        let [r, g, b] = [pixel[0], pixel[1], pixel[2]].map(|v| linear[usize::from(v >> 8)]);
        [r, g, b, f32::from(pixel[3]) / 65535.0]
    }
}

fn copy_srgb8_oriented(
    raster: &Raster,
    straight: bool,
    bytes: &mut [u8],
    cancel: &CancelToken,
) -> Result<(), FormatError> {
    if raster.orientation == 1 && !straight {
        return copy_srgb8(raster, bytes, cancel);
    }
    if bytes.len() != raster.samples.len() {
        return Err(CoreError::InvalidParameter("sRGB display buffer size").into());
    }
    let width = raster.width as usize;
    let height = raster.height as usize;
    let [out_w, out_h] =
        crate::import::oriented_dimensions([raster.width, raster.height], raster.orientation)
            .map(|n| n as usize);
    let orientation = raster.orientation;
    for (dy, dst_row) in bytes.chunks_exact_mut(out_w * 4).enumerate().take(out_h) {
        cancel.check()?;
        for (dx, pixel) in dst_row.chunks_exact_mut(4).enumerate() {
            let (sx, sy) = unorient_xy(dx, dy, width, height, orientation);
            let at = (sy * width + sx) * 4;
            let sample = &raster.samples[at..at + 4];
            let rgba = [sample[0], sample[1], sample[2], sample[3]].map(|v| (v >> 8) as u8);
            pixel.copy_from_slice(&if straight {
                rgba
            } else {
                premultiply_srgb8(rgba)
            });
        }
    }
    Ok(())
}

pub(crate) fn pack_srgb8_fit(
    raster: &Raster,
    dimensions: [u32; 2],
    size: usize,
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<Option<Vec<u8>>, FormatError> {
    let source =
        crate::import::oriented_dimensions([raster.width, raster.height], raster.orientation);
    let has_icc = !raster.profile.is_empty();
    let mut bytes = if source == dimensions {
        let mut bytes = vec![0; size];
        copy_srgb8_oriented(raster, has_icc, &mut bytes, cancel)?;
        bytes
    } else if raster.eight_bit {
        if has_icc {
            if raster.orientation == 1 {
                pack_reduced_srgb8::<false, true>(
                    source,
                    dimensions,
                    size,
                    srgb8_sampler(raster),
                    cancel,
                )?
            } else {
                pack_reduced_srgb8::<false, true>(
                    source,
                    dimensions,
                    size,
                    oriented_srgb8_sampler(raster),
                    cancel,
                )?
            }
        } else if raster.orientation == 1 {
            pack_reduced_srgb8::<false, false>(
                source,
                dimensions,
                size,
                srgb8_sampler(raster),
                cancel,
            )?
        } else {
            pack_reduced_srgb8::<false, false>(
                source,
                dimensions,
                size,
                oriented_srgb8_sampler(raster),
                cancel,
            )?
        }
    } else if has_icc {
        if raster.orientation == 1 {
            pack_reduced_srgb8::<false, true>(
                source,
                dimensions,
                size,
                srgb16_sampler(raster),
                cancel,
            )?
        } else {
            pack_reduced_srgb8::<false, true>(
                source,
                dimensions,
                size,
                oriented_srgb16_sampler(raster),
                cancel,
            )?
        }
    } else if raster.orientation == 1 {
        pack_reduced_srgb8::<false, false>(
            source,
            dimensions,
            size,
            srgb16_sampler(raster),
            cancel,
        )?
    } else {
        pack_reduced_srgb8::<false, false>(
            source,
            dimensions,
            size,
            oriented_srgb16_sampler(raster),
            cancel,
        )?
    };
    if has_icc {
        match crate::icc::transform_rgba8_to_srgb_in(
            &raster.profile,
            raster.gray,
            &mut bytes,
            limits.resources(),
            cancel,
        ) {
            Ok(()) => {}
            Err(FormatError::Core(CoreError::Cancelled)) => {
                return Err(FormatError::Core(CoreError::Cancelled));
            }
            // Fall back to canonical float normalization for unsupported or invalid ICC profiles.
            Err(_) => return Ok(None),
        }
        for pixel in bytes.chunks_exact_mut(4) {
            if pixel[3] != 255 {
                let premul = premultiply_srgb8([pixel[0], pixel[1], pixel[2], pixel[3]]);
                pixel.copy_from_slice(&premul);
            }
        }
    }
    Ok(Some(bytes))
}

fn pack_reduced_srgb8<const OPAQUE: bool, const STRAIGHT: bool>(
    source: [u32; 2],
    dimensions: [u32; 2],
    size: usize,
    sample: impl Fn(usize, usize) -> [f32; 4] + Sync,
    cancel: &CancelToken,
) -> Result<Vec<u8>, FormatError> {
    pack_reduced_display8::<OPAQUE, STRAIGHT, false>(source, dimensions, size, sample, cancel)
}

pub(crate) fn pack_reduced_bgra8_from_straight_bgra(
    source: [u32; 2],
    dimensions: [u32; 2],
    size: usize,
    bgra: &[u8],
    cancel: &CancelToken,
) -> Result<Vec<u8>, FormatError> {
    let linear = srgb8_linear_table();
    let width = source[0] as usize;
    let sample = move |x: usize, y: usize| {
        let at = (y * width + x) * 4;
        let pixel = &bgra[at..at + 4];
        [
            linear[pixel[2] as usize],
            linear[pixel[1] as usize],
            linear[pixel[0] as usize],
            f32::from(pixel[3]) / 255.0,
        ]
    };
    pack_reduced_display8::<false, false, true>(source, dimensions, size, sample, cancel)
}

fn pack_reduced_display8<const OPAQUE: bool, const STRAIGHT: bool, const BGRA: bool>(
    source: [u32; 2],
    dimensions @ [width, height]: [u32; 2],
    size: usize,
    sample: impl Fn(usize, usize) -> [f32; 4] + Sync,
    cancel: &CancelToken,
) -> Result<Vec<u8>, FormatError> {
    let mut bytes = vec![0; size];
    let wanted = if u64::from(source[0]) * u64::from(source[1]) >= 4_000_000 && height >= 32 {
        std::thread::available_parallelism()
            .map_or(1, usize::from)
            .min(8)
            .min(height as usize)
    } else {
        1
    };
    let quota = FitHelpers::take(wanted - 1);
    let stride = width as usize * 4;
    let rows = (height as usize).div_ceil(quota.0 + 1);
    let write_band = |start: usize, band: &mut [u8]| {
        let end = start + band.len() / stride;
        let mut pixels = band.chunks_exact_mut(4);
        reduce_rows::<OPAQUE, STRAIGHT>(
            source,
            dimensions,
            start as u32..end as u32,
            &sample,
            |mut pixel| {
                if BGRA {
                    pixel.swap(0, 2);
                }
                pixels.next().unwrap().copy_from_slice(&pixel);
            },
            cancel,
        )
    };
    if rows >= height as usize {
        write_band(0, &mut bytes)?;
    } else {
        std::thread::scope(|scope| {
            let mut bands = bytes.chunks_mut(rows * stride).enumerate();
            let (_, first) = bands.next().unwrap();
            let mut helpers = Vec::with_capacity(quota.0);
            for (index, band) in bands {
                let write = &write_band;
                helpers.push(scope.spawn(move || write(index * rows, band)));
            }
            let mut result = write_band(0, first);
            for helper in helpers {
                result = result.and(helper.join().expect("Fit worker panicked"));
            }
            result
        })?;
    }
    cancel.check()?;
    Ok(bytes)
}

struct FitHelpers(usize);

static FIT_HELPERS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

impl FitHelpers {
    fn take(wanted: usize) -> Self {
        use std::sync::atomic::Ordering::Relaxed;
        if wanted == 0 {
            return Self(0);
        }
        let max = std::thread::available_parallelism()
            .map_or(1, usize::from)
            .min(8)
            - 1;
        let mut used = FIT_HELPERS.load(Relaxed);
        loop {
            let take = wanted.min(max.saturating_sub(used));
            if take == 0 {
                return Self(0);
            }
            match FIT_HELPERS.compare_exchange_weak(used, used + take, Relaxed, Relaxed) {
                Ok(_) => return Self(take),
                Err(current) => used = current,
            }
        }
    }
}

impl Drop for FitHelpers {
    fn drop(&mut self) {
        FIT_HELPERS.fetch_sub(self.0, std::sync::atomic::Ordering::Relaxed);
    }
}

fn reduce_rows<const OPAQUE: bool, const STRAIGHT: bool>(
    [width, height]: [u32; 2],
    [out_width, out_height]: [u32; 2],
    rows: std::ops::Range<u32>,
    sample: &impl Fn(usize, usize) -> [f32; 4],
    mut write: impl FnMut([u8; 4]),
    cancel: &CancelToken,
) -> Result<(), FormatError> {
    let step = (width / out_width) as usize;
    let extra = u64::from(width % out_width);
    let mut until_check = 4096;
    for row in rows {
        cancel.check()?;
        let top = (u64::from(row) * u64::from(height) / u64::from(out_height)) as usize;
        let bottom = (u64::from(row + 1) * u64::from(height) / u64::from(out_height)) as usize;
        let mut left = 0;
        let mut remainder = 0;
        for _ in 0..out_width {
            let mut right = left + step;
            remainder += extra;
            if remainder >= u64::from(out_width) {
                remainder -= u64::from(out_width);
                right += 1;
            }
            let count = ((right - left) as u64 * (bottom - top) as u64) as f64;
            if OPAQUE {
                let mut total = [0f64; 3];
                let mut group = [0f32; 3];
                let mut group_len = 0;
                visit_fit_box(
                    left..right,
                    top..bottom,
                    &mut until_check,
                    cancel,
                    sample,
                    |pixel| {
                        for channel in 0..3 {
                            group[channel] += pixel[channel];
                        }
                        group_len += 1;
                        if group_len == 64 {
                            for channel in 0..3 {
                                total[channel] += f64::from(group[channel]);
                            }
                            group = [0.0; 3];
                            group_len = 0;
                        }
                    },
                )?;
                let average = std::array::from_fn::<_, 3, _>(|channel| {
                    (total[channel] + f64::from(group[channel])) / count
                });
                let lo = display_srgb8(
                    average.map(|value| ((value - 0.000004) as f32).next_down().max(0.0)),
                    1.0,
                );
                let hi = display_srgb8(
                    average.map(|value| ((value + 0.000004) as f32).next_up().min(1.0)),
                    1.0,
                );
                if lo == hi {
                    write(lo);
                    left = right;
                    continue;
                }
            }
            let mut sum = [0f64; 4];
            visit_fit_box(
                left..right,
                top..bottom,
                &mut until_check,
                cancel,
                sample,
                |pixel| {
                    for channel in 0..3 {
                        sum[channel] += f64::from(pixel[channel]) * f64::from(pixel[3]);
                    }
                    sum[3] += f64::from(pixel[3]);
                },
            )?;
            let rgb = if sum[3] > 0.0 {
                [sum[0], sum[1], sum[2]].map(|value| (value / sum[3]) as f32)
            } else {
                [0.0; 3]
            };
            let alpha = (sum[3] / count) as f32;
            let pixel = if STRAIGHT {
                let [r, g, b, _] = display_srgb8(rgb, 1.0);
                [r, g, b, (alpha * 255.0).round_ties_even() as u8]
            } else {
                display_srgb8(rgb, alpha)
            };
            write(pixel);
            left = right;
        }
    }
    Ok(())
}

fn visit_fit_box(
    columns: std::ops::Range<usize>,
    rows: std::ops::Range<usize>,
    until_check: &mut usize,
    cancel: &CancelToken,
    sample: &impl Fn(usize, usize) -> [f32; 4],
    mut add: impl FnMut([f32; 4]),
) -> Result<(), FormatError> {
    for row in rows {
        for column in columns.clone() {
            *until_check -= 1;
            if *until_check == 0 {
                cancel.check()?;
                *until_check = 4096;
            }
            add(sample(column, row));
        }
    }
    Ok(())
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
    fn progressive_jpeg_requires_full_frame_scratch() {
        let jpeg = include_bytes!("../tests/data/common-raster/progressive.jpg");
        let cancel = CancelToken::default();
        let header = jpeg_header(jpeg, &ResourceLimits::default(), &cancel).unwrap();
        assert!(header.progressive);
        let [width, height] = header
            .dimensions
            .map(|side| (side as usize).next_multiple_of(32));
        let full_frame = width * height * 8 + (1 << 20);
        let with_scratch = |budget| {
            ResourceLimits::default()
                .with_resources(limits::Resources::new(8 << 20, budget, 1, 1).unwrap())
        };
        for budget in [full_frame - 1, full_frame] {
            let limits = with_scratch(budget);
            let result = decode_jpeg_viewing(jpeg, &limits, &cancel, None);
            if budget == full_frame {
                assert!(result.is_ok());
                assert_eq!(limits.resources().scratch.peak(), full_frame);
            } else {
                assert!(matches!(
                    result,
                    Err(FormatError::Core(CoreError::ResourceLimit(_)))
                ));
            }
        }
        assert!(jpeg_scratch([6000, 4000], true, &with_scratch(32 << 20)).is_err());
    }

    #[test]
    fn direct_jpeg_matches_integer_decode_at_every_scale() {
        let limits = ResourceLimits::default();
        let cancel = CancelToken::default();
        for jpeg in [
            include_bytes!("../tests/data/common-raster/baseline.jpg").as_slice(),
            include_bytes!("../tests/data/common-raster/progressive.jpg").as_slice(),
            include_bytes!("../tests/data/common-raster/gray.jpg").as_slice(),
            include_bytes!("../tests/data/common-raster/exif-srgb.jpg").as_slice(),
        ] {
            let header = jpeg_header(jpeg, &limits, &cancel).unwrap();
            let long = header.dimensions[0].max(header.dimensions[1]);
            for scale in [1, 2, 4, 8] {
                let edge = long.div_ceil(scale);
                if jpeg_scale(header.dimensions, Some(edge)) != scale {
                    continue;
                }
                let (actual, dimensions) =
                    decode_jpeg_viewing(jpeg, &limits, &cancel, Some(edge)).unwrap();
                let ViewingPixels::Srgb8(actual) = actual else {
                    panic!("JPEG not compact at scale {scale}");
                };
                let (reference, expected) =
                    decode_jpeg_preview(jpeg, &limits, &cancel, edge).unwrap();
                assert_eq!(dimensions, expected);
                assert_eq!(actual.dimensions, [reference.width, reference.height]);
                for (rgb8, rgba16) in actual
                    .samples
                    .chunks_exact(3)
                    .zip(reference.samples.chunks_exact(4))
                {
                    assert_eq!(
                        rgb8.iter()
                            .map(|value| u16::from(*value) * 257)
                            .collect::<Vec<_>>(),
                        rgba16[..3]
                    );
                    assert_eq!(rgba16[3], u16::MAX);
                }
            }
        }
        for jpeg in [
            include_bytes!("../tests/data/common-raster/tagged.jpg").as_slice(),
            include_bytes!("../tests/data/common-raster/exif-uncalibrated.jpg").as_slice(),
            include_bytes!("../tests/data/common-raster/pattern-oriented.jpg").as_slice(),
        ] {
            assert!(matches!(
                decode_jpeg_viewing(jpeg, &limits, &cancel, None).unwrap().0,
                ViewingPixels::Integer(_)
            ));
        }
    }

    #[test]
    fn large_fit_matches_scalar_at_zero_byte_delta() {
        let cancel = CancelToken::default();
        let source = [2399, 1769];
        let dimensions = [61, 44];
        let size = (dimensions[0] * dimensions[1] * 4) as usize;
        let lut = srgb8_linear_table();
        for opaque in [false, true] {
            let sample = |x: usize, y: usize| {
                let code = x.wrapping_mul(1019) ^ y.wrapping_mul(11939);
                [
                    lut[code & 255],
                    lut[(code >> 4) & 255],
                    lut[(code >> 11) & 255],
                    if opaque {
                        1.0
                    } else {
                        (code % 11) as f32 / 10.0
                    },
                ]
            };
            let mut expected = Vec::with_capacity(size);
            write_reduced_preview(
                source,
                dimensions,
                sample,
                |rgb, alpha| {
                    expected.extend(display_srgb8(rgb, alpha));
                },
                &cancel,
            )
            .unwrap();
            let actual = if opaque {
                pack_reduced_srgb8::<true, false>(source, dimensions, size, sample, &cancel)
            } else {
                pack_reduced_srgb8::<false, false>(source, dimensions, size, sample, &cancel)
            };
            assert_eq!(actual.unwrap(), expected);
        }
        let calls = std::cell::Cell::new(0);
        let result = reduce_rows::<true, false>(
            source,
            [1, 1],
            0..1,
            &|_, _| {
                calls.set(calls.get() + 1);
                if calls.get() == 7 {
                    cancel.cancel();
                }
                [0.5; 4]
            },
            |_| panic!("cancelled box was published"),
            &cancel,
        );
        assert!(result.is_err());
        assert!(calls.get() < 4096);
    }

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
                    pack_srgb8_fit(&reference, dimensions, size, &limits, &cancel)
                        .unwrap()
                        .unwrap()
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

    #[test]
    fn pack_srgb8_fit_handles_all_orientations_icc_and_invalid_profile() {
        let limits = ResourceLimits::default();
        let cancel = CancelToken::default();
        let policy = ProfilePolicy::ExplicitDefaultSRgb;
        let icc_profile = decode_jpeg(
            include_bytes!("../tests/data/common-raster/tagged.jpg"),
            &limits,
            &cancel,
        )
        .unwrap()
        .profile;
        assert!(!icc_profile.is_empty());

        for has_icc in [false, true] {
            for orientation in 1..=8u32 {
                let (w, h) = (6u32, 4u32);
                let mut samples = Vec::with_capacity((w * h * 4) as usize);
                for y in 0..h {
                    for x in 0..w {
                        let r = ((x * 41 + y * 13) % 256) as u16 * 257;
                        let g = ((x * 19 + y * 53 + 20) % 256) as u16 * 257;
                        let b = ((x * 7 + y * 29 + 90) % 256) as u16 * 257;
                        let a = if (x + y) % 3 == 0 {
                            180 * 257
                        } else {
                            u16::MAX
                        };
                        samples.extend([r, g, b, a]);
                    }
                }
                let charge = limits
                    .resources()
                    .cpu
                    .reserve(samples.capacity() * 2)
                    .unwrap();
                let profile = if has_icc {
                    copy_profile(&icc_profile, &limits).unwrap()
                } else {
                    copy_profile(&[], &limits).unwrap()
                };
                let raster = Raster {
                    width: w,
                    height: h,
                    samples: owned(samples, charge).unwrap(),
                    profile,
                    eight_bit: true,
                    gray: false,
                    orientation,
                    associated: false,
                    declared_srgb: !has_icc,
                    other_colour: false,
                    detail: "fit_srgb8 fixture".into(),
                };
                let (full, _, _) =
                    normalize(&raster, &policy, &limits, &cancel, &mut Vec::new()).unwrap();
                let oriented = [full.width(), full.height()];
                for edge in [2, oriented[0].max(oriented[1])] {
                    let dims = fit_dimensions(oriented, edge).unwrap();
                    let size = (dims[0] * dims[1] * 4) as usize;
                    let actual = pack_srgb8_fit(&raster, dims, size, &limits, &cancel)
                        .unwrap()
                        .expect("expected direct sRGB8 fit");
                    let reduced = preview_frame(full.clone(), edge, &limits, &cancel).unwrap();
                    let mut expected = Vec::with_capacity(size);
                    for px in reduced.pixels().chunks_exact(4) {
                        let a = px[3];
                        let straight_srgb = visualysium_core::colour::from_working(
                            [px[0], px[1], px[2]],
                            visualysium_core::colour::RgbSpace::LinearRec709,
                        );
                        expected.extend(display_srgb8(straight_srgb, a));
                    }
                    assert_eq!(actual.len(), expected.len());
                    let tol = if has_icc && edge < oriented[0].max(oriented[1]) {
                        16
                    } else {
                        1
                    };
                    for (a, b) in actual.chunks_exact(4).zip(expected.chunks_exact(4)) {
                        assert_eq!(
                            a[3], b[3],
                            "alpha mismatch has_icc={has_icc} o={orientation}"
                        );
                        for c in 0..3 {
                            assert!(
                                a[c].abs_diff(b[c]) <= tol,
                                "channel {c} mismatch {a:?} vs {b:?} has_icc={has_icc} o={orientation} edge={edge}"
                            );
                        }
                    }
                }
            }
        }

        // Malformed ICC falls back safely to Ok(None) so canonical float normalize handles it.
        let charge = limits.resources().cpu.reserve(4 * 2).unwrap();
        let bad = Raster {
            width: 1,
            height: 1,
            samples: owned(vec![u16::MAX; 4], charge).unwrap(),
            profile: copy_profile(b"not-a-valid-icc-profile", &limits).unwrap(),
            eight_bit: true,
            gray: false,
            orientation: 1,
            associated: false,
            declared_srgb: false,
            other_colour: false,
            detail: "bad icc".into(),
        };
        assert!(pack_srgb8_fit(&bad, [1, 1], 4, &limits, &cancel)
            .unwrap()
            .is_none());
    }

    fn encode_test_jpeg(width: u32, height: u32, orientation: Option<u16>) -> Vec<u8> {
        let mut rgb = Vec::with_capacity((width * height * 3) as usize);
        for y in 0..height {
            for x in 0..width {
                rgb.push(((x * 7 + y * 3) % 256) as u8);
                rgb.push(((x * 5 + y * 11 + 40) % 256) as u8);
                rgb.push(((x * 13 + y * 17 + 120) % 256) as u8);
            }
        }
        let mut out = vec![0u8; (width * height * 3).max(4096) as usize + 65536];
        let mut written = 0usize;
        let cancel = CancelToken::default();
        let status = unsafe {
            vy_jpeg_write_thumb(
                rgb.as_ptr(),
                rgb.len(),
                width,
                height,
                out.as_mut_ptr(),
                out.len(),
                &mut written,
                cancelled,
                std::ptr::from_ref(&cancel).cast(),
            )
        };
        assert_eq!(status, 0);
        out.truncate(written);
        let Some(orient) = orientation else {
            return out;
        };
        // Minimal little-endian APP1 Exif header with a single Orientation tag (0x0112).
        let mut exif = Vec::new();
        exif.extend_from_slice(b"Exif\0\0");
        exif.extend_from_slice(b"II");
        exif.extend_from_slice(&42u16.to_le_bytes());
        exif.extend_from_slice(&8u32.to_le_bytes());
        exif.extend_from_slice(&1u16.to_le_bytes());
        exif.extend_from_slice(&0x0112u16.to_le_bytes());
        exif.extend_from_slice(&3u16.to_le_bytes());
        exif.extend_from_slice(&1u32.to_le_bytes());
        exif.extend_from_slice(&orient.to_le_bytes());
        exif.extend_from_slice(&0u16.to_le_bytes());
        exif.extend_from_slice(&0u32.to_le_bytes());
        let mut with_exif = Vec::with_capacity(out.len() + exif.len() + 4);
        with_exif.extend_from_slice(&out[..2]);
        with_exif.extend_from_slice(&[0xFF, 0xE1]);
        with_exif.extend_from_slice(&((exif.len() + 2) as u16).to_be_bytes());
        with_exif.extend_from_slice(&exif);
        with_exif.extend_from_slice(&out[2..]);
        with_exif
    }

    #[test]
    fn jpeg_detail_srgb8_matches_full_decode_across_orientations_icc_and_mips() {
        let limits = ResourceLimits::default();
        let cancel = CancelToken::default();
        let policy = ProfilePolicy::ExplicitDefaultSRgb;

        // 1. Odd dimensions + all 8 EXIF orientations at mip 0 with non-iMCU-aligned ROI.
        for orientation in 1..=8u16 {
            let jpeg = encode_test_jpeg(103, 77, Some(orientation));
            let raster = decode_jpeg(&jpeg, &limits, &cancel).unwrap();
            let (full, _, _) =
                normalize(&raster, &policy, &limits, &cancel, &mut Vec::new()).unwrap();
            let dims = [full.width(), full.height()];
            let roi = RectI {
                x: 19,
                y: 13,
                width: 47,
                height: 39,
            };
            let detail = decode_jpeg_detail_srgb8(&jpeg, dims, roi, 0, &limits, &cancel)
                .unwrap()
                .expect("expected cropped JPEG ROI");
            assert_eq!(detail.dimensions, [roi.width, roi.height]);
            for dy in 0..roi.height {
                for dx in 0..roi.width {
                    let full_at =
                        (((roi.y as u32 + dy) * dims[0] + (roi.x as u32 + dx)) * 4) as usize;
                    let px = &full.pixels()[full_at..full_at + 4];
                    let straight = visualysium_core::colour::from_working(
                        [px[0], px[1], px[2]],
                        visualysium_core::colour::RgbSpace::LinearRec709,
                    );
                    let expected = display_srgb8(straight, px[3]);
                    let det_at = ((dy * roi.width + dx) * 4) as usize;
                    let actual = &detail.rgba[det_at..det_at + 4];
                    assert_eq!(actual[3], 255);
                    for c in 0..3 {
                        assert!(
                            actual[c].abs_diff(expected[c]) <= 1,
                            "orient={orientation} ({dx},{dy}) ch={c}: got {actual:?} expected {expected:?}"
                        );
                    }
                }
            }
        }

        // 2. Embedded ICC + progressive + oriented real fixtures across mip 0 and mip 1.
        for jpeg in [
            include_bytes!("../tests/data/common-raster/tagged.jpg").as_slice(),
            include_bytes!("../tests/data/common-raster/progressive.jpg").as_slice(),
            include_bytes!("../tests/data/common-raster/pattern-oriented.jpg").as_slice(),
        ] {
            let raster = decode_jpeg(jpeg, &limits, &cancel).unwrap();
            let (full, _, _) =
                normalize(&raster, &policy, &limits, &cancel, &mut Vec::new()).unwrap();
            let dims = [full.width(), full.height()];
            let roi = RectI {
                x: 0,
                y: 0,
                width: dims[0],
                height: dims[1],
            };
            let detail = decode_jpeg_detail_srgb8(jpeg, dims, roi, 0, &limits, &cancel)
                .unwrap()
                .expect("expected fixture ROI");
            assert_eq!(detail.dimensions, dims);
            for (actual, px) in detail
                .rgba
                .chunks_exact(4)
                .zip(full.pixels().chunks_exact(4))
            {
                let straight = visualysium_core::colour::from_working(
                    [px[0], px[1], px[2]],
                    visualysium_core::colour::RgbSpace::LinearRec709,
                );
                let expected = display_srgb8(straight, px[3]);
                for c in 0..3 {
                    assert!(
                        actual[c].abs_diff(expected[c]) <= 2,
                        "fixture ch={c}: got {actual:?} expected {expected:?}"
                    );
                }
            }
        }

        // 3. Mip levels 0..=3 with non-zero tile-aligned origins, and mip 4 returns None.
        let large = encode_test_jpeg(320, 240, None);
        for mip in 0..=3u8 {
            let scale = 1u32 << mip;
            let roi = RectI {
                x: i64::from(scale * 4),
                y: i64::from(scale * 3),
                width: 128,
                height: 96,
            };
            let detail = decode_jpeg_detail_srgb8(&large, [320, 240], roi, mip, &limits, &cancel)
                .unwrap()
                .expect("expected mip ROI");
            assert_eq!(
                detail.dimensions,
                [roi.width.div_ceil(scale), roi.height.div_ceil(scale)]
            );
        }
        assert!(decode_jpeg_detail_srgb8(
            &large,
            [320, 240],
            RectI {
                x: 0,
                y: 0,
                width: 320,
                height: 240,
            },
            4,
            &limits,
            &cancel
        )
        .unwrap()
        .is_none());
    }

    #[test]
    fn jpeg_bgra_fit_and_detail_match_rgba8_with_icc_orientation_and_native_scaling() {
        let limits = ResourceLimits::default();
        let cancel = CancelToken::default();
        let profile = crate::icc::rgb_profile(RgbSpace::LinearRec2020).unwrap();
        let with_profile = |jpeg: &[u8]| {
            let mut tagged = jpeg[..2].to_vec();
            tagged.extend([0xff, 0xe2]);
            tagged.extend(((profile.len() + 16) as u16).to_be_bytes());
            tagged.extend(b"ICC_PROFILE\0\x01\x01");
            tagged.extend_from_slice(&profile);
            tagged.extend(&jpeg[2..]);
            tagged
        };
        let assert_swizzled = |bgra: &[u8], rgba: &[u8]| {
            assert_eq!(bgra.len(), rgba.len());
            for (actual, expected) in bgra.chunks_exact(4).zip(rgba.chunks_exact(4)) {
                assert_eq!(actual, [expected[2], expected[1], expected[0], expected[3]]);
            }
        };
        for orientation in 1..=8u16 {
            let jpeg = encode_test_jpeg(104, 80, Some(orientation));
            for jpeg in [&jpeg, &with_profile(&jpeg)] {
                let source = crate::import::oriented_dimensions([104, 80], u32::from(orientation));
                for edge in [52, 51, 104] {
                    let (bgra, dimensions) = decode_jpeg_fit_bgra8(jpeg, edge, &limits, &cancel)
                        .unwrap()
                        .unwrap();
                    let rgba = if edge < 104 {
                        let (fit, _) = decode_jpeg_fit_srgb8(jpeg, edge, &limits, &cancel)
                            .unwrap()
                            .unwrap();
                        fit
                    } else {
                        let roi = RectI {
                            x: 0,
                            y: 0,
                            width: source[0],
                            height: source[1],
                        };
                        decode_jpeg_detail_srgb8(jpeg, source, roi, 0, &limits, &cancel)
                            .unwrap()
                            .unwrap()
                    };
                    assert_eq!(dimensions, source);
                    assert_eq!(bgra.dimensions, rgba.dimensions);
                    assert_swizzled(&bgra.bgra, &rgba.rgba);
                }
                let roi = RectI {
                    x: 8,
                    y: 16,
                    width: 47,
                    height: 39,
                };
                for mip in 0..=3 {
                    let bgra = decode_jpeg_detail_bgra8(jpeg, source, roi, mip, &limits, &cancel)
                        .unwrap()
                        .unwrap();
                    let rgba = decode_jpeg_detail_srgb8(jpeg, source, roi, mip, &limits, &cancel)
                        .unwrap()
                        .unwrap();
                    assert_eq!(bgra.dimensions, rgba.dimensions);
                    assert_swizzled(&bgra.bgra, &rgba.rgba);
                }
            }
        }
    }

    #[test]
    fn jpeg_fit_srgb8_handles_large_icc_and_skips_small() {
        let limits = ResourceLimits::default();
        let cancel = CancelToken::default();
        let tagged = include_bytes!("../tests/data/common-raster/tagged.jpg");
        let header = jpeg_header(tagged, &limits, &cancel).unwrap();
        let long = header.dimensions[0].max(header.dimensions[1]);
        // Small images (max_edge <= target) stay on retained viewing path.
        assert!(decode_jpeg_fit_srgb8(tagged, long, &limits, &cancel)
            .unwrap()
            .is_none());
        // Larger-than-edge ICC JPEG decodes directly into sRGB8 fit.
        let (fit, dims) = decode_jpeg_fit_srgb8(tagged, (long / 2).max(1), &limits, &cancel)
            .unwrap()
            .expect("expected fast ICC JPEG fit");
        assert_eq!(dims, header.dimensions);
        assert!(fit.dimensions[0].max(fit.dimensions[1]) <= (long / 2).max(1));
        assert_eq!(
            fit.rgba.len(),
            (fit.dimensions[0] * fit.dimensions[1] * 4) as usize
        );
    }
}
