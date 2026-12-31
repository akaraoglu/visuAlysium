use super::*;
use crate::browser::{self, Entry, Sort};
use crate::icons::{self, Icons};
use crate::worker::{browser_worker as bw, thumbnail_worker as tw, viewing::FileStamp};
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
const RAM_THUMB_MAX_SLOTS: usize = 2_048;
const RAM_THUMB_MAX_BYTES: usize = 224 << 20;

struct Thumbnail {
    stamp: Option<FileStamp>,
    path: PathBuf,
    size: u64,
    modified: Option<std::time::SystemTime>,
    edge: Option<u32>,
    bytes: usize,
    pixels: Result<(gdk::Texture, [u32; 2], String), String>,
}
type ThumbnailVariant = (
    u64,
    Option<std::time::SystemTime>,
    Option<FileStamp>,
    Option<u32>,
);
type ThumbnailLink = Option<usize>;

#[derive(Default)]
struct ThumbnailCache {
    paths: HashMap<PathBuf, HashMap<ThumbnailVariant, usize>>,
    slots: Vec<Option<ThumbnailNode>>,
    free: Vec<usize>,
    oldest: ThumbnailLink,
    newest: ThumbnailLink,
    total_bytes: usize,
}

struct ThumbnailNode {
    thumbnail: Thumbnail,
    older: ThumbnailLink,
    newer: ThumbnailLink,
}

