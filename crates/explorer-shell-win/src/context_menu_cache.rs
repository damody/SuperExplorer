//! Remembered appearance of Shell context menus, keyed by what decides their contents.
//!
//! A queried Shell menu is bound to the exact selection (`IContextMenu` invokes against the items
//! it was created for), so it can never be reused to run a command. Only its look is cached: the
//! next right-click on the same selection shows the remembered rows and icons while the real
//! menu is queried in the background. A row picked before that query finishes is matched by its
//! label path against the real menu and invoked there; nothing runs from cached data.
//!
//! Item names inside quoted label text ("Extract to "archive\"") are stored as placeholders and
//! filled with the current selection's names, so the preview and the label match both follow the
//! item that was actually clicked.
#![allow(
    unsafe_code,
    reason = "reading and building HMENU rows requires the documented Win32 menu API"
)]

use std::{
    fmt::Write as _,
    hash::{Hash, Hasher},
    io::Read as _,
    path::{Path, PathBuf},
    sync::OnceLock,
    time::SystemTime,
};

use explorer_model::{
    ContextMenuInvocationProfile, ContextMenuRequest, LocationDescriptor, ShellContextMenuTarget,
};
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, WPARAM},
        Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateDIBSection, DIB_RGB_COLORS, HBITMAP,
        },
        UI::WindowsAndMessaging::{
            AppendMenuW, CreatePopupMenu, DestroyMenu, GetMenuItemCount, GetMenuItemInfoW,
            HBMMENU_CALLBACK, HMENU, MENU_ITEM_FLAGS, MENUITEMINFOW, MF_CHECKED, MF_GRAYED,
            MF_POPUP, MF_SEPARATOR, MF_STRING, MFS_CHECKED, MFS_DISABLED, MFS_GRAYED,
            MFT_OWNERDRAW, MFT_SEPARATOR, MIIM_BITMAP, MIIM_FTYPE, MIIM_ID, MIIM_STATE,
            MIIM_STRING, MIIM_SUBMENU, SendMessageW, SetMenuItemInfoW, WM_INITMENUPOPUP,
        },
    },
    core::{PCWSTR, PWSTR},
};

/// First command id of cached preview rows. Above the quick-command range (0xC000) and the
/// Shell range, so a preview selection is never mistaken for a real command.
pub(crate) const PREVIEW_COMMAND_FIRST: u32 = 0xD000;
const PREVIEW_COMMAND_LIMIT: usize = 0x1000;
const MAXIMUM_DEPTH: usize = 4;
const MAXIMUM_ENTRIES: usize = 512;
const MAXIMUM_FILE_BYTES: u64 = 2 * 1024 * 1024;
const MAXIMUM_CACHE_BYTES: u64 = 64 * 1024 * 1024;
const MAXIMUM_CACHED_MENUS: usize = 128;
const MAXIMUM_ICON_DIMENSION: u16 = 64;
const CACHE_DIRECTORY_ENV: &str = "EXPLORER_CONTEXT_MENU_CACHE_DIR";
const CACHE_ENABLED_ENV: &str = "EXPLORER_CONTEXT_MENU_CACHE";
const PLACEHOLDER: char = '\u{1}';

/// One remembered menu row. Labels are templates (see [`MenuNames::templatize`]).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum CachedEntry {
    Separator,
    Item {
        label: String,
        disabled: bool,
        checked: bool,
        submenu: Option<Vec<CachedEntry>>,
        icon: Option<MenuIcon>,
    },
}

/// Top-down BGRA pixels copied from the Shell, independent of its GDI handle lifetime.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct MenuIcon {
    width: u16,
    height: u16,
    pixels: Vec<u8>,
}

impl MenuIcon {
    fn capture(bitmap: HBITMAP) -> Option<Option<Self>> {
        if bitmap.is_invalid() || (bitmap.0 as usize) <= 11 {
            return Some(None);
        }
        if bitmap == HBMMENU_CALLBACK {
            return None;
        }
        let (width, height, _, pixels) =
            crate::icon::bitmap_bgra(bitmap, MAXIMUM_ICON_DIMENSION).ok()?;
        Some(Some(Self {
            width,
            height,
            pixels,
        }))
    }

    fn create_bitmap(&self) -> Option<crate::native::OwnedBitmap> {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: i32::from(self.width),
                biHeight: -i32::from(self.height),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        // SAFETY: `info` describes a top-down 32-bit bitmap and `bits` is writable storage.
        let raw = unsafe {
            CreateDIBSection(
                None,
                &raw const info,
                DIB_RGB_COLORS,
                &raw mut bits,
                None,
                0,
            )
        }
        .ok()?;
        // SAFETY: CreateDIBSection transfers the HBITMAP to us.
        let bitmap = unsafe { crate::native::OwnedBitmap::from_raw(raw) }?;
        if bits.is_null() {
            return None;
        }
        // SAFETY: validated dimensions give the DIB exactly the same stride and byte count.
        unsafe {
            std::ptr::copy_nonoverlapping(self.pixels.as_ptr(), bits.cast(), self.pixels.len())
        };
        Some(bitmap)
    }

    fn encode(&self, output: &mut String) {
        const HEX: &[u8] = b"0123456789abcdef";
        let _ = write!(output, "\t{}x{}:", self.width, self.height);
        for &byte in &self.pixels {
            output.push(char::from(HEX[usize::from(byte >> 4)]));
            output.push(char::from(HEX[usize::from(byte & 15)]));
        }
    }

    fn decode(text: &str) -> Option<Self> {
        let (dimensions, hex) = text.split_once(':')?;
        let (width, height) = dimensions.split_once('x')?;
        let width = width.parse::<u16>().ok()?;
        let height = height.parse::<u16>().ok()?;
        if !(1..=MAXIMUM_ICON_DIMENSION).contains(&width)
            || !(1..=MAXIMUM_ICON_DIMENSION).contains(&height)
            || hex.len() != usize::from(width) * usize::from(height) * 8
        {
            return None;
        }
        let digit = |value: u8| match value {
            b'0'..=b'9' => Some(value - b'0'),
            b'a'..=b'f' => Some(value - b'a' + 10),
            _ => None,
        };
        let pixels = hex
            .as_bytes()
            .chunks_exact(2)
            .map(|pair| Some((digit(pair[0])? << 4) | digit(pair[1])?))
            .collect::<Option<Vec<_>>>()?;
        Some(Self {
            width,
            height,
            pixels,
        })
    }
}

/// Names of the clicked selection that Shell handlers commonly quote in their labels.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct MenuNames {
    name: Option<String>,
    stem: Option<String>,
    parent: Option<String>,
}

/// Cache identity plus the names used to template and fill labels for one right-click.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct MenuCacheContext {
    pub(crate) key: String,
    pub(crate) names: MenuNames,
    pub(crate) app_rows: AppRows,
}

/// The application-owned rows the context menu appends after the Shell's own, in that order.
/// They depend on request state, so a remembered menu of another request may need them changed.
#[allow(
    clippy::struct_excessive_bools,
    reason = "one independent flag per application-owned row"
)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct AppRows {
    pub(crate) paste: bool,
    pub(crate) open_file_location: bool,
    pub(crate) bookmark: bool,
    pub(crate) close_lock_owners: bool,
}

impl AppRows {
    fn from_request(request: &ContextMenuRequest) -> Self {
        let item_menu = matches!(request.target, ShellContextMenuTarget::Items { .. });
        Self {
            paste: request.paste_available,
            open_file_location: item_menu && request.open_file_location,
            bookmark: item_menu,
            close_lock_owners: item_menu && request.close_lock_owners,
        }
    }

