//! Direct controls are a presentation over saved operation identities and virtual defaults.
use super::inspector::{heading, NumericTarget};
use super::*;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) enum PhotoDisclosure {
    Section(usize),
    Settings(u32),
    Curves,
    CurvePoints,
    Stack,
    Source,
    Technical,
    Opacity,
}

#[derive(Clone, Copy, Default, PartialEq)]
pub(super) enum PhotoScrollRestore {
    #[default]
    Idle,
    AwaitLayout,
    Ready,
}

pub(super) struct PhotoDisclosures(std::collections::HashSet<PhotoDisclosure>);

impl Default for PhotoDisclosures {
    fn default() -> Self {
        Self([PhotoDisclosure::Section(0)].into())
    }
}

impl PhotoDisclosures {
    pub(super) fn is_open(&self, key: PhotoDisclosure) -> bool {
        self.0.contains(&key)
    }

    fn set_open(&mut self, key: PhotoDisclosure, open: bool) {
        if open {
            self.0.insert(key);
        } else {
            self.0.remove(&key);
        }
    }
}

impl Workspace {
    pub(super) fn sync_photo_presentation_tab(&self) {
        let tab = self.tabs.borrow().active;
        if self.photo_presentation_tab.replace(tab) != tab {
            self.photo_disclosures.replace(PhotoDisclosures::default());
            self.photo_scroll.set(0.);
            self.levels_channel.set(0);
        }
    }

    pub(super) fn photo_disclosure(
        self: &Rc<Self>,
        key: PhotoDisclosure,
        label: &str,
    ) -> gtk::Expander {
        let expander = gtk::Expander::builder()
            .label(label)
            .expanded(self.photo_disclosures.borrow().is_open(key))
            .build();
        let tab = self.photo_presentation_tab.get();
        let weak = Rc::downgrade(self);
        expander.connect_expanded_notify(move |expander| {
            if let Some(ui) = weak.upgrade().filter(|ui| ui.tabs.borrow().active == tab) {
                ui.photo_disclosures
                    .borrow_mut()
                    .set_open(key, expander.is_expanded());
                if key == PhotoDisclosure::Curves {
                    ui.update_instrument_actions();
                }
            }
        });
        expander
    }

    pub(super) fn restore_photo_scroll(self: &Rc<Self>) {
        self.sync_photo_presentation_tab();
        if !self.inspector.is_mapped() {
            return;
        }
        if self
            .photo_scroll_restore
            .replace(PhotoScrollRestore::AwaitLayout)
            != PhotoScrollRestore::Idle
        {
            return;
        }
        let weak = Rc::downgrade(self);
        self.inspector.add_tick_callback(move |_, _| {
            let Some(ui) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            // The first tick precedes allocation of the rebuilt contents.
            if ui.photo_scroll_restore.replace(PhotoScrollRestore::Ready)
                == PhotoScrollRestore::AwaitLayout
            {
                return glib::ControlFlow::Continue;
            }
            ui.sync_photo_presentation_tab();
            let scroll = ui.inspector_scroll.vadjustment();
            scroll.set_value(ui.photo_scroll.get());
            ui.photo_scroll_restore.set(PhotoScrollRestore::Idle);
            glib::ControlFlow::Break
        });
    }

