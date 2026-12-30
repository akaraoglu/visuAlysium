//! Document ownership and typed edits, independent of GTK and display pixels.
use crate::view::View;
use std::{path::Path, sync::Arc};
use visualysium_core::{
    ops::{Curve, LevelChannel, OperationKind},
    *,
};
use visualysium_formats::native::{SaveCoordinator, SaveOptions};

pub struct Session {
    pub document: Document,
    pub opening: DocumentSnapshot,
    pub view: View,
    pub selected: Option<LayerId>,
    pub operation: Option<usize>,
    pub saves: SaveCoordinator,
    pub save_options: SaveOptions,
    pub warnings: Vec<String>,
    pub provenance: String,
    pub(crate) opened_file: Option<crate::worker::viewing::FileStamp>,
    /// Raster imports have an opening content baseline, but still need Save As.
    pub(crate) clean_opening: bool,
    draft: Option<TransactionId>,
    pub preview: Option<PreviewSnapshot>,
    photo_defaults: std::collections::BTreeMap<(LayerId, u32), OperationKind>,
    photo_defaults_before: Option<std::collections::BTreeMap<(LayerId, u32), OperationKind>>,
    pub photo_curve: Option<(LayerId, Operation)>,
}
impl Session {
    pub fn new(
        document: Document,
        saves: SaveCoordinator,
        save_options: SaveOptions,
        warnings: Vec<String>,
        provenance: String,
    ) -> Self {
        let opening = document.snapshot();
        let selected = opening.state.roots().first().copied();
        Self {
            document,
            opening,
            view: View::default(),
            selected,
            operation: None,
            saves,
            save_options,
            warnings,
            provenance,
            opened_file: None,
            clean_opening: false,
            draft: None,
            preview: None,
            photo_defaults: Default::default(),
            photo_defaults_before: None,
            photo_curve: None,
        }
    }
    pub fn dirty(&self) -> bool {
        let committed = if self.clean_opening && self.saves.active_path().is_none() {
            // Native project dirtiness includes retained undo/redo history.
            // Closing an import compares content and its initially empty names.
            self.document.snapshot().state_id != self.opening.state_id
                || self
                    .document
                    .capture_project()
                    .map_or(true, |capture| capture.current_page().named().len() != 0)
        } else {
            self.saves.needs_save(&self.document).unwrap_or(true)
        };
        committed
            || self
                .preview
                .as_ref()
                .is_some_and(|p| p.snapshot.state_id != self.document.snapshot().state_id)
    }
    pub fn snapshot(&self) -> DocumentSnapshot {
        self.preview
            .as_ref()
            .map_or_else(|| self.document.snapshot(), |p| p.snapshot.clone())
    }
    pub fn has_draft(&self) -> bool {
        self.draft.is_some() || self.photo_defaults_before.is_some()
    }
    pub fn apply(&mut self, edit: EditCommand) -> Result<(), CoreError> {
        self.commit()?;
        self.document.apply(self.document.revision(), edit)?;
        self.reconcile_selection();
        Ok(())
    }
    pub fn begin(&mut self, label: &str) -> Result<(), CoreError> {
        if self.draft.is_none() {
            self.draft = Some(
                self.document
                    .begin(self.document.revision(), label.into())?,
            );
        }
        Ok(())
    }
    pub fn update(&mut self, edit: EditCommand) -> Result<(), CoreError> {
        self.begin("Adjustment")?;
        match self
            .document
            .update(self.draft.expect("begun transaction"), edit)
        {
            Ok(preview) => self.preview = Some(preview),
            Err(error) => {
                if self.preview.is_none() {
                    self.cancel()?;
                }
                return Err(error);
            }
        }
        Ok(())
    }
    pub fn commit(&mut self) -> Result<(), CoreError> {
        if let Some(tx) = self.draft {
            if self
                .preview
                .as_ref()
                .is_some_and(|p| p.snapshot.state_id == self.document.snapshot().state_id)
            {
                self.document.abort(tx)?;
            } else {
                self.document.commit(tx)?;
            }
            self.draft = None;
            self.preview = None;
        }
        self.photo_defaults_before = None;
        Ok(())
    }
    pub fn cancel(&mut self) -> Result<(), CoreError> {
        if let Some(tx) = self.draft.take() {
            self.document.abort(tx)?;
        }
        if let Some(before) = self.photo_defaults_before.take() {
            self.photo_defaults = before;
        }
        self.preview = None;
        Ok(())
    }
    pub fn undo(&mut self, redo: bool) -> Result<(), CoreError> {
        self.cancel()?;
        if redo {
            self.document.redo()?;
        } else {
            self.document.undo()?;
        }
        self.reconcile_selection();
        Ok(())
    }
    pub fn reconcile_selection(&mut self) {
        let s = self.document.snapshot();
        if self.selected.is_none_or(|id| s.state.layer(id).is_err()) {
            self.selected = s.state.roots().first().copied();
        }
        if self
            .operation
            .is_some_and(|at| self.operations().is_none_or(|ops| at >= ops.len()))
        {
            self.operation = None;
        }
    }
    pub fn selected_layer(&self) -> Option<Layer> {
        self.selected
            .and_then(|id| self.snapshot().state.layer(id).ok().cloned())
    }
    pub fn operations(&self) -> Option<Vec<Operation>> {
        match self.selected_layer()?.kind {
            LayerKind::Raster { ops, .. } | LayerKind::Adjustment { ops } => Some(ops),
            _ => None,
        }
    }
    pub fn editable_target(&self) -> bool {
        self.selected
            .is_some_and(|id| !effectively_locked(&self.snapshot().state, id))
    }
    /// Bind by identity; an absent family stays local until it affects pixels.
    pub fn photo_operation(
        &self,
        family: u32,
        instance: Option<OperationId>,
    ) -> Result<(usize, Operation), CoreError> {
        let ops = self
            .operations()
            .ok_or(CoreError::InvalidParameter("photo target"))?;
        let tag = default_operation(family).tag();
        if let Some((at, op)) = ops
            .iter()
            .enumerate()
            .find(|(_, op)| op.kind.tag() == tag && instance.is_none_or(|id| id == op.id))
        {
            return Ok((at, op.clone()));
        }
        if instance.is_some() {
            return Err(CoreError::StalePreimage);
        }
        if family == 11 {
            if let Some((layer, op)) = &self.photo_curve {
                if Some(*layer) == self.selected {
                    return Ok((ops.len(), op.clone()));
                }
            }
        }
        let kind = self
            .selected
            .and_then(|layer| self.photo_defaults.get(&(layer, family)))
            .cloned()
            .unwrap_or_else(|| default_operation(family));
        Ok((ops.len(), Operation::new(kind)?))
    }
    pub fn preview_photo(
        &mut self,
        family: u32,
        instance: Option<OperationId>,
        kind: OperationKind,
    ) -> Result<(), CoreError> {
        kind.validate()?;
        let (at, mut operation) = self.photo_operation(family, instance)?;
        if operation.kind.tag() != kind.tag() {
            return Err(CoreError::StalePreimage);
        }
        let layer = self
            .selected
            .ok_or(CoreError::InvalidParameter("photo target"))?;
        // Returning an initially absent family to neutral removes the staged append.
        let existed = self
            .document
            .snapshot()
            .state
            .layer(layer)
            .ok()
            .is_some_and(|l| match &l.kind {
                LayerKind::Raster { ops, .. } | LayerKind::Adjustment { ops } => {
                    ops.iter().any(|op| op.id == operation.id)
                }
                _ => false,
            });
        if !existed && photo_neutral(&kind) {
            if self.photo_defaults_before.is_none() {
                self.photo_defaults_before = Some(self.photo_defaults.clone());
            }
            if family == 11 {
                self.photo_curve = Some((
                    layer,
                    Operation {
                        kind: kind.clone(),
                        ..operation.clone()
                    },
                ));
            }
            self.photo_defaults.insert((layer, family), kind);
            if at < self.operations().map_or(0, |ops| ops.len()) {
                self.update(EditCommand::RemoveOperation { layer, at })?;
            }
            return Ok(());
        }
        operation.kind = kind;
        self.update(EditCommand::SetOperation {
            layer,
            at,
            operation,
        })
    }
    pub fn apply_canvas(&mut self, geometry: CanvasEdit) -> Result<(), CoreError> {
        self.begin("Geometry")?;
        if let Err(error) = self.update(EditCommand::SetCanvas { geometry }) {
            self.cancel()?;
            return Err(error);
        }
        self.commit()
    }
    pub fn curve_operation(&self, at: usize, id: OperationId) -> Option<Operation> {
        self.operations()?
            .get(at)
            .filter(|op| op.id == id)
            .cloned()
            .or_else(|| {
                self.photo_curve
                    .as_ref()
                    .filter(|(layer, op)| Some(*layer) == self.selected && op.id == id)
                    .map(|(_, op)| op.clone())
            })
    }
    pub fn apply_transform(&mut self, transform: Homography) -> Result<(), CoreError> {
        let layer = self
            .selected_layer()
            .ok_or(CoreError::InvalidParameter("transform target"))?;
        if !matches!(
            layer.kind,
            LayerKind::Raster { .. } | LayerKind::Group { .. }
        ) {
            return Err(CoreError::InvalidParameter(
                "select a raster layer or group",
            ));
        }
        if !self.editable_target() {
            return Err(CoreError::InvalidParameter("locked transform target"));
        }
        if layer.transform == transform {
            return Ok(());
        }
        self.begin("Transform")?;
        if let Err(error) = self.update(EditCommand::SetLayer {
            layer: layer.id,
            patch: LayerPatch {
                transform: Some(transform),
                ..Default::default()
            },
        }) {
            self.cancel()?;
            return Err(error);
        }
        self.commit()
    }
    pub fn set_operation(&mut self, operation: Operation, preview: bool) -> Result<(), CoreError> {
        let layer = self
            .selected
            .ok_or(CoreError::InvalidParameter("select a layer"))?;
        let at = self
            .operation
            .ok_or(CoreError::InvalidParameter("select an adjustment"))?;
        let edit = EditCommand::SetOperation {
            layer,
            at,
            operation,
        };
        if preview {
            self.update(edit)
        } else {
            self.apply(edit)
        }
    }
    pub fn add_operation(&mut self, kind: OperationKind) -> Result<(), CoreError> {
        let at = self
            .operations()
            .ok_or(CoreError::InvalidParameter(
                "raster or adjustment target required",
            ))?
            .len();
        let layer = self
            .selected
            .ok_or(CoreError::InvalidParameter("select a layer"))?;
        self.apply(EditCommand::SetOperation {
            layer,
            at,
            operation: Operation::new(kind)?,
        })?;
        self.operation = Some(at);
        Ok(())
    }
    pub fn duplicate_operation(&mut self) -> Result<(), CoreError> {
        let mut operation = self
            .operation
            .and_then(|at| self.operations()?.get(at).cloned())
            .ok_or(CoreError::InvalidParameter("operation"))?;
        operation.id = OperationId::new();
        let at = self
            .operations()
            .ok_or(CoreError::InvalidParameter("operations"))?
            .len();
        self.apply(EditCommand::SetOperation {
            layer: self.selected.ok_or(CoreError::InvalidParameter("layer"))?,
            at,
            operation,
        })?;
        self.operation = Some(at);
        Ok(())
    }
    pub fn reorder_operation(&mut self, delta: isize) -> Result<(), CoreError> {
        self.commit()?;
        let mut ops = self
            .operations()
            .ok_or(CoreError::InvalidParameter("operations"))?;
        let at = self
            .operation
            .ok_or(CoreError::InvalidParameter("operation"))?;
        let to = at
            .checked_add_signed(delta)
            .filter(|to| *to < ops.len())
            .ok_or(CoreError::InvalidParameter("stack boundary"))?;
        ops.swap(at, to);
        let layer = self.selected.ok_or(CoreError::InvalidParameter("layer"))?;
        self.begin("Reorder adjustment")?;
        let result = (|| {
            // Removing first avoids publishing a preview with duplicate operation IDs.
            for at in (0..ops.len()).rev() {
                self.update(EditCommand::RemoveOperation { layer, at })?;
            }
            for (at, operation) in ops.into_iter().enumerate() {
                self.update(EditCommand::SetOperation {
                    layer,
                    at,
                    operation,
                })?;
            }
            self.commit()
        })();
        if result.is_err() {
            self.cancel()?;
        }
        result?;
        self.operation = Some(to);
        Ok(())
    }
    pub fn move_selected(&mut self, delta: isize) -> Result<(), CoreError> {
        let id = self
            .selected
            .ok_or(CoreError::InvalidParameter("select a layer"))?;
        let state = self.document.snapshot().state;
        let (parent, at) = position(&state, id).ok_or(CoreError::InvalidGraph("layer position"))?;
        let count = siblings(&state, parent).len();
        let target = at
            .checked_add_signed(delta)
            .filter(|n| *n < count)
            .ok_or(CoreError::InvalidParameter("already at layer boundary"))?;
        self.apply(EditCommand::MoveLayer {
            layer: id,
            to: LayerPosition { parent, at: target },
        })
    }
    pub fn duplicate(&mut self) -> Result<(), CoreError> {
        self.commit()?;
        let id = self
            .selected
            .ok_or(CoreError::InvalidParameter("select a layer"))?;
        let state = self.document.snapshot().state;
        if effectively_locked(&state, id) {
            return Err(CoreError::InvalidParameter("locked layer"));
        }
        let (parent, at) = position(&state, id).ok_or(CoreError::InvalidGraph("layer position"))?;
        let mut identities = std::collections::BTreeMap::new();
        fn collect(
            state: &DocumentState,
            id: LayerId,
            ids: &mut std::collections::BTreeMap<LayerId, LayerId>,
        ) -> Result<(), CoreError> {
            ids.insert(id, LayerId::new());
            let layer = state.layer(id)?;
            if let LayerKind::Group { children } = &layer.kind {
                if layer.locked && !children.is_empty() {
                    return Err(CoreError::Locked(id));
                }
                for &child in children {
                    collect(state, child, ids)?;
                }
            }
            Ok(())
        }
        collect(&state, id, &mut identities)?;
        self.begin("Duplicate layer")?;
        let mut new_id = None;
        let result = self.copy_tree(&state, id, parent, at + 1, &mut new_id, &identities);
        if let Err(e) = result {
            self.cancel()?;
            return Err(e);
        }
        if let Err(e) = self.commit() {
            self.cancel()?;
            return Err(e);
        }
        self.selected = new_id;
        Ok(())
    }
    fn copy_tree(
        &mut self,
        state: &DocumentState,
        id: LayerId,
        parent: Option<LayerId>,
        at: usize,
        first: &mut Option<LayerId>,
        identities: &std::collections::BTreeMap<LayerId, LayerId>,
    ) -> Result<(), CoreError> {
        let mut layer = state.layer(id)?.clone();
        layer.id = identities[&id];
        layer.name = format!("{} copy", layer.name);
        layer.clipped_to = layer
            .clipped_to
            .map(|id| identities.get(&id).copied().unwrap_or(id));
        if let LayerKind::Raster { ops, .. } | LayerKind::Adjustment { ops } = &mut layer.kind {
            for operation in ops {
                operation.id = OperationId::new();
            }
        }
        let children = if let LayerKind::Group { children } = &mut layer.kind {
            std::mem::take(children)
        } else {
            vec![]
        };
        let copy = layer.id;
        // Preserve locks. Core prevents inserting children into a locked group.
        // Such a duplicate is rejected atomically instead of silently unlocking.
        self.update(EditCommand::InsertLayer {
            parent,
            at,
            layer: Box::new(layer),
        })?;
        first.get_or_insert(copy);
        for (at, child) in children.into_iter().enumerate() {
            self.copy_tree(state, child, Some(copy), at, first, identities)?;
        }
        Ok(())
    }
    pub fn path(&self) -> Option<&Path> {
        self.saves.active_path()
    }
}
pub fn siblings(state: &DocumentState, parent: Option<LayerId>) -> Vec<LayerId> {
    parent
        .and_then(|id| state.layer(id).ok())
        .and_then(|l| match &l.kind {
            LayerKind::Group { children } => Some(children.clone()),
            _ => None,
        })
        .unwrap_or_else(|| state.roots().to_vec())
}
pub fn tree(state: &DocumentState) -> Vec<(LayerId, usize)> {
    fn walk(
        state: &DocumentState,
        ids: &[LayerId],
        depth: usize,
        rows: &mut Vec<(LayerId, usize)>,
    ) {
        for &id in ids {
            rows.push((id, depth));
            if let Ok(Layer {
                kind: LayerKind::Group { children },
                ..
            }) = state.layer(id)
            {
                walk(state, children, depth + 1, rows);
            }
        }
    }
    let mut rows = vec![];
    walk(state, state.roots(), 0, &mut rows);
    rows
}
pub fn position(state: &DocumentState, id: LayerId) -> Option<(Option<LayerId>, usize)> {
    if let Some(at) = state.roots().iter().position(|i| *i == id) {
        return Some((None, at));
    }
    for (candidate, _) in tree(state) {
        if let LayerKind::Group { children } = &state.layer(candidate).ok()?.kind {
            if let Some(at) = children.iter().position(|i| *i == id) {
                return Some((Some(candidate), at));
            }
        }
    }
    None
}
pub fn effectively_locked(state: &DocumentState, id: LayerId) -> bool {
    if state.layer(id).map_or(true, |l| l.locked) {
        return true;
    }
    position(state, id)
        .and_then(|(p, _)| p)
        .is_some_and(|p| effectively_locked(state, p))
}
pub fn blank(width: u32, height: u32) -> Result<Session, CoreError> {
    let blobs = Arc::new(MemoryBlobStore::default());
    let sources = Arc::new(SourceStore::new(vec![], blobs)?);
    let layer = Layer {
        id: LayerId::new(),
        name: "Adjustments".into(),
        visible: true,
        locked: false,
        opacity: 1.,
        blend: BlendMode::Normal,
        transform: Homography::default(),
        mask: None,
        clipped_to: None,
        kind: LayerKind::Adjustment { ops: vec![] },
    };
    let initial = DocumentState::new(
        CanvasSpec::new(width, height)?,
        vec![layer.id],
        vec![layer],
        None,
        ProfileSet::default(),
        Metadata::default(),
        &sources,
    )?;
    Ok(Session::new(
        Document::new(initial, sources, HistoryLimits::default())?,
        SaveCoordinator::default(),
        SaveOptions::default(),
        vec![],
        "New transparent canvas · linear Rec.2020".into(),
    ))
}

