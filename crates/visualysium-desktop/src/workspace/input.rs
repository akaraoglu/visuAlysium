use super::*;

pub(crate) const HELD_VIEWER_FRAME_HOLD: Duration = Duration::from_millis(85);
pub(crate) const SYNTHETIC_KEY_REPEAT_WINDOW: Duration = Duration::from_millis(12);

pub(crate) fn is_synthetic_key_repeat(
    released_key: gdk::Key,
    released_at: Instant,
    pressed_key: gdk::Key,
    now: Instant,
) -> bool {
    released_key == pressed_key
        && now.saturating_duration_since(released_at) <= SYNTHETIC_KEY_REPEAT_WINDOW
}

pub(crate) fn held_frame_remaining(painted_at: Instant, now: Instant) -> Duration {
    HELD_VIEWER_FRAME_HOLD.saturating_sub(now.saturating_duration_since(painted_at))
}

#[cfg(target_os = "macos")]
const PRIMARY_MOD: gdk::ModifierType = gdk::ModifierType::META_MASK;
#[cfg(not(target_os = "macos"))]
const PRIMARY_MOD: gdk::ModifierType = gdk::ModifierType::CONTROL_MASK;

pub(super) const ACCEL_MODS: gdk::ModifierType = gdk::ModifierType::CONTROL_MASK
    .union(gdk::ModifierType::SHIFT_MASK)
    .union(gdk::ModifierType::ALT_MASK)
    .union(gdk::ModifierType::SUPER_MASK)
    .union(gdk::ModifierType::META_MASK);

fn native_edit_key(key: gdk::Key, modifiers: gdk::ModifierType) -> bool {
    if modifiers.contains(PRIMARY_MOD) {
        return key
            .to_unicode()
            .is_some_and(|c| c.is_ascii_digit() && c != '0')
            || matches!(
                key.to_lower(),
                gdk::Key::a | gdk::Key::c | gdk::Key::v | gdk::Key::z
            );
    }
    if modifiers.intersects(gdk::ModifierType::ALT_MASK | gdk::ModifierType::SUPER_MASK) {
        return false;
    }
    key.to_unicode().is_some()
        || matches!(
            key,
            gdk::Key::Left
                | gdk::Key::Right
                | gdk::Key::Up
                | gdk::Key::Down
                | gdk::Key::Home
                | gdk::Key::End
                | gdk::Key::Tab
                | gdk::Key::ISO_Left_Tab
                | gdk::Key::BackSpace
                | gdk::Key::Delete
                | gdk::Key::Return
                | gdk::Key::KP_Enter
                | gdk::Key::Page_Up
                | gdk::Key::Page_Down
        )
}
impl Workspace {
    pub(super) fn cancel_viewer_hold_timer(&self) {
        if let Some(source) = self.viewer_hold_timer.replace(None) {
            source.remove();
        }
    }

    pub(super) fn cancel_viewer_release_timer(&self) {
        if let Some(source) = self.viewer_arrow_release_source.replace(None) {
            source.remove();
        }
    }

    pub(super) fn clear_viewer_arrow_hold(&self) {
        self.held_viewer_arrow.set(None);
        self.deferred_viewer_arrow.set(None);
        self.viewer_arrow_release_pending.set(None);
        self.cancel_viewer_release_timer();
        self.cancel_viewer_hold_timer();
    }

    pub(super) fn schedule_viewer_hold_step(
        self: &Rc<Self>,
        id: TabId,
        key: gdk::Key,
        delay: Duration,
    ) {
        self.cancel_viewer_hold_timer();
        let weak = Rc::downgrade(self);
        let source = glib::timeout_add_local_once(delay, move || {
            let Some(ui) = weak.upgrade().filter(|ui| !ui.closed.get()) else {
                return;
            };
            ui.viewer_hold_timer.replace(None);
            if ui.tabs.borrow().active != Some(id)
                || ui.deferred_viewer_arrow.get() != Some(key)
                || ui.held_viewer_arrow.get() != Some(key)
                || ui.viewer_arrow_release_pending.get().is_some()
                || !ui.viewer.get()
                || ui.replacement_load.get().is_some()
                || ui.replacement_busy()
                || ui.replacement_needs_confirmation()
            {
                return;
            }
            ui.dispatch_viewer_arrow(key);
        });
        self.viewer_hold_timer.replace(Some(source));
    }

    pub(super) fn note_viewer_image_committed(self: &Rc<Self>, id: TabId) {
        self.viewer_image_painted_at.set(None);
        self.cancel_viewer_hold_timer();
        let weak = Rc::downgrade(self);
        self.canvas.add_tick_callback(move |_, _| {
            let Some(ui) = weak.upgrade().filter(|ui| !ui.closed.get()) else {
                return glib::ControlFlow::Break;
            };
            if ui.tabs.borrow().active != Some(id) {
                return glib::ControlFlow::Break;
            }
            ui.viewer_image_painted_at.set(Some(Instant::now()));
            if let Some(key) = ui.deferred_viewer_arrow.get() {
                if ui.held_viewer_arrow.get() == Some(key)
                    && ui.viewer.get()
                    && ui.viewer_arrow_release_pending.get().is_none()
                    && ui.replacement_load.get().is_none()
                    && !ui.replacement_busy()
                    && !ui.replacement_needs_confirmation()
                {
                    ui.schedule_viewer_hold_step(id, key, HELD_VIEWER_FRAME_HOLD);
                }
            }
            glib::ControlFlow::Break
        });
    }

