use crate::*;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io::{Cursor, Read},
    sync::Arc,
};

#[derive(Clone)]
pub struct DocumentSnapshot {
    pub document: DocumentId,
    pub revision: Revision,
    pub state_id: StateId,
    pub state: Arc<DocumentState>,
    pub sources: Arc<SourceStore>,
    pub(crate) _lease: BlobLease,
    seal: Arc<SnapshotSeal>,
}
struct SnapshotSeal {
    document: DocumentId,
    revision: Revision,
    state: StateId,
    sources: Arc<SourceStore>,
}
impl DocumentSnapshot {
    pub(crate) fn validate(&self) -> Result<(), CoreError> {
        self.validate_with_bounds().map(drop)
    }
    pub(crate) fn validate_with_bounds(&self) -> Result<crate::model::PlaneBounds, CoreError> {
        if self.document != self.seal.document
            || self.revision != self.seal.revision
            || self.state_id != self.seal.state
            || self.state.state_id_in(&self.sources.blobs().resources())? != self.seal.state
            || !Arc::ptr_eq(&self.sources, &self.seal.sources)
        {
            return Err(CoreError::StalePreimage);
        }
        self.state.validate_with_bounds(&self.sources)
    }
}
#[derive(Clone)]
struct Root {
    state: Arc<DocumentState>,
    sources: Arc<SourceStore>,
    lease: BlobLease,
    _reservation: Arc<limits::Reservation>,
    archive: Arc<ArchivedRoot>,
}
struct ArchivedRoot {
    blob: ContentHash,
    id: StateId,
    length: usize,
    sources: Arc<SourceStore>,
    lease: BlobLease,
}
impl ArchivedRoot {
    fn load(self: &Arc<Self>) -> Result<Root, CoreError> {
        let _scratch = self.sources.blobs().resources().scratch.reserve(
            self.length
                .checked_mul(2)
                .and_then(|n| n.checked_add(1))
                .ok_or(CoreError::SizeOverflow)?,
        )?;
        let mut bytes = Vec::with_capacity(self.length + 1);
        self.sources
            .blobs()
            .open(self.blob)?
            .take(self.length as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| CoreError::StorageFailure(StorageError::Io))?;
        if bytes.len() != self.length || ContentHash::digest(b"state-page-v1", &bytes) != self.blob
        {
            return Err(CoreError::StorageFailure(StorageError::Corrupt));
        }
        let peak = self
            .sources
            .blobs()
            .resources()
            .cpu
            .reserve(crate::model::state_decode_peak(&bytes)?)?;
        let mut state: DocumentState = serde_json::from_slice(&bytes)
            .map_err(|_| CoreError::StorageFailure(StorageError::Corrupt))?;
        state.validate(&self.sources)?;
        if state.state_id_in(&self.sources.blobs().resources())? != self.id {
            return Err(CoreError::StorageFailure(StorageError::Corrupt));
        }
        let mut peak = peak;
        let reservation = Arc::new(peak.split(state.retained_bytes()?)?);
        state.allocation = Some(reservation.clone());
        Ok(Root {
            state: Arc::new(state),
            sources: self.sources.clone(),
            lease: self.lease.clone(),
            _reservation: reservation,
            archive: self.clone(),
        })
    }
}
impl Root {
    fn new(state: DocumentState, sources: Arc<SourceStore>) -> Result<Self, CoreError> {
        Self::new_cancel(state, sources, &CancelToken::default())
    }
    fn new_cancel(
        mut state: DocumentState,
        sources: Arc<SourceStore>,
        cancel: &CancelToken,
    ) -> Result<Self, CoreError> {
        cancel.check()?;
        let retained_bytes = state.retained_bytes()?;
        let reservation = match &state.allocation {
            Some(charge)
                if charge.bytes() >= retained_bytes
                    && charge.belongs_to(&sources.blobs().resources().cpu) =>
            {
                charge.clone()
            }
            _ => Arc::new(sources.blobs().resources().cpu.reserve(retained_bytes)?),
        };
        state.allocation = Some(reservation.clone());
        state.validate(&sources)?;
        let mut ids = std::collections::BTreeSet::new();
        for layer in state.layers.values() {
            cancel.check()?;
            match &layer.kind {
                LayerKind::Raster { source, .. } => {
                    ids.insert(*source);
                }
                LayerKind::Text { fallback, .. } => {
                    ids.insert(*fallback);
                }
                _ => {}
            }
            if let Some(mask) = &layer.mask {
                ids.insert(mask.source);
            }
        }
        if let Some(mask) = &state.selection {
            ids.insert(mask.source);
        }
        let sources = Arc::new(sources.retain_sources_cancel(&ids, cancel)?);
        let bytes = canonical_bytes_in(&state, &sources.blobs().resources())?;
        let id = StateId(ContentHash::digest(b"document-state-v1", &bytes));
        let blob = sources.blobs().put(
            BlobKind::State,
            &mut Cursor::new(&*bytes),
            bytes.len() as u64,
            cancel,
        )?;
        cancel.check()?;
        let roots = state_blob_roots(&state, blob, &sources.blobs().resources())?;
        let lease = sources.blobs().pin(&roots)?;
        let archive = Arc::new(ArchivedRoot {
            blob,
            id,
            length: bytes.len(),
            sources: sources.clone(),
            lease: lease.clone(),
        });
        Ok(Self {
            state: Arc::new(state),
            sources,
            lease,
            _reservation: reservation,
            archive,
        })
    }
    fn id(&self) -> StateId {
        self.archive.id
    }
}
#[derive(Clone)]
struct Named {
    label: String,
    root: Arc<ArchivedRoot>,
}
#[derive(Clone)]
struct Page {
    root: Root,
    names: BTreeMap<SnapshotId, Named>,
}
#[derive(Clone)]
struct ArchivedPage {
    root: Arc<ArchivedRoot>,
    names: BTreeMap<SnapshotId, Named>,
}
impl Page {
    fn archive(&self) -> ArchivedPage {
        ArchivedPage {
            root: self.root.archive.clone(),
            names: self.names.clone(),
        }
    }
}
impl ArchivedPage {
    fn load(&self) -> Result<Page, CoreError> {
        Ok(Page {
            root: self.root.load()?,
            names: self.names.clone(),
        })
    }
}
struct Entry {
    id: HistoryId,
    label: String,
    committed_at_ms: u64,
    before: ArchivedPage,
    after: ArchivedPage,
    _reservation: limits::Reservation,
}
struct Transaction {
    id: TransactionId,
    label: String,
    page: Page,
    preview: PreviewId,
    _reservation: limits::Reservation,
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct HistoryLimits {
    pub roots: usize,
    pub snapshots: usize,
}
impl Default for HistoryLimits {
    fn default() -> Self {
        Self {
            roots: 10000,
            snapshots: 1000,
        }
    }
}
#[derive(Debug, Clone)]
pub struct Commit {
    pub revision: Revision,
    pub state: StateId,
    pub invalidation: Invalidation,
    pub history_entry: HistoryId,
}
#[derive(Debug, Clone)]
pub enum Invalidation {
    All,
}
#[derive(Clone)]
pub struct PreviewSnapshot {
    pub preview: PreviewId,
    pub snapshot: DocumentSnapshot,
}
#[derive(Default, Clone)]
pub struct LayerPatch {
    pub name: Option<String>,
    pub visible: Option<bool>,
    pub locked: Option<bool>,
    pub opacity: Option<f32>,
    pub blend: Option<BlendMode>,
    pub transform: Option<Homography>,
    pub mask: Option<Option<MaskRef>>,
    pub clipped_to: Option<Option<LayerId>>,
}
#[derive(Clone)]
pub struct LayerPosition {
    pub parent: Option<LayerId>,
    pub at: usize,
}
pub struct TilePatch {
    pub base: StateId,
    pub tiles: BTreeMap<TileCoord, ContentHash>,
}
/// Effective, explicitly accepted sibling range in a captured snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MergeRange {
    pub parent: Option<LayerId>,
    pub first: usize,
    pub count: usize,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BakeAction {
    Merge,
    RasterCopy,
}
pub struct PreparedMerge {
    document: DocumentId,
    revision: Revision,
    _snapshot: DocumentSnapshot,
    base: StateId,
    layers: Vec<LayerId>,
    source: SourceId,
    range: MergeRange,
    extent: RectI,
    action: BakeAction,
    independent: bool,
    placement: Homography,
    copy: Box<Layer>,
    admitted: Arc<SourceStore>,
    _lease: BlobLease,
    _reservation: limits::Reservation,
}
impl PreparedMerge {
    pub fn required_range(
        snapshot: &DocumentSnapshot,
        requested: &[LayerId],
    ) -> Result<MergeRange, CoreError> {
        snapshot.validate()?;
        if requested.is_empty() {
            return Err(CoreError::InvalidParameter("merge layers"));
        }
        // At most 10,000 structural entries; scan without an uncharged ID set.
        let state = &snapshot.state;
        let parent = parent_of(state, requested[0]);
        let siblings = merge_siblings(state, parent)?;
        let first = siblings
            .iter()
            .position(|id| *id == requested[0])
            .ok_or(CoreError::InvalidGraph("merge layers"))?;
        let end = first
            .checked_add(requested.len())
            .ok_or(CoreError::SizeOverflow)?;
        if siblings.get(first..end) != Some(requested)
            || requested.iter().any(|id| parent_of(state, *id) != parent)
        {
            return Err(CoreError::InvalidGraph("consecutive merge"));
        }
        if state.layer(requested[0])?.clipped_to.is_some()
            || siblings
                .get(end)
                .is_some_and(|id| state.layer(*id).is_ok_and(|l| l.clipped_to.is_some()))
        {
            return Err(CoreError::InvalidGraph("merge clipping stack"));
        }
        let dependent = requested.iter().any(|id| {
            state.layer(*id).is_ok_and(|l| {
                l.visible
                    && l.clipped_to.is_none()
                    && (l.blend != BlendMode::Normal
                        || matches!(l.kind, LayerKind::Adjustment { .. }))
            })
        });
        Ok(MergeRange {
            parent,
            first: if dependent { 0 } else { first },
            count: if dependent { end } else { requested.len() },
        })
    }
    fn preflight(
        snapshot: &DocumentSnapshot,
        layers: &[LayerId],
        action: BakeAction,
        cancel: &CancelToken,
    ) -> Result<(MergeRange, RectI, bool), CoreError> {
        cancel.check()?;
        let range = Self::required_range(snapshot, layers)?;
        let siblings = merge_siblings(&snapshot.state, range.parent)?;
        if siblings.get(range.first..range.first + range.count) != Some(layers) {
            return Err(CoreError::InvalidGraph("merge requires backdrop closure"));
        }
        if action == BakeAction::Merge {
            for id in layers {
                descendants_unlocked(&snapshot.state, *id, cancel)?;
            }
        }
        let bounds = snapshot.state.plane_bounds(&snapshot.sources)?;
        let extent = range.parent.map_or(bounds.root, |id| bounds.layers[&id]);
        if extent.width == 0 || extent.height == 0 {
            return Err(CoreError::InvalidParameter("empty bake domain"));
        }
        CanvasSpec::new(extent.width, extent.height)?;
        let independent = layers.iter().all(|id| {
            snapshot.state.layer(*id).is_ok_and(|l| {
                !l.visible
                    || l.clipped_to.is_some()
                    || (l.blend == BlendMode::Normal
                        && !matches!(l.kind, LayerKind::Adjustment { .. }))
            })
        });
        Ok((range, extent, independent))
    }
    pub fn new(
        snapshot: &DocumentSnapshot,
        layers: Vec<LayerId>,
        source: SourceId,
    ) -> Result<Self, CoreError> {
        Self::new_cancel(snapshot, layers, source, &CancelToken::default())
    }
    pub fn new_cancel(
        snapshot: &DocumentSnapshot,
        layers: Vec<LayerId>,
        source: SourceId,
        cancel: &CancelToken,
    ) -> Result<Self, CoreError> {
        let (range, extent, independent) =
            Self::preflight(snapshot, &layers, BakeAction::Merge, cancel)?;
        let r = snapshot.sources.record(source)?;
        if r.width() != extent.width || r.height() != extent.height || r.channels() != 4 {
            return Err(CoreError::InvalidParameter("merge extent/domain"));
        }
        let pool = snapshot.sources.blobs().resources().cpu;
        for entry in r.tiles() {
            cancel.check()?;
            let expected =
                crate::render::cpu_bake_tile(snapshot, range.target(), entry.coord, cancel, &pool)?;
            if expected.hash() != entry.hash {
                return Err(CoreError::StalePreimage);
            }
        }
        Self::finish(
            snapshot,
            layers,
            source,
            range,
            extent,
            independent,
            BakeAction::Merge,
            snapshot.sources.clone(),
            cancel,
        )
    }
    pub fn bake(
        snapshot: &DocumentSnapshot,
        effective_layers: Vec<LayerId>,
        action: BakeAction,
        cancel: &CancelToken,
    ) -> Result<Self, CoreError> {
        let (range, extent, independent) =
            Self::preflight(snapshot, &effective_layers, action, cancel)?;
        let blobs = snapshot.sources.blobs();
        let resources = blobs.resources();
        let count = (extent.width.div_ceil(256) as usize)
            .checked_mul(extent.height.div_ceil(256) as usize)
            .ok_or(CoreError::SizeOverflow)?;
        // Entries, temporary pins, record clones and aggregate roots are admitted before allocation.
        let _metadata = resources.cpu.reserve(
            count
                .checked_mul(2048)
                .and_then(|n| n.checked_add(4096))
                .ok_or(CoreError::SizeOverflow)?,
        )?;
        let _scratch = resources.scratch.reserve(1_048_592)?;
        let mut entries = Vec::with_capacity(count);
        let mut pins = Vec::with_capacity(count);
        for y in 0..extent.height.div_ceil(256) {
            for x in 0..extent.width.div_ceil(256) {
                cancel.check()?;
                let coord = TileCoord { x, y, mip: 0 };
                let tile = crate::render::cpu_bake_tile(
                    snapshot,
                    range.target(),
                    coord,
                    cancel,
                    &resources.cpu,
                )?;
                let bytes = tile.encode();
                let hash = blobs.put(
                    BlobKind::LinearPixels,
                    &mut Cursor::new(&bytes),
                    bytes.len() as u64,
                    cancel,
                )?;
                pins.push(blobs.pin(&[hash])?);
                entries.push(TileEntry {
                    coord,
                    hash,
                    width: tile.width() as u16,
                    height: tile.height() as u16,
                    channels: 4,
                    byte_length: bytes.len() as u32,
                });
            }
        }
        let record = SourceRecord::new_in(
            None,
            extent.width,
            extent.height,
            4,
            entries,
            if independent {
                "Core C6 independent bake"
            } else {
                "Core C6 bake including preceding siblings"
            }
            .into(),
            &resources,
            cancel,
        )?;
        let source = record.id();
        let admitted = Arc::new(snapshot.sources.with_source_cancel(record, cancel)?);
        let prepared = Self::finish(
            snapshot,
            effective_layers,
            source,
            range,
            extent,
            independent,
            action,
            admitted,
            cancel,
        )?;
        drop(pins);
        Ok(prepared)
    }
    #[allow(clippy::too_many_arguments)]
    fn finish(
        snapshot: &DocumentSnapshot,
        layers: Vec<LayerId>,
        source: SourceId,
        range: MergeRange,
        extent: RectI,
        independent: bool,
        action: BakeAction,
        admitted: Arc<SourceStore>,
        cancel: &CancelToken,
    ) -> Result<Self, CoreError> {
        cancel.check()?;
        let record = admitted.record(source)?;
        let reservation = admitted.blobs().resources().cpu.reserve(
            layers.capacity() * std::mem::size_of::<LayerId>() + record.tiles().len() * 2048 + 4096,
        )?;
        let lease = admitted.blobs().pin(&record.roots())?;
        let placement =
            Homography::new([1., 0., extent.x as f64, 0., 1., extent.y as f64, 0., 0., 1.])?;
        let mut copy = Layer::raster("Raster copy".into(), source);
        copy.transform = placement;
        copy.visible = false;
        Ok(Self {
            document: snapshot.document,
            revision: snapshot.revision,
            _snapshot: snapshot.clone(),
            base: snapshot.state_id,
            layers,
            source,
            range,
            extent,
            action,
            independent,
            placement,
            copy: Box::new(copy),
            admitted,
            _lease: lease,
            _reservation: reservation,
        })
    }
    fn validate(
        &self,
        document: DocumentId,
        revision: Revision,
        state: StateId,
        cancel: &CancelToken,
    ) -> Result<(), CoreError> {
        cancel.check()?;
        if self.revision != revision {
            return Err(CoreError::RevisionConflict {
                expected: self.revision,
                actual: revision,
            });
        }
        if self.document != document || self.base != state {
            return Err(CoreError::StalePreimage);
        }
        let (range, extent, independent) =
            Self::preflight(&self._snapshot, &self.layers, self.action, cancel)?;
        let r = self.source_record();
        if range != self.range
            || extent != self.extent
            || independent != self.independent
            || r.id() != self.source
            || r.width() != extent.width
            || r.height() != extent.height
            || r.channels() != 4
            || self.copy.transform != self.placement
            || self.copy.visible
        {
            return Err(CoreError::StalePreimage);
        }
        Ok(())
    }
    pub fn range(&self) -> MergeRange {
        self.range
    }
    pub fn extent(&self) -> RectI {
        self.extent
    }
    pub fn source_record(&self) -> &SourceRecord {
        self.admitted
            .record(self.source)
            .expect("sealed admitted source")
    }
    pub fn raster_copy_layer(&self) -> Layer {
        (*self.copy).clone()
    }
}
impl MergeRange {
    fn target(self) -> crate::render::BakeTarget {
        crate::render::BakeTarget {
            parent: self.parent,
            first: self.first,
            count: self.count,
        }
    }
}
fn merge_siblings(state: &DocumentState, parent: Option<LayerId>) -> Result<&[LayerId], CoreError> {
    match parent {
        None => Ok(state.roots()),
        Some(id) => match &state.layer(id)?.kind {
            LayerKind::Group { children } => Ok(children),
            _ => Err(CoreError::InvalidGraph("merge parent")),
        },
    }
}
fn descendants_unlocked(
    state: &DocumentState,
    id: LayerId,
    cancel: &CancelToken,
) -> Result<(), CoreError> {
    cancel.check()?;
    unlocked(state, id)?;
    if let LayerKind::Group { children } = &state.layer(id)?.kind {
        for child in children {
            descendants_unlocked(state, *child, cancel)?;
        }
    }
    Ok(())
}

pub struct PreparedText {
    pub spec: TextSpec,
    pub fallback: SourceId,
    pub bounds: RectI,
    pub font_status: Vec<FontStatus>,
}
pub struct BoundText {
    snapshot: DocumentSnapshot,
    layer: LayerId,
    prepared: PreparedText,
}
pub fn prepare_text(
    snapshot: &DocumentSnapshot,
    layer: LayerId,
    requested: &TextSpec,
    rasterizer: Option<&dyn TextRasterizer>,
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<BoundText, CoreError> {
    snapshot.validate()?;
    requested.validate()?;
    unlocked(&snapshot.state, layer)?;
    if !matches!(snapshot.state.layer(layer)?.kind, LayerKind::Text { .. }) {
        return Err(CoreError::InvalidParameter("text layer"));
    }
    cancel.check()?;
    let prepared = rasterizer
        .ok_or(CoreError::UnsupportedConfiguration(
            "text rasterizer unavailable",
        ))?
        .rasterize(requested, limits, cancel)?;
    cancel.check()?;
    let mut expected = requested.clone();
    expected.fallback_hash = prepared.fallback.0;
    if canonical_bytes(&expected)? != canonical_bytes(&prepared.spec)? {
        return Err(CoreError::StalePreimage);
    }
    let record = snapshot.sources.record(prepared.fallback)?;
    if record.channels() != 4
        || record.width() != prepared.bounds.width
        || record.height() != prepared.bounds.height
        || prepared.bounds.x.abs_diff(0) > 1_000_000
        || prepared.bounds.y.abs_diff(0) > 1_000_000
        || prepared.font_status.len() != requested.runs.len()
    {
        return Err(CoreError::InvalidParameter("text fallback bounds/fonts"));
    }
    Ok(BoundText {
        snapshot: snapshot.clone(),
        layer,
        prepared,
    })
}
pub enum FontStatus {
    Exact,
    Missing,
    Substituted,
}
pub trait TextRasterizer: Send + Sync {
    fn rasterize(
        &self,
        spec: &TextSpec,
        limits: &ResourceLimits,
        cancel: &CancelToken,
    ) -> Result<PreparedText, CoreError>;
}
pub enum CanvasEdit {
    Crop {
        canvas: CanvasSpec,
    },
    CropAt {
        canvas: CanvasSpec,
        x: u32,
        y: u32,
    },
    Rotate {
        quarter_turns: u8,
    },
    Resize {
        canvas: CanvasSpec,
    },
    Transform {
        canvas: CanvasSpec,
        transform: Homography,
    },
}
impl CanvasEdit {
    pub fn crop_rect(
        current: &CanvasSpec,
        rect: [f64; 4],
        aspect: Option<f64>,
    ) -> Result<Self, CoreError> {
        current.validate()?;
        let [mut left, mut top, mut right, mut bottom] = rect;
        if rect.iter().any(|v| !v.is_finite())
            || left < 0.
            || top < 0.
            || right > current.width as f64
            || bottom > current.height as f64
            || left >= right
            || top >= bottom
        {
            return Err(CoreError::InvalidParameter("crop bounds"));
        }
        if let Some(ratio) = aspect {
            if !ratio.is_finite() || ratio <= 0. {
                return Err(CoreError::InvalidParameter("crop aspect"));
            }
            let (cx, cy) = ((left + right) / 2., (top + bottom) / 2.);
            let (mut w, mut h) = (right - left, bottom - top);
            if w / h > ratio {
                w = h * ratio;
            } else {
                h = w / ratio;
            }
            left = cx - w / 2.;
            right = cx + w / 2.;
            top = cy - h / 2.;
            bottom = cy + h / 2.;
        }
        if left >= right || top >= bottom {
            return Err(CoreError::InvalidParameter("crop aspect precision"));
        }
        let (x, y) = (left.floor() as u32, top.floor() as u32);
        let mut canvas = current.clone();
        canvas.width = right.ceil() as u32 - x;
        canvas.height = bottom.ceil() as u32 - y;
        canvas.validate()?;
        Ok(Self::CropAt { canvas, x, y })
    }
    pub fn flip(current: &CanvasSpec, horizontal: bool) -> Result<Self, CoreError> {
        current.validate()?;
        let matrix = if horizontal {
            [-1., 0., current.width as f64, 0., 1., 0., 0., 0., 1.]
        } else {
            [1., 0., 0., 0., -1., current.height as f64, 0., 0., 1.]
        };
        Ok(Self::Transform {
            canvas: current.clone(),
            transform: Homography::new(matrix)?,
        })
    }
    pub fn straighten(
        current: &CanvasSpec,
        clockwise_degrees: f64,
        inscribed: bool,
    ) -> Result<Self, CoreError> {
        current.validate()?;
        if !clockwise_degrees.is_finite() || !(-180. ..=180.).contains(&clockwise_degrees) {
            return Err(CoreError::InvalidParameter("straighten angle"));
        }
        if clockwise_degrees % 90. == 0. {
            return Ok(Self::Rotate {
                quarter_turns: ((clockwise_degrees / 90.) as i32).rem_euclid(4) as u8,
            });
        }
        let (sin, cos) = clockwise_degrees.to_radians().sin_cos();
        let (w, h) = (current.width as f64, current.height as f64);
        let (cx, cy) = (w / 2., h / 2.);
        let mut matrix = [
            cos,
            -sin,
            cx - cos * cx + sin * cy,
            sin,
            cos,
            cy - sin * cx - cos * cy,
            0.,
            0.,
            1.,
        ];
        let (left, top, width, height) = if inscribed {
            let (a, b) = (cos.abs(), sin.abs());
            let mut candidates = Vec::with_capacity(3);
            let determinant = a * a - b * b;
            if determinant != 0. {
                candidates.push((
                    (a * w - b * h) / (2. * determinant),
                    (a * h - b * w) / (2. * determinant),
                ));
            }
            candidates.push((w / (4. * a), w / (4. * b)));
            candidates.push((h / (4. * b), h / (4. * a)));
            let (u, v) = candidates
                .into_iter()
                .filter(|(u, v)| {
                    u.is_finite()
                        && v.is_finite()
                        && *u > 0.
                        && *v > 0.
                        && a * u + b * v <= w / 2. + 1e-12
                        && b * u + a * v <= h / 2. + 1e-12
                })
                .max_by(|(u, v), (x, y)| {
                    (u * v)
                        .total_cmp(&(x * y))
                        .then(u.total_cmp(x))
                        .then(v.total_cmp(y))
                })
                .ok_or(CoreError::InvalidParameter("inscribed rectangle"))?;
            let (nw, nh) = ((2. * u).floor(), (2. * v).floor());
            (cx - nw / 2., cy - nh / 2., nw, nh)
        } else {
            let points = [(0., 0.), (w, 0.), (0., h), (w, h)]
                .map(|(x, y)| (cos * x - sin * y + matrix[2], sin * x + cos * y + matrix[5]));
            let left = points
                .iter()
                .map(|p| p.0)
                .fold(f64::INFINITY, f64::min)
                .floor();
            let top = points
                .iter()
                .map(|p| p.1)
                .fold(f64::INFINITY, f64::min)
                .floor();
            let right = points
                .iter()
                .map(|p| p.0)
                .fold(f64::NEG_INFINITY, f64::max)
                .ceil();
            let bottom = points
                .iter()
                .map(|p| p.1)
                .fold(f64::NEG_INFINITY, f64::max)
                .ceil();
            (left, top, right - left, bottom - top)
        };
        matrix[2] -= left;
        matrix[5] -= top;
        let mut canvas = current.clone();
        canvas.width = width as u32;
        canvas.height = height as u32;
        canvas.validate()?;
        Ok(Self::Transform {
            canvas,
            transform: Homography::new(matrix)?,
        })
    }

    /// Exact minimum uniform scale factor around center so that rotating a
    /// `width x height` image by `clockwise_degrees` fills the original
    /// `width x height` frame completely with zero black corner wedges and
    /// zero canvas shrinkage.
    pub fn straighten_fill_scale(width: u32, height: u32, clockwise_degrees: f64) -> f64 {
        let (sin, cos) = clockwise_degrees.to_radians().sin_cos();
        let w = f64::from(width.max(1));
        let h = f64::from(height.max(1));
        cos.abs() + sin.abs() * (w / h).max(h / w)
    }

    /// Straighten while keeping the exact original canvas `width x height` by
    /// uniformly zooming around center just enough to eliminate corner wedges.
    pub fn straighten_fill(
        current: &CanvasSpec,
        clockwise_degrees: f64,
    ) -> Result<Self, CoreError> {
        current.validate()?;
        if !clockwise_degrees.is_finite() || !(-180. ..=180.).contains(&clockwise_degrees) {
            return Err(CoreError::InvalidParameter("straighten angle"));
        }
        if clockwise_degrees == 0. {
            return Ok(Self::Transform {
                canvas: current.clone(),
                transform: Homography::default(),
            });
        }
        if clockwise_degrees % 90. == 0. {
            return Ok(Self::Rotate {
                quarter_turns: ((clockwise_degrees / 90.) as i32).rem_euclid(4) as u8,
            });
        }
        let scale = Self::straighten_fill_scale(current.width, current.height, clockwise_degrees);
        let (sin, cos) = clockwise_degrees.to_radians().sin_cos();
        let (w, h) = (f64::from(current.width), f64::from(current.height));
        let (cx, cy) = (w / 2., h / 2.);
        let a = scale * cos;
        let b = -scale * sin;
        let c = scale * sin;
        let d = scale * cos;
        let matrix = [
            a,
            b,
            cx - a * cx - b * cy,
            c,
            d,
            cy - c * cx - d * cy,
            0.,
            0.,
            1.,
        ];
        Ok(Self::Transform {
            canvas: current.clone(),
            transform: Homography::new(matrix)?,
        })
    }
}
pub enum EditCommand {
    InsertLayer {
        parent: Option<LayerId>,
        at: usize,
        layer: Box<Layer>,
    },
    RemoveLayer {
        layer: LayerId,
    },
    MoveLayer {
        layer: LayerId,
        to: LayerPosition,
    },
    SetLayer {
        layer: LayerId,
        patch: LayerPatch,
    },
    SetOperation {
        layer: LayerId,
        at: usize,
        operation: Operation,
    },
    RemoveOperation {
        layer: LayerId,
        at: usize,
    },
    SetSelection {
        mask: Option<MaskRef>,
    },
    PaintTiles {
        layer: LayerId,
        before: ContentHash,
        patch: TilePatch,
    },
    SetText {
        layer: LayerId,
        text: TextSpec,
        fallback: SourceId,
    },
    ApplyPreparedText {
        prepared: BoundText,
    },
    SetCanvas {
        geometry: CanvasEdit,
    },
    Merge {
        layers: Vec<LayerId>,
        rendered: PreparedMerge,
    },
    SetMetadata {
        patch: Metadata,
    },
}
/// Editing session name used by the headless preparation APIs.
pub type DocumentSession = Document;
pub struct Document {
    id: DocumentId,
    revision: Revision,
    page: Page,
    history: Vec<Arc<Entry>>,
    cursor: usize,
    transaction: Option<Transaction>,
    limits: HistoryLimits,
    generation: u64,
    saved_document: StateId,
    saved_project: ContentHash,
}

/// Milliseconds since 1970-01-01T00:00:00Z, inclusive through the last
/// millisecond of year 9999. Captured at commit, never synthesized at save time.
pub const MAX_COMMIT_TIME_MS: u64 = 253_402_300_799_999;
fn commit_time_ms() -> Result<u64, CoreError> {
    let time = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| CoreError::InvalidParameter("commit time"))?
        .as_millis();
    let time = u64::try_from(time).map_err(|_| CoreError::SizeOverflow)?;
    if time > MAX_COMMIT_TIME_MS {
        return Err(CoreError::InvalidParameter("commit time"));
    }
    Ok(time)
}

struct PersistedNamesRef<'a>(&'a BTreeMap<SnapshotId, Named>);
impl Serialize for PersistedNamesRef<'_> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(self.0.iter().map(|(id, n)| (id, &n.label, n.root.id)))
    }
}
#[derive(Serialize)]
struct PersistedPageRef<'a> {
    state: StateId,
    names: PersistedNamesRef<'a>,
}
impl<'a> From<&'a ArchivedPage> for PersistedPageRef<'a> {
    fn from(page: &'a ArchivedPage) -> Self {
        Self {
            state: page.root.id,
            names: PersistedNamesRef(&page.names),
        }
    }
}
struct PersistedHistoryRef<'a>(&'a [Arc<Entry>]);
impl Serialize for PersistedHistoryRef<'_> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(self.0.iter().map(|e| {
            (
                e.id,
                &e.label,
                e.committed_at_ms,
                PersistedPageRef::from(&e.before),
                PersistedPageRef::from(&e.after),
            )
        }))
    }
}
fn project_hash(
    page: PersistedPageRef<'_>,
    history: &[Arc<Entry>],
    cursor: usize,
    resources: &limits::Resources,
) -> Result<ContentHash, CoreError> {
    Ok(ContentHash::digest(
        b"project-roots-v1",
        &canonical_bytes_in(&(page, PersistedHistoryRef(history), cursor), resources)?,
    ))
}

