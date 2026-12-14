//! Direct controls are a presentation over saved operation identities and virtual defaults.
use super::inspector::{heading, NumericTarget};
use super::*;

impl Workspace {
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
        for (section_index, (title, families)) in [
            ("Light", &[0, 1, 2, 3, 6, 7, 5, 11][..]),
            ("Colour", &[8, 4, 9, 10][..]),
            ("Detail", &[12, 13, 14][..]),
            ("Effects", &[15][..]),
        ]
        .into_iter()
        .enumerate()
        {
            let section = gtk::Expander::builder()
                .label(title)
                .expanded(self.photo_sections.get()[section_index])
                .build();
            section.set_widget_name(&format!("photo-section-{section_index}"));
            let fields = gtk::Box::new(gtk::Orientation::Vertical, 0);
            fields.add_css_class("direct-photo");
            let weak = Rc::downgrade(self);
            section.connect_expanded_notify(move |section| {
                if let Some(ui) = weak.upgrade() {
                    let mut values = ui.photo_sections.get();
                    values[section_index] = section.is_expanded();
                    ui.photo_sections.set(values);
                }
            });
            for &family in families {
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
                let control = gtk::Box::new(gtk::Orientation::Vertical, 2);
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
                    choice.set_tooltip_text(Some("Saved adjustment instance"));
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
                let reset = gtk::Button::from_icon_name("edit-undo-symbolic");
                reset.add_css_class("flat");
                reset.set_tooltip_text(Some("Reset values"));
                reset.update_property(&[gtk::accessible::Property::Label(&format!(
                    "Reset {}",
                    editor::ADJUSTMENTS[family as usize]
                ))]);
                reset.set_sensitive(editable && instance.is_some());
                let weak = Rc::downgrade(self);
                reset.connect_clicked(move |_| {
                    if let Some(ui) = weak.upgrade() {
                        ui.edit(
                            move |s| {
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
                    line.append(&reset);
                    control.append(&line);
                }
                let parameters = gtk::Box::new(gtk::Orientation::Vertical, 0);
                if family == 11 {
                    let open = gtk::Button::with_label("Curves…");
                    let weak = Rc::downgrade(self);
                    open.connect_clicked(move |_| {
                        if let Some(ui) = weak.upgrade() {
                            if ui.finish_input() {
                                ui.show_photo_curves(tab, layer, instance, editable);
                            }
                        }
                    });
                    control.append(&open);
                } else {
                    if family == 5 {
                        let channel =
                            gtk::DropDown::from_strings(&["Master", "Red", "Green", "Blue"]);
                        channel.set_selected(self.levels_channel.get());
                        channel.set_tooltip_text(Some("Levels channel"));
                        control.append(&channel);
                        let weak = Rc::downgrade(self);
                        channel.connect_selected_notify(move |channel| {
                            if let Some(ui) = weak.upgrade() {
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
                        let label = self.numeric(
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
                        let click = gtk::GestureClick::new();
                        click.set_button(gdk::BUTTON_PRIMARY);
                        let weak_reset = reset.downgrade();
                        click.connect_pressed(move |gesture, presses, _, _| {
                            if presses == 2 {
                                if let Some(reset) =
                                    weak_reset.upgrade().filter(|button| button.is_sensitive())
                                {
                                    gesture.set_state(gtk::EventSequenceState::Claimed);
                                    reset.emit_clicked();
                                }
                            }
                        });
                        label.add_controller(click);
                        if !grouped && parameter == 0 {
                            let row = label.parent().and_downcast::<gtk::Box>().unwrap();
                            row.insert_child_after(&reset, Some(&label));
                        }
                    }
                    if matches!(family, 4 | 5 | 12 | 14 | 15) {
                        let details = gtk::Expander::builder()
                            .label("Settings")
                            .child(&parameters)
                            .build();
                        control.append(&details);
                    } else {
                        control.append(&parameters);
                    }
                }
                fields.append(&control);
            }
            section.set_child(Some(&fields));
            self.inspector.append(&section);
        }
        let virtual_curve = self
            .tabs
            .borrow()
            .active()
            .filter(|t| t.id == tab)
            .and_then(|t| t.session.as_ref())
            .filter(|s| s.operation == Some(ops.len()))
            .and_then(|s| s.photo_curve.as_ref())
            .filter(|(target, _)| *target == layer)
            .map(|(_, op)| op.clone());
        if let Some(operation) = virtual_curve {
            let host = gtk::Box::new(gtk::Orientation::Vertical, 4);
            self.curve_instrument(&host, tab, operation, editable);
        }
    }
    fn show_photo_curves(
        self: &Rc<Self>,
        tab: TabId,
        layer: LayerId,
        instance: Option<OperationId>,
        editable: bool,
    ) {
        let operation = {
            let mut tabs = self.tabs.borrow_mut();
            let Some(s) = tabs
                .active_mut()
                .filter(|t| t.id == tab)
                .and_then(|t| t.session.as_mut())
            else {
                return;
            };
            if s.selected != Some(layer) {
                return;
            }
            let Ok((at, op)) = s.photo_operation(11, instance) else {
                return;
            };
            s.operation = Some(at);
            if instance.is_none() {
                s.photo_curve = Some((layer, op.clone()));
            }
            op
        };
        self.instruments[0].visible.set(true);
        self.update_instrument_actions();
        let host = gtk::Box::new(gtk::Orientation::Vertical, 4);
        self.curve_instrument(&host, tab, operation, editable);
    }
}
