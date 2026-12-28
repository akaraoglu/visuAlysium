use super::inspector::{body, heading};
use super::tools::choice;
use super::*;

impl Workspace {
    pub(super) fn apply_theme_to(&self, root: &gtk::Box) {
        for (index, class) in crate::app::THEME_CLASSES.into_iter().enumerate() {
            if index == self.theme.get() as usize {
                root.add_css_class(class);
            } else {
                root.remove_css_class(class);
            }
        }
        if crate::app::effective_high_contrast() {
            root.add_css_class("high-contrast");
        } else {
            root.remove_css_class("high-contrast");
        }
        if crate::app::legacy_high_contrast().is_some() {
            root.add_css_class("legacy-high-contrast");
        } else {
            root.remove_css_class("legacy-high-contrast");
        }
    }
    pub(super) fn refresh_theme(&self) {
        crate::app::refresh_palette(self.theme.get() as usize);
        for window in gtk::Window::list_toplevels() {
            if let Ok(window) = window.downcast::<adw::Window>() {
                if let Some(root) = window.content().and_downcast::<gtk::Box>() {
                    if root.has_css_class("editor") {
                        self.apply_theme_to(&root);
                    }
                }
            }
        }
        if let Some(root) = self.window.content().and_downcast::<gtk::Box>() {
            self.apply_theme_to(&root);
        }
        let use_slate = matches!(self.theme.get(), 1 | 2)
            || (self.theme.get() == 3 && !adw::StyleManager::default().is_dark());
        if self.welcome_logo_slate.replace(use_slate) != use_slate {
            self.welcome_logo.queue_draw();
        }
    }
    fn set_theme(&self, theme: u32) {
        self.theme.set(theme);
        self.refresh_theme();
    }
    pub(super) fn preferences_dialog(self: &Rc<Self>) {
        let (dialog, content, _) = self.workflow_window("Preferences", 720, 560);
        let labels = ["Appearance", "Shortcuts", "Recovery"];
        let category = gtk::DropDown::from_strings(&labels);
        category.set_widget_name("preferences-category");
        category.update_property(&[gtk::accessible::Property::Label("Category")]);
        let root = dialog.content().and_downcast::<gtk::Box>().unwrap();
        let header = root.first_child().unwrap();
        let scroll = header.next_sibling().unwrap();
        let layout = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        let stack = gtk::Stack::new();
        stack.set_vhomogeneous(false);
        stack.set_hhomogeneous(false);
        let sidebar = gtk::StackSidebar::new();
        sidebar.set_stack(&stack);
        sidebar.set_width_request(160);
        sidebar.set_visible(dialog.default_width() >= 680);
        category.set_visible(!sidebar.is_visible());
        layout.append(&sidebar);
        scroll.set_hexpand(true);
        root.remove(&scroll);
        layout.append(&scroll);
        root.insert_child_after(&category, Some(&header));
        root.insert_child_after(&layout, Some(&category));
        content.append(&stack);
        let pages = labels.map(|label| {
            let page = gtk::Box::new(gtk::Orientation::Vertical, 12);
            page.append(&heading(label));
            stack.add_titled(&page, Some(label), label);
            page
        });
        let s = stack.downgrade();
        category.connect_selected_notify(move |c| {
            if let Some(s) = s.upgrade() {
                if let Some(label) = labels.get(c.selected() as usize) {
                    s.set_visible_child_name(label);
                }
            }
        });
        let cat = category.downgrade();
        stack.connect_visible_child_name_notify(move |s| {
            if let (Some(c), Some(name)) = (cat.upgrade(), s.visible_child_name()) {
                if let Some(at) = labels.iter().position(|l| *l == name) {
                    c.set_selected(at as u32);
                }
            }
        });
        let side = sidebar.downgrade();
        let cat = category.downgrade();
        dialog.add_tick_callback(move |dialog, _| {
            if let (Some(side), Some(cat)) = (side.upgrade(), cat.upgrade()) {
                let wide = dialog.width() >= 680;
                side.set_visible(wide);
                cat.set_visible(!wide);
            }
            glib::ControlFlow::Continue
        });
        let page = &pages[0];
        let theme = choice(page, "Theme", &["Dark", "Gray", "Light", "System"]);
        theme.set_widget_name("preferences-theme");
        theme.set_selected(self.theme.get());
        let weak = Rc::downgrade(self);
        theme.connect_selected_notify(move |d| {
            if let Some(ui) = weak.upgrade() {
                ui.set_theme(d.selected());
            }
        });
        page.append(&body("Applies until you quit."));
        if let Some(texture) = self.tabs.borrow().active().and_then(|t| t.current.clone()) {
            let picture = gtk::Picture::for_paintable(&texture);
            picture.set_can_shrink(true);
            picture.set_size_request(240, 144);
            picture.set_halign(gtk::Align::Start);
            picture.set_tooltip_text(Some("Current local editor image · appearance reference"));
            page.append(&picture);
        }
        let reset = gtk::Button::with_label("Reset session layout");
        let weak = Rc::downgrade(self);
        let status = body("");
        let feedback = status.downgrade();
        reset.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.reset_session_layout();
                ui.rebuild_inspector();
                ui.responsive();
                if let Some(feedback) = feedback.upgrade() {
                    feedback.set_text("Session layout reset.");
                }
            }
        });
        page.append(&reset);
        page.append(&status);
        let page = &pages[1];
        page.append(&body("Changes apply until you quit."));
        let open = gtk::Button::with_label("Open shortcut editor…");
        let weak = Rc::downgrade(self);
        open.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.shortcuts_dialog();
            }
        });
        page.append(&open);
        let page = &pages[2];
        let recovery = gtk::Button::with_label("Inspect recovery…");
        let weak = Rc::downgrade(self);
        recovery.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.recovery_dialog();
            }
        });
        page.append(&recovery);
        dialog.present();
    }
}
