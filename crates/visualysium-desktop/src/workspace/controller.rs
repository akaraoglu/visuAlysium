use super::*;

pub(super) struct FitFrame {
    pub(super) identity: FrameIdentity,
    current: gdk::Texture,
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

impl Workspace {
    pub(super) fn reason(&self, id: &str) -> Option<String> {
        let a = actions::get(id);
        if let Some(r) = a.unavailable {
            return Some(r.into());
        }
        let mode = self.pages.visible_child_name();
        if id.starts_with("compare-pane-") {
            return (mode.as_deref() != Some("compare"))
                .then(|| "Open Comparison to select a pane.".into());
        }
        if mode.as_deref() != Some("editor") && ["inspector", "panels"].contains(&id) {
            return Some("Switch to Editor to use this document action.".into());
        }
        if mode.as_deref() == Some("compare")
            && ["close", "fullscreen", "properties", "histogram"].contains(&id)
        {
            return None;
        }
        if mode.as_deref() == Some("compare") && ["previous-image", "next-image"].contains(&id) {
            return (!self.comparison.fullscreen.get()).then(||"Use numbered panes in the grid; Previous / Next switches fullscreen candidates.".into());
        }
        if mode.as_deref() == Some("compare") && comparison::view_action(id) {
            return self.comparison_view_reason();
        }
        if mode.as_deref() != Some("editor")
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
        if [
            "viewer",
            "edit-image",
            "histogram",
            "properties",
            "curve-visibility",
            "hud-pin",
            "reset-layout",
        ]
        .contains(&id)
        {
            return (mode.as_deref() != Some("editor"))
                .then(|| "Open the image workspace first.".into());
        }
        if id == "guides" {
            return self
                .viewer
                .get()
                .then(|| "Open Edit Image to use guides.".into());
        }
        if a.context == "Tools" {
            return (mode.as_deref() != Some("editor"))
                .then(|| "Switch to Editor to select an editor tool.".into());
        }
        if [
            "new",
            "open",
            "open-folder",
            "browser",
            "editor",
            "comparison",
            "browser-nav",
            "browser-metadata",
            "filmstrip",
            "quit",
            "search",
            "help",
            "fullscreen",
            "focus-next",
            "focus-prev",
            "inspector",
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
            "folder-up",
            "folder-refresh",
        ]
        .contains(&id)
        {
            return match id {
                "compare-selected" => (!(2..=4).contains(&self.browser.selected_images().len()))
                    .then(|| "Select 2–4 files in Browser to compare.".into()),
                "open-selected" => self
                    .browser
                    .selected_images()
                    .is_empty()
                    .then(|| "Select files in Browser first.".into()),
                "location" => (self.pages.visible_child_name().as_deref() != Some("browser"))
                    .then(|| "Switch to Browser to edit its location.".into()),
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
        if id == "next" {
            return (tabs.items.len() < 2).then(|| "Open a second document to switch tabs.".into());
        }
        if id == "previous-image" || id == "next-image" {
            return t
                .source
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
            return Some(
                "Read-only convenience preview; editable document semantics are unavailable."
                    .into(),
            );
        }
        if ["save", "save-as"].contains(&id) && t.session.is_none() {
            if let Some(viewing) = &t.viewing {
                return viewing.preparing.is_some().then(|| "The photograph is being prepared.".into());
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
        if self.pages.visible_child_name().as_deref() == Some("compare")
            && ["close", "fullscreen"].contains(&id)
        {
            if id == "close" {
                self.comparison_fullscreen(false);
                self.set_mode("browser");
            } else {
                self.comparison_fullscreen(!self.comparison.fullscreen.get());
            }
            return;
        }
        if self.text_dirty.get()
            && !self.resolving_text.get()
            && ![
                "search",
                "help",
                "about",
                "preferences",
                "shortcuts",
                "recovery",
                "text",
                "histogram",
                "properties",
                "curve-visibility",
                "hud-pin",
                "reset-layout",
            ]
            .contains(&id)
        {
            let id = actions::get(id).id;
            let weak = Rc::downgrade(self);
            self.resolve_text(move || {
                if let Some(ui) = weak.upgrade() {
                    ui.dispatch(id);
                }
            });
            return;
        }
        if self.pages.visible_child_name().as_deref() == Some("compare")
            && (comparison::view_action(id)
                || ["properties", "histogram", "previous-image", "next-image"].contains(&id))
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
            "browser" => self.set_mode("browser"),
            "editor" => {
                self.set_mode("editor");
                self.set_viewer(true);
                self.resume_prepared_action();
            }
            "viewer" | "edit-image" | "histogram" | "properties" | "curve-visibility"
            | "hud-pin" | "reset-layout" => self.instrument_command(id),
            "guides" => {
                self.select_tool("navigate");
                if self.active_tool.get() == "navigate" {
                    self.show_guide_controls();
                }
            }
            "comparison" => self.set_mode("compare"),
            "open-folder" => self.folder_dialog(),
            "location" => {
                self.browser.location.grab_focus();
                self.browser.location.select_region(0, -1);
            }
            "folder-up" => self.folder_up(),
            "folder-refresh" => self.folder_refresh(),
            "browser-nav" => self.toggle_browser_nav(),
            "browser-metadata" => self.toggle_browser_metadata(),
            "open-selected" => self.open_selected(),
            "compare-selected" => self.compare_selected(),
            "previous-image" => self.adjacent_image(false),
            "next-image" => self.adjacent_image(true),
            "filmstrip" => {
                self.browser.filmstrip_touched.set(true);
                let shown = !self.browser.filmstrip_requested.get();
                self.browser.filmstrip_requested.set(shown);
                self.browser.filmstrip.set_visible(
                    shown && self.pages.visible_child_name().as_deref() == Some("editor"),
                );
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
                if self.pages.visible_child_name().as_deref() == Some("compare") {
                    self.comparison_fullscreen(false);
                    self.set_mode("browser");
                }
                self.window.close();
            }
            "next" => {
                if !self.finish_input() {
                    return;
                }
                self.cancel_selection();
                self.holding_before.set(false);
                self.tabs.borrow_mut().next();
                self.hydrate_text();
                self.set_mode("editor");
                self.refresh(true);
                if self
                    .tabs
                    .borrow()
                    .active()
                    .is_some_and(|t| t.session.is_some() && t.current.is_none())
                {
                    self.schedule_active();
                }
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
            "selection-apply" => self.apply_selection_preview(),
            "selection-cancel" => {
                self.cancel_selection();
            }
            "undo" | "redo" => {
                self.cancel_selection();
                self.edit_now(|s| s.undo(id == "redo"), true);
            }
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
            "inspector" => {
                if self.viewer.get() {
                    self.set_viewer(false);
                    self.show_inspector(true);
                    return;
                }
                self.show_inspector(!self.inspector_shown());
                if !self.inspector_shown() {
                    self.canvas.grab_focus();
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
            "pan-left" => self.change_view(|v, _, _, _| v.pan_by([32., 0.])),
            "pan-right" => self.change_view(|v, _, _, _| v.pan_by([-32., 0.])),
            "pan-up" => self.change_view(|v, _, _, _| v.pan_by([0., 32.])),
            "pan-down" => self.change_view(|v, _, _, _| v.pan_by([0., -32.])),
            "before" | "wipe" => {
                if let Some(t) = self.tabs.borrow_mut().active_mut() {
                    let mode = 2;
                    t.comparison = if t.comparison == mode { 0 } else { mode };
                }
                self.refresh(false);
            }
            "hold-before" => {
                if let Some(t) = self.tabs.borrow_mut().active_mut() {
                    t.comparison = if t.comparison == 1 { 0 } else { 1 };
                }
                self.refresh(false);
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
    pub(super) fn open_path(self: &Rc<Self>, path: PathBuf) {
        self.open_path_from(path, false);
    }

    pub(super) fn open_path_from(self: &Rc<Self>, path: PathBuf, navigation: bool) {
        self.browser.close_menus();
        if self.text_dirty.get() && !self.resolving_text.get() {
            let weak = Rc::downgrade(self);
            self.resolve_text(move || {
                if let Some(ui) = weak.upgrade() {
                    ui.open_path_from(path.clone(), navigation);
                }
            });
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
        let existing = self
            .tabs
            .borrow()
            .items
            .iter()
            .find(|t| t.source.as_ref() == Some(&path))
            .map(|t| t.id);
        if let Some(id) = existing {
            if !self.finish_input() {
                return;
            }
            self.set_viewer(true);
            self.replace_navigation_tab(Some(id));
            self.tabs.borrow_mut().active = Some(id);
            if !navigation {
                self.tabs.borrow_mut().get_mut(id).expect("existing tab").navigation_open = false;
            }
            self.index_image_folder(&path);
            self.remember_location(path);
            self.begin_photo_open(id);
            self.refresh(true);
            if self
                .tabs
                .borrow()
                .active()
                .is_some_and(|t| t.session.is_some() && t.current.is_none())
            {
                self.schedule_active();
            }
            return;
        }
        if !self.finish_input() {
            return;
        }
        self.cancel_selection();
        self.pause_thumbnails();
        self.holding_before.set(false);
        self.replace_navigation_tab(None);
        self.set_viewer(true);
        let title = path
            .file_name()
            .map_or_else(|| "Document".into(), |s| s.to_string_lossy().into_owned());
        let id = self.tabs.borrow_mut().add(title, Some(path.clone()));
        self.begin_photo_open(id);
        self.tabs.borrow_mut().get_mut(id).expect("new tab").navigation_open = navigation;
        let cancel = self
            .tabs
            .borrow()
            .active()
            .expect("new tab")
            .job_cancel
            .clone();
        let result = self.worker.borrow_mut().enqueue(Job {
            tab: id,
            ticket: 0,
            cancel,
            task: self.view_open_task(path, true),
        });
        if let Err(e) = result {
            self.fail_tab(id, &e);
        }
        self.refresh(true);
    }

    fn replace_navigation_tab(&self, target: Option<TabId>) {
        let previous = self.tabs.borrow().active()
            .filter(|tab| {
                Some(tab.id) != target
                    && tab.navigation_open
                    && tab.session.is_none()
                    && tab.readonly.is_none()
                    && tab.viewing.as_ref().is_none_or(|view| view.preparing.is_none())
            })
            .map(|tab| tab.id);
        if let Some(id) = previous {
            self.worker.borrow_mut().cancel_tab(id);
            self.tabs.borrow_mut().remove(id);
        }
    }

    pub(super) fn view_open_task(&self, path: PathBuf, use_warm_fit: bool) -> Task {
        if !crate::worker::viewing::supports(&path) {
            return Task::Open(path);
        }
        Task::ViewOpen { path, edge: self.view_fit_edge(), use_warm_fit }
    }

    pub(super) fn view_fit_edge(&self) -> u32 {
        let scale = self.window.scale_factor().max(1);
        (self.canvas.width().max(self.canvas.height()) * scale).clamp(1440, 2560) as u32
    }

    pub(super) fn prepare_view(self: &Rc<Self>, action: PrepareAction) -> bool {
        let job = {
            let mut tabs = self.tabs.borrow_mut();
            let Some(tab) = tabs.active_mut() else { return false };
            if tab.session.is_some() {
                return false;
            }
            let Some(view) = tab.viewing.as_mut() else { return false };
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
            if let Some(view) = self.tabs.borrow_mut().get_mut(id).and_then(|tab| tab.viewing.as_mut()) {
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
            PrepareAction::Save(save_as) => self.save_tab(id, save_as),
            PrepareAction::Export => self.export_dialog(),
        }
    }

    pub(super) fn resume_prepared_action(self: &Rc<Self>) {
        if self.pages.visible_child_name().as_deref() != Some("editor") {
            return;
        }
        let prepared = self.tabs.borrow_mut().active_mut().and_then(|tab| {
            tab.prepared_action.take().map(|action| (tab.id, action))
        });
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
            let Some(view) = tab.viewing.as_mut() else { return };
            if view.preparing.is_some() || tab.opening || tab.session.is_some() {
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
            let covered = tab.current_region.is_some_and(|current| current.covers(region));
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
            if let Some(view) = self.tabs.borrow_mut().get_mut(id).and_then(|tab| tab.viewing.as_mut()) {
                view.requested = None;
            }
            self.fail_tab(id, &error);
        }
    }
    pub(super) fn new_document(self: &Rc<Self>, w: u32, h: u32) {
        if self.text_dirty.get() && !self.resolving_text.get() {
            let weak = Rc::downgrade(self);
            self.resolve_text(move || {
                if let Some(ui) = weak.upgrade() {
                    ui.new_document(w, h);
                }
            });
            return;
        }
        if !self.finish_input() {
            return;
        }
        self.cancel_selection();
        self.holding_before.set(false);
        self.set_mode("editor");
        let id = self.tabs.borrow_mut().add("Untitled".into(), None);
        let cancel = self
            .tabs
            .borrow()
            .active()
            .expect("new tab")
            .job_cancel
            .clone();
        let result = self.worker.borrow_mut().enqueue(Job {
            tab: id,
            ticket: 0,
            cancel,
            task: Task::New(w, h),
        });
        if let Err(e) = result {
            self.fail_tab(id, &e);
        }
        self.refresh(true);
    }
    pub(super) fn fail_tab(&self, id: TabId, error: &str) {
        if let Some(t) = self.tabs.borrow_mut().get_mut(id) {
            t.opening = false;
            t.pending_since = None;
            t.error = Some(error.into());
        }
        self.message(error);
    }
    pub(super) fn schedule_active(self: &Rc<Self>) {
        self.request_active_render(false);
    }
    pub(super) fn schedule_view_render(self: &Rc<Self>) {
        self.request_active_render(true);
    }
    fn request_active_render(self: &Rc<Self>, reuse_region: bool) {
        let Some(id) = self.tabs.borrow().active else {
            return;
        };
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
            let viewport = if self.canvas.is_mapped() {
                [self.canvas.width(), self.canvas.height()]
            } else {
                [self.pages.width(), self.pages.height()]
            }.map(|extent| f64::from(extent.max(1)));
            let scale = self.window.scale_factor();
            s.view.reconcile(
                d,
                viewport,
                scale,
            );
            let region = s.view.render_region(
                d,
                viewport,
                scale,
            );
            let mut identity = FrameIdentity::new(id, t.serial + 1, &current, preview, s.view.epoch);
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
                    t.current_region = Some(region);
                    t.before_region = Some(region);
                    t.pending_since = None;
                    drop(cached);
                    drop(tabs);
                    self.schedule_selection_display();
                    return;
                }
            }
            t.pending_since = Some(Instant::now());
            let opening = if t.before.is_none() || t.before_region != Some(region) {
                Some(s.opening.clone())
            } else {
                None
            };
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
        if let Err(e) = result {
            self.fail_tab(id, &e);
        }
        self.schedule_selection_display();
    }
    pub(super) fn completed(self: &Rc<Self>, done: Finished) {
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
                    self.export_cancel.borrow_mut().take();
                    *self.export_result.borrow_mut() =
                        format!("Replacement review failed before publication: {error}");
                    self.message(&self.export_result.borrow());
                    self.quit_pending.set(false);
                }
            }
            return;
        }
        if let Completion::Export(result) = done.completion {
            self.export_cancel.borrow_mut().take();
            let message = match result {
                Ok(receipt) => export::receipt_text(&receipt, false),
                Err(visualysium_formats::export::FileExportError::PublishedDurabilityUnknown { receipt, cause }) =>
                    format!("{}\nDirectory durability could not be confirmed: {cause}. Inspect the destination before retrying.", export::receipt_text(&receipt, true)),
                Err(error @ visualysium_formats::export::FileExportError::Conflict { .. }) =>
                    format!("Export failed before publication: {error}"),
                Err(error) => error.to_string(),
            };
            *self.export_result.borrow_mut() = message.clone();
            self.message(if message.starts_with("Export complete:") { "Export complete. The destination and detailed receipt are available in Export." } else if message.starts_with("Published") { "Export published; durability could not be confirmed. Review the receipt in Export before retrying." } else { "Export failed. Review the details in Export." });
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
        let mut render = false;
        let mut opened = false;
        let mut closed = false;
        let mut prepared_action = None;
        {
            let mut tabs = self.tabs.borrow_mut();
            let Some(t) = tabs.get_mut(done.tab) else {
                return;
            };
            match done.completion {
                Completion::Open(result) => {
                    if !t.accepts_open(done.ticket) {
                        return;
                    }
                    t.opening = false;
                    opened = true;
                    t.pending_since = None;
                    match result {
                        Ok(Opened::Editable(s)) => {
                            t.viewing = None;
                            t.session = Some(s);
                            t.error = None;
                            render = true;
                        }
                        Ok(Opened::Viewing(photo)) => {
                            let viewing::ViewedPhoto { source, fit, .. } = *photo;
                            let fit: gdk::Texture = fit.texture().upcast();
                            t.current = Some(fit.clone());
                            t.current_stamp = done.ticket + 1;
                            t.current_region = None;
                            t.readonly = None;
                            t.viewing = Some(ViewingTab { source, fit, requested: None, preparing: None });
                            t.error = None;
                            if std::env::var_os("VISUALYSIUM_OPEN_PROBE").is_some() {
                                eprintln!("open_probe viewer_fit tab={} dimensions={:?}", t.id, t.dimensions());
                            }
                        }
                        Ok(Opened::ReadOnly {
                            frame,
                            dimensions,
                            reason,
                        }) => {
                            t.viewing = None;
                            t.readonly = Some((dimensions, reason));
                            t.current = Some(frame.texture().upcast());
                            t.current_region = Some(crate::view::RenderRegion::full(dimensions));
                            t.error = None;
                        }
                        Err(e) => t.error = Some(e),
                    }
                }
                Completion::ViewDetail { region, result } => {
                    let Some(view) = t.viewing.as_mut() else { return };
                    if t.serial != done.ticket || t.render_cancel.check().is_err() || view.requested != Some(region) {
                        return;
                    }
                    view.requested = None;
                    t.pending_since = None;
                    match result {
                        Ok(frame) => {
                            t.current = Some(frame.texture().upcast());
                            t.current_stamp = done.ticket + 1;
                            t.current_region = Some(region);
                            if std::env::var_os("VISUALYSIUM_OPEN_PROBE").is_some() {
                                eprintln!("open_probe viewer_detail tab={} region={region:?}", t.id);
                            }
                        }
                        Err(error) => t.error = Some(error),
                    }
                }
                Completion::PrepareViewing(result) => {
                    if t.serial != done.ticket || t.job_cancel.check().is_err() {
                        return;
                    }
                    let Some(action) = t.viewing.as_mut().and_then(|view| view.preparing.take()) else { return };
                    t.pending_since = None;
                    match result {
                        Ok(mut session) => {
                            session.view = t.view;
                            t.session = Some(session);
                            t.error = None;
                            if active && self.pages.visible_child_name().as_deref() == Some("editor") {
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
                            t.viewing = None;
                            t.current = Some(current.texture().upcast());
                            t.current_stamp = identity.serial;
                            t.current_region = Some(identity.region);
                            if let Some(before) = before {
                                t.before = Some(before.texture().upcast());
                                t.before_region = Some(identity.region);
                            }
                            if active && t.view().fit && identity.preview.is_none() {
                                self.fit_frame.replace(FitFrame::capture(&identity, t));
                            }
                            t.error = None;
                        }
                        Err(e) => {
                            t.error = Some(format!("Preview failed: {e}. Last valid pixels are retained. Retry the preview or undo the edit."));
                        }
                    }
                }
                Completion::Save {
                    coordinator,
                    result,
                } => {
                    t.saving = false;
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
                                    t.error=Some(format!("Save acknowledgement failed: {e}. Unsaved work is retained."));
                                    self.quit_pending.set(false);
                                }
                            },
                            Err(e) => {
                                t.error=Some(format!("Native save failed or durability is unknown: {e}. Unsaved work is retained. Retry Save or choose Save As."));
                                self.quit_pending.set(false);
                            }
                        }
                    }
                    t.close_after_save = false;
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
        if opened {
            let path = self
                .tabs
                .borrow()
                .items
                .iter()
                .find(|t| t.id == done.tab && t.error.is_none())
                .and_then(|t| t.source.clone());
            if let Some(path) = path {
                if active && self.pages.visible_child_name().as_deref() == Some("editor") {
                    self.index_image_folder(&path);
                }
                self.remember_location(path);
            }
        }
        if closed {
            self.worker.borrow_mut().cancel_tab(done.tab);
            self.tabs.borrow_mut().remove(done.tab);
        }
        if active || closed {
            self.refresh(opened || closed);
            if opened
                && self
                    .tabs
                    .borrow()
                    .active()
                    .is_some_and(|t| t.dimensions().is_some())
                && self.pages.visible_child_name().as_deref() == Some("editor")
            {
                self.canvas.grab_focus();
            }
            let error = self.tabs.borrow().active().and_then(|t| t.error.clone());
            if let Some(e) = error {
                self.message(&e);
            }
        } else {
            self.update_tabs();
        }
        if render && active {
            self.schedule_active();
        }
        if let Some(action) = prepared_action {
            self.run_prepared_action(done.tab, action);
        }
        if self.quit_pending.get() && !self.close_prompt.get() {
            self.continue_quit();
        }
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
        if let Some(t) = self.tabs.borrow_mut().active_mut() {
            t.selection_cancel.cancel();
            t.selection_preview = None;
            t.selection_pending = false;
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
}
