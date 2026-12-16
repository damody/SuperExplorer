//! Linux system facts used by the Linux shell service and application host.
//!
//! Every module is pure Rust over procfs, sysfs, XDG files, and D-Bus. Nothing
//! here depends on GPUI, so the service thread and the application host can
//! share the same implementation.
#![cfg(target_os = "linux")]
#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::todo,
        clippy::unimplemented
    )
)]

pub mod bookmarks;
pub mod folder_size;
pub mod lock_owners;
pub mod mounts;
pub mod namespace;
pub mod permissions;
pub mod search;
pub mod theme;
pub mod udisks;
pub mod xdg_dirs;
