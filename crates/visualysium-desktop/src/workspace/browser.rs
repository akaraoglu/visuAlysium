use super::*;
use crate::browser::{self, Entry, Sort};
use crate::icons::{self, Icons};
use crate::worker::{browser_worker as bw, thumbnail_worker as tw};
use std::collections::{HashMap, HashSet, VecDeque};

struct Directory {
    path: PathBuf,
    children: gio::ListStore,
    requested: Cell<bool>,
}
impl Directory {
    fn object(path: PathBuf) -> glib::BoxedAnyObject {
        glib::BoxedAnyObject::new(Self {
            path,
            children: gio::ListStore::new::<glib::BoxedAnyObject>(),
            requested: Cell::new(false),
        })
    }
}
struct Thumbnail {
    path: PathBuf,
    size: u64,
    modified: Option<std::time::SystemTime>,
    pixels: Result<(gdk::Texture, [u32; 2], String), String>,
    revealed: Cell<bool>,
}
type FileSignature = (PathBuf, u64, Option<std::time::SystemTime>);

const SORT_KEYS: [Sort; 4] = [Sort::Name, Sort::Size, Sort::Type, Sort::Modified];
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Sorting {
    criterion: usize,
    descending: bool,
}
impl Sorting {
    fn commit(mut self, row: usize) -> Self {
        if row < SORT_KEYS.len() {
            self.criterion = row;
        } else {
            self.descending = row == 5;
        }
        self
    }
}

const GRID_WIDTHS: [i32; 7] = [320, 272, 224, 176, 144, 112, 96];
#[derive(Clone, Copy)]
struct BrowserZoom {
    rung: usize,
    last_grid: usize,
}
impl Default for BrowserZoom {
    fn default() -> Self {
        Self {
            rung: 4,
            last_grid: 4,
        }
    }
}
impl BrowserZoom {
    fn step(&mut self, by: isize) {
        self.rung = self.rung.saturating_add_signed(by).min(8);
        if self.rung < GRID_WIDTHS.len() {
            self.last_grid = self.rung;
        }
    }
    fn select_mode(&mut self, mode: u32) {
        self.rung = match mode {
            0 => self.last_grid,
            1 => 7,
            _ => 8,
        };
    }
    fn mode(self) -> u32 {
        self.rung.saturating_sub(6) as u32
    }
    fn grid_width(self) -> i32 {
        GRID_WIDTHS[self.last_grid]
    }
}

#[derive(Clone, Copy, Default)]
struct SmoothZoom {
    remainder: f64,
    direction: isize,
    pending: bool,
    last_input: Option<Instant>,
    last_step: Option<Instant>,
}
impl SmoothZoom {
    fn input(&mut self, units: f64, now: Instant) {
        self.expire(now);
        let direction = if units > 0. { 1 } else { -1 };
        if direction != self.direction {
            self.remainder = 0.;
            self.pending = false;
            self.direction = direction;
        }
        self.last_input = Some(now);
        self.remainder += units.abs();
        if self.remainder >= 1. {
            self.pending = true;
            self.remainder %= 1.;
        }
    }
    fn expire(&mut self, now: Instant) {
        if self
            .last_input
            .is_some_and(|last| now - last >= Duration::from_millis(180))
        {
            *self = Self::default();
        }
    }
    fn take_step(&mut self, now: Instant) -> Option<isize> {
        self.expire(now);
        if !self.pending
            || self
                .last_step
                .is_some_and(|last| now - last < Duration::from_millis(80))
        {
            return None;
        }
        self.pending = false;
        self.last_step = Some(now);
        Some(self.direction)
    }
}

#[derive(Default)]
struct LocationHistory {
    entries: Vec<Visit>,
    cursor: usize,
}
struct Visit {
    path: PathBuf,
    selection: Vec<PathBuf>,
    primary: Option<PathBuf>,
    anchor: Option<PathBuf>,
}
fn pictures_default(special: Option<PathBuf>, home: PathBuf) -> Option<PathBuf> {
    special
        .into_iter()
        .chain([home.join("Pictures"), home])
        .find(|path| std::fs::read_dir(path).is_ok())
}

fn browse_default() -> Option<PathBuf> {
    pictures_default(
        glib::user_special_dir(glib::UserDirectory::Pictures),
        glib::home_dir(),
    )
}

fn file_icon(entry: &Entry) -> &'static [&'static str] {
    if entry.directory {
        icons::FOLDER
    } else if browser::image_candidate(entry) {
        icons::IMAGE
    } else if matches!(entry.kind.as_str(), "TXT" | "MD" | "CSV") {
        icons::TEXT
    } else {
        icons::FILE
    }
}

fn mark_current(widget: &gtk::Widget, path: &std::path::Path, current: Option<&std::path::Path>) {
    let active = current == Some(path);
    if active {
        widget.add_css_class("current-folder");
    } else {
        widget.remove_css_class("current-folder");
    }
    widget.update_state(&[gtk::accessible::State::Selected(Some(active))]);
}

fn breadcrumb_parts(path: &std::path::Path) -> Vec<PathBuf> {
    path.ancestors()
        .filter(|part| !part.as_os_str().is_empty())
        .map(PathBuf::from)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect()
}

fn crumb_visibility(widths: &[i32], available: i32) -> (usize, usize) {
    if widths.iter().sum::<i32>() <= available || widths.len() < 2 {
        return (widths.len(), widths.len());
    }
    let current = widths.len() - 1;
    let keep_root = widths.len() > 2 && widths[0] + widths[current].min(44) + 44 <= available;
    (usize::from(keep_root), current)
}
impl LocationHistory {
    fn target(&self, offset: isize) -> Option<usize> {
        self.cursor
            .checked_add_signed(offset)
            .filter(|index| *index < self.entries.len())
    }
    fn confirm(&mut self, path: PathBuf, target: Option<usize>) {
        if let Some(index) = target.filter(|index| self.entries[*index].path == path) {
            self.cursor = index;
        } else if self
            .entries
            .get(self.cursor)
            .is_none_or(|visit| visit.path != path)
        {
            self.entries.truncate(self.cursor + 1);
            self.cursor = self.entries.len();
            self.entries.push(Visit {
                path,
                selection: Vec::new(),
                primary: None,
                anchor: None,
            });
        }
    }
}

fn signature(entry: &Entry) -> FileSignature {
    (entry.path.clone(), entry.size, entry.modified)
}
#[derive(Default)]
struct Folder {
    path: Option<PathBuf>,
    requested: Option<PathBuf>,
    history_target: Option<usize>,
    from_location_entry: bool,
    entries: std::sync::Arc<Vec<std::sync::Arc<Entry>>>,
    visible: std::sync::Arc<Vec<std::sync::Arc<Entry>>>,
    snapshot: Option<std::sync::Arc<bw::Snapshot>>,
    folder_epoch: u64,
    published_generation: u64,
    published_folder_epoch: u64,
    serial: u64,
    failed: bw::Failures,
    generation: u64,
    cancel: CancelToken,
    thumb_cancel: CancelToken,
    thumb_pending: HashSet<FileSignature>,
    cache: VecDeque<Thumbnail>,
    message: String,
}
impl Folder {
    fn retain_thumbnails(&mut self, entries: &[std::sync::Arc<Entry>], changed_folder: bool) {
        self.cache.retain(|thumbnail| {
            !changed_folder
                && lookup_entry(entries, &thumbnail.path).is_some_and(|entry| {
                    !entry.directory
                        && entry.size == thumbnail.size
                        && entry.modified == thumbnail.modified
                })
        });
    }

    fn accepts_thumbnail(&self, request: &tw::Request) -> bool {
        request.folder == self.published_folder_epoch
            && request.cancel.check().is_ok()
            && lookup_entry(&self.entries, &request.entry.path).is_some_and(|entry| {
                !entry.directory
                    && entry.size == request.entry.size
                    && entry.modified == request.entry.modified
            })
    }

    fn accepts(&self, generation: u64) -> bool {
        self.generation == generation && self.cancel.check().is_ok()
    }
}
fn lookup_entry<'entry>(
    entries: &'entry [std::sync::Arc<Entry>],
    path: &std::path::Path,
) -> Option<&'entry Entry> {
    let index = entries
        .binary_search_by(|entry| entry.path.as_path().cmp(path))
        .ok()?;
    Some(entries[index].as_ref())
}
// GTK models are built offscreen. All indexing is complete before publication.
struct TreeStaging {
    request: bw::Request,
    snapshot: std::sync::Arc<bw::Snapshot>,
    object: glib::BoxedAnyObject,
    at: usize,
}
impl TreeStaging {
    /// One path comparison/mutation; the caller bounds each GTK slice.
    fn advance(&mut self, retired: &mut VecDeque<glib::BoxedAnyObject>) -> bool {
        let children = self.object.borrow::<Directory>().children.clone();
        let child = children
            .item(self.at as u32)
            .and_downcast::<glib::BoxedAnyObject>();
        match (self.snapshot.entries.get(self.at), child) {
            (Some(entry), Some(child)) if child.borrow::<Directory>().path == entry.path => {
                self.at += 1;
            }
            (entry, Some(child)) => {
                // Current children and the worker snapshot are sorted. A child
                // later in the new snapshot stays in place behind this insertion.
                let later = self
                    .snapshot
                    .positions
                    .get(&child.borrow::<Directory>().path)
                    .is_some_and(|at| *at as usize > self.at);
                if let Some(entry) = entry.filter(|_| later) {
                    children.insert(self.at as u32, &Directory::object(entry.path.clone()));
                    self.at += 1;
                } else {
                    // Hold the removed subtree for incremental retirement.
                    retired.push_back(child);
                    children.remove(self.at as u32);
                }
            }
            (Some(entry), None) => {
                children.append(&Directory::object(entry.path.clone()));
                self.at += 1;
            }
            (None, None) => return true,
        }
        self.at == self.snapshot.entries.len() && self.at == children.n_items() as usize
    }
}
struct Staging {
    request: bw::Request,
    snapshot: std::sync::Arc<bw::Snapshot>,
    strings: gtk::StringList,
    film_strings: gtk::StringList,
    at: usize,
    selection_epoch: u64,
    selected: gtk::Bitset,
    selection_source: Option<std::sync::Arc<bw::Snapshot>>,
    selected_at: usize,
    bits: gtk::Bitset,
}
pub(super) struct Browser {
    pub root: gtk::Box,
    pub location: gtk::Entry,
    breadcrumbs: gtk::Box,
    crumb_viewport: gtk::ScrolledWindow,
    crumb_segments: gtk::Box,
    edit_location: gtk::Button,
    location_error: gtk::Label,
    path_control: gtk::Stack,
    history: RefCell<LocationHistory>,
    failed_location: RefCell<Option<(PathBuf, Option<usize>)>>,
    retry_folder: gtk::Button,
    open_folder: gtk::Button,
    sidebar_entered: Cell<bool>,
    default_seeded: Cell<bool>,
    crumb_width: Cell<i32>,
    places: gtk::Box,
    icons: Rc<Icons>,
    icon_theme_handler: RefCell<Option<(gtk::IconTheme, glib::SignalHandlerId)>>,
    place_buttons: RefCell<Vec<(PathBuf, gtk::Button)>>,
    nav_toggle: gtk::Button,
    pub grid: gtk::GridView,
    rows: gtk::ListView,
    show: gtk::SingleSelection,
    details_header: gtk::Box,
    details_scroll: gtk::ScrolledWindow,
    detail_columns: [gtk::SizeGroup; 4],
    detail_font_serial: Cell<Option<u32>>,
    sort_menu: gtk::MenuButton,
    sort_buttons: [gtk::ToggleButton; 6],
    pub selection: gtk::MultiSelection,
    pub filmstrip: gtk::ScrolledWindow,
    film_selection: gtk::MultiSelection,
    preview_pane: gtk::Paned,
    preview_allocation: Cell<(i32, i32, i32)>,
    preview_user_size: Cell<bool>,
    staging: RefCell<Option<Staging>>,
    retired: RefCell<VecDeque<gtk::StringList>>,
    retired_directories: RefCell<VecDeque<glib::BoxedAnyObject>>,
    selection_epoch: Cell<u64>,
    search: gtk::SearchEntry,
    sorting: Cell<Sorting>,
    zoom: Cell<BrowserZoom>,
    smooth: Cell<SmoothZoom>,
    nav: gtk::Revealer,
    navigation_pane: gtk::Paned,
    navigation_default: Cell<i32>,
    metadata: gtk::Label,
    metadata_name: gtk::Label,
    location_row: gtk::Box,
    toolbar: gtk::Box,
    metadata_preview: gtk::Picture,
    selection_count: gtk::Label,
    selection_tools: gtk::Box,
    open_selection: gtk::Button,
    scroll: gtk::ScrolledWindow,
    empty: gtk::Label,
    roots: gio::ListStore,
    tree_scroll: gtk::ScrolledWindow,
    tree_selection: gtk::NoSelection,
    tree_rows: RefCell<Vec<glib::WeakRef<gtk::ListItem>>>,
    pub welcome_recents: gtk::Box,
    recents: RefCell<Vec<PathBuf>>,
    primary: RefCell<Option<PathBuf>>,
    file_focus: RefCell<Option<(PathBuf, glib::WeakRef<gtk::Widget>)>>,
    file_rows: RefCell<Vec<glib::WeakRef<gtk::ListItem>>>,
    recent_write_failed: Cell<bool>,
    state: RefCell<Folder>,
    tiles: RefCell<Vec<glib::WeakRef<gtk::ListItem>>>,
    tree_requests: RefCell<HashMap<u64, glib::BoxedAnyObject>>,
    tree_serial: Cell<u64>,
    tree_staging: RefCell<Option<TreeStaging>>,
    changing: Cell<bool>,
    pub filmstrip_requested: Cell<bool>,
    pub filmstrip_touched: Cell<bool>,
}

fn browser_menu(label: &str, content: &impl IsA<gtk::Widget>) -> gtk::MenuButton {
    let button = gtk::MenuButton::builder().label(label).build();
    let popover = gtk::Popover::new();
    popover.set_autohide(true);
    popover.set_halign(gtk::Align::End);
    popover.set_child(Some(content));
    button.set_popover(Some(&popover));
    button
}

const DETAIL_HEADINGS: [&str; 4] = ["Name", "Type", "Size", "Modified"];
const DETAIL_SAMPLES: [&str; 4] = [
    "photograph.png",
    "WebP Image",
    "999.9 MiB",
    "2000-12-28 23:59",
];
const DETAIL_MINIMA: [i32; 4] = [120, 80, 96, 156];

fn file_columns(container: &gtk::Box, groups: Option<&[gtk::SizeGroup; 4]>, header: bool) {
    let name_cell = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    name_cell.set_hexpand(true);
    let icon = gtk::Image::new();
    icon.set_pixel_size(20);
    icon.set_width_request(20);
    name_cell.append(&icon);
    let name = gtk::Label::new(header.then_some(DETAIL_HEADINGS[0]));
    name.set_xalign(0.);
    name.set_hexpand(true);
    name.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    name_cell.append(&name);
    container.append(&name_cell);
    let Some(groups) = groups else { return };
    groups[0].add_widget(&name_cell);
    name_cell.set_width_request(DETAIL_MINIMA[0]);
    for index in 1..4 {
        let label = gtk::Label::new(header.then_some(DETAIL_HEADINGS[index]));
        label.set_width_chars(1);
        label.set_max_width_chars(1);
        label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        label.set_xalign(if index == 2 { 1. } else { 0. });
        label.set_width_request(DETAIL_MINIMA[index]);
        groups[index].add_widget(&label);
        container.append(&label);
    }
}

