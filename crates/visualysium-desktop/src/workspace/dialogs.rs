use super::*;
impl Workspace {
    pub(super) fn selection_draft(&self) -> bool {
        self.tabs.borrow().active().is_some_and(|tab| {
            tab.selection_pending || tab.selection_preview.is_some() || tab.selection_apply_pending
        }) || (self.active_tool.get() == "freehand" && !self.local.borrow().points.is_empty())
    }

    fn selection_ready_to_apply(&self) -> bool {
        self.reason("selection-apply").is_none()
            && self.tabs.borrow().active().is_some_and(|tab| {
                !tab.selection_apply_pending
                    && tab
                        .selection_preview
                        .as_ref()
                        .is_some_and(|p| std::sync::Arc::strong_count(p) == 1)
            })
    }

    pub(super) fn edit_in_flight(&self) -> bool {
        self.redo_prompt.get()
            || self.geometry_rebase_pending.get().is_some()
            || self
                .tabs
                .borrow()
                .active()
                .is_some_and(|t| t.selection_pending || t.selection_apply_pending)
    }

    pub(super) fn transition_blocked(&self) -> bool {
        if self.edit_in_flight() {
            self.message("Wait for the current edit to finish.");
            return true;
        }
        if self.viewer.get() {
            return false;
        }
        let tool = self.active_tool.get();
        let fields = self
            .tool_pages
            .child_by_name(tool)
            .map(|panel| self.geometry_fields(tool, &panel))
            .unwrap_or_default();
        let invalid = fields
            .into_iter()
            .chain(stepper::steppers_in(self.inspector.upcast_ref()))
            .find(|spin| {
                spin.has_css_class("error")
                    || spin.is_mapped()
                        && inspector::spin_input(spin).map_or(true, |value| {
                            let range = spin.adjustment();
                            !(range.lower()..=range.upper()).contains(&value)
                        })
            });
        if let Some(spin) = invalid {
            self.message("Correct or cancel the invalid value before leaving editing.");
            spin.grab_focus();
            return true;
        }
        false
    }

    pub(super) fn block_replacement(&self, target: &Replacement) -> bool {
        if self.active_move_reserved()
            || matches!(target, Replacement::Photo(p) | Replacement::Target(p, _) if self.move_reserved(p))
        {
            self.message("Wait for the file move to finish.");
            return true;
        }
        self.transition_blocked()
    }

    pub(super) fn guard_edit_transition(self: &Rc<Self>, destination: &'static str) -> bool {
        if self.viewer.get() {
            return false;
        }
        if self.transition_blocked() {
            return true;
        }
        let tool = self.active_tool.get();
        let selection = self.selection_draft();
        let geometry = self.has_geometry_draft();
        if !self.replacement_has_draft() {
            return false;
        }
        let has_draft_prompt = gtk::Window::list_toplevels()
            .into_iter()
            .any(|w| w.is_mapped() && w.widget_name() == "draft-prompt");
        if has_draft_prompt || destination == tool {
            return true;
        }
        let source = self.replacement_source();
        let dialog =
            adw::MessageDialog::new(Some(&self.window), Some("Finish the current edit?"), None);
        dialog.set_widget_name("draft-prompt");
        dialog.add_response("keep", "Keep Editing");
        dialog.set_close_response("keep");
        dialog.set_default_response(Some("keep"));
        dialog.add_response("discard", "Discard Preview");
        dialog.set_response_appearance("discard", adw::ResponseAppearance::Destructive);
        let can_apply = !self.has_invalid_photo_input()
            && self.local_before.borrow().is_none()
            && !self.redo_prompt.get()
            && (!geometry || self.geometry_apply_button().is_some())
            && (!selection || self.selection_ready_to_apply());
        if can_apply {
            dialog.add_response("apply", "Apply");
            dialog.set_response_appearance("apply", adw::ResponseAppearance::Suggested);
        }
        let weak = Rc::downgrade(self);
        dialog.connect_response(None, move |_, response| {
            let Some(ui) = weak.upgrade() else { return };
            if ui.transition_blocked()
                || ui.replacement_source() != source
                || ui.active_tool.get() != tool
                || !ui.is_single_view()
                || ui.viewer.get()
            {
                return;
            }
            match response {
                "discard" => {
                    ui.cancel_local();
                    ui.cancel_selection();
                    ui.local.borrow_mut().clear_selection_shape();
                    ui.cancel_pending_numeric();
                    ui.cancel_inspector_input();
                    ui.cancel_draft();
                }
                "apply" if can_apply => {
                    if geometry {
                        if !ui.apply_geometry_for_replacement() {
                            return;
                        }
                    } else if selection {
                        if !ui.selection_ready_to_apply() || !ui.apply_selection_preview() {
                            return;
                        }
                    } else if !ui.commit_pending_numeric() || !ui.finish_input() {
                        return;
                    }
                }
                _ => return,
            }
            if ui.transition_blocked() || ui.replacement_has_draft() {
                return;
            }
            if destination == "viewer" {
                ui.set_viewer(true);
            } else {
                ui.select_tool(destination);
            }
        });
        dialog.present();
        true
    }