impl ThumbnailCache {
    fn index(&self, entry: &Entry, edge: Option<u32>) -> Option<usize> {
        let variants = self.paths.get(&entry.path)?;
        if entry.size == browser::UNKNOWN_SIZE && entry.modified.is_none() {
            return variants
                .iter()
                .find(|&(&(_, _, _, cached_edge), _)| cached_edge == edge)
                .map(|(_, &index)| index);
        }
        variants
            .get(&(entry.size, entry.modified, entry.stamp, edge))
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
        let unknown = entry.size == browser::UNKNOWN_SIZE && entry.modified.is_none();
        self.paths
            .get(&entry.path)
            .into_iter()
            .flatten()
            .filter(move |&(&(size, modified, stamp, _), _)| {
                unknown
                    || (stamp == entry.stamp && size == entry.size && modified == entry.modified)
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
        self.total_bytes = self.total_bytes.saturating_sub(thumbnail.bytes);
        let variants = self.paths.get_mut(&thumbnail.path).expect("thumbnail path");
        variants.remove(&(
            thumbnail.size,
            thumbnail.modified,
            thumbnail.stamp,
            thumbnail.edge,
        ));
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
        let variant = (
            thumbnail.size,
            thumbnail.modified,
            thumbnail.stamp,
            thumbnail.edge,
        );
        if let Some(&index) = self
            .paths
            .get(&thumbnail.path)
            .and_then(|variants| variants.get(&variant))
        {
            self.remove(index);
        }
        while (self.slots.len() >= RAM_THUMB_MAX_SLOTS && self.free.is_empty())
            || (self.total_bytes + thumbnail.bytes > RAM_THUMB_MAX_BYTES && self.oldest.is_some())
        {
            if !self.evict_oldest() {
                break;
            }
        }
        let index = self.free.pop().unwrap_or_else(|| {
            self.slots.push(None);
            self.slots.len() - 1
        });
        self.total_bytes += thumbnail.bytes;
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
pub(super) type FileSignature = (PathBuf, Option<FileStamp>);
pub(super) type PreviewPixels = (gdk::Texture, [u32; 2], String);

#[derive(Default)]
struct PreviewDecode {
    target: Option<(FileSignature, u32)>,
    since: Option<Instant>,
    deadline: Option<Instant>,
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

fn strip_verbatim_prefix(raw: &str) -> String {
    if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        raw.to_string()
    }
}

fn display_path(path: &std::path::Path) -> String {
    strip_verbatim_prefix(&path.display().to_string())
}

fn path_leaf_name(path: &std::path::Path) -> String {
    path.file_name().map_or_else(
        || display_path(path),
        |name| name.to_string_lossy().into_owned(),
    )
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
    (entry.path.clone(), entry.stamp)
}

fn scroll_ring(
    first: usize,
    last: usize,
    columns: usize,
    forward: bool,
    len: usize,
) -> impl Iterator<Item = usize> {
    let ahead_rows = 4;
    let behind_rows = 1;
    let (before_count, after_count) = if forward {
        (columns * behind_rows, columns * ahead_rows)
    } else {
        (columns * ahead_rows, columns * behind_rows)
    };
    let before = (first.saturating_sub(before_count)..first).rev();
    let after = last + 1..(last + 1 + after_count).min(len);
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
    thumb_pending: HashMap<PathBuf, (u64, CancelToken, bool)>,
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
                        && entry.stamp == thumbnail.stamp
                        && entry.size == thumbnail.size
                        && entry.modified == thumbnail.modified
                })
        });
    }

    fn insert_thumbnail(
        &mut self,
        request: &tw::Request,
        observed: Option<FileStamp>,
        pixels: PreviewPixels,
    ) {
        let stamp = observed.or(request.entry.stamp);
        let (size, modified) = stamp
            .map(FileStamp::size_and_modified)
            .unwrap_or((request.entry.size, request.entry.modified));
        let bytes = (pixels.0.width().max(0) as usize)
            .saturating_mul(pixels.0.height().max(0) as usize)
            .saturating_mul(4);
        self.cache.insert(Thumbnail {
            path: request.entry.path.clone(),
            stamp,
            size,
            modified,
            edge: request.edge,
            bytes,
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

    fn accepts_thumbnail(&self, request: &tw::Request, observed: Option<FileStamp>) -> bool {
        let stamp = observed.or(request.entry.stamp);
        let (size, modified) = stamp
            .map(FileStamp::size_and_modified)
            .unwrap_or((request.entry.size, request.entry.modified));
        request.folder == self.published_folder_epoch
            && request.cancel.check().is_ok()
            && lookup_entry(&self.entries, &request.entry.path).is_some_and(|entry| {
                !entry.directory
                    && ((entry.size == browser::UNKNOWN_SIZE && entry.modified.is_none())
                        || (entry.stamp == stamp
                            && entry.size == size
                            && entry.modified == modified))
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
        .binary_search_by(|entry| entry.path.as_os_str().cmp(path.as_os_str()))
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
mod index_model {
    use gtk::{gio, glib, prelude::*, subclass::prelude::*};
    use std::{cell::RefCell, collections::HashMap, sync::Arc};

    #[derive(Clone, Default)]
    pub(super) enum Backing {
        #[default]
        Empty,
        Contiguous(u32),
        Mapped(Arc<Vec<u32>>),
    }

    impl Backing {
        fn len(&self) -> u32 {
            match self {
                Self::Empty => 0,
                Self::Contiguous(len) => *len,
                Self::Mapped(indices) => indices.len() as u32,
            }
        }

        fn get(&self, position: u32) -> Option<u32> {
            match self {
                Self::Empty => None,
                Self::Contiguous(len) => (position < *len).then_some(position),
                Self::Mapped(indices) => indices.get(position as usize).copied(),
            }
        }
    }

    #[derive(Default)]
    pub struct IndexListModel {
        backing: RefCell<Backing>,
        // Weak cache keyed by position preserves GObject pointer identity while
        // GTK's ListItemManager holds a strong reference to live bound items,
        // preventing scroll-time rebind thrashing while keeping O(visible) RAM.
        live: RefCell<HashMap<u32, glib::WeakRef<glib::BoxedAnyObject>>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for IndexListModel {
        const NAME: &'static str = "VisualysiumIndexListModel";
        type Type = super::IndexListModel;
        type Interfaces = (gio::ListModel,);
    }

    impl ObjectImpl for IndexListModel {}

    impl ListModelImpl for IndexListModel {
        fn item_type(&self) -> glib::Type {
            glib::BoxedAnyObject::static_type()
        }

        fn n_items(&self) -> u32 {
            self.backing.borrow().len()
        }

        fn item(&self, position: u32) -> Option<glib::Object> {
            let value = self.backing.borrow().get(position)?;
            let mut live = self.live.borrow_mut();
            if let Some(existing) = live.get(&position).and_then(glib::WeakRef::upgrade) {
                return Some(existing.upcast());
            }
            if live.len() >= 512 {
                live.retain(|_, weak| weak.upgrade().is_some());
            }
            let object = glib::BoxedAnyObject::new(value);
            let weak = glib::WeakRef::new();
            weak.set(Some(&object));
            live.insert(position, weak);
            Some(object.upcast())
        }
    }

    impl IndexListModel {
        pub(super) fn replace(&self, next: Backing) {
            let removed = self.backing.borrow().len();
            let added = next.len();
            self.live.borrow_mut().clear();
            *self.backing.borrow_mut() = next;
            if removed != 0 || added != 0 {
                self.obj().items_changed(0, removed, added);
            }
        }

        pub(super) fn value_at(&self, position: u32) -> Option<u32> {
            self.backing.borrow().get(position)
        }
    }
}

glib::wrapper! {
    pub struct IndexListModel(ObjectSubclass<index_model::IndexListModel>)
        @implements gio::ListModel;
}

impl IndexListModel {
    pub(super) fn empty() -> Self {
        glib::Object::new()
    }

    pub(super) fn contiguous(len: u32) -> Self {
        let model = Self::empty();
        model.set_contiguous(len);
        model
    }

    pub(super) fn mapped(indices: std::sync::Arc<Vec<u32>>) -> Self {
        let model = Self::empty();
        model.set_mapped(indices);
        model
    }

    pub(super) fn set_contiguous(&self, len: u32) {
        use glib::subclass::types::ObjectSubclassIsExt;
        self.imp().replace(index_model::Backing::Contiguous(len));
    }

    pub(super) fn set_mapped(&self, indices: std::sync::Arc<Vec<u32>>) {
        use glib::subclass::types::ObjectSubclassIsExt;
        self.imp().replace(index_model::Backing::Mapped(indices));
    }

    pub(super) fn value_at(&self, position: u32) -> Option<u32> {
        use glib::subclass::types::ObjectSubclassIsExt;
        self.imp().value_at(position)
    }
}

fn item_index(object: Option<glib::Object>) -> Option<usize> {
    let boxed = object?.downcast::<glib::BoxedAnyObject>().ok()?;
    let value: std::cell::Ref<'_, u32> = boxed.borrow();
    Some(*value as usize)
}

const RETIRE_DIR_BATCH: usize = 512;

struct PreviousRows {
    model: Option<IndexListModel>,
    selection: gtk::Bitset,
    paths: Vec<PathBuf>,
    primary: Option<PathBuf>,
    anchor: Option<PathBuf>,
}
pub(super) const BROWSE_HOLD_INTERVAL: Duration = Duration::from_millis(65);

#[derive(Clone, Copy, Default)]
pub(super) struct BrowseArrowPace {
    held: Option<gdk::Key>,
    last_step: Option<Instant>,
    released: Option<(gdk::Key, Instant)>,
}

impl BrowseArrowPace {
    pub(super) fn press(&mut self, key: gdk::Key, now: Instant) -> bool {
        let synthetic_repeat = self.released.is_some_and(|(rel_key, rel_at)| {
            input::is_synthetic_key_repeat(rel_key, rel_at, key, now)
        });
        self.released = None;
        if self.held == Some(key) || synthetic_repeat {
            self.held = Some(key);
            if self
                .last_step
                .is_some_and(|last| now.saturating_duration_since(last) < BROWSE_HOLD_INTERVAL)
            {
                return false;
            }
            self.last_step = Some(now);
            return true;
        }
        self.held = Some(key);
        self.last_step = Some(now);
        true
    }

    pub(super) fn release(&mut self, key: gdk::Key, now: Instant) {
        if self.held == Some(key) {
            self.released = Some((key, now));
        }
    }

    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }
}

pub(super) const FILMSTRIP_MIN_HEIGHT: i32 = 70;
pub(super) const FILMSTRIP_DEFAULT_HEIGHT: i32 = 88;
pub(super) const FILMSTRIP_MAX_HEIGHT: i32 = 210;

pub(super) fn filmstrip_tile_metrics(strip_height: i32) -> (i32, i32, i32, i32) {
    let h = strip_height.clamp(FILMSTRIP_MIN_HEIGHT, FILMSTRIP_MAX_HEIGHT);
    let tile_h = (h - 14).max(56);
    let pic_h = (tile_h - 10).max(46);
    let pic_w = (pic_h * 3) / 2;
    let tile_w = pic_w + 10;
    (tile_w, tile_h, pic_w, pic_h)
}

pub(super) fn filmstrip_wheel_target(
    current: f64,
    upper: f64,
    page_size: f64,
    dy: f64,
    pitch: f64,
    is_wheel: bool,
) -> f64 {
    let max = (upper - page_size).max(0.);
    let delta = if is_wheel { dy * pitch } else { dy };
    (current + delta).clamp(0., max)
}

fn normalize_nav_key(key: gdk::Key) -> gdk::Key {
    match key {
        gdk::Key::KP_Page_Up => gdk::Key::Page_Up,
        gdk::Key::KP_Page_Down => gdk::Key::Page_Down,
        gdk::Key::KP_Left => gdk::Key::Left,
        gdk::Key::KP_Right => gdk::Key::Right,
        gdk::Key::KP_Up => gdk::Key::Up,
        gdk::Key::KP_Down => gdk::Key::Down,
        other => other,
    }
}

pub(super) fn viewport_fit(viewport: f64, extent: f64, pitch: f64) -> usize {
    if !viewport.is_finite() || !pitch.is_finite() || viewport <= 0. || pitch <= 0. {
        return 1;
    }
    let e = if extent.is_finite() {
        extent.clamp(0., pitch)
    } else {
        pitch
    };
    let gap = (pitch - e).max(0.);
    (((viewport + gap) / pitch.max(1.)).floor() as usize).max(1)
}

pub(super) fn page_jump_target(
    current: Option<usize>,
    total: usize,
    step: usize,
    down: bool,
) -> Option<usize> {
    if total == 0 {
        return None;
    }
    let step = step.max(1);
    let start = current.unwrap_or(0).min(total - 1);
    let target = if down {
        start.saturating_add(step).min(total - 1)
    } else {
        start.saturating_sub(step)
    };
    Some(target)
}

pub(super) fn page_range_bounds(anchor: usize, target: usize) -> (u32, u32) {
    let start = anchor.min(target);
    let end = anchor.max(target);
    (start as u32, (end - start + 1) as u32)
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
    custom_favorites: RefCell<Vec<PathBuf>>,
    favorites: RefCell<HashMap<PathBuf, bool>>,
    favorites_busy: Cell<bool>,
    nav_toggle: gtk::Button,
    folder_menu: gtk::MenuButton,
    pin_favorite_btn: gtk::Button,
    view_switch: gtk::Button,
    view_switch_icon: gtk::Image,
    view_buttons: [gtk::ToggleButton; 3],
    last_non_grid: Cell<u32>,
    pub thumb_zoom_box: gtk::Box,
    thumb_zoom: gtk::Scale,
    thumb_zoom_dec: gtk::Button,
    thumb_zoom_inc: gtk::Button,
    thumb_zoom_sync: Cell<bool>,
    pub(super) arrow_pace: Cell<BrowseArrowPace>,
    browse_cursor: Cell<Option<u32>>,
    page_anchor: Cell<Option<u32>>,
    page_stepping: Cell<bool>,
    last_page_step: Cell<(u32, usize)>,
    film_cursor: Cell<Option<u32>>,
    film_page_anchor: Cell<Option<u32>>,
    film_page_stepping: Cell<bool>,
    last_film_page_step: Cell<usize>,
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
    pub filmstrip_dock: gtk::Overlay,
    pub filmstrip_revealer: gtk::Revealer,
    pub filmstrip_collapsed_strip: gtk::Box,
    pub filmstrip_toggle_tab: gtk::Button,
    filmstrip_toggle_icon: gtk::Image,
    pub filmstrip_handle: gtk::Box,
    filmstrip_size_pill: gtk::Label,
    pub filmstrip: gtk::ScrolledWindow,
    pub filmstrip_height: Cell<i32>,
    pub filmstrip_resizing: Cell<bool>,
    filmstrip_pending_height: Cell<Option<i32>>,
    filmstrip_resize_tick: Cell<bool>,
    film_wheel_target: Rc<Cell<Option<f64>>>,
    film_wheel_tick: Rc<Cell<bool>>,
    film_items: gtk::MultiSelection,
    film_syncing: Cell<bool>,
    film_list: RefCell<Option<gtk::ListView>>,
    preview_pane: gtk::Paned,
    preview_allocation: Cell<(i32, i32, i32)>,
    preview_user_size: Cell<bool>,
    search_anchor: RefCell<Option<PathBuf>>,
    listing_hidden: Cell<bool>,
    previous_rows: RefCell<Option<PreviousRows>>,
    partial_rows: Cell<bool>,
    drawn_location: RefCell<Option<PathBuf>>,
    retired_directories: RefCell<VecDeque<glib::BoxedAnyObject>>,
    search: gtk::SearchEntry,
    search_focused: Cell<bool>,
    sorting: Cell<Sorting>,
    zoom: Cell<BrowserZoom>,
    smooth: Cell<SmoothZoom>,
    nav: gtk::Revealer,
    navigation_pane: gtk::Paned,
    navigation_default: Cell<i32>,
    preview_empty: gtk::Label,
    location_row: gtk::Box,
    metadata_preview: gtk::Picture,
    preview_decode: RefCell<PreviewDecode>,
    thumb_frame_pending: Cell<Option<u64>>,
    thumb_bind_pending: Cell<bool>,
    selection_count: gtk::Label,
    pub selection_revealer: gtk::Revealer,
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
    reselect: RefCell<Vec<PathBuf>>,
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
const SCROLL_SCHEDULE_MIN_MS: u64 = 12;

#[derive(Default)]
struct ScrollState {
    active_until: Cell<Option<Instant>>,
    last_value: Cell<f64>,
    last_schedule: Cell<Option<Instant>>,
    tooltips_dirty: Cell<bool>,
    tiles_dirty: Cell<bool>,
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

    fn should_schedule_now(&self, now: Instant) -> bool {
        if self.last_schedule.get().is_some_and(|last| {
            now.saturating_duration_since(last) < Duration::from_millis(SCROLL_SCHEDULE_MIN_MS)
        }) {
            return false;
        }
        self.last_schedule.set(Some(now));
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

fn sidebar_section_header(title: &str, name: &str) -> (gtk::ToggleButton, gtk::Image) {
    let button = gtk::ToggleButton::new();
    button.set_widget_name(name);
    button.set_active(true);
    button.add_css_class("flat");
    button.add_css_class("sidebar-section-header");
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let label = gtk::Label::new(Some(title));
    label.set_xalign(0.);
    label.set_hexpand(true);
    let attrs = gtk::pango::AttrList::new();
    attrs.insert(gtk::pango::AttrInt::new_letter_spacing(850));
    label.set_attributes(Some(&attrs));
    label.add_css_class("sidebar-section-title");
    let chevron = gtk::Image::from_icon_name("pan-down-symbolic");
    chevron.set_pixel_size(12);
    chevron.add_css_class("sidebar-section-chevron");
    row.append(&label);
    row.append(&chevron);
    button.set_child(Some(&row));
    (button, chevron)
}

fn view_sort_radio_row(label: &str) -> gtk::ToggleButton {
    let button = gtk::ToggleButton::new();
    button.add_css_class("flat");
    button.add_css_class("view-sort-row");
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let check = gtk::Image::from_icon_name("object-select-symbolic");
    check.set_pixel_size(16);
    check.add_css_class("view-sort-check");
    let text = gtk::Label::new(Some(label));
    text.set_xalign(0.);
    text.set_hexpand(true);
    row.append(&check);
    row.append(&text);
    button.set_child(Some(&row));
    button
}

fn view_switch_destination(current: u32, last_non_grid: u32) -> (u32, &'static str, &'static str) {
    if current == 0 {
        if last_non_grid == 2 {
            (2, "view-list-details-symbolic", "Switch to Details")
        } else {
            (1, "view-list-symbolic", "Switch to List")
        }
    } else {
        (0, "view-grid-symbolic", "Switch to Grid")
    }
}

fn sync_view_switch_button(
    button: &gtk::Button,
    icon: &gtk::Image,
    current: u32,
    last_non_grid: u32,
) {
    let (_, icon_name, label) = view_switch_destination(current, last_non_grid);
    if let Some(display) = gdk::Display::default() {
        let theme = gtk::IconTheme::for_display(&display);
        if theme.has_icon(icon_name) {
            icon.set_icon_name(Some(icon_name));
        } else {
            icon.set_icon_name(Some("view-list-symbolic"));
        }
    } else {
        icon.set_icon_name(Some(icon_name));
    }
    set_tooltip_if_changed(button, Some(label));
    button.update_property(&[gtk::accessible::Property::Label(label)]);
}

fn folder_menu_row(label: &str, action: Option<&str>) -> gtk::Button {
    let button = gtk::Button::with_label(label);
    button.add_css_class("flat");
    button.add_css_class("folder-menu-row");
    if let Some(child) = button.child().and_downcast::<gtk::Label>() {
        child.set_xalign(0.);
    }
    if let Some(action) = action {
        button.set_action_name(Some(action));
    }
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
        // Single 38px native-explorer Browse bar:
        // [Sidebar] [‹][›][↑] [Recessed Path Pill + ⋮] [▦│▾] [⌕ Search]
        let location_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        location_row.add_css_class("browser-location");
        let nav_toggle = gtk::Button::from_icon_name("sidebar-show-symbolic");
        nav_toggle.set_action_name(Some("win.browser-nav"));
        set_deferred_tooltip(&nav_toggle, "Show / hide sidebar");
        nav_toggle.update_property(&[gtk::accessible::Property::Label("Show or hide sidebar")]);
        nav_toggle.add_css_class("flat");
        nav_toggle.add_css_class("browser-bar-icon");
        location_row.append(&nav_toggle);

        let nav_commands = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        nav_commands.add_css_class("browser-nav-commands");
        for (id, icon, tip) in [
            ("folder-back", "go-previous-symbolic", "Back (Alt+Left)"),
            ("folder-forward", "go-next-symbolic", "Forward (Alt+Right)"),
            ("folder-up", "go-up-symbolic", "Parent folder (Alt+Up)"),
        ] {
            let b = gtk::Button::from_icon_name(icon);
            b.set_action_name(Some(&format!("win.{id}")));
            set_deferred_tooltip(&b, tip);
            b.update_property(&[gtk::accessible::Property::Label(tip)]);
            b.add_css_class("flat");
            b.add_css_class("browser-bar-icon");
            nav_commands.append(&b);
        }
        location_row.append(&nav_commands);

        let location = gtk::Entry::new();
        location.set_hexpand(true);
        location.set_has_frame(false);
        location.set_width_chars(0);
        location.set_placeholder_text(Some("Enter a local folder path…"));
        location.update_property(&[gtk::accessible::Property::Label("Folder location")]);
        location.set_widget_name("browser-location");
        let breadcrumbs = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        breadcrumbs.set_widget_name("browser-breadcrumbs");
        breadcrumbs.set_hexpand(true);
        let crumb_segments = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        crumb_segments.set_valign(gtk::Align::Center);
        let crumb_viewport = gtk::ScrolledWindow::builder()
            .hexpand(true)
            .hscrollbar_policy(gtk::PolicyType::External)
            .vscrollbar_policy(gtk::PolicyType::Never)
            .kinetic_scrolling(false)
            .propagate_natural_width(false)
            .child(&crumb_segments)
            .build();
        breadcrumbs.append(&crumb_viewport);
        let path_control = gtk::Stack::new();
        path_control.set_hexpand(true);
        path_control.set_hhomogeneous(false);
        path_control.add_named(&breadcrumbs, Some("breadcrumbs"));
        path_control.add_named(&location, Some("entry"));

        let folder_menu_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
        folder_menu_box.add_css_class("folder-menu-popover");
        let refresh_row = folder_menu_row("Refresh", Some("win.folder-refresh"));
        let edit_loc_row = folder_menu_row("Edit Location (Ctrl+L)", Some("win.location"));
        let open_folder_row = folder_menu_row("Open Folder…", Some("win.open-folder"));
        let pin_favorite_btn = folder_menu_row("Pin to Favorites", None);
        pin_favorite_btn.set_widget_name("browser-pin-favorite");
        folder_menu_box.append(&refresh_row);
        folder_menu_box.append(&edit_loc_row);
        folder_menu_box.append(&open_folder_row);
        let menu_sep = gtk::Separator::new(gtk::Orientation::Horizontal);
        menu_sep.add_css_class("popover-divider");
        folder_menu_box.append(&menu_sep);
        folder_menu_box.append(&pin_favorite_btn);
        let folder_popover = gtk::Popover::new();
        folder_popover.set_autohide(true);
        folder_popover.set_halign(gtk::Align::End);
        folder_popover.set_child(Some(&folder_menu_box));
        for row in [
            &refresh_row,
            &edit_loc_row,
            &open_folder_row,
            &pin_favorite_btn,
        ] {
            let pop = folder_popover.downgrade();
            row.connect_clicked(move |_| {
                if let Some(pop) = pop.upgrade() {
                    pop.popdown();
                }
            });
        }
        let folder_menu = gtk::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .popover(&folder_popover)
            .build();
        folder_menu.set_widget_name("browser-folder-menu");
        folder_menu.add_css_class("flat");
        folder_menu.add_css_class("path-pill-menu");
        set_deferred_tooltip(&folder_menu, "Folder actions");
        folder_menu.update_property(&[gtk::accessible::Property::Label("Folder actions")]);

        let path_pill = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        path_pill.set_hexpand(true);
        path_pill.set_valign(gtk::Align::Center);
        path_pill.add_css_class("path-pill");
        path_pill.append(&path_control);
        path_pill.append(&folder_menu);
        location_row.append(&path_pill);

        // Linked split View / Sort control: [Destination Icon | ▾ View and sort]
        let show =
            gtk::SingleSelection::new(Some(gtk::StringList::new(&["Grid", "List", "Details"])));
        let sort_tools = gtk::Box::new(gtk::Orientation::Vertical, 2);
        sort_tools.add_css_class("view-sort-popover");
        let view_heading = gtk::Label::new(Some("VIEW"));
        view_heading.set_xalign(0.);
        view_heading.add_css_class("popover-group-heading");
        sort_tools.append(&view_heading);
        let view_buttons = ["Grid", "List", "Details"].map(|label| {
            let button = view_sort_radio_row(label);
            sort_tools.append(&button);
            button
        });
        view_buttons[0].set_active(true);
        let sep1 = gtk::Separator::new(gtk::Orientation::Horizontal);
        sep1.add_css_class("popover-divider");
        sort_tools.append(&sep1);
        let sort_heading = gtk::Label::new(Some("SORT BY"));
        sort_heading.set_xalign(0.);
        sort_heading.add_css_class("popover-group-heading");
        sort_tools.append(&sort_heading);
        let sort_buttons = [
            "Name",
            "Size",
            "Type",
            "Modified",
            "Ascending",
            "Descending",
        ]
        .map(view_sort_radio_row);
        for button in &sort_buttons[0..4] {
            sort_tools.append(button);
        }
        let sep2 = gtk::Separator::new(gtk::Orientation::Horizontal);
        sep2.add_css_class("popover-divider");
        sort_tools.append(&sep2);
        let order_heading = gtk::Label::new(Some("ORDER"));
        order_heading.set_xalign(0.);
        order_heading.add_css_class("popover-group-heading");
        sort_tools.append(&order_heading);
        for button in &sort_buttons[4..6] {
            sort_tools.append(button);
        }
        sort_buttons[0].set_active(true);
        sort_buttons[4].set_active(true);

        let sort_popover = gtk::Popover::new();
        sort_popover.set_autohide(true);
        sort_popover.set_halign(gtk::Align::End);
        sort_popover.set_child(Some(&sort_tools));
        let sort_menu = gtk::MenuButton::builder()
            .icon_name("pan-down-symbolic")
            .popover(&sort_popover)
            .build();
        sort_menu.set_widget_name("browser-sort-menu");
        sort_menu.add_css_class("view-sort-chevron");
        set_deferred_tooltip(&sort_menu, "View and sort");
        sort_menu.update_property(&[gtk::accessible::Property::Label("View and sort")]);

        let view_switch = gtk::Button::new();
        view_switch.set_widget_name("browser-view-switch");
        view_switch.add_css_class("view-sort-primary");
        let view_switch_icon = gtk::Image::from_icon_name("view-list-symbolic");
        view_switch_icon.set_pixel_size(16);
        view_switch.set_child(Some(&view_switch_icon));
        sync_view_switch_button(&view_switch, &view_switch_icon, 0, 1);

        let modes = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        modes.set_widget_name("browser-view-modes");
        modes.set_valign(gtk::Align::Center);
        modes.add_css_class("linked");
        modes.append(&view_switch);
        modes.append(&sort_menu);
        location_row.append(&modes);

        let search = gtk::SearchEntry::new();
        search.set_widget_name("browser-search");
        search.set_width_chars(0);
        search.set_max_width_chars(0);
        search.set_size_request(-1, 30);
        search.set_halign(gtk::Align::End);
        search.set_valign(gtk::Align::Center);
        search.set_placeholder_text(Some("Filter files"));
        search.set_tooltip_text(Some("Filter files · Ctrl+F"));
        search.update_property(&[gtk::accessible::Property::Label("Filter files")]);
        location_row.append(&search);
        let location_error = gtk::Label::new(None);
        location_error.add_css_class("error");
        location_error.set_wrap(true);
        location_error.set_visible(false);

        // Selection actions mounted cleanly inside bottom #status-bar (no second Browse bar)
        let selection_tools = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        selection_tools.add_css_class("selection-bar");
        selection_tools.set_widget_name("browser-selection-actions");
        selection_tools.set_halign(gtk::Align::End);
        selection_tools.set_valign(gtk::Align::Center);
        let selection_count = gtk::Label::new(None);
        selection_count.add_css_class("muted");
        selection_count.add_css_class("numeric");
        selection_tools.append(&selection_count);
        let open_selection = gtk::Button::with_label("Open");
        open_selection.set_action_name(Some("win.open-selected"));
        set_deferred_tooltip(&open_selection, "Open the primary selected photo");
        open_selection.update_property(&[gtk::accessible::Property::Label("Open selected")]);
        selection_tools.append(&open_selection);
        let compare = gtk::Button::with_label("Compare (P)");
        compare.set_action_name(Some("win.compare-selected"));
        set_deferred_tooltip(&compare, "Select 2–4 files to compare");
        selection_tools.append(&compare);
        let selection_revealer = gtk::Revealer::new();
        selection_revealer.set_transition_type(gtk::RevealerTransitionType::Crossfade);
        selection_revealer.set_transition_duration(120);
        selection_revealer.set_reveal_child(false);
        selection_revealer.set_visible(false);
        selection_revealer.set_child(Some(&selection_tools));

        // Full-height horizontal split directly beneath main 40px HeaderBar:
        // Left sidebar (independent FAVORITES + FOLDERS siblings above Preview) | Right main Browse stage
        let main = gtk::Paned::new(gtk::Orientation::Horizontal);
        main.set_resize_start_child(false);
        main.set_resize_end_child(true);
        main.set_shrink_start_child(true);
        main.set_shrink_end_child(true);
        main.set_position(236);
        main.set_vexpand(true);
        let nav = gtk::Revealer::new();
        nav.set_reveal_child(true);
        let nav_content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        nav_content.add_css_class("browser-navigation");
        nav_content.set_width_request(0);
        nav.set_hexpand(false);

        let (places_disclosure, places_chevron) =
            sidebar_section_header("FAVORITES", "browser-places-disclosure");
        let places = gtk::Box::new(gtk::Orientation::Vertical, 0);
        places.set_widget_name("browser-places");
        let places_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vscrollbar_policy(gtk::PolicyType::Automatic)
            .propagate_natural_height(true)
            .max_content_height(180)
            .child(&places)
            .build();
        places_scroll.add_css_class("browser-places-scroll");
        let favorites_revealer = gtk::Revealer::new();
        favorites_revealer.set_transition_type(gtk::RevealerTransitionType::SlideDown);
        favorites_revealer.set_transition_duration(140);
        favorites_revealer.set_reveal_child(true);
        favorites_revealer.set_child(Some(&places_scroll));

        let sidebar_divider = gtk::Separator::new(gtk::Orientation::Horizontal);
        sidebar_divider.add_css_class("sidebar-section-divider");

        let (folders_disclosure, folders_chevron) =
            sidebar_section_header("FOLDERS", "browser-folders-disclosure");
        let tree_scroll = gtk::ScrolledWindow::builder()
            .vexpand(true)
            .hscrollbar_policy(gtk::PolicyType::Automatic)
            .build();
        let folders_revealer = gtk::Revealer::new();
        folders_revealer.set_transition_type(gtk::RevealerTransitionType::SlideDown);
        folders_revealer.set_transition_duration(140);
        folders_revealer.set_reveal_child(true);
        folders_revealer.set_vexpand(true);
        folders_revealer.set_child(Some(&tree_scroll));

        let upper_sidebar = gtk::Box::new(gtk::Orientation::Vertical, 0);
        upper_sidebar.set_vexpand(true);
        upper_sidebar.add_css_class("browser-upper-sidebar");
        upper_sidebar.append(&places_disclosure);
        upper_sidebar.append(&favorites_revealer);
        upper_sidebar.append(&sidebar_divider);
        upper_sidebar.append(&folders_disclosure);
        upper_sidebar.append(&folders_revealer);

        let preview_pane = gtk::Paned::new(gtk::Orientation::Vertical);
        preview_pane.set_widget_name("browser-tree-preview");
        preview_pane.set_wide_handle(true);
        preview_pane.set_resize_start_child(true);
        preview_pane.set_resize_end_child(false);
        preview_pane.set_shrink_start_child(false);
        preview_pane.set_shrink_end_child(false);
        preview_pane.set_start_child(Some(&upper_sidebar));
        preview_pane.set_vexpand(true);
        nav_content.append(&preview_pane);
        nav.set_child(Some(&nav_content));
        main.set_start_child(Some(&nav));

        let rows_model = IndexListModel::empty();
        let selection = gtk::MultiSelection::new(Some(rows_model));
        let grid = gtk::GridView::new(Some(selection.clone()), None::<gtk::ListItemFactory>);
        grid.set_min_columns(1);
        grid.set_max_columns(8);
        grid.set_enable_rubberband(true);
        grid.set_single_click_activate(false);
        grid.set_widget_name("browser-grid");
        grid.update_property(&[gtk::accessible::Property::Label(
            "Folders and files · activate to open, select images to compare",
        )]);
        let rows = gtk::ListView::new(None::<gtk::SelectionModel>, None::<gtk::ListItemFactory>);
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
        center.add_css_class("browser-stage");
        center.append(&location_row);
        center.append(&location_error);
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

        let metadata_content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        metadata_content.add_css_class("browser-preview");
        let preview_stage = gtk::Overlay::new();
        preview_stage.add_css_class("browser-preview-stage");
        preview_stage.set_vexpand(true);
        preview_stage.set_hexpand(true);
        let metadata_preview = gtk::Picture::new();
        metadata_preview.set_content_fit(gtk::ContentFit::Contain);
        metadata_preview.set_can_shrink(true);
        metadata_preview.set_focusable(false);
        metadata_preview.set_vexpand(true);
        metadata_preview.set_hexpand(true);
        metadata_preview.set_widget_name("browser-selected-preview");
        preview_stage.set_child(Some(&metadata_preview));
        let preview_empty = gtk::Label::new(Some("Select an image to preview"));
        preview_empty.add_css_class("browser-preview-empty");
        preview_empty.set_halign(gtk::Align::Center);
        preview_empty.set_valign(gtk::Align::Center);
        preview_empty.set_justify(gtk::Justification::Center);
        preview_empty.set_wrap(true);
        preview_empty.set_can_target(false);
        preview_empty.set_widget_name("browser-preview-empty");
        preview_stage.add_overlay(&preview_empty);
        metadata_content.append(&preview_stage);
        let metadata_scroll = gtk::ScrolledWindow::builder()
            .child(&metadata_content)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .build();
        metadata_scroll.set_widget_name("browser-preview-panel");
        let preview = gtk::Box::new(gtk::Orientation::Vertical, 0);
        preview.set_widget_name("browser-preview-disclosure");
        preview.add_css_class("browser-preview-section");
        let preview_header = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        preview_header.set_widget_name("browser-preview-header");
        preview_header.add_css_class("browser-preview-header");
        let preview_title = gtk::Label::new(Some("PREVIEW"));
        preview_title.set_xalign(0.);
        preview_title.set_hexpand(true);
        preview_title.add_css_class("browser-preview-title");
        let preview_toggle = gtk::ToggleButton::new();
        preview_toggle.set_widget_name("browser-preview-toggle");
        preview_toggle.add_css_class("flat");
        preview_toggle.add_css_class("browser-preview-toggle");
        preview_toggle.set_valign(gtk::Align::Center);
        preview_toggle.set_active(true);
        preview_toggle.set_icon_name("pan-down-symbolic");
        set_deferred_tooltip(&preview_toggle, "Hide preview");
        preview_toggle.update_property(&[gtk::accessible::Property::Label("Hide preview")]);
        preview_header.append(&preview_title);
        preview_header.append(&preview_toggle);
        preview.append(&preview_header);
        preview.append(&metadata_scroll);
        preview_pane.set_end_child(Some(&preview));
        let saved_split = Rc::new(Cell::new(None));
        let sync_split: Rc<dyn Fn()> = Rc::new({
            let pane = preview_pane.downgrade();
            let places_toggle = places_disclosure.downgrade();
            let places_rev = favorites_revealer.downgrade();
            let places_chev = places_chevron.downgrade();
            let places_scr = places_scroll.downgrade();
            let folders_toggle = folders_disclosure.downgrade();
            let folders_rev = folders_revealer.downgrade();
            let folders_chev = folders_chevron.downgrade();
            let toggle = preview_toggle.downgrade();
            let body = metadata_scroll.downgrade();
            let saved_split = saved_split.clone();
            move || {
                let (
                    Some(pane),
                    Some(places_toggle),
                    Some(places_rev),
                    Some(places_chev),
                    Some(places_scr),
                    Some(folders_toggle),
                    Some(folders_rev),
                    Some(folders_chev),
                    Some(toggle),
                    Some(body),
                ) = (
                    pane.upgrade(),
                    places_toggle.upgrade(),
                    places_rev.upgrade(),
                    places_chev.upgrade(),
                    places_scr.upgrade(),
                    folders_toggle.upgrade(),
                    folders_rev.upgrade(),
                    folders_chev.upgrade(),
                    toggle.upgrade(),
                    body.upgrade(),
                )
                else {
                    return;
                };
                let places_open = places_toggle.is_active();
                let folders_open = folders_toggle.is_active();
                let upper_open = places_open || folders_open;
                let preview_open = toggle.is_active();
                places_rev.set_reveal_child(places_open);
                places_chev.set_icon_name(Some(if places_open {
                    "pan-down-symbolic"
                } else {
                    "pan-end-symbolic"
                }));
                folders_rev.set_reveal_child(folders_open);
                folders_rev.set_vexpand(folders_open);
                folders_chev.set_icon_name(Some(if folders_open {
                    "pan-down-symbolic"
                } else {
                    "pan-end-symbolic"
                }));
                if !places_open
                    && places_rev
                        .root()
                        .and_downcast::<gtk::Window>()
                        .and_then(|w| gtk::prelude::GtkWindowExt::focus(&w))
                        .is_some_and(|f| f.is_ancestor(&places_rev))
                {
                    places_toggle.grab_focus();
                }
                if !folders_open
                    && folders_rev
                        .root()
                        .and_downcast::<gtk::Window>()
                        .and_then(|w| gtk::prelude::GtkWindowExt::focus(&w))
                        .is_some_and(|f| f.is_ancestor(&folders_rev))
                {
                    folders_toggle.grab_focus();
                }
                let upper_h = pane.position().max(240);
                let fav_cap = if folders_open {
                    ((upper_h - 64) * 40 / 100).clamp(60, 180)
                } else {
                    600
                };
                places_scr.set_max_content_height(fav_cap);
                body.set_visible(preview_open);
                toggle.set_icon_name(if preview_open {
                    "pan-down-symbolic"
                } else {
                    "pan-up-symbolic"
                });
                let label = if preview_open {
                    "Hide preview"
                } else {
                    "Show preview"
                };
                set_tooltip_if_changed(&toggle, Some(label));
                toggle.update_property(&[gtk::accessible::Property::Label(label)]);
                let both = upper_open && preview_open;
                let mut child = pane.first_child();
                while let Some(widget) = child {
                    if widget.css_name() == "separator" {
                        widget.set_can_target(both);
                        widget.set_focusable(both);
                        break;
                    }
                    child = widget.next_sibling();
                }
                pane.set_wide_handle(both);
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
                    pane.set_position(if upper_open { pane.height() } else { 0 });
                }
                pane.set_resize_start_child(upper_open && !preview_open);
                pane.set_resize_end_child(preview_open);
            }
        });
        {
            let sync = sync_split.clone();
            places_disclosure.connect_toggled(move |_| sync());
        }
        {
            let sync = sync_split.clone();
            folders_disclosure.connect_toggled(move |_| sync());
        }
        {
            let sync = sync_split.clone();
            preview_toggle.connect_toggled(move |_| sync());
        }
        main.set_end_child(Some(&center));
        root.append(&main);

        // Compact inline bottom-right thumbnail-size slider for #status-bar (Browse Grid mode)
        let thumb_zoom_box = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        thumb_zoom_box.set_widget_name("browser-thumb-zoom");
        thumb_zoom_box.add_css_class("browser-thumb-zoom");
        thumb_zoom_box.set_valign(gtk::Align::Center);
        thumb_zoom_box.set_visible(false);
        let thumb_zoom_dec = gtk::Button::from_icon_name("list-remove-symbolic");
        thumb_zoom_dec.add_css_class("flat");
        thumb_zoom_dec.add_css_class("thumb-zoom-btn");
        set_deferred_tooltip(&thumb_zoom_dec, "Smaller thumbnails");
        thumb_zoom_dec.update_property(&[gtk::accessible::Property::Label("Smaller thumbnails")]);
        let thumb_zoom = gtk::Scale::with_range(
            gtk::Orientation::Horizontal,
            0.,
            (GRID_WIDTHS.len() - 1) as f64,
            1.,
        );
        thumb_zoom.set_draw_value(false);
        thumb_zoom.set_width_request(86);
        thumb_zoom.set_valign(gtk::Align::Center);
        thumb_zoom.set_value((GRID_WIDTHS.len() - 1 - BrowserZoom::default().last_grid) as f64);
        thumb_zoom.add_css_class("thumb-zoom-scale");
        set_deferred_tooltip(&thumb_zoom, "Thumbnail size");
        thumb_zoom.update_property(&[gtk::accessible::Property::Label("Thumbnail size")]);
        let thumb_zoom_inc = gtk::Button::from_icon_name("list-add-symbolic");
        thumb_zoom_inc.add_css_class("flat");
        thumb_zoom_inc.add_css_class("thumb-zoom-btn");
        set_deferred_tooltip(&thumb_zoom_inc, "Larger thumbnails");
        thumb_zoom_inc.update_property(&[gtk::accessible::Property::Label("Larger thumbnails")]);
        thumb_zoom_box.append(&thumb_zoom_dec);
        thumb_zoom_box.append(&thumb_zoom);
        thumb_zoom_box.append(&thumb_zoom_inc);

        let filmstrip = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Automatic)
            .vscrollbar_policy(gtk::PolicyType::Never)
            .height_request(FILMSTRIP_DEFAULT_HEIGHT)
            .halign(gtk::Align::Fill)
            .build();
        let filmstrip_handle = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        filmstrip_handle.set_widget_name("filmstrip-resize-handle");
        filmstrip_handle.add_css_class("filmstrip-resize-handle");
        filmstrip_handle.set_size_request(112, 7);
        filmstrip_handle.set_halign(gtk::Align::Center);
        filmstrip_handle.set_cursor_from_name(Some("ns-resize"));
        set_deferred_tooltip(
            &filmstrip_handle,
            "Drag up or down to resize filmstrip · double-click to reset",
        );
        let grip = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        grip.add_css_class("filmstrip-resize-grip");
        grip.set_halign(gtk::Align::Center);
        grip.set_valign(gtk::Align::Center);
        grip.set_hexpand(true);
        filmstrip_handle.append(&grip);
        let filmstrip_size_pill = gtk::Label::new(None);
        filmstrip_size_pill.set_widget_name("filmstrip-size-pill");
        filmstrip_size_pill.add_css_class("osd");
        filmstrip_size_pill.add_css_class("filmstrip-size-pill");
        filmstrip_size_pill.set_halign(gtk::Align::Center);
        filmstrip_size_pill.set_valign(gtk::Align::Start);
        filmstrip_size_pill.set_margin_top(10);
        filmstrip_size_pill.set_visible(false);
        filmstrip_size_pill.set_can_target(false);
        let filmstrip_tray = gtk::Box::new(gtk::Orientation::Vertical, 0);
        filmstrip_tray.add_css_class("filmstrip-tray");
        filmstrip_tray.append(&filmstrip_handle);
        filmstrip_tray.append(&filmstrip);
        let filmstrip_revealer = gtk::Revealer::builder()
            .transition_type(gtk::RevealerTransitionType::SlideUp)
            .transition_duration(180)
            .reveal_child(true)
            .child(&filmstrip_tray)
            .build();
        let filmstrip_collapsed_strip = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        filmstrip_collapsed_strip.set_widget_name("filmstrip-collapsed-strip");
        filmstrip_collapsed_strip.add_css_class("filmstrip-collapsed-strip");
        filmstrip_collapsed_strip.set_height_request(34);
        filmstrip_collapsed_strip.set_visible(false);
        let filmstrip_body = gtk::Box::new(gtk::Orientation::Vertical, 0);
        filmstrip_body.append(&filmstrip_revealer);
        filmstrip_body.append(&filmstrip_collapsed_strip);
        let filmstrip_toggle_icon = gtk::Image::from_icon_name("pan-down-symbolic");
        filmstrip_toggle_icon.set_pixel_size(14);
        let filmstrip_toggle_tab = gtk::Button::builder()
            .name("filmstrip-toggle-tab")
            .action_name("win.filmstrip")
            .child(&filmstrip_toggle_icon)
            .halign(gtk::Align::End)
            .valign(gtk::Align::Start)
            .margin_end(12)
            .width_request(36)
            .height_request(24)
            .build();
        filmstrip_toggle_tab.add_css_class("filmstrip-toggle-tab");
        filmstrip_toggle_tab.add_css_class("expanded");
        filmstrip_toggle_tab.update_property(&[gtk::accessible::Property::Label("Hide filmstrip")]);
        let filmstrip_dock = gtk::Overlay::new();
        filmstrip_dock.set_widget_name("filmstrip-dock");
        filmstrip_dock.add_css_class("filmstrip-dock");
        filmstrip_dock.set_child(Some(&filmstrip_body));
        filmstrip_dock.add_overlay(&filmstrip_size_pill);
        filmstrip_dock.add_overlay(&filmstrip_toggle_tab);
        filmstrip_dock.set_visible(false);
        Self {
            root,
            location,
            breadcrumbs,
            crumb_viewport,
            crumb_segments,
            edit_location: edit_loc_row,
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
            custom_favorites: RefCell::default(),
            favorites: RefCell::default(),
            favorites_busy: Cell::new(true),
            nav_toggle,
            folder_menu,
            pin_favorite_btn,
            view_switch,
            view_switch_icon,
            view_buttons,
            last_non_grid: Cell::new(1),

            thumb_zoom_box,
            thumb_zoom,
            thumb_zoom_dec,
            thumb_zoom_inc,
            thumb_zoom_sync: Cell::new(false),
            arrow_pace: Cell::default(),
            browse_cursor: Cell::new(None),
            page_anchor: Cell::new(None),
            page_stepping: Cell::new(false),
            last_page_step: Cell::new((0, 1)),
            film_cursor: Cell::new(None),
            film_page_anchor: Cell::new(None),
            film_page_stepping: Cell::new(false),
            last_film_page_step: Cell::new(1),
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
            filmstrip_dock,
            filmstrip_revealer,
            filmstrip_collapsed_strip,
            filmstrip_toggle_tab,
            filmstrip_toggle_icon,
            filmstrip_handle,
            filmstrip_size_pill,
            filmstrip,
            filmstrip_height: Cell::new(FILMSTRIP_DEFAULT_HEIGHT),
            filmstrip_resizing: Cell::new(false),
            filmstrip_pending_height: Cell::new(None),
            filmstrip_resize_tick: Cell::new(false),
            film_wheel_target: Rc::new(Cell::new(None)),
            film_wheel_tick: Rc::new(Cell::new(false)),
            search_anchor: RefCell::default(),
            listing_hidden: Cell::default(),
            previous_rows: RefCell::default(),
            partial_rows: Cell::default(),
            drawn_location: RefCell::default(),
            retired_directories: RefCell::new(VecDeque::new()),
            search,
            search_focused: Cell::new(false),
            sorting: Cell::default(),
            zoom: Cell::default(),
            smooth: Cell::default(),
            nav,
            navigation_pane: main,
            navigation_default: Cell::new(236),
            preview_pane,
            preview_allocation: Cell::new((0, 0, 0)),
            preview_user_size: Cell::new(false),
            film_items: gtk::MultiSelection::new(None::<IndexListModel>),
            film_syncing: Cell::new(false),
            film_list: RefCell::new(None),
            preview_empty,
            metadata_preview,
            preview_decode: RefCell::default(),
            thumb_frame_pending: Cell::default(),
            thumb_bind_pending: Cell::new(false),
            location_row,
            selection_count,
            selection_revealer,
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
            reselect: RefCell::default(),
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
    pub(super) fn listing_identity(
        &self,
        paths: &[PathBuf],
    ) -> (u64, Vec<Option<crate::worker::viewing::FileStamp>>) {
        let state = self.state.borrow();
        (
            state.published_generation,
            paths
                .iter()
                .map(|path| lookup_entry(&state.entries, path).and_then(|e| e.stamp))
                .collect(),
        )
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
    pub(super) fn preview_entry(&self) -> Option<std::sync::Arc<Entry>> {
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
        let at = item_index(item.item())?;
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
        let count = state.visible.len();
        let total_bytes = state
            .snapshot
            .as_ref()
            .filter(|snapshot| std::sync::Arc::ptr_eq(&snapshot.visible, &state.visible))
            .map_or(0, |snapshot| snapshot.total_bytes);
        let mut parts: Vec<String> = Vec::with_capacity(6);
        if total_bytes > 0 {
            parts.push(format!(
                "Total {count} {} ({})",
                if count == 1 { "item" } else { "items" },
                info_overlay::format_size_compact(total_bytes)
            ));
        } else {
            parts.push(format!(
                "Total {count} {}",
                if count == 1 { "item" } else { "items" }
            ));
        }
        let bits = self.selection.selection();
        let sel_count = bits.size() as usize;
        if sel_count == 1 {
            let entry = self
                .preview_entry()
                .or_else(|| state.visible.get(bits.nth(0) as usize).cloned());
            if let Some(entry) = entry {
                parts.push(entry.name.clone());
                if entry.directory {
                    parts.push("Folder".into());
                } else {
                    if !entry.kind.is_empty() {
                        parts.push(entry.kind.clone());
                    }
                    if entry.size != browser::UNKNOWN_SIZE {
                        parts.push(info_overlay::format_size_compact(entry.size));
                    }
                    let decode = self.preview_decode.borrow();
                    let dims = decode
                        .pixels
                        .as_ref()
                        .filter(|(cached, _)| *cached == signature(&entry))
                        .map(|(_, (_, d, _))| *d)
                        .or_else(|| {
                            state
                                .cache
                                .variants(&entry)
                                .filter_map(|node| node.thumbnail.pixels.as_ref().ok())
                                .map(|(_, d, _)| *d)
                                .next()
                        });
                    if let Some([w, h]) = dims {
                        parts.push(format!("{w} × {h}"));
                    }
                }
            }
        } else if sel_count > 1 {
            let mut sel_bytes = 0u64;
            if let Some((mut iter, first)) = gtk::BitsetIter::init_first(&bits) {
                let mut current = Some(first);
                while let Some(i) = current {
                    if let Some(e) = state.visible.get(i as usize) {
                        if !e.directory && e.size != browser::UNKNOWN_SIZE {
                            sel_bytes = sel_bytes.saturating_add(e.size);
                        }
                    }
                    current = iter.next();
                }
            }
            if sel_bytes > 0 {
                parts.push(info_overlay::format_size_compact(sel_bytes));
            }
        } else if let Some(path) = state.path.as_ref() {
            parts.push(path.display().to_string());
        }
        if state.requested.is_some() {
            parts.push("Loading folder…".into());
        }
        parts.join(" · ")
    }

    pub(super) fn folder_title(&self) -> String {
        self.state
            .borrow()
            .path
            .as_deref()
            .map_or_else(|| "Browse".into(), path_leaf_name)
    }

    pub(super) fn viewer_position(&self, path: &std::path::Path) -> Option<(usize, usize)> {
        let state = self.state.borrow();
        let snapshot = state.snapshot.as_ref()?;
        let pos = snapshot.image_position(path)? as usize;
        Some((pos + 1, snapshot.image_indices.len()))
    }

    pub(super) fn entry_size(&self, path: &std::path::Path) -> Option<u64> {
        let state = self.state.borrow();
        lookup_entry(&state.entries, path)
            .filter(|e| !e.directory && e.size != browser::UNKNOWN_SIZE)
            .map(|e| e.size)
    }

    pub(super) fn sync_thumb_zoom(&self, on_browser: bool) {
        let zoom = self.zoom.get();
        let grid_mode = on_browser && self.show.selected() == 0;
        set_visible(&self.thumb_zoom_box, grid_mode);
        let show_sel = on_browser && self.selection.selection().size() > 0;
        set_visible(&self.selection_revealer, show_sel);
        if self.selection_revealer.reveals_child() != show_sel {
            self.selection_revealer.set_reveal_child(show_sel);
        }
        let slider_val = (GRID_WIDTHS.len() - 1 - zoom.last_grid) as f64;
        if self.thumb_zoom.value() != slider_val {
            self.thumb_zoom_sync.set(true);
            self.thumb_zoom.set_value(slider_val);
            self.thumb_zoom_sync.set(false);
        }
        for (button, enabled) in [
            (&self.thumb_zoom_dec, zoom.last_grid + 1 < GRID_WIDTHS.len()),
            (&self.thumb_zoom_inc, zoom.last_grid > 0),
        ] {
            if button.get_sensitive() != enabled {
                button.set_sensitive(enabled);
            }
        }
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
    pub(super) fn current_folder(&self) -> Option<PathBuf> {
        self.state.borrow().path.clone()
    }

    pub(super) fn has_open_menu(&self) -> bool {
        [&self.sort_menu, &self.folder_menu]
            .into_iter()
            .any(|menu| menu.popover().is_some_and(|popover| popover.is_mapped()))
    }
    pub(super) fn close_menus(&self) -> bool {
        let mut dismissed = false;
        for menu in [&self.sort_menu, &self.folder_menu] {
            if menu.popover().is_some_and(|popover| popover.is_mapped()) {
                menu.popdown();
                menu.grab_focus();
                dismissed = true;
            }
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
                .map_or_else(String::new, |p| display_path(p)),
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
        let ready = state.generation == state.published_generation
            && (state.requested.is_none()
                || state.snapshot.as_ref().is_some_and(|s| s.full_listing));
        if !ready {
            return None;
        }
        let index = *state.snapshot.as_ref()?.positions.get(path)?;
        let entry = state.visible.get(index as usize)?;
        let stamp = FileStamp::read(path)?;
        if entry.stamp.is_some_and(|listed| listed != stamp) {
            return None;
        }
        let key = (entry.path.clone(), Some(stamp));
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
                    .filter(|node| node.thumbnail.stamp == Some(stamp))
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
    fn builtin_favorite_entries() -> Vec<(&'static str, PathBuf, &'static [&'static str])> {
        let home = glib::home_dir();
        let pictures = browse_default().filter(|path| path != &home);
        let mut entries = Vec::new();
        let mut seen: Vec<PathBuf> = Vec::new();
        for (label, path, icons) in [
            (
                "Pictures",
                pictures,
                &["folder-pictures-symbolic", "folder-symbolic"][..],
            ),
            (
                "Home",
                Some(home),
                &["user-home-symbolic", "folder-symbolic"][..],
            ),
            (
                "Desktop",
                glib::user_special_dir(glib::UserDirectory::Desktop),
                &["user-desktop-symbolic", "folder-symbolic"][..],
            ),
            (
                "Downloads",
                glib::user_special_dir(glib::UserDirectory::Downloads),
                &["folder-download-symbolic", "folder-symbolic"][..],
            ),
        ] {
            let Some(path) = path.filter(|p| p.is_dir()) else {
                continue;
            };
            let norm = path.canonicalize().unwrap_or_else(|_| path.clone());
            if seen.iter().any(|existing| existing == &norm) {
                continue;
            }
            seen.push(norm);
            entries.push((label, path, icons));
        }
        entries
    }

    fn populate_places(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = gio::spawn_blocking(|| {
                let builtins = Self::builtin_favorite_entries();
                let mut favorites = HashMap::new();
                for (_, path, _) in &builtins {
                    favorites.insert(path.clone(), false);
                    if let Ok(normalized) = path.canonicalize() {
                        favorites.insert(normalized, false);
                    }
                }
                let mut custom = Vec::new();
                let mut missing = HashSet::new();
                for path in load_locations(&pinned_favorites_file(), true) {
                    let normalized = path.canonicalize().unwrap_or_else(|_| path.clone());
                    if favorites.contains_key(&normalized) {
                        continue;
                    }
                    if !path.is_dir() {
                        missing.insert(normalized.clone());
                    }
                    favorites.insert(path, true);
                    favorites.insert(normalized.clone(), true);
                    custom.push(normalized);
                }
                (builtins, favorites, custom, missing)
            })
            .await;
            let Some(ui) = weak.upgrade().filter(|ui| !ui.closed.get()) else {
                return;
            };
            ui.browser.favorites_busy.set(false);
            let Ok((builtins, favorites, custom, missing)) = result else {
                ui.message("Favorites couldn’t be loaded.");
                return;
            };
            ui.browser.favorites.replace(favorites);
            clear_box(&ui.browser.places);
            ui.browser.place_buttons.borrow_mut().clear();
            for (label, path, icons) in builtins {
                ui.append_favorite_button(label, &path, icons, false);
            }
            ui.append_custom_places(&custom, &missing);
            ui.browser.custom_favorites.replace(custom);
            ui.refresh_folder_menu();
        });
    }

    fn append_custom_places(self: &Rc<Self>, custom: &[PathBuf], missing: &HashSet<PathBuf>) {
        let custom_names: Vec<String> = custom
            .iter()
            .map(|p| {
                p.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| p.display().to_string())
            })
            .collect();
        for (index, path) in custom.iter().enumerate() {
            let base = &custom_names[index];
            let dup = custom_names
                .iter()
                .enumerate()
                .any(|(i, other)| i != index && other == base);
            let label = if dup {
                if let Some(parent) = path
                    .parent()
                    .and_then(|p| p.file_name())
                    .map(|n| n.to_string_lossy())
                {
                    format!("{base} ({parent})")
                } else {
                    base.clone()
                }
            } else {
                base.clone()
            };
            let icons: &[&str] = if !missing.contains(path) {
                &["folder-symbolic"]
            } else {
                &["dialog-warning-symbolic", "folder-symbolic"]
            };
            self.append_favorite_button(&label, path, icons, missing.contains(path));
        }
        let current = {
            let state = self.browser.state.borrow();
            state.requested.clone().or_else(|| state.path.clone())
        };
        self.mark_folder_tree(current.as_deref());
    }

    fn append_favorite_button(
        self: &Rc<Self>,
        label: &str,
        path: &std::path::Path,
        icons: &'static [&'static str],
        missing: bool,
    ) {
        let button = gtk::Button::new();
        button.add_css_class("flat");
        button.add_css_class("favorite-row");
        if missing {
            button.add_css_class("favorite-missing");
        }
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let icon = gtk::Image::new();
        icon.set_pixel_size(16);
        icon.set_width_request(16);
        self.browser.icons.bind(&icon, icons);
        let text = gtk::Label::new(Some(label));
        text.set_xalign(0.);
        text.set_hexpand(true);
        text.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        content.append(&icon);
        content.append(&text);
        button.set_child(Some(&content));
        set_tooltip_if_changed(&button, Some(&path.display().to_string()));
        let weak = Rc::downgrade(self);
        let destination = path.to_path_buf();
        button.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.open_folder(destination.clone());
            }
        });
        self.browser.places.append(&button);
        self.browser
            .place_buttons
            .borrow_mut()
            .push((path.to_path_buf(), button));
    }

    fn refresh_folder_menu(&self) {
        let confirmed = self.browser.state.borrow().path.clone();
        let resolving = self.browser.state.borrow().requested.is_some();
        let btn = &self.browser.pin_favorite_btn;
        let Some(path) = confirmed.filter(|_| !resolving) else {
            btn.set_label("Pin to Favorites");
            btn.set_sensitive(false);
            return;
        };
        let Some(is_custom) = self.favorite_state(&path) else {
            btn.set_label("Already in Favorites");
            btn.set_sensitive(false);
            return;
        };
        btn.set_label(if is_custom {
            "Remove from Favorites"
        } else {
            "Pin to Favorites"
        });
        btn.set_sensitive(true);
    }

    fn toggle_pin_favorite(self: &Rc<Self>) {
        let Some(path) = self.browser.state.borrow().path.clone() else {
            return;
        };
        self.toggle_folder_favorite(path);
    }

    pub(super) fn favorite_state(&self, path: &std::path::Path) -> Option<bool> {
        if self.browser.favorites_busy.get() {
            return None;
        }
        match self.browser.favorites.borrow().get(path) {
            Some(false) => None, // Built-in location
            Some(true) => Some(true),
            None => Some(false),
        }
    }

    pub(super) fn toggle_folder_favorite(self: &Rc<Self>, path: PathBuf) {
        let Some(removed) = self.favorite_state(&path) else {
            return;
        };
        self.browser.favorites_busy.set(true);
        let mut updated = self.browser.custom_favorites.borrow().clone();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let saved = gio::spawn_blocking(move || {
                let normalized = path.canonicalize().unwrap_or(path);
                if removed {
                    updated.retain(|p| p != &normalized);
                } else if !updated.contains(&normalized) {
                    updated.push(normalized);
                }
                save_recent_locations(&pinned_favorites_file(), &updated)
            })
            .await;
            let Some(ui) = weak.upgrade().filter(|ui| !ui.closed.get()) else {
                return;
            };
            if !matches!(saved, Ok(true)) {
                ui.browser.favorites_busy.set(false);
                ui.message("Favorites couldn’t be saved.");
                return;
            }
            ui.populate_places();
            ui.message(if removed {
                "Removed folder from Favorites."
            } else {
                "Pinned folder to Favorites."
            });
        });
    }

    fn sync_folder_tree(&self) {
        let path = {
            let state = self.browser.state.borrow();
            state.requested.clone().or_else(|| state.path.clone())
        };
        self.mark_folder_tree(path.as_deref());
        let Some(path) = path else { return };
        if !self.is_browser() {
            return;
        }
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
        self.window.queue_draw();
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

    pub(super) fn folder_back_or_up(self: &Rc<Self>) {
        if self.browser.history.borrow().target(-1).is_some() {
            self.folder_history(-1);
        } else {
            self.folder_up();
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
        let home = glib::home_dir();
        let (parts, names, home_root) = if let Ok(rel) = path.strip_prefix(&home) {
            let mut parts = vec![home.clone()];
            let mut names = vec!["Home".to_string()];
            let mut cur = home.clone();
            for comp in rel.components() {
                cur.push(comp);
                parts.push(cur.clone());
                names.push(comp.as_os_str().to_string_lossy().into_owned());
            }
            (parts, names, true)
        } else {
            let parts = breadcrumb_parts(&path);
            let names: Vec<_> = parts.iter().map(|part| path_leaf_name(part)).collect();
            (parts, names, false)
        };
        let widths: Vec<_> = names
            .iter()
            .enumerate()
            .map(|(idx, name)| {
                let text_w = row.create_pango_layout(Some(name)).pixel_size().0;
                let capped = if idx > 0 && idx + 1 < names.len() {
                    text_w.min(132)
                } else {
                    text_w
                };
                let extra = if idx == 0 && home_root { 30 } else { 14 };
                (capped + extra).max(32) + 12
            })
            .collect();
        let (hidden_start, hidden_end) = crumb_visibility(&widths, width);
        for (index, (part, name)) in parts.iter().zip(&names).enumerate() {
            if index == hidden_start && hidden_start < hidden_end {
                if index > 0 {
                    let sep = gtk::Label::new(Some("/"));
                    sep.add_css_class("crumb-sep");
                    sep.set_accessible_role(gtk::AccessibleRole::Presentation);
                    row.append(&sep);
                }
                let options = gtk::Box::new(gtk::Orientation::Vertical, 2);
                options.add_css_class("folder-menu-popover");
                let menu = browser_menu("…", &options);
                menu.add_css_class("flat");
                menu.add_css_class("crumb-overflow");
                set_deferred_tooltip(&menu, "More parent folders");
                for hidden in &parts[hidden_start..hidden_end] {
                    let button = self.crumb_button(hidden, &display_path(hidden), false, false);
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
                let sep = gtk::Label::new(Some("/"));
                sep.add_css_class("crumb-sep");
                sep.set_accessible_role(gtk::AccessibleRole::Presentation);
                row.append(&sep);
            }
            row.append(&self.crumb_button(
                part,
                name,
                index + 1 == parts.len(),
                index == 0 && home_root,
            ));
        }
    }
    fn crumb_button(
        self: &Rc<Self>,
        path: &std::path::Path,
        name: &str,
        current: bool,
        home_icon: bool,
    ) -> gtk::Button {
        let button = gtk::Button::new();
        button.add_css_class("flat");
        button.add_css_class(if current {
            "crumb-leaf"
        } else {
            "crumb-ancestor"
        });
        let label = gtk::Label::new(Some(name));
        label.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        if !current {
            label.set_max_width_chars(20);
        }
        if home_icon {
            let box_row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
            let icon = gtk::Image::from_icon_name("user-home-symbolic");
            icon.set_pixel_size(16);
            box_row.append(&icon);
            box_row.append(&label);
            button.set_child(Some(&box_row));
        } else {
            button.set_child(Some(&label));
        }
        let full = display_path(path);
        set_tooltip_if_changed(&button, Some(&full));
        let accessible = if current {
            format!("Current folder: {full}")
        } else {
            full
        };
        button.update_property(&[gtk::accessible::Property::Label(&accessible)]);
        if !current {
            let weak = Rc::downgrade(self);
            let path = path.to_owned();
            button.connect_clicked(move |_| {
                if let Some(ui) = weak.upgrade() {
                    ui.request_folder(path.clone());
                }
            });
        }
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
                ui.schedule_pulse();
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
    fn set_grid_zoom_rung(&self, rung: usize) {
        let rung = rung.min(GRID_WIDTHS.len() - 1);
        let mut zoom = self.browser.zoom.get();
        if zoom.rung == rung && zoom.last_grid == rung {
            return;
        }
        let anchor = self.browser_scroll_anchor(false);
        zoom.rung = rung;
        zoom.last_grid = rung;
        self.browser.zoom.set(zoom);
        if self.browser.show.selected() != 0 {
            self.browser.show.set_selected(0);
        }
        self.sync_grid_max_columns();
        self.browser.sync_thumb_zoom(self.is_browser());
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
        self.sync_grid_max_columns();
        self.browser.sync_thumb_zoom(self.is_browser());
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

    fn enqueue_listing(&self, request: bw::Request) -> Vec<u64> {
        let mut slot = self.browser_worker.borrow_mut();
        slot.enqueue(
            || {
                let weak = self.weak_self.clone();
                self.browser.listing_listener.replace(Some(
                    glib::MainContext::default().spawn_local(async move {
                        while let Some(notification) = weak.upgrade().and_then(|ui| {
                            ui.browser_worker
                                .borrow()
                                .as_ref()
                                .map(bw::BrowserWorker::notification)
                        }) {
                            notification.await;
                            let Some(ui) = weak.upgrade().filter(|ui| !ui.closed.get()) else {
                                break;
                            };
                            ui.drain_browser_listing();
                        }
                    }),
                ));
                bw::BrowserWorker::new()
            },
            |worker| worker.enqueue(request),
        )
    }

    fn enqueue_thumbnail(&self, request: tw::Request) -> bool {
        let mut slot = self.thumbnail_worker.borrow_mut();
        slot.enqueue(
            || {
                let weak = self.weak_self.clone();
                self.thumbnail_listener.replace(Some(
                    glib::MainContext::default().spawn_local_with_priority(
                        glib::Priority::DEFAULT_IDLE,
                        async move {
                            while let Some(notification) = weak.upgrade().and_then(|ui| {
                                ui.thumbnail_worker
                                    .borrow()
                                    .as_ref()
                                    .map(tw::ThumbnailWorker::notification)
                            }) {
                                notification.await;
                                loop {
                                    let Some(ui) = weak.upgrade().filter(|ui| !ui.closed.get())
                                    else {
                                        return;
                                    };
                                    if !ui.drain_thumbnails() {
                                        ui.schedule_browser_thumbnails();
                                        break;
                                    }
                                    let delay = if ui.browser.is_scrolling() { 4 } else { 2 };
                                    drop(ui);
                                    glib::timeout_future_with_priority(
                                        glib::Priority::DEFAULT_IDLE,
                                        Duration::from_millis(delay),
                                    )
                                    .await;
                                }
                            }
                        },
                    ),
                ));
                tw::ThumbnailWorker::new()
            },
            |worker| worker.enqueue(request),
        )
    }

    fn cancel_thumbnails(&self) {
        if let Some(worker) = self.thumbnail_worker.borrow_mut().as_mut() {
            worker.cancel();
        }
    }

    fn browser_context_request(
        self: &Rc<Self>,
        root: &gtk::Widget,
        point: Option<(f64, f64)>,
    ) -> bool {
        use context_menu::TargetKind;
        if self.context_menu.is_open() || self.replacement_in_progress() {
            return false;
        }
        let picked = match point {
            Some((x, y)) => root.pick(x, y, gtk::PickFlags::DEFAULT),
            None => gtk::prelude::GtkWindowExt::focus(&self.window),
        };
        let hit = |w: &gtk::Widget| picked.as_ref().is_some_and(|p| p == w || p.is_ancestor(w));
        let show = |anchor: &gtk::Widget, kind, path| {
            let local = point.and_then(|(x, y)| {
                root.compute_point(anchor, &gtk::graphene::Point::new(x as f32, y as f32))
                    .map(|p| (f64::from(p.x()), f64::from(p.y())))
            });
            self.show_file_menu(anchor, local, kind, path)
        };
        if root == self.browser.places.upcast_ref::<gtk::Widget>() {
            let button = self
                .browser
                .place_buttons
                .borrow()
                .iter()
                .find(|(_, b)| hit(b.upcast_ref()))
                .cloned();
            return button.is_some_and(|(path, button)| {
                show(button.upcast_ref(), TargetKind::Folder, Some(path))
            });
        }
        let tree = root == self.browser.tree_scroll.upcast_ref::<gtk::Widget>();
        let film = root == self.browser.filmstrip.upcast_ref::<gtk::Widget>();
        let fallback = if point.is_none()
            && picked
                .as_ref()
                .is_some_and(|p| p == self.browser.files_view())
        {
            self.selected_browser_activation_index()
        } else {
            None
        };
        let items = if tree {
            self.browser
                .tree_rows
                .borrow()
                .iter()
                .filter_map(glib::WeakRef::upgrade)
                .collect()
        } else {
            self.browser
                .bound_tiles()
                .into_iter()
                .chain(self.browser.bound_rows())
                .collect::<Vec<_>>()
        };
        for item in items {
            let Some(child) = item
                .child()
                .filter(|c| c.is_mapped() && c.has_css_class("film-tile") == film)
            else {
                continue;
            };
            if fallback != Some(item.position()) && !child.parent().is_some_and(|w| hit(&w)) {
                continue;
            }
            if tree {
                let Some(object) = item
                    .item()
                    .and_downcast::<gtk::TreeListRow>()
                    .and_then(|r| r.item())
                    .and_downcast::<glib::BoxedAnyObject>()
                else {
                    return false;
                };
                let path = object.borrow::<Directory>().path.clone();
                return show(&child, TargetKind::Folder, Some(path));
            }
            let Some(entry) = self.browser.item_entry(&item) else {
                return false;
            };
            if film {
                return show(&child, TargetKind::Film, Some(entry.path.clone()));
            }
            if self.browser.listing_hidden.get() {
                return false;
            }
            let position = item.position();
            if !self.browser.selection.is_selected(position) {
                self.browser.primary.replace(Some(entry.path.clone()));
                self.browser.selection.select_item(position, true);
                self.browser.page_anchor.set(Some(position));
                self.browser.browse_cursor.set(Some(position));
            }
            let selected = self.browser.selection.selection();
            let state = self.browser.state.borrow();
            let entries = (0..selected.size())
                .filter_map(|i| state.visible.get(selected.nth(i as u32) as usize));
            let kind = TargetKind::browse(
                browser::image_candidate(&entry),
                entry.directory,
                entries.map(|e| (browser::image_candidate(e), e.directory)),
            );
            drop(state);
            return show(&child, kind, Some(entry.path.clone()));
        }
        !tree
            && !film
            && show(
                root,
                TargetKind::Background,
                self.browser.state.borrow().path.clone(),
            )
    }

    pub(super) fn browser_menu_state(&self) -> (usize, usize, bool) {
        let sort = self.browser.sorting.get();
        (
            self.browser.show.selected() as usize,
            sort.criterion,
            sort.descending,
        )
    }

    pub(super) fn browser_menu_change(self: &Rc<Self>, view: bool, index: usize) {
        if view {
            self.browser.show.set_selected(index as u32);
        } else if self
            .browser
            .set_sorting(self.browser.sorting.get().commit(index))
        {
            self.filter_browser();
        }
    }

    pub(super) fn files_changed(self: &Rc<Self>, removed: &[PathBuf], select: Vec<PathBuf>) {
        let mut state = self.browser.state.borrow_mut();
        for path in removed {
            if let Some((_, cancel, _)) = state.thumb_pending.remove(path) {
                cancel.cancel();
            }
        }
        state.cache.retain(|t| !removed.contains(&t.path));
        let mut preview = self.browser.preview_decode.borrow_mut();
        if preview
            .target
            .as_ref()
            .is_some_and(|((p, ..), _)| removed.contains(p))
        {
            if let Some((_, cancel)) = preview.active.take() {
                cancel.cancel();
            }
            *preview = PreviewDecode::default();
        }
        drop(preview);
        if (state.requested.is_none() || state.requested == state.path)
            && removed
                .iter()
                .chain(&select)
                .any(|p| p.parent() == state.path.as_deref())
        {
            drop(state);
            if let Some(name) = select.first().and_then(|p| p.file_name()) {
                let query = self.browser.search.text().to_lowercase();
                if !name.to_string_lossy().to_lowercase().contains(&query) {
                    self.browser.changing.set(true);
                    self.browser.search.set_text("");
                    self.browser.changing.set(false);
                }
            }
            self.browser.reselect.replace(select);
            self.request_browser_view(true);
        }
    }

    pub(super) fn trash_neighbor(
        &self,
        path: &std::path::Path,
        paths: &[PathBuf],
    ) -> Option<PathBuf> {
        let state = self.browser.state.borrow();
        let at = state.visible.iter().position(|e| e.path == path)?;
        state.visible[at + 1..]
            .iter()
            .chain(state.visible[..at].iter().rev())
            .find(|e| browser::image_candidate(e) && !paths.contains(&e.path))
            .map(|e| e.path.clone())
    }

    pub(super) fn connect_browser(self: &Rc<Self>) {
        for root in [
            self.browser.scroll.upcast_ref::<gtk::Widget>(),
            self.browser.empty.upcast_ref(),
            self.browser.tree_scroll.upcast_ref(),
            self.browser.places.upcast_ref(),
            self.browser.filmstrip.upcast_ref(),
        ] {
            self.install_context_request(root, true, |ui, root, point| {
                ui.browser_context_request(root, point)
            });
        }
        let weak = Rc::downgrade(self);
        let last = Cell::new(None);
        observe_layout(&self.window, move |_| {
            let Some(ui) = weak.upgrade().filter(|ui| !ui.closed.get()) else {
                return;
            };
            let b = &ui.browser;
            let key = (
                ui.window.width(),
                b.root.is_mapped(),
                b.crumb_viewport.width(),
                b.details_header
                    .is_mapped()
                    .then(|| b.details_header.pango_context().serial()),
                b.scroll.width(),
                b.rows.width(),
                (b.preview_pane.width(), b.preview_pane.height()),
                (
                    b.metadata_preview.is_mapped(),
                    b.metadata_preview.width(),
                    b.metadata_preview.height(),
                    b.metadata_preview.scale_factor(),
                ),
                (
                    b.tree_scroll.is_mapped(),
                    b.tree_scroll.height(),
                    b.tree_reveal.borrow().is_some(),
                ),
                (
                    b.filmstrip.is_mapped(),
                    b.filmstrip.width(),
                    b.film_reveal.get(),
                ),
            );
            if last.replace(Some(key)) != Some(key) {
                ui.browser_layout();
                ui.warm_adjacent_photos();
            }
        });
        let weak = Rc::downgrade(self);
        self.browser
            .scroll
            .vadjustment()
            .connect_value_changed(move |adj| {
                let Some(ui) = weak.upgrade() else { return };
                if ui.closed.get() || ui.browser.changing.get() || ui.browser.partial_rows.get() {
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
                if !ui.is_browser() || ui.context_menu.is_open() {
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
            if show.selected() == 0 {
                ui.browser.rows.set_model(None::<&gtk::SelectionModel>);
                if ui.browser.grid.model().is_none() {
                    ui.browser.grid.set_model(Some(&ui.browser.selection));
                }
                ui.sync_grid_max_columns();
            } else {
                ui.browser.grid.set_model(None::<&gtk::SelectionModel>);
                if ui.browser.rows.model().is_none() {
                    ui.browser.rows.set_model(Some(&ui.browser.selection));
                }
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
        film.set_single_click_activate(false);
        film.set_halign(gtk::Align::Fill);
        self.browser.filmstrip.add_css_class("filmstrip");
        film.set_widget_name("browser-filmstrip");
        film.update_property(&[gtk::accessible::Property::Label("Folder filmstrip")]);
        self.browser.filmstrip.set_child(Some(&film));
        *self.browser.film_list.borrow_mut() = Some(film.clone());
        let weak = Rc::downgrade(self);
        self.browser.grid.connect_activate(move |_, at| {
            if let Some(ui) = weak.upgrade() {
                ui.activate_browser_item(at);
            }
        });
        // Frame-paced held arrow and viewport Page Up/Page Down navigation in Browse so
        // holding direction or page keys updates selection, viewport, thumbnails, and Preview live.
        for view in [
            self.browser.grid.upcast_ref::<gtk::Widget>(),
            self.browser.rows.upcast_ref::<gtk::Widget>(),
        ] {
            let arrow_keys = gtk::EventControllerKey::new();
            arrow_keys.set_propagation_phase(gtk::PropagationPhase::Capture);
            let weak = Rc::downgrade(self);
            arrow_keys.connect_key_pressed(move |_, key, _, modifiers| {
                let mods = modifiers & gtk::accelerator_get_default_mod_mask();
                if matches!(key, gdk::Key::Return | gdk::Key::KP_Enter) && mods.is_empty() {
                    if let Some(ui) = weak.upgrade() {
                        if let Some(at) = ui.selected_browser_activation_index() {
                            ui.activate_browser_item(at);
                            return glib::Propagation::Stop;
                        }
                    }
                    return glib::Propagation::Proceed;
                }
                let norm = normalize_nav_key(key);
                let is_page = matches!(norm, gdk::Key::Page_Up | gdk::Key::Page_Down);
                let is_arrow = matches!(
                    norm,
                    gdk::Key::Left | gdk::Key::Right | gdk::Key::Up | gdk::Key::Down
                );
                if !is_page && !is_arrow {
                    return glib::Propagation::Proceed;
                }
                let shift = mods.contains(gdk::ModifierType::SHIFT_MASK);
                if !(mods - gdk::ModifierType::SHIFT_MASK).is_empty() {
                    return glib::Propagation::Proceed;
                }
                let Some(ui) = weak.upgrade() else {
                    return glib::Propagation::Proceed;
                };
                let mut pace = ui.browser.arrow_pace.get();
                let allow = pace.press(norm, Instant::now());
                ui.browser.arrow_pace.set(pace);
                if is_page {
                    if allow {
                        ui.step_browser_page(norm == gdk::Key::Page_Down, shift);
                    }
                    return glib::Propagation::Stop;
                }
                if allow {
                    glib::Propagation::Proceed
                } else {
                    glib::Propagation::Stop
                }
            });
            let weak = Rc::downgrade(self);
            arrow_keys.connect_key_released(move |_, key, _, _| {
                if let Some(ui) = weak.upgrade() {
                    let norm = normalize_nav_key(key);
                    let mut pace = ui.browser.arrow_pace.get();
                    pace.release(norm, Instant::now());
                    ui.browser.arrow_pace.set(pace);
                }
            });
            view.add_controller(arrow_keys);
            let arrow_focus = gtk::EventControllerFocus::new();
            let weak = Rc::downgrade(self);
            arrow_focus.connect_leave(move |_| {
                if let Some(ui) = weak.upgrade() {
                    let mut pace = ui.browser.arrow_pace.get();
                    pace.clear();
                    ui.browser.arrow_pace.set(pace);
                }
            });
            view.add_controller(arrow_focus);
        }
        let weak = Rc::downgrade(self);
        self.browser.view_switch.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                let current = ui.browser.show.selected();
                let (dest, _, _) = view_switch_destination(current, ui.browser.last_non_grid.get());
                ui.browser.show.set_selected(dest);
            }
        });
        let weak = Rc::downgrade(self);
        self.browser.show.connect_selected_notify(move |show| {
            if let Some(ui) = weak.upgrade() {
                let mode = show.selected();
                if mode != 0 {
                    ui.browser.last_non_grid.set(mode);
                }
                for (idx, btn) in ui.browser.view_buttons.iter().enumerate() {
                    let active = idx as u32 == mode;
                    if btn.is_active() != active {
                        btn.set_active(active);
                    }
                }
                sync_view_switch_button(
                    &ui.browser.view_switch,
                    &ui.browser.view_switch_icon,
                    mode,
                    ui.browser.last_non_grid.get(),
                );
            }
        });
        // Clicking blank space in the recessed path pill enters inline path editing (Ctrl+L).
        let pill_click = gtk::GestureClick::new();
        pill_click.set_button(1);
        let weak = Rc::downgrade(self);
        pill_click.connect_released(move |gesture, _, x, y| {
            if let (Some(ui), Some(widget)) = (weak.upgrade(), gesture.widget()) {
                let mut cur = widget.pick(x, y, gtk::PickFlags::DEFAULT);
                while let Some(w) = cur {
                    if w.is::<gtk::Button>() || w.is::<gtk::MenuButton>() {
                        return;
                    }
                    if w == widget {
                        break;
                    }
                    cur = w.parent();
                }
                ui.browser.edit_location();
            }
        });
        self.browser.breadcrumbs.add_controller(pill_click);
        if let Some(folder_pop) = self.browser.folder_menu.popover() {
            let weak = Rc::downgrade(self);
            folder_pop.connect_visible_notify(move |pop| {
                if pop.is_visible() {
                    if let Some(ui) = weak.upgrade() {
                        ui.refresh_folder_menu();
                    }
                }
            });
        }
        let weak = Rc::downgrade(self);
        self.browser.pin_favorite_btn.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.toggle_pin_favorite();
            }
        });
        let weak = Rc::downgrade(self);
        self.browser.thumb_zoom.connect_value_changed(move |scale| {
            if let Some(ui) = weak.upgrade() {
                if !ui.browser.thumb_zoom_sync.get() {
                    let step = scale
                        .value()
                        .round()
                        .clamp(0., (GRID_WIDTHS.len() - 1) as f64)
                        as usize;
                    let rung = (GRID_WIDTHS.len() - 1).saturating_sub(step);
                    ui.set_grid_zoom_rung(rung);
                }
            }
        });
        let weak = Rc::downgrade(self);
        self.browser.thumb_zoom_dec.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                let next = (ui.browser.zoom.get().last_grid + 1).min(GRID_WIDTHS.len() - 1);
                ui.set_grid_zoom_rung(next);
            }
        });
        let weak = Rc::downgrade(self);
        self.browser.thumb_zoom_inc.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                let next = ui.browser.zoom.get().last_grid.saturating_sub(1);
                ui.set_grid_zoom_rung(next);
            }
        });
        let weak = Rc::downgrade(self);
        film.connect_activate(move |_, at| {
            if let Some(ui) = weak.upgrade() {
                if let Some(path) = ui.film_path_at(at) {
                    ui.isolate_film_photo(path);
                }
            }
        });
        let weak = Rc::downgrade(self);
        self.browser
            .film_items
            .connect_selection_changed(move |_, _, _| {
                if let Some(ui) = weak.upgrade() {
                    ui.handle_film_selection_changed();
                }
            });
        let film_keys = gtk::EventControllerKey::new();
        film_keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(self);
        film_keys.connect_key_pressed(move |keys, key, _, modifiers| {
            let norm = normalize_nav_key(key);
            let mods = modifiers & gtk::accelerator_get_default_mod_mask();
            if let Some(ui) = weak.upgrade() {
                let shift = mods.contains(gdk::ModifierType::SHIFT_MASK);
                if (mods - gdk::ModifierType::SHIFT_MASK).is_empty()
                    && matches!(
                        norm,
                        gdk::Key::Page_Up | gdk::Key::Page_Down | gdk::Key::Left | gdk::Key::Right
                    )
                {
                    let mut pace = ui.browser.arrow_pace.get();
                    let allow = pace.press(norm, Instant::now());
                    ui.browser.arrow_pace.set(pace);
                    if matches!(norm, gdk::Key::Page_Up | gdk::Key::Page_Down) {
                        if allow {
                            ui.step_film_page(norm == gdk::Key::Page_Down, shift);
                        }
                        return glib::Propagation::Stop;
                    }
                    return if allow {
                        glib::Propagation::Proceed
                    } else {
                        glib::Propagation::Stop
                    };
                }
                if key == gdk::Key::space && mods.is_empty() {
                    if let Some(film) = keys.widget().and_downcast::<gtk::ListView>() {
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
                                    if let Some(path) = ui.film_path_at(position) {
                                        ui.isolate_film_photo(path);
                                    }
                                    return glib::Propagation::Stop;
                                }
                                break;
                            }
                            focus = widget.parent();
                        }
                    }
                }
            }
            glib::Propagation::Proceed
        });
        let weak = Rc::downgrade(self);
        film_keys.connect_key_released(move |_, key, _, _| {
            if let Some(ui) = weak.upgrade() {
                let norm = normalize_nav_key(key);
                let mut pace = ui.browser.arrow_pace.get();
                pace.release(norm, Instant::now());
                ui.browser.arrow_pace.set(pace);
            }
        });
        film.add_controller(film_keys);
        let film_focus = gtk::EventControllerFocus::new();
        let weak = Rc::downgrade(self);
        film_focus.connect_leave(move |_| {
            if let Some(ui) = weak.upgrade() {
                let mut pace = ui.browser.arrow_pace.get();
                pace.clear();
                ui.browser.arrow_pace.set(pace);
            }
        });
        film.add_controller(film_focus);
        let drag = gtk::GestureDrag::new();
        drag.set_button(1);
        let drag_origin = Rc::new(Cell::new((FILMSTRIP_DEFAULT_HEIGHT, 0.0_f64, 0.0_f64)));
        let origin_ref = drag_origin.clone();
        let weak = Rc::downgrade(self);
        drag.connect_drag_begin(move |_, _, start_y| {
            if let Some(ui) = weak.upgrade() {
                let win_y = ui
                    .browser
                    .filmstrip_handle
                    .compute_point(&ui.window, &gtk::graphene::Point::new(0., start_y as f32))
                    .map_or(start_y, |p| f64::from(p.y()));
                let h0 = ui.browser.filmstrip_height.get();
                origin_ref.set((h0, start_y, win_y));
                ui.browser.filmstrip_resizing.set(true);
                ui.browser.filmstrip_handle.add_css_class("resizing");
                ui.browser.filmstrip_size_pill.set_text(&format!("{h0} px"));
                ui.browser.filmstrip_size_pill.set_visible(true);
            }
        });
        let origin_ref = drag_origin.clone();
        let weak = Rc::downgrade(self);
        drag.connect_drag_update(move |_, _, dy| {
            if let Some(ui) = weak.upgrade() {
                if !ui.browser.filmstrip_resizing.get() {
                    return;
                }
                let (h0, start_y, start_win_y) = origin_ref.get();
                let cur_win_y = ui
                    .browser
                    .filmstrip_handle
                    .compute_point(
                        &ui.window,
                        &gtk::graphene::Point::new(0., (start_y + dy) as f32),
                    )
                    .map_or(start_win_y + dy, |p| f64::from(p.y()));
                let target = (h0 - (cur_win_y - start_win_y).round() as i32)
                    .clamp(FILMSTRIP_MIN_HEIGHT, FILMSTRIP_MAX_HEIGHT);
                ui.browser.filmstrip_pending_height.set(Some(target));
                ui.browser
                    .filmstrip_size_pill
                    .set_text(&format!("{target} px"));
                if !ui.browser.filmstrip_resize_tick.replace(true) {
                    let tick_ui = Rc::downgrade(&ui);
                    ui.browser.filmstrip_dock.add_tick_callback(move |_, _| {
                        let Some(ui) = tick_ui.upgrade() else {
                            return glib::ControlFlow::Break;
                        };
                        ui.browser.filmstrip_resize_tick.set(false);
                        if let Some(height) = ui.browser.filmstrip_pending_height.take() {
                            ui.set_filmstrip_height(height);
                        }
                        glib::ControlFlow::Break
                    });
                }
            }
        });
        let finish_resize = |ui: &Rc<Workspace>| {
            if let Some(height) = ui.browser.filmstrip_pending_height.take() {
                ui.set_filmstrip_height(height);
            }
            ui.browser.filmstrip_resizing.set(false);
            ui.browser.filmstrip_handle.remove_css_class("resizing");
            ui.browser.filmstrip_size_pill.set_visible(false);
            let editable = ui
                .tabs
                .borrow()
                .active()
                .is_some_and(|t| t.session.is_some());
            if editable {
                if let Some(t) = ui.tabs.borrow_mut().active_mut() {
                    t.view_mut().epoch += 1;
                }
                ui.schedule_active();
            } else {
                ui.schedule_view_detail();
            }
        };
        let weak = Rc::downgrade(self);
        drag.connect_drag_end(move |_, _, _| {
            if let Some(ui) = weak.upgrade() {
                finish_resize(&ui);
            }
        });
        let origin_ref = drag_origin.clone();
        let weak = Rc::downgrade(self);
        drag.connect_cancel(move |_, _| {
            if let Some(ui) = weak.upgrade() {
                let (h0, _, _) = origin_ref.get();
                ui.browser.filmstrip_pending_height.set(None);
                ui.set_filmstrip_height(h0);
                finish_resize(&ui);
            }
        });
        self.browser.filmstrip_handle.add_controller(drag);
        let handle_click = gtk::GestureClick::new();
        handle_click.set_button(1);
        let weak = Rc::downgrade(self);
        handle_click.connect_released(move |_, presses, _, _| {
            if presses == 2 {
                if let Some(ui) = weak.upgrade() {
                    ui.set_filmstrip_height(FILMSTRIP_DEFAULT_HEIGHT);
                }
            }
        });
        self.browser.filmstrip_handle.add_controller(handle_click);
        let film_wheel =
            gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::BOTH_AXES);
        film_wheel.set_propagation_phase(gtk::PropagationPhase::Capture);
        let wheel_target = self.browser.film_wheel_target.clone();
        let wheel_tick = self.browser.film_wheel_tick.clone();
        let weak = Rc::downgrade(self);
        film_wheel.connect_scroll(move |controller, dx, dy| {
            if dx.abs() > 0.001 || dy.abs() <= 0.001 {
                return glib::Propagation::Proceed;
            }
            let Some(ui) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            let hadj = ui.browser.filmstrip.hadjustment();
            let (tile_w, _, _, _) = filmstrip_tile_metrics(ui.browser.filmstrip_height.get());
            let pitch = f64::from(tile_w + 6);
            let is_wheel = controller.unit() != gdk::ScrollUnit::Surface;
            let base = wheel_target.get().unwrap_or_else(|| hadj.value());
            let next =
                filmstrip_wheel_target(base, hadj.upper(), hadj.page_size(), dy, pitch, is_wheel);
            let animations = gtk::Settings::default().is_none_or(|s| s.is_gtk_enable_animations());
            if !animations || !is_wheel {
                wheel_target.set(None);
                hadj.set_value(next);
            } else {
                wheel_target.set(Some(next));
                if !wheel_tick.replace(true) {
                    let target_ref = wheel_target.clone();
                    let tick_ref = wheel_tick.clone();
                    let last_us = Cell::new(0i64);
                    ui.browser.filmstrip.add_tick_callback(move |strip, clock| {
                        let Some(target) = target_ref.get() else {
                            tick_ref.set(false);
                            return glib::ControlFlow::Break;
                        };
                        let hadj = strip.hadjustment();
                        let cur = hadj.value();
                        let diff = target - cur;
                        if diff.abs() < 0.75 {
                            hadj.set_value(target);
                            target_ref.set(None);
                            tick_ref.set(false);
                            return glib::ControlFlow::Break;
                        }
                        let now = clock.frame_time();
                        let dt = if last_us.get() == 0 {
                            1.0 / 60.0
                        } else {
                            ((now - last_us.get()).clamp(4_000, 50_000) as f64) / 1_000_000.0
                        };
                        last_us.set(now);
                        let alpha = 1.0 - (-dt * 18.0).exp();
                        hadj.set_value(cur + diff * alpha);
                        glib::ControlFlow::Continue
                    });
                }
            }
            glib::Propagation::Stop
        });
        self.browser.filmstrip.add_controller(film_wheel);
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
        self.install_context_request(
            self.browser.metadata_preview.upcast_ref(),
            true,
            |ui, anchor, point| {
                ui.browser.activatable_preview().is_some_and(|entry| {
                    ui.show_file_menu(
                        anchor,
                        point,
                        context_menu::TargetKind::Photo,
                        Some(entry.path.clone()),
                    )
                })
            },
        );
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
        for (mode, button) in self.browser.view_buttons.iter().enumerate() {
            let weak = Rc::downgrade(self);
            button.connect_clicked(move |_| {
                if let Some(ui) = weak.upgrade() {
                    let target = mode as u32;
                    if ui.browser.show.selected() != target {
                        ui.browser.show.set_selected(target);
                    } else {
                        for (idx, b) in ui.browser.view_buttons.iter().enumerate() {
                            b.set_active(idx as u32 == target);
                        }
                    }
                    ui.browser.sort_menu.popdown();
                }
            });
        }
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
            let all: Vec<&gtk::ToggleButton> = ui
                .browser
                .view_buttons
                .iter()
                .chain(ui.browser.sort_buttons.iter())
                .collect();
            if matches!(key, gdk::Key::Return | gdk::Key::KP_Enter) {
                if let Some(button) = all.iter().find(|button| button.has_focus()) {
                    button.emit_clicked();
                    return glib::Propagation::Stop;
                }
            }
            if matches!(key, gdk::Key::Up | gdk::Key::Down) {
                let current = all
                    .iter()
                    .position(|button| button.has_focus())
                    .unwrap_or(0);
                let next = if key == gdk::Key::Down {
                    (current + 1) % all.len()
                } else {
                    (current + all.len() - 1) % all.len()
                };
                all[next].grab_focus();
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
                    if !ui.browser.page_stepping.get() {
                        ui.browser.browse_cursor.set(None);
                        ui.browser.page_anchor.set(None);
                    }
                    if !ui.browser.changing.get() {
                        ui.browser_metadata();
                        ui.update_actions();
                        ui.update_status();
                        ui.schedule_bound_thumbnails();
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
        let click_weak = Rc::downgrade(self);
        factory.connect_setup(move |_, object| {
            let item = object
                .downcast_ref::<gtk::ListItem>()
                .expect("tree list item");
            let expander = gtk::TreeExpander::new();
            let label = gtk::Label::new(None);
            label.set_xalign(0.);
            label.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
            let content = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let icon = gtk::Image::new();
            icon.set_pixel_size(16);
            icon.set_width_request(16);
            content.append(&icon);
            content.append(&label);
            // GTK4's per-row single_click_activate drops n_press >= 2 when the
            // same row is revisited within gtk-double-click-time (400 ms).
            let revisit = gtk::GestureClick::new();
            revisit.set_button(1);
            let expander_weak = expander.downgrade();
            let ui_weak = click_weak.clone();
            revisit.connect_released(move |_, n_press, _, _| {
                if n_press < 2 {
                    return;
                }
                let Some(ui) = ui_weak.upgrade() else { return };
                let Some(expander) = expander_weak.upgrade() else {
                    return;
                };
                let Some(row) = expander.list_row() else {
                    return;
                };
                let Some(object) = row.item().and_downcast::<glib::BoxedAnyObject>() else {
                    return;
                };
                let path = object.borrow::<Directory>().path.clone();
                let already_current = {
                    let state = ui.browser.state.borrow();
                    state.requested.as_ref().or(state.path.as_ref()) == Some(&path)
                };
                if !already_current {
                    ui.request_folder(path);
                }
            });
            content.add_controller(revisit);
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
            label.set_text(&path_leaf_name(&node.path));
            set_tooltip_if_changed(&label, Some(&display_path(&node.path)));
            if let Some(ui) = weak.upgrade() {
                ui.browser
                    .tree_rows
                    .borrow_mut()
                    .retain(|bound| bound.upgrade().is_some_and(|bound| bound != *item));
                ui.browser.tree_rows.borrow_mut().push(item.downgrade());
                if let Some(icon) = content.first_child().and_downcast::<gtk::Image>() {
                    if row.depth() == 0 {
                        // Depth-0 root aligns its disclosure chevron on the x=14 icon column.
                        icon.set_visible(false);
                    } else {
                        icon.set_visible(true);
                        ui.browser.icons.bind(&icon, &["folder-symbolic"]);
                    }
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
        let weak = Rc::downgrade(self);
        factory.connect_unbind(move |_, object| {
            let item = object
                .downcast_ref::<gtk::ListItem>()
                .expect("tree list item");
            if let Some(ui) = weak.upgrade() {
                ui.context_menu.unbind(item);
            }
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
        for root in filesystem_roots() {
            self.browser.roots.append(&Directory::object(root));
        }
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
        let evicted = self.enqueue_listing(request);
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
            image.set_measure_overlay(&placeholder, false);
            let warning = gtk::Image::from_icon_name("dialog-warning-symbolic");
            warning.set_widget_name("browser-thumbnail-warning");
            warning.set_halign(gtk::Align::End);
            warning.set_valign(gtk::Align::Start);
            warning.set_margin_top(4);
            warning.set_margin_end(4);
            warning.set_visible(false);
            image.add_overlay(&warning);
            image.set_measure_overlay(&warning, false);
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
                let badge = gtk::Label::new(None);
                badge.set_widget_name("film-compare-badge");
                badge.add_css_class("film-compare-badge");
                badge.set_halign(gtk::Align::Start);
                badge.set_valign(gtk::Align::Start);
                badge.set_margin_top(4);
                badge.set_margin_start(4);
                badge.set_visible(false);
                image.add_overlay(&badge);
                image.set_measure_overlay(&badge, false);
                let pending = gtk::Spinner::new();
                pending.set_widget_name("film-pending");
                pending.set_halign(gtk::Align::End);
                pending.set_valign(gtk::Align::Start);
                pending.set_visible(false);
                image.add_overlay(&pending);
                image.set_measure_overlay(&pending, false);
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
                ui.schedule_bound_thumbnails();
            }
        });
        let weak = Rc::downgrade(self);
        factory.connect_unbind(move |_, object| {
            if let Some(ui) = weak.upgrade() {
                let item = object.downcast_ref::<gtk::ListItem>().expect("tile item");
                ui.context_menu.unbind(item);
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
                set_tooltip_if_changed(&row, Some(tooltip.as_ref()));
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
            ui.schedule_bound_thumbnails();
        });
        let weak = Rc::downgrade(self);
        factory.connect_unbind(move |_, object| {
            if let Some(ui) = weak.upgrade() {
                let item = object.downcast_ref::<gtk::ListItem>().expect("file row");
                ui.context_menu.unbind(item);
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
        let previous = self.active_page();
        if name == "editor" && !self.viewer.get() && self.active_move_reserved() {
            self.message("Wait for the file move to finish.");
            return;
        }
        if previous == "editor" && name != "editor" && self.transition_blocked() {
            return;
        }
        if name != "browser" {
            self.back_forward_mode.set(None);
        }
        if name != "editor" {
            self.browser.recent_folder_open.take();
        }
        let reveal_image_folder = folder.is_none() && self.viewer.get() && previous == "editor";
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
        if name != "compare" {
            self.comparison_quick_overlay_release_now();
            if self.comparison.fullscreen.get() {
                self.comparison_fullscreen(false);
            }
        }
        // Moving between screens is view state, and must not commit a draft.
        self.holding_before.set(false);
        self.clear_comparison_drag();
        if previous == "browser" && name != "browser" {
            // Stop off-screen Browse grid thumbnail work immediately so opening a photo
            // gets full CPU/I/O priority without fighting hidden grid decodes.
            self.cancel_thumbnails();
            self.browser.state.borrow_mut().thumb_pending.clear();
        }
        if name == "browser" {
            self.pages.set_visible_child_name("browser");
        } else {
            self.stage_pages
                .set_visible_child_name(if name == "compare" {
                    "compare"
                } else {
                    "single"
                });
            self.pages.set_visible_child_name("editor");
        }
        if name == "compare" {
            self.rail.set_visible(false);
            self.show_inspector(false);
        } else if name == "editor" {
            self.rail
                .set_visible(!self.viewer.get() && !self.window.is_fullscreen());
            self.layout_inspector();
            self.show_inspector(!self.viewer.get() && !self.split.is_collapsed());
        }
        self.reveal_hud();
        if previous == "browser" && name == "editor" && self.browser.film_items.model().is_none() {
            // Paint the Viewer canvas on frame 0 without blocking on synchronous Filmstrip
            // ListView model creation; mount the Filmstrip on the immediate next idle tick.
            self.sync_filmstrip_deferred();
        } else {
            self.sync_filmstrip();
        }
        self.comparison_reset_interaction();
        match name {
            "browser" => {
                if reveal_image_folder {
                    if let Some(image) = self.navigation_path() {
                        self.index_image_folder(&image);
                    }
                }
                if previous != "browser" {
                    let ready = {
                        let state = self.browser.state.borrow();
                        (state.snapshot.is_some() && state.requested.is_none())
                            .then_some(state.published_generation)
                    };
                    if let Some(serial) = ready {
                        self.wait_for_browser_paint(serial);
                        self.sync_folder_tree();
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
        self.browser_layout();
        self.warm_adjacent_photos();
        self.schedule_queued_open();
        self.update_status();
        self.update_actions();
        if name != "compare" {
            for (id, action) in self.actions.borrow().iter() {
                match id.as_str() {
                    "properties" => action.set_state(&self.properties_visible.get().to_variant()),
                    "histogram" => action.set_state(&self.histogram_visible.get().to_variant()),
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
                            } else {
                                ui.message("Choose a local folder. Copy the remote folder to this device first.");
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
                    if ui.is_single_view() && ui.navigation_path().as_ref() == Some(&image) {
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
        self.back_forward_mode.set(None);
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
                        .and_downcast::<IndexListModel>(),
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
        let evicted = self.enqueue_listing(request);
        self.reset_tree_requests(evicted);
        self.update_status();
    }
    fn hide_browser_rows(&self) {
        if self.browser.listing_hidden.replace(true) {
            return;
        }
        let changing = self.browser.changing.replace(true);
        self.browser
            .selection
            .set_model(Some(&IndexListModel::empty()));
        self.browser.changing.set(changing);
    }
    pub(super) fn close_browser(&self) {
        if let Some(listener) = self.browser.listing_listener.take() {
            listener.abort();
        }
        self.browser.preview_decode.borrow_mut().deadline.take();
        if let Some((theme, handler)) = self.browser.icon_theme_handler.take() {
            theme.disconnect(handler);
        }
        self.browser.changing.set(true);
        self.cancel_tree_staging();
        let prev = self.browser.film_syncing.replace(true);
        self.browser.film_items.set_model(None::<&IndexListModel>);
        self.browser.film_syncing.set(prev);
        self.browser.selection.set_model(None::<&IndexListModel>);
        let mut state = self.browser.state.borrow_mut();
        state.failed = Default::default();
        state.entries = Default::default();
        state.visible = Default::default();
        state.snapshot = None;
        state.cancel.cancel();
        for (_, cancel, _) in state.thumb_pending.values() {
            cancel.cancel();
        }
        for (_, object) in self.browser.tree_requests.borrow_mut().drain() {
            object.borrow::<Directory>().requested.set(false);
        }
    }
    pub(super) fn retire_browser_models(&self) -> bool {
        let started = Instant::now();
        let mut directories = self.browser.retired_directories.borrow_mut();
        for _ in 0..RETIRE_DIR_BATCH {
            if let Some(object) = directories.pop_front() {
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
        directories.is_empty()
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
            let done = self
                .browser_worker
                .borrow_mut()
                .as_mut()
                .and_then(bw::BrowserWorker::poll);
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
                    self.schedule_pulse();
                }
                result if matches!(done.request.task, bw::Task::View { .. }) => {
                    if self.browser.state.borrow().accepts(done.request.serial) {
                        match result {
                            Ok(bw::Output::View(snapshot)) => {
                                self.publish_browser(done.request, snapshot);
                            }
                            Ok(bw::Output::Partial(snapshot)) => {
                                if snapshot.full_listing {
                                    self.publish_browser(done.request, snapshot);
                                } else if self.browser.previous_rows.borrow().is_some() {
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
    pub(super) fn browser_deadline(&self, now: Instant) -> Option<Instant> {
        let smooth = self.browser.smooth.get();
        let zoom = smooth.pending.then(|| {
            smooth
                .last_step
                .map_or(now, |last| last + Duration::from_millis(80))
        });
        let tree = (!self.browser.tree_staging.borrow().is_empty()
            || !self.browser.retired_directories.borrow().is_empty())
        .then(|| now + Duration::from_millis(16));
        [
            zoom,
            tree,
            self.browser.scroll_state.active_until.get(),
            self.browser.preview_decode.borrow().deadline,
        ]
        .into_iter()
        .flatten()
        .min()
    }

    pub(super) fn browser_pulse(self: &Rc<Self>) {
        self.pump_smooth_zoom(Instant::now());
        self.stage_tree();
        self.retire_browser_models();
        let preview_due = self
            .browser
            .preview_decode
            .borrow_mut()
            .deadline
            .take_if(|deadline| Instant::now() >= *deadline)
            .is_some();
        if preview_due {
            self.schedule_browser_thumbnails();
        }
        if self
            .browser
            .scroll_state
            .active_until
            .get()
            .is_some_and(|until| Instant::now() >= until)
        {
            self.browser.scroll_state.active_until.set(None);
            self.browser.scroll_state.last_schedule.set(None);
            let tiles_dirty = self.browser.scroll_state.tiles_dirty.replace(false);
            let tooltips_dirty = self.browser.scroll_state.tooltips_dirty.replace(false);
            if tiles_dirty || tooltips_dirty {
                self.paint_tiles();
                self.refresh_row_tooltips();
                self.browser_metadata();
            }
            self.schedule_browser_thumbnails();
        }
    }

    fn mark_browser_scrolling(self: &Rc<Self>) {
        self.browser.scroll_state.active_until.set(Some(
            Instant::now() + Duration::from_millis(SCROLL_SETTLE_MS),
        ));
        self.schedule_browser_thumbnails();
        self.schedule_pulse();
    }

    fn refresh_row_tooltips(&self) {
        for item in self.browser.bound_rows() {
            let Some(row) = item.child() else { continue };
            let Some(entry) = self.browser.item_entry(&item) else {
                continue;
            };
            let tooltip = entry.path.to_string_lossy();
            set_tooltip_if_changed(&row, Some(tooltip.as_ref()));
        }
    }

    pub(super) fn drain_thumbnails(self: &Rc<Self>) -> bool {
        let started = Instant::now();
        let scrolling = self.browser.is_scrolling();
        let (limit, budget) = if scrolling {
            (20, Duration::from_millis(3))
        } else {
            (64, Duration::from_millis(8))
        };
        let mut updated_paths = HashSet::new();
        let mut more = true;
        for _ in 0..limit {
            if started.elapsed() >= budget {
                break;
            }
            let done = self
                .thumbnail_worker
                .borrow_mut()
                .as_mut()
                .and_then(tw::ThumbnailWorker::poll);
            let Some(done) = done else {
                more = false;
                break;
            };
            let request = done.request;
            let observed = done.observed;
            let selection = request.edge.and_then(|_| self.browser.preview_entry());
            let mut state = self.browser.state.borrow_mut();
            if request.edge.is_some() {
                let valid = state.accepts_thumbnail(&request, observed)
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
                                state.insert_thumbnail(&request, observed, pixels.clone());
                                preview.pixels =
                                    Some(((request.entry.path.clone(), observed), pixels));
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
            state.thumb_pending.remove(&request.entry.path);
            if !state.accepts_thumbnail(&request, observed) {
                continue;
            }
            let path = request.entry.path.clone();
            match done.result {
                Ok((frame, dimensions, description)) => state.insert_thumbnail(
                    &request,
                    observed,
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
            if scrolling {
                // Paint arriving textures immediately on their single bound tile
                // without relayout, deferring tooltips & selection metadata until settle.
                self.browser.scroll_state.tooltips_dirty.set(true);
                for item in self.browser.bound_tiles() {
                    if let Some(entry) = self
                        .browser
                        .item_entry(&item)
                        .filter(|e| updated_paths.contains(&e.path))
                    {
                        self.paint_tile_arrival(&item, &entry);
                    }
                }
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
        // Fast path: background parallel `enrich()` completed for an already-published
        // full listing of the same folder/view. Swap metadata in place with zero model
        // churn, zero scroll reset, and zero thumbnail re-decoding.
        let in_place_enrichment = !changed && snapshot.enriched && {
            let state = self.browser.state.borrow();
            state.snapshot.as_ref().is_some_and(|prev| {
                !prev.enriched
                    && prev.full_listing
                    && prev.view == snapshot.view
                    && prev.visible.len() == snapshot.visible.len()
                    && prev
                        .visible
                        .iter()
                        .zip(snapshot.visible.iter())
                        .all(|(old, new)| old.path == new.path)
            })
        };
        if in_place_enrichment {
            {
                let mut state = self.browser.state.borrow_mut();
                state.retain_thumbnails(&snapshot.entries, &request.path);
                state.failed = snapshot.failures.clone();
                state.published_generation = request.serial;
                state.entries = snapshot.entries.clone();
                state.visible = snapshot.visible.clone();
                state.snapshot = Some(snapshot);
                state.requested = None;
                state.from_location_entry = false;
                state.message.clear();
            }
            self.paint_tiles();
            self.browser_metadata();
            self.update_actions();
            self.update_status();
            return;
        }
        let (confirmed_navigation, from_location_entry) = {
            let state = self.browser.state.borrow();
            (state.requested.is_some(), state.from_location_entry)
        };
        let bits = gtk::Bitset::new_empty();
        let in_partial =
            self.browser.partial_rows.replace(false) && !self.browser.listing_hidden.get();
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
        let reselect = self.browser.reselect.take();
        let mut indices = reselect
            .iter()
            .filter_map(|path| snapshot.positions.get(path).map(|&at| (path, at)));
        if let Some((path, at)) = indices.next() {
            bits.remove_all();
            bits.add(at);
            for (_, other) in indices {
                bits.add(other);
            }
            anchor = Some(path.clone());
            self.browser.primary.replace(Some(path.clone()));
            self.browser.browse_cursor.set(Some(at));
            self.browser.page_anchor.set(Some(at));
        }
        let film_anchor = self.browser_scroll_anchor(true);
        let scroll = self.browser.scroll.vadjustment().value();
        let film_scroll = self.browser.filmstrip.hadjustment().value();
        self.browser.changing.set(true);
        if changed {
            self.cancel_thumbnails();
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
        let prev = self.browser.film_syncing.replace(true);
        self.browser.film_items.set_model(None::<&IndexListModel>);
        self.browser.film_syncing.set(prev);
        let total = snapshot.visible.len() as u32;
        self.sync_grid_max_columns();
        let model = IndexListModel::contiguous(total);
        self.browser.selection.set_model(Some(&model));
        self.browser.listing_hidden.set(false);
        let mut focus_pos: Option<u32> = None;
        if total > 0 && !bits.is_empty() {
            self.browser
                .selection
                .set_selection(&bits, &gtk::Bitset::new_range(0, total));
            let primary_pos = self
                .browser
                .primary
                .borrow()
                .as_ref()
                .and_then(|path| snapshot.positions.get(path).copied())
                .filter(|at| bits.contains(*at));
            focus_pos = primary_pos
                .or_else(|| Some(bits.minimum()))
                .filter(|at| *at < total);
        } else if total > 0 && changed {
            self.browser.selection.select_item(0, true);
            *self.browser.primary.borrow_mut() = Some(snapshot.visible[0].path.clone());
            self.browser.browse_cursor.set(Some(0));
            self.browser.page_anchor.set(Some(0));
            focus_pos = Some(0);
        }
        let anchor_pos = anchor
            .as_ref()
            .and_then(|path| snapshot.positions.get(path).copied())
            .filter(|at| *at < total);
        if let Some(anchor_pos) = anchor_pos {
            self.browser.scroll_to(anchor_pos);
        }
        // Kick off first-viewport thumbnails immediately so worker threads read
        // cache/decode in parallel while GTK lays out and paints Frame 1.
        if self.is_browser() && total > 0 {
            self.enqueue_viewport_thumbnails(anchor_pos.unwrap_or(0) as usize);
        }
        self.wait_for_browser_paint(request.serial);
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
        if anchor_pos.is_none() {
            self.browser.scroll.vadjustment().set_value(target_scroll);
            self.browser.scroll_state.last_value.set(target_scroll);
        }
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
                        .and_then(|p| snapshot.image_position(p)),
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
        self.browser.empty.set_visible(snapshot.visible.is_empty());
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
        if confirmed_navigation {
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
            .filter(|at| *at < total)
        {
            let view = self.browser.files_view();
            if gtk::prelude::GtkWindowExt::focus(&self.window)
                .is_some_and(|focus| focus == *view || focus.is_ancestor(view))
            {
                self.browser
                    .scroll_to_with_flags(anchor, gtk::ListScrollFlags::FOCUS);
            }
        }
        self.browser_metadata();
        self.update_actions();
        if open_recent && self.stack.visible_child_name().as_deref() == Some("welcome") {
            self.set_mode("browser");
        }
        if let Some(at) = focus_pos.filter(|_| changed && self.is_browser()) {
            let focus = gtk::prelude::GtkWindowExt::focus(&self.window);
            let keep_other_focus = from_location_entry
                || focus.as_ref().is_some_and(|w| {
                    let tree = self.browser.tree_scroll.upcast_ref::<gtk::Widget>();
                    let search = self.browser.search.upcast_ref::<gtk::Widget>();
                    let location = self.browser.location.upcast_ref::<gtk::Widget>();
                    *w == *tree
                        || w.is_ancestor(tree)
                        || *w == *search
                        || w.is_ancestor(search)
                        || *w == *location
                        || w.is_ancestor(location)
                });
            if !keep_other_focus {
                self.browser.focus_files();
                self.browser
                    .scroll_to_with_flags(at, gtk::ListScrollFlags::FOCUS);
            }
        }
        self.browser_layout();
        if !self.is_browser() {
            self.warm_adjacent_photos();
        }
        self.update_status();
    }

    fn enqueue_viewport_thumbnails(&self, start: usize) {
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
        let tile_w = self.browser.zoom.get().grid_width().max(100);
        let vp_w = self.browser.scroll.width().max(tile_w * 4);
        let vp_h = self.browser.scroll.height().max(600);
        let cols = (vp_w / tile_w).clamp(1, 30) as usize;
        let row_h = ((tile_w * 2 / 3) + 46).max(120);
        let rows = ((vp_h / row_h) + 1).clamp(1, 12) as usize;
        let budget = (cols * rows).clamp(16, 48);
        let mut state = self.browser.state.borrow_mut();
        let len = state.visible.len();
        if len == 0 {
            return;
        }
        let first = start.min(len - 1);
        let end = first.saturating_add(budget).min(len);
        let mut scheduled = Vec::with_capacity(end - first);
        for index in first..end {
            let entry = &state.visible[index];
            if entry.directory
                || state.cache.get(entry, None).is_some()
                || state.thumb_pending.contains_key(&entry.path)
                || state
                    .failed
                    .lock()
                    .expect("preview failures")
                    .contains_key(&entry.path)
                || browser::thumbnail_route(&entry.path).is_err()
            {
                continue;
            }
            scheduled.push(entry.clone());
        }
        for entry in scheduled {
            if !self
                .thumbnail_worker
                .borrow()
                .as_ref()
                .is_none_or(tw::ThumbnailWorker::can_start_visible)
            {
                break;
            }
            state.serial += 1;
            let serial = state.serial;
            let cancel = CancelToken::default();
            let request = tw::Request {
                serial,
                folder: state.published_folder_epoch,
                entry: entry.clone(),
                edge: None,
                speculative: false,
                cancel: cancel.clone(),
            };
            if !self.enqueue_thumbnail(request) {
                break;
            }
            state
                .thumb_pending
                .insert(entry.path.clone(), (serial, cancel, false));
        }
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

    fn schedule_bound_thumbnails(&self) {
        if self.closed.get() || self.browser.thumb_bind_pending.replace(true) {
            return;
        }
        let weak = self.weak_self.clone();
        self.after_browser_paint(move || {
            if let Some(ui) = weak.upgrade() {
                ui.browser.thumb_bind_pending.set(false);
                if !ui.closed.get() {
                    ui.schedule_browser_thumbnails();
                }
            }
        });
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

    fn publish_partial(&self, snapshot: &bw::Snapshot) {
        if snapshot.visible.is_empty() {
            return;
        }
        self.browser.partial_rows.set(true);
        self.browser.changing.set(true);
        self.browser.state.borrow_mut().visible = snapshot.visible.clone();
        self.browser.listing_hidden.set(false);
        let count = snapshot.visible.len() as u32;
        self.browser
            .selection
            .set_model(Some(&IndexListModel::contiguous(count)));
        self.browser
            .empty
            .set_text(&format!("Loading folder… · {count} items shown"));
        self.browser.empty.set_visible(true);
        self.browser.changing.set(false);
        self.browser_metadata();
        self.update_actions();
        self.update_status();
    }

    fn active_film_source(&self) -> Option<PathBuf> {
        self.tabs
            .borrow()
            .active()
            .and_then(|tab| tab.source.clone())
    }

    pub(super) fn filmstrip_unavailable(&self) -> Option<&'static str> {
        let on_compare = self.is_compare();
        let on_photo =
            self.is_single_view() && self.stack.visible_child_name().as_deref() == Some("canvas");
        if (!on_photo && !on_compare)
            || self.window.is_fullscreen()
            || (on_compare && self.comparison.fullscreen.get())
        {
            return Some("Open a photo outside fullscreen to use the filmstrip");
        }
        let state = self.browser.state.borrow();
        let has_set = if on_compare {
            state
                .snapshot
                .as_ref()
                .is_some_and(|snapshot| snapshot.image_count() >= 2)
        } else {
            let source = self.active_film_source();
            source.as_ref().is_some_and(|source| {
                state.snapshot.as_ref().is_some_and(|snapshot| {
                    snapshot.image_count() >= 2 && snapshot.has_image(source)
                })
            })
        };
        (!has_set).then_some("Needs two photos in this folder")
    }

    pub(super) fn set_filmstrip_height(&self, height: i32) {
        let clamped = height.clamp(FILMSTRIP_MIN_HEIGHT, FILMSTRIP_MAX_HEIGHT);
        if self.browser.filmstrip_height.get() == clamped {
            return;
        }
        self.browser.filmstrip_height.set(clamped);
        self.browser.filmstrip.set_height_request(clamped);
        let (tile_w, tile_h, pic_w, pic_h) = filmstrip_tile_metrics(clamped);
        for item in self.browser.bound_tiles() {
            let Some(tile) = item.child().and_downcast::<gtk::Box>() else {
                continue;
            };
            if !tile.has_css_class("film-tile") {
                continue;
            }
            if tile.size_request() != (tile_w, tile_h) {
                tile.set_size_request(tile_w, tile_h);
            }
            if let Some(picture) = tile
                .first_child()
                .and_downcast::<gtk::Overlay>()
                .and_then(|o| o.child())
                .and_downcast::<gtk::Picture>()
            {
                if picture.size_request() != (pic_w, pic_h) {
                    picture.set_size_request(pic_w, pic_h);
                }
            }
        }
    }

    fn sync_filmstrip_deferred(self: &Rc<Self>) {
        self.sync_filmstrip_chrome();
        let weak = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            if let Some(ui) = weak.upgrade().filter(|ui| !ui.closed.get()) {
                ui.sync_filmstrip();
            }
        });
    }

    fn sync_filmstrip_chrome(&self) -> (bool, bool) {
        let requested = self.browser.filmstrip_requested.get();
        let reason = self.filmstrip_unavailable();
        let eligible = reason.is_none();
        let expanded = requested && eligible;
        let was_eligible = self.browser.filmstrip_dock.get_visible();
        let was_expanded = was_eligible && self.browser.filmstrip_revealer.reveals_child();
        self.browser
            .filmstrip_revealer
            .set_transition_duration(if was_eligible && eligible { 180 } else { 0 });
        self.browser.filmstrip_dock.set_visible(eligible);
        self.browser.filmstrip_revealer.set_reveal_child(expanded);
        self.browser.filmstrip.set_visible(expanded);
        self.browser
            .filmstrip_collapsed_strip
            .set_visible(eligible && !expanded);
        if expanded {
            self.browser
                .filmstrip_toggle_icon
                .set_icon_name(Some("pan-down-symbolic"));
            self.browser
                .filmstrip_toggle_tab
                .set_valign(gtk::Align::Start);
            self.browser.filmstrip_toggle_tab.set_margin_bottom(0);
            set_tooltip_if_changed(
                &self.browser.filmstrip_toggle_tab,
                Some("Hide filmstrip (F9)"),
            );
            self.browser
                .filmstrip_toggle_tab
                .update_property(&[gtk::accessible::Property::Label("Hide filmstrip")]);
            self.browser.filmstrip_toggle_tab.add_css_class("expanded");
            self.browser
                .filmstrip_toggle_tab
                .remove_css_class("collapsed");
        } else {
            self.browser
                .filmstrip_toggle_icon
                .set_icon_name(Some("pan-up-symbolic"));
            self.browser
                .filmstrip_toggle_tab
                .set_valign(gtk::Align::End);
            self.browser.filmstrip_toggle_tab.set_margin_bottom(6);
            set_tooltip_if_changed(
                &self.browser.filmstrip_toggle_tab,
                Some("Show filmstrip (F9)"),
            );
            self.browser
                .filmstrip_toggle_tab
                .update_property(&[gtk::accessible::Property::Label("Show filmstrip")]);
            self.browser.filmstrip_toggle_tab.add_css_class("collapsed");
            self.browser
                .filmstrip_toggle_tab
                .remove_css_class("expanded");
        }
        if was_expanded != expanded {
            self.reveal_hud();
        }
        if let Some(action) = self
            .window
            .lookup_action("filmstrip")
            .and_downcast::<gio::SimpleAction>()
        {
            action.set_state(&requested.to_variant());
            action.set_enabled(eligible);
        }
        (expanded, was_expanded)
    }

    pub(super) fn sync_filmstrip(&self) {
        let (expanded, was_expanded) = self.sync_filmstrip_chrome();
        if expanded {
            let model_changed = self.browser.film_items.model().is_none();
            self.sync_film_model();
            let desired = if self.is_compare() {
                self.comparison_member_paths()
            } else {
                self.active_film_source().into_iter().collect()
            };
            // In Edit mode, preserve user-staged multi-selection unless model/source changed.
            let preserve_edit_stage = self.is_single_view()
                && !self.viewer.get()
                && self.film_selected_paths().len() >= 2
                && self.browser.film_source.borrow().as_ref() == desired.first();
            if !preserve_edit_stage {
                self.set_film_selection_paths(&desired);
            }
            let anchor_source = desired.first().cloned();
            let position = anchor_source.as_ref().and_then(|source| {
                self.browser
                    .state
                    .borrow()
                    .snapshot
                    .as_ref()?
                    .image_position(source)
            });
            let changed =
                self.browser.film_source.replace(anchor_source) != desired.first().cloned();
            if changed || !was_expanded || model_changed {
                self.browser.film_reveal.set(position);
                self.window.queue_draw();
            }
            self.repaint_film_tiles();
        } else {
            self.browser.film_wheel_target.set(None);
            self.browser.film_source.take();
            self.browser.film_reveal.set(None);
            if self.browser.film_items.model().is_some() {
                let prev = self.browser.film_syncing.replace(true);
                self.browser.film_items.set_model(None::<&IndexListModel>);
                self.browser.film_syncing.set(prev);
            }
        }
    }

    pub(super) fn film_path_at(&self, pos: u32) -> Option<PathBuf> {
        let visible_at = self
            .browser
            .film_items
            .model()
            .and_downcast::<IndexListModel>()
            .and_then(|m| m.value_at(pos))? as usize;
        self.browser
            .state
            .borrow()
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.visible.get(visible_at))
            .map(|entry| entry.path.clone())
    }

    pub(super) fn film_selected_paths(&self) -> Vec<PathBuf> {
        let selection = self.browser.film_items.selection();
        let mut out = Vec::new();
        if let Some((iter, first)) = gtk::BitsetIter::init_first(&selection) {
            if let Some(path) = self.film_path_at(first) {
                out.push(path);
            }
            for pos in iter {
                if let Some(path) = self.film_path_at(pos) {
                    out.push(path);
                }
            }
        }
        out
    }

    fn set_film_selection_paths(&self, paths: &[PathBuf]) {
        let n = self.browser.film_items.n_items();
        if n == 0 {
            return;
        }
        let bitset = gtk::Bitset::new_empty();
        {
            let state = self.browser.state.borrow();
            if let Some(snapshot) = state.snapshot.as_ref() {
                for path in paths {
                    if let Some(pos) = snapshot.image_position(path) {
                        if pos < n {
                            bitset.add(pos);
                        }
                    }
                }
            }
        }
        let current = self.browser.film_items.selection();
        if current.equals(&bitset) {
            return;
        }
        let mask = current.copy();
        mask.union(&bitset);
        let prev = self.browser.film_syncing.replace(true);
        self.browser.film_items.set_selection(&bitset, &mask);
        self.browser.film_syncing.set(prev);
    }

    fn repaint_film_tiles(&self) {
        for item in self.browser.bound_tiles() {
            if item
                .child()
                .is_some_and(|tile| tile.has_css_class("film-tile"))
            {
                self.paint_film_state(&item);
            }
        }
    }

    pub(super) fn isolate_film_photo(self: &Rc<Self>, path: PathBuf) {
        self.set_film_selection_paths(std::slice::from_ref(&path));
        let was_compare = self.is_compare();
        if was_compare {
            self.set_mode("editor");
        }
        if self.active_film_source().as_ref() != Some(&path) {
            self.open_path(path);
        } else {
            self.sync_filmstrip();
            self.update_actions();
            self.update_status();
        }
    }

    fn handle_film_selection_changed(self: &Rc<Self>) {
        if !self.browser.film_page_stepping.get() {
            self.browser.film_cursor.set(None);
            self.browser.film_page_anchor.set(None);
        }
        if self.browser.film_syncing.get() || !self.is_viewing_stage() {
            return;
        }
        let selected = self.film_selected_paths();
        self.repaint_film_tiles();
        self.update_actions();
        match (self.active_page(), self.viewer.get(), selected.len()) {
            ("editor", true, 1) => {
                let target = selected[0].clone();
                if self.active_film_source().as_ref() != Some(&target) {
                    self.open_path(target);
                }
            }
            ("editor", true, 2..=4) => {
                self.compare_paths(selected, "viewer");
            }
            ("editor", true, 5..) => {
                self.message("Select 2–4 photos to compare.");
            }
            ("compare", _, 1) => {
                self.isolate_film_photo(selected[0].clone());
            }
            ("compare", _, 2..=4) => {
                let origin = self.comparison.entry_origin.get();
                self.compare_paths(selected, origin);
            }
            ("compare", _, 5..) => {
                self.message(
                    "Comparison supports 2–4 photos. Deselect extras or press Enter to view one.",
                );
            }
            ("editor", false, 1) => {
                let target = selected[0].clone();
                if self.active_film_source().as_ref() != Some(&target) {
                    self.open_path(target);
                }
            }
            _ => {}
        }
    }

    fn paint_film_state(&self, item: &gtk::ListItem) {
        let Some(tile) = item.child() else { return };
        let Some(entry) = self.browser.item_entry(item) else {
            return;
        };
        let comparing = self.is_compare();
        let compare_members = if comparing {
            self.comparison_member_paths()
        } else {
            Vec::new()
        };
        let compare_index = compare_members.iter().position(|p| p == &entry.path);
        let tabs = self.tabs.borrow();
        let active = if comparing {
            self.comparison_active_path().as_ref() == Some(&entry.path)
        } else {
            tabs.active().and_then(|tab| tab.source.as_ref()) == Some(&entry.path)
        };
        let selected = self.browser.film_items.is_selected(item.position());
        tile.update_state(&[gtk::accessible::State::Selected(Some(selected || active))]);
        if active {
            tile.add_css_class("film-active");
        } else {
            tile.remove_css_class("film-active");
        }
        if selected {
            tile.add_css_class("film-selected");
        } else {
            tile.remove_css_class("film-selected");
        }
        if compare_index.is_some() {
            tile.add_css_class("film-comparing");
        } else {
            tile.remove_css_class("film-comparing");
        }
        let pending = !comparing
            && self
                .replacement_load
                .get()
                .and_then(|id| tabs.items.iter().find(|tab| tab.id == id))
                .and_then(|tab| tab.source.as_ref())
                == Some(&entry.path)
            && !active;
        if let Some(image) = tile.first_child() {
            let mut child = image.first_child();
            while let Some(widget) = child {
                match widget.widget_name().as_str() {
                    "film-compare-badge" => {
                        if let Some(badge) = widget.downcast_ref::<gtk::Label>() {
                            if let Some(idx) = compare_index {
                                badge.set_text(["A", "B", "C", "D"][idx]);
                                badge.set_visible(true);
                            } else {
                                badge.set_visible(false);
                            }
                        }
                    }
                    "film-pending" => {
                        if let Some(spinner) = widget.downcast_ref::<gtk::Spinner>() {
                            spinner.set_visible(pending);
                            spinner.set_spinning(pending);
                        }
                    }
                    _ => {}
                }
                child = widget.next_sibling();
            }
        }
    }

    fn measure_browse_page_step(&self) -> (usize, usize, f64) {
        let mode = self.browser.show.selected();
        let viewport = &self.browser.scroll;
        let vadj = viewport.vadjustment();
        let viewport_h = if vadj.page_size() > 0. {
            vadj.page_size()
        } else {
            f64::from(viewport.height())
        };
        let viewport_w = f64::from(viewport.width());
        if mode == 0 {
            let mut items = self
                .browser
                .bound_tiles()
                .into_iter()
                .filter_map(|item| {
                    let tile = item.child()?;
                    if !tile.is_mapped() || tile.has_css_class("film-tile") {
                        return None;
                    }
                    let outer = tile.parent().unwrap_or(tile);
                    let bounds = outer.compute_bounds(viewport)?;
                    if bounds.width() <= 0. || bounds.height() <= 0. {
                        return None;
                    }
                    Some((
                        item.position() as usize,
                        f64::from(bounds.x()),
                        f64::from(bounds.y()),
                        f64::from(bounds.width()),
                        f64::from(bounds.height()),
                    ))
                })
                .collect::<Vec<_>>();
            items.sort_by_key(|(pos, _, _, _, _)| *pos);
            if items.is_empty() {
                let (last_mode, last_step) = self.browser.last_page_step.get();
                let fallback = if last_mode == mode {
                    last_step.max(1)
                } else {
                    1
                };
                return (fallback, 1, 0.);
            }
            let mut rows: Vec<(usize, f64, f64, f64, f64)> = Vec::new();
            for &(pos, x, y, w, h) in &items {
                if rows
                    .last()
                    .is_none_or(|&(_, _, ry, _, _)| (y - ry).abs() > 4.)
                {
                    rows.push((pos, x, y, w, h));
                }
            }
            let (cols, row_extent, row_pitch) = if rows.len() >= 2 {
                let cols = rows
                    .windows(2)
                    .filter_map(|w| w[1].0.checked_sub(w[0].0).filter(|&d| d > 0))
                    .next()
                    .unwrap_or(1)
                    .clamp(1, 30);
                let pitch = rows
                    .windows(2)
                    .map(|w| (w[1].2 - w[0].2).abs())
                    .find(|&p| p > 1.)
                    .unwrap_or(rows[0].4);
                (cols, rows[0].4, pitch)
            } else {
                let first_y = items[0].2;
                let row0: Vec<_> = items
                    .iter()
                    .copied()
                    .filter(|&(_, _, y, _, _)| (y - first_y).abs() <= 4.)
                    .collect();
                let col_pitch = row0
                    .windows(2)
                    .find(|w| w[1].0 == w[0].0 + 1 && w[1].1 > w[0].1)
                    .map(|w| w[1].1 - w[0].1)
                    .unwrap_or(row0[0].3);
                let cols = viewport_fit(viewport_w, row0[0].3, col_pitch).clamp(1, 30);
                (cols, row0[0].4, row0[0].4)
            };
            let visible_rows = viewport_fit(viewport_h, row_extent, row_pitch);
            let step = (cols * visible_rows).max(1);
            self.browser.last_page_step.set((mode, step));
            (step, visible_rows, row_pitch)
        } else {
            let mut items = self
                .browser
                .bound_rows()
                .into_iter()
                .filter_map(|item| {
                    let row = item.child()?;
                    if !row.is_mapped() {
                        return None;
                    }
                    let outer = row.parent().unwrap_or(row);
                    let bounds = outer.compute_bounds(viewport)?;
                    if bounds.height() <= 0. {
                        return None;
                    }
                    Some((
                        item.position() as usize,
                        f64::from(bounds.y()),
                        f64::from(bounds.height()),
                    ))
                })
                .collect::<Vec<_>>();
            items.sort_by_key(|(pos, _, _)| *pos);
            if items.is_empty() {
                let (last_mode, last_step) = self.browser.last_page_step.get();
                let fallback = if last_mode == mode {
                    last_step.max(1)
                } else {
                    1
                };
                return (fallback, fallback, 0.);
            }
            let row_extent = items[0].2;
            let row_pitch = items
                .windows(2)
                .find(|w| w[1].0 == w[0].0 + 1 && w[1].1 > w[0].1)
                .map(|w| w[1].1 - w[0].1)
                .unwrap_or(row_extent);
            let visible_rows = viewport_fit(viewport_h, row_extent, row_pitch);
            self.browser.last_page_step.set((mode, visible_rows));
            (visible_rows, visible_rows, row_pitch)
        }
    }

    fn first_visible_browse_position(&self) -> Option<usize> {
        let viewport = &self.browser.scroll;
        let is_grid = self.browser.show.selected() == 0;
        let iter: Vec<gtk::ListItem> = if is_grid {
            self.browser.bound_tiles()
        } else {
            self.browser.bound_rows()
        };
        iter.into_iter()
            .filter_map(|item| {
                let child = item.child()?;
                if !child.is_mapped() || child.has_css_class("film-tile") {
                    return None;
                }
                let bounds = child.compute_bounds(viewport)?;
                if bounds.y() + bounds.height() <= 0. || bounds.y() >= viewport.height() as f32 {
                    return None;
                }
                Some(item.position() as usize)
            })
            .min()
    }

    fn step_browser_page(&self, down: bool, extend: bool) {
        let total = self.browser.selection.n_items() as usize;
        if total == 0 {
            return;
        }
        let (step, visible_rows, row_pitch) = self.measure_browse_page_step();
        let current = self
            .browser
            .browse_cursor
            .get()
            .map(|p| p as usize)
            .filter(|&p| p < total)
            .or_else(|| {
                let primary = self.browser.primary.borrow().clone()?;
                self.browser
                    .state
                    .borrow()
                    .snapshot
                    .as_ref()?
                    .positions
                    .get(&primary)
                    .map(|&p| p as usize)
                    .filter(|&p| p < total)
            })
            .or_else(|| {
                let selected = self.browser.selection.selection();
                if selected.is_empty() {
                    None
                } else {
                    Some((selected.minimum() as usize).min(total - 1))
                }
            });
        let start = current.unwrap_or_else(|| {
            self.first_visible_browse_position()
                .unwrap_or(0)
                .min(total - 1)
        });
        let Some(target) = page_jump_target(Some(start), total, step, down) else {
            return;
        };
        if current.is_some() && target == start {
            return;
        }
        if row_pitch > 0. {
            let vadj = self.browser.scroll.vadjustment();
            let max = (vadj.upper() - vadj.page_size()).max(0.);
            let delta = (visible_rows as f64) * row_pitch * if down { 1. } else { -1. };
            vadj.set_value((vadj.value() + delta).clamp(0., max));
        }
        let prev = self.browser.page_stepping.replace(true);
        if extend {
            let anchor = self
                .browser
                .page_anchor
                .get()
                .map(|a| (a as usize).min(total - 1))
                .unwrap_or(start);
            self.browser.page_anchor.set(Some(anchor as u32));
            let (range_start, range_len) = page_range_bounds(anchor, target);
            let selected = gtk::Bitset::new_range(range_start, range_len);
            let mask = gtk::Bitset::new_range(0, total as u32);
            self.browser.selection.set_selection(&selected, &mask);
        } else {
            self.browser.page_anchor.set(Some(target as u32));
            self.browser.selection.select_item(target as u32, true);
        }
        self.browser.browse_cursor.set(Some(target as u32));
        self.browser.page_stepping.set(prev);
        self.browser
            .scroll_to_with_flags(target as u32, gtk::ListScrollFlags::FOCUS);
    }

    fn measure_film_page_step(&self) -> (usize, f64) {
        let viewport = &self.browser.filmstrip;
        let hadj = viewport.hadjustment();
        let viewport_w = if hadj.page_size() > 0. {
            hadj.page_size()
        } else {
            f64::from(viewport.width())
        };
        let mut items = self
            .browser
            .bound_tiles()
            .into_iter()
            .filter_map(|item| {
                let tile = item.child()?;
                if !tile.is_mapped() || !tile.has_css_class("film-tile") {
                    return None;
                }
                let outer = tile.parent().unwrap_or(tile);
                let bounds = outer.compute_bounds(viewport)?;
                if bounds.width() <= 0. {
                    return None;
                }
                Some((
                    item.position() as usize,
                    f64::from(bounds.x()),
                    f64::from(bounds.width()),
                ))
            })
            .collect::<Vec<_>>();
        items.sort_by_key(|(pos, _, _)| *pos);
        if items.is_empty() {
            let (tile_w, _, _, _) = filmstrip_tile_metrics(self.browser.filmstrip_height.get());
            let pitch = f64::from(tile_w + 6);
            let fallback = self.browser.last_film_page_step.get().max(1);
            return (fallback, pitch);
        }
        let tile_extent = items[0].2;
        let tile_pitch = items
            .windows(2)
            .find(|w| w[1].0 == w[0].0 + 1 && w[1].1 > w[0].1)
            .map(|w| w[1].1 - w[0].1)
            .unwrap_or(tile_extent);
        let visible_tiles = viewport_fit(viewport_w, tile_extent, tile_pitch);
        self.browser.last_film_page_step.set(visible_tiles);
        (visible_tiles, tile_pitch)
    }

    fn first_visible_film_position(&self) -> Option<usize> {
        let viewport = &self.browser.filmstrip;
        self.browser
            .bound_tiles()
            .into_iter()
            .filter_map(|item| {
                let tile = item.child()?;
                if !tile.is_mapped() || !tile.has_css_class("film-tile") {
                    return None;
                }
                let bounds = tile.compute_bounds(viewport)?;
                if bounds.x() + bounds.width() <= 0. || bounds.x() >= viewport.width() as f32 {
                    return None;
                }
                Some(item.position() as usize)
            })
            .min()
    }

    fn step_film_page(self: &Rc<Self>, down: bool, extend: bool) {
        let total = self.browser.film_items.n_items() as usize;
        if total == 0 {
            return;
        }
        let (step, tile_pitch) = self.measure_film_page_step();
        let current = self
            .browser
            .film_cursor
            .get()
            .map(|p| p as usize)
            .filter(|&p| p < total)
            .or_else(|| {
                let selected = self.browser.film_items.selection();
                if selected.is_empty() {
                    None
                } else {
                    Some((selected.minimum() as usize).min(total - 1))
                }
            })
            .or_else(|| {
                let active = self.active_film_source()?;
                self.browser
                    .state
                    .borrow()
                    .snapshot
                    .as_ref()?
                    .image_position(&active)
                    .map(|p| p as usize)
                    .filter(|&p| p < total)
            });
        let start = current.unwrap_or_else(|| {
            self.first_visible_film_position()
                .unwrap_or(0)
                .min(total - 1)
        });
        let Some(target) = page_jump_target(Some(start), total, step, down) else {
            return;
        };
        if current.is_some() && target == start {
            return;
        }
        if tile_pitch > 0. {
            let hadj = self.browser.filmstrip.hadjustment();
            let max = (hadj.upper() - hadj.page_size()).max(0.);
            let delta = (step as f64) * tile_pitch * if down { 1. } else { -1. };
            hadj.set_value((hadj.value() + delta).clamp(0., max));
        }
        let prev = self.browser.film_page_stepping.replace(true);
        if extend {
            let anchor = self
                .browser
                .film_page_anchor
                .get()
                .map(|a| (a as usize).min(total - 1))
                .unwrap_or(start);
            self.browser.film_page_anchor.set(Some(anchor as u32));
            let (range_start, range_len) = page_range_bounds(anchor, target);
            let selected = gtk::Bitset::new_range(range_start, range_len);
            let mask = gtk::Bitset::new_range(0, total as u32);
            self.browser.film_items.set_selection(&selected, &mask);
        } else {
            self.browser.film_page_anchor.set(Some(target as u32));
            self.browser.film_items.select_item(target as u32, true);
        }
        self.browser.film_cursor.set(Some(target as u32));
        self.browser.film_page_stepping.set(prev);
        if let Some(film) = self.browser.film_list.borrow().as_ref() {
            film.scroll_to(target as u32, gtk::ListScrollFlags::FOCUS, None);
        }
    }

    fn sync_film_model(&self) {
        if !self.browser.filmstrip.get_visible() || self.browser.film_items.model().is_some() {
            return;
        }
        let snapshot = self.browser.state.borrow().snapshot.clone();
        let Some(snapshot) = snapshot else { return };
        let model = IndexListModel::mapped(snapshot.image_indices.clone());
        let prev = self.browser.film_syncing.replace(true);
        self.browser.film_items.set_model(Some(&model));
        self.browser.film_syncing.set(prev);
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
        let (tile_size, pic_size) = if film {
            let (tile_w, tile_h, pic_w, pic_h) =
                filmstrip_tile_metrics(self.browser.filmstrip_height.get());
            ((tile_w, tile_h), (pic_w, pic_h))
        } else {
            let width = self.browser.zoom.get().grid_width() - 12;
            ((width, -1), (width - 16, (width - 16) * 2 / 3))
        };
        if picture.size_request() != pic_size {
            picture.set_size_request(pic_size.0, pic_size.1);
        }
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
                                if state.thumb_pending.contains_key(&entry.path) {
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
                    set_tooltip_if_changed(&warning, Some(warn_text));
                    warning.update_property(&[gtk::accessible::Property::Label(warn_text)]);
                }
            } else if warning.tooltip_text().is_some() {
                set_tooltip_if_changed(&warning, None);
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
            set_tooltip_if_changed(&tile, Some(&tooltip));
        }
    }
    /// Lightweight scroll-time texture bind: updates only the picture and non-measuring
    /// placeholder/warning overlays, avoiding label/tooltip/accessibility churn while scrolling.
    fn paint_tile_arrival(&self, item: &gtk::ListItem, entry: &Entry) {
        let Some(tile) = item.child() else { return };
        let Some(image) = tile.first_child().and_downcast::<gtk::Overlay>() else {
            return;
        };
        let Some(picture) = image.child().and_downcast::<gtk::Picture>() else {
            return;
        };
        let mut state = self.browser.state.borrow_mut();
        let has_texture = match state.cache.touch(entry, None).map(|t| &t.pixels) {
            Some(Ok((texture, _, _))) => {
                if picture
                    .paintable()
                    .as_ref()
                    .is_none_or(|current| current.as_ptr() != texture.as_ptr() as *mut _)
                {
                    picture.set_paintable(Some(texture));
                }
                true
            }
            _ => false,
        };
        if let Some(placeholder) = picture.next_sibling().and_downcast::<gtk::Image>() {
            let show_placeholder = !has_texture;
            if placeholder.is_visible() != show_placeholder {
                placeholder.set_visible(show_placeholder);
            }
        }
        if !has_texture {
            let unavailable = browser::image_candidate(entry)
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
            }
        } else if let Some(warning) = image.last_child().and_downcast::<gtk::Image>() {
            if warning.is_visible() {
                warning.set_visible(false);
            }
        }
    }

    fn paint_tiles(&self) {
        for item in self.browser.bound_tiles() {
            self.paint_tile(&item);
        }
    }
    fn browser_layout(self: &Rc<Self>) {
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
        let width = self.window.width();
        if width > 0
            && self.is_browser()
            && !self.browser.sidebar_entered.replace(true)
            && width <= 1024
        {
            self.toggle_browser_nav();
        }
        if self.browser.breadcrumbs.is_mapped()
            && self.browser.crumb_width.get() != self.browser.crumb_viewport.width()
        {
            self.refresh_breadcrumbs();
        }
        if self.browser.selection_tools.is_mapped()
            && self.browser.open_selection.label().as_deref() != Some("Open")
        {
            self.browser.open_selection.set_label("Open");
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
            let margin = (self.browser.scroll.width() - self.browser.rows.width()).max(0);
            if header.margin_end() != margin {
                header.set_margin_end(margin);
            }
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
        self.sync_grid_max_columns();
        self.schedule_browser_thumbnails();
    }

    fn sync_grid_max_columns(&self) {
        if self.browser.show.selected() != 0 {
            return;
        }
        let cell_pitch = (self.browser.zoom.get().grid_width() - 1).max(84);
        let viewport = self.browser.scroll.width();
        let available = if viewport > 0 {
            viewport
        } else {
            let win_w = self
                .window
                .width()
                .max(self.window.default_width())
                .max(1024);
            (win_w - 260).max(cell_pitch + 20)
        };
        // Keep max_columns matched to the visible viewport width because GTK4's
        // GtkGridView scales its live GtkListItem ring buffer directly with max_columns.
        let cols = ((available - 20).max(cell_pitch) / cell_pitch).clamp(1, 24) as u32;
        if self.browser.grid.max_columns() != cols {
            self.browser.grid.set_max_columns(cols);
        }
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
        if !self.is_browser() && !self.browser.filmstrip.is_mapped() {
            return;
        }
        if self.browser.partial_rows.get() || self.browser.thumb_frame_pending.get().is_some() {
            return;
        }
        let scrolling = self.is_browser() && self.browser.is_scrolling();
        if scrolling
            && !self
                .browser
                .scroll_state
                .should_schedule_now(Instant::now())
        {
            return;
        }
        let preview =
            if !scrolling && self.is_browser() && self.browser.metadata_preview.is_mapped() {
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
        let mut promote_serials = Vec::new();
        let mut mapped_tiles = 0usize;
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
            mapped_tiles += 1;
            let entry = item_index(item.item()).and_then(|at| state.visible.get(at).cloned());
            if let Some(entry) = entry {
                if tile.has_css_class("browser-tile") {
                    grid_positions.push((item.position() as usize, bounds.y()));
                }
                pinned.insert(entry.path.clone());
                if let Some((serial, _, speculative)) = state.thumb_pending.get_mut(&entry.path) {
                    if *speculative {
                        *speculative = false;
                        promote_serials.push(*serial);
                    }
                    continue;
                }
                if state.cache.get(&entry, None).is_none()
                    && !state
                        .failed
                        .lock()
                        .expect("preview failures")
                        .contains_key(&entry.path)
                    && !entry.directory
                    && browser::thumbnail_route(&entry.path).is_ok()
                {
                    // Prioritize tiles nearest the vertical viewport center so
                    // the focal band fills first during rapid scrolling.
                    let center_y = viewport.height() as f32 * 0.5;
                    let tile_center_y = bounds.y() + bounds.height() * 0.5;
                    let dist = (tile_center_y - center_y).abs().round() as u64;
                    let priority = (dist << 20) | (item.position() as u64 + 1);
                    candidates.push((priority, entry));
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
                && !state.thumb_pending.contains_key(&entry.path)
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
            state.prefetch_view = view;
            state.prefetch_failed.clear();
        }
        let lookahead: HashSet<PathBuf> = view
            .map(|(first, last, columns, forward)| {
                scroll_ring(first, last, columns, forward, state.visible.len())
                    .map(|at| state.visible[at].path.clone())
                    .collect()
            })
            .unwrap_or_default();
        if let Some(worker) = self.thumbnail_worker.borrow_mut().as_mut() {
            for serial in promote_serials {
                worker.promote_speculative(serial);
            }
        }
        if mapped_tiles > 0 {
            for (path, (_, cancel, speculative)) in &state.thumb_pending {
                let keep = if *speculative {
                    pinned.contains(path) || lookahead.contains(path)
                } else {
                    pinned.contains(path)
                };
                if !keep {
                    cancel.cancel();
                }
            }
            // Immediately evict cancelled offscreen jobs from the worker's pending
            // queue so new viewport tiles are never starved during rapid scrolling.
            let pruned = self
                .thumbnail_worker
                .borrow_mut()
                .as_mut()
                .map_or_else(Vec::new, tw::ThumbnailWorker::prune_cancelled);
            for req in pruned {
                state.thumb_pending.remove(&req.entry.path);
            }
        }
        for entry in tw::visible_candidates(candidates) {
            if !self
                .thumbnail_worker
                .borrow()
                .as_ref()
                .is_none_or(tw::ThumbnailWorker::can_start_visible)
            {
                break;
            }
            state.serial += 1;
            let serial = state.serial;
            let cancel = CancelToken::default();
            let request = tw::Request {
                serial,
                folder: state.published_folder_epoch,
                entry: entry.clone(),
                edge: None,
                speculative: false,
                cancel: cancel.clone(),
            };
            if !self.enqueue_thumbnail(request) {
                break;
            }
            state
                .thumb_pending
                .insert(entry.path.clone(), (serial, cancel, false));
        }
        drop(state);
        if !scrolling {
            self.update_preview_decode(preview.as_ref());
        }
        if !self
            .thumbnail_worker
            .borrow()
            .as_ref()
            .is_none_or(tw::ThumbnailWorker::can_speculate)
        {
            return;
        }
        let Some((first, last, columns, forward)) = view else {
            return;
        };
        let mut state = self.browser.state.borrow_mut();
        for at in scroll_ring(first, last, columns, forward, state.visible.len()) {
            if !self
                .thumbnail_worker
                .borrow()
                .as_ref()
                .is_none_or(tw::ThumbnailWorker::can_speculate)
            {
                break;
            }
            let entry = state.visible[at].clone();
            if entry.directory
                || pinned.contains(&entry.path)
                || state.prefetch_failed.contains(&entry.path)
                || state.thumb_pending.contains_key(&entry.path)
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
            let serial = state.serial;
            let cancel = CancelToken::default();
            if self.enqueue_thumbnail(tw::Request {
                serial,
                folder: state.published_folder_epoch,
                entry: entry.clone(),
                edge: None,
                cancel: cancel.clone(),
                speculative: true,
            }) {
                state
                    .thumb_pending
                    .insert(entry.path.clone(), (serial, cancel, true));
            }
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
            decode.deadline = None;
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
            && (state.thumb_pending.contains_key(&identity.0)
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
                decode.pixels = Some(((identity.0, thumb.stamp), pixels.clone()));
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
        let deadline = decode.since.map(|since| since + Duration::from_millis(45));
        decode.deadline = deadline.filter(|deadline| *deadline > Instant::now());
        if decode.deadline.is_some() {
            drop(decode);
            drop(state);
            self.schedule_pulse();
            return;
        }
        state.serial += 1;
        let cancel = CancelToken::default();
        if self.enqueue_thumbnail(tw::Request {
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
        let show_sel = self.is_browser() && !selected.is_empty();
        if !show_sel
            && gtk::prelude::GtkWindowExt::focus(&self.window)
                .is_some_and(|focus| focus.is_ancestor(bar))
        {
            self.browser.files_view().grab_focus();
        }
        self.browser.selection_revealer.set_visible(show_sel);
        self.browser.selection_revealer.set_reveal_child(show_sel);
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
                            .variants(entry)
                            .filter_map(|node| node.thumbnail.pixels.as_ref().ok())
                            .max_by_key(|(tex, _, _)| tex.width().max(tex.height()))
                    })
            });
        let has_texture = texture.is_some();
        self.browser
            .metadata_preview
            .set_paintable(texture.map(|(texture, _, _)| texture));
        let Some(entry) = entry else {
            set_tooltip_if_changed(&self.browser.metadata_preview, None);
            self.browser
                .preview_empty
                .set_text("Select an image to preview");
            self.browser.preview_empty.set_visible(true);
            return;
        };
        set_tooltip_if_changed(&self.browser.metadata_preview, Some(&entry.name));
        if has_texture {
            self.browser.preview_empty.set_visible(false);
            return;
        }
        let placeholder = if selected.len() > 1 {
            format!("{} items selected", selected.len())
        } else if entry.directory {
            "Folder".into()
        } else if decode.failed
            || state
                .failed
                .lock()
                .expect("preview failures")
                .contains_key(&entry.path)
            || browser::thumbnail_route(&entry.path).is_err()
        {
            "Preview unavailable".into()
        } else {
            "Preview loading…".into()
        };
        self.browser.preview_empty.set_text(&placeholder);
        self.browser.preview_empty.set_visible(true);
    }
    fn selected_browser_activation_index(&self) -> Option<u32> {
        let bits = self.browser.selection.selection();
        if bits.is_empty() {
            return None;
        }
        let total = self.browser.selection.n_items();
        if let Some(primary) = self.browser.primary.borrow().as_ref() {
            let pos = self
                .browser
                .state
                .borrow()
                .snapshot
                .as_ref()
                .and_then(|snapshot| snapshot.positions.get(primary).copied())
                .filter(|&at| at < total && bits.contains(at));
            if pos.is_some() {
                return pos;
            }
        }
        if let Some(cursor) = self
            .browser
            .browse_cursor
            .get()
            .filter(|&at| at < total && bits.contains(at))
        {
            return Some(cursor);
        }
        Some(bits.minimum()).filter(|&at| at < total)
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

    pub(super) fn seed_thumbnail_from_fit(
        &self,
        path: &std::path::Path,
        stamp: crate::worker::viewing::FileStamp,
        fit: &crate::canvas::DisplayFrame,
        source_dimensions: [u32; 2],
    ) {
        let (size, modified) = stamp.size_and_modified();
        let mut state = self.browser.state.borrow_mut();
        let entry = Entry {
            stamp: Some(stamp),
            path: path.to_path_buf(),
            name: path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            kind: path
                .extension()
                .map(|e| e.to_string_lossy().to_ascii_uppercase())
                .unwrap_or_default(),
            size,
            modified,
            directory: false,
        };
        if state.cache.get(&entry, None).is_some() {
            return;
        }
        let Some(thumb) = fit.downscale_box(256) else {
            return;
        };
        let texture: gdk::Texture = thumb.texture().upcast();
        let bytes = (texture.width().max(0) as usize)
            .saturating_mul(texture.height().max(0) as usize)
            .saturating_mul(4);
        state.cache.insert(Thumbnail {
            path: path.to_path_buf(),
            stamp: Some(stamp),
            size,
            modified,
            edge: None,
            bytes,
            pixels: Ok((texture, source_dimensions, String::new())),
        });
    }

    pub(super) fn warm_adjacent_photos(&self) {
        let page = self.active_page();
        let pending = self.replacement_edge.get();
        if !self.window.is_mapped()
            || match page {
                "editor" => pending.is_none() && !self.viewer.get(),
                "browser" => pending.is_none(),
                _ => true,
            }
        {
            return;
        }
        let generation = {
            let state = self.browser.state.borrow();
            let ready = state.published_generation == state.generation
                && (state.requested.is_none()
                    || state.snapshot.as_ref().is_some_and(|s| s.full_listing));
            if !ready {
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
        let zoomed = !tab.view.fit || tabs.active().is_some_and(|active| !active.view.fit);
        if self.viewer.get() && self.keep_view.get() && zoomed {
            return;
        }
        let key = (tab.id, generation, edge);
        if self.warmed_for.get() == Some(key) {
            return;
        }
        let Some(path) = &tab.source else { return };
        let forward = self.navigation_forward.get();
        let previous = self.browser.adjacent_path(path, !forward);
        let mut next = self.browser.adjacent_path(path, forward);
        let mut paths = Vec::with_capacity(3);
        for _ in 0..2 {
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
    pub(super) fn browser_responsive(&self) {
        let width = self.window.width();
        let wide = width >= 1600;
        let left = if wide {
            260
        } else if width <= 1024 {
            216
        } else {
            236
        };
        let previous = self.browser.navigation_default.replace(left);
        if self.browser.navigation_pane.position() == previous {
            self.browser.navigation_pane.set_position(left);
        }
        let sidebar_w = if self.browser.nav.is_visible() {
            self.browser.navigation_pane.position()
        } else {
            0
        };
        let stage_width = (width - sidebar_w).max(320);
        // Single native-explorer Browse bar never wraps vertically.
        self.browser
            .location_row
            .set_orientation(gtk::Orientation::Horizontal);
        if stage_width < 680 {
            self.browser.search.add_css_class("compact");
        } else {
            self.browser.search.remove_css_class("compact");
        }
        self.browser.sync_thumb_zoom(self.is_browser());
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
            let leaf = path_leaf_name(path);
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
            observe_layout(&labels, move |labels| {
                let cap = (labels.width() * 48 / 100).max(1);
                if leaf_cap.maximum_size() != cap {
                    leaf_cap.set_maximum_size(cap);
                    leaf_cap.set_tightening_threshold(cap);
                }
            });
            content.append(&labels);
            open.set_child(Some(&content));
            open.set_hexpand(true);
            let name = format!("Open {}", path.display());
            set_deferred_tooltip(&open, &name);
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
            set_deferred_tooltip(&remove, &remove_label);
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

fn filesystem_roots() -> Vec<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        let roots: Vec<PathBuf> = (b'A'..=b'Z')
            .map(|drive| PathBuf::from(format!("{}:\\", drive as char)))
            .filter(|root| root.exists())
            .collect();
        if !roots.is_empty() {
            return roots;
        }
        vec![PathBuf::from("C:\\")]
    }
    #[cfg(not(target_os = "windows"))]
    {
        vec![PathBuf::from("/")]
    }
}

fn app_state_dir() -> PathBuf {
    if let Some(path) = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
    {
        return path.join("visualysium");
    }
    #[cfg(unix)]
    {
        glib::home_dir().join(".local/state/visualysium")
    }
    #[cfg(not(unix))]
    {
        glib::user_data_dir().join("visualysium")
    }
}

fn recent_locations_file() -> PathBuf {
    app_state_dir().join("recent_locations.json")
}

fn pinned_favorites_file() -> PathBuf {
    app_state_dir().join("favorites.json")
}

fn load_recent_locations(file: &std::path::Path) -> Vec<PathBuf> {
    load_locations(file, false)
}

fn load_locations(file: &std::path::Path, favorites: bool) -> Vec<PathBuf> {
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
                let keep = favorites
                    || match path.metadata() {
                        Ok(metadata) => metadata.is_dir() || metadata.is_file(),
                        Err(error) => error.kind() != std::io::ErrorKind::NotFound,
                    };
                if keep && (favorites || paths.len() < 8) && !paths.contains(&path) {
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
    #[ignore = "requires an isolated GTK display and XDG directories"]
    fn context_menu_native_smoke() {
        fn until(label: &str, ready: impl Fn() -> bool) {
            let start = Instant::now();
            while !ready() {
                assert!(
                    start.elapsed() < Duration::from_secs(10),
                    "timed out waiting for {label}"
                );
                glib::MainContext::default().iteration(false);
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        adw::init().unwrap();
        let app = crate::app::application();
        app.register(None::<&gio::Cancellable>).unwrap();
        let ui = build_workspace(&app, None);
        assert!(!ui.context_menu.is_open());
        ui.window.present();
        let dir = std::env::temp_dir().join(format!("visualysium-menu-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../visualysium-formats/tests/data/common-raster/rgba16.png");
        for name in ["a.png", "b.png", "c.png"] {
            std::fs::copy(&fixture, dir.join(name)).unwrap();
        }
        ui.open_folder(dir.clone());
        let b = &ui.browser;
        let tile = |at, film| {
            b.bound_tiles()
                .into_iter()
                .find(|i| {
                    i.position() == at
                        && i.child().is_some_and(|w| {
                            w.is_mapped() && w.width() > 0 && w.has_css_class("film-tile") == film
                        })
                })
                .and_then(|i| i.child())
        };
        let request = |at, film| {
            until("allocated thumbnail", || tile(at, film).is_some());
            let child = tile(at, film).unwrap();
            let root = if film { &b.filmstrip } else { &b.scroll };
            let rect = child.compute_bounds(root).unwrap();
            let xy = (
                (rect.x() + rect.width() / 2.) as f64,
                (rect.y() + rect.height() / 2.) as f64,
            );
            assert!(ui.browser_context_request(root.upcast_ref(), Some(xy)));
            assert!(ui.context_menu.is_open());
        };
        until("folder", || b.selection.n_items() == 3);
        b.selection.select_range(0, 2, true);
        b.page_anchor.set(Some(0));
        let before = b.selected();
        request(1, false);
        assert_eq!(b.selected(), before);
        assert_eq!(b.page_anchor.get(), Some(0));
        let action = |name| ui.window.lookup_action(name).unwrap();
        assert!(action("compare-selected").is_enabled());
        ui.context_menu.clear();
        request(2, false);
        assert_eq!(b.selected(), [dir.join("c.png")]);
        until("rename", || action("rename-file").is_enabled());
        action("rename-file").activate(None);
        ui.context_menu.clear();
        let prompt = |name: &str| {
            gtk::Window::list_toplevels()
                .into_iter()
                .find(|w| w.widget_name() == name && w.is_visible())
                .unwrap()
                .downcast::<adw::MessageDialog>()
                .unwrap()
        };
        let rename = prompt("rename-prompt");
        let entry = rename
            .extra_child()
            .unwrap()
            .downcast::<gtk::Entry>()
            .unwrap();
        assert_eq!(entry.selection_bounds(), Some((0, 1)));
        entry.set_text("renamed.png");
        rename.response("rename");
        rename.close();
        until("rename closed", || !rename.is_visible());
        until("renamed selection", || {
            b.selected() == [dir.join("renamed.png")]
        });
        request(2, false);
        until("copy ready", || action("copy-image").is_enabled());
        action("copy-image").activate(None);
        ui.context_menu.clear();
        until("clipboard", || {
            ui.window
                .clipboard()
                .formats()
                .contains_type(gdk::Texture::static_type())
        });
        request(2, false);
        until("trash", || action("trash-file").is_enabled());
        action("trash-file").activate(None);
        ui.context_menu.clear();
        let trash = prompt("trash-prompt");
        assert_eq!(trash.default_response().as_deref(), Some("cancel"));
        trash.response("cancel");
        trash.close();
        until("trash closed", || !trash.is_visible());
        assert!(dir.join("renamed.png").is_file());
        let paths = vec![
            dir.join("a.png"),
            dir.join("b.png"),
            dir.join("renamed.png"),
        ];
        b.filmstrip_requested.set(true);
        ui.compare_paths(paths.clone(), "browser");
        until("comparison filmstrip", || {
            ui.film_selected_paths().len() == 3
        });
        let selected = ui.film_selected_paths();
        request(1, true);
        assert!(tile(1, true).unwrap().has_css_class("context-focus"));
        assert_eq!(ui.film_selected_paths(), selected);
        assert_eq!(ui.comparison_member_paths(), paths);
        assert!(ui.is_compare());
        ui.context_menu.clear();
        assert!(!tile(1, true).unwrap().has_css_class("context-focus"));
        assert!(ui.show_pane_menu(1, None));
        until("pane command ready", || action("remove-pane").is_enabled());
        action("remove-pane").activate(None);
        ui.context_menu.clear();
        assert_eq!(
            ui.comparison_member_paths(),
            [paths[0].clone(), paths[2].clone()]
        );
        ui.set_mode("browser");
        request(0, false);
        assert!(!action("rename-file").is_enabled());
        assert!(!action("trash-file").is_enabled());
        ui.context_menu.clear();

        let batch_dir = dir.join("batch");
        std::fs::create_dir(&batch_dir).unwrap();
        let batch = ["first.png", "second.png", "third.png"].map(|name| batch_dir.join(name));
        for path in &batch {
            std::fs::copy(&fixture, path).unwrap();
        }
        let data_home = PathBuf::from(std::env::var_os("XDG_DATA_HOME").unwrap());
        assert!(data_home.starts_with(std::env::temp_dir()));
        ui.open_folder(batch_dir);
        until("batch file identities", || {
            b.listing_identity(&batch).1.iter().all(Option::is_some)
        });
        b.selection.select_range(0, 3, true);
        assert_eq!(b.selected(), batch);
        request(1, false);
        until("batch Trash", || action("trash-file").is_enabled());
        action("trash-file").activate(None);
        ui.context_menu.clear();
        std::fs::write(&batch[1], b"changed").unwrap();
        prompt("trash-prompt").response("trash");
        until("survivors selected", || b.selected() == batch[1..]);
        let summary = prompt("trash-failure");
        assert!(summary.body().contains("1 failed, 1 unattempted"));
        assert!(!batch[0].exists());
        assert_eq!(std::fs::read(&batch[1]).unwrap(), b"changed");
        assert!(batch[2].is_file());
        summary.response("retry");
        let retry = prompt("trash-prompt");
        assert_eq!(retry.body(), "second.png\nthird.png");
        retry.response("cancel");
        ui.window.close();
        std::fs::remove_dir_all(dir).unwrap();
    }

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
    fn strip_verbatim_prefix_and_leaf_name_handle_roots() {
        assert_eq!(strip_verbatim_prefix(r"\\?\C:\Photos"), r"C:\Photos");
        assert_eq!(
            strip_verbatim_prefix(r"\\?\UNC\nas\photos"),
            r"\\nas\photos"
        );
        assert_eq!(strip_verbatim_prefix("/home/photos"), "/home/photos");
        assert_eq!(path_leaf_name(std::path::Path::new("/")), "/");
        assert_eq!(
            path_leaf_name(std::path::Path::new("/home/photos")),
            "photos"
        );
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
    fn view_switch_destination_toggles_grid_and_last_list_mode() {
        assert_eq!(view_switch_destination(0, 1).0, 1);
        assert_eq!(view_switch_destination(0, 2).0, 2);
        assert_eq!(view_switch_destination(0, 0).0, 1);
        assert_eq!(view_switch_destination(1, 1).0, 0);
        assert_eq!(view_switch_destination(2, 2).0, 0);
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
            &[
                first.clone(),
                missing.clone(),
                second.clone(),
                first.clone()
            ]
        ));
        assert_eq!(
            load_locations(&file, true),
            [first.clone(), missing, second.clone()]
        );
        assert_eq!(load_recent_locations(&file), [first, second]);
        std::fs::write(&file, "{\"version\": 9, \"locations\": []}").unwrap();
        assert!(load_recent_locations(&file).is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn thumbnail_completion_survives_view_churn_but_not_identity_changes() {
        let entry = std::sync::Arc::new(Entry {
            stamp: None,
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
            image_indices: std::sync::Arc::new(vec![0]),
            kinds: vec![],
            total_bytes: 10,
            full_listing: true,
            enriched: true,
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
        assert!(state.accepts_thumbnail(&request, None));
        state.generation += 1;
        state.visible = Default::default();
        assert!(state.accepts_thumbnail(&request, None));
        state.published_folder_epoch += 1;
        assert!(!state.accepts_thumbnail(&request, None));
        request.folder = state.published_folder_epoch;
        request.entry = std::sync::Arc::new(Entry {
            size: 11,
            ..(*entry).clone()
        });
        assert!(
            !state.accepts_thumbnail(&request, None),
            "changed file facts reject old pixels"
        );
        request.entry = entry;
        request.cancel.cancel();
        assert!(
            !state.accepts_thumbnail(&request, None),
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
            image_indices: Default::default(),
            kinds: Vec::new(),
            total_bytes: 0,
            full_listing: true,
            enriched: true,
        });
        retry.at = 0;
        for _ in 0..=260 {
            if retry.advance(&mut retired) {
                break;
            }
        }
        assert_eq!(children.n_items(), 0);
    }
    #[cfg(unix)]
    #[test]
    fn refresh_drops_same_size_same_mtime_replacement_thumbnails_and_preview() {
        let dir = std::env::temp_dir().join(glib::uuid_string_random().as_str());
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("photo.png");
        let other = dir.join("replacement");
        std::fs::write(&path, b"first").unwrap();
        let list = || {
            std::sync::Arc::new(
                browser::list(&dir, &CancelToken::default())
                    .unwrap()
                    .pop()
                    .unwrap(),
            )
        };
        let original = list();
        let mut state = Folder::default();
        for edge in [None, Some(512)] {
            state.cache.insert(Thumbnail {
                path: path.clone(),
                stamp: original.stamp,
                size: original.size,
                modified: original.modified,
                edge,
                bytes: 0,
                pixels: Err("cached".into()),
            });
        }
        std::fs::write(&other, b"other").unwrap();
        std::fs::File::open(&other)
            .unwrap()
            .set_modified(original.modified.unwrap())
            .unwrap();
        std::fs::rename(&other, &path).unwrap();
        let refreshed = list();
        assert_eq!(
            (original.size, original.modified),
            (refreshed.size, refreshed.modified)
        );
        assert_ne!(signature(&original), signature(&refreshed));
        assert!(state.cache.get(&refreshed, None).is_none());
        assert_eq!(state.cache.variants(&refreshed).count(), 0);
        state.retain_thumbnails(std::slice::from_ref(&refreshed), &dir);
        assert!(state.cache.paths.is_empty());
        state.entries = std::sync::Arc::new(vec![refreshed]);
        let stale = tw::Request {
            serial: 1,
            folder: state.published_folder_epoch,
            entry: original.clone(),
            edge: None,
            speculative: false,
            cancel: CancelToken::default(),
        };
        assert!(!state.accepts_thumbnail(&stale, original.stamp));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn refresh_reuses_identity_and_invalidates_changes_vanished_files_and_folders() {
        let entry = |path: &str, size, modified| Entry {
            stamp: None,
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
                stamp: e.stamp,
                size: e.size,
                modified: e.modified,
                edge: None,
                bytes: 0,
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
            stamp: None,
            path: format!("{index}.jpg").into(),
            name: format!("{index}.jpg"),
            kind: "JPG".into(),
            directory: false,
            size: 1,
            modified: None,
        };
        let thumb = |index, edge| Thumbnail {
            path: entry(index).path,
            stamp: None,
            size: 1,
            modified: None,
            edge,
            bytes: 0,
            pixels: Err("no texture required".into()),
        };
        for index in 0..RAM_THUMB_MAX_SLOTS {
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
    fn browse_arrow_pace_frames_held_keys_live_without_starving() {
        let mut pace = BrowseArrowPace::default();
        let t0 = Instant::now();
        assert!(
            pace.press(gdk::Key::Right, t0),
            "first press steps immediately"
        );
        assert!(
            !pace.press(gdk::Key::Right, t0 + Duration::from_millis(20)),
            "fast OS key-repeat within interval is paced"
        );
        assert!(
            pace.press(gdk::Key::Right, t0 + BROWSE_HOLD_INTERVAL),
            "held repeat steps cleanly once frame interval elapses"
        );
        // X11 synthetic release+press pair inside the hold window stays paced.
        pace.release(
            gdk::Key::Right,
            t0 + BROWSE_HOLD_INTERVAL + Duration::from_millis(10),
        );
        assert!(
            !pace.press(
                gdk::Key::Right,
                t0 + BROWSE_HOLD_INTERVAL + Duration::from_millis(11)
            ),
            "synthetic X11 repeat release/press does not bypass pacing"
        );
        // Switching direction steps immediately.
        assert!(
            pace.press(
                gdk::Key::Left,
                t0 + BROWSE_HOLD_INTERVAL + Duration::from_millis(15)
            ),
            "new direction steps immediately"
        );
        pace.clear();
        assert!(pace.press(
            gdk::Key::Left,
            t0 + BROWSE_HOLD_INTERVAL + Duration::from_millis(16)
        ));
    }

    #[test]
    fn filmstrip_wheel_target_maps_vertical_detents_and_clamps() {
        // Forward convention: wheel down (dy > 0) scrolls right; wheel up (dy < 0) scrolls left.
        assert_eq!(
            filmstrip_wheel_target(100., 1000., 400., 1., 112., true),
            212.
        );
        assert_eq!(
            filmstrip_wheel_target(100., 1000., 400., -1., 112., true),
            0.
        );
        assert_eq!(
            filmstrip_wheel_target(550., 1000., 400., 1., 112., true),
            600.
        );
        // Smooth pixel scroll applies logical pixels directly without pitch multiplication.
        assert_eq!(
            filmstrip_wheel_target(100., 1000., 400., 24., 112., false),
            124.
        );
        // No overflow clamps cleanly to 0.
        assert_eq!(filmstrip_wheel_target(0., 300., 400., 1., 112., true), 0.);
    }

    #[test]
    fn viewport_fit_and_page_jump_match_grid_list_details_and_filmstrip() {
        // Worked desktop examples from Cycle 11 spec:
        assert_eq!(viewport_fit(576., 128., 128.) * 7, 28); // Grid 7x4
        assert_eq!(viewport_fit(600., 30., 30.), 20); // List
        assert_eq!(viewport_fit(572., 30., 30.), 19); // Details (header excluded)
        assert_eq!(viewport_fit(840., 106., 112.), 7); // Filmstrip (106 tile + 6 gap)
                                                       // Degenerate dimensions never divide by zero and always step at least 1.
        assert_eq!(viewport_fit(0., 30., 30.), 1);
        assert_eq!(viewport_fit(600., 30., 0.), 1);
        assert_eq!(viewport_fit(20., 30., 30.), 1);

        // Signed clamped jumps without wrapping.
        assert_eq!(page_jump_target(None, 0, 20, true), None);
        assert_eq!(page_jump_target(Some(0), 50, 20, true), Some(20));
        assert_eq!(page_jump_target(Some(45), 50, 20, true), Some(49));
        assert_eq!(page_jump_target(Some(10), 50, 20, false), Some(0));
        assert_eq!(page_range_bounds(20, 5), (5, 16));
        assert_eq!(page_range_bounds(5, 20), (5, 16));

        // Page_Down / Page_Up obey the same BrowseArrowPace hold gate & synthetic repeat filter.
        let mut pace = BrowseArrowPace::default();
        let t0 = Instant::now();
        assert!(pace.press(gdk::Key::Page_Down, t0));
        assert!(!pace.press(gdk::Key::Page_Down, t0 + Duration::from_millis(20)));
        assert!(pace.press(gdk::Key::Page_Down, t0 + BROWSE_HOLD_INTERVAL));
        pace.release(
            gdk::Key::Page_Down,
            t0 + BROWSE_HOLD_INTERVAL + Duration::from_millis(5),
        );
        assert!(!pace.press(
            gdk::Key::Page_Down,
            t0 + BROWSE_HOLD_INTERVAL + Duration::from_millis(6)
        ));
        assert!(pace.press(
            gdk::Key::Page_Up,
            t0 + BROWSE_HOLD_INTERVAL + Duration::from_millis(8)
        ));
    }

    #[test]
    fn already_top_recent_location_needs_no_update() {
        let folder = std::env::current_dir().unwrap().canonicalize().unwrap();
        assert_eq!(next_recent_location(&folder, Some(&folder)), None);
        assert_eq!(next_recent_location(&folder.join("."), Some(&folder)), None);
        assert_eq!(next_recent_location(&folder, None), Some(folder));
    }

    #[test]
    fn prefetch_ring_is_directional_with_four_rows_ahead_and_one_behind() {
        assert_eq!(
            scroll_ring(9, 14, 3, true, 30).collect::<Vec<_>>(),
            [15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 8, 7, 6]
        );
        assert_eq!(
            scroll_ring(12, 17, 3, false, 30).collect::<Vec<_>>(),
            [11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1, 0, 18, 19, 20]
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

    #[test]
    fn index_list_model_and_unknown_size_thumbnail_handoff() {
        let model = IndexListModel::contiguous(77_567);
        assert_eq!(model.n_items(), 77_567);
        assert_eq!(model.value_at(0), Some(0));
        assert_eq!(model.value_at(77_566), Some(77_566));
        assert_eq!(model.value_at(77_567), None);
        let held = model.item(12_345).expect("live item");
        let same = model.item(12_345).expect("same live item");
        assert_eq!(
            held, same,
            "live item(pos) must preserve GObject pointer identity"
        );
        assert_eq!(item_index(Some(held)), Some(12_345));

        let changes = Rc::new(Cell::new((0u32, 0u32, 0u32)));
        let changes_ref = changes.clone();
        model.connect_items_changed(move |_, pos, removed, added| {
            changes_ref.set((pos, removed, added));
        });
        model.set_mapped(std::sync::Arc::new(vec![2, 5, 9]));
        assert_eq!(changes.get(), (0, 77_567, 3));
        assert_eq!(model.n_items(), 3);
        assert_eq!(item_index(model.item(0)), Some(2));
        assert_eq!(item_index(model.item(2)), Some(9));
        assert!(model.item(3).is_none());

        // UNKNOWN_SIZE thumbnail decoded during readdir-first Partial survives
        // enrichment seamlessly when observed metadata matches the enriched Entry,
        // and still rejects a modified file.
        let stamp = FileStamp::read(&std::env::current_exe().unwrap()).unwrap();
        let (size, mtime) = stamp.size_and_modified();
        let partial_entry = std::sync::Arc::new(Entry {
            stamp: None,
            path: "a.jpg".into(),
            name: "a.jpg".into(),
            kind: "JPG".into(),
            directory: false,
            size: browser::UNKNOWN_SIZE,
            modified: None,
        });
        let enriched_entry = std::sync::Arc::new(Entry {
            stamp: Some(stamp),
            size,
            modified: mtime,
            ..(*partial_entry).clone()
        });
        let changed_entry = std::sync::Arc::new(Entry {
            size: 8192,
            modified: mtime,
            ..(*partial_entry).clone()
        });
        let mut state = Folder {
            published_folder_epoch: 1,
            entries: std::sync::Arc::new(vec![enriched_entry.clone()]),
            ..Default::default()
        };
        let req = tw::Request {
            serial: 1,
            folder: 1,
            entry: partial_entry.clone(),
            edge: None,
            speculative: false,
            cancel: CancelToken::default(),
        };
        assert!(state.accepts_thumbnail(&req, Some(stamp)));
        state.entries = std::sync::Arc::new(vec![changed_entry.clone()]);
        assert!(!state.accepts_thumbnail(&req, Some(stamp)));
        state.cache.insert(Thumbnail {
            path: partial_entry.path.clone(),
            stamp: Some(stamp),
            size,
            modified: mtime,
            edge: None,
            bytes: 0,
            pixels: Err("synthetic".into()),
        });
        assert!(state.cache.get(&partial_entry, None).is_some());
        assert!(state.cache.get(&enriched_entry, None).is_some());
        assert!(state.cache.get(&changed_entry, None).is_none());
    }

    #[test]
    fn ram_thumbnail_cache_respects_byte_budget_and_scroll_throttle() {
        let mut cache = ThumbnailCache::default();
        let entry = |i: usize| Entry {
            stamp: None,
            path: format!("{i}.jpg").into(),
            name: format!("{i}.jpg"),
            kind: "JPG".into(),
            directory: false,
            size: 1,
            modified: None,
        };
        let chunk = 64 << 20;
        for i in 0..5 {
            cache.insert(Thumbnail {
                path: entry(i).path,
                stamp: None,
                size: 1,
                modified: None,
                edge: None,
                bytes: chunk,
                pixels: Err("byte budget".into()),
            });
        }
        assert!(cache.total_bytes <= RAM_THUMB_MAX_BYTES);
        assert!(cache.get(&entry(0), None).is_none());
        assert!(cache.get(&entry(4), None).is_some());

        let scroll = ScrollState::default();
        let t0 = Instant::now();
        assert!(scroll.should_schedule_now(t0));
        assert!(!scroll.should_schedule_now(t0 + Duration::from_millis(SCROLL_SCHEDULE_MIN_MS - 1)));
        assert!(scroll.should_schedule_now(t0 + Duration::from_millis(SCROLL_SCHEDULE_MIN_MS)));
    }
}
