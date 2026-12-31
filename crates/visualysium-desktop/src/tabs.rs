use crate::{
    canvas::DisplayFrame,
    editor::Session,
    view::{RenderRegion, View},
    worker::{viewing::ViewSource, FrameIdentity, TabId},
};
use gtk::gdk;
use std::{path::PathBuf, time::Instant};
use visualysium_core::CancelToken;

#[derive(Clone, Copy)]
pub(crate) enum PrepareAction {
    Tool(&'static str),
    Orientation(u8),
    Save(bool),
    Export,
}

pub(crate) struct ViewingTab {
    pub source: ViewSource,
    pub fit: gdk::Texture,
    pub fit_frame: DisplayFrame,
    pub requested: Option<RenderRegion>,
    pub preparing: Option<PrepareAction>,
}

pub struct Tab {
    pub selection_apply_pending: bool,
    pub selection_preview_coverage: Option<crate::selection::Coverage>,
    pub selection_serial: u64,
    pub selection_cancel: CancelToken,
    pub selection_pending: bool,
    pub selection_preview: Option<std::sync::Arc<visualysium_core::PreparedMask>>,
    pub selection_coverage: Option<(visualysium_core::StateId, crate::selection::Coverage)>,
    pub selection_display: Option<(FrameIdentity, [gdk::Texture; 3], crate::view::RenderRegion)>,
    pub id: TabId,
    pub title: String,
    pub source: Option<PathBuf>,
    pub(crate) opened_file: Option<crate::worker::viewing::FileStamp>,
    pub session: Option<Box<Session>>,
    pub(crate) viewing: Option<ViewingTab>,
    pub(crate) prepared_action: Option<PrepareAction>,
    pub readonly: Option<([u32; 2], String)>,
    pub view: View,
    pub current: Option<gdk::Texture>,
    pub(crate) current_frame: Option<DisplayFrame>,
    pub current_stamp: u64,
    pub before: Option<gdk::Texture>,
    pub current_region: Option<crate::view::RenderRegion>,
    pub before_region: Option<crate::view::RenderRegion>,
    pub expected: Option<FrameIdentity>,
    pub serial: u64,
    pub opening: bool,
    pub saving: bool,
    pub saving_path: Option<PathBuf>,
    pub previous_project_path: Option<PathBuf>,
    pub pending_since: Option<Instant>,
    pub error: Option<String>,
    pub render_cancel: CancelToken,
    pub job_cancel: CancelToken,
    pub close_after_save: bool,
    pub comparison: u8,
    pub wipe: f64,
}
impl Tab {
    pub fn loading(id: TabId, title: String, source: Option<PathBuf>) -> Self {
        Self {
            selection_apply_pending: false,
            selection_preview_coverage: None,
            selection_serial: 0,
            selection_cancel: CancelToken::default(),
            selection_pending: false,
            selection_preview: None,
            selection_coverage: None,
            selection_display: None,
            id,
            title,
            source,
            opened_file: None,
            session: None,
            viewing: None,
            prepared_action: None,
            readonly: None,
            view: View::default(),
            current: None,
            current_frame: None,
            current_stamp: 0,
            before: None,
            current_region: None,
            before_region: None,
            expected: None,
            serial: 0,
            opening: true,
            saving: false,
            saving_path: None,
            previous_project_path: None,
            pending_since: Some(Instant::now()),
            error: None,
            render_cancel: CancelToken::default(),
            job_cancel: CancelToken::default(),
            close_after_save: false,
            comparison: 0,
            wipe: 0.5,
        }
    }
    pub fn dimensions(&self) -> Option<[u32; 2]> {
        self.session
            .as_ref()
            .map(|s| {
                let snap = s.snapshot();
                let c = snap.state.canvas();
                [c.width, c.height]
            })
            .or_else(|| self.viewing.as_ref().map(|v| v.source.dimensions))
            .or_else(|| self.readonly.as_ref().map(|(d, _)| *d))
    }
    pub(crate) fn sample_rgb(&self, image_point: [f64; 2]) -> Option<[u8; 3]> {
        let [width, height] = self.dimensions()?;
        if width == 0
            || height == 0
            || !image_point[0].is_finite()
            || !image_point[1].is_finite()
            || image_point[0] < 0.
            || image_point[1] < 0.
            || image_point[0] >= f64::from(width)
            || image_point[1] >= f64::from(height)
        {
            return None;
        }
        let ix = (image_point[0].floor() as u32).min(width - 1);
        let iy = (image_point[1].floor() as u32).min(height - 1);
        let prefer_detail = self.session.is_some() || self.viewing.is_none() || !self.view().fit;
        if prefer_detail {
            if let (Some(frame), Some(region)) = (&self.current_frame, self.current_region) {
                let rx = i64::from(ix) - region.roi.x;
                let ry = i64::from(iy) - region.roi.y;
                if rx >= 0
                    && ry >= 0
                    && rx < i64::from(region.roi.width)
                    && ry < i64::from(region.roi.height)
                {
                    let step = 1i64 << region.mip;
                    let [fw, fh] = frame.dimensions();
                    let lx = ((rx / step) as u32).min(fw.saturating_sub(1));
                    let ly = ((ry / step) as u32).min(fh.saturating_sub(1));
                    if let Some(rgb) = frame.pixel_rgb(lx, ly) {
                        return Some(rgb);
                    }
                }
            }
        }
        let frame = self
            .viewing
            .as_ref()
            .map(|view| &view.fit_frame)
            .or(self.current_frame.as_ref())?;
        let [fw, fh] = frame.dimensions();
        if fw == 0 || fh == 0 {
            return None;
        }
        let fx = ((image_point[0] / f64::from(width)) * f64::from(fw)).floor() as u32;
        let fy = ((image_point[1] / f64::from(height)) * f64::from(fh)).floor() as u32;
        frame.pixel_rgb(fx.min(fw - 1), fy.min(fh - 1))
    }
    pub fn view(&self) -> View {
        self.session.as_ref().map_or(self.view, |s| s.view)
    }
    pub fn view_mut(&mut self) -> &mut View {
        self.session
            .as_mut()
            .map_or(&mut self.view, |s| &mut s.view)
    }
    pub fn dirty(&self) -> bool {
        self.session.as_ref().is_some_and(|s| s.dirty())
    }
    pub fn accepts_selection(&self, identity: &FrameIdentity) -> bool {
        self.selection_serial == identity.serial
            && self.selection_cancel.check().is_ok()
            && self.session.as_ref().is_some_and(|s| {
                let snap = s.document.snapshot();
                snap.document == identity.document
                    && snap.revision == identity.revision
                    && snap.state_id == identity.state
                    && !s.has_draft()
            })
    }
    pub fn accepts(&self, identity: &FrameIdentity) -> bool {
        self.expected.as_ref() == Some(identity)
    }
    pub fn accepts_open(&self, ticket: u64) -> bool {
        self.opening && self.job_cancel.check().is_ok() && self.serial == ticket
    }
}
pub struct Tabs {
    pub items: Vec<Tab>,
    pub active: Option<TabId>,
    next: TabId,
}
impl Default for Tabs {
    fn default() -> Self {
        Self {
            items: vec![],
            active: None,
            next: 1,
        }
    }
}
impl Tabs {
    #[cfg(test)]
    pub fn add(&mut self, title: String, path: Option<PathBuf>) -> TabId {
        let id = self.stage(title, path);
        self.active = Some(id);
        id
    }
    pub fn stage(&mut self, title: String, path: Option<PathBuf>) -> TabId {
        let id = self.next;
        self.next += 1;
        self.items.push(Tab::loading(id, title, path));
        id
    }
    pub fn active(&self) -> Option<&Tab> {
        self.active
            .and_then(|id| self.items.iter().find(|t| t.id == id))
    }
    pub fn active_mut(&mut self) -> Option<&mut Tab> {
        self.active
            .and_then(|id| self.items.iter_mut().find(|t| t.id == id))
    }
    pub fn get_mut(&mut self, id: TabId) -> Option<&mut Tab> {
        self.items.iter_mut().find(|t| t.id == id)
    }
    pub fn remove(&mut self, id: TabId) {
        if let Some(at) = self.items.iter().position(|t| t.id == id) {
            self.items[at].selection_cancel.cancel();
            self.items[at].render_cancel.cancel();
            self.items[at].job_cancel.cancel();
            self.items.remove(at);
            if self.active == Some(id) {
                self.active = self
                    .items
                    .get(at.min(self.items.len().saturating_sub(1)))
                    .map(|t| t.id);
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn staging_and_rolling_back_replacement_leave_active_source_unchanged() {
        let mut tabs = Tabs::default();
        let source = tabs.add("source".into(), Some("source.png".into()));
        let target = tabs.stage("replacement".into(), Some("replacement.png".into()));
        assert_eq!(tabs.active, Some(source));
        assert!(tabs.get_mut(target).unwrap().accepts_open(0));
        tabs.remove(target);
        assert_eq!(tabs.active().unwrap().source, Some("source.png".into()));
        assert!(tabs.get_mut(target).is_none());
    }

    #[test]
    fn sample_rgb_uses_detail_region_when_zoomed_and_rejects_outside_bounds() {
        let mut tab = Tab::loading(1, "photo.png".into(), Some("photo.png".into()));
        tab.readonly = Some(([4, 4], "readonly".into()));
        tab.view.fit = false;
        let region_frame = DisplayFrame::new(
            2,
            2,
            8,
            vec![
                30, 20, 10, 255, 60, 50, 40, 255, 90, 80, 70, 255, 120, 110, 100, 255,
            ],
        )
        .unwrap();
        tab.current_frame = Some(region_frame);
        tab.current_region = Some(RenderRegion {
            roi: visualysium_core::RectI {
                x: 2,
                y: 2,
                width: 2,
                height: 2,
            },
            mip: 0,
        });
        assert_eq!(tab.sample_rgb([2.4, 2.9]), Some([10, 20, 30]));
        assert_eq!(tab.sample_rgb([3.5, 3.1]), Some([100, 110, 120]));
        assert_eq!(tab.sample_rgb([-0.1, 2.0]), None);
        assert_eq!(tab.sample_rgb([4.0, 2.0]), None);
        assert_eq!(tab.sample_rgb([f64::NAN, 1.0]), None);
    }
    #[test]
    fn independent_sessions_selection_and_closed_result_rejection() {
        let mut tabs = Tabs::default();
        let a = tabs.add("a".into(), None);
        tabs.get_mut(a).unwrap().session = Some(Box::new(crate::editor::blank(13, 17).unwrap()));
        let b = tabs.add("b".into(), None);
        tabs.get_mut(b).unwrap().session = Some(Box::new(crate::editor::blank(23, 29).unwrap()));
        let first = tabs
            .get_mut(a)
            .unwrap()
            .session
            .as_ref()
            .unwrap()
            .snapshot();
        let identity = FrameIdentity::new(a, 1, &first, None, 0);
        tabs.get_mut(a).unwrap().expected = Some(identity.clone());
        assert!(!tabs.get_mut(b).unwrap().accepts(&identity));
        tabs.active = Some(a);
        assert_eq!(tabs.active, Some(a));
        assert_eq!(tabs.active().unwrap().dimensions(), Some([13, 17]));
        tabs.remove(a);
        assert!(tabs.get_mut(a).is_none());
        assert_eq!(tabs.active, Some(b));
        let c = tabs.add("c".into(), None);
        assert_ne!(a, c);
    }
    #[test]
    fn superseded_open_is_rejected_and_view_cannot_dirty_saved_history() {
        let mut tab = Tab::loading(1, "a".into(), None);
        assert!(tab.accepts_open(0));
        tab.serial += 1;
        assert!(!tab.accepts_open(0));
        assert!(tab.accepts_open(1));
        tab.job_cancel.cancel();
        assert!(!tab.accepts_open(1));
        let mut session = crate::editor::blank(20, 20).unwrap();
        let revision = session.document.revision();
        assert!(!session.document.project_dirty().unwrap());
        session.view.pan_by([10., 20.]);
        session.view.fit();
        assert_eq!(session.document.revision(), revision);
        assert!(!session.document.project_dirty().unwrap());
    }
}
