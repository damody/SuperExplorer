//! Desktop Entry Specification parsing (`*.desktop` files).
//!
//! Only the `[Desktop Entry]` group is read. Localized keys (`Name[zh_TW]=`) are matched against
//! the message locale following the specification's fallback order, string values are unescaped,
//! and the `Exec` key can be expanded into argument vectors ready to spawn.

use std::collections::HashSet;
use std::env;
use std::fmt::{self, Write as _};
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use crate::launch::{find_in_path, is_executable};
use crate::xdg;

/// The `Type=` of a desktop entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EntryKind {
    Application,
    Link,
    Directory,
    /// Missing or unrecognised `Type=`.
    Unknown,
}

/// One parsed desktop entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopEntry {
    /// Desktop file id, for example `org.gnome.TextEditor.desktop`; files in subdirectories of
    /// `applications/` join the path components with `-` (`kde/foo.desktop` → `kde-foo.desktop`).
    pub id: String,
    /// Path of the `.desktop` file (may be empty for entries parsed from memory).
    pub path: PathBuf,
    /// `Name`, localized for the message locale.
    pub name: String,
    /// `Name` without localization.
    pub untranslated_name: String,
    /// `GenericName`, localized.
    pub generic_name: Option<String>,
    /// `Comment`, localized.
    pub comment: Option<String>,
    /// `Icon` (an icon theme name or an absolute path), localized.
    pub icon: Option<String>,
    /// `Exec`, with the string escapes already resolved (quoting is still present).
    pub exec: Option<String>,
    /// `TryExec`.
    pub try_exec: Option<String>,
    /// `Path`: working directory to run the program in.
    pub working_dir: Option<PathBuf>,
    /// `URL` of a `Type=Link` entry.
    pub url: Option<String>,
    pub terminal: bool,
    pub no_display: bool,
    pub hidden: bool,
    pub mime_types: Vec<String>,
    pub only_show_in: Vec<String>,
    pub not_show_in: Vec<String>,
    pub kind: EntryKind,
    pub startup_wm_class: Option<String>,
    pub categories: Vec<String>,
    /// `Keywords`, localized.
    pub keywords: Vec<String>,
}

/// Why an `Exec` value could not be expanded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExecError {
    /// The entry has no `Exec` key.
    NoExec,
    /// `Exec` expanded to no program.
    Empty,
    /// A double-quoted argument is not closed.
    UnterminatedQuote,
}

impl fmt::Display for ExecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoExec => f.write_str("desktop entry has no Exec key"),
            Self::Empty => f.write_str("desktop entry Exec is empty"),
            Self::UnterminatedQuote => f.write_str("desktop entry Exec has an unterminated quote"),
        }
    }
}

impl std::error::Error for ExecError {}

/// The message locale from `LC_ALL`, `LC_MESSAGES`, then `LANG` (first non-empty one).
pub fn message_locale() -> Option<String> {
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .find_map(|name| env::var(name).ok().filter(|value| !value.is_empty()))
}

/// Locale names to try for a `Key[locale]`, best first, per the specification:
/// `lang_COUNTRY@MODIFIER`, `lang_COUNTRY`, `lang@MODIFIER`, `lang`. The encoding is dropped.
pub fn locale_candidates(locale: &str) -> Vec<String> {
    let (rest, modifier) = match locale.split_once('@') {
        Some((rest, modifier)) => (rest, Some(modifier)),
        None => (locale, None),
    };
    let rest = rest.split_once('.').map_or(rest, |(head, _)| head);
    let (lang, country) = match rest.split_once('_') {
        Some((lang, country)) => (lang, Some(country)),
        None => (rest, None),
    };
    if lang.is_empty() || lang == "C" || lang == "POSIX" {
        return Vec::new();
    }
    let mut out = Vec::new();
    if let (Some(country), Some(modifier)) = (country, modifier) {
        out.push(format!("{lang}_{country}@{modifier}"));
    }
    if let Some(country) = country {
        out.push(format!("{lang}_{country}"));
    }
    if let Some(modifier) = modifier {
        out.push(format!("{lang}@{modifier}"));
    }
    out.push(lang.to_owned());
    out
}

/// Resolve the string escapes `\s \n \t \r \\` (and `\;`) of a desktop file value.
pub(crate) fn unescape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('s') => out.push(' '),
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('\\') | None => out.push('\\'),
            Some(';') => out.push(';'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
        }
    }
    out
}

