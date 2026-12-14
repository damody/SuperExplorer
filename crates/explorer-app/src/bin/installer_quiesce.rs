//! `superexplorer-quiesce`: closes running `SuperExplorer` processes before the Windows installer replaces files.
//! The implementation is Windows-only; other targets build a stub that exits with an error.

#[cfg(windows)]
#[path = "../platform/windows/bin_installer_quiesce.rs"]
mod windows_main;

#[cfg(windows)]
fn main() {
    windows_main::main();
}

#[cfg(not(windows))]
fn main() {
    eprintln!("this tool is only available on Windows");
    std::process::exit(1);
}
