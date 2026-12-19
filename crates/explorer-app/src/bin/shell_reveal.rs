//! The session-local folder reveal handler supervised by SuperDesktop.

#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    let folders: Vec<_> = std::env::args_os()
        .skip(1)
        .map(std::path::PathBuf::from)
        .collect();
    let store = if folders.is_empty() {
        explorer_app::session_store::WindowsSessionStore::from_environment(
            explorer_common::RoadmapLimits::default(),
        )
        .ok()
    } else {
        None
    };
    let directory = store.as_ref().map(|store| store.state_directory());
    let pinned_folders = || store.as_ref().and_then(|store| store.pinned_local_paths());
    if explorer_shell_win::run_download_reveal_resident(folders, directory, pinned_folders).is_err() {
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    std::process::ExitCode::FAILURE
}
