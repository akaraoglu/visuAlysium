use crate::*;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io::{Cursor, Read},
    sync::{Arc, OnceLock},
};

/// Packed native decode / full-frame assembly boundary, never an internal tile.
#[derive(Debug, Clone)]
pub struct LinearFrame {
    width: u32,
    height: u32,
    pixels: Arc<Vec<f32>>,
    _reservation: Arc<OnceLock<limits::Reservation>>,
}
impl LinearFrame {
    pub fn new(
        width: u32,
        height: u32,
        pixels: Vec<f32>,
        limits: &ResourceLimits,
    ) -> Result<Self, CoreError> {
        let bytes = limits.image_bytes(width, height, 4, 4)?;
        if pixels.len() != bytes / 4
            || pixels
                .chunks_exact(4)
                .any(|p| p.iter().any(|v| !v.is_finite()) || !(0. ..=1.).contains(&p[3]))
        {
            return Err(CoreError::InvalidParameter("linear frame samples"));
        }
        Ok(Self {
            width,
            height,
            pixels: Arc::new(pixels),
            _reservation: Arc::new(OnceLock::new()),
        })
    }
    pub(crate) fn reserved(self, r: limits::Reservation) -> Result<Self, CoreError> {
        if r.bytes() < self.pixels.capacity() * 4 {
            return Err(CoreError::InvalidParameter("frame reservation capacity"));
        }
        self._reservation
            .set(r)
            .map_err(|_| CoreError::InvalidParameter("allocation already owned"))?;
        Ok(self)
    }
    pub fn with_reservation(self, r: limits::Reservation) -> Result<Self, CoreError> {
        self.reserved(r)
    }
    pub fn width(&self) -> u32 {
        self.width
    }
    pub fn height(&self) -> u32 {
        self.height
    }
    pub fn pixels(&self) -> &[f32] {
        &self.pixels
    }
}
pub const TILE_SIDE: u32 = 256;
/// Full 256x256 allocation, valid rectangle anchored at (0,0), zero padding.
#[derive(Debug, Clone)]
pub struct LinearTile {
    width: u16,
    height: u16,
    channels: u8,
    samples: Arc<Vec<f32>>,
    _reservation: Arc<OnceLock<limits::Reservation>>,
}
pub type MaskTile = LinearTile;
impl LinearTile {
    pub(crate) fn admit_in(&self, pool: &limits::ResourcePool) -> Result<(), CoreError> {
        if self._reservation.get().is_none() {
            let charge = pool.reserve(self.samples.capacity() * 4)?;
            // A concurrent admission may have won; its ownership is checked below.
            let _ = self._reservation.set(charge);
        }
        if !self._reservation.get().is_some_and(|r| r.belongs_to(pool)) {
            return Err(CoreError::InvalidParameter("tile belongs to another pool"));
        }
        Ok(())
    }
    pub fn new(
        width: u32,
        height: u32,
        pixels: Vec<f32>,
        limits: &ResourceLimits,
    ) -> Result<Self, CoreError> {
        Self::with_channels(width, height, 4, &pixels, limits)
    }
    pub fn with_channels(
        width: u32,
        height: u32,
        channels: u8,
        valid: &[f32],
        limits: &ResourceLimits,
    ) -> Result<Self, CoreError> {
        if width == 0
            || height == 0
            || width > 256
            || height > 256
            || ![1, 4].contains(&channels)
            || valid.len() != width as usize * height as usize * channels as usize
        {
            return Err(CoreError::InvalidParameter("tile extent/length"));
        }
        limits.check_buffer(256 * 256 * channels as usize * 4)?;
        if valid.chunks_exact(channels as usize).any(|p| {
            p.iter().any(|v| !v.is_finite()) || !(0. ..=1.).contains(&p[channels as usize - 1])
        }) {
            return Err(CoreError::InvalidParameter("tile domain"));
        }
        let mut samples = vec![0.; 256 * 256 * channels as usize];
        for y in 0..height as usize {
            let n = width as usize * channels as usize;
            samples[y * 256 * channels as usize..y * 256 * channels as usize + n]
                .copy_from_slice(&valid[y * n..(y + 1) * n]);
        }
        Ok(Self {
            width: width as u16,
            height: height as u16,
            channels,
            samples: Arc::new(samples),
            _reservation: Arc::new(OnceLock::new()),
        })
    }
    pub(crate) fn from_rows(
        width: u32,
        height: u32,
        mut sample: impl FnMut(u32, u32) -> Result<[f32; 4], CoreError>,
        reservation: limits::Reservation,
    ) -> Result<Self, CoreError> {
        if width == 0 || height == 0 || width > 256 || height > 256 {
            return Err(CoreError::InvalidParameter("tile extent"));
        }
        if reservation.bytes() < 256 * 256 * 4 * 4 {
            return Err(CoreError::InvalidParameter("tile reservation capacity"));
        }
        let mut samples = vec![0.; 256 * 256 * 4];
        for y in 0..height {
            for x in 0..width {
                let p = sample(x, y)?;
                if p.iter().any(|v| !v.is_finite()) || !(0. ..=1.).contains(&p[3]) {
                    return Err(CoreError::NumericFailure);
                }
                let at = ((y * 256 + x) * 4) as usize;
                samples[at..at + 4].copy_from_slice(&p);
            }
        }
        Ok(Self {
            width: width as u16,
            height: height as u16,
            channels: 4,
            samples: Arc::new(samples),
            _reservation: Arc::new(OnceLock::from(reservation)),
        })
    }
    pub(crate) fn mask_rows(
        width: u32,
        height: u32,
        mut sample: impl FnMut(u32, u32) -> Result<f32, CoreError>,
        reservation: limits::Reservation,
    ) -> Result<Self, CoreError> {
        if width == 0
            || height == 0
            || width > 256
            || height > 256
            || reservation.bytes() < 256 * 256 * 4
        {
            return Err(CoreError::InvalidParameter("mask output"));
        }
        let mut samples = vec![0.; 256 * 256];
        for y in 0..height {
            for x in 0..width {
                let v = sample(x, y)?;
                if !v.is_finite() || !(0. ..=1.).contains(&v) {
                    return Err(CoreError::NumericFailure);
                }
                samples[(y * 256 + x) as usize] = v;
            }
        }
        Ok(Self {
            width: width as u16,
            height: height as u16,
            channels: 1,
            samples: Arc::new(samples),
            _reservation: Arc::new(OnceLock::from(reservation)),
        })
    }
    pub fn width(&self) -> u32 {
        self.width.into()
    }
    pub fn height(&self) -> u32 {
        self.height.into()
    }
    pub fn channels(&self) -> u8 {
        self.channels
    }
    pub fn padded_samples(&self) -> &[f32] {
        &self.samples
    }
    pub fn sample(&self, x: u32, y: u32) -> &[f32] {
        let at = (y as usize * 256 + x as usize) * self.channels as usize;
        &self.samples[at..at + self.channels as usize]
    }
    pub fn encode(&self) -> Vec<u8> {
        let w = self.width as usize;
        let h = self.height as usize;
        let c = self.channels as usize;
        let row_samples = w * c;
        let row_bytes = row_samples * 4;
        let mut bytes = vec![0u8; 16 + row_bytes * h];
        bytes[0..8].copy_from_slice(b"VLYSTILE");
        bytes[8..10].copy_from_slice(&1u16.to_le_bytes());
        bytes[10..12].copy_from_slice(&self.width.to_le_bytes());
        bytes[12..14].copy_from_slice(&self.height.to_le_bytes());
        bytes[14] = self.channels;
        bytes[15] = 1;
        let mut offset = 16;
        for y in 0..h {
            let start = y * 256 * c;
            let row = &self.samples[start..start + row_samples];
            for (dst, &sample) in bytes[offset..offset + row_bytes]
                .chunks_exact_mut(4)
                .zip(row)
            {
                dst.copy_from_slice(&sample.to_le_bytes());
            }
            offset += row_bytes;
        }
        bytes
    }
    pub fn decode(bytes: &[u8], limits: &ResourceLimits) -> Result<Self, CoreError> {
        let bad = || CoreError::StorageFailure(StorageError::Corrupt);
        if bytes.len() < 16
            || &bytes[..8] != b"VLYSTILE"
            || bytes[8..10] != 1u16.to_le_bytes()
            || bytes[15] != 1
            || ![1, 4].contains(&bytes[14])
        {
            return Err(bad());
        }
        let w = u16::from_le_bytes([bytes[10], bytes[11]]) as usize;
        let h = u16::from_le_bytes([bytes[12], bytes[13]]) as usize;
        let c = bytes[14] as usize;
        if !(1..=256).contains(&w) || !(1..=256).contains(&h) || bytes.len() != 16 + w * h * c * 4 {
            return Err(bad());
        }
        let sample_count = w * h * c;
        let mut values = Vec::with_capacity(sample_count);
        for (i, b) in bytes[16..].chunks_exact(4).enumerate() {
            let v = f32::from_le_bytes(b.try_into().expect("sample"));
            if !v.is_finite() || (i % c == c - 1 && !(0. ..=1.).contains(&v)) {
                return Err(bad());
            }
            values.push(v);
        }
        Self::with_channels(w as u32, h as u32, bytes[14], &values, limits)
    }
    pub fn hash(&self) -> ContentHash {
        ContentHash::bytes(&self.encode())
    }
    pub(crate) fn reserved(self, r: limits::Reservation) -> Result<Self, CoreError> {
        if r.bytes() < self.samples.capacity() * 4 {
            return Err(CoreError::InvalidParameter("tile reservation capacity"));
        }
        self._reservation
            .set(r)
            .map_err(|_| CoreError::InvalidParameter("allocation already owned"))?;
        Ok(self)
    }
}
pub(crate) fn validate_tile_bytes(bytes: &[u8]) -> Result<(), CoreError> {
    let bad = || CoreError::StorageFailure(StorageError::Corrupt);
    if bytes.len() < 16
        || &bytes[..8] != b"VLYSTILE"
        || bytes[8..10] != 1u16.to_le_bytes()
        || bytes[15] != 1
        || ![1, 4].contains(&bytes[14])
    {
        return Err(bad());
    }
    let w = u16::from_le_bytes([bytes[10], bytes[11]]) as usize;
    let h = u16::from_le_bytes([bytes[12], bytes[13]]) as usize;
    let c = bytes[14] as usize;
    if !(1..=256).contains(&w) || !(1..=256).contains(&h) || bytes.len() != 16 + w * h * c * 4 {
        return Err(bad());
    }
    for (i, b) in bytes[16..].chunks_exact(4).enumerate() {
        let v = f32::from_le_bytes(b.try_into().expect("sample"));
        if !v.is_finite() || (i % c == c - 1 && !(0. ..=1.).contains(&v)) {
            return Err(bad());
        }
    }
    Ok(())
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TileEntry {
    pub coord: TileCoord,
    pub hash: ContentHash,
    pub width: u16,
    pub height: u16,
    pub channels: u8,
    pub byte_length: u32,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecodeSettings {
    pub format: String,
    pub version: u16,
    /// Versioned formats-owned data; core never interprets codec options.
    pub parameters: Vec<u8>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceProvenance {
    pub engine: String,
    pub engine_version: String,
    pub decode: Option<DecodeSettings>,
    pub input_profile: Option<ContentHash>,
    /// Orientation of normalized stored pixels, after the declared decoder policy.
    pub orientation: u8,
    pub warnings: Vec<String>,
}
impl SourceProvenance {
    fn validate(&self) -> Result<(), CoreError> {
        if self.engine.is_empty()
            || self.engine.len() > 256
            || self.engine_version.is_empty()
            || self.engine_version.len() > 256
            || self.orientation != 1
            || self.warnings.len() > 64
            || self.warnings.iter().any(|w| w.len() > 4096)
            || self.decode.as_ref().is_some_and(|d| {
                d.format.is_empty()
                    || d.format.len() > 64
                    || d.version == 0
                    || d.parameters.len() > 65536
            })
        {
            return Err(CoreError::InvalidParameter("source provenance"));
        }
        Ok(())
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceRecord {
    id: SourceId,
    original: Option<ContentHash>,
    width: u32,
    height: u32,
    channels: u8,
    tiles: Vec<TileEntry>,
    provenance: String,
    identity: SourceProvenance,
}
impl SourceRecord {
    pub fn new(
        original: Option<ContentHash>,
        width: u32,
        height: u32,
        channels: u8,
        tiles: Vec<TileEntry>,
        provenance: String,
    ) -> Result<Self, CoreError> {
        Self::new_in(
            original,
            width,
            height,
            channels,
            tiles,
            provenance,
            &limits::Resources::default(),
            &CancelToken::default(),
        )
    }
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new_in(
        original: Option<ContentHash>,
        width: u32,
        height: u32,
        channels: u8,
        tiles: Vec<TileEntry>,
        provenance: String,
        resources: &limits::Resources,
        cancel: &CancelToken,
    ) -> Result<Self, CoreError> {
        CanvasSpec::new(width, height)?;
        if ![1, 4].contains(&channels)
            || provenance.len() > 65536
            || tiles.len() != width.div_ceil(256) as usize * height.div_ceil(256) as usize
        {
            return Err(CoreError::InvalidParameter("source index"));
        }
        let mut seen = std::collections::BTreeSet::new();
        for t in &tiles {
            cancel.check()?;
            let (w, h) = tile_extent(width, height, t.coord)?;
            if t.coord.mip != 0
                || t.channels != channels
                || t.width as u32 != w
                || t.height as u32 != h
                || t.byte_length != 16 + w * h * channels as u32 * 4
                || !seen.insert(t.coord)
            {
                return Err(CoreError::InvalidParameter("source tile index"));
            }
        }
        let mut tiles = tiles;
        tiles.sort_by_key(|t| t.coord);
        let mut record = Self {
            id: SourceId(ContentHash([0; 32])),
            original,
            width,
            height,
            channels,
            tiles,
            provenance,
            identity: SourceProvenance {
                engine: "core".into(),
                engine_version: "1".into(),
                decode: None,
                input_profile: None,
                orientation: 1,
                warnings: vec![],
            },
        };
        record.rehash(resources, cancel)?;
        Ok(record)
    }
    fn rehash(
        &mut self,
        resources: &limits::Resources,
        cancel: &CancelToken,
    ) -> Result<(), CoreError> {
        use serde::ser::{Error, SerializeSeq};
        use sha2::Digest;
        self.identity.validate()?;
        cancel.check()?;
        // This schema contains only integers, strings and hashes. Emit its
        // lexically ordered canonical fields directly, with no JSON value tree.
        // This preserves source-v1 bytes while bounding scratch independently
        // of the immutable tile index length.
        let _scratch = resources.scratch.reserve(4096)?;
        #[derive(Serialize)]
        struct Coord {
            mip: u8,
            x: u32,
            y: u32,
        }
        #[derive(Serialize)]
        struct Entry<'a> {
            byte_length: u32,
            channels: u8,
            coord: Coord,
            hash: &'a ContentHash,
            height: u16,
            width: u16,
        }
        struct Tiles<'a>(&'a [TileEntry], &'a CancelToken);
        impl Serialize for Tiles<'_> {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                let mut seq = serializer.serialize_seq(Some(self.0.len()))?;
                for t in self.0 {
                    self.1.check().map_err(S::Error::custom)?;
                    seq.serialize_element(&Entry {
                        byte_length: t.byte_length,
                        channels: t.channels,
                        coord: Coord {
                            mip: t.coord.mip,
                            x: t.coord.x,
                            y: t.coord.y,
                        },
                        hash: &t.hash,
                        height: t.height,
                        width: t.width,
                    })?;
                }
                seq.end()
            }
        }
        #[derive(Serialize)]
        struct Decode<'a> {
            format: &'a str,
            parameters: &'a [u8],
            version: u16,
        }
        #[derive(Serialize)]
        struct Provenance<'a> {
            decode: Option<Decode<'a>>,
            engine: &'a str,
            engine_version: &'a str,
            input_profile: Option<ContentHash>,
            orientation: u8,
            warnings: &'a [String],
        }
        let identity = &self.identity;
        let identity = Provenance {
            decode: identity.decode.as_ref().map(|d| Decode {
                format: &d.format,
                parameters: &d.parameters,
                version: d.version,
            }),
            engine: &identity.engine,
            engine_version: &identity.engine_version,
            input_profile: identity.input_profile,
            orientation: identity.orientation,
            warnings: &identity.warnings,
        };
        struct Writer(sha2::Sha256);
        impl std::io::Write for Writer {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.update(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut writer = Writer(sha2::Sha256::new());
        writer.0.update((b"source-v1".len() as u64).to_le_bytes());
        writer.0.update(b"source-v1");
        serde_json::to_writer(
            &mut writer,
            &(
                self.original,
                self.width,
                self.height,
                self.channels,
                Tiles(&self.tiles, cancel),
                &self.provenance,
                identity,
            ),
        )
        .map_err(|_| {
            cancel
                .check()
                .err()
                .unwrap_or(CoreError::InvalidParameter("source identity"))
        })?;
        self.id = SourceId(ContentHash(writer.0.finalize().into()));
        Ok(())
    }
    pub fn with_provenance(self, provenance: SourceProvenance) -> Result<Self, CoreError> {
        self.with_provenance_in(
            provenance,
            &limits::Resources::default(),
            &CancelToken::default(),
        )
    }
    fn with_provenance_in(
        mut self,
        provenance: SourceProvenance,
        resources: &limits::Resources,
        cancel: &CancelToken,
    ) -> Result<Self, CoreError> {
        self.identity = provenance;
        self.rehash(resources, cancel)?;
        Ok(self)
    }
    pub fn typed_provenance(&self) -> &SourceProvenance {
        &self.identity
    }
    pub fn id(&self) -> SourceId {
        self.id
    }
    pub fn original(&self) -> Option<ContentHash> {
        self.original
    }
    pub fn width(&self) -> u32 {
        self.width
    }
    pub fn height(&self) -> u32 {
        self.height
    }
    pub fn channels(&self) -> u8 {
        self.channels
    }
    pub fn provenance(&self) -> &str {
        &self.provenance
    }
    pub fn tiles(&self) -> &[TileEntry] {
        &self.tiles
    }
    pub fn roots(&self) -> Vec<ContentHash> {
        self.blob_roots().collect()
    }
    pub fn blob_roots(&self) -> impl Iterator<Item = ContentHash> + '_ {
        self.original
            .into_iter()
            .chain(self.identity.input_profile)
            .chain(self.tiles.iter().map(|t| t.hash))
    }
}
pub fn tile_extent(width: u32, height: u32, coord: TileCoord) -> Result<(u32, u32), CoreError> {
    if coord.mip > 17 {
        return Err(CoreError::InvalidParameter("mip"));
    }
    let d = 1u32 << coord.mip;
    let w = width.div_ceil(d);
    let h = height.div_ceil(d);
    let x = coord.x.checked_mul(256).ok_or(CoreError::SizeOverflow)?;
    let y = coord.y.checked_mul(256).ok_or(CoreError::SizeOverflow)?;
    if x >= w || y >= h {
        return Err(CoreError::InvalidParameter("tile coordinate"));
    }
    Ok(((w - x).min(256), (h - y).min(256)))
}
pub trait TileProvider: Send + Sync {
    fn tile(
        &self,
        source: SourceId,
        coord: TileCoord,
        cancel: &CancelToken,
    ) -> Result<Arc<LinearTile>, CoreError>;
}
pub struct SourceStore {
    records: BTreeMap<SourceId, SourceRecord>,
    blobs: Arc<dyn BlobStore>,
    _lease: BlobLease,
    _reservation: limits::Reservation,
}
impl SourceStore {
    pub fn new(records: Vec<SourceRecord>, blobs: Arc<dyn BlobStore>) -> Result<Self, CoreError> {
        Self::new_cancel(records, blobs, &CancelToken::default())
    }
    pub(crate) fn new_cancel(
        records: Vec<SourceRecord>,
        blobs: Arc<dyn BlobStore>,
        cancel: &CancelToken,
    ) -> Result<Self, CoreError> {
        cancel.check()?;
        let index_bytes = source_index_bytes(records.iter())?;
        let reservation = blobs.resources().cpu.reserve(index_bytes)?;
        let _validation = blobs
            .resources()
            .scratch
            .reserve(index_bytes.checked_mul(3).ok_or(CoreError::SizeOverflow)?)?;
        for r in &records {
            cancel.check()?;
            let validated = SourceRecord::new_in(
                r.original,
                r.width,
                r.height,
                r.channels,
                r.tiles.clone(),
                r.provenance.clone(),
                &blobs.resources(),
                cancel,
            )?
            .with_provenance_in(r.identity.clone(), &blobs.resources(), cancel)?;
            if validated.id != r.id {
                return Err(CoreError::InvalidParameter("source identity"));
            }
        }
        let roots: Vec<_> = records.iter().flat_map(SourceRecord::roots).collect();
        let lease = blobs.pin(&roots)?;
        let mut verified = std::collections::BTreeSet::new();
        // Bind declarations to authoritative bytes before exposing a validated registry.
        for record in &records {
            cancel.check()?;
            if let Some(profile) = record.identity.input_profile {
                use std::io::{Seek, SeekFrom};
                let mut reader = blobs.open(profile)?;
                let length = usize::try_from(
                    reader
                        .seek(SeekFrom::End(0))
                        .map_err(|_| CoreError::StorageFailure(StorageError::Io))?,
                )
                .map_err(|_| CoreError::SizeOverflow)?;
                if !(128..=16 * 1024 * 1024).contains(&length) {
                    return Err(CoreError::InvalidParameter("ICC profile length"));
                }
                reader
                    .seek(SeekFrom::Start(0))
                    .map_err(|_| CoreError::StorageFailure(StorageError::Io))?;
                let _scratch = blobs.resources().scratch.reserve(length + 1)?;
                let mut bytes = Vec::with_capacity(length + 1);
                reader
                    .take(length as u64 + 1)
                    .read_to_end(&mut bytes)
                    .map_err(|_| CoreError::StorageFailure(StorageError::Io))?;
                validate_icc_profile(&bytes)?;
            }
            for entry in &record.tiles {
                cancel.check()?;
                let identity = (
                    entry.hash,
                    entry.width,
                    entry.height,
                    entry.channels,
                    entry.byte_length,
                );
                if !verified.insert(identity) {
                    continue;
                }
                let _scratch = blobs
                    .resources()
                    .scratch
                    .reserve(entry.byte_length as usize + 1)?;
                let mut bytes = Vec::with_capacity(entry.byte_length as usize + 1);
                blobs
                    .open(entry.hash)?
                    .take(u64::from(entry.byte_length) + 1)
                    .read_to_end(&mut bytes)
                    .map_err(|_| CoreError::StorageFailure(StorageError::Io))?;
                validate_tile_bytes(&bytes)?;
                if bytes.len() != entry.byte_length as usize
                    || ContentHash::bytes(&bytes) != entry.hash
                    || u16::from_le_bytes([bytes[10], bytes[11]]) != entry.width
                    || u16::from_le_bytes([bytes[12], bytes[13]]) != entry.height
                    || bytes[14] != entry.channels
                {
                    return Err(CoreError::StorageFailure(StorageError::Corrupt));
                }
            }
        }
        let count = records.len();
        let records: BTreeMap<_, _> = records.into_iter().map(|r| (r.id, r)).collect();
        if records.len() != count {
            return Err(CoreError::InvalidParameter("duplicate source"));
        }
        Ok(Self {
            records,
            blobs,
            _lease: lease,
            _reservation: reservation,
        })
    }
    pub fn record(&self, id: SourceId) -> Result<&SourceRecord, CoreError> {
        self.records.get(&id).ok_or(CoreError::MissingSource(id))
    }
    pub fn records(&self) -> impl ExactSizeIterator<Item = &SourceRecord> {
        self.records.values()
    }
    /// Verify authoritative bytes again at project reconstruction. Pins protect
    /// collection, but cannot prevent an external disk loss after admission.
    pub(crate) fn verify_blobs(&self) -> Result<(), CoreError> {
        use sha2::{Digest, Sha256};
        let count = self.records.values().try_fold(0usize, |n, r| {
            n.checked_add(r.tiles.len())
                .and_then(|n| n.checked_add(2))
                .ok_or(CoreError::SizeOverflow)
        })?;
        let _scratch = self
            .blobs
            .resources()
            .scratch
            .reserve(count.checked_mul(128).ok_or(CoreError::SizeOverflow)?)?;
        let mut verified = std::collections::BTreeSet::new();
        for record in self.records.values() {
            for (hash, original) in record
                .original
                .into_iter()
                .chain(record.identity.input_profile)
                .map(|h| (h, true))
                .chain(record.tiles.iter().map(|t| (t.hash, false)))
            {
                if !verified.insert((hash, original)) {
                    continue;
                }
                let mut hash_state = Sha256::new();
                if original {
                    hash_state.update((b"original-v1".len() as u64).to_le_bytes());
                    hash_state.update(b"original-v1");
                }
                let mut reader = self.blobs.open(hash)?;
                let mut block = [0; 8192];
                loop {
                    let n = reader
                        .read(&mut block)
                        .map_err(|_| CoreError::StorageFailure(StorageError::Io))?;
                    if n == 0 {
                        break;
                    }
                    hash_state.update(&block[..n]);
                }
                if ContentHash(hash_state.finalize().into()) != hash {
                    return Err(CoreError::StorageFailure(StorageError::Corrupt));
                }
            }
        }
        Ok(())
    }
    pub fn with_source(&self, record: SourceRecord) -> Result<Self, CoreError> {
        self.with_source_cancel(record, &CancelToken::default())
    }
    pub(crate) fn with_source_cancel(
        &self,
        record: SourceRecord,
        cancel: &CancelToken,
    ) -> Result<Self, CoreError> {
        cancel.check()?;
        let _scratch = self.blobs.resources().scratch.reserve(
            source_index_bytes(self.records.values())?
                .checked_add(source_index_bytes(std::iter::once(&record))?)
                .ok_or(CoreError::SizeOverflow)?,
        )?;
        let mut records = BTreeMap::new();
        for (id, existing) in &self.records {
            cancel.check()?;
            records.insert(*id, existing.clone());
        }
        records.insert(record.id, record);
        Self::new_cancel(records.into_values().collect(), self.blobs.clone(), cancel)
    }
    pub fn blobs(&self) -> &Arc<dyn BlobStore> {
        &self.blobs
    }
    pub(crate) fn retain_sources(
        &self,
        ids: &std::collections::BTreeSet<SourceId>,
    ) -> Result<Self, CoreError> {
        self.retain_sources_cancel(ids, &CancelToken::default())
    }
    pub(crate) fn retain_sources_cancel(
        &self,
        ids: &std::collections::BTreeSet<SourceId>,
        cancel: &CancelToken,
    ) -> Result<Self, CoreError> {
        let bytes = ids.iter().try_fold(0usize, |total, id| {
            cancel.check()?;
            total
                .checked_add(source_index_bytes(std::iter::once(self.record(*id)?))?)
                .ok_or(CoreError::SizeOverflow)
        })?;
        let reservation = self.blobs.resources().cpu.reserve(bytes)?;
        let mut records = BTreeMap::new();
        let root_count = ids.iter().try_fold(0usize, |total, id| {
            let r = self.record(*id)?;
            total
                .checked_add(r.tiles.len())
                .and_then(|n| n.checked_add(2))
                .ok_or(CoreError::SizeOverflow)
        })?;
        let _scratch = self.blobs.resources().scratch.reserve(
            root_count
                .checked_mul(std::mem::size_of::<ContentHash>())
                .ok_or(CoreError::SizeOverflow)?,
        )?;
        let mut roots = Vec::with_capacity(root_count);
        for id in ids {
            cancel.check()?;
            let r = self.record(*id)?;
            roots.extend(r.original);
            roots.extend(r.identity.input_profile);
            roots.extend(r.tiles.iter().map(|t| t.hash));
            records.insert(*id, r.clone());
        }
        let lease = self.blobs.pin(&roots)?;
        cancel.check()?;
        Ok(Self {
            records,
            blobs: self.blobs.clone(),
            _lease: lease,
            _reservation: reservation,
        })
    }
    pub fn validate_tile(
        &self,
        source: SourceId,
        coord: TileCoord,
        hash: ContentHash,
    ) -> Result<(), CoreError> {
        let r = self.record(source)?;
        let (w, h) = tile_extent(r.width, r.height, coord)?;
        if coord.mip != 0 {
            return Err(CoreError::InvalidParameter("authoritative mip"));
        }
        let tile = self.load(hash)?;
        if (tile.width(), tile.height(), tile.channels()) != (w, h, r.channels) {
            return Err(CoreError::InvalidParameter("tile extent/domain"));
        }
        Ok(())
    }
    pub fn load(&self, hash: ContentHash) -> Result<Arc<LinearTile>, CoreError> {
        let resources = self.blobs.resources();
        let output = resources.cpu.reserve(1_048_576)?;
        let _scratch = resources.scratch.reserve(2 * 1_048_592)?;
        let mut bytes = Vec::new();
        self.blobs
            .open(hash)?
            .take(1_048_593)
            .read_to_end(&mut bytes)
            .map_err(|_| CoreError::StorageFailure(StorageError::Io))?;
        if ContentHash::bytes(&bytes) != hash {
            return Err(CoreError::StorageFailure(StorageError::Corrupt));
        }
        Ok(Arc::new(
            LinearTile::decode(&bytes, &ResourceLimits::default())?.reserved(output)?,
        ))
    }
    pub fn assemble(
        &self,
        id: SourceId,
        limits: &ResourceLimits,
        cancel: &CancelToken,
    ) -> Result<LinearFrame, CoreError> {
        let r = self.record(id)?;
        if r.channels != 4 {
            return Err(CoreError::InvalidParameter("frame domain"));
        }
        let n = limits.image_bytes(r.width, r.height, 4, 4)? / 4;
        let output = self.blobs.resources().cpu.reserve(n * 4)?;
        let mut pixels = vec![0.; n];
        for entry in &r.tiles {
            let tile = self.tile(id, entry.coord, cancel)?;
            for y in 0..tile.height() {
                for x in 0..tile.width() {
                    let at = (((entry.coord.y * 256 + y) * r.width + entry.coord.x * 256 + x) * 4)
                        as usize;
                    pixels[at..at + 4].copy_from_slice(tile.sample(x, y));
                }
            }
        }
        LinearFrame::new(r.width, r.height, pixels, limits)?.reserved(output)
    }
}
fn source_index_bytes<'a>(
    mut records: impl Iterator<Item = &'a SourceRecord>,
) -> Result<usize, CoreError> {
    records.try_fold(0usize, |total, record| {
        record
            .tiles
            .len()
            .checked_mul(std::mem::size_of::<TileEntry>())
            .and_then(|n| {
                n.checked_add(
                    record.provenance.len()
                        + std::mem::size_of::<SourceRecord>()
                        + 128
                        + record.identity.engine.len()
                        + record.identity.engine_version.len()
                        + record
                            .identity
                            .warnings
                            .iter()
                            .map(|w| w.len() + 32)
                            .sum::<usize>()
                        + record
                            .identity
                            .decode
                            .as_ref()
                            .map_or(0, |d| d.format.len() + d.parameters.len()),
                )
            })
            .and_then(|n| n.checked_add(total))
            .ok_or(CoreError::SizeOverflow)
    })
}
impl TileProvider for SourceStore {
    fn tile(
        &self,
        source: SourceId,
        coord: TileCoord,
        cancel: &CancelToken,
    ) -> Result<Arc<LinearTile>, CoreError> {
        cancel.check()?;
        let r = self.record(source)?;
        tile_extent(r.width, r.height, coord)?;
        if coord.mip != 0 {
            let resources = self.blobs.resources();
            let output = resources.cpu.reserve(256 * 256 * r.channels as usize * 4)?;
            let _scratch = resources
                .scratch
                .reserve(2 * 256 * 256 * r.channels as usize * 4)?;
            let (w, h) = tile_extent(r.width, r.height, coord)?;
            let channels = r.channels as usize;
            let mut children = BTreeMap::new();
            for dy in 0..2 {
                for dx in 0..2 {
                    let child = TileCoord {
                        x: coord.x * 2 + dx,
                        y: coord.y * 2 + dy,
                        mip: coord.mip - 1,
                    };
                    if tile_extent(r.width, r.height, child).is_ok() {
                        children.insert((child.x, child.y), self.tile(source, child, cancel)?);
                    }
                }
            }
            let mut values = vec![0.; w as usize * h as usize * channels];
            let scale = 1u64 << (coord.mip - 1);
            for y in 0..h {
                cancel.check()?;
                for x in 0..w {
                    let mut sum = [0.; 4];
                    let mut area = 0.;
                    for dy in 0..2 {
                        for dx in 0..2 {
                            let px = (coord.x * 256 + x) * 2 + dx;
                            let py = (coord.y * 256 + y) * 2 + dy;
                            if let Some(t) = children.get(&(px / 256, py / 256)) {
                                if px % 256 >= t.width() || py % 256 >= t.height() {
                                    continue;
                                }
                                let p = t.sample(px % 256, py % 256);
                                let weight = ((u64::from(r.width) - u64::from(px) * scale)
                                    .min(scale)
                                    * (u64::from(r.height) - u64::from(py) * scale).min(scale))
                                    as f64;
                                let alpha = p[channels - 1] as f64;
                                for k in 0..channels - 1 {
                                    sum[k] += p[k] as f64 * alpha * weight;
                                }
                                sum[channels - 1] += alpha * weight;
                                area += weight;
                            }
                        }
                    }
                    let at = (y * w + x) as usize * channels;
                    for k in 0..channels - 1 {
                        values[at + k] = if sum[channels - 1] / area > 1e-8 {
                            (sum[k] / sum[channels - 1]) as f32
                        } else {
                            0.
                        };
                    }
                    values[at + channels - 1] = (sum[channels - 1] / area) as f32;
                }
            }
            return Ok(Arc::new(
                LinearTile::with_channels(w, h, r.channels, &values, &ResourceLimits::default())?
                    .reserved(output)?,
            ));
        }
        let t = r
            .tiles
            .iter()
            .find(|t| t.coord == coord)
            .ok_or(CoreError::MissingTile(coord))?;
        self.load(t.hash)
    }
}
/// Stage a packed decoder output tile by tile. No document mutation occurs.
pub fn stage_frame(
    frame: &LinearFrame,
    original: Option<ContentHash>,
    provenance: String,
    blobs: &dyn BlobStore,
    cancel: &CancelToken,
) -> Result<SourceRecord, CoreError> {
    let tiles_x = frame.width.div_ceil(256);
    let tiles_y = frame.height.div_ceil(256);
    let total_tiles = (tiles_x as usize)
        .checked_mul(tiles_y as usize)
        .ok_or(CoreError::SizeOverflow)?;
    let workers = if total_tiles >= 8 {
        std::thread::available_parallelism()
            .map_or(1, usize::from)
            .min(8)
            .min(total_tiles)
    } else {
        1
    };
    let scratch_bytes = workers
        .checked_mul(1_048_592)
        .and_then(|n| n.max(4 * 1_048_592).into())
        .ok_or(CoreError::SizeOverflow)?;
    let _scratch = blobs.resources().scratch.reserve(scratch_bytes)?;
    let stage_one = |idx: usize, bytes: &mut Vec<u8>| -> Result<TileEntry, CoreError> {
        cancel.check()?;
        let x = (idx % tiles_x as usize) as u32;
        let y = (idx / tiles_x as usize) as u32;
        let coord = TileCoord { x, y, mip: 0 };
        let (w, h) = tile_extent(frame.width, frame.height, coord)?;
        let row_samples = w as usize * 4;
        let row_bytes = row_samples * 4;
        let byte_len = 16 + row_bytes * h as usize;
        bytes.resize(byte_len, 0);
        bytes[0..8].copy_from_slice(b"VLYSTILE");
        bytes[8..10].copy_from_slice(&1u16.to_le_bytes());
        bytes[10..12].copy_from_slice(&(w as u16).to_le_bytes());
        bytes[12..14].copy_from_slice(&(h as u16).to_le_bytes());
        bytes[14] = 4;
        bytes[15] = 1;
        let mut offset = 16;
        for row in 0..h {
            let at = (((y * 256 + row) * frame.width + x * 256) * 4) as usize;
            let slice = &frame.pixels[at..at + row_samples];
            for (dst, &sample) in bytes[offset..offset + row_bytes]
                .chunks_exact_mut(4)
                .zip(slice)
            {
                dst.copy_from_slice(&sample.to_le_bytes());
            }
            offset += row_bytes;
        }
        let hash = blobs.put(
            BlobKind::LinearPixels,
            &mut Cursor::new(bytes.as_slice()),
            bytes.len() as u64,
            cancel,
        )?;
        Ok(TileEntry {
            coord,
            hash,
            width: w as u16,
            height: h as u16,
            channels: 4,
            byte_length: bytes.len() as u32,
        })
    };
    let entries = if workers <= 1 {
        let mut bytes = Vec::with_capacity(1_048_592);
        let mut entries = Vec::with_capacity(total_tiles);
        for idx in 0..total_tiles {
            entries.push(stage_one(idx, &mut bytes)?);
        }
        entries
    } else {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let next = AtomicUsize::new(0);
        let mut slots: Vec<Option<TileEntry>> = (0..total_tiles).map(|_| None).collect();
        let results: Vec<Result<Vec<(usize, TileEntry)>, CoreError>> =
            std::thread::scope(|scope| {
                let handles: Vec<_> = (0..workers)
                    .map(|_| {
                        scope.spawn(|| {
                            let mut bytes = Vec::with_capacity(1_048_592);
                            let mut local = Vec::new();
                            loop {
                                let idx = next.fetch_add(1, Ordering::Relaxed);
                                if idx >= total_tiles {
                                    break;
                                }
                                let entry = stage_one(idx, &mut bytes)?;
                                local.push((idx, entry));
                            }
                            Ok(local)
                        })
                    })
                    .collect();
                handles
                    .into_iter()
                    .map(|h| h.join().expect("stage_frame worker panicked"))
                    .collect()
            });
        for chunk in results {
            for (idx, entry) in chunk? {
                slots[idx] = Some(entry);
            }
        }
        slots
            .into_iter()
            .map(|entry| entry.expect("staged tile"))
            .collect()
    };
    SourceRecord::new(original, frame.width, frame.height, 4, entries, provenance)
}
