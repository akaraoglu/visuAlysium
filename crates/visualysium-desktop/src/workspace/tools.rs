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

const AFFINE_FIELDS: [&str; 7] = [
    "Translation x (px)",
    "Translation y (px)",
    "Rotation (degrees)",
    "Shear x",
    "Shear y",
    "Scale x (%)",
    "Scale y (%)",
];
const CORNER_FIELDS: [[&str; 2]; 4] = [
    ["Top left x", "Top left y"],
    ["Top right x", "Top right y"],
    ["Bottom right x", "Bottom right y"],
    ["Bottom left x", "Bottom left y"],
];

fn affine_transform(size: [u32; 2], values: [f64; 7]) -> Result<Homography, CoreError> {
    let [tx, ty, rotation, shear_x, shear_y, scale_x, scale_y] = values;
    if scale_x == 0. || scale_y == 0. {
        return Err(CoreError::InvalidParameter("affine scale"));
    }
    let [cx, cy] = size.map(|v| f64::from(v) / 2.);
    let (sin, cos) = rotation.rem_euclid(360.).to_radians().sin_cos();
    let sx = scale_x / 100.;
    let sy = scale_y / 100.;
    // Apply scale and cross-axis shear in centered coordinates, then rotate and translate.
    let a = cos * sx - sin * shear_y;
    let b = cos * shear_x - sin * sy;
    let c = sin * sx + cos * shear_y;
    let d = sin * shear_x + cos * sy;
    Homography::new([
        a,
        b,
        tx + (1. - a) * cx - b * cy,
        c,
        d,
        ty - c * cx + (1. - d) * cy,
        0.,
        0.,
        1.,
    ])
}

fn multiply_transform(left: [f64; 9], right: [f64; 9]) -> [f64; 9] {
    std::array::from_fn(|index| {
        let row = index / 3;
        let col = index % 3;
        (0..3).map(|k| left[row * 3 + k] * right[k * 3 + col]).sum()
    })
}

fn inverse_parent(matrix: [f64; 9]) -> Result<[f64; 9], CoreError> {
    Homography::new(matrix)
        .map_err(|_| CoreError::InvalidParameter("non-invertible parent transform"))?;
    let [a, b, c, d, e, f, g, h, i] = matrix;
    let adjugate = [
        e * i - f * h,
        c * h - b * i,
        b * f - c * e,
        f * g - d * i,
        a * i - c * g,
        c * d - a * f,
        d * h - e * g,
        b * g - a * h,
        a * e - b * d,
    ];
    let det = a * adjugate[0] + b * adjugate[3] + c * adjugate[6];
    Ok(adjugate.map(|v| v / det))
}

fn transformed_layer(
    state: &DocumentState,
    target: LayerId,
    document_delta: Homography,
) -> Result<Homography, CoreError> {
    let local = *state.layer(target)?.transform.matrix();
    let delta = *document_delta.matrix();
    let mut parent = *Homography::default().matrix();
    let mut current = target;
    while let Some((Some(id), _)) = editor::position(state, current) {
        parent = multiply_transform(*state.layer(id)?.transform.matrix(), parent);
        current = id;
    }
    if parent == *Homography::default().matrix() {
        return Homography::new(multiply_transform(delta, local));
    }

    // Core renders parent × local. Express the document-space delta within that parent.
    let document = multiply_transform(parent, local);
    let moved = multiply_transform(delta, document);
    Homography::new(multiply_transform(inverse_parent(parent)?, moved))
}

fn transform_changed(delta: Homography) -> bool {
    delta != Homography::default()
}

#[cfg(test)]
mod geometry_tests {
    use super::*;
    use std::sync::Arc;
    #[test]
    fn affine_inputs_compose_about_the_canvas_center_and_detect_changes() {
        let size = [40, 20];
        let neutral = [0., 0., 0., 0., 0., 100., 100.];
        assert!(!transform_changed(affine_transform(size, neutral).unwrap()));
        assert!(transform_changed(
            affine_transform(size, [3., -4., 0., 0., 0., 100., 100.]).unwrap()
        ));
        let transform = affine_transform(size, [3., -4., 90., 0.25, -0.5, 200., 50.]).unwrap();
        let m = transform.matrix();
        let map = |x, y| [m[0] * x + m[1] * y + m[2], m[3] * x + m[4] * y + m[5]];
        for (point, expected) in [(map(20., 10.), [23., 6.]), (map(22., 14.), [22., 11.])] {
            for (actual, expected) in point.into_iter().zip(expected) {
                assert!((actual - expected).abs() < 1e-10);
            }
        }
        assert!(affine_transform(size, [0., 0., 0., 0., 0., 0., 100.]).is_err());
        assert!(affine_transform(size, [0., 0., 0., 1., 1., 100., 100.]).is_err());
    }

