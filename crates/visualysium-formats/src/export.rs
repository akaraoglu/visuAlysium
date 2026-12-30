use crate::{metadata::MetadataPolicy, status, FormatError, NativeLibrary};
use exr::prelude::*;
use std::io::{Cursor, Seek, Write};
use std::result::Result;
use visualysium_core::*;
pub trait WriteSeek: Write + Seek {}
impl<T: Write + Seek> WriteSeek for T {}
#[derive(Debug, Clone, Copy)]
pub enum RasterDepth {
    Eight,
    Sixteen,
}
impl RasterDepth {
    pub(crate) fn bits(self) -> u32 {
        match self {
            Self::Eight => 8,
            Self::Sixteen => 16,
        }
    }
}
#[derive(Debug, Clone, Copy)]
pub enum ExportFormat {
    Tiff16 {
        space: RgbSpace,
    },
    Tiff {
        space: RgbSpace,
        depth: RasterDepth,
        alpha: bool,
    },
    Png {
        space: RgbSpace,
        depth: RasterDepth,
        alpha: bool,
    },
    /// Lossy 8-bit 4:4:4 RGB. Matte is opaque linear Rec.2020, composited
    /// before output colour conversion; quality must be in 1..=100.
    Jpeg {
        space: RgbSpace,
        quality: u8,
        matte: [f32; 3],
    },
    WebP {
        space: RgbSpace,
        quality: u8,
        lossless: bool,
        alpha: bool,
        matte: [f32; 3],
    },
    Bmp {
        space: RgbSpace,
        alpha: bool,
        matte: [f32; 3],
    },
    Gif {
        space: RgbSpace,
        matte: [f32; 3],
    },
    Jxl {
        space: RgbSpace,
        depth: RasterDepth,
        alpha: bool,
        matte: [f32; 3],
    },
    ExrFloat,
    Heif {
        av1: bool,
        depth: u32,
    },
}
#[derive(Debug, Clone)]
pub struct ExportSettings {
    pub format: ExportFormat,
    pub metadata: MetadataPolicy,
    pub limits: ResourceLimits,
}
#[derive(Debug, Clone)]
pub struct ExportReceipt {
    pub bytes: usize,
    pub detail: String,
}

/// Replacement authority is a confirmed, captured preimage, never a blind overwrite.
#[derive(Debug, Clone)]
pub enum DestinationPolicy {
    Fail,
    UniqueName,
    Replace {
        confirmed: bool,
        expected: crate::native::FileFingerprint,
    },
}

#[derive(Debug, Clone)]
pub struct FileExportReceipt {
    pub destination: std::path::PathBuf,
    pub bytes: usize,
    pub detail: String,
    pub document: DocumentId,
    pub revision: Revision,
    pub state: StateId,
    pub fingerprint: crate::native::FileFingerprint,
}
impl FileExportReceipt {
    /// Inspect the exact published bytes after an uncertain directory sync.
    /// This does not promote an uncertain receipt to a durable one.
    pub fn matches_destination(&self) -> Result<bool, FormatError> {
        Ok(crate::native::FileFingerprint::inspect(&self.destination)?
            == Some(self.fingerprint.clone()))
    }
}

#[derive(Debug)]
pub enum FileExportError {
    Conflict {
        destination: std::path::PathBuf,
    },
    Cancelled,
    BeforePublication(FormatError),
    PublishedDurabilityUnknown {
        receipt: Box<FileExportReceipt>,
        cause: FormatError,
    },
}
impl From<FormatError> for FileExportError {
    fn from(error: FormatError) -> Self {
        if matches!(error, FormatError::Core(CoreError::Cancelled)) {
            Self::Cancelled
        } else {
            Self::BeforePublication(error)
        }
    }
}
impl From<std::io::Error> for FileExportError {
    fn from(error: std::io::Error) -> Self {
        Self::BeforePublication(error.into())
    }
}
impl From<CoreError> for FileExportError {
    fn from(error: CoreError) -> Self {
        Self::from(FormatError::from(error))
    }
}
impl std::fmt::Display for FileExportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Conflict { destination } => write!(
                f,
                "Destination exists or changed: {}",
                destination.display()
            ),
            Self::Cancelled => f.write_str("Export cancelled before publication; nothing written."),
            Self::BeforePublication(error) => {
                write!(f, "Export failed before publication: {error}")
            }
            Self::PublishedDurabilityUnknown { receipt, cause } => write!(
                f,
                "Published {} ({} bytes), but durability is unknown: {cause}",
                receipt.destination.display(),
                receipt.bytes
            ),
        }
    }
}
impl std::error::Error for FileExportError {}

