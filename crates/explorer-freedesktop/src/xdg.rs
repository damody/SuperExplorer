//! XDG base directory resolution shared by every freedesktop module.

use std::env;
use std::path::PathBuf;

fn home() -> Option<PathBuf> {
    env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn absolute_env(name: &str) -> Option<PathBuf> {
    env::var_os(name)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

fn absolute_list(name: &str, fallback: &str) -> Vec<PathBuf> {
    let raw = env::var(name).ok().filter(|value| !value.trim().is_empty());
    raw.as_deref()
        .unwrap_or(fallback)
        .split(':')
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .collect()
}

/// `$XDG_DATA_HOME`, default `~/.local/share`.
pub fn data_home() -> Option<PathBuf> {
    absolute_env("XDG_DATA_HOME").or_else(|| home().map(|home| home.join(".local/share")))
}

/// `$XDG_CONFIG_HOME`, default `~/.config`.
pub fn config_home() -> Option<PathBuf> {
    absolute_env("XDG_CONFIG_HOME").or_else(|| home().map(|home| home.join(".config")))
}

/// `$XDG_CACHE_HOME`, default `~/.cache`.
pub fn cache_home() -> Option<PathBuf> {
    absolute_env("XDG_CACHE_HOME").or_else(|| home().map(|home| home.join(".cache")))
}

/// `$XDG_DATA_DIRS`, default `/usr/local/share:/usr/share`.
pub fn data_dirs() -> Vec<PathBuf> {
    absolute_list("XDG_DATA_DIRS", "/usr/local/share:/usr/share")
}

/// `$XDG_CONFIG_DIRS`, default `/etc/xdg`.
pub fn config_dirs() -> Vec<PathBuf> {
    absolute_list("XDG_CONFIG_DIRS", "/etc/xdg")
}

/// Data home followed by the system data directories, most important first.
pub fn all_data_dirs() -> Vec<PathBuf> {
    data_home().into_iter().chain(data_dirs()).collect()
}

/// Lower-cased desktop names from `$XDG_CURRENT_DESKTOP` (for example `["ubuntu", "gnome"]`).
pub fn current_desktops() -> Vec<String> {
    env::var("XDG_CURRENT_DESKTOP")
        .unwrap_or_default()
        .split(':')
        .filter(|name| !name.is_empty())
        .map(str::to_ascii_lowercase)
        .collect()
}

/// Home directory, when known.
pub fn home_dir() -> Option<PathBuf> {
    home()
}
