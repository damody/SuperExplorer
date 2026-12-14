use std::path::PathBuf;

use explorer_model::LocationDescriptor;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AddressParseError {
    pub message: String,
}

/// Parses only explicit locations (Windows drive/UNC paths; on Linux absolute, `~` and `file://`
/// paths); it never falls through to search semantics.
///
/// # Errors
///
/// Returns an address-specific error for relative text or search-property syntax.
pub fn parse_address(input: &str) -> Result<LocationDescriptor, AddressParseError> {
    let value = input.trim();
    if value.starts_with("shell:") {
        return Ok(LocationDescriptor::ParsingName(value.to_owned()));
    }
    #[cfg(not(windows))]
    if let Some(path) = unix_path(value)? {
        return Ok(LocationDescriptor::FileSystem(path));
    }
    if let Some((provider, remainder)) = value.split_once("://") {
        if explorer_model::is_remote_provider_id(&provider.to_ascii_lowercase()) {
            return explorer_model::RemoteAddress::parse(value)
                .and_then(|address| {
                    address
                        .to_deterministic_location(1)
                        .map_err(|_| explorer_model::RemoteAddressError::InvalidComponent)
                })
                .map_err(|error| AddressParseError {
                    message: error.to_string(),
                });
        }
        let valid_provider = !provider.is_empty()
            && provider.len() <= 64
            && provider.bytes().all(|byte| {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_')
            });
        let mut parts = remainder.split('/');
        let identity_text = parts.next().unwrap_or_default();
        let generation_text = parts.next().unwrap_or_default();
        let mut identity = [0_u8; 16];
        let valid_identity = identity_text.len() == 32
            && identity_text
                .as_bytes()
                .chunks_exact(2)
                .enumerate()
                .all(|(index, pair)| {
                    let Ok(text) = std::str::from_utf8(pair) else {
                        return false;
                    };
                    let Ok(byte) = u8::from_str_radix(text, 16) else {
                        return false;
                    };
                    identity[index] = byte;
                    true
                });
        let generation = generation_text
            .parse::<u64>()
            .ok()
            .filter(|value| *value != 0);
        let components = parts.map(str::to_owned).collect::<Vec<_>>();
        if valid_provider
            && valid_identity
            && let Some(generation) = generation
        {
            return LocationDescriptor::try_virtual(
                provider, identity, generation, None, components,
            )
            .map_err(|_| AddressParseError {
                message: "Invalid virtual location".to_owned(),
            });
        }
        return Err(AddressParseError {
            message: "Invalid virtual location".to_owned(),
        });
    }
    let bytes = value.as_bytes();
    let drive_absolute = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/');
    if drive_absolute || is_unc_path(value) {
        Ok(LocationDescriptor::FileSystem(PathBuf::from(value)))
    } else {
        Err(AddressParseError {
            message: if cfg!(windows) {
                "地址必須是磁碟機絕對路徑、UNC 路徑或 shell: parsing name"
            } else {
                "地址必須是絕對路徑（/…、~/…）、file:// URI 或 shell: parsing name"
            }
            .to_owned(),
        })
    }
}

/// Linux addresses: `/absolute`, `~` / `~/relative-to-home` and `file://` URIs (what file managers
/// and terminals paste). `Ok(None)` leaves the text to the remaining parsers.
#[cfg(not(windows))]
fn unix_path(value: &str) -> Result<Option<PathBuf>, AddressParseError> {
    if let Some(uri) = value.strip_prefix("file://") {
        // Only local URIs: `file:///path` or `file://localhost/path`.
        let path = uri.strip_prefix("localhost").unwrap_or(uri);
        if !path.starts_with('/') {
            return Err(AddressParseError {
                message: "只支援本機的 file:// 路徑".to_owned(),
            });
        }
        return percent_decode(path).map(|path| Some(PathBuf::from(path)));
    }
    if value.starts_with('/') {
        return Ok(Some(PathBuf::from(value)));
    }
    let home_relative = if value == "~" {
        Some("")
    } else {
        value.strip_prefix("~/")
    };
    let Some(relative) = home_relative else {
        return Ok(None);
    };
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute())
        .ok_or_else(|| AddressParseError {
            message: "找不到家目錄（HOME）".to_owned(),
        })?;
    Ok(Some(if relative.is_empty() {
        home
    } else {
        home.join(relative)
    }))
}