/// Full-resolution captured export. This never acknowledges a native save or edits
/// the document. Fail/UniqueName publish with an atomic no-clobber hard link;
/// Replace follows native save's locked, fingerprint-rechecked rename convention.
pub fn export_file(
    snapshot: &DocumentSnapshot,
    destination: &std::path::Path,
    policy: &DestinationPolicy,
    settings: &ExportSettings,
    renderer: &Renderer,
    cancel: &CancelToken,
) -> Result<FileExportReceipt, FileExportError> {
    export_file_inner(
        snapshot,
        destination,
        policy,
        settings,
        renderer,
        cancel,
        &mut |_| Ok(()),
    )
}

fn export_file_inner(
    snapshot: &DocumentSnapshot,
    path: &std::path::Path,
    policy: &DestinationPolicy,
    settings: &ExportSettings,
    renderer: &Renderer,
    cancel: &CancelToken,
    fault: &mut dyn FnMut(&'static str) -> std::io::Result<()>,
) -> Result<FileExportReceipt, FileExportError> {
    use crate::native::{destination, destination_lock, sync_directory, FileFingerprint};
    #[cfg(unix)]
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    use std::{fs::OpenOptions, path::PathBuf};
    cancel.check()?;
    // Only StripAll makes the common writer's current metadata promise.
    if settings.metadata != MetadataPolicy::StripAll {
        return Err(FormatError::Unsupported(
            "file export requires StripAll; camera-field retention is unavailable",
        )
        .into());
    }
    let mut destination = destination(path)?;
    let lock = destination_lock(&destination)?;
    let _guard = lock
        .lock()
        .map_err(|_| FormatError::InvalidData("export destination lock"))?;
    let conflict = |destination: &PathBuf| FileExportError::Conflict {
        destination: destination.clone(),
    };
    match policy {
        DestinationPolicy::Fail if destination.try_exists()? => return Err(conflict(&destination)),
        DestinationPolicy::Replace {
            confirmed,
            expected,
        } => {
            if !confirmed {
                return Err(
                    FormatError::Unsupported("replacement requires explicit confirmation").into(),
                );
            }
            if FileFingerprint::inspect_cancel(&destination, cancel)?.as_ref() != Some(expected) {
                return Err(conflict(&destination));
            }
        }
        _ => {}
    }
    let parent = destination.parent().expect("normalized parent").to_owned();
    let temp_path = parent.join(format!(".visualysium-export-{}.tmp", uuid::Uuid::new_v4()));
    let mut temp_opts = OpenOptions::new();
    temp_opts.read(true).write(true).create_new(true);
    #[cfg(unix)]
    temp_opts.mode(0o600);
    let mut file = temp_opts.open(&temp_path)?;
    // Construct ownership only after create_new succeeds.
    struct Temp {
        path: PathBuf,
        owned: bool,
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            if self.owned {
                let _ = std::fs::remove_file(&self.path);
            }
        }
    }
    let mut temp = Temp {
        path: temp_path,
        owned: true,
    };
    fault("created")?;
    let encoded = export(snapshot, &mut file, settings, renderer, cancel)?;
    fault("encoded")?;
    file.flush()?;
    #[cfg(unix)]
    if let DestinationPolicy::Replace { .. } = policy {
        let mode = std::fs::metadata(&destination)?.permissions().mode() & 0o600;
        file.set_permissions(std::fs::Permissions::from_mode(mode))?;
    }
    file.sync_all()?;
    drop(file);
    fault("file-sync")?;
    let fingerprint = FileFingerprint::inspect_cancel(&temp.path, cancel)?.ok_or(
        FormatError::InvalidData("export temporary file disappeared"),
    )?;
    fault("before-publication")?;
    cancel.check()?;
    match policy {
        DestinationPolicy::Replace { expected, .. } => {
            if FileFingerprint::inspect_cancel(&destination, cancel)?.as_ref() != Some(expected) {
                return Err(conflict(&destination));
            }
            cancel.check()?;
            std::fs::rename(&temp.path, &destination)?;
            temp.owned = false;
        }
        DestinationPolicy::Fail | DestinationPolicy::UniqueName => {
            let original = destination.clone();
            let mut suffix = 0u64;
            loop {
                cancel.check()?;
                match std::fs::hard_link(&temp.path, &destination) {
                    Ok(()) => break,
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                        if matches!(policy, DestinationPolicy::Fail) {
                            return Err(conflict(&destination));
                        }
                        suffix = suffix.checked_add(1).ok_or(CoreError::SizeOverflow)?;
                        let stem = original.file_stem().unwrap_or_default().to_string_lossy();
                        let extension = original
                            .extension()
                            .map(|e| format!(".{}", e.to_string_lossy()))
                            .unwrap_or_default();
                        destination = parent.join(format!("{stem} ({suffix}){extension}"));
                    }
                    Err(error) => return Err(error.into()),
                }
            }
        }
    }
    let receipt = FileExportReceipt {
        destination,
        bytes: encoded.bytes,
        detail: encoded.detail,
        document: snapshot.document,
        revision: snapshot.revision,
        state: snapshot.state_id,
        fingerprint,
    };
    // From here on cancellation cannot turn a published result into "nothing written".
    let finish = (|| -> Result<(), FormatError> {
        fault("published")?;
        if temp.owned {
            std::fs::remove_file(&temp.path)?;
            temp.owned = false;
        }
        sync_directory(&parent)?;
        fault("directory-sync")?;
        Ok(())
    })();
    if let Err(cause) = finish {
        return Err(FileExportError::PublishedDurabilityUnknown {
            receipt: Box::new(receipt),
            cause,
        });
    }
    Ok(receipt)
}
extern "C" {
    fn vy_tiff_write(
        data: *const u16,
        w: u32,
        h: u32,
        out: *mut u8,
        capacity: usize,
        length: *mut usize,
        profile: *const u8,
        profile_length: usize,
    ) -> i32;
}
pub fn encode_tiff16(
    w: u32,
    h: u32,
    input: &[u16],
    limits: &ResourceLimits,
) -> Result<limits::OwnedBuffer<u8>, FormatError> {
    encode_tiff16_profile(w, h, input, limits, None)
}
fn encode_tiff16_profile(
    w: u32,
    h: u32,
    input: &[u16],
    limits: &ResourceLimits,
    profile: Option<&[u8]>,
) -> Result<limits::OwnedBuffer<u8>, FormatError> {
    let n = limits.image_bytes(w, h, 4, 2)? / 2;
    if input.len() != n {
        return Err(FormatError::InvalidData("TIFF sample count"));
    }
    let cap = n
        .checked_mul(2)
        .and_then(|n| n.checked_add(h as usize * 16))
        .and_then(|n| n.checked_add(65536))
        .ok_or(CoreError::SizeOverflow)?;
    limits.check_input(cap)?;
    limits.check_buffer(cap)?;
    let output = limits.resources().cpu.reserve(cap)?;
    let _native = limits.resources().scratch.reserve(
        cap.checked_mul(2)
            .and_then(|n| n.checked_add(1_048_576))
            .ok_or(CoreError::SizeOverflow)?,
    )?;
    let mut out = vec![0; cap];
    let mut length = 0;
    // SAFETY: input samples match dimensions; native writer bounds every callback by output capacity.
    status(NativeLibrary::Tiff, unsafe {
        vy_tiff_write(
            input.as_ptr(),
            w,
            h,
            out.as_mut_ptr(),
            cap,
            &mut length,
            profile.map_or(std::ptr::null(), |p| p.as_ptr()),
            profile.map_or(0, |p| p.len()),
        )
    })?;
    if length > cap {
        return Err(FormatError::InvalidData("TIFF output length"));
    }
    out.truncate(length);
    Ok(limits::OwnedBuffer::new(out, output)?)
}
pub fn export(
    snapshot: &DocumentSnapshot,
    output: &mut dyn WriteSeek,
    settings: &ExportSettings,
    renderer: &Renderer,
    cancel: &CancelToken,
) -> Result<ExportReceipt, FormatError> {
    let mut bound_settings = settings.clone();
    bound_settings.limits = bound_settings
        .limits
        .with_resources(snapshot.sources.blobs().resources());
    let settings = &bound_settings;
    if settings.metadata == MetadataPolicy::Keep {
        return Err(FormatError::Unsupported(
            "metadata allowlist export not yet implemented",
        ));
    }
    let tile = renderer.render(snapshot, cancel)?;
    let _native = snapshot.sources.blobs().resources().scratch.reserve(
        settings
            .limits
            .image_bytes(tile.width(), tile.height(), 4, 4)?
            .checked_mul(3)
            .and_then(|n| n.checked_add(65536))
            .ok_or(CoreError::SizeOverflow)?,
    )?;
    settings
        .limits
        .image_bytes(tile.width(), tile.height(), 4, 4)?;
    let (bytes, detail) = match settings.format {
        ExportFormat::Tiff { .. } | ExportFormat::Png { .. } | ExportFormat::Jpeg { .. } => {
            encode_common(&tile, settings, cancel)?
        }
        ExportFormat::WebP {
            space,
            quality,
            lossless,
            alpha,
            matte,
        } => crate::extra_formats::encode_webp(
            &tile,
            space,
            quality,
            lossless,
            alpha,
            matte,
            &settings.limits,
            cancel,
        )?,
        ExportFormat::Bmp {
            space,
            alpha,
            matte,
        } => {
            crate::extra_formats::encode_bmp(&tile, space, alpha, matte, &settings.limits, cancel)?
        }
        ExportFormat::Gif { space, matte } => {
            crate::extra_formats::encode_gif(&tile, space, matte, &settings.limits, cancel)?
        }
        ExportFormat::Jxl {
            space,
            depth,
            alpha,
            matte,
        } => crate::extra_formats::encode_jxl(
            &tile,
            space,
            depth,
            alpha,
            matte,
            &settings.limits,
            cancel,
        )?,
        ExportFormat::Tiff16 { space } => {
            let mut samples = Vec::with_capacity(tile.pixels().len());
            for p in tile.pixels().chunks_exact(4) {
                samples.extend(
                    from_working([p[0], p[1], p[2]], space)
                        .map(|v| (v.clamp(0.0, 1.0) * 65535.0).round_ties_even() as u16),
                );
                samples.push((p[3] * 65535.0).round_ties_even() as u16);
            }
            let bytes = encode_tiff16_profile(
                tile.width(),
                tile.height(),
                &samples,
                &settings.limits,
                Some(&crate::icc::rgb_profile_in(
                    space,
                    settings.limits.resources(),
                )?),
            )?;
            cancel.check()?;
            output.write_all(&bytes)?;
            return Ok(ExportReceipt {
                bytes: bytes.len(),
                detail: format!(
                    "RGB16 explicit clip, ties-even, straight alpha; embedded ICC {space:?}; metadata removed"
                ),
            });
        }
        ExportFormat::Heif { av1, depth } => {
            let (bytes, detail) = crate::heif::encode(&tile, av1, depth, &settings.limits)?;
            cancel.check()?;
            output.write_all(&bytes)?;
            return Ok(ExportReceipt {
                bytes: bytes.len(),
                detail,
            });
        }
        ExportFormat::ExrFloat => {
            let w = tile.width() as usize;
            let mut image = Image::from_channels(
                (w, tile.height() as usize),
                SpecificChannels::rgba(|Vec2(x, y)| {
                    let p = &tile.pixels()[(y * w + x) * 4..];
                    (p[0], p[1], p[2], p[3])
                }),
            );
            image.attributes.chromaticities = Some(exr::meta::attribute::Chromaticities {
                red: Vec2(0.708, 0.292),
                green: Vec2(0.170, 0.797),
                blue: Vec2(0.131, 0.046),
                white: Vec2(0.3127, 0.3290),
            });
            let mut bytes = LimitedCursor {
                inner: Cursor::new(Vec::new()),
                limits: settings.limits.clone(),
                exceeded: false,
                reservation: None,
            };
            let encoded = image.write().non_parallel().to_buffered(&mut bytes);
            if bytes.exceeded {
                return Err(CoreError::ResourceLimit(LimitKind::BufferBytes).into());
            }
            encoded.map_err(|_| FormatError::InvalidData("EXR export"))?;
            let charge = bytes
                .reservation
                .take()
                .unwrap_or(settings.limits.resources().cpu.reserve(0)?);
            (
                limits::OwnedBuffer::new(bytes.inner.into_inner(), charge)?,
                "EXR FLOAT straight RGBA Rec2020 D65; no SDR mapping, metadata removed".into(),
            )
        }
    };
    cancel.check()?;
    settings.limits.check_input(bytes.len())?;
    output.write_all(&bytes)?;
    Ok(ExportReceipt {
        bytes: bytes.len(),
        detail,
    })
}

