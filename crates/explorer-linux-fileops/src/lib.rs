//! Linux platform layer for file transfers: the file-operation engine behind
//! `ExecuteFileOperation`, the freedesktop.org Trash specification, and the clipboard /
//! drag-and-drop file-list encodings shared with Nautilus, Dolphin and other desktop apps.
//!
//! The crate depends only on `explorer-model` and `explorer-common` so it can be tested without
//! a display server. The Linux shell service wires it to the `ExplorerService` protocol.
#![cfg(unix)]

pub mod clipboard;
mod error;
pub mod file_ops;
pub mod transfer;
pub mod trash;
pub mod uri;

pub use error::io_error;
