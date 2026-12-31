use super::*;
use std::path::Path;

const UNAVAILABLE: &str = "Full image unavailable. Use Export…";

impl ContextTarget {
    pub(super) fn files(&self) -> &[PathBuf] {
        if self.selection.is_empty() {
            self.path.as_slice()
        } else {
            &self.selection
        }
    }
}

fn valid_name(name: &str) -> bool {
    !matches!(name.trim(), "" | "." | "..") && !name.contains(['/', '\\', '\0'])
}

#[derive(Default)]
pub(super) struct Preflight {
    stamps: Vec<FileStamp>,
    pub(super) rename: bool,
    pub(super) trash: bool,
}

fn inspect_files(paths: &[PathBuf]) -> Option<Preflight> {
    let mut check = Preflight {
        stamps: Vec::with_capacity(paths.len()),
        rename: paths.len() == 1,
        trash: !paths.is_empty(),
    };
    for path in paths {
        let file = gio::File::for_path(path);
        file.path()?;
        let info = file
            .query_info(
                "standard::type,access::can-trash,access::can-rename,unix::mode",
                gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS,
                None::<&gio::Cancellable>,
            )
            .ok()?;
        let mut meta = std::fs::symlink_metadata(path).ok()?;
        if meta.is_symlink() {
            check.rename = false;
            check.trash = false;
            meta = std::fs::metadata(path).ok()?;
        } else if info.file_type() != gio::FileType::Regular {
            return None;
        }
        if !meta.is_file() {
            return None;
        }
        check.stamps.push(meta.into());
        let writable =
            !info.has_attribute("unix::mode") || info.attribute_uint32("unix::mode") & 0o222 != 0;
        check.trash &= writable && info.boolean("access::can-trash");
        check.rename &= writable && info.boolean("access::can-rename");
    }
    Some(check)
}

fn matches_listing(check: &Preflight, listing: &[Option<FileStamp>]) -> bool {
    check.stamps.len() == listing.len()
        && check
            .stamps
            .iter()
            .zip(listing)
            .all(|(actual, expected)| Some(*actual) == *expected)
}

fn rename_file(source: &Path, destination: &Path, stamp: FileStamp) -> Result<(), String> {
    let file = gio::File::for_path(source);
    let local = file.path().ok_or("Rename requires a local file.")?;
    if !inspect_files(std::slice::from_ref(&local))
        .is_some_and(|check| check.rename && check.stamps == [stamp])
    {
        return Err("Cannot rename. The file changed on disk or cannot be renamed.".into());
    }
    visualysium_formats::rename_noreplace(&local, destination).map_err(|error| match error.kind() {
        std::io::ErrorKind::AlreadyExists => {
            "Cannot rename. The destination already exists.".into()
        }
        std::io::ErrorKind::Unsupported => "This filesystem does not support safe rename.".into(),
        _ => format!("Could not rename file: {error}"),
    })
}

fn trash_file(path: &Path, stamp: FileStamp) -> Result<(), String> {
    let file = gio::File::for_path(path);
    let local = file.path().ok_or("Trash requires a local file.")?;
    if !inspect_files(std::slice::from_ref(&local))
        .is_some_and(|check| check.trash && check.stamps == [stamp])
    {
        return Err("The file changed on disk or cannot be moved to Trash.".into());
    }
    file.trash(None::<&gio::Cancellable>)
        .map_err(|e| e.to_string())
}

pub(super) fn same_path(left: &Path, right: &Path) -> bool {
    if left == right {
        return true;
    }
    #[cfg(unix)]
    if let (Some(a), Some(b)) = (FileStamp::read(left), FileStamp::read(right)) {
        return a.same_file(b);
    }
    // A reserved rename or Save As destination may not exist yet.
    let resolve = |path: &Path| {
        path.canonicalize()
            .ok()
            .or_else(|| Some(path.parent()?.canonicalize().ok()?.join(path.file_name()?)))
    };
    resolve(left)
        .zip(resolve(right))
        .is_some_and(|(a, b)| a == b)
}

fn protected_source(
    tabs: &Tabs,
    comparison: &[PathBuf],
    path: &Path,
    rename: bool,
    editing: impl Fn() -> bool,
) -> bool {
    if comparison.iter().any(|p| same_path(p, path)) {
        return true;
    }
    tabs.items.iter().any(|tab| {
        let saved = tab.session.as_ref().and_then(|s| s.path());
        if [
            saved,
            tab.saving_path.as_deref(),
            tab.previous_project_path.as_deref(),
        ]
        .into_iter()
        .flatten()
        .any(|p| same_path(p, path))
        {
            return true;
        }
        let Some(source) = tab.source.as_deref() else {
            return false;
        };
        if source != path {
            // Only the exact, clean Viewer source can follow the active Trash flow.
            return same_path(source, path)
                || tab
                    .opened_file
                    .zip(FileStamp::read(path))
                    .is_some_and(|(opened, current)| opened.same_file(current));
        }
        tab.opened_file.is_none()
            || path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("vlys"))
            || rename
            || tab.saving
            || tab.opening
            || tab
                .viewing
                .as_ref()
                .is_some_and(|view| view.preparing.is_some())
            || tab.dirty()
            || tabs.active != Some(tab.id)
            || editing()
    })
}