extern "C" {
    fn vy_tiff_common_write(
        data: *const u16,
        width: u32,
        height: u32,
        bits: u32,
        channels: u32,
        output: *mut u8,
        capacity: usize,
        length: *mut usize,
        profile: *const u8,
        profile_length: usize,
        cancelled: extern "C" fn(*const std::ffi::c_void) -> i32,
        token: *const std::ffi::c_void,
    ) -> i32;
    fn vy_jpeg_write(
        data: *const u8,
        width: u32,
        height: u32,
        quality: u32,
        profile: *const u8,
        profile_length: usize,
        output: *mut u8,
        capacity: usize,
        length: *mut usize,
        cancelled: extern "C" fn(*const std::ffi::c_void) -> i32,
        token: *const std::ffi::c_void,
    ) -> i32;
}

fn encode_common(
    tile: &LinearFrame,
    settings: &ExportSettings,
    cancel: &CancelToken,
) -> Result<(limits::OwnedBuffer<u8>, String), FormatError> {
    let limits = &settings.limits;
    let (space, depth, alpha, jpeg) = match settings.format {
        ExportFormat::Tiff {
            space,
            depth,
            alpha,
        }
        | ExportFormat::Png {
            space,
            depth,
            alpha,
        } => (space, depth, alpha, None),
        ExportFormat::Jpeg {
            space,
            quality,
            matte,
        } => {
            if !(1..=100).contains(&quality)
                || matte
                    .iter()
                    .any(|v| !v.is_finite() || !(0.0..=1.0).contains(v))
            {
                return Err(FormatError::InvalidData(
                    "JPEG quality 1..100 and finite SDR linear Rec2020 matte required",
                ));
            }
            (space, RasterDepth::Eight, false, Some((quality, matte)))
        }
        _ => unreachable!("common export branch"),
    };
    let channels = if alpha { 4 } else { 3 };
    let size = limits.image_bytes(tile.width(), tile.height(), channels, 2)?;
    let _samples = limits
        .resources()
        .scratch
        .reserve(size.checked_mul(2).ok_or(CoreError::SizeOverflow)?)?;
    let profile = crate::icc::rgb_profile_in(space, limits.resources())?;
    let mut samples = Vec::with_capacity(size / 2);
    let maximum = if depth.bits() == 8 { 255.0 } else { 65535.0 };
    for row in tile.pixels().chunks(tile.width() as usize * 4) {
        cancel.check()?;
        for p in row.chunks_exact(4) {
            if !alpha && jpeg.is_none() && p[3] != 1.0 {
                return Err(FormatError::Unsupported(
                    "RGB PNG/TIFF requires opaque pixels; select alpha to retain transparency",
                ));
            }
            let mut rgb = [p[0], p[1], p[2]];
            if let Some((_, matte)) = jpeg {
                rgb = std::array::from_fn(|c| rgb[c] * p[3] + matte[c] * (1.0 - p[3]));
            }
            let quantize = |v: f32| {
                let q = (v.clamp(0.0, 1.0) * maximum).round_ties_even() as u16;
                if depth.bits() == 8 {
                    q * 257
                } else {
                    q
                }
            };
            samples.extend(from_working(rgb, space).map(quantize));
            if alpha {
                samples.push(quantize(p[3]));
            }
        }
    }
    if matches!(settings.format, ExportFormat::Png { .. }) {
        let _codec = limits.resources().scratch.reserve(8 << 20)?;
        let mut info = png::Info::with_size(tile.width(), tile.height());
        info.color_type = if alpha {
            png::ColorType::Rgba
        } else {
            png::ColorType::Rgb
        };
        info.bit_depth = if depth.bits() == 8 {
            png::BitDepth::Eight
        } else {
            png::BitDepth::Sixteen
        };
        info.icc_profile = Some(std::borrow::Cow::Borrowed(&profile));
        let mut bytes = LimitedCursor {
            inner: Cursor::new(Vec::new()),
            limits: limits.clone(),
            exceeded: false,
            reservation: None,
        };
        let mut packed = Vec::with_capacity(size);
        for row in samples.chunks(tile.width() as usize * channels) {
            cancel.check()?;
            for &v in row {
                if depth.bits() == 8 {
                    packed.push((v / 257) as u8);
                } else {
                    packed.extend(v.to_be_bytes());
                }
            }
        }
        let result = (|| {
            let encoder = png::Encoder::with_info(&mut bytes, info)
                .map_err(|_| FormatError::InvalidData("PNG export settings"))?;
            let mut writer = encoder
                .write_header()
                .map_err(|_| FormatError::InvalidData("PNG export header"))?;
            writer
                .write_image_data(&packed)
                .map_err(|_| FormatError::InvalidData("PNG export pixels"))?;
            writer
                .finish()
                .map_err(|_| FormatError::InvalidData("PNG export end"))
        })();
        cancel.check()?;
        if bytes.exceeded {
            return Err(CoreError::ResourceLimit(LimitKind::BufferBytes).into());
        }
        result?;
        limits.check_input(bytes.inner.get_ref().len())?;
        let charge = bytes
            .reservation
            .take()
            .unwrap_or(limits.resources().cpu.reserve(0)?);
        return Ok((
            limits::OwnedBuffer::new(bytes.inner.into_inner(), charge)?,
            format!(
                "PNG {}-bit; alpha={alpha}; SDR explicit clip, ties-even; embedded ICC {space:?}; descriptive metadata removed; orientation normalized",
                depth.bits()
            ),
        ));
    }
    let cap = size
        .checked_mul(if jpeg.is_some() { 4 } else { 1 })
        .and_then(|n| n.checked_add(tile.height() as usize * 16))
        .and_then(|n| n.checked_add(profile.len() + 65536))
        .ok_or(CoreError::SizeOverflow)?;
    limits.check_buffer(cap)?;
    limits.check_input(cap)?;
    let charge = limits.resources().cpu.reserve(cap)?;
    let _native = limits.resources().scratch.reserve(
        cap.checked_mul(3)
            .and_then(|n| n.checked_add(1 << 20))
            .ok_or(CoreError::SizeOverflow)?,
    )?;
    let mut bytes = vec![0; cap];
    let mut length = 0;
    let token = std::ptr::from_ref(cancel).cast();
    let code = if let Some((quality, _)) = jpeg {
        let packed: Vec<u8> = samples.iter().map(|v| (v / 257) as u8).collect();
        // SAFETY: input is exact RGB8; destination and ICC are bounded live slices.
        unsafe {
            vy_jpeg_write(
                packed.as_ptr(),
                tile.width(),
                tile.height(),
                quality as u32,
                profile.as_ptr(),
                profile.len(),
                bytes.as_mut_ptr(),
                cap,
                &mut length,
                crate::raster::cancelled,
                token,
            )
        }
    } else {
        // SAFETY: exact interleaved u16 count; 8-bit values are multiples of 257.
        unsafe {
            vy_tiff_common_write(
                samples.as_ptr(),
                tile.width(),
                tile.height(),
                depth.bits(),
                channels as u32,
                bytes.as_mut_ptr(),
                cap,
                &mut length,
                profile.as_ptr(),
                profile.len(),
                crate::raster::cancelled,
                token,
            )
        }
    };
    cancel.check()?;
    if code != 0 || length > cap {
        return Err(FormatError::InvalidData(
            "common raster encoding failed or exceeded output capacity",
        ));
    }
    bytes.truncate(length);
    let detail = if let Some((quality, matte)) = jpeg {
        format!("JPEG lossy RGB8 4:4:4 quality={quality}; linear Rec2020 matte={matte:?}")
    } else {
        format!("TIFF {}-bit straight alpha={alpha}", depth.bits())
    };
    Ok((
        limits::OwnedBuffer::new(bytes, charge)?,
        format!(
            "{detail}; SDR explicit clip, ties-even; embedded ICC {space:?}; descriptive metadata removed; orientation normalized"
        ),
    ))
}

