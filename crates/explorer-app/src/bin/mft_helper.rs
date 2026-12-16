//! superexplorer-mft-helper: elevated NTFS MFT volume reader.
//! The implementation is Windows-only; other targets build a stub that exits with an error.

#[cfg(windows)]
#[path = "../platform/windows/bin_mft_helper.rs"]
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
