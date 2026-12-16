//! XDG user directories (`~/.config/user-dirs.dirs`) and home resolution.

use std::{
    env,
    path::{Path, PathBuf},
};

/// Well-known user directory kinds from the xdg-user-dirs specification.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum UserDirKind {
    Desktop,
    Download,
    Documents,
    Music,
    Pictures,
    Videos,
    Templates,
    PublicShare,
}

impl UserDirKind {
    pub const ALL: [Self; 8] = [
        Self::Desktop,
        Self::Download,
        Self::Documents,
        Self::Music,
        Self::Pictures,
        Self::Videos,
        Self::Templates,
        Self::PublicShare,
    ];

    /// Key used in `user-dirs.dirs`, e.g. `XDG_DOWNLOAD_DIR`.
    pub const fn key(self) -> &'static str {
        match self {
            Self::Desktop => "XDG_DESKTOP_DIR",
            Self::Download => "XDG_DOWNLOAD_DIR",
            Self::Documents => "XDG_DOCUMENTS_DIR",
            Self::Music => "XDG_MUSIC_DIR",
            Self::Pictures => "XDG_PICTURES_DIR",
            Self::Videos => "XDG_VIDEOS_DIR",
            Self::Templates => "XDG_TEMPLATES_DIR",
            Self::PublicShare => "XDG_PUBLICSHARE_DIR",
        }
    }

    /// Default directory name used by xdg-user-dirs when no entry exists.
    pub const fn default_name(self) -> &'static str {
        match self {
            Self::Desktop => "Desktop",
            Self::Download => "Downloads",
            Self::Documents => "Documents",
            Self::Music => "Music",
            Self::Pictures => "Pictures",
            Self::Videos => "Videos",
            Self::Templates => "Templates",
            Self::PublicShare => "Public",
        }
    }

    /// Maps the Windows Shell parsing names used by the shared navigation tree.
    pub fn from_shell_parsing_name(name: &str) -> Option<Self> {
        let lower = name.to_ascii_lowercase();
        Some(match lower.as_str() {
            "shell:desktop" | "shell:desktopfolder" => Self::Desktop,
            "shell:downloads" => Self::Download,
            "shell:personal" | "shell:documentslibrary" => Self::Documents,
            "shell:my music" | "shell:musiclibrary" => Self::Music,
            "shell:my pictures" | "shell:pictureslibrary" => Self::Pictures,
            "shell:my video" | "shell:videoslibrary" => Self::Videos,
            "shell:templates" => Self::Templates,
            "shell:public" => Self::PublicShare,
            _ => return None,
        })
    }
}

/// Resolved XDG user directories. A kind that resolves to `$HOME` itself is
/// treated as disabled, matching xdg-user-dirs semantics.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UserDirs {
    pub home: PathBuf,
    entries: Vec<(UserDirKind, PathBuf)>,
}

impl UserDirs {
    /// Loads `$XDG_CONFIG_HOME/user-dirs.dirs`, falling back to defaults.
    pub fn load() -> Self {
        let home = home_dir();
        let config = config_home(&home).join("user-dirs.dirs");
        let text = std::fs::read_to_string(config).unwrap_or_default();
        Self::parse(&home, &text)
    }

    /// Parses `user-dirs.dirs` content relative to `home`.
    pub fn parse(home: &Path, text: &str) -> Self {
        let mut entries = Vec::new();
        for kind in UserDirKind::ALL {
            let configured = text.lines().find_map(|line| parse_line(home, line, kind));
            let path = configured.unwrap_or_else(|| home.join(kind.default_name()));
            entries.push((kind, path));
        }
        Self {
            home: home.to_owned(),
            entries,
        }
    }

    /// Returns the directory for `kind`, or `None` when it is disabled (`$HOME`).
    pub fn get(&self, kind: UserDirKind) -> Option<&Path> {
        self.entries
            .iter()
            .find(|(candidate, _)| *candidate == kind)
            .map(|(_, path)| path.as_path())
            .filter(|path| *path != self.home)
    }

