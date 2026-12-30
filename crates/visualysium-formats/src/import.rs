use crate::{
    metadata::MetadataPolicy, raster::ViewingPixels, raw::RawSettings, status, FormatError,
    NativeLibrary,
};
use exr::prelude::*;
use std::result::Result;
use std::{
    io::{Cursor, Read, Seek, SeekFrom},
    sync::Arc,
};
use visualysium_core::*;
pub trait ReadSeek: Read + Seek {}
impl<T: Read + Seek> ReadSeek for T {}
#[derive(Debug, Clone)]
pub enum ProfilePolicy {
    /// For common integer rasters, require an embedded ICC or an explicit
    /// supported source declaration. Other families retain their native policy.
    HonorEmbedded,
    Assign(RgbSpace),
    /// Honor embedded declarations; assign sRGB only to untagged common rasters.
    ExplicitDefaultSRgb,
}
#[derive(Debug, Clone)]
pub struct ImportOptions {
    pub limits: ResourceLimits,
    pub profile_policy: ProfilePolicy,
    pub raw: RawSettings,
    pub metadata: MetadataPolicy,
    pub strict_nonfinite: bool,
}
#[derive(Debug, Clone)]
pub struct ImportProvenance {
    pub format: FormatId,
    pub detail: String,
    pub replaced_nonfinite: u64,
}
pub struct ImportedDocument {
    pub initial: ValidatedDocumentState,
    pub sources: Arc<SourceStore>,
    pub warnings: Vec<String>,
    pub provenance: ImportProvenance,
}
/// Read-only display convenience. No original bytes, source store or editable
/// document are retained. Pixels use the importer's straight linear Rec.2020.
pub struct RasterPreview {
    pub original_dimensions: [u32; 2],
    pub frame: LinearFrame,
    pub warnings: Vec<String>,
    pub provenance: ImportProvenance,
}

/// Decode a common-raster convenience preview, with full-source admission.
/// The edge is restricted to 1..=256 and never causes upscaling. Input is read
/// and identified once using the caller's cancellation token.
pub fn preview(
    input: &mut dyn ReadSeek,
    policy: &ProfilePolicy,
    limits: &ResourceLimits,
    edge: u32,
    cancel: &CancelToken,
) -> Result<RasterPreview, FormatError> {
    cancel.check()?;
    if !(1..=256).contains(&edge) {
        return Err(CoreError::InvalidParameter("preview edge must be 1..=256").into());
    }
    let (bytes, _input_charge) = read_bounded(input, limits, cancel)?;
    let format = identify(&bytes)?;
    let (raster, dimensions) = match format {
        FormatId::Jpeg => crate::raster::decode_jpeg_preview(&bytes, limits, cancel, edge)?,
        FormatId::Png
        | FormatId::Tiff16
        | FormatId::WebP
        | FormatId::Bmp
        | FormatId::Gif
        | FormatId::Jxl
        | FormatId::Svg => {
            let raster = match format {
                FormatId::Png => crate::raster::decode_png(&bytes, limits, cancel)?,
                FormatId::Tiff16 => crate::raster::decode_tiff(&bytes, limits, cancel)?,
                FormatId::WebP => crate::extra_formats::decode_webp_raster(&bytes, limits, cancel)?,
                FormatId::Bmp => crate::extra_formats::decode_bmp_raster(&bytes, limits, cancel)?,
                FormatId::Gif => crate::extra_formats::decode_gif_raster(&bytes, limits, cancel)?,
                FormatId::Jxl => crate::extra_formats::decode_jxl_raster(&bytes, limits, cancel)?,
                FormatId::Svg => crate::extra_formats::decode_svg_raster(&bytes, limits, cancel)?,
                _ => unreachable!(),
            };
            let dimensions = [raster.width, raster.height];
            (raster, dimensions)
        }
        _ => {
            return Err(FormatError::Unsupported(
                "content has no bounded Browser preview route; open in Editor",
            ));
        }
    };
    let original_dimensions = if raster.orientation >= 5 {
        [dimensions[1], dimensions[0]]
    } else {
        dimensions
    };
    let mut warnings = Vec::new();
    let (frame, _profile, detail) =
        crate::raster::normalize(&raster, policy, limits, cancel, &mut warnings)?;
    for warning in &mut warnings {
        *warning = warning.replace(
            "; original encoded source retained",
            "; read-only convenience preview",
        );
    }
    drop(raster);
    let frame = crate::raster::preview_frame(frame, edge, limits, cancel)?;
    Ok(RasterPreview {
        original_dimensions,
        frame,
        warnings,
        provenance: ImportProvenance {
            format,
            detail: format!(
                "{detail}; read-only convenience preview; linear alpha-weighted box reduction"
            ),
            replaced_nonfinite: 0,
        },
    })
}

pub struct ViewingRaster {
    pub dimensions: [u32; 2],
    pixels: ViewingPixels,
    camera_preview: bool,
}

pub struct Srgb8Fit {
    pub dimensions: [u32; 2],
    pub rgba: Vec<u8>,
    pub reservation: limits::Reservation,
}

