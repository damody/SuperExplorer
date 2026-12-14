//! `file://` URI encoding shared by `text/uri-list`, `x-special/gnome-copied-files` and the
//! `Path=` key of `.trashinfo` files.

use std::{
    ffi::OsString,
    fmt::Write as _,
    os::unix::ffi::{OsStrExt as _, OsStringExt as _},
    path::{Path, PathBuf},
};

/// Percent-encodes raw path bytes, keeping RFC 3986 unreserved characters and `/`.
pub fn percent_encode_path(path: &Path) -> String {
    let mut encoded = String::with_capacity(path.as_os_str().len());
    for &byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'/') {
            encoded.push(char::from(byte));
        } else {
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

/// Decodes `%XX` escapes into raw bytes. Malformed escapes are kept literally, matching `GLib`.
pub fn percent_decode(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let (Some(high), Some(low)) =
                (hex_value(bytes[index + 1]), hex_value(bytes[index + 2]))
        {
            decoded.push(high << 4 | low);
            index += 3;
            continue;
        }
        decoded.push(bytes[index]);
        index += 1;
    }
    decoded
}

const fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Builds a `file:///…` URI for an absolute local path.
pub fn path_to_file_uri(path: &Path) -> String {
    format!("file://{}", percent_encode_path(path))
}

/// Parses a local `file:` URI. Remote hosts other than `localhost` are rejected because they
/// cannot be opened through the local filesystem.
pub fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.trim().strip_prefix("file:")?;
    let path = if let Some(authority_and_path) = rest.strip_prefix("//") {
        let slash = authority_and_path.find('/')?;
        let host = &authority_and_path[..slash];
        if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") {
            return None;
        }
        &authority_and_path[slash..]
    } else {
        rest
    };
    if !path.starts_with('/') {
        return None;
    }
    let path = path.split(['?', '#']).next().unwrap_or(path);
    Some(PathBuf::from(OsString::from_vec(percent_decode(path))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_unicode_spaces_and_reserved_bytes() {
        let path = Path::new("/home/使用者/a b%#?.txt");
        let uri = path_to_file_uri(path);
        assert_eq!(
            uri,
            "file:///home/%E4%BD%BF%E7%94%A8%E8%80%85/a%20b%25%23%3F.txt"
        );
        assert_eq!(file_uri_to_path(&uri).as_deref(), Some(path));
    }

    #[test]
    fn round_trips_non_utf8_bytes() {
        let path = PathBuf::from(OsString::from_vec(b"/tmp/\xff\xfe".to_vec()));
        assert_eq!(file_uri_to_path(&path_to_file_uri(&path)), Some(path));
    }

    #[test]
    fn accepts_localhost_and_single_slash_forms() {
        assert_eq!(
            file_uri_to_path("file://localhost/etc/hosts").as_deref(),
            Some(Path::new("/etc/hosts"))
        );
        assert_eq!(
            file_uri_to_path("file:/etc/hosts").as_deref(),
            Some(Path::new("/etc/hosts"))
        );
        assert_eq!(file_uri_to_path("file://server/share"), None);
        assert_eq!(file_uri_to_path("https://example.com/a"), None);
    }

    #[test]
    fn malformed_escape_is_kept_literally() {
        assert_eq!(percent_decode("a%zz%4"), b"a%zz%4");
    }
}
