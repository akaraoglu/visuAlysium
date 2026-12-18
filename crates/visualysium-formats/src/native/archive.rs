use super::*;
use sha2::Digest;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
    path::Path,
    sync::Arc,
};
use zip::{write::SimpleFileOptions, CompressionMethod, ZipArchive, ZipWriter};

/// Hard ceilings, also applied to observed output. Applications may lower them.
#[derive(Debug, Clone)]
pub struct NativeLimits {
    pub entries: u64,
    pub manifest: u64,
    pub state_page: u64,
    pub central_directory: u64,
    pub metadata: u64,
    pub profile: u64,
    pub original: u64,
    pub entry: u64,
    pub aggregate: u64,
    pub input: u64,
    pub ratio: u64,
}
impl Default for NativeLimits {
    fn default() -> Self {
        Self {
            entries: 2_000_000,
            manifest: 64 << 20,
            state_page: 256 << 20,
            central_directory: 256 << 20,
            metadata: 256 << 20,
            profile: 16 << 20,
            original: 4 << 30,
            entry: 16 << 30,
            aggregate: 64 << 30,
            input: 16 << 30,
            ratio: 1000,
        }
    }
}
impl NativeLimits {
    fn entry_size(&self, size: u64, compressed: u64) -> Result<(), FormatError> {
        if size > self.entry || (size > 1 << 20 && size > compressed.saturating_mul(self.ratio)) {
            return Err(invalid("native entry size or compression ratio limit"));
        }
        Ok(())
    }
}
#[derive(Debug, Clone, Default)]
pub struct LoadOptions {
    pub limits: NativeLimits,
}
#[derive(Deserialize)]
struct PageRoles {
    profiles: ProfileSet,
    metadata: MetadataRoles,
}
#[derive(Deserialize)]
struct MetadataRoles {
    original_exif: Option<ContentHash>,
    original_iptc: Option<ContentHash>,
    original_xmp: Option<ContentHash>,
}
pub struct LoadedProject {
    pub document: Document,
    pub save_id: Uuid,
    pub destination_fingerprint: super::FileFingerprint,
    /// Same-major optional fields must be passed back on a subsequent save.
    optional_fields: OptionalFields,
    pub preview_available: bool,
    pub preview_status: PreviewStatus,
}
impl LoadedProject {
    pub fn optional_fields(&self) -> &BTreeMap<String, serde_json::Value> {
        &self.optional_fields
    }
    pub fn save_options(&self) -> super::SaveOptions {
        super::SaveOptions {
            optional_fields: self.optional_fields.clone(),
            ..Default::default()
        }
    }
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(b[at..at + 2].try_into().expect("fixed header"))
}
fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().expect("fixed header"))
}
fn u64_at(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().expect("fixed header"))
}
fn allowed_name(name: &[u8]) -> bool {
    name == b"mimetype"
        || name == b"manifest.json"
        || name == b"preview/merged.png"
        || (name.len() == 77
            && name.starts_with(b"blobs/sha256/")
            && name[13..]
                .iter()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b)))
}

