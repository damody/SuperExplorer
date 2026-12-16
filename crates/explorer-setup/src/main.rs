//! `SuperExplorer` installer. The installer is Windows-only (self-extracting payload,
//! registry, services); Linux packaging is a `.deb` / tarball (see `docs/UBUNTU_SUPPORT_PLAN.md`, L4).

#[cfg(windows)]
mod setup_windows;

#[cfg(windows)]
fn main() {
    setup_windows::main();
}

#[cfg(not(windows))]
fn main() {
    eprintln!("superexplorer-setup is only available on Windows.");
    std::process::exit(1);
}
