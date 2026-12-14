//! Linux stand-in for the File Explorer handoff (Windows-only: converts windows back into
//! `explorer.exe`). There is no system file manager to hand off to, so every entry point is a
//! no-op and handoff is reported as unavailable.

use explorer_model::LocationDescriptor;

pub const fn main_hwnd() -> u64 {
    0
}

pub const fn is_handoff_in_progress() -> bool {
    false
}

pub fn publish_live_window(_tabs: Vec<(LocationDescriptor, String)>, _active: usize) {}

pub const fn set_main_hwnd(_hwnd: u64) {}

pub const fn start_handoff_server() {}

pub const fn stop_handoff_server() {}

/// # Errors
///
/// Always: handing windows to File Explorer only exists on Windows.
pub fn handoff_all_windows(
    _tabs: Vec<(LocationDescriptor, String)>,
    _active: usize,
) -> Result<(), String> {
    Err("此平台沒有可交接的檔案總管。".to_owned())
}