impl Browser {
    pub fn new() -> Self {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let location_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        location_row.add_css_class("browser-location");
        let commands = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        let nav_toggle = gtk::Button::from_icon_name("sidebar-show-symbolic");
        nav_toggle.set_action_name(Some("win.browser-nav"));
        nav_toggle.set_tooltip_text(Some("Show / hide folders"));
        commands.append(&nav_toggle);
        location_row.append(&commands);
        for (id, icon, tip) in [
            ("folder-back", "go-previous-symbolic", "Back"),
            ("folder-forward", "go-next-symbolic", "Forward"),
            ("folder-up", "go-up-symbolic", "Parent folder"),
            ("folder-refresh", "view-refresh-symbolic", "Refresh folder"),
        ] {
            let b = gtk::Button::from_icon_name(icon);
            b.set_action_name(Some(&format!("win.{id}")));
            b.set_tooltip_text(Some(tip));
            commands.append(&b);
        }
        let location = gtk::Entry::new();
        location.set_hexpand(true);
        location.set_width_chars(0);
        location.set_placeholder_text(Some("Open Folder or enter a local path"));
        location.update_property(&[gtk::accessible::Property::Label("Folder location")]);
        location.set_widget_name("browser-location");
        let breadcrumbs = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        breadcrumbs.set_widget_name("browser-breadcrumbs");
        let crumb_segments = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        let crumb_viewport = gtk::ScrolledWindow::builder()
            .hexpand(true)
            .hscrollbar_policy(gtk::PolicyType::External)
            .vscrollbar_policy(gtk::PolicyType::Never)
            .kinetic_scrolling(false)
            .propagate_natural_width(false)
            .child(&crumb_segments)
            .build();
        breadcrumbs.append(&crumb_viewport);
        let edit_location = gtk::Button::from_icon_name("document-edit-symbolic");
        edit_location.set_tooltip_text(Some("Edit folder location (Ctrl+L)"));
        edit_location.set_action_name(Some("win.location"));
        breadcrumbs.append(&edit_location);
        let path_control = gtk::Stack::new();
        path_control.set_hexpand(true);
        path_control.set_hhomogeneous(false);
        path_control.add_named(&breadcrumbs, Some("breadcrumbs"));
        path_control.add_named(&location, Some("entry"));
        location_row.append(&path_control);
        root.append(&location_row);
        let location_error = gtk::Label::new(None);
        location_error.add_css_class("error");
        location_error.set_wrap(true);
        location_error.set_visible(false);
        root.append(&location_error);
        let search = gtk::SearchEntry::new();
        search.set_widget_name("browser-search");
        search.set_hexpand(true);
        search.set_width_chars(0);
        search.set_placeholder_text(Some("Filter filenames"));
        let sort_tools = gtk::Box::new(gtk::Orientation::Vertical, 4);
        sort_tools.add_css_class("browser-tools");
        let sort_buttons = [
            "Name",
            "Size",
            "Type",
            "Modified",
            "Ascending",
            "Descending",
        ]
        .map(|label| {
            let button = gtk::ToggleButton::with_label(label);
            sort_tools.append(&button);
            button
        });
        sort_buttons[0].set_active(true);
        sort_buttons[4].set_active(true);
        let sort_menu = browser_menu("Sort By", &sort_tools);
        sort_menu.set_widget_name("browser-sort-menu");
        let show =
            gtk::SingleSelection::new(Some(gtk::StringList::new(&["Grid", "List", "Details"])));
        let toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        toolbar.add_css_class("browser-tools");
        let modes = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        modes.set_widget_name("browser-view-modes");
        modes.add_css_class("linked");
        let mut group: Option<gtk::ToggleButton> = None;
        for (mode, label) in ["Grid", "List", "Details"].into_iter().enumerate() {
            let mode = mode as u32;
            let button = gtk::ToggleButton::with_label(label);
            button.set_group(group.as_ref());
            if group.is_none() {
                group = Some(button.clone());
            }
            button.set_active(show.selected() == mode);
            let weak = show.downgrade();
            button.connect_toggled(move |button| {
                if button.is_active() {
                    if let Some(show) = weak.upgrade() {
                        show.set_selected(mode);
                    }
                }
            });
            let weak = button.downgrade();
            show.connect_selected_notify(move |show| {
                if show.selected() == mode {
                    if let Some(button) = weak.upgrade() {
                        button.set_active(true);
                    }
                }
            });
            modes.append(&button);
        }
        let view_commands = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        view_commands.append(&modes);
        view_commands.append(&sort_menu);
        toolbar.append(&view_commands);
        toolbar.append(&search);
        root.append(&toolbar);
        let main = gtk::Paned::new(gtk::Orientation::Horizontal);
        main.set_resize_start_child(false);
        main.set_resize_end_child(true);
        main.set_shrink_start_child(true);
        main.set_shrink_end_child(true);
        main.set_position(280);
        main.set_vexpand(true);
        let nav = gtk::Revealer::new();
        nav.set_reveal_child(true);
        let nav_content = gtk::Box::new(gtk::Orientation::Vertical, 8);
        nav_content.add_css_class("browser-navigation");
        nav_content.set_width_request(0);
        nav.set_hexpand(false);
        let heading = gtk::Label::new(Some("Places"));
        heading.add_css_class("heading");
        heading.set_xalign(0.);
        nav_content.append(&heading);
        let places = gtk::Box::new(gtk::Orientation::Vertical, 0);
        places.set_widget_name("browser-places");
        let places_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .margin_bottom(4)
            .child(&places)
            .build();
        nav_content.append(&places_scroll);
        let label = gtk::Label::new(Some("Folders"));
        label.add_css_class("heading");
        label.set_xalign(0.);
        nav_content.append(&label);
        let tree_scroll = gtk::ScrolledWindow::builder()
            .vexpand(true)
            .hscrollbar_policy(gtk::PolicyType::Automatic)
            .min_content_height(64)
            .build();
        nav_content.append(&tree_scroll);
        let preview_pane = gtk::Paned::new(gtk::Orientation::Vertical);
        preview_pane.set_widget_name("browser-tree-preview");
        preview_pane.set_resize_start_child(true);
        preview_pane.set_resize_end_child(false);
        preview_pane.set_shrink_start_child(true);
        preview_pane.set_shrink_end_child(true);
        preview_pane.set_start_child(Some(&nav_content));
        nav.set_child(Some(&preview_pane));
        main.set_start_child(Some(&nav));
        let strings = gtk::StringList::new(&[]);
        let selection = gtk::MultiSelection::new(Some(strings.clone()));
        let grid = gtk::GridView::new(Some(selection.clone()), None::<gtk::ListItemFactory>);
        grid.set_min_columns(1);
        grid.set_max_columns(30);
        grid.set_enable_rubberband(true);
        grid.set_single_click_activate(false);
        grid.set_widget_name("browser-grid");
        grid.update_property(&[gtk::accessible::Property::Label(
            "Folders and files · activate to open, select images to compare",
        )]);
        let rows = gtk::ListView::new(Some(selection.clone()), None::<gtk::ListItemFactory>);
        rows.set_enable_rubberband(true);
        rows.set_widget_name("browser-rows");
        rows.add_css_class("browser-rows");
        rows.update_property(&[gtk::accessible::Property::Label("Folders and files")]);
        let scroll = gtk::ScrolledWindow::builder()
            .hexpand(true)
            .vexpand(true)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&grid)
            .build();
        let center = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let empty = gtk::Label::new(Some("Choose a folder to browse"));
        empty.set_wrap(true);
        empty.add_css_class("browser-state");
        center.append(&empty);
        let retry_folder = gtk::Button::with_label("Retry");
        retry_folder.set_visible(false);
        let open_folder = gtk::Button::with_label("Open Folder…");
        open_folder.set_action_name(Some("win.open-folder"));
        let recovery = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        recovery.set_halign(gtk::Align::Center);
        recovery.append(&retry_folder);
        recovery.append(&open_folder);
        center.append(&recovery);
        let detail_columns =
            std::array::from_fn(|_| gtk::SizeGroup::new(gtk::SizeGroupMode::Horizontal));
        let details_header = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        details_header.add_css_class("browser-details-header");
        details_header.set_visible(false);
        file_columns(&details_header, Some(&detail_columns), true);
        let grid_overlay = gtk::Overlay::new();
        grid_overlay.set_child(Some(&scroll));
        let listing = gtk::Box::new(gtk::Orientation::Vertical, 0);
        listing.append(&details_header);
        listing.append(&grid_overlay);
        let details_scroll = gtk::ScrolledWindow::builder()
            .vexpand(true)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vscrollbar_policy(gtk::PolicyType::Never)
            .overlay_scrolling(false)
            .child(&listing)
            .build();
        center.append(&details_scroll);
        grid.add_css_class("photo-grid");
        let selection_tools = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        selection_tools.add_css_class("selection-bar");
        selection_tools.set_widget_name("browser-selection-actions");
        selection_tools.set_halign(gtk::Align::Fill);
        selection_tools.set_valign(gtk::Align::End);
        selection_tools.set_visible(false);

