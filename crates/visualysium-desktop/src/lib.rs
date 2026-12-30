//! Native GTK application shell.
#![forbid(unsafe_code)]

pub mod app;
pub mod browser;
#[path = "thumbnail_cache.rs"]
mod thumbnail_cache;
pub use app::{application, create_window};

pub mod actions;
pub mod canvas;
pub mod clipboard;
pub mod editor;
mod icons;
pub mod preferences;
pub mod selection;
pub mod tabs;
pub mod view;
pub mod worker;
pub mod workspace;