/// Tightly packed premultiplied sRGB pixels in BGRA byte order.
pub struct Bgra8Fit {
    pub dimensions: [u32; 2],
    pub bgra: Vec<u8>,
    pub reservation: limits::Reservation,
}

pub struct ThumbnailSrgb8 {
    pub pixels: Srgb8Fit,
    pub source_dimensions: [u32; 2],
    pub detail: String,
}

pub fn cache_path_digest(bytes: &[u8]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes).into()
}

/// Decode a bounded, read-only Browse thumbnail from the current input position.
pub fn thumbnail_srgb8(
    input: &mut dyn ReadSeek,
    edge: u32,
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<ThumbnailSrgb8, FormatError> {
    use crate::raster::{embedded_exif_jpeg, fit_compact};
    use std::io::SeekFrom;
    cancel.check()?;
    if !(1..=2560).contains(&edge) {
        return Err(CoreError::InvalidParameter("thumbnail edge must be 1..=2560").into());
    }
    let start = input.stream_position()?;
    let end = input.seek(SeekFrom::End(0))?;
    input.seek(SeekFrom::Start(start))?;
    let length = usize::try_from(end.checked_sub(start).ok_or(CoreError::SizeOverflow)?)
        .map_err(|_| CoreError::SizeOverflow)?;
    limits.check_input(length)?;
    let mut magic = [0; 3];
    if length >= magic.len() {
        input.read_exact(&mut magic)?;
        input.seek(SeekFrom::Start(start))?;
    }
    if magic == [0xff, 0xd8, 0xff] {
        let prefix_len = length.min(131_072);
        let _prefix_charge = limits.resources().scratch.reserve(prefix_len)?;
        let mut prefix = vec![0; prefix_len];
        for block in prefix.chunks_mut(8192) {
            cancel.check()?;
            input.read_exact(block)?;
        }
        let embedded = embedded_exif_jpeg(&prefix, edge, limits, cancel);
        cancel.check()?;
        if let Ok(Some((compact, source_dimensions))) = embedded {
            return Ok(ThumbnailSrgb8 {
                pixels: fit_compact(&compact, edge, limits, cancel)?,
                source_dimensions,
                detail: "Embedded JPEG preview".into(),
            });
        }
        input.seek(SeekFrom::Start(start))?;
    }
    let (bytes, charge) = read_bounded(input, limits, cancel)?;
    let format = identify(&bytes)?;
    if matches!(format, FormatId::Exr | FormatId::Heif) {
        let (frame, detail) = match format {
            FormatId::Exr => {
                let mut warnings = Vec::new();
                let mut replaced = 0u64;
                let (frame, _space, detail) = decode_exr_frame(
                    &bytes,
                    &ProfilePolicy::ExplicitDefaultSRgb,
                    false,
                    limits,
                    cancel,
                    &mut warnings,
                    &mut replaced,
                )?;
                (frame, detail)
            }
            FormatId::Heif => {
                let (frame, obs) = crate::heif::decode_cancel(&bytes, limits, cancel)?;
                (frame, format!("HEIF/AVIF {}-bit", obs.depth))
            }
            _ => unreachable!(),
        };
        drop(bytes);
        drop(charge);
        let source_dimensions = [frame.width(), frame.height()];
        let reduced = crate::raster::preview_frame(frame, edge, limits, cancel)?;
        let dimensions = [reduced.width(), reduced.height()];
        let size = limits.image_bytes(dimensions[0], dimensions[1], 4, 1)?;
        let reservation = limits.resources().ui.reserve(size)?;
        let mut rgba = Vec::with_capacity(size);
        for row in reduced.pixels().chunks_exact(dimensions[0] as usize * 4) {
            cancel.check()?;
            for pixel in row.chunks_exact(4) {
                rgba.extend(display_srgb8(
                    from_working([pixel[0], pixel[1], pixel[2]], RgbSpace::LinearRec709),
                    pixel[3],
                ));
            }
        }
        cancel.check()?;
        return Ok(ThumbnailSrgb8 {
            pixels: Srgb8Fit {
                dimensions,
                rgba,
                reservation,
            },
            source_dimensions,
            detail,
        });
    }
    let viewing = decode_viewing_bytes(&bytes, format, Some(edge), true, limits, cancel)?;
    drop(bytes);
    drop(charge);
    let viewing = viewing.ok_or(FormatError::Unsupported("no bounded thumbnail route"))?;
    let source_dimensions = viewing.dimensions;
    let mut detail = match (&viewing.pixels, format) {
        (_, FormatId::Raw) => "Camera JPEG preview".into(),
        (ViewingPixels::Integer(raster), _) => raster.detail.clone(),
        (_, _) => format!("{format:?} 8-bit sRGB Fit"),
    };
    let pixels = if let Some(fit) = viewing.fit_srgb8(edge, limits, cancel)? {
        fit
    } else {
        let frame = if edge <= 256 {
            let ViewingPixels::Integer(raster) = viewing.pixels else {
                unreachable!("compact sRGB always supports Fit packing");
            };
            let (frame, _, provenance) = crate::raster::normalize(
                &raster,
                &ProfilePolicy::ExplicitDefaultSRgb,
                limits,
                cancel,
                &mut Vec::new(),
            )?;
            detail = provenance;
            drop(raster);
            crate::raster::preview_frame(frame, edge, limits, cancel)?
        } else {
            viewing.fit(edge, limits, cancel)?
        };
        let dimensions = [frame.width(), frame.height()];
        let size = limits.image_bytes(dimensions[0], dimensions[1], 4, 1)?;
        let reservation = limits.resources().ui.reserve(size)?;
        let mut rgba = Vec::with_capacity(size);
        for row in frame.pixels().chunks_exact(dimensions[0] as usize * 4) {
            cancel.check()?;
            for pixel in row.chunks_exact(4) {
                rgba.extend(display_srgb8(
                    from_working([pixel[0], pixel[1], pixel[2]], RgbSpace::LinearRec709),
                    pixel[3],
                ));
            }
        }
        Srgb8Fit {
            dimensions,
            rgba,
            reservation,
        }
    };
    cancel.check()?;
    Ok(ThumbnailSrgb8 {
        pixels,
        source_dimensions,
        detail,
    })
}

impl ViewingRaster {
    pub fn fit_srgb8(
        &self,
        edge: u32,
        limits: &ResourceLimits,
        cancel: &CancelToken,
    ) -> Result<Option<Srgb8Fit>, FormatError> {
        let source = match &self.pixels {
            ViewingPixels::Srgb8(raster) => raster.dimensions,
            ViewingPixels::Integer(raster)
                if !raster.associated
                    && !raster.other_colour
                    && (1..=8).contains(&raster.orientation) =>
            {
                oriented_dimensions([raster.width, raster.height], raster.orientation)
            }
            ViewingPixels::Integer(_) => return Ok(None),
        };
        let dimensions = crate::raster::fit_dimensions(source, edge)?;
        let size = limits.image_bytes(dimensions[0], dimensions[1], 4, 1)?;
        let reservation = limits.resources().ui.reserve(size)?;
        let rgba = match &self.pixels {
            ViewingPixels::Srgb8(raster) => raster.pack_fit(dimensions, size, cancel)?,
            ViewingPixels::Integer(raster) => {
                let Some(rgba) =
                    crate::raster::pack_srgb8_fit(raster, dimensions, size, limits, cancel)?
                else {
                    return Ok(None);
                };
                rgba
            }
        };
        Ok(Some(Srgb8Fit {
            dimensions,
            rgba,
            reservation,
        }))
    }

    pub fn fit(
        &self,
        edge: u32,
        limits: &ResourceLimits,
        cancel: &CancelToken,
    ) -> Result<LinearFrame, FormatError> {
        let raster = match &self.pixels {
            ViewingPixels::Srgb8(raster) => return raster.fit(edge, limits, cancel),
            ViewingPixels::Integer(raster) => raster,
        };
        if is_srgb8(raster) && raster.orientation == 1 && raster.width.max(raster.height) > edge {
            return crate::raster::preview_srgb8(raster, edge, limits, cancel);
        }
        let frame = normalize_viewing(raster, limits, cancel)?;
        crate::raster::preview_frame(frame, edge, limits, cancel)
    }

    pub fn region(
        &self,
        roi: RectI,
        limits: &ResourceLimits,
        cancel: &CancelToken,
    ) -> Result<LinearFrame, FormatError> {
        if !self.is_full_resolution() {
            return Err(FormatError::Unsupported(
                "reduced preview does not contain full-detail pixels",
            ));
        }
        let raster = match &self.pixels {
            ViewingPixels::Srgb8(raster) => return raster.region(roi, limits, cancel),
            ViewingPixels::Integer(raster) => {
                crate::raster::crop_oriented(raster, roi, limits, cancel)?
            }
        };
        normalize_viewing(&raster, limits, cancel)
    }

    pub fn is_full_resolution(&self) -> bool {
        if self.camera_preview {
            return false;
        }
        match &self.pixels {
            ViewingPixels::Integer(raster) => {
                self.dimensions
                    == oriented_dimensions([raster.width, raster.height], raster.orientation)
            }
            ViewingPixels::Srgb8(raster) => self.dimensions == raster.dimensions,
        }
    }

    /// Read-only camera previews never support sensor-resolution detail.
    pub fn preview_detail(&self) -> Option<&'static str> {
        self.camera_preview.then_some("Camera JPEG preview")
    }

    pub fn retained_bytes(&self) -> usize {
        match &self.pixels {
            ViewingPixels::Integer(raster) => {
                std::mem::size_of_val(&*raster.samples) + raster.profile.len()
            }
            ViewingPixels::Srgb8(raster) => raster.samples.len(),
        }
    }

    pub fn supports_srgb8_detail(&self) -> bool {
        match &self.pixels {
            ViewingPixels::Integer(raster) => is_srgb8(raster) && self.is_full_resolution(),
            ViewingPixels::Srgb8(_) => self.is_full_resolution(),
        }
    }

    pub fn copy_srgb8_detail(
        &self,
        roi: RectI,
        bytes: &mut [u8],
        limits: &ResourceLimits,
        cancel: &CancelToken,
    ) -> Result<(), FormatError> {
        if !self.supports_srgb8_detail() {
            return Err(FormatError::Unsupported(
                "region requires full-resolution 8-bit sRGB with straight alpha",
            ));
        }
        match &self.pixels {
            ViewingPixels::Integer(raster) => {
                let cropped = crate::raster::crop_oriented(raster, roi, limits, cancel)?;
                crate::raster::copy_srgb8(&cropped, bytes, cancel)
            }
            ViewingPixels::Srgb8(raster) => raster.copy_detail(roi, bytes, limits, cancel),
        }
    }
}