pub const ADJUSTMENTS: &[&str] = &[
    "Exposure",
    "Brightness",
    "Contrast",
    "Gamma",
    "RGB gains",
    "Levels",
    "Shadows / Highlights",
    "Black / White points",
    "Temperature / Tint",
    "Hue / Saturation",
    "Vibrance",
    "Curves",
    "Sharpen",
    "Gaussian blur",
    "Denoise",
    "Vignette",
];
/// Presentation names share the existing picker vocabulary, including saved kinds.
pub fn operation_label(kind: &OperationKind) -> &'static str {
    match kind {
        OperationKind::Exposure { .. } => ADJUSTMENTS[0],
        OperationKind::Brightness { .. } => ADJUSTMENTS[1],
        OperationKind::Contrast { .. } => ADJUSTMENTS[2],
        OperationKind::Gamma { .. } => ADJUSTMENTS[3],
        OperationKind::RgbGain { .. } => ADJUSTMENTS[4],
        OperationKind::Levels { .. } => ADJUSTMENTS[5],
        OperationKind::ShadowHighlight { .. } => ADJUSTMENTS[6],
        OperationKind::BlackWhite { .. } => ADJUSTMENTS[7],
        OperationKind::TemperatureTint { .. } => ADJUSTMENTS[8],
        OperationKind::HueSaturation { .. } => ADJUSTMENTS[9],
        OperationKind::Vibrance { .. } => ADJUSTMENTS[10],
        OperationKind::Curves { .. } => ADJUSTMENTS[11],
        OperationKind::Unsharp { .. } => ADJUSTMENTS[12],
        OperationKind::GaussianBlur { .. } => ADJUSTMENTS[13],
        OperationKind::BilateralDenoise { .. } => ADJUSTMENTS[14],
        OperationKind::Vignette { .. } => ADJUSTMENTS[15],
        OperationKind::CubeLut { .. } => "3D .cube LUT",
        OperationKind::Resample { .. } => "Resample",
    }
}
pub fn default_operation(index: u32) -> OperationKind {
    match index {
        1 => OperationKind::Brightness { amount: 0. },
        2 => OperationKind::Contrast { gain: 1. },
        3 => OperationKind::Gamma { gamma: 1. },
        4 => OperationKind::RgbGain { gains: [1.; 3] },
        5 => OperationKind::Levels {
            channels: std::array::from_fn(|_| LevelChannel::default()),
        },
        6 => OperationKind::ShadowHighlight {
            shadow_ev: 0.,
            highlight_ev: 0.,
        },
        7 => OperationKind::BlackWhite {
            black: 0.,
            white: 1.,
        },
        8 => OperationKind::TemperatureTint {
            kelvin: 6504.,
            tint: 0.,
            baseline_kelvin: 6504.,
            baseline_tint: 0.,
        },
        9 => OperationKind::HueSaturation {
            degrees: 0.,
            saturation: 1.,
        },
        10 => OperationKind::Vibrance { amount: 0. },
        11 => OperationKind::Curves {
            scopes: Box::new(std::array::from_fn(|_| {
                std::array::from_fn(|_| Curve::default())
            })),
        },
        12 => OperationKind::Unsharp {
            amount: 0.,
            sigma_px: 1.,
            threshold: 0.,
        },
        13 => OperationKind::GaussianBlur { sigma_px: 0. },
        14 => OperationKind::BilateralDenoise {
            spatial_px: 2.,
            range: 0.1,
            strength: 0.,
        },
        15 => OperationKind::Vignette {
            center: [0.5; 2],
            radii: [1.; 2],
            softness: 0.5,
            ev: 0.,
        },
        _ => OperationKind::Exposure { ev: 0. },
    }
}
pub fn photo_neutral(kind: &OperationKind) -> bool {
    match kind {
        OperationKind::Unsharp { amount, .. } => *amount == 0.,
        OperationKind::BilateralDenoise { strength, .. } => *strength == 0.,
        OperationKind::Vignette { ev, .. } => *ev == 0.,
        OperationKind::Curves { scopes } => scopes
            .iter()
            .flatten()
            .all(|curve| curve.nodes.as_slice() == [[0., 0.], [1., 1.]]),
        _ => reset_operation(kind).is_some_and(|neutral| {
            parameters(kind)
                .iter()
                .zip(parameters(&neutral))
                .all(|(a, b)| a.value == b.value)
        }),
    }
}
#[derive(Clone)]
pub struct Parameter {
    pub label: String,
    pub value: f64,
    pub low: f64,
    pub high: f64,
    pub step: f64,
}
pub fn parameters(kind: &OperationKind) -> Vec<Parameter> {
    let p = |label: &str, value: f32, low: f64, high: f64| Parameter {
        label: label.into(),
        value: f64::from(value),
        low,
        high,
        step: 0.01,
    };
    let mut params = match kind {
        OperationKind::Exposure { ev } => vec![p("Exposure (EV)", *ev, -20., 20.)],
        OperationKind::Brightness { amount } => vec![p("Brightness", *amount, -1., 1.)],
        OperationKind::Contrast { gain } => vec![p("Contrast", *gain, 0., 4.)],
        OperationKind::Gamma { gamma } => vec![p("Gamma", *gamma, 0.05, 10.)],
        OperationKind::RgbGain { gains } => ["Red gain", "Green gain", "Blue gain"]
            .iter()
            .zip(gains)
            .map(|(label, v)| p(label, *v, 0., 16.))
            .collect(),
        OperationKind::Levels { channels } => ["Master", "Red", "Green", "Blue"]
            .iter()
            .zip(channels)
            .flat_map(|(name, c)| {
                [
                    p(&format!("{name} input black"), c.input_black, -4., 4.),
                    p(&format!("{name} input white"), c.input_white, -4., 4.),
                    p(&format!("{name} gamma"), c.gamma, 0.05, 10.),
                    p(&format!("{name} output black"), c.output_black, -4., 4.),
                    p(&format!("{name} output white"), c.output_white, -4., 4.),
                ]
            })
            .collect(),
        OperationKind::ShadowHighlight {
            shadow_ev,
            highlight_ev,
        } => vec![
            p("Shadows (EV)", *shadow_ev, -2., 2.),
            p("Highlights (EV)", *highlight_ev, -2., 2.),
        ],
        OperationKind::BlackWhite { black, white } => vec![
            p("Black (linear)", *black, -16., 16.),
            p("White (linear)", *white, -16., 16.),
        ],
        OperationKind::TemperatureTint { kelvin, tint, .. } => vec![
            p("Temperature (K)", *kelvin, 2000., 25000.),
            p("Tint (Δuv)", *tint, -0.1, 0.1),
        ],
        OperationKind::HueSaturation {
            degrees,
            saturation,
        } => vec![
            p("Hue (degrees)", *degrees, -180., 180.),
            p("Saturation", *saturation, 0., 4.),
        ],
        OperationKind::Vibrance { amount } => vec![p("Vibrance", *amount, -1., 1.)],
        OperationKind::Unsharp {
            amount,
            sigma_px,
            threshold,
        } => vec![
            p("Sharpen amount", *amount, 0., 5.),
            p("Sharpen radius σ (px)", *sigma_px, 0.1, 32.),
            p("Sharpen threshold", *threshold, 0., 1.),
        ],
        OperationKind::GaussianBlur { sigma_px } => {
            vec![p("Blur σ (px) · affects alpha", *sigma_px, 0., 128.)]
        }
        OperationKind::BilateralDenoise {
            spatial_px,
            range,
            strength,
        } => vec![
            p("Denoise spatial σ (px)", *spatial_px, 0.1, 16.),
            p("Denoise range σ", *range, 0.0001, 4.),
            p("Denoise strength", *strength, 0., 1.),
        ],
        OperationKind::Vignette {
            center,
            radii,
            softness,
            ev,
        } => vec![
            p("Center x", center[0], 0., 1.),
            p("Center y", center[1], 0., 1.),
            p("Radius x", radii[0], 0.0001, 2.),
            p("Radius y", radii[1], 0.0001, 2.),
            p("Softness", *softness, 0.001, 1.),
            p("Vignette (EV)", *ev, -8., 8.),
        ],
        _ => vec![],
    };
    for p in &mut params {
        p.step = if p.label.contains("Temperature") {
            10.
        } else if p.label.contains("Hue") {
            1.
        } else if p.label.contains("spatial")
            || p.label.contains("radius σ")
            || p.label.contains("Blur σ")
        {
            0.1
        } else if p.label.contains("Tint")
            || p.label.contains("threshold")
            || p.label.contains("range σ")
            || p.label.contains("black")
            || p.label.contains("white")
            || p.label.contains("Black")
            || p.label.contains("White")
            || p.label.contains("Center")
        {
            0.001
        } else {
            0.01
        };
    }
    params
}
/// Slider bounds preserve joint input ordering; typed bounds remain unchanged.
pub(crate) fn slider_range(kind: &OperationKind, index: usize) -> (f64, f64) {
    let p = &parameters(kind)[index];
    let pair = match kind {
        OperationKind::BlackWhite { black, white } => Some((*black, *white, index == 0)),
        OperationKind::Levels { channels } if index % 5 < 2 => {
            let c = &channels[index / 5];
            Some((c.input_black, c.input_white, index.is_multiple_of(5)))
        }
        _ => None,
    };
    let Some((black, white, editing_black)) = pair else {
        return (p.low, p.high);
    };
    if editing_black {
        let mut upper = white - 1e-5f32;
        // Subtraction rounded to f32 can leave less than the required gap.
        while white - upper < 1e-5f32 {
            upper = upper.next_down();
        }
        (p.low, f64::from(upper).min(p.high))
    } else {
        let mut lower = black + 1e-5f32;
        while lower - black < 1e-5f32 {
            lower = lower.next_up();
        }
        (f64::from(lower).max(p.low), p.high)
    }
}
pub fn set_parameter(kind: &mut OperationKind, index: usize, value: f32) -> Result<(), CoreError> {
    match kind {
        OperationKind::Exposure { ev } => *ev = value,
        OperationKind::Brightness { amount } => *amount = value,
        OperationKind::Contrast { gain } => *gain = value,
        OperationKind::Gamma { gamma } => *gamma = value,
        OperationKind::RgbGain { gains } => {
            *gains
                .get_mut(index)
                .ok_or(CoreError::InvalidParameter("gain index"))? = value
        }
        OperationKind::Levels { channels } => {
            let c = channels
                .get_mut(index / 5)
                .ok_or(CoreError::InvalidParameter("levels channel"))?;
            match index % 5 {
                0 => c.input_black = value,
                1 => c.input_white = value,
                2 => c.gamma = value,
                3 => c.output_black = value,
                _ => c.output_white = value,
            }
        }
        OperationKind::ShadowHighlight {
            shadow_ev,
            highlight_ev,
        } => *if index == 0 { shadow_ev } else { highlight_ev } = value,
        OperationKind::BlackWhite { black, white } => {
            *if index == 0 { black } else { white } = value
        }
        OperationKind::TemperatureTint { kelvin, tint, .. } => {
            *if index == 0 { kelvin } else { tint } = value
        }
        OperationKind::HueSaturation {
            degrees,
            saturation,
        } => *if index == 0 { degrees } else { saturation } = value,
        OperationKind::Vibrance { amount } => *amount = value,
        OperationKind::GaussianBlur { sigma_px } => *sigma_px = value,
        OperationKind::Unsharp {
            amount,
            sigma_px,
            threshold,
        } => {
            *match index {
                0 => amount,
                1 => sigma_px,
                _ => threshold,
            } = value
        }
        OperationKind::BilateralDenoise {
            spatial_px,
            range,
            strength,
        } => {
            *match index {
                0 => spatial_px,
                1 => range,
                _ => strength,
            } = value
        }
        OperationKind::Vignette {
            center,
            radii,
            softness,
            ev,
        } => {
            *match index {
                0 => &mut center[0],
                1 => &mut center[1],
                2 => &mut radii[0],
                3 => &mut radii[1],
                4 => softness,
                _ => ev,
            } = value
        }
        _ => return Err(CoreError::InvalidParameter("parameter editor unavailable")),
    }
    kind.validate()
}
pub fn reset_operation(kind: &OperationKind) -> Option<OperationKind> {
    Some(default_operation(match kind {
        OperationKind::Exposure { .. } => 0,
        OperationKind::Brightness { .. } => 1,
        OperationKind::Contrast { .. } => 2,
        OperationKind::Gamma { .. } => 3,
        OperationKind::RgbGain { .. } => 4,
        OperationKind::Levels { .. } => 5,
        OperationKind::ShadowHighlight { .. } => 6,
        OperationKind::BlackWhite { .. } => 7,
        OperationKind::TemperatureTint {
            baseline_kelvin,
            baseline_tint,
            ..
        } => {
            return Some(OperationKind::TemperatureTint {
                kelvin: *baseline_kelvin,
                tint: *baseline_tint,
                baseline_kelvin: *baseline_kelvin,
                baseline_tint: *baseline_tint,
            });
        }
        OperationKind::HueSaturation { .. } => 9,
        OperationKind::Vibrance { .. } => 10,
        OperationKind::Curves { .. } => 11,
        OperationKind::Unsharp { .. } => 12,
        OperationKind::GaussianBlur { .. } => 13,
        OperationKind::BilateralDenoise { .. } => 14,
        OperationKind::Vignette { .. } => 15,
        _ => return None,
    }))
}
pub const BLENDS: &[(BlendMode, &str)] = &[
    (BlendMode::Normal, "Normal"),
    (BlendMode::Multiply, "Multiply"),
    (BlendMode::Screen, "Screen"),
    (BlendMode::Overlay, "Overlay"),
    (BlendMode::HardLight, "Hard light"),
    (BlendMode::SoftLight, "Soft light"),
    (BlendMode::Darken, "Darken"),
    (BlendMode::Lighten, "Lighten"),
    (BlendMode::ColourDodge, "Colour dodge"),
    (BlendMode::ColourBurn, "Colour burn"),
    (BlendMode::Difference, "Difference"),
    (BlendMode::Exclusion, "Exclusion"),
    (BlendMode::Hue, "Hue"),
    (BlendMode::Saturation, "Saturation"),
    (BlendMode::Colour, "Colour"),
    (BlendMode::Luminosity, "Luminosity"),
];

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn imported_content_baseline_drafts_undo_redo_and_native_necessity_are_distinct() {
        let mut s = blank(32, 24).unwrap();
        assert!(
            s.dirty(),
            "new and recovered sessions still require native saving"
        );
        s.clean_opening = true;
        let opening = s.snapshot();
        assert!(!s.dirty());
        assert!(
            s.saves.needs_save(&s.document).unwrap(),
            "import still needs Save As"
        );
        for (family, parameter, value) in [(12, 1, 7.), (14, 0, 7.), (15, 4, 0.25)] {
            let (_, mut op) = s.photo_operation(family, None).unwrap();
            set_parameter(&mut op.kind, parameter, value).unwrap();
            s.preview_photo(family, None, op.kind).unwrap();
            assert!(s.has_draft());
            assert!(!s.dirty(), "neutral auxiliary defaults are UI drafts");
            s.cancel().unwrap();
        }
        s.begin("Neutral transform handles").unwrap();
        assert!(!s.dirty());
        s.cancel().unwrap();
        s.preview_photo(0, None, OperationKind::Exposure { ev: 1. })
            .unwrap();
        assert!(s.dirty(), "changed active content prompts before commit");
        s.cancel().unwrap();
        assert!(!s.dirty());
        s.preview_photo(0, None, OperationKind::Exposure { ev: 1. })
            .unwrap();
        s.commit().unwrap();
        assert!(s.dirty());
        s.undo(false).unwrap();
        assert!(!s.dirty());
        assert_eq!(s.snapshot().state_id, opening.state_id);
        s.undo(true).unwrap();
        assert!(s.dirty());
        s.undo(false).unwrap();
        let name = s
            .document
            .name_snapshot(s.document.revision(), "Opening copy".into())
            .unwrap();
        assert!(s.dirty(), "named snapshots are project edits");
        s.document.remove_snapshot(name).unwrap();
        assert!(!s.dirty());
        s.view.zoom_at(4., [100., 100.], [32, 24], [800., 600.], 1);
        s.view.pan_by([10000., -10000.]);
        s.view.reconcile([32, 24], [800., 600.], 1);
        assert!(!s.dirty());
        assert_eq!(s.snapshot().revision, s.document.revision());
    }
    #[test]
    fn direct_photo_virtual_neutral_cancel_and_one_gesture_undo() {
        let mut s = blank(32, 24).unwrap();
        let initial = s.document.snapshot().state_id;
        let revision = s.document.revision();
        for family in 0..16 {
            let (_, op) = s.photo_operation(family, None).unwrap();
            s.preview_photo(family, None, op.kind).unwrap();
            s.commit().unwrap();
        }
        assert!(s.operations().unwrap().is_empty());
        assert_eq!(s.document.revision(), revision);
        for ev in [1., 2., 3.] {
            s.preview_photo(0, None, OperationKind::Exposure { ev })
                .unwrap();
        }
        assert_eq!(s.document.revision(), revision);
        assert_eq!(s.operations().unwrap().len(), 1);
        s.cancel().unwrap();
        assert!(s.operations().unwrap().is_empty());
        s.preview_photo(0, None, OperationKind::Exposure { ev: 2. })
            .unwrap();
        s.preview_photo(0, None, OperationKind::Exposure { ev: 0. })
            .unwrap();
        s.commit().unwrap();
        assert_eq!(s.document.revision(), revision);
        s.preview_photo(0, None, OperationKind::Exposure { ev: 2. })
            .unwrap();
        s.commit().unwrap();
        let committed = s.document.snapshot().state_id;
        let id = s.operations().unwrap()[0].id;
        let revision = s.document.revision();
        s.preview_photo(0, Some(id), OperationKind::Exposure { ev: 4. })
            .unwrap();
        s.preview_photo(0, Some(id), OperationKind::Exposure { ev: 2. })
            .unwrap();
        s.commit().unwrap();
        assert_eq!(s.document.revision(), revision);
        s.undo(false).unwrap();
        assert_eq!(s.document.snapshot().state_id, initial);
        s.undo(true).unwrap();
        assert_eq!(s.document.snapshot().state_id, committed);
    }
    #[test]
    fn neutral_auxiliary_cancel_restores_defaults_without_core_history() {
        for (family, auxiliary, value, primary) in
            [(12, 1, 7., 0), (14, 0, 7., 2), (15, 4, 0.25, 5)]
        {
            let mut s = blank(32, 24).unwrap();
            let before = s.document.snapshot();
            let (_, original) = s.photo_operation(family, None).unwrap();
            let mut changed = original.kind.clone();
            set_parameter(&mut changed, auxiliary, value).unwrap();
            s.preview_photo(family, None, changed.clone()).unwrap();
            assert!(s.has_draft(), "neutral local changes are cancellable");
            assert_eq!(s.document.revision(), before.revision);
            s.cancel().unwrap();
            assert!(!s.has_draft());
            let (_, mut op) = s.photo_operation(family, None).unwrap();
            assert_eq!(
                parameters(&op.kind)
                    .iter()
                    .map(|p| p.value)
                    .collect::<Vec<_>>(),
                parameters(&original.kind)
                    .iter()
                    .map(|p| p.value)
                    .collect::<Vec<_>>()
            );
            set_parameter(&mut op.kind, primary, 1.).unwrap();
            s.preview_photo(family, None, op.kind).unwrap();
            s.commit().unwrap();
            assert_eq!(
                parameters(&s.operations().unwrap()[0].kind)[auxiliary].value,
                parameters(&original.kind)[auxiliary].value
            );
            s.undo(false).unwrap();
            assert_eq!(s.snapshot().state_id, before.state_id);
            // A completed neutral setting becomes the next gesture's preimage.
            s.preview_photo(family, None, changed.clone()).unwrap();
            s.commit().unwrap();
            assert!(!s.has_draft());
            let mut next = changed.clone();
            set_parameter(&mut next, auxiliary, value / 2.).unwrap();
            s.preview_photo(family, None, next).unwrap();
            s.cancel().unwrap();
            assert_eq!(
                parameters(&s.photo_operation(family, None).unwrap().1.kind)
                    .iter()
                    .map(|p| p.value)
                    .collect::<Vec<_>>(),
                parameters(&changed)
                    .iter()
                    .map(|p| p.value)
                    .collect::<Vec<_>>()
            );
            assert!(s.operations().unwrap().is_empty());
        }
    }
    #[test]
    fn direct_photo_preserves_duplicate_identity_order_bypass_and_auxiliary_defaults() {
        let mut s = blank(32, 24).unwrap();
        s.add_operation(OperationKind::Exposure { ev: 12.345678 })
            .unwrap();
        s.add_operation(default_operation(2)).unwrap();
        s.add_operation(OperationKind::Exposure { ev: -6.125 })
            .unwrap();
        let mut op = s.operations().unwrap()[2].clone();
        op.enabled = false;
        s.set_operation(op, false).unwrap();
        let before = s.operations().unwrap();
        s.preview_photo(0, Some(before[2].id), OperationKind::Exposure { ev: -7. })
            .unwrap();
        s.commit().unwrap();
        let after = s.operations().unwrap();
        assert_eq!(
            before.iter().map(|op| op.id).collect::<Vec<_>>(),
            after.iter().map(|op| op.id).collect::<Vec<_>>()
        );
        assert!(!after[2].enabled);
        assert_eq!(
            parameters(&after[0].kind)[0].value,
            parameters(&before[0].kind)[0].value
        );
        let revision = s.document.revision();
        s.preview_photo(
            12,
            None,
            OperationKind::Unsharp {
                amount: 0.,
                sigma_px: 7.,
                threshold: 0.2,
            },
        )
        .unwrap();
        s.commit().unwrap();
        assert_eq!(s.document.revision(), revision);
        let (_, mut op) = s.photo_operation(12, None).unwrap();
        assert_eq!(parameters(&op.kind)[1].value, 7.);
        set_parameter(&mut op.kind, 0, 1.).unwrap();
        s.preview_photo(12, None, op.kind).unwrap();
        s.commit().unwrap();
        assert_eq!(parameters(&s.operations().unwrap()[3].kind)[1].value, 7.);
    }
    #[test]
    fn virtual_curves_keep_identity_and_cancel_without_insertion() {
        let mut s = blank(20, 20).unwrap();
        let (at, op) = s.photo_operation(11, None).unwrap();
        s.photo_curve = Some((s.selected.unwrap(), op.clone()));
        assert_eq!(s.curve_operation(at, op.id).unwrap().id, op.id);
        let revision = s.document.revision();
        let mut changed = op.kind.clone();
        if let OperationKind::Curves { scopes } = &mut changed {
            scopes[0][0].nodes.insert(1, [0.5, 0.75]);
        }
        s.preview_photo(11, None, changed.clone()).unwrap();
        assert_eq!(s.operations().unwrap()[0].id, op.id);
        s.preview_photo(11, None, op.kind).unwrap();
        s.commit().unwrap();
        assert_eq!(s.document.revision(), revision);
        assert!(s.operations().unwrap().is_empty());
        s.preview_photo(11, None, changed).unwrap();
        s.cancel().unwrap();
        assert_eq!(s.document.revision(), revision);
        assert!(s.operations().unwrap().is_empty());
    }
    #[test]
    fn resize_transform_invalid_noop_cancel_and_reference_are_atomic() {
        let mut s = blank(32, 24).unwrap();
        assert!(s.apply_transform(Homography::default()).is_err());
        let group = Layer {
            id: LayerId::new(),
            name: "Geometry target".into(),
            visible: true,
            locked: false,
            opacity: 1.,
            blend: BlendMode::Normal,
            transform: Homography::default(),
            mask: None,
            clipped_to: None,
            kind: LayerKind::Group { children: vec![] },
        };
        let id = group.id;
        s.apply(EditCommand::InsertLayer {
            parent: None,
            at: 0,
            layer: Box::new(group),
        })
        .unwrap();
        s.selected = Some(id);
        let before = s.document.snapshot();
        let canvas = before.state.canvas().clone();
        s.apply_canvas(CanvasEdit::Resize {
            canvas: canvas.clone(),
        })
        .unwrap();
        s.apply_canvas(CanvasEdit::Rotate { quarter_turns: 0 })
            .unwrap();
        s.apply_transform(Homography::default()).unwrap();
        assert_eq!(s.document.revision(), before.revision);
        let mut resized = canvas.clone();
        resized.width = 64;
        resized.height = 12;
        s.apply_canvas(CanvasEdit::Resize { canvas: resized })
            .unwrap();
        let snapshot = s.snapshot();
        assert_eq!(
            [
                snapshot.state.canvas().width,
                snapshot.state.canvas().height
            ],
            [64, 12]
        );
        assert_eq!(
            s.selected_layer().unwrap().transform.matrix(),
            &[2., 0., 0., 0., 0.5, 0., 0., 0., 1.]
        );
        s.undo(false).unwrap();
        assert_eq!(s.document.snapshot().state_id, before.state_id);
        let revision = s.document.revision();
        let mut invalid = canvas;
        invalid.width = 0;
        assert!(s
            .apply_canvas(CanvasEdit::Resize { canvas: invalid })
            .is_err());
        assert_eq!(s.document.revision(), revision);
        s.update(EditCommand::SetCanvas {
            geometry: CanvasEdit::Rotate { quarter_turns: 1 },
        })
        .unwrap();
        s.cancel().unwrap();
        assert_eq!(s.document.snapshot().state_id, before.state_id);
        let transform = Homography::new([1., 0., 3., 0., 1., 4., 0., 0., 1.]).unwrap();
        s.apply_transform(transform).unwrap();
        assert_eq!(s.selected_layer().unwrap().transform, transform);
        s.undo(false).unwrap();
        assert_eq!(s.document.snapshot().state_id, before.state_id);
        s.apply(EditCommand::SetLayer {
            layer: s.selected.unwrap(),
            patch: LayerPatch {
                locked: Some(true),
                ..Default::default()
            },
        })
        .unwrap();
        let revision = s.document.revision();
        assert!(s.apply_transform(transform).is_err());
        assert_eq!(s.document.revision(), revision);
    }
    #[test]
    fn view_and_cancel_do_not_edit_but_gesture_commits_once() {
        let mut s = blank(32, 24).unwrap();
        let initial = s.document.revision();
        s.view.pan_by([10., 20.]);
        s.view.fit();
        assert_eq!(s.document.revision(), initial);
        s.add_operation(default_operation(0)).unwrap();
        let revision = s.document.revision();
        for ev in [1., 2., 3.] {
            let mut op = s.operations().unwrap()[0].clone();
            op.kind = OperationKind::Exposure { ev };
            s.set_operation(op, true).unwrap();
        }
        assert_eq!(s.document.revision(), revision);
        s.cancel().unwrap();
        assert_eq!(s.document.revision(), revision);
        assert!(matches!(
            s.operations().unwrap()[0].kind,
            OperationKind::Exposure { ev: 0. }
        ));
        let mut op = s.operations().unwrap()[0].clone();
        op.kind = OperationKind::Exposure { ev: 2. };
        s.set_operation(op, true).unwrap();
        s.commit().unwrap();
        s.undo(false).unwrap();
        assert!(matches!(
            s.operations().unwrap()[0].kind,
            OperationKind::Exposure { ev: 0. }
        ));
        s.undo(true).unwrap();
        assert!(matches!(
            s.operations().unwrap()[0].kind,
            OperationKind::Exposure { ev: 2. }
        ));
    }
    #[test]
    fn coupled_slider_endpoints_validate_at_core_precision() {
        for family in [5, 7] {
            for (black, white) in [(-3.9, -3.8), (-0.001, 0.), (0., 1.), (3.8, 3.9)] {
                let mut kind = default_operation(family);
                match &mut kind {
                    OperationKind::BlackWhite { black: b, white: w } => {
                        *b = black;
                        *w = white;
                    }
                    OperationKind::Levels { channels } => {
                        for c in channels {
                            c.input_black = black;
                            c.input_white = white;
                        }
                    }
                    _ => unreachable!(),
                }
                for (at, p) in parameters(&kind).iter().enumerate() {
                    let (lo, hi) = slider_range(&kind, at);
                    assert!(lo <= p.value && p.value <= hi);
                    for value in [lo, hi] {
                        let mut candidate = kind.clone();
                        set_parameter(&mut candidate, at, value as f32).unwrap();
                    }
                }
                let mut rejected = kind.clone();
                assert!(set_parameter(&mut rejected, 0, white).is_err());
            }
        }
    }
    #[test]
    fn all_parameter_ranges_reach_core_limits() {
        for i in 0..ADJUSTMENTS.len() as u32 {
            let kind = default_operation(i);
            for (at, p) in parameters(&kind).iter().enumerate() {
                // Levels' black/white ordering is a joint constraint.
                if (i == 5 && at % 5 < 2) || i == 7 {
                    continue;
                }
                for v in [p.low, p.high] {
                    let mut candidate = kind.clone();
                    set_parameter(&mut candidate, at, v as f32).unwrap();
                }
            }
        }
    }
    #[test]
    fn stack_reorder_duplicate_and_undo_preserve_stored_values() {
        let mut s = blank(20, 20).unwrap();
        s.add_operation(default_operation(0)).unwrap();
        let first = s.operations().unwrap()[0].id;
        s.add_operation(default_operation(6)).unwrap();
        let mut op = s.operations().unwrap()[1].clone();
        op.enabled = false;
        s.set_operation(op, false).unwrap();
        s.reorder_operation(-1).unwrap();
        assert_eq!(s.operations().unwrap()[1].id, first);
        assert!(!s.operations().unwrap()[0].enabled);
        s.undo(false).unwrap();
        assert_eq!(s.operations().unwrap()[0].id, first);
        s.undo(true).unwrap();
        s.operation = Some(0);
        s.duplicate_operation().unwrap();
        let ops = s.operations().unwrap();
        assert!(!ops[2].enabled);
        assert_ne!(ops[0].id, ops[2].id);
    }
    #[test]
    fn all_twelve_curve_channels_round_trip_through_core_and_undo() {
        let mut s = blank(20, 20).unwrap();
        s.add_operation(default_operation(11)).unwrap();
        let mut op = s.operations().unwrap()[0].clone();
        let OperationKind::Curves { scopes } = &mut op.kind else {
            panic!("curves");
        };
        for (i, curve) in scopes.iter_mut().flatten().enumerate() {
            curve.nodes.insert(1, [0.5, i as f32 / 12.]);
        }
        s.set_operation(op, false).unwrap();
        let OperationKind::Curves { scopes } = s.operations().unwrap()[0].kind.clone() else {
            panic!("curves");
        };
        for (i, curve) in scopes.iter().flatten().enumerate() {
            assert_eq!(curve.nodes[1], [0.5, i as f32 / 12.]);
        }
        s.undo(false).unwrap();
        let OperationKind::Curves { scopes } = s.operations().unwrap()[0].kind.clone() else {
            panic!("curves");
        };
        assert!(scopes.iter().flatten().all(|c| c.nodes.len() == 2));
    }
    #[test]
    fn locked_edit_is_rejected_without_history_change() {
        let mut s = blank(20, 20).unwrap();
        let layer = s.selected.unwrap();
        s.apply(EditCommand::SetLayer {
            layer,
            patch: LayerPatch {
                locked: Some(true),
                ..Default::default()
            },
        })
        .unwrap();
        let stamp = s.document.revision();
        assert!(!s.editable_target());
        assert!(s.add_operation(default_operation(0)).is_err());
        assert_eq!(s.document.revision(), stamp);
    }
    #[test]
    fn duplicate_regenerates_operation_ids_and_preserves_group_children() {
        let mut s = blank(20, 20).unwrap();
        s.add_operation(default_operation(0)).unwrap();
        let original = s.selected.unwrap();
        let op = s.operations().unwrap()[0].id;
        let mut preview = s.operations().unwrap()[0].clone();
        preview.kind = OperationKind::Exposure { ev: 1.5 };
        s.set_operation(preview, true).unwrap();
        s.duplicate().unwrap();
        assert!(matches!(
            s.operations().unwrap()[0].kind,
            OperationKind::Exposure { ev: 1.5 }
        ));
        assert_ne!(s.selected, Some(original));
        assert_ne!(s.operations().unwrap()[0].id, op);
        let group = Layer {
            id: LayerId::new(),
            name: "Group".into(),
            visible: true,
            locked: false,
            opacity: 0.7,
            blend: BlendMode::Normal,
            transform: Homography::default(),
            mask: None,
            clipped_to: None,
            kind: LayerKind::Group { children: vec![] },
        };
        let group_id = group.id;
        s.apply(EditCommand::InsertLayer {
            parent: None,
            at: 0,
            layer: Box::new(group),
        })
        .unwrap();
        s.selected = Some(original);
        s.apply(EditCommand::MoveLayer {
            layer: original,
            to: LayerPosition {
                parent: Some(group_id),
                at: 0,
            },
        })
        .unwrap();
        s.selected = Some(group_id);
        s.duplicate().unwrap();
        let copy = s.selected_layer().unwrap();
        assert_eq!(copy.opacity, 0.7);
        let LayerKind::Group { children } = copy.kind else {
            panic!("group lost")
        };
        assert_eq!(children.len(), 1);
        assert_ne!(children[0], original);
        s.undo(false).unwrap();
        assert!(s.snapshot().state.layer(copy.id).is_err());
        assert!(s.snapshot().state.layer(original).is_ok());
    }
}
