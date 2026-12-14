//! File-list encodings for the Linux clipboard and drag-and-drop.
//!
//! Nautilus, Nemo and Caja publish `x-special/gnome-copied-files` (`copy`/`cut` line followed by
//! URIs) plus `text/uri-list`; Dolphin publishes `text/uri-list` and marks a cut with
//! `application/x-kde-cutselection` = `1`. Writers offer all of them so every file manager can
//! paste; readers prefer the GNOME target because it carries the cut/copy mode.

use std::path::{Path, PathBuf};

use explorer_model::ClipboardMode;

use crate::uri::{file_uri_to_path, path_to_file_uri};

pub const MIME_URI_LIST: &str = "text/uri-list";
pub const MIME_GNOME_COPIED_FILES: &str = "x-special/gnome-copied-files";
pub const MIME_KDE_CUT_SELECTION: &str = "application/x-kde-cutselection";
pub const MIME_TEXT_PLAIN_UTF8: &str = "text/plain;charset=utf-8";
pub const MIME_TEXT_PLAIN: &str = "text/plain";

/// Targets offered when publishing files, in preference order.
pub const OFFERED_TARGETS: [&str; 5] = [
    MIME_GNOME_COPIED_FILES,
    MIME_URI_LIST,
    MIME_KDE_CUT_SELECTION,
    MIME_TEXT_PLAIN_UTF8,
    MIME_TEXT_PLAIN,
];

/// Files placed on (or read from) the clipboard.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClipboardFiles {
    pub mode: ClipboardMode,
    pub paths: Vec<PathBuf>,
}

impl ClipboardFiles {
    /// Payload for one offered target; `None` for targets this crate does not produce.
    pub fn encode(&self, mime: &str) -> Option<Vec<u8>> {
        match mime {
            MIME_GNOME_COPIED_FILES => Some(encode_gnome_copied_files(self.mode, &self.paths)),
            MIME_URI_LIST => Some(encode_uri_list(&self.paths)),
            MIME_KDE_CUT_SELECTION => Some(if self.mode == ClipboardMode::Cut {
                b"1".to_vec()
            } else {
                b"0".to_vec()
            }),
            MIME_TEXT_PLAIN_UTF8 | MIME_TEXT_PLAIN => Some(encode_plain_paths(&self.paths)),
            _ => None,
        }
    }

    /// Decodes whatever targets are available. `read` returns the bytes of one target.
    pub fn decode(mut read: impl FnMut(&str) -> Option<Vec<u8>>) -> Option<Self> {
        if let Some(files) =
            read(MIME_GNOME_COPIED_FILES).and_then(|data| decode_gnome_copied_files(&data))
        {
            return Some(files);
        }
        let paths = decode_uri_list(&read(MIME_URI_LIST)?);
        if paths.is_empty() {
            return None;
        }
        let cut = read(MIME_KDE_CUT_SELECTION).is_some_and(|data| data.first() == Some(&b'1'));
        Some(Self {
            mode: if cut {
                ClipboardMode::Cut
            } else {
                ClipboardMode::Copy
            },
            paths,
        })
    }
}

/// RFC 2483 `text/uri-list`: CRLF-terminated URIs.
pub fn encode_uri_list(paths: &[PathBuf]) -> Vec<u8> {
    let mut text = String::new();
    for path in paths {
        text.push_str(&path_to_file_uri(path));
        text.push_str("\r\n");
    }
    text.into_bytes()
}

/// Parses `text/uri-list`, skipping `#` comments and non-local URIs.
pub fn decode_uri_list(data: &[u8]) -> Vec<PathBuf> {
    String::from_utf8_lossy(data)
        .lines()
        .map(|line| line.trim_matches(['\r', '\0', ' ']))
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter_map(file_uri_to_path)
        .collect()
}

/// `copy\nfile:///a\nfile:///b` — no trailing newline, as Nautilus writes it.
pub fn encode_gnome_copied_files(mode: ClipboardMode, paths: &[PathBuf]) -> Vec<u8> {
    let mut text = String::from(match mode {
        ClipboardMode::Copy => "copy",
        ClipboardMode::Cut => "cut",
    });
    for path in paths {
        text.push('\n');
        text.push_str(&path_to_file_uri(path));
    }
    text.into_bytes()
}

