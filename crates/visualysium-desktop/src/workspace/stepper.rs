//! Universal centered numeric stepper (`[ − | value | + ]`) and bipolar studio scale track.
use super::inspector::{numeric_readout, numeric_text};
use super::set_deferred_tooltip;
use gtk::{gdk, glib, prelude::*};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::{Rc, Weak},
    time::Duration,
};

type InputValidator = Box<dyn Fn(&CenteredStepper) -> Result<f64, ()>>;
type ValueCallback = Box<dyn Fn(&CenteredStepper)>;
type BoundaryCallback = Box<dyn Fn(bool)>;

struct StepperState {
    root: gtk::Box,
    dec: gtk::Button,
    inc: gtk::Button,
    entry: gtk::Entry,
    adjustment: gtk::Adjustment,
    digits: Cell<u32>,
    formatting: Cell<bool>,
    validator: RefCell<Option<InputValidator>>,
    value_callbacks: RefCell<Vec<ValueCallback>>,
    step_boundaries: RefCell<Vec<BoundaryCallback>>,
    repeat_timer: RefCell<Option<glib::SourceId>>,
    stepping: Cell<bool>,
    step_changed: Cell<bool>,
}

#[derive(Clone)]
pub(super) struct CenteredStepper(Rc<StepperState>);

#[derive(Clone)]
pub(super) struct WeakCenteredStepper(Weak<StepperState>);

impl WeakCenteredStepper {
    pub(super) fn upgrade(&self) -> Option<CenteredStepper> {
        self.0.upgrade().map(CenteredStepper)
    }
}

impl PartialEq for CenteredStepper {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

thread_local! {
    static REGISTRY: RefCell<HashMap<usize, Weak<StepperState>>> = RefCell::new(HashMap::new());
}

fn widget_key(widget: &impl IsA<gtk::Widget>) -> usize {
    glib::translate::ToGlibPtr::<*mut gtk::ffi::GtkWidget>::to_glib_none(widget.upcast_ref()).0
        as usize
}

pub(super) fn from_widget(widget: &gtk::Widget) -> Option<CenteredStepper> {
    let key = widget_key(widget);
    REGISTRY.with(|map| {
        let mut map = map.borrow_mut();
        if let Some(weak) = map.get(&key) {
            if let Some(rc) = weak.upgrade() {
                return Some(CenteredStepper(rc));
            }
            map.remove(&key);
        }
        None
    })
}

pub(super) fn is_stepper_widget(widget: &gtk::Widget) -> bool {
    from_widget(widget).is_some()
}

pub(super) fn steppers_in(widget: &gtk::Widget) -> Vec<CenteredStepper> {
    let mut found = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut pending = vec![widget.clone()];
    while let Some(current) = pending.pop() {
        if let Some(stepper) = from_widget(&current) {
            let ptr = Rc::as_ptr(&stepper.0) as usize;
            if seen.insert(ptr) {
                found.push(stepper);
            }
        }
        let mut child = current.last_child();
        while let Some(next) = child {
            child = next.prev_sibling();
            pending.push(next);
        }
    }
    found
}

impl CenteredStepper {
    pub(super) fn with_range(lower: f64, upper: f64, step: f64) -> Self {
        Self::new(lower, upper, step, None)
    }

    pub(super) fn with_suffix(lower: f64, upper: f64, step: f64, suffix: &str) -> Self {
        Self::new(lower, upper, step, Some(suffix))
    }

