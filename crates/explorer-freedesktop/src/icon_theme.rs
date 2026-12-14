//! freedesktop Icon Theme Specification lookup, plus the file → icon-name policy used by the
//! Linux shell (MIME icons, XDG special folders, executables).

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};

use crate::mime::{self, MimeDatabase};
use crate::xdg;

const EXTENSIONS: [&str; 2] = ["png", "svg"];
const FALLBACK_THEMES: [&str; 2] = ["hicolor", "Adwaita"];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DirKind {
    Fixed,
    Scalable,
    Threshold,
}

#[derive(Clone, Debug)]
struct ThemeDir {
    /// Absolute directories carrying this subdirectory, one per base directory that has it.
    roots: Vec<PathBuf>,
    size: u32,
    scale: u32,
    min_size: u32,
    max_size: u32,
    threshold: u32,
    kind: DirKind,
    /// File stems (without extension) present, mapped to the best extension.
    files: HashMap<String, &'static str>,
}

impl ThemeDir {
    fn matches_size(&self, size: u32, scale: u32) -> bool {
        if self.scale != scale {
            return false;
        }
        match self.kind {
            DirKind::Fixed => self.size == size,
            DirKind::Scalable => (self.min_size..=self.max_size).contains(&size),
            DirKind::Threshold => {
                self.size.saturating_sub(self.threshold) <= size
                    && size <= self.size + self.threshold
            }
        }
    }

    fn size_distance(&self, size: u32, scale: u32) -> u32 {
        let wanted = size * scale;
        match self.kind {
            DirKind::Fixed => (self.size * self.scale).abs_diff(wanted),
            DirKind::Scalable => {
                (self.min_size * self.scale).saturating_sub(wanted)
                    + wanted.saturating_sub(self.max_size * self.scale)
            }
            DirKind::Threshold => {
                let low = self.size.saturating_sub(self.threshold) * self.scale;
                let high = (self.size + self.threshold) * self.scale;
                low.saturating_sub(wanted) + wanted.saturating_sub(high)
            }
        }
    }

    fn file(&self, stem: &str) -> Option<PathBuf> {
        let extension = self.files.get(stem)?;
        self.roots
            .iter()
            .map(|root| root.join(format!("{stem}.{extension}")))
            .find(|path| path.is_file())
    }
}

/// One parsed theme with its directory listings.
#[derive(Debug)]
pub struct IconTheme {
    pub name: String,
    pub inherits: Vec<String>,
    dirs: Vec<ThemeDir>,
}

impl IconTheme {
    fn load(name: &str, base_dirs: &[PathBuf]) -> Option<Self> {
        let roots = base_dirs
            .iter()
            .map(|base| base.join(name))
            .filter(|root| root.is_dir())
            .collect::<Vec<_>>();
        let index = roots
            .iter()
            .find_map(|root| fs::read_to_string(root.join("index.theme")).ok())?;
        let groups = parse_ini(&index);
        let header = groups.get("Icon Theme")?;
        let inherits = header
            .get("Inherits")
            .map(|value| split_list(value))
            .unwrap_or_default();
        let mut subdirs = header
            .get("Directories")
            .map(|value| split_list(value))
            .unwrap_or_default();
        if let Some(scaled) = header.get("ScaledDirectories") {
            for directory in split_list(scaled) {
                if !subdirs.contains(&directory) {
                    subdirs.push(directory);
                }
            }
        }
        let dirs = subdirs
            .into_iter()
            .filter_map(|subdir| {
                let group = groups.get(&subdir)?;
                let number = |key: &str| group.get(key).and_then(|value| value.trim().parse().ok());
                let size: u32 = number("Size")?;
                let kind = match group.get("Type").map(String::as_str) {
                    Some("Fixed") => DirKind::Fixed,
                    Some("Scalable") => DirKind::Scalable,
                    _ => DirKind::Threshold,
                };
                let dir_roots = roots
                    .iter()
                    .map(|root| root.join(&subdir))
                    .filter(|path| path.is_dir())
                    .collect::<Vec<_>>();
                if dir_roots.is_empty() {
                    return None;
                }
                let mut files: HashMap<String, &'static str> = HashMap::new();
                for root in &dir_roots {
                    let Ok(entries) = fs::read_dir(root) else {
                        continue;
                    };
                    for entry in entries.flatten() {
                        let file_name = entry.file_name();
                        let file_name = file_name.to_string_lossy();
                        let Some((stem, extension)) = file_name.rsplit_once('.') else {
                            continue;
                        };
                        let Some(extension) =
                            EXTENSIONS.iter().find(|candidate| **candidate == extension)
                        else {
                            continue;
                        };
                        // PNG is preferred when both exist: it is pixel-tuned for the size.
                        files
                            .entry(stem.to_owned())
                            .and_modify(|current| {
                                if *extension == "png" {
                                    *current = "png";
                                }
                            })
                            .or_insert(extension);
                    }
                }
                Some(ThemeDir {
                    roots: dir_roots,
                    size,
                    scale: number("Scale").unwrap_or(1).max(1),
                    min_size: number("MinSize").unwrap_or(size),
                    max_size: number("MaxSize").unwrap_or(size),
                    threshold: number("Threshold").unwrap_or(2),
                    kind,
                    files,
                })
            })
            .collect();
        Some(Self {
            name: name.to_owned(),
            inherits,
            dirs,
        })
    }

