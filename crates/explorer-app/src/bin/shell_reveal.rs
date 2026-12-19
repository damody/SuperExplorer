//! The session-local folder reveal handler supervised by SuperDesktop.

#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    let folders = std::env::args_os().skip(1).map(std::path::PathBuf::from);
    let pinned_folders = || {
        explorer_app::session_store::WindowsSessionStore::from_environment(
            explorer_common::RoadmapLimits::default(),
        )
        .map_or_else(|_| Vec::new(), |store| store.pinned_local_paths())
    };
    if explorer_shell_win::run_download_reveal_resident(folders, pinned_folders).is_err() {
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    std::process::ExitCode::FAILURE
}