    fn labels(self) -> impl Iterator<Item = &'static str> {
        [
            (self.paste, APP_ROW_LABELS[0]),
            (self.open_file_location, APP_ROW_LABELS[1]),
            (self.bookmark, APP_ROW_LABELS[2]),
            (self.close_lock_owners, APP_ROW_LABELS[3]),
        ]
        .into_iter()
        .filter_map(|(shown, label)| shown.then_some(label))
    }
}

/// Exact labels of the application-owned rows, as `show_with_presenter` appends them. The
/// Shell's own Paste carries a mnemonic ("貼上(&P)"), so it never equals the app's "貼上".
const APP_ROW_LABELS: [&str; 4] = ["貼上", "開啟檔案路徑", "加入書籤", "關閉所有鎖定的程序"];

fn is_app_row(entry: &CachedEntry) -> bool {
    matches!(entry, CachedEntry::Item { label, submenu: None, .. }
        if APP_ROW_LABELS.contains(&label.as_str()))
}

/// Replaces the trailing application-owned block of a remembered menu with the rows `rows`
/// asks for. The block is the run after the last top-level separator when every row in it is
/// application-owned; a menu without one (a background without Paste) gets one appended.
pub(crate) fn adjust_app_rows(mut entries: Vec<CachedEntry>, rows: AppRows) -> Vec<CachedEntry> {
    if let Some(separator) = entries
        .iter()
        .rposition(|entry| matches!(entry, CachedEntry::Separator))
        && separator + 1 < entries.len()
        && entries[separator + 1..].iter().all(is_app_row)
    {
        entries.truncate(separator);
    }
    let mut labels = rows.labels().peekable();
    if labels.peek().is_some() {
        entries.push(CachedEntry::Separator);
        entries.extend(labels.map(|label| CachedEntry::Item {
            label: label.to_owned(),
            disabled: false,
            checked: false,
            submenu: None,
            icon: None,
        }));
    }
    entries
}

/// The parts of a cache key that decide which remembered menus are close to it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct KeyParts<'a> {
    profile: char,
    flags: [char; 3],
    target: &'a str,
}

fn parse_key(key: &str) -> Option<KeyParts<'_>> {
    let (head, target) = key.split_once(':')?;
    let mut characters = head.chars();
    let profile = characters.next()?;
    let flags = [characters.next()?, characters.next()?, characters.next()?];
    (characters.next().is_none() && !target.is_empty()).then_some(KeyParts {
        profile,
        flags,
        target,
    })
}

/// `("1" | "n", kinds)` when the target is files only: each kind an extension or `noext`.
fn file_target(target: &str) -> Option<(&str, &str)> {
    let (count, kinds) = target.split_once(':')?;
    kinds
        .split(',')
        .all(|kind| kind.starts_with('.') || kind == "noext")
        .then_some((count, kinds))
}

/// How far `candidate`'s remembered menu is from what `wanted` will show; lower is nearer.
///
/// * Same target and profile, other request flags: the Shell rows are identical, only the
///   application-owned rows differ, and [`adjust_app_rows`] fixes those: 1-3.
/// * Same target, other profile (Shift adds extended verbs): 11-13.
/// * Files of another extension, same single/multiple selection: a last resort, since the
///   Shell rows of another file type differ a little: 101-113.
///
/// `None` for anything else (a folder for a file, a background for a folder, ...): their menus
/// differ so much that today's quick commands are the better preview.
fn fallback_rank(wanted: KeyParts<'_>, candidate: KeyParts<'_>) -> Option<u32> {
    let flag_difference = wanted
        .flags
        .iter()
        .zip(candidate.flags)
        .map(|(wanted, candidate)| u32::from(*wanted != candidate))
        .sum::<u32>();
    let profile_difference = if wanted.profile == candidate.profile {
        0
    } else {
        10
    };
    let distance = flag_difference + profile_difference;
    if wanted.target == candidate.target {
        return (distance > 0).then_some(distance);
    }
    let (wanted_count, _) = file_target(wanted.target)?;
    let (candidate_count, _) = file_target(candidate.target)?;
    (wanted_count == candidate_count).then_some(100 + distance)
}

/// Picks the nearest remembered key for `wanted` among `candidates` (key, last written).
/// Ties go to the most recently written menu.
pub(crate) fn choose_fallback<'a>(
    wanted: &str,
    candidates: &'a [CacheCandidate],
) -> Option<(&'a str, u32)> {
    let wanted = parse_key(wanted)?;
    candidates
        .iter()
        .filter_map(|(key, written)| {
            let rank = fallback_rank(wanted, parse_key(key)?)?;
            Some((key.as_str(), rank, *written))
        })
        .min_by(|left, right| left.1.cmp(&right.1).then(right.2.cmp(&left.2)))
        .map(|(key, rank, _)| (key, rank))
}

/// Same-target keys that differ only in profile or request flags.
fn sibling_keys(wanted: KeyParts<'_>) -> Vec<String> {
    let mut keys = Vec::with_capacity(16);
    for profile in ['n', 'x'] {
        for bits in 0_u8..8 {
            let flag = |bit: u8, name: char| if bits & bit != 0 { name } else { '-' };
            keys.push(format!(
                "{profile}{}{}{}:{}",
                flag(1, 'p'),
                flag(2, 'o'),
                flag(4, 'l'),
                wanted.target
            ));
        }
    }
    keys
}

/// Upper bound on cache files read while looking for another extension's menu.
const MAXIMUM_SCANNED_FILES: usize = 256;

type CacheCandidate = (String, SystemTime);

struct PreviewIndex {
    directory: PathBuf,
    modified: SystemTime,
    candidates: Vec<CacheCandidate>,
}

static PREVIEW_INDEX: OnceLock<PreviewIndex> = OnceLock::new();

/// Builds the fallback index while the spare worker is idle. A click can use it only once
/// it is fully published, and uses the regular lookup if another worker changed the directory.
pub(crate) fn prewarm_preview_index(keep_going: &dyn Fn() -> bool) {
    if keep_going()
        && cache_enabled()
        && let Some(directory) = cache_directory()
        && let Some(index) = build_preview_index(directory, keep_going)
    {
        let _ = PREVIEW_INDEX.set(index);
    }
}

fn build_preview_index(directory: PathBuf, keep_going: &dyn Fn() -> bool) -> Option<PreviewIndex> {
    let modified = directory_modified(&directory)?;
    let mut candidates = Vec::new();
    for (index, entry) in std::fs::read_dir(&directory).ok()?.enumerate() {
        if index == MAXIMUM_SCANNED_FILES || !keep_going() {
            return None;
        }
        if let Some(candidate) = read_candidate(&entry.ok()?.path()) {
            candidates.push(candidate);
        }
    }
    (directory_modified(&directory)? == modified).then_some(PreviewIndex {
        directory,
        modified,
        candidates,
    })
}

fn directory_modified(directory: &Path) -> Option<SystemTime> {
    std::fs::metadata(directory).ok()?.modified().ok()
}

fn cache_file_modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path)
        .ok()
        .filter(|metadata| metadata.len() <= MAXIMUM_FILE_BYTES)?
        .modified()
        .ok()
}

fn read_candidate(path: &Path) -> Option<CacheCandidate> {
    if path.extension().is_none_or(|extension| extension != "menu") {
        return None;
    }
    let modified = cache_file_modified(path)?;
    Some((read_header(path)?, modified))
}

