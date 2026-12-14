//! Canvas-local instruments. Session layout belongs to the workspace, never the document.
use super::instruments::widgets;
use super::*;

#[derive(Clone, Copy)]
struct Layout {
    position: Option<[f64; 2]>,
    docked: bool,
    expanded: bool,
    pinned: bool,
    visible: bool,
}

pub(super) struct Instrument {
    pub host: gtk::Box,
    pub docked: Cell<bool>,
    pub expanded: Cell<bool>,
    pub visible: Cell<bool>,
    crowded: Cell<bool>,
    pinned: Cell<bool>,
    position: Cell<Option<[f64; 2]>>,
    move_origin: Cell<Option<Option<[f64; 2]>>>,
    sessions: Cell<[Layout; 2]>,
    opener: RefCell<Option<glib::WeakRef<gtk::Widget>>>,
}

impl Instrument {
    pub fn new(name: &str, visible: bool) -> Self {
        let host = gtk::Box::new(gtk::Orientation::Vertical, 0);
        host.set_widget_name(name);
        host.add_css_class("floating-instrument");
        host.set_halign(gtk::Align::Start);
        host.set_valign(gtk::Align::Start);
        host.set_visible(false);
        let layout = Layout {
            position: None,
            docked: false,
            expanded: true,
            pinned: false,
            visible,
        };
        Self {
            host,
            docked: Cell::new(false),
            expanded: Cell::new(true),
            visible: Cell::new(visible),
            crowded: Cell::new(false),
            pinned: Cell::new(false),
            position: Cell::new(None),
            move_origin: Cell::new(None),
            sessions: Cell::new([layout; 2]),
            opener: RefCell::new(None),
        }
    }

    fn layout(&self) -> Layout {
        Layout {
            position: self.position.get(),
            docked: self.docked.get(),
            expanded: self.expanded.get(),
            pinned: self.pinned.get(),
            visible: self.visible.get(),
        }
    }

    fn restore(&self, layout: Layout) {
        self.position.set(layout.position);
        self.docked.set(layout.docked);
        self.expanded.set(layout.expanded);
        self.pinned.set(layout.pinned);
        self.visible.set(layout.visible);
        self.move_origin.set(None);
        self.crowded.set(false);
    }

    pub fn is_expanded(&self) -> bool {
        self.expanded.get() && !self.crowded.get()
    }
}

// A fixed HUD shelf is excluded from instrument placement. Normalized positions
// survive resizing without accumulating clamp error.
fn placement(position: [f64; 2], canvas: [f64; 2], shell: [f64; 2]) -> [f64; 2] {
    let travel = [
        (canvas[0] - shell[0] - 32.).max(0.),
        (canvas[1] - shell[1] - 88.).max(0.),
    ];
    [
        16. + position[0].clamp(0., 1.) * travel[0],
        16. + position[1].clamp(0., 1.) * travel[1],
    ]
}

fn normalized(pixel: [f64; 2], canvas: [f64; 2], shell: [f64; 2]) -> [f64; 2] {
    [
        ((pixel[0] - 16.) / (canvas[0] - shell[0] - 32.).max(1.)).clamp(0., 1.),
        ((pixel[1] - 16.) / (canvas[1] - shell[1] - 88.).max(1.)).clamp(0., 1.),
    ]
}

// Bodies may overlap, but neither shell may cover the other's title controls.
fn titles_clear(a: [f64; 4], b: [f64; 4], title_height: f64) -> bool {
    let overlaps = |a: [f64; 4], b: [f64; 4]| {
        a[0] < b[0] + b[2] && a[0] + a[2] > b[0] && a[1] < b[1] + b[3] && a[1] + a[3] > b[1]
    };
    !overlaps([a[0], a[1], a[2], title_height], b) && !overlaps(a, [b[0], b[1], b[2], title_height])
}

