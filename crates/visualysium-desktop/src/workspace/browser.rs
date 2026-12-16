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
    edge: Option<u32>,
    pixels: Result<(gdk::Texture, [u32; 2], String), String>,
}
type ThumbnailVariant = (u64, Option<std::time::SystemTime>, Option<u32>);
type ThumbnailLink = Option<usize>;

#[derive(Default)]
struct ThumbnailCache {
    paths: HashMap<PathBuf, HashMap<ThumbnailVariant, usize>>,
    slots: Vec<Option<ThumbnailNode>>,
    free: Vec<usize>,
    oldest: ThumbnailLink,
    newest: ThumbnailLink,
}

struct ThumbnailNode {
    thumbnail: Thumbnail,
    older: ThumbnailLink,
    newer: ThumbnailLink,
}

impl ThumbnailCache {
    fn index(&self, entry: &Entry, edge: Option<u32>) -> Option<usize> {
        self.paths
            .get(&entry.path)?
            .get(&(entry.size, entry.modified, edge))
            .copied()
    }

    fn get(&self, entry: &Entry, edge: Option<u32>) -> Option<&Thumbnail> {
        Some(&self.node(self.index(entry, edge)?).thumbnail)
    }

    fn touch(&mut self, entry: &Entry, edge: Option<u32>) -> Option<&Thumbnail> {
        let index = self.index(entry, edge)?;
        if self.newest != Some(index) {
            self.unlink(index);
            self.link_newest(index);
        }
        Some(&self.node(index).thumbnail)
    }

    fn variants<'a>(&'a self, entry: &'a Entry) -> impl Iterator<Item = &'a ThumbnailNode> {
        self.paths
            .get(&entry.path)
            .into_iter()
            .flatten()
            .filter(move |&(&(size, modified, _), _)| {
                size == entry.size && modified == entry.modified
            })
            .map(|(_, &index)| self.node(index))
    }

    fn node(&self, index: usize) -> &ThumbnailNode {
        self.slots[index].as_ref().expect("thumbnail LRU slot")
    }

    fn node_mut(&mut self, index: usize) -> &mut ThumbnailNode {
        self.slots[index].as_mut().expect("thumbnail LRU slot")
    }

    fn unlink(&mut self, index: usize) {
        let ThumbnailNode { older, newer, .. } = *self.node(index);
        if let Some(older) = older {
            self.node_mut(older).newer = newer;
        } else {
            self.oldest = newer;
        }
        if let Some(newer) = newer {
            self.node_mut(newer).older = older;
        } else {
            self.newest = older;
        }
    }

    fn link_newest(&mut self, index: usize) {
        let newest = self.newest;
        let node = self.node_mut(index);
        node.older = newest;
        node.newer = None;
        if let Some(newest) = newest {
            self.node_mut(newest).newer = Some(index);
        } else {
            self.oldest = Some(index);
        }
        self.newest = Some(index);
    }

    fn remove(&mut self, index: usize) {
        self.unlink(index);
        let thumbnail = self.slots[index]
            .take()
            .expect("thumbnail LRU slot")
            .thumbnail;
        let variants = self.paths.get_mut(&thumbnail.path).expect("thumbnail path");
        variants.remove(&(thumbnail.size, thumbnail.modified, thumbnail.edge));
        if variants.is_empty() {
            self.paths.remove(&thumbnail.path);
        }
        self.free.push(index);
    }

    fn evict_oldest(&mut self) -> bool {
        let Some(index) = self.oldest else {
            return false;
        };
        self.remove(index);
        true
    }

    fn insert(&mut self, thumbnail: Thumbnail) {
        let variant = (thumbnail.size, thumbnail.modified, thumbnail.edge);
        if let Some(&index) = self
            .paths
            .get(&thumbnail.path)
            .and_then(|variants| variants.get(&variant))
        {
            self.remove(index);
        } else if self.slots.len() == 512 && self.free.is_empty() {
            self.evict_oldest();
        }
        let index = self.free.pop().unwrap_or_else(|| {
            self.slots.push(None);
            self.slots.len() - 1
        });
        self.paths
            .entry(thumbnail.path.clone())
            .or_default()
            .insert(variant, index);
        self.slots[index] = Some(ThumbnailNode {
            thumbnail,
            older: None,
            newer: None,
        });
        self.link_newest(index);
    }

    fn retain(&mut self, mut keep: impl FnMut(&Thumbnail) -> bool) {
        for index in 0..self.slots.len() {
            if self.slots[index]
                .as_ref()
                .is_some_and(|node| !keep(&node.thumbnail))
            {
                self.remove(index);
            }
        }
    }
}
pub(super) type FileSignature = (PathBuf, u64, Option<std::time::SystemTime>);
pub(super) type PreviewPixels = (gdk::Texture, [u32; 2], String);

#[derive(Default)]
struct PreviewDecode {
    target: Option<(FileSignature, u32)>,
    since: Option<Instant>,
    wake: Option<glib::SourceId>,
    active: Option<(u64, CancelToken)>,
    pixels: Option<(FileSignature, PreviewPixels)>,
    failed: bool,
}

fn preview_edge(width: i32, height: i32, scale: i32, source: Option<[u32; 2]>) -> u32 {
    let (width, height) = (f64::from(width.max(0)), f64::from(height.max(0)));
    let source_edge = source.map(|[w, h]| w.max(h));
    let fitted = source.map_or(width.max(height), |[w, h]| {
        (width / f64::from(w.max(1))).min(height / f64::from(h.max(1))) * f64::from(w.max(h))
    });
    ((fitted * f64::from(scale)).ceil() as u32)
        .div_ceil(128)
        .saturating_mul(128)
        .min(2048)
        .min(source_edge.unwrap_or(2048))
}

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

fn scroll_ring(
    first: usize,
    last: usize,
    columns: usize,
    forward: bool,
    len: usize,
) -> impl Iterator<Item = usize> {
    let before = (first.saturating_sub(columns * 2)..first).rev();
    let after = last + 1..(last + 1 + columns * 2).min(len);
    let (before_first, before_last) = if forward {
        (None, Some(before))
    } else {
        (Some(before), None)
    };
    before_first
        .into_iter()
        .flatten()
        .chain(after)
        .chain(before_last.into_iter().flatten())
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
    thumb_pending: HashMap<FileSignature, (CancelToken, bool)>,
    cache: ThumbnailCache,
    prefetch_view: Option<(usize, usize, usize, bool)>,
    prefetch_failed: HashSet<PathBuf>,
    pressure_retries: HashSet<(FileSignature, Option<u32>)>,
    message: String,
}
impl Folder {
    fn retain_thumbnails(&mut self, entries: &[std::sync::Arc<Entry>], folder: &std::path::Path) {
        self.cache.retain(|thumbnail| {
            thumbnail.path.parent() != Some(folder)
                || lookup_entry(entries, &thumbnail.path).is_some_and(|entry| {
                    !entry.directory
                        && entry.size == thumbnail.size
                        && entry.modified == thumbnail.modified
                })
        });
    }

    fn insert_thumbnail(&mut self, request: &tw::Request, pixels: PreviewPixels) {
        self.cache.insert(Thumbnail {
            path: request.entry.path.clone(),
            size: request.entry.size,
            modified: request.entry.modified,
            edge: request.edge,
            pixels: Ok(pixels),
        });
    }

