use super::*;
use crate::browser::{self, Entry, Sort};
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
}
#[derive(Default)]
struct Folder {
    path: Option<PathBuf>,
    requested: Option<PathBuf>,
    entries: std::sync::Arc<Vec<std::sync::Arc<Entry>>>,
    visible: std::sync::Arc<Vec<std::sync::Arc<Entry>>>,
    snapshot: Option<std::sync::Arc<bw::Snapshot>>,
    folder_epoch: u64,
    published_generation: u64,
    published_folder_epoch: u64,
    interaction: u64,
    serial: u64,
    last_interaction: Option<Instant>,
    viewport: [i32; 4],
    failed: bw::Failures,
    generation: u64,
    thumb_generation: u64,
    cancel: CancelToken,
    thumb_cancel: CancelToken,
    thumb_pending: HashSet<PathBuf>,
    cache: VecDeque<Thumbnail>,
    message: String,
}
impl Folder {
    #[cfg(test)]
    fn retain_thumbnails(&mut self, entries: &[std::sync::Arc<Entry>], changed_folder: bool) {
        self.cache.retain(|thumbnail| {
            !changed_folder
                && entries.iter().any(|entry| {
                    entry.path == thumbnail.path
                        && entry.size == thumbnail.size
                        && entry.modified == thumbnail.modified
                })
        });
    }

    fn accepts_thumbnail(&self, request: &tw::Request) -> bool {
        request.folder == self.folder_epoch
            && request.view == self.generation
            && request.interaction == self.interaction
            && request.cancel.check().is_ok()
            && self
                .snapshot
                .as_ref()
                .and_then(|s| s.positions.get(&request.entry.path))
                .and_then(|at| self.visible.get(*at as usize))
                .is_some_and(|e| {
                    !e.directory
                        && e.size == request.entry.size
                        && e.modified == request.entry.modified
                })
    }

    fn accepts(&self, generation: u64) -> bool {
        self.generation == generation && self.cancel.check().is_ok()
    }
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
    kinds: gtk::StringList,
    at: usize,
    kind_at: usize,
    selection_epoch: u64,
    selected: gtk::Bitset,
    selection_source: Option<std::sync::Arc<bw::Snapshot>>,
    selected_at: usize,
    bits: gtk::Bitset,
}
pub(super) struct Browser {
    pub root: gtk::Box,
    pub location: gtk::Entry,
    pub grid: gtk::GridView,
    rows: gtk::ListView,
    show: gtk::SingleSelection,
    details_header: gtk::Box,
    menus: [gtk::MenuButton; 3],
    pub selection: gtk::MultiSelection,
    pub filmstrip: gtk::ScrolledWindow,
    film_selection: gtk::MultiSelection,
    grid_thumbnails: gtk::CheckButton,
    preview_pane: gtk::Paned,
    preview_allocation: Cell<(i32, i32, i32)>,
    preview_user_size: Cell<bool>,
    compact: Cell<bool>,
    staging: RefCell<Option<Staging>>,
    retired: RefCell<VecDeque<gtk::StringList>>,
    retired_directories: RefCell<VecDeque<glib::BoxedAnyObject>>,
    selection_epoch: Cell<u64>,
    search: gtk::SearchEntry,
    types: gtk::SingleSelection,
    sort: gtk::SingleSelection,
    descending: gtk::ToggleButton,
    size: gtk::Scale,
    nav: gtk::Revealer,
    navigation_pane: gtk::Paned,
    navigation_default: Cell<i32>,
    metadata: gtk::Label,
    metadata_name: gtk::Label,
    location_row: gtk::Box,
    view_tools: gtk::Box,
    metadata_preview: gtk::Picture,
    selection_count: gtk::Label,
    scroll: gtk::ScrolledWindow,
    empty: gtk::Label,
    roots: gio::ListStore,
    tree_scroll: gtk::ScrolledWindow,
    tree_selection: gtk::SingleSelection,
    current_folder: gtk::Label,
    current_root: Cell<bool>,
    pub welcome_recents: gtk::Box,
    recents: RefCell<Vec<PathBuf>>,
    state: RefCell<Folder>,
    tiles: RefCell<Vec<glib::WeakRef<gtk::ListItem>>>,
    tree_requests: RefCell<HashMap<u64, glib::BoxedAnyObject>>,
    tree_serial: Cell<u64>,
    tree_staging: RefCell<Option<TreeStaging>>,
    changing: Cell<bool>,
    pub filmstrip_requested: Cell<bool>,
    pub filmstrip_touched: Cell<bool>,
}

fn option_list(model: &gtk::SingleSelection, label: &str) -> gtk::ListView {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, object| {
        let item = object.downcast_ref::<gtk::ListItem>().expect("menu item");
        let label = gtk::Label::new(None);
        label.set_xalign(0.);
        item.set_child(Some(&label));
    });
    factory.connect_bind(|_, object| {
        let item = object.downcast_ref::<gtk::ListItem>().expect("menu item");
        if let (Some(label), Some(value)) = (
            item.child().and_downcast::<gtk::Label>(),
            item.item().and_downcast::<gtk::StringObject>(),
        ) {
            label.set_label(&value.string());
        }
    });
    let list = gtk::ListView::new(Some(model.clone()), Some(factory));
    list.set_single_click_activate(true);
    list.add_css_class("browser-menu-options");
    list.update_property(&[gtk::accessible::Property::Label(label)]);
    list
}