struct TrashBatch<'a> {
    moved: &'a [PathBuf],
    survivors: &'a [PathBuf],
    error: Option<String>,
}

impl TrashBatch<'_> {
    fn selection(&self, neighbor: Option<PathBuf>) -> Vec<PathBuf> {
        if self.survivors.is_empty() {
            neighbor.into_iter().collect()
        } else {
            self.survivors.to_vec()
        }
    }
}

async fn trash_batch<'a>(
    paths: &'a [PathBuf],
    stamps: &[FileStamp],
    allowed: impl Fn(&Path, FileStamp) -> bool,
) -> TrashBatch<'a> {
    for (index, path) in paths.iter().enumerate() {
        let result = if let Some(stamp) = stamps
            .get(index)
            .copied()
            .filter(|&stamp| allowed(path, stamp))
        {
            let source = path.clone();
            gio::spawn_blocking(move || trash_file(&source, stamp))
                .await
                .unwrap_or_else(|_| Err("Trash worker failed.".into()))
        } else {
            Err("This file is now protected.".to_owned())
        };
        if let Err(error) = result {
            let (moved, survivors) = paths.split_at(index);
            return TrashBatch {
                moved,
                survivors,
                error: Some(error),
            };
        }
    }
    TrashBatch {
        moved: paths,
        survivors: &[],
        error: None,
    }
}

