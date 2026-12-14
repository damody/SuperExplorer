//! superexplorer-mft-service: Windows service that maintains the MFT folder-size index.
//! The implementation is Windows-only; other targets build a stub that exits with an error.

#[cfg(windows)]
#[path = "../platform/windows/bin_mft_service.rs"]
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
