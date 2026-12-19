use std::{
    fs::File,
    io::{self, Read as _},
    path::Path,
};

use quick_xml::{Reader, events::Event};

const MAX_XML_BYTES: usize = 32 * 1024 * 1024;
const MAX_RESULT_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Copy)]
enum Format {
    Word,
    Excel,
    PowerPoint,
}

fn format(path: &Path) -> Option<Format> {
    let extension = path.extension()?;
    if extension.eq_ignore_ascii_case("docx") {
        Some(Format::Word)
    } else if extension.eq_ignore_ascii_case("xlsx") {
        Some(Format::Excel)
    } else if extension.eq_ignore_ascii_case("pptx") {
        Some(Format::PowerPoint)
    } else {
        None
    }
}

pub(super) fn supports(path: &Path) -> bool {
    format(path).is_some()
}

/// Only reads known document parts. No member is unpacked to a path.
pub(super) fn extract(path: &Path) -> io::Result<Option<String>> {
    let format = format(path).ok_or_else(|| io::Error::other("unknown Office format"))?;
    let mut archive = zip::ZipArchive::new(File::open(path)?)?;
    let mut budget = MAX_XML_BYTES;
    let mut text = String::new();
    let mut seen = false;
    for index in 0..archive.len() {
        let member = archive.by_index(index)?;
        if !is_content_part(format, member.name()) {
            continue;
        }
        seen = true;
        if member.size() > budget as u64 {
            return Ok(None);
        }
        let mut part = Vec::new();
        member.take(budget as u64 + 1).read_to_end(&mut part)?;
        if part.len() > budget {
            return Ok(None);
        }
        budget -= part.len();
        if !append_part(&part, &mut text)? {
            return Ok(None);
        }
        text.push(' ');
    }
    if !seen {
        return Err(io::Error::other("Office archive has no document parts"));
    }
    Ok(Some(text))
}

fn is_content_part(format: Format, name: &str) -> bool {
    let numbered = |prefix| {
        name.strip_prefix(prefix)
            .and_then(|rest| rest.strip_suffix(".xml"))
            .is_some_and(|number| {
                !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
            })
    };
    match format {
        Format::Word => {
            name == "word/document.xml" || numbered("word/header") || numbered("word/footer")
        }
        Format::Excel => name == "xl/sharedStrings.xml" || numbered("xl/worksheets/sheet"),
        Format::PowerPoint => numbered("ppt/slides/slide"),
    }
}

fn append_part(part: &[u8], text: &mut String) -> io::Result<bool> {
    let mut reader = Reader::from_reader(part);
    let mut in_text = false;
    loop {
        match reader.read_event().map_err(io::Error::other)? {
            Event::Start(start) if start.local_name().as_ref() == b"t" => in_text = true,
            Event::End(end) if end.local_name().as_ref() == b"t" => in_text = false,
            Event::End(end) if matches!(end.local_name().as_ref(), b"p" | b"si" | b"c") => {
                text.push(' ')
            }
            Event::Text(chunk) if in_text => {
                text.push_str(&chunk.xml10_content().map_err(io::Error::other)?)
            }
            Event::CData(chunk) if in_text => {
                text.push_str(&chunk.decode().map_err(io::Error::other)?)
            }
            Event::GeneralRef(reference) if in_text => {
                if let Some(character) = reference.resolve_char_ref().map_err(io::Error::other)? {
                    text.push(character);
                } else {
                    let entity: &[u8] = &reference;
                    text.push(match entity {
                        b"amp" => '&',
                        b"apos" => '\'',
                        b"gt" => '>',
                        b"lt" => '<',
                        b"quot" => '"',
                        _ => return Err(io::Error::other("unsupported Office XML entity")),
                    });
                }
            }
            Event::DocType(_) => {
                return Err(io::Error::other(
                    "Office XML document type declarations are unsupported",
                ));
            }
            Event::Eof => break,
            _ => {}
        }
        if text.len() > MAX_RESULT_BYTES {
            return Ok(false);
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn office_xml_reassembles_runs_and_resolves_builtin_entities() {
        let mut text = String::new();
        assert!(append_part(
            br#"<w:p><w:r><w:t>kind &amp; </w:t></w:r><w:r><w:t>rewritten</w:t></w:r></w:p><w:p><w:r><w:t>line &#x41;</w:t></w:r></w:p>"#,
            &mut text,
        ).unwrap());
        assert_eq!(text, "kind & rewritten line A ");
        assert!(append_part(b"<!DOCTYPE root><root/>", &mut text).is_err());
    }
}
