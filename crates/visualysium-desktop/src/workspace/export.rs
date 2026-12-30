use super::inspector::body;
use super::tools::{check, choice, number};
use super::workflows::entry;
use super::*;
use visualysium_formats::export::{
    DestinationPolicy, ExportFormat, ExportSettings, FileExportReceipt, RasterDepth,
};

pub(super) fn receipt_text(receipt: &FileExportReceipt) -> String {
    format!("Export complete: {}", receipt.destination.display())
}

#[derive(Clone)]
struct Controls {
    folder: gtk::Entry,
    filename: gtk::Entry,
    format: gtk::DropDown,
    depth: gtk::DropDown,
    quality: stepper::CenteredStepper,
    lossless: gtk::CheckButton,
    alpha: gtk::DropDown,
    matte: gtk::ColorDialogButton,
    matte_confirm: gtk::CheckButton,
    policy: gtk::DropDown,
    replace: gtk::CheckButton,
}
impl Controls {
    fn selected(&self) -> Result<(PathBuf, ExportSettings), String> {
        let idx = self.format.selected();
        if idx > 9 {
            return Err("Choose a supported export format.".into());
        }
        if self.policy.selected() == 2 && !self.replace.is_active() {
            return Err("Enable Ask before replacing to review the destination.".into());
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
        let matte_rgb = || -> Result<[f32; 3], String> {
            let rgba = self.matte.rgba();
            if rgba.alpha() != 1. {
                return Err("Background colour must be opaque.".into());
            }
            Ok(to_working(
                [rgba.red(), rgba.green(), rgba.blue()],
                RgbSpace::Srgb,
            ))
        };
        let alpha_selected = || -> Result<bool, String> {
            if self.alpha.selected() > 1 {
                return Err("Choose Preserve alpha or RGB for an opaque source.".into());
            }
            Ok(self.alpha.selected() == 0)
        };
        let format = match idx {
            0 => {
                if self.quality.has_css_class("error") {
                    return Err("Enter a JPEG quality from 1 to 100.".into());
                }
                if self.depth.selected() != 0 || !self.matte_confirm.is_active() {
                    return Err("Confirm the JPEG matte before exporting.".into());
                }
                ExportFormat::Jpeg {
                    space: RgbSpace::Srgb,
                    quality: self.quality.value_as_int() as u8,
                    matte: matte_rgb()?,
                }
            }
            1 => ExportFormat::Png {
                space: RgbSpace::Srgb,
                depth,
                alpha: alpha_selected()?,
            },
            2 => ExportFormat::Tiff {
                space: RgbSpace::Srgb,
                depth,
                alpha: alpha_selected()?,
            },
            3 => {
                let lossless = self.lossless.is_active();
                if !lossless && self.quality.has_css_class("error") {
                    return Err("Enter a WebP quality from 1 to 100.".into());
                }
                ExportFormat::WebP {
                    space: RgbSpace::Srgb,
                    quality: self.quality.value_as_int() as u8,
                    lossless,
                    alpha: alpha_selected()?,
                    matte: matte_rgb()?,
                }
            }
            4 => ExportFormat::Bmp {
                space: RgbSpace::Srgb,
                alpha: alpha_selected()?,
                matte: matte_rgb()?,
            },
            5 => ExportFormat::Gif {
                space: RgbSpace::Srgb,
                matte: matte_rgb()?,
            },
            6 => ExportFormat::Jxl {
                space: RgbSpace::Srgb,
                depth,
                alpha: alpha_selected()?,
                matte: matte_rgb()?,
            },
            7 => ExportFormat::ExrFloat,
            8 => ExportFormat::Heif {
                av1: false,
                depth: if self.depth.selected() == 0 { 8 } else { 10 },
            },
            9 => ExportFormat::Heif {
                av1: true,
                depth: if self.depth.selected() == 0 { 8 } else { 10 },
            },
            _ => unreachable!(),
        };
        let ext = [
            "jpg", "png", "tiff", "webp", "bmp", "gif", "jxl", "exr", "heif", "avif",
        ][idx as usize];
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
        *self.export_result.borrow_mut() = "Exporting…".into();
        // Export has workspace lifetime; tab cancellation/removal cannot drop its result.
        if let Err(error) = self.worker.borrow_mut().enqueue(Job {
            tab: u64::MAX - 3,
            ticket: 0,
            cancel,
            task,
        }) {
            self.export_cancel.borrow_mut().take();
            *self.export_result.borrow_mut() = format!("Export failed: {error}");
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
            *self.export_result.borrow_mut() = "Export cancelled. No file written.".into();
            self.quit_pending.set(false);
            return;
        }
        let name = prepared
            .path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy();
        let folder = prepared
            .path
            .parent()
            .unwrap_or_else(|| std::path::Path::new("."))
            .display();
        let parent = gtk::Window::list_toplevels()
            .into_iter()
            .find_map(|widget| {
                let window = widget.downcast::<adw::Window>().ok()?;
                (window.title().as_deref() == Some("Export photograph")
                    && window.transient_for().as_ref() == Some(self.window.upcast_ref()))
                .then_some(window)
            });
        let dialog = adw::MessageDialog::new(
            Some(
                parent
                    .as_ref()
                    .map_or(self.window.upcast_ref::<gtk::Window>(), |window| {
                        window.upcast_ref()
                    }),
            ),
            Some(&format!("Replace ‘{name}’?")),
            Some(&format!(
                "A file with this name is already in {folder}. Replacing it can’t be undone."
            )),
        );
        dialog.set_widget_name("export-replace-prompt");
        dialog.add_responses(&[("cancel", "Cancel"), ("replace", "Replace")]);
        dialog.set_close_response("cancel");
        dialog.set_default_response(Some("cancel"));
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
                        *ui.export_result.borrow_mut() = format!("Export failed: {error}");
                    }
                } else {
                    ui.export_cancel.borrow_mut().take();
                    *ui.export_result.borrow_mut() = "Export cancelled. No file written.".into();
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
        footer.set_halign(gtk::Align::Fill);
        let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        spacer.set_hexpand(true);
        footer.append(&spacer);
        let capture = Rc::new(RefCell::new(None::<(TabId, DocumentSnapshot)>));
        let reference = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        let picture = gtk::Picture::new();
        picture.set_widget_name("export-reference");
        picture.set_can_shrink(true);
        picture.set_size_request(120, 80);
        picture.set_hexpand(false);
        picture.set_halign(gtk::Align::Start);
        set_deferred_tooltip(&picture, "Editor preview");
        reference.append(&picture);
        let facts = gtk::Box::new(gtk::Orientation::Vertical, 4);
        facts.set_hexpand(true);
        facts.append(&body("Editor preview"));
        let attribution = body("No committed document captured");
        attribution.set_widget_name("export-capture");
        facts.append(&attribution);
        let refresh = gtk::Button::with_label("Refresh preview");
        refresh.set_halign(gtk::Align::Start);
        facts.append(&refresh);
        reference.append(&facts);
        content.append(&reference);
        let stale = body("");
        stale.set_widget_name("export-stale");
        content.append(&stale);
        let refresh_source = body("");
        refresh_source.set_visible(false);
        facts.append(&refresh_source);
        let reference = reference.downgrade();
        observe_layout(&dialog, move |window| {
            if let Some(reference) = reference.upgrade() {
                let orientation = if window.width() < 480 {
                    gtk::Orientation::Vertical
                } else {
                    gtk::Orientation::Horizontal
                };
                if reference.orientation() != orientation {
                    reference.set_orientation(orientation);
                }
            }
        });
        let fields = gtk::Box::new(gtk::Orientation::Vertical, 6);
        fields.set_widget_name("export-columns");
        content.append(&fields);
        fields.append(&super::inspector::heading("Destination"));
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
            &["Do not replace", "Use a unique name", "Replace…"],
        );
        policy.set_widget_name("export-policy");
        let replace = check(&fields, "Ask before replacing", false);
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
            &[
                "JPEG (.jpg)",
                "PNG (.png)",
                "TIFF (.tiff)",
                "WebP (.webp)",
                "BMP (.bmp)",
                "GIF (.gif)",
                "JPEG XL (.jxl)",
                "OpenEXR (.exr)",
                "HEIF (.heif)",
                "AVIF (.avif)",
            ],
        );
        format.set_widget_name("export-format");
        format.set_selected(1);
        let depth = choice(&depth_fields, "Depth", &["8-bit", "16-bit"]);
        depth.set_widget_name("export-depth");
        depth.set_selected(1);
        fields.append(&format_row);
        let quality = number(&fields, "Quality", 1., 100., 90., 1.);
        let lossless = check(&fields, "Lossless WebP", false);
        lossless.set_widget_name("export-lossless");
        let alpha = choice(
            &fields,
            "Alpha",
            &["Preserve alpha", "RGB · opaque source only"],
        );
        alpha.set_widget_name("export-alpha");
        fields.append(&body("Background colour"));
        let matte = gtk::ColorDialogButton::new(Some(
            gtk::ColorDialog::builder().with_alpha(false).build(),
        ));
        matte.update_property(&[gtk::accessible::Property::Label("Background colour")]);
        matte.set_rgba(&gdk::RGBA::WHITE);
        set_deferred_tooltip(&matte, "Opaque sRGB matte when flattening transparency");
        fields.append(&matte);
        let matte_note = body("Transparent areas use this colour.");
        fields.append(&matte_note);
        let matte_confirm = check(&fields, "Use this background", false);
        matte_confirm.set_widget_name("export-matte-confirm");
        let summary = body("Full resolution · embedded sRGB · 16-bit PNG");
        summary.set_widget_name("export-summary");
        fields.append(&summary);
        let reason = body("");
        reason.set_widget_name("export-validation");
        fields.append(&reason);
        let details = gtk::Expander::builder().label("Diagnostics").build();
        details.set_widget_name("export-details");
        let diagnostics = gtk::Box::new(gtk::Orientation::Vertical, 6);
        diagnostics.append(&body("Export doesn’t save the project."));
        diagnostics.append(&body("Full-resolution committed capture; StripAll descriptive metadata; sRGB SDR for integer formats, linear Rec.2020 float for OpenEXR, HDR-capable 8/10-bit for HEIF/AVIF."));
        let identity = body("");
        identity.set_widget_name("export-identity");
        diagnostics.append(&identity);
        let result = body("");
        result.set_widget_name("export-receipt");
        result.set_selectable(true);
        content.append(&result);
        let disclosure = gtk::Box::new(gtk::Orientation::Vertical, 6);
        disclosure.append(&details);
        diagnostics.set_visible(false);
        disclosure.append(&diagnostics);
        let disclosure_weak = disclosure.downgrade();
        details.connect_expanded_notify(move |details| {
            let Some(disclosure) = disclosure_weak.upgrade() else {
                return;
            };
            if details.is_expanded() {
                disclosure.remove(&diagnostics);
                details.set_child(Some(&diagnostics));
                diagnostics.set_visible(true);
            } else {
                diagnostics.set_visible(false);
                details.set_child(gtk::Widget::NONE);
                disclosure.append(&diagnostics);
            }
        });
        content.append(&disclosure);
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
            lossless: lossless.clone(),
            alpha: alpha.clone(),
            matte: matte.clone(),
            matte_confirm: matte_confirm.clone(),
            policy: policy.clone(),
            replace,
        };
        let sync_visibility = {
            let format = format.clone();
            let depth = depth.clone();
            let quality = quality.clone();
            let lossless = lossless.clone();
            let alpha = alpha.clone();
            let matte = matte.clone();
            let confirm = matte_confirm.clone();
            let matte_note = matte_note.clone();
            Rc::new(move || {
                let idx = format.selected();
                let jpeg = idx == 0;
                let webp = idx == 3;
                let has_depth = matches!(idx, 1 | 2 | 6 | 8 | 9);
                let has_quality = jpeg || (webp && !lossless.is_active());
                let has_alpha = matches!(idx, 1 | 2 | 3 | 4 | 6);
                let needs_matte =
                    jpeg || idx == 5 || (matches!(idx, 3 | 4 | 6) && alpha.selected() == 1);
                if !has_depth {
                    depth.set_selected(0);
                }
                depth.set_sensitive(has_depth);
                if let Some(row) = quality.root().parent() {
                    row.set_visible(has_quality);
                }
                lossless.set_visible(webp);
                alpha.set_visible(has_alpha);
                if let Some(label) = alpha.prev_sibling() {
                    label.set_visible(has_alpha);
                }
                matte.set_visible(needs_matte);
                if let Some(label) = matte.prev_sibling() {
                    label.set_visible(needs_matte);
                }
                confirm.set_visible(jpeg);
                matte_note.set_visible(needs_matte);
            })
        };
        sync_visibility();
        {
            let sync = sync_visibility.clone();
            format.connect_selected_notify(move |_| sync());
        }
        {
            let sync = sync_visibility.clone();
            alpha.connect_selected_notify(move |_| sync());
        }
        {
            let sync = sync_visibility.clone();
            lossless.connect_toggled(move |_| sync());
        }
        let weak = Rc::downgrade(self);
        let visible = dialog.downgrade();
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
        let has_edited = |entry: &gtk::Entry| {
            let edited = Rc::new(Cell::new(false));
            let changed = edited.clone();
            entry.connect_changed(move |_| changed.set(true));
            edited
        };
        let filename_edited = has_edited(&filename);
        let folder_edited = has_edited(&folder);
        let capture_now = {
            let weak = Rc::downgrade(self);
            let captured = capture.clone();
            move || {
                if let Some(ui) = weak.upgrade() {
                    if let Some(t) = ui.tabs.borrow().active() {
                        if let Some(s) = &t.session {
                            let snap = s.document.snapshot();
                            attribution.set_text(&format!(
                                "{}\n{} × {}",
                                t.title,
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
                            let default_name = std::path::Path::new(&t.title)
                                .file_stem()
                                .and_then(|s| s.to_str())
                                .unwrap_or(&t.title);
                            let default_folder = t
                                .source
                                .as_deref()
                                .and_then(std::path::Path::parent)
                                .filter(|folder| folder.is_dir())
                                .map(|folder| folder.to_string_lossy())
                                .unwrap_or_default();
                            if !filename_edited.get() {
                                filename.set_text(default_name);
                                filename_edited.set(false);
                            }
                            if !folder_edited.get() {
                                folder.set_text(&default_folder);
                                folder_edited.set(false);
                            }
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
            cancel.set_label(if busy { "Cancel export" } else { "Cancel" });
            let tabs = ui.tabs.borrow();
            let active = tabs.active();
            let refreshable = active.is_some_and(|tab| tab.session.is_some());
            refresh.set_sensitive(!busy && refreshable);
            let active_differs = active
                .zip(capture.borrow().as_ref())
                .is_some_and(|(tab, (captured, _))| tab.id != *captured);
            refresh_source.set_visible(active_differs || !refreshable);
            if !refreshable {
                refresh_source.set_text("Open an editable photograph to refresh the preview.");
            } else if active_differs {
                refresh_source
                    .set_text(&format!("Refresh will capture {}.", active.unwrap().title));
            }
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
                let spec = match controls.format.selected() {
                    0 => "JPEG · 8-bit · embedded sRGB",
                    1 => {
                        if controls.depth.selected() == 0 {
                            "PNG · 8-bit · embedded sRGB"
                        } else {
                            "PNG · 16-bit · embedded sRGB"
                        }
                    }
                    2 => {
                        if controls.depth.selected() == 0 {
                            "TIFF · 8-bit · embedded sRGB"
                        } else {
                            "TIFF · 16-bit · embedded sRGB"
                        }
                    }
                    3 => {
                        if controls.lossless.is_active() {
                            "WebP · Lossless · 8-bit sRGB"
                        } else {
                            "WebP · 8-bit sRGB"
                        }
                    }
                    4 => "BMP · 8-bit sRGB",
                    5 => "GIF · 8-bit 256-colour palette",
                    6 => {
                        if controls.depth.selected() == 0 {
                            "JPEG XL · Lossless · 8-bit sRGB"
                        } else {
                            "JPEG XL · Lossless · 16-bit sRGB"
                        }
                    }
                    7 => "OpenEXR · 32-bit float · linear Rec.2020",
                    8 => {
                        if controls.depth.selected() == 0 {
                            "HEIF · 8-bit HEVC"
                        } else {
                            "HEIF · 10-bit HEVC"
                        }
                    }
                    _ => {
                        if controls.depth.selected() == 0 {
                            "AVIF · 8-bit AV1"
                        } else {
                            "AVIF · 10-bit AV1"
                        }
                    }
                };
                summary.set_text(&format!(
                    "{}\n{spec} · Full resolution{collision}",
                    path.display()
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
                "Changes since this export was prepared."
            } else {
                ""
            });
            stale.set_visible(older);
            let text = ui.export_result.borrow();
            if result.text() != text.as_str() {
                result.set_text(&text);
            }
            glib::ControlFlow::Continue
        });
        dialog.present();
    }
}
