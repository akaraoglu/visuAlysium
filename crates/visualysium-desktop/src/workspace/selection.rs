//! Selection lifecycle on the GTK owner; all evaluation and readback is queued.
use super::*;
use crate::selection::{Coverage, Request, Shape};
use std::sync::Arc;

fn apply_prepared_selection(tab: &mut Tab) -> Option<Result<(), CoreError>> {
    let Some(prepared) = tab.selection_preview.as_ref() else {
        return Some(Err(CoreError::StalePreimage));
    };
    tab.selection_apply_pending = Arc::strong_count(prepared) > 1;
    if tab.selection_apply_pending {
        return None;
    }
    let result = tab
        .session
        .as_mut()
        .ok_or(CoreError::StalePreimage)
        .and_then(|s| {
            s.document
                .apply_selection(prepared.as_ref(), &tab.selection_cancel)
                .map(|_| ())
        });
    if result.is_ok() {
        tab.selection_preview = None;
    } else {
        tab.selection_cancel = CancelToken::default();
    }
    Some(result)
}

impl Workspace {
    pub(super) fn selection_controls(self: &Rc<Self>, panel: &gtk::Box, id: &'static str) {
        for (label, name) in [
            ("Select shape / seed", "selection-select"),
            ("Preview modification", "selection-preview"),
        ] {
            let button = gtk::Button::with_label(label);
            button.set_widget_name(name);
            let weak = Rc::downgrade(self);
            button.connect_clicked(move |_| {
                if let Some(ui) = weak.upgrade() {
                    if label == "Select shape / seed" {
                        ui.select_numeric(id);
                    } else {
                        ui.preview_modification(id);
                    }
                }
            });
            panel.append(&button);
        }
        for action in ["selection-apply", "selection-cancel", "selection-copy"] {
            panel.append(&self.button(action, None));
        }
        let legend = gtk::Label::new(Some("No selection · edits use full canvas"));
        legend.set_widget_name("selection-legend");
        legend.set_wrap(true);
        legend.set_xalign(0.);
        panel.append(&legend);
        let weak = Rc::downgrade(self);
        if let Some(dropdown) = instruments::widgets(panel.upcast_ref())
            .into_iter()
            .filter_map(|w| w.downcast::<gtk::DropDown>().ok())
            .find(|d| d.tooltip_text().as_deref() == Some("Selection display"))
        {
            dropdown.connect_selected_notify(move |d| {
                if let Some(ui) = weak.upgrade() {
                    ui.selection_mode.set(d.selected());
                    ui.sync_selection_display();
                }
            });
        }
    }
    pub(super) fn select_numeric(self: &Rc<Self>, id: &'static str) {
        self.read_local_numbers(id);
        self.select_local();
    }
    pub(super) fn select_local(self: &Rc<Self>) {
        let id = self.active_tool.get();
        let combine = match self.tool_choice_index(id, "Combination") {
            1 => SelectionCombine::Add,
            2 => SelectionCombine::Subtract,
            3 => SelectionCombine::Intersect,
            _ => SelectionCombine::Replace,
        };
        let draft = self.local.borrow().clone();
        let shape = match id {
            "marquee" => {
                let Some(r) = draft.rect else { return };
                Shape::Rectangle {
                    min: [r[0], r[1]],
                    max: [r[0] + r[2], r[1] + r[3]],
                    ellipse: self.tool_choice_index(id, "Shape") == 1,
                }
            }
            "freehand" => Shape::Polygon(draft.points),
            "contiguous" => {
                let Some(p) = draft.cursor else { return };
                if p.iter()
                    .any(|n| !n.is_finite() || *n < 0. || *n > f64::from(u32::MAX))
                {
                    self.message("Seed must be inside the canvas.");
                    return;
                }
                let sampling = if self.tool_choice_index(id, "Sample source") == 1 {
                    SelectionSampling::Merged
                } else {
                    let Some(layer) = self
                        .tabs
                        .borrow()
                        .active()
                        .and_then(|t| t.session.as_ref())
                        .and_then(|s| s.selected)
                    else {
                        return;
                    };
                    SelectionSampling::CurrentLayer(layer)
                };
                Shape::Contiguous {
                    seed: p.map(|v| v.floor() as u32),
                    tolerance: self.tool_value(id, "Tolerance") as f32,
                    sampling,
                }
            }
            _ => return,
        };
        self.request_selection(Request::Shape(shape, combine), false);
    }
    fn preview_modification(self: &Rc<Self>, id: &'static str) {
        let tab = self.tabs.borrow().active;
        let generation = Rc::new(Cell::new(0));
        let dialog = gtk::Window::builder()
            .title("Modify selection")
            .transient_for(&self.window)
            .default_width(360)
            .build();
        dialog.set_widget_name("selection-modification-window");
        let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
        for side in [
            gtk::PositionType::Left,
            gtk::PositionType::Right,
            gtk::PositionType::Top,
            gtk::PositionType::Bottom,
        ] {
            match side {
                gtk::PositionType::Left => content.set_margin_start(16),
                gtk::PositionType::Right => content.set_margin_end(16),
                gtk::PositionType::Top => content.set_margin_top(16),
                _ => content.set_margin_bottom(16),
            }
        }
        let kind = self.tool_choice_index(id, "Modify");
        if kind <= 2 {
            let name = if kind == 0 {
                "Feather σ (px)"
            } else {
                "Grow / Shrink radius (px)"
            };
            let value = tools::number(
                &content,
                name,
                0.,
                if kind == 0 { 128. } else { 512. },
                self.tool_value(id, name),
                if kind == 0 { 0.1 } else { 1. },
            );
            if let Some(original) = self.tool_spin(id, name) {
                value.connect_value_changed(move |value| original.set_value(value.value()));
            }
        }
        let note = gtk::Label::new(Some(
            "Preview retains document and undo history. Apply commits one selection edit. Cancel keeps the previous selection.",
        ));
        note.set_wrap(true);
        content.append(&note);
        for (label, operation) in [("Preview", 0), ("Apply", 1), ("Cancel", 2)] {
            let button = gtk::Button::with_label(label);
            let weak = Rc::downgrade(self);
            let window = dialog.downgrade();
            let generation = generation.clone();
            button.connect_clicked(move |_| {
                if let Some(ui) = weak.upgrade() {
                    if ui.tabs.borrow().active != tab
                        || ui
                            .tabs
                            .borrow()
                            .active()
                            .is_none_or(|t| t.selection_serial != generation.get())
                    {
                        return;
                    }
                    let close = match operation {
                        0 => {
                            ui.prepare_modification(id);
                            generation
                                .set(ui.tabs.borrow().active().map_or(0, |t| t.selection_serial));
                            false
                        }
                        1 => ui.apply_selection_preview(),
                        _ => {
                            ui.cancel_selection();
                            true
                        }
                    };
                    if close {
                        if let Some(window) = window.upgrade() {
                            window.close();
                        }
                    }
                }
            });
            content.append(&button);
        }
        let weak = Rc::downgrade(self);
        let closing_generation = generation.clone();
        dialog.connect_close_request(move |_| {
            if let Some(ui) = weak.upgrade() {
                if ui.tabs.borrow().active == tab
                    && ui
                        .tabs
                        .borrow()
                        .active()
                        .is_some_and(|t| t.selection_serial == closing_generation.get())
                {
                    ui.cancel_selection();
                }
            }
            glib::Propagation::Proceed
        });
        dialog.set_child(Some(&content));
        dialog.present();
        self.prepare_modification(id);
        generation.set(
            self.tabs
                .borrow()
                .active()
                .map_or(0, |t| t.selection_serial),
        );
    }
    fn prepare_modification(self: &Rc<Self>, id: &'static str) {
        let mut finish = SelectionFinish::default();
        let request = match self.tool_choice_index(id, "Modify") {
            0 => {
                finish.feather_sigma = self.tool_value(id, "Feather σ (px)");
                Request::Modify(finish)
            }
            1 | 2 => {
                let radius = self.tool_value(id, "Grow / Shrink radius (px)") as i16;
                finish.radius = if self.tool_choice_index(id, "Modify") == 2 {
                    -radius
                } else {
                    radius
                };
                Request::Modify(finish)
            }
            3 => {
                finish.invert = true;
                Request::Modify(finish)
            }
            4 => Request::All,
            _ => Request::Clear,
        };
        self.request_selection(request, true);
    }
    pub(super) fn request_selection(self: &Rc<Self>, request: Request, preview: bool) {
        if !preview {
            let weak = Rc::downgrade(self);
            let saved = request.clone();
            if self.review_redo_branch(move || {
                if let Some(ui) = weak.upgrade() {
                    ui.request_selection(saved.clone(), preview);
                }
            }) {
                return;
            }
        }
        if !self.finish_input() {
            return;
        }
        let job = {
            let mut tabs = self.tabs.borrow_mut();
            let Some(t) = tabs.active_mut() else { return };
            let Some(s) = t.session.as_ref() else { return };
            t.selection_cancel.cancel();
            t.selection_cancel = CancelToken::default();
            t.selection_serial += 1;
            t.selection_pending = true;
            t.selection_apply_pending = false;
            t.selection_preview = None;
            let snapshot = s.document.snapshot();
            let identity =
                FrameIdentity::new(t.id, t.selection_serial, &snapshot, None, s.view.epoch);
            Job {
                tab: t.id,
                ticket: t.selection_serial,
                cancel: t.selection_cancel.clone(),
                task: Task::Selection {
                    identity,
                    snapshot,
                    request,
                    preview,
                },
            }
        };
        if let Err(e) = self.worker.borrow_mut().enqueue(job) {
            self.message(&e);
            if let Some(t) = self.tabs.borrow_mut().active_mut() {
                t.selection_pending = false;
            }
        }
        self.schedule_active();
        self.refresh(false);
    }
    pub(super) fn cancel_selection(self: &Rc<Self>) -> bool {
        let cancelled = {
            let mut tabs = self.tabs.borrow_mut();
            let Some(t) = tabs.active_mut() else {
                return false;
            };
            let had = t.selection_pending || t.selection_preview.is_some();
            t.selection_cancel.cancel();
            t.selection_serial += 1;
            t.selection_pending = false;
            t.selection_apply_pending = false;
            t.selection_preview = None;
            had
        };
        if cancelled {
            self.schedule_active();
            self.refresh(false);
        }
        cancelled
    }
    pub(super) fn apply_selection_preview(self: &Rc<Self>) -> bool {
        let weak = Rc::downgrade(self);
        if self.review_redo_branch(move || {
            if let Some(ui) = weak.upgrade() {
                ui.apply_selection_preview();
            }
        }) {
            return false;
        }
        let result = {
            let mut tabs = self.tabs.borrow_mut();
            let Some(t) = tabs.active_mut() else {
                return false;
            };
            apply_prepared_selection(t)
        };
        match result {
            Some(Ok(())) => {
                if let Some(t) = self.tabs.borrow_mut().active_mut() {
                    if let (Some(s), Some(c)) =
                        (t.session.as_ref(), t.selection_preview_coverage.take())
                    {
                        t.selection_coverage = Some((s.document.snapshot().state_id, c));
                    }
                }
                self.local.borrow_mut().clear_selection_shape();
                self.schedule_active();
                self.refresh(true);
                true
            }
            Some(Err(e)) => {
                self.message(&format!("Selection was not applied: {e}"));
                self.schedule_active();
                self.refresh(false);
                false
            }
            None => {
                self.message("Applying after coverage readback finishes…");
                self.refresh(false);
                false
            }
        }
    }
    pub(super) fn schedule_selection_display(&self) {
        let job = {
            let tabs = self.tabs.borrow();
            let Some(t) = tabs.active() else { return };
            let (Some(identity), Some(s)) = (t.expected.clone(), t.session.as_ref()) else {
                return;
            };
            Job {
                tab: t.id,
                ticket: identity.serial,
                cancel: t.render_cancel.clone(),
                task: Task::SelectionDisplay {
                    identity,
                    snapshot: s.document.snapshot(),
                    prepared: t.selection_preview.clone(),
                },
            }
        };
        if let Err(e) = self.worker.borrow_mut().enqueue(job) {
            self.message(&e);
        }
    }
    pub(super) fn selection_completed(self: &Rc<Self>, done: Finished) {
        let mut reschedule = false;
        let mut rebuild = false;
        let mut error = None;
        {
            let mut tabs = self.tabs.borrow_mut();
            let active = tabs.active == Some(done.tab);
            let Some(t) = tabs.get_mut(done.tab) else {
                return;
            };
            match done.completion {
                Completion::Selection {
                    identity,
                    preview,
                    result,
                } => {
                    rebuild = true;
                    let valid = t.accepts_selection(&identity);
                    if !valid {
                        if t.selection_serial == identity.serial {
                            t.selection_pending = false;
                        }
                        return;
                    }
                    t.selection_pending = false;
                    if !active {
                        return;
                    }
                    match result {
                        Ok((prepared, coverage)) => {
                            if preview {
                                t.selection_preview = Some(prepared);
                                t.selection_preview_coverage = Some(coverage);
                            } else if let Ok(prepared) = Arc::try_unwrap(prepared) {
                                let s = t.session.as_mut().unwrap();
                                match s.document.apply_selection(prepared, &t.selection_cancel) {
                                    Ok(_) => {
                                        t.selection_coverage =
                                            Some((s.document.snapshot().state_id, coverage))
                                    }
                                    Err(e) => error = Some(e.to_string()),
                                }
                            }
                            reschedule = true;
                        }
                        Err(e) => error = Some(e),
                    }
                }
                Completion::SelectionDisplay { identity, result } => {
                    if !t.accepts(&identity) {
                        return;
                    }
                    match result {
                        Ok((display, coverage)) => {
                            if let Some(coverage) = coverage {
                                t.selection_coverage = Some((identity.state, coverage));
                            }
                            t.selection_display = display.map(|d| {
                                (
                                    identity,
                                    [
                                        d.overlay.texture().upcast(),
                                        d.contour.texture().upcast(),
                                        d.alternate.texture().upcast(),
                                    ],
                                    d.region,
                                )
                            });
                        }
                        Err(e) => {
                            t.selection_display = None;
                            error = Some(e);
                        }
                    }
                }
                _ => return,
            }
        }
        if reschedule {
            self.local.borrow_mut().clear_selection_shape();
            self.schedule_active();
        }
        if let Some(e) = error {
            self.message(&format!(
                "Selection failed: {e}. Existing selection is retained."
            ));
        }
        self.refresh(rebuild);
    }
    pub(super) fn selection_tick(self: &Rc<Self>) {
        let ready = self.tabs.borrow().active().is_some_and(|t| {
            t.selection_apply_pending
                && t.selection_preview
                    .as_ref()
                    .is_some_and(|p| Arc::strong_count(p) == 1)
        });
        if ready {
            self.apply_selection_preview();
        }
        self.selection_phase.set(!self.selection_phase.get());
        self.sync_selection_display();
    }
    pub(super) fn sync_selection_display(&self) {
        let tabs = self.tabs.borrow();
        let tab = tabs.active();
        let display = tab
            .and_then(|t| {
                t.selection_display.as_ref().filter(|(id, _, _)| {
                    t.accepts(id)
                        && t.session.as_ref().is_some_and(|s| {
                            let snapshot = s.document.snapshot();
                            let c = snapshot.state.canvas();
                            let region = s.view.render_region(
                                [c.width, c.height],
                                [
                                    f64::from(self.canvas.width().max(1)),
                                    f64::from(self.canvas.height().max(1)),
                                ],
                                self.canvas.scale_factor(),
                            );
                            snapshot.document == id.document
                                && snapshot.revision == id.revision
                                && snapshot.state_id == id.state
                                && region == id.region
                        })
                })
            })
            .map(|(_, textures, region)| {
                let animated =
                    gtk::Settings::default().is_none_or(|s| s.is_gtk_enable_animations());
                let at = if self.selection_mode.get() == 2 {
                    0
                } else if self.selection_mode.get() == 0 && animated && self.selection_phase.get() {
                    2
                } else {
                    1
                };
                (textures[at].clone(), *region)
            });
        self.canvas.set_selection_display(display);
        let coverage = tab.and_then(|t| t.session.as_ref().map(|s| (t, s))).map_or(
            Coverage::None,
            |(t, s)| {
                if t.selection_preview.is_some() {
                    return t.selection_preview_coverage.unwrap_or(Coverage::Unknown);
                }
                let snap = s.document.snapshot();
                t.selection_coverage
                    .filter(|(state, _)| *state == snap.state_id)
                    .map(|(_, c)| c)
                    .unwrap_or_else(|| {
                        if snap.state.selection().is_some_and(|m| m.enabled) {
                            Coverage::Unknown
                        } else {
                            Coverage::None
                        }
                    })
            },
        );
        let pending = tab.is_some_and(|t| t.selection_pending);
        let preview = tab.is_some_and(|t| t.selection_preview.is_some());
        for id in ["marquee", "freehand", "contiguous"] {
            if let Some(panel) = self.tool_pages.child_by_name(id) {
                for w in instruments::widgets(&panel) {
                    if w.widget_name() == "selection-legend" {
                        if let Some(label) = w.downcast_ref::<gtk::Label>() {
                            label.set_text(&format!(
                                "{}{}{}{}",
                                coverage.label(),
                                if pending { " · Preparing…" } else { "" },
                                if preview {
                                    " · Preview; Apply or Cancel"
                                } else {
                                    ""
                                },
                                if self.selection_mode.get() == 2 {
                                    " · Accent opacity = 35% × coverage"
                                } else {
                                    ""
                                }
                            ));
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod transition_tests {
    use super::*;

    #[test]
    fn pending_and_failed_selection_apply_never_authorize_continuation() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../visualysium-formats/tests/data/common-raster/rgba16.png");
        let cancel = CancelToken::default();
        let Opened::Editable(session) = open(&path, &cancel).unwrap() else {
            panic!()
        };
        let snapshot = session.document.snapshot();
        let history = session.document.capture_project().unwrap();
        let scratch = MemoryBlobStore::default();
        let renderer = Renderer::new(
            RendererConfig {
                threads: 1,
                ..Default::default()
            },
            Arc::new(MemoryBlobStore::default()),
            None,
        )
        .unwrap();
        let prepared = prepare_selection(
            &snapshot,
            Request::All.borrowed([2, 1]),
            &renderer,
            &scratch,
            &ResourceLimits::default(),
            &cancel,
        )
        .unwrap();
        let mut tab = Tab::loading(1, "photo".into(), Some(path));
        tab.session = Some(session);
        let preview = Arc::new(prepared);
        tab.selection_preview = Some(preview.clone());
        assert!(apply_prepared_selection(&mut tab).is_none());
        assert!(tab.selection_apply_pending);
        drop(preview);
        tab.selection_cancel.cancel();
        assert!(apply_prepared_selection(&mut tab).unwrap().is_err());
        assert!(tab.selection_preview.is_some());
        assert!(!tab.selection_apply_pending);
        let document = &tab.session.as_ref().unwrap().document;
        assert_eq!(document.revision(), snapshot.revision);
        assert_eq!(document.snapshot().state_id, snapshot.state_id);
        let after = document.capture_project().unwrap();
        assert_eq!(after.history().len(), history.history().len());
        assert_eq!(after.cursor(), history.cursor());
        apply_prepared_selection(&mut tab).unwrap().unwrap();
        assert!(tab.selection_preview.is_none());
    }
}