    fn relieve_thumbnail_pressure(&mut self, request: &tw::Request) -> bool {
        let key = (signature(&request.entry), request.edge);
        if !self.pressure_retries.insert(key) {
            return false;
        }
        for _ in 0..64 {
            if !self.cache.evict_oldest() {
                break;
            }
        }
        true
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
const FIRST_MODEL_BATCH: u32 = 64;
const MODEL_BATCH: u32 = 512;

struct PreviousRows {
    model: Option<gtk::StringList>,
    selection: gtk::Bitset,
    paths: Vec<PathBuf>,
    primary: Option<PathBuf>,
    anchor: Option<PathBuf>,
}

fn append_indices(model: &gtk::StringList, indices: impl Iterator<Item = u32>) {
    let strings: Vec<_> = indices.map(|index| index.to_string()).collect();
    let refs: Vec<_> = strings.iter().map(String::as_str).collect();
    model.splice(model.n_items(), 0, &refs);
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
    film_items: gtk::NoSelection,
    preview_pane: gtk::Paned,
    preview_allocation: Cell<(i32, i32, i32)>,
    preview_user_size: Cell<bool>,
    publishing: Cell<bool>,
    publish_tick_active: Cell<bool>,
    publish_selection: RefCell<Option<gtk::Bitset>>,
    publish_anchor: Cell<Option<u32>>,
    search_anchor: RefCell<Option<PathBuf>>,
    listing_hidden: Cell<bool>,
    previous_rows: RefCell<Option<PreviousRows>>,
    partial_rows: Cell<bool>,
    drawn_location: RefCell<Option<PathBuf>>,
    retired: RefCell<VecDeque<gtk::StringList>>,
    retired_directories: RefCell<VecDeque<glib::BoxedAnyObject>>,
    search: gtk::SearchEntry,
    search_focused: Cell<bool>,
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
    toolbar_commands: gtk::Box,
    metadata_preview: gtk::Picture,
    preview_decode: RefCell<PreviewDecode>,
    thumb_frame_pending: Cell<Option<u64>>,
    selection_count: gtk::Label,
    selection_tools: gtk::Box,
    open_selection: gtk::Button,
    scroll: gtk::ScrolledWindow,
    empty: gtk::Label,
    roots: gio::ListStore,
    tree_scroll: gtk::ScrolledWindow,
    tree_selection: gtk::NoSelection,
    tree_reveal: RefCell<Option<gtk::TreeListRow>>,
    tree_rows: RefCell<Vec<glib::WeakRef<gtk::ListItem>>>,
    pub welcome_recents: gtk::Box,
    pub recent_folder_open: RefCell<Option<(PathBuf, Instant)>>,
    recents: RefCell<Vec<PathBuf>>,
    primary: RefCell<Option<PathBuf>>,
    file_focus: RefCell<Option<(PathBuf, glib::WeakRef<gtk::Widget>)>>,
    file_rows: RefCell<HashMap<usize, glib::WeakRef<gtk::ListItem>>>,
    state: RefCell<Folder>,
    tiles: RefCell<HashMap<usize, glib::WeakRef<gtk::ListItem>>>,
    scroll_state: ScrollState,
    tree_requests: RefCell<HashMap<u64, glib::BoxedAnyObject>>,
    tree_serial: Cell<u64>,
    tree_staging: RefCell<VecDeque<TreeStaging>>,
    listing_listener: RefCell<Option<glib::JoinHandle<()>>>,
    changing: Cell<bool>,
    pub filmstrip_requested: Cell<bool>,
    film_source: RefCell<Option<PathBuf>>,
    film_reveal: Cell<Option<u32>>,
}

const SCROLL_SETTLE_MS: u64 = 80;

#[derive(Default)]
struct ScrollState {
    active_until: Cell<Option<Instant>>,
    last_value: Cell<f64>,
    tooltips_dirty: Cell<bool>,
    tiles_dirty: Cell<bool>,
    settle_source: RefCell<Option<glib::SourceId>>,
}

impl ScrollState {
    fn is_active_at(&self, now: Instant) -> bool {
        self.active_until.get().is_some_and(|until| now < until)
    }

    fn note_scroll_delta(&self, value: f64, now: Instant) -> bool {
        let previous = self.last_value.replace(value);
        if (value - previous).abs() < 1.0 {
            return false;
        }
        self.active_until
            .set(Some(now + Duration::from_millis(SCROLL_SETTLE_MS)));
        true
    }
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

fn browser_disclosure(label: &str, name: &str, body: &impl IsA<gtk::Widget>) -> gtk::Expander {
    let disclosure = gtk::Expander::new(Some(label));
    disclosure.set_expanded(true);
    disclosure.set_widget_name(name);
    disclosure.add_css_class("browser-disclosure");
    disclosure.set_child(Some(body));
    disclosure.connect_expanded_notify(|header| {
        if !header.is_expanded()
            && header
                .root()
                .and_downcast::<gtk::Window>()
                .and_then(|window| gtk::prelude::GtkWindowExt::focus(&window))
                .is_none_or(|focus| focus.is_ancestor(header))
        {
            header.grab_focus();
        }
    });
    disclosure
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
        search.set_width_chars(0);
        search.set_max_width_chars(0);
        search.set_size_request(-1, 32);
        search.set_halign(gtk::Align::End);
        search.set_placeholder_text(Some("Search"));
        search.update_property(&[gtk::accessible::Property::Label("Search filenames")]);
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
        let toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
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
        view_commands.set_hexpand(true);
        view_commands.set_halign(gtk::Align::End);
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
        let places = gtk::Box::new(gtk::Orientation::Vertical, 0);
        places.set_widget_name("browser-places");
        let places_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .margin_bottom(4)
            .child(&places)
            .build();
        let places_section =
            browser_disclosure("Places", "browser-places-disclosure", &places_scroll);
        nav_content.append(&places_section);
        let tree_scroll = gtk::ScrolledWindow::builder()
            .vexpand(true)
            .hscrollbar_policy(gtk::PolicyType::Automatic)
            .build();
        let folders = browser_disclosure("Folders", "browser-folders-disclosure", &tree_scroll);
        folders.set_vexpand(true);
        let preview_pane = gtk::Paned::new(gtk::Orientation::Vertical);
        preview_pane.set_widget_name("browser-tree-preview");
        preview_pane.set_resize_start_child(true);
        preview_pane.set_resize_end_child(false);
        preview_pane.set_shrink_start_child(false);
        preview_pane.set_shrink_end_child(false);
        preview_pane.set_start_child(Some(&folders));
        preview_pane.set_vexpand(true);
        nav_content.append(&preview_pane);
        nav.set_child(Some(&nav_content));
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
        selection_count.set_hexpand(true);
        selection_count.set_xalign(0.);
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
        metadata_preview.set_content_fit(gtk::ContentFit::Contain);
        metadata_preview.set_can_shrink(true);
        metadata_preview.set_focusable(false);
        metadata_preview.set_vexpand(true);
        metadata_preview.set_widget_name("browser-selected-preview");
        let metadata_name = gtk::Label::new(None);
        metadata_name.add_css_class("heading");
        metadata_name.set_xalign(0.);
        metadata_name.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        metadata_name.set_width_chars(1);
        metadata_name.set_max_width_chars(28);
        metadata_name.set_widget_name("browser-preview-name");
        metadata_content.append(&metadata_preview);
        metadata_content.append(&metadata_name);
        metadata_content.append(&metadata);
        let metadata_scroll = gtk::ScrolledWindow::builder()
            .child(&metadata_content)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .build();
        metadata_scroll.set_widget_name("browser-preview-panel");
        let preview = browser_disclosure("Preview", "browser-preview-disclosure", &metadata_scroll);
        preview_pane.set_end_child(Some(&preview));
        let saved_split = Rc::new(Cell::new(None));
        for section in [&places_section, &folders, &preview] {
            let pane = preview_pane.downgrade();
            let folders = folders.downgrade();
            let preview = preview.downgrade();
            let places = places_section.downgrade();
            let saved_split = saved_split.clone();
            section.connect_expanded_notify(move |_| {
                let (Some(pane), Some(folders), Some(preview), Some(places)) = (
                    pane.upgrade(),
                    folders.upgrade(),
                    preview.upgrade(),
                    places.upgrade(),
                ) else {
                    return;
                };
                let both = folders.is_expanded() && preview.is_expanded();
                let places_only =
                    !folders.is_expanded() && !preview.is_expanded() && places.is_expanded();
                places.set_vexpand(places_only);
                pane.set_vexpand(!places_only);
                if places.is_expanded() {
                    pane.remove_css_class("browser-places-collapsed");
                } else {
                    pane.add_css_class("browser-places-collapsed");
                }
                let mut child = pane.first_child();
                while let Some(widget) = child {
                    if widget.css_name() == "separator" {
                        widget.set_can_target(both);
                        widget.set_focusable(both);
                        break;
                    }
                    child = widget.next_sibling();
                }
                if both {
                    pane.remove_css_class("browser-split-collapsed");
                    if let Some(position) = saved_split.take() {
                        pane.set_position(position);
                    }
                } else {
                    if saved_split.get().is_none() {
                        saved_split.set(Some(pane.position()));
                    }
                    pane.add_css_class("browser-split-collapsed");
                    pane.set_position(if folders.is_expanded() {
                        pane.height()
                    } else {
                        0
                    });
                }
                pane.set_resize_start_child(folders.is_expanded() && !preview.is_expanded());
                pane.set_resize_end_child(preview.is_expanded());
            });
        }
        main.set_end_child(Some(&center));
        root.append(&main);
        let filmstrip = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Automatic)
            .vscrollbar_policy(gtk::PolicyType::Never)
            .height_request(72)
            .valign(gtk::Align::End)
            .halign(gtk::Align::Fill)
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
            publishing: Cell::new(false),
            publish_tick_active: Cell::default(),
            publish_selection: RefCell::default(),
            publish_anchor: Cell::default(),
            search_anchor: RefCell::default(),
            listing_hidden: Cell::default(),
            previous_rows: RefCell::default(),
            partial_rows: Cell::default(),
            drawn_location: RefCell::default(),
            retired: RefCell::new(VecDeque::new()),
            retired_directories: RefCell::new(VecDeque::new()),
            search,
            search_focused: Cell::new(false),
            sorting: Cell::default(),
            zoom: Cell::default(),
            smooth: Cell::default(),
            nav,
            navigation_pane: main,
            navigation_default: Cell::new(280),
            preview_pane,
            preview_allocation: Cell::new((0, 0, 0)),
            preview_user_size: Cell::new(false),
            film_items: gtk::NoSelection::new(None::<gtk::StringList>),
            metadata,
            metadata_name,
            metadata_preview,
            preview_decode: RefCell::default(),
            thumb_frame_pending: Cell::default(),
            location_row,
            toolbar,
            toolbar_commands: view_commands,
            selection_count,
            selection_tools,
            open_selection,
            scroll,
            empty,
            roots: gio::ListStore::new::<glib::BoxedAnyObject>(),
            tree_scroll,
            tree_selection: gtk::NoSelection::new(None::<gio::ListStore>),
            tree_reveal: RefCell::default(),
            tree_rows: RefCell::default(),
            welcome_recents: gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .name("welcome-recents")
                .css_classes(["recent-locations"])
                .build(),
            recent_folder_open: RefCell::new(None),
            recents: RefCell::new(load_recent_locations(&recent_locations_file())),
            primary: RefCell::new(None),
            file_focus: RefCell::new(None),
            file_rows: RefCell::new(HashMap::new()),
            state: RefCell::new(Folder::default()),
            tiles: RefCell::new(HashMap::new()),
            scroll_state: ScrollState::default(),
            tree_requests: RefCell::new(HashMap::new()),
            tree_serial: Cell::new(0),
            tree_staging: RefCell::default(),
            listing_listener: RefCell::default(),
            changing: Cell::new(false),
            filmstrip_requested: Cell::new(true),
            film_source: RefCell::new(None),
            film_reveal: Cell::new(None),
        }
    }
    pub(super) fn is_scrolling(&self) -> bool {
        self.scroll_state.is_active_at(Instant::now())
    }
    pub fn selected(&self) -> Vec<PathBuf> {
        if self.listing_hidden.get() {
            return Vec::new();
        }
        self.model_selection()
    }

    fn model_selection(&self) -> Vec<PathBuf> {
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
        if self.listing_hidden.get() {
            return Vec::new();
        }
        let state = self.state.borrow();
        let bits = self.selection.selection();
        (0..bits.size())
            .filter_map(|i| state.visible.get(bits.nth(i as u32) as usize))
            .filter(|entry| browser::image_candidate(entry))
            .map(|entry| entry.path.clone())
            .collect()
    }

    pub(super) fn primary_photo(&self) -> Option<PathBuf> {
        if self.listing_hidden.get() {
            return None;
        }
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
        if self.listing_hidden.get() || self.selection.selection().size() != 1 {
            return None;
        }
        let state = self.state.borrow();
        let bits = self.selection.selection();
        (0..bits.size())
            .filter_map(|i| state.visible.get(bits.nth(i as u32) as usize))
            .find(|e| browser::image_candidate(e))
            .cloned()
    }
    fn activatable_preview(&self) -> Option<std::sync::Arc<Entry>> {
        self.preview_entry()
            .filter(|entry| browser::thumbnail_route(&entry.path).is_ok())
    }
    fn set_preview_focusable(&self, eligible: bool) {
        if !eligible && self.metadata_preview.has_focus() {
            self.focus_files();
        }
        self.metadata_preview.set_focusable(eligible);
    }
    fn bound_tiles(&self) -> Vec<gtk::ListItem> {
        self.tiles
            .borrow()
            .values()
            .filter_map(glib::WeakRef::upgrade)
            .collect()
    }

    fn bound_rows(&self) -> Vec<gtk::ListItem> {
        self.file_rows
            .borrow()
            .values()
            .filter_map(glib::WeakRef::upgrade)
            .collect()
    }

