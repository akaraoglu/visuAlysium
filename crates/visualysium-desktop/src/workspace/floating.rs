//! Canvas-local instruments. Session layout belongs to the workspace, never the document.
use super::instruments::widgets;
use super::*;

#[derive(Default)]
pub(super) struct InstrumentState {
    pub visible: Cell<bool>,
}

fn keep_hud(hover: bool, focus: bool, gesture: bool, idle: Duration) -> bool {
    hover || focus || gesture || idle < Duration::from_millis(1500)
}

impl Workspace {
    pub(super) fn image_info_checks(&self) -> (bool, bool) {
        (
            self.instruments[1].visible.get(),
            self.instruments[2].visible.get(),
        )
    }

    pub(super) fn populate_image_action_bar(self: &Rc<Self>) {
        let row = &self.image_actions;
        for (id, label, icon) in [
            ("undo", "Undo", "edit-undo-symbolic"),
            ("redo", "Redo", "edit-redo-symbolic"),
        ] {
            let button = self.button(id, Some(icon));
            button.set_widget_name(&format!("image-{id}"));
            button.update_property(&[gtk::accessible::Property::Label(label)]);
            row.append(&button);
        }
        row.append(&self.edit_actions);
        row.append(&comparison::action_spacer());
        let toggle = |button: &gtk::CheckButton, name, action| {
            button.set_widget_name(name);
            button.set_action_name(Some(&format!("win.{action}")));
            row.append(button);
        };
        toggle(&self.image_histogram, "image-histogram", "histogram");
        self.image_exif
            .set_tooltip_text(Some("Show EXIF and image facts"));
        toggle(&self.image_exif, "image-properties-toggle", "properties");
        self.filmstrip_toggle
            .set_widget_name("image-filmstrip-toggle");
        self.filmstrip_toggle.set_action_name(Some("win.filmstrip"));
        self.filmstrip_toggle
            .update_property(&[gtk::accessible::Property::Label("Filmstrip")]);
        let strip_face = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let strip_icon = gtk::Image::from_icon_name("view-grid-symbolic");
        strip_icon.set_pixel_size(16);
        strip_face.append(&strip_icon);
        strip_face.append(&self.filmstrip_label);
        self.filmstrip_toggle.set_child(Some(&strip_face));
        self.compact_filmstrip_toggle(self.client_width() < 1100);
        row.append(&self.filmstrip_toggle);
        row.append(&self.image_guides);
        toggle(&self.image_inspector, "image-inspector-toggle", "inspector");
    }

    pub(super) fn compact_filmstrip_toggle(&self, compact: bool) {
        self.filmstrip_label.set_visible(!compact);
        if compact {
            self.filmstrip_toggle.add_css_class("compact-toggle");
        } else {
            self.filmstrip_toggle.remove_css_class("compact-toggle");
        }
    }

    pub(super) fn ensure_guides_popover(self: &Rc<Self>) {
        if self.image_guides.popover().is_some() {
            return;
        }
        let panel = gtk::Box::new(gtk::Orientation::Vertical, 8);
        panel.set_widget_name("panel-guides");
        self.navigation_instruments(&panel);
        let popover = gtk::Popover::new();
        popover.set_child(Some(&panel));
        self.image_guides.set_popover(Some(&popover));
        self.refresh_guide_list();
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
        controls.append(&self.zoom);
        controls.append(&gtk::Label::new(Some("%")));
        // The native SpinButton already supplies the single −/+ pair, as
        // well as percentage entry, arrow keys and range accessibility.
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
        self.hud_activity.set(Instant::now());
        self.hud.set_reveal_child(true);
    }

    pub(super) fn sync_fullscreen_chrome(&self) {
        let fullscreen = self.window.is_fullscreen();
        let editor = self.pages.visible_child_name().as_deref() == Some("editor");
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

    pub(super) fn pulse_hud(&self) {
        if self.header.is_visible() {
            self.header_slot.set_height_request(
                self.header
                    .measure(gtk::Orientation::Vertical, self.window.width())
                    .1
                    .max(48),
            );
        }
        let automatic = self.viewer.get() || self.window.is_fullscreen();
        let focus = gtk::prelude::GtkWindowExt::focus(&self.window).is_some_and(|w| {
            w == self.hud || w.is_ancestor(&self.hud) || w.is_ancestor(&self.header)
        });
        let mut chrome = widgets(self.hud.upcast_ref());
        chrome.extend(widgets(self.header.upcast_ref()));
        let popover = chrome
            .iter()
            .any(|w| w.is::<gtk::Popover>() && w.is_visible());
        if self.hud_hover.get()
            || focus
            || popover
            || self.drag_active.get()
            || self.local_drag.get().is_some()
        {
            self.hud_activity.set(Instant::now());
        }
        let visible = !automatic
            || keep_hud(
                self.hud_hover.get(),
                focus || popover,
                self.drag_active.get() || self.local_drag.get().is_some(),
                self.hud_activity.get().elapsed(),
            );
        self.hud.set_reveal_child(visible);
        self.sync_zoom_presets();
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
            self.image_guides.set_popover(None::<&gtk::Popover>);
            self.active_tool.set("navigate");
            self.start_local_tool("navigate");
        } else {
            self.build_tools();
            self.ensure_guides_popover();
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
            if id == "viewer" || id == "inspector" {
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
                let visible = &self.instruments[if id == "histogram" { 1 } else { 2 }].visible;
                visible.set(!visible.get());
            }
            "curve-visibility" => {
                if self.photo_curves_open() {
                    self.set_photo_curves_open(false);
                } else {
                    self.select_tool("curves");
                }
                self.update_instrument_actions();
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
                "curve-visibility" => !self.viewer.get() && self.photo_curves_open(),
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