/// Keys and write times of remembered menus that could stand in for `key`. Same-target
/// siblings are found by name (at most 16 metadata reads); the directory is scanned for other
/// extensions only for a file target that has no sibling.
fn fallback_candidates(directory: &Path, key: &str) -> Vec<CacheCandidate> {
    let Some(wanted) = parse_key(key) else {
        return Vec::new();
    };
    let mut candidates = sibling_keys(wanted)
        .into_iter()
        .filter(|candidate| candidate != key)
        .filter_map(|candidate| {
            let time = cache_file_modified(&cache_file(directory, &candidate))?;
            Some((candidate, time))
        })
        .collect::<Vec<_>>();
    if !candidates.is_empty() || wanted.target.contains('@') || file_target(wanted.target).is_none()
    {
        return candidates;
    }
    let Ok(entries) = std::fs::read_dir(directory) else {
        return candidates;
    };
    for entry in entries.flatten().take(MAXIMUM_SCANNED_FILES) {
        if let Some(candidate) = read_candidate(&entry.path())
            && candidate.0 != key
        {
            candidates.push(candidate);
        }
    }
    candidates
}

/// The key a cache file was written for (its first line).
fn read_header(path: &Path) -> Option<String> {
    use std::io::BufRead as _;
    let file = std::fs::File::open(path).ok()?;
    let mut line = String::new();
    std::io::BufReader::new(file)
        .take(1024)
        .read_line(&mut line)
        .ok()?;
    line.trim_end_matches(['\r', '\n'])
        .strip_prefix("key\t")
        .map(str::to_owned)
}

/// Where a preview's rows came from.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PreviewSource {
    /// This exact request shape was remembered.
    Exact,
    /// The nearest remembered shape, with its [`fallback_rank`].
    Nearest(u32),
}

/// The remembered rows for this right-click: its own, or else the nearest remembered shape
/// with the application-owned rows changed to this request. Rows only ever preview; a picked
/// row is still resolved by label path against the real menu.
pub(crate) fn load_preview(
    context: &MenuCacheContext,
) -> Option<(Vec<CachedEntry>, PreviewSource)> {
    let preview = load_preview_at(context, &cache_directory()?, PREVIEW_INDEX.get())?;
    match preview.1 {
        PreviewSource::Exact | PreviewSource::Nearest(1..=3) => Some(preview),
        // Different invocation profiles and selections can add entirely different Shell rows.
        PreviewSource::Nearest(_) => None,
    }
}

fn load_preview_at(
    context: &MenuCacheContext,
    directory: &Path,
    index: Option<&PreviewIndex>,
) -> Option<(Vec<CachedEntry>, PreviewSource)> {
    if let Some(text) = read_cache(directory, &context.key) {
        if text == native_menu_record(&context.key) {
            return None;
        }
        if let Some(entries) = decode(&context.key, &text) {
            return Some((entries, PreviewSource::Exact));
        }
    }
    let scanned;
    let candidates = if let Some(index) = index.filter(|index| {
        index.directory == directory && directory_modified(directory) == Some(index.modified)
    }) {
        &index.candidates
    } else {
        scanned = fallback_candidates(directory, &context.key);
        &scanned
    };
    let (key, rank) = choose_fallback(&context.key, candidates)?;
    let entries = load(directory, key)?;
    Some((
        adjust_app_rows(entries, context.app_rows),
        PreviewSource::Nearest(rank),
    ))
}

fn useful_name(value: Option<&std::ffi::OsStr>) -> Option<String> {
    let value = value?.to_string_lossy().into_owned();
    // Very short names would match unrelated words inside a quoted label.
    (value.chars().count() >= 3).then_some(value)
}

impl MenuNames {
    fn from_request(request: &ContextMenuRequest) -> Self {
        match &request.target {
            ShellContextMenuTarget::Items { parent, items } => {
                let parent = match parent {
                    LocationDescriptor::FileSystem(path) => useful_name(path.file_name()),
                    _ => None,
                };
                if let [item] = items.as_slice()
                    && let LocationDescriptor::FileSystem(path) = &item.location
                {
                    let name = useful_name(path.file_name());
                    let stem =
                        useful_name(path.file_stem()).filter(|stem| Some(stem) != name.as_ref());
                    Self { name, stem, parent }
                } else {
                    Self {
                        name: None,
                        stem: None,
                        parent,
                    }
                }
            }
            ShellContextMenuTarget::Background { parent } => Self {
                name: None,
                stem: None,
                parent: match parent {
                    LocationDescriptor::FileSystem(path) => useful_name(path.file_name()),
                    _ => None,
                },
            },
        }
    }

    fn substitutions(&self) -> [(char, Option<&str>); 3] {
        // Longest first: the full name contains the stem.
        [
            ('N', self.name.as_deref()),
            ('S', self.stem.as_deref()),
            ('P', self.parent.as_deref()),
        ]
    }

    /// Replaces the selection's names inside quoted label text with placeholders.
    pub(crate) fn templatize(&self, label: &str) -> String {
        let mut output = String::with_capacity(label.len());
        let mut rest = label;
        while let Some((inner_start, inner_end, after_close)) = next_quote(rest) {
            output.push_str(&rest[..inner_start]);
            let mut inner = rest[inner_start..inner_end].to_owned();
            for (token, value) in self.substitutions() {
                if let Some(value) = value {
                    inner = inner.replace(value, &format!("{PLACEHOLDER}{token}"));
                }
            }
            output.push_str(&inner);
            output.push_str(&rest[inner_end..after_close]);
            rest = &rest[after_close..];
        }
        output.push_str(rest);
        output
    }

    /// Fills placeholders with this selection's names. A missing name leaves the text empty.
    pub(crate) fn concretize(&self, template: &str) -> String {
        let mut output = String::with_capacity(template.len());
        let mut characters = template.chars();
        while let Some(character) = characters.next() {
            if character != PLACEHOLDER {
                output.push(character);
                continue;
            }
            let token = characters.next();
            let value = self
                .substitutions()
                .into_iter()
                .find(|(name, _)| Some(*name) == token)
                .and_then(|(_, value)| value);
            output.push_str(value.unwrap_or_default());
        }
        output
    }
}

/// Finds the next quoted span as byte offsets: (text start, text end, end of closing quote).
fn next_quote(text: &str) -> Option<(usize, usize, usize)> {
    const PAIRS: [(char, char); 3] = [
        ('"', '"'),
        ('\u{201C}', '\u{201D}'),
        ('\u{300C}', '\u{300D}'),
    ];
    let (open, (opening, closing)) = text.char_indices().find_map(|(index, character)| {
        PAIRS
            .iter()
            .find(|(opening, _)| *opening == character)
            .map(|pair| (index, *pair))
    })?;
    let inner_start = open + opening.len_utf8();
    let inner_end = inner_start + text[inner_start..].find(closing)?;
    Some((inner_start, inner_end, inner_end + closing.len_utf8()))
}

/// Comparable form of a menu label: mnemonic markers, accelerator tabs and padding removed.
pub(crate) fn normalize_label(label: &str) -> String {
    let mut output = String::with_capacity(label.len());
    let characters = label.chars().collect::<Vec<_>>();
    let mut index = 0;
    while index < characters.len() {
        let character = characters[index];
        // "(&X)" mnemonic suffix used by localized Shell menus.
        if character == '('
            && characters.get(index + 1) == Some(&'&')
            && characters.get(index + 3) == Some(&')')
        {
            index += 4;
            continue;
        }
        if character == '&' {
            if characters.get(index + 1) == Some(&'&') {
                output.push('&');
                index += 2;
            } else {
                index += 1;
            }
            continue;
        }
        output.push(if character == '\t' { ' ' } else { character });
        index += 1;
    }
    output.trim().to_owned()
}

