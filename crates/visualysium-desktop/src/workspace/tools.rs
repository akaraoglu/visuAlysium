//! Native, window-local tool controls. Only typed Core commands change a document.
use super::inspector::{body, heading};
use super::*;

/// Map the canvas reference rectangle to a quadrilateral, then use Core's
/// numerical validation (including poles and condition) before any edit.
fn quad_transform(size: [u32; 2], p: [[f64; 2]; 4]) -> Result<Homography, CoreError> {
    let [w, h] = size.map(f64::from);
    if w == 0. || h == 0. || p.iter().flatten().any(|v| !v.is_finite()) {
        return Err(CoreError::InvalidParameter("transform coordinates"));
    }
    let [a, b, c, d] = p;
    let dx = a[0] - b[0] + c[0] - d[0];
    let dy = a[1] - b[1] + c[1] - d[1];
    let (g, k) = if dx.abs() < 1e-12 && dy.abs() < 1e-12 {
        (0., 0.)
    } else {
        let u = [b[0] - c[0], b[1] - c[1]];
        let v = [d[0] - c[0], d[1] - c[1]];
        let det = u[0] * v[1] - v[0] * u[1];
        if det.abs() < 1e-12 {
            return Err(CoreError::InvalidParameter("degenerate transform corners"));
        }
        ((dx * v[1] - v[0] * dy) / det, (u[0] * dy - dx * u[1]) / det)
    };
    let transform = Homography::new([
        (b[0] - a[0] + g * b[0]) / w,
        (d[0] - a[0] + k * d[0]) / h,
        a[0],
        (b[1] - a[1] + g * b[1]) / w,
        (d[1] - a[1] + k * d[1]) / h,
        a[1],
        g / w,
        k / h,
        1.,
    ])?;
    transform.validate_bounds(size[0], size[1])?;
    Ok(transform)
}

#[cfg(test)]
mod geometry_tests {
    use super::*;
    #[test]
    fn corners_map_reference_and_reject_degenerate_or_crossing_quads() {
        let size = [32, 24];
        let reference = [[0., 0.], [32., 0.], [32., 24.], [0., 24.]];
        assert_eq!(
            quad_transform(size, reference).unwrap(),
            Homography::default()
        );
        for corners in [
            [[2., 3.], [66., 3.], [66., 15.], [2., 15.]],
            [[3., 2.], [28., 4.], [30., 21.], [1., 23.]],
        ] {
            let h = quad_transform(size, corners).unwrap();
            let m = h.matrix();
            for (p, expected) in reference.into_iter().zip(corners) {
                let z = m[6] * p[0] + m[7] * p[1] + m[8];
                let actual = [
                    (m[0] * p[0] + m[1] * p[1] + m[2]) / z,
                    (m[3] * p[0] + m[4] * p[1] + m[5]) / z,
                ];
                for i in 0..2 {
                    assert!((actual[i] - expected[i]).abs() < 1e-9);
                }
            }
        }
        assert!(quad_transform(size, [[0.; 2]; 4]).is_err());
        assert!(quad_transform(size, [[0., 0.], [32., 24.], [32., 0.], [0., 24.]]).is_err());
        assert!(quad_transform(size, [[f64::NAN; 2]; 4]).is_err());
    }
}

