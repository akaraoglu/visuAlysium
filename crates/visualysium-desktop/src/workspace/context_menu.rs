//! Workspace context menus are built only in response to a context request.
use super::*;
mod file_actions;
use crate::worker::viewing::FileStamp;

type ListingIdentity = (u64, Vec<Option<FileStamp>>);

fn copy_paths(paths: &[PathBuf]) -> Result<String, &'static str> {
    let mut lines = Vec::with_capacity(paths.len());
    for path in paths {
        let line = std::path::absolute(path)
            .ok()
            .and_then(|p| p.into_os_string().into_string().ok())
            .ok_or("Cannot copy the absolute file path as UTF-8.")?;
        if paths.len() > 1 && line.contains(['\r', '\n']) {
            return Err("Cannot copy multiple paths containing line breaks.");
        }
        lines.push(line);
    }
    Ok(lines.join("\n"))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Route {
    Viewer,
    Edit,
    Browse,
    Comparison,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum TargetKind {
    Canvas,
    WipeGrip,
    Photo,
    File,
    Multi {
        image: bool,
        all_images: bool,
        folders: bool,
    },
    Folder,
    Background,
    Film,
    Pane(usize),
}

impl TargetKind {
    pub(super) fn browse(
        image: bool,
        folder: bool,
        entries: impl Iterator<Item = (bool, bool)>,
    ) -> Self {
        let (count, all_images, folders) = entries
            .fold((0, true, false), |(n, all, any), (photo, dir)| {
                (n + 1, all && photo, any || dir)
            });
        if count > 1 {
            Self::Multi {
                image,
                all_images,
                folders,
            }
        } else if folder {
            Self::Folder
        } else if image {
            Self::Photo
        } else {
            Self::File
        }
    }
    fn image(self) -> bool {
        matches!(
            self,
            Self::Photo | Self::Film | Self::Pane(_) | Self::Multi { image: true, .. }
        )
    }
}

#[derive(Clone, PartialEq, Eq)]
struct ContextTarget {
    listing: Option<ListingIdentity>,
    edited: bool,
    reference_ready: bool,
    tab: Option<TabId>,
    selection: Vec<PathBuf>,
    favorite: Option<bool>,
    fullscreen: bool,
    panes: usize,
    path: Option<PathBuf>,
    route: Route,
    kind: TargetKind,
}

#[derive(Default)]
pub(super) struct ContextMenu {
    popup: RefCell<Option<gtk::PopoverMenu>>,
    target: RefCell<Option<ContextTarget>>,
    anchor: RefCell<Option<(gtk::Widget, glib::SignalHandlerId)>>,
    closed: RefCell<Option<glib::SignalHandlerId>>,
    serial: Cell<u64>,
    dispatch: Cell<Option<u64>>,
    actions: RefCell<Vec<gio::SimpleAction>>,
    pressed: glib::WeakRef<gtk::Widget>,
    directory_ready: Cell<bool>,
    locked: Cell<bool>,
    copying: Cell<bool>,
    clipboard_serial: Cell<u64>,
    reserved: RefCell<Vec<(PathBuf, FileStamp)>>,
    permissions: RefCell<file_actions::Preflight>,
}

impl ContextMenu {
    fn current_clipboard_write(&self, serial: u64) -> bool {
        self.clipboard_serial.get() == serial
    }

    fn next_clipboard_write(&self) -> u64 {
        let serial = self.clipboard_serial.get() + 1;
        self.clipboard_serial.set(serial);
        serial
    }

    fn reserved(&self, path: &std::path::Path, stamp: Option<FileStamp>) -> bool {
        self.reserved.borrow().iter().any(|(p, id)| {
            stamp.is_some_and(|s| id.same_file(s)) || file_actions::same_path(p, path)
        })
    }

    pub(super) fn is_open(&self) -> bool {
        self.target.borrow().is_some()
    }

    pub(super) fn unbind(&self, item: &gtk::ListItem) {
        if let (Some(pressed), Some(child)) = (self.pressed.upgrade(), item.child()) {
            if child == pressed || child.is_ancestor(&pressed) || pressed.is_ancestor(&child) {
                self.pressed.set(None);
            }
        }
        let bound = self
            .anchor
            .borrow()
            .as_ref()
            .is_some_and(|(anchor, _)| item.child().as_ref() == Some(anchor));
        if bound {
            self.clear();
        }
    }

    fn register(&self, window: &adw::ApplicationWindow, action: gio::SimpleAction) {
        action.set_enabled(false);
        window.add_action(&action);
        self.actions.borrow_mut().push(action);
    }

    pub(super) fn mutating(&self) -> bool {
        !self.reserved.borrow().is_empty()
    }

    fn current(&self, serial: u64) -> bool {
        self.serial.get() == serial && self.is_open()
    }

    pub(super) fn clear(&self) {
        self.pressed.set(None);
        self.dispatch.set(None);
        self.target.take();
        self.permissions.take();
        self.directory_ready.set(false);
        for action in self.actions.borrow().iter() {
            action.set_enabled(false);
        }
        if let Some((anchor, handler)) = self.anchor.take() {
            anchor.disconnect(handler);
            anchor.remove_css_class("context-focus");
        }
        if let Some(popup) = self.popup.borrow().as_ref() {
            if let Some(handler) = self.closed.take() {
                popup.disconnect(handler);
            }
            popup.popdown();
            popup.set_menu_model(None::<&gio::MenuModel>);
        }
    }

    pub(super) fn teardown(&self) {
        self.clear();
        if let Some(popup) = self.popup.take() {
            if popup.parent().is_some() {
                popup.unparent();
            }
        }
    }
}

impl Drop for ContextMenu {
    fn drop(&mut self) {
        self.teardown();
    }
}

const QUICK: [&str; 4] = [
    "quick-rotate-ccw",
    "quick-rotate-cw",
    "quick-flip-h",
    "quick-flip-v",
];
const FILE: [&str; 6] = [
    "open-with",
    "show-in-files",
    "copy-path",
    "copy-image",
    "rename-file",
    "trash-file",
];
const TARGET: [&str; 7] = [
    "view-target",
    "edit-target",
    "crop-target",
    "resize-target",
    "open-directory",
    "favorite-set",
    "remove-pane",
];
const VIEW: [&str; 3] = ["grid", "list", "details"];
const SORT: [&str; 6] = [
    "name",
    "size",
    "type",
    "modified",
    "ascending",
    "descending",
];
const RADIOS: [&str; 5] = [
    "browser-view",
    "browser-sort",
    "browser-direction",
    "compare-overlay",
    "compare-overlay-off",
];

fn radio(action: &str, labels: &[&str], values: &[&str]) -> gio::Menu {
    let menu = gio::Menu::new();
    for (label, value) in labels.iter().zip(values) {
        menu.append(Some(label), Some(&format!("win.{action}::{value}")));
    }
    menu
}

fn reference_menu(grip: bool, ready: bool) -> gio::Menu {
    let menu = gio::Menu::new();
    if grip {
        menu.append(Some("Vertical wipe"), Some("win.reference-mode::vertical"));
        menu.append(
            Some("Horizontal wipe"),
            Some("win.reference-mode::horizontal"),
        );
    } else {
        if ready {
            menu.append(Some("Off"), Some("win.reference-mode::off"));
        } else {
            menu.append(Some("Off"), Some("win.reference-off"));
            menu.append(Some("Opening reference is still rendering…"), None);
        }
        menu.append(Some("Vertical Wipe"), Some("win.reference-mode::vertical"));
        menu.append(
            Some("Horizontal Wipe"),
            Some("win.reference-mode::horizontal"),
        );
        menu.append(Some("Before Only"), Some("win.reference-mode::before"));
    }
    menu
}

fn quick_items(route: Route) -> [(&'static str, &'static str, &'static str); 4] {
    let pair = match route {
        Route::Viewer | Route::Browse => [
            (
                "Rotate Left 90°",
                "win.quick-rotate-ccw",
                "object-rotate-left-symbolic",
            ),
            (
                "Rotate Right 90°",
                "win.quick-rotate-cw",
                "object-rotate-right-symbolic",
            ),
        ],
        Route::Edit | Route::Comparison => [
            ("Zoom Out", "win.zoom-out", "zoom-out-symbolic"),
            ("Zoom In", "win.zoom-in", "zoom-in-symbolic"),
        ],
    };
    [
        ("Fit", "win.fit", "zoom-fit-best-symbolic"),
        ("100%", "win.actual", "zoom-original-symbolic"),
        pair[0],
        pair[1],
    ]
}

fn quick_strip(route: Route) -> gio::MenuItem {
    let strip = gio::Menu::new();
    for (label, action, icon) in quick_items(route) {
        let item = gio::MenuItem::new(Some(label), Some(action));
        item.set_attribute_value("verb-icon", gio::ThemedIcon::new(icon).serialize().as_ref());
        strip.append_item(&item);
    }
    let section = gio::MenuItem::new_section(None, &strip);
    section.set_attribute_value("display-hint", Some(&"horizontal-buttons".to_variant()));
    section
}

// The horizontal section renders icon-only controls. Keep their native menu
// roles and supply the same accessible names and hover text as the model.
fn label_quick_buttons(popup: &gtk::PopoverMenu, route: Route) {
    for image in instruments::widgets(popup.upcast_ref())
        .into_iter()
        .filter_map(|w| w.downcast::<gtk::Image>().ok())
    {
        let icon = image.icon_name().or_else(|| {
            image
                .gicon()?
                .downcast::<gio::ThemedIcon>()
                .ok()?
                .names()
                .first()
                .cloned()
        });
        let Some((label, _, _)) = quick_items(route)
            .into_iter()
            .find(|(_, _, name)| icon.as_deref() == Some(*name))
        else {
            continue;
        };
        image.set_pixel_size(16);
        if let Some(button) = std::iter::successors(image.parent(), gtk::Widget::parent)
            .find(|w| w.css_name() == "modelbutton" || w.is::<gtk::Button>())
        {
            button.set_tooltip_text(Some(label));
            button.update_property(&[gtk::accessible::Property::Label(label)]);
        }
    }
}

fn context_model(
    target: &ContextTarget,
    accelerator: impl Fn(&actions::Action) -> Option<String>,
) -> gio::Menu {
    if target.kind == TargetKind::WipeGrip {
        return reference_menu(true, target.reference_ready);
    }
    let rows = |items: &[(&str, &str)]| {
        let menu = gio::Menu::new();
        for &(label, id) in items {
            let item = gio::MenuItem::new(Some(label), Some(&format!("win.{id}")));
            let shortcut = if id == "copy-image"
                && matches!(target.kind, TargetKind::Photo | TargetKind::Canvas)
            {
                "copy-active-image"
            } else {
                id
            };
            if let Some(action) = INVENTORY.iter().find(|a| a.id == shortcut) {
                if let Some(key) = accelerator(action) {
                    item.set_attribute_value("accel", Some(&key.to_variant()));
                }
            }
            menu.append_item(&item);
        }
        menu
    };
    let menu = gio::Menu::new();
    let view_edit = [
        ("View This Photo", "view-target"),
        ("Edit This Photo", "edit-target"),
    ];
    let file_rows = [
        ("Open With…", "open-with"),
        ("Show in File Manager", "show-in-files"),
        ("Copy File Path", "copy-path"),
    ];
    let destructive = || {
        menu.append_section(None, &rows(&[("Rename…", "rename-file")]));
        menu.append_section(None, &rows(&[("Move to Trash…", "trash-file")]));
    };
    match target.kind {
        TargetKind::Photo | TargetKind::File => {
            let mut files = file_rows.to_vec();
            if target.kind == TargetKind::Photo {
                menu.append_section(
                    None,
                    &rows(&[
                        ("View Image", "view-target"),
                        ("Edit Image", "edit-target"),
                        ("Crop", "crop-target"),
                        ("Resize", "resize-target"),
                    ]),
                );
                files.insert(0, ("Copy Image", "copy-image"));
            }
            menu.append_section(None, &rows(&files));
            destructive();
        }
        TargetKind::Multi {
            image,
            all_images,
            folders,
        } => {
            let n = target.selection.len();
            let reason = if !all_images {
                " (photos only)"
            } else if n > 4 {
                " (maximum 4)"
            } else {
                ""
            };
            let edit = rows(&[(&format!("Compare {n} Photos{reason}"), "compare-selected")]);
            if image {
                for (label, id) in view_edit {
                    edit.append(Some(label), Some(&format!("win.{id}")));
                }
            }
            menu.append_section(None, &edit);
            menu.append_section(None, &rows(&[(&format!("Copy {n} Paths"), "copy-path")]));
            if !folders {
                menu.append_section(
                    None,
                    &rows(&[(&format!("Move {n} Files to Trash…"), "trash-file")]),
                );
            }
        }
        TargetKind::Folder | TargetKind::Background => {
            let folder = target.kind == TargetKind::Folder;
            let favorite = if folder {
                rows(&[("Open Folder", "open-directory")])
            } else {
                menu.append_section(
                    None,
                    &rows(&[
                        ("Refresh", "folder-refresh"),
                        ("Open Folder…", "open-folder"),
                        ("Edit Location", "location"),
                    ]),
                );
                let options = gio::Menu::new();
                options.append_submenu(
                    Some("View"),
                    &radio("browser-view", &["Grid", "List", "Details"], &VIEW),
                );
                let sort = gio::Menu::new();
                sort.append_section(
                    None,
                    &radio(
                        "browser-sort",
                        &["Name", "Size", "Type", "Modified"],
                        &SORT[..4],
                    ),
                );
                sort.append_section(
                    None,
                    &radio(
                        "browser-direction",
                        &["Ascending", "Descending"],
                        &SORT[4..],
                    ),
                );
                options.append_submenu(Some("Sort By"), &sort);
                menu.append_section(None, &options);
                gio::Menu::new()
            };
            if let Some(pinned) = target.favorite {
                favorite.append(
                    Some(if pinned {
                        "Remove from Favorites"
                    } else {
                        "Pin to Favorites"
                    }),
                    Some("win.favorite-set"),
                );
            }
            if folder {
                menu.append_section(None, &favorite);
                menu.append_section(
                    None,
                    &rows(&[
                        ("Show in File Manager", "show-in-files"),
                        ("Copy File Path", "copy-path"),
                    ]),
                );
            } else {
                favorite.append(Some("Copy Folder Path"), Some("win.copy-path"));
                menu.append_section(None, &favorite);
            }
        }
        TargetKind::Film => {
            let mut commands = view_edit.to_vec();
            if !target.selection.is_empty() {
                commands.push(("Compare Selected", "compare-selected"));
            }
            commands.push(("Copy Image", "copy-image"));
            menu.append_section(None, &rows(&commands));
            menu.append_section(None, &rows(&file_rows));
            menu.append_section(None, &rows(&[("Hide Filmstrip", "filmstrip")]));
        }
        TargetKind::Pane(side) => {
            menu.append_item(&quick_strip(Route::Comparison));
            menu.append_section(
                None,
                &rows(&[view_edit[0], view_edit[1], ("Copy Image", "copy-image")]),
            );
            if target.fullscreen {
                menu.append_section(
                    None,
                    &rows(&[
                        ("Exit Fullscreen", "fullscreen"),
                        ("Exit Comparison", "close"),
                    ]),
                );
                return menu;
            }
            let views = rows(&[
                ("Link Views", "compare-linked"),
                ("Align Centers", "compare-align-centers"),
                ("Fullscreen", "fullscreen"),
            ]);
            if target.panes == 2 {
                let overlay = radio(
                    "compare-overlay",
                    &["B over A", "A over B"],
                    &["b-over-a", "a-over-b"],
                );
                overlay.prepend(Some("Off"), Some("win.compare-overlay-off::off"));
                views.prepend_submenu(Some("Overlay"), &overlay);
            }
            menu.append_section(None, &views);
            let label = format!("Remove Pane {}", (b'A' + side as u8) as char);
            menu.append_section(
                None,
                &rows(&[(&label, "remove-pane"), ("Exit Comparison", "close")]),
            );
        }
        TargetKind::Canvas => menu.append_item(&quick_strip(target.route)),
        TargetKind::WipeGrip => unreachable!(),
    }
    if target.kind != TargetKind::Canvas {
        return menu;
    }
    match target.route {
        Route::Viewer => {
            let edit = rows(&[
                ("Edit Image", "edit-image"),
                ("Crop", "crop"),
                ("Resize", "resize"),
            ]);
            edit.append_submenu(
                Some("Orientation"),
                &rows(&[
                    ("Rotate / Flip / Straighten", "rotate"),
                    ("Flip Horizontal", "quick-flip-h"),
                    ("Flip Vertical", "quick-flip-v"),
                ]),
            );
            menu.append_section(None, &edit);
            let files = if target.path.is_some() && target.edited {
                rows(&[
                    ("Compare Selected", "compare-selected"),
                    ("Copy Image", "copy-image"),
                    ("Open Original With…", "open-with"),
                    ("Show Original in File Manager", "show-in-files"),
                    ("Copy Original File Path", "copy-path"),
                ])
            } else if target.path.is_some() {
                rows(&[
                    ("Compare Selected", "compare-selected"),
                    ("Copy Image", "copy-image"),
                    ("Open With…", "open-with"),
                    ("Show in File Manager", "show-in-files"),
                    ("Copy File Path", "copy-path"),
                ])
            } else {
                rows(&[
                    ("Compare Selected", "compare-selected"),
                    ("Copy Image", "copy-image"),
                ])
            };
            files.prepend_submenu(
                Some("View"),
                &rows(&[
                    ("Histogram", "histogram"),
                    ("Image Info (EXIF)", "properties"),
                    ("Smoothing", "smoothing"),
                    ("Keep Zoom & Pan", "keep-view"),
                    ("Filmstrip", "filmstrip"),
                    ("Fullscreen", "fullscreen"),
                ]),
            );
            menu.append_section(None, &files);
            if target.path.is_some() {
                let label = if target.edited {
                    "Move Original File to Trash…"
                } else {
                    "Move to Trash…"
                };
                menu.append_section(None, &rows(&[(label, "trash-file")]));
            }
        }
        Route::Comparison | Route::Browse => unreachable!(),
        Route::Edit => {
            let tools = rows(&[("Undo", "undo"), ("Redo", "redo")]);
            tools.append_submenu(
                Some("Before / After"),
                &reference_menu(false, target.reference_ready),
            );
            tools.append_submenu(
                Some("Tools"),
                &rows(&[
                    ("Navigate", "navigate"),
                    ("Photo Edit", "photography"),
                    ("Crop", "crop"),
                    ("Rotate / Straighten", "rotate"),
                    ("Resize", "resize"),
                    ("Transform", "transform"),
                ]),
            );
            menu.append_section(None, &tools);
            menu.append_section(
                None,
                &rows(&[
                    ("Copy Image", "copy-image"),
                    ("Save", "save"),
                    ("Save Project As…", "save-as"),
                    ("Export…", "export"),
                ]),
            );
            menu.append_section(None, &rows(&[("Exit Edit to Viewer", "viewer")]));
        }
    }
    menu
}

pub(super) fn secondary_release(gesture: &gtk::GestureDrag) -> bool {
    gesture.current_event().is_some_and(|event| {
        event.event_type() == gdk::EventType::ButtonRelease
            && event
                .downcast_ref::<gdk::ButtonEvent>()
                .is_some_and(|e| e.button() == gdk::BUTTON_SECONDARY)
    })
}

// A scroller handles requests for many recycled items. The release must
// still belong to the original row, tile, favorite, or empty area.
fn context_hit(root: &gtk::Widget, x: f64, y: f64) -> gtk::Widget {
    std::iter::successors(
        root.pick(x, y, gtk::PickFlags::DEFAULT),
        gtk::Widget::parent,
    )
    .take_while(|w| w != root)
    .find(|w| w.has_css_class("favorite-row") || matches!(w.css_name().as_str(), "row" | "child"))
    .unwrap_or_else(|| root.clone())
}

fn within_threshold(widget: &gtk::Widget, x: f64, y: f64) -> bool {
    x.abs().max(y.abs()) < f64::from(widget.settings().gtk_dnd_drag_threshold())
}

fn context_key(key: gdk::Key, state: gdk::ModifierType) -> bool {
    let mods = state & input::ACCEL_MODS;
    key == gdk::Key::Menu && mods.is_empty()
        || key == gdk::Key::F10 && mods == gdk::ModifierType::SHIFT_MASK
}

fn has_modal_dialog(window: &adw::ApplicationWindow) -> bool {
    window.visible_dialog().is_some()
        || gtk::Window::list_toplevels().into_iter().any(|w| {
            w.is_visible()
                && w.downcast::<gtk::Window>().ok().is_some_and(|dlg| {
                    dlg.is_modal() && dlg.transient_for().is_some_and(|parent| parent == *window)
                })
        })
}

impl Workspace {
    fn context_target(&self, kind: TargetKind) -> Option<ContextTarget> {
        if !self.is_single_view() || self.replacement_in_progress() {
            return None;
        }
        let tabs = self.tabs.borrow();
        let tab = tabs.active()?;
        tab.dimensions()?;
        let route = if self.viewer.get() {
            Route::Viewer
        } else {
            Route::Edit
        };
        if kind == TargetKind::WipeGrip && (route != Route::Edit || tab.comparison != 2) {
            return None;
        }
        Some(ContextTarget {
            listing: None,
            edited: tab.dirty(),
            reference_ready: tab.before.is_some(),
            tab: Some(tab.id),
            selection: Vec::new(),
            favorite: None,
            fullscreen: false,
            panes: 0,
            path: tab
                .source
                .clone()
                .or_else(|| tab.session.as_ref()?.path().map(PathBuf::from)),
            route,
            kind,
        })
    }

    fn current_route(&self) -> Route {
        if self.is_browser() {
            Route::Browse
        } else if self.is_compare() {
            Route::Comparison
        } else if self.viewer.get() {
            Route::Viewer
        } else {
            Route::Edit
        }
    }

    fn film_comparison(&self, path: Option<&PathBuf>) -> Vec<PathBuf> {
        let paths = self.film_selected_paths();
        if !(2..=4).contains(&paths.len()) || !path.is_some_and(|p| paths.contains(p)) {
            return Vec::new();
        }
        if self.is_compare() {
            let members = self.comparison_member_paths();
            if paths.len() == members.len() && paths.iter().all(|p| members.contains(p)) {
                return Vec::new();
            }
        }
        paths
    }

    fn context_valid(&self, target: &ContextTarget) -> bool {
        if self.replacement_in_progress()
            || target
                .listing
                .as_ref()
                .is_some_and(|listing| &self.browser.listing_identity(target.files()) != listing)
            || self.current_route() != target.route
            || self.tabs.borrow().active != target.tab
        {
            return false;
        }
        match target.kind {
            TargetKind::Canvas | TargetKind::WipeGrip => {
                self.context_target(target.kind).as_ref() == Some(target)
            }
            TargetKind::Pane(side) => {
                self.comparison.fullscreen.get() == target.fullscreen
                    && self.comparison.count.get() == target.panes
                    && self.comparison.active.get() == side
                    && self.pane_path(side) == target.path
            }
            TargetKind::Film => self.film_comparison(target.path.as_ref()) == target.selection,
            TargetKind::Background => self.browser.current_folder() == target.path,
            TargetKind::Multi { .. } => self.browser.selected() == target.selection,
            TargetKind::Photo | TargetKind::File => {
                self.browser.selected() == target.path.as_slice()
            }
            _ => true,
        }
    }

    pub(super) fn show_pane_menu(&self, side: usize, point: Option<(f64, f64)>) -> bool {
        if !self.is_compare()
            || side >= self.comparison.count.get()
            || self.context_menu.is_open()
            || self.replacement_in_progress()
        {
            return false;
        }
        self.comparison.active.set(side);
        self.comparison.panes[side].canvas.grab_focus();
        self.show_file_menu(
            self.comparison.panes[side].canvas.upcast_ref(),
            point,
            TargetKind::Pane(side),
            self.pane_path(side),
        )
    }

    pub(super) fn show_file_menu(
        &self,
        anchor: &gtk::Widget,
        point: Option<(f64, f64)>,
        kind: TargetKind,
        path: Option<PathBuf>,
    ) -> bool {
        let mut target = ContextTarget {
            listing: None,
            edited: false,
            reference_ready: false,
            tab: self.tabs.borrow().active,
            route: self.current_route(),
            kind,
            favorite: if matches!(kind, TargetKind::Folder | TargetKind::Background) {
                path.as_deref().and_then(|p| self.favorite_state(p))
            } else {
                None
            },
            selection: if matches!(kind, TargetKind::Multi { .. }) {
                self.browser.selected()
            } else if kind == TargetKind::Film {
                self.film_comparison(path.as_ref())
            } else {
                Vec::new()
            },
            fullscreen: self.comparison.fullscreen.get(),
            panes: self.comparison.count.get(),
            path,
        };
        if target.route == Route::Browse
            && matches!(
                kind,
                TargetKind::Photo | TargetKind::File | TargetKind::Multi { .. }
            )
        {
            target.listing = Some(self.browser.listing_identity(target.files()));
        }
        self.show_context_menu(anchor, point, target)
    }

    fn show_context_menu(
        &self,
        anchor: &gtk::Widget,
        point: Option<(f64, f64)>,
        target: ContextTarget,
    ) -> bool {
        if self.drag_active.get()
            || self.local_drag.get().is_some()
            || self.context_menu.is_open()
            || !self.context_valid(&target)
        {
            return false;
        }
        let host = &self.menu_host;
        let (x, y) = point.unwrap_or((
            f64::from(anchor.width()) / 2.,
            f64::from(anchor.height()) / 2.,
        ));
        let Some(point) =
            anchor.compute_point(host, &gtk::graphene::Point::new(x as f32, y as f32))
        else {
            return false;
        };
        self.viewer_hint.set_visible(false);
        let menu = &self.context_menu;
        let serial = menu.serial.get() + 1;
        menu.serial.set(serial);
        let popup = menu
            .popup
            .borrow_mut()
            .get_or_insert_with(|| {
                let popup = gtk::PopoverMenu::from_model(None::<&gio::MenuModel>);
                popup.set_widget_name("workspace-context-menu");
                popup.set_has_arrow(false);
                popup.set_parent(host);
                popup
            })
            .clone();
        if target.kind == TargetKind::Film {
            anchor.add_css_class("context-focus");
        }
        let weak = self.weak_self.clone();
        let handler = anchor.connect_unmap(move |_| {
            if let Some(ui) = weak.upgrade().filter(|ui| ui.context_menu.current(serial)) {
                ui.context_menu.clear();
            }
        });
        menu.anchor.replace(Some((anchor.clone(), handler)));
        let weak = self.weak_self.clone();
        let focus = gtk::prelude::GtkWindowExt::focus(&self.window).map(|w| w.downgrade());
        let closed = popup.connect_closed(move |popup| {
            // Native rows may close the popover before dispatching their action.
            let weak = weak.clone();
            let focus = focus.clone();
            let closed_focus = weak
                .upgrade()
                .and_then(|ui| gtk::prelude::GtkWindowExt::focus(&ui.window))
                .map(|w| w.downgrade());
            let popup = popup.clone();
            glib::idle_add_local_once(move || {
                let Some(ui) = weak.upgrade().filter(|ui| ui.context_menu.current(serial)) else {
                    return;
                };
                let restore = ui.active_context().is_some();
                let current = gtk::prelude::GtkWindowExt::focus(&ui.window);
                let closed_widget = closed_focus.as_ref().and_then(|f| f.upgrade());
                let closed_in_popup = closed_widget
                    .as_ref()
                    .is_none_or(|w| *w == popup || w.is_ancestor(&popup));
                let unchanged = closed_in_popup
                    || current.is_none_or(|w| {
                        w == popup || w.is_ancestor(&popup) || closed_widget.as_ref() == Some(&w)
                    });
                ui.context_menu.clear();
                if restore && unchanged && !has_modal_dialog(&ui.window) {
                    if let Some(widget) = focus.and_then(|w| w.upgrade()).filter(|w| w.is_mapped())
                    {
                        widget.grab_focus();
                    }
                }
            });
        });
        menu.closed.replace(Some(closed));
        menu.target.replace(Some(target.clone()));
        self.check_file_permissions(&target, serial);
        let weak = self.weak_self.clone();
        glib::idle_add_local_once(move || {
            let Some(ui) = weak.upgrade().filter(|ui| ui.context_menu.current(serial)) else {
                return;
            };
            let host = &ui.menu_host;
            if !ui.context_valid(&target)
                || !host.is_mapped()
                || has_modal_dialog(&ui.window)
                || ui.drag_active.get()
                || ui.local_drag.get().is_some()
                || ui.closed.get()
            {
                ui.context_menu.clear();
                return;
            }
            ui.context_menu.dispatch.set(Some(serial));
            ui.sync_target_actions();
            let model = context_model(&target, |a| ui.action_keys(a).into_iter().next());
            popup.set_menu_model(Some(&model));
            if matches!(target.kind, TargetKind::Canvas | TargetKind::Pane(_)) {
                label_quick_buttons(&popup, target.route);
            }
            popup.set_pointing_to(Some(&gdk::Rectangle::new(
                (point.x() as i32).clamp(0, (host.width() - 1).max(0)),
                (point.y() as i32).clamp(0, (host.height() - 1).max(0)),
                1,
                1,
            )));
            popup.popup();
        });
        true
    }

    fn active_context(&self) -> Option<ContextTarget> {
        let menu = &self.context_menu;
        if menu.dispatch.get() != Some(menu.serial.get()) {
            return None;
        }
        menu.target
            .borrow()
            .clone()
            .filter(|t| self.context_valid(t))
    }

    pub(super) fn allow_context_compare(&self) -> bool {
        !self
            .context_menu
            .target
            .borrow()
            .as_ref()
            .is_some_and(|t| t.kind == TargetKind::Film)
            || self
                .active_context()
                .is_some_and(|t| !t.selection.is_empty())
    }

    pub(super) fn install_context_request(
        self: &Rc<Self>,
        anchor: &gtk::Widget,
        pointer: bool,
        request: impl Fn(&Rc<Self>, &gtk::Widget, Option<(f64, f64)>) -> bool + Copy + 'static,
    ) {
        if pointer {
            let drag = gtk::GestureDrag::builder()
                .button(gdk::BUTTON_SECONDARY)
                .propagation_phase(gtk::PropagationPhase::Capture)
                .build();
            let pending = Rc::new(Cell::new(None));
            let cancel = pending.clone();
            anchor.connect_unmap(move |_| cancel.set(None));
            let cancel = pending.clone();
            self.window.connect_is_active_notify(move |window| {
                if !window.is_active() {
                    cancel.set(None);
                }
            });
            let cancel = pending.clone();
            drag.connect_cancel(move |_, _| cancel.set(None));
            let begin = pending.clone();
            let weak = Rc::downgrade(self);
            drag.connect_drag_begin(move |gesture, x, y| {
                begin.set(None);
                let (Some(ui), Some(widget)) = (weak.upgrade(), gesture.widget()) else {
                    return;
                };
                if gesture
                    .current_event_state()
                    .contains(gdk::ModifierType::BUTTON1_MASK)
                    || !ui.window.is_active()
                    || ui.context_menu.is_open()
                    || ui.drag_active.get()
                    || ui.local_drag.get().is_some()
                {
                    gesture.set_state(gtk::EventSequenceState::Denied);
                    return;
                }
                gesture.set_state(gtk::EventSequenceState::Claimed);
                ui.context_menu
                    .pressed
                    .set(Some(&context_hit(&widget, x, y)));
                begin.set(Some((x, y)));
            });
            let motion = pending.clone();
            drag.connect_drag_update(move |gesture, x, y| {
                if gesture
                    .widget()
                    .is_none_or(|widget| !within_threshold(&widget, x, y))
                {
                    motion.set(None);
                }
            });
            let weak = Rc::downgrade(self);
            drag.connect_drag_end(move |gesture, dx, dy| {
                let (Some(ui), Some(widget), Some((sx, sy))) =
                    (weak.upgrade(), gesture.widget(), pending.take())
                else {
                    return;
                };
                let (x, y) = (sx + dx, sy + dy);
                if secondary_release(gesture)
                    && widget.is_mapped()
                    && ui.window.is_active()
                    && widget.contains(x, y)
                    && within_threshold(&widget, dx, dy)
                    && ui.context_menu.pressed.upgrade() == Some(context_hit(&widget, x, y))
                {
                    request(&ui, &widget, Some((x, y)));
                }
            });
            anchor.add_controller(drag);
        }
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(self);
        keys.connect_key_pressed(move |keys, key, _, state| {
            let requested = context_key(key, state);
            (requested
                && weak
                    .upgrade()
                    .zip(keys.widget())
                    .is_some_and(|(ui, w)| request(&ui, &w, None)))
            .into()
        });
        anchor.add_controller(keys);
    }

    pub(super) fn install_context_actions(self: &Rc<Self>) {
        for (anchor, kind) in [
            (self.canvas.upcast_ref::<gtk::Widget>(), TargetKind::Canvas),
            (self.comparison_grip.upcast_ref(), TargetKind::WipeGrip),
        ] {
            self.install_context_request(anchor, true, move |ui, anchor, point| {
                ui.context_target(kind)
                    .is_some_and(|target| ui.show_context_menu(anchor, point, target))
            });
        }
        for (side, pane) in self.comparison.panes.iter().enumerate() {
            self.install_context_request(pane.canvas.upcast_ref(), false, move |ui, _, point| {
                ui.show_pane_menu(side, point)
            });
        }
        for id in QUICK.into_iter().chain(FILE).chain(TARGET) {
            let action = gio::SimpleAction::new(id, None);
            let weak = Rc::downgrade(self);
            action.connect_activate(move |_, _| {
                if let Some(ui) = weak.upgrade() {
                    ui.activate_target(id);
                }
            });
            self.context_menu.register(&self.window, action);
        }
        for id in RADIOS.into_iter().chain(["compare-linked"]) {
            let action = if id == "compare-linked" {
                gio::SimpleAction::new_stateful(id, None, &true.to_variant())
            } else {
                gio::SimpleAction::new_stateful(
                    id,
                    Some(glib::VariantTy::STRING),
                    &"off".to_variant(),
                )
            };
            let weak = Rc::downgrade(self);
            action.connect_change_state(move |action, value| {
                let (Some(ui), Some(value)) = (weak.upgrade(), value) else {
                    return;
                };
                if ui.active_context().is_none() || !action.is_enabled() {
                    return;
                }
                if id == "compare-linked" && ui.is_compare() {
                    let Some(linked) = value.get::<bool>() else {
                        return;
                    };
                    ui.comparison.linked.set_active(linked);
                } else if matches!(id, "compare-overlay" | "compare-overlay-off")
                    && ui.is_compare()
                    && ui.comparison.count.get() == 2
                    && (value.str() == Some("off")
                        || id == "compare-overlay" && ui.comparison.overlay_ready())
                {
                    let Some(mode @ ("off" | "a-over-b" | "b-over-a")) = value.str() else {
                        return;
                    };
                    let reverse = (mode == "a-over-b") != ui.comparison.rtl();
                    ui.comparison.overlay.set_active(mode != "off" && !reverse);
                    ui.comparison
                        .overlay_reverse
                        .set_active(mode != "off" && reverse);
                } else if ui.is_browser() {
                    let values: &[&str] = match id {
                        "browser-view" => &VIEW,
                        "browser-sort" => &SORT[..4],
                        "browser-direction" => &SORT[4..],
                        _ => return,
                    };
                    let Some(index) = values.iter().position(|v| Some(*v) == value.str()) else {
                        return;
                    };
                    ui.browser_menu_change(
                        id == "browser-view",
                        index + if id == "browser-direction" { 4 } else { 0 },
                    );
                } else {
                    return;
                }
                action.set_state(value);
            });
            self.context_menu.register(&self.window, action);
        }
        let reference = gio::SimpleAction::new_stateful(
            "reference-mode",
            Some(glib::VariantTy::STRING),
            &"off".to_variant(),
        );
        let weak = Rc::downgrade(self);
        reference.connect_change_state(move |_, value| {
            let Some(ui) = weak.upgrade() else { return };
            if ui.active_context().is_none() {
                return;
            }
            match value.and_then(glib::Variant::str) {
                Some("off") => ui.set_comparison_mode(0, None),
                Some("before") => ui.set_comparison_mode(1, None),
                Some("vertical") => ui.set_comparison_mode(2, Some(false)),
                Some("horizontal") => ui.set_comparison_mode(2, Some(true)),
                _ => {}
            }
        });
        self.context_menu.register(&self.window, reference);
        let off = gio::SimpleAction::new("reference-off", None);
        let weak = Rc::downgrade(self);
        off.connect_activate(move |_, _| {
            if let Some(ui) = weak.upgrade().filter(|ui| ui.active_context().is_some()) {
                ui.set_comparison_mode(0, None);
            }
        });
        self.context_menu.register(&self.window, off);
    }

    pub(super) fn sync_context_actions(&self, locked: bool) {
        self.context_menu.locked.set(locked);
        self.sync_target_actions();
    }

    pub(super) fn sync_target_actions(&self) {
        if !self.context_menu.is_open() {
            return;
        }
        let target = self.active_context();
        if self.context_menu.dispatch.get().is_some() && target.is_none() {
            self.context_menu.clear();
            return;
        }
        let editing = target.as_ref().is_some_and(|t| {
            t.route == Route::Edit && matches!(t.kind, TargetKind::Canvas | TargetKind::WipeGrip)
        });
        let quick = target
            .as_ref()
            .is_some_and(|t| t.kind == TargetKind::Canvas && t.route == Route::Viewer)
            && !self.context_menu.locked.get()
            && self.editable_photo_ready();
        let file_actions::Preflight { rename, trash, .. } = *self.context_menu.permissions.borrow();
        let (view, sort, descending) = self.browser_menu_state();
        let c = &self.comparison;
        let overlay = if !c.overlay.is_active() && !c.overlay_reverse.is_active() {
            "off"
        } else if c.rtl() != c.overlay_reverse.is_active() {
            "a-over-b"
        } else {
            "b-over-a"
        };
        for action in self.context_menu.actions.borrow().iter() {
            let name = action.name();
            let id = name.as_str();
            let state = match id {
                "reference-mode" => Some(
                    match self.tabs.borrow().active().map(|t| t.comparison) {
                        Some(2) if self.wipe_horizontal.get() => "horizontal",
                        Some(2) => "vertical",
                        Some(1) => "before",
                        _ => "off",
                    }
                    .to_variant(),
                ),
                "browser-view" => Some(VIEW[view].to_variant()),
                "browser-sort" => Some(SORT[sort].to_variant()),
                "browser-direction" => Some(SORT[4 + usize::from(descending)].to_variant()),
                "compare-overlay" | "compare-overlay-off" => Some(overlay.to_variant()),
                "compare-linked" => Some(c.linked.is_active().to_variant()),
                _ => None,
            };
            if let Some(value) = state {
                action.set_state(&value);
            }
            action.set_enabled(target.as_ref().is_some_and(|t| {
                match id {
                    _ if QUICK.contains(&id) => quick,
                    "reference-mode" => editing && self.reason("before").is_none(),
                    "reference-off" => editing && !t.reference_ready,
                    "browser-view" | "browser-sort" | "browser-direction" => {
                        t.kind == TargetKind::Background
                    }
                    "compare-overlay" | "compare-overlay-off" => {
                        matches!(t.kind, TargetKind::Pane(_))
                            && !t.fullscreen
                            && t.panes == 2
                            && (id == "compare-overlay-off" || c.overlay_ready())
                    }
                    "compare-linked" => matches!(t.kind, TargetKind::Pane(_)) && !t.fullscreen,
                    "remove-pane" => {
                        matches!(t.kind, TargetKind::Pane(_)) && !t.fullscreen && t.panes > 2
                    }
                    "open-directory" => {
                        t.kind == TargetKind::Folder && self.context_menu.directory_ready.get()
                    }
                    "show-in-files"
                        if matches!(t.kind, TargetKind::Folder | TargetKind::Background) =>
                    {
                        self.context_menu.directory_ready.get()
                    }
                    "favorite-set" => t.favorite.is_some(),
                    "view-target" | "edit-target" => {
                        t.kind.image()
                            && t.path
                                .as_ref()
                                .is_some_and(|path| !self.move_reserved(path))
                    }
                    "crop-target" | "resize-target" => {
                        t.kind == TargetKind::Photo
                            && t.path
                                .as_ref()
                                .is_some_and(|path| !self.move_reserved(path))
                    }
                    "copy-image" => {
                        !self.context_menu.copying.get()
                            && match t.kind {
                                TargetKind::Photo | TargetKind::Film => t.path.is_some(),
                                TargetKind::Canvas => self.active_image().is_ok(),
                                TargetKind::Pane(side) => self.pane_image(side).is_some(),
                                _ => false,
                            }
                    }
                    "rename-file" => rename && self.file_allowed(t, true),
                    "trash-file" => trash && self.file_allowed(t, false),
                    "open-with" | "show-in-files" => {
                        t.path.is_some()
                            && (matches!(
                                t.kind,
                                TargetKind::Photo | TargetKind::Film | TargetKind::File
                            ) || t.kind == TargetKind::Canvas && t.route == Route::Viewer)
                    }
                    "copy-path" => {
                        t.path.is_some()
                            && (t.kind != TargetKind::Canvas || t.route == Route::Viewer)
                            && !matches!(t.kind, TargetKind::WipeGrip | TargetKind::Pane(_))
                    }
                    _ => false,
                }
            }));
        }
    }

    fn activate_target(self: &Rc<Self>, id: &'static str) {
        let Some(target) = self.active_context() else {
            return;
        };
        if let Some(kind) = QUICK.iter().position(|&name| name == id) {
            if target.kind == TargetKind::Canvas {
                self.quick_orientation(kind as u8);
            }
            return;
        }
        if let TargetKind::Pane(side) = target.kind {
            if id == "remove-pane" {
                let mut paths = self.comparison_member_paths();
                if paths.len() == target.panes && paths.len() > 2 {
                    paths.remove(side);
                    self.compare_paths(paths, self.comparison.entry_origin.get());
                }
                return;
            }
        }
        if id == "copy-image" {
            let stamp = if target.kind == TargetKind::Film {
                self.browser
                    .listing_identity(target.path.as_slice())
                    .1
                    .into_iter()
                    .next()
                    .flatten()
            } else {
                target
                    .listing
                    .as_ref()
                    .and_then(|(_, stamps)| stamps.first().copied().flatten())
            };
            self.copy_image(target.kind, target.path.unwrap_or_default(), stamp);
            return;
        }
        let Some(path) = target.path.clone() else {
            return;
        };
        match id {
            "open-directory" => self.open_folder(path),
            "favorite-set" => self.toggle_folder_favorite(path),
            "rename-file" => self.rename_prompt(target),
            "trash-file" => self.trash_prompt(target),
            "view-target" | "edit-target" | "crop-target" | "resize-target" => {
                if self.move_reserved(&path) {
                    self.message("Wait for the file move to finish.");
                    return;
                }
                let tool = match id {
                    "edit-target" => Some("photography"),
                    "crop-target" => Some("crop"),
                    "resize-target" => Some("resize"),
                    _ => None,
                };
                if self
                    .tabs
                    .borrow()
                    .active()
                    .is_some_and(|t| t.source.as_ref() == Some(&path) && t.dimensions().is_some())
                {
                    self.set_mode("editor");
                    if let Some(tool) = tool {
                        self.select_tool(tool);
                    } else {
                        self.set_viewer(true);
                    }
                } else {
                    self.request_replacement(Replacement::Target(path, tool));
                }
            }
            _ => self.file_command(
                id,
                path,
                if target.kind == TargetKind::Film {
                    Vec::new()
                } else {
                    target.selection
                },
            ),
        }
    }

    fn reveal_failure(&self, path: PathBuf, error: &str) {
        let dialog = adw::MessageDialog::new(
            Some(&self.window),
            Some("Could not show file in File Manager"),
            Some(error),
        );
        dialog.set_widget_name("reveal-failure");
        dialog.add_responses(&[("close", "Close"), ("copy", "Copy File Path")]);
        dialog.set_close_response("close");
        let weak = self.weak_self.clone();
        dialog.connect_response(Some("copy"), move |_, _| {
            if let Some(ui) = weak.upgrade() {
                ui.file_command("copy-path", path.clone(), Vec::new());
            }
        });
        dialog.present();
    }

    fn flash_copy(&self, text: &str) {
        self.viewer_hint.set_visible(false);
        set_label(&self.status, text);
        set_tooltip_if_changed(&self.status, None);
        self.status_flash_until
            .set(Some(Instant::now() + Duration::from_secs(3)));

        let weak = self.weak_self.clone();
        glib::timeout_add_local_once(Duration::from_secs(3), move || {
            if let Some(ui) = weak.upgrade() {
                if ui
                    .status_flash_until
                    .get()
                    .is_some_and(|until| Instant::now() >= until)
                {
                    ui.status_flash_until.set(None);
                    ui.update_status();
                }
            }
        });
    }

    fn file_command(&self, id: &'static str, path: PathBuf, selection: Vec<PathBuf>) {
        if id == "copy-path" {
            let paths = if selection.is_empty() {
                vec![path]
            } else {
                selection
            };
            let lines = match copy_paths(&paths) {
                Ok(lines) => lines,
                Err(error) => {
                    self.message(error);
                    return;
                }
            };
            self.context_menu.next_clipboard_write();
            self.window.clipboard().set_text(&lines);
            if paths.len() == 1 {
                self.flash_copy("Path copied");
            } else {
                self.flash_copy(&format!("{} paths copied", paths.len()));
            }
            return;
        }
        let launcher = gtk::FileLauncher::new(Some(&gio::File::for_path(&path)));
        if id == "open-with" {
            launcher.set_always_ask(true);
            if self
                .tabs
                .borrow()
                .active()
                .is_some_and(|t| t.dirty() && t.source.as_ref() == Some(&path))
            {
                self.message("Opens the original file. Export to share edits.");
            }
        }
        let window = self.window.clone();
        let weak = self.weak_self.clone();
        glib::spawn_future_local(async move {
            let result = if id == "open-with" {
                launcher.launch_future(Some(&window)).await
            } else {
                launcher.open_containing_folder_future(Some(&window)).await
            };
            if let Err(error) = result {
                if error.matches(gtk::DialogError::Dismissed)
                    || error.matches(gtk::DialogError::Cancelled)
                    || error.matches(gio::IOErrorEnum::Cancelled)
                {
                    return;
                }
                if let Some(ui) = weak.upgrade().filter(|ui| !ui.closed.get()) {
                    if id == "show-in-files" {
                        ui.reveal_failure(path, &error.to_string());
                    } else {
                        ui.message(&format!("Could not open the file: {error}"));
                    }
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attr(model: &gio::MenuModel, i: i32, name: &str) -> String {
        model
            .item_attribute_value(i, name, None)
            .unwrap()
            .get()
            .unwrap()
    }

    fn model(route: Route) -> gio::Menu {
        context_model(
            &ContextTarget {
                listing: None,
                edited: false,
                reference_ready: true,
                tab: Some(1),
                selection: Vec::new(),
                favorite: None,
                fullscreen: false,
                panes: 0,
                path: None,
                route,
                kind: TargetKind::Canvas,
            },
            |a| a.keys.first().map(|k| (*k).to_string()),
        )
    }

    fn target(kind: TargetKind) -> ContextTarget {
        ContextTarget {
            listing: None,
            edited: false,
            reference_ready: true,
            tab: None,
            selection: Vec::new(),
            favorite: None,
            fullscreen: false,
            panes: 2,
            path: Some("hit.png".into()),
            route: Route::Browse,
            kind,
        }
    }

    fn menu_for(t: &ContextTarget) -> gio::Menu {
        context_model(t, |a| a.keys.first().map(|key| key.to_string()))
    }

    fn actions(menu: &gio::MenuModel) -> Vec<String> {
        let mut result = Vec::new();
        for i in 0..menu.n_items() {
            if let Some(child) = menu
                .item_link(i, "section")
                .or_else(|| menu.item_link(i, "submenu"))
            {
                result.extend(actions(&child));
            } else {
                result.push(attr(menu, i, "action"));
            }
        }
        result
    }

    #[test]
    fn image_menu_shortcut_tracks_the_effective_workspace_binding() {
        for (route, kind, section, row) in [
            (Route::Browse, TargetKind::Photo, 1, 0),
            (Route::Viewer, TargetKind::Canvas, 2, 2),
            (Route::Edit, TargetKind::Canvas, 2, 0),
        ] {
            let mut hit = target(kind);
            hit.route = route;
            let menu = context_model(&hit, |action| {
                (action.id == "copy-active-image").then(|| "<Primary>x".to_owned())
            });
            let files = menu.item_link(section, "section").unwrap();
            assert_eq!(attr(&files, row, "action"), "win.copy-image");
            assert_eq!(attr(&files, row, "accel"), "<Primary>x");
        }
    }

    #[test]
    fn browse_photo_and_mixed_multi_route_only_the_hit_while_preserving_path_order() {
        let kind = TargetKind::browse(true, false, [(true, false)].into_iter());
        assert!(matches!(kind, TargetKind::Photo));
        assert_eq!(
            actions(menu_for(&target(kind)).upcast_ref()),
            [
                "win.view-target",
                "win.edit-target",
                "win.crop-target",
                "win.resize-target",
                "win.copy-image",
                "win.open-with",
                "win.show-in-files",
                "win.copy-path",
                "win.rename-file",
                "win.trash-file"
            ]
        );
        let mut t = target(TargetKind::browse(
            true,
            false,
            [(false, true), (true, false)].into_iter(),
        ));
        t.selection = vec!["folder".into(), "hit.png".into()];
        let menu = menu_for(&t);
        assert_eq!(
            actions(menu.upcast_ref()),
            [
                "win.compare-selected",
                "win.view-target",
                "win.edit-target",
                "win.copy-path"
            ]
        );
        assert_eq!(
            attr(&menu.item_link(0, "section").unwrap(), 0, "label"),
            "Compare 2 Photos (photos only)"
        );
        assert_eq!(
            t.files(),
            [PathBuf::from("folder"), PathBuf::from("hit.png")]
        );
        t.kind = TargetKind::browse(false, true, [(false, true), (true, false)].into_iter());
        assert_eq!(
            actions(menu_for(&t).upcast_ref()),
            ["win.compare-selected", "win.copy-path"]
        );
        t.kind = TargetKind::browse(true, false, [(true, false); 5].into_iter());
        t.selection = (0..5).map(|i| PathBuf::from(format!("{i}.jpg"))).collect();
        let menu = menu_for(&t);
        assert_eq!(
            attr(&menu.item_link(0, "section").unwrap(), 0, "label"),
            "Compare 5 Photos (maximum 4)"
        );
        assert_eq!(
            attr(&menu.item_link(2, "section").unwrap(), 0, "label"),
            "Move 5 Files to Trash…"
        );
    }

    #[test]
    fn background_has_independent_radio_groups_and_only_custom_favorites_can_be_removed() {
        let menu = menu_for(&target(TargetKind::Background));
        let options = menu.item_link(1, "section").unwrap();
        let view = options.item_link(0, "submenu").unwrap();
        assert_eq!(view.n_items(), 3);
        assert_eq!(attr(&view, 2, "target"), "details");
        let sort = options.item_link(1, "submenu").unwrap();
        let keys = sort.item_link(0, "section").unwrap();
        let order = sort.item_link(1, "section").unwrap();
        assert_eq!(keys.n_items(), 4);
        assert_eq!(order.n_items(), 2);
        assert_eq!(attr(&keys, 3, "action"), "win.browser-sort");
        assert_eq!(attr(&order, 1, "action"), "win.browser-direction");
        assert_eq!(attr(&order, 1, "target"), "descending");
        let mut folder = target(TargetKind::Folder);
        assert_eq!(
            actions(menu_for(&folder).upcast_ref()),
            ["win.open-directory", "win.show-in-files", "win.copy-path"]
        );
        folder.favorite = Some(true);
        assert_eq!(
            attr(
                &menu_for(&folder).item_link(0, "section").unwrap(),
                1,
                "label"
            ),
            "Remove from Favorites"
        );
    }

    #[test]
    fn film_and_pane_models_keep_their_own_commands_and_two_pane_overlay() {
        let mut hit = target(TargetKind::Film);
        assert!(!actions(menu_for(&hit).upcast_ref())
            .iter()
            .any(|a| a == "win.compare-selected"));
        hit.selection = vec!["hit.png".into(), "other.png".into()];
        let film = menu_for(&hit);
        assert_eq!(
            actions(film.upcast_ref()),
            [
                "win.view-target",
                "win.edit-target",
                "win.compare-selected",
                "win.copy-image",
                "win.open-with",
                "win.show-in-files",
                "win.copy-path",
                "win.filmstrip"
            ]
        );
        assert_eq!(
            attr(&film.item_link(0, "section").unwrap(), 2, "accel"),
            "p"
        );
        let mut t = target(TargetKind::Pane(1));
        t.route = Route::Comparison;
        let menu = menu_for(&t);
        assert_eq!(
            actions(&menu.item_link(0, "section").unwrap()),
            ["win.fit", "win.actual", "win.zoom-out", "win.zoom-in"]
        );
        let overlay = menu
            .item_link(2, "section")
            .unwrap()
            .item_link(0, "submenu")
            .unwrap();
        assert_eq!(attr(&overlay, 0, "action"), "win.compare-overlay-off");
        assert_eq!(attr(&overlay, 1, "target"), "b-over-a");
        assert!(actions(menu.upcast_ref())
            .iter()
            .any(|a| a == "win.copy-image"));
        for count in 3..=4 {
            t.panes = count;
            t.kind = TargetKind::Pane(count - 1);
            let menu = menu_for(&t);
            assert!(!actions(menu.upcast_ref())
                .iter()
                .any(|a| a == "win.compare-overlay"));
            assert_eq!(
                attr(&menu.item_link(3, "section").unwrap(), 0, "label"),
                if count == 3 {
                    "Remove Pane C"
                } else {
                    "Remove Pane D"
                }
            );
        }
    }

    #[test]
    fn context_keys_reject_extra_modifiers() {
        use gdk::ModifierType as M;
        assert!(context_key(gdk::Key::Menu, M::empty()));
        assert!(context_key(gdk::Key::F10, M::SHIFT_MASK));
        assert!(!context_key(gdk::Key::F10, M::empty()));
        assert!(!context_key(gdk::Key::Menu, M::SHIFT_MASK));
        for modifier in [M::CONTROL_MASK, M::ALT_MASK, M::SUPER_MASK, M::META_MASK] {
            assert!(!context_key(gdk::Key::Menu, modifier));
            assert!(!context_key(gdk::Key::F10, M::SHIFT_MASK | modifier));
        }
    }

    #[test]
    fn fullscreen_pane_omits_grid_commands() {
        let mut pane = target(TargetKind::Pane(0));
        pane.route = Route::Comparison;
        pane.fullscreen = true;
        let commands = actions(menu_for(&pane).upcast_ref());
        for id in [
            "win.remove-pane",
            "win.compare-overlay",
            "win.compare-linked",
            "win.compare-align-centers",
        ] {
            assert!(!commands.iter().any(|name| name == id));
        }
        assert!(commands.iter().any(|name| name == "win.fullscreen"));
    }

    #[test]
    fn dismissed_invocations_cannot_publish_preflight_results() {
        let menu = ContextMenu::default();
        menu.serial.set(1);
        menu.target.replace(Some(target(TargetKind::Folder)));
        assert!(menu.current(1));
        menu.clear();
        assert!(!menu.current(1));
        menu.serial.set(2);
        menu.target.replace(Some(target(TargetKind::Folder)));
        assert!(!menu.current(1));
        assert!(menu.current(2));
    }

    #[test]
    fn menus_are_lazy_and_quick_strips_are_symbolic() {
        let state = ContextMenu::default();
        assert!(state.popup.borrow().is_none() && !state.is_open());
        for (route, actions) in [
            (
                Route::Viewer,
                [
                    "win.fit",
                    "win.actual",
                    "win.quick-rotate-ccw",
                    "win.quick-rotate-cw",
                ],
            ),
            (
                Route::Edit,
                ["win.fit", "win.actual", "win.zoom-out", "win.zoom-in"],
            ),
        ] {
            let menu = model(route);
            assert_eq!(
                attr(menu.upcast_ref(), 0, "display-hint"),
                "horizontal-buttons"
            );
            let strip = menu.item_link(0, "section").unwrap();
            assert_eq!(strip.n_items(), 4);
            for (i, action) in actions.into_iter().enumerate() {
                let i = i as i32;
                assert_eq!(attr(&strip, i, "action"), action);
                assert!(!attr(&strip, i, "label").is_empty());
                let icon = strip.item_attribute_value(i, "verb-icon", None).unwrap();
                let themed = gio::Icon::deserialize(&icon)
                    .and_downcast::<gio::ThemedIcon>()
                    .unwrap();
                assert!(themed.names()[0].ends_with("-symbolic"));
            }
        }
    }

    #[test]
    fn menus_use_registered_actions_and_distinct_viewer_edit_sections() {
        fn check(menu: &gio::MenuModel) {
            for i in 0..menu.n_items() {
                if let Some(children) = menu
                    .item_link(i, "section")
                    .or_else(|| menu.item_link(i, "submenu"))
                {
                    check(&children);
                } else {
                    let action = attr(menu, i, "action");
                    let id = action.strip_prefix("win.").unwrap();
                    assert!(
                        INVENTORY
                            .iter()
                            .any(|a| a.id == id && a.unavailable.is_none())
                            || QUICK.contains(&id)
                            || FILE.contains(&id)
                            || id == "reference-mode",
                        "{id}"
                    );
                }
            }
        }
        let viewer = model(Route::Viewer);
        let sourced_viewer = context_model(
            &ContextTarget {
                listing: None,
                edited: false,
                reference_ready: true,
                tab: Some(1),
                selection: Vec::new(),
                favorite: None,
                fullscreen: false,
                panes: 0,
                path: Some("photo.png".into()),
                route: Route::Viewer,
                kind: TargetKind::Canvas,
            },
            |a| a.keys.first().map(|k| (*k).to_string()),
        );
        let edit = model(Route::Edit);
        check(viewer.upcast_ref());
        check(sourced_viewer.upcast_ref());
        check(edit.upcast_ref());
        assert_eq!(viewer.n_items(), 3);
        assert!(!actions(viewer.upcast_ref())
            .iter()
            .any(|a| a == "win.open-with" || a == "win.trash-file" || a == "win.rename-file"));
        assert_eq!(sourced_viewer.n_items(), 4);
        assert!(actions(sourced_viewer.upcast_ref())
            .iter()
            .any(|a| a == "win.copy-image"));
        assert!(actions(sourced_viewer.upcast_ref())
            .iter()
            .any(|a| a == "win.trash-file"));
        assert!(!actions(sourced_viewer.upcast_ref())
            .iter()
            .any(|a| a == "win.rename-file"));
        assert_eq!(edit.n_items(), 4);
        let tools = viewer.item_link(1, "section").unwrap();
        assert_eq!(attr(&tools, 0, "action"), "win.edit-image");
        assert_eq!(attr(&tools, 0, "accel"), "e");
        assert_eq!(attr(&tools, 1, "accel"), "c");
        let history = edit.item_link(1, "section").unwrap();
        assert_eq!(attr(&history, 0, "action"), "win.undo");
        let exit = edit.item_link(3, "section").unwrap();
        assert_eq!(attr(&exit, 0, "action"), "win.viewer");
    }

    #[test]
    fn later_path_copy_supersedes_an_unfinished_image_copy() {
        let menu = ContextMenu::default();
        let image = menu.next_clipboard_write();
        assert!(menu.current_clipboard_write(image));
        let path = menu.next_clipboard_write();
        assert!(!menu.current_clipboard_write(image));
        assert!(menu.current_clipboard_write(path));
    }

    #[test]
    fn multiple_paths_cannot_inject_clipboard_lines() {
        for name in ["evil\rphoto", "evil\nphoto"] {
            assert!(copy_paths(&["a".into(), name.into()]).is_err());
        }
        assert_eq!(
            copy_paths(&["/one".into(), "/two".into()]).unwrap(),
            "/one\n/two"
        );
    }

    #[test]
    fn edited_viewer_identifies_original_file_operations() {
        let mut t = target(TargetKind::Canvas);
        t.route = Route::Viewer;
        t.edited = true;
        let menu = menu_for(&t);
        let files = menu.item_link(2, "section").unwrap();
        let trash = menu.item_link(3, "section").unwrap();
        for (i, label) in [
            "Open Original With…",
            "Show Original in File Manager",
            "Copy Original File Path",
        ]
        .iter()
        .enumerate()
        {
            assert_eq!(attr(&files, i as i32 + 3, "label"), *label);
        }
        assert_eq!(attr(&trash, 0, "label"), "Move Original File to Trash…");
    }

    #[test]
    fn rendering_reference_keeps_off_independent() {
        let menu = reference_menu(false, false);
        assert_eq!(attr(menu.upcast_ref(), 0, "action"), "win.reference-off");
        assert!(attr(menu.upcast_ref(), 1, "label").contains("rendering"));
        for i in 2..5 {
            assert_eq!(attr(menu.upcast_ref(), i, "action"), "win.reference-mode");
        }
    }

    #[test]
    fn grip_and_edit_share_reference_radio_targets() {
        for (grip, targets) in [
            (true, &["vertical", "horizontal"][..]),
            (false, &["off", "vertical", "horizontal", "before"][..]),
        ] {
            let menu = reference_menu(grip, true);
            assert_eq!(menu.n_items() as usize, targets.len());
            for (index, expected) in targets.iter().enumerate() {
                assert_eq!(
                    attr(menu.upcast_ref(), index as i32, "action"),
                    "win.reference-mode"
                );
                assert_eq!(attr(menu.upcast_ref(), index as i32, "target"), *expected);
            }
        }
    }
}
