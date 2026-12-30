use super::inspector::{body, heading};
use super::tools::choice;
use super::*;
use crate::preferences::{EditAcceleration, Preferences, Theme, UiRenderer, CURRENT};

impl Workspace {
    pub(super) fn apply_theme_to(&self, root: &gtk::Box) {
        for (index, class) in crate::app::THEME_CLASSES.into_iter().enumerate() {
            if index == CURRENT.get().theme as usize {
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
        crate::app::refresh_palette(CURRENT.get().theme as usize);
        self.refresh_theme_widgets();
    }

    pub(super) fn refresh_theme_widgets(&self) {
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
        self.welcome_theme_cell.set(CURRENT.get().theme as u32);
        self.welcome_backdrop.queue_draw();
    }
    fn change_preferences(&self, update: impl FnOnce(&mut Preferences)) {
        let mut preferences = CURRENT.get();
        update(&mut preferences);
        CURRENT.set(preferences);
        if let Err(error) = preferences.save() {
            self.message(&format!("Could not save preferences. {error}"));
        }
    }

    fn performance_preferences(self: &Rc<Self>, dialog: &adw::Window, page: &gtk::Box) {
        let renderer_labels = [
            "CPU · GPU-Safe (Default)",
            "System Automatic",
            "OpenGL (Hardware)",
            "Vulkan (Hardware)",
        ];
        let renderer = choice(page, "UI Renderer", &renderer_labels);
        renderer.set_widget_name("preferences-ui-renderer");
        renderer.set_selected(CURRENT.get().ui_renderer as u32);
        let renderer_status = body("");
        renderer_status.set_widget_name("preferences-ui-renderer-status");
        page.append(&renderer_status);
        page.append(&body("Applies on next launch. Overridden by GSK_RENDERER."));

        let acceleration = choice(
            page,
            "Edit Acceleration",
            &["Auto · GPU when free", "Always GPU", "CPU Only"],
        );
        acceleration.set_widget_name("preferences-edit-acceleration");
        acceleration.set_selected(CURRENT.get().edit_acceleration as u32);
        let edit_status = body("");
        edit_status.set_widget_name("preferences-edit-backend-status");
        self.edit_backend_status.set(Some(&edit_status));
        set_label(
            &edit_status,
            self.worker.borrow().edit_backend_state().label(),
        );
        page.append(&edit_status);
        page.append(&body(
            "Applies on next launch. Overridden by VISUALYSIUM_FORCE_CPU.",
        ));

        let weak = Rc::downgrade(self);
        renderer.connect_selected_notify(move |selector| {
            if let Some((ui, value)) = weak
                .upgrade()
                .zip(UiRenderer::ALL.get(selector.selected() as usize))
            {
                ui.change_preferences(|preferences| preferences.ui_renderer = *value);
            }
        });
        let weak = Rc::downgrade(self);
        acceleration.connect_selected_notify(move |selector| {
            if let Some((ui, value)) = weak
                .upgrade()
                .zip(EditAcceleration::ALL.get(selector.selected() as usize))
            {
                ui.change_preferences(|preferences| preferences.edit_acceleration = *value);
            }
        });
        let weak = Rc::downgrade(self);
        let sync_renderer = Rc::new(move || {
            let Some(ui) = weak.upgrade() else { return };
            let requested = CURRENT.get().ui_renderer;
            let realized = ui.window.renderer().map(|renderer| renderer.type_());
            let active = match realized.map(|kind| kind.name()) {
                Some("GskCairoRenderer") => "Cairo (CPU)",
                Some("GskNglRenderer") => "NGL (OpenGL)",
                Some("GskGLRenderer" | "GskGlRenderer") => "OpenGL",
                Some("GskVulkanRenderer") => "Vulkan",
                Some(other) => other,
                None => "Unavailable",
            };
            set_label(
                &renderer_status,
                &format!(
                    "Requested: {} · Active: {active}",
                    renderer_labels[requested as usize]
                ),
            );
        });
        let update = sync_renderer.clone();
        dialog.connect_map(move |_| update());
        renderer.connect_selected_notify(move |_| sync_renderer());
    }
    pub(super) fn preferences_dialog(self: &Rc<Self>) {
        let (dialog, content, _) = self.workflow_window("Preferences", 720, 560);
        let labels = ["Appearance", "Shortcuts", "Recovery", "Performance"];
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
        observe_layout(&dialog, move |dialog| {
            if let (Some(side), Some(cat)) = (side.upgrade(), cat.upgrade()) {
                let wide = dialog.width() >= 680;
                set_visible(&side, wide);
                set_visible(&cat, !wide);
            }
        });
        let page = &pages[0];
        let theme = choice(page, "Theme", &["Dark", "Gray", "Light", "System"]);
        theme.set_widget_name("preferences-theme");
        theme.set_selected(CURRENT.get().theme as u32);
        let weak = Rc::downgrade(self);
        theme.connect_selected_notify(move |d| {
            if let Some((ui, value)) = weak.upgrade().zip(Theme::ALL.get(d.selected() as usize)) {
                ui.change_preferences(|preferences| preferences.theme = *value);
                ui.refresh_theme();
            }
        });
        page.append(&body("Your theme is saved across launches."));
        if let Some(texture) = self.tabs.borrow().active().and_then(|t| t.current.clone()) {
            let picture = gtk::Picture::for_paintable(&texture);
            picture.set_can_shrink(true);
            picture.set_size_request(240, 144);
            picture.set_halign(gtk::Align::Start);
            set_deferred_tooltip(
                &picture,
                "Current local editor image · appearance reference",
            );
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
        self.performance_preferences(&dialog, &pages[3]);
        dialog.present();
    }
}