    fn new(lower: f64, upper: f64, step: f64, suffix: Option<&str>) -> Self {
        let step = if step > 0. && step.is_finite() {
            step
        } else {
            1.
        };
        let adjustment = gtk::Adjustment::new(lower, lower, upper, step, step * 10., 0.);

        let root = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        // Fixed physical layout: minus always left, value centered, plus always right.
        root.set_direction(gtk::TextDirection::Ltr);
        root.add_css_class("stepper");
        root.set_valign(gtk::Align::Center);

        let dec = gtk::Button::new();
        dec.set_icon_name("list-remove-symbolic");
        dec.add_css_class("flat");
        dec.add_css_class("stepper-btn");
        dec.add_css_class("stepper-dec");
        dec.set_focusable(false);
        dec.set_can_focus(false);
        dec.update_property(&[gtk::accessible::Property::Label("Decrease value")]);

        let inc = gtk::Button::new();
        inc.set_icon_name("list-add-symbolic");
        inc.add_css_class("flat");
        inc.add_css_class("stepper-btn");
        inc.add_css_class("stepper-inc");
        inc.set_focusable(false);
        inc.set_can_focus(false);
        inc.update_property(&[gtk::accessible::Property::Label("Increase value")]);

        let entry = gtk::Entry::new();
        entry.set_has_frame(false);
        gtk::prelude::EditableExt::set_alignment(&entry, 0.5);
        entry.set_width_chars(5);
        entry.set_max_width_chars(8);
        entry.add_css_class("stepper-entry");
        entry.add_css_class("numeric");
        entry.set_accessible_role(gtk::AccessibleRole::SpinButton);

        let center = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        center.add_css_class("stepper-center");
        center.set_hexpand(true);
        center.set_halign(gtk::Align::Fill);

        if let Some(unit) = suffix {
            let run = gtk::Box::new(gtk::Orientation::Horizontal, 1);
            run.set_halign(gtk::Align::Center);
            run.set_hexpand(true);
            entry.set_width_chars(3);
            entry.set_max_width_chars(5);
            gtk::prelude::EditableExt::set_alignment(&entry, 1.0);
            entry.set_hexpand(false);
            let unit_label = gtk::Label::new(Some(unit));
            unit_label.add_css_class("stepper-suffix");
            unit_label.set_can_target(false);
            run.append(&entry);
            run.append(&unit_label);
            center.append(&run);
            root.add_css_class("stepper-has-suffix");
        } else {
            entry.set_hexpand(true);
            center.append(&entry);
        }

        let left_sep = gtk::Box::new(gtk::Orientation::Vertical, 0);
        left_sep.add_css_class("stepper-divider");
        left_sep.set_valign(gtk::Align::Center);
        left_sep.set_can_target(false);

        let right_sep = gtk::Box::new(gtk::Orientation::Vertical, 0);
        right_sep.add_css_class("stepper-divider");
        right_sep.set_valign(gtk::Align::Center);
        right_sep.set_can_target(false);

        root.append(&dec);
        root.append(&left_sep);
        root.append(&center);
        root.append(&right_sep);
        root.append(&inc);

        let state = Rc::new(StepperState {
            root: root.clone(),
            dec: dec.clone(),
            inc: inc.clone(),
            entry: entry.clone(),
            adjustment: adjustment.clone(),
            digits: Cell::new(0),
            formatting: Cell::new(false),
            validator: RefCell::new(None),
            value_callbacks: RefCell::new(Vec::new()),
            step_boundaries: RefCell::new(Vec::new()),
            repeat_timer: RefCell::new(None),
            stepping: Cell::new(false),
            step_changed: Cell::new(false),
        });
        let stepper = Self(state);

        // Register both root and entry in the safe lookup table and tie state lifetime to root.
        let root_key = widget_key(&root);
        let entry_key = widget_key(&entry);
        let weak_state = Rc::downgrade(&stepper.0);
        REGISTRY.with(|map| {
            let mut map = map.borrow_mut();
            map.insert(root_key, weak_state.clone());
            map.insert(entry_key, weak_state);
        });
        let anchor = RefCell::new(Some(Rc::clone(&stepper.0)));
        root.connect_destroy(move |_| {
            REGISTRY.with(|map| {
                map.borrow_mut().remove(&root_key);
            });
            anchor.borrow_mut().take();
        });
        entry.connect_destroy(move |_| {
            REGISTRY.with(|map| {
                map.borrow_mut().remove(&entry_key);
            });
        });

        stepper.wire_interactions();
        stepper.sync_text_from_value();
        stepper.sync_button_bounds();
        stepper
    }

