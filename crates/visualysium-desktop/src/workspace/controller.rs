use super::*;

pub(super) struct FitFrame {
    pub(super) identity: FrameIdentity,
    pub(super) current: gdk::Texture,
    before: gdk::Texture,
}
impl FitFrame {
    fn capture(identity: &FrameIdentity, tab: &Tab) -> Option<Self> {
        // Charge the existing UI reservations while retaining one pair for the active tab.
        const MAX_FIT_BYTES: u64 = 16 * 1024 * 1024;
        let current = tab.current.as_ref()?;
        let before = tab.before.as_ref()?;
        let bytes = [current, before]
            .iter()
            .map(|texture| texture.width() as u64 * texture.height() as u64 * 4)
            .sum::<u64>();
        (tab.before_region == Some(identity.region) && bytes <= MAX_FIT_BYTES).then(|| Self {
            identity: identity.clone(),
            current: current.clone(),
            before: before.clone(),
        })
    }
}

fn next_secondary_open(
    queue: &mut std::collections::VecDeque<PathBuf>,
    busy: bool,
) -> Option<PathBuf> {
    if busy {
        return None;
    }
    queue.pop_front()
}

impl Workspace {
    pub(super) fn editable_photo_ready(&self) -> bool {
        self.is_single_view()
            && !self.replacement_in_progress()
            && !self.active_move_reserved()
            && self.provisional.ticket().is_none()
            && self.tabs.borrow().active().is_some_and(|t| {
                !t.opening
                    && t.readonly.is_none()
                    && !t.saving
                    && (t.session.is_some()
                        || t.viewing.as_ref().is_some_and(|v| v.preparing.is_none()))
            })
    }