/// Inspect the fixed footer and central table *before* ZipArchive allocates.
/// v1 has no archive/entry comments or prepended executable data.
fn preflight(
    file: &mut File,
    limits: &NativeLimits,
    resources: &limits::Resources,
) -> Result<limits::Reservation, FormatError> {
    let end = file.seek(SeekFrom::End(0))?;
    if end < 22 || end > limits.input {
        return Err(invalid("native input size limit"));
    }
    file.seek(SeekFrom::End(-22))?;
    let mut e = [0; 22];
    file.read_exact(&mut e)?;
    if &e[..4] != b"PK\x05\x06"
        || u16_at(&e, 4) != 0
        || u16_at(&e, 6) != 0
        || u16_at(&e, 8) != u16_at(&e, 10)
        || u16_at(&e, 20) != 0
    {
        return Err(invalid("native ZIP footer"));
    }
    let mut count = u64::from(u16_at(&e, 10));
    let mut size = u64::from(u32_at(&e, 12));
    let mut start = u64::from(u32_at(&e, 16));
    let mut table_end = end - 22;
    if count == 65535 || size == u32::MAX as u64 || start == u32::MAX as u64 {
        if end < 98 {
            return Err(invalid("ZIP64 footer"));
        }
        file.seek(SeekFrom::Start(end - 42))?;
        let mut locator = [0; 20];
        file.read_exact(&mut locator)?;
        if &locator[..4] != b"PK\x06\x07" || u32_at(&locator, 4) != 0 || u32_at(&locator, 16) != 1 {
            return Err(invalid("ZIP64 locator"));
        }
        table_end = u64_at(&locator, 8);
        if table_end.checked_add(56) != Some(end - 42) {
            return Err(invalid("ZIP64 arithmetic"));
        }
        file.seek(SeekFrom::Start(table_end))?;
        let mut z = [0; 56];
        file.read_exact(&mut z)?;
        if &z[..4] != b"PK\x06\x06"
            || u64_at(&z, 4) != 44
            || u32_at(&z, 16) != 0
            || u32_at(&z, 20) != 0
            || u64_at(&z, 24) != u64_at(&z, 32)
        {
            return Err(invalid("ZIP64 record"));
        }
        count = u64_at(&z, 32);
        size = u64_at(&z, 40);
        start = u64_at(&z, 48);
    }
    if count < 2
        || count > limits.entries
        || size > limits.central_directory
        || count.checked_mul(46).is_none_or(|n| n > size)
        || start.checked_add(size) != Some(table_end)
    {
        return Err(invalid("native central directory limits"));
    }
    let peak = size
        .checked_mul(4)
        .and_then(|n| n.checked_add(count.checked_mul(2048)?))
        .and_then(|n| n.checked_add(65536))
        .and_then(|n| usize::try_from(n).ok())
        .ok_or(CoreError::SizeOverflow)?;
    let charge = resources.scratch.reserve(peak)?;
    file.seek(SeekFrom::Start(start))?;
    for _ in 0..count {
        let mut c = [0; 46];
        file.read_exact(&mut c)?;
        let name_length = usize::from(u16_at(&c, 28));
        let extra = u64::from(u16_at(&c, 30));
        if &c[..4] != b"PK\x01\x02"
            || !(8..=77).contains(&name_length)
            || extra > 4096
            || u16_at(&c, 32) != 0
            || u16_at(&c, 34) != 0
            || u16_at(&c, 8) & !0x0808 != 0
            || ![0, 8].contains(&u16_at(&c, 10))
        {
            return Err(invalid("native central entry"));
        }
        let mut name = [0; 77];
        file.read_exact(&mut name[..name_length])?;
        if !allowed_name(&name[..name_length]) {
            return Err(invalid("noncanonical native entry name"));
        }
        let mut extra_bytes = [0; 4096];
        file.read_exact(&mut extra_bytes[..extra as usize])?;
        let mut local_offset = u64::from(u32_at(&c, 42));
        let mut at = 0;
        let mut zip64_seen = false;
        while at < extra as usize {
            if at + 4 > extra as usize {
                return Err(invalid("central extra bounds"));
            }
            let tag = u16_at(&extra_bytes, at);
            let length = usize::from(u16_at(&extra_bytes, at + 2));
            at += 4;
            let data = extra_bytes
                .get(at..at.checked_add(length).ok_or(CoreError::SizeOverflow)?)
                .filter(|_| at + length <= extra as usize)
                .ok_or_else(|| invalid("central extra bounds"))?;
            if tag == 1 {
                if zip64_seen {
                    return Err(invalid("duplicate ZIP64 extra"));
                }
                zip64_seen = true;
                let mut position = 0;
                for field in [24, 20, 42] {
                    if u32_at(&c, field) == u32::MAX {
                        let value = data
                            .get(position..position + 8)
                            .ok_or_else(|| invalid("ZIP64 extra bounds"))?;
                        if field == 42 {
                            local_offset = u64_at(value, 0);
                        }
                        position += 8;
                    }
                }
            }
            at += length;
        }
        if u32_at(&c, 42) == u32::MAX && !zip64_seen {
            return Err(invalid("missing ZIP64 local offset"));
        }
        if file.stream_position()? > table_end {
            return Err(invalid("central directory bounds"));
        }
        let next = file.stream_position()?;
        // Local headers are also inspected before the ZIP implementation may
        // allocate an extra-field buffer while checking consistency.
        if local_offset.checked_add(30).is_none_or(|n| n > start) {
            return Err(invalid("local header offset"));
        }
        file.seek(SeekFrom::Start(local_offset))?;
        let mut local = [0; 30];
        file.read_exact(&mut local)?;
        let local_name = u64::from(u16_at(&local, 26));
        let local_extra = u64::from(u16_at(&local, 28));
        if &local[..4] != b"PK\x03\x04"
            || !(8..=77).contains(&local_name)
            || local_extra > 4096
            || local_offset
                .checked_add(30 + local_name + local_extra)
                .is_none_or(|n| n > start)
        {
            return Err(invalid("local header metadata bounds"));
        }
        file.seek(SeekFrom::Start(next))?;
    }
    if file.stream_position()? != table_end {
        return Err(invalid("central directory count"));
    }
    file.rewind()?;
    Ok(charge)
}

fn read_entry<R: Read>(
    reader: &mut R,
    size: u64,
    ceiling: u64,
    resources: &limits::Resources,
    cancel: &CancelToken,
) -> Result<limits::OwnedBuffer<u8>, FormatError> {
    if size > ceiling {
        return Err(invalid("native structured entry limit"));
    }
    let n = usize::try_from(size).map_err(|_| CoreError::SizeOverflow)?;
    let charge = resources.scratch.reserve(n)?;
    let mut bytes = Vec::with_capacity(n);
    let mut block = [0; 65536];
    loop {
        cancel.check()?;
        let got = reader.read(&mut block)?;
        if got == 0 {
            break;
        }
        if bytes.len().checked_add(got).is_none_or(|len| len > n) {
            return Err(invalid("observed native entry length"));
        }
        bytes.extend_from_slice(&block[..got]);
    }
    if bytes.len() != n {
        return Err(invalid("truncated native entry"));
    }
    Ok(limits::OwnedBuffer::new(bytes, charge)?)
}