    pub(super) fn request_replacement(self: &Rc<Self>, target: Replacement) {
        if self.replacement_busy() || self.close_prompt.get() || self.block_replacement(&target) {
            return;
        }
        let previous = self
            .tabs
            .borrow()
            .active()
            .map(|tab| (tab.id, tab.title.clone(), tab.dirty(), tab.saving));
        let Some((id, title, dirty, saving)) = previous else {
            self.start_replacement(target);
            return;
        };
        if saving {
            self.message("Wait for the current save before switching images.");
            return;
        }
        if !dirty && !self.replacement_has_draft() {
            self.start_replacement(target);
            return;
        }
        let source = self.replacement_source();
        self.replacement_pending.set(true);
        self.update_actions();
        let focus =
            gtk::prelude::GtkWindowExt::focus(&self.window).map(|widget| widget.downgrade());
        let selection = self.selection_draft();
        let dialog = adw::MessageDialog::new(
            Some(&self.window),
            Some(if selection {
                "Discard the selection draft and switch?"
            } else {
                "Save changes before switching?"
            }),
            Some(&if selection {
                format!("{title}\nSwitching discards the selection draft and all unsaved changes. Cancel to keep editing.")
            } else {
                format!("{title}\nSave the current project, discard your changes, or keep working.")
            }),
        );
        dialog.set_widget_name("replacement-prompt");
        dialog.set_modal(true);
        dialog.add_responses(&[
            ("cancel", "Cancel"),
            ("discard", "Discard"),
            ("save", "Save"),
        ]);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        dialog.set_response_appearance("discard", adw::ResponseAppearance::Destructive);
        dialog.set_response_appearance("save", adw::ResponseAppearance::Suggested);
        dialog.set_response_enabled("save", !selection);
        let weak = Rc::downgrade(self);
        dialog.connect_response(None, move |_, response| {
            let Some(ui) = weak.upgrade() else { return };
            ui.replacement_pending.set(false);
            ui.update_actions();
            if let Some(widget) = focus.as_ref().and_then(glib::WeakRef::upgrade) {
                widget.grab_focus();
            }
            if ui.replacement_source() != source || ui.block_replacement(&target) {
                return;
            }
            match response {
                "discard" => ui.start_replacement(target.clone()),
                "save" => {
                    if ui.selection_draft()
                        || ui.has_invalid_photo_input()
                        || ui.local_before.borrow().is_some()
                    {
                        ui.message(
                            "Apply or correct the active draft before saving and switching images.",
                        );
                        return;
                    }
                    if !ui.commit_pending_numeric() {
                        return;
                    }
                    ui.replacement_pending.set(true);
                    if ui.has_geometry_draft() {
                        if ui.apply_geometry_for_replacement() {
                            let weak = Rc::downgrade(&ui);
                            let target = target.clone();
                            glib::idle_add_local_once(move || {
                                if let Some(ui) = weak.upgrade() {
                                    if ui.tabs.borrow().active == Some(id)
                                        && !ui.has_geometry_draft()
                                    {
                                        ui.save_before_replacement(id, target);
                                    } else {
                                        ui.replacement_pending.set(false);
                                    }
                                }
                            });
                        } else {
                            ui.replacement_pending.set(false);
                            ui.message(
                                "Correct the invalid geometry draft before switching images.",
                            );
                        }
                    } else {
                        ui.save_before_replacement(id, target.clone());
                    }
                }
                _ => {}
            }
        });
        dialog.present();
    }

