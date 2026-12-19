//! The session-local folder reveal handler supervised by SuperDesktop.

#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    let folders = std::env::args_os().skip(1).map(std::path::PathBuf::from);
    if explorer_shell_win::run_download_reveal_resident(folders).is_err() {
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    std::process::ExitCode::FAILURE
}