fn free_position(
    preferred: [f64; 2],
    canvas: [f64; 2],
    size: [f64; 2],
    occupied: &[[f64; 4]],
    title_height: f64,
) -> Option<[f64; 2]> {
    if size[0] > canvas[0] - 32. || size[1] > canvas[1] - 88. {
        return None;
    }
    let end = placement([1., 1.], canvas, size);
    let clear = |p: [f64; 2]| {
        occupied
            .iter()
            .all(|other| titles_clear([p[0], p[1], size[0], size[1]], *other, title_height))
    };
    if clear(preferred) {
        return Some(preferred);
    }
    // Try 16px shifts from the requested anchor, then all remaining safe slots.
    let axis = |start: f64, end: f64| {
        let mut values = vec![start];
        let mut next = start + 16.;
        while next < end {
            values.push(next);
            next += 16.;
        }
        values.push(end);
        let mut next = 16.;
        while next < start {
            values.push(next);
            next += 16.;
        }
        values
    };
    for y in axis(preferred[1], end[1]) {
        for x in axis(preferred[0], end[0]) {
            if clear([x, y]) {
                return Some([x, y]);
            }
        }
    }
    None
}

fn keep_hud(pinned: bool, hover: bool, focus: bool, gesture: bool, idle: Duration) -> bool {
    pinned || hover || focus || gesture || idle < Duration::from_millis(1500)
}