fn item_kind(path: &Path) -> String {
    if path.parent().is_none() {
        return "drive".to_owned();
    }
    let remote = path.to_string_lossy().starts_with(r"\\");
    // Network metadata can stall; there the extension alone decides.
    if !remote && std::fs::metadata(path).is_ok_and(|metadata| metadata.is_dir()) {
        return "dir".to_owned();
    }
    path.extension().map_or_else(
        || "noext".to_owned(),
        |extension| format!(".{}", extension.to_string_lossy().to_lowercase()),
    )
}

fn cache_enabled() -> bool {
    std::env::var_os(CACHE_ENABLED_ENV).is_none_or(|value| value != "0")
}

/// Everything that changes which rows the menu has: target kind, extension, extended verbs, and
/// the application rows that depend on request state.
pub(crate) fn cache_context(request: &ContextMenuRequest) -> Option<MenuCacheContext> {
    if !cache_enabled() || request.requested_verb.is_some() {
        return None;
    }
    let target = match &request.target {
        ShellContextMenuTarget::Background {
            parent: LocationDescriptor::FileSystem(_),
        } => "bg".to_owned(),
        ShellContextMenuTarget::Items { items, .. } if !items.is_empty() => {
            let mut kinds = Vec::new();
            for item in items {
                let LocationDescriptor::FileSystem(path) = &item.location else {
                    return None;
                };
                let kind = item_kind(path);
                if !kinds.contains(&kind) {
                    kinds.push(kind);
                }
                if kinds.len() > 4 {
                    kinds = vec!["mixed".to_owned()];
                    break;
                }
            }
            kinds.sort();
            let count = if items.len() == 1 { "1" } else { "n" };
            format!("{count}:{}", kinds.join(","))
        }
        _ => return None,
    };
    let flag = |enabled: bool, name: char| if enabled { name } else { '-' };
    let key = format!(
        "{}{}{}{}:{target}",
        match request.invocation_profile {
            ContextMenuInvocationProfile::Explorer => 'n',
            ContextMenuInvocationProfile::ExplorerExtended => 'x',
        },
        flag(request.paste_available, 'p'),
        flag(request.open_file_location, 'o'),
        flag(request.close_lock_owners, 'l'),
    );
    Some(MenuCacheContext {
        key,
        names: MenuNames::from_request(request),
        app_rows: AppRows::from_request(request),
    })
}

/// A menu used on the first frame must describe the same paths. Shell handlers may add
/// commands or choose different icons for two items with the same extension.
pub(crate) fn exact_cache_context(request: &ContextMenuRequest) -> Option<MenuCacheContext> {
    let mut context = cache_context(request)?;
    let mut hash = std::hash::DefaultHasher::new();
    match &request.target {
        ShellContextMenuTarget::Items { parent, items } => {
            parent.path()?.hash(&mut hash);
            for item in items {
                item.location.path()?.hash(&mut hash);
            }
        }
        ShellContextMenuTarget::Background { parent } => parent.path()?.hash(&mut hash),
    }
    let dark = matches!(
        request.color_scheme,
        explorer_model::ContextMenuColorScheme::Dark
    );
    dark.hash(&mut hash);
    // Prior entries could be captured after a native menu had reset its owner-draw rows.
    "immersive-v3".hash(&mut hash);
    let _ = write!(context.key, "@{:016x}", hash.finish());
    Some(context)
}

fn cache_directory() -> Option<PathBuf> {
    if let Some(directory) = std::env::var_os(CACHE_DIRECTORY_ENV) {
        return Some(PathBuf::from(directory));
    }
    std::env::var_os("LOCALAPPDATA").map(|base| {
        PathBuf::from(base)
            .join("RustGpuiExplorer")
            .join("context-menu-cache")
            .join("v2")
    })
}

fn cache_file(directory: &Path, key: &str) -> PathBuf {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in key.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    directory.join(format!("{hash:016x}.menu"))
}

/// Serializes rows as `depth<TAB>flags<TAB>label` and optional icon data after the key header.
pub(crate) fn encode(key: &str, entries: &[CachedEntry]) -> String {
    fn write(entries: &[CachedEntry], depth: usize, output: &mut String) {
        for entry in entries {
            match entry {
                CachedEntry::Separator => {
                    let _ = writeln!(output, "{depth}\tS\t");
                }
                CachedEntry::Item {
                    label,
                    disabled,
                    checked,
                    submenu,
                    icon,
                } => {
                    let mut flags = String::new();
                    if submenu.is_some() {
                        flags.push('P');
                    }
                    if *disabled {
                        flags.push('D');
                    }
                    if *checked {
                        flags.push('C');
                    }
                    if flags.is_empty() {
                        flags.push('-');
                    }
                    let label = label.replace(['\t', '\r', '\n'], " ");
                    let _ = write!(output, "{depth}\t{flags}\t{label}");
                    if let Some(icon) = icon {
                        icon.encode(output);
                    }
                    output.push('\n');
                    if let Some(children) = submenu {
                        write(children, depth + 1, output);
                    }
                }
            }
        }
    }
    let mut output = format!("key\t{key}\n");
    write(entries, 0, &mut output);
    output
}

/// Parses [`encode`] output for `key`. Returns `None` for another key or any malformed line.
#[allow(
    clippy::items_after_statements,
    reason = "the recursive builder is local to decoding"
)]
pub(crate) fn decode(key: &str, text: &str) -> Option<Vec<CachedEntry>> {
    let mut lines = text.lines();
    if lines.next()? != format!("key\t{key}") {
        return None;
    }
    let mut rows = Vec::new();
    for line in lines {
        let mut fields = line.splitn(4, '\t');
        let depth = fields.next()?.parse::<usize>().ok()?;
        let flags = fields.next()?;
        let label = fields.next()?.to_owned();
        let icon = match fields.next() {
            Some(data) => Some(MenuIcon::decode(data)?),
            None => None,
        };
        if depth > MAXIMUM_DEPTH || rows.len() == MAXIMUM_ENTRIES {
            return None;
        }
        rows.push((depth, flags.to_owned(), label, icon));
    }
    fn build(
        rows: &[(usize, String, String, Option<MenuIcon>)],
        index: &mut usize,
        depth: usize,
    ) -> Option<Vec<CachedEntry>> {
        let mut entries = Vec::new();
        while let Some((row_depth, flags, label, icon)) = rows.get(*index) {
            if *row_depth < depth {
                break;
            }
            if *row_depth > depth {
                return None;
            }
            *index += 1;
            if flags == "S" {
                entries.push(CachedEntry::Separator);
                continue;
            }
            let submenu = if flags.contains('P') {
                Some(build(rows, index, depth + 1)?)
            } else {
                None
            };
            entries.push(CachedEntry::Item {
                label: label.clone(),
                disabled: flags.contains('D'),
                checked: flags.contains('C'),
                submenu,
                icon: icon.clone(),
            });
        }
        Some(entries)
    }
    let mut index = 0;
    let entries = build(&rows, &mut index, 0)?;
    (index == rows.len() && !entries.is_empty()).then_some(entries)
}

/// Loads the remembered rows for `key`, if any.
fn load(directory: &Path, key: &str) -> Option<Vec<CachedEntry>> {
    decode(key, &read_cache(directory, key)?)
}

fn read_cache(directory: &Path, key: &str) -> Option<String> {
    let file = std::fs::File::open(cache_file(directory, key)).ok()?;
    let mut text = String::new();
    let bytes = file
        .take(MAXIMUM_FILE_BYTES + 1)
        .read_to_string(&mut text)
        .ok()?;
    if u64::try_from(bytes).ok()? > MAXIMUM_FILE_BYTES {
        return None;
    }
    Some(text)
}