        let selection_count = gtk::Label::new(None);
        selection_tools.append(&selection_count);
        let open_selection = gtk::Button::with_label("Open selected");
        open_selection.set_action_name(Some("win.open-selected"));
        open_selection.set_tooltip_text(Some("Open the primary selected photo"));
        open_selection.update_property(&[gtk::accessible::Property::Label("Open selected")]);
        selection_tools.append(&open_selection);
        let compare = gtk::Button::with_label("Compare (P)");
        compare.set_action_name(Some("win.compare-selected"));
        compare.set_tooltip_text(Some("Select 2–4 files to compare"));
        selection_tools.append(&compare);
        center.append(&selection_tools);
        let metadata = gtk::Label::new(Some("Select a file to preview."));
        metadata.set_xalign(0.);
        metadata.set_yalign(0.);
        metadata.set_wrap(true);
        metadata.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        metadata.set_selectable(true);
        metadata.add_css_class("browser-metadata");
        metadata.set_width_chars(1);
        metadata.set_max_width_chars(28);
        metadata.set_widget_name("browser-preview-facts");
        let metadata_content = gtk::Box::new(gtk::Orientation::Vertical, 8);
        metadata_content.add_css_class("browser-preview");
        let metadata_preview = gtk::Picture::new();
        metadata_preview.set_content_fit(gtk::ContentFit::ScaleDown);
        metadata_preview.set_can_shrink(true);
        metadata_preview.set_size_request(-1, 170);
        metadata_preview.set_widget_name("browser-selected-preview");
        metadata_preview.set_focusable(true);
        let metadata_name = gtk::Label::new(None);
        metadata_name.add_css_class("heading");
        metadata_name.set_xalign(0.);
        metadata_name.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        metadata_name.set_width_chars(1);
        metadata_name.set_max_width_chars(28);
        metadata_name.set_widget_name("browser-preview-name");
        metadata_content.append(&metadata_name);
        metadata_content.append(&metadata_preview);
        metadata_content.append(&metadata);
        let metadata_scroll = gtk::ScrolledWindow::builder()
            .child(&metadata_content)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .build();
        metadata_scroll.set_widget_name("browser-preview-panel");
        preview_pane.set_end_child(Some(&metadata_scroll));
        main.set_end_child(Some(&center));
        root.append(&main);
        let filmstrip = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Automatic)
            .vscrollbar_policy(gtk::PolicyType::Never)
            .height_request(88)
            .visible(false)
            .build();
        Self {
            root,
            location,
            breadcrumbs,
            crumb_viewport,
            crumb_segments,
            edit_location,
            location_error,
            path_control,
            history: RefCell::default(),
            failed_location: RefCell::default(),
            retry_folder,
            open_folder,
            sidebar_entered: Cell::default(),
            default_seeded: Cell::default(),
            crumb_width: Cell::new(-1),
            places,
            icons: Rc::default(),
            icon_theme_handler: RefCell::new(None),
            place_buttons: RefCell::default(),
            nav_toggle,
            grid,
            rows,
            show,
            details_header,
            details_scroll,
            detail_columns,
            detail_font_serial: Cell::new(None),
            sort_menu,
            sort_buttons,
            selection,
            filmstrip,
            staging: RefCell::new(None),
            retired: RefCell::new(VecDeque::new()),
            retired_directories: RefCell::new(VecDeque::new()),
            selection_epoch: Cell::new(0),
            search,
            sorting: Cell::default(),
            zoom: Cell::default(),
            smooth: Cell::default(),
            nav,
            navigation_pane: main,
            navigation_default: Cell::new(280),
            preview_pane,
            preview_allocation: Cell::new((0, 0, 0)),
            preview_user_size: Cell::new(false),
            film_selection: gtk::MultiSelection::new(None::<gtk::StringList>),
            metadata,
            metadata_name,
            metadata_preview,
            location_row,
            toolbar,
            selection_count,
            selection_tools,
            open_selection,
            scroll,
            empty,
            roots: gio::ListStore::new::<glib::BoxedAnyObject>(),
            tree_scroll,
            tree_selection: gtk::NoSelection::new(None::<gio::ListStore>),
            tree_rows: RefCell::default(),
            welcome_recents: gtk::Box::new(gtk::Orientation::Vertical, 4),
            recents: RefCell::new(load_recent_locations(&recent_locations_file())),
            primary: RefCell::new(None),
            file_focus: RefCell::new(None),
            file_rows: RefCell::new(Vec::new()),
            recent_write_failed: Cell::new(false),
            state: RefCell::new(Folder::default()),
            tiles: RefCell::new(vec![]),
            tree_requests: RefCell::new(HashMap::new()),
            tree_serial: Cell::new(0),
            tree_staging: RefCell::new(None),
            changing: Cell::new(false),
            filmstrip_requested: Cell::new(false),
            filmstrip_touched: Cell::new(false),
        }
    }
    pub fn comparison_candidates(&self) -> Vec<PathBuf> {
        self.state
            .borrow()
            .visible
            .iter()
            .filter(|entry| browser::image_candidate(entry))
            .map(|entry| entry.path.clone())
            .collect()
    }
    pub fn selected(&self) -> Vec<PathBuf> {
        let state = self.state.borrow();
        let bits = self.selection.selection();
        (0..bits.size())
            .filter_map(|i| {
                state
                    .visible
                    .get(bits.nth(i as u32) as usize)
                    .map(|e| e.path.clone())
            })
            .collect()
    }

    pub fn selected_images(&self) -> Vec<PathBuf> {
        let state = self.state.borrow();
        let bits = self.selection.selection();
        (0..bits.size())
            .filter_map(|i| state.visible.get(bits.nth(i as u32) as usize))
            .filter(|entry| browser::image_candidate(entry))
            .map(|entry| entry.path.clone())
            .collect()
    }

    pub(super) fn primary_photo(&self) -> Option<PathBuf> {
        let state = self.state.borrow();
        let bits = self.selection.selection();
        let primary = self.primary.borrow();
        let entries = || {
            (0..bits.size()).filter_map(|index| state.visible.get(bits.nth(index as u32) as usize))
        };
        entries()
            .find(|entry| Some(&entry.path) == primary.as_ref())
            .or_else(|| entries().next())
            .filter(|entry| browser::image_candidate(entry))
            .map(|entry| entry.path.clone())
    }
    fn preview_entry(&self) -> Option<std::sync::Arc<Entry>> {
        let state = self.state.borrow();
        let bits = self.selection.selection();
        (0..bits.size())
            .filter_map(|i| state.visible.get(bits.nth(i as u32) as usize))
            .find(|e| browser::image_candidate(e))
            .cloned()
    }
    fn item_entry(&self, item: &gtk::ListItem) -> Option<std::sync::Arc<Entry>> {
        let at = item
            .item()?
            .downcast::<gtk::StringObject>()
            .ok()?
            .string()
            .parse::<usize>()
            .ok()?;
        self.state.borrow().visible.get(at).cloned()
    }

    pub fn status(&self) -> String {
        let state = self.state.borrow();
        format!(
            "{} items · {} selected · {}{}",
            state.visible.len(),
            self.selection.selection().size(),
            state
                .path
                .as_ref()
                .map_or_else(|| "No folder".into(), |p| p.display().to_string()),
            if state.requested.is_some() {
                " · Loading folder…"
            } else {
                ""
            }
        )
    }
    pub fn escape(&self) -> bool {
        if self.close_menus() {
            true
        } else if self.path_control.visible_child_name().as_deref() == Some("entry") {
            self.cancel_location();
            true
        } else if !self.search.text().is_empty() {
            self.search.set_text("");
            true
        } else if self.selection.selection().size() > 0 {
            self.selection.unselect_all();
            true
        } else {
            false
        }
    }
    pub(super) fn close_menus(&self) -> bool {
        let mut dismissed = false;
        let menu = &self.sort_menu;
        if menu.popover().is_some_and(|popover| popover.is_mapped()) {
            menu.popdown();
            menu.grab_focus();
            dismissed = true;
        }
        dismissed
    }
    fn files_view(&self) -> &gtk::Widget {
        if self.show.selected() == 0 {
            self.grid.upcast_ref()
        } else {
            self.rows.upcast_ref()
        }
    }
    fn scroll_to(&self, at: u32) {
        if self.show.selected() == 0 {
            self.grid.scroll_to(at, gtk::ListScrollFlags::NONE, None);
        } else {
            self.rows.scroll_to(at, gtk::ListScrollFlags::NONE, None);
        }
    }
    fn restore_location(&self) {
        self.location.set_text(
            &self
                .state
                .borrow()
                .path
                .as_ref()
                .map_or_else(String::new, |p| p.display().to_string()),
        );
    }
    pub(super) fn edit_location(&self) {
        self.close_menus();
        if self.path_control.visible_child_name().as_deref() != Some("entry") {
            self.restore_location();
            self.path_control.set_visible_child_name("entry");
        }
        self.location.grab_focus();
        self.location.select_region(0, -1);
    }
    fn cancel_location(&self) {
        let mut state = self.state.borrow_mut();
        let mut confirmed_view = None;
        if state.from_location_entry && state.requested.take().is_some() {
            state.cancel.cancel();
            state.generation = state.published_generation;
            state.folder_epoch = state.published_folder_epoch;
            state.history_target = None;
            self.empty.set_text(if state.path.is_none() {
                "Choose a folder to browse"
            } else if state.entries.is_empty() {
                "This folder is empty"
            } else {
                "No files match these filters"
            });
            self.empty.set_visible(state.visible.is_empty());
            confirmed_view = state
                .snapshot
                .as_ref()
                .map(|snapshot| snapshot.view.clone());
        }
        state.from_location_entry = false;
        drop(state);
        if let Some(view) = confirmed_view {
            self.restore_confirmed_filter(&view);
        }
        self.restore_location();
        self.location_error.set_visible(false);
        self.path_control.set_visible_child_name("breadcrumbs");
        self.edit_location.grab_focus();
    }
    fn restore_confirmed_filter(&self, view: &bw::View) {
        self.changing.set(true);
        self.search.set_text(&view.query);
        self.set_sorting(Sorting {
            criterion: SORT_KEYS
                .iter()
                .position(|sort| *sort == view.sort)
                .unwrap_or(0),
            descending: view.descending,
        });
        self.changing.set(false);
    }
    fn path_error(&self, message: &str) {
        self.location_error.set_text(message);
        self.location_error.set_visible(true);
        self.location.grab_focus();
    }
    fn set_sorting(&self, sorting: Sorting) -> bool {
        for (index, button) in self.sort_buttons.iter().enumerate() {
            button.set_active(
                index == sorting.criterion || index == 4 + usize::from(sorting.descending),
            );
        }
        self.sorting.replace(sorting) != sorting
    }
    pub(super) fn history_reason(&self, offset: isize) -> Option<String> {
        self.history
            .borrow()
            .target(offset)
            .is_none()
            .then(|| "No folder in this direction.".into())
    }
    pub fn adjacent_path(&self, path: &std::path::Path, forward: bool) -> Option<PathBuf> {
        {
            let state = self.state.borrow();
            let at = state.snapshot.as_ref()?.positions.get(path).copied()? as usize;
            if !browser::image_candidate(state.visible.get(at)?) {
                return None;
            }
            if forward {
                state.visible[at + 1..]
                    .iter()
                    .find(|e| browser::image_candidate(e))
            } else {
                state.visible[..at]
                    .iter()
                    .rev()
                    .find(|e| browser::image_candidate(e))
            }
            .map(|e| e.path.clone())
        }
    }
    fn sync_film_selection(&self) {
        self.changing.set(true);
        let bits = gtk::Bitset::new_empty();
        let state = self.state.borrow();
        let selected = self.selection.selection();
        for i in 0..selected.size() {
            if let Some(at) = state
                .visible
                .get(selected.nth(i as u32) as usize)
                .and_then(|e| state.snapshot.as_ref()?.image_positions.get(&e.path))
            {
                bits.add(*at);
            }
        }
        self.film_selection.set_selection(
            &bits,
            &gtk::Bitset::new_range(0, self.film_selection.n_items()),
        );
        self.changing.set(false);
    }
    pub fn focus_region(&self, focus: Option<gtk::Widget>, reverse: bool) {
        let regions: [gtk::Widget; 3] = [
            self.tree_scroll.clone().upcast(),
            self.files_view().clone(),
            self.metadata_preview.clone().upcast(),
        ];
        let at = regions
            .iter()
            .position(|r| focus.as_ref().is_some_and(|f| f == r || f.is_ancestor(r)))
            .unwrap_or(0);
        for offset in 1..=regions.len() {
            let next = if reverse {
                (at + regions.len() - offset % regions.len()) % regions.len()
            } else {
                (at + offset) % regions.len()
            };
            if regions[next].is_mapped()
                && (regions[next].grab_focus()
                    || regions[next].child_focus(gtk::DirectionType::TabForward))
            {
                break;
            }
        }
    }
    pub fn directory_at(&self, path: &std::path::Path) -> Option<bool> {
        let state = self.state.borrow();
        let at = state.snapshot.as_ref()?.positions.get(path)?;
        Some(state.visible.get(*at as usize)?.directory)
    }
    pub fn folder_reason(&self, up: bool) -> Option<String> {
        let state = self.state.borrow();
        match state.path.as_ref() {
            None => Some("Open a folder first.".into()),
            Some(path) if up && path.parent().is_none() => {
                Some("This is the filesystem root.".into())
            }
            _ => None,
        }
    }
}
impl Workspace {
    fn sort_details_by(self: &Rc<Self>, criterion: usize) {
        let previous = self.browser.sorting.get();
        let sorting = Sorting {
            criterion,
            descending: previous.criterion == criterion && !previous.descending,
        };
        self.browser.set_sorting(sorting);
        self.filter_browser();
    }
    fn populate_places(self: &Rc<Self>) {
        let home = glib::home_dir();
        let pictures = browse_default().filter(|path| path != &home);
        for (label, path, fallback) in [
            (
                "Pictures",
                pictures,
                &["folder-pictures", "folder", "folder-symbolic"][..],
            ),
            (
                "Home",
                Some(home),
                &["user-home", "folder", "folder-symbolic"][..],
            ),
            (
                "Desktop",
                glib::user_special_dir(glib::UserDirectory::Desktop),
                &["user-desktop", "folder", "folder-symbolic"][..],
            ),
            (
                "Downloads",
                glib::user_special_dir(glib::UserDirectory::Downloads),
                &[
                    "folder-download",
                    "folder-downloads",
                    "folder",
                    "folder-symbolic",
                ][..],
            ),
        ] {
            let Some(path) = path.filter(|path| path.is_dir()) else {
                continue;
            };
            let button = gtk::Button::new();
            let content = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let icon = gtk::Image::new();
            icon.set_pixel_size(20);
            self.browser.icons.bind(&icon, &path, fallback);
            content.append(&icon);
            content.append(&gtk::Label::new(Some(label)));
            button.set_child(Some(&content));
            button.set_tooltip_text(Some(&path.display().to_string()));
            let weak = Rc::downgrade(self);
            let destination = path.clone();
            button.connect_clicked(move |_| {
                if let Some(ui) = weak.upgrade() {
                    ui.open_folder(destination.clone());
                }
            });
            self.browser.places.append(&button);
            self.browser.place_buttons.borrow_mut().push((path, button));
        }
    }

    fn sync_folder_tree(&self) {
        let Some(path) = self.browser.state.borrow().path.clone() else {
            return;
        };
        for (place, button) in self.browser.place_buttons.borrow().iter() {
            mark_current(button.upcast_ref(), place, Some(&path));
        }
        let bound: Vec<_> = self
            .browser
            .tree_rows
            .borrow()
            .iter()
            .filter_map(glib::WeakRef::upgrade)
            .collect();
        for item in bound {
            if let (Some(expander), Some(row)) =
                (item.child(), item.item().and_downcast::<gtk::TreeListRow>())
            {
                if let Some(object) = row.item().and_downcast::<glib::BoxedAnyObject>() {
                    mark_current(&expander, &object.borrow::<Directory>().path, Some(&path));
                }
            }
        }
        let Some(tree) = self
            .browser
            .tree_selection
            .model()
            .and_downcast::<gtk::TreeListModel>()
        else {
            return;
        };
        let mut row = tree.child_row(0);
        for ancestor in breadcrumb_parts(&path).into_iter().skip(1) {
            let Some(parent) = row.take() else { break };
            parent.set_expanded(true);
            self.expand_directory(&parent);
            let Some(children) = parent.children() else {
                break;
            };
            row = (0..children.n_items()).find_map(|index| {
                let object = children
                    .item(index)
                    .and_downcast::<glib::BoxedAnyObject>()?;
                let matches = object.borrow::<Directory>().path == ancestor;
                matches.then(|| parent.child_row(index)).flatten()
            });
        }
        if let Some(row) = row {
            if let Some(list) = self
                .browser
                .tree_scroll
                .child()
                .and_downcast::<gtk::ListView>()
            {
                list.scroll_to(row.position(), gtk::ListScrollFlags::NONE, None);
            }
        }
    }

    pub(super) fn browse_pictures(self: &Rc<Self>) {
        if let Some(path) = browse_default() {
            self.open_folder(path);
        } else {
            self.set_mode("browser");
        }
    }
    pub(super) fn folder_history(&self, offset: isize) {
        let target = {
            let history = self.browser.history.borrow();
            history
                .target(offset)
                .map(|index| (history.entries[index].path.clone(), index))
        };
        if let Some((path, index)) = target {
            self.request_folder_at(path, Some(index));
        }
    }

