//! Frozen, bounded selection evaluation and sealed candidate ownership.
use crate::{render::SelectionTarget, storage::ScratchPages, *};
use std::{collections::VecDeque, io::Cursor, sync::Arc};

#[derive(Debug, Clone, Copy)]
pub enum SelectionCombine {
    Replace,
    Add,
    Subtract,
    Intersect,
}
#[derive(Debug, Clone, Copy)]
pub enum SelectionSampling {
    CurrentLayer(LayerId),
    Merged,
}
#[derive(Debug, Clone, Copy)]
pub enum SelectionShape<'a> {
    Rectangle {
        min: [f64; 2],
        max: [f64; 2],
    },
    Ellipse {
        min: [f64; 2],
        max: [f64; 2],
    },
    Polygon(&'a [[f64; 2]]),
    Contiguous {
        seed: [u32; 2],
        tolerance: f32,
        sampling: SelectionSampling,
    },
}
#[derive(Debug, Clone, Copy, Default)]
pub struct SelectionFinish {
    pub invert: bool,
    pub radius: i16,
    pub feather_sigma: f64,
}
#[derive(Debug, Clone, Copy)]
pub enum SelectionRequest<'a> {
    Clear,
    Shape {
        shape: SelectionShape<'a>,
        combine: SelectionCombine,
        finish: SelectionFinish,
    },
    Modify(SelectionFinish),
}
pub struct PreparedMask {
    snapshot: DocumentSnapshot,
    mask: Option<MaskRef>,
    extent: RectI,
    admitted: Arc<SourceStore>,
    lease: BlobLease,
    _reservation: limits::Reservation,
}
impl PreparedMask {
    pub fn mask(&self) -> Option<&MaskRef> {
        self.mask.as_ref()
    }
    pub fn extent(&self) -> RectI {
        self.extent
    }
    /// Read-only coverage from the admitted candidate. Reading never publishes
    /// sources or changes the captured document or its history.
    pub fn coverage_tile(
        &self,
        coord: TileCoord,
        cancel: &CancelToken,
    ) -> Result<Option<Arc<LinearTile>>, CoreError> {
        cancel.check()?;
        self.mask
            .as_ref()
            .map(|mask| self.admitted.tile(mask.source, coord, cancel))
            .transpose()
    }
    pub(crate) fn revision(&self) -> Revision {
        self.snapshot.revision
    }
    pub(crate) fn sources(&self) -> Arc<SourceStore> {
        self.admitted.clone()
    }
    pub(crate) fn validate(
        &self,
        document: DocumentId,
        revision: Revision,
        state: StateId,
        cancel: &CancelToken,
    ) -> Result<(), CoreError> {
        cancel.check()?;
        if revision != self.snapshot.revision {
            return Err(CoreError::RevisionConflict {
                expected: self.snapshot.revision,
                actual: revision,
            });
        }
        if document != self.snapshot.document || state != self.snapshot.state_id {
            return Err(CoreError::StalePreimage);
        }
        self.snapshot.validate()?;
        let c = self.snapshot.state.canvas();
        if self.extent
            != (RectI {
                x: 0,
                y: 0,
                width: c.width,
                height: c.height,
            })
        {
            return Err(CoreError::StalePreimage);
        }
        if let Some(m) = &self.mask {
            let r = self.admitted.record(m.source)?;
            if !m.enabled
                || m.mask_to_owner != Homography::default()
                || r.channels() != 1
                || r.width() != c.width
                || r.height() != c.height
            {
                return Err(CoreError::StalePreimage);
            }
            for root in r.blob_roots() {
                cancel.check()?;
                if self.lease.roots().binary_search(&root).is_err() {
                    return Err(CoreError::StalePreimage);
                }
            }
        }
        Ok(())
    }
}

struct Plane {
    pages: ScratchPages,
    width: u32,
    height: u32,
}
impl Plane {
    fn new(store: &MemoryBlobStore, width: u32, height: u32) -> Result<Self, CoreError> {
        let bytes = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or(CoreError::SizeOverflow)?;
        Ok(Self {
            pages: store.scratch_pages(bytes)?,
            width,
            height,
        })
    }
    fn get(&mut self, x: i64, y: i64, cancel: &CancelToken) -> Result<f32, CoreError> {
        if x < 0 || y < 0 || x >= self.width as i64 || y >= self.height as i64 {
            return Ok(0.);
        }
        Ok(f32::from_le_bytes(self.pages.read(
            ((y as usize) * self.width as usize + x as usize) * 4,
            cancel,
        )?))
    }
    fn put(&mut self, x: u32, y: u32, value: f32, cancel: &CancelToken) -> Result<(), CoreError> {
        self.pages.write(
            (y as usize * self.width as usize + x as usize) * 4,
            &value.clamp(0., 1.).to_le_bytes(),
            cancel,
        )
    }
}

