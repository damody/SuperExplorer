//! Linux stand-in for the Win+E hook. Desktop environments bind their own "Home folder" key;
//! window activation from another process is not available, so these are no-ops.

pub const fn start_win_e_hotkey() {}

pub const fn activate_hwnd(_hwnd: u64) {}

pub const fn stop_win_e_hotkey() {}