/// Remembers rows for `key`. Written to a temporary file and renamed, because the worker
/// process may be terminated at any moment after it answers.
pub(crate) fn store(key: &str, entries: &[CachedEntry]) {
    store_record(key, &encode(key, entries));
}

fn native_menu_record(key: &str) -> String {
    format!("key\t{key}\nnative\n")
}

pub(crate) fn remember_native_menu(key: &str) {
    store_record(key, &native_menu_record(key));
}

fn store_record(key: &str, text: &str) {
    let Some(directory) = cache_directory() else {
        return;
    };
    let path = cache_file(&directory, key);
    if text.len() as u64 > MAXIMUM_FILE_BYTES {
        return;
    }
    let existed = cache_file_modified(&path).is_some();
    if existed && std::fs::read_to_string(&path).is_ok_and(|existing| existing == text) {
        return;
    }
    let temporary = path.with_extension(format!("{}.tmp", std::process::id()));
    let written = std::fs::create_dir_all(&directory)
        .and_then(|()| std::fs::write(&temporary, text))
        .and_then(|()| std::fs::rename(&temporary, &path));
    if let Err(error) = written {
        let _ = std::fs::remove_file(&temporary);
        tracing::debug!(%error, "context menu appearance cache was not written");
    } else if !existed {
        trim_cache(&directory, &path);
    }
}

fn trim_cache(directory: &Path, just_written: &Path) {
    let Ok(files) = std::fs::read_dir(directory) else {
        return;
    };
    let mut candidates = files
        .flatten()
        .filter_map(|file| {
            let path = file.path();
            let stem = path.file_stem()?.to_str()?;
            if path.extension()?.to_str()? != "menu"
                || stem.len() != 16
                || !stem.bytes().all(|byte| byte.is_ascii_hexdigit())
            {
                return None;
            }
            let metadata = file.metadata().ok()?;
            metadata
                .is_file()
                .then_some((metadata.modified().ok()?, metadata.len(), path))
        })
        .collect::<Vec<_>>();
    let mut count = candidates.len();
    let mut bytes = candidates
        .iter()
        .fold(0_u64, |sum, (_, size, _)| sum.saturating_add(*size));
    if count <= MAXIMUM_CACHED_MENUS && bytes <= MAXIMUM_CACHE_BYTES {
        return;
    }
    candidates.sort_unstable();
    for (time, size, path) in candidates {
        if count <= MAXIMUM_CACHED_MENUS && bytes <= MAXIMUM_CACHE_BYTES {
            break;
        }
        if path != just_written
            && read_header(&path)
                .is_some_and(|key| key.contains('@') && cache_file(directory, &key) == path)
            && cache_file_modified(&path) == Some(time)
            && std::fs::remove_file(&path).is_ok()
        {
            count -= 1;
            bytes = bytes.saturating_sub(size);
        }
    }
}

#[allow(
    clippy::struct_excessive_bools,
    reason = "mirrors independent Win32 menu item flags"
)]
struct MenuRow {
    id: u32,
    separator: bool,
    owner_draw: bool,
    disabled: bool,
    checked: bool,
    submenu: HMENU,
    bitmap: HBITMAP,
    label: String,
}

fn menu_rows(menu: HMENU) -> Option<Vec<MenuRow>> {
    // SAFETY: GetMenuItemCount only reads the menu; an invalid handle returns -1.
    let count = unsafe { GetMenuItemCount(Some(menu)) };
    let count = u32::try_from(count).ok()?;
    let mut rows = Vec::new();
    for position in 0..count {
        let mut info = MENUITEMINFOW {
            cbSize: u32::try_from(size_of::<MENUITEMINFOW>()).unwrap_or(u32::MAX),
            fMask: MIIM_FTYPE | MIIM_STATE | MIIM_ID | MIIM_SUBMENU | MIIM_STRING | MIIM_BITMAP,
            ..Default::default()
        };
        // SAFETY: info is initialized with its size; a null string pointer queries the length.
        unsafe { GetMenuItemInfoW(menu, position, true, &raw mut info) }.ok()?;
        let mut text = vec![0_u16; usize::try_from(info.cch).unwrap_or(0).saturating_add(2)];
        info.dwTypeData = PWSTR(text.as_mut_ptr());
        info.cch = u32::try_from(text.len()).unwrap_or(u32::MAX);
        // SAFETY: dwTypeData points at `text`, whose length is passed in cch.
        unsafe { GetMenuItemInfoW(menu, position, true, &raw mut info) }.ok()?;
        text.truncate(usize::try_from(info.cch).unwrap_or(0));
        rows.push(MenuRow {
            id: info.wID,
            separator: info.fType.0 & MFT_SEPARATOR.0 != 0,
            owner_draw: info.fType.0 & MFT_OWNERDRAW.0 != 0,
            disabled: info.fState.0 & (MFS_DISABLED.0 | MFS_GRAYED.0) != 0,
            checked: info.fState.0 & MFS_CHECKED.0 != 0,
            submenu: info.hSubMenu,
            bitmap: info.hbmpItem,
            label: String::from_utf16_lossy(&text),
        });
    }
    Some(rows)
}

/// Captures the look of a live menu. `None` when it cannot be previewed faithfully (owner-draw
/// rows, which the application-owned popup cannot draw either) or is empty.
pub(crate) fn snapshot(menu: HMENU, names: &MenuNames) -> Option<Vec<CachedEntry>> {
    fn capture(
        menu: HMENU,
        names: &MenuNames,
        depth: usize,
        budget: &mut usize,
    ) -> Option<Vec<CachedEntry>> {
        let mut entries = Vec::new();
        for row in menu_rows(menu)? {
            if *budget == 0 || row.owner_draw {
                return None;
            }
            *budget -= 1;
            if row.separator {
                // Collapse leading and repeated separators exactly as the popup would show them.
                if !matches!(entries.last(), None | Some(CachedEntry::Separator)) {
                    entries.push(CachedEntry::Separator);
                }
                continue;
            }
            let submenu = if row.submenu.is_invalid() {
                None
            } else if depth < MAXIMUM_DEPTH {
                // Submenus the Shell fills lazily are still empty here; remember them as such.
                Some(capture(row.submenu, names, depth + 1, budget)?)
            } else {
                Some(Vec::new())
            };
            entries.push(CachedEntry::Item {
                label: names.templatize(&row.label),
                disabled: row.disabled,
                checked: row.checked,
                submenu,
                icon: MenuIcon::capture(row.bitmap)?,
            });
        }
        while matches!(entries.last(), Some(CachedEntry::Separator)) {
            entries.pop();
        }
        Some(entries)
    }
    let mut budget = MAXIMUM_ENTRIES;
    capture(menu, names, 0, &mut budget).filter(|entries| !entries.is_empty())
}