pub fn decode_gnome_copied_files(data: &[u8]) -> Option<ClipboardFiles> {
    let text = String::from_utf8_lossy(data);
    let mut lines = text.lines().map(|line| line.trim_matches(['\r', '\0']));
    let mode = match lines.next()?.trim() {
        "copy" => ClipboardMode::Copy,
        "cut" => ClipboardMode::Cut,
        _ => return None,
    };
    let paths: Vec<PathBuf> = lines
        .filter(|line| !line.is_empty())
        .filter_map(file_uri_to_path)
        .collect();
    (!paths.is_empty()).then_some(ClipboardFiles { mode, paths })
}

/// Newline-separated plain paths for text editors and terminals.
pub fn encode_plain_paths(paths: &[PathBuf]) -> Vec<u8> {
    paths
        .iter()
        .map(|path| path.to_string_lossy())
        .collect::<Vec<_>>()
        .join("\n")
        .into_bytes()
}

/// Accepts plain absolute paths (one per line) when no file target exists, as Nautilus does
/// for pasted text. Every line must name an existing absolute path.
pub fn decode_plain_paths(data: &[u8]) -> Vec<PathBuf> {
    let text = String::from_utf8_lossy(data);
    let paths: Vec<PathBuf> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| file_uri_to_path(line).unwrap_or_else(|| PathBuf::from(line)))
        .collect();
    if paths.is_empty()
        || !paths
            .iter()
            .all(|path| path.is_absolute() && Path::new(path).exists())
    {
        return Vec::new();
    }
    paths
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths() -> Vec<PathBuf> {
        vec![
            PathBuf::from("/home/u/a b.txt"),
            PathBuf::from("/tmp/資料夾"),
        ]
    }

    #[test]
    fn gnome_copied_files_matches_nautilus_layout() {
        let encoded = encode_gnome_copied_files(ClipboardMode::Cut, &paths());
        assert_eq!(
            String::from_utf8(encoded.clone()).unwrap(),
            "cut\nfile:///home/u/a%20b.txt\nfile:///tmp/%E8%B3%87%E6%96%99%E5%A4%BE"
        );
        assert_eq!(
            decode_gnome_copied_files(&encoded),
            Some(ClipboardFiles {
                mode: ClipboardMode::Cut,
                paths: paths()
            })
        );
        // Some writers terminate lines or append a NUL.
        assert_eq!(
            decode_gnome_copied_files(b"copy\r\nfile:///a\r\n\0")
                .unwrap()
                .paths,
            [PathBuf::from("/a")]
        );
        assert_eq!(decode_gnome_copied_files(b"link\nfile:///a"), None);
    }

    #[test]
    fn uri_list_round_trips_and_skips_comments() {
        let encoded = encode_uri_list(&paths());
        assert!(encoded.ends_with(b"\r\n"));
        assert_eq!(decode_uri_list(&encoded), paths());
        assert_eq!(
            decode_uri_list(b"# comment\r\nfile:///x\r\nhttp://e.com/y\r\n"),
            [PathBuf::from("/x")]
        );
    }

    #[test]
    fn decode_prefers_gnome_target_then_uri_list_with_kde_cut_flag() {
        let files = ClipboardFiles {
            mode: ClipboardMode::Cut,
            paths: paths(),
        };
        assert_eq!(
            ClipboardFiles::decode(|mime| files.encode(mime)),
            Some(files.clone())
        );
        let dolphin = |mime: &str| match mime {
            MIME_URI_LIST => Some(b"file:///a\n".to_vec()),
            MIME_KDE_CUT_SELECTION => Some(b"1".to_vec()),
            _ => None,
        };
        assert_eq!(
            ClipboardFiles::decode(dolphin),
            Some(ClipboardFiles {
                mode: ClipboardMode::Cut,
                paths: vec![PathBuf::from("/a")]
            })
        );
        assert_eq!(ClipboardFiles::decode(|_| None), None);
    }

    #[test]
    fn plain_paths_require_existing_absolute_paths() {
        let temp = tempfile::tempdir().unwrap();
        let existing = temp.path().join("f");
        std::fs::write(&existing, b"").unwrap();
        let text = encode_plain_paths(std::slice::from_ref(&existing));
        assert_eq!(decode_plain_paths(&text), std::slice::from_ref(&existing));
        assert!(decode_plain_paths(b"hello world").is_empty());
        assert!(decode_plain_paths(b"relative/path").is_empty());
    }
}