    fn item_entry(&self, item: &gtk::ListItem) -> Option<std::sync::Arc<Entry>> {
        let at = item
            .item()?
            .downcast::<gtk::StringObject>()
            .ok()?
            .string()
            .parse::<usize>()
            .ok()?;
        let state = self.state.borrow();
        if item
            .child()
            .is_some_and(|tile| tile.has_css_class("film-tile"))
        {
            state.snapshot.as_ref()?.visible.get(at).cloned()
        } else {
            state.visible.get(at).cloned()
        }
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

    pub(super) fn focus_search(&self) {
        self.close_menus();
        self.search_focused.set(true);
        self.search.add_css_class("search-active");
        self.search.grab_focus();
        self.search.select_region(0, -1);
    }

    pub(super) fn focus_files(&self) -> bool {
        self.files_view().grab_focus()
    }

    fn restore_rows(&self) {
        if let Some(previous) = self.previous_rows.take() {
            self.changing.set(true);
            self.publishing.set(false);
            let mut state = self.state.borrow_mut();
            state.visible = state
                .snapshot
                .as_ref()
                .map_or_else(Default::default, |snapshot| snapshot.visible.clone());
            drop(state);
            self.selection.set_model(previous.model.as_ref());
            self.selection.set_selection(
                &previous.selection,
                &gtk::Bitset::new_range(0, self.selection.n_items()),
            );
            self.primary.replace(previous.primary);
            let anchor = previous.anchor.as_ref().and_then(|path| {
                self.state
                    .borrow()
                    .snapshot
                    .as_ref()?
                    .positions
                    .get(path)
                    .copied()
            });
            self.changing.set(false);
            self.listing_hidden.set(false);
            self.publish_selection.take();
            self.publish_anchor.set(None);
            self.publishing
                .set((self.selection.n_items() as usize) < self.state.borrow().visible.len());
            if let Some(anchor) = anchor.filter(|at| *at < self.selection.n_items()) {
                self.scroll_to(anchor);
            }
        }
        self.partial_rows.set(false);
        self.listing_hidden.set(false);
    }
    fn scroll_to(&self, at: u32) {
        self.scroll_to_with_flags(at, gtk::ListScrollFlags::NONE);
    }
    fn scroll_to_with_flags(&self, at: u32, flags: gtk::ListScrollFlags) {
        if self.show.selected() == 0 {
            self.grid.scroll_to(at, flags, None);
        } else {
            self.rows.scroll_to(at, flags, None);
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
        let non_location_pending = !state.from_location_entry && state.requested.is_some();
        let rollback = state.from_location_entry && state.requested.take().is_some();
        if rollback {
            state.cancel.cancel();
            state.generation = state.published_generation;
            state.folder_epoch = state.published_folder_epoch;
            state.history_target = None;
            self.empty.set_text(if state.path.is_none() {
                "Choose a folder to browse"
            } else if state.entries.is_empty() {
                "This folder is empty"
            } else {
                "No matching files"
            });
            self.empty.set_visible(
                state
                    .snapshot
                    .as_ref()
                    .is_none_or(|snapshot| snapshot.visible.is_empty()),
            );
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
        if rollback {
            self.restore_rows();
            self.set_preview_focusable(self.activatable_preview().is_some());
        }
        self.restore_location();
        self.location_error.set_visible(false);
        self.path_control.set_visible_child_name("breadcrumbs");
        if !non_location_pending {
            self.edit_location.grab_focus();
        }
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
        if self.partial_rows.get() || self.listing_hidden.get() {
            return None;
        }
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
    pub(super) fn warm_texture(
        &self,
        path: &std::path::Path,
    ) -> Option<(FileSignature, PreviewPixels)> {
        let state = self.state.borrow();
        if state.requested.is_some() || state.generation != state.published_generation {
            return None;
        }
        let index = *state.snapshot.as_ref()?.positions.get(path)?;
        let entry = state.visible.get(index as usize)?;
        let key = signature(entry);
        key.2?;
        let decode = self.preview_decode.borrow();
        let pixels = decode
            .pixels
            .as_ref()
            .filter(|(cached, _)| *cached == key)
            .map(|(_, pixels)| pixels)
            .or_else(|| {
                state
                    .cache
                    .variants(entry)
                    .filter_map(|node| node.thumbnail.pixels.as_ref().ok())
                    .max_by_key(|pixels| pixels.0.width().max(pixels.0.height()))
            })?;
        Some((key, pixels.clone()))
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
            self.browser.icons.bind(&icon, fallback);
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
        let path = {
            let state = self.browser.state.borrow();
            state.requested.clone().or_else(|| state.path.clone())
        };
        self.mark_folder_tree(path.as_deref());
        let Some(path) = path else { return };
        let visible = self.browser.tree_rows.borrow().iter().any(|item| {
            let Some(widget) = item.upgrade().and_then(|item| item.child()) else {
                return false;
            };
            widget.is_mapped()
                && widget.has_css_class("current-folder")
                && widget
                    .compute_bounds(&self.browser.tree_scroll)
                    .is_some_and(|bounds| {
                        bounds.y() >= 0.
                            && bounds.y() + bounds.height()
                                <= self.browser.tree_scroll.height() as f32
                    })
        });
        if !visible {
            self.reveal_folder_tree(&path);
        }
    }

    fn mark_folder_tree(&self, path: Option<&std::path::Path>) {
        for (place, button) in self.browser.place_buttons.borrow().iter() {
            mark_current(button.upcast_ref(), place, path);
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
                    mark_current(&expander, &object.borrow::<Directory>().path, path);
                }
            }
        }
    }
    fn reveal_folder_tree(&self, path: &std::path::Path) {
        let Some(tree) = self
            .browser
            .tree_selection
            .model()
            .and_downcast::<gtk::TreeListModel>()
        else {
            return;
        };
        let mut row = tree.child_row(0);
        for ancestor in breadcrumb_parts(path).into_iter().skip(1) {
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
        self.browser.tree_reveal.replace(row);
    }

    pub(super) fn browse_pictures(self: &Rc<Self>) {
        if let Some(path) = browse_default() {
            self.open_folder(path);
        } else {
            self.set_mode("browser");
        }
    }
    pub(super) fn folder_history(self: &Rc<Self>, offset: isize) {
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
        let path = {
            let state = self.browser.state.borrow();
            state.requested.clone().or_else(|| state.path.clone())
        };
        self.browser.drawn_location.replace(path.clone());
        let Some(path) = path else {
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
        self.browser
            .listing_listener
            .replace(Some(glib::MainContext::default().spawn_local(async move {
                loop {
                    let notification = match weak.upgrade() {
                        Some(ui) => ui.browser_worker.borrow().notification(),
                        None => break,
                    };
                    notification.await;
                    let Some(ui) = weak.upgrade() else { break };
                    ui.drain_browser_listing();
                }
            })));
        let weak = Rc::downgrade(self);
        self.browser
            .scroll
            .vadjustment()
            .connect_value_changed(move |adj| {
                let Some(ui) = weak.upgrade() else { return };
                if ui.closed.get()
                    || ui.browser.changing.get()
                    || ui.browser.publishing.get()
                    || ui.browser.partial_rows.get()
                {
                    ui.browser.scroll_state.last_value.set(adj.value());
                    return;
                }
                if ui
                    .browser
                    .scroll_state
                    .note_scroll_delta(adj.value(), Instant::now())
                {
                    ui.mark_browser_scrolling();
                }
            });
        let weak = Rc::downgrade(self);
        self.window.connect_focus_widget_notify(move |window| {
            if let Some(ui) = weak.upgrade() {
                if ui.pages.visible_child_name().as_deref() != Some("browser") {
                    return;
                }
                let Some(focus) = gtk::prelude::GtkWindowExt::focus(window) else {
                    return;
                };
                let entry = ui
                    .browser
                    .bound_tiles()
                    .into_iter()
                    .chain(ui.browser.bound_rows())
                    .find(|item| {
                        item.child().is_some_and(|child| {
                            child.is_mapped()
                                && (focus == child
                                    || focus.is_ancestor(&child)
                                    || child.parent().as_ref() == Some(&focus))
                        })
                    })
                    .and_then(|item| ui.browser.item_entry(&item));
                if let Some(entry) = entry {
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
                if ui
                    .browser
                    .preview_pane
                    .has_css_class("browser-split-collapsed")
                {
                    return true;
                }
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
            Some(self.browser.film_items.clone()),
            Some(self.tile_factory(true)),
        );
        film.set_orientation(gtk::Orientation::Horizontal);
        film.set_single_click_activate(true);
        film.set_halign(gtk::Align::Center);
        self.browser.filmstrip.add_css_class("filmstrip");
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
                    .film_items
                    .item(at)
                    .and_downcast::<gtk::StringObject>()
                    .and_then(|s| s.string().parse::<u32>().ok());
                if let Some(at) = position {
                    let path = ui
                        .browser
                        .state
                        .borrow()
                        .snapshot
                        .as_ref()
                        .and_then(|snapshot| snapshot.visible.get(at as usize))
                        .map(|entry| entry.path.clone());
                    if let Some(path) =
                        path.filter(|path| ui.active_film_source().as_ref() != Some(path))
                    {
                        ui.open_path(path);
                    }
                }
            }
        });
        let film_keys = gtk::EventControllerKey::new();
        film_keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(self);
        film_keys.connect_key_pressed(move |keys, key, _, modifiers| {
            if key == gdk::Key::space
                && (modifiers & gtk::accelerator_get_default_mod_mask()).is_empty()
            {
                if let Some((ui, film)) = weak
                    .upgrade()
                    .zip(keys.widget().and_downcast::<gtk::ListView>())
                {
                    let mut focus = gtk::prelude::GtkWindowExt::focus(&ui.window);
                    while let Some(widget) = focus {
                        if widget.parent().as_ref() == Some(film.upcast_ref()) {
                            let position = ui
                                .browser
                                .bound_tiles()
                                .into_iter()
                                .find(|item| {
                                    item.child().is_some_and(|tile| tile.is_ancestor(&widget))
                                })
                                .map(|item| item.position());
                            if let Some(position) = position {
                                film.emit_by_name::<()>("activate", &[&position]);
                                return glib::Propagation::Stop;
                            }
                            break;
                        }
                        focus = widget.parent();
                    }
                }
            }
            glib::Propagation::Proceed
        });
        film.add_controller(film_keys);
        let keys = gtk::EventControllerKey::new();
        let weak = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, key, _, _| {
            if key == gdk::Key::Return || key == gdk::Key::KP_Enter {
                if let Some(ui) = weak.upgrade() {
                    if let Some(entry) = ui.browser.activatable_preview() {
                        ui.open_path(entry.path.clone());
                        return glib::Propagation::Stop;
                    }
                }
            }
            glib::Propagation::Proceed
        });
        self.browser.metadata_preview.add_controller(keys);
        let click = gtk::GestureClick::new();
        let weak = Rc::downgrade(self);
        click.connect_released(move |_, presses, _, _| {
            if presses == 2 {
                if let Some(ui) = weak.upgrade() {
                    if let Some(entry) = ui.browser.activatable_preview() {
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
        let weak = Rc::downgrade(self);
        self.browser.search.connect_stop_search(move |entry| {
            if let Some(ui) = weak.upgrade() {
                let anchor = ui
                    .browser
                    .primary
                    .borrow()
                    .clone()
                    .or_else(|| ui.browser_scroll_anchor(false));
                if !entry.text().is_empty() {
                    ui.browser.search_anchor.replace(anchor);
                }
                entry.set_text("");
                ui.browser.focus_files();
            }
        });
        let keys = gtk::EventControllerKey::new();
        keys.connect_key_pressed(|controller, key, _, _| {
            if key != gdk::Key::Escape {
                return glib::Propagation::Proceed;
            }
            if let Some(entry) = controller.widget().and_downcast::<gtk::SearchEntry>() {
                entry.emit_by_name::<()>("stop-search", &[]);
            }
            glib::Propagation::Stop
        });
        self.browser.search.add_controller(keys);
        let focus = gtk::EventControllerFocus::new();
        let weak = Rc::downgrade(self);
        focus.connect_enter(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.browser.search_focused.set(true);
                ui.browser.search.add_css_class("search-active");
                ui.browser_responsive();
            }
        });
        let weak = Rc::downgrade(self);
        focus.connect_leave(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.browser.search_focused.set(false);
                ui.browser.search.remove_css_class("search-active");
                ui.browser_responsive();
            }
        });
        self.browser.search.add_controller(focus);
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
                        ui.browser_metadata();
                        ui.update_actions();
                        ui.update_status();
                    }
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
        let expanded_handlers = Rc::new(RefCell::new(HashMap::new()));
        let bound_handlers = expanded_handlers.clone();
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
                    ui.browser.icons.bind(&icon, icons::FOLDER);
                }
                let state = ui.browser.state.borrow();
                mark_current(
                    expander.upcast_ref(),
                    &node.path,
                    state.requested.as_deref().or(state.path.as_deref()),
                );
            }
            drop(node);
            let notify_weak = weak.clone();
            let handler = row.connect_expanded_notify(move |row| {
                if let Some(ui) = notify_weak.upgrade() {
                    ui.expand_directory(row);
                }
            });
            bound_handlers
                .borrow_mut()
                .insert(item.as_ptr() as usize, (row.clone(), handler));
            if let Some(ui) = weak.upgrade() {
                ui.expand_directory(&row);
            }
        });
        factory.connect_unbind(move |_, object| {
            let item = object
                .downcast_ref::<gtk::ListItem>()
                .expect("tree list item");
            if let Some((row, handler)) = expanded_handlers
                .borrow_mut()
                .remove(&(item.as_ptr() as usize))
            {
                row.disconnect(handler);
            }
        });
        self.browser.tree_selection.set_model(Some(&tree));
        let list = gtk::ListView::new(Some(self.browser.tree_selection.clone()), Some(factory));
        list.set_widget_name("browser-folder-tree");
        list.set_single_click_activate(true);
        let weak = Rc::downgrade(self);
        list.connect_activate(move |_, at| {
            if let Some(ui) = weak.upgrade() {
                if let Some(row) = tree.item(at).and_downcast::<gtk::TreeListRow>() {
                    if let Some(object) = row.item().and_downcast::<glib::BoxedAnyObject>() {
                        let path = object.borrow::<Directory>().path.clone();
                        let already_current = {
                            let state = ui.browser.state.borrow();
                            state.requested.as_ref().or(state.path.as_ref()) == Some(&path)
                        };
                        if !already_current {
                            ui.request_folder(path);
                        }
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
            label.set_visible(!film);
            label.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
            label.set_max_width_chars(22);
            let reason = gtk::Label::new(None);
            reason.add_css_class("muted");
            reason.set_ellipsize(gtk::pango::EllipsizeMode::End);
            reason.set_max_width_chars(22);
            reason.set_visible(!film);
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
            if film {
                image.set_halign(gtk::Align::Center);
                image.set_valign(gtk::Align::Center);
                image.set_vexpand(true);
                let tick = gtk::Box::new(gtk::Orientation::Vertical, 0);
                tick.add_css_class("film-tick");
                tick.set_halign(gtk::Align::Center);
                tick.set_valign(gtk::Align::End);
                image.add_overlay(&tick);
                image.set_measure_overlay(&tick, false);
                let pending = gtk::Spinner::new();
                pending.set_widget_name("film-pending");
                pending.set_halign(gtk::Align::End);
                pending.set_valign(gtk::Align::Start);
                pending.set_visible(false);
                image.add_overlay(&pending);
            }
            tile.append(&image);
            tile.append(&label);
            tile.append(&reason);
            item.set_child(Some(&tile));
        });
        let weak = Rc::downgrade(self);
        factory.connect_bind(move |_, object| {
            if let Some(ui) = weak.upgrade() {
                let item = object.downcast_ref::<gtk::ListItem>().expect("tile item");
                ui.browser
                    .tiles
                    .borrow_mut()
                    .insert(item.as_ptr() as usize, item.downgrade());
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
                    .remove(&(item.as_ptr() as usize));
                if let Some(tile) = item.child() {
                    if let Some(image) = tile.first_child().and_downcast::<gtk::Overlay>() {
                        if let Some(picture) = image.child().and_downcast::<gtk::Picture>() {
                            if picture.paintable().is_some() {
                                picture.set_paintable(None::<&gdk::Texture>);
                            }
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
            let key = item.as_ptr() as usize;
            ui.browser
                .file_rows
                .borrow_mut()
                .insert(key, item.downgrade());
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
            ui.browser.icons.bind(&icon, file_icon(&entry));
            if name.label().as_str() != entry.name {
                name.set_label(&entry.name);
            }
            if ui.browser.is_scrolling() {
                ui.browser.scroll_state.tooltips_dirty.set(true);
            } else {
                let tooltip = entry.path.to_string_lossy();
                if row.tooltip_text().as_deref() != Some(tooltip.as_ref()) {
                    row.set_tooltip_text(Some(tooltip.as_ref()));
                }
            }
            if details {
                let modified = entry
                    .modified
                    .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                    .and_then(|time| i64::try_from(time.as_secs()).ok())
                    .and_then(|seconds| glib::DateTime::from_unix_local(seconds).ok())
                    .and_then(|date| date.format("%Y-%m-%d %H:%M").ok());
                let size = if entry.directory || entry.size == browser::UNKNOWN_SIZE {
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
                    if label.label().as_str() != value {
                        label.set_label(value);
                    }
                    next = label.next_sibling();
                }
            }
            ui.browser.tiles.borrow_mut().insert(key, item.downgrade());
        });
        let weak = Rc::downgrade(self);
        factory.connect_unbind(move |_, object| {
            if let Some(ui) = weak.upgrade() {
                let item = object.downcast_ref::<gtk::ListItem>().expect("file row");
                let key = item.as_ptr() as usize;
                ui.browser.tiles.borrow_mut().remove(&key);
                ui.browser.file_rows.borrow_mut().remove(&key);
            }
        });
        factory
    }

    pub(super) fn set_mode(self: &Rc<Self>, name: &str) {
        self.set_mode_at(name, None);
    }

    fn set_mode_at(self: &Rc<Self>, name: &str, folder: Option<PathBuf>) {
        let previous = self.pages.visible_child_name();
        if name != "editor" {
            self.browser.recent_folder_open.take();
        }
        let reveal_image_folder =
            folder.is_none() && self.viewer.get() && previous.as_deref() == Some("editor");
        if let Some(folder) = folder {
            self.request_folder(folder);
        }
        self.reset_smooth_browser_zoom();
        self.browser.close_menus();

        if name != "editor" {
            if self.replacement_origin.borrow().is_some() {
                if let Some(ticket) = self.replacement_load.get() {
                    self.retire_replacement(ticket);
                    self.sync_canvas();
                }
            }
            self.clear_viewer_arrow_hold();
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
        self.sync_filmstrip();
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
                if reveal_image_folder {
                    if let Some(image) = self.navigation_path() {
                        self.index_image_folder(&image);
                    }
                }
                if previous.as_deref() != Some("browser") {
                    let ready = {
                        let state = self.browser.state.borrow();
                        (state.snapshot.is_some() && state.requested.is_none())
                            .then_some(state.published_generation)
                    };
                    if let Some(serial) = ready {
                        self.wait_for_browser_paint(serial);
                    }
                }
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
        self.set_mode_at("browser", Some(path));
    }

    fn index_image_folder(self: &Rc<Self>, image: &std::path::Path) {
        let Some(folder) = image.parent() else { return };
        let known = {
            let state = self.browser.state.borrow();
            state.requested.as_deref().or(state.path.as_deref()) == Some(folder)
        };
        if !known {
            self.request_folder(folder.to_path_buf());
        }
    }

    pub(super) fn index_image_folder_after_paint(self: &Rc<Self>, image: PathBuf) {
        let weak = Rc::downgrade(self);
        // Let the Fit frame reach the window before directory I/O can start.
        let callback = move || {
            glib::idle_add_local_once(move || {
                if let Some(ui) = weak.upgrade().filter(|ui| !ui.closed.get()) {
                    if ui.pages.visible_child_name().as_deref() == Some("editor")
                        && ui.navigation_path().as_ref() == Some(&image)
                    {
                        ui.index_image_folder(&image);
                    }
                }
            });
        };
        if let Some(clock) = self
            .window
            .frame_clock()
            .filter(|_| self.window.is_mapped())
        {
            Self::after_next_paint(&clock, callback);
        } else {
            let callback = Cell::new(Some(callback));
            self.window.add_tick_callback(move |_, clock| {
                if let Some(callback) = callback.take() {
                    Self::after_next_paint(clock, callback);
                }
                glib::ControlFlow::Break
            });
        }
    }

    fn request_folder(self: &Rc<Self>, path: PathBuf) {
        self.request_folder_at(path, None);
    }

    fn request_folder_at(self: &Rc<Self>, path: PathBuf, target: Option<usize>) {
        if self
            .browser
            .recent_folder_open
            .borrow()
            .as_ref()
            .is_some_and(|(recent, _)| recent != &path)
        {
            self.browser.recent_folder_open.take();
        }
        self.worker.borrow_mut().cancel_warm_fit();
        self.warmed_for.set(None);
        self.cancel_tree_staging();
        self.browser.publishing.set(false);
        self.browser.search_anchor.take();
        let changed = self.browser.state.borrow().path.as_ref() != Some(&path);
        let focus_files = gtk::prelude::GtkWindowExt::focus(&self.window).is_some_and(|focus| {
            focus == *self.browser.files_view() || focus.is_ancestor(self.browser.files_view())
        });
        self.browser.changing.set(true);
        if changed {
            self.browser.search.set_text("");
        }
        if changed {
            if self.browser.previous_rows.borrow().is_none() {
                self.browser.previous_rows.replace(Some(PreviousRows {
                    model: self
                        .browser
                        .selection
                        .model()
                        .and_downcast::<gtk::StringList>(),
                    selection: self.browser.selection.selection().copy(),
                    paths: self.browser.model_selection(),
                    primary: self.browser.primary.borrow().clone(),
                    anchor: self.browser_scroll_anchor(false),
                }));
            }
            self.hide_browser_rows();
            if focus_files {
                self.browser.focus_files();
            }
            self.browser_metadata();
            self.update_actions();
        }
        self.browser.changing.set(false);
        {
            let mut state = self.browser.state.borrow_mut();
            state.folder_epoch = state.published_folder_epoch + u64::from(changed);
            state.requested = Some(path.clone());
            state.history_target = target;
            state.from_location_entry = false;
        }
        self.browser.tree_reveal.take();
        self.refresh_breadcrumbs();
        self.mark_folder_tree(Some(&path));
        self.browser.retry_folder.set_visible(false);
        self.browser.empty.set_text("Loading folder…");
        self.browser.empty.set_visible(true);
        self.browser.root.announce(
            "Loading folder…",
            gtk::AccessibleAnnouncementPriority::Medium,
        );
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
        if self.browser.partial_rows.get() {
            self.browser.publishing.set(false);
            self.hide_browser_rows();
            self.browser.empty.set_text("Loading folder…");
            self.browser.empty.set_visible(true);
            self.browser_metadata();
            self.update_actions();
        }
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
    fn hide_browser_rows(&self) {
        if self.browser.listing_hidden.replace(true) {
            return;
        }
        if let Some(model) = self
            .browser
            .selection
            .model()
            .and_downcast::<gtk::StringList>()
        {
            if self
                .browser
                .previous_rows
                .borrow()
                .as_ref()
                .and_then(|previous| previous.model.as_ref())
                != Some(&model)
            {
                self.retire_model(model);
            }
        }
        let changing = self.browser.changing.replace(true);
        self.browser
            .selection
            .set_model(Some(&gtk::StringList::new(&[])));
        self.browser.changing.set(changing);
    }
    pub(super) fn close_browser(&self) {
        if let Some(listener) = self.browser.listing_listener.take() {
            listener.abort();
        }
        if let Some(wake) = self.browser.preview_decode.borrow_mut().wake.take() {
            wake.remove();
        }
        if let Some((theme, handler)) = self.browser.icon_theme_handler.take() {
            theme.disconnect(handler);
        }
        self.browser.changing.set(true);
        self.cancel_tree_staging();
        self.browser.publishing.set(false);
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
            .film_items
            .model()
            .and_downcast::<gtk::StringList>()
        {
            self.retire_model(model);
        }
        self.browser.film_items.set_model(None::<&gtk::StringList>);
        self.browser.selection.set_model(None::<&gtk::StringList>);
        let mut state = self.browser.state.borrow_mut();
        state.failed = Default::default();
        state.entries = Default::default();
        state.visible = Default::default();
        state.snapshot = None;
        state.cancel.cancel();
        for (cancel, _) in state.thumb_pending.values() {
            cancel.cancel();
        }
        for (_, object) in self.browser.tree_requests.borrow_mut().drain() {
            object.borrow::<Directory>().requested.set(false);
        }
    }
    pub(super) fn retire_browser_models(&self) -> bool {
        let started = Instant::now();
        let mut retired = self.browser.retired.borrow_mut();
        let mut directories = self.browser.retired_directories.borrow_mut();
        for _ in 0..MODEL_BATCH {
            if let Some(model) = retired.front() {
                if model.n_items() != 0 {
                    let count = model.n_items().min(MODEL_BATCH);
                    model.splice(model.n_items() - count, count, &[]);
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
        for stage in self.browser.tree_staging.borrow_mut().drain(..) {
            stage.request.cancel.cancel();
            stage.object.borrow::<Directory>().requested.set(false);
        }
    }
    fn stage_tree(&self) {
        let Some(mut stage) = self.browser.tree_staging.borrow_mut().pop_front() else {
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
        self.browser.tree_staging.borrow_mut().push_front(stage);
    }
    fn drain_browser_listing(self: &Rc<Self>) {
        loop {
            let done = self.browser_worker.borrow_mut().poll();
            let Some(done) = done else { break };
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
                            self.browser
                                .tree_staging
                                .borrow_mut()
                                .push_back(TreeStaging {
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
                                if self.browser.partial_rows.get() && self.window.is_mapped() {
                                    let weak = Rc::downgrade(self);
                                    let publication = Cell::new(Some((done.request, snapshot)));
                                    let first = Cell::new(true);
                                    self.window.add_tick_callback(move |_, _| {
                                        if first.replace(false) {
                                            return glib::ControlFlow::Continue;
                                        }
                                        if let (Some(ui), Some((request, snapshot))) =
                                            (weak.upgrade(), publication.take())
                                        {
                                            let current =
                                                ui.browser.state.borrow().accepts(request.serial);
                                            if current {
                                                ui.publish_browser(request, snapshot);
                                            }
                                        }
                                        glib::ControlFlow::Break
                                    });
                                } else {
                                    self.publish_browser(done.request, snapshot);
                                }
                            }
                            Ok(bw::Output::Partial(snapshot)) => {
                                if self.browser.previous_rows.borrow().is_some() {
                                    self.publish_partial(&snapshot);
                                }
                            }
                            Err(e) => {
                                if self.finish_recent_folder_open(&done.request.path) {
                                    self.message(&format!("This recent location is not available: {e}. You can remove it from the list."));
                                }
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
                                self.browser.root.announce(
                                    &state.message,
                                    gtk::AccessibleAnnouncementPriority::Medium,
                                );
                                state.generation = state.published_generation;
                                state.folder_epoch = state.published_folder_epoch;
                                let view = state.snapshot.as_ref().map(|s| s.view.clone());
                                drop(state);
                                if let Some(view) = view {
                                    self.browser.restore_confirmed_filter(&view);
                                }
                                self.browser.restore_rows();
                                self.browser_metadata();
                                self.refresh_breadcrumbs();
                                self.sync_folder_tree();
                                if self.browser.path_control.visible_child_name().as_deref()
                                    == Some("entry")
                                {
                                    self.browser.path_error(&e);
                                } else {
                                    self.browser.restore_location();
                                }
                                self.update_actions();
                                self.update_status();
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
    }
    fn browser_results(self: &Rc<Self>) {
        self.stage_tree();
        self.continue_browser_rows();
        self.drain_thumbnails();
        self.retire_browser_models();
    }

    fn mark_browser_scrolling(self: &Rc<Self>) {
        self.browser.scroll_state.active_until.set(Some(
            Instant::now() + Duration::from_millis(SCROLL_SETTLE_MS),
        ));
        self.thumbnail_worker.borrow_mut().cancel_speculation();
        if let Some(source) = self.browser.scroll_state.settle_source.borrow_mut().take() {
            source.remove();
        }
        let weak = Rc::downgrade(self);
        let source =
            glib::timeout_add_local_once(Duration::from_millis(SCROLL_SETTLE_MS + 10), move || {
                let Some(ui) = weak.upgrade() else { return };
                ui.browser.scroll_state.settle_source.borrow_mut().take();
                ui.browser.scroll_state.active_until.set(None);
                if ui.closed.get() {
                    return;
                }
                let tiles_dirty = ui.browser.scroll_state.tiles_dirty.replace(false);
                let tooltips_dirty = ui.browser.scroll_state.tooltips_dirty.replace(false);
                if tiles_dirty || tooltips_dirty {
                    ui.paint_tiles();
                    ui.refresh_row_tooltips();
                }
                let more = ui.drain_thumbnails();
                if !more {
                    ui.schedule_browser_thumbnails();
                }
            });
        self.browser
            .scroll_state
            .settle_source
            .replace(Some(source));
    }

    fn refresh_row_tooltips(&self) {
        for item in self.browser.bound_rows() {
            let Some(row) = item.child() else { continue };
            let Some(entry) = self.browser.item_entry(&item) else {
                continue;
            };
            let tooltip = entry.path.to_string_lossy();
            if row.tooltip_text().as_deref() != Some(tooltip.as_ref()) {
                row.set_tooltip_text(Some(tooltip.as_ref()));
            }
        }
    }

    pub(super) fn drain_thumbnails(self: &Rc<Self>) -> bool {
        let started = Instant::now();
        let (limit, budget) = if self.browser.is_scrolling() {
            (16, Duration::from_millis(4))
        } else {
            (48, Duration::from_millis(8))
        };
        let mut updated_paths = HashSet::new();
        let mut more = true;
        for _ in 0..limit {
            if started.elapsed() >= budget {
                break;
            }
            let done = self.thumbnail_worker.borrow_mut().poll();
            let Some(done) = done else {
                more = false;
                break;
            };
            let request = done.request;
            let selection = request.edge.and_then(|_| self.browser.preview_entry());
            let mut state = self.browser.state.borrow_mut();
            if request.edge.is_some() {
                let valid = state.accepts_thumbnail(&request)
                    && selection
                        .is_some_and(|entry| signature(&entry) == signature(&request.entry));
                let mut preview = self.browser.preview_decode.borrow_mut();
                if preview
                    .active
                    .as_ref()
                    .is_some_and(|(serial, _)| *serial == request.serial)
                {
                    preview.active = None;
                    if valid
                        && preview.target.as_ref().is_some_and(|(stamp, edge)| {
                            *stamp == signature(&request.entry) && Some(*edge) == request.edge
                        })
                    {
                        match done.result {
                            Ok((frame, dims, description)) => {
                                let pixels = (frame.texture().upcast(), dims, description);
                                state.insert_thumbnail(&request, pixels.clone());
                                preview.pixels = Some((signature(&request.entry), pixels));
                            }
                            Err(error)
                                if error == tw::UI_FULL
                                    && state.relieve_thumbnail_pressure(&request) => {}
                            Err(_) => preview.failed = true,
                        }
                    }
                }
                drop(state);
                drop(preview);
                self.browser_metadata();
                continue;
            }
            if request.folder != state.published_folder_epoch {
                continue;
            }
            state.thumb_pending.remove(&signature(&request.entry));
            if !state.accepts_thumbnail(&request) {
                continue;
            }
            let path = request.entry.path.clone();
            match done.result {
                Ok((frame, dimensions, description)) => state.insert_thumbnail(
                    &request,
                    (frame.texture().upcast(), dimensions, description),
                ),
                Err(error)
                    if error == tw::UI_FULL && state.relieve_thumbnail_pressure(&request) => {}
                Err(_) if request.speculative => {
                    state.prefetch_failed.insert(path.clone());
                }
                Err(e) => {
                    state
                        .failed
                        .lock()
                        .expect("preview failures")
                        .insert(path.clone(), e);
                }
            }
            drop(state);
            updated_paths.insert(path);
        }
        if !updated_paths.is_empty() {
            if self.browser.is_scrolling() {
                self.browser.scroll_state.tiles_dirty.set(true);
            } else {
                for item in self.browser.bound_tiles() {
                    if self
                        .browser
                        .item_entry(&item)
                        .is_some_and(|e| updated_paths.contains(&e.path))
                    {
                        self.paint_tile(&item);
                    }
                }
                if self
                    .browser
                    .selected()
                    .iter()
                    .any(|path| updated_paths.contains(path))
                {
                    self.browser_metadata();
                }
            }
        }
        more
    }

    fn browser_scroll_anchor(&self, film: bool) -> Option<PathBuf> {
        let viewport = if film {
            &self.browser.filmstrip
        } else {
            &self.browser.scroll
        };
        let primary = self.browser.primary.borrow().clone();
        self.browser
            .bound_tiles()
            .into_iter()
            .chain(self.browser.bound_rows())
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
    fn publish_browser(
        self: &Rc<Self>,
        request: bw::Request,
        snapshot: std::sync::Arc<bw::Snapshot>,
    ) {
        let open_recent = self.finish_recent_folder_open(&request.path);
        let changed = self.browser.state.borrow().path.as_ref() != Some(&request.path);
        let (confirmed_navigation, from_location_entry) = {
            let state = self.browser.state.borrow();
            (state.requested.is_some(), state.from_location_entry)
        };
        let bits = gtk::Bitset::new_empty();
        let in_partial =
            self.browser.partial_rows.replace(false) && !self.browser.listing_hidden.get();
        let model = self
            .browser
            .selection
            .model()
            .and_downcast::<gtk::StringList>();
        let matching_prefix = in_partial
            && !self
                .browser
                .bound_rows()
                .into_iter()
                .any(|item| item.item().is_some())
            && model.as_ref().is_some_and(|model| {
                let count = model.n_items() as usize;
                snapshot.visible.len() >= count
                    && self
                        .browser
                        .state
                        .borrow()
                        .visible
                        .iter()
                        .zip(snapshot.visible.iter())
                        .take(count)
                        .all(|(old, new)| old.path == new.path)
            });
        let mut anchor = self.browser_scroll_anchor(false);
        let selected = self.browser.model_selection();
        let previous = self.browser.previous_rows.take();
        if !changed {
            for path in previous
                .as_ref()
                .map_or(&selected, |previous| &previous.paths)
            {
                if let Some(at) = snapshot.positions.get(path) {
                    bits.add(*at);
                }
            }
        }
        let primary = self.browser.primary.borrow().clone();
        let mut history = self.browser.history.borrow_mut();
        let cursor = history.cursor;
        if changed {
            if let Some(visit) = history.entries.get_mut(cursor) {
                if let Some(previous) = previous.as_ref() {
                    visit.selection.clone_from(&previous.paths);
                    visit.primary.clone_from(&previous.primary);
                    visit.anchor.clone_from(&previous.anchor);
                } else {
                    visit.selection.clone_from(&selected);
                    visit.primary.clone_from(&primary);
                    visit.anchor.clone_from(&anchor);
                }
            }
        }
        let target = self.browser.state.borrow_mut().history_target.take();
        history.confirm(request.path.clone(), target);
        if changed {
            let visit = &history.entries[history.cursor];
            for path in if in_partial {
                &selected
            } else {
                &visit.selection
            } {
                if let Some(at) = snapshot.positions.get(path) {
                    bits.add(*at);
                }
            }
            *self.browser.primary.borrow_mut() = if in_partial { &primary } else { &visit.primary }
                .clone()
                .filter(|path| snapshot.positions.contains_key(path));
            if !in_partial {
                anchor = visit.anchor.clone();
            }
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
                state.thumb_pending.clear();
            }
            if changed || !std::sync::Arc::ptr_eq(&state.entries, &snapshot.entries) {
                state.retain_thumbnails(&snapshot.entries, &request.path);
                state.prefetch_view = None;
                state.pressure_retries.clear();
            }
            state.failed = snapshot.failures.clone();
            state.published_folder_epoch += u64::from(changed);
            state.folder_epoch = state.published_folder_epoch;
            state.published_generation = request.serial;
            state.entries = snapshot.entries.clone();
            state.visible = snapshot.visible.clone();
            state.snapshot = Some(snapshot.clone());
            state.path = Some(request.path.clone());
            state.requested = None;
            state.from_location_entry = false;
            state.message.clear();
        }
        if let Some(previous) = previous.and_then(|previous| previous.model) {
            if model.as_ref() != Some(&previous) {
                self.retire_model(previous);
            }
        }
        if let Some(old) = self
            .browser
            .film_items
            .model()
            .and_downcast::<gtk::StringList>()
        {
            self.retire_model(old);
        }
        self.browser.film_items.set_model(None::<&gtk::StringList>);
        let strings = if let Some(model) =
            model.filter(|_| in_partial || self.browser.listing_hidden.get())
        {
            if !matching_prefix && model.n_items() != 0 {
                model.splice(0, model.n_items(), &[]);
            }
            model
        } else {
            if let Some(old) = self
                .browser
                .selection
                .model()
                .and_downcast::<gtk::StringList>()
            {
                self.retire_model(old);
            }
            let strings = gtk::StringList::new(&[]);
            self.browser.selection.set_model(Some(&strings));
            strings
        };
        self.browser.listing_hidden.set(false);
        if matching_prefix {
            self.browser
                .selection
                .set_selection(&bits, &gtk::Bitset::new_range(0, strings.n_items()));
        }
        self.browser.publish_selection.replace(Some(bits));
        self.browser.publish_anchor.set(
            anchor
                .as_ref()
                .and_then(|path| snapshot.positions.get(path).copied()),
        );
        self.browser.publishing.set(true);
        self.append_browser_rows(if matching_prefix {
            0
        } else {
            FIRST_MODEL_BATCH
        });
        if changed || !matching_prefix {
            self.wait_for_browser_paint(request.serial);
        }
        self.continue_browser_rows();
        self.sync_filmstrip();
        if confirmed_navigation {
            let was_editing =
                self.browser.path_control.visible_child_name().as_deref() == Some("entry");
            self.browser.restore_location();
            self.browser
                .path_control
                .set_visible_child_name("breadcrumbs");
            self.browser.location_error.set_visible(false);
            if was_editing && from_location_entry {
                self.browser.edit_location.grab_focus();
            }
        }
        self.browser.retry_folder.set_visible(false);
        self.browser.open_folder.set_visible(false);
        let target_scroll = if changed { 0. } else { scroll };
        self.browser.scroll.vadjustment().set_value(target_scroll);
        self.browser.scroll_state.last_value.set(target_scroll);
        self.browser.changing.set(false);
        self.browser
            .filmstrip
            .hadjustment()
            .set_value(if changed { 0. } else { film_scroll });
        {
            if film_anchor
                .as_ref()
                .is_some_and(|path| snapshot.positions.contains_key(path))
            {
                if let (Some(at), Some(list)) = (
                    film_anchor
                        .as_ref()
                        .and_then(|p| snapshot.image_positions.get(p))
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
        self.browser.empty.set_text(if snapshot.entries.is_empty() {
            "This folder is empty"
        } else {
            "No matching files"
        });
        self.browser
            .empty
            .set_visible(snapshot.visible.is_empty() || self.browser.publishing.get());
        if self.browser.publishing.get() {
            self.browser.empty.set_text(&format!(
                "Loading folder… · {} items shown",
                strings.n_items()
            ));
        }
        if self.browser.drawn_location.borrow().as_ref() != Some(&request.path) {
            self.refresh_breadcrumbs();
        }
        if confirmed_navigation && changed {
            let weak = Rc::downgrade(self);
            let path = request.path;
            self.after_browser_paint(move || {
                glib::idle_add_local_once(move || {
                    if let Some(ui) = weak.upgrade().filter(|ui| !ui.closed.get()) {
                        if ui.browser.state.borrow().requested.is_none() {
                            ui.sync_folder_tree();
                        }
                        ui.remember_location(&path);
                    }
                });
            });
        }
        if confirmed_navigation && !self.browser.publishing.get() {
            self.browser.root.announce(
                &format!("Folder loaded · {} items", snapshot.visible.len()),
                gtk::AccessibleAnnouncementPriority::Medium,
            );
        }
        if let Some(anchor) = self
            .browser
            .search_anchor
            .take()
            .and_then(|path| snapshot.positions.get(&path).copied())
            .filter(|at| *at < strings.n_items())
        {
            let view = self.browser.files_view();
            if gtk::prelude::GtkWindowExt::focus(&self.window)
                .is_some_and(|focus| focus == *view || focus.is_ancestor(view))
            {
                self.browser
                    .scroll_to_with_flags(anchor, gtk::ListScrollFlags::FOCUS);
            }
        }
        if matching_prefix {
            self.paint_tiles();
        }
        self.browser_metadata();
        self.update_actions();
        if open_recent && self.stack.visible_child_name().as_deref() == Some("welcome") {
            self.set_mode("browser");
        }
        self.update_status();
    }

    fn after_browser_paint(&self, callback: impl FnOnce() + 'static) {
        if let Some(clock) = self
            .window
            .frame_clock()
            .filter(|_| self.window.is_mapped())
        {
            Self::after_next_paint(&clock, callback);
        } else {
            glib::idle_add_local_once(callback);
        }
    }

    fn after_next_paint(clock: &gdk::FrameClock, callback: impl FnOnce() + 'static) {
        let callback = Cell::new(Some(callback));
        let handler = Rc::new(Cell::new(None));
        let disconnect = handler.clone();
        handler.set(Some(clock.connect_after_paint(move |clock| {
            if let Some(handler) = disconnect.take() {
                clock.disconnect(handler);
            }
            if let Some(callback) = callback.take() {
                callback();
            }
        })));
        clock.request_phase(gdk::FrameClockPhase::AFTER_PAINT);
    }

    fn wait_for_browser_paint(self: &Rc<Self>, serial: u64) {
        self.browser.thumb_frame_pending.set(Some(serial));
        let weak = Rc::downgrade(self);
        self.after_browser_paint(move || {
            if let Some(ui) = weak.upgrade().filter(|ui| !ui.closed.get()) {
                if ui.browser.thumb_frame_pending.get() == Some(serial) {
                    ui.browser.thumb_frame_pending.set(None);
                    ui.schedule_browser_thumbnails();
                }
            }
        });
    }

    fn continue_browser_rows(self: &Rc<Self>) {
        if !self.browser.publishing.get() || self.browser.partial_rows.get() {
            return;
        }
        if !self.window.is_mapped() {
            self.append_browser_rows(MODEL_BATCH);
        } else if !self.browser.publish_tick_active.replace(true) {
            let weak = Rc::downgrade(self);
            let first = Cell::new(true);
            self.window.add_tick_callback(move |_, _| {
                let Some(ui) = weak.upgrade() else {
                    return glib::ControlFlow::Break;
                };
                if !ui.closed.get() && ui.browser.publishing.get() && !ui.browser.partial_rows.get()
                {
                    if first.replace(false) {
                        return glib::ControlFlow::Continue;
                    }
                    ui.append_browser_rows(MODEL_BATCH);
                    if ui.browser.publishing.get() {
                        return glib::ControlFlow::Continue;
                    }
                }
                ui.browser.publish_tick_active.set(false);
                glib::ControlFlow::Break
            });
        }
    }

    fn append_browser_rows(&self, batch: u32) {
        if !self.browser.publishing.get() {
            return;
        }
        let Some(model) = self
            .browser
            .selection
            .model()
            .and_downcast::<gtk::StringList>()
        else {
            return;
        };
        let total = self.browser.state.borrow().visible.len() as u32;
        let start = model.n_items();
        let end = start.saturating_add(batch).min(total);
        append_indices(&model, start..end);
        if let Some(selection) = self.browser.publish_selection.borrow().as_ref() {
            let mask = gtk::Bitset::new_range(start, end - start);
            let selected = selection.copy();
            selected.intersect(&mask);
            if !selected.is_empty() {
                self.browser.selection.set_selection(&selected, &mask);
            }
        }
        if end == total {
            self.browser.publish_selection.take();
        }
        if let Some(anchor) = self
            .browser
            .publish_anchor
            .get()
            .filter(|anchor| *anchor < end)
        {
            self.browser.publish_anchor.set(None);
            self.browser.scroll_to(anchor);
        }
        self.browser.publishing.set(end < total);
        if end < total || self.browser.partial_rows.get() {
            self.browser
                .empty
                .set_text(&format!("Loading folder… · {end} items shown"));
        } else if total > 0 {
            self.browser.empty.set_visible(false);
            if start > 0 {
                self.browser.root.announce(
                    &format!("Folder loaded · {total} items"),
                    gtk::AccessibleAnnouncementPriority::Medium,
                );
            }
        }
    }

    fn publish_partial(&self, snapshot: &bw::Snapshot) {
        if snapshot.visible.is_empty() {
            return;
        }
        self.browser.partial_rows.set(true);
        self.browser.changing.set(true);
        self.browser.state.borrow_mut().visible = snapshot.visible.clone();
        self.browser.listing_hidden.set(false);
        self.browser.publish_selection.take();
        self.browser.publish_anchor.set(None);
        self.browser.publishing.set(true);
        self.append_browser_rows(FIRST_MODEL_BATCH);
        self.browser.changing.set(false);
        self.browser_metadata();
        self.update_actions();
    }

    fn active_film_source(&self) -> Option<PathBuf> {
        self.tabs
            .borrow()
            .active()
            .and_then(|tab| tab.source.clone())
    }

    pub(super) fn filmstrip_unavailable(&self) -> Option<&'static str> {
        if self.pages.visible_child_name().as_deref() != Some("editor")
            || self.stack.visible_child_name().as_deref() != Some("canvas")
            || self.window.is_fullscreen()
        {
            return Some("Open a photo outside fullscreen to use the filmstrip");
        }
        let source = self.active_film_source();
        let state = self.browser.state.borrow();
        let has_set = source.as_ref().is_some_and(|source| {
            state.snapshot.as_ref().is_some_and(|snapshot| {
                snapshot.image_positions.len() >= 2 && snapshot.image_positions.contains_key(source)
            })
        });
        (!has_set).then_some("Needs two photos in this folder")
    }

    pub(super) fn sync_filmstrip(&self) {
        let requested = self.browser.filmstrip_requested.get();
        let reason = self.filmstrip_unavailable();
        let visible = requested && reason.is_none();
        let was_visible = self.browser.filmstrip.get_visible();
        self.browser.filmstrip.set_visible(visible);
        if was_visible != visible {
            self.reveal_hud();
        }
        self.canvas_overlay
            .set_margin_bottom(if visible { 72 } else { 0 });
        self.filmstrip_toggle
            .set_tooltip_text(Some(reason.unwrap_or("Show or hide filmstrip\nF9")));
        if let Some(action) = self
            .window
            .lookup_action("filmstrip")
            .and_downcast::<gio::SimpleAction>()
        {
            action.set_state(&requested.to_variant());
            action.set_enabled(reason.is_none());
        }
        if visible {
            let model_changed = self.browser.film_items.model().is_none();
            self.sync_film_model();
            let source = self.active_film_source();
            let position = source.as_ref().and_then(|source| {
                self.browser
                    .state
                    .borrow()
                    .snapshot
                    .as_ref()?
                    .image_positions
                    .get(source)
                    .copied()
            });
            let changed = self.browser.film_source.replace(source.clone()) != source;
            if changed || !was_visible || model_changed {
                self.browser.film_reveal.set(position);
            }
            for item in self.browser.bound_tiles() {
                if item
                    .child()
                    .is_some_and(|tile| tile.has_css_class("film-tile"))
                {
                    self.paint_film_state(&item);
                }
            }
        } else {
            self.browser.film_source.take();
            self.browser.film_reveal.set(None);
            if let Some(model) = self
                .browser
                .film_items
                .model()
                .and_downcast::<gtk::StringList>()
            {
                self.browser.film_items.set_model(None::<&gtk::StringList>);
                self.retire_model(model);
            }
        }
    }

    fn paint_film_state(&self, item: &gtk::ListItem) {
        let Some(tile) = item.child() else { return };
        let Some(entry) = self.browser.item_entry(item) else {
            return;
        };
        let tabs = self.tabs.borrow();
        let active = tabs.active().and_then(|tab| tab.source.as_ref()) == Some(&entry.path);
        tile.update_state(&[gtk::accessible::State::Selected(Some(active))]);
        if active {
            tile.add_css_class("film-active");
        } else {
            tile.remove_css_class("film-active");
        }
        let pending = self
            .replacement_load
            .get()
            .and_then(|id| tabs.items.iter().find(|tab| tab.id == id))
            .and_then(|tab| tab.source.as_ref())
            == Some(&entry.path)
            && !active;
        if let Some(spinner) = tile
            .first_child()
            .and_then(|image| image.last_child())
            .and_downcast::<gtk::Spinner>()
        {
            spinner.set_visible(pending);
            spinner.set_spinning(pending);
        }
    }

    fn sync_film_model(&self) {
        if !self.browser.filmstrip.get_visible() || self.browser.film_items.model().is_some() {
            return;
        }
        let snapshot = self.browser.state.borrow().snapshot.clone();
        let Some(snapshot) = snapshot else { return };
        let model = gtk::StringList::new(&[]);
        append_indices(
            &model,
            snapshot
                .visible
                .iter()
                .enumerate()
                .filter(|(_, entry)| browser::image_candidate(entry))
                .map(|(index, _)| index as u32),
        );
        self.browser.film_items.set_model(Some(&model));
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
        let scrolling = !film && self.browser.is_scrolling();
        let width = if film {
            80
        } else {
            self.browser.zoom.get().grid_width() - 12
        };
        let pic_size = (
            if film { 72 } else { width - 16 },
            if film { 48 } else { (width - 16) * 2 / 3 },
        );
        if picture.size_request() != pic_size {
            picture.set_size_request(pic_size.0, pic_size.1);
        }
        let tile_size = (width, if film { 56 } else { -1 });
        if tile.size_request() != tile_size {
            tile.set_size_request(tile_size.0, tile_size.1);
        }
        if reason.is_visible() == film {
            reason.set_visible(!film);
        }
        let Some(entry) = self.browser.item_entry(item) else {
            return;
        };
        if film {
            self.paint_film_state(item);
        }
        let mut state = self.browser.state.borrow_mut();
        if label.text().as_str() != entry.name {
            label.set_text(&entry.name);
        }
        if !scrolling {
            let label = if film {
                format!(
                    "{}, {} of {}",
                    entry.name,
                    item.position() + 1,
                    self.browser.film_items.n_items()
                )
            } else {
                entry.name.clone()
            };
            tile.update_property(&[gtk::accessible::Property::Label(&label)]);
        }
        let cached = state.cache.touch(&entry, None);
        let text = match cached.map(|t| &t.pixels) {
            Some(Ok((texture, dimensions, _))) => {
                if picture
                    .paintable()
                    .as_ref()
                    .is_none_or(|current| current.as_ptr() != texture.as_ptr() as *mut _)
                {
                    picture.set_paintable(Some(texture));
                }
                if scrolling {
                    None
                } else {
                    Some(format!(
                        "{} × {} · {}",
                        dimensions[0], dimensions[1], entry.kind
                    ))
                }
            }
            Some(Err(e)) => {
                if picture.paintable().is_some() {
                    picture.set_paintable(None::<&gdk::Texture>);
                }
                Some(e.clone())
            }
            None => {
                if picture.paintable().is_some() {
                    picture.set_paintable(None::<&gdk::Texture>);
                }
                if scrolling || !browser::image_candidate(&entry) {
                    None
                } else {
                    Some(
                        state
                            .failed
                            .lock()
                            .expect("preview failures")
                            .get(&entry.path)
                            .cloned()
                            .or_else(|| browser::thumbnail_route(&entry.path).err())
                            .unwrap_or_else(|| {
                                if state.thumb_pending.contains_key(&signature(&entry)) {
                                    "Loading preview…".into()
                                } else {
                                    "Preview pending".into()
                                }
                            }),
                    )
                }
            }
        };
        let show_placeholder = picture.paintable().is_none();
        if let Some(placeholder) = picture.next_sibling().and_downcast::<gtk::Image>() {
            if placeholder.is_visible() != show_placeholder {
                placeholder.set_visible(show_placeholder);
            }
            if show_placeholder {
                self.browser.icons.bind(&placeholder, file_icon(&entry));
            }
        }
        let unavailable = show_placeholder
            && browser::image_candidate(&entry)
            && (browser::thumbnail_route(&entry.path).is_err()
                || state
                    .failed
                    .lock()
                    .expect("preview failures")
                    .contains_key(&entry.path));
        if let Some(warning) = image.last_child().and_downcast::<gtk::Image>() {
            if warning.is_visible() != unavailable {
                warning.set_visible(unavailable);
            }
            if unavailable {
                let warn_text = text.as_deref().unwrap_or("");
                if !scrolling {
                    if warning.tooltip_text().as_deref() != Some(warn_text) {
                        warning.set_tooltip_text(Some(warn_text));
                    }
                    warning.update_property(&[gtk::accessible::Property::Label(warn_text)]);
                }
            } else if warning.tooltip_text().is_some() {
                warning.set_tooltip_text(None);
                warning.update_property(&[gtk::accessible::Property::Label("")]);
            }
        }
        if !film {
            let subtext = if entry.directory {
                "Folder".into()
            } else if entry.size == browser::UNKNOWN_SIZE {
                entry.kind.clone()
            } else {
                format!("{} · {}", entry.kind, glib::format_size(entry.size))
            };
            if reason.text().as_str() != subtext {
                reason.set_text(&subtext);
            }
        }
        if scrolling {
            self.browser.scroll_state.tooltips_dirty.set(true);
        } else {
            let tooltip = if film {
                entry.name.clone()
            } else {
                format!(
                    "{}\n{}",
                    entry.path.display(),
                    text.as_deref().unwrap_or("")
                )
            };
            if tile.tooltip_text().as_deref() != Some(tooltip.as_str()) {
                tile.set_tooltip_text(Some(&tooltip));
            }
        }
    }
    fn paint_tiles(&self) {
        for item in self.browser.bound_tiles() {
            self.paint_tile(&item);
        }
    }
    pub(super) fn browser_pulse(self: &Rc<Self>) {
        if let Some(list) = self
            .browser
            .tree_scroll
            .child()
            .and_downcast::<gtk::ListView>()
            .filter(|list| list.is_mapped() && list.height() > 0)
        {
            if let Some(row) = self.browser.tree_reveal.take() {
                let position = row.position();
                if list.model().is_some_and(|model| position < model.n_items()) {
                    list.scroll_to(position, gtk::ListScrollFlags::NONE, None);
                }
            }
        }
        if let Some(film) = self
            .browser
            .filmstrip
            .child()
            .and_downcast::<gtk::ListView>()
            .filter(|film| film.is_mapped() && film.width() > 0)
        {
            if let Some(position) = self.browser.film_reveal.take() {
                film.scroll_to(position, gtk::ListScrollFlags::NONE, None);
            }
        }
        let location = {
            let state = self.browser.state.borrow();
            state.requested.clone().or_else(|| state.path.clone())
        };
        if *self.browser.drawn_location.borrow() != location {
            self.refresh_breadcrumbs();
            self.mark_folder_tree(location.as_deref());
        }
        let width = self.window.width();
        if width > 0
            && self.pages.visible_child_name().as_deref() == Some("browser")
            && !self.browser.sidebar_entered.replace(true)
            && width <= 1024
        {
            self.toggle_browser_nav();
        }
        if self.browser.recent_folder_open.borrow().is_some() {
            self.update_open_progress(false);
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
                && !pane.has_css_class("browser-split-collapsed")
                && !pane.has_css_class("browser-places-collapsed")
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
        self.schedule_browser_thumbnails();
    }

    pub(super) fn schedule_browser_thumbnails(self: &Rc<Self>) {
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
        if self.browser.partial_rows.get() || self.browser.thumb_frame_pending.get().is_some() {
            return;
        }
        if self.pages.visible_child_name().as_deref() == Some("browser")
            && self.browser.is_scrolling()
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
        if state.requested.is_some() || state.published_generation != state.generation {
            return;
        }
        let mut candidates = Vec::new();
        let mut pinned = HashSet::new();
        let mut grid_positions = Vec::new();
        for item in self.browser.bound_tiles() {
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
                if tile.has_css_class("browser-tile") {
                    grid_positions.push((item.position() as usize, bounds.y()));
                }
                pinned.insert(entry.path.clone());
                if state.cache.get(entry, None).is_none()
                    && !state
                        .failed
                        .lock()
                        .expect("preview failures")
                        .contains_key(&entry.path)
                    && !state.thumb_pending.contains_key(&signature(entry))
                    && !entry.directory
                    && browser::thumbnail_route(&entry.path).is_ok()
                {
                    candidates.push((item.position() as u64 + 1, entry.clone()));
                }
            }
        }
        if let Some(entry) = preview.as_ref() {
            pinned.insert(entry.path.clone());
            if browser::thumbnail_route(&entry.path).is_ok()
                && state.cache.get(entry, None).is_none()
                && !state
                    .failed
                    .lock()
                    .expect("preview failures")
                    .contains_key(&entry.path)
                && !state.thumb_pending.contains_key(&signature(entry))
            {
                candidates.push((u64::MAX, entry.clone()));
            }
        }
        grid_positions.sort_unstable_by_key(|&(position, _)| position);
        let view =
            grid_positions
                .first()
                .zip(grid_positions.last())
                .map(|(&(first, y), &(last, _))| {
                    let columns = grid_positions
                        .iter()
                        .position(|&(_, next_y)| (next_y - y).abs() > 2.0)
                        .unwrap_or_else(|| {
                            (self.browser.grid.width() / self.browser.zoom.get().grid_width())
                                .clamp(1, 30) as usize
                        });
                    let forward = state.prefetch_view.is_none_or(|(old, _, _, forward)| {
                        if old == first {
                            forward
                        } else {
                            first > old
                        }
                    });
                    (first, last, columns, forward)
                });
        if view != state.prefetch_view {
            self.thumbnail_worker.borrow_mut().cancel_speculation();
            state.prefetch_view = view;
            state.prefetch_failed.clear();
        }
        for ((path, ..), (cancel, speculative)) in &state.thumb_pending {
            if !*speculative && !pinned.contains(path) {
                cancel.cancel();
            }
        }
        let had_visible = !candidates.is_empty();
        for entry in tw::visible_candidates(candidates) {
            if !self.thumbnail_worker.borrow().can_start_visible() {
                break;
            }
            state.serial += 1;
            let cancel = CancelToken::default();
            let request = tw::Request {
                serial: state.serial,
                folder: state.published_folder_epoch,
                entry: entry.clone(),
                edge: None,
                speculative: false,
                cancel: cancel.clone(),
            };
            if !self.thumbnail_worker.borrow_mut().enqueue(request) {
                break;
            }
            state
                .thumb_pending
                .insert(signature(&entry), (cancel, false));
        }
        drop(state);
        self.update_preview_decode(preview.as_ref());
        if had_visible || !self.thumbnail_worker.borrow().can_speculate() {
            return;
        }
        let Some((first, last, columns, forward)) = view else {
            return;
        };
        let mut state = self.browser.state.borrow_mut();
        for at in scroll_ring(first, last, columns, forward, state.visible.len()) {
            let entry = state.visible[at].clone();
            if entry.directory
                || pinned.contains(&entry.path)
                || state.prefetch_failed.contains(&entry.path)
                || state.thumb_pending.contains_key(&signature(&entry))
                || state.cache.get(&entry, None).is_some()
                || state
                    .failed
                    .lock()
                    .expect("preview failures")
                    .contains_key(&entry.path)
                || browser::thumbnail_route(&entry.path).is_err()
            {
                continue;
            }
            state.serial += 1;
            let cancel = CancelToken::default();
            if self.thumbnail_worker.borrow_mut().enqueue(tw::Request {
                serial: state.serial,
                folder: state.published_folder_epoch,
                entry: entry.clone(),
                edge: None,
                cancel: cancel.clone(),
                speculative: true,
            }) {
                state
                    .thumb_pending
                    .insert(signature(&entry), (cancel, true));
            }
            break;
        }
    }
    fn update_preview_decode(self: &Rc<Self>, entry: Option<&std::sync::Arc<Entry>>) {
        let picture = &self.browser.metadata_preview;
        let mut decode = self.browser.preview_decode.borrow_mut();
        let mut state = self.browser.state.borrow_mut();
        let entry = entry.filter(|entry| {
            !entry.kind.eq_ignore_ascii_case("vlys")
                && entry.size != browser::UNKNOWN_SIZE
                && browser::thumbnail_route(&entry.path).is_ok()
                && picture.width() > 0
                && picture.height() > 0
                && state.requested.is_none()
        });
        let target = entry.map(|entry| {
            let identity = signature(entry);
            let source = decode
                .pixels
                .as_ref()
                .filter(|(cached, _)| *cached == identity)
                .map(|(_, (_, dimensions, _))| *dimensions)
                .or_else(|| {
                    state.cache.get(entry, None).and_then(|thumb| {
                        thumb
                            .pixels
                            .as_ref()
                            .ok()
                            .map(|(_, dimensions, _)| *dimensions)
                    })
                });
            (
                identity,
                preview_edge(
                    picture.width(),
                    picture.height(),
                    picture.scale_factor(),
                    source,
                ),
            )
        });
        if decode.target != target {
            if let Some(wake) = decode.wake.take() {
                wake.remove();
            }
            if let Some((_, cancel)) = decode.active.take() {
                cancel.cancel();
            }
            decode.target = target;
            decode.since = Some(Instant::now());
            decode.failed = false;
        }
        let (Some(entry), Some((identity, edge))) = (entry, decode.target.clone()) else {
            return;
        };
        if edge == 256
            && (state.thumb_pending.contains_key(&identity)
                || state.cache.get(entry, None).is_some())
        {
            return;
        }
        if let Some(thumb) = state.cache.touch(entry, Some(edge)) {
            if let Ok(pixels) = &thumb.pixels {
                let changed = decode
                    .pixels
                    .as_ref()
                    .is_none_or(|(cached, (texture, ..))| {
                        cached != &identity || texture != &pixels.0
                    });
                decode.pixels = Some((identity, pixels.clone()));
                if changed {
                    self.browser.metadata_preview.set_paintable(Some(&pixels.0));
                }
            }
            return;
        }
        if decode.active.is_some()
            || decode.failed
            || decode
                .pixels
                .as_ref()
                .is_some_and(|(cached, (texture, _, _))| {
                    cached == &identity && texture.width().max(texture.height()) >= edge as i32
                })
        {
            return;
        }
        if let Some(remaining) = decode
            .since
            .and_then(|since| Duration::from_millis(100).checked_sub(since.elapsed()))
            .filter(|remaining| !remaining.is_zero())
        {
            if decode.wake.is_none() {
                let weak = Rc::downgrade(self);
                decode.wake = Some(glib::timeout_add_local_once(
                    remaining.max(Duration::from_millis(1)),
                    move || {
                        if let Some(ui) = weak.upgrade() {
                            ui.browser.preview_decode.borrow_mut().wake.take();
                            if !ui.closed.get() {
                                ui.browser_pulse();
                            }
                        }
                    },
                ));
            }
            return;
        }
        state.serial += 1;
        let cancel = CancelToken::default();
        if self.thumbnail_worker.borrow_mut().enqueue(tw::Request {
            serial: state.serial,
            folder: state.published_folder_epoch,
            entry: entry.clone(),
            edge: Some(edge),
            speculative: false,
            cancel: cancel.clone(),
        }) {
            decode.active = Some((state.serial, cancel));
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
        self.browser.set_preview_focusable(
            preview
                .as_ref()
                .is_some_and(|entry| browser::thumbnail_route(&entry.path).is_ok()),
        );
        let state = self.browser.state.borrow();
        let decode = self.browser.preview_decode.borrow();
        let entry = preview.or_else(|| {
            let bits = self.browser.selection.selection();
            (!selected.is_empty())
                .then(|| state.visible.get(bits.nth(0) as usize).cloned())
                .flatten()
        });
        // Always replace pixels, including clearing on unsupported, empty or changed selection.
        let texture = entry
            .as_ref()
            .filter(|_| selected.len() == 1)
            .and_then(|entry| {
                decode
                    .pixels
                    .as_ref()
                    .filter(|(cached, _)| *cached == signature(entry))
                    .map(|(_, pixels)| pixels)
                    .or_else(|| {
                        state
                            .cache
                            .get(entry, None)
                            .and_then(|t| t.pixels.as_ref().ok())
                    })
            });
        self.browser
            .metadata_preview
            .set_paintable(texture.map(|(texture, _, _)| texture));
        let Some(entry) = entry else {
            self.browser.metadata_name.set_text("");
            self.browser.metadata_name.set_tooltip_text(None);
            self.browser.metadata.set_tooltip_text(None);
            self.browser.metadata.set_text("Select an image to preview");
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
        } else if decode.failed
            || state
                .failed
                .lock()
                .expect("preview failures")
                .contains_key(&entry.path)
            || browser::thumbnail_route(&entry.path).is_err()
        {
            format!("{} · Preview unavailable", entry.kind)
        } else {
            format!("{} · Preview loading…", entry.kind)
        };
        self.browser.metadata.set_text(&format!(
            "{}\n{}",
            detail,
            if entry.directory {
                format!("{} selected", selected.len())
            } else {
                format!(
                    "{} · {} selected",
                    if entry.size == browser::UNKNOWN_SIZE {
                        "—".into()
                    } else {
                        glib::format_size(entry.size)
                    },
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
        let path = self.navigation_path();
        let next = path.and_then(|p| self.browser.adjacent_path(&p, forward));
        if let Some(path) = next {
            self.navigation_forward.set(forward);
            if let Some(ticket) = self.replacement_load.get() {
                self.supersede_photo_open(ticket, path);
            } else {
                self.open_path(path);
            }
        } else {
            self.message("No adjacent file in the current sorted / filtered folder list.");
        }
    }

    pub(super) fn warm_adjacent_photos(&self) {
        let page = self.pages.visible_child_name();
        let pending = self.replacement_edge.get();
        if !self.window.is_mapped()
            || match page.as_deref() {
                Some("editor") => pending.is_none() && !self.viewer.get(),
                Some("browser") => pending.is_none(),
                _ => true,
            }
        {
            return;
        }
        let generation = {
            let state = self.browser.state.borrow();
            if state.requested.is_some() || state.published_generation != state.generation {
                return;
            }
            state.published_generation
        };
        let tabs = self.tabs.borrow();
        let (tab, edge) = if let Some((id, edge)) = pending {
            let Some(tab) = tabs.items.iter().find(|tab| tab.id == id) else {
                return;
            };
            (tab, edge)
        } else {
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
            (tab, self.view_fit_edge())
        };
        let key = (tab.id, generation, edge);
        if self.warmed_for.get() == Some(key) {
            return;
        }
        let Some(path) = &tab.source else { return };
        let forward = self.navigation_forward.get();
        let previous = self.browser.adjacent_path(path, !forward);
        let mut next = self.browser.adjacent_path(path, forward);
        let mut paths = Vec::with_capacity(5);
        for _ in 0..4 {
            let Some(path) = next else { break };
            next = self.browser.adjacent_path(&path, forward);
            paths.push(path);
        }
        paths.extend(previous);
        paths.retain(|path| {
            crate::worker::viewing::supports(path)
                && !tabs
                    .items
                    .iter()
                    .any(|tab| tab.source.as_ref() == Some(path))
        });
        self.worker.borrow_mut().warm_fit(paths, edge);
        self.warmed_for.set(Some(key));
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
        let commands = self
            .browser
            .toolbar_commands
            .measure(gtk::Orientation::Horizontal, -1)
            .0;
        let available = width - commands - 32;
        let active = self.browser.search_focused.get();
        let compact = if active {
            available < 304
        } else {
            available < 168
        };
        if compact {
            self.browser.search.add_css_class("compact");
        } else {
            self.browser.search.remove_css_class("compact");
        }
        let search = self
            .browser
            .search
            .measure(gtk::Orientation::Horizontal, -1)
            .0;
        self.browser.toolbar.set_orientation(if available < search {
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
        self.paint_tiles();
    }
    pub(super) fn remember_location(self: &Rc<Self>, folder: &std::path::Path) {
        let path = next_recent_location(
            folder,
            self.browser.recents.borrow().first().map(PathBuf::as_path),
        );
        let Some(path) = path else {
            return;
        };
        {
            let mut recents = self.browser.recents.borrow_mut();
            recents.retain(|p| p != &path);
            recents.insert(0, path);
            recents.truncate(8);
        }
        self.save_recents();
        self.refresh_recents();
    }
    fn finish_recent_folder_open(&self, path: &std::path::Path) -> bool {
        let mut pending = self.browser.recent_folder_open.borrow_mut();
        if pending.as_ref().is_some_and(|(recent, _)| recent == path) {
            pending.take();
            true
        } else {
            false
        }
    }

    fn save_recents(&self) {
        if !save_recent_locations(&recent_locations_file(), &self.browser.recents.borrow()) {
            self.message("Recent locations couldn’t be saved.");
        }
    }

    pub(super) fn refresh_recents(self: &Rc<Self>) {
        let container = &self.browser.welcome_recents;
        clear_box(container);
        let recents = self.browser.recents.borrow();
        self.recents_group.set_visible(!recents.is_empty());
        if let Some(scroll) = container
            .ancestor(gtk::ScrolledWindow::static_type())
            .and_downcast::<gtk::ScrolledWindow>()
        {
            let vertical = if recents.len() > 5 {
                gtk::PolicyType::Automatic
            } else {
                gtk::PolicyType::Never
            };
            scroll.set_policy(gtk::PolicyType::Never, vertical);
        }
        for (index, path) in recents.iter().enumerate() {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
            row.add_css_class("recent-location");
            let leaf = path.file_name().map_or_else(
                || path.display().to_string(),
                |name| name.to_string_lossy().into_owned(),
            );
            let open = gtk::Button::new();
            open.add_css_class("flat");
            open.add_css_class("recent-open");
            open.set_widget_name("recent-open");
            let content = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let is_file = path.is_file();
            let icon = gtk::Image::from_icon_name(if is_file {
                "image-x-generic-symbolic"
            } else {
                "folder-symbolic"
            });
            icon.set_pixel_size(16);
            content.append(&icon);
            let labels = gtk::CenterBox::new();
            labels.set_hexpand(true);
            let leaf = gtk::Label::new(Some(&leaf));
            leaf.set_xalign(0.);
            leaf.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
            leaf.set_width_chars(1);
            leaf.add_css_class("recent-leaf");
            let parent = path
                .parent()
                .map_or_else(String::new, |parent| parent.display().to_string());
            let parent = gtk::Label::new(Some(&parent));
            parent.set_xalign(0.);
            parent.set_margin_start(8);
            parent.set_hexpand(true);
            parent.set_ellipsize(gtk::pango::EllipsizeMode::End);
            parent.add_css_class("recent-parent");
            // Bound the leaf to 48% of the allocated text area, including at large text sizes.
            let leaf_cap = adw::Clamp::builder().child(&leaf).build();
            labels.set_start_widget(Some(&leaf_cap));
            labels.set_end_widget(Some(&parent));
            labels.add_tick_callback(move |labels, _| {
                let cap = (labels.width() * 48 / 100).max(1);
                if leaf_cap.maximum_size() != cap {
                    leaf_cap.set_maximum_size(cap);
                    leaf_cap.set_tightening_threshold(cap);
                }
                glib::ControlFlow::Continue
            });
            content.append(&labels);
            open.set_child(Some(&content));
            open.set_hexpand(true);
            let name = format!("Open {}", path.display());
            open.set_tooltip_text(Some(&name));
            open.update_property(&[gtk::accessible::Property::Label(&name)]);
            let weak = Rc::downgrade(self);
            let p = path.clone();
            open.connect_clicked(move |_| {
                if let Some(ui) = weak.upgrade().filter(|ui| ui.browser.recent_folder_open.borrow().is_none()) {
                    if p.is_dir() {
                        ui.browser.recent_folder_open.replace(Some((p.clone(), Instant::now())));
                        ui.request_folder(p.clone());
                    } else if p.is_file() {
                        ui.open_path(p.clone());
                    } else {
                        ui.message("This recent location is not available. You can remove it from the list.");
                    }
                }
            });
            row.append(&open);
            let remove = gtk::Button::from_icon_name("list-remove-symbolic");
            remove.set_widget_name("recent-remove");
            remove.add_css_class("flat");
            remove.set_valign(gtk::Align::Center);
            let remove_label = format!("Remove recent location {}", path.display());
            remove.set_tooltip_text(Some(&remove_label));
            remove.update_property(&[gtk::accessible::Property::Label(&remove_label)]);
            let weak = Rc::downgrade(self);
            remove.connect_clicked(move |_| {
                if let Some(ui) = weak.upgrade() {
                    ui.browser.recents.borrow_mut().remove(index);
                    ui.save_recents();
                    ui.refresh_recents();
                    let count = ui.browser.recents.borrow().len();
                    if count == 0 {
                        ui.welcome_open.grab_focus();
                    } else if let Some(next) = ui
                        .browser
                        .welcome_recents
                        .observe_children()
                        .item(index.min(count - 1) as u32)
                        .and_downcast::<gtk::Box>()
                    {
                        if let Some(button) = next.last_child() {
                            button.grab_focus();
                        }
                    }
                }
            });
            row.append(&remove);
            for (button, remove_column) in [(open, false), (remove, true)] {
                let keys = gtk::EventControllerKey::new();
                let row = row.downgrade();
                keys.connect_key_pressed(move |_, key, _, modifiers| {
                    if !(modifiers & gtk::accelerator_get_default_mod_mask()).is_empty() {
                        return glib::Propagation::Proceed;
                    }
                    let sibling = row.upgrade().and_then(|row| match key {
                        gdk::Key::Up => row.prev_sibling(),
                        gdk::Key::Down => row.next_sibling(),
                        _ => None,
                    });
                    if let Some(button) = sibling.and_then(|row| {
                        if remove_column {
                            row.last_child()
                        } else {
                            row.first_child()
                        }
                    }) {
                        button.grab_focus();
                        return glib::Propagation::Stop;
                    }
                    glib::Propagation::Proceed
                });
                button.add_controller(keys);
            }
            container.append(&row);
        }
    }
}

fn next_recent_location(
    folder: &std::path::Path,
    current: Option<&std::path::Path>,
) -> Option<PathBuf> {
    if current == Some(folder) {
        return None;
    }
    let canonical = folder.canonicalize().ok()?;
    (current != Some(canonical.as_path()) && canonical.is_dir()).then_some(canonical)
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
                    Ok(metadata) => metadata.is_dir() || metadata.is_file(),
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
    fn preview_edge_fits_orientation_buckets_and_caps() {
        assert_eq!(preview_edge(350, 200, 1, Some([4000, 2000])), 384);
        assert_eq!(preview_edge(350, 200, 2, Some([2000, 4000])), 512);
        assert_eq!(preview_edge(2000, 2000, 2, Some([2000, 1000])), 2000);
        assert_eq!(preview_edge(2000, 2000, 2, Some([5000, 4000])), 2048);
        assert_eq!(preview_edge(200, 100, 1, Some([70, 60])), 70);
    }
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
            edge: None,
            speculative: false,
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
            entry("old/gone.png", 10, Some(now)),
            entry("old/same.png", 10, Some(now)),
            entry("old/size.png", 10, Some(now)),
            entry("old/time.png", 10, Some(now)),
        ];
        let mut state = Folder::default();
        for e in &original {
            state.cache.insert(Thumbnail {
                path: e.path.clone(),
                size: e.size,
                modified: e.modified,
                edge: None,
                pixels: Err("controlled cache entry; no GTK required".into()),
            });
        }
        state.retain_thumbnails(&[], std::path::Path::new("new"));
        assert_eq!(state.cache.paths.len(), 4);
        state.retain_thumbnails(
            &[
                original[1].clone(),
                entry("old/size.png", 11, Some(now)),
                entry("old/time.png", 10, None),
            ],
            std::path::Path::new("old"),
        );
        assert_eq!(state.cache.paths.len(), 1);
        assert!(state.cache.get(&original[1], None).is_some());
    }
    #[test]
    fn thumbnail_lru_evicts_capacity_and_pressure_in_touch_order() {
        let mut state = Folder::default();
        let entry = |index: usize| Entry {
            path: format!("{index}.jpg").into(),
            name: format!("{index}.jpg"),
            kind: "JPG".into(),
            directory: false,
            size: 1,
            modified: None,
        };
        let thumb = |index, edge| Thumbnail {
            path: entry(index).path,
            size: 1,
            modified: None,
            edge,
            pixels: Err("no texture required".into()),
        };
        for index in 0..512 {
            state.cache.insert(thumb(index, None));
        }
        assert!(state.cache.touch(&entry(0), None).is_some());
        state.cache.insert(thumb(0, Some(384)));
        assert!(state.cache.get(&entry(1), None).is_none());
        assert!(state.cache.get(&entry(0), Some(384)).is_some());
        state.cache.insert(thumb(2, None));
        assert!(state.cache.get(&entry(3), None).is_some());
        let request = tw::Request {
            serial: 1,
            folder: 1,
            entry: std::sync::Arc::new(entry(0)),
            edge: None,
            speculative: false,
            cancel: CancelToken::default(),
        };
        assert!(state.relieve_thumbnail_pressure(&request));
        assert!(!state.relieve_thumbnail_pressure(&request));
        assert!(state.cache.get(&entry(66), None).is_none());
        assert!(state.cache.get(&entry(67), None).is_some());
        assert!(state.cache.get(&entry(2), None).is_some());
        assert!(state.cache.get(&entry(0), None).is_some());
    }

    #[test]
    fn already_top_recent_location_needs_no_update() {
        let folder = std::env::current_dir().unwrap().canonicalize().unwrap();
        assert_eq!(next_recent_location(&folder, Some(&folder)), None);
        assert_eq!(next_recent_location(&folder.join("."), Some(&folder)), None);
        assert_eq!(next_recent_location(&folder, None), Some(folder));
    }

    #[test]
    fn prefetch_ring_is_directional_and_limited_to_two_rows() {
        assert_eq!(
            scroll_ring(9, 14, 3, true, 20).collect::<Vec<_>>(),
            [15, 16, 17, 18, 19, 8, 7, 6, 5, 4, 3]
        );
        assert_eq!(
            scroll_ring(3, 8, 3, false, 20).collect::<Vec<_>>(),
            [2, 1, 0, 9, 10, 11, 12, 13, 14]
        );
    }
    #[test]
    fn failure_markers_survive_texture_eviction_and_interaction_cancellation() {
        let mut state = Folder::default();
        state
            .failed
            .lock()
            .unwrap()
            .insert("bad.png".into(), "budget".into());
        state.cache = ThumbnailCache::default();
        state.thumb_pending.clear();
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
    fn scroll_state_ignores_subpixel_jitter_and_settles_after_window() {
        let state = ScrollState::default();
        let t0 = Instant::now();
        assert!(!state.is_active_at(t0));
        assert!(!state.note_scroll_delta(0.5, t0));
        assert!(!state.is_active_at(t0));
        assert!(state.note_scroll_delta(120.0, t0));
        assert!(state.is_active_at(t0 + Duration::from_millis(SCROLL_SETTLE_MS - 1)));
        assert!(!state.is_active_at(t0 + Duration::from_millis(SCROLL_SETTLE_MS)));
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