    pub(super) fn pan_view(self: &Rc<Self>, delta: [f64; 2]) {
        let size = [
            f64::from(self.canvas.width()),
            f64::from(self.canvas.height()),
        ];
        let scale = self.canvas.scale_factor();
        let can_pan = self.tabs.borrow().active().is_some_and(|tab| {
            !tab.view().fit
                && tab
                    .dimensions()
                    .is_some_and(|d| tab.view().can_pan(d, size, scale))
        });
        if !can_pan {
            return;
        }
        self.change_view(|v, d, size, scale| {
            if !v.fit && v.can_pan(d, size, scale) {
                v.pan_by(delta);
            }
        });
    }

    pub(super) fn invalidate_navigation(&self) {
        self.navigation_epoch.set(self.navigation_epoch.get() + 1);
        self.back_forward_mode.set(None);
        self.context_menu.clear();
    }

    pub(super) fn navigation_busy(&self) -> bool {
        self.replacement_busy()
            || self.context_menu.mutating()
            || self.edit_in_flight()
            || self.tabs.borrow().active().is_some_and(|tab| {
                tab.saving
                    || tab
                        .viewing
                        .as_ref()
                        .is_some_and(|view| view.preparing.is_some())
            })
    }

    pub(super) fn back_to_browser(self: &Rc<Self>) -> bool {
        let page = self.active_page();
        if page == "browser" || self.navigation_busy() {
            return false;
        }
        if self.window.is_fullscreen() {
            self.window.unfullscreen();
        }
        self.set_mode("browser");
        // Revealing the image folder may start a new folder history request.
        if self.is_browser() {
            self.back_forward_mode.set(Some(page));
            return true;
        }
        false
    }

    pub(super) fn mouse_back(self: &Rc<Self>) {
        match self.active_page() {
            "browser" => {
                self.back_forward_mode.set(None);
                self.folder_history(-1);
            }
            "editor" | "compare" => {
                self.back_to_browser();
            }
            _ => {}
        }
    }

    pub(super) fn mouse_forward(self: &Rc<Self>) {
        if !self.is_browser() || self.navigation_busy() {
            return;
        }
        if let Some(mode) = self.back_forward_mode.take() {
            match mode {
                "editor" if self.has_retained_photo() => {
                    self.set_mode("editor");
                    return;
                }
                "compare" if self.has_comparison() => {
                    self.set_mode("compare");
                    return;
                }
                _ => {}
            }
        }
        self.folder_history(1);
    }

    pub(super) fn dispatch_viewer_arrow(self: &Rc<Self>, key: gdk::Key) {
        let action = if key == gdk::Key::Left {
            "previous-image"
        } else {
            "next-image"
        };
        if self.reason(action).is_none() {
            self.dispatch(action);
        } else {
            self.deferred_viewer_arrow.set(None);
            self.cancel_viewer_hold_timer();
        }
    }

    pub(super) fn update_pointer_coordinates(&self) {
        let point = self.pointer.get().filter(|point| {
            self.is_single_view()
                && self.canvas.is_mapped()
                && self.canvas.contains(point[0], point[1])
        });
        if let Some(point) = point {
            let tabs = self.tabs.borrow();
            if let Some((tab, dimensions)) =
                tabs.active().and_then(|tab| Some((tab, tab.dimensions()?)))
            {
                let [x, y] = tab.view().image_point(
                    point,
                    dimensions,
                    [
                        f64::from(self.canvas.width()),
                        f64::from(self.canvas.height()),
                    ],
                    self.canvas.scale_factor(),
                );
                if self.viewer.get() {
                    if let Some([r, g, b]) = tab.sample_rgb([x, y]) {
                        self.coordinates.set_text(&format!("RGB {r}, {g}, {b}"));
                        self.coordinates.set_visible(true);
                        return;
                    }
                } else {
                    self.coordinates.set_text(&format!("x {x:.0} · y {y:.0}"));
                    self.coordinates.set_visible(true);
                    return;
                }
            }
        }
        self.coordinates.set_visible(false);
    }