struct LimitedCursor {
    inner: Cursor<Vec<u8>>,
    limits: ResourceLimits,
    exceeded: bool,
    reservation: Option<limits::Reservation>,
}
impl Write for LimitedCursor {
    fn write(&mut self, input: &[u8]) -> std::io::Result<usize> {
        let end = usize::try_from(self.inner.position())
            .ok()
            .and_then(|p| p.checked_add(input.len()));
        if end.is_none_or(|n| self.limits.check_buffer(n).is_err()) {
            self.exceeded = true;
            return Err(std::io::Error::from(std::io::ErrorKind::OutOfMemory));
        }
        let end = end.expect("checked end");
        if end > self.inner.get_ref().capacity() {
            let capacity = end.max(self.inner.get_ref().capacity().saturating_mul(2));
            let charge = self.limits.resources().cpu.reserve(capacity).map_err(|_| {
                self.exceeded = true;
                std::io::Error::from(std::io::ErrorKind::OutOfMemory)
            })?;
            let length = self.inner.get_ref().len();
            self.inner.get_mut().reserve_exact(capacity - length);
            self.reservation = Some(charge);
        }
        self.inner.write(input)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}
impl Seek for LimitedCursor {
    fn seek(&mut self, from: std::io::SeekFrom) -> std::io::Result<u64> {
        let pos = self.inner.seek(from)?;
        if usize::try_from(pos)
            .ok()
            .is_none_or(|n| self.limits.check_buffer(n).is_err())
        {
            self.exceeded = true;
            return Err(std::io::Error::from(std::io::ErrorKind::OutOfMemory));
        }
        Ok(pos)
    }
}

#[cfg(test)]
mod file_publication_tests {
    use super::*;
    use std::{fs, sync::Arc};

