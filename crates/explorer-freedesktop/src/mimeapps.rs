//! MIME Applications Associations Specification: `mimeapps.list` defaults, added and removed
//! associations, plus the legacy `defaults.list` and `mimeinfo.cache` as lowest priority.

use std::collections::HashSet;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use crate::desktop_entry::{DesktopEntry, split_list};
use crate::xdg;

const DEFAULT_GROUP: &str = "Default Applications";
const ADDED_GROUP: &str = "Added Associations";
const REMOVED_GROUP: &str = "Removed Associations";
const CACHE_GROUP: &str = "MIME Cache";

/// `mime -> desktop ids` pairs of one group, in file order.
type Group = Vec<(String, Vec<String>)>;

/// The three groups of one association file.
#[derive(Clone, Debug, Default)]
struct ListFile {
    defaults: Group,
    added: Group,
    removed: Group,
}

fn lookup<'a>(group: &'a Group, mime: &str) -> &'a [String] {
    group
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(mime))
        .map_or(&[], |(_, ids)| ids.as_slice())
}

/// Parse the groups of an association file; returns `(group name, entries)` pairs.
fn parse_groups(text: &str) -> Vec<(String, Group)> {
    let mut groups: Vec<(String, Group)> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(header) = line.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
            groups.push((header.to_owned(), Vec::new()));
            continue;
        }
        let (Some((_, entries)), Some((key, value))) = (groups.last_mut(), line.split_once('='))
        else {
            continue;
        };
        let key = key.trim();
        if key.is_empty() {
            continue;
        }
        let ids = split_list(value.trim());
        match entries.iter_mut().find(|(k, _)| k == key) {
            Some((_, existing)) => existing.extend(ids),
            None => entries.push((key.to_owned(), ids)),
        }
    }
    groups
}

fn read_list_file(path: &Path) -> Option<ListFile> {
    let text = fs::read_to_string(path).ok()?;
    let mut file = ListFile::default();
    for (name, entries) in parse_groups(&text) {
        let target = match name.as_str() {
            DEFAULT_GROUP => &mut file.defaults,
            ADDED_GROUP => &mut file.added,
            REMOVED_GROUP => &mut file.removed,
            _ => continue,
        };
        target.extend(entries);
    }
    Some(file)
}

/// Where association data is read from, most important first.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchPaths {
    /// `mimeapps.list` and `$desktop-mimeapps.list` files.
    pub lists: Vec<PathBuf>,
    /// Legacy `applications/defaults.list` files.
    pub legacy_defaults: Vec<PathBuf>,
    /// `applications/mimeinfo.cache` files.
    pub caches: Vec<PathBuf>,
}

impl SearchPaths {
    /// Search paths from the XDG environment and `$XDG_CURRENT_DESKTOP`.
    pub fn from_env() -> Self {
        Self::for_dirs(
            xdg::config_home().as_deref(),
            &xdg::config_dirs(),
            xdg::data_home().as_deref(),
            &xdg::data_dirs(),
            &xdg::current_desktops(),
        )
    }

    /// Search paths for explicit base directories and desktop names.
    pub fn for_dirs(
        config_home: Option<&Path>,
        config_dirs: &[PathBuf],
        data_home: Option<&Path>,
        data_dirs: &[PathBuf],
        desktops: &[String],
    ) -> Self {
        let mut lists = Vec::new();
        let mut push_dir = |dir: &Path| {
            for desktop in desktops {
                lists.push(dir.join(format!("{}-mimeapps.list", desktop.to_ascii_lowercase())));
            }
            lists.push(dir.join("mimeapps.list"));
        };
        for dir in config_home
            .into_iter()
            .chain(config_dirs.iter().map(PathBuf::as_path))
        {
            push_dir(dir);
        }
        let app_dirs = data_home
            .into_iter()
            .chain(data_dirs.iter().map(PathBuf::as_path))
            .map(|dir| dir.join("applications"))
            .collect::<Vec<_>>();
        for dir in &app_dirs {
            push_dir(dir);
        }
        Self {
            lists,
            legacy_defaults: app_dirs
                .iter()
                .map(|dir| dir.join("defaults.list"))
                .collect(),
            caches: app_dirs
                .iter()
                .map(|dir| dir.join("mimeinfo.cache"))
                .collect(),
        }
    }
}