fn is_srgb8(raster: &crate::raster::Raster) -> bool {
    raster.eight_bit && !raster.associated && raster.profile.is_empty() && !raster.other_colour
}

fn normalize_viewing(
    raster: &crate::raster::Raster,
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<LinearFrame, FormatError> {
    crate::raster::normalize(
        raster,
        &ProfilePolicy::ExplicitDefaultSRgb,
        limits,
        cancel,
        &mut Vec::new(),
    )
    .map(|(frame, _, _)| frame)
}

pub(crate) fn oriented_dimensions(dimensions: [u32; 2], orientation: u32) -> [u32; 2] {
    if orientation >= 5 {
        [dimensions[1], dimensions[0]]
    } else {
        dimensions
    }
}

pub fn decode_jpeg_detail_srgb8(
    input: &mut dyn ReadSeek,
    expected_dimensions: [u32; 2],
    roi: RectI,
    mip: u8,
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<Option<Srgb8Fit>, FormatError> {
    read_display_fast(input, FormatId::Jpeg, limits, cancel, |bytes| {
        crate::raster::decode_jpeg_detail_srgb8(
            bytes,
            expected_dimensions,
            roi,
            mip,
            limits,
            cancel,
        )
    })
}

pub fn decode_jpeg_detail_bgra8(
    input: &mut dyn ReadSeek,
    expected_dimensions: [u32; 2],
    roi: RectI,
    mip: u8,
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<Option<Bgra8Fit>, FormatError> {
    read_display_fast(input, FormatId::Jpeg, limits, cancel, |bytes| {
        crate::raster::decode_jpeg_detail_bgra8(
            bytes,
            expected_dimensions,
            roi,
            mip,
            limits,
            cancel,
        )
    })
}

pub fn decode_jpeg_fit_srgb8(
    input: &mut dyn ReadSeek,
    edge: u32,
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<Option<(Srgb8Fit, [u32; 2])>, FormatError> {
    if edge == 0 {
        return Err(CoreError::InvalidParameter("preview edge must be positive").into());
    }
    read_display_fast(input, FormatId::Jpeg, limits, cancel, |bytes| {
        crate::raster::decode_jpeg_fit_srgb8(bytes, edge, limits, cancel)
    })
}

pub fn decode_jpeg_fit_bgra8(
    input: &mut dyn ReadSeek,
    edge: u32,
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<Option<(Bgra8Fit, [u32; 2])>, FormatError> {
    if edge == 0 {
        return Err(CoreError::InvalidParameter("preview edge must be positive").into());
    }
    read_display_fast(input, FormatId::Jpeg, limits, cancel, |bytes| {
        crate::raster::decode_jpeg_fit_bgra8(bytes, edge, limits, cancel)
    })
}

/// Decode directly to display pixels, or rewind for the general viewing route.
pub fn decode_webp_fit_bgra8(
    input: &mut dyn ReadSeek,
    edge: u32,
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<Option<(Bgra8Fit, [u32; 2])>, FormatError> {
    if edge == 0 {
        return Err(CoreError::InvalidParameter("preview edge must be positive").into());
    }
    read_display_fast(input, FormatId::WebP, limits, cancel, |bytes| {
        crate::extra_formats::decode_webp_fit_bgra8(bytes, edge, limits, cancel)
    })
}

fn read_display_fast<T>(
    input: &mut dyn ReadSeek,
    format: FormatId,
    limits: &ResourceLimits,
    cancel: &CancelToken,
    decode: impl FnOnce(&[u8]) -> Result<Option<T>, FormatError>,
) -> Result<Option<T>, FormatError> {
    cancel.check()?;
    let start = input.stream_position()?;
    let mut magic = [0u8; 12];
    let matches = if format == FormatId::Jpeg {
        input.read_exact(&mut magic[..2]).is_ok() && magic[..2] == [0xff, 0xd8]
    } else {
        input.read_exact(&mut magic).is_ok() && &magic[..4] == b"RIFF" && &magic[8..] == b"WEBP"
    };
    input.seek(SeekFrom::Start(start))?;
    if !matches {
        return Ok(None);
    }
    let (bytes, _charge) = read_bounded(input, limits, cancel)?;
    let decoded = if identify(&bytes)? == format {
        decode(&bytes)?
    } else {
        None
    };
    if decoded.is_none() {
        input.seek(SeekFrom::Start(start))?;
    }
    Ok(decoded)
}

pub fn decode_for_viewing(
    input: &mut dyn ReadSeek,
    fit_edge: Option<u32>,
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<Option<ViewingRaster>, FormatError> {
    if fit_edge == Some(0) {
        return Err(CoreError::InvalidParameter("preview edge must be positive").into());
    }
    let (bytes, _charge) = read_bounded(input, limits, cancel)?;
    let format = identify(&bytes)?;
    decode_viewing_bytes(&bytes, format, fit_edge, false, limits, cancel)
}

fn decode_viewing_bytes(
    bytes: &[u8],
    format: FormatId,
    fit_edge: Option<u32>,
    allow_svg_upscale: bool,
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<Option<ViewingRaster>, FormatError> {
    let (pixels, full_dimensions) = match format {
        FormatId::Jpeg => {
            let (pixels, dimensions) =
                crate::raster::decode_jpeg_viewing(bytes, limits, cancel, fit_edge)?;
            (pixels, Some(dimensions))
        }
        FormatId::Png => (
            crate::raster::decode_png_viewing(bytes, limits, cancel)?,
            None,
        ),
        FormatId::Tiff16 => {
            let (pixels, dimensions) =
                crate::raster::decode_tiff_viewing(bytes, fit_edge, limits, cancel)?;
            (pixels, Some(dimensions))
        }
        FormatId::WebP => {
            let (pixels, dimensions) =
                crate::extra_formats::decode_webp_viewing(bytes, limits, cancel)?;
            (pixels, Some(dimensions))
        }
        FormatId::Bmp => {
            let (pixels, dimensions) =
                crate::extra_formats::decode_bmp_viewing(bytes, limits, cancel)?;
            (pixels, Some(dimensions))
        }
        FormatId::Gif => {
            let (pixels, dimensions) =
                crate::extra_formats::decode_gif_viewing(bytes, limits, cancel)?;
            (pixels, Some(dimensions))
        }
        FormatId::Jxl => {
            let (pixels, dimensions) =
                crate::extra_formats::decode_jxl_viewing(bytes, limits, cancel)?;
            (pixels, Some(dimensions))
        }
        FormatId::Svg => {
            let (pixels, dimensions) = crate::extra_formats::decode_svg_viewing(
                bytes,
                fit_edge,
                allow_svg_upscale,
                limits,
                cancel,
            )?;
            (pixels, Some(dimensions))
        }
        FormatId::Raw => {
            let decoded = crate::raw::embedded_preview(bytes, fit_edge, limits, cancel);
            cancel.check()?;
            return match decoded {
                Ok(Some((compact, dimensions))) => Ok(Some(ViewingRaster {
                    dimensions,
                    pixels: ViewingPixels::Srgb8(compact),
                    camera_preview: true,
                })),
                Ok(None) | Err(FormatError::InvalidData(_) | FormatError::Unsupported(_)) => {
                    Ok(None)
                }
                Err(error) => Err(error),
            };
        }
        _ => return Ok(None),
    };
    let dimensions = match &pixels {
        ViewingPixels::Integer(raster) => oriented_dimensions(
            full_dimensions.unwrap_or([raster.width, raster.height]),
            raster.orientation,
        ),
        ViewingPixels::Srgb8(raster) => full_dimensions.unwrap_or(raster.dimensions),
    };
    Ok(Some(ViewingRaster {
        dimensions,
        pixels,
        camera_preview: false,
    }))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormatId {
    Jpeg,
    Png,
    /// Legacy family identifier, including the admitted common 8/16-bit TIFF cells.
    Tiff16,
    WebP,
    Bmp,
    Gif,
    Jxl,
    Svg,
    Exr,
    Raw,
    Heif,
}
#[derive(Debug, Clone)]
pub struct FormatInfo {
    pub format: FormatId,
}
fn is_svg_magic(bytes: &[u8]) -> bool {
    let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
    let prefix = &bytes[..bytes.len().min(4096)];
    let Ok(text) = std::str::from_utf8(prefix) else {
        return false;
    };
    let trimmed = text.trim_start();
    if !trimmed.starts_with('<') {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    let Some(pos) = lower.find("<svg") else {
        return false;
    };
    matches!(
        lower.as_bytes().get(pos + 4),
        Some(b' ' | b'\t' | b'\r' | b'\n' | b'>' | b'/')
    )
}
fn identify(bytes: &[u8]) -> Result<FormatId, FormatError> {
    if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Ok(FormatId::Jpeg)
    } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Ok(FormatId::Png)
    } else if bytes.starts_with(&[0x76, 0x2f, 0x31, 0x01]) {
        Ok(FormatId::Exr)
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Ok(FormatId::WebP)
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Ok(FormatId::Gif)
    } else if bytes.len() >= 26 && &bytes[0..2] == b"BM" {
        Ok(FormatId::Bmp)
    } else if bytes.starts_with(&[0xff, 0x0a])
        || bytes.starts_with(&[
            0x00, 0x00, 0x00, 0x0c, b'J', b'X', b'L', b' ', 0x0d, 0x0a, 0x87, 0x0a,
        ])
    {
        Ok(FormatId::Jxl)
    } else if bytes.len() > 12 && &bytes[4..8] == b"ftyp" {
        if &bytes[8..12] == b"jxl " {
            Ok(FormatId::Jxl)
        } else {
            Ok(FormatId::Heif)
        }
    } else if bytes.starts_with(b"FUJIFILM") || bytes.windows(5).take(512).any(|s| s == b"NIKON") {
        Ok(FormatId::Raw)
    } else if bytes.starts_with(b"II*\0") || bytes.starts_with(b"MM\0*") {
        Ok(FormatId::Tiff16)
    } else if is_svg_magic(bytes) {
        Ok(FormatId::Svg)
    } else {
        Err(FormatError::Unsupported("input magic"))
    }
}
fn read_bounded(
    input: &mut dyn ReadSeek,
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<(Vec<u8>, limits::Reservation), FormatError> {
    let start = input.stream_position()?;
    let end = input.seek(std::io::SeekFrom::End(0))?;
    input.seek(std::io::SeekFrom::Start(start))?;
    let length = usize::try_from(end.checked_sub(start).ok_or(CoreError::SizeOverflow)?)
        .map_err(|_| CoreError::SizeOverflow)?;
    limits.check_input(length)?;
    let reservation = limits.resources().scratch.reserve(length)?;
    let mut bytes = Vec::with_capacity(length);
    let mut block = [0u8; 8192];
    loop {
        cancel.check()?;
        let n = input.read(&mut block)?;
        if n == 0 {
            break;
        }
        limits.check_input(bytes.len().checked_add(n).ok_or(CoreError::SizeOverflow)?)?;
        if bytes.len() + n > length {
            return Err(FormatError::InvalidData("input length changed"));
        }
        bytes.extend_from_slice(&block[..n]);
    }
    Ok((bytes, reservation))
}
pub fn probe(input: &mut dyn ReadSeek, limits: &ResourceLimits) -> Result<FormatInfo, FormatError> {
    let at = input.stream_position()?;
    let bytes = read_bounded(input, limits, &CancelToken::default());
    input.seek(std::io::SeekFrom::Start(at))?;
    Ok(FormatInfo {
        format: identify(&bytes?.0)?,
    })
}
/// Decode upright, straight-alpha common TIFF cells as RGBA16 samples, before
/// colour conversion. Use `import` for orientation and associated-alpha handling.
pub fn decode_tiff16(
    bytes: &[u8],
    limits: &ResourceLimits,
) -> Result<(u32, u32, limits::OwnedBuffer<u16>), FormatError> {
    decode_tiff16_cancel(bytes, limits, &CancelToken::default())
}
pub fn decode_tiff16_cancel(
    bytes: &[u8],
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<(u32, u32, limits::OwnedBuffer<u16>), FormatError> {
    let raster = crate::raster::decode_tiff(bytes, limits, cancel)?;
    if raster.associated || raster.orientation != 1 {
        return Err(FormatError::Unsupported(
            "TIFF sample helper requires upright straight alpha; use import for orientation/associated alpha",
        ));
    }
    Ok((raster.width, raster.height, raster.samples))
}
pub fn import(
    input: &mut dyn ReadSeek,
    options: &ImportOptions,
    sink: &dyn BlobStore,
    cancel: &CancelToken,
) -> Result<ImportedDocument, FormatError> {
    let mut options = options.clone();
    options.limits = options.limits.with_resources(sink.resources());
    let options = &options;
    cancel.check()?;
    let (bytes, _input_reservations) = read_bounded(input, &options.limits, cancel)?;
    let format = identify(&bytes)?;
    let mut warnings = Vec::new();
    let mut replaced = 0;
    let bound_profile;
    let (tile, mut detail) = match format {
        FormatId::Raw => {
            bound_profile = Some(crate::icc::rgb_profile_in(
                RgbSpace::LinearRec709,
                options.limits.resources(),
            )?);
            crate::raw::develop_cancel(&bytes, options.raw, &options.limits, cancel)?
        }
        FormatId::Heif => {
            let (t, o) = crate::heif::decode_cancel(&bytes, &options.limits, cancel)?;
            bound_profile = Some(crate::icc::rgb_profile_in(
                if o.primaries == 9 {
                    RgbSpace::LinearRec2020
                } else {
                    RgbSpace::LinearRec709
                },
                options.limits.resources(),
            )?);
            (
                t,
                format!(
                    "libheif {:?}; YCbCr/range conversion by decoder, transfer decoded once; PQ reference white=203 nits; HLG scene reference=.75",
                    o
                ),
            )
        }
        FormatId::Tiff16
        | FormatId::Png
        | FormatId::Jpeg
        | FormatId::WebP
        | FormatId::Bmp
        | FormatId::Gif
        | FormatId::Jxl
        | FormatId::Svg => {
            let raster = match format {
                FormatId::Tiff16 => crate::raster::decode_tiff(&bytes, &options.limits, cancel)?,
                FormatId::Png => crate::raster::decode_png(&bytes, &options.limits, cancel)?,
                FormatId::Jpeg => crate::raster::decode_jpeg(&bytes, &options.limits, cancel)?,
                FormatId::WebP => {
                    crate::extra_formats::decode_webp_raster(&bytes, &options.limits, cancel)?
                }
                FormatId::Bmp => {
                    crate::extra_formats::decode_bmp_raster(&bytes, &options.limits, cancel)?
                }
                FormatId::Gif => {
                    crate::extra_formats::decode_gif_raster(&bytes, &options.limits, cancel)?
                }
                FormatId::Jxl => {
                    crate::extra_formats::decode_jxl_raster(&bytes, &options.limits, cancel)?
                }
                FormatId::Svg => {
                    crate::extra_formats::decode_svg_raster(&bytes, &options.limits, cancel)?
                }
                _ => unreachable!(),
            };
            let (tile, profile, detail) = crate::raster::normalize(
                &raster,
                &options.profile_policy,
                &options.limits,
                cancel,
                &mut warnings,
            )?;
            bound_profile = Some(profile);
            (tile, detail)
        }
        FormatId::Exr => {
            let (frame, space, detail) = decode_exr_frame(
                &bytes,
                &options.profile_policy,
                options.strict_nonfinite,
                &options.limits,
                cancel,
                &mut warnings,
                &mut replaced,
            )?;
            bound_profile = Some(crate::icc::rgb_profile_in(
                space,
                options.limits.resources(),
            )?);
            (frame, detail)
        }
    };
    cancel.check()?;
    if replaced > 0 {
        warnings.push(format!(
            "replaced {replaced} nonfinite RGB samples with zero"
        ));
    }
    detail.push_str(&format!(
        "; profile policy {:?}; strict_nonfinite={}; replaced_nonfinite={replaced}",
        options.profile_policy, options.strict_nonfinite
    ));
    for warning in &warnings {
        detail.push_str("; warning: ");
        detail.push_str(warning);
    }
    let original = sink.put(
        BlobKind::Original,
        &mut Cursor::new(&bytes),
        bytes.len() as u64,
        cancel,
    )?;
    let input_profile = if let Some(profile) = &bound_profile {
        Some(sink.put(
            BlobKind::Original,
            &mut Cursor::new(&**profile),
            profile.len() as u64,
            cancel,
        )?)
    } else {
        None
    };
    let record = stage_frame(&tile, Some(original), detail.clone(), sink, cancel)?
        .with_provenance(SourceProvenance {
            engine: "visualysium-formats".into(),
            engine_version: env!("CARGO_PKG_VERSION").into(),
            decode: Some(DecodeSettings {
                format: format!("{format:?}"),
                version: 1,
                parameters: detail.as_bytes().to_vec(),
            }),
            input_profile,
            orientation: 1,
            warnings: warnings.clone(),
        })?;
    let id = record.id();
    let sources = Arc::new(SourceStore::new(vec![record], sink.shared())?);
    Ok(ImportedDocument {
        initial: ValidatedDocumentState::from_source(id, &sources)?,
        sources,
        warnings,
        provenance: ImportProvenance {
            format,
            detail,
            replaced_nonfinite: replaced,
        },
    })
}

fn decode_exr_frame(
    bytes: &[u8],
    profile_policy: &ProfilePolicy,
    strict_nonfinite: bool,
    limits: &ResourceLimits,
    cancel: &CancelToken,
    warnings: &mut Vec<String>,
    replaced: &mut u64,
) -> Result<(LinearFrame, RgbSpace, String), FormatError> {
    let _permit = limits.resources().decode.acquire_cancel(cancel)?;
    if bytes.len() < 8 {
        return Err(FormatError::InvalidData("EXR header"));
    }
    let flags = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
    if flags & (0x800 | 0x1000) != 0 {
        return Err(FormatError::Unsupported("EXR deep or multipart"));
    }
    check_exr_metadata(&bytes[8..], limits)?;
    let meta = exr::meta::MetaData::read_from_buffered(Cursor::new(bytes), true)
        .map_err(|_| FormatError::InvalidData("EXR metadata"))?;
    if meta.headers.len() != 1 || meta.headers[0].deep {
        return Err(FormatError::Unsupported("EXR deep or multipart"));
    }
    let header = &meta.headers[0];
    if header.channels.list.iter().any(|c| {
        c.sample_type == SampleType::U32
            || c.sampling != Vec2(1, 1)
            || !["R", "G", "B", "A"].iter().any(|name| c.name == **name)
    }) {
        return Err(FormatError::Unsupported(
            "EXR requires unsampled HALF/FLOAT RGB(A) channels",
        ));
    }
    let w = u32::try_from(header.layer_size.width()).map_err(|_| CoreError::SizeOverflow)?;
    let h = u32::try_from(header.layer_size.height()).map_err(|_| CoreError::SizeOverflow)?;
    limits.image_bytes(w, h, 4, 4)?;
    let output_reservation = limits
        .resources()
        .cpu
        .reserve(limits.image_bytes(w, h, 4, 4)?)?;
    let _native_reservation = limits.resources().scratch.reserve(
        limits
            .image_bytes(w, h, 4, 4)?
            .checked_mul(3)
            .ok_or(CoreError::SizeOverflow)?,
    )?;
    let space = if let ProfilePolicy::Assign(s) = *profile_policy {
        s
    } else if let Some(c) = header.shared_attributes.chromaticities {
        let near = |a: f32, b: f32| (a - b).abs() < 1e-4;
        if near(c.red.0, 0.708)
            && near(c.red.1, 0.292)
            && near(c.green.0, 0.170)
            && near(c.green.1, 0.797)
            && near(c.blue.0, 0.131)
            && near(c.blue.1, 0.046)
            && near(c.white.0, 0.3127)
            && near(c.white.1, 0.329)
        {
            RgbSpace::LinearRec2020
        } else if near(c.red.0, 0.64)
            && near(c.red.1, 0.33)
            && near(c.green.0, 0.30)
            && near(c.green.1, 0.60)
            && near(c.blue.0, 0.15)
            && near(c.blue.1, 0.06)
            && near(c.white.0, 0.3127)
            && near(c.white.1, 0.329)
        {
            RgbSpace::LinearRec709
        } else {
            return Err(FormatError::Unsupported(
                "EXR chromaticities require explicit assignment",
            ));
        }
    } else {
        warnings.push("untagged EXR assumed linear Rec709".into());
        RgbSpace::LinearRec709
    };
    let image = read()
        .no_deep_data()
        .largest_resolution_level()
        .rgba_channels(
            |size, _| vec![[0.0f32; 4]; size.area()],
            move |pixels: &mut Vec<[f32; 4]>, position, (r, g, b, a): (f32, f32, f32, f32)| {
                pixels[position.y() * w as usize + position.x()] = [r, g, b, a];
            },
        )
        .first_valid_layer()
        .all_attributes()
        .non_parallel()
        .pedantic()
        .from_buffered(Cursor::new(bytes))
        .map_err(|_| FormatError::InvalidData("EXR pixel decode"))?;
    let mut pixels = Vec::with_capacity(w as usize * h as usize * 4);
    for mut p in image.layer_data.channel_data.pixels {
        if !p[3].is_finite() || !(0.0..=1.0).contains(&p[3]) {
            return Err(FormatError::InvalidData("EXR alpha"));
        }
        for v in &mut p[..3] {
            if !v.is_finite() {
                if strict_nonfinite {
                    return Err(FormatError::InvalidData("nonfinite RGB"));
                }
                *v = 0.0;
                *replaced += 1;
            }
        }
        pixels.extend(to_working([p[0], p[1], p[2]], space));
        pixels.push(p[3]);
    }
    Ok((
        LinearFrame::new(w, h, pixels, limits)?.with_reservation(output_reservation)?,
        space,
        format!("EXR FLOAT/HALF straight RGBA; {space:?}; finite signed/extended values retained"),
    ))
}

/// Preflight the single-part attribute framing without copying payloads. exr 1.73.0
/// has no hard attribute/preview allocation limit; image dimensions are checked later.
fn check_exr_metadata(mut bytes: &[u8], limits: &ResourceLimits) -> Result<(), FormatError> {
    let invalid = || FormatError::InvalidData("EXR metadata framing");
    loop {
        let name_end = bytes.iter().position(|&b| b == 0).ok_or_else(invalid)?;
        bytes = &bytes[name_end + 1..];
        if name_end == 0 {
            return Ok(());
        }
        let kind_end = bytes.iter().position(|&b| b == 0).ok_or_else(invalid)?;
        let kind = &bytes[..kind_end];
        bytes = &bytes[kind_end + 1..];
        let length = bytes.get(..4).ok_or_else(invalid)?;
        let length = usize::try_from(i32::from_le_bytes(length.try_into().unwrap()))
            .map_err(|_| invalid())?;
        limits.check_buffer(length)?;
        bytes = &bytes[4..];
        let value = bytes.get(..length).ok_or_else(invalid)?;
        if kind == b"preview" {
            let dimensions = value.get(..8).ok_or_else(invalid)?;
            let w = u32::from_le_bytes(dimensions[..4].try_into().unwrap());
            let h = u32::from_le_bytes(dimensions[4..].try_into().unwrap());
            let size = usize::try_from(u64::from(w) * u64::from(h))
                .ok()
                .and_then(|n| n.checked_mul(4))
                .ok_or(CoreError::SizeOverflow)?;
            limits.check_buffer(size)?;
            if size.checked_add(8) != Some(length) {
                return Err(invalid());
            }
        }
        bytes = &bytes[length..];
    }
}

extern "C" {
    fn vy_tiff_profile(
        data: *const u8,
        length: usize,
        output: *mut u8,
        capacity: usize,
        profile_length: *mut usize,
    ) -> i32;
}
pub(crate) fn tiff_profile(
    bytes: &[u8],
    limits: &ResourceLimits,
) -> Result<limits::OwnedBuffer<u8>, FormatError> {
    let mut n = 0;
    // SAFETY: live borrowed input and length scalar; null output queries size only.
    status(NativeLibrary::Tiff, unsafe {
        vy_tiff_profile(bytes.as_ptr(), bytes.len(), std::ptr::null_mut(), 0, &mut n)
    })?;
    limits.check_input(n)?;
    if n > 16 * 1024 * 1024 {
        return Err(FormatError::InvalidData("ICC profile length"));
    }
    let reservation = limits.resources().cpu.reserve(n)?;
    let mut out = vec![0; n];
    if n != 0 {
        // SAFETY: second call bounds profile copy by this exact allocation.
        status(NativeLibrary::Tiff, unsafe {
            vy_tiff_profile(
                bytes.as_ptr(),
                bytes.len(),
                out.as_mut_ptr(),
                out.len(),
                &mut n,
            )
        })?;
    }
    Ok(limits::OwnedBuffer::new(out, reservation)?)
}
