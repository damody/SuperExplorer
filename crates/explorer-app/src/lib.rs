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
//! Explorer process composition and startup lifecycle.
#![allow(
    clippy::must_use_candidate,
    reason = "application composition accessors do not own resources that require consumption"
)]

pub mod application;
// Platform services: Windows re-exports the native adapter crates; Linux implements the same
// names in `platform/linux/` so the composition root stays platform-neutral.
#[cfg(not(windows))]
#[path = "platform/linux/credentials.rs"]
pub(crate) mod credentials;
#[cfg(windows)]
pub(crate) use explorer_automation_win as credentials;
#[cfg(not(windows))]
#[path = "platform/linux/shell.rs"]
pub mod shell;
#[cfg(windows)]
pub use explorer_shell_win as shell;
mod archive_service;
pub mod bookmark_store;
pub mod branding;
mod brokered_service;
#[cfg_attr(not(windows), path = "platform/linux/explorer_handoff.rs")]
pub mod explorer_handoff;
pub mod explorer_import;
#[cfg(windows)]
mod tab_drag_preview;
#[cfg(windows)]
pub mod tab_transfer;
#[cfg_attr(not(windows), path = "platform/linux/explorer_intercept.rs")]
pub mod explorer_intercept;
mod folder_size_service;
#[cfg_attr(not(windows), path = "platform/linux/launch_coordination.rs")]
pub mod launch_coordination;
pub mod locale;
mod quick_access_import;
#[cfg_attr(not(windows), path = "platform/linux/win_e_hotkey.rs")]
pub mod win_e_hotkey;
pub(crate) use explorer_mft::mft_focus;
#[cfg(windows)]
pub(crate) use explorer_mft::mft_journal;
#[cfg(windows)]
pub(crate) use explorer_mft::mft_query;
#[cfg(not(windows))]
#[path = "platform/linux/mft_query.rs"]
pub(crate) mod mft_query;
#[cfg(windows)]
pub(crate) use explorer_mft::mft_size_map;
#[cfg_attr(not(windows), path = "platform/linux/pointer_capture.rs")]
mod pointer_capture;
mod remote_service;
pub mod session_lifecycle;
pub mod session_store;
pub mod startup;
#[cfg_attr(not(windows), path = "platform/linux/system_theme.rs")]
pub mod system_theme;
pub mod visual_fixture;
#[cfg_attr(not(windows), path = "platform/linux/windows_prerequisites.rs")]
pub mod windows_prerequisites;
