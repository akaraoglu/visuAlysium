use super::*;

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
    pub(super) fn connect_input(self: &Rc<Self>) {
        let canvas_keys = gtk::EventControllerKey::new();
        canvas_keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(self);
        canvas_keys.connect_key_pressed(move |_, key, _, state| {
            if let Some(ui) = weak.upgrade() {
                if key == gdk::Key::Escape
                    && ["crop", "rotate", "resize", "transform"].contains(&ui.active_tool.get())
                {
                    ui.reset_geometry(ui.active_tool.get());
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
                    ui.browser.focus_region(
                        gtk::prelude::GtkWindowExt::focus(&ui.window),
                        reverse,
                    );
                    return glib::Propagation::Stop;
                }
            }
            glib::Propagation::Proceed
        });
        self.browser.root.add_controller(region_keys);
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
                if ui.pages.visible_child_name().as_deref() == Some("editor")
                    && ["crop", "rotate", "resize", "transform"].contains(&ui.active_tool.get())
                {
                    ui.reset_geometry(ui.active_tool.get());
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
                    ui.split.set_show_sidebar(false);
                    ui.canvas.grab_focus();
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
                && ui.viewer.get()
                && ui.pages.visible_child_name().as_deref() == Some("editor")
                && matches!(key, gdk::Key::Left | gdk::Key::Right)
            {
                let repeating = ui.held_viewer_arrow.replace(Some(key)) == Some(key);
                // A held key can repeat faster than the decoder. Let this
                // frame finish before accepting another repeat, while allowing
                // a fresh press to change direction or supersede the request.
                if repeating
                    && ui
                        .tabs
                        .borrow()
                        .active()
                        .is_some_and(|tab| ui.photo_is_opening(tab))
                {
                    return glib::Propagation::Stop;
                }
                let id = if key == gdk::Key::Left {
                    "previous-image"
                } else {
                    "next-image"
                };
                if ui.reason(id).is_none() {
                    ui.dispatch(id);
                }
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
                        ui.dispatch(a.id);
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
                ui.held_viewer_arrow.set(None);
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
                ui.cancel_local();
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
        motion.connect_motion(move |_, x, y| {
            if let Some(ui) = weak.upgrade() {
                ui.reveal_hud();
                ui.pointer.set(Some([x, y]));
                ui.local_motion([x, y]);
            }
        });
        let weak = Rc::downgrade(self);
        motion.connect_leave(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.pointer.set(None);
            }
        });
        self.canvas.add_controller(motion);
        let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
        let weak = Rc::downgrade(self);
        scroll.connect_scroll(move |_, _, dy| {
            if let Some(ui) = weak.upgrade() {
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
        let weak = Rc::downgrade(self);
        self.zoom.connect_value_changed(move |spin| {
            if let Some(ui) = weak.upgrade() {
                if !ui.zoom_sync.get() {
                    ui.zoom_to(spin.value() / 100.);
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
                        ui.zoom_to(previous / 100.);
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
    fn editable_priority_retains_text_spin_ime_and_native_undo() {
        for k in [
            gdk::Key::a,
            gdk::Key::space,
            gdk::Key::Left,
            gdk::Key::_1,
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