/// Loaded MIME/application associations.
#[derive(Clone, Debug, Default)]
pub struct Associations {
    /// Association files, most important first (legacy `defaults.list` last).
    files: Vec<ListFile>,
    /// Merged `mimeinfo.cache` contents.
    cache: Group,
    /// Lower-cased current desktop names for `OnlyShowIn`/`NotShowIn`.
    desktops: Vec<String>,
}

/// Resolved associations for one MIME type.
struct Resolved<'a> {
    defaults: Vec<&'a str>,
    added: Vec<&'a str>,
    removed: HashSet<&'a str>,
}

impl Associations {
    /// Load from the XDG directories for the current desktop.
    pub fn load() -> Self {
        Self::load_from(&SearchPaths::from_env(), xdg::current_desktops())
    }

    /// Load from explicit paths; missing files are skipped.
    pub fn load_from(paths: &SearchPaths, desktops: Vec<String>) -> Self {
        let mut files = paths
            .lists
            .iter()
            .filter_map(|path| read_list_file(path))
            .collect::<Vec<_>>();
        for path in &paths.legacy_defaults {
            if let Ok(text) = fs::read_to_string(path) {
                let defaults = parse_groups(&text)
                    .into_iter()
                    .filter(|(name, _)| name == DEFAULT_GROUP)
                    .flat_map(|(_, entries)| entries)
                    .collect();
                files.push(ListFile {
                    defaults,
                    ..ListFile::default()
                });
            }
        }
        let mut cache: Group = Vec::new();
        for path in &paths.caches {
            let Ok(text) = fs::read_to_string(path) else {
                continue;
            };
            for (name, entries) in parse_groups(&text) {
                if name != CACHE_GROUP {
                    continue;
                }
                for (mime, ids) in entries {
                    match cache
                        .iter_mut()
                        .find(|(k, _)| k.eq_ignore_ascii_case(&mime))
                    {
                        Some((_, existing)) => {
                            for id in ids {
                                if !existing.contains(&id) {
                                    existing.push(id);
                                }
                            }
                        }
                        None => cache.push((mime, ids)),
                    }
                }
            }
        }
        Self {
            files,
            cache,
            desktops,
        }
    }

