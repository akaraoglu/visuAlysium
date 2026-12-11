use super::inspector::body;
use super::tools::{check, choice, colour, number};
use super::workflows::entry;
use super::*;
use visualysium_formats::export::{
    DestinationPolicy, ExportFormat, ExportSettings, FileExportReceipt, RasterDepth,
};

pub(super) fn receipt_text(receipt: &FileExportReceipt, uncertain: bool) -> String {
    format!("{}: {}\n{} bytes · {}\nDocument {:?} · captured revision {:?} · state {:?}\nNative save baseline and history unchanged.",
        if uncertain { "Published · durability unknown" } else { "Export complete" },
        receipt.destination.display(), receipt.bytes, receipt.detail, receipt.document, receipt.revision, receipt.state)
}

#[derive(Clone)]
struct Controls {
    folder: gtk::Entry,
    filename: gtk::Entry,
    format: gtk::DropDown,
    depth: gtk::DropDown,
    quality: gtk::SpinButton,
    alpha: gtk::DropDown,
    matte: gtk::ColorDialogButton,
    matte_confirm: gtk::CheckButton,
    policy: gtk::DropDown,
    replace: gtk::CheckButton,
}
impl Controls {
    fn selected(&self) -> Result<(PathBuf, ExportSettings), String> {
        if self.format.selected() > 2 {
            return Err("Choose JPEG, PNG or TIFF.".into());
        }
        if self.policy.selected() == 2 && !self.replace.is_active() {
            return Err("Confirm replacement, then review the destination fingerprint.".into());
        }
        let name = self.filename.text();
        if name.trim().is_empty()
            || name.contains(['/', '\\', '\0'])
            || [".", ".."].contains(&name.as_str())
        {
            return Err("Enter a filename without path separators.".into());
        }
        let folder = PathBuf::from(self.folder.text().as_str());
        if !folder.is_dir() {
            return Err("Choose an existing destination folder.".into());
        }
        let depth = match self.depth.selected() {
            0 => RasterDepth::Eight,
            1 => RasterDepth::Sixteen,
            _ => return Err("Choose 8-bit or 16-bit output.".into()),
        };
        let format = if self.format.selected() == 0 {
            if self.quality.has_css_class("error") {
                return Err("Enter a JPEG quality from 1 to 100.".into());
            }
            if self.depth.selected() != 0 || !self.matte_confirm.is_active() {
                return Err("Confirm the JPEG matte before exporting.".into());
            }
            let rgba = self.matte.rgba();
            if rgba.alpha() != 1. {
                return Err("JPEG requires an opaque matte.".into());
            }
            ExportFormat::Jpeg {
                space: RgbSpace::Srgb,
                quality: self.quality.value_as_int() as u8,
                matte: to_working([rgba.red(), rgba.green(), rgba.blue()], RgbSpace::Srgb),
            }
        } else {
            if self.alpha.selected() > 1 {
                return Err("Choose Preserve alpha or RGB for an opaque source.".into());
            }
            let alpha = self.alpha.selected() == 0;
            if self.format.selected() == 1 {
                ExportFormat::Png {
                    space: RgbSpace::Srgb,
                    depth,
                    alpha,
                }
            } else {
                ExportFormat::Tiff {
                    space: RgbSpace::Srgb,
                    depth,
                    alpha,
                }
            }
        };
        let ext = ["jpg", "png", "tiff"][self.format.selected() as usize];
        Ok((
            folder.join(format!("{name}.{ext}")),
            ExportSettings {
                format,
                metadata: visualysium_formats::metadata::MetadataPolicy::StripAll,
                limits: ResourceLimits::default(),
            },
        ))
    }
}

