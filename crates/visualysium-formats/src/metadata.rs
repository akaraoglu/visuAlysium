/// Originals are retained in the source store, never copied to privacy exports.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MetadataPolicy {
    Keep,
    #[default]
    RemoveLocation,
    StripAll,
}