    fn save_before_replacement(self: &Rc<Self>, id: TabId, target: Replacement) {
        self.replacement_save.replace(Some((id, target)));
        self.save_tab(id, false);
    }
    pub(super) fn open_dialog(self: &Rc<Self>) {
        let dialog = gtk::FileDialog::builder()
            .title("Open local photograph or native project")
            .modal(true)
            .build();
        let filter = gtk::FileFilter::new();
        filter.set_name(Some(
            "Native .vlys · JPEG · PNG · TIFF · WebP · BMP · GIF · JXL · SVG · OpenEXR · HEIF · RAW",
        ));
        for suffix in [
            "vlys", "jpg", "jpeg", "png", "tif", "tiff", "webp", "bmp", "gif", "jxl", "svg", "exr",
            "nef", "raf", "heif", "heic", "avif",
        ] {
            filter.add_suffix(suffix);
        }
        let all = gtk::FileFilter::new();
        all.set_name(Some("All files · unsupported formats report an error"));
        all.add_pattern("*");
        let filters = gio::ListStore::new::<gtk::FileFilter>();
        filters.append(&filter);
        filters.append(&all);
        dialog.set_filters(Some(&filters));
        dialog.set_default_filter(Some(&filter));
        let weak = Rc::downgrade(self);
        dialog.open(
            Some(&self.window),
            None::<&gio::Cancellable>,
            move |result| {
                if let Some(ui) = weak.upgrade() {
                    match result {
                        Ok(file) => {
                            if let Some(path) = file.path() {
                                ui.open_path(path);
                            } else {
                                ui.message("Only local files can be opened.");
                            }
                        }
                        Err(e)
                            if e.matches(gtk::DialogError::Dismissed)
                                || e.matches(gtk::DialogError::Cancelled) => {}
                        Err(e) => ui.message(&format!(
                            "The file chooser failed: {e}. Use Open to try again."
                        )),
                    }
                }
            },
        );
    }
    pub(super) fn new_dialog(self: &Rc<Self>) {
        let dialog = adw::MessageDialog::new(
            Some(&self.window),
            Some("New document"),
            Some("Create a blank transparent canvas."),
        );
        dialog.add_responses(&[("cancel", "Cancel"), ("create", "Create")]);
        dialog.set_default_response(Some("create"));
        dialog.set_close_response("cancel");
        let fields = gtk::Box::new(gtk::Orientation::Vertical, 12);
        let width = stepper::CenteredStepper::with_range(1., 131072., 1.);
        width.set_digits(0);
        width.set_value(1920.);
        let height = stepper::CenteredStepper::with_range(1., 131072., 1.);
        height.set_digits(0);
        height.set_value(1080.);
        for (label, spin) in [("Width (pixels)", &width), ("Height (pixels)", &height)] {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
            let l = gtk::Label::new(Some(label));
            l.set_hexpand(true);
            l.set_xalign(0.);
            row.append(&l);
            row.append(spin.root());
            spin.set_accessible_label(label);
            fields.append(&row);
        }
        dialog.set_extra_child(Some(&fields));
        dialog.set_response_appearance("create", adw::ResponseAppearance::Suggested);
        let weak = Rc::downgrade(self);
        dialog.connect_response(None,move |_,response|{if response=="create"{if let Some(ui)=weak.upgrade(){
            width.update();height.update();let w=width.value_as_int() as u32;let h=height.value_as_int() as u32;
            match CanvasSpec::new(w,h){Ok(_)=>ui.new_document(w,h),Err(e)=>ui.message(&format!("Canvas dimensions were not accepted: {e}. Use New to choose valid dimensions."))}
        }}});
        dialog.present();
    }
    pub(super) fn rename_dialog(self: &Rc<Self>) {
        let selected = {
            let tabs = self.tabs.borrow();
            tabs.active().and_then(|t| {
                t.session
                    .as_ref()
                    .and_then(|s| s.selected_layer().map(|l| (t.id, l)))
            })
        };
        let Some((tab, layer)) = selected else {
            return;
        };
        let dialog = adw::MessageDialog::new(Some(&self.window), Some("Rename layer"), None);
        dialog.add_responses(&[("cancel", "Cancel"), ("rename", "Rename")]);
        dialog.set_default_response(Some("rename"));
        dialog.set_close_response("cancel");
        let entry = gtk::Entry::new();
        entry.set_text(&layer.name);
        entry.set_activates_default(true);
        entry.select_region(0, -1);
        entry.update_property(&[gtk::accessible::Property::Label("Layer name")]);
        dialog.set_extra_child(Some(&entry));
        let weak = Rc::downgrade(self);
        dialog.connect_response(None, move |_, response| {
            if response == "rename" {
                if let Some(ui) = weak.upgrade() {
                    if ui.tabs.borrow().active != Some(tab) {
                        return;
                    }
                    let name = entry.text().to_string();
                    ui.edit(
                        move |s| {
                            s.apply(EditCommand::SetLayer {
                                layer: layer.id,
                                patch: LayerPatch {
                                    name: Some(name),
                                    ..Default::default()
                                },
                            })
                        },
                        true,
                    );
                }
            }
        });
        dialog.present();
    }
    pub(super) fn request_close(self: &Rc<Self>, id: TabId) {
        if self.close_prompt.get() {
            return;
        }
        // Leaving a native numeric field commits its valid value before asking
        // whether this document can be discarded.
        gtk::prelude::GtkWindowExt::set_focus(&self.window, None::<&gtk::Widget>);
        let info = {
            let tabs = self.tabs.borrow();
            tabs.items
                .iter()
                .find(|t| t.id == id)
                .map(|t| (t.title.clone(), t.dirty(), t.saving))
        };
        let Some((title, dirty, saving)) = info else {
            return;
        };
        if saving {
            self.message("Saving your project… Keep this window open.");
            return;
        }
        if !dirty {
            self.remove_tab(id);
            return;
        }
        self.close_prompt.set(true);
        let dialog = adw::MessageDialog::new(
            Some(&self.window),
            Some(&format!("Save changes to “{title}”?")),
            Some("Save the complete native project, discard this document, or return to editing."),
        );
        dialog.add_responses(&[
            ("cancel", "Cancel"),
            ("discard", "Discard"),
            ("save", "Save"),
        ]);
        dialog.set_default_response(Some("save"));
        dialog.set_close_response("cancel");
        dialog.set_response_appearance("discard", adw::ResponseAppearance::Destructive);
        dialog.set_response_appearance("save", adw::ResponseAppearance::Suggested);
        let weak = Rc::downgrade(self);
        dialog.connect_response(None, move |_, response| {
            if let Some(ui) = weak.upgrade() {
                ui.close_prompt.set(false);
                match response {
                    "discard" => ui.remove_tab(id),
                    "save" => {
                        if let Some(t) = ui.tabs.borrow_mut().get_mut(id) {
                            t.close_after_save = true;
                        }
                        ui.save_tab(id, false);
                    }
                    _ => {
                        ui.quit_pending.set(false);
                        if let Some(t) = ui.tabs.borrow_mut().get_mut(id) {
                            t.close_after_save = false;
                        }
                    }
                }
            }
        });
        dialog.present();
    }
    pub(super) fn remove_tab(self: &Rc<Self>, id: TabId) {
        self.invalidate_navigation();
        self.worker.borrow_mut().cancel_tab(id);
        self.tabs.borrow_mut().remove(id);
        self.refresh(true);
        self.sync_hud_visibility();
        if self.quit_pending.get() {
            self.continue_quit();
        }
    }
    pub(super) fn continue_quit(self: &Rc<Self>) {
        if self.close_prompt.get() {
            return;
        }
        let (dirty, saving) = {
            let tabs = self.tabs.borrow();
            (
                tabs.items
                    .iter()
                    .find(|t| t.dirty() && !t.saving)
                    .map(|t| t.id),
                tabs.items.iter().any(|t| t.saving),
            )
        };
        if let Some(id) = dirty {
            self.tabs.borrow_mut().active = Some(id);
            self.refresh(true);
            self.request_close(id);
        } else if !saving {
            self.quit_pending.set(false);
            self.window.close();
        }
    }
    pub(super) fn save_active(self: &Rc<Self>, save_as: bool) {
        if self.prepare_view(PrepareAction::Save(save_as)) {
            return;
        }
        let id = self.tabs.borrow().active;
        if let Some(id) = id {
            self.save_tab(id, save_as);
        }
    }
    pub(super) fn save_tab(self: &Rc<Self>, id: TabId, save_as: bool) {
        let info = {
            let mut tabs = self.tabs.borrow_mut();
            let Some(t) = tabs.get_mut(id) else {
                return;
            };
            if t.saving {
                return;
            }
            let Some(s) = t.session.as_mut() else {
                return;
            };
            if let Err(e) = s.commit() {
                self.message(&format!(
                    "The active adjustment could not be committed: {e}."
                ));
                self.replacement_save.borrow_mut().take();
                self.replacement_pending.set(false);
                return;
            }
            (s.path().map(PathBuf::from), t.title.clone())
        };
        if let (false, Some(path)) = (save_as, info.0) {
            self.start_save(id, path);
            return;
        }
        let dialog = gtk::FileDialog::builder()
            .title("Save native Visualysium project")
            .initial_name(format!("{}.vlys", info.1.trim_end_matches(".vlys")))
            .modal(true)
            .build();
        let filter = gtk::FileFilter::new();
        filter.set_name(Some("Complete native project (.vlys)"));
        filter.add_suffix("vlys");
        let filters = gio::ListStore::new::<gtk::FileFilter>();
        filters.append(&filter);
        dialog.set_filters(Some(&filters));
        dialog.set_default_filter(Some(&filter));
        let weak = Rc::downgrade(self);
        dialog.save(
            Some(&self.window),
            None::<&gio::Cancellable>,
            move |result| {
                if let Some(ui) = weak.upgrade() {
                    match result {
                        Ok(file) => {
                            if let Some(path) = file.path() {
                                ui.start_save(id, path);
                            } else {
                                ui.save_cancelled(id);
                                ui.message("Choose a local destination for native saving.");
                            }
                        }
                        Err(e)
                            if e.matches(gtk::DialogError::Dismissed)
                                || e.matches(gtk::DialogError::Cancelled) =>
                        {
                            ui.save_cancelled(id)
                        }
                        Err(e) => {
                            ui.save_cancelled(id);
                            ui.message(&format!(
                                "The save chooser failed: {e}. Unsaved work is retained."
                            ));
                        }
                    }
                }
            },
        );
    }
    pub(super) fn save_cancelled(&self, id: TabId) {
        if self
            .replacement_save
            .borrow_mut()
            .take_if(|(source, _)| *source == id)
            .is_some()
        {
            self.replacement_pending.set(false);
        }
        self.quit_pending.set(false);
        if let Some(t) = self.tabs.borrow_mut().get_mut(id) {
            t.close_after_save = false;
        }
    }
    pub(super) fn start_save(self: &Rc<Self>, id: TabId, path: PathBuf) {
        if self.move_reserved(&path) {
            self.save_cancelled(id);
            self.message("Wait for the file move to finish.");
            return;
        }
        if !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("vlys"))
        {
            self.save_cancelled(id);
            self.message("Choose a filename ending in .vlys so this native project can be reopened. Use Save As to choose the destination again; unsaved work is retained.");
            return;
        }
        let job = {
            let mut tabs = self.tabs.borrow_mut();
            let Some(t) = tabs.get_mut(id) else {
                return;
            };
            if t.saving {
                return;
            }
            let Some(s) = t.session.as_mut() else {
                return;
            };
            let capture = match s.document.capture_project() {
                Ok(c) => c,
                Err(e) => {
                    self.message(&format!(
                        "Could not capture the native project: {e}. Unsaved work is retained."
                    ));
                    t.close_after_save = false;
                    self.quit_pending.set(false);
                    self.replacement_save.borrow_mut().take();
                    self.replacement_pending.set(false);
                    return;
                }
            };
            t.job_cancel = CancelToken::default();
            t.saving = true;
            t.saving_path = Some(path.clone());
            t.previous_project_path = s.path().map(PathBuf::from);
            t.error = None;
            Job {
                tab: id,
                ticket: 0,
                cancel: t.job_cancel.clone(),
                task: Task::Save {
                    coordinator: std::mem::take(&mut s.saves),
                    capture,
                    path,
                    options: s.save_options.clone(),
                },
            }
        };
        let result = self.worker.borrow_mut().try_enqueue(job);
        if let Err((job, error)) = result {
            if let Some(t) = self.tabs.borrow_mut().get_mut(id) {
                t.saving = false;
                t.saving_path = None;
                t.previous_project_path = None;
                t.close_after_save = false;
                if let (Some(s), Task::Save { coordinator, .. }) = (t.session.as_mut(), job.task) {
                    s.saves = coordinator;
                }
            }
            self.save_cancelled(id);
            self.quit_pending.set(false);
            self.message(&error);
        }
        self.refresh(false);
    }
    pub(super) fn search_dialog(self: &Rc<Self>) {
        let width = 640.min((self.window.width() - 32).max(240));
        let prior_focus =
            gtk::prelude::GtkWindowExt::focus(&self.window).map(|widget| widget.downgrade());
        let dispatched = Rc::new(Cell::new(false));
        let dialog = adw::Window::builder()
            .transient_for(&self.window)
            .modal(true)
            .destroy_with_parent(true)
            .title("Search actions")
            .default_width(width)
            .default_height(420.min((self.window.height() - 32).max(180)))
            .resizable(false)
            .build();
        let content = gtk::Box::new(gtk::Orientation::Vertical, 8);
        content.set_margin_top(16);
        content.set_margin_bottom(16);
        content.set_margin_start(16);
        content.set_margin_end(16);
        let entry = gtk::SearchEntry::new();
        entry.set_placeholder_text(Some("Search actions"));
        content.append(&entry);
        let list = gtk::ListBox::new();
        list.set_selection_mode(gtk::SelectionMode::Single);
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&list)
            .build();
        content.append(&scroll);
        let feedback = gtk::Label::new(Some(
            "↑ ↓ select · Enter runs an available action · Escape closes",
        ));
        feedback.set_wrap(true);
        feedback.set_xalign(0.);
        feedback.add_css_class("muted");
        content.append(&feedback);
        let toolbar = adw::ToolbarView::new();
        let header = adw::HeaderBar::new();
        header.set_show_start_title_buttons(false);
        header.set_show_end_title_buttons(true);
        header.set_decoration_layout(Some(":close"));
        toolbar.add_top_bar(&header);
        toolbar.set_content(Some(&content));
        dialog.set_content(Some(&toolbar));
        let weak = Rc::downgrade(self);
        let ran = dispatched.clone();
        dialog.connect_unmap(move |_| {
            if ran.get() {
                return;
            }
            let prior_focus = prior_focus.clone();
            let weak = weak.clone();
            glib::idle_add_local_once(move || {
                if let Some(widget) = prior_focus.and_then(|focus| focus.upgrade()) {
                    if widget.is_mapped() && widget.is_sensitive() && widget.grab_focus() {
                        return;
                    }
                }
                if let Some(ui) = weak.upgrade() {
                    let mode = ui.active_page();
                    let restored = if mode == "browser" {
                        ui.browser.focus_files()
                    } else if mode == "compare" {
                        let pane = &ui.comparison.panes[ui.comparison.active.get()].canvas;
                        pane.is_mapped() && pane.grab_focus()
                    } else {
                        ui.canvas.is_mapped() && ui.canvas.grab_focus()
                    };
                    if restored || ui.welcome_open.is_mapped() && ui.welcome_open.grab_focus() {
                        return;
                    }
                    if let Some(search) = ui.search_button.get() {
                        search.grab_focus();
                    }
                }
            });
        });
        let dialog_weak = dialog.downgrade();
        entry.connect_stop_search(move |_| {
            if let Some(dialog) = dialog_weak.upgrade() {
                dialog.close();
            }
        });
        let ids = Rc::new(RefCell::new(Vec::<&'static str>::new()));
        let populate = {
            let weak = Rc::downgrade(self);
            let entry = entry.downgrade();
            let list = list.downgrade();
            let ids = ids.clone();
            let feedback = feedback.downgrade();
            Rc::new(move || {
                let (Some(ui), Some(entry), Some(list)) =
                    (weak.upgrade(), entry.upgrade(), list.upgrade())
                else {
                    return;
                };
                while let Some(child) = list.first_child() {
                    list.remove(&child);
                }
                let query = entry.text().to_lowercase();
                ids.borrow_mut().clear();
                for a in INVENTORY.iter().filter(|a| {
                    format!("{} {}", a.label, a.context)
                        .to_lowercase()
                        .contains(&query)
                }) {
                    ids.borrow_mut().push(a.id);
                    let row = gtk::ListBoxRow::new();
                    row.add_css_class("action-result");
                    row.set_height_request(40);
                    let box_ = gtk::Box::new(gtk::Orientation::Vertical, 0);
                    let line = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                    let label = gtk::Label::new(Some(a.label));
                    label.set_xalign(0.);
                    label.set_hexpand(true);
                    label.set_ellipsize(gtk::pango::EllipsizeMode::End);
                    line.append(&label);
                    let context = gtk::Label::new(Some(a.context));
                    context.add_css_class("muted");
                    line.append(&context);
                    let shortcut = gtk::Label::new(Some(&ui.binding_label(a)));
                    shortcut.add_css_class("numeric");
                    line.append(&shortcut);
                    box_.append(&line);
                    if let Some(reason) = ui.reason(a.id) {
                        let reason_label = gtk::Label::new(Some(&reason));
                        reason_label.set_ellipsize(gtk::pango::EllipsizeMode::End);
                        reason_label.set_xalign(0.);
                        reason_label.add_css_class("muted");
                        box_.append(&reason_label);
                        set_tooltip_if_changed(&row, Some(&reason));
                    }
                    row.set_child(Some(&box_));
                    list.append(&row);
                }
                list.select_row(list.row_at_index(0).as_ref());
                if let Some(feedback) = feedback.upgrade() {
                    feedback.set_text(if ids.borrow().is_empty() {
                        "No matching actions"
                    } else {
                        "↑ ↓ select · Enter runs an available action · Escape closes"
                    });
                }
            })
        };
        populate();
        let repopulate = populate.clone();
        entry.connect_changed(move |_| repopulate());
        let run = {
            let weak = Rc::downgrade(self);
            let dialog = dialog.downgrade();
            let list = list.downgrade();
            let feedback = feedback.downgrade();
            let ids = ids.clone();
            Rc::new(move || {
                let (Some(ui), Some(dialog), Some(list)) =
                    (weak.upgrade(), dialog.upgrade(), list.upgrade())
                else {
                    return;
                };
                let Some(id) = list
                    .selected_row()
                    .and_then(|r| ids.borrow().get(r.index() as usize).copied())
                else {
                    return;
                };
                if let Some(reason) = ui.reason(id) {
                    if let Some(feedback) = feedback.upgrade() {
                        feedback.set_text(&reason);
                    }
                } else {
                    dispatched.set(true);
                    dialog.close();
                    ui.dispatch(id);
                }
            })
        };
        let run_entry = run.clone();
        entry.connect_activate(move |_| run_entry());
        let run_row = run;
        list.connect_row_activated(move |_, _| run_row());
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let list_weak = list.downgrade();
        let dialog_weak = dialog.downgrade();
        let scroll_weak = scroll.downgrade();
        keys.connect_key_pressed(move |_, key, _, _| {
            if key == gdk::Key::Escape {
                if let Some(dialog) = dialog_weak.upgrade() {
                    dialog.close();
                }
                return glib::Propagation::Stop;
            }
            if matches!(key, gdk::Key::Up | gdk::Key::Down) {
                if let Some(list) = list_weak.upgrade() {
                    let at = list.selected_row().map_or(0, |r| r.index());
                    let next = if key == gdk::Key::Down {
                        at + 1
                    } else {
                        (at - 1).max(0)
                    };
                    if let Some(row) = list.row_at_index(next) {
                        list.select_row(Some(&row));
                        if let Some(scroll) = scroll_weak.upgrade() {
                            let adjustment = scroll.vadjustment();
                            let y = row
                                .compute_bounds(&list)
                                .map_or(0., |rect| f64::from(rect.y()));
                            let bottom = y + f64::from(row.height());
                            if y < adjustment.value() {
                                adjustment.set_value(y);
                            } else if bottom > adjustment.value() + adjustment.page_size() {
                                adjustment.set_value(bottom - adjustment.page_size());
                            }
                        }
                    }
                }
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        dialog.add_controller(keys);
        let previous = self.inspector_transition.replace(true);
        self.cancel_inspector_input();
        dialog.present();
        entry.grab_focus();
        self.inspector_transition.set(previous);
    }
    pub(super) fn help_dialog(self: &Rc<Self>) {
        let (dialog, content, _) = self.workflow_window("Keyboard shortcuts and help", 760, 640);
        let text = gtk::Label::new(Some(
            "Native text and spin editing keeps its own undo and navigation. Enter commits a numeric value; Escape restores its pre-edit value. Canvas drag / Space pans; wheel zooms at the pointer. The opening snapshot is pinned for this session. Native saves retain source float data and undo history.",
        ));
        text.set_wrap(true);
        text.set_xalign(0.);
        content.append(&text);
        for a in INVENTORY {
            let text = if let Some(reason) = a.unavailable {
                format!("{} — {reason}", a.label)
            } else {
                format!("{}   {}   · {}", self.binding_label(a), a.label, a.context)
            };
            let label = gtk::Label::new(Some(&text));
            label.set_wrap(true);
            label.set_xalign(0.);
            label.set_selectable(true);
            content.append(&label);
        }
        dialog.present();
    }
}