// Page links occupy the upper 32 bits of the final queue entry. Canvas indices
// fit in 30 bits. Consumed pages form an on-disk free list, with no page directory.
struct Frontier {
    pages: ScratchPages,
    head: usize,
    tail: usize,
    read: usize,
    written: usize,
    allocated: usize,
    free: Option<usize>,
    count: usize,
}
impl Frontier {
    fn new(store: &MemoryBlobStore, n: usize) -> Result<Self, CoreError> {
        Ok(Self {
            pages: store.scratch_pages(n.checked_mul(8).ok_or(CoreError::SizeOverflow)?)?,
            head: 0,
            tail: 0,
            read: 0,
            written: 0,
            allocated: 1,
            free: None,
            count: 0,
        })
    }
    fn push(&mut self, value: u32, cancel: &CancelToken) -> Result<(), CoreError> {
        if self.count == 0 {
            self.head = self.tail;
            self.read = 0;
            self.written = 0;
        }
        if self.written == 8192 {
            let next = if let Some(free) = self.free {
                let link = u64::from_le_bytes(self.pages.read(free * 65536, cancel)?) >> 32;
                self.free = (link != 0).then(|| link as usize - 1);
                free
            } else {
                let p = self.allocated;
                self.allocated += 1;
                p
            };
            let at = self.tail * 65536 + 65528;
            let last = u64::from_le_bytes(self.pages.read(at, cancel)?) & 0xffff_ffff;
            self.pages.write(
                at,
                &(last | ((next as u64 + 1) << 32)).to_le_bytes(),
                cancel,
            )?;
            self.tail = next;
            self.written = 0;
        }
        self.pages.write(
            self.tail * 65536 + self.written * 8,
            &(value as u64).to_le_bytes(),
            cancel,
        )?;
        self.written += 1;
        self.count += 1;
        Ok(())
    }
    fn pop(&mut self, cancel: &CancelToken) -> Result<Option<u32>, CoreError> {
        if self.count == 0 {
            return Ok(None);
        }
        let value = u64::from_le_bytes(self.pages.read(self.head * 65536 + self.read * 8, cancel)?);
        self.read += 1;
        self.count -= 1;
        if self.read == 8192 && self.head != self.tail {
            let old = self.head;
            self.head = (value >> 32) as usize - 1;
            self.read = 0;
            let link = self.free.map_or(0, |p| p as u64 + 1) << 32;
            self.pages.write(old * 65536, &link.to_le_bytes(), cancel)?;
            self.free = Some(old);
        }
        Ok(Some(value as u32))
    }
}

struct Samples<'a> {
    snapshot: &'a DocumentSnapshot,
    renderer: &'a Renderer,
    target: SelectionTarget,
    tiles: VecDeque<(TileCoord, Arc<LinearTile>)>,
    _reservation: limits::Reservation,
}
impl<'a> Samples<'a> {
    fn new(
        snapshot: &'a DocumentSnapshot,
        renderer: &'a Renderer,
        target: SelectionTarget,
    ) -> Result<Self, CoreError> {
        // Reject unsupported/missing current targets even if the seed would
        // otherwise never cause a tile to be sampled.
        if let SelectionTarget::Current(id) = target {
            if matches!(snapshot.state.layer(id)?.kind, LayerKind::Adjustment { .. }) {
                return Err(CoreError::UnsupportedConfiguration(
                    "current adjustment selection",
                ));
            }
        }
        let reservation = snapshot.sources.blobs().resources().cpu.reserve(4096)?;
        Ok(Self {
            snapshot,
            renderer,
            target,
            tiles: VecDeque::with_capacity(8),
            _reservation: reservation,
        })
    }
    fn tile(
        &mut self,
        coord: TileCoord,
        cancel: &CancelToken,
    ) -> Result<Arc<LinearTile>, CoreError> {
        if let Some(i) = self.tiles.iter().position(|(c, _)| *c == coord) {
            let entry = self.tiles.remove(i).expect("cached");
            let tile = entry.1.clone();
            self.tiles.push_back(entry);
            return Ok(tile);
        }
        if self.tiles.len() == 8 {
            self.tiles.pop_front();
        }
        let tile = self
            .renderer
            .selection_tile(self.snapshot, self.target, coord, cancel)?;
        self.tiles.push_back((coord, tile.clone()));
        Ok(tile)
    }
    fn colour(&mut self, x: u32, y: u32, cancel: &CancelToken) -> Result<[f64; 4], CoreError> {
        let tile = self.tile(
            TileCoord {
                x: x / 256,
                y: y / 256,
                mip: 0,
            },
            cancel,
        )?;
        let p = tile.sample(x % 256, y % 256);
        let d = from_working([p[0], p[1], p[2]], RgbSpace::Srgb);
        Ok([
            d[0].clamp(0., 1.) as f64,
            d[1].clamp(0., 1.) as f64,
            d[2].clamp(0., 1.) as f64,
            p[3].clamp(0., 1.) as f64,
        ])
    }
}