    pub(super) fn reason(&self, id: &str) -> Option<String> {
        let a = actions::get(id);
        if let Some(r) = a.unavailable {
            return Some(r.into());
        }
        if self.active_move_reserved()
            && (matches!(id, "save" | "save-as" | "edit-image" | "undo" | "redo")
                || matches!(a.context, "Tools" | "Layer" | "Adjustments" | "Selection"))
        {
            return Some("Wait for the file move to finish.".into());
        }
        if id == "copy-active-image" {
            return self.active_image().err().map(str::to_owned);
        }
        if id == "edit-image" {
            let ready = self.viewer.get() && self.editable_photo_ready();
            return (!ready).then(|| "Open an editable photograph in Viewer first.".into());
        }
        if id == "editor" && !self.has_retained_photo() {
            return Some("Open a photograph first.".into());
        }
        if matches!(id, "browser" | "viewer" | "editor") && self.navigation_busy() {
            return Some("Wait for the current operation to finish.".into());
        }
        if id == "filmstrip" {
            return self.filmstrip_unavailable().map(str::to_owned);
        }
        let mode = self.active_page();
        if id.starts_with("compare-pane-") {
            return (mode != "compare").then(|| "Open Comparison to select a pane.".into());
        }
        if mode != "editor" && id == "panels" {
            return Some("Switch to Editor to use this document action.".into());
        }
        if mode == "compare"
            && [
                "close",
                "fullscreen",
                "properties",
                "histogram",
                "smoothing",
            ]
            .contains(&id)
        {
            return None;
        }
        if mode == "compare" && ["previous-image", "next-image"].contains(&id) {
            return (!self.comparison.fullscreen.get()).then(||"Use numbered panes in the grid; Previous / Next switches fullscreen candidates.".into());
        }
        if mode == "compare" && comparison::view_action(id) {
            return self.comparison_view_reason();
        }
        if self.viewer.get() && ["before", "wipe", "hold-before"].contains(&id) {
            return Some("Open Edit Image to compare before and after.".into());
        }
        if self.viewer.get() && ["undo", "redo"].contains(&id) {
            return Some("Open Edit Image to use this action.".into());
        }
        if self.replacement_in_progress()
            && [
                "open",
                "new",
                "open-selected",
                "previous-image",
                "next-image",
                "close",
            ]
            .contains(&id)
            && (!matches!(id, "previous-image" | "next-image") || self.replacement_busy())
        {
            return Some("Wait for the current image replacement.".into());
        }
        if id == "cancel-work" && self.replacement_load.get().is_some() {
            return None;
        }
        if self.replacement_origin.borrow().is_some()
            && matches!(id, "save" | "save-as" | "export" | "viewer")
        {
            return Some("Wait for the photograph to finish opening.".into());
        }
        if mode != "editor"
            && [
                "View",
                "Canvas",
                "History",
                "Selection",
                "Layer",
                "Adjustments",
                "Compare",
            ]
            .contains(&a.context)
        {
            return Some("Switch to Editor to use this document action.".into());
        }
        if id == "keep-view" {
            return (mode != "editor" || !self.viewer.get())
                .then(|| "Open Image Viewer to keep zoom and pan across photos.".into());
        }
        if ["viewer", "histogram", "properties", "smoothing"].contains(&id) {
            return (mode != "editor").then(|| "Open the image workspace first.".into());
        }
        if a.context == "Tools" {
            return (mode != "editor").then(|| "Switch to Editor to select an editor tool.".into());
        }
        if [
            "new",
            "open",
            "open-folder",
            "browser",
            "editor",
            "comparison",
            "browser-nav",
            "quit",
            "search",
            "help",
            "fullscreen",
            "focus-next",
            "focus-prev",
            "history",
            "presets",
            "batch",
            "preferences",
            "shortcuts",
            "recovery",
            "about",
            "export",
        ]
        .contains(&id)
        {
            return None;
        }
        if [
            "open-selected",
            "compare-selected",
            "location",
            "folder-back",
            "folder-forward",
            "folder-up",
            "folder-refresh",
        ]
        .contains(&id)
        {
            return match id {
                "compare-selected" => {
                    let count = if self.is_browser() {
                        let images = self.browser.selected_images().len();
                        if images != self.browser.selected().len() {
                            return Some("Only photos can be compared.".into());
                        }
                        images
                    } else {
                        self.film_selected_paths().len()
                    };
                    (!(2..=4).contains(&count)).then(|| "Select 2–4 files to compare.".into())
                }
                "open-selected" => self
                    .browser
                    .primary_photo()
                    .is_none()
                    .then(|| "Select a photo to open.".into()),
                "location" => {
                    (!self.is_browser()).then(|| "Switch to Browser to edit its location.".into())
                }
                "folder-back" => self.browser.history_reason(-1),
                "folder-forward" => self.browser.history_reason(1),
                _ => self.browser.folder_reason(id == "folder-up"),
            };
        }
        let tabs = self.tabs.borrow();
        let Some(t) = tabs.active() else {
            return Some("Open or create a document first.".into());
        };
        if id == "close" {
            return t
                .saving
                .then(|| "Wait for the current native save receipt.".into());
        }
        if id == "previous-image" || id == "next-image" {
            if self.is_browser() {
                return Some("Switch to Viewer or Edit to navigate images.".into());
            }
            return self
                .navigation_path()
                .as_ref()
                .and_then(|path| self.browser.adjacent_path(path, id == "next-image"))
                .is_none()
                .then(|| "No adjacent file in the current sorted / filtered folder list.".into());
        }
        if id == "cancel-work" {
            return (t.pending_since.is_none() && !t.saving && !t.opening)
                .then(|| "No background operation is pending.".into());
        }
        if id == "retry" {
            return t
                .error
                .is_none()
                .then(|| "No failed operation to retry.".into());
        }
        if t.dimensions().is_none() {
            return Some("The document is opening or could not be opened.".into());
        }
        if [
            "fit",
            "actual",
            "toggle-actual",
            "zoom-in",
            "zoom-out",
            "zoom-200",
            "zoom-300",
            "zoom-400",
            "pan",
            "pan-left",
            "pan-right",
            "pan-up",
            "pan-down",
            "panels",
        ]
        .contains(&id)
        {
            return None;
        }
        if t.readonly.is_some() {
            return Some("This photograph is read only.".into());
        }
        if ["save", "save-as"].contains(&id) && t.session.is_none() {
            if let Some(viewing) = &t.viewing {
                return viewing
                    .preparing
                    .is_some()
                    .then(|| "The photograph is being prepared.".into());
            }
        }
        let Some(s) = t.session.as_ref() else {
            return Some("No editable document.".into());
        };
        if ["before", "wipe", "hold-before"].contains(&id) {
            return t
                .before
                .is_none()
                .then(|| "The opening reference is still rendering.".into());
        }
        if ["save", "save-as"].contains(&id) {
            return if t.saving {
                Some("A native save is already pending.".into())
            } else if t.selection_apply_pending {
                Some("Wait for the selection Apply to finish.".into())
            } else if s.has_draft() {
                Some("Commit or cancel the active adjustment first.".into())
            } else {
                None
            };
        }
        if id == "undo" || id == "redo" {
            if s.has_draft() {
                return Some("Commit or cancel the active adjustment first.".into());
            }
            return match s.document.capture_project() {
                Ok(c)
                    if (id == "undo" && c.cursor() > 0)
                        || (id == "redo" && c.cursor() < c.history().len()) =>
                {
                    None
                }
                _ => Some(format!(
                    "No {} history is available.",
                    if id == "undo" { "earlier" } else { "later" }
                )),
            };
        }
        if a.context == "Selection" {
            return match id {
                "selection-copy" => Some(
                    if t.selection_coverage.is_some_and(|(state, c)| {
                        state == s.document.snapshot().state_id
                            && c == crate::selection::Coverage::Empty
                    }) {
                        "Empty selection has no coverage to copy."
                    } else {
                        "Selection-aware precision clipboard is unavailable; no image is copied."
                    }
                    .into(),
                ),
                "selection-apply" => (t.selection_preview.is_none() || t.selection_pending)
                    .then(|| "Prepare a selection preview first.".into()),
                "selection-cancel" => (!t.selection_pending && t.selection_preview.is_none())
                    .then(|| "No selection preview is pending.".into()),
                _ => s
                    .has_draft()
                    .then(|| "Commit or cancel the adjustment first.".into()),
            };
        }
        let Some(layer) = s.selected_layer() else {
            return Some("Select a layer first.".into());
        };
        if !s.editable_target() {
            return Some("The selected layer or an ancestor is locked.".into());
        }
        if ["rename", "duplicate", "delete-layer"].contains(&id) {
            return None;
        }
        if id == "layer-up" || id == "layer-down" {
            let state = s.snapshot().state;
            let Some((parent, at)) = editor::position(&state, layer.id) else {
                return Some("Invalid layer position.".into());
            };
            if (id == "layer-up" && at == 0)
                || (id == "layer-down" && at + 1 == editor::siblings(&state, parent).len())
            {
                return Some("The layer is already at this boundary.".into());
            }
            return None;
        }
        if id == "add-adjustment" {
            return s
                .operations()
                .is_none()
                .then(|| "Choose a raster or adjustment layer as the target.".into());
        }
        if [
            "remove-adjustment",
            "reset-adjustment",
            "duplicate-adjustment",
            "adjustment-up",
            "adjustment-down",
        ]
        .contains(&id)
        {
            let Some(op) = s.operation.and_then(|at| s.operations()?.get(at).cloned()) else {
                return Some("Select an adjustment first.".into());
            };
            let at = s.operation.expect("selected operation");
            if (id == "adjustment-up" && at == 0)
                || (id == "adjustment-down" && at + 1 == s.operations().map_or(0, |ops| ops.len()))
            {
                return Some("The adjustment is already at this stack boundary.".into());
            }
            if id == "reset-adjustment" && editor::reset_operation(&op.kind).is_none() {
                return Some(
                    "The saved adjustment is preserved; its parameter editor is still required."
                        .into(),
                );
            }
        }
        None
    }
    pub(super) fn dispatch(self: &Rc<Self>, id: &str) {
        let id = actions::get(id).id;
        if let Some(reason) = self.reason(id) {
            self.message(&reason);
            return;
        }
        if self.is_compare() && ["close", "fullscreen"].contains(&id) {
            if id == "close" {
                self.comparison_fullscreen(false);
                self.set_mode("browser");
            } else {
                self.comparison_fullscreen(!self.comparison.fullscreen.get());
            }
            return;
        }
        if self.is_compare()
            && (comparison::view_action(id)
                || [
                    "properties",
                    "histogram",
                    "smoothing",
                    "previous-image",
                    "next-image",
                ]
                .contains(&id))
        {
            self.comparison_action(id);
            return;
        }
        if [
            "add-adjustment",
            "reset-adjustment",
            "duplicate-adjustment",
            "remove-adjustment",
            "adjustment-up",
            "adjustment-down",
        ]
        .contains(&id)
            && !self.finish_input()
        {
            return;
        }
        if actions::get(id).context == "Tools" {
            self.select_tool(id);
            return;
        }
        match id {
            "browser" => {
                self.back_to_browser();
            }
            "editor" => {
                self.set_mode("editor");
                self.set_viewer(true);
                self.resume_prepared_action();
            }
            "viewer" | "edit-image" | "histogram" | "properties" | "smoothing" | "keep-view" => {
                self.instrument_command(id)
            }
            "comparison" => self.set_mode("compare"),
            "open-folder" => self.folder_dialog(),
            "location" => self.browser.edit_location(),
            "folder-back" => self.folder_history(-1),
            "folder-forward" => self.folder_history(1),
            "folder-up" => self.folder_up(),
            "folder-refresh" => self.folder_refresh(),
            "browser-nav" => self.toggle_browser_nav(),
            "open-selected" => self.open_selected(),
            "compare-selected" if self.allow_context_compare() => self.compare_selected(),
            "previous-image" => self.adjacent_image(false),
            "next-image" => self.adjacent_image(true),
            "filmstrip" => {
                self.browser
                    .filmstrip_requested
                    .set(!self.browser.filmstrip_requested.get());
                self.sync_filmstrip();
            }
            "new" => self.new_dialog(),
            "open" => self.open_dialog(),
            "save" => self.save_active(false),
            "save-as" => self.save_active(true),
            "close" => {
                let id = self.tabs.borrow().active;
                if let Some(id) = id {
                    self.request_close(id);
                }
            }
            "quit" => {
                if self.is_compare() {
                    self.comparison_fullscreen(false);
                    self.set_mode("browser");
                }
                self.window.close();
            }
            "select-all" => self.request_selection(crate::selection::Request::All, false),
            "deselect" => self.request_selection(crate::selection::Request::Clear, false),
            "selection-invert" => self.request_selection(
                crate::selection::Request::Modify(SelectionFinish {
                    invert: true,
                    ..Default::default()
                }),
                false,
            ),
            "selection-apply" => {
                self.apply_selection_preview();
            }
            "selection-cancel" => {
                self.cancel_selection();
            }
            "undo" | "redo" => {
                self.cancel_selection();
                self.edit_now(|s| s.undo(id == "redo"), true);
            }
            "copy-active-image" => self.copy_active_image(),
            "search" => self.search_dialog(),
            "help" => self.workflow_help(),
            "about" => self.about_workflow(),
            "history" => self.history_dialog(),
            "presets" => self.presets_dialog(),
            "batch" => {
                for path in self.browser.selected_images() {
                    if !self.batch_inputs.borrow().contains(&path) {
                        self.batch_inputs.borrow_mut().push(path);
                    }
                }
                self.batch_dialog();
            }
            "export" => self.export_dialog(),
            "preferences" => self.preferences_dialog(),
            "shortcuts" => self.shortcuts_dialog(),
            "recovery" => self.recovery_dialog(),
            "fullscreen" => {
                if self.window.is_fullscreen() {
                    self.window.unfullscreen();
                } else {
                    self.window.fullscreen();
                }
            }
            "panels" => {
                if self.viewer.get() {
                    self.set_viewer(false);
                    return;
                }
                let hidden = !self.panels_hidden.get();
                self.panels_hidden.set(hidden);
                self.rail.set_visible(!hidden);
                self.show_inspector(!hidden);
            }
            "focus-next" => self.focus_region(false),
            "focus-prev" => self.focus_region(true),
            "fit" => self.change_view(|v, _, _, _| v.fit()),
            "actual" => self.zoom_to(1.),
            "toggle-actual" => {
                let fit = self.tabs.borrow().active().is_some_and(|t| t.view().fit);
                if fit {
                    self.zoom_to(1.);
                } else {
                    self.change_view(|v, _, _, _| v.fit());
                }
            }
            "zoom-200" => self.zoom_to(2.),
            "zoom-300" => self.zoom_to(3.),
            "zoom-400" => self.zoom_to(4.),
            "zoom-in" | "zoom-out" => self.change_view(|v, d, size, scale| {
                let z = v.factor(d, size, scale)
                    * f64::from(scale)
                    * if id == "zoom-in" { 1.25 } else { 0.8 };
                v.zoom_at(z, [size[0] / 2., size[1] / 2.], d, size, scale);
            }),
            "pan" => {
                self.temporary_pan.set(true);
                self.canvas.grab_focus();
                self.canvas.set_cursor_from_name(Some("grab"));
            }
            "pan-left" => self.pan_view([32., 0.]),
            "pan-right" => self.pan_view([-32., 0.]),
            "pan-up" => self.pan_view([0., 32.]),
            "pan-down" => self.pan_view([0., -32.]),
            "before" | "wipe" => {
                if let Some(t) = self.tabs.borrow_mut().active_mut() {
                    let mode = if id == "before" { 1 } else { 2 };
                    if mode == 2 && t.comparison != 0 {
                        // Clicking the primary Before/After toggle while in Split OR Full returns cleanly to Off.
                        t.comparison = 0;
                    } else {
                        t.comparison = if t.comparison == mode { 0 } else { mode };
                    }
                }
                self.holding_before.set(false);
                self.clear_comparison_drag();
                self.refresh(false);
            }
            "hold-before" => {
                // Momentary hold is driven by key/button press+release; invoking as a bare
                // action never permanently latches Full Before.
                self.message(
                    "Hold \\ (backslash) to peek at the original photo, or use Before / after.",
                );
            }
            "rename" => self.rename_dialog(),
            "duplicate" => self.edit(move |s| s.duplicate(), true),
            "delete-layer" => self.edit(
                move |s| {
                    s.apply(EditCommand::RemoveLayer {
                        layer: s
                            .selected
                            .ok_or(CoreError::InvalidParameter("select a layer"))?,
                    })
                },
                true,
            ),
            "layer-up" | "layer-down" => self.edit(
                move |s| s.move_selected(if id == "layer-up" { -1 } else { 1 }),
                true,
            ),
            "add-adjustment" => {
                self.apply_viewer(false);
                let kind = editor::default_operation(self.adjust_kind.get());
                self.edit(move |s| s.add_operation(kind), true);
            }
            "remove-adjustment" => self.edit(
                move |s| {
                    s.apply(EditCommand::RemoveOperation {
                        layer: s.selected.ok_or(CoreError::InvalidParameter("layer"))?,
                        at: s
                            .operation
                            .ok_or(CoreError::InvalidParameter("operation"))?,
                    })
                },
                true,
            ),
            "duplicate-adjustment" => self.edit(move |s| s.duplicate_operation(), true),
            "adjustment-up" | "adjustment-down" => self.edit(
                move |s| s.reorder_operation(if id == "adjustment-up" { -1 } else { 1 }),
                true,
            ),
            "reset-adjustment" => self.edit(
                move |s| {
                    let mut op = s
                        .operation
                        .and_then(|at| s.operations()?.get(at).cloned())
                        .ok_or(CoreError::InvalidParameter("operation"))?;
                    op.kind = editor::reset_operation(&op.kind)
                        .ok_or(CoreError::InvalidParameter("parameter editor"))?;
                    s.set_operation(op, false)
                },
                true,
            ),
            "retry" => self.retry(),
            "cancel-work" => self.cancel_work(),
            _ => {}
        }
    }
    pub(super) fn edit(
        self: &Rc<Self>,
        edit: impl FnOnce(&mut editor::Session) -> Result<(), CoreError> + 'static,
        rebuild: bool,
    ) {
        let pending = Rc::new(RefCell::new(Some(edit)));
        let saved = pending.clone();
        let weak = Rc::downgrade(self);
        if self.review_redo_branch(move || {
            if let Some(ui) = weak.upgrade() {
                if let Some(edit) = saved.borrow_mut().take() {
                    ui.edit_now(edit, rebuild);
                }
            }
        }) {
            return;
        }
        if let Some(edit) = pending.borrow_mut().take() {
            self.edit_now(edit, rebuild);
        };
    }
    pub(super) fn edit_now(
        self: &Rc<Self>,
        edit: impl FnOnce(&mut editor::Session) -> Result<(), CoreError>,
        rebuild: bool,
    ) {
        self.cancel_selection();
        let previous = self
            .tabs
            .borrow()
            .active()
            .and_then(|t| t.session.as_ref())
            .and_then(|s| {
                s.operation
                    .and_then(|at| s.operations()?.get(at).map(|op| op.id))
            });
        let result = {
            let mut tabs = self.tabs.borrow_mut();
            tabs.active_mut()
                .and_then(|t| t.session.as_mut())
                .map(|s| edit(s))
        };
        match result {
            Some(Ok(())) => {
                // Auto-exit Full Before so slider/tool edits are immediately visible
                if let Some(tab) = self.tabs.borrow_mut().active_mut() {
                    if tab.comparison == 1 {
                        tab.comparison = 0;
                    }
                }
                self.schedule_active();
                self.refresh(rebuild);
                let selected = self
                    .tabs
                    .borrow()
                    .active()
                    .and_then(|t| t.session.as_ref())
                    .and_then(|s| {
                        s.operation
                            .and_then(|at| s.operations()?.get(at).map(|op| op.id))
                    });
                if rebuild && selected != previous {
                    if let Some(id) = selected {
                        self.focus_inspector_control(&format!("adjustment-value-{id:?}-0"));
                    }
                }
            }
            Some(Err(e)) => {
                self.message(&format!(
                    "Edit was not applied: {e}. The document and undo history are intact."
                ));
                self.refresh(false);
            }
            None => {}
        }
    }
    pub(super) fn cancel_draft(self: &Rc<Self>) {
        let draft = self
            .tabs
            .borrow()
            .active()
            .and_then(|t| t.session.as_ref())
            .is_some_and(|s| s.has_draft());
        if draft {
            self.edit(move |s| s.cancel(), true);
        }
    }
    pub(super) fn queue_secondary_open(self: &Rc<Self>, path: PathBuf) {
        let busy = self.replacement_in_progress()
            || self.close_prompt.get()
            || self.tabs.borrow().active().is_some_and(|tab| tab.saving);
        if !busy && self.secondary_opens.borrow().is_empty() {
            self.open_path(path);
            return;
        }
        self.secondary_opens.borrow_mut().push_back(path);
        self.schedule_queued_open();
    }