    /// Spec `LookupIcon`: exact size match first, then the closest directory.
    fn lookup(&self, name: &str, size: u32, scale: u32) -> Option<PathBuf> {
        let candidates = self
            .dirs
            .iter()
            .filter(|dir| dir.files.contains_key(name))
            .collect::<Vec<_>>();
        if let Some(path) = candidates
            .iter()
            .filter(|dir| dir.matches_size(size, scale))
            // Among matches prefer a scalable source when upscaling large icons.
            .max_by_key(|dir| (dir.kind == DirKind::Scalable && size > 48, dir.size))
            .and_then(|dir| dir.file(name))
        {
            return Some(path);
        }
        candidates
            .iter()
            .min_by_key(|dir| {
                // Ties go to the larger (downscaled) source, which looks better.
                (
                    dir.size_distance(size, scale),
                    u32::MAX - dir.size * dir.scale,
                )
            })
            .and_then(|dir| dir.file(name))
    }
}

/// Theme cache and lookup across the XDG icon base directories.
pub struct IconLookup {
    base_dirs: Vec<PathBuf>,
    themes: Mutex<HashMap<String, Option<Arc<IconTheme>>>>,
}

impl IconLookup {
    pub fn global() -> &'static Self {
        static LOOKUP: OnceLock<IconLookup> = OnceLock::new();
        LOOKUP.get_or_init(|| Self::new(default_base_dirs()))
    }

    /// Lookup over explicit base directories (each containing theme directories).
    pub fn new(base_dirs: Vec<PathBuf>) -> Self {
        Self {
            base_dirs,
            themes: Mutex::new(HashMap::new()),
        }
    }

    pub fn theme(&self, name: &str) -> Option<Arc<IconTheme>> {
        let mut themes = self
            .themes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        themes
            .entry(name.to_owned())
            .or_insert_with(|| IconTheme::load(name, &self.base_dirs).map(Arc::new))
            .clone()
    }

    pub fn has_theme(&self, name: &str) -> bool {
        self.theme(name).is_some()
    }

    /// The theme followed by its inherited themes (depth first) and then the fallbacks.
    pub fn chain(&self, name: &str) -> Vec<Arc<IconTheme>> {
        let mut chain: Vec<Arc<IconTheme>> = Vec::new();
        let mut seen = HashSet::new();
        let mut stack = vec![name.to_owned()];
        let mut push_fallbacks = true;
        while let Some(current) = stack.pop() {
            if !seen.insert(current.clone()) {
                continue;
            }
            if let Some(theme) = self.theme(&current) {
                for parent in theme.inherits.iter().rev() {
                    stack.push(parent.clone());
                }
                chain.push(theme);
            }
            if stack.is_empty() && push_fallbacks {
                push_fallbacks = false;
                stack.extend(
                    FALLBACK_THEMES
                        .iter()
                        .rev()
                        .map(|theme| (*theme).to_owned()),
                );
            }
        }
        chain
    }

    /// Spec `FindBestIcon`: each theme of the chain is searched for every name before moving
    /// to the parent theme, then unthemed icons in the base directories (`/usr/share/pixmaps`).
    pub fn find_icon(
        &self,
        theme: &str,
        names: &[String],
        size: u32,
        scale: u32,
    ) -> Option<PathBuf> {
        for name in names {
            let path = Path::new(name);
            if path.is_absolute() && path.is_file() {
                return Some(path.to_path_buf());
            }
        }
        for theme in self.chain(theme) {
            for name in names {
                if let Some(path) = theme.lookup(name, size, scale.max(1)) {
                    return Some(path);
                }
            }
        }
        names.iter().find_map(|name| {
            self.base_dirs.iter().find_map(|base| {
                EXTENSIONS
                    .iter()
                    .chain(std::iter::once(&"xpm"))
                    .map(|extension| base.join(format!("{name}.{extension}")))
                    .find(|path| path.is_file())
            })
        })
    }
}

