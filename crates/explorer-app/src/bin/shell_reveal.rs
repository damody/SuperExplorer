//! The session-local Downloads reveal handler supervised by SuperDesktop.

#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    let mut arguments = std::env::args_os().skip(1);
    let folder = arguments.next().map(std::path::PathBuf::from);
    if arguments.next().is_some()
        || explorer_shell_win::run_download_reveal_resident(folder).is_err()
    {
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    std::process::ExitCode::FAILURE
}
