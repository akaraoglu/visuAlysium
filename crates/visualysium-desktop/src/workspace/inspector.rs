use super::instruments::widgets;
use super::*;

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
        at: usize,
        id: OperationId,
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
fn numeric_text(value: f64, opacity: bool) -> String {
    let concise = (value as f32).to_string();
    if !opacity
        || concise
            .parse::<f64>()
            .is_ok_and(|v| (v / 100.) as f32 == (value / 100.) as f32)
    {
        concise
    } else {
        value.to_string()
    }
}
fn curve_point_summary(point: usize, count: usize, [input, output]: [f32; 2]) -> String {
    format!(
        "Point {} of {count} · input {input} output {output}",
        point + 1
    )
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
    fn curve_point(self, session: &editor::Session) -> Option<([f32; 2], usize)> {
        let Self::CurvePoint {
            at,
            id,
            scope,
            channel,
            point,
            ..
        } = self
        else {
            return None;
        };
        let operation = session.curve_operation(at, id)?;
        let visualysium_core::ops::OperationKind::Curves { scopes } = operation.kind else {
            return None;
        };
        let nodes = &scopes.get(scope)?.get(channel)?.nodes;
        Some((*nodes.get(point)?, nodes.len()))
    }
    fn command(self, s: &editor::Session, value: f64) -> Result<EditCommand, CoreError> {
        match self {
            Self::Photo { .. } => Err(CoreError::InvalidParameter("direct photo command")),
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
                at,
                id,
                scope,
                channel,
                point,
                coordinate,
                ..
            } => {
                if s.selected != Some(layer) || s.operation != Some(at) {
                    return Err(CoreError::StalePreimage);
                }
                let mut operation = s.curve_operation(at, id).ok_or(CoreError::StalePreimage)?;
                let visualysium_core::ops::OperationKind::Curves { scopes } = &mut operation.kind
                else {
                    return Err(CoreError::StalePreimage);
                };
                let nodes = &mut scopes[scope][channel].nodes;
                if coordinate == 0 && (point == 0 || point + 1 == nodes.len()) {
                    return Err(CoreError::InvalidParameter("endpoint input is fixed"));
                }
                nodes[point][coordinate] = value as f32;
                if nodes.windows(2).any(|p| p[1][0] - p[0][0] < 0.000001) {
                    return Err(CoreError::InvalidParameter(
                        "curve inputs require increasing order and 0.000001 separation",
                    ));
                }
                operation.kind.validate()?;
                Ok(EditCommand::SetOperation {
                    layer,
                    at,
                    operation,
                })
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
        }
    }
}
impl Workspace {
    pub(super) fn rebuild_inspector(self: &Rc<Self>) {
        let mut focused = gtk::prelude::GtkWindowExt::focus(&self.window);
        let mut focus_name = None;
        while let Some(widget) = focused {
            if widget.widget_name().starts_with("adjustment-")
                || widget.widget_name().starts_with("photo-value-")
            {
                focus_name = Some(widget.widget_name().to_string());
                break;
            }
            focused = widget.parent();
        }
        // Removing a focused numeric widget emits focus-leave and input.
        // Its old value must not edit the state just restored by Undo/Redo.
        self.rebuilding_inspector.set(true);
        clear_box(&self.curve_host);
        self.curve_host.set_visible(false);
        // Inspector widgets are bounded by a native scroller, including at 200%
        // text scaling. The photograph never has to shrink the controls' text.
        self.buttons
            .borrow_mut()
            .retain(|(_, b)| !b.is_ancestor(&self.inspector) && !b.is_ancestor(&self.layers));
        self.draft_controls.borrow_mut().clear();
        clear_box(&self.inspector);
        clear_box(&self.layers);
        self.rebuilding_inspector.set(false);
        if self.viewer.get() {
            return;
        }
        let (tab_id, session, readonly) = {
            let tabs = self.tabs.borrow();
            let Some(t) = tabs.active() else {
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
                    s.has_draft(),
                )
            });
            (t.id, session, t.readonly.as_ref().map(|(_, r)| r.clone()))
        };
        if let Some(reason) = readonly {
            self.inspector.append(&heading("Read-only project"));
            self.inspector.append(&body(&reason));
            return;
        }
        let Some((snapshot, selected, selected_op, ops, editable, provenance, warnings, draft)) =
            session
        else {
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
        let target_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        target_row.set_widget_name("photo-target");
        let name = gtk::Label::new(Some(&target));
        name.set_xalign(0.);
        name.set_ellipsize(gtk::pango::EllipsizeMode::End);
        name.set_hexpand(true);
        target_row.append(&name);
        self.inspector.append(&target_row);
        self.inspector
            .append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        self.direct_photo(tab_id, selected, ops.as_deref(), editable);
        let stack = gtk::Box::new(gtk::Orientation::Vertical, 4);
        let operations = gtk::Expander::builder()
            .label("Operations…")
            .child(&stack)
            .build();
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
                enabled.set_tooltip_text(Some("Enable / bypass this adjustment"));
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
                disclosure.set_tooltip_text(Some(&format!(
                    "{title} · position {} · target {target}",
                    at + 1
                )));
                disclosure.update_property(&[gtk::accessible::Property::Label(&format!(
                    "{title}, position {}, target {target}",
                    at + 1
                ))]);
                disclosure.update_state(&[gtk::accessible::State::Expanded(Some(expanded))]);
                line.append(&disclosure);
                let menu = gtk::MenuButton::builder()
                    .icon_name("view-more-symbolic")
                    .build();
                menu.set_tooltip_text(Some(&format!("{title} actions")));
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
                        button.set_tooltip_text(Some("Already at this stack boundary"));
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
                    .map(|p| format!("{} {}", p.label, p.value as f32))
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
                        channel.set_tooltip_text(Some("Levels channel"));
                        parameters.append(&channel);
                        let weak = Rc::downgrade(self);
                        channel.connect_selected_notify(move |d| {
                            if let Some(ui) = weak.upgrade() {
                                if ui.finish_input() {
                                    ui.levels_channel.set(d.selected());
                                    ui.rebuild_inspector();
                                }
                            }
                        });
                    }
                    if matches!(
                        op.kind,
                        visualysium_core::ops::OperationKind::ShadowHighlight { .. }
                    ) {
                        let preview =
                            gtk::CheckButton::with_label("Inspect fixed luminance weights");
                        preview.set_sensitive(false);
                        preview.set_tooltip_text(Some("Weight overlay data is unavailable; Core uses fixed luminance weights for processing."));
                        parameters.append(&preview);
                    }
                    if let visualysium_core::ops::OperationKind::Curves { .. } = &op.kind {
                        self.curve_instrument(&parameters, tab_id, op.clone(), editable);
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
                    self.adjustment_draft_controls(&parameters, name, draft, false);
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
        let lut = gtk::Expander::builder().label("Local .cube LUT").build();
        lut.set_widget_name("local-lut");
        let lut_controls = gtk::Box::new(gtk::Orientation::Vertical, 6);
        let domain = gtk::DropDown::from_strings(&["Extended display (D)", "Linear working"]);
        domain.set_tooltip_text(Some(
            "LUT domain · recorded only when validation and insertion are connected",
        ));
        lut_controls.append(&domain);
        let filename = gtk::Label::new(Some(
            "No LUT selected · identity until a valid file is inserted",
        ));
        filename.set_wrap(true);
        lut_controls.append(&filename);
        let choose = gtk::Button::with_label("Choose / Replace local .cube…");
        lut_controls.append(&choose);
        let weak = Rc::downgrade(self);
        let label = filename.clone();
        choose.connect_clicked(move |_|{if let Some(ui)=weak.upgrade(){let dialog=gtk::FileDialog::builder().title("Choose local .cube LUT").build();let filter=gtk::FileFilter::new();filter.add_suffix("cube");dialog.set_default_filter(Some(&filter));let label=label.clone();dialog.open(Some(&ui.window),None::<&gio::Cancellable>,move |result|{if let Ok(file)=result{label.set_text(&format!("{} · selected locally; validation counts, TITLE and domain summary unavailable",file.basename().map_or_else(||"Unknown file".into(),|n|n.to_string_lossy().into_owned())));}});}});
        let remove = gtk::Button::with_label("Remove local LUT choice");
        lut_controls.append(&remove);
        remove.connect_clicked(move |_| {
            filename.set_text("No LUT selected · identity until a valid file is inserted")
        });
        let apply = gtk::Button::with_label("Apply LUT unavailable");
        apply.set_sensitive(false);
        apply.set_tooltip_text(Some("Bounded .cube validation and typed operation insertion are not connected. No operation is inserted from a filename alone."));
        lut_controls.append(&apply);
        lut_controls.append(&body("Bounded file validation and insertion are unavailable. Existing saved LUTs remain rendered by Core."));
        lut.set_child(Some(&lut_controls));
        self.inspector.append(&lut);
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
                visible.set_tooltip_text(Some("Layer visibility"));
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
                label.set_tooltip_text(Some(&format!(
                    "{kind} · {}{}{}",
                    layer.name,
                    if layer.mask.is_some() { " · Mask" } else { "" },
                    if layer.clipped_to.is_some() {
                        " · Clipped"
                    } else {
                        ""
                    }
                )));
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
                lock.set_tooltip_text(Some(if ancestor_locked {
                    "An ancestor is locked"
                } else {
                    "Lock / unlock this layer explicitly"
                }));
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
                    ui.select_text_target(tab_id, ids.get(row.index() as usize).copied());
                }
            });
            legacy.append(&layers);
            if let Some(layer) = selected.and_then(|id| snapshot.state.layer(id).ok()) {
                let opacity = gtk::Expander::builder()
                    .label(format!("Layer opacity · {}%", layer.opacity * 100.))
                    .build();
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
                    None,
                    editable,
                );
                self.adjustment_draft_controls(&opacity_controls, "Layer opacity", draft, true);
                opacity.set_child(Some(&opacity_controls));
                // Auxiliary controls follow the ordered stack, before local LUT/source.
                let mut auxiliary = self.inspector.first_child();
                while let Some(widget) = auxiliary {
                    if widget.widget_name() == "local-lut" {
                        self.inspector
                            .insert_child_after(&opacity, widget.prev_sibling().as_ref());
                        break;
                    }
                    auxiliary = widget.next_sibling();
                }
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
                blend.set_tooltip_text(Some(if adjustment_layer{"Adjustment layers require Normal blend. All 16 modes are available for raster, group and text layers."}else{"Layer blend mode · all 16 Core modes"}));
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
        let details = gtk::Expander::builder()
            .label("Source and import details")
            .build();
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
        let technical = gtk::Expander::builder()
            .label("Technical import details")
            .expanded(false)
            .build();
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
            selected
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
    fn adjustment_draft_controls(
        self: &Rc<Self>,
        host: &gtk::Box,
        name: &str,
        draft: bool,
        opacity: bool,
    ) {
        let controls = gtk::Box::new(gtk::Orientation::Vertical, 8);
        controls.set_visible(draft && opacity == self.draft_opacity.get());
        controls.append(&heading(&format!("Editing · {name}")));
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let apply = gtk::Button::with_label("Apply");
        let cancel = gtk::Button::with_label("Cancel");
        apply.set_focus_on_click(false);
        cancel.set_focus_on_click(false);
        apply.set_widget_name(if opacity {
            "layer-opacity-apply"
        } else {
            "adjustment-apply"
        });
        cancel.set_widget_name(if opacity {
            "layer-opacity-cancel"
        } else {
            "adjustment-cancel"
        });
        apply.set_tooltip_text(Some("Commit one adjustment gesture · Enter"));
        cancel.set_tooltip_text(Some("Restore the pre-edit state · Escape"));
        self.draft_controls
            .borrow_mut()
            .push((opacity, controls.clone()));
        let weak = Rc::downgrade(self);
        apply.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                if ui.finish_input() {
                    ui.refresh(true);
                }
            }
        });
        let weak = Rc::downgrade(self);
        cancel.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.cancel_draft();
            }
        });
        row.append(&apply);
        row.append(&cancel);
        controls.append(&row);
        host.append(&controls);
        host.append(&body("Enter applies · Escape restores"));
    }
    pub(super) fn curve_instrument(
        self: &Rc<Self>,
        host: &gtk::Box,
        tab: TabId,
        operation: Operation,
        editable: bool,
    ) {
        use visualysium_core::ops::{Curve, OperationKind};
        let OperationKind::Curves { scopes } = &operation.kind else {
            return;
        };
        let scope = self.curve_scope.get() as usize;
        let channel = self.curve_channel.get() as usize;
        let expander = gtk::Expander::builder()
            .label("Expand / Collapse curve instrument")
            .expanded(self.instruments[0].expanded.get())
            .build();
        let panel = gtk::Box::new(gtk::Orientation::Vertical, 6);
        let scope_select = gtk::DropDown::from_strings(&["Global", "Shadow", "Highlight"]);
        scope_select.set_selected(scope as u32);
        scope_select.update_property(&[gtk::accessible::Property::Label("Curve scope")]);
        let channel_select = gtk::DropDown::from_strings(&["Luminance", "Red", "Green", "Blue"]);
        channel_select.set_selected(channel as u32);
        channel_select.update_property(&[gtk::accessible::Property::Label("Curve channel")]);
        let selectors = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        selectors.append(&scope_select);
        selectors.append(&channel_select);
        panel.append(&selectors);
        for (dropdown, is_scope) in [(scope_select, true), (channel_select, false)] {
            let weak = Rc::downgrade(self);
            dropdown.connect_selected_notify(move |d| {
                if let Some(ui) = weak.upgrade() {
                    if !ui.finish_input() {
                        return;
                    }
                    if is_scope {
                        ui.curve_scope.set(d.selected());
                    } else {
                        ui.curve_channel.set(d.selected());
                    }
                    ui.rebuild_inspector();
                }
            });
        }
        let plot = gtk::DrawingArea::new();
        plot.set_widget_name("curve-plot");
        plot.set_content_width(240);
        plot.set_content_height(184);
        plot.set_hexpand(true);
        plot.set_focusable(true);
        plot.update_property(&[gtk::accessible::Property::Label(
            "Stored curve nodes; ordered numeric point controls follow",
        )]);
        let extended = gtk::CheckButton::with_label("±4 Y");
        extended.set_tooltip_text(Some("Extended Y · −4 to 4; stored values are preserved"));
        selectors.append(&extended);
        let weak = Rc::downgrade(self);
        let operation_id = operation.id;
        let extended_weak = extended.downgrade();
        plot.set_draw_func(move |_, cr, w, h| {
            let nodes = weak
                .upgrade()
                .and_then(|ui| {
                    ui.tabs
                        .borrow()
                        .active()
                        .and_then(|t| t.session.as_ref())
                        .and_then(|s| {
                            s.operations()
                                .and_then(|ops| ops.into_iter().find(|op| op.id == operation_id))
                                .or_else(|| s.photo_curve.as_ref().map(|(_, op)| op.clone()))
                        })
                })
                .and_then(|op| {
                    if let OperationKind::Curves { scopes } = op.kind {
                        Some(scopes[scope][channel].nodes.clone())
                    } else {
                        None
                    }
                })
                .unwrap_or_default();
            let w = f64::from(w) - 32.;
            let h = f64::from(h) - 24.;
            cr.set_source_rgb(0.4, 0.45, 0.5);
            cr.set_line_width(1.);
            for i in 0..=4 {
                let f = f64::from(i) / 4.;
                cr.move_to(24. + w * f, 8.);
                cr.line_to(24. + w * f, 8. + h);
                cr.move_to(24., 8. + h * f);
                cr.line_to(24. + w, 8. + h * f);
            }
            let _ = cr.stroke();
            let extended = extended_weak.upgrade().is_some_and(|c| c.is_active());
            let (low, high) = if extended { (-4., 4.) } else { (0., 1.) };
            cr.set_dash(&[3., 3.], 0.);
            cr.move_to(24., 8. + h * (high / (high - low)));
            cr.line_to(24. + w, 8. + h * ((high - 1.) / (high - low)));
            let _ = cr.stroke();
            cr.set_dash(&[], 0.);
            cr.set_source_rgb(0.58, 0.75, 1.);
            for p in &nodes {
                let x = 24. + f64::from(p[0]) * w;
                let y = 8. + h * ((high - f64::from(p[1])) / (high - low)).clamp(0., 1.);
                cr.arc(x, y, 4., 0., std::f64::consts::TAU);
                let _ = cr.fill();
            }
            cr.set_source_rgb(0.8, 0.8, 0.8);
            cr.move_to(0., 12.);
            let _ = cr.show_text(if extended { "4" } else { "1" });
            cr.move_to(0., 8. + h);
            let _ = cr.show_text(if extended { "−4" } else { "0" });
            cr.move_to(24., h + 23.);
            let _ = cr.show_text("0     Input → 1");
        });
        let plot_weak = plot.downgrade();
        extended.connect_toggled(move |_| {
            if let Some(plot) = plot_weak.upgrade() {
                plot.queue_draw();
            }
        });
        panel.append(&plot);
        plot.set_tooltip_text(Some(
            "Curve control points. Interpolated trace and histogram unavailable.",
        ));
        expander.set_child(Some(&panel));
        let weak = Rc::downgrade(self);
        expander.connect_expanded_notify(move |e| {
            if let Some(ui) = weak.upgrade() {
                ui.instruments[0].expanded.set(e.is_expanded());
            }
        });
        host.append(&expander);
        let selected = self
            .tabs
            .borrow()
            .active()
            .and_then(|t| t.session.as_ref())
            .and_then(|s| Some((s.selected?, s.operation?)));
        let Some((layer, at)) = selected else {
            return;
        };
        // Plot gestures use the same numeric command and transaction as fields.
        let selected_point = self.curve_selected_point.clone();
        let dragging_point = Rc::new(Cell::new(None));
        let drag = gtk::GestureDrag::new();
        let selected = selected_point.clone();
        let dragging = dragging_point.clone();
        let weak = Rc::downgrade(self);
        let plot_weak = plot.downgrade();
        let extended_weak = extended.downgrade();
        let id = operation.id;
        drag.connect_drag_begin(move |gesture, x, y| {
            let (Some(ui), Some(plot)) = (weak.upgrade(), plot_weak.upgrade()) else {
                return;
            };
            let nodes = ui
                .tabs
                .borrow()
                .active()
                .filter(|t| t.id == tab)
                .and_then(|t| t.session.as_ref())
                .and_then(|s| s.curve_operation(at, id))
                .filter(|op| op.id == id)
                .and_then(|op| {
                    if let OperationKind::Curves { scopes } = op.kind {
                        Some(scopes[scope][channel].nodes.clone())
                    } else {
                        None
                    }
                });
            let extended = extended_weak.upgrade().is_some_and(|c| c.is_active());
            let (low, high) = if extended { (-4., 4.) } else { (0., 1.) };
            let hit = nodes.and_then(|nodes| {
                nodes.iter().position(|p| {
                    let px = 24. + f64::from(p[0]) * f64::from(plot.width() - 32);
                    let py = 8.
                        + (high - f64::from(p[1])) / (high - low) * f64::from(plot.height() - 24);
                    (x - px).hypot(y - py) <= 10.
                })
            });
            if !editable || hit.is_none() {
                gesture.set_state(gtk::EventSequenceState::Denied);
                return;
            }
            selected.set(hit.unwrap());
            dragging.set(hit);
            plot.grab_focus();
        });
        let weak = Rc::downgrade(self);
        let plot_weak = plot.downgrade();
        let extended_weak = extended.downgrade();
        let dragging = dragging_point.clone();
        drag.connect_drag_update(move |gesture, dx, dy| {
            let (Some(ui), Some(plot), Some(point)) =
                (weak.upgrade(), plot_weak.upgrade(), dragging.get())
            else {
                return;
            };
            let (sx, sy) = gesture.start_point().unwrap_or((24., 8.));
            let extended = extended_weak.upgrade().is_some_and(|c| c.is_active());
            let (low, high) = if extended { (-4., 4.) } else { (0., 1.) };
            let x = ((sx + dx - 24.) / f64::from((plot.width() - 32).max(1))).clamp(0., 1.);
            let y = (high - (sy + dy - 8.) / f64::from((plot.height() - 24).max(1)) * (high - low))
                .clamp(-4., 4.);
            let target = NumericTarget::CurvePoint {
                tab,
                layer,
                at,
                id,
                scope,
                channel,
                point,
                coordinate: 0,
            };
            let bounds = ui
                .tabs
                .borrow()
                .active()
                .filter(|t| t.id == tab)
                .and_then(|t| t.session.as_ref())
                .and_then(|s| s.curve_operation(at, id))
                .and_then(|op| {
                    if let OperationKind::Curves { scopes } = op.kind {
                        let nodes = &scopes[scope][channel].nodes;
                        (point > 0 && point + 1 < nodes.len()).then(|| {
                            (
                                f64::from(nodes[point - 1][0]) + 0.000001,
                                f64::from(nodes[point + 1][0]) - 0.000001,
                            )
                        })
                    } else {
                        None
                    }
                });
            if let Some((low, high)) = bounds.filter(|(low, high)| low <= high) {
                ui.numeric_preview(target, x.clamp(low, high));
            }
            let output = NumericTarget::CurvePoint {
                tab,
                layer,
                at,
                id,
                scope,
                channel,
                point,
                coordinate: 1,
            };
            ui.numeric_preview(output, y);
            ui.sync_curve_numeric(target);
            ui.sync_curve_numeric(output);
            plot.queue_draw();
        });
        let weak = Rc::downgrade(self);
        let dragging = dragging_point.clone();
        drag.connect_drag_end(move |_, _, _| {
            if let (Some(ui), Some(point)) = (weak.upgrade(), dragging.take()) {
                ui.numeric_finish(
                    NumericTarget::CurvePoint {
                        tab,
                        layer,
                        at,
                        id,
                        scope,
                        channel,
                        point,
                        coordinate: 1,
                    },
                    true,
                    true,
                );
            }
        });
        let weak = Rc::downgrade(self);
        drag.connect_cancel(move |_, _| {
            if let (Some(ui), Some(point)) = (weak.upgrade(), dragging_point.take()) {
                ui.numeric_finish(
                    NumericTarget::CurvePoint {
                        tab,
                        layer,
                        at,
                        id,
                        scope,
                        channel,
                        point,
                        coordinate: 1,
                    },
                    false,
                    true,
                );
            }
        });
        plot.add_controller(drag);
        let keys = gtk::EventControllerKey::new();
        let weak = Rc::downgrade(self);
        let selected = selected_point.clone();
        keys.connect_key_pressed(move |_, key, _, state| {
            let Some(ui) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            let target = NumericTarget::CurvePoint {
                tab,
                layer,
                at,
                id,
                scope,
                channel,
                point: selected.get(),
                coordinate: usize::from(matches!(key, gdk::Key::Up | gdk::Key::Down)),
            };
            if key == gdk::Key::Escape {
                ui.numeric_finish(target, false, true);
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
            let step = if state.contains(gdk::ModifierType::SHIFT_MASK) {
                0.01
            } else {
                0.001
            };
            if let Some(value) = ui.numeric_value(target) {
                ui.numeric_preview(
                    target,
                    value
                        + if matches!(key, gdk::Key::Left | gdk::Key::Down) {
                            -step
                        } else {
                            step
                        },
                );
                ui.sync_curve_numeric(target);
            }
            glib::Propagation::Stop
        });
        let weak = Rc::downgrade(self);
        keys.connect_key_released(move |_, key, _, _| {
            if matches!(
                key,
                gdk::Key::Left | gdk::Key::Right | gdk::Key::Up | gdk::Key::Down
            ) {
                if let Some(ui) = weak.upgrade() {
                    ui.numeric_finish(
                        NumericTarget::CurvePoint {
                            tab,
                            layer,
                            at,
                            id,
                            scope,
                            channel,
                            point: selected_point.get(),
                            coordinate: 1,
                        },
                        true,
                        false,
                    );
                }
            }
        });
        plot.add_controller(keys);
        for (point, node) in scopes[scope][channel].nodes.iter().enumerate() {
            let summary = body(&curve_point_summary(
                point,
                scopes[scope][channel].nodes.len(),
                *node,
            ));
            summary.set_widget_name(&format!("curve-point-summary-{point}"));
            host.append(&summary);
            for (coordinate, value) in node.iter().enumerate() {
                self.numeric(
                    host,
                    NumericTarget::CurvePoint {
                        tab,
                        layer,
                        at,
                        id: operation.id,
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
                        step: 0.001,
                    },
                    None,
                    editable
                        && (coordinate == 1
                            || (point > 0 && point + 1 < scopes[scope][channel].nodes.len())),
                );
            }
        }
        let remove = gtk::DropDown::from_strings(
            &(1..scopes[scope][channel].nodes.len() - 1)
                .map(|p| format!("Point {}", p + 1))
                .collect::<Vec<_>>()
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
        );
        remove.set_tooltip_text(Some(
            "Interior point to remove; endpoint inputs remain fixed",
        ));
        host.append(&remove);
        let interval = gtk::DropDown::from_strings(
            &(0..scopes[scope][channel].nodes.len() - 1)
                .map(|i| format!("Interval {} → {}", i + 1, i + 2))
                .collect::<Vec<_>>()
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
        );
        interval.set_tooltip_text(Some("Add Point inserts at the midpoint of this interval; output uses the numeric value below."));
        host.append(&interval);
        let output = gtk::SpinButton::with_range(-4., 4., 0.001);
        output.set_digits(3);
        output.set_value(0.5);
        output.set_tooltip_text(Some(
            "New point output · no interpolation is performed by the UI",
        ));
        output.update_property(&[gtk::accessible::Property::Label("New curve point output")]);
        host.append(&output);
        for label in ["Add Point", "Remove Point", "Reset current curve"] {
            let button = gtk::Button::with_label(label);
            button.set_sensitive(
                editable
                    && (label != "Add Point" || scopes[scope][channel].nodes.len() < 64)
                    && (label != "Remove Point" || scopes[scope][channel].nodes.len() > 2),
            );
            button.set_tooltip_text(Some("Add inserts at the selected interval midpoint with the numeric output; Remove uses the interior point selector; maximum 64 points."));
            host.append(&button);
            let weak = Rc::downgrade(self);
            let remove = remove.clone();
            let id = operation.id;
            let interval = interval.clone();
            let output = output.clone();
            button.connect_clicked(move |_| {
                if let Some(ui) = weak.upgrade() {
                    if ui.tabs.borrow().active != Some(tab) {
                        return;
                    }
                    let point = remove.selected() as usize + 1;
                    output.update();
                    let output_value = output.value() as f32;
                    let interval_index = interval.selected() as usize;
                    ui.edit(
                        move |s| {
                            let mut op =
                                s.curve_operation(at, id).ok_or(CoreError::StalePreimage)?;
                            let OperationKind::Curves { scopes } = &mut op.kind else {
                                return Err(CoreError::StalePreimage);
                            };
                            let curve = &mut scopes[scope][channel];
                            match label {
                                "Reset current curve" => *curve = Curve::default(),
                                "Remove Point" => {
                                    if point == 0 || point + 1 >= curve.nodes.len() {
                                        return Err(CoreError::InvalidParameter(
                                            "select interior curve point",
                                        ));
                                    }
                                    curve.nodes.remove(point);
                                }
                                _ => {
                                    if curve.nodes.len() >= 64 {
                                        return Err(CoreError::InvalidParameter("64 point limit"));
                                    }
                                    let i = interval_index;
                                    if i + 1 >= curve.nodes.len() {
                                        return Err(CoreError::InvalidParameter("curve interval"));
                                    }
                                    let x = (curve.nodes[i][0] + curve.nodes[i + 1][0]) / 2.;
                                    if x - curve.nodes[i][0] < 0.000001
                                        || curve.nodes[i + 1][0] - x < 0.000001
                                    {
                                        return Err(CoreError::InvalidParameter(
                                            "curve interval needs 0.000001 separation",
                                        ));
                                    }
                                    curve.nodes.insert(i + 1, [x, output_value]);
                                }
                            }
                            op.kind.validate()?;
                            let instance =
                                s.operations().and_then(|ops| ops.get(at).map(|op| op.id));
                            s.preview_photo(11, instance, op.kind)?;
                            s.commit()
                        },
                        true,
                    );
                }
            });
        }
        let numbers = gtk::Box::new(gtk::Orientation::Vertical, 6);
        while let Some(child) = expander.next_sibling() {
            host.remove(&child);
            numbers.append(&child);
        }
        expander.set_child(None::<&gtk::Widget>);
        host.remove(&expander);
        self.mount_curves(&panel, &numbers, &plot);
        host.append(&body(
            "Curve scope, channel and point values are in the Curves instrument.",
        ));
    }
    pub(super) fn numeric(
        self: &Rc<Self>,
        host: &gtk::Box,
        target: NumericTarget,
        p: editor::Parameter,
        subset: Option<(f64, f64)>,
        editable: bool,
    ) -> gtk::Label {
        let photo = matches!(target, NumericTarget::Photo { .. });
        let box_ = gtk::Box::new(gtk::Orientation::Vertical, if photo { 0 } else { 2 });
        box_.add_css_class("parameter-row");
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        let label = gtk::Label::new(Some(&p.label));
        label.set_xalign(0.);
        label.set_wrap(!photo);
        if photo {
            label.set_ellipsize(gtk::pango::EllipsizeMode::End);
            label.set_tooltip_text(Some(&p.label));
        }
        label.set_hexpand(true);
        row.append(&label);
        let spin = gtk::SpinButton::with_range(p.low, p.high, p.step);
        let error_note = (photo || matches!(target, NumericTarget::CurvePoint { .. })).then(|| {
            let note = body("");
            note.add_css_class("numeric-error");
            note.set_visible(false);
            let note_weak = note.downgrade();
            spin.connect_css_classes_notify(move |spin| {
                if let Some(note) = note_weak.upgrade() {
                    let rejected = spin.has_css_class("error");
                    note.set_text(if rejected {
                        "Value was not applied: check the range and related values."
                    } else {
                        ""
                    });
                    note.set_visible(rejected);
                }
            });
            note
        });
        spin.set_digits(6);
        spin.set_update_policy(gtk::SpinButtonUpdatePolicy::IfValid);
        let low = p.low;
        let high = p.high;
        let weak = Rc::downgrade(self);
        // GTK may emit only output when the adjustment is unchanged.
        // Scalar parsing must not clear an operation-level error.
        spin.connect_input(move |spin| match spin.text().parse::<f64>() {
            Ok(value)
                if value.is_finite()
                    && value >= low
                    && value <= high
                    && weak
                        .upgrade()
                        .is_some_and(|ui| ui.numeric_preview(target, value)) =>
            {
                spin.remove_css_class("error");
                Some(Ok(value))
            }
            _ => {
                spin.add_css_class("error");
                Some(Err(()))
            }
        });
        if let NumericTarget::Operation { id, parameter, .. } = target {
            spin.set_widget_name(&format!("adjustment-value-{id:?}-{parameter}"));
        } else if let NumericTarget::Photo {
            family, parameter, ..
        } = target
        {
            spin.set_widget_name(&format!("photo-value-{family}-{parameter}"));
        } else if let NumericTarget::CurvePoint {
            point, coordinate, ..
        } = target
        {
            spin.set_widget_name(&format!("curve-point-{point}-{coordinate}"));
        }
        spin.set_width_chars(7);
        if photo {
            spin.set_width_chars(5);
            spin.set_max_width_chars(5);
            gtk::prelude::EditableExt::set_alignment(&spin, 1.);
        }
        spin.connect_output(move |spin| {
            // IfValid still emits output for the previous adjustment after
            // rejected input. Keep that text until corrected or cancelled.
            if spin.has_css_class("error") {
                return glib::Propagation::Stop;
            }
            // Output must round-trip core precision. The native numeric
            // insertion filter otherwise rejects text beyond `digits`.
            let numeric = spin.is_numeric();
            spin.set_numeric(false);
            spin.set_text(&numeric_text(
                spin.value(),
                matches!(target, NumericTarget::Opacity { .. }),
            ));
            spin.set_numeric(numeric);
            glib::Propagation::Stop
        });
        spin.set_value(p.value);
        spin.add_css_class("numeric");
        spin.set_sensitive(editable);
        spin.set_tooltip_text(Some(&format!(
            "{} · {} to {} · Enter commits, Escape restores",
            p.label, p.low, p.high
        )));
        spin.update_property(&[gtk::accessible::Property::Label(&p.label)]);
        row.append(&spin);
        box_.append(&row);
        let syncing = Rc::new(Cell::new(false));
        let weak = Rc::downgrade(self);
        let sync = syncing.clone();
        spin.connect_value_changed(move |spin| {
            // GTK also emits value-changed for the previous adjustment when
            // rejecting input. Only input validation may clear that error.
            if sync.get() || spin.has_css_class("error") {
                return;
            }
            if let Some(ui) = weak.upgrade() {
                if !ui.numeric_preview(target, spin.value()) {
                    spin.add_css_class("error");
                    if let Some(value) = ui.numeric_value(target) {
                        sync.set(true);
                        spin.set_value(value);
                        sync.set(false);
                    }
                } else {
                    spin.remove_css_class("error");
                }
            }
        });
        let weak = Rc::downgrade(self);
        spin.connect_activate(move |spin| {
            if let Some(ui) = weak.upgrade() {
                spin.update();
                if spin.has_css_class("error") {
                    return;
                }
                ui.numeric_finish(target, true, false);
            }
        });
        let focus = gtk::EventControllerFocus::new();
        let weak = Rc::downgrade(self);
        let spin_weak = spin.downgrade();
        focus.connect_leave(move |_| {
            if let Some(ui) = weak.upgrade() {
                if let Some(spin) = spin_weak.upgrade() {
                    spin.update();
                    if spin.has_css_class("error") {
                        return;
                    }
                }
                ui.numeric_finish(target, true, false);
            }
        });
        spin.add_controller(focus);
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
        if let Some((lo, hi)) = subset {
            let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, lo, hi, p.step);
            if let NumericTarget::Photo {
                family, parameter, ..
            } = target
            {
                scale.set_widget_name(&format!("photo-scale-{family}-{parameter}"));
            }
            scale.set_draw_value(false);
            scale.set_value(p.value.clamp(lo, hi));
            scale.set_sensitive(editable);
            scale.update_property(&[gtk::accessible::Property::Label(&p.label)]);
            let range_hint = gtk::Label::new(Some("Outside slider range"));
            range_hint.add_css_class("quick-range-hint");
            range_hint.set_visible(false);
            let quick_range = |spin: &gtk::SpinButton, scale: &gtk::Scale| {
                let bounds = scale.adjustment();
                if !(bounds.lower()..=bounds.upper()).contains(&spin.value()) {
                    scale.add_css_class("outside-quick-range");
                    scale.set_tooltip_text(Some("Outside slider range"));
                    scale.update_property(&[gtk::accessible::Property::Description(
                        "Outside slider range",
                    )]);
                } else {
                    scale.remove_css_class("outside-quick-range");
                    scale.set_tooltip_text(Some("Quick slider range"));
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
                    spin.set_value(scale.value());
                    spin.emit_by_name::<bool>("output", &[]);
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
                    scale.set_value(spin.value().clamp(adjustment.lower(), adjustment.upper()));
                    quick_range(spin, &scale);
                    sync.set(previous);
                }
            });
            let events = gtk::EventControllerLegacy::new();
            events.set_propagation_phase(gtk::PropagationPhase::Capture);
            let weak = Rc::downgrade(self);
            events.connect_event(move |_, event| {
                if matches!(
                    event.event_type(),
                    gdk::EventType::ButtonRelease | gdk::EventType::TouchEnd
                ) {
                    let weak = weak.clone();
                    glib::idle_add_local_once(move || {
                        if let Some(ui) = weak.upgrade() {
                            ui.numeric_finish(target, true, false);
                        }
                    });
                } else if event.event_type() == gdk::EventType::TouchCancel {
                    if let Some(ui) = weak.upgrade() {
                        ui.numeric_finish(target, false, true);
                    }
                }
                glib::Propagation::Proceed
            });
            scale.add_controller(events);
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
            let weak = Rc::downgrade(self);
            keys.connect_key_released(move |_, key, _, _| {
                if matches!(
                    key,
                    gdk::Key::Left
                        | gdk::Key::Right
                        | gdk::Key::Up
                        | gdk::Key::Down
                        | gdk::Key::Home
                        | gdk::Key::End
                        | gdk::Key::Page_Up
                        | gdk::Key::Page_Down
                ) {
                    if let Some(ui) = weak.upgrade() {
                        ui.numeric_finish(target, true, false);
                    }
                }
            });
            scale.add_controller(keys);
            let slider_lane = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            scale.set_hexpand(true);
            slider_lane.append(&scale);
            slider_lane.append(&range_hint);
            box_.append(&slider_lane);
        }
        if let Some(note) = error_note {
            box_.append(&note);
        }
        host.append(&box_);
        label
    }
    fn cancel_numeric_field(
        self: &Rc<Self>,
        target: NumericTarget,
        spin: &gtk::SpinButton,
        syncing: &Cell<bool>,
    ) {
        self.numeric_finish(target, false, false);
        if let Some(value) = self.numeric_value(target) {
            let previous = syncing.replace(true);
            spin.remove_css_class("error");
            spin.set_value(value);
            spin.emit_by_name::<bool>("output", &[]);
            syncing.set(previous);
        }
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
        let Some((node, count)) = current_point else {
            return;
        };
        let name = format!("curve-point-{point}-{coordinate}");
        let summary_name = format!("curve-point-summary-{point}");
        for widget in widgets(self.curve_host.upcast_ref()) {
            let widget_name = widget.widget_name();
            if widget_name == name {
                if let Some(spin) = widget.downcast_ref::<gtk::SpinButton>() {
                    let previous = self.rebuilding_inspector.replace(true);
                    spin.remove_css_class("error");
                    spin.set_value(f64::from(node[coordinate]));
                    spin.emit_by_name::<bool>("output", &[]);
                    self.rebuilding_inspector.set(previous);
                }
            } else if widget_name == summary_name {
                if let Some(summary) = widget.downcast_ref::<gtk::Label>() {
                    summary.set_text(&curve_point_summary(point, count, node));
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
    fn photo_slider_ranges(&self, target: NumericTarget, restore: bool) {
        let NumericTarget::Photo {
            tab,
            layer,
            family,
            instance,
            ..
        } = target
        else {
            return;
        };
        if !matches!(family, 5 | 7) {
            return;
        }
        let kind = self
            .tabs
            .borrow()
            .active()
            .filter(|active| active.id == tab)
            .and_then(|t| t.session.as_ref())
            .filter(|session| session.selected == Some(layer))
            .and_then(|s| s.photo_operation(family, instance).ok())
            .map(|(_, op)| op.kind);
        let Some(kind) = kind else { return };
        let previous = self.rebuilding_inspector.replace(true);
        let scale_prefix = format!("photo-scale-{family}-");
        let spin_prefix = format!("photo-value-{family}-");
        let parameters = editor::parameters(&kind);
        for widget in widgets(self.inspector.upcast_ref()) {
            if let Some(scale) = widget.downcast_ref::<gtk::Scale>() {
                if let Some(index) = scale
                    .widget_name()
                    .strip_prefix(&scale_prefix)
                    .and_then(|s| s.parse::<usize>().ok())
                {
                    let (lo, hi) = editor::slider_range(&kind, index);
                    scale.set_range(lo, hi);
                    if restore {
                        scale.set_value(parameters[index].value);
                    }
                }
            } else if restore {
                if let Some(spin) = widget.downcast_ref::<gtk::SpinButton>() {
                    if let Some(index) = spin
                        .widget_name()
                        .strip_prefix(&spin_prefix)
                        .and_then(|s| s.parse::<usize>().ok())
                    {
                        spin.remove_css_class("error");
                        spin.set_value(parameters[index].value);
                        spin.emit_by_name::<bool>("output", &[]);
                        self.clear_numeric_error(NumericTarget::Photo {
                            tab,
                            layer,
                            family,
                            instance,
                            parameter: index,
                        });
                    }
                }
            }
        }
        self.rebuilding_inspector.set(previous);
    }
    fn numeric_preview(self: &Rc<Self>, target: NumericTarget, value: f64) -> bool {
        if self.rebuilding_inspector.get() {
            return true;
        }
        if self.tabs.borrow().active != Some(target.tab()) {
            return false;
        }
        if self.numeric_value(target).is_some_and(|old| match target {
            NumericTarget::Opacity { .. } => (old / 100.) as f32 == (value / 100.) as f32,
            _ => old as f32 == value as f32,
        }) {
            self.clear_numeric_error(target);
            return true;
        }
        let weak = Rc::downgrade(self);
        if self.review_redo_branch(move || {
            if let Some(ui) = weak.upgrade() {
                ui.numeric_preview(target, value);
            }
        }) {
            return false;
        }
        let result = {
            let mut tabs = self.tabs.borrow_mut();
            tabs.active_mut().and_then(|t| t.session.as_mut()).map(|s| {
                if let NumericTarget::Photo {
                    layer,
                    family,
                    instance,
                    parameter,
                    ..
                } = target
                {
                    if s.selected != Some(layer) {
                        return Err(CoreError::StalePreimage);
                    }
                    let (_, mut op) = s.photo_operation(family, instance)?;
                    editor::set_parameter(&mut op.kind, parameter, value as f32)?;
                    let committed = s.document.snapshot().state_id;
                    let was_draft = s.has_draft();
                    let was_neutral = s.snapshot().state_id == committed;
                    s.preview_photo(family, instance, op.kind)?;
                    return Ok(!was_draft || was_neutral != (s.snapshot().state_id == committed));
                }
                let command = target.command(s, value)?;
                if let (
                    NumericTarget::CurvePoint { id, .. },
                    EditCommand::SetOperation { operation, .. },
                ) = (target, &command)
                {
                    let saved = s.document.snapshot().state;
                    let present = s
                        .selected
                        .and_then(|layer| saved.layer(layer).ok())
                        .is_some_and(|layer| match &layer.kind {
                            LayerKind::Raster { ops, .. } | LayerKind::Adjustment { ops } => {
                                ops.iter().any(|op| op.id == id)
                            }
                            _ => false,
                        });
                    if !present {
                        return s
                            .preview_photo(11, None, operation.kind.clone())
                            .map(|()| true);
                    }
                }
                s.begin(match target {
                    NumericTarget::Opacity { .. } => "Layer opacity",
                    _ => "Adjustment",
                })?;
                s.update(command).map(|()| true)
            })
        };
        match result {
            Some(Ok(refresh)) => {
                self.clear_numeric_error(target);
                self.photo_slider_ranges(target, false);
                self.draft_opacity
                    .set(matches!(target, NumericTarget::Opacity { .. }));
                self.schedule_active();
                if refresh {
                    self.refresh(false);
                }
                self.inspector.queue_draw();
                for widget in super::instruments::curve_plots(&self.curve_host) {
                    widget.queue_draw();
                }
                true
            }
            Some(Err(e)) => {
                self.message(&format!(
                    "Value was not applied: {e}. The last valid value is retained."
                ));
                self.numeric_error.set(Some(target));
                self.refresh(false);
                false
            }
            None => false,
        }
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
    fn numeric_finish(self: &Rc<Self>, target: NumericTarget, commit: bool, rebuild: bool) {
        if self.rebuilding_inspector.get() {
            return;
        }
        if commit && self.has_invalid_photo_input() {
            return;
        }
        let eligible = {
            let tabs = self.tabs.borrow();
            tabs.active()
                .filter(|t| t.id == target.tab())
                .and_then(|t| t.session.as_ref())
                .is_some_and(|s| s.has_draft())
        };
        if eligible {
            self.edit(
                move |s| if commit { s.commit() } else { s.cancel() },
                rebuild,
            );
        }
        if !commit {
            self.clear_numeric_error(target);
            self.photo_slider_ranges(target, true);
        }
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
    fn numeric_text_roundtrips_core_precision_without_focus_edits() {
        for value in [0., 0.1, 1.2345678, 0.0000000000001, f32::MIN_POSITIVE, 20.] {
            let text = numeric_text(f64::from(value), false);
            assert_eq!(text.parse::<f32>().unwrap(), value);
            let percent = f64::from(value) * 100.;
            assert_eq!(
                (numeric_text(percent, true).parse::<f64>().unwrap() / 100.) as f32,
                value
            );
        }
        assert_eq!(numeric_text(f64::from(0.7f32) * 100., true), "70");
    }
}