#[derive(Deserialize)]
pub(super) struct Envelope {
    schema: Schema,
    required_features: Vec<String>,
    save_id: Uuid,
    preview: String,
    #[serde(default)]
    preview_unavailable: Option<PreviewUnavailableReason>,
}
impl Envelope {
    fn preview_status(&self) -> Result<PreviewStatus, FormatError> {
        match (self.preview.as_str(), &self.preview_unavailable) {
            ("merged-srgb8-v1", None) => Ok(PreviewStatus::Available),
            ("unavailable-v1", Some(reason)) => {
                let text = match reason {
                    PreviewUnavailableReason::UnimplementedOperation { tag, version } => {
                        if *version == 0 {
                            return Err(invalid("native preview reason version"));
                        }
                        tag
                    }
                    PreviewUnavailableReason::UnimplementedConfiguration { configuration } => {
                        configuration
                    }
                };
                if text.is_empty() || text.len() > 128 {
                    return Err(invalid("native preview reason"));
                }
                Ok(PreviewStatus::Unavailable(reason.clone()))
            }
            _ => Err(FormatError::Unsupported("native preview version or status")),
        }
    }
}
struct OpenedArchive {
    archive: ZipArchive<File>,
    names: BTreeSet<String>,
    destination_fingerprint: super::FileFingerprint,
    bytes: limits::OwnedBuffer<u8>,
    envelope: Envelope,
    _table_charge: limits::Reservation,
    _decode: limits::Reservation,
}

fn open_native(
    path: &Path,
    options: &LoadOptions,
    resources: &limits::Resources,
    cancel: &CancelToken,
) -> Result<OpenedArchive, FormatError> {
    let mut file = File::open(path)?;
    let _table_charge = preflight(&mut file, &options.limits, resources)?;
    let destination_fingerprint = super::FileFingerprint::from_open_file(&mut file, cancel)?;
    let mut archive = ZipArchive::new(file).map_err(zip_error)?;
    archive.validate_header_consistency().map_err(zip_error)?;
    let mut total = 0u64;
    let mut names = BTreeSet::new();
    for i in 0..archive.len() {
        cancel.check()?;
        let entry = archive.by_index(i).map_err(zip_error)?;
        options
            .limits
            .entry_size(entry.size(), entry.compressed_size())?;
        total = total
            .checked_add(entry.size())
            .ok_or(CoreError::SizeOverflow)?;
        if total > options.limits.aggregate
            || !allowed_name(entry.name_raw())
            || !names.insert(entry.name().map_err(zip_error)?.into_owned())
            || entry.encrypted()
            || entry.unix_mode().is_some_and(|m| m & 0o170000 != 0o100000)
            || !matches!(
                entry.compression(),
                CompressionMethod::Stored | CompressionMethod::Deflated
            )
        {
            return Err(invalid("native entry or aggregate limit"));
        }
        if i == 0
            && (entry.name().map_err(zip_error)? != "mimetype"
                || entry.header_start() != 0
                || entry.compression() != CompressionMethod::Stored)
        {
            return Err(invalid("first stored mimetype"));
        }
    }
    {
        let mut entry = archive.by_index(0).map_err(zip_error)?;
        let size = entry.size();
        if &*read_entry(&mut entry, size, MIMETYPE.len() as u64, resources, cancel)? != MIMETYPE {
            return Err(invalid("native mimetype"));
        }
    }
    let mut entry = archive.by_name("manifest.json").map_err(zip_error)?;
    let size = entry.size();
    let bytes = read_entry(&mut entry, size, options.limits.manifest, resources, cancel)?;
    drop(entry);
    // Conservative peak covers typed index/source trees, opaque optional fields
    // and the independent canonicalization pass. No uncharged JSON tree is built.
    let _decode = resources.scratch.reserve(
        bytes
            .len()
            .checked_mul(128)
            .and_then(|n| n.checked_add(4096))
            .ok_or(CoreError::SizeOverflow)?,
    )?;
    // Compare the canonical bytes to a duplicate-key-rejecting parse. A generic
    // Value canonical check catches repeated/unsorted object keys at every level.
    let value: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|_| invalid("native manifest JSON"))?;
    if *canonical_bytes_in(&value, resources)? != *bytes {
        return Err(invalid("noncanonical or duplicate manifest fields"));
    }
    drop(value);
    let envelope: Envelope =
        serde_json::from_slice(&bytes).map_err(|_| invalid("native envelope JSON"))?;
    if envelope.save_id.get_version_num() != 4 {
        return Err(invalid("native save identity"));
    }
    Ok(OpenedArchive {
        archive,
        names,
        destination_fingerprint,
        bytes,
        envelope,
        _table_charge,
        _decode,
    })
}