    pub(super) fn schedule_queued_open(&self) {
        if self.closed.get()
            || self.secondary_opens.borrow().is_empty()
            || self.queued_open_scheduled.replace(true)
        {
            return;
        }
        let weak = self.weak_self.clone();
        glib::idle_add_local_once(move || {
            let Some(ui) = weak.upgrade().filter(|ui| !ui.closed.get()) else {
                return;
            };
            ui.queued_open_scheduled.set(false);
            let busy = ui.replacement_in_progress()
                || ui.close_prompt.get()
                || ui.tabs.borrow().active().is_some_and(|tab| tab.saving);
            let path = next_secondary_open(&mut ui.secondary_opens.borrow_mut(), busy);
            if let Some(path) = path {
                ui.open_path(path);
                if !ui.replacement_in_progress() {
                    ui.schedule_queued_open();
                }
            }
        });
    }

    pub(super) fn open_path(self: &Rc<Self>, path: PathBuf) {
        self.browser.close_menus();
        if self.move_reserved(&path) {
            self.message("Wait for the file move to finish.");
            return;
        }
        if self
            .browser
            .directory_at(&path)
            .unwrap_or_else(|| path.is_dir())
        {
            self.open_folder(path);
            return;
        }
        if self.replacement_in_progress() {
            return;
        }
        if self
            .tabs
            .borrow()
            .active()
            .is_some_and(|tab| tab.source.as_ref() == Some(&path) && tab.dimensions().is_some())
        {
            self.set_mode("editor");
            return;
        }
        self.request_replacement(Replacement::Photo(path));
    }

    pub(super) fn replacement_busy(&self) -> bool {
        self.replacement_in_progress()
            && (self.replacement_edge.get().is_none()
                || !self.viewer.get()
                || self.replacement_needs_confirmation())
    }

    pub(super) fn replacement_in_progress(&self) -> bool {
        self.replacement_pending.get() || self.replacement_load.get().is_some()
    }

    pub(super) fn navigation_path(&self) -> Option<PathBuf> {
        let tabs = self.tabs.borrow();
        self.replacement_load
            .get()
            .and_then(|id| tabs.items.iter().find(|tab| tab.id == id))
            .or_else(|| tabs.active())
            .and_then(|tab| tab.source.clone())
    }

    pub(super) fn replacement_has_draft(&self) -> bool {
        self.replacement_drafts().into_iter().any(|draft| draft)
    }

    fn replacement_drafts(&self) -> [bool; 6] {
        [
            self.tabs
                .borrow()
                .active()
                .and_then(|tab| tab.session.as_ref())
                .is_some_and(|session| session.has_draft()),
            self.has_invalid_photo_input(),
            self.has_geometry_draft(),
            self.local_before.borrow().is_some(),
            self.selection_draft(),
            self.pending_numeric.get().is_some(),
        ]
    }

    pub(super) fn replacement_source(&self) -> Option<ReplacementSource> {
        let drafts = self.replacement_drafts();
        let tabs = self.tabs.borrow();
        let tab = tabs.active()?;
        let session = tab.session.as_ref();
        Some(ReplacementSource {
            tab: tab.id,
            document: session.map(|session| {
                let snapshot = session.snapshot();
                (
                    snapshot.document,
                    session.document.revision(),
                    session.document.generation(),
                    snapshot.state_id,
                )
            }),
            saved_path: session.and_then(|session| session.path().map(PathBuf::from)),
            dirty: tab.dirty(),
            saving: tab.saving,
            drafts,
            selection_serial: tab.selection_serial,
            selection_preview: tab.selection_preview.is_some(),
            polygon: if self.active_tool.get() == "freehand" {
                self.local
                    .borrow()
                    .points
                    .iter()
                    .map(|point| point.map(f64::to_bits))
                    .collect()
            } else {
                Vec::new()
            },
        })
    }