/// Split a `;`-separated list value (`\;` is a literal semicolon) and unescape each element.
/// Empty elements are dropped.
pub(crate) fn split_list(value: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some(';') => current.push(';'),
                Some(next) => {
                    current.push('\\');
                    current.push(next);
                }
                None => current.push('\\'),
            },
            ';' => {
                let item = unescape(&current);
                if !item.is_empty() {
                    out.push(item);
                }
                current.clear();
            }
            other => current.push(other),
        }
    }
    let item = unescape(&current);
    if !item.is_empty() {
        out.push(item);
    }
    out
}

/// One key with its best localized value so far (rank: lower is better).
struct LocalizedValue {
    raw: String,
    rank: usize,
}

/// Raw key/value pairs of the `[Desktop Entry]` group with locale selection applied.
struct RawGroup {
    candidates: Vec<String>,
    values: Vec<(String, LocalizedValue)>,
    untranslated: Vec<(String, String)>,
}

impl RawGroup {
    fn insert(&mut self, key: &str, locale: Option<&str>, raw: &str) {
        let rank = match locale {
            None => {
                if !self
                    .untranslated
                    .iter()
                    .any(|(existing, _)| existing == key)
                {
                    self.untranslated.push((key.to_owned(), raw.to_owned()));
                }
                self.candidates.len()
            }
            Some(locale) => match self.candidates.iter().position(|c| c == locale) {
                Some(rank) => rank,
                None => return,
            },
        };
        if let Some((_, existing)) = self.values.iter_mut().find(|(k, _)| k == key) {
            if rank < existing.rank {
                *existing = LocalizedValue {
                    raw: raw.to_owned(),
                    rank,
                };
            }
        } else {
            self.values.push((
                key.to_owned(),
                LocalizedValue {
                    raw: raw.to_owned(),
                    rank,
                },
            ));
        }
    }

    fn raw(&self, key: &str) -> Option<&str> {
        self.values
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, value)| value.raw.as_str())
    }

    fn string(&self, key: &str) -> Option<String> {
        self.raw(key).map(unescape)
    }

    fn untranslated(&self, key: &str) -> Option<String> {
        self.untranslated
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, raw)| unescape(raw))
    }

    fn boolean(&self, key: &str) -> bool {
        self.raw(key).is_some_and(|value| value.trim() == "true")
    }

    fn list(&self, key: &str) -> Vec<String> {
        self.raw(key).map(split_list).unwrap_or_default()
    }
}

