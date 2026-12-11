//! Owned selection requests and bounded worker-only coverage presentation.
use crate::{canvas::DisplayFrame, view::RenderRegion};
use std::{collections::VecDeque, sync::Arc};
use visualysium_core::*;

#[derive(Clone, Debug)]
pub enum Shape {
    Rectangle {
        min: [f64; 2],
        max: [f64; 2],
        ellipse: bool,
    },
    Polygon(Vec<[f64; 2]>),
    Contiguous {
        seed: [u32; 2],
        tolerance: f32,
        sampling: SelectionSampling,
    },
}
#[derive(Clone, Debug)]
pub enum Request {
    Clear,
    Shape(Shape, SelectionCombine),
    Modify(SelectionFinish),
    All,
}
impl Request {
    pub fn borrowed(&self, dimensions: [u32; 2]) -> SelectionRequest<'_> {
        let shape = match self {
            Self::Clear => return SelectionRequest::Clear,
            Self::Modify(finish) => return SelectionRequest::Modify(*finish),
            Self::All => SelectionShape::Rectangle {
                min: [0.; 2],
                max: dimensions.map(f64::from),
            },
            Self::Shape(Shape::Rectangle { min, max, ellipse }, _) => {
                if *ellipse {
                    SelectionShape::Ellipse {
                        min: *min,
                        max: *max,
                    }
                } else {
                    SelectionShape::Rectangle {
                        min: *min,
                        max: *max,
                    }
                }
            }
            Self::Shape(Shape::Polygon(points), _) => SelectionShape::Polygon(points),
            Self::Shape(
                Shape::Contiguous {
                    seed,
                    tolerance,
                    sampling,
                },
                _,
            ) => SelectionShape::Contiguous {
                seed: *seed,
                tolerance: *tolerance,
                sampling: *sampling,
            },
        };
        SelectionRequest::Shape {
            shape,
            combine: match self {
                Self::Shape(_, combine) => *combine,
                _ => SelectionCombine::Replace,
            },
            finish: SelectionFinish::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Coverage {
    None,
    Empty,
    Full,
    Partial,
    Unknown,
}
impl Coverage {
    pub fn label(self) -> &'static str {
        match self {
            Self::None => "No selection · edits use full canvas",
            Self::Empty => "Explicit empty selection · Copy and paint disabled: no coverage",
            Self::Full => "Explicit full selection",
            Self::Partial => "Selection coverage",
            Self::Unknown => "Selection coverage · global extent not evaluated",
        }
    }
}
/// Full candidate summary is computed once on the worker, never from a viewport.
pub fn summarize(prepared: &PreparedMask, cancel: &CancelToken) -> Result<Coverage, CoreError> {
    if prepared.mask().is_none() {
        return Ok(Coverage::None);
    }
    let extent = prepared.extent();
    let (mut any, mut full) = (false, true);
    for y in 0..extent.height.div_ceil(256) {
        for x in 0..extent.width.div_ceil(256) {
            cancel.check()?;
            let tile = prepared
                .coverage_tile(TileCoord { x, y, mip: 0 }, cancel)?
                .ok_or(CoreError::StalePreimage)?;
            for py in 0..tile.height() {
                for px in 0..tile.width() {
                    let v = tile.sample(px, py)[0];
                    any |= v > 0.;
                    full &= v == 1.;
                }
            }
        }
    }
    Ok(if full {
        Coverage::Full
    } else if any {
        Coverage::Partial
    } else {
        Coverage::Empty
    })
}

pub struct Display {
    pub region: RenderRegion,
    pub overlay: DisplayFrame,
    pub contour: DisplayFrame,
    pub alternate: DisplayFrame,
}
/// Samples authoritative one-channel sources only. The cache and output remain
/// bounded by the visible render region, even for projective older MaskRefs.
pub fn display(
    snapshot: &DocumentSnapshot,
    prepared: Option<&PreparedMask>,
    mut region: RenderRegion,
    cancel: &CancelToken,
) -> Result<Option<Display>, String> {
    let mask = prepared.map_or_else(|| snapshot.state.selection(), PreparedMask::mask);
    let Some(mask) = mask.filter(|m| m.enabled) else {
        return Ok(None);
    };
    // Three RGBA textures plus scalar coverage fit well below the UI allowance.
    while u64::from(region.roi.width.div_ceil(1 << region.mip))
        * u64::from(region.roi.height.div_ceil(1 << region.mip))
        > 1_000_000
    {
        region.mip += 1;
    }
    let step = 1u32 << region.mip;
    let w = region.roi.width.div_ceil(step);
    let h = region.roi.height.div_ceil(step);
    let n = w as usize * h as usize;
    let resources = snapshot.sources.blobs().resources();
    let _charge = resources
        .ui
        .reserve((w as usize + 2) * (h as usize + 2) * 20)
        .map_err(|e| e.to_string())?;
    let mut values = vec![0f32; n];
    let mut reader = Reader::new(snapshot, prepared, mask)?;
    let hw = w as usize + 2;
    let mut halo = vec![0f32; hw * (h as usize + 2)];
    for y in 0..h + 2 {
        cancel.check().map_err(|e| e.to_string())?;
        for x in 0..w + 2 {
            let dx = region.roi.x as f64 + (f64::from(x) - 1.) * f64::from(step) + 0.5;
            let dy = region.roi.y as f64 + (f64::from(y) - 1.) * f64::from(step) + 0.5;
            halo[y as usize * hw + x as usize] = reader.at([dx, dy], cancel)?;
            if x > 0 && y > 0 && x <= w && y <= h {
                values[((y - 1) * w + x - 1) as usize] = halo[y as usize * hw + x as usize];
            }
        }
    }
    let (mut overlay, mut contour, mut alternate) =
        (vec![0u8; n * 4], vec![0u8; n * 4], vec![0u8; n * 4]);
    for y in 0..h {
        for x in 0..w {
            let i = (y * w + x) as usize;
            let a = (values[i] * 0.35 * 255.).round() as u8;
            overlay[i * 4..i * 4 + 4].copy_from_slice(&[
                (f32::from(a) * 0.25) as u8,
                (f32::from(a) * 0.65) as u8,
                a,
                a,
            ]);
            let inside = values[i] >= 0.5;
            let hi = (y as usize + 1) * hw + x as usize + 1;
            let edge = inside
                && [hi - 1, hi + 1, hi - hw, hi + hw]
                    .into_iter()
                    .any(|j| halo[j] < 0.5);
            if edge {
                let v = if (x + y) / 4 % 2 == 0 { 255 } else { 0 };
                contour[i * 4..i * 4 + 4].copy_from_slice(&[v, v, v, 255]);
                alternate[i * 4..i * 4 + 4].copy_from_slice(&[255 - v, 255 - v, 255 - v, 255]);
            }
        }
    }
    Ok(Some(Display {
        region,
        overlay: DisplayFrame::new(w, h, w as usize * 4, overlay)?,
        contour: DisplayFrame::new(w, h, w as usize * 4, contour)?,
        alternate: DisplayFrame::new(w, h, w as usize * 4, alternate)?,
    }))
}

struct Reader<'a> {
    snapshot: &'a DocumentSnapshot,
    prepared: Option<&'a PreparedMask>,
    source: SourceId,
    dimensions: [u32; 2],
    inverse: [f64; 9],
    cache: VecDeque<(TileCoord, Arc<LinearTile>)>,
}
impl<'a> Reader<'a> {
    fn new(
        snapshot: &'a DocumentSnapshot,
        prepared: Option<&'a PreparedMask>,
        mask: &MaskRef,
    ) -> Result<Self, String> {
        let m = mask.mask_to_owner.matrix();
        let inverse = [
            m[4] * m[8] - m[5] * m[7],
            m[2] * m[7] - m[1] * m[8],
            m[1] * m[5] - m[2] * m[4],
            m[5] * m[6] - m[3] * m[8],
            m[0] * m[8] - m[2] * m[6],
            m[2] * m[3] - m[0] * m[5],
            m[3] * m[7] - m[4] * m[6],
            m[1] * m[6] - m[0] * m[7],
            m[0] * m[4] - m[1] * m[3],
        ];
        let dimensions = if let Some(p) = prepared {
            [p.extent().width, p.extent().height]
        } else {
            let r = snapshot
                .sources
                .record(mask.source)
                .map_err(|e| e.to_string())?;
            [r.width(), r.height()]
        };
        Ok(Self {
            snapshot,
            prepared,
            source: mask.source,
            dimensions,
            inverse,
            cache: VecDeque::new(),
        })
    }
    fn pixel(&mut self, x: i64, y: i64, cancel: &CancelToken) -> Result<f32, String> {
        if x < 0
            || y < 0
            || x >= i64::from(self.dimensions[0])
            || y >= i64::from(self.dimensions[1])
        {
            return Ok(0.);
        }
        let coord = TileCoord {
            x: x as u32 / 256,
            y: y as u32 / 256,
            mip: 0,
        };
        if !self.cache.iter().any(|(c, _)| *c == coord) {
            cancel.check().map_err(|e| e.to_string())?;
            if self.cache.len() == 4 {
                self.cache.pop_front();
            }
            let tile = if let Some(p) = self.prepared {
                p.coverage_tile(coord, cancel)
                    .map_err(|e| e.to_string())?
                    .ok_or("missing prepared coverage")?
            } else {
                self.snapshot
                    .sources
                    .tile(self.source, coord, cancel)
                    .map_err(|e| e.to_string())?
            };
            self.cache.push_back((coord, tile));
        }
        Ok(self
            .cache
            .iter()
            .find(|(c, _)| *c == coord)
            .unwrap()
            .1
            .sample(x as u32 % 256, y as u32 % 256)[0])
    }
    fn at(&mut self, p: [f64; 2], cancel: &CancelToken) -> Result<f32, String> {
        let c = self.snapshot.state.canvas();
        if p[0] < 0. || p[1] < 0. || p[0] >= f64::from(c.width) || p[1] >= f64::from(c.height) {
            return Ok(0.);
        }
        let m = self.inverse;
        let z = m[6] * p[0] + m[7] * p[1] + m[8];
        if z.abs() < 1e-12 {
            return Ok(0.);
        }
        let x = (m[0] * p[0] + m[1] * p[1] + m[2]) / z - 0.5;
        let y = (m[3] * p[0] + m[4] * p[1] + m[5]) / z - 0.5;
        let (ix, iy) = (x.floor() as i64, y.floor() as i64);
        let (fx, fy) = ((x - x.floor()) as f32, (y - y.floor()) as f32);
        Ok(
            ((self.pixel(ix, iy, cancel)? * (1. - fx) + self.pixel(ix + 1, iy, cancel)? * fx)
                * (1. - fy)
                + (self.pixel(ix, iy + 1, cancel)? * (1. - fx)
                    + self.pixel(ix + 1, iy + 1, cancel)? * fx)
                    * fy)
                .clamp(0., 1.),
        )
    }
}
/// Global classification streams authoritative document coverage, including old
/// transformed masks. Partial can stop early; empty/full require a complete scan.
pub fn committed_coverage(
    snapshot: &DocumentSnapshot,
    cancel: &CancelToken,
) -> Result<Coverage, String> {
    let Some(mask) = snapshot.state.selection().filter(|m| m.enabled) else {
        return Ok(Coverage::None);
    };
    let mut reader = Reader::new(snapshot, None, mask)?;
    let c = snapshot.state.canvas();
    let (mut any, mut full) = (false, true);
    for y in 0..c.height {
        cancel.check().map_err(|e| e.to_string())?;
        for x in 0..c.width {
            if x % 256 == 0 {
                cancel.check().map_err(|e| e.to_string())?;
            }
            let v = reader.at([f64::from(x) + 0.5, f64::from(y) + 0.5], cancel)?;
            any |= v > 0.;
            full &= v == 1.;
            if any && !full {
                return Ok(Coverage::Partial);
            }
        }
    }
    Ok(if full {
        Coverage::Full
    } else if any {
        Coverage::Partial
    } else {
        Coverage::Empty
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{editor::Session, worker::*};
    use std::time::{Duration, Instant};
    fn session() -> Session {
        let store = MemoryBlobStore::default();
        let frame = LinearFrame::new(
            8,
            6,
            (0..48)
                .flat_map(|i| [if i % 8 < 4 { 0. } else { 1. }, 0., 0., 1.])
                .collect(),
            &ResourceLimits::default(),
        )
        .unwrap();
        let record = stage_frame(
            &frame,
            None,
            "selection unit".into(),
            &store,
            &CancelToken::default(),
        )
        .unwrap();
        let source = record.id();
        let sources = Arc::new(SourceStore::new(vec![record], store.shared()).unwrap());
        let state = DocumentState::from_source(source, &sources).unwrap();
        Session::new(
            Document::new(state, sources, HistoryLimits::default()).unwrap(),
            Default::default(),
            Default::default(),
            vec![],
            "selection unit".into(),
        )
    }
    fn prepare(
        worker: &mut Worker,
        s: &Session,
        request: Request,
        serial: u64,
    ) -> (Arc<PreparedMask>, Coverage) {
        let snapshot = s.document.snapshot();
        worker
            .enqueue(Job {
                tab: 1,
                ticket: serial,
                cancel: CancelToken::default(),
                task: Task::Selection {
                    identity: FrameIdentity::new(1, serial, &snapshot, None, 0),
                    snapshot,
                    request,
                    preview: true,
                },
            })
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(done) = worker.poll() {
                let Completion::Selection { result, .. } = done.completion else {
                    panic!("selection result")
                };
                return result.unwrap();
            }
            assert!(Instant::now() < deadline, "worker timeout");
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    fn rect(a: f64, b: f64, combine: SelectionCombine) -> Request {
        Request::Shape(
            Shape::Rectangle {
                min: [a, 1.],
                max: [b, 4.],
                ellipse: false,
            },
            combine,
        )
    }
    fn pixel(p: &PreparedMask, x: u32, y: u32) -> f32 {
        p.coverage_tile(TileCoord { x: 0, y: 0, mip: 0 }, &CancelToken::default())
            .unwrap()
            .unwrap()
            .sample(x, y)[0]
    }
    fn commit(s: &mut Session, p: Arc<PreparedMask>) {
        s.document
            .apply_selection(Arc::try_unwrap(p).ok().unwrap(), &CancelToken::default())
            .unwrap();
    }
    #[test]
    fn worker_combinations_shapes_preview_history_and_native_roundtrip() {
        let mut worker = Worker::new();
        let mut s = session();
        let baseline = s.document.project_hash().unwrap();
        let (p, c) = prepare(&mut worker, &s, rect(1., 4., SelectionCombine::Replace), 1);
        assert_eq!(c, Coverage::Partial);
        assert_eq!(s.document.project_hash().unwrap(), baseline);
        assert_eq!(s.document.capture_project().unwrap().history().len(), 0);
        assert_eq!(pixel(&p, 1, 1), 1.);
        assert_eq!(pixel(&p, 4, 1), 0.);
        commit(&mut s, p);
        let selected = s.document.snapshot().state_id;
        for (mode, expected) in [
            (SelectionCombine::Replace, [0., 1., 1.]),
            (SelectionCombine::Add, [1., 1., 1.]),
            (SelectionCombine::Subtract, [1., 0., 0.]),
            (SelectionCombine::Intersect, [0., 1., 0.]),
        ] {
            let (p, _) = prepare(&mut worker, &s, rect(3., 6., mode), 2);
            assert_eq!(
                [pixel(&p, 2, 2), pixel(&p, 3, 2), pixel(&p, 5, 2)],
                expected
            );
            commit(&mut s, p);
            s.undo(false).unwrap();
            assert_eq!(s.document.snapshot().state_id, selected);
            s.undo(true).unwrap();
            s.undo(false).unwrap();
        }
        for shape in [
            Shape::Rectangle {
                min: [1.25, 1.5],
                max: [5.75, 4.5],
                ellipse: true,
            },
            Shape::Polygon(vec![[1., 1.], [5., 1.], [5., 4.], [1., 4.]]),
        ] {
            let (p, _) = prepare(
                &mut worker,
                &s,
                Request::Shape(shape, SelectionCombine::Replace),
                3,
            );
            assert!(pixel(&p, 2, 2) > 0.);
            assert_eq!(pixel(&p, 7, 5), 0.);
            commit(&mut s, p);
        }
        for request in [
            Request::Modify(SelectionFinish {
                radius: 1,
                ..Default::default()
            }),
            Request::Modify(SelectionFinish {
                radius: -1,
                ..Default::default()
            }),
            Request::Modify(SelectionFinish {
                feather_sigma: 0.5,
                ..Default::default()
            }),
            Request::Modify(SelectionFinish {
                invert: true,
                ..Default::default()
            }),
        ] {
            let old = s.document.snapshot().state_id;
            let (p, _) = prepare(&mut worker, &s, request.clone(), 4);
            match request {
                Request::Modify(SelectionFinish { radius: 1, .. }) => {
                    assert_eq!(pixel(&p, 0, 2), 1.)
                }
                Request::Modify(SelectionFinish { radius: -1, .. }) => {
                    assert_eq!(pixel(&p, 0, 2), 0.)
                }
                Request::Modify(SelectionFinish { invert: true, .. }) => {
                    assert!(pixel(&p, 7, 5) > 0.9)
                }
                _ => assert!(pixel(&p, 0, 2) > 0. && pixel(&p, 0, 2) < 1.),
            }
            let coverage = p
                .coverage_tile(TileCoord { x: 0, y: 0, mip: 0 }, &CancelToken::default())
                .unwrap()
                .unwrap();
            assert!(coverage.sample(2, 2)[0].is_finite());
            assert_eq!(s.document.snapshot().state_id, old);
            commit(&mut s, p);
            s.undo(false).unwrap();
            assert_eq!(s.document.snapshot().state_id, old);
            s.undo(true).unwrap();
        }
        let path = std::env::temp_dir().join(format!("vlys-t031-unit-{}.vlys", std::process::id()));
        visualysium_formats::save_native(
            &s.document.capture_project().unwrap(),
            &path,
            &Default::default(),
            &CancelToken::default(),
        )
        .unwrap();
        let Opened::Editable(reopened) =
            crate::worker::open(&path, &CancelToken::default()).unwrap()
        else {
            panic!("native session")
        };
        let snap = s.document.snapshot();
        let reopened = reopened.document.snapshot();
        assert_eq!(
            snap.state.selection().map(|m| m.source),
            reopened.state.selection().map(|m| m.source)
        );
        let mask = snap.state.selection().unwrap();
        let a = snap
            .sources
            .tile(
                mask.source,
                TileCoord { x: 0, y: 0, mip: 0 },
                &CancelToken::default(),
            )
            .unwrap();
        let b = reopened
            .sources
            .tile(
                mask.source,
                TileCoord { x: 0, y: 0, mip: 0 },
                &CancelToken::default(),
            )
            .unwrap();
        for y in 0..6 {
            for x in 0..8 {
                assert_eq!(a.sample(x, y), b.sample(x, y));
            }
        }
        std::fs::remove_file(path).unwrap();
        worker.shutdown();
    }
    #[test]
    fn worker_fixed_seed_current_merged_and_global_empty_full_cancel_stale() {
        let mut worker = Worker::new();
        let mut s = session();
        let layer = s.selected.unwrap();
        for sampling in [
            SelectionSampling::CurrentLayer(layer),
            SelectionSampling::Merged,
        ] {
            let (p, c) = prepare(
                &mut worker,
                &s,
                Request::Shape(
                    Shape::Contiguous {
                        seed: [0, 0],
                        tolerance: 0.,
                        sampling,
                    },
                    SelectionCombine::Replace,
                ),
                1,
            );
            assert_eq!(c, Coverage::Partial);
            assert_eq!(pixel(&p, 0, 0), 1.);
            assert_eq!(pixel(&p, 4, 0), 0.);
        }
        s.apply(EditCommand::SetLayer {
            layer,
            patch: LayerPatch {
                visible: Some(false),
                ..Default::default()
            },
        })
        .unwrap();
        let request = |sampling| {
            Request::Shape(
                Shape::Contiguous {
                    seed: [0, 0],
                    tolerance: 0.,
                    sampling,
                },
                SelectionCombine::Replace,
            )
        };
        let (current, _) = prepare(
            &mut worker,
            &s,
            request(SelectionSampling::CurrentLayer(layer)),
            2,
        );
        let (merged, c) = prepare(&mut worker, &s, request(SelectionSampling::Merged), 3);
        assert_eq!(pixel(&current, 7, 0), 0.);
        assert_eq!(pixel(&merged, 7, 0), 1.);
        assert_eq!(c, Coverage::Full);
        drop(current);
        drop(merged);
        let (p, c) = prepare(&mut worker, &s, Request::All, 4);
        assert_eq!(c, Coverage::Full);
        commit(&mut s, p);
        let snapshot = s.document.snapshot();
        let display = display(
            &snapshot,
            None,
            RenderRegion {
                roi: RectI {
                    x: 2,
                    y: 2,
                    width: 2,
                    height: 2,
                },
                mip: 0,
            },
            &CancelToken::default(),
        )
        .unwrap()
        .unwrap();
        assert!(
            display.contour.as_ref().iter().all(|b| *b == 0),
            "viewport borders are not mask contours"
        );
        assert_eq!(display.overlay.as_ref()[3], 89);
        let (p, c) = prepare(
            &mut worker,
            &s,
            Request::Modify(SelectionFinish {
                invert: true,
                ..Default::default()
            }),
            5,
        );
        assert_eq!(c, Coverage::Empty);
        commit(&mut s, p);
        assert!(s.document.snapshot().state.selection().is_some());
        assert_eq!(
            committed_coverage(&s.document.snapshot(), &CancelToken::default()).unwrap(),
            Coverage::Empty
        );
        let (p, c) = prepare(&mut worker, &s, Request::Clear, 6);
        assert_eq!(c, Coverage::None);
        commit(&mut s, p);
        assert!(s.document.snapshot().state.selection().is_none());
        let snap = s.document.snapshot();
        let id = FrameIdentity::new(1, 7, &snap, None, 0);
        let mut tab = crate::tabs::Tab::loading(1, "unit".into(), None);
        tab.session = Some(Box::new(s));
        tab.selection_serial = 7;
        assert!(tab.accepts_selection(&id));
        tab.session.as_mut().unwrap().undo(false).unwrap();
        assert!(!tab.accepts_selection(&id));
        tab.selection_cancel.cancel();
        assert!(!tab.accepts_selection(&id));
        let cancelled = CancelToken::default();
        cancelled.cancel();
        assert!(display_cancel(&snap, &cancelled).is_err());
        worker.shutdown();
    }
    #[test]
    fn transformed_prior_display_global_classification_and_visible_budget() {
        let mut worker = Worker::new();
        let mut s = session();
        let (p, _) = prepare(&mut worker, &s, rect(1., 4., SelectionCombine::Replace), 1);
        commit(&mut s, p);
        let mut mask = s.document.snapshot().state.selection().unwrap().clone();
        mask.mask_to_owner = Homography::new([1., 0., 2., 0., 1., 0., 0., 0., 1.]).unwrap();
        s.apply(EditCommand::SetSelection {
            mask: Some(mask.clone()),
        })
        .unwrap();
        let snap = s.document.snapshot();
        let d = display(
            &snap,
            None,
            RenderRegion::full([8, 6]),
            &CancelToken::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(d.overlay.as_ref()[(2 * 8 + 1) * 4 + 3], 0);
        assert_eq!(d.overlay.as_ref()[(2 * 8 + 3) * 4 + 3], 89);
        assert_eq!(
            committed_coverage(&snap, &CancelToken::default()).unwrap(),
            Coverage::Partial
        );
        let offscreen = display(
            &snap,
            None,
            RenderRegion {
                roi: RectI {
                    x: 0,
                    y: 0,
                    width: 1,
                    height: 1,
                },
                mip: 0,
            },
            &CancelToken::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(offscreen.overlay.as_ref()[3], 0);
        assert_eq!(
            committed_coverage(&snap, &CancelToken::default()).unwrap(),
            Coverage::Partial
        );
        let bounded = display(
            &snap,
            None,
            RenderRegion::full([10000, 10000]),
            &CancelToken::default(),
        )
        .unwrap()
        .unwrap();
        assert!(bounded.region.mip > 0);
        assert!(bounded.overlay.as_ref().len() <= 4_000_000);
        mask.mask_to_owner = Homography::new([1., 0., 20., 0., 1., 0., 0., 0., 1.]).unwrap();
        s.apply(EditCommand::SetSelection { mask: Some(mask) })
            .unwrap();
        assert_eq!(
            committed_coverage(&s.document.snapshot(), &CancelToken::default()).unwrap(),
            Coverage::Empty
        );
        worker.shutdown();
    }
    fn display_cancel(
        snapshot: &DocumentSnapshot,
        cancel: &CancelToken,
    ) -> Result<Coverage, String> {
        cancel.check().map_err(|e| e.to_string())?;
        committed_coverage(snapshot, cancel)
    }
}