fn validate_shape(
    shape: SelectionShape<'_>,
    width: u32,
    height: u32,
    cancel: &CancelToken,
) -> Result<(), CoreError> {
    let point = |p: [f64; 2]| {
        if p.iter().all(|v| v.is_finite() && v.abs() <= 1e7) {
            Ok(())
        } else {
            Err(CoreError::InvalidParameter("selection coordinates"))
        }
    };
    match shape {
        SelectionShape::Rectangle { min, max } | SelectionShape::Ellipse { min, max } => {
            point(min)?;
            point(max)?;
            if min[0] > max[0] || min[1] > max[1] {
                return Err(CoreError::InvalidParameter("selection bounds"));
            }
        }
        SelectionShape::Polygon(points) => {
            for p in points {
                cancel.check()?;
                point(*p)?;
            }
        }
        SelectionShape::Contiguous {
            seed, tolerance, ..
        } => {
            if seed[0] >= width
                || seed[1] >= height
                || !tolerance.is_finite()
                || !(0. ..=1.).contains(&tolerance)
            {
                return Err(CoreError::InvalidParameter("selection flood"));
            }
        }
    }
    Ok(())
}
fn coverage(
    shape: SelectionShape<'_>,
    x: u32,
    y: u32,
    cancel: &CancelToken,
) -> Result<f32, CoreError> {
    let mut count = 0;
    for j in 0..4 {
        for i in 0..4 {
            let px = x as f64 + (2 * i + 1) as f64 / 8.;
            let py = y as f64 + (2 * j + 1) as f64 / 8.;
            let inside = match shape {
                SelectionShape::Rectangle { min, max } => {
                    px >= min[0] && px < max[0] && py >= min[1] && py < max[1]
                }
                SelectionShape::Ellipse { min, max } => {
                    if min[0] == max[0] || min[1] == max[1] {
                        false
                    } else {
                        let dx = (2. * px - min[0] - max[0]) / (max[0] - min[0]);
                        let dy = (2. * py - min[1] - max[1]) / (max[1] - min[1]);
                        dx * dx + dy * dy <= 1.
                    }
                }
                SelectionShape::Polygon(points) => {
                    let mut inside = false;
                    if points.len() >= 3 {
                        let mut a = points[points.len() - 1];
                        for (n, &b) in points.iter().enumerate() {
                            if n % 128 == 0 {
                                cancel.check()?;
                            }
                            if (a[1] <= py && py < b[1]) || (b[1] <= py && py < a[1]) {
                                let cross = a[0] + (py - a[1]) * (b[0] - a[0]) / (b[1] - a[1]);
                                if cross > px {
                                    inside = !inside;
                                }
                            }
                            a = b;
                        }
                    }
                    inside
                }
                SelectionShape::Contiguous { .. } => unreachable!(),
            };
            count += u32::from(inside);
        }
    }
    Ok(count as f32 / 16.)
}
fn flood(
    plane: &mut Plane,
    seed: [u32; 2],
    tolerance: f32,
    samples: &mut Samples<'_>,
    store: &MemoryBlobStore,
    cancel: &CancelToken,
) -> Result<(), CoreError> {
    let n = plane.width as usize * plane.height as usize;
    let mut visited = store.scratch_pages(n.div_ceil(8))?;
    let mut queue = Frontier::new(store, n)?;
    let original = samples.colour(seed[0], seed[1], cancel)?;
    let index = seed[1] * plane.width + seed[0];
    visited.write(index as usize / 8, &[1 << (index % 8)], cancel)?;
    queue.push(index, cancel)?;
    let width = plane.width;
    let mut examine = |x: u32, y: u32| -> Result<bool, CoreError> {
        let at = y as usize * width as usize + x as usize;
        let byte = visited.read::<1>(at / 8, cancel)?[0];
        let bit = 1 << (at % 8);
        if byte & bit != 0 {
            return Ok(false);
        }
        visited.write(at / 8, &[byte | bit], cancel)?;
        let candidate = samples.colour(x, y, cancel)?;
        let distance = candidate
            .into_iter()
            .zip(original)
            .map(|(a, b)| (a - b) * (a - b))
            .sum::<f64>()
            / 4.;
        Ok(distance.sqrt() <= tolerance as f64)
    };
    while let Some(index) = queue.pop(cancel)? {
        let (x, y) = (index % plane.width, index / plane.width);
        // Extend an accepted seed along its row before scheduling vertical
        // neighbors. This is the same four-connected fixed-seed traversal,
        // while emitting consecutive scalar writes rather than diagonal IO.
        let (mut left, mut right) = (x, x);
        while left > 0 && examine(left - 1, y)? {
            left -= 1;
        }
        while right + 1 < width && examine(right + 1, y)? {
            right += 1;
        }
        for nx in left..=right {
            plane.put(nx, y, 1., cancel)?;
        }
        for ny in [y as i64 - 1, y as i64 + 1] {
            if ny < 0 || ny >= plane.height as i64 {
                continue;
            }
            for nx in left..=right {
                if examine(nx, ny as u32)? {
                    queue.push(ny as u32 * width + nx, cancel)?;
                }
            }
        }
    }
    Ok(())
}