/// Typed persistence index. Formats owns bounded parsing and archive layout;
/// core verifies this index and every authoritative state page before publication.
#[derive(Debug, Serialize, Deserialize)]
pub struct ProjectIndex {
    pub version: u16,
    pub document: DocumentId,
    pub revision: Revision,
    pub generation: u64,
    pub limits: HistoryLimits,
    pub current: ProjectPageIndex,
    pub history: Vec<ProjectHistoryIndex>,
    pub cursor: usize,
    pub state_hash: StateId,
    pub project_hash: ContentHash,
    /// Binds identity, revision/generation, limits and typed root descriptors as
    /// well as the canonical state/project hashes.
    pub index_hash: ContentHash,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct ProjectRootIndex {
    pub blob: ContentHash,
    pub state: StateId,
    pub length: usize,
    pub sources: Vec<SourceId>,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct ProjectNamedIndex {
    pub label: String,
    pub root: ProjectRootIndex,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct ProjectPageIndex {
    pub root: ProjectRootIndex,
    #[serde(deserialize_with = "crate::model::deserialize_unique_map")]
    pub names: BTreeMap<SnapshotId, ProjectNamedIndex>,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct ProjectHistoryIndex {
    pub id: HistoryId,
    pub label: String,
    pub committed_at_ms: u64,
    pub before: ProjectPageIndex,
    pub after: ProjectPageIndex,
}
impl ProjectIndex {
    pub fn computed_index_hash_in(
        &self,
        resources: &limits::Resources,
    ) -> Result<ContentHash, CoreError> {
        project_index_hash(
            &ProjectIndexBody {
                version: self.version,
                document: self.document,
                revision: self.revision,
                generation: self.generation,
                limits: self.limits,
                current: &self.current,
                history: &self.history,
                cursor: self.cursor,
                state_hash: self.state_hash,
                project_hash: self.project_hash,
            },
            resources,
        )
    }
    pub fn roots(&self) -> impl Iterator<Item = &ProjectRootIndex> {
        std::iter::once(&self.current)
            .chain(self.history.iter().flat_map(|e| [&e.before, &e.after]))
            .flat_map(|p| std::iter::once(&p.root).chain(p.names.values().map(|n| &n.root)))
    }
}

/// Immutable committed project capture. Shared archived pages, source registries
/// and leases pin all authoritative data. Transaction previews are excluded.
#[derive(Clone)]
pub struct ProjectSnapshot(Arc<ProjectCapture>);
struct ProjectCapture {
    current: DocumentSnapshot,
    page: ArchivedPage,
    history: Vec<Arc<Entry>>,
    cursor: usize,
    generation: u64,
    limits: HistoryLimits,
    project_hash: ContentHash,
    index_hash: ContentHash,
    _reservation: limits::Reservation,
}
/// Borrowed root metadata and its authoritative source registry.
#[derive(Clone, Copy)]
pub struct ProjectRootRef<'a>(&'a ArchivedRoot);
impl ProjectRootRef<'_> {
    pub fn blob(&self) -> ContentHash {
        self.0.blob
    }
    pub fn state_id(&self) -> StateId {
        self.0.id
    }
    pub fn byte_length(&self) -> usize {
        self.0.length
    }
    pub fn sources(&self) -> &SourceStore {
        &self.0.sources
    }
    pub fn blob_roots(&self) -> &[ContentHash] {
        self.0.lease.roots()
    }
}
struct SourceIdsRef<'a>(&'a SourceStore);
impl Serialize for SourceIdsRef<'_> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(self.0.records().map(SourceRecord::id))
    }
}
impl Serialize for ProjectRootRef<'_> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut out = s.serialize_struct("ProjectRootIndex", 4)?;
        out.serialize_field("blob", &self.0.blob)?;
        out.serialize_field("state", &self.0.id)?;
        out.serialize_field("length", &self.0.length)?;
        out.serialize_field("sources", &SourceIdsRef(&self.0.sources))?;
        out.end()
    }
}
#[derive(Clone, Copy)]
pub struct ProjectPageRef<'a>(&'a ArchivedPage);
impl<'a> ProjectPageRef<'a> {
    pub fn root(&self) -> ProjectRootRef<'a> {
        ProjectRootRef(&self.0.root)
    }
    pub fn named(
        &self,
    ) -> impl ExactSizeIterator<Item = (SnapshotId, &'a str, ProjectRootRef<'a>)> {
        self.0
            .names
            .iter()
            .map(|(id, n)| (*id, n.label.as_str(), ProjectRootRef(&n.root)))
    }
}
struct ProjectNamesRef<'a>(&'a BTreeMap<SnapshotId, Named>);
impl Serialize for ProjectNamesRef<'_> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct NamedRef<'a> {
            label: &'a str,
            root: ProjectRootRef<'a>,
        }
        s.collect_map(self.0.iter().map(|(id, n)| {
            (
                id,
                NamedRef {
                    label: &n.label,
                    root: ProjectRootRef(&n.root),
                },
            )
        }))
    }
}
impl Serialize for ProjectPageRef<'_> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut out = s.serialize_struct("ProjectPageIndex", 2)?;
        out.serialize_field("root", &self.root())?;
        out.serialize_field("names", &ProjectNamesRef(&self.0.names))?;
        out.end()
    }
}
#[derive(Clone, Copy)]
pub struct ProjectHistoryRef<'a>(&'a Entry);
impl<'a> ProjectHistoryRef<'a> {
    pub fn id(&self) -> HistoryId {
        self.0.id
    }
    pub fn label(&self) -> &'a str {
        &self.0.label
    }
    pub fn committed_at_ms(&self) -> u64 {
        self.0.committed_at_ms
    }
    pub fn before(&self) -> ProjectPageRef<'a> {
        ProjectPageRef(&self.0.before)
    }
    pub fn after(&self) -> ProjectPageRef<'a> {
        ProjectPageRef(&self.0.after)
    }
}
impl Serialize for ProjectHistoryRef<'_> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut out = s.serialize_struct("ProjectHistoryIndex", 5)?;
        out.serialize_field("id", &self.id())?;
        out.serialize_field("label", self.label())?;
        out.serialize_field("committed_at_ms", &self.committed_at_ms())?;
        out.serialize_field("before", &self.before())?;
        out.serialize_field("after", &self.after())?;
        out.end()
    }
}
struct ProjectHistoryRefs<'a>(&'a [Arc<Entry>]);
impl Serialize for ProjectHistoryRefs<'_> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(self.0.iter().map(|e| ProjectHistoryRef(e)))
    }
}
#[derive(Serialize)]
struct ProjectIndexBody<C, H> {
    version: u16,
    document: DocumentId,
    revision: Revision,
    generation: u64,
    limits: HistoryLimits,
    current: C,
    history: H,
    cursor: usize,
    state_hash: StateId,
    project_hash: ContentHash,
}
impl ProjectCapture {
    fn body(&self) -> ProjectIndexBody<ProjectPageRef<'_>, ProjectHistoryRefs<'_>> {
        ProjectIndexBody {
            version: 1,
            document: self.current.document,
            revision: self.current.revision,
            generation: self.generation,
            limits: self.limits,
            current: ProjectPageRef(&self.page),
            history: ProjectHistoryRefs(&self.history),
            cursor: self.cursor,
            state_hash: self.current.state_id,
            project_hash: self.project_hash,
        }
    }
}
fn project_index_hash<T: Serialize>(
    body: &T,
    resources: &limits::Resources,
) -> Result<ContentHash, CoreError> {
    Ok(ContentHash::digest(
        b"project-index-v1",
        &canonical_bytes_in(body, resources)?,
    ))
}
impl ProjectSnapshot {
    pub fn current(&self) -> &DocumentSnapshot {
        &self.0.current
    }
    pub fn generation(&self) -> u64 {
        self.0.generation
    }
    pub fn project_hash(&self) -> ContentHash {
        self.0.project_hash
    }
    pub fn index_hash(&self) -> ContentHash {
        self.0.index_hash
    }
    pub fn cursor(&self) -> usize {
        self.0.cursor
    }
    pub fn current_page(&self) -> ProjectPageRef<'_> {
        ProjectPageRef(&self.0.page)
    }
    pub fn history(&self) -> impl ExactSizeIterator<Item = ProjectHistoryRef<'_>> {
        self.0.history.iter().map(|e| ProjectHistoryRef(e))
    }
    /// Duplicates are intentional: formats can stream/deduplicate by blob hash.
    pub fn roots(&self) -> impl Iterator<Item = ProjectRootRef<'_>> {
        std::iter::once(&self.0.page)
            .chain(self.0.history.iter().flat_map(|e| [&e.before, &e.after]))
            .flat_map(|p| {
                std::iter::once(ProjectRootRef(&p.root))
                    .chain(p.names.values().map(|n| ProjectRootRef(&n.root)))
            })
    }
    pub fn blobs(&self) -> &Arc<dyn BlobStore> {
        self.0.current.sources.blobs()
    }
}
impl Serialize for ProjectSnapshot {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct WithHash<C, H> {
            #[serde(flatten)]
            body: ProjectIndexBody<C, H>,
            index_hash: ContentHash,
        }
        WithHash {
            body: self.0.body(),
            index_hash: self.0.index_hash,
        }
        .serialize(s)
    }
}
impl Document {
    /// Capture committed roots, history and named snapshots without materializing
    /// archived states or copying source pixels.
    pub fn capture_project(&self) -> Result<ProjectSnapshot, CoreError> {
        let resources = self.page.root.sources.blobs().resources();
        let bytes = self
            .history
            .len()
            .checked_mul(std::mem::size_of::<Arc<Entry>>())
            .and_then(|n| n.checked_add(self.page.names.len().checked_mul(1024)?))
            .and_then(|n| n.checked_add(std::mem::size_of::<ProjectCapture>()))
            .ok_or(CoreError::SizeOverflow)?;
        let reservation = resources.cpu.reserve(bytes)?;
        let project_hash = self.project_hash()?;
        let mut capture = ProjectCapture {
            current: self.root_snapshot_in(&self.page.root, self.page.root.archive.sources.clone()),
            page: self.page.archive(),
            history: self.history.clone(),
            cursor: self.cursor,
            generation: self.generation,
            limits: self.limits,
            project_hash,
            index_hash: ContentHash([0; 32]),
            _reservation: reservation,
        };
        capture.index_hash = project_index_hash(&capture.body(), &resources)?;
        Ok(ProjectSnapshot(Arc::new(capture)))
    }
    /// Acknowledge only a completed save of this sealed committed capture.
    /// The save coordinator owns destination/request ordering.
    pub fn acknowledge_saved(&mut self, capture: &ProjectSnapshot) -> Result<(), CoreError> {
        if capture.current().document != self.id
            || capture.generation() > self.generation
            || capture.current().revision > self.revision
            || (capture.generation() == self.generation
                && (capture.current().state_id != self.page.root.id()
                    || capture.project_hash() != self.project_hash()?))
        {
            return Err(CoreError::StalePreimage);
        }
        self.saved_document = capture.current().state_id;
        self.saved_project = capture.project_hash();
        Ok(())
    }
    /// Reconstruct a saved committed project, preserving identity, cursor and
    /// commit times. The supplied registry must contain every retained source;
    /// it is independently validated by SourceStore admission.
    pub fn from_project(index: ProjectIndex, sources: Arc<SourceStore>) -> Result<Self, CoreError> {
        let bad = || CoreError::InvalidGraph("project index");
        // Each commit/undo/redo advances generation once. Generation + cursor
        // is even; an undone tail needs at least history.len() - cursor extra
        // transitions. An empty history can only be a fresh document.
        if index.version != 1
            || !index.document.valid()
            || index.limits.roots == 0
            || index.limits.roots > 10000
            || index.limits.snapshots > 1000
            || index.history.len() > index.limits.roots
            || index.cursor > index.history.len()
            || index.revision.0 != index.generation
            || index.generation < (2 * index.history.len() - index.cursor) as u64
            || index.generation % 2 != index.cursor as u64 % 2
            || (index.history.is_empty() && index.generation != 0)
        {
            return Err(bad());
        }
        let resources = sources.blobs().resources();
        if index.computed_index_hash_in(&resources)? != index.index_hash {
            return Err(CoreError::StalePreimage);
        }
        let references = index.history.iter().try_fold(
            1usize
                .checked_add(index.current.names.len())
                .ok_or(CoreError::SizeOverflow)?,
            |n, e| {
                n.checked_add(2)
                    .and_then(|n| n.checked_add(e.before.names.len()))
                    .and_then(|n| n.checked_add(e.after.names.len()))
                    .ok_or(CoreError::SizeOverflow)
            },
        )?;
        let _scratch = resources.scratch.reserve(
            references
                .checked_mul(2048)
                .and_then(|n| {
                    index
                        .roots()
                        .try_fold(n, |n, r| n.checked_add(r.sources.len().checked_mul(128)?))
                })
                .ok_or(CoreError::SizeOverflow)?,
        )?;
        let source_ids = index
            .roots()
            .flat_map(|r| r.sources.iter().copied())
            .collect();
        let sources = Arc::new(sources.retain_sources(&source_ids)?);
        sources.verify_blobs()?;
        let mut roots = BTreeMap::new();
        let mut names = BTreeMap::new();
        let mut history_ids = std::collections::BTreeSet::new();
        let mut history = Vec::with_capacity(index.history.len());
        for entry in &index.history {
            if !entry.id.valid()
                || !history_ids.insert(entry.id)
                || entry.committed_at_ms > MAX_COMMIT_TIME_MS
            {
                return Err(bad());
            }
            validate_label(&entry.label)?;
            let before = restore_page(
                &entry.before,
                &sources,
                index.limits,
                &mut roots,
                &mut names,
            )?;
            let after = restore_page(&entry.after, &sources, index.limits, &mut roots, &mut names)?;
            if let Some(previous) = history.last() {
                let previous: &Arc<Entry> = previous;
                if !same_page(&previous.after, &before) {
                    return Err(bad());
                }
            }
            let reservation = resources.cpu.reserve(
                entry
                    .label
                    .capacity()
                    .checked_add(1024)
                    .and_then(|n| {
                        n.checked_add((before.names.len() + after.names.len()).checked_mul(1024)?)
                    })
                    .ok_or(CoreError::SizeOverflow)?,
            )?;
            history.push(Arc::new(Entry {
                id: entry.id,
                label: entry.label.clone(),
                committed_at_ms: entry.committed_at_ms,
                before,
                after,
                _reservation: reservation,
            }));
        }
        let current = restore_page(
            &index.current,
            &sources,
            index.limits,
            &mut roots,
            &mut names,
        )?;
        if !history.is_empty() {
            let expected = if index.cursor == 0 {
                &history[0].before
            } else {
                &history[index.cursor - 1].after
            };
            if !same_page(&current, expected) {
                return Err(bad());
            }
        }
        let actual_project = project_hash(
            PersistedPageRef::from(&current),
            &history,
            index.cursor,
            &resources,
        )?;
        if current.root.id != index.state_hash || actual_project != index.project_hash {
            return Err(CoreError::StalePreimage);
        }
        // Loading is fallible and completes before the reconstructed document exists.
        let page = current.load()?;
        Ok(Self {
            id: index.document,
            revision: index.revision,
            page,
            history,
            cursor: index.cursor,
            transaction: None,
            limits: index.limits,
            generation: index.generation,
            saved_document: index.state_hash,
            saved_project: index.project_hash,
        })
    }
    pub fn new(
        state: DocumentState,
        sources: Arc<SourceStore>,
        limits: HistoryLimits,
    ) -> Result<Self, CoreError> {
        if limits.roots == 0 || limits.roots > 10000 || limits.snapshots > 1000 {
            return Err(CoreError::InvalidParameter("history limits"));
        }
        let root = Root::new(state, sources)?;
        let id = root.id();
        let mut d = Self {
            id: DocumentId::new(),
            revision: Revision(0),
            page: Page {
                root,
                names: BTreeMap::new(),
            },
            history: vec![],
            cursor: 0,
            transaction: None,
            limits,
            generation: 0,
            saved_document: id,
            saved_project: ContentHash([0; 32]),
        };
        d.saved_project = d.project_hash()?;
        Ok(d)
    }
    pub fn revision(&self) -> Revision {
        self.revision
    }
    pub fn generation(&self) -> u64 {
        self.generation
    }
    pub fn snapshot(&self) -> DocumentSnapshot {
        self.root_snapshot(&self.page.root)
    }
    fn root_snapshot(&self, r: &Root) -> DocumentSnapshot {
        self.root_snapshot_in(r, r.sources.clone())
    }
    fn root_snapshot_in(&self, r: &Root, sources: Arc<SourceStore>) -> DocumentSnapshot {
        DocumentSnapshot {
            document: self.id,
            revision: self.revision,
            state_id: r.id(),
            state: r.state.clone(),
            sources: sources.clone(),
            _lease: r.lease.clone(),
            seal: Arc::new(SnapshotSeal {
                document: self.id,
                revision: self.revision,
                state: r.id(),
                sources,
            }),
        }
    }
    fn check(&self, expected: Revision) -> Result<(), CoreError> {
        if expected != self.revision {
            return Err(CoreError::RevisionConflict {
                expected,
                actual: self.revision,
            });
        }
        if self.transaction.is_some() {
            return Err(CoreError::TransactionConflict);
        }
        Ok(())
    }
    fn publish(&mut self, page: Page, label: String) -> Result<Commit, CoreError> {
        self.publish_cancel(page, label, &CancelToken::default())
    }
    fn publish_cancel(
        &mut self,
        page: Page,
        label: String,
        cancel: &CancelToken,
    ) -> Result<Commit, CoreError> {
        cancel.check()?;
        validate_label(&label)?;
        if self.cursor >= self.limits.roots {
            return Err(CoreError::ResourceLimit(LimitKind::History));
        }
        let revision = self
            .revision
            .0
            .checked_add(1)
            .ok_or(CoreError::SizeOverflow)?;
        let generation = self
            .generation
            .checked_add(1)
            .ok_or(CoreError::SizeOverflow)?;
        let bookkeeping = label
            .capacity()
            .checked_add(1024)
            .and_then(|n| {
                n.checked_add((self.page.names.len() + page.names.len()).checked_mul(1024)?)
            })
            .ok_or(CoreError::SizeOverflow)?;
        let reservation = page
            .root
            .sources
            .blobs()
            .resources()
            .cpu
            .reserve(bookkeeping)?;
        let entry = Entry {
            id: HistoryId::new(),
            label,
            committed_at_ms: commit_time_ms()?,
            before: self.page.archive(),
            after: page.archive(),
            _reservation: reservation,
        };
        let commit = Commit {
            revision: Revision(revision),
            state: page.root.id(),
            invalidation: Invalidation::All,
            history_entry: entry.id,
        };
        cancel.check()?;
        self.history.truncate(self.cursor);
        self.history.push(Arc::new(entry));
        self.cursor += 1;
        self.page = page;
        self.revision = commit.revision;
        self.generation = generation;
        Ok(commit)
    }
    pub fn apply(&mut self, expected: Revision, edit: EditCommand) -> Result<Commit, CoreError> {
        self.check(expected)?;
        let page = apply_page(&self.page, edit, self.id, self.revision)?;
        self.publish(page, "Edit".into())
    }
    pub fn apply_bake(
        &mut self,
        prepared: PreparedMerge,
        cancel: &CancelToken,
    ) -> Result<Commit, CoreError> {
        self.check(prepared.revision)?;
        prepared.validate(self.id, self.revision, self.page.root.id(), cancel)?;
        let page = match prepared.action {
            BakeAction::Merge => {
                let _ids = self.page.root.sources.blobs().resources().cpu.reserve(
                    prepared
                        .layers
                        .len()
                        .checked_mul(std::mem::size_of::<LayerId>())
                        .ok_or(CoreError::SizeOverflow)?,
                )?;
                let layers = prepared.layers.clone();
                apply_page_cancel(
                    &self.page,
                    EditCommand::Merge {
                        layers,
                        rendered: prepared,
                    },
                    self.id,
                    self.revision,
                    cancel,
                    None,
                )?
            }
            BakeAction::RasterCopy => {
                let sources = Arc::new(
                    self.page
                        .root
                        .sources
                        .with_source_cancel(prepared.source_record().clone(), cancel)?,
                );
                let edit = EditCommand::InsertLayer {
                    parent: prepared.range.parent,
                    at: prepared.range.first + prepared.range.count,
                    layer: prepared.copy.clone(),
                };
                apply_page_cancel(
                    &self.page,
                    edit,
                    self.id,
                    self.revision,
                    cancel,
                    Some(sources),
                )?
            }
        };
        self.publish_cancel(page, "Bake".into(), cancel)
    }
    pub fn apply_selection(
        &mut self,
        prepared: impl std::borrow::Borrow<PreparedMask>,
        cancel: &CancelToken,
    ) -> Result<Commit, CoreError> {
        let prepared = prepared.borrow();
        self.check(prepared.revision())?;
        prepared.validate(self.id, self.revision, self.page.root.id(), cancel)?;
        let page = apply_page_cancel(
            &self.page,
            EditCommand::SetSelection {
                mask: prepared.mask().cloned(),
            },
            self.id,
            self.revision,
            cancel,
            Some(prepared.sources()),
        )?;
        self.publish_cancel(page, "Selection".into(), cancel)
    }
    pub fn apply_stroke(
        &mut self,
        mut prepared: PreparedStroke,
        cancel: &CancelToken,
    ) -> Result<Commit, CoreError> {
        self.check(prepared.revision())?;
        prepared.validate(self.id, self.revision, self.page.root.id(), cancel)?;
        let label = prepared.label();
        let page = apply_page_cancel(
            &self.page,
            EditCommand::PaintTiles {
                layer: prepared.target().layer,
                before: prepared.before(),
                patch: prepared.take_patch(),
            },
            self.id,
            self.revision,
            cancel,
            None,
        )?;
        // Prepared pins stay alive until the candidate and its archive own them.
        self.publish_cancel(page, label, cancel)
    }
    pub fn begin(&mut self, expected: Revision, label: String) -> Result<TransactionId, CoreError> {
        self.check(expected)?;
        validate_label(&label)?;
        let id = TransactionId::new();
        let reservation = self.page.root.sources.blobs().resources().cpu.reserve(
            label
                .capacity()
                .checked_add(512)
                .and_then(|n| n.checked_add(self.page.names.len().checked_mul(1024)?))
                .ok_or(CoreError::SizeOverflow)?,
        )?;
        self.transaction = Some(Transaction {
            id,
            label,
            page: self.page.clone(),
            preview: PreviewId::new(),
            _reservation: reservation,
        });
        Ok(id)
    }
    pub fn update(
        &mut self,
        tx: TransactionId,
        edit: EditCommand,
    ) -> Result<PreviewSnapshot, CoreError> {
        let current = self
            .transaction
            .as_ref()
            .filter(|t| t.id == tx)
            .ok_or(CoreError::TransactionConflict)?;
        let page = apply_page(&current.page, edit, self.id, self.revision)?;
        let preview = PreviewId::new();
        let snapshot = self.root_snapshot(&page.root);
        let current = self.transaction.as_mut().expect("transaction");
        current.page = page;
        current.preview = preview;
        Ok(PreviewSnapshot { preview, snapshot })
    }
    pub fn commit(&mut self, tx: TransactionId) -> Result<Commit, CoreError> {
        let t = self
            .transaction
            .as_ref()
            .filter(|t| t.id == tx)
            .ok_or(CoreError::TransactionConflict)?;
        let result = self.publish(t.page.clone(), t.label.clone())?;
        self.transaction = None;
        Ok(result)
    }
    pub fn abort(&mut self, tx: TransactionId) -> Result<(), CoreError> {
        if self.transaction.as_ref().is_none_or(|t| t.id != tx) {
            return Err(CoreError::TransactionConflict);
        }
        self.transaction = None;
        Ok(())
    }
    pub fn undo(&mut self) -> Result<Commit, CoreError> {
        self.check(self.revision)?;
        if self.cursor == 0 {
            return Err(CoreError::InvalidParameter("empty undo"));
        }
        let revision = self
            .revision
            .0
            .checked_add(1)
            .ok_or(CoreError::SizeOverflow)?;
        let page = self.history[self.cursor - 1].before.load()?;
        self.cursor -= 1;
        self.page = page;
        self.revision = Revision(revision);
        self.generation += 1;
        Ok(Commit {
            revision: self.revision,
            state: self.page.root.id(),
            invalidation: Invalidation::All,
            history_entry: self.history[self.cursor].id,
        })
    }
    pub fn redo(&mut self) -> Result<Commit, CoreError> {
        self.check(self.revision)?;
        if self.cursor == self.history.len() {
            return Err(CoreError::InvalidParameter("empty redo"));
        }
        let revision = self
            .revision
            .0
            .checked_add(1)
            .ok_or(CoreError::SizeOverflow)?;
        self.page = self.history[self.cursor].after.load()?;
        let id = self.history[self.cursor].id;
        self.cursor += 1;
        self.revision = Revision(revision);
        self.generation += 1;
        Ok(Commit {
            revision: self.revision,
            state: self.page.root.id(),
            invalidation: Invalidation::All,
            history_entry: id,
        })
    }
    pub fn name_snapshot(
        &mut self,
        expected: Revision,
        label: String,
    ) -> Result<SnapshotId, CoreError> {
        self.check(expected)?;
        validate_label(&label)?;
        if self.page.names.len() >= self.limits.snapshots {
            return Err(CoreError::ResourceLimit(LimitKind::Snapshots));
        }
        let id = SnapshotId::new();
        let mut page = self.page.clone();
        page.names.insert(
            id,
            Named {
                label: label.clone(),
                root: page.root.archive.clone(),
            },
        );
        self.publish(page, label)?;
        Ok(id)
    }
    pub fn restore_snapshot(
        &mut self,
        expected: Revision,
        id: SnapshotId,
    ) -> Result<Commit, CoreError> {
        self.check(expected)?;
        let mut page = self.page.clone();
        page.root = page
            .names
            .get(&id)
            .ok_or(CoreError::InvalidParameter("snapshot id"))?
            .root
            .load()?;
        self.publish(page, "Restore snapshot".into())
    }
    pub fn remove_snapshot(&mut self, id: SnapshotId) -> Result<(), CoreError> {
        self.check(self.revision)?;
        let mut page = self.page.clone();
        if page.names.remove(&id).is_none() {
            return Err(CoreError::InvalidParameter("snapshot id"));
        }
        self.publish(page, "Remove snapshot".into())?;
        Ok(())
    }
    pub fn install_source(&mut self, record: SourceRecord) -> Result<(), CoreError> {
        // Source staging does not change editable roots, revision, or history.
        let sources = Arc::new(self.page.root.archive.sources.with_source(record)?);
        self.page.root.sources = sources;
        Ok(())
    }
    pub fn project_hash(&self) -> Result<ContentHash, CoreError> {
        project_hash(
            PersistedPageRef {
                state: self.page.root.id(),
                names: PersistedNamesRef(&self.page.names),
            },
            &self.history,
            self.cursor,
            &self.page.root.sources.blobs().resources(),
        )
    }
    pub fn mark_saved(&mut self) -> Result<(), CoreError> {
        self.saved_document = self.page.root.id();
        self.saved_project = self.project_hash()?;
        Ok(())
    }
    pub fn document_dirty(&self) -> bool {
        self.saved_document != self.page.root.id()
    }
    pub fn project_dirty(&self) -> Result<bool, CoreError> {
        Ok(self.saved_project != self.project_hash()?)
    }
}
fn same_page(a: &ArchivedPage, b: &ArchivedPage) -> bool {
    a.root.id == b.root.id
        && a.names.len() == b.names.len()
        && a.names.iter().zip(&b.names).all(|((ai, an), (bi, bn))| {
            ai == bi && an.label == bn.label && an.root.id == bn.root.id
        })
}
fn restore_page(
    page: &ProjectPageIndex,
    sources: &Arc<SourceStore>,
    limits: HistoryLimits,
    roots: &mut BTreeMap<ContentHash, Arc<ArchivedRoot>>,
    names: &mut BTreeMap<SnapshotId, (String, StateId)>,
) -> Result<ArchivedPage, CoreError> {
    if page.names.len() > limits.snapshots {
        return Err(CoreError::ResourceLimit(LimitKind::Snapshots));
    }
    let root = restore_root(&page.root, sources, roots)?;
    let mut restored = BTreeMap::new();
    for (id, named) in &page.names {
        if !id.valid() {
            return Err(CoreError::InvalidGraph("snapshot identity"));
        }
        validate_label(&named.label)?;
        let root = restore_root(&named.root, sources, roots)?;
        if let Some((label, state)) = names.get(id) {
            if label != &named.label || *state != root.id {
                return Err(CoreError::InvalidGraph("snapshot identity reused"));
            }
        } else {
            names.insert(*id, (named.label.clone(), root.id));
        }
        restored.insert(
            *id,
            Named {
                label: named.label.clone(),
                root,
            },
        );
    }
    Ok(ArchivedPage {
        root,
        names: restored,
    })
}
fn restore_root(
    index: &ProjectRootIndex,
    sources: &Arc<SourceStore>,
    roots: &mut BTreeMap<ContentHash, Arc<ArchivedRoot>>,
) -> Result<Arc<ArchivedRoot>, CoreError> {
    if index.length == 0
        || index.length > 256 * 1024 * 1024
        || index.sources.len() > 10000
        || index.sources.windows(2).any(|p| p[0] >= p[1])
    {
        return Err(CoreError::InvalidGraph("project root bounds"));
    }
    if let Some(root) = roots.get(&index.blob) {
        if root.id != index.state
            || root.length != index.length
            || !root
                .sources
                .records()
                .map(SourceRecord::id)
                .eq(index.sources.iter().copied())
        {
            return Err(CoreError::InvalidGraph("conflicting project root"));
        }
        return Ok(root.clone());
    }
    let ids = index.sources.iter().copied().collect();
    let retained = Arc::new(sources.retain_sources(&ids)?);
    let provisional = Arc::new(ArchivedRoot {
        blob: index.blob,
        id: index.state,
        length: index.length,
        lease: retained.blobs().pin(&[index.blob])?,
        sources: retained,
    });
    let loaded = provisional.load()?;
    let bytes = canonical_bytes_in(&*loaded.state, &sources.blobs().resources())?;
    if ContentHash::digest(b"state-page-v1", &bytes) != index.blob || bytes.len() != index.length {
        return Err(CoreError::StorageFailure(StorageError::Corrupt));
    }
    let state = &loaded.state;
    let mut actual = std::collections::BTreeSet::new();
    for layer in state.layers.values() {
        match layer.kind {
            LayerKind::Raster { source, .. } => {
                actual.insert(source);
            }
            LayerKind::Text { fallback, .. } => {
                actual.insert(fallback);
            }
            _ => {}
        }
        if let Some(mask) = &layer.mask {
            actual.insert(mask.source);
        }
    }
    if let Some(mask) = &state.selection {
        actual.insert(mask.source);
    }
    if actual != ids {
        return Err(CoreError::InvalidGraph("project root sources"));
    }
    let blob_roots = state_blob_roots(state, index.blob, &sources.blobs().resources())?;
    let root = Arc::new(ArchivedRoot {
        blob: index.blob,
        id: index.state,
        length: index.length,
        sources: loaded.sources.clone(),
        lease: sources.blobs().pin(&blob_roots)?,
    });
    roots.insert(index.blob, root.clone());
    Ok(root)
}
fn state_blob_roots(
    state: &DocumentState,
    blob: ContentHash,
    resources: &limits::Resources,
) -> Result<limits::OwnedBuffer<ContentHash>, CoreError> {
    let capacity = state.layers.values().try_fold(7usize, |n, l| {
        n.checked_add(if let LayerKind::Raster { edits, .. } = &l.kind {
            edits.0.len()
        } else {
            0
        })
        .ok_or(CoreError::SizeOverflow)
    })?;
    let charge = resources
        .scratch
        .reserve(capacity.checked_mul(32).ok_or(CoreError::SizeOverflow)?)?;
    let mut roots = Vec::with_capacity(capacity);
    roots.push(blob);
    for layer in state.layers.values() {
        if let LayerKind::Raster { edits, .. } = &layer.kind {
            roots.extend(edits.0.values().copied());
        }
    }
    roots.extend(
        [
            state.profiles.input,
            state.profiles.output,
            state.profiles.proof,
            state.metadata.original_exif,
            state.metadata.original_iptc,
            state.metadata.original_xmp,
        ]
        .into_iter()
        .flatten(),
    );
    limits::OwnedBuffer::new(roots, charge)
}
fn validate_label(label: &str) -> Result<(), CoreError> {
    if label.is_empty() || label.len() > 256 {
        Err(CoreError::InvalidParameter("history label"))
    } else {
        Ok(())
    }
}
pub(crate) fn unlocked(s: &DocumentState, id: LayerId) -> Result<(), CoreError> {
    if s.layer(id)?.locked {
        return Err(CoreError::Locked(id));
    }
    for l in s.layers.values() {
        if let LayerKind::Group { children } = &l.kind {
            if children.contains(&id) {
                unlocked(s, l.id)?;
            }
        }
    }
    Ok(())
}
fn siblings_mut(
    s: &mut DocumentState,
    parent: Option<LayerId>,
) -> Result<&mut Vec<LayerId>, CoreError> {
    if let Some(p) = parent {
        unlocked(s, p)?;
        match &mut s
            .layers
            .get_mut(&p)
            .ok_or(CoreError::InvalidGraph("parent"))?
            .kind
        {
            LayerKind::Group { children } => Ok(children),
            _ => Err(CoreError::InvalidGraph("parent is not group")),
        }
    } else {
        Ok(&mut s.roots)
    }
}
fn parent_of(s: &DocumentState, id: LayerId) -> Option<LayerId> {
    s.layers.values().find_map(|l| match &l.kind {
        LayerKind::Group { children } if children.contains(&id) => Some(l.id),
        _ => None,
    })
}
fn apply_page(
    page: &Page,
    edit: EditCommand,
    document: DocumentId,
    revision: Revision,
) -> Result<Page, CoreError> {
    apply_page_cancel(
        page,
        edit,
        document,
        revision,
        &CancelToken::default(),
        None,
    )
}
fn apply_page_cancel(
    page: &Page,
    edit: EditCommand,
    document: DocumentId,
    revision: Revision,
    cancel: &CancelToken,
    admitted: Option<Arc<SourceStore>>,
) -> Result<Page, CoreError> {
    cancel.check()?;
    let sources = if let EditCommand::Merge { layers, rendered } = &edit {
        if rendered.revision != revision {
            return Err(CoreError::StalePreimage);
        }
        rendered.validate(document, revision, page.root.id(), cancel)?;
        if rendered.action != BakeAction::Merge || *layers != rendered.layers {
            return Err(CoreError::StalePreimage);
        }
        Arc::new(
            page.root
                .sources
                .with_source_cancel(rendered.source_record().clone(), cancel)?,
        )
    } else {
        admitted.unwrap_or_else(|| page.root.sources.clone())
    };
    let growth = if let EditCommand::PaintTiles { layer, patch, .. } = &edit {
        match &page.root.state.layer(*layer)?.kind {
            LayerKind::Raster { edits, .. } => DocumentState::overlay_growth(
                patch
                    .tiles
                    .keys()
                    .filter(|c| !edits.0.contains_key(c))
                    .count(),
            )?,
            _ => 0,
        }
    } else {
        0
    };
    let mut s = page
        .root
        .state
        .try_clone_with_growth(&page.root.sources.blobs().resources(), growth)?;
    match edit {
        EditCommand::InsertLayer { parent, at, layer } => {
            if s.layers.contains_key(&layer.id) {
                return Err(CoreError::InvalidGraph("duplicate layer"));
            }
            let ids = siblings_mut(&mut s, parent)?;
            if at > ids.len() {
                return Err(CoreError::InvalidParameter("layer position"));
            }
            ids.insert(at, layer.id);
            s.layers.insert(layer.id, *layer);
        }
        EditCommand::RemoveLayer { layer } => {
            unlocked(&s, layer)?;
            let parent = parent_of(&s, layer);
            siblings_mut(&mut s, parent)?.retain(|id| *id != layer);
            fn remove(s: &mut DocumentState, id: LayerId) -> Result<(), CoreError> {
                unlocked(s, id)?;
                if let LayerKind::Group { children } = &s.layer(id)?.kind {
                    for c in children.clone() {
                        remove(s, c)?;
                    }
                }
                s.layers.remove(&id);
                Ok(())
            }
            remove(&mut s, layer)?;
        }
        EditCommand::MoveLayer { layer, to } => {
            unlocked(&s, layer)?;
            let parent = parent_of(&s, layer);
            siblings_mut(&mut s, parent)?.retain(|id| *id != layer);
            let ids = siblings_mut(&mut s, to.parent)?;
            if to.at > ids.len() {
                return Err(CoreError::InvalidParameter("layer position"));
            }
            ids.insert(to.at, layer);
        }
        EditCommand::SetLayer { layer, patch } => {
            // Unlocking the selected layer is permitted; a locked ancestor still blocks edits.
            if let Some(parent) = parent_of(&s, layer) {
                unlocked(&s, parent)?;
            }
            if s.layer(layer)?.locked
                && !(patch.locked == Some(false)
                    && patch.name.is_none()
                    && patch.visible.is_none()
                    && patch.opacity.is_none()
                    && patch.blend.is_none()
                    && patch.transform.is_none()
                    && patch.mask.is_none()
                    && patch.clipped_to.is_none())
            {
                return Err(CoreError::Locked(layer));
            }
            let l = s
                .layers
                .get_mut(&layer)
                .ok_or(CoreError::InvalidGraph("layer"))?;
            if let Some(v) = patch.name {
                l.name = v;
            }
            if let Some(v) = patch.visible {
                l.visible = v;
            }
            if let Some(v) = patch.locked {
                l.locked = v;
            }
            if let Some(v) = patch.opacity {
                l.opacity = v;
            }
            if let Some(v) = patch.blend {
                l.blend = v;
            }
            if let Some(v) = patch.transform {
                l.transform = v;
            }
            if let Some(v) = patch.mask {
                l.mask = v;
            }
            if let Some(v) = patch.clipped_to {
                l.clipped_to = v;
            }
        }
        EditCommand::SetOperation {
            layer,
            at,
            operation,
        } => {
            unlocked(&s, layer)?;
            let l = s.layers.get_mut(&layer).expect("layer");
            let ops = match &mut l.kind {
                LayerKind::Raster { ops, .. } | LayerKind::Adjustment { ops } => ops,
                _ => return Err(CoreError::InvalidParameter("operation layer")),
            };
            if at > ops.len() {
                return Err(CoreError::InvalidParameter("operation position"));
            }
            if at == ops.len() {
                ops.push(operation);
            } else {
                ops[at] = operation;
            }
        }
        EditCommand::RemoveOperation { layer, at } => {
            unlocked(&s, layer)?;
            let l = s.layers.get_mut(&layer).expect("layer");
            let ops = match &mut l.kind {
                LayerKind::Raster { ops, .. } | LayerKind::Adjustment { ops } => ops,
                _ => return Err(CoreError::InvalidParameter("operation layer")),
            };
            if at >= ops.len() {
                return Err(CoreError::InvalidParameter("operation position"));
            }
            ops.remove(at);
        }
        EditCommand::SetSelection { mask } => s.selection = mask,
        EditCommand::PaintTiles {
            layer,
            before,
            patch,
        } => {
            unlocked(&s, layer)?;
            if patch.base != page.root.id() {
                return Err(CoreError::StalePreimage);
            }
            let l = s.layers.get_mut(&layer).expect("layer");
            if let LayerKind::Raster { edits, .. } = &mut l.kind {
                if before != edits.hash_in(&sources.blobs().resources())? {
                    return Err(CoreError::StalePreimage);
                }
                for (c, h) in patch.tiles {
                    cancel.check()?;
                    edits.0.insert(c, h);
                }
            } else {
                return Err(CoreError::InvalidParameter("paint layer"));
            }
        }
        EditCommand::SetText {
            layer: _,
            text: _,
            fallback: _,
        } => {
            return Err(CoreError::UnsupportedConfiguration(
                "text preparation required",
            ));
        }
        EditCommand::ApplyPreparedText { prepared } => {
            let BoundText {
                snapshot,
                layer,
                prepared,
            } = prepared;
            if snapshot.document != document
                || snapshot.revision != revision
                || snapshot.state_id != page.root.id()
            {
                return Err(CoreError::StalePreimage);
            }
            let text = prepared.spec;
            let fallback = prepared.fallback;
            unlocked(&s, layer)?;
            text.validate()?;
            let l = s.layers.get_mut(&layer).expect("layer");
            if !matches!(l.kind, LayerKind::Text { .. }) {
                return Err(CoreError::InvalidParameter("text layer"));
            }
            l.kind = LayerKind::Text {
                spec: text,
                fallback,
            };
        }
        EditCommand::SetCanvas { geometry } => match geometry {
            CanvasEdit::Transform { canvas, transform } => {
                canvas.validate()?;
                transform.validate_bounds(s.canvas.width, s.canvas.height)?;
                transform_canvas(&mut s, *transform.matrix())?;
                s.canvas = canvas;
            }
            CanvasEdit::Crop { canvas } => {
                canvas.validate()?;
                if canvas.width > s.canvas.width || canvas.height > s.canvas.height {
                    return Err(CoreError::InvalidParameter("crop bounds"));
                }
                s.canvas = canvas;
            }
            CanvasEdit::CropAt { canvas, x, y } => {
                canvas.validate()?;
                if x.checked_add(canvas.width)
                    .is_none_or(|v| v > s.canvas.width)
                    || y.checked_add(canvas.height)
                        .is_none_or(|v| v > s.canvas.height)
                {
                    return Err(CoreError::InvalidParameter("crop bounds"));
                }
                transform_canvas(
                    &mut s,
                    [1., 0., -(x as f64), 0., 1., -(y as f64), 0., 0., 1.],
                )?;
                s.canvas = canvas;
            }
            CanvasEdit::Rotate { quarter_turns } => {
                if quarter_turns > 3 {
                    return Err(CoreError::InvalidParameter("quarter turns"));
                }
                let w = s.canvas.width as f64;
                let h = s.canvas.height as f64;
                let matrix = match quarter_turns {
                    0 => *Homography::default().matrix(),
                    1 => [0., -1., h, 1., 0., 0., 0., 0., 1.],
                    2 => [-1., 0., w, 0., -1., h, 0., 0., 1.],
                    _ => [0., 1., 0., -1., 0., w, 0., 0., 1.],
                };
                transform_canvas(&mut s, matrix)?;
                if quarter_turns % 2 == 1 {
                    std::mem::swap(&mut s.canvas.width, &mut s.canvas.height);
                    std::mem::swap(&mut s.canvas.dpi_x, &mut s.canvas.dpi_y);
                }
            }
            CanvasEdit::Resize { canvas } => {
                canvas.validate()?;
                let sx = canvas.width as f64 / s.canvas.width as f64;
                let sy = canvas.height as f64 / s.canvas.height as f64;
                transform_canvas(&mut s, [sx, 0., 0., 0., sy, 0., 0., 0., 1.])?;
                s.canvas = canvas;
            }
        },
        EditCommand::Merge { layers, rendered } => {
            if rendered.document != document
                || rendered.revision != revision
                || rendered.base != page.root.id()
                || rendered.layers != layers
                || layers.is_empty()
            {
                return Err(CoreError::StalePreimage);
            }
            let parent = parent_of(&s, layers[0]);
            for id in &layers {
                descendants_unlocked(&s, *id, cancel)?;
                if parent_of(&s, *id) != parent {
                    return Err(CoreError::InvalidGraph("merge siblings"));
                }
            }
            let ids = siblings_mut(&mut s, parent)?;
            let start = ids
                .iter()
                .position(|id| *id == layers[0])
                .ok_or(CoreError::InvalidGraph("merge layers"))?;
            if ids.get(start..start + layers.len()) != Some(layers.as_slice()) {
                return Err(CoreError::InvalidGraph("consecutive merge"));
            }
            let mut replacement = Layer::raster("Merged".into(), rendered.source);
            replacement.transform = rendered.placement;
            ids.splice(start..start + layers.len(), [replacement.id]);
            fn remove(s: &mut DocumentState, id: LayerId) {
                if let Some(l) = s.layers.remove(&id) {
                    if let LayerKind::Group { children } = l.kind {
                        for c in children {
                            remove(s, c);
                        }
                    }
                }
            }
            for id in layers {
                remove(&mut s, id);
            }
            s.layers.insert(replacement.id, replacement);
        }
        EditCommand::SetMetadata { patch } => s.metadata = patch,
    }
    cancel.check()?;
    let root = Root::new_cancel(s, sources, cancel)?;
    cancel.check()?;
    Ok(Page {
        root,
        names: page.names.clone(),
    })
}
fn transform_canvas(s: &mut DocumentState, matrix: [f64; 9]) -> Result<(), CoreError> {
    for id in s.layers.keys() {
        unlocked(s, *id)?;
    }
    let transform = |h: Homography| {
        let mut product = [0.; 9];
        for row in 0..3 {
            for col in 0..3 {
                product[row * 3 + col] = (0..3)
                    .map(|k| matrix[row * 3 + k] * h.matrix()[k * 3 + col])
                    .sum();
            }
        }
        Homography::new(product)
    };
    for id in &s.roots {
        let layer = s.layers.get_mut(id).expect("root");
        if !matches!(layer.kind, LayerKind::Adjustment { .. }) {
            layer.transform = transform(layer.transform)?;
        }
    }
    if let Some(selection) = &mut s.selection {
        selection.mask_to_owner = transform(selection.mask_to_owner)?;
    }
    Ok(())
}