    fn resolve(&self, mime: &str) -> Resolved<'_> {
        let mut removed = HashSet::new();
        let mut defaults = Vec::new();
        let mut added = Vec::new();
        for file in &self.files {
            for id in lookup(&file.added, mime) {
                if !removed.contains(id.as_str()) && !added.contains(&id.as_str()) {
                    added.push(id.as_str());
                }
            }
            removed.extend(lookup(&file.removed, mime).iter().map(String::as_str));
            for id in lookup(&file.defaults, mime) {
                if !removed.contains(id.as_str()) && !defaults.contains(&id.as_str()) {
                    defaults.push(id.as_str());
                }
            }
        }
        Resolved {
            defaults,
            added,
            removed,
        }
    }

    /// An installed application usable as a default: launchable and `TryExec` passes.
    fn usable<'a>(apps: &'a [DesktopEntry], id: &str) -> Option<&'a DesktopEntry> {
        apps.iter()
            .find(|app| app.id == id)
            .filter(|app| app.is_launchable() && app.try_exec_ok())
    }

    fn listable(&self, app: &DesktopEntry) -> bool {
        app.is_launchable() && app.try_exec_ok() && app.is_visible_in(&self.desktops)
    }

    /// Applications declaring `mime` in `MimeType=`, `mimeinfo.cache` order first.
    fn supporting<'a>(&self, mime: &str, apps: &'a [DesktopEntry]) -> Vec<&'a DesktopEntry> {
        let mut out: Vec<&DesktopEntry> = Vec::new();
        for id in lookup(&self.cache, mime) {
            if let Some(app) = apps.iter().find(|app| &app.id == id)
                && app.supports_mime(mime)
                && !out.iter().any(|seen| seen.id == app.id)
            {
                out.push(app);
            }
        }
        for app in apps {
            if app.supports_mime(mime) && !out.iter().any(|seen| seen.id == app.id) {
                out.push(app);
            }
        }
        out
    }

    /// Default application for the first type in `mime_chain` (the type itself followed by its
    /// parents, nearest first) that has one: the first installed, non-removed `Default
    /// Applications` entry, else the first added association, else an application declaring the
    /// type (`mimeinfo.cache` order first).
    pub fn default_app<'a>(
        &self,
        mime_chain: &[String],
        apps: &'a [DesktopEntry],
    ) -> Option<&'a DesktopEntry> {
        mime_chain
            .iter()
            .find_map(|mime| self.default_for(mime, apps))
    }

    fn default_for<'a>(&self, mime: &str, apps: &'a [DesktopEntry]) -> Option<&'a DesktopEntry> {
        let resolved = self.resolve(mime);
        resolved
            .defaults
            .iter()
            .chain(&resolved.added)
            .find_map(|id| Self::usable(apps, id))
            .or_else(|| {
                self.supporting(mime, apps)
                    .into_iter()
                    .find(|app| !resolved.removed.contains(app.id.as_str()) && self.listable(app))
            })
    }

    /// "Open with" candidates: the default application first, then for each type in
    /// `mime_chain` its defaults, added associations and declaring applications. Duplicates,
    /// removed associations, hidden entries, failing `TryExec` and `OnlyShowIn`/`NotShowIn`
    /// mismatches are dropped; `NoDisplay` entries are kept.
    pub fn candidates<'a>(
        &self,
        mime_chain: &[String],
        apps: &'a [DesktopEntry],
    ) -> Vec<&'a DesktopEntry> {
        let mut out: Vec<&DesktopEntry> = Vec::new();
        let push = |app: &'a DesktopEntry, out: &mut Vec<&'a DesktopEntry>| {
            if self.listable(app) && !out.iter().any(|seen| seen.id == app.id) {
                out.push(app);
            }
        };
        if let Some(default) = self.default_app(mime_chain, apps) {
            push(default, &mut out);
        }
        for mime in mime_chain {
            let resolved = self.resolve(mime);
            for id in resolved.defaults.iter().chain(&resolved.added) {
                if let Some(app) = apps.iter().find(|app| app.id == *id) {
                    push(app, &mut out);
                }
            }
            for app in self.supporting(mime, apps) {
                if !resolved.removed.contains(app.id.as_str()) {
                    push(app, &mut out);
                }
            }
        }
        out
    }
}

/// Make `desktop_id` the default for `mime` in `$XDG_CONFIG_HOME/mimeapps.list`.
///
/// # Errors
/// The config home is unknown or the file cannot be read or written.
pub fn set_default(mime: &str, desktop_id: &str) -> io::Result<()> {
    let config = xdg::config_home()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no XDG config home"))?;
    set_default_in(&config.join("mimeapps.list"), mime, desktop_id)
}

/// A section of a list file kept as raw lines (header line first, if any).
struct Section {
    name: Option<String>,
    lines: Vec<String>,
}

fn split_sections(text: &str) -> Vec<Section> {
    let mut sections = vec![Section {
        name: None,
        lines: Vec::new(),
    }];
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(name) = trimmed.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
            sections.push(Section {
                name: Some(name.to_owned()),
                lines: vec![line.to_owned()],
            });
        } else if let Some(last) = sections.last_mut() {
            last.lines.push(line.to_owned());
        }
    }
    sections
}

fn line_key(line: &str) -> Option<&str> {
    let trimmed = line.trim_start();
    if trimmed.starts_with('#') {
        return None;
    }
    trimmed.split_once('=').map(|(key, _)| key.trim())
}

fn list_line(mime: &str, ids: &[String]) -> String {
    let mut line = format!("{mime}=");
    for id in ids {
        line.push_str(&id.replace(';', "\\;"));
        line.push(';');
    }
    line
}

