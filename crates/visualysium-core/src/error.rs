use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitKind {
    Pixels,
    BufferBytes,
    InputBytes,
    Axis,
    Structure,
    History,
    Snapshots,
    Scratch,
    Spill,
    Queue,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoreError {
    InvalidParameter(&'static str),
    ResourceLimit(LimitKind),
    SizeOverflow,
    Cancelled,
    NumericFailure,
    InvalidGraph(&'static str),
    Locked(crate::LayerId),
    RevisionConflict {
        expected: crate::Revision,
        actual: crate::Revision,
    },
    TransactionConflict,
    StalePreimage,
    MissingSource(crate::SourceId),
    MissingTile(crate::TileCoord),
    UnsupportedAlgorithm {
        tag: &'static str,
        version: u16,
    },
    UnsupportedConfiguration(&'static str),
    StorageFailure(StorageError),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageError {
    Io,
    Corrupt,
    Missing,
    DiskFull,
    Permission,
    /// The index rename succeeded, but directory synchronization failed.
    /// Reopen and verify before retrying a mutation; referenced blobs are retained.
    DurabilityUnknown,
}

impl fmt::Display for CoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidParameter(field) => write!(f, "invalid parameter: {field}"),
            Self::ResourceLimit(kind) => write!(f, "resource limit exceeded: {kind:?}"),
            Self::SizeOverflow => f.write_str("buffer size overflow"),
            Self::Cancelled => f.write_str("operation cancelled"),
            Self::NumericFailure => f.write_str("nonfinite processing result"),
            other => write!(f, "{other:?}"),
        }
    }
}

impl std::error::Error for CoreError {}