    #[test]
    fn failure_cancellation_and_racing_targets_respect_publication_boundary() {
        let store = MemoryBlobStore::default();
        let frame =
            LinearFrame::new(1, 1, vec![0.2, 0.4, 0.6, 1.], &ResourceLimits::default()).unwrap();
        let source = stage_frame(
            &frame,
            None,
            "publication test".into(),
            &store,
            &CancelToken::default(),
        )
        .unwrap();
        let sources = Arc::new(SourceStore::new(vec![source.clone()], store.shared()).unwrap());
        let document = Document::new(
            DocumentState::from_source(source.id(), &sources).unwrap(),
            sources,
            HistoryLimits::default(),
        )
        .unwrap();
        let renderer = Renderer::new(
            RendererConfig {
                threads: 1,
                preference: BackendPreference::Cpu,
                ..Default::default()
            },
            Arc::new(store),
            None,
        )
        .unwrap();
        let settings = ExportSettings {
            format: ExportFormat::Png {
                space: RgbSpace::Srgb,
                depth: RasterDepth::Sixteen,
                alpha: true,
            },
            metadata: MetadataPolicy::StripAll,
            limits: ResourceLimits::default(),
        };
        let dir =
            std::env::temp_dir().join(format!("vlys-export-boundary-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("image.png");
        for point in [
            "created",
            "encoded",
            "file-sync",
            "before-publication",
            "published",
            "directory-sync",
        ] {
            for cancellation in [false, true] {
                fs::write(&path, b"old").unwrap();
                let policy = DestinationPolicy::Replace {
                    confirmed: true,
                    expected: crate::native::FileFingerprint::inspect(&path)
                        .unwrap()
                        .unwrap(),
                };
                let cancel = CancelToken::default();
                let mut fault = |at| {
                    if at == point {
                        if cancellation {
                            cancel.cancel();
                        } else {
                            return Err(std::io::Error::other("injected publication failure"));
                        }
                    }
                    Ok(())
                };
                let result = export_file_inner(
                    &document.snapshot(),
                    &path,
                    &policy,
                    &settings,
                    &renderer,
                    &cancel,
                    &mut fault,
                );
                if ["published", "directory-sync"].contains(&point) {
                    let receipt = if cancellation {
                        result.unwrap()
                    } else {
                        let Err(FileExportError::PublishedDurabilityUnknown { receipt, .. }) =
                            result
                        else {
                            panic!("must retain published receipt: {result:?}")
                        };
                        *receipt
                    };
                    assert!(receipt.matches_destination().unwrap());
                    assert!(fs::read(&path).unwrap().starts_with(b"\x89PNG"));
                    fs::write(&path, b"externally changed").unwrap();
                    assert!(!receipt.matches_destination().unwrap());
                } else {
                    if cancellation {
                        assert!(matches!(result, Err(FileExportError::Cancelled)));
                    } else {
                        assert!(matches!(result, Err(FileExportError::BeforePublication(_))));
                    }
                    assert_eq!(fs::read(&path).unwrap(), b"old", "{point}");
                }
                assert_eq!(fs::read_dir(&dir).unwrap().count(), 1, "{point}");
            }
        }
        for unique in [false, true] {
            fs::remove_file(&path).unwrap();
            let mut fault = |at| {
                if at == "before-publication" {
                    fs::write(&path, b"racing creator")?;
                }
                Ok(())
            };
            let policy = if unique {
                DestinationPolicy::UniqueName
            } else {
                DestinationPolicy::Fail
            };
            let result = export_file_inner(
                &document.snapshot(),
                &path,
                &policy,
                &settings,
                &renderer,
                &CancelToken::default(),
                &mut fault,
            );
            if unique {
                assert_eq!(result.unwrap().destination, dir.join("image (1).png"));
            } else {
                assert!(matches!(result, Err(FileExportError::Conflict { .. })));
            }
            assert_eq!(fs::read(&path).unwrap(), b"racing creator");
        }
        // Change AFTER the request preflight, immediately before its publication recheck.
        let policy = DestinationPolicy::Replace {
            confirmed: true,
            expected: crate::native::FileFingerprint::inspect(&path)
                .unwrap()
                .unwrap(),
        };
        let mut fault = |at| {
            if at == "before-publication" {
                fs::write(&path, b"changed while encoding")?;
            }
            Ok(())
        };
        assert!(matches!(
            export_file_inner(
                &document.snapshot(),
                &path,
                &policy,
                &settings,
                &renderer,
                &CancelToken::default(),
                &mut fault
            ),
            Err(FileExportError::Conflict { .. })
        ));
        assert_eq!(fs::read(&path).unwrap(), b"changed while encoding");
        // Rename transfers ownership away from the temp pathname. A later
        // file at that name is not ours to clean.
        let policy = DestinationPolicy::Replace {
            confirmed: true,
            expected: crate::native::FileFingerprint::inspect(&path)
                .unwrap()
                .unwrap(),
        };
        let mut former_temp = None;
        let mut fault = |at| {
            if at == "created" {
                former_temp = fs::read_dir(&dir)
                    .unwrap()
                    .map(|e| e.unwrap().path())
                    .find(|p| p.extension().is_some_and(|e| e == "tmp"));
            }
            if at == "published" {
                fs::write(former_temp.as_ref().unwrap(), b"not owned by exporter")?;
            }
            Ok(())
        };
        export_file_inner(
            &document.snapshot(),
            &path,
            &policy,
            &settings,
            &renderer,
            &CancelToken::default(),
            &mut fault,
        )
        .unwrap();
        assert_eq!(
            fs::read(former_temp.unwrap()).unwrap(),
            b"not owned by exporter"
        );
        fs::remove_dir_all(dir).unwrap();
    }
}