/// Index of the section named `name`, appending an empty one when missing.
fn section_index(sections: &mut Vec<Section>, name: &str) -> usize {
    if let Some(index) = sections
        .iter()
        .position(|s| s.name.as_deref() == Some(name))
    {
        return index;
    }
    if let Some(last) = sections.last_mut()
        && last
            .lines
            .last()
            .is_some_and(|line| !line.trim().is_empty())
    {
        last.lines.push(String::new());
    }
    sections.push(Section {
        name: Some(name.to_owned()),
        lines: vec![format!("[{name}]")],
    });
    sections.len() - 1
}

/// Replace (or insert, before trailing blank lines) the `mime` key of a section. `None` removes it.
fn set_key(section: &mut Section, mime: &str, line: Option<String>) {
    let position = section
        .lines
        .iter()
        .position(|existing| line_key(existing) == Some(mime));
    match (position, line) {
        (Some(index), Some(line)) => section.lines[index] = line,
        (Some(index), None) => {
            section.lines.remove(index);
        }
        (None, Some(line)) => {
            let insert_at = section
                .lines
                .iter()
                .rposition(|existing| !existing.trim().is_empty())
                .map_or(section.lines.len(), |index| index + 1);
            section.lines.insert(insert_at, line);
        }
        (None, None) => {}
    }
}

fn key_values(section: &Section, mime: &str) -> Vec<String> {
    section
        .lines
        .iter()
        .find(|line| line_key(line) == Some(mime))
        .and_then(|line| line.split_once('='))
        .map(|(_, value)| split_list(value.trim()))
        .unwrap_or_default()
}