    pub(super) fn replacement_needs_confirmation(&self) -> bool {
        self.tabs.borrow().active().is_some_and(Tab::dirty) || self.replacement_has_draft()
    }

    pub(super) fn start_replacement(self: &Rc<Self>, target: Replacement) {
        self.stage_replacement(target, None);
    }

    fn stage_replacement(
        self: &Rc<Self>,
        target: Replacement,
        origin: Option<progressive_canvas::Origin>,
    ) {
        if self.replacement_load.get().is_some() || self.block_replacement(&target) {
            return;
        }
        if matches!(target, Replacement::Canvas(..)) {
            self.clear_viewer_arrow_hold();
        }
        let started = Instant::now();
        let notice_focused = gtk::prelude::GtkWindowExt::focus(&self.window)
            .is_some_and(|widget| widget.is_ancestor(&self.notice_bar));
        self.reset_notice();
        self.coordinates.set_visible(false);
        if notice_focused && self.canvas.is_mapped() {
            self.canvas.grab_focus();
        }
        self.replacement_notice_generation
            .set(self.notice_generation.get());
        self.replacement_source.replace(self.replacement_source());
        let tool = match &target {
            Replacement::Target(_, tool) => *tool,
            Replacement::Photo(_)
                if origin.as_ref().map_or_else(
                    || self.active_page() == "editor" && !self.viewer.get(),
                    |o| o.page == "editor" && !o.viewer,
                ) =>
            {
                Some("photography")
            }
            _ => None,
        };
        self.replacement_tool.set(tool);
        let preserve_edit = tool.is_some();
        let viewer_origin = !matches!(target, Replacement::Canvas(..))
            && !preserve_edit
            && origin.as_ref().map_or_else(
                || self.active_page() == "editor" && self.viewer.get(),
                |o| o.page == "editor" && o.viewer,
            );
        if viewer_origin && self.keep_view.get() {
            if self.replacement_preserved_view.get().is_none() {
                let saved = self
                    .tabs
                    .borrow()
                    .active()
                    .and_then(|tab| tab.dimensions().map(|dims| (tab.view(), dims)));
                self.replacement_preserved_view.set(saved);
            }
        } else {
            self.replacement_preserved_view.set(None);
        }
        let (title, path, task) = match target {
            Replacement::Photo(path) | Replacement::Target(path, _) => (
                path.file_name().map_or_else(
                    || "Document".into(),
                    |name| name.to_string_lossy().into_owned(),
                ),
                Some(path.clone()),
                if preserve_edit {
                    Task::Open(path)
                } else {
                    self.view_open_task_with_detail(path, true, self.preserved_detail_request())
                },
            ),
            Replacement::Canvas(width, height) => {
                ("Untitled".into(), None, Task::New(width, height))
            }
        };
        let edge = match &task {
            Task::ViewOpen { edge, .. } => Some(*edge),
            _ => None,
        };
        let keep_zoomed = self
            .replacement_preserved_view
            .get()
            .is_some_and(|(view, _)| !view.fit);
        let warm = path
            .as_deref()
            .filter(|_| edge.is_some() && !keep_zoomed && !self.replacement_needs_confirmation())
            .and_then(|path| self.browser.warm_texture(path));
        let prior = origin.or_else(|| {
            warm.as_ref().map(|_| progressive_canvas::Origin {
                page: self
                    .pages
                    .visible_child_name()
                    .unwrap_or_else(|| "browser".into()),
                viewer: self.viewer.get(),
                focus: gtk::prelude::GtkWindowExt::focus(&self.window)
                    .map(|widget| widget.downgrade()),
            })
        });
        self.replacement_origin.replace(prior);
        let (id, cancel, initial) = {
            let mut tabs = self.tabs.borrow_mut();
            let previous = tabs.active;
            let id = tabs.stage(title, path);
            let cancel = tabs.get_mut(id).expect("staged image").job_cancel.clone();
            if previous.is_none() {
                tabs.active = Some(id);
            }
            (id, cancel, previous.is_none())
        };
        self.invalidate_navigation();
        self.replacement_load.set(Some(id));
        self.replacement_edge.set(edge.map(|edge| (id, edge)));
        self.begin_photo_open(id);
        if let Some((signature, (texture, dimensions, _))) = warm {
            self.provisional.show(id, signature, texture, dimensions);
            self.stack.set_visible_child_name("canvas");
            self.apply_viewer(true);
            if !self.is_single_view() {
                self.set_mode("editor");
            }
            crate::worker::loading_stage("viewer_provisional_installed", started);
        } else if initial {
            self.stack.set_visible_child_name("welcome");
            self.apply_viewer(true);
        }
        let result = self.worker.borrow_mut().enqueue(Job {
            tab: id,
            ticket: 0,
            cancel,
            task,
        });
        if let Err(error) = result {
            self.reject_replacement(id, &error);
        } else {
            if edge.is_some() {
                self.warm_adjacent_photos();
            }
            self.update_status();
            self.update_actions();
            self.refresh_image_info();
        }
    }

    pub(super) fn retire_replacement(&self, ticket: TabId) -> Option<progressive_canvas::Origin> {
        self.deferred_viewer_arrow.set(None);
        self.cancel_viewer_hold_timer();
        self.worker.borrow_mut().cancel_tab(ticket);
        self.tabs.borrow_mut().remove(ticket);
        self.replacement_load.set(None);
        self.schedule_queued_open();
        self.replacement_edge.set(None);
        self.replacement_preserved_view.set(None);
        self.replacement_tool.set(None);
        self.replacement_source.take();
        self.opening_photo.set(None);
        self.provisional.clear(ticket);
        self.replacement_origin.take()
    }

    pub(super) fn supersede_photo_open(self: &Rc<Self>, ticket: TabId, path: PathBuf) {
        let preserved = self.replacement_preserved_view.take();
        let origin = self.retire_replacement(ticket);
        if self
            .tabs
            .borrow()
            .active()
            .is_some_and(|tab| tab.source.as_ref() == Some(&path))
        {
            self.restore_replacement_origin(origin);
            return;
        }
        self.replacement_preserved_view.set(preserved);
        self.stage_replacement(Replacement::Photo(path), origin);
    }

    pub(super) fn reissue_pending_fit(self: &Rc<Self>) {
        let Some((id, edge)) = self.replacement_edge.get() else {
            return;
        };
        let new_edge = self.view_fit_edge();
        if edge == new_edge || self.provisional.ticket() != Some(id) {
            return;
        }
        let (ticket, cancel, path) = {
            let mut tabs = self.tabs.borrow_mut();
            let Some(tab) = tabs.get_mut(id).filter(|tab| tab.opening) else {
                return;
            };
            let Some(path) = tab.source.clone() else {
                return;
            };
            tab.job_cancel.cancel();
            tab.job_cancel = CancelToken::default();
            tab.serial += 1;
            (tab.serial, tab.job_cancel.clone(), path)
        };
        self.replacement_edge.set(Some((id, new_edge)));
        self.worker.borrow_mut().cancel_tab(id);
        let result = self.worker.borrow_mut().enqueue(Job {
            tab: id,
            ticket,
            cancel,
            task: Task::ViewOpen {
                path,
                edge: new_edge,
                use_warm_fit: true,
                detail: self.preserved_detail_request(),
            },
        });
        if let Err(error) = result {
            self.reject_replacement(id, &error);
        } else {
            self.warm_adjacent_photos();
        }
    }

    fn reject_replacement(self: &Rc<Self>, id: TabId, error: &str) {
        self.clear_viewer_arrow_hold();
        self.provisional.clear(id);
        let origin = self.replacement_origin.take();
        self.replacement_edge.set(None);
        self.replacement_load.set(None);
        self.schedule_queued_open();
        self.replacement_preserved_view.set(None);
        self.replacement_tool.set(None);
        self.replacement_source.take();
        self.opening_photo.set(None);
        if let Some(origin) = origin {
            self.tabs.borrow_mut().remove(id);
            self.restore_replacement_origin(Some(origin));
        } else if self.tabs.borrow().active == Some(id) {
            if let Some(tab) = self.tabs.borrow_mut().get_mut(id) {
                tab.opening = false;
                tab.pending_since = None;
                tab.error = Some(error.into());
            }
            self.refresh(false);
        } else {
            self.tabs.borrow_mut().remove(id);
            self.update_status();
            self.update_actions();
            self.refresh_image_info();
        }
        if self.notice_generation.get() == self.replacement_notice_generation.get() {
            self.message(error);
        }
    }