    fn wire_interactions(&self) {
        // Keep root error/pending CSS mirrored when entry CSS classes change.
        let weak = Rc::downgrade(&self.0);
        self.0.entry.connect_css_classes_notify(move |entry| {
            if let Some(state) = weak.upgrade() {
                if entry.has_css_class("error") {
                    state.root.add_css_class("error");
                } else {
                    state.root.remove_css_class("error");
                }
                if entry.has_css_class("pending-edit") {
                    state.root.add_css_class("pending-edit");
                } else {
                    state.root.remove_css_class("pending-edit");
                }
            }
        });

        // Adjustment changes update displayed text, bounds sensitivity, and callbacks.
        let weak = Rc::downgrade(&self.0);
        self.0.adjustment.connect_value_changed(move |_| {
            if let Some(state) = weak.upgrade() {
                let stepper = CenteredStepper(state);
                stepper.sync_text_from_value();
                stepper.sync_button_bounds();
                stepper.notify_value_changed();
            }
        });
        let weak = Rc::downgrade(&self.0);
        self.0.adjustment.connect_changed(move |_| {
            if let Some(state) = weak.upgrade() {
                CenteredStepper(state).sync_button_bounds();
            }
        });

        // Wire minus and plus buttons with immediate step + 400ms/80ms press-and-hold repeat.
        for (button, direction) in [(&self.0.dec, -1.0_f64), (&self.0.inc, 1.0_f64)] {
            let press = gtk::GestureClick::new();
            press.set_button(gdk::BUTTON_PRIMARY);
            let weak = Rc::downgrade(&self.0);
            press.connect_pressed(move |gesture, _, _, _| {
                gesture.set_state(gtk::EventSequenceState::Claimed);
                let Some(state) = weak.upgrade() else { return };
                let stepper = CenteredStepper(state);
                if !stepper.0.root.is_sensitive() || !stepper.0.entry.is_sensitive() {
                    return;
                }
                stepper.stop_repeat();
                stepper.0.stepping.set(true);
                stepper.0.step_changed.set(false);
                if stepper.step_by(direction * stepper.0.adjustment.step_increment()) {
                    stepper.0.step_changed.set(true);
                }
                let weak_delay = Rc::downgrade(&stepper.0);
                let id = glib::timeout_add_local_once(Duration::from_millis(400), move || {
                    let Some(state) = weak_delay.upgrade() else {
                        return;
                    };
                    let stepper = CenteredStepper(state);
                    if !stepper.0.stepping.get() {
                        return;
                    }
                    let weak_rep = Rc::downgrade(&stepper.0);
                    let rep_id = glib::timeout_add_local(Duration::from_millis(80), move || {
                        let Some(state) = weak_rep.upgrade() else {
                            return glib::ControlFlow::Break;
                        };
                        let stepper = CenteredStepper(state);
                        if !stepper.0.stepping.get() || !stepper.0.root.is_mapped() {
                            return glib::ControlFlow::Break;
                        }
                        if stepper.step_by(direction * stepper.0.adjustment.step_increment()) {
                            stepper.0.step_changed.set(true);
                            glib::ControlFlow::Continue
                        } else {
                            glib::ControlFlow::Break
                        }
                    });
                    stepper.0.repeat_timer.replace(Some(rep_id));
                });
                stepper.0.repeat_timer.replace(Some(id));
            });

            let weak_rel = Rc::downgrade(&self.0);
            press.connect_released(move |_, _, _, _| {
                if let Some(state) = weak_rel.upgrade() {
                    CenteredStepper(state).finish_button_step(true);
                }
            });
            let weak_stop = Rc::downgrade(&self.0);
            press.connect_stopped(move |_| {
                if let Some(state) = weak_stop.upgrade() {
                    CenteredStepper(state).finish_button_step(true);
                }
            });
            let weak_cancel = Rc::downgrade(&self.0);
            press.connect_cancel(move |_, _| {
                if let Some(state) = weak_cancel.upgrade() {
                    CenteredStepper(state).finish_button_step(false);
                }
            });
            button.add_controller(press);

            // Programmatic / assistive click activation (e.g., `button.emit_clicked()`).
            let weak_click = Rc::downgrade(&self.0);
            button.connect_clicked(move |_| {
                let Some(state) = weak_click.upgrade() else {
                    return;
                };
                let stepper = CenteredStepper(state);
                if stepper.0.stepping.get() {
                    return;
                }
                if stepper.step_by(direction * stepper.0.adjustment.step_increment()) {
                    stepper.notify_step_boundary(true);
                }
            });
        }

        // Stop repeat cleanly on unmap.
        let weak_unmap = Rc::downgrade(&self.0);
        self.0.root.connect_unmap(move |_| {
            if let Some(state) = weak_unmap.upgrade() {
                CenteredStepper(state).finish_button_step(false);
            }
        });

        // Keyboard Up/Down/PageUp/PageDown stepping on the entry.
        let keys = gtk::EventControllerKey::new();
        let weak_key = Rc::downgrade(&self.0);
        keys.connect_key_pressed(move |_, key, _, _| {
            let Some(state) = weak_key.upgrade() else {
                return glib::Propagation::Proceed;
            };
            let stepper = CenteredStepper(state);
            let delta = match key {
                gdk::Key::Up => stepper.0.adjustment.step_increment(),
                gdk::Key::Down => -stepper.0.adjustment.step_increment(),
                gdk::Key::Page_Up => stepper.0.adjustment.page_increment(),
                gdk::Key::Page_Down => -stepper.0.adjustment.page_increment(),
                _ => return glib::Propagation::Proceed,
            };
            if stepper.step_by(delta) {
                stepper.0.step_changed.set(true);
            }
            glib::Propagation::Stop
        });
        let weak_krel = Rc::downgrade(&self.0);
        keys.connect_key_released(move |_, key, _, _| {
            if matches!(
                key,
                gdk::Key::Up | gdk::Key::Down | gdk::Key::Page_Up | gdk::Key::Page_Down
            ) {
                if let Some(state) = weak_krel.upgrade() {
                    let stepper = CenteredStepper(state);
                    if stepper.0.step_changed.replace(false) {
                        stepper.notify_step_boundary(true);
                    }
                }
            }
        });
        self.0.entry.add_controller(keys);

        // Scroll wheel steps ONLY when the numeric entry has focus; otherwise Inspector scrolls.
        let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
        let weak_scroll = Rc::downgrade(&self.0);
        scroll.connect_scroll(move |_, _, dy| {
            let Some(state) = weak_scroll.upgrade() else {
                return glib::Propagation::Proceed;
            };
            let stepper = CenteredStepper(state);
            if !stepper.0.entry.has_focus() || dy == 0. {
                return glib::Propagation::Proceed;
            }
            let dir = if dy < 0. { 1. } else { -1. };
            if stepper.step_by(dir * stepper.0.adjustment.step_increment()) {
                stepper.notify_step_boundary(true);
            }
            glib::Propagation::Stop
        });
        self.0.entry.add_controller(scroll);
    }

