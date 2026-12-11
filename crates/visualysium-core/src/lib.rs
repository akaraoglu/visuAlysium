//! Headless, native-library-independent primitives for Visualysium.
#![forbid(unsafe_code)]

pub mod error;
pub mod limits;

pub use error::{CoreError, LimitKind, StorageError};
pub use limits::ResourceLimits;

pub mod colour;
pub mod document;
pub mod ids;
pub mod ops;
pub mod storage;
pub use colour::*;
pub use document::*;
pub use ids::*;
pub use storage::*;
pub mod history;
pub mod model;
pub mod render;
pub use history::*;
pub use model::*;
pub use render::*;
pub mod selection;
pub use selection::*;
pub mod paint;
pub use paint::*;