/// `~/.icons`, `$XDG_DATA_DIRS/icons`, then `/usr/share/pixmaps`.
pub fn default_base_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home) = xdg::home_dir() {
        dirs.push(home.join(".icons"));
    }
    dirs.extend(
        xdg::all_data_dirs()
            .into_iter()
            .map(|dir| dir.join("icons")),
    );
    dirs.push(PathBuf::from("/usr/share/pixmaps"));
    dirs
}

/// Requested appearance, mirroring `explorer_model::ShellIconTheme`.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Appearance {
    Light,
    Dark,
    HighContrast,
}

impl From<explorer_model::ShellIconTheme> for Appearance {
    fn from(theme: explorer_model::ShellIconTheme) -> Self {
        match theme {
            explorer_model::ShellIconTheme::Light => Self::Light,
            explorer_model::ShellIconTheme::Dark => Self::Dark,
            explorer_model::ShellIconTheme::HighContrast => Self::HighContrast,
        }
    }
}

/// The configured desktop icon theme: GNOME settings, then KDE, then `hicolor`.
pub fn configured_theme_name() -> String {
    static NAME: OnceLock<String> = OnceLock::new();
    NAME.get_or_init(|| {
        if let Ok(name) = std::env::var("SUPEREXPLORER_ICON_THEME")
            && !name.trim().is_empty()
        {
            return name.trim().to_owned();
        }
        gsettings_string("org.gnome.desktop.interface", "icon-theme")
            .or_else(kde_icon_theme)
            .unwrap_or_else(|| "hicolor".to_owned())
    })
    .clone()
}

/// Theme to search for an appearance, preferring `<theme>-dark` for dark mode when installed.
pub fn theme_for_appearance(lookup: &IconLookup, base: &str, appearance: Appearance) -> String {
    match appearance {
        Appearance::Light => {
            // A dark-only variant configured system-wide still needs the light artwork.
            base.strip_suffix("-dark")
                .filter(|light| lookup.has_theme(light))
                .unwrap_or(base)
                .to_owned()
        }
        Appearance::Dark => {
            let dark = format!("{base}-dark");
            if !base.ends_with("-dark") && lookup.has_theme(&dark) {
                dark
            } else {
                base.to_owned()
            }
        }
        Appearance::HighContrast => {
            if lookup.has_theme("HighContrast") {
                "HighContrast".to_owned()
            } else {
                base.to_owned()
            }
        }
    }
}

pub(crate) fn gsettings_string(schema: &str, key: &str) -> Option<String> {
    let output = Command::new("gsettings")
        .args(["get", schema, key])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let value = String::from_utf8(output.stdout).ok()?;
    let value = value.trim().trim_matches('\'').trim();
    (!value.is_empty()).then(|| value.to_owned())
}