    pub(super) fn direct_photo(
        self: &Rc<Self>,
        tab: TabId,
        layer: Option<LayerId>,
        ops: Option<&[Operation]>,
        editable: bool,
    ) {
        let Some(layer) = layer.filter(|_| ops.is_some()) else {
            return;
        };
        let ops = ops.unwrap();
        for (key, title, families) in [
            (
                PhotoDisclosure::Section(0),
                "LIGHT",
                &[0, 1, 2, 3, 6, 7, 5][..],
            ),
            (PhotoDisclosure::Curves, "CURVES", &[11][..]),
            (PhotoDisclosure::Section(1), "COLOR", &[8, 10, 9, 4][..]),
            (PhotoDisclosure::Section(2), "DETAIL", &[12, 13, 14][..]),
            (PhotoDisclosure::Section(3), "EFFECTS", &[15][..]),
        ] {
            let section = self.photo_disclosure(key, title);
            let name = match key {
                PhotoDisclosure::Section(index) => format!("photo-section-{index}"),
                _ => "photo-section-curves".into(),
            };
            section.set_widget_name(&name);
            section.add_css_class("photo-section");
            let section_head = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            section_head.add_css_class("photo-section-header");
            section_head.set_hexpand(true);
            let section_title = gtk::Label::new(Some(title));
            section_title.add_css_class("photo-section-title");
            section_title.set_xalign(0.);
            section_title.set_hexpand(true);
            let section_dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            section_dot.add_css_class("photo-section-dot");
            section_dot.set_valign(gtk::Align::Center);
            section_dot.set_visible(false);
            section_head.append(&section_title);
            section_head.append(&section_dot);
            section.set_label_widget(Some(&section_head));
            let mut section_modified = false;
            let fields = gtk::Box::new(gtk::Orientation::Vertical, 3);
            fields.add_css_class("direct-photo");
            for &family in families {
                if let Some(subgroup) = match family {
                    6 => Some("TONE RANGE"),
                    8 => Some("WHITE BALANCE"),
                    10 => Some("PRESENCE"),
                    _ => None,
                } {
                    let sub = gtk::Label::new(Some(subgroup));
                    sub.add_css_class("photo-subgroup-label");
                    sub.set_xalign(0.);
                    if family != 8 {
                        sub.add_css_class("photo-subgroup-separated");
                    }
                    fields.append(&sub);
                }
                let tag = editor::default_operation(family).tag();
                let instances = ops
                    .iter()
                    .enumerate()
                    .filter(|(_, op)| op.kind.tag() == tag)
                    .collect::<Vec<_>>();
                let remembered = self
                    .photo_instances
                    .borrow()
                    .get(&(tab, layer, family))
                    .copied();
                let selected = instances
                    .iter()
                    .position(|(_, op)| Some(op.id) == remembered)
                    .unwrap_or(0);
                let instance = instances.get(selected).map(|(_, op)| op.id);
                let kind = self
                    .tabs
                    .borrow()
                    .active()
                    .and_then(|t| t.session.as_ref())
                    .and_then(|s| s.photo_operation(family, instance).ok())
                    .map(|(_, op)| op.kind)
                    .unwrap_or_else(|| editor::default_operation(family));
                let control =
                    gtk::Box::new(gtk::Orientation::Vertical, if family == 11 { 6 } else { 2 });
                control.set_widget_name(&format!("photo-family-{family}"));
                let line = gtk::Box::new(gtk::Orientation::Horizontal, 4);
                let title = heading(editor::ADJUSTMENTS[family as usize]);
                title.set_hexpand(true);
                line.append(&title);
                if instances.len() > 1 {
                    let labels = instances
                        .iter()
                        .enumerate()
                        .map(|(i, (at, op))| {
                            format!(
                                "Instance {} of {} · #{}{}",
                                i + 1,
                                instances.len(),
                                at + 1,
                                if op.enabled { "" } else { " · Bypassed" }
                            )
                        })
                        .collect::<Vec<_>>();
                    let choice = gtk::DropDown::from_strings(
                        &labels.iter().map(String::as_str).collect::<Vec<_>>(),
                    );
                    choice.set_selected(selected as u32);
                    set_deferred_tooltip(&choice, "Saved adjustment instance");
                    let ids = instances.iter().map(|(_, op)| op.id).collect::<Vec<_>>();
                    let weak = Rc::downgrade(self);
                    choice.connect_selected_notify(move |choice| {
                        if let Some(ui) = weak.upgrade() {
                            if ui.finish_input() {
                                if let Some(id) = ids.get(choice.selected() as usize) {
                                    ui.photo_instances
                                        .borrow_mut()
                                        .insert((tab, layer, family), *id);
                                    ui.rebuild_inspector();
                                }
                            }
                        }
                    });
                    control.append(&choice);
                }
                let reset = gtk::Button::new();
                let face = gtk::Overlay::new();
                let glyph = gtk::Image::from_icon_name("edit-undo-symbolic");
                glyph.set_pixel_size(14);
                face.set_child(Some(&glyph));
                let dirty = gtk::Box::new(gtk::Orientation::Vertical, 0);
                dirty.add_css_class("photo-dirty-dot");
                dirty.set_halign(gtk::Align::End);
                dirty.set_valign(gtk::Align::Start);
                dirty.set_can_target(false);
                face.add_overlay(&dirty);
                face.set_measure_overlay(&dirty, false);
                reset.set_child(Some(&face));
                reset.add_css_class("flat");
                reset.add_css_class("photo-reset-btn");
                set_deferred_tooltip(
                    &reset,
                    if family == 11 {
                        "Reset all curves"
                    } else {
                        "Reset values"
                    },
                );
                reset.update_property(&[gtk::accessible::Property::Label(&format!(
                    "Reset {}",
                    if family == 11 {
                        "all curves"
                    } else {
                        editor::ADJUSTMENTS[family as usize]
                    }
                ))]);
                reset.set_widget_name(&format!("photo-reset-{family}"));
                if set_photo_reset(&reset, &kind, editable) {
                    section_modified = true;
                }
                let weak = Rc::downgrade(self);
                reset.connect_clicked(move |button| {
                    if let Some(ui) = weak.upgrade().filter(|_| button.is_sensitive()) {
                        if ui.tabs.borrow().active != Some(tab) {
                            return;
                        }
                        ui.edit(
                            move |s| {
                                if s.selected != Some(layer) {
                                    return Err(CoreError::StalePreimage);
                                }
                                let (_, op) = s.photo_operation(family, instance)?;
                                let kind = editor::reset_operation(&op.kind)
                                    .ok_or(CoreError::StalePreimage)?;
                                s.preview_photo(family, instance, kind)?;
                                s.commit()
                            },
                            true,
                        );
                    }
                });
                let grouped = matches!(family, 4 | 5 | 11 | 12 | 14 | 15);
                if grouped {
                    line.add_css_class("photo-family-head");
                    title.remove_css_class("heading");
                    title.add_css_class("photo-subgroup-label");
                    title.set_text(&editor::ADJUSTMENTS[family as usize].to_uppercase());
                    if family == 4 || family == 5 {
                        line.add_css_class("photo-subgroup-separated");
                    }
                    line.append(&reset);
                    control.append(&line);
                }
                let parameters = gtk::Box::new(gtk::Orientation::Vertical, 0);
                if family == 11 {
                    control.add_css_class("direct-photo");
                    self.curve_instrument(&control, tab, layer, instance, editable);
                } else {
                    if family == 5 {
                        let channel =
                            gtk::DropDown::from_strings(&["Master", "Red", "Green", "Blue"]);
                        channel.set_selected(self.levels_channel.get());
                        set_deferred_tooltip(&channel, "Levels channel");
                        control.append(&channel);
                        let weak = Rc::downgrade(self);
                        channel.connect_selected_notify(move |channel| {
                            if let Some(ui) = weak
                                .upgrade()
                                .filter(|ui| ui.tabs.borrow().active == Some(tab))
                            {
                                if ui.finish_input() {
                                    ui.levels_channel.set(channel.selected());
                                    ui.rebuild_inspector();
                                }
                            }
                        });
                    }
                    for (parameter, p) in editor::parameters(&kind).into_iter().enumerate() {
                        if family == 5 && parameter / 5 != self.levels_channel.get() as usize {
                            continue;
                        }
                        let subset = match family {
                            0 => (-5., 5.),
                            1 => (-1., 1.),
                            2 => (0., 2.),
                            3 => (0.1, 4.),
                            4 => (0., 4.),
                            _ => editor::slider_range(&kind, parameter),
                        };
                        let primary = matches!((family, parameter), (12, 0) | (14, 2) | (15, 5));
                        let (label, scale) = self.numeric(
                            if primary { &control } else { &parameters },
                            NumericTarget::Photo {
                                tab,
                                layer,
                                family,
                                instance,
                                parameter,
                            },
                            p,
                            Some(subset),
                            editable,
                        );
                        connect_photo_reset(&label, &reset);
                        if let Some(scale) = scale {
                            connect_photo_reset(&scale, &reset);
                        }
                        if !grouped && parameter == 0 {
                            let row = label.parent().and_downcast::<gtk::Box>().unwrap();
                            row.insert_child_after(&reset, Some(&label));
                        }
                    }
                    if matches!(family, 12 | 14 | 15) {
                        let details =
                            self.photo_disclosure(PhotoDisclosure::Settings(family), "Settings");
                        details.set_widget_name(&format!("photo-settings-{family}"));
                        details.add_css_class("photo-settings");
                        details.set_child(Some(&parameters));
                        control.append(&details);
                    } else {
                        control.append(&parameters);
                    }
                }
                fields.append(&control);
            }
            if section_modified {
                section.add_css_class("section-modified");
                section_dot.set_visible(true);
            }
            section.set_child(Some(&fields));
            self.inspector.append(&section);
        }
        self.update_instrument_actions();
    }