pub fn load_native(
    path: &Path,
    options: &LoadOptions,
    sink: &dyn BlobStore,
    cancel: &CancelToken,
) -> Result<LoadedProject, FormatError> {
    let resources = sink.resources();
    let OpenedArchive {
        mut archive,
        names,
        destination_fingerprint,
        bytes,
        envelope,
        _table_charge,
        _decode,
    } = open_native(path, options, &resources, cancel)?;
    if envelope.schema.major != 1
        || envelope.schema.minor != 0
        || envelope
            .required_features
            .iter()
            .any(|s| !FEATURES.contains(&s.as_str()))
        || FEATURES
            .iter()
            .any(|s| !envelope.required_features.iter().any(|f| f == s))
    {
        return Err(FormatError::Unsupported(
            "native schema or required feature",
        ));
    }
    let preview_status = envelope.preview_status()?;
    let manifest: Manifest =
        serde_json::from_slice(&bytes).map_err(|_| invalid("native manifest JSON"))?;
    let mut expected: BTreeSet<_> = ["mimetype".to_owned(), "manifest.json".to_owned()].into();
    if preview_status == PreviewStatus::Available {
        expected.insert("preview/merged.png".into());
    }
    let mut seen = BTreeSet::new();
    let mut original_limits: BTreeMap<ContentHash, u64> = BTreeMap::new();
    for source in &manifest.sources {
        if let Some(original) = source.original() {
            original_limits
                .entry(original)
                .or_insert(options.limits.original);
        }
        if let Some(profile) = source.typed_provenance().input_profile {
            original_limits
                .entry(profile)
                .and_modify(|n| *n = (*n).min(options.limits.profile))
                .or_insert(options.limits.profile);
        }
    }
    // Validate state-page streams first, so profile and metadata role limits are
    // known before an Original stream may allocate or enter the supplied store.
    let ordered = manifest
        .blobs
        .iter()
        .filter(|b| matches!(b.kind, BlobKind::State))
        .chain(
            manifest
                .blobs
                .iter()
                .filter(|b| !matches!(b.kind, BlobKind::State)),
        );
    let mut load_leases = Vec::new();
    for blob in ordered {
        if !seen.insert(blob.hash) {
            return Err(invalid("duplicate native blob"));
        }
        let name = blob_name(blob.hash);
        expected.insert(name.clone());
        let mut entry = archive.by_name(&name).map_err(zip_error)?;
        if entry.size() != blob.length
            || matches!(blob.kind, BlobKind::Original) && blob.length > options.limits.original
            || matches!(blob.kind, BlobKind::LinearPixels)
                && !(20..=1_048_592).contains(&blob.length)
            || matches!(blob.kind, BlobKind::State) && blob.length > options.limits.state_page
            || matches!(blob.kind, BlobKind::Original)
                && original_limits
                    .get(&blob.hash)
                    .is_none_or(|max| blob.length > *max)
        {
            return Err(invalid("native blob length"));
        }
        let mut input = Observed {
            inner: &mut entry,
            remaining: blob.length,
            count: 0,
            cancel,
        };
        let actual = sink.put(blob.kind, &mut input, blob.length, cancel)?;
        // Force CRC/EOF even if a sink reads exactly its advertised byte count.
        let mut tail = [0];
        if input.read(&mut tail)? != 0 || input.count != blob.length || actual != blob.hash {
            return Err(invalid("native blob integrity"));
        }
        load_leases.push(sink.pin(&[actual])?);
        if matches!(blob.kind, BlobKind::State) {
            let mut page = sink.open(actual)?;
            let page = read_entry(
                &mut page,
                blob.length,
                options.limits.state_page,
                &resources,
                cancel,
            )?;
            let roles: PageRoles =
                serde_json::from_slice(&page).map_err(|_| invalid("state role references"))?;
            for profile in [
                roles.profiles.input,
                roles.profiles.output,
                roles.profiles.proof,
            ]
            .into_iter()
            .flatten()
            {
                original_limits
                    .entry(profile)
                    .and_modify(|n| *n = (*n).min(options.limits.profile))
                    .or_insert(options.limits.profile);
            }
            for metadata in [
                roles.metadata.original_exif,
                roles.metadata.original_iptc,
                roles.metadata.original_xmp,
            ]
            .into_iter()
            .flatten()
            {
                original_limits
                    .entry(metadata)
                    .and_modify(|n| *n = (*n).min(options.limits.metadata))
                    .or_insert(options.limits.metadata);
            }
        }
    }
    if names != expected {
        return Err(invalid("missing or unreferenced native entries"));
    }
    if preview_status == PreviewStatus::Available {
        read_preview(&mut archive, &resources, cancel)?;
    }
    let declared_sources: BTreeSet<_> = manifest.sources.iter().map(SourceRecord::id).collect();
    let sources = Arc::new(SourceStore::new(manifest.sources, sink.shared())?);
    let document = Document::from_project(manifest.project, sources)?;
    // Core reconstructs the entire graph before it is exposed. Verify the
    // manifest embeds exactly the transitive roots, including old source sets.
    let capture = document.capture_project()?;
    let mut used = BTreeSet::new();
    let mut used_sources = BTreeSet::new();
    for root in capture.roots() {
        used.extend(root.blob_roots().iter().copied());
        used.extend(root.sources().records().flat_map(SourceRecord::blob_roots));
        used_sources.extend(root.sources().records().map(SourceRecord::id));
    }
    if used != seen || used_sources != declared_sources {
        return Err(invalid("unreferenced or missing authoritative blob"));
    }
    validate_roles(&capture, &manifest.blobs, &options.limits)?;
    let optional_fields = OptionalFields::from_owned_in(manifest.optional, &resources)?;
    Ok(LoadedProject {
        document,
        save_id: manifest.envelope.save_id,
        destination_fingerprint,
        optional_fields,
        preview_available: preview_status == PreviewStatus::Available,
        preview_status,
    })
}

