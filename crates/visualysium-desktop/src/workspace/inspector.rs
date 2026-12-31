use super::instruments::widgets;
use super::photo::PhotoDisclosure;
use super::*;
use visualysium_core::ops::{Curve, OperationKind};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum NumericTarget {
    Photo {
        tab: TabId,
        layer: LayerId,
        family: u32,
        instance: Option<OperationId>,
        parameter: usize,
    },
    Operation {
        tab: TabId,
        layer: LayerId,
        at: usize,
        id: OperationId,
        parameter: usize,
        linked: bool,
    },
    CurvePoint {
        tab: TabId,
        layer: LayerId,
        instance: Option<OperationId>,
        scope: usize,
        channel: usize,
        point: usize,
        coordinate: usize,
    },
    Opacity {
        tab: TabId,
        layer: LayerId,
    },
}
enum NumericEdit {
    Photo {
        family: u32,
        instance: Option<OperationId>,
        kind: visualysium_core::ops::OperationKind,
    },
    Command(Box<EditCommand>),
}

fn allows_live_preview(session: &editor::Session) -> bool {
    session.has_draft()
        || session
            .document
            .capture_project()
            .ok()
            .is_none_or(|c| c.cursor() >= c.history().len())
}

impl NumericEdit {
    fn preview(self, session: &mut editor::Session) -> Result<(), CoreError> {
        match self {
            Self::Photo {
                family,
                instance,
                kind,
            } => session.preview_photo(family, instance, kind),
            Self::Command(command) => session.update(*command),
        }
    }

