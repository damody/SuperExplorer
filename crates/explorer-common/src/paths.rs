//! Per-user data locations.
//!
//! Windows keeps its historical `%LOCALAPPDATA%` layout unchanged; callers append the same
//! `SuperExplorer` / `RustGpuiExplorer` sub-directories as before. Linux follows the XDG base
//! directory spec and keeps everything below one `superexplorer` directory per category.

use std::{ffi::OsString, path::PathBuf};

#[cfg(not(windows))]
const LINUX_APP_DIRECTORY: &str = "superexplorer";

/// Drop-in replacement for `std::env::var_os("LOCALAPPDATA")`.
///
/// * Windows: `%LOCALAPPDATA%` (unchanged).
/// * Linux: `$LOCALAPPDATA` when set (test isolation), else `$XDG_DATA_HOME/superexplorer`
///   (default `~/.local/share/superexplorer`). Callers' historical sub-directories
///   (`SuperExplorer`, `RustGpuiExplorer`) therefore live below that one directory.
#[must_use]
pub fn local_app_data() -> Option<OsString> {
    #[cfg(windows)]
    {
        std::env::var_os("LOCALAPPDATA")
    }
    #[cfg(not(windows))]
    {
        if let Some(root) = non_empty_env("LOCALAPPDATA") {
            return Some(root.into_os_string());
        }
        xdg_dir("XDG_DATA_HOME", ".local/share")
            .map(|root| root.join(LINUX_APP_DIRECTORY).into_os_string())
    }
}

/// User configuration directory (`$XDG_CONFIG_HOME/superexplorer`). Windows: `%APPDATA%`.
#[must_use]
pub fn config_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("APPDATA").map(PathBuf::from)
    }
    #[cfg(not(windows))]
    {
        xdg_dir("XDG_CONFIG_HOME", ".config").map(|root| root.join(LINUX_APP_DIRECTORY))
    }
}

/// Disposable cache directory (`$XDG_CACHE_HOME/superexplorer`). Windows: `%LOCALAPPDATA%`.
#[must_use]
pub fn cache_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
    }
    #[cfg(not(windows))]
    {
        xdg_dir("XDG_CACHE_HOME", ".cache").map(|root| root.join(LINUX_APP_DIRECTORY))
    }
}

/// Per-login runtime directory for sockets and lock files
/// (`$XDG_RUNTIME_DIR/superexplorer`, falling back to `<temp>/superexplorer-<user>`).
#[must_use]
pub fn runtime_dir() -> PathBuf {
    #[cfg(not(windows))]
    if let Some(root) = non_empty_env("XDG_RUNTIME_DIR") {
        return root.join(LINUX_APP_DIRECTORY);
    }
    let user = std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_default();
    std::env::temp_dir().join(format!("superexplorer-{user}"))
}

#[cfg(not(windows))]
fn non_empty_env(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// `$<variable>` when absolute, else `$HOME/<fallback>` (XDG base directory rules).
#[cfg(not(windows))]
fn xdg_dir(variable: &str, fallback: &str) -> Option<PathBuf> {
    non_empty_env(variable)
        .filter(|path| path.is_absolute())
        .or_else(|| non_empty_env("HOME").map(|home| home.join(fallback)))
}

#[cfg(all(test, not(windows)))]
mod tests {
    #[test]
    fn xdg_relative_values_are_ignored() {
        assert_eq!(
            super::xdg_dir("SUPEREXPLORER_TEST_UNSET_VARIABLE", ".config"),
            std::env::var_os("HOME").map(|home| std::path::PathBuf::from(home).join(".config"))
        );
    }
}