    pub(super) fn photo_curves_open(&self) -> bool {
        self.photo_disclosures
            .borrow()
            .is_open(PhotoDisclosure::Curves)
    }

    pub(super) fn set_photo_curves_open(&self, open: bool) {
        if let Some(expander) = super::instruments::widgets(self.inspector.upcast_ref())
            .into_iter()
            .find(|widget| widget.widget_name() == "photo-section-curves")
            .and_downcast::<gtk::Expander>()
        {
            expander.set_expanded(open);
        }
    }
}

pub(super) fn set_photo_reset(
    button: &gtk::Button,
    kind: &visualysium_core::ops::OperationKind,
    editable: bool,
) -> bool {
    use visualysium_core::ops::OperationKind::Curves;
    let modified = editor::reset_operation(kind).is_some_and(|reset| {
        if let (Curves { scopes }, Curves { scopes: defaults }) = (kind, &reset) {
            scopes
                .iter()
                .flatten()
                .zip(defaults.iter().flatten())
                .any(|(curve, default)| curve.nodes != default.nodes)
        } else {
            editor::parameters(kind)
                .iter()
                .zip(editor::parameters(&reset))
                .any(|(current, default)| current.value != default.value)
        }
    });
    button.set_sensitive(editable && modified);
    button.set_opacity(if modified { 1.0 } else { 0.0 });
    if modified {
        button.add_css_class("photo-modified");
    } else {
        button.remove_css_class("photo-modified");
    }
    modified
}

