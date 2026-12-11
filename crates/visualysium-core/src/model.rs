use crate::ops::OperationKind;
use crate::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Homography([f64; 9]);
impl Default for Homography {
    fn default() -> Self {
        Self([1., 0., 0., 0., 1., 0., 0., 0., 1.])
    }
}
impl Homography {
    pub fn new(matrix: [f64; 9]) -> Result<Self, CoreError> {
        let h = Self(matrix);
        h.validate()?;
        Ok(h)
    }
    pub fn matrix(&self) -> &[f64; 9] {
        &self.0
    }
    pub(crate) fn compose(self, right: Self) -> Result<Self, CoreError> {
        let mut matrix = [0.; 9];
        for row in 0..3 {
            for col in 0..3 {
                matrix[row * 3 + col] = (0..3)
                    .map(|k| self.0[row * 3 + k] * right.0[k * 3 + col])
                    .sum();
            }
        }
        Self::new(matrix)
    }
    pub fn validate(&self) -> Result<(), CoreError> {
        let m = self.0;
        let det = m[0] * (m[4] * m[8] - m[5] * m[7]) - m[1] * (m[3] * m[8] - m[5] * m[6])
            + m[2] * (m[3] * m[7] - m[4] * m[6]);
        if m.iter().any(|v| !v.is_finite() || v.abs() > 1e7) || det.abs() < 1e-10 {
            return Err(CoreError::InvalidParameter("homography"));
        }
        let adj = [
            m[4] * m[8] - m[5] * m[7],
            m[2] * m[7] - m[1] * m[8],
            m[1] * m[5] - m[2] * m[4],
            m[5] * m[6] - m[3] * m[8],
            m[0] * m[8] - m[2] * m[6],
            m[2] * m[3] - m[0] * m[5],
            m[3] * m[7] - m[4] * m[6],
            m[1] * m[6] - m[0] * m[7],
            m[0] * m[4] - m[1] * m[3],
        ];
        let norm = m
            .chunks_exact(3)
            .map(|r| r.iter().map(|v| v.abs()).sum::<f64>())
            .fold(0., f64::max);
        let inverse = adj
            .chunks_exact(3)
            .map(|r| r.iter().map(|v| v.abs() / det.abs()).sum::<f64>())
            .fold(0., f64::max);
        if norm * inverse > 1e10 {
            return Err(CoreError::InvalidParameter("homography condition"));
        }
        Ok(())
    }
    pub fn validate_bounds(&self, width: u32, height: u32) -> Result<(), CoreError> {
        self.validate_rect(RectI {
            x: 0,
            y: 0,
            width,
            height,
        })
    }
    pub(crate) fn validate_rect(&self, rect: RectI) -> Result<(), CoreError> {
        self.validate()?;
        if rect.width == 0 || rect.height == 0 {
            return Ok(());
        }
        let (x, y) = (rect.x as f64, rect.y as f64);
        let (right, bottom) = (x + rect.width as f64, y + rect.height as f64);
        let values = [(x, y), (right, y), (x, bottom), (right, bottom)]
            .map(|(x, y)| self.0[6] * x + self.0[7] * y + self.0[8]);
        if values.iter().any(|v| v.abs() < 1e-10)
            || values.iter().any(|v| v.signum() != values[0].signum())
        {
            return Err(CoreError::InvalidParameter("projective pole"));
        }
        Ok(())
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CanvasSpec {
    pub width: u32,
    pub height: u32,
    pub dpi_x: f64,
    pub dpi_y: f64,
}
impl CanvasSpec {
    pub fn new(width: u32, height: u32) -> Result<Self, CoreError> {
        let s = Self {
            width,
            height,
            dpi_x: 300.,
            dpi_y: 300.,
        };
        s.validate()?;
        Ok(s)
    }
    pub fn validate(&self) -> Result<(), CoreError> {
        if self.width == 0 || self.height == 0 || self.width > 131072 || self.height > 131072 {
            return Err(CoreError::ResourceLimit(LimitKind::Axis));
        }
        if u64::from(self.width) * u64::from(self.height) > 1_000_000_000 {
            return Err(CoreError::ResourceLimit(LimitKind::Pixels));
        }
        if !self.dpi_x.is_finite()
            || !self.dpi_y.is_finite()
            || self.dpi_x <= 0.
            || self.dpi_y <= 0.
        {
            return Err(CoreError::InvalidParameter("canvas dpi"));
        }
        Ok(())
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BlendMode {
    Normal,
    Multiply,
    Screen,
    Overlay,
    HardLight,
    SoftLight,
    Darken,
    Lighten,
    ColourDodge,
    ColourBurn,
    Difference,
    Exclusion,
    Hue,
    Saturation,
    Colour,
    Luminosity,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MaskRef {
    pub source: SourceId,
    pub mask_to_owner: Homography,
    pub enabled: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Operation {
    pub id: OperationId,
    pub algorithm_version: u16,
    pub enabled: bool,
    pub kind: OperationKind,
}
impl Operation {
    pub fn new(kind: OperationKind) -> Result<Self, CoreError> {
        kind.validate()?;
        Ok(Self {
            id: OperationId::new(),
            algorithm_version: 1,
            enabled: true,
            kind,
        })
    }
    pub fn validate(&self) -> Result<(), CoreError> {
        if self.algorithm_version != 1 {
            return Err(CoreError::UnsupportedAlgorithm {
                tag: self.kind.tag(),
                version: self.algorithm_version,
            });
        }
        self.kind.validate()
    }
}
#[derive(Debug, Clone, Default)]
pub struct TileOverlay(pub BTreeMap<TileCoord, ContentHash>);
impl Serialize for TileOverlay {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(self.0.iter())
    }
}
impl<'de> Deserialize<'de> for TileOverlay {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let entries = Vec::<(TileCoord, ContentHash)>::deserialize(d)?;
        let n = entries.len();
        let map: BTreeMap<_, _> = entries.into_iter().collect();
        if n != map.len() {
            return Err(serde::de::Error::custom("duplicate tile coordinate"));
        }
        Ok(Self(map))
    }
}
impl TileOverlay {
    /// Same canonical identity as `hash`, using the owning session's budgets.
    pub fn hash_in(&self, resources: &limits::Resources) -> Result<ContentHash, CoreError> {
        Ok(ContentHash::digest(
            b"tile-overlay-v1",
            &canonical_bytes_in(self, resources)?,
        ))
    }
    pub fn hash(&self) -> ContentHash {
        self.hash_in(&limits::Resources::default())
            .expect("tile index serializes")
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FontIdentity {
    pub postscript_name: String,
    pub file_hash: Option<ContentHash>,
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub enum TextDirection {
    Auto,
    LeftToRight,
    RightToLeft,
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub enum TextAlignment {
    Left,
    Center,
    Right,
    Justify,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TextRun {
    pub start: u32,
    pub end: u32,
    pub family: String,
    pub style: String,
    pub weight: u16,
    pub stretch: f32,
    pub size_px: f32,
    pub colour: [f32; 4],
    pub language: String,
    pub direction: TextDirection,
    pub font: FontIdentity,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TextSpec {
    pub text: String,
    pub runs: Vec<TextRun>,
    pub alignment: TextAlignment,
    pub line_spacing: f32,
    pub layout_width: f32,
    pub transform: Homography,
    pub engine: String,
    pub engine_version: String,
    pub fallback_hash: ContentHash,
}
impl TextSpec {
    pub fn validate(&self) -> Result<(), CoreError> {
        if self.text.len() > 1024 * 1024
            || self.runs.len() > 10000
            || self.engine.is_empty()
            || self.engine_version.is_empty()
            || self.engine.len() > 256
            || self.engine_version.len() > 256
            || !self.line_spacing.is_finite()
            || self.line_spacing <= 0.
            || !self.layout_width.is_finite()
            || self.layout_width <= 0.
        {
            return Err(CoreError::InvalidParameter("text layout"));
        }
        self.transform.validate()?;
        let mut end = 0;
        for r in &self.runs {
            if r.start != end
                || r.end < r.start
                || !self.text.is_char_boundary(r.start as usize)
                || !self.text.is_char_boundary(r.end as usize)
                || r.family.is_empty()
                || r.family.len() > 1024
                || r.style.len() > 1024
                || r.language.len() > 256
                || r.font.postscript_name.len() > 1024
                || !(1..=1000).contains(&r.weight)
                || !r.stretch.is_finite()
                || r.stretch <= 0.
                || !r.size_px.is_finite()
                || r.size_px <= 0.
                || r.colour.iter().any(|v| !v.is_finite())
                || !(0. ..=1.).contains(&r.colour[3])
            {
                return Err(CoreError::InvalidParameter("text run"));
            }
            end = r.end;
        }
        if end as usize != self.text.len() {
            return Err(CoreError::InvalidParameter("text coverage"));
        }
        Ok(())
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum LayerKind {
    Raster {
        source: SourceId,
        edits: TileOverlay,
        ops: Vec<Operation>,
    },
    Group {
        children: Vec<LayerId>,
    },
    Adjustment {
        ops: Vec<Operation>,
    },
    Text {
        spec: TextSpec,
        fallback: SourceId,
    },
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Layer {
    pub id: LayerId,
    pub name: String,
    pub visible: bool,
    pub locked: bool,
    pub opacity: f32,
    pub blend: BlendMode,
    pub transform: Homography,
    pub mask: Option<MaskRef>,
    pub clipped_to: Option<LayerId>,
    pub kind: LayerKind,
}
impl Layer {
    pub fn raster(name: String, source: SourceId) -> Self {
        Self {
            id: LayerId::new(),
            name,
            visible: true,
            locked: false,
            opacity: 1.,
            blend: BlendMode::Normal,
            transform: Homography::default(),
            mask: None,
            clipped_to: None,
            kind: LayerKind::Raster {
                source,
                edits: TileOverlay::default(),
                ops: vec![],
            },
        }
    }
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProfileSet {
    pub input: Option<ContentHash>,
    pub output: Option<ContentHash>,
    pub proof: Option<ContentHash>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Metadata {
    pub fields: BTreeMap<String, String>,
    pub original_exif: Option<ContentHash>,
    pub original_iptc: Option<ContentHash>,
    pub original_xmp: Option<ContentHash>,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct DocumentState {
    pub(crate) canvas: CanvasSpec,
    pub(crate) roots: Vec<LayerId>,
    #[serde(deserialize_with = "deserialize_unique_map")]
    pub(crate) layers: BTreeMap<LayerId, Layer>,
    pub(crate) selection: Option<MaskRef>,
    pub(crate) profiles: ProfileSet,
    pub(crate) metadata: Metadata,
    #[serde(skip)]
    pub(crate) allocation: Option<std::sync::Arc<limits::Reservation>>,
}
pub type ValidatedDocumentState = DocumentState;
pub(crate) fn deserialize_unique_map<'de, D, K, V>(d: D) -> Result<BTreeMap<K, V>, D::Error>
where
    D: serde::Deserializer<'de>,
    K: Deserialize<'de> + Ord,
    V: Deserialize<'de>,
{
    struct Unique<K, V>(std::marker::PhantomData<(K, V)>);
    impl<'de, K: Deserialize<'de> + Ord, V: Deserialize<'de>> serde::de::Visitor<'de> for Unique<K, V> {
        type Value = BTreeMap<K, V>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("unique map keys")
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            mut map: A,
        ) -> Result<Self::Value, A::Error> {
            let mut result = BTreeMap::new();
            while let Some((key, value)) = map.next_entry()? {
                if result.insert(key, value).is_some() {
                    return Err(serde::de::Error::custom("duplicate map key"));
                }
            }
            Ok(result)
        }
    }
    d.deserialize_map(Unique(std::marker::PhantomData))
}
/// Count a conservative typed deserialization peak without building a JSON tree
/// or a DocumentState. Only dynamic schema fields allocate; fixed numeric arrays
/// do not become Vecs. The second pass is covered before it starts.
pub(crate) fn state_decode_peak(bytes: &[u8]) -> Result<usize, CoreError> {
    use serde::de::{DeserializeSeed, MapAccess, SeqAccess, Visitor};
    use std::mem::size_of;
    #[derive(Clone, Copy, Default)]
    enum Field {
        #[default]
        Inline,
        Vec(usize),
        Map(usize),
        Curves,
    }
    struct Key;
    impl<'de> DeserializeSeed<'de> for Key {
        type Value = (Field, usize);
        fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
            struct K;
            impl Visitor<'_> for K {
                type Value = (Field, usize);
                fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                    f.write_str("object key")
                }
                fn visit_str<E: serde::de::Error>(self, key: &str) -> Result<Self::Value, E> {
                    let field = match key {
                        "roots" | "children" => Field::Vec(size_of::<LayerId>()),
                        "ops" => Field::Vec(size_of::<Operation>()),
                        "runs" => Field::Vec(size_of::<TextRun>()),
                        "entries" | "shaper" => Field::Vec(size_of::<[f32; 3]>()),
                        "nodes" => Field::Vec(size_of::<[f32; 2]>()),
                        "edits" => Field::Vec(11 * size_of::<(TileCoord, ContentHash)>() + 128),
                        "layers" => Field::Map(11 * size_of::<(LayerId, Layer)>() + 128),
                        "fields" => Field::Map(11 * size_of::<(String, String)>() + 128),
                        "scopes" => Field::Curves,
                        _ => Field::Inline,
                    };
                    Ok((field, key.len().saturating_mul(2)))
                }
            }
            d.deserialize_str(K)
        }
    }
    struct Count<'a> {
        total: &'a mut usize,
        field: Field,
    }
    impl Count<'_> {
        fn add<E: serde::de::Error>(&mut self, n: usize) -> Result<(), E> {
            *self.total = self
                .total
                .checked_add(n)
                .ok_or_else(|| E::custom("state size overflow"))?;
            Ok(())
        }
    }
    impl<'de> DeserializeSeed<'de> for Count<'_> {
        type Value = ();
        fn deserialize<D: serde::Deserializer<'de>>(mut self, d: D) -> Result<(), D::Error> {
            if matches!(self.field, Field::Curves) {
                self.add::<D::Error>(size_of::<[[crate::ops::Curve; 4]; 3]>())?;
            }
            d.deserialize_any(self)
        }
    }
    impl<'de> Visitor<'de> for Count<'_> {
        type Value = ();
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("state JSON")
        }
        fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<(), E> {
            Ok(())
        }
        fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<(), E> {
            Ok(())
        }
        fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<(), E> {
            Ok(())
        }
        fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<(), E> {
            Ok(())
        }
        fn visit_unit<E: serde::de::Error>(self) -> Result<(), E> {
            Ok(())
        }
        fn visit_str<E: serde::de::Error>(mut self, s: &str) -> Result<(), E> {
            self.add(s.len().saturating_mul(2))
        }
        fn visit_seq<A: SeqAccess<'de>>(mut self, mut seq: A) -> Result<(), A::Error> {
            let inline = if let Field::Vec(size) = self.field {
                size
            } else {
                0
            };
            self.add::<A::Error>(inline.saturating_mul(4))?;
            while let Some(()) = seq.next_element_seed(Count {
                total: self.total,
                field: Field::Inline,
            })? {
                self.add::<A::Error>(inline.saturating_mul(2))?;
            }
            Ok(())
        }
        fn visit_map<A: MapAccess<'de>>(mut self, mut map: A) -> Result<(), A::Error> {
            while let Some((field, key_bytes)) = map.next_key_seed(Key)? {
                self.add::<A::Error>(key_bytes)?;
                if let Field::Map(node) = self.field {
                    self.add::<A::Error>(node)?;
                }
                map.next_value_seed(Count {
                    total: self.total,
                    field,
                })?;
            }
            Ok(())
        }
    }
    let mut total = size_of::<DocumentState>();
    let mut de = serde_json::Deserializer::from_slice(bytes);
    Count {
        total: &mut total,
        field: Field::Inline,
    }
    .deserialize(&mut de)
    .map_err(|_| CoreError::StorageFailure(StorageError::Corrupt))?;
    de.end()
        .map_err(|_| CoreError::StorageFailure(StorageError::Corrupt))?;
    Ok(total)
}
impl DocumentState {
    /// Structural allocation ceiling for the pinned Rust BTreeMap implementation.
    /// Charge a complete 11-slot internal node (12 edges and its header) for
    /// every entry, including the one-entry case; no node sharing is assumed.
    /// Vec/String spare capacity and all nested operation/text allocations count.
    pub fn retained_bytes(&self) -> Result<usize, CoreError> {
        Self::retained_parts(
            &self.roots,
            self.layers.len(),
            self.layers.values(),
            &self.metadata,
        )
    }
    fn retained_parts<'a>(
        roots: &Vec<LayerId>,
        layers_len: usize,
        layers: impl Iterator<Item = &'a Layer>,
        metadata: &Metadata,
    ) -> Result<usize, CoreError> {
        use std::mem::size_of;
        fn tree<K, V>(n: usize) -> usize {
            n.saturating_mul(
                11usize.saturating_mul(size_of::<K>() + size_of::<V>())
                    + 12 * size_of::<usize>()
                    + 32,
            )
        }
        fn vec<T>(v: &Vec<T>) -> usize {
            v.capacity().saturating_mul(size_of::<T>())
        }
        let mut n = size_of::<Self>()
            .saturating_add(vec(roots))
            .saturating_add(tree::<LayerId, Layer>(layers_len))
            .saturating_add(tree::<String, String>(metadata.fields.len()));
        for (k, v) in &metadata.fields {
            n = n.saturating_add(k.capacity()).saturating_add(v.capacity());
        }
        for layer in layers {
            n = n.saturating_add(layer.name.capacity());
            let ops = match &layer.kind {
                LayerKind::Raster { edits, ops, .. } => {
                    n = n.saturating_add(tree::<TileCoord, ContentHash>(edits.0.len()));
                    Some(ops)
                }
                LayerKind::Adjustment { ops } => Some(ops),
                LayerKind::Group { children } => {
                    n = n.saturating_add(vec(children));
                    None
                }
                LayerKind::Text { spec, .. } => {
                    n = n
                        .saturating_add(spec.text.capacity())
                        .saturating_add(spec.engine.capacity())
                        .saturating_add(spec.engine_version.capacity())
                        .saturating_add(vec(&spec.runs));
                    for run in &spec.runs {
                        for text in [
                            &run.family,
                            &run.style,
                            &run.language,
                            &run.font.postscript_name,
                        ] {
                            n = n.saturating_add(text.capacity());
                        }
                    }
                    None
                }
            };
            if let Some(ops) = ops {
                n = n.saturating_add(vec(ops));
                for op in ops {
                    match &op.kind {
                        OperationKind::Curves { scopes } => {
                            n = n.saturating_add(size_of::<[[crate::ops::Curve; 4]; 3]>());
                            for curve in scopes.iter().flatten() {
                                n = n.saturating_add(vec(&curve.nodes));
                            }
                        }
                        OperationKind::CubeLut {
                            shaper, entries, ..
                        } => {
                            n = n.saturating_add(vec(entries));
                            if let Some(shaper) = shaper {
                                n = n.saturating_add(vec(shaper));
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        if n == usize::MAX {
            Err(CoreError::SizeOverflow)
        } else {
            Ok(n)
        }
    }
    /// Fallible deep copy. Arc<DocumentState> remains the cheap snapshot owner.
    pub fn try_clone_in(&self, resources: &limits::Resources) -> Result<Self, CoreError> {
        self.try_clone_with_growth(resources, 0)
    }
    pub(crate) fn overlay_growth(entries: usize) -> Result<usize, CoreError> {
        entries
            .checked_mul(
                11 * (std::mem::size_of::<TileCoord>() + std::mem::size_of::<ContentHash>())
                    + 12 * std::mem::size_of::<usize>()
                    + 32,
            )
            .ok_or(CoreError::SizeOverflow)
    }
    pub(crate) fn try_clone_with_growth(
        &self,
        resources: &limits::Resources,
        growth: usize,
    ) -> Result<Self, CoreError> {
        let charge = resources.cpu.reserve(
            self.retained_bytes()?
                .checked_add(growth)
                .ok_or(CoreError::SizeOverflow)?,
        )?;
        Ok(Self {
            canvas: self.canvas.clone(),
            roots: self.roots.clone(),
            layers: self.layers.clone(),
            selection: self.selection.clone(),
            profiles: self.profiles.clone(),
            metadata: self.metadata.clone(),
            allocation: Some(std::sync::Arc::new(charge)),
        })
    }
    pub fn new(
        canvas: CanvasSpec,
        roots: Vec<LayerId>,
        layers: Vec<Layer>,
        selection: Option<MaskRef>,
        profiles: ProfileSet,
        metadata: Metadata,
        sources: &SourceStore,
    ) -> Result<Self, CoreError> {
        let count = layers.len();
        let charge = sources
            .blobs()
            .resources()
            .cpu
            .reserve(Self::retained_parts(
                &roots,
                count,
                layers.iter(),
                &metadata,
            )?)?;
        let s = Self {
            canvas,
            roots,
            layers: layers.into_iter().map(|l| (l.id, l)).collect(),
            selection,
            profiles,
            metadata,
            allocation: Some(std::sync::Arc::new(charge)),
        };
        if s.layers.len() != count {
            return Err(CoreError::InvalidGraph("duplicate layer"));
        }
        s.validate(sources)?;
        Ok(s)
    }
    pub fn from_source(source: SourceId, sources: &SourceStore) -> Result<Self, CoreError> {
        let r = sources.record(source)?;
        let l = Layer::raster("Background".into(), source);
        Self::new(
            CanvasSpec::new(r.width(), r.height())?,
            vec![l.id],
            vec![l],
            None,
            ProfileSet::default(),
            Metadata::default(),
            sources,
        )
    }
    pub fn canvas(&self) -> &CanvasSpec {
        &self.canvas
    }
    pub fn selection(&self) -> Option<&MaskRef> {
        self.selection.as_ref()
    }
    pub fn roots(&self) -> &[LayerId] {
        &self.roots
    }
    pub fn layer(&self, id: LayerId) -> Result<&Layer, CoreError> {
        self.layers
            .get(&id)
            .ok_or(CoreError::InvalidGraph("missing layer"))
    }
    pub fn source(&self) -> SourceId {
        match self.layers[&self.roots[0]].kind {
            LayerKind::Raster { source, .. } => source,
            _ => panic!("source() requires initial raster"),
        }
    }
    pub fn state_id(&self) -> Result<StateId, CoreError> {
        self.state_id_in(&limits::Resources::default())
    }
    pub fn state_id_in(&self, resources: &limits::Resources) -> Result<StateId, CoreError> {
        Ok(StateId(ContentHash::digest(
            b"document-state-v1",
            &canonical_bytes_in(self, resources)?,
        )))
    }
    pub(crate) fn validate(&self, sources: &SourceStore) -> Result<(), CoreError> {
        self.validate_with_bounds(sources).map(drop)
    }
    pub(crate) fn validate_with_bounds(
        &self,
        sources: &SourceStore,
    ) -> Result<PlaneBounds, CoreError> {
        self.canvas.validate()?;
        if self
            .layers
            .iter()
            .any(|(id, layer)| *id != layer.id || !id.valid())
        {
            return Err(CoreError::InvalidGraph("layer key differs from identity"));
        }
        if self.layers.len() > 10000 {
            return Err(CoreError::ResourceLimit(LimitKind::Structure));
        }
        let mut seen = BTreeSet::new();
        fn visit(
            s: &DocumentState,
            ids: &[LayerId],
            depth: usize,
            seen: &mut BTreeSet<LayerId>,
        ) -> Result<(), CoreError> {
            if depth > 64 {
                return Err(CoreError::InvalidGraph("group depth"));
            }
            let mut base = None;
            for id in ids {
                if !seen.insert(*id) {
                    return Err(CoreError::InvalidGraph("cycle or multiple parents"));
                }
                let l = s.layer(*id)?;
                if let Some(clip) = l.clipped_to {
                    if Some(clip) != base {
                        return Err(CoreError::InvalidGraph("nearest clipping base"));
                    }
                } else {
                    base = Some(*id);
                }
                if let LayerKind::Group { children } = &l.kind {
                    visit(s, children, depth + 1, seen)?;
                }
            }
            Ok(())
        }
        visit(self, &self.roots, 0, &mut seen)?;
        if seen.len() != self.layers.len() {
            return Err(CoreError::InvalidGraph("unparented layer"));
        }
        let mask = |m: &MaskRef| -> Result<(), CoreError> {
            let record = sources.record(m.source)?;
            if record.channels() != 1 {
                return Err(CoreError::InvalidParameter("mask domain"));
            }
            m.mask_to_owner
                .validate_bounds(record.width(), record.height())
        };
        if let Some(m) = &self.selection {
            mask(m)?;
        }
        let mut ops_seen = BTreeSet::new();
        for l in self.layers.values() {
            if !l.opacity.is_finite() || !(0. ..=1.).contains(&l.opacity) || l.name.len() > 4096 {
                return Err(CoreError::InvalidParameter("layer"));
            }
            l.transform.validate()?;
            if let Some(m) = &l.mask {
                mask(m)?;
            }
            let ops = match &l.kind {
                LayerKind::Raster { source, edits, ops } => {
                    let r = sources.record(*source)?;
                    l.transform.validate_bounds(r.width(), r.height())?;
                    if r.channels() != 4 {
                        return Err(CoreError::InvalidParameter("raster domain"));
                    }
                    for (coord, hash) in &edits.0 {
                        sources.validate_tile(*source, *coord, *hash)?;
                    }
                    Some(ops)
                }
                LayerKind::Adjustment { ops } => {
                    if l.transform != Homography::default()
                        || l.blend != BlendMode::Normal
                        || ops
                            .iter()
                            .any(|o| matches!(o.kind, OperationKind::Resample { .. }))
                    {
                        return Err(CoreError::InvalidGraph("adjustment geometry/blend"));
                    }
                    Some(ops)
                }
                LayerKind::Text { spec, fallback } => {
                    spec.validate()?;
                    if sources.record(*fallback)?.channels() != 4
                        || spec.fallback_hash != fallback.0
                    {
                        return Err(CoreError::InvalidParameter("text domain"));
                    }
                    None
                }
                LayerKind::Group { .. } => None,
            };
            if let Some(ops) = ops {
                if ops.len() > 256 {
                    return Err(CoreError::ResourceLimit(LimitKind::Structure));
                }
                for op in ops {
                    op.validate()?;
                    if let OperationKind::Resample { transform, .. } = &op.kind {
                        if let LayerKind::Raster { source, .. } = l.kind {
                            let r = sources.record(source)?;
                            transform.validate_bounds(r.width(), r.height())?;
                        }
                    }
                    if !op.id.valid() || !ops_seen.insert(op.id) {
                        return Err(CoreError::InvalidGraph("duplicate operation"));
                    }
                }
            }
        }
        fn placements(
            state: &DocumentState,
            sources: &SourceStore,
            ids: &[LayerId],
            parent: Homography,
        ) -> Result<(), CoreError> {
            for id in ids {
                let layer = state.layer(*id)?;
                let composed = parent.compose(layer.transform)?;
                if let Some(mask) = &layer.mask {
                    let r = sources.record(mask.source)?;
                    layer
                        .transform
                        .compose(mask.mask_to_owner)?
                        .validate_bounds(r.width(), r.height())?;
                    composed
                        .compose(mask.mask_to_owner)?
                        .validate_bounds(r.width(), r.height())?;
                }
                match &layer.kind {
                    LayerKind::Raster { source, .. }
                    | LayerKind::Text {
                        fallback: source, ..
                    } => {
                        let r = sources.record(*source)?;
                        layer.transform.validate_bounds(r.width(), r.height())?;
                        composed.validate_bounds(r.width(), r.height())?;
                    }
                    LayerKind::Group { children } => {
                        placements(state, sources, children, composed)?
                    }
                    LayerKind::Adjustment { .. } => {}
                }
            }
            Ok(())
        }
        placements(self, sources, &self.roots, Homography::default())?;
        let bounds = self.plane_bounds(sources)?;
        if self.metadata.fields.len() > 10000
            || self
                .metadata
                .fields
                .iter()
                .any(|(k, v)| k.len() > 4096 || v.len() > 1024 * 1024)
            || canonical_bytes_in(&self.metadata, &sources.blobs().resources())?.len()
                > 256 * 1024 * 1024
        {
            return Err(CoreError::ResourceLimit(LimitKind::Structure));
        }
        use std::io::Read;
        for hash in [
            self.profiles.input,
            self.profiles.output,
            self.profiles.proof,
        ]
        .into_iter()
        .flatten()
        {
            let _scratch = sources
                .blobs()
                .resources()
                .scratch
                .reserve(16 * 1024 * 1024 + 1)?;
            let mut profile = Vec::new();
            sources
                .blobs()
                .open(hash)?
                .take(16 * 1024 * 1024 + 1)
                .read_to_end(&mut profile)
                .map_err(|_| CoreError::StorageFailure(StorageError::Io))?;
            validate_icc_profile(&profile)?;
        }
        for hash in [
            self.metadata.original_exif,
            self.metadata.original_iptc,
            self.metadata.original_xmp,
        ]
        .into_iter()
        .flatten()
        {
            let mut reader = sources.blobs().open(hash)?;
            let length = std::io::Seek::seek(&mut reader, std::io::SeekFrom::End(0))
                .map_err(|_| CoreError::StorageFailure(StorageError::Io))?;
            if length > 256 * 1024 * 1024 {
                return Err(CoreError::ResourceLimit(LimitKind::Structure));
            }
        }
        Ok(bounds)
    }
}

/// Immutable geometric envelopes, independent of visibility and coverage.
pub(crate) struct PlaneBounds {
    pub layers: BTreeMap<LayerId, RectI>,
    pub root: RectI,
    _reservation: limits::Reservation,
}
impl DocumentState {
    pub(crate) fn plane_bounds(&self, sources: &SourceStore) -> Result<PlaneBounds, CoreError> {
        let reservation = sources.blobs().resources().cpu.reserve(
            self.layers
                .len()
                .checked_mul(512)
                .and_then(|n| n.checked_add(4096))
                .ok_or(CoreError::SizeOverflow)?,
        )?;
        fn union(a: RectI, b: RectI) -> Result<RectI, CoreError> {
            if a.width == 0 || a.height == 0 {
                return Ok(b);
            }
            if b.width == 0 || b.height == 0 {
                return Ok(a);
            }
            let (x, y) = (a.x.min(b.x), a.y.min(b.y));
            let (right, bottom) = (
                (a.x + a.width as i64).max(b.x + b.width as i64),
                (a.y + a.height as i64).max(b.y + b.height as i64),
            );
            Ok(RectI {
                x,
                y,
                width: u32::try_from(right - x).map_err(|_| CoreError::SizeOverflow)?,
                height: u32::try_from(bottom - y).map_err(|_| CoreError::SizeOverflow)?,
            })
        }
        fn mapped(r: RectI, h: Homography) -> Result<RectI, CoreError> {
            h.validate_rect(r)?;
            if r.width == 0 || r.height == 0 {
                return Ok(RectI {
                    x: 0,
                    y: 0,
                    width: 0,
                    height: 0,
                });
            }
            let m = h.matrix();
            let (mut left, mut top, mut right, mut bottom) = (
                f64::INFINITY,
                f64::INFINITY,
                f64::NEG_INFINITY,
                f64::NEG_INFINITY,
            );
            for (x, y) in [
                (r.x, r.y),
                (r.x + r.width as i64, r.y),
                (r.x, r.y + r.height as i64),
                (r.x + r.width as i64, r.y + r.height as i64),
            ] {
                let (x, y) = (x as f64, y as f64);
                let d = m[6] * x + m[7] * y + m[8];
                let (x, y) = (
                    (m[0] * x + m[1] * y + m[2]) / d,
                    (m[3] * x + m[4] * y + m[5]) / d,
                );
                if !x.is_finite() || !y.is_finite() || x.abs() > 1e7 || y.abs() > 1e7 {
                    return Err(CoreError::InvalidParameter("geometry coordinates"));
                }
                left = left.min(x);
                top = top.min(y);
                right = right.max(x);
                bottom = bottom.max(y);
            }
            Ok(RectI {
                x: left.floor() as i64,
                y: top.floor() as i64,
                width: (right.ceil() - left.floor()) as u32,
                height: (bottom.ceil() - top.floor()) as u32,
            })
        }
        fn list(
            state: &DocumentState,
            sources: &SourceStore,
            ids: &[LayerId],
            to_document: Homography,
            out: &mut BTreeMap<LayerId, RectI>,
        ) -> Result<RectI, CoreError> {
            let mut plane = RectI {
                x: 0,
                y: 0,
                width: 0,
                height: 0,
            };
            for id in ids {
                let l = state.layer(*id)?;
                let composed = to_document.compose(l.transform)?;
                let r = match &l.kind {
                    LayerKind::Raster { source, .. }
                    | LayerKind::Text {
                        fallback: source, ..
                    } => {
                        let r = sources.record(*source)?;
                        RectI {
                            x: 0,
                            y: 0,
                            width: r.width(),
                            height: r.height(),
                        }
                    }
                    LayerKind::Group { children } => list(state, sources, children, composed, out)?,
                    LayerKind::Adjustment { .. } => continue,
                };
                composed.validate_rect(r)?;
                plane = union(plane, mapped(r, l.transform)?)?;
                out.insert(*id, r);
            }
            Ok(plane)
        }
        let mut layers = BTreeMap::new();
        let geometry = list(
            self,
            sources,
            &self.roots,
            Homography::default(),
            &mut layers,
        )?;
        let root = union(
            RectI {
                x: 0,
                y: 0,
                width: self.canvas.width,
                height: self.canvas.height,
            },
            geometry,
        )?;
        Ok(PlaneBounds {
            layers,
            root,
            _reservation: reservation,
        })
    }
}
