//! A bounded, read-only name query for the SuperDesktop launcher.

#![cfg_attr(windows, windows_subsystem = "windows")]

fn main() -> std::process::ExitCode {
    #[cfg(windows)]
    if write_indexed_paths().is_ok() {
        return std::process::ExitCode::SUCCESS;
    }
    std::process::ExitCode::FAILURE
}

#[cfg(windows)]
fn write_indexed_paths() -> Result<(), Box<dyn std::error::Error>> {
    use std::io::{self, Read, Write};

    let mut query = String::new();
    io::stdin().lock().take(513).read_to_string(&mut query)?;
    let paths = explorer_shell_win::indexed_launcher_paths(&query);
    let mut output = io::stdout().lock();
    serde_json::to_writer(&mut output, &paths)?;
    output.flush()?;
    Ok(())
}
