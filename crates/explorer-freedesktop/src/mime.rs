//! shared-mime-info database: glob and magic content detection, aliases, parents, and icons.
//!
//! The files read here are the compiled outputs of `update-mime-database` (`globs2`, `magic`,
//! `aliases`, `subclasses`, `icons`, `generic-icons`) found under each `$XDG_DATA_DIRS/mime`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::xdg;

pub const DIRECTORY: &str = "inode/directory";
pub const SYMLINK: &str = "inode/symlink";
pub const OCTET_STREAM: &str = "application/octet-stream";
pub const TEXT_PLAIN: &str = "text/plain";

/// Upper bound on bytes read for magic sniffing. Rules beyond this offset are skipped.
const MAX_SNIFF_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug)]
struct GlobRule {
    weight: u32,
    mime: String,
    pattern: String,
    case_sensitive: bool,
}

#[derive(Clone, Debug)]
struct Matchlet {
    indent: u32,
    offset: usize,
    value: Vec<u8>,
    mask: Option<Vec<u8>>,
    range: usize,
}

#[derive(Clone, Debug)]
struct MagicEntry {
    priority: u32,
    mime: String,
    matchlets: Vec<Matchlet>,
}

/// In-memory view of the merged shared-mime-info databases.
#[derive(Debug, Default)]
pub struct MimeDatabase {
    /// Literal file names (lower-cased unless case sensitive).
    literals: HashMap<String, Vec<GlobRule>>,
    /// Simple `*.ext` globs keyed by the lower-cased suffix including the dot.
    suffixes: HashMap<String, Vec<GlobRule>>,
    /// Anything else with wildcards.
    patterns: Vec<GlobRule>,
    magic: Vec<MagicEntry>,
    aliases: HashMap<String, String>,
    parents: HashMap<String, Vec<String>>,
    icons: HashMap<String, String>,
    generic_icons: HashMap<String, String>,
    mime_dirs: Vec<PathBuf>,
    magic_extent: usize,
}

/// How a type was determined; useful for diagnostics and tests.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MimeSource {
    FileKind,
    Glob,
    Magic,
    TextHeuristic,
    Fallback,
}

