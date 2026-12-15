//! Folio — a fast, minimal e-book reader.
//!
//! The crate is split into small layers: parsers produce a shared
//! [`model::Document`], the [`store`] persists reading state in SQLite and the
//! [`app`] / [`reader`] views render everything on top of wgpu.

pub mod annotations;
pub mod app;
pub mod doc;
pub mod fonts;
pub mod import;
pub mod model;
pub mod reader;
pub mod store;
pub mod theme;
pub mod util;