    fn restore_replacement_origin(self: &Rc<Self>, origin: Option<progressive_canvas::Origin>) {
        if let Some(origin) = origin {
            self.apply_viewer(origin.viewer);
            self.refresh(false);
            self.set_mode(&origin.page);
            if let Some(focus) = origin
                .focus
                .and_then(|focus| focus.upgrade())
                .filter(|focus| focus.is_mapped())
            {
                focus.grab_focus();
            }
        } else {
            self.refresh(false);
        }
    }

    fn finish_replacement(
        self: &Rc<Self>,
        id: TabId,
        histogram: Option<instruments::ReadoutFrame>,
    ) {
        let active = self.tabs.borrow().active;
        let current = self.replacement_source();
        let authorized = self.replacement_source.borrow();
        let matches = if authorized.is_none() {
            active == Some(id)
        } else {
            *authorized == current
        };
        drop(authorized);
        if !matches || self.transition_blocked() {
            self.reject_replacement(
                id,
                "The current image changed while opening. Your work is retained; try opening again.",
            );
        } else {
            self.histogram.borrow_mut().frame = histogram;
            self.accept_replacement(id);
        }
    }

    fn accept_replacement(self: &Rc<Self>, id: TabId) {
        self.invalidate_navigation();
        let requested_tool = self.replacement_tool.take();
        let preserved_view = self.replacement_preserved_view.take();
        let mut tabs = self.tabs.borrow_mut();
        if let Some(previous) = tabs.active.filter(|previous| *previous != id) {
            self.worker.borrow_mut().cancel_tab(previous);
            tabs.remove(previous);
            self.actual_tabs.borrow_mut().remove(&previous);
        }
        tabs.active = Some(id);
        let viewer = tabs.active().is_some_and(|tab| {
            tab.source.is_some() && !(requested_tool.is_some() && tab.session.is_some())
        });
        let mut needs_view_detail = false;
        if viewer && self.keep_view.get() {
            if let (Some((prev_view, prev_dims)), Some(tab)) = (preserved_view, tabs.active_mut()) {
                if let Some(new_dims) = tab.dimensions() {
                    let viewport = [
                        f64::from(self.canvas.width().max(1)),
                        f64::from(self.canvas.height().max(1)),
                    ];
                    let scale = self.canvas.scale_factor();
                    let next_view = prev_view.preserved_for(prev_dims, new_dims, viewport, scale);
                    tab.view = next_view;
                    if let Some(session) = tab.session.as_mut() {
                        session.view = next_view;
                    }
                    needs_view_detail = !next_view.fit;
                }
            }
        }
        drop(tabs);
        self.replacement_load.set(None);
        self.schedule_queued_open();
        self.replacement_edge.set(None);
        self.provisional.clear(id);
        self.replacement_origin.take();
        self.replacement_source.take();
        let reveal = self.opening_photo.get().is_some();
        self.opening_photo.set(None);
        self.cancel_local();
        self.local.borrow_mut().clear_selection_shape();
        let next_tool = if viewer { "navigate" } else { "photography" };
        if !viewer {
            self.build_tools();
        }
        self.active_tool.set(next_tool);
        self.start_local_tool(next_tool);
        if self.tool_pages.child_by_name(next_tool).is_some() {
            self.tool_pages.set_visible_child_name(next_tool);
        }
        if !viewer {
            self.selected_action_pages.set_visible_child_name("photo");
            self.inspector_pages
                .set_visible_child_name("selected-action");
        }
        self.holding_before.set(false);
        self.drag_wipe.set(false);
        self.drag_active.set(false);
        self.wipe_horizontal.set(false);
        self.canvas.set_wipe_horizontal(false);
        self.apply_viewer(viewer);
        if reveal && !self.is_single_view() {
            self.set_mode("editor");
        } else if reveal {
            self.sync_filmstrip();
        }
        let path = self
            .tabs
            .borrow()
            .active()
            .and_then(|tab| tab.source.clone());
        if let Some(path) = path {
            if self.is_single_view() {
                self.index_image_folder_after_paint(path);
            } else if let Some(parent) = path.parent() {
                self.remember_location(parent);
            }
        }
        self.refresh(!viewer);
        self.reveal_hud();
        if needs_view_detail {
            self.schedule_view_detail();
        }
        if self
            .tabs
            .borrow()
            .active()
            .is_some_and(|tab| tab.dimensions().is_some())
            && self.is_single_view()
        {
            self.canvas.grab_focus();
        }
        if self.quit_pending.get() && !self.close_prompt.get() {
            self.continue_quit();
        }
        self.warm_adjacent_photos();
        self.update_pointer_coordinates();
        if viewer {
            self.note_viewer_image_committed(id);
        } else if let Some(tool @ ("crop" | "resize")) = requested_tool {
            self.select_tool(tool);
        }
    }

    fn preserved_detail_request(&self) -> Option<crate::worker::PreservedDetail> {
        let (view, from_dimensions) = self
            .replacement_preserved_view
            .get()
            .filter(|(view, _)| !view.fit)?;
        let viewport = [
            f64::from(self.canvas.width().max(1)),
            f64::from(self.canvas.height().max(1)),
        ];
        Some(crate::worker::PreservedDetail {
            view,
            from_dimensions,
            viewport,
            scale: self.canvas.scale_factor(),
        })
    }

    pub(super) fn view_open_task(&self, path: PathBuf, viewer_open: bool) -> Task {
        self.view_open_task_with_detail(path, viewer_open, None)
    }

    fn view_open_task_with_detail(
        &self,
        path: PathBuf,
        viewer_open: bool,
        detail: Option<crate::worker::PreservedDetail>,
    ) -> Task {
        if !crate::worker::viewing::supports(&path) {
            return Task::Open(path);
        }
        Task::ViewOpen {
            path,
            edge: self.view_fit_edge(),
            use_warm_fit: viewer_open,
            detail,
        }
    }

    pub(super) fn view_fit_edge(&self) -> u32 {
        view_fit_edge_for(
            [self.canvas.width(), self.canvas.height()],
            [self.window.width(), self.window.height()],
            self.window.scale_factor(),
        )
    }

    pub(super) fn prepare_view(self: &Rc<Self>, action: PrepareAction) -> bool {
        if self.active_move_reserved() {
            self.message("Wait for the file move to finish.");
            return true;
        }
        let job = {
            let mut tabs = self.tabs.borrow_mut();
            let Some(tab) = tabs.active_mut() else {
                return false;
            };
            if tab.session.is_some() {
                return false;
            }
            let Some(view) = tab.viewing.as_mut() else {
                return false;
            };
            if view.preparing.is_some() || tab.opening {
                return true;
            }
            view.preparing = Some(action);
            view.requested = None;
            tab.render_cancel.cancel();
            tab.job_cancel = CancelToken::default();
            tab.serial += 1;
            tab.pending_since = Some(Instant::now());
            tab.error = None;
            Job {
                tab: tab.id,
                ticket: tab.serial,
                cancel: tab.job_cancel.clone(),
                task: Task::PrepareViewing(view.source.clone()),
            }
        };
        let id = job.tab;
        let result = self.worker.borrow_mut().enqueue(job);
        if let Err(error) = result {
            if let Some(view) = self
                .tabs
                .borrow_mut()
                .get_mut(id)
                .and_then(|tab| tab.viewing.as_mut())
            {
                view.preparing = None;
            }
            self.fail_tab(id, &error);
        }
        self.update_actions();
        self.update_status();
        true
    }

    pub(super) fn run_prepared_action(self: &Rc<Self>, id: TabId, action: PrepareAction) {
        match action {
            PrepareAction::Tool(tool) => self.select_tool(tool),
            PrepareAction::Orientation(kind) => self.quick_orientation(kind),
            PrepareAction::Save(save_as) => self.save_tab(id, save_as),
            PrepareAction::Export => self.export_dialog(),
        }
    }

    pub(super) fn resume_prepared_action(self: &Rc<Self>) {
        if !self.is_single_view() {
            return;
        }
        let prepared = self
            .tabs
            .borrow_mut()
            .active_mut()
            .and_then(|tab| tab.prepared_action.take().map(|action| (tab.id, action)));
        if let Some((id, action)) = prepared {
            self.schedule_active();
            self.run_prepared_action(id, action);
        }
    }

