//! Complete native projects. Core owns typed state; this module owns untrusted bytes.
mod archive;
mod save;
pub(crate) use save::{destination, destination_lock, sync_directory};

pub use archive::{
    load_native, load_native_preview, LoadOptions, LoadedProject, NativeLimits, NativePreview,
};
pub use save::{
    inspect_unknown, save_native, Durability, FileFingerprint, SaveCoordinator, SaveError,
    SaveOptions, SaveReceipt, SaveRequest, UncertainSave, UnknownInspection,
};

use crate::FormatError;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use uuid::Uuid;
use visualysium_core::*;

const MIMETYPE: &[u8] = b"application/x-visualysium-project";
const FEATURES: &[&str] = &["committed-project-v1", "rgba-f32-rec2020", "typed-state-v1"];

/// Version 1 explicit reasons for omitting the nonauthoritative convenience PNG.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", deny_unknown_fields)]
pub enum PreviewUnavailableReason {
    UnimplementedOperation { tag: String, version: u16 },
    UnimplementedConfiguration { configuration: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreviewStatus {
    Available,
    Unavailable(PreviewUnavailableReason),
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Schema {
    major: u16,
    minor: u16,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Blob {
    hash: ContentHash,
    kind: BlobKind,
    length: u64,
}
#[derive(Serialize)]
struct ManifestRef<'a> {
    schema: Schema,
    required_features: &'a [&'a str],
    save_id: Uuid,
    project: &'a ProjectSnapshot,
    sources: SourceRefs<'a>,
    blobs: &'a [Blob],
    preview: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    preview_unavailable: Option<&'a PreviewUnavailableReason>,
    #[serde(flatten)]
    optional: &'a BTreeMap<String, serde_json::Value>,
}
struct SourceRefs<'a>(BTreeMap<SourceId, ProjectRootRef<'a>>);
impl Serialize for SourceRefs<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeSeq;
        let mut seq = serializer.serialize_seq(Some(self.0.len()))?;
        for (id, root) in &self.0 {
            let record = root
                .sources()
                .record(*id)
                .map_err(serde::ser::Error::custom)?;
            seq.serialize_element(record)?;
        }
        seq.end()
    }
}
#[derive(Deserialize)]
struct Manifest {
    #[serde(flatten)]
    envelope: archive::Envelope,
    project: ProjectIndex,
    sources: Vec<SourceRecord>,
    blobs: Vec<Blob>,
    #[serde(flatten)]
    optional: BTreeMap<String, serde_json::Value>,
}
fn invalid(detail: &'static str) -> FormatError {
    FormatError::InvalidData(detail)
}
fn hex(hash: ContentHash) -> String {
    hash.0.iter().map(|b| format!("{b:02x}")).collect()
}
fn blob_name(hash: ContentHash) -> String {
    format!("blobs/sha256/{}", hex(hash))
}
fn zip_error(_: zip::result::ZipError) -> FormatError {
    invalid("ZIP structure, compression or checksum")
}

fn optional_charge(
    fields: &BTreeMap<String, serde_json::Value>,
    resources: &limits::Resources,
) -> Result<limits::Reservation, FormatError> {
    // A BTree node has up to 11 key/value slots and 12 child pointers.
    // Charge a whole node per occupied entry, including sparse nested objects.
    // serde_json's default Map is a BTreeMap; its node capacity is not public.
    const NODE: usize = 11
        * (std::mem::size_of::<String>() + std::mem::size_of::<serde_json::Value>())
        + 12 * std::mem::size_of::<usize>()
        + 64;
    fn size(value: &serde_json::Value, depth: usize) -> Result<usize, CoreError> {
        if depth > 128 {
            return Err(CoreError::ResourceLimit(LimitKind::Structure));
        }
        let add = |a: usize, b| a.checked_add(b).ok_or(CoreError::SizeOverflow);
        match value {
            serde_json::Value::String(s) => Ok(s.capacity()),
            serde_json::Value::Array(a) => a.iter().try_fold(
                a.capacity()
                    .checked_mul(std::mem::size_of::<serde_json::Value>())
                    .ok_or(CoreError::SizeOverflow)?,
                |n, v| add(n, size(v, depth + 1)?),
            ),
            serde_json::Value::Object(m) => m.iter().try_fold(
                m.len().checked_mul(NODE).ok_or(CoreError::SizeOverflow)?,
                |n, (k, v)| add(add(n, k.capacity())?, size(v, depth + 1)?),
            ),
            _ => Ok(0),
        }
    }
    let mut total = fields
        .len()
        .checked_mul(NODE)
        .and_then(|n| n.checked_add(8192))
        .ok_or(CoreError::SizeOverflow)?;
    for (key, value) in fields {
        let value_size = size(value, 0)?;
        total = total
            .checked_add(key.capacity())
            .and_then(|n| n.checked_add(value_size))
            .ok_or(CoreError::SizeOverflow)?;
    }
    Ok(resources.cpu.reserve(total)?)
}

