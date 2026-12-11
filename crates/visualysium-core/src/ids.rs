use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
#[derive(Debug, Default, Clone)]
pub struct CancelToken(Arc<AtomicBool>);
impl CancelToken {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }
    pub fn check(&self) -> Result<(), crate::CoreError> {
        if self.0.load(Ordering::Acquire) {
            Err(crate::CoreError::Cancelled)
        } else {
            Ok(())
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ContentHash(pub [u8; 32]);
impl Serialize for ContentHash {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut text = [0; 64];
        for (i, byte) in self.0.iter().enumerate() {
            text[2 * i] = HEX[(byte >> 4) as usize];
            text[2 * i + 1] = HEX[(byte & 15) as usize];
        }
        s.serialize_str(std::str::from_utf8(&text).expect("hex ASCII"))
    }
}
impl<'de> Deserialize<'de> for ContentHash {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let text = String::deserialize(d)?;
        if text.len() != 64
            || !text
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(serde::de::Error::custom("lowercase SHA-256"));
        }
        let mut hash = [0; 32];
        for (i, b) in hash.iter_mut().enumerate() {
            *b = u8::from_str_radix(&text[i * 2..i * 2 + 2], 16)
                .map_err(serde::de::Error::custom)?;
        }
        Ok(Self(hash))
    }
}
impl ContentHash {
    pub fn bytes(bytes: &[u8]) -> Self {
        Self(Sha256::digest(bytes).into())
    }
    pub fn digest(kind: &[u8], bytes: &[u8]) -> Self {
        let mut hash = Sha256::new();
        hash.update((kind.len() as u64).to_le_bytes());
        hash.update(kind);
        hash.update(bytes);
        Self(hash.finalize().into())
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct SourceId(pub ContentHash);
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct TileCoord {
    pub x: u32,
    pub y: u32,
    pub mip: u8,
}

macro_rules! stable_id {
    ($($name:ident),*) => {$(
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
        pub struct $name(uuid::Uuid);
        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                let id = Self(uuid::Uuid::deserialize(d)?);
                if !id.valid() {
                    return Err(serde::de::Error::custom("expected RFC4122 version 4 identity"));
                }
                Ok(id)
            }
        }
        impl $name {
            pub fn new() -> Self { Self(uuid::Uuid::new_v4()) }
            pub(crate) fn valid(self) -> bool {
                self.0.get_version_num() == 4 && self.0.get_variant() == uuid::Variant::RFC4122
            }
        }
        impl Default for $name { fn default() -> Self { Self::new() } }
    )*};
}
stable_id!(
    DocumentId,
    LayerId,
    OperationId,
    SnapshotId,
    TransactionId,
    PreviewId,
    HistoryId
);
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Revision(pub u64);
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateId(pub ContentHash);

/// Canonical JSON: sorted UTF-8 object keys, semantic array order, finite values,
/// normalized negative zero. All persisted state enters through validated constructors.
pub fn canonical_bytes<T: Serialize>(
    value: &T,
) -> Result<crate::limits::OwnedBuffer<u8>, crate::CoreError> {
    canonical_bytes_in(value, &crate::limits::Resources::default())
}
pub fn canonical_bytes_in<T: Serialize>(
    value: &T,
    resources: &crate::limits::Resources,
) -> Result<crate::limits::OwnedBuffer<u8>, crate::CoreError> {
    struct Count(usize);
    impl std::io::Write for Count {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 = self
                .0
                .checked_add(bytes.len())
                .ok_or(std::io::ErrorKind::OutOfMemory)?;
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    fn normalize(v: &mut serde_json::Value) {
        match v {
            serde_json::Value::Array(a) => a.iter_mut().for_each(normalize),
            serde_json::Value::Object(m) => m.values_mut().for_each(normalize),
            serde_json::Value::Number(n) if n.as_f64() == Some(0.0) => *v = 0.into(),
            _ => {}
        }
    }
    // Count without allocating before reserving the raw bytes, JSON tree (including
    // tiny-number nodes and map overhead) and final canonical output simultaneously.
    let mut count = Count(0);
    serde_json::to_writer(&mut count, value)
        .map_err(|_| crate::CoreError::InvalidParameter("canonical state"))?;
    let _scratch = resources.scratch.reserve(
        count
            .0
            .checked_mul(128)
            .and_then(|n| n.checked_add(1024))
            .ok_or(crate::CoreError::SizeOverflow)?,
    )?;
    let output = resources.cpu.reserve(count.0)?;
    let mut raw = Vec::with_capacity(count.0);
    serde_json::to_writer(&mut raw, value)
        .map_err(|_| crate::CoreError::InvalidParameter("canonical state"))?;
    let mut value: serde_json::Value = serde_json::from_slice(&raw)
        .map_err(|_| crate::CoreError::InvalidParameter("canonical state"))?;
    normalize(&mut value);
    let mut bytes = Vec::with_capacity(count.0);
    serde_json::to_writer(&mut bytes, &value)
        .map_err(|_| crate::CoreError::InvalidParameter("canonical state"))?;
    crate::limits::OwnedBuffer::new(bytes, output)
}
