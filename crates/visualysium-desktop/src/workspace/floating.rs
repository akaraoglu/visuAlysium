//! Canvas-local instruments. Session layout belongs to the workspace, never the document.
use super::instruments::widgets;
use super::*;

const HUD_IDLE: Duration = Duration::from_millis(1500);

fn keep_hud(hover: bool, focus: bool, gesture: bool, idle: Duration) -> bool {
    hover || focus || gesture || idle < HUD_IDLE
}

impl Workspace {
    pub(super) fn image_info_checks(&self) -> (bool, bool) {
        (self.histogram_visible.get(), self.properties_visible.get())
    }

    pub(super) fn populate_image_action_bar(self: &Rc<Self>) {
        let row = &self.image_actions;
        for (id, label, icon) in [
            ("redo", "Redo", "edit-redo-symbolic"),
            ("undo", "Undo", "edit-undo-symbolic"),
        ] {
            let button = self.button(id, Some(icon));
            button.set_widget_name(&format!("image-{id}"));
            button.update_property(&[gtk::accessible::Property::Label(label)]);
            self.edit_actions.prepend(&button);
        }
        row.append(&self.comparison_filenames_revealer);
        let toggle = |button: &gtk::ToggleButton, name, action| {
            button.add_css_class("flat");
            button.add_css_class("bar-toggle");
            button.set_widget_name(name);
            button.set_action_name(Some(&format!("win.{action}")));
            row.append(button);
        };
        toggle(&self.image_histogram, "image-histogram", "histogram");
        set_deferred_tooltip(&self.image_exif, "Show EXIF and image facts");
        toggle(&self.image_exif, "image-properties-toggle", "properties");
        set_deferred_tooltip(&self.image_smoothing, "Smooth preview interpolation");
        toggle(&self.image_smoothing, "image-smoothing", "smoothing");
        self.image_keep_view.add_css_class("flat");
        self.image_keep_view.add_css_class("bar-toggle");
        self.image_keep_view.set_widget_name("image-keep-view");
        self.image_keep_view.set_focus_on_click(false);
        self.image_keep_view.set_action_name(Some("win.keep-view"));
        set_deferred_tooltip(
            &self.image_keep_view,
            "Keep current zoom and pan when switching photos",
        );
        self.compact_action_bar(self.client_width());
    }