/// Validated convenience PNG only. This never contains an editable document,
/// source registry or authoritative blob handles.
pub struct NativePreview {
    pub png: limits::OwnedBuffer<u8>,
    pub width: u32,
    pub height: u32,
}

/// View a compatible embedded PNG even when editable semantics are unknown.
/// This deliberately does not deserialize state pages or publish source blobs.
pub fn load_native_preview(
    path: &Path,
    options: &LoadOptions,
    resources: &limits::Resources,
    cancel: &CancelToken,
) -> Result<NativePreview, FormatError> {
    let mut opened = open_native(path, options, resources, cancel)?;
    if opened.envelope.preview_status()? != PreviewStatus::Available {
        return Err(FormatError::Unsupported("native preview unavailable"));
    }
    // Unknown editable semantics cannot be interpreted, but all archive streams
    // still obey observed-length and CRC checks. No source is admitted.
    for i in 0..opened.archive.len() {
        cancel.check()?;
        let mut entry = opened.archive.by_index(i).map_err(zip_error)?;
        let size = entry.size();
        let mut input = Observed {
            inner: &mut entry,
            remaining: size,
            count: 0,
            cancel,
        };
        let mut block = [0; 65536];
        while input.read(&mut block)? != 0 {}
        if input.count != size {
            return Err(invalid("truncated native entry"));
        }
    }
    read_preview(&mut opened.archive, resources, cancel)
}

fn read_preview(
    archive: &mut ZipArchive<File>,
    resources: &limits::Resources,
    cancel: &CancelToken,
) -> Result<NativePreview, FormatError> {
    let mut entry = archive.by_name("preview/merged.png").map_err(zip_error)?;
    let size = entry.size();
    let preview = read_entry(&mut entry, size, 16 << 20, resources, cancel)?;
    let _png_peak = resources.scratch.reserve(9 << 20)?;
    let decoder = png::Decoder::new_with_limits(
        std::io::Cursor::new(&*preview),
        png::Limits { bytes: 8 << 20 },
    );
    let mut reader = decoder
        .read_info()
        .map_err(|_| invalid("native preview PNG"))?;
    let (width, height) = (reader.info().width, reader.info().height);
    if width == 0
        || height == 0
        || width > 512
        || height > 512
        || reader.info().color_type != png::ColorType::Rgba
        || reader.info().bit_depth != png::BitDepth::Eight
        || reader.info().animation_control.is_some()
    {
        return Err(invalid("native preview dimensions"));
    }
    let output_size = reader
        .output_buffer_size()
        .filter(|n| *n <= 1 << 20)
        .ok_or_else(|| invalid("native preview allocation"))?;
    let mut pixels = vec![0; output_size];
    reader
        .next_frame(&mut pixels)
        .map_err(|_| invalid("native preview pixels"))?;
    reader.finish().map_err(|_| invalid("native preview end"))?;
    Ok(NativePreview {
        png: preview,
        width,
        height,
    })
}

struct Observed<'a, R> {
    inner: R,
    remaining: u64,
    count: u64,
    cancel: &'a CancelToken,
}
impl<R: Read> Read for Observed<'_, R> {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        self.cancel.check().map_err(std::io::Error::other)?;
        let max = usize::try_from(self.remaining.saturating_add(1)).unwrap_or(usize::MAX);
        let length = out.len().min(max);
        let n = self.inner.read(&mut out[..length])?;
        if n as u64 > self.remaining {
            return Err(std::io::Error::other("observed decompression limit"));
        }
        self.remaining -= n as u64;
        self.count += n as u64;
        Ok(n)
    }
}

fn descriptor(
    capture: &ProjectSnapshot,
    hash: ContentHash,
    cancel: &CancelToken,
) -> Result<Blob, FormatError> {
    let mut input = capture.blobs().open(hash)?;
    let mut hashes = [
        hasher(BlobKind::Original),
        hasher(BlobKind::LinearPixels),
        hasher(BlobKind::State),
    ];
    let mut block = [0; 65536];
    let mut length = 0u64;
    loop {
        cancel.check()?;
        let n = input.read(&mut block)?;
        if n == 0 {
            break;
        }
        length = length
            .checked_add(n as u64)
            .ok_or(CoreError::SizeOverflow)?;
        for h in &mut hashes {
            h.update(&block[..n]);
        }
    }
    for (h, kind) in
        hashes
            .into_iter()
            .zip([BlobKind::Original, BlobKind::LinearPixels, BlobKind::State])
    {
        if ContentHash(h.finalize().into()) == hash {
            return Ok(Blob { hash, kind, length });
        }
    }
    Err(invalid("captured blob typed hash"))
}