impl Workspace {
    pub(super) fn populate_image_action_bar(self: &Rc<Self>) {
        let row = &self.image_actions;
        let divider = || gtk::Separator::new(gtk::Orientation::Vertical);
        for (id, label, icon) in [
            ("undo", "Undo", "edit-undo-symbolic"),
            ("redo", "Redo", "edit-redo-symbolic"),
        ] {
            let button = self.button(id, Some(icon));
            button.set_widget_name(&format!("image-{id}"));
            button.update_property(&[gtk::accessible::Property::Label(label)]);
            row.append(&button);
        }
        let toggle = |button: &gtk::ToggleButton, name, action| {
            button.set_widget_name(name);
            button.set_action_name(Some(&format!("win.{action}")));
            self.buttons
                .borrow_mut()
                .push((String::from(action), button.clone().upcast()));
            row.append(button);
        };
        row.append(&divider());
        toggle(
            &gtk::ToggleButton::with_label("Histogram"),
            "image-histogram",
            "histogram",
        );
        toggle(
            &gtk::ToggleButton::with_label("Properties"),
            "image-properties-toggle",
            "properties",
        );
        toggle(&self.image_curves, "image-curves", "curve-visibility");
        row.append(&self.image_guides);
        row.append(&divider());
        toggle(
            &gtk::ToggleButton::with_label("Pin Zoom"),
            "image-pin-zoom",
            "hud-pin",
        );
        let reset = self.button("reset-layout", None);
        reset.set_widget_name("image-reset-layout");
        reset.set_label("Reset Layout");
        row.append(&reset);
        self.edit_actions.prepend(&divider());
        let inspector = self.button("inspector", Some("sidebar-show-symbolic"));
        inspector.set_widget_name("image-inspector-toggle");
        inspector.update_property(&[gtk::accessible::Property::Label("Inspector")]);
        self.edit_actions.append(&inspector);
        row.append(&self.edit_actions);

        let popover = gtk::Popover::new();
        self.image_guides.set_popover(Some(&popover));
        let host = self
            .tool_pages
            .parent()
            .and_downcast::<gtk::Box>()
            .expect("tool page host")
            .downgrade();
        let previous = Rc::new(RefCell::new(None));
        let weak = Rc::downgrade(self);
        let original_host = host.clone();
        let previous_page = previous.clone();
        popover.connect_show(move |popover| {
            let (Some(ui), Some(host)) = (weak.upgrade(), original_host.upgrade()) else {
                return;
            };
            if ui.active_tool.get() != "navigate" || ui.tool_pages.child_by_name("guides").is_none()
            {
                ui.select_tool("navigate");
            }
            if ui.active_tool.get() != "navigate" {
                popover.popdown();
                return;
            }
            let Some(panel) = ui.tool_pages.child_by_name("guides") else {
                return;
            };
            previous_page.replace(ui.tool_pages.visible_child_name());
            if let Some(scopes) = panel.last_child() {
                scopes.set_visible(false);
            }
            if let Some(guides) = panel.first_child().and_downcast::<gtk::Expander>() {
                guides.set_expanded(true);
            }
            ui.tool_pages.set_visible_child_name("guides");
            host.remove(&ui.tool_pages);
            popover.set_child(Some(&ui.tool_pages));
        });
        let weak = Rc::downgrade(self);
        popover.connect_closed(move |popover| {
            let (Some(ui), Some(host), Some(page)) =
                (weak.upgrade(), host.upgrade(), previous.take())
            else {
                return;
            };
            popover.set_child(gtk::Widget::NONE);
            host.append(&ui.tool_pages);
            if let Some(scopes) = ui
                .tool_pages
                .child_by_name("guides")
                .and_then(|panel| panel.last_child())
            {
                scopes.set_visible(true);
            }
            if ui.tool_pages.visible_child_name().as_deref() == Some("guides") {
                ui.tool_pages.set_visible_child_name(&page);
            }
        });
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
        for index in 1..3 {
            self.rebuild_information_instrument(index);
        }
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
                self.hud_pinned.get()[usize::from(self.viewer.get())],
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
        if !viewer && self.prepare_view(PrepareAction::Tool("navigate")) {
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
            self.tool_pages.set_visible_child_name("navigate");
            self.selected_action_pages.set_visible_child_name("tool");
            self.inspector_pages
                .set_visible_child_name("selected-action");
        }
        let old = usize::from(self.viewer.get());
        for instrument in &self.instruments {
            let mut sessions = instrument.sessions.get();
            sessions[old] = instrument.layout();
            instrument.sessions.set(sessions);
            instrument.restore(sessions[usize::from(viewer)]);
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
        self.held_viewer_arrow.set(None);
        self.stack.set_margin_bottom(if viewer { 0 } else { 64 });
        if viewer {
            self.hud.add_css_class("viewer-zoom");
        } else {
            self.hud.remove_css_class("viewer-zoom");
        }
        self.panels_hidden.set(false);
        self.rail
            .set_visible(!viewer && !self.window.is_fullscreen());
        self.show_inspector(false);
        for (id, button) in self.buttons.borrow().iter() {
            if id == "viewer" || id == "inspector" {
                button.set_visible(!viewer);
            }
            if id == "editor" {
                button.set_label(if viewer { "Viewer" } else { "Editing" });
            }
        }
        self.browser
            .filmstrip
            .set_visible(!viewer && self.browser.filmstrip_requested.get());
        self.rebuild_inspector();
        for index in 1..3 {
            self.rebuild_information_instrument(index);
        }
        self.update_instrument_actions();
        self.update_tool_presentation();
        self.update_actions();
        self.update_status();
        self.reveal_hud();
    }

    pub(super) fn instrument_command(self: &Rc<Self>, id: &str) {
        match id {
            "viewer" => self.set_viewer(!self.viewer.get()),
            "edit-image" => self.set_viewer(false),
            "hud-pin" => {
                let mut pinned = self.hud_pinned.get();
                let index = usize::from(self.viewer.get());
                pinned[index] = !pinned[index];
                self.hud_pinned.set(pinned);
                self.reveal_hud();
            }
            "reset-layout" => {
                for instrument in &self.instruments {
                    instrument.position.set(None);
                    instrument.docked.set(false);
                    instrument.expanded.set(true);
                    instrument.crowded.set(false);
                }
                self.dock_width.set(304);
                self.rebuild_inspector();
                for index in 1..3 {
                    self.rebuild_information_instrument(index);
                }
            }
            _ => {
                let index = match id {
                    "histogram" => 1,
                    "properties" => 2,
                    _ => 0,
                };
                let instrument = &self.instruments[index];
                let shown = !instrument.visible.get();
                if shown {
                    self.last_instrument.set(index);
                    instrument.crowded.set(false);
                    instrument.opener.replace(
                        gtk::prelude::GtkWindowExt::focus(&self.window).map(|w| w.downgrade()),
                    );
                    if self.window.width() <= 1280 {
                        for (other, shell) in self.instruments.iter().enumerate() {
                            if other != index
                                && shell.visible.get()
                                && !shell.pinned.get()
                                && !shell.docked.get()
                            {
                                shell.crowded.set(true);
                            }
                        }
                    }
                }
                instrument.visible.set(shown);
                self.rebuild_inspector();
                for index in 1..3 {
                    self.rebuild_information_instrument(index);
                }
                if !shown {
                    self.return_instrument_focus(index);
                }
            }
        }
        self.place_instruments();
        self.refresh_histogram();
        self.update_properties();
        self.update_instrument_actions();
    }

    fn return_instrument_focus(&self, index: usize) {
        if let Some(opener) = self.instruments[index]
            .opener
            .borrow()
            .as_ref()
            .and_then(glib::WeakRef::upgrade)
        {
            if opener.is_ancestor(&self.hud) {
                self.reveal_hud();
            }
            if opener.is_mapped() && opener.grab_focus() {
                return;
            }
        }
        self.canvas.grab_focus();
    }

    pub(super) fn update_instrument_actions(&self) {
        for (id, action) in self.actions.borrow().iter() {
            let state = match id.as_str() {
                "viewer" => self.viewer.get(),
                "histogram" => self.instruments[1].visible.get(),
                "properties" => self.instruments[2].visible.get(),
                "curve-visibility" => self.instruments[0].visible.get(),
                "hud-pin" => self.hud_pinned.get()[usize::from(self.viewer.get())],
                _ => continue,
            };
            action.set_state(&state.to_variant());
        }
    }

    pub(super) fn instrument_title(self: &Rc<Self>, index: usize) -> gtk::Box {
        let instrument = &self.instruments[index];
        let title = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        title.add_css_class("instrument-title");
        if index == 0 {
            title.set_widget_name("curve-title");
        }
        title.set_focusable(true);
        title.set_tooltip_text(Some(
            "Drag to move · Move: arrows, Shift+arrows · Enter accepts · Escape restores",
        ));
        let label = gtk::Label::new(Some(["Curves", "Histogram", "Image properties"][index]));
        label.set_hexpand(true);
        label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        label.set_width_chars(1);
        label.set_xalign(0.);
        label.add_css_class("heading");
        title.append(&label);
        let pin = gtk::ToggleButton::new();
        pin.set_icon_name("view-pin-symbolic");
        pin.set_active(instrument.pinned.get());
        pin.set_tooltip_text(Some("Pin visibility"));
        let weak = Rc::downgrade(self);
        pin.connect_toggled(move |button| {
            if let Some(ui) = weak.upgrade() {
                ui.instruments[index].pinned.set(button.is_active());
            }
        });
        title.append(&pin);
        let dock = gtk::Button::from_icon_name("sidebar-show-symbolic");
        dock.set_tooltip_text(Some(if instrument.docked.get() {
            "Float"
        } else {
            "Dock"
        }));
        title.append(&dock);
        let weak = Rc::downgrade(self);
        dock.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                if ui.finish_input() {
                    let shell = &ui.instruments[index];
                    shell.docked.set(!shell.docked.get());
                    shell.crowded.set(false);
                    ui.show_inspector(true);
                    ui.rebuild_instrument(index);
                }
            }
        });
        let expanded = instrument.is_expanded();
        let collapse = gtk::Button::from_icon_name(if expanded {
            "pan-up-symbolic"
        } else {
            "pan-down-symbolic"
        });
        collapse.set_widget_name("instrument-expand");
        let label = if expanded { "Collapse" } else { "Expand" };
        collapse.set_tooltip_text(Some(label));
        collapse.update_property(&[gtk::accessible::Property::Label(label)]);
        collapse.update_state(&[gtk::accessible::State::Expanded(Some(expanded))]);
        let weak = Rc::downgrade(self);
        collapse.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade().filter(|ui| ui.finish_input()) {
                let shell = &ui.instruments[index];
                shell.crowded.set(false);
                shell.expanded.set(!expanded);
                if !expanded {
                    ui.last_instrument.set(index);
                }
                ui.rebuild_instrument(index);
                if let Some(control) = widgets(shell.host.upcast_ref())
                    .into_iter()
                    .find(|widget| widget.widget_name() == "instrument-expand")
                {
                    control.grab_focus();
                }
            }
        });
        title.append(&collapse);
        let close = gtk::Button::from_icon_name("window-close-symbolic");
        close.set_tooltip_text(Some("Close instrument"));
        close.update_property(&[gtk::accessible::Property::Label("Close instrument")]);
        let weak = Rc::downgrade(self);
        close.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade().filter(|ui| ui.finish_input()) {
                let shell = &ui.instruments[index];
                shell.visible.set(false);
                shell.host.set_visible(false);
                ui.return_instrument_focus(index);
                ui.update_instrument_actions();
            }
        });
        title.append(&close);
        self.connect_instrument_move(index, &title);
        title
    }

    fn rebuild_instrument(self: &Rc<Self>, index: usize) {
        if index == 0 {
            self.rebuild_inspector();
        } else {
            self.rebuild_information_instrument(index);
        }
        self.place_instruments();
        self.refresh_histogram();
        self.update_properties();
    }

    fn rebuild_information_instrument(self: &Rc<Self>, index: usize) {
        let instrument = &self.instruments[index];
        clear_box(&instrument.host);
        instrument.host.append(&self.instrument_title(index));
        if instrument.is_expanded() {
            let body = gtk::Box::new(gtk::Orientation::Vertical, 12);
            body.add_css_class("instrument-body");
            if index == 1 {
                self.mount_histogram(&body);
            } else {
                let facts = gtk::Grid::builder()
                    .row_spacing(4)
                    .column_spacing(12)
                    .build();
                facts.set_widget_name("image-properties");
                for (row, field) in [
                    "File",
                    "Dimensions",
                    "Format",
                    "Color Space",
                    "Bit Depth",
                    "Size",
                    "Modified",
                    "Zoom",
                ]
                .into_iter()
                .enumerate()
                {
                    let label = gtk::Label::new(Some(field));
                    label.set_xalign(0.);
                    let value = gtk::Label::new(Some("—"));
                    value.set_xalign(if [1, 4, 5, 7].contains(&row) { 1. } else { 0. });
                    value.set_hexpand(true);
                    value.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
                    value.set_selectable(true);
                    value.add_css_class("numeric");
                    value.update_relation(&[gtk::accessible::Relation::LabelledBy(&[
                        label.upcast_ref()
                    ])]);
                    facts.attach(&label, 0, row as i32, 1, 1);
                    facts.attach(&value, 1, row as i32, 1, 1);
                }
                body.append(&facts);
            }
            let scroll = gtk::ScrolledWindow::builder()
                .hscrollbar_policy(gtk::PolicyType::Never)
                .vexpand(true)
                .child(&body)
                .build();
            instrument.host.append(&scroll);
        }
        self.mount_instrument(index);
        self.update_properties();
    }

    pub(super) fn mount_instrument(&self, index: usize) {
        let instrument = &self.instruments[index];
        let host = &instrument.host;
        let docked = instrument.docked.get();
        let in_dock = host.parent().as_ref() == Some(self.instrument_dock.upcast_ref());
        if docked != in_dock {
            if in_dock {
                self.instrument_dock.remove(host);
            } else if host.parent().is_some() {
                self.canvas_overlay.remove_overlay(host);
            }
            if docked {
                self.instrument_dock.append(host);
            } else {
                self.canvas_overlay.add_overlay(host);
                self.canvas_overlay.set_measure_overlay(host, false);
            }
        }
        host.set_halign(if docked {
            gtk::Align::Fill
        } else {
            gtk::Align::Start
        });
        host.set_margin_start(0);
        host.set_margin_top(0);
        host.set_visible(instrument.visible.get() && host.first_child().is_some());
        if docked {
            host.set_size_request(-1, if instrument.is_expanded() { 240 } else { 40 });
            host.remove_css_class("floating-instrument");
            host.add_css_class("docked-instrument");
        } else {
            host.remove_css_class("docked-instrument");
            host.add_css_class("floating-instrument");
        }
    }

    pub(super) fn update_properties(self: &Rc<Self>) {
        if !self.instruments[2].visible.get() || !self.instruments[2].is_expanded() {
            return;
        }
        let tabs = self.tabs.borrow();
        let source = tabs
            .active()
            .and_then(|tab| Some((tab.id, tab.source.clone()?)));
        if *self.properties_source.borrow() != source {
            self.properties_source.replace(source.clone());
            self.properties_info.take();
            if let Some(source) = source {
                let file = gio::File::for_path(&source.1);
                let weak = Rc::downgrade(self);
                glib::MainContext::default().spawn_local(async move {
                    let info = file
                        .query_info_future(
                            "standard::content-type,standard::size,time::modified",
                            gio::FileQueryInfoFlags::NONE,
                            glib::Priority::DEFAULT,
                        )
                        .await
                        .ok();
                    if let Some(ui) = weak.upgrade() {
                        if ui.properties_source.borrow().as_ref() == Some(&source) {
                            ui.properties_info.replace(info);
                            ui.update_properties();
                        }
                    }
                });
            }
        }
        let mut facts = [(); 8].map(|()| "—".to_owned());
        if let Some(tab) = tabs.active() {
            facts[0] = tab
                .source
                .as_ref()
                .map_or_else(|| tab.title.clone(), |path| path.display().to_string());
            if let Some(dimensions) = tab.dimensions() {
                facts[1] = format!("{} × {} px", dimensions[0], dimensions[1]);
                let scale = self.canvas.scale_factor();
                facts[7] = format!(
                    "{:.0}%",
                    tab.view().factor(
                        dimensions,
                        [
                            f64::from(self.canvas.width()),
                            f64::from(self.canvas.height())
                        ],
                        scale
                    ) * f64::from(scale)
                        * 100.
                );
            }
            if tab.source.is_none() {
                facts[3] = "Linear Rec.2020".into();
                facts[4] = "32-bit float".into();
            }
            if let Some(metadata) = self.properties_info.borrow().as_ref() {
                if let Some(kind) = metadata.content_type() {
                    if kind != "application/octet-stream" {
                        facts[2] = gio::content_type_get_description(&kind).into();
                    }
                }
                if metadata.has_attribute("standard::size") {
                    facts[5] = glib::format_size_full(
                        metadata.size().max(0) as u64,
                        glib::FormatSizeFlags::IEC_UNITS,
                    )
                    .into();
                }
                if let Some(date) = metadata
                    .modification_date_time()
                    .and_then(|date| date.to_local().ok())
                {
                    if let Ok(formatted) = date.format("%x %X") {
                        facts[6] = formatted.into();
                    }
                }
            }
        } else {
            facts[0] = "No image open".into();
        }
        for widget in widgets(self.instruments[2].host.upcast_ref()) {
            if let Some(grid) = widget.downcast_ref::<gtk::Grid>() {
                for (row, fact) in facts.iter().enumerate() {
                    if let Some(value) = grid.child_at(1, row as i32).and_downcast::<gtk::Label>() {
                        if value.text() != fact.as_str() {
                            let description = if fact == "—" { "Not available" } else { fact };
                            value.set_text(fact);
                            value.set_tooltip_text(Some(description));
                            value.update_property(&[gtk::accessible::Property::Description(
                                description,
                            )]);
                        }
                    }
                }
            }
        }
    }

    fn instrument_size(&self, index: usize) -> [f64; 2] {
        let canvas = [
            self.canvas_overlay.width() as f64,
            self.canvas_overlay.height() as f64,
        ];
        let wide = canvas[0] >= 1000.;
        let instrument = &self.instruments[index];
        [
            (if index == 0 {
                if wide {
                    520_f64
                } else {
                    420.
                }
            } else {
                288.
            })
            .min((canvas[0] - 32.).max(1.)),
            (if !instrument.is_expanded() {
                40_f64
            } else if index == 0 {
                if wide {
                    344.
                } else {
                    304.
                }
            } else if index == 1 {
                204.
            } else {
                280.
            })
            .min((canvas[1] - 88.).max(40.)),
        ]
    }

    pub(super) fn place_instruments(self: &Rc<Self>) {
        if self.placing_instruments.replace(true) {
            return;
        }
        let canvas = [
            self.canvas_overlay.width() as f64,
            self.canvas_overlay.height() as f64,
        ];
        if canvas[0] <= 32. || canvas[1] <= 128. {
            self.placing_instruments.set(false);
            return;
        }
        // Native title measurements include system text scaling. A collapsed
        // shell's minimum can exceed its 40px request.
        let title_height = self
            .instruments
            .iter()
            .flat_map(|shell| widgets(shell.host.upcast_ref()))
            .filter(|w| w.has_css_class("instrument-title"))
            .map(|w| w.measure(gtk::Orientation::Vertical, -1).0 as f64)
            .fold(40_f64, f64::max);
        let active = self.last_instrument.get();
        let order = [active, (active + 1) % 3, (active + 2) % 3];
        let mut positions = [None; 3];
        // At most three shells: retry after collapsing Properties, then
        // Histogram. The shell just requested always retains its information.
        loop {
            let mut occupied = Vec::new();
            let mut failed = None;
            for index in order {
                let instrument = &self.instruments[index];
                if instrument.docked.get() || !instrument.host.is_visible() {
                    continue;
                }
                let mut size = self.instrument_size(index);
                size[1] = size[1].max(title_height);
                let anchor = instrument.position.get().unwrap_or(match index {
                    0 => [1., 1.],
                    1 => [1., 0.],
                    _ => [0., 0.],
                });
                if let Some(pixel) = free_position(
                    placement(anchor, canvas, size),
                    canvas,
                    size,
                    &occupied,
                    title_height,
                ) {
                    positions[index] = Some(pixel);
                    occupied.push([pixel[0], pixel[1], size[0], size[1]]);
                } else {
                    failed = Some(index);
                    break;
                }
            }
            let Some(failed) = failed else { break };
            positions = [None; 3];
            if let Some(index) = [2, 1, 0].into_iter().find(|&index| {
                let shell = &self.instruments[index];
                index != active
                    && shell.host.is_visible()
                    && !shell.docked.get()
                    && !shell.pinned.get()
                    && shell.is_expanded()
            }) {
                self.instruments[index].crowded.set(true);
                self.rebuild_instrument(index);
            } else {
                // If even collapsed titles cannot fit, the native scrollable
                // dock retains access, including for pinned instruments.
                self.instruments[failed].docked.set(true);
                self.show_inspector(true);
                self.mount_instrument(failed);
            }
        }
        for (index, pixel) in positions.into_iter().enumerate() {
            let Some(pixel) = pixel else { continue };
            let instrument = &self.instruments[index];
            let size = self.instrument_size(index);
            instrument
                .host
                .set_size_request(size[0] as i32, size[1] as i32);
            // Curve scroller remains the authoritative shell for its contents.
            if index == 0 {
                if let Some(child) = instrument.host.first_child() {
                    child.set_size_request(size[0] as i32, size[1] as i32);
                }
            }
            if canvas[0] < 320. {
                instrument.host.add_css_class("instrument-sheet");
            } else {
                instrument.host.remove_css_class("instrument-sheet");
            }
            instrument.host.set_margin_start(pixel[0].round() as i32);
            instrument.host.set_margin_top(pixel[1].round() as i32);
        }
        self.placing_instruments.set(false);
    }

    pub(super) fn cancel_instrument_moves(self: &Rc<Self>) {
        for instrument in &self.instruments {
            if let Some(original) = instrument.move_origin.take() {
                instrument.position.set(original);
            }
        }
        self.place_instruments();
    }

    fn move_instrument(self: &Rc<Self>, index: usize, pixel: [f64; 2]) {
        let canvas = [
            self.canvas_overlay.width() as f64,
            self.canvas_overlay.height() as f64,
        ];
        self.instruments[index].position.set(Some(normalized(
            pixel,
            canvas,
            self.instrument_size(index),
        )));
        self.place_instruments();
    }

    fn connect_instrument_move(self: &Rc<Self>, index: usize, title: &gtk::Box) {
        let drag = gtk::GestureDrag::new();
        let origin = Rc::new(Cell::new([0.; 2]));
        let start = origin.clone();
        let weak = Rc::downgrade(self);
        drag.connect_drag_begin(move |gesture, _, _| {
            if let Some(ui) = weak.upgrade() {
                let shell = &ui.instruments[index];
                if shell.docked.get() {
                    gesture.set_state(gtk::EventSequenceState::Denied);
                    return;
                }
                shell.move_origin.set(Some(shell.position.get()));
                start.set([
                    shell.host.margin_start() as f64,
                    shell.host.margin_top() as f64,
                ]);
            }
        });
        let weak = Rc::downgrade(self);
        drag.connect_drag_update(move |_, x, y| {
            if let Some(ui) = weak.upgrade() {
                if ui.instruments[index].move_origin.get().is_some() {
                    let start = origin.get();
                    ui.move_instrument(index, [start[0] + x, start[1] + y]);
                }
            }
        });
        let weak = Rc::downgrade(self);
        drag.connect_drag_end(move |_, _, _| {
            if let Some(ui) = weak.upgrade() {
                ui.instruments[index].move_origin.set(None);
            }
        });
        let weak = Rc::downgrade(self);
        drag.connect_cancel(move |_, _| {
            if let Some(ui) = weak.upgrade() {
                ui.cancel_instrument_moves();
            }
        });
        title.add_controller(drag);
        let keys = gtk::EventControllerKey::new();
        let weak = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, key, _, state| {
            let Some(ui) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            let shell = &ui.instruments[index];
            let Some(original) = shell.move_origin.get() else {
                return glib::Propagation::Proceed;
            };
            match key {
                gdk::Key::Escape => {
                    shell.position.set(original);
                    shell.move_origin.set(None);
                }
                gdk::Key::Return => {
                    shell.move_origin.set(None);
                }
                gdk::Key::Left | gdk::Key::Right | gdk::Key::Up | gdk::Key::Down => {
                    let mut pixel = [
                        shell.host.margin_start() as f64,
                        shell.host.margin_top() as f64,
                    ];
                    let step = if state.contains(gdk::ModifierType::SHIFT_MASK) {
                        10.
                    } else {
                        1.
                    };
                    match key {
                        gdk::Key::Left => pixel[0] -= step,
                        gdk::Key::Right => pixel[0] += step,
                        gdk::Key::Up => pixel[1] -= step,
                        _ => pixel[1] += step,
                    }
                    ui.move_instrument(index, pixel);
                }
                _ => return glib::Propagation::Proceed,
            }
            ui.place_instruments();
            glib::Propagation::Stop
        });
        title.add_controller(keys);
        let focus = gtk::EventControllerFocus::new();
        let weak = Rc::downgrade(self);
        focus.connect_leave(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.cancel_instrument_moves();
            }
        });
        title.add_controller(focus);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instrument_positions_survive_resize_and_avoid_hud() {
        for canvas in [[1280., 690.], [680., 440.], [1920., 842.]] {
            let shell = [280., 204.];
            for anchor in [[0., 0.], [1., 1.], [0.35, 0.65], [-1., 2.]] {
                let pixel = placement(anchor, canvas, shell);
                assert!(pixel[0] >= 16. && pixel[1] >= 16.);
                assert!(pixel[0] + shell[0] <= canvas[0] - 16.);
                assert!(pixel[1] + shell[1] <= canvas[1] - 72.);
                let restored = placement(normalized(pixel, canvas, shell), canvas, shell);
                assert!((pixel[0] - restored[0]).abs() < 1e-9);
                assert!((pixel[1] - restored[1]).abs() < 1e-9);
            }
        }
    }

    #[test]
    fn crowded_instruments_search_repeated_slots_and_protect_both_titles() {
        let occupied = [[16., 16., 280., 204.], [312., 16., 280., 204.]];
        let size = [280., 204.];
        let canvas = [960., 690.];
        let pixel = free_position([16., 16.], canvas, size, &occupied, 40.).unwrap();
        assert_eq!(pixel, [592., 16.]);
        assert!(occupied.iter().all(|r| titles_clear(
            [pixel[0], pixel[1], size[0], size[1]],
            *r,
            40.
        )));
        assert!(pixel[0] + size[0] <= canvas[0] - 16.);
        assert!(pixel[1] + size[1] <= canvas[1] - 72.);
        // Different title rows are insufficient when a body covers a title.
        assert!(!titles_clear(
            [16., 64., 280., 204.],
            [16., 16., 280., 204.],
            40.
        ));
        assert_eq!(
            free_position([16., 16.], [320., 320.], size, &occupied[..1], 40.),
            None,
        );
        // Collapsing the lower-priority shell releases a safe title slot.
        let pixel = free_position(
            [16., 16.],
            [320., 400.],
            size,
            &[[16., 16., 280., 40.]],
            40.,
        )
        .unwrap();
        assert_eq!(pixel, [16., 64.]);
        assert!(pixel[1] + size[1] <= 400. - 72.);
        let scaled = free_position(
            [16., 16.],
            [320., 440.],
            size,
            &[[16., 16., 280., 56.]],
            56.,
        )
        .unwrap();
        assert_eq!(scaled, [16., 80.]);
        assert_eq!(
            free_position([16., 16.], [280., 200.], size, &[], 40.),
            None
        );
    }

    #[test]
    fn hud_retains_native_focus_pointer_and_active_gestures() {
        let idle = Duration::from_secs(2);
        assert!(!keep_hud(false, false, false, false, idle));
        assert!(keep_hud(
            false,
            false,
            false,
            false,
            Duration::from_millis(1499)
        ));
        assert!(!keep_hud(
            false,
            false,
            false,
            false,
            Duration::from_millis(1500)
        ));
        for state in [
            [true, false, false, false],
            [false, true, false, false],
            [false, false, true, false],
            [false, false, false, true],
        ] {
            assert!(keep_hud(state[0], state[1], state[2], state[3], idle));
        }
    }
}
