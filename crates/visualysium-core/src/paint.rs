//! Deterministic raster edits prepared against a sealed, frozen document.
use crate::{
    ops::{spatial, Sampling},
    render::SelectionTarget,
    storage::ScratchPages,
    *,
};
use std::{collections::BTreeMap, collections::VecDeque, io::Cursor, sync::Arc};

#[derive(Debug, Clone, Copy)]
pub struct PaintTarget {
    pub layer: LayerId,
    pub source: SourceId,
}
#[derive(Debug, Clone, Copy)]
pub struct PathSample {
    pub document: [f64; 2],
    pub pressure: f64,
}
#[derive(Debug, Clone, Copy)]
pub struct PressureKnot {
    pub pressure: f64,
    pub value: f64,
}
#[derive(Debug, Clone, Copy)]
pub struct BrushTip<'a> {
    pub radius: f64,
    pub hardness: f64,
    pub opacity: f64,
    pub flow: f64,
    pub radius_curve: &'a [PressureKnot],
    pub opacity_curve: &'a [PressureKnot],
}
#[derive(Debug, Clone, Copy)]
pub enum CloneSampling {
    CurrentLayerRaw { layer: LayerId, source: SourceId },
    MergedAppearanceToRaw,
}
#[derive(Debug, Clone, Copy)]
pub enum GradientKind {
    Linear,
    Radial,
}
#[derive(Debug, Clone, Copy)]
pub enum GradientExtend {
    Clamp,
    Repeat,
}
#[derive(Debug, Clone, Copy)]
pub struct GradientStop {
    pub at: f64,
    pub rgba: [f64; 4],
}
#[derive(Debug, Clone, Copy)]
pub enum PaintInput<'a> {
    Brush {
        path: &'a [PathSample],
        tip: BrushTip<'a>,
        rgb: [f64; 3],
    },
    Eraser {
        path: &'a [PathSample],
        tip: BrushTip<'a>,
    },
    Clone {
        path: &'a [PathSample],
        tip: BrushTip<'a>,
        sampling: CloneSampling,
        offset_document: [f64; 2],
        aligned: bool,
    },
    Gradient {
        kind: GradientKind,
        start: [f64; 2],
        end: [f64; 2],
        stops: &'a [GradientStop],
        extend: GradientExtend,
        opacity: f64,
    },
}
#[derive(Debug, Clone, Copy)]
pub struct StrokeSpec<'a> {
    pub target: PaintTarget,
    pub input: PaintInput<'a>,
    pub seed: u64,
}