fn kde_icon_theme() -> Option<String> {
    let text = fs::read_to_string(xdg::config_home()?.join("kdeglobals")).ok()?;
    parse_ini(&text)
        .get("Icons")?
        .get("Theme")
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

/// XDG user directories (`user-dirs.dirs`) mapped to their special icon names.
pub fn special_folder_icons() -> &'static HashMap<PathBuf, &'static str> {
    static ICONS: OnceLock<HashMap<PathBuf, &'static str>> = OnceLock::new();
    ICONS.get_or_init(|| {
        let mut icons = HashMap::new();
        let Some(home) = xdg::home_dir() else {
            return icons;
        };
        let text = xdg::config_home()
            .and_then(|config| fs::read_to_string(config.join("user-dirs.dirs")).ok())
            .unwrap_or_default();
        icons.extend(parse_user_dirs(&text, &home));
        icons.insert(home, "user-home");
        icons
    })
}

fn parse_user_dirs(text: &str, home: &Path) -> Vec<(PathBuf, &'static str)> {
    text.lines()
        .filter_map(|line| {
            let (key, value) = line.trim().split_once('=')?;
            let icon = match key.trim() {
                "XDG_DESKTOP_DIR" => "user-desktop",
                "XDG_DOWNLOAD_DIR" => "folder-download",
                "XDG_TEMPLATES_DIR" => "folder-templates",
                "XDG_PUBLICSHARE_DIR" => "folder-publicshare",
                "XDG_DOCUMENTS_DIR" => "folder-documents",
                "XDG_MUSIC_DIR" => "folder-music",
                "XDG_PICTURES_DIR" => "folder-pictures",
                "XDG_VIDEOS_DIR" => "folder-videos",
                _ => return None,
            };
            let value = value.trim().trim_matches('"');
            let path = value.strip_prefix("$HOME").map_or_else(
                || PathBuf::from(value),
                |rest| home.join(rest.trim_start_matches('/')),
            );
            // Unset directories point at $HOME itself; that keeps the home icon.
            (path != home && path.is_absolute()).then_some((path, icon))
        })
        .collect()
}

/// Icon names for a file system path, most specific first, plus the detected MIME type.
pub fn icon_names_for_path(database: &MimeDatabase, path: &Path) -> (Vec<String>, String) {
    if path == Path::new("/") {
        return (
            vec!["drive-harddisk".to_owned(), "folder".to_owned()],
            mime::DIRECTORY.to_owned(),
        );
    }
    let (mime, _) = database.type_for_path(path);
    let mut names = Vec::new();
    if mime == mime::DIRECTORY {
        if let Some(icon) = special_folder_icons().get(path) {
            names.push((*icon).to_owned());
        }
        if is_trash_dir(path) {
            names.push("user-trash".to_owned());
        }
        if fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
            names.push("folder-remote".to_owned());
        }
        names.push("folder".to_owned());
        names.push("inode-directory".to_owned());
        return (names, mime);
    }
    names.extend(database.icon_names(&mime));
    if mime == mime::OCTET_STREAM || database.is_a(&mime, "application/x-executable") {
        use std::os::unix::fs::PermissionsExt;
        if fs::metadata(path).is_ok_and(|metadata| metadata.permissions().mode() & 0o111 != 0) {
            names.insert(0, "application-x-executable".to_owned());
        }
    }
    (names, mime)
}

fn is_trash_dir(path: &Path) -> bool {
    xdg::data_home().is_some_and(|data| path == data.join("Trash"))
}

/// Icon names for a MIME type when only the name is known (remote or virtual items).
pub fn icon_names_for_name(
    database: &MimeDatabase,
    file_name: &str,
    is_container: bool,
) -> Vec<String> {
    if is_container {
        return vec!["folder".to_owned()];
    }
    let mime = database
        .type_for_name(file_name)
        .unwrap_or_else(|| mime::OCTET_STREAM.to_owned());
    database.icon_names(&mime)
}

/// Minimal INI reader shared by `index.theme` and `kdeglobals`.
fn parse_ini(text: &str) -> HashMap<String, HashMap<String, String>> {
    let mut groups: HashMap<String, HashMap<String, String>> = HashMap::new();
    let mut current: Option<String> = None;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(group) = line
            .strip_prefix('[')
            .and_then(|line| line.strip_suffix(']'))
        {
            current = Some(group.to_owned());
            groups.entry(group.to_owned()).or_default();
            continue;
        }
        if let (Some(group), Some((key, value))) = (&current, line.split_once('=')) {
            groups
                .entry(group.clone())
                .or_default()
                .entry(key.trim().to_owned())
                .or_insert_with(|| value.trim().to_owned());
        }
    }
    groups
}