impl MimeDatabase {
    /// The process-wide database loaded from the XDG data directories.
    pub fn global() -> &'static Self {
        static DATABASE: OnceLock<MimeDatabase> = OnceLock::new();
        DATABASE.get_or_init(|| {
            let dirs = xdg::all_data_dirs()
                .into_iter()
                .map(|dir| dir.join("mime"))
                .collect::<Vec<_>>();
            Self::load(&dirs)
        })
    }

    /// Loads and merges `mime` directories, most important first.
    pub fn load(mime_dirs: &[PathBuf]) -> Self {
        let mut database = Self {
            mime_dirs: mime_dirs.to_vec(),
            ..Self::default()
        };
        let mut glob_rules: Vec<GlobRule> = Vec::new();
        // Least important directory first so more important ones override.
        for dir in mime_dirs.iter().rev() {
            if let Ok(text) = fs::read_to_string(dir.join("globs2")) {
                let rules = parse_globs2(&text);
                let cleared = rules
                    .iter()
                    .filter(|rule| rule.pattern == "__NOGLOBS__")
                    .map(|rule| rule.mime.clone())
                    .collect::<HashSet<_>>();
                glob_rules.retain(|rule| !cleared.contains(&rule.mime));
                glob_rules.extend(
                    rules
                        .into_iter()
                        .filter(|rule| rule.pattern != "__NOGLOBS__"),
                );
            }
            if let Ok(text) = fs::read_to_string(dir.join("aliases")) {
                for (alias, canonical) in parse_pairs(&text, ' ') {
                    database.aliases.insert(alias, canonical);
                }
            }
            if let Ok(text) = fs::read_to_string(dir.join("subclasses")) {
                let mut local: HashMap<String, Vec<String>> = HashMap::new();
                for (child, parent) in parse_pairs(&text, ' ') {
                    local.entry(child).or_default().push(parent);
                }
                database.parents.extend(local);
            }
            if let Ok(text) = fs::read_to_string(dir.join("icons")) {
                database.icons.extend(parse_pairs(&text, ':'));
            }
            if let Ok(text) = fs::read_to_string(dir.join("generic-icons")) {
                database.generic_icons.extend(parse_pairs(&text, ':'));
            }
            if let Ok(bytes) = fs::read(dir.join("magic"))
                && let Some(entries) = parse_magic(&bytes)
            {
                // A more important directory replaces every rule for a type it defines.
                let defined = entries
                    .iter()
                    .map(|entry| entry.mime.clone())
                    .collect::<HashSet<_>>();
                database
                    .magic
                    .retain(|entry| !defined.contains(&entry.mime));
                database.magic.extend(entries);
            }
        }
        // Stable sort keeps file order for equal priorities.
        database
            .magic
            .sort_by_key(|entry| std::cmp::Reverse(entry.priority));
        database.magic_extent = database
            .magic
            .iter()
            .flat_map(|entry| entry.matchlets.iter())
            .map(|matchlet| matchlet.offset + matchlet.range + matchlet.value.len())
            .filter(|extent| *extent <= MAX_SNIFF_BYTES)
            .max()
            .unwrap_or(0);
        for rule in glob_rules {
            let key = if rule.case_sensitive {
                rule.pattern.clone()
            } else {
                rule.pattern.to_lowercase()
            };
            if !has_wildcards(&rule.pattern) {
                database.literals.entry(key).or_default().push(rule);
            } else if let Some(suffix) = simple_suffix(&rule.pattern) {
                database
                    .suffixes
                    .entry(suffix.to_lowercase())
                    .or_default()
                    .push(rule);
            } else {
                database.patterns.push(rule);
            }
        }
        database
    }

    /// Whether any database file was found.
    pub fn is_empty(&self) -> bool {
        self.literals.is_empty() && self.suffixes.is_empty() && self.patterns.is_empty()
    }

    /// Canonical name for a possibly aliased type.
    pub fn unalias<'a>(&'a self, mime: &'a str) -> &'a str {
        self.aliases.get(mime).map_or(mime, String::as_str)
    }

    /// Glob candidates for a file name, best first. Several entries mean the name is ambiguous.
    pub fn types_for_name(&self, file_name: &str) -> Vec<String> {
        let lower = file_name.to_lowercase();
        let mut matches: Vec<(&GlobRule, usize)> = Vec::new();
        for (key, rules) in [
            (&lower, &self.literals),
            (&file_name.to_owned(), &self.literals),
        ]
        .into_iter()
        .filter_map(|(key, map)| map.get(key.as_str()).map(|rules| (key, rules)))
        {
            for rule in rules {
                if rule.case_sensitive && rule.pattern != file_name {
                    continue;
                }
                matches.push((rule, key.chars().count()));
            }
        }
        if matches.is_empty() {
            // Every dot-suffix of the name is a candidate `*.ext` key ("a.tar.gz" → ".tar.gz", ".gz").
            for (index, _) in lower.match_indices('.') {
                let suffix = &lower[index..];
                if let Some(rules) = self.suffixes.get(suffix) {
                    for rule in rules {
                        if rule.case_sensitive && !file_name.ends_with(&rule.pattern[1..]) {
                            continue;
                        }
                        matches.push((rule, rule.pattern.chars().count()));
                    }
                }
            }
            for rule in &self.patterns {
                let is_match = if rule.case_sensitive {
                    glob_match(rule.pattern.as_bytes(), file_name.as_bytes())
                } else {
                    glob_match(rule.pattern.to_lowercase().as_bytes(), lower.as_bytes())
                };
                if is_match {
                    matches.push((rule, rule.pattern.chars().count()));
                }
            }
        }
        let Some(best_weight) = matches.iter().map(|(rule, _)| rule.weight).max() else {
            return Vec::new();
        };
        matches.retain(|(rule, _)| rule.weight == best_weight);
        let longest = matches.iter().map(|(_, length)| *length).max().unwrap_or(0);
        let mut result: Vec<String> = Vec::new();
        for (rule, length) in matches {
            let mime = self.unalias(&rule.mime).to_owned();
            if length == longest && !result.contains(&mime) {
                result.push(mime);
            }
        }
        result
    }

    /// Type from the file name alone, without any I/O.
    pub fn type_for_name(&self, file_name: &str) -> Option<String> {
        self.types_for_name(file_name).into_iter().next()
    }

    /// Bytes worth reading from a file header for [`Self::type_for_data`].
    pub fn sniff_len(&self) -> usize {
        self.magic_extent.max(512)
    }

    /// Magic match over the leading bytes, optionally restricted to candidate types.
    pub fn type_for_data(&self, data: &[u8], restrict: Option<&[String]>) -> Option<String> {
        self.magic
            .iter()
            .filter(|entry| {
                restrict.is_none_or(|candidates| {
                    candidates
                        .iter()
                        .any(|candidate| self.is_a(candidate, self.unalias(&entry.mime)))
                })
            })
            .find(|entry| magic_entry_matches(entry, data))
            .map(|entry| self.unalias(&entry.mime).to_owned())
    }

    /// Detects the type of a file system object, reading content only when the name is not
    /// decisive.
    pub fn type_for_path(&self, path: &Path) -> (String, MimeSource) {
        let Ok(metadata) = fs::symlink_metadata(path) else {
            return self.type_for_missing(path);
        };
        let file_type = metadata.file_type();
        let followed = if file_type.is_symlink() {
            match fs::metadata(path) {
                Ok(target) => target,
                Err(_) => return (SYMLINK.to_owned(), MimeSource::FileKind),
            }
        } else {
            metadata
        };
        if let Some(kind) = special_kind(&followed) {
            return (kind.to_owned(), MimeSource::FileKind);
        }
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let globbed = self.types_for_name(&name);
        if globbed.len() == 1 {
            return (globbed[0].clone(), MimeSource::Glob);
        }
        let mut header = Vec::new();
        if let Ok(file) = fs::File::open(path) {
            let limit = u64::try_from(self.sniff_len()).unwrap_or(u64::MAX);
            let _ = file.take(limit).read_to_end(&mut header);
        }
        if !globbed.is_empty() {
            let detected = self
                .type_for_data(&header, Some(&globbed))
                .unwrap_or_else(|| globbed[0].clone());
            return (detected, MimeSource::Glob);
        }
        if header.is_empty() {
            return (TEXT_PLAIN.to_owned(), MimeSource::TextHeuristic);
        }
        if let Some(found) = self.type_for_data(&header, None) {
            return (found, MimeSource::Magic);
        }
        if looks_like_text(&header) {
            return (TEXT_PLAIN.to_owned(), MimeSource::TextHeuristic);
        }
        (OCTET_STREAM.to_owned(), MimeSource::Fallback)
    }

    fn type_for_missing(&self, path: &Path) -> (String, MimeSource) {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.type_for_name(&name).map_or_else(
            || (OCTET_STREAM.to_owned(), MimeSource::Fallback),
            |mime| (mime, MimeSource::Glob),
        )
    }

    /// Direct parents of a type, including the implicit `text/plain` and
    /// `application/octet-stream` rules from the specification.
    pub fn parents(&self, mime: &str) -> Vec<String> {
        let mime = self.unalias(mime);
        let mut parents = self.parents.get(mime).cloned().unwrap_or_default();
        if mime.starts_with("inode/") || mime == OCTET_STREAM {
            return parents;
        }
        if mime.starts_with("text/")
            && mime != TEXT_PLAIN
            && !parents.iter().any(|p| p == TEXT_PLAIN)
        {
            parents.push(TEXT_PLAIN.to_owned());
        }
        if parents.is_empty() {
            parents.push(OCTET_STREAM.to_owned());
        }
        parents
    }

    /// The type followed by every ancestor, nearest first.
    pub fn ancestry(&self, mime: &str) -> Vec<String> {
        let mut result = vec![self.unalias(mime).to_owned()];
        let mut queue = VecDeque::from([result[0].clone()]);
        while let Some(current) = queue.pop_front() {
            for parent in self.parents(&current) {
                let parent = self.unalias(&parent).to_owned();
                if !result.contains(&parent) {
                    result.push(parent.clone());
                    queue.push_back(parent);
                }
            }
        }
        // Keep the universal fallback last even when reached early through a short chain.
        if let Some(index) = result.iter().position(|mime| mime == OCTET_STREAM) {
            let fallback = result.remove(index);
            result.push(fallback);
        }
        result
    }

    /// Whether `mime` equals or descends from `ancestor`.
    pub fn is_a(&self, mime: &str, ancestor: &str) -> bool {
        let ancestor = self.unalias(ancestor);
        self.ancestry(mime)
            .iter()
            .any(|candidate| candidate == ancestor)
    }

    /// Icon names to try for a type, most specific first.
    pub fn icon_names(&self, mime: &str) -> Vec<String> {
        let mime = self.unalias(mime);
        let mut names = Vec::new();
        let mut push = |name: String| {
            if !names.contains(&name) {
                names.push(name);
            }
        };
        if let Some(icon) = self.icons.get(mime) {
            push(icon.clone());
        }
        push(mime.replace('/', "-"));
        if let Some(icon) = self.generic_icons.get(mime) {
            push(icon.clone());
        }
        // Parents give better generic icons than the media fallback (for example a
        // `+xml` document falls back to `text-xml`, a script to `text-x-script`).
        for parent in self.ancestry(mime).into_iter().skip(1) {
            if parent == OCTET_STREAM || parent == TEXT_PLAIN {
                continue;
            }
            if let Some(icon) = self.icons.get(&parent) {
                push(icon.clone());
            }
            push(parent.replace('/', "-"));
            if let Some(icon) = self.generic_icons.get(&parent) {
                push(icon.clone());
            }
        }
        if let Some((media, _)) = mime.split_once('/') {
            match media {
                "inode" if mime == DIRECTORY => push("folder".to_owned()),
                "inode" | "application" => {}
                _ => push(format!("{media}-x-generic")),
            }
        }
        if self.is_a(mime, TEXT_PLAIN) {
            push("text-x-generic".to_owned());
        }
        push("application-x-generic".to_owned());
        names
    }

    /// Human-readable type description from `mime/<media>/<subtype>.xml`, preferring `locale`
    /// (for example `zh_TW`), then its language, then the untranslated comment.
    pub fn comment(&self, mime: &str, locale: Option<&str>) -> Option<String> {
        let mime = self.unalias(mime);
        let wanted = locale_candidates(locale);
        self.mime_dirs.iter().find_map(|dir| {
            let text = fs::read_to_string(dir.join(format!("{mime}.xml"))).ok()?;
            pick_comment(&text, &wanted)
        })
    }
}

