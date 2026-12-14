//! freedesktop.org desktop integration used by the Linux shell service.
//!
//! Everything here is pure library code over the XDG base directories: MIME detection
//! (shared-mime-info), icon theme lookup and rasterization, the thumbnail managing standard,
//! desktop entries, and `mimeapps.list` default applications. Nothing here touches GPUI.
#![cfg(unix)]

pub mod desktop_entry;
pub mod icon_theme;
pub mod icons;
pub mod launch;
pub mod mime;
pub mod mimeapps;
pub mod raster;
pub mod shell;
pub mod thumbnail;
pub mod xdg;
