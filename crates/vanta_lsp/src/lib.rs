#![forbid(unsafe_code)]

//! Venta Language Server Protocol (LSP) implementation.

pub mod analysis;
pub mod document;
pub mod handlers;

pub use document::DocumentManager;