    fn apply(self, session: &mut editor::Session) -> Result<(), CoreError> {
        match self {
            Self::Photo {
                family,
                instance,
                kind,
            } => {
                session.preview_photo(family, instance, kind)?;
                session.commit()
            }
            Self::Command(command) => {
                session.update(*command)?;
                session.commit()
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct PendingNumeric {
    target: NumericTarget,
    revision: Revision,
    value: f64,
    point_x: Option<f32>,
}

impl PendingNumeric {
    fn take(slot: &Cell<Option<Self>>, target: NumericTarget) -> Option<Self> {
        let candidate = slot.get().filter(|pending| pending.target == target)?;
        slot.set(None);
        Some(candidate)
    }
}

pub(super) fn adjustment_key(key: gdk::Key) -> bool {
    matches!(
        key,
        gdk::Key::Left
            | gdk::Key::Right
            | gdk::Key::Up
            | gdk::Key::Down
            | gdk::Key::Home
            | gdk::Key::End
            | gdk::Key::Page_Up
            | gdk::Key::Page_Down
    )
}

pub(super) fn cancel_native_edit(widget: &impl IsA<gtk::Widget>) {
    for descendant in widgets(widget.upcast_ref()) {
        let controllers = descendant.observe_controllers();
        for controller in (0..controllers.n_items())
            .filter_map(|i| controllers.item(i).and_downcast::<gtk::Gesture>())
        {
            controller.reset();
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
enum PointerSequence {
    Primary,
    Touch(gdk::EventSequence),
}

impl PointerSequence {
    fn button(button: u32) -> Option<Self> {
        (button == 1).then_some(Self::Primary)
    }
}

#[derive(Default)]
struct HeldKey {
    active: Cell<Option<u32>>,
    suppressed: Cell<Option<u32>>,
}

impl HeldKey {
    fn press(&self, code: u32) -> bool {
        if self.suppressed.get() == Some(code) {
            return false;
        }
        if self.active.get().is_none() {
            self.active.set(Some(code));
        }
        self.active.get() == Some(code)
    }

    fn cancel(&self) {
        if let Some(code) = self.active.take() {
            self.suppressed.set(Some(code));
        }
    }

    fn release(&self, code: u32) -> bool {
        if self.suppressed.get() == Some(code) {
            self.suppressed.take();
            return false;
        }
        if self.active.get() == Some(code) {
            self.active.take();
            return true;
        }
        false
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct BoundarySample {
    value: f64,
    changes: u64,
}

#[derive(Default)]
pub(super) struct EditBoundaryQueue(RefCell<Option<Box<dyn FnOnce()>>>);

impl EditBoundaryQueue {
    fn finish(&self) {
        let pending = self.0.take();
        if let Some(pending) = pending {
            pending();
        }
    }
}

#[derive(Default)]
struct EditBoundary {
    pointer: RefCell<Option<(PointerSequence, BoundarySample)>>,
    blocked_pointer: RefCell<Option<PointerSequence>>,
    key: HeldKey,
    key_value: Cell<Option<BoundarySample>>,
    scroll_value: Cell<Option<BoundarySample>>,
    released: Cell<Option<BoundarySample>>,
    changes: Cell<u64>,
}

impl EditBoundary {
    fn start_pointer(&self, owner: PointerSequence, value: BoundarySample) {
        if self.pointer.borrow().is_none() && self.blocked_pointer.borrow().is_none() {
            self.pointer.replace(Some((owner, value)));
        }
    }

    fn release_pointer(&self, owner: &PointerSequence) -> Option<BoundarySample> {
        if self.blocked_pointer.borrow().as_ref() == Some(owner) {
            self.blocked_pointer.take();
        }
        if self
            .pointer
            .borrow()
            .as_ref()
            .is_some_and(|(active, _)| active == owner)
        {
            return self.pointer.take().map(|(_, value)| value);
        }
        None
    }

    fn cancel(&self) {
        if let Some((owner, _)) = self.pointer.take() {
            self.blocked_pointer.replace(Some(owner));
        }
        self.released.take();
        self.scroll_value.take();
        self.key.cancel();
    }

    fn complete(&self, sample: BoundarySample) -> bool {
        self.released.take().is_some_and(|before| before != sample)
    }

    fn sample(&self, widget: &gtk::Widget) -> Option<BoundarySample> {
        boundary_value(widget).map(|value| BoundarySample {
            value,
            changes: self.changes.get(),
        })
    }
}

fn boundary_value(widget: &gtk::Widget) -> Option<f64> {
    if let Some(stepper) = stepper::from_widget(widget) {
        Some(stepper.value())
    } else {
        widget.downcast_ref::<gtk::Range>().map(gtk::Range::value)
    }
}

pub(super) fn connect_edit_boundaries(
    widget: &impl IsA<gtk::Widget>,
    queue: &Rc<EditBoundaryQueue>,
    finish: impl Fn(bool) + 'static,
) {
    let widget = widget.upcast_ref::<gtk::Widget>();
    if let Some(stepper) = stepper::from_widget(widget) {
        let finish = Rc::new(finish);
        stepper.connect_step_boundary(move |commit| finish(commit));
        return;
    }
    let finish = Rc::new(finish);
    let boundary = Rc::new(EditBoundary::default());
    let state = boundary.clone();
    if let Some(range) = widget.downcast_ref::<gtk::Range>() {
        range
            .connect_value_changed(move |_| state.changes.set(state.changes.get().wrapping_add(1)));
    }
    let events = gtk::EventControllerLegacy::new();
    events.set_propagation_phase(gtk::PropagationPhase::Capture);
    let state = boundary.clone();
    let done = finish.clone();
    let released = queue.clone();
    events.connect_event(move |controller, event| {
        let Some(widget) = controller.widget() else {
            return glib::Propagation::Proceed;
        };
        let Some(value) = state.sample(&widget) else {
            return glib::Propagation::Proceed;
        };
        let kind = event.event_type();
        let owner = match kind {
            gdk::EventType::ButtonPress | gdk::EventType::ButtonRelease => {
                let Some(owner) = event
                    .downcast_ref::<gdk::ButtonEvent>()
                    .and_then(|event| PointerSequence::button(event.button()))
                else {
                    return glib::Propagation::Proceed;
                };
                Some(owner)
            }
            gdk::EventType::TouchBegin | gdk::EventType::TouchEnd | gdk::EventType::TouchCancel => {
                Some(PointerSequence::Touch(event.event_sequence()))
            }
            _ => None,
        };
        let before = match kind {
            gdk::EventType::ButtonPress | gdk::EventType::TouchBegin => {
                released.finish();
                if state.key.active.get().is_some() {
                    return glib::Propagation::Stop;
                }
                state.start_pointer(owner.unwrap(), state.sample(&widget).unwrap_or(value));
                None
            }
            gdk::EventType::MotionNotify | gdk::EventType::TouchUpdate => {
                if state.blocked_pointer.borrow().is_some() {
                    return glib::Propagation::Stop;
                }
                None
            }
            gdk::EventType::ButtonRelease | gdk::EventType::TouchEnd => {
                state.release_pointer(&owner.unwrap())
            }
            gdk::EventType::TouchCancel => {
                if state.release_pointer(&owner.unwrap()).is_some() {
                    state.cancel();
                    done(false);
                }
                None
            }
            gdk::EventType::GrabBroken => {
                state.cancel();
                state.blocked_pointer.take();
                done(false);
                None
            }
            gdk::EventType::Scroll
                if state.pointer.borrow().is_none() && state.key.active.get().is_none() =>
            {
                if let Some(scroll) = event.downcast_ref::<gdk::ScrollEvent>() {
                    if scroll.direction() == gdk::ScrollDirection::Smooth && !scroll.is_stop() {
                        state
                            .scroll_value
                            .set(Some(state.scroll_value.get().unwrap_or(value)));
                        None
                    } else {
                        Some(state.scroll_value.take().unwrap_or(value))
                    }
                } else {
                    None
                }
            }
            _ => None,
        };
        if let Some(before) = before {
            // GTK can still deliver the final adjustment after capture.
            released.finish();
            state.released.set(Some(before));
            let state = state.clone();
            let done = done.clone();
            let widget = widget.downgrade();
            released.0.replace(Some(Box::new(move || {
                if widget
                    .upgrade()
                    .and_then(|widget| state.sample(&widget))
                    .is_some_and(|value| state.complete(value))
                {
                    done(true);
                }
            })));
            let queue = Rc::downgrade(&released);
            glib::idle_add_local_full(glib::Priority::HIGH, move || {
                if let Some(queue) = queue.upgrade() {
                    queue.finish();
                }
                glib::ControlFlow::Break
            });
        }
        glib::Propagation::Proceed
    });
    widget.add_controller(events);
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let state = boundary.clone();
    let released = queue.clone();
    keys.connect_key_pressed(move |controller, key, code, _| {
        if key == gdk::Key::Escape {
            state.cancel();
        } else if adjustment_key(key) {
            // The text entry owns caret movement; only native step keys start a spin gesture.
            let Some(widget) = controller.widget() else {
                return glib::Propagation::Proceed;
            };
            if stepper::is_stepper_widget(&widget)
                && !matches!(
                    key,
                    gdk::Key::Up | gdk::Key::Down | gdk::Key::Page_Up | gdk::Key::Page_Down
                )
            {
                return glib::Propagation::Proceed;
            }
            if state.pointer.borrow().is_some() {
                return glib::Propagation::Stop;
            }
            released.finish();
            if state.key.active.get().is_none() {
                state.key_value.set(state.sample(&widget));
            }
            if !state.key.press(code) {
                return glib::Propagation::Stop;
            }
        }
        glib::Propagation::Proceed
    });
    let unmapped = finish.clone();
    let state = boundary.clone();
    widget.connect_unmap(move |_| {
        state.cancel();
        state.blocked_pointer.take();
        state.key.suppressed.take();
        unmapped(false);
    });
    keys.connect_key_released(move |controller, _, code, _| {
        if boundary.key.release(code)
            && controller
                .widget()
                .and_then(|widget| boundary.sample(&widget))
                .is_some_and(|value| Some(value) != boundary.key_value.take())
        {
            finish(true);
        }
    });
    widget.add_controller(keys);
}

const WARM_MIRED: f64 = 500.;
const COOL_MIRED: f64 = 40.;
// Shape the normalized reciprocal range so about 65% of the track covers 2000–7000 K.
const TEMPERATURE_CURVE: f64 = 1.7;

fn kelvin_to_slider(kelvin: f64) -> f64 {
    let mired = 1e6 / kelvin;
    ((WARM_MIRED - mired) / (WARM_MIRED - COOL_MIRED)).powf(TEMPERATURE_CURVE)
}

fn slider_to_kelvin(position: f64) -> f64 {
    let mired = WARM_MIRED - position.powf(1. / TEMPERATURE_CURVE) * (WARM_MIRED - COOL_MIRED);
    // The document stores f32 Kelvin. Use its precision at the slider boundary.
    f64::from((1e6 / mired) as f32)
}

pub(super) fn numeric_text(value: f64, digits: u32) -> String {
    let digits = digits.min(2);
    let factor = 10_f64.powi(digits as i32);
    let rounded = if value.abs() <= f64::MAX / factor {
        let lower = (value.abs() * factor).floor();
        let midpoint = (lower + 0.5) / factor;
        let magnitude = if value.abs() >= midpoint {
            lower + 1.
        } else {
            lower
        };
        (magnitude / factor).copysign(value)
    } else {
        value
    };
    if rounded == 0. {
        return "0".into();
    }
    let text = format!("{rounded:.precision$}", precision = digits as usize);
    if digits == 0 {
        text
    } else {
        text.trim_end_matches('0').trim_end_matches('.').into()
    }
}

pub(super) fn numeric_readout(value: f64, digits: u32) -> String {
    let text = numeric_text(value, digits);
    if text == "0" && value != 0. {
        let unit = numeric_text(10_f64.powi(-(digits as i32)), digits);
        return if value < 0. {
            format!(">−{unit}")
        } else {
            format!("<{unit}")
        };
    }
    text
}

fn parameter_digits(label: &str) -> u32 {
    if label.contains("Kelvin") || label.contains("(K)") {
        0
    } else {
        2
    }
}

pub(super) fn spin_input(spin: &stepper::CenteredStepper) -> Result<f64, ()> {
    let text = spin.text();
    if text == numeric_text(spin.value(), spin.digits()) {
        return Ok(spin.value());
    }
    if text.contains(['e', 'E'])
        || text
            .split_once('.')
            .is_some_and(|(_, fraction)| fraction.len() > spin.digits() as usize)
    {
        return Err(());
    }
    text.parse::<f64>()
        .ok()
        .filter(|value| value.is_finite())
        .ok_or(())
}

pub(super) fn configure_spin_input(
    spin: &stepper::CenteredStepper,
    label: &str,
    low: f64,
    high: f64,
) -> gtk::Label {
    let note = body("");
    note.add_css_class("numeric-error");
    note.set_visible(false);
    let field = label.to_owned();
    let invalid_value = format!("{label}: correct the value for this operation.");
    let help = note.downgrade();
    spin.set_validator(move |spin| {
        if let Ok(value) = spin_input(spin) {
            if (low..=high).contains(&value) || value == spin.value() {
                spin.remove_css_class("error");
                return Ok(value);
            }
        }
        let digits = spin.digits();
        let message = format!(
            "{field}: enter a value from {} to {} with at most {digits} decimal places.",
            numeric_readout(low, digits),
            numeric_readout(high, digits),
        );
        if let Some(help) = help.upgrade() {
            help.set_text(&message);
        }
        spin.update_property(&[gtk::accessible::Property::Description(&message)]);
        spin.add_css_class("error");
        Err(())
    });
    let help = note.downgrade();
    spin.connect_css_classes_notify(move |spin| {
        if let Some(help) = help.upgrade() {
            let invalid = spin.has_css_class("error");
            help.set_visible(invalid);
            if invalid && help.text().is_empty() {
                help.set_text(&invalid_value);
                spin.update_property(&[gtk::accessible::Property::Description(&invalid_value)]);
            } else if !invalid {
                help.set_text("");
                spin.reset_property(gtk::AccessibleProperty::Description);
            }
        }
    });
    note
}

pub(super) fn connect_local_spin_text(
    spin: &stepper::CenteredStepper,
    eligible: impl Fn(&stepper::CenteredStepper) -> bool + 'static,
    finish: impl Fn(&stepper::CenteredStepper, bool) + 'static,
) {
    let eligible = Rc::new(eligible);
    let finish = Rc::new(finish);
    let edited = Rc::new(RefCell::new(None::<Rc<str>>));
    let syncing = Cell::new(false);
    let can_stage = eligible.clone();
    let dirty = edited.clone();
    spin.connect_changed(move |spin| {
        if syncing.get() || spin.is_formatting() || !can_stage(spin) {
            return;
        }
        let text = spin.text();
        if text == numeric_text(spin.value(), spin.digits()) {
            return;
        }
        dirty.replace(Some(Rc::from(text.as_str())));
        if text.ends_with('.') {
            return;
        }
        let adjustment = spin.adjustment();
        if spin_input(spin)
            .is_ok_and(|value| (adjustment.lower()..=adjustment.upper()).contains(&value))
        {
            let cursor = spin.position();
            let selection = spin.selection_bounds();
            syncing.set(true);
            spin.update();
            spin.set_text(&text);
            if let Some((start, end)) = selection {
                spin.select_region(start, end);
            } else {
                spin.set_position(cursor);
            }
            syncing.set(false);
        }
    });
    let can_finish = eligible.clone();
    let enter = finish.clone();
    let dirty = edited.clone();
    spin.connect_activate(move |spin| {
        if can_finish(spin) {
            dirty.take();
            spin.update();
            if !spin.has_css_class("error") {
                enter(spin, false);
            } else {
                dirty.replace(Some(Rc::from(spin.text().as_str())));
            }
        }
    });
    let dirty = edited.clone();
    spin.connect_unmap(move |_| {
        dirty.take();
    });
    let focus = gtk::EventControllerFocus::new();
    let field = spin.downgrade();
    focus.connect_leave(move |focus| {
        if !field
            .upgrade()
            .is_some_and(|spin| spin.is_mapped() && eligible(&spin))
        {
            edited.take();
            return;
        }
        let Some(text) = edited.borrow().clone() else {
            return;
        };
        let (field, focus) = (field.clone(), focus.downgrade());
        let (edited, eligible, finish) = (edited.clone(), eligible.clone(), finish.clone());
        // A commit can unparent the field while GTK is still walking the old focus chain.
        glib::idle_add_local_once(move || {
            if focus.upgrade().is_none_or(|focus| focus.contains_focus())
                || !edited
                    .borrow()
                    .as_ref()
                    .is_some_and(|current| Rc::ptr_eq(current, &text))
            {
                return;
            }
            edited.take();
            let Some(spin) = field
                .upgrade()
                .filter(|spin| spin.is_mapped() && eligible(spin))
            else {
                return;
            };
            if spin.text() != text.as_ref()
                && (spin.text() != numeric_text(spin.value(), spin.digits())
                    || text.parse::<f64>().ok() != Some(spin.value()))
            {
                return;
            }
            spin.update();
            if spin.has_css_class("error") {
                edited.replace(Some(Rc::from(spin.text().as_str())));
                spin.grab_focus();
            } else {
                finish(&spin, true);
            }
        });
    });
    spin.add_controller(focus);
}

fn short_photo_label(label: &str) -> &str {
    match label {
        "Exposure (EV)" => "Exposure",
        "Temperature (K)" | "Temperature (Kelvin)" => "Temp",
        "Black (linear)" => "Blacks",
        "White (linear)" => "Whites",
        "Red gain" => "Red",
        "Green gain" => "Green",
        "Blue gain" => "Blue",
        "Spatial sigma" | "Spatial σ" => "Spatial σ",
        "Range sigma" | "Range σ" => "Range σ",
        _ => label.split(" (").next().unwrap_or(label),
    }
}

fn photo_slider_track(target: NumericTarget) -> stepper::SliderTrack {
    match target {
        NumericTarget::Photo {
            family: 8,
            parameter: 0,
            ..
        } => stepper::SliderTrack::Temperature,
        NumericTarget::Photo {
            family: 8,
            parameter: 1,
            ..
        } => stepper::SliderTrack::Tint,
        NumericTarget::Photo {
            family: 9,
            parameter: 0,
            ..
        } => stepper::SliderTrack::Hue,
        NumericTarget::Photo {
            family: 9,
            parameter: 1,
            ..
        } => stepper::SliderTrack::Saturation,
        NumericTarget::Photo {
            family: 10,
            parameter: 0,
            ..
        } => stepper::SliderTrack::Vibrance,
        NumericTarget::Photo {
            family: 4,
            parameter: 0,
            ..
        } => stepper::SliderTrack::RedGain,
        NumericTarget::Photo {
            family: 4,
            parameter: 1,
            ..
        } => stepper::SliderTrack::GreenGain,
        NumericTarget::Photo {
            family: 4,
            parameter: 2,
            ..
        } => stepper::SliderTrack::BlueGain,
        _ => stepper::SliderTrack::Neutral,
    }
}

fn neutral_photo_value(target: NumericTarget, lo: f64, hi: f64) -> f64 {
    match target {
        NumericTarget::Photo {
            family, parameter, ..
        } => {
            let def = editor::default_operation(family);
            if let Some(param) = editor::parameters(&def).get(parameter) {
                if family == 8 && parameter == 0 {
                    return kelvin_to_slider(param.value);
                }
                return param.value.clamp(lo, hi);
            }
            lo
        }
        _ => {
            if lo < 0. && hi > 0. {
                0.
            } else {
                lo
            }
        }
    }
}

fn curve_point_summary(point: usize, count: usize, [input, output]: [f32; 2]) -> String {
    format!(
        "Point {} of {count} · In {} · Out {}",
        point + 1,
        numeric_readout(f64::from(input), 2),
        numeric_readout(f64::from(output), 2)
    )
}

fn photo_target_subtitle(name: &str) -> Option<&str> {
    (!name.is_empty() && name != "Background").then_some(name)
}

struct CurvePlot {
    width: f64,
    height: f64,
    low: f64,
    high: f64,
}

impl CurvePlot {
    fn new(width: i32, height: i32, extended: bool) -> Self {
        let (low, high) = if extended { (-4., 4.) } else { (0., 1.) };
        Self {
            width: f64::from((width - 32).max(1)),
            height: f64::from((height - 24).max(1)),
            low,
            high,
        }
    }

    fn position(&self, [x, y]: [f32; 2]) -> [f64; 2] {
        [
            24. + f64::from(x) * self.width,
            8. + ((self.high - f64::from(y)) / (self.high - self.low)).clamp(0., 1.) * self.height,
        ]
    }

    fn value(&self, x: f64, y: f64) -> [f32; 2] {
        [
            ((x - 24.) / self.width).clamp(0., 1.) as f32,
            (self.high - ((y - 8.) / self.height).clamp(0., 1.) * (self.high - self.low)) as f32,
        ]
    }

    fn hit(&self, nodes: &[[f32; 2]], x: f64, y: f64) -> Option<usize> {
        nodes
            .iter()
            .enumerate()
            .map(|(i, node)| {
                let [px, py] = self.position(*node);
                (i, (x - px).hypot(y - py))
            })
            .filter(|&(_, distance)| distance <= 16.)
            .min_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.0.cmp(&b.0)))
            .map(|(i, _)| i)
    }
}

const CURVE_GAP: f32 = 1e-6;

fn clamp_curve_x(x: f32, previous: f32, next: f32) -> Option<f32> {
    let mut low = previous + CURVE_GAP;
    let mut high = next - CURVE_GAP;
    if low - previous < CURVE_GAP {
        low = low.next_up();
    }
    if next - high < CURVE_GAP {
        high = high.next_down();
    }
    (low <= high).then(|| x.clamp(low, high))
}

#[derive(Clone, Copy)]
enum CurveNodeEdit {
    Insert([f32; 2]),
    Remove(usize),
    Reset,
}

impl CurveNodeEdit {
    fn apply(self, curve: &mut Curve) -> Option<usize> {
        match self {
            Self::Insert([x, y])
                if curve.nodes.len() < 64 && x.is_finite() && (-4. ..=4.).contains(&y) =>
            {
                let at = curve
                    .nodes
                    .partition_point(|node| node[0] < x)
                    .clamp(1, curve.nodes.len() - 1);
                let x = clamp_curve_x(x, curve.nodes[at - 1][0], curve.nodes[at][0])?;
                curve.nodes.insert(at, [x, y]);
                Some(at)
            }
            Self::Remove(at) if at > 0 && at < curve.nodes.len() - 1 => {
                curve.nodes.remove(at);
                Some(at.min(curve.nodes.len() - 2))
            }
            Self::Reset if curve.nodes != Curve::default().nodes => {
                *curve = Curve::default();
                Some(0)
            }
            _ => None,
        }
    }
}

impl NumericTarget {
    fn tab(self) -> TabId {
        match self {
            Self::Photo { tab, .. }
            | Self::Operation { tab, .. }
            | Self::CurvePoint { tab, .. }
            | Self::Opacity { tab, .. } => tab,
        }
    }
    fn widget_name(self) -> String {
        match self {
            Self::Photo {
                family, parameter, ..
            } => format!("photo-value-{family}-{parameter}"),
            Self::Operation { id, parameter, .. } => format!("adjustment-value-{id:?}-{parameter}"),
            Self::CurvePoint {
                point, coordinate, ..
            } => format!("curve-point-{point}-{coordinate}"),
            Self::Opacity { .. } => "layer-opacity-value".into(),
        }
    }

    fn curve_point(self, session: &editor::Session) -> Option<([f32; 2], usize)> {
        let Self::CurvePoint {
            layer,
            instance,
            scope,
            channel,
            point,
            ..
        } = self
        else {
            return None;
        };
        if session.selected != Some(layer) {
            return None;
        }
        let (_, operation) = session.photo_operation(11, instance).ok()?;
        let visualysium_core::ops::OperationKind::Curves { scopes } = operation.kind else {
            return None;
        };
        let nodes = &scopes.get(scope)?.get(channel)?.nodes;
        Some((*nodes.get(point)?, nodes.len()))
    }
    fn edit(
        self,
        s: &editor::Session,
        value: f64,
        point_x: Option<f32>,
    ) -> Result<NumericEdit, CoreError> {
        let command = match self {
            Self::Photo {
                layer,
                family,
                instance,
                parameter,
                ..
            } => {
                if s.selected != Some(layer) {
                    return Err(CoreError::StalePreimage);
                }
                let (_, mut op) = s.photo_operation(family, instance)?;
                editor::set_parameter(&mut op.kind, parameter, value as f32)?;
                return Ok(NumericEdit::Photo {
                    family,
                    instance,
                    kind: op.kind,
                });
            }
            Self::Operation {
                layer,
                at,
                id,
                parameter,
                linked,
                ..
            } => {
                if s.selected != Some(layer) || s.operation != Some(at) {
                    return Err(CoreError::StalePreimage);
                }
                let mut operation = s.curve_operation(at, id).ok_or(CoreError::StalePreimage)?;
                if linked {
                    if let visualysium_core::ops::OperationKind::RgbGain { gains } =
                        &mut operation.kind
                    {
                        let previous = gains[parameter];
                        if previous == 0. {
                            return Err(CoreError::InvalidParameter(
                                "unlink RGB gains before changing a zero gain",
                            ));
                        }
                        for gain in gains {
                            *gain *= value as f32 / previous;
                        }
                        operation.kind.validate()?;
                    } else {
                        editor::set_parameter(&mut operation.kind, parameter, value as f32)?;
                    }
                } else {
                    editor::set_parameter(&mut operation.kind, parameter, value as f32)?;
                }
                Ok(EditCommand::SetOperation {
                    layer,
                    at,
                    operation,
                })
            }
            Self::CurvePoint {
                layer,
                instance,
                scope,
                channel,
                point,
                coordinate,
                ..
            } => {
                if s.selected != Some(layer) {
                    return Err(CoreError::StalePreimage);
                }
                let (_, mut operation) = s.photo_operation(11, instance)?;
                let visualysium_core::ops::OperationKind::Curves { scopes } = &mut operation.kind
                else {
                    return Err(CoreError::StalePreimage);
                };
                let nodes = &mut scopes[scope][channel].nodes;
                if point >= nodes.len() {
                    return Err(CoreError::StalePreimage);
                }
                let new_x = if coordinate == 0 {
                    Some(value as f32)
                } else {
                    point_x
                };
                if let Some(x) = new_x {
                    if point == 0 || point + 1 == nodes.len() {
                        return Err(CoreError::InvalidParameter("endpoint input is fixed"));
                    }
                    if x - nodes[point - 1][0] < CURVE_GAP || nodes[point + 1][0] - x < CURVE_GAP {
                        return Err(CoreError::InvalidParameter(
                            "curve inputs must be separated and in increasing order",
                        ));
                    }
                    nodes[point][0] = x;
                }
                nodes[point][coordinate] = value as f32;
                operation.kind.validate()?;
                return Ok(NumericEdit::Photo {
                    family: 11,
                    instance,
                    kind: operation.kind,
                });
            }
            Self::Opacity { layer, .. } => {
                if s.selected != Some(layer) {
                    return Err(CoreError::StalePreimage);
                }
                Ok(EditCommand::SetLayer {
                    layer,
                    patch: LayerPatch {
                        opacity: Some((value / 100.) as f32),
                        ..Default::default()
                    },
                })
            }
        }?;
        Ok(NumericEdit::Command(Box::new(command)))
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum NumericInput {
    Spin,
    Scale,
}

impl Workspace {
    pub(super) fn rebuild_inspector(self: &Rc<Self>) {
        // GTK can emit focus-leave and input while removing widgets or restoring focus.
        let previous = self.rebuilding_inspector.replace(true);
        self.rebuild_inspector_contents();
        self.rebuilding_inspector.set(previous);
    }

    fn rebuild_inspector_contents(self: &Rc<Self>) {
        self.pending_numeric.take();
        self.restore_photo_scroll();
        let mut focused = gtk::prelude::GtkWindowExt::focus(&self.window);
        let mut focus_name = None;
        while let Some(widget) = focused {
            if widget.widget_name().starts_with("adjustment-")
                || widget.widget_name().starts_with("photo-value-")
                || widget.widget_name().starts_with("photo-scale-")
                || widget.widget_name() == "layer-opacity-value"
                || widget.widget_name().starts_with("curve-")
            {
                focus_name = Some(widget.widget_name().to_string());
                break;
            }
            focused = widget.parent();
        }
        // Inspector widgets are bounded by a native scroller, including at 200%
        // text scaling. The photograph never has to shrink the controls' text.
        self.buttons
            .borrow_mut()
            .retain(|(_, b)| !b.is_ancestor(&self.inspector) && !b.is_ancestor(&self.layers));
        clear_box(&self.inspector);
        if self.viewer.get() {
            clear_box(&self.layers);
            return;
        }
        let (tab_id, session, readonly) = {
            let tabs = self.tabs.borrow();
            let Some(t) = tabs.active() else {
                clear_box(&self.layers);
                self.inspector.append(&heading("Adjustments"));
                self.inspector.append(&body(
                    "Open a photograph to develop its ordered adjustment stack.",
                ));
                self.inspector
                    .append(&gtk::Separator::new(gtk::Orientation::Horizontal));
                return;
            };
            let session = t.session.as_ref().map(|s| {
                (
                    s.snapshot(),
                    s.selected,
                    s.operation,
                    s.operations(),
                    s.editable_target(),
                    s.provenance.clone(),
                    s.warnings.clone(),
                )
            });
            (t.id, session, t.readonly.as_ref().map(|(_, r)| r.clone()))
        };
        if let Some(reason) = readonly {
            clear_box(&self.layers);
            self.inspector.append(&heading("Read-only project"));
            self.inspector.append(&body(&reason));
            return;
        }
        let Some((snapshot, selected, selected_op, ops, editable, provenance, warnings)) = session
        else {
            clear_box(&self.layers);
            self.inspector.append(&heading("Document"));
            self.inspector
                .append(&body("Opening or waiting for a valid local document."));
            return;
        };
        self.rebuild_history(tab_id);
        let target = selected
            .and_then(|id| snapshot.state.layer(id).ok())
            .map(|l| l.name.clone())
            .unwrap_or_else(|| "Choose a target layer".into());
        let target_row = gtk::Box::new(gtk::Orientation::Vertical, 2);
        target_row.set_widget_name("photo-target");
        let title = heading("Photo Edit");
        title.add_css_class("photo-target-title");
        target_row.append(&title);
        if let Some(subtitle) = selected.and_then(|_| photo_target_subtitle(&target)) {
            let name = gtk::Label::new(Some(subtitle));
            name.set_xalign(0.);
            name.set_ellipsize(gtk::pango::EllipsizeMode::End);
            name.add_css_class("photo-target-subtitle");
            set_deferred_tooltip(&name, subtitle);
            target_row.append(&name);
        }
        if !editable {
            target_row.append(&body(
                "Choose an unlocked layer that supports photo adjustments.",
            ));
        }
        self.inspector.append(&target_row);
        self.direct_photo(tab_id, selected, ops.as_deref(), editable);
        let stack = gtk::Box::new(gtk::Orientation::Vertical, 4);
        let operations = self.photo_disclosure(PhotoDisclosure::Stack, "Operations…");
        operations.set_widget_name("photo-operations");
        operations.add_css_class("photo-settings");
        operations.set_child(Some(&stack));
        self.inspector.append(&operations);
        if let Some(ops) = ops {
            let list = gtk::ListBox::new();
            list.add_css_class("adjustment-list");
            list.set_selection_mode(gtk::SelectionMode::Single);
            for (at, op) in ops.iter().enumerate() {
                let row = gtk::ListBoxRow::new();
                let contents = gtk::Box::new(gtk::Orientation::Vertical, 0);
                let line = gtk::Box::new(gtk::Orientation::Horizontal, 4);
                line.add_css_class("adjustment-header");
                let name = editor::operation_label(&op.kind);
                let occurrence = ops[..=at]
                    .iter()
                    .filter(|other| other.kind.tag() == op.kind.tag())
                    .count();
                let repeated = ops
                    .iter()
                    .filter(|other| other.kind.tag() == op.kind.tag())
                    .count()
                    > 1;
                let title = if repeated {
                    format!("{name} · {occurrence}")
                } else {
                    name.into()
                };
                let expanded =
                    selected_op == Some(at) && self.collapsed_operation.get() != Some(op.id);
                let enabled = gtk::CheckButton::new();
                enabled.set_widget_name(&format!("adjustment-enabled-{:?}", op.id));
                enabled.set_active(op.enabled);
                enabled.set_sensitive(editable);
                set_deferred_tooltip(&enabled, "Enable / bypass this adjustment");
                enabled.update_property(&[gtk::accessible::Property::Label(&format!(
                    "Enable {title}, position {}, target {target}",
                    at + 1
                ))]);
                line.append(&enabled);
                line.append(&body(&(at + 1).to_string()));
                let disclosure = gtk::Button::new();
                disclosure.set_widget_name(&format!("adjustment-header-{:?}", op.id));
                disclosure.add_css_class("flat");
                disclosure.set_hexpand(true);
                let caption = gtk::Box::new(gtk::Orientation::Horizontal, 4);
                let label = gtk::Label::new(Some(&title));
                label.set_hexpand(true);
                label.set_xalign(0.);
                label.set_ellipsize(gtk::pango::EllipsizeMode::End);
                caption.append(&label);
                caption.append(&gtk::Image::from_icon_name(if expanded {
                    "pan-down-symbolic"
                } else {
                    "pan-end-symbolic"
                }));
                disclosure.set_child(Some(&caption));
                set_deferred_tooltip(
                    &disclosure,
                    &format!("{title} · position {} · target {target}", at + 1),
                );
                disclosure.update_property(&[gtk::accessible::Property::Label(&format!(
                    "{title}, position {}, target {target}",
                    at + 1
                ))]);
                disclosure.update_state(&[gtk::accessible::State::Expanded(Some(expanded))]);
                line.append(&disclosure);
                let menu = gtk::MenuButton::builder()
                    .icon_name("view-more-symbolic")
                    .build();
                set_deferred_tooltip(&menu, &format!("{title} actions"));
                let popover = gtk::Popover::new();
                let choices = gtk::Box::new(gtk::Orientation::Vertical, 4);
                for (action, label) in [
                    ("reset-adjustment", "Reset values"),
                    ("duplicate-adjustment", "Duplicate"),
                    ("adjustment-up", "Move earlier"),
                    ("adjustment-down", "Move later"),
                    ("remove-adjustment", "Remove"),
                ] {
                    let button = gtk::Button::with_label(label);
                    button.add_css_class("flat");
                    let boundary = (action == "adjustment-up" && at == 0)
                        || (action == "adjustment-down" && at + 1 == ops.len());
                    button.set_sensitive(
                        editable
                            && !boundary
                            && (action != "reset-adjustment"
                                || editor::reset_operation(&op.kind).is_some()),
                    );
                    if boundary {
                        set_deferred_tooltip(&button, "Already at this stack boundary");
                    }
                    let weak = Rc::downgrade(self);
                    let layer = selected;
                    let id = op.id;
                    let popup = popover.downgrade();
                    button.connect_clicked(move |_| {
                        if let (Some(ui), Some(layer)) = (weak.upgrade(), layer) {
                            if ui.select_adjustment(tab_id, layer, id, false) {
                                if let Some(popup) = popup.upgrade() {
                                    popup.popdown();
                                }
                                ui.dispatch(action);
                            }
                        }
                    });
                    choices.append(&button);
                }
                popover.set_child(Some(&choices));
                menu.set_popover(Some(&popover));
                line.append(&menu);
                contents.append(&line);
                let summary = editor::parameters(&op.kind)
                    .into_iter()
                    .take(2)
                    .map(|p| {
                        format!(
                            "{} {}",
                            p.label,
                            numeric_readout(p.value, parameter_digits(&p.label))
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(" · ");
                let algorithm = match op.kind {
                    visualysium_core::ops::OperationKind::Unsharp { .. } => "Unsharp mask · ",
                    visualysium_core::ops::OperationKind::BilateralDenoise { .. } => "Bilateral · ",
                    _ => "",
                };
                if !expanded {
                    let summary = body(&format!(
                        "{}{}{}",
                        if op.enabled { "" } else { "Bypassed · " },
                        algorithm,
                        summary
                    ));
                    summary.add_css_class("adjustment-summary");
                    contents.append(&summary);
                }
                if expanded {
                    let parameters = gtk::Box::new(gtk::Orientation::Vertical, 8);
                    parameters.add_css_class("adjustment-parameters");
                    if !op.enabled {
                        parameters.append(&body("Bypassed"));
                    }
                    let params = editor::parameters(&op.kind);
                    if matches!(
                        op.kind,
                        visualysium_core::ops::OperationKind::RgbGain { .. }
                    ) {
                        let linked =
                            gtk::CheckButton::with_label("Link RGB gains · scale all channels");
                        linked.set_active(self.gains_linked.get());
                        parameters.append(&linked);
                        let weak = Rc::downgrade(self);
                        linked.connect_toggled(move |c| {
                            if let Some(ui) = weak.upgrade() {
                                if ui.finish_input() {
                                    ui.gains_linked.set(c.is_active());
                                    ui.rebuild_inspector();
                                }
                            }
                        });
                    }
                    if matches!(op.kind, visualysium_core::ops::OperationKind::Levels { .. }) {
                        let channel =
                            gtk::DropDown::from_strings(&["Master", "Red", "Green", "Blue"]);
                        channel.set_selected(self.levels_channel.get());
                        set_deferred_tooltip(&channel, "Levels channel");
                        parameters.append(&channel);
                        let weak = Rc::downgrade(self);
                        channel.connect_selected_notify(move |d| {
                            if let Some(ui) = weak
                                .upgrade()
                                .filter(|ui| ui.tabs.borrow().active == Some(tab_id))
                            {
                                if ui.finish_input() {
                                    ui.levels_channel.set(d.selected());
                                    ui.rebuild_inspector();
                                }
                            }
                        });
                    }
                    if let visualysium_core::ops::OperationKind::Curves { .. } = &op.kind {
                        parameters.append(&body("Edit this instance in the Curves section."));
                    } else if params.is_empty() {
                        parameters.append(&body("Saved LUT or resampling operation retained. Editing requires the file/preparation connection."));
                    }
                    for (parameter, p) in params.into_iter().enumerate() {
                        if matches!(op.kind, visualysium_core::ops::OperationKind::Levels { .. })
                            && parameter / 5 != self.levels_channel.get() as usize
                        {
                            continue;
                        }
                        let subset = match op.kind {
                            visualysium_core::ops::OperationKind::Exposure { .. } => {
                                Some((-5., 5.))
                            }
                            visualysium_core::ops::OperationKind::Brightness { .. } => {
                                Some((-1., 1.))
                            }
                            visualysium_core::ops::OperationKind::Contrast { .. } => Some((0., 2.)),
                            visualysium_core::ops::OperationKind::Gamma { .. } => Some((0.1, 4.)),
                            visualysium_core::ops::OperationKind::RgbGain { .. } => Some((0., 4.)),
                            _ => None,
                        };
                        if let Some(layer) = selected {
                            self.numeric(
                                &parameters,
                                NumericTarget::Operation {
                                    tab: tab_id,
                                    layer,
                                    at,
                                    id: op.id,
                                    parameter,
                                    linked: self.gains_linked.get(),
                                },
                                p,
                                subset,
                                editable,
                            );
                        }
                    }
                    contents.append(&parameters);
                }
                row.set_child(Some(&contents));
                list.append(&row);
                if selected_op == Some(at) {
                    list.select_row(Some(&row));
                }
                let weak = Rc::downgrade(self);
                let layer = selected;
                let id = op.id;
                disclosure.connect_clicked(move |_| {
                    if let (Some(ui), Some(layer)) = (weak.upgrade(), layer) {
                        ui.select_adjustment(tab_id, layer, id, true);
                    }
                });
                let weak = Rc::downgrade(self);
                enabled.connect_toggled(move |check| {
                    if let (Some(ui), Some(layer)) = (weak.upgrade(), layer) {
                        if ui.tabs.borrow().active != Some(tab_id) {
                            return;
                        }
                        if !ui.finish_input() {
                            return;
                        }
                        let active = check.is_active();
                        ui.edit(
                            move |s| {
                                if s.selected != Some(layer) {
                                    return Err(CoreError::StalePreimage);
                                }
                                let mut operation = s
                                    .operations()
                                    .and_then(|ops| ops.get(at).cloned())
                                    .filter(|op| op.id == id)
                                    .ok_or(CoreError::StalePreimage)?;
                                operation.enabled = active;
                                s.apply(EditCommand::SetOperation {
                                    layer,
                                    at,
                                    operation,
                                })
                            },
                            true,
                        );
                        ui.focus_inspector_control(&format!("adjustment-enabled-{id:?}"));
                    }
                });
            }
            let ids = ops.iter().map(|op| op.id).collect::<Vec<_>>();
            let weak = Rc::downgrade(self);
            list.connect_row_selected(move |_, row| {
                if let (Some(ui), Some(row), Some(layer)) = (weak.upgrade(), row, selected) {
                    if let Some(id) = ids.get(row.index() as usize) {
                        ui.select_adjustment(tab_id, layer, *id, false);
                    }
                }
            });
            let ids = ops.iter().map(|op| op.id).collect::<Vec<_>>();
            let weak = Rc::downgrade(self);
            list.connect_row_activated(move |_, row| {
                if let (Some(ui), Some(layer)) = (weak.upgrade(), selected) {
                    if let Some(id) = ids.get(row.index() as usize) {
                        ui.select_adjustment(tab_id, layer, *id, true);
                    }
                }
            });
            stack.append(&list);
        } else {
            self.inspector.append(&body(
                "Select a raster or adjustment layer. Groups and text remain intact.",
            ));
        }
        // The compatibility tool owns the legacy tree; normal editing exposes History.
        let legacy = self.tool_pages.child_by_name("masks").and_then(|panel| {
            widgets(&panel).into_iter().find_map(|w| {
                (w.widget_name() == "legacy-layers")
                    .then(|| w.downcast::<gtk::Box>().ok())
                    .flatten()
            })
        });
        if let Some(legacy) = legacy.as_ref() {
            self.buttons
                .borrow_mut()
                .retain(|(_, button)| !button.is_ancestor(legacy));
            clear_box(legacy);
        }
        if let Some(legacy) = legacy.filter(|_| self.active_tool.get() == "masks") {
            legacy.append(&heading("Layers"));
            let layers = gtk::ListBox::new();
            layers.set_selection_mode(gtk::SelectionMode::Single);
            layers.add_css_class("layer-list");
            for (id, depth) in editor::tree(&snapshot.state) {
                let Ok(layer) = snapshot.state.layer(id) else {
                    continue;
                };
                let row = gtk::ListBoxRow::new();
                let line = gtk::Box::new(gtk::Orientation::Horizontal, 4);
                line.set_margin_start((depth * 16).min(64) as i32);
                let visible = gtk::CheckButton::new();
                visible.set_active(layer.visible);
                visible.set_sensitive(!editor::effectively_locked(&snapshot.state, id));
                set_deferred_tooltip(&visible, "Layer visibility");
                visible.update_property(&[gtk::accessible::Property::Label(&format!(
                    "Show {}",
                    layer.name
                ))]);
                line.append(&visible);
                let kind = match layer.kind {
                    LayerKind::Raster { .. } => "Raster",
                    LayerKind::Group { .. } => "Group",
                    LayerKind::Adjustment { .. } => "Adjustment",
                    LayerKind::Text { .. } => "Text",
                };
                let label = gtk::Label::new(Some(&layer.name));
                label.set_xalign(0.);
                label.set_hexpand(true);
                label.set_ellipsize(gtk::pango::EllipsizeMode::End);
                set_deferred_tooltip(
                    &label,
                    &format!(
                        "{kind} · {}{}{}",
                        layer.name,
                        if layer.mask.is_some() { " · Mask" } else { "" },
                        if layer.clipped_to.is_some() {
                            " · Clipped"
                        } else {
                            ""
                        }
                    ),
                );
                line.append(&label);
                let type_label = gtk::Label::new(Some(kind));
                type_label.add_css_class("muted");
                type_label.add_css_class("caption");
                line.append(&type_label);
                let lock = gtk::ToggleButton::new();
                lock.set_icon_name(if layer.locked {
                    "changes-prevent-symbolic"
                } else {
                    "changes-allow-symbolic"
                });
                lock.set_active(layer.locked);
                lock.add_css_class("flat");
                let ancestor_locked = editor::position(&snapshot.state, id)
                    .and_then(|(parent, _)| parent)
                    .is_some_and(|p| editor::effectively_locked(&snapshot.state, p));
                lock.set_sensitive(!ancestor_locked);
                set_deferred_tooltip(
                    &lock,
                    if ancestor_locked {
                        "An ancestor is locked"
                    } else {
                        "Lock / unlock this layer explicitly"
                    },
                );
                line.append(&lock);
                row.set_child(Some(&line));
                layers.append(&row);
                if selected == Some(id) {
                    layers.select_row(Some(&row));
                }
                let weak = Rc::downgrade(self);
                visible.connect_toggled(move |c| {
                    if let Some(ui) = weak.upgrade() {
                        if ui.tabs.borrow().active == Some(tab_id) {
                            let active = c.is_active();
                            ui.edit(
                                move |s| {
                                    s.apply(EditCommand::SetLayer {
                                        layer: id,
                                        patch: LayerPatch {
                                            visible: Some(active),
                                            ..Default::default()
                                        },
                                    })
                                },
                                true,
                            );
                        }
                    }
                });
                let weak = Rc::downgrade(self);
                lock.connect_toggled(move |c| {
                    if let Some(ui) = weak.upgrade() {
                        if ui.tabs.borrow().active == Some(tab_id) {
                            let active = c.is_active();
                            ui.edit(
                                move |s| {
                                    s.apply(EditCommand::SetLayer {
                                        layer: id,
                                        patch: LayerPatch {
                                            locked: Some(active),
                                            ..Default::default()
                                        },
                                    })
                                },
                                true,
                            );
                        }
                    }
                });
            }
            let ids = editor::tree(&snapshot.state)
                .into_iter()
                .map(|(id, _)| id)
                .collect::<Vec<_>>();
            let weak = Rc::downgrade(self);
            layers.connect_row_selected(move |_, row| {
                if let (Some(ui), Some(row)) = (weak.upgrade(), row) {
                    if ui.tabs.borrow().active != Some(tab_id) {
                        return;
                    }
                    if !ui.finish_input() {
                        return;
                    }
                    ui.select_layer(tab_id, ids.get(row.index() as usize).copied());
                }
            });
            legacy.append(&layers);
            if let Some(layer) = selected.and_then(|id| snapshot.state.layer(id).ok()) {
                let opacity = self.photo_disclosure(
                    PhotoDisclosure::Opacity,
                    &format!(
                        "Layer opacity · {}%",
                        numeric_readout(f64::from(layer.opacity) * 100., 1)
                    ),
                );
                let opacity_controls = gtk::Box::new(gtk::Orientation::Vertical, 8);
                self.numeric(
                    &opacity_controls,
                    NumericTarget::Opacity {
                        tab: tab_id,
                        layer: layer.id,
                    },
                    editor::Parameter {
                        label: "Opacity (%)".into(),
                        value: f64::from(layer.opacity) * 100.,
                        low: 0.,
                        high: 100.,
                        step: 0.1,
                    },
                    Some((0., 100.)),
                    editable,
                );
                opacity.set_child(Some(&opacity_controls));
                self.inspector.append(&opacity);
                let names = editor::BLENDS
                    .iter()
                    .map(|(_, label)| *label)
                    .collect::<Vec<_>>();
                let blend = gtk::DropDown::from_strings(&names);
                blend.set_selected(
                    editor::BLENDS
                        .iter()
                        .position(|(mode, _)| *mode == layer.blend)
                        .unwrap_or(0) as u32,
                );
                let adjustment_layer = matches!(layer.kind, LayerKind::Adjustment { .. });
                blend.set_sensitive(editable && !adjustment_layer);
                set_deferred_tooltip(
                    &blend,
                    if adjustment_layer {
                        "Adjustment layers require Normal blend. All 16 modes are available for raster, group and text layers."
                    } else {
                        "Layer blend mode · all 16 Core modes"
                    },
                );
                let id = layer.id;
                let weak = Rc::downgrade(self);
                blend.connect_selected_notify(move |dropdown| {
                    if let Some(ui) = weak.upgrade() {
                        if ui.tabs.borrow().active == Some(tab_id) {
                            if let Some((mode, _)) =
                                editor::BLENDS.get(dropdown.selected() as usize)
                            {
                                let mode = *mode;
                                ui.edit(
                                    move |s| {
                                        s.apply(EditCommand::SetLayer {
                                            layer: id,
                                            patch: LayerPatch {
                                                blend: Some(mode),
                                                ..Default::default()
                                            },
                                        })
                                    },
                                    false,
                                );
                            }
                        }
                    }
                });
                legacy.append(&blend);
            }
            self.layer_surfaces(&legacy, &snapshot.state, selected, editable);
            let layer_actions = gtk::Box::new(gtk::Orientation::Horizontal, 4);
            for (id, icon) in [
                ("rename", "document-edit-symbolic"),
                ("duplicate", "edit-copy-symbolic"),
                ("delete-layer", "edit-delete-symbolic"),
                ("layer-up", "go-up-symbolic"),
                ("layer-down", "go-down-symbolic"),
            ] {
                layer_actions.append(&self.button(id, Some(icon)));
            }
            legacy.append(&layer_actions);
        }
        let details = self.photo_disclosure(PhotoDisclosure::Source, "Source and import details");
        if !warnings.is_empty() {
            details.set_label(Some(&format!(
                "Source and import details · {} warning(s)",
                warnings.len()
            )));
        }
        let detail = gtk::Box::new(gtk::Orientation::Vertical, 6);
        for w in warnings {
            detail.append(&body(&format!("Warning · {w}")));
        }
        let technical =
            self.photo_disclosure(PhotoDisclosure::Technical, "Technical import details");
        technical.set_child(Some(&body(&provenance)));
        detail.append(&technical);
        details.set_child(Some(&detail));
        self.inspector.append(&details);
        fit_inspector_controls(self.inspector.upcast_ref());
        fit_inspector_controls(self.layers.upcast_ref());
        self.update_actions();
        if let Some(name) = focus_name {
            self.focus_inspector_control(&name);
        }
    }
    fn select_adjustment(
        self: &Rc<Self>,
        tab: TabId,
        layer: LayerId,
        id: OperationId,
        toggle: bool,
    ) -> bool {
        if self.tabs.borrow().active != Some(tab) {
            return false;
        }
        if !self.finish_input() {
            return false;
        }
        let selected = {
            let mut tabs = self.tabs.borrow_mut();
            let Some(session) = tabs.active_mut().and_then(|t| t.session.as_mut()) else {
                return false;
            };
            if session.selected != Some(layer) {
                return false;
            }
            let Some(at) = session
                .operations()
                .and_then(|ops| ops.iter().position(|op| op.id == id))
            else {
                return false;
            };
            let selected = session.operation == Some(at);
            session.operation = Some(at);
            (
                selected,
                session
                    .curve_operation(at, id)
                    .is_some_and(|op| matches!(op.kind, OperationKind::Curves { .. })),
            )
        };
        let (selected, curves) = selected;
        if curves {
            self.photo_instances
                .borrow_mut()
                .insert((tab, layer, 11), id);
            self.set_photo_curves_open(true);
        };
        self.collapsed_operation.set(
            if toggle && selected && self.collapsed_operation.get() != Some(id) {
                Some(id)
            } else {
                None
            },
        );
        self.refresh(true);
        self.focus_inspector_control(&format!("adjustment-header-{id:?}"));
        true
    }
    pub(super) fn focus_inspector_control(&self, name: &str) {
        let mut pending = vec![self.inspector.clone().upcast::<gtk::Widget>()];
        while let Some(widget) = pending.pop() {
            if widget.widget_name() == name {
                widget.grab_focus();
                return;
            }
            let mut child = widget.last_child();
            while let Some(current) = child {
                child = current.prev_sibling();
                pending.push(current);
            }
        }
    }
    pub(super) fn reveal_curve_canvas(self: &Rc<Self>) {
        self.focus_inspector_control("curve-canvas");
        let weak = Rc::downgrade(self);
        self.inspector.add_tick_callback(move |_, _| {
            if let Some(ui) = weak.upgrade().filter(|ui| ui.photo_curves_open()) {
                if ui.photo_scroll_restore.get() != super::photo::PhotoScrollRestore::Idle {
                    return glib::ControlFlow::Continue;
                }
                if let Some(plot) = widgets(ui.inspector.upcast_ref())
                    .into_iter()
                    .find(|widget| widget.widget_name() == "curve-canvas")
                {
                    if let Some(bounds) = plot.compute_bounds(&ui.inspector) {
                        let scroll = ui.inspector_scroll.vadjustment();
                        scroll.clamp_page(
                            f64::from(bounds.y()),
                            f64::from(bounds.y() + bounds.height()),
                        );
                    }
                    plot.grab_focus();
                }
            }
            glib::ControlFlow::Break
        });
    }

    pub(super) fn curve_instrument(
        self: &Rc<Self>,
        host: &gtk::Box,
        tab: TabId,
        layer: LayerId,
        instance: Option<OperationId>,
        editable: bool,
    ) {
        let current_operation = move |ui: &Workspace| {
            let tabs = ui.tabs.borrow();
            let session = tabs
                .active()
                .filter(|active| active.id == tab)?
                .session
                .as_ref()?;
            if session.selected != Some(layer) {
                return None;
            }
            session.photo_operation(11, instance).ok().map(|(_, op)| op)
        };
        let Some(operation) = current_operation(self) else {
            return;
        };
        let OperationKind::Curves { scopes } = &operation.kind else {
            return;
        };
        let scope = self.curve_scope.get() as usize;
        let channel = self.curve_channel.get() as usize;
        let channels = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        channels.set_homogeneous(true);
        channels.add_css_class("linked");
        channels.set_widget_name("curve-channel");
        let mut first: Option<gtk::ToggleButton> = None;
        for (index, (label, accessible)) in [
            ("RGB", "RGB master · Luminance"),
            ("R", "Red"),
            ("G", "Green"),
            ("B", "Blue"),
        ]
        .into_iter()
        .enumerate()
        {
            let button = gtk::ToggleButton::with_label(label);
            button.set_widget_name(&format!("curve-channel-{index}"));
            button.set_group(first.as_ref());
            first.get_or_insert_with(|| button.clone());
            button.set_active(index == channel);
            button.update_property(&[gtk::accessible::Property::Label(accessible)]);
            let weak = Rc::downgrade(self);
            button.connect_toggled(move |button| {
                if let Some(ui) = weak.upgrade().filter(|_| button.is_active()) {
                    ui.curve_channel.set(index as u32);
                    ui.rebuild_inspector();
                }
            });
            let keys = gtk::EventControllerKey::new();
            let weak = Rc::downgrade(self);
            keys.connect_key_pressed(move |_, key, _, _| {
                if let Some(ui) = weak.upgrade() {
                    let next = match key {
                        gdk::Key::Left => (index + 3) % 4,
                        gdk::Key::Right => (index + 1) % 4,
                        _ => return glib::Propagation::Proceed,
                    };
                    ui.curve_channel.set(next as u32);
                    ui.rebuild_inspector();
                    ui.focus_inspector_control(&format!("curve-channel-{next}"));
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            });
            button.add_controller(keys);
            channels.append(&button);
        }
        host.append(&channels);
        let scope_select = gtk::DropDown::from_strings(&["Global", "Shadow", "Highlight"]);
        scope_select.set_widget_name("curve-scope");
        scope_select.set_selected(scope as u32);
        scope_select.update_property(&[gtk::accessible::Property::Label("Curve scope")]);
        let selectors = gtk::FlowBox::builder()
            .min_children_per_line(1)
            .max_children_per_line(2)
            .selection_mode(gtk::SelectionMode::None)
            .column_spacing(6)
            .row_spacing(6)
            .build();
        selectors.insert(&scope_select, -1);
        host.append(&selectors);
        let weak = Rc::downgrade(self);
        scope_select.connect_selected_notify(move |dropdown| {
            if let Some(ui) = weak.upgrade() {
                ui.curve_scope.set(dropdown.selected());
                ui.rebuild_inspector();
            }
        });
        let plot = gtk::DrawingArea::new();
        plot.set_widget_name("curve-canvas");

        plot.set_content_height(180);
        plot.connect_resize(|plot, width, _| {
            let height = (width * 3 / 4).clamp(180, 210);
            if plot.content_height() != height {
                let plot = plot.downgrade();
                glib::idle_add_local_once(move || {
                    if let Some(plot) = plot.upgrade().filter(|plot| plot.width() == width) {
                        if plot.content_height() != height {
                            plot.set_content_height(height);
                        }
                    }
                });
            }
        });
        plot.set_hexpand(true);
        plot.set_focusable(true);
        plot.update_property(&[gtk::accessible::Property::Label("Tone curve plot")]);
        let extended = gtk::CheckButton::with_label("±4 Y");
        extended.set_widget_name("curve-extended");
        extended.set_active(self.curve_extended.get());
        set_deferred_tooltip(&extended, "Extended Y · −4 to 4");
        selectors.insert(&extended, -1);
        let selected_point = self.curve_selected_point.clone();
        let curve = &scopes[scope][channel];
        selected_point.set(selected_point.get().min(curve.nodes.len() - 1));
        let selected = selected_point.clone();
        let weak = Rc::downgrade(self);
        let current_curve = move |ui: &Workspace| {
            let OperationKind::Curves { scopes } = current_operation(ui)?.kind else {
                return None;
            };
            Some(scopes[scope][channel].clone())
        };
        let initial_curve = curve.clone();
        let draft_curve: Rc<RefCell<Option<(Curve, usize, usize)>>> = Rc::new(RefCell::new(None));
        let draw_draft = draft_curve.clone();
        plot.set_draw_func(move |area, cr, w, h| {
            let Some(ui) = weak.upgrade() else { return };
            let (candidate, chosen_idx, is_pending) =
                if let Some((draft, idx, _)) = draw_draft.borrow().as_ref() {
                    (draft.clone(), *idx, true)
                } else {
                    let mut c = current_curve(&ui).unwrap_or_else(|| initial_curve.clone());
                    ui.apply_pending_curve(tab, layer, instance, scope, channel, &mut c);
                    let idx = selected.get().min(c.nodes.len().saturating_sub(1));
                    let pending = ui.pending_numeric.get().is_some_and(|pending| {
                        matches!(pending.target, NumericTarget::CurvePoint { .. })
                    });
                    (c, idx, pending)
                };
            let curve = &candidate;
            let extended = ui.curve_extended.get();
            let plot = CurvePlot::new(w, h, extended);
            let (w, h) = (plot.width, plot.height);
            #[allow(deprecated)]
            let color = |role| {
                let context = area.style_context();
                let rgba = context
                    .lookup_color(role)
                    .unwrap_or_else(|| context.color());
                cr.set_source_rgba(
                    rgba.red().into(),
                    rgba.green().into(),
                    rgba.blue().into(),
                    rgba.alpha().into(),
                );
            };
            color("v_line");
            cr.set_line_width(1.);
            for i in 0..=4 {
                let f = f64::from(i) / 4.;
                let x = (24. + w * f).floor() + 0.5;
                let y = (8. + h * f).floor() + 0.5;
                cr.move_to(x, 8.);
                cr.line_to(x, 8. + h);
                cr.move_to(24., y);
                cr.line_to(24. + w, y);
            }
            let _ = cr.stroke();

            color("v_quiet");
            cr.set_dash(&[3., 3.], 0.);
            let [x0, y0] = plot.position([0., 0.]);
            let [x1, y1] = plot.position([1., 1.]);
            cr.move_to(x0, y0);
            cr.line_to(x1, y1);
            let _ = cr.stroke();
            cr.set_dash(&[], 0.);

            color("v_rule");
            cr.set_line_width(2.);
            for i in 0..128 {
                let x = i as f32 / 127.;
                let [px, py] = plot.position([x, visualysium_core::ops::sample_curve(curve, x)]);
                if i == 0 {
                    cr.move_to(px, py);
                } else {
                    cr.line_to(px, py);
                }
            }
            let _ = cr.stroke();

            for (i, node) in curve.nodes.iter().enumerate() {
                let [x, y] = plot.position(*node);
                let chosen = i == chosen_idx;
                color(if chosen { "v_rule" } else { "v_stage_ink" });
                cr.arc(
                    x,
                    y,
                    if chosen { 6. } else { 4. },
                    0.,
                    std::f64::consts::TAU,
                );
                let _ = cr.fill_preserve();
                color("v_stage");
                cr.set_line_width(2.);
                let _ = cr.stroke();
                if chosen {
                    color("v_stage_ink");
                    cr.set_line_width(1.);
                    cr.arc(x, y, 6.5, 0., std::f64::consts::TAU);
                    let _ = cr.stroke();
                }
                if chosen && is_pending {
                    color("v_stage_ink");
                    cr.set_line_width(1.);
                    cr.set_dash(&[2., 2.], 0.);
                    cr.arc(x, y, 8., 0., std::f64::consts::TAU);
                    let _ = cr.stroke();
                    cr.set_dash(&[], 0.);
                }
            }
            color("v_stage_ink");
            cr.move_to(0., 12.);
            let _ = cr.show_text(if extended { "4" } else { "1" });
            cr.move_to(0., 8. + h);
            let _ = cr.show_text(if extended { "−4" } else { "0" });
            cr.move_to(24., h + 23.);
            let _ = cr.show_text("0     Input → 1");
        });
        let plot_weak = plot.downgrade();
        let weak = Rc::downgrade(self);
        extended.connect_toggled(move |toggle| {
            if let (Some(ui), Some(plot)) = (weak.upgrade(), plot_weak.upgrade()) {
                ui.curve_extended.set(toggle.is_active());
                plot.queue_draw();
            }
        });
        plot.set_hexpand(true);
        let graph = adw::Clamp::builder()
            .maximum_size(280)
            .tightening_threshold(280)
            .child(&plot)
            .build();
        let weak_unmap = Rc::downgrade(self);
        let unmap_draft = draft_curve.clone();
        plot.connect_unmap(move |_| {
            unmap_draft.borrow_mut().take();
            if let Some(ui) = weak_unmap.upgrade() {
                if ui.pending_numeric.get().is_some_and(|pending| {
                    matches!(pending.target, NumericTarget::CurvePoint { .. })
                }) {
                    ui.cancel_pending_numeric();
                }
            }
        });
        host.append(&graph);
        let summary = body(&curve_point_summary(
            selected_point.get(),
            curve.nodes.len(),
            curve.nodes[selected_point.get()],
        ));
        summary.set_widget_name("curve-selection-summary");
        host.append(&summary);
        plot.update_property(&[gtk::accessible::Property::Description(&summary.text())]);
        set_deferred_tooltip(&plot,
            "Click and drag anywhere to add or move a point. Right-click, double-click or press Delete to remove an interior point.",
        );
        let reset_btn = gtk::Button::with_label("Reset curve");
        reset_btn.set_widget_name("curve-reset");
        reset_btn.set_sensitive(editable && curve.nodes != Curve::default().nodes);
        let points = self.photo_disclosure(PhotoDisclosure::CurvePoints, "Points");
        points.set_widget_name("curve-points");
        let numbers = gtk::Box::new(gtk::Orientation::Vertical, 6);
        points.set_child(Some(&numbers));

        type CurveNodeEditor = Rc<dyn Fn(CurveNodeEdit, bool)>;
        let edit_nodes_slot: Rc<RefCell<Option<CurveNodeEditor>>> = Rc::new(RefCell::new(None));
        let refresh_points = {
            let numbers_weak = numbers.downgrade();
            let summary_weak = summary.downgrade();
            let plot_weak = plot.downgrade();
            let reset_weak = reset_btn.downgrade();
            let edit_slot = edit_nodes_slot.clone();
            Rc::new(move |ui: &Rc<Workspace>| {
                let Some(curve) = current_curve(ui) else {
                    return;
                };
                let sel = ui
                    .curve_selected_point
                    .get()
                    .min(curve.nodes.len().saturating_sub(1));
                ui.curve_selected_point.set(sel);
                let text = curve_point_summary(sel, curve.nodes.len(), curve.nodes[sel]);
                if let Some(label) = summary_weak.upgrade() {
                    label.set_text(&text);
                }
                if let Some(plot) = plot_weak.upgrade() {
                    plot.update_property(&[gtk::accessible::Property::Description(&text)]);
                    plot.queue_draw();
                }
                if let Some(btn) = reset_weak.upgrade() {
                    btn.set_sensitive(editable && curve.nodes != Curve::default().nodes);
                }
                ui.sync_curve_resets(tab, layer, instance, scope, channel);
                let Some(numbers) = numbers_weak.upgrade() else {
                    return;
                };
                let previous = ui.rebuilding_inspector.replace(true);
                clear_box(&numbers);
                for (point, node) in curve.nodes.iter().enumerate() {
                    let row_summary = body(&curve_point_summary(point, curve.nodes.len(), *node));
                    row_summary.set_widget_name(&format!("curve-point-summary-{point}"));
                    numbers.append(&row_summary);
                    for (coordinate, value) in node.iter().enumerate() {
                        ui.numeric(
                            &numbers,
                            NumericTarget::CurvePoint {
                                tab,
                                layer,
                                instance,
                                scope,
                                channel,
                                point,
                                coordinate,
                            },
                            editor::Parameter {
                                label: if coordinate == 0 { "Input" } else { "Output" }.into(),
                                value: f64::from(*value),
                                low: if coordinate == 0 { 0. } else { -4. },
                                high: if coordinate == 0 { 1. } else { 4. },
                                step: 0.01,
                            },
                            None,
                            editable
                                && (coordinate == 1
                                    || (point > 0 && point + 1 < curve.nodes.len())),
                        );
                    }
                }
                let remove_labels: Vec<String> = (1..curve.nodes.len() - 1)
                    .map(|p| format!("Point {}", p + 1))
                    .collect();
                let remove = gtk::DropDown::from_strings(
                    &remove_labels.iter().map(String::as_str).collect::<Vec<_>>(),
                );
                set_deferred_tooltip(
                    &remove,
                    "Interior point to remove; endpoint inputs remain fixed",
                );
                numbers.append(&remove);
                let interval_labels: Vec<String> = (0..curve.nodes.len() - 1)
                    .map(|i| format!("Interval {} → {}", i + 1, i + 2))
                    .collect();
                let interval = gtk::DropDown::from_strings(
                    &interval_labels
                        .iter()
                        .map(String::as_str)
                        .collect::<Vec<_>>(),
                );
                set_deferred_tooltip(&interval,
                    "Add Point inserts at the midpoint of this interval; output uses the numeric value below.",
                );
                numbers.append(&interval);
                let output = stepper::CenteredStepper::with_range(-4., 4., 0.01);
                output.set_digits(2);
                let note = configure_spin_input(&output, "New curve point output", -4., 4.);
                let weak_ui = Rc::downgrade(ui);
                connect_local_spin_text(
                    &output,
                    move |spin| {
                        weak_ui
                            .upgrade()
                            .is_some_and(|ui| ui.accepts_numeric_input(spin))
                    },
                    |_, _| {},
                );
                output.set_value(0.5);
                output.set_deferred_tooltip(
                    "New point output · no interpolation is performed by the UI",
                );
                output.set_accessible_label("New curve point output");
                numbers.append(output.root());
                numbers.append(&note);
                for label in ["Add Point", "Remove Point"] {
                    let button = gtk::Button::with_label(label);
                    button.set_sensitive(
                        editable
                            && (label != "Add Point" || curve.nodes.len() < 64)
                            && (label != "Remove Point" || curve.nodes.len() > 2),
                    );
                    if label == "Add Point" {
                        let nodes = curve.nodes.clone();
                        let button_weak = button.downgrade();
                        let update = move |interval: &gtk::DropDown| {
                            if let Some(button) = button_weak.upgrade() {
                                let pair = nodes
                                    .get(interval.selected() as usize..)
                                    .and_then(|nodes| nodes.get(..2));
                                let gap = pair.is_some_and(|pair| {
                                    clamp_curve_x(
                                        (pair[0][0] + pair[1][0]) / 2.,
                                        pair[0][0],
                                        pair[1][0],
                                    )
                                    .is_some()
                                });
                                button.set_sensitive(editable && nodes.len() < 64 && gap);
                                set_tooltip_if_changed(
                                    &button,
                                    Some(match (nodes.len() < 64, gap) {
                                        (false, _) => {
                                            "64 point limit. Remove a point to add another."
                                        }
                                        (_, false) => "Choose a wider interval to insert a point.",
                                        _ => "Insert at the selected interval midpoint.",
                                    }),
                                );
                            }
                        };
                        update(&interval);
                        interval.connect_selected_notify(update);
                    }
                    numbers.append(&button);
                    let remove = remove.clone();
                    let interval = interval.clone();
                    let output = output.clone();
                    let edit_slot = edit_slot.clone();
                    let weak_ui = Rc::downgrade(ui);
                    button.connect_clicked(move |_| {
                        let action = match label {
                            "Remove Point" => CurveNodeEdit::Remove(remove.selected() as usize + 1),
                            _ => {
                                let Some(curve) =
                                    weak_ui.upgrade().and_then(|ui| current_curve(&ui))
                                else {
                                    return;
                                };
                                let i = interval.selected() as usize;
                                let Some(pair) = curve.nodes.get(i..i + 2) else {
                                    return;
                                };
                                output.update();
                                if output.has_css_class("error") {
                                    return;
                                }
                                let (previous, next) = (pair[0][0], pair[1][0]);
                                let Some(x) = clamp_curve_x((previous + next) / 2., previous, next)
                                else {
                                    return;
                                };
                                CurveNodeEdit::Insert([x, output.value() as f32])
                            }
                        };
                        if let Some(edit_nodes) = edit_slot.borrow().as_ref() {
                            edit_nodes(action, false);
                        }
                    });
                }
                ui.rebuilding_inspector.set(previous);
            })
        };

        let weak = Rc::downgrade(self);
        let refresh_after_edit = refresh_points.clone();
        let plot_weak_edit = plot.downgrade();
        let edit_nodes: Rc<dyn Fn(CurveNodeEdit, bool)> = Rc::new(move |action, focus_plot| {
            let Some(ui) = weak.upgrade() else { return };
            if !editable || ui.redo_prompt.get() {
                return;
            }
            let candidate = {
                let tabs = ui.tabs.borrow();
                let Some(session) = tabs
                    .active()
                    .filter(|active| active.id == tab)
                    .and_then(|active| active.session.as_ref())
                    .filter(|s| s.selected == Some(layer) && s.editable_target())
                else {
                    return;
                };
                let Ok((_, mut op)) = session.photo_operation(11, instance) else {
                    return;
                };
                let OperationKind::Curves { scopes } = &mut op.kind else {
                    return;
                };
                action
                    .apply(&mut scopes[scope][channel])
                    .map(|selected| (op.kind, selected, session.document.revision()))
            };
            let Some((kind, selected, revision)) = candidate else {
                return;
            };
            let weak = Rc::downgrade(&ui);
            let refresh_after = refresh_after_edit.clone();
            let plot_weak = plot_weak_edit.clone();
            let in_sync = Rc::new(Cell::new(true));
            let in_sync_closure = in_sync.clone();
            let applied = Rc::new(Cell::new(false));
            let applied_closure = applied.clone();
            let finish_ui = move |ui: &Rc<Workspace>| {
                ui.curve_selected_point.set(selected);
                refresh_after(ui);
                if focus_plot {
                    if let Some(plot) = plot_weak.upgrade() {
                        plot.grab_focus();
                    }
                }
            };
            let finish_deferred = finish_ui.clone();
            ui.edit(
                move |s| {
                    if s.selected != Some(layer)
                        || !s.editable_target()
                        || s.document.revision() != revision
                    {
                        return Err(CoreError::StalePreimage);
                    }
                    s.preview_photo(11, instance, kind)?;
                    s.commit()?;
                    applied_closure.set(true);
                    if !in_sync_closure.get() {
                        let weak = weak.clone();
                        let finish = finish_deferred.clone();
                        glib::idle_add_local_once(move || {
                            if let Some(ui) = weak.upgrade() {
                                finish(&ui);
                            }
                        });
                    }
                    Ok(())
                },
                false,
            );
            in_sync.set(false);
            if applied.get() {
                finish_ui(&ui);
            }
        });
        edit_nodes_slot.replace(Some(edit_nodes.clone()));

        let moved = Rc::new(Cell::new(false));
        for button in [1, 3] {
            let click = gtk::GestureClick::new();
            click.set_button(button);
            let moved_on_press = moved.clone();
            click.connect_pressed(move |_, _, _, _| moved_on_press.set(false));
            let weak = Rc::downgrade(self);
            let plot_weak = plot.downgrade();
            let moved = moved.clone();
            let edit_nodes = edit_nodes.clone();
            click.connect_released(move |_, count, x, y| {
                let (Some(ui), Some(plot)) = (weak.upgrade(), plot_weak.upgrade()) else {
                    return;
                };
                if !editable || (button == 1 && moved.get()) {
                    return;
                }
                let Some(curve) = current_curve(&ui) else {
                    return;
                };
                let bounds = CurvePlot::new(plot.width(), plot.height(), ui.curve_extended.get());
                if let Some(point) = bounds.hit(&curve.nodes, x, y) {
                    if button == 3 || count == 2 {
                        if point > 0 && point + 1 < curve.nodes.len() {
                            edit_nodes(CurveNodeEdit::Remove(point), true);
                        }
                    } else {
                        ui.curve_selected_point.set(point);
                        plot.grab_focus();
                        ui.sync_curve_numeric(NumericTarget::CurvePoint {
                            tab,
                            layer,
                            instance,
                            scope,
                            channel,
                            point,
                            coordinate: 1,
                        });
                    }
                } else if button == 1
                    && count == 1
                    && (24.0..=24. + bounds.width).contains(&x)
                    && (8.0..=8. + bounds.height).contains(&y)
                    && curve.nodes.len() < 64
                {
                    edit_nodes(CurveNodeEdit::Insert(bounds.value(x, y)), true);
                }
            });
            plot.add_controller(click);
        }
        type CurveDragState = (usize, f64, f64, usize, bool);
        let dragging_point: Rc<Cell<Option<CurveDragState>>> = Rc::new(Cell::new(None));
        let drag = gtk::GestureDrag::new();
        let selected = selected_point.clone();
        let dragging = dragging_point.clone();
        let weak = Rc::downgrade(self);
        let plot_weak = plot.downgrade();
        let summary_weak_begin = summary.downgrade();
        let draft_begin = draft_curve.clone();
        let moved_begin = moved.clone();
        drag.connect_drag_begin(move |gesture, x, y| {
            let (Some(ui), Some(plot)) = (weak.upgrade(), plot_weak.upgrade()) else {
                return;
            };
            if !editable || ui.redo_prompt.get() {
                gesture.set_state(gtk::EventSequenceState::Denied);
                return;
            }
            let bounds = CurvePlot::new(plot.width(), plot.height(), ui.curve_extended.get());
            let Some(curve) = current_curve(&ui) else {
                gesture.set_state(gtk::EventSequenceState::Denied);
                return;
            };
            if let Some(point) = bounds.hit(&curve.nodes, x, y) {
                let previous = selected.replace(point);
                dragging.set(Some((point, x, y, previous, false)));
                plot.grab_focus();
                plot.queue_draw();
            } else if (24.0..=24. + bounds.width).contains(&x)
                && (8.0..=8. + bounds.height).contains(&y)
                && curve.nodes.len() < 64
            {
                let mut preview = curve;
                if let Some(point) = CurveNodeEdit::Insert(bounds.value(x, y)).apply(&mut preview) {
                    let previous = selected.replace(point);
                    let text =
                        curve_point_summary(point, preview.nodes.len(), preview.nodes[point]);
                    if let Some(label) = summary_weak_begin.upgrade() {
                        label.set_text(&text);
                    }
                    plot.update_property(&[gtk::accessible::Property::Description(&text)]);
                    draft_begin.replace(Some((preview, point, previous)));
                    dragging.set(Some((point, x, y, previous, true)));
                    moved_begin.set(true);
                    gesture.set_state(gtk::EventSequenceState::Claimed);
                    plot.grab_focus();
                    plot.queue_draw();
                } else {
                    gesture.set_state(gtk::EventSequenceState::Denied);
                }
            } else {
                gesture.set_state(gtk::EventSequenceState::Denied);
            }
        });
        let weak = Rc::downgrade(self);
        let plot_weak = plot.downgrade();
        let dragging = dragging_point.clone();
        let draft_update = draft_curve.clone();
        let summary_weak_update = summary.downgrade();
        let moved_update = moved.clone();
        drag.connect_drag_update(move |gesture, dx, dy| {
            let (Some(ui), Some(plot), Some((point, sx, sy, _, is_new))) =
                (weak.upgrade(), plot_weak.upgrade(), dragging.get())
            else {
                return;
            };
            if dx == 0. && dy == 0. {
                return;
            }
            if !moved_update.replace(true) {
                gesture.set_state(gtk::EventSequenceState::Claimed);
            }
            let bounds = CurvePlot::new(plot.width(), plot.height(), ui.curve_extended.get());
            let [x, y] = bounds.value(sx + dx, sy + dy);
            if is_new {
                let live_curve = if let Some((preview, idx, _)) = draft_update.borrow_mut().as_mut()
                {
                    let p = *idx;
                    if p > 0 && p + 1 < preview.nodes.len() {
                        let clamped_x =
                            clamp_curve_x(x, preview.nodes[p - 1][0], preview.nodes[p + 1][0])
                                .unwrap_or(preview.nodes[p][0]);
                        preview.nodes[p] = [clamped_x, y];
                        let text = curve_point_summary(p, preview.nodes.len(), preview.nodes[p]);
                        if let Some(label) = summary_weak_update.upgrade() {
                            label.set_text(&text);
                        }
                        plot.update_property(&[gtk::accessible::Property::Description(&text)]);
                        Some(preview.clone())
                    } else {
                        None
                    }
                } else {
                    None
                };
                if let Some(preview_curve) = live_curve {
                    if ui.worker.borrow().is_hardware_gpu_active() {
                        let previewed = {
                            let mut tabs = ui.tabs.borrow_mut();
                            tabs.active_mut()
                                .filter(|active| active.id == tab)
                                .and_then(|active| active.session.as_mut())
                                .filter(|s| {
                                    s.selected == Some(layer)
                                        && s.editable_target()
                                        && allows_live_preview(s)
                                })
                                .is_some_and(|s| {
                                    if let Ok((_, mut op)) = s.photo_operation(11, instance) {
                                        if let OperationKind::Curves { scopes } = &mut op.kind {
                                            scopes[scope][channel] = preview_curve;
                                            return s.preview_photo(11, instance, op.kind).is_ok();
                                        }
                                    }
                                    false
                                })
                        };
                        if previewed {
                            ui.schedule_live_preview_render();
                        }
                    }
                }
                plot.queue_draw();
                return;
            }
            let Some(curve) = current_curve(&ui) else {
                return;
            };
            let nodes = &curve.nodes;
            let point_x = (point > 0 && point + 1 < nodes.len())
                .then(|| clamp_curve_x(x, nodes[point - 1][0], nodes[point + 1][0]))
                .flatten()
                .filter(|&x| x != nodes[point][0]);
            let output = NumericTarget::CurvePoint {
                tab,
                layer,
                instance,
                scope,
                channel,
                point,
                coordinate: 1,
            };
            ui.stage_numeric(output, f64::from(y), point_x, true);
            plot.queue_draw();
        });
        let weak = Rc::downgrade(self);
        let dragging = dragging_point.clone();
        let draft_end = draft_curve.clone();
        let edit_nodes_end = edit_nodes.clone();
        drag.connect_drag_end(move |_, _, _| {
            let Some((point, _, _, _, is_new)) = dragging.take() else {
                return;
            };
            if is_new {
                if let Some(ui) = weak.upgrade() {
                    ui.cancel_live_preview_draft(tab, false);
                }
                if let Some((final_curve, idx, _)) = draft_end.borrow_mut().take() {
                    if let Some(&node) = final_curve.nodes.get(idx) {
                        edit_nodes_end(CurveNodeEdit::Insert(node), true);
                    }
                }
                return;
            }
            if let Some(ui) = weak.upgrade() {
                ui.numeric_finish(
                    NumericTarget::CurvePoint {
                        tab,
                        layer,
                        instance,
                        scope,
                        channel,
                        point,
                        coordinate: 1,
                    },
                    true,
                );
            }
        });
        let weak = Rc::downgrade(self);
        let dragging = dragging_point.clone();
        let selection = selected_point.clone();
        let draft_cancel = draft_curve.clone();
        let plot_weak_cancel = plot.downgrade();
        drag.connect_cancel(move |_, _| {
            let Some((point, _, _, previous, is_new)) = dragging.take() else {
                return;
            };
            if is_new {
                draft_cancel.borrow_mut().take();
                selection.set(previous);
                if let Some(ui) = weak.upgrade() {
                    ui.cancel_live_preview_draft(tab, true);
                    ui.sync_curve_numeric(NumericTarget::CurvePoint {
                        tab,
                        layer,
                        instance,
                        scope,
                        channel,
                        point: previous,
                        coordinate: 1,
                    });
                }
                if let Some(plot) = plot_weak_cancel.upgrade() {
                    plot.queue_draw();
                }
                return;
            }
            if let Some(ui) = weak.upgrade() {
                selection.set(previous);
                ui.numeric_finish(
                    NumericTarget::CurvePoint {
                        tab,
                        layer,
                        instance,
                        scope,
                        channel,
                        point,
                        coordinate: 1,
                    },
                    false,
                );
            }
        });
        plot.add_controller(drag);
        let keys = gtk::EventControllerKey::new();
        let weak = Rc::downgrade(self);
        let selected = selected_point.clone();
        let dragging_point = dragging_point.clone();
        let edit_selected = edit_nodes.clone();
        let held = Rc::new(HeldKey::default());
        let pressing = held.clone();
        let plot_weak = plot.downgrade();
        let draft_esc = draft_curve.clone();
        keys.connect_key_pressed(move |_, key, code, state| {
            let Some(ui) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            let target = NumericTarget::CurvePoint {
                tab,
                layer,
                instance,
                scope,
                channel,
                point: selected.get(),
                coordinate: 1,
            };
            if key == gdk::Key::Escape {
                pressing.cancel();
                let before = dragging_point.take();
                let had_draft = draft_esc.borrow_mut().take().is_some();
                if let Some(plot) = plot_weak.upgrade() {
                    cancel_native_edit(&plot);
                    plot.queue_draw();
                }
                if let Some((_, _, _, previous, _)) = before {
                    selected.set(previous);
                    ui.sync_curve_numeric(NumericTarget::CurvePoint {
                        tab,
                        layer,
                        instance,
                        scope,
                        channel,
                        point: previous,
                        coordinate: 1,
                    });
                }
                if had_draft {
                    ui.cancel_live_preview_draft(tab, true);
                }
                if ui.cancel_pending_numeric() || before.is_some() || had_draft {
                    return glib::Propagation::Stop;
                }
                return glib::Propagation::Proceed;
            }
            if editable && matches!(key, gdk::Key::Delete | gdk::Key::BackSpace) {
                if let Some(curve) = current_curve(&ui) {
                    let point = selected.get();
                    if point > 0 && point + 1 < curve.nodes.len() {
                        edit_selected(CurveNodeEdit::Remove(point), true);
                    }
                }
                return glib::Propagation::Stop;
            }
            if matches!(
                key,
                gdk::Key::Home | gdk::Key::End | gdk::Key::Page_Up | gdk::Key::Page_Down
            ) {
                if let Some(curve) = current_curve(&ui) {
                    let last = curve.nodes.len() - 1;
                    let point = match key {
                        gdk::Key::Home => 0,
                        gdk::Key::End => last,
                        gdk::Key::Page_Up => selected.get().saturating_sub(1),
                        _ => (selected.get() + 1).min(last),
                    };
                    selected.set(point);
                    ui.sync_curve_numeric(NumericTarget::CurvePoint {
                        tab,
                        layer,
                        instance,
                        scope,
                        channel,
                        point,
                        coordinate: 1,
                    });
                }
                return glib::Propagation::Stop;
            }
            if !editable
                || !matches!(
                    key,
                    gdk::Key::Left | gdk::Key::Right | gdk::Key::Up | gdk::Key::Down
                )
            {
                return glib::Propagation::Proceed;
            }
            if !pressing.press(code) {
                return glib::Propagation::Stop;
            }
            let step = if state.contains(gdk::ModifierType::SHIFT_MASK) {
                0.1
            } else {
                0.01
            };
            if let Some(mut curve) = current_curve(&ui) {
                ui.apply_pending_curve(tab, layer, instance, scope, channel, &mut curve);
                let point = selected.get();
                let coordinate = usize::from(matches!(key, gdk::Key::Up | gdk::Key::Down));
                let delta = if matches!(key, gdk::Key::Left | gdk::Key::Down) {
                    -step
                } else {
                    step
                };
                let value = curve.nodes[point][coordinate] + delta;
                let value = if coordinate == 0 {
                    if point == 0 || point + 1 == curve.nodes.len() {
                        return glib::Propagation::Stop;
                    }
                    clamp_curve_x(value, curve.nodes[point - 1][0], curve.nodes[point + 1][0])
                } else {
                    let low = if ui.curve_extended.get() { -4. } else { 0. };
                    let high = if ui.curve_extended.get() { 4. } else { 1. };
                    Some(value.clamp(low, high))
                };
                if let Some(value) = value {
                    let [mut x, mut y] = curve.nodes[point];
                    if coordinate == 0 {
                        x = value;
                    } else {
                        y = value;
                    }
                    let x = current_curve(&ui)
                        .filter(|original| original.nodes[point][0] != x)
                        .map(|_| x);
                    ui.stage_numeric(target, f64::from(y), x, true);
                }
            }
            glib::Propagation::Stop
        });
        let weak = Rc::downgrade(self);
        keys.connect_key_released(move |_, _, code, _| {
            if held.release(code) {
                if let Some(ui) = weak.upgrade() {
                    ui.numeric_finish(
                        NumericTarget::CurvePoint {
                            tab,
                            layer,
                            instance,
                            scope,
                            channel,
                            point: selected_point.get(),
                            coordinate: 1,
                        },
                        true,
                    );
                }
            }
        });
        plot.add_controller(keys);
        let edit_reset = edit_nodes.clone();
        reset_btn.connect_clicked(move |_| {
            edit_reset(CurveNodeEdit::Reset, false);
        });
        host.append(&reset_btn);
        refresh_points(self);
        host.append(&points);
    }
    fn accepts_numeric_input(&self, spin: &stepper::CenteredStepper) -> bool {
        !self.rebuilding_inspector.get()
            && !self.inspector_transition.get()
            && spin.is_ancestor(&self.inspector)
    }

    pub(super) fn numeric(
        self: &Rc<Self>,
        host: &gtk::Box,
        target: NumericTarget,
        p: editor::Parameter,
        subset: Option<(f64, f64)>,
        editable: bool,
    ) -> (gtk::Label, Option<gtk::Scale>) {
        let photo = matches!(target, NumericTarget::Photo { .. });
        let temperature = matches!(
            target,
            NumericTarget::Photo {
                family: 8,
                parameter: 0,
                ..
            }
        );
        let box_ = gtk::Box::new(gtk::Orientation::Vertical, if photo { 1 } else { 2 });
        box_.add_css_class("parameter-row");
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        row.add_css_class("parameter-header");
        let display_label = if photo {
            short_photo_label(&p.label)
        } else {
            p.label.as_str()
        };
        let label = gtk::Label::new(Some(display_label));
        label.add_css_class("parameter-label");
        label.set_xalign(0.);
        if photo {
            label.set_ellipsize(gtk::pango::EllipsizeMode::End);
            label.set_can_target(true);
            set_deferred_tooltip(&label, &p.label);
        } else {
            label.set_wrap(true);
        }
        label.set_hexpand(true);
        row.append(&label);
        let digits = if matches!(target, NumericTarget::Opacity { .. }) {
            1
        } else {
            parameter_digits(&p.label)
        };
        let step = p.step.max(10_f64.powi(-(digits as i32)));
        let spin = stepper::CenteredStepper::with_range(p.low, p.high, step);
        spin.set_digits(digits);
        spin.set_increments(step, (step * 10.).max(p.step));
        let error_note = configure_spin_input(&spin, &p.label, p.low, p.high);
        spin.set_widget_name(&target.widget_name());
        spin.set_width_chars(if photo { 4 } else { 5 });
        spin.set_max_width_chars(7);
        if photo {
            spin.root().set_hexpand(false);
            spin.root().set_width_request(108);
        }
        spin.set_value(p.value);
        spin.set_sensitive(editable);
        spin.set_deferred_tooltip(&format!(
            "{} · {} to {} · Enter commits, Escape restores",
            p.label,
            numeric_readout(p.low, digits),
            numeric_readout(p.high, digits)
        ));
        spin.set_accessible_label(&p.label);
        row.append(spin.root());
        box_.append(&row);
        let syncing = Rc::new(Cell::new(false));
        let source = Rc::new(Cell::new(None));
        let weak = Rc::downgrade(self);
        let sync = syncing.clone();
        let owner = source.clone();
        spin.connect_value_changed(move |spin| {
            if sync.get() || spin.has_css_class("error") {
                return;
            }
            if let Some(ui) = weak.upgrade().filter(|ui| ui.accepts_numeric_input(spin)) {
                owner.set(Some(NumericInput::Spin));
                ui.stage_numeric(target, spin.value(), None, false);
            }
        });
        let weak = Rc::downgrade(self);
        let field = spin.downgrade();
        let owner = source.clone();
        connect_edit_boundaries(spin.root(), &self.boundary_release, move |commit| {
            if owner.get() != Some(NumericInput::Spin) {
                return;
            }
            owner.take();
            if let (Some(ui), Some(spin)) = (weak.upgrade(), field.upgrade()) {
                if !commit {
                    ui.numeric_finish(target, false);
                } else if ui.accepts_numeric_input(&spin) {
                    spin.update();
                    if !spin.has_css_class("error") {
                        ui.numeric_finish(target, true);
                    }
                }
            }
        });
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Bubble);
        let weak = Rc::downgrade(self);
        let spin_weak = spin.downgrade();
        let sync = syncing.clone();
        keys.connect_key_pressed(move |_, key, _, _| {
            if key == gdk::Key::Escape {
                if let (Some(ui), Some(spin)) = (weak.upgrade(), spin_weak.upgrade()) {
                    ui.cancel_numeric_field(target, &spin, &sync);
                }
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        spin.add_controller(keys);
        let scale = subset.map(|(lo, hi)| {
            let to_scale = move |value: f64| {
                if temperature {
                    kelvin_to_slider(value)
                } else {
                    value
                }
            };
            let scale = gtk::Scale::with_range(
                gtk::Orientation::Horizontal,
                to_scale(lo),
                to_scale(hi),
                if temperature {
                    0.001
                } else {
                    p.step.max(10_f64.powi(-(digits as i32)))
                },
            );
            scale.set_round_digits(-1);
            if let NumericTarget::Photo {
                family, parameter, ..
            } = target
            {
                scale.set_widget_name(&format!("photo-scale-{family}-{parameter}"));
            }
            scale.set_draw_value(false);
            scale.set_value(to_scale(p.value.clamp(lo, hi)));
            scale.set_sensitive(editable);
            scale.update_property(&[gtk::accessible::Property::Label(&p.label)]);
            let range_hint = gtk::Label::new(Some("Outside slider range"));
            range_hint.add_css_class("quick-range-hint");
            range_hint.set_visible(false);
            let quick_range = move |spin: &stepper::CenteredStepper, scale: &gtk::Scale| {
                if temperature {
                    let kelvin = numeric_text(spin.value(), 0);
                    scale.update_property(&[gtk::accessible::Property::ValueText(&format!(
                        "{kelvin} K"
                    ))]);
                }
                let bounds = scale.adjustment();
                if !(bounds.lower()..=bounds.upper()).contains(&to_scale(spin.value())) {
                    scale.add_css_class("outside-quick-range");
                    set_tooltip_if_changed(scale, Some("Outside slider range"));
                    scale.update_property(&[gtk::accessible::Property::Description(
                        "Outside slider range",
                    )]);
                } else {
                    scale.remove_css_class("outside-quick-range");
                    set_tooltip_if_changed(scale, Some("Quick slider range"));
                    scale.update_property(&[gtk::accessible::Property::Description(
                        "Quick slider range",
                    )]);
                }
            };
            let hint_weak = range_hint.downgrade();
            scale.connect_css_classes_notify(move |scale| {
                if let Some(hint) = hint_weak.upgrade() {
                    hint.set_visible(scale.has_css_class("outside-quick-range"));
                }
            });
            quick_range(&spin, &scale);
            let spin_weak = spin.downgrade();
            let scale_weak = scale.downgrade();
            scale.adjustment().connect_changed(move |_| {
                if let (Some(spin), Some(scale)) = (spin_weak.upgrade(), scale_weak.upgrade()) {
                    quick_range(&spin, &scale);
                }
            });
            let sync = syncing.clone();
            let spin_weak = spin.downgrade();
            let weak = Rc::downgrade(self);
            let owner = source.clone();
            scale.connect_value_changed(move |scale| {
                if sync.get() {
                    return;
                }
                if let Some(spin) = spin_weak.upgrade() {
                    // A deliberate slider move recovers this field, including
                    // when its value equals the last accepted adjustment.
                    if let Some(ui) = weak.upgrade() {
                        if ui.rebuilding_inspector.get() {
                            return;
                        }
                        ui.clear_numeric_error(target);
                    }
                    spin.remove_css_class("error");
                    let value = if temperature {
                        slider_to_kelvin(scale.value())
                    } else {
                        scale.value()
                    };
                    sync.set(true);
                    spin.set_value(value);
                    if spin.value() != value {
                        scale.set_value(to_scale(spin.value()));
                    }
                    spin.sync_text_from_value();
                    sync.set(false);
                    if let Some(ui) = weak.upgrade().filter(|ui| ui.accepts_numeric_input(&spin)) {
                        owner.set(Some(NumericInput::Scale));
                        ui.stage_numeric(target, spin.value(), None, true);
                    }
                }
            });
            let scale_weak = scale.downgrade();
            let sync = syncing.clone();
            spin.connect_value_changed(move |spin| {
                if spin.has_css_class("error") {
                    return;
                }
                if let Some(scale) = scale_weak.upgrade() {
                    let previous = sync.replace(true);
                    let adjustment = scale.adjustment();
                    scale.set_value(
                        to_scale(spin.value()).clamp(adjustment.lower(), adjustment.upper()),
                    );
                    quick_range(spin, &scale);
                    sync.set(previous);
                }
            });
            let weak = Rc::downgrade(self);
            let field = spin.downgrade();
            let owner = source.clone();
            connect_edit_boundaries(&scale, &self.boundary_release, move |commit| {
                if owner.get() != Some(NumericInput::Scale) {
                    return;
                }
                owner.take();
                if let (Some(ui), Some(spin)) = (weak.upgrade(), field.upgrade()) {
                    if ui.accepts_numeric_input(&spin) {
                        ui.numeric_finish(target, commit);
                    }
                }
            });
            let keys = gtk::EventControllerKey::new();
            let weak = Rc::downgrade(self);
            let spin_weak = spin.downgrade();
            let sync = syncing.clone();
            keys.connect_key_pressed(move |_, key, _, _| {
                if key == gdk::Key::Escape {
                    if let (Some(ui), Some(spin)) = (weak.upgrade(), spin_weak.upgrade()) {
                        ui.cancel_numeric_field(target, &spin, &sync);
                    }
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            });
            scale.add_controller(keys);
            let neutral = neutral_photo_value(target, to_scale(lo), to_scale(hi));
            let wrapped =
                stepper::wrap_studio_scale_with_track(&scale, neutral, photo_slider_track(target));
            box_.append(&wrapped);
            box_.append(&range_hint);
            scale
        });
        box_.append(&error_note);
        let weak = Rc::downgrade(self);
        let complete = weak.clone();
        connect_local_spin_text(
            &spin,
            move |spin| {
                weak.upgrade().is_some_and(|ui| {
                    !ui.redo_prompt.get()
                        && ui.accepts_numeric_input(spin)
                        && ui.window.visible_dialog().is_none()
                        && !ui.context_menu.is_open()
                })
            },
            move |_, from_blur| {
                if from_blur && source.get() != Some(NumericInput::Spin) {
                    return;
                }
                source.take();
                if let Some(ui) = complete.upgrade() {
                    ui.numeric_finish(target, true);
                }
            },
        );
        host.append(&box_);
        (label, scale)
    }
    fn cancel_numeric_field(
        self: &Rc<Self>,
        target: NumericTarget,
        spin: &stepper::CenteredStepper,
        syncing: &Cell<bool>,
    ) {
        let previous = syncing.replace(true);
        spin.cancel_step();
        cancel_native_edit(spin.root());
        if let Some(parent) = spin.root().parent().and_then(|row| row.parent()) {
            for scale in widgets(&parent)
                .into_iter()
                .filter_map(|widget| widget.downcast::<gtk::Scale>().ok())
            {
                cancel_native_edit(&scale);
            }
        }
        if let Some(pending) = self.pending_numeric.take() {
            self.cancel_live_preview_draft(pending.target.tab(), true);
            if pending.target != target {
                self.restore_numeric(pending.target);
            }
        } else {
            self.cancel_live_preview_draft(target.tab(), true);
        }
        self.restore_numeric(target);
        syncing.set(previous);
    }
    fn sync_curve_numeric(&self, target: NumericTarget) {
        let NumericTarget::CurvePoint {
            point, coordinate, ..
        } = target
        else {
            return;
        };
        let current_point = self
            .tabs
            .borrow()
            .active()
            .filter(|tab| tab.id == target.tab())
            .and_then(|tab| target.curve_point(tab.session.as_ref()?));
        let Some((mut node, count)) = current_point else {
            return;
        };
        if let Some(pending) = self
            .pending_numeric
            .get()
            .filter(|pending| pending.target == target)
        {
            node[coordinate] = pending.value as f32;
            if let Some(x) = pending.point_x {
                node[0] = x;
            }
        }
        let previous = self.rebuilding_inspector.replace(true);
        let coordinates = [
            format!("curve-point-{point}-0"),
            format!("curve-point-{point}-1"),
        ];
        let summary_name = format!("curve-point-summary-{point}");
        let summary_text = curve_point_summary(point, count, node);
        for widget in widgets(self.inspector.upcast_ref()) {
            let name = widget.widget_name();
            for (coordinate, value) in coordinates.iter().zip(node) {
                if name == coordinate.as_str() {
                    if let Some(spin) = stepper::from_widget(&widget) {
                        spin.remove_css_class("error");
                        spin.set_value(f64::from(value));
                        spin.sync_text_from_value();
                    }
                }
            }
            if name == summary_name
                || name == "curve-selection-summary" && point == self.curve_selected_point.get()
            {
                if let Some(summary) = widget.downcast_ref::<gtk::Label>() {
                    summary.set_text(&summary_text);
                }
            }
            if name == "curve-canvas" {
                if point == self.curve_selected_point.get() {
                    widget
                        .update_property(&[gtk::accessible::Property::Description(&summary_text)]);
                }
                widget.queue_draw();
            }
        }
        self.rebuilding_inspector.set(previous);
    }

    fn sync_curve_resets(
        &self,
        tab: TabId,
        layer: LayerId,
        instance: Option<OperationId>,
        scope: usize,
        channel: usize,
    ) {
        let info = {
            let tabs = self.tabs.borrow();
            tabs.active()
                .filter(|active| active.id == tab)
                .and_then(|active| active.session.as_ref())
                .filter(|session| session.selected == Some(layer))
                .and_then(|session| {
                    let editable = session.editable_target();
                    let (_, op) = session.photo_operation(11, instance).ok()?;
                    Some((op.kind, editable))
                })
        };
        let Some((kind, editable)) = info else {
            return;
        };
        let curve_modified = match &kind {
            OperationKind::Curves { scopes } => {
                scopes[scope][channel].nodes != Curve::default().nodes
            }
            _ => false,
        };
        for widget in widgets(self.inspector.upcast_ref()) {
            let name = widget.widget_name();
            if name == "curve-reset" {
                if let Some(button) = widget.downcast_ref::<gtk::Button>() {
                    button.set_sensitive(editable && curve_modified);
                }
            } else if name == "photo-reset-11" {
                if let Some(button) = widget.downcast_ref::<gtk::Button>() {
                    super::photo::set_photo_reset(button, &kind, editable);
                }
            }
        }
    }
    fn clear_numeric_error(&self, target: NumericTarget) {
        if self.numeric_error.get() == Some(target) {
            self.numeric_error.set(None);
            self.notice_bar.set_visible(false);
        }
    }
    fn cancel_live_preview_draft(self: &Rc<Self>, tab: TabId, rerender: bool) -> bool {
        self.live_preview_dirty.set(false);
        let cancelled = {
            let mut tabs = self.tabs.borrow_mut();
            tabs.active_mut()
                .filter(|active| active.id == tab)
                .and_then(|active| active.session.as_mut())
                .filter(|s| s.has_draft())
                .is_some_and(|s| s.cancel().is_ok())
        };
        if cancelled && rerender {
            self.schedule_view_render();
        }
        cancelled
    }

    fn stage_numeric(
        self: &Rc<Self>,
        target: NumericTarget,
        value: f64,
        point_x: Option<f32>,
        live_preview: bool,
    ) {
        if self.rebuilding_inspector.get() || self.redo_prompt.get() || !value.is_finite() {
            return;
        }
        let previous = self.pending_numeric.get();
        let started = previous.is_none_or(|pending| pending.target != target);
        let revision = self
            .pending_numeric
            .get()
            .filter(|pending| pending.target == target)
            .map(|pending| pending.revision)
            .or_else(|| {
                self.tabs
                    .borrow()
                    .active()
                    .filter(|t| t.id == target.tab())
                    .and_then(|t| t.session.as_ref())
                    .map(|session| session.document.revision())
            });
        if let Some(revision) = revision {
            if let Some(previous) = previous.filter(|pending| pending.target != target) {
                self.numeric_pending_style(previous.target, false);
            }
            self.pending_numeric.set(Some(PendingNumeric {
                target,
                revision,
                value,
                point_x,
            }));
            if started {
                self.numeric_pending_style(target, true);
            }
            if matches!(target, NumericTarget::CurvePoint { .. }) {
                self.sync_curve_numeric(target);
            } else {
                self.sync_numeric_dependencies(target, Some(value));
            }
            // Hardware GPU path: live interactive preview at display cadence while
            // holding one uncommitted transaction; CPU fallback and text entry retain
            // release/enter-to-apply semantics.
            if live_preview && self.worker.borrow().is_hardware_gpu_active() {
                let previewed = {
                    let mut tabs = self.tabs.borrow_mut();
                    tabs.active_mut()
                        .filter(|t| t.id == target.tab())
                        .and_then(|t| t.session.as_mut())
                        .filter(|s| {
                            s.document.revision() == revision
                                && s.editable_target()
                                && allows_live_preview(s)
                        })
                        .is_some_and(|s| {
                            target
                                .edit(s, value, point_x)
                                .and_then(|edit| edit.preview(s))
                                .is_ok()
                        })
                };
                if previewed {
                    self.schedule_live_preview_render();
                }
            }
        }
    }

    fn sync_numeric_dependencies(&self, target: NumericTarget, pending_value: Option<f64>) {
        let spec = match target {
            NumericTarget::Photo {
                family: family @ (5 | 7),
                instance,
                parameter,
                ..
            } => (Some((family, instance)), None, parameter),
            NumericTarget::Operation {
                at,
                id,
                parameter,
                linked: true,
                ..
            } => (None, Some((at, id)), parameter),
            _ => return,
        };
        let kind = {
            let tabs = self.tabs.borrow();
            let Some(session) = tabs
                .active()
                .filter(|tab| tab.id == target.tab())
                .and_then(|tab| tab.session.as_ref())
            else {
                return;
            };
            let candidate = pending_value.and_then(|value| target.edit(session, value, None).ok());
            match (candidate, spec) {
                (Some(NumericEdit::Photo { kind, .. }), _) => Some(kind),
                (Some(NumericEdit::Command(command)), _) => match *command {
                    EditCommand::SetOperation { operation, .. } => Some(operation.kind),
                    _ => None,
                },
                (None, _) if pending_value.is_some() => None,
                (None, (Some((family, instance)), _, _)) => session
                    .photo_operation(family, instance)
                    .ok()
                    .map(|(_, op)| op.kind),
                (None, (_, Some((at, id)), _)) => session.curve_operation(at, id).map(|op| op.kind),
                _ => None,
            }
        };
        let Some(kind) = kind else { return };
        let (photo, operation, source) = spec;
        let previous = self.rebuilding_inspector.replace(true);
        let controls = widgets(self.inspector.upcast_ref());
        for (parameter, p) in editor::parameters(&kind).into_iter().enumerate() {
            if let Some((family, _)) = photo {
                let name = format!("photo-scale-{family}-{parameter}");
                if let Some(scale) = controls
                    .iter()
                    .find(|w| w.widget_name() == name)
                    .and_then(|w| w.downcast_ref::<gtk::Scale>())
                {
                    let (lo, hi) = editor::slider_range(&kind, parameter);
                    scale.set_range(lo, hi);
                    if parameter != source {
                        scale.set_value(p.value.clamp(lo, hi));
                    }
                }
            } else if let Some((_, id)) = operation {
                if parameter == source || !matches!(kind, OperationKind::RgbGain { .. }) {
                    continue;
                }
                let name = format!("adjustment-value-{id:?}-{parameter}");
                if let Some(spin) = controls
                    .iter()
                    .find(|w| w.widget_name() == name)
                    .and_then(stepper::from_widget)
                {
                    spin.set_value(p.value);
                }
            }
        }
        self.rebuilding_inspector.set(previous);
    }

    fn numeric_pending_style(&self, target: NumericTarget, pending: bool) {
        let name = target.widget_name();
        for widget in widgets(self.inspector.upcast_ref()) {
            if widget.widget_name() == name {
                let mut ancestor = widget.parent();
                while let Some(node) = ancestor {
                    if node.has_css_class("parameter-row") {
                        if pending {
                            node.add_css_class("pending-edit");
                            node.update_property(&[gtk::accessible::Property::Description(
                                "Pending",
                            )]);
                        } else {
                            node.remove_css_class("pending-edit");
                            node.reset_property(gtk::AccessibleProperty::Description);
                        }
                        break;
                    }
                    ancestor = node.parent();
                }
                break;
            }
        }
    }

    fn apply_pending_curve(
        &self,
        tab: TabId,
        layer: LayerId,
        instance: Option<OperationId>,
        scope: usize,
        channel: usize,
        curve: &mut Curve,
    ) {
        let Some(PendingNumeric {
            target:
                NumericTarget::CurvePoint {
                    tab: pending_tab,
                    layer: pending_layer,
                    instance: pending_instance,
                    scope: pending_scope,
                    channel: pending_channel,
                    point,
                    coordinate,
                },
            value,
            point_x,
            ..
        }) = self.pending_numeric.get()
        else {
            return;
        };
        if (tab, layer, instance, scope, channel)
            == (
                pending_tab,
                pending_layer,
                pending_instance,
                pending_scope,
                pending_channel,
            )
        {
            if let Some(node) = curve.nodes.get_mut(point) {
                node[coordinate] = value as f32;
                if let Some(x) = point_x {
                    node[0] = x;
                }
            }
        }
    }

    fn restore_numeric(&self, target: NumericTarget) {
        self.numeric_pending_style(target, false);
        self.clear_numeric_error(target);
        self.sync_numeric_dependencies(target, None);
        if matches!(target, NumericTarget::CurvePoint { .. }) {
            self.sync_curve_numeric(target);
            return;
        }
        let Some(value) = self.numeric_value(target) else {
            return;
        };
        let name = target.widget_name();
        for widget in widgets(self.inspector.upcast_ref()) {
            if widget.widget_name() == name {
                if let Some(spin) = stepper::from_widget(&widget) {
                    let previous = self.rebuilding_inspector.replace(true);
                    spin.remove_css_class("error");
                    spin.set_value(value);
                    spin.sync_text_from_value();
                    self.rebuilding_inspector.set(previous);
                }
                break;
            }
        }
    }

    pub(super) fn cancel_inspector_input(&self) {
        self.boundary_release.0.take();
        if let Some(pending) = self.pending_numeric.take() {
            self.live_preview_dirty.set(false);
            let mut tabs = self.tabs.borrow_mut();
            if let Some(session) = tabs
                .active_mut()
                .filter(|active| active.id == pending.target.tab())
                .and_then(|active| active.session.as_mut())
                .filter(|s| s.has_draft())
            {
                let _ = session.cancel();
            }
            drop(tabs);
            self.restore_numeric(pending.target);
        }
        let tool = self.active_tool.get();
        if ["crop", "rotate", "resize", "transform"].contains(&tool) {
            self.cancel_geometry_values(tool);
        }
        cancel_native_edit(&self.inspector);
        for spin in stepper::steppers_in(self.inspector.upcast_ref()) {
            spin.cancel_step();
            if spin.has_css_class("error") || spin_input(&spin).is_err() {
                spin.remove_css_class("error");
                spin.sync_text_from_value();
            }
        }
    }

    pub(super) fn commit_pending_numeric(self: &Rc<Self>) -> bool {
        self.pending_numeric
            .get()
            .is_none_or(|pending| self.numeric_finish(pending.target, true))
    }

    pub(super) fn cancel_pending_numeric(self: &Rc<Self>) -> bool {
        let Some(pending) = self.pending_numeric.take() else {
            return false;
        };
        self.cancel_live_preview_draft(pending.target.tab(), true);
        self.restore_numeric(pending.target);
        true
    }
    fn numeric_value(&self, target: NumericTarget) -> Option<f64> {
        let tabs = self.tabs.borrow();
        let s = tabs
            .active()
            .filter(|t| t.id == target.tab())?
            .session
            .as_ref()?;
        match target {
            NumericTarget::Photo {
                family,
                instance,
                parameter,
                ..
            } => s
                .photo_operation(family, instance)
                .ok()
                .and_then(|(_, op)| editor::parameters(&op.kind).get(parameter).map(|p| p.value)),
            NumericTarget::Opacity { layer, .. } => s
                .selected_layer()
                .filter(|l| l.id == layer)
                .map(|l| f64::from(l.opacity) * 100.),
            NumericTarget::CurvePoint { coordinate, .. } => target
                .curve_point(s)
                .map(|(node, _)| f64::from(node[coordinate])),
            NumericTarget::Operation {
                at, id, parameter, ..
            } => s
                .operations()?
                .get(at)
                .filter(|o| o.id == id)
                .and_then(|o| editor::parameters(&o.kind).get(parameter).map(|p| p.value)),
        }
    }
    fn numeric_finish(self: &Rc<Self>, target: NumericTarget, commit: bool) -> bool {
        if self.rebuilding_inspector.get() {
            return false;
        }
        let Some(pending) = PendingNumeric::take(&self.pending_numeric, target) else {
            return false;
        };
        if !commit {
            self.cancel_live_preview_draft(target.tab(), true);
            self.restore_numeric(target);
            return true;
        }
        self.numeric_pending_style(target, false);
        self.live_preview_dirty.set(false);
        let (edit, had_live_preview) = {
            let tabs = self.tabs.borrow();
            let Some(session) = tabs
                .active()
                .filter(|t| t.id == target.tab())
                .and_then(|t| t.session.as_ref())
                .filter(|s| s.document.revision() == pending.revision && s.editable_target())
            else {
                drop(tabs);
                self.message("The editing target changed. Repeat the edit on its current state.");
                self.rebuild_inspector();
                return false;
            };
            (
                target.edit(session, pending.value, pending.point_x),
                session.has_draft(),
            )
        };
        let Some(old) = self.numeric_value(target) else {
            return false;
        };
        let unchanged = match target {
            NumericTarget::Opacity { .. } => (old / 100.) as f32 == (pending.value / 100.) as f32,
            _ => old as f32 == pending.value as f32,
        };
        if unchanged && pending.point_x.is_none() && !had_live_preview {
            self.restore_numeric(target);
            return true;
        }
        let edit = match edit {
            Ok(edit) => edit,
            Err(error) => {
                self.message(&format!("Value was not applied: {error}."));
                self.numeric_error.set(Some(target));
                let name = target.widget_name();
                for widget in widgets(self.inspector.upcast_ref()) {
                    if widget.widget_name() == name {
                        widget.add_css_class("error");
                    }
                }
                return false;
            }
        };
        // Auxiliary settings on a virtual neutral family are local defaults.
        // Store them without creating a document revision or disturbing redo.
        if let NumericEdit::Photo {
            family,
            instance: None,
            ref kind,
        } = edit
        {
            if editor::photo_neutral(kind) {
                let stored = {
                    let mut tabs = self.tabs.borrow_mut();
                    tabs.active_mut()
                        .and_then(|tab| tab.session.as_mut())
                        .and_then(|session| {
                            let (at, _) = session.photo_operation(family, None).ok()?;
                            if at != session.operations()?.len() {
                                return None;
                            }
                            Some(
                                session
                                    .preview_photo(family, None, kind.clone())
                                    .and_then(|()| session.commit()),
                            )
                        })
                };
                if let Some(result) = stored {
                    if let Err(error) = &result {
                        self.message(&error.to_string());
                    }
                    self.rebuild_inspector();
                    return result.is_ok();
                }
            }
        }
        self.clear_numeric_error(target);
        let revision = pending.revision;
        let curve_in_place = match target {
            NumericTarget::CurvePoint {
                tab,
                layer,
                instance,
                scope,
                channel,
                ..
            } => Some((tab, layer, instance, scope, channel)),
            _ => None,
        };
        let weak = Rc::downgrade(self);
        let in_sync = Rc::new(Cell::new(true));
        let in_sync_closure = in_sync.clone();
        let applied = Rc::new(Cell::new(false));
        let applied_closure = applied.clone();
        self.edit(
            move |session| {
                if session.document.revision() != revision || !session.editable_target() {
                    return Err(CoreError::StalePreimage);
                }
                target
                    .edit(session, pending.value, pending.point_x)?
                    .apply(session)?;
                applied_closure.set(true);
                if !in_sync_closure.get() {
                    if let Some((tab, layer, instance, scope, channel)) = curve_in_place {
                        let weak = weak.clone();
                        glib::idle_add_local_once(move || {
                            if let Some(ui) = weak.upgrade() {
                                ui.sync_curve_numeric(target);
                                ui.sync_curve_resets(tab, layer, instance, scope, channel);
                            }
                        });
                    }
                }
                Ok(())
            },
            curve_in_place.is_none(),
        );
        in_sync.set(false);
        if applied.get() {
            if let Some((tab, layer, instance, scope, channel)) = curve_in_place {
                self.sync_curve_numeric(target);
                self.sync_curve_resets(tab, layer, instance, scope, channel);
            }
        }
        applied.get()
    }
}
pub(super) fn heading(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.add_css_class("heading");
    label.set_wrap(true);
    label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    label.set_xalign(0.);
    label
}
pub(super) fn body(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.add_css_class("muted");
    label.set_wrap(true);
    label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    label.set_xalign(0.);
    label
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn plot_clamps_x_to_representable_separation() {
        let previous = 0.4;
        let next = 0.6;
        let low = clamp_curve_x(0., previous, next).unwrap();
        let high = clamp_curve_x(1., previous, next).unwrap();
        assert!(low - previous >= CURVE_GAP);
        assert!(next - high >= CURVE_GAP);
        assert_eq!(clamp_curve_x(0.5, previous, next), Some(0.5));
        assert_eq!(clamp_curve_x(0.5, 0.5, 0.5f32.next_up()), None);
    }

    #[test]
    fn plot_hits_isolated_knots_and_picks_nearest_with_stable_ties() {
        let plot = CurvePlot::new(232, 184, false);
        let nodes = [[0., 0.], [0.5, 0.5], [1., 1.]];
        let [x, y] = plot.position(nodes[1]);
        assert_eq!(plot.hit(&nodes, x + 12., y), Some(1));
        assert_eq!(plot.hit(&nodes, x + 16., y), Some(1));
        assert_eq!(plot.hit(&nodes, x + 17., y), None);

        let neighbors = [[0.4375, 0.5], [0.5625, 0.5]];
        assert_eq!(plot.hit(&neighbors, x - 1., y), Some(0));
        assert_eq!(plot.hit(&neighbors, x, y), Some(0));
        assert_eq!(plot.hit(&neighbors, x + 1., y), Some(1));
    }

    #[test]
    fn temperature_slider_roundtrips_exact_kelvin() {
        for kelvin in [2000., 3200., 5500., 6504., 10000., 25000.] {
            assert_eq!(slider_to_kelvin(kelvin_to_slider(kelvin)), kelvin);
        }
        assert_eq!(kelvin_to_slider(2000.), 0.);
        assert_eq!(kelvin_to_slider(25000.), 1.);
        assert!((kelvin_to_slider(7000.) - 0.65).abs() < 0.01);
    }

    #[test]
    fn curve_insert_remove_and_reset_preserve_endpoints_and_capacity() {
        let mut curve = Curve::default();
        assert_eq!(CurveNodeEdit::Remove(0).apply(&mut curve), None);
        assert_eq!(CurveNodeEdit::Reset.apply(&mut curve), None);
        assert_eq!(CurveNodeEdit::Insert([0.5, 0.7]).apply(&mut curve), Some(1));
        assert_eq!(curve.nodes[1], [0.5, 0.7]);
        assert_eq!(CurveNodeEdit::Remove(1).apply(&mut curve), Some(0));
        for i in 1..63 {
            assert!(CurveNodeEdit::Insert([i as f32 / 63., 0.8])
                .apply(&mut curve)
                .is_some());
        }
        assert_eq!(curve.nodes.len(), 64);
        assert_eq!(CurveNodeEdit::Insert([0.5, 0.8]).apply(&mut curve), None);
        assert_eq!(CurveNodeEdit::Reset.apply(&mut curve), Some(0));
        assert_eq!(curve.nodes, Curve::default().nodes);
    }

    #[test]
    fn numeric_text_limits_precision_with_decimal_rounding() {
        for (value, digits, expected) in [
            (1.125, 2, "1.13"),
            (1.005, 2, "1.01"),
            (-1.125, 2, "-1.13"),
            (1.235, 2, "1.24"),
            (-0.00001, 2, "0"),
            (-0., 1, "0"),
            (72.50000007, 1, "72.5"),
            (6500.49, 0, "6500"),
            (1.2345678, 2, "1.23"),
            (1.2, 2, "1.2"),
        ] {
            assert_eq!(numeric_text(value, digits), expected);
        }
        assert_eq!(numeric_readout(1e-5, 2), "<0.01");
        assert_eq!(numeric_readout(-1e-5, 2), ">−0.01");
        assert_eq!(numeric_text(f64::from(f32::MIN_POSITIVE), 2), "0");
    }

    #[test]
    fn paired_releases_are_widget_owned_and_complete_once_before_the_next_press() {
        let sample = |value, changes| BoundarySample { value, changes };
        let spin = EditBoundary::default();
        let scale = EditBoundary::default();
        let queue = EditBoundaryQueue::default();
        let commits = Rc::new(Cell::new(0));
        spin.start_pointer(PointerSequence::button(1).unwrap(), sample(0., 0));
        assert!(PointerSequence::button(3).is_none());
        assert!(scale.release_pointer(&PointerSequence::Primary).is_none());
        assert!(!spin.complete(sample(1., 1)), "no matching release yet");
        spin.released
            .set(spin.release_pointer(&PointerSequence::Primary));
        let spin = Rc::new(spin);
        let boundary = spin.clone();
        let count = commits.clone();
        queue.0.replace(Some(Box::new(move || {
            if boundary.complete(sample(1., 1)) {
                count.set(count.get() + 1);
            }
        })));
        queue.finish();
        scale.start_pointer(PointerSequence::Primary, sample(1., 0));
        queue.finish();
        assert_eq!(commits.get(), 1);
        assert!(!spin.complete(sample(1., 1)));
        assert_eq!(
            scale.release_pointer(&PointerSequence::Primary),
            Some(sample(1., 0))
        );
        scale.released.set(Some(sample(1., 0)));
        assert!(!scale.complete(sample(1., 0)));
        scale.start_pointer(PointerSequence::Primary, sample(1., 0));
        scale.cancel();
        assert!(scale.release_pointer(&PointerSequence::Primary).is_none());
    }

    #[test]
    fn escape_blocks_held_adjustment_repeats_until_matching_release() {
        let held = HeldKey::default();
        assert!(held.press(111));
        held.cancel();
        assert!(!held.press(111));
        assert!(!held.release(116));
        assert!(!held.press(111));
        assert!(!held.release(111));
        assert!(held.press(111));
        assert!(held.release(111));
        assert!(!held.release(111));
    }

    #[test]
    fn slider_motion_cancel_and_finish_consume_one_document_edit() {
        let mut session = editor::blank(32, 24).unwrap();
        let layer = session.selected.unwrap();
        let revision = session.document.revision();
        let before = session.document.snapshot();
        let target = NumericTarget::Photo {
            tab: 1,
            layer,
            family: 0,
            instance: None,
            parameter: 0,
        };
        let slot = Cell::new(None);
        let mut render_submissions = 0;
        let mut finish = |candidate: PendingNumeric, session: &mut editor::Session| {
            candidate
                .target
                .edit(session, candidate.value, candidate.point_x)
                .unwrap()
                .apply(session)
                .unwrap();
            render_submissions += 1;
        };
        for commit in [false, true] {
            for value in [0.1, 0.7, 1.25] {
                slot.set(Some(PendingNumeric {
                    target,
                    revision,
                    value,
                    point_x: None,
                }));
                assert_eq!(session.document.snapshot().state_id, before.state_id);
                assert_eq!(
                    session.document.capture_project().unwrap().history().len(),
                    0
                );
                assert!(!session.has_draft());
            }
            let candidate = PendingNumeric::take(&slot, target).unwrap();
            if commit {
                finish(candidate, &mut session);
            }
            assert!(PendingNumeric::take(&slot, target).is_none());
            assert_eq!(
                session.document.capture_project().unwrap().history().len(),
                usize::from(commit)
            );
        }
        assert_ne!(session.document.snapshot().state_id, before.state_id);
        assert_eq!(render_submissions, 1);
    }

    #[test]
    fn only_named_non_background_targets_get_a_subtitle() {
        assert_eq!(photo_target_subtitle("Background"), None);
        assert_eq!(photo_target_subtitle(""), None);
        assert_eq!(photo_target_subtitle("Subject"), Some("Subject"));
    }
}