    pub(super) fn schedule_view_detail(self: &Rc<Self>) {
        let size = [
            f64::from(self.canvas.width().max(1)),
            f64::from(self.canvas.height().max(1)),
        ];
        let scale = self.canvas.scale_factor();
        let job = {
            let mut tabs = self.tabs.borrow_mut();
            let Some(tab) = tabs.active_mut() else { return };
            let current_view = tab.view();
            let Some(view) = tab.viewing.as_mut() else {
                return;
            };
            if view.source.camera_preview
                || view.preparing.is_some()
                || tab.opening
                || tab.session.is_some()
            {
                return;
            }
            let dimensions = view.source.dimensions;
            let physical = current_view.factor(dimensions, size, scale) * f64::from(scale.max(1));
            let available = f64::from(view.fit.width().max(view.fit.height()))
                / f64::from(dimensions[0].max(dimensions[1]));
            if current_view.fit || available >= physical.min(1.0) {
                if view.requested.take().is_some() {
                    tab.render_cancel.cancel();
                    tab.pending_since = None;
                }
                return;
            }
            let region = current_view.render_region(dimensions, size, scale);
            let covered = tab
                .current_region
                .is_some_and(|current| current.covers(region));
            if !covered && view.requested.is_some_and(|pending| pending.covers(region)) {
                return;
            }
            tab.render_cancel.cancel();
            view.requested = None;
            tab.pending_since = None;
            if covered {
                return;
            }
            view.requested = Some(region);
            tab.render_cancel = CancelToken::default();
            tab.serial += 1;
            tab.pending_since = Some(Instant::now());
            tab.error = None;
            Job {
                tab: tab.id,
                ticket: tab.serial,
                cancel: tab.render_cancel.clone(),
                task: Task::ViewDetail {
                    source: view.source.clone(),
                    region,
                    opening: false,
                },
            }
        };
        let id = job.tab;
        let result = self.worker.borrow_mut().enqueue(job);
        if let Err(error) = result {
            if let Some(view) = self
                .tabs
                .borrow_mut()
                .get_mut(id)
                .and_then(|tab| tab.viewing.as_mut())
            {
                view.requested = None;
            }
            self.fail_tab(id, &error);
        }
    }
    pub(super) fn new_document(self: &Rc<Self>, width: u32, height: u32) {
        self.request_replacement(Replacement::Canvas(width, height));
    }
    pub(super) fn fail_tab(&self, id: TabId, error: &str) {
        if let Some(t) = self.tabs.borrow_mut().get_mut(id) {
            t.opening = false;
            t.pending_since = None;
            t.error = Some(error.into());
        }
        if self.is_single_view()
            && self.tabs.borrow().active == Some(id)
            && !self.replacement_in_progress()
        {
            self.message(error);
        }
    }
    pub(super) fn schedule_active(self: &Rc<Self>) {
        self.live_preview_dirty.set(false);
        self.request_active_render(false);
    }
    pub(super) fn schedule_view_render(self: &Rc<Self>) {
        self.request_active_render(true);
    }
    /// Frame-paced live preview render for interactive GPU drags: dispatches immediately
    /// when the render lane is idle, or marks dirty so the next completion re-renders
    /// with the latest staged parameters without cancelling in-flight GPU work.
    pub(super) fn schedule_live_preview_render(self: &Rc<Self>) {
        let busy = self
            .tabs
            .borrow()
            .active()
            .is_some_and(|t| t.pending_since.is_some());
        if busy {
            self.live_preview_dirty.set(true);
        } else {
            self.live_preview_dirty.set(false);
            self.request_active_render(true);
        }
    }
    fn request_active_render(self: &Rc<Self>, reuse_region: bool) {
        let Some(id) = self.tabs.borrow().active else {
            return;
        };
        self.request_document_render(id, reuse_region);
        self.schedule_selection_display();
    }