fn validate_roles(
    capture: &ProjectSnapshot,
    blobs: &[Blob],
    limits: &NativeLimits,
) -> Result<(), FormatError> {
    let map: BTreeMap<_, _> = blobs.iter().map(|b| (b.hash, b)).collect();
    let mut metadata = BTreeSet::new();
    let mut pages = BTreeSet::new();
    let mut normalized_metadata = 0u64;
    // State-page bytes remain authoritative. A bounded scan of profile/metadata
    // references supplies role-specific limits; Core supplies typed validation.
    for root in capture.roots() {
        if !pages.insert(root.blob()) {
            continue;
        }
        let b = map.get(&root.blob()).ok_or_else(|| invalid("state blob"))?;
        if !matches!(b.kind, BlobKind::State) || b.length != root.byte_length() as u64 {
            return Err(invalid("state blob descriptor"));
        }
        for source in root.sources().records() {
            if let Some(profile) = source.typed_provenance().input_profile {
                check_role(&map, profile, limits.profile, false)?;
            }
            if let Some(original) = source.original() {
                check_role(&map, original, limits.original, false)?;
            }
            for tile in source.tiles() {
                check_role(&map, tile.hash, u64::from(tile.byte_length), true)?;
            }
        }
        // Canonical pages are bounded JSON. This pass never becomes a mutable
        // document model, and all buffers are charged to shared scratch.
        let resources = capture.blobs().resources();
        let charge = resources.scratch.reserve(
            root.byte_length()
                .checked_mul(128)
                .ok_or(CoreError::SizeOverflow)?,
        )?;
        let mut input = capture.blobs().open(root.blob())?;
        let bytes = read_entry(
            &mut input,
            b.length,
            limits.state_page,
            &resources,
            &CancelToken::default(),
        )?;
        let value: serde_json::Value =
            serde_json::from_slice(&bytes).map_err(|_| invalid("state JSON"))?;
        for key in ["input", "output", "proof"] {
            if let Some(v) = value["profiles"].get(key).filter(|v| !v.is_null()) {
                let hash: ContentHash =
                    serde_json::from_value(v.clone()).map_err(|_| invalid("profile reference"))?;
                check_role(&map, hash, limits.profile, false)?;
            }
        }
        for key in ["original_exif", "original_iptc", "original_xmp"] {
            if let Some(v) = value["metadata"].get(key).filter(|v| !v.is_null()) {
                let hash: ContentHash =
                    serde_json::from_value(v.clone()).map_err(|_| invalid("metadata reference"))?;
                check_role(&map, hash, limits.metadata, false)?;
                metadata.insert(hash);
            }
        }
        // Normalized metadata fields count toward the same aggregate.
        let fields = serde_json::to_vec(&value["metadata"]["fields"])
            .map_err(|_| invalid("metadata fields"))?;
        normalized_metadata = normalized_metadata
            .checked_add(fields.len() as u64)
            .ok_or(CoreError::SizeOverflow)?;
        if normalized_metadata > limits.metadata {
            return Err(invalid("metadata size"));
        }
        drop(charge);
    }
    let total = metadata.into_iter().try_fold(normalized_metadata, |n, h| {
        n.checked_add(map[&h].length).ok_or(CoreError::SizeOverflow)
    })?;
    if total > limits.metadata {
        return Err(invalid("metadata aggregate"));
    }
    Ok(())
}
fn check_role(
    map: &BTreeMap<ContentHash, &Blob>,
    hash: ContentHash,
    max: u64,
    tile: bool,
) -> Result<(), FormatError> {
    let b = map.get(&hash).ok_or_else(|| invalid("blob reference"))?;
    if b.length > max
        || tile != matches!(b.kind, BlobKind::LinearPixels)
        || !tile && !matches!(b.kind, BlobKind::Original)
    {
        return Err(invalid("typed blob role or size"));
    }
    Ok(())
}