fn special_kind(metadata: &fs::Metadata) -> Option<&'static str> {
    use std::os::unix::fs::FileTypeExt;
    let file_type = metadata.file_type();
    if file_type.is_dir() {
        Some(DIRECTORY)
    } else if file_type.is_block_device() {
        Some("inode/blockdevice")
    } else if file_type.is_char_device() {
        Some("inode/chardevice")
    } else if file_type.is_fifo() {
        Some("inode/fifo")
    } else if file_type.is_socket() {
        Some("inode/socket")
    } else {
        None
    }
}

/// No NUL in the header and the bytes decode as UTF-8 (allowing a truncated final character).
pub fn looks_like_text(data: &[u8]) -> bool {
    let sample = &data[..data.len().min(4096)];
    if sample.contains(&0) {
        return false;
    }
    match std::str::from_utf8(sample) {
        Ok(_) => true,
        Err(error) => error.error_len().is_none() && error.valid_up_to() + 4 > sample.len(),
    }
}

fn locale_candidates(locale: Option<&str>) -> Vec<String> {
    let Some(locale) = locale.filter(|locale| !locale.is_empty()) else {
        return Vec::new();
    };
    let base = locale.split(['.', '@']).next().unwrap_or(locale);
    let mut candidates = vec![base.to_owned()];
    if let Some((language, _)) = base.split_once('_') {
        candidates.push(language.to_owned());
    }
    candidates
}