fn connect_photo_reset(widget: &impl IsA<gtk::Widget>, reset: &gtk::Button) {
    let click = gtk::GestureClick::new();
    click.set_name(Some("photo-double-click-reset"));
    click.set_button(gdk::BUTTON_PRIMARY);
    click.set_propagation_phase(gtk::PropagationPhase::Capture);
    let reset = reset.downgrade();
    click.connect_pressed(move |gesture, presses, _, _| {
        if presses == 2 {
            if let Some(reset) = reset.upgrade().filter(|button| button.is_sensitive()) {
                gesture.set_state(gtk::EventSequenceState::Claimed);
                reset.emit_clicked();
            }
        }
    });
    widget.add_controller(click);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn photo_disclosures_restore_each_open_card_independently() {
        use PhotoDisclosure::*;
        let mut state = PhotoDisclosures::default();
        assert!(state.is_open(Section(0)));
        assert!(!state.is_open(Section(2)));
        for key in [
            Section(2),
            Curves,
            CurvePoints,
            Settings(12),
            Settings(15),
            Stack,
            Source,
            Technical,
            Opacity,
        ] {
            assert!(!state.is_open(key));
            state.set_open(key, true);
        }
        state.set_open(Settings(12), false);
        for key in [
            Section(2),
            Curves,
            CurvePoints,
            Settings(15),
            Stack,
            Source,
            Technical,
            Opacity,
        ] {
            assert!(state.is_open(key));
        }
        assert!(!state.is_open(Settings(12)));
        assert!(!state.is_open(Settings(14)));
    }
}