    pub(super) fn compact_action_bar(&self, width: i32) {
        let compact = (1..976).contains(&width);
        self.comparison.back_label.set_visible(!compact);
        if compact {
            self.comparison.back.add_css_class("compact-toggle");
            self.comparison.names.add_css_class("compact-toggle");
        } else {
            self.comparison.back.remove_css_class("compact-toggle");
            self.comparison.names.remove_css_class("compact-toggle");
        }
    }
    pub(super) fn build_floating_controls(self: &Rc<Self>) {
        let controls = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        for (id, name, icon) in [
            ("previous-image", "viewer-previous", "go-previous-symbolic"),
            ("next-image", "viewer-next", "go-next-symbolic"),
        ] {
            let button = self.button(id, Some(icon));
            button.set_widget_name(name);
            button.update_property(&[gtk::accessible::Property::Label(actions::get(id).label)]);
            controls.append(&button);
        }
        self.zoom.set_widget_name("zoom-percent");
        controls.append(self.zoom.root());
        let separator = gtk::Separator::new(gtk::Orientation::Vertical);
        controls.append(&separator);
        let fit = self.button("fit", None);
        fit.set_widget_name("viewer-fit");
        fit.set_label("Fit");
        controls.append(&fit);
        let actual = self.button("actual", None);
        actual.set_widget_name("viewer-actual");
        actual.set_label("100%");
        controls.append(&actual);
        let fullscreen = self.button("fullscreen", Some("view-fullscreen-symbolic"));
        fullscreen.set_widget_name("viewer-fullscreen");
        fullscreen.update_property(&[gtk::accessible::Property::Label("Fullscreen")]);
        controls.append(&fullscreen);
        let capsule = comparison::scrollable_row(&controls, "viewer-zoom-controls");
        capsule.add_css_class("zoom-hud");
        capsule.set_margin_start(8);
        capsule.set_margin_end(8);
        let style = adw::StyleManager::default();
        let capsule_ref = capsule.downgrade();
        let sync_polarity = move |style: &adw::StyleManager| {
            if let Some(capsule) = capsule_ref.upgrade() {
                let dark = match crate::app::legacy_high_contrast() {
                    Some(crate::app::LegacyContrast::Dark) => true,
                    Some(crate::app::LegacyContrast::Light) => false,
                    None => style.is_dark(),
                };
                if dark {
                    capsule.add_css_class("dark-polarity");
                } else {
                    capsule.remove_css_class("dark-polarity");
                }
            }
        };
        sync_polarity(&style);
        let polarity_handler = Cell::new(Some(style.connect_dark_notify(sync_polarity)));
        capsule.connect_destroy(move |_| {
            if let Some(handler) = polarity_handler.take() {
                style.disconnect(handler);
            }
        });
        self.hud.set_child(Some(&capsule));
        let weak = Rc::downgrade(self);
        self.window.connect_focus_widget_notify(move |_| {
            let weak = weak.clone();
            glib::idle_add_local_once(move || {
                if let Some(ui) = weak.upgrade().filter(|ui| ui.hud.reveals_child()) {
                    ui.hud_activity.set(Instant::now());
                    ui.schedule_pulse();
                }
            });
        });
        let weak = Rc::downgrade(self);
        let pinned = Cell::new(false);
        observe_layout(&self.hud, move |_| {
            if let Some(ui) = weak.upgrade().filter(|ui| {
                ui.hud.reveals_child() && (ui.viewer.get() || ui.window.is_fullscreen())
            }) {
                let interacting = ui.hud_interacting();
                if pinned.replace(interacting) != interacting {
                    ui.hud_activity.set(Instant::now());
                    ui.schedule_pulse();
                }
            }
        });
        let weak = Rc::downgrade(self);
        self.hud.connect_map(move |_| {
            let weak = weak.clone();
            glib::idle_add_local_once(move || {
                if let Some(ui) = weak.upgrade() {
                    ui.schedule_pulse();
                }
            });
        });
        let motion = gtk::EventControllerMotion::new();
        let weak = Rc::downgrade(self);
        motion.connect_enter(move |_, _, _| {
            if let Some(ui) = weak.upgrade() {
                ui.hud_hover.set(true);
                ui.reveal_hud();
            }
        });
        let weak = Rc::downgrade(self);
        motion.connect_leave(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.hud_hover.set(false);
                ui.reveal_hud();
            }
        });
        capsule.add_controller(motion);
        let exit_motion = gtk::EventControllerMotion::new();
        let weak = Rc::downgrade(self);
        exit_motion.connect_leave(move |_| {
            if let Some(ui) = weak.upgrade() {
                if !ui.fullscreen_exit.has_focus() {
                    ui.fullscreen_exit.set_visible(false);
                }
            }
        });
        self.fullscreen_exit.add_controller(exit_motion);
        let canvas_motion = gtk::EventControllerMotion::new();
        let weak = Rc::downgrade(self);
        canvas_motion.connect_motion(move |_, _, y| {
            if let Some(ui) = weak.upgrade() {
                if ui.window.is_fullscreen() && y <= 12. {
                    ui.fullscreen_exit.set_visible(true);
                } else if y > 40. && !ui.fullscreen_exit.has_focus() {
                    ui.fullscreen_exit.set_visible(false);
                }
                if !ui.viewer.get() || y >= f64::from(ui.canvas_overlay.height() - 64) {
                    ui.reveal_hud();
                }
            }
        });
        self.canvas_overlay.add_controller(canvas_motion);
        self.refresh_image_info();
        self.update_instrument_actions();
    }

    pub(super) fn reveal_hud(&self) {
        let has_photo = self.tabs.borrow().active().is_some();
        let editor = self.is_single_view();
        let show = editor && has_photo;
        if !show {
            set_visible(&self.hud, false);
            return;
        }
        self.hud_activity.set(Instant::now());
        // Reveal before mapping from hidden state so GTK maps child controls
        // synchronously on frame 0 instead of deferring them to a transition tick.
        if !self.hud.reveals_child() {
            self.hud.set_reveal_child(true);
        }
        set_visible(&self.hud, true);
        self.sync_zoom_presets();
        self.schedule_pulse();
    }

    pub(super) fn sync_hud_visibility(&self) {
        let has_photo = self.tabs.borrow().active().is_some();
        let show = self.is_single_view() && has_photo;
        let was_visible = self.hud.is_visible();
        if !show {
            set_visible(&self.hud, false);
            return;
        }
        if !was_visible || (!self.viewer.get() && !self.window.is_fullscreen()) {
            self.hud_activity.set(Instant::now());
            if !self.hud.reveals_child() {
                self.hud.set_reveal_child(true);
            }
        }
        set_visible(&self.hud, true);
        self.sync_zoom_presets();
        self.schedule_pulse();
    }

    pub(super) fn sync_fullscreen_chrome(&self) {
        let fullscreen = self.window.is_fullscreen();
        let editor = self.is_single_view();
        if fullscreen && editor {
            self.fullscreen_focus.replace(
                gtk::prelude::GtkWindowExt::focus(&self.window).map(|focus| focus.downgrade()),
            );
            self.fullscreen_rail.set(self.rail.is_visible());
        }
        self.header.set_visible(!fullscreen);
        self.header_slot.set_visible(!fullscreen);
        self.status_row.set_visible(!fullscreen);
        self.fullscreen_exit.set_visible(false);
        if fullscreen && editor {
            self.rail.set_visible(false);
            self.canvas.grab_focus();
        } else if !fullscreen && editor {
            self.rail
                .set_visible(self.fullscreen_rail.get() && !self.viewer.get());
        }
        self.update_status();
        self.sync_filmstrip();
        self.reveal_hud();
        if !fullscreen {
            if let Some(focus) = self
                .fullscreen_focus
                .take()
                .and_then(|focus| focus.upgrade())
            {
                if editor && focus.is_mapped() {
                    focus.grab_focus();
                }
            }
        }
    }

    pub(super) fn sync_zoom_presets(&self) {
        let tabs = self.tabs.borrow();
        let Some(tab) = tabs.active() else { return };
        for (id, button) in self.buttons.borrow().iter() {
            let selected = match id.as_str() {
                "fit" => tab.view().fit,
                "actual" => !tab.view().fit && self.actual_tabs.borrow().contains(&tab.id),
                _ => continue,
            };
            if button.has_css_class("checked-preset") == selected {
                continue;
            }
            if selected {
                button.add_css_class("checked-preset");
            } else {
                button.remove_css_class("checked-preset");
            }
            button.update_state(&[gtk::accessible::State::Pressed(if selected {
                gtk::AccessibleTristate::True
            } else {
                gtk::AccessibleTristate::False
            })]);
        }
    }

    pub(super) fn hud_deadline(&self) -> Option<Instant> {
        (self.hud.is_mapped()
            && self.hud.reveals_child()
            && (self.viewer.get() || self.window.is_fullscreen())
            && !self.hud_interacting())
        .then(|| self.hud_activity.get() + HUD_IDLE)
    }

    fn hud_interacting(&self) -> bool {
        let focus = gtk::prelude::GtkWindowExt::focus(&self.window).is_some_and(|w| {
            w == self.hud || w.is_ancestor(&self.hud) || w.is_ancestor(&self.header)
        });
        let mut chrome = widgets(self.hud.upcast_ref());
        chrome.extend(widgets(self.header.upcast_ref()));
        let popover = chrome
            .iter()
            .any(|w| w.is::<gtk::Popover>() && w.is_visible());
        self.hud_hover.get()
            || focus
            || popover
            || self.drag_active.get()
            || self.local_drag.get().is_some()
    }

    pub(super) fn pulse_hud(&self) {
        if self.hud_deadline().is_some()
            && !keep_hud(false, false, false, self.hud_activity.get().elapsed())
        {
            self.hud.set_reveal_child(false);
        }
    }

    pub(super) fn set_viewer(self: &Rc<Self>, viewer: bool) {
        if self.viewer.get() == viewer {
            return;
        }
        let header_focused = self.edit_image.has_focus();
        if !self.finish_input() {
            return;
        }
        if !viewer && self.prepare_view(PrepareAction::Tool("photography")) {
            return;
        }
        self.apply_viewer(viewer);
        if header_focused {
            self.edit_image.grab_focus();
        }
    }

    pub(super) fn apply_viewer(self: &Rc<Self>, viewer: bool) {
        if self.viewer.get() == viewer {
            return;
        }
        if viewer {
            if ["crop", "rotate", "resize", "transform"].contains(&self.active_tool.get()) {
                self.reset_geometry(self.active_tool.get());
            }
            self.active_tool.set("navigate");
            self.start_local_tool("navigate");
        } else {
            self.build_tools();
            self.active_tool.set("photography");
            self.start_local_tool("photography");
            self.tool_pages.set_visible_child_name("photography");
            self.selected_action_pages.set_visible_child_name("photo");
            self.inspector_pages
                .set_visible_child_name("selected-action");
        }
        self.viewer.set(viewer);
        if viewer {
            self.holding_before.set(false);
            if self.drag_wipe.replace(false) {
                self.drag_active.set(false);
                self.canvas.set_cursor_from_name(None);
            }
            self.wipe_horizontal.set(false);
            if let Some(tab) = self.tabs.borrow_mut().active_mut() {
                tab.comparison = 0;
                tab.wipe = 0.50;
            }
            self.canvas.set_comparison(0, 0.50);
            self.canvas.set_wipe_horizontal(false);
            self.sync_canvas();
            if self.comparison_grip.has_focus() {
                self.canvas.grab_focus();
            }
            self.update_comparison_overlay();
        }
        self.update_image_toggle();
        self.clear_viewer_arrow_hold();
        if viewer {
            self.hud.add_css_class("viewer-zoom");
        } else {
            self.hud.remove_css_class("viewer-zoom");
        }
        self.panels_hidden.set(false);
        self.rail
            .set_visible(!viewer && !self.window.is_fullscreen());
        self.layout_inspector();
        self.show_inspector(!viewer && !self.split.is_collapsed());
        // A closed drawer on entry retains the default visible dock on widening.
        self.dock_visible.set(!viewer);
        for (id, button) in self.buttons.borrow().iter() {
            if id == "viewer" {
                button.set_visible(!viewer);
            }
            if id == "editor" {
                button.set_label(if viewer { "Viewer" } else { "Editing" });
            }
        }
        self.sync_filmstrip();
        self.rebuild_inspector();
        self.refresh_image_info();
        self.update_instrument_actions();
        self.update_tool_presentation();
        self.update_actions();
        self.update_status();
        self.reveal_hud();
        self.warm_adjacent_photos();
    }

    pub(super) fn reset_session_layout(&self) {
        self.manual_dock_width.set(None);
        self.layout_inspector();
        self.panels_hidden.set(false);
        self.rail.set_visible(true);
        self.show_inspector(!self.split.is_collapsed());
        self.dock_visible.set(true);
        self.last_size.set((0, 0, 0));
    }

    pub(super) fn instrument_command(self: &Rc<Self>, id: &str) {
        match id {
            "viewer" => self.set_viewer(!self.viewer.get()),
            "edit-image" => self.set_viewer(false),
            "histogram" | "properties" => {
                let visible = if id == "histogram" {
                    &self.histogram_visible
                } else {
                    &self.properties_visible
                };
                visible.set(!visible.get());
            }
            "smoothing" => {
                let next = !self.preview_smoothing.get();
                self.preview_smoothing.set(next);
                self.canvas.set_preview_smoothing(next);
                self.update_instrument_actions();
                return;
            }
            "keep-view" => {
                self.keep_view.set(!self.keep_view.get());
                self.update_instrument_actions();
                self.warm_adjacent_photos();
                return;
            }
            _ => unreachable!("unknown image instrument action"),
        }
        self.refresh_image_info();
        self.update_instrument_actions();
    }

    pub(super) fn update_instrument_actions(&self) {
        for (id, action) in self.actions.borrow().iter() {
            let state = match id.as_str() {
                "viewer" => self.viewer.get(),
                "histogram" => self.image_info_checks().0,
                "properties" => self.image_info_checks().1,
                "smoothing" => self.preview_smoothing.get(),
                "keep-view" => self.keep_view.get(),
                _ => continue,
            };
            action.set_state(&state.to_variant());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hud_retains_native_focus_pointer_and_active_gestures() {
        let idle = Duration::from_secs(2);
        assert!(!keep_hud(false, false, false, idle));
        assert!(keep_hud(false, false, false, Duration::from_millis(1499)));
        assert!(!keep_hud(false, false, false, Duration::from_millis(1500)));
        for [hover, focus, gesture] in [
            [true, false, false],
            [false, true, false],
            [false, false, true],
        ] {
            assert!(keep_hud(hover, focus, gesture, idle));
        }
    }
}