/// Build the actual bounded captured-state preview via Core's mip evaluator.
fn preview(
    capture: &ProjectSnapshot,
    cancel: &CancelToken,
) -> Result<limits::OwnedBuffer<u8>, FormatError> {
    let c = capture.current().state.canvas();
    let mut mip = 0;
    while c.width.div_ceil(1 << mip) > 512 || c.height.div_ceil(1 << mip) > 512 {
        mip += 1;
    }
    let (w, h) = (c.width.div_ceil(1 << mip), c.height.div_ceil(1 << mip));
    let resources = capture.blobs().resources();
    let _work = resources.scratch.reserve(
        (w as usize * h as usize * 4)
            .checked_add(4 << 20)
            .ok_or(CoreError::SizeOverflow)?,
    )?;
    let renderer = Renderer::new(RendererConfig::default(), capture.blobs().clone(), None)?;
    let result = renderer
        .submit(RenderRequest {
            snapshot: capture.current().clone(),
            preview: None,
            view_epoch: 0,
            roi: RectI {
                x: 0,
                y: 0,
                width: c.width,
                height: c.height,
            },
            mip,
            purpose: RenderPurpose::Export,
            quality: Quality::Full,
            colour: ColourPipeline::working(),
            cancel: cancel.clone(),
        })?
        .wait()
        .map_err(preview_render_error)?;
    let mut rgba = vec![0; w as usize * h as usize * 4];
    for (coord, tile) in &result.pixels.tiles {
        for y in 0..tile.height() {
            for x in 0..tile.width() {
                let px = coord.x * 256 + x;
                let py = coord.y * 256 + y;
                let at = ((py * w + px) * 4) as usize;
                let p = tile.sample(x, y);
                let rgb = from_working([p[0], p[1], p[2]], RgbSpace::Srgb);
                if rgb.iter().chain(p.iter()).any(|v| !v.is_finite()) {
                    return Err(CoreError::NumericFailure.into());
                }
                for n in 0..3 {
                    rgba[at + n] = (rgb[n].clamp(0., 1.) * 255.).round_ties_even() as u8;
                }
                rgba[at + 3] = (p[3].clamp(0., 1.) * 255.).round_ties_even() as u8;
            }
        }
    }
    let charge = resources.cpu.reserve(2 << 20)?;
    let mut bytes = Vec::with_capacity(2 << 20);
    {
        let mut encoder = png::Encoder::new(&mut bytes, w, h);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_source_srgb(png::SrgbRenderingIntent::RelativeColorimetric);
        let mut writer = encoder
            .write_header()
            .map_err(|_| invalid("preview PNG writer"))?;
        writer
            .write_image_data(&rgba)
            .map_err(|_| invalid("preview PNG pixels"))?;
        writer.finish().map_err(|_| invalid("preview PNG finish"))?;
    }
    Ok(limits::OwnedBuffer::new(bytes, charge)?)
}

fn preview_render_error(error: RenderError) -> FormatError {
    match error {
        RenderError::Core(error) => FormatError::Core(error),
        other => FormatError::Render(other),
    }
}

fn unavailable_reason(error: &FormatError) -> Option<PreviewUnavailableReason> {
    match error {
        FormatError::Core(CoreError::UnsupportedAlgorithm { tag, version }) => {
            Some(PreviewUnavailableReason::UnimplementedOperation {
                tag: (*tag).into(),
                version: *version,
            })
        }
        _ => None,
    }
}

fn preflight_archive_space(
    file: &File,
    estimate: u64,
    options: &super::SaveOptions,
) -> Result<(), FormatError> {
    if estimate > options.disk_quota || estimate > options.limits.input {
        return Err(invalid("native disk quota or free space"));
    }
    #[cfg(unix)]
    {
        let free = rustix::fs::fstatvfs(file).map_err(std::io::Error::from)?;
        if estimate > free.f_bavail.saturating_mul(free.f_frsize) {
            return Err(invalid("native disk quota or free space"));
        }
        #[cfg(target_os = "linux")]
        rustix::fs::fallocate(file, rustix::fs::FallocateFlags::KEEP_SIZE, 0, estimate)
            .map_err(std::io::Error::from)?;
    }
    #[cfg(not(unix))]
    let _ = file;
    Ok(())
}