fn parse_raw_group(text: &str, locale: Option<&str>) -> Option<RawGroup> {
    let mut group = RawGroup {
        candidates: locale.map(locale_candidates).unwrap_or_default(),
        values: Vec::new(),
        untranslated: Vec::new(),
    };
    let mut in_entry = false;
    let mut seen_entry = false;
    for line in text.lines() {
        let line = line.trim_start();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(header) = line.strip_prefix('[') {
            let name = header.trim_end().strip_suffix(']').unwrap_or(header);
            if in_entry {
                // The [Desktop Entry] group is complete; later groups are actions etc.
                break;
            }
            in_entry = name == "Desktop Entry";
            seen_entry |= in_entry;
            continue;
        }
        if !in_entry {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim_end();
        let value = value.trim_start();
        let (key, key_locale) = match key.split_once('[') {
            Some((base, rest)) => (base, Some(rest.strip_suffix(']').unwrap_or(rest))),
            None => (key, None),
        };
        group.insert(key, key_locale, value);
    }
    seen_entry.then_some(group)
}

impl DesktopEntry {
    /// Parse a desktop file using the process message locale.
    pub fn parse(text: &str, id: &str, path: &Path) -> Option<Self> {
        Self::parse_with_locale(text, id, path, message_locale().as_deref())
    }

    /// Parse a desktop file with an explicit locale (for example `zh_TW.UTF-8`). Returns `None`
    /// when the text has no `[Desktop Entry]` group.
    pub fn parse_with_locale(
        text: &str,
        id: &str,
        path: &Path,
        locale: Option<&str>,
    ) -> Option<Self> {
        let group = parse_raw_group(text, locale)?;
        let kind = match group.raw("Type").map(str::trim) {
            Some("Application") => EntryKind::Application,
            Some("Link") => EntryKind::Link,
            Some("Directory") => EntryKind::Directory,
            _ => EntryKind::Unknown,
        };
        let untranslated_name = group.untranslated("Name").unwrap_or_default();
        let non_empty = |value: Option<String>| value.filter(|value| !value.is_empty());
        Some(Self {
            id: id.to_owned(),
            path: path.to_path_buf(),
            name: group
                .string("Name")
                .unwrap_or_else(|| untranslated_name.clone()),
            untranslated_name,
            generic_name: non_empty(group.string("GenericName")),
            comment: non_empty(group.string("Comment")),
            icon: non_empty(group.string("Icon")),
            exec: non_empty(group.string("Exec")),
            try_exec: non_empty(group.string("TryExec")),
            working_dir: non_empty(group.string("Path")).map(PathBuf::from),
            url: non_empty(group.string("URL")),
            terminal: group.boolean("Terminal"),
            no_display: group.boolean("NoDisplay"),
            hidden: group.boolean("Hidden"),
            mime_types: group.list("MimeType"),
            only_show_in: group.list("OnlyShowIn"),
            not_show_in: group.list("NotShowIn"),
            kind,
            startup_wm_class: non_empty(group.string("StartupWMClass")),
            categories: group.list("Categories"),
            keywords: group.list("Keywords"),
        })
    }

    /// Read and parse a desktop file from disk.
    pub fn load(path: &Path, id: &str) -> Option<Self> {
        let text = fs::read_to_string(path).ok()?;
        Self::parse(&text, id, path)
    }

    /// Whether `MimeType=` lists `mime` (ASCII case-insensitive).
    pub fn supports_mime(&self, mime: &str) -> bool {
        self.mime_types
            .iter()
            .any(|item| item.eq_ignore_ascii_case(mime))
    }

    /// `OnlyShowIn` / `NotShowIn` check against the current desktops (case-insensitive).
    pub fn is_visible_in(&self, desktops: &[String]) -> bool {
        let matches = |list: &[String]| {
            list.iter()
                .any(|item| desktops.iter().any(|d| d.eq_ignore_ascii_case(item)))
        };
        if matches(&self.not_show_in) {
            return false;
        }
        self.only_show_in.is_empty() || matches(&self.only_show_in)
    }

    /// `TryExec` names an executable found by absolute path or in `$PATH` (true when absent).
    pub fn try_exec_ok(&self) -> bool {
        let Some(try_exec) = self.try_exec.as_deref() else {
            return true;
        };
        if try_exec.starts_with('/') {
            is_executable(Path::new(try_exec))
        } else {
            find_in_path(try_exec).is_some()
        }
    }

    /// Whether this is a launchable application (`Type=Application`, has `Exec`, not hidden).
    pub fn is_launchable(&self) -> bool {
        self.kind == EntryKind::Application && self.exec.is_some() && !self.hidden
    }

    /// Expand `Exec` for `files` into one or more argument vectors.
    ///
    /// `%f`/`%u` take one file, so several files yield one argv per file; `%F`/`%U` take all of
    /// them. `%u`/`%U` pass `file://` URIs. When `Exec` has no file field code the files are
    /// appended. `%i` becomes `--icon <Icon>`, `%c` the name, `%k` the desktop file path, `%%` a
    /// literal `%`; the deprecated `%d %D %n %N %v %m` (and unknown codes) are removed.
    ///
    /// # Errors
    /// [`ExecError`] when there is no `Exec`, it is empty, or a quote is unterminated.
    pub fn expand_exec(&self, files: &[PathBuf]) -> Result<Vec<Vec<String>>, ExecError> {
        let exec = self.exec.as_deref().ok_or(ExecError::NoExec)?;
        let words = split_exec(exec)?;
        if words.is_empty() {
            return Err(ExecError::Empty);
        }
        let codes = words
            .iter()
            .flat_map(|arg| field_codes(arg))
            .collect::<Vec<_>>();
        let has_multi = codes.iter().any(|c| matches!(c, 'F' | 'U'));
        let has_single = codes.iter().any(|c| matches!(c, 'f' | 'u'));

        let groups: Vec<&[PathBuf]> = if has_single && !has_multi && files.len() > 1 {
            files.chunks(1).collect()
        } else {
            vec![files]
        };
        let mut out = Vec::with_capacity(groups.len());
        for group in groups {
            let mut argv = Vec::new();
            for arg in &words {
                self.expand_arg(arg, group, &mut argv);
            }
            if !has_single && !has_multi {
                argv.extend(group.iter().map(|file| file.to_string_lossy().into_owned()));
            }
            if argv.first().is_none_or(String::is_empty) {
                return Err(ExecError::Empty);
            }
            out.push(argv);
        }
        Ok(out)
    }

    fn expand_arg(&self, arg: &str, files: &[PathBuf], argv: &mut Vec<String>) {
        let path_of = |file: &PathBuf| file.to_string_lossy().into_owned();
        // Field codes that stand alone may expand to zero or several arguments.
        match arg {
            "%f" => {
                argv.extend(files.first().map(path_of));
                return;
            }
            "%u" => {
                argv.extend(files.first().map(|file| file_uri(file)));
                return;
            }
            "%F" => {
                argv.extend(files.iter().map(path_of));
                return;
            }
            "%U" => {
                argv.extend(files.iter().map(|file| file_uri(file)));
                return;
            }
            "%i" => {
                if let Some(icon) = &self.icon {
                    argv.push("--icon".to_owned());
                    argv.push(icon.clone());
                }
                return;
            }
            "%d" | "%D" | "%n" | "%N" | "%v" | "%m" => return,
            _ => {}
        }
        let mut out = String::new();
        let mut chars = arg.chars();
        while let Some(c) = chars.next() {
            if c != '%' {
                out.push(c);
                continue;
            }
            match chars.next() {
                Some('%') | None => out.push('%'),
                Some('f') => out.push_str(&files.first().map(path_of).unwrap_or_default()),
                Some('u') => out.push_str(&files.first().map(|f| file_uri(f)).unwrap_or_default()),
                Some('F') => out.push_str(&files.iter().map(path_of).collect::<Vec<_>>().join(" ")),
                Some('U') => out.push_str(
                    &files
                        .iter()
                        .map(|f| file_uri(f))
                        .collect::<Vec<_>>()
                        .join(" "),
                ),
                Some('i') => out.push_str(self.icon.as_deref().unwrap_or_default()),
                Some('c') => out.push_str(&self.name),
                Some('k') => out.push_str(&self.path.to_string_lossy()),
                Some(_) => {}
            }
        }
        if !(out.is_empty() && (arg == "%c" || arg == "%k")) {
            argv.push(out);
        }
    }
}

/// Field code letters used in an argument (`%%` excluded).
fn field_codes(arg: &str) -> Vec<char> {
    let mut out = Vec::new();
    let mut chars = arg.chars();
    while let Some(c) = chars.next() {
        if c == '%' {
            match chars.next() {
                Some('%') | None => {}
                Some(code) => out.push(code),
            }
        }
    }
    out
}

/// Split an (already string-unescaped) `Exec` value into arguments following the quoting rules:
/// double quotes group, and inside them `\"`, `` \` ``, `\$` and `\\` are escapes.
fn split_exec(exec: &str) -> Result<Vec<String>, ExecError> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_arg = false;
    let mut chars = exec.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                in_arg = true;
                loop {
                    match chars.next() {
                        None => return Err(ExecError::UnterminatedQuote),
                        Some('"') => break,
                        Some('\\') => match chars.next() {
                            Some(next @ ('"' | '`' | '$' | '\\')) => current.push(next),
                            Some(next) => {
                                current.push('\\');
                                current.push(next);
                            }
                            None => return Err(ExecError::UnterminatedQuote),
                        },
                        Some(other) => current.push(other),
                    }
                }
            }
            '\\' => {
                in_arg = true;
                if let Some(next) = chars.next() {
                    current.push(next);
                }
            }
            c if c == ' ' || c == '\t' || c == '\n' => {
                if in_arg {
                    args.push(std::mem::take(&mut current));
                    in_arg = false;
                }
            }
            other => {
                in_arg = true;
                current.push(other);
            }
        }
    }
    if in_arg {
        args.push(current);
    }
    Ok(args)
}