    fn request_document_render(self: &Rc<Self>, id: TabId, reuse_region: bool) {
        let job = {
            let mut tabs = self.tabs.borrow_mut();
            let Some(t) = tabs.get_mut(id) else {
                return;
            };
            let Some(s) = t.session.as_mut() else {
                return;
            };
            let current = s.snapshot();
            let preview = s.preview.as_ref().map(|p| p.preview);
            let d = {
                let c = current.state.canvas();
                [c.width, c.height]
            };
            let viewport = self.render_viewport();
            let scale = self.window.scale_factor();
            s.view.reconcile(d, viewport, scale);
            let region = s.view.render_region(d, viewport, scale);
            let mut identity =
                FrameIdentity::new(id, t.serial + 1, &current, preview, s.view.epoch);
            identity.region = region;
            // A view transform inside the same rendered region changes where
            // GTK draws its texture. It does not change the pixels in it.
            if reuse_region
                && t.error.is_none()
                && t.render_cancel.check().is_ok()
                && t.expected.as_ref().is_some_and(|expected| {
                    expected.matches_pixels(&identity)
                        && (t.pending_since.is_some() || t.current_stamp == expected.serial)
                })
            {
                return;
            }
            t.render_cancel.cancel();
            t.render_cancel = CancelToken::default();
            t.serial = identity.serial;
            t.expected = Some(identity.clone());
            t.error = None;
            if reuse_region && s.view.fit {
                let cached = self.fit_frame.borrow();
                if let Some(frame) = cached
                    .as_ref()
                    .filter(|frame| frame.identity.matches_pixels(&identity))
                {
                    t.current = Some(frame.current.clone());
                    t.before = Some(frame.before.clone());
                    t.current_stamp = identity.serial;
                    t.current_region = Some(frame.identity.region);
                    t.before_region = Some(frame.identity.region);
                    t.pending_since = None;
                    drop(cached);
                    drop(tabs);
                    return;
                }
            }
            t.pending_since = Some(Instant::now());
            let original = s.opening.state.canvas();
            let before_region =
                crate::worker::opening_region(d, [original.width, original.height], region);
            let opening = (t.before.is_none() || t.before_region != Some(before_region))
                .then(|| s.opening.clone());
            Job {
                tab: id,
                ticket: t.serial,
                cancel: t.render_cancel.clone(),
                task: Task::Render {
                    identity,
                    current,
                    opening,
                },
            }
        };
        let result = self.worker.borrow_mut().enqueue(job);
        self.schedule_pulse();
        if let Err(e) = result {
            if self.replacement_load.get() == Some(id) {
                self.reject_replacement(id, &e);
            } else {
                self.fail_tab(id, &e);
            }
        }
    }
    pub(super) fn completed(self: &Rc<Self>, done: Finished) {
        if done.tab == instruments::HISTOGRAM_RENDER_TAB {
            self.histogram_frame_ready(done);
            return;
        }
        if matches!(done.completion, Completion::WarmFit) {
            return;
        }
        if matches!(
            done.completion,
            Completion::Selection { .. } | Completion::SelectionDisplay { .. }
        ) {
            self.selection_completed(done);
            return;
        }
        if let Completion::ExportPrepared(result) = done.completion {
            match result {
                Ok(prepared) => self.confirm_export(*prepared),
                Err(error) => {
                    let cancelled = self
                        .export_cancel
                        .borrow_mut()
                        .take()
                        .is_some_and(|cancel| cancel.check().is_err());
                    *self.export_result.borrow_mut() = if cancelled {
                        "Export cancelled. No file written.".into()
                    } else {
                        format!(
                            "Export failed: {}",
                            error.replace("Ask / Fail", "Do not replace")
                        )
                    };
                    self.message(&self.export_result.borrow());
                    self.quit_pending.set(false);
                }
            }
            return;
        }
        if let Completion::Export(result) = done.completion {
            self.export_cancel.borrow_mut().take();
            let message = match result {
                Ok(receipt) => export::receipt_text(&receipt),
                Err(visualysium_formats::export::FileExportError::PublishedDurabilityUnknown {
                    receipt,
                    ..
                }) => format!(
                    "File written. We couldn’t confirm it was saved to disk. Check the file before retrying.\n{}",
                    receipt.destination.display()
                ),
                Err(visualysium_formats::export::FileExportError::Conflict { destination }) => {
                    let name = destination
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy();
                    format!(
                        "Export failed: ‘{name}’ already exists or changed. Choose a new name or try again."
                    )
                }
                Err(visualysium_formats::export::FileExportError::Cancelled) => {
                    "Export cancelled. No file written.".into()
                }
                Err(visualysium_formats::export::FileExportError::BeforePublication(error)) => {
                    format!("Export failed: {error}")
                }
            };
            *self.export_result.borrow_mut() = message.clone();
            self.message(if message.starts_with("Export complete:") {
                "Export complete."
            } else if message.starts_with("Export failed:") {
                "Export failed. Review the receipt in Export."
            } else {
                &message
            });
            self.quit_pending.set(false);
            return;
        }
        if done.tab >= u64::MAX - 2 {
            self.browser_completed(done);
            return;
        }
        if comparison::is_comparison(done.tab) {
            self.comparison_completed(done);
            return;
        }
        let active = self.tabs.borrow().active == Some(done.tab);
        let staged = self.replacement_load.get() == Some(done.tab);
        let previous_error;
        let mut staged_histogram = None;
        let mut replacement_save = None;
        let mut render = false;
        let mut opened = false;
        let mut first_render = false;
        let mut closed = false;
        let mut prepared_action = None;
        {
            let mut tabs = self.tabs.borrow_mut();
            let Some(t) = tabs.get_mut(done.tab) else {
                return;
            };
            previous_error = t.error.clone();
            match done.completion {
                Completion::Open(result) => {
                    if !t.accepts_open(done.ticket) {
                        return;
                    }
                    t.opening = false;
                    opened = true;
                    t.pending_since = None;
                    let result = result.and_then(|opened| {
                        let matches = match &opened {
                            Opened::Viewing(photo) => {
                                t.source.as_ref() == Some(&photo.source.path)
                                    && self.provisional.matches(t.id, &photo.source)
                            }
                            Opened::Editable(session) if self.provisional.ticket() == Some(t.id) => {
                                t.source.as_ref().zip(session.opened_file).is_some_and(|(path, stamp)| {
                                    let snapshot = session.snapshot();
                                    let canvas = snapshot.state.canvas();
                                    let source = viewing::ViewSource {
                                        path: path.clone(), dimensions: [canvas.width, canvas.height],
                                        stamp, camera_preview: false,
                                    };
                                    viewing::FileStamp::read(path) == Some(stamp)
                                        && self.provisional.matches(t.id, &source)
                                })
                            }
                            _ => true,
                        };
                        if !matches {
                            return Err("The photo changed during opening. Reopen it to view its latest contents.".into());
                        }
                        Ok(opened)
                    });
                    match result {
                        Ok(Opened::Editable(s)) => {
                            t.opened_file = s.opened_file;
                            t.viewing = None;
                            t.session = Some(s);
                            t.error = None;
                            render = true;
                        }
                        Ok(Opened::Viewing(photo)) => {
                            let viewing::ViewedPhoto {
                                source,
                                fit,
                                initial_detail,
                                ..
                            } = *photo;
                            t.opened_file = Some(source.stamp);
                            if staged {
                                staged_histogram = Some((
                                    instruments::ReadoutKey::Preview(t.id, done.ticket),
                                    fit.clone(),
                                ));
                            } else {
                                self.histogram.borrow_mut().frame = Some((
                                    instruments::ReadoutKey::Preview(t.id, done.ticket),
                                    fit.clone(),
                                ));
                            }
                            let fit_frame = fit.clone();
                            self.seed_thumbnail_from_fit(
                                &source.path,
                                source.stamp,
                                &fit_frame,
                                source.dimensions,
                            );
                            let fit: gdk::Texture = fit.texture().upcast();
                            if let Some((region, detail_frame)) = initial_detail {
                                t.current_frame = Some(detail_frame.clone());
                                t.current = Some(detail_frame.texture().upcast());
                                t.current_region = Some(region);
                            } else {
                                t.current = Some(fit.clone());
                                t.current_frame = Some(fit_frame.clone());
                                t.current_region = None;
                            }
                            t.current_stamp = done.ticket + 1;
                            t.readonly = None;
                            t.viewing = Some(ViewingTab {
                                source,
                                fit,
                                fit_frame,
                                requested: None,
                                preparing: None,
                            });
                            t.error = None;
                            if std::env::var_os("VISUALYSIUM_OPEN_PROBE").is_some() {
                                eprintln!(
                                    "open_probe viewer_fit tab={} dimensions={:?} initial_detail={}",
                                    t.id,
                                    t.dimensions(),
                                    t.current_region.is_some()
                                );
                            }
                        }
                        Ok(Opened::ReadOnly {
                            frame,
                            dimensions,
                            reason,
                            opened_file,
                        }) => {
                            t.opened_file = opened_file;
                            if staged {
                                staged_histogram = Some((
                                    instruments::ReadoutKey::Preview(t.id, done.ticket),
                                    frame.clone(),
                                ));
                            } else {
                                self.histogram.borrow_mut().frame = Some((
                                    instruments::ReadoutKey::Preview(t.id, done.ticket),
                                    frame.clone(),
                                ));
                            }
                            t.viewing = None;
                            t.readonly = Some((dimensions, reason));
                            t.current_frame = Some(frame.clone());
                            t.current = Some(frame.texture().upcast());
                            t.current_region = Some(crate::view::RenderRegion::full(dimensions));
                            t.error = None;
                        }
                        Err(e) => t.error = Some(e),
                    }
                }
                Completion::ViewDetail { region, result } => {
                    let Some(view) = t.viewing.as_mut() else {
                        return;
                    };
                    if t.serial != done.ticket
                        || t.render_cancel.check().is_err()
                        || view.requested != Some(region)
                    {
                        return;
                    }
                    view.requested = None;
                    t.pending_since = None;
                    match result {
                        Ok(frame) => {
                            t.current_frame = Some(frame.clone());
                            t.current = Some(frame.texture().upcast());
                            t.current_stamp = done.ticket + 1;
                            t.current_region = Some(region);
                            if std::env::var_os("VISUALYSIUM_OPEN_PROBE").is_some() {
                                eprintln!(
                                    "open_probe viewer_detail tab={} region={region:?}",
                                    t.id
                                );
                            }
                        }
                        Err(error) => t.error = Some(error),
                    }
                }
                Completion::PrepareViewing(result) => {
                    if t.serial != done.ticket || t.job_cancel.check().is_err() {
                        return;
                    }
                    let Some(action) = t.viewing.as_mut().and_then(|view| view.preparing.take())
                    else {
                        return;
                    };
                    t.pending_since = None;
                    match result {
                        Ok(mut session) => {
                            session.view = t.view;
                            t.session = Some(session);
                            t.error = None;
                            if active && self.is_single_view() {
                                prepared_action = Some(action);
                                render = true;
                            } else {
                                t.prepared_action = Some(action);
                            }
                        }
                        Err(error) => t.error = Some(error),
                    }
                }
                Completion::Render { identity, frames } => {
                    if !t.accepts(&identity) {
                        return;
                    }
                    first_render = staged || t.current.is_none();
                    if frames.is_ok() {
                        if let Some(session) = t.session.as_ref() {
                            let snapshot = session.snapshot();
                            let canvas = snapshot.state.canvas();
                            crate::worker::loading_publication(
                                &identity,
                                [canvas.width, canvas.height],
                                session.dirty(),
                            );
                        }
                    }
                    t.pending_since = None;
                    match frames {
                        Ok((current, before)) => {
                            let dimensions = t.dimensions();
                            if dimensions.is_some_and(|dimensions| {
                                identity.region.roi
                                    == crate::view::RenderRegion::full(dimensions).roi
                            }) {
                                if staged {
                                    staged_histogram = Some((
                                        instruments::ReadoutKey::from(&identity),
                                        current.clone(),
                                    ));
                                } else {
                                    self.histogram.borrow_mut().frame = Some((
                                        instruments::ReadoutKey::from(&identity),
                                        current.clone(),
                                    ));
                                }
                            }
                            t.viewing = None;
                            t.current_frame = Some(current.clone());
                            t.current = Some(current.texture().upcast());
                            t.current_stamp = identity.serial;
                            t.current_region = Some(identity.region);
                            if let Some(before) = before {
                                t.before = Some(before.texture().upcast());
                                t.before_region =
                                    dimensions.zip(t.session.as_ref()).map(|(d, session)| {
                                        let original = session.opening.state.canvas();
                                        crate::worker::opening_region(
                                            d,
                                            [original.width, original.height],
                                            identity.region,
                                        )
                                    });
                            }
                            if active
                                && identity.preview.is_none()
                                && (t.view().fit
                                    || dimensions.is_some_and(|d| {
                                        identity.region.roi
                                            == crate::view::RenderRegion::full(d).roi
                                    }))
                            {
                                self.fit_frame.replace(FitFrame::capture(&identity, t));
                            }
                            t.error = None;
                        }
                        Err(e) => {
                            t.error = Some(format!(
                                "Preview failed: {e}. Last valid pixels are retained. Retry the preview or undo the edit."
                            ));
                        }
                    }
                }
                Completion::Save {
                    coordinator,
                    result,
                } => {
                    t.saving = false;
                    t.saving_path = None;
                    t.previous_project_path = None;
                    if let Some(s) = t.session.as_mut() {
                        s.saves = coordinator;
                        match result {
                            Ok(receipt) => match s.saves.acknowledge(&mut s.document, &receipt) {
                                Ok(true) => {
                                    if let Some(path) = s.path() {
                                        t.title = path
                                            .file_name()
                                            .unwrap_or_default()
                                            .to_string_lossy()
                                            .into_owned();
                                    }
                                    t.error = None;
                                    closed = t.close_after_save && !s.dirty() && !s.has_draft();
                                    if t.close_after_save && !closed {
                                        t.error=Some("Edits made during saving are still unsaved. Save them before closing.".into());
                                        self.quit_pending.set(false);
                                    }
                                }
                                Ok(false) => {
                                    t.error=Some("The save receipt is no longer current. Unsaved work is retained.".into());
                                    self.quit_pending.set(false);
                                }
                                Err(e) => {
                                    t.error = Some(format!(
                                        "Save acknowledgement failed: {e}. Unsaved work is retained."
                                    ));
                                    self.quit_pending.set(false);
                                }
                            },
                            Err(e) => {
                                t.error = Some(format!(
                                    "Native save failed or durability is unknown: {e}. Unsaved work is retained. Retry Save or choose Save As."
                                ));
                                self.quit_pending.set(false);
                            }
                        }
                    }
                    t.close_after_save = false;
                    if let Some((_, target)) = self
                        .replacement_save
                        .borrow_mut()
                        .take_if(|(source, _)| *source == done.tab)
                    {
                        self.replacement_pending.set(false);
                        if t.error.is_none() && !t.dirty() {
                            replacement_save = Some(target);
                        }
                    }
                }
                Completion::WarmFit
                | Completion::Selection { .. }
                | Completion::SelectionDisplay { .. }
                | Completion::List(_)
                | Completion::Thumbnail { .. }
                | Completion::Export(_)
                | Completion::ExportPrepared(_) => return,
            }
        }
        if (opened || first_render) && self.replacement_load.get() == Some(done.tab) {
            let failure = self.tabs.borrow_mut().get_mut(done.tab).and_then(|tab| {
                tab.error
                    .as_ref()
                    .map(|error| format!("“{}” could not be opened: {error}", tab.title))
            });
            if let Some(message) = failure {
                self.reject_replacement(done.tab, &message);
                return;
            }
            if opened && render {
                self.request_document_render(done.tab, false);
                return;
            }
            self.finish_replacement(done.tab, staged_histogram);
            return;
        }
        if opened || first_render {
            let path = self
                .tabs
                .borrow()
                .items
                .iter()
                .find(|t| t.id == done.tab && t.error.is_none())
                .and_then(|t| t.source.clone());
            if let Some(path) = path {
                if active && self.is_single_view() {
                    if !render {
                        self.index_image_folder_after_paint(path);
                    }
                } else if opened {
                    if let Some(parent) = path.parent() {
                        self.remember_location(parent);
                    }
                }
            }
        }
        if closed {
            self.invalidate_navigation();
            self.worker.borrow_mut().cancel_tab(done.tab);
            self.tabs.borrow_mut().remove(done.tab);
        }
        if active || closed {
            self.refresh(opened || closed);
            if opened && active && self.viewer.get() && self.is_single_view() {
                self.note_viewer_image_committed(done.tab);
            }
            if opened
                && self
                    .tabs
                    .borrow()
                    .active()
                    .is_some_and(|t| t.dimensions().is_some())
                && self.is_single_view()
            {
                self.canvas.grab_focus();
            }
            let error = self.tabs.borrow().active().and_then(|t| t.error.clone());
            if active
                && self.is_single_view()
                && self.replacement_load.get().is_none()
                && error != previous_error
            {
                if let Some(error) = error {
                    self.message(&error);
                }
            }
        }
        if render && active {
            self.schedule_active();
        } else if active && !closed && self.live_preview_dirty.replace(false) {
            self.request_active_render(true);
        }
        if let Some(action) = prepared_action {
            self.run_prepared_action(done.tab, action);
        }
        if let Some(target) = replacement_save {
            if active && !self.replacement_has_draft() {
                self.start_replacement(target);
            }
        }
        if self.quit_pending.get() && !self.close_prompt.get() {
            self.continue_quit();
        }
        self.schedule_queued_open();
    }
    pub(super) fn retry(self: &Rc<Self>) {
        let (id, path, session) = {
            let tabs = self.tabs.borrow();
            let Some(t) = tabs.active() else {
                return;
            };
            (t.id, t.source.clone(), t.session.is_some())
        };
        if session {
            self.schedule_active();
            self.refresh(false);
        } else if let Some(path) = path {
            self.worker.borrow_mut().cancel_tab(id);
            let (cancel, ticket) = {
                let mut tabs = self.tabs.borrow_mut();
                let t = tabs.get_mut(id).expect("tab");
                t.job_cancel.cancel();
                t.job_cancel = CancelToken::default();
                t.serial += 1;
                t.opening = true;
                t.error = None;
                t.pending_since = Some(Instant::now());
                (t.job_cancel.clone(), t.serial)
            };
            self.begin_photo_open(id);
            let result = self.worker.borrow_mut().enqueue(Job {
                tab: id,
                ticket,
                cancel,
                task: self.view_open_task(path, true),
            });
            if let Err(e) = result {
                self.fail_tab(id, &e);
            }
            self.refresh(false);
        }
    }
    pub(super) fn cancel_work(self: &Rc<Self>) {
        if let Some(id) = self.replacement_load.get() {
            self.worker.borrow_mut().cancel_tab(id);
            self.reject_replacement(id, "Opening cancelled. The current image is retained.");
            return;
        }
        if let Some(t) = self.tabs.borrow_mut().active_mut() {
            t.selection_cancel.cancel();
            t.selection_preview = None;
            t.selection_pending = false;
            t.selection_apply_pending = false;
            t.render_cancel.cancel();
            t.job_cancel.cancel();
            if let Some(view) = t.viewing.as_mut() {
                view.preparing = None;
                view.requested = None;
            }
            t.expected = None;
            t.pending_since = None;
            t.close_after_save = false;
            t.opening = false;
            t.error=Some("Operation cancelled. The last valid document and pixels are retained. Use Retry, Save As or Open.".into());
        }
        self.refresh(false);
    }
    pub(super) fn render_viewport(&self) -> [f64; 2] {
        render_viewport_extent(
            self.canvas.is_mapped(),
            [self.canvas.width(), self.canvas.height()],
            [self.pages.width(), self.pages.height()],
            [self.window.default_width(), self.window.default_height()],
        )
    }
}