fn morphology(
    input: &mut Plane,
    output: &mut Plane,
    radius: i16,
    cancel: &CancelToken,
) -> Result<(), CoreError> {
    let r = i64::from(radius).abs();
    let grow = radius > 0;
    // Only a bounded row block and monotonic halo queue are resident.
    let mut deque: VecDeque<(i64, f32)> = VecDeque::with_capacity(1282);
    for y in 0..input.height {
        for x0 in (0..input.width).step_by(256) {
            let width = (input.width - x0).min(256) as usize;
            let mut values = [if grow { 0f32 } else { 1f32 }; 256];
            for dy in -r..=r {
                cancel.check()?;
                let dx = ((r * r - dy * dy) as f64).sqrt().floor() as i64;
                deque.clear();
                for px in x0 as i64 - dx..x0 as i64 + width as i64 + dx {
                    if px & 63 == 0 {
                        cancel.check()?;
                    }
                    let value = input.get(px, y as i64 + dy, cancel)?;
                    while deque
                        .back()
                        .is_some_and(|(_, v)| if grow { *v <= value } else { *v >= value })
                    {
                        deque.pop_back();
                    }
                    deque.push_back((px, value));
                    let center = px - dx;
                    while deque.front().is_some_and(|(p, _)| *p < center - dx) {
                        deque.pop_front();
                    }
                    if center >= x0 as i64 {
                        let at = (center - x0 as i64) as usize;
                        let v = deque.front().expect("window").1;
                        values[at] = if grow {
                            values[at].max(v)
                        } else {
                            values[at].min(v)
                        };
                    }
                }
            }
            for (i, value) in values[..width].iter().enumerate() {
                output.put(x0 + i as u32, y, *value, cancel)?;
            }
        }
    }
    Ok(())
}
fn gaussian(
    input: &mut Plane,
    output: &mut Plane,
    weights: &[f64],
    horizontal: bool,
    cancel: &CancelToken,
) -> Result<(), CoreError> {
    let r = (weights.len() / 2) as i64;
    for y in 0..input.height {
        for x0 in (0..input.width).step_by(256) {
            let width = (input.width - x0).min(256) as usize;
            let mut sums = [0f64; 256];
            if horizontal {
                let mut row = [0f32; 1024];
                let count = width + 2 * r as usize;
                for (i, v) in row[..count].iter_mut().enumerate() {
                    *v = input.get(x0 as i64 + i as i64 - r, y as i64, cancel)?;
                }
                for (i, sum) in sums[..width].iter_mut().enumerate() {
                    cancel.check()?;
                    for (j, weight) in weights.iter().enumerate() {
                        *sum += row[i + j] as f64 * weight;
                    }
                }
            } else {
                for (j, weight) in weights.iter().enumerate() {
                    cancel.check()?;
                    for (i, sum) in sums[..width].iter_mut().enumerate() {
                        *sum += input.get(x0 as i64 + i as i64, y as i64 + j as i64 - r, cancel)?
                            as f64
                            * weight;
                    }
                }
            }
            for (i, sum) in sums[..width].iter().enumerate() {
                output.put(x0 + i as u32, y, *sum as f32, cancel)?;
            }
        }
    }
    Ok(())
}