pub(super) fn write_archive(
    file: &mut File,
    capture: &ProjectSnapshot,
    save_id: Uuid,
    options: &super::SaveOptions,
    cancel: &CancelToken,
) -> Result<(), FormatError> {
    let resources = capture.blobs().resources();
    let _stream = resources.scratch.reserve(2 * 65536 + 4096)?;
    let count = capture.roots().try_fold(0usize, |n, r| {
        n.checked_add(r.blob_roots().len())
            .and_then(|n| {
                r.sources()
                    .records()
                    .try_fold(n, |n, s| n.checked_add(s.blob_roots().count()))
            })
            .ok_or(CoreError::SizeOverflow)
    })?;
    let _index = resources
        .scratch
        .reserve(count.checked_mul(4096).ok_or(CoreError::SizeOverflow)?)?;
    let mut hashes = BTreeSet::new();
    let mut sources = BTreeMap::new();
    for root in capture.roots() {
        hashes.extend(root.blob_roots().iter().copied());
        for record in root.sources().records() {
            sources.insert(record.id(), root);
            hashes.extend(record.blob_roots());
        }
    }
    if hashes.len() as u64 + 3 > options.limits.entries {
        return Err(invalid("native entry count"));
    }
    let blobs = hashes
        .into_iter()
        .map(|h| descriptor(capture, h, cancel))
        .collect::<Result<Vec<_>, _>>()?;
    validate_roles(capture, &blobs, &options.limits)?;
    let (png, unavailable) = match preview(capture, cancel) {
        Ok(png) => (Some(png), None),
        Err(error) => match unavailable_reason(&error) {
            Some(reason) => (None, Some(reason)),
            None => return Err(error),
        },
    };
    let manifest = ManifestRef {
        schema: Schema { major: 1, minor: 0 },
        required_features: FEATURES,
        save_id,
        project: capture,
        sources: SourceRefs(sources),
        blobs: &blobs,
        preview: if png.is_some() {
            "merged-srgb8-v1"
        } else {
            "unavailable-v1"
        },
        preview_unavailable: unavailable.as_ref(),
        optional: &options.optional_fields,
    };
    for key in options.optional_fields.keys() {
        if [
            "schema",
            "required_features",
            "save_id",
            "project",
            "sources",
            "blobs",
            "preview",
            "preview_unavailable",
        ]
        .contains(&key.as_str())
        {
            return Err(invalid("optional field conflicts with schema"));
        }
    }
    let manifest = canonical_bytes_in(&manifest, &resources)?;
    if manifest.len() as u64 > options.limits.manifest {
        return Err(invalid("native manifest limit"));
    }
    let total = blobs.iter().try_fold(
        MIMETYPE.len() as u64 + manifest.len() as u64 + png.as_ref().map_or(0, |p| p.len() as u64),
        |n, b| n.checked_add(b.length).ok_or(CoreError::SizeOverflow),
    )?;
    if total > options.limits.aggregate {
        return Err(invalid("native aggregate size"));
    }
    let estimate = total
        .checked_add(blobs.len() as u64 * 512)
        .and_then(|n| n.checked_add(65536))
        .ok_or(CoreError::SizeOverflow)?;
    preflight_archive_space(file, estimate, options)?;
    // Stored entries deliberately avoid ratio bombs on very compressible
    // originals/metadata. The reader accepts stored and deflated v1 containers.
    let opts = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Stored)
        .unix_permissions(0o600)
        .large_file(true);
    let mut writer = ZipWriter::new(file);
    writer
        .start_file(
            "mimetype",
            SimpleFileOptions::default()
                .compression_method(CompressionMethod::Stored)
                .unix_permissions(0o600),
        )
        .map_err(zip_error)?;
    writer.write_all(MIMETYPE)?;
    writer
        .start_file("manifest.json", opts)
        .map_err(zip_error)?;
    writer.write_all(&manifest)?;
    let mut block = [0; 65536];
    for b in &blobs {
        cancel.check()?;
        options.limits.entry_size(b.length, b.length)?;
        writer
            .start_file(blob_name(b.hash), opts)
            .map_err(zip_error)?;
        let mut input = capture.blobs().open(b.hash)?;
        let mut hash = hasher(b.kind);
        let mut length = 0u64;
        loop {
            cancel.check()?;
            let n = input.read(&mut block)?;
            if n == 0 {
                break;
            }
            length = length
                .checked_add(n as u64)
                .ok_or(CoreError::SizeOverflow)?;
            if length > b.length {
                return Err(invalid("captured blob grew"));
            }
            hash.update(&block[..n]);
            writer.write_all(&block[..n])?;
        }
        if length != b.length || ContentHash(hash.finalize().into()) != b.hash {
            return Err(invalid("captured blob changed"));
        }
    }
    if let Some(png) = png {
        writer
            .start_file("preview/merged.png", opts)
            .map_err(zip_error)?;
        writer.write_all(&png)?;
    }
    writer.finish().map_err(zip_error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_omission_never_masks_backend_or_unexpected_core_errors() {
        for error in [
            RenderError::BackendUnavailable,
            RenderError::DeviceLost,
            RenderError::UnsupportedKernel(KernelKind::Convolve),
            RenderError::OutOfMemory,
        ] {
            let mapped = preview_render_error(error.clone());
            assert_eq!(mapped, FormatError::Render(error));
            assert_eq!(unavailable_reason(&mapped), None);
        }
        for error in [
            CoreError::Cancelled,
            CoreError::NumericFailure,
            CoreError::ResourceLimit(LimitKind::Scratch),
            CoreError::SizeOverflow,
            CoreError::StorageFailure(StorageError::Io),
            CoreError::StorageFailure(StorageError::Corrupt),
            CoreError::UnsupportedConfiguration("full-frame backend failure"),
            CoreError::UnsupportedConfiguration("unexpected future failure"),
            CoreError::InvalidGraph("unexpected"),
        ] {
            let mapped = preview_render_error(RenderError::Core(error.clone()));
            assert_eq!(mapped, FormatError::Core(error));
            assert_eq!(unavailable_reason(&mapped), None);
        }
        assert_eq!(
            unavailable_reason(&FormatError::Io("write failed".into())),
            None
        );
        assert!(
            unavailable_reason(&FormatError::Core(CoreError::UnsupportedAlgorithm {
                tag: "Brightness",
                version: 1,
            }))
            .is_some()
        );
        for configuration in [
            "layer transform/mask/clip/blend kernel",
            "group/adjustment kernel",
            "layer extent transform",
        ] {
            assert!(
                unavailable_reason(&FormatError::Core(CoreError::UnsupportedConfiguration(
                    configuration
                )))
                .is_none()
            );
        }
    }
}
