//! Canvas gestures and local geometry drafts; selection coverage is prepared by Core.
use super::info_overlay::{Data, ExifFacts, HistogramReadout, InfoModel};
use super::inspector::body;
use super::inspector::numeric_text;
use super::*;

pub(super) const HISTOGRAM_RENDER_TAB: TabId = u64::MAX - 7;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReadoutKey {
    Preview(TabId, u64),
    Edit(
        TabId,
        DocumentId,
        Revision,
        StateId,
        Option<PreviewId>,
        ContentHash,
    ),
}

impl From<&FrameIdentity> for ReadoutKey {
    fn from(frame: &FrameIdentity) -> Self {
        Self::Edit(
            frame.tab,
            frame.document,
            frame.revision,
            frame.state,
            frame.preview,
            frame.colour,
        )
    }
}

pub(super) type ReadoutFrame = (ReadoutKey, crate::canvas::DisplayFrame);

#[derive(Default)]
pub(super) struct HistogramState {
    pub frame: Option<ReadoutFrame>,
    result: Option<(ReadoutKey, Data<Rc<HistogramReadout>>)>,
    running: bool,
    exif: Option<(TabId, PathBuf, Data<ExifFacts>)>,
    full_render: Option<(ReadoutKey, u64, CancelToken)>,
    render_failed: Option<ReadoutKey>,
}

impl Workspace {
    fn request_histogram_frame(&self) {
        let tabs = self.tabs.borrow();
        let Some(tab) = tabs.active() else { return };
        let Some(session) = tab.session.as_ref() else {
            return;
        };
        let Some(expected) = tab
            .expected
            .as_ref()
            .filter(|frame| frame.serial == tab.current_stamp && tab.pending_since.is_none())
        else {
            return;
        };
        let key = ReadoutKey::from(expected);
        let mut state = self.histogram.borrow_mut();
        if state
            .frame
            .as_ref()
            .is_some_and(|(cached, _)| *cached == key)
            || state
                .full_render
                .as_ref()
                .is_some_and(|(pending, _, _)| *pending == key)
            || state.render_failed == Some(key)
        {
            return;
        }
        let Some(dimensions) = tab.dimensions() else {
            return;
        };
        let current = session.snapshot();
        if current.revision != expected.revision || current.state_id != expected.state {
            return;
        }
        let viewport = self.render_viewport();
        let region = crate::view::View::default().render_region(
            dimensions,
            viewport,
            self.canvas.scale_factor(),
        );
        let mut identity = expected.clone();
        identity.region = region;
        let cancel = CancelToken::default();
        if let Some((_, _, previous)) = state.full_render.take() {
            previous.cancel();
        }
        let serial = identity.serial;
        let result = self.worker.borrow_mut().enqueue(Job {
            tab: HISTOGRAM_RENDER_TAB,
            ticket: identity.serial,
            cancel: cancel.clone(),
            task: Task::Render {
                identity,
                current,
                opening: None,
            },
        });
        if result.is_ok() {
            state.full_render = Some((key, serial, cancel));
        } else {
            state.render_failed = Some(key);
        }
    }

    pub(super) fn histogram_frame_ready(self: &Rc<Self>, done: Finished) {
        if let Completion::Render { identity, frames } = done.completion {
            let key = ReadoutKey::from(&identity);
            let mut state = self.histogram.borrow_mut();
            if state
                .full_render
                .as_ref()
                .is_none_or(|(pending, serial, _)| *pending != key || *serial != identity.serial)
            {
                return;
            }
            state.full_render = None;
            if self
                .tabs
                .borrow()
                .active()
                .is_some_and(|tab| tab.expected.as_ref().map(ReadoutKey::from) == Some(key))
            {
                match frames {
                    Ok((frame, _)) => state.frame = Some((key, frame)),
                    Err(_) => state.render_failed = Some(key),
                }
            }
            drop(state);
            self.refresh_image_info();
        }
    }

    pub(super) fn refresh_image_info(self: &Rc<Self>) {
        let (show_histogram, show_exif) = self.image_info_checks();
        let on_photo = self.pages.visible_child_name().as_deref() == Some("editor")
            && self.stack.visible_child_name().as_deref() == Some("canvas");
        self.image_info
            .set_checks(on_photo && show_histogram, on_photo && show_exif);
        if !on_photo || !(show_histogram || show_exif) {
            self.allocate_image_info();
            return;
        }
        let tabs = self.tabs.borrow();
        let Some(tab) = tabs.active() else { return };
        if self.replacement_load.get().is_some() {
            self.image_info.present(&InfoModel {
                source: self.replacement_load.get().unwrap_or_default(),
                histogram: &Data::Waiting,
                exif: &Data::Waiting,
                dimensions: None,
            });
            self.allocate_image_info();
            return;
        }
        let edited = tab.session.is_some();
        if show_histogram && edited {
            drop(tabs);
            self.request_histogram_frame();
        } else {
            drop(tabs);
        }
        let tabs = self.tabs.borrow();
        let Some(tab) = tabs.active() else { return };
        let mut state = self.histogram.borrow_mut();
        let key = tab
            .expected
            .as_ref()
            .filter(|_| edited)
            .map(ReadoutKey::from);
        let full_frame = state.frame.as_ref().filter(|(cached, _)| match cached {
            ReadoutKey::Preview(id, _) => !edited && *id == tab.id,
            ReadoutKey::Edit(..) => key == Some(*cached),
        });
        let result = state
            .result
            .as_ref()
            .filter(|(cached, _)| full_frame.is_some_and(|(frame_key, _)| cached == frame_key));
        let histogram = if let Some((_, readout)) = result {
            readout
        } else if (key.is_some() && state.render_failed == key)
            || tab.error.is_some()
            || (full_frame.is_none() && !edited)
        {
            &Data::Unavailable
        } else {
            &Data::Waiting
        };
        let histogram_job = if show_histogram && !state.running && result.is_none() {
            full_frame.cloned()
        } else {
            None
        };
        let histogram = histogram.clone();
        state.running |= histogram_job.is_some();
        let mut exif_job = None;
        if let Some(path) = tab.source.as_ref().filter(|_| show_exif) {
            if state
                .exif
                .as_ref()
                .is_none_or(|(id, source, _)| *id != tab.id || source != path)
            {
                let exif = if let Some(stamp) = tab.opened_file {
                    exif_job = Some((tab.id, path.clone(), stamp));
                    Data::Waiting
                } else {
                    Data::Unavailable
                };
                state.exif = Some((tab.id, path.clone(), exif));
            }
        }
        self.image_info.present(&InfoModel {
            source: tab.id,
            histogram: &histogram,
            exif: state
                .exif
                .as_ref()
                .filter(|(id, path, _)| *id == tab.id && tab.source.as_ref() == Some(path))
                .map_or(&Data::Empty, |(_, _, exif)| exif),
            dimensions: tab.dimensions(),
        });
        drop(state);
        drop(tabs);
        self.allocate_image_info();
        if let Some((key, frame)) = histogram_job {
            let weak = Rc::downgrade(self);
            glib::MainContext::default().spawn_local(async move {
                let result =
                    gio::spawn_blocking(move || HistogramReadout::calculate(&frame, edited)).await;
                if let Some(ui) = weak.upgrade() {
                    let mut state = ui.histogram.borrow_mut();
                    state.running = false;
                    if state
                        .frame
                        .as_ref()
                        .is_some_and(|(cached, _)| *cached == key)
                    {
                        let result = match result {
                            Ok(Data::Ready(readout)) => Data::Ready(Rc::new(readout)),
                            Ok(Data::Empty) => Data::Empty,
                            _ => Data::Unavailable,
                        };
                        state.result = Some((key, result));
                    }
                    drop(state);
                    ui.refresh_image_info();
                }
            });
        }
        if let Some((id, path, stamp)) = exif_job {
            let weak = Rc::downgrade(self);
            glib::MainContext::default().spawn_local(async move {
                let result = ExifFacts::read(path.clone(), stamp).await;
                if let Some(ui) = weak.upgrade() {
                    let mut state = ui.histogram.borrow_mut();
                    if let Some((_, _, cached)) = state
                        .exif
                        .as_mut()
                        .filter(|(tab, source, _)| *tab == id && *source == path)
                    {
                        *cached = result;
                    }
                    drop(state);
                    ui.refresh_image_info();
                }
            });
        }
    }

    pub(super) fn allocate_image_info(&self) {
        let chip_shelf = if self.before_chip.is_visible() || self.after_chip.is_visible() {
            self.before_chip
                .measure(gtk::Orientation::Vertical, -1)
                .1
                .max(self.after_chip.measure(gtk::Orientation::Vertical, -1).1)
                + 24
        } else {
            0
        };
        let was_suppressed = self.image_info.suppressed();
        self.image_info
            .allocate(self.canvas.width(), self.canvas.height() - chip_shelf);
        if was_suppressed != self.image_info.suppressed()
            && self.pages.visible_child_name().as_deref() == Some("editor")
        {
            self.update_status();
        }
    }
}

#[derive(Clone, Default)]
pub(super) struct LocalDraft {
    tab: Option<TabId>,
    pub(super) tool: &'static str,
    pub(super) rect: Option<[f64; 4]>,
    corners: Option<[[f64; 2]; 4]>,
    pub(super) points: Vec<[f64; 2]>,
    source: Option<[f64; 2]>,
    pub(super) cursor: Option<[f64; 2]>,
    guides: Vec<(bool, f64)>,
    selected_guide: Option<usize>,
    rulers: bool,
    diameter: f64,
    pub(super) numbers: Vec<(String, f64)>,
    pub(super) closed: bool,
    constrain: bool,
    from_center: bool,
    pins: Vec<[f64; 2]>,
    setting_source: bool,
    path_overflow: bool,
}