    fn stop_repeat(&self) {
        if let Some(source) = self.0.repeat_timer.borrow_mut().take() {
            source.remove();
        }
    }

    fn finish_button_step(&self, commit: bool) {
        self.stop_repeat();
        if self.0.stepping.replace(false) && self.0.step_changed.replace(false) {
            self.notify_step_boundary(commit);
        }
    }

    fn step_by(&self, delta: f64) -> bool {
        if !delta.is_finite() || delta == 0. {
            return false;
        }
        self.0.entry.remove_css_class("error");
        let adj = &self.0.adjustment;
        let current = adj.value();
        let next = (current + delta).clamp(adj.lower(), adj.upper());
        let digits = self.digits();
        let factor = 10_f64.powi(digits as i32);
        let snapped = (next * factor).round() / factor;
        let next = snapped.clamp(adj.lower(), adj.upper());
        if (next - current).abs() <= f64::EPSILON {
            return false;
        }
        adj.set_value(next);
        true
    }

    fn sync_button_bounds(&self) {
        let adj = &self.0.adjustment;
        let enabled = self.0.entry.is_sensitive();
        let val = adj.value();
        self.0
            .dec
            .set_sensitive(enabled && val > adj.lower() + 1e-9);
        self.0
            .inc
            .set_sensitive(enabled && val < adj.upper() - 1e-9);
    }

    pub(super) fn sync_text_from_value(&self) {
        if self.0.entry.has_css_class("error") {
            return;
        }
        let val = self.value();
        let digits = self.digits();
        let text = numeric_text(val, digits);
        let approximate = text == "0" && val != 0.;
        let prefix = if approximate { "Rounded display. " } else { "" };
        self.0.entry.update_property(&[
            gtk::accessible::Property::ValueNow(val),
            gtk::accessible::Property::ValueMin(self.0.adjustment.lower()),
            gtk::accessible::Property::ValueMax(self.0.adjustment.upper()),
            gtk::accessible::Property::ValueText(&format!(
                "{prefix}{}",
                numeric_readout(val, digits)
            )),
        ]);
        if self.0.entry.text().as_str() != text {
            let was = self.0.formatting.replace(true);
            self.0.entry.set_text(&text);
            self.0.formatting.set(was);
        }
    }

    fn notify_value_changed(&self) {
        let callbacks = self.0.value_callbacks.borrow();
        for cb in callbacks.iter() {
            cb(self);
        }
    }

    fn notify_step_boundary(&self, commit: bool) {
        let callbacks = self.0.step_boundaries.borrow();
        for cb in callbacks.iter() {
            cb(commit);
        }
    }

    pub(super) fn is_formatting(&self) -> bool {
        self.0.formatting.get()
    }

    pub(super) fn root(&self) -> &gtk::Box {
        &self.0.root
    }

    pub(super) fn dec_button(&self) -> &gtk::Button {
        &self.0.dec
    }

    pub(super) fn inc_button(&self) -> &gtk::Button {
        &self.0.inc
    }

    pub(super) fn adjustment(&self) -> gtk::Adjustment {
        self.0.adjustment.clone()
    }

    pub(super) fn downgrade(&self) -> WeakCenteredStepper {
        WeakCenteredStepper(Rc::downgrade(&self.0))
    }

    pub(super) fn value(&self) -> f64 {
        self.0.adjustment.value()
    }

    pub(super) fn value_as_int(&self) -> i32 {
        self.0.adjustment.value().round() as i32
    }

    pub(super) fn widget_name(&self) -> glib::GString {
        self.0.entry.widget_name()
    }

    pub(super) fn has_css_class(&self, class: &str) -> bool {
        self.0.entry.has_css_class(class)
    }

    pub(super) fn add_css_class(&self, class: &str) {
        self.0.entry.add_css_class(class);
        self.0.root.add_css_class(class);
    }

    pub(super) fn remove_css_class(&self, class: &str) {
        self.0.entry.remove_css_class(class);
        self.0.root.remove_css_class(class);
    }

    pub(super) fn is_mapped(&self) -> bool {
        self.0.entry.is_mapped()
    }