/// `file://` URI for a local path, percent-encoding everything but unreserved characters and `/`.
pub fn file_uri(path: &Path) -> String {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        env::current_dir().map_or_else(|_| path.to_path_buf(), |cwd| cwd.join(path))
    };
    let mut out = String::from("file://");
    for &byte in absolute.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'/') {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

/// Scan `applications/` under every XDG data directory (most important first).
pub fn scan_applications() -> Vec<DesktopEntry> {
    scan_applications_in(&xdg::all_data_dirs(), message_locale().as_deref())
}

/// Scan `<dir>/applications/` for each of `data_dirs` (most important first). The first file
/// for a desktop file id wins; a `Hidden=true` file hides that id in later directories and is
/// itself not returned.
pub fn scan_applications_in(data_dirs: &[PathBuf], locale: Option<&str>) -> Vec<DesktopEntry> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for dir in data_dirs {
        let mut files = Vec::new();
        collect_desktop_files(&dir.join("applications"), "", 0, &mut files);
        files.sort();
        for (id, path) in files {
            if !seen.insert(id.clone()) {
                continue;
            }
            let Ok(text) = fs::read_to_string(&path) else {
                continue;
            };
            if let Some(entry) = DesktopEntry::parse_with_locale(&text, &id, &path, locale)
                && !entry.hidden
            {
                out.push(entry);
            }
        }
    }
    out
}