impl Workspace {
    pub(in crate::workspace) fn active_image(
        &self,
    ) -> Result<(TargetKind, PathBuf, Option<FileStamp>), &'static str> {
        if self.context_menu.copying.get() {
            return Err("Wait for the image copy to finish.");
        }
        match self.current_route() {
            Route::Browse => {
                let entry = self
                    .browser
                    .preview_entry()
                    .ok_or("Select one photograph to copy.")?;
                let stamp = entry
                    .stamp
                    .ok_or("Wait for file details or select a regular photo file.")?;
                Ok((TargetKind::Photo, entry.path.clone(), Some(stamp)))
            }
            Route::Comparison => {
                let side = self.comparison.active.get();
                let (path, _, stamp) = self
                    .pane_image(side)
                    .ok_or("Select a loaded comparison pane.")?;
                Ok((TargetKind::Pane(side), path, stamp))
            }
            Route::Viewer | Route::Edit => {
                let tabs = self.tabs.borrow();
                let tab = tabs
                    .active()
                    .filter(|t| {
                        self.is_single_view()
                            && (t.session.is_some()
                                || t.source.is_some() && t.dimensions().is_some())
                    })
                    .ok_or("Open a photograph or canvas to copy.")?;
                Ok((
                    TargetKind::Canvas,
                    tab.source.clone().unwrap_or_default(),
                    tab.opened_file,
                ))
            }
        }
    }

    pub(in crate::workspace) fn copy_active_image(&self) {
        if let Ok((kind, path, stamp)) = self.active_image() {
            self.copy_image(kind, path, stamp);
        }
    }

    pub(super) fn copy_image(&self, kind: TargetKind, path: PathBuf, stamp: Option<FileStamp>) {
        let (snapshot, stamp, revision) = match kind {
            TargetKind::Pane(side) => {
                let Some((current, snapshot, stamp)) = self.pane_image(side) else {
                    return;
                };
                if path != current {
                    return;
                }
                (snapshot, stamp, None)
            }
            TargetKind::Canvas | TargetKind::Photo | TargetKind::Film => {
                let tabs = self.tabs.borrow();
                let tab = tabs.active().filter(|tab| {
                    kind == TargetKind::Canvas
                        || (tab.source.as_ref() == Some(&path)
                            && stamp.is_none_or(|listed| tab.opened_file == Some(listed)))
                });
                let snapshot = tab
                    .and_then(|t| t.session.as_ref())
                    .map(|s| s.document.snapshot());
                let revision =
                    tab.map(|t| (t.id, snapshot.as_ref().map(|s| s.revision), t.opened_file));
                (
                    snapshot,
                    tab.and_then(|t| t.opened_file).or(stamp),
                    revision,
                )
            }
            _ => return,
        };
        if self.context_menu.copying.replace(true) {
            return;
        }
        self.update_actions();
        let serial = self.context_menu.next_clipboard_write();
        let weak = self.weak_self.clone();
        glib::spawn_future_local(async move {
            let result = gio::spawn_blocking(move || {
                let stamp = if snapshot.is_some() {
                    None
                } else {
                    Some(stamp.or_else(|| FileStamp::read(&path))?)
                };
                let frame = clipboard_frame(&path, snapshot, stamp)?;
                (stamp.is_none() || FileStamp::read(&path) == stamp).then_some(frame)
            })
            .await;
            let Some(ui) = weak.upgrade().filter(|ui| !ui.closed.get()) else {
                return;
            };
            ui.context_menu.copying.set(false);
            ui.update_actions();
            if !ui.context_menu.current_clipboard_write(serial)
                || revision.is_some_and(|expected| {
                    ui.tabs.borrow().active().map(|t| {
                        (
                            t.id,
                            t.session.as_ref().map(|s| s.document.revision()),
                            t.opened_file,
                        )
                    }) != Some(expected)
                })
            {
                return;
            }
            if let Ok(Some(frame)) = result {
                ui.window.clipboard().set_texture(&frame.texture());
                ui.flash_copy("Image copied");
            } else {
                ui.message(UNAVAILABLE);
            }
        });
    }

    pub(in crate::workspace) fn move_reserved(&self, path: &Path) -> bool {
        if self.context_menu.reserved.borrow().is_empty() {
            return false;
        }
        let (_, stamps) = self.browser.listing_identity(&[path.to_owned()]);
        self.context_menu.reserved(path, stamps[0])
    }

    pub(in crate::workspace) fn active_move_reserved(&self) -> bool {
        if self.context_menu.reserved.borrow().is_empty() {
            return false;
        }
        self.tabs.borrow().active().is_some_and(|t| {
            t.source
                .as_deref()
                .is_some_and(|path| self.context_menu.reserved(path, t.opened_file))
        })
    }

    fn protected_source(&self, path: &Path, rename: bool) -> bool {
        protected_source(
            &self.tabs.borrow(),
            &self.comparison_member_paths(),
            path,
            rename,
            || self.replacement_has_draft() || self.local_drag.get().is_some(),
        )
    }

    fn opening_stamp_matches(&self, path: &Path, stamp: FileStamp) -> bool {
        self.tabs.borrow().active().is_none_or(|tab| {
            !tab.source
                .as_deref()
                .is_some_and(|source| same_path(source, path))
                || tab.opened_file == Some(stamp)
        })
    }

    pub(super) fn file_allowed(&self, target: &ContextTarget, rename: bool) -> bool {
        !self.replacement_in_progress()
            && !self.close_prompt.get()
            && self.context_menu.reserved.borrow().is_empty()
            && !target.files().is_empty()
            && !target
                .files()
                .iter()
                .any(|path| self.protected_source(path, rename))
    }

    pub(super) fn check_file_permissions(&self, target: &ContextTarget, serial: u64) {
        if matches!(target.kind, TargetKind::Folder | TargetKind::Background) {
            let Some(path) = target.path.clone() else {
                return;
            };
            let weak = self.weak_self.clone();
            glib::spawn_future_local(async move {
                let ready = gio::spawn_blocking(move || path.is_dir())
                    .await
                    .unwrap_or(false);
                if let Some(ui) = weak.upgrade().filter(|ui| ui.context_menu.current(serial)) {
                    ui.context_menu.directory_ready.set(ready);
                    ui.sync_target_actions();
                }
            });
            return;
        }
        if !matches!(
            (target.route, target.kind),
            (Route::Viewer, TargetKind::Canvas)
                | (
                    Route::Browse,
                    TargetKind::Photo | TargetKind::File | TargetKind::Multi { folders: false, .. }
                )
        ) || !self.file_allowed(target, false)
        {
            return;
        }
        let paths = target.files().to_vec();
        if paths
            .iter()
            .any(|p| gio::File::for_path(p).path().is_none())
        {
            self.message("Rename and Trash require local files.");
            return;
        }
        let listing = target.listing.clone();
        if listing
            .as_ref()
            .is_some_and(|(_, stamps)| stamps.iter().any(Option::is_none))
        {
            self.message("Wait for file details to finish loading.");
            return;
        }
        let weak = self.weak_self.clone();
        glib::spawn_future_local(async move {
            let Ok((paths, check)) = gio::spawn_blocking(move || {
                let check = inspect_files(&paths);
                (paths, check)
            })
            .await
            else {
                return;
            };
            let Some(ui) = weak.upgrade() else { return };
            if !ui.context_menu.current(serial) {
                return;
            }
            if listing
                .as_ref()
                .is_some_and(|identity| &ui.browser.listing_identity(&paths) != identity)
            {
                ui.context_menu.clear();
                ui.message("The folder listing changed. Select the files again.");
                return;
            }
            let Some(check) = check.filter(|check| {
                listing
                    .as_ref()
                    .is_none_or(|(_, stamps)| matches_listing(check, stamps))
                    && paths
                        .iter()
                        .zip(&check.stamps)
                        .all(|(path, stamp)| ui.opening_stamp_matches(path, *stamp))
            }) else {
                ui.context_menu.clear();
                if listing.is_some() {
                    ui.files_changed(&paths, paths.clone());
                }
                ui.message("The file changed on disk or is no longer a regular file. Check the refreshed folder.");
                return;
            };
            ui.context_menu.permissions.replace(check);
            ui.sync_target_actions();
        });
    }

    pub(super) fn rename_prompt(self: &Rc<Self>, target: ContextTarget) {
        if !self.file_allowed(&target, true) {
            return;
        }
        let path = target.files()[0].clone();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            self.message("This file name cannot be edited as UTF-8.");
            return;
        };
        let Some(stamp) = self
            .context_menu
            .permissions
            .borrow()
            .stamps
            .first()
            .copied()
        else {
            return;
        };
        let dialog = adw::MessageDialog::new(Some(&self.window), Some("Rename File"), None);
        dialog.set_widget_name("rename-prompt");
        dialog.set_modal(true);
        dialog.add_responses(&[("cancel", "Cancel"), ("rename", "Rename")]);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        dialog.set_response_enabled("rename", false);
        let entry = gtk::Entry::new();
        entry.set_text(name);
        entry.update_property(&[gtk::accessible::Property::Label("File name")]);
        let prompt = dialog.downgrade();
        let original = name.to_owned();
        entry.connect_changed(move |entry| {
            if let Some(dialog) = prompt.upgrade() {
                let name = entry.text();
                dialog
                    .set_response_enabled("rename", valid_name(&name) && name.as_str() != original);
            }
        });
        dialog.set_extra_child(Some(&entry));
        let end = path
            .file_stem()
            .and_then(|s| s.to_str())
            .map_or(-1, |s| s.chars().count() as i32);
        let weak = Rc::downgrade(self);
        let input = entry.clone();
        dialog.connect_response(None, move |_, response| {
            let Some(ui) = weak.upgrade() else { return };
            let name = input.text().to_string();
            if response != "rename"
                || !valid_name(&name)
                || !ui.file_allowed(&target, true)
                || !ui.context_valid(&target)
            {
                return;
            }
            let path = path.clone();
            let destination = path.with_file_name(name);
            if ui.protected_source(&destination, true) {
                ui.message("Cannot rename. The destination is in use.");
                return;
            }
            ui.context_menu
                .reserved
                .replace(vec![(path.clone(), stamp), (destination.clone(), stamp)]);
            ui.update_actions();
            glib::spawn_future_local(async move {
                let source = path.clone();
                let dest = destination.clone();
                let (result, changed) = gio::spawn_blocking(move || {
                    let result = rename_file(&source, &dest, stamp);
                    let changed = result.is_err() && FileStamp::read(&source) != Some(stamp);
                    (result, changed)
                })
                .await
                .unwrap_or_else(|_| (Err("Rename worker failed.".into()), true));
                ui.context_menu.reserved.take();
                if ui.closed.get() {
                    return;
                }
                match result {
                    Ok(()) => ui.files_changed(&[path], vec![destination]),
                    Err(error) => {
                        if changed {
                            ui.files_changed(&[path], Vec::new());
                        }
                        ui.message(&error);
                    }
                }
                ui.update_actions();
            });
        });
        dialog.present();
        entry.grab_focus();
        entry.select_region(0, end);
    }

    pub(super) fn trash_prompt(self: &Rc<Self>, target: ContextTarget) {
        let stamps = self.context_menu.permissions.borrow().stamps.clone();
        self.confirm_trash(target, stamps);
    }

    fn confirm_trash(self: &Rc<Self>, target: ContextTarget, stamps: Vec<FileStamp>) {
        let paths = target.files();
        if stamps.len() != paths.len() || !self.file_allowed(&target, false) {
            return;
        }
        let names = paths
            .iter()
            .map(|p| {
                let name = p.file_name().unwrap_or_default();
                match name.to_str() {
                    Some(name) if !name.chars().any(char::is_control) => name.to_owned(),
                    _ => format!("{name:?}"),
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        let dialog = adw::MessageDialog::new(
            Some(&self.window),
            Some(&format!(
                "Move {} {} to Trash?",
                paths.len(),
                if paths.len() == 1 { "file" } else { "files" }
            )),
            Some(&names),
        );
        dialog.set_widget_name("trash-prompt");
        dialog.set_modal(true);
        dialog.add_responses(&[("cancel", "Cancel"), ("trash", "Move to Trash")]);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        dialog.set_response_appearance("trash", adw::ResponseAppearance::Destructive);
        let weak = Rc::downgrade(self);
        dialog.connect_response(None, move |_, response| {
            let Some(ui) = weak.upgrade() else { return };
            if response != "trash"
                || !ui.context_menu.reserved.borrow().is_empty()
                || ui.close_prompt.get()
                || ui.replacement_in_progress()
            {
                return;
            }
            let paths = target.files();
            let active = ui.tabs.borrow().active().and_then(|tab| {
                let path = tab.source.as_ref().filter(|p| paths.contains(p))?;
                Some((tab.id, path.clone()))
            });
            ui.context_menu
                .reserved
                .replace(paths.iter().cloned().zip(stamps.iter().copied()).collect());
            ui.update_actions();
            let target = target.clone();
            let stamps = stamps.clone();
            glib::spawn_future_local(async move {
                ui.trash_files(target, stamps, active).await;
                if !ui.closed.get() {
                    ui.update_actions();
                }
            });
        });
        dialog.present();
    }

    async fn trash_files(
        self: &Rc<Self>,
        target: ContextTarget,
        stamps: Vec<FileStamp>,
        active: Option<(TabId, PathBuf)>,
    ) {
        let paths = target.files();
        let batch = trash_batch(paths, &stamps, |path, stamp| {
            !self.closed.get()
                && !self.replacement_in_progress()
                && !self.protected_source(path, false)
                && self.opening_stamp_matches(path, stamp)
        })
        .await;
        self.context_menu.reserved.take();
        if self.closed.get() {
            return;
        }
        let moved = batch.moved;
        let survivors = batch.survivors;
        let active = active.filter(|(_, path)| moved.contains(path));
        let neighbor =
            self.trash_neighbor(active.as_ref().map_or(&paths[0], |(_, path)| path), moved);
        // Drop the failed thumbnail too, as its identity may have changed.
        let affected = &paths[..(moved.len() + 1).min(paths.len())];
        self.files_changed(affected, batch.selection(neighbor.clone()));
        if let Some((id, _)) = active {
            let viewing = self.is_single_view() && self.tabs.borrow().active == Some(id);
            self.remove_tab(id);
            if viewing {
                if let Some(next) = neighbor {
                    self.open_path(next);
                } else {
                    self.set_mode("browser");
                }
            }
        }
        if let Some((failed, unattempted)) = survivors.split_first() {
            let summary = format!(
                "Moved {} to Trash, 1 failed, {} unattempted.\n{}: {}",
                moved.len(),
                unattempted.len(),
                failed.display(),
                batch.error.unwrap_or_default()
            );
            let mut retry = target.clone();
            retry.path = Some(failed.clone());
            retry.selection = survivors.to_vec();
            self.trash_failure(retry, &summary);
        } else {
            self.message(&format!("Moved {} to Trash, 0 failed.", moved.len()));
        }
    }

    fn trash_failure(self: &Rc<Self>, mut target: ContextTarget, summary: &str) {
        let dialog = adw::MessageDialog::new(
            Some(&self.window),
            Some("Could not finish moving files to Trash"),
            Some(summary),
        );
        dialog.set_widget_name("trash-failure");
        dialog.add_responses(&[("close", "Close"), ("retry", "Retry")]);
        dialog.set_close_response("close");
        dialog.set_default_response(Some("close"));
        target.listing = None;
        let weak = Rc::downgrade(self);
        dialog.connect_response(Some("retry"), move |_, _| {
            let Some(ui) = weak.upgrade() else { return };
            let paths = target.files();
            let stamps = if target.route == Route::Browse {
                ui.browser
                    .listing_identity(paths)
                    .1
                    .into_iter()
                    .collect::<Option<Vec<_>>>()
            } else {
                ui.tabs
                    .borrow()
                    .active()
                    .filter(|t| t.source.as_ref() == target.path.as_ref())
                    .and_then(|t| t.opened_file)
                    .map(|stamp| vec![stamp])
            };
            if let Some(stamps) = stamps.filter(|_| ui.file_allowed(&target, false)) {
                ui.confirm_trash(target.clone(), stamps);
            } else {
                ui.message("Check the refreshed folder before retrying Trash.");
            }
        });
        dialog.present();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temporary_file() -> PathBuf {
        gio::File::new_tmp(Some("visualysium-menu-XXXXXX"))
            .unwrap()
            .0
            .path()
            .unwrap()
    }

    #[test]
    fn rename_validation_rejects_invalid_names_collisions_and_stale_sources() {
        for name in ["", " ", ".", "..", "a/b", "a\\b", "x\0y"] {
            assert!(!valid_name(name));
        }
        assert!(valid_name("夏 2026.jpg"));
        let source = temporary_file();
        let occupied = temporary_file();
        let stamp = FileStamp::read(&source).unwrap();
        let destination = source.with_extension("png");
        assert!(rename_file(&source, &occupied, stamp).is_err());
        std::fs::write(&source, b"changed").unwrap();
        assert!(rename_file(&source, &destination, stamp).is_err());
        assert!(!destination.exists());
        std::fs::remove_file(source).unwrap();
        std::fs::remove_file(occupied).unwrap();
    }

    #[test]
    fn unopened_listing_rejects_same_size_replacement_for_both_operations() {
        let dir = temporary_file();
        std::fs::remove_file(&dir).unwrap();
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("photo.png");
        let destination = dir.join("new.png");
        std::fs::write(&path, b"listed").unwrap();
        let entry = crate::browser::list(&dir, &CancelToken::default())
            .unwrap()
            .pop()
            .unwrap();
        let stamp = entry.stamp.unwrap();
        let inspect = || inspect_files(std::slice::from_ref(&path)).unwrap();
        assert!(matches_listing(&inspect(), &[entry.stamp]));
        std::fs::write(&destination, b"newest").unwrap();
        std::fs::rename(&destination, &path).unwrap();
        assert!(!matches_listing(&inspect(), &[entry.stamp]));
        assert!(rename_file(&path, &destination, stamp).is_err());
        assert!(trash_file(&path, stamp).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"newest");
        assert!(!destination.exists());
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn local_rename_returns_new_file_and_does_not_replace_an_existing_file() {
        let source = temporary_file();
        let occupied = temporary_file();
        std::fs::write(&occupied, b"keep").unwrap();
        let renamed = source.with_extension("png");
        let stamp = FileStamp::read(&source).unwrap();
        assert!(rename_file(&source, &occupied, stamp)
            .unwrap_err()
            .contains("destination already exists"));
        rename_file(&source, &renamed, stamp).unwrap();
        assert_eq!(std::fs::read(&occupied).unwrap(), b"keep");
        assert!(!source.exists());
        std::fs::remove_file(renamed).unwrap();
        std::fs::remove_file(occupied).unwrap();
    }

    #[test]
    #[ignore = "requires isolated XDG_DATA_HOME on the temporary filesystem"]
    fn gio_trash_smoke_preserves_contents_in_native_trash() {
        let root = PathBuf::from(std::env::var_os("XDG_DATA_HOME").unwrap());
        assert!(root.starts_with(std::env::temp_dir()));
        let path = temporary_file();
        std::fs::write(&path, b"recoverable").unwrap();
        assert!(inspect_files(std::slice::from_ref(&path)).unwrap().trash);
        trash_file(&path, FileStamp::read(&path).unwrap()).unwrap();
        assert!(!path.exists());
        assert_eq!(
            std::fs::read(root.join("Trash/files").join(path.file_name().unwrap())).unwrap(),
            b"recoverable"
        );
    }

    #[test]
    fn clean_native_project_and_hidden_comparison_are_always_protected() {
        let photo = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../visualysium-formats/tests/data/common-raster/rgba16.png");
        let path = temporary_file();
        let project = path.with_extension("vlys");
        let cancel = CancelToken::default();
        let Opened::Editable(session) = open(&photo, &cancel).unwrap() else {
            panic!()
        };
        visualysium_formats::save_native(
            &session.document.capture_project().unwrap(),
            &project,
            &Default::default(),
            &cancel,
        )
        .unwrap();
        let Opened::Editable(session) = open(&project, &cancel).unwrap() else {
            panic!()
        };
        let mut tabs = Tabs::default();
        for rename in [true, false] {
            assert!(protected_source(
                &tabs,
                std::slice::from_ref(&photo),
                &photo,
                rename,
                || false
            ));
        }
        tabs.add("clean".into(), Some(project.clone()));
        let tab = tabs.active_mut().unwrap();
        tab.session = Some(session);
        tab.opening = false;
        assert!(!tab.dirty());
        for rename in [true, false] {
            assert!(protected_source(&tabs, &[], &project, rename, || false));
        }
        std::fs::remove_file(project).unwrap();
        std::fs::remove_file(path).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn parent_aliases_protect_sources_and_saves_and_leaf_links_are_read_only() {
        use std::os::unix::fs::symlink;
        let path = temporary_file();
        let parent = path.with_extension("alias");
        symlink(path.parent().unwrap(), &parent).unwrap();
        let alias = parent.join(path.file_name().unwrap());
        let link = path.with_extension("png");
        symlink(&path, &link).unwrap();
        let check = inspect_files(std::slice::from_ref(&link)).unwrap();
        assert_eq!(check.stamps, [FileStamp::read(&path).unwrap()]);
        assert!(!check.trash && !check.rename);
        let mut tabs = Tabs::default();
        tabs.add("photo".into(), Some(alias.clone()));
        let tab = tabs.active_mut().unwrap();
        tab.opening = false;
        tab.opened_file = FileStamp::read(&alias);
        for rename in [true, false] {
            assert!(protected_source(&tabs, &[], &path, rename, || false));
        }
        let menu = ContextMenu::default();
        menu.reserved
            .replace(vec![(path.clone(), FileStamp::read(&path).unwrap())]);
        assert!(menu.reserved(&alias, None));
        tabs.active_mut().unwrap().source = None;
        assert!(protected_source(
            &tabs,
            std::slice::from_ref(&alias),
            &path,
            false,
            || false
        ));
        let project = path.with_extension("vlys");
        std::fs::rename(&path, &project).unwrap();
        let tab = tabs.active_mut().unwrap();
        tab.saving = true;
        tab.saving_path = Some(alias.with_extension("vlys"));
        tab.session = Some(Box::new(editor::blank(4, 4).unwrap()));
        assert!(tab.session.as_ref().unwrap().path().is_none());
        for rename in [true, false] {
            assert!(protected_source(&tabs, &[], &project, rename, || false));
        }
        std::fs::remove_file(project.clone()).unwrap();
        assert!(protected_source(&tabs, &[], &project, true, || false));
        std::fs::remove_file(link).unwrap();
        std::fs::remove_file(parent).unwrap();
    }

    #[test]
    fn active_source_requires_a_known_opening_stamp() {
        let path = temporary_file();
        let mut tabs = Tabs::default();
        tabs.add("photo".into(), Some(path.clone()));
        tabs.active_mut().unwrap().opening = false;
        for rename in [true, false] {
            assert!(protected_source(&tabs, &[], &path, rename, || false));
        }
        tabs.active_mut().unwrap().opened_file = FileStamp::read(&path);
        assert!(!protected_source(&tabs, &[], &path, false, || false));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn reservation_includes_aliases_until_completion() {
        let path = temporary_file();
        let stamp = FileStamp::read(&path).unwrap();
        let menu = ContextMenu::default();
        menu.reserved.replace(vec![(path.clone(), stamp)]);
        assert!(menu.reserved(&path, None));
        #[cfg(unix)]
        assert!(menu.reserved(Path::new("alias"), Some(stamp)));
        menu.reserved.take();
        assert!(!menu.reserved(&path, Some(stamp)));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    #[ignore = "requires isolated XDG_DATA_HOME on the temporary filesystem"]
    fn bulk_trash_stops_after_second_path_changes_and_selects_survivors() {
        let root = PathBuf::from(std::env::var_os("XDG_DATA_HOME").unwrap());
        assert!(root.starts_with(std::env::temp_dir()));
        let paths = [temporary_file(), temporary_file(), temporary_file()];
        let stamps = inspect_files(&paths).unwrap().stamps;
        let batch = glib::MainContext::new().block_on(trash_batch(&paths, &stamps, |path, _| {
            assert_ne!(path, paths[2], "third path was attempted");
            if path == paths[1] {
                assert!(!paths[0].exists());
                std::fs::write(path, b"changed").unwrap();
            }
            true
        }));
        assert_eq!(batch.moved, &paths[..1]);
        assert!(batch.error.as_ref().unwrap().contains("changed"));
        assert_eq!(batch.selection(Some(paths[2].clone())), paths[1..]);
        assert!(root
            .join("Trash/files")
            .join(paths[0].file_name().unwrap())
            .exists());
        assert_eq!(std::fs::read(&paths[1]).unwrap(), b"changed");
        assert!(std::fs::read(&paths[2]).unwrap().is_empty());
        for path in batch.survivors {
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    #[ignore = "requires an isolated GTK display and XDG directories"]
    fn native_selection_and_move_transition_guards() {
        fn wait_for(ready: impl Fn() -> bool) {
            let start = Instant::now();
            while !ready() {
                assert!(start.elapsed() < Duration::from_secs(15));
                glib::MainContext::default().iteration(false);
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        fn dialog(name: &str) -> Option<adw::MessageDialog> {
            gtk::Window::list_toplevels()
                .into_iter()
                .filter_map(|w| w.downcast::<adw::MessageDialog>().ok())
                .find(|w| w.widget_name() == name && w.is_visible())
        }
        fn respond(name: &str, id: &str) {
            let dlg = dialog(name).unwrap();
            dlg.response(id);
            dlg.close();
            wait_for(|| !dlg.is_visible());
        }
        adw::init().unwrap();
        let app = crate::app::application();
        app.register(None::<&gio::Cancellable>).unwrap();
        let ui = build_workspace(&app, None);
        ui.window.present();
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../visualysium-formats/tests/data/common-raster/rgba16.png");
        let tmp = temporary_file();
        let other = tmp.with_extension("png");
        std::fs::remove_file(tmp).unwrap();
        std::fs::copy(&fixture, &other).unwrap();
        ui.request_replacement(Replacement::Target(fixture.clone(), Some("photography")));
        wait_for(|| !ui.replacement_in_progress() && ui.is_single_view() && !ui.viewer.get());
        let tab = ui.tabs.borrow().active;
        let switch =
            || ui.request_replacement(Replacement::Target(other.clone(), Some("photography")));
        ui.request_selection(crate::selection::Request::All, true);
        wait_for(|| {
            ui.tabs
                .borrow()
                .active()
                .unwrap()
                .selection_preview
                .as_ref()
                .is_some_and(|p| std::sync::Arc::strong_count(p) == 1)
        });
        switch();
        assert!(!ui.workspace_back.is_sensitive());
        assert!(!ui.back_to_browser());
        respond("replacement-prompt", "cancel");
        assert!(ui.workspace_back.is_sensitive());
        assert!(ui.selection_draft());
        assert_eq!(ui.tabs.borrow().active, tab);
        ui.tabs.borrow().active().unwrap().selection_cancel.cancel();
        ui.set_viewer(true);
        respond("draft-prompt", "apply");
        assert!(!ui.viewer.get(), "failed selection Apply must abort Viewer");
        assert!(ui.selection_draft());
        assert!(ui.cancel_selection());

        ui.select_tool("freehand");
        ui.local.borrow_mut().points.push([0., 0.]);
        switch();
        respond("replacement-prompt", "discard");
        ui.local.borrow_mut().points.push([1., 0.]);
        wait_for(|| !ui.replacement_in_progress());
        assert_eq!(ui.tabs.borrow().active, tab, "stale approval");
        assert_eq!(ui.local.borrow().points.len(), 2);
        switch();
        respond("replacement-prompt", "discard");
        wait_for(|| !ui.replacement_in_progress());
        assert_ne!(ui.tabs.borrow().active, tab);
        assert!(!ui.selection_draft());
        assert_eq!(
            ui.tabs.borrow().active().unwrap().source.as_ref(),
            Some(&other)
        );
        ui.set_viewer(true);
        ui.context_menu
            .reserved
            .replace(vec![(other.clone(), FileStamp::read(&other).unwrap())]);
        ui.update_actions();
        assert!(!ui.workspace_back.is_sensitive());
        assert!(!ui.back_to_browser());
        ui.dispatch("edit-image");
        assert!(ui.viewer.get());
        ui.request_replacement(Replacement::Photo(fixture));
        assert!(!ui.replacement_in_progress());
        ui.context_menu.reserved.take();

        // No main-loop iteration between enqueue and inspection, so the coordinator
        // cannot have returned to the session yet, even if the write has finished.
        let project = other.with_extension("vlys");
        let id = ui.tabs.borrow().active.unwrap();
        for _ in 0..2 {
            ui.start_save(id, project.clone());
            {
                let tabs = ui.tabs.borrow();
                let tab = tabs.active().unwrap();
                assert!(tab.saving && tab.session.as_ref().unwrap().path().is_none());
                assert_eq!(tab.saving_path.as_ref(), Some(&project));
            }
            assert!(ui.protected_source(&project, true));
            assert!(ui.protected_source(&project, false));
            wait_for(|| !ui.tabs.borrow().active().unwrap().saving);
            let tabs = ui.tabs.borrow();
            let tab = tabs.active().unwrap();
            assert!(tab.saving_path.is_none() && tab.previous_project_path.is_none());
            assert_eq!(
                tab.session.as_ref().unwrap().path(),
                Some(project.as_path())
            );
        }
        std::fs::remove_file(project).unwrap();
        ui.reveal_failure(other.clone(), "File manager unavailable");
        respond("reveal-failure", "copy");
        let copied = glib::MainContext::default()
            .block_on(ui.window.clipboard().read_text_future())
            .unwrap()
            .unwrap();
        assert_eq!(copied.as_str(), other.to_str().unwrap());
        ui.window.close();
        std::fs::remove_file(other).unwrap();
    }

    #[test]
    fn clipboard_smoke_uses_full_committed_canvas_instead_of_preview() {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../visualysium-formats/tests/data/common-raster/rgba16.png");
        let canvas = editor::blank(17, 9).unwrap();
        let unsaved =
            clipboard_frame(Path::new(""), Some(canvas.document.snapshot()), None).unwrap();
        assert_eq!(unsaved.dimensions(), [17, 9]);
        let original = clipboard_frame(&fixture, None, None).unwrap();
        assert_eq!(original.dimensions(), [2, 1]);
        let Opened::Editable(mut session) = open(&fixture, &CancelToken::default()).unwrap() else {
            panic!()
        };
        session
            .apply_canvas(CanvasEdit::Rotate { quarter_turns: 1 })
            .unwrap();
        session.begin("temporary rotation").unwrap();
        session
            .update(EditCommand::SetCanvas {
                geometry: CanvasEdit::Rotate { quarter_turns: 1 },
            })
            .unwrap();
        let committed = clipboard_frame(&fixture, Some(session.document.snapshot()), None).unwrap();
        assert_eq!(committed.dimensions(), [1, 2]);
        assert_eq!(session.snapshot().state.canvas().width, 2);
        assert_eq!(original.pixel_rgb(0, 0), committed.pixel_rgb(0, 0));
    }
}