fn split_list(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_theme(base: &Path, name: &str, index: &str, files: &[&str]) {
        let root = base.join(name);
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("index.theme"), index).unwrap();
        for file in files {
            let path = root.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, b"x").unwrap();
        }
    }

    fn fixture() -> (tempfile::TempDir, IconLookup) {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("icons");
        write_theme(
            &base,
            "Child",
            "[Icon Theme]\nName=Child\nInherits=Parent\nDirectories=16/mimetypes,48/mimetypes,scalable/places\n\
             [16/mimetypes]\nSize=16\nType=Fixed\n[48/mimetypes]\nSize=48\nType=Fixed\n\
             [scalable/places]\nSize=64\nMinSize=8\nMaxSize=512\nType=Scalable\n",
            &[
                "16/mimetypes/text-plain.png",
                "48/mimetypes/text-plain.png",
                "48/mimetypes/text-plain.svg",
                "scalable/places/folder.svg",
            ],
        );
        write_theme(
            &base,
            "Parent",
            "[Icon Theme]\nName=Parent\nDirectories=32/mimetypes\n[32/mimetypes]\nSize=32\nThreshold=4\n",
            &[
                "32/mimetypes/image-x-generic.png",
                "32/mimetypes/text-plain.png",
            ],
        );
        write_theme(
            &base,
            "hicolor",
            "[Icon Theme]\nName=Hicolor\nDirectories=48/apps\n[48/apps]\nSize=48\nType=Fixed\n",
            &["48/apps/app.png"],
        );
        write_theme(
            &base,
            "Child-dark",
            "[Icon Theme]\nName=Child dark\nInherits=Child\nDirectories=\n",
            &[],
        );
        let pixmaps = dir.path().join("pixmaps");
        fs::create_dir_all(&pixmaps).unwrap();
        fs::write(pixmaps.join("legacy.xpm"), b"x").unwrap();
        let lookup = IconLookup::new(vec![base, pixmaps]);
        (dir, lookup)
    }

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn exact_size_then_closest_directory_wins() {
        let (_dir, lookup) = fixture();
        let exact = lookup
            .find_icon("Child", &names(&["text-plain"]), 16, 1)
            .unwrap();
        assert!(exact.ends_with("16/mimetypes/text-plain.png"));
        let closest = lookup
            .find_icon("Child", &names(&["text-plain"]), 40, 1)
            .unwrap();
        assert!(
            closest.ends_with("48/mimetypes/text-plain.png"),
            "{closest:?}"
        );
        let scalable = lookup
            .find_icon("Child", &names(&["folder"]), 256, 1)
            .unwrap();
        assert!(scalable.ends_with("scalable/places/folder.svg"));
    }

    #[test]
    fn current_theme_names_are_tried_before_inherited_themes() {
        let (_dir, lookup) = fixture();
        // Child has text-plain; even though image-x-generic is listed first, Child's
        // own match for the second name is not chosen over Parent's first name.
        let found = lookup
            .find_icon("Child", &names(&["image-x-generic", "text-plain"]), 32, 1)
            .unwrap();
        assert!(
            found.ends_with("48/mimetypes/text-plain.png")
                || found.ends_with("16/mimetypes/text-plain.png")
        );
        let inherited = lookup
            .find_icon("Child", &names(&["image-x-generic"]), 32, 1)
            .unwrap();
        assert!(inherited.ends_with("32/mimetypes/image-x-generic.png"));
        let fallback = lookup.find_icon("Child", &names(&["app"]), 48, 1).unwrap();
        assert!(fallback.ends_with("hicolor/48/apps/app.png"));
        let unthemed = lookup
            .find_icon("Child", &names(&["legacy"]), 48, 1)
            .unwrap();
        assert!(unthemed.ends_with("pixmaps/legacy.xpm"));
        assert!(
            lookup
                .find_icon("Missing", &names(&["nothing"]), 48, 1)
                .is_none()
        );
    }

    #[test]
    fn appearance_selects_dark_variant_only_when_installed() {
        let (_dir, lookup) = fixture();
        assert_eq!(
            theme_for_appearance(&lookup, "Child", Appearance::Dark),
            "Child-dark"
        );
        assert_eq!(
            theme_for_appearance(&lookup, "Parent", Appearance::Dark),
            "Parent"
        );
        assert_eq!(
            theme_for_appearance(&lookup, "Child-dark", Appearance::Light),
            "Child"
        );
        let chain = lookup.chain("Child-dark");
        let chain = chain
            .iter()
            .map(|theme| theme.name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(chain, ["Child-dark", "Child", "Parent", "hicolor"]);
    }

    #[test]
    fn user_dirs_map_to_special_icons() {
        let home = Path::new("/home/test");
        let parsed = parse_user_dirs(
            "# comment\nXDG_DESKTOP_DIR=\"$HOME/桌面\"\nXDG_MUSIC_DIR=\"/data/music\"\nXDG_VIDEOS_DIR=\"$HOME/\"\n",
            home,
        );
        assert_eq!(
            parsed,
            vec![
                (PathBuf::from("/home/test/桌面"), "user-desktop"),
                (PathBuf::from("/data/music"), "folder-music"),
            ]
        );
    }

    #[test]
    fn installed_system_theme_resolves_common_icons() {
        let lookup = IconLookup::global();
        if !lookup.has_theme("hicolor") || !lookup.has_theme("Adwaita") {
            return;
        }
        let theme = configured_theme_name();
        for name in ["folder", "text-x-generic", "image-x-generic"] {
            assert!(
                lookup.find_icon(&theme, &names(&[name]), 32, 1).is_some(),
                "{theme} should resolve {name}"
            );
        }
        let (folder_names, mime) = icon_names_for_path(MimeDatabase::global(), Path::new("/tmp"));
        assert_eq!(mime, mime::DIRECTORY);
        assert!(folder_names.contains(&"folder".to_owned()));
    }
}