/// Builds preview rows into `menu`. Top-level rows whose label equals a quick command keep that
/// command's id (they complete without the Shell). Every other enabled leaf gets a preview id;
/// `paths[id - PREVIEW_COMMAND_FIRST]` is its normalized label path for [`resolve`].
pub(crate) fn append_preview(
    menu: HMENU,
    entries: &[CachedEntry],
    names: &MenuNames,
    quick: &[(String, u32)],
    paths: &mut Vec<Vec<String>>,
    bitmaps: &mut Vec<crate::native::OwnedBitmap>,
) -> bool {
    fn append(
        menu: HMENU,
        entries: &[CachedEntry],
        names: &MenuNames,
        quick: &[(String, u32)],
        paths: &mut Vec<Vec<String>>,
        prefix: &mut Vec<String>,
        bitmaps: &mut Vec<crate::native::OwnedBitmap>,
    ) -> bool {
        for entry in entries {
            let CachedEntry::Item {
                label,
                disabled,
                checked,
                submenu,
                icon,
            } = entry
            else {
                // SAFETY: menu is a live popup menu owned by the caller.
                if unsafe { AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null()) }.is_err() {
                    return false;
                }
                continue;
            };
            let label = names.concretize(label);
            let normalized = normalize_label(&label);
            let wide = label.encode_utf16().chain(Some(0)).collect::<Vec<_>>();
            let mut flags: MENU_ITEM_FLAGS = MF_STRING;
            if *disabled {
                flags |= MF_GRAYED;
            }
            if *checked {
                flags |= MF_CHECKED;
            }
            if let Some(children) = submenu {
                // SAFETY: creates a new menu owned by `menu` once appended below.
                let Ok(child) = (unsafe { CreatePopupMenu() }) else {
                    return false;
                };
                prefix.push(normalized);
                let filled = append(child, children, names, quick, paths, prefix, bitmaps);
                prefix.pop();
                // SAFETY: appending transfers ownership of `child` to `menu`.
                let appended = filled
                    && unsafe {
                        AppendMenuW(
                            menu,
                            flags | MF_POPUP,
                            child.0 as usize,
                            PCWSTR(wide.as_ptr()),
                        )
                    }
                    .is_ok();
                if !appended {
                    // SAFETY: child was not attached, so it is still exclusively ours.
                    let _ = unsafe { DestroyMenu(child) };
                    return false;
                }
                if !append_icon(menu, icon.as_ref(), bitmaps) {
                    return false;
                }
                continue;
            }
            let id = if *disabled {
                0
            } else if let Some((_, id)) = quick
                .iter()
                .find(|(quick, _)| prefix.is_empty() && *quick == normalized)
            {
                *id
            } else if paths.len() < PREVIEW_COMMAND_LIMIT {
                let mut path = prefix.clone();
                path.push(normalized);
                paths.push(path);
                PREVIEW_COMMAND_FIRST + u32::try_from(paths.len() - 1).unwrap_or(0)
            } else {
                0
            };
            if id == 0 && !*disabled {
                flags |= MF_GRAYED;
            }
            // SAFETY: menu is live and `wide` is NUL-terminated for the duration of the call.
            if unsafe { AppendMenuW(menu, flags, id as usize, PCWSTR(wide.as_ptr())) }.is_err() {
                return false;
            }
            if !append_icon(menu, icon.as_ref(), bitmaps) {
                return false;
            }
        }
        true
    }
    append(menu, entries, names, quick, paths, &mut Vec::new(), bitmaps)
}

fn append_icon(
    menu: HMENU,
    icon: Option<&MenuIcon>,
    bitmaps: &mut Vec<crate::native::OwnedBitmap>,
) -> bool {
    let Some(icon) = icon else {
        return true;
    };
    let Some(bitmap) = icon.create_bitmap() else {
        return false;
    };
    // SAFETY: the last row belongs to the live popup. The caller retains its bitmap.
    let Ok(position) = u32::try_from(unsafe { GetMenuItemCount(Some(menu)) } - 1) else {
        return false;
    };
    let info = MENUITEMINFOW {
        cbSize: size_of::<MENUITEMINFOW>() as u32,
        fMask: MIIM_BITMAP,
        hbmpItem: bitmap.get(),
        ..Default::default()
    };
    if unsafe { SetMenuItemInfoW(menu, position, true, &raw const info) }.is_err() {
        return false;
    }
    bitmaps.push(bitmap);
    true
}

/// The preview row behind a selected command id, if it is one.
pub(crate) fn preview_path(paths: &[Vec<String>], id: i32) -> Option<&[String]> {
    let offset = u32::try_from(id).ok()?.checked_sub(PREVIEW_COMMAND_FIRST)?;
    paths.get(usize::try_from(offset).ok()?).map(Vec::as_slice)
}

/// Finds the enabled command at `path` in the real menu, initializing each submenu on its
/// `IContextMenu3` owner first exactly as opening it would.
pub(crate) fn resolve(menu: HMENU, owner: HWND, path: &[String]) -> Option<u32> {
    let (label, rest) = path.split_first()?;
    let rows = menu_rows(menu)?;
    let (position, row) = rows.iter().enumerate().find(|(_, row)| {
        !row.separator && !row.disabled && normalize_label(&row.label) == *label
    })?;
    if rest.is_empty() {
        return (row.submenu.is_invalid() && row.id != 0).then_some(row.id);
    }
    if row.submenu.is_invalid() {
        return None;
    }
    if !owner.is_invalid() {
        // SAFETY: owner is the live Shell owner window; it forwards this to IContextMenu3.
        unsafe {
            SendMessageW(
                owner,
                WM_INITMENUPOPUP,
                Some(WPARAM(row.submenu.0 as usize)),
                Some(LPARAM(isize::try_from(position).unwrap_or(0))),
            );
        }
    }
    resolve(row.submenu, owner, rest)
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests fail loudly on fixture setup errors"
)]
mod tests {
    use super::*;
    use explorer_model::{ItemDescriptor, MenuPoint, ShellItemId};

    fn request(target: ShellContextMenuTarget) -> ContextMenuRequest {
        ContextMenuRequest {
            target,
            owner_window: 0,
            point: MenuPoint { x: 0, y: 0 },
            keyboard_invoked: false,
            invocation_profile: ContextMenuInvocationProfile::Explorer,
            color_scheme: explorer_model::ContextMenuColorScheme::Light,
            immersive_native_context_menus: true,
            paste_available: false,
            open_file_location: false,
            close_lock_owners: false,
            requested_verb: None,
            deadline_ms: 1_000,
        }
    }

    fn item(path: &Path) -> ItemDescriptor {
        ItemDescriptor {
            id: ShellItemId::from_provider_bytes(vec![1]).expect("id"),
            location: LocationDescriptor::file_system(path),
        }
    }

    fn items(parent: &Path, paths: &[&Path]) -> ShellContextMenuTarget {
        ShellContextMenuTarget::Items {
            parent: LocationDescriptor::file_system(parent),
            items: paths.iter().map(|path| item(path)).collect(),
        }
    }

    fn leaf(label: &str) -> CachedEntry {
        CachedEntry::Item {
            label: label.to_owned(),
            disabled: false,
            checked: false,
            submenu: None,
            icon: None,
        }
    }

    #[test]
    fn same_extension_shares_a_key_and_state_that_changes_rows_splits_it() {
        let fixture = tempfile::tempdir().expect("fixture");
        let root = fixture.path();
        let folder = root.join("v1.2");
        std::fs::create_dir(&folder).expect("folder");
        let key = |request: &ContextMenuRequest| cache_context(request).expect("context").key;
        let first = key(&request(items(root, &[&root.join("a.ZIP")])));
        let second = key(&request(items(root, &[&root.join("other.zip")])));
        assert_eq!(first, second);
        assert_ne!(first, key(&request(items(root, &[&root.join("a.txt")]))));
        // A dotted folder name is still a folder, not a ".2" file.
        assert!(key(&request(items(root, &[&folder]))).ends_with(":1:dir"));
        assert!(
            key(&request(items(
                root,
                &[&root.join("a.zip"), &root.join("b.zip")]
            )))
            .ends_with(":n:.zip")
        );
        let mut paste = request(items(root, &[&root.join("a.zip")]));
        paste.paste_available = true;
        assert_ne!(first, key(&paste));
        let mut extended = request(items(root, &[&root.join("a.zip")]));
        extended.invocation_profile = ContextMenuInvocationProfile::ExplorerExtended;
        assert_ne!(first, key(&extended));
        let background = request(ShellContextMenuTarget::Background {
            parent: LocationDescriptor::file_system(root),
        });
        assert!(key(&background).ends_with(":bg"));
        let mut verb = request(items(root, &[&root.join("a.zip")]));
        verb.requested_verb = Some("open".to_owned());
        assert!(cache_context(&verb).is_none());
    }