    #[test]
    fn nested_transforms_render_the_document_delta_and_undo_restores_pixels() {
        let cancel = CancelToken::default();
        let fixture = LinearFrame::new(
            2,
            2,
            vec![
                1., 0., 0., 1., 0., 1., 0., 1., 0., 0., 1., 1., 1., 1., 1., 1.,
            ],
            &ResourceLimits::default(),
        )
        .unwrap();
        let store = MemoryBlobStore::default();
        let source = stage_frame(&fixture, None, "Affine fixture".into(), &store, &cancel).unwrap();
        let mut child = Layer::raster("Child".into(), source.id());
        child.transform = Homography::new([1., 0., 1., 0., 1., 2., 0., 0., 1.]).unwrap();
        let group = |name: &str, child, matrix| {
            let mut group = Layer::raster(name.into(), source.id());
            group.kind = LayerKind::Group {
                children: vec![child],
            };
            group.transform = Homography::new(matrix).unwrap();
            group
        };
        let inner = group("Inner", child.id, [1., 0., 2., 0., 1., 3., 0., 0., 1.]);
        let inner_id = inner.id;
        let outer = group("Outer", inner.id, [0., -2., 24., 2., 0., 12., 0., 0., 1.]);
        let target = child.id;
        let root = outer.id;
        let size = [48, 40];
        let sources = Arc::new(SourceStore::new(vec![source], store.shared()).unwrap());
        let state = DocumentState::new(
            CanvasSpec::new(size[0], size[1]).unwrap(),
            vec![root],
            vec![outer, inner, child],
            None,
            ProfileSet::default(),
            Metadata::default(),
            &sources,
        )
        .unwrap();
        let document = Document::new(state, sources, HistoryLimits::default()).unwrap();
        let mut session = editor::Session::new(
            document,
            Default::default(),
            Default::default(),
            vec![],
            String::new(),
        );
        session.selected = Some(target);
        let renderer = Renderer::new(
            RendererConfig {
                threads: 1,
                preference: BackendPreference::Cpu,
                ..Default::default()
            },
            store.shared(),
            None,
        )
        .unwrap();
        let render = |s: &editor::Session| renderer.render(&s.snapshot(), &cancel).unwrap();
        let before = render(&session);
        let delta = affine_transform(size, [10., -3., 0., 0., 0., 100., 100.]).unwrap();
        let transform = transformed_layer(&session.snapshot().state, target, delta).unwrap();
        assert_eq!(transform.matrix(), &[1., 0., -0.5, 0., 1., -3., 0., 0., 1.]);
        session.apply_transform(transform).unwrap();
        let after = render(&session);
        // Compare the raster's footprint. Lanczos resampling at the child
        // and group boundaries can change alpha near the footprint edges.
        let footprint = |frame: &LinearFrame| {
            frame
                .pixels()
                .chunks_exact(4)
                .enumerate()
                .filter(|(_, pixel)| pixel[3] >= 0.5)
                .map(|(i, _)| [(i % size[0] as usize) as i32, (i / size[0] as usize) as i32])
                .collect::<Vec<_>>()
        };
        let original = footprint(&before);
        assert_eq!(original.len(), 16);
        let shifted = original
            .iter()
            .map(|&[x, y]| [x + 10, y - 3])
            .collect::<Vec<_>>();
        assert_eq!(footprint(&after), shifted);
        session.undo(false).unwrap();
        assert!(
            render(&session).pixels() == before.pixels(),
            "Undo must restore the opening render"
        );
        let perspective =
            quad_transform(size, [[0., 0.], [48., 0.], [44., 40.], [0., 40.]]).unwrap();
        let state = session.snapshot().state;
        let transform = transformed_layer(&state, target, perspective).unwrap();
        let parent = multiply_transform(
            *state.layer(root).unwrap().transform.matrix(),
            *state.layer(inner_id).unwrap().transform.matrix(),
        );
        let expected = multiply_transform(
            *perspective.matrix(),
            multiply_transform(parent, *state.layer(target).unwrap().transform.matrix()),
        );
        for (actual, expected) in multiply_transform(parent, *transform.matrix())
            .into_iter()
            .zip(expected)
        {
            assert!((actual - expected).abs() < 1e-10);
        }
        session.apply_transform(transform).unwrap();
        assert_ne!(render(&session).pixels(), before.pixels());
        session.undo(false).unwrap();
        assert_eq!(render(&session).pixels(), before.pixels());
        assert!(matches!(
            inverse_parent([0.; 9]),
            Err(CoreError::InvalidParameter(
                "non-invertible parent transform"
            ))
        ));
    }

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
#[derive(Clone, Copy, PartialEq)]
pub(super) struct GeometryBinding {
    tab: TabId,
    revision: Revision,
    layer: Option<LayerId>,
}

pub(super) fn number(
    panel: &gtk::Box,
    label: &str,
    low: f64,
    high: f64,
    value: f64,
    step: f64,
) -> stepper::CenteredStepper {
    let geometry = matches!(
        panel.widget_name().as_str(),
        "panel-crop" | "panel-rotate" | "panel-resize" | "panel-transform"
    ) || panel.has_css_class("geometry-pair");
    let row = gtk::Box::new(
        if geometry {
            gtk::Orientation::Vertical
        } else {
            gtk::Orientation::Horizontal
        },
        if geometry { 2 } else { 6 },
    );
    if geometry {
        row.set_hexpand(true);
    }
    let text = gtk::Label::new(Some(label));
    text.set_xalign(0.);
    text.set_hexpand(true);
    text.set_wrap(!geometry);
    if geometry {
        text.add_css_class("geometry-field-label");
        text.set_ellipsize(gtk::pango::EllipsizeMode::End);
        text.set_tooltip_text(Some(label));
    } else {
        text.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    }
    use super::inspector::numeric_readout;
    let digits = if step >= 1. {
        0
    } else if matches!(label, "Angle (degrees)" | "Flow (%)") {
        1
    } else {
        2
    };
    let eff_step = step.max(10_f64.powi(-(digits as i32)));
    let spin = stepper::CenteredStepper::with_range(low, high, eff_step);
    spin.set_widget_name(label);
    spin.set_digits(digits);
    spin.set_width_chars(if geometry { 4 } else { 6 });
    if geometry {
        spin.set_max_width_chars(6);
    }
    let note = super::inspector::configure_spin_input(&spin, label, low, high);
    spin.set_value(value);
    let lower = numeric_readout(low, digits);
    let upper = numeric_readout(high, digits);
    spin.set_tooltip_text(Some(&format!("{label} · {lower} to {upper}")));
    spin.set_accessible_label(label);
    row.append(&text);
    row.append(spin.root());
    row.append(&note);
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
                "photography" => {
                    panel.append(&body("Use the Photo tab for direct adjustments and Curves, and History to return to a committed state."));
                }
                "crop" | "rotate" | "resize" => self.geometry_panel(&panel, id),
                "transform" => {
                    self.transform_panel(&panel);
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
                    unavailable(
                        &panel,
                        "Apply mask command",
                        "Mask resource preparation, target overlays and independent mask transform editing are unavailable.",
                    );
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
                    unavailable(
                        &panel,
                        "Apply stroke / Paint Line",
                        "Stroke preparation, target validation and raster-patch commit are unavailable. No stroke has been applied.",
                    );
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
                    unavailable(
                        &panel,
                        "Apply gradient",
                        "Ordered stop validation, gradient preparation and raster-patch commit are unavailable.",
                    );
                }
                "sampler" => {
                    number(&panel, "Sample x (document px)", 0., 131072., 0., 1.);
                    number(&panel, "Sample y (document px)", 0., 131072., 0., 1.);
                    choice(
                        &panel,
                        "Sample source",
                        &["Merged document", "Selected layer"],
                    );
                    unavailable(
                        &panel,
                        "Sample / Pin / Remove",
                        "Revision-bound scene-linear RGBA and output RGB sampling are unavailable; no values have been synthesized.",
                    );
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
                    unavailable(
                        &panel,
                        "Locate font / Choose Replacement and Preview",
                        "Font identity matching and prepared fallback preview are unavailable. Keep Saved Appearance remains in effect.",
                    );
                    unavailable(
                        &panel,
                        "Apply text · Ctrl+Enter",
                        "Text shaping, raster fallback preparation and SetText commit are unavailable. This draft is not a document edit.",
                    );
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
                // Cycle 12 Universal Geometry Staging Contract:
                // NEVER auto-commit on pointer release, stepper blur, or arrow-key
                // release. Every change stages locally with live canvas feedback
                // until the user explicitly clicks Apply (Enter) or Cancel (Esc).
                for spin in spins(panel.upcast_ref()) {
                    let weak = Rc::downgrade(self);
                    let field_ui = weak.clone();
                    let complete = weak.clone();
                    super::inspector::connect_local_spin_text(
                        &spin,
                        move |_| {
                            field_ui.upgrade().is_some_and(|ui| {
                                !ui.geometry_initializing.get()
                                    && !ui.inspector_transition.get()
                                    && !ui.redo_prompt.get()
                                    && ui.active_tool.get() == id
                            })
                        },
                        move |spin, _from_blur| {
                            if let Some(ui) = complete.upgrade() {
                                if !ui.geometry_initializing.get() && ui.active_tool.get() == id {
                                    spin.update();
                                    ui.stage_geometry();
                                    ui.update_geometry_preview();
                                    ui.update_geometry_actions();
                                }
                            }
                        },
                    );
                    let field_ui = weak.clone();
                    spin.connect_value_changed(move |spin| {
                        if let Some(ui) = field_ui.upgrade() {
                            if !ui.geometry_initializing.get() && ui.active_tool.get() == id {
                                ui.stage_geometry();
                                ui.geometry_field.set(Some(spin.root().upcast_ref()));
                                spin.add_css_class("pending-edit");
                                ui.update_geometry_preview();
                                ui.update_geometry_actions();
                            }
                        }
                    });
                }
                for widget in text_widgets(panel.upcast_ref()) {
                    let weak = Rc::downgrade(self);
                    if let Some(choice) = widget.downcast_ref::<gtk::DropDown>() {
                        choice.connect_selected_notify(move |_| {
                            if let Some(ui) = weak.upgrade() {
                                if !ui.geometry_initializing.get() && ui.active_tool.get() == id {
                                    ui.update_geometry_preview();
                                    ui.update_geometry_actions();
                                    ui.update_local_overlay();
                                }
                            }
                        });
                    } else if let Some(check) = widget.downcast_ref::<gtk::CheckButton>() {
                        check.connect_toggled(move |_| {
                            if let Some(ui) = weak.upgrade() {
                                if !ui.geometry_initializing.get() && ui.active_tool.get() == id {
                                    ui.update_geometry_preview();
                                    ui.update_geometry_actions();
                                    ui.update_local_overlay();
                                }
                            }
                        });
                    }
                }
            }
            if !["photography", "crop", "rotate", "resize", "transform"].contains(&id) {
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
        if let Some(panel) = self.tool_pages.child_by_name("text") {
            for spin in spins(&panel) {
                let weak = Rc::downgrade(self);
                spin.connect_value_changed(move |_| {
                    if let Some(ui) = weak.upgrade() {
                        if !ui.text_hydrating.get() {
                            ui.text_dirty.set(true);
                            ui.store_text_draft();
                        }
                    }
                });
            }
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
                if let Some(choice) = widget.downcast_ref::<gtk::DropDown>() {
                    choice.connect_selected_notify(move |_| changed());
                } else if let Some(entry) = widget
                    .downcast_ref::<gtk::Entry>()
                    .filter(|e| !e.has_css_class("stepper-entry"))
                {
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
        let open_curves = id == "curves";
        let tool = if open_curves { "photography" } else { id };
        let Some(&(id, _, _)) = TOOLS.iter().find(|(id, _, _)| *id == tool) else {
            return;
        };
        if self.prepare_view(PrepareAction::Tool(if open_curves { "curves" } else { id })) {
            return;
        }
        if self.viewer.get() {
            self.set_viewer(false);
            if self.viewer.get() {
                return;
            }
        }
        self.build_tools();
        let previous = self.active_tool.get();
        if previous != id && ["crop", "rotate", "resize", "transform"].contains(&previous) {
            if self
                .geometry_rebase_pending
                .get()
                .is_some_and(|(tool, _, _)| tool == previous)
            {
                self.geometry_rebase_pending.take();
                self.rebase_geometry(previous);
            } else {
                self.cancel_geometry_values(previous);
            }
        }
        self.active_tool.set(id);
        if id == "text" {
            self.hydrate_text();
        }
        self.tool_pages.set_visible_child_name(id);
        self.selected_action_pages.set_visible_child_name(match id {
            "photography" => "photo",
            _ => "tool",
        });
        self.inspector_pages
            .set_visible_child_name("selected-action");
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
        if ["crop", "rotate", "resize", "transform"].contains(&id) {
            self.rebase_geometry(id);
        } else {
            self.canvas.set_preview_transform(None);
            self.start_local_tool(id);
        }
        self.update_tool_presentation();
        self.show_inspector(true);
        if open_curves {
            self.set_photo_curves_open(true);
            self.reveal_curve_canvas();
        }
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
        if id == "crop" {
            self.crop_panel(panel);
        } else if id == "rotate" {
            self.rotate_panel(panel);
        } else {
            self.resize_panel(panel);
        }
    }

    fn crop_panel(self: &Rc<Self>, panel: &gtk::Box) {
        let readout = gtk::Label::new(Some("Full frame"));
        readout.set_widget_name("crop-readout");
        readout.add_css_class("geometry-readout");
        readout.set_xalign(0.);
        panel.append(&readout);

        let aspect_labels = [
            "Free", "Original", "1:1", "4:3", "3:2", "16:9", "5:4", "Custom",
        ];
        let aspect = choice(panel, "Aspect", &aspect_labels);
        aspect.set_widget_name("crop-aspect");
        // Keep the dropdown accessible & queryable via tool_choice_index, while
        // presenting a clean 4x2 quick-pick chip grid as the primary studio UI.
        if let Some(lbl) = aspect.prev_sibling() {
            lbl.set_visible(false);
        }
        aspect.set_visible(false);

        let chip_header = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let chip_title = gtk::Label::new(Some("Aspect ratio"));
        chip_title.add_css_class("inspector-section-title");
        chip_title.set_xalign(0.);
        chip_title.set_hexpand(true);
        let swap = gtk::CheckButton::with_label("Swap orientation");
        swap.set_widget_name("Swap orientation");
        swap.set_visible(false);
        let swap_btn = gtk::ToggleButton::with_label("⇄ Swap");
        swap_btn.set_widget_name("crop-swap-button");
        swap_btn.add_css_class("compact-action");
        swap_btn.set_tooltip_text(Some("Swap portrait / landscape orientation (X)"));
        chip_header.append(&chip_title);
        chip_header.append(&swap_btn);
        panel.append(&chip_header);
        panel.append(&swap);

        let chip_grid = gtk::Grid::new();
        chip_grid.add_css_class("aspect-chip-grid");
        chip_grid.set_row_spacing(4);
        chip_grid.set_column_spacing(4);
        chip_grid.set_column_homogeneous(true);
        let mut chip_buttons = Vec::with_capacity(aspect_labels.len());
        let chip_sync = Rc::new(Cell::new(false));
        for (idx, text) in aspect_labels.iter().enumerate() {
            let btn = gtk::ToggleButton::with_label(text);
            btn.add_css_class("aspect-chip");
            btn.set_active(idx == 0);
            chip_grid.attach(&btn, (idx % 4) as i32, (idx / 4) as i32, 1, 1);
            chip_buttons.push(btn);
        }
        panel.append(&chip_grid);

        let ratio = number(panel, "Custom aspect", 0.000001, 131072., 1., 0.01);
        let custom_row = ratio.root().parent().unwrap();
        custom_row.set_visible(false);

        let guides = choice(
            panel,
            "Crop guides",
            &[
                "Rule of thirds",
                "Golden ratio",
                "Diagonal",
                "Center cross",
                "Off",
            ],
        );
        guides.set_widget_name("crop-guides");
        {
            let weak = Rc::downgrade(self);
            guides.connect_selected_notify(move |_| {
                if let Some(ui) = weak.upgrade() {
                    if ui.active_tool.get() == "crop" {
                        ui.update_local_overlay();
                    }
                }
            });
        }

        let wh_pair = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        wh_pair.add_css_class("geometry-pair");
        wh_pair.set_homogeneous(true);
        let w = number(&wh_pair, "Width (px)", 1., 131072., 1., 1.);
        w.set_widget_name("geometry-width");
        let h = number(&wh_pair, "Height (px)", 1., 131072., 1., 1.);
        h.set_widget_name("geometry-height");
        panel.append(&wh_pair);

        let xy_pair = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        xy_pair.add_css_class("geometry-pair");
        xy_pair.set_homogeneous(true);
        let x = number(&xy_pair, "X (px)", 0., 131072., 0., 1.);
        let y = number(&xy_pair, "Y (px)", 0., 131072., 0., 1.);
        panel.append(&xy_pair);

        let chips_rc = Rc::new(chip_buttons);
        for (idx, btn) in chips_rc.iter().enumerate() {
            let chips = Rc::clone(&chips_rc);
            let sync = Rc::clone(&chip_sync);
            let aspect_dd = aspect.clone();
            let custom = custom_row.clone();
            let weak = Rc::downgrade(self);
            btn.connect_toggled(move |b| {
                if sync.get() {
                    return;
                }
                if !b.is_active() {
                    // Prevent untoggling the active chip (radio behavior).
                    if aspect_dd.selected() == idx as u32 {
                        sync.set(true);
                        b.set_active(true);
                        sync.set(false);
                    }
                    return;
                }
                sync.set(true);
                for (j, other) in chips.iter().enumerate() {
                    if j != idx {
                        other.set_active(false);
                    }
                }
                sync.set(false);
                custom.set_visible(idx == 7);
                aspect_dd.set_selected(idx as u32);
                if let Some(ui) = weak.upgrade() {
                    ui.apply_crop_aspect_to_rect();
                }
            });
        }
        {
            let chips = Rc::clone(&chips_rc);
            let sync = Rc::clone(&chip_sync);
            let custom = custom_row.clone();
            aspect.connect_selected_notify(move |dd| {
                let sel = dd.selected() as usize;
                custom.set_visible(sel == 7);
                if !sync.get() {
                    sync.set(true);
                    for (j, btn) in chips.iter().enumerate() {
                        btn.set_active(j == sel);
                    }
                    sync.set(false);
                }
            });
        }
        {
            let swap_cb = swap.clone();
            let weak = Rc::downgrade(self);
            swap_btn.connect_toggled(move |btn| {
                swap_cb.set_active(btn.is_active());
                if let Some(ui) = weak.upgrade() {
                    if !ui.geometry_initializing.get() && ui.active_tool.get() == "crop" {
                        ui.swap_crop_rect_orientation();
                    }
                }
            });
        }

        let apply = gtk::Button::with_label("Apply crop");
        panel.append(&apply);
        self.geometry_buttons.borrow_mut().push(apply.clone());
        let weak = Rc::downgrade(self);
        apply.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                if !ui.finish_geometry_numbers("crop")
                    || !matches!(ui.geometry_changed("crop"), Ok(true))
                {
                    return;
                }
                let values = [x.value(), y.value(), w.value(), h.value(), ratio.value()];
                let selected = aspect.selected();
                let swapped = swap.is_active();
                ui.geometry_edit("crop", move |s| {
                    let current = s.snapshot().state.canvas().clone();
                    let ratio = crop_aspect_ratio(selected, &current, values[4]).map(|r| {
                        if swapped {
                            1. / r
                        } else {
                            r
                        }
                    });
                    let geometry = CanvasEdit::crop_rect(
                        &current,
                        [
                            values[0],
                            values[1],
                            values[0] + values[2],
                            values[1] + values[3],
                        ],
                        ratio,
                    )?;
                    s.apply_canvas(geometry)
                });
            }
        });
        self.geometry_cancel(panel, "crop");
    }

