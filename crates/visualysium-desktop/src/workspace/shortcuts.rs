use super::inspector::{body, heading};
use super::tools::unavailable;
use super::*;

impl Workspace {
    pub(super) fn action_keys(&self, action: &actions::Action) -> Vec<String> {
        self.shortcut_overrides
            .borrow()
            .get(action.id)
            .cloned()
            .unwrap_or_else(|| action.keys.iter().map(|k| (*k).to_owned()).collect())
    }
    pub(super) fn binding_label(&self, action: &actions::Action) -> String {
        self.action_keys(action)
            .iter()
            .filter_map(gtk::accelerator_parse)
            .map(|(k, m)| gtk::accelerator_get_label(k, m).to_string())
            .collect::<Vec<_>>()
            .join(" / ")
    }
    pub(super) fn shortcuts_dialog(self: &Rc<Self>) {
        let (dialog, content, _) = self.workflow_window("Shortcuts", 880, 680);
        content.append(&body("Changes apply until you quit."));
        content.append(&body("Action / Default / Current / Context. Native text and IME editing, including Ctrl+A/C/V/Z and ordinary navigation, retain priority."));
        let search = gtk::SearchEntry::new();
        search.set_placeholder_text(Some("Filter by action, context or key"));
        content.append(&search);
        let list = gtk::ListBox::new();
        list.set_selection_mode(gtk::SelectionMode::None);
        list.set_widget_name("shortcut-list");
        content.append(&list);
        self.shortcut_rows(&dialog, &list, &search);
        let weak = Rc::downgrade(self);
        let d = dialog.downgrade();
        let l = list.downgrade();
        search.connect_search_changed(move |s| {
            if let (Some(ui), Some(d), Some(l)) = (weak.upgrade(), d.upgrade(), l.upgrade()) {
                ui.shortcut_rows(&d, &l, s);
            }
        });
        let reset = gtk::Button::with_label("Reset all session overrides…");
        content.append(&reset);
        let weak = Rc::downgrade(self);
        let d = dialog.downgrade();
        let l = list.downgrade();
        let s = search.downgrade();
        reset.connect_clicked(move |_| {
            let (Some(ui), Some(d)) = (weak.upgrade(), d.upgrade()) else { return; };
            let count = ui.shortcut_overrides.borrow().len();
            let confirmation = adw::MessageDialog::new(Some(&d), Some("Reset all shortcut overrides?"), Some(&format!("Restore defaults for {count} customized actions. Document content is unchanged.")));
            confirmation.add_responses(&[("cancel", "Cancel"), ("reset", "Reset All")]); confirmation.set_close_response("cancel"); confirmation.set_default_response(Some("cancel"));
            let weak = Rc::downgrade(&ui); let d = d.downgrade(); let l = l.clone(); let s = s.clone();
            confirmation.connect_response(None, move |_, response| {
                if response == "reset" { if let (Some(ui), Some(d), Some(l), Some(s)) = (weak.upgrade(), d.upgrade(), l.upgrade(), s.upgrade()) { ui.shortcut_overrides.borrow_mut().clear(); ui.shortcut_rows(&d, &l, &s); } }
            }); confirmation.present();
        });
        unavailable(
            &content,
            "Import / Export local bindings",
            "No binding-file validation or persistence service is connected. No new configuration format has been introduced.",
        );
        dialog.present();
    }
    fn shortcut_rows(
        self: &Rc<Self>,
        dialog: &adw::Window,
        list: &gtk::ListBox,
        search: &gtk::SearchEntry,
    ) {
        self.refresh_main_menu();
        while let Some(child) = list.first_child() {
            list.remove(&child);
        }
        let query = search.text().to_lowercase();
        for action in INVENTORY {
            let default_shortcut = action.shortcut_label();
            let current = self.binding_label(action);
            if !format!(
                "{} {} {} {}",
                action.label, action.context, default_shortcut, current
            )
            .to_lowercase()
            .contains(&query)
            {
                continue;
            }
            let row = gtk::Box::new(gtk::Orientation::Vertical, 8);
            row.set_margin_top(8);
            row.set_margin_bottom(8);
            row.append(&heading(action.label));
            row.append(&body(&format!(
                "Default: {} · Current: {}{} · {}",
                if default_shortcut.is_empty() {
                    "Unbound"
                } else {
                    default_shortcut.as_ref()
                },
                if current.is_empty() {
                    "Unbound"
                } else {
                    &current
                },
                if self.shortcut_overrides.borrow().contains_key(action.id) {
                    " · Custom"
                } else {
                    ""
                },
                action.context
            )));
            if let Some(reason) = self.reason(action.id) {
                row.append(&body(&format!("Currently unavailable: {reason}")));
            }
            let controls = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            for (label, operation) in [("Record / Edit…", 0), ("Clear", 1), ("Reset action", 2)] {
                let b = gtk::Button::with_label(label);
                b.update_property(&[gtk::accessible::Property::Label(&format!(
                    "{label} {}",
                    action.label
                ))]);
                let weak = Rc::downgrade(self);
                let d = dialog.downgrade();
                let l = list.downgrade();
                let s = search.downgrade();
                b.connect_clicked(move |_| {
                    if let (Some(ui), Some(d), Some(l), Some(s)) =
                        (weak.upgrade(), d.upgrade(), l.upgrade(), s.upgrade())
                    {
                        match operation {
                            1 => {
                                ui.shortcut_overrides.borrow_mut().insert(action.id, vec![]);
                                ui.shortcut_rows(&d, &l, &s);
                            }
                            2 => ui.install_binding(&d, &l, &s, action.id, None),
                            _ => ui.capture_binding(&d, &l, &s, action.id),
                        }
                    }
                });
                controls.append(&b);
            }
            row.append(&controls);
            list.append(&row);
        }
    }
    fn capture_binding(
        self: &Rc<Self>,
        parent: &adw::Window,
        list: &gtk::ListBox,
        search: &gtk::SearchEntry,
        id: &'static str,
    ) {
        let dialog = adw::MessageDialog::new(
            Some(parent),
            Some("Press shortcut"),
            Some(&format!(
                "{} · Escape cancels. Bare modifier keys are ignored. Existing bindings remain until a valid shortcut is accepted.",
                actions::get(id).label
            )),
        );
        dialog.add_responses(&[("cancel", "Cancel")]);
        dialog.set_close_response("cancel");
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let d = dialog.downgrade();
        let p = parent.downgrade();
        let l = list.downgrade();
        let s = search.downgrade();
        let weak = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, key, _, modifiers| {
            if key == gdk::Key::Escape { if let Some(d) = d.upgrade() { d.close(); } return glib::Propagation::Stop; }
            if matches!(key, gdk::Key::Shift_L | gdk::Key::Shift_R | gdk::Key::Control_L | gdk::Key::Control_R | gdk::Key::Alt_L | gdk::Key::Alt_R | gdk::Key::Super_L | gdk::Key::Super_R | gdk::Key::Meta_L | gdk::Key::Meta_R | gdk::Key::ISO_Level3_Shift) { return glib::Propagation::Stop; }
            let mods = modifiers & gtk::accelerator_get_default_mod_mask();
            if let (Some(ui), Some(d), Some(p), Some(l), Some(s)) = (weak.upgrade(), d.upgrade(), p.upgrade(), l.upgrade(), s.upgrade()) {
                let name = gtk::accelerator_name(key.to_lower(), mods).to_string();
                if gtk::accelerator_parse(&name).is_none() || !gtk::accelerator_valid(key, mods) {
                    d.set_body("Invalid shortcut. Press a valid key combination; the existing binding is unchanged.");
                } else { d.close(); ui.install_binding(&p, &l, &s, id, Some(vec![name])); }
            }
            glib::Propagation::Stop
        });
        dialog.add_controller(keys);
        dialog.present();
    }
    fn install_binding(
        self: &Rc<Self>,
        parent: &adw::Window,
        list: &gtk::ListBox,
        search: &gtk::SearchEntry,
        id: &'static str,
        new: Option<Vec<String>>,
    ) {
        let proposed = new.clone().unwrap_or_else(|| {
            actions::get(id)
                .keys
                .iter()
                .map(|s| s.to_string())
                .collect()
        });
        let conflicts = INVENTORY
            .iter()
            .filter(|a| a.id != id && bindings_overlap(&self.action_keys(a), &proposed))
            .map(|a| a.id)
            .collect::<Vec<_>>();
        if conflicts.is_empty() {
            if let Some(new) = new {
                self.shortcut_overrides.borrow_mut().insert(id, new);
            } else {
                self.shortcut_overrides.borrow_mut().remove(id);
            }
            self.shortcut_rows(parent, list, search);
            return;
        }
        let names = conflicts
            .iter()
            .map(|id| actions::get(id).label)
            .collect::<Vec<_>>()
            .join(", ");
        let dialog = adw::MessageDialog::new(
            Some(parent),
            Some("Shortcut conflict"),
            Some(&format!(
                "Conflicts with {names}. These actions share the window dispatcher, so their scopes overlap. Replace / Unbind Other assigns the proposed binding and unbinds those actions atomically. Cancel keeps every existing binding."
            )),
        );
        dialog.add_responses(&[
            ("cancel", "Cancel"),
            ("replace", "Replace"),
            ("unbind", "Unbind Other"),
        ]);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        let weak = Rc::downgrade(self);
        let p = parent.downgrade();
        let l = list.downgrade();
        let s = search.downgrade();
        dialog.connect_response(None, move |_, response| {
            if ["replace", "unbind"].contains(&response) {
                if let (Some(ui), Some(p), Some(l), Some(s)) =
                    (weak.upgrade(), p.upgrade(), l.upgrade(), s.upgrade())
                {
                    {
                        let mut map = ui.shortcut_overrides.borrow_mut();
                        for other in &conflicts {
                            map.insert(other, vec![]);
                        }
                        map.insert(id, proposed.clone());
                    }
                    ui.shortcut_rows(&p, &l, &s);
                }
            }
        });
        dialog.present();
    }
}
fn bindings_overlap(a: &[String], b: &[String]) -> bool {
    a.iter().filter_map(gtk::accelerator_parse).any(|(k, m)| {
        b.iter()
            .filter_map(gtk::accelerator_parse)
            .any(|(other, mods)| k.to_lower() == other.to_lower() && m == mods)
    })
}
