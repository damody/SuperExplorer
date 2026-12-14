//! Small credential-vault helper for SFTP profiles (Windows Credential Manager).
//! The implementation is Windows-only; other targets build a stub that exits with an error.

#[cfg(windows)]
#[path = "../platform/windows/bin_sftp_credential.rs"]
mod windows_main;

#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    windows_main::main()
}

#[cfg(not(windows))]
fn main() -> anyhow::Result<()> {
    anyhow::bail!("this tool is only available on Windows")
}