#[cfg(not(windows))]
fn percent_decode(text: &str) -> Result<String, AddressParseError> {
    let invalid = || AddressParseError {
        message: "file:// 路徑的編碼不正確".to_owned(),
    };
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = bytes.get(index + 1..index + 3).ok_or_else(invalid)?;
            let hex = std::str::from_utf8(hex).map_err(|_| invalid())?;
            decoded.push(u8::from_str_radix(hex, 16).map_err(|_| invalid())?);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).map_err(|_| invalid())
}

fn is_unc_path(value: &str) -> bool {
    let Some(rest) = value
        .strip_prefix(r"\\")
        .or_else(|| value.strip_prefix("//"))
    else {
        return false;
    };
    let rest = rest
        .strip_prefix(r"?\UNC\")
        .or_else(|| rest.strip_prefix("?/UNC/"))
        .unwrap_or(rest);
    if rest.starts_with('?') || rest.starts_with('.') {
        return false;
    }
    rest.split(['\\', '/'])
        .find(|part| !part.is_empty())
        .is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse;

    #[test]
    fn address_and_search_parsers_never_fall_through_into_each_other() {
        assert!(parse_address(r"C:\Users\fixture").is_ok());
        assert!(parse_address(r"\\server\share\folder").is_ok());
        assert!(parse_address(r"\\122.116.110.30\").is_ok());
        assert!(parse_address(r"\\122.116.110.30").is_ok());
        assert!(parse_address(r"\\server\").is_ok());
        assert!(parse_address(r"\\server").is_ok());
        assert!(parse_address(r"\\").is_err());
        assert!(parse_address(r"\\\").is_err());
        assert!(parse_address("shell:Downloads").is_ok());
        assert_eq!(
            parse_address("adb://device-123/sdcard/Download").unwrap(),
            explorer_model::RemoteAddress::parse("adb://device-123/sdcard/Download")
                .unwrap()
                .to_deterministic_location(1)
                .unwrap()
        );
        assert!(parse_address("sftp://production/root").is_ok());
        assert_eq!(
            parse_address("gdrive://you@gmail.com/Work").unwrap(),
            explorer_model::RemoteAddress::parse("gdrive://you@gmail.com/Work")
                .unwrap()
                .to_deterministic_location(1)
                .unwrap()
        );
        assert_eq!(
            parse_address("rust-7z://09090909090909090909090909090909/5/src/nested").unwrap(),
            LocationDescriptor::try_virtual(
                "rust-7z",
                [9; 16],
                5,
                None,
                vec!["src".to_owned(), "nested".to_owned()],
            )
            .unwrap()
        );
        assert!(parse_address("rust-7z://0909/5/src").is_err());
        assert!(parse_address("rust-7z://09090909090909090909090909090909/0/src").is_err());
        assert!(parse_address("rust-7z://09090909090909090909090909090909/5/../src").is_err());
        assert!(parse_address("name:report type:pdf").is_err());
        assert!(parse_address("relative folder").is_err());

        assert!(parse(r"C:\Users\fixture").is_err());
        assert!(parse("name:report type:pdf").is_ok());
    }

    #[cfg(not(windows))]
    #[test]
    fn linux_addresses_accept_absolute_home_and_file_uri_paths() {
        let file = |path: &str| LocationDescriptor::FileSystem(PathBuf::from(path));
        assert_eq!(parse_address("/usr/share").unwrap(), file("/usr/share"));
        assert_eq!(parse_address("  /  ").unwrap(), file("/"));
        assert_eq!(
            parse_address("file:///tmp/a%20b/%E6%96%87%E4%BB%B6").unwrap(),
            file("/tmp/a b/文件")
        );
        assert_eq!(parse_address("file://localhost/srv").unwrap(), file("/srv"));
        assert!(parse_address("file://server/share").is_err());
        assert!(parse_address("file:///bad%zz").is_err());
        let home = PathBuf::from(std::env::var_os("HOME").expect("HOME is set for tests"));
        assert_eq!(
            parse_address("~").unwrap(),
            LocationDescriptor::FileSystem(home.clone())
        );
        assert_eq!(
            parse_address("~/Documents").unwrap(),
            LocationDescriptor::FileSystem(home.join("Documents"))
        );
        assert!(parse_address("~other/Documents").is_err());
        assert!(parse_address("relative/folder").is_err());
        assert!(parse_address("sftp://production/root").is_ok());
    }
}