// Records are padded to powers of two so no typed read crosses a scratch page.
#[derive(Clone, Copy)]
struct Array {
    start: usize,
    count: usize,
    stride: usize,
}
impl Array {
    fn allocate(cursor: &mut usize, count: usize, stride: usize) -> Result<Self, CoreError> {
        let start = *cursor;
        *cursor = cursor
            .checked_add(count.checked_mul(stride).ok_or(CoreError::SizeOverflow)?)
            .ok_or(CoreError::SizeOverflow)?;
        Ok(Self {
            start,
            count,
            stride,
        })
    }
    fn get<const N: usize>(
        self,
        pages: &mut ScratchPages,
        index: usize,
        cancel: &CancelToken,
    ) -> Result<[f64; N], CoreError> {
        let mut out = [0.; N];
        for (k, v) in out.iter_mut().enumerate() {
            *v = f64::from_le_bytes(pages.read(self.start + index * self.stride + k * 8, cancel)?);
        }
        Ok(out)
    }
    fn put(
        self,
        pages: &mut ScratchPages,
        index: usize,
        values: &[f64],
        cancel: &CancelToken,
    ) -> Result<(), CoreError> {
        for (k, v) in values.iter().enumerate() {
            pages.write(
                self.start + index * self.stride + k * 8,
                &v.to_le_bytes(),
                cancel,
            )?;
        }
        Ok(())
    }
}
#[derive(Clone, Copy)]
enum DabKind {
    Brush([f64; 3]),
    Eraser,
    Clone(CloneSampling, [f64; 2], bool),
}
#[derive(Clone, Copy)]
enum RecipeKind {
    Dabs {
        kind: DabKind,
        path: Array,
        radius: f64,
        hardness: f64,
        opacity_flow: f64,
        radius_curve: Array,
        opacity_curve: Array,
    },
    Gradient {
        kind: GradientKind,
        start: [f64; 2],
        end: [f64; 2],
        stops: Array,
        extend: GradientExtend,
        opacity: f64,
    },
}
struct Recipe {
    pages: ScratchPages,
    kind: RecipeKind,
    seed: u64,
}
/// Owns the frozen preimage, normalized recipe, authenticated output and quota.
/// It can only be constructed by `prepare_stroke` and is consumed by apply.
pub struct PreparedStroke {
    snapshot: DocumentSnapshot,
    target: PaintTarget,
    before: ContentHash,
    bounds: Option<RectI>,
    patch: TilePatch,
    lease: BlobLease,
    recipe: Recipe,
    _reservation: limits::Reservation,
}
impl PreparedStroke {
    pub fn bounds(&self) -> Option<RectI> {
        self.bounds
    }
    pub(crate) fn revision(&self) -> Revision {
        self.snapshot.revision
    }
    pub(crate) fn target(&self) -> PaintTarget {
        self.target
    }
    pub(crate) fn before(&self) -> ContentHash {
        self.before
    }
    pub(crate) fn take_patch(&mut self) -> TilePatch {
        TilePatch {
            base: self.patch.base,
            tiles: std::mem::take(&mut self.patch.tiles),
        }
    }
    pub(crate) fn label(&self) -> String {
        match self.recipe.kind {
            RecipeKind::Dabs {
                kind: DabKind::Clone(mode, offset, aligned),
                ..
            } => {
                let mode = match mode {
                    CloneSampling::CurrentLayerRaw { .. } => "CurrentLayerRaw",
                    CloneSampling::MergedAppearanceToRaw => "MergedAppearanceToRaw",
                };
                format!(
                    "Clone {mode} offset={offset:?} aligned={aligned} seed={}",
                    self.recipe.seed
                )
            }
            RecipeKind::Dabs {
                kind: DabKind::Eraser,
                ..
            } => format!("Erase seed={}", self.recipe.seed),
            RecipeKind::Dabs { .. } => format!("Paint seed={}", self.recipe.seed),
            RecipeKind::Gradient { .. } => format!("Gradient seed={}", self.recipe.seed),
        }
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
        if document != self.snapshot.document
            || state != self.snapshot.state_id
            || self.patch.base != state
        {
            return Err(CoreError::StalePreimage);
        }
        self.snapshot.validate()?;
        let (_, before, _) = raster(&self.snapshot, self.target, true)?;
        if before != self.before {
            return Err(CoreError::StalePreimage);
        }
        for (coord, hash) in &self.patch.tiles {
            cancel.check()?;
            if self.lease.roots().binary_search(hash).is_err() {
                return Err(CoreError::StalePreimage);
            }
            self.snapshot
                .sources
                .validate_tile(self.target.source, *coord, *hash)?;
        }
        Ok(())
    }
}
fn point(p: [f64; 2]) -> Result<(), CoreError> {
    if p.iter().all(|v| v.is_finite() && v.abs() <= 1e7) {
        Ok(())
    } else {
        Err(CoreError::InvalidParameter(
            "paint document coordinates/offset",
        ))
    }
}
fn unit(v: f64) -> bool {
    v.is_finite() && (0. ..=1.).contains(&v)
}
fn curve(knots: &[PressureKnot], cancel: &CancelToken) -> Result<(), CoreError> {
    if knots.len() < 2 || knots[0].pressure != 0. || knots[knots.len() - 1].pressure != 1. {
        return Err(CoreError::InvalidParameter("paint pressure curve"));
    }
    for (i, k) in knots.iter().enumerate() {
        if i % 128 == 0 {
            cancel.check()?;
        }
        if !unit(k.pressure) || !unit(k.value) || (i > 0 && knots[i - 1].pressure >= k.pressure) {
            return Err(CoreError::InvalidParameter("paint pressure curve"));
        }
    }
    Ok(())
}
fn composed(state: &DocumentState, id: LayerId) -> Result<Homography, CoreError> {
    let mut h = state.layer(id)?.transform;
    let mut current = id;
    while let Some(parent) = state.layers.values().find(|l| {
        matches!(
            &l.kind, LayerKind::Group { children } if children.contains(&current)
        )
    }) {
        h = parent.transform.compose(h)?;
        current = parent.id;
    }
    Ok(h)
}
fn raster(
    snapshot: &DocumentSnapshot,
    target: PaintTarget,
    editing: bool,
) -> Result<(Homography, ContentHash, [u32; 2]), CoreError> {
    if editing {
        history::unlocked(&snapshot.state, target.layer)?;
    }
    let layer = snapshot.state.layer(target.layer)?;
    let LayerKind::Raster { source, edits, .. } = &layer.kind else {
        return Err(CoreError::InvalidParameter(
            "paint target/source: choose or rasterize a raster layer",
        ));
    };
    if *source != target.source {
        return Err(CoreError::StalePreimage);
    }
    let r = snapshot.sources.record(*source)?;
    if r.channels() != 4 {
        return Err(CoreError::InvalidParameter(
            "paint requires four-channel raster",
        ));
    }
    let h = composed(&snapshot.state, target.layer)?;
    h.validate_bounds(r.width(), r.height())?;
    Ok((
        h,
        edits.hash_in(&snapshot.sources.blobs().resources())?,
        [r.width(), r.height()],
    ))
}
fn normalize(
    input: PaintInput<'_>,
    seed: u64,
    store: &MemoryBlobStore,
    cancel: &CancelToken,
) -> Result<(Recipe, Option<[f64; 4]>), CoreError> {
    let (path, tip, kind) = match input {
        PaintInput::Brush { path, tip, rgb } => {
            if rgb.iter().any(|v| !v.is_finite()) {
                return Err(CoreError::InvalidParameter("paint colour"));
            }
            (path, tip, DabKind::Brush(rgb))
        }
        PaintInput::Eraser { path, tip } => (path, tip, DabKind::Eraser),
        PaintInput::Clone {
            path,
            tip,
            sampling,
            offset_document,
            aligned,
        } => {
            point(offset_document)?;
            (
                path,
                tip,
                DabKind::Clone(sampling, offset_document, aligned),
            )
        }
        PaintInput::Gradient {
            kind,
            start,
            end,
            stops,
            extend,
            opacity,
        } => {
            point(start)?;
            point(end)?;
            if !unit(opacity)
                || stops.len() < 2
                || stops[0].at != 0.
                || stops[stops.len() - 1].at != 1.
            {
                return Err(CoreError::InvalidParameter("paint gradient stops/opacity"));
            }
            for (i, s) in stops.iter().enumerate() {
                if i % 128 == 0 {
                    cancel.check()?;
                }
                if !unit(s.at)
                    || !unit(s.rgba[3])
                    || s.rgba.iter().any(|v| !v.is_finite())
                    || (i > 0 && stops[i - 1].at > s.at)
                {
                    return Err(CoreError::InvalidParameter("paint gradient stops/opacity"));
                }
            }
            let mut bytes = 0;
            let array = Array::allocate(&mut bytes, stops.len(), 64)?;
            let mut pages = store.scratch_pages(bytes)?;
            for (i, s) in stops.iter().enumerate() {
                cancel.check()?;
                array.put(
                    &mut pages,
                    i,
                    &[s.at, s.rgba[0], s.rgba[1], s.rgba[2], s.rgba[3]],
                    cancel,
                )?;
            }
            return Ok((
                Recipe {
                    pages,
                    seed,
                    kind: RecipeKind::Gradient {
                        kind,
                        start,
                        end,
                        stops: array,
                        extend,
                        opacity,
                    },
                },
                Some([0., 0., 1e7, 1e7]),
            ));
        }
    };
    if !tip.radius.is_finite()
        || !(0.5..=2048.).contains(&tip.radius)
        || !unit(tip.hardness)
        || !unit(tip.opacity)
        || !unit(tip.flow)
    {
        return Err(CoreError::InvalidParameter("paint brush tip"));
    }
    curve(tip.radius_curve, cancel)?;
    curve(tip.opacity_curve, cancel)?;
    let mut bytes = 0;
    // Put larger records first to preserve page alignment for every array.
    let mut path_array = Array::allocate(&mut bytes, path.len(), 32)?;
    let radius_curve = Array::allocate(&mut bytes, tip.radius_curve.len(), 16)?;
    let opacity_curve = Array::allocate(&mut bytes, tip.opacity_curve.len(), 16)?;
    let mut pages = store.scratch_pages(bytes)?;
    for (array, knots) in [
        (radius_curve, tip.radius_curve),
        (opacity_curve, tip.opacity_curve),
    ] {
        for (i, k) in knots.iter().enumerate() {
            cancel.check()?;
            array.put(&mut pages, i, &[k.pressure, k.value], cancel)?;
        }
    }
    let mut count = 0;
    let mut previous = None;
    let mut bounds: Option<[f64; 4]> = None;
    for s in path {
        cancel.check()?;
        point(s.document)?;
        if !unit(s.pressure) {
            return Err(CoreError::InvalidParameter("paint pressure"));
        }
        if previous != Some(s.document) {
            count += 1;
        }
        path_array.put(
            &mut pages,
            count - 1,
            &[s.document[0], s.document[1], s.pressure],
            cancel,
        )?;
        previous = Some(s.document);
        let [x, y] = s.document;
        bounds = Some(match bounds {
            None => [
                x - tip.radius,
                y - tip.radius,
                x + tip.radius,
                y + tip.radius,
            ],
            Some(b) => [
                b[0].min(x - tip.radius),
                b[1].min(y - tip.radius),
                b[2].max(x + tip.radius),
                b[3].max(y + tip.radius),
            ],
        });
    }
    path_array.count = count;
    Ok((
        Recipe {
            pages,
            seed,
            kind: RecipeKind::Dabs {
                kind,
                path: path_array,
                radius: tip.radius,
                hardness: tip.hardness,
                opacity_flow: tip.opacity * tip.flow,
                radius_curve,
                opacity_curve,
            },
        },
        bounds,
    ))
}
fn curve_value(
    pages: &mut ScratchPages,
    a: Array,
    p: f64,
    cancel: &CancelToken,
) -> Result<f64, CoreError> {
    // Binary search keeps curves with many knots bounded per dab.
    let (mut lo, mut hi) = (0, a.count - 1);
    while hi - lo > 1 {
        let mid = (lo + hi) / 2;
        if a.get::<2>(pages, mid, cancel)?[0] <= p {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    let left = a.get::<2>(pages, lo, cancel)?;
    let right = a.get::<2>(pages, hi, cancel)?;
    Ok(left[1] + (right[1] - left[1]) * ((p - left[0]) / (right[0] - left[0])))
}
#[derive(Clone, Copy, Debug)]
struct Dab {
    p: [f64; 2],
    radius: f64,
    alpha: f64,
}
impl Recipe {
    fn dabs(
        &mut self,
        cancel: &CancelToken,
        mut emit: impl FnMut(Dab) -> Result<(), CoreError>,
    ) -> Result<(), CoreError> {
        let RecipeKind::Dabs {
            path,
            radius,
            opacity_flow,
            radius_curve,
            opacity_curve,
            ..
        } = self.kind
        else {
            return Ok(());
        };
        if path.count == 0 {
            return Ok(());
        }
        let mut dab = |pages: &mut ScratchPages, s: [f64; 3]| {
            cancel.check()?;
            let u = radius * curve_value(pages, radius_curve, s[2], cancel)?;
            emit(Dab {
                p: [s[0], s[1]],
                radius: if u == 0. { 0. } else { u.max(0.5) },
                alpha: opacity_flow * curve_value(pages, opacity_curve, s[2], cancel)?,
            })
        };
        let mut a = path.get::<3>(&mut self.pages, 0, cancel)?;
        dab(&mut self.pages, a)?;
        for i in 1..path.count {
            let b = path.get::<3>(&mut self.pages, i, cancel)?;
            let length = (b[0] - a[0]).hypot(b[1] - a[1]);
            let (low, high) = (a[2].min(b[2]), a[2].max(b[2]));
            let mut m = curve_value(&mut self.pages, radius_curve, low, cancel)?.min(curve_value(
                &mut self.pages,
                radius_curve,
                high,
                cancel,
            )?);
            for k in 0..radius_curve.count {
                let knot = radius_curve.get::<2>(&mut self.pages, k, cancel)?;
                if knot[0] >= low && knot[0] <= high {
                    m = m.min(knot[1]);
                }
            }
            let n = (4. * length / (radius * m).max(0.5)).ceil().max(1.) as u64;
            for j in 1..=n {
                let t = j as f64 / n as f64;
                let s = if j == n {
                    b
                } else {
                    std::array::from_fn(|k| a[k] + (b[k] - a[k]) * t)
                };
                dab(&mut self.pages, s)?;
            }
            a = b;
        }
        Ok(())
    }
    fn gradient(&mut self, p: [f64; 2], cancel: &CancelToken) -> Result<[f64; 4], CoreError> {
        let RecipeKind::Gradient {
            kind,
            start,
            end,
            stops,
            extend,
            opacity,
        } = self.kind
        else {
            unreachable!()
        };
        let v = [end[0] - start[0], end[1] - start[1]];
        let d = [p[0] - start[0], p[1] - start[1]];
        let length2 = v[0] * v[0] + v[1] * v[1];
        let t = if length2 == 0. {
            0.
        } else {
            match kind {
                GradientKind::Linear => (d[0] * v[0] + d[1] * v[1]) / length2,
                GradientKind::Radial => d[0].hypot(d[1]) / length2.sqrt(),
            }
        };
        let t = match extend {
            GradientExtend::Clamp => t.clamp(0., 1.),
            GradientExtend::Repeat => t - t.floor(),
        };
        // Upper bound chooses the last stop at a duplicate position. The next
        // interval still ends at the first stop at its higher position.
        let (mut lo, mut hi) = (0, stops.count);
        while lo < hi {
            let mid = (lo + hi) / 2;
            if stops.get::<5>(&mut self.pages, mid, cancel)?[0] <= t {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        let a = stops.get::<5>(&mut self.pages, lo.saturating_sub(1), cancel)?;
        let b = if lo == stops.count {
            a
        } else {
            stops.get::<5>(&mut self.pages, lo, cancel)?
        };
        let f = if b[0] == a[0] {
            0.
        } else {
            (t - a[0]) / (b[0] - a[0])
        };
        let alpha = a[4] + (b[4] - a[4]) * f;
        let mut premul = [0.; 4];
        for k in 0..3 {
            premul[k] = a[k + 1] * a[4] * (1. - f) + b[k + 1] * b[4] * f;
        }
        premul[3] = alpha;
        let mut out = spatial::point_straight(premul)?;
        out[3] *= opacity;
        Ok(out)
    }
}
fn project(h: Homography, p: [f64; 2]) -> Result<[f64; 2], CoreError> {
    let m = h.matrix();
    let d = m[6] * p[0] + m[7] * p[1] + m[8];
    let q = [
        (m[0] * p[0] + m[1] * p[1] + m[2]) / d,
        (m[3] * p[0] + m[4] * p[1] + m[5]) / d,
    ];
    if q.iter().any(|v| !v.is_finite()) {
        Err(CoreError::NumericFailure)
    } else {
        Ok(q)
    }
}
// Clip in homogeneous half-planes rather than inverse-mapping an oversized
// document rectangle across a projective horizon outside the source domain.
fn local_bounds(h: Homography, size: [u32; 2], b: [f64; 4]) -> Option<RectI> {
    if b[0] >= b[2] || b[1] >= b[3] {
        return None;
    }
    let m = h.matrix();
    let sign = if m[8] < 0. { -1. } else { 1. };
    let mut polygon = [[0.; 2]; 16];
    polygon[..4].copy_from_slice(&[
        [0., 0.],
        [size[0] as f64, 0.],
        [size[0] as f64, size[1] as f64],
        [0., size[1] as f64],
    ]);
    let mut n = 4;
    for (row, bound, direction) in [(0, b[0], 1.), (0, b[2], -1.), (3, b[1], 1.), (3, b[3], -1.)] {
        let eval = |p: [f64; 2]| {
            sign * direction
                * ((m[row] - bound * m[6]) * p[0] + (m[row + 1] - bound * m[7]) * p[1] + m[row + 2]
                    - bound * m[8])
        };
        let mut next = [[0.; 2]; 16];
        let mut count = 0;
        if n == 0 {
            return None;
        }
        let mut a = polygon[n - 1];
        let mut fa = eval(a);
        for &c in &polygon[..n] {
            let fc = eval(c);
            if (fa >= 0.) != (fc >= 0.) {
                let t = fa / (fa - fc);
                next[count] = [a[0] + (c[0] - a[0]) * t, a[1] + (c[1] - a[1]) * t];
                count += 1;
            }
            if fc >= 0. {
                next[count] = c;
                count += 1;
            }
            a = c;
            fa = fc;
        }
        polygon = next;
        n = count;
    }
    if n == 0 {
        return None;
    }
    let mut b = [
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    ];
    for p in &polygon[..n] {
        b = [
            b[0].min(p[0]),
            b[1].min(p[1]),
            b[2].max(p[0]),
            b[3].max(p[1]),
        ];
    }
    let (x, y) = (b[0].floor().max(0.) as i64, b[1].floor().max(0.) as i64);
    let (right, bottom) = (
        b[2].ceil().min(size[0] as f64) as i64,
        b[3].ceil().min(size[1] as f64) as i64,
    );
    if x >= right || y >= bottom {
        None
    } else {
        Some(RectI {
            x,
            y,
            width: (right - x) as u32,
            height: (bottom - y) as u32,
        })
    }
}
fn intersect(a: RectI, b: RectI) -> Option<RectI> {
    let (x, y) = (a.x.max(b.x), a.y.max(b.y));
    let right = (a.x + a.width as i64).min(b.x + b.width as i64);
    let bottom = (a.y + a.height as i64).min(b.y + b.height as i64);
    if right <= x || bottom <= y {
        None
    } else {
        Some(RectI {
            x,
            y,
            width: (right - x) as u32,
            height: (bottom - y) as u32,
        })
    }
}
struct Samples<'a> {
    snapshot: &'a DocumentSnapshot,
    renderer: &'a Renderer,
    target: SelectionTarget,
    size: [u32; 2],
    tiles: VecDeque<(TileCoord, Arc<LinearTile>)>,
    _reservation: limits::Reservation,
}
impl<'a> Samples<'a> {
    fn new(
        snapshot: &'a DocumentSnapshot,
        renderer: &'a Renderer,
        target: SelectionTarget,
        size: [u32; 2],
    ) -> Result<Self, CoreError> {
        let reservation = snapshot.sources.blobs().resources().cpu.reserve(4096)?;
        Ok(Self {
            snapshot,
            renderer,
            target,
            size,
            tiles: VecDeque::with_capacity(4),
            _reservation: reservation,
        })
    }
    fn lattice(&mut self, x: i64, y: i64, cancel: &CancelToken) -> Result<[f32; 4], CoreError> {
        if x < 0 || y < 0 || x >= self.size[0] as i64 || y >= self.size[1] as i64 {
            return Ok([0.; 4]);
        }
        let coord = TileCoord {
            x: x as u32 / 256,
            y: y as u32 / 256,
            mip: 0,
        };
        let tile = if let Some(i) = self.tiles.iter().position(|(c, _)| *c == coord) {
            let t = self.tiles.remove(i).expect("cached");
            self.tiles.push_back(t.clone());
            t.1
        } else {
            if self.tiles.len() == 4 {
                self.tiles.pop_front();
            }
            let t = self
                .renderer
                .selection_tile(self.snapshot, self.target, coord, cancel)?;
            self.tiles.push_back((coord, t.clone()));
            t
        };
        Ok(tile
            .sample(x as u32 % 256, y as u32 % 256)
            .try_into()
            .expect("RGBA"))
    }
}
struct Selection<'a> {
    snapshot: &'a DocumentSnapshot,
    source: SourceId,
    inverse: spatial::Reconstruction,
    size: [u32; 2],
    tiles: VecDeque<(TileCoord, Arc<LinearTile>)>,
    _reservation: limits::Reservation,
}
impl<'a> Selection<'a> {
    fn new(snapshot: &'a DocumentSnapshot) -> Result<Option<Self>, CoreError> {
        snapshot
            .state
            .selection
            .as_ref()
            .filter(|m| m.enabled)
            .map(|m| {
                let r = snapshot.sources.record(m.source)?;
                let reservation = snapshot.sources.blobs().resources().cpu.reserve(4096)?;
                Ok(Self {
                    snapshot,
                    source: m.source,
                    inverse: spatial::Reconstruction::new(m.mask_to_owner, Sampling::Bilinear)?,
                    size: [r.width(), r.height()],
                    tiles: VecDeque::with_capacity(4),
                    _reservation: reservation,
                })
            })
            .transpose()
    }
    fn coverage(&mut self, p: [f64; 2], cancel: &CancelToken) -> Result<f64, CoreError> {
        let Some((x, y)) = self.inverse.point(p[0], p[1])? else {
            return Ok(0.);
        };
        spatial::point_mask(x, y, |x, y| {
            if x < 0 || y < 0 || x >= self.size[0] as i64 || y >= self.size[1] as i64 {
                return Ok(0.);
            }
            let c = TileCoord {
                x: x as u32 / 256,
                y: y as u32 / 256,
                mip: 0,
            };
            let i = match self.tiles.iter().position(|(coord, _)| *coord == c) {
                Some(i) => i,
                None => {
                    if self.tiles.len() == 4 {
                        self.tiles.pop_front();
                    }
                    let t = self.snapshot.sources.tile(self.source, c, cancel)?;
                    self.tiles.push_back((c, t));
                    self.tiles.len() - 1
                }
            };
            Ok(self.tiles[i].1.sample(x as u32 % 256, y as u32 % 256)[0] as f64)
        })
    }
}
fn over(dst: [f64; 4], src: [f64; 4]) -> Result<[f64; 4], CoreError> {
    if src[3] == 0. {
        return Ok(dst);
    }
    spatial::point_straight([
        src[0] * src[3] + dst[0] * dst[3] * (1. - src[3]),
        src[1] * src[3] + dst[1] * dst[3] * (1. - src[3]),
        src[2] * src[3] + dst[2] * dst[3] * (1. - src[3]),
        src[3] + dst[3] * (1. - src[3]),
    ])
}
fn stored(p: [f64; 4]) -> Result<[f32; 4], CoreError> {
    let mut out = p.map(|v| v as f32);
    if out.iter().any(|v| !v.is_finite()) {
        return Err(CoreError::NumericFailure);
    }
    if out[3] == 0. && p[3] > 0. {
        out[..3].fill(0.);
    }
    Ok(out)
}

pub fn prepare_stroke(
    snapshot: &DocumentSnapshot,
    request: StrokeSpec<'_>,
    renderer: &Renderer,
    scratch_store: &MemoryBlobStore,
    limits: &ResourceLimits,
    cancel: &CancelToken,
) -> Result<PreparedStroke, CoreError> {
    cancel.check()?;
    snapshot.validate()?;
    let resources = snapshot.sources.blobs().resources();
    for other in [
        scratch_store.resources(),
        renderer.resources(),
        limits.resources().clone(),
    ] {
        if !resources.cpu.same_root(&other.cpu) || !resources.scratch.same_root(&other.scratch) {
            return Err(CoreError::InvalidParameter("paint accounting roots"));
        }
    }
    let (forward, before, size) = raster(snapshot, request.target, true)?;
    limits.check_dimensions(size[0], size[1])?;
    let canvas = snapshot.state.canvas();
    limits.check_dimensions(canvas.width, canvas.height)?;
    limits.check_buffer(1_048_592)?;
    let (mut recipe, document_bounds) =
        normalize(request.input, request.seed, scratch_store, cancel)?;
    let canvas_box = [0., 0., canvas.width as f64, canvas.height as f64];
    let bounds = document_bounds.and_then(|b| {
        local_bounds(
            forward,
            size,
            [
                b[0].max(0.),
                b[1].max(0.),
                b[2].min(canvas_box[2]),
                b[3].min(canvas_box[3]),
            ],
        )
    });
    let (mut clone_samples, clone_inverse) = if let RecipeKind::Dabs {
        kind: DabKind::Clone(mode, _, _),
        ..
    } = recipe.kind
    {
        match mode {
            CloneSampling::CurrentLayerRaw { layer, source } => {
                let (h, _, source_size) = raster(snapshot, PaintTarget { layer, source }, false)?;
                (
                    Some(Samples::new(
                        snapshot,
                        renderer,
                        SelectionTarget::Raw(layer),
                        source_size,
                    )?),
                    Some(spatial::Reconstruction::new(h, Sampling::Bilinear)?),
                )
            }
            CloneSampling::MergedAppearanceToRaw => (
                Some(Samples::new(
                    snapshot,
                    renderer,
                    SelectionTarget::Merged,
                    [canvas.width, canvas.height],
                )?),
                None,
            ),
        }
    } else {
        (None, None)
    };
    let count = bounds.map_or(0, |b| {
        ((b.x as usize + b.width as usize).div_ceil(256) - b.x as usize / 256)
            * ((b.y as usize + b.height as usize).div_ceil(256) - b.y as usize / 256)
    });
    let reservation = resources.cpu.reserve(
        count
            .checked_mul(2048)
            .and_then(|n| n.checked_add(4096))
            .ok_or(CoreError::SizeOverflow)?,
    )?;
    let _encoding = resources.scratch.reserve(1_048_592)?;
    let mut work = scratch_store.scratch_pages(256 * 256 * 32)?;
    let pixels = Array {
        start: 0,
        count: 256 * 256,
        stride: 32,
    };
    let mut selection = Selection::new(snapshot)?;
    let mut target_samples = Samples::new(
        snapshot,
        renderer,
        SelectionTarget::Raw(request.target.layer),
        size,
    )?;
    let mut tiles = BTreeMap::new();
    let mut pins = Vec::with_capacity(count);
    if let Some(bounds) = bounds {
        for ty in bounds.y as u32 / 256..(bounds.y as u32 + bounds.height).div_ceil(256) {
            for tx in bounds.x as u32 / 256..(bounds.x as u32 + bounds.width).div_ceil(256) {
                cancel.check()?;
                let coord = TileCoord {
                    x: tx,
                    y: ty,
                    mip: 0,
                };
                let (width, height) = tile_extent(size[0], size[1], coord)?;
                let tile_bounds = RectI {
                    x: tx as i64 * 256,
                    y: ty as i64 * 256,
                    width,
                    height,
                };
                for y in 0..height {
                    cancel.check()?;
                    for x in 0..width {
                        let p = target_samples.lattice(
                            tile_bounds.x + x as i64,
                            tile_bounds.y + y as i64,
                            cancel,
                        )?;
                        pixels.put(&mut work, (y * 256 + x) as usize, &p.map(f64::from), cancel)?;
                    }
                }
                let mut changed = false;
                let recipe_kind = recipe.kind;
                let mut apply = |area: RectI,
                                 dab: Option<Dab>,
                                 recipe: Option<&mut Recipe>|
                 -> Result<(), CoreError> {
                    let mut recipe = recipe;
                    for y in area.y..area.y + area.height as i64 {
                        cancel.check()?;
                        for x in area.x..area.x + area.width as i64 {
                            let p = project(forward, [x as f64 + 0.5, y as f64 + 0.5])?;
                            if p[0] < 0.
                                || p[1] < 0.
                                || p[0] >= canvas_box[2]
                                || p[1] >= canvas_box[3]
                            {
                                continue;
                            }
                            let mut alpha = if let Some(dab) = dab {
                                let d = (p[0] - dab.p[0]).hypot(p[1] - dab.p[1]);
                                if d >= dab.radius {
                                    continue;
                                }
                                let RecipeKind::Dabs { hardness, .. } = recipe_kind else {
                                    unreachable!()
                                };
                                let coverage = if hardness == 1. || d <= hardness * dab.radius {
                                    1.
                                } else {
                                    let t = (d - hardness * dab.radius)
                                        / (dab.radius * (1. - hardness));
                                    1. - t * t * (3. - 2. * t)
                                };
                                dab.alpha * coverage
                            } else {
                                1.
                            };
                            if alpha == 0. {
                                continue;
                            }
                            alpha *= selection
                                .as_mut()
                                .map(|s| s.coverage(p, cancel))
                                .transpose()?
                                .unwrap_or(1.);
                            if alpha == 0. {
                                continue;
                            }
                            let index = ((y - tile_bounds.y) * 256 + x - tile_bounds.x) as usize;
                            let dst = pixels.get::<4>(&mut work, index, cancel)?;
                            let out = match recipe_kind {
                                RecipeKind::Dabs {
                                    kind: DabKind::Eraser,
                                    ..
                                } => {
                                    let a = dst[3] * (1. - alpha);
                                    if a == 0. {
                                        [0.; 4]
                                    } else {
                                        [dst[0], dst[1], dst[2], a]
                                    }
                                }
                                _ => {
                                    let mut src = match recipe_kind {
                                        RecipeKind::Dabs {
                                            kind: DabKind::Brush(rgb),
                                            ..
                                        } => [rgb[0], rgb[1], rgb[2], 1.],
                                        RecipeKind::Dabs {
                                            kind: DabKind::Clone(_, offset, _),
                                            ..
                                        } => {
                                            let mut q = [p[0] + offset[0], p[1] + offset[1]];
                                            if let Some(inverse) = &clone_inverse {
                                                let Some((x, y)) = inverse.point(q[0], q[1])?
                                                else {
                                                    continue;
                                                };
                                                q = [x, y];
                                            }
                                            spatial::point_rgba(q[0], q[1], |x, y| {
                                                clone_samples
                                                    .as_mut()
                                                    .expect("clone")
                                                    .lattice(x, y, cancel)
                                            })?
                                        }
                                        RecipeKind::Gradient { .. } => recipe
                                            .as_deref_mut()
                                            .expect("gradient")
                                            .gradient(p, cancel)?,
                                        _ => unreachable!(),
                                    };
                                    src[3] *= alpha;
                                    over(dst, src)?
                                }
                            };
                            if out != dst {
                                changed = true;
                                pixels.put(&mut work, index, &out, cancel)?;
                            }
                        }
                    }
                    Ok(())
                };
                match recipe_kind {
                    RecipeKind::Gradient { .. } => apply(
                        intersect(tile_bounds, bounds).expect("tile intersection"),
                        None,
                        Some(&mut recipe),
                    )?,
                    RecipeKind::Dabs { .. } => recipe.dabs(cancel, |dab| {
                        if dab.radius == 0. || dab.alpha == 0. {
                            return Ok(());
                        }
                        let b = [
                            dab.p[0] - dab.radius,
                            dab.p[1] - dab.radius,
                            dab.p[0] + dab.radius,
                            dab.p[1] + dab.radius,
                        ];
                        if let Some(area) =
                            local_bounds(forward, size, b).and_then(|b| intersect(tile_bounds, b))
                        {
                            apply(area, Some(dab), None)?;
                        }
                        Ok(())
                    })?,
                }
                if !changed {
                    continue;
                }
                let output = LinearTile::from_rows(
                    width,
                    height,
                    |x, y| {
                        cancel.check()?;
                        stored(pixels.get::<4>(&mut work, (y * 256 + x) as usize, cancel)?)
                    },
                    resources.cpu.reserve(1_048_576)?,
                )?;
                let bytes = output.encode();
                let blobs = snapshot.sources.blobs();
                let hash = blobs.put(
                    BlobKind::LinearPixels,
                    &mut Cursor::new(&bytes),
                    bytes.len() as u64,
                    cancel,
                )?;
                pins.push(blobs.pin(&[hash])?);
                cancel.check()?;
                snapshot
                    .sources
                    .validate_tile(request.target.source, coord, hash)?;
                tiles.insert(coord, hash);
            }
        }
    }
    cancel.check()?;
    let roots: Vec<_> = tiles.values().copied().collect();
    let lease = snapshot.sources.blobs().pin(&roots)?;
    cancel.check()?;
    // Per-output handoff pins protect admission until the aggregate lease owns
    // every root, following the existing prepared selection ownership pattern.
    drop(pins);
    Ok(PreparedStroke {
        snapshot: snapshot.clone(),
        target: request.target,
        before,
        bounds,
        patch: TilePatch {
            base: snapshot.state_id,
            tiles,
        },
        lease,
        recipe,
        _reservation: reservation,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    const CURVE: [PressureKnot; 2] = [
        PressureKnot {
            pressure: 0.,
            value: 0.,
        },
        PressureKnot {
            pressure: 1.,
            value: 1.,
        },
    ];
    #[test]
    fn spacing_uses_minimum_curve_value_and_exact_shared_endpoints() {
        let store = MemoryBlobStore::memory(4 << 20).unwrap();
        let cancel = CancelToken::default();
        let path = [
            PathSample {
                document: [0., 0.],
                pressure: 0.1,
            },
            PathSample {
                document: [1., 0.],
                pressure: 0.1,
            },
        ];
        let tip = BrushTip {
            radius: 8.,
            hardness: 1.,
            opacity: 1.,
            flow: 1.,
            radius_curve: &CURVE,
            opacity_curve: &CURVE,
        };
        let (mut recipe, _) = normalize(
            PaintInput::Brush {
                path: &path,
                tip,
                rgb: [1.; 3],
            },
            7,
            &store,
            &cancel,
        )
        .unwrap();
        let mut dabs = vec![];
        recipe
            .dabs(&cancel, |d| {
                dabs.push(d);
                Ok(())
            })
            .unwrap();
        assert_eq!(dabs.len(), 6);
        assert_eq!(dabs.last().unwrap().p, [1., 0.]);
        for pair in dabs.windows(2) {
            assert!(pair[1].p[0] - pair[0].p[0] <= 0.2 + 1e-15);
        }
        assert!(dabs.iter().all(|d| d.radius == 0.8 && d.alpha == 0.1));
        let path = [
            PathSample {
                document: [0., 0.],
                pressure: 1.,
            },
            PathSample {
                document: [1., 0.],
                pressure: 1.,
            },
            PathSample {
                document: [1., 0.],
                pressure: 0.,
            },
            PathSample {
                document: [2., 0.],
                pressure: 1.,
            },
        ];
        let (mut recipe, _) =
            normalize(PaintInput::Eraser { path: &path, tip }, 0, &store, &cancel).unwrap();
        dabs.clear();
        recipe
            .dabs(&cancel, |d| {
                dabs.push(d);
                Ok(())
            })
            .unwrap();
        assert_eq!(dabs.len(), 17);
        assert_eq!(dabs.iter().filter(|d| d.p == [1., 0.]).count(), 1);
        assert_eq!(dabs[8].radius, 0.);
        assert_eq!(dabs[16].p, [2., 0.]);
    }
    #[test]
    fn tiny_premultiplied_point_alpha_and_zero_rules() {
        let p = spatial::point_rgba(1., 0.5, |x, _| {
            Ok(if x == 0 { [-2., 4., 8., 2e-9] } else { [0.; 4] })
        })
        .unwrap();
        assert_eq!(p[..3], [0.; 3]);
        assert_eq!(p[3], f64::from(2e-9f32) * 0.5);
        assert_eq!(
            over([0.; 4], [2., 4., 8., 1e-9]).unwrap(),
            [0., 0., 0., 1e-9]
        );
        assert_eq!(stored([2., -3., 8., 1e-100]).unwrap(), [0.; 4]);
        assert!(matches!(
            stored([f64::MAX, 0., 0., 1.]),
            Err(CoreError::NumericFailure)
        ));
    }
    #[test]
    fn overlay_growth_is_precharged_only_for_new_keys_and_retained_by_candidate() {
        let store = MemoryBlobStore::memory(16 << 20).unwrap();
        let resources = store.resources();
        let limits = ResourceLimits::default().with_resources(resources.clone());
        let cancel = CancelToken::default();
        let record = stage_frame(
            &LinearFrame::new(1, 1, vec![0.; 4], &limits).unwrap(),
            None,
            "growth".into(),
            &store,
            &cancel,
        )
        .unwrap();
        let source = record.id();
        let sources = Arc::new(SourceStore::new(vec![record], store.shared()).unwrap());
        let mut session = DocumentSession::new(
            DocumentState::from_source(source, &sources).unwrap(),
            sources,
            HistoryLimits::default(),
        )
        .unwrap();
        let layer = session.snapshot().state.roots()[0];
        let renderer = Renderer::new(
            RendererConfig {
                limits: limits.clone(),
                threads: 1,
                preference: BackendPreference::Cpu,
                ..Default::default()
            },
            store.shared(),
            None,
        )
        .unwrap();
        let path = [PathSample {
            document: [0.5, 0.5],
            pressure: 1.,
        }];
        for (iteration, opacity) in [0.5, 1.].into_iter().enumerate() {
            let before = session.snapshot();
            let retained = before.state.retained_bytes().unwrap();
            let tip = BrushTip {
                radius: 0.5,
                hardness: 1.,
                opacity,
                flow: 1.,
                radius_curve: &CURVE,
                opacity_curve: &CURVE,
            };
            let p = prepare_stroke(
                &before,
                StrokeSpec {
                    target: PaintTarget { layer, source },
                    input: PaintInput::Brush {
                        path: &path,
                        tip,
                        rgb: [1.; 3],
                    },
                    seed: 0,
                },
                &renderer,
                &store,
                &limits,
                &cancel,
            )
            .unwrap();
            session.apply_stroke(p, &cancel).unwrap();
            let after = session.snapshot();
            let charge = after.state.allocation.as_ref().unwrap();
            assert!(charge.belongs_to(&resources.cpu));
            assert_eq!(
                charge.bytes(),
                retained + DocumentState::overlay_growth(usize::from(iteration == 0)).unwrap()
            );
            assert!(charge.bytes() >= after.state.retained_bytes().unwrap());
        }
    }
}