    pub(super) fn connect_input(self: &Rc<Self>) {
        let canvas_keys = gtk::EventControllerKey::new();
        canvas_keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(self);
        canvas_keys.connect_key_pressed(move |_, key, _, state| {
            if let Some(ui) = weak.upgrade() {
                if ui.context_menu.is_open() {
                    return glib::Propagation::Proceed;
                }
                if key == gdk::Key::Escape
                    && ["crop", "rotate", "resize", "transform"].contains(&ui.active_tool.get())
                    && ui.cancel_geometry_values(ui.active_tool.get())
                {
                    return glib::Propagation::Stop;
                }
                if ui.instrument_key(key, state) {
                    return glib::Propagation::Stop;
                }
            }
            if key == gdk::Key::Tab
                && !state.intersects(
                    gdk::ModifierType::CONTROL_MASK
                        | gdk::ModifierType::SHIFT_MASK
                        | gdk::ModifierType::ALT_MASK
                        | gdk::ModifierType::SUPER_MASK,
                )
            {
                if let Some(ui) = weak.upgrade() {
                    ui.dispatch("panels");
                }
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        self.canvas.add_controller(canvas_keys);

        let click = gtk::GestureClick::new();
        click.set_name(Some("viewer-double-click"));
        click.set_button(1);
        let double_click = Rc::new(Cell::new(None));
        let pressed = double_click.clone();
        let weak = Rc::downgrade(self);
        click.connect_pressed(move |_, count, x, y| {
            if count == 2 {
                if let Some(ui) = weak.upgrade() {
                    if !ui.viewer.get()
                        && ui
                            .tabs
                            .borrow()
                            .active()
                            .is_some_and(|t| t.comparison == 2 && ui.wipe_hit([x, y], t.wipe))
                    {
                        ui.clear_comparison_drag();
                        ui.set_wipe_position(0.5);
                        pressed.set(None);
                        return;
                    }
                    pressed.set(ui.viewer.get().then_some((x as i32, y as i32)));
                    return;
                }
            }
            pressed.set(None);
        });
        let stopped = double_click.clone();
        click.connect_stopped(move |_| stopped.set(None));
        let cancelled = double_click.clone();
        click.connect_cancel(move |_, _| cancelled.set(None));
        let released = double_click.clone();
        let weak = Rc::downgrade(self);
        click.connect_released(move |gesture, count, x, y| {
            let Some((start_x, start_y)) = released.take() else {
                return;
            };
            let Some(ui) = weak.upgrade() else { return };
            if count != 2
                || !ui.viewer.get()
                || !ui.canvas.is_mapped()
                || !ui.canvas.contains(x, y)
                || ui.replacement_busy()
                || ui
                    .canvas
                    .drag_check_threshold(start_x, start_y, x as i32, y as i32)
                || !ui
                    .tabs
                    .borrow()
                    .active()
                    .is_some_and(|tab| tab.current.is_some() && tab.error.is_none() && !tab.opening)
            {
                return;
            }
            gesture.reset();
            ui.back_to_browser();
        });
        self.canvas.add_controller(click);
        let region_keys = gtk::EventControllerKey::new();
        region_keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(self);
        region_keys.connect_key_pressed(move |_, key, _, state| {
            let Some(ui) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            if gtk::prelude::GtkWindowExt::focus(&ui.window)
                .is_some_and(|focus| focus.ancestor(gtk::Popover::static_type()).is_some())
            {
                return glib::Propagation::Proceed;
            }
            let modifiers = state & gtk::accelerator_get_default_mod_mask();
            for (id, reverse) in [("focus-next", false), ("focus-prev", true)] {
                if ui.action_keys(actions::get(id)).iter().any(|keybind| {
                    gtk::accelerator_parse(keybind)
                        .is_some_and(|(k, m)| k.to_lower() == key.to_lower() && m == modifiers)
                }) {
                    ui.browser
                        .focus_region(gtk::prelude::GtkWindowExt::focus(&ui.window), reverse);
                    return glib::Propagation::Stop;
                }
            }
            glib::Propagation::Proceed
        });
        self.browser.root.add_controller(region_keys);
        let viewer_escape = gtk::EventControllerKey::new();
        viewer_escape.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(self);
        viewer_escape.connect_key_pressed(move |_, key, _, _| {
            let Some(ui) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            if key != gdk::Key::Escape || !ui.viewer.get() || !ui.is_single_view() {
                return glib::Propagation::Proceed;
            }
            let mut focus = gtk::prelude::GtkWindowExt::focus(&ui.window);
            while let Some(widget) = focus {
                if widget.is::<gtk::Popover>() {
                    return glib::Propagation::Proceed;
                }
                focus = widget.parent();
            }
            if ui.window.is_fullscreen() {
                ui.window.unfullscreen();
            } else if ui.zoom_has_draft() {
                ui.zoom.set_text(&format!("{:.0}", ui.zoom.value()));
                ui.canvas.grab_focus();
            } else {
                ui.back_to_browser();
            }
            glib::Propagation::Stop
        });
        self.window.add_controller(viewer_escape);
        let browser_keys = gtk::EventControllerKey::new();
        browser_keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(self);
        browser_keys.connect_key_pressed(move |_, key, _, state| {
            let Some(ui) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            if !ui.is_browser()
                || ui.context_menu.is_open()
                || ui.browser.has_open_menu()
                || gtk::prelude::GtkWindowExt::focus(&ui.window)
                    .is_some_and(|w| w.ancestor(gtk::Popover::static_type()).is_some())
            {
                return glib::Propagation::Proceed;
            }
            let modifiers = state & ACCEL_MODS;
            if key == gdk::Key::f && modifiers == PRIMARY_MOD {
                ui.browser.focus_search();
                return glib::Propagation::Stop;
            }
            let mut focus = gtk::prelude::GtkWindowExt::focus(&ui.window);
            while let Some(widget) = focus {
                if widget.is::<gtk::Popover>() || widget.is::<gtk::Editable>() {
                    return glib::Propagation::Proceed;
                }
                focus = widget.parent();
            }
            if state & ACCEL_MODS == gdk::ModifierType::ALT_MASK {
                match key {
                    gdk::Key::Left => ui.mouse_back(),
                    gdk::Key::Right => ui.mouse_forward(),
                    gdk::Key::Up => ui.folder_up(),
                    _ => return glib::Propagation::Proceed,
                }
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        let weak = Rc::downgrade(self);
        browser_keys.connect_key_released(move |_, key, _, _| {
            if matches!(key, gdk::Key::Control_L | gdk::Key::Control_R) {
                if let Some(ui) = weak.upgrade() {
                    ui.reset_smooth_browser_zoom();
                }
            }
        });
        self.window.add_controller(browser_keys);
        let mouse_nav = gtk::EventControllerLegacy::new();
        mouse_nav.set_name(Some("window-mouse-nav"));
        mouse_nav.set_propagation_phase(gtk::PropagationPhase::Capture);
        let pressed_nav_button = Cell::new(None);
        let weak = Rc::downgrade(self);
        mouse_nav.connect_event(move |_, event| {
            let Some(button) = event
                .downcast_ref::<gdk::ButtonEvent>()
                .map(|e| e.button())
                .filter(|b| matches!(*b, 8 | 9))
            else {
                return glib::Propagation::Proceed;
            };
            let Some(ui) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            let epoch = ui.navigation_epoch.get();
            match event.event_type() {
                gdk::EventType::ButtonPress => {
                    pressed_nav_button.set((!ui.navigation_busy()).then_some((button, epoch)));
                    glib::Propagation::Stop
                }
                gdk::EventType::ButtonRelease => {
                    if pressed_nav_button.take() == Some((button, epoch)) {
                        let weak = weak.clone();
                        glib::idle_add_local_once(move || {
                            if let Some(ui) = weak.upgrade().filter(|ui| {
                                ui.navigation_epoch.get() == epoch && !ui.navigation_busy()
                            }) {
                                // GTK4 on X11 only releases implicit pointer grabs on
                                // ButtonRelease when a BUTTON1..5 modifier bit is set, so
                                // buttons 8/9 leave the clicked widget grabbed/ACTIVE.
                                // A synchronous invisible autohide popover grab triggers
                                // GTK4's own gtk_window_maybe_revoke_implicit_grab,
                                // resetting grab_widget to NULL and clearing ACTIVE state
                                // before any frame paints while preserving pointer focus.
                                let grab_reset = gtk::Popover::builder()
                                    .autohide(true)
                                    .has_arrow(false)
                                    .can_focus(false)
                                    .focusable(false)
                                    .opacity(0.0)
                                    .build();
                                grab_reset.set_parent(&ui.window);
                                grab_reset.popup();
                                grab_reset.popdown();
                                grab_reset.unparent();
                                if button == 8 {
                                    ui.mouse_back();
                                } else {
                                    ui.mouse_forward();
                                }
                            }
                        });
                    }
                    glib::Propagation::Stop
                }
                _ => glib::Propagation::Proceed,
            }
        });
        self.window.add_controller(mouse_nav);
        let weak = Rc::downgrade(self);
        self.window.connect_is_active_notify(move |window| {
            if !window.is_active() {
                if let Some(ui) = weak.upgrade() {
                    ui.comparison_quick_overlay_release_now();
                    let mut pace = ui.browser.arrow_pace.get();
                    pace.clear();
                    ui.browser.arrow_pace.set(pace);
                }
            }
        });
        let navigation_keys = gtk::EventControllerKey::new();
        navigation_keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(self);
        navigation_keys.connect_key_pressed(move |_, key, _, state| {
            let Some(ui) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            let mut focus = gtk::prelude::GtkWindowExt::focus(&ui.window);
            while let Some(w) = focus {
                if w.is::<gtk::Popover>() {
                    return glib::Propagation::Proceed;
                }
                focus = w.parent();
            }
            if editable_focus(&ui.window).is_some() {
                return glib::Propagation::Proceed;
            }
            let modifiers = state & ACCEL_MODS;
            if !ui.is_browser()
                && ui
                    .action_keys(actions::get("compare-selected"))
                    .iter()
                    .any(|binding| {
                        gtk::accelerator_parse(binding)
                            .is_some_and(|(k, m)| k.to_lower() == key.to_lower() && m == modifiers)
                    })
            {
                ui.dispatch("compare-selected");
                return glib::Propagation::Stop;
            }
            if ui.is_compare()
                && matches!(key, gdk::Key::Tab | gdk::Key::KP_Tab)
                && modifiers == gdk::ModifierType::CONTROL_MASK
            {
                ui.comparison_quick_overlay_press();
                return glib::Propagation::Stop;
            }
            if matches!(
                key,
                gdk::Key::Left | gdk::Key::Right | gdk::Key::Up | gdk::Key::Down
            ) && modifiers.contains(gdk::ModifierType::CONTROL_MASK)
                && !modifiers
                    .intersects(gdk::ModifierType::ALT_MASK | gdk::ModifierType::SUPER_MASK)
            {
                if ui.is_compare() && ui.comparison_key(key, state) {
                    return glib::Propagation::Stop;
                }
                if ui.is_single_view() {
                    let step = if modifiers.contains(gdk::ModifierType::SHIFT_MASK) {
                        128.
                    } else {
                        48.
                    };
                    let delta = match key {
                        gdk::Key::Left => [step, 0.],
                        gdk::Key::Right => [-step, 0.],
                        gdk::Key::Up => [0., step],
                        gdk::Key::Down => [0., -step],
                        _ => unreachable!(),
                    };
                    ui.pan_view(delta);
                    return glib::Propagation::Stop;
                }
            }
            glib::Propagation::Proceed
        });
        let weak = Rc::downgrade(self);
        navigation_keys.connect_key_released(move |_, key, _, _| {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            if matches!(key, gdk::Key::Tab | gdk::Key::KP_Tab) {
                ui.comparison_quick_overlay_tab_released();
            } else if matches!(key, gdk::Key::Control_L | gdk::Key::Control_R) {
                ui.comparison_quick_overlay_release_now();
            }
        });
        self.window.add_controller(navigation_keys);
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Bubble);
        let weak = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, key, _, state| {
            let Some(ui) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            if ui.window.visible_dialog().is_some() {
                return glib::Propagation::Proceed;
            }
            // A native popover owns its own arrow, Enter and Escape handling.
            let mut focus = gtk::prelude::GtkWindowExt::focus(&ui.window);
            while let Some(w) = focus {
                if w.is::<gtk::Popover>() {
                    return glib::Propagation::Proceed;
                }
                focus = w.parent();
            }
            if ui.is_compare()
                && editable_focus(&ui.window).is_none()
                && ui.comparison_key(key, state)
            {
                return glib::Propagation::Stop;
            }
            if key == gdk::Key::Escape {
                if ui.cancel_pending_numeric() {
                    return glib::Propagation::Stop;
                }
                if ui.is_single_view()
                    && ["crop", "rotate", "resize", "transform"].contains(&ui.active_tool.get())
                    && ui.cancel_geometry_values(ui.active_tool.get())
                {
                    return glib::Propagation::Stop;
                }
                if ui.window.is_fullscreen() && !ui.is_compare() && !ui.zoom_has_draft() {
                    ui.window.unfullscreen();
                    return glib::Propagation::Stop;
                }
                if ui.is_compare() && editable_focus(&ui.window).is_some() {
                    ui.comparison.panes[ui.comparison.active.get()]
                        .canvas
                        .grab_focus();
                    return glib::Propagation::Stop;
                }
                if ui.is_compare() && ui.comparison_escape() {
                    return glib::Propagation::Stop;
                }
                if ui.is_browser() && ui.browser.escape() {
                    return glib::Propagation::Stop;
                }
                // A hidden editor draft belongs to Editor. Escape on another
                // screen must never cancel it or change document history.
                if !ui.is_single_view() {
                    return glib::Propagation::Proceed;
                }
                if ui.cancel_selection() {
                    return glib::Propagation::Stop;
                }
                if ui
                    .tabs
                    .borrow()
                    .active()
                    .and_then(|t| t.session.as_ref())
                    .is_some_and(|s| s.has_draft())
                {
                    ui.cancel_draft();
                    return glib::Propagation::Stop;
                }
                if ui.drag_active.get() {
                    if ui.drag_wipe.get() {
                        ui.set_wipe_position(ui.drag_wipe_origin.get());
                    } else {
                        let origin = ui.drag_origin.get();
                        ui.change_view(|view, _, _, _| {
                            view.pan = origin;
                            view.epoch += 1;
                        });
                    }
                    ui.clear_comparison_drag();
                    return glib::Propagation::Stop;
                }
                if ui.holding_before.get() {
                    ui.temporary_pan.set(false);
                    ui.hold_before(false);
                    return glib::Propagation::Stop;
                }
                if !ui.viewer.get() && ui.tabs.borrow().active().is_some_and(|t| t.comparison != 0)
                {
                    ui.set_comparison_mode(0, None);
                    return glib::Propagation::Stop;
                }
                if ui.split.is_collapsed() && ui.split.shows_sidebar() {
                    ui.show_inspector(false);
                    return glib::Propagation::Stop;
                }
                return glib::Propagation::Proceed;
            }
            let modifiers = state & ACCEL_MODS;
            let label_copy = modifiers == PRIMARY_MOD
                && key.to_lower() == gdk::Key::c
                && gtk::prelude::GtkWindowExt::focus(&ui.window)
                    .and_downcast::<gtk::Label>()
                    .is_some_and(|label| label.is_selectable());
            if label_copy || editable_focus(&ui.window).is_some() && native_edit_key(key, modifiers)
            {
                return glib::Propagation::Proceed;
            }
            if modifiers.is_empty() {
                match key {
                    gdk::Key::Back => {
                        ui.mouse_back();
                        return glib::Propagation::Stop;
                    }
                    gdk::Key::Forward => {
                        ui.mouse_forward();
                        return glib::Propagation::Stop;
                    }
                    gdk::Key::BackSpace => {
                        if ui.back_to_browser() {
                            return glib::Propagation::Stop;
                        }
                        let in_popover = gtk::prelude::GtkWindowExt::focus(&ui.window)
                            .is_some_and(|w| w.ancestor(gtk::Popover::static_type()).is_some());
                        if ui.is_browser() && !ui.browser.has_open_menu() && !in_popover {
                            ui.back_forward_mode.set(None);
                            ui.folder_back_or_up();
                            return glib::Propagation::Stop;
                        }
                    }
                    _ => {}
                }
            }
            if modifiers.is_empty()
                && ui.is_single_view()
                && matches!(key, gdk::Key::Left | gdk::Key::Right)
            {
                if gtk::prelude::GtkWindowExt::focus(&ui.window).is_some_and(|focus| {
                    focus.is::<gtk::Range>()
                        || focus.is::<gtk::DropDown>()
                        || focus.is::<gtk::CheckButton>()
                        || focus == ui.comparison_grip
                        || focus.is_ancestor(&ui.rail)
                        || focus.is_ancestor(&ui.inspector_pane)
                        || focus.is_ancestor(&ui.browser.filmstrip)
                        || focus.is_ancestor(&ui.action_bar)
                }) {
                    return glib::Propagation::Proceed;
                }
                let now = Instant::now();
                let mut repeat = false;
                if let Some((released_key, released_at, _)) = ui.viewer_arrow_release_pending.take()
                {
                    ui.cancel_viewer_release_timer();
                    if is_synthetic_key_repeat(released_key, released_at, key, now) {
                        repeat = true;
                    } else {
                        ui.clear_viewer_arrow_hold();
                    }
                }
                if !repeat {
                    repeat = ui.held_viewer_arrow.replace(Some(key)) == Some(key);
                } else {
                    ui.held_viewer_arrow.set(Some(key));
                }
                if !repeat {
                    ui.deferred_viewer_arrow.set(None);
                    ui.cancel_viewer_hold_timer();
                }
                ui.drain_worker();
                if ui.replacement_busy() || (repeat && ui.replacement_needs_confirmation()) {
                    return glib::Propagation::Stop;
                }
                if repeat && ui.viewer.get() {
                    if ui.replacement_load.get().is_some() {
                        ui.deferred_viewer_arrow.set(Some(key));
                        return glib::Propagation::Stop;
                    }
                    let Some(painted_at) = ui.viewer_image_painted_at.get() else {
                        ui.deferred_viewer_arrow.set(Some(key));
                        return glib::Propagation::Stop;
                    };
                    let remaining = held_frame_remaining(painted_at, now);
                    if !remaining.is_zero() {
                        ui.deferred_viewer_arrow.set(Some(key));
                        if ui.viewer_hold_timer.borrow().is_none() {
                            if let Some(id) = ui.tabs.borrow().active {
                                ui.schedule_viewer_hold_step(id, key, remaining);
                            }
                        }
                        return glib::Propagation::Stop;
                    }
                    ui.deferred_viewer_arrow.set(Some(key));
                    ui.cancel_viewer_hold_timer();
                }
                ui.dispatch_viewer_arrow(key);
                return glib::Propagation::Stop;
            }
            if modifiers.is_empty()
                && key == gdk::Key::backslash
                && ui.is_single_view()
                && !ui.viewer.get()
                && editable_focus(&ui.window).is_none()
            {
                ui.hold_before(true);
                return glib::Propagation::Stop;
            }
            for a in INVENTORY {
                if ui.action_keys(a).iter().any(|s| {
                    gtk::accelerator_parse(s)
                        .is_some_and(|(k, m)| k.to_lower() == key.to_lower() && m == modifiers)
                }) {
                    if (a.context == "Canvas" || a.id == "panels") && !ui.canvas.has_focus() {
                        return glib::Propagation::Proceed;
                    }
                    if ui.reason(a.id).is_none() {
                        ui.dispatch_with_zoom_policy(a.id);
                        return glib::Propagation::Stop;
                    }
                    return glib::Propagation::Proceed;
                }
            }
            glib::Propagation::Proceed
        });
        let weak = Rc::downgrade(self);
        keys.connect_key_released(move |_, key, _, _| {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            if ui.held_viewer_arrow.get() == Some(key) {
                let generation = ui.viewer_arrow_release_gen.get().wrapping_add(1);
                ui.viewer_arrow_release_gen.set(generation);
                ui.viewer_arrow_release_pending
                    .set(Some((key, Instant::now(), generation)));
                ui.cancel_viewer_release_timer();
                let weak = Rc::downgrade(&ui);
                let source = glib::timeout_add_local_once(SYNTHETIC_KEY_REPEAT_WINDOW, move || {
                    let Some(ui) = weak.upgrade().filter(|ui| !ui.closed.get()) else {
                        return;
                    };
                    ui.viewer_arrow_release_source.replace(None);
                    if ui.viewer_arrow_release_pending.get().is_some_and(
                        |(pending_key, _, pending_gen)| {
                            pending_key == key && pending_gen == generation
                        },
                    ) {
                        ui.clear_viewer_arrow_hold();
                    }
                });
                ui.viewer_arrow_release_source.replace(Some(source));
            }
            if matches!(key, gdk::Key::Tab | gdk::Key::KP_Tab) {
                ui.comparison_quick_overlay_tab_released();
            }
            if matches!(key, gdk::Key::Control_L | gdk::Key::Control_R) {
                ui.comparison_modifier_released();
            }
            if key == gdk::Key::space {
                ui.temporary_pan.set(false);
                ui.canvas.set_cursor_from_name(None);
            }
            if key == gdk::Key::backslash {
                ui.hold_before(false);
            }
        });
        self.window.add_controller(keys);
        let drag = gtk::GestureDrag::new();
        drag.set_button(0);
        let weak = Rc::downgrade(self);
        drag.connect_drag_begin(move |gesture, x, y| {
            if gesture.current_button() == gdk::BUTTON_SECONDARY {
                gesture.set_state(gtk::EventSequenceState::Denied);
                return;
            }
            if let Some(ui) = weak.upgrade() {
                ui.canvas.grab_focus();
                let wipe_hit = ui
                    .tabs
                    .borrow()
                    .active()
                    .is_some_and(|t| t.comparison == 2 && ui.wipe_hit([x, y], t.wipe));
                if !wipe_hit && ui.local_begin(gesture, [x, y]) {
                    return;
                }
                if !wipe_hit
                    && !ui.tabs.borrow().active().is_some_and(|t| {
                        t.dimensions().is_some_and(|d| {
                            t.view().can_pan(
                                d,
                                [ui.canvas.width() as f64, ui.canvas.height() as f64],
                                ui.canvas.scale_factor(),
                            )
                        })
                    })
                {
                    gesture.set_state(gtk::EventSequenceState::Denied);
                    return;
                }
                if !wipe_hit
                    && gesture.current_button() != 2
                    && !matches!(
                        ui.active_tool.get(),
                        "navigate" | "photography" | "curves" | "resize"
                    )
                    && !ui.temporary_pan.get()
                {
                    gesture.set_state(gtk::EventSequenceState::Denied);
                    return;
                }
                ui.drag_active.set(true);
                let mut is_wipe = false;
                if let Some(t) = ui.tabs.borrow().active() {
                    ui.drag_wipe_origin.set(t.wipe);
                    ui.drag_origin.set(t.view().pan);
                    is_wipe = t.comparison == 2 && ui.wipe_hit([x, y], t.wipe);
                    ui.drag_wipe.set(is_wipe);
                }
                ui.canvas.set_cursor_from_name(Some(if is_wipe {
                    if ui.wipe_horizontal.get() {
                        "row-resize"
                    } else {
                        "col-resize"
                    }
                } else {
                    "grabbing"
                }));
            }
        });
        let weak = Rc::downgrade(self);
        drag.connect_drag_update(move |gesture, x, y| {
            if let Some(ui) = weak.upgrade() {
                if ui.local_drag.get().is_some() {
                    let start = gesture.start_point().unwrap_or((0., 0.));
                    ui.local_update([start.0 + x, start.1 + y]);
                    return;
                }
                if !ui.drag_active.get() {
                    return;
                }
                if ui.drag_wipe.get() {
                    let start = gesture.start_point().unwrap_or((0., 0.));
                    let pos = if ui.wipe_horizontal.get() {
                        (start.1 + y) / f64::from(ui.canvas.height().max(1))
                    } else {
                        (start.0 + x) / f64::from(ui.canvas.width().max(1))
                    }
                    .clamp(0., 1.);
                    ui.set_wipe_position(pos);
                } else {
                    let origin = ui.drag_origin.get();
                    ui.change_view(|v, _, _, _| {
                        v.pan = [origin[0] + x, origin[1] + y];
                        v.epoch += 1;
                    });
                }
            }
        });
        let weak = Rc::downgrade(self);
        drag.connect_drag_end(move |_, _, _| {
            if let Some(ui) = weak.upgrade() {
                ui.local_end();
                ui.clear_comparison_drag();
            }
        });
        let weak = Rc::downgrade(self);
        drag.connect_cancel(move |_, _| {
            if let Some(ui) = weak.upgrade() {
                if ui.local_drag.get().is_some() {
                    ui.cancel_local();
                }
                if ui.drag_active.get() && ui.drag_wipe.get() {
                    ui.set_wipe_position(ui.drag_wipe_origin.get());
                }
                ui.clear_comparison_drag();
            }
        });
        self.canvas.add_controller(drag);
        let motion = gtk::EventControllerMotion::new();
        let weak = Rc::downgrade(self);
        motion.connect_enter(move |_, x, y| {
            if let Some(ui) = weak.upgrade() {
                ui.pointer.set(Some([x, y]));
                ui.update_pointer_coordinates();
            }
        });
        let weak = Rc::downgrade(self);
        let moved = double_click.clone();
        motion.connect_motion(move |_, x, y| {
            if let Some(ui) = weak.upgrade() {
                if moved.get().is_some_and(|(start_x, start_y)| {
                    ui.canvas
                        .drag_check_threshold(start_x, start_y, x as i32, y as i32)
                }) {
                    moved.set(None);
                }
                ui.pointer.set(Some([x, y]));
                if !ui.drag_active.get() && !ui.viewer.get() {
                    let over_wipe = ui
                        .tabs
                        .borrow()
                        .active()
                        .is_some_and(|t| t.comparison == 2 && ui.wipe_hit([x, y], t.wipe));
                    if over_wipe {
                        ui.canvas
                            .set_cursor_from_name(Some(if ui.wipe_horizontal.get() {
                                "row-resize"
                            } else {
                                "col-resize"
                            }));
                    } else {
                        ui.local_motion([x, y]);
                    }
                } else {
                    ui.local_motion([x, y]);
                }
                ui.update_pointer_coordinates();
            }
        });
        let weak = Rc::downgrade(self);
        let left = double_click.clone();
        motion.connect_leave(move |_| {
            left.set(None);
            if let Some(ui) = weak.upgrade() {
                ui.pointer.set(None);
                ui.update_pointer_coordinates();
            }
        });
        self.canvas.add_controller(motion);
        let weak = Rc::downgrade(self);
        self.canvas.connect_unmap(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.pointer.set(None);
                ui.coordinates.set_visible(false);
            }
        });
        let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
        let weak = Rc::downgrade(self);
        scroll.connect_scroll(move |_, _, dy| {
            if let Some(ui) = weak.upgrade() {
                ui.reveal_hud();
                let anchor = ui.pointer.get();
                ui.change_view(|v, d, size, scale| {
                    let zoom = v.factor(d, size, scale) * f64::from(scale) * (-dy * 0.15).exp();
                    v.zoom_at(
                        zoom,
                        anchor.unwrap_or([size[0] / 2., size[1] / 2.]),
                        d,
                        size,
                        scale,
                    );
                });
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        self.canvas.add_controller(scroll);
        let pinch = gtk::GestureZoom::new();
        let last_scale = Rc::new(Cell::new(1.));
        let start_scale = Rc::clone(&last_scale);
        pinch.connect_begin(move |_, _| {
            double_click.set(None);
            start_scale.set(1.);
        });
        let weak = Rc::downgrade(self);
        pinch.connect_scale_changed(move |gesture, scale| {
            let Some(ui) = weak.upgrade() else { return };
            if !scale.is_finite() || scale <= 0. {
                return;
            }
            let relative = scale / last_scale.replace(scale);
            let center = gesture.bounding_box_center();
            ui.reveal_hud();
            ui.change_view(|view, image, viewport, gtk_scale| {
                let anchor = center.map_or([viewport[0] / 2., viewport[1] / 2.], |(x, y)| [x, y]);
                let zoom =
                    view.factor(image, viewport, gtk_scale) * f64::from(gtk_scale) * relative;
                view.zoom_at(zoom, anchor, image, viewport, gtk_scale);
            });
        });
        self.canvas.add_controller(pinch);
        let drop = gtk::DropTarget::new(gdk::FileList::static_type(), gdk::DragAction::COPY);
        let weak = Rc::downgrade(self);
        drop.connect_enter(move |_, _, _| {
            if let Some(ui) = weak.upgrade() {
                ui.set_welcome_drag_state(1);
            }
            gdk::DragAction::COPY
        });
        let weak = Rc::downgrade(self);
        drop.connect_leave(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.set_welcome_drag_state(0);
            }
        });
        let weak = Rc::downgrade(self);
        drop.connect_drop(move |_, value, _, _| {
            let Some(ui) = weak.upgrade() else {
                return false;
            };
            ui.set_welcome_drag_state(0);
            let Ok(files) = value.get::<gdk::FileList>() else {
                return false;
            };
            if ui.is_compare() {
                return ui.comparison_add_paths(
                    files
                        .files()
                        .iter()
                        .filter_map(|file| file.path())
                        .collect(),
                );
            }
            let mut accepted = false;
            for file in files.files() {
                if let Some(path) = file.path() {
                    ui.open_path(path);
                    accepted = true;
                }
            }
            accepted
        });
        self.window.add_controller(drop);
        let weak = Rc::downgrade(self);
        let last_value = Cell::new(self.zoom.value());
        self.zoom.connect_value_changed(move |spin| {
            if let Some(ui) = weak.upgrade() {
                let value = spin.value();
                let previous = last_value.replace(value);
                if !ui.zoom_sync.get() && value != previous {
                    ui.zoom_to(value / 100.);
                }
            }
        });
        let weak = Rc::downgrade(self);
        self.zoom.connect_activate(move |spin| {
            if let Some(ui) = weak.upgrade() {
                if !ui.zoom_sync.get() {
                    let previous = spin.value();
                    let raw = spin.text();
                    let parsed = raw
                        .trim()
                        .trim_end_matches('%')
                        .trim()
                        .parse::<f64>()
                        .ok()
                        .filter(|v| v.is_finite() && (1.0..=6400.0).contains(v));
                    if let Some(value) = parsed {
                        if (value - previous).abs() >= 0.5 {
                            spin.set_value(value.round());
                        } else {
                            spin.sync_text_from_value();
                        }
                    } else {
                        spin.sync_text_from_value();
                    }
                    ui.canvas.grab_focus();
                }
            }
        });
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Bubble);
        let weak = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, key, _, _| {
            if key == gdk::Key::Escape {
                if let Some(ui) = weak.upgrade() {
                    if ui.viewer.get() {
                        return glib::Propagation::Proceed;
                    }
                    ui.zoom.set_text(&format!("{:.0}", ui.zoom.value()));
                    ui.canvas.grab_focus();
                    ui.update_status();
                }
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        self.zoom.add_controller(keys);
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthetic_key_repeat_matches_only_same_key_within_x11_window() {
        let t0 = Instant::now();
        assert!(is_synthetic_key_repeat(
            gdk::Key::Right,
            t0,
            gdk::Key::Right,
            t0 + Duration::from_millis(2),
        ));
        assert!(is_synthetic_key_repeat(
            gdk::Key::Right,
            t0,
            gdk::Key::Right,
            t0 + SYNTHETIC_KEY_REPEAT_WINDOW,
        ));
        assert!(!is_synthetic_key_repeat(
            gdk::Key::Right,
            t0,
            gdk::Key::Right,
            t0 + SYNTHETIC_KEY_REPEAT_WINDOW + Duration::from_millis(1),
        ));
        assert!(!is_synthetic_key_repeat(
            gdk::Key::Right,
            t0,
            gdk::Key::Left,
            t0 + Duration::from_millis(1),
        ));
    }

    #[test]
    fn held_frame_remaining_enforces_visible_dwell_window() {
        let painted = Instant::now();
        assert_eq!(
            held_frame_remaining(painted, painted + Duration::from_millis(25)),
            HELD_VIEWER_FRAME_HOLD - Duration::from_millis(25)
        );
        assert_eq!(
            held_frame_remaining(painted, painted + HELD_VIEWER_FRAME_HOLD),
            Duration::ZERO
        );
        assert_eq!(
            held_frame_remaining(
                painted,
                painted + HELD_VIEWER_FRAME_HOLD + Duration::from_millis(40)
            ),
            Duration::ZERO
        );
    }

    #[test]
    fn editable_priority_retains_text_spin_ime_and_native_undo() {
        for k in [
            gdk::Key::a,
            gdk::Key::e,
            gdk::Key::E,
            gdk::Key::space,
            gdk::Key::Left,
            gdk::Key::_1,
            gdk::Key::_2,
            gdk::Key::_3,
            gdk::Key::_4,
            gdk::Key::minus,
            gdk::Key::Tab,
            gdk::Key::Return,
        ] {
            assert!(native_edit_key(k, gdk::ModifierType::empty()));
        }
        for k in [gdk::Key::a, gdk::Key::c, gdk::Key::v, gdk::Key::z] {
            assert!(native_edit_key(k, gdk::ModifierType::CONTROL_MASK));
        }
        for k in [
            gdk::Key::_1,
            gdk::Key::_2,
            gdk::Key::_3,
            gdk::Key::_4,
            gdk::Key::_5,
        ] {
            assert!(native_edit_key(k, gdk::ModifierType::CONTROL_MASK));
        }
        assert!(native_edit_key(gdk::Key::E, gdk::ModifierType::SHIFT_MASK));
        assert!(!native_edit_key(gdk::Key::F6, gdk::ModifierType::empty()));
        assert!(!native_edit_key(
            gdk::Key::o,
            gdk::ModifierType::CONTROL_MASK
        ));
    }
}