fn browser_menu(label: &str, content: &impl IsA<gtk::Widget>) -> gtk::MenuButton {
    let button = gtk::MenuButton::builder().label(label).build();
    let popover = gtk::Popover::new();
    popover.set_autohide(false);
    popover.set_halign(gtk::Align::End);
    popover.set_child(Some(content));
    button.set_popover(Some(&popover));
    button
}

fn detail_labels(container: &gtk::Box, names: [&str; 3]) -> [gtk::Label; 3] {
    std::array::from_fn(|i| {
        let label = gtk::Label::new(Some(names[i]));
        let chars = [9, 11, 17][i];
        label.set_width_chars(chars);
        label.set_max_width_chars(chars);
        label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        label.set_xalign(if i == 1 { 1. } else { 0. });
        container.append(&label);
        label
    })
}

impl Browser {
    pub fn new() -> Self {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let location_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        location_row.add_css_class("browser-location");
        for (id, icon, tip) in [
            (
                "browser-nav",
                "sidebar-show-symbolic",
                "Show / hide folders",
            ),
            ("folder-up", "go-up-symbolic", "Parent folder"),
            ("folder-refresh", "view-refresh-symbolic", "Refresh folder"),
        ] {
            let b = gtk::Button::from_icon_name(icon);
            b.set_action_name(Some(&format!("win.{id}")));
            b.set_tooltip_text(Some(tip));
            location_row.append(&b);
        }
        let location = gtk::Entry::new();
        location.set_hexpand(true);
        location.set_placeholder_text(Some("Open Folder or enter a local path"));
        location.update_property(&[gtk::accessible::Property::Label("Folder location")]);
        location.set_widget_name("browser-location");
        location_row.append(&location);
        root.append(&location_row);
        let tools = gtk::Box::new(gtk::Orientation::Vertical, 8);
        tools.add_css_class("browser-tools");
        let search = gtk::SearchEntry::new();
        search.set_hexpand(true);
        search.set_placeholder_text(Some("Filter filenames"));
        search.update_property(&[gtk::accessible::Property::Label("Filter filenames")]);
        search.set_width_request(180);
        location_row.append(&search);
        let sort = gtk::SingleSelection::new(Some(gtk::StringList::new(&[
            "Name", "Size", "Type", "Modified",
        ])));
        let sort_list = option_list(&sort, "Sort files");
        let sort_tools = gtk::Box::new(gtk::Orientation::Vertical, 6);
        sort_tools.add_css_class("browser-tools");
        sort_tools.append(&sort_list);
        let descending = gtk::ToggleButton::with_label("Descending");
        sort_tools.append(&descending);
        let sort_menu = browser_menu("Sort By", &sort_tools);
        sort_menu.set_widget_name("browser-sort-menu");
        let types = gtk::SingleSelection::new(Some(gtk::StringList::new(&["All types"])));
        let type_list = option_list(&types, "File types");
        let type_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .max_content_height(300)
            .child(&type_list)
            .build();
        type_scroll.add_css_class("browser-tools");
        let types_menu = browser_menu("Types", &type_scroll);
        types_menu.set_widget_name("browser-types-menu");
        let show =
            gtk::SingleSelection::new(Some(gtk::StringList::new(&["Grid", "List", "Details"])));
        let show_list = option_list(&show, "File layout");
        tools.append(&show_list);
        let size = gtk::Scale::with_range(gtk::Orientation::Horizontal, 96., 320., 16.);
        size.set_value(144.);
        size.set_width_request(100);
        size.set_draw_value(false);
        size.set_tooltip_text(Some("Thumbnail width · 96–320 pixels"));
        size.update_property(&[gtk::accessible::Property::Label("Thumbnail size")]);
        tools.append(&size);
        let grid_thumbnails = gtk::CheckButton::with_label("Grid thumbnails");
        grid_thumbnails.set_active(true);
        grid_thumbnails.set_widget_name("browser-grid-thumbnails");
        tools.append(&grid_thumbnails);
        let show_menu = browser_menu("Show", &tools);
        show_menu.set_widget_name("browser-show-menu");
        let menus = [sort_menu, types_menu, show_menu];
        for (button, list) in menus.iter().zip([sort_list, type_list, show_list]) {
            let focus = list.downgrade();
            button.popover().expect("Browser menu").connect_map(move |_| {
                if let Some(list) = focus.upgrade() {
                    list.child_focus(gtk::DirectionType::TabForward);
                }
            });
            let menu = button.downgrade();
            list.connect_activate(move |list, at| {
                if let Some(model) = list.model().and_downcast::<gtk::SingleSelection>() {
                    model.set_selected(at);
                }
                if let Some(menu) = menu.upgrade() {
                    menu.popdown();
                    menu.grab_focus();
                }
            });
            location_row.append(button);
        }
        let main = gtk::Paned::new(gtk::Orientation::Horizontal);
        main.set_resize_start_child(false);
        main.set_resize_end_child(true);
        main.set_shrink_start_child(true);
        main.set_shrink_end_child(true);
        main.set_position(280);
        main.set_vexpand(true);
        let nav = gtk::Revealer::new();
        nav.set_reveal_child(true);
        let nav_content = gtk::Box::new(gtk::Orientation::Vertical, 6);
        nav_content.add_css_class("browser-navigation");
        nav_content.set_width_request(0);
        nav.set_hexpand(false);
        let label = gtk::Label::new(Some("Folders"));
        label.add_css_class("heading");
        label.set_xalign(0.);
        nav_content.append(&label);
        let current_folder = gtk::Label::new(None);
        current_folder.set_xalign(0.);
        current_folder.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        current_folder.set_width_chars(1);
        current_folder.set_widget_name("browser-current-folder");
        current_folder.add_css_class("muted");
        nav_content.append(&current_folder);
        let tree_scroll = gtk::ScrolledWindow::builder()
            .vexpand(true)
            .hscrollbar_policy(gtk::PolicyType::Automatic)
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
        let empty = gtk::Label::new(Some("Open a folder to browse your photographs."));
        empty.set_wrap(true);
        empty.add_css_class("browser-state");
        center.append(&empty);
        let details_header = gtk::Box::new(gtk::Orientation::Horizontal, 14);
        details_header.add_css_class("browser-details-header");
        details_header.set_visible(false);
        let name = gtk::Label::new(Some("Name"));
        name.set_hexpand(true);
        name.set_xalign(0.);
        details_header.append(&name);
        detail_labels(&details_header, ["Type", "Size", "Modified"]);
        center.append(&details_header);
        let grid_overlay = gtk::Overlay::new();
        grid_overlay.set_child(Some(&scroll));
        center.append(&grid_overlay);
        grid.add_css_class("photo-grid");
        let selection_tools = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        selection_tools.add_css_class("selection-bar");
        selection_tools.set_widget_name("browser-selection-actions");
        selection_tools.set_halign(gtk::Align::Fill);
        selection_tools.set_valign(gtk::Align::End);

        let selection_count = gtk::Label::new(None);
        selection_tools.append(&selection_count);
        for (id, label) in [
            ("open-selected", "Open selected"),
            ("compare-selected", "Compare (P)"),
        ] {
            let b = gtk::Button::with_label(label);
            b.set_action_name(Some(&format!("win.{id}")));
            b.set_tooltip_text(Some(if id == "compare-selected" {
                "Select 2–4 files to compare"
            } else {
                "Open selected files in document tabs"
            }));
            selection_tools.append(&b);
        }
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
        let metadata_content = gtk::Box::new(gtk::Orientation::Vertical, 6);
        metadata_content.add_css_class("browser-preview");
        metadata_content.append(&super::inspector::heading("Selected preview"));
        let metadata_preview = gtk::Picture::new();
        metadata_preview.set_content_fit(gtk::ContentFit::Contain);
        metadata_preview.set_can_shrink(true);
        metadata_preview.set_size_request(-1, 170);
        metadata_preview.set_widget_name("browser-selected-preview");
        metadata_preview.set_focusable(true);
        metadata_content.append(&metadata_preview);
        let metadata_name = gtk::Label::new(None);
        metadata_name.set_xalign(0.);
        metadata_name.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        metadata_name.set_width_chars(1);
        metadata_name.set_max_width_chars(28);
        metadata_name.set_widget_name("browser-preview-name");
        metadata_content.append(&metadata_name);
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
            grid,
            rows,
            show,
            details_header,
            menus,
            selection,
            filmstrip,
            staging: RefCell::new(None),
            retired: RefCell::new(VecDeque::new()),
            retired_directories: RefCell::new(VecDeque::new()),
            selection_epoch: Cell::new(0),
            search,
            types,
            sort,
            descending,
            size,
            nav,
            navigation_pane: main,
            navigation_default: Cell::new(280),
            preview_pane,
            preview_allocation: Cell::new((0, 0, 0)),
            preview_user_size: Cell::new(false),
            compact: Cell::new(false),
            grid_thumbnails,
            film_selection: gtk::MultiSelection::new(None::<gtk::StringList>),
            metadata,
            metadata_name,
            metadata_preview,
            location_row,
            view_tools: tools,
            selection_count,
            scroll,
            empty,
            roots: gio::ListStore::new::<glib::BoxedAnyObject>(),
            tree_scroll,
            tree_selection: gtk::SingleSelection::builder()
                .autoselect(false)
                .can_unselect(true)
                .build(),
            current_folder,
            current_root: Cell::new(false),
            welcome_recents: gtk::Box::new(gtk::Orientation::Vertical, 4),
            recents: RefCell::new(vec![]),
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
        } else if self.location.has_focus() || self.location.is_focus() {
            self.restore_location();
            self.files_view().grab_focus();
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
        for menu in &self.menus {
            if menu.popover().is_some_and(|p| p.is_mapped()) {
                menu.popdown();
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
    pub fn outside(&self, path: &Option<PathBuf>) -> bool {
        let state = self.state.borrow();
        state.path.is_some()
            && path
                .as_ref()
                .is_some_and(|p| !state.visible.iter().any(|e| &e.path == p))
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
    pub(super) fn connect_browser(self: &Rc<Self>) {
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
            let details = show.selected() == 2;
            if show.selected() != 0 {
                ui.browser
                    .rows
                    .set_factory(Some(&ui.browser_row_factory(details)));
            }
            ui.browser.scroll.set_child(Some(ui.browser.files_view()));
            ui.browser.details_header.set_visible(details);
            ui.browser
                .grid_thumbnails
                .set_sensitive(show.selected() == 0);
            ui.browser.size.set_sensitive(show.selected() == 0);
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
            ui.pause_thumbnails();
        });
        let outside = gtk::GestureClick::new();
        outside.set_button(0);
        outside.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(self);
        outside.connect_pressed(move |_, _, x, y| {
            let Some(ui) = weak.upgrade() else { return };
            for menu in &ui.browser.menus {
                if menu.popover().is_some_and(|p| p.is_mapped())
                    && !ui
                        .window
                        .pick(x, y, gtk::PickFlags::DEFAULT)
                        .is_some_and(|widget| {
                            &widget == menu.upcast_ref::<gtk::Widget>() || widget.is_ancestor(menu)
                        })
                {
                    menu.popdown();
                }
            }
        });
        self.window.add_controller(outside);
        for menu in &self.browser.menus {
            let keys = gtk::EventControllerKey::new();
            keys.set_propagation_phase(gtk::PropagationPhase::Capture);
            let menu_ref = menu.downgrade();
            keys.connect_key_pressed(move |_, key, _, _| {
                if key == gdk::Key::Escape {
                    if let Some(menu) = menu_ref.upgrade() {
                        menu.popdown();
                        menu.grab_focus();
                    }
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            });
            menu.popover().expect("Browser menu").add_controller(keys);
        }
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
        self.browser.grid_thumbnails.connect_toggled(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.pause_thumbnails();
                ui.paint_tiles();
            }
        });
        let weak = Rc::downgrade(self);
        self.browser.location.connect_activate(move |entry| {
            if let Some(ui) = weak.upgrade() {
                ui.open_folder(PathBuf::from(entry.text().as_str()));
            }
        });
        let keys = gtk::EventControllerKey::new();
        let weak = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, key, _, _| {
            if key == gdk::Key::Escape {
                if let Some(ui) = weak.upgrade() {
                    ui.browser.restore_location();
                    ui.browser.files_view().grab_focus();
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
        for drop in [&self.browser.types, &self.browser.sort] {
            let weak = Rc::downgrade(self);
            drop.connect_selected_notify(move |_| {
                if let Some(ui) = weak.upgrade() {
                    ui.filter_browser();
                }
            });
        }
        let weak = Rc::downgrade(self);
        self.browser.descending.connect_toggled(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.filter_browser();
            }
        });
        let weak = Rc::downgrade(self);
        self.browser.size.connect_value_changed(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.pause_thumbnails();
                ui.paint_tiles();
            }
        });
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
                        ui.pause_thumbnails();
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
        for adjustment in [
            self.browser.scroll.vadjustment(),
            self.browser.scroll.hadjustment(),
            self.browser.filmstrip.hadjustment(),
        ] {
            let weak = Rc::downgrade(self);
            adjustment.connect_value_changed(move |_| {
                if let Some(ui) = weak.upgrade() {
                    ui.pause_thumbnails();
                }
            });
            let weak = Rc::downgrade(self);
            adjustment.connect_changed(move |_| {
                if let Some(ui) = weak.upgrade() {
                    ui.pause_thumbnails();
                }
            });
        }
        for widget in [
            self.browser.grid.clone().upcast::<gtk::Widget>(),
            self.browser.rows.clone().upcast(),
            self.browser.filmstrip.clone().upcast(),
        ] {
            let key = gtk::EventControllerKey::new();
            key.set_propagation_phase(gtk::PropagationPhase::Capture);
            let weak = Rc::downgrade(self);
            key.connect_key_pressed(move |_, _, _, _| {
                if let Some(ui) = weak.upgrade() {
                    ui.pause_thumbnails();
                }
                glib::Propagation::Proceed
            });
            widget.add_controller(key);
        }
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
            expander.set_child(Some(&label));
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
            let label = expander
                .child()
                .and_downcast::<gtk::Label>()
                .expect("folder label");
            label.set_text(
                &node
                    .path
                    .file_name()
                    .map_or_else(|| "/".into(), |s| s.to_string_lossy()),
            );
            label.set_tooltip_text(Some(&node.path.display().to_string()));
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
        if let Some(home) = std::env::var_os("HOME") {
            self.browser
                .roots
                .append(&Directory::object(PathBuf::from(home)));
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
            let placeholder = gtk::Image::from_icon_name("image-x-generic-symbolic");
            placeholder.set_pixel_size(32);
            image.add_overlay(&placeholder);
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
                        }
                    }
                }
            }
        });
        factory
    }
    fn browser_row_factory(self: &Rc<Self>, details: bool) -> gtk::SignalListItemFactory {
        let factory = gtk::SignalListItemFactory::new();
        factory.connect_setup(move |_, object| {
            let item = object.downcast_ref::<gtk::ListItem>().expect("file row");
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 14);
            row.add_css_class("browser-file-row");
            row.append(&gtk::Image::new());
            let name = gtk::Label::new(None);
            name.set_xalign(0.);
            name.set_hexpand(true);
            name.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
            row.append(&name);
            if details {
                detail_labels(&row, ["", "", ""]);
            }
            item.set_child(Some(&row));
        });
        let weak = Rc::downgrade(self);
        factory.connect_bind(move |_, object| {
            let Some(ui) = weak.upgrade() else { return };
            let item = object.downcast_ref::<gtk::ListItem>().expect("file row");
            let Some(entry) = ui.browser.item_entry(item) else {
                return;
            };
            let row = item.child().expect("file row content");
            let icon = row
                .first_child()
                .and_downcast::<gtk::Image>()
                .expect("file icon");
            let name = icon
                .next_sibling()
                .and_downcast::<gtk::Label>()
                .expect("file name");
            icon.set_icon_name(Some(if entry.directory {
                "folder-symbolic"
            } else if browser::image_candidate(&entry) {
                "image-x-generic-symbolic"
            } else {
                "text-x-generic-symbolic"
            }));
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
                let mut next = name.next_sibling();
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
                    w.upgrade().is_some_and(|item| item.upcast_ref::<glib::Object>() != object)
                });
            }
        });
        factory
    }

    pub(super) fn set_mode(self: &Rc<Self>, name: &str) {
        self.browser.close_menus();
        self.pause_thumbnails();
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
        self.tabs_row
            .set_visible(name == "editor" && !self.viewer.get());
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
                self.browser.files_view().grab_focus();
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
        self.pause_thumbnails();
        self.worker.borrow_mut().cancel_warm_fit();
        self.warmed_for.set(None);
        self.cancel_tree_staging();
        if let Some(stage) = self.browser.staging.borrow_mut().take() {
            self.retire_model(stage.strings);
            self.retire_model(stage.film_strings);
            self.retire_model(stage.kinds);
        }
        let changed = self.browser.state.borrow().path.as_ref() != Some(&path);
        self.browser.changing.set(true);
        if changed {
            self.browser.search.set_text("");
            self.browser.types.set_selected(0);
        }
        self.browser.changing.set(false);
        {
            let mut state = self.browser.state.borrow_mut();
            state.folder_epoch += 1;
            state.requested = Some(path);
        }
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
        self.pause_thumbnails();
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
        self.pause_thumbnails();
        self.request_browser_view(false);
    }
    fn request_browser_view(&self, refresh: bool) {
        self.cancel_tree_staging();
        let kind = self
            .browser
            .types
            .selected_item()
            .and_downcast::<gtk::StringObject>()
            .map(|s| s.string().to_string())
            .unwrap_or_default();
        let view = bw::View {
            query: self.browser.search.text().to_string(),
            kind: if kind == "All types" {
                String::new()
            } else {
                kind
            },
            sort: match self.browser.sort.selected() {
                1 => Sort::Size,
                2 => Sort::Type,
                3 => Sort::Modified,
                _ => Sort::Name,
            },
            descending: self.browser.descending.is_active(),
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
        self.browser.changing.set(true);
        self.cancel_tree_staging();
        if let Some(stage) = self.browser.staging.borrow_mut().take() {
            self.retire_model(stage.strings);
            self.retire_model(stage.film_strings);
            self.retire_model(stage.kinds);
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
        if let Some(model) = self.browser.types.model().and_downcast::<gtk::StringList>() {
            self.retire_model(model);
        }
        self.browser.types.set_model(None::<&gtk::StringList>);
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
            if stage.advance(&mut self.browser.retired_directories.borrow_mut()) {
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
                                    self.retire_model(old.kinds);
                                }
                                *self.browser.staging.borrow_mut() = Some(Staging {
                                    request: done.request,
                                    snapshot,
                                    strings: gtk::StringList::new(&[]),
                                    film_strings: gtk::StringList::new(&[]),
                                    kinds: gtk::StringList::new(&[]),
                                    at: 0,
                                    kind_at: 0,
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
                                    self.browser.changing.set(true);
                                    self.browser.search.set_text(&view.query);
                                    self.browser.sort.set_selected(match view.sort {
                                        Sort::Name => 0,
                                        Sort::Size => 1,
                                        Sort::Type => 2,
                                        Sort::Modified => 3,
                                    });
                                    self.browser.descending.set_active(view.descending);
                                    let kind = self
                                        .browser
                                        .state
                                        .borrow()
                                        .snapshot
                                        .as_ref()
                                        .and_then(|s| s.kinds.iter().position(|k| *k == view.kind))
                                        .unwrap_or(0);
                                    self.browser.types.set_selected(kind as u32);
                                    self.browser.changing.set(false);
                                }
                                self.browser.restore_location();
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
            if !state.accepts_thumbnail(&request) {
                continue;
            }
            state.thumb_pending.remove(&request.entry.path);
            let path = request.entry.path.clone();
            match done.result {
                Ok((frame, dimensions, description)) => state.cache.push_back(Thumbnail {
                    path: path.clone(),
                    size: request.entry.size,
                    modified: request.entry.modified,
                    pixels: Ok((frame.texture().upcast(), dimensions, description)),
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
        self.browser
            .tiles
            .borrow()
            .iter()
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
                    if film { bounds.x() } else { bounds.y() },
                    entry.path.clone(),
                ))
            })
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, path)| path)
    }
    fn stage_browser(self: &Rc<Self>) {
        let Some(mut stage) = self.browser.staging.borrow_mut().take() else {
            return;
        };
        if !self.browser.state.borrow().accepts(stage.request.serial) {
            self.retire_model(stage.strings);
            self.retire_model(stage.film_strings);
            self.retire_model(stage.kinds);
            return;
        }
        let changed = self.browser.state.borrow().path.as_ref() != Some(&stage.request.path);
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
            } else if stage.kind_at < stage.snapshot.kinds.len() {
                stage.kinds.append(&stage.snapshot.kinds[stage.kind_at]);
                stage.kind_at += 1;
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
            || stage.kind_at != stage.snapshot.kinds.len()
            || stage.selected_at != stage.selected.size() as usize
        {
            *self.browser.staging.borrow_mut() = Some(stage);
            return;
        }
        let anchor = self.browser_scroll_anchor(false);
        let film_anchor = self.browser_scroll_anchor(true);
        let scroll = self.browser.scroll.vadjustment().value();
        let film_scroll = self.browser.filmstrip.hadjustment().value();
        self.browser.changing.set(true);
        {
            let mut state = self.browser.state.borrow_mut();
            state.cache.retain(|t| {
                !changed
                    && stage
                        .snapshot
                        .positions
                        .get(&t.path)
                        .and_then(|p| stage.snapshot.visible.get(*p as usize))
                        .is_some_and(|e| e.size == t.size && e.modified == t.modified)
            });
            state.failed = stage.snapshot.failures.clone();
            state.published_folder_epoch = state.folder_epoch;
            state.published_generation = stage.request.serial;
            state.entries = stage.snapshot.entries.clone();
            state.visible = stage.snapshot.visible.clone();
            state.snapshot = Some(stage.snapshot.clone());
            state.path = Some(stage.request.path.clone());
            state.requested = None;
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
        if let Some(old) = self.browser.types.model().and_downcast::<gtk::StringList>() {
            self.retire_model(old);
        }
        self.browser.types.set_model(Some(&stage.kinds));
        let kind = stage
            .snapshot
            .kinds
            .iter()
            .position(|kind| *kind == stage.snapshot.view.kind)
            .unwrap_or(0);
        self.browser.types.set_selected(kind as u32);
        self.browser.restore_location();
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
        if !changed {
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
                "This folder is empty."
            } else {
                "No files match the filename and type filters."
            });
        self.browser
            .empty
            .set_visible(stage.snapshot.visible.is_empty());
        if changed || !self.browser.current_root.get() {
            let node = Directory::object(stage.request.path.clone());
            if self.browser.current_root.replace(true) {
                if let Some(old) = self
                    .browser
                    .roots
                    .item(0)
                    .and_downcast::<glib::BoxedAnyObject>()
                {
                    self.browser.retired_directories.borrow_mut().push_back(old);
                }
                self.browser.roots.splice(0, 1, &[node]);
            } else {
                self.browser.roots.insert(0, &node);
            }
            self.browser.tree_selection.set_selected(0);
            self.browser
                .current_folder
                .set_text(&format!("Current: {}", stage.request.path.display()));
            self.browser
                .current_folder
                .set_tooltip_text(Some(&stage.request.path.display().to_string()));
        }
        self.remember_location(stage.request.path);
        if changed && self.pages.visible_child_name().as_deref() == Some("browser") {
            self.browser.files_view().grab_focus();
        }
        self.paint_tiles();
        self.browser_metadata();
        self.update_tabs();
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
            self.browser.size.value() as i32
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
        let cached = state.cache.iter().find(|t| {
            (film || self.browser.grid_thumbnails.is_active())
                && t.path == entry.path
                && t.size == entry.size
                && t.modified == entry.modified
        });
        let text = match cached.map(|t| &t.pixels) {
            Some(Ok((texture, dimensions, _))) => {
                picture.set_paintable(Some(texture));
                format!("{} × {} · {}", dimensions[0], dimensions[1], entry.kind)
            }
            Some(Err(e)) => {
                picture.set_paintable(None::<&gdk::Texture>);
                e.clone()
            }
            None => {
                picture.set_paintable(None::<&gdk::Texture>);
                state
                    .failed
                    .lock()
                    .expect("preview failures")
                    .get(&entry.path)
                    .cloned()
                    .or_else(|| browser::thumbnail_route(&entry.path).err())
                    .unwrap_or_else(|| {
                        if state.thumb_pending.contains(&entry.path) {
                            "Loading preview…".into()
                        } else {
                            "Preview pending".into()
                        }
                    })
            }
        };
        if let Some(placeholder) = image.last_child().and_downcast::<gtk::Image>() {
            placeholder.set_visible(picture.paintable().is_none());
            placeholder.set_icon_name(Some(if cached.is_some_and(|t| t.pixels.is_err()) {
                "dialog-warning-symbolic"
            } else if entry.directory {
                "folder-symbolic"
            } else {
                "text-x-generic-symbolic"
            }));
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
    pub(super) fn pause_thumbnails(&self) {
        self.thumbnail_worker.borrow_mut().cancel();
        let mut state = self.browser.state.borrow_mut();
        state.thumb_cancel.cancel();
        state.thumb_cancel = CancelToken::default();
        state.thumb_generation += 1;
        state.interaction += 1;
        state.last_interaction = Some(Instant::now());
        state.thumb_pending.clear();
    }
    pub(super) fn browser_pulse(self: &Rc<Self>) {
        let pane = &self.browser.preview_pane;
        if pane.is_mapped() && pane.height() > 0 {
            let preview_height = if self.window.width() >= 1600 {
                352
            } else if self.window.width() <= 1024 {
                280
            } else {
                320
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
        let viewport = [
            self.browser.scroll.width(),
            self.browser.scroll.height(),
            self.browser.filmstrip.width(),
            self.browser.filmstrip.height(),
        ];
        let resized = self.browser.state.borrow().viewport != viewport;
        if resized {
            self.pause_thumbnails();
            self.browser.state.borrow_mut().viewport = viewport;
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
            self.pause_thumbnails();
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
            || state
                .last_interaction
                .is_some_and(|last| !tw::idle(last, Instant::now()))
        {
            return;
        }
        let mut candidates = Vec::new();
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
                || !(tile.has_css_class("film-tile")
                    || tile.has_css_class("browser-tile")
                        && self.browser.grid_thumbnails.is_active())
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
                if !state.cache.iter().any(|t| t.path == entry.path)
                    && !state
                        .failed
                        .lock()
                        .expect("preview failures")
                        .contains_key(&entry.path)
                    && !state.thumb_pending.contains(&entry.path)
                    && !entry.directory
                    && browser::thumbnail_route(&entry.path).is_ok()
                {
                    candidates.push((
                        !state
                            .snapshot
                            .as_ref()
                            .and_then(|s| s.positions.get(&entry.path))
                            .is_some_and(|at| self.browser.selection.is_selected(*at)),
                        entry.clone(),
                    ));
                }
            }
        }
        if let Some(entry) = preview {
            if browser::thumbnail_route(&entry.path).is_ok()
                && !state.cache.iter().any(|t| t.path == entry.path)
                && !state
                    .failed
                    .lock()
                    .expect("preview failures")
                    .contains_key(&entry.path)
                && !state.thumb_pending.contains(&entry.path)
            {
                candidates.push((false, entry));
            }
        }
        for entry in tw::visible_candidates(candidates) {
            // Reserve entry slots before work, including outstanding completions.
            while state.cache.len() + state.thumb_pending.len() >= 128 {
                state.cache.pop_front();
            }
            state.serial += 1;
            let request = tw::Request {
                serial: state.serial,
                folder: state.folder_epoch,
                view: state.generation,
                interaction: state.interaction,
                entry: entry.clone(),
                cancel: state.thumb_cancel.clone(),
            };
            if !self.thumbnail_worker.borrow_mut().enqueue(request) {
                break;
            }
            state.thumb_pending.insert(entry.path.clone());
        }
    }
    fn browser_metadata(&self) {
        let selected = self.browser.selected();
        let images = self.browser.selected_images();
        self.browser.selection_count.set_text(&format!(
            "{} selected · {} eligible images",
            selected.len(),
            images.len()
        ));
        let preview = self.browser.preview_entry();
        let state = self.browser.state.borrow();
        let entry = preview.or_else(|| {
            selected
                .first()
                .and_then(|p| state.snapshot.as_ref()?.positions.get(p))
                .and_then(|at| state.visible.get(*at as usize))
                .cloned()
        });
        // Always replace pixels, including clearing on unsupported, empty or changed selection.
        let texture = entry
            .as_ref()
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
            self.browser.metadata.set_text("Select a file to preview.");
            return;
        };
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
        self.browser.metadata_name.set_text(&entry.name);
        self.browser
            .metadata_name
            .set_tooltip_text(Some(&entry.path.display().to_string()));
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
        for path in self.browser.selected_images() {
            self.open_path(path);
        }
    }
    pub(super) fn adjacent_image(self: &Rc<Self>, forward: bool) {
        let path = self.tabs.borrow().active().and_then(|t| t.source.clone());
        let next = path.and_then(|p| self.browser.adjacent_path(&p, forward));
        if let Some(path) = next {
            self.navigation_forward.set(forward);
            let position = self
                .browser
                .state
                .borrow()
                .snapshot
                .as_ref()
                .and_then(|snapshot| snapshot.positions.get(&path).copied());
            if let Some(at) = position {
                self.browser.selection.select_item(at, true);
            }
            self.open_path_from(path, true);
        } else {
            self.message("No adjacent file in the current sorted / filtered folder list.");
        }
    }

    pub(super) fn warm_adjacent_photos(&self) {
        if !self.viewer.get() || !self.window.is_active()
            || self.pages.visible_child_name().as_deref() != Some("editor")
        {
            return;
        }
        let edge = self.view_fit_edge();
        let generation = {
            let state = self.browser.state.borrow();
            if state.requested.is_some() || state.published_generation != state.generation
                || state.last_interaction.is_some_and(|last| !tw::idle(last, Instant::now()))
            {
                return;
            }
            state.published_generation
        };
        let tabs = self.tabs.borrow();
        let Some(tab) = tabs.active().filter(|tab| {
            tab.viewing.as_ref().is_some_and(|view| view.preparing.is_none())
                && tab.current.is_some() && tab.error.is_none() && tab.pending_since.is_none()
        }) else { return };
        let key = (tab.id, generation, edge);
        if self.warmed_for.get() == Some(key) {
            return;
        }
        let Some(path) = &tab.source else { return };
        let forward = self.navigation_forward.get();
        let next = self.browser.adjacent_path(path, forward);
        let previous = self.browser.adjacent_path(path, !forward);
        let lookahead = next.as_ref().and_then(|path| self.browser.adjacent_path(path, forward));
        let paths = [next, previous, lookahead].into_iter()
            .flatten()
            .filter(|path| crate::worker::viewing::supports(path))
            .filter(|path| !tabs.items.iter().any(|tab| tab.source.as_ref() == Some(path)))
            .take(2)
            .collect::<Vec<_>>();
        if paths.is_empty() || self.worker.borrow_mut().warm_fit(paths, edge) {
            self.warmed_for.set(Some(key));
        }
    }
    pub(super) fn toggle_browser_nav(&self) {
        let show = !self.browser.nav.is_visible();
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
        let in_options =
            self.browser.search.parent().as_ref() == Some(self.browser.view_tools.upcast_ref());
        if width <= 1024 && !in_options {
            self.browser.location_row.remove(&self.browser.search);
            self.browser.view_tools.prepend(&self.browser.search);
        } else if width > 1024 && in_options {
            self.browser.view_tools.remove(&self.browser.search);
            self.browser
                .location_row
                .insert_child_after(&self.browser.search, Some(&self.browser.location));
        }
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
        let compact = width < 1024;
        if self.browser.compact.replace(compact) != compact {
            self.browser.nav.set_visible(!compact);
            self.browser.nav.set_reveal_child(!compact);
        }
        self.browser.metadata_preview.set_height_request(if wide {
            197
        } else if width <= 1024 {
            144
        } else {
            170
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
        {
            let mut recents = self.browser.recents.borrow_mut();
            recents.retain(|p| p != &path);
            recents.insert(0, path);
            recents.truncate(12);
        }
        self.refresh_recents();
    }
    fn refresh_recents(self: &Rc<Self>) {
        let container = &self.browser.welcome_recents;
        clear_box(container);
        let label = gtk::Label::new(Some("Recent locations · this session"));
        label.add_css_class("muted");
        container.append(&label);
        for path in self.browser.recents.borrow().iter() {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
            let label = path.file_name().map_or_else(
                || path.display().to_string(),
                |s| s.to_string_lossy().into_owned(),
            );
            let open = gtk::Button::with_label(&label);
            if let Some(label) = open.child().and_downcast::<gtk::Label>() {
                label.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
                label.set_max_width_chars(24);
            }
            open.set_hexpand(true);
            open.set_tooltip_text(Some(&format!("Open {}", path.display())));
            let weak = Rc::downgrade(self);
            let p = path.clone();
            open.connect_clicked(move |_| {
                if let Some(ui) = weak.upgrade() {
                    ui.open_path(p.clone());
                }
            });
            row.append(&open);
            let remove = gtk::Button::from_icon_name("list-remove-symbolic");
            remove.set_tooltip_text(Some("Remove recent location"));
            let weak = Rc::downgrade(self);
            let p = path.clone();
            remove.connect_clicked(move |_| {
                if let Some(ui) = weak.upgrade() {
                    ui.browser.recents.borrow_mut().retain(|x| x != &p);
                    ui.refresh_recents();
                }
            });
            row.append(&remove);
            container.append(&row);
        }
        if !self.browser.recents.borrow().is_empty() {
            let clear = gtk::Button::with_label("Clear recents");
            let weak = Rc::downgrade(self);
            clear.connect_clicked(move |_| {
                if let Some(ui) = weak.upgrade() {
                    ui.browser.recents.borrow_mut().clear();
                    ui.refresh_recents();
                }
            });
            container.append(&clear);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn selected_preview_rejects_stale_interaction_view_folder_and_file_identity() {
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
            folder_epoch: 1,
            generation: 2,
            interaction: 3,
            visible: snapshot.visible.clone(),
            snapshot: Some(snapshot),
            ..Default::default()
        };
        let mut request = tw::Request {
            serial: 1,
            folder: 1,
            view: 2,
            interaction: 3,
            entry: entry.clone(),
            cancel: CancelToken::default(),
        };
        assert!(state.accepts_thumbnail(&request));
        state.interaction += 1;
        assert!(
            !state.accepts_thumbnail(&request),
            "selection change rejects old pixels"
        );
        request.interaction = state.interaction;
        state.generation += 1;
        assert!(
            !state.accepts_thumbnail(&request),
            "filter change rejects old pixels"
        );
        request.view = state.generation;
        state.folder_epoch += 1;
        assert!(
            !state.accepts_thumbnail(&request),
            "folder change rejects old pixels"
        );
        request.folder = state.folder_epoch;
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