impl LocalDraft {
    fn path_point_limit(&self) -> usize {
        if self.tool == "freehand" {
            65536
        } else {
            128
        }
    }
    fn add_path_point(&mut self) -> bool {
        if self.points.len() >= self.path_point_limit() {
            return false;
        }
        let point = self.points.last().copied().unwrap_or([0., 0.]);
        self.points.push(point);
        true
    }
    pub(super) fn clear_selection_shape(&mut self) {
        if ["marquee", "freehand", "contiguous"].contains(&self.tool) {
            self.rect = None;
            self.points.clear();
            self.closed = false;
        }
    }
    fn explanation(&self, active_tool: &str) -> Option<&'static str> {
        if self.tool != active_tool && self.tool != "region" {
            return None;
        }
        if self.rect.is_none() && self.corners.is_none() && self.points.is_empty() {
            return None;
        }
        Some(match self.tool {
            "crop" | "rotate" | "transform" => "Geometry pending · Release to apply",
            "region" => "Zoom region · release to zoom",
            "marquee" | "freehand" | "contiguous" => {
                "Selection draft · Select applies · Esc cancels"
            }
            _ => "Local draft · pixel processing unavailable",
        })
    }
}

pub(super) fn widgets(root: &gtk::Widget) -> Vec<gtk::Widget> {
    let mut result = vec![root.clone()];
    let mut child = root.first_child();
    while let Some(w) = child {
        result.extend(widgets(&w));
        child = w.next_sibling();
    }
    result
}

fn has_mapped_popover(root: &gtk::Widget) -> bool {
    std::iter::successors(root.first_child(), gtk::Widget::next_sibling).any(|child| {
        child.is_mapped() && (child.is::<gtk::Popover>() || has_mapped_popover(&child))
    })
}

fn region_intersection(a: [f64; 2], b: [f64; 2], d: [u32; 2]) -> Option<[f64; 4]> {
    let x = a[0].min(b[0]).clamp(0., f64::from(d[0]));
    let y = a[1].min(b[1]).clamp(0., f64::from(d[1]));
    let right = a[0].max(b[0]).clamp(0., f64::from(d[0]));
    let bottom = a[1].max(b[1]).clamp(0., f64::from(d[1]));
    (right > x && bottom > y).then_some([x, y, right - x, bottom - y])
}