/// Immutable optional JSON with inseparable shared CPU ownership.
/// Clones borrow the same physical tree; only the last owner releases its charge.
#[derive(Debug, Clone, Default)]
pub struct OptionalFields(Option<std::sync::Arc<OptionalFieldsStorage>>);

#[derive(Debug)]
struct OptionalFieldsStorage {
    fields: BTreeMap<String, serde_json::Value>,
    _reservation: limits::Reservation,
}

impl OptionalFields {
    /// Admit a library-owned copy before allocating it. The input stays caller-owned.
    /// To edit retained fields, build a caller-owned map and admit its replacement.
    pub fn copy_in(
        fields: &BTreeMap<String, serde_json::Value>,
        resources: &limits::Resources,
    ) -> Result<Self, FormatError> {
        if fields.is_empty() {
            return Ok(Self::default());
        }
        let reservation = optional_charge(fields, resources)?;
        Ok(Self(Some(std::sync::Arc::new(OptionalFieldsStorage {
            fields: fields.clone(),
            _reservation: reservation,
        }))))
    }

    // The parsed tree is already covered by the reader's decode admission.
    // Transfer it without copying only after admitting its retained CPU storage.
    fn from_owned_in(
        fields: BTreeMap<String, serde_json::Value>,
        resources: &limits::Resources,
    ) -> Result<Self, FormatError> {
        if fields.is_empty() {
            return Ok(Self::default());
        }
        let reservation = optional_charge(&fields, resources)?;
        Ok(Self(Some(std::sync::Arc::new(OptionalFieldsStorage {
            fields,
            _reservation: reservation,
        }))))
    }
}

impl std::ops::Deref for OptionalFields {
    type Target = BTreeMap<String, serde_json::Value>;
    fn deref(&self) -> &Self::Target {
        static EMPTY: BTreeMap<String, serde_json::Value> = BTreeMap::new();
        self.0.as_ref().map_or(&EMPTY, |owner| &owner.fields)
    }
}

/// Streaming typed hashes use precisely Core's domain-length prefix.
fn hasher(kind: BlobKind) -> sha2::Sha256 {
    use sha2::Digest;
    let mut h = sha2::Sha256::new();
    let domain: &[u8] = match kind {
        BlobKind::Original => b"original-v1",
        BlobKind::State => b"state-page-v1",
        BlobKind::LinearPixels => return h,
    };
    h.update((domain.len() as u64).to_le_bytes());
    h.update(domain);
    h
}

#[cfg(test)]
mod optional_ownership_tests {
    use super::*;

    #[test]
    fn transferred_tree_keeps_actual_nested_spare_capacity_and_its_reservation() {
        let mut text = String::with_capacity(131072);
        text.push_str("ö☀");
        let text_pointer = text.as_ptr();
        let text_capacity = text.capacity();
        let mut array = Vec::with_capacity(4096);
        array.push(serde_json::Value::String(text));
        let array_pointer = array.as_ptr();
        let mut key = String::with_capacity(8192);
        key.push_str("nested");
        let retained_bytes = key.capacity()
            + array.capacity() * std::mem::size_of::<serde_json::Value>()
            + text_capacity;
        let fields = BTreeMap::from([(
            "future_vendor".into(),
            serde_json::Value::Object(serde_json::Map::from_iter([(
                key,
                serde_json::Value::Array(array),
            )])),
        )]);
        let resources = limits::Resources::new(1 << 20, 1 << 20, 1, 1).unwrap();
        let owner = OptionalFields::from_owned_in(fields, &resources).unwrap();
        let charged = resources.cpu.used();
        assert!(charged >= retained_bytes);
        let alias = owner.clone();
        drop(owner);
        let retained = alias["future_vendor"]["nested"].as_array().unwrap();
        assert_eq!(retained.capacity(), 4096);
        assert_eq!(retained.as_ptr(), array_pointer);
        assert_eq!(retained[0].as_str().unwrap().as_ptr(), text_pointer);
        assert_eq!(resources.cpu.used(), charged);
        drop(alias);
        assert_eq!((resources.cpu.used(), resources.scratch.used()), (0, 0));
    }
}