/// [`set_default`] for an explicit `mimeapps.list` path. Other groups, keys and comments are
/// preserved; the file is replaced atomically through a temporary file.
///
/// # Errors
/// The file cannot be read, or the directory or temporary file cannot be written.
pub fn set_default_in(path: &Path, mime: &str, desktop_id: &str) -> io::Result<()> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error),
    };
    let mut sections = split_sections(&text);
    let id = desktop_id.to_owned();

    let index = section_index(&mut sections, DEFAULT_GROUP);
    set_key(
        &mut sections[index],
        mime,
        Some(list_line(mime, std::slice::from_ref(&id))),
    );

    let index = section_index(&mut sections, ADDED_GROUP);
    let mut added = key_values(&sections[index], mime);
    added.retain(|existing| existing != &id);
    added.insert(0, id.clone());
    set_key(&mut sections[index], mime, Some(list_line(mime, &added)));

    if let Some(index) = sections
        .iter()
        .position(|s| s.name.as_deref() == Some(REMOVED_GROUP))
    {
        let mut removed = key_values(&sections[index], mime);
        if removed.contains(&id) {
            removed.retain(|existing| existing != &id);
            let line = (!removed.is_empty()).then(|| list_line(mime, &removed));
            set_key(&mut sections[index], mime, line);
        }
    }

    let mut out = String::with_capacity(text.len() + 128);
    for line in sections.iter().flat_map(|section| &section.lines) {
        out.push_str(line);
        out.push('\n');
    }

    let dir = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(dir)?;
    let file_name = path
        .file_name()
        .map_or_else(|| "mimeapps.list".into(), |name| name.to_string_lossy());
    let temp = dir.join(format!(".{file_name}.{}.tmp", std::process::id()));
    let result = (|| {
        let mut file = fs::File::create(&temp)?;
        file.write_all(out.as_bytes())?;
        file.sync_all()?;
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(id: &str, mimes: &str) -> DesktopEntry {
        app_with(id, mimes, "")
    }

    fn app_with(id: &str, mimes: &str, extra: &str) -> DesktopEntry {
        DesktopEntry::parse_with_locale(
            &format!("[Desktop Entry]\nType=Application\nName={id}\nExec=true %f\nMimeType={mimes}\n{extra}"),
            id,
            Path::new(""),
            None,
        )
        .unwrap()
    }

    fn chain(types: &[&str]) -> Vec<String> {
        types.iter().map(|&t| t.to_owned()).collect()
    }

    fn ids(apps: &[&DesktopEntry]) -> Vec<String> {
        apps.iter().map(|app| app.id.clone()).collect()
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        paths: SearchPaths,
    }

    /// user list, gnome system list, legacy defaults.list, mimeinfo.cache.
    fn fixture(user: &str, system: &str, legacy: &str, cache: &str) -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let config_home = root.join("config");
        let config_dirs = vec![root.join("etcxdg")];
        let data_home = root.join("data");
        let data_dirs = vec![root.join("usr")];
        let paths = SearchPaths::for_dirs(
            Some(&config_home),
            &config_dirs,
            Some(&data_home),
            &data_dirs,
            &["gnome".to_owned()],
        );
        let write = |path: PathBuf, text: &str| {
            if !text.is_empty() {
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, text).unwrap();
            }
        };
        write(config_home.join("mimeapps.list"), user);
        write(config_dirs[0].join("gnome-mimeapps.list"), system);
        write(root.join("usr/applications/defaults.list"), legacy);
        write(root.join("usr/applications/mimeinfo.cache"), cache);
        Fixture { _dir: dir, paths }
    }

    #[test]
    fn search_path_order() {
        let paths = SearchPaths::for_dirs(
            Some(Path::new("/c")),
            &["/cd".into()],
            Some(Path::new("/d")),
            &["/dd".into()],
            &["ubuntu".to_owned(), "GNOME".to_owned()],
        );
        let lists = paths
            .lists
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert_eq!(
            lists,
            [
                "/c/ubuntu-mimeapps.list",
                "/c/gnome-mimeapps.list",
                "/c/mimeapps.list",
                "/cd/ubuntu-mimeapps.list",
                "/cd/gnome-mimeapps.list",
                "/cd/mimeapps.list",
                "/d/applications/ubuntu-mimeapps.list",
                "/d/applications/gnome-mimeapps.list",
                "/d/applications/mimeapps.list",
                "/dd/applications/ubuntu-mimeapps.list",
                "/dd/applications/gnome-mimeapps.list",
                "/dd/applications/mimeapps.list",
            ]
        );
        assert_eq!(
            paths.caches[1],
            PathBuf::from("/dd/applications/mimeinfo.cache")
        );
    }

    #[test]
    fn defaults_added_removed_and_fallbacks() {
        let fx = fixture(
            "[Default Applications]\ntext/plain=missing.desktop;editor.desktop;\n\
             [Removed Associations]\ntext/plain=viewer.desktop;\nimage/png=paint.desktop;\n",
            "[Default Applications]\ntext/plain=viewer.desktop;\nimage/png=paint.desktop;\n\
             [Added Associations]\ntext/plain=viewer.desktop;other.desktop;\n",
            "[Default Applications]\ntext/html=browser.desktop\n",
            "[MIME Cache]\ntext/plain=b.desktop;a.desktop;\n",
        );
        let apps = vec![
            app("a.desktop", "text/plain;"),
            app("b.desktop", "text/plain;"),
            app("editor.desktop", "text/plain;"),
            app("viewer.desktop", "text/plain;image/png;"),
            app("other.desktop", ""),
            app("paint.desktop", "image/png;"),
            app("browser.desktop", "text/html;"),
            app("hidden.desktop", "text/plain;"),
        ];
        let assoc = Associations::load_from(&fx.paths, vec!["gnome".into()]);

        assert_eq!(
            assoc
                .default_app(&chain(&["text/plain"]), &apps)
                .unwrap()
                .id,
            "editor.desktop"
        );
        // paint is removed for image/png by the user file; viewer still declares it.
        assert_eq!(
            assoc.default_app(&chain(&["image/png"]), &apps).unwrap().id,
            "viewer.desktop"
        );
        assert_eq!(
            assoc.default_app(&chain(&["text/html"]), &apps).unwrap().id,
            "browser.desktop"
        );
        // Parent fallback: nothing for text/x-c, so text/plain's default is used.
        assert_eq!(
            assoc
                .default_app(&chain(&["text/x-c", "text/plain"]), &apps)
                .unwrap()
                .id,
            "editor.desktop"
        );
        assert!(
            assoc
                .default_app(&chain(&["application/x-none"]), &apps)
                .is_none()
        );

        let candidates = assoc.candidates(&chain(&["text/plain"]), &apps);
        // editor (default), other (added, viewer removed), then cache order b, a, then rest.
        assert_eq!(
            ids(&candidates),
            [
                "editor.desktop",
                "other.desktop",
                "b.desktop",
                "a.desktop",
                "hidden.desktop"
            ]
        );
    }

    #[test]
    fn mimeinfo_cache_orders_declared_apps() {
        let fx = fixture("", "", "", "[MIME Cache]\nimage/png=b.desktop;a.desktop;\n");
        let apps = vec![
            app("a.desktop", "image/png;"),
            app("b.desktop", "image/png;"),
        ];
        let assoc = Associations::load_from(&fx.paths, Vec::new());
        assert_eq!(
            assoc.default_app(&chain(&["image/png"]), &apps).unwrap().id,
            "b.desktop"
        );
    }

    #[test]
    fn candidates_filter_and_parent_types() {
        let fx = fixture("", "", "", "");
        let apps = vec![
            app_with("kde-only.desktop", "text/x-c;", "OnlyShowIn=KDE;\n"),
            app_with("nodisplay.desktop", "text/x-c;", "NoDisplay=true\n"),
            app_with(
                "badtry.desktop",
                "text/x-c;",
                "TryExec=no-such-program-xyz\n",
            ),
            app("plain.desktop", "text/plain;"),
            app("c.desktop", "text/x-c;"),
        ];
        let assoc = Associations::load_from(&fx.paths, vec!["gnome".into()]);
        let candidates = assoc.candidates(&chain(&["text/x-c", "text/plain"]), &apps);
        assert_eq!(
            ids(&candidates),
            ["nodisplay.desktop", "c.desktop", "plain.desktop"]
        );
    }

    #[test]
    fn set_default_preserves_and_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/mimeapps.list");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let original = "# my comment\n[Default Applications]\nimage/png=paint.desktop;\n\
                        text/plain=old.desktop;\n\n[Added Associations]\n\
                        text/plain=x.desktop;new.desktop;\n\n[Removed Associations]\n\
                        text/plain=new.desktop;y.desktop;\nimage/png=new.desktop;\n\n\
                        [Custom]\nfoo=bar\n";
        fs::write(&path, original).unwrap();
        set_default_in(&path, "text/plain", "new.desktop").unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert_eq!(
            text,
            "# my comment\n[Default Applications]\nimage/png=paint.desktop;\n\
             text/plain=new.desktop;\n\n[Added Associations]\n\
             text/plain=new.desktop;x.desktop;\n\n[Removed Associations]\n\
             text/plain=y.desktop;\nimage/png=new.desktop;\n\n[Custom]\nfoo=bar\n"
        );
        let paths = SearchPaths {
            lists: vec![path.clone()],
            ..SearchPaths::default()
        };
        let apps = vec![app("new.desktop", ""), app("old.desktop", "text/plain;")];
        let assoc = Associations::load_from(&paths, Vec::new());
        assert_eq!(
            assoc
                .default_app(&chain(&["text/plain"]), &apps)
                .unwrap()
                .id,
            "new.desktop"
        );
        assert!(
            dir.path().join("sub").read_dir().unwrap().count() == 1,
            "temp file left behind"
        );
    }

    #[test]
    fn set_default_creates_file_and_groups() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cfg/mimeapps.list");
        set_default_in(&path, "image/png", "a.desktop").unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "[Default Applications]\nimage/png=a.desktop;\n\n[Added Associations]\nimage/png=a.desktop;\n"
        );
        set_default_in(&path, "image/png", "b.desktop").unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "[Default Applications]\nimage/png=b.desktop;\n\n[Added Associations]\n\
             image/png=b.desktop;a.desktop;\n"
        );
    }
}