impl Workspace {
    pub(super) fn wipe_hit(&self, point: [f64; 2], position: f64) -> bool {
        if self.wipe_horizontal.get() {
            (point[1] - f64::from(self.canvas.height()) * position).abs() <= 16.
                && (point[0] - f64::from(self.canvas.width()) / 2.).abs() <= 16.
        } else {
            (point[0] - f64::from(self.canvas.width()) * position).abs() <= 16.
                && (point[1] - f64::from(self.canvas.height()) / 2.).abs() <= 16.
        }
    }
    fn install_comparison_grip(self: &Rc<Self>) {
        let grip = &self.comparison_grip;
        grip.set_widget_name("comparison-wipe-grip");
        grip.set_size_request(32, 32);
        grip.set_halign(gtk::Align::Start);
        grip.set_valign(gtk::Align::Start);
        grip.update_property(&[gtk::accessible::Property::Label("Comparison wipe grip")]);
        grip.set_tooltip_text(Some("Before: Opening / After: Current · arrows 1%, Shift 10%, Home/End, double-click resets"));
        let diamond = gtk::DrawingArea::new();
        diamond.set_content_width(16);
        diamond.set_content_height(16);
        diamond.set_draw_func(|_, cr, w, h| {
            let (w, h) = (f64::from(w), f64::from(h));
            cr.move_to(w / 2., 1.);
            cr.line_to(w - 1., h / 2.);
            cr.line_to(w / 2., h - 1.);
            cr.line_to(1., h / 2.);
            cr.close_path();
            cr.set_source_rgb(0.58, 0.75, 1.);
            let _ = cr.fill_preserve();
            dual_stroke(cr);
        });
        grip.set_child(Some(&diamond));
        for (chip, align) in [
            (&self.before_chip, gtk::Align::Start),
            (&self.after_chip, gtk::Align::End),
        ] {
            chip.set_widget_name(if align == gtk::Align::Start {
                "comparison-before-chip"
            } else {
                "comparison-after-chip"
            });
            chip.add_css_class("osd");
            chip.set_halign(align);
            chip.set_valign(gtk::Align::End);
            chip.set_margin_start(24);
            chip.set_margin_end(24);
            chip.set_margin_bottom(88);
            chip.set_height_request(24);
            chip.set_can_target(false);
        }
        let drag = gtk::GestureDrag::new();
        let grip_origin = Rc::new(Cell::new([0., 0.]));
        let origin = grip_origin.clone();
        let weak = Rc::downgrade(self);
        drag.connect_drag_begin(move |_, _, _| {
            if let Some(ui) = weak.upgrade() {
                let Some(point) = ui
                    .comparison_grip
                    .compute_point(&ui.canvas_overlay, &gtk::graphene::Point::zero())
                else {
                    return;
                };
                origin.set([f64::from(point.x()), f64::from(point.y())]);
                ui.drag_wipe_origin.set(ui.wipe.value() / 100.);
                ui.drag_active.set(true);
                ui.drag_wipe.set(true);
                ui.comparison_grip.grab_focus();
            }
        });
        let weak = Rc::downgrade(self);
        drag.connect_drag_update(move |_, x, y| {
            if let Some(ui) = weak.upgrade() {
                if !ui.drag_active.get() {
                    return;
                }
                let Some(point) = ui
                    .comparison_grip
                    .compute_point(&ui.canvas_overlay, &gtk::graphene::Point::zero())
                else {
                    return;
                };
                // Gesture offsets are local to the grip, which moves after
                // each update. Restore the stable overlay displacement.
                let x = x + f64::from(point.x()) - grip_origin.get()[0];
                let y = y + f64::from(point.y()) - grip_origin.get()[1];
                let delta = if ui.wipe_horizontal.get() {
                    y / f64::from(ui.canvas.height().max(1))
                } else {
                    x / f64::from(ui.canvas.width().max(1))
                };
                ui.wipe
                    .set_value((ui.drag_wipe_origin.get() + delta) * 100.);
            }
        });
        let weak = Rc::downgrade(self);
        drag.connect_drag_end(move |_, _, _| {
            if let Some(ui) = weak.upgrade() {
                ui.drag_active.set(false);
            }
        });
        let weak = Rc::downgrade(self);
        drag.connect_cancel(move |_, _| {
            if let Some(ui) = weak.upgrade() {
                ui.wipe.set_value(ui.drag_wipe_origin.get() * 100.);
                ui.drag_active.set(false);
            }
        });
        grip.add_controller(drag);
        let click = gtk::GestureClick::new();
        let weak = Rc::downgrade(self);
        click.connect_pressed(move |_, n, _, _| {
            if n == 2 {
                if let Some(ui) = weak.upgrade() {
                    ui.wipe.set_value(50.);
                }
            }
        });
        grip.add_controller(click);
        let keys = gtk::EventControllerKey::new();
        let weak = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, key, _, state| {
            let Some(ui) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            let step = if state.contains(gdk::ModifierType::SHIFT_MASK) {
                10.
            } else {
                1.
            };
            let value = match key {
                gdk::Key::Home => 0.,
                gdk::Key::End => 100.,
                gdk::Key::Left | gdk::Key::Up => ui.wipe.value() - step,
                gdk::Key::Right | gdk::Key::Down => ui.wipe.value() + step,
                _ => return glib::Propagation::Proceed,
            };
            ui.wipe.set_value(value);
            glib::Propagation::Stop
        });
        grip.add_controller(keys);
    }
    pub(super) fn update_comparison_overlay(&self) {
        let tabs = self.tabs.borrow();
        let Some(tab) = tabs.active().filter(|_| !self.viewer.get()) else {
            self.comparison_grip.set_visible(false);
            self.before_chip.set_visible(false);
            self.after_chip.set_visible(false);
            return;
        };
        let shown = tab.comparison == 2 && tab.before.is_some();
        self.comparison_grip.set_visible(shown);
        self.comparison_grip.set_tooltip_text(Some(&format!(
            "Opening / Current · {:.0}% · arrows 1%, Shift 10%, Home/End; right-click for orientation",
            tab.wipe * 100.
        )));
        self.comparison_grip
            .update_property(&[gtk::accessible::Property::Label(&format!(
                "Opening / Current wipe, {:.0} percent",
                tab.wipe * 100.
            ))]);
        self.before_chip
            .set_visible(tab.comparison != 0 || self.holding_before.get());
        self.after_chip.set_visible(tab.comparison == 2);
        self.before_chip.set_text(if tab.before.is_none() {
            "Before: Opening · unavailable"
        } else if tab.pending_since.is_some() {
            "Before: Opening · reference updating"
        } else {
            "Before: Opening"
        });
        self.after_chip.set_text(if tab.pending_since.is_some() {
            "After: Current · updating"
        } else {
            "After: Current"
        });
        let size = [
            f64::from(self.canvas.width()),
            f64::from(self.canvas.height()),
        ];
        let p = if self.wipe_horizontal.get() {
            [size[0] / 2., size[1] * tab.wipe]
        } else {
            [size[0] * tab.wipe, size[1] / 2.]
        };
        self.comparison_grip
            .set_margin_start((p[0] - 16.).clamp(0., (size[0] - 32.).max(0.)) as i32);
        self.comparison_grip
            .set_margin_top((p[1] - 16.).clamp(0., (size[1] - 32.).max(0.)) as i32);
    }
    pub(super) fn connect_instruments(self: &Rc<Self>) {
        let overlay = &self.draft_overlay;
        overlay.set_widget_name("canvas-draft-overlay");
        overlay.set_hexpand(true);
        overlay.set_vexpand(true);
        overlay.set_can_target(false);
        let weak = Rc::downgrade(self);
        overlay.set_draw_func(move |_, cr, _, _| {
            if let Some(ui) = weak.upgrade() {
                ui.draw_local(cr);
            }
        });
        let clicks = gtk::GestureClick::new();
        clicks.set_button(1);
        let weak = Rc::downgrade(self);
        clicks.connect_released(move |_, count, _, _| {
            if let Some(ui) = weak.upgrade() {
                if count == 2
                    && ui.active_tool.get() == "freehand"
                    && ui.tool_choice_index("freehand", "Path") == 1
                {
                    ui.local.borrow_mut().closed = true;
                    ui.select_local();
                }
            }
        });
        self.canvas.add_controller(clicks);
        let weak = Rc::downgrade(self);
        glib::timeout_add_local(Duration::from_millis(250), move || {
            let Some(ui) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            ui.selection_tick();
            glib::ControlFlow::Continue
        });
        // This overlay only draws. GTK still routes input to the canvas.
        self.canvas_overlay.add_overlay(overlay);
        self.install_comparison_grip();

        let click = gtk::GestureClick::new();
        let weak = Rc::downgrade(self);
        click.connect_pressed(move |_, n, x, y| {
            if n != 2 {
                return;
            }
            if let Some(ui) = weak.upgrade() {
                if ui.viewer.get() || ui.active_tool.get() != "navigate" {
                    return;
                }
                if let Some(i) = ui.guide_at([x, y]) {
                    ui.local.borrow_mut().selected_guide = Some(i);
                    ui.refresh_guide_list();
                    ui.show_guide_controls();
                    if let Some(spin) = ui.guide_position() {
                        spin.grab_focus();
                    }
                }
            }
        });
        self.canvas.add_controller(click);
        let weak = Rc::downgrade(self);
        self.window.connect_is_active_notify(move |window| {
            if !window.is_active() {
                if let Some(ui) = weak.upgrade() {
                    ui.temporary_pan.set(false);
                    ui.hold_before(false);
                    // X11 can deactivate the main surface while an attached
                    // popover holds focus. The editor still owns that input.
                    if !has_mapped_popover(window.upcast_ref()) {
                        ui.cancel_pending_numeric();
                        if ["crop", "rotate", "resize", "transform"].contains(&ui.active_tool.get())
                        {
                            ui.cancel_geometry_values(ui.active_tool.get());
                        } else {
                            ui.cancel_local();
                        }
                    }
                    if ui.drag_active.replace(false) && ui.drag_wipe.get() {
                        ui.wipe.set_value(ui.drag_wipe_origin.get() * 100.);
                    }
                }
            }
        });
    }

    pub(super) fn update_local_overlay(&self) {
        if self.local.borrow().tab != self.tabs.borrow().active {
            self.local.replace(LocalDraft {
                tab: self.tabs.borrow().active,
                tool: self.active_tool.get(),
                diameter: 40.,
                ..Default::default()
            });
            self.local_drag.set(None);
            self.local_before.take();
        }
        if self.stack.visible_child_name().as_deref() != Some("canvas") {
            return;
        }
        self.draft_overlay.queue_draw();
        let draft = self.local.borrow();
        if let Some(panel) = self.tool_pages.child_by_name(self.active_tool.get()) {
            let limit = draft.path_point_limit();
            let at_limit = draft.points.len() >= limit;
            let reason = format!("{limit} point limit reached. Remove a point to add another.");
            for widget in widgets(&panel) {
                match widget.widget_name().as_str() {
                    "draft-path-add" => {
                        widget.set_sensitive(!at_limit);
                        widget.set_tooltip_text(Some(if at_limit {
                            &reason
                        } else {
                            "Add another ordered point"
                        }));
                    }
                    "draft-path-limit" => {
                        widget
                            .downcast_ref::<gtk::Label>()
                            .unwrap()
                            .set_text(&reason);
                        widget.set_visible(at_limit);
                    }
                    _ => {}
                }
            }
        }
        let point = draft.cursor.or_else(|| draft.points.last().copied());
        if let Some(p) = point {
            let text = format!(
                "Document x {} y {} · local {}",
                numeric_text(p[0], 2),
                numeric_text(p[1], 2),
                draft.tool
            );
            self.coordinates.set_text(&text);
            self.canvas
                .update_property(&[gtk::accessible::Property::Description(&text)]);
        } else {
            self.coordinates.set_text("Document x — y —");
        }
    }

    fn image_point(&self, point: [f64; 2]) -> Option<[f64; 2]> {
        let tabs = self.tabs.borrow();
        let tab = tabs.active()?;
        Some(tab.view().image_point(
            point,
            tab.dimensions()?,
            [
                f64::from(self.canvas.width()),
                f64::from(self.canvas.height()),
            ],
            self.canvas.scale_factor(),
        ))
    }
    pub(super) fn start_local_tool(&self, id: &'static str) {
        self.cancel_local();
        self.local_handle.set(None);
        let mut draft = self.local.borrow_mut();
        let guides = draft.guides.clone();
        let rulers = draft.rulers;
        let pins = draft.pins.clone();
        let numbers = self
            .tool_pages
            .child_by_name(id)
            .map(|p| {
                widgets(&p)
                    .into_iter()
                    .filter_map(|w| w.downcast::<gtk::SpinButton>().ok())
                    .map(|s| (s.widget_name().to_string(), s.value()))
                    .collect()
            })
            .unwrap_or_default();
        *draft = LocalDraft {
            tab: self.tabs.borrow().active,
            tool: id,
            guides,
            rulers,
            diameter: 40.,
            numbers,
            pins,
            ..Default::default()
        };
        drop(draft);
        if [
            "crop",
            "rotate",
            "transform",
            "marquee",
            "sampler",
            "brush",
            "eraser",
            "gradient",
            "clone",
            "heal",
        ]
        .contains(&id)
        {
            self.read_local_numbers(id);
        }
        self.sync_local_numbers();
        self.update_local_overlay();
    }

    pub(super) fn clear_geometry_overlay(&self) {
        let mut draft = self.local.borrow_mut();
        draft.rect = None;
        draft.corners = None;
        draft.points.clear();
        self.local_handle.set(None);
        drop(draft);
        self.update_local_overlay();
    }

    pub(super) fn local_begin(&self, gesture: &gtk::GestureDrag, point: [f64; 2]) -> bool {
        if self.viewer.get() {
            return false;
        }
        let state = gesture.current_event_state();
        let region = state.contains(gdk::ModifierType::CONTROL_MASK)
            && !self.text_dirty.get()
            && self
                .tabs
                .borrow()
                .active()
                .and_then(|t| t.session.as_ref())
                .is_none_or(|s| !s.has_draft());
        if gesture.current_button() == 2 || self.temporary_pan.get() {
            return false;
        }
        let Some(mut p) = self.image_point(point) else {
            return false;
        };
        let tool = self.active_tool.get();
        if tool == "transform" && self.tool_choice_index(tool, "Transform") == 0 && !region {
            return false;
        }
        let hit_guide = if tool == "navigate" && !region {
            self.guide_at(point)
        } else {
            None
        };
        if ["crop", "rotate", "transform"].contains(&tool) && !region {
            p = self.snap_to_guides(p);
        }
        if tool == "crop" {
            if let Some(d) = self.tabs.borrow().active().and_then(|t| t.dimensions()) {
                p = [
                    p[0].clamp(0., f64::from(d[0])),
                    p[1].clamp(0., f64::from(d[1])),
                ];
            }
        }
        if tool == "navigate"
            && !region
            && hit_guide.is_none()
            && !(self.local.borrow().rulers && (point[0] < 20. || point[1] < 20.))
        {
            return false;
        }
        if !region
            && ![
                "navigate",
                "crop",
                "rotate",
                "transform",
                "marquee",
                "freehand",
                "contiguous",
                "brush",
                "eraser",
                "gradient",
                "clone",
                "heal",
                "sampler",
            ]
            .contains(&tool)
        {
            return false;
        }
        if !region && matches!(tool, "crop" | "rotate" | "transform") {
            self.stage_geometry();
            if tool == "transform" && self.local.borrow().corners.is_none() {
                self.read_local_numbers(tool);
            }
        }
        self.local_before.replace(Some(self.local.borrow().clone()));
        self.local_drag.set(Some(p));
        self.local_handle.set(None);
        let mut draft = self.local.borrow_mut();
        if draft.tab != self.tabs.borrow().active || draft.tool != tool {
            let guides = draft.guides.clone();
            let rulers = draft.rulers;
            *draft = LocalDraft {
                tab: self.tabs.borrow().active,
                tool,
                guides,
                rulers,
                diameter: 40.,
                ..Default::default()
            };
        }
        draft.cursor = Some(p);
        draft.constrain = state.contains(gdk::ModifierType::SHIFT_MASK);
        draft.from_center = state.contains(gdk::ModifierType::ALT_MASK) && tool == "marquee";
        draft.setting_source =
            (tool == "clone" || tool == "heal") && state.contains(gdk::ModifierType::ALT_MASK);
        if let Some(i) = hit_guide {
            draft.selected_guide = Some(i);
            self.local_handle.set(Some(8));
        } else if draft.rulers && tool == "navigate" && !region && draft.guides.len() < 128 {
            let horizontal = point[0] < 20.;
            draft.guides.push((horizontal, p[usize::from(horizontal)]));
            draft.selected_guide = Some(draft.guides.len() - 1);
            self.local_handle.set(Some(8));
        } else if draft.setting_source {
            draft.source = Some(p);
        } else if tool == "crop"
            || (tool == "transform" && self.tool_choice_index(tool, "Transform") == 1)
        {
            let handles = draft.rect.map(rect_handles).unwrap_or_default();
            let factor = self.tabs.borrow().active().map_or(1., |t| {
                t.view().factor(
                    t.dimensions().unwrap_or([1, 1]),
                    [
                        f64::from(self.canvas.width()),
                        f64::from(self.canvas.height()),
                    ],
                    self.canvas.scale_factor(),
                )
            });
            let target = if tool == "transform" {
                draft
                    .corners
                    .map(|corners| {
                        let mut p = corners.to_vec();
                        p.push(corner_center(corners));
                        p
                    })
                    .unwrap_or_default()
            } else {
                handles.to_vec()
            };
            let hit = target.iter().position(|h| {
                (h[0] - p[0]).abs() * factor <= 12. && (h[1] - p[1]).abs() * factor <= 12.
            });
            if region && hit.is_none() {
                draft.tool = "region";
                draft.points = vec![p, p];
                draft.rect = None;
                draft.corners = None;
            }
            self.local_handle.set(hit);
            if hit.is_none() && draft.tool != "region" {
                draft.rect = Some([p[0], p[1], 0., 0.]);
            }
        } else if tool == "freehand" {
            if self.tool_choice_index(tool, "Path") == 0 {
                draft.points.clear();
                draft.path_overflow = false;
            }
            draft.closed = false;
            draft.points.push(p);
        } else {
            draft.points = vec![p, p];
            if region {
                draft.tool = "region";
            }
        }
        drop(draft);
        self.update_local_overlay();
        true
    }

    pub(super) fn local_update(&self, point: [f64; 2]) {
        let Some(mut p) = self.image_point(point) else {
            return;
        };
        let Some(start) = self.local_drag.get() else {
            return;
        };
        if ["crop", "rotate", "transform"].contains(&self.local.borrow().tool) {
            p = self.snap_to_guides(p);
        }
        let mut draft = self.local.borrow_mut();
        if draft.tool == "crop" {
            if let Some(d) = self.tabs.borrow().active().and_then(|t| t.dimensions()) {
                p = [
                    p[0].clamp(0., f64::from(d[0])),
                    p[1].clamp(0., f64::from(d[1])),
                ];
            }
        }
        draft.cursor = Some(p);
        if draft.setting_source {
            draft.source = Some(p);
        } else if self.local_handle.get() == Some(8) {
            if let Some(i) = draft.selected_guide {
                let (horizontal, value) = &mut draft.guides[i];
                *value = p[usize::from(*horizontal)];
            }
        } else if draft.tool == "transform" {
            if let Some(handle) = self.local_handle.get() {
                if let Some(corners) = draft.corners.as_mut() {
                    if handle < 4 {
                        corners[handle] = p;
                    } else if let Some(original) =
                        self.local_before.borrow().as_ref().and_then(|d| d.corners)
                    {
                        *corners =
                            original.map(|c| [c[0] + p[0] - start[0], c[1] + p[1] - start[1]]);
                    }
                }
            } else {
                draft.corners = Some([[start[0], start[1]], [p[0], start[1]], p, [start[0], p[1]]]);
            }
        } else if ["crop", "marquee"].contains(&draft.tool) {
            if let Some(handle) = self.local_handle.get() {
                let old = self
                    .local_before
                    .borrow()
                    .as_ref()
                    .and_then(|d| d.rect)
                    .unwrap_or([start[0], start[1], 0., 0.]);
                let mut edges = [old[0], old[1], old[0] + old[2], old[1] + old[3]];
                if [0, 6, 7].contains(&handle) {
                    edges[0] = p[0];
                }
                if [0, 1, 2].contains(&handle) {
                    edges[1] = p[1];
                }
                if [2, 3, 4].contains(&handle) {
                    edges[2] = p[0];
                }
                if [4, 5, 6].contains(&handle) {
                    edges[3] = p[1];
                }
                draft.rect = Some([
                    edges[0].min(edges[2]),
                    edges[1].min(edges[3]),
                    (edges[2] - edges[0]).abs(),
                    (edges[3] - edges[1]).abs(),
                ]);
            } else {
                let mut delta = [p[0] - start[0], p[1] - start[1]];
                if draft.tool == "marquee"
                    && (draft.constrain || self.tool_choice_index("marquee", "Aspect") == 1)
                {
                    let ratio = self.tool_value("marquee", "Aspect ratio").max(0.000001);
                    delta[1] = delta[0].abs() / ratio * if delta[1] < 0. { -1. } else { 1. };
                }
                let a = if draft.from_center {
                    [start[0] - delta[0], start[1] - delta[1]]
                } else {
                    start
                };
                let b = [start[0] + delta[0], start[1] + delta[1]];
                draft.rect = Some([
                    a[0].min(b[0]),
                    a[1].min(b[1]),
                    (b[0] - a[0]).abs(),
                    (b[1] - a[1]).abs(),
                ]);
            }
            if draft.tool == "crop" {
                if let Some(r) = draft.rect.and_then(|r| self.crop_preview(r)) {
                    draft.rect = Some(r);
                }
            }
        } else if ["freehand", "brush", "eraser", "clone", "heal"].contains(&draft.tool) {
            // Capture a bounded owned path for Core selection preparation.
            if (draft.tool != "freehand" || self.tool_choice_index("freehand", "Path") == 0)
                && draft.points.len() < if draft.tool == "freehand" { 65536 } else { 128 }
            {
                draft.points.push(p);
            } else if draft.tool == "freehand" && draft.points.len() >= 65536 {
                draft.path_overflow = true;
            }
        } else if let Some(last) = draft.points.last_mut() {
            *last = p;
        }
        drop(draft);
        self.sync_local_numbers();
        self.update_local_overlay();
    }

    pub(super) fn local_end(self: &Rc<Self>) {
        let Some(start) = self.local_drag.take() else {
            return;
        };
        let draft = self.local.borrow().clone();
        if draft.path_overflow {
            self.message("Selection path exceeds 65,536 captured points. Existing selection is retained; draw a shorter path.");
            return;
        }
        if draft.tool == "freehand" && self.tool_choice_index("freehand", "Path") == 0 {
            self.local.borrow_mut().closed = true;
        }
        self.local_before.take();
        match draft.tool {
            "crop" | "rotate" | "transform" => self.finish_geometry_gesture(draft.tool, true),
            _ => {}
        }
        self.render_path_rows();
        self.refresh_guide_list();
        if ["marquee", "contiguous"].contains(&draft.tool)
            || draft.tool == "freehand" && self.tool_choice_index("freehand", "Path") == 0
        {
            self.select_local();
        }
        if draft.tool == "region" {
            if let Some(end) = draft.cursor {
                let factor = self.tabs.borrow().active().map_or(1., |t| {
                    t.view().factor(
                        t.dimensions().unwrap_or([1, 1]),
                        [
                            f64::from(self.canvas.width()),
                            f64::from(self.canvas.height()),
                        ],
                        self.canvas.scale_factor(),
                    )
                });
                if (end[0] - start[0]).abs() * factor >= 3.
                    && (end[1] - start[1]).abs() * factor >= 3.
                {
                    self.zoom_region(start, end);
                }
            }
            self.local.borrow_mut().points.clear();
            self.update_local_overlay();
        }
    }

    pub(super) fn cancel_local(&self) -> bool {
        if let Some(before) = self.local_before.take() {
            self.local.replace(before);
            self.local_drag.set(None);
            self.sync_local_numbers();
            self.update_local_overlay();
            true
        } else {
            false
        }
    }

    pub(super) fn local_motion(&self, point: [f64; 2]) {
        if let Some(p) = self.image_point(point) {
            self.local.borrow_mut().cursor = Some(p);
            self.update_local_overlay();
        }
    }

    fn zoom_region(self: &Rc<Self>, a: [f64; 2], b: [f64; 2]) {
        self.change_view(|view, d, size, scale| {
            if let Some(r) = region_intersection(a, b, d) {
                let factor = (size[0] / r[2]).min(size[1] / r[3]);
                view.fit = false;
                view.zoom = (factor * f64::from(scale)).clamp(0.01, 64.);
                let factor = view.zoom / f64::from(scale);
                view.pan = [
                    (f64::from(d[0]) / 2. - r[0] - r[2] / 2.) * factor,
                    (f64::from(d[1]) / 2. - r[1] - r[3] / 2.) * factor,
                ];
                view.epoch += 1;
            }
        });
    }

    pub(super) fn instrument_key(self: &Rc<Self>, key: gdk::Key, state: gdk::ModifierType) -> bool {
        if self.viewer.get() {
            return false;
        }
        if key == gdk::Key::Escape && self.cancel_selection() {
            return true;
        }
        if key == gdk::Key::Return && state.is_empty() && self.active_tool.get() == "freehand" {
            self.local.borrow_mut().closed = true;
            self.select_local();
            return true;
        }
        if key == gdk::Key::Return && ["crop", "rotate"].contains(&self.active_tool.get()) {
            if let Some(panel) = self.tool_pages.child_by_name(self.active_tool.get()) {
                let label = if self.active_tool.get() == "crop" {
                    "Apply crop"
                } else {
                    "Apply straighten"
                };
                if let Some(button) = widgets(&panel)
                    .into_iter()
                    .filter_map(|w| w.downcast::<gtk::Button>().ok())
                    .find(|b| b.label().as_deref() == Some(label) && b.is_sensitive())
                {
                    button.emit_clicked();
                    return true;
                }
            }
        }
        if key == gdk::Key::Escape {
            if self.cancel_local() {
                return true;
            }
            let mut draft = self.local.borrow_mut();
            if draft.rect.is_some() || draft.corners.is_some() || !draft.points.is_empty() {
                draft.rect = None;
                draft.corners = None;
                draft.points.clear();
                let values = draft.numbers.clone();
                drop(draft);
                self.geometry_initializing.set(true);
                for (name, value) in values {
                    if let Some(spin) = self.tool_spin(self.active_tool.get(), &name) {
                        spin.set_value(value);
                    }
                }
                self.geometry_initializing.set(false);
                self.update_geometry_actions();
                self.update_local_overlay();
                return true;
            }
        }
        let perspective = self.tool_choice_index("transform", "Transform") == 1;
        let navigate = self.active_tool.get() == "navigate";
        let mut draft = self.local.borrow_mut();
        if key == gdk::Key::Return && draft.tool == "freehand" {
            draft.closed = true;
        } else if key == gdk::Key::BackSpace && draft.tool == "freehand" {
            draft.points.pop();
            draft.closed = false;
        } else if key == gdk::Key::Delete && navigate && draft.selected_guide.is_some() {
            let i = draft.selected_guide.take().unwrap();
            draft.guides.remove(i);
        } else if key == gdk::Key::Tab
            && (draft.rect.is_some() || perspective && draft.corners.is_some())
        {
            let n = if draft.tool == "transform" { 5 } else { 8 };
            self.local_handle
                .set(Some((self.local_handle.get().unwrap_or(n - 1) + 1) % n));
        } else if matches!(
            key,
            gdk::Key::Left | gdk::Key::Right | gdk::Key::Up | gdk::Key::Down
        ) && (draft.rect.is_some()
            || perspective && draft.corners.is_some()
            || draft.cursor.is_some() && self.active_tool.get() == "sampler"
            || navigate && draft.selected_guide.is_some())
        {
            if matches!(draft.tool, "crop" | "rotate" | "transform") {
                self.stage_geometry();
            }
            let step = if state.contains(gdk::ModifierType::SHIFT_MASK) {
                10.
            } else if state.contains(gdk::ModifierType::ALT_MASK) {
                0.1
            } else {
                1.
            };
            let dx = if key == gdk::Key::Left {
                -step
            } else if key == gdk::Key::Right {
                step
            } else {
                0.
            };
            let dy = if key == gdk::Key::Up {
                -step
            } else if key == gdk::Key::Down {
                step
            } else {
                0.
            };
            if let Some(i) = draft.selected_guide.filter(|_| navigate) {
                let (horizontal, value) = &mut draft.guides[i];
                *value += if *horizontal { dy } else { dx };
            } else if let Some(corners) = &mut draft.corners {
                let handle = self.local_handle.get().unwrap_or(4);
                for (i, corner) in corners.iter_mut().enumerate() {
                    if handle == 4 || handle == i {
                        corner[0] += dx;
                        corner[1] += dy;
                    }
                }
            } else if let Some(rect) = &mut draft.rect {
                if let Some(handle) = self.local_handle.get().filter(|h| *h < 8) {
                    if [0, 6, 7].contains(&handle) {
                        rect[0] += dx;
                        rect[2] -= dx;
                    }
                    if [0, 1, 2].contains(&handle) {
                        rect[1] += dy;
                        rect[3] -= dy;
                    }
                    if [2, 3, 4].contains(&handle) {
                        rect[2] += dx;
                    }
                    if [4, 5, 6].contains(&handle) {
                        rect[3] += dy;
                    }
                    rect[2] = rect[2].max(1.);
                    rect[3] = rect[3].max(1.);
                } else {
                    rect[0] += dx;
                    rect[1] += dy;
                }
            } else if let Some(p) = &mut draft.cursor {
                p[0] += dx;
                p[1] += dy;
            }
        } else {
            return false;
        }
        drop(draft);
        self.sync_local_numbers();
        self.render_path_rows();
        self.refresh_guide_list();
        self.update_local_overlay();
        true
    }

    fn draw_local(&self, cr: &gtk::cairo::Context) {
        let tabs = self.tabs.borrow();
        let Some(tab) = tabs.active() else { return };
        let Some(d) = tab.dimensions() else { return };
        if self.stack.visible_child_name().as_deref() != Some("canvas") {
            return;
        }
        let size = [
            f64::from(self.canvas.width()),
            f64::from(self.canvas.height()),
        ];
        let view = tab.view();
        let rect = view.rect(d, size, self.canvas.scale_factor());
        let f = view.factor(d, size, self.canvas.scale_factor());
        let map = |p: [f64; 2]| [rect[0] + p[0] * f, rect[1] + p[1] * f];
        let draft = self.local.borrow();
        let _ = cr.save();
        cr.rectangle(0., 0., size[0], size[1]);
        cr.clip();
        cr.set_line_width(1.);
        cr.set_source_rgba(0.05, 0.06, 0.08, 0.95);
        if draft.rulers {
            cr.rectangle(0., 0., size[0], 20.);
            cr.rectangle(0., 0., 20., size[1]);
            let _ = cr.fill();
            cr.set_source_rgb(0.85, 0.85, 0.85);
            let step = 10f64.powf((70. / f).log10().ceil()).max(1.);
            for axis in 0..2 {
                let origin = rect[axis];
                let start = ((20. - origin) / f / step).floor() as i64;
                let end = ((size[axis] - origin) / f / step).ceil() as i64;
                for i in start..end.min(start + 100) {
                    let p = origin + i as f64 * step * f;
                    if axis == 0 {
                        cr.move_to(p, 19.);
                        cr.line_to(p, 14.);
                        cr.move_to(p + 2., 11.);
                    } else {
                        cr.move_to(19., p);
                        cr.line_to(14., p);
                        cr.move_to(1., p - 2.);
                    }
                    let _ = cr.show_text(&format!("{}", (i as f64 * step) as i64));
                }
            }
            let _ = cr.stroke();
        }
        if self.show_grid.get() {
            cr.set_source_rgba(0.75, 0.8, 0.85, 0.45);
            for i in 1..4 {
                let x = rect[0] + rect[2] * f64::from(i) / 4.;
                let y = rect[1] + rect[3] * f64::from(i) / 4.;
                cr.move_to(x, rect[1]);
                cr.line_to(x, rect[1] + rect[3]);
                cr.move_to(rect[0], y);
                cr.line_to(rect[0] + rect[2], y);
            }
            let _ = cr.stroke();
        }
        cr.set_source_rgb(0.5, 0.8, 1.);
        cr.set_dash(&[5., 3.], 0.);
        for (horizontal, position) in draft.guides.iter().filter(|_| self.show_guides.get()) {
            if *horizontal {
                let y = map([0., *position])[1];
                cr.move_to(0., y);
                cr.line_to(size[0], y);
            } else {
                let x = map([*position, 0.])[0];
                cr.move_to(x, 0.);
                cr.line_to(x, size[1]);
            }
        }
        let _ = cr.stroke();
        cr.set_dash(&[], 0.);
        for (i, p) in draft.pins.iter().enumerate() {
            let p = map(*p);
            crosshair(cr, p, 8.);
            cr.move_to(p[0] + 10., p[1] - 8.);
            let _ = cr.show_text(&format!("P{} · no sample data", i + 1));
        }
        if draft.tool == self.active_tool.get() || draft.tool == "region" {
            if let Some(corners) = draft.corners {
                let p = map(corners[0]);
                cr.move_to(p[0], p[1]);
                for corner in corners.iter().skip(1) {
                    let p = map(*corner);
                    cr.line_to(p[0], p[1]);
                }
                cr.close_path();
                dual_stroke(cr);
                if self.tool_choice_index("transform", "Transform") == 1 {
                    for p in corners.into_iter().chain([corner_center(corners)]) {
                        let p = map(p);
                        cr.rectangle(p[0] - 6., p[1] - 6., 12., 12.);
                        dual_stroke(cr);
                    }
                }
            }
            if let Some(r) = draft.rect {
                let r = if draft.tool == "crop" {
                    self.crop_preview(r).unwrap_or(r)
                } else {
                    r
                };
                let a = map([r[0], r[1]]);
                let b = map([r[0] + r[2], r[1] + r[3]]);
                if draft.tool == "crop" {
                    cr.set_source_rgba(0., 0., 0., 0.6);
                    cr.set_fill_rule(gtk::cairo::FillRule::EvenOdd);
                    cr.rectangle(0., 0., size[0], size[1]);
                    cr.rectangle(a[0], a[1], b[0] - a[0], b[1] - a[1]);
                    let _ = cr.fill();
                    cr.set_fill_rule(gtk::cairo::FillRule::Winding);
                }
                if draft.tool == "marquee"
                    && self.tool_choice_index("marquee", "Shape") == 1
                    && r[2] > 0.
                    && r[3] > 0.
                {
                    let _ = cr.save();
                    cr.translate((a[0] + b[0]) / 2., (a[1] + b[1]) / 2.);
                    cr.scale((b[0] - a[0]) / 2., (b[1] - a[1]) / 2.);
                    cr.arc(0., 0., 1., 0., std::f64::consts::TAU);
                    let _ = cr.restore();
                } else {
                    cr.rectangle(a[0], a[1], b[0] - a[0], b[1] - a[1]);
                }
                dual_stroke(cr);
                if draft.tool == "crop" && self.tool_choice_index("crop", "Crop guides") != 2 {
                    cr.set_source_rgba(1., 1., 1., 0.65);
                    let divisions = if self.tool_choice_index("crop", "Crop guides") == 1 {
                        [0.382, 0.618]
                    } else {
                        [1. / 3., 2. / 3.]
                    };
                    for v in divisions {
                        cr.move_to(a[0] + (b[0] - a[0]) * v, a[1]);
                        cr.line_to(a[0] + (b[0] - a[0]) * v, b[1]);
                        cr.move_to(a[0], a[1] + (b[1] - a[1]) * v);
                        cr.line_to(b[0], a[1] + (b[1] - a[1]) * v);
                    }
                    let _ = cr.stroke();
                }
                for (i, p) in rect_handles(r).iter().enumerate() {
                    let p = map(*p);
                    cr.rectangle(p[0] - 6., p[1] - 6., 12., 12.);
                    cr.set_source_rgb(
                        if self.local_handle.get() == Some(i) {
                            0.5
                        } else {
                            1.
                        },
                        0.8,
                        1.,
                    );
                    let _ = cr.fill_preserve();
                    cr.set_source_rgb(0., 0., 0.);
                    let _ = cr.stroke();
                }
            }
            if let Some(first) = draft.points.first() {
                let first = map(*first);
                cr.move_to(first[0], first[1]);
                for point in draft.points.iter().skip(1) {
                    let p = map(*point);
                    cr.line_to(p[0], p[1]);
                }
                if draft.closed {
                    cr.close_path();
                }
                if draft.tool == "region" && draft.points.len() > 1 {
                    let p = map(*draft.points.last().unwrap());
                    cr.new_path();
                    cr.rectangle(first[0], first[1], p[0] - first[0], p[1] - first[1]);
                }
                dual_stroke(cr);
            }
            if let Some(p) = draft.source {
                crosshair(cr, map(p), 10.);
            }
        }
        if let Some(p) = draft.cursor {
            let p = map(p);
            if ["brush", "eraser", "clone", "heal"].contains(&self.active_tool.get()) {
                cr.arc(
                    p[0],
                    p[1],
                    draft.diameter.max(1.) * f / 2.,
                    0.,
                    std::f64::consts::TAU,
                );
                dual_stroke(cr);
            }
            if self.active_tool.get() != "navigate" {
                crosshair(cr, p, 6.);
            }
        }
        if let Some(explanation) = draft.explanation(self.active_tool.get()) {
            cr.set_source_rgba(0., 0., 0., 0.85);
            cr.rectangle(24., size[1] - 28., 310., 24.);
            let _ = cr.fill();
            cr.set_source_rgb(1., 1., 1.);
            cr.move_to(30., size[1] - 11.);
            let _ = cr.show_text(explanation);
        }
        let _ = cr.restore();
    }

    pub(super) fn tool_spin(&self, id: &str, name: &str) -> Option<gtk::SpinButton> {
        widgets(&self.tool_pages.child_by_name(id)?)
            .into_iter()
            .find(|w| w.widget_name() == name)?
            .downcast()
            .ok()
    }
    pub(super) fn tool_choice_index(&self, id: &str, label: &str) -> u32 {
        self.tool_pages
            .child_by_name(id)
            .and_then(|p| {
                widgets(&p).into_iter().find_map(|w| {
                    w.downcast::<gtk::DropDown>()
                        .ok()
                        .filter(|d| d.tooltip_text().as_deref() == Some(label))
                })
            })
            .map_or(0, |d| d.selected())
    }
    fn snap_to_guides(&self, mut point: [f64; 2]) -> [f64; 2] {
        if !self.snap_guides.get() || !self.show_guides.get() {
            return point;
        }
        let tabs = self.tabs.borrow();
        let Some(tab) = tabs.active() else {
            return point;
        };
        let Some(dimensions) = tab.dimensions() else {
            return point;
        };
        let threshold = 6.
            / tab.view().factor(
                dimensions,
                [
                    f64::from(self.canvas.width()),
                    f64::from(self.canvas.height()),
                ],
                self.canvas.scale_factor(),
            );
        let draft = self.local.borrow();
        for (axis, coordinate) in point.iter_mut().enumerate() {
            if let Some(nearest) = draft
                .guides
                .iter()
                .filter(|(horizontal, _)| usize::from(*horizontal) == axis)
                .map(|(_, position)| *position)
                .filter(|position| (*position - *coordinate).abs() <= threshold)
                .min_by(|a, b| (a - *coordinate).abs().total_cmp(&(b - *coordinate).abs()))
            {
                *coordinate = nearest;
            }
        }
        point
    }

    fn guide_at(&self, point: [f64; 2]) -> Option<usize> {
        if !self.show_guides.get() {
            return None;
        }
        let p = self.image_point(point)?;
        let tabs = self.tabs.borrow();
        let tab = tabs.active()?;
        let factor = tab.view().factor(
            tab.dimensions()?,
            [
                f64::from(self.canvas.width()),
                f64::from(self.canvas.height()),
            ],
            self.canvas.scale_factor(),
        );
        self.local
            .borrow()
            .guides
            .iter()
            .position(|(h, value)| (p[usize::from(*h)] - value).abs() * factor <= 4.)
    }
    fn crop_preview(&self, r: [f64; 4]) -> Option<[f64; 4]> {
        let tabs = self.tabs.borrow();
        let session = tabs.active()?.session.as_ref()?;
        let canvas = session.snapshot().state.canvas().clone();
        let ratio = match self.tool_choice_index("crop", "Aspect") {
            0 => None,
            1 => Some(f64::from(canvas.width) / f64::from(canvas.height)),
            2 => Some(1.),
            3 => Some(1.5),
            4 => Some(4. / 3.),
            5 => Some(16. / 9.),
            _ => Some(self.tool_value("crop", "Custom aspect")),
        };
        let swapped = self.tool_pages.child_by_name("crop").is_some_and(|p| {
            widgets(&p)
                .into_iter()
                .filter_map(|w| w.downcast::<gtk::CheckButton>().ok())
                .any(|c| c.label().as_deref() == Some("Swap orientation") && c.is_active())
        });
        let ratio = ratio.map(|r| if swapped { 1. / r } else { r });
        match CanvasEdit::crop_rect(&canvas, [r[0], r[1], r[0] + r[2], r[1] + r[3]], ratio).ok()? {
            CanvasEdit::CropAt { canvas, x, y } => Some([
                f64::from(x),
                f64::from(y),
                f64::from(canvas.width),
                f64::from(canvas.height),
            ]),
            _ => None,
        }
    }
    pub(super) fn path_rows(self: &Rc<Self>, panel: &gtk::Box, id: &'static str, label: &str) {
        let expander = gtk::Expander::builder().label(label).build();
        let rows = gtk::Box::new(gtk::Orientation::Vertical, 4);
        let page = tools::number(&rows, "Point page (128 per page)", 1., 512., 1., 1.);
        page.set_widget_name("draft-path-page");
        let weak = Rc::downgrade(self);
        page.connect_value_changed(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.render_path_rows();
            }
        });
        let points = gtk::Box::new(gtk::Orientation::Vertical, 4);
        points.set_widget_name("draft-path-points");
        rows.append(&points);
        let add = gtk::Button::with_label("Add point");
        add.set_widget_name("draft-path-add");
        rows.append(&add);
        let limit_status = body("");
        limit_status.set_widget_name("draft-path-limit");
        limit_status.set_visible(false);
        rows.append(&limit_status);
        let weak = Rc::downgrade(self);
        add.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                if ui.active_tool.get() != id {
                    return;
                }
                let mut draft = ui.local.borrow_mut();
                if !draft.add_path_point() {
                    let limit = draft.path_point_limit();
                    drop(draft);
                    ui.message(&format!(
                        "{limit} point limit reached. Remove a point to add another."
                    ));
                    ui.render_path_rows();
                    return;
                }
                drop(draft);
                ui.render_path_rows();
                ui.update_local_overlay();
            }
        });
        expander.set_child(Some(&rows));
        let weak = Rc::downgrade(self);
        expander.connect_expanded_notify(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.render_path_rows();
                ui.update_local_overlay();
            }
        });
        panel.append(&expander);
    }
    fn render_path_rows(self: &Rc<Self>) {
        let id = self.active_tool.get();
        let Some(panel) = self.tool_pages.child_by_name(id) else {
            return;
        };
        let Some(rows) = widgets(&panel)
            .into_iter()
            .find(|w| w.widget_name() == "draft-path-points")
            .and_then(|w| w.downcast::<gtk::Box>().ok())
        else {
            return;
        };
        clear_box(&rows);
        let points = self.local.borrow().points.clone();
        // Pointer feedback is capped separately; the native list stays bounded.
        let page = widgets(&panel)
            .into_iter()
            .find(|w| w.widget_name() == "draft-path-page")
            .and_then(|w| w.downcast::<gtk::SpinButton>().ok())
            .map_or(0, |s| s.value_as_int().saturating_sub(1) as usize);
        for (i, point) in points.iter().enumerate().skip(page * 128).take(128) {
            let row = gtk::Box::new(gtk::Orientation::Vertical, 4);
            row.append(&body(&format!("Local point {} · document px", i + 1)));
            for (axis, label) in ["Point x", "Point y"].into_iter().enumerate() {
                let spin = tools::number(&row, label, -1e7, 1e7, point[axis], 0.1);
                let weak = Rc::downgrade(self);
                spin.connect_value_changed(move |spin| {
                    if let Some(ui) = weak.upgrade() {
                        if ui.active_tool.get() != id {
                            return;
                        }
                        if let Some(point) = ui.local.borrow_mut().points.get_mut(i) {
                            point[axis] = spin.value();
                        }
                        ui.sync_local_numbers();
                        ui.update_local_overlay();
                    }
                });
            }
            let remove = gtk::Button::with_label("Remove point");
            row.append(&remove);
            let weak = Rc::downgrade(self);
            remove.connect_clicked(move |_| {
                if let Some(ui) = weak.upgrade() {
                    if ui.active_tool.get() != id {
                        return;
                    }
                    let mut draft = ui.local.borrow_mut();
                    if i < draft.points.len() {
                        draft.points.remove(i);
                    }
                    drop(draft);
                    ui.render_path_rows();
                    ui.update_local_overlay();
                }
            });
            rows.append(&row);
        }
    }
    pub(super) fn tool_value(&self, id: &str, name: &str) -> f64 {
        self.tool_spin(id, name).map_or(0., |s| s.value())
    }
    pub(super) fn connect_local_numbers(self: &Rc<Self>, panel: &gtk::Box, id: &'static str) {
        for dropdown in widgets(panel.upcast_ref())
            .into_iter()
            .filter_map(|w| w.downcast::<gtk::DropDown>().ok())
        {
            let weak = Rc::downgrade(self);
            dropdown.connect_selected_notify(move |_| {
                if let Some(ui) = weak.upgrade() {
                    ui.update_local_overlay();
                }
            });
        }
        for spin in widgets(panel.upcast_ref())
            .into_iter()
            .filter_map(|w| w.downcast::<gtk::SpinButton>().ok())
        {
            let weak = Rc::downgrade(self);
            spin.connect_value_changed(move |spin| {
                if let Some(ui) = weak.upgrade() {
                    if ui.geometry_initializing.get() || ui.active_tool.get() != id {
                        return;
                    }
                    if id == "transform" {
                        ui.transform_numbers(&spin.widget_name());
                    } else {
                        if id == "marquee" && ui.tool_choice_index(id, "Aspect") == 1 {
                            ui.geometry_initializing.set(true);
                            let ratio = ui.tool_value(id, "Aspect ratio").max(0.000001);
                            if spin.widget_name() == "Selection height" {
                                if let Some(width) = ui.tool_spin(id, "Selection width") {
                                    width.set_value(spin.value() * ratio);
                                }
                            } else if let Some(height) = ui.tool_spin(id, "Selection height") {
                                height.set_value(ui.tool_value(id, "Selection width") / ratio);
                            }
                            ui.geometry_initializing.set(false);
                        }
                        ui.read_local_numbers(id);
                    }
                }
            });
        }
        if [
            "crop",
            "rotate",
            "transform",
            "brush",
            "eraser",
            "gradient",
            "clone",
            "heal",
            "sampler",
        ]
        .contains(&id)
        {
            panel.append(&body("Canvas marks are local drafts. Escape cancels; numeric fields share document coordinates. No image data is synthesized."));
        }
    }
    fn transform_numbers(&self, changed: &str) {
        let id = "transform";
        if self.tool_choice_index(id, "Transform") == 1
            && ["Center x", "Center y"].contains(&changed)
        {
            let mut draft = self.local.borrow_mut();
            if let Some(corners) = draft.corners.as_mut() {
                let old = corner_center(*corners);
                let delta = [
                    self.tool_value(id, "Center x") - old[0],
                    self.tool_value(id, "Center y") - old[1],
                ];
                for p in corners {
                    p[0] += delta[0];
                    p[1] += delta[1];
                }
            }
            drop(draft);
            self.sync_local_numbers();
            self.update_local_overlay();
        } else {
            self.read_local_numbers(id);
            if self.tool_choice_index(id, "Transform") == 1 {
                self.sync_local_numbers();
            }
        }
    }
    pub(super) fn read_local_numbers(&self, id: &'static str) {
        let mut draft = self.local.borrow_mut();
        draft.tab = self.tabs.borrow().active;
        draft.tool = id;
        let v = |name| self.tool_value(id, name);
        if id == "crop" {
            draft.rect = Some([
                v("X (px)"),
                v("Y (px)"),
                v("geometry-width"),
                v("geometry-height"),
            ]);
        } else if id == "transform" {
            draft.rect = None;
            draft.corners =
                if self.tool_choice_index(id, "Transform") == 0 {
                    self.tabs
                        .borrow()
                        .active()
                        .and_then(|t| t.dimensions())
                        .and_then(|size| {
                            let homography = self.transform_delta(size).ok()?;
                            let m = homography.matrix();
                            let [w, h] = size.map(f64::from);
                            Some([[0., 0.], [w, 0.], [w, h], [0., h]].map(|[x, y]| {
                                [m[0] * x + m[1] * y + m[2], m[3] * x + m[4] * y + m[5]]
                            }))
                        })
                } else {
                    Some([
                        [v("Top left x"), v("Top left y")],
                        [v("Top right x"), v("Top right y")],
                        [v("Bottom right x"), v("Bottom right y")],
                        [v("Bottom left x"), v("Bottom left y")],
                    ])
                };
        } else if id == "rotate" {
            if let Some(d) = self.tabs.borrow().active().and_then(|t| t.dimensions()) {
                let (sin, cos) = v("Angle (degrees)").to_radians().sin_cos();
                let center = [f64::from(d[0]) / 2., f64::from(d[1]) / 2.];
                let radius = f64::from(d[0]) / 3.;
                draft.points = vec![
                    [center[0] - radius * cos, center[1] - radius * sin],
                    [center[0] + radius * cos, center[1] + radius * sin],
                ];
            }
        } else if id == "marquee" {
            draft.rect = Some([
                v("Selection x / seed x"),
                v("Selection y / seed y"),
                v("Selection width"),
                v("Selection height"),
            ]);
        } else if id == "contiguous" {
            draft.cursor = Some([v("Selection x / seed x"), v("Selection y / seed y")]);
        } else if id == "sampler" {
            draft.cursor = Some([v("Sample x (document px)"), v("Sample y (document px)")]);
        } else if id == "clone" || id == "heal" {
            draft.source = Some([v("Source x (px)"), v("Source y (px)")]);
        } else if ["gradient", "brush", "eraser", "clone", "heal"].contains(&id) {
            draft.points = vec![[v("Start x"), v("Start y")], [v("End x"), v("End y")]];
        }
        if ["brush", "eraser", "clone", "heal"].contains(&id) {
            draft.diameter = v("Diameter (document px)");
            draft.points = vec![[v("Start x"), v("Start y")], [v("End x"), v("End y")]];
        }
        drop(draft);
        self.update_local_overlay();
    }
    fn sync_local_numbers(&self) {
        let draft = self.local.borrow().clone();
        let id = self.active_tool.get();
        self.geometry_initializing.set(true);
        let set = |name, value| {
            if let Some(spin) = self.tool_spin(id, name) {
                spin.set_value(value);
            }
        };
        if let Some(corners) = draft
            .corners
            .filter(|_| self.tool_choice_index(id, "Transform") == 1)
        {
            for (names, p) in [
                ["Top left x", "Top left y"],
                ["Top right x", "Top right y"],
                ["Bottom right x", "Bottom right y"],
                ["Bottom left x", "Bottom left y"],
            ]
            .into_iter()
            .zip(corners)
            {
                set(names[0], p[0]);
                set(names[1], p[1]);
            }
            let c = corner_center(corners);
            set("Center x", c[0]);
            set("Center y", c[1]);
        }
        if let Some(r) = draft.rect {
            let names = if id == "crop" {
                ["X (px)", "Y (px)", "geometry-width", "geometry-height"]
            } else {
                [
                    "Selection x / seed x",
                    "Selection y / seed y",
                    "Selection width",
                    "Selection height",
                ]
            };
            for (name, value) in names.into_iter().zip(r) {
                set(name, value);
            }
        }
        if id == "contiguous" {
            if let Some(p) = draft.cursor {
                set("Selection x / seed x", p[0]);
                set("Selection y / seed y", p[1]);
            }
        }
        if id == "sampler" {
            if let Some(p) = draft.cursor {
                set("Sample x (document px)", p[0]);
                set("Sample y (document px)", p[1]);
            }
        }
        if let Some(p) = draft.source {
            set("Source x (px)", p[0]);
            set("Source y (px)", p[1]);
        }
        if draft.points.len() >= 2 {
            let a = draft.points[0];
            let b = *draft.points.last().unwrap();
            for (name, value) in ["Start x", "Start y", "End x", "End y"]
                .into_iter()
                .zip([a[0], a[1], b[0], b[1]])
            {
                set(name, value);
            }
            if id == "rotate" {
                set(
                    "Angle (degrees)",
                    (b[1] - a[1]).atan2(b[0] - a[0]).to_degrees(),
                );
            }
        }
        self.geometry_initializing.set(false);
        self.update_geometry_actions();
    }

    pub(super) fn show_guide_controls(self: &Rc<Self>) {
        self.ensure_guides_popover();
        self.image_guides.popup();
    }

    pub(super) fn navigation_instruments(self: &Rc<Self>, panel: &gtk::Box) {
        let guides = gtk::Expander::builder()
            .label("Guides")
            .expanded(true)
            .build();
        guides.set_widget_name("session-guides-details");
        let fields = gtk::Box::new(gtk::Orientation::Vertical, 6);
        guides.set_child(Some(&fields));
        panel.append(&guides);
        let panel = &fields;
        let orientation = tools::choice(panel, "Guide orientation", &["Vertical", "Horizontal"]);
        let position = tools::number(panel, "Guide position (document px)", 0., 131072., 0., 1.);
        for (label, setting) in [
            ("Grid", &self.show_grid),
            ("Guides", &self.show_guides),
            ("Snap to guides", &self.snap_guides),
        ] {
            let toggle = tools::check(panel, label, setting.get());
            let weak = Rc::downgrade(self);
            toggle.connect_toggled(move |toggle| {
                if let Some(ui) = weak.upgrade() {
                    let setting = match label {
                        "Grid" => &ui.show_grid,
                        "Guides" => &ui.show_guides,
                        _ => &ui.snap_guides,
                    };
                    setting.set(toggle.is_active());
                    ui.update_local_overlay();
                }
            });
        }
        let rulers = tools::check(panel, "Session rulers / guides", false);
        let weak = Rc::downgrade(self);
        rulers.connect_toggled(move |c| {
            if let Some(ui) = weak.upgrade() {
                ui.local.borrow_mut().rulers = c.is_active();
                ui.update_local_overlay();
            }
        });
        let list = gtk::DropDown::from_strings(&["No session guides"]);
        list.set_widget_name("session-guides");
        panel.append(&list);
        let weak = Rc::downgrade(self);
        let selected_orientation = orientation.downgrade();
        list.connect_selected_notify(move |d| {
            if let Some(ui) = weak.upgrade() {
                let guide = ui.local.borrow().guides.get(d.selected() as usize).copied();
                ui.local.borrow_mut().selected_guide = guide.map(|_| d.selected() as usize);
                if let Some((horizontal, value)) = guide {
                    if let Some(spin) = ui.guide_position() {
                        spin.set_value(value);
                    }
                    if let Some(orientation) = selected_orientation.upgrade() {
                        orientation.set_selected(u32::from(horizontal));
                    }
                }
            }
        });
        for label in [
            "Add guide",
            "Update selected guide",
            "Remove selected guide",
        ] {
            let button = gtk::Button::with_label(label);
            panel.append(&button);
            let weak = Rc::downgrade(self);
            let list = list.downgrade();
            let position = position.downgrade();
            let orientation = orientation.downgrade();
            button.connect_clicked(move |_| {
                if let (Some(ui), Some(list), Some(position), Some(orientation)) = (
                    weak.upgrade(),
                    list.upgrade(),
                    position.upgrade(),
                    orientation.upgrade(),
                ) {
                    position.update();
                    if position.has_css_class("error") && label != "Remove selected guide" {
                        return;
                    }
                    let horizontal = orientation.selected() == 1;
                    let value = position.value();
                    let mut draft = ui.local.borrow_mut();
                    let selected = list.selected() as usize;
                    match label {
                        "Add guide" if draft.guides.len() < 128 => {
                            draft.guides.push((horizontal, value));
                            draft.selected_guide = Some(draft.guides.len() - 1);
                        }
                        "Update selected guide" if selected < draft.guides.len() => {
                            draft.guides[selected] = (horizontal, value);
                            draft.selected_guide = Some(selected);
                        }
                        "Remove selected guide" if selected < draft.guides.len() => {
                            draft.guides.remove(selected);
                            draft.selected_guide = None;
                        }
                        _ => {}
                    }
                    drop(draft);
                    ui.refresh_guide_list();
                    ui.update_local_overlay();
                }
            });
        }
        tools::unavailable(
            panel,
            "Store guides in document",
            "The document contract has no guide fields. Guides are session-only and are not saved or undoable.",
        );
    }

    fn guide_position(&self) -> Option<gtk::SpinButton> {
        widgets(&self.image_guides.popover()?.child()?)
            .into_iter()
            .find(|w| w.widget_name() == "Guide position (document px)")?
            .downcast()
            .ok()
    }

    pub(super) fn refresh_guide_list(&self) {
        let Some(panel) = self.image_guides.popover().and_then(|p| p.child()) else {
            return;
        };
        let Some(list) = widgets(&panel)
            .into_iter()
            .find(|w| w.widget_name() == "session-guides")
            .and_then(|w| w.downcast::<gtk::DropDown>().ok())
        else {
            return;
        };
        let draft = self.local.borrow();
        let labels = draft
            .guides
            .iter()
            .enumerate()
            .map(|(i, (h, p))| {
                format!(
                    "Guide {} · {} {} px",
                    i + 1,
                    if *h { "Y" } else { "X" },
                    numeric_text(*p, 2)
                )
            })
            .collect::<Vec<_>>();
        let selected = draft.selected_guide;
        drop(draft);
        list.set_model(Some(&gtk::StringList::new(
            &labels.iter().map(String::as_str).collect::<Vec<_>>(),
        )));
        list.set_selected(selected.map_or(gtk::INVALID_LIST_POSITION, |i| i as u32));
        self.local.borrow_mut().selected_guide = selected;
    }
    pub(super) fn sampler_markers(self: &Rc<Self>, panel: &gtk::Box) {
        let list = gtk::DropDown::from_strings(&[]);
        list.set_widget_name("sampler-coordinate-markers");
        list.update_property(&[gtk::accessible::Property::Label(
            "Local coordinate markers; colour data unavailable",
        )]);
        panel.append(&list);
        for label in ["Pin coordinate marker", "Remove coordinate marker"] {
            let button = gtk::Button::with_label(label);
            panel.append(&button);
            let weak = Rc::downgrade(self);
            let list = list.clone();
            button.connect_clicked(move |_| {
                if let Some(ui) = weak.upgrade() {
                    let mut draft = ui.local.borrow_mut();
                    if label == "Pin coordinate marker" && draft.pins.len() < 32 {
                        if let Some(p) = draft.cursor {
                            draft.pins.push(p);
                        }
                    } else if label == "Remove coordinate marker" {
                        let i = list.selected() as usize;
                        if i < draft.pins.len() {
                            draft.pins.remove(i);
                        }
                    }
                    let labels = draft
                        .pins
                        .iter()
                        .enumerate()
                        .map(|(i, p)| {
                            format!(
                                "P{} · x {} y {} · no colour data",
                                i + 1,
                                numeric_text(p[0], 2),
                                numeric_text(p[1], 2)
                            )
                        })
                        .collect::<Vec<_>>();
                    drop(draft);
                    list.set_model(Some(&gtk::StringList::new(
                        &labels.iter().map(String::as_str).collect::<Vec<_>>(),
                    )));
                    ui.update_local_overlay();
                }
            });
        }
    }

    pub(super) fn comparison_controls(self: &Rc<Self>) {
        let toggle = gtk::ToggleButton::with_label("Before / after");
        toggle.set_widget_name("comparison-toggle");
        toggle.set_action_name(Some("win.wipe"));
        toggle.set_tooltip_text(Some(
            "Opening / Current · drag the on-image handle; right-click it for orientation",
        ));
        self.options.append(&toggle);
        let popover = gtk::Popover::new();
        let orientation = gtk::DropDown::from_strings(&["Vertical wipe", "Horizontal wipe"]);
        orientation.set_widget_name("wipe-orientation");
        orientation.set_focusable(true);
        orientation.update_property(&[gtk::accessible::Property::Label(
            "Comparison wipe orientation",
        )]);
        let weak = Rc::downgrade(self);
        orientation.connect_selected_notify(move |d| {
            if let Some(ui) = weak.upgrade() {
                ui.wipe_horizontal.set(d.selected() == 1);
                ui.canvas.set_wipe_horizontal(d.selected() == 1);
                ui.update_comparison_overlay();
            }
        });
        popover.set_child(Some(&orientation));
        popover.set_parent(&self.comparison_grip);
        let popup = popover.downgrade();
        self.comparison_grip.connect_destroy(move |_| {
            if let Some(popup) = popup.upgrade() {
                popup.unparent();
            }
        });
        let click = gtk::GestureClick::new();
        click.set_button(3);
        let popup = popover.clone();
        click.connect_pressed(move |_, _, _, _| popup.popup());
        self.comparison_grip.add_controller(click);
        let keys = gtk::EventControllerKey::new();
        keys.connect_key_pressed(move |_, key, _, state| {
            if key == gdk::Key::Menu
                || (key == gdk::Key::F10 && state.contains(gdk::ModifierType::SHIFT_MASK))
            {
                popover.popup();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        self.comparison_grip.add_controller(keys);
    }
}
fn rect_handles(r: [f64; 4]) -> [[f64; 2]; 8] {
    let [x, y, w, h] = r;
    [
        [x, y],
        [x + w / 2., y],
        [x + w, y],
        [x + w, y + h / 2.],
        [x + w, y + h],
        [x + w / 2., y + h],
        [x, y + h],
        [x, y + h / 2.],
    ]
}
fn corner_center(corners: [[f64; 2]; 4]) -> [f64; 2] {
    [
        corners.iter().map(|p| p[0]).sum::<f64>() / 4.,
        corners.iter().map(|p| p[1]).sum::<f64>() / 4.,
    ]
}
fn dual_stroke(cr: &gtk::cairo::Context) {
    cr.set_line_width(3.);
    cr.set_source_rgb(0., 0., 0.);
    let _ = cr.stroke_preserve();
    cr.set_line_width(1.);
    cr.set_source_rgb(1., 1., 1.);
    let _ = cr.stroke();
}
fn crosshair(cr: &gtk::cairo::Context, p: [f64; 2], radius: f64) {
    cr.move_to(p[0] - radius, p[1]);
    cr.line_to(p[0] + radius, p[1]);
    cr.move_to(p[0], p[1] - radius);
    cr.line_to(p[0], p[1] + radius);
    dual_stroke(cr);
}

#[cfg(test)]
mod tests {
    #[test]
    fn whole_image_readout_identity_ignores_view_but_not_content() {
        let mut identity = FrameIdentity {
            tab: 1,
            serial: 1,
            document: DocumentId::new(),
            revision: Revision(1),
            state: StateId(ContentHash([1; 32])),
            preview: None,
            view: 0,
            colour: ContentHash([0; 32]),
            region: crate::view::RenderRegion::full([64, 64]),
        };
        let key = ReadoutKey::from(&identity);
        identity.serial += 1;
        identity.view += 1;
        identity.region = crate::view::RenderRegion::full([32, 32]);
        assert_eq!(ReadoutKey::from(&identity), key);
        identity.preview = Some(PreviewId::new());
        assert_ne!(ReadoutKey::from(&identity), key);
        identity.preview = None;
        identity.revision = Revision(2);
        assert_ne!(ReadoutKey::from(&identity), key);
        identity.revision = Revision(1);
        identity.tab = 2;
        assert_ne!(ReadoutKey::from(&identity), key);
    }

    #[test]
    fn histogram_bins_count_straight_colors_and_skip_transparent_pixels() {
        let frame = crate::canvas::DisplayFrame::new(
            5,
            1,
            24,
            vec![
                255, 0, 0, 255, 0, 128, 0, 128, 0, 0, 255, 255, 255, 255, 255, 255, 0, 0, 0, 0, 0,
                0, 0, 0,
            ],
        )
        .unwrap();
        let bins = super::super::info_overlay::histogram_bins(&frame);
        for channel in &*bins {
            assert_eq!(channel.iter().sum::<u64>(), 4);
            assert_eq!(channel[255], if channel[0] == 0 { 1 } else { 2 });
        }
        assert_eq!(
            [bins[3][54], bins[3][182], bins[3][18], bins[3][255]],
            [1; 4]
        );
        assert_eq!(bins[3][0], 0);
    }

    use super::*;
    #[test]
    fn numeric_path_add_crosses_first_page_and_stops_at_tool_limit() {
        let mut draft = LocalDraft {
            tool: "freehand",
            points: vec![[3., 5.]; 128],
            ..Default::default()
        };
        assert!(draft.add_path_point());
        assert_eq!(draft.points.len(), 129);
        assert_eq!(draft.points.last(), Some(&[3., 5.]));
        draft.points.resize(65535, [3., 5.]);
        assert!(draft.add_path_point());
        assert_eq!(draft.points.len(), 65536);
        assert!(!draft.add_path_point());
        assert_eq!(draft.points.len(), 65536);
        draft.points.pop();
        assert!(draft.add_path_point());
        for tool in ["brush", "eraser", "clone", "heal"] {
            draft.tool = tool;
            draft.points.truncate(127);
            assert!(draft.add_path_point());
            assert_eq!(draft.points.len(), 128);
            assert!(!draft.add_path_point());
            assert_eq!(draft.points.len(), 128);
        }
    }
    #[test]
    fn draft_explanation_requires_visible_draft_content() {
        let mut draft = LocalDraft {
            tool: "navigate",
            cursor: Some([7., 9.]),
            rulers: true,
            guides: vec![(true, 8.)],
            pins: vec![[7., 9.]],
            ..Default::default()
        };
        assert_eq!(draft.explanation("navigate"), None);
        draft.tool = "crop";
        assert_eq!(draft.explanation("crop"), None);
        draft.rect = Some([1., 2., 20., 10.]);
        assert_eq!(
            draft.explanation("crop"),
            Some("Geometry pending · Release to apply")
        );
        assert_eq!(draft.explanation("navigate"), None);
        draft.rect = None;
        draft.tool = "brush";
        assert_eq!(draft.explanation("brush"), None);
        draft.points.push([7., 9.]);
        assert_eq!(
            draft.explanation("brush"),
            Some("Local draft · pixel processing unavailable")
        );
        draft.points.clear();
        assert_eq!(draft.explanation("brush"), None);
        for tool in ["marquee", "freehand", "contiguous"] {
            draft.tool = tool;
            assert_eq!(draft.explanation(tool), None);
            draft.points.push([7., 9.]);
            assert_eq!(
                draft.explanation(tool),
                Some("Selection draft · Select applies · Esc cancels")
            );
            draft.points.clear();
        }
    }
    #[test]
    fn region_zoom_intersects_image_and_rejects_empty() {
        assert_eq!(
            region_intersection([-10., 3.], [20., 50.], [32, 16]),
            Some([0., 3., 20., 13.])
        );
        assert_eq!(region_intersection([40., 0.], [50., 10.], [32, 16]), None);
        assert_eq!(region_intersection([2., 3.], [2., 5.], [32, 16]), None);
    }
}