    /// Existing directories for the navigation pane, in display order.
    pub fn existing(&self, kinds: &[UserDirKind]) -> Vec<(UserDirKind, PathBuf)> {
        kinds
            .iter()
            .filter_map(|kind| {
                self.get(*kind)
                    .filter(|path| path.is_dir())
                    .map(|path| (*kind, path.to_owned()))
            })
            .collect()
    }
}

fn parse_line(home: &Path, line: &str, kind: UserDirKind) -> Option<PathBuf> {
    let line = line.trim();
    if line.starts_with('#') {
        return None;
    }
    let (key, value) = line.split_once('=')?;
    if key.trim() != kind.key() {
        return None;
    }
    let value = value.trim();
    let value = value
        .strip_prefix('"')
        .and_then(|inner| inner.strip_suffix('"'))
        .unwrap_or(value);
    let value = unescape_shell(value);
    if let Some(relative) = value.strip_prefix("$HOME") {
        let relative = relative.trim_start_matches('/');
        Some(if relative.is_empty() {
            home.to_owned()
        } else {
            home.join(relative)
        })
    } else if value.starts_with('/') {
        Some(PathBuf::from(value))
    } else {
        // The specification only allows `$HOME/...` or absolute paths.
        None
    }
}

fn unescape_shell(value: &str) -> String {
    let mut output = String::with_capacity(value.len());
    let mut characters = value.chars();
    while let Some(character) = characters.next() {
        if character == '\\' {
            if let Some(next) = characters.next() {
                output.push(next);
            }
        } else {
            output.push(character);
        }
    }
    output
}

/// `$HOME`, falling back to the passwd entry when the variable is unset.
pub fn home_dir() -> PathBuf {
    if let Some(home) = env::var_os("HOME").filter(|value| !value.is_empty()) {
        return PathBuf::from(home);
    }
    crate::permissions::passwd_home(crate::permissions::current_uid())
        .unwrap_or_else(|| PathBuf::from("/"))
}

/// `$XDG_CONFIG_HOME` or `~/.config`.
pub fn config_home(home: &Path) -> PathBuf {
    env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| home.join(".config"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_configured_and_default_directories() {
        let home = Path::new("/home/user");
        let dirs = UserDirs::parse(
            home,
            "# comment\nXDG_DESKTOP_DIR=\"$HOME/桌面\"\nXDG_DOWNLOAD_DIR=\"/data/dl\"\nXDG_MUSIC_DIR=\"$HOME/\"\nXDG_VIDEOS_DIR=\"$HOME/My\\ Videos\"\n",
        );
        assert_eq!(
            dirs.get(UserDirKind::Desktop),
            Some(Path::new("/home/user/桌面"))
        );
        assert_eq!(dirs.get(UserDirKind::Download), Some(Path::new("/data/dl")));
        assert_eq!(dirs.get(UserDirKind::Music), None, "$HOME means disabled");
        assert_eq!(
            dirs.get(UserDirKind::Videos),
            Some(Path::new("/home/user/My Videos"))
        );
        assert_eq!(
            dirs.get(UserDirKind::Pictures),
            Some(Path::new("/home/user/Pictures"))
        );
    }

    #[test]
    fn maps_shared_navigation_parsing_names() {
        assert_eq!(
            UserDirKind::from_shell_parsing_name("shell:My Pictures"),
            Some(UserDirKind::Pictures)
        );
        assert_eq!(
            UserDirKind::from_shell_parsing_name("shell:Personal"),
            Some(UserDirKind::Documents)
        );
        assert_eq!(
            UserDirKind::from_shell_parsing_name("shell:Libraries"),
            None
        );
    }

    #[test]
    fn existing_skips_missing_directories() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::create_dir(temp.path().join("Desktop")).unwrap();
        let dirs = UserDirs::parse(temp.path(), "");
        let existing = dirs.existing(&UserDirKind::ALL);
        assert_eq!(
            existing,
            vec![(UserDirKind::Desktop, temp.path().join("Desktop"))]
        );
    }
}
