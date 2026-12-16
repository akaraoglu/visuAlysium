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

fn native_edit_key(key: gdk::Key, modifiers: gdk::ModifierType) -> bool {
    if modifiers.contains(gdk::ModifierType::CONTROL_MASK) {
        return key.to_unicode().is_some_and(|c| c.is_ascii_digit())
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
            self.pages.visible_child_name().as_deref() == Some("editor")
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
        let weak = Rc::downgrade(self);
        canvas_keys.connect_key_released(move |_, key, _, _| {
            if matches!(
                key,
                gdk::Key::Left | gdk::Key::Right | gdk::Key::Up | gdk::Key::Down
            ) {
                if let Some(ui) = weak
                    .upgrade()
                    .filter(|ui| ui.geometry_gesture.get().is_some())
                {
                    ui.finish_geometry_gesture(ui.active_tool.get(), true);
                }
            }
        });
        self.canvas.add_controller(canvas_keys);

        let click = gtk::GestureClick::new();
        click.set_name(Some("viewer-double-click"));
        click.set_button(1);
        let double_click = Rc::new(Cell::new(None));
        let pressed = double_click.clone();
        let weak = Rc::downgrade(self);
        click.connect_pressed(move |_, count, x, y| {
            pressed.set(
                (count == 2 && weak.upgrade().is_some_and(|ui| ui.viewer.get()))
                    .then_some((x as i32, y as i32)),
            );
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
            if ui.window.is_fullscreen() {
                ui.window.unfullscreen();
            }
            ui.set_mode("browser");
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
            if key != gdk::Key::Escape
                || !ui.viewer.get()
                || ui.pages.visible_child_name().as_deref() != Some("editor")
            {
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
                ui.set_mode("browser");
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
            if ui.pages.visible_child_name().as_deref() != Some("browser") {
                return glib::Propagation::Proceed;
            }
            let modifiers = state
                & (gdk::ModifierType::CONTROL_MASK
                    | gdk::ModifierType::SHIFT_MASK
                    | gdk::ModifierType::ALT_MASK
                    | gdk::ModifierType::SUPER_MASK);
            if key == gdk::Key::f && modifiers == gdk::ModifierType::CONTROL_MASK {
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
            if state
                & (gdk::ModifierType::ALT_MASK
                    | gdk::ModifierType::CONTROL_MASK
                    | gdk::ModifierType::SHIFT_MASK
                    | gdk::ModifierType::SUPER_MASK)
                == gdk::ModifierType::ALT_MASK
            {
                match key {
                    gdk::Key::Left => ui.folder_history(-1),
                    gdk::Key::Right => ui.folder_history(1),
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
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Bubble);
        let weak = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, key, _, state| {
            let Some(ui) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            // A native popover owns its own arrow, Enter and Escape handling.
            let mut focus = gtk::prelude::GtkWindowExt::focus(&ui.window);
            while let Some(w) = focus {
                if w.is::<gtk::Popover>() {
                    return glib::Propagation::Proceed;
                }
                focus = w.parent();
            }
            if ui.pages.visible_child_name().as_deref() == Some("compare")
                && editable_focus(&ui.window).is_none()
                && ui.comparison_key(key, state)
            {
                return glib::Propagation::Stop;
            }
            if key == gdk::Key::Escape {
                if ui.cancel_pending_numeric() {
                    return glib::Propagation::Stop;
                }
                if ui.pages.visible_child_name().as_deref() == Some("editor")
                    && ["crop", "rotate", "resize", "transform"].contains(&ui.active_tool.get())
                    && ui.cancel_geometry_values(ui.active_tool.get())
                {
                    return glib::Propagation::Stop;
                }
                if ui.window.is_fullscreen()
                    && ui.pages.visible_child_name().as_deref() != Some("compare")
                    && !ui.zoom_has_draft()
                {
                    ui.window.unfullscreen();
                    return glib::Propagation::Stop;
                }
                if ui.pages.visible_child_name().as_deref() == Some("compare")
                    && editable_focus(&ui.window).is_some()
                {
                    ui.comparison.panes[ui.comparison.active.get()]
                        .canvas
                        .grab_focus();
                    return glib::Propagation::Stop;
                }
                if let Some(focus) = editable_focus(&ui.window) {
                    if let Some(text) = focus.downcast_ref::<gtk::TextView>() {
                        if text.widget_name() == "text-draft" && ui.text_dirty.get() {
                            ui.resolve_text(|| {});
                            return glib::Propagation::Stop;
                        }
                    }
                }
                if ui.pages.visible_child_name().as_deref() == Some("compare")
                    && ui.comparison_escape()
                {
                    return glib::Propagation::Stop;
                }
                if ui.pages.visible_child_name().as_deref() == Some("browser")
                    && ui.browser.escape()
                {
                    return glib::Propagation::Stop;
                }
                // A hidden editor draft belongs to Editor. Escape on another
                // screen must never cancel it or change document history.
                if ui.pages.visible_child_name().as_deref() != Some("editor") {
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
                if ui.drag_active.replace(false) {
                    if ui.drag_wipe.get() {
                        ui.wipe.set_value(ui.drag_wipe_origin.get() * 100.);
                    } else {
                        let origin = ui.drag_origin.get();
                        ui.change_view(|view, _, _, _| {
                            view.pan = origin;
                            view.epoch += 1;
                        });
                    }
                    ui.canvas.set_cursor_from_name(None);
                    return glib::Propagation::Stop;
                }
                if ui.holding_before.get() {
                    ui.temporary_pan.set(false);
                    ui.hold_before(false);
                    return glib::Propagation::Stop;
                }
                if ui.split.is_collapsed() && ui.split.shows_sidebar() {
                    ui.show_inspector(false);
                    return glib::Propagation::Stop;
                }
                return glib::Propagation::Proceed;
            }
            let modifiers = state
                & (gdk::ModifierType::CONTROL_MASK
                    | gdk::ModifierType::SHIFT_MASK
                    | gdk::ModifierType::ALT_MASK
                    | gdk::ModifierType::SUPER_MASK);
            if editable_focus(&ui.window).is_some() && native_edit_key(key, modifiers) {
                return glib::Propagation::Proceed;
            }
            if modifiers.is_empty()
                && ui.pages.visible_child_name().as_deref() == Some("editor")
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
                        || focus.is_ancestor(&ui.options_slot)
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
            if matches!(key, gdk::Key::Control_L | gdk::Key::Control_R) {
                ui.comparison_modifier_released();
            }
            if key == gdk::Key::space {
                ui.temporary_pan.set(false);
                ui.canvas.set_cursor_from_name(None);
            }
        });
        self.window.add_controller(keys);
        let drag = gtk::GestureDrag::new();
        drag.set_button(0);
        let weak = Rc::downgrade(self);
        drag.connect_drag_begin(move |gesture, x, y| {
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
                    && ui.active_tool.get() != "navigate"
                    && !ui.temporary_pan.get()
                {
                    gesture.set_state(gtk::EventSequenceState::Denied);
                    return;
                }
                ui.drag_active.set(true);
                if let Some(t) = ui.tabs.borrow().active() {
                    ui.drag_wipe_origin.set(t.wipe);
                    ui.drag_origin.set(t.view().pan);
                    ui.drag_wipe
                        .set(t.comparison == 2 && ui.wipe_hit([x, y], t.wipe));
                }
                ui.canvas.set_cursor_from_name(Some("grabbing"));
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
                    ui.wipe.set_value(pos * 100.);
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
                ui.drag_active.set(false);
                ui.canvas.set_cursor_from_name(None);
            }
        });
        let weak = Rc::downgrade(self);
        drag.connect_cancel(move |_, _| {
            if let Some(ui) = weak.upgrade() {
                if matches!(ui.active_tool.get(), "crop" | "rotate" | "transform") {
                    ui.cancel_geometry_values(ui.active_tool.get());
                } else {
                    ui.cancel_local();
                }
                if ui.drag_active.get() && ui.drag_wipe.get() {
                    ui.wipe.set_value(ui.drag_wipe_origin.get() * 100.);
                }
                ui.drag_active.set(false);
                ui.canvas.set_cursor_from_name(None);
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
                ui.local_motion([x, y]);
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
        drop.connect_drop(move |_, value, _, _| {
            let (Some(ui), Ok(files)) = (weak.upgrade(), value.get::<gdk::FileList>()) else {
                return false;
            };
            if ui.pages.visible_child_name().as_deref() == Some("compare") {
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
        self.zoom
            .set_update_policy(gtk::SpinButtonUpdatePolicy::IfValid);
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
                    spin.update();
                    if spin.value() == previous {
                        let readout = format!("{previous:.0}");
                        if spin.text() != readout {
                            spin.set_text(&readout);
                        }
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
        assert!(!native_edit_key(gdk::Key::F6, gdk::ModifierType::empty()));
        assert!(!native_edit_key(
            gdk::Key::o,
            gdk::ModifierType::CONTROL_MASK
        ));
    }
}