    pub(super) fn is_ancestor(&self, ancestor: &impl IsA<gtk::Widget>) -> bool {
        self.0.entry.is_ancestor(ancestor)
    }

    pub(super) fn grab_focus(&self) -> bool {
        self.0.entry.grab_focus()
    }

    pub(super) fn position(&self) -> i32 {
        self.0.entry.position()
    }

    pub(super) fn set_position(&self, pos: i32) {
        self.0.entry.set_position(pos);
    }

    pub(super) fn selection_bounds(&self) -> Option<(i32, i32)> {
        self.0.entry.selection_bounds()
    }

    pub(super) fn select_region(&self, start: i32, end: i32) {
        self.0.entry.select_region(start, end);
    }

    pub(super) fn add_controller(&self, controller: impl IsA<gtk::EventController>) {
        self.0.entry.add_controller(controller);
    }

    pub(super) fn update_property(&self, props: &[gtk::accessible::Property<'_>]) {
        self.0.entry.update_property(props);
    }

    pub(super) fn reset_property(&self, prop: gtk::AccessibleProperty) {
        self.0.entry.reset_property(prop);
    }

    pub(super) fn connect_changed(&self, f: impl Fn(&CenteredStepper) + 'static) {
        let weak = self.downgrade();
        self.0.entry.connect_changed(move |_| {
            if let Some(s) = weak.upgrade() {
                f(&s);
            }
        });
    }

    pub(super) fn connect_activate(&self, f: impl Fn(&CenteredStepper) + 'static) {
        let weak = self.downgrade();
        self.0.entry.connect_activate(move |_| {
            if let Some(s) = weak.upgrade() {
                f(&s);
            }
        });
    }

    pub(super) fn connect_unmap(&self, f: impl Fn(&CenteredStepper) + 'static) {
        let weak = self.downgrade();
        self.0.entry.connect_unmap(move |_| {
            if let Some(s) = weak.upgrade() {
                f(&s);
            }
        });
    }

    pub(super) fn connect_css_classes_notify(&self, f: impl Fn(&CenteredStepper) + 'static) {
        let weak = self.downgrade();
        self.0.entry.connect_css_classes_notify(move |_| {
            if let Some(s) = weak.upgrade() {
                f(&s);
            }
        });
    }

    pub(super) fn set_value(&self, value: f64) {
        let adj = &self.0.adjustment;
        let clamped = value.clamp(adj.lower(), adj.upper());
        if (adj.value() - clamped).abs() <= f64::EPSILON {
            self.sync_text_from_value();
            self.sync_button_bounds();
        } else {
            adj.set_value(clamped);
        }
    }

    pub(super) fn text(&self) -> glib::GString {
        self.0.entry.text()
    }

    pub(super) fn set_text(&self, text: &str) {
        self.0.entry.set_text(text);
    }

    pub(super) fn digits(&self) -> u32 {
        self.0.digits.get()
    }

    pub(super) fn set_digits(&self, digits: u32) {
        self.0.digits.set(digits.min(2));
        self.sync_text_from_value();
    }

    pub(super) fn set_increments(&self, step: f64, page: f64) {
        self.0.adjustment.set_step_increment(step);
        self.0.adjustment.set_page_increment(page);
    }

    pub(super) fn set_widget_name(&self, name: &str) {
        // Keep the original widget name directly on the editable center so focus & test hooks resolve cleanly.
        self.0.entry.set_widget_name(name);
    }

    pub(super) fn set_width_chars(&self, chars: i32) {
        self.0.entry.set_width_chars(chars);
    }

    pub(super) fn set_max_width_chars(&self, chars: i32) {
        self.0.entry.set_max_width_chars(chars);
    }

    pub(super) fn set_sensitive(&self, sensitive: bool) {
        self.0.entry.set_sensitive(sensitive);
        self.0.root.set_sensitive(sensitive);
        self.sync_button_bounds();
    }

    pub(super) fn set_deferred_tooltip(&self, text: &str) {
        set_deferred_tooltip(&self.0.entry, text);
        set_deferred_tooltip(&self.0.root, text);
    }

    pub(super) fn set_accessible_label(&self, label: &str) {
        self.0
            .entry
            .update_property(&[gtk::accessible::Property::Label(label)]);
        self.0
            .dec
            .update_property(&[gtk::accessible::Property::Label(&format!(
                "Decrease {label}"
            ))]);
        self.0
            .inc
            .update_property(&[gtk::accessible::Property::Label(&format!(
                "Increase {label}"
            ))]);
    }

    pub(super) fn remove_error(&self) {
        self.0.entry.remove_css_class("error");
        self.0.root.remove_css_class("error");
    }

    pub(super) fn add_error(&self) {
        self.0.entry.add_css_class("error");
        self.0.root.add_css_class("error");
    }

    pub(super) fn set_validator(
        &self,
        validator: impl Fn(&CenteredStepper) -> Result<f64, ()> + 'static,
    ) {
        self.0.validator.replace(Some(Box::new(validator)));
    }

    pub(super) fn connect_value_changed(&self, f: impl Fn(&CenteredStepper) + 'static) {
        self.0.value_callbacks.borrow_mut().push(Box::new(f));
    }

    pub(super) fn connect_step_boundary(&self, f: impl Fn(bool) + 'static) {
        self.0.step_boundaries.borrow_mut().push(Box::new(f));
    }

    pub(super) fn update(&self) {
        let parsed = {
            let validator = self.0.validator.borrow();
            if let Some(check) = validator.as_ref() {
                check(self)
            } else {
                let text = self.0.entry.text();
                let trimmed = text.trim();
                if trimmed == numeric_text(self.value(), self.digits()) {
                    Ok(self.value())
                } else {
                    trimmed
                        .parse::<f64>()
                        .ok()
                        .filter(|v| v.is_finite())
                        .map(|v| v.clamp(self.0.adjustment.lower(), self.0.adjustment.upper()))
                        .ok_or(())
                }
            }
        };
        match parsed {
            Ok(value) => {
                self.remove_error();
                self.set_value(value);
            }
            Err(()) => {
                self.add_error();
            }
        }
    }

    pub(super) fn cancel_step(&self) {
        self.stop_repeat();
        self.0.stepping.set(false);
        self.0.step_changed.set(false);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SliderTrack {
    Neutral,
    Temperature,
    Tint,
    Hue,
    Saturation,
    Vibrance,
    RedGain,
    GreenGain,
    BlueGain,
}

impl SliderTrack {
    fn is_spectrum(self) -> bool {
        !matches!(self, Self::Neutral)
    }

    fn stops(self, neutral_t: f64) -> Vec<(f64, [f64; 3])> {
        let n = neutral_t.clamp(0.12, 0.88);
        match self {
            Self::Neutral => Vec::new(),
            Self::Temperature => vec![
                (0.0, [0.15, 0.48, 0.90]),
                (n * 0.55, [0.40, 0.64, 0.88]),
                (n, [0.58, 0.60, 0.63]),
                (n + (1.0 - n) * 0.48, [0.85, 0.74, 0.36]),
                (1.0, [0.92, 0.69, 0.14]),
            ],
            Self::Tint => vec![
                (0.0, [0.16, 0.74, 0.36]),
                (n * 0.55, [0.43, 0.72, 0.52]),
                (n, [0.58, 0.60, 0.63]),
                (n + (1.0 - n) * 0.48, [0.78, 0.46, 0.72]),
                (1.0, [0.87, 0.22, 0.72]),
            ],
            Self::Hue => vec![
                (0.0, [0.08, 0.78, 0.80]),
                (1.0 / 6.0, [0.26, 0.48, 0.95]),
                (2.0 / 6.0, [0.66, 0.32, 0.92]),
                (3.0 / 6.0, [0.90, 0.28, 0.46]),
                (4.0 / 6.0, [0.92, 0.54, 0.18]),
                (5.0 / 6.0, [0.82, 0.78, 0.20]),
                (1.0, [0.18, 0.78, 0.42]),
            ],
            Self::Saturation => vec![
                (0.0, [0.34, 0.36, 0.39]),
                (n, [0.52, 0.53, 0.56]),
                (n + (1.0 - n) * 0.35, [0.74, 0.56, 0.33]),
                (n + (1.0 - n) * 0.70, [0.86, 0.38, 0.31]),
                (1.0, [0.88, 0.26, 0.56]),
            ],
            Self::Vibrance => vec![
                (0.0, [0.36, 0.38, 0.42]),
                (n, [0.54, 0.56, 0.58]),
                (n + (1.0 - n) * 0.42, [0.66, 0.65, 0.46]),
                (n + (1.0 - n) * 0.75, [0.81, 0.58, 0.31]),
                (1.0, [0.85, 0.42, 0.28]),
            ],
            Self::RedGain => vec![
                (0.0, [0.18, 0.48, 0.52]),
                (n, [0.54, 0.56, 0.58]),
                (n + (1.0 - n) * 0.50, [0.76, 0.38, 0.36]),
                (1.0, [0.88, 0.24, 0.24]),
            ],
            Self::GreenGain => vec![
                (0.0, [0.49, 0.24, 0.46]),
                (n, [0.54, 0.56, 0.58]),
                (n + (1.0 - n) * 0.50, [0.36, 0.68, 0.44]),
                (1.0, [0.20, 0.76, 0.36]),
            ],
            Self::BlueGain => vec![
                (0.0, [0.54, 0.45, 0.18]),
                (n, [0.54, 0.56, 0.58]),
                (n + (1.0 - n) * 0.50, [0.38, 0.54, 0.80]),
                (1.0, [0.22, 0.50, 0.94]),
            ],
        }
    }
}

fn rounded_pill(cr: &gtk::cairo::Context, x: f64, y: f64, w: f64, h: f64, radius: f64) {
    let r = radius.min(w * 0.5).min(h * 0.5);
    let pi = std::f64::consts::PI;
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -pi * 0.5, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, pi * 0.5);
    cr.arc(x + r, y + h - r, r, pi * 0.5, pi);
    cr.arc(x + r, y + r, r, pi, pi * 1.5);
    cr.close_path();
}

/// Build a zero-warning `.studio-scale` overlay with a custom-drawn hairline track
/// growing cleanly from its neutral value (0, 1, 6504K mired, or lower bound).
pub(super) fn wrap_studio_scale(scale: &gtk::Scale, neutral_scale_value: f64) -> gtk::Overlay {
    wrap_studio_scale_with_track(scale, neutral_scale_value, SliderTrack::Neutral)
}

/// Build a zero-warning `.studio-scale` overlay with either a neutral bipolar
/// darkroom track or a Lightroom-style color-spectrum gradient bar.
pub(super) fn wrap_studio_scale_with_track(
    scale: &gtk::Scale,
    neutral_scale_value: f64,
    track_style: SliderTrack,
) -> gtk::Overlay {
    scale.add_css_class("studio-scale");
    if track_style.is_spectrum() {
        scale.add_css_class("color-track");
    }
    scale.set_draw_value(false);
    scale.set_has_origin(false);
    scale.set_hexpand(true);

    let overlay = gtk::Overlay::new();
    overlay.add_css_class("studio-scale-host");
    overlay.set_hexpand(true);
    overlay.set_vexpand(false);
    overlay.set_valign(gtk::Align::Center);

    let track = gtk::DrawingArea::new();
    track.set_can_target(false);
    track.set_focusable(false);
    track.set_hexpand(true);
    track.set_vexpand(false);

    let scale_weak = scale.downgrade();
    track.set_draw_func(move |area, cr, width, height| {
        let Some(scale) = scale_weak.upgrade() else {
            return;
        };
        let adj = scale.adjustment();
        let lower = adj.lower();
        let upper = adj.upper();
        let span = upper - lower;
        if width <= 12 || height <= 2 || !span.is_finite() || span <= 0. {
            return;
        }
        let rtl = scale.direction() == gtk::TextDirection::Rtl;
        let pad = 7.0_f64;
        let left = pad;
        let right = (f64::from(width) - pad).max(left + 1.);
        let track_w = right - left;
        let cy = (f64::from(height) * 0.5).floor() + 0.5;

        let map_x = |v: f64| -> f64 {
            let t = ((v - lower) / span).clamp(0., 1.);
            let t = if rtl { 1. - t } else { t };
            left + t * track_w
        };

        #[allow(deprecated)]
        let role = |name: &str| {
            let ctx = area.style_context();
            ctx.lookup_color(name).unwrap_or_else(|| ctx.color())
        };
        let high_contrast = area.ancestor(gtk::Window::static_type()).is_some_and(|w| {
            w.has_css_class("high-contrast") || w.has_css_class("legacy-high-contrast")
        });

        let has_interior_neutral =
            neutral_scale_value > lower + span * 0.01 && neutral_scale_value < upper - span * 0.01;
        let origin_x = map_x(neutral_scale_value.clamp(lower, upper));
        let sensitive = scale.is_sensitive();

        if track_style.is_spectrum() && !high_contrast {
            let bar_h = 4.5_f64;
            let bar_y = cy - bar_h * 0.5;
            let neutral_t = ((neutral_scale_value - lower) / span).clamp(0., 1.);
            let grad = if rtl {
                gtk::cairo::LinearGradient::new(right, cy, left, cy)
            } else {
                gtk::cairo::LinearGradient::new(left, cy, right, cy)
            };
            let alpha = if sensitive { 0.94 } else { 0.36 };
            for (stop, [r, g, b]) in track_style.stops(neutral_t) {
                grad.add_color_stop_rgba(stop, r, g, b, alpha);
            }
            rounded_pill(cr, left, bar_y, track_w, bar_h, bar_h * 0.5);
            let _ = cr.set_source(&grad);
            let _ = cr.fill_preserve();
            cr.set_source_rgba(0.0, 0.0, 0.0, if sensitive { 0.24 } else { 0.12 });
            cr.set_line_width(0.75);
            let _ = cr.stroke();

            if has_interior_neutral {
                let tick_c = role("v_ink");
                cr.set_source_rgba(
                    tick_c.red().into(),
                    tick_c.green().into(),
                    tick_c.blue().into(),
                    if sensitive { 0.65 } else { 0.3 },
                );
                cr.set_line_width(1.0);
                let tx = origin_x.floor() + 0.5;
                cr.move_to(tx, bar_y - 2.0);
                cr.line_to(tx, bar_y + bar_h + 2.0);
                let _ = cr.stroke();
            }
            return;
        }

        // Neutral darkroom hairline track.
        let line_c = role(if high_contrast { "v_ink" } else { "v_edge" });
        cr.set_source_rgba(
            line_c.red().into(),
            line_c.green().into(),
            line_c.blue().into(),
            if high_contrast {
                1.0
            } else if sensitive {
                0.42
            } else {
                0.22
            },
        );
        cr.set_line_cap(gtk::cairo::LineCap::Round);
        cr.set_line_width(if high_contrast { 1.5 } else { 3.0 });
        cr.move_to(left, cy);
        cr.line_to(right, cy);
        let _ = cr.stroke();

        // Neutral tick mark when neutral sits strictly inside the range.
        if has_interior_neutral {
            let tick_c = role("v_edge");
            cr.set_source_rgba(
                tick_c.red().into(),
                tick_c.green().into(),
                tick_c.blue().into(),
                if high_contrast { 1.0 } else { 0.72 },
            );
            cr.set_line_width(1.0);
            let tx = origin_x.floor() + 0.5;
            cr.move_to(tx, cy - 3.5);
            cr.line_to(tx, cy + 3.5);
            let _ = cr.stroke();
        }

        // Active bipolar fill segment from neutral to current value.
        let cur_x = map_x(adj.value());
        if (cur_x - origin_x).abs() >= 1.0 {
            let fill_c = role(if sensitive { "v_rule" } else { "v_edge" });
            cr.set_source_rgba(
                fill_c.red().into(),
                fill_c.green().into(),
                fill_c.blue().into(),
                if sensitive { 0.92 } else { 0.45 },
            );
            cr.set_line_width(if high_contrast { 4.0 } else { 3.0 });
            cr.move_to(origin_x, cy);
            cr.line_to(cur_x, cy);
            let _ = cr.stroke();
        }
    });

    // Redraw custom track whenever value, bounds, sensitivity, or CSS classes change.
    let track_weak = track.downgrade();
    scale.adjustment().connect_value_changed(move |_| {
        if let Some(track) = track_weak.upgrade() {
            track.queue_draw();
        }
    });
    let track_weak = track.downgrade();
    scale.adjustment().connect_changed(move |_| {
        if let Some(track) = track_weak.upgrade() {
            track.queue_draw();
        }
    });
    let track_weak = track.downgrade();
    scale.connect_sensitive_notify(move |_| {
        if let Some(track) = track_weak.upgrade() {
            track.queue_draw();
        }
    });

    track.set_content_height(22);
    overlay.set_child(Some(&track));
    overlay.add_overlay(scale);
    overlay.set_measure_overlay(scale, true);
    overlay
}

#[cfg(test)]
mod tests {
    use super::SliderTrack;

    #[test]
    fn spectrum_slider_tracks_have_monotonic_stops_aligned_to_neutral() {
        let tracks = [
            SliderTrack::Temperature,
            SliderTrack::Tint,
            SliderTrack::Hue,
            SliderTrack::Saturation,
            SliderTrack::Vibrance,
            SliderTrack::RedGain,
            SliderTrack::GreenGain,
            SliderTrack::BlueGain,
        ];
        assert!(!SliderTrack::Neutral.is_spectrum());
        assert!(SliderTrack::Neutral.stops(0.5).is_empty());

        for track in tracks {
            assert!(track.is_spectrum());
            for neutral in [0.0, 0.25, 0.5, 0.55, 1.0] {
                let stops = track.stops(neutral);
                assert!(stops.len() >= 4, "{track:?} should have >= 4 stops");
                assert_eq!(stops.first().unwrap().0, 0.0);
                assert_eq!(stops.last().unwrap().0, 1.0);
                for pair in stops.windows(2) {
                    assert!(
                        pair[0].0 < pair[1].0,
                        "{track:?} stops must strictly increase at neutral={neutral}: {stops:?}"
                    );
                }
            }
        }

        // Verify Lightroom color physics: Temp goes cool blue -> warm amber, Tint goes green -> magenta.
        let temp = SliderTrack::Temperature.stops(0.55);
        assert!(temp[0].1[2] > temp[0].1[0], "Temp left should be cool blue");
        assert!(
            temp.last().unwrap().1[0] > temp.last().unwrap().1[2],
            "Temp right should be warm amber"
        );
        let tint = SliderTrack::Tint.stops(0.5);
        assert!(tint[0].1[1] > tint[0].1[0], "Tint left should be green");
        assert!(
            tint.last().unwrap().1[0] > tint.last().unwrap().1[1]
                && tint.last().unwrap().1[2] > tint.last().unwrap().1[1],
            "Tint right should be magenta"
        );
    }
}
