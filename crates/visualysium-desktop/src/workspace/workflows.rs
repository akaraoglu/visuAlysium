//! Window-local workflow surfaces. No processing or durable job claims live here.
use super::inspector::{body, heading};
use super::tools::{choice, unavailable};
use super::*;

pub(super) fn form() -> gtk::Box {
    let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
    for side in ["top", "bottom", "start", "end"] {
        content.set_property(&format!("margin-{side}"), 16i32);
    }
    content
}
pub(super) fn entry(panel: &gtk::Box, label: &str, value: &str) -> gtk::Entry {
    panel.append(&body(label));
    let entry = gtk::Entry::new();
    entry.set_text(value);
    entry.update_property(&[gtk::accessible::Property::Label(label)]);
    panel.append(&entry);
    entry
}
impl Workspace {
    pub(super) fn workflow_window(
        self: &Rc<Self>,
        title: &str,
        width: i32,
        height: i32,
    ) -> (adw::Window, gtk::Box, gtk::Box) {
        let main: gtk::Window = self.window.clone().upcast();
        let parent = gtk::Window::list_toplevels()
            .into_iter()
            .filter_map(|w| w.downcast::<gtk::Window>().ok())
            .find(|w| {
                if !w.is_active() {
                    return false;
                }
                let mut owner = Some(w.clone());
                while let Some(window) = owner {
                    if window == main {
                        return true;
                    }
                    owner = window.transient_for();
                }
                false
            })
            .unwrap_or(main);
        let dialog = adw::Window::builder()
            .transient_for(&parent)
            .modal(true)
            .destroy_with_parent(true)
            .title(title)
            .default_width(width.min(self.window.width().max(420)))
            .default_height(height.min(self.window.height().max(420)))
            .build();
        crate::app::apply_window_identity(&dialog);
        dialog.set_widget_name(&format!(
            "workflow-{}",
            title.split(' ').next().unwrap_or("window").to_lowercase()
        ));
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.add_css_class("editor");
        self.apply_theme_to(&root);
        let style = adw::StyleManager::default();
        let weak = root.downgrade();
        style.connect_high_contrast_notify(move |style| {
            if let Some(root) = weak.upgrade() {
                if style.is_high_contrast() {
                    root.add_css_class("high-contrast");
                } else {
                    root.remove_css_class("high-contrast");
                }
            }
        });
        let header = adw::HeaderBar::new();
        header.set_title_widget(Some(&adw::WindowTitle::new(title, "Visualysium")));
        root.append(&header);
        let content = form();
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&content)
            .build();
        root.append(&scroll);
        let footer = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        footer.add_css_class("utility-footer");
        let close = gtk::Button::with_label("Close");
        close.add_css_class("suggested-action");
        let weak = dialog.downgrade();
        close.connect_clicked(move |_| {
            if let Some(d) = weak.upgrade() {
                d.close();
            }
        });
        let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        spacer.set_hexpand(true);
        footer.append(&spacer);
        footer.append(&close);
        root.append(&footer);
        dialog.set_content(Some(&root));
        let opener = gtk::prelude::GtkWindowExt::focus(&parent).map(|w| w.downgrade());
        dialog.connect_close_request(move |_| {
            if let Some(w) = opener.as_ref().and_then(|w| w.upgrade()) {
                w.grab_focus();
            }
            glib::Propagation::Proceed
        });
        let keys = gtk::EventControllerKey::new();
        let weak = dialog.downgrade();
        keys.connect_key_pressed(move |_, key, _, _| {
            if key == gdk::Key::Escape {
                if let Some(d) = weak.upgrade() {
                    d.close();
                }
                glib::Propagation::Stop
            } else {
                glib::Propagation::Proceed
            }
        });
        dialog.add_controller(keys);
        (dialog, content, footer)
    }
    fn navigate_history(self: &Rc<Self>, tab: TabId, target: usize) {
        if self.tabs.borrow().active != Some(tab) {
            self.message("The history document is no longer active; reopen History.");
            return;
        }
        if !self.finish_input() {
            return;
        }
        self.edit_now(
            move |s| {
                let current = s.document.capture_project()?.cursor();
                for _ in target..current {
                    s.undo(false)?;
                }
                for _ in current..target {
                    s.undo(true)?;
                }
                Ok(())
            },
            true,
        );
    }

    fn history_list(self: &Rc<Self>, tab: TabId) -> gtk::ListBox {
        let list = gtk::ListBox::new();
        list.set_widget_name("history-states");
        list.add_css_class("history-list");
        list.set_selection_mode(gtk::SelectionMode::Single);
        list.set_activate_on_single_click(true);
        let capture = self
            .tabs
            .borrow()
            .active()
            .and_then(|t| t.session.as_ref())
            .and_then(|s| s.document.capture_project().ok());
        if let Some(capture) = capture {
            for (at, label) in std::iter::once("Initial committed state")
                .chain(capture.history().map(|h| h.label()))
                .enumerate()
            {
                let row = gtk::ListBoxRow::new();
                row.set_widget_name(&format!("history-state-{at}"));
                row.set_height_request(34);
                let contents = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                let dot = gtk::Box::new(gtk::Orientation::Vertical, 0);
                dot.add_css_class("history-dot");
                dot.set_valign(gtk::Align::Center);
                contents.append(&dot);
                let index = gtk::Label::new(Some(&at.to_string()));
                index.add_css_class("history-index");
                index.add_css_class("numeric");
                contents.append(&index);
                let display_label = if at == 0 && capture.history().len() == 0 {
                    "Original image"
                } else if at == 0 {
                    "Initial state"
                } else {
                    label
                };
                let text = gtk::Label::new(Some(display_label));
                text.set_xalign(0.);
                text.set_hexpand(true);
                text.set_ellipsize(gtk::pango::EllipsizeMode::End);
                set_deferred_tooltip(&text, label);
                let labels = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                labels.set_hexpand(true);
                labels.append(&text);
                contents.append(&labels);
                let cursor = capture.cursor();
                let delta = at.abs_diff(cursor);
                let steps = if delta == 1 { "step" } else { "steps" };
                let cue = if at == cursor {
                    row.add_css_class("current");
                    if capture.history().len() == 0 {
                        "No edits yet".into()
                    } else {
                        "Current".into()
                    }
                } else if at > cursor {
                    row.add_css_class("undone");
                    format!("+{delta} {steps}")
                } else {
                    format!("−{delta} {steps}")
                };
                let metadata = gtk::Label::new(Some(&cue));
                metadata.add_css_class("history-metadata");
                metadata.set_xalign(0.);
                metadata.set_wrap(true);
                metadata.set_wrap_mode(gtk::pango::WrapMode::WordChar);
                labels.append(&metadata);
                let measured = Cell::new(None);
                observe_layout(&labels, move |labels| {
                    let font_metrics = |label: &gtk::Label| {
                        let context = label.pango_context();
                        (
                            context.serial(),
                            context.font_description().map(|font| font.size()),
                            label.measure(gtk::Orientation::Vertical, -1).0,
                        )
                    };
                    let allocation = (labels.width(), font_metrics(&text), font_metrics(&metadata));
                    if allocation.0 > 0 && measured.replace(Some(allocation)) != Some(allocation) {
                        let text_width = |label: &gtk::Label| {
                            label
                                .create_pango_layout(Some(&label.text()))
                                .pixel_size()
                                .0
                        };
                        let stacked =
                            text_width(&text) + text_width(&metadata) + 8 > labels.width();
                        let orientation = if stacked {
                            gtk::Orientation::Vertical
                        } else {
                            gtk::Orientation::Horizontal
                        };
                        if labels.orientation() != orientation {
                            labels.set_orientation(orientation);
                            labels.set_spacing(if stacked { 0 } else { 8 });
                            text.set_ellipsize(if stacked {
                                gtk::pango::EllipsizeMode::None
                            } else {
                                gtk::pango::EllipsizeMode::End
                            });
                            text.set_wrap(stacked);
                            text.set_wrap_mode(gtk::pango::WrapMode::WordChar);
                        }
                    }
                });
                row.update_property(&[gtk::accessible::Property::Label(&format!(
                    "{at}, {label}, {cue}"
                ))]);
                row.set_child(Some(&contents));
                list.append(&row);
            }
            list.select_row(list.row_at_index(capture.cursor() as i32).as_ref());
        }
        let weak = Rc::downgrade(self);
        list.connect_row_activated(move |_, row| {
            if let Some(ui) = weak.upgrade() {
                ui.navigate_history(tab, row.index() as usize);
            }
        });
        list
    }

    pub(super) fn rebuild_history(self: &Rc<Self>, tab: TabId) {
        let restore_focus = gtk::prelude::GtkWindowExt::focus(&self.window)
            .is_some_and(|focus| focus.is_ancestor(&self.layers));
        clear_box(&self.layers);
        let history = self.history_list(tab);
        if let Some(current) = history.selected_row() {
            self.layers.append(&history);
            if restore_focus {
                current.grab_focus();
            }
            let current = current.downgrade();
            history.add_tick_callback(move |history, _| {
                if let Some((row, scroll)) = current.upgrade().zip(
                    history
                        .ancestor(gtk::ScrolledWindow::static_type())
                        .and_downcast::<gtk::ScrolledWindow>(),
                ) {
                    if let Some(bounds) = row.compute_bounds(history) {
                        scroll.vadjustment().clamp_page(
                            f64::from(bounds.y()),
                            f64::from(bounds.y() + bounds.height()),
                        );
                    }
                }
                glib::ControlFlow::Break
            });
        } else {
            self.layers.append(&body("History unavailable"));
        }
        self.history_revision.set(
            self.tabs
                .borrow()
                .active()
                .filter(|active| active.id == tab)
                .and_then(|active| {
                    active
                        .session
                        .as_ref()
                        .map(|session| (tab, session.document.revision()))
                }),
        );
    }

    pub(super) fn history_dialog(self: &Rc<Self>) {
        let (dialog, content, _) = self.workflow_window("History / Named Snapshots", 720, 640);
        let capture = self.tabs.borrow().active().and_then(|t| {
            t.session.as_ref().map(|s| {
                (
                    t.id,
                    t.title.clone(),
                    s.document.capture_project(),
                    s.dirty(),
                )
            })
        });
        let Some((tab, title, capture, dirty)) = capture else {
            content.append(&body("No committed document is available. Open or create a document to inspect its actual history."));
            dialog.present();
            return;
        };
        let capture = match capture {
            Ok(c) => c,
            Err(e) => {
                content.append(&body(&format!("History unavailable: {e}")));
                dialog.present();
                return;
            }
        };
        content.append(&heading(&title));
        content.append(&body(&format!(
            "Revision {:?} · cursor {} of {} · {}",
            capture.current().revision,
            capture.cursor(),
            capture.history().len(),
            if dirty {
                "Unsaved state"
            } else {
                "Matches native saved baseline"
            }
        )));
        let undo_redo = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        for id in ["undo", "redo"] {
            let b = gtk::Button::with_label(actions::get(id).label);
            let reason = self.reason(id);
            b.set_sensitive(reason.is_none());
            set_tooltip_if_changed(&b, reason.as_deref());
            let weak = Rc::downgrade(self);
            let d = dialog.downgrade();
            b.connect_clicked(move |_| {
                if let (Some(ui), Some(d)) = (weak.upgrade(), d.upgrade()) {
                    d.close();
                    ui.dispatch(id);
                    ui.history_dialog();
                }
            });
            undo_redo.append(&b);
        }
        content.append(&undo_redo);
        let list = self.history_list(tab);
        content.append(&list);
        content.append(&body("Activate a row to navigate committed history. Editing an earlier state replaces the redo branch; review before continuing."));
        let weak = Rc::downgrade(self);
        let d = dialog.downgrade();
        list.connect_row_activated(move |_, _| {
            if let (Some(ui), Some(d)) = (weak.upgrade(), d.upgrade()) {
                d.close();
                ui.history_dialog();
            }
        });
        content.append(&heading("Named Snapshots"));
        let name = entry(&content, "New snapshot name", "");
        let add = gtk::Button::with_label("New snapshot from current committed state");
        add.set_sensitive(
            !self
                .tabs
                .borrow()
                .active()
                .is_some_and(|t| t.session.as_ref().is_some_and(|s| s.has_draft())),
        );
        content.append(&add);
        let weak = Rc::downgrade(self);
        let d = dialog.downgrade();
        add.connect_clicked(move |_| {
            if let (Some(ui), Some(d)) = (weak.upgrade(), d.upgrade()) {
                if ui.tabs.borrow().active != Some(tab) { ui.message("The snapshot document is no longer active; reopen History for the current document."); return; }
                let name = name.text().to_string();
                if name.trim().is_empty() {
                    ui.message("Enter a nonempty snapshot name.");
                    return;
                }
                ui.edit(
                    move |s| {
                        s.document.name_snapshot(s.document.revision(), name)?;
                        Ok(())
                    },
                    true,
                );
                d.close();
                ui.history_dialog();
            }
        });
        let names = capture
            .current_page()
            .named()
            .map(|(id, name, _)| (id, name.to_owned()))
            .collect::<Vec<_>>();
        if names.is_empty() {
            content.append(&body("This document has no named snapshots."));
        }
        for (id, name) in names {
            content.append(&heading(&name));
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            for (label, restore) in [
                ("Restore as one undoable change", true),
                ("Delete snapshot", false),
            ] {
                let button = gtk::Button::with_label(label);
                let weak = Rc::downgrade(self);
                let d = dialog.downgrade();
                let name = name.clone();
                let title = title.clone();
                button.connect_clicked(move |_| {
                    let (Some(ui), Some(d)) = (weak.upgrade(), d.upgrade()) else { return; };
                    let confirm = adw::MessageDialog::new(Some(&d), Some(label), Some(&format!("“{name}” in “{title}”. This changes the document history, never the original file.")));
                    confirm.add_responses(&[("cancel", "Cancel"), ("confirm", "Continue")]);
                    confirm.set_close_response("cancel"); confirm.set_default_response(Some("cancel"));
                    let weak = Rc::downgrade(&ui); let d = d.downgrade();
                    confirm.connect_response(None, move |_, response| {
                        if response == "confirm" {
                            if let (Some(ui), Some(d)) = (weak.upgrade(), d.upgrade()) {
                                if ui.tabs.borrow().active != Some(tab) { ui.message("The captured document is no longer active."); return; }
                                ui.edit(move |s| { if restore { s.document.restore_snapshot(s.document.revision(), id)?; } else { s.document.remove_snapshot(id)?; } Ok(()) }, true);
                                d.close(); ui.history_dialog();
                            }
                        }
                    });
                    confirm.present();
                });
                row.append(&button);
            }
            content.append(&row);
        }
        unavailable(
            &content,
            "Rename / Compare / Pin snapshot",
            "The current public document API has no snapshot rename or standalone snapshot preview connection. Restore and Delete use the real document service.",
        );
        dialog.present();
    }
    pub(super) fn presets_dialog(self: &Rc<Self>) {
        let (dialog, content, _) = self.workflow_window("Presets", 720, 640);
        content.append(&heading("Local preset library unavailable"));
        content.append(&body("No preset store has been connected or scanned. No preset entries or thumbnails have been invented."));
        if let Some(t) = self.tabs.borrow().active() {
            if let Some(s) = &t.session {
                if let Some(texture) = &t.current {
                    let p = gtk::Picture::for_paintable(texture);
                    p.set_height_request(160);
                    p.set_can_shrink(true);
                    content.append(&p);
                }
                content.append(&body(
                    "Current editor preview · not a preset application preview",
                ));
                content.append(&heading("Current selected target operations"));
                for (at, op) in s.operations().unwrap_or_default().iter().enumerate() {
                    content.append(&body(&format!("{}. {:?} · {:?}", at + 1, op.id, op.kind)));
                }
            }
        }
        entry(&content, "Preset name / search", "");
        content.append(&body("A future validated preset includes ordered adjustment operations and their versions only. Pixels, file paths, selection geometry, masks, text and paint are excluded."));
        for label in [
            "Apply preset",
            "Save Current Adjustments",
            "Rename / Delete preset",
            "Import / Export local preset",
            "Locate missing LUT or version",
        ] {
            unavailable(
                &content,
                label,
                "Validated preset capture, storage and atomic application are not connected. No partial operation will be applied.",
            );
        }
        dialog.present();
    }
    pub(super) fn review_redo_branch(
        self: &Rc<Self>,
        continuation: impl FnOnce() + 'static,
    ) -> bool {
        let key = self.tabs.borrow().active().and_then(|t| {
            t.session.as_ref().and_then(|s| {
                if s.has_draft() {
                    return None;
                }
                s.document
                    .capture_project()
                    .ok()
                    .filter(|c| c.cursor() < c.history().len())
                    .map(|_| (t.id, s.document.revision()))
            })
        });
        let Some(key) = key.filter(|key| self.reviewed_redo.get() != Some(*key)) else {
            return false;
        };
        if self.redo_prompt.replace(true) {
            return true;
        }
        let dialog = adw::MessageDialog::new(
            Some(&self.window),
            Some("Replace the redo branch?"),
            Some(
                "This new edit starts at an earlier history state. Continue replaces its later redo branch. Cancel keeps the document and all redo history.",
            ),
        );
        dialog.set_widget_name("redo-branch-prompt");
        dialog.add_responses(&[("cancel", "Cancel"), ("continue", "Continue")]);
        dialog.set_close_response("cancel");
        dialog.set_default_response(Some("cancel"));
        let pending = RefCell::new(Some(continuation));
        let handled = Cell::new(false);
        let weak = Rc::downgrade(self);
        dialog.connect_response(None, move |dialog, response| {
            if handled.replace(true) {
                return;
            }
            dialog.close();
            if let Some(ui) = weak.upgrade() {
                ui.redo_prompt.set(false);
                ui.window.present();
                if response == "continue" {
                    let same = ui.tabs.borrow().active().filter(|t| t.id == key.0).and_then(|t| t.session.as_ref()).is_some_and(|s| s.document.revision() == key.1);
                    if same {
                        ui.reviewed_redo.set(Some(key));
                        if let Some(continuation) = pending.borrow_mut().take() { continuation(); }
                    } else { ui.message("The document changed while reviewing the redo branch; repeat the edit on its current state."); }
                } else { ui.refresh(true); }
            }
        });
        dialog.present();
        true
    }
    pub(super) fn batch_dialog(self: &Rc<Self>) {
        let (dialog, content, footer) = self.workflow_window("Batch queue", 960, 640);
        content.append(&heading("Input review · local session"));
        content.append(&body("Inputs below are selections, not queued jobs. No input fingerprints or immutable jobs have been captured. Execution is unavailable until the captured batch service is connected."));
        let list = gtk::ListBox::new();
        list.set_widget_name("batch-inputs");
        list.set_selection_mode(gtk::SelectionMode::Multiple);
        for path in self.batch_inputs.borrow().iter() {
            list.append(&body(&format!(
                "{}\n{} · Selected input; no job state or progress",
                path.file_name().unwrap_or_default().to_string_lossy(),
                path.display()
            )));
        }
        content.append(&list);
        if self.batch_inputs.borrow().is_empty() {
            content.append(&body(
                "No inputs selected. Add local files or select files in Browser.",
            ));
        }
        let controls = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let add = gtk::Button::with_label("Add files…");
        let remove = gtk::Button::with_label("Remove selected");
        let clear = gtk::Button::with_label("Clear inputs");
        controls.append(&add);
        controls.append(&remove);
        controls.append(&clear);
        content.append(&controls);
        let weak = Rc::downgrade(self);
        let d = dialog.downgrade();
        add.connect_clicked(move |_| {
            let (Some(ui), Some(d)) = (weak.upgrade(), d.upgrade()) else {
                return;
            };
            let chooser = gtk::FileDialog::builder()
                .title("Add batch inputs")
                .modal(true)
                .build();
            let weak = Rc::downgrade(&ui);
            let parent = d.clone();
            chooser.open_multiple(Some(&d), None::<&gio::Cancellable>, move |result| {
                if let Some(ui) = weak.upgrade() {
                    match result {
                        Ok(files) => {
                            for i in 0..files.n_items() {
                                if let Some(path) = files
                                    .item(i)
                                    .and_downcast::<gio::File>()
                                    .and_then(|f| f.path())
                                {
                                    if !ui.batch_inputs.borrow().contains(&path) {
                                        ui.batch_inputs.borrow_mut().push(path);
                                    }
                                }
                            }
                            parent.close();
                            ui.batch_dialog();
                        }
                        Err(e)
                            if e.matches(gtk::DialogError::Dismissed)
                                || e.matches(gtk::DialogError::Cancelled) => {}
                        Err(e) => ui.message(&format!("Batch input chooser failed: {e}")),
                    }
                }
            });
        });
        let weak = Rc::downgrade(self);
        let d = dialog.downgrade();
        remove.connect_clicked(move |_| {
            if let (Some(ui), Some(d)) = (weak.upgrade(), d.upgrade()) {
                let rows = list.selected_rows();
                for row in rows.iter().rev() {
                    ui.batch_inputs.borrow_mut().remove(row.index() as usize);
                }
                d.close();
                ui.batch_dialog();
            }
        });
        let weak = Rc::downgrade(self);
        let d = dialog.downgrade();
        clear.connect_clicked(move |_| {
            if let (Some(ui), Some(d)) = (weak.upgrade(), d.upgrade()) {
                ui.batch_inputs.borrow_mut().clear();
                d.close();
                ui.batch_dialog();
            }
        });
        choice(&content, "Preset", &["None · preset service unavailable"]);
        let destination = entry(
            &content,
            "Destination folder (review only)",
            &self.batch_destination.borrow(),
        );
        let naming = entry(
            &content,
            "Output naming pattern · {name} / {index}",
            &self.batch_naming.borrow(),
        );
        let format = choice(
            &content,
            "Output format (inspection only)",
            &[
                "PNG", "JPEG", "TIFF", "WebP", "BMP", "HEIF", "AVIF", "EXR", "ORA",
            ],
        );
        format.set_selected(self.batch_format.get());
        let policy = choice(
            &content,
            "Existing output policy",
            &[
                "Ask / Fail",
                "Unique Name",
                "Replace · explicit review required",
            ],
        );
        policy.set_selected(self.batch_policy.get());
        let names = body("");
        names.set_widget_name("batch-output-review");
        content.append(&names);
        let update = {
            let weak = Rc::downgrade(self);
            let destination = destination.downgrade();
            let naming = naming.downgrade();
            let format = format.downgrade();
            let policy = policy.downgrade();
            let names = names.downgrade();
            Rc::new(move || {
                let (
                    Some(ui),
                    Some(destination),
                    Some(naming),
                    Some(format),
                    Some(policy),
                    Some(names),
                ) = (
                    weak.upgrade(),
                    destination.upgrade(),
                    naming.upgrade(),
                    format.upgrade(),
                    policy.upgrade(),
                    names.upgrade(),
                )
                else {
                    return;
                };
                *ui.batch_destination.borrow_mut() = destination.text().to_string();
                *ui.batch_naming.borrow_mut() = naming.text().to_string();
                ui.batch_format.set(format.selected());
                ui.batch_policy.set(policy.selected());
                let extensions = [
                    "png", "jpg", "tiff", "webp", "bmp", "heif", "avif", "exr", "ora",
                ];
                let extension = extensions.get(format.selected() as usize).unwrap_or(&"png");
                let mut seen = std::collections::BTreeSet::new();
                let mut lines = vec![
                    "Proposed names only · no destination reserved, encoded or written".to_string(),
                ];
                for (at, path) in ui.batch_inputs.borrow().iter().enumerate() {
                    match batch_output(
                        path,
                        destination.text().as_str(),
                        naming.text().as_str(),
                        extension,
                        at + 1,
                    ) {
                        Ok(output) => {
                            let duplicate = !seen.insert(output.clone());
                            lines.push(format!(
                                "{} → {}{}",
                                path.file_name().unwrap_or_default().to_string_lossy(),
                                output.display(),
                                if duplicate {
                                    " · COLLISION: change name / choose explicit policy"
                                } else {
                                    ""
                                }
                            ));
                        }
                        Err(reason) => {
                            lines.push(reason.into());
                            break;
                        }
                    }
                }
                if policy.selected() == 2 {
                    lines.push("Replace requires explicit destination review before any future queue submission; no replacement is authorized here.".into());
                }
                names.set_text(&lines.join("\n"));
            })
        };
        update();
        let f = update.clone();
        destination.connect_changed(move |_| f());
        let f = update.clone();
        naming.connect_changed(move |_| f());
        let f = update.clone();
        format.connect_selected_notify(move |_| f());
        policy.connect_selected_notify(move |_| update());
        let settings = gtk::Button::with_label("Inspect export settings…");
        let weak = Rc::downgrade(self);
        settings.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.export_dialog();
            }
        });
        content.append(&settings);
        content.append(&body("Export settings inspection uses the active editor's captured document, not a batch input preview. No mutable preset or dialog settings have been captured into a job."));
        content.append(&heading(
            "Queue · Input / Preset / Destination / State / Progress and Actions",
        ));
        content.append(&body(
            "No captured queue is connected. Worker activity and job outcomes are unknown.",
        ));
        for label in [
            "Add to Queue / Start",
            "Pause dispatch / Cancel pending",
            "Retry Failed / Remove Completed",
            "Reveal Output / Captured job details",
        ] {
            unavailable(
                &content,
                label,
                "Captured batch jobs, dispatch, output receipts and cancellation are unavailable. Local selection changes do not execute processing.",
            );
        }
        footer.prepend(&body("No jobs executed"));
        dialog.present();
    }
    pub(super) fn recovery_dialog(self: &Rc<Self>) {
        let (dialog, content, footer) = self.workflow_window("Recovery", 960, 620);
        content.append(&heading("Recovery hasn’t been checked yet."));
        content.append(&body("No recovery directory discovery or scan service is connected to this desktop session. This is not a “no files found” result. Original files remain accessible with Open."));
        let list = gtk::ListBox::new();
        list.set_selection_mode(gtk::SelectionMode::Multiple);
        list.set_widget_name("recovery-list");
        list.update_property(&[gtk::accessible::Property::Label(
            "Recovery sets · not scanned",
        )]);
        let columns = gtk::Box::new(gtk::Orientation::Vertical, 12);
        let sets = gtk::Box::new(gtk::Orientation::Vertical, 8);
        sets.append(&heading("Recovery sets · selection"));
        sets.append(&list);
        sets.append(&body("Awaiting a verified scan. Selection is unavailable until real recovery sets are discovered."));
        let detail = gtk::Box::new(gtk::Orientation::Vertical, 8);
        detail.set_hexpand(true);
        detail.append(&heading("Selected recovery set"));
        for line in [
            "Thumbnail · unavailable until a verified recovery set is selected",
            "Document / advisory base path · unknown",
            "Last verified time / state / checkpoint · unknown",
            "Journal timeline · no verified endpoints",
            "Invalid tail / checkpoint integrity / missing tiles · not inspected",
        ] {
            detail.append(&body(line));
        }
        let endpoints = gtk::ListBox::new();
        endpoints.set_selection_mode(gtk::SelectionMode::Single);
        endpoints.update_property(&[gtk::accessible::Property::Label(
            "Verified checkpoint and journal timeline endpoints",
        )]);
        detail.append(&endpoints);
        columns.append(&sets);
        columns.append(&detail);
        content.append(&columns);
        let main = self.window.downgrade();
        observe_layout(&dialog, move |_| {
            if let Some(main) = main.upgrade() {
                let wide = main.width() >= 1100;
                let orientation = if wide {
                    gtk::Orientation::Horizontal
                } else {
                    gtk::Orientation::Vertical
                };
                if columns.orientation() != orientation {
                    columns.set_orientation(orientation);
                }
                let width = if wide { 320 } else { -1 };
                if sets.width_request() != width {
                    sets.set_width_request(width);
                }
            }
        });
        unavailable(
            &content,
            "Scan / Retry scan",
            "Recovery location discovery and bounded scan are not connected. No empty, loading, error or integrity result has been asserted.",
        );
        unavailable(
            &content,
            "Select verified endpoint / Recover Readable Content / Save Preview",
            "A verified recovery reader and preview are required. Recovery must create a new unsaved tab; it must never overwrite the base file.",
        );
        unavailable(
            &content,
            "Recover Selected",
            "No verified recovery sets have been selected.",
        );
        let keep = gtk::Button::with_label("Keep for Later");
        let d = dialog.downgrade();
        keep.connect_clicked(move |_| {
            if let Some(d) = d.upgrade() {
                d.close();
            }
        });
        footer.prepend(&keep);
        unavailable(
            &content,
            "Discard Selected…",
            "Recovery deletion is unavailable in this task. No recovery data or originals will be deleted.",
        );
        content.append(&body("Discard would require confirmation naming every selected set, defaulting to Keep, and excluding other live sessions. Partial tails require a last-verified-state warning before recovery."));
        dialog.present();
    }
    pub(super) fn workflow_help(self: &Rc<Self>) {
        self.help_dialog();
    }
    pub(super) fn about_workflow(self: &Rc<Self>) {
        let (dialog, content, _) = self.workflow_window("About Visualysium", 760, 640);
        let header = gtk::Box::new(gtk::Orientation::Horizontal, 14);
        header.add_css_class("about-brand-header");
        header.set_valign(gtk::Align::Center);
        let icon = gtk::Image::from_resource(crate::app::APP_ICON_RESOURCE);
        icon.set_widget_name("about-brand-icon");
        icon.set_pixel_size(56);
        icon.set_accessible_role(gtk::AccessibleRole::Presentation);
        icon.set_valign(gtk::Align::Center);
        header.append(&icon);
        let meta = gtk::Box::new(gtk::Orientation::Vertical, 4);
        meta.set_valign(gtk::Align::Center);
        let wordmark = gtk::Label::new(Some("VISUALYSIUM"));
        wordmark.set_xalign(0.);
        wordmark.add_css_class("brand-wordmark");
        wordmark.add_css_class("about-brand-wordmark");
        wordmark.update_property(&[gtk::accessible::Property::Label("Visualysium")]);
        meta.append(&wordmark);
        let version = gtk::Label::new(Some(&format!("Version {}", env!("CARGO_PKG_VERSION"))));
        version.set_xalign(0.);
        version.add_css_class("about-version");
        meta.append(&version);
        meta.append(&body(
            "A desktop editor for photographs. Project license: GPL-3.0-only.",
        ));
        header.append(&meta);
        content.append(&header);
        let disclosure = gtk::Expander::new(Some("Diagnostics"));
        let diagnostics = gtk::Box::new(gtk::Orientation::Vertical, 8);
        disclosure.set_child(Some(&diagnostics));
        content.append(&disclosure);
        diagnostics.append(&body(&format!(
            "Native Rust desktop · {} · GTK {:?}\nLicense: {} · Application ID: {}",
            std::env::consts::ARCH,
            crate::app::gtk_runtime_version(),
            env!("CARGO_PKG_LICENSE"),
            crate::app::APPLICATION_ID
        )));
        diagnostics.append(&body(&format!("Display backend: {}\nWorking document: Linear Rec.2020 f32\nPreview: approximate SDR editor rendering; output proof is not connected.", gdk::Display::default().map_or_else(|| "unavailable".into(), |d| d.type_().name().to_string()))));
        match visualysium_formats::native_capabilities() {
            Ok(c) => diagnostics.append(&body(&format!("Runtime registrations, not encode/decode proof:\nLibRaw {} · {} registered cameras\nlibheif {} · HEVC decode {} / encode {} · AV1 decode {} / encode {}\nGExiv2 encoded version {} · LittleCMS encoded version {}", c.libraw_version, c.libraw_camera_count, c.heif_version, c.hevc_decoder_registered, c.hevc_encoder_registered, c.av1_decoder_registered, c.av1_encoder_registered, c.metadata_version, c.lcms_version))),
            Err(e) => diagnostics.append(&body(&format!("Native capability query failed: {e}"))),
        }
        dialog.present();
    }
}
fn batch_output(
    input: &std::path::Path,
    folder: &str,
    pattern: &str,
    extension: &str,
    index: usize,
) -> Result<PathBuf, &'static str> {
    let stem = input
        .file_stem()
        .ok_or("Input has no filename stem.")?
        .to_string_lossy();
    let name = pattern
        .replace("{name}", &stem)
        .replace("{index}", &index.to_string());
    if name.trim().is_empty()
        || [".", ".."].contains(&name.as_str())
        || name.contains(['/', '\\', '{', '}', '\0'])
    {
        return Err(
            "Output name must be a nonempty filename, using only {name} / {index} substitutions and no path separators.",
        );
    }
    if folder.trim().is_empty() {
        return Err("Choose a destination folder to review output names.");
    }
    Ok(PathBuf::from(folder).join(format!("{name}.{extension}")))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn batch_name_review_is_local_and_rejects_paths_or_unknown_tokens() {
        let input = std::path::Path::new("/inputs/valley.tiff");
        assert_eq!(
            batch_output(input, "/outputs", "{name}-{index}", "png", 2).unwrap(),
            PathBuf::from("/outputs/valley-2.png")
        );
        for pattern in ["../{name}", "{unknown}", "", "..", "a/b", "a\\b"] {
            assert!(
                batch_output(input, "/outputs", pattern, "png", 1).is_err(),
                "{pattern}"
            );
        }
        assert!(batch_output(input, "", "{name}", "png", 1).is_err());
    }
}