fn pick_comment(xml: &str, wanted: &[String]) -> Option<String> {
    let mut untranslated = None;
    let mut translated: Vec<(usize, String)> = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find("<comment") {
        rest = &rest[start + "<comment".len()..];
        let Some(close) = rest.find('>') else { break };
        let attributes = &rest[..close];
        let body_start = &rest[close + 1..];
        let Some(end) = body_start.find("</comment>") else {
            break;
        };
        let body = unescape_xml(&body_start[..end]);
        rest = &body_start[end..];
        let language = attributes
            .split("xml:lang=\"")
            .nth(1)
            .and_then(|tail| tail.split('"').next());
        match language {
            None => {
                if untranslated.is_none() {
                    untranslated = Some(body);
                }
            }
            Some(language) => {
                if let Some(rank) = wanted.iter().position(|candidate| candidate == language) {
                    translated.push((rank, body));
                }
            }
        }
    }
    translated.sort_by_key(|(rank, _)| *rank);
    translated
        .into_iter()
        .map(|(_, body)| body)
        .next()
        .or(untranslated)
}

fn unescape_xml(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn parse_pairs(text: &str, separator: char) -> Vec<(String, String)> {
    text.lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter_map(|line| line.split_once(separator))
        .map(|(left, right)| (left.trim().to_owned(), right.trim().to_owned()))
        .collect()
}

fn parse_globs2(text: &str) -> Vec<GlobRule> {
    text.lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter_map(|line| {
            let mut fields = line.splitn(4, ':');
            let weight = fields.next()?.parse().ok()?;
            let mime = fields.next()?.to_owned();
            let pattern = fields.next()?.to_owned();
            let flags = fields.next().unwrap_or_default();
            Some(GlobRule {
                weight,
                mime,
                pattern,
                case_sensitive: flags.split(',').any(|flag| flag == "cs"),
            })
        })
        .collect()
}

fn has_wildcards(pattern: &str) -> bool {
    pattern.contains(['*', '?', '['])
}

/// `*.ext` with no other wildcard yields `.ext`.
fn simple_suffix(pattern: &str) -> Option<&str> {
    let suffix = pattern.strip_prefix('*')?;
    (suffix.starts_with('.') && !has_wildcards(suffix)).then_some(suffix)
}

/// fnmatch-style matching supporting `*`, `?`, and `[...]` classes (with `!` negation).
fn glob_match(pattern: &[u8], text: &[u8]) -> bool {
    let (mut p, mut t) = (0, 0);
    let mut backtrack: Option<(usize, usize)> = None;
    while t < text.len() {
        if p < pattern.len() {
            match pattern[p] {
                b'*' => {
                    backtrack = Some((p, t));
                    p += 1;
                    continue;
                }
                b'?' => {
                    p += 1;
                    t += 1;
                    continue;
                }
                b'[' => {
                    if let Some((matched, next)) = match_class(&pattern[p..], text[t])
                        && matched
                    {
                        p += next;
                        t += 1;
                        continue;
                    }
                }
                byte if byte == text[t] => {
                    p += 1;
                    t += 1;
                    continue;
                }
                _ => {}
            }
        }
        let Some((star, position)) = backtrack else {
            return false;
        };
        p = star + 1;
        t = position + 1;
        backtrack = Some((star, position + 1));
    }
    pattern[p..].iter().all(|byte| *byte == b'*')
}

/// Returns whether `byte` is in the class at the start of `pattern` and the class length.
fn match_class(pattern: &[u8], byte: u8) -> Option<(bool, usize)> {
    let mut index = 1;
    let negated = matches!(pattern.get(index), Some(b'!' | b'^'));
    if negated {
        index += 1;
    }
    let mut matched = false;
    let mut first = true;
    while let Some(&current) = pattern.get(index) {
        if current == b']' && !first {
            return Some((matched != negated, index + 1));
        }
        first = false;
        if pattern.get(index + 1) == Some(&b'-')
            && let Some(&end) = pattern.get(index + 2)
            && end != b']'
        {
            matched |= (current..=end).contains(&byte);
            index += 3;
        } else {
            matched |= current == byte;
            index += 1;
        }
    }
    None
}

fn parse_magic(bytes: &[u8]) -> Option<Vec<MagicEntry>> {
    let mut rest = bytes.strip_prefix(b"MIME-Magic\0\n")?;
    let mut entries = Vec::new();
    while !rest.is_empty() {
        if rest[0] != b'[' {
            return Some(entries);
        }
        let header_end = rest.iter().position(|byte| *byte == b'\n')?;
        let header = std::str::from_utf8(&rest[1..header_end]).ok()?;
        let header = header.strip_suffix(']')?;
        let (priority, mime) = header.split_once(':')?;
        let mut entry = MagicEntry {
            priority: priority.parse().ok()?,
            mime: mime.to_owned(),
            matchlets: Vec::new(),
        };
        rest = &rest[header_end + 1..];
        while !rest.is_empty() && rest[0] != b'[' {
            let (matchlet, consumed) = parse_matchlet(rest)?;
            if let Some(matchlet) = matchlet {
                entry.matchlets.push(matchlet);
            }
            rest = &rest[consumed..];
        }
        entries.push(entry);
    }
    Some(entries)
}

/// Parses one `[indent]>offset=len value[&mask][~word][+range]\n` line. Lines with unknown
/// trailing content are skipped (returned as `None`) per the specification.
fn parse_matchlet(line: &[u8]) -> Option<(Option<Matchlet>, usize)> {
    let mut cursor = 0;
    let read_number = |cursor: &mut usize| -> Option<usize> {
        let start = *cursor;
        while line.get(*cursor).is_some_and(u8::is_ascii_digit) {
            *cursor += 1;
        }
        std::str::from_utf8(&line[start..*cursor])
            .ok()?
            .parse()
            .ok()
    };
    let indent = if line.first() == Some(&b'>') {
        0
    } else {
        read_number(&mut cursor)?
    };
    if line.get(cursor) != Some(&b'>') {
        return None;
    }
    cursor += 1;
    let offset = read_number(&mut cursor)?;
    if line.get(cursor) != Some(&b'=') {
        return None;
    }
    cursor += 1;
    let length = usize::from(u16::from_be_bytes([
        *line.get(cursor)?,
        *line.get(cursor + 1)?,
    ]));
    cursor += 2;
    let mut value = line.get(cursor..cursor + length)?.to_vec();
    cursor += length;
    let mut mask = None;
    if line.get(cursor) == Some(&b'&') {
        mask = Some(line.get(cursor + 1..cursor + 1 + length)?.to_vec());
        cursor += 1 + length;
    }
    let mut word_size = 1;
    if line.get(cursor) == Some(&b'~') {
        cursor += 1;
        word_size = read_number(&mut cursor)?;
    }
    let mut range = 1;
    if line.get(cursor) == Some(&b'+') {
        cursor += 1;
        range = read_number(&mut cursor)?;
    }
    let newline = cursor + line[cursor..].iter().position(|byte| *byte == b'\n')?;
    let well_formed = newline == cursor;
    if well_formed && cfg!(target_endian = "little") && word_size > 1 && length % word_size == 0 {
        for chunk in value.chunks_mut(word_size) {
            chunk.reverse();
        }
        if let Some(mask) = &mut mask {
            for chunk in mask.chunks_mut(word_size) {
                chunk.reverse();
            }
        }
    }
    let matchlet = well_formed.then_some(Matchlet {
        indent: u32::try_from(indent).ok()?,
        offset,
        value,
        mask,
        range: range.max(1),
    });
    Some((matchlet, newline + 1))
}

fn matchlet_matches(matchlet: &Matchlet, data: &[u8]) -> bool {
    let length = matchlet.value.len();
    (matchlet.offset..matchlet.offset + matchlet.range).any(|start| {
        let Some(window) = data.get(start..start + length) else {
            return false;
        };
        match &matchlet.mask {
            None => window == matchlet.value.as_slice(),
            Some(mask) => window
                .iter()
                .zip(&matchlet.value)
                .zip(mask)
                .all(|((byte, value), mask)| byte & mask == value & mask),
        }
    })
}

/// A rule matches when one matchlet matches and, if it has children, one of them does too.
fn magic_entry_matches(entry: &MagicEntry, data: &[u8]) -> bool {
    fn subtree(matchlets: &[Matchlet], index: usize, data: &[u8]) -> bool {
        let indent = matchlets[index].indent;
        if !matchlet_matches(&matchlets[index], data) {
            return false;
        }
        let mut child = index + 1;
        let mut has_children = false;
        while child < matchlets.len() && matchlets[child].indent > indent {
            if matchlets[child].indent == indent + 1 {
                has_children = true;
                if subtree(matchlets, child, data) {
                    return true;
                }
            }
            child += 1;
        }
        !has_children
    }
    entry
        .matchlets
        .iter()
        .enumerate()
        .filter(|(_, matchlet)| matchlet.indent == 0)
        .any(|(index, _)| subtree(&entry.matchlets, index, data))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (tempfile::TempDir, MimeDatabase) {
        let dir = tempfile::tempdir().unwrap();
        let mime = dir.path().join("mime");
        fs::create_dir_all(mime.join("text")).unwrap();
        fs::write(
            mime.join("globs2"),
            "# comment\n50:text/plain:*.txt\n50:image/png:*.png\n50:application/gzip:*.gz\n\
             50:application/x-compressed-tar:*.tar.gz\n50:text/x-makefile:makefile\n\
             50:text/x-makefile:GNUmakefile:cs\n50:text/x-readme:README*\n\
             10:text/x-c:*.c:cs\n10:text/x-csrc:*.c\n50:text/x-dup:*.dup\n50:text/x-dup2:*.dup\n",
        )
        .unwrap();
        fs::write(mime.join("aliases"), "text/x-csrc text/x-c\n").unwrap();
        fs::write(
            mime.join("subclasses"),
            "application/x-compressed-tar application/gzip\ntext/x-makefile text/plain\n",
        )
        .unwrap();
        fs::write(
            mime.join("generic-icons"),
            "application/gzip:package-x-generic\n",
        )
        .unwrap();
        fs::write(mime.join("icons"), "").unwrap();
        let mut magic = b"MIME-Magic\0\n[50:image/png]\n>0=\0\x04\x89PNG\n".to_vec();
        magic.extend_from_slice(b"[40:text/x-dup2]\n>0=\0\x03DUP\n");
        // Nested rule: "PK\3\4" at 0 and "mimetype" at 30.
        magic.extend_from_slice(b"[60:application/x-nested]\n>0=\0\x02PK\n1>30=\0\x04mime\n");
        magic.extend_from_slice(b"[55:application/x-masked]\n>0=\0\x02\xF0\x0F&\xF0\x0F+4\n");
        fs::write(mime.join("magic"), magic).unwrap();
        fs::write(
            mime.join("text/plain.xml"),
            "<mime-type type=\"text/plain\"><comment>plain text document</comment>\
             <comment xml:lang=\"zh_TW\">純文字文件</comment>\
             <comment xml:lang=\"zh\">文本</comment></mime-type>",
        )
        .unwrap();
        let database = MimeDatabase::load(&[mime]);
        (dir, database)
    }

    #[test]
    fn globs_prefer_literal_then_longest_suffix_and_respect_case() {
        let (_dir, db) = fixture();
        assert_eq!(db.type_for_name("a.TXT").as_deref(), Some("text/plain"));
        assert_eq!(
            db.type_for_name("x.tar.gz").as_deref(),
            Some("application/x-compressed-tar")
        );
        assert_eq!(
            db.type_for_name("x.gz").as_deref(),
            Some("application/gzip")
        );
        assert_eq!(
            db.type_for_name("Makefile").as_deref(),
            Some("text/x-makefile")
        );
        assert_eq!(
            db.type_for_name("GNUmakefile").as_deref(),
            Some("text/x-makefile")
        );
        assert_eq!(db.type_for_name("gnumakefile"), None);
        assert_eq!(
            db.type_for_name("README.md").as_deref(),
            Some("text/x-readme")
        );
        // Aliases collapse equal weights into one canonical answer.
        assert_eq!(db.types_for_name("main.c"), vec!["text/x-c".to_owned()]);
        assert_eq!(db.types_for_name("main.C"), vec!["text/x-c".to_owned()]);
        assert_eq!(db.types_for_name("a.dup").len(), 2);
        assert_eq!(db.type_for_name("noext"), None);
    }

    #[test]
    fn glob_matcher_handles_classes_and_stars() {
        assert!(glob_match(b"*.[ch]", b"a.c"));
        assert!(!glob_match(b"*.[!ch]", b"a.c"));
        assert!(glob_match(b"a*b*c", b"aXXbYYc"));
        assert!(glob_match(b"[a-c]?", b"bz"));
        assert!(!glob_match(b"a*b", b"aXXc"));
    }

    #[test]
    fn magic_handles_nesting_masks_and_ranges() {
        let (_dir, db) = fixture();
        assert_eq!(
            db.type_for_data(b"\x89PNG\r\n", None).as_deref(),
            Some("image/png")
        );
        let mut zip = b"PK".to_vec();
        zip.resize(30, 0);
        assert_eq!(
            db.type_for_data(&zip, None),
            None,
            "child rule must also match"
        );
        zip.extend_from_slice(b"mimetype");
        assert_eq!(
            db.type_for_data(&zip, None).as_deref(),
            Some("application/x-nested")
        );
        assert_eq!(
            db.type_for_data(b"zz\xFA\x0Fqq", None).as_deref(),
            Some("application/x-masked"),
            "mask ignores low nibble, range scans offsets 0..4"
        );
    }

    #[test]
    fn path_detection_uses_magic_to_break_glob_ties_and_for_unknown_names() {
        let (dir, db) = fixture();
        let tie = dir.path().join("x.dup");
        fs::write(&tie, b"DUP data").unwrap();
        assert_eq!(db.type_for_path(&tie).0, "text/x-dup2");
        let png = dir.path().join("no_extension");
        fs::write(&png, b"\x89PNG\r\n\x1a\n").unwrap();
        assert_eq!(
            db.type_for_path(&png),
            ("image/png".to_owned(), MimeSource::Magic)
        );
        let text = dir.path().join("notes");
        fs::write(&text, "hello 世界\n").unwrap();
        assert_eq!(db.type_for_path(&text).0, TEXT_PLAIN);
        let binary = dir.path().join("blob");
        fs::write(&binary, [0_u8, 1, 2, 3]).unwrap();
        assert_eq!(db.type_for_path(&binary).0, OCTET_STREAM);
        assert_eq!(db.type_for_path(dir.path()).0, DIRECTORY);
        let dangling = dir.path().join("dangling");
        std::os::unix::fs::symlink(dir.path().join("missing"), &dangling).unwrap();
        assert_eq!(db.type_for_path(&dangling).0, SYMLINK);
    }

    #[test]
    fn ancestry_and_icon_names_follow_parents_and_generic_icons() {
        let (_dir, db) = fixture();
        assert_eq!(
            db.ancestry("application/x-compressed-tar"),
            vec![
                "application/x-compressed-tar".to_owned(),
                "application/gzip".to_owned(),
                OCTET_STREAM.to_owned()
            ]
        );
        assert!(db.is_a("text/x-makefile", TEXT_PLAIN));
        assert!(
            db.is_a("text/x-csrc", TEXT_PLAIN),
            "aliases and implicit text parent"
        );
        let icons = db.icon_names("application/x-compressed-tar");
        assert_eq!(icons[0], "application-x-compressed-tar");
        assert!(icons.contains(&"package-x-generic".to_owned()));
        assert_eq!(
            icons.last().map(String::as_str),
            Some("application-x-generic")
        );
        let text_icons = db.icon_names("text/x-makefile");
        assert!(text_icons.contains(&"text-x-generic".to_owned()));
        assert_eq!(db.icon_names(DIRECTORY)[1], "folder");
    }

    #[test]
    fn comment_prefers_locale_then_language_then_default() {
        let (_dir, db) = fixture();
        assert_eq!(
            db.comment(TEXT_PLAIN, Some("zh_TW.UTF-8")).as_deref(),
            Some("純文字文件")
        );
        assert_eq!(
            db.comment(TEXT_PLAIN, Some("zh_CN.UTF-8")).as_deref(),
            Some("文本")
        );
        assert_eq!(
            db.comment(TEXT_PLAIN, None).as_deref(),
            Some("plain text document")
        );
    }

    #[test]
    fn system_database_classifies_common_files_when_installed() {
        let db = MimeDatabase::global();
        if db.is_empty() {
            return;
        }
        assert_eq!(db.type_for_name("photo.JPG").as_deref(), Some("image/jpeg"));
        assert_eq!(db.type_for_name("lib.rs").as_deref(), Some("text/rust"));
        assert!(
            db.icon_names("image/jpeg")
                .contains(&"image-x-generic".to_owned())
        );
        assert_eq!(db.type_for_path(Path::new("/bin/sh")).1, MimeSource::Magic);
    }
}