impl Workspace {
    fn queue_export(self: &Rc<Self>, task: Task) {
        let cancel = CancelToken::default();
        *self.export_cancel.borrow_mut() = Some(cancel.clone());
        *self.export_result.borrow_mut() = "Export queued · full-resolution committed snapshot. Waiting for a publication receipt.".into();
        // Export has workspace lifetime; tab cancellation/removal cannot drop its result.
        if let Err(error) = self.worker.borrow_mut().enqueue(Job {
            tab: u64::MAX - 3,
            ticket: 0,
            cancel,
            task,
        }) {
            self.export_cancel.borrow_mut().take();
            *self.export_result.borrow_mut() = format!("Export was not queued: {error}");
        }
    }
    pub(super) fn confirm_export(self: &Rc<Self>, prepared: PreparedExport) {
        let cancelled = self
            .export_cancel
            .borrow()
            .as_ref()
            .is_none_or(|c| c.check().is_err());
        if cancelled {
            self.export_cancel.borrow_mut().take();
            *self.export_result.borrow_mut() =
                "Export cancelled before publication; nothing written.".into();
            self.quit_pending.set(false);
            return;
        }
        let dialog = adw::MessageDialog::new(
            Some(&self.window), Some("Replace this exact destination?"),
            Some(&format!("{}\nCaptured destination: {} bytes · checksum {:?}\nChanges to this file after confirmation will refuse replacement.",
                prepared.path.display(), prepared.expected.length, prepared.expected.checksum)),
        );
        dialog.set_widget_name("export-replace-prompt");
        dialog.add_responses(&[("cancel", "Cancel"), ("replace", "Replace")]);
        dialog.set_close_response("cancel");
        dialog.set_response_appearance("replace", adw::ResponseAppearance::Destructive);
        let weak = Rc::downgrade(self);
        dialog.connect_response(None, move |_, response| {
            if let Some(ui) = weak.upgrade() {
                let cancel = ui.export_cancel.borrow().clone();
                if response == "replace" && cancel.as_ref().is_some_and(|c| c.check().is_ok()) {
                    let task = Task::Export {
                        capture: prepared.capture.clone(),
                        path: prepared.path.clone(),
                        settings: prepared.settings.clone(),
                        policy: DestinationPolicy::Replace {
                            confirmed: true,
                            expected: prepared.expected.clone(),
                        },
                    };
                    if let Err(error) = ui.worker.borrow_mut().enqueue(Job {
                        tab: u64::MAX - 3,
                        ticket: 0,
                        cancel: cancel.unwrap(),
                        task,
                    }) {
                        ui.export_cancel.borrow_mut().take();
                        *ui.export_result.borrow_mut() = format!("Export was not queued: {error}");
                    }
                } else {
                    ui.export_cancel.borrow_mut().take();
                    *ui.export_result.borrow_mut() =
                        "Export cancelled before publication; nothing written.".into();
                    ui.quit_pending.set(false);
                }
            }
        });
        dialog.present();
    }
    pub(super) fn export_dialog(self: &Rc<Self>) {
        if self.prepare_view(PrepareAction::Export) {
            return;
        }
        let (dialog, content, footer) = self.workflow_window("Export photograph", 640, 600);
        content.add_css_class("export-form");
        while let Some(child) = footer.first_child() {
            footer.remove(&child);
        }
        footer.set_margin_top(12);
        footer.set_margin_bottom(12);
        footer.set_margin_start(24);
        footer.set_margin_end(24);
        let capture = Rc::new(RefCell::new(None::<(TabId, DocumentSnapshot)>));
        let reference = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        let picture = gtk::Picture::new();
        picture.set_widget_name("export-reference");
        picture.set_can_shrink(true);
        picture.set_size_request(120, 80);
        picture.set_hexpand(false);
        picture.set_tooltip_text(Some("Editor reference"));
        reference.append(&picture);
        let facts = gtk::Box::new(gtk::Orientation::Vertical, 4);
        facts.set_hexpand(true);
        let attribution = body("No committed document captured");
        attribution.set_widget_name("export-capture");
        facts.append(&attribution);
        let refresh = gtk::Button::with_label("Refresh Snapshot");
        refresh.set_halign(gtk::Align::Start);
        facts.append(&refresh);
        reference.append(&facts);
        content.append(&reference);
        let stale = body("");
        stale.set_widget_name("export-stale");
        content.append(&stale);
        let fields = gtk::Box::new(gtk::Orientation::Vertical, 6);
        fields.set_widget_name("export-columns");
        content.append(&fields);
        let folder_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let folder = gtk::Entry::new();
        folder.set_widget_name("export-folder");
        folder.set_hexpand(true);
        folder.update_property(&[gtk::accessible::Property::Label("Destination folder")]);
        folder.set_placeholder_text(Some("Destination folder"));
        folder_row.append(&folder);
        let choose = gtk::Button::with_label("Choose…");
        folder_row.append(&choose);
        fields.append(&folder_row);
        let folder_weak = folder.downgrade();
        let parent = dialog.downgrade();
        choose.connect_clicked(move |_| {
            let (Some(parent), Some(folder)) = (parent.upgrade(), folder_weak.upgrade()) else {
                return;
            };
            gtk::FileDialog::builder()
                .title("Export destination folder")
                .modal(true)
                .build()
                .select_folder(Some(&parent), None::<&gio::Cancellable>, move |result| {
                    if let Ok(file) = result {
                        if let Some(path) = file.path() {
                            folder.set_text(&path.to_string_lossy());
                        }
                    }
                });
        });
        let filename = entry(&fields, "Filename · automatic extension", "untitled");
        filename.set_widget_name("export-filename");
        let policy = choice(
            &fields,
            "Existing file",
            &["Ask / Fail", "Unique name", "Replace"],
        );
        policy.set_widget_name("export-policy");
        let replace = check(
            &fields,
            "Allow replacement after fingerprint confirmation",
            false,
        );
        replace.set_widget_name("export-replace");
        replace.set_visible(false);
        let checkbox = replace.downgrade();
        policy.connect_selected_notify(move |p| {
            if let Some(c) = checkbox.upgrade() {
                c.set_active(false);
                c.set_visible(p.selected() == 2);
            }
        });
        let format_row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        let format_fields = gtk::Box::new(gtk::Orientation::Vertical, 4);
        format_fields.set_hexpand(true);
        format_row.append(&format_fields);
        let depth_fields = gtk::Box::new(gtk::Orientation::Vertical, 4);
        format_row.append(&depth_fields);
        let format = choice(
            &format_fields,
            "Format",
            &["JPEG (.jpg)", "PNG (.png)", "TIFF (.tiff)"],
        );
        format.set_widget_name("export-format");
        format.set_selected(1);
        let depth = choice(&depth_fields, "Depth", &["8-bit", "16-bit"]);
        depth.set_widget_name("export-depth");
        depth.set_selected(1);
        fields.append(&format_row);
        let quality = number(&fields, "JPEG quality", 1., 100., 90., 1.);
        let alpha = choice(
            &fields,
            "Alpha",
            &["Preserve alpha", "RGB · opaque source only"],
        );
        alpha.set_widget_name("export-alpha");
        let matte = colour(&fields, "JPEG matte");
        if let Some(chooser) = matte.dialog() {
            chooser.set_with_alpha(false);
        }
        matte.set_rgba(&gdk::RGBA::WHITE);
        matte.set_tooltip_text(Some("Opaque sRGB matte for JPEG"));
        let matte_confirm = check(&fields, "Confirm opaque JPEG matte", false);
        matte_confirm.set_widget_name("export-matte-confirm");
        let summary = body("Full resolution · embedded sRGB · 16-bit PNG");
        summary.set_widget_name("export-summary");
        fields.append(&summary);
        let reason = body("");
        reason.set_widget_name("export-validation");
        fields.append(&reason);
        let details = gtk::Expander::builder().label("Details").build();
        details.set_widget_name("export-details");
        let diagnostics = gtk::Box::new(gtk::Orientation::Vertical, 6);
        diagnostics.append(&body("Editor reference · not an output proof. Full-resolution committed capture; fixed sRGB SDR, Clip at 0 EV, StripAll descriptive metadata, embedded output ICC, format-default compression. JPEG: 8-bit RGB, 4:4:4. Export does not mark the document saved."));
        let identity = body("");
        identity.set_widget_name("export-identity");
        diagnostics.append(&identity);
        let result = body("");
        result.set_widget_name("export-receipt");
        diagnostics.append(&result);
        details.set_child(Some(&diagnostics));
        content.append(&details);
        let cancel = gtk::Button::with_label("Cancel");
        cancel.set_widget_name("export-cancel");
        footer.append(&cancel);
        let submit = gtk::Button::with_label("Export");
        submit.set_widget_name("export-submit");
        submit.add_css_class("suggested-action");
        submit.set_sensitive(false);
        footer.append(&submit);
        let controls = Controls {
            folder: folder.clone(),
            filename: filename.clone(),
            format: format.clone(),
            depth: depth.clone(),
            quality: quality.clone(),
            alpha: alpha.clone(),
            matte: matte.clone(),
            matte_confirm: matte_confirm.clone(),
            policy: policy.clone(),
            replace,
        };
        let update_format = {
            let depth = depth.clone();
            let quality = quality.clone();
            let alpha = alpha.clone();
            let matte = matte.clone();
            let confirm = matte_confirm.clone();
            move |f: &gtk::DropDown| {
                let jpeg = f.selected() == 0;
                if jpeg {
                    depth.set_selected(0);
                }
                depth.set_sensitive(!jpeg);
                if let Some(row) = quality.parent() {
                    row.set_visible(jpeg);
                }
                alpha.set_visible(!jpeg);
                if let Some(label) = alpha.prev_sibling() {
                    label.set_visible(!jpeg);
                }
                matte.set_visible(jpeg);
                if let Some(label) = matte.prev_sibling() {
                    label.set_visible(jpeg);
                }
                confirm.set_visible(jpeg);
            }
        };
        update_format(&format);
        format.connect_selected_notify(update_format);
        let weak = Rc::downgrade(self);
        let visible = dialog.downgrade();
        let last_result = RefCell::new(String::new());
        cancel.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                if let Some(c) = ui.export_cancel.borrow().as_ref() {
                    c.cancel();
                } else if let Some(d) = visible.upgrade() {
                    d.close();
                }
            }
        });
        let weak = Rc::downgrade(self);
        let selected = controls.clone();
        let captured = capture.clone();
        let validation = reason.clone();
        submit.connect_clicked(move |_| {
            let Some(ui) = weak.upgrade() else { return };
            if ui.export_cancel.borrow().is_some() {
                return;
            }
            selected.quality.update();
            match (selected.selected(), captured.borrow().clone()) {
                (Ok((path, settings)), Some((_, snapshot))) => {
                    let task = if selected.policy.selected() == 2 {
                        Task::PrepareExport {
                            capture: snapshot,
                            path,
                            settings,
                        }
                    } else {
                        Task::Export {
                            capture: snapshot,
                            path,
                            settings,
                            policy: if selected.policy.selected() == 1 {
                                DestinationPolicy::UniqueName
                            } else {
                                DestinationPolicy::Fail
                            },
                        }
                    };
                    ui.queue_export(task);
                }
                (Err(error), _) => {
                    validation.set_text(&error);
                    if !PathBuf::from(selected.folder.text().as_str()).is_dir() {
                        selected.folder.grab_focus();
                    } else {
                        selected.filename.grab_focus();
                    }
                }
                (_, None) => validation.set_text("Open an editable document first."),
            }
        });
        let weak = Rc::downgrade(self);
        dialog.connect_close_request(move |_| {
            if let Some(ui) = weak.upgrade() {
                if let Some(c) = ui.export_cancel.borrow().as_ref() {
                    c.cancel();
                    ui.message("Cancelling export; waiting for the publication outcome.");
                    return glib::Propagation::Stop;
                }
            }
            glib::Propagation::Proceed
        });
        let capture_now = {
            let weak = Rc::downgrade(self);
            let captured = capture.clone();
            move || {
                if let Some(ui) = weak.upgrade() {
                    if let Some(t) = ui.tabs.borrow().active() {
                        if let Some(s) = &t.session {
                            let snap = s.document.snapshot();
                            attribution.set_text(&format!(
                                "{} · revision {}\n{} × {}",
                                t.title,
                                snap.revision.0,
                                snap.state.canvas().width,
                                snap.state.canvas().height
                            ));
                            identity.set_text(&format!(
                                "Document {:?} · revision {:?} · state {:?}\n{}",
                                snap.document, snap.revision, snap.state_id, s.provenance
                            ));
                            picture.set_paintable(
                                t.current
                                    .as_ref()
                                    .filter(|_| !s.has_draft() && t.pending_since.is_none()),
                            );
                            filename.set_text(
                                std::path::Path::new(&t.title)
                                    .file_stem()
                                    .and_then(|s| s.to_str())
                                    .unwrap_or(&t.title),
                            );
                            *captured.borrow_mut() = Some((t.id, snap));
                        }
                    }
                }
            }
        };
        capture_now();
        refresh.connect_clicked(move |_| capture_now());
        let weak = Rc::downgrade(self);
        let visible = dialog.downgrade();
        glib::timeout_add_local(Duration::from_millis(100), move || {
            let (Some(ui), Some(d)) = (weak.upgrade(), visible.upgrade()) else {
                return glib::ControlFlow::Break;
            };
            if !d.is_visible() {
                return glib::ControlFlow::Break;
            }
            let busy = ui.export_cancel.borrow().is_some();
            let validation = controls.selected();
            submit.set_sensitive(!busy && capture.borrow().is_some() && validation.is_ok());
            cancel.set_label(if busy { "Cancel job" } else { "Cancel" });
            refresh.set_sensitive(!busy);
            fields.set_sensitive(!busy);
            reason.set_text(if busy {
                "Exporting…"
            } else {
                validation.as_ref().err().map_or("Ready", String::as_str)
            });
            if let Ok((path, _)) = &validation {
                let collision = if path.exists() {
                    match controls.policy.selected() {
                        0 => " · destination exists; export will fail safely",
                        1 => " · unique name will be chosen",
                        _ => " · replacement requires confirmation",
                    }
                } else {
                    ""
                };
                summary.set_text(&format!(
                    "{}\nFull resolution · embedded sRGB{}",
                    path.display(),
                    collision
                ));
            }
            let older = capture.borrow().as_ref().is_some_and(|(id, snap)| {
                ui.tabs
                    .borrow()
                    .items
                    .iter()
                    .find(|t| t.id == *id)
                    .and_then(|t| t.session.as_ref())
                    .is_none_or(|s| s.document.revision() != snap.revision)
            });
            stale.set_text(if older {
                "Older snapshot · Refresh to capture current edits."
            } else {
                ""
            });
            stale.set_visible(older);
            let text = ui.export_result.borrow();
            result.set_text(&text);
            if !text.is_empty() && !busy && *last_result.borrow() != *text {
                details.set_expanded(true);
                last_result.replace(text.to_string());
            }
            glib::ControlFlow::Continue
        });
        dialog.present();
    }
}