fn render_viewport_extent(
    canvas_mapped: bool,
    canvas: [i32; 2],
    pages: [i32; 2],
    default: [i32; 2],
) -> [f64; 2] {
    let extent = if canvas_mapped && canvas[0] > 0 && canvas[1] > 0 {
        canvas
    } else if pages[0] > 0 && pages[1] > 0 {
        pages
    } else {
        default
    };
    extent.map(|size| f64::from(size.max(1)))
}

pub(super) fn initial_view_fit_edge(scale: i32) -> u32 {
    view_fit_edge_for([0, 0], [0, 0], scale)
}

fn view_fit_edge_for(canvas: [i32; 2], window: [i32; 2], scale: i32) -> u32 {
    let scale = scale.max(1);
    let extent = if canvas[0] > 0 && canvas[1] > 0 {
        canvas[0].max(canvas[1])
    } else if window[0] > 0 && window[1] > 0 {
        window[0].max(window[1])
    } else {
        1920
    };
    (extent * scale).clamp(1440, 2560) as u32
}

#[cfg(test)]
mod tests {
    use super::{render_viewport_extent, view_fit_edge_for};

    #[test]
    fn secondary_launch_waits_for_active_replacement_and_keeps_arrival_order() {
        use std::{collections::VecDeque, path::PathBuf};

        let mut queue = VecDeque::from([PathBuf::from("second.png")]);
        assert_eq!(super::next_secondary_open(&mut queue, true), None);
        queue.push_back(PathBuf::from("third.png"));
        assert_eq!(super::next_secondary_open(&mut queue, true), None);
        assert_eq!(
            super::next_secondary_open(&mut queue, false),
            Some("second.png".into())
        );
        assert_eq!(super::next_secondary_open(&mut queue, true), None);
        assert_eq!(
            super::next_secondary_open(&mut queue, false),
            Some("third.png".into())
        );
        assert_eq!(super::next_secondary_open(&mut queue, false), None);
    }

    #[test]
    fn unallocated_canvas_falls_back_to_pages_then_window_default() {
        assert_eq!(
            render_viewport_extent(true, [816, 561], [1280, 800], [1280, 800]),
            [816., 561.]
        );
        assert_eq!(
            render_viewport_extent(true, [0, 0], [1280, 800], [1280, 800]),
            [1280., 800.]
        );
        assert_eq!(
            render_viewport_extent(false, [0, 0], [0, 0], [1280, 800]),
            [1280., 800.]
        );
    }

    #[test]
    fn view_fit_edge_falls_back_to_window_before_default_and_clamps() {
        assert_eq!(view_fit_edge_for([0, 0], [1280, 800], 1), 1440);
        assert_eq!(view_fit_edge_for([0, 0], [1600, 900], 1), 1600);
        assert_eq!(view_fit_edge_for([0, 0], [1920, 1080], 2), 2560);
        assert_eq!(view_fit_edge_for([0, 0], [0, 0], 1), 1920);
        assert_eq!(view_fit_edge_for([1500, 1000], [1920, 1080], 1), 1500);
    }
}