fn collect_desktop_files(dir: &Path, prefix: &str, depth: usize, out: &mut Vec<(String, PathBuf)>) {
    const MAX_DEPTH: usize = 8;
    let Ok(read) = fs::read_dir(dir) else {
        return;
    };
    for item in read.flatten() {
        let path = item.path();
        let Some(name) = item.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if path.is_dir() {
            if depth < MAX_DEPTH {
                collect_desktop_files(&path, &format!("{prefix}{name}-"), depth + 1, out);
            }
        } else if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("desktop"))
        {
            out.push((format!("{prefix}{name}"), path));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(text: &str) -> DesktopEntry {
        DesktopEntry::parse_with_locale(text, "test.desktop", Path::new("/apps/test.desktop"), None)
            .expect("parse")
    }

    #[test]
    fn locale_candidate_order() {
        assert_eq!(
            locale_candidates("sr_YU.UTF-8@Latn"),
            ["sr_YU@Latn", "sr_YU", "sr@Latn", "sr"]
        );
        assert_eq!(locale_candidates("zh_TW.UTF-8"), ["zh_TW", "zh"]);
        assert!(locale_candidates("C.UTF-8").is_empty());
    }

    #[test]
    fn localized_keys_pick_best_match() {
        let text = "\
[Desktop Entry]
Type=Application
Name=Text Editor
Name[zh]=文字編輯器(zh)
Name[zh_TW]=文字編輯器
Name[ja]=テキストエディター
Comment=Edit
Comment[zh]=編輯
Exec=gedit %U
";
        let path = Path::new("/a.desktop");
        let tw =
            DesktopEntry::parse_with_locale(text, "a.desktop", path, Some("zh_TW.UTF-8")).unwrap();
        assert_eq!(tw.name, "文字編輯器");
        assert_eq!(tw.untranslated_name, "Text Editor");
        assert_eq!(tw.comment.as_deref(), Some("編輯"));
        let cn = DesktopEntry::parse_with_locale(text, "a.desktop", path, Some("zh_CN")).unwrap();
        assert_eq!(cn.name, "文字編輯器(zh)");
        let en =
            DesktopEntry::parse_with_locale(text, "a.desktop", path, Some("en_US.UTF-8")).unwrap();
        assert_eq!(en.name, "Text Editor");
        assert_eq!(en.comment.as_deref(), Some("Edit"));
    }

    #[test]
    fn escapes_lists_and_groups() {
        let e = entry(
            "# comment\n[Desktop Entry]\nType=Application\nName = Foo\\sBar\\\\x\\n\nComment=a\\tb\n\
             MimeType=text/plain;text/x-a\\;b;;\nCategories=Utility;\nOnlyShowIn=GNOME;\n\
             Terminal=true\nNoDisplay=true\nIcon=foo\nStartupWMClass=Foo\n\
             [Desktop Action new]\nName=Should not override\nExec=other\n",
        );
        assert_eq!(e.name, "Foo Bar\\x\n");
        assert_eq!(e.comment.as_deref(), Some("a\tb"));
        assert_eq!(e.mime_types, ["text/plain", "text/x-a;b"]);
        assert_eq!(e.categories, ["Utility"]);
        assert!(e.terminal && e.no_display && !e.hidden);
        assert_eq!(e.kind, EntryKind::Application);
        assert_eq!(e.exec, None);
        assert_eq!(e.startup_wm_class.as_deref(), Some("Foo"));
        assert!(e.is_visible_in(&["ubuntu".into(), "gnome".into()]));
        assert!(!e.is_visible_in(&["kde".into()]));
    }

    #[test]
    fn not_show_in_and_try_exec() {
        let mut e =
            entry("[Desktop Entry]\nType=Application\nName=x\nNotShowIn=KDE;\nTryExec=sh\n");
        assert!(!e.is_visible_in(&["kde".into()]));
        assert!(e.is_visible_in(&["gnome".into()]));
        assert!(e.try_exec_ok());
        e.try_exec = Some("definitely-not-a-real-program-xyz".into());
        assert!(!e.try_exec_ok());
        e.try_exec = Some("/bin/sh".into());
        assert!(e.try_exec_ok());
    }

    #[test]
    fn missing_group_is_none() {
        assert!(
            DesktopEntry::parse_with_locale("[Other]\nName=x\n", "x", Path::new(""), None)
                .is_none()
        );
    }

    #[test]
    fn scan_hidden_masks_and_subdir_ids() {
        let high = tempfile::tempdir().unwrap();
        let low = tempfile::tempdir().unwrap();
        let write = |root: &Path, rel: &str, text: &str| {
            let path = root.join("applications").join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        let app =
            |name: &str| format!("[Desktop Entry]\nType=Application\nName={name}\nExec={name}\n");
        write(high.path(), "a.desktop", &app("high-a"));
        write(low.path(), "a.desktop", &app("low-a"));
        write(
            high.path(),
            "b.desktop",
            "[Desktop Entry]\nType=Application\nName=b\nHidden=true\n",
        );
        write(low.path(), "b.desktop", &app("low-b"));
        write(low.path(), "kde/c.desktop", &app("c"));
        write(low.path(), "notes.txt", "x");

        let apps =
            scan_applications_in(&[high.path().to_path_buf(), low.path().to_path_buf()], None);
        let ids = apps.iter().map(|e| e.id.as_str()).collect::<Vec<_>>();
        assert_eq!(ids, ["a.desktop", "kde-c.desktop"]);
        assert_eq!(apps[0].name, "high-a");
        assert!(apps[1].path.ends_with("applications/kde/c.desktop"));
    }

    fn exec_entry(exec: &str) -> DesktopEntry {
        // Feed through the desktop-file string escaping first, like a real file.
        entry(&format!(
            "[Desktop Entry]\nType=Application\nName=My App\nIcon=my-icon\nExec={exec}\n"
        ))
    }

    #[test]
    fn exec_single_file_code_runs_once_per_file() {
        let e = exec_entry("app --open %f");
        let files = [PathBuf::from("/tmp/a b.txt"), PathBuf::from("/tmp/c.txt")];
        assert_eq!(
            e.expand_exec(&files).unwrap(),
            [
                vec!["app", "--open", "/tmp/a b.txt"],
                vec!["app", "--open", "/tmp/c.txt"]
            ]
        );
        assert_eq!(e.expand_exec(&[]).unwrap(), [vec!["app", "--open"]]);
    }

    #[test]
    fn exec_multi_uri_and_extras() {
        let e = exec_entry("app %U %i %c %% %k %d");
        let files = [PathBuf::from("/tmp/中 文#1.txt"), PathBuf::from("/x/y")];
        assert_eq!(
            e.expand_exec(&files).unwrap(),
            [vec![
                "app",
                "file:///tmp/%E4%B8%AD%20%E6%96%87%231.txt",
                "file:///x/y",
                "--icon",
                "my-icon",
                "My App",
                "%",
                "/apps/test.desktop",
            ]]
        );
    }

    #[test]
    fn exec_quoting_and_append() {
        // In the file: \\" is a string escape producing \" which the quoting rule turns into ".
        let e = exec_entry(r#"sh -c "echo \\"hi\\" \\$HOME" "two words""#);
        assert_eq!(
            e.expand_exec(&[PathBuf::from("/f")]).unwrap(),
            [vec!["sh", "-c", "echo \"hi\" $HOME", "two words", "/f"]]
        );
        let e = exec_entry(r#"app "--x=%F""#);
        assert_eq!(
            e.expand_exec(&[PathBuf::from("/a"), PathBuf::from("/b")])
                .unwrap(),
            [vec!["app", "--x=/a /b"]]
        );
        assert_eq!(
            exec_entry(r#"app "open"#).expand_exec(&[]),
            Err(ExecError::UnterminatedQuote)
        );
        let mut none = exec_entry("x");
        none.exec = None;
        assert_eq!(none.expand_exec(&[]), Err(ExecError::NoExec));
    }
}