#[derive(Clone)]
pub(super) struct TextDraft {
    text: String,
    numbers: Vec<f64>,
    choices: Vec<(Vec<String>, u32)>,
    entries: Vec<String>,
    fonts: Vec<Option<gtk::pango::FontDescription>>,
    colours: Vec<gdk::RGBA>,
}
pub(super) const TOOLS: &[(&str, &str, &str)] = &[
    ("navigate", "Move / Navigate", "input-mouse-symbolic"),
    ("photography", "Photo Edit", "camera-photo-symbolic"),
    ("curves", "Curves", "document-edit-symbolic"),
    ("crop", "Crop", "edit-cut-symbolic"),
    (
        "rotate",
        "Rotate / Flip / Straighten",
        "object-rotate-right-symbolic",
    ),
    ("resize", "Resize", "view-fullscreen-symbolic"),
    (
        "transform",
        "Affine / Perspective",
        "object-flip-horizontal-symbolic",
    ),
    ("masks", "Layers / Masks", "view-list-symbolic"),
    ("marquee", "Marquee selection", "selection-mode-symbolic"),
    ("freehand", "Freehand / Polygon", "document-edit-symbolic"),
    ("contiguous", "Contiguous selection", "edit-find-symbolic"),
    ("brush", "Brush", "document-edit-symbolic"),
    ("eraser", "Eraser", "edit-clear-symbolic"),
    ("gradient", "Gradient", "color-select-symbolic"),
    ("clone", "Clone", "edit-copy-symbolic"),
    ("heal", "Heal", "tools-check-spelling-symbolic"),
    ("sampler", "Colour sampler", "color-select-symbolic"),
    ("text", "Editable text", "insert-text-symbolic"),
];
pub(super) const RAIL: &[&str] = &[
    "navigate",
    "photography",
    "crop",
    "rotate",
    "resize",
    "transform",
];
pub(super) fn rail_label(id: &str) -> &str {
    match id {
        "navigate" => "Move",
        "photography" => "Photo Edit",
        "rotate" => "Rotate",
        "transform" => "Transform",
        "masks" => "Layers",
        "marquee" => "Rectangle",
        "freehand" => "Freehand",
        "contiguous" => "By colour",
        "sampler" => "Colour",
        "text" => "Text",
        _ => TOOLS
            .iter()
            .find(|(tool, _, _)| *tool == id)
            .map_or(id, |(_, label, _)| label),
    }
}
pub(super) fn number(
    panel: &gtk::Box,
    label: &str,
    low: f64,
    high: f64,
    value: f64,
    step: f64,
) -> gtk::SpinButton {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let text = gtk::Label::new(Some(label));
    text.set_xalign(0.);
    text.set_hexpand(true);
    text.set_wrap(true);
    let spin = gtk::SpinButton::with_range(low, high, step);
    spin.set_widget_name(label);
    spin.set_digits(if step >= 1. {
        0
    } else if step < 0.001 {
        6
    } else {
        3
    });
    spin.set_width_chars(7);
    spin.set_value(value);
    spin.set_update_policy(gtk::SpinButtonUpdatePolicy::IfValid);
    spin.connect_input(move |spin| match spin.text().parse::<f64>() {
        Ok(value) if value.is_finite() && value >= low && value <= high => {
            spin.remove_css_class("error");
            Some(Ok(value))
        }
        _ => {
            spin.add_css_class("error");
            Some(Err(()))
        }
    });
    spin.set_tooltip_text(Some(&format!("{label} · {low} to {high}")));
    spin.update_property(&[gtk::accessible::Property::Label(label)]);
    row.append(&text);
    row.append(&spin);
    panel.append(&row);
    spin
}
pub(super) fn choice(panel: &gtk::Box, label: &str, values: &[&str]) -> gtk::DropDown {
    panel.append(&body(label));
    let dropdown = gtk::DropDown::from_strings(values);
    dropdown.set_tooltip_text(Some(label));
    dropdown.update_property(&[gtk::accessible::Property::Label(label)]);
    panel.append(&dropdown);
    dropdown
}
pub(super) fn check(panel: &gtk::Box, label: &str, active: bool) -> gtk::CheckButton {
    let check = gtk::CheckButton::with_label(label);
    check.set_active(active);
    panel.append(&check);
    check
}
pub(super) fn unavailable(panel: &gtk::Box, label: &str, reason: &str) {
    let button = gtk::Button::with_label(label);
    if let Some(label) = button.child().and_downcast::<gtk::Label>() {
        label.set_wrap(true);
        label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    }
    button.set_sensitive(false);
    button.set_tooltip_text(Some(reason));
    button.update_property(&[gtk::accessible::Property::Description(reason)]);
    panel.append(&button);
    panel.append(&body(reason));
}
pub(super) fn colour(panel: &gtk::Box, label: &str) -> gtk::ColorDialogButton {
    panel.append(&body(label));
    let dialog = gtk::ColorDialog::builder().with_alpha(true).build();
    let chooser = gtk::ColorDialogButton::new(Some(dialog));
    chooser.update_property(&[gtk::accessible::Property::Label(label)]);
    chooser.set_tooltip_text(Some(
        "sRGB UI colour · scene-linear conversion is unavailable until processing is connected",
    ));
    panel.append(&chooser);
    chooser
}
fn brush(ui: &Rc<Workspace>, panel: &gtk::Box, id: &'static str) {
    let mut groups = Vec::new();
    for label in ["Shape", "Dynamics", "Colour"] {
        let section = gtk::Expander::builder().label(label).expanded(true).build();
        let fields = gtk::Box::new(gtk::Orientation::Vertical, 8);
        section.set_child(Some(&fields));
        panel.append(&section);
        groups.push(fields);
    }
    number(&groups[0], "Diameter (document px)", 1., 4096., 40., 1.);
    number(&groups[0], "Hardness (%)", 0., 100., 70., 1.);
    number(&groups[1], "Opacity (%)", 0., 100., 100., 0.1);
    number(&groups[1], "Flow (%)", 0., 100., 100., 0.1);
    check(&groups[1], "Pressure controls size", false);
    check(&groups[1], "Pressure controls opacity", false);
    colour(&groups[2], "Foreground · sRGB UI swatch");
    colour(&groups[2], "Background · sRGB UI swatch");
    groups[2].append(&body(
        "Working colour readout and colour swap are unavailable.",
    ));
    let line = gtk::Expander::builder()
        .label("Paint Line / numeric path")
        .build();
    let fields = gtk::Box::new(gtk::Orientation::Vertical, 4);
    for label in ["Start x", "Start y", "End x", "End y"] {
        number(&fields, label, 0., 131072., 0., 0.1);
    }
    ui.path_rows(&fields, id, "Ordered path points");
    line.set_child(Some(&fields));
    panel.append(&line);
}
impl Workspace {
    pub(super) fn build_tools(self: &Rc<Self>) {
        if self.tool_pages.child_by_name("navigate").is_some() {
            return;
        }
        for &(id, label, _) in TOOLS {
            let panel = gtk::Box::new(gtk::Orientation::Vertical, 8);
            panel.set_widget_name(&format!("panel-{id}"));
            panel.append(&heading(label));
            match id {
                "navigate" => {
                    panel.append(&body("Choose a tool on the left to edit this image."));
                }
                "photography" | "curves" => {
                    panel.append(&body("Use the Photo tab for direct adjustments and Curves, and History to return to a committed state."));
                }
                "crop" | "rotate" | "resize" => self.geometry_panel(&panel, id),
                "transform" => {
                    let mode = choice(&panel, "Transform", &["Affine", "Perspective"]);
                    let affine = gtk::Box::new(gtk::Orientation::Vertical, 8);
                    let perspective = gtk::Box::new(gtk::Orientation::Vertical, 8);
                    panel.append(&affine);
                    panel.append(&perspective);
                    for label in [
                        "Translation x (px)",
                        "Translation y (px)",
                        "Rotation (degrees)",
                        "Shear x",
                        "Shear y",
                    ] {
                        number(&affine, label, -131072., 131072., 0., 0.1);
                    }
                    number(&affine, "Scale x (%)", -10000., 10000., 100., 0.1);
                    number(&affine, "Scale y (%)", -10000., 10000., 100., 0.1);
                    for label in [
                        "Top left x",
                        "Top left y",
                        "Top right x",
                        "Top right y",
                        "Bottom right x",
                        "Bottom right y",
                        "Bottom left x",
                        "Bottom left y",
                        "Center x",
                        "Center y",
                    ] {
                        number(&perspective, label, -131072., 131072., 0., 0.1);
                    }
                    perspective.set_visible(false);
                    mode.connect_selected_notify(move |mode| {
                        affine.set_visible(mode.selected() == 0);
                        perspective.set_visible(mode.selected() == 1);
                    });
                    let apply = gtk::Button::with_label("Apply transform");
                    panel.append(&apply);
                    let weak = Rc::downgrade(self);
                    apply.connect_clicked(move |_| {
                        if let Some(ui) = weak.upgrade() {
                            if !ui.finish_geometry_numbers("transform") {
                                return;
                            }
                            let points = [
                                ["Top left x", "Top left y"],
                                ["Top right x", "Top right y"],
                                ["Bottom right x", "Bottom right y"],
                                ["Bottom left x", "Bottom left y"],
                            ]
                            .map(|names| names.map(|name| ui.tool_value("transform", name)));
                            ui.geometry_edit("transform", move |s| {
                                let canvas = s.snapshot().state.canvas().clone();
                                let delta = quad_transform([canvas.width, canvas.height], points)?;
                                let prior = s
                                    .selected_layer()
                                    .ok_or(CoreError::InvalidParameter("transform target"))?
                                    .transform;
                                let mut matrix = [0.; 9];
                                for row in 0..3 {
                                    for col in 0..3 {
                                        matrix[row * 3 + col] = (0..3)
                                            .map(|k| {
                                                delta.matrix()[row * 3 + k]
                                                    * prior.matrix()[k * 3 + col]
                                            })
                                            .sum();
                                    }
                                }
                                s.apply_transform(Homography::new(matrix)?)
                            });
                        }
                    });
                    self.geometry_cancel(&panel, "transform");
                }
                "masks" => {
                    let legacy = gtk::Box::new(gtk::Orientation::Vertical, 6);
                    legacy.set_widget_name("legacy-layers");
                    panel.append(&legacy);
                    choice(
                        &panel,
                        "Mask command",
                        &[
                            "White",
                            "Black",
                            "From Selection",
                            "Invert",
                            "Enable / Disable",
                            "Remove",
                            "Edit Mask",
                            "Unlink / Link Position",
                        ],
                    );
                    choice(&panel, "Mask target", &["Layer colour", "Mask coverage"]);
                    unavailable(&panel, "Apply mask command", "Mask resource preparation, target overlays and independent mask transform editing are unavailable.");
                }
                "marquee" | "freehand" | "contiguous" => {
                    choice(
                        &panel,
                        "Combination",
                        &["Replace", "Add", "Subtract", "Intersect"],
                    );
                    if id == "marquee" {
                        choice(&panel, "Shape", &["Rectangle", "Ellipse"]);
                        choice(&panel, "Aspect", &["Free", "Fixed"]);
                        number(&panel, "Aspect ratio", 0.000001, 131072., 1., 0.01);
                    }
                    if id == "freehand" {
                        choice(&panel, "Path", &["Freehand", "Polygon"]);
                        self.path_rows(&panel, id, "Ordered selection points");
                    }
                    if id == "contiguous" {
                        number(&panel, "Tolerance", 0., 1., 0.1, 0.01);
                        choice(
                            &panel,
                            "Sample source",
                            &["Current layer (isolated)", "Merged"],
                        );
                    }
                    for label in [
                        "Selection x / seed x",
                        "Selection y / seed y",
                        "Selection width",
                        "Selection height",
                    ] {
                        number(
                            &panel,
                            label,
                            if label.contains("width") || label.contains("height") {
                                0.
                            } else {
                                -1e7
                            },
                            1e7,
                            0.,
                            0.1,
                        );
                    }
                    number(&panel, "Feather σ (px)", 0., 128., 0., 0.1);
                    number(&panel, "Grow / Shrink radius (px)", 0., 512., 0., 1.);
                    choice(
                        &panel,
                        "Modify",
                        &[
                            "Feather",
                            "Grow",
                            "Shrink",
                            "Invert",
                            "Select All",
                            "Deselect",
                        ],
                    );
                    choice(
                        &panel,
                        "Selection display",
                        &[
                            "Marching ants",
                            "Static alternating contour",
                            "Coverage overlay · 35%",
                        ],
                    );
                    if id == "contiguous" {
                        panel.append(&body("Current layer (isolated) includes its processing, own mask/opacity and ancestor geometry. External clipping, backdrop and ancestor participation are excluded. Adjustment layers are unsupported. Merged samples the visible composite."));
                    }
                    self.selection_controls(&panel, id);
                }
                "brush" | "eraser" | "clone" | "heal" => {
                    brush(self, &panel, id);
                    if id == "clone" || id == "heal" {
                        choice(&panel, "Source", &["Current Layer", "Merged"]);
                        check(&panel, "Aligned", true);
                        number(&panel, "Source x (px)", 0., 131072., 0., 1.);
                        number(&panel, "Source y (px)", 0., 131072., 0., 1.);
                        let source = gtk::Button::with_label("Set local source marker");
                        let weak = Rc::downgrade(self);
                        source.connect_clicked(move |_| {
                            if let Some(ui) = weak.upgrade() {
                                ui.read_local_numbers(id);
                            }
                        });
                        panel.append(&source);
                        panel.append(&body("Alt-click sets the same local source marker. Frozen source capture is unavailable; no clone/heal source pixels have been captured."));
                    }
                    if id == "eraser" {
                        panel.append(&body(
                            "Destination-out on raster; reduced coverage on masks.",
                        ));
                    }
                    if id == "heal" {
                        panel.append(&body("Solve status: unavailable. Heal preflight and cancellable preparation are not connected."));
                    }
                    unavailable(&panel, "Apply stroke / Paint Line", "Stroke preparation, target validation and raster-patch commit are unavailable. No stroke has been applied.");
                }
                "gradient" => {
                    choice(&panel, "Gradient", &["Linear", "Radial"]);
                    choice(&panel, "Extension", &["Clamp", "Repeat"]);
                    check(&panel, "Reverse", false);
                    for label in ["Start x", "Start y", "End x", "End y"] {
                        number(&panel, label, 0., 131072., 0., 0.1);
                    }
                    let stops = gtk::Box::new(gtk::Orientation::Vertical, 4);
                    let add = gtk::Button::with_label("Add stop");
                    let weak_stops = stops.downgrade();
                    add.connect_clicked(move |_| {
                        if let Some(stops) = weak_stops.upgrade() {
                            gradient_stop(&stops, 0.5);
                        }
                    });
                    gradient_stop(&stops, 0.);
                    gradient_stop(&stops, 1.);
                    panel.append(&stops);
                    panel.append(&add);
                    unavailable(&panel, "Apply gradient", "Ordered stop validation, gradient preparation and raster-patch commit are unavailable.");
                }
                "sampler" => {
                    number(&panel, "Sample x (document px)", 0., 131072., 0., 1.);
                    number(&panel, "Sample y (document px)", 0., 131072., 0., 1.);
                    choice(
                        &panel,
                        "Sample source",
                        &["Merged document", "Selected layer"],
                    );
                    unavailable(&panel, "Sample / Pin / Remove", "Revision-bound scene-linear RGBA and output RGB sampling are unavailable; no values have been synthesized.");
                    self.sampler_markers(&panel);
                }
                "text" => {
                    let text = gtk::TextView::new();
                    text.set_widget_name("text-draft");
                    text.set_wrap_mode(gtk::WrapMode::WordChar);
                    text.set_accepts_tab(true);
                    text.buffer().set_enable_undo(true);
                    let weak = Rc::downgrade(self);
                    text.buffer().connect_changed(move |_| {
                        if let Some(ui) = weak.upgrade() {
                            if !ui.text_hydrating.get() {
                                ui.text_dirty.set(true);
                                ui.store_text_draft();
                            }
                        }
                    });
                    text.update_property(&[gtk::accessible::Property::Label(
                        "Type text · local multiline draft",
                    )]);
                    panel.append(&body("Type text · local draft"));
                    let scroll = gtk::ScrolledWindow::builder()
                        .child(&text)
                        .min_content_height(120)
                        .build();
                    panel.append(&scroll);
                    let font = gtk::FontDialogButton::new(Some(
                        gtk::FontDialog::builder()
                            .title("Choose local font family and style")
                            .build(),
                    ));
                    panel.append(&font);
                    choice(&panel, "Weight", &["Normal", "Light", "Bold", "Heavy"]);
                    choice(&panel, "Stretch", &["Normal", "Condensed", "Expanded"]);
                    number(&panel, "Font size (document px)", 0.1, 131072., 48., 0.1);
                    colour(&panel, "Text colour");
                    choice(&panel, "Alignment", &["Left", "Center", "Right", "Justify"]);
                    number(&panel, "Line spacing", 0.001, 1000., 1., 0.01);
                    let language = gtk::Entry::new();
                    language.set_placeholder_text(Some("Language · Auto"));
                    language.update_property(&[gtk::accessible::Property::Label("Text language")]);
                    panel.append(&language);
                    choice(&panel, "Direction", &["Auto", "LTR", "RTL"]);
                    for label in ["Text x", "Text y", "Layout width"] {
                        number(&panel, label, 0., 131072., 0., 0.1);
                    }
                    number(&panel, "Text rotation (degrees)", -180., 180., 0., 0.1);
                    panel.append(&body("Font identity is unverified. Saved text appearance is preserved until an explicit prepared replacement is accepted."));
                    unavailable(&panel, "Locate font / Choose Replacement and Preview", "Font identity matching and prepared fallback preview are unavailable. Keep Saved Appearance remains in effect.");
                    unavailable(&panel, "Apply text · Ctrl+Enter", "Text shaping, raster fallback preparation and SetText commit are unavailable. This draft is not a document edit.");
                    panel.append(&body("Saved text runs and fallback remain authoritative. For mixed-run text, the first run is shown for inspection; no replacement is committed."));
                    let saved = body("No saved text specification selected.");
                    saved.set_widget_name("saved-text-specification");
                    saved.set_selectable(true);
                    panel.append(&saved);
                }
                _ => unreachable!(),
            }
            self.connect_local_numbers(&panel, id);
            if ["crop", "rotate", "resize", "transform"].contains(&id) {
                if panel.last_child().is_some_and(|w| w.is::<gtk::Label>()) {
                    if let Some(child) = panel.last_child() {
                        panel.remove(&child);
                    }
                }
                for widget in text_widgets(panel.upcast_ref()) {
                    let weak = Rc::downgrade(self);
                    if let Some(spin) = widget.downcast_ref::<gtk::SpinButton>() {
                        let changed_ui = weak.clone();
                        spin.connect_changed(move |spin| {
                            if let Some(ui) = changed_ui.upgrade() {
                                let adjustment = spin.adjustment();
                                if spin.text().parse::<f64>().is_ok_and(|v| {
                                    v.is_finite()
                                        && v >= adjustment.lower()
                                        && v <= adjustment.upper()
                                }) {
                                    spin.remove_css_class("error");
                                } else {
                                    spin.add_css_class("error");
                                }
                                if !ui.geometry_initializing.get() {
                                    ui.update_geometry_actions();
                                }
                            }
                        });
                        spin.connect_value_changed(move |_| {
                            if let Some(ui) = weak.upgrade() {
                                if !ui.geometry_initializing.get() {
                                    ui.update_geometry_actions();
                                }
                            }
                        });
                    } else if let Some(choice) = widget.downcast_ref::<gtk::DropDown>() {
                        choice.connect_selected_notify(move |_| {
                            if let Some(ui) = weak.upgrade() {
                                ui.update_geometry_actions();
                            }
                        });
                    } else if let Some(check) = widget.downcast_ref::<gtk::CheckButton>() {
                        check.connect_toggled(move |_| {
                            if let Some(ui) = weak.upgrade() {
                                ui.update_geometry_actions();
                            }
                        });
                    }
                }
            }
            if ![
                "photography",
                "curves",
                "crop",
                "rotate",
                "resize",
                "transform",
            ]
            .contains(&id)
            {
                let cancel = gtk::Button::with_label("Cancel / Reset numeric draft");
                let root = panel.downgrade();
                // Native defaults are captured once, so reset never touches document state.
                let defaults = spins(panel.upcast_ref())
                    .into_iter()
                    .map(|s| {
                        let value = s.value();
                        (s.downgrade(), value)
                    })
                    .collect::<Vec<_>>();
                cancel.connect_clicked(move |_| {
                    for (spin, value) in &defaults {
                        if let Some(spin) = spin.upgrade() {
                            spin.set_value(*value);
                        }
                    }
                    if let Some(root) = root.upgrade() {
                        clear_text(root.upcast_ref());
                    }
                });
                panel.append(&cancel);
            }
            self.tool_pages.add_named(&panel, Some(id));
        }
        let guides = gtk::Box::new(gtk::Orientation::Vertical, 8);
        guides.set_widget_name("panel-guides");
        self.navigation_instruments(&guides);
        self.tool_pages.add_named(&guides, Some("guides"));
        if let Some(panel) = self.tool_pages.child_by_name("text") {
            for widget in text_widgets(&panel) {
                let weak = Rc::downgrade(self);
                let changed = move || {
                    if let Some(ui) = weak.upgrade() {
                        if !ui.text_hydrating.get() {
                            ui.text_dirty.set(true);
                            ui.store_text_draft();
                        }
                    }
                };
                if let Some(spin) = widget.downcast_ref::<gtk::SpinButton>() {
                    spin.connect_value_changed(move |_| changed());
                } else if let Some(choice) = widget.downcast_ref::<gtk::DropDown>() {
                    choice.connect_selected_notify(move |_| changed());
                } else if let Some(entry) = widget.downcast_ref::<gtk::Entry>() {
                    entry.connect_changed(move |_| changed());
                } else if let Some(font) = widget.downcast_ref::<gtk::FontDialogButton>() {
                    font.connect_font_desc_notify(move |_| changed());
                } else if let Some(colour) = widget.downcast_ref::<gtk::ColorDialogButton>() {
                    colour.connect_rgba_notify(move |_| changed());
                }
            }
        }
        self.hydrate_text();
        self.load_text_fields();
        fit_inspector_controls(self.tool_pages.upcast_ref());
    }
    pub(super) fn select_tool(self: &Rc<Self>, id: &str) {
        if self.text_dirty.get() && id != "text" && !self.resolving_text.get() {
            let id = actions::get(id).id;
            let weak = Rc::downgrade(self);
            self.resolve_text(move || {
                if let Some(ui) = weak.upgrade() {
                    ui.select_tool(id);
                }
            });
            return;
        }
        if !self.finish_input() {
            return;
        }
        let Some(&(id, _, _)) = TOOLS.iter().find(|(tool, _, _)| *tool == id) else {
            return;
        };
        if self.prepare_view(PrepareAction::Tool(id)) {
            return;
        }
        if self.viewer.get() {
            self.set_viewer(false);
            if self.viewer.get() {
                return;
            }
        }
        self.build_tools();
        let previous = self.active_tool.replace(id);
        if id == "text" {
            self.hydrate_text();
        }
        self.tool_pages.set_visible_child_name(id);
        self.selected_action_pages.set_visible_child_name(match id {
            "photography" | "curves" => "photo",
            _ => "tool",
        });
        self.inspector_pages
            .set_visible_child_name("selected-action");
        if id == "curves" {
            self.instruments[0].visible.set(true);
            self.update_instrument_actions();
            self.collapsed_operation.set(None);
            self.adjust_kind.set(11);
            if let Some(s) = self
                .tabs
                .borrow_mut()
                .active_mut()
                .and_then(|t| t.session.as_mut())
            {
                s.operation = s.operations().and_then(|ops| {
                    ops.iter().position(|op| {
                        matches!(op.kind, visualysium_core::ops::OperationKind::Curves { .. })
                    })
                });
            }
            self.rebuild_inspector();
        }
        if id == "masks" || previous == "masks" {
            self.rebuild_inspector();
        }
        self.geometry_initializing.set(true);
        if id == "crop" || id == "resize" {
            if let Some(d) = self.tabs.borrow().active().and_then(|t| t.dimensions()) {
                if let Some(panel) = self.tool_pages.child_by_name(id) {
                    for spin in spins(&panel) {
                        if spin.widget_name() == "geometry-width" {
                            spin.set_value(f64::from(d[0]));
                        } else if spin.widget_name() == "geometry-height" {
                            spin.set_value(f64::from(d[1]));
                        }
                    }
                }
            }
        }
        self.geometry_initializing.set(false);
        self.start_local_tool(id);
        self.update_tool_presentation();
        self.show_inspector(id != "navigate");
        self.update_status();
        self.update_actions();
    }
    pub(super) fn update_tool_presentation(&self) {
        self.tool_label
            .set_visible(!self.viewer.get() && self.active_tool.get() == "navigate");
        for (tool, button) in self.buttons.borrow().iter() {
            if TOOLS.iter().any(|(id, _, _)| id == tool) {
                let selected = tool == self.active_tool.get();
                if selected {
                    button.add_css_class("selected-action");
                } else {
                    button.remove_css_class("selected-action");
                }
                button.update_state(&[gtk::accessible::State::Pressed(if selected {
                    gtk::AccessibleTristate::True
                } else {
                    gtk::AccessibleTristate::False
                })]);
            }
        }
    }
    fn geometry_panel(self: &Rc<Self>, panel: &gtk::Box, id: &'static str) {
        let x = number(panel, "X (px)", 0., 131072., 0., 1.);
        let y = number(panel, "Y (px)", 0., 131072., 0., 1.);
        let w = number(panel, "Width (px)", 1., 131072., 1., 1.);
        w.set_widget_name("geometry-width");
        let h = number(panel, "Height (px)", 1., 131072., 1., 1.);
        h.set_widget_name("geometry-height");
        let aspect = choice(
            panel,
            "Aspect",
            &["Free", "Original", "1:1", "3:2", "4:3", "16:9", "Custom"],
        );
        let ratio = number(panel, "Custom aspect", 0.000001, 131072., 1., 0.01);
        let swap = check(panel, "Swap orientation", false);
        let guides = choice(panel, "Crop guides", &["Rule of thirds", "Golden", "None"]);
        guides.set_tooltip_text(Some("Local crop guide overlay"));
        let angle = number(panel, "Angle (degrees)", -180., 180., 0., 0.1);
        let inscribed = check(panel, "Inscribed crop", false);
        for spin in [&x, &y] {
            if let Some(row) = spin.parent() {
                row.set_visible(id == "crop");
            }
        }
        for spin in [&w, &h] {
            if let Some(row) = spin.parent() {
                row.set_visible(id != "rotate");
            }
        }
        for widget in [
            aspect.clone().upcast::<gtk::Widget>(),
            ratio.parent().unwrap(),
            swap.clone().upcast(),
            guides.clone().upcast(),
        ] {
            widget.set_visible(id == "crop");
        }
        for dropdown in [&aspect, &guides] {
            if let Some(label) = dropdown.prev_sibling() {
                label.set_visible(id == "crop");
            }
        }
        if let Some(row) = angle.parent() {
            row.set_visible(id == "rotate");
        }
        inscribed.set_visible(id == "rotate");
        if id == "rotate" {
            for (label, kind) in [
                ("Rotate left 90°", 0),
                ("Rotate right 90°", 1),
                ("Flip horizontal", 2),
                ("Flip vertical", 3),
            ] {
                let button = gtk::Button::with_label(label);
                panel.append(&button);
                self.geometry_buttons.borrow_mut().push(button.clone());
                let weak = Rc::downgrade(self);
                button.connect_clicked(move |_| {
                    if let Some(ui) = weak.upgrade() {
                        ui.edit(
                            move |s| {
                                let current = s.snapshot().state.canvas().clone();
                                let geometry = match kind {
                                    0 => CanvasEdit::Rotate { quarter_turns: 3 },
                                    1 => CanvasEdit::Rotate { quarter_turns: 1 },
                                    _ => CanvasEdit::flip(&current, kind == 2)?,
                                };
                                s.update(EditCommand::SetCanvas { geometry })
                            },
                            true,
                        );
                    }
                });
            }
            self.path_rows(
                panel,
                id,
                "Straighten horizon points · canvas line shares angle",
            );
        }
        if id == "resize" {
            x.set_sensitive(false);
            y.set_sensitive(false);
            angle.set_sensitive(false);
            let link = check(panel, "Link aspect", true);
            let changing = Rc::new(Cell::new(false));
            for (source, target) in [(&w, &h), (&h, &w)] {
                let weak = target.downgrade();
                let link = link.clone();
                let changing = changing.clone();
                let previous = Cell::new(source.value());
                let weak_ui = Rc::downgrade(self);
                source.connect_value_changed(move |source| {
                    let old = previous.replace(source.value());
                    if !changing.get()
                        && !weak_ui
                            .upgrade()
                            .is_some_and(|ui| ui.geometry_initializing.get())
                        && link.is_active()
                        && old > 0.
                    {
                        if let Some(target) = weak.upgrade() {
                            changing.set(true);
                            target.set_value(target.value() * source.value() / old);
                            changing.set(false);
                        }
                    }
                });
            }
            let apply = gtk::Button::with_label("Apply resize");
            apply.set_tooltip_text(Some("Core canvas placement sampling"));
            panel.append(&apply);
            self.geometry_buttons.borrow_mut().push(apply.clone());
            let weak = Rc::downgrade(self);
            apply.connect_clicked(move |_| {
                if let Some(ui) = weak.upgrade() {
                    if !ui.finish_geometry_numbers("resize") {
                        return;
                    }
                    w.update();
                    h.update();
                    let dimensions = [w.value() as u32, h.value() as u32];
                    ui.geometry_edit("resize", move |s| {
                        let mut canvas = s.document.snapshot().state.canvas().clone();
                        canvas.width = dimensions[0];
                        canvas.height = dimensions[1];
                        canvas.validate()?;
                        s.apply_canvas(CanvasEdit::Resize { canvas })
                    });
                }
            });
        } else {
            let apply = gtk::Button::with_label(if id == "crop" {
                "Apply crop"
            } else {
                "Apply straighten"
            });
            panel.append(&apply);
            self.geometry_buttons.borrow_mut().push(apply.clone());
            let weak = Rc::downgrade(self);
            apply.connect_clicked(move |_| {
                if let Some(ui) = weak.upgrade() {
                    if !ui.finish_geometry_numbers(id) {
                        return;
                    }
                    for spin in [&x, &y, &w, &h, &ratio, &angle] {
                        spin.update();
                    }
                    let values = [
                        x.value(),
                        y.value(),
                        w.value(),
                        h.value(),
                        ratio.value(),
                        angle.value(),
                    ];
                    let selected = aspect.selected();
                    let swapped = swap.is_active();
                    let inscribed = inscribed.is_active();
                    ui.geometry_edit(id, move |s| {
                        let current = s.snapshot().state.canvas().clone();
                        let geometry = if id == "rotate" {
                            CanvasEdit::straighten(&current, values[5], inscribed)?
                        } else {
                            if values[5] != 0. {
                                return Err(CoreError::InvalidParameter(
                                    "angled crop requires straighten first",
                                ));
                            }
                            let ratio = match selected {
                                0 => None,
                                1 => Some(f64::from(current.width) / f64::from(current.height)),
                                2 => Some(1.),
                                3 => Some(1.5),
                                4 => Some(4. / 3.),
                                5 => Some(16. / 9.),
                                _ => Some(values[4]),
                            }
                            .map(|r| if swapped { 1. / r } else { r });
                            CanvasEdit::crop_rect(
                                &current,
                                [
                                    values[0],
                                    values[1],
                                    values[0] + values[2],
                                    values[1] + values[3],
                                ],
                                ratio,
                            )?
                        };
                        s.apply_canvas(geometry)
                    });
                }
            });
        }
        self.geometry_cancel(panel, id);
    }
    fn geometry_cancel(self: &Rc<Self>, panel: &gtk::Box, id: &'static str) {
        panel.add_css_class("geometry-card");
        let apply = panel.last_child().and_downcast::<gtk::Button>().unwrap();
        apply.add_css_class("suggested-action");
        panel.remove(&apply);
        let footer = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        footer.add_css_class("geometry-footer");
        footer.set_halign(gtk::Align::End);
        let cancel = gtk::Button::with_label("Cancel");
        footer.append(&cancel);
        footer.append(&apply);
        panel.append(&footer);
        let weak = Rc::downgrade(self);
        cancel.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.reset_geometry(id);
                ui.canvas.grab_focus();
            }
        });
    }
    fn finish_geometry_numbers(&self, id: &str) -> bool {
        let Some(panel) = self.tool_pages.child_by_name(id) else {
            return false;
        };
        let fields = spins(&panel);
        for spin in &fields {
            spin.update();
        }
        fields.iter().all(|spin| !spin.has_css_class("error"))
    }
    fn geometry_edit(
        self: &Rc<Self>,
        id: &'static str,
        edit: impl FnOnce(&mut editor::Session) -> Result<(), CoreError> + 'static,
    ) {
        let weak = Rc::downgrade(self);
        self.edit(
            move |s| {
                edit(s)?;
                glib::idle_add_local_once(move || {
                    if let Some(ui) = weak.upgrade() {
                        if ui.active_tool.get() == id {
                            ui.reset_geometry(id);
                        }
                    }
                });
                Ok(())
            },
            true,
        );
    }
    pub(super) fn reset_geometry(self: &Rc<Self>, id: &'static str) {
        self.cancel_local();
        self.cancel_draft();
        self.geometry_initializing.set(true);
        if let Some(panel) = self.tool_pages.child_by_name(id) {
            let dimensions = self
                .tabs
                .borrow()
                .active()
                .and_then(|t| t.dimensions())
                .unwrap_or([1, 1]);
            for spin in spins(&panel) {
                let name = spin.widget_name();
                let value = match name.as_str() {
                    "geometry-width" => f64::from(dimensions[0]),
                    "geometry-height" => f64::from(dimensions[1]),
                    "Scale x (%)" | "Scale y (%)" => 100.,
                    "Custom aspect" => 1.,
                    "Top right x" | "Bottom right x" => f64::from(dimensions[0]),
                    "Bottom right y" | "Bottom left y" => f64::from(dimensions[1]),
                    "Center x" => f64::from(dimensions[0]) / 2.,
                    "Center y" => f64::from(dimensions[1]) / 2.,
                    _ => 0.,
                };
                spin.set_value(value);
                spin.set_text(&value.to_string());
                spin.remove_css_class("error");
            }
            for widget in text_widgets(&panel) {
                if let Some(choice) = widget.downcast_ref::<gtk::DropDown>() {
                    choice.set_selected(0);
                } else if let Some(check) = widget.downcast_ref::<gtk::CheckButton>() {
                    check.set_active(check.label().as_deref() == Some("Link aspect"));
                }
            }
        }
        self.geometry_initializing.set(false);
        self.start_local_tool(id);
        if id != "transform" {
            self.instrument_key(gdk::Key::Escape, gdk::ModifierType::empty());
        }
        self.update_geometry_actions();
    }
    pub(super) fn update_geometry_actions(&self) {
        for (id, label) in [
            ("crop", "Apply crop"),
            ("rotate", "Apply straighten"),
            ("resize", "Apply resize"),
            ("transform", "Apply transform"),
        ] {
            let Some(panel) = self.tool_pages.child_by_name(id) else {
                continue;
            };
            let result = self.geometry_changed(id);
            for widget in text_widgets(&panel) {
                if let Some(button) = widget.downcast_ref::<gtk::Button>() {
                    if button.label().as_deref() == Some(label) {
                        button.set_sensitive(matches!(result, Ok(true)));
                        button.set_tooltip_text(Some(match &result {
                            Ok(true) => "Apply validated geometry",
                            Ok(false) => "No geometry changes",
                            Err(_) => "Invalid geometry or locked target; correct the draft",
                        }));
                    }
                }
            }
        }
    }
    pub(super) fn has_geometry_draft(&self) -> bool {
        let tool = self.active_tool.get();
        !self.viewer.get()
            && ["crop", "rotate", "resize", "transform"].contains(&tool)
            && !matches!(self.geometry_changed(tool), Ok(false))
    }

    pub(super) fn apply_geometry_for_replacement(&self) -> bool {
        let tool = self.active_tool.get();
        let label = match tool {
            "crop" => "Apply crop",
            "rotate" => "Apply straighten",
            "resize" => "Apply resize",
            "transform" => "Apply transform",
            _ => return false,
        };
        if !matches!(self.geometry_changed(tool), Ok(true)) {
            return false;
        }
        if let Some(button) = self
            .geometry_buttons
            .borrow()
            .iter()
            .find(|button| button.label().as_deref() == Some(label) && button.is_sensitive())
            .cloned()
        {
            button.emit_clicked();
            return true;
        }
        false
    }

    fn geometry_changed(&self, id: &'static str) -> Result<bool, CoreError> {
        let panel = self
            .tool_pages
            .child_by_name(id)
            .ok_or(CoreError::InvalidParameter("tool"))?;
        if spins(&panel).iter().any(|spin| spin.has_css_class("error")) {
            return Err(CoreError::InvalidParameter("geometry field"));
        }
        let flag = |label: &str| {
            text_widgets(&panel)
                .into_iter()
                .filter_map(|w| w.downcast::<gtk::CheckButton>().ok())
                .any(|check| check.label().as_deref() == Some(label) && check.is_active())
        };
        let tabs = self.tabs.borrow();
        let s = tabs
            .active()
            .and_then(|t| t.session.as_ref())
            .ok_or(CoreError::InvalidParameter("open image"))?;
        let state = s.snapshot().state;
        let current = state.canvas();
        let v = |name| self.tool_value(id, name);
        if id == "transform" {
            let layer = s
                .selected_layer()
                .ok_or(CoreError::InvalidParameter("select target"))?;
            if !s.editable_target()
                || !matches!(
                    layer.kind,
                    LayerKind::Raster { .. } | LayerKind::Group { .. }
                )
            {
                return Err(CoreError::InvalidParameter("transform target"));
            }
            let corners = [
                ["Top left x", "Top left y"],
                ["Top right x", "Top right y"],
                ["Bottom right x", "Bottom right y"],
                ["Bottom left x", "Bottom left y"],
            ]
            .map(|names| names.map(v));
            return Ok(
                quad_transform([current.width, current.height], corners)? != Homography::default()
            );
        }
        if editor::tree(&state)
            .into_iter()
            .any(|(layer, _)| editor::effectively_locked(&state, layer))
        {
            return Err(CoreError::InvalidParameter("locked canvas content"));
        }
        if id == "resize" {
            let mut canvas = current.clone();
            canvas.width = v("geometry-width") as u32;
            canvas.height = v("geometry-height") as u32;
            canvas.validate()?;
            return Ok(canvas.width != current.width || canvas.height != current.height);
        }
        if id == "rotate" {
            CanvasEdit::straighten(current, v("Angle (degrees)"), flag("Inscribed crop"))?;
            return Ok(s.has_draft() || v("Angle (degrees)") != 0.);
        }
        if v("Angle (degrees)") != 0. {
            return Err(CoreError::InvalidParameter("angled crop"));
        }
        let aspect = match self.tool_choice_index(id, "Aspect") {
            0 => None,
            1 => Some(f64::from(current.width) / f64::from(current.height)),
            2 => Some(1.),
            3 => Some(1.5),
            4 => Some(4. / 3.),
            5 => Some(16. / 9.),
            _ => Some(v("Custom aspect")),
        }
        .map(|ratio| {
            if flag("Swap orientation") {
                1. / ratio
            } else {
                ratio
            }
        });
        let geometry = CanvasEdit::crop_rect(
            current,
            [
                v("X (px)"),
                v("Y (px)"),
                v("X (px)") + v("geometry-width"),
                v("Y (px)") + v("geometry-height"),
            ],
            aspect,
        )?;
        let CanvasEdit::CropAt { canvas, x, y } = geometry else {
            return Ok(false);
        };
        Ok(x != 0 || y != 0 || canvas.width != current.width || canvas.height != current.height)
    }
    pub(super) fn layer_surfaces(
        self: &Rc<Self>,
        host: &gtk::Box,
        state: &DocumentState,
        selected: Option<LayerId>,
        editable: bool,
    ) {
        let add = gtk::Expander::builder()
            .label("Add Layer / Compositor")
            .build();
        let panel = gtk::Box::new(gtk::Orientation::Vertical, 6);
        for (label, group) in [
            ("Add Group · isolated", true),
            ("New Adjustment Layer", false),
        ] {
            let button = gtk::Button::with_label(label);
            panel.append(&button);
            let weak = Rc::downgrade(self);
            button.connect_clicked(move |_| {
                if let Some(ui) = weak.upgrade() {
                    ui.edit(
                        move |s| {
                            let id = LayerId::new();
                            let layer = Layer {
                                id,
                                name: if group { "Group" } else { "Adjustment" }.into(),
                                visible: true,
                                locked: false,
                                opacity: 1.,
                                blend: BlendMode::Normal,
                                transform: Homography::default(),
                                mask: None,
                                clipped_to: None,
                                kind: if group {
                                    LayerKind::Group { children: vec![] }
                                } else {
                                    LayerKind::Adjustment { ops: vec![] }
                                },
                            };
                            let at = s.snapshot().state.roots().len();
                            s.apply(EditCommand::InsertLayer {
                                parent: None,
                                at,
                                layer: Box::new(layer),
                            })?;
                            s.selected = Some(id);
                            s.operation = None;
                            Ok(())
                        },
                        true,
                    );
                }
            });
        }
        let text = gtk::Button::with_label("Text layer…");
        text.set_action_name(Some("win.text"));
        panel.append(&text);
        unavailable(&panel,"Add Raster / Import as Layer", "Transparent raster-source allocation and layer-import preparation are unavailable. Open continues to import documents.");
        let clip = gtk::CheckButton::with_label("Clip to Below");
        if let Some(layer) = selected.and_then(|id| state.layer(id).ok()) {
            clip.set_active(layer.clipped_to.is_some());
            let base = editor::position(state, layer.id).and_then(|(parent, at)| {
                at.checked_sub(1)
                    .and_then(|i| editor::siblings(state, parent).get(i).copied())
            });
            clip.set_sensitive(editable && (base.is_some() || layer.clipped_to.is_some()));
            clip.set_tooltip_text(Some("Requires a valid preceding base in the same sibling stack. Core validates the clipping relationship."));
            let id = layer.id;
            let weak = Rc::downgrade(self);
            clip.connect_toggled(move |c| {
                if let Some(ui) = weak.upgrade() {
                    let target = if c.is_active() { base } else { None };
                    ui.edit(
                        move |s| {
                            s.apply(EditCommand::SetLayer {
                                layer: id,
                                patch: LayerPatch {
                                    clipped_to: Some(target),
                                    ..Default::default()
                                },
                            })
                        },
                        true,
                    );
                }
            });
        } else {
            clip.set_sensitive(false);
        }
        panel.append(&clip);
        choice(
            &panel,
            "Mask",
            &[
                "White",
                "Black",
                "From Selection",
                "Invert",
                "Enable / Disable",
                "Remove",
                "Edit Mask",
                "Unlink / Link Position",
            ],
        );
        unavailable(&panel,"Apply mask", "Mask resource preparation and mask-target editing are unavailable; saved masks remain intact.");
        choice(
            &panel,
            "Group / layer placement",
            &["Isolated group", "Move Into Group", "Move Out of Group"],
        );
        unavailable(&panel,"Apply placement", "Explicit destination-group selection is unavailable. Existing up/down controls reorder siblings.");
        for label in ["Merge Selected…", "Flatten Visible…", "Rasterize Copy…"] {
            let button = gtk::Button::with_label(label);
            panel.append(&button);
            let weak = Rc::downgrade(self);
            button.connect_clicked(move |_|{if let Some(ui)=weak.upgrade(){let dialog=adw::MessageDialog::new(Some(&ui.window),Some(label),Some("Full-quality preparation and atomic commit are unavailable. Merge requires consecutive siblings. Flatten removes hidden layers from the result and retains undo. Editable text is preserved until an explicit raster copy is prepared."));dialog.add_responses(&[("cancel","Cancel"),("execute","Execute unavailable"),("save","Save native first")]);dialog.set_response_enabled("execute",false);dialog.set_close_response("cancel");let weak=Rc::downgrade(&ui);dialog.connect_response(None,move |_,r|{if r=="save"{if let Some(ui)=weak.upgrade(){ui.dispatch("save");}}});dialog.present();}});
        }
        add.set_child(Some(&panel));
        host.append(&add);
    }
}
fn text_widgets(widget: &gtk::Widget) -> Vec<gtk::Widget> {
    let mut result = vec![widget.clone()];
    let mut child = widget.first_child();
    while let Some(w) = child {
        result.extend(text_widgets(&w));
        child = w.next_sibling();
    }
    result
}
impl Workspace {
    fn text_view(&self) -> Option<gtk::TextView> {
        self.tool_pages.child_by_name("text").and_then(|p| {
            text_widgets(&p)
                .into_iter()
                .find_map(|w| w.downcast::<gtk::TextView>().ok())
        })
    }
    pub(super) fn store_text_draft(&self) {
        if !self.text_dirty.get() {
            return;
        }
        let (Some(target), Some(panel), Some(text)) = (
            self.text_target.get(),
            self.tool_pages.child_by_name("text"),
            self.text_view(),
        ) else {
            return;
        };
        let widgets = text_widgets(&panel);
        let buffer = text.buffer();
        self.text_drafts.borrow_mut().insert(
            target,
            TextDraft {
                text: buffer
                    .text(&buffer.start_iter(), &buffer.end_iter(), true)
                    .to_string(),
                numbers: widgets
                    .iter()
                    .filter_map(|w| w.downcast_ref::<gtk::SpinButton>().map(|s| s.value()))
                    .collect(),
                choices: widgets
                    .iter()
                    .filter_map(|w| {
                        w.downcast_ref::<gtk::DropDown>().map(|s| {
                            let labels = s
                                .model()
                                .map(|m| {
                                    (0..m.n_items())
                                        .filter_map(|at| {
                                            m.item(at)
                                                .and_downcast::<gtk::StringObject>()
                                                .map(|s| s.string().to_string())
                                        })
                                        .collect()
                                })
                                .unwrap_or_default();
                            (labels, s.selected())
                        })
                    })
                    .collect(),
                entries: widgets
                    .iter()
                    .filter_map(|w| w.downcast_ref::<gtk::Entry>().map(|s| s.text().to_string()))
                    .collect(),
                fonts: widgets
                    .iter()
                    .filter_map(|w| {
                        w.downcast_ref::<gtk::FontDialogButton>()
                            .map(|s| s.font_desc())
                    })
                    .collect(),
                colours: widgets
                    .iter()
                    .filter_map(|w| w.downcast_ref::<gtk::ColorDialogButton>().map(|s| s.rgba()))
                    .collect(),
            },
        );
    }
    pub(super) fn hydrate_text(&self) {
        let target = self
            .tabs
            .borrow()
            .active()
            .map(|t| (t.id, t.session.as_ref().and_then(|s| s.selected)));
        if target == self.text_target.get() {
            return;
        }
        self.store_text_draft();
        self.text_target.set(target);
        self.load_text_fields();
    }
    fn load_text_fields(&self) {
        let (Some(target), Some(panel), Some(text)) = (
            self.text_target.get(),
            self.tool_pages.child_by_name("text"),
            self.text_view(),
        ) else {
            return;
        };
        self.text_hydrating.set(true);
        let widgets = text_widgets(&panel);
        let saved = self
            .tabs
            .borrow()
            .items
            .iter()
            .find(|t| t.id == target.0)
            .and_then(|t| t.session.as_ref())
            .and_then(|s| s.selected_layer())
            .and_then(|l| {
                if let LayerKind::Text { spec, .. } = l.kind {
                    Some(spec)
                } else {
                    None
                }
            });
        if let Some(label) = widgets
            .iter()
            .find(|w| w.widget_name() == "saved-text-specification")
            .and_then(|w| w.downcast_ref::<gtk::Label>())
        {
            label.set_text(&saved.as_ref().map_or_else(|| "No saved text specification selected.".into(), |s| format!("Saved text: {} characters · {} runs retained · alignment {:?} · spacing {} · width {} · transform {:?} · engine {} {} · fallback {:?} · first run {:?}", s.text.chars().count(), s.runs.len(), s.alignment, s.line_spacing, s.layout_width, s.transform.matrix(), s.engine, s.engine_version, s.fallback_hash, s.runs.first())));
        }
        if let Some(draft) = self.text_drafts.borrow().get(&target) {
            text.buffer().set_text(&draft.text);
            for (spin, value) in widgets
                .iter()
                .filter_map(|w| w.downcast_ref::<gtk::SpinButton>())
                .zip(&draft.numbers)
            {
                spin.set_value(*value);
            }
            for (choice, (labels, value)) in widgets
                .iter()
                .filter_map(|w| w.downcast_ref::<gtk::DropDown>())
                .zip(&draft.choices)
            {
                choice.set_model(Some(&gtk::StringList::new(
                    &labels.iter().map(String::as_str).collect::<Vec<_>>(),
                )));
                choice.set_selected(*value);
            }
            for (entry, value) in widgets
                .iter()
                .filter_map(|w| w.downcast_ref::<gtk::Entry>())
                .zip(&draft.entries)
            {
                entry.set_text(value);
            }
            for (font, value) in widgets
                .iter()
                .filter_map(|w| w.downcast_ref::<gtk::FontDialogButton>())
                .zip(&draft.fonts)
            {
                if let Some(value) = value {
                    font.set_font_desc(value);
                }
            }
            for (colour, value) in widgets
                .iter()
                .filter_map(|w| w.downcast_ref::<gtk::ColorDialogButton>())
                .zip(&draft.colours)
            {
                colour.set_rgba(value);
            }
            self.text_dirty.set(true);
        } else {
            text.buffer()
                .set_text(saved.as_ref().map_or("", |s| s.text.as_str()));
            let spins = widgets
                .iter()
                .filter_map(|w| w.downcast_ref::<gtk::SpinButton>())
                .collect::<Vec<_>>();
            let choices = widgets
                .iter()
                .filter_map(|w| w.downcast_ref::<gtk::DropDown>())
                .collect::<Vec<_>>();
            for s in &choices {
                s.set_selected(0);
            }
            if let Some(weight) = choices.first() {
                weight.set_model(Some(&gtk::StringList::new(&[
                    "Normal", "Light", "Bold", "Heavy",
                ])));
            }
            if let Some(stretch) = choices.get(1) {
                stretch.set_model(Some(&gtk::StringList::new(&[
                    "Normal",
                    "Condensed",
                    "Expanded",
                ])));
            }
            for s in &spins {
                s.set_value(0.);
            }
            if let Some(size) = spins.first() {
                size.set_value(48.);
            }
            if let Some(spacing) = spins.get(1) {
                spacing.set_value(1.);
            }
            for e in widgets
                .iter()
                .filter_map(|w| w.downcast_ref::<gtk::Entry>())
            {
                e.set_text("");
            }
            for f in widgets
                .iter()
                .filter_map(|w| w.downcast_ref::<gtk::FontDialogButton>())
            {
                f.set_font_desc(&gtk::pango::FontDescription::from_string("Sans 48"));
            }
            for c in widgets
                .iter()
                .filter_map(|w| w.downcast_ref::<gtk::ColorDialogButton>())
            {
                c.set_rgba(&gdk::RGBA::WHITE);
            }
            if let Some(spec) = saved {
                if let Some(run) = spec.runs.first() {
                    if let Some(size) = spins.first() {
                        size.set_value(f64::from(run.size_px));
                    }
                    if let Some(font) = widgets
                        .iter()
                        .find_map(|w| w.downcast_ref::<gtk::FontDialogButton>())
                    {
                        font.set_font_desc(&gtk::pango::FontDescription::from_string(&format!(
                            "{} {}",
                            run.family, run.style
                        )));
                    }
                    if let Some(colour) = widgets
                        .iter()
                        .find_map(|w| w.downcast_ref::<gtk::ColorDialogButton>())
                    {
                        colour.set_rgba(&gdk::RGBA::new(
                            run.colour[0],
                            run.colour[1],
                            run.colour[2],
                            run.colour[3],
                        ));
                    }
                    for e in widgets
                        .iter()
                        .filter_map(|w| w.downcast_ref::<gtk::Entry>())
                    {
                        e.set_text(&run.language);
                    }
                    if let Some(c) = choices.first() {
                        let saved = format!("Saved weight {}", run.weight);
                        c.set_model(Some(&gtk::StringList::new(&[
                            "Normal", "Light", "Bold", "Heavy", &saved,
                        ])));
                        c.set_selected(4);
                    }
                    if let Some(c) = choices.get(1) {
                        let saved = format!("Saved stretch {}", run.stretch);
                        c.set_model(Some(&gtk::StringList::new(&[
                            "Normal",
                            "Condensed",
                            "Expanded",
                            &saved,
                        ])));
                        c.set_selected(3);
                    }
                    if let Some(c) = choices.get(3) {
                        c.set_selected(match run.direction {
                            TextDirection::Auto => 0,
                            TextDirection::LeftToRight => 1,
                            TextDirection::RightToLeft => 2,
                        });
                    }
                }
                if let Some(c) = choices.get(2) {
                    c.set_selected(match spec.alignment {
                        TextAlignment::Left => 0,
                        TextAlignment::Center => 1,
                        TextAlignment::Right => 2,
                        TextAlignment::Justify => 3,
                    });
                }
                for (at, value) in [
                    (1, f64::from(spec.line_spacing)),
                    (2, spec.transform.matrix()[2]),
                    (3, spec.transform.matrix()[5]),
                    (4, f64::from(spec.layout_width)),
                    (
                        5,
                        spec.transform.matrix()[3]
                            .atan2(spec.transform.matrix()[0])
                            .to_degrees(),
                    ),
                ] {
                    if let Some(spin) = spins.get(at) {
                        spin.set_value(value);
                    }
                }
            }
            self.text_dirty.set(false);
        }
        self.text_hydrating.set(false);
    }
    pub(super) fn resolve_text(self: &Rc<Self>, continuation: impl Fn() + 'static) {
        if self.text_prompt_pending.replace(true) {
            return;
        }
        self.store_text_draft();
        let dialog = adw::MessageDialog::new(Some(&self.window), Some("Resolve local text draft"), Some("Apply is unavailable: shaping, prepared saved fallback and atomic SetText commit are not connected. Discard restores the saved text/fallback; Keep Editing preserves this local draft and stays on its target."));
        dialog.set_widget_name("text-switch-prompt");
        dialog.add_responses(&[
            ("keep", "Keep Editing"),
            ("discard", "Discard Draft"),
            ("apply", "Apply"),
        ]);
        dialog.set_response_enabled("apply", false);
        dialog.set_close_response("keep");
        dialog.set_default_response(Some("keep"));
        let weak = Rc::downgrade(self);
        dialog.connect_response(None, move |_, response| {
            if let Some(ui) = weak.upgrade() {
                ui.text_prompt_pending.set(false);
                ui.resolving_text.set(true);
                if response == "discard" {
                    if let Some(target) = ui.text_target.get() {
                        ui.text_drafts.borrow_mut().remove(&target);
                    }
                    ui.load_text_fields();
                    continuation();
                } else {
                    ui.refresh(true);
                    ui.select_tool("text");
                    if let Some(text) = ui.text_view() {
                        text.grab_focus();
                    }
                }
                ui.resolving_text.set(false);
            }
        });
        dialog.present();
    }
    pub(super) fn select_text_target(self: &Rc<Self>, tab: TabId, layer: Option<LayerId>) {
        if self.tabs.borrow().active != Some(tab) {
            return;
        }
        if self
            .tabs
            .borrow()
            .active()
            .and_then(|t| t.session.as_ref())
            .is_some_and(|s| s.selected == layer)
        {
            return;
        }
        if self.text_dirty.get() && !self.resolving_text.get() {
            let weak = Rc::downgrade(self);
            self.resolve_text(move || {
                if let Some(ui) = weak.upgrade() {
                    ui.select_text_target(tab, layer);
                }
            });
            return;
        }
        if let Some(s) = self
            .tabs
            .borrow_mut()
            .active_mut()
            .and_then(|t| t.session.as_mut())
        {
            s.selected = layer;
            s.operation = None;
        }
        self.hydrate_text();
        self.refresh(true);
    }
}
fn gradient_stop(stops: &gtk::Box, position: f64) {
    let row = gtk::Box::new(gtk::Orientation::Vertical, 4);
    number(&row, "Stop position", 0., 1., position, 0.001);
    colour(&row, "Stop colour / alpha");
    let remove = gtk::Button::with_label("Remove stop");
    row.append(&remove);
    let weak = row.downgrade();
    let parent = stops.downgrade();
    remove.connect_clicked(move |_| {
        if let (Some(row), Some(parent)) = (weak.upgrade(), parent.upgrade()) {
            parent.remove(&row);
        }
    });
    stops.append(&row);
}
pub(super) fn spins(widget: &gtk::Widget) -> Vec<gtk::SpinButton> {
    let mut result = vec![];
    if let Some(spin) = widget.downcast_ref::<gtk::SpinButton>() {
        result.push(spin.clone());
    }
    let mut child = widget.first_child();
    while let Some(w) = child {
        result.extend(spins(&w));
        child = w.next_sibling();
    }
    result
}
fn clear_text(widget: &gtk::Widget) {
    if let Some(text) = widget.downcast_ref::<gtk::TextView>() {
        text.buffer().set_text("");
    }
    let mut child = widget.first_child();
    while let Some(w) = child {
        clear_text(&w);
        child = w.next_sibling();
    }
}