    #[test]
    fn quoted_item_names_follow_the_clicked_item() {
        let root = Path::new(r"C:\Users\me\Downloads");
        let first =
            MenuNames::from_request(&request(items(root, &[&root.join("perfetto-viewer.zip")])));
        let template = first.templatize("解壓縮至 \"perfetto-viewer\\\"");
        let second =
            MenuNames::from_request(&request(items(root, &[&root.join("report-2026.zip")])));
        assert_eq!(second.concretize(&template), "解壓縮至 \"report-2026\\\"");
        // Unquoted text is never rewritten, even when it equals a name.
        let copy = MenuNames::from_request(&request(items(root, &[&root.join("Copy.zip")])));
        assert_eq!(copy.templatize("Copy"), "Copy");
        assert_eq!(
            second.concretize(&first.templatize("加入到 「Downloads.7z」")),
            "加入到 「Downloads.7z」"
        );
    }

    #[test]
    fn labels_compare_without_mnemonics_or_accelerators() {
        assert_eq!(normalize_label("開啟(&O)"), "開啟");
        assert_eq!(normalize_label("&Open"), "Open");
        assert_eq!(normalize_label("A && B"), "A & B");
        assert_eq!(normalize_label("Copy\tCtrl+C"), "Copy Ctrl+C");
    }

    #[test]
    fn rows_round_trip_and_reject_another_key_or_corruption() {
        let entries = vec![
            leaf("開啟(&O)"),
            CachedEntry::Separator,
            CachedEntry::Item {
                label: "7-Zip".to_owned(),
                disabled: false,
                checked: true,
                submenu: Some(vec![leaf("解壓縮至此"), leaf("x\u{1}N")]),
                icon: Some(MenuIcon {
                    width: 1,
                    height: 2,
                    pixels: vec![0, 0, 128, 128, 255, 0, 0, 255],
                }),
            },
            CachedEntry::Item {
                label: "傳送到".to_owned(),
                disabled: true,
                checked: false,
                submenu: Some(Vec::new()),
                icon: None,
            },
        ];
        let text = encode("n---:1:.zip", &entries);
        assert_eq!(decode("n---:1:.zip", &text), Some(entries));
        assert_eq!(decode("n---:1:.txt", &text), None);
        assert_eq!(
            decode("n---:1:.zip", "key\tn---:1:.zip\n2\t-\tskip\n"),
            None
        );
        assert_eq!(decode("k", "key\tk\n0\t-\tbad icon\t64x64:1234\n"), None);
    }

    #[test]
    fn cached_menu_recreates_the_first_frame_bitmap_after_shell_releases_it() {
        let pixels = vec![0, 0, 100, 128, 0, 120, 0, 255, 13, 0, 0, 32, 0, 0, 0, 0];
        let image = MenuIcon {
            width: 2,
            height: 2,
            pixels,
        };
        let entries = {
            let mut bitmaps = Vec::new();
            let source = real_menu();
            let bitmap = image.create_bitmap().expect("original bitmap");
            let info = MENUITEMINFOW {
                cbSize: size_of::<MENUITEMINFOW>() as u32,
                fMask: MIIM_BITMAP,
                hbmpItem: bitmap.get(),
                ..Default::default()
            };
            unsafe { SetMenuItemInfoW(source.0, 0, true, &raw const info) }.expect("set icon");
            bitmaps.push(bitmap);
            let snapshot = snapshot(source.0, &MenuNames::default()).expect("capture");
            decode("fixture", &encode("fixture", &snapshot)).expect("read cache")
        };
        let mut owned = Vec::new();
        let preview = Menu(unsafe { CreatePopupMenu() }.expect("preview"));
        assert!(append_preview(
            preview.0,
            &entries,
            &MenuNames::default(),
            &[],
            &mut Vec::new(),
            &mut owned
        ));
        assert_eq!(owned.len(), 1);
        let menu = menu_rows(preview.0).expect("first frame");
        assert_eq!(MenuIcon::capture(menu[0].bitmap), Some(Some(image)));
    }

    #[test]
    fn first_frame_key_distinguishes_items_with_the_same_extension() {
        let fixture = tempfile::tempdir().expect("fixture");
        let parent = fixture.path();
        let one = request(items(parent, &[&parent.join("one.txt")]));
        let two = request(items(parent, &[&parent.join("two.txt")]));
        let one = exact_cache_context(&one).expect("first cache key");
        let two = exact_cache_context(&two).expect("second cache key");
        assert_ne!(one.key, two.key);
    }

    #[test]
    fn store_and_load_use_one_file_per_key() {
        let fixture = tempfile::tempdir().expect("fixture");
        let directory = fixture.path();
        let entries = vec![leaf("a"), CachedEntry::Separator, leaf("b")];
        std::fs::create_dir_all(directory).expect("dir");
        let path = cache_file(directory, "k");
        std::fs::write(&path, encode("k", &entries)).expect("write");
        assert_eq!(
            decode("k", &std::fs::read_to_string(&path).expect("read")),
            Some(entries)
        );
        assert_ne!(cache_file(directory, "k"), cache_file(directory, "k2"));
    }

    fn at(seconds: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(seconds)
    }

    #[test]
    fn nearest_remembered_menu_prefers_same_target_then_profile_then_another_extension() {
        let candidates = vec![
            ("n---:1:.txt".to_owned(), at(9)),
            ("x---:1:.zip".to_owned(), at(5)),
            ("np-l:1:.zip".to_owned(), at(1)),
            ("n-o-:1:dir".to_owned(), at(9)),
            ("n---:bg".to_owned(), at(9)),
        ];
        // Two flags differ but the target is the same: beats the other profile and extension.
        assert_eq!(
            choose_fallback("n---:1:.zip", &candidates),
            Some(("np-l:1:.zip", 2))
        );
        assert_eq!(
            choose_fallback("x-o-:1:.zip", &candidates),
            Some(("x---:1:.zip", 1))
        );
        // Another extension only as the last resort, and never a folder or a background.
        assert_eq!(
            choose_fallback("n---:1:.7z", &candidates),
            Some(("n---:1:.txt", 100))
        );
        assert_eq!(
            choose_fallback("n---:1:dir", &candidates),
            Some(("n-o-:1:dir", 1))
        );
        assert_eq!(choose_fallback("n---:n:.zip", &candidates), None);
        assert_eq!(
            choose_fallback("np--:bg", &candidates),
            Some(("n---:bg", 1))
        );
        assert_eq!(choose_fallback("n---:1:drive", &candidates), None);
        // The exact key is not a fallback of itself; malformed keys match nothing.
        assert_eq!(choose_fallback("n---:1:.txt", &candidates[..1]), None);
        assert_eq!(choose_fallback("garbage", &candidates), None);
    }

    #[test]
    fn equally_near_remembered_menus_prefer_the_newest() {
        let candidates = vec![
            ("n---:1:.txt".to_owned(), at(1)),
            ("n---:1:.md".to_owned(), at(7)),
            ("n---:1:noext".to_owned(), at(3)),
        ];
        assert_eq!(
            choose_fallback("n---:1:.rs", &candidates),
            Some(("n---:1:.md", 100))
        );
    }