#[cfg(test)]
mod straighten_fill_tests {
    use super::*;

    #[test]
    fn straighten_fill_preserves_exact_dimensions_without_black_corners() {
        for (w, h) in [(1920u32, 1080u32), (1080, 1920), (1200, 1200), (4000, 3000)] {
            let current = CanvasSpec::new(w, h).unwrap();
            for deg in [-35.0_f64, -12.5, -3.2, 0.0, 2.7, 15.0, 45.0] {
                let edit = CanvasEdit::straighten_fill(&current, deg).unwrap();
                let CanvasEdit::Transform { canvas, transform } = edit else {
                    panic!("expected Transform edit");
                };
                assert_eq!(
                    (canvas.width, canvas.height),
                    (w, h),
                    "straighten_fill must never shrink canvas ({w}x{h} @ {deg}°)"
                );
                let matrix = transform.matrix();
                // Invert the 2x2 affine part and verify all 4 output corners lie inside [0, W] x [0, H]
                let det = matrix[0] * matrix[4] - matrix[1] * matrix[3];
                assert!(det.abs() > 1e-9);
                for [ox, oy] in [
                    [0., 0.],
                    [f64::from(w), 0.],
                    [f64::from(w), f64::from(h)],
                    [0., f64::from(h)],
                ] {
                    let rx = ox - matrix[2];
                    let ry = oy - matrix[5];
                    let ix = (matrix[4] * rx - matrix[1] * ry) / det;
                    let iy = (-matrix[3] * rx + matrix[0] * ry) / det;
                    assert!(
                        ix >= -1e-6 && ix <= f64::from(w) + 1e-6,
                        "corner x={ix} outside [0,{w}] at {deg}°"
                    );
                    assert!(
                        iy >= -1e-6 && iy <= f64::from(h) + 1e-6,
                        "corner y={iy} outside [0,{h}] at {deg}°"
                    );
                }
            }
        }
    }
}
