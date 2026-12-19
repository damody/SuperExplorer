use std::{
    borrow::Cow,
    fs::{self, File},
    io::{self, Read},
    path::Path,
};

use explorer_model::CancellationToken;

use crate::{ParseError, Span};

const MAX_CONTENT_BYTES: usize = 8 * 1024 * 1024;

/// A literal, case-insensitive phrase from a standalone `text:` search.
pub struct ContentQuery {
    needle: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ContentMatch {
    Match,
    NoMatch,
    TooLarge,
    Cancelled,
}

impl ContentQuery {
    /// The normalized phrase used by local document matching workers.
    pub fn phrase(&self) -> &str {
        &self.needle
    }

    pub fn parse(input: &str) -> Result<Option<Self>, ParseError> {
        let input = input.trim();
        let Some((prefix, phrase)) = input.split_once(':') else {
            return Ok(None);
        };
        if !prefix.eq_ignore_ascii_case("text") {
            return Ok(None);
        }
        let phrase = phrase.trim();
        let phrase = if let Some(quoted) = phrase.strip_prefix('"') {
            quoted.strip_suffix('"').unwrap_or_default()
        } else {
            phrase
        };
        if phrase.trim().is_empty() {
            return Err(ParseError {
                span: Span {
                    start: prefix.len() + 1,
                    end: input.len(),
                },
                message: "檔案內容搜尋需要文字".to_owned(),
                suggestion: "例：text:會議記錄".to_owned(),
            });
        }
        Ok(Some(Self {
            needle: phrase.to_lowercase(),
        }))
    }

    pub fn matches_file(
        &self,
        path: &Path,
        cancellation: &CancellationToken,
    ) -> io::Result<ContentMatch> {
        if cancellation.is_cancelled() {
            return Ok(ContentMatch::Cancelled);
        }
        if !fs::symlink_metadata(path)?.is_file() {
            return Ok(ContentMatch::NoMatch);
        }
        let file = File::open(path)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Ok(ContentMatch::NoMatch);
        }
        if metadata.len() > MAX_CONTENT_BYTES as u64 {
            return Ok(ContentMatch::TooLarge);
        }
        let mut reader = file.take(MAX_CONTENT_BYTES as u64 + 1);
        let mut bytes = Vec::new();
        let mut chunk = [0; 16 * 1024];
        let mut utf16 = false;
        loop {
            if cancellation.is_cancelled() {
                return Ok(ContentMatch::Cancelled);
            }
            let read = reader.read(&mut chunk)?;
            if read == 0 {
                break;
            }
            bytes.extend_from_slice(&chunk[..read]);
            // A short first read can split the byte order mark.
            if bytes.len() - read < 2 {
                utf16 = bytes.starts_with(&[0xff, 0xfe]) || bytes.starts_with(&[0xfe, 0xff]);
            }
            if !utf16 && chunk[..read].contains(&0) {
                return Ok(ContentMatch::NoMatch);
            }
            if bytes.len() > MAX_CONTENT_BYTES {
                return Ok(ContentMatch::TooLarge);
            }
        }
        let matched = decode_text(&bytes)
            .is_some_and(|text| !text.contains('\0') && text.to_lowercase().contains(&self.needle));
        if cancellation.is_cancelled() {
            return Ok(ContentMatch::Cancelled);
        }
        Ok(if matched {
            ContentMatch::Match
        } else {
            ContentMatch::NoMatch
        })
    }
}

fn decode_text(bytes: &[u8]) -> Option<Cow<'_, str>> {
    let utf16 = if let Some(text) = bytes.strip_prefix(&[0xff, 0xfe]) {
        Some((text, u16::from_le_bytes as fn([u8; 2]) -> u16))
    } else {
        bytes
            .strip_prefix(&[0xfe, 0xff])
            .map(|text| (text, u16::from_be_bytes as fn([u8; 2]) -> u16))
    };
    if let Some((bytes, decode)) = utf16 {
        if !bytes.len().is_multiple_of(2) {
            return None;
        }
        let words = bytes.chunks_exact(2).map(|pair| decode([pair[0], pair[1]]));
        return char::decode_utf16(words)
            .collect::<Result<String, _>>()
            .ok()
            .map(Cow::Owned);
    }
    let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
    std::str::from_utf8(bytes).ok().map(Cow::Borrowed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_query_reads_unicode_text_and_skips_binary_or_large_files() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("text");
        let query = ContentQuery::parse(r#"TEXT:"Café 會議""#).unwrap().unwrap();
        let token = CancellationToken::default();
        fs::write(&path, "A CAFÉ 會議 report").unwrap();
        assert_eq!(
            query.matches_file(&path, &token).unwrap(),
            ContentMatch::Match
        );
        let utf16 = "A CAFÉ 會議 report"
            .encode_utf16()
            .flat_map(u16::to_le_bytes);
        fs::write(
            &path,
            [0xff, 0xfe].into_iter().chain(utf16).collect::<Vec<_>>(),
        )
        .unwrap();
        assert_eq!(
            query.matches_file(&path, &token).unwrap(),
            ContentMatch::Match
        );
        fs::write(&path, "Café 會議\0binary").unwrap();
        assert_eq!(
            query.matches_file(&path, &token).unwrap(),
            ContentMatch::NoMatch
        );
        let oversized = File::create(&path).unwrap();
        oversized.set_len(MAX_CONTENT_BYTES as u64 + 1).unwrap();
        assert_eq!(
            query.matches_file(&path, &token).unwrap(),
            ContentMatch::TooLarge
        );
        token.cancel();
        assert_eq!(
            query.matches_file(&path, &token).unwrap(),
            ContentMatch::Cancelled
        );
        assert!(ContentQuery::parse("name:text").unwrap().is_none());
        assert!(ContentQuery::parse("text:").is_err());
        assert!(ContentQuery::parse(r#"text:"incomplete"#).is_err());
    }
}