    #[test]
    fn application_rows_follow_this_request() {
        let shell = vec![
            leaf("開啟(&O)"),
            leaf("貼上(&P)"),
            CachedEntry::Separator,
            leaf("內容(&R)"),
        ];
        let with = |labels: &[&str]| {
            let mut entries = shell.clone();
            if !labels.is_empty() {
                entries.push(CachedEntry::Separator);
                entries.extend(labels.iter().map(|label| leaf(label)));
            }
            entries
        };
        let item = AppRows {
            bookmark: true,
            ..AppRows::default()
        };
        let all = AppRows {
            paste: true,
            open_file_location: true,
            bookmark: true,
            close_lock_owners: true,
        };
        // Rows are replaced in the fixed order the real menu appends them.
        assert_eq!(
            adjust_app_rows(with(&["加入書籤"]), all),
            with(&["貼上", "開啟檔案路徑", "加入書籤", "關閉所有鎖定的程序"])
        );
        assert_eq!(
            adjust_app_rows(with(&["貼上", "開啟檔案路徑", "加入書籤"]), item),
            with(&["加入書籤"])
        );
        // A background without Paste has no block; one is added or nothing changes. The
        // Shell's own "貼上(&P)" and the rows before the last separator are never touched.
        assert_eq!(adjust_app_rows(shell.clone(), AppRows::default()), shell);
        let paste = AppRows {
            paste: true,
            ..AppRows::default()
        };
        assert_eq!(adjust_app_rows(shell.clone(), paste), with(&["貼上"]));
        assert_eq!(adjust_app_rows(with(&["貼上"]), AppRows::default()), shell);
    }

    #[test]
    fn fallback_candidates_find_siblings_by_name_and_scan_only_for_other_extensions() {
        let fixture = tempfile::tempdir().expect("fixture");
        let directory = fixture.path();
        let write = |key: &str| {
            std::fs::write(cache_file(directory, key), encode(key, &[leaf("x")])).expect("write");
        };
        write("n---:1:.txt");
        write("n-o-:1:dir");
        let keys = |key: &str| {
            let mut keys = fallback_candidates(directory, key)
                .into_iter()
                .map(|(key, _)| key)
                .collect::<Vec<_>>();
            keys.sort();
            keys
        };
        assert_eq!(keys("n---:1:.zip"), ["n---:1:.txt", "n-o-:1:dir"]);
        assert_eq!(keys("np--:1:dir"), ["n-o-:1:dir"]);
        assert!(keys("n---:bg").is_empty());
        write("np--:1:.zip");
        // A sibling exists, so the directory is not scanned.
        assert_eq!(keys("n---:1:.zip"), ["np--:1:.zip"]);
        assert_eq!(
            read_header(&cache_file(directory, "np--:1:.zip")).as_deref(),
            Some("np--:1:.zip")
        );
    }

    #[test]
    fn prewarmed_index_prefers_the_matching_target_and_falls_back_after_a_write() {
        let fixture = tempfile::tempdir().expect("fixture");
        let directory = fixture.path();
        let write = |key: &str, label: &str| {
            std::fs::write(cache_file(directory, key), encode(key, &[leaf(label)])).expect("write");
        };
        write("n---:1:.txt", "Text");
        write("x---:1:.zip", "Zip");
        let mut index = build_preview_index(directory.to_path_buf(), &|| true).expect("index");
        let mut context = MenuCacheContext {
            key: "n---:1:.zip".to_owned(),
            names: MenuNames::default(),
            app_rows: AppRows::default(),
        };
        assert_eq!(
            load_preview_at(&context, directory, Some(&index)),
            Some((vec![leaf("Zip")], PreviewSource::Nearest(10)))
        );
        assert!(build_preview_index(directory.to_path_buf(), &|| false).is_none());

        write("n---:1:.zip", "Exact");
        assert_eq!(
            load_preview_at(&context, directory, Some(&index)),
            Some((vec![leaf("Exact")], PreviewSource::Exact))
        );

        // Make the index stale even on filesystems with coarse timestamp resolution.
        index.modified = SystemTime::UNIX_EPOCH;
        context.key = "np--:1:.zip".to_owned();
        assert_eq!(
            load_preview_at(&context, directory, Some(&index)),
            Some((vec![leaf("Exact")], PreviewSource::Nearest(1)))
        );
        std::fs::write(
            cache_file(directory, &context.key),
            native_menu_record(&context.key),
        )
        .expect("remember a live menu that requires native rendering");
        assert!(load_preview_at(&context, directory, Some(&index)).is_none());
    }

    struct Menu(HMENU);
    impl Drop for Menu {
        fn drop(&mut self) {
            // SAFETY: the test exclusively owns this top-level menu.
            let _ = unsafe { DestroyMenu(self.0) };
        }
    }

    fn real_menu() -> Menu {
        // SAFETY: plain menu construction with NUL-terminated literals; no window or input.
        unsafe {
            let menu = CreatePopupMenu().expect("menu");
            let sub = CreatePopupMenu().expect("sub");
            AppendMenuW(sub, MF_STRING, 30, windows::core::w!("解壓縮至此(&X)")).expect("x");
            AppendMenuW(
                sub,
                MF_STRING,
                31,
                windows::core::w!("解壓縮至 \"report\\\""),
            )
            .expect("y");
            AppendMenuW(menu, MF_STRING, 10, windows::core::w!("開啟(&O)")).expect("open");
            AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null()).expect("sep");
            AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null()).expect("sep");
            AppendMenuW(menu, MF_POPUP, sub.0 as usize, windows::core::w!("7-Zip")).expect("7z");
            AppendMenuW(menu, MF_STRING | MF_GRAYED, 11, windows::core::w!("還原")).expect("g");
            Menu(menu)
        }
    }

    #[test]
    fn preview_rows_resolve_to_the_real_command_only_by_label_path() {
        let root = Path::new(r"C:\data");
        let names = MenuNames::from_request(&request(items(root, &[&root.join("report.zip")])));
        let real = real_menu();
        let entries = snapshot(real.0, &names).expect("snapshot");
        // Repeated separators collapse; the item name became a placeholder.
        assert_eq!(entries.len(), 4);
        assert!(encode("k", &entries).contains("\u{1}S"));

        let other = MenuNames::from_request(&request(items(root, &[&root.join("archive-01.zip")])));
        let preview = Menu(unsafe { CreatePopupMenu() }.expect("preview"));
        let mut paths = Vec::new();
        let quick = vec![("開啟".to_owned(), 0xC000)];
        assert!(append_preview(
            preview.0,
            &entries,
            &other,
            &quick,
            &mut paths,
            &mut Vec::new()
        ));
        let rows = menu_rows(preview.0).expect("rows");
        assert_eq!(rows[0].id, 0xC000, "quick rows keep their instant command");
        assert!(rows[3].disabled && rows[3].id == 0);
        let sub = menu_rows(rows[2].submenu).expect("sub rows");
        assert_eq!(sub[1].label, "解壓縮至 \"archive-01\\\"");
        let extract_here =
            preview_path(&paths, i32::try_from(sub[0].id).expect("id")).expect("path");
        assert_eq!(resolve(real.0, HWND::default(), extract_here), Some(30));
        // The renamed row exists only for "archive-01", so it never resolves against "report".
        let renamed = preview_path(&paths, i32::try_from(sub[1].id).expect("id")).expect("path");
        assert_eq!(resolve(real.0, HWND::default(), renamed), None);
        assert_eq!(preview_path(&paths, 0xC000), None);
    }
}