    fn refresh_breadcrumbs(self: &Rc<Self>) {
        let width = self.browser.crumb_viewport.width();
        self.browser.crumb_width.set(width);
        let row = &self.browser.crumb_segments;
        clear_box(row);
        let Some(path) = self.browser.state.borrow().path.clone() else {
            return;
        };
        let parts = breadcrumb_parts(&path);
        let names: Vec<_> = parts
            .iter()
            .map(|part| {
                part.file_name().map_or_else(
                    || part.display().to_string(),
                    |name| name.to_string_lossy().into_owned(),
                )
            })
            .collect();
        let widths: Vec<_> = names
            .iter()
            .map(|name| (row.create_pango_layout(Some(name)).pixel_size().0 + 14).max(46) + 16)
            .collect();
        let (hidden_start, hidden_end) = crumb_visibility(&widths, width);
        for (index, (part, name)) in parts.iter().zip(&names).enumerate() {
            if index == hidden_start && hidden_start < hidden_end {
                let options = gtk::Box::new(gtk::Orientation::Vertical, 2);
                let menu = browser_menu("…", &options);
                menu.set_tooltip_text(Some("More parent folders"));
                for hidden in &parts[hidden_start..hidden_end] {
                    let button = self.crumb_button(hidden, &hidden.display().to_string(), false);
                    let weak = menu.downgrade();
                    button.connect_clicked(move |_| {
                        if let Some(menu) = weak.upgrade() {
                            menu.popdown();
                        }
                    });
                    options.append(&button);
                }
                row.append(&menu);
            }
            if (hidden_start..hidden_end).contains(&index) {
                continue;
            }
            if index > 0 {
                let chevron = gtk::Image::from_icon_name("go-next-symbolic");
                chevron.set_accessible_role(gtk::AccessibleRole::Presentation);
                row.append(&chevron);
            }
            row.append(&self.crumb_button(part, name, index + 1 == parts.len()));
        }
    }
    fn crumb_button(
        self: &Rc<Self>,
        path: &std::path::Path,
        name: &str,
        current: bool,
    ) -> gtk::Button {
        let button = gtk::Button::new();
        let label = gtk::Label::new(Some(name));
        if current {
            label.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
            button.add_css_class("active");
        }
        button.set_child(Some(&label));
        let full = path.display().to_string();
        button.set_tooltip_text(Some(&full));
        let accessible = if current {
            format!("Current folder: {full}")
        } else {
            full
        };
        button.update_property(&[gtk::accessible::Property::Label(&accessible)]);
        let weak = Rc::downgrade(self);
        let path = path.to_owned();
        button.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.request_folder(path.clone());
            }
        });
        button
    }

    fn connect_browser_zoom(self: &Rc<Self>) {
        let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::BOTH_AXES);
        scroll.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(self);
        scroll.connect_scroll(move |controller, _, dy| {
            let Some(ui) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            if !controller
                .current_event_state()
                .contains(gdk::ModifierType::CONTROL_MASK)
            {
                ui.browser.smooth.set(SmoothZoom::default());
                return glib::Propagation::Proceed;
            }
            if dy == 0. {
                return glib::Propagation::Proceed;
            }
            if controller.unit() == gdk::ScrollUnit::Wheel {
                ui.browser.smooth.set(SmoothZoom::default());
                ui.step_browser_zoom(dy.signum() as isize * (dy.abs().round() as isize).max(1));
            } else {
                let now = Instant::now();
                let mut smooth = ui.browser.smooth.get();
                smooth.input(dy / 48., now);
                ui.browser.smooth.set(smooth);
                ui.pump_smooth_zoom(now);
            }
            glib::Propagation::Stop
        });
        self.browser.scroll.add_controller(scroll);
        let motion = gtk::EventControllerMotion::new();
        let weak = Rc::downgrade(self);
        motion.connect_leave(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.browser.smooth.set(SmoothZoom::default());
            }
        });
        self.browser.scroll.add_controller(motion);
    }
    pub(super) fn reset_smooth_browser_zoom(&self) {
        self.browser.smooth.set(SmoothZoom::default());
    }
    fn pump_smooth_zoom(&self, now: Instant) {
        let mut smooth = self.browser.smooth.get();
        let step = smooth.take_step(now);
        self.browser.smooth.set(smooth);
        if let Some(step) = step {
            self.step_browser_zoom(step);
        }
    }
    fn step_browser_zoom(&self, by: isize) {
        let mut zoom = self.browser.zoom.get();
        let old_rung = zoom.rung;
        zoom.step(by);
        if zoom.rung == old_rung {
            return;
        }
        let anchor = self.browser_scroll_anchor(false);
        self.browser.zoom.set(zoom);
        if self.browser.show.selected() != zoom.mode() {
            self.browser.show.set_selected(zoom.mode());
        }
        self.paint_tiles();
        if let Some(at) = anchor.as_ref().and_then(|path| {
            self.browser
                .state
                .borrow()
                .snapshot
                .as_ref()?
                .positions
                .get(path)
                .copied()
        }) {
            self.browser.scroll_to(at);
        }
    }

    pub(super) fn connect_browser(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.window.connect_focus_widget_notify(move |window| {
            if let Some(ui) = weak.upgrade() {
                if ui.pages.visible_child_name().as_deref() != Some("browser") {
                    return;
                }
                let Some(focus) = gtk::prelude::GtkWindowExt::focus(window) else {
                    return;
                };
                let tiles = ui.browser.tiles.borrow();
                let rows = ui.browser.file_rows.borrow();
                if let Some(entry) = tiles
                    .iter()
                    .chain(rows.iter())
                    .filter_map(glib::WeakRef::upgrade)
                    .find(|item| {
                        item.child().is_some_and(|child| {
                            child.is_mapped()
                                && (focus == child
                                    || focus.is_ancestor(&child)
                                    || child.parent().as_ref() == Some(&focus))
                        })
                    })
                    .and_then(|item| ui.browser.item_entry(&item))
                {
                    ui.browser.primary.replace(Some(entry.path.clone()));
                    ui.browser
                        .file_focus
                        .replace(Some((entry.path.clone(), focus.downgrade())));
                    ui.update_actions();
                }
            }
        });
        let click = gtk::GestureClick::new();
        click.set_button(1);
        click.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(self);
        click.connect_pressed(move |_, _, _, y| {
            if let Some(ui) = weak.upgrade() {
                if (y - f64::from(ui.browser.preview_pane.position())).abs() <= 12. {
                    ui.browser.preview_user_size.set(true);
                }
            }
        });
        self.browser.preview_pane.add_controller(click);
        let weak = Rc::downgrade(self);
        self.browser.preview_pane.connect_move_handle(move |_, _| {
            if let Some(ui) = weak.upgrade() {
                ui.browser.preview_user_size.set(true);
            }
            false
        });
        let factory = self.tile_factory(false);
        self.browser.grid.set_factory(Some(&factory));
        let weak = Rc::downgrade(self);
        self.browser.rows.connect_activate(move |_, at| {
            if let Some(ui) = weak.upgrade() {
                ui.activate_browser_item(at);
            }
        });
        let weak = Rc::downgrade(self);
        self.browser.show.connect_selected_notify(move |show| {
            let Some(ui) = weak.upgrade() else { return };
            let anchor = ui.browser_scroll_anchor(false);
            let preserve_focus = gtk::prelude::GtkWindowExt::focus(&ui.window)
                .is_some_and(|widget| widget.is_ancestor(&ui.browser.scroll));
            let focused_path = preserve_focus
                .then(|| {
                    ui.browser
                        .file_focus
                        .borrow()
                        .as_ref()
                        .map(|(path, _)| path.clone())
                })
                .flatten();
            let mut zoom = ui.browser.zoom.get();
            zoom.select_mode(show.selected());
            ui.browser.zoom.set(zoom);
            let details = show.selected() == 2;
            if show.selected() != 0 {
                ui.browser
                    .rows
                    .set_factory(Some(&ui.browser_row_factory(details)));
            }
            ui.browser.scroll.set_child(Some(ui.browser.files_view()));
            ui.browser.details_header.set_visible(details);
            ui.browser.details_scroll.set_policy(
                if details {
                    gtk::PolicyType::Automatic
                } else {
                    gtk::PolicyType::Never
                },
                gtk::PolicyType::Never,
            );
            if !details {
                ui.browser.details_scroll.hadjustment().set_value(0.);
            }
            let location = ui
                .browser
                .state
                .borrow()
                .snapshot
                .as_ref()
                .and_then(|snapshot| {
                    anchor
                        .as_ref()
                        .and_then(|path| snapshot.positions.get(path))
                })
                .copied();
            if let Some(at) = location {
                ui.browser.scroll_to(at);
            }
            if preserve_focus {
                let target = focused_path.as_ref().and_then(|path| {
                    ui.browser
                        .state
                        .borrow()
                        .snapshot
                        .as_ref()?
                        .positions
                        .get(path)
                        .copied()
                });
                if let Some(at) = target {
                    if show.selected() == 0 {
                        ui.browser
                            .grid
                            .scroll_to(at, gtk::ListScrollFlags::FOCUS, None);
                    } else {
                        ui.browser
                            .rows
                            .scroll_to(at, gtk::ListScrollFlags::FOCUS, None);
                    }
                } else {
                    ui.browser.files_view().grab_focus();
                }
            }
        });
        self.connect_browser_zoom();
        let click = gtk::GestureClick::new();
        let weak = Rc::downgrade(self);
        click.connect_released(move |gesture, _, horizontal, vertical| {
            if let (Some(ui), Some(widget)) = (weak.upgrade(), gesture.widget()) {
                let picked = widget.pick(horizontal, vertical, gtk::PickFlags::DEFAULT);
                if picked.as_ref().is_some_and(|picked| {
                    picked == &widget
                        || picked == ui.browser.crumb_segments.upcast_ref::<gtk::Widget>()
                        || picked == ui.browser.crumb_viewport.upcast_ref::<gtk::Widget>()
                        || picked.is::<gtk::Viewport>()
                }) {
                    ui.browser.edit_location();
                }
            }
        });
        self.browser.breadcrumbs.add_controller(click);
        let weak = Rc::downgrade(self);
        self.browser.retry_folder.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                let failed = ui.browser.failed_location.borrow().clone();
                if let Some((path, target)) = failed {
                    ui.request_folder_at(path, target);
                }
            }
        });
        let film = gtk::ListView::new(
            Some(self.browser.film_selection.clone()),
            Some(self.tile_factory(true)),
        );
        film.set_orientation(gtk::Orientation::Horizontal);
        film.set_single_click_activate(false);
        film.set_widget_name("browser-filmstrip");
        film.update_property(&[gtk::accessible::Property::Label("Folder filmstrip")]);
        self.browser.filmstrip.set_child(Some(&film));
        let weak = Rc::downgrade(self);
        self.browser.grid.connect_activate(move |_, at| {
            if let Some(ui) = weak.upgrade() {
                ui.activate_browser_item(at);
            }
        });
        let weak = Rc::downgrade(self);
        film.connect_activate(move |_, at| {
            if let Some(ui) = weak.upgrade() {
                let position = ui
                    .browser
                    .film_selection
                    .item(at)
                    .and_downcast::<gtk::StringObject>()
                    .and_then(|s| s.string().parse::<u32>().ok());
                if let Some(at) = position {
                    ui.activate_browser_item(at);
                }
            }
        });
        let keys = gtk::EventControllerKey::new();
        let weak = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, key, _, _| {
            if key == gdk::Key::Return || key == gdk::Key::KP_Enter {
                if let Some(ui) = weak.upgrade() {
                    if let Some(entry) = ui.browser.preview_entry() {
                        ui.open_path(entry.path.clone());
                    }
                }
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        self.browser.metadata_preview.add_controller(keys);
        let click = gtk::GestureClick::new();
        let weak = Rc::downgrade(self);
        click.connect_released(move |_, presses, _, _| {
            if presses == 2 {
                if let Some(ui) = weak.upgrade() {
                    if let Some(entry) = ui.browser.preview_entry() {
                        ui.open_path(entry.path.clone());
                    }
                }
            }
        });
        self.browser.metadata_preview.add_controller(click);
        let weak = Rc::downgrade(self);
        self.browser.location.connect_activate(move |entry| {
            if let Some(ui) = weak.upgrade() {
                let text = entry.text();
                let confirmed = ui.browser.state.borrow().path.clone();
                if text.trim().is_empty() {
                    ui.browser.path_error("Enter a local folder path.");
                    return;
                }
                let path = if let Some(rest) = text.strip_prefix("~/") {
                    glib::home_dir().join(rest)
                } else {
                    confirmed.unwrap_or_else(glib::home_dir).join(text.as_str())
                };
                ui.request_folder(path);
                ui.browser.state.borrow_mut().from_location_entry = true;
            }
        });
        let keys = gtk::EventControllerKey::new();
        let weak = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, key, _, _| {
            if key == gdk::Key::Escape {
                if let Some(ui) = weak.upgrade() {
                    ui.browser.cancel_location();
                }
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        self.browser.location.add_controller(keys);
        let weak = Rc::downgrade(self);
        self.browser.search.connect_changed(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.filter_browser();
            }
        });
        for (index, button) in self.browser.sort_buttons.iter().enumerate() {
            let weak = Rc::downgrade(self);
            button.connect_clicked(move |_| {
                if let Some(ui) = weak.upgrade() {
                    let sorting = ui.browser.sorting.get().commit(index);
                    if ui.browser.set_sorting(sorting) {
                        ui.filter_browser();
                    }
                }
            });
        }
        let popover = self.browser.sort_menu.popover().expect("Sort menu");
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, key, _, _| {
            let Some(ui) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            if key == gdk::Key::Escape {
                ui.browser.close_menus();
                return glib::Propagation::Stop;
            }
            if matches!(key, gdk::Key::Return | gdk::Key::KP_Enter) {
                if let Some(button) = ui
                    .browser
                    .sort_buttons
                    .iter()
                    .find(|button| button.has_focus())
                {
                    button.emit_clicked();
                    return glib::Propagation::Stop;
                }
            }
            if matches!(key, gdk::Key::Up | gdk::Key::Down) {
                let buttons = &ui.browser.sort_buttons;
                let current = buttons
                    .iter()
                    .position(|button| button.has_focus())
                    .unwrap_or(0);
                let next = if key == gdk::Key::Down {
                    (current + 1) % buttons.len()
                } else {
                    (current + buttons.len() - 1) % buttons.len()
                };
                buttons[next].grab_focus();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        popover.add_controller(keys);
        let mut heading = self.browser.details_header.first_child();
        for criterion in [0, 2, 1, 3] {
            let column = heading.take().expect("Details column");
            heading = column.next_sibling();
            column.set_focusable(true);
            let click = gtk::GestureClick::new();
            click.set_button(1);
            let weak = Rc::downgrade(self);
            click.connect_released(move |_, _, _, _| {
                if let Some(ui) = weak.upgrade() {
                    ui.sort_details_by(criterion);
                }
            });
            column.add_controller(click);
            let keys = gtk::EventControllerKey::new();
            let weak = Rc::downgrade(self);
            keys.connect_key_pressed(move |_, key, _, _| {
                if matches!(key, gdk::Key::space | gdk::Key::Return | gdk::Key::KP_Enter) {
                    if let Some(ui) = weak.upgrade() {
                        ui.sort_details_by(criterion);
                    }
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            });
            column.add_controller(keys);
        }
        let weak = Rc::downgrade(self);
        self.browser
            .selection
            .connect_selection_changed(move |_, _, _| {
                if let Some(ui) = weak.upgrade() {
                    if !ui.browser.changing.get() {
                        ui.browser.sync_film_selection();
                        ui.browser
                            .selection_epoch
                            .set(ui.browser.selection_epoch.get() + 1);

                        ui.browser_metadata();
                        ui.update_actions();
                        ui.update_status();
                    }
                }
            });
        let weak = Rc::downgrade(self);
        self.browser
            .film_selection
            .connect_selection_changed(move |film, position, count| {
                if let Some(ui) = weak.upgrade() {
                    if ui.browser.changing.get() {
                        return;
                    }
                    let selected = gtk::Bitset::new_empty();
                    let mask = gtk::Bitset::new_empty();
                    for at in position..position + count {
                        if let Some(index) = film
                            .item(at)
                            .and_downcast::<gtk::StringObject>()
                            .and_then(|s| s.string().parse::<u32>().ok())
                        {
                            mask.add(index);
                            if film.is_selected(at) {
                                selected.add(index);
                            }
                        }
                    }
                    ui.browser.selection.set_selection(&selected, &mask);
                }
            });
        self.populate_places();
        let weak = Rc::downgrade(&self.browser.icons);
        let theme = gtk::IconTheme::for_display(&gtk::prelude::WidgetExt::display(&self.window));
        let handler = theme.connect_changed(move |_| {
            if let Some(icons) = weak.upgrade() {
                icons.invalidate();
            }
        });
        self.browser
            .icon_theme_handler
            .replace(Some((theme, handler)));
        // GtkTreeListModel expands one directory at a time. Empty stores are
        // filled by the same bounded worker, never by a recursive GTK callback.
        let tree =
            gtk::TreeListModel::new(self.browser.roots.clone(), false, false, move |object| {
                let node = object.downcast_ref::<glib::BoxedAnyObject>()?;
                let directory = node.borrow::<Directory>();
                Some(directory.children.clone().upcast())
            });
        let factory = gtk::SignalListItemFactory::new();
        factory.connect_setup(|_, object| {
            let item = object
                .downcast_ref::<gtk::ListItem>()
                .expect("tree list item");
            let expander = gtk::TreeExpander::new();
            let label = gtk::Label::new(None);
            label.set_xalign(0.);
            label.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
            let content = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let icon = gtk::Image::new();
            icon.set_pixel_size(20);
            content.append(&icon);
            content.append(&label);
            expander.set_child(Some(&content));
            item.set_child(Some(&expander));
        });
        let weak = Rc::downgrade(self);
        factory.connect_bind(move |_, object| {
            let item = object
                .downcast_ref::<gtk::ListItem>()
                .expect("tree list item");
            let row = item
                .item()
                .and_downcast::<gtk::TreeListRow>()
                .expect("tree row");
            let expander = item
                .child()
                .and_downcast::<gtk::TreeExpander>()
                .expect("expander");
            expander.set_list_row(Some(&row));
            let object = row
                .item()
                .and_downcast::<glib::BoxedAnyObject>()
                .expect("directory");
            let node = object.borrow::<Directory>();
            let content = expander.child().expect("folder row");
            let label = content
                .last_child()
                .and_downcast::<gtk::Label>()
                .expect("folder label");
            label.set_text(
                &node
                    .path
                    .file_name()
                    .map_or_else(|| "/".into(), |s| s.to_string_lossy()),
            );
            label.set_tooltip_text(Some(&node.path.display().to_string()));
            if let Some(ui) = weak.upgrade() {
                ui.browser
                    .tree_rows
                    .borrow_mut()
                    .retain(|bound| bound.upgrade().is_some_and(|bound| bound != *item));
                ui.browser.tree_rows.borrow_mut().push(item.downgrade());
                if let Some(icon) = content.first_child().and_downcast::<gtk::Image>() {
                    ui.browser.icons.bind(&icon, &node.path, icons::FOLDER);
                }
                mark_current(
                    expander.upcast_ref(),
                    &node.path,
                    ui.browser.state.borrow().path.as_deref(),
                );
            }
            drop(node);
            let notify_weak = weak.clone();
            row.connect_expanded_notify(move |row| {
                if let Some(ui) = notify_weak.upgrade() {
                    ui.expand_directory(row);
                }
            });
            if let Some(ui) = weak.upgrade() {
                ui.expand_directory(&row);
            }
        });
        self.browser.tree_selection.set_model(Some(&tree));
        let list = gtk::ListView::new(Some(self.browser.tree_selection.clone()), Some(factory));
        list.set_widget_name("browser-folder-tree");
        let weak = Rc::downgrade(self);
        list.connect_activate(move |_, at| {
            if let Some(ui) = weak.upgrade() {
                if let Some(row) = tree.item(at).and_downcast::<gtk::TreeListRow>() {
                    if let Some(object) = row.item().and_downcast::<glib::BoxedAnyObject>() {
                        ui.open_folder(object.borrow::<Directory>().path.clone());
                    }
                }
            }
        });
        self.browser.tree_scroll.set_child(Some(&list));
        self.browser
            .roots
            .append(&Directory::object(PathBuf::from("/")));
    }
    fn expand_directory(&self, row: &gtk::TreeListRow) {
        if !row.is_expanded() {
            return;
        }
        let Some(object) = row.item().and_downcast::<glib::BoxedAnyObject>() else {
            return;
        };
        let directory = object.borrow::<Directory>();
        if directory.requested.replace(true) {
            return;
        }
        let serial = self.browser.tree_serial.get() + 1;
        self.browser.tree_serial.set(serial);
        self.browser
            .tree_requests
            .borrow_mut()
            .insert(serial, object.clone());
        let request = bw::Request {
            serial,
            folder: 0,
            path: directory.path.clone(),
            cancel: CancelToken::default(),
            task: bw::Task::Tree,
        };
        drop(directory);
        let evicted = self.browser_worker.borrow_mut().enqueue(request);
        self.reset_tree_requests(evicted);
    }
    fn reset_tree_requests(&self, serials: Vec<u64>) {
        for serial in serials {
            if let Some(object) = self.browser.tree_requests.borrow_mut().remove(&serial) {
                object.borrow::<Directory>().requested.set(false);
            }
        }
    }

    fn tile_factory(self: &Rc<Self>, film: bool) -> gtk::SignalListItemFactory {
        let factory = gtk::SignalListItemFactory::new();
        factory.connect_setup(move |_, object| {
            let item = object.downcast_ref::<gtk::ListItem>().expect("tile item");
            let tile = gtk::Box::new(gtk::Orientation::Vertical, 0);
            tile.add_css_class(if film { "film-tile" } else { "browser-tile" });
            let picture = gtk::Picture::new();
            picture.set_can_shrink(true);
            picture.set_content_fit(gtk::ContentFit::Contain);
            let label = gtk::Label::new(None);
            label.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
            label.set_max_width_chars(22);
            let reason = gtk::Label::new(None);
            reason.add_css_class("muted");
            reason.set_ellipsize(gtk::pango::EllipsizeMode::End);
            reason.set_max_width_chars(22);
            let image = gtk::Overlay::new();
            image.set_child(Some(&picture));
            image.add_css_class("browser-photo-inset");
            let placeholder = gtk::Image::new();
            placeholder.set_pixel_size(if film { 32 } else { 48 });
            placeholder.set_halign(gtk::Align::Center);
            placeholder.set_valign(gtk::Align::Center);
            image.add_overlay(&placeholder);
            let warning = gtk::Image::from_icon_name("dialog-warning-symbolic");
            warning.set_widget_name("browser-thumbnail-warning");
            warning.set_halign(gtk::Align::End);
            warning.set_valign(gtk::Align::Start);
            warning.set_margin_top(4);
            warning.set_margin_end(4);
            warning.set_visible(false);
            image.add_overlay(&warning);
            tile.append(&image);
            tile.append(&label);
            tile.append(&reason);
            item.set_child(Some(&tile));
        });
        let weak = Rc::downgrade(self);
        factory.connect_bind(move |_, object| {
            if let Some(ui) = weak.upgrade() {
                let item = object.downcast_ref::<gtk::ListItem>().expect("tile item");
                ui.browser.tiles.borrow_mut().push(item.downgrade());
                ui.paint_tile(item);
            }
        });
        let weak = Rc::downgrade(self);
        factory.connect_unbind(move |_, object| {
            if let Some(ui) = weak.upgrade() {
                let item = object.downcast_ref::<gtk::ListItem>().expect("tile item");
                ui.browser
                    .tiles
                    .borrow_mut()
                    .retain(|w| w.upgrade().is_some_and(|i| i != *item));
                if let Some(tile) = item.child() {
                    if let Some(image) = tile.first_child().and_downcast::<gtk::Overlay>() {
                        if let Some(picture) = image.child().and_downcast::<gtk::Picture>() {
                            picture.set_paintable(None::<&gdk::Texture>);
                            picture.remove_css_class("thumbnail-reveal");
                        }
                    }
                }
            }
        });
        factory
    }
    fn browser_row_factory(self: &Rc<Self>, details: bool) -> gtk::SignalListItemFactory {
        let factory = gtk::SignalListItemFactory::new();
        let columns = details.then(|| self.browser.detail_columns.clone());
        factory.connect_setup(move |_, object| {
            let item = object.downcast_ref::<gtk::ListItem>().expect("file row");
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
            row.add_css_class("browser-file-row");
            file_columns(&row, columns.as_ref(), false);
            item.set_child(Some(&row));
        });
        let weak = Rc::downgrade(self);
        factory.connect_bind(move |_, object| {
            let Some(ui) = weak.upgrade() else { return };
            let item = object.downcast_ref::<gtk::ListItem>().expect("file row");
            ui.browser
                .file_rows
                .borrow_mut()
                .retain(|row| row.upgrade().is_some_and(|row| row != *item));
            ui.browser.file_rows.borrow_mut().push(item.downgrade());
            let Some(entry) = ui.browser.item_entry(item) else {
                return;
            };
            let row = item.child().expect("file row content");
            let name_cell = row.first_child().expect("Name column");
            let icon = name_cell
                .first_child()
                .and_downcast::<gtk::Image>()
                .expect("file icon");
            let name = icon
                .next_sibling()
                .and_downcast::<gtk::Label>()
                .expect("file name");
            ui.browser.icons.bind(&icon, &entry.path, file_icon(&entry));
            name.set_label(&entry.name);
            row.set_tooltip_text(Some(&entry.path.to_string_lossy()));
            if details {
                let modified = entry
                    .modified
                    .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                    .and_then(|time| i64::try_from(time.as_secs()).ok())
                    .and_then(|seconds| glib::DateTime::from_unix_local(seconds).ok())
                    .and_then(|date| date.format("%Y-%m-%d %H:%M").ok());
                let size = if entry.directory {
                    "—".into()
                } else {
                    glib::format_size(entry.size)
                };
                let mut next = name_cell.next_sibling();
                for value in [
                    entry.kind.as_str(),
                    size.as_str(),
                    modified.as_deref().unwrap_or("—"),
                ] {
                    let label = next.and_downcast::<gtk::Label>().expect("file fact");
                    label.set_label(value);
                    next = label.next_sibling();
                }
            }
            ui.browser.tiles.borrow_mut().push(item.downgrade());
        });
        let weak = Rc::downgrade(self);
        factory.connect_unbind(move |_, object| {
            if let Some(ui) = weak.upgrade() {
                ui.browser.tiles.borrow_mut().retain(|w| {
                    w.upgrade()
                        .is_some_and(|item| item.upcast_ref::<glib::Object>() != object)
                });
            }
        });
        factory
    }

    pub(super) fn set_mode(self: &Rc<Self>, name: &str) {
        self.reset_smooth_browser_zoom();
        self.browser.close_menus();

        if name != "editor" {
            self.held_viewer_arrow.set(None);
            self.opening_photo.set(None);
            self.worker.borrow_mut().cancel_warm_fit();
            self.warmed_for.set(None);
        }
        if name != "compare" && self.comparison.fullscreen.get() {
            self.comparison_fullscreen(false);
        }
        // Moving between screens is view state, and must not commit a draft.
        self.holding_before.set(false);
        self.pages.set_visible_child_name(name);
        if let Some(parent) = self.options.parent() {
            parent.set_visible(name == "editor");
        }
        self.hud.set_visible(name == "editor");
        self.reveal_hud();
        self.browser.filmstrip.set_visible(
            name == "editor" && !self.viewer.get() && self.browser.filmstrip_requested.get(),
        );
        for (id, button) in self.buttons.borrow().iter() {
            if ["browser", "editor", "comparison"].contains(&id.as_str()) {
                if id == name || (id == "comparison" && name == "compare") {
                    button.add_css_class("active");
                } else {
                    button.remove_css_class("active");
                }
                button.remove_css_class("suggested-action");
                button.update_state(&[gtk::accessible::State::Pressed(if id == name {
                    gtk::AccessibleTristate::True
                } else {
                    gtk::AccessibleTristate::False
                })]);
            }
        }
        self.comparison_reset_interaction();
        match name {
            "browser" => {
                let saved = self.browser.file_focus.borrow().clone();
                let restored = saved.is_some_and(|(path, focus)| {
                    self.browser.primary.borrow().as_ref() == Some(&path)
                        && self.browser.selected().contains(&path)
                        && focus
                            .upgrade()
                            .is_some_and(|widget| widget.is_mapped() && widget.grab_focus())
                });
                if !restored {
                    self.browser.files_view().grab_focus();
                }
                if !self.browser.default_seeded.replace(true) {
                    let needs_default = {
                        let state = self.browser.state.borrow();
                        state.path.is_none()
                            && state.requested.is_none()
                            && state.message.is_empty()
                    };
                    if needs_default {
                        if let Some(path) = browse_default() {
                            self.request_folder(path);
                        }
                    }
                }
            }
            "compare" => {
                self.comparison.panes[self.comparison.active.get()]
                    .canvas
                    .grab_focus();
            }
            _ => {
                self.canvas.grab_focus();
            }
        }
        self.update_status();
        self.update_actions();
        if name != "compare" {
            for (id, action) in self.actions.borrow().iter() {
                match id.as_str() {
                    "properties" => {
                        action.set_state(&self.instruments[2].visible.get().to_variant())
                    }
                    "histogram" => {
                        action.set_state(&self.instruments[1].visible.get().to_variant())
                    }
                    _ => {}
                }
            }
        }
    }
    pub(super) fn folder_dialog(self: &Rc<Self>) {
        let dialog = gtk::FileDialog::builder()
            .title("Open photograph folder")
            .modal(true)
            .build();
        let weak = Rc::downgrade(self);
        dialog.select_folder(
            Some(&self.window),
            None::<&gio::Cancellable>,
            move |result| {
                if let Some(ui) = weak.upgrade() {
                    match result {
                        Ok(file) => {
                            if let Some(path) = file.path() {
                                ui.open_folder(path);
                            }
                        }
                        Err(e)
                            if e.matches(gtk::DialogError::Dismissed)
                                || e.matches(gtk::DialogError::Cancelled) => {}
                        Err(e) => ui.message(&format!("Folder chooser failed: {e}")),
                    }
                }
            },
        );
    }
    pub(super) fn open_folder(self: &Rc<Self>, path: PathBuf) {
        self.request_folder(path);
        self.set_mode("browser");
    }

    pub(super) fn index_image_folder(&self, image: &std::path::Path) {
        let Some(folder) = image.parent() else { return };
        let known = {
            let state = self.browser.state.borrow();
            state.requested.as_deref().or(state.path.as_deref()) == Some(folder)
        };
        if !known {
            self.request_folder(folder.to_path_buf());
        }
    }

    fn request_folder(&self, path: PathBuf) {
        self.request_folder_at(path, None);
    }

    fn request_folder_at(&self, path: PathBuf, target: Option<usize>) {
        self.worker.borrow_mut().cancel_warm_fit();
        self.warmed_for.set(None);
        self.cancel_tree_staging();
        if let Some(stage) = self.browser.staging.borrow_mut().take() {
            self.retire_model(stage.strings);
            self.retire_model(stage.film_strings);
        }
        let changed = self.browser.state.borrow().path.as_ref() != Some(&path);
        self.browser.changing.set(true);
        if changed {
            self.browser.search.set_text("");
        }
        self.browser.changing.set(false);
        {
            let mut state = self.browser.state.borrow_mut();
            state.folder_epoch = state.published_folder_epoch + u64::from(changed);
            state.requested = Some(path);
            state.history_target = target;
            state.from_location_entry = false;
        }
        self.browser.retry_folder.set_visible(false);
        self.browser
            .empty
            .set_text("Loading folder… Previous folder and documents are retained.");
        self.browser.empty.set_visible(true);
        self.request_browser_view(true);
    }

    pub(super) fn folder_up(self: &Rc<Self>) {
        let path = self
            .browser
            .state
            .borrow()
            .path
            .as_ref()
            .and_then(|p| p.parent().map(PathBuf::from));
        if let Some(path) = path {
            self.open_folder(path);
        }
    }
    pub(super) fn browser_source_removed(self: &Rc<Self>, path: &std::path::Path) {
        {
            let mut state = self.browser.state.borrow_mut();
            state.cache.retain(|e| e.path != path);
            state.failed.lock().expect("preview failures").remove(path);
        }
        self.request_browser_view(true);
    }

    pub(super) fn folder_refresh(self: &Rc<Self>) {
        let path = self.browser.state.borrow().path.clone();
        if let Some(path) = path {
            self.open_folder(path);
        }
    }
    // Kept as the document completion facade's private compatibility seam.
    pub(super) fn browser_completed(self: &Rc<Self>, _done: Finished) {}
    fn filter_browser(self: &Rc<Self>) {
        if self.browser.changing.get() {
            return;
        }

        self.request_browser_view(false);
    }
    fn request_browser_view(&self, refresh: bool) {
        self.cancel_tree_staging();
        let sorting = self.browser.sorting.get();
        let view = bw::View {
            query: self.browser.search.text().to_string(),
            sort: SORT_KEYS[sorting.criterion],
            descending: sorting.descending,
            ..Default::default()
        };
        let request = {
            let mut state = self.browser.state.borrow_mut();
            let Some(path) = state.requested.clone().or_else(|| state.path.clone()) else {
                return;
            };
            state.cancel.cancel();
            state.cancel = CancelToken::default();
            let serial = self.browser.tree_serial.get() + 1;
            self.browser.tree_serial.set(serial);
            state.generation = serial;
            bw::Request {
                serial: state.generation,
                folder: state.folder_epoch,
                path,
                cancel: state.cancel.clone(),
                task: bw::Task::View { refresh, view },
            }
        };
        let evicted = self.browser_worker.borrow_mut().enqueue(request);
        self.reset_tree_requests(evicted);
    }
    pub(super) fn close_browser(&self) {
        if let Some((theme, handler)) = self.browser.icon_theme_handler.take() {
            theme.disconnect(handler);
        }
        self.browser.changing.set(true);
        self.cancel_tree_staging();
        if let Some(stage) = self.browser.staging.borrow_mut().take() {
            self.retire_model(stage.strings);
            self.retire_model(stage.film_strings);
        }
        if let Some(model) = self
            .browser
            .selection
            .model()
            .and_downcast::<gtk::StringList>()
        {
            self.retire_model(model);
        }
        if let Some(model) = self
            .browser
            .film_selection
            .model()
            .and_downcast::<gtk::StringList>()
        {
            self.retire_model(model);
        }
        self.browser
            .film_selection
            .set_model(None::<&gtk::StringList>);
        self.browser.selection.set_model(None::<&gtk::StringList>);
        let mut state = self.browser.state.borrow_mut();
        state.failed = Default::default();
        state.entries = Default::default();
        state.visible = Default::default();
        state.snapshot = None;
        state.cancel.cancel();
        state.thumb_cancel.cancel();
        for (_, object) in self.browser.tree_requests.borrow_mut().drain() {
            object.borrow::<Directory>().requested.set(false);
        }
    }
    pub(super) fn retire_browser_models(&self) -> bool {
        let started = Instant::now();
        let mut retired = self.browser.retired.borrow_mut();
        let mut directories = self.browser.retired_directories.borrow_mut();
        for _ in 0..128 {
            if let Some(model) = retired.front() {
                if model.n_items() != 0 {
                    model.remove(model.n_items() - 1);
                }
                if model.n_items() == 0 {
                    retired.pop_front();
                }
            } else if let Some(object) = directories.pop_front() {
                let children = object.borrow::<Directory>().children.clone();
                if let Some(child) = children
                    .item(children.n_items().saturating_sub(1))
                    .and_downcast::<glib::BoxedAnyObject>()
                {
                    children.remove(children.n_items() - 1);
                    directories.push_back(child);
                    directories.push_back(object);
                }
            } else {
                break;
            }
            if started.elapsed() >= Duration::from_millis(2) {
                break;
            }
        }
        retired.is_empty() && directories.is_empty()
    }
    fn retire_model(&self, model: gtk::StringList) {
        if model.n_items() != 0 {
            self.browser.retired.borrow_mut().push_back(model);
        }
    }
    fn cancel_tree_staging(&self) {
        if let Some(stage) = self.browser.tree_staging.borrow_mut().take() {
            stage.request.cancel.cancel();
            stage.object.borrow::<Directory>().requested.set(false);
        }
    }
    fn stage_tree(&self) {
        let Some(mut stage) = self.browser.tree_staging.borrow_mut().take() else {
            return;
        };
        if stage.request.cancel.check().is_err() {
            stage.object.borrow::<Directory>().requested.set(false);
            return;
        }
        let started = Instant::now();
        for _ in 0..128 {
            let finished = stage.advance(&mut self.browser.retired_directories.borrow_mut());
            if finished {
                self.sync_folder_tree();
                return;
            }
            if started.elapsed() >= Duration::from_millis(2) {
                break;
            }
        }
        *self.browser.tree_staging.borrow_mut() = Some(stage);
    }
    fn browser_results(self: &Rc<Self>) {
        self.stage_tree();
        let done = if self.browser.tree_staging.borrow().is_none() {
            self.browser_worker.borrow_mut().poll()
        } else {
            None
        };
        if let Some(done) = done {
            match done.result {
                Ok(bw::Output::Tree(snapshot)) => {
                    let object = self
                        .browser
                        .tree_requests
                        .borrow_mut()
                        .remove(&done.request.serial);
                    if let Some(object) = object {
                        if done.request.cancel.check().is_err() {
                            object.borrow::<Directory>().requested.set(false);
                        } else {
                            *self.browser.tree_staging.borrow_mut() = Some(TreeStaging {
                                request: done.request,
                                snapshot,
                                object,
                                at: 0,
                            });
                        }
                    }
                }
                result if matches!(done.request.task, bw::Task::View { .. }) => {
                    if self.browser.state.borrow().accepts(done.request.serial) {
                        match result {
                            Ok(bw::Output::View(snapshot)) => {
                                if let Some(old) = self.browser.staging.borrow_mut().take() {
                                    self.retire_model(old.strings);
                                    self.retire_model(old.film_strings);
                                }
                                *self.browser.staging.borrow_mut() = Some(Staging {
                                    request: done.request,
                                    snapshot,
                                    strings: gtk::StringList::new(&[]),
                                    film_strings: gtk::StringList::new(&[]),
                                    at: 0,
                                    selection_epoch: self.browser.selection_epoch.get(),
                                    selected: self.browser.selection.selection(),
                                    selection_source: self.browser.state.borrow().snapshot.clone(),
                                    selected_at: 0,
                                    bits: gtk::Bitset::new_empty(),
                                });
                            }
                            Err(e) => {
                                let mut state = self.browser.state.borrow_mut();
                                state.requested = None;
                                *self.browser.failed_location.borrow_mut() =
                                    Some((done.request.path, state.history_target.take()));
                                self.browser.retry_folder.set_visible(true);
                                self.browser.open_folder.set_visible(true);
                                state.message = format!(
                                    "Folder unavailable: {e}. Previous valid folder retained."
                                );
                                self.browser.empty.set_text(&state.message);
                                self.browser.empty.set_visible(true);
                                state.generation = state.published_generation;
                                state.folder_epoch = state.published_folder_epoch;
                                let view = state.snapshot.as_ref().map(|s| s.view.clone());
                                drop(state);
                                if let Some(view) = view {
                                    self.browser.restore_confirmed_filter(&view);
                                }
                                if self.browser.path_control.visible_child_name().as_deref()
                                    == Some("entry")
                                {
                                    self.browser.path_error(&e);
                                }
                                self.update_actions();
                            }
                            _ => {}
                        }
                    }
                }
                Err(_) => {
                    self.reset_tree_requests(vec![done.request.serial]);
                }
                _ => {}
            }
        }
        self.stage_browser();
        for _ in 0..2 {
            let done = self.thumbnail_worker.borrow_mut().poll();
            let Some(done) = done else {
                break;
            };
            let mut state = self.browser.state.borrow_mut();
            let request = done.request;
            if request.folder != state.published_folder_epoch {
                continue;
            }
            state.thumb_pending.remove(&signature(&request.entry));
            if !state.accepts_thumbnail(&request) {
                continue;
            }
            let path = request.entry.path.clone();
            match done.result {
                Ok((frame, dimensions, description)) => state.cache.push_back(Thumbnail {
                    path: path.clone(),
                    size: request.entry.size,
                    modified: request.entry.modified,
                    pixels: Ok((frame.texture().upcast(), dimensions, description)),
                    revealed: Cell::new(false),
                }),
                Err(e) => {
                    state
                        .failed
                        .lock()
                        .expect("preview failures")
                        .insert(path.clone(), e);
                }
            }
            drop(state);
            for item in self
                .browser
                .tiles
                .borrow()
                .iter()
                .filter_map(|w| w.upgrade())
            {
                if self
                    .browser
                    .item_entry(&item)
                    .is_some_and(|e| e.path == path)
                {
                    self.paint_tile(&item);
                }
            }
            if self.browser.selected().contains(&path) {
                self.browser_metadata();
            }
        }
        self.retire_browser_models();
    }

    fn browser_scroll_anchor(&self, film: bool) -> Option<PathBuf> {
        let viewport = if film {
            &self.browser.filmstrip
        } else {
            &self.browser.scroll
        };
        let tiles = self.browser.tiles.borrow();
        let rows = self.browser.file_rows.borrow();
        let primary = self.browser.primary.borrow();
        tiles
            .iter()
            .chain(rows.iter())
            .filter_map(|w| w.upgrade())
            .filter_map(|item| {
                let tile = item.child()?;
                if !tile.is_mapped() || tile.has_css_class("film-tile") != film {
                    return None;
                }
                let bounds = tile.compute_bounds(viewport)?;
                if bounds.x() + bounds.width() <= 0.
                    || bounds.y() + bounds.height() <= 0.
                    || bounds.x() >= viewport.width() as f32
                    || bounds.y() >= viewport.height() as f32
                {
                    return None;
                }
                let entry = self.browser.item_entry(&item)?;
                Some((
                    !film && primary.as_ref() != Some(&entry.path),
                    item.position(),
                    entry.path.clone(),
                ))
            })
            .min_by(|left, right| (left.0, left.1).cmp(&(right.0, right.1)))
            .map(|(_, _, path)| path)
    }
    fn stage_browser(self: &Rc<Self>) {
        let Some(mut stage) = self.browser.staging.borrow_mut().take() else {
            return;
        };
        if !self.browser.state.borrow().accepts(stage.request.serial) {
            self.retire_model(stage.strings);
            self.retire_model(stage.film_strings);

            return;
        }
        let changed = self.browser.state.borrow().path.as_ref() != Some(&stage.request.path);
        let confirmed_navigation = self.browser.state.borrow().requested.is_some();
        if stage.selection_epoch != self.browser.selection_epoch.get() {
            stage.selection_epoch = self.browser.selection_epoch.get();
            stage.selected = self.browser.selection.selection();
            stage.selection_source = self.browser.state.borrow().snapshot.clone();
            stage.selected_at = 0;
            stage.bits = gtk::Bitset::new_empty();
        }
        let started = Instant::now();
        // At most two model appends per entry: retain the 128-mutation slice budget.
        for _ in 0..64 {
            if stage.at < stage.snapshot.visible.len() {
                let entry = &stage.snapshot.visible[stage.at];
                stage.strings.append(&stage.at.to_string());
                if browser::image_candidate(entry) {
                    stage.film_strings.append(&stage.at.to_string());
                }
                stage.at += 1;
            } else if stage.selected_at < stage.selected.size() as usize {
                if !changed {
                    if let Some(entry) = stage.selection_source.as_ref().and_then(|source| {
                        source
                            .visible
                            .get(stage.selected.nth(stage.selected_at as u32) as usize)
                    }) {
                        if let Some(at) = stage.snapshot.positions.get(&entry.path) {
                            stage.bits.add(*at);
                        }
                    }
                }
                stage.selected_at += 1;
            } else {
                break;
            }
            if started.elapsed() >= Duration::from_millis(2) {
                break;
            }
        }
        if stage.at != stage.snapshot.visible.len()
            || stage.selected_at != stage.selected.size() as usize
        {
            *self.browser.staging.borrow_mut() = Some(stage);
            return;
        }
        let mut anchor = self.browser_scroll_anchor(false);
        let selected = if changed {
            self.browser.selected()
        } else {
            Vec::new()
        };
        let primary = self.browser.primary.borrow().clone();
        let mut history = self.browser.history.borrow_mut();
        let cursor = history.cursor;
        if changed {
            if let Some(visit) = history.entries.get_mut(cursor) {
                visit.selection = selected;
                visit.primary = primary;
                visit.anchor = anchor.take();
            }
        }
        let target = self.browser.state.borrow_mut().history_target.take();
        history.confirm(stage.request.path.clone(), target);
        if changed {
            let visit = &history.entries[history.cursor];
            for path in &visit.selection {
                if let Some(at) = stage.snapshot.positions.get(path) {
                    stage.bits.add(*at);
                }
            }
            *self.browser.primary.borrow_mut() = visit
                .primary
                .clone()
                .filter(|path| stage.snapshot.positions.contains_key(path));
            anchor = visit.anchor.clone();
        }
        drop(history);
        let film_anchor = self.browser_scroll_anchor(true);
        let scroll = self.browser.scroll.vadjustment().value();
        let film_scroll = self.browser.filmstrip.hadjustment().value();
        self.browser.changing.set(true);
        if changed {
            self.thumbnail_worker.borrow_mut().cancel();
        }
        {
            let mut state = self.browser.state.borrow_mut();
            if changed {
                state.thumb_cancel = CancelToken::default();
                state.thumb_pending.clear();
            }
            if changed || !std::sync::Arc::ptr_eq(&state.entries, &stage.snapshot.entries) {
                state.retain_thumbnails(&stage.snapshot.entries, changed);
            }
            state.failed = stage.snapshot.failures.clone();
            state.published_folder_epoch += u64::from(changed);
            state.folder_epoch = state.published_folder_epoch;
            state.published_generation = stage.request.serial;
            state.entries = stage.snapshot.entries.clone();
            state.visible = stage.snapshot.visible.clone();
            state.snapshot = Some(stage.snapshot.clone());
            state.path = Some(stage.request.path.clone());
            state.requested = None;
            state.from_location_entry = false;
            state.message.clear();
        }
        if let Some(old) = self
            .browser
            .selection
            .model()
            .and_downcast::<gtk::StringList>()
        {
            self.retire_model(old);
        }
        if let Some(old) = self
            .browser
            .film_selection
            .model()
            .and_downcast::<gtk::StringList>()
        {
            self.retire_model(old);
        }
        self.browser
            .film_selection
            .set_model(Some(&stage.film_strings));
        self.browser.selection.set_model(Some(&stage.strings));
        self.browser.selection.set_selection(
            &stage.bits,
            &gtk::Bitset::new_range(0, stage.strings.n_items()),
        );
        if confirmed_navigation {
            let was_editing =
                self.browser.path_control.visible_child_name().as_deref() == Some("entry");
            self.browser.restore_location();
            self.browser
                .path_control
                .set_visible_child_name("breadcrumbs");
            self.browser.location_error.set_visible(false);
            if was_editing {
                self.browser.edit_location.grab_focus();
            }
        }
        self.browser.retry_folder.set_visible(false);
        self.browser.open_folder.set_visible(false);
        self.browser.changing.set(false);
        self.browser.sync_film_selection();
        self.browser
            .scroll
            .vadjustment()
            .set_value(if changed { 0. } else { scroll });
        self.browser
            .filmstrip
            .hadjustment()
            .set_value(if changed { 0. } else { film_scroll });
        {
            if let Some(at) = anchor
                .as_ref()
                .and_then(|path| stage.snapshot.positions.get(path))
            {
                self.browser.scroll_to(*at);
            }
            if film_anchor
                .as_ref()
                .is_some_and(|path| stage.snapshot.positions.contains_key(path))
            {
                if let (Some(at), Some(list)) = (
                    film_anchor
                        .as_ref()
                        .and_then(|p| stage.snapshot.positions.get(p))
                        .and_then(|at| stage.snapshot.visible.get(*at as usize))
                        .and_then(|entry| stage.snapshot.image_positions.get(&entry.path))
                        .copied(),
                    self.browser
                        .filmstrip
                        .child()
                        .and_downcast::<gtk::ListView>(),
                ) {
                    list.scroll_to(at, gtk::ListScrollFlags::NONE, None);
                }
            }
        }
        self.browser
            .empty
            .set_text(if stage.snapshot.entries.is_empty() {
                "This folder is empty"
            } else {
                "No files match these filters"
            });
        self.browser
            .empty
            .set_visible(stage.snapshot.visible.is_empty());
        self.refresh_breadcrumbs();
        self.sync_folder_tree();
        self.remember_location(stage.request.path);
        if changed && self.pages.visible_child_name().as_deref() == Some("browser") {
            self.browser.files_view().grab_focus();
        }
        self.paint_tiles();
        self.browser_metadata();
        self.update_actions();
        self.update_status();
    }
    fn paint_tile(&self, item: &gtk::ListItem) {
        let Some(tile) = item.child() else {
            return;
        };
        let Some(image) = tile.first_child().and_downcast::<gtk::Overlay>() else {
            return;
        };
        let Some(picture) = image.child().and_downcast::<gtk::Picture>() else {
            return;
        };
        let Some(label) = image.next_sibling().and_downcast::<gtk::Label>() else {
            return;
        };
        let Some(reason) = label.next_sibling().and_downcast::<gtk::Label>() else {
            return;
        };
        let film = tile.has_css_class("film-tile");
        let width = if film {
            116
        } else {
            self.browser.zoom.get().grid_width() - 12
        };
        picture.set_size_request(
            if film { width } else { width - 16 },
            if film { 60 } else { (width - 16) * 2 / 3 },
        );
        tile.set_size_request(width, -1);
        reason.set_visible(!film);
        let Some(entry) = self.browser.item_entry(item) else {
            return;
        };
        let state = self.browser.state.borrow();
        label.set_text(&entry.name);
        tile.update_property(&[gtk::accessible::Property::Label(&entry.name)]);
        let cached = state
            .cache
            .iter()
            .find(|t| t.path == entry.path && t.size == entry.size && t.modified == entry.modified);
        let text = match cached.map(|t| &t.pixels) {
            Some(Ok((texture, dimensions, _))) => {
                picture.set_paintable(Some(texture));
                if tile.is_mapped()
                    && !cached.expect("ready thumbnail").revealed.replace(true)
                    && gtk::Settings::default()
                        .is_some_and(|settings| settings.is_gtk_enable_animations())
                    && !crate::app::effective_high_contrast()
                {
                    picture.add_css_class("thumbnail-reveal");
                }
                format!("{} × {} · {}", dimensions[0], dimensions[1], entry.kind)
            }
            Some(Err(e)) => {
                picture.set_paintable(None::<&gdk::Texture>);
                e.clone()
            }
            None => {
                picture.set_paintable(None::<&gdk::Texture>);
                picture.remove_css_class("thumbnail-reveal");
                if !browser::image_candidate(&entry) {
                    String::new()
                } else {
                    state
                        .failed
                        .lock()
                        .expect("preview failures")
                        .get(&entry.path)
                        .cloned()
                        .or_else(|| browser::thumbnail_route(&entry.path).err())
                        .unwrap_or_else(|| {
                            if state.thumb_pending.contains(&signature(&entry)) {
                                "Loading preview…".into()
                            } else {
                                "Preview pending".into()
                            }
                        })
                }
            }
        };
        if let Some(placeholder) = picture.next_sibling().and_downcast::<gtk::Image>() {
            placeholder.set_visible(picture.paintable().is_none());
            if picture.paintable().is_none() {
                self.browser
                    .icons
                    .bind(&placeholder, &entry.path, file_icon(&entry));
            }
        }
        let unavailable = browser::image_candidate(&entry)
            && picture.paintable().is_none()
            && (browser::thumbnail_route(&entry.path).is_err()
                || state
                    .failed
                    .lock()
                    .expect("preview failures")
                    .contains_key(&entry.path));
        if let Some(warning) = image.last_child().and_downcast::<gtk::Image>() {
            warning.set_visible(unavailable);
            warning.set_tooltip_text(unavailable.then_some(&text));
            warning.update_property(&[gtk::accessible::Property::Label(if unavailable {
                &text
            } else {
                ""
            })]);
        }
        reason.set_text(&if entry.directory {
            "Folder".into()
        } else {
            format!("{} · {}", entry.kind, glib::format_size(entry.size))
        });
        tile.set_tooltip_text(Some(&format!("{}\n{}", entry.path.display(), text)));
    }
    fn paint_tiles(&self) {
        let items: Vec<_> = self
            .browser
            .tiles
            .borrow()
            .iter()
            .filter_map(|w| w.upgrade())
            .collect();
        for item in items {
            self.paint_tile(&item);
        }
    }
    pub(super) fn browser_pulse(self: &Rc<Self>) {
        let width = self.window.width();
        if width > 0
            && self.pages.visible_child_name().as_deref() == Some("browser")
            && !self.browser.sidebar_entered.replace(true)
            && width <= 1024
        {
            self.toggle_browser_nav();
        }
        self.pump_smooth_zoom(Instant::now());
        if self.browser.breadcrumbs.is_mapped()
            && self.browser.crumb_width.get() != self.browser.crumb_viewport.width()
        {
            self.refresh_breadcrumbs();
        }
        if self.browser.selection_tools.is_mapped() {
            let label = if self.browser.selection_tools.width() < 350 {
                "Open"
            } else {
                "Open selected"
            };
            if self.browser.open_selection.label().as_deref() != Some(label) {
                self.browser.open_selection.set_label(label);
            }
        }
        let header = &self.browser.details_header;
        if header.is_mapped() {
            let serial = header.pango_context().serial();
            if self.browser.detail_font_serial.replace(Some(serial)) != Some(serial) {
                let mut child = header.first_child();
                for index in 0..4 {
                    let column = child.expect("Details column");
                    let label = if index == 0 {
                        column.last_child().expect("Name heading")
                    } else {
                        column.clone()
                    };
                    let width = [DETAIL_HEADINGS[index], DETAIL_SAMPLES[index]]
                        .into_iter()
                        .map(|text| label.create_pango_layout(Some(text)).pixel_size().0)
                        .max()
                        .unwrap_or_default()
                        + if index == 0 { 24 } else { 0 };
                    column.set_width_request(DETAIL_MINIMA[index].max(width));
                    child = column.next_sibling();
                }
            }
            header.set_margin_end((self.browser.scroll.width() - self.browser.rows.width()).max(0));
        }
        let pane = &self.browser.preview_pane;
        if pane.is_mapped() && pane.height() > 0 {
            let preview_height = if self.window.width() >= 1600 {
                280
            } else if self.window.width() <= 1024 {
                228
            } else {
                252
            };
            let allocation = (pane.width(), pane.height(), preview_height);
            if self.browser.preview_allocation.replace(allocation) != allocation
                && !self.browser.preview_user_size.get()
            {
                let separator = pane
                    .start_child()
                    .zip(pane.end_child())
                    .map_or(6, |(start, end)| {
                        (pane.height() - start.height() - end.height()).clamp(0, 12)
                    });
                pane.set_position((pane.height() - preview_height - separator).max(100));
            }
        }
        self.browser_results();
        let foreground_loading = {
            let tabs = self.tabs.borrow();
            tabs.items.iter().any(|t| t.opening && t.error.is_none())
                || tabs.active().is_some_and(|t| {
                    t.error.is_none() && t.session.is_some() && t.current.is_none()
                })
        };
        if foreground_loading {
            return;
        }
        if self.pages.visible_child_name().as_deref() != Some("browser")
            && !self.browser.filmstrip.is_mapped()
        {
            return;
        }
        let preview = if self.pages.visible_child_name().as_deref() == Some("browser")
            && self.browser.metadata_preview.is_mapped()
        {
            self.browser.preview_entry()
        } else {
            None
        };
        let mut state = self.browser.state.borrow_mut();
        if state.requested.is_some()
            || state.published_generation != state.generation
            || self.browser.staging.borrow().is_some()
        {
            return;
        }
        let mut candidates = Vec::new();
        let mut pinned = HashSet::new();
        for item in self
            .browser
            .tiles
            .borrow()
            .iter()
            .filter_map(|w| w.upgrade())
        {
            let Some(tile) = item.child() else {
                continue;
            };
            if !tile.is_mapped()
                || !(tile.has_css_class("film-tile") || tile.has_css_class("browser-tile"))
            {
                continue;
            }
            let viewport = if tile.has_css_class("film-tile") {
                &self.browser.filmstrip
            } else {
                &self.browser.scroll
            };
            let Some(bounds) = tile.compute_bounds(viewport) else {
                continue;
            };
            if bounds.x() >= viewport.width() as f32
                || bounds.y() >= viewport.height() as f32
                || bounds.x() + bounds.width() <= 0.
                || bounds.y() + bounds.height() <= 0.
            {
                continue;
            }
            let entry = item
                .item()
                .and_downcast::<gtk::StringObject>()
                .and_then(|s| s.string().parse::<usize>().ok())
                .and_then(|at| state.visible.get(at));
            if let Some(entry) = entry {
                pinned.insert(entry.path.clone());
                if !state.cache.iter().any(|t| t.path == entry.path)
                    && !state
                        .failed
                        .lock()
                        .expect("preview failures")
                        .contains_key(&entry.path)
                    && !state.thumb_pending.contains(&signature(entry))
                    && !entry.directory
                    && browser::thumbnail_route(&entry.path).is_ok()
                {
                    candidates.push((item.position() as u64 + 1, entry.clone()));
                }
            }
        }
        if let Some(entry) = preview {
            pinned.insert(entry.path.clone());
            if browser::thumbnail_route(&entry.path).is_ok()
                && !state.cache.iter().any(|t| t.path == entry.path)
                && !state
                    .failed
                    .lock()
                    .expect("preview failures")
                    .contains_key(&entry.path)
                && !state.thumb_pending.contains(&signature(&entry))
            {
                candidates.push((0, entry));
            }
        }
        let cache_limit = (pinned.len() + 4).max(120);
        for entry in tw::visible_candidates(candidates) {
            if !self.thumbnail_worker.borrow().can_start_visible() {
                break;
            }
            // Reserve entry slots before work, including outstanding completions.
            while state.cache.len() + state.thumb_pending.len() >= cache_limit {
                let Some(offscreen) = state.cache.iter().position(|t| !pinned.contains(&t.path))
                else {
                    break;
                };
                state.cache.remove(offscreen);
            }
            state.serial += 1;
            let request = tw::Request {
                serial: state.serial,
                folder: state.published_folder_epoch,
                entry: entry.clone(),
                cancel: state.thumb_cancel.clone(),
            };
            if !self.thumbnail_worker.borrow_mut().enqueue(request) {
                break;
            }
            state.thumb_pending.insert(signature(&entry));
        }
    }
    fn browser_metadata(&self) {
        let selected = self.browser.selected();
        let bar = &self.browser.selection_tools;
        if selected.is_empty()
            && gtk::prelude::GtkWindowExt::focus(&self.window)
                .is_some_and(|focus| focus.is_ancestor(bar))
        {
            self.browser.files_view().grab_focus();
        }
        bar.set_visible(!selected.is_empty());
        self.browser
            .selection_count
            .set_text(&format!("{} selected", selected.len()));
        let preview = self.browser.preview_entry();
        let state = self.browser.state.borrow();
        let entry = preview.or_else(|| {
            selected
                .first()
                .and_then(|path| state.snapshot.as_ref()?.positions.get(path))
                .and_then(|at| state.visible.get(*at as usize))
                .cloned()
        });
        // Always replace pixels, including clearing on unsupported, empty or changed selection.
        let texture = entry
            .as_ref()
            .filter(|_| selected.len() == 1)
            .and_then(|entry| {
                state.cache.iter().find(|t| {
                    t.path == entry.path && t.size == entry.size && t.modified == entry.modified
                })
            })
            .and_then(|t| t.pixels.as_ref().ok());
        self.browser
            .metadata_preview
            .set_paintable(texture.map(|(texture, _, _)| texture));
        let Some(entry) = entry else {
            self.browser.metadata_name.set_text("");
            self.browser.metadata_name.set_tooltip_text(None);
            self.browser.metadata.set_tooltip_text(None);
            self.browser.metadata.set_text("Preview unavailable");
            return;
        };
        self.browser.metadata_name.set_text(&entry.name);
        self.browser
            .metadata_name
            .set_tooltip_text(Some(&entry.path.display().to_string()));
        if selected.len() > 1 {
            self.browser.metadata.set_tooltip_text(None);
            self.browser.metadata.set_text(&format!(
                "{} selected · Preview unavailable",
                selected.len()
            ));
            return;
        }
        let detail = if entry.directory {
            "Folder · activate to browse".into()
        } else if let Some((_, dimensions, _)) = texture {
            format!("{} × {} · {}", dimensions[0], dimensions[1], entry.kind)
        } else if state
            .failed
            .lock()
            .expect("preview failures")
            .contains_key(&entry.path)
            || browser::thumbnail_route(&entry.path).is_err()
        {
            format!("{} · Preview unavailable", entry.kind)
        } else {
            format!("{} · Preview pending", entry.kind)
        };
        self.browser.metadata.set_text(&format!(
            "{}\n{}",
            detail,
            if entry.directory {
                format!("{} selected", selected.len())
            } else {
                format!(
                    "{} · {} selected",
                    glib::format_size(entry.size),
                    selected.len()
                )
            }
        ));
        self.browser
            .metadata
            .set_tooltip_text(Some(&entry.path.display().to_string()));
    }
    fn activate_browser_item(self: &Rc<Self>, at: u32) {
        self.browser.close_menus();
        let entry = self
            .browser
            .state
            .borrow()
            .visible
            .get(at as usize)
            .cloned();
        if let Some(entry) = entry {
            self.browser.primary.replace(Some(entry.path.clone()));
            if entry.directory {
                self.open_folder(entry.path.clone());
            } else if browser::image_candidate(&entry) {
                self.open_path(entry.path.clone());
            } else {
                self.browser.selection.select_item(at, true);
                self.message("Preview unavailable for this file type.");
            }
        }
    }
    pub(super) fn open_selected(self: &Rc<Self>) {
        if let Some(path) = self.browser.primary_photo() {
            self.open_path(path);
        }
    }
    pub(super) fn adjacent_image(self: &Rc<Self>, forward: bool) {
        if self.replacement_busy() {
            return;
        }
        let path = self.tabs.borrow().active().and_then(|t| t.source.clone());
        let next = path.and_then(|p| self.browser.adjacent_path(&p, forward));
        if let Some(path) = next {
            self.navigation_forward.set(forward);
            self.open_path(path);
        } else {
            self.message("No adjacent file in the current sorted / filtered folder list.");
        }
    }

    pub(super) fn warm_adjacent_photos(&self) {
        if !self.viewer.get()
            || !self.window.is_active()
            || self.pages.visible_child_name().as_deref() != Some("editor")
        {
            return;
        }
        let edge = self.view_fit_edge();
        let generation = {
            let state = self.browser.state.borrow();
            if state.requested.is_some() || state.published_generation != state.generation {
                return;
            }
            state.published_generation
        };
        let tabs = self.tabs.borrow();
        let Some(tab) = tabs.active().filter(|tab| {
            tab.viewing
                .as_ref()
                .is_some_and(|view| view.preparing.is_none())
                && tab.current.is_some()
                && tab.error.is_none()
                && tab.pending_since.is_none()
        }) else {
            return;
        };
        let key = (tab.id, generation, edge);
        if self.warmed_for.get() == Some(key) {
            return;
        }
        let Some(path) = &tab.source else { return };
        let forward = self.navigation_forward.get();
        let next = self.browser.adjacent_path(path, forward);
        let previous = self.browser.adjacent_path(path, !forward);
        let lookahead = next
            .as_ref()
            .and_then(|path| self.browser.adjacent_path(path, forward));
        let paths = [next, previous, lookahead]
            .into_iter()
            .flatten()
            .filter(|path| crate::worker::viewing::supports(path))
            .filter(|path| {
                !tabs
                    .items
                    .iter()
                    .any(|tab| tab.source.as_ref() == Some(path))
            })
            .take(2)
            .collect::<Vec<_>>();
        if paths.is_empty() || self.worker.borrow_mut().warm_fit(paths, edge) {
            self.warmed_for.set(Some(key));
        }
    }
    pub(super) fn toggle_browser_nav(&self) {
        self.browser.sidebar_entered.set(true);
        let show = !self.browser.nav.is_visible();
        if !show
            && gtk::prelude::GtkWindowExt::focus(&self.window)
                .is_some_and(|focused| focused.is_ancestor(&self.browser.nav))
        {
            self.browser.nav_toggle.grab_focus();
        }
        self.browser.nav.set_visible(show);
        self.browser.nav.set_reveal_child(show);
    }
    pub(super) fn toggle_browser_metadata(&self) {
        self.browser.nav.set_visible(true);
        self.browser.nav.set_reveal_child(true);
        self.browser.metadata_preview.grab_focus();
    }
    pub(super) fn browser_responsive(&self) {
        let width = self.window.width();
        let wide = width >= 1600;
        self.browser.location_row.set_orientation(if width < 600 {
            gtk::Orientation::Vertical
        } else {
            gtk::Orientation::Horizontal
        });
        self.browser.toolbar.set_orientation(if width <= 1024 {
            gtk::Orientation::Vertical
        } else {
            gtk::Orientation::Horizontal
        });
        let left = if wide {
            320
        } else if width <= 1024 {
            248
        } else {
            280
        };
        let previous = self.browser.navigation_default.replace(left);
        if self.browser.navigation_pane.position() == previous {
            self.browser.navigation_pane.set_position(left);
        }
        self.browser.metadata_preview.set_height_request(if wide {
            180
        } else if width <= 1024 {
            128
        } else {
            152
        });
        self.browser
            .filmstrip
            .set_height_request(if wide { 96 } else { 88 });
        if !self.browser.filmstrip_touched.get() {
            self.browser.filmstrip_requested.set(wide);
            self.browser.filmstrip.set_visible(
                wide && !self.viewer.get()
                    && self.pages.visible_child_name().as_deref() == Some("editor"),
            );
        }
        self.paint_tiles();
    }
    pub(super) fn remember_location(self: &Rc<Self>, path: PathBuf) {
        let path = if path.is_dir() {
            path
        } else if let Some(parent) = path.parent() {
            parent.to_path_buf()
        } else {
            return;
        };
        let Ok(path) = path.canonicalize() else {
            return;
        };
        if !path.is_dir() {
            return;
        }
        {
            let mut recents = self.browser.recents.borrow_mut();
            recents.retain(|p| p != &path);
            recents.insert(0, path);
            recents.truncate(8);
        }
        self.save_recents();
        self.refresh_recents();
    }
    fn save_recents(&self) {
        self.browser.recent_write_failed.set(!save_recent_locations(
            &recent_locations_file(),
            &self.browser.recents.borrow(),
        ));
    }

    pub(super) fn refresh_recents(self: &Rc<Self>) {
        let container = &self.browser.welcome_recents;
        clear_box(container);
        container.add_css_class("recent-locations");
        let label = gtk::Label::new(Some("Recent Locations"));
        label.add_css_class("muted");
        container.append(&label);
        for path in self.browser.recents.borrow().iter() {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
            let label = path.file_name().map_or_else(
                || path.display().to_string(),
                |s| s.to_string_lossy().into_owned(),
            );
            let open = gtk::Button::new();
            let content = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let icon = gtk::Image::new();
            icon.set_pixel_size(24);
            self.browser.icons.bind(&icon, path, icons::FOLDER);
            content.append(&icon);
            let labels = gtk::Box::new(gtk::Orientation::Vertical, 2);
            for text in [
                label,
                path.parent()
                    .map_or_else(String::new, |parent| parent.display().to_string()),
            ] {
                let label = gtk::Label::new(Some(&text));
                label.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
                label.set_max_width_chars(36);
                label.set_xalign(0.);
                labels.append(&label);
            }
            content.append(&labels);
            open.set_child(Some(&content));
            open.set_hexpand(true);
            open.set_tooltip_text(Some(&format!("Open {}", path.display())));
            let weak = Rc::downgrade(self);
            let p = path.clone();
            open.connect_clicked(move |_| {
                if let Some(ui) = weak.upgrade() {
                    if p.is_dir() {
                        ui.open_folder(p.clone());
                    } else {
                        ui.message("This recent location is not available.");
                    }
                }
            });
            row.append(&open);
            let remove = gtk::Button::from_icon_name("list-remove-symbolic");
            let remove_label = format!("Remove recent location {}", path.display());
            remove.set_tooltip_text(Some(&remove_label));
            remove.update_property(&[gtk::accessible::Property::Label(&remove_label)]);
            let weak = Rc::downgrade(self);
            let p = path.clone();
            remove.connect_clicked(move |_| {
                if let Some(ui) = weak.upgrade() {
                    ui.browser.recents.borrow_mut().retain(|x| x != &p);
                    ui.save_recents();
                    ui.refresh_recents();
                }
            });
            row.append(&remove);
            container.append(&row);
        }
        if self.browser.recents.borrow().is_empty() {
            container.append(&gtk::Label::new(Some("Folders you open will appear here.")));
        }
        if self.browser.recent_write_failed.get() {
            container.append(&gtk::Label::new(Some(
                "Recent locations couldn’t be saved.",
            )));
        }
    }
}

fn recent_locations_file() -> PathBuf {
    std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| glib::home_dir().join(".local/state"))
        .join("visualysium/recent_locations.json")
}

fn load_recent_locations(file: &std::path::Path) -> Vec<PathBuf> {
    use std::io::Read;
    let mut text = String::new();
    if std::fs::File::open(file)
        .and_then(|file| file.take(131_073).read_to_string(&mut text))
        .is_err()
        || text.len() > 131_072
    {
        return Vec::new();
    }
    let Some(list) = text
        .trim()
        .strip_prefix('{')
        .and_then(|text| text.strip_suffix('}'))
        .and_then(|text| text.trim().strip_prefix("\"version\""))
        .and_then(|text| text.trim_start().strip_prefix(':'))
        .and_then(|text| text.trim_start().strip_prefix('1'))
        .and_then(|text| text.trim_start().strip_prefix(','))
        .and_then(|text| text.trim_start().strip_prefix("\"locations\""))
        .and_then(|text| text.trim_start().strip_prefix(':'))
    else {
        return Vec::new();
    };
    let Some(list) = list
        .trim()
        .strip_prefix('[')
        .and_then(|list| list.strip_suffix(']'))
    else {
        return Vec::new();
    };
    let mut paths = Vec::new();
    if !list.trim().is_empty() {
        for item in list.split(',') {
            let Some(uri) = item
                .trim()
                .strip_prefix('"')
                .and_then(|item| item.strip_suffix('"'))
            else {
                return Vec::new();
            };
            if !uri.starts_with("file:///")
                || uri.contains(['"', '\\'])
                || uri.chars().any(char::is_control)
            {
                return Vec::new();
            }
            if let Some(path) = gio::File::for_uri(uri)
                .path()
                .filter(|path| path.is_absolute())
            {
                let keep = match path.metadata() {
                    Ok(metadata) => metadata.is_dir(),
                    Err(error) => error.kind() != std::io::ErrorKind::NotFound,
                };
                if keep && paths.len() < 8 && !paths.contains(&path) {
                    paths.push(path);
                }
            }
        }
    }
    paths
}

fn save_recent_locations(file: &std::path::Path, paths: &[PathBuf]) -> bool {
    let locations = paths
        .iter()
        .map(|path| {
            format!(
                "\"{}\"",
                gio::File::for_path(path).uri().replace(',', "%2C")
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    file.parent()
        .is_some_and(|parent| std::fs::create_dir_all(parent).is_ok())
        && glib::file_set_contents(
            file,
            format!("{{\"version\": 1, \"locations\": [{locations}]}}\n").as_bytes(),
        )
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pictures_resolver_uses_first_browsable_candidate() {
        let home = std::env::temp_dir().join(format!("vlys-pictures-{}", std::process::id()));
        let special = home.join("Special");
        let pictures = home.join("Pictures");
        std::fs::create_dir_all(&pictures).unwrap();
        std::fs::write(&special, b"not a folder").unwrap();
        assert_eq!(
            pictures_default(Some(special.clone()), home.clone()),
            Some(pictures.clone())
        );
        std::fs::remove_file(&special).unwrap();
        std::fs::create_dir(&special).unwrap();
        assert_eq!(
            pictures_default(Some(special.clone()), home.clone()),
            Some(special)
        );
        std::fs::remove_dir(&pictures).unwrap();
        assert_eq!(pictures_default(None, home.clone()), Some(home.clone()));
        std::fs::remove_dir_all(&home).unwrap();
        assert_eq!(pictures_default(None, home), None);
    }

    #[test]
    fn history_only_moves_when_navigation_is_confirmed() {
        let mut history = LocationHistory::default();
        for path in ["/one", "/two", "/three", "/three"] {
            history.confirm(path.into(), None);
        }
        assert_eq!(history.entries.len(), 3);
        let back = history.target(-1);
        assert_eq!(back, Some(1));
        assert_eq!(history.cursor, 2, "failed request must leave cursor alone");
        history.confirm("/two".into(), back);
        assert_eq!(history.target(1), Some(2));
        history.confirm("/four".into(), None);
        assert_eq!(history.entries.len(), 3);
        assert_eq!(history.entries[2].path, PathBuf::from("/four"));
        assert_eq!(history.target(1), None);
    }

    #[test]
    fn breadcrumb_overflow_preserves_order_root_and_terminal_segment() {
        let parts = breadcrumb_parts(std::path::Path::new("/home/photos/trip"));
        let (start, end) = crumb_visibility(&[32, 60, 65, 55], 150);
        assert_eq!(
            parts[start..end],
            [PathBuf::from("/home"), PathBuf::from("/home/photos")]
        );
        assert_eq!(crumb_visibility(&[32, 60, 65, 55], 400), (4, 4));
        assert_eq!(crumb_visibility(&[32, 60, 65, 400], 105), (0, 3));
    }

    #[test]
    fn zoom_ladder_clamps_and_remembers_grid_width() {
        let mut zoom = BrowserZoom::default();
        assert_eq!(zoom.grid_width(), 144);
        zoom.step(-10);
        for width in GRID_WIDTHS {
            assert_eq!((zoom.mode(), zoom.grid_width()), (0, width));
            zoom.step(1);
        }
        assert_eq!(zoom.mode(), 1);
        zoom.step(1);
        assert_eq!(zoom.mode(), 2);
        zoom.step(5);
        assert_eq!(zoom.mode(), 2);
        zoom.step(-1);
        assert_eq!(zoom.mode(), 1);
        zoom.step(-1);
        assert_eq!((zoom.mode(), zoom.grid_width()), (0, 96));
        zoom.step(-2);
        zoom.select_mode(2);
        zoom.select_mode(0);
        assert_eq!((zoom.mode(), zoom.grid_width()), (0, 144));
    }

    #[test]
    fn smooth_zoom_retains_fraction_and_coalesces_at_most_one_step() {
        let mut zoom = SmoothZoom::default();
        let now = Instant::now();
        let later = |ms| now + Duration::from_millis(ms);
        zoom.input(0.5, now);
        assert_eq!(zoom.take_step(now), None);
        zoom.input(0.75, later(10));
        assert_eq!(zoom.take_step(later(10)), Some(1));
        zoom.input(0.75, later(15));
        zoom.input(3., later(20));
        assert_eq!(zoom.take_step(later(89)), None);
        assert_eq!(zoom.take_step(later(90)), Some(1));
        assert_eq!(zoom.take_step(later(170)), None);
        zoom.input(0.75, later(171));
        zoom.input(-0.5, later(172));
        assert_eq!(zoom.take_step(later(172)), None);
        zoom.input(-0.5, later(352));
        assert_eq!(zoom.take_step(later(352)), None);
    }

    #[test]
    fn sort_criterion_and_direction_commit_independently() {
        let initial = Sorting::default();
        assert_eq!(initial.commit(0), initial);
        let sorting = initial.commit(5).commit(2);
        assert!(SORT_KEYS[sorting.criterion] == Sort::Type);
        assert!(sorting.descending);
        assert_eq!(
            sorting.commit(4),
            Sorting {
                criterion: 2,
                descending: false
            }
        );
    }
    #[test]
    fn recent_store_round_trips_and_prunes_missing_and_duplicate_folders() {
        let root = std::env::temp_dir().join(glib::uuid_string_random().as_str());
        let first = root.join("Photos, 2026");
        let second = root.join("Family \"photos\"");
        let missing = root.join("missing");
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        let file = root.join("recent_locations.json");
        assert!(save_recent_locations(
            &file,
            &[first.clone(), missing, second.clone(), first.clone()]
        ));
        assert_eq!(load_recent_locations(&file), [first, second]);
        std::fs::write(&file, "{\"version\": 9, \"locations\": []}").unwrap();
        assert!(load_recent_locations(&file).is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn thumbnail_completion_survives_view_churn_but_not_identity_changes() {
        let entry = std::sync::Arc::new(Entry {
            path: "image.png".into(),
            name: "image.png".into(),
            kind: "PNG".into(),
            directory: false,
            size: 10,
            modified: None,
        });
        let snapshot = std::sync::Arc::new(bw::Snapshot {
            failures: Default::default(),
            view: Default::default(),
            entries: std::sync::Arc::new(vec![entry.clone()]),
            visible: std::sync::Arc::new(vec![entry.clone()]),
            positions: HashMap::from([(entry.path.clone(), 0)]),
            image_positions: HashMap::from([(entry.path.clone(), 0)]),
            kinds: vec![],
        });
        let mut state = Folder {
            published_folder_epoch: 1,
            generation: 2,
            entries: snapshot.entries.clone(),
            visible: snapshot.visible.clone(),
            snapshot: Some(snapshot),
            ..Default::default()
        };
        let mut request = tw::Request {
            serial: 1,
            folder: 1,
            entry: entry.clone(),
            cancel: CancelToken::default(),
        };
        assert!(state.accepts_thumbnail(&request));
        state.generation += 1;
        state.visible = Default::default();
        assert!(state.accepts_thumbnail(&request));
        state.published_folder_epoch += 1;
        assert!(!state.accepts_thumbnail(&request));
        request.folder = state.published_folder_epoch;
        request.entry = std::sync::Arc::new(Entry {
            size: 11,
            ..(*entry).clone()
        });
        assert!(
            !state.accepts_thumbnail(&request),
            "changed file facts reject old pixels"
        );
        request.entry = entry;
        request.cancel.cancel();
        assert!(
            !state.accepts_thumbnail(&request),
            "cancelled decode never publishes"
        );
    }
    #[test]
    fn changed_tree_retry_reconciles_paths_and_preserves_directory_identity() {
        let root = std::env::temp_dir().join(format!("vlys-t041-tree-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        for i in 0..260 {
            std::fs::create_dir_all(root.join(format!("d{i:03}"))).unwrap();
        }
        let object = Directory::object(root.clone());
        let mut worker = bw::BrowserWorker::new();
        let mut load = |serial| {
            worker.enqueue(bw::Request {
                serial,
                folder: 0,
                path: root.clone(),
                cancel: CancelToken::default(),
                task: bw::Task::Tree,
            });
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if let Some(done) = worker.poll() {
                    let bw::Output::Tree(snapshot) = done.result.unwrap() else {
                        panic!("tree")
                    };
                    break TreeStaging {
                        request: done.request,
                        snapshot,
                        object: object.clone(),
                        at: 0,
                    };
                }
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        let mut retired = VecDeque::new();
        let mut first = load(1);
        for _ in 0..128 {
            assert!(!first.advance(&mut retired));
        }
        first.request.cancel.cancel();
        let children = object.borrow::<Directory>().children.clone();
        assert_eq!(children.n_items(), 128);
        let retained = children.item(1).unwrap();
        let nested = retained
            .downcast_ref::<glib::BoxedAnyObject>()
            .unwrap()
            .borrow::<Directory>()
            .children
            .clone();
        nested.append(&Directory::object(root.join("d001/nested")));
        std::fs::create_dir(root.join("a")).unwrap();
        let mut retry = load(2);
        let mut complete = false;
        for _ in 0..600 {
            if retry.advance(&mut retired) {
                complete = true;
                break;
            }
        }
        assert!(complete, "reconciliation must terminate");
        let actual = (0..children.n_items())
            .map(|i| {
                children
                    .item(i)
                    .and_downcast::<glib::BoxedAnyObject>()
                    .unwrap()
                    .borrow::<Directory>()
                    .path
                    .clone()
            })
            .collect::<Vec<_>>();
        let expected = std::iter::once(root.join("a"))
            .chain((0..260).map(|i| root.join(format!("d{i:03}"))))
            .collect::<Vec<_>>();
        assert_eq!(actual, expected, "no omitted, duplicate or vanished paths");
        assert_eq!(children.item(2).unwrap(), retained);
        assert_eq!(nested.n_items(), 1, "expanded descendants survive");
        std::fs::remove_dir(root.join("d000")).unwrap();
        std::fs::remove_dir(root.join("d259")).unwrap();
        let mut retry = load(3);
        for _ in 0..64 {
            assert!(!retry.advance(&mut retired));
        }
        retry.request.cancel.cancel();
        let mut retry = load(4);
        for _ in 0..600 {
            if retry.advance(&mut retired) {
                break;
            }
        }
        assert_eq!(children.n_items(), 259, "vanished head and tail removed");
        assert_eq!(children.item(1).unwrap(), retained);
        assert_eq!(
            children
                .item(258)
                .unwrap()
                .downcast::<glib::BoxedAnyObject>()
                .unwrap()
                .borrow::<Directory>()
                .path,
            root.join("d258")
        );
        std::fs::remove_dir_all(&root).unwrap();
        // Retrying a shorter and then empty snapshot also removes the old tail.
        retry.snapshot = std::sync::Arc::new(bw::Snapshot {
            failures: Default::default(),
            view: Default::default(),
            entries: Default::default(),
            visible: Default::default(),
            positions: Default::default(),
            image_positions: Default::default(),
            kinds: Vec::new(),
        });
        retry.at = 0;
        for _ in 0..=260 {
            if retry.advance(&mut retired) {
                break;
            }
        }
        assert_eq!(children.n_items(), 0);
    }
    #[test]
    fn refresh_reuses_identity_and_invalidates_changes_vanished_files_and_folders() {
        let entry = |path: &str, size, modified| Entry {
            path: path.into(),
            name: path.into(),
            kind: "PNG".into(),
            directory: false,
            size,
            modified,
        };
        let entry = |path: &str, size, modified| std::sync::Arc::new(entry(path, size, modified));
        let now = std::time::SystemTime::now();
        let original = [
            entry("same.png", 10, Some(now)),
            entry("size.png", 10, Some(now)),
            entry("time.png", 10, Some(now)),
            entry("gone.png", 10, Some(now)),
        ];
        let mut state = Folder::default();
        for e in &original {
            state.cache.push_back(Thumbnail {
                path: e.path.clone(),
                size: e.size,
                modified: e.modified,
                pixels: Err("controlled cache entry; no GTK required".into()),
                revealed: Cell::new(false),
            });
        }
        state.retain_thumbnails(
            &[
                original[0].clone(),
                entry("size.png", 11, Some(now)),
                entry("time.png", 10, None),
            ],
            false,
        );
        assert_eq!(state.cache.len(), 1);
        assert_eq!(state.cache[0].path, PathBuf::from("same.png"));
        state.retain_thumbnails(&original, true);
        assert!(state.cache.is_empty());
    }
    #[test]
    fn failure_markers_survive_texture_eviction_and_interaction_cancellation() {
        let mut state = Folder::default();
        state
            .failed
            .lock()
            .unwrap()
            .insert("bad.png".into(), "budget".into());
        state.cache.clear();
        state.thumb_cancel.cancel();
        state.thumb_cancel = CancelToken::default();
        assert_eq!(
            state
                .failed
                .lock()
                .unwrap()
                .get(std::path::Path::new("bad.png"))
                .map(String::as_str),
            Some("budget")
        );
    }
    #[test]
    fn cancelled_and_replaced_folder_results_cannot_replace_current_facts() {
        let mut state = Folder {
            generation: 3,
            ..Default::default()
        };
        assert!(state.accepts(3));
        assert!(!state.accepts(2));
        state.cancel.cancel();
        assert!(!state.accepts(3));
        state.cancel = CancelToken::default();
        state.generation += 1;
        assert!(!state.accepts(3));
        assert!(state.accepts(4));
    }
}