pub fn prepare_selection(
    snapshot: &DocumentSnapshot,
    request: SelectionRequest<'_>,
    renderer: &Renderer,
    scratch_store: &MemoryBlobStore,
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<PreparedMask, CoreError> {
    cancel.check()?;
    snapshot.validate()?;
    let resources = snapshot.sources.blobs().resources();
    for other in [
        scratch_store.resources(),
        renderer.resources(),
        limits.resources().clone(),
    ] {
        if !resources.cpu.same_root(&other.cpu) || !resources.scratch.same_root(&other.scratch) {
            return Err(CoreError::InvalidParameter("selection accounting roots"));
        }
    }
    let c = snapshot.state.canvas();
    limits.check_dimensions(c.width, c.height)?;
    let extent = RectI {
        x: 0,
        y: 0,
        width: c.width,
        height: c.height,
    };
    let reservation = resources.cpu.reserve(4096)?;
    if matches!(request, SelectionRequest::Clear) {
        return Ok(PreparedMask {
            snapshot: snapshot.clone(),
            mask: None,
            extent,
            admitted: snapshot.sources.clone(),
            lease: snapshot._lease.clone(),
            _reservation: reservation,
        });
    }
    let (shape, combine, finish) = match request {
        SelectionRequest::Shape {
            shape,
            combine,
            finish,
        } => {
            validate_shape(shape, c.width, c.height, cancel)?;
            (Some(shape), combine, finish)
        }
        SelectionRequest::Modify(finish) => (None, SelectionCombine::Replace, finish),
        SelectionRequest::Clear => unreachable!(),
    };
    if !(-512..=512).contains(&finish.radius)
        || !finish.feather_sigma.is_finite()
        || !(0. ..=128.).contains(&finish.feather_sigma)
    {
        return Err(CoreError::InvalidParameter("selection finish"));
    }
    limits.check_buffer(65536)?;
    // Bounded filter windows, queue nodes and stack row blocks are admitted.
    let _work = resources.cpu.reserve(65536)?;
    let _work_scratch = resources.scratch.reserve(65536)?;
    let mut plane = Plane::new(scratch_store, c.width, c.height)?;
    if let Some(SelectionShape::Contiguous {
        seed,
        tolerance,
        sampling,
    }) = shape
    {
        let target = match sampling {
            SelectionSampling::Merged => SelectionTarget::Merged,
            SelectionSampling::CurrentLayer(id) => SelectionTarget::Current(id),
        };
        let mut samples = Samples::new(snapshot, renderer, target)?;
        flood(
            &mut plane,
            seed,
            tolerance,
            &mut samples,
            scratch_store,
            cancel,
        )?;
    }
    let mut prior = if snapshot.state.selection.as_ref().is_some_and(|m| m.enabled)
        && (shape.is_none() || !matches!(combine, SelectionCombine::Replace))
    {
        Some(Samples::new(snapshot, renderer, SelectionTarget::Prior)?)
    } else {
        None
    };
    for ty in 0..c.height.div_ceil(256) {
        for tx in 0..c.width.div_ceil(256) {
            cancel.check()?;
            let tile = prior
                .as_mut()
                .map(|p| {
                    p.tile(
                        TileCoord {
                            x: tx,
                            y: ty,
                            mip: 0,
                        },
                        cancel,
                    )
                })
                .transpose()?;
            for y in ty * 256..((ty + 1) * 256).min(c.height) {
                cancel.check()?;
                for x in tx * 256..((tx + 1) * 256).min(c.width) {
                    let a = tile.as_ref().map_or(0., |t| t.sample(x % 256, y % 256)[0]);
                    let b = match shape {
                        None => a,
                        Some(SelectionShape::Contiguous { .. }) => {
                            plane.get(x as i64, y as i64, cancel)?
                        }
                        Some(shape) => coverage(shape, x, y, cancel)?,
                    };
                    let v = match combine {
                        SelectionCombine::Replace => b,
                        SelectionCombine::Add => a.max(b),
                        SelectionCombine::Subtract => (a - b).max(0.),
                        SelectionCombine::Intersect => a.min(b),
                    };
                    plane.put(x, y, if finish.invert { 1. - v } else { v }, cancel)?;
                }
            }
        }
    }
    drop(prior);
    if finish.radius != 0 || finish.feather_sigma != 0. {
        let mut other = Plane::new(scratch_store, c.width, c.height)?;
        if finish.radius != 0 {
            morphology(&mut plane, &mut other, finish.radius, cancel)?;
            std::mem::swap(&mut plane, &mut other);
        }
        if finish.feather_sigma != 0. {
            let r = (3. * finish.feather_sigma).ceil() as i32;
            let mut weights: Vec<f64> = (-r..=r)
                .map(|d| {
                    let normalized = d as f64 / finish.feather_sigma;
                    (-0.5 * normalized * normalized).exp()
                })
                .collect();
            let total: f64 = weights.iter().sum();
            for w in &mut weights {
                *w /= total;
            }
            gaussian(&mut plane, &mut other, &weights, true, cancel)?;
            gaussian(&mut other, &mut plane, &weights, false, cancel)?;
        }
    }
    let count = c.width.div_ceil(256) as usize * c.height.div_ceil(256) as usize;
    let _metadata = resources.cpu.reserve(
        count
            .checked_mul(2048)
            .and_then(|n| n.checked_add(4096))
            .ok_or(CoreError::SizeOverflow)?,
    )?;
    limits.check_buffer(262160)?;
    let _encoding = resources.scratch.reserve(262160)?;
    let blobs = snapshot.sources.blobs();
    let mut entries = Vec::with_capacity(count);
    let mut pins = Vec::with_capacity(count);
    for y in 0..c.height.div_ceil(256) {
        for x in 0..c.width.div_ceil(256) {
            cancel.check()?;
            let coord = TileCoord { x, y, mip: 0 };
            let width = (c.width - x * 256).min(256);
            let height = (c.height - y * 256).min(256);
            let tile = LinearTile::mask_rows(
                width,
                height,
                |px, py| plane.get((x * 256 + px) as i64, (y * 256 + py) as i64, cancel),
                resources.cpu.reserve(262144)?,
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
                width: width as u16,
                height: height as u16,
                channels: 1,
                byte_length: bytes.len() as u32,
            });
        }
    }
    let record = SourceRecord::new_in(
        None,
        c.width,
        c.height,
        1,
        entries,
        "Core C7 selection".into(),
        &resources,
        cancel,
    )?;
    let source = record.id();
    let lease = blobs.pin(&record.roots())?;
    let admitted = Arc::new(snapshot.sources.with_source_cancel(record, cancel)?);
    cancel.check()?;
    Ok(PreparedMask {
        snapshot: snapshot.clone(),
        mask: Some(MaskRef {
            source,
            mask_to_owner: Homography::default(),
            enabled: true,
        }),
        extent,
        admitted,
        lease,
        _reservation: reservation,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn frontier_recycles_consumed_pages_and_managed_quota_is_released() {
        let s = MemoryBlobStore::spill(std::path::Path::new("/tmp"), 262144, 262144).unwrap();
        let cancel = CancelToken::default();
        {
            let mut q = Frontier::new(&s, 32768).unwrap();
            for i in 0..16384 {
                q.push(i, &cancel).unwrap();
            }
            assert_eq!(s.spill_bytes(), 131072);
            for i in 0..8192 {
                assert_eq!(q.pop(&cancel).unwrap(), Some(i));
            }
            for i in 16384..24576 {
                q.push(i, &cancel).unwrap();
            }
            assert_eq!(s.spill_bytes(), 131072);
            for i in 8192..24576 {
                assert_eq!(q.pop(&cancel).unwrap(), Some(i));
            }
            assert_eq!(q.pop(&cancel).unwrap(), None);
            for i in 0..100 {
                q.push(i, &cancel).unwrap();
            }
            for i in 0..100 {
                assert_eq!(q.pop(&cancel).unwrap(), Some(i));
            }
        }
        assert_eq!(s.spill_bytes(), 0);
        assert_eq!(s.resident_bytes(), 0);
        assert_eq!(
            std::fs::read_dir(s.directory().unwrap()).unwrap().count(),
            0
        );
    }
}