    fn rotate_panel(self: &Rc<Self>, panel: &gtk::Box) {
        // Large, prominent 2x2 Orientation buttons at the VERY TOP with custom
        // crisp studio vector icons.
        let orient_title = gtk::Label::new(Some("Orientation"));
        orient_title.add_css_class("inspector-section-title");
        orient_title.set_xalign(0.);
        panel.append(&orient_title);

        let orient_grid = gtk::Grid::new();
        orient_grid.add_css_class("orientation-action-grid");
        orient_grid.set_row_spacing(6);
        orient_grid.set_column_spacing(6);
        orient_grid.set_column_homogeneous(true);
        for (idx, (name, label, tooltip, kind)) in [
            (
                "rotate-left-90",
                "Rotate Left",
                "Rotate 90° counter-clockwise ([)",
                0u8,
            ),
            (
                "rotate-right-90",
                "Rotate Right",
                "Rotate 90° clockwise (])",
                1u8,
            ),
            (
                "flip-horizontal",
                "Flip Horizontal",
                "Mirror left-to-right",
                2u8,
            ),
            (
                "flip-vertical",
                "Flip Vertical",
                "Mirror top-to-bottom",
                3u8,
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let button = gtk::Button::new();
            button.set_widget_name(name);
            button.add_css_class("orientation-button");
            button.set_tooltip_text(Some(tooltip));
            let content = gtk::Box::new(gtk::Orientation::Vertical, 4);
            content.set_halign(gtk::Align::Center);
            content.set_valign(gtk::Align::Center);
            let icon = orientation_icon(kind);
            let text = gtk::Label::new(Some(label));
            text.add_css_class("orientation-button-label");
            content.append(&icon);
            content.append(&text);
            button.set_child(Some(&content));
            orient_grid.attach(&button, (idx % 2) as i32, (idx / 2) as i32, 1, 1);
            self.geometry_buttons.borrow_mut().push(button.clone());
            let weak = Rc::downgrade(self);
            button.connect_clicked(move |_| {
                if let Some(ui) = weak.upgrade() {
                    ui.geometry_edit("rotate", move |s| {
                        s.cancel()?;
                        let current = s.document.snapshot().state.canvas().clone();
                        let geometry = match kind {
                            0 => CanvasEdit::Rotate { quarter_turns: 3 },
                            1 => CanvasEdit::Rotate { quarter_turns: 1 },
                            _ => CanvasEdit::flip(&current, kind == 2)?,
                        };
                        s.apply_canvas(geometry)
                    });
                }
            });
        }
        panel.append(&orient_grid);
        panel.append(&gtk::Separator::new(gtk::Orientation::Horizontal));

        let str_title = gtk::Label::new(Some("Straighten"));
        str_title.add_css_class("inspector-section-title");
        str_title.set_xalign(0.);
        panel.append(&str_title);

        let horizon_hint =
            body("Drag directly along a tilted horizon or vertical edge on the photo.");
        horizon_hint.add_css_class("geometry-hint");
        panel.append(&horizon_hint);

        let angle = number(panel, "Angle (degrees)", -45., 45., 0., 0.1);
        let slider = gtk::Scale::with_range(gtk::Orientation::Horizontal, -45., 45., 0.1);
        slider.set_widget_name("straighten-slider");
        slider.set_digits(1);
        slider.set_round_digits(-1);
        slider.set_draw_value(false);
        slider.update_property(&[gtk::accessible::Property::Label("Straighten angle")]);
        let double_click = gtk::GestureClick::new();
        double_click.set_button(1);
        let angle_reset = angle.downgrade();
        double_click.connect_pressed(move |_, n, _, _| {
            if n == 2 {
                if let Some(angle) = angle_reset.upgrade() {
                    angle.set_value(0.);
                }
            }
        });
        slider.add_controller(double_click);
        panel.append(&stepper::wrap_studio_scale(&slider, 0.));

        let angle_weak = angle.downgrade();
        let weak = Rc::downgrade(self);
        let slider_handler = slider.connect_value_changed(move |slider| {
            if let Some(angle) = angle_weak.upgrade() {
                angle.set_value(slider.value());
                if let Some(ui) = weak.upgrade().filter(|ui| {
                    !ui.geometry_initializing.get() && ui.active_tool.get() == "rotate"
                }) {
                    ui.stage_geometry();
                    ui.geometry_field.set(Some(slider.upcast_ref()));
                    slider.add_css_class("pending-edit");
                    ui.update_geometry_preview();
                    ui.update_geometry_actions();
                    ui.update_local_overlay();
                }
            }
        });
        let slider_weak = slider.downgrade();
        angle.connect_value_changed(move |angle| {
            if let Some(slider) = slider_weak.upgrade() {
                slider.block_signal(&slider_handler);
                slider.set_value(angle.value());
                slider.unblock_signal(&slider_handler);
            }
        });

        // Default ON: preserves original width × height with ZERO shrinking and ZERO black corners!
        let auto_fill = check(panel, "Auto-fill (keep size)", true);
        auto_fill.set_widget_name("straighten-auto-fill");
        auto_fill.set_tooltip_text(Some(
            "Keeps original photo dimensions and removes corner wedges without shrinking the image",
        ));
        {
            let weak = Rc::downgrade(self);
            auto_fill.connect_toggled(move |_| {
                if let Some(ui) = weak.upgrade() {
                    if !ui.geometry_initializing.get() && ui.active_tool.get() == "rotate" {
                        ui.update_geometry_preview();
                        ui.update_geometry_actions();
                    }
                }
            });
        }

        let apply = gtk::Button::with_label("Apply straighten");
        panel.append(&apply);
        self.geometry_buttons.borrow_mut().push(apply.clone());
        let weak = Rc::downgrade(self);
        apply.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                if !ui.finish_geometry_numbers("rotate")
                    || !matches!(ui.geometry_changed("rotate"), Ok(true))
                {
                    return;
                }
                let deg = angle.value();
                let keep_size = auto_fill.is_active();
                ui.geometry_edit("rotate", move |s| {
                    let current = s.snapshot().state.canvas().clone();
                    let geometry = if keep_size {
                        CanvasEdit::straighten_fill(&current, deg)?
                    } else {
                        CanvasEdit::straighten(&current, deg, false)?
                    };
                    s.apply_canvas(geometry)
                });
            }
        });
        self.geometry_cancel(panel, "rotate");
    }

    fn resize_panel(self: &Rc<Self>, panel: &gtk::Box) {
        let summary = gtk::Label::new(Some("No changes yet"));
        summary.set_widget_name("resize-summary");
        summary.add_css_class("geometry-readout");
        summary.set_xalign(0.);
        summary.set_wrap(true);
        panel.append(&summary);

        let upscale_warn = gtk::Label::new(Some("Upscaling · detail may soften"));
        upscale_warn.set_widget_name("resize-upscale-warning");
        upscale_warn.add_css_class("resize-upscale-warning");
        upscale_warn.set_xalign(0.);
        upscale_warn.set_visible(false);
        panel.append(&upscale_warn);

        let presets_title = gtk::Label::new(Some("Quick presets"));
        presets_title.add_css_class("inspector-section-title");
        presets_title.set_xalign(0.);
        panel.append(&presets_title);

        let presets_row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        presets_row.set_homogeneous(true);
        presets_row.add_css_class("aspect-chip-grid");
        panel.append(&presets_row);

        let wh_pair = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        wh_pair.add_css_class("geometry-pair");
        wh_pair.set_homogeneous(true);
        let w = number(&wh_pair, "Width (px)", 1., 131072., 1., 1.);
        w.set_widget_name("geometry-width");
        let h = number(&wh_pair, "Height (px)", 1., 131072., 1., 1.);
        h.set_widget_name("geometry-height");
        panel.append(&wh_pair);

        let link = check(panel, "Link aspect", true);
        for (source, target, axis) in [(&w, &h, 0), (&h, &w, 1)] {
            let target = target.downgrade();
            let link = link.clone();
            let weak_ui = Rc::downgrade(self);
            source.connect_value_changed(move |source| {
                let Some(ui) = weak_ui
                    .upgrade()
                    .filter(|ui| !ui.geometry_initializing.get() && link.is_active())
                else {
                    return;
                };
                let Some([width, height]) =
                    ui.tabs.borrow().active().and_then(|tab| tab.dimensions())
                else {
                    return;
                };
                let dimensions = [f64::from(width), f64::from(height)];
                if let Some(target) = target.upgrade() {
                    ui.geometry_initializing.set(true);
                    target.set_value(
                        (source.value() * dimensions[1 - axis] / dimensions[axis])
                            .round()
                            .max(1.),
                    );
                    ui.geometry_initializing.set(false);
                }
            });
        }

        for (label, preset) in [
            ("50%", ResizePreset::Percent(50)),
            ("75%", ResizePreset::Percent(75)),
            ("1080p", ResizePreset::LongEdge(1920)),
            ("4K", ResizePreset::LongEdge(3840)),
            ("200%", ResizePreset::Percent(200)),
        ] {
            let btn = gtk::Button::with_label(label);
            btn.add_css_class("aspect-chip");
            let w_weak = w.downgrade();
            let h_weak = h.downgrade();
            let weak_ui = Rc::downgrade(self);
            btn.connect_clicked(move |_| {
                let Some(ui) = weak_ui.upgrade() else {
                    return;
                };
                let Some([cw, ch]) = ui.tabs.borrow().active().and_then(|t| t.dimensions()) else {
                    return;
                };
                let (nw, nh) = match preset {
                    ResizePreset::Percent(pct) => (
                        ((f64::from(cw) * f64::from(pct) / 100.).round() as u32).max(1),
                        ((f64::from(ch) * f64::from(pct) / 100.).round() as u32).max(1),
                    ),
                    ResizePreset::LongEdge(edge) => {
                        let scale = f64::from(edge) / f64::from(cw.max(ch).max(1));
                        (
                            ((f64::from(cw) * scale).round() as u32).max(1),
                            ((f64::from(ch) * scale).round() as u32).max(1),
                        )
                    }
                };
                ui.geometry_initializing.set(true);
                if let Some(ws) = w_weak.upgrade() {
                    ws.set_value(f64::from(nw));
                    ws.sync_text_from_value();
                }
                if let Some(hs) = h_weak.upgrade() {
                    hs.set_value(f64::from(nh));
                    hs.sync_text_from_value();
                }
                ui.geometry_initializing.set(false);
                ui.stage_geometry();
                ui.update_geometry_actions();
            });
            presets_row.append(&btn);
        }

        let note = body("Image resampling · Lanczos3");
        note.add_css_class("geometry-hint");
        panel.append(&note);

        let apply = gtk::Button::with_label("Apply resize");
        apply.set_tooltip_text(Some("Apply Lanczos3 canvas resize"));
        panel.append(&apply);
        self.geometry_buttons.borrow_mut().push(apply.clone());
        let weak = Rc::downgrade(self);
        apply.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                if !ui.finish_geometry_numbers("resize")
                    || !matches!(ui.geometry_changed("resize"), Ok(true))
                {
                    return;
                }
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
        self.geometry_cancel(panel, "resize");
    }

    fn transform_panel(self: &Rc<Self>, panel: &gtk::Box) {
        let mode = choice(panel, "Transform", &["Affine", "Perspective"]);
        let hint = body(
            "Drag corner anchors directly on the photo · corners scale, top handle rotates, center moves.",
        );
        hint.set_widget_name("transform-hint");
        hint.add_css_class("geometry-hint");
        panel.append(&hint);

        // Quick interactive Keystone sliders for Perspective mode
        let keystone_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
        keystone_box.set_visible(false);
        let kv_slider = gtk::Scale::with_range(gtk::Orientation::Horizontal, -100., 100., 0.5);
        kv_slider.set_widget_name("keystone-vertical");
        kv_slider.set_draw_value(false);
        let kh_slider = gtk::Scale::with_range(gtk::Orientation::Horizontal, -100., 100., 0.5);
        kh_slider.set_widget_name("keystone-horizontal");
        kh_slider.set_draw_value(false);
        let kr_slider = gtk::Scale::with_range(gtk::Orientation::Horizontal, -45., 45., 0.1);
        kr_slider.set_widget_name("keystone-rotate");
        kr_slider.set_draw_value(false);
        let ks_slider = gtk::Scale::with_range(gtk::Orientation::Horizontal, 50., 200., 0.5);
        ks_slider.set_widget_name("keystone-scale");
        ks_slider.set_value(100.);
        ks_slider.set_draw_value(false);
        for (title, slider, neutral, suffix) in [
            ("Vertical keystone", &kv_slider, 0., ""),
            ("Horizontal keystone", &kh_slider, 0., ""),
            ("Rotate", &kr_slider, 0., "°"),
            ("Scale", &ks_slider, 100., "%"),
        ] {
            let hdr = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            let lbl = gtk::Label::new(Some(title));
            lbl.set_xalign(0.);
            lbl.set_hexpand(true);
            lbl.add_css_class("dim-label");
            let val_lbl = gtk::Label::new(Some(&format!("{neutral:.0}{suffix}")));
            val_lbl.set_xalign(1.);
            val_lbl.add_css_class("numeric");
            val_lbl.add_css_class("dim-label");
            hdr.append(&lbl);
            hdr.append(&val_lbl);
            keystone_box.append(&hdr);
            let val_weak = val_lbl.downgrade();
            let sfx = suffix.to_string();
            slider.connect_value_changed(move |s| {
                if let Some(l) = val_weak.upgrade() {
                    let v = s.value();
                    if sfx == "°" {
                        l.set_text(&format!("{v:+.1}°"));
                    } else if sfx == "%" {
                        l.set_text(&format!("{v:.0}%"));
                    } else {
                        l.set_text(&format!("{v:+.0}"));
                    }
                }
            });
            let dbl = gtk::GestureClick::new();
            dbl.set_button(1);
            let s_weak = slider.downgrade();
            dbl.connect_pressed(move |_, n, _, _| {
                if n == 2 {
                    if let Some(s) = s_weak.upgrade() {
                        s.set_value(neutral);
                    }
                }
            });
            slider.add_controller(dbl);
            keystone_box.append(&stepper::wrap_studio_scale(slider, neutral));
        }
        panel.append(&keystone_box);

        // Quick Affine Rotation & Scale sliders (synchronized with anchors + manual fields)
        let affine_quick = gtk::Box::new(gtk::Orientation::Vertical, 6);
        let af_rot = gtk::Scale::with_range(gtk::Orientation::Horizontal, -180., 180., 0.1);
        af_rot.set_widget_name("affine-quick-rotation");
        af_rot.set_draw_value(false);
        let af_scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 10., 300., 0.5);
        af_scale.set_widget_name("affine-quick-scale");
        af_scale.set_value(100.);
        af_scale.set_draw_value(false);
        for (title, slider, neutral, suffix) in [
            ("Rotation", &af_rot, 0., "°"),
            ("Scale", &af_scale, 100., "%"),
        ] {
            let hdr = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            let lbl = gtk::Label::new(Some(title));
            lbl.set_xalign(0.);
            lbl.set_hexpand(true);
            lbl.add_css_class("dim-label");
            let val_lbl = gtk::Label::new(Some(&if suffix == "°" {
                "0.0°".to_string()
            } else {
                "100%".to_string()
            }));
            val_lbl.set_xalign(1.);
            val_lbl.add_css_class("numeric");
            val_lbl.add_css_class("dim-label");
            hdr.append(&lbl);
            hdr.append(&val_lbl);
            affine_quick.append(&hdr);
            let val_weak = val_lbl.downgrade();
            let sfx = suffix.to_string();
            slider.connect_value_changed(move |s| {
                if let Some(l) = val_weak.upgrade() {
                    let v = s.value();
                    if sfx == "°" {
                        l.set_text(&format!("{v:+.1}°"));
                    } else {
                        l.set_text(&format!("{v:.0}%"));
                    }
                }
            });
            let dbl = gtk::GestureClick::new();
            dbl.set_button(1);
            let s_weak = slider.downgrade();
            dbl.connect_pressed(move |_, n, _, _| {
                if n == 2 {
                    if let Some(s) = s_weak.upgrade() {
                        s.set_value(neutral);
                    }
                }
            });
            slider.add_controller(dbl);
            affine_quick.append(&stepper::wrap_studio_scale(slider, neutral));
        }
        panel.append(&affine_quick);

        // Collapsed Manual Coordinates disclosure using a flat toggle + direct box child
        // so steppers remain attached and synced in the GTK widget tree even when collapsed.
        let manual_toggle = gtk::ToggleButton::with_label("▸ Manual coordinates");
        manual_toggle.set_widget_name("transform-manual-toggle");
        manual_toggle.add_css_class("flat");
        manual_toggle.add_css_class("compact-action");
        manual_toggle.set_halign(gtk::Align::Start);
        panel.append(&manual_toggle);

        let manual_body = gtk::Box::new(gtk::Orientation::Vertical, 6);
        manual_body.set_visible(false);
        let affine = gtk::Box::new(gtk::Orientation::Vertical, 6);
        let perspective = gtk::Box::new(gtk::Orientation::Vertical, 6);
        manual_body.append(&affine);
        manual_body.append(&perspective);
        for label in &AFFINE_FIELDS[..5] {
            number(&affine, label, -131072., 131072., 0., 0.1);
        }
        number(&affine, "Scale x (%)", -10000., 10000., 100., 0.1);
        number(&affine, "Scale y (%)", -10000., 10000., 100., 0.1);
        for label in CORNER_FIELDS
            .into_iter()
            .flatten()
            .chain(["Center x", "Center y"])
        {
            number(&perspective, label, -131072., 131072., 0., 0.1);
        }
        perspective.set_visible(false);
        panel.append(&manual_body);
        {
            let body_box = manual_body.clone();
            manual_toggle.connect_toggled(move |btn| {
                let open = btn.is_active();
                body_box.set_visible(open);
                btn.set_label(if open {
                    "▾ Manual coordinates"
                } else {
                    "▸ Manual coordinates"
                });
            });
        }

        // Wire Keystone sliders -> 4 perspective corners + live preview
        for slider in [&kv_slider, &kh_slider, &kr_slider, &ks_slider] {
            let kv = kv_slider.downgrade();
            let kh = kh_slider.downgrade();
            let kr = kr_slider.downgrade();
            let ks = ks_slider.downgrade();
            let weak = Rc::downgrade(self);
            slider.connect_value_changed(move |_| {
                let Some(ui) = weak.upgrade().filter(|ui| {
                    !ui.geometry_initializing.get() && ui.active_tool.get() == "transform"
                }) else {
                    return;
                };
                if ui.tool_choice_index("transform", "Transform") != 1 {
                    return;
                }
                let (Some(kv), Some(kh), Some(kr), Some(ks)) =
                    (kv.upgrade(), kh.upgrade(), kr.upgrade(), ks.upgrade())
                else {
                    return;
                };
                ui.apply_keystone_sliders(kv.value(), kh.value(), kr.value(), ks.value());
            });
        }
        // Wire Affine quick sliders -> Affine fields + on-canvas anchors + live preview
        {
            let weak = Rc::downgrade(self);
            af_rot.connect_value_changed(move |s| {
                let Some(ui) = weak.upgrade().filter(|ui| {
                    !ui.geometry_initializing.get() && ui.active_tool.get() == "transform"
                }) else {
                    return;
                };
                if let Some(spin) = ui.tool_spin("transform", "Rotation (degrees)") {
                    spin.set_value(s.value());
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            af_scale.connect_value_changed(move |s| {
                let Some(ui) = weak.upgrade().filter(|ui| {
                    !ui.geometry_initializing.get() && ui.active_tool.get() == "transform"
                }) else {
                    return;
                };
                ui.geometry_initializing.set(true);
                if let Some(sx) = ui.tool_spin("transform", "Scale x (%)") {
                    sx.set_value(s.value());
                }
                if let Some(sy) = ui.tool_spin("transform", "Scale y (%)") {
                    sy.set_value(s.value());
                }
                ui.geometry_initializing.set(false);
                ui.stage_geometry();
                ui.read_local_numbers("transform");
                ui.update_geometry_preview();
                ui.update_geometry_actions();
            });
        }

        let weak = Rc::downgrade(self);
        let hint_lbl = hint.clone();
        mode.connect_selected_notify(move |mode| {
            let is_affine = mode.selected() == 0;
            affine.set_visible(is_affine);
            affine_quick.set_visible(is_affine);
            perspective.set_visible(!is_affine);
            keystone_box.set_visible(!is_affine);
            hint_lbl.set_text(if is_affine {
                "Drag corner anchors directly on the photo · corners scale, top handle rotates, center moves."
            } else {
                "Drag the 4 corner anchors or center handle directly on the photo, or adjust Keystone sliders."
            });
            if let Some(ui) = weak.upgrade() {
                if ui.active_tool.get() == "transform" && !ui.geometry_initializing.get() {
                    ui.read_local_numbers("transform");
                    ui.update_geometry_preview();
                    ui.update_geometry_actions();
                }
            }
        });

        let apply = gtk::Button::with_label("Apply transform");
        panel.append(&apply);
        self.geometry_buttons.borrow_mut().push(apply.clone());
        let weak = Rc::downgrade(self);
        apply.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                if !ui.finish_geometry_numbers("transform")
                    || !matches!(ui.geometry_changed("transform"), Ok(true))
                {
                    return;
                }
                let Some(delta) = ui
                    .tabs
                    .borrow()
                    .active()
                    .and_then(|t| t.dimensions())
                    .and_then(|size| ui.transform_delta(size).ok())
                    .filter(|&delta| transform_changed(delta))
                else {
                    return;
                };
                ui.geometry_edit("transform", move |s| {
                    let target = s
                        .selected
                        .ok_or(CoreError::InvalidParameter("transform target"))?;
                    s.apply_transform(transformed_layer(&s.snapshot().state, target, delta)?)
                });
            }
        });
        self.geometry_cancel(panel, "transform");
    }

    fn geometry_cancel(self: &Rc<Self>, panel: &gtk::Box, id: &'static str) {
        panel.add_css_class("geometry-card");
        // Insert a clean Pending status pill right under the panel heading
        let pending = gtk::Label::new(Some("● Pending · Enter to apply · Esc to cancel"));
        pending.set_widget_name("geometry-pending-badge");
        pending.add_css_class("geometry-pending-badge");
        pending.set_xalign(0.);
        pending.set_visible(false);
        if let Some(first) = panel.first_child() {
            panel.insert_child_after(&pending, Some(&first));
        }
        let apply = panel.last_child().and_downcast::<gtk::Button>().unwrap();
        apply.add_css_class("suggested-action");
        apply.set_hexpand(true);
        panel.remove(&apply);
        let footer = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        footer.add_css_class("geometry-footer");
        let reset = gtk::Button::with_label("Reset");
        reset.set_tooltip_text(Some("Reset staged adjustments"));
        let weak = Rc::downgrade(self);
        reset.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.reset_geometry(id);
            }
        });
        footer.append(&reset);
        let cancel = gtk::Button::with_label("Cancel");
        cancel.set_tooltip_text(Some("Discard staged changes (Esc)"));
        footer.append(&cancel);
        footer.append(&apply);
        panel.append(&footer);
        let weak = Rc::downgrade(self);
        cancel.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.cancel_geometry_values(id);
                ui.canvas.grab_focus();
            }
        });
    }
    pub(super) fn geometry_fields(
        &self,
        id: &str,
        panel: &gtk::Widget,
    ) -> Vec<stepper::CenteredStepper> {
        let mut fields = spins(panel);
        if id == "transform" {
            let affine = self.tool_choice_index(id, "Transform") == 0;
            fields.retain(|spin| AFFINE_FIELDS.contains(&spin.widget_name().as_str()) == affine);
        }
        fields
    }

    fn geometry_binding(&self) -> Option<GeometryBinding> {
        self.tabs.borrow().active().and_then(|tab| {
            let session = tab.session.as_ref()?;
            Some(GeometryBinding {
                tab: tab.id,
                revision: session.document.revision(),
                layer: session.selected,
            })
        })
    }

    pub(super) fn stage_geometry(&self) {
        if !self.geometry_initializing.get() {
            self.geometry_field.set(None);
            if self.geometry_gesture.get().is_none() {
                self.geometry_gesture.set(self.geometry_binding());
            }
        }
    }

    pub(super) fn cancel_geometry_values(&self, id: &'static str) -> bool {
        let cancelled = self.cancel_local();
        let numbers = self.local.borrow().numbers.clone();
        let fields = numbers
            .iter()
            .filter_map(|(name, value)| self.tool_spin(id, name).map(|spin| (spin, *value)))
            .collect::<Vec<_>>();
        self.geometry_field.set(None);
        let changed = self.geometry_gesture.take().is_some()
            || cancelled
            || fields.iter().any(|(spin, value)| {
                spin.value() != *value
                    || spin.has_css_class("error")
                    || spin.text() != super::inspector::numeric_text(spin.value(), spin.digits())
            });
        if !changed {
            return false;
        }
        self.geometry_initializing.set(true);
        for (spin, value) in fields {
            spin.cancel_step();
            super::inspector::cancel_native_edit(spin.root());
            spin.remove_css_class("error");
            spin.remove_css_class("pending-edit");
            spin.set_value(value);
            spin.sync_text_from_value();
        }
        if let Some(slider) = self.straighten_slider() {
            super::inspector::cancel_native_edit(&slider);
            slider.remove_css_class("pending-edit");
            slider.set_value(0.);
        }
        self.reset_transform_quick_sliders();
        self.geometry_initializing.set(false);
        self.canvas.set_preview_transform(None);
        if id == "crop" || id == "transform" {
            self.start_local_tool(id);
        } else {
            self.clear_geometry_overlay();
        }
        self.update_geometry_actions();
        true
    }

    fn reset_transform_quick_sliders(&self) {
        let Some(panel) = self.tool_pages.child_by_name("transform") else {
            return;
        };
        for widget in text_widgets(&panel) {
            if let Some(scale) = widget.downcast_ref::<gtk::Scale>() {
                match scale.widget_name().as_str() {
                    "keystone-vertical"
                    | "keystone-horizontal"
                    | "keystone-rotate"
                    | "affine-quick-rotation" => scale.set_value(0.),
                    "keystone-scale" | "affine-quick-scale" => scale.set_value(100.),
                    _ => {}
                }
            }
        }
    }

    pub(super) fn update_geometry_preview(&self) {
        let tool = self.active_tool.get();
        let Some([cw, ch]) = self.tabs.borrow().active().and_then(|t| t.dimensions()) else {
            self.canvas.set_preview_transform(None);
            return;
        };
        if tool == "rotate" {
            let deg = self.tool_value("rotate", "Angle (degrees)");
            if !deg.is_finite() || deg.abs() < 1e-4 {
                self.canvas.set_preview_transform(None);
                return;
            }
            let keep_size = self
                .tool_pages
                .child_by_name("rotate")
                .map(|p| {
                    text_widgets(&p)
                        .into_iter()
                        .filter_map(|w| w.downcast::<gtk::CheckButton>().ok())
                        .any(|c| {
                            c.label().as_deref() == Some("Auto-fill (keep size)") && c.is_active()
                        })
                })
                .unwrap_or(true);
            let scale = if keep_size {
                CanvasEdit::straighten_fill_scale(cw, ch, deg)
            } else {
                1.0
            };
            let rad = deg.to_radians();
            let (sin, cos) = rad.sin_cos();
            let cx = f64::from(cw) * 0.5;
            let cy = f64::from(ch) * 0.5;
            let a = scale * cos;
            let b = -scale * sin;
            let c = cx - a * cx - b * cy;
            let d = scale * sin;
            let e = scale * cos;
            let f = cy - d * cx - e * cy;
            self.canvas
                .set_preview_transform(Some(([a, b, c, d, e, f, 0., 0., 1.], keep_size)));
            return;
        }
        if tool == "transform" {
            match self.transform_delta([cw, ch]) {
                Ok(delta) if transform_changed(delta) => {
                    self.canvas
                        .set_preview_transform(Some((*delta.matrix(), false)));
                }
                _ => self.canvas.set_preview_transform(None),
            }
            return;
        }
        self.canvas.set_preview_transform(None);
    }

    pub(super) fn apply_crop_aspect_to_rect(&self) {
        if self.geometry_initializing.get() || self.active_tool.get() != "crop" {
            return;
        }
        let Some([cw, ch]) = self.tabs.borrow().active().and_then(|t| t.dimensions()) else {
            return;
        };
        let fw = f64::from(cw);
        let fh = f64::from(ch);
        let idx = self.tool_choice_index("crop", "Aspect");
        let custom = self.tool_value("crop", "Custom aspect");
        let swapped = self
            .tool_pages
            .child_by_name("crop")
            .map(|p| {
                text_widgets(&p)
                    .into_iter()
                    .filter_map(|w| w.downcast::<gtk::CheckButton>().ok())
                    .any(|c| c.label().as_deref() == Some("Swap orientation") && c.is_active())
            })
            .unwrap_or(false);
        let mut target_ratio = match idx {
            0 => None,
            1 => Some(fw / fh),
            2 => Some(1.0),
            3 => Some(4.0 / 3.0),
            4 => Some(3.0 / 2.0),
            5 => Some(16.0 / 9.0),
            6 => Some(5.0 / 4.0),
            _ => Some(custom.max(0.01)),
        };
        if let Some(r) = target_ratio.as_mut() {
            if swapped && *r > 0. {
                *r = 1. / *r;
            }
        }
        let Some(ratio) = target_ratio else {
            self.update_geometry_actions();
            self.update_local_overlay();
            return;
        };
        let x0 = self.tool_value("crop", "X (px)");
        let y0 = self.tool_value("crop", "Y (px)");
        let w0 = self.tool_value("crop", "geometry-width").max(1.);
        let h0 = self.tool_value("crop", "geometry-height").max(1.);
        let cx = x0 + w0 * 0.5;
        let cy = y0 + h0 * 0.5;
        // Fit the largest rectangle matching `ratio` within the current crop rect (or canvas)
        let (mut nw, mut nh) = if w0 / h0 > ratio {
            (h0 * ratio, h0)
        } else {
            (w0, w0 / ratio)
        };
        if nw > fw {
            nw = fw;
            nh = nw / ratio;
        }
        if nh > fh {
            nh = fh;
            nw = nh * ratio;
        }
        nw = nw.round().clamp(1., fw);
        nh = nh.round().clamp(1., fh);
        let nx = (cx - nw * 0.5).round().clamp(0., (fw - nw).max(0.));
        let ny = (cy - nh * 0.5).round().clamp(0., (fh - nh).max(0.));
        self.geometry_initializing.set(true);
        for (name, val) in [
            ("X (px)", nx),
            ("Y (px)", ny),
            ("geometry-width", nw),
            ("geometry-height", nh),
        ] {
            if let Some(spin) = self.tool_spin("crop", name) {
                spin.set_value(val);
                spin.sync_text_from_value();
            }
        }
        self.geometry_initializing.set(false);
        self.stage_geometry();
        self.read_local_numbers("crop");
        self.update_geometry_actions();
    }

    pub(super) fn swap_crop_rect_orientation(&self) {
        let Some([cw, ch]) = self.tabs.borrow().active().and_then(|t| t.dimensions()) else {
            return;
        };
        let fw = f64::from(cw);
        let fh = f64::from(ch);
        let x0 = self.tool_value("crop", "X (px)");
        let y0 = self.tool_value("crop", "Y (px)");
        let w0 = self.tool_value("crop", "geometry-width").max(1.);
        let h0 = self.tool_value("crop", "geometry-height").max(1.);
        let cx = x0 + w0 * 0.5;
        let cy = y0 + h0 * 0.5;
        let mut nw = h0;
        let mut nh = w0;
        if nw > fw {
            let s = fw / nw;
            nw *= s;
            nh *= s;
        }
        if nh > fh {
            let s = fh / nh;
            nw *= s;
            nh *= s;
        }
        nw = nw.round().clamp(1., fw);
        nh = nh.round().clamp(1., fh);
        let nx = (cx - nw * 0.5).round().clamp(0., (fw - nw).max(0.));
        let ny = (cy - nh * 0.5).round().clamp(0., (fh - nh).max(0.));
        self.geometry_initializing.set(true);
        for (name, val) in [
            ("X (px)", nx),
            ("Y (px)", ny),
            ("geometry-width", nw),
            ("geometry-height", nh),
        ] {
            if let Some(spin) = self.tool_spin("crop", name) {
                spin.set_value(val);
                spin.sync_text_from_value();
            }
        }
        self.geometry_initializing.set(false);
        self.stage_geometry();
        self.read_local_numbers("crop");
        self.update_geometry_actions();
    }

    fn apply_keystone_sliders(&self, kv: f64, kh: f64, rot_deg: f64, scale_pct: f64) {
        let Some([cw, ch]) = self.tabs.borrow().active().and_then(|t| t.dimensions()) else {
            return;
        };
        let fw = f64::from(cw);
        let fh = f64::from(ch);
        let cx = fw * 0.5;
        let cy = fh * 0.5;
        let s = (scale_pct / 100.).clamp(0.1, 4.0);
        let rad = rot_deg.to_radians();
        let (sin, cos) = rad.sin_cos();
        // Normalized keystone offsets in [-0.38, +0.38] so quad always remains convex
        let v = (kv / 100.) * 0.35;
        let h = (kh / 100.) * 0.35;
        let top_dx = fw * v;
        let bot_dx = -fw * v;
        let left_dy = fh * h;
        let right_dy = -fh * h;
        let base = [
            [0. + top_dx.max(0.), 0. + left_dy.max(0.)],
            [fw - top_dx.max(0.), 0. + right_dy.max(0.)],
            [fw - bot_dx.max(0.), fh - right_dy.max(0.)],
            [0. + bot_dx.max(0.), fh - left_dy.max(0.)],
        ];
        // Apply negative-side pinch symmetrically
        let mut pts = base;
        if top_dx < 0. {
            pts[0][0] = 0. + top_dx;
            pts[1][0] = fw - top_dx;
        }
        if bot_dx < 0. {
            pts[3][0] = 0. + bot_dx;
            pts[2][0] = fw - bot_dx;
        }
        if left_dy < 0. {
            pts[0][1] = 0. + left_dy;
            pts[3][1] = fh - left_dy;
        }
        if right_dy < 0. {
            pts[1][1] = 0. + right_dy;
            pts[2][1] = fh - right_dy;
        }
        let corners = pts.map(|[px, py]| {
            let rx = (px - cx) * s;
            let ry = (py - cy) * s;
            [
                (cx + rx * cos - ry * sin).round(),
                (cy + rx * sin + ry * cos).round(),
            ]
        });
        self.geometry_initializing.set(true);
        for (names, pt) in CORNER_FIELDS.iter().zip(corners.iter()) {
            if let Some(sx) = self.tool_spin("transform", names[0]) {
                sx.set_value(pt[0]);
                sx.sync_text_from_value();
            }
            if let Some(sy) = self.tool_spin("transform", names[1]) {
                sy.set_value(pt[1]);
                sy.sync_text_from_value();
            }
        }
        if let Some(cx_s) = self.tool_spin("transform", "Center x") {
            cx_s.set_value(cx);
            cx_s.sync_text_from_value();
        }
        if let Some(cy_s) = self.tool_spin("transform", "Center y") {
            cy_s.set_value(cy);
            cy_s.sync_text_from_value();
        }
        self.geometry_initializing.set(false);
        self.stage_geometry();
        self.read_local_numbers("transform");
        self.update_geometry_preview();
        self.update_geometry_actions();
    }

    pub(super) fn sync_affine_quick_sliders(&self) {
        let Some(panel) = self.tool_pages.child_by_name("transform") else {
            return;
        };
        let rot_v = self.tool_value("transform", "Rotation (degrees)");
        let sx_v = self.tool_value("transform", "Scale x (%)");
        for widget in text_widgets(&panel) {
            if let Ok(scale) = widget.downcast::<gtk::Scale>() {
                match scale.widget_name().as_str() {
                    "affine-quick-rotation" => scale.set_value(rot_v),
                    "affine-quick-scale" => scale.set_value(sx_v.clamp(10., 300.)),
                    _ => {}
                }
            }
        }
    }

    fn straighten_slider(&self) -> Option<gtk::Scale> {
        let panel = self.tool_pages.child_by_name("rotate")?;
        text_widgets(&panel)
            .into_iter()
            .find(|widget| widget.widget_name() == "straighten-slider")
            .and_downcast()
    }

    fn finish_geometry_numbers(&self, id: &str) -> bool {
        if self
            .geometry_rebase_pending
            .get()
            .is_some_and(|(tool, _, _)| tool == id)
            || self.redo_prompt.get()
        {
            return false;
        }
        let Some(panel) = self.tool_pages.child_by_name(id) else {
            return false;
        };
        let fields = self.geometry_fields(id, &panel);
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
        let Some(binding) = self.geometry_binding() else {
            return;
        };
        if self
            .geometry_gesture
            .take()
            .is_some_and(|initial| initial != binding)
        {
            self.message("The geometry target changed. Repeat the edit on its current state.");
            self.rebase_geometry(id);
            return;
        }
        let weak = Rc::downgrade(self);
        self.edit(
            move |s| {
                if s.document.revision() != binding.revision || s.selected != binding.layer {
                    return Err(CoreError::StalePreimage);
                }
                edit(s)?;
                let rebase = (id, binding.tab, s.document.revision());
                if let Some(ui) = weak.upgrade() {
                    ui.geometry_rebase_pending.set(Some(rebase));
                }
                glib::idle_add_local_once(move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.settle_geometry_rebase(rebase);
                    }
                });
                Ok(())
            },
            true,
        );
        if self.redo_prompt.get() {
            self.cancel_geometry_values(id);
        } else if let Some(rebase) = self
            .geometry_rebase_pending
            .get()
            .filter(|rebase| rebase.0 == id)
        {
            self.settle_geometry_rebase(rebase);
        }
    }

    fn settle_geometry_rebase(&self, rebase: (&'static str, TabId, Revision)) {
        let (tool, tab, revision) = rebase;
        if self.geometry_rebase_pending.get() == Some(rebase) {
            self.geometry_rebase_pending.take();
            if self.active_tool.get() == tool
                && self
                    .geometry_binding()
                    .is_some_and(|current| current.tab == tab && current.revision == revision)
            {
                self.rebase_geometry(tool);
            } else {
                self.update_geometry_actions();
            }
        }
    }

    pub(super) fn reset_geometry(self: &Rc<Self>, id: &'static str) {
        self.cancel_local();
        self.cancel_draft();
        self.rebase_geometry(id);
    }

    fn rebase_geometry(&self, id: &'static str) {
        self.geometry_gesture.take();
        self.geometry_field.set(None);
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
                    "Custom aspect" => spin.value(),
                    "Top right x" | "Bottom right x" => f64::from(dimensions[0]),
                    "Bottom right y" | "Bottom left y" => f64::from(dimensions[1]),
                    "Center x" => f64::from(dimensions[0]) / 2.,
                    "Center y" => f64::from(dimensions[1]) / 2.,
                    _ => 0.,
                };
                spin.remove_css_class("error");
                spin.remove_css_class("pending-edit");
                spin.set_value(value);
                spin.sync_text_from_value();
            }
        }
        if id == "rotate" {
            if let Some(slider) = self.straighten_slider() {
                slider.remove_css_class("pending-edit");
                slider.set_value(0.);
            }
        }
        if id == "transform" {
            self.reset_transform_quick_sliders();
        }
        self.geometry_initializing.set(false);
        self.canvas.set_preview_transform(None);
        self.start_local_tool(id);
        if id != "transform" && id != "crop" {
            self.clear_geometry_overlay();
        }

        self.update_geometry_actions();
    }
    pub(super) fn update_geometry_actions(&self) {
        let dims = self.tabs.borrow().active().and_then(|t| t.dimensions());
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
            let is_pending = self.active_tool.get() == id
                && self.geometry_gesture.get().is_some()
                && matches!(result, Ok(true));
            for widget in text_widgets(&panel) {
                if widget.widget_name() == "geometry-pending-badge" {
                    widget.set_visible(is_pending);
                } else if id == "crop" && widget.widget_name() == "crop-readout" {
                    if let Some(lbl) = widget.downcast_ref::<gtk::Label>() {
                        let cw = self.tool_value("crop", "geometry-width").round() as u32;
                        let ch = self.tool_value("crop", "geometry-height").round() as u32;
                        let aspect_name = [
                            "Free", "Original", "1:1", "4:3", "3:2", "16:9", "5:4", "Custom",
                        ]
                        .get(self.tool_choice_index("crop", "Aspect") as usize)
                        .copied()
                        .unwrap_or("Free");
                        let mp = (f64::from(cw) * f64::from(ch)) / 1_000_000.;
                        lbl.set_text(&format!("{cw} × {ch} px · {mp:.2} MP · {aspect_name}"));
                    }
                } else if id == "resize" && widget.widget_name() == "resize-summary" {
                    if let (Some(lbl), Some([ow, oh])) = (widget.downcast_ref::<gtk::Label>(), dims)
                    {
                        let nw = self.tool_value("resize", "geometry-width").round().max(1.) as u32;
                        let nh =
                            self.tool_value("resize", "geometry-height").round().max(1.) as u32;
                        let omp = (f64::from(ow) * f64::from(oh)) / 1_000_000.;
                        let nmp = (f64::from(nw) * f64::from(nh)) / 1_000_000.;
                        let pct = ((f64::from(nw) / f64::from(ow.max(1))) * 100.).round();
                        lbl.set_text(&format!(
                            "{ow} × {oh} ({omp:.2} MP) → {nw} × {nh} ({nmp:.2} MP · {pct:.0}%)"
                        ));
                    }
                } else if id == "resize" && widget.widget_name() == "resize-upscale-warning" {
                    if let Some([ow, oh]) = dims {
                        let nw = self.tool_value("resize", "geometry-width").round() as u32;
                        let nh = self.tool_value("resize", "geometry-height").round() as u32;
                        widget.set_visible(nw > ow || nh > oh);
                    }
                } else if let Some(button) = widget.downcast_ref::<gtk::Button>() {
                    if button.label().as_deref() == Some(label) {
                        button.set_sensitive(
                            self.active_tool.get() == id
                                && self.geometry_gesture.get().is_some()
                                && self
                                    .geometry_rebase_pending
                                    .get()
                                    .is_none_or(|(tool, _, _)| tool != id)
                                && !self.redo_prompt.get()
                                && matches!(result, Ok(true)),
                        );
                        button.set_tooltip_text(Some(match &result {
                            Ok(true) => "Apply validated geometry (Enter)",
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
            && (self.geometry_gesture.get().is_some()
                || self.tool_pages.child_by_name(tool).is_some_and(|panel| {
                    self.geometry_fields(tool, &panel).iter().any(|spin| {
                        spin.has_css_class("error")
                            || super::inspector::spin_input(spin).map_or(true, |value| {
                                let range = spin.adjustment();
                                !(range.lower()..=range.upper()).contains(&value)
                            })
                    })
                }))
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

    pub(super) fn transform_delta(&self, size: [u32; 2]) -> Result<Homography, CoreError> {
        let value = |name| self.tool_value("transform", name);
        if self.tool_choice_index("transform", "Transform") == 0 {
            affine_transform(size, AFFINE_FIELDS.map(value))
        } else {
            quad_transform(size, CORNER_FIELDS.map(|names| names.map(value)))
        }
    }

    fn geometry_changed(&self, id: &'static str) -> Result<bool, CoreError> {
        let panel = self
            .tool_pages
            .child_by_name(id)
            .ok_or(CoreError::InvalidParameter("tool"))?;
        if self
            .geometry_fields(id, &panel)
            .iter()
            .any(|spin| spin.has_css_class("error"))
        {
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
            let delta = self.transform_delta([current.width, current.height])?;
            if !transform_changed(delta) {
                return Ok(false);
            }
            transformed_layer(&state, layer.id, delta)?;
            return Ok(true);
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
            let deg = v("Angle (degrees)");
            if flag("Auto-fill (keep size)") {
                CanvasEdit::straighten_fill(current, deg)?;
            } else {
                CanvasEdit::straighten(current, deg, false)?;
            }
            return Ok(deg != 0.);
        }
        let aspect = crop_aspect_ratio(
            self.tool_choice_index(id, "Aspect"),
            current,
            v("Custom aspect"),
        )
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
        unavailable(
            &panel,
            "Add Raster / Import as Layer",
            "Transparent raster-source allocation and layer-import preparation are unavailable. Open continues to import documents.",
        );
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
        unavailable(
            &panel,
            "Apply mask",
            "Mask resource preparation and mask-target editing are unavailable; saved masks remain intact.",
        );
        choice(
            &panel,
            "Group / layer placement",
            &["Isolated group", "Move Into Group", "Move Out of Group"],
        );
        unavailable(
            &panel,
            "Apply placement",
            "Explicit destination-group selection is unavailable. Existing up/down controls reorder siblings.",
        );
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
        let panel_spins = spins(&panel);
        let buffer = text.buffer();
        self.text_drafts.borrow_mut().insert(
            target,
            TextDraft {
                text: buffer
                    .text(&buffer.start_iter(), &buffer.end_iter(), true)
                    .to_string(),
                numbers: panel_spins.iter().map(|s| s.value()).collect(),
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
                    .filter_map(|w| {
                        w.downcast_ref::<gtk::Entry>()
                            .filter(|e| !e.has_css_class("stepper-entry"))
                            .map(|s| s.text().to_string())
                    })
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
            label.set_text(&saved.as_ref().map_or_else(
                || "No saved text specification selected.".into(),
                |s| {
                    let number = |value| super::inspector::numeric_text(value, 2);
                    let matrix = s.transform.matrix().map(number).join(", ");
                    let first = s.runs.first().map_or_else(|| "none".into(), |run| {
                        format!("{} {} · {} px", run.family, run.style, number(f64::from(run.size_px)))
                    });
                    format!("Saved text: {} characters · {} runs retained · alignment {:?} · spacing {} · width {} · transform [{}] · engine {} {} · fallback {:?} · first run {}",
                        s.text.chars().count(), s.runs.len(), s.alignment,
                        number(f64::from(s.line_spacing)), number(f64::from(s.layout_width)), matrix,
                        s.engine, s.engine_version, s.fallback_hash, first)
                },
            ));
        }
        if let Some(draft) = self.text_drafts.borrow().get(&target) {
            text.buffer().set_text(&draft.text);
            for (spin, value) in spins(&panel).iter().zip(&draft.numbers) {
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
                .filter_map(|w| {
                    w.downcast_ref::<gtk::Entry>()
                        .filter(|e| !e.has_css_class("stepper-entry"))
                })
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
            let spins = spins(&panel);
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
            for e in widgets.iter().filter_map(|w| {
                w.downcast_ref::<gtk::Entry>()
                    .filter(|e| !e.has_css_class("stepper-entry"))
            }) {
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
                    for e in widgets.iter().filter_map(|w| {
                        w.downcast_ref::<gtk::Entry>()
                            .filter(|e| !e.has_css_class("stepper-entry"))
                    }) {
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
        let dialog = adw::MessageDialog::new(
            Some(&self.window),
            Some("Resolve local text draft"),
            Some(
                "Apply is unavailable: shaping, prepared saved fallback and atomic SetText commit are not connected. Discard restores the saved text/fallback; Keep Editing preserves this local draft and stays on its target.",
            ),
        );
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
pub(super) fn spins(widget: &gtk::Widget) -> Vec<stepper::CenteredStepper> {
    stepper::steppers_in(widget)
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

#[derive(Clone, Copy)]
enum ResizePreset {
    Percent(u32),
    LongEdge(u32),
}

fn crop_aspect_ratio(
    selected: u32,
    current: &visualysium_core::CanvasSpec,
    custom: f64,
) -> Option<f64> {
    match selected {
        0 => None,
        1 => Some(f64::from(current.width) / f64::from(current.height)),
        2 => Some(1.0),
        3 => Some(4.0 / 3.0),
        4 => Some(3.0 / 2.0),
        5 => Some(16.0 / 9.0),
        6 => Some(5.0 / 4.0),
        _ => Some(custom),
    }
}

/// Crisp custom 22x22 studio vector icon for Rotate Left 90°, Rotate Right 90°,
/// Flip Horizontal, and Flip Vertical.
fn orientation_icon(kind: u8) -> gtk::DrawingArea {
    let area = gtk::DrawingArea::new();
    area.set_content_width(22);
    area.set_content_height(22);
    area.set_halign(gtk::Align::Center);
    area.set_valign(gtk::Align::Center);
    area.set_draw_func(move |w, cr, width, height| {
        let fg = w.color();
        cr.set_source_rgba(
            f64::from(fg.red()),
            f64::from(fg.green()),
            f64::from(fg.blue()),
            f64::from(fg.alpha()),
        );
        let cx = f64::from(width) * 0.5;
        let cy = f64::from(height) * 0.5;
        cr.set_line_width(1.7);
        cr.set_line_cap(gtk::cairo::LineCap::Round);
        cr.set_line_join(gtk::cairo::LineJoin::Round);
        match kind {
            0 => {
                // Rotate Left 90°: bold, unmistakable 270° counter-clockwise studio arc + chevron
                let r = 6.8;
                cr.set_line_width(1.9);
                cr.arc(
                    cx,
                    cy + 0.5,
                    r,
                    -std::f64::consts::FRAC_PI_2 - 0.15,
                    std::f64::consts::PI,
                );
                let _ = cr.stroke();
                // Crisp CCW arrowhead at the top-left end of the arc
                let tip_x = cx - 2.2;
                let tip_y = cy + 0.5 - r;
                cr.move_to(tip_x + 3.8, tip_y - 2.8);
                cr.line_to(tip_x - 0.6, tip_y + 0.2);
                cr.line_to(tip_x + 3.4, tip_y + 3.4);
                let _ = cr.stroke();
            }
            1 => {
                // Rotate Right 90°: bold, unmistakable 270° clockwise studio arc + chevron
                let r = 6.8;
                cr.set_line_width(1.9);
                cr.arc_negative(cx, cy + 0.5, r, -std::f64::consts::FRAC_PI_2 + 0.15, 0.0);
                let _ = cr.stroke();
                // Crisp CW arrowhead at the top-right end of the arc
                let tip_x = cx + 2.2;
                let tip_y = cy + 0.5 - r;
                cr.move_to(tip_x - 3.8, tip_y - 2.8);
                cr.line_to(tip_x + 0.6, tip_y + 0.2);
                cr.line_to(tip_x - 3.4, tip_y + 3.4);
                let _ = cr.stroke();
            }
            2 => {
                // Flip Horizontal: dashed vertical axis + filled left triangle + outlined right triangle
                let _ = cr.save();
                cr.set_dash(&[2.2, 2.2], 0.0);
                cr.set_line_width(1.3);
                cr.move_to(cx, 2.5);
                cr.line_to(cx, f64::from(height) - 2.5);
                let _ = cr.stroke();
                let _ = cr.restore();
                // Left solid triangle
                cr.move_to(cx - 2.5, cy - 6.5);
                cr.line_to(cx - 9.0, cy + 5.5);
                cr.line_to(cx - 2.5, cy + 5.5);
                cr.close_path();
                let _ = cr.fill();
                // Right outlined triangle
                cr.move_to(cx + 2.5, cy - 6.5);
                cr.line_to(cx + 9.0, cy + 5.5);
                cr.line_to(cx + 2.5, cy + 5.5);
                cr.close_path();
                let _ = cr.stroke();
            }
            _ => {
                // Flip Vertical: dashed horizontal axis + filled top triangle + outlined bottom triangle
                let _ = cr.save();
                cr.set_dash(&[2.2, 2.2], 0.0);
                cr.set_line_width(1.3);
                cr.move_to(2.5, cy);
                cr.line_to(f64::from(width) - 2.5, cy);
                let _ = cr.stroke();
                let _ = cr.restore();
                // Top solid triangle
                cr.move_to(cx - 6.5, cy - 2.5);
                cr.line_to(cx + 5.5, cy - 9.0);
                cr.line_to(cx + 5.5, cy - 2.5);
                cr.close_path();
                let _ = cr.fill();
                // Bottom outlined triangle
                cr.move_to(cx - 6.5, cy + 2.5);
                cr.line_to(cx + 5.5, cy + 9.0);
                cr.line_to(cx + 5.5, cy + 2.5);
                cr.close_path();
                let _ = cr.stroke();
            }
        }
    });
    area
}
