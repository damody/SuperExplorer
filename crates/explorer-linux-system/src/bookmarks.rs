//! GTK bookmarks (`~/.config/gtk-3.0/bookmarks`) imported as Quick Access pins.

use std::{
    os::unix::ffi::OsStringExt as _,
    path::{Path, PathBuf},
};

/// One local bookmark. Remote URIs (sftp://, smb://, …) are skipped because
/// the remote providers own their own navigation entries.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GtkBookmark {
    pub label: String,
    pub path: PathBuf,
}

/// Candidate bookmark files, newest GTK first.
pub fn bookmark_files(home: &Path) -> Vec<PathBuf> {
    let config = crate::xdg_dirs::config_home(home);
    vec![
        config.join("gtk-3.0").join("bookmarks"),
        home.join(".gtk-bookmarks"),
    ]
}

/// Loads the first readable bookmark file.
pub fn load(home: &Path) -> Vec<GtkBookmark> {
    bookmark_files(home)
        .into_iter()
        .find_map(|path| std::fs::read_to_string(path).ok())
        .map(|text| parse(&text))
        .unwrap_or_default()
}

/// Parses `file:///path/with%20escapes Optional label` lines.
pub fn parse(text: &str) -> Vec<GtkBookmark> {
    let mut bookmarks = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let (uri, label) = match line.split_once(' ') {
            Some((uri, label)) => (uri, Some(label.trim())),
            None => (line, None),
        };
        let Some(path) = file_uri_to_path(uri) else {
            continue;
        };
        if bookmarks
            .iter()
            .any(|existing: &GtkBookmark| existing.path == path)
        {
            continue;
        }
        let label = label
            .filter(|label| !label.is_empty())
            .map_or_else(|| default_label(&path), str::to_owned);
        bookmarks.push(GtkBookmark { label, path });
    }
    bookmarks
}

/// Decodes a local `file://` URI. Returns `None` for remote hosts or schemes.
pub fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let path = if rest.starts_with('/') {
        rest
    } else {
        let (host, _) = rest.split_once('/')?;
        if !host.eq_ignore_ascii_case("localhost") {
            return None;
        }
        &rest[host.len()..]
    };
    let bytes = percent_decode(path)?;
    Some(PathBuf::from(std::ffi::OsString::from_vec(bytes)))
}

/// Encodes a path as a `file://` URI (RFC 8089, unreserved bytes kept).
pub fn path_to_file_uri(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt as _;
    let mut uri = String::from("file://");
    for byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~!$&'()*+,;=:@".contains(byte) {
            uri.push(char::from(*byte));
        } else {
            use std::fmt::Write as _;
            let _ = write!(uri, "%{byte:02X}");
        }
    }
    uri
}

fn percent_decode(value: &str) -> Option<Vec<u8>> {
    let bytes = value.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = value.get(index + 1..index + 3)?;
            output.push(u8::from_str_radix(hex, 16).ok()?);
            index += 3;
        } else {
            output.push(bytes[index]);
            index += 1;
        }
    }
    Some(output)
}

fn default_label(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_local_bookmarks_and_skips_remote() {
        let bookmarks = parse(
            "file:///home/u/My%20Projects Projects\nfile:///home/u/%E4%B8%8B%E8%BC%89\nsftp://host/home remote\nfile://localhost/srv/data\nfile:///home/u/My%20Projects dup\n",
        );
        assert_eq!(
            bookmarks,
            vec![
                GtkBookmark {
                    label: "Projects".into(),
                    path: "/home/u/My Projects".into()
                },
                GtkBookmark {
                    label: "下載".into(),
                    path: "/home/u/下載".into()
                },
                GtkBookmark {
                    label: "data".into(),
                    path: "/srv/data".into()
                },
            ]
        );
    }

    #[test]
    fn uri_round_trip() {
        let path = Path::new("/tmp/a b/中文#?.txt");
        let uri = path_to_file_uri(path);
        assert_eq!(uri, "file:///tmp/a%20b/%E4%B8%AD%E6%96%87%23%3F.txt");
        assert_eq!(file_uri_to_path(&uri).as_deref(), Some(path));
        assert_eq!(file_uri_to_path("file://otherhost/x"), None);
        assert_eq!(file_uri_to_path("file:///bad%zz"), None);
    }
}
