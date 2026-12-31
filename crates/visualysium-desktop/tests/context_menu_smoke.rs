//! Cycle 17 native regression coverage. Run through tests/acceptance/native_session.py.
use adw::prelude::*;
use gtk::{gdk, gio, glib};
use std::{
    cell::Cell,
    fs,
    path::{Path, PathBuf},
    process::Command,
    rc::Rc,
    time::{Duration, Instant},
};
use visualysium_desktop::canvas::Canvas;

const PHOTO_SIZE: [u32; 2] = [1024, 640];

fn until(description: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    let context = glib::MainContext::default();
    loop {
        while context.pending() {
            context.iteration(false);
        }
        if ready() {
            return;
        }
        assert!(Instant::now() < deadline, "{description} timed out");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn settle(window: &adw::ApplicationWindow) {
    let frames = Rc::new(Cell::new(0));
    let count = frames.clone();
    let callback = window.add_tick_callback(move |_, _| {
        count.set(count.get() + 1);
        glib::ControlFlow::Continue
    });
    until("two GTK frames after input or navigation", || {
        frames.get() >= 2
    });
    callback.remove();
}

fn descendants(widget: &gtk::Widget) -> Vec<gtk::Widget> {
    let mut result = vec![widget.clone()];
    let mut child = widget.first_child();
    while let Some(current) = child {
        result.extend(descendants(&current));
        child = current.next_sibling();
    }
    result
}

fn named(window: &adw::ApplicationWindow, name: &str) -> gtk::Widget {
    descendants(window.upcast_ref())
        .into_iter()
        .find(|widget| widget.widget_name() == name)
        .unwrap_or_else(|| panic!("missing {name}"))
}

fn activate(window: &adw::ApplicationWindow, id: &str) {
    gtk::prelude::WidgetExt::activate_action(window, &format!("win.{id}"), None).unwrap();
}

fn xdotool(args: &[&str]) {
    let status = Command::new("xdotool").args(args).status().unwrap();
    assert!(status.success(), "xdotool {args:?}: {status}");
}

fn native_window_id(window: &adw::ApplicationWindow) -> String {
    let search = Command::new("xdotool")
        .args([
            "search",
            "--all",
            "--onlyvisible",
            "--pid",
            &std::process::id().to_string(),
        ])
        .output()
        .expect("native window lookup");
    let title = window.title().expect("native window title");
    String::from_utf8(search.stdout)
        .unwrap()
        .lines()
        .find(|id| {
            let name = Command::new("xdotool")
                .args(["getwindowname", id])
                .output()
                .unwrap();
            name.status.success()
                && String::from_utf8_lossy(&name.stdout).trim_end() == title.as_str()
        })
        .expect("owned native main window")
        .to_owned()
}

fn move_pointer(id: &str, widget: &impl IsA<gtk::Widget>, x: f32, y: f32) {
    let native = widget.native().expect("native pointer surface");
    let point = widget
        .compute_point(
            native.dynamic_cast_ref::<gtk::Widget>().unwrap(),
            &gtk::graphene::Point::new(x, y),
        )
        .expect("native pointer target");
    let (left, top) = native.surface_transform();
    let scale = f64::from(widget.scale_factor());
    let x = ((f64::from(point.x()) + left) * scale).round() as i32;
    let y = ((f64::from(point.y()) + top) * scale).round() as i32;
    xdotool(&["mousemove", "--window", id, &x.to_string(), &y.to_string()]);
}

fn point_at(id: &str, widget: &impl IsA<gtk::Widget>) {
    assert!(widget.is_mapped() && widget.width() > 0 && widget.height() > 0);
    move_pointer(
        id,
        widget,
        widget.width() as f32 / 2.,
        widget.height() as f32 / 2.,
    );
}

fn popovers(window: &adw::ApplicationWindow) -> Vec<gtk::PopoverMenu> {
    descendants(window.upcast_ref())
        .into_iter()
        .filter_map(|widget| widget.downcast().ok())
        .collect()
}

fn menu(window: &adw::ApplicationWindow, surface: &str) -> gtk::PopoverMenu {
    let mapped = || {
        popovers(window)
            .into_iter()
            .filter(|popup| popup.is_mapped())
            .collect::<Vec<_>>()
    };
    until(surface, || !mapped().is_empty());
    let mut menus = mapped();
    assert_eq!(menus.len(), 1, "{surface} must open one context menu");
    menus.pop().unwrap()
}

fn close_menu(popup: &gtk::PopoverMenu) {
    if popup.is_mapped() {
        popup.popdown();
    }
    until("closed context menu", || {
        !popup.is_mapped() && popup.menu_model().is_none()
    });
}

#[derive(Debug, PartialEq, Eq)]
struct MenuRow {
    label: String,
    action: String,
    target: Option<String>,
}

fn rows(model: &gio::MenuModel) -> Vec<MenuRow> {
    let mut result = Vec::new();
    for index in 0..model.n_items() {
        if let Some(action) =
            model.item_attribute_value(index, "action", glib::VariantTy::STRING.into())
        {
            let label = model.item_attribute_value(index, "label", glib::VariantTy::STRING.into());
            result.push(MenuRow {
                label: label
                    .and_then(|value| value.str().map(str::to_owned))
                    .unwrap_or_default(),
                action: action.str().unwrap().to_owned(),
                target: model
                    .item_attribute_value(index, "target", None)
                    .and_then(|value| value.str().map(str::to_owned)),
            });
        }
        for link in ["section", "submenu"] {
            if let Some(child) = model.item_link(index, link) {
                result.extend(rows(&child));
            }
        }
    }
    result
}

fn expect_actions(popup: &gtk::PopoverMenu, present: &[&str], absent: &[&str]) {
    let items = rows(&popup.menu_model().unwrap());
    for id in present {
        assert!(
            items.iter().any(|row| row.action == format!("win.{id}")),
            "missing {id} in {items:?}"
        );
    }
    for id in absent {
        assert!(
            items.iter().all(|row| row.action != format!("win.{id}")),
            "unexpected {id} in {items:?}"
        );
    }
}

type HeaderBounds = [[f32; 8]; 2];

fn header_bounds(window: &adw::ApplicationWindow) -> HeaderBounds {
    let client = window.content().unwrap();
    let bounds = ["search", "main-menu"].map(|name| {
        let widget = named(window, name);
        let glyph = descendants(&widget)
            .into_iter()
            .find(|child| child.is::<gtk::Image>() && child.is_mapped())
            .unwrap();
        let rect = widget.compute_bounds(&client).unwrap();
        let icon = glyph.compute_bounds(&client).unwrap();
        assert!(rect.x() > client.width() as f32 * 0.75);
        assert_eq!((rect.width(), rect.height()), (32., 32.));
        assert!(icon.width() > 0. && icon.height() > 0.);
        assert!(icon.x() >= rect.x() && icon.y() >= rect.y());
        assert!(icon.x() + icon.width() <= rect.x() + rect.width());
        assert!(icon.y() + icon.height() <= rect.y() + rect.height());
        [
            rect.x(),
            rect.y(),
            rect.width(),
            rect.height(),
            icon.x(),
            icon.y(),
            icon.width(),
            icon.height(),
        ]
        .map(|value| value * widget.scale_factor() as f32)
    });
    assert!(bounds[0][0] + bounds[0][2] < bounds[1][0]);
    bounds
}

fn check_first(window: &adw::ApplicationWindow, expected: Option<(&str, &str)>) {
    let menu = named(window, "main-menu")
        .downcast::<gtk::MenuButton>()
        .unwrap();
    menu.popup();
    until("hamburger", || {
        menu.popover().is_some_and(|p| p.is_mapped())
    });
    let items = rows(&menu.menu_model().unwrap());
    assert!(items
        .iter()
        .any(|r| r.label == "Copy Image" && r.action == "win.copy-active-image"));
    if let Some((id, label)) = expected {
        assert_eq!((&*items[0].action, &*items[0].label), (id, label));
        assert_eq!(items.iter().filter(|row| row.action == id).count(), 1);
        assert!(window
            .lookup_action(id.strip_prefix("win.").unwrap())
            .unwrap()
            .is_enabled());
    } else {
        assert_eq!(items[0].action, "win.new");
        assert!(!items.iter().any(|row| matches!(
            row.action.as_str(),
            "win.edit-image" | "win.editor" | "win.viewer"
        )));
        assert!(!window.lookup_action("editor").unwrap().is_enabled());
    }
    menu.popdown();
    until("hamburger closed", || !menu.popover().unwrap().is_mapped());
    settle(window);
}

fn check_header(
    window: &adw::ApplicationWindow,
    welcome: HeaderBounds,
    route: &str,
    back_label: Option<&str>,
) {
    let header = named(window, "header-actions")
        .ancestor(adw::HeaderBar::static_type())
        .unwrap();
    let display = gtk::prelude::WidgetExt::display(window);
    let large = gtk::CssProvider::new();
    large.load_from_string(".workspace-header label { font-size: 48px; }");
    for direction in [gtk::TextDirection::Ltr, gtk::TextDirection::Rtl] {
        gtk::Widget::set_default_direction(direction);
        settle(window);
        assert_eq!(
            named(window, "header-actions").direction(),
            gtk::TextDirection::Ltr
        );
        assert!(header.height() >= 48);
        let mut frame = window.frame_clock().unwrap().frame_counter();
        for _ in 0..3 {
            assert_eq!(header_bounds(window), welcome, "{route} {direction:?}");
            window.queue_draw();
            until("next header frame", || {
                window.frame_clock().unwrap().frame_counter() > frame
            });
            frame = window.frame_clock().unwrap().frame_counter();
        }
        if route != "Welcome" {
            let bar = if route == "Browse" {
                named(window, "browser-search").parent().unwrap()
            } else {
                named(window, "image-action-bar")
            };
            assert_eq!(
                bar.compute_bounds(window).unwrap().height(),
                38.,
                "{route} secondary bar"
            );
        }
        gtk::style_context_add_provider_for_display(
            &display,
            &large,
            gtk::STYLE_PROVIDER_PRIORITY_USER,
        );
        settle(window);
        assert!(header.height() > 48, "{route} text clipped");
        let enlarged = header_bounds(window);
        for (large, base) in enlarged.iter().zip(welcome) {
            assert_eq!((large[0], large[4]), (base[0], base[4]));
        }
        settle(window);
        assert_eq!(header_bounds(window), enlarged);
        gtk::style_context_remove_provider_for_display(&display, &large);
    }
    gtk::Widget::set_default_direction(gtk::TextDirection::Ltr);
    settle(window);
    let widgets = descendants(window.upcast_ref());
    assert!(
        widgets.iter().all(|widget| {
            widget.widget_name() != "edit-image" && !widget.has_css_class("workspace-modes")
        }),
        "{route} retains a retired header widget"
    );
    let back = named(window, "workspace-back");
    assert_eq!(
        back.is_mapped(),
        back_label.is_some(),
        "{route} Back visibility"
    );
    if let Some(expected) = back_label {
        let actual = descendants(&back)
            .into_iter()
            .find_map(|widget| widget.downcast::<gtk::Label>().ok())
            .unwrap();
        assert_eq!(actual.text(), expected, "{route} Back label");
    }
}

fn cancel_secondary(window: &adw::ApplicationWindow, native: &str, widget: &impl IsA<gtk::Widget>) {
    let focus = gtk::prelude::GtkWindowExt::focus(window);
    point_at(native, widget);
    xdotool(&["mousedown", "3"]);
    settle(window);
    assert!(popovers(window).iter().all(|p| !p.is_mapped()));
    assert_eq!(gtk::prelude::GtkWindowExt::focus(window), focus);
    let distance = (widget.settings().gtk_dnd_drag_threshold() + 24) * widget.scale_factor();
    xdotool(&["mousemove_relative", "--", &distance.to_string(), "0"]);
    settle(window);
    point_at(native, widget);
    settle(window);
    xdotool(&["mouseup", "3"]);
    settle(window);
    assert!(popovers(window).iter().all(|p| !p.is_mapped()));
}

fn exercise_presenter(
    window: &adw::ApplicationWindow,
    canvas: &Canvas,
    cached: &gtk::PopoverMenu,
    path: &Path,
) {
    let host = cached.parent().unwrap();
    assert!(host.is::<gtk::Overlay>());
    let action = window.lookup_action("copy-path").unwrap();
    for index in 0..100 {
        assert!(canvas.grab_focus());
        xdotool(&["key", if index % 2 == 0 { "Menu" } else { "shift+F10" }]);
        let popup = menu(window, "repeated canvas request");
        assert_eq!(&popup, cached);
        assert_eq!(popup.parent().as_ref(), Some(&host));
        assert!(action.is_enabled());
        window.clipboard().set_text("untouched");
        match index % 3 {
            0 => xdotool(&["key", "Escape"]),
            1 => popup.popdown(),
            _ => {
                let row = descendants(popup.upcast_ref())
                    .into_iter()
                    .find(|w| {
                        w.is_mapped()
                            && w.css_name() == "modelbutton"
                            && descendants(w).iter().any(|v| {
                                v.downcast_ref::<gtk::Label>()
                                    .is_some_and(|label| label.text() == "Copy File Path")
                            })
                    })
                    .expect("native Copy File Path row");
                assert!(row.activate());
            }
        }
        until("dismissal disables context-only commands", || {
            !popup.is_mapped() && !action.is_enabled()
        });
        action.activate(None);
        assert_clipboard_text(
            window,
            if index % 3 == 2 {
                path.to_str().unwrap()
            } else {
                "untouched"
            },
        );
        assert_eq!(
            popovers(window)
                .iter()
                .filter(|p| p.widget_name() == "workspace-context-menu")
                .count(),
            1
        );
    }
}

fn shortcut_command(window: &adw::ApplicationWindow, action: &str, command: &str) {
    activate(window, "shortcuts");
    let shortcuts = gtk::Window::list_toplevels()
        .into_iter()
        .filter_map(|w| w.downcast::<gtk::Window>().ok())
        .find(|w| w.is_visible() && w.title().as_deref() == Some("Shortcuts"))
        .unwrap();
    let label = descendants(shortcuts.upcast_ref())
        .into_iter()
        .find(|w| {
            w.downcast_ref::<gtk::Label>()
                .is_some_and(|text| text.text() == action)
        })
        .unwrap();
    let row = label.ancestor(gtk::ListBoxRow::static_type()).unwrap();
    descendants(&row)
        .into_iter()
        .filter_map(|w| w.downcast::<gtk::Button>().ok())
        .find(|button| button.label().as_deref() == Some(command))
        .unwrap()
        .emit_clicked();
    shortcuts.close();
    xdotool(&["windowfocus", "--sync", &native_window_id(window)]);
    until("shortcut editor closed", || {
        !shortcuts.is_mapped() && window.is_active()
    });
}

fn check_missing_favorite(window: &adw::ApplicationWindow, native: &str, missing: &Path) {
    let places = named(window, "browser-places");
    let favorite = tile(&places, "favorite-row", "gone");
    assert!(favorite.has_css_class("favorite-missing"));
    assert!(favorite.grab_focus());
    settle(window);
    cancel_secondary(window, native, &favorite);
    point_at(native, &favorite);
    xdotool(&["click", "3"]);
    let popup = menu(window, "missing favorite");
    expect_actions(
        &popup,
        &[
            "open-directory",
            "show-in-files",
            "copy-path",
            "favorite-set",
        ],
        &[],
    );
    assert!(rows(&popup.menu_model().unwrap())
        .iter()
        .any(|row| row.label == "Remove from Favorites"));
    settle(window);
    for id in ["open-directory", "show-in-files"] {
        assert!(!window.lookup_action(id).unwrap().is_enabled(), "{id}");
    }
    activate(window, "copy-path");
    assert_clipboard_text(window, missing.to_str().unwrap());
    activate(window, "favorite-set");
    close_menu(&popup);
    until("missing favorite removed", || favorite.parent().is_none());
}

fn check_count(window: &adw::ApplicationWindow, count: usize) {
    let expected = format!("Compare · {count} photos");
    until(&expected, || {
        descendants(window.upcast_ref()).into_iter().any(|w| {
            w.is_mapped()
                && w.has_css_class("header-document-title")
                && w.downcast_ref::<gtk::Label>()
                    .is_some_and(|label| label.text() == expected)
        })
    });
}

struct Fixtures {
    root: PathBuf,
    photos: PathBuf,
    data_home: PathBuf,
    source: PathBuf,
}

impl Fixtures {
    fn new() -> Self {
        assert_eq!(
            std::env::var("VISUALYSIUM_PRIVATE_DISPLAY").as_deref(),
            Ok("1"),
            "Use the owned native_session.py wrapper."
        );
        let data_home =
            fs::canonicalize(std::env::var_os("XDG_DATA_HOME").expect("private XDG_DATA_HOME"))
                .unwrap();
        let session = data_home
            .parent()
            .expect("private session directory")
            .to_path_buf();
        assert_eq!(session.parent(), Some(Path::new("/tmp")));
        assert!(session
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("visualysium-native-"));
        assert_eq!(data_home.file_name().unwrap(), "data_home");
        let root = data_home.join(glib::uuid_string_random().as_str());
        fs::create_dir(&root).unwrap();
        let fixtures = Self {
            photos: root.join("photos"),
            root,
            data_home,
            source: Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/images/ramp16.png"),
        };
        let state = session.join("state_home");
        assert_eq!(
            PathBuf::from(std::env::var_os("XDG_STATE_HOME").unwrap()),
            state
        );
        let directory = state.join("visualysium");
        fs::create_dir_all(&directory).unwrap();
        let missing = gio::File::for_path(fixtures.root.join("gone"));
        fs::write(
            directory.join("favorites.json"),
            format!(r#"{{"version": 1, "locations": ["{}"]}}"#, missing.uri()),
        )
        .unwrap();
        fs::create_dir(&fixtures.photos).unwrap();
        fs::create_dir(fixtures.photos.join("folder")).unwrap();
        fs::copy(&fixtures.source, fixtures.photos.join("c-copy.png")).unwrap();
        fixtures
    }

    fn create_pair(&self) -> [gdk::MemoryTexture; 3] {
        // Opaque sRGB endpoints round-trip exactly. Reverse the swatches in B
        // so pixels identify the target, with both images large enough to pan.
        let [width, height] = PHOTO_SIZE;
        let create = |name, first: [u8; 4], second: [u8; 4]| {
            let mut row = first.repeat(width as usize / 4);
            row.extend(second.repeat(3 * width as usize / 4));
            let texture = gdk::MemoryTexture::new(
                width as i32,
                height as i32,
                gdk::MemoryFormat::R8g8b8a8,
                &glib::Bytes::from_owned(row.repeat(height as usize)),
                row.len(),
            );
            texture.save_to_png(self.photos.join(name)).unwrap();
            texture
        };
        let black = [0, 0, 0, 255];
        let white = [255; 4];
        let first = create("a.png", black, white);
        let second = create("b.png", white, black);
        let third = create("d.png", black, black);
        [first, second, third]
    }
}

impl Drop for Fixtures {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.root) {
            eprintln!("fixture cleanup failed for {:?}: {error}", self.root);
        }
    }
}

fn tile(root: &impl IsA<gtk::Widget>, class: &str, filename: &str) -> gtk::Widget {
    let find = || {
        descendants(root.upcast_ref()).into_iter().find(|widget| {
            widget.has_css_class(class)
                && widget.is_mapped()
                && widget.width() > 0
                && descendants(widget).into_iter().any(|child| {
                    child
                        .downcast_ref::<gtk::Label>()
                        .is_some_and(|label| label.text() == filename)
                })
        })
    };
    until(filename, || find().is_some());
    find().unwrap()
}

fn selected(model: &gtk::SelectionModel) -> Vec<u32> {
    let selection = model.selection();
    (0..selection.size())
        .map(|index| selection.nth(index as u32))
        .collect()
}

fn assert_clipboard_text(window: &adw::ApplicationWindow, expected: &str) {
    let clipboard = window.clipboard();
    let text = glib::MainContext::default()
        .block_on(clipboard.read_text_future())
        .unwrap()
        .expect("text clipboard");
    assert_eq!(text, expected);
    assert!(!clipboard
        .formats()
        .contains_type(gdk::Texture::static_type()));
}

fn copy_shortcut(window: &adw::ApplicationWindow, expected: &gdk::MemoryTexture) {
    assert!(window
        .lookup_action("copy-active-image")
        .unwrap()
        .is_enabled());
    window.clipboard().set_text("before Ctrl+C");
    xdotool(&["key", "ctrl+c"]);
    assert_clipboard_image(window, expected);
    assert_eq!(
        named(window, "document-status")
            .downcast::<gtk::Label>()
            .unwrap()
            .text(),
        "Image copied"
    );
}

fn assert_clipboard_image(window: &adw::ApplicationWindow, expected: &gdk::MemoryTexture) {
    let clipboard = window.clipboard();
    until("Copy Image publishes a GDK texture", || {
        clipboard
            .formats()
            .contains_type(gdk::Texture::static_type())
    });
    let image = glib::MainContext::default()
        .block_on(clipboard.read_texture_future())
        .unwrap()
        .expect("image clipboard");
    assert_eq!(
        (image.width(), image.height()),
        (expected.width(), expected.height())
    );
    let stride = image.width() as usize * 4;
    let mut actual = vec![0; stride * image.height() as usize];
    let mut original = actual.clone();
    image.download(&mut actual, stride);
    expected.download(&mut original, stride);
    let first_difference = actual.iter().zip(&original).position(|(a, b)| a != b);
    assert_eq!(
        first_difference, None,
        "clipboard differs from the full source pixels"
    );
    assert!(!clipboard.formats().contain_mime_type("text/plain"));
}

fn prompt(window: &adw::ApplicationWindow, name: &str) -> adw::MessageDialog {
    let find = || {
        gtk::Window::list_toplevels()
            .into_iter()
            .filter_map(|widget| widget.downcast::<adw::MessageDialog>().ok())
            .find(|dialog| dialog.widget_name() == name && dialog.is_mapped())
    };
    until(name, || find().is_some());
    let dialog = find().unwrap();
    assert!(dialog.is_modal());
    assert_eq!(dialog.transient_for().as_ref(), Some(window.upcast_ref()));
    dialog
}

fn check_file_actions(
    window: &adw::ApplicationWindow,
    native: &str,
    grid: &gtk::GridView,
    fixtures: &Fixtures,
) {
    let source = fixtures.photos.join("c-copy.png");
    let occupied = fixtures.photos.join("b.png");
    let renamed = fixtures.photos.join("renamed.png");
    let source_bytes = fs::read(&fixtures.source).unwrap();
    let occupied_bytes = fs::read(&occupied).unwrap();
    let open_action = |filename, action| {
        point_at(native, &tile(grid, "browser-tile", filename));
        xdotool(&["click", "3"]);
        let popup = menu(window, filename);
        expect_actions(&popup, &[action], &[]);
        until(action, || {
            window.lookup_action(action).unwrap().is_enabled()
        });
        activate(window, action);
        close_menu(&popup);
    };

    let respond = |dialog: &adw::MessageDialog, id: &str| {
        dialog.response(id);
        dialog.close();
        xdotool(&["windowfocus", "--sync", native]);
        until("modal prompt closed", || {
            !dialog.is_mapped() && window.is_active()
        });
    };

    open_action("c-copy.png", "rename-file");
    let dialog = prompt(window, "rename-prompt");
    let entry = dialog.extra_child().and_downcast::<gtk::Entry>().unwrap();
    assert_eq!(entry.text(), "c-copy.png");
    for invalid in ["", " ", ".", "..", "bad/name.png", r"bad\name.png"] {
        entry.set_text(invalid);
        assert!(
            !dialog.is_response_enabled("rename"),
            "accepted invalid name {invalid:?}"
        );
    }
    entry.set_text("b.png");
    assert!(dialog.is_response_enabled("rename"));
    respond(&dialog, "rename");
    let notice = named(window, "notice-bar");
    until("rename collision feedback", || {
        notice.is_mapped()
            && descendants(&notice).iter().any(|widget| {
                widget
                    .downcast_ref::<gtk::Label>()
                    .is_some_and(|label| label.text().contains("destination already exists"))
            })
    });
    assert_eq!(fs::read(&source).unwrap(), source_bytes);
    assert_eq!(fs::read(&occupied).unwrap(), occupied_bytes);

    open_action("c-copy.png", "rename-file");
    let dialog = prompt(window, "rename-prompt");
    dialog
        .extra_child()
        .and_downcast::<gtk::Entry>()
        .unwrap()
        .set_text("renamed.png");
    assert!(dialog.is_response_enabled("rename"));
    respond(&dialog, "rename");
    until("renamed file on disk", || {
        renamed.is_file() && !source.exists()
    });
    assert_eq!(fs::read(&renamed).unwrap(), source_bytes);

    let trash = fixtures.data_home.join("Trash");
    let trashed = trash.join("files/renamed.png");
    let confirm = || {
        open_action("renamed.png", "trash-file");
        let dialog = prompt(window, "trash-prompt");
        assert_eq!(dialog.default_response().as_deref(), Some("cancel"));
        assert_eq!(dialog.close_response(), "cancel");
        assert_eq!(
            dialog.response_appearance("trash"),
            adw::ResponseAppearance::Destructive
        );
        assert!(dialog.body().contains("renamed.png"));
        assert_eq!(fs::read(&renamed).unwrap(), source_bytes);
        assert!(!trashed.exists(), "Trash moved a file before confirmation");
        dialog
    };
    let cancel_dialog = confirm();
    respond(&cancel_dialog, "cancel");
    settle(window);
    assert_eq!(fs::read(&renamed).unwrap(), source_bytes);
    assert!(!trashed.exists());

    let trash_dialog = confirm();
    respond(&trash_dialog, "trash");
    until("confirmed move to isolated native Trash", || {
        !renamed.exists() && trashed.is_file()
    });
    assert_eq!(fs::read(&trashed).unwrap(), source_bytes);
    assert!(trash.join("info/renamed.png.trashinfo").is_file());
    assert_eq!(fs::read(&fixtures.source).unwrap(), source_bytes);
    assert_eq!(fs::read(&occupied).unwrap(), occupied_bytes);
}

#[test]
fn native_cycle17_header_context_menus_and_file_actions() {
    let fixtures = Fixtures::new();
    adw::init().expect("owned private GTK display");
    let photos = fixtures.create_pair();
    let photo = &photos[0];
    let app = visualysium_desktop::application();
    app.register(None::<&gio::Cancellable>).unwrap();
    let window = visualysium_desktop::create_window(&app);
    window.set_default_size(1260, 860);
    window.present();
    let search = named(&window, "search");
    until("Welcome header allocated", || {
        search.is_mapped() && search.width() > 0
    });
    let native = native_window_id(&window);
    xdotool(&["windowfocus", "--sync", &native]);
    settle(&window);

    let welcome = header_bounds(&window);
    check_header(&window, welcome, "Welcome", None);
    let copy = window.lookup_action("copy-active-image").unwrap();
    assert!(!copy.is_enabled());
    assert!(
        popovers(&window).is_empty(),
        "cold Welcome preallocated a PopoverMenu"
    );

    check_first(&window, None);
    app.open(&[gio::File::for_path(&fixtures.photos)], "");
    let grid = named(&window, "browser-grid")
        .downcast::<gtk::GridView>()
        .unwrap();
    let selection = grid.model().unwrap();
    until("Browse listing", || {
        grid.is_mapped() && selection.n_items() == 5
    });
    check_header(&window, welcome, "Browse", None);
    assert!(
        popovers(&window)
            .iter()
            .all(|p| p.widget_name() != "workspace-context-menu"),
        "Browse allocated a context menu before invocation"
    );

    check_first(&window, None);
    activate(&window, "comparison");
    check_count(&window, 0);
    assert!(!copy.is_enabled());
    check_first(&window, Some(("win.close", "Exit Compare")));
    assert!(!named(&window, "comparison-overlay-left").is_sensitive());
    assert!(!named(&window, "comparison-overlay-right").is_sensitive());
    activate(&window, "close");
    until("Browse after empty Comparison", || grid.is_mapped());

    let canvas = named(&window, "editor-canvas")
        .downcast::<Canvas>()
        .unwrap();
    let original = fixtures.photos.join("a.png");
    gtk::prelude::WidgetExt::activate_action(
        &window,
        "win.open-file",
        Some(&gio::File::for_path(&original).uri().to_variant()),
    )
    .unwrap();
    until("Viewer photograph ready", || {
        canvas.is_mapped()
            && canvas.texture().is_some()
            && window.lookup_action("edit-image").unwrap().is_enabled()
    });
    check_header(&window, welcome, "Viewer", Some("Browse"));
    assert!(
        popovers(&window)
            .iter()
            .all(|p| p.widget_name() != "workspace-context-menu"),
        "Viewer allocated a context menu before invocation"
    );

    check_first(&window, Some(("win.edit-image", "Edit Image")));
    assert!(canvas.grab_focus());
    copy_shortcut(&window, photo);
    xdotool(&["key", "ctrl+k"]);
    until("Copy Image listed in Search", || {
        gtk::Window::list_toplevels()
            .into_iter()
            .filter_map(|w| w.downcast::<gtk::Window>().ok())
            .any(|w| {
                w.is_visible()
                    && w.title().as_deref() == Some("Search actions")
                    && descendants(w.upcast_ref()).iter().any(|child| {
                        child
                            .downcast_ref::<gtk::Label>()
                            .is_some_and(|l| l.text() == "Copy Image")
                    })
            })
    });
    let search = gtk::Window::list_toplevels()
        .into_iter()
        .filter_map(|w| w.downcast::<gtk::Window>().ok())
        .find(|w| w.is_visible() && w.title().as_deref() == Some("Search actions"))
        .unwrap();
    search.close();
    xdotool(&["windowfocus", "--sync", &native]);
    until("search closed", || {
        !search.is_mapped() && window.is_active()
    });
    shortcut_command(&window, "Copy Image", "Reset action");
    cancel_secondary(&window, &native, &canvas);
    point_at(&native, &canvas);
    xdotool(&["click", "3"]);
    let popup = menu(&window, "Viewer canvas");
    expect_actions(
        &popup,
        &["edit-image", "copy-path", "copy-image"],
        &["rename-file"],
    );
    activate(&window, "copy-path");
    assert_clipboard_text(&window, original.to_str().unwrap());
    close_menu(&popup);

    exercise_presenter(&window, &canvas, &popup, &original);

    shortcut_command(&window, "Edit Image", "Clear");
    let hint = named(&window, "viewer-hint")
        .downcast::<gtk::Label>()
        .unwrap();
    assert_eq!(hint.text(), "Right-click for tools");
    assert!(canvas.grab_focus());
    xdotool(&["key", "e"]);
    settle(&window);
    assert_eq!(
        window
            .lookup_action("viewer")
            .unwrap()
            .state()
            .unwrap()
            .get::<bool>(),
        Some(true)
    );
    shortcut_command(&window, "Edit Image", "Reset action");
    assert!(hint.text().contains(" · E to edit"));
    move_pointer(
        &native,
        &canvas,
        canvas.width() as f32 / 2.,
        (canvas.height() - 16).max(0) as f32,
    );
    let zoom = named(&window, "zoom-percent")
        .downcast::<gtk::Entry>()
        .unwrap();
    until("zoom HUD mapped", || zoom.is_mapped());
    assert!(zoom.grab_focus());
    zoom.select_region(0, -1);
    let text = zoom.text();
    assert!(!text.is_empty());
    xdotool(&["key", "ctrl+c"]);
    settle(&window);
    assert_clipboard_text(&window, &text);
    assert!(copy.is_enabled());
    xdotool(&["key", "e"]);
    settle(&window);
    let focused = gtk::prelude::GtkWindowExt::focus(&window).unwrap();
    assert!(focused == zoom.clone().upcast::<gtk::Widget>() || focused.is_ancestor(&zoom));
    let viewer = window.lookup_action("viewer").unwrap();
    assert_eq!(
        viewer.state().and_then(|state| state.get::<bool>()),
        Some(true),
        "E in a text entry left Viewer"
    );

    assert!(canvas.grab_focus());
    xdotool(&["key", "e"]);
    until("E enters Edit and prepares the document", || {
        viewer.state().and_then(|state| state.get::<bool>()) == Some(false)
            && window.lookup_action("wipe").unwrap().is_enabled()
    });
    assert!(canvas.grab_focus());
    copy_shortcut(&window, photo);
    check_header(&window, welcome, "Edit", Some("Viewer"));
    check_first(&window, Some(("win.viewer", "Return to Viewer")));
    cancel_secondary(&window, &native, &canvas);
    point_at(&native, &canvas);
    xdotool(&["click", "3"]);
    let popup = menu(&window, "Edit canvas");
    expect_actions(
        &popup,
        &["undo", "reference-mode", "export", "viewer", "copy-image"],
        &["trash-file", "rename-file"],
    );
    close_menu(&popup);

    activate(&window, "wipe");
    let grip = named(&window, "comparison-wipe-grip");
    until("Edit wipe grip allocated", || {
        grip.is_mapped() && grip.width() > 0
    });
    let position = grip.tooltip_text().unwrap();
    cancel_secondary(&window, &native, &grip);
    point_at(&native, &grip);
    xdotool(&["click", "3"]);
    let popup = menu(&window, "Edit wipe grip");
    assert_eq!(
        rows(&popup.menu_model().unwrap()),
        [
            MenuRow {
                label: "Vertical wipe".into(),
                action: "win.reference-mode".into(),
                target: Some("vertical".into())
            },
            MenuRow {
                label: "Horizontal wipe".into(),
                action: "win.reference-mode".into(),
                target: Some("horizontal".into())
            },
        ]
    );
    assert_eq!(
        grip.tooltip_text().unwrap(),
        position,
        "opening menu moved the wipe"
    );
    close_menu(&popup);

    let back = named(&window, "workspace-back")
        .downcast::<gtk::Button>()
        .unwrap();
    assert!(back.grab_focus());
    xdotool(&["key", "Return"]);
    until("keyboard Edit Back returns focus to Viewer canvas", || {
        viewer.state().and_then(|state| state.get::<bool>()) == Some(true) && canvas.has_focus()
    });
    for method in ["header", "escape", "double-click"] {
        point_at(&native, &canvas);
        match method {
            "header" => back.emit_clicked(),
            "escape" => xdotool(&["key", "Escape"]),
            _ => xdotool(&["click", "--repeat", "2", "--delay", "75", "1"]),
        }
        until("Viewer Back returns to Browse", || grid.is_mapped());
        check_first(&window, Some(("win.editor", "Return to Photo")));
        assert!(grid.grab_focus());
        if method == "header" {
            xdotool(&["click", "9"]);
        } else {
            xdotool(&["key", "alt+Right"]);
        }
        until("Forward returns to Viewer", || canvas.is_mapped());
        settle(&window);
    }
    back.emit_clicked();
    until("Browse after Forward", || grid.is_mapped());

    let a_tile = || tile(&grid, "browser-tile", "a.png");
    let a = a_tile();
    let prior = selected(&selection);
    cancel_secondary(&window, &native, &tile(&grid, "browser-tile", "b.png"));
    assert_eq!(selected(&selection), prior);
    point_at(&native, &a);
    xdotool(&["click", "3"]);
    let popup = menu(&window, "Browse single photo");
    expect_actions(
        &popup,
        &["view-target", "copy-image", "copy-path", "trash-file"],
        &["compare-selected"],
    );
    assert_eq!(selected(&selection).len(), 1);
    window.clipboard().set_text("before Browse copy");
    activate(&window, "copy-image");
    assert_clipboard_image(&window, photo);
    close_menu(&popup);

    let preview = named(&window, "browser-selected-preview");
    until("confirmed selected preview", || {
        preview.is_mapped() && preview.is_focusable()
    });
    cancel_secondary(&window, &native, &preview);
    assert!(preview.grab_focus());
    copy_shortcut(&window, photo);
    for chord in ["ctrl+Menu", "alt+Menu", "ctrl+shift+F10", "alt+shift+F10"] {
        xdotool(&["key", chord]);
        settle(&window);
        assert!(popovers(&window).iter().all(|p| !p.is_mapped()), "{chord}");
    }
    for chord in ["Menu", "shift+F10", "secondary"] {
        assert!(preview.grab_focus());
        if chord == "secondary" {
            point_at(&native, &preview);
            xdotool(&["click", "3"]);
        } else {
            xdotool(&["key", chord]);
        }
        let popup = menu(&window, "Selected Preview");
        expect_actions(&popup, &["view-target", "copy-path"], &["compare-selected"]);
        xdotool(&["key", "ctrl+f"]);
        settle(&window);
        assert!(popup.is_mapped() && !named(&window, "browser-search").has_focus());
        activate(&window, "copy-path");
        assert_clipboard_text(&window, original.to_str().unwrap());
        close_menu(&popup);
    }
    check_missing_favorite(&window, &native, &fixtures.root.join("gone"));
    check_file_actions(&window, &native, &grid, &fixtures);
    until("Browse relists after confirmed Trash", || {
        selection.n_items() == 4
    });

    cancel_secondary(&window, &native, &tile(&grid, "browser-tile", "folder"));
    point_at(&native, &tile(&grid, "browser-tile", "folder"));
    xdotool(&["click", "3"]);
    let popup = menu(&window, "Browse folder");
    assert!(!copy.is_enabled());
    expect_actions(
        &popup,
        &["open-directory", "copy-path"],
        &["copy-image", "rename-file", "trash-file"],
    );
    until("directory preflight accepted", || {
        window.lookup_action("open-directory").unwrap().is_enabled()
            && window.lookup_action("show-in-files").unwrap().is_enabled()
    });
    activate(&window, "copy-path");
    assert_clipboard_text(&window, fixtures.photos.join("folder").to_str().unwrap());
    close_menu(&popup);
    assert_eq!(
        selection.n_items(),
        4,
        "folder context menu must preserve the current listing"
    );

    point_at(&native, &a_tile());
    xdotool(&["click", "1"]);
    settle(&window);
    let b = tile(&grid, "browser-tile", "b.png");
    point_at(&native, &b);
    xdotool(&["keydown", "Control_L", "click", "1", "keyup", "Control_L"]);
    until("two-photo Browse selection", || {
        selected(&selection).len() == 2
    });
    let before = selected(&selection);
    assert!(!copy.is_enabled());
    xdotool(&["click", "3"]);
    let popup = menu(&window, "Browse multi-selection");
    expect_actions(
        &popup,
        &["compare-selected", "copy-path", "trash-file"],
        &["rename-file", "copy-image"],
    );
    assert_eq!(selected(&selection), before);
    activate(&window, "copy-path");
    assert_clipboard_text(
        &window,
        &format!(
            "{}\n{}",
            original.display(),
            fixtures.photos.join("b.png").display()
        ),
    );
    close_menu(&popup);

    assert_eq!(
        named(&window, "document-status")
            .downcast::<gtk::Label>()
            .unwrap()
            .text(),
        "2 paths copied"
    );
    let scroll = grid.ancestor(gtk::ScrolledWindow::static_type()).unwrap();
    let (x, y) = (scroll.width() as f32 / 2., scroll.height() as f32 - 12.);
    let picked = scroll
        .pick(f64::from(x), f64::from(y), gtk::PickFlags::DEFAULT)
        .expect("mapped empty area in the Browse scroller");
    let mut item = Some(picked);
    while let Some(widget) = item {
        assert!(
            !widget.has_css_class("browser-tile"),
            "empty area hit a tile"
        );
        item = widget.parent();
    }
    move_pointer(&native, &scroll, x, y);
    xdotool(&["mousedown", "3"]);
    settle(&window);
    assert_eq!(selected(&selection), before);
    assert!(popovers(&window).iter().all(|p| !p.is_mapped()));
    point_at(&native, &a_tile());
    settle(&window);
    xdotool(&["mouseup", "3"]);
    settle(&window);
    assert!(popovers(&window).iter().all(|p| !p.is_mapped()));
    move_pointer(&native, &scroll, x, y);
    xdotool(&["click", "3"]);
    let popup = menu(&window, "Browse empty area");
    expect_actions(
        &popup,
        &[
            "folder-refresh",
            "browser-view",
            "browser-sort",
            "browser-direction",
            "copy-path",
        ],
        &["trash-file", "rename-file"],
    );
    assert_eq!(selected(&selection), before);
    activate(&window, "copy-path");
    assert_clipboard_text(&window, fixtures.photos.to_str().unwrap());
    close_menu(&popup);

    activate(&window, "compare-selected");
    check_comparison(&window, &native, welcome, &fixtures.photos, &photos);
    let presenter = named(&window, "workspace-context-menu");
    activate(&window, "close");
    until("Comparison closed before window teardown", || {
        grid.is_mapped()
    });
    window.close();
    until("context presenter unparented on teardown", || {
        presenter.parent().is_none()
    });
    app.quit();
}

fn check_comparison(
    window: &adw::ApplicationWindow,
    native: &str,
    welcome: HeaderBounds,
    photos: &Path,
    images: &[gdk::MemoryTexture; 3],
) {
    let a = named(window, "comparison-a").downcast::<Canvas>().unwrap();
    let b = named(window, "comparison-b").downcast::<Canvas>().unwrap();
    until("Comparison pair has pixels", || {
        [&a, &b]
            .iter()
            .all(|pane| pane.is_mapped() && pane.texture().is_some())
    });
    assert!(b.grab_focus());
    copy_shortcut(window, &images[1]);
    check_header(window, welcome, "Comparison", Some("Browse"));
    check_count(window, 2);
    check_first(window, Some(("win.close", "Exit Compare")));
    named(window, "workspace-back")
        .downcast::<gtk::Button>()
        .unwrap()
        .emit_clicked();
    until("Comparison Back", || {
        named(window, "browser-grid").is_mapped()
    });
    xdotool(&["key", "alt+Right"]);
    until("Comparison Forward", || a.is_mapped() && b.is_mapped());
    let film = named(window, "browser-filmstrip")
        .downcast::<gtk::ListView>()
        .unwrap();
    let model = film.model().unwrap();
    until("Comparison filmstrip selects its two members", || {
        film.is_mapped() && model.n_items() == 3 && selected(&model) == [0, 1]
    });
    shortcut_command(window, "Compare Selected", "Clear");
    assert!(a.grab_focus());
    xdotool(&["key", "p"]);
    settle(window);
    assert!(a.is_mapped() && b.is_mapped());
    shortcut_command(window, "Compare Selected", "Reset action");
    let selection = selected(&model);
    let thumbnail = tile(&film, "film-tile", "d.png");
    cancel_secondary(window, native, &thumbnail);
    point_at(native, &thumbnail);
    xdotool(&["click", "3"]);
    let popup = menu(window, "unselected filmstrip photograph");
    expect_actions(
        &popup,
        &[
            "view-target",
            "edit-target",
            "copy-path",
            "filmstrip",
            "copy-image",
        ],
        &["rename-file", "trash-file", "compare-selected"],
    );
    assert!(thumbnail.has_css_class("context-focus"));
    assert_eq!(selected(&model), selection);
    assert!(
        a.is_mapped() && b.is_mapped(),
        "filmstrip context switched routes"
    );
    activate(window, "copy-path");
    assert_clipboard_text(window, photos.join("d.png").to_str().unwrap());
    close_menu(&popup);
    point_at(native, &thumbnail);
    xdotool(&["click", "3"]);
    let popup = menu(window, "filmstrip copy image");
    activate(window, "copy-image");
    assert_clipboard_image(window, &images[2]);
    close_menu(&popup);
    until("filmstrip target outline cleared", || {
        !thumbnail.has_css_class("context-focus")
    });
    assert_eq!(selected(&model), selection);

    let linked = named(window, "comparison-linked")
        .downcast::<gtk::ToggleButton>()
        .unwrap();
    assert!(linked.is_active());
    let percent = named(window, "comparison-percent");
    assert!(visualysium_desktop::workspace::set_stepper_value(
        &percent, 200.
    ));
    until("linked zoom makes both comparison panes pannable", || {
        [&a, &b].into_iter().all(|pane| {
            pane.inspection_view().can_pan(
                PHOTO_SIZE,
                [f64::from(pane.width()), f64::from(pane.height())],
                pane.scale_factor(),
            )
        })
    });
    assert!(b.grab_focus());
    let initial = [a.inspection_view().pan, b.inspection_view().pan];
    let threshold = a.settings().gtk_dnd_drag_threshold();
    let scale = a.scale_factor();
    let move_right = |pixels: i32| {
        xdotool(&[
            "mousemove_relative",
            "--",
            &(pixels * scale).to_string(),
            "0",
        ]);
    };

    point_at(native, &a);
    xdotool(&["mousedown", "3"]);
    move_right((threshold - 1).clamp(0, 1));
    settle(window);
    assert!(b.has_focus(), "secondary press changed panes");
    let mapped_while_pressed = popovers(window).iter().any(|popup| popup.is_mapped());
    xdotool(&["mouseup", "3"]);
    assert!(
        !mapped_while_pressed,
        "Comparison menu opened before release"
    );
    let popup = menu(window, "Comparison click below the GTK drag threshold");
    expect_actions(
        &popup,
        &[
            "view-target",
            "compare-overlay",
            "compare-overlay-off",
            "remove-pane",
            "close",
            "copy-image",
        ],
        &["trash-file"],
    );
    assert!(rows(&popup.menu_model().unwrap())
        .iter()
        .any(|row| { row.action == "win.remove-pane" && row.label == "Remove Pane A" }));
    assert_eq!([a.inspection_view().pan, b.inspection_view().pan], initial);
    window.clipboard().set_text("before pane copy");
    activate(window, "copy-image");
    assert_clipboard_image(window, &images[0]);
    close_menu(&popup);

    point_at(native, &a);
    xdotool(&["mousedown", "3"]);
    move_right(threshold + 40);
    settle(window);
    let mapped_while_dragging = popovers(window).iter().any(|popup| popup.is_mapped());
    xdotool(&["mouseup", "3"]);
    until("secondary drag pans the targeted pane", || {
        a.inspection_view().pan != initial[0]
    });
    settle(window);
    assert!(
        !mapped_while_dragging && popovers(window).iter().all(|popup| !popup.is_mapped()),
        "Comparison drag opened a context menu"
    );
    assert_eq!(
        b.inspection_view().pan,
        initial[1],
        "secondary drag panned the linked peer"
    );
    gtk::Widget::set_default_direction(gtk::TextDirection::Rtl);
    settle(window);
    assert!(a.compute_bounds(window).unwrap().x() > b.compute_bounds(window).unwrap().x());
    point_at(native, &b);
    xdotool(&["click", "3"]);
    let popup = menu(window, "RTL overlay");
    let action = window.lookup_action("compare-overlay").unwrap();
    until("both panes ready", || action.is_enabled());
    action.activate(Some(&"b-over-a".to_variant()));
    assert!(named(window, "comparison-overlay-left")
        .downcast::<gtk::ToggleButton>()
        .unwrap()
        .is_active());
    assert_eq!(action.state().unwrap().str(), Some("b-over-a"));
    action.activate(Some(&"off".to_variant()));
    close_menu(&popup);
    gtk::Widget::set_default_direction(gtk::TextDirection::Ltr);
    activate(window, "fullscreen");
    settle(window);
    point_at(native, &b);
    xdotool(&["click", "3"]);
    let popup = menu(window, "fullscreen Comparison");
    expect_actions(
        &popup,
        &["fullscreen", "close"],
        &[
            "compare-linked",
            "compare-overlay",
            "compare-align-centers",
            "remove-pane",
        ],
    );
    close_menu(&popup);
    activate(window, "fullscreen");
    for path in [
        photos.join("d.png"),
        photos.parent().unwrap().join("fourth.png"),
    ] {
        if !path.exists() {
            fs::copy(photos.join("d.png"), &path).unwrap();
        }
        gtk::prelude::WidgetExt::activate_action(
            window,
            "win.open-file",
            Some(&gio::File::for_path(path).uri().to_variant()),
        )
        .unwrap();
    }
    check_count(window, 4);
    let c = named(window, "comparison-c");
    let d = named(window, "comparison-d").downcast::<Canvas>().unwrap();
    until("pane D ready", || d.is_mapped() && d.texture().is_some());
    point_at(native, &d);
    xdotool(&["click", "3"]);
    let popup = menu(window, "remove D");
    activate(window, "remove-pane");
    close_menu(&popup);
    check_count(window, 3);
    until("removing D clamps focus to C", || {
        c.has_focus() && !d.is_mapped()
    });
}
