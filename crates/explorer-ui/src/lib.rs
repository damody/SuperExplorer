#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::todo,
        clippy::unimplemented
    )
)]
//! GPUI-facing presentation boundary. This crate intentionally has no Shell dependency.
#![allow(
    clippy::must_use_candidate,
    reason = "declarative GPUI view builders and state queries are routinely composed or conditionally ignored"
)]

pub mod actions;
pub mod automation;
pub mod bookmark_action_window;
pub mod bookmark_delete_window;
pub mod bookmark_editor_window;
pub mod bookmark_folder_delete_window;
pub mod bookmark_folder_editor_window;
pub mod bookmark_manager_window;
pub mod busy;
pub mod cache_inspector;
pub mod chrome;
pub mod code_lines_column;
pub mod column_view;
pub mod diagnostics;
mod drive_probe;
pub mod extension_commands;
pub mod file_view;
mod fluent_assets;
pub mod folder_options_window;
pub mod folder_size_column;
#[cfg(windows)]
mod menu_input;
#[cfg(not(windows))]
#[path = "menu_input_stub.rs"]
mod menu_input;
mod preview_content;
pub mod size_map_view;
pub mod transfer_center_window;
pub use fluent_assets::ExplorerAssets;
mod formatting;
pub use formatting::format_file_size;
pub mod focus;
pub mod geometry;
pub mod harness;
pub mod icons;
pub mod interaction;
mod interaction_log;
pub mod layout;
pub mod navigation_pane;
pub mod performance;
mod pointer_capture;
pub use pointer_capture::{PointerCaptureFactory, PointerCaptureSession};
pub mod qos;
mod recently_closed;
mod tab_transfer;
pub use tab_transfer::{TabTransferEvent, TabTransferPort};
#[cfg(test)]
mod allocation_tests;
pub mod remote_properties_window;
pub mod remote_symlink_window;
pub mod state;
pub mod theme;
pub mod typography;
#[cfg(test)]
mod ui_latency_tests;
#[cfg(target_os = "linux")]
mod window_resize_linux;

use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::Arc,
    time::{Duration, Instant},
};

const SHELL_TEXTURE_CACHE_CAPACITY: usize = 512;
const SHELL_TEXTURE_CACHE_BYTE_BUDGET: usize =
    explorer_model::DEFAULT_ICON_CACHE_MEMORY_MB as usize * 1024 * 1024;
const BASE_ICON_CACHE_CAPACITY: usize = 256;
const FILE_VIEWPORT_ICON_REQUEST_CAP: usize = 64;
const THUMBNAIL_SCHEDULER_QUEUE_CAPACITY: usize = 512;
const BASE_ICON_CACHE_SHARE_DIVISOR: usize = 4;
const FILE_PRELAYOUT_ICON_PRIME_CAP: usize = 16;
// File-view rasters are decoded in-process. This is the number started per pump,
// not a hard stop for the folder. A one-wide preview lane used to leave the rest
// of a screenshot folder on the generic icon while thumbnail memory was not full.
const THUMBNAIL_CONCURRENCY_LIMIT: usize = 4;
const FOREGROUND_SERVICE_EVENT_CAPACITY: usize = 512;
const ENRICHMENT_SERVICE_EVENT_CAPACITY: usize = 512;

fn lua_bookmark_request(
    source: String,
    current_folder: Option<std::path::PathBuf>,
) -> Result<explorer_automation::LuaBookmarkRequest, &'static str> {
    current_folder
        .map(|current_folder| explorer_automation::LuaBookmarkRequest {
            source,
            current_folder,
            timeout_ms: explorer_automation::BOOKMARK_LUA_TIMEOUT_MS,
        })
        .ok_or("status-lua-bookmark-need-folder")
}

fn resolve_bookmark_path(path: &str) -> explorer_model::LocationDescriptor {
    explorer_model::RemoteAddress::parse(path)
        .ok()
        .and_then(|address| address.to_deterministic_location(1).ok())
        .unwrap_or_else(|| {
            if path.starts_with("shell:") {
                explorer_model::LocationDescriptor::ParsingName(path.to_owned())
            } else {
                explorer_model::LocationDescriptor::file_system(path)
            }
        })
}

fn is_adb_or_sftp_location(location: &explorer_model::LocationDescriptor) -> bool {
    matches!(location, explorer_model::LocationDescriptor::Virtual(remote)
        if explorer_model::is_remote_provider_id(&remote.provider_id))
}

fn lua_bookmark_notice(
    catalog: explorer_i18n::Catalog,
    result: explorer_automation::LuaBookmarkResult,
) -> String {
    match result {
        explorer_automation::LuaBookmarkResult::Completed => {
            catalog.t("status-lua-bookmark-completed")
        }
        explorer_automation::LuaBookmarkResult::TimedOut => {
            catalog.t("status-lua-bookmark-timed-out")
        }
        explorer_automation::LuaBookmarkResult::Failed(error) => {
            let mut args = explorer_i18n::FluentArgs::new();
            args.set("error", error);
            catalog.t_args("status-lua-bookmark-failed", &args)
        }
    }
}

fn icon_prime_cap(settings: &explorer_model::ViewSettings, dpi: u16) -> usize {
    let logical_size = navigation_pane::view_icon_logical_size_for_settings(settings);
    let physical_size = ((u32::from(dpi) * u32::from(logical_size) + 48) / 96).clamp(16, 1_024);
    let bytes_per_icon = usize::try_from(physical_size)
        .unwrap_or(1_024)
        .saturating_pow(2)
        .saturating_mul(4);
    (shell_texture_cache_byte_budget(settings) / 2 / bytes_per_icon.max(1))
        .clamp(1, FILE_PRELAYOUT_ICON_PRIME_CAP)
}

fn shell_texture_cache_byte_budget(settings: &explorer_model::ViewSettings) -> usize {
    usize::try_from(
        settings
            .cache_budgets
            .icon_memory_mb
            .saturating_add(settings.cache_budgets.base_icon_memory_mb),
    )
    .unwrap_or(usize::MAX / (1024 * 1024))
    .saturating_mul(1024 * 1024)
}

fn icon_cache_byte_budgets(settings: &explorer_model::ViewSettings) -> (usize, usize) {
    (
        usize::try_from(settings.cache_budgets.icon_memory_mb)
            .unwrap_or_default()
            .saturating_mul(1024 * 1024),
        usize::try_from(settings.cache_budgets.base_icon_memory_mb)
            .unwrap_or_default()
            .saturating_mul(1024 * 1024),
    )
}

fn thumbnail_pixel_cache_byte_budget(settings: &explorer_model::ViewSettings) -> usize {
    usize::try_from(settings.cache_budgets.thumbnail_memory_mb)
        .unwrap_or_default()
        .saturating_mul(1024 * 1024)
}

fn default_thumbnail_byte_budget() -> usize {
    usize::from(explorer_model::DEFAULT_THUMBNAIL_CACHE_MEMORY_MB) * 1024 * 1024
}

fn thumbnail_decoded_byte_estimate(physical_size: u16) -> usize {
    usize::from(physical_size)
        .saturating_mul(usize::from(physical_size))
        .saturating_mul(4)
        .max(1)
}

/// Slots that fit in `thumbnail_memory_mb`. A fixed 64-item cap stopped loading
/// near 64–67 MiB even when the setting was 128 MiB.
fn thumbnail_admission_cap(byte_budget: usize, physical_size: u16) -> usize {
    let slots = byte_budget / thumbnail_decoded_byte_estimate(physical_size);
    slots.clamp(1, THUMBNAIL_SCHEDULER_QUEUE_CAPACITY)
}

fn new_thumbnail_scheduler() -> explorer_jobs::ThumbnailScheduler {
    explorer_jobs::ThumbnailScheduler::new(
        THUMBNAIL_SCHEDULER_QUEUE_CAPACITY,
        THUMBNAIL_CONCURRENCY_LIMIT,
        default_thumbnail_byte_budget(),
    )
}

fn cache_location_label(location: &explorer_model::LocationDescriptor) -> String {
    location
        .path()
        .and_then(|path| path.file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .or_else(|| location.path().map(|path| path.display().to_string()))
        .filter(|label| !label.is_empty())
        .unwrap_or_else(|| "icon".to_owned())
}

fn thumbnail_item_label(item_id: &explorer_model::ShellItemId) -> String {
    let hex = item_id
        .provider_bytes()
        .iter()
        .take(6)
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    if hex.is_empty() {
        "thumbnail".to_owned()
    } else {
        hex
    }
}

fn thumbnail_quota_notice(catalog: explorer_i18n::Catalog, used: u64, limit: u64) -> String {
    let mut args = explorer_i18n::FluentArgs::new();
    args.set("used", format_file_size(used, catalog.locale()));
    args.set("limit", format_file_size(limit, catalog.locale()));
    catalog.t_args("status-thumbnail-quota-full", &args)
}

fn prelayout_icon_range(
    item_count: usize,
    layout_ready: bool,
    prime_cap: usize,
) -> Option<std::ops::Range<usize>> {
    (!layout_ready).then_some(0..item_count.min(prime_cap))
}

#[cfg(test)]
fn folder_size_result_is_current(
    result: &folder_size_column::FolderSizeResultV1,
    current: &explorer_model::RequestContext,
) -> bool {
    result.context.tab_id == current.tab_id && result.context.generation == current.generation
}

fn folder_admission_for_entry(
    is_container: bool,
    policy: code_lines_column::FolderAdmissionPolicyV1,
    value: Option<&folder_size_column::FolderSizeValueV1>,
    directory_runtime_available: bool,
    demand: DirectoryFactsDemandV1,
) -> Result<(), code_lines_column::FolderAdmissionStateV1> {
    if !is_container || !policy.requires_directory_facts() {
        return Ok(());
    }
    if !demand.enables(policy) {
        return Err(code_lines_column::FolderAdmissionStateV1::Unavailable);
    }
    match value {
        Some(value) => value.directory_facts.map_or(
            Err(code_lines_column::FolderAdmissionStateV1::Unavailable),
            |facts| match policy.evaluate(facts) {
                code_lines_column::FolderAdmissionOutcomeV1::Admitted => Ok(()),
                code_lines_column::FolderAdmissionOutcomeV1::OverLimit => {
                    Err(code_lines_column::FolderAdmissionStateV1::OverLimit)
                }
            },
        ),
        None if directory_runtime_available => {
            Err(code_lines_column::FolderAdmissionStateV1::Pending)
        }
        None => Err(code_lines_column::FolderAdmissionStateV1::Unavailable),
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct DirectoryFactsDemandV1 {
    file_count: bool,
    folder_count: bool,
}

impl DirectoryFactsDemandV1 {
    fn from_settings(settings: &explorer_model::ViewSettings) -> Self {
        if !settings.mft_enabled {
            return Self {
                file_count: false,
                folder_count: false,
            };
        }
        Self {
            file_count: settings.details_column_visible(&explorer_model::ColumnId::FileCount),
            folder_count: settings.details_column_visible(&explorer_model::ColumnId::FolderCount),
        }
    }

    const fn any(self) -> bool {
        self.file_count || self.folder_count
    }

    const fn enables(self, policy: code_lines_column::FolderAdmissionPolicyV1) -> bool {
        (policy.max_file_count.is_none() || self.file_count)
            && (policy.max_folder_count.is_none() || self.folder_count)
    }
}

/// Resumes a per-render walk over the active listing. Rows already walked under the same `key`
/// are skipped while the listing has only grown by appends; any other change restarts at row 0.
#[derive(Debug)]
struct SnapshotScanCursor<K> {
    recorded: Option<(K, explorer_model::SnapshotAppendMark)>,
}

impl<K> Default for SnapshotScanCursor<K> {
    fn default() -> Self {
        Self { recorded: None }
    }
}

impl<K: PartialEq> SnapshotScanCursor<K> {
    fn resume(&self, key: &K, snapshot: &explorer_model::DirectorySnapshot) -> usize {
        self.recorded
            .as_ref()
            .filter(|(recorded, _)| recorded == key)
            .and_then(|(_, mark)| snapshot.appended_since(mark))
            .unwrap_or(0)
    }

    fn record(&mut self, key: K, mark: explorer_model::SnapshotAppendMark) {
        self.recorded = Some((key, mark));
    }
}

/// Everything besides the listing that decides which folder-size requests a walk submits. The
/// request set only grows during a walk, so a smaller set afterwards means a retry, cancel or
/// refresh made old rows eligible again.
#[derive(Debug, PartialEq)]
struct FolderSizeScanKeyV1 {
    tab_id: explorer_model::TabId,
    generation: explorer_model::Generation,
    require_directory_facts: bool,
    descriptor_enabled: bool,
    has_visuals: bool,
    deleting_items: Vec<explorer_model::ItemDescriptor>,
    requested: usize,
}

/// Everything besides the listing that decides which Code lines requests a walk over the whole
/// listing submits. Folder rows are walked every time because their admission follows folder-size
/// results; file rows only once while this key holds.
#[derive(Debug, PartialEq)]
struct CodeLinesScanKeyV1 {
    tab_id: explorer_model::TabId,
    generation: explorer_model::Generation,
    directory_runtime_available: bool,
    directory_facts_demand: DirectoryFactsDemandV1,
    deleting_items: Vec<explorer_model::ItemDescriptor>,
    /// Per runtime: configuration, extension enabled, column demanded.
    columns: Vec<(code_lines_column::CodeLinesColumnConfigV1, bool, bool)>,
    requested: usize,
}

fn prime_top_icon_range(
    item_count: usize,
    scroll_offset: f32,
    range: std::ops::Range<usize>,
    prime_cap: usize,
) -> std::ops::Range<usize> {
    if scroll_offset <= f32::EPSILON && range.is_empty() {
        0..item_count.min(prime_cap)
    } else {
        range
    }
}

fn is_enrichment_service_event(event: &explorer_model::ExplorerEvent) -> bool {
    matches!(
        event,
        explorer_model::ExplorerEvent::ShellIconLoaded { .. }
            | explorer_model::ExplorerEvent::ShellIconFailed { .. }
            | explorer_model::ExplorerEvent::ThumbnailFinished { .. }
    )
}

fn action_can_reveal_idle_restored_tab(action: &ExplorerAction) -> bool {
    matches!(
        action,
        ExplorerAction::ActivateTab { .. }
            | ExplorerAction::ReopenClosed
            | ExplorerAction::NextTab
            | ExplorerAction::PreviousTab
            | ExplorerAction::CloseActiveTab
            | ExplorerAction::CloseTab { .. }
    )
}

fn file_icon_cache_key(
    entry: &explorer_model::FileEntry,
    theme: explorer_model::ShellIconTheme,
    dpi: u16,
    logical_size: u16,
    generation: u64,
) -> explorer_model::ShellIconKey {
    let mut key = navigation_pane::file_icon_key_for_size(entry, theme, dpi, logical_size);
    key.association_generation = generation;
    key.overlay_generation = generation;
    key
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the finite scale-derived DPI is rounded and clamped to the complete u16 range"
)]
fn dpi_from_scale(scale_factor: f32) -> u16 {
    (scale_factor * 96.0)
        .round()
        .clamp(96.0, f32::from(u16::MAX)) as u16
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ThumbnailContentStamp {
    size_bytes: Option<u64>,
    modified_sort_key: Option<u64>,
}

fn thumbnail_content_stamp(entry: &explorer_model::FileEntry) -> ThumbnailContentStamp {
    ThumbnailContentStamp {
        size_bytes: entry.metadata.size_bytes,
        modified_sort_key: entry.metadata.modified_sort_key,
    }
}

fn thumbnail_physical_size(logical_size: u16, dpi: u16) -> u16 {
    let physical = u32::from(logical_size)
        .saturating_mul(u32::from(dpi))
        .saturating_add(95)
        / 96;
    u16::try_from(physical).unwrap_or(u16::MAX).max(1)
}

fn thumbnail_presentation_matches_demand(
    key: &explorer_model::ThumbnailRequestKey,
    presentation: &explorer_model::ShellIconKey,
    context: &explorer_model::RequestContext,
    settings: &explorer_model::ViewSettings,
    theme: explorer_model::ShellIconTheme,
    dpi: u16,
    association_generation: u64,
    overlay_generation: u64,
) -> bool {
    let (mode, policy_thumbnail_size) = explorer_model::view_mode_thumbnail_policy(settings.mode);
    let logical_icon_size = navigation_pane::view_icon_logical_size_for_settings(settings);
    let logical_thumbnail_size = policy_thumbnail_size.max(logical_icon_size);
    let expected_icon_size =
        ((u32::from(dpi) * u32::from(logical_icon_size) + 48) / 96).clamp(16, 1_024) as u16;
    mode == explorer_model::ThumbnailMode::Thumbnail
        && key.mode == mode
        && key.source_generation == context.generation.value()
        && key.physical_size == thumbnail_physical_size(logical_thumbnail_size, dpi)
        && key.dpi == dpi
        && key.theme == theme
        && key.association_generation == association_generation
        && key.overlay_generation == overlay_generation
        && presentation.item_id.as_ref() == Some(&key.item_id)
        && presentation.size_bucket == expected_icon_size
        && presentation.dpi == dpi
        && presentation.theme == theme
        && presentation.association_generation == association_generation
        && presentation.overlay_generation == overlay_generation
}

fn physical_client_to_logical(value: f32, scale_factor: f32) -> Option<f32> {
    (value.is_finite() && scale_factor.is_finite() && scale_factor > 0.0)
        .then_some(value / scale_factor)
}

fn preview_virtual_key(key: &str) -> Option<u32> {
    if key.len() == 1 {
        let byte = key.as_bytes()[0];
        if byte.is_ascii_alphanumeric() {
            return Some(u32::from(byte.to_ascii_uppercase()));
        }
    }
    Some(match key {
        "backspace" => 0x08,
        "enter" => 0x0D,
        "escape" => 0x1B,
        "space" => 0x20,
        "pageup" => 0x21,
        "pagedown" => 0x22,
        "end" => 0x23,
        "home" => 0x24,
        "left" => 0x25,
        "up" => 0x26,
        "right" => 0x27,
        "down" => 0x28,
        "delete" => 0x2E,
        "f1" => 0x70,
        "f2" => 0x71,
        "f3" => 0x72,
        "f4" => 0x73,
        "f5" => 0x74,
        "f6" => 0x75,
        "f7" => 0x76,
        "f8" => 0x77,
        "f9" => 0x78,
        "f10" => 0x79,
        "f11" => 0x7A,
        "f12" => 0x7B,
        _ => return None,
    })
}

fn action_for_host_context_command(
    command: explorer_model::ContextMenuHostCommand,
) -> ExplorerAction {
    match command {
        explorer_model::ContextMenuHostCommand::Open => ExplorerAction::OpenFocused,
        explorer_model::ContextMenuHostCommand::OpenFileLocation => {
            ExplorerAction::OpenFileLocation
        }
        explorer_model::ContextMenuHostCommand::Cut => ExplorerAction::CutSelected,
        explorer_model::ContextMenuHostCommand::Copy => ExplorerAction::CopySelected,
        explorer_model::ContextMenuHostCommand::Paste => ExplorerAction::Paste,
        explorer_model::ContextMenuHostCommand::CopyPath => ExplorerAction::CopySelectedPaths,
        explorer_model::ContextMenuHostCommand::CreateShortcut => {
            ExplorerAction::CreateShortcutSelected
        }
        explorer_model::ContextMenuHostCommand::CreateFolder => ExplorerAction::CreateFolder,
        explorer_model::ContextMenuHostCommand::Delete => ExplorerAction::RecycleDeleteSelected,
        explorer_model::ContextMenuHostCommand::Rename => ExplorerAction::BeginRenameFocused,
        explorer_model::ContextMenuHostCommand::Share => ExplorerAction::ShareSelected,
        explorer_model::ContextMenuHostCommand::PinToStart => ExplorerAction::PinSelectedToStart,
        explorer_model::ContextMenuHostCommand::ToggleQuickAccess => {
            ExplorerAction::AddSelectedToFavorites
        }
        explorer_model::ContextMenuHostCommand::AddBookmark => {
            ExplorerAction::AddSelectedToBookmarks
        }
        explorer_model::ContextMenuHostCommand::CloseLockOwners => {
            ExplorerAction::CloseSelectedLockOwners
        }
        explorer_model::ContextMenuHostCommand::Properties => {
            ExplorerAction::ShowPropertiesSelected
        }
    }
}

#[cfg(target_os = "linux")]
fn open_paths_with(
    desktop_id: &str,
    paths: &[std::path::PathBuf],
    set_default: bool,
) -> Result<(), String> {
    let first = paths.first().ok_or_else(|| "no local items".to_owned())?;
    if set_default {
        explorer_freedesktop::shell::set_default_app(first, desktop_id)
            .map_err(|error| error.technical_detail)?;
    }
    explorer_freedesktop::shell::open_with(desktop_id, paths)
        .map_err(|error| error.technical_detail)
}

#[cfg(not(target_os = "linux"))]
fn open_paths_with(
    _desktop_id: &str,
    _paths: &[std::path::PathBuf],
    _set_default: bool,
) -> Result<(), String> {
    Err("Open with is provided by the Windows Shell menu".to_owned())
}

fn remote_context_menu_command_dismisses(action: &ExplorerAction) -> bool {
    matches!(
        action,
        ExplorerAction::CreateFolder
            | ExplorerAction::CreateRemoteSymlink
            | ExplorerAction::CreateRemoteSymlinkToFolder { .. }
            | ExplorerAction::ShowRemoteBackgroundProperties
            | ExplorerAction::Paste
            | ExplorerAction::OpenFocused
            | ExplorerAction::OpenFileLocation
            | ExplorerAction::OpenItem { .. }
            | ExplorerAction::DownloadSelectedToDownloads
            | ExplorerAction::CutSelected
            | ExplorerAction::CopySelected
            | ExplorerAction::BeginRenameFocused
            | ExplorerAction::RecycleDeleteSelected
            | ExplorerAction::CopySelectedPaths
            | ExplorerAction::AddSelectedToBookmarks
            | ExplorerAction::ShowPropertiesSelected
            | ExplorerAction::CompressSelectedToZip
            | ExplorerAction::ExtractSelectedHere
            | ExplorerAction::CloseSelectedLockOwners
            | ExplorerAction::OpenNavigationInNewTab { .. }
            | ExplorerAction::RestoreSelected
            | ExplorerAction::RequestPermanentDelete
            | ExplorerAction::EmptyRecycleBin
    )
}

fn captured_scrollbar_axis_to_logical(
    kind: interaction::ScrollbarKind,
    position: (f32, f32),
    scale_factor: f32,
) -> Option<f32> {
    let x = physical_client_to_logical(position.0, scale_factor)?;
    let y = physical_client_to_logical(position.1, scale_factor)?;
    Some(
        if matches!(
            kind,
            interaction::ScrollbarKind::FileViewHorizontal | interaction::ScrollbarKind::TabStrip
        ) {
            x
        } else {
            y
        },
    )
}

/// Merges directory safety batches drained for one UI transaction. Provider batch caps remain
/// cancellation boundaries; the model receives one mutation batch per correlated request/frame.
#[cfg(test)]
fn coalesce_directory_events(
    events: Vec<explorer_model::ExplorerEvent>,
) -> Vec<explorer_model::ExplorerEvent> {
    let mut coalesced = Vec::<explorer_model::ExplorerEvent>::with_capacity(events.len());
    for event in events {
        if let explorer_model::ExplorerEvent::DirectoryBatch { context, entries } = event {
            if let Some(explorer_model::ExplorerEvent::DirectoryBatch {
                entries: existing, ..
            }) = coalesced.iter_mut().find(|candidate| {
                matches!(candidate, explorer_model::ExplorerEvent::DirectoryBatch { context: candidate_context, .. } if candidate_context == &context)
            }) {
                existing.extend(entries);
            } else {
                coalesced.push(explorer_model::ExplorerEvent::DirectoryBatch { context, entries });
            }
        } else {
            coalesced.push(event);
        }
    }
    coalesced
}

struct VisibleItemIconCache {
    entries: HashMap<explorer_model::ShellIconKey, Arc<RenderImage>>,
    by_item_id:
        HashMap<explorer_model::ShellItemId, smallvec::SmallVec<[explorer_model::ShellIconKey; 2]>>,
    by_location: HashMap<
        explorer_model::LocationDescriptor,
        smallvec::SmallVec<[explorer_model::ShellIconKey; 2]>,
    >,
    // Keep the final owner until the window can remove the corresponding atlas tiles.
    // Dropping CPU pixels alone does not release GPUI's GPU allocation.
    atlas_images: HashMap<gpui::ImageId, Arc<RenderImage>>,
    costs: HashMap<explorer_model::ShellIconKey, usize>,
    thumbnail_entries: HashSet<explorer_model::ShellIconKey>,
    protected_keys: HashSet<explorer_model::ShellIconKey>,
    thumbnail_byte_budget: usize,
    thumbnail_capacity: usize,
    access_order: HashMap<explorer_model::ShellIconKey, u64>,
    next_access_tick: u64,
    capacity: usize,
    byte_budget: usize,
    current_bytes: usize,
    hits: u64,
    misses: u64,
    negative_hits: u64,
    evictions: u64,
    stale_rejections: u64,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct VisibleItemIconCacheStats {
    entries: usize,
    entry_budget: usize,
    current_bytes: usize,
    byte_budget: usize,
    thumbnail_bytes: usize,
    thumbnail_byte_budget: usize,
    hits: u64,
    misses: u64,
    negative_hits: u64,
    evictions: u64,
    stale_rejections: u64,
}

impl Default for VisibleItemIconCache {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            by_item_id: HashMap::new(),
            by_location: HashMap::new(),
            atlas_images: HashMap::new(),
            costs: HashMap::new(),
            thumbnail_entries: HashSet::new(),
            protected_keys: HashSet::new(),
            thumbnail_byte_budget: default_thumbnail_byte_budget(),
            thumbnail_capacity: THUMBNAIL_SCHEDULER_QUEUE_CAPACITY,
            access_order: HashMap::new(),
            next_access_tick: 0,
            capacity: SHELL_TEXTURE_CACHE_CAPACITY,
            byte_budget: SHELL_TEXTURE_CACHE_BYTE_BUDGET,
            current_bytes: 0,
            hits: 0,
            misses: 0,
            negative_hits: 0,
            evictions: 0,
            stale_rejections: 0,
        }
    }
}

impl VisibleItemIconCache {
    fn index_key(&mut self, key: &explorer_model::ShellIconKey) {
        if let Some(item_id) = &key.item_id {
            let keys = self.by_item_id.entry(item_id.clone()).or_default();
            if !keys.contains(key) {
                keys.push(key.clone());
            }
        }
        let keys = self.by_location.entry(key.location.clone()).or_default();
        if !keys.contains(key) {
            keys.push(key.clone());
        }
    }

    fn unindex_key(&mut self, key: &explorer_model::ShellIconKey) {
        if let Some(item_id) = &key.item_id
            && let Some(keys) = self.by_item_id.get_mut(item_id)
        {
            keys.retain(|candidate| candidate != key);
            if keys.is_empty() {
                self.by_item_id.remove(item_id);
            }
        }
        if let Some(keys) = self.by_location.get_mut(&key.location) {
            keys.retain(|candidate| candidate != key);
            if keys.is_empty() {
                self.by_location.remove(&key.location);
            }
        }
        self.access_order.remove(key);
    }

    fn prune_indices(&mut self) {
        self.access_order
            .retain(|candidate, _| self.entries.contains_key(candidate));
        self.by_item_id.retain(|_, keys| {
            keys.retain(|candidate| self.entries.contains_key(candidate));
            !keys.is_empty()
        });
        self.by_location.retain(|_, keys| {
            keys.retain(|candidate| self.entries.contains_key(candidate));
            !keys.is_empty()
        });
    }

    fn track_atlas_image(&mut self, texture: &Arc<RenderImage>) {
        self.atlas_images
            .entry(texture.id)
            .or_insert_with(|| Arc::clone(texture));
    }

    fn take_unused_atlas_images(&mut self) -> Vec<Arc<RenderImage>> {
        let mut unused = Vec::new();
        self.atlas_images.retain(|_, texture| {
            if Arc::strong_count(texture) == 1 {
                unused.push(Arc::clone(texture));
                false
            } else {
                true
            }
        });
        unused
    }

    fn release_unused_atlas_images(&mut self, window: &mut Window) {
        for texture in self.take_unused_atlas_images() {
            if let Err(error) = window.drop_image(texture) {
                tracing::warn!(%error, "failed to release unused image atlas tiles");
            }
        }
    }

    fn record_negative_hit(&mut self) {
        self.negative_hits = self.negative_hits.saturating_add(1);
    }

    fn clear_overlay_dependent(&mut self) {
        self.entries.clear();
        self.by_item_id.clear();
        self.by_location.clear();
        self.costs.clear();
        self.thumbnail_entries.clear();
        self.access_order.clear();
        self.current_bytes = 0;
    }

    fn set_byte_budget(&mut self, byte_budget: usize) {
        self.byte_budget = byte_budget.max(1024 * 1024);
        self.evict_to_budget();
    }

    fn set_thumbnail_byte_budget(&mut self, byte_budget: usize) {
        self.thumbnail_byte_budget = byte_budget.max(1);
        self.evict_to_budget();
    }

    fn evict_to_budget(&mut self) {
        let mut thumbnail_bytes = self
            .costs
            .iter()
            .filter(|(key, _)| self.thumbnail_entries.contains(*key))
            .map(|(_, cost)| *cost)
            .fold(0_usize, usize::saturating_add);
        loop {
            let thumbnail_full = thumbnail_bytes > self.thumbnail_byte_budget
                || self.thumbnail_entries.len() > self.thumbnail_capacity;
            let icon_full = self.current_bytes.saturating_sub(thumbnail_bytes) > self.byte_budget
                || self
                    .entries
                    .len()
                    .saturating_sub(self.thumbnail_entries.len())
                    > self.capacity;
            if !thumbnail_full && !icon_full {
                break;
            }
            let eligible = |key: &&explorer_model::ShellIconKey| {
                if thumbnail_full {
                    self.thumbnail_entries.contains(*key)
                } else if icon_full {
                    !self.thumbnail_entries.contains(*key)
                } else {
                    true
                }
            };
            let victim = self
                .entries
                .keys()
                .filter(|key| eligible(key) && !self.protected_keys.contains(*key))
                .min_by_key(|key| self.access_order.get(*key).copied().unwrap_or(0))
                .or_else(|| {
                    self.entries
                        .keys()
                        .filter(eligible)
                        .min_by_key(|key| self.access_order.get(*key).copied().unwrap_or(0))
                })
                .cloned();
            let Some(victim) = victim else { break };
            let (cost, thumbnail) = self.remove_entry(&victim);
            if thumbnail {
                thumbnail_bytes = thumbnail_bytes.saturating_sub(cost);
            }
            self.evictions = self.evictions.saturating_add(1);
        }
    }

    fn remove_entry(&mut self, key: &explorer_model::ShellIconKey) -> (usize, bool) {
        self.unindex_key(key);
        self.entries.remove(key);
        let cost = self.costs.remove(key).unwrap_or_default();
        self.current_bytes = self.current_bytes.saturating_sub(cost);
        (cost, self.thumbnail_entries.remove(key))
    }

    fn insert(&mut self, key: &explorer_model::ShellIconKey, texture: Arc<RenderImage>) -> bool {
        self.insert_with_provenance(key, texture, FileVisualProvenance::Shell)
    }

    fn insert_thumbnail(
        &mut self,
        key: &explorer_model::ShellIconKey,
        texture: Arc<RenderImage>,
    ) -> bool {
        self.insert_with_provenance(key, texture, FileVisualProvenance::Thumbnail)
    }

    fn insert_with_provenance(
        &mut self,
        key: &explorer_model::ShellIconKey,
        texture: Arc<RenderImage>,
        provenance: FileVisualProvenance,
    ) -> bool {
        if !unversioned_navigation_icon(key) {
            let mut outdated = Vec::new();
            for cached in self.by_location.get(&key.location).into_iter().flatten() {
                if unversioned_navigation_icon(cached) {
                    continue;
                }
                if key.association_generation < cached.association_generation
                    || key.overlay_generation < cached.overlay_generation
                {
                    self.stale_rejections = self.stale_rejections.saturating_add(1);
                    return false;
                }
                if key.association_generation > cached.association_generation
                    || key.overlay_generation > cached.overlay_generation
                {
                    outdated.push(cached.clone());
                }
            }
            for cached in outdated {
                self.remove_entry(&cached);
            }
        }
        let cost = render_image_bytes(&texture);
        self.track_atlas_image(&texture);
        let replaced = self.entries.insert(key.clone(), texture);
        if replaced.is_none() {
            self.index_key(key);
        }
        let previous_cost = self.costs.insert(key.clone(), cost).unwrap_or_default();
        match provenance {
            FileVisualProvenance::Shell => {
                self.thumbnail_entries.remove(key);
            }
            FileVisualProvenance::Thumbnail => {
                self.thumbnail_entries.insert(key.clone());
            }
        }
        self.current_bytes = self
            .current_bytes
            .saturating_sub(previous_cost)
            .saturating_add(cost);
        self.touch(key);
        self.evict_to_budget();
        true
    }

    fn get(&mut self, key: &explorer_model::ShellIconKey) -> Option<Arc<RenderImage>> {
        if let Some(texture) = self.entries.get(key).cloned() {
            self.hits = self.hits.saturating_add(1);
            self.touch(key);
            Some(texture)
        } else {
            self.misses = self.misses.saturating_add(1);
            None
        }
    }

    /// Returns the exact file texture when available, otherwise the largest texture for the same
    /// item and current display/invalidation context. This lets maximum zoom enlarge valid Shell
    /// pixels instead of dropping to the fixed generic fallback while a larger request is pending
    /// or unavailable.
    #[cfg(test)]
    fn get_compatible_file_icon(
        &mut self,
        key: &explorer_model::ShellIconKey,
    ) -> Option<Arc<RenderImage>> {
        self.get_compatible_file_visual(key)
            .map(|visual| visual.texture)
    }

    fn get_compatible_file_visual(
        &mut self,
        key: &explorer_model::ShellIconKey,
    ) -> Option<CachedFileVisual> {
        let candidate = if self.entries.contains_key(key) {
            key.clone()
        } else {
            let item_id = key.item_id.as_ref()?;
            self.by_item_id
                .get(item_id)?
                .iter()
                .filter(|candidate| {
                    self.entries.contains_key(*candidate)
                        && candidate.location == key.location
                        && candidate.dpi == key.dpi
                        && candidate.theme == key.theme
                        && candidate.association_generation == key.association_generation
                        && candidate.overlay_generation == key.overlay_generation
                })
                .max_by_key(|candidate| candidate.size_bucket)
                .cloned()?
        };
        let provenance = if self.thumbnail_entries.contains(&candidate) {
            FileVisualProvenance::Thumbnail
        } else {
            FileVisualProvenance::Shell
        };
        self.get(&candidate).map(|texture| CachedFileVisual {
            texture,
            provenance,
        })
    }

    fn get_compatible_navigation_icon(
        &mut self,
        location: &explorer_model::LocationDescriptor,
        theme: explorer_model::ShellIconTheme,
        dpi: u16,
    ) -> Option<(explorer_model::ShellIconKey, Arc<RenderImage>)> {
        // Every cached key is indexed by location; most lookups end here, before a key is built.
        let indexed = self.by_location.get(location)?;
        let exact = navigation_pane::shell_icon_key(location, theme, dpi);
        let key = if self.entries.contains_key(&exact) {
            exact
        } else {
            indexed
                .iter()
                .filter(|key| {
                    self.entries.contains_key(*key) && key.theme == theme && key.dpi == dpi
                })
                .max_by_key(|key| {
                    (
                        key.association_generation,
                        key.overlay_generation,
                        key.item_id.is_some(),
                        key.size_bucket == exact.size_bucket,
                    )
                })
                .cloned()?
        };
        self.get(&key).map(|texture| (key, texture))
    }

    fn peek_compatible_navigation_icon(
        &self,
        location: &explorer_model::LocationDescriptor,
        theme: explorer_model::ShellIconTheme,
        dpi: u16,
    ) -> Option<(explorer_model::ShellIconKey, Arc<RenderImage>)> {
        // Every cached key is indexed by location; most lookups end here, before a key is built.
        let indexed = self.by_location.get(location)?;
        let exact = navigation_pane::shell_icon_key(location, theme, dpi);
        let key = if self.entries.contains_key(&exact) {
            exact
        } else {
            indexed
                .iter()
                .filter(|key| {
                    self.entries.contains_key(*key) && key.theme == theme && key.dpi == dpi
                })
                .max_by_key(|key| {
                    (
                        key.association_generation,
                        key.overlay_generation,
                        key.item_id.is_some(),
                        key.size_bucket == exact.size_bucket,
                    )
                })
                .cloned()?
        };
        self.entries
            .get(&key)
            .cloned()
            .map(|texture| (key, texture))
    }

    fn peek_generic_folder(
        &self,
        theme: explorer_model::ShellIconTheme,
        dpi: u16,
    ) -> Option<(explorer_model::ShellIconKey, Arc<RenderImage>)> {
        self.entries
            .iter()
            .filter(|(key, _)| {
                navigation_pane::is_generic_breadcrumb_folder_icon_key(key)
                    && key.theme == theme
                    && key.dpi == dpi
            })
            .max_by_key(|(key, _)| key.association_generation)
            .map(|(key, texture)| (key.clone(), Arc::clone(texture)))
    }

    fn has_item_thumbnail(&self, item_id: &explorer_model::ShellItemId) -> bool {
        self.by_item_id.get(item_id).is_some_and(|keys| {
            keys.iter()
                .any(|key| self.thumbnail_entries.contains(key) && self.entries.contains_key(key))
        })
    }

    fn has_thumbnail_presentation(&self, key: &explorer_model::ShellIconKey) -> bool {
        self.thumbnail_entries.contains(key) && self.entries.contains_key(key)
    }

    fn remove_item_thumbnails(&mut self, item_id: &explorer_model::ShellItemId) {
        let remove = self
            .by_item_id
            .get(item_id)
            .into_iter()
            .flatten()
            .filter(|key| self.thumbnail_entries.contains(*key))
            .cloned()
            .collect::<Vec<_>>();
        for key in remove {
            self.remove_entry(&key);
        }
    }

    fn gallery_textures(&self) -> Vec<(explorer_model::ShellIconKey, Arc<RenderImage>)> {
        let mut ordered = self
            .entries
            .iter()
            .map(|(key, texture)| {
                let tick = self.access_order.get(key).copied().unwrap_or(0);
                (tick, key.clone(), Arc::clone(texture))
            })
            .collect::<Vec<_>>();
        ordered.sort_by(|left, right| right.0.cmp(&left.0));
        ordered
            .into_iter()
            .map(|(_, key, texture)| (key, texture))
            .collect()
    }

    fn touch(&mut self, key: &explorer_model::ShellIconKey) {
        self.next_access_tick = self.next_access_tick.wrapping_add(1);
        if let Some(slot) = self.access_order.get_mut(key) {
            *slot = self.next_access_tick;
        } else {
            self.access_order.insert(key.clone(), self.next_access_tick);
        }
    }

    fn invalidate_environment(&mut self, dpi: u16, theme: explorer_model::ShellIconTheme) {
        self.entries
            .retain(|key, _| key.dpi == dpi && key.theme == theme);
        self.thumbnail_entries
            .retain(|key| self.entries.contains_key(key));
        self.prune_indices();
        self.recalculate_bytes();
    }

    fn recalculate_bytes(&mut self) {
        self.costs.retain(|key, _| self.entries.contains_key(key));
        self.current_bytes = self
            .costs
            .values()
            .copied()
            .fold(0_usize, usize::saturating_add);
    }

    fn stats(&self) -> VisibleItemIconCacheStats {
        let thumbnail_bytes = self
            .costs
            .iter()
            .filter(|(key, _)| self.thumbnail_entries.contains(*key))
            .map(|(_, cost)| *cost)
            .fold(0_usize, usize::saturating_add);
        VisibleItemIconCacheStats {
            entries: self
                .entries
                .len()
                .saturating_sub(self.thumbnail_entries.len()),
            entry_budget: self.capacity,
            current_bytes: self.current_bytes.saturating_sub(thumbnail_bytes),
            byte_budget: self.byte_budget,
            thumbnail_bytes,
            thumbnail_byte_budget: self.thumbnail_byte_budget,
            hits: self.hits,
            misses: self.misses,
            negative_hits: self.negative_hits,
            evictions: self.evictions,
            stale_rejections: self.stale_rejections,
        }
    }
}

fn unversioned_navigation_icon(key: &explorer_model::ShellIconKey) -> bool {
    key.item_id.is_none() && key.association_generation == 0 && key.overlay_generation == 0
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FileVisualProvenance {
    Shell,
    Thumbnail,
}

struct CachedFileVisual {
    texture: Arc<RenderImage>,
    provenance: FileVisualProvenance,
}

#[derive(Default)]
struct FileIconSnapshot {
    textures: HashMap<explorer_model::ShellIconKey, Arc<RenderImage>>,
    thumbnail_keys: HashSet<explorer_model::ShellIconKey>,
}

fn render_image_bytes(image: &RenderImage) -> usize {
    if let Some(compressed) = image.compressed_raster() {
        compressed.blocks.len()
    } else {
        (0..image.frame_count())
            .filter_map(|frame| image.as_bytes(frame).map(<[u8]>::len))
            .fold(0_usize, usize::saturating_add)
    }
}

struct BaseIconCache {
    entries: HashMap<explorer_model::BaseIconKey, Arc<RenderImage>>,
    hashes: HashMap<explorer_model::BaseIconKey, u64>,
    costs: HashMap<explorer_model::BaseIconKey, usize>,
    access_order: HashMap<explorer_model::BaseIconKey, u64>,
    next_access_tick: u64,
    current_bytes: usize,
    byte_budget: usize,
    hits: u64,
    misses: u64,
    evictions: u64,
}

impl Default for BaseIconCache {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            hashes: HashMap::new(),
            costs: HashMap::new(),
            access_order: HashMap::new(),
            next_access_tick: 0,
            current_bytes: 0,
            byte_budget: SHELL_TEXTURE_CACHE_BYTE_BUDGET / BASE_ICON_CACHE_SHARE_DIVISOR,
            hits: 0,
            misses: 0,
            evictions: 0,
        }
    }
}

impl BaseIconCache {
    fn touch(&mut self, key: &explorer_model::BaseIconKey) {
        self.next_access_tick = self.next_access_tick.wrapping_add(1);
        if let Some(slot) = self.access_order.get_mut(key) {
            *slot = self.next_access_tick;
        } else {
            self.access_order.insert(key.clone(), self.next_access_tick);
        }
    }

    fn set_byte_budget(&mut self, byte_budget: usize) {
        self.byte_budget = byte_budget.max(1024 * 1024);
        self.evict_to_budget();
    }

    fn evict_to_budget(&mut self) {
        while self.entries.len() > BASE_ICON_CACHE_CAPACITY || self.current_bytes > self.byte_budget
        {
            let Some(oldest) = self
                .entries
                .keys()
                .min_by_key(|key| self.access_order.get(*key).copied().unwrap_or(0))
                .cloned()
            else {
                break;
            };
            self.access_order.remove(&oldest);
            if self.entries.remove(&oldest).is_some() {
                self.current_bytes = self
                    .current_bytes
                    .saturating_sub(self.costs.remove(&oldest).unwrap_or_default());
                self.hashes.remove(&oldest);
                self.evictions = self.evictions.saturating_add(1);
            }
        }
    }

    fn insert(&mut self, key: explorer_model::BaseIconKey, texture: Arc<RenderImage>, hash: u64) {
        let cost = render_image_bytes(&texture);
        let _replaced = self.entries.insert(key.clone(), texture).is_some();
        let previous_cost = self.costs.insert(key.clone(), cost).unwrap_or_default();
        self.hashes.insert(key.clone(), hash);
        self.current_bytes = self
            .current_bytes
            .saturating_sub(previous_cost)
            .saturating_add(cost);
        self.touch(&key);
        self.evict_to_budget();
    }

    fn get(&mut self, key: &explorer_model::BaseIconKey) -> Option<Arc<RenderImage>> {
        if let Some(texture) = self.entries.get(key).cloned() {
            self.hits = self.hits.saturating_add(1);
            self.touch(key);
            Some(texture)
        } else {
            self.misses = self.misses.saturating_add(1);
            None
        }
    }

    /// Selects the largest current-context base texture when Shell cannot provide the exact
    /// maximum-size folder bitmap. Exact pixels always win.
    fn get_compatible(&mut self, key: &explorer_model::BaseIconKey) -> Option<Arc<RenderImage>> {
        if let Some(texture) = self.get(key) {
            return Some(texture);
        }
        let candidate = self
            .entries
            .keys()
            .filter(|candidate| {
                candidate.class == key.class
                    && candidate.dpi == key.dpi
                    && candidate.theme == key.theme
                    && candidate.association_epoch == key.association_epoch
            })
            .max_by_key(|candidate| candidate.size_bucket)
            .cloned()?;
        self.get(&candidate)
    }

    fn invalidate_environment(&mut self, dpi: u16, theme: explorer_model::ShellIconTheme) {
        self.entries
            .retain(|key, _| key.dpi == dpi && key.theme == theme);
        self.hashes.retain(|key, _| self.entries.contains_key(key));
        self.costs.retain(|key, _| self.entries.contains_key(key));
        self.access_order
            .retain(|key, _| self.entries.contains_key(key));
        self.current_bytes = self.costs.values().copied().sum();
    }
}

fn icon_payload_hash(payload: &explorer_model::ShellIconPayload) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    payload.width.hash(&mut hasher);
    payload.height.hash(&mut hasher);
    payload.rgba.hash(&mut hasher);
    payload.bc7.hash(&mut hasher);
    hasher.finish()
}

fn initial_icon_epochs() -> explorer_model::IconInvalidationEpochs {
    let mut epochs = explorer_model::IconInvalidationEpochs::default();
    epochs.advance_association();
    epochs
}

fn base_icon_request_location(
    class: &explorer_model::BaseIconClass,
) -> Option<explorer_model::LocationDescriptor> {
    let path = match class {
        explorer_model::BaseIconClass::Folder => {
            navigation_pane::GENERIC_SHELL_FOLDER_ICON_PATH.to_owned()
        }
        explorer_model::BaseIconClass::Extension(extension) => {
            format!(r"C:\__super_explorer_base__.{extension}")
        }
        explorer_model::BaseIconClass::ExtensionlessFile => {
            r"C:\__super_explorer_base__.".to_owned()
        }
        explorer_model::BaseIconClass::Identity(_) => return None,
    };
    Some(explorer_model::LocationDescriptor::file_system(path))
}

fn uses_shared_base_icon(class: &explorer_model::BaseIconClass) -> bool {
    !matches!(class, explorer_model::BaseIconClass::Identity(_))
}

fn advance_item_overlay_epoch(
    epochs: &mut HashMap<explorer_model::ShellItemId, u64>,
    id: &explorer_model::ShellItemId,
) -> u64 {
    let epoch = epochs.entry(id.clone()).or_default();
    *epoch = epoch.saturating_add(1);
    *epoch
}

use explorer_model::{ExplorerService, ExplorerServiceError, WorkspaceModel};
use gpui::{
    AnyWindowHandle, App, Bounds, ClipboardItem, Context, Focusable, IntoElement, Render,
    RenderImage, Role, SharedString, Window, WindowAppearance, WindowBounds, WindowId,
    WindowOptions, div, prelude::*, px, size,
};
use gpui_elements::editable_text::{EditableTextState, StringStorage, TextChanged};

use crate::{
    actions::{ActionSource, ExplorerAction, dispatch_action},
    layout::LayoutTokens,
    performance::measure_callback,
    state::AppViewState,
    theme::{ThemeMode, ThemeTokens},
    typography::TypographyTokens,
};

pub const INITIAL_WINDOW_WIDTH: f32 = 1_120.0;
pub const INITIAL_WINDOW_HEIGHT: f32 = 720.0;
pub const MINIMUM_WINDOW_WIDTH: f32 = 640.0;
pub const MINIMUM_WINDOW_HEIGHT: f32 = 480.0;
pub const PRODUCT_NAME: &str = "SuperExplorer";

/// Adopts a Folder Options publication into every live `ExplorerRoot` except `source_id`.
pub fn adopt_applied_folder_options_on_live_explorer_roots(
    cx: &mut App,
    applied: state::FolderOptionsAppliedSnapshotV1,
    revision: u64,
    source_id: WindowId,
) {
    let peers = cx
        .windows()
        .into_iter()
        .filter_map(|handle| handle.downcast::<ExplorerRoot>())
        .filter(|handle| handle.window_id() != source_id)
        .collect::<Vec<_>>();
    for peer in peers {
        let applied = applied.clone();
        let _ = peer.update(cx, |root, window, cx| {
            root.adopt_applied_folder_options(applied, revision);
            cx.notify();
            window.refresh();
        });
    }
}

/// Pure multi-window adopt helper for unit tests (no GPUI window graph required).
pub fn adopt_applied_folder_options_on_peers<'a>(
    peers: impl IntoIterator<Item = &'a mut AppViewState>,
    applied: state::FolderOptionsAppliedSnapshotV1,
    revision: u64,
) {
    for peer in peers {
        peer.adopt_applied_folder_options(applied.clone(), revision);
    }
}

/// Projects the native window/taskbar title from the last successfully resolved active location.
/// Address-bar drafts are deliberately excluded from this projection.
pub fn active_window_title(tabs: &explorer_model::ExplorerWindowState) -> String {
    window_title_for_history_entry(tabs.active_tab().history.current())
}

/// Projects one resolved history entry into a user-facing native window title.
pub fn window_title_for_history_entry(entry: Option<&explorer_model::HistoryEntry>) -> String {
    let Some(entry) = entry else {
        return PRODUCT_NAME.to_owned();
    };
    if let Some(path) = entry.location.path() {
        let title = path.as_os_str().to_string_lossy();
        if !title.trim().is_empty() {
            return title.into_owned();
        }
    }

    let display_title = entry.display_title.trim();
    let exposes_internal_identity = match &entry.location {
        explorer_model::LocationDescriptor::ParsingName(parsing_name) => {
            display_title.eq_ignore_ascii_case(parsing_name.trim())
        }
        explorer_model::LocationDescriptor::FileSystem(_)
        | explorer_model::LocationDescriptor::ShellNamespace(_)
        | explorer_model::LocationDescriptor::KnownFolder(_)
        | explorer_model::LocationDescriptor::Virtual(_) => false,
    };
    if display_title.is_empty() || exposes_internal_identity {
        PRODUCT_NAME.to_owned()
    } else {
        display_title.to_owned()
    }
}

fn current_tab_locations(
    state: &AppViewState,
) -> (Vec<(explorer_model::LocationDescriptor, String)>, usize) {
    let tabs = state.tabs();
    let locations = tabs
        .tabs()
        .iter()
        .filter_map(|tab| {
            tab.history
                .current()
                .map(|entry| (entry.location.clone(), entry.display_title.clone()))
        })
        .collect::<Vec<_>>();
    let active = tabs
        .tabs()
        .iter()
        .position(|tab| tab.id == tabs.active_tab_id())
        .unwrap_or(0)
        .min(locations.len().saturating_sub(1));
    (locations, active)
}

fn default_durable_window_placement() -> explorer_model::PersistedWindowPlacement {
    explorer_model::PersistedWindowPlacement {
        normal_bounds: explorer_model::PersistedRect {
            left: 0,
            top: 0,
            width: 1_120,
            height: 720,
        },
        source_work_area: explorer_model::PersistedRect {
            left: 0,
            top: 0,
            width: 1_920,
            height: 1_080,
        },
        source_dpi: 96,
        maximized: false,
    }
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    reason = "finite GPUI screen coordinates are rounded and saturated to the persisted i32 contract"
)]
fn persisted_rect(bounds: Bounds<gpui::Pixels>) -> explorer_model::PersistedRect {
    let coordinate = |value: gpui::Pixels| {
        f32::from(value)
            .round()
            .clamp(i32::MIN as f32, i32::MAX as f32) as i32
    };
    explorer_model::PersistedRect {
        left: coordinate(bounds.origin.x),
        top: coordinate(bounds.origin.y),
        width: coordinate(bounds.size.width).max(1),
        height: coordinate(bounds.size.height).max(1),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VisualFixtureState {
    Empty,
    Populated,
    Error,
    MultiTab,
    Operation,
    DragCue,
    Search,
    Focused,
}

const _: () = assert!(INITIAL_WINDOW_WIDTH >= MINIMUM_WINDOW_WIDTH);
const _: () = assert!(INITIAL_WINDOW_HEIGHT >= MINIMUM_WINDOW_HEIGHT);
const _: () = assert!(MINIMUM_WINDOW_WIDTH > 0.0);
const _: () = assert!(MINIMUM_WINDOW_HEIGHT > 0.0);

/// Initial UI state backed by the pure workspace model.
#[derive(Debug, Default)]
pub struct ExplorerUiState {
    model: WorkspaceModel,
}

impl ExplorerUiState {
    /// Provides read-only access while the first GPUI entity is introduced.
    pub const fn model(&self) -> &WorkspaceModel {
        &self.model
    }
}

/// Theme and layout data owned by the root and shared with feature components.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct UiTokens {
    pub theme: ThemeTokens,
    pub layout: LayoutTokens,
    pub typography: TypographyTokens,
}

impl Default for UiTokens {
    fn default() -> Self {
        Self {
            theme: ThemeTokens::light(),
            layout: LayoutTokens::WINDOWS_11,
            typography: TypographyTokens::WINDOWS_11_ZH_TW,
        }
    }
}

#[derive(Clone)]
struct ContextMenuHover {
    tab: explorer_model::TabId,
    generation: explorer_model::Generation,
    item_id: Option<explorer_model::ShellItemId>,
    extended_verbs: bool,
    since: Instant,
}

/// Minimal render root used by the M0 executable checkpoint.
pub struct ExplorerRoot {
    icon_retries: HashMap<explorer_model::ShellIconKey, (u8, Option<Instant>)>,
    menu_input_guard: Option<menu_input::MenuInputGuard>,
    context_menu_hover: Option<ContextMenuHover>,
    context_menu_hover_task: Option<gpui::Task<()>>,
    context_menu_initial_directory: Option<(explorer_model::TabId, explorer_model::Generation)>,
    tokens: UiTokens,
    state: AppViewState,
    service: Option<Arc<dyn ExplorerService>>,
    service_pump_last_activity: Instant,
    pending_foreground_events: VecDeque<explorer_model::ExplorerEvent>,
    pending_enrichment_events: VecDeque<explorer_model::ExplorerEvent>,
    pending_extension_file_operations: VecDeque<explorer_model::FileOperationRequest>,
    enrichment_retry_needed: bool,
    service_qos: explorer_jobs::InteractionFirstQos,
    service_delivery: qos::UiDeliveryCounters,
    navigation_started: HashMap<explorer_model::RequestId, Instant>,
    /// UI work still running; drives the loading bar shown after 0.5 s.
    busy: busy::BusyTracker,
    /// Bookmark file jobs (export, import, backup, restore) running off the UI thread.
    bookmark_jobs: busy::BusyCounter,
    first_batch_seen: HashSet<explorer_model::RequestId>,
    shell_icons: VisibleItemIconCache,
    base_icons: BaseIconCache,
    icon_epochs: explorer_model::IconInvalidationEpochs,
    pending_base_icons: HashMap<explorer_model::ShellIconKey, explorer_model::BaseIconKey>,
    pending_visible_bases: HashMap<explorer_model::ShellIconKey, explorer_model::BaseIconKey>,
    failed_base_icons: HashSet<explorer_model::BaseIconKey>,
    item_overlay_epochs: HashMap<explorer_model::ShellItemId, u64>,
    negative_icon_keys: HashSet<explorer_model::ShellIconKey>,
    negative_icon_order: VecDeque<explorer_model::ShellIconKey>,
    shell_icon_dpi: u16,
    pending_icon_keys: HashSet<explorer_model::ShellIconKey>,
    pending_icon_contexts: HashMap<explorer_model::ShellIconKey, explorer_model::RequestContext>,
    pending_thumbnail_keys: HashSet<explorer_model::ThumbnailRequestKey>,
    thumbnail_scheduler: explorer_jobs::ThumbnailScheduler,
    cache_inspector: Option<Arc<cache_inspector::CacheInspectorModel>>,
    thumbnail_content_stamps: HashMap<explorer_model::ShellItemId, ThumbnailContentStamp>,
    thumbnail_memory_cache: explorer_jobs::ThumbnailMemoryCache,
    thumbnail_requests: HashMap<
        explorer_model::ThumbnailRequestKey,
        (
            explorer_model::RequestContext,
            explorer_model::LocationDescriptor,
            explorer_model::ThumbnailConsumer,
        ),
    >,
    thumbnail_presentations:
        HashMap<explorer_model::ThumbnailRequestKey, explorer_model::ShellIconKey>,
    preview_thumbnail_key: Option<explorer_model::ThumbnailRequestKey>,
    preview_content: preview_content::PreviewContentController,
    preview_texture: Option<Arc<RenderImage>>,
    preview_thumbnail_failed: bool,
    preview_coordinator: explorer_jobs::PreviewCoordinator,
    preview_clock: Instant,
    preview_selection_signature: Option<(
        explorer_model::TabId,
        Option<explorer_model::ShellItemId>,
        bool,
    )>,
    preview_host_boundary: Option<(u64, i32, i32, u32, u32, u32)>,
    navigation_scroll: gpui::ScrollHandle,
    file_scroll: gpui::ScrollHandle,
    file_scroll_tab_id: Option<explorer_model::TabId>,
    inactive_file_scrolls: HashMap<explorer_model::TabId, gpui::ScrollHandle>,
    tab_scroll: gpui::ScrollHandle,
    file_viewport_width: f32,
    pending_file_row_reveal: Option<usize>,
    file_performance: Arc<performance::FileViewPerformanceCounters>,
    focus_handle: Option<gpui::FocusHandle>,
    breadcrumb_menu_focus: Option<gpui::FocusHandle>,
    command_menu_focus: Option<gpui::FocusHandle>,
    address_input: Option<gpui::Entity<EditableTextState>>,
    search_input: Option<gpui::Entity<EditableTextState>>,
    rename_input: Option<gpui::Entity<EditableTextState>>,
    bookmark_editor_anchor: Option<(i32, i32)>,
    pointer_capture_factory: Option<PointerCaptureFactory>,
    pointer_capture: Option<Box<dyn PointerCaptureSession>>,
    durable_state_observer: Option<DurableStateObserver>,
    extension_settings_observer: Option<ExtensionSettingsObserver>,
    durable_window_placement: explorer_model::PersistedWindowPlacement,
    session_reset_observer: Option<SessionResetObserver>,
    broker_retry_observer: Option<BrokerRetryObserver>,
    command_prompt_launcher: Option<CommandPromptLauncher>,
    bookmark_file_launcher: Option<BookmarkFileLauncher>,
    live_window_publisher: Option<LiveWindowPublisher>,
    handoff_to_file_explorer: Option<HandoffToFileExplorer>,
    intercepted_tab_source: Option<InterceptedTabSource>,
    tab_transfer: Option<tab_transfer::TabTransferState>,
    intercepted_tab_activator: Option<InterceptedTabActivator>,
    closed_window_id: u64,
    restore_closed_window: Option<ClosedWindowRestore>,
    list_closed_windows: Option<ClosedWindowList>,
    sftp_address_login: Option<SftpAddressLoginState>,
    ftp_address_login: Option<SftpAddressLoginState>,
    gdrive_address_login: Option<SftpAddressLoginState>,
    network_login: Option<NetworkLoginState>,
    folder_options_window_observer: Option<FolderOptionsWindowObserver>,
    search_engine_probe: Option<
        std::rc::Rc<
            dyn Fn(&explorer_model::LocationDescriptor) -> explorer_model::SearchEngineAvailability,
        >,
    >,
    folder_options_applied_observer: Option<FolderOptionsAppliedObserver>,
    bookmark_editor_window_observer: Option<BookmarkEditorWindowObserver>,
    bookmark_manager_window_observer: Option<BookmarkManagerWindowObserver>,
    bookmark_action_window_observer: Option<BookmarkActionWindowObserver>,
    bookmark_delete_window_observer: Option<BookmarkDeleteWindowObserver>,
    bookmark_folder_delete_window_observer: Option<BookmarkFolderDeleteWindowObserver>,
    bookmark_folder_editor_window_observer: Option<BookmarkFolderEditorWindowObserver>,
    remote_properties_window_observer: Option<RemotePropertiesWindowObserver>,
    remote_symlink_window_observer: Option<RemoteSymlinkWindowObserver>,
    details_column_menu_popup_observer: Option<DetailsColumnMenuPopupObserver>,
    transfer_window_observer: Option<TransferWindowObserver>,
    remote_runtime: Option<RemoteRuntimeState>,
    pending_remote_selection: Option<(
        explorer_model::TabId,
        explorer_model::LocationDescriptor,
        explorer_model::LocationDescriptor,
    )>,
    last_window_title: Option<String>,
    /// Activation seen by the previous render; blur work (menus, address edit, rename) runs on the
    /// active→inactive edge.
    window_was_active: bool,
    navigation_history_release_deadline: Option<Instant>,
    safe_mode_offers: Vec<SafeModeOfferV1>,
    safe_mode_details_expanded: bool,
    safe_mode_confirm: Option<SafeModeConfirmObserverV1>,
    safe_mode_confirmation_error: Option<String>,
    extension_ui_pump: Option<Box<dyn ExtensionUiPumpPortV1>>,
    visual_column_runtime: Option<folder_size_column::VisualColumnRuntimeHandleV1>,
    visual_column_descriptor_enabled: bool,
    folder_size_visuals: Option<folder_size_column::FolderSizeColumnVisuals>,
    folder_size_requested: HashSet<(
        explorer_model::TabId,
        explorer_model::Generation,
        explorer_model::ShellItemId,
        bool,
    )>,
    folder_size_scan: SnapshotScanCursor<FolderSizeScanKeyV1>,
    folder_size_context: Option<explorer_model::RequestContext>,
    folder_size_location: Option<explorer_model::LocationDescriptor>,
    folder_size_display_override: Option<folder_size_column::FolderSizeDisplayMode>,
    code_lines_runtimes: Vec<code_lines_column::CodeLinesRuntimeHandleV1>,
    code_lines_visuals: Vec<code_lines_column::CodeLinesColumnVisuals>,
    code_lines_location: Option<explorer_model::LocationDescriptor>,
    code_lines_requested: HashSet<(
        explorer_model::ColumnId,
        explorer_model::TabId,
        explorer_model::Generation,
        explorer_model::ShellItemId,
    )>,
    code_lines_scan: SnapshotScanCursor<CodeLinesScanKeyV1>,
    /// Indices of folder rows among the rows `code_lines_scan` has walked.
    code_lines_scan_folders: Vec<usize>,
    code_lines_display_override: Option<code_lines_column::CodeLinesDisplayMode>,
    size_map_runtime: Option<size_map_view::SizeMapRuntimeHandleV1>,
    size_map_visuals: Option<size_map_view::SizeMapVisualsV1>,
    size_map_visual_context: Option<explorer_model::RequestContext>,
    size_map_requested: HashSet<(
        explorer_model::TabId,
        explorer_model::Generation,
        explorer_model::ShellItemId,
    )>,
}

/// Receives owned durable model snapshots after accepted reducer transitions.
pub type DurableStateObserver = Arc<
    dyn Fn(
            explorer_model::ExplorerWindowState,
            bool,
            Vec<explorer_model::PersistedQuickAccessPin>,
            explorer_model::Bookmarks,
            explorer_model::PersistedWindowPlacement,
            Option<explorer_model::AppLocale>,
            Option<String>,
        ) -> bool
        + Send
        + Sync,
>;
/// Persists the package desired-state portion of Folder Options before Apply/OK commits.
pub type ExtensionSettingsObserver =
    Arc<dyn Fn(Vec<(String, bool)>) -> Result<(), String> + Send + Sync>;
/// Sends explicit reset commands to the app-owned background session store.
pub type SessionResetObserver =
    Arc<dyn Fn(explorer_model::SessionResetScope) -> bool + Send + Sync>;
pub type BrokerRetryObserver = Arc<dyn Fn() -> state::BrokerUiHealth + Send + Sync>;
pub type CommandPromptLauncher =
    Arc<dyn Fn(Option<std::path::PathBuf>) -> Result<(), String> + Send + Sync>;
pub type BookmarkFileLauncher =
    Arc<dyn Fn(explorer_model::LocationDescriptor) -> Result<(), String> + Send + Sync>;
pub type LiveWindowPublisher =
    Arc<dyn Fn(Vec<(explorer_model::LocationDescriptor, String)>, usize) + Send + Sync>;
pub type HandoffToFileExplorer = Arc<
    dyn Fn(Vec<(explorer_model::LocationDescriptor, String)>, usize) -> Result<(), String>
        + Send
        + Sync,
>;
/// One request drained from an [`InterceptedTabSource`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum InterceptedTabEvent {
    /// Open `location` in a new tab, optionally selecting `select_item`.
    /// `request_id` is set when a [`Self::LateSelection`] may follow.
    Open {
        request_id: Option<u64>,
        location: explorer_model::LocationDescriptor,
        select_item: Option<explorer_model::LocationDescriptor>,
    },
    /// Reuse a tab showing this folder before opening another one.
    OpenOrReuse {
        location: explorer_model::LocationDescriptor,
        select_item: Option<explorer_model::LocationDescriptor>,
    },
    /// Select `item` in the tab opened for `request_id`, if that tab still
    /// shows `location` and the user has not selected anything there.
    LateSelection {
        request_id: u64,
        location: explorer_model::LocationDescriptor,
        item: explorer_model::LocationDescriptor,
    },
    /// Selects a file through this window's registered Shell folder.
    RegisteredSelection {
        location: explorer_model::LocationDescriptor,
        item: explorer_model::LocationDescriptor,
    },
}
pub type InterceptedTabSource = Arc<dyn Fn() -> Vec<InterceptedTabEvent> + Send + Sync>;
/// Brings the window that just opened intercepted tabs to the foreground.
/// Must return at once: it runs on the GPUI thread.
pub type InterceptedTabActivator = Arc<dyn Fn() + Send + Sync>;
pub type ClosedWindowRestore = Arc<dyn Fn(u64, Option<u16>) -> bool + Send + Sync>;
pub type ClosedWindowList = Arc<dyn Fn() -> Vec<state::ClosedWindowRecord> + Send + Sync>;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum DetailsColumnPopupActivation {
    #[default]
    Terminal,
    PersistentToggle,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DetailsColumnMenuPopupEntry {
    Item {
        label: String,
        checked: bool,
        enabled: bool,
        activation: DetailsColumnPopupActivation,
    },
    Separator,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DetailsColumnMenuPopupRequest {
    pub owner_window: u64,
    pub screen_x: i32,
    pub screen_y: i32,
    pub dark: bool,
    pub immersive: bool,
    pub session_id: u64,
    pub entries: Vec<DetailsColumnMenuPopupEntry>,
}

pub type DetailsColumnMenuPopupObserver = std::rc::Rc<
    dyn Fn(
        DetailsColumnMenuPopupRequest,
        Vec<ExplorerAction>,
        &mut gpui::Context<ExplorerRoot>,
    ) -> bool,
>;
pub type TransferWindowObserver = std::rc::Rc<
    dyn Fn(
        transfer_center_window::TransferWindowRequestV1,
        &mut gpui::Context<ExplorerRoot>,
    ) -> bool,
>;
pub type SftpAddressLoginObserver =
    Arc<dyn Fn(&str) -> Result<Option<explorer_model::LocationDescriptor>, String> + Send + Sync>;
type SftpAddressLoginResult = Result<Option<explorer_model::LocationDescriptor>, String>;

struct SftpAddressLoginState {
    observer: SftpAddressLoginObserver,
    sender: std::sync::mpsc::Sender<(u64, SftpAddressLoginResult)>,
    receiver: std::sync::mpsc::Receiver<(u64, SftpAddressLoginResult)>,
    next_request: u64,
    active_request: Option<u64>,
}

/// Blocking credential input for one UNC host. The observer runs off the UI thread and returns
/// `Ok(true)` when the share is reachable, `Ok(false)` when the user cancelled, and `Err` on an
/// unexpected failure. Secrets never cross this boundary.
pub struct NetworkLoginInput {
    pub host: String,
    pub remote: String,
    pub message: String,
}
pub type NetworkLoginObserver =
    Arc<dyn Fn(NetworkLoginInput) -> Result<bool, String> + Send + Sync>;

struct NetworkLoginState {
    observer: NetworkLoginObserver,
    sender: std::sync::mpsc::Sender<(u64, Result<bool, String>)>,
    receiver: std::sync::mpsc::Receiver<(u64, Result<bool, String>)>,
    next_request: u64,
    active_request: Option<u64>,
    active_remote: Option<String>,
    pending_retry: Option<state::NetworkLoginRetry>,
}
/// Application-owned bridge that creates or activates the singleton Folder
/// Options native window after the reducer has created a fresh draft.
pub type FolderOptionsWindowObserver = std::rc::Rc<
    dyn Fn(
        bool,
        Option<folder_options_window::FolderOptionsWindowSnapshotV1>,
        &mut gpui::Context<ExplorerRoot>,
    ) -> bool,
>;
/// Publishes a successful Folder Options Apply/OK to every other live Explorer root.
pub type FolderOptionsAppliedObserver =
    std::rc::Rc<dyn Fn(state::FolderOptionsAppliedSnapshotV1, u64, WindowId, &mut App)>;
pub type BookmarkEditorWindowObserver = std::rc::Rc<
    dyn Fn(
        bookmark_editor_window::BookmarkEditorWindowSnapshotV1,
        &mut gpui::Context<ExplorerRoot>,
    ) -> bool,
>;
pub type BookmarkManagerWindowObserver = std::rc::Rc<
    dyn Fn(
        bookmark_manager_window::BookmarkManagerWindowSnapshotV1,
        &mut gpui::Context<ExplorerRoot>,
    ) -> bool,
>;

#[cfg(test)]
fn parse_bookmark_backup(text: &str) -> Result<explorer_model::Bookmarks, serde_json::Error> {
    serde_json::from_str(text)
}

fn load_bookmarks_from_text(text: &str) -> Option<explorer_model::Bookmarks> {
    serde_json::from_str(text)
        .ok()
        .or_else(|| explorer_model::Bookmarks::from_netscape_html(text).ok())
        .or_else(|| explorer_model::Bookmarks::from_chromium_json(text).ok())
}

fn bookmark_stamp() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|value| value.as_secs())
        .unwrap_or(0);
    format!("{now}")
}

fn save_bookmark_history(bookmarks: &explorer_model::Bookmarks) -> Result<(), String> {
    let dir =
        chrome::bookmark_history_dir().ok_or_else(|| "LOCALAPPDATA is unavailable".to_owned())?;
    std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    let path = dir.join(format!("bookmarks-{}.json", bookmark_stamp()));
    let text = serde_json::to_string_pretty(bookmarks).map_err(|error| error.to_string())?;
    std::fs::write(path, text).map_err(|error| error.to_string())
}

fn import_bookmarks_from_installed_browsers() -> Option<explorer_model::Bookmarks> {
    let local = std::env::var_os("LOCALAPPDATA")?;
    let local = std::path::PathBuf::from(local);
    for relative in [
        "Google\\Chrome\\User Data\\Default\\Bookmarks",
        "Microsoft\\Edge\\User Data\\Default\\Bookmarks",
        "Chromium\\User Data\\Default\\Bookmarks",
    ] {
        let path = local.join(relative);
        if let Ok(text) = std::fs::read_to_string(&path)
            && let Ok(bookmarks) = explorer_model::Bookmarks::from_chromium_json(&text)
        {
            return Some(bookmarks);
        }
    }
    None
}
pub type BookmarkActionWindowObserver = std::rc::Rc<
    dyn Fn(
        bookmark_action_window::BookmarkActionWindowSnapshotV1,
        &mut gpui::Context<ExplorerRoot>,
    ) -> bool,
>;
pub type BookmarkDeleteWindowObserver = std::rc::Rc<
    dyn Fn(
        bookmark_delete_window::BookmarkDeleteWindowSnapshotV1,
        &mut Context<ExplorerRoot>,
    ) -> bool,
>;
pub type BookmarkFolderDeleteWindowObserver = std::rc::Rc<
    dyn Fn(
        bookmark_folder_delete_window::BookmarkFolderDeleteWindowSnapshotV1,
        &mut Context<ExplorerRoot>,
    ) -> bool,
>;
pub type BookmarkFolderEditorWindowObserver = std::rc::Rc<
    dyn Fn(
        bookmark_folder_editor_window::BookmarkFolderEditorWindowSnapshotV1,
        &mut gpui::Context<ExplorerRoot>,
    ) -> bool,
>;
pub type RemotePropertiesWindowObserver = std::rc::Rc<
    dyn Fn(
        remote_properties_window::RemotePropertiesWindowSnapshotV1,
        &mut Context<ExplorerRoot>,
    ) -> bool,
>;
pub type RemoteSymlinkWindowObserver = std::rc::Rc<
    dyn Fn(remote_symlink_window::RemoteSymlinkWindowUpdateV1, &mut Context<ExplorerRoot>) -> bool,
>;
pub type RemoteSymlinkExecutor = Arc<
    dyn Fn(
            explorer_model::LocationDescriptor,
            String,
            String,
            explorer_model::CancellationToken,
        ) -> Result<explorer_model::FileEntry, String>
        + Send
        + Sync,
>;
pub type RemoteMetadataExecutor = Arc<
    dyn Fn(
            explorer_model::LocationDescriptor,
            explorer_model::CancellationToken,
        ) -> Result<explorer_model::FileEntry, String>
        + Send
        + Sync,
>;

enum RemoteRuntimeResult {
    Symlink {
        request_id: u64,
        result: Result<explorer_model::FileEntry, String>,
    },
    Metadata {
        request_id: u64,
        result: Result<explorer_model::FileEntry, String>,
    },
}

struct ActiveRemoteRuntimeRequest {
    request_id: u64,
    session_id: u64,
    tab_id: explorer_model::TabId,
    generation: explorer_model::Generation,
    location: explorer_model::LocationDescriptor,
    cancellation: explorer_model::CancellationToken,
}

struct RemoteRuntimeState {
    symlink_executor: RemoteSymlinkExecutor,
    metadata_executor: RemoteMetadataExecutor,
    sender: std::sync::mpsc::Sender<RemoteRuntimeResult>,
    receiver: std::sync::mpsc::Receiver<RemoteRuntimeResult>,
    next_request: u64,
    next_session: u64,
    active_symlink: Option<ActiveRemoteRuntimeRequest>,
    active_metadata: Option<ActiveRemoteRuntimeRequest>,
}
/// Path-free Safe Mode identity shown before a native extension can be re-enabled.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SafeModeOfferV1 {
    /// Lifecycle-local opaque token returned unchanged to the application.
    pub presentation_token: u64,
    pub package_id: Option<String>,
    pub primary_interface_namespace: Option<u32>,
    pub primary_interface_value: Option<u64>,
    pub operation: String,
}

fn safe_mode_extension_label(offer: &SafeModeOfferV1, catalog: explorer_i18n::Catalog) -> String {
    let key = match (
        offer.primary_interface_namespace,
        offer.primary_interface_value,
    ) {
        (Some(0x5345_0001), Some(4001 | 4002)) => "dialog-safe-mode-extension-lock-owners",
        (Some(0x5345_0001), Some(3001 | 3002)) => "dialog-safe-mode-extension-code-lines",
        (Some(0x5345_0001), Some(1001 | 1002)) => "dialog-safe-mode-extension-folder-size",
        (Some(0x5345_0001), Some(2001 | 2002)) => "dialog-safe-mode-extension-size-map",
        _ => "dialog-safe-mode-extension-unknown",
    };
    catalog.t(key)
}
/// Application-owned confirmation bridge. `Ok(())` is the sole condition that removes an offer.
pub type SafeModeConfirmObserverV1 = Arc<dyn Fn(u64) -> Result<(), String> + Send + Sync>;

/// App-owned extension presentation pump. The UI crate only asks whether a
/// checked, coalesced extension invalidation is due; it never depends on the
/// extension-host crate or projects extension job identities itself.
pub trait ExtensionUiPumpPortV1 {
    /// Returns true only when one current, coalesced UI invalidation should be
    /// delivered on this GPUI thread.
    fn poll_due(&mut self, now: Instant) -> bool;
}

fn extension_ui_pump_due(pump: Option<&mut Box<dyn ExtensionUiPumpPortV1>>, now: Instant) -> bool {
    pump.is_some_and(|pump| pump.poll_due(now))
}

fn service_pump_interval(last_activity: Instant, now: Instant, queued_events: usize) -> Duration {
    if queued_events > 0
        || now.saturating_duration_since(last_activity) < Duration::from_millis(500)
    {
        Duration::from_millis(16)
    } else {
        // Watcher events and extension completions remain bounded by 100 ms while idle.
        // Commands, interactions and delivered results restore the frame-rate drain.
        Duration::from_millis(100)
    }
}

fn is_durable_action(action: &ExplorerAction) -> bool {
    matches!(
        action,
        ExplorerAction::NewTab
            | ExplorerAction::ReopenClosed
            | ExplorerAction::CloseActiveTab
            | ExplorerAction::CloseTab { .. }
            | ExplorerAction::ReorderTab { .. }
            | ExplorerAction::ActivateTab { .. }
            | ExplorerAction::NextTab
            | ExplorerAction::PreviousTab
            | ExplorerAction::SetViewMode(_)
            | ExplorerAction::SetExtensionView { .. }
            | ExplorerAction::ZoomView { .. }
            | ExplorerAction::SetColumnId(_)
            | ExplorerAction::SetSortDirection(_)
            | ExplorerAction::SetDetailsColumnWidth { .. }
            | ExplorerAction::AutoSizeDetailsColumn { .. }
            | ExplorerAction::EndDetailsColumnResize
            | ExplorerAction::EndSidePaneResize
            | ExplorerAction::ResetSidePaneWidth
            | ExplorerAction::ToggleDetailsPane
            | ExplorerAction::TogglePreviewPane
            | ExplorerAction::ToggleItemCheckBoxes
            | ExplorerAction::ToggleFileNameExtensions
            | ExplorerAction::ToggleHiddenItems
            | ExplorerAction::ToggleCompactView
            | ExplorerAction::ApplyFolderOptions
            | ExplorerAction::ConfirmFolderOptions
            | ExplorerAction::ResetFolderOptions
            | ExplorerAction::ToggleRestorePreviousSession
            | ExplorerAction::ToggleTheme
            | ExplorerAction::SetColorTheme(_)
    )
}

fn is_passive_pointer_action(action: &ExplorerAction) -> bool {
    matches!(
        action,
        ExplorerAction::UpdateMarquee { .. }
            | ExplorerAction::EndMarquee
            | ExplorerAction::UpdateFileDrag { .. }
            | ExplorerAction::CancelFileDrag
            | ExplorerAction::UpdateExternalDrag { .. }
            | ExplorerAction::UpdateDetailsColumnResize { .. }
            | ExplorerAction::EndDetailsColumnResize
            | ExplorerAction::UpdateDetailsColumnDragPreview { .. }
            | ExplorerAction::UpdateBookmarkDropCue { .. }
            | ExplorerAction::CommitDetailsColumnDrag
            | ExplorerAction::CancelDetailsColumnDrag
            | ExplorerAction::UpdateSidePaneResize { .. }
            | ExplorerAction::EndSidePaneResize
            | ExplorerAction::UpdateColumnPreviewResize { .. }
            | ExplorerAction::EndColumnPreviewResize
            | ExplorerAction::UpdateColumnVerticalScroll { .. }
            | ExplorerAction::EndColumnVerticalScroll
            | ExplorerAction::UpdateColumnHorizontalScroll { .. }
            | ExplorerAction::EndColumnHorizontalScroll
            | ExplorerAction::UpdateColumnWidthResize { .. }
            | ExplorerAction::EndColumnWidthResize
            | ExplorerAction::UpdateScrollbarDrag { .. }
            | ExplorerAction::EndScrollbarDrag { .. }
            | ExplorerAction::UpdateNavigationPaneResize { .. }
            | ExplorerAction::EndNavigationPaneResize
    )
}

fn should_end_address_edit(action: &ExplorerAction, source: ActionSource) -> bool {
    let address_action = matches!(
        action,
        ExplorerAction::FocusAddress
            | ExplorerAction::EnterAddressEdit
            | ExplorerAction::UpdateAddressDraft(_)
            | ExplorerAction::SubmitAddress(_)
            | ExplorerAction::CancelAddressEdit
            | ExplorerAction::SubmitFocusedInput
            | ExplorerAction::CancelFocusedInput
    );
    !(address_action || source == ActionSource::Mouse && is_passive_pointer_action(action))
}

fn should_end_inline_rename(action: &ExplorerAction, source: ActionSource) -> bool {
    source == ActionSource::Mouse
        && !matches!(
            action,
            ExplorerAction::BeginRenameFocused
                | ExplorerAction::CommitInlineRename
                | ExplorerAction::CancelInlineRename
        )
        && !is_passive_pointer_action(action)
        && !should_cancel_inline_rename(action)
}

fn should_cancel_inline_rename(action: &ExplorerAction) -> bool {
    matches!(
        action,
        ExplorerAction::NewTab
            | ExplorerAction::ReopenClosed
            | ExplorerAction::CloseActiveTab
            | ExplorerAction::ActivateTab { .. }
            | ExplorerAction::CloseTab { .. }
            | ExplorerAction::ReorderTab { .. }
            | ExplorerAction::ReorderTabBeside { .. }
            | ExplorerAction::NextTab
            | ExplorerAction::PreviousTab
            | ExplorerAction::ActivateBookmark { .. }
            | ExplorerAction::OpenBookmarkInNewTab { .. }
            | ExplorerAction::ToggleBookmarkFolderMenu { .. }
    )
}

fn clipboard_shortcut_ignore_reason(
    root: &ExplorerRoot,
    event: &gpui::KeyDownEvent,
) -> &'static str {
    let key = event.keystroke.key.as_str();
    if root.state.rename_editor().is_some() {
        return "inline_rename_active";
    }
    let surface = root.state.focused_surface();
    let paste_reaches_folder = key == "v"
        && !matches!(
            surface,
            focus::FocusSurface::AddressBar | focus::FocusSurface::Search
        );
    if surface != focus::FocusSurface::FileView
        && matches!(key, "c" | "v" | "x")
        && !paste_reaches_folder
    {
        return "focus_not_file_view";
    }
    match key {
        "w" => "close_tab_not_handled",
        "c" | "x" if root.state.tabs().active_tab().selection.is_empty() => "no_selection",
        "v" if matches!(
            root.state.clipboard(),
            explorer_model::ClipboardState::None { .. }
                | explorer_model::ClipboardState::Unsupported { .. }
        ) =>
        {
            "clipboard_empty"
        }
        "v" if !root.state.active_presentation().can_write => "not_writable",
        _ => "not_dispatched",
    }
}

fn location_kind(location: &explorer_model::LocationDescriptor) -> String {
    match location {
        explorer_model::LocationDescriptor::FileSystem(_) => "filesystem".to_owned(),
        explorer_model::LocationDescriptor::Virtual(remote) => {
            format!("virtual:{}", remote.provider_id)
        }
        _ => "other".to_owned(),
    }
}

fn clipboard_kind(state: &explorer_model::ClipboardState) -> &'static str {
    match state {
        explorer_model::ClipboardState::None { .. } => "none",
        explorer_model::ClipboardState::Unsupported { .. } => "unsupported",
        explorer_model::ClipboardState::Owned { .. } => "owned",
        explorer_model::ClipboardState::External { .. } => "external",
    }
}

fn drag_command_label(command: &explorer_model::ExplorerCommand) -> &'static str {
    match command {
        explorer_model::ExplorerCommand::DataTransfer { request, .. } => match request {
            explorer_model::DataTransferRequest::BeginDrag { .. } => "begin_drag",
            explorer_model::DataTransferRequest::DropExternal { .. } => "drop_external",
            explorer_model::DataTransferRequest::LaunchExecutable { .. } => "launch_executable",
            explorer_model::DataTransferRequest::Copy { .. } => "copy",
            explorer_model::DataTransferRequest::Cut { .. } => "cut",
            explorer_model::DataTransferRequest::Paste { .. } => "paste",
        },
        _ => "other",
    }
}

/// Ctrl+V pastes into the folder on screen when keyboard focus is left on a
/// non-text surface by the gesture that switched folders (a navigation-pane
/// click, a bookmark, a tab). The address bar and search box keep Ctrl+V for
/// text, so they never reach this.
fn current_folder_paste_key_action(
    event: &gpui::KeyDownEvent,
    surface: focus::FocusSurface,
) -> Option<ExplorerAction> {
    let modifiers = &event.keystroke.modifiers;
    let paste = modifiers.control
        && !modifiers.shift
        && !modifiers.alt
        && !modifiers.platform
        && event.keystroke.key.eq_ignore_ascii_case("v");
    let non_text_surface = matches!(
        surface,
        focus::FocusSurface::NavigationPane
            | focus::FocusSurface::CommandBar
            | focus::FocusSurface::TabStrip
            | focus::FocusSurface::StatusBar
            | focus::FocusSurface::PreviewPane
            | focus::FocusSurface::WindowChrome
    );
    (paste && non_text_surface).then_some(ExplorerAction::Paste)
}

fn file_view_global_command_action(event: &gpui::KeyDownEvent) -> Option<ExplorerAction> {
    if let Some(action) = file_history_key_action(event) {
        return Some(action);
    }
    if event.keystroke.modifiers.control {
        match event.keystroke.key.as_str() {
            "a" => return Some(ExplorerAction::SelectAllItems),
            "i" => return Some(ExplorerAction::InvertSelection),
            "c" => return Some(ExplorerAction::CopySelected),
            "x" => return Some(ExplorerAction::CutSelected),
            "v" => return Some(ExplorerAction::Paste),
            _ => {}
        }
    }
    match event.keystroke.key.as_str() {
        // Parent folder. History back is Alt+Left, owned by the window NavigateBack binding.
        "backspace"
            if !event.keystroke.modifiers.control
                && !event.keystroke.modifiers.alt
                && !event.keystroke.modifiers.shift
                && !event.keystroke.modifiers.platform =>
        {
            Some(ExplorerAction::Up)
        }
        "f3" => Some(ExplorerAction::FocusSearch),
        _ => None,
    }
}

fn file_history_key_action(event: &gpui::KeyDownEvent) -> Option<ExplorerAction> {
    let modifiers = event.keystroke.modifiers;
    if !modifiers.control || modifiers.shift || modifiers.alt || modifiers.platform {
        return None;
    }
    match event.keystroke.key.as_str() {
        "z" => Some(ExplorerAction::UndoCurrentFolder),
        "y" => Some(ExplorerAction::RedoCurrentFolder),
        _ => None,
    }
}

/// File commands that must run in Columns before the Details row-count gate.
///
/// An ancestor column can be the command target while the navigated folder is empty.
/// F2 and Delete therefore cannot wait for a rightmost presentation row.
fn column_keyboard_command(key: &str, shift: bool) -> Option<ExplorerAction> {
    match key {
        "f2" if !shift => Some(ExplorerAction::BeginRenameFocused),
        "delete" if shift => Some(ExplorerAction::RequestPermanentDelete),
        "delete" => Some(ExplorerAction::RecycleDeleteSelected),
        _ => None,
    }
}

/// Arrow and Ctrl+Space handling for the active column.
///
/// Ctrl+arrow must not fall through to the navigated folder's flat row list.
/// Shift extends the range inside the active column. A zero move with Ctrl
/// toggles the focused item in that same column.
fn column_cursor_key_action(key: &str, shift: bool, control: bool) -> Option<ExplorerAction> {
    let (vertical, horizontal) = match key {
        "up" => (-1, 0),
        "down" => (1, 0),
        "left" => (0, -1),
        "right" => (0, 1),
        "space" if control && !shift => {
            return Some(ExplorerAction::MoveColumnCursor {
                vertical: 0,
                horizontal: 0,
                shift: false,
                control: true,
            });
        }
        _ => return None,
    };
    Some(ExplorerAction::MoveColumnCursor {
        vertical,
        horizontal,
        shift,
        control,
    })
}

fn file_view_item_command_action(
    event: &gpui::KeyDownEvent,
    current: usize,
) -> Option<ExplorerAction> {
    match event.keystroke.key.as_str() {
        "enter" if event.keystroke.modifiers.alt => Some(ExplorerAction::ShowPropertiesSelected),
        "enter" => Some(ExplorerAction::OpenItem {
            row_index: current,
            new_tab: event.keystroke.modifiers.control,
        }),
        "space" if event.keystroke.modifiers.control => {
            Some(ExplorerAction::SelectAdditionalItem { row_index: current })
        }
        "space" => Some(ExplorerAction::SelectItem { row_index: current }),
        "f2" => Some(ExplorerAction::BeginRenameFocused),
        "delete" if event.keystroke.modifiers.shift => Some(ExplorerAction::RequestPermanentDelete),
        "delete" => Some(ExplorerAction::RecycleDeleteSelected),
        _ => None,
    }
}

impl ExplorerRoot {
    fn record_icon_failure(
        &mut self,
        key: &explorer_model::ShellIconKey,
        reason: explorer_model::ShellIconFallbackReason,
        now: Instant,
    ) {
        self.pending_icon_keys.remove(key);
        self.pending_icon_contexts.remove(key);
        self.pending_visible_bases.remove(key);
        let base = self.pending_base_icons.remove(key);
        if reason == explorer_model::ShellIconFallbackReason::ShellUnavailable {
            // A busy/cancelled Shell worker is not evidence that the item has no icon.
            // Keep retrying only through the current viewport, with bounded backoff.
            if self.icon_retries.len() >= 2048 && !self.icon_retries.contains_key(key) {
                self.icon_retries.clear();
            }
            let retry = self.icon_retries.entry(key.clone()).or_insert((0, None));
            retry.0 = retry.0.saturating_add(1).min(7);
            retry.1 = Some(now + Duration::from_millis((500_u64 << (retry.0 - 1)).min(30_000)));
        } else {
            self.icon_retries.remove(key);
            if let Some(base) = base {
                self.failed_base_icons.insert(base);
            }
            self.remember_negative_icon(key.clone());
        }
    }

    fn wake_icon_retries(&mut self, now: Instant) -> bool {
        let mut due = false;
        for (_, deadline) in self.icon_retries.values_mut() {
            if deadline.is_some_and(|deadline| deadline <= now) {
                *deadline = None;
                due = true;
            }
        }
        due
    }

    fn icon_retry_waiting(&self, key: &explorer_model::ShellIconKey) -> bool {
        self.icon_retries
            .get(key)
            .is_some_and(|(_, deadline)| deadline.is_some())
    }

    fn remember_negative_icon(&mut self, key: explorer_model::ShellIconKey) {
        if self.negative_icon_keys.insert(key.clone()) {
            self.negative_icon_order.push_back(key);
        }
        while self.negative_icon_order.len() > 2_048 {
            if let Some(oldest) = self.negative_icon_order.pop_front() {
                self.negative_icon_keys.remove(&oldest);
            }
        }
    }

    fn refresh_tortoise_git_status(&mut self) -> bool {
        if !self.state.tortoise_git_available() {
            return false;
        }
        let newest_item_epoch = self
            .item_overlay_epochs
            .values()
            .copied()
            .max()
            .unwrap_or_default();
        self.icon_epochs.advance_overlay_past(newest_item_epoch);
        self.item_overlay_epochs.clear();
        self.shell_icons.clear_overlay_dependent();
        self.negative_icon_keys.clear();
        self.negative_icon_order.clear();
        self.pending_icon_keys.clear();
        self.pending_icon_contexts.clear();
        self.pending_visible_bases.clear();

        let thumbnail_consumers = self
            .thumbnail_requests
            .iter()
            .map(|(key, (_, _, consumer))| (key.clone(), *consumer))
            .collect::<Vec<_>>();
        for (key, consumer) in thumbnail_consumers {
            let _ = self.thumbnail_scheduler.cancel_consumer(&key, consumer);
        }
        self.pending_thumbnail_keys.clear();
        self.thumbnail_requests.clear();
        self.thumbnail_presentations.clear();

        let tab = self.state.tabs().active_tab();
        let context = explorer_model::RequestContext::new(tab.id, tab.generation);
        let entries = tab
            .visible_snapshot()
            .map(|snapshot| snapshot.shared_entries())
            .unwrap_or_default();
        self.submit_file_icon_loads(&context, &entries);
        self.submit_navigation_icon_loads();
        true
    }

    fn prepare_menu_input(&mut self, owner: u64) {
        // A replacement menu retains the original input method, never the
        // temporary English layout from the previous menu.
        if self.menu_input_guard.is_none() {
            self.menu_input_guard = Some(menu_input::prepare(owner));
        }
    }

    fn restore_menu_input_if_closed(&mut self) {
        if !self.state.context_menu_pending()
            && !self.state.app_context_menu_open()
            && self.state.navigation_fallback_context_menu().is_none()
        {
            self.menu_input_guard.take();
        }
    }

    pub fn new(tokens: UiTokens) -> Self {
        Self {
            tokens,
            state: AppViewState::default(),
            service: None,
            service_pump_last_activity: Instant::now(),
            pending_foreground_events: VecDeque::new(),
            pending_enrichment_events: VecDeque::new(),
            pending_extension_file_operations: VecDeque::new(),
            enrichment_retry_needed: false,
            service_qos: explorer_jobs::InteractionFirstQos::default(),
            service_delivery: qos::UiDeliveryCounters::default(),
            navigation_started: HashMap::new(),
            busy: busy::BusyTracker::default(),
            bookmark_jobs: busy::BusyCounter::default(),
            first_batch_seen: HashSet::new(),
            shell_icons: VisibleItemIconCache::default(),
            base_icons: BaseIconCache::default(),
            icon_epochs: initial_icon_epochs(),
            pending_base_icons: HashMap::new(),
            pending_visible_bases: HashMap::new(),
            failed_base_icons: HashSet::new(),
            item_overlay_epochs: HashMap::new(),
            negative_icon_keys: HashSet::new(),
            negative_icon_order: VecDeque::new(),
            shell_icon_dpi: 96,
            pending_icon_keys: HashSet::new(),
            pending_icon_contexts: HashMap::new(),
            pending_thumbnail_keys: HashSet::new(),
            thumbnail_scheduler: new_thumbnail_scheduler(),
            cache_inspector: None,
            thumbnail_content_stamps: HashMap::new(),
            thumbnail_memory_cache: explorer_jobs::ThumbnailMemoryCache::new(
                usize::from(explorer_model::DEFAULT_THUMBNAIL_CACHE_MEMORY_MB) * 1024 * 1024,
                2_048,
            ),
            thumbnail_requests: HashMap::new(),
            thumbnail_presentations: HashMap::new(),
            preview_thumbnail_key: None,
            preview_content: preview_content::PreviewContentController::default(),
            preview_texture: None,
            preview_thumbnail_failed: false,
            preview_coordinator: explorer_jobs::PreviewCoordinator::new(Duration::from_millis(75)),
            preview_clock: Instant::now(),
            preview_selection_signature: None,
            preview_host_boundary: None,
            navigation_scroll: gpui::ScrollHandle::new(),
            file_scroll: gpui::ScrollHandle::new(),
            file_scroll_tab_id: None,
            inactive_file_scrolls: HashMap::new(),
            tab_scroll: gpui::ScrollHandle::new(),
            file_viewport_width: 0.0,
            pending_file_row_reveal: None,
            file_performance: Arc::new(performance::FileViewPerformanceCounters::default()),
            focus_handle: None,
            breadcrumb_menu_focus: None,
            command_menu_focus: None,
            address_input: None,
            search_input: None,
            rename_input: None,
            bookmark_editor_anchor: None,
            pointer_capture_factory: None,
            pointer_capture: None,
            menu_input_guard: None,
            context_menu_hover: None,
            context_menu_hover_task: None,
            context_menu_initial_directory: None,
            icon_retries: HashMap::new(),
            durable_state_observer: None,
            extension_settings_observer: None,
            durable_window_placement: default_durable_window_placement(),
            session_reset_observer: None,
            broker_retry_observer: None,
            command_prompt_launcher: None,
            bookmark_file_launcher: None,
            live_window_publisher: None,
            handoff_to_file_explorer: None,
            intercepted_tab_source: None,
            tab_transfer: None,
            intercepted_tab_activator: None,
            closed_window_id: 0,
            restore_closed_window: None,
            list_closed_windows: None,
            sftp_address_login: None,
            ftp_address_login: None,
            gdrive_address_login: None,
            network_login: None,
            folder_options_window_observer: None,
            search_engine_probe: None,
            folder_options_applied_observer: None,
            bookmark_editor_window_observer: None,
            bookmark_manager_window_observer: None,
            bookmark_action_window_observer: None,
            bookmark_delete_window_observer: None,
            bookmark_folder_delete_window_observer: None,
            bookmark_folder_editor_window_observer: None,
            remote_properties_window_observer: None,
            remote_symlink_window_observer: None,
            details_column_menu_popup_observer: None,
            transfer_window_observer: None,
            remote_runtime: None,
            pending_remote_selection: None,
            last_window_title: None,
            window_was_active: false,
            navigation_history_release_deadline: None,
            safe_mode_offers: Vec::new(),
            safe_mode_details_expanded: false,
            safe_mode_confirm: None,
            safe_mode_confirmation_error: None,
            extension_ui_pump: None,
            visual_column_runtime: None,
            visual_column_descriptor_enabled: false,
            folder_size_visuals: None,
            folder_size_requested: HashSet::new(),
            folder_size_scan: SnapshotScanCursor::default(),
            folder_size_context: None,
            folder_size_location: None,
            folder_size_display_override: None,
            code_lines_runtimes: Vec::new(),
            code_lines_visuals: Vec::new(),
            code_lines_location: None,
            code_lines_requested: HashSet::new(),
            code_lines_scan: SnapshotScanCursor::default(),
            code_lines_scan_folders: Vec::new(),
            code_lines_display_override: None,
            size_map_runtime: None,
            size_map_visuals: None,
            size_map_visual_context: None,
            size_map_requested: HashSet::new(),
        }
    }

    /// Installs the application-owned extension invalidation pump before the
    /// normal 16 ms service loop starts. Replacing a dormant pump is safe
    /// during composition; workers cannot reach this UI-owned object.
    pub fn attach_extension_ui_pump(&mut self, pump: Box<dyn ExtensionUiPumpPortV1>) {
        self.extension_ui_pump = Some(pump);
    }

    /// Draws local file context menus in-window instead of asking the platform Shell (Linux).
    pub fn enable_in_window_local_context_menus(&mut self) {
        self.state.set_in_window_local_context_menus(true);
    }

    /// Re-lists restored Home / Quick access / Favorites tabs once the locale, pins and bookmarks
    /// are configured (they were listed while the window was being built).
    pub fn refresh_ui_local_listings(&mut self) {
        for command in self.state.begin_ui_local_listing_refreshes() {
            self.submit_command(command);
        }
    }

    pub fn attach_command_prompt_launcher(&mut self, launcher: CommandPromptLauncher) {
        self.command_prompt_launcher = Some(launcher);
    }

    pub fn attach_sftp_address_login_observer(&mut self, observer: SftpAddressLoginObserver) {
        let (sender, receiver) = std::sync::mpsc::channel();
        self.sftp_address_login = Some(SftpAddressLoginState {
            observer,
            sender,
            receiver,
            next_request: 0,
            active_request: None,
        });
    }

    pub fn attach_ftp_address_login_observer(&mut self, observer: SftpAddressLoginObserver) {
        let (sender, receiver) = std::sync::mpsc::channel();
        self.ftp_address_login = Some(SftpAddressLoginState {
            observer,
            sender,
            receiver,
            next_request: 0,
            active_request: None,
        });
    }

    pub fn attach_gdrive_address_login_observer(&mut self, observer: SftpAddressLoginObserver) {
        let (sender, receiver) = std::sync::mpsc::channel();
        self.gdrive_address_login = Some(SftpAddressLoginState {
            observer,
            sender,
            receiver,
            next_request: 0,
            active_request: None,
        });
    }

    fn begin_address_navigation(&mut self, value: &str) -> Option<explorer_model::ExplorerCommand> {
        let scheme = value.to_ascii_lowercase();
        let login = if scheme.starts_with("sftp://") {
            self.sftp_address_login.as_mut()
        } else if scheme.starts_with("ftp://") {
            self.ftp_address_login.as_mut()
        } else if scheme.starts_with("gdrive://")
            || value.eq_ignore_ascii_case(explorer_model::GDRIVE_CONNECT_LOCATION)
        {
            self.gdrive_address_login.as_mut()
        } else {
            return self.state.begin_address_submission(value);
        };
        let Some(login) = login else {
            return self.state.begin_address_submission(value);
        };
        login.next_request = login.next_request.wrapping_add(1);
        let request = login.next_request;
        login.active_request = Some(request);
        let observer = Arc::clone(&login.observer);
        let sender = login.sender.clone();
        let input = value.to_owned();
        // CredUIPromptForCredentialsW runs a modal Windows message loop. Running
        // it inline from a GPUI action re-enters GPUI while AppContext is already
        // mutably borrowed, causing a non-unwinding RefCell panic. Keep the whole
        // blocking login/authentication flow off the UI thread and integrate its
        // result from the normal service pump.
        std::thread::spawn(move || {
            let result = observer(&input);
            let _ = sender.send((request, result));
        });
        None
    }

    fn pump_sftp_address_login(&mut self) -> bool {
        let Some(login) = self.sftp_address_login.as_mut() else {
            return false;
        };
        let mut latest = None;
        while let Ok(result) = login.receiver.try_recv() {
            latest = Some(result);
        }
        let Some((request, result)) = latest else {
            return false;
        };
        if login.active_request != Some(request) {
            return false;
        }
        login.active_request = None;
        match result {
            Ok(Some(location)) => {
                if let Some(command) = self.state.begin_active_navigation(location, false) {
                    self.submit_command(command);
                }
            }
            Ok(None) => {}
            Err(error) => self.state.fail_address_submission(error),
        }
        true
    }

    fn pump_ftp_address_login(&mut self) -> bool {
        let Some(login) = self.ftp_address_login.as_mut() else {
            return false;
        };
        let mut latest = None;
        while let Ok(result) = login.receiver.try_recv() {
            latest = Some(result);
        }
        let Some((request, result)) = latest else {
            return false;
        };
        if login.active_request != Some(request) {
            return false;
        }
        login.active_request = None;
        match result {
            Ok(Some(location)) => {
                if let Some(command) = self.state.begin_active_navigation(location, false) {
                    self.submit_command(command);
                }
            }
            Ok(None) => {}
            Err(error) => self.state.fail_address_submission(error),
        }
        true
    }

    fn pump_gdrive_address_login(&mut self) -> bool {
        let Some(login) = self.gdrive_address_login.as_mut() else {
            return false;
        };
        let mut latest = None;
        while let Ok(result) = login.receiver.try_recv() {
            latest = Some(result);
        }
        let Some((request, result)) = latest else {
            return false;
        };
        if login.active_request != Some(request) {
            return false;
        }
        login.active_request = None;
        match result {
            Ok(Some(location)) => {
                if let Some(command) = self.state.begin_active_navigation(location, false) {
                    self.submit_command(command);
                }
            }
            Ok(None) => {}
            Err(error) => self.state.fail_address_submission(error),
        }
        true
    }

    pub fn attach_network_login_observer(&mut self, observer: NetworkLoginObserver) {
        let (sender, receiver) = std::sync::mpsc::channel();
        self.network_login = Some(NetworkLoginState {
            observer,
            sender,
            receiver,
            next_request: 0,
            active_request: None,
            active_remote: None,
            pending_retry: None,
        });
    }

    /// Starts one off-thread credential prompt for a failed UNC target, deduplicating concurrent
    /// prompts for the same host so one node click cannot open several dialogs.
    fn begin_network_login(&mut self, request: state::NetworkLoginRequest) -> bool {
        let mut args = explorer_i18n::FluentArgs::new();
        args.set("host", request.host.clone());
        let message = self.catalog().t_args("ftp-sign-in", &args);
        let Some(login) = self.network_login.as_mut() else {
            return false;
        };
        if login.active_request.is_some() || login.active_remote.as_deref() == Some(&request.remote)
        {
            return false;
        }
        login.next_request = login.next_request.wrapping_add(1);
        let id = login.next_request;
        login.active_request = Some(id);
        login.active_remote = Some(request.remote.clone());
        login.pending_retry = Some(request.retry);
        let observer = Arc::clone(&login.observer);
        let sender = login.sender.clone();
        let input = NetworkLoginInput {
            host: request.host,
            remote: request.remote,
            message,
        };
        std::thread::spawn(move || {
            let result = observer(input);
            let _ = sender.send((id, result));
        });
        true
    }

    fn pump_network_login(&mut self) -> bool {
        let Some(login) = self.network_login.as_mut() else {
            return false;
        };
        let mut latest = None;
        while let Ok(result) = login.receiver.try_recv() {
            latest = Some(result);
        }
        let Some((request, result)) = latest else {
            return false;
        };
        if login.active_request != Some(request) {
            return false;
        }
        login.active_request = None;
        login.active_remote = None;
        let retry = login.pending_retry.take();
        if let Err(error) = &result {
            self.state.fail_address_submission(error.clone());
        }
        if matches!(result, Ok(true))
            && let Some(retry) = retry
        {
            match retry {
                state::NetworkLoginRetry::NavigationNode(location) => {
                    if let Some(command) = self.state.retry_navigation_node(location) {
                        self.submit_command(command);
                    }
                }
                state::NetworkLoginRetry::ActiveLocation(location) => {
                    if let Some(command) = self.state.begin_active_navigation(location, false) {
                        self.submit_command(command);
                    }
                }
            }
        }
        true
    }

    pub fn attach_folder_options_window_observer(&mut self, observer: FolderOptionsWindowObserver) {
        self.folder_options_window_observer = Some(observer);
    }

    pub fn attach_search_engine_probe(
        &mut self,
        probe: std::rc::Rc<
            dyn Fn(&explorer_model::LocationDescriptor) -> explorer_model::SearchEngineAvailability,
        >,
    ) {
        self.search_engine_probe = Some(probe);
        self.refresh_search_engine_availability();
    }

    fn refresh_search_engine_availability(&mut self) {
        let Some(location) = self
            .state
            .tabs()
            .active_tab()
            .history
            .current()
            .map(|entry| entry.location.clone())
        else {
            self.state.set_search_engine_availability(
                explorer_model::SearchEngineAvailability::all_unavailable(),
            );
            return;
        };
        let availability = if let Some(probe) = &self.search_engine_probe {
            probe(&location)
        } else {
            self.state.search_engine_availability_for_current_location()
        };
        self.state.set_search_engine_availability(availability);
    }

    /// Installs the app-owned multi-window publisher for Folder Options Apply/OK.
    pub fn attach_folder_options_applied_observer(
        &mut self,
        observer: FolderOptionsAppliedObserver,
    ) {
        self.folder_options_applied_observer = Some(observer);
    }

    /// Adopts an application-wide Folder Options publication (settings, locale, extensions).
    pub fn adopt_applied_folder_options(
        &mut self,
        applied: state::FolderOptionsAppliedSnapshotV1,
        revision: u64,
    ) {
        self.state.adopt_applied_folder_options(applied, revision);
        synchronize_theme(&mut self.tokens, &self.state);
    }

    pub fn attach_transfer_window_observer(&mut self, observer: TransferWindowObserver) {
        self.transfer_window_observer = Some(observer);
    }

    pub fn transfer_window_snapshot(&self) -> transfer_center_window::TransferWindowSnapshotV1 {
        let records = self
            .state
            .operation_center()
            .records_newest_first()
            .cloned()
            .collect::<Vec<_>>();
        let cancelling_ids = records
            .iter()
            .filter(|record| self.state.operation_is_cancelling(record.id))
            .map(|record| record.id)
            .collect();
        transfer_center_window::TransferWindowSnapshotV1 {
            tokens: self.tokens,
            records,
            cancelling_ids,
        }
    }

    pub fn dispatch_transfer_window_action(
        &mut self,
        action: ExplorerAction,
        source: ActionSource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.handle_action(action, source, window, cx);
    }

    pub fn attach_bookmark_editor_window_observer(
        &mut self,
        observer: BookmarkEditorWindowObserver,
    ) {
        self.bookmark_editor_window_observer = Some(observer);
    }

    pub fn attach_bookmark_manager_window_observer(
        &mut self,
        observer: BookmarkManagerWindowObserver,
    ) {
        self.bookmark_manager_window_observer = Some(observer);
    }

    pub fn attach_bookmark_action_window_observer(
        &mut self,
        observer: BookmarkActionWindowObserver,
    ) {
        self.bookmark_action_window_observer = Some(observer);
    }

    pub fn attach_bookmark_delete_window_observer(
        &mut self,
        observer: BookmarkDeleteWindowObserver,
    ) {
        self.bookmark_delete_window_observer = Some(observer);
    }

    pub fn attach_bookmark_folder_delete_window_observer(
        &mut self,
        observer: BookmarkFolderDeleteWindowObserver,
    ) {
        self.bookmark_folder_delete_window_observer = Some(observer);
    }

    pub fn dispatch_bookmark_folder_delete_window_action(
        &mut self,
        action: ExplorerAction,
        source: ActionSource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.handle_action(action, source, window, cx);
    }

    pub fn attach_bookmark_folder_editor_window_observer(
        &mut self,
        observer: BookmarkFolderEditorWindowObserver,
    ) {
        self.bookmark_folder_editor_window_observer = Some(observer);
    }

    pub fn attach_remote_properties_window_observer(
        &mut self,
        observer: RemotePropertiesWindowObserver,
    ) {
        self.remote_properties_window_observer = Some(observer);
    }

    pub fn attach_remote_symlink_window_observer(&mut self, observer: RemoteSymlinkWindowObserver) {
        self.remote_symlink_window_observer = Some(observer);
    }

    pub fn attach_details_column_menu_popup_observer(
        &mut self,
        observer: DetailsColumnMenuPopupObserver,
    ) {
        self.details_column_menu_popup_observer = Some(observer);
    }

    pub fn attach_remote_runtime_executors(
        &mut self,
        symlink_executor: RemoteSymlinkExecutor,
        metadata_executor: RemoteMetadataExecutor,
    ) {
        let (sender, receiver) = std::sync::mpsc::channel();
        self.remote_runtime = Some(RemoteRuntimeState {
            symlink_executor,
            metadata_executor,
            sender,
            receiver,
            next_request: 0,
            next_session: 0,
            active_symlink: None,
            active_metadata: None,
        });
    }

    pub fn open_remote_symlink_editor(&mut self, cx: &mut Context<Self>) -> bool {
        let tab = self.state.tabs().active_tab();
        let Some(parent) = tab.history.current().map(|entry| entry.location.clone()) else {
            return false;
        };
        if !is_adb_or_sftp_location(&parent) {
            return false;
        }
        let default_name = self.catalog().t("dialog-new-shortcut-default");
        let Some(runtime) = self.remote_runtime.as_mut() else {
            return false;
        };
        if let Some(active) = runtime.active_symlink.take() {
            active.cancellation.cancel();
        }
        runtime.next_session = runtime.next_session.wrapping_add(1).max(1);
        let session_id = runtime.next_session;
        self.remote_symlink_window_observer
            .clone()
            .is_some_and(|observer| {
                observer(
                    remote_symlink_window::RemoteSymlinkWindowUpdateV1::Open(
                        remote_symlink_window::RemoteSymlinkWindowSnapshotV1 {
                            session_id,
                            parent,
                            name: default_name,
                            target: String::new(),
                        },
                    ),
                    cx,
                )
            })
    }

    pub fn submit_remote_symlink_from_window(
        &mut self,
        session_id: u64,
        parent: explorer_model::LocationDescriptor,
        name: String,
        target: String,
    ) -> Result<(), String> {
        remote_symlink_window::validate_remote_symlink_input(&name, &target)
            .map_err(|key| self.catalog().t(key))?;
        self.submit_remote_symlink_request(session_id, parent, name, target)
    }

    fn submit_remote_symlink_request(
        &mut self,
        session_id: u64,
        parent: explorer_model::LocationDescriptor,
        name: String,
        target: String,
    ) -> Result<(), String> {
        let tab = self.state.tabs().active_tab();
        if tab
            .history
            .current()
            .is_none_or(|entry| entry.location != parent)
        {
            return Err(self.catalog().t("dialog-folder-changed"));
        }
        let unavailable = self.catalog().t("dialog-remote-unavailable");
        let in_progress = self.catalog().t("dialog-shortcut-in-progress");
        let runtime = self.remote_runtime.as_mut().ok_or(unavailable)?;
        if runtime.active_symlink.is_some() {
            return Err(in_progress);
        }
        runtime.next_request = runtime.next_request.wrapping_add(1).max(1);
        let request_id = runtime.next_request;
        let cancellation = explorer_model::CancellationToken::new();
        runtime.active_symlink = Some(ActiveRemoteRuntimeRequest {
            request_id,
            session_id,
            tab_id: tab.id,
            generation: tab.generation,
            location: parent.clone(),
            cancellation: cancellation.clone(),
        });
        let executor = Arc::clone(&runtime.symlink_executor);
        let sender = runtime.sender.clone();
        std::thread::spawn(move || {
            let result = executor(parent, name, target, cancellation);
            let _ = sender.send(RemoteRuntimeResult::Symlink { request_id, result });
        });
        Ok(())
    }

    pub fn create_remote_symlink_to_folder(&mut self, row_index: usize) -> bool {
        let Some((parent, name, target)) = self.state.remote_folder_symlink_request(row_index)
        else {
            return false;
        };
        match self.submit_remote_symlink_request(0, parent, name, target) {
            Ok(()) => true,
            Err(message) => {
                tracing::warn!(%message, "Direct remote folder shortcut request was rejected");
                false
            }
        }
    }

    pub fn cancel_remote_symlink_session(&mut self, session_id: u64) {
        let Some(runtime) = self.remote_runtime.as_mut() else {
            return;
        };
        if runtime
            .active_symlink
            .as_ref()
            .is_some_and(|active| active.session_id == session_id)
            && let Some(active) = runtime.active_symlink.take()
        {
            active.cancellation.cancel();
        }
    }

    pub fn open_remote_background_properties(&mut self) -> bool {
        let tab = self.state.tabs().active_tab();
        let Some(location) = tab.history.current().map(|entry| entry.location.clone()) else {
            return false;
        };
        if !is_adb_or_sftp_location(&location) {
            return false;
        }
        let Some(runtime) = self.remote_runtime.as_mut() else {
            return false;
        };
        if let Some(active) = runtime.active_metadata.take() {
            active.cancellation.cancel();
        }
        runtime.next_request = runtime.next_request.wrapping_add(1).max(1);
        let request_id = runtime.next_request;
        let cancellation = explorer_model::CancellationToken::new();
        runtime.active_metadata = Some(ActiveRemoteRuntimeRequest {
            request_id,
            session_id: 0,
            tab_id: tab.id,
            generation: tab.generation,
            location: location.clone(),
            cancellation: cancellation.clone(),
        });
        let executor = Arc::clone(&runtime.metadata_executor);
        let sender = runtime.sender.clone();
        std::thread::spawn(move || {
            let result = executor(location, cancellation);
            let _ = sender.send(RemoteRuntimeResult::Metadata { request_id, result });
        });
        true
    }

    fn pump_remote_runtime(&mut self, cx: &mut Context<Self>) -> bool {
        let results = self
            .remote_runtime
            .as_ref()
            .map_or_else(Vec::new, |runtime| {
                runtime.receiver.try_iter().collect::<Vec<_>>()
            });
        let mut changed = false;
        for result in results {
            match result {
                RemoteRuntimeResult::Symlink { request_id, result } => {
                    let active = self.remote_runtime.as_mut().and_then(|runtime| {
                        runtime
                            .active_symlink
                            .as_ref()
                            .is_some_and(|active| active.request_id == request_id)
                            .then(|| runtime.active_symlink.take())
                            .flatten()
                    });
                    let Some(active) = active else { continue };
                    if !self.remote_request_is_current(&active) {
                        continue;
                    }
                    match result {
                        Ok(entry) => {
                            self.pending_remote_selection =
                                Some((active.tab_id, active.location.clone(), entry.location));
                            if active.session_id != 0
                                && let Some(observer) = self.remote_symlink_window_observer.clone()
                            {
                                observer(
                                    remote_symlink_window::RemoteSymlinkWindowUpdateV1::Close {
                                        session_id: active.session_id,
                                    },
                                    cx,
                                );
                            }
                            if let Some(command) = self.state.begin_refresh_navigation() {
                                self.submit_command(command);
                            }
                        }
                        Err(message) => {
                            if active.session_id != 0
                                && let Some(observer) = self.remote_symlink_window_observer.clone()
                            {
                                observer(
                                    remote_symlink_window::RemoteSymlinkWindowUpdateV1::Failed {
                                        session_id: active.session_id,
                                        message,
                                    },
                                    cx,
                                );
                            } else {
                                tracing::warn!(%message, "Direct remote folder shortcut creation failed");
                            }
                        }
                    }
                    changed = true;
                }
                RemoteRuntimeResult::Metadata { request_id, result } => {
                    let active = self.remote_runtime.as_mut().and_then(|runtime| {
                        runtime
                            .active_metadata
                            .as_ref()
                            .is_some_and(|active| active.request_id == request_id)
                            .then(|| runtime.active_metadata.take())
                            .flatten()
                    });
                    let Some(active) = active else { continue };
                    if !self.remote_request_is_current(&active) {
                        continue;
                    }
                    match result {
                        Ok(entry) => {
                            if let Some(mode) = entry.metadata.unix_mode
                                && let Some(observer) =
                                    self.remote_properties_window_observer.clone()
                            {
                                observer(
                                    remote_properties_window::RemotePropertiesWindowSnapshotV1 {
                                        entry,
                                        mode,
                                    },
                                    cx,
                                );
                            }
                        }
                        Err(message) => {
                            tracing::warn!(%message, "Remote folder metadata request failed");
                        }
                    }
                    changed = true;
                }
            }
        }
        changed
    }

    fn remote_request_is_current(&self, active: &ActiveRemoteRuntimeRequest) -> bool {
        let tab = self.state.tabs().active_tab();
        tab.id == active.tab_id
            && tab.generation == active.generation
            && tab
                .history
                .current()
                .is_some_and(|entry| entry.location == active.location)
    }

    fn apply_pending_remote_selection(&mut self) -> bool {
        let Some((tab_id, parent, child)) = self.pending_remote_selection.clone() else {
            return false;
        };
        let tab = self.state.tabs().active_tab();
        if tab.id != tab_id
            || tab
                .history
                .current()
                .is_none_or(|entry| entry.location != parent)
        {
            self.pending_remote_selection = None;
            return false;
        }
        if self.state.select_location(&child) {
            self.pending_remote_selection = None;
            return true;
        }
        false
    }

    fn present_remote_properties_window(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(properties) = self.state.remote_properties().cloned() else {
            return false;
        };
        let snapshot = remote_properties_window::RemotePropertiesWindowSnapshotV1 {
            entry: properties.entry,
            mode: properties.mode,
        };
        let opened = self
            .remote_properties_window_observer
            .clone()
            .is_some_and(|observer| observer(snapshot, cx));
        self.state.close_remote_properties();
        opened
    }

    pub fn apply_remote_properties_from_window(
        &mut self,
        entry: explorer_model::FileEntry,
        mode: u32,
    ) {
        if mode & !0o7777 != 0 {
            return;
        }
        self.execute_file_operation(explorer_model::FileOperationRequest {
            kind: explorer_model::FileOperationKind::SetUnixMode {
                item: explorer_model::ItemDescriptor {
                    id: entry.id,
                    location: entry.location,
                },
                mode,
            },
            flags: explorer_model::FileOperationFlags {
                allow_undo: false,
                ..Default::default()
            },
        });
    }

    pub fn bookmark_folder_editor_window_snapshot(
        &self,
    ) -> Option<bookmark_folder_editor_window::BookmarkFolderEditorWindowSnapshotV1> {
        self.state.bookmark_folder_editor()?;
        Some(
            bookmark_folder_editor_window::BookmarkFolderEditorWindowSnapshotV1 {
                state: self.state.clone(),
            },
        )
    }

    pub fn dispatch_bookmark_folder_editor_action(
        &mut self,
        action: ExplorerAction,
        source: ActionSource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.handle_action(action, source, window, cx);
    }

    pub fn bookmark_exists(&self, id: explorer_model::BookmarkId) -> bool {
        self.state
            .bookmarks()
            .entries()
            .iter()
            .any(|bookmark| bookmark.id == id)
    }

    pub fn present_bookmark_delete_window(
        &mut self,
        id: explorer_model::BookmarkId,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(bookmark) = self
            .state
            .bookmarks()
            .entries()
            .iter()
            .find(|bookmark| bookmark.id == id)
            .cloned()
        else {
            self.state
                .set_bookmark_notice(self.catalog().t("status-bookmark-unavailable"));
            return false;
        };
        let opened = self
            .bookmark_delete_window_observer
            .clone()
            .is_some_and(|observer| {
                observer(
                    bookmark_delete_window::BookmarkDeleteWindowSnapshotV1 { bookmark },
                    cx,
                )
            });
        if !opened {
            self.state
                .set_bookmark_notice(self.catalog().t("status-bookmark-delete-window-failed"));
        }
        opened
    }

    pub fn dispatch_bookmark_action_window_action(
        &mut self,
        action: ExplorerAction,
        source: ActionSource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.handle_action(action, source, window, cx);
    }

    pub fn bookmark_manager_window_snapshot(
        &self,
    ) -> bookmark_manager_window::BookmarkManagerWindowSnapshotV1 {
        bookmark_manager_window::BookmarkManagerWindowSnapshotV1 {
            state: self.state.clone(),
        }
    }

    pub fn dispatch_bookmark_manager_action(
        &mut self,
        action: ExplorerAction,
        source: ActionSource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.handle_action(action, source, window, cx);
    }

    pub fn bookmark_editor_window_snapshot(
        &self,
    ) -> Option<bookmark_editor_window::BookmarkEditorWindowSnapshotV1> {
        let editor = self.state.bookmark_editor()?;
        Some(bookmark_editor_window::BookmarkEditorWindowSnapshotV1 {
            state: self.state.clone(),
            anchor: self.bookmark_editor_anchor,
            multiline_payload: matches!(
                editor.target,
                explorer_model::BookmarkTarget::LuaScript { .. }
            ),
        })
    }

    pub fn update_bookmark_editor_name_from_window(&mut self, value: String) {
        self.state.update_bookmark_editor_name(value);
    }

    pub fn update_bookmark_editor_payload_from_window(&mut self, value: String) {
        self.state.update_bookmark_editor_payload(value);
    }

    pub fn update_bookmark_editor_tags_from_window(&mut self, value: String) {
        self.state.update_bookmark_editor_tags(value);
    }

    pub fn clear_bookmark_editor_anchor(&mut self) {
        self.bookmark_editor_anchor = None;
    }

    /// Unmounts and ejects a Linux mount off the UI thread, then reports the outcome.
    #[cfg(target_os = "linux")]
    fn eject_navigation_mount(
        location: &explorer_model::LocationDescriptor,
        cx: &mut Context<Self>,
    ) {
        let Some(mount_point) = location.path().map(std::path::Path::to_path_buf) else {
            return;
        };
        let label = mount_point.file_name().map_or_else(
            || mount_point.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        );
        let ejected = cx.background_executor().spawn(async move {
            let mountinfo = std::fs::read_to_string("/proc/self/mountinfo")
                .map_err(|error| error.to_string())?;
            let infos = explorer_linux_system::mounts::parse_mountinfo(&mountinfo);
            let info = infos
                .iter()
                .rev()
                .find(|info| info.mount_point == mount_point)
                .ok_or_else(|| "mount is no longer present".to_owned())?;
            let target = explorer_linux_system::udisks::UnmountTarget {
                mount_point: info.mount_point.clone(),
                device: info
                    .source
                    .starts_with("/dev/")
                    .then(|| std::path::PathBuf::from(&info.source)),
                fs_type: info.fs_type.clone(),
            };
            explorer_linux_system::udisks::unmount(
                &target,
                explorer_linux_system::udisks::UnmountAction::Eject,
            )
        });
        cx.spawn(async move |this, cx| {
            let outcome = ejected.await;
            let _ = this.update(cx, |this, cx| {
                let mut args = explorer_i18n::FluentArgs::new();
                args.set("name", label);
                match outcome {
                    Ok(method) => {
                        tracing::info!(?method, "navigation mount ejected");
                        this.state.set_paste_notice(
                            this.catalog().t_args("status-mount-ejected", &args),
                            false,
                        );
                    }
                    Err(error) => {
                        tracing::warn!(%error, "navigation mount eject failed");
                        args.set("reason", error);
                        this.state.set_paste_notice(
                            this.catalog().t_args("status-mount-eject-failed", &args),
                            true,
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn import_bookmarks_from_path(
        &mut self,
        path: std::path::PathBuf,
        success_key: &'static str,
        cx: &mut Context<Self>,
    ) {
        // The picked file may be large or on a network volume; parse it off the UI thread.
        let job = self.bookmark_jobs.start();
        let loaded = cx.background_executor().spawn(async move {
            std::fs::read_to_string(path)
                .ok()
                .and_then(|text| load_bookmarks_from_text(&text))
        });
        cx.spawn(async move |this, cx| {
            let loaded = loaded.await;
            drop(job);
            let _ = this.update(cx, |this, cx| {
                match loaded {
                    Some(bookmarks) => {
                        this.state.push_bookmark_undo();
                        this.state.configure_bookmarks(bookmarks);
                        if this.notify_durable_state() {
                            this.state
                                .set_bookmark_notice(this.catalog().t(success_key));
                        } else {
                            this.state.set_bookmark_notice(
                                this.catalog().t("status-bookmark-import-invalid"),
                            );
                        }
                    }
                    None => this
                        .state
                        .set_bookmark_notice(this.catalog().t("status-bookmark-import-invalid")),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn update_bookmark_from_manager(
        &mut self,
        id: explorer_model::BookmarkId,
        name: String,
        payload: String,
    ) {
        self.state.begin_bookmark_editor(Some(id));
        self.state.update_bookmark_editor_name(name);
        self.state.update_bookmark_editor_payload(payload);
        let draft = self.state.bookmark_editor().cloned();
        if let Some(mutation) = self.state.commit_bookmark_editor() {
            if self.notify_durable_state() {
                self.submit_bookmark_icon_loads(true);
                self.state
                    .set_bookmark_notice(self.catalog().t("status-bookmark-renamed"));
            } else {
                self.state.rollback_bookmark(mutation);
                if let Some(draft) = draft {
                    self.state.restore_bookmark_editor(draft);
                }
                self.state
                    .set_bookmark_notice(self.catalog().t("status-bookmark-rename-failed"));
            }
        }
    }

    pub fn update_bookmark_folder_editor_name_from_window(&mut self, value: String) {
        self.state.update_bookmark_folder_editor_name(value);
    }

    pub fn dispatch_bookmark_editor_action(
        &mut self,
        action: ExplorerAction,
        source: ActionSource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.handle_action(action, source, window, cx);
    }

    /// Applies one action from the dedicated Folder Options native window
    /// through the normal reducer, persistence, and extension reconciliation path.
    pub fn dispatch_folder_options_action(
        &mut self,
        action: ExplorerAction,
        source: ActionSource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.handle_action(action, source, window, cx);
        self.state
            .folder_options()
            .is_none_or(|draft| draft.apply_error.is_none())
    }

    fn publish_applied_folder_options_to_live_windows(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some((applied, revision)) = self.state.last_applied_folder_options().cloned() else {
            return;
        };
        let source_id = window.window_handle().window_id();
        if let Some(observer) = self.folder_options_applied_observer.clone() {
            observer(applied, revision, source_id, cx);
            return;
        }
        adopt_applied_folder_options_on_live_explorer_roots(cx, applied, revision, source_id);
    }

    /// Connects the application-owned folder-size provider to the Details UI.
    /// The provider is deliberately narrow: it receives filesystem container
    /// paths and returns copied exact-byte values, never Shell/extension-host
    /// objects.
    pub fn attach_visual_column_runtime(
        &mut self,
        runtime: folder_size_column::VisualColumnRuntimeHandleV1,
    ) {
        let mut config = runtime.config();
        if !folder_size_column::is_supported_folder_size_descriptor(&config.descriptor)
            || !self
                .state
                .install_visual_column_descriptor(config.descriptor.clone())
        {
            tracing::warn!("rejected unsupported visual-column runtime configuration");
            return;
        }
        runtime.configure_cache_budgets(self.state.view_settings().cache_budgets);
        self.visual_column_runtime = Some(runtime);
        self.visual_column_descriptor_enabled = true;
        if let Some(display) = self.folder_size_display_override {
            config.folder_size_display = display;
        }
        self.folder_size_visuals = Some(folder_size_column::FolderSizeColumnVisuals::new(config));
        self.folder_size_requested.clear();
        self.folder_size_context = None;
        self.folder_size_location = None;
    }

    /// Connects the application-owned MFT aggregate worker without exposing
    /// the optional Folder Size extension column.
    pub fn attach_directory_facts_runtime(
        &mut self,
        runtime: folder_size_column::VisualColumnRuntimeHandleV1,
    ) {
        runtime.configure_cache_budgets(self.state.view_settings().cache_budgets);
        self.visual_column_runtime = Some(runtime);
        self.visual_column_descriptor_enabled = false;
        self.folder_size_visuals = Some(folder_size_column::FolderSizeColumnVisuals::new(
            folder_size_column::VisualColumnConfigV1::default(),
        ));
        self.folder_size_requested.clear();
        self.folder_size_context = None;
        self.folder_size_location = None;
    }

    /// Connects the one Rust tokei batch-column example to production Details.
    pub fn attach_code_lines_runtime(
        &mut self,
        runtime: code_lines_column::CodeLinesRuntimeHandleV1,
    ) {
        let mut config = runtime.config();
        if !code_lines_column::is_supported_code_lines_descriptor(&config.descriptor)
            || !self
                .state
                .install_code_lines_column_descriptor(config.descriptor.clone())
        {
            tracing::warn!("rejected unsupported Code lines runtime configuration");
            return;
        }
        if let Some(display) = self.code_lines_display_override {
            config.display = display;
        }
        let column_id = config.descriptor.id.clone();
        if let Some(index) = self
            .code_lines_visuals
            .iter()
            .position(|visuals| visuals.config.descriptor.id == column_id)
        {
            self.code_lines_runtimes[index] = runtime;
            self.code_lines_visuals[index] = code_lines_column::CodeLinesColumnVisuals::new(config);
            self.code_lines_requested
                .retain(|(requested_column, _, _, _)| requested_column != &column_id);
            return;
        }
        self.code_lines_runtimes.push(runtime);
        self.code_lines_visuals
            .push(code_lines_column::CodeLinesColumnVisuals::new(config));
    }

    /// Connects the application-owned Size Map adapter. A malformed or
    /// unsupported configuration remains dormant and the built-in Details
    /// fallback continues to render.
    pub fn attach_size_map_runtime(&mut self, runtime: size_map_view::SizeMapRuntimeHandleV1) {
        let config = runtime.config();
        if !size_map_view::is_supported_size_map_config(&config) {
            tracing::warn!("rejected unsupported Size Map runtime configuration");
            return;
        }
        self.size_map_runtime = Some(runtime);
        self.size_map_visuals = Some(size_map_view::SizeMapVisualsV1::default());
        self.size_map_visual_context = None;
        self.size_map_requested.clear();
    }

    fn size_map_is_active(&self) -> bool {
        let Some(runtime) = self.size_map_runtime.as_ref() else {
            return false;
        };
        let config = runtime.config();
        size_map_view::is_supported_size_map_config(&config)
            && self
                .state
                .view_settings()
                .effective_extension_view_id(|id| id == config.view_id)
                .is_some()
    }

    /// Ends the transient session for the single Size Map view. The stable
    /// directory generation is not enough on its own: returning to the same
    /// tab after another tab or built-in view must submit a fresh request ID so
    /// the app runtime cancels (and the UI rejects) the earlier work.
    fn invalidate_size_map_session(&mut self) {
        if let Some(context) = self.size_map_visual_context.as_ref()
            && let Some(runtime) = self.size_map_runtime.as_ref()
        {
            runtime.cancel_measure_context(context);
        }
        self.size_map_visual_context = None;
        self.size_map_requested.clear();
        if let Some(visuals) = self.size_map_visuals.as_mut() {
            visuals.values.clear();
            visuals.tree_nodes.clear();
        }
    }

    fn invalidate_size_map_after_action(&mut self, action: &ExplorerAction) {
        if matches!(
            action,
            ExplorerAction::NewTab
                | ExplorerAction::ReopenClosed
                | ExplorerAction::CloseActiveTab
                | ExplorerAction::CloseTab { .. }
                | ExplorerAction::ActivateTab { .. }
                | ExplorerAction::NextTab
                | ExplorerAction::PreviousTab
                | ExplorerAction::SetViewMode(_)
                | ExplorerAction::SetExtensionView { .. }
        ) {
            self.invalidate_size_map_session();
        }
    }

    fn size_map_result_is_current(
        result: &size_map_view::SizeMapMeasureResultV1,
        context: &explorer_model::RequestContext,
    ) -> bool {
        result.context == *context
    }

    fn submit_size_map_requests(&mut self) {
        if !self.size_map_is_active() {
            return;
        }
        let Some(runtime) = self.size_map_runtime.clone() else {
            return;
        };
        let (tab_id, generation, entries) = {
            let tab = self.state.tabs().active_tab();
            let Some(snapshot) = tab.visible_snapshot() else {
                return;
            };
            (tab.id, tab.generation, snapshot.shared_entries())
        };
        let context_is_current = self
            .size_map_visual_context
            .as_ref()
            .is_some_and(|context| context.tab_id == tab_id && context.generation == generation);
        if !context_is_current {
            self.invalidate_size_map_session();
            self.size_map_visual_context =
                Some(explorer_model::RequestContext::new(tab_id, generation));
        }
        let Some(context) = self.size_map_visual_context.clone() else {
            tracing::error!("Size Map context missing after initialization");
            return;
        };
        let requests = entries
            .iter()
            .filter_map(|entry| match &entry.location {
                explorer_model::LocationDescriptor::FileSystem(path)
                    if (entry.is_container || entry.metadata.size_bytes.is_none())
                        && self.size_map_requested.insert((
                            tab_id,
                            generation,
                            entry.id.clone(),
                        )) =>
                {
                    Some(size_map_view::SizeMapMeasureRequestV1 {
                        context: context.clone(),
                        item_id: entry.id.clone(),
                        path: path.clone(),
                    })
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        if !requests.is_empty() {
            runtime.submit_measure_requests(requests);
        }
    }

    fn pump_size_map_runtime(&mut self) -> bool {
        let Some(runtime) = self.size_map_runtime.clone() else {
            return false;
        };
        let render_ready = runtime.drain_render_results();
        if !size_map_view::is_supported_size_map_config(&runtime.config()) {
            return false;
        }
        let results = runtime.drain_measure_results();
        if !self.size_map_is_active() {
            // Result delivery is intentionally consumed while Details (or a
            // different tab view) is active. A later Size Map activation gets
            // a fresh request ID, so no hidden result can become visible.
            let had_session = self.size_map_visual_context.is_some()
                || self
                    .size_map_visuals
                    .as_ref()
                    .is_some_and(|visuals| !visuals.values.is_empty())
                || !self.size_map_requested.is_empty();
            self.invalidate_size_map_session();
            return render_ready || had_session || !results.is_empty();
        }
        let active_tab = self.state.tabs().active_tab();
        let context = self
            .size_map_visual_context
            .as_ref()
            .filter(|context| {
                context.tab_id == active_tab.id && context.generation == active_tab.generation
            })
            .cloned();
        let Some(context) = context else {
            // Rendering submits the fresh session first. Until then, discard
            // completions from the previous tab/view context instead of
            // recreating that context from the pump.
            self.invalidate_size_map_session();
            return render_ready || !results.is_empty();
        };
        let visible_ids = active_tab
            .visible_snapshot()
            .map(|snapshot| {
                snapshot
                    .entries()
                    .iter()
                    .map(|entry| entry.id.clone())
                    .collect::<HashSet<_>>()
            })
            .unwrap_or_default();
        let visuals = self.size_map_visuals.get_or_insert_with(Default::default);
        let previous_count = visuals.values.len();
        visuals.values.retain(|id, _| visible_ids.contains(id));
        let previous_tree_count = visuals.tree_nodes.len();
        visuals
            .tree_nodes
            .retain(|_, node| visible_ids.contains(&node.root_item_id));
        let mut changed = render_ready
            || visuals.values.len() != previous_count
            || visuals.tree_nodes.len() != previous_tree_count;
        for result in results
            .into_iter()
            .filter(|result| Self::size_map_result_is_current(result, &context))
        {
            for node in result.tree_nodes {
                let node_id = node.item_id.clone();
                if visuals.tree_nodes.insert(node_id, node.clone()) != Some(node) {
                    changed = true;
                }
            }
            let value = size_map_view::SizeMapMeasuredValueV1 {
                exact_bytes: result.exact_bytes,
                partial: result.partial,
                error: result.error,
            };
            if visuals.values.insert(result.item_id, value.clone()) != Some(value) {
                changed = true;
            }
        }
        changed
    }

    fn submit_folder_size_requests(&mut self) {
        let Some(runtime) = self.visual_column_runtime.clone() else {
            return;
        };
        let (tab_id, generation, entries, location) = {
            let tab = self.state.tabs().active_tab();
            let Some(snapshot) = tab.visible_snapshot() else {
                return;
            };
            (
                tab.id,
                tab.generation,
                snapshot.shared_entries(),
                tab.history.current().map(|entry| entry.location.clone()),
            )
        };
        let context_is_current = self
            .folder_size_context
            .as_ref()
            .is_some_and(|context| context.tab_id == tab_id && context.generation == generation);
        if !context_is_current {
            let same_directory = match (self.folder_size_location.as_ref(), location.as_ref()) {
                (Some(previous), Some(current)) => {
                    folder_size_column::directory_identity_key(previous)
                        == folder_size_column::directory_identity_key(current)
                }
                (None, None) => true,
                _ => false,
            };
            if same_directory {
                self.folder_size_requested = self
                    .folder_size_requested
                    .drain()
                    .map(
                        |(
                            requested_tab,
                            requested_generation,
                            item_id,
                            require_directory_facts,
                        )| {
                            if requested_tab == tab_id {
                                (requested_tab, generation, item_id, require_directory_facts)
                            } else {
                                (
                                    requested_tab,
                                    requested_generation,
                                    item_id,
                                    require_directory_facts,
                                )
                            }
                        },
                    )
                    .collect();
            } else {
                self.cancel_active_folder_size_context();
            }
            self.folder_size_context =
                Some(explorer_model::RequestContext::new(tab_id, generation));
        }
        // A cached listing is drawn before its location resolves, so the location can change
        // within one generation. The service pump always uses the current one; keeping an older
        // one here would make the two switch it back and forth and repaint on every tick.
        self.folder_size_location = location;
        let Some(request_context) = self.folder_size_context.clone() else {
            tracing::error!("folder-size context missing after initialization");
            return;
        };
        let require_directory_facts =
            DirectoryFactsDemandV1::from_settings(&self.state.view_settings()).any();
        runtime.set_directory_facts_active(require_directory_facts);
        if !self.visual_column_descriptor_enabled
            && !require_directory_facts
            && !self.size_map_is_active()
        {
            return;
        }
        let deleting_items = self.state.deleting_items();
        let mut scan_key = FolderSizeScanKeyV1 {
            tab_id,
            generation,
            require_directory_facts,
            descriptor_enabled: self.visual_column_descriptor_enabled,
            has_visuals: self.folder_size_visuals.is_some(),
            deleting_items,
            requested: self.folder_size_requested.len(),
        };
        let Some((start, mark)) =
            self.state
                .tabs()
                .active_tab()
                .visible_snapshot()
                .map(|snapshot| {
                    (
                        self.folder_size_scan.resume(&scan_key, snapshot),
                        snapshot.append_mark(),
                    )
                })
        else {
            return;
        };
        let new_entries = &entries[start.min(entries.len())..];
        if let Some(visuals) = self.folder_size_visuals.as_mut() {
            visuals.begin_context(&request_context);
            visuals.activate_location(self.folder_size_location.as_ref());
            visuals.hydrate_items(
                new_entries
                    .iter()
                    .filter(|entry| entry.is_container)
                    .map(|entry| entry.id.clone()),
            );
        }
        let deleting_items = &scan_key.deleting_items;
        let visuals = self.folder_size_visuals.as_ref();
        let requests = new_entries
            .iter()
            .filter(|entry| {
                !state::deletion_contains_item(deleting_items, &entry.id, &entry.location)
            })
            .filter(|entry| {
                entry.is_container
                    && (require_directory_facts
                        || folder_size_column::applies_to_shell_entry(
                            entry.is_container,
                            entry.metadata.size_bytes,
                        ))
            })
            .filter(|entry| {
                visuals.is_none_or(|visuals| {
                    !visuals.has_value_for_context(&request_context, &entry.id)
                        || (require_directory_facts
                            && visuals.directory_facts_for(&entry.id).is_none())
                })
            })
            .filter_map(|entry| match &entry.location {
                explorer_model::LocationDescriptor::FileSystem(path)
                    if self.folder_size_requested.insert((
                        tab_id,
                        generation,
                        entry.id.clone(),
                        require_directory_facts,
                    )) =>
                {
                    Some(folder_size_column::FolderSizeRequestV1 {
                        context: request_context.clone(),
                        item_id: entry.id.clone(),
                        path: path.clone(),
                        mft_cache_memory_mb: self.state.view_settings().mft_folder_cache_memory_mb,
                        require_directory_facts,
                    })
                }
                explorer_model::LocationDescriptor::FileSystem(_) => None,
                _ => None,
            })
            .collect::<Vec<_>>();
        scan_key.requested = self.folder_size_requested.len();
        self.folder_size_scan.record(scan_key, mark);
        if !requests.is_empty() {
            runtime.submit_folder_size_requests(requests);
        }
    }

    fn cancel_active_folder_size_context(&mut self) {
        if let Some(visuals) = self.folder_size_visuals.as_mut() {
            visuals.store_current_directory();
        }
        let Some(context) = self.folder_size_context.take() else {
            return;
        };
        if let Some(runtime) = self.visual_column_runtime.as_ref() {
            runtime.cancel_folder_size_context(&context);
        }
        self.folder_size_requested
            .retain(|(tab_id, generation, _, _)| {
                *tab_id != context.tab_id || *generation != context.generation
            });
        self.folder_size_location = None;
    }

    fn invalidate_background_columns_for_user_refresh(&mut self) {
        self.cancel_active_folder_size_context();
        self.folder_size_requested.clear();
        if let Some(visuals) = self.folder_size_visuals.as_mut() {
            visuals.clear_values();
        }
        self.cancel_active_code_lines_context();
        for visuals in &mut self.code_lines_visuals {
            visuals.clear_directory_cache();
            visuals.values.clear();
            visuals.errors.clear();
            visuals.admissions.clear();
            visuals.context = None;
        }
        self.code_lines_location = None;
    }

    fn cancel_active_code_lines_context(&mut self) {
        for (runtime, visuals) in self
            .code_lines_runtimes
            .iter()
            .zip(&self.code_lines_visuals)
        {
            if let Some(context) = visuals.context.as_ref() {
                runtime.cancel_code_lines_context(context);
            }
        }
        self.code_lines_requested.clear();
        self.code_lines_location = None;
    }

    fn pump_visual_column_runtime(&mut self) -> bool {
        let Some(runtime) = self.visual_column_runtime.as_mut() else {
            return false;
        };
        let render_ready = runtime.drain_render_results();
        let mut config = runtime.config();
        let results = runtime.drain_folder_size_results();
        if let Some(display) = self.folder_size_display_override {
            config.folder_size_display = display;
        }
        if !folder_size_column::is_supported_folder_size_descriptor(&config.descriptor) {
            return false;
        }
        let descriptor_changed = self
            .folder_size_visuals
            .as_ref()
            .is_none_or(|visuals| visuals.config.descriptor != config.descriptor);
        let mut changed = render_ready;
        if self.visual_column_descriptor_enabled
            && descriptor_changed
            && self
                .state
                .install_visual_column_descriptor(config.descriptor.clone())
        {
            changed = true;
        }
        let visuals = self.folder_size_visuals.get_or_insert_with(|| {
            folder_size_column::FolderSizeColumnVisuals::new(config.clone())
        });
        let active_tab = self.state.tabs().active_tab();
        let current_context =
            explorer_model::RequestContext::new(active_tab.id, active_tab.generation);
        let live_snapshots = self
            .state
            .tabs()
            .tabs()
            .iter()
            .map(|tab| folder_size_column::FolderSizeSnapshotKeyV1 {
                tab_id: tab.id,
                generation: tab.generation,
            })
            .collect::<HashSet<_>>();
        self.folder_size_requested
            .retain(|(tab_id, generation, _, _)| {
                live_snapshots.contains(&folder_size_column::FolderSizeSnapshotKeyV1 {
                    tab_id: *tab_id,
                    generation: *generation,
                })
            });
        if visuals.begin_context(&current_context) {
            changed = true;
        }
        let location = active_tab
            .history
            .current()
            .map(|entry| entry.location.clone());
        if visuals.activate_location(location.as_ref()) {
            changed = true;
        }
        visuals.retain_snapshots(&live_snapshots);
        let snapshot = self.state.tabs().active_tab().visible_snapshot().cloned();
        let previous_value_count = visuals.values.len();
        visuals.values.retain(|item_id, _| {
            snapshot
                .as_ref()
                .is_some_and(|snapshot| snapshot.get(item_id).is_some())
        });
        if visuals.hydrate_items(
            snapshot
                .iter()
                .flat_map(|snapshot| snapshot.entries().iter())
                .filter(|entry| entry.is_container)
                .map(|entry| entry.id.clone()),
        ) {
            changed = true;
        }
        if visuals.values.len() != previous_value_count {
            changed = true;
        }
        if visuals.config != config {
            visuals.config = config;
            changed = true;
        }
        for result in results {
            if std::env::var_os("SUPEREXPLORER_FOLDER_SNAPSHOT_COUNTERS").is_some() {
                tracing::info!(
                    item_id = ?result.item_id,
                    partial = result.partial,
                    exact_bytes = ?result.exact_bytes,
                    directory_facts = ?result.directory_facts,
                    "validation folder-size result reached UI projection"
                );
            }
            if visuals.insert_result(result) {
                changed = true;
            }
        }
        for retry in visuals.take_due_retries(Instant::now()) {
            self.folder_size_requested
                .retain(|(tab_id, generation, item_id, _)| {
                    (*tab_id, *generation, item_id) != (retry.0, retry.1, &retry.2)
                });
            changed = true;
        }
        if changed {
            self.state
                .set_folder_size_sort_values(visuals.exact_sort_values());
            self.state.set_builtin_count_sort_values(
                explorer_model::ColumnId::FileCount,
                visuals.exact_file_count_sort_values(),
            );
            self.state.set_builtin_count_sort_values(
                explorer_model::ColumnId::FolderCount,
                visuals.exact_folder_count_sort_values(),
            );
        }
        changed
    }

    /// Invalidates extension column caches for the active folder, then reloads it.
    fn begin_user_refresh(&mut self) -> Option<explorer_model::ExplorerCommand> {
        if let Some(directory) = self
            .state
            .active_location_for_extension_command()
            .and_then(|location| location.path().map(std::path::Path::to_path_buf))
        {
            if let Some(runtime) = self.visual_column_runtime.as_ref() {
                runtime.invalidate_directory_cache(&directory);
            }
            for runtime in &self.code_lines_runtimes {
                runtime.invalidate_directory_cache(&directory);
            }
        }
        self.invalidate_background_columns_for_user_refresh();
        self.state.begin_refresh_navigation()
    }

    /// Items with at least one owner in the lock-owner column offer the close-all menu entry.
    fn publish_context_lock_owner_items(&mut self) {
        let lock_owner_id = code_lines_column::lock_owner_column_descriptor().id;
        let mut visuals = self
            .code_lines_visuals
            .iter()
            .filter(|visuals| visuals.config.descriptor.id == lock_owner_id)
            .peekable();
        if visuals.peek().is_none() {
            self.state.set_context_lock_owner_items(HashSet::new());
            return;
        }
        let items = self
            .state
            .selected_items_for_extension_command()
            .into_iter()
            .filter(|item| {
                visuals.clone().any(|column| {
                    column
                        .values
                        .get(&item.id)
                        .is_some_and(|value| value.code > 0)
                })
            })
            .map(|item| item.id)
            .collect();
        self.state.set_context_lock_owner_items(items);
    }

    #[cfg(test)]
    fn submit_code_lines_requests(&mut self, realized_entries: &[explorer_model::FileEntry]) {
        self.submit_listed_code_lines_requests(&realized_entries.iter().collect::<Vec<_>>());
    }

    fn submit_listed_code_lines_requests(
        &mut self,
        realized_entries: &[&explorer_model::FileEntry],
    ) {
        if self.code_lines_runtimes.is_empty() {
            return;
        }
        let (tab_id, generation, entries) = {
            let tab = self.state.tabs().active_tab();
            let Some(snapshot) = tab.visible_snapshot() else {
                return;
            };
            let entries = if self
                .code_lines_runtimes
                .iter()
                .any(|runtime| !runtime.visible_entries_only())
            {
                snapshot.shared_entries()
            } else {
                Arc::new(Vec::new())
            };
            (tab.id, tab.generation, entries)
        };
        let request_context = explorer_model::RequestContext::new(tab_id, generation);
        // This runs in the render path before we clone visuals into the GPUI
        // tree, so a Shell item ID reused by F5/navigation cannot leak an old
        // value for even one frame while the 16 ms pump is idle.
        self.begin_code_lines_contexts(request_context.clone());
        let directory_runtime_available = self.visual_column_runtime.is_some();
        let directory_facts_demand =
            DirectoryFactsDemandV1::from_settings(&self.state.view_settings());
        let settings = self.state.view_settings();
        let columns = self
            .code_lines_runtimes
            .iter()
            .map(|runtime| {
                let config = runtime.config();
                let enabled = self.state.extension_enabled(&config.option_package_id);
                // A whole-listing column nobody can see or sort by computes nothing until shown.
                let demanded = runtime.visible_entries_only()
                    || settings.details_column_visible(&config.descriptor.id)
                    || settings.sort.column == config.descriptor.id;
                (config, enabled, demanded)
            })
            .collect::<Vec<_>>();
        let mut scan_key = CodeLinesScanKeyV1 {
            tab_id,
            generation,
            directory_runtime_available,
            directory_facts_demand,
            deleting_items: self.state.deleting_items(),
            columns,
            requested: self.code_lines_requested.len(),
        };
        let (start, mark) =
            self.state
                .tabs()
                .active_tab()
                .visible_snapshot()
                .map_or((0, None), |snapshot| {
                    (
                        self.code_lines_scan.resume(&scan_key, snapshot),
                        Some(snapshot.append_mark()),
                    )
                });
        let start = start.min(entries.len());
        if start == 0 {
            self.code_lines_scan_folders.clear();
        }
        let walked_folders = self.code_lines_scan_folders.len();
        self.code_lines_scan_folders.extend(
            entries[start..]
                .iter()
                .enumerate()
                .filter(|(_, entry)| entry.is_container)
                .map(|(offset, _)| start + offset),
        );
        let listing_walk = self.code_lines_scan_folders[..walked_folders]
            .iter()
            .map(|index| &entries[*index])
            .chain(entries[start..].iter())
            .collect::<Vec<_>>();
        let deleting_items = &scan_key.deleting_items;
        for index in 0..self.code_lines_runtimes.len() {
            let runtime = Arc::clone(&self.code_lines_runtimes[index]);
            let (config, enabled, demanded) = &scan_key.columns[index];
            if !*enabled || !*demanded {
                continue;
            }
            let column_id = config.descriptor.id.clone();
            let folder_admission = config.folder_admission;
            let mut requests = Vec::new();
            let requested_entries = if runtime.visible_entries_only() {
                realized_entries.to_vec()
            } else {
                listing_walk.clone()
            };
            for entry in requested_entries {
                if !runtime.supports_entry(entry) {
                    continue;
                }
                if state::deletion_contains_item(deleting_items, &entry.id, &entry.location) {
                    continue;
                }
                let explorer_model::LocationDescriptor::FileSystem(path) = &entry.location else {
                    continue;
                };
                let admission = folder_admission_for_entry(
                    entry.is_container,
                    folder_admission,
                    self.folder_size_visuals
                        .as_ref()
                        .and_then(|visuals| visuals.values.get(&entry.id)),
                    directory_runtime_available,
                    directory_facts_demand,
                );
                match admission {
                    Ok(()) => {
                        self.code_lines_visuals[index].set_admission(entry.id.clone(), None);
                    }
                    Err(state) => {
                        self.code_lines_visuals[index].set_admission(entry.id.clone(), Some(state));
                        continue;
                    }
                }
                if self.code_lines_visuals[index]
                    .values
                    .contains_key(&entry.id)
                    || self.code_lines_visuals[index]
                        .errors
                        .contains_key(&entry.id)
                {
                    continue;
                }
                if self.code_lines_requested.insert((
                    column_id.clone(),
                    tab_id,
                    generation,
                    entry.id.clone(),
                )) {
                    requests.push(code_lines_column::CodeLinesRequestV1 {
                        context: request_context.clone(),
                        item_id: entry.id.clone(),
                        path: path.clone(),
                    });
                }
            }
            if !requests.is_empty() {
                runtime.submit_code_lines_requests(requests);
            }
        }
        scan_key.requested = self.code_lines_requested.len();
        if let Some(mark) = mark {
            self.code_lines_scan.record(scan_key, mark);
        }
    }

    /// Starts the current Code lines presentation synchronously. The worker
    /// still enforces the same context on accepted results; this only removes
    /// already-painted values before the next render snapshot is built.
    fn begin_code_lines_contexts(&mut self, context: explorer_model::RequestContext) -> bool {
        if self.code_lines_visuals.is_empty() {
            return false;
        }
        let location = self
            .state
            .tabs()
            .active_tab()
            .history
            .current()
            .map(|entry| entry.location.clone());
        let snapshot = self.state.tabs().active_tab().visible_snapshot().cloned();
        let same_directory = match (self.code_lines_location.as_ref(), location.as_ref()) {
            (Some(previous), Some(current)) => {
                folder_size_column::directory_identity_key(previous)
                    == folder_size_column::directory_identity_key(current)
            }
            (None, None) => true,
            _ => false,
        };
        let mut changed = false;
        if same_directory
            && self.code_lines_visuals.iter().any(|visuals| {
                visuals.context.as_ref().is_none_or(|current| {
                    current.tab_id != context.tab_id || current.generation != context.generation
                })
            })
        {
            self.code_lines_requested = self
                .code_lines_requested
                .drain()
                .map(|(column_id, tab_id, generation, item_id)| {
                    if tab_id == context.tab_id {
                        (column_id, tab_id, context.generation, item_id)
                    } else {
                        (column_id, tab_id, generation, item_id)
                    }
                })
                .collect();
        } else if !same_directory {
            for visuals in &mut self.code_lines_visuals {
                visuals.store_current_directory();
            }
            self.cancel_active_code_lines_context();
        }
        for visuals in &mut self.code_lines_visuals {
            let mut column_changed = visuals.begin_context(context.clone());
            column_changed |= visuals.activate_location(location.as_ref());
            column_changed |= visuals.hydrate_snapshot(snapshot.as_ref());
            if column_changed {
                self.state.set_code_lines_sort_values(
                    visuals.config.descriptor.id.clone(),
                    visuals.exact_sort_values(),
                );
                changed = true;
            }
        }
        self.code_lines_location = location;
        changed
    }

    fn reconcile_code_lines_extension_state(&mut self) -> bool {
        let mut changed = false;
        for (runtime, visuals) in self
            .code_lines_runtimes
            .iter()
            .zip(&mut self.code_lines_visuals)
        {
            let config = runtime.config();
            if self.state.extension_enabled(&config.option_package_id) {
                changed |= self
                    .state
                    .install_code_lines_column_descriptor(config.descriptor);
                continue;
            }
            if let Some(context) = visuals.context.as_ref() {
                runtime.cancel_code_lines_context(context);
            }
            let column_id = config.descriptor.id.clone();
            self.code_lines_requested
                .retain(|(requested_column, _, _, _)| requested_column != &column_id);
            visuals.context = None;
            visuals.values.clear();
            visuals.errors.clear();
            changed |= self
                .state
                .uninstall_code_lines_column_descriptor(&config.descriptor);
        }
        changed
    }

    fn pump_code_lines_runtime(&mut self) -> bool {
        if self.code_lines_runtimes.is_empty() {
            return false;
        }
        let mut changed = false;
        let active_tab = self.state.tabs().active_tab();
        let current_context =
            explorer_model::RequestContext::new(active_tab.id, active_tab.generation);
        changed |= self.begin_code_lines_contexts(current_context.clone());
        let snapshot = self.state.tabs().active_tab().visible_snapshot().cloned();
        for (runtime, visuals) in self
            .code_lines_runtimes
            .iter()
            .zip(&mut self.code_lines_visuals)
        {
            changed |= runtime.drain_render_results();
            let mut config = runtime.config();
            let results = runtime.drain_code_lines_results();
            if !self.state.extension_enabled(&config.option_package_id) {
                continue;
            }
            if let Some(display) = self.code_lines_display_override {
                config.display = display;
            }
            if !code_lines_column::is_supported_code_lines_descriptor(&config.descriptor) {
                continue;
            }
            let column_id = config.descriptor.id.clone();
            if visuals.config.descriptor != config.descriptor {
                changed |= self
                    .state
                    .install_code_lines_column_descriptor(config.descriptor.clone());
            }
            let old_values = visuals.values.len();
            let old_errors = visuals.errors.len();
            visuals.values.retain(|id, _| {
                snapshot
                    .as_ref()
                    .is_some_and(|snapshot| snapshot.get(id).is_some())
            });
            visuals.errors.retain(|id, _| {
                snapshot
                    .as_ref()
                    .is_some_and(|snapshot| snapshot.get(id).is_some())
            });

            let mut values_changed = visuals.values.len() != old_values;
            changed |= values_changed || visuals.errors.len() != old_errors;
            if visuals.config != config {
                visuals.config = config;
                changed = true;
            }
            for result in results
                .into_iter()
                .filter(|result| result.context.tab_id == current_context.tab_id)
            {
                if let Some(value) = result.value {
                    visuals.errors.remove(&result.item_id);
                    visuals.remember_value(result.item_id.clone(), value.clone());
                    if visuals.values.insert(result.item_id, value.clone()) != Some(value) {
                        changed = true;
                        values_changed = true;
                    }
                } else {
                    let removed = visuals.values.remove(&result.item_id).is_some();
                    values_changed |= removed;
                    changed |= removed;
                    if let Some(error) = result.error {
                        visuals.remember_error(result.item_id.clone(), error.clone());
                        if visuals.errors.insert(result.item_id, error.clone()) != Some(error) {
                            changed = true;
                        }
                    }
                }
            }
            if values_changed {
                self.state
                    .set_code_lines_sort_values(column_id, visuals.exact_sort_values());
            }
        }
        changed
    }

    /// Shows the one explicitly loaded development plugin in the existing
    /// Extensions menu. This is presentation-only and carries no ABI object.
    pub fn configure_loaded_extension_summary(&mut self, summary: Option<String>) {
        self.state.set_loaded_extension_summary(summary);
    }

    pub fn configure_about_info(&mut self, info: state::AboutInfoV1) {
        self.state.set_about_info(info);
    }

    /// Builds a deterministic presentation-only state for screenshot regression tests.
    pub fn for_visual_fixture(tokens: UiTokens, fixture: VisualFixtureState) -> Self {
        let mut root = Self::new(tokens);
        root.state = AppViewState::with_initial_location(explorer_model::HistoryEntry::new(
            explorer_model::LocationDescriptor::file_system(r"C:\VisualFixture"),
            "Visual Fixture",
        ));
        seed_visual_directory(&mut root.state, fixture);
        root
    }

    #[doc(hidden)]
    pub fn for_directory_fixture(
        tokens: UiTokens,
        entries: Vec<explorer_model::FileEntry>,
        mode: explorer_model::ViewMode,
    ) -> Self {
        Self::directory_fixture(tokens, entries, mode, true)
    }

    #[doc(hidden)]
    pub fn for_loading_directory_fixture(
        tokens: UiTokens,
        entries: Vec<explorer_model::FileEntry>,
        mode: explorer_model::ViewMode,
    ) -> Self {
        Self::directory_fixture(tokens, entries, mode, false)
    }

    /// Read-only inspection for app-level fixture tests. Production callers
    /// cannot mutate the view state through this seam.
    #[doc(hidden)]
    #[must_use]
    pub fn fixture_visible_entry_count(&self) -> Option<usize> {
        self.state
            .tabs()
            .active_tab()
            .visible_snapshot()
            .map(|snapshot| snapshot.entries().len())
    }

    fn directory_fixture(
        tokens: UiTokens,
        entries: Vec<explorer_model::FileEntry>,
        mode: explorer_model::ViewMode,
        finish: bool,
    ) -> Self {
        let mut root = Self::new(tokens);
        let _ = dispatch_action(
            &mut root.state,
            ExplorerAction::SetViewMode(mode),
            ActionSource::Programmatic,
        );
        let Some(command) = root.state.begin_active_location_load() else {
            return root;
        };
        let Some(context) = command.context().cloned() else {
            return root;
        };
        let _ = root
            .state
            .apply_service_event(explorer_model::ExplorerEvent::DirectoryBatch {
                context: context.clone(),
                entries,
            });
        if finish {
            let _ = root
                .state
                .apply_service_event(explorer_model::ExplorerEvent::DirectoryFinished { context });
        }
        root
    }

    #[doc(hidden)]
    pub fn set_file_scroll_offset_for_test(&mut self, offset: f32) {
        self.sync_active_file_scroll();
        self.file_scroll
            .set_offset(gpui::point(px(0.0), px(-offset.max(0.0))));
    }

    fn sync_active_file_scroll(&mut self) {
        let active_id = self.state.tabs().active_tab_id();
        match self.file_scroll_tab_id {
            None => self.file_scroll_tab_id = Some(active_id),
            Some(previous_id) if previous_id == active_id => {}
            Some(previous_id) => {
                self.inactive_file_scrolls
                    .insert(previous_id, self.file_scroll.clone());
                self.file_scroll = self
                    .inactive_file_scrolls
                    .remove(&active_id)
                    .unwrap_or_else(gpui::ScrollHandle::new);
                self.file_scroll_tab_id = Some(active_id);
                self.pending_file_row_reveal = None;
            }
        }
    }

    fn prune_closed_file_scrolls(&mut self) {
        let open_ids = self
            .state
            .tabs()
            .tabs()
            .iter()
            .map(|tab| tab.id)
            .collect::<HashSet<_>>();
        self.inactive_file_scrolls
            .retain(|id, _| open_ids.contains(id));
    }

    fn ensure_file_row_visible(&mut self, row_index: usize, window: &Window) {
        self.pending_file_row_reveal = Some(row_index);
        self.apply_pending_file_row_reveal(window);
    }

    /// Scrolls the draft row of an interactive New > Folder into view. The draft is drawn
    /// after the last listed item, so in a long folder scrolled elsewhere its rename editor
    /// would otherwise be focused but off-screen, and typing a name would look like nothing
    /// happened.
    fn reveal_provisional_new_folder(&mut self, window: &Window) {
        if self.state.provisional_new_folder_entry().is_some() {
            self.ensure_file_row_visible(self.state.visible_row_count(), window);
        }
    }

    fn apply_pending_file_row_reveal(&mut self, window: &Window) {
        let Some(row_index) = self.pending_file_row_reveal else {
            return;
        };
        // The new-folder draft is rendered as one extra row after the listing.
        let item_count = self.state.visible_row_count()
            + usize::from(self.state.provisional_new_folder_entry().is_some());
        if item_count == 0 {
            return;
        }
        let view_settings = self.state.view_settings();
        let layout = chrome::spatial_grid_layout(
            chrome::spatial_grid_metrics(&view_settings, self.tokens.layout),
            self.file_viewport_width,
            item_count,
        );
        let header_height = if view_settings.mode == explorer_model::ViewMode::Details {
            self.tokens.layout.details_header_height.value()
        } else {
            0.0
        };
        let measured = f32::from(self.file_scroll.bounds().size.height);
        let fallback = chrome::explorer_file_viewport_height(window, self.tokens);
        let viewport_height =
            if measured > 0.0 { measured } else { fallback }.max(layout.metrics.cell_height);
        if viewport_height <= 0.0 {
            return;
        }
        let current = (-f32::from(self.file_scroll.offset().y)).max(0.0);
        if let Some(target) = file_view::ensure_visible_scroll_offset(
            row_index,
            item_count,
            layout.metrics.cell_height,
            layout.columns,
            header_height,
            viewport_height,
            current,
        ) {
            let offset = self.file_scroll.offset();
            self.file_scroll
                .set_offset(gpui::point(offset.x, px(-target)));
        }
        self.pending_file_row_reveal = None;
    }

    #[doc(hidden)]
    pub fn file_performance_snapshot_for_test(&self) -> performance::FileViewPerformanceSnapshot {
        self.file_performance.snapshot()
    }

    /// Returns aggregate result-delivery diagnostics without exposing request or item identity.
    pub fn service_qos_snapshot_for_test(&self) -> qos::UiQosSnapshot {
        qos::UiQosSnapshot {
            integrated_results: self.service_delivery.integrated_results(),
            deferred_results: self.service_delivery.deferred_results(),
            frame_budget_exhaustions: self.service_delivery.frame_budget_exhaustions(),
            degradation: self.service_qos.degradation_level(),
            observations: self.service_qos.observation_snapshot(),
        }
    }

    fn pending_service_event_count(&self) -> usize {
        self.pending_foreground_events
            .len()
            .saturating_add(self.pending_enrichment_events.len())
    }

    fn enqueue_service_event(&mut self, event: explorer_model::ExplorerEvent) {
        if is_enrichment_service_event(&event) {
            if self.pending_enrichment_events.len() == ENRICHMENT_SERVICE_EVENT_CAPACITY {
                // Prefer the newest visible enrichment and shed the oldest optional result. The
                // foreground queue has independent reserved capacity and is never displaced.
                // Terminal bookkeeping is completed before shedding so scheduler capacity and
                // retry admission cannot become wedged.
                if let Some(discarded) = self.pending_enrichment_events.pop_front() {
                    self.discard_enrichment_event(discarded);
                }
                self.service_qos.observations_mut().record_overload();
            }
            self.pending_enrichment_events.push_back(event);
        } else if self.pending_foreground_events.len() < FOREGROUND_SERVICE_EVENT_CAPACITY {
            self.pending_foreground_events.push_back(event);
        } else {
            // The receiver reserves enough foreground space before polling, so this is only a
            // defensive guard against a future caller bypassing that admission rule.
            self.service_qos.observations_mut().record_overload();
            tracing::error!(
                capacity = FOREGROUND_SERVICE_EVENT_CAPACITY,
                "foreground service-event admission invariant was exceeded"
            );
        }
    }

    fn discard_enrichment_event(&mut self, event: explorer_model::ExplorerEvent) {
        self.enrichment_retry_needed = true;
        match event {
            explorer_model::ExplorerEvent::ShellIconLoaded { payload, .. } => {
                self.pending_icon_keys.remove(&payload.key);
                self.pending_icon_contexts.remove(&payload.key);
                self.pending_base_icons.remove(&payload.key);
                self.pending_visible_bases.remove(&payload.key);
            }
            explorer_model::ExplorerEvent::ShellIconFailed { key, .. } => {
                self.pending_icon_keys.remove(&key);
                self.pending_icon_contexts.remove(&key);
                self.pending_base_icons.remove(&key);
                self.pending_visible_bases.remove(&key);
            }
            explorer_model::ExplorerEvent::ThumbnailFinished { key, .. } => {
                self.pending_thumbnail_keys.remove(&key);
                let _ = self.thumbnail_scheduler.complete(&key);
                self.thumbnail_requests.remove(&key);
                self.thumbnail_presentations.remove(&key);
                if self.preview_thumbnail_key.as_ref() == Some(&key) {
                    self.preview_thumbnail_key = None;
                    self.preview_texture = None;
                    self.preview_thumbnail_failed = true;
                }
                self.pump_thumbnail_scheduler();
            }
            _ => {
                debug_assert!(false, "only optional enrichment terminals may be shed");
            }
        }
    }

    fn recover_discarded_enrichment(&mut self) {
        if self.enrichment_retry_needed {
            self.enrichment_retry_needed = false;
            self.resume_visual_refinement();
        }
    }

    fn request_enrichment_retry(&mut self) {
        if self.service.is_some() {
            self.enrichment_retry_needed = true;
        }
    }

    fn pop_next_service_event(&mut self) -> Option<explorer_model::ExplorerEvent> {
        self.pending_foreground_events
            .pop_front()
            .or_else(|| self.pending_enrichment_events.pop_front())
    }

    fn accepts_presentation_event(&self, event: &explorer_model::ExplorerEvent) -> bool {
        // File operation progress is deliberately independent from navigation generation: a copy
        // that outlives navigation must remain visible and cancellable. Clipboard changes are
        // process-wide. Watcher events are validated here before their cache side effects and are
        // validated again by the reducer.
        if matches!(
            event,
            explorer_model::ExplorerEvent::ClipboardChanged { .. }
        ) {
            return true;
        }
        if let explorer_model::ExplorerEvent::ApkInstallStatus {
            context, status, ..
        } = event
        {
            // The native context-menu request may be cancelled or retired as soon as its popup
            // closes. APK execution continues in its detached worker, so its correlated terminal
            // must be admitted by the active APK notice rather than the popup cancellation bit.
            return self.state.accepts_apk_install_event(context, status);
        }
        if let explorer_model::ExplorerEvent::DirectoryChanged {
            tab_id, generation, ..
        } = event
        {
            return self
                .state
                .tabs()
                .tabs()
                .iter()
                .any(|tab| tab.id == *tab_id && tab.generation == *generation);
        }
        if let explorer_model::ExplorerEvent::OperationProgress { context, .. }
        | explorer_model::ExplorerEvent::OperationFinished { context, .. } = event
        {
            return self
                .state
                .operation_center()
                .get(context.request_id)
                .is_some_and(|record| !record.phase.is_terminal());
        }
        if let explorer_model::ExplorerEvent::ContextMenuFinished { context, .. } = event
            && self.state.accepts_file_history_terminal(context)
        {
            // The file change can refresh the tab before its correlated terminal is delivered.
            return true;
        }
        if let explorer_model::ExplorerEvent::AncestryBatch { context, .. }
        | explorer_model::ExplorerEvent::AncestryFinished { context, .. } = event
        {
            return self.state.accepts_ancestry_context(context);
        }
        if let explorer_model::ExplorerEvent::ShellIconLoaded { context, payload } = event {
            return self
                .pending_icon_contexts
                .get(&payload.key)
                .is_some_and(|expected| expected.validate_event(context).is_ok());
        }
        if let explorer_model::ExplorerEvent::ShellIconFailed { context, key, .. } = event {
            return self
                .pending_icon_contexts
                .get(key)
                .is_some_and(|expected| expected.validate_event(context).is_ok());
        }
        if let explorer_model::ExplorerEvent::ThumbnailFinished { context, key, .. } = event {
            return self.pending_thumbnail_keys.contains(key)
                && self
                    .thumbnail_requests
                    .get(key)
                    .is_some_and(|(expected, _, _)| expected.validate_event(context).is_ok());
        }
        let Some(context) = event.context() else {
            return true;
        };
        if context.cancellation.is_cancelled() {
            return false;
        }
        let Some(tab) = self
            .state
            .tabs()
            .tabs()
            .iter()
            .find(|tab| tab.id == context.tab_id && tab.generation == context.generation)
        else {
            return false;
        };
        let active_search = match &tab.search {
            explorer_model::TabSearchState::Loading { request, .. } => {
                request.validate_event(context).is_ok()
            }
            _ => false,
        };
        match event {
            explorer_model::ExplorerEvent::LocationResolved { .. }
            | explorer_model::ExplorerEvent::DirectoryBatch { .. }
            | explorer_model::ExplorerEvent::DirectoryFinished { .. } => {
                tab.directory.accepts(context).is_ok()
            }
            explorer_model::ExplorerEvent::SearchBatch { .. }
            | explorer_model::ExplorerEvent::SearchStatus { .. }
            | explorer_model::ExplorerEvent::SearchFinished { .. } => active_search,
            explorer_model::ExplorerEvent::Failed { .. } => {
                tab.directory.accepts(context).is_ok() || active_search
            }
            _ => true,
        }
    }

    fn visual_refinement_allowed(&self) -> bool {
        self.optional_work_allowed(explorer_jobs::QosWorkClass::VisualRefinement)
    }

    fn optional_work_allowed(&self, work: explorer_jobs::QosWorkClass) -> bool {
        !self.service_qos.should_shed(work)
    }

    /// Recreates only current-generation visual work after pressure recovery. The request
    /// constructors retain their existing generation checks, so recovery cannot revive work for
    /// closed tabs or replaced navigation.
    fn resume_visual_refinement(&mut self) {
        let tab = self.state.tabs().active_tab();
        let context = explorer_model::RequestContext::new(tab.id, tab.generation);
        let entries = tab
            .visible_snapshot()
            .map(|snapshot| snapshot.shared_entries())
            .unwrap_or_default();
        self.submit_file_icon_loads(&context, &entries);
        self.submit_navigation_icon_loads();
    }

    #[doc(hidden)]
    pub fn dispatch_action_for_test(
        &mut self,
        action: ExplorerAction,
        source: ActionSource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.handle_action(action, source, window, cx);
    }

    #[doc(hidden)]
    pub fn details_column_popup_model_for_test(
        &self,
        target: &explorer_model::ColumnId,
    ) -> (Vec<DetailsColumnMenuPopupEntry>, Vec<ExplorerAction>) {
        self.details_column_popup_model(target)
    }

    pub fn dispatch_details_column_popup_action(
        &mut self,
        action: ExplorerAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.handle_action(action, ActionSource::Mouse, window, cx);
    }

    pub fn apply_details_column_popup_event(
        &mut self,
        session_id: u64,
        command_index: usize,
        checked: bool,
        actions: &[ExplorerAction],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(action) = actions.get(command_index) else {
            return;
        };
        let ExplorerAction::ToggleDetailsColumn(column) = action else {
            return;
        };
        self.handle_action(
            ExplorerAction::SetDetailsColumnVisibility {
                column: column.clone(),
                visible: checked,
                session_id,
            },
            ActionSource::Mouse,
            window,
            cx,
        );
    }

    pub fn finish_details_column_popup_session(&mut self, session_id: u64) {
        self.state.end_details_column_popup_session(session_id);
    }

    /// Connects deterministic visual data to production read-only Shell assets without replacing
    /// its fixture directory snapshot.
    pub fn attach_service_for_shell_assets(&mut self, service: Arc<dyn ExplorerService>) {
        self.service = Some(service);
        self.submit_navigation_icon_loads();
    }

    pub fn configure_shell_icon_scale(&mut self, scale_factor: f32) {
        let dpi = dpi_from_scale(scale_factor);
        if dpi == self.shell_icon_dpi {
            return;
        }
        self.shell_icon_dpi = dpi;
        self.icon_epochs.advance_association();
        let theme = match self.tokens.theme.mode {
            ThemeMode::Light => explorer_model::ShellIconTheme::Light,
            ThemeMode::Dark => explorer_model::ShellIconTheme::Dark,
        };
        self.shell_icons.invalidate_environment(dpi, theme);
        self.base_icons.invalidate_environment(dpi, theme);
        self.pending_base_icons.clear();
        self.pending_visible_bases.clear();
        self.failed_base_icons.clear();
        self.submit_navigation_icon_loads();
    }

    pub fn configure_tortoise_git_available(&mut self, available: bool) {
        self.state.set_tortoise_git_available(available);
    }

    pub fn configure_new_items(&mut self, items: Vec<explorer_model::ShellNewItemDescriptor>) {
        self.state.configure_new_items(items);
    }

    pub fn with_service(tokens: UiTokens, service: Arc<dyn ExplorerService>) -> Self {
        Self::with_service_and_drag_threshold(tokens, service, (4.0, 4.0))
    }

    pub fn with_service_and_drag_threshold(
        tokens: UiTokens,
        service: Arc<dyn ExplorerService>,
        drag_threshold: (f32, f32),
    ) -> Self {
        Self::with_service_drag_threshold_and_initial_location(
            tokens,
            service,
            drag_threshold,
            explorer_model::HistoryEntry::new(
                explorer_model::LocationDescriptor::file_system(r"C:\"),
                "This PC",
            ),
        )
    }

    pub fn with_service_drag_threshold_and_initial_location(
        tokens: UiTokens,
        service: Arc<dyn ExplorerService>,
        drag_threshold: (f32, f32),
        initial_location: explorer_model::HistoryEntry,
    ) -> Self {
        let mut root = Self {
            tokens,
            state: AppViewState::with_initial_location_and_drag_threshold(
                initial_location,
                drag_threshold,
            ),
            service: Some(service),
            service_pump_last_activity: Instant::now(),
            pending_foreground_events: VecDeque::new(),
            pending_enrichment_events: VecDeque::new(),
            pending_extension_file_operations: VecDeque::new(),
            enrichment_retry_needed: false,
            service_qos: explorer_jobs::InteractionFirstQos::default(),
            service_delivery: qos::UiDeliveryCounters::default(),
            navigation_started: HashMap::new(),
            busy: busy::BusyTracker::default(),
            bookmark_jobs: busy::BusyCounter::default(),
            first_batch_seen: HashSet::new(),
            shell_icons: VisibleItemIconCache::default(),
            base_icons: BaseIconCache::default(),
            icon_epochs: initial_icon_epochs(),
            pending_base_icons: HashMap::new(),
            pending_visible_bases: HashMap::new(),
            failed_base_icons: HashSet::new(),
            item_overlay_epochs: HashMap::new(),
            negative_icon_keys: HashSet::new(),
            negative_icon_order: VecDeque::new(),
            shell_icon_dpi: 96,
            pending_icon_keys: HashSet::new(),
            pending_icon_contexts: HashMap::new(),
            pending_thumbnail_keys: HashSet::new(),
            thumbnail_scheduler: new_thumbnail_scheduler(),
            cache_inspector: None,
            thumbnail_content_stamps: HashMap::new(),
            thumbnail_memory_cache: explorer_jobs::ThumbnailMemoryCache::new(
                usize::from(explorer_model::DEFAULT_THUMBNAIL_CACHE_MEMORY_MB) * 1024 * 1024,
                2_048,
            ),
            thumbnail_requests: HashMap::new(),
            thumbnail_presentations: HashMap::new(),
            preview_thumbnail_key: None,
            preview_content: preview_content::PreviewContentController::default(),
            preview_texture: None,
            preview_thumbnail_failed: false,
            preview_coordinator: explorer_jobs::PreviewCoordinator::new(Duration::from_millis(75)),
            preview_clock: Instant::now(),
            preview_selection_signature: None,
            preview_host_boundary: None,
            navigation_scroll: gpui::ScrollHandle::new(),
            file_scroll: gpui::ScrollHandle::new(),
            file_scroll_tab_id: None,
            inactive_file_scrolls: HashMap::new(),
            tab_scroll: gpui::ScrollHandle::new(),
            file_viewport_width: 0.0,
            pending_file_row_reveal: None,
            file_performance: Arc::new(performance::FileViewPerformanceCounters::default()),
            focus_handle: None,
            breadcrumb_menu_focus: None,
            command_menu_focus: None,
            address_input: None,
            search_input: None,
            rename_input: None,
            bookmark_editor_anchor: None,
            pointer_capture_factory: None,
            pointer_capture: None,
            menu_input_guard: None,
            context_menu_hover: None,
            context_menu_hover_task: None,
            context_menu_initial_directory: None,
            icon_retries: HashMap::new(),
            durable_state_observer: None,
            extension_settings_observer: None,
            durable_window_placement: default_durable_window_placement(),
            session_reset_observer: None,
            broker_retry_observer: None,
            command_prompt_launcher: None,
            bookmark_file_launcher: None,
            live_window_publisher: None,
            handoff_to_file_explorer: None,
            intercepted_tab_source: None,
            tab_transfer: None,
            intercepted_tab_activator: None,
            closed_window_id: 0,
            restore_closed_window: None,
            list_closed_windows: None,
            sftp_address_login: None,
            ftp_address_login: None,
            gdrive_address_login: None,
            network_login: None,
            folder_options_window_observer: None,
            search_engine_probe: None,
            folder_options_applied_observer: None,
            bookmark_editor_window_observer: None,
            bookmark_manager_window_observer: None,
            bookmark_action_window_observer: None,
            bookmark_delete_window_observer: None,
            bookmark_folder_delete_window_observer: None,
            bookmark_folder_editor_window_observer: None,
            remote_properties_window_observer: None,
            remote_symlink_window_observer: None,
            details_column_menu_popup_observer: None,
            transfer_window_observer: None,
            remote_runtime: None,
            pending_remote_selection: None,
            last_window_title: None,
            window_was_active: false,
            navigation_history_release_deadline: None,
            safe_mode_offers: Vec::new(),
            safe_mode_details_expanded: false,
            safe_mode_confirm: None,
            safe_mode_confirmation_error: None,
            extension_ui_pump: None,
            visual_column_runtime: None,
            visual_column_descriptor_enabled: false,
            folder_size_visuals: None,
            folder_size_requested: HashSet::new(),
            folder_size_scan: SnapshotScanCursor::default(),
            folder_size_context: None,
            folder_size_location: None,
            folder_size_display_override: None,
            code_lines_runtimes: Vec::new(),
            code_lines_visuals: Vec::new(),
            code_lines_location: None,
            code_lines_requested: HashSet::new(),
            code_lines_scan: SnapshotScanCursor::default(),
            code_lines_scan_folders: Vec::new(),
            code_lines_display_override: None,
            size_map_runtime: None,
            size_map_visuals: None,
            size_map_visual_context: None,
            size_map_requested: HashSet::new(),
        };
        root.submit_active_location_load();
        root.submit_navigation_icon_loads();
        root
    }

    /// Creates a root from validated restored tabs while keeping all transient UI state fresh.
    pub fn with_service_drag_threshold_and_restored_window(
        tokens: UiTokens,
        service: Arc<dyn ExplorerService>,
        drag_threshold: (f32, f32),
        restored: explorer_model::ExplorerWindowState,
    ) -> Self {
        let mut root = Self {
            tokens,
            state: AppViewState::with_restored_window_and_drag_threshold(restored, drag_threshold),
            service: Some(service),
            service_pump_last_activity: Instant::now(),
            pending_foreground_events: VecDeque::new(),
            pending_enrichment_events: VecDeque::new(),
            pending_extension_file_operations: VecDeque::new(),
            enrichment_retry_needed: false,
            service_qos: explorer_jobs::InteractionFirstQos::default(),
            service_delivery: qos::UiDeliveryCounters::default(),
            navigation_started: HashMap::new(),
            busy: busy::BusyTracker::default(),
            bookmark_jobs: busy::BusyCounter::default(),
            first_batch_seen: HashSet::new(),
            shell_icons: VisibleItemIconCache::default(),
            base_icons: BaseIconCache::default(),
            icon_epochs: initial_icon_epochs(),
            pending_base_icons: HashMap::new(),
            pending_visible_bases: HashMap::new(),
            failed_base_icons: HashSet::new(),
            item_overlay_epochs: HashMap::new(),
            negative_icon_keys: HashSet::new(),
            negative_icon_order: VecDeque::new(),
            shell_icon_dpi: 96,
            pending_icon_keys: HashSet::new(),
            pending_icon_contexts: HashMap::new(),
            pending_thumbnail_keys: HashSet::new(),
            thumbnail_scheduler: new_thumbnail_scheduler(),
            cache_inspector: None,
            thumbnail_content_stamps: HashMap::new(),
            thumbnail_memory_cache: explorer_jobs::ThumbnailMemoryCache::new(
                usize::from(explorer_model::DEFAULT_THUMBNAIL_CACHE_MEMORY_MB) * 1024 * 1024,
                2_048,
            ),
            thumbnail_requests: HashMap::new(),
            thumbnail_presentations: HashMap::new(),
            preview_thumbnail_key: None,
            preview_content: preview_content::PreviewContentController::default(),
            preview_texture: None,
            preview_thumbnail_failed: false,
            preview_coordinator: explorer_jobs::PreviewCoordinator::new(Duration::from_millis(75)),
            preview_clock: Instant::now(),
            preview_selection_signature: None,
            preview_host_boundary: None,
            navigation_scroll: gpui::ScrollHandle::new(),
            file_scroll: gpui::ScrollHandle::new(),
            file_scroll_tab_id: None,
            inactive_file_scrolls: HashMap::new(),
            tab_scroll: gpui::ScrollHandle::new(),
            file_viewport_width: 0.0,
            pending_file_row_reveal: None,
            file_performance: Arc::new(performance::FileViewPerformanceCounters::default()),
            focus_handle: None,
            breadcrumb_menu_focus: None,
            command_menu_focus: None,
            address_input: None,
            search_input: None,
            rename_input: None,
            bookmark_editor_anchor: None,
            pointer_capture_factory: None,
            pointer_capture: None,
            menu_input_guard: None,
            context_menu_hover: None,
            context_menu_hover_task: None,
            context_menu_initial_directory: None,
            icon_retries: HashMap::new(),
            durable_state_observer: None,
            extension_settings_observer: None,
            durable_window_placement: default_durable_window_placement(),
            session_reset_observer: None,
            broker_retry_observer: None,
            command_prompt_launcher: None,
            bookmark_file_launcher: None,
            live_window_publisher: None,
            handoff_to_file_explorer: None,
            intercepted_tab_source: None,
            tab_transfer: None,
            intercepted_tab_activator: None,
            closed_window_id: 0,
            restore_closed_window: None,
            list_closed_windows: None,
            sftp_address_login: None,
            ftp_address_login: None,
            gdrive_address_login: None,
            network_login: None,
            folder_options_window_observer: None,
            search_engine_probe: None,
            folder_options_applied_observer: None,
            bookmark_editor_window_observer: None,
            bookmark_manager_window_observer: None,
            bookmark_action_window_observer: None,
            bookmark_delete_window_observer: None,
            bookmark_folder_delete_window_observer: None,
            bookmark_folder_editor_window_observer: None,
            remote_properties_window_observer: None,
            remote_symlink_window_observer: None,
            details_column_menu_popup_observer: None,
            transfer_window_observer: None,
            remote_runtime: None,
            pending_remote_selection: None,
            last_window_title: None,
            window_was_active: false,
            navigation_history_release_deadline: None,
            safe_mode_offers: Vec::new(),
            safe_mode_details_expanded: false,
            safe_mode_confirm: None,
            safe_mode_confirmation_error: None,
            extension_ui_pump: None,
            visual_column_runtime: None,
            visual_column_descriptor_enabled: false,
            folder_size_visuals: None,
            folder_size_requested: HashSet::new(),
            folder_size_scan: SnapshotScanCursor::default(),
            folder_size_context: None,
            folder_size_location: None,
            folder_size_display_override: None,
            code_lines_runtimes: Vec::new(),
            code_lines_visuals: Vec::new(),
            code_lines_location: None,
            code_lines_requested: HashSet::new(),
            code_lines_scan: SnapshotScanCursor::default(),
            code_lines_scan_folders: Vec::new(),
            code_lines_display_override: None,
            size_map_runtime: None,
            size_map_visuals: None,
            size_map_visual_context: None,
            size_map_requested: HashSet::new(),
        };
        root.submit_active_location_load();
        root.submit_navigation_icon_loads();
        root
    }

    /// Installs the native pointer-capture adapter supplied by the application composition root.
    pub fn attach_pointer_capture_factory(&mut self, factory: PointerCaptureFactory) {
        self.pointer_capture_factory = Some(factory);
    }

    /// Attaches the app-owned persistence bridge; callbacks receive no GPUI entities or handles.
    pub fn attach_durable_state_observer(
        &mut self,
        observer: DurableStateObserver,
        window: &Window,
        cx: &App,
    ) {
        self.durable_state_observer = Some(observer);
        self.capture_durable_window_placement(window, cx);
        self.notify_durable_state();
    }

    /// Records the final window snapshot, making closed-window order independent
    /// of which window most recently navigated or changed a setting.
    pub fn persist_before_window_close(&mut self, window: &Window, cx: &App) {
        if self
            .tab_transfer
            .as_ref()
            .is_some_and(|state| state.retired)
        {
            return;
        }
        self.capture_durable_window_placement(window, cx);
        self.notify_durable_state();
    }

    pub fn attach_extension_settings_observer(&mut self, observer: ExtensionSettingsObserver) {
        self.extension_settings_observer = Some(observer);
    }

    pub fn configure_extension_desired_states(
        &mut self,
        states: &[(String, bool, Option<String>)],
    ) {
        self.state.configure_extension_desired_states(states);
    }

    /// Attaches the background reset command bridge.
    pub fn attach_session_reset_observer(&mut self, observer: SessionResetObserver) {
        self.session_reset_observer = Some(observer);
    }

    /// Applies the loaded General-page restore preference before user interaction begins.
    pub fn configure_restore_previous_session(&mut self, enabled: bool) {
        self.state.set_restore_previous_session(enabled);
    }

    /// Applies the resolved live locale, durable preference, and Windows-negotiated baseline.
    pub fn configure_locale(
        &mut self,
        locale: explorer_model::AppLocale,
        preference: Option<explorer_model::AppLocale>,
        windows_negotiated: explorer_model::AppLocale,
    ) {
        self.state
            .configure_locale(locale, preference, windows_negotiated);
    }

    pub fn configure_color_theme(&mut self, theme: theme::ColorTheme) {
        self.state.set_color_theme(theme);
        synchronize_theme(&mut self.tokens, &self.state);
    }

    pub fn sync_windows_appearance(&mut self, window: &Window) {
        if self
            .state
            .set_windows_dark(windows_dark_from_appearance(window.appearance()))
        {
            synchronize_theme(&mut self.tokens, &self.state);
        }
    }

    /// Applies system theme changes even while the Explorer window is idle.
    pub fn observe_windows_appearance(&self, window: &mut Window, cx: &mut Context<Self>) {
        cx.observe_window_appearance(window, |root, window, cx| {
            root.sync_windows_appearance(window);
            cx.notify();
        })
        .detach();
    }

    /// Updates the live catalog locale; callers should `cx.notify()` for a redraw.
    pub fn set_locale(&mut self, locale: explorer_model::AppLocale) {
        self.state.set_locale(locale);
    }

    #[must_use]
    pub const fn locale(&self) -> explorer_model::AppLocale {
        self.state.locale()
    }

    #[must_use]
    pub const fn catalog(&self) -> explorer_i18n::Catalog {
        self.state.catalog()
    }

    /// Applies ordered pins loaded by the application-owned session store.
    pub fn configure_quick_access(&mut self, pins: Vec<explorer_model::PersistedQuickAccessPin>) {
        self.state.configure_quick_access(pins);
    }

    pub fn configure_bookmarks(&mut self, bookmarks: explorer_model::Bookmarks) {
        self.state.configure_bookmarks(bookmarks);
        self.submit_bookmark_icon_loads(true);
    }

    pub fn attach_bookmark_file_launcher(&mut self, launcher: BookmarkFileLauncher) {
        self.bookmark_file_launcher = Some(launcher);
    }

    pub fn attach_live_window_publisher(&mut self, publisher: LiveWindowPublisher) {
        self.live_window_publisher = Some(publisher);
        self.publish_live_window();
    }

    pub fn attach_handoff_to_file_explorer(&mut self, handoff: HandoffToFileExplorer) {
        self.handoff_to_file_explorer = Some(handoff);
    }

    /// Attaches the intercepted tab queue and the activation that runs once
    /// the drained tabs are open, so the window comes forward already showing
    /// the requested folder.
    pub fn attach_intercepted_tab_source(
        &mut self,
        source: InterceptedTabSource,
        activator: InterceptedTabActivator,
    ) {
        self.intercepted_tab_source = Some(source);
        self.intercepted_tab_activator = Some(activator);
    }

    fn pump_intercepted_tabs(&mut self) -> bool {
        let Some(source) = self.intercepted_tab_source.clone() else {
            return false;
        };
        let events = source();
        if events.is_empty() {
            return false;
        }
        let mut took_request = false;
        let mut opened = false;
        let mut reused_or_opened = false;
        let mut selected_late = false;
        for event in events {
            match event {
                InterceptedTabEvent::Open {
                    request_id,
                    location,
                    select_item,
                } => {
                    took_request = true;
                    let command = self
                        .state
                        .open_intercepted_tab(location.clone(), select_item);
                    if let Some(request_id) = request_id {
                        self.state.remember_intercepted_tab(request_id, location);
                    }
                    if let Some(command) = command {
                        self.submit_command(command);
                        opened = true;
                    }
                }
                InterceptedTabEvent::LateSelection {
                    request_id,
                    location,
                    item,
                } => {
                    selected_late |= self
                        .state
                        .apply_late_intercepted_selection(request_id, &location, item);
                }
                InterceptedTabEvent::OpenOrReuse {
                    location,
                    select_item,
                } => {
                    took_request = true;
                    reused_or_opened = true;
                    if let Some(command) = self
                        .state
                        .open_or_reuse_intercepted_tab(location, select_item)
                    {
                        self.submit_command(command);
                        opened = true;
                    }
                }
                InterceptedTabEvent::RegisteredSelection { location, item } => {
                    took_request = true;
                    let active_matches = self
                        .state
                        .tabs()
                        .active_tab()
                        .history
                        .current()
                        .is_some_and(|entry| {
                            state::locations_identify_same_child(&entry.location, &location)
                        });
                    let command = if active_matches {
                        self.state.reveal_in_registered_window(location, item)
                    } else {
                        self.state
                            .open_or_reuse_intercepted_tab(location, Some(item))
                    };
                    if let Some(command) = command {
                        self.submit_command(command);
                        opened = true;
                    } else {
                        selected_late = true;
                    }
                }
            }
        }
        if opened {
            self.submit_navigation_icon_loads();
        }
        if opened || reused_or_opened {
            self.publish_live_window();
            self.notify_durable_state();
        }
        if took_request && let Some(activator) = self.intercepted_tab_activator.as_ref() {
            activator();
        }
        opened || reused_or_opened || selected_late
    }

    pub fn attach_closed_window_bridge(
        &mut self,
        current_id: u64,
        restore: ClosedWindowRestore,
        list: ClosedWindowList,
    ) {
        self.closed_window_id = current_id;
        self.restore_closed_window = Some(restore);
        self.list_closed_windows = Some(list);
        self.refresh_closed_windows();
    }

    fn refresh_closed_windows(&mut self) {
        let Some(list) = self.list_closed_windows.clone() else {
            return;
        };
        self.state.set_closed_windows(list());
    }

    fn restore_saved_window(&mut self, id: u64, tab_index: Option<u16>) -> bool {
        if self
            .restore_closed_window
            .as_ref()
            .is_some_and(|restore| restore(id, tab_index))
        {
            self.state.remove_closed_window(id);
            true
        } else {
            false
        }
    }

    pub fn publish_live_window(&self) {
        let Some(publisher) = &self.live_window_publisher else {
            return;
        };
        let (tabs, active) = current_tab_locations(&self.state);
        publisher(tabs, active);
    }

    /// Configures the privacy-safe broker status and its explicit user retry bridge.
    pub fn configure_broker_health(
        &mut self,
        health: state::BrokerUiHealth,
        retry: BrokerRetryObserver,
    ) {
        self.state.set_broker_health(health);
        self.broker_retry_observer = Some(retry);
    }

    /// Installs startup-recovered Safe Mode offers before the first render.
    pub fn configure_safe_mode_offers(
        &mut self,
        offers: Vec<SafeModeOfferV1>,
        confirm: SafeModeConfirmObserverV1,
    ) {
        self.safe_mode_offers = offers;
        self.safe_mode_details_expanded = false;
        self.safe_mode_confirm = Some(confirm);
        self.safe_mode_confirmation_error = None;
    }

    #[must_use]
    pub fn safe_mode_offer_count(&self) -> usize {
        self.safe_mode_offers.len()
    }

    fn confirm_safe_mode_offer(&mut self, presentation_token: u64) {
        let Some(confirm) = self.safe_mode_confirm.as_ref() else {
            return;
        };
        let Some(index) = self
            .safe_mode_offers
            .iter()
            .position(|offer| offer.presentation_token == presentation_token)
        else {
            return;
        };
        match confirm(presentation_token) {
            Ok(()) => {
                self.safe_mode_offers.remove(index);
                self.safe_mode_details_expanded = false;
                self.safe_mode_confirmation_error = None;
            }
            Err(error) => self.safe_mode_confirmation_error = Some(error),
        }
    }

    fn defer_safe_mode_offer(&mut self, presentation_token: u64) {
        self.safe_mode_offers
            .retain(|offer| offer.presentation_token != presentation_token);
        self.safe_mode_details_expanded = false;
        self.safe_mode_confirmation_error = None;
        // Dismiss only the presentation. The host's durable denial is unchanged.
        interaction_log::record_ui_interaction(
            "safe_mode",
            &format!("result=kept_disabled presentation_token={presentation_token}"),
        );
    }

    fn notify_durable_state(&self) -> bool {
        self.publish_live_window();
        if let Some(observer) = &self.durable_state_observer {
            return observer(
                self.state.tabs().clone(),
                self.state.restore_previous_session(),
                self.state.persisted_quick_access(),
                self.state.bookmarks().clone(),
                self.durable_window_placement,
                self.state.locale_preference(),
                self.state
                    .current_color_theme()
                    .persisted_id()
                    .map(str::to_owned),
            );
        }
        false
    }

    fn persist_folder_options_draft(&self) -> bool {
        let Some(observer) = &self.durable_state_observer else {
            return false;
        };
        let Some(draft) = self.state.folder_options() else {
            return false;
        };
        if draft.requires_extension_persist()
            && let Some(extension_observer) = &self.extension_settings_observer
        {
            let desired = self
                .state
                .extensions()
                .iter()
                .zip(draft.extension_enabled.iter().copied())
                .map(|(extension, enabled)| (extension.package_id.to_owned(), enabled))
                .collect();
            if let Err(error) = extension_observer(desired) {
                tracing::warn!(%error, "could not persist extension desired state");
                return false;
            }
        }
        let mut tabs = self.state.tabs().clone();
        tabs.active_tab_mut().view.settings = draft.settings.clone();
        observer(
            tabs,
            draft.restore_previous_session,
            self.state.persisted_quick_access(),
            self.state.bookmarks().clone(),
            self.durable_window_placement,
            draft.locale_choice.to_preference(),
            draft.theme.persisted_id().map(str::to_owned),
        )
    }

    fn capture_durable_window_placement(&mut self, window: &Window, cx: &App) {
        // `WindowOptions::window_bounds` and `Window::window_bounds` use the same
        // restore-coordinate convention. `Window::bounds` is the live global
        // client rectangle on Windows and feeding it back as restore bounds
        // accumulates the non-client frame offset on every restart.
        let window_bounds = window.window_bounds();
        let maximized = matches!(window_bounds, WindowBounds::Maximized(_));
        self.durable_window_placement.normal_bounds = persisted_rect(window_bounds.get_bounds());
        self.durable_window_placement.source_work_area = window.display(cx).map_or_else(
            || persisted_rect(window.bounds()),
            |display| persisted_rect(display.bounds()),
        );
        self.durable_window_placement.source_dpi = u32::from(dpi_from_scale(window.scale_factor()));
        self.durable_window_placement.maximized = maximized;
    }

    fn acquire_pointer_capture(&self, window: &Window) -> Option<Box<dyn PointerCaptureSession>> {
        // Without a factory there is nothing to capture; skip the native handle query.
        let factory = self.pointer_capture_factory.as_ref()?;
        let hwnd =
            pointer_capture::window_handle_value(window).or_else(|| cfg!(test).then_some(0))?;
        factory(hwnd)
    }

    #[allow(
        clippy::too_many_lines,
        reason = "the pump keeps one ordered async service-event lifecycle and its cancellation points auditable"
    )]
    /// Mirrors background work that is not a service request into the busy tracker. Returns
    /// true when the loading bar appeared or disappeared.
    fn sync_busy_indicator(&mut self, now: Instant) -> bool {
        let login = |login: &Option<SftpAddressLoginState>| {
            login
                .as_ref()
                .is_some_and(|login| login.active_request.is_some())
        };
        let tasks = [
            (busy::BusyTask::SftpLogin, login(&self.sftp_address_login)),
            (busy::BusyTask::FtpLogin, login(&self.ftp_address_login)),
            (
                busy::BusyTask::GdriveLogin,
                login(&self.gdrive_address_login),
            ),
            (
                busy::BusyTask::RemoteProperties,
                self.remote_runtime
                    .as_ref()
                    .is_some_and(|runtime| runtime.active_metadata.is_some()),
            ),
            (
                busy::BusyTask::RemoteSymlink,
                self.remote_runtime
                    .as_ref()
                    .is_some_and(|runtime| runtime.active_symlink.is_some()),
            ),
            (busy::BusyTask::Bookmarks, self.bookmark_jobs.is_active()),
            (
                busy::BusyTask::PreviewContent,
                self.preview_content.is_loading(),
            ),
            (
                busy::BusyTask::PreviewHandler,
                matches!(
                    self.preview_coordinator.lifecycle(),
                    explorer_model::PreviewLifecycle::Loading { .. }
                ),
            ),
        ];
        for (task, running) in tasks {
            self.busy.set_task(task, running, now);
        }
        self.busy.needs_repaint(now)
    }

    /// The loading bar to draw now, if any UI work has run longer than 0.5 s.
    pub fn busy_indicator(&self) -> Option<busy::BusyIndicator> {
        self.busy.indicator(Instant::now())
    }

    pub fn start_service_pump(&mut self, window_handle: AnyWindowHandle, cx: &mut Context<Self>) {
        let Some(service) = self.service.clone() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let mut last_namespace_refresh = Instant::now();
            let mut pump_interval = Duration::from_millis(16);
            loop {
                cx.background_executor().timer(pump_interval).await;
                let check_namespace_refresh =
                    last_namespace_refresh.elapsed() >= Duration::from_secs(30);
                let foreground_room = match this.update(cx, |this, cx| {
                    // Each pump owns side effects. Evaluate all of them;
                    // boolean short-circuiting can otherwise starve later
                    // extension views whenever an earlier pump is busy.
                    let extension_changed =
                        extension_ui_pump_due(this.extension_ui_pump.as_mut(), Instant::now());
                    let intercepted_tabs_changed = this.pump_intercepted_tabs();
                    let transferred_tabs_changed = this.pump_window_tab_transfer(window_handle, cx);
                    let sftp_login_changed = this.pump_sftp_address_login();
                    let ftp_login_changed = this.pump_ftp_address_login();
                    let gdrive_login_changed = this.pump_gdrive_address_login();
                    let network_login_changed = this.pump_network_login();
                    let remote_runtime_changed = this.pump_remote_runtime(cx);
                    let visual_column_changed = this.pump_visual_column_runtime();
                    let code_lines_changed = this.pump_code_lines_runtime();
                    let size_map_changed = this.pump_size_map_runtime();
                    let preview_content_changed = this.preview_content.poll();
                    let operation_notice_changed =
                        this.state.operation_notice_needs_repaint(Instant::now());
                    let paste_notice_changed = this.state.expire_paste_notice(Instant::now());
                    let apk_notice_changed = this.state.apk_notice_needs_repaint(Instant::now());
                    let busy_changed = this.sync_busy_indicator(Instant::now());
                    if busy_changed
                        || extension_changed
                        || intercepted_tabs_changed
                        || transferred_tabs_changed
                        || sftp_login_changed
                        || ftp_login_changed
                        || gdrive_login_changed
                        || network_login_changed
                        || remote_runtime_changed
                        || visual_column_changed
                        || code_lines_changed
                        || size_map_changed
                        || preview_content_changed
                        || operation_notice_changed
                        || paste_notice_changed
                        || apk_notice_changed
                    {
                        this.service_pump_last_activity = Instant::now();
                        cx.notify();
                    }
                    this.poll_preview_handler();
                    if check_namespace_refresh {
                        let is_non_path = this
                            .state
                            .tabs()
                            .active_tab()
                            .history
                            .current()
                            .is_some_and(|entry| entry.location.path().is_none());
                        if this.optional_work_allowed(explorer_jobs::QosWorkClass::Maintenance)
                            && is_non_path
                            && let Some(command) = this.state.begin_refresh_navigation()
                        {
                            tracing::debug!("bounded refresh for namespace without notifications");
                            this.submit_command(command);
                        }
                    }
                    FOREGROUND_SERVICE_EVENT_CAPACITY
                        .saturating_sub(this.pending_foreground_events.len())
                }) {
                    Ok(room) => {
                        if check_namespace_refresh {
                            last_namespace_refresh = Instant::now();
                        }
                        room
                    }
                    Err(_) => break,
                };
                let receive_limit =
                    foreground_room.min(explorer_jobs::FrameDrainBudget::DEFAULT_ITEM_LIMIT);
                let mut received_events = Vec::with_capacity(receive_limit);
                let mut disconnected = false;
                while received_events.len() < receive_limit {
                    match service.try_recv() {
                        Ok(Some(event)) => received_events.push(event),
                        Ok(None) => break,
                        Err(error) => {
                            tracing::error!(?error, "Explorer service event endpoint failed");
                            explorer_common::record_process_error_message(
                                explorer_common::ErrorSeverity::Error,
                                "ui",
                                "receive_service_event",
                                &format!("service endpoint: {error:?}"),
                                Some(file!()),
                            );
                            disconnected = true;
                            break;
                        }
                    }
                }
                let mut delegated_actions = Vec::new();
                if this
                    .update(cx, |this, cx| {
                        for event in received_events {
                            this.enqueue_service_event(event);
                        }
                        let budget = this.service_qos.frame_drain_budget();
                        let started = Instant::now();
                        let mut integrated = 0_usize;
                        while budget.admit_next(integrated, started.elapsed()).is_ok() {
                            let Some(event) = this.pop_next_service_event() else {
                                break;
                            };
                            integrated = integrated.saturating_add(1);
                            if !this.accepts_presentation_event(&event) {
                                // A rejected terminal still ends its wait: default-app opens
                                // finish with OperationFinished outside the Operation Center.
                                this.busy.observe_event(&event);
                                this.service_qos.observations_mut().record_stale_result();
                                tracing::debug!(
                                    context = ?event.context(),
                                    "rejected superseded service result at presentation boundary"
                                );
                                continue;
                            }
                            let delegated_action = match &event {
                                explorer_model::ExplorerEvent::ContextMenuFinished {
                                    outcome:
                                        explorer_model::ContextMenuOutcome::Delegated {
                                            command,
                                            target,
                                            ..
                                        },
                                    ..
                                } => Some((*command, target.clone())),
                                _ => None,
                            };
                            let context = event.context().cloned();
                            let terminal = event.is_terminal();
                            let directory_enrichment_terminal = matches!(
                                &event,
                                explorer_model::ExplorerEvent::DirectoryFinished { .. }
                                    | explorer_model::ExplorerEvent::SearchFinished { .. }
                            );
                            let directory_finished = matches!(
                                &event,
                                explorer_model::ExplorerEvent::DirectoryFinished { .. }
                            );
                            let navigation_children = matches!(
                                &event,
                                explorer_model::ExplorerEvent::ChildContainersBatch { .. }
                            );
                            this.observe_service_event(&event);
                            if let explorer_model::ExplorerEvent::DirectoryChanged {
                                changes, ..
                            } = &event
                            {
                                for change in changes {
                                    let id = match change {
                                        explorer_model::DirectoryDelta::Upsert(entry) => &entry.id,
                                        explorer_model::DirectoryDelta::Remove(id) => id,
                                        explorer_model::DirectoryDelta::Overflow => continue,
                                    };
                                    advance_item_overlay_epoch(&mut this.item_overlay_epochs, id);
                                }
                            }
                            if let explorer_model::ExplorerEvent::AncestryBatch {
                                context,
                                segments,
                            } = &event
                            {
                                this.submit_location_icon_loads(
                                    context,
                                    segments.iter().map(|segment| &segment.location),
                                );
                            }
                            if let explorer_model::ExplorerEvent::ShellIconLoaded {
                                payload, ..
                            } = &event
                                && let Some(texture) = shell_icon_texture(payload)
                            {
                                this.remember_loaded_shell_texture(payload, texture);
                            }
                            if let explorer_model::ExplorerEvent::ShellIconLoaded {
                                payload, ..
                            } = &event
                            {
                                this.pending_icon_keys.remove(&payload.key);
                                this.pending_icon_contexts.remove(&payload.key);
                            }
                            if let explorer_model::ExplorerEvent::ShellIconFailed {
                                key,
                                reason,
                                ..
                            } = &event
                            {
                                this.record_icon_failure(key, *reason, Instant::now());
                            }
                            if let explorer_model::ExplorerEvent::ThumbnailFinished {
                                key,
                                outcome,
                                context,
                            } = &event
                            {
                                let presentation = this.thumbnail_presentations.remove(key);
                                let admit_presentation =
                                    presentation.as_ref().is_some_and(|value| {
                                        this.thumbnail_presentation_is_current(key, value, context)
                                    });
                                this.pending_thumbnail_keys.remove(key);
                                let _ = this.thumbnail_scheduler.complete(key);
                                this.thumbnail_requests.remove(key);
                                if let explorer_model::ThumbnailTerminal::Ready { pixels, .. } =
                                    outcome
                                {
                                    let _ = this
                                        .thumbnail_memory_cache
                                        .insert(key.clone(), Arc::new(pixels.clone()));
                                }
                                let current_preview = this.preview_thumbnail_key.as_ref()
                                    == Some(key)
                                    && this.state.column_preview_open()
                                    && this.state.preview_target_matches(&key.item_id)
                                    && this.state.tabs().active_tab().generation.value()
                                        == key.source_generation;
                                if current_preview {
                                    match outcome {
                                        explorer_model::ThumbnailTerminal::Ready {
                                            pixels, ..
                                        } => {
                                            this.preview_texture = thumbnail_texture(pixels);
                                            this.preview_thumbnail_failed =
                                                this.preview_texture.is_none();
                                        }
                                        explorer_model::ThumbnailTerminal::Compressed {
                                            raster,
                                            ..
                                        } => {
                                            this.preview_texture = bc7_texture(raster);
                                            this.preview_thumbnail_failed =
                                                this.preview_texture.is_none();
                                        }
                                        explorer_model::ThumbnailTerminal::Fallback(_)
                                        | explorer_model::ThumbnailTerminal::Failed(_) => {
                                            this.preview_texture = None;
                                            this.preview_thumbnail_failed = true;
                                        }
                                    }
                                }
                                if let (
                                    Some(presentation),
                                    explorer_model::ThumbnailTerminal::Ready { pixels, .. },
                                ) = (presentation.clone(), outcome)
                                    && admit_presentation
                                    && let Some(texture) = thumbnail_texture(pixels)
                                {
                                    this.shell_icons.insert_thumbnail(&presentation, texture);
                                }
                                if let (
                                    Some(presentation),
                                    explorer_model::ThumbnailTerminal::Compressed {
                                        raster, ..
                                    },
                                ) = (presentation, outcome)
                                    && admit_presentation
                                    && let Some(texture) = bc7_texture(raster)
                                {
                                    this.shell_icons.insert_thumbnail(&presentation, texture);
                                }
                                let scheduler = this.thumbnail_scheduler.stats();
                                let cache = this.thumbnail_memory_cache.stats();
                                let icons = this.shell_icons.stats();
                                tracing::debug!(
                                    queued = scheduler.queued_unique,
                                    queue_capacity = scheduler.queue_capacity,
                                    active = scheduler.active_unique,
                                    concurrency_limit = scheduler.concurrency_limit,
                                    consumers = scheduler.consumers,
                                    decoded_in_flight_bytes = scheduler.decoded_in_flight_bytes,
                                    decoded_byte_limit = scheduler.decoded_byte_limit,
                                    cancellations = scheduler.cancellations,
                                    cache_entries = cache.entries,
                                    cache_entry_budget = cache.entry_budget,
                                    cache_bytes = cache.current_bytes,
                                    cache_byte_budget = cache.byte_budget,
                                    cache_hits = cache.hits,
                                    cache_misses = cache.misses,
                                    cache_evictions = cache.evictions,
                                    icon_entries = icons.entries,
                                    icon_entry_budget = icons.entry_budget,
                                    icon_bytes = icons.current_bytes,
                                    icon_byte_budget = icons.byte_budget,
                                    thumbnail_texture_bytes = icons.thumbnail_bytes,
                                    thumbnail_texture_byte_budget = icons.thumbnail_byte_budget,
                                    icon_hits = icons.hits,
                                    icon_misses = icons.misses,
                                    icon_negative_hits = icons.negative_hits,
                                    icon_evictions = icons.evictions,
                                    icon_stale_rejections = icons.stale_rejections,
                                    "thumbnail performance snapshot"
                                );
                                this.pump_thumbnail_scheduler();
                            }
                            if let explorer_model::ExplorerEvent::PreviewHostFinished {
                                outcome,
                                ..
                            } = &event
                            {
                                this.apply_preview_host_terminal(outcome);
                            }
                            let ancestry = match &event {
                                explorer_model::ExplorerEvent::LocationResolved {
                                    context,
                                    metadata,
                                } => Some((context.clone(), metadata.descriptor.clone())),
                                _ => None,
                            };
                            let active_search_scope_changed = matches!(
                                &event,
                                explorer_model::ExplorerEvent::LocationResolved {
                                    context,
                                    ..
                                } if context.tab_id == this.state.tabs().active_tab_id()
                            );
                            // Capture the affected navigation parents before watcher recovery
                            // advances the tab generation. The replacement tree requests are
                            // created afterwards so they share the refreshed generation.
                            let navigation_reconciliation =
                                this.state.navigation_reconciliation_targets(&event);
                            let recovery = this.state.watcher_recovery_command(&event);
                            let navigation_recovery = this
                                .state
                                .begin_navigation_reconciliation(navigation_reconciliation);
                            let refresh_after_action =
                                this.state.service_event_requires_active_refresh(&event);
                            let network_login = this.state.network_login_request(&event);
                            let extension_operation_finished = matches!(
                                &event,
                                explorer_model::ExplorerEvent::OperationFinished { .. }
                            );
                            this.busy.observe_event(&event);
                            let outcome = this.state.apply_service_event(event);
                            this.restore_menu_input_if_closed();
                            if let Some(row_index) = this.state.take_leave_selection_reveal() {
                                this.pending_file_row_reveal = Some(row_index);
                            }
                            if outcome == explorer_model::WindowEventOutcome::Applied
                                && extension_operation_finished
                            {
                                this.continue_extension_file_operation_batch();
                            }
                            if outcome == explorer_model::WindowEventOutcome::IgnoredStale {
                                this.service_qos.observations_mut().record_stale_result();
                            }
                            if outcome == explorer_model::WindowEventOutcome::Applied
                                && active_search_scope_changed
                                && matches!(
                                    this.state.tabs().active_tab().search,
                                    explorer_model::TabSearchState::Idle
                                )
                            {
                                // GPUI's editable text element retains its original
                                // placeholder with the input entity. Recreate an empty idle
                                // input when the committed location changes so the visible
                                // Explorer search scope follows the new folder immediately.
                                this.reset_search_input(String::new(), cx);
                            }
                            if outcome == explorer_model::WindowEventOutcome::Applied
                                && directory_enrichment_terminal
                            {
                                // The directory reducer now owns the complete sorted snapshot.
                                // Seed its visible icon/thumbnail pipeline immediately instead
                                // of waiting for a later ScrollHandle layout callback to cause
                                // another render. This is especially important when the first
                                // rows are folders and lower visible file rows need extension
                                // icons or thumbnails.
                                this.resume_visual_refinement();
                            }
                            if outcome == explorer_model::WindowEventOutcome::Applied
                                && directory_finished
                            {
                                let _ = this.apply_pending_remote_selection();
                            }
                            if outcome == explorer_model::WindowEventOutcome::Applied
                                && let Some(action) = delegated_action
                            {
                                delegated_actions.push(action);
                            }
                            if outcome == explorer_model::WindowEventOutcome::Applied
                                && navigation_children
                            {
                                this.submit_navigation_icon_loads();
                            }
                            tracing::debug!(
                                ?context,
                                ?outcome,
                                terminal,
                                "Explorer UI applied service event"
                            );
                            if outcome == explorer_model::WindowEventOutcome::Applied
                                && ancestry.is_some()
                            {
                                this.notify_durable_state();
                            }
                            if let Some(command) = recovery {
                                this.submit_command(command);
                            }
                            if let Some(command) = this.state.take_pending_lock_recovery_command() {
                                this.submit_command(command);
                            }
                            if this.state.take_lock_owner_column_refresh()
                                && let Some(command) = this.begin_user_refresh()
                            {
                                this.submit_command(command);
                            }
                            if let Some(command) = this.state.take_pending_context_menu_command() {
                                this.submit_command(command);
                            }
                            // Reconciliation targets were validated before applying the event.
                            // DirectoryChanged is intentionally `IgnoredUnrelated` by the tab
                            // reducer, but its navigation-tree reload must still be submitted.
                            for command in navigation_recovery {
                                this.submit_command(command);
                            }
                            if outcome == explorer_model::WindowEventOutcome::Applied
                                && refresh_after_action
                                && let Some(command) = this.state.begin_refresh_navigation()
                            {
                                this.submit_command(command);
                                for command in this.state.plan_column_refresh_after_mutation() {
                                    this.submit_command(command);
                                }
                            }
                            if let Some(command) = this.state.take_pending_column_repair() {
                                this.submit_command(command);
                            }
                            if let Some(command) = this.state.take_pending_column_cycle_navigation()
                            {
                                this.submit_command(command);
                            }
                            if outcome == explorer_model::WindowEventOutcome::Applied
                                && let Some((source, location)) = ancestry
                                && let Some(command) =
                                    this.state.begin_ancestry_request(&source, location)
                            {
                                this.submit_command(command);
                            }
                            if outcome == explorer_model::WindowEventOutcome::Applied
                                && let Some(login) = network_login
                            {
                                this.begin_network_login(login);
                            }
                        }
                        let deferred = this.pending_service_event_count();
                        let exhausted = deferred > 0
                            && budget.admit_next(integrated, started.elapsed()).is_err();
                        this.service_delivery
                            .record_drain(integrated, deferred, exhausted);
                        match this
                            .service_qos
                            .observe_pressure(explorer_jobs::PressureSample::new(
                                deferred,
                                budget.item_limit(),
                                exhausted,
                            )) {
                            explorer_jobs::DegradationTransition::Recovered { from, to } => {
                                tracing::debug!(
                                    ?from,
                                    ?to,
                                    deferred,
                                    "UI result-delivery degradation recovery"
                                );
                                this.recover_discarded_enrichment();
                                if from.sheds(explorer_jobs::QosWorkClass::VisualRefinement)
                                    && !to.sheds(explorer_jobs::QosWorkClass::VisualRefinement)
                                {
                                    this.resume_visual_refinement();
                                }
                            }
                            explorer_jobs::DegradationTransition::Degraded { from, to } => {
                                tracing::debug!(
                                    ?from,
                                    ?to,
                                    deferred,
                                    "UI result-delivery degradation transition"
                                );
                            }
                            explorer_jobs::DegradationTransition::Unchanged(_) => {}
                        }
                        if deferred == 0 && this.enrichment_retry_needed {
                            this.recover_discarded_enrichment();
                        }
                        let retry_icons = this.wake_icon_retries(Instant::now());
                        if retry_icons {
                            this.submit_navigation_icon_loads();
                        }
                        if retry_icons || integrated > 0 {
                            this.service_pump_last_activity = Instant::now();
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
                if !delegated_actions.is_empty() {
                    let Some(root) = window_handle.downcast::<ExplorerRoot>() else {
                        break;
                    };
                    for (command, target) in delegated_actions {
                        if root
                            .update(cx, |this, window, cx| {
                                if command == explorer_model::ContextMenuHostCommand::Properties {
                                    let (owner_window, _, _) = chrome::context_menu_coordinates(
                                        gpui::point(px(0.0), px(0.0)),
                                        window,
                                    );
                                    if let Some(command) = this
                                        .state
                                        .begin_properties_request_for_target(owner_window, target)
                                    {
                                        this.submit_command(command);
                                    }
                                } else if this.state.restore_context_target_selection(&target) {
                                    this.handle_action(
                                        action_for_host_context_command(command),
                                        ActionSource::Programmatic,
                                        window,
                                        cx,
                                    );
                                }
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                }
                let next_interval = this.update(cx, |this, cx| {
                    let has_external_cue = matches!(
                        this.state.drag_session().state(),
                        explorer_model::DragSessionState::Dragging {
                            target: Some(_),
                            ..
                        }
                    );
                    if has_external_cue && !cx.has_active_drag() {
                        this.state.clear_external_drag();
                        cx.notify();
                    }
                    service_pump_interval(
                        this.service_pump_last_activity,
                        Instant::now(),
                        this.pending_service_event_count(),
                    )
                });
                match next_interval {
                    Ok(interval) => pump_interval = interval,
                    Err(_) => break,
                }
                if disconnected {
                    break;
                }
            }
        })
        .detach();
    }

    /// Connects the production GPUI key-dispatch tree to the native window focus owner.
    pub fn attach_focus_handle(&mut self, focus_handle: gpui::FocusHandle) {
        self.focus_handle = Some(focus_handle);
    }

    pub fn attach_text_inputs(&mut self, cx: &mut Context<Self>) {
        self.breadcrumb_menu_focus = Some(cx.focus_handle());
        self.command_menu_focus = Some(cx.focus_handle());
        self.reset_address_input(self.state.address_draft().to_owned(), cx);
        self.reset_search_input(String::new(), cx);
    }

    fn reset_search_input(&mut self, value: String, cx: &mut Context<Self>) {
        let search = cx.new(|cx| EditableTextState::new(StringStorage::from(value), cx));
        cx.subscribe(&search, |this, input, _: &TextChanged, cx| {
            if this.state.focused_surface() != focus::FocusSurface::Search {
                this.state.begin_search_editing();
                this.state.focus(focus::FocusSurface::Search);
            }
            let value = input.read(cx).as_str().to_owned();
            tracing::info!(
                input_surface = "Search",
                utf8_bytes = value.len(),
                characters = value.chars().count(),
                contains_cjk = value
                    .chars()
                    .any(|character| ('\u{3400}'..='\u{9fff}').contains(&character)),
                "Editable input changed"
            );
            if let Some(command) = this.state.update_active_search_text(value) {
                this.submit_command(command);
            }
            cx.notify();
        })
        .detach();
        self.search_input = Some(search);
    }

    fn reset_address_input(&mut self, value: String, cx: &mut Context<Self>) {
        let address = cx.new(|cx| EditableTextState::new(StringStorage::from(value), cx));
        cx.subscribe(&address, |this, input, _: &TextChanged, cx| {
            if this.state.focused_surface() == focus::FocusSurface::AddressBar {
                let value = input.read(cx).as_str().to_owned();
                let _ = this.state.update_address_edit_input(value);
                cx.notify();
            }
        })
        .detach();
        self.address_input = Some(address);
    }

    fn reset_rename_input(
        &mut self,
        value: String,
        selection: std::ops::Range<usize>,
        cx: &mut Context<Self>,
    ) {
        let rename = cx.new(|cx| EditableTextState::new(StringStorage::from(value), cx));
        cx.subscribe(&rename, |this, input, _: &TextChanged, cx| {
            if this.state.rename_editor().is_some() {
                let _ = this
                    .state
                    .update_inline_rename(input.read(cx).as_str().to_owned());
                cx.notify();
            }
        })
        .detach();
        rename.update(cx, |input, cx| {
            input.move_to(selection.start, cx);
            input.select_to(selection.end, cx);
        });
        self.rename_input = Some(rename);
    }

    fn present_bookmark_editor_window(&mut self, cx: &mut Context<Self>) {
        let Some(snapshot) = self.bookmark_editor_window_snapshot() else {
            return;
        };
        let opened = self
            .bookmark_editor_window_observer
            .clone()
            .is_some_and(|observer| observer(snapshot, cx));
        if !opened {
            self.state.cancel_bookmark_editor();
            self.state
                .set_bookmark_notice(self.catalog().t("status-bookmark-editor-window-failed"));
        }
    }

    fn present_bookmark_manager_window(&mut self, cx: &mut Context<Self>) {
        let snapshot = self.bookmark_manager_window_snapshot();
        let opened = self
            .bookmark_manager_window_observer
            .clone()
            .is_some_and(|observer| observer(snapshot, cx));
        if !opened {
            self.state
                .set_bookmark_notice(self.catalog().t("status-bookmark-manager-window-failed"));
        }
    }

    fn present_bookmark_folder_editor_window(&mut self, cx: &mut Context<Self>) {
        let Some(snapshot) = self.bookmark_folder_editor_window_snapshot() else {
            return;
        };
        let opened = self
            .bookmark_folder_editor_window_observer
            .clone()
            .is_some_and(|observer| observer(snapshot, cx));
        if !opened {
            self.state.cancel_bookmark_folder_editor();
            self.state.set_bookmark_notice(
                self.catalog()
                    .t("status-bookmark-folder-editor-window-failed"),
            );
        }
    }

    fn submit_active_location_load(&mut self) {
        let Some(command) = self.state.begin_active_location_load() else {
            return;
        };
        self.submit_command(command);
    }

    fn submit_idle_active_location_load(&mut self) {
        let Some(command) = self.state.begin_idle_active_location_load() else {
            return;
        };
        self.submit_command(command);
    }

    fn remember_loaded_shell_texture(
        &mut self,
        payload: &explorer_model::ShellIconPayload,
        texture: Arc<RenderImage>,
    ) {
        let key = &payload.key;
        self.icon_retries.remove(key);
        // The cache discards a location's generations when its last texture leaves. Check the
        // current window epochs here so a late response cannot repopulate it with stale pixels.
        let stale_association = !unversioned_navigation_icon(key)
            && key.association_generation < self.icon_epochs.association();
        let stale_overlay = key.item_id.as_ref().is_some_and(|item| {
            let current = self
                .item_overlay_epochs
                .get(item)
                .copied()
                .unwrap_or_else(|| self.icon_epochs.overlay());
            key.overlay_generation < current
        });
        if stale_association || stale_overlay {
            self.pending_base_icons.remove(key);
            self.pending_visible_bases.remove(key);
            self.shell_icons.stale_rejections = self.shell_icons.stale_rejections.saturating_add(1);
            return;
        }
        self.shell_icons.track_atlas_image(&texture);
        if let Some(base_key) = self.pending_base_icons.remove(&payload.key) {
            self.base_icons
                .insert(base_key, Arc::clone(&texture), icon_payload_hash(payload));
            if !navigation_pane::is_generic_breadcrumb_folder_icon_key(&payload.key) {
                return;
            }
        } else if let Some(base_key) = self.pending_visible_bases.remove(&payload.key)
            && self.base_icons.hashes.get(&base_key) == Some(&icon_payload_hash(payload))
        {
            self.remember_negative_icon(payload.key.clone());
            return;
        }
        self.shell_icons.insert(&payload.key, texture);
    }

    fn submit_navigation_icon_loads(&mut self) {
        let tab = self.state.tabs().active_tab();
        let theme = match self.tokens.theme.mode {
            ThemeMode::Light => explorer_model::ShellIconTheme::Light,
            ThemeMode::Dark => explorer_model::ShellIconTheme::Dark,
        };
        let tab_id = tab.id;
        let generation = tab.generation;
        let allow_prefetch = self.optional_work_allowed(explorer_jobs::QosWorkClass::Prefetch);
        let keys = navigation_pane::windows_navigation_items_with_pins(
            self.state.catalog(),
            self.state.quick_access_navigation_pins(),
        )
        .into_iter()
        .filter_map(|item| item.icon_location)
        .chain(self.state.navigation_icon_locations())
        .chain(
            self.state
                .tabs()
                .tabs()
                .iter()
                .filter(|candidate| allow_prefetch || candidate.id == tab_id)
                .filter_map(|tab| tab.history.current().map(|entry| entry.location.clone())),
        )
        .filter(|location| !is_remote_virtual_location(location))
        .map(|location| navigation_pane::shell_icon_key(&location, theme, self.shell_icon_dpi))
        .chain(std::iter::once(
            navigation_pane::generic_breadcrumb_folder_icon_key(
                theme,
                self.shell_icon_dpi,
                self.icon_epochs.association(),
            ),
        ))
        .collect::<HashSet<_>>();
        for key in keys {
            if self.shell_icons.entries.contains_key(&key)
                || self.icon_retry_waiting(&key)
                || self.negative_icon_keys.contains(&key)
                || !self.pending_icon_keys.insert(key.clone())
            {
                continue;
            }
            let context = explorer_model::RequestContext::new(tab_id, generation);
            self.pending_icon_contexts
                .insert(key.clone(), context.clone());
            let submitted = self.submit_command(explorer_model::ExplorerCommand::LoadShellIcon {
                context,
                key: key.clone(),
            });
            if !submitted {
                self.pending_icon_keys.remove(&key);
                self.pending_icon_contexts.remove(&key);
                self.request_enrichment_retry();
            }
        }
        self.submit_bookmark_icon_loads(true);
    }

    fn submit_bookmark_icon_loads(&mut self, retry_failures: bool) {
        let tab = self.state.tabs().active_tab();
        let context = explorer_model::RequestContext::new(tab.id, tab.generation);
        let theme = match self.tokens.theme.mode {
            ThemeMode::Light => explorer_model::ShellIconTheme::Light,
            ThemeMode::Dark => explorer_model::ShellIconTheme::Dark,
        };
        let locations = self.state.bookmark_shell_locations();
        if retry_failures {
            self.negative_icon_keys.retain(|key| {
                key.item_id.is_some() || !locations.iter().any(|location| location == &key.location)
            });
            self.negative_icon_order
                .retain(|key| self.negative_icon_keys.contains(key));
        }
        let eligible = locations
            .iter()
            .filter(|location| {
                retry_failures
                    || self.negative_icon_keys.is_empty()
                    || !self
                        .negative_icon_keys
                        .contains(&navigation_pane::shell_icon_key(
                            location,
                            theme,
                            self.shell_icon_dpi,
                        ))
            })
            .collect::<Vec<_>>();
        self.submit_location_icon_loads(&context, eligible);
    }

    pub(crate) fn bookmark_shell_icon_snapshot(
        &self,
    ) -> (HashMap<explorer_model::ShellIconKey, Arc<RenderImage>>, u16) {
        let theme = match self.tokens.theme.mode {
            ThemeMode::Light => explorer_model::ShellIconTheme::Light,
            ThemeMode::Dark => explorer_model::ShellIconTheme::Dark,
        };
        let mut textures = HashMap::new();
        for location in self.state.bookmark_shell_locations().iter() {
            if let Some((key, texture)) = self.shell_icons.peek_compatible_navigation_icon(
                location,
                theme,
                self.shell_icon_dpi,
            ) {
                textures.insert(key, texture);
            }
        }
        if let Some((key, texture)) = self
            .shell_icons
            .peek_generic_folder(theme, self.shell_icon_dpi)
        {
            textures.insert(key, texture);
        }
        (textures, self.shell_icon_dpi)
    }

    fn submit_file_icon_loads(
        &mut self,
        directory_context: &explorer_model::RequestContext,
        entries: &[explorer_model::FileEntry],
    ) {
        self.submit_listed_icon_loads(directory_context, &entries.iter().collect::<Vec<_>>());
    }

    fn submit_listed_icon_loads(
        &mut self,
        directory_context: &explorer_model::RequestContext,
        entries: &[&explorer_model::FileEntry],
    ) {
        let view_settings = self
            .state
            .tabs()
            .tabs()
            .iter()
            .find(|tab| tab.id == directory_context.tab_id)
            .map_or_else(explorer_model::ViewSettings::default, |tab| {
                tab.view.settings.clone()
            });
        let always_show_icons = self
            .state
            .tabs()
            .tabs()
            .iter()
            .find(|tab| tab.id == directory_context.tab_id)
            .is_some_and(|tab| tab.view.settings.always_show_icons);
        let logical_size = navigation_pane::view_icon_logical_size_for_settings(&view_settings);
        let (visible_icon_budget, base_icon_budget) = icon_cache_byte_budgets(&view_settings);
        self.shell_icons.set_byte_budget(visible_icon_budget);
        self.base_icons.set_byte_budget(base_icon_budget);
        let thumbnail_byte_budget = thumbnail_pixel_cache_byte_budget(&view_settings);
        self.shell_icons
            .set_thumbnail_byte_budget(thumbnail_byte_budget);
        self.thumbnail_memory_cache
            .set_byte_budget(thumbnail_byte_budget);
        self.thumbnail_scheduler
            .set_decoded_byte_limit(thumbnail_byte_budget);
        gpui::set_compressed_gpu_cache_limits(
            u64::from(view_settings.cache_budgets.icon_gpu_mb) * 1024 * 1024,
            u64::from(view_settings.cache_budgets.thumbnail_gpu_mb) * 1024 * 1024,
        );
        let theme = match self.tokens.theme.mode {
            ThemeMode::Light => explorer_model::ShellIconTheme::Light,
            ThemeMode::Dark => explorer_model::ShellIconTheme::Dark,
        };
        let generation = directory_context.generation.value();
        let association_epoch = self.icon_epochs.association();
        let (thumbnail_mode, policy_thumbnail_size) =
            explorer_model::view_mode_thumbnail_policy(view_settings.mode);
        let thumbnail_logical_size = policy_thumbnail_size.max(logical_size);
        let thumbnail_physical_size =
            thumbnail_physical_size(thumbnail_logical_size, self.shell_icon_dpi);
        let visible_ids = entries
            .iter()
            .map(|entry| entry.id.clone())
            .collect::<HashSet<_>>();
        let current_shell_keys = entries
            .iter()
            .filter(|entry| !is_remote_virtual_location(&entry.location))
            .map(|entry| {
                let mut key = file_icon_cache_key(
                    entry,
                    theme,
                    self.shell_icon_dpi,
                    logical_size,
                    association_epoch,
                );
                key.overlay_generation = self
                    .item_overlay_epochs
                    .get(&entry.id)
                    .copied()
                    .unwrap_or_else(|| self.icon_epochs.overlay());
                key
            })
            .collect::<HashSet<_>>();
        self.pending_icon_keys.retain(|key| {
            key.item_id.is_none()
                || current_shell_keys.contains(key)
                    && self.pending_icon_contexts.get(key).is_some_and(|context| {
                        context.tab_id == directory_context.tab_id
                            && context.generation == directory_context.generation
                    })
        });
        self.pending_icon_contexts
            .retain(|key, _| self.pending_icon_keys.contains(key));
        self.pending_visible_bases.retain(|key, _| {
            key.item_id
                .as_ref()
                .is_some_and(|item_id| visible_ids.contains(item_id))
        });
        // Navigation/breadcrumb icons share the cache but not the visible file viewport budget.
        // Counting their item-less keys here can permanently starve the first on-screen file
        // icons after an expanded drive submits a large child tree.
        let pending_visible_files = self
            .pending_icon_keys
            .iter()
            .filter(|key| current_shell_keys.contains(*key))
            .count();
        let remaining_shell = FILE_VIEWPORT_ICON_REQUEST_CAP.saturating_sub(pending_visible_files);
        let desired_thumbnail_keys =
            if thumbnail_mode == explorer_model::ThumbnailMode::Thumbnail && !always_show_icons {
                entries
                    .iter()
                    .filter(|entry| namespace_thumbnail_supported(entry))
                    .map(|entry| explorer_model::ThumbnailRequestKey {
                        item_id: entry.id.clone(),
                        physical_size: thumbnail_physical_size,
                        dpi: self.shell_icon_dpi,
                        mode: thumbnail_mode,
                        source_generation: generation,
                        theme,
                        association_generation: association_epoch,
                        overlay_generation: self
                            .item_overlay_epochs
                            .get(&entry.id)
                            .copied()
                            .unwrap_or_else(|| self.icon_epochs.overlay()),
                    })
                    .collect::<HashSet<_>>()
            } else {
                HashSet::new()
            };
        let stale = self
            .thumbnail_requests
            .iter()
            .filter(|(key, (_, _, consumer))| {
                consumer.tab_id == directory_context.tab_id
                    && self.preview_thumbnail_key.as_ref() != Some(*key)
                    && (consumer.generation != directory_context.generation
                        || !desired_thumbnail_keys.contains(*key))
            })
            .map(|(key, (_, _, consumer))| (key.clone(), *consumer))
            .collect::<Vec<_>>();
        for (key, consumer) in stale {
            let _ = self.thumbnail_scheduler.cancel_consumer(&key, consumer);
            self.thumbnail_requests.remove(&key);
            self.pending_thumbnail_keys.remove(&key);
            self.thumbnail_presentations.remove(&key);
        }
        let mut pending_base_classes = self
            .pending_base_icons
            .values()
            .cloned()
            .collect::<HashSet<_>>();
        for entry in entries.iter().take(FILE_VIEWPORT_ICON_REQUEST_CAP) {
            if is_remote_virtual_location(&entry.location) {
                continue;
            }
            let representative = navigation_pane::file_icon_key_for_size(
                entry,
                theme,
                self.shell_icon_dpi,
                logical_size,
            );
            let base_key = explorer_model::base_icon_key(
                entry,
                representative.size_bucket,
                self.shell_icon_dpi,
                theme,
                association_epoch,
            );
            if !uses_shared_base_icon(&base_key.class) {
                continue;
            }
            if self.base_icons.entries.contains_key(&base_key)
                || self.failed_base_icons.contains(&base_key)
                || !pending_base_classes.insert(base_key.clone())
            {
                continue;
            }
            let Some(base_location) = base_icon_request_location(&base_key.class) else {
                continue;
            };
            let mut request_key = representative;
            request_key.item_id = None;
            request_key.location = base_location;
            request_key.association_generation = association_epoch;
            request_key.overlay_generation = 0;
            if self.icon_retry_waiting(&request_key) {
                continue;
            }
            if self.submit_command(explorer_model::ExplorerCommand::LoadShellIcon {
                context: directory_context.clone(),
                key: request_key.clone(),
            }) {
                self.pending_icon_keys.insert(request_key.clone());
                self.pending_icon_contexts
                    .insert(request_key.clone(), directory_context.clone());
                self.pending_base_icons.insert(request_key, base_key);
            } else {
                self.request_enrichment_retry();
            }
        }
        let mut keys = Vec::with_capacity(remaining_shell);
        for entry in entries.iter().take(FILE_VIEWPORT_ICON_REQUEST_CAP) {
            if is_remote_virtual_location(&entry.location) {
                continue;
            }
            if keys.len() == remaining_shell {
                break;
            }
            let presentation = navigation_pane::file_icon_key_for_size(
                entry,
                theme,
                self.shell_icon_dpi,
                logical_size,
            );
            let base_key = explorer_model::base_icon_key(
                entry,
                presentation.size_bucket,
                self.shell_icon_dpi,
                theme,
                association_epoch,
            );
            let shared_base = uses_shared_base_icon(&base_key.class);
            // Ordinary type icons are final, not a placeholder that needs one Shell
            // extraction per row. Keep individual artwork and overlay refinements
            // only where the item can actually have them.
            let individual = self.state.tortoise_git_available()
                || !shared_base
                || entry.metadata.filesystem_attributes & (0x1 | 0x4 | 0x400) != 0
                || self.item_overlay_epochs.contains_key(&entry.id)
                || self.icon_epochs.overlay() > 0;
            if shared_base && !individual && !self.failed_base_icons.contains(&base_key) {
                continue;
            }
            if shared_base
                && !self.base_icons.entries.contains_key(&base_key)
                && !self.failed_base_icons.contains(&base_key)
            {
                continue;
            }
            let mut key = file_icon_cache_key(
                entry,
                theme,
                self.shell_icon_dpi,
                logical_size,
                association_epoch,
            );
            key.overlay_generation = self
                .item_overlay_epochs
                .get(&entry.id)
                .copied()
                .unwrap_or_else(|| self.icon_epochs.overlay());
            if self.negative_icon_keys.contains(&key) {
                self.shell_icons.record_negative_hit();
                continue;
            }
            if self.icon_retry_waiting(&key) {
                continue;
            }
            keys.push((
                key,
                (shared_base && self.base_icons.entries.contains_key(&base_key))
                    .then_some(base_key),
            ));
        }
        for (key, base_key) in keys {
            if self.shell_icons.entries.contains_key(&key)
                || !self.pending_icon_keys.insert(key.clone())
            {
                continue;
            }
            let context = explorer_model::RequestContext::new(
                directory_context.tab_id,
                directory_context.generation,
            );
            self.pending_icon_contexts
                .insert(key.clone(), context.clone());
            let submitted = self.submit_command(explorer_model::ExplorerCommand::LoadShellIcon {
                context,
                key: key.clone(),
            });
            if !submitted {
                self.pending_icon_keys.remove(&key);
                self.pending_icon_contexts.remove(&key);
                self.request_enrichment_retry();
            } else if let Some(base_key) = base_key {
                self.pending_visible_bases.insert(key, base_key);
            }
        }
        if thumbnail_mode == explorer_model::ThumbnailMode::Thumbnail && !always_show_icons {
            let admission_cap =
                thumbnail_admission_cap(thumbnail_byte_budget, thumbnail_physical_size);
            self.admit_visible_thumbnails_ahead_of_overscan(
                directory_context,
                entries,
                &desired_thumbnail_keys,
                admission_cap,
            );
            let pending_visible_thumbnails = self
                .pending_thumbnail_keys
                .iter()
                .filter(|key| desired_thumbnail_keys.contains(*key))
                .count();
            let remaining_thumbnails = admission_cap.saturating_sub(pending_visible_thumbnails);
            let mut admitted = 0;
            let mut withheld = false;
            for entry in entries
                .iter()
                .filter(|entry| namespace_thumbnail_supported(entry))
            {
                let overlay_generation = self
                    .item_overlay_epochs
                    .get(&entry.id)
                    .copied()
                    .unwrap_or_else(|| self.icon_epochs.overlay());
                let key = explorer_model::ThumbnailRequestKey {
                    item_id: entry.id.clone(),
                    physical_size: thumbnail_physical_size,
                    dpi: self.shell_icon_dpi,
                    mode: thumbnail_mode,
                    source_generation: generation,
                    theme,
                    association_generation: association_epoch,
                    overlay_generation,
                };
                let mut presentation = file_icon_cache_key(
                    entry,
                    theme,
                    self.shell_icon_dpi,
                    logical_size,
                    association_epoch,
                );
                presentation.overlay_generation = overlay_generation;
                let stamp = thumbnail_content_stamp(entry);
                let content_changed = self
                    .thumbnail_content_stamps
                    .get(&entry.id)
                    .is_some_and(|known| *known != stamp);
                if content_changed {
                    self.drop_item_thumbnail(&entry.id);
                }
                self.thumbnail_content_stamps
                    .insert(entry.id.clone(), stamp);
                if !content_changed
                    && (self.shell_icons.has_thumbnail_presentation(&presentation)
                        || self.thumbnail_memory_cache.contains(&key)
                        || self.pending_thumbnail_keys.contains(&key))
                {
                    if self.thumbnail_memory_cache.contains(&key)
                        && !self.shell_icons.has_thumbnail_presentation(&presentation)
                        && let Some(pixels) = self.thumbnail_memory_cache.get(&key)
                        && let Some(texture) = thumbnail_texture(&pixels)
                    {
                        self.shell_icons.insert_thumbnail(&presentation, texture);
                    }
                    continue;
                }
                if admitted == remaining_thumbnails {
                    withheld = true;
                    break;
                }
                if !self.pending_thumbnail_keys.insert(key.clone()) {
                    continue;
                }
                admitted = admitted.saturating_add(1);
                self.thumbnail_presentations
                    .insert(key.clone(), presentation);
                let consumer = explorer_model::ThumbnailConsumer {
                    tab_id: directory_context.tab_id,
                    generation: directory_context.generation,
                    size_generation: u64::from(thumbnail_physical_size),
                };
                let outcome = self.thumbnail_scheduler.submit(
                    key.clone(),
                    consumer,
                    explorer_model::ThumbnailPriority::ActiveVisible,
                );
                if outcome == explorer_jobs::ThumbnailScheduleOutcome::Overloaded {
                    self.pending_thumbnail_keys.remove(&key);
                    self.thumbnail_presentations.remove(&key);
                    self.request_enrichment_retry();
                    withheld = true;
                    break;
                }
                self.thumbnail_requests.entry(key).or_insert_with(|| {
                    (
                        explorer_model::RequestContext::new(
                            directory_context.tab_id,
                            directory_context.generation,
                        ),
                        entry.location.clone(),
                        consumer,
                    )
                });
            }
            self.pump_thumbnail_scheduler();
            self.publish_thumbnail_quota_notice(
                entries,
                thumbnail_physical_size,
                thumbnail_byte_budget,
                withheld,
            );
        } else {
            self.state.set_thumbnail_quota_notice(None);
        }
    }

    fn drop_item_thumbnail(&mut self, item_id: &explorer_model::ShellItemId) {
        self.shell_icons.remove_item_thumbnails(item_id);
        self.thumbnail_memory_cache.remove_item(item_id);
        let stale = self
            .thumbnail_requests
            .iter()
            .filter(|(key, _)| &key.item_id == item_id)
            .map(|(key, (_, _, consumer))| (key.clone(), *consumer))
            .collect::<Vec<_>>();
        for (key, consumer) in stale {
            let _ = self.thumbnail_scheduler.cancel_consumer(&key, consumer);
            self.thumbnail_requests.remove(&key);
            self.pending_thumbnail_keys.remove(&key);
            self.thumbnail_presentations.remove(&key);
        }
        self.pending_thumbnail_keys
            .retain(|key| &key.item_id != item_id);
        self.thumbnail_presentations
            .retain(|key, _| &key.item_id != item_id);
    }

    fn publish_thumbnail_quota_notice(
        &mut self,
        entries: &[&explorer_model::FileEntry],
        physical_size: u16,
        byte_budget: usize,
        withheld: bool,
    ) {
        let estimate = thumbnail_decoded_byte_estimate(physical_size);
        let pending = self.pending_thumbnail_keys.len();
        let accounted = self
            .thumbnail_memory_cache
            .stats()
            .current_bytes
            .saturating_add(pending.saturating_mul(estimate));
        let memory_full = accounted.saturating_add(estimate) > byte_budget;
        let still_waiting = entries.iter().any(|entry| {
            namespace_thumbnail_supported(entry) && !self.shell_icons.has_item_thumbnail(&entry.id)
        });
        if withheld && memory_full && still_waiting {
            let used = u64::try_from(accounted).unwrap_or(u64::MAX);
            let limit = u64::try_from(byte_budget).unwrap_or(u64::MAX);
            self.state
                .set_thumbnail_quota_notice(Some(thumbnail_quota_notice(
                    self.state.catalog(),
                    used,
                    limit,
                )));
        } else {
            self.state.set_thumbnail_quota_notice(None);
        }
    }

    fn admit_visible_thumbnails_ahead_of_overscan(
        &mut self,
        directory_context: &explorer_model::RequestContext,
        entries: &[&explorer_model::FileEntry],
        desired: &HashSet<explorer_model::ThumbnailRequestKey>,
        admission_cap: usize,
    ) {
        let priority_ids = entries
            .iter()
            .take(admission_cap)
            .map(|entry| entry.id.clone())
            .collect::<HashSet<_>>();
        let needs_admission = entries.iter().take(admission_cap).any(|entry| {
            namespace_thumbnail_supported(entry)
                && !self
                    .pending_thumbnail_keys
                    .iter()
                    .any(|key| key.item_id == entry.id)
                && !self.shell_icons.has_item_thumbnail(&entry.id)
        });
        if !needs_admission {
            return;
        }
        let evict = self
            .thumbnail_requests
            .iter()
            .filter(|(key, (_, _, consumer))| {
                consumer.tab_id == directory_context.tab_id
                    && self.preview_thumbnail_key.as_ref() != Some(*key)
                    && desired.contains(*key)
                    && !priority_ids.contains(&key.item_id)
            })
            .map(|(key, (_, _, consumer))| (key.clone(), *consumer))
            .collect::<Vec<_>>();
        for (key, consumer) in evict {
            let _ = self.thumbnail_scheduler.cancel_consumer(&key, consumer);
            self.thumbnail_requests.remove(&key);
            self.pending_thumbnail_keys.remove(&key);
            self.thumbnail_presentations.remove(&key);
        }
    }

    fn thumbnail_presentation_is_current(
        &self,
        key: &explorer_model::ThumbnailRequestKey,
        presentation: &explorer_model::ShellIconKey,
        context: &explorer_model::RequestContext,
    ) -> bool {
        let Some(tab) = self
            .state
            .tabs()
            .tabs()
            .iter()
            .find(|tab| tab.id == context.tab_id && tab.generation == context.generation)
        else {
            return false;
        };
        if tab.view.settings.always_show_icons {
            return false;
        }
        let theme = match self.tokens.theme.mode {
            ThemeMode::Light => explorer_model::ShellIconTheme::Light,
            ThemeMode::Dark => explorer_model::ShellIconTheme::Dark,
        };
        let overlay_generation = self
            .item_overlay_epochs
            .get(&key.item_id)
            .copied()
            .unwrap_or_else(|| self.icon_epochs.overlay());
        thumbnail_presentation_matches_demand(
            key,
            presentation,
            context,
            &tab.view.settings,
            theme,
            self.shell_icon_dpi,
            self.icon_epochs.association(),
            overlay_generation,
        )
    }

    /// Schedules a snapshot-wide refinement pass only while off-screen enrichment remains
    /// admitted. The visible viewport re-requests its own entries during rendering.
    fn submit_offscreen_file_icon_loads(
        &mut self,
        context: &explorer_model::RequestContext,
        entries: &[explorer_model::FileEntry],
    ) {
        if self.optional_work_allowed(explorer_jobs::QosWorkClass::OffscreenEnrichment) {
            // Mode switches and QoS recovery can hand us the complete directory snapshot. At
            // large DPI buckets, admitting 64 of those entries exceeds the entire 64 MiB texture
            // cache and evicts the first visible icons before the next frame. Prime one bounded
            // top viewport; normal rendering immediately follows with the actual realized range.
            let settings = self
                .state
                .tabs()
                .tabs()
                .iter()
                .find(|tab| tab.id == context.tab_id)
                .map_or_else(explorer_model::ViewSettings::default, |tab| {
                    tab.view.settings.clone()
                });
            let end = entries
                .len()
                .min(icon_prime_cap(&settings, self.shell_icon_dpi));
            self.submit_file_icon_loads(context, &entries[..end]);
        }
    }

    fn synchronize_integrated_preview(&mut self) {
        let entry = self.state.integrated_preview_entry();
        self.synchronize_preview_content(entry.as_ref());
        let keeps_image = entry.as_ref().is_some_and(|entry| {
            !entry.is_container
                && !column_view::offline_placeholder(entry)
                && previewable_image(&entry.location)
        });
        self.synchronize_preview_thumbnail(entry.as_ref());
        self.synchronize_preview_handler(entry.as_ref());
        if !keeps_image && self.preview_thumbnail_key.is_none() {
            self.preview_texture = None;
            self.preview_thumbnail_failed = false;
        }
    }

    fn synchronize_preview_thumbnail(&mut self, entry: Option<&explorer_model::FileEntry>) {
        let preview_matches = entry.is_some_and(|entry| {
            self.state.column_preview_open()
                && !entry.is_container
                && !column_view::offline_placeholder(entry)
                && self.state.preview_target_matches(&entry.id)
                && previewable_image(&entry.location)
        });
        let logical = if self.state.effective_view_mode() == explorer_model::ViewMode::Columns {
            self.state.view_settings().column_preview_width
        } else {
            self.state.view_settings().preview_pane_width
        }
        .clamp(96, 768);
        let theme = match self.tokens.theme.mode {
            ThemeMode::Light => explorer_model::ShellIconTheme::Light,
            ThemeMode::Dark => explorer_model::ShellIconTheme::Dark,
        };
        let association_generation = self.icon_epochs.association();
        let dpi = self.shell_icon_dpi;
        let tab = self.state.tabs().active_tab();
        let desired = preview_matches.then_some(entry).flatten().map(|entry| {
            let physical = u32::from(logical)
                .saturating_mul(u32::from(dpi))
                .saturating_add(95)
                / 96;
            explorer_model::ThumbnailRequestKey {
                item_id: entry.id.clone(),
                physical_size: u16::try_from(physical).unwrap_or(768).clamp(96, 768),
                dpi,
                mode: explorer_model::ThumbnailMode::Thumbnail,
                source_generation: tab.generation.value(),
                theme,
                association_generation,
                overlay_generation: 0,
            }
        });
        if self.preview_thumbnail_key == desired {
            return;
        }
        if let Some(previous) = self.preview_thumbnail_key.take()
            && let Some((_, _, consumer)) = self.thumbnail_requests.remove(&previous)
        {
            let _ = self
                .thumbnail_scheduler
                .cancel_consumer(&previous, consumer);
            self.pending_thumbnail_keys.remove(&previous);
        }
        self.preview_texture = None;
        self.preview_thumbnail_failed = false;
        let Some(key) = desired else {
            return;
        };
        self.preview_thumbnail_key = Some(key.clone());
        if let Some(pixels) = self.thumbnail_memory_cache.get(&key) {
            self.preview_texture = thumbnail_texture(&pixels);
            self.preview_thumbnail_failed = self.preview_texture.is_none();
            return;
        }
        let Some(entry) = entry else {
            return;
        };
        let consumer = explorer_model::ThumbnailConsumer {
            tab_id: tab.id,
            generation: tab.generation,
            size_generation: u64::from(key.physical_size),
        };
        if self.thumbnail_scheduler.submit(
            key.clone(),
            consumer,
            explorer_model::ThumbnailPriority::ActiveVisible,
        ) == explorer_jobs::ThumbnailScheduleOutcome::Overloaded
        {
            self.preview_thumbnail_failed = true;
            self.request_enrichment_retry();
            return;
        }
        self.pending_thumbnail_keys.insert(key.clone());
        self.thumbnail_requests.insert(
            key,
            (
                explorer_model::RequestContext::new(tab.id, tab.generation),
                entry.location.clone(),
                consumer,
            ),
        );
        self.pump_thumbnail_scheduler();
    }

    fn synchronize_preview_content(&mut self, entry: Option<&explorer_model::FileEntry>) {
        let tab = self.state.tabs().active_tab();
        let epoch = format!("{:?}:{:?}", tab.id, tab.generation);
        let entry = entry.filter(|entry| {
            let column_preview = self.state.effective_view_mode()
                == explorer_model::ViewMode::Columns
                && self.state.column_preview_open()
                && self.state.preview_target_matches(&entry.id);
            // Without Shell preview handlers (Linux) the side pane uses the same built-in text
            // reader as the column preview.
            let side_text_preview = self.state.in_window_local_context_menus()
                && self.state.view_settings().preview_pane
                && preview_content::plain_text(&entry.location);
            column_preview || side_text_preview
        });
        self.preview_content.synchronize(entry, &epoch);
    }

    fn submit_preview_coordinator_action(
        &mut self,
        action: explorer_jobs::PreviewCoordinatorAction,
    ) -> bool {
        let tab = self.state.tabs().active_tab();
        let context = explorer_model::RequestContext::new(tab.id, tab.generation);
        let command = match action {
            explorer_jobs::PreviewCoordinatorAction::Start {
                generation,
                selection,
            } => {
                let Some((parent_window, left, top, width, height, dpi)) =
                    self.preview_host_boundary
                else {
                    return false;
                };
                explorer_model::PreviewHostCommand::Start {
                    selection,
                    parent_window,
                    bounds: explorer_model::PreviewHostBounds {
                        generation,
                        left_physical: left,
                        top_physical: top,
                        width_physical: width,
                        height_physical: height,
                        dpi,
                    },
                }
            }
            explorer_jobs::PreviewCoordinatorAction::Unload { generation } => {
                explorer_model::PreviewHostCommand::Unload { generation }
            }
        };
        self.submit_command(explorer_model::ExplorerCommand::PreviewHost { context, command })
    }

    fn synchronize_preview_handler(&mut self, entry: Option<&explorer_model::FileEntry>) {
        if !self.visual_refinement_allowed() {
            return;
        }
        let pane_open = self.state.column_preview_open();
        let candidate = pane_open.then_some(entry).flatten().filter(|entry| {
            self.state.preview_target_matches(&entry.id) && !column_view::offline_placeholder(entry)
        });
        let tab = self.state.tabs().active_tab();
        let handler_candidate = candidate.filter(|entry| {
            !previewable_image(&entry.location)
                && !(self.state.effective_view_mode() == explorer_model::ViewMode::Columns
                    && preview_content::plain_text(&entry.location))
        });
        let signature = Some((
            tab.id,
            handler_candidate.map(|entry| entry.id.clone()),
            pane_open,
        ));
        if self.preview_selection_signature == signature {
            return;
        }
        self.preview_selection_signature = signature;

        if !pane_open {
            // The probe is unmounted with the pane, so a later reopen must not Start
            // at the hidden slot's last rectangle.
            self.preview_host_boundary = None;
            if let Ok(Some(action)) = self.preview_coordinator.close() {
                let _ = self.submit_preview_coordinator_action(action);
            }
            return;
        }
        if matches!(
            self.preview_coordinator.lifecycle(),
            explorer_model::PreviewLifecycle::Closed
        ) {
            let _ = self.preview_coordinator.open();
        }
        let eligibility = match candidate {
            None => explorer_model::PreviewEligibility::None,
            Some(entry) if entry.is_container => explorer_model::PreviewEligibility::Folder,
            Some(entry) if previewable_image(&entry.location) => {
                explorer_model::PreviewEligibility::Unsupported
            }
            Some(entry)
                if (self.state.effective_view_mode() == explorer_model::ViewMode::Columns
                    || self.state.in_window_local_context_menus())
                    && preview_content::plain_text(&entry.location) =>
            {
                explorer_model::PreviewEligibility::Unsupported
            }
            Some(entry) => explorer_model::PreviewEligibility::SingleEligible(
                explorer_model::PreviewSelection {
                    item_id: entry.id.clone(),
                    location: entry.location.clone(),
                    display_name: entry.display_name.clone(),
                },
            ),
        };
        if let Ok(Some(action)) = self
            .preview_coordinator
            .select(&eligibility, self.preview_clock.elapsed())
        {
            let _ = self.submit_preview_coordinator_action(action);
        }
    }

    fn poll_preview_handler(&mut self) {
        if !self.optional_work_allowed(explorer_jobs::QosWorkClass::OptionalAnimation) {
            return;
        }
        if self.preview_host_boundary.is_none() {
            return;
        }
        if let Ok(Some(action)) = self.preview_coordinator.poll(self.preview_clock.elapsed())
            && !self.submit_preview_coordinator_action(action)
            && let Some(generation) = self.preview_coordinator.lifecycle().generation()
        {
            let _ = self.preview_coordinator.finish(generation, false, true);
        }
    }

    fn apply_preview_host_terminal(&mut self, outcome: &explorer_model::PreviewHostTerminal) {
        let generation = outcome.generation();
        match outcome {
            explorer_model::PreviewHostTerminal::Ready { .. } => {
                if self.preview_coordinator.finish(generation, true, true) {
                    self.preview_thumbnail_failed = false;
                }
            }
            explorer_model::PreviewHostTerminal::Unloaded { .. } => {
                let _ = self.preview_coordinator.unloaded(generation);
            }
            explorer_model::PreviewHostTerminal::Failed { .. } => {
                if matches!(
                    self.preview_coordinator.lifecycle(),
                    explorer_model::PreviewLifecycle::Unloading { .. }
                ) {
                    let _ = self.preview_coordinator.unloaded(generation);
                } else if self.preview_coordinator.finish(generation, false, true) {
                    self.preview_thumbnail_failed = true;
                }
            }
            explorer_model::PreviewHostTerminal::Updated { .. } => {}
        }
    }

    fn forward_preview_accelerator(&mut self, event: &gpui::KeyDownEvent) -> bool {
        if self.state.focused_surface() != focus::FocusSurface::PreviewPane {
            return false;
        }
        let modifiers = event.keystroke.modifiers;
        let key = event.keystroke.key.as_str();
        let reserved_by_app = (modifiers.control && matches!(key, "l" | "f" | "t" | "w" | "tab"))
            || (modifiers.alt && matches!(key, "left" | "right" | "up" | "p" | "enter"))
            || modifiers.platform
            || key == "tab";
        if reserved_by_app {
            return false;
        }
        let Some(virtual_key) = preview_virtual_key(key) else {
            return false;
        };
        let Some(generation) = self.preview_coordinator.lifecycle().generation() else {
            return false;
        };
        if !matches!(
            self.preview_coordinator.lifecycle(),
            explorer_model::PreviewLifecycle::Visible { .. }
        ) {
            return false;
        }
        let mut modifier_bits = 0_u8;
        modifier_bits |= u8::from(modifiers.control);
        modifier_bits |= u8::from(modifiers.shift) << 1;
        modifier_bits |= u8::from(modifiers.alt) << 2;
        let tab = self.state.tabs().active_tab();
        self.submit_command(explorer_model::ExplorerCommand::PreviewHost {
            context: explorer_model::RequestContext::new(tab.id, tab.generation),
            command: explorer_model::PreviewHostCommand::Accelerator {
                generation,
                virtual_key,
                modifiers: modifier_bits,
            },
        })
    }

    fn pump_thumbnail_scheduler(&mut self) {
        while let Some(key) = self.thumbnail_scheduler.try_start(4 * 1024 * 1024) {
            let Some((context, location, _)) = self.thumbnail_requests.get(&key).cloned() else {
                let _ = self.thumbnail_scheduler.complete(&key);
                continue;
            };
            if let Some(pixels) = self.thumbnail_memory_cache.get(&key) {
                if self.preview_thumbnail_key.as_ref() == Some(&key) {
                    self.preview_texture = thumbnail_texture(&pixels);
                    self.preview_thumbnail_failed = self.preview_texture.is_none();
                }
                if let Some(presentation) = self.thumbnail_presentations.remove(&key)
                    && self.thumbnail_presentation_is_current(&key, &presentation, &context)
                    && let Some(texture) = thumbnail_texture(&pixels)
                {
                    self.shell_icons.insert_thumbnail(&presentation, texture);
                }
                self.pending_thumbnail_keys.remove(&key);
                self.thumbnail_requests.remove(&key);
                let _ = self.thumbnail_scheduler.complete(&key);
                continue;
            }
            if !self.submit_command(explorer_model::ExplorerCommand::LoadThumbnail {
                context,
                key: key.clone(),
                location,
                cache_only: false,
            }) {
                // Keep the request queued. Dropping it here used to empty the
                // viewport after one Overloaded reply, and the completion race
                // then had nothing left to start.
                let _ = self.thumbnail_scheduler.defer_active(&key);
                self.request_enrichment_retry();
                break;
            }
        }
    }

    fn submit_location_icon_loads<'a>(
        &mut self,
        context: &explorer_model::RequestContext,
        locations: impl IntoIterator<Item = &'a explorer_model::LocationDescriptor>,
    ) {
        let theme = match self.tokens.theme.mode {
            ThemeMode::Light => explorer_model::ShellIconTheme::Light,
            ThemeMode::Dark => explorer_model::ShellIconTheme::Dark,
        };
        let keys = locations
            .into_iter()
            .filter(|location| !is_remote_virtual_location(location))
            .map(|location| navigation_pane::shell_icon_key(location, theme, self.shell_icon_dpi))
            .collect::<HashSet<_>>();
        for key in keys {
            if self.icon_retry_waiting(&key) || self.negative_icon_keys.contains(&key) {
                continue;
            }
            if self.shell_icons.entries.contains_key(&key)
                || !self.pending_icon_keys.insert(key.clone())
            {
                continue;
            }
            let request_context =
                explorer_model::RequestContext::new(context.tab_id, context.generation);
            self.pending_icon_contexts
                .insert(key.clone(), request_context.clone());
            let submitted = self.submit_command(explorer_model::ExplorerCommand::LoadShellIcon {
                context: request_context,
                key: key.clone(),
            });
            if !submitted {
                self.pending_icon_keys.remove(&key);
                self.pending_icon_contexts.remove(&key);
                self.request_enrichment_retry();
            }
        }
    }

    #[cfg(test)]
    fn navigation_icon_snapshot(
        &mut self,
        file_entries: &[explorer_model::FileEntry],
    ) -> FileIconSnapshot {
        self.listed_icon_snapshot(&file_entries.iter().collect::<Vec<_>>())
    }

    fn listed_icon_snapshot(
        &mut self,
        file_entries: &[&explorer_model::FileEntry],
    ) -> FileIconSnapshot {
        let theme = match self.tokens.theme.mode {
            ThemeMode::Light => explorer_model::ShellIconTheme::Light,
            ThemeMode::Dark => explorer_model::ShellIconTheme::Dark,
        };
        let static_locations = navigation_pane::windows_navigation_items_with_pins(
            self.state.catalog(),
            self.state.quick_access_navigation_pins(),
        )
        .into_iter()
        .filter_map(|item| item.icon_location)
        .collect::<Vec<_>>();
        let missing_locations = static_locations
            .iter()
            .filter(|location| {
                self.shell_icons
                    .peek_compatible_navigation_icon(location, theme, self.shell_icon_dpi)
                    .is_none()
                    && !self
                        .negative_icon_keys
                        .contains(&navigation_pane::shell_icon_key(
                            location,
                            theme,
                            self.shell_icon_dpi,
                        ))
            })
            .cloned()
            .collect::<Vec<_>>();
        if !missing_locations.is_empty() {
            let tab = self.state.tabs().active_tab();
            let context = explorer_model::RequestContext::new(tab.id, tab.generation);
            self.submit_location_icon_loads(&context, missing_locations.iter());
        }
        let mut snapshot = FileIconSnapshot {
            textures: static_locations
                .iter()
                .filter_map(|location| {
                    self.shell_icons.get_compatible_navigation_icon(
                        location,
                        theme,
                        self.shell_icon_dpi,
                    )
                })
                .collect(),
            thumbnail_keys: HashSet::new(),
        };
        let generic_breadcrumb_key = navigation_pane::generic_breadcrumb_folder_icon_key(
            theme,
            self.shell_icon_dpi,
            self.icon_epochs.association(),
        );
        if let Some(texture) = self.shell_icons.get(&generic_breadcrumb_key) {
            snapshot.textures.insert(generic_breadcrumb_key, texture);
        } else {
            let folder_base = explorer_model::BaseIconKey {
                class: explorer_model::BaseIconClass::Folder,
                size_bucket: generic_breadcrumb_key.size_bucket,
                dpi: generic_breadcrumb_key.dpi,
                theme: generic_breadcrumb_key.theme,
                association_epoch: generic_breadcrumb_key.association_generation,
            };
            if let Some(texture) = self.base_icons.get_compatible(&folder_base) {
                snapshot.textures.insert(generic_breadcrumb_key, texture);
            }
        }
        for location in self.state.navigation_icon_locations() {
            if let Some((key, texture)) = self.shell_icons.get_compatible_navigation_icon(
                &location,
                theme,
                self.shell_icon_dpi,
            ) {
                snapshot.textures.insert(key, texture);
            }
        }
        for location in self
            .state
            .tabs()
            .tabs()
            .iter()
            .filter_map(|tab| tab.history.current().map(|entry| &entry.location))
        {
            if let Some((key, texture)) = self.shell_icons.get_compatible_navigation_icon(
                location,
                theme,
                self.shell_icon_dpi,
            ) {
                snapshot.textures.insert(key, texture);
            }
        }
        let address = &self.state.tabs().active_tab().view.address;
        for location in address
            .resolved_ancestry
            .iter()
            .map(|segment| &segment.location)
            .chain(address.menu_children.iter().map(|child| &child.location))
        {
            if let Some((key, texture)) = self.shell_icons.get_compatible_navigation_icon(
                location,
                theme,
                self.shell_icon_dpi,
            ) {
                snapshot.textures.insert(key, texture);
            }
        }
        let theme = match self.tokens.theme.mode {
            ThemeMode::Light => explorer_model::ShellIconTheme::Light,
            ThemeMode::Dark => explorer_model::ShellIconTheme::Dark,
        };
        let logical_size =
            navigation_pane::view_icon_logical_size_for_settings(&self.state.view_settings());
        let association_epoch = self.icon_epochs.association();
        for entry in file_entries {
            let presentation_key = navigation_pane::file_icon_key_for_size(
                entry,
                theme,
                self.shell_icon_dpi,
                logical_size,
            );
            let mut cache_key = file_icon_cache_key(
                entry,
                theme,
                self.shell_icon_dpi,
                logical_size,
                association_epoch,
            );
            cache_key.overlay_generation = self
                .item_overlay_epochs
                .get(&entry.id)
                .copied()
                .unwrap_or_else(|| self.icon_epochs.overlay());
            if let Some(visual) = self.shell_icons.get_compatible_file_visual(&cache_key) {
                if visual.provenance == FileVisualProvenance::Thumbnail {
                    snapshot.thumbnail_keys.insert(presentation_key.clone());
                }
                snapshot.textures.insert(presentation_key, visual.texture);
            } else {
                let base_key = explorer_model::base_icon_key(
                    entry,
                    presentation_key.size_bucket,
                    self.shell_icon_dpi,
                    theme,
                    association_epoch,
                );
                if let Some(texture) = self.base_icons.get_compatible(&base_key) {
                    snapshot.textures.insert(presentation_key, texture);
                }
            }
        }
        for location in self.state.bookmark_shell_locations().iter() {
            if let Some((key, texture)) = self.shell_icons.get_compatible_navigation_icon(
                location,
                theme,
                self.shell_icon_dpi,
            ) {
                snapshot.textures.insert(key, texture);
            }
        }
        snapshot
    }

    /// Starts a typed native file operation and registers its operation-center record before
    /// submitting work to the service boundary.
    pub fn execute_file_operation(&mut self, request: explorer_model::FileOperationRequest) {
        let command = self.state.begin_file_operation(request);
        self.submit_command(command);
    }

    fn execute_extension_file_operation_batch(
        &mut self,
        requests: impl IntoIterator<Item = explorer_model::FileOperationRequest>,
    ) {
        let start_now = self.pending_extension_file_operations.is_empty();
        self.pending_extension_file_operations.extend(requests);
        if start_now && let Some(request) = self.pending_extension_file_operations.pop_front() {
            self.execute_file_operation(request);
        }
    }

    fn continue_extension_file_operation_batch(&mut self) {
        if let Some(request) = self.pending_extension_file_operations.pop_front() {
            self.execute_file_operation(request);
        }
    }

    /// Requests cooperative cancellation; the Shell STA flips the shared token immediately and
    /// the progress sink aborts at the next native callback boundary.
    pub fn cancel_file_operation(&mut self, request_id: explorer_common::RequestId) {
        if !self.state.begin_operation_cancellation(request_id) {
            return;
        }
        self.submit_command(explorer_model::ExplorerCommand::Cancel { request_id });
    }

    /// Submits text from the dedicated search editor to the active tab's independent generation.
    pub fn submit_search(&mut self, input: impl Into<String>) -> bool {
        self.refresh_search_engine_availability();
        let Some(command) = self.state.begin_active_search(input.into()) else {
            return false;
        };
        self.submit_command(command);
        true
    }

    /// Leaves search and restores the directory snapshot and navigation history underneath it.
    pub fn leave_search(&mut self) {
        self.state.leave_active_search();
    }

    pub fn begin_inline_rename(&mut self, row_index: usize) -> bool {
        self.state.begin_inline_rename(row_index)
    }

    pub fn update_inline_rename(&mut self, value: String) -> bool {
        self.state.update_inline_rename(value)
    }

    /// Esc calls `cancel_inline_rename`; Enter and focus loss call this method with their explicit
    /// trigger. Validation errors leave the editor and selection state intact.
    ///
    /// # Errors
    ///
    /// Returns the input or collision error produced by the shared Windows name validator.
    pub fn commit_inline_rename(
        &mut self,
        trigger: explorer_model::RenameCommitTrigger,
    ) -> Result<bool, explorer_common::ExplorerError> {
        let Some(request) = self.state.commit_inline_rename(trigger)? else {
            return Ok(false);
        };
        self.execute_file_operation(request);
        Ok(true)
    }

    pub fn cancel_inline_rename(&mut self) -> bool {
        self.state.cancel_inline_rename()
    }

    pub fn begin_permanent_delete_confirmation(&mut self) -> bool {
        self.state.begin_permanent_delete_confirmation()
    }

    /// Submits permanent deletion only after a prior explicit confirmation request.
    pub fn confirm_permanent_delete(&mut self) -> bool {
        let Some(request) = self.state.confirm_permanent_delete() else {
            return false;
        };
        self.execute_file_operation(request);
        true
    }

    /// Cancelling confirmation clears UI state and deliberately submits no Shell command.
    pub fn cancel_permanent_delete_confirmation(&mut self) -> bool {
        self.state.cancel_permanent_delete_confirmation()
    }

    /// Submits Paste with an explicit collision decision. Conflict UI can call this again after a
    /// `Prompt` terminal without rebuilding or unmarshalling the clipboard object on the UI thread.
    pub fn paste_with_conflict(&mut self, decision: explorer_model::ConflictDecision) -> bool {
        let Some(command) = self.state.begin_paste_request(decision) else {
            return false;
        };
        self.submit_command(command);
        true
    }

    fn submit_command(&mut self, mut command: explorer_model::ExplorerCommand) -> bool {
        self.service_pump_last_activity = Instant::now();
        if self.state.view_settings().mode == explorer_model::ViewMode::Columns {
            match &mut command {
                explorer_model::ExplorerCommand::Navigate { context, .. }
                | explorer_model::ExplorerCommand::Refresh { context, .. }
                | explorer_model::ExplorerCommand::OpenItem { context, .. }
                | explorer_model::ExplorerCommand::ExecuteFileOperation { context, .. }
                | explorer_model::ExplorerCommand::DataTransfer { context, .. } => {
                    context.archive_browsing = true
                }
                _ => {}
            }
        }
        let cancel_request_id = match &command {
            explorer_model::ExplorerCommand::Cancel { request_id } => Some(*request_id),
            _ => None,
        };
        let is_cancellation = cancel_request_id.is_some();
        if let explorer_model::ExplorerCommand::Navigate { context, location }
        | explorer_model::ExplorerCommand::Refresh { context, location } = &command
        {
            self.state
                .set_navigation_target(context.tab_id, context.request_id, location.clone());
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |value| value.as_secs());
            let listing = if let Some(root) = location.synthetic_root() {
                let title = match root {
                    explorer_model::SyntheticRoot::Home => "Home".to_owned(),
                    explorer_model::SyntheticRoot::QuickAccess => "Quick access".to_owned(),
                    explorer_model::SyntheticRoot::Favorites => self.catalog().t("nav-favorites"),
                };
                Some((self.state.synthetic_root_entries(root, now), title, false))
            } else {
                location.favorites_folder_id().map(|folder_id| {
                    let title = self
                        .state
                        .bookmarks()
                        .folder(folder_id)
                        .map(|folder| folder.name.clone())
                        .unwrap_or_else(|| self.catalog().t("nav-favorites"));
                    (self.state.favorites_entries(Some(folder_id)), title, true)
                })
            };
            if let Some((entries, title, can_go_up)) = listing {
                for event in [
                    explorer_model::ExplorerEvent::LocationResolved {
                        context: context.clone(),
                        metadata: explorer_model::LocationMetadata {
                            descriptor: location.clone(),
                            display_title: title,
                            can_go_up,
                            can_write: false,
                        },
                    },
                    explorer_model::ExplorerEvent::DirectoryBatch {
                        context: context.clone(),
                        entries,
                    },
                    explorer_model::ExplorerEvent::DirectoryFinished {
                        context: context.clone(),
                    },
                ] {
                    let _ = self.state.apply_service_event(event);
                }
                return true;
            }
        }
        let Some(service) = &self.service else {
            if let Some(request_id) = cancel_request_id {
                self.state.fail_operation_cancellation(
                    request_id,
                    explorer_common::ExplorerError::new(
                        explorer_common::ExplorerErrorKind::Availability,
                        "cancel file operation",
                        true,
                        self.catalog().t("status-cannot-cancel-disconnected"),
                        "Explorer service is unavailable",
                    ),
                );
            } else if matches!(
                command,
                explorer_model::ExplorerCommand::EnumerateColumn { .. }
            ) {
                let _ = self.synthesize_special_submission_failure(
                    &command,
                    &ExplorerServiceError::Disconnected,
                );
            }
            return false;
        };
        let failed_command = command.clone();
        let context = command.context().cloned();
        let tracked_operation = context.as_ref().is_some_and(|context| {
            self.state
                .operation_center()
                .get(context.request_id)
                .is_some()
        });
        if let Some(context) = &context {
            self.navigation_started
                .insert(context.request_id, Instant::now());
        }
        self.busy.begin_command(&command, Instant::now());
        if let Some(request_id) = cancel_request_id {
            // The user stopped it; the loading bar must not wait for the service to confirm.
            self.busy.end_request(request_id);
        }
        if matches!(
            command,
            explorer_model::ExplorerCommand::ShowContextMenu { .. }
        ) {
            tracing::info!("Context menu submitted to Shell STA");
        }
        if let Err(error) = service.submit(command) {
            if let Some(context) = &context {
                self.busy.end_request(context.request_id);
            }
            if matches!(error, ExplorerServiceError::Overloaded) {
                self.service_qos.observations_mut().record_overload();
                tracing::debug!(
                    ?context,
                    ?error,
                    "Explorer command submission was backpressured"
                );
            } else {
                tracing::error!(?context, ?error, "Explorer command submission failed");
            }
            if !matches!(error, ExplorerServiceError::Overloaded) {
                explorer_common::record_process_error_message(
                    explorer_common::ErrorSeverity::Error,
                    "ui",
                    "submit_command",
                    &format!("context={context:?}; service endpoint: {error:?}"),
                    Some(file!()),
                );
            }
            if let Some(request_id) = cancel_request_id {
                self.state.fail_operation_cancellation(
                    request_id,
                    explorer_common::ExplorerError::new(
                        explorer_common::ExplorerErrorKind::Availability,
                        "cancel file operation",
                        true,
                        {
                            let mut args = explorer_i18n::FluentArgs::new();
                            args.set("error", format!("{error:?}"));
                            self.catalog()
                                .t_args("status-cannot-cancel-operation", &args)
                        },
                        format!("service endpoint: {error:?}"),
                    ),
                );
                return false;
            }
            if let Some(context) = &context
                && let Some(started) = self.navigation_started.remove(&context.request_id)
            {
                self.service_qos
                    .observations_mut()
                    .record_latency(started.elapsed());
            }
            if self.synthesize_special_submission_failure(&failed_command, &error) {
                return false;
            }
            if let Some(context) = context {
                if tracked_operation {
                    let kind = match error {
                        ExplorerServiceError::Overloaded | ExplorerServiceError::Disconnected => {
                            explorer_common::ExplorerErrorKind::Availability
                        }
                        ExplorerServiceError::Internal => {
                            explorer_common::ExplorerErrorKind::Internal
                        }
                    };
                    let _ = self.state.apply_service_event(
                        explorer_model::ExplorerEvent::OperationFinished {
                            context,
                            outcome: explorer_model::OperationTerminal::Failed(
                                explorer_common::ExplorerError::new(
                                    kind,
                                    "submit Explorer command",
                                    true,
                                    self.catalog().t("status-operation-queue-failed"),
                                    format!("service endpoint: {error:?}"),
                                ),
                            ),
                        },
                    );
                    return false;
                }
                let kind = match error {
                    ExplorerServiceError::Overloaded | ExplorerServiceError::Disconnected => {
                        explorer_common::ExplorerErrorKind::Availability
                    }
                    ExplorerServiceError::Internal => explorer_common::ExplorerErrorKind::Internal,
                };
                let _ = self
                    .state
                    .apply_service_event(explorer_model::ExplorerEvent::Failed {
                        context,
                        error: explorer_common::ExplorerError::new(
                            kind,
                            "submit Explorer command",
                            true,
                            self.catalog().t("status-cannot-load-folder"),
                            format!("service endpoint: {error:?}"),
                        ),
                    });
            }
            return false;
        }
        if is_cancellation {
            self.service_qos.observations_mut().record_cancellation();
        }
        true
    }

    /// Completes request-specific UI state when the bounded service endpoint rejects admission.
    /// These paths cannot wait for the Shell worker because no request reached it.
    fn synthesize_special_submission_failure(
        &mut self,
        command: &explorer_model::ExplorerCommand,
        endpoint_error: &ExplorerServiceError,
    ) -> bool {
        let kind = match endpoint_error {
            ExplorerServiceError::Overloaded | ExplorerServiceError::Disconnected => {
                explorer_common::ExplorerErrorKind::Availability
            }
            ExplorerServiceError::Internal => explorer_common::ExplorerErrorKind::Internal,
        };
        let error = || {
            explorer_common::ExplorerError::new(
                kind,
                "submit Explorer command",
                true,
                "The request could not be queued, but Explorer can continue.",
                format!("service endpoint: {endpoint_error:?}"),
            )
        };
        match command {
            explorer_model::ExplorerCommand::ShowContextMenu { context, .. } => {
                let _ = self.state.apply_service_event(
                    explorer_model::ExplorerEvent::ContextMenuFinished {
                        context: context.clone(),
                        outcome: explorer_model::ContextMenuOutcome::Failed { error: error() },
                    },
                );
                self.restore_menu_input_if_closed();
                if let Some(next) = self.state.take_pending_context_menu_command() {
                    self.submit_command(next);
                }
                true
            }
            explorer_model::ExplorerCommand::PreviewHost { command, .. } => {
                let generation = match command {
                    explorer_model::PreviewHostCommand::Start { bounds, .. }
                    | explorer_model::PreviewHostCommand::SetBounds(bounds) => bounds.generation,
                    explorer_model::PreviewHostCommand::SetFocus { generation }
                    | explorer_model::PreviewHostCommand::Accelerator { generation, .. }
                    | explorer_model::PreviewHostCommand::Unload { generation } => *generation,
                };
                self.apply_preview_host_terminal(&explorer_model::PreviewHostTerminal::Failed {
                    generation,
                    error: explorer_model::PreviewHostError::Disconnected,
                });
                true
            }
            explorer_model::ExplorerCommand::DiscoverLockOwners { context, .. } => {
                let _ = self.state.apply_service_event(
                    explorer_model::ExplorerEvent::LockOwnersDiscovered {
                        context: context.clone(),
                        outcome: explorer_model::LockOwnerDiscoveryTerminal::Failed(error()),
                    },
                );
                true
            }
            explorer_model::ExplorerCommand::CloseLockOwners { context, .. } => {
                let _ = self.state.apply_service_event(
                    explorer_model::ExplorerEvent::LockOwnersClosed {
                        context: context.clone(),
                        outcome: explorer_model::LockOwnerCloseTerminal::Failed(error()),
                    },
                );
                true
            }
            explorer_model::ExplorerCommand::EnumerateColumn {
                context,
                location,
                branch_revision,
            } => {
                let _ = self.state.apply_service_event(
                    explorer_model::ExplorerEvent::ColumnDirectoryFinished {
                        context: context.clone(),
                        branch_revision: *branch_revision,
                        location: location.clone(),
                        outcome: explorer_model::ColumnListingTerminal::Failed(error()),
                    },
                );
                true
            }
            explorer_model::ExplorerCommand::ResolveColumnCycle {
                context,
                location,
                branch_revision,
                column,
                item,
                ..
            } => {
                let _ = self.state.apply_service_event(
                    explorer_model::ExplorerEvent::ColumnCycleResolved {
                        context: context.clone(),
                        branch_revision: *branch_revision,
                        column: *column,
                        item: item.clone(),
                        location: location.clone(),
                        outcome: explorer_model::ColumnCycleOutcome::Failed(error()),
                    },
                );
                if let Some(command) = self.state.take_pending_column_cycle_navigation() {
                    self.submit_command(command);
                }
                true
            }
            _ => false,
        }
    }

    fn observe_service_event(&mut self, event: &explorer_model::ExplorerEvent) {
        let Some(context) = event.context() else {
            return;
        };
        if matches!(event, explorer_model::ExplorerEvent::DirectoryBatch { .. })
            && self.first_batch_seen.insert(context.request_id)
            && let Some(started) = self.navigation_started.get(&context.request_id)
        {
            tracing::info!(
                request_id = ?context.request_id,
                tab_id = ?context.tab_id,
                generation = context.generation.value(),
                first_item_micros = started.elapsed().as_micros(),
                first_viewport_micros = started.elapsed().as_micros(),
                "Explorer first viewport is ready"
            );
        }
        if matches!(
            event,
            explorer_model::ExplorerEvent::OperationProgress { .. }
        ) && let Some(started) = self.navigation_started.get(&context.request_id)
        {
            tracing::debug!(
                request_id = ?context.request_id,
                progress_to_render_micros = started.elapsed().as_micros(),
                "operation progress reached UI render state"
            );
        }
        if event.is_terminal() {
            self.first_batch_seen.remove(&context.request_id);
            if let Some(started) = self.navigation_started.remove(&context.request_id) {
                self.service_qos
                    .observations_mut()
                    .record_latency(started.elapsed());
                if event.is_user_facing_request_terminal() {
                    tracing::info!(
                        request_id = ?context.request_id,
                        tab_id = ?context.tab_id,
                        generation = context.generation.value(),
                        terminal_micros = started.elapsed().as_micros(),
                        "Explorer request reached terminal event"
                    );
                } else {
                    tracing::debug!(
                        request_id = ?context.request_id,
                        tab_id = ?context.tab_id,
                        generation = context.generation.value(),
                        terminal_micros = started.elapsed().as_micros(),
                        "Explorer request reached terminal event"
                    );
                }
            }
        }
    }

    pub const fn tokens(&self) -> &UiTokens {
        &self.tokens
    }

    pub const fn state(&self) -> &AppViewState {
        &self.state
    }

    fn terminate_scrollbar_drag(
        &mut self,
        reason: interaction::ScrollbarTerminal,
        source: ActionSource,
    ) {
        if self.state.scrollbar_drag_session().is_some() {
            dispatch_action(
                &mut self.state,
                ExplorerAction::EndScrollbarDrag { reason },
                source,
            );
        }
        self.pointer_capture.take();
    }

    fn terminate_details_column_resize(&mut self) {
        self.state.end_details_column_resize();
        self.pointer_capture.take();
    }

    fn update_scrollbar_drag(&mut self, pointer_axis: f32) -> bool {
        let Some(session) = self.state.scrollbar_drag_session() else {
            return false;
        };
        let handle = match session.kind {
            interaction::ScrollbarKind::Navigation => &self.navigation_scroll,
            interaction::ScrollbarKind::FileView
            | interaction::ScrollbarKind::FileViewHorizontal => &self.file_scroll,
            interaction::ScrollbarKind::TabStrip | interaction::ScrollbarKind::TabStripVertical => {
                &self.tab_scroll
            }
        };
        let bounds = handle.bounds();
        let horizontal = matches!(
            session.kind,
            interaction::ScrollbarKind::FileViewHorizontal | interaction::ScrollbarKind::TabStrip
        );
        let viewport = if horizontal {
            f32::from(bounds.size.width).max(0.0)
        } else {
            f32::from(bounds.size.height).max(0.0)
        };
        let maximum = match session.kind {
            interaction::ScrollbarKind::FileViewHorizontal => {
                let settings = self.state.view_settings();
                chrome::details_horizontal_maximum_with_registry(
                    &settings,
                    self.state.column_registry(),
                    self.file_viewport_width,
                )
            }
            interaction::ScrollbarKind::TabStrip => f32::from(handle.max_offset().x).max(0.0),
            interaction::ScrollbarKind::Navigation
            | interaction::ScrollbarKind::FileView
            | interaction::ScrollbarKind::TabStripVertical => {
                f32::from(handle.max_offset().y).max(0.0)
            }
        };
        let pointer_local = pointer_axis
            - if horizontal {
                f32::from(bounds.left())
            } else {
                f32::from(bounds.top())
            };
        let Some(target) = interaction::scrollbar_target_offset(
            viewport,
            maximum,
            self.tokens.layout.minimum_hit_target.value(),
            pointer_local,
            session.grab_offset_y,
        ) else {
            return false;
        };
        let offset = handle.offset();
        handle.set_offset(if horizontal {
            gpui::point(px(-target), offset.y)
        } else {
            gpui::point(offset.x, px(-target))
        });
        true
    }

    #[allow(
        clippy::needless_pass_by_value,
        clippy::too_many_lines,
        reason = "the root owns each event and may move external path payloads into the service command"
    )]
    fn details_column_popup_model(
        &self,
        target: &explorer_model::ColumnId,
    ) -> (Vec<DetailsColumnMenuPopupEntry>, Vec<ExplorerAction>) {
        let mut entries = Vec::new();
        let mut actions = Vec::new();
        let mut push = |label: String,
                        checked: bool,
                        enabled: bool,
                        activation: DetailsColumnPopupActivation,
                        action: ExplorerAction| {
            entries.push(DetailsColumnMenuPopupEntry::Item {
                label,
                checked,
                enabled,
                activation,
            });
            actions.push(action);
        };
        let catalog = self.catalog();
        push(
            catalog.t("chrome-auto-size-column"),
            false,
            true,
            DetailsColumnPopupActivation::Terminal,
            ExplorerAction::AutoSizeDetailsColumn {
                column: target.clone(),
            },
        );
        push(
            catalog.t("chrome-auto-size-all-columns"),
            false,
            true,
            DetailsColumnPopupActivation::Terminal,
            ExplorerAction::AutoSizeAllDetailsColumns,
        );
        if let Some(visuals) = self.folder_size_visuals.as_ref()
            && visuals.config.descriptor.id == *target
        {
            push(
                catalog.t("chrome-show-proportional-bar"),
                visuals.config.folder_size_display.shows_bar(),
                true,
                DetailsColumnPopupActivation::Terminal,
                ExplorerAction::ToggleFolderSizeProportionalBar,
            );
        }
        for visuals in &self.code_lines_visuals {
            if visuals.config.descriptor.id == *target {
                push(
                    catalog.t("chrome-show-comment-blank-detail"),
                    visuals.config.display.shows_detail(),
                    true,
                    DetailsColumnPopupActivation::Terminal,
                    ExplorerAction::ToggleCodeLinesDetail,
                );
            }
        }
        drop(push);
        entries.push(DetailsColumnMenuPopupEntry::Separator);
        let settings = self.state.view_settings();
        for layout_entry in settings.details_layout.entries() {
            let Some(descriptor) = self.state.column_registry().get(&layout_entry.id) else {
                continue;
            };
            let column = descriptor.id.clone();
            entries.push(DetailsColumnMenuPopupEntry::Item {
                label: descriptor.display_name.clone(),
                checked: settings.details_column_visible(&column),
                enabled: column != explorer_model::ColumnId::Name,
                activation: DetailsColumnPopupActivation::PersistentToggle,
            });
            actions.push(ExplorerAction::ToggleDetailsColumn(column));
        }
        (entries, actions)
    }

    fn apply_preview_host_boundary(
        &mut self,
        parent_window: u64,
        left_physical: i32,
        top_physical: i32,
        width_physical: u32,
        height_physical: u32,
        dpi: u32,
    ) {
        let boundary = (
            parent_window,
            left_physical,
            top_physical,
            width_physical,
            height_physical,
            dpi,
        );
        if self.preview_host_boundary == Some(boundary) {
            return;
        }
        self.preview_host_boundary = Some(boundary);
        if let Some(generation) = self.preview_coordinator.lifecycle().generation()
            && matches!(
                self.preview_coordinator.lifecycle(),
                explorer_model::PreviewLifecycle::Loading { .. }
                    | explorer_model::PreviewLifecycle::Visible { .. }
            )
        {
            let tab = self.state.tabs().active_tab();
            self.submit_command(explorer_model::ExplorerCommand::PreviewHost {
                context: explorer_model::RequestContext::new(tab.id, tab.generation),
                command: explorer_model::PreviewHostCommand::SetBounds(
                    explorer_model::PreviewHostBounds {
                        generation,
                        left_physical,
                        top_physical,
                        width_physical,
                        height_physical,
                        dpi,
                    },
                ),
            });
        }
    }

    fn prepare_hover_context_menu(
        &mut self,
        item_id: Option<explorer_model::ShellItemId>,
        extended_verbs: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !cfg!(windows) || self.service.is_none() {
            return;
        }
        let tab = self.state.tabs().active_tab();
        let target = ContextMenuHover {
            tab: tab.id,
            generation: tab.generation,
            item_id,
            extended_verbs,
            since: Instant::now(),
        };
        if self.context_menu_hover.as_ref().is_some_and(|previous| {
            previous.tab == target.tab
                && previous.generation == target.generation
                && previous.item_id == target.item_id
                && previous.extended_verbs == target.extended_verbs
                && previous.since.elapsed() < Duration::from_secs(15)
        }) {
            return;
        }
        let (owner, x, y) = chrome::context_menu_coordinates(window.mouse_position(), window);
        let point = explorer_model::MenuPoint { x, y };
        self.context_menu_hover = Some(target.clone());
        self.context_menu_hover_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(120))
                .await;
            let _ = this.update(cx, |this, _| {
                let tab = this.state.tabs().active_tab();
                if tab.id == target.tab && tab.generation == target.generation {
                    this.publish_context_lock_owner_items();
                    if let Some((service, request)) =
                        this.service
                            .as_ref()
                            .zip(this.state.context_menu_preparation(
                                target.item_id.as_ref(),
                                owner,
                                point,
                                target.extended_verbs,
                            ))
                    {
                        service.prepare_context_menu(request);
                    }
                }
            });
        }));
    }

    fn handle_action(
        &mut self,
        action: ExplorerAction,
        source: ActionSource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let ExplorerAction::PrepareContextMenu {
            item_id,
            extended_verbs,
        } = &action
        {
            self.prepare_hover_context_menu(item_id.clone(), *extended_verbs, window, cx);
            return;
        }
        if matches!(action, ExplorerAction::CancelFocusedInput) && self.cancel_window_tab_drag() {
            cx.stop_active_drag(window);
            cx.notify();
            return;
        }
        match action {
            ExplorerAction::BeginTabWindowDrag { tab_id } => {
                self.begin_window_tab_drag(tab_id, window);
                return;
            }
            ExplorerAction::UpdateTabWindowDrag { client_point } => {
                self.update_window_tab_drag(client_point);
                return;
            }
            ExplorerAction::FinishTabWindowDrag { client_x, client_y } => {
                self.finish_window_tab_drag((client_x, client_y), window, cx);
                return;
            }
            _ => {}
        }
        self.service_pump_last_activity = Instant::now();
        self.sync_active_file_scroll();
        if matches!(
            action,
            ExplorerAction::CloseActiveTab
                | ExplorerAction::CloseTab { .. }
                | ExplorerAction::ReopenClosed
        ) {
            // Observe closures from sibling processes before recording a local
            // tab close, keeping the combined undo order consistent.
            self.refresh_closed_windows();
        }
        if action == ExplorerAction::ReopenClosed
            && let Some(id) = self.state.most_recent_closed_window()
        {
            if self.restore_saved_window(id, None) {
                cx.notify();
            }
            return;
        }
        if let ExplorerAction::UpdatePreviewHostBoundary {
            parent_window,
            left_physical,
            top_physical,
            width_physical,
            height_physical,
            dpi,
        } = &action
        {
            // This is a layout measurement, not a click. It must not enter dispatch_action, which
            // closes the view menu and makes that menu flash shut on the next paint.
            self.apply_preview_host_boundary(
                *parent_window,
                *left_physical,
                *top_physical,
                *width_physical,
                *height_physical,
                *dpi,
            );
            return;
        }
        if let ExplorerAction::OpenBookmarkContextMenu { id, x, y } = action {
            self.state.open_bookmark_context_menu(id, x, y);
            cx.notify();
            return;
        }
        if action == ExplorerAction::CloseBookmarkContextMenu {
            self.state.close_bookmark_context_menu();
            cx.notify();
            return;
        }
        if let ExplorerAction::OpenBookmarkToolbarContextMenu { parent_id, x, y } = action {
            self.state
                .open_bookmark_toolbar_context_menu(parent_id, x, y);
            cx.notify();
            return;
        }
        if action == ExplorerAction::CloseBookmarkToolbarContextMenu {
            self.state.close_bookmark_toolbar_context_menu();
            cx.notify();
            return;
        }
        if action == ExplorerAction::CloseRemoteContextMenu {
            self.state.close_remote_context_menu();
            cx.notify();
        }
        if self.handle_linux_context_menu_action(&action, cx) {
            return;
        }
        if action == ExplorerAction::CloseNavigationFallbackContextMenu {
            self.state.close_navigation_fallback_context_menu();
            self.restore_menu_input_if_closed();
            cx.notify();
            return;
        }
        if self.state.bookmark_toolbar_context_menu().is_some()
            && !is_passive_pointer_action(&action)
        {
            self.state.close_bookmark_toolbar_context_menu();
            cx.notify();
        }
        if self.state.bookmark_context_menu().is_some() && !is_passive_pointer_action(&action) {
            self.state.close_bookmark_context_menu();
            cx.notify();
        }
        if self.state.navigation_fallback_context_menu().is_some()
            && !matches!(
                action,
                ExplorerAction::ShowNavigationContextMenu { .. }
                    | ExplorerAction::CloseNavigationFallbackContextMenu
            )
        {
            self.state.close_navigation_fallback_context_menu();
            cx.notify();
        }
        if let ExplorerAction::RequestRemoveBookmark { id } = action {
            self.present_bookmark_delete_window(id, cx);
            return;
        }
        if self.state.app_context_menu_open() && remote_context_menu_command_dismisses(&action) {
            self.state.close_remote_context_menu();
            cx.notify();
        }
        self.restore_menu_input_if_closed();
        if let ExplorerAction::OpenNavigationInNewTab { location } = action {
            self.handle_action(ExplorerAction::NewTab, source, window, cx);
            self.handle_action(
                ExplorerAction::ActivateNavigationItem { location },
                source,
                window,
                cx,
            );
            return;
        }
        if let ExplorerAction::OpenBookmarkInNewTab { id } = action {
            let is_folder = self
                .state
                .bookmarks()
                .entries()
                .iter()
                .find(|bookmark| bookmark.id == id)
                .is_some_and(|bookmark| bookmark.target.is_folder());
            if is_folder {
                self.handle_action(ExplorerAction::NewTab, source, window, cx);
                self.handle_action(ExplorerAction::ActivateBookmark { id }, source, window, cx);
            }
            return;
        }
        if let ExplorerAction::SetAppMenuPage(actions::AppMenuPage::ClosedWindows) = action {
            self.refresh_closed_windows();
        }
        if let ExplorerAction::RestoreClosedWindow { id, tab_index } = action {
            self.restore_saved_window(id, tab_index);
            cx.notify();
        }
        if action == ExplorerAction::HandoffToFileExplorer {
            let (tabs, active) = current_tab_locations(&self.state);
            if let Some(handoff) = self.handoff_to_file_explorer.clone() {
                match handoff(tabs, active) {
                    Ok(()) => self.state.request_close(),
                    Err(error) => tracing::warn!(%error, "converting back to File Explorer failed"),
                }
            }
        }
        if action == ExplorerAction::OpenFolderOptions {
            self.refresh_search_engine_availability();
        }
        if action == ExplorerAction::OpenFolderOptions
            && self
                .folder_options_window_observer
                .clone()
                .is_some_and(|observer| observer(false, None, cx))
        {
            // Repeated invocation activates the existing native window and
            // deliberately preserves its current uncommitted draft.
            return;
        }
        if let ExplorerAction::SubmitAddress(value) = &action
            && self.try_launch_command_prompt(value, cx)
        {
            return;
        }
        if let ExplorerAction::RunBulkFolderPreset { count } = &action {
            let parent = self.state.active_location_for_extension_command();
            match (
                parent,
                extension_commands::generate_bulk_folder_names(*count),
            ) {
                (Some(parent), Ok(names)) => {
                    self.execute_extension_file_operation_batch(names.into_iter().map(|name| {
                        explorer_model::FileOperationRequest {
                            kind: explorer_model::FileOperationKind::CreateFolder {
                                parent: parent.clone(),
                                name,
                            },
                            flags: explorer_model::FileOperationFlags::default(),
                        }
                    }));
                }
                (None, _) => {
                    tracing::warn!("bulk-folder command requires an active destination");
                }
                (_, Err(error)) => {
                    tracing::warn!(%error, "bulk-folder command validation failed");
                }
            }
        }
        if let ExplorerAction::RunExifRenamePreset { preset } = &action {
            let items = self.state.selected_items_for_extension_command();
            match extension_commands::exif_rename_requests(&items, *preset) {
                Ok(requests) => {
                    self.execute_extension_file_operation_batch(requests);
                }
                Err(error) => {
                    tracing::warn!(%error, "EXIF rename command validation failed");
                }
            }
        }
        if let ExplorerAction::OpenExtensionAuthorWebsite { index } = action {
            if let Some(extension) = self.state.extensions().get(index)
                && extension.author_website.starts_with("https://")
            {
                cx.open_url(extension.author_website);
            }
            return;
        }
        if let ExplorerAction::OpenExtensionCommunityWebsite { index } = action {
            if let Some(extension) = self.state.extensions().get(index)
                && extension.community_website.starts_with("https://")
            {
                cx.open_url(extension.community_website);
            }
            return;
        }
        if action == ExplorerAction::ToggleCodeLinesDetail {
            let current = self.code_lines_visuals.first().map_or(
                code_lines_column::CodeLinesDisplayMode::default(),
                |visuals| visuals.config.display,
            );
            let next = match current {
                code_lines_column::CodeLinesDisplayMode::CodeOnly => {
                    code_lines_column::CodeLinesDisplayMode::WithCommentAndBlank
                }
                code_lines_column::CodeLinesDisplayMode::WithCommentAndBlank => {
                    code_lines_column::CodeLinesDisplayMode::CodeOnly
                }
            };
            self.code_lines_display_override = Some(next);
            for visuals in &mut self.code_lines_visuals {
                visuals.config.display = next;
            }
            tracing::info!(
                display = ?next,
                columns = self.code_lines_visuals.len(),
                "Code lines detail display changed"
            );
            cx.notify();
            return;
        }
        if action == ExplorerAction::ToggleFolderSizeProportionalBar {
            let current = self.folder_size_visuals.as_ref().map_or(
                folder_size_column::FolderSizeDisplayMode::default(),
                |visuals| visuals.config.folder_size_display,
            );
            let next = match current {
                folder_size_column::FolderSizeDisplayMode::BarAndText => {
                    folder_size_column::FolderSizeDisplayMode::TextOnly
                }
                folder_size_column::FolderSizeDisplayMode::TextOnly => {
                    folder_size_column::FolderSizeDisplayMode::BarAndText
                }
            };
            self.folder_size_display_override = Some(next);
            if let Some(visuals) = self.folder_size_visuals.as_mut() {
                visuals.config.folder_size_display = next;
            }
            cx.notify();
            return;
        }
        if matches!(
            action,
            ExplorerAction::NewTab
                | ExplorerAction::ReopenClosed
                | ExplorerAction::CloseActiveTab
                | ExplorerAction::CloseTab { .. }
                | ExplorerAction::ActivateTab { .. }
                | ExplorerAction::NextTab
                | ExplorerAction::PreviousTab
        ) {
            self.cancel_active_folder_size_context();
            self.cancel_active_code_lines_context();
        }
        self.capture_durable_window_placement(window, cx);
        if matches!(
            action,
            ExplorerAction::OpenNavigationHistory { .. }
                | ExplorerAction::OpenDetailsColumnMenu { .. }
        ) {
            self.navigation_history_release_deadline =
                Some(Instant::now() + Duration::from_millis(250));
        } else if matches!(action, ExplorerAction::ShowContextMenu { .. }) {
            let suppress_release = self
                .navigation_history_release_deadline
                .is_some_and(|deadline| Instant::now() <= deadline);
            self.navigation_history_release_deadline = None;
            if suppress_release {
                // Opening a popup on right-button down can retarget the matching release to the
                // file view after rerender. Scope suppression to this one gesture; later item
                // context menus are never gated by potentially stale popup state.
                tracing::debug!("ignoring popup release retargeted into the file view");
                return;
            }
        }
        if let ExplorerAction::SelectItem { row_index } = &action {
            tracing::debug!(row_index, "selecting exact presentation row");
        }
        if let ExplorerAction::ShowContextMenu { item_id, .. } = &action {
            tracing::debug!(
                item_identity = ?item_id.as_ref().map(explorer_model::ShellItemId::provider_bytes),
                "opening context menu for exact hit identity"
            );
        }
        let mut durable_action = is_durable_action(&action);
        if matches!(
            action,
            ExplorerAction::ApplyFolderOptions | ExplorerAction::ConfirmFolderOptions
        ) {
            if !self.persist_folder_options_draft() {
                self.state.reject_folder_options_apply(
                    state::FolderOptionsApplyFailureV1::Persistence,
                    self.catalog().t("status-folder-options-save-failed"),
                );
                tracing::warn!(
                    action = action.name(),
                    "Folder Options persistence rejected before applying the draft"
                );
                cx.notify();
                return;
            }
            // The prospective snapshot was persisted above so the reducer can
            // now publish it atomically without a second observer submission.
            durable_action = false;
        }
        let address_is_editing = matches!(
            self.state.tabs().active_tab().view.address.mode,
            explorer_model::AddressBarMode::Editing
                | explorer_model::AddressBarMode::NavigationError
        );
        if address_is_editing && should_end_address_edit(&action, source) {
            self.state.cancel_address_edit();
        }
        if self.state.rename_editor().is_some() && should_cancel_inline_rename(&action) {
            self.cancel_inline_rename();
            self.rename_input = None;
        } else if self.state.rename_editor().is_some() && should_end_inline_rename(&action, source)
        {
            match self
                .state
                .commit_inline_rename(explorer_model::RenameCommitTrigger::Blur)
            {
                Ok(Some(request)) => {
                    self.execute_file_operation(request);
                    self.rename_input = None;
                }
                Ok(None) => self.rename_input = None,
                Err(_) => {}
            }
        }
        let implicit_scrollbar_terminal = match &action {
            ExplorerAction::NewTab
            | ExplorerAction::ReopenClosed
            | ExplorerAction::CloseActiveTab
            | ExplorerAction::ActivateTab { .. }
            | ExplorerAction::CloseTab { .. }
            | ExplorerAction::NextTab
            | ExplorerAction::PreviousTab => Some(interaction::ScrollbarTerminal::TabSwitch),
            ExplorerAction::SetViewMode(_) => Some(interaction::ScrollbarTerminal::ViewSwitch),
            ExplorerAction::CloseWindow => Some(interaction::ScrollbarTerminal::WindowClose),
            _ => None,
        };
        if let Some(reason) = implicit_scrollbar_terminal {
            self.terminate_scrollbar_drag(reason, source);
            self.terminate_details_column_resize();
            self.state.end_column_preview_resize();
            self.state.end_column_horizontal_scroll();
            self.state.end_column_vertical_scroll();
            self.state.end_column_width_resize();
            if self.state.end_marquee() {
                self.pointer_capture.take();
            }
        }
        let drag_before = matches!(
            action,
            ExplorerAction::BeginFileDrag { .. } | ExplorerAction::CancelFileDrag
        )
        .then(|| format!("{:?}", self.state.drag_session().state()));
        let focused_before = self.state.focused_surface();
        let seven_z_enabled_before = self.state.extension_enabled("rust-7z-virtual-folder");
        let mft_cache_memory_mb_before = self.state.view_settings().mft_folder_cache_memory_mb;
        let cache_budgets_before = self.state.view_settings().cache_budgets;
        let directory_facts_demand_before =
            DirectoryFactsDemandV1::from_settings(&self.state.view_settings());
        let ((), measurement) = measure_callback(action.name(), || {
            dispatch_action(&mut self.state, action.clone(), source);
        });
        self.sync_active_file_scroll();
        if matches!(
            action,
            ExplorerAction::NewTab
                | ExplorerAction::ReopenClosed
                | ExplorerAction::CloseActiveTab
                | ExplorerAction::CloseTab { .. }
                | ExplorerAction::ActivateTab { .. }
                | ExplorerAction::NextTab
                | ExplorerAction::PreviousTab
        ) {
            self.prune_closed_file_scrolls();
        }
        if let Some(before) = drag_before {
            let after = format!("{:?}", self.state.drag_session().state());
            // Every visible row receives mouse-up. Releasing while no drag is
            // active used to write one warning per row into the error log.
            let idle_release = matches!(action, ExplorerAction::CancelFileDrag)
                && before == "Idle"
                && after == "Idle";
            if !idle_release {
                interaction_log::record_ui_interaction(
                    if matches!(action, ExplorerAction::CancelFileDrag) {
                        "pointer_drag_release"
                    } else {
                        "pointer_drag_begin"
                    },
                    &format!("action={} before={before} after={after}", action.name()),
                );
            }
        }
        if matches!(
            action,
            ExplorerAction::ToggleTransferPanel | ExplorerAction::CloseTransferPanel
        ) && let Some(observer) = self.transfer_window_observer.clone()
        {
            let owner_hwnd = pointer_capture::window_handle_value(window)
                .and_then(|hwnd| u64::try_from(hwnd).ok())
                .unwrap_or_default();
            let _ = observer(
                transfer_center_window::TransferWindowRequestV1 {
                    visible: self.state.transfer_panel_open(),
                    owner_hwnd,
                    owner_bounds: window.window_bounds().get_bounds(),
                },
                cx,
            );
        }
        if let ExplorerAction::OpenDetailsColumnMenu {
            column,
            owner_window,
            screen_x,
            screen_y,
            ..
        } = &action
            && let Some(observer) = self.details_column_menu_popup_observer.clone()
        {
            let (entries, popup_actions) = self.details_column_popup_model(column);
            let settings = self.state.view_settings();
            let session_id = self.state.begin_details_column_popup_session();
            let request = DetailsColumnMenuPopupRequest {
                owner_window: *owner_window,
                screen_x: *screen_x,
                screen_y: *screen_y,
                dark: self.state.windows_dark(),
                immersive: settings.immersive_native_context_menus,
                session_id,
                entries,
            };
            dispatch_action(
                &mut self.state,
                ExplorerAction::CloseDetailsColumnMenu,
                source,
            );
            let _ = observer(request, popup_actions, cx);
            cx.notify();
        }
        let directory_facts_demand_after =
            DirectoryFactsDemandV1::from_settings(&self.state.view_settings());
        if directory_facts_demand_before != directory_facts_demand_after {
            if !directory_facts_demand_after.any() {
                self.folder_size_requested
                    .retain(|(_, _, _, require_directory_facts)| !*require_directory_facts);
            } else if !directory_facts_demand_before.any() {
                // A visible count column is an explicit activation event. Drop
                // any obsolete count-only suppression key and submit current
                // folder rows now; no refresh or navigation is required.
                self.folder_size_requested
                    .retain(|(_, _, _, require_directory_facts)| !*require_directory_facts);
                self.submit_folder_size_requests();
            }
        }
        if matches!(
            action,
            ExplorerAction::ApplyFolderOptions | ExplorerAction::ConfirmFolderOptions
        ) && self.state.view_settings().mft_folder_cache_memory_mb != mft_cache_memory_mb_before
        {
            self.folder_size_requested.clear();
            if let Some(visuals) = self.folder_size_visuals.as_mut() {
                visuals.values.clear();
            }
        }
        if matches!(
            action,
            ExplorerAction::ApplyFolderOptions | ExplorerAction::ConfirmFolderOptions
        ) && self.state.view_settings().cache_budgets != cache_budgets_before
            && let Some(runtime) = self.visual_column_runtime.as_ref()
        {
            runtime.configure_cache_budgets(self.state.view_settings().cache_budgets);
        }
        if action == ExplorerAction::AddLuaBookmark {
            self.state.begin_bookmark_editor(None);
            cx.on_next_frame(window, |this, _, cx| {
                this.present_bookmark_editor_window(cx);
            });
            cx.notify();
        }
        if let ExplorerAction::AddPathBookmark { parent_id, kind } = action {
            let selected_location = self
                .state
                .selected_items_for_extension_command()
                .into_iter()
                .next()
                .map(|item| item.location);
            let location =
                selected_location.or_else(|| self.state.active_location_for_extension_command());
            let payload = location.as_ref().map_or_else(
                String::new,
                explorer_model::LocationDescriptor::editable_text,
            );
            let name = location
                .as_ref()
                .and_then(explorer_model::LocationDescriptor::path)
                .and_then(std::path::Path::file_name)
                .map_or_else(
                    || self.catalog().t("dialog-new-bookmark-default"),
                    |name| name.to_string_lossy().into_owned(),
                );
            let target = match kind {
                actions::BookmarkPathKind::Folder => {
                    explorer_model::BookmarkTarget::FolderPath { path: payload }
                }
                actions::BookmarkPathKind::File => {
                    explorer_model::BookmarkTarget::FilePath { path: payload }
                }
            };
            self.state
                .begin_new_bookmark_editor_in(name, target, parent_id);
            cx.on_next_frame(window, |this, _, cx| {
                this.present_bookmark_editor_window(cx);
            });
            cx.notify();
        }
        if let ExplorerAction::EditBookmark { id } = action {
            self.state.begin_bookmark_editor(Some(id));
            cx.on_next_frame(window, |this, _, cx| {
                this.present_bookmark_editor_window(cx);
            });
            cx.notify();
        }
        if action == ExplorerAction::CancelBookmarkEditor {
            self.state.cancel_bookmark_editor();
            cx.notify();
        }
        if action == ExplorerAction::SaveBookmarkEditor {
            let draft = self.state.bookmark_editor().cloned();
            if let Some(mutation) = self.state.commit_bookmark_editor() {
                self.state
                    .set_bookmark_notice(self.catalog().t("status-bookmark-saved"));
                if !self.notify_durable_state() {
                    self.state.rollback_bookmark(mutation);
                    if let Some(draft) = draft {
                        self.state.restore_bookmark_editor(draft);
                    }
                    self.state
                        .set_bookmark_notice(self.catalog().t("status-bookmark-save-failed"));
                } else {
                    self.submit_bookmark_icon_loads(true);
                }
            } else {
                self.state
                    .set_bookmark_notice(self.catalog().t("status-bookmark-name-required"));
            }
            cx.notify();
        }
        if let ExplorerAction::SelectBookmarkDestination { parent_id } = action {
            self.state.select_bookmark_editor_parent(parent_id);
            cx.notify();
        }
        if let ExplorerAction::AddBookmarkFolder { parent_id } = action {
            self.state.begin_new_bookmark_folder_editor(
                parent_id,
                self.catalog().t("dialog-new-folder-default"),
            );
            self.present_bookmark_folder_editor_window(cx);
            cx.notify();
        }
        if let ExplorerAction::EditBookmarkFolder { id } = action {
            self.state.begin_bookmark_folder_editor(id);
            self.present_bookmark_folder_editor_window(cx);
            cx.notify();
        }
        if action == ExplorerAction::CancelBookmarkFolderEditor {
            self.state.cancel_bookmark_folder_editor();
            cx.notify();
        }
        if action == ExplorerAction::SaveBookmarkFolderEditor {
            let draft = self.state.bookmark_folder_editor().cloned();
            let creating = draft.as_ref().is_some_and(|editor| editor.id.is_none());
            if let Some(mutation) = self.state.commit_bookmark_folder_editor() {
                if !self.notify_durable_state() {
                    self.state.rollback_bookmark(mutation);
                    if let Some(draft) = draft {
                        self.state.restore_bookmark_folder_editor(draft);
                    }
                    self.state
                        .set_bookmark_notice(self.catalog().t(if creating {
                            "status-bookmark-folder-save-failed"
                        } else {
                            "status-bookmark-folder-rename-failed"
                        }));
                } else {
                    self.state
                        .set_bookmark_notice(self.catalog().t(if creating {
                            "status-bookmark-folder-created"
                        } else {
                            "status-bookmark-folder-renamed"
                        }));
                }
            } else {
                self.state
                    .set_bookmark_notice(self.catalog().t("status-bookmark-folder-name-required"));
            }
            cx.notify();
        }
        if let ExplorerAction::RemoveBookmarkFolder { id } = action {
            self.state.request_bookmark_folder_delete(id);
            let snapshot = self.state.bookmark_folder_delete_confirmation().and_then(
                |(pending_id, descendant_count)| {
                    self.state.bookmarks().folder(pending_id).map(|folder| {
                        bookmark_folder_delete_window::BookmarkFolderDeleteWindowSnapshotV1 {
                            id: pending_id,
                            name: folder.name.clone(),
                            descendant_count,
                        }
                    })
                },
            );
            let opened = snapshot.is_some_and(|snapshot| {
                self.bookmark_folder_delete_window_observer
                    .clone()
                    .is_some_and(|observer| observer(snapshot, cx))
            });
            if !opened {
                self.state.cancel_bookmark_folder_delete();
                self.state.set_bookmark_notice(
                    self.catalog()
                        .t("status-bookmark-folder-delete-window-failed"),
                );
            }
            cx.notify();
        }
        if action == ExplorerAction::CancelRemoveBookmarkFolder {
            self.state.cancel_bookmark_folder_delete();
            cx.notify();
        }
        if action == ExplorerAction::ConfirmRemoveBookmarkFolder
            && let Some(id) = self.state.take_bookmark_folder_delete()
        {
            let mutation = self.state.remove_bookmark_folder(id, true);
            if mutation.changed() {
                if !self.notify_durable_state() {
                    self.state.rollback_bookmark(mutation);
                    self.state.set_bookmark_notice(
                        self.catalog().t("status-bookmark-folder-remove-failed"),
                    );
                } else {
                    self.state
                        .set_bookmark_notice(self.catalog().t("status-bookmark-folder-removed"));
                }
                cx.notify();
            }
        }
        if action == ExplorerAction::RemoveEditingBookmark {
            if let Some(id) = self.state.bookmark_editor().and_then(|editor| editor.id) {
                let mutation = self.state.remove_bookmark(id);
                if mutation.changed() {
                    if !self.notify_durable_state() {
                        self.state.rollback_bookmark(mutation);
                        self.state
                            .set_bookmark_notice(self.catalog().t("status-bookmark-remove-failed"));
                    } else {
                        self.state.cancel_bookmark_editor();
                        self.state
                            .set_bookmark_notice(self.catalog().t("status-bookmark-removed"));
                    }
                    cx.notify();
                }
            } else {
                self.state.cancel_bookmark_editor();
                cx.notify();
            }
        }
        if action == ExplorerAction::ToggleBookmarkManager
            || action == ExplorerAction::OpenBookmarkManagerHistory
        {
            self.present_bookmark_manager_window(cx);
            self.state.clear_open_bookmark_manager_on_history();
            cx.notify();
        }
        if let ExplorerAction::AddBookmarkSeparator { parent_id } = action {
            self.state.push_bookmark_undo();
            let mutation = self.state.add_bookmark_separator(parent_id);
            if mutation.changed() && self.notify_durable_state() {
                self.state
                    .set_bookmark_notice(self.catalog().t("status-bookmark-separator-added"));
            }
            cx.notify();
        }
        if action == ExplorerAction::UndoBookmarkChange {
            if self.state.undo_bookmarks() && self.notify_durable_state() {
                self.state
                    .set_bookmark_notice(self.catalog().t("status-bookmark-undone"));
            } else {
                self.state
                    .set_bookmark_notice(self.catalog().t("status-bookmark-nothing-to-undo"));
            }
            cx.notify();
        }
        if action == ExplorerAction::RedoBookmarkChange {
            if self.state.redo_bookmarks() && self.notify_durable_state() {
                self.state
                    .set_bookmark_notice(self.catalog().t("status-bookmark-redone"));
            } else {
                self.state
                    .set_bookmark_notice(self.catalog().t("status-bookmark-nothing-to-redo"));
            }
            cx.notify();
        }
        if action == ExplorerAction::ExportBookmarksHtml {
            let html = self.state.bookmarks().to_netscape_html();
            let dir = chrome::bookmark_history_dir()
                .or_else(|| std::env::var_os("USERPROFILE").map(std::path::PathBuf::from))
                .unwrap_or_else(|| std::path::PathBuf::from("."));
            let receiver = cx.prompt_for_new_path(&dir, Some("bookmarks.html"));
            let jobs = self.bookmark_jobs.clone();
            cx.spawn(async move |this, cx| {
                let picked = receiver.await.ok().and_then(Result::ok).flatten();
                let Some(path) = picked else {
                    return;
                };
                // Counted only after the dialog: picking a path is the user's own wait.
                let job = jobs.start();
                // The chosen file may be on a slow or network volume; never write on the UI thread.
                let written = cx
                    .background_executor()
                    .spawn(async move { std::fs::write(&path, &html) })
                    .await;
                drop(job);
                let _ = this.update(cx, |this, cx| {
                    match written {
                        Ok(()) => this
                            .state
                            .set_bookmark_notice(this.catalog().t("status-bookmark-html-exported")),
                        Err(error) => this.state.set_bookmark_notice({
                            let mut args = explorer_i18n::FluentArgs::new();
                            args.set("error", error.to_string());
                            this.catalog()
                                .t_args("status-bookmark-backup-failed", &args)
                        }),
                    }
                    cx.notify();
                });
            })
            .detach();
        }
        if action == ExplorerAction::ImportBookmarksHtml {
            let receiver = cx.prompt_for_paths(gpui::PathPromptOptions {
                files: true,
                directories: false,
                multiple: false,
                prompt: Some(self.catalog().t("menu-import-html").into()),
            });
            cx.spawn(async move |this, cx| {
                let picked = receiver.await.ok().and_then(Result::ok).flatten();
                let Some(path) = picked.and_then(|paths| paths.into_iter().next()) else {
                    return;
                };
                let _ = this.update(cx, |this, cx| {
                    this.import_bookmarks_from_path(path, "status-bookmark-html-imported", cx);
                });
            })
            .detach();
        }
        if action == ExplorerAction::BackupBookmarksToDisk {
            // Serialize and write the snapshot on the background executor; the UI thread only
            // receives the outcome notice.
            let bookmarks = self.state.bookmarks().clone();
            let job = self.bookmark_jobs.start();
            let saved = cx
                .background_executor()
                .spawn(async move { save_bookmark_history(&bookmarks) });
            cx.spawn(async move |this, cx| {
                let saved = saved.await;
                drop(job);
                let _ = this.update(cx, |this, cx| {
                    match saved {
                        Ok(()) => this
                            .state
                            .set_bookmark_notice(this.catalog().t("status-bookmark-backup-saved")),
                        Err(error) => this.state.set_bookmark_notice({
                            let mut args = explorer_i18n::FluentArgs::new();
                            args.set("error", error);
                            this.catalog()
                                .t_args("status-bookmark-backup-failed", &args)
                        }),
                    }
                    cx.notify();
                });
            })
            .detach();
        }
        if let ExplorerAction::RestoreBookmarksBackup { path } = &action {
            // Read and parse the backup off the UI thread; only the parsed tree is applied here.
            let path = path.clone();
            let job = self.bookmark_jobs.start();
            let loaded = cx.background_executor().spawn(async move {
                std::fs::read_to_string(path)
                    .ok()
                    .and_then(|text| load_bookmarks_from_text(&text))
            });
            cx.spawn(async move |this, cx| {
                let loaded = loaded.await;
                drop(job);
                let _ = this.update(cx, |this, cx| {
                    match loaded {
                        Some(bookmarks) => {
                            this.state.push_bookmark_undo();
                            this.state.configure_bookmarks(bookmarks);
                            if this.notify_durable_state() {
                                this.state.set_bookmark_notice(
                                    this.catalog().t("status-bookmark-backup-restored"),
                                );
                            }
                        }
                        None => this.state.set_bookmark_notice(
                            this.catalog().t("status-bookmark-import-invalid"),
                        ),
                    }
                    cx.notify();
                });
            })
            .detach();
        }
        if action == ExplorerAction::ImportBookmarksFromBrowsers {
            // Browser bookmark stores are often megabytes of JSON (measured ~400 ms on the UI
            // thread); read and parse them on the background executor.
            let job = self.bookmark_jobs.start();
            let imported = cx
                .background_executor()
                .spawn(async { import_bookmarks_from_installed_browsers() });
            cx.spawn(async move |this, cx| {
                let imported = imported.await;
                drop(job);
                let _ = this.update(cx, |this, cx| {
                    if let Some(bookmarks) = imported {
                        this.state.push_bookmark_undo();
                        this.state.configure_bookmarks(bookmarks);
                        if this.notify_durable_state() {
                            this.state.set_bookmark_notice(
                                this.catalog().t("status-bookmark-browser-imported"),
                            );
                        }
                    } else {
                        this.state.set_bookmark_notice(
                            this.catalog().t("status-bookmark-import-invalid"),
                        );
                    }
                    cx.notify();
                });
            })
            .detach();
        }
        if action == ExplorerAction::BackupBookmarksToClipboard {
            match serde_json::to_string_pretty(self.state.bookmarks()) {
                Ok(text) => {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                    self.state
                        .set_bookmark_notice(self.catalog().t("status-bookmark-backup-copied"));
                }
                Err(error) => self.state.set_bookmark_notice({
                    let mut args = explorer_i18n::FluentArgs::new();
                    args.set("error", error.to_string());
                    self.catalog()
                        .t_args("status-bookmark-backup-failed", &args)
                }),
            }
            cx.notify();
        }
        if action == ExplorerAction::ImportBookmarksFromClipboard {
            let receiver = cx.prompt_for_paths(gpui::PathPromptOptions {
                files: true,
                directories: false,
                multiple: false,
                prompt: Some(self.catalog().t("menu-choose-file").into()),
            });
            cx.spawn(async move |this, cx| {
                let picked = receiver.await.ok().and_then(Result::ok).flatten();
                let Some(path) = picked.and_then(|paths| paths.into_iter().next()) else {
                    return;
                };
                let _ = this.update(cx, |this, cx| {
                    this.import_bookmarks_from_path(path, "status-bookmark-imported", cx);
                });
            })
            .detach();
        }
        if action == ExplorerAction::ToggleBookmarkOverflow {
            self.state.toggle_bookmark_overflow();
            cx.notify();
        }
        if let ExplorerAction::ToggleBookmarkFolderMenu { id } = action {
            self.state.toggle_bookmark_folder_menu(id);
            cx.notify();
        }
        if let ExplorerAction::ToggleBookmarkFolderExpanded { id } = action {
            self.state.toggle_bookmark_folder_expanded(id);
            cx.notify();
        }
        if let ExplorerAction::RemoveBookmark { id } = action {
            let mutation = self.state.remove_bookmark(id);
            if mutation.changed() {
                self.state
                    .set_bookmark_notice(self.catalog().t("status-bookmark-removed"));
                if !self.notify_durable_state() {
                    self.state.rollback_bookmark(mutation);
                    self.state.set_bookmark_notice(
                        self.catalog().t("status-bookmark-removal-save-failed"),
                    );
                }
                cx.notify();
            }
        }
        if let ExplorerAction::UpdateBookmarkDropCue { cue } = action {
            if self.state.update_bookmark_drop_cue(cue) {
                cx.notify();
            }
        }
        if let ExplorerAction::MoveBookmark { id, destination } = action {
            self.state.update_bookmark_drop_cue(None);
            let mutation = self.state.reorder_bookmark(id, destination);
            if mutation.changed() {
                self.state
                    .set_bookmark_notice(self.catalog().t("status-bookmark-order-updated"));
                if !self.notify_durable_state() {
                    self.state.rollback_bookmark(mutation);
                    self.state
                        .set_bookmark_notice(self.catalog().t("status-bookmark-order-save-failed"));
                }
                cx.notify();
            }
        }
        if let ExplorerAction::PlaceBookmark {
            id,
            parent_id,
            destination,
        } = action
        {
            self.state.update_bookmark_drop_cue(None);
            let mutation = self.state.place_bookmark(id, parent_id, destination);
            if mutation.changed() {
                self.state
                    .set_bookmark_notice(self.catalog().t("status-bookmark-order-updated"));
                if !self.notify_durable_state() {
                    self.state.rollback_bookmark(mutation);
                    self.state
                        .set_bookmark_notice(self.catalog().t("status-bookmark-order-save-failed"));
                }
                cx.notify();
            }
        }
        if let ExplorerAction::CommitBookmarkDrop { id } = action {
            let mutation = self.state.commit_bookmark_drop(id);
            if mutation.changed() {
                self.state
                    .set_bookmark_notice(self.catalog().t("status-bookmark-order-updated"));
                if !self.notify_durable_state() {
                    self.state.rollback_bookmark(mutation);
                    self.state
                        .set_bookmark_notice(self.catalog().t("status-bookmark-order-save-failed"));
                }
                cx.notify();
            } else {
                cx.notify();
            }
        }
        if let ExplorerAction::MoveBookmarkToFolder { id, parent_id } = action {
            self.state.update_bookmark_drop_cue(None);
            let mutation = self.state.move_bookmark_to_folder(id, parent_id);
            if mutation.changed() {
                self.state
                    .set_bookmark_notice(self.catalog().t("status-bookmark-moved"));
                if !self.notify_durable_state() {
                    self.state.rollback_bookmark(mutation);
                    self.state
                        .set_bookmark_notice(self.catalog().t("status-bookmark-move-save-failed"));
                }
                cx.notify();
            }
        }
        if action == ExplorerAction::AddSelectedToBookmarks {
            if let Some(item) = self.state.first_selected_entry() {
                let target = if item.is_container {
                    explorer_model::BookmarkTarget::Folder {
                        location: item.location.clone(),
                    }
                } else {
                    explorer_model::BookmarkTarget::File {
                        location: item.location.clone(),
                    }
                };
                let name = item
                    .location
                    .path()
                    .and_then(std::path::Path::file_name)
                    .map_or_else(
                        || self.catalog().t("dialog-new-bookmark-default"),
                        |name| name.to_string_lossy().into_owned(),
                    );
                self.state.begin_new_bookmark_editor(name, target);
                cx.on_next_frame(window, |this, _, cx| {
                    this.present_bookmark_editor_window(cx);
                });
                cx.notify();
            }
        }
        if let ExplorerAction::ToggleCurrentFolderBookmark { screen_x, screen_y } = action {
            self.bookmark_editor_anchor = Some((screen_x, screen_y));
            if let Some((target, existing_id)) = self.state.current_folder_bookmark_target_and_id()
            {
                if let Some(id) = existing_id {
                    self.state.begin_bookmark_editor(Some(id));
                } else {
                    let name = match &target {
                        explorer_model::BookmarkTarget::Folder { location }
                        | explorer_model::BookmarkTarget::File { location } => location
                            .path()
                            .and_then(std::path::Path::file_name)
                            .map(|name| name.to_string_lossy().into_owned())
                            .or_else(|| match location {
                                explorer_model::LocationDescriptor::Virtual(remote) => remote
                                    .components
                                    .last()
                                    .cloned()
                                    .or_else(|| remote.public_authority.clone()),
                                _ => None,
                            })
                            .unwrap_or_else(|| self.catalog().t("dialog-new-bookmark-default")),
                        explorer_model::BookmarkTarget::FolderPath { path }
                        | explorer_model::BookmarkTarget::FilePath { path } => {
                            std::path::Path::new(path).file_name().map_or_else(
                                || self.catalog().t("dialog-new-bookmark-default"),
                                |name| name.to_string_lossy().into_owned(),
                            )
                        }
                        explorer_model::BookmarkTarget::LuaScript { .. }
                        | explorer_model::BookmarkTarget::Separator => {
                            tracing::error!(
                                "bookmark folder menu tried to edit a Lua or separator target"
                            );
                            self.catalog().t("dialog-new-bookmark-default")
                        }
                    };
                    self.state.begin_new_bookmark_editor(name, target);
                }
                cx.on_next_frame(window, |this, _, cx| {
                    this.present_bookmark_editor_window(cx);
                });
                cx.notify();
            }
        }
        if let ExplorerAction::ActivateBookmark { id } = action {
            self.state.dismiss_bookmark_browse_menus();
            let _ = self.state.bookmarks_record_visit(id);
            cx.notify();
            let bookmark = self
                .state
                .bookmarks()
                .entries()
                .iter()
                .find(|bookmark| bookmark.id == id)
                .cloned();
            if let Some(bookmark) = bookmark {
                match bookmark.target {
                    explorer_model::BookmarkTarget::Folder { location } => {
                        if matches!(location, explorer_model::LocationDescriptor::FileSystem(_))
                            && !location.path().is_some_and(std::path::Path::is_dir)
                        {
                            self.state.set_bookmark_notice(
                                self.catalog().t("status-bookmark-folder-missing"),
                            );
                            cx.notify();
                            return;
                        }
                        self.handle_action(
                            ExplorerAction::ActivateNavigationItem { location },
                            ActionSource::Mouse,
                            window,
                            cx,
                        );
                    }
                    explorer_model::BookmarkTarget::FolderPath { path } => {
                        let location = resolve_bookmark_path(&path);
                        if matches!(location, explorer_model::LocationDescriptor::FileSystem(_))
                            && !location.path().is_some_and(std::path::Path::is_dir)
                        {
                            self.state.set_bookmark_notice(
                                self.catalog().t("status-bookmark-path-unavailable"),
                            );
                            cx.notify();
                            return;
                        }
                        self.handle_action(
                            ExplorerAction::ActivateNavigationItem { location },
                            ActionSource::Mouse,
                            window,
                            cx,
                        );
                    }
                    explorer_model::BookmarkTarget::File { location } => {
                        let now = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map_or(0, |value| value.as_secs());
                        let (size_bytes, type_display) = state::run_record_fs_details(&location);
                        let _ = self.state.record_run(
                            bookmark.name.clone(),
                            location.clone(),
                            size_bytes,
                            type_display,
                            now,
                        );
                        let result = self
                            .bookmark_file_launcher
                            .as_ref()
                            .ok_or_else(|| {
                                self.catalog()
                                    .t("status-bookmark-file-launcher-unavailable")
                            })
                            .and_then(|launcher| launcher(location));
                        self.state.set_bookmark_notice(match result {
                            Ok(()) => self.catalog().t("status-bookmark-opened"),
                            Err(error) => {
                                let mut args = explorer_i18n::FluentArgs::new();
                                args.set("error", error);
                                self.catalog().t_args("status-bookmark-open-failed", &args)
                            }
                        });
                        cx.notify();
                    }
                    explorer_model::BookmarkTarget::FilePath { path } => {
                        let location = resolve_bookmark_path(&path);
                        let now = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map_or(0, |value| value.as_secs());
                        let (size_bytes, type_display) = state::run_record_fs_details(&location);
                        let _ = self.state.record_run(
                            bookmark.name.clone(),
                            location.clone(),
                            size_bytes,
                            type_display,
                            now,
                        );
                        let result = self
                            .bookmark_file_launcher
                            .as_ref()
                            .ok_or_else(|| {
                                self.catalog()
                                    .t("status-bookmark-file-launcher-unavailable")
                            })
                            .and_then(|launcher| launcher(location));
                        self.state.set_bookmark_notice(match result {
                            Ok(()) => self.catalog().t("status-bookmark-opened"),
                            Err(error) => {
                                let mut args = explorer_i18n::FluentArgs::new();
                                args.set("error", error);
                                self.catalog().t_args("status-bookmark-open-failed", &args)
                            }
                        });
                        cx.notify();
                    }
                    explorer_model::BookmarkTarget::LuaScript { source } => {
                        let current_folder = self
                            .state
                            .active_location_for_extension_command()
                            .and_then(|location| location.path().map(std::path::Path::to_path_buf));
                        let request = match lua_bookmark_request(source, current_folder) {
                            Ok(request) => request,
                            Err(notice) => {
                                self.state.set_bookmark_notice(self.catalog().t(notice));
                                cx.notify();
                                return;
                            }
                        };
                        cx.spawn(async move |this, cx| {
                            let result = cx
                                .background_executor()
                                .spawn(async move {
                                    explorer_automation::execute_lua_bookmark(&request)
                                })
                                .await;
                            let _ = this.update(cx, |this, cx| {
                                this.state.set_bookmark_notice(lua_bookmark_notice(
                                    this.catalog(),
                                    result,
                                ));
                                cx.notify();
                            });
                        })
                        .detach();
                    }
                    explorer_model::BookmarkTarget::Separator => {}
                }
            }
        }
        if let ExplorerAction::LaunchRunRecord { index } = action {
            if let Some(record) = self.state.run_log().get(index).cloned() {
                if state::run_record_can_launch(&record.location) {
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |value| value.as_secs());
                    let _ = self.state.record_run(
                        record.display_name.clone(),
                        record.location.clone(),
                        record.size_bytes,
                        record.type_display.clone(),
                        now,
                    );
                    let result = self
                        .bookmark_file_launcher
                        .as_ref()
                        .ok_or_else(|| {
                            self.catalog()
                                .t("status-bookmark-file-launcher-unavailable")
                        })
                        .and_then(|launcher| launcher(record.location));
                    self.state.set_bookmark_notice(match result {
                        Ok(()) => self.catalog().t("status-run-log-opened"),
                        Err(error) => {
                            let mut args = explorer_i18n::FluentArgs::new();
                            args.set("error", error);
                            self.catalog().t_args("status-run-log-open-failed", &args)
                        }
                    });
                } else {
                    self.state
                        .set_bookmark_notice(self.catalog().t("status-run-log-missing"));
                }
                cx.notify();
            }
        }
        if let ExplorerAction::RevealRunRecord { index } = action
            && let Some(parent) = self
                .state
                .run_log()
                .get(index)
                .and_then(|record| state::run_record_parent_location(&record.location))
        {
            self.handle_action(
                ExplorerAction::ActivateNavigationItem { location: parent },
                source,
                window,
                cx,
            );
        }
        if action == ExplorerAction::OpenFolderOptions
            && let Some(observer) = self.folder_options_window_observer.clone()
        {
            let snapshot = self.state.folder_options().map(|draft| {
                folder_options_window::FolderOptionsWindowSnapshotV1 {
                    draft,
                    extensions: self.state.extensions().to_vec(),
                    cache_usage: self.cache_usage_snapshot(
                        folder_options_window::CacheUsageSnapshotV1::default(),
                    ),
                    locale: self.state.locale(),
                    windows_negotiated_locale: self.state.windows_negotiated_locale(),
                    cache_inspector: self.cache_inspector.clone(),
                }
            });
            let _ = observer(true, snapshot, cx);
        }
        if matches!(
            action,
            ExplorerAction::ApplyFolderOptions | ExplorerAction::ConfirmFolderOptions
        ) {
            self.publish_applied_folder_options_to_live_windows(window, cx);
        }
        if matches!(
            action,
            ExplorerAction::ApplyFolderOptions | ExplorerAction::ConfirmFolderOptions
        ) && self.reconcile_code_lines_extension_state()
        {
            cx.notify();
        }
        if matches!(
            action,
            ExplorerAction::ApplyFolderOptions | ExplorerAction::ConfirmFolderOptions
        ) && seven_z_enabled_before
            && !self.state.extension_enabled("rust-7z-virtual-folder")
            && let Some(command) = self
                .state
                .begin_disabled_virtual_provider_fallback("rust-7z:resource")
        {
            self.submit_command(command);
            cx.notify();
        }
        self.invalidate_size_map_after_action(&action);
        if matches!(
            &action,
            ExplorerAction::NewTab
                | ExplorerAction::ReopenClosed
                | ExplorerAction::CloseActiveTab
                | ExplorerAction::ActivateTab { .. }
                | ExplorerAction::CloseTab { .. }
                | ExplorerAction::NextTab
                | ExplorerAction::PreviousTab
        ) && matches!(
            self.state.tabs().active_tab().search,
            explorer_model::TabSearchState::Idle
        ) {
            // Each tab owns an independent search scope. A fresh empty input makes GPUI consume
            // the newly active tab's current-folder placeholder without touching real queries.
            self.reset_search_input(String::new(), cx);
        }
        if action == ExplorerAction::CloseWindow
            && let Ok(Some(unload)) = self.preview_coordinator.close()
        {
            let _ = self.submit_preview_coordinator_action(unload);
        }
        if matches!(
            action,
            ExplorerAction::FocusNext | ExplorerAction::FocusPrevious
        ) && self.state.focused_surface() == focus::FocusSurface::PreviewPane
            && let Some(generation) = self.preview_coordinator.lifecycle().generation()
            && matches!(
                self.preview_coordinator.lifecycle(),
                explorer_model::PreviewLifecycle::Visible { .. }
            )
        {
            let tab = self.state.tabs().active_tab();
            self.submit_command(explorer_model::ExplorerCommand::PreviewHost {
                context: explorer_model::RequestContext::new(tab.id, tab.generation),
                command: explorer_model::PreviewHostCommand::SetFocus { generation },
            });
        }
        if action == ExplorerAction::RetryExtensionBroker {
            let health = self
                .broker_retry_observer
                .as_ref()
                .map_or(state::BrokerUiHealth::Unavailable, |retry| retry());
            self.state.set_broker_health(health);
            // Force the active selection through the preview coordinator again. Keeping the
            // failed key would make `synchronize_preview_thumbnail` treat Retry as a no-op.
            self.preview_thumbnail_key = None;
            self.preview_texture = None;
            self.preview_thumbnail_failed = false;
        }
        if durable_action {
            let saved = self.notify_durable_state();
            if saved
                && matches!(
                    action,
                    ExplorerAction::ToggleTheme | ExplorerAction::SetColorTheme(_)
                )
            {
                // The session stores a single application theme. Peers must use the current
                // choice so closing an older window cannot save a previous choice over it.
                let theme = self.state.current_color_theme();
                let source_id = window.window_handle().window_id();
                let peers = cx.windows();
                for peer in peers
                    .into_iter()
                    .filter_map(|handle| handle.downcast::<Self>())
                {
                    if peer.window_id() != source_id {
                        let _ = peer.update(cx, |root, _, cx| {
                            root.configure_color_theme(theme);
                            cx.notify();
                        });
                    }
                }
            }
        }
        if let Some(scope) = self.state.take_confirmed_session_reset() {
            let accepted = self
                .session_reset_observer
                .as_ref()
                .is_some_and(|observer| observer(scope));
            self.state.finish_session_reset_submission(scope, accepted);
        }
        if matches!(
            action,
            ExplorerAction::OpenCacheInspector
                | ExplorerAction::SetCacheInspectorSource(_)
                | ExplorerAction::CloseCacheInspector
        ) {
            self.apply_cache_inspector_action(&action);
        }
        if action == ExplorerAction::ClearThumbnailCache {
            self.thumbnail_scheduler.clear();
            self.thumbnail_memory_cache.clear();
            self.pending_thumbnail_keys.clear();
            self.thumbnail_requests.clear();
            self.thumbnail_presentations.clear();
            let tab = self.state.tabs().active_tab();
            self.submit_command(explorer_model::ExplorerCommand::ClearThumbnailCache {
                context: explorer_model::RequestContext::new(tab.id, tab.generation),
            });
        }
        if action == ExplorerAction::RefreshTortoiseGitStatus {
            let _ = self.refresh_tortoise_git_status();
        }
        if let ExplorerAction::SelectItem { row_index }
        | ExplorerAction::FocusItem { row_index }
        | ExplorerAction::SelectRange { row_index, .. } = &action
        {
            self.ensure_file_row_visible(*row_index, window);
        } else if matches!(action, ExplorerAction::TypeAheadFileView { .. })
            && let Some(row_index) = self.state.focused_row_index()
        {
            self.ensure_file_row_visible(row_index, window);
        }
        match action {
            ExplorerAction::BeginContextItemGesture { extended_verbs, .. } => {
                // Selecting an unselected row rerenders that row between secondary-button down
                // and up. Native capture keeps the release routed to this root even when the
                // window is not topmost and the original GPUI element has been replaced.
                self.pointer_capture.take();
                self.pointer_capture = self.acquire_pointer_capture(window);
                if self.pointer_capture.is_none() {
                    tracing::debug!(
                        "native context-item gesture capture unavailable; using client capture"
                    );
                }
                if let Some(item_id) = self.state.pending_context_item_id() {
                    self.context_menu_hover_task.take();
                    self.publish_context_lock_owner_items();
                    let (owner, x, y) =
                        chrome::context_menu_coordinates(window.mouse_position(), window);
                    if let Some((service, request)) =
                        self.service
                            .as_ref()
                            .zip(self.state.context_menu_preparation(
                                Some(&item_id),
                                owner,
                                explorer_model::MenuPoint { x, y },
                                extended_verbs,
                            ))
                    {
                        service.prepare_context_menu(request);
                    }
                }
            }
            ExplorerAction::ShowContextMenu { .. }
            | ExplorerAction::ShowNavigationContextMenu { .. }
            | ExplorerAction::CancelFileDrag => {
                // TrackPopupMenuEx and OLE must begin without stale GPUI capture ownership.
                self.pointer_capture.take();
            }
            ExplorerAction::UpdateFileDrag { x, y, .. }
                if matches!(
                    self.state.drag_session().state(),
                    explorer_model::DragSessionState::Candidate {
                        button: explorer_model::DragButton::Right,
                        ..
                    }
                ) && self
                    .pointer_capture
                    .as_ref()
                    .is_some_and(|capture| !capture.secondary_button_pressed()) =>
            {
                // GPUI can turn the physical release into MouseMove when selecting the pressed
                // row rerenders it. Win32 button state is the bounded terminal oracle for that
                // one captured candidate; a real right-drag has already left Candidate state.
                let item_id = self.state.pending_context_item_id();
                let extended_verbs = self.state.pending_context_extended_verbs();
                let (owner_window, menu_x, menu_y) =
                    chrome::context_menu_coordinates(gpui::point(px(x), px(y)), window);
                self.pointer_capture.take();
                self.prepare_menu_input(owner_window);
                self.publish_context_lock_owner_items();
                if let Some(command) = self.state.begin_context_menu_request(
                    item_id,
                    owner_window,
                    menu_x,
                    menu_y,
                    x,
                    y,
                    false,
                    extended_verbs,
                ) {
                    self.submit_command(command);
                }
                let _ = self.state.cancel_drag();
            }
            ExplorerAction::BeginScrollbarDrag { .. } => {
                self.state.end_details_column_resize();
                self.pointer_capture.take();
                self.pointer_capture = self.acquire_pointer_capture(window);
                if self.pointer_capture.is_none() {
                    tracing::debug!("native scrollbar capture unavailable; using client capture");
                }
            }
            ExplorerAction::BeginMarquee { .. } if self.state.marquee_session().is_some() => {
                self.state.set_marquee_origin_scroll_y(
                    (-f32::from(self.file_scroll.offset().y)).max(0.0),
                );
                self.pointer_capture.take();
                self.pointer_capture = self.acquire_pointer_capture(window);
            }
            ExplorerAction::UpdateMarquee { y, .. } => {
                let layout = self.tokens.layout;
                let body_height = f32::from(window.viewport_size().height)
                    - layout.title_tab_height.value()
                    - layout.address_bar_height.value()
                    - layout.command_bar_height.value()
                    - layout.status_bar_height.value();
                if y < 28.0 {
                    self.file_scroll
                        .scroll_to_item(self.file_scroll.top_item().saturating_sub(1));
                } else if y > body_height - 28.0 {
                    self.file_scroll
                        .scroll_to_item(self.file_scroll.bottom_item().saturating_add(1));
                }
            }
            ExplorerAction::BeginRenameFocused => {
                if let Some(editor) = self.state.rename_editor() {
                    if let Some(input) = self.rename_input.clone() {
                        let selection = editor.selection.clone();
                        input.update(cx, |input, cx| {
                            input.move_to(selection.start, cx);
                            input.select_to(selection.end, cx);
                        });
                    } else {
                        self.reset_rename_input(
                            editor.buffer.clone(),
                            editor.selection.clone(),
                            cx,
                        );
                    }
                    // The editor element is introduced by the render triggered below. Focusing
                    // its handle synchronously is too early because the handle is not yet in the
                    // window dispatch tree; repeat focus at the end of this effect cycle.
                    if let Some(input) = self.rename_input.clone() {
                        window.defer(cx, move |window, cx| {
                            input.read(cx).focus_handle(cx).focus(window, cx);
                        });
                    }
                }
            }
            ExplorerAction::CommitInlineRename => {
                match self
                    .state
                    .commit_inline_rename(explorer_model::RenameCommitTrigger::Enter)
                {
                    Ok(Some(request)) => {
                        self.execute_file_operation(request);
                        self.rename_input = None;
                    }
                    Ok(None) => self.rename_input = None,
                    Err(_) => {}
                }
            }
            ExplorerAction::CancelInlineRename => {
                self.rename_input = None;
            }
            ExplorerAction::UpdateScrollbarDrag { pointer_y } => {
                if self
                    .pointer_capture
                    .as_ref()
                    .is_some_and(|capture| !capture.is_owned())
                {
                    self.terminate_scrollbar_drag(
                        interaction::ScrollbarTerminal::CaptureLost,
                        source,
                    );
                } else {
                    let kind = self
                        .state
                        .scrollbar_drag_session()
                        .map(|session| session.kind);
                    let scale_factor = window.scale_factor();
                    let pointer_axis = self
                        .pointer_capture
                        .as_ref()
                        .and_then(|capture| capture.cursor_client_position())
                        .and_then(|position| {
                            kind.and_then(|kind| {
                                captured_scrollbar_axis_to_logical(kind, position, scale_factor)
                            })
                        })
                        .unwrap_or(pointer_y);
                    if self.update_scrollbar_drag(pointer_axis) {
                        cx.notify();
                    }
                }
            }
            ExplorerAction::EndMarquee
            | ExplorerAction::EndScrollbarDrag { .. }
            | ExplorerAction::EndDetailsColumnResize
            | ExplorerAction::AutoSizeDetailsColumn { .. } => {
                self.pointer_capture.take();
            }
            ExplorerAction::BeginDetailsColumnResize {
                ref column,
                pointer_x,
            } => {
                self.terminate_scrollbar_drag(interaction::ScrollbarTerminal::ViewSwitch, source);
                self.pointer_capture = self.acquire_pointer_capture(window);
                let scale_factor = window.scale_factor();
                if let Some(client_x) = self
                    .pointer_capture
                    .as_ref()
                    .and_then(|capture| capture.cursor_client_position().map(|position| position.0))
                    .and_then(|client_x| physical_client_to_logical(client_x, scale_factor))
                {
                    // GPUI events are logical pixels while Win32 ScreenToClient is physical.
                    // Normalize the captured sample once so the reducer always sees logical px.
                    if (client_x - pointer_x).abs() > f32::EPSILON {
                        self.state
                            .begin_details_column_resize(column.clone(), client_x);
                    }
                }
            }
            ExplorerAction::UpdateDetailsColumnResize { pointer_x } => {
                if self
                    .pointer_capture
                    .as_ref()
                    .is_some_and(|capture| !capture.is_owned())
                {
                    self.terminate_details_column_resize();
                } else {
                    let scale_factor = window.scale_factor();
                    let client_x = self
                        .pointer_capture
                        .as_ref()
                        .and_then(|capture| capture.cursor_client_position())
                        .and_then(|position| physical_client_to_logical(position.0, scale_factor));
                    // The reducer already processed GPUI's event coordinate. Re-apply the same
                    // action using the normalized capture sample outside the HWND, where GPUI may
                    // report a clipped or rebased value.
                    if let Some(client_x) = client_x
                        && (client_x - pointer_x).abs() > f32::EPSILON
                    {
                        self.state.update_details_column_resize(client_x);
                    }
                }
            }
            _ => {}
        }
        if matches!(
            action,
            ExplorerAction::FocusAddress | ExplorerAction::EnterAddressEdit
        ) {
            if !address_is_editing {
                self.reset_address_input(self.state.address_draft().to_owned(), cx);
            }
            if let Some(input) = &self.address_input {
                if !address_is_editing || source == ActionSource::Keyboard {
                    input.update(cx, EditableTextState::select_document);
                }
                // Entering edit mode replaces the breadcrumb tree with a new text input. Its
                // focus handle is not attached to the window dispatch tree until the next effect
                // cycle, so focusing it synchronously can leave the address bar visibly editing
                // but unable to receive keyboard or IME input (notably after namespace/ZIP
                // navigation). Repeat the focus after the new element has been mounted.
                let input = input.clone();
                window.defer(cx, move |window, cx| {
                    input.read(cx).focus_handle(cx).focus(window, cx);
                    let input = input.clone();
                    window.defer(cx, move |window, cx| {
                        input.read(cx).focus_handle(cx).focus(window, cx);
                    });
                });
            }
        }
        if action == ExplorerAction::SubmitFocusedInput {
            self.submit_focused_input(focused_before, cx);
        }
        if action == ExplorerAction::ClearSearch {
            self.reset_search_input(String::new(), cx);
            if let Some(input) = &self.search_input {
                input.read(cx).focus_handle(cx).focus(window, cx);
            }
        }
        if action == ExplorerAction::CancelFocusedInput
            && focused_before == focus::FocusSurface::Search
        {
            self.reset_search_input(String::new(), cx);
        }
        if matches!(
            action,
            ExplorerAction::OpenBreadcrumbChildren { .. }
                | ExplorerAction::RetryBreadcrumbChildren { .. }
        ) && let Some(command) = self.state.begin_child_container_request()
        {
            self.submit_command(command);
        }
        if let ExplorerAction::ToggleNavigationNode { location } = &action
            && self.state.navigation_node_expanded(location)
            && let Some(command) = self.state.begin_navigation_node_request(location.clone())
        {
            self.submit_command(command);
        }
        if matches!(action, ExplorerAction::ToggleNavigationNode { .. }) {
            self.submit_navigation_icon_loads();
        }
        #[cfg(target_os = "linux")]
        if let ExplorerAction::EjectNavigationMount { location } = &action {
            Self::eject_navigation_mount(location, cx);
        }
        let navigation_command = match &action {
            ExplorerAction::Back => self.state.begin_back_navigation(),
            ExplorerAction::Forward => self.state.begin_forward_navigation(),
            ExplorerAction::ActivateNavigationHistory { direction, steps } => {
                self.state.begin_history_navigation(*direction, *steps)
            }
            ExplorerAction::Up => self.state.begin_up_navigation(),
            ExplorerAction::Refresh => {
                self.icon_retries.clear();
                self.begin_user_refresh()
            }
            ExplorerAction::SubmitAddress(value) => self.begin_address_navigation(value),
            ExplorerAction::ActivateBreadcrumbSegment { location }
            | ExplorerAction::ActivateBreadcrumbChild { location }
            | ExplorerAction::ActivateNavigationItem { location } => {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |value| value.as_secs());
                let display = location
                    .path()
                    .and_then(|path| path.file_name())
                    .map(|name| name.to_string_lossy().into_owned())
                    .filter(|name| !name.is_empty())
                    .or_else(|| {
                        // Linux: "This PC" / "Recycle Bin", not their raw parsing names.
                        cfg!(target_os = "linux")
                            .then(|| navigation_pane::namespace_root_label(location))
                            .flatten()
                            .map(|(key, _)| self.state.catalog().t(key))
                    })
                    .unwrap_or_else(|| location.editable_text());
                let _ = self
                    .state
                    .record_recent_location(location.clone(), display, now);
                if explorer_model::is_gdrive_connect_location(location) {
                    self.begin_address_navigation(explorer_model::GDRIVE_CONNECT_LOCATION)
                } else if location.file_system_kind()
                    == Some(explorer_model::FileSystemKind::Gdrive)
                {
                    self.begin_address_navigation(&location.editable_text())
                } else {
                    self.state.begin_active_navigation(location.clone(), false)
                }
            }
            _ => None,
        };
        if let Some(command) = navigation_command {
            self.submit_command(command);
        }
        if let Some(row_index) = self.state.take_leave_selection_reveal() {
            self.ensure_file_row_visible(row_index, window);
        }
        if action == ExplorerAction::NewTab
            && let Some(command) = self.state.take_pending_new_tab_command()
        {
            self.submit_command(command);
        }
        if action_can_reveal_idle_restored_tab(&action) {
            self.submit_idle_active_location_load();
        }
        if action == ExplorerAction::ToggleTheme {
            let theme = match self.tokens.theme.mode {
                ThemeMode::Light => explorer_model::ShellIconTheme::Light,
                ThemeMode::Dark => explorer_model::ShellIconTheme::Dark,
            };
            self.shell_icons
                .invalidate_environment(self.shell_icon_dpi, theme);
            self.icon_epochs.advance_association();
            self.base_icons
                .invalidate_environment(self.shell_icon_dpi, theme);
            self.pending_base_icons.clear();
            self.pending_visible_bases.clear();
            self.failed_base_icons.clear();
            self.submit_navigation_icon_loads();
        }
        if matches!(
            &action,
            ExplorerAction::SetViewMode(_)
                | ExplorerAction::SetExtensionView { .. }
                | ExplorerAction::ZoomView { .. }
        ) {
            let tab = self.state.tabs().active_tab();
            let context = explorer_model::RequestContext::new(tab.id, tab.generation);
            let entries = tab
                .visible_snapshot()
                .map(|snapshot| snapshot.shared_entries())
                .unwrap_or_default();
            self.submit_offscreen_file_icon_loads(&context, &entries);
        }
        if let Some(command) = match &action {
            ExplorerAction::ActivateColumnItem {
                column_index,
                item_id,
                location,
                is_container,
                shift,
                control,
            } => self.state.activate_column_item(
                *column_index,
                item_id.clone(),
                location.clone(),
                *is_container,
                *shift,
                *control,
            ),
            ExplorerAction::OpenColumnItem {
                column_index,
                item_id,
                location,
                is_container,
                ..
            } => self.state.open_column_item(
                *column_index,
                item_id.clone(),
                location.clone(),
                *is_container,
            ),
            ExplorerAction::FinishColumnPress => self.state.finish_column_press(),
            ExplorerAction::MoveColumnCursor {
                vertical,
                horizontal,
                shift,
                control,
            } => {
                if *vertical == 0 && *horizontal == 0 && *control && !*shift {
                    self.state.toggle_focused_column_selection();
                    None
                } else {
                    self.state
                        .move_column_cursor_modified(*vertical, *horizontal, *shift, *control)
                }
            }
            ExplorerAction::SetColumnWidth {
                column_index,
                width,
            } => {
                self.state.set_column_width(*column_index, *width);
                None
            }
            ExplorerAction::SetColumnPreviewWidth { width } => {
                self.state.set_column_preview_width(*width);
                None
            }
            ExplorerAction::SetColumnScroll {
                column_index,
                offset,
            } => {
                self.state.set_column_scroll(*column_index, *offset);
                None
            }
            ExplorerAction::SetColumnHorizontalOffset { offset } => {
                self.state.set_column_horizontal_offset(*offset);
                None
            }
            ExplorerAction::BeginColumnPreviewResize { pointer_x } => {
                self.state.begin_column_preview_resize(*pointer_x);
                None
            }
            ExplorerAction::UpdateColumnPreviewResize { pointer_x } => {
                self.state.update_column_preview_resize(*pointer_x);
                None
            }
            ExplorerAction::EndColumnPreviewResize => {
                self.state.end_column_preview_resize();
                None
            }
            ExplorerAction::BeginColumnVerticalScroll {
                column_index,
                track_top,
                track_height,
                grab_offset,
                minimum_thumb,
            } => {
                if self.state.begin_column_vertical_scroll(
                    *column_index,
                    *track_top,
                    *track_height,
                    *grab_offset,
                    *minimum_thumb,
                ) {
                    self.pointer_capture.take();
                    self.pointer_capture = self.acquire_pointer_capture(window);
                }
                None
            }
            ExplorerAction::UpdateColumnVerticalScroll { pointer_y } => {
                self.state.update_column_vertical_scroll(*pointer_y);
                if !self.state.column_vertical_scroll_active() {
                    self.pointer_capture.take();
                }
                None
            }
            ExplorerAction::EndColumnVerticalScroll => {
                self.state.end_column_vertical_scroll();
                self.pointer_capture.take();
                None
            }
            ExplorerAction::BeginColumnHorizontalScroll {
                track_left,
                track_width,
                grab_offset,
                minimum_thumb,
            } => {
                self.state.begin_column_horizontal_scroll(
                    *track_left,
                    *track_width,
                    *grab_offset,
                    *minimum_thumb,
                );
                None
            }
            ExplorerAction::UpdateColumnHorizontalScroll { pointer_x } => {
                self.state.update_column_horizontal_scroll(*pointer_x);
                None
            }
            ExplorerAction::EndColumnHorizontalScroll => {
                self.state.end_column_horizontal_scroll();
                self.state.end_column_vertical_scroll();
                None
            }
            ExplorerAction::BeginColumnWidthResize {
                column_index,
                pointer_x,
            } => {
                self.state
                    .begin_column_width_resize(*column_index, *pointer_x);
                None
            }
            ExplorerAction::UpdateColumnWidthResize { pointer_x } => {
                self.state.update_column_width_resize(*pointer_x);
                None
            }
            ExplorerAction::EndColumnWidthResize => {
                self.state.end_column_width_resize();
                None
            }
            _ => None,
        } {
            self.submit_command(command);
        }
        if matches!(
            action,
            ExplorerAction::ActivateColumnItem { .. }
                | ExplorerAction::OpenColumnItem { .. }
                | ExplorerAction::FinishColumnPress
                | ExplorerAction::MoveColumnCursor { .. }
                | ExplorerAction::SetViewMode(_)
                | ExplorerAction::Refresh
        ) {
            if matches!(action, ExplorerAction::Refresh) {
                self.state.invalidate_column_branch();
            }
            let width = chrome::explorer_file_viewport_width(window, &self.state, self.tokens);
            self.state.set_column_file_viewport_width(width);
            self.state.ensure_column_branch();
            for command in self.state.plan_column_loads() {
                self.submit_command(command);
            }
        }
        if matches!(
            action,
            ExplorerAction::ActivateColumnItem { .. }
                | ExplorerAction::OpenColumnItem { .. }
                | ExplorerAction::FinishColumnPress
                | ExplorerAction::MoveColumnCursor { .. }
                | ExplorerAction::ClearSelection
                | ExplorerAction::NewTab
                | ExplorerAction::ReopenClosed
                | ExplorerAction::CloseActiveTab
                | ExplorerAction::ActivateTab { .. }
                | ExplorerAction::CloseTab { .. }
                | ExplorerAction::NextTab
                | ExplorerAction::PreviousTab
                | ExplorerAction::SetViewMode(_)
                | ExplorerAction::TogglePreviewPane
        ) {
            self.synchronize_integrated_preview();
        }
        if let ExplorerAction::OpenItem { row_index, new_tab } = action {
            if let Some(id) = self.state.bookmark_id_for_row(row_index) {
                self.handle_action(ExplorerAction::ActivateBookmark { id }, source, window, cx);
                return;
            }
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |value| value.as_secs());
            let _ = self.state.record_recent_row(row_index, now);
            let _ = self.state.record_run_from_row(row_index, now);
            if let Some(command) = self.state.open_row_command(row_index, new_tab) {
                self.submit_command(command);
            }
        }
        if let ExplorerAction::OpenExtensionViewItem {
            item_id,
            location,
            is_container,
            new_tab,
        } = &action
        {
            if !*is_container {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |value| value.as_secs());
                let display = location
                    .path()
                    .and_then(|path| path.file_name())
                    .map(|name| name.to_string_lossy().into_owned())
                    .filter(|name| !name.is_empty())
                    .unwrap_or_else(|| location.editable_text());
                let (size_bytes, type_display) = state::run_record_fs_details(location);
                let _ =
                    self.state
                        .record_run(display, location.clone(), size_bytes, type_display, now);
            }
            if let Some(command) = self.state.open_extension_view_item_command(
                item_id.clone(),
                location.clone(),
                *is_container,
                *new_tab,
            ) {
                self.submit_command(command);
            }
        }
        if action == ExplorerAction::OpenFileLocation {
            self.reset_search_input(String::new(), cx);
            if let Some(command) = self.state.begin_open_focused_file_location() {
                self.submit_command(command);
            }
        }
        if action == ExplorerAction::OpenFocused
            && let Some(row_index) = self.state.focused_row_index()
        {
            if let Some(id) = self.state.bookmark_id_for_row(row_index) {
                self.handle_action(ExplorerAction::ActivateBookmark { id }, source, window, cx);
                return;
            }
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |value| value.as_secs());
            let _ = self.state.record_recent_row(row_index, now);
            let _ = self.state.record_run_from_row(row_index, now);
            if let Some(command) = self.state.open_row_command(row_index, false) {
                self.submit_command(command);
            }
        }
        if action == ExplorerAction::CreateFolder
            && let Some(request) = self.state.create_folder_request()
        {
            if self.state.begin_interactive_create_folder(request)
                && let Some(editor) = self.state.rename_editor()
            {
                self.reset_rename_input(editor.buffer.clone(), editor.selection.clone(), cx);
                if let Some(input) = self.rename_input.clone() {
                    window.defer(cx, move |window, cx| {
                        input.read(cx).focus_handle(cx).focus(window, cx);
                    });
                }
                self.reveal_provisional_new_folder(window);
            }
        }
        if action == ExplorerAction::CreateRemoteSymlink {
            let _ = self.open_remote_symlink_editor(cx);
        }
        if let ExplorerAction::CreateRemoteSymlinkToFolder { row_index } = action {
            let _ = self.create_remote_symlink_to_folder(row_index);
        }
        if action == ExplorerAction::ShowRemoteBackgroundProperties {
            let _ = self.open_remote_background_properties();
        }
        if let ExplorerAction::CreateNewItem { index } = action
            && let Some(request) = self.state.create_new_item_request(index)
        {
            if matches!(
                request.kind,
                explorer_model::FileOperationKind::CreateItem {
                    recipe: explorer_model::ShellNewItemRecipe::Folder,
                    ..
                }
            ) {
                if self.state.begin_interactive_create_folder(request)
                    && let Some(editor) = self.state.rename_editor()
                {
                    self.reset_rename_input(editor.buffer.clone(), editor.selection.clone(), cx);
                    if let Some(input) = self.rename_input.clone() {
                        window.defer(cx, move |window, cx| {
                            input.read(cx).focus_handle(cx).focus(window, cx);
                        });
                    }
                    self.reveal_provisional_new_folder(window);
                }
            } else {
                self.execute_file_operation(request);
            }
        }
        if action == ExplorerAction::RecycleDeleteSelected {
            // Linux trash rows are already trashed: Delete removes them for good, after asking.
            let in_linux_trash =
                self.state.in_window_local_context_menus() && self.state.active_is_recycle_bin();
            if self.state.selected_items_include_remote() || in_linux_trash {
                let _ = self.state.begin_permanent_delete_confirmation();
            } else if let Some(request) = self.state.recycle_selected_request() {
                self.execute_file_operation(request);
            }
        }
        if action == ExplorerAction::RequestPermanentDelete {
            let _ = self.state.begin_permanent_delete_confirmation();
        }
        if action == ExplorerAction::CreateShortcutSelected
            && let Some(request) = self.state.create_shortcut_selected_request()
        {
            self.execute_file_operation(request);
        }
        if action == ExplorerAction::ConfirmPermanentDelete
            && self
                .state
                .permanent_delete_confirmation_empties_recycle_bin()
        {
            let (owner_window, _, _) =
                chrome::context_menu_coordinates(gpui::point(px(0.0), px(0.0)), window);
            if let Some(command) = self.state.confirm_empty_recycle_bin(owner_window) {
                self.submit_command(command);
            }
        } else if action == ExplorerAction::ConfirmPermanentDelete
            && let Some(request) = self.state.confirm_permanent_delete()
        {
            self.execute_file_operation(request);
        }
        if action == ExplorerAction::RetryLockedDelete
            && let Some(command) = self.state.retry_locked_delete()
        {
            self.submit_command(command);
        }
        if action == ExplorerAction::CloseLockOwnersAndRetry
            && let Some(command) = self.state.close_lock_owners_and_retry()
        {
            self.submit_command(command);
        }
        if action == ExplorerAction::CloseSelectedLockOwners
            && let Some(command) = self.state.begin_close_selected_lock_owners()
        {
            self.submit_command(command);
        }
        if let ExplorerAction::CancelOperation { request_id } = action {
            self.cancel_file_operation(request_id);
        }
        let clipboard_mode = match &action {
            ExplorerAction::CopySelected => Some(explorer_model::ClipboardMode::Copy),
            ExplorerAction::CutSelected => Some(explorer_model::ClipboardMode::Cut),
            _ => None,
        };
        if let Some(mode) = clipboard_mode {
            let selected = self.state.tabs().active_tab().selection.len();
            if let Some(command) = self.state.begin_clipboard_request(mode) {
                let source = self
                    .state
                    .tabs()
                    .active_tab()
                    .history
                    .current()
                    .map_or_else(
                        || "unknown".to_owned(),
                        |entry| location_kind(&entry.location),
                    );
                interaction_log::record_ui_interaction(
                    "clipboard_copy",
                    &format!("mode={mode:?} result=submitted selected={selected} source={source}"),
                );
                self.submit_command(command);
            } else {
                interaction_log::record_ui_interaction(
                    "clipboard_copy",
                    &format!(
                        "mode={mode:?} result=ignored reason=no_selection selected={selected}"
                    ),
                );
            }
        }
        if action == ExplorerAction::Paste {
            let writable = self.state.active_presentation().can_write;
            let clipboard = format!("{:?}", clipboard_kind(self.state.clipboard()));
            let destination = self
                .state
                .tabs()
                .active_tab()
                .history
                .current()
                .map_or_else(
                    || "unknown".to_owned(),
                    |entry| location_kind(&entry.location),
                );
            if self.state.paste_would_duplicate() {
                // The previous Ctrl+V into this folder is still reading the clipboard or copying,
                // or finished a moment ago; a second request would duplicate every file.
                interaction_log::record_ui_interaction(
                    "clipboard_paste",
                    &format!(
                        "result=ignored reason=paste_in_progress writable={writable} clipboard={clipboard} destination={destination}"
                    ),
                );
            } else if let Some(command) = self
                .state
                .begin_paste_request(explorer_model::ConflictDecision::Prompt)
            {
                interaction_log::record_ui_interaction(
                    "clipboard_paste",
                    &format!(
                        "result=submitted writable={writable} clipboard={clipboard} destination={destination}"
                    ),
                );
                self.submit_command(command);
            } else {
                let reason = if !writable {
                    "not_writable"
                } else if matches!(
                    self.state.clipboard(),
                    explorer_model::ClipboardState::None { .. }
                        | explorer_model::ClipboardState::Unsupported { .. }
                ) {
                    "clipboard_empty"
                } else {
                    "no_destination"
                };
                interaction_log::record_ui_interaction(
                    "clipboard_paste",
                    &format!(
                        "result=ignored reason={reason} writable={writable} clipboard={clipboard} destination={destination}"
                    ),
                );
            }
        }
        if action == ExplorerAction::DownloadSelectedToDownloads
            && let Some(request) = self.state.download_selected_to_downloads_request()
        {
            self.execute_file_operation(request);
        }
        let outside_window = matches!(&action, ExplorerAction::UpdateFileDrag { x, y, .. }
            if px(*x) >= window.viewport_size().width || px(*y) >= window.viewport_size().height
                || *x < 0.0 || *y < 0.0);
        if let Some(command) = self
            .state
            .take_pending_drag_command_for_pointer(outside_window)
        {
            interaction_log::record_ui_interaction(
                "pointer_drag_release",
                &format!("result=submitted command={}", drag_command_label(&command)),
            );
            // OLE owns capture for the modal drag loop. Release the short GPUI gesture capture
            // before crossing into the Shell so right-drag and left-drag do not compete for it.
            self.pointer_capture.take();
            self.submit_command(command);
        }
        if action == ExplorerAction::ShareSelected {
            let (owner_window, _, _) =
                chrome::context_menu_coordinates(gpui::point(px(0.0), px(0.0)), window);
            if let Some(command) = self.state.begin_share_request(owner_window) {
                self.submit_command(command);
            }
        }
        if action == ExplorerAction::PinSelectedToStart {
            let (owner_window, _, _) =
                chrome::context_menu_coordinates(gpui::point(px(0.0), px(0.0)), window);
            if let Some(command) = self.state.begin_pin_to_start_request(owner_window) {
                self.submit_command(command);
            }
        }
        if action == ExplorerAction::CloseRemoteProperties {
            self.state.close_remote_properties();
        }
        if let ExplorerAction::ToggleRemotePermission { mask } = action {
            let _ = self.state.toggle_remote_permission(mask);
        }
        if action == ExplorerAction::ApplyRemoteProperties {
            if let Some(request) = self.state.apply_remote_properties_request() {
                self.execute_file_operation(request);
            }
            self.state.close_remote_properties();
        }
        if action == ExplorerAction::ShowPropertiesSelected {
            // Linux has no Shell property sheet: local items open the POSIX properties window.
            if self.state.selected_items_include_remote() || cfg!(target_os = "linux") {
                if self.state.open_remote_properties() {
                    let _ = self.present_remote_properties_window(cx);
                }
            } else {
                let (owner_window, _, _) =
                    chrome::context_menu_coordinates(gpui::point(px(0.0), px(0.0)), window);
                if let Some(command) = self.state.begin_properties_request(owner_window) {
                    self.submit_command(command);
                }
            }
        }
        if action == ExplorerAction::AddSelectedToFavorites
            && let Some(previous) = self.state.toggle_selected_quick_access()
            && !self.notify_durable_state()
        {
            self.state.rollback_quick_access(previous);
        }
        if matches!(
            action,
            ExplorerAction::UndoCurrentFolder
                | ExplorerAction::RedoCurrentFolder
                | ExplorerAction::CompressSelectedToZip
                | ExplorerAction::ExtractSelectedHere
                | ExplorerAction::RestoreSelected
                | ExplorerAction::EmptyRecycleBin
        ) {
            let (owner_window, _, _) =
                chrome::context_menu_coordinates(gpui::point(px(0.0), px(0.0)), window);
            let command = match action {
                ExplorerAction::UndoCurrentFolder => self.state.begin_undo_request(owner_window),
                ExplorerAction::RedoCurrentFolder => self.state.begin_redo_request(owner_window),
                ExplorerAction::CompressSelectedToZip => {
                    self.state.begin_compress_to_zip_request(owner_window)
                }
                ExplorerAction::ExtractSelectedHere => {
                    self.state.begin_extract_here_request(owner_window)
                }
                ExplorerAction::RestoreSelected => self.state.begin_restore_request(owner_window),
                // Linux has no Shell confirmation, so the app's dialog asks before the verb runs.
                ExplorerAction::EmptyRecycleBin if self.state.in_window_local_context_menus() => {
                    let _ = self.state.begin_empty_recycle_bin_confirmation();
                    None
                }
                ExplorerAction::EmptyRecycleBin => {
                    self.state.begin_empty_recycle_bin_request(owner_window)
                }
                _ => None,
            };
            if let Some(command) = command {
                interaction_log::record_ui_interaction(
                    "edit_command",
                    &format!("action={} result=submitted", action.name()),
                );
                self.submit_command(command);
            } else if matches!(action, ExplorerAction::UndoCurrentFolder) {
                interaction_log::record_ui_interaction(
                    "edit_command",
                    "action=UndoCurrentFolder result=ignored reason=no_undo_target",
                );
            }
        }
        if action == ExplorerAction::CopySelectedPaths
            && let Some(text) = self.state.selected_paths_clipboard_text()
        {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
        if let ExplorerAction::DropOnColumn {
            column_index,
            folder_id,
            paths,
            effect,
            right_button,
            allowed,
        } = &action
        {
            let detail = format!(
                "column={column_index} folder={} effect={effect:?} paths={} right={right_button}",
                folder_id.is_some(),
                paths.len(),
            );
            if let Some(command) = self.state.column_drop_transfer(
                *column_index,
                folder_id.as_ref(),
                paths,
                *effect,
                *right_button,
                *allowed,
            ) {
                interaction_log::record_ui_interaction(
                    "column_drop",
                    &format!("result=submitted {detail}"),
                );
                self.submit_command(command);
            } else {
                interaction_log::record_ui_interaction(
                    "column_drop",
                    &format!("result=ignored {detail}"),
                );
            }
        }
        if matches!(
            action,
            ExplorerAction::DropExternal { .. } | ExplorerAction::DropOnColumn { .. }
        ) {
            let position = window.mouse_position();
            self.state
                .place_pending_right_drop(f32::from(position.x), f32::from(position.y));
        }
        if let ExplorerAction::ShowContextMenu { owner_window, .. }
        | ExplorerAction::ShowNavigationContextMenu { owner_window, .. } = &action
        {
            self.prepare_menu_input(*owner_window);
        }
        if matches!(action, ExplorerAction::ShowContextMenu { .. }) {
            self.publish_context_lock_owner_items();
        }
        if let ExplorerAction::ShowContextMenu {
            item_id,
            column_index,
            owner_window,
            x,
            y,
            client_x,
            client_y,
            keyboard_invoked,
            extended_verbs,
            ..
        } = &action
            && (*keyboard_invoked
                || !self.state.finish_unclaimed_right_drag(
                    *column_index,
                    item_id.as_ref(),
                    (*client_x, *client_y),
                ))
            && let Some(command) = self.state.begin_context_menu_request(
                item_id.clone(),
                *owner_window,
                *x,
                *y,
                *client_x,
                *client_y,
                *keyboard_invoked,
                *extended_verbs,
            )
        {
            self.submit_command(command);
        }
        if let ExplorerAction::ShowNavigationContextMenu {
            location,
            owner_window,
            x,
            y,
            client_x,
            client_y,
            extended_verbs,
        } = &action
            && let Some(command) = self.state.begin_navigation_context_menu_request(
                location.clone(),
                *owner_window,
                *x,
                *y,
                *client_x,
                *client_y,
                *extended_verbs,
            )
        {
            self.submit_command(command);
        }
        if matches!(action, ExplorerAction::UpdateExternalDrag { .. }) {
            match self.state.drag_session().state() {
                explorer_model::DragSessionState::Dragging {
                    auto_scroll: Some(explorer_model::AutoScrollDirection::Up),
                    ..
                } => self
                    .file_scroll
                    .scroll_to_item(self.file_scroll.top_item().saturating_sub(1)),
                explorer_model::DragSessionState::Dragging {
                    auto_scroll: Some(explorer_model::AutoScrollDirection::Down),
                    ..
                } => self
                    .file_scroll
                    .scroll_to_item(self.file_scroll.bottom_item().saturating_add(1)),
                _ => {}
            }
        }
        self.file_performance.record_input(measurement.elapsed);
        measurement.record();
        synchronize_theme(&mut self.tokens, &self.state);
        self.synchronize_native_focus(window, cx);
        if self.state.close_requested() {
            self.persist_before_window_close(window, cx);
            window.remove_window();
        }
        if !matches!(action, ExplorerAction::UpdatePreviewHostBoundary { .. }) {
            cx.notify();
        }
    }

    fn apply_cache_inspector_action(&mut self, action: &ExplorerAction) {
        let source = match action {
            ExplorerAction::CloseCacheInspector => {
                self.cache_inspector = None;
                return;
            }
            ExplorerAction::SetCacheInspectorSource(source) => *source,
            ExplorerAction::OpenCacheInspector => self.cache_inspector.as_ref().map_or(
                cache_inspector::CacheInspectorSource::IconMemory,
                |inspector| inspector.source,
            ),
            _ => return,
        };
        let (items, truncated) = self.cache_inspector_items(source);
        self.cache_inspector = Some(Arc::new(cache_inspector::CacheInspectorModel {
            source,
            items: Arc::new(items),
            truncated,
        }));
    }

    fn cache_inspector_items(
        &self,
        source: cache_inspector::CacheInspectorSource,
    ) -> (Vec<cache_inspector::CacheGalleryItem>, bool) {
        use cache_inspector::{CacheGalleryImage, CacheGalleryItem, CacheInspectorSource};
        match source {
            CacheInspectorSource::IconMemory => (
                self.shell_icons
                    .gallery_textures()
                    .into_iter()
                    .map(|(key, texture)| CacheGalleryItem {
                        label: cache_location_label(&key.location),
                        image: CacheGalleryImage::Texture(texture),
                    })
                    .collect(),
                false,
            ),
            CacheInspectorSource::ThumbnailMemory => (
                self.thumbnail_memory_cache
                    .images()
                    .into_iter()
                    .rev()
                    .map(|(key, pixels)| CacheGalleryItem {
                        label: format!(
                            "{} · {}px",
                            thumbnail_item_label(&key.item_id),
                            key.physical_size
                        ),
                        image: CacheGalleryImage::Pixels(pixels),
                    })
                    .collect(),
                false,
            ),
            CacheInspectorSource::IconDisk | CacheInspectorSource::ThumbnailDisk => {
                cache_inspector::list_disk_cache(source)
            }
        }
    }

    pub(crate) fn cache_usage_snapshot(
        &self,
        mut snapshot: folder_options_window::CacheUsageSnapshotV1,
    ) -> folder_options_window::CacheUsageSnapshotV1 {
        let icons = self.shell_icons.stats();
        let thumbnails = self.thumbnail_memory_cache.stats();
        snapshot.icon_memory_bytes = icons.current_bytes as u64;
        snapshot.icon_memory_limit = icons.byte_budget as u64;
        snapshot.base_icon_memory_bytes = self.base_icons.current_bytes as u64;
        snapshot.base_icon_memory_limit = self.base_icons.byte_budget as u64;
        snapshot.thumbnail_memory_bytes = thumbnails.current_bytes as u64;
        snapshot.thumbnail_memory_limit = thumbnails.byte_budget as u64;
        let (icon_gpu, thumbnail_gpu) = gpui::compressed_gpu_cache_stats();
        snapshot.icon_gpu_bytes = icon_gpu.bytes;
        snapshot.icon_gpu_limit = icon_gpu.limit_bytes;
        snapshot.icon_gpu_entries = icon_gpu.entries;
        snapshot.thumbnail_gpu_bytes = thumbnail_gpu.bytes;
        snapshot.thumbnail_gpu_limit = thumbnail_gpu.limit_bytes;
        snapshot.thumbnail_gpu_entries = thumbnail_gpu.entries;
        snapshot.bc7_gpu_supported = icon_gpu.supported;
        let budgets = self.state.view_settings().cache_budgets;
        snapshot.icon_bc7_enabled = budgets.icon_bc7_enabled;
        snapshot.thumbnail_bc7_enabled = budgets.thumbnail_bc7_enabled;
        snapshot
    }

    pub(crate) fn service_for_cache_telemetry(&self) -> Option<Arc<dyn ExplorerService>> {
        self.service.clone()
    }

    fn breadcrumb_key_action(&self, event: &gpui::KeyDownEvent) -> Option<ExplorerAction> {
        if self.state.focused_surface() != focus::FocusSurface::AddressBar {
            return None;
        }
        let address = &self.state.tabs().active_tab().view.address;
        match address.mode {
            explorer_model::AddressBarMode::Editing
            | explorer_model::AddressBarMode::NavigationError => None,
            explorer_model::AddressBarMode::Browsing => match event.keystroke.key.as_str() {
                "left" => Some(ExplorerAction::MoveBreadcrumbSegmentFocus { direction: -1 }),
                "right" => Some(ExplorerAction::MoveBreadcrumbSegmentFocus { direction: 1 }),
                "home" => Some(ExplorerAction::MoveBreadcrumbSegmentFocus { direction: -127 }),
                "end" => Some(ExplorerAction::MoveBreadcrumbSegmentFocus { direction: 127 }),
                "down" => self
                    .state
                    .focused_breadcrumb_segment_id()
                    .map(|segment_id| ExplorerAction::OpenBreadcrumbChildren { segment_id }),
                "enter" | "space" => self
                    .state
                    .focused_breadcrumb_location()
                    .map(|location| ExplorerAction::ActivateBreadcrumbSegment { location }),
                _ => None,
            },
            explorer_model::AddressBarMode::EnumeratingMenu { .. } => {
                let movement = match event.keystroke.key.as_str() {
                    "up" => Some(explorer_model::MenuFocusMovement::Previous),
                    "down" => Some(explorer_model::MenuFocusMovement::Next),
                    "home" => Some(explorer_model::MenuFocusMovement::First),
                    "end" => Some(explorer_model::MenuFocusMovement::Last),
                    "pageup" => Some(explorer_model::MenuFocusMovement::PagePrevious),
                    "pagedown" => Some(explorer_model::MenuFocusMovement::PageNext),
                    _ => None,
                };
                if let Some(movement) = movement {
                    return Some(ExplorerAction::MoveBreadcrumbMenuFocus { movement });
                }
                match event.keystroke.key.as_str() {
                    "left" | "right" => Some(ExplorerAction::CloseBreadcrumbMenu),
                    "enter" | "space" => self
                        .state
                        .focused_breadcrumb_menu_location()
                        .map(|location| ExplorerAction::ActivateBreadcrumbChild { location }),
                    _ if !event.keystroke.modifiers.control
                        && !event.keystroke.modifiers.alt
                        && !event.keystroke.modifiers.platform =>
                    {
                        event
                            .keystroke
                            .key_char
                            .as_ref()
                            .filter(|text| !text.chars().all(char::is_whitespace))
                            .map(|text| ExplorerAction::TypeAheadBreadcrumbMenu {
                                text: text.clone(),
                            })
                    }
                    _ => None,
                }
            }
        }
    }

    fn file_view_key_action(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &Window,
    ) -> Option<ExplorerAction> {
        if self.state.focused_surface() != focus::FocusSurface::FileView
            || (event.keystroke.modifiers.alt && event.keystroke.key != "enter")
            || event.keystroke.modifiers.platform
        {
            return None;
        }
        if self.state.effective_view_mode() == explorer_model::ViewMode::Columns
            && self.state.rename_editor().is_none()
            && !event.keystroke.modifiers.alt
            && !event.keystroke.modifiers.platform
        {
            let shift = event.keystroke.modifiers.shift;
            let control = event.keystroke.modifiers.control;
            if let Some(action) =
                column_cursor_key_action(event.keystroke.key.as_str(), shift, control)
            {
                return Some(action);
            }
            // Ctrl letter shortcuts stay on the shared file-command path.
            if !control {
                let action = match event.keystroke.key.as_str() {
                    "enter" => self.state.column_focused_open_target().map(
                        |(column_index, item_id, location, is_container)| {
                            ExplorerAction::OpenColumnItem {
                                column_index,
                                item_id,
                                location,
                                is_container,
                            }
                        },
                    ),
                    "f2" | "delete" => column_keyboard_command(
                        event.keystroke.key.as_str(),
                        event.keystroke.modifiers.shift,
                    ),
                    "menu" | "f10"
                        if event.keystroke.key == "menu" || event.keystroke.modifiers.shift =>
                    {
                        let (column_index, item_id) = self
                            .state
                            .column_keyboard_context_hit()
                            .unwrap_or((0, None));
                        let layout = self.tokens.layout;
                        let position = gpui::point(
                            px(self.state.navigation_pane_width().value() + 96.0),
                            px(layout.title_tab_height.value()
                                + layout.address_bar_height.value()
                                + layout.command_bar_height.value()
                                + layout.file_row_height.value()),
                        );
                        let (owner_window, x, y) =
                            chrome::context_menu_coordinates(position, window);
                        Some(ExplorerAction::ShowContextMenu {
                            item_id,
                            column_index: Some(column_index),
                            owner_window,
                            x,
                            y,
                            client_x: f32::from(position.x),
                            client_y: f32::from(position.y),
                            keyboard_invoked: true,
                            extended_verbs: false,
                        })
                    }
                    _ => None,
                };
                if action.is_some() || event.keystroke.key == "enter" {
                    return action;
                }
            }
        }
        if self.state.rename_editor().is_some() {
            return match event.keystroke.key.as_str() {
                "enter" => Some(ExplorerAction::CommitInlineRename),
                "escape" => Some(ExplorerAction::CancelInlineRename),
                "f2" if !event.keystroke.modifiers.modified() => {
                    Some(ExplorerAction::BeginRenameFocused)
                }
                _ => None,
            };
        }
        if self.state.details_column_drag_active() && event.keystroke.key == "escape" {
            return Some(ExplorerAction::CancelDetailsColumnDrag);
        }
        if self.state.marquee_session().is_some() && event.keystroke.key == "escape" {
            return Some(ExplorerAction::EndMarquee);
        }
        if let Some(action) = file_view_global_command_action(event) {
            return Some(action);
        }
        if event.keystroke.key == "escape" && self.state.file_view_typeahead_active() {
            return Some(ExplorerAction::ClearFileViewTypeAhead);
        }
        if !event.keystroke.modifiers.control
            && !event.keystroke.modifiers.alt
            && !event.keystroke.modifiers.platform
            && let Some(text) = event.keystroke.key_char.as_ref()
            && !text.is_empty()
            && !text.chars().any(char::is_control)
            && !text.chars().all(char::is_whitespace)
        {
            return Some(ExplorerAction::TypeAheadFileView { text: text.clone() });
        }
        let count = self.state.visible_row_count();
        if count == 0 {
            return None;
        }
        let current = self.state.focused_row_index().unwrap_or(0).min(count - 1);
        let current_position = f32::from(u16::try_from(current).unwrap_or(u16::MAX));
        if let Some(action) = file_view_item_command_action(event, current) {
            return Some(action);
        }
        match event.keystroke.key.as_str() {
            "menu" | "f10" if event.keystroke.key == "menu" || event.keystroke.modifiers.shift => {
                let layout = self.tokens.layout;
                let position = gpui::point(
                    px(self.state.navigation_pane_width().value() + 96.0),
                    px(layout.title_tab_height.value()
                        + layout.address_bar_height.value()
                        + layout.command_bar_height.value()
                        + layout.details_header_height.value()
                        + layout.file_row_height.value() * (current_position + 0.5)),
                );
                let (owner_window, x, y) = chrome::context_menu_coordinates(position, window);
                return Some(ExplorerAction::ShowContextMenu {
                    item_id: self.state.presentation_item_id(current),
                    column_index: None,
                    owner_window,
                    x,
                    y,
                    client_x: f32::from(position.x),
                    client_y: f32::from(position.y),
                    keyboard_invoked: true,
                    extended_verbs: false,
                });
            }
            _ => {}
        }
        if event.keystroke.key == "escape" {
            return Some(ExplorerAction::ClearSelection);
        }
        let target = file_view_navigation_target(
            &self.state.view_settings(),
            self.tokens.layout,
            self.file_viewport_width,
            current,
            count,
            event.keystroke.key.as_str(),
        )?;
        Some(if event.keystroke.modifiers.shift {
            ExplorerAction::SelectRange {
                row_index: target,
                additive: event.keystroke.modifiers.control,
            }
        } else if event.keystroke.modifiers.control {
            ExplorerAction::FocusItem { row_index: target }
        } else {
            ExplorerAction::SelectItem { row_index: target }
        })
    }

    fn navigation_history_key_action(&self, event: &gpui::KeyDownEvent) -> Option<ExplorerAction> {
        let direction = self.state.navigation_history_menu_direction()?;
        match event.keystroke.key.as_str() {
            "up" => Some(ExplorerAction::MoveNavigationHistoryFocus { direction: -1 }),
            "down" => Some(ExplorerAction::MoveNavigationHistoryFocus { direction: 1 }),
            "home" => Some(ExplorerAction::MoveNavigationHistoryFocus { direction: i8::MIN }),
            "end" => Some(ExplorerAction::MoveNavigationHistoryFocus { direction: i8::MAX }),
            "escape" => Some(ExplorerAction::CloseNavigationHistory),
            "enter" | "space" => Some(ExplorerAction::ActivateNavigationHistory {
                direction,
                steps: self.state.navigation_history_menu_index() + 1,
            }),
            _ => None,
        }
    }

    fn command_app_menu_key_action(&self, event: &gpui::KeyDownEvent) -> Option<ExplorerAction> {
        if !self.state.app_menu_open() {
            return None;
        }
        let key = event.keystroke.key.as_str();
        let modified = event.keystroke.modifiers.control
            || event.keystroke.modifiers.alt
            || event.keystroke.modifiers.platform;
        if self.state.app_menu_page() == actions::AppMenuPage::History
            && self.state.app_menu_focused_slot().is_some_and(|slot| {
                matches!(
                    slot,
                    state::AppMenuSlot::Action {
                        id: "app-menu-search-history",
                        ..
                    }
                )
            })
            && !modified
        {
            if key == "backspace" {
                return Some(ExplorerAction::BackspaceAppMenuHistoryQuery);
            }
            if key == "space" {
                return Some(ExplorerAction::AppendAppMenuHistoryQuery {
                    text: " ".to_owned(),
                });
            }
            if key.chars().count() == 1 {
                return Some(ExplorerAction::AppendAppMenuHistoryQuery {
                    text: key.to_owned(),
                });
            }
        }
        match key {
            "up" => Some(ExplorerAction::MoveAppMenuFocus { direction: -1 }),
            "down" => Some(ExplorerAction::MoveAppMenuFocus { direction: 1 }),
            "home" => Some(ExplorerAction::MoveAppMenuFocus { direction: i8::MIN }),
            "end" => Some(ExplorerAction::MoveAppMenuFocus { direction: i8::MAX }),
            "escape" if self.state.app_menu_page() == actions::AppMenuPage::ClosedWindows => Some(
                ExplorerAction::SetAppMenuPage(actions::AppMenuPage::History),
            ),
            "left" if self.state.app_menu_page() == actions::AppMenuPage::ClosedWindows => {
                self.state.closed_window_tree_key(false).or_else(|| {
                    Some(ExplorerAction::SetAppMenuPage(
                        actions::AppMenuPage::History,
                    ))
                })
            }
            "right" if self.state.app_menu_page() == actions::AppMenuPage::ClosedWindows => {
                self.state.closed_window_tree_key(true)
            }
            "escape" | "left" if self.state.app_menu_page() != actions::AppMenuPage::Main => {
                Some(ExplorerAction::SetAppMenuPage(actions::AppMenuPage::Main))
            }
            "left"
                if self
                    .state
                    .app_menu_focused_slot()
                    .is_some_and(|slot| matches!(slot, state::AppMenuSlot::Zoom)) =>
            {
                Some(ExplorerAction::AppMenuZoom { direction: -1 })
            }
            "right"
                if self
                    .state
                    .app_menu_focused_slot()
                    .is_some_and(|slot| matches!(slot, state::AppMenuSlot::Zoom)) =>
            {
                Some(ExplorerAction::AppMenuZoom { direction: 1 })
            }
            "right" => self
                .state
                .app_menu_focused_slot()
                .and_then(|slot| slot.submenu_action()),
            "escape" => Some(ExplorerAction::CloseAppMenu),
            "enter" | "space" => self.state.app_menu_activation(),
            _ => None,
        }
    }

    fn command_more_key_action(&self, event: &gpui::KeyDownEvent) -> Option<ExplorerAction> {
        if self.state.focused_surface() != focus::FocusSurface::CommandBar
            || !self.state.more_menu_open()
        {
            return None;
        }
        match event.keystroke.key.as_str() {
            "up" => Some(ExplorerAction::MoveMoreMenuFocus { direction: -1 }),
            "down" => Some(ExplorerAction::MoveMoreMenuFocus { direction: 1 }),
            "home" => Some(ExplorerAction::MoveMoreMenuFocus { direction: i8::MIN }),
            "end" => Some(ExplorerAction::MoveMoreMenuFocus { direction: i8::MAX }),
            "escape" | "left" => Some(ExplorerAction::CloseMoreMenu),
            "right" if self.state.more_menu_index() == 8 => {
                Some(ExplorerAction::ToggleMoreThemeSubmenu)
            }
            "enter" | "space" => Some(match self.state.more_menu_index() {
                0 => ExplorerAction::UndoCurrentFolder,
                1 => ExplorerAction::CompressSelectedToZip,
                2 => ExplorerAction::AddSelectedToFavorites,
                3 => ExplorerAction::AddSelectedToBookmarks,
                4 => ExplorerAction::CopySelectedPaths,
                5 => ExplorerAction::SelectAllItems,
                6 => ExplorerAction::ClearSelection,
                7 => ExplorerAction::InvertSelection,
                8 => ExplorerAction::ToggleMoreThemeSubmenu,
                9 => ExplorerAction::OpenFolderOptions,
                _ => ExplorerAction::OpenAboutDialog,
            }),
            _ => None,
        }
    }

    fn command_new_key_action(&self, event: &gpui::KeyDownEvent) -> Option<ExplorerAction> {
        if self.state.focused_surface() != focus::FocusSurface::CommandBar
            || !self.state.new_menu_open()
        {
            return None;
        }
        match event.keystroke.key.as_str() {
            "up" => Some(ExplorerAction::MoveNewMenuFocus { direction: -1 }),
            "down" => Some(ExplorerAction::MoveNewMenuFocus { direction: 1 }),
            "home" => Some(ExplorerAction::MoveNewMenuFocus { direction: i8::MIN }),
            "end" => Some(ExplorerAction::MoveNewMenuFocus { direction: i8::MAX }),
            "escape" | "left" | "right" => Some(ExplorerAction::CloseNewMenu),
            "enter" | "space" => Some(ExplorerAction::CreateNewItem {
                index: self.state.new_menu_index(),
            }),
            _ => None,
        }
    }

    fn command_sort_key_action(&self, event: &gpui::KeyDownEvent) -> Option<ExplorerAction> {
        if self.state.focused_surface() != focus::FocusSurface::CommandBar
            || !self.state.sort_menu_open()
        {
            return None;
        }
        match event.keystroke.key.as_str() {
            "up" => Some(ExplorerAction::MoveSortMenuFocus { direction: -1 }),
            "down" => Some(ExplorerAction::MoveSortMenuFocus { direction: 1 }),
            "home" => Some(ExplorerAction::MoveSortMenuFocus { direction: i8::MIN }),
            "end" => Some(ExplorerAction::MoveSortMenuFocus { direction: i8::MAX }),
            "escape" | "left" | "right" => Some(ExplorerAction::CloseSortMenu),
            "enter" | "space" => Some(match self.state.sort_menu_index() {
                0 => ExplorerAction::SetColumnId(explorer_model::ColumnId::Name),
                1 => ExplorerAction::SetColumnId(explorer_model::ColumnId::DateModified),
                2 => ExplorerAction::SetColumnId(explorer_model::ColumnId::Type),
                3 => ExplorerAction::SetColumnId(explorer_model::ColumnId::Size),
                4 => ExplorerAction::SetSortDirection(explorer_model::SortDirection::Ascending),
                _ => ExplorerAction::SetSortDirection(explorer_model::SortDirection::Descending),
            }),
            _ => None,
        }
    }

    fn command_view_key_action(&self, event: &gpui::KeyDownEvent) -> Option<ExplorerAction> {
        if self.state.focused_surface() != focus::FocusSurface::CommandBar
            || !self.state.view_menu_open()
        {
            return None;
        }
        match event.keystroke.key.as_str() {
            "up" => Some(ExplorerAction::MoveViewMenuFocus { direction: -1 }),
            "down" => Some(ExplorerAction::MoveViewMenuFocus { direction: 1 }),
            "home" => Some(ExplorerAction::MoveViewMenuFocus { direction: i8::MIN }),
            "end" => Some(ExplorerAction::MoveViewMenuFocus { direction: i8::MAX }),
            "escape" | "left" => Some(ExplorerAction::CloseViewMenu),
            "right" if self.state.view_menu_index() == actions::VIEW_MENU_THEME => {
                Some(ExplorerAction::ToggleViewThemeSubmenu)
            }
            "right" if self.state.view_menu_index() == actions::VIEW_MENU_SHOW => {
                Some(ExplorerAction::ToggleViewShowSubmenu)
            }
            "enter" | "space" => Some(match self.state.view_menu_index() {
                0 => ExplorerAction::SetViewMode(explorer_model::ViewMode::ExtraLargeIcons),
                1 => ExplorerAction::SetViewMode(explorer_model::ViewMode::LargeIcons),
                2 => ExplorerAction::SetViewMode(explorer_model::ViewMode::MediumIcons),
                3 => ExplorerAction::SetViewMode(explorer_model::ViewMode::SmallIcons),
                4 => ExplorerAction::SetViewMode(explorer_model::ViewMode::List),
                5 => ExplorerAction::SetViewMode(explorer_model::ViewMode::Details),
                6 => ExplorerAction::SetViewMode(explorer_model::ViewMode::Tiles),
                7 => ExplorerAction::SetViewMode(explorer_model::ViewMode::Content),
                index if index == actions::VIEW_MENU_COLUMNS => {
                    if !self.state.columns_menu_enabled() {
                        return None;
                    }
                    ExplorerAction::SetViewMode(explorer_model::ViewMode::Columns)
                }
                index if index == actions::VIEW_MENU_DETAILS_PANE => {
                    ExplorerAction::ToggleDetailsPane
                }
                index if index == actions::VIEW_MENU_PREVIEW_PANE => {
                    ExplorerAction::TogglePreviewPane
                }
                index if index == actions::VIEW_MENU_THEME => {
                    ExplorerAction::ToggleViewThemeSubmenu
                }
                index if index == actions::VIEW_MENU_SHOW => ExplorerAction::ToggleViewShowSubmenu,
                index if index == actions::VIEW_MENU_EXTENSION => self
                    .size_map_runtime
                    .as_ref()
                    .map(|runtime| runtime.config())
                    .filter(size_map_view::is_supported_size_map_config)
                    .map_or(ExplorerAction::ToggleViewThemeSubmenu, |config| {
                        ExplorerAction::SetExtensionView {
                            view_id: config.view_id,
                        }
                    }),
                _ => ExplorerAction::ToggleViewThemeSubmenu,
            }),
            _ => None,
        }
    }

    fn command_extensions_key_action(&self, event: &gpui::KeyDownEvent) -> Option<ExplorerAction> {
        if self.state.focused_surface() != focus::FocusSurface::CommandBar
            || !self.state.extensions_menu_open()
        {
            return None;
        }
        match event.keystroke.key.as_str() {
            "escape" | "left" if self.state.extension_command_panel().is_some() => {
                Some(ExplorerAction::CloseExtensionCommandPanel)
            }
            "escape" | "left" | "right" => Some(ExplorerAction::CloseExtensionsMenu),
            "enter" | "space" if self.state.tortoise_git_available() => {
                Some(ExplorerAction::RefreshTortoiseGitStatus)
            }
            _ => None,
        }
    }

    fn details_column_menu_key_action(&self, event: &gpui::KeyDownEvent) -> Option<ExplorerAction> {
        self.state.details_column_menu()?;
        match event.keystroke.key.as_str() {
            "escape" | "left" => Some(ExplorerAction::CloseDetailsColumnMenu),
            _ => None,
        }
    }

    fn navigation_tree_key_action(&self, event: &gpui::KeyDownEvent) -> Option<ExplorerAction> {
        if self.state.focused_surface() != focus::FocusSurface::NavigationPane {
            return None;
        }
        if event.keystroke.key == "backspace"
            && !event.keystroke.modifiers.control
            && !event.keystroke.modifiers.alt
            && !event.keystroke.modifiers.shift
            && !event.keystroke.modifiers.platform
        {
            return Some(ExplorerAction::Up);
        }
        let location = self.state.focused_navigation_location()?.clone();
        match event.keystroke.key.as_str() {
            "right" if !self.state.navigation_node_expanded(&location) => {
                Some(ExplorerAction::ToggleNavigationNode { location })
            }
            "left" if self.state.navigation_node_expanded(&location) => {
                Some(ExplorerAction::ToggleNavigationNode { location })
            }
            "left" => location
                .path()
                .and_then(std::path::Path::parent)
                .map(|parent| ExplorerAction::ActivateNavigationItem {
                    location: explorer_model::LocationDescriptor::file_system(parent),
                }),
            "enter" | "space" => Some(ExplorerAction::ActivateNavigationItem { location }),
            _ => None,
        }
    }

    fn submit_focused_input(&mut self, focused: focus::FocusSurface, cx: &mut Context<Self>) {
        match focused {
            focus::FocusSurface::Search => {
                let input = self
                    .search_input
                    .as_ref()
                    .map(|input| input.read(cx).as_str().to_owned())
                    .unwrap_or_default();
                let _ = self.submit_search(input);
            }
            focus::FocusSurface::AddressBar => {
                let input = self
                    .address_input
                    .as_ref()
                    .map(|input| input.read(cx).as_str().trim().to_owned())
                    .unwrap_or_default();
                if !input.is_empty() {
                    if self.try_launch_command_prompt(&input, cx) {
                        return;
                    }
                    if let Some(command) = self.begin_address_navigation(&input) {
                        self.submit_command(command);
                    }
                }
            }
            _ => {}
        }
    }

    /// Linux GPUI context-menu commands that need the captured menu target. Returns `true` when
    /// the action was fully handled here.
    fn handle_linux_context_menu_action(
        &mut self,
        action: &ExplorerAction,
        cx: &mut Context<Self>,
    ) -> bool {
        match action {
            ExplorerAction::ToggleLinuxOpenWithMenu => {
                let _ = self.state.toggle_linux_open_with();
            }
            ExplorerAction::ToggleLinuxOpenWithSetDefault => {
                let _ = self.state.toggle_linux_open_with_set_default();
            }
            ExplorerAction::OpenSelectedWith { desktop_id } => {
                let paths = self.state.linux_open_with_paths();
                let set_default = self
                    .state
                    .linux_context_menu()
                    .is_some_and(|menu| menu.set_default);
                self.state.close_remote_context_menu();
                let result = open_paths_with(desktop_id, &paths, set_default);
                interaction_log::record_ui_interaction(
                    "open_with",
                    &format!(
                        "app={desktop_id} items={} set_default={set_default} result={}",
                        paths.len(),
                        if result.is_ok() { "launched" } else { "failed" }
                    ),
                );
                if let Err(error) = result {
                    tracing::warn!(%error, desktop_id, "open with failed");
                }
            }
            ExplorerAction::OpenTerminalHere => {
                let directory = self
                    .state
                    .linux_context_menu()
                    .and_then(|menu| menu.terminal_directory.clone());
                self.state.close_remote_context_menu();
                let result = self
                    .command_prompt_launcher
                    .as_ref()
                    .ok_or_else(|| "terminal launcher is unavailable".to_owned())
                    .and_then(|launcher| launcher(directory));
                if let Err(error) = result {
                    tracing::warn!(%error, "open in terminal failed");
                }
            }
            _ => return false,
        }
        self.restore_menu_input_if_closed();
        cx.notify();
        true
    }

    fn try_launch_command_prompt(&mut self, input: &str, cx: &mut Context<Self>) -> bool {
        if !is_command_prompt_address(input) {
            return false;
        }
        let working_directory =
            self.state
                .tabs()
                .active_tab()
                .history
                .current()
                .and_then(|entry| match &entry.location {
                    explorer_model::LocationDescriptor::FileSystem(path) => Some(path.clone()),
                    _ => None,
                });
        let result = self
            .command_prompt_launcher
            .as_ref()
            .ok_or_else(|| "Command Prompt launcher is unavailable".to_owned())
            .and_then(|launcher| launcher(working_directory));
        match result {
            Ok(()) => {
                self.state.cancel_address_edit();
                self.reset_address_input(self.state.address_draft().to_owned(), cx);
            }
            Err(error) => self.state.fail_address_submission(error),
        }
        cx.notify();
        true
    }

    fn synchronize_native_focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.rename_editor().is_some()
            && let Some(input) = &self.rename_input
        {
            input.read(cx).focus_handle(cx).focus(window, cx);
            return;
        }
        if (self.state.sort_menu_open()
            || self.state.view_menu_open()
            || self.state.more_menu_open()
            || self.state.extensions_menu_open()
            || self.state.new_menu_open()
            || self.state.details_column_menu().is_some())
            && let Some(menu) = &self.command_menu_focus
        {
            menu.focus(window, cx);
            return;
        }
        if matches!(
            self.state.tabs().active_tab().view.address.mode,
            explorer_model::AddressBarMode::EnumeratingMenu { .. }
        ) || self.state.navigation_history_menu_direction().is_some()
        {
            if let Some(menu) = &self.breadcrumb_menu_focus {
                menu.focus(window, cx);
            }
            return;
        }
        let input = match self.state.focused_surface() {
            focus::FocusSurface::AddressBar
                if matches!(
                    self.state.tabs().active_tab().view.address.mode,
                    explorer_model::AddressBarMode::Editing
                        | explorer_model::AddressBarMode::NavigationError
                ) =>
            {
                self.address_input.as_ref()
            }
            focus::FocusSurface::Search => self.search_input.as_ref(),
            _ => None,
        };
        if let Some(input) = input {
            input.read(cx).focus_handle(cx).focus(window, cx);
        } else if let Some(root) = &self.focus_handle {
            root.focus(window, cx);
        }
    }
}

fn is_command_prompt_address(input: &str) -> bool {
    input.trim().eq_ignore_ascii_case("cmd")
}

fn file_view_navigation_target(
    settings: &explorer_model::ViewSettings,
    layout: LayoutTokens,
    viewport_width: f32,
    current: usize,
    count: usize,
    key: &str,
) -> Option<usize> {
    if count == 0 {
        return None;
    }
    let current = current.min(count - 1);
    let columns = chrome::spatial_grid_columns(
        chrome::spatial_grid_metrics(settings, layout),
        viewport_width,
        count,
    );
    let page = columns.saturating_mul(8).max(1);
    Some(match key {
        "left" => current.saturating_sub(1),
        "right" => current.saturating_add(1).min(count - 1),
        "up" => current.saturating_sub(columns),
        "down" => current.saturating_add(columns).min(count - 1),
        "home" => 0,
        "end" => count - 1,
        "pageup" => current.saturating_sub(page),
        "pagedown" => current.saturating_add(page).min(count - 1),
        _ => return None,
    })
}

fn windows_dark_from_appearance(appearance: WindowAppearance) -> bool {
    matches!(
        appearance,
        WindowAppearance::Dark | WindowAppearance::VibrantDark
    ) || theme::platform_dark_hint()
}

fn synchronize_theme(tokens: &mut UiTokens, state: &AppViewState) {
    tokens.theme = state
        .current_color_theme()
        .tokens_with_windows(state.windows_dark());
}

impl Default for ExplorerRoot {
    fn default() -> Self {
        Self::new(UiTokens::default())
    }
}

fn seed_visual_directory(state: &mut AppViewState, fixture: VisualFixtureState) {
    let populated = !matches!(
        fixture,
        VisualFixtureState::Empty | VisualFixtureState::Error
    );
    seed_active_visual_tab(
        state,
        "Visual Fixture",
        populated,
        matches!(fixture, VisualFixtureState::Error),
    );

    match fixture {
        VisualFixtureState::Empty | VisualFixtureState::Populated | VisualFixtureState::Error => {}
        VisualFixtureState::MultiTab => {
            let _ = state.new_tab();
            seed_active_visual_tab(state, "Downloads", true, false);
        }
        VisualFixtureState::Operation => {
            let location = explorer_model::LocationDescriptor::file_system(r"C:\VisualFixture");
            let request = explorer_model::FileOperationRequest {
                kind: explorer_model::FileOperationKind::CreateFolder {
                    parent: location,
                    name: "Quarterly Reports".to_owned(),
                },
                flags: explorer_model::FileOperationFlags::default(),
            };
            let command = state.begin_file_operation(request);
            if let Some(context) = command.context().cloned() {
                let _ =
                    state.apply_service_event(explorer_model::ExplorerEvent::OperationProgress {
                        context,
                        progress: explorer_model::OperationProgress {
                            completed_items: 0,
                            total_items: 1,
                            completed_bytes: 6_291_456,
                            total_bytes: Some(12_582_912),
                            phase: explorer_model::TransferProgressPhase::Transferring,
                            current_item: None,
                        },
                    });
            }
        }
        VisualFixtureState::DragCue => {
            let _ = state.select_row(0);
            state.update_external_drag_target(
                Some(1),
                explorer_model::DropTargetKind::FolderItem,
                240.0,
                180.0..620.0,
                explorer_model::DragEffect::Copy,
                false,
            );
        }
        VisualFixtureState::Search => {
            if let Some(command) = state.begin_active_search("type:txt quarterly".to_owned())
                && let Some(context) = command.context().cloned()
            {
                let entries = visual_entries("Search result");
                let _ = state.apply_service_event(explorer_model::ExplorerEvent::SearchBatch {
                    context: context.clone(),
                    source: explorer_model::SearchBackend::FileSystemFallback,
                    entries,
                });
                let _ = state.apply_service_event(explorer_model::ExplorerEvent::SearchStatus {
                    context: context.clone(),
                    status: explorer_model::SearchSourceStatus {
                        backend: explorer_model::SearchBackend::WindowsIndex,
                        phase: explorer_model::SearchSourcePhase::Unavailable,
                        diagnostic: Some(
                            "Index unavailable; filesystem fallback active".to_owned(),
                        ),
                    },
                });
                let error = explorer_common::ExplorerError::new(
                    explorer_common::ExplorerErrorKind::Availability,
                    "visual search fixture",
                    true,
                    "Some locations could not be searched.",
                    "deterministic partial fixture",
                );
                let _ = state.apply_service_event(explorer_model::ExplorerEvent::SearchFinished {
                    context,
                    outcome: explorer_model::SearchTerminal::Partial(error),
                });
            }
        }
        VisualFixtureState::Focused => {
            state.focus(focus::FocusSurface::Search);
        }
    }
}

fn seed_active_visual_tab(state: &mut AppViewState, title: &str, populated: bool, failed: bool) {
    let Some(command) = state.begin_active_location_load() else {
        return;
    };
    let Some(context) = command.context().cloned() else {
        return;
    };
    let descriptor = explorer_model::LocationDescriptor::file_system(r"C:\VisualFixture");
    let _ = state.apply_service_event(explorer_model::ExplorerEvent::LocationResolved {
        context: context.clone(),
        metadata: explorer_model::LocationMetadata {
            descriptor,
            display_title: title.to_owned(),
            can_go_up: true,
            can_write: true,
        },
    });
    if failed {
        let error = explorer_common::ExplorerError::new(
            explorer_common::ExplorerErrorKind::Authorization,
            "visual directory fixture",
            true,
            "This folder cannot be opened. Check your permissions and try again.",
            "deterministic access-denied fixture",
        );
        let _ = state.apply_service_event(explorer_model::ExplorerEvent::Failed { context, error });
        return;
    }
    if populated {
        let _ = state.apply_service_event(explorer_model::ExplorerEvent::DirectoryBatch {
            context: context.clone(),
            entries: visual_entries(title),
        });
    }
    let _ = state.apply_service_event(explorer_model::ExplorerEvent::DirectoryFinished { context });
}

fn visual_entries(prefix: &str) -> Vec<explorer_model::FileEntry> {
    [
        (1_u8, format!("{prefix} folder"), true),
        (2_u8, format!("{prefix} notes.txt"), false),
        (3_u8, "專案摘要.docx".to_owned(), false),
        (4_u8, "Archive".to_owned(), true),
    ]
    .into_iter()
    .filter_map(|(identity, display_name, is_container)| {
        let id = explorer_model::ShellItemId::from_provider_bytes([identity])?;
        Some(explorer_model::FileEntry {
            id,
            location: explorer_model::LocationDescriptor::file_system(format!(
                r"C:\VisualFixture\{display_name}"
            )),
            display_name,
            is_container,
            metadata: explorer_model::FileEntryMetadata::default(),
        })
    })
    .collect()
}

fn shell_icon_texture(payload: &explorer_model::ShellIconPayload) -> Option<Arc<RenderImage>> {
    if let Some(raster) = &payload.bc7 {
        return bc7_texture(raster);
    }
    let tight_stride = usize::from(payload.width) * 4;
    let mut pixels = if payload.stride as usize == tight_stride {
        payload.rgba.clone()
    } else {
        let mut tight = Vec::with_capacity(tight_stride * usize::from(payload.height));
        for row in payload.rgba.chunks_exact(payload.stride as usize) {
            tight.extend_from_slice(&row[..tight_stride]);
        }
        tight
    };
    prepare_shell_texture_pixels(&mut pixels);
    let buffer =
        image::RgbaImage::from_raw(u32::from(payload.width), u32::from(payload.height), pixels)?;
    let frame = image::Frame::new(buffer);
    Some(Arc::new(RenderImage::new(smallvec::smallvec![frame])))
}

pub(crate) fn bc7_texture(raster: &explorer_model::Bc7RasterPayload) -> Option<Arc<RenderImage>> {
    raster.validate(64 * 1024 * 1024).then(|| {
        RenderImage::new_bc7_srgb(gpui::CompressedRaster {
            kind: match raster.kind {
                explorer_model::CompressedRasterKind::Icon => gpui::CompressedRasterKind::Icon,
                explorer_model::CompressedRasterKind::Thumbnail => {
                    gpui::CompressedRasterKind::Thumbnail
                }
            },
            width: raster.width,
            height: raster.height,
            padded_width: raster.padded_width,
            padded_height: raster.padded_height,
            row_pitch: raster.row_pitch,
            blocks: Arc::from(raster.blocks.clone()),
        })
        .map(Arc::new)
    })?
}

pub(crate) fn thumbnail_texture(
    pixels: &explorer_model::ThumbnailPixels,
) -> Option<Arc<RenderImage>> {
    let width = usize::try_from(pixels.width).ok()?;
    let height = usize::try_from(pixels.height).ok()?;
    let tight_stride = width.checked_mul(4)?;
    let source_stride = usize::try_from(pixels.stride).ok()?;
    let mut owned = if source_stride == tight_stride {
        pixels.bytes.clone()
    } else {
        let capacity = tight_stride.checked_mul(height)?;
        let mut tight = Vec::with_capacity(capacity);
        for row in pixels.bytes.chunks_exact(source_stride).take(height) {
            tight.extend_from_slice(row.get(..tight_stride)?);
        }
        tight
    };
    prepare_shell_texture_pixels(&mut owned);
    let buffer = image::RgbaImage::from_raw(pixels.width, pixels.height, owned)?;
    Some(Arc::new(RenderImage::new(smallvec::smallvec![
        image::Frame::new(buffer)
    ])))
}

fn previewable_image(location: &explorer_model::LocationDescriptor) -> bool {
    location
        .path()
        .and_then(std::path::Path::extension)
        .and_then(std::ffi::OsStr::to_str)
        .is_some_and(|extension| {
            matches!(
                extension.to_ascii_lowercase().as_str(),
                "jpg" | "jpeg" | "png" | "bmp" | "gif" | "webp" | "tif" | "tiff"
            )
        })
}

fn namespace_thumbnail_supported(entry: &explorer_model::FileEntry) -> bool {
    explorer_model::namespace_command_enabled(
        &explorer_model::NamespaceAvailability::Available,
        entry.metadata.namespace_capabilities,
        explorer_model::NamespaceCommand::Thumbnail,
    )
}

fn is_remote_virtual_location(location: &explorer_model::LocationDescriptor) -> bool {
    matches!(
        location,
        explorer_model::LocationDescriptor::Virtual(remote)
            if explorer_model::is_remote_provider_id(&remote.provider_id)
    )
}

pub(crate) fn remote_file_fallback_icon_kind(
    entry: &explorer_model::FileEntry,
) -> Option<explorer_model::RemoteFileIconKind> {
    (!entry.is_container && is_remote_virtual_location(&entry.location))
        .then(|| explorer_model::classify_remote_file_name(&entry.display_name).icon_kind)
}

#[cfg(test)]
mod remote_file_fallback_icon_tests {
    use super::remote_file_fallback_icon_kind;
    use explorer_model::{
        FileEntry, FileEntryMetadata, LocationDescriptor, RemoteFileIconKind, ShellItemId,
        VirtualLocationDescriptor,
    };

    fn entry(name: &str, provider: &str, is_container: bool) -> FileEntry {
        FileEntry {
            id: ShellItemId::from_provider_bytes(name.as_bytes()).expect("remote identity"),
            display_name: name.to_owned(),
            location: LocationDescriptor::Virtual(VirtualLocationDescriptor {
                provider_id: provider.to_owned(),
                container_identity: [7; 16],
                container_generation: 1,
                entry_id: Some(1),
                provider_entry_key: None,
                public_authority: Some("fixture".to_owned()),
                components: vec![name.to_owned()],
            }),
            is_container,
            metadata: FileEntryMetadata::default(),
        }
    }

    #[test]
    fn required_remote_examples_select_category_icons() {
        for (name, expected) in [
            ("manual.pdf", RemoteFileIconKind::Pdf),
            ("readme.txt", RemoteFileIconKind::Text),
            ("photo.jpg", RemoteFileIconKind::Image),
            ("backup.tar.gz", RemoteFileIconKind::Archive),
            ("firmware.bin.gz", RemoteFileIconKind::Archive),
            ("bundle.tgz", RemoteFileIconKind::Archive),
            (".bashrc", RemoteFileIconKind::Settings),
            (".profile", RemoteFileIconKind::Settings),
            ("report.docx", RemoteFileIconKind::Word),
            ("budget.xlsx", RemoteFileIconKind::Spreadsheet),
            ("briefing.pptx", RemoteFileIconKind::Presentation),
            ("notes.one", RemoteFileIconKind::Notebook),
            ("contacts.accdb", RemoteFileIconKind::Database),
            ("archive.pst", RemoteFileIconKind::Mail),
            ("application.apk", RemoteFileIconKind::AndroidPackage),
            ("init.sh", RemoteFileIconKind::Script),
            ("font.woff2", RemoteFileIconKind::Font),
            ("certificate.pem", RemoteFileIconKind::Certificate),
            ("disk.qcow2", RemoteFileIconKind::DiskImage),
            ("index.html", RemoteFileIconKind::Web),
            ("manifest.json", RemoteFileIconKind::Data),
            ("layout.xml", RemoteFileIconKind::Markup),
            ("mystery.unknown", RemoteFileIconKind::Generic),
        ] {
            assert_eq!(
                remote_file_fallback_icon_kind(&entry(name, "adb", false)),
                Some(expected)
            );
            assert_eq!(
                remote_file_fallback_icon_kind(&entry(name, "sftp", false)),
                Some(expected)
            );
        }
    }

    #[test]
    fn containers_and_non_remote_locations_do_not_select_remote_file_icons() {
        assert_eq!(
            remote_file_fallback_icon_kind(&entry("folder.txt", "adb", true)),
            None
        );
        assert_eq!(
            remote_file_fallback_icon_kind(&entry("plugin.txt", "extension", false)),
            None
        );
        let mut local = entry("local.txt", "adb", false);
        local.location = LocationDescriptor::file_system(r"C:\fixture\local.txt");
        assert_eq!(remote_file_fallback_icon_kind(&local), None);
    }
}

/// GPUI CE's Windows image upload path consumes the first and third byte as B and R even though
/// `image::RgbaImage` names them R and B. Keep the Shell/cache boundary in portable straight RGBA
/// and adapt only at the renderer boundary; otherwise Explorer's yellow folder becomes cyan.
fn prepare_shell_texture_pixels(pixels: &mut [u8]) {
    for pixel in pixels.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
}

impl Render for ExplorerRoot {
    #[allow(
        clippy::too_many_lines,
        reason = "the root registers the complete, auditable keyboard action scope in one place"
    )]
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.restore_menu_input_if_closed();
        // Navigation commits asynchronously. Return focus before the address editor
        // is unmounted, otherwise global shortcuts target a detached input node.
        if !matches!(
            self.state.tabs().active_tab().view.address.mode,
            explorer_model::AddressBarMode::Editing
                | explorer_model::AddressBarMode::NavigationError
        ) && self
            .address_input
            .as_ref()
            .is_some_and(|input| input.read(cx).focus_handle(cx).is_focused(window))
        {
            self.synchronize_native_focus(window, cx);
        }
        self.shell_icons.release_unused_atlas_images(window);
        self.sync_active_file_scroll();
        self.sync_windows_appearance(window);
        if cfg!(windows) && window.is_window_active() {
            let tab = self.state.tabs().active_tab();
            let directory = (tab.id, tab.generation);
            if self.context_menu_initial_directory != Some(directory)
                && tab.visible_snapshot().is_some()
            {
                self.context_menu_initial_directory = Some(directory);
                self.prepare_hover_context_menu(None, false, window, cx);
            }
        }
        let window_title = active_window_title(self.state.tabs());
        if self.last_window_title.as_deref() != Some(window_title.as_str()) {
            window.set_window_title(&window_title);
            self.last_window_title = Some(window_title);
        }
        // Blur work runs on deactivation, not on every inactive frame: a compositor that never
        // activates the window (headless sessions) would otherwise undo it in the frame it starts.
        let window_deactivated = self.window_was_active && !window.is_window_active();
        self.window_was_active = window.is_window_active();
        if window_deactivated && self.state.rename_editor().is_some() {
            match self
                .state
                .commit_inline_rename(explorer_model::RenameCommitTrigger::Blur)
            {
                Ok(Some(request)) => {
                    self.execute_file_operation(request);
                    self.rename_input = None;
                }
                Ok(None) => self.rename_input = None,
                Err(_) => {}
            }
        }
        if window_deactivated
            && (matches!(
                self.state.tabs().active_tab().view.address.mode,
                explorer_model::AddressBarMode::EnumeratingMenu { .. }
            ) || self.state.tabs().active_tab().view.address.overflow_open)
        {
            self.state.close_address_menu();
        }
        if window_deactivated
            && matches!(
                self.state.tabs().active_tab().view.address.mode,
                explorer_model::AddressBarMode::Editing
                    | explorer_model::AddressBarMode::NavigationError
            )
        {
            self.state.cancel_address_edit();
        }
        if window_deactivated {
            self.state.close_navigation_history_menu();
            self.state.close_sort_menu();
            self.state.close_view_menu();
            self.state.close_more_menu();
            self.state.close_extensions_menu();
            self.state.close_new_menu();
            self.state.dismiss_bookmark_browse_menus();
            self.state.cancel_permanent_delete_confirmation();
        }
        if self.state.scrollbar_drag_session().is_some() && !window.is_window_active() {
            self.terminate_scrollbar_drag(
                interaction::ScrollbarTerminal::WindowBlur,
                ActionSource::Programmatic,
            );
        }
        if self.state.details_column_resize_active() && !window.is_window_active() {
            self.terminate_details_column_resize();
        }
        if self.state.column_width_resize_active() && !window.is_window_active() {
            self.state.end_column_width_resize();
        }
        if self.state.marquee_session().is_some() && !window.is_window_active() {
            self.state.end_marquee();
            self.pointer_capture.take();
        }
        if (self.state.scrollbar_drag_session().is_some()
            || self.state.details_column_resize_active()
            || self.state.marquee_session().is_some())
            && self
                .pointer_capture
                .as_ref()
                .is_some_and(|capture| !capture.is_owned())
        {
            if self.state.marquee_session().is_some() {
                self.state.end_marquee();
                self.pointer_capture.take();
            } else if self.state.scrollbar_drag_session().is_some() {
                self.terminate_scrollbar_drag(
                    interaction::ScrollbarTerminal::CaptureLost,
                    ActionSource::Programmatic,
                );
            } else {
                self.terminate_details_column_resize();
            }
        }
        self.file_viewport_width =
            chrome::explorer_file_viewport_width(window, &self.state, self.tokens);
        self.state
            .set_column_file_viewport_width(self.file_viewport_width);
        self.apply_pending_file_row_reveal(window);
        let view_settings = self.state.view_settings();
        let rebuilds_before = self.state.presentation_rebuilds();
        let file_presentation = self.state.directory_presentation();
        if self.state.presentation_rebuilds() != rebuilds_before {
            self.file_performance.record_presentation_rebuild();
        }
        if let Some(presentation) = file_presentation.as_ref() {
            self.file_performance
                .record_directory_revision(presentation.revision());
        }
        // Borrow the rows of this frame's listing; the icon passes below only read them.
        let listing = file_presentation
            .as_ref()
            .map(|presentation| Arc::clone(presentation.entries()));
        let listed = |presentation: &file_view::DirectoryPresentation, ordinal: usize| {
            let index = *presentation.ordered_indices().get(ordinal)?;
            listing.as_ref()?.get(index)
        };
        let (realized_entries, visible_entries) = file_presentation
            .as_ref()
            .map(|presentation| {
                let metrics = chrome::spatial_grid_layout(
                    chrome::spatial_grid_metrics(&view_settings, self.tokens.layout),
                    self.file_viewport_width,
                    presentation.len(),
                )
                .metrics;
                let scroll_offset = (-f32::from(self.file_scroll.offset().y)).max(0.0);
                let measured_viewport_height = f32::from(self.file_scroll.bounds().size.height);
                let fallback_viewport_height =
                    chrome::explorer_file_viewport_height(window, self.tokens);
                let layout_ready = measured_viewport_height > metrics.cell_height
                    || fallback_viewport_height > metrics.cell_height;
                let viewport_height = if measured_viewport_height > 0.0 {
                    measured_viewport_height
                } else {
                    fallback_viewport_height
                }
                .max(metrics.cell_height);
                let prime_cap = icon_prime_cap(&view_settings, self.shell_icon_dpi);
                let header_height = if view_settings.mode == explorer_model::ViewMode::Details {
                    self.tokens.layout.details_header_height.value()
                } else {
                    0.0
                };
                let range = if let Some(range) =
                    prelayout_icon_range(presentation.len(), layout_ready, prime_cap)
                {
                    range
                } else if metrics.wrapped {
                    file_view::fixed_grid_virtual_range(
                        presentation.len(),
                        metrics.cell_width,
                        metrics.cell_height,
                        self.file_viewport_width.max(metrics.cell_width),
                        viewport_height,
                        scroll_offset,
                        2,
                    )
                    .items
                } else {
                    file_view::fixed_virtual_range(
                        presentation.len(),
                        metrics.cell_height,
                        (viewport_height - header_height).max(metrics.cell_height),
                        (scroll_offset - header_height).max(0.0),
                        2,
                    )
                    .items
                };
                let visible = if !layout_ready {
                    range.clone()
                } else if metrics.wrapped {
                    file_view::fixed_grid_virtual_range(
                        presentation.len(),
                        metrics.cell_width,
                        metrics.cell_height,
                        self.file_viewport_width.max(metrics.cell_width),
                        viewport_height,
                        scroll_offset,
                        0,
                    )
                    .items
                } else {
                    file_view::fixed_virtual_range(
                        presentation.len(),
                        metrics.cell_height,
                        (viewport_height - header_height).max(metrics.cell_height),
                        (scroll_offset - header_height).max(0.0),
                        0,
                    )
                    .items
                };
                let visible_entries = visible
                    .clone()
                    .filter_map(|ordinal| listed(presentation, ordinal))
                    .collect::<Vec<_>>();
                let realized_entries = file_view::visible_first_ordinals(
                    prime_top_icon_range(presentation.len(), scroll_offset, range, prime_cap),
                    visible,
                )
                .into_iter()
                .filter_map(|ordinal| listed(presentation, ordinal))
                .collect::<Vec<_>>();
                (realized_entries, visible_entries)
            })
            .unwrap_or_default();
        self.state.ensure_column_branch();
        let column_icon_entries =
            if self.state.effective_view_mode() == explorer_model::ViewMode::Columns {
                self.state
                    .visible_column_entries(f32::from(window.viewport_size().height).max(120.0))
            } else {
                Vec::new()
            };
        let icon_entries = if column_icon_entries.is_empty() {
            realized_entries.clone()
        } else {
            column_icon_entries.iter().collect()
        };
        let theme = match self.tokens.theme.mode {
            ThemeMode::Light => explorer_model::ShellIconTheme::Light,
            ThemeMode::Dark => explorer_model::ShellIconTheme::Dark,
        };
        let logical_size = navigation_pane::view_icon_logical_size_for_settings(&view_settings);
        let visible_entries = if view_settings.mode == explorer_model::ViewMode::Columns {
            &icon_entries
        } else {
            &visible_entries
        };
        self.shell_icons.protected_keys = visible_entries
            .iter()
            .map(|entry| {
                let mut key = file_icon_cache_key(
                    entry,
                    theme,
                    self.shell_icon_dpi,
                    logical_size,
                    self.icon_epochs.association(),
                );
                key.overlay_generation = self
                    .item_overlay_epochs
                    .get(&entry.id)
                    .copied()
                    .unwrap_or_else(|| self.icon_epochs.overlay());
                key
            })
            .collect();
        // Small sidebar and breadcrumb visuals remain needed while large file
        // icons and thumbnails churn through the shared bounded cache.
        self.shell_icons.protected_keys.extend(
            self.shell_icons
                .entries
                .keys()
                .filter(|key| key.item_id.is_none())
                .cloned(),
        );
        if !icon_entries.is_empty() {
            let tab = self.state.tabs().active_tab();
            let context = explorer_model::RequestContext::new(tab.id, tab.generation);
            self.submit_listed_icon_loads(&context, &icon_entries);
        }
        if self.service.is_some() {
            self.submit_bookmark_icon_loads(false);
        }
        let preview_entry = self.state.integrated_preview_entry();
        for command in self.state.plan_column_loads() {
            self.submit_command(command);
        }
        self.synchronize_preview_thumbnail(preview_entry.as_ref());
        if let Some(texture) = &self.preview_texture {
            self.shell_icons.track_atlas_image(texture);
        }
        self.synchronize_preview_handler(preview_entry.as_ref());
        self.synchronize_preview_content(preview_entry.as_ref());
        let ((), measurement) = measure_callback("SubmitDetailsColumns", || {
            self.submit_folder_size_requests();
            self.submit_listed_code_lines_requests(&realized_entries);
            self.submit_size_map_requests();
        });
        measurement.record();
        let size_map_context = {
            let tab = self.state.tabs().active_tab();
            self.size_map_visual_context
                .as_ref()
                .filter(|context| context.tab_id == tab.id && context.generation == tab.generation)
                .cloned()
        };
        let file_icons = self.listed_icon_snapshot(&icon_entries);
        let safe_mode_offer = self.safe_mode_offers.first().cloned();
        let safe_mode_error = self.safe_mode_confirmation_error.clone();
        let content = chrome::ExplorerWindow::new(self.tokens, self.state.clone())
            .with_shell_icons(
                file_icons.textures,
                file_icons.thumbnail_keys,
                self.shell_icon_dpi,
            )
            .with_file_presentation(file_presentation)
            .with_file_performance(Arc::clone(&self.file_performance))
            .with_navigation_scroll(self.navigation_scroll.clone())
            .with_file_scroll(self.file_scroll.clone())
            .with_tab_scroll(self.tab_scroll.clone())
            .with_text_inputs(
                self.address_input.as_ref().map(gpui::Entity::downgrade),
                self.search_input.as_ref().map(gpui::Entity::downgrade),
                self.rename_input.as_ref().map(gpui::Entity::downgrade),
            )
            .with_breadcrumb_menu_focus(self.breadcrumb_menu_focus.clone())
            .with_command_menu_focus(self.command_menu_focus.clone())
            .with_busy_indicator(
                self.busy_indicator()
                    .map(|indicator| self.catalog().t(indicator.kind.message_id())),
            )
            .with_preview_thumbnail(self.preview_texture.clone(), self.preview_thumbnail_failed)
            .with_column_preview_content(self.preview_content.content())
            .with_column_handler_phase(column_view::column_handler_phase(
                self.preview_coordinator.lifecycle(),
            ))
            .with_folder_size_visuals(
                self.folder_size_visuals
                    .as_ref()
                    .map(|visuals| Arc::new(visuals.render_snapshot())),
            )
            .with_visual_column_runtime(self.visual_column_runtime.clone())
            .with_code_lines_columns(
                self.code_lines_visuals
                    .iter()
                    .map(|visuals| Arc::new(visuals.render_snapshot()))
                    .collect(),
                self.code_lines_runtimes.clone(),
            )
            .with_size_map(
                self.size_map_is_active(),
                size_map_context.as_ref().and_then(|context| {
                    let mut visuals = self.size_map_visuals.clone()?;
                    if let Some(sizes) = &self.folder_size_visuals {
                        visuals.apply_folder_totals(context, sizes);
                    }
                    Some(visuals)
                }),
                self.size_map_runtime.clone(),
                size_map_context,
            )
            .on_action(std::rc::Rc::new(cx.listener(
                |this, action: &ExplorerAction, window, cx| {
                    this.handle_action(action.clone(), ActionSource::Mouse, window, cx);
                },
            )));
        #[cfg(target_os = "linux")]
        let window_resize_handles = window_resize_linux::window_resize_handles(window);
        #[cfg(not(target_os = "linux"))]
        let window_resize_handles = Vec::<gpui::AnyElement>::new();
        div()
            .id("explorer-action-scope")
            .child(interaction_log::interaction_event_layer())
            .size_full()
            .when_some(self.focus_handle.clone(), |element, focus_handle| {
                element.track_focus(&focus_handle)
            })
            .on_action(
                cx.listener(|this, _: &actions::NewExplorerTab, window, cx| {
                    this.handle_action(ExplorerAction::NewTab, ActionSource::Keyboard, window, cx);
                }),
            )
            .on_action(
                cx.listener(|this, _: &actions::ReopenClosedExplorer, window, cx| {
                    this.handle_action(
                        ExplorerAction::ReopenClosed,
                        ActionSource::Keyboard,
                        window,
                        cx,
                    );
                }),
            )
            .on_action(
                cx.listener(|this, _: &actions::CloseExplorerTab, window, cx| {
                    interaction_log::record_ui_interaction(
                        "key_shortcut",
                        "chord=ctrl+w phase=binding outcome=CloseActiveTab",
                    );
                    this.handle_action(
                        ExplorerAction::CloseActiveTab,
                        ActionSource::Keyboard,
                        window,
                        cx,
                    );
                }),
            )
            .on_action(
                cx.listener(|this, _: &actions::NextExplorerTab, window, cx| {
                    this.handle_action(ExplorerAction::NextTab, ActionSource::Keyboard, window, cx);
                }),
            )
            .on_action(
                cx.listener(|this, _: &actions::PreviousExplorerTab, window, cx| {
                    this.handle_action(
                        ExplorerAction::PreviousTab,
                        ActionSource::Keyboard,
                        window,
                        cx,
                    );
                }),
            )
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" && this.state.pending_right_drop().is_some() {
                    this.handle_action(
                        ExplorerAction::ResolveRightDrop {
                            effect: explorer_model::DragEffect::None,
                        },
                        ActionSource::Keyboard,
                        window,
                        cx,
                    );
                    cx.stop_propagation();
                    return;
                }
                let mut shortcut = interaction_log::ShortcutTrace::begin(
                    event,
                    &format!("{:?}", this.state.focused_surface()),
                );
                let paste_key = event.keystroke.modifiers.control
                    && !event.keystroke.modifiers.shift
                    && !event.keystroke.modifiers.alt
                    && event.keystroke.key.eq_ignore_ascii_case("v");
                if paste_key
                    && (this.state.about_dialog().is_some()
                        || !this.safe_mode_offers.is_empty()
                        || this.state.lock_recovery().is_some()
                        || this.state.permanent_delete_confirmation_count().is_some())
                {
                    this.state.reject_paste("status-paste-modal");
                    shortcut.note("paste_blocked_by_dialog");
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                if this.state.bookmark_folder_menu().is_some() && event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    this.state.dismiss_bookmark_browse_menus();
                    cx.notify();
                    return;
                }
                if this.state.bookmark_context_menu().is_some() && event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    this.handle_action(
                        ExplorerAction::CloseBookmarkContextMenu,
                        ActionSource::Keyboard,
                        window,
                        cx,
                    );
                    return;
                }
                if this.state.app_context_menu_open() && event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    this.handle_action(
                        ExplorerAction::CloseRemoteContextMenu,
                        ActionSource::Keyboard,
                        window,
                        cx,
                    );
                    return;
                }
                if this.state.bookmark_editor().is_some() && event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    this.handle_action(
                        ExplorerAction::CancelBookmarkEditor,
                        ActionSource::Keyboard,
                        window,
                        cx,
                    );
                    return;
                }
                if this.state.bookmark_folder_delete_confirmation().is_some()
                    && event.keystroke.key == "escape"
                {
                    cx.stop_propagation();
                    this.handle_action(
                        ExplorerAction::CancelRemoveBookmarkFolder,
                        ActionSource::Keyboard,
                        window,
                        cx,
                    );
                    return;
                }
                if this.state.about_dialog().is_some() {
                    shortcut.note("blocked_by_about_dialog");
                    cx.stop_propagation();
                    if event.keystroke.key == "escape" {
                        this.handle_action(
                            ExplorerAction::CloseAboutDialog,
                            ActionSource::Keyboard,
                            window,
                            cx,
                        );
                    }
                    return;
                }
                if let Some(presentation_token) = this
                    .safe_mode_offers
                    .first()
                    .map(|offer| offer.presentation_token)
                {
                    shortcut.note("blocked_by_safe_mode");
                    cx.stop_propagation();
                    if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                        this.confirm_safe_mode_offer(presentation_token);
                        cx.notify();
                    }
                    return;
                }
                let lock_modal_action = this.state.lock_recovery().and_then(|recovery| match event
                    .keystroke
                    .key
                    .as_str()
                {
                    "enter" | "space" => Some(match recovery.focused_target() {
                        state::LockRecoveryFocusTarget::CloseAndRetry => {
                            ExplorerAction::CloseLockOwnersAndRetry
                        }
                        state::LockRecoveryFocusTarget::Retry => ExplorerAction::RetryLockedDelete,
                        state::LockRecoveryFocusTarget::Cancel => {
                            ExplorerAction::CancelLockedDeleteRecovery
                        }
                    }),
                    "tab" => Some(ExplorerAction::MoveLockedDeleteDialogFocus {
                        direction: if event.keystroke.modifiers.shift {
                            -1
                        } else {
                            1
                        },
                    }),
                    "escape" => Some(ExplorerAction::CancelLockedDeleteRecovery),
                    _ => None,
                });
                if this.state.lock_recovery().is_some() && lock_modal_action.is_none() {
                    shortcut.note("blocked_by_lock_recovery");
                    cx.stop_propagation();
                    return;
                }
                let modal_action = lock_modal_action.or_else(|| {
                    this.state
                        .permanent_delete_confirmation_focus()
                        .and_then(|focused| match event.keystroke.key.as_str() {
                            "enter" | "space" => Some(match focused {
                                actions::PermanentDeleteDialogTarget::Cancel => {
                                    ExplorerAction::CancelPermanentDelete
                                }
                                actions::PermanentDeleteDialogTarget::Delete => {
                                    ExplorerAction::ConfirmPermanentDelete
                                }
                            }),
                            "tab" => Some(ExplorerAction::MovePermanentDeleteDialogFocus {
                                direction: if event.keystroke.modifiers.shift {
                                    -1
                                } else {
                                    1
                                },
                            }),
                            "escape" => Some(ExplorerAction::CancelPermanentDelete),
                            _ => None,
                        })
                });
                if this.state.permanent_delete_confirmation_count().is_some()
                    && modal_action.is_none()
                {
                    shortcut.note("blocked_by_delete_confirmation");
                    cx.stop_propagation();
                    return;
                }
                if let Some(action) = modal_action.or_else(|| {
                    this.navigation_history_key_action(event)
                        .or_else(|| this.breadcrumb_key_action(event))
                        .or_else(|| this.command_extensions_key_action(event))
                        .or_else(|| this.details_column_menu_key_action(event))
                        .or_else(|| this.command_new_key_action(event))
                        .or_else(|| this.command_sort_key_action(event))
                        .or_else(|| this.command_app_menu_key_action(event))
                        .or_else(|| this.command_view_key_action(event))
                        .or_else(|| this.command_more_key_action(event))
                        .or_else(|| this.navigation_tree_key_action(event))
                        .or_else(|| this.file_view_key_action(event, window))
                        .or_else(|| {
                            (this.state.rename_editor().is_none()
                                && this.state.bookmark_editor().is_none())
                            .then(|| {
                                let surface = this.state.focused_surface();
                                current_folder_paste_key_action(event, surface).or_else(|| {
                                    (!matches!(
                                        surface,
                                        focus::FocusSurface::AddressBar
                                            | focus::FocusSurface::Search
                                            | focus::FocusSurface::PreviewPane
                                    ))
                                    .then(|| file_history_key_action(event))
                                    .flatten()
                                })
                            })
                            .flatten()
                        })
                }) {
                    shortcut.note(action.name());
                    cx.stop_propagation();
                    this.handle_action(action, ActionSource::Keyboard, window, cx);
                } else if this.forward_preview_accelerator(event) {
                    shortcut.note("preview_accelerator");
                    cx.stop_propagation();
                } else {
                    shortcut.note_if_pending(clipboard_shortcut_ignore_reason(this, event));
                    if paste_key {
                        this.state.reject_paste("status-paste-focus");
                        cx.notify();
                    }
                }
            }))
            .on_action(cx.listener(|this, _: &actions::NavigateBack, window, cx| {
                this.handle_action(ExplorerAction::Back, ActionSource::Keyboard, window, cx);
            }))
            .on_action(
                cx.listener(|this, _: &actions::NavigateForward, window, cx| {
                    this.handle_action(ExplorerAction::Forward, ActionSource::Keyboard, window, cx);
                }),
            )
            .on_action(cx.listener(|this, _: &actions::NavigateUp, window, cx| {
                this.handle_action(ExplorerAction::Up, ActionSource::Keyboard, window, cx);
            }))
            .on_action(
                cx.listener(|this, _: &actions::RefreshExplorer, window, cx| {
                    this.handle_action(ExplorerAction::Refresh, ActionSource::Keyboard, window, cx);
                }),
            )
            .on_action(
                cx.listener(|this, _: &actions::RenameFocusedItem, window, cx| {
                    tracing::info!(
                        focused_surface = ?this.state.focused_surface(),
                        rename_editor_active = this.state.rename_editor().is_some(),
                        focused_row = ?this.state.focused_row_index(),
                        "F2 rename binding received"
                    );
                    if this.state.focused_surface() == focus::FocusSurface::FileView {
                        this.handle_action(
                            ExplorerAction::BeginRenameFocused,
                            ActionSource::Keyboard,
                            window,
                            cx,
                        );
                    }
                }),
            )
            .on_action(
                cx.listener(|this, _: &actions::FocusAddressBar, window, cx| {
                    this.handle_action(
                        ExplorerAction::FocusAddress,
                        ActionSource::Keyboard,
                        window,
                        cx,
                    );
                }),
            )
            .on_action(
                cx.listener(|this, _: &actions::FocusSearchBox, window, cx| {
                    this.handle_action(
                        ExplorerAction::FocusSearch,
                        ActionSource::Keyboard,
                        window,
                        cx,
                    );
                }),
            )
            .on_action(
                cx.listener(|this, _: &actions::FocusNextSurface, window, cx| {
                    this.handle_action(
                        ExplorerAction::FocusNext,
                        ActionSource::Keyboard,
                        window,
                        cx,
                    );
                }),
            )
            .on_action(
                cx.listener(|this, _: &actions::FocusPreviousSurface, window, cx| {
                    this.handle_action(
                        ExplorerAction::FocusPrevious,
                        ActionSource::Keyboard,
                        window,
                        cx,
                    );
                }),
            )
            .on_action(
                cx.listener(|this, _: &actions::SubmitFocusedInput, window, cx| {
                    let action = if this.state.rename_editor().is_some() {
                        ExplorerAction::CommitInlineRename
                    } else {
                        ExplorerAction::SubmitFocusedInput
                    };
                    this.handle_action(action, ActionSource::Keyboard, window, cx);
                }),
            )
            .on_action(
                cx.listener(|this, _: &actions::CancelFocusedInput, window, cx| {
                    let action = if this.state.rename_editor().is_some() {
                        ExplorerAction::CancelInlineRename
                    } else {
                        ExplorerAction::CancelFocusedInput
                    };
                    this.handle_action(action, ActionSource::Keyboard, window, cx);
                }),
            )
            .on_action(
                cx.listener(|this, _: &actions::CancelScrollbarDrag, window, cx| {
                    if this.cancel_window_tab_drag() {
                        cx.stop_active_drag(window);
                        cx.notify();
                        return;
                    }
                    if this.state.column_width_resize_active() {
                        this.handle_action(
                            ExplorerAction::EndColumnWidthResize,
                            ActionSource::Keyboard,
                            window,
                            cx,
                        );
                        return;
                    }
                    if this.state.context_menu_pending() {
                        if let Some(command) = this.state.cancel_pending_context_menu() {
                            this.submit_command(command);
                        }
                        return;
                    }
                    if this.state.app_context_menu_open() {
                        this.handle_action(
                            ExplorerAction::CloseRemoteContextMenu,
                            ActionSource::Keyboard,
                            window,
                            cx,
                        );
                        return;
                    }
                    if this.state.bookmark_context_menu().is_some() {
                        this.handle_action(
                            ExplorerAction::CloseBookmarkContextMenu,
                            ActionSource::Keyboard,
                            window,
                            cx,
                        );
                        return;
                    }
                    let menu_action = if this.state.folder_options().is_some() {
                        Some(ExplorerAction::CloseFolderOptions)
                    } else if this.state.permanent_delete_confirmation_count().is_some() {
                        Some(ExplorerAction::CancelPermanentDelete)
                    } else if this.state.lock_recovery().is_some() {
                        Some(ExplorerAction::CancelLockedDeleteRecovery)
                    } else if this.state.navigation_history_menu_direction().is_some() {
                        Some(ExplorerAction::CloseNavigationHistory)
                    } else if this.state.details_column_menu().is_some() {
                        Some(ExplorerAction::CloseDetailsColumnMenu)
                    } else if this.state.extension_command_panel().is_some() {
                        Some(ExplorerAction::CloseExtensionCommandPanel)
                    } else if this.state.transfer_panel_open() {
                        Some(ExplorerAction::CloseTransferPanel)
                    } else if this.state.extensions_menu_open() {
                        Some(ExplorerAction::CloseExtensionsMenu)
                    } else if this.state.new_menu_open() {
                        Some(ExplorerAction::CloseNewMenu)
                    } else if this.state.sort_menu_open() {
                        Some(ExplorerAction::CloseSortMenu)
                    } else if this.state.view_menu_open() {
                        Some(ExplorerAction::CloseViewMenu)
                    } else if this.state.more_menu_open() {
                        Some(ExplorerAction::CloseMoreMenu)
                    } else {
                        None
                    };
                    if let Some(action) = menu_action {
                        this.handle_action(action, ActionSource::Keyboard, window, cx);
                    } else if matches!(
                        this.state.focused_surface(),
                        focus::FocusSurface::Search | focus::FocusSurface::AddressBar
                    ) || this.state.rename_editor().is_some()
                    {
                        let action = if this.state.rename_editor().is_some() {
                            ExplorerAction::CancelInlineRename
                        } else {
                            ExplorerAction::CancelFocusedInput
                        };
                        this.handle_action(action, ActionSource::Keyboard, window, cx);
                    } else if matches!(
                        this.state.tabs().active_tab().view.address.mode,
                        explorer_model::AddressBarMode::EnumeratingMenu { .. }
                    ) || this.state.tabs().active_tab().view.address.overflow_open
                    {
                        this.handle_action(
                            ExplorerAction::CloseBreadcrumbMenu,
                            ActionSource::Keyboard,
                            window,
                            cx,
                        );
                    } else if this.state.focused_surface() == focus::FocusSurface::FileView
                        && this.state.file_view_typeahead_active()
                    {
                        this.handle_action(
                            ExplorerAction::ClearFileViewTypeAhead,
                            ActionSource::Keyboard,
                            window,
                            cx,
                        );
                    } else if this.state.details_column_resize_active() {
                        this.handle_action(
                            ExplorerAction::EndDetailsColumnResize,
                            ActionSource::Keyboard,
                            window,
                            cx,
                        );
                    } else {
                        this.handle_action(
                            ExplorerAction::EndScrollbarDrag {
                                reason: interaction::ScrollbarTerminal::Escape,
                            },
                            ActionSource::Keyboard,
                            window,
                            cx,
                        );
                    }
                }),
            )
            .on_action(
                cx.listener(|this, _: &actions::ToggleExplorerTheme, window, cx| {
                    this.handle_action(
                        ExplorerAction::ToggleTheme,
                        ActionSource::Keyboard,
                        window,
                        cx,
                    );
                }),
            )
            .on_action(
                cx.listener(|this, _: &actions::ToggleExplorerPreview, window, cx| {
                    this.handle_action(
                        ExplorerAction::TogglePreviewPane,
                        ActionSource::Keyboard,
                        window,
                        cx,
                    );
                }),
            )
            .on_action(
                cx.listener(|this, _: &actions::CloseExplorerWindow, window, cx| {
                    this.handle_action(
                        ExplorerAction::CloseWindow,
                        ActionSource::Keyboard,
                        window,
                        cx,
                    );
                }),
            )
            .on_action(
                cx.listener(|this, _: &actions::ShowTransferPanel, window, cx| {
                    this.handle_action(
                        ExplorerAction::ToggleTransferPanel,
                        ActionSource::Keyboard,
                        window,
                        cx,
                    );
                }),
            )
            .on_action(
                cx.listener(|this, _: &actions::OpenHistoryLibrary, window, cx| {
                    this.handle_action(
                        ExplorerAction::OpenBookmarkManagerHistory,
                        ActionSource::Keyboard,
                        window,
                        cx,
                    );
                }),
            )
            .on_action(
                cx.listener(|this, _: &actions::ShowExtensionsMenu, window, cx| {
                    this.handle_action(
                        ExplorerAction::ToggleExtensionsMenu,
                        ActionSource::Keyboard,
                        window,
                        cx,
                    );
                }),
            )
            .on_action(
                cx.listener(|this, _: &actions::ShrinkNavigationPane, window, cx| {
                    this.handle_action(
                        ExplorerAction::AdjustNavigationPaneWidth { direction: -1 },
                        ActionSource::Keyboard,
                        window,
                        cx,
                    );
                }),
            )
            .on_action(
                cx.listener(|this, _: &actions::GrowNavigationPane, window, cx| {
                    this.handle_action(
                        ExplorerAction::AdjustNavigationPaneWidth { direction: 1 },
                        ActionSource::Keyboard,
                        window,
                        cx,
                    );
                }),
            )
            .on_action(
                cx.listener(|this, _: &actions::ShrinkSidePane, window, cx| {
                    this.handle_action(
                        ExplorerAction::AdjustSidePaneWidth { direction: -1 },
                        ActionSource::Keyboard,
                        window,
                        cx,
                    );
                }),
            )
            .on_action(cx.listener(|this, _: &actions::GrowSidePane, window, cx| {
                this.handle_action(
                    ExplorerAction::AdjustSidePaneWidth { direction: 1 },
                    ActionSource::Keyboard,
                    window,
                    cx,
                );
            }))
            .on_action(
                cx.listener(|this, _: &actions::ResetNavigationPane, window, cx| {
                    this.handle_action(
                        ExplorerAction::ResetNavigationPaneWidth,
                        ActionSource::Keyboard,
                        window,
                        cx,
                    );
                }),
            )
            .child(content)
            .children(window_resize_handles)
            .when_some(safe_mode_offer, |element, offer| {
                let package = offer.package_id.as_deref().unwrap_or("unknown package");
                let extension_name = safe_mode_extension_label(&offer, self.catalog());
                let explanation = self.catalog().t(if offer.package_id.is_some() {
                    "dialog-safe-mode-unfinished-body"
                } else {
                    "dialog-safe-mode-unverified-body"
                });
                let interface = offer
                    .primary_interface_namespace
                    .zip(offer.primary_interface_value)
                    .map_or_else(
                        || "unavailable".to_owned(),
                        |(namespace, value)| format!("{namespace:08x}:{value}"),
                    );
                element.child(
                    div()
                        .id("safe-mode-offer-overlay")
                        .absolute()
                        .top_0()
                        .right_0()
                        .bottom_0()
                        .left_0()
                        .occlude()
                        .flex()
                        .items_center()
                        .justify_center()
                        .bg(theme::MODAL_BACKDROP.to_gpui())
                        .child(
                            div()
                                .id("safe-mode-offer-dialog")
                                .role(Role::Dialog)
                                .aria_label({
                                    let mut args = explorer_i18n::FluentArgs::new();
                                    args.set("package", extension_name.clone());
                                    self.catalog()
                                        .t_args("dialog-safe-mode-confirm-aria", &args)
                                })
                                .w(px(480.0))
                                .max_h(gpui::relative(0.9))
                                .overflow_y_scroll()
                                .p(px(20.0))
                                .rounded(px(8.0))
                                .bg(self.tokens.theme.colors.surface.to_gpui())
                                .text_color(self.tokens.theme.colors.text_primary.to_gpui())
                                .flex()
                                .flex_col()
                                .gap(px(12.0))
                                .child(
                                    div()
                                        .text_size(px(20.0))
                                        .id("safe-mode-title")
                                        .role(Role::Group)
                                        .aria_label(
                                            self.catalog().t("dialog-safe-mode-confirm-title"),
                                        )
                                        .child(self.catalog().t("dialog-safe-mode-confirm-title")),
                                )
                                .child(
                                    div()
                                        .id("safe-mode-suspect-package")
                                        .role(Role::Group)
                                        .aria_label({
                                            let mut args = explorer_i18n::FluentArgs::new();
                                            args.set("package", extension_name.clone());
                                            self.catalog().t_args("dialog-suspect-package", &args)
                                        })
                                        .child({
                                            let mut args = explorer_i18n::FluentArgs::new();
                                            args.set("package", extension_name.clone());
                                            self.catalog().t_args("dialog-suspect-package", &args)
                                        }),
                                )
                                .child(
                                    div()
                                        .id("safe-mode-explanation")
                                        .role(Role::Group)
                                        .aria_label(explanation.clone())
                                        .child(explanation),
                                )
                                .child(
                                    div()
                                        .id("safe-mode-choice-help")
                                        .role(Role::Group)
                                        .aria_label(
                                            self.catalog().t("dialog-safe-mode-reenable-help"),
                                        )
                                        .child(self.catalog().t("dialog-safe-mode-reenable-help")),
                                )
                                .child(
                                    div()
                                        .id("safe-mode-details-toggle")
                                        .role(Role::Button)
                                        .aria_label(self.catalog().t(
                                            if self.safe_mode_details_expanded {
                                                "dialog-safe-mode-hide-details"
                                            } else {
                                                "dialog-safe-mode-show-details"
                                            },
                                        ))
                                        .cursor_pointer()
                                        .child(self.catalog().t(
                                            if self.safe_mode_details_expanded {
                                                "dialog-safe-mode-hide-details"
                                            } else {
                                                "dialog-safe-mode-show-details"
                                            },
                                        ))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.safe_mode_details_expanded =
                                                !this.safe_mode_details_expanded;
                                            cx.notify();
                                        })),
                                )
                                .when(self.safe_mode_details_expanded, |dialog| {
                                    dialog
                                        .child(
                                            div()
                                                .id("safe-mode-package-code")
                                                .role(Role::Group)
                                                .aria_label(format!(
                                                    "{} {package}",
                                                    self.catalog().t("dialog-safe-mode-package-id")
                                                ))
                                                .child(format!(
                                                    "{} {package}",
                                                    self.catalog().t("dialog-safe-mode-package-id")
                                                )),
                                        )
                                        .child(div().child({
                                            let mut args = explorer_i18n::FluentArgs::new();
                                            args.set("value", interface);
                                            self.catalog().t_args("dialog-interface", &args)
                                        }))
                                        .child(div().child({
                                            let mut args = explorer_i18n::FluentArgs::new();
                                            args.set("value", offer.operation.clone());
                                            self.catalog().t_args("dialog-operation", &args)
                                        }))
                                })
                                .when_some(safe_mode_error, |dialog, error| {
                                    dialog.child(
                                        div()
                                            .id("safe-mode-confirmation-error")
                                            .text_color(self.tokens.theme.colors.danger.to_gpui())
                                            .child(error),
                                    )
                                })
                                .child(
                                    div()
                                        .id("safe-mode-confirm")
                                        .role(Role::Button)
                                        .aria_label(self.catalog().t("a11y-confirm-and-reenable"))
                                        .p(px(8.0))
                                        .rounded(px(4.0))
                                        .bg(self.tokens.theme.colors.accent.to_gpui())
                                        .text_color(
                                            self.tokens.theme.colors.selected_text.to_gpui(),
                                        )
                                        .child(self.catalog().t("dialog-confirm-reenable"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.confirm_safe_mode_offer(offer.presentation_token);
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    div()
                                        .id("safe-mode-keep-disabled")
                                        .role(Role::Button)
                                        .aria_label(
                                            self.catalog().t("dialog-safe-mode-keep-disabled"),
                                        )
                                        .p(px(8.0))
                                        .rounded(px(4.0))
                                        .border(px(1.0))
                                        .border_color(self.tokens.theme.colors.divider.to_gpui())
                                        .child(self.catalog().t("dialog-safe-mode-keep-disabled"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.defer_safe_mode_offer(offer.presentation_token);
                                            cx.notify();
                                        })),
                                ),
                        ),
                )
            })
    }
}

/// Creates the baseline resizable Explorer window configuration.
pub fn initial_window_options(cx: &App) -> WindowOptions {
    window_options_with_size(cx, INITIAL_WINDOW_WIDTH, INITIAL_WINDOW_HEIGHT)
}

/// Creates deterministic window options for visual fixtures and tests.
pub fn window_options_with_size(cx: &App, width: f32, height: f32) -> WindowOptions {
    debug_assert!(width >= MINIMUM_WINDOW_WIDTH && width.is_finite());
    debug_assert!(height >= MINIMUM_WINDOW_HEIGHT && height.is_finite());
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(width), px(height)),
            cx,
        ))),
        titlebar: Some(gpui::TitlebarOptions {
            title: Some(SharedString::from(PRODUCT_NAME)),
            appears_transparent: true,
            ..Default::default()
        }),
        is_resizable: true,
        window_min_size: Some(size(px(MINIMUM_WINDOW_WIDTH), px(MINIMUM_WINDOW_HEIGHT))),
        ..Default::default()
    }
}

/// Creates window options from monitor-fitted persisted normal bounds and maximized state.
#[allow(
    clippy::cast_precision_loss,
    reason = "validated window coordinates are converted to GPUI's logical f32 pixel representation"
)]
pub fn window_options_with_placement(
    placement: explorer_model::PersistedWindowPlacement,
) -> WindowOptions {
    let bounds = Bounds {
        origin: gpui::point(
            px(placement.normal_bounds.left as f32),
            px(placement.normal_bounds.top as f32),
        ),
        size: size(
            px(placement.normal_bounds.width as f32),
            px(placement.normal_bounds.height as f32),
        ),
    };
    WindowOptions {
        window_bounds: Some(if placement.maximized {
            WindowBounds::Maximized(bounds)
        } else {
            WindowBounds::Windowed(bounds)
        }),
        titlebar: Some(gpui::TitlebarOptions {
            title: Some(SharedString::from(PRODUCT_NAME)),
            appears_transparent: true,
            ..Default::default()
        }),
        is_resizable: true,
        window_min_size: Some(size(px(MINIMUM_WINDOW_WIDTH), px(MINIMUM_WINDOW_HEIGHT))),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::HashSet,
        sync::{Arc, Mutex},
        time::{Duration, Instant},
    };

    use crate::state::AppViewState;

    #[test]
    fn service_pump_slows_only_after_idle_and_immediately_drains_backlogs() {
        let started = Instant::now();
        assert_eq!(
            super::service_pump_interval(started, started, 0),
            Duration::from_millis(16)
        );
        assert_eq!(
            super::service_pump_interval(started, started + Duration::from_millis(499), 0),
            Duration::from_millis(16)
        );
        let idle = started + Duration::from_millis(500);
        assert_eq!(
            super::service_pump_interval(started, idle, 0),
            Duration::from_millis(100)
        );
        assert_eq!(
            super::service_pump_interval(started, idle, 1),
            Duration::from_millis(16)
        );
        assert_eq!(
            super::service_pump_interval(idle, idle, 0),
            Duration::from_millis(16)
        );
    }

    use super::{
        BaseIconCache, DirectoryFactsDemandV1, ENRICHMENT_SERVICE_EVENT_CAPACITY, ExplorerRoot,
        ExtensionUiPumpPortV1, SafeModeOfferV1, UiTokens, VisibleItemIconCache, VisualFixtureState,
        action_for_host_context_command, active_window_title, advance_item_overlay_epoch,
        captured_scrollbar_axis_to_logical, coalesce_directory_events, extension_ui_pump_due,
        file_view_global_command_action, file_view_item_command_action,
        file_view_navigation_target, folder_admission_for_entry, folder_size_result_is_current,
        is_command_prompt_address, is_passive_pointer_action, lua_bookmark_notice,
        lua_bookmark_request, physical_client_to_logical, prepare_shell_texture_pixels,
        remote_context_menu_command_dismisses, seed_active_visual_tab, should_cancel_inline_rename,
        should_end_address_edit, should_end_inline_rename, synchronize_theme, thumbnail_texture,
        window_title_for_history_entry,
    };

    #[test]
    fn lua_bookmark_request_rejects_non_filesystem_locations() {
        assert_eq!(
            lua_bookmark_request("return".into(), None),
            Err("status-lua-bookmark-need-folder")
        );
    }

    #[test]
    fn lua_bookmark_notices_cover_success_exception_and_timeout() {
        let en = explorer_i18n::Catalog::new(explorer_i18n::AppLocale::En);
        let strip = |value: String| {
            value
                .chars()
                .filter(|ch| !matches!(*ch, '\u{2066}' | '\u{2067}' | '\u{2068}' | '\u{2069}'))
                .collect::<String>()
        };
        assert_eq!(
            lua_bookmark_notice(en, explorer_automation::LuaBookmarkResult::Completed),
            "Lua bookmark completed."
        );
        assert_eq!(
            lua_bookmark_notice(en, explorer_automation::LuaBookmarkResult::TimedOut),
            "Lua bookmark timed out."
        );
        assert_eq!(
            strip(lua_bookmark_notice(
                en,
                explorer_automation::LuaBookmarkResult::Failed("expected failure".into())
            )),
            "Lua bookmark failed: expected failure"
        );
    }

    #[derive(Default)]
    struct RecordingDirectoryFactsRuntimeV1 {
        requests: Mutex<Vec<super::folder_size_column::FolderSizeRequestV1>>,
        cancels: Mutex<Vec<explorer_model::RequestContext>>,
    }

    impl super::folder_size_column::VisualColumnRuntimePortV1 for RecordingDirectoryFactsRuntimeV1 {
        fn config(&self) -> super::folder_size_column::VisualColumnConfigV1 {
            super::folder_size_column::VisualColumnConfigV1::default()
        }

        fn submit_folder_size_requests(
            &self,
            requests: Vec<super::folder_size_column::FolderSizeRequestV1>,
        ) {
            self.requests.lock().unwrap().extend(requests);
        }

        fn cancel_folder_size_context(&self, context: &explorer_model::RequestContext) {
            self.cancels.lock().unwrap().push(context.clone());
        }

        fn invalidate_directory_cache(&self, _: &std::path::Path) {}

        fn drain_folder_size_results(&self) -> Vec<super::folder_size_column::FolderSizeResultV1> {
            Vec::new()
        }

        fn render_cell(
            &self,
            _: explorer_extension_ui_api::CellRenderContextV1,
        ) -> explorer_extension_ui_api::CellRenderPlanV1 {
            explorer_extension_ui_api::CellRenderPlanV1::text_only(
                "",
                explorer_extension_ui_api::CellColorV1::rgba(0, 0, 0, 0),
            )
        }
    }

    #[derive(Default)]
    struct RecordingCodeLinesRuntimeV1 {
        visible_only: bool,
        unsupported_extension: Option<&'static str>,
        requests: Mutex<Vec<super::code_lines_column::CodeLinesRequestV1>>,
        cancels: Mutex<Vec<explorer_model::RequestContext>>,
        results: Mutex<Vec<super::code_lines_column::CodeLinesResultV1>>,
    }

    impl super::code_lines_column::CodeLinesRuntimePortV1 for RecordingCodeLinesRuntimeV1 {
        fn supports_entry(&self, entry: &explorer_model::FileEntry) -> bool {
            entry.is_container
                || !self.unsupported_extension.is_some_and(|unsupported| {
                    entry
                        .location
                        .path()
                        .and_then(|path| path.extension())
                        .is_some_and(|extension| extension.eq_ignore_ascii_case(unsupported))
                })
        }
        fn visible_entries_only(&self) -> bool {
            self.visible_only
        }
        fn config(&self) -> super::code_lines_column::CodeLinesColumnConfigV1 {
            super::code_lines_column::CodeLinesColumnConfigV1::default()
        }

        fn submit_code_lines_requests(
            &self,
            requests: Vec<super::code_lines_column::CodeLinesRequestV1>,
        ) {
            self.requests.lock().unwrap().extend(requests);
        }

        fn cancel_code_lines_context(&self, context: &explorer_model::RequestContext) {
            self.cancels.lock().unwrap().push(context.clone());
        }

        fn invalidate_directory_cache(&self, _: &std::path::Path) {}

        fn drain_code_lines_results(&self) -> Vec<super::code_lines_column::CodeLinesResultV1> {
            std::mem::take(&mut *self.results.lock().unwrap())
        }

        fn render_cell(
            &self,
            _: explorer_extension_ui_api::CellRenderContextV1,
        ) -> explorer_extension_ui_api::CellRenderPlanV1 {
            explorer_extension_ui_api::CellRenderPlanV1::text_only(
                "",
                explorer_extension_ui_api::CellColorV1::rgba(0, 0, 0, 0),
            )
        }
    }

    fn hide_details_column_if_visible(state: &mut AppViewState, column: explorer_model::ColumnId) {
        if state.details_column_visible(column.clone()) {
            state.toggle_details_column(column);
        }
    }

    #[test]
    fn deleting_items_skip_property_queries_and_resume_after_cancellation() {
        let directory_runtime = Arc::new(RecordingDirectoryFactsRuntimeV1::default());
        let code_runtime = Arc::new(RecordingCodeLinesRuntimeV1::default());
        let mut root = ExplorerRoot::default();
        seed_active_visual_tab(&mut root.state, "Deleting", true, false);
        root.attach_directory_facts_runtime(directory_runtime.clone());
        root.attach_code_lines_runtime(code_runtime.clone());
        if !root
            .state
            .details_column_visible(explorer_model::ColumnId::FileCount)
        {
            root.state
                .toggle_details_column(explorer_model::ColumnId::FileCount);
        }
        let entries = root
            .state
            .tabs()
            .active_tab()
            .visible_snapshot()
            .unwrap()
            .shared_entries();
        let command = root
            .state
            .begin_file_operation(explorer_model::FileOperationRequest {
                kind: explorer_model::FileOperationKind::PermanentDelete {
                    items: entries
                        .iter()
                        .map(|entry| explorer_model::ItemDescriptor {
                            id: entry.id.clone(),
                            location: entry.location.clone(),
                        })
                        .collect(),
                    confirmed: true,
                },
                flags: explorer_model::FileOperationFlags::default(),
            });
        root.submit_folder_size_requests();
        root.submit_code_lines_requests(&entries);
        assert!(directory_runtime.requests.lock().unwrap().is_empty());
        assert!(code_runtime.requests.lock().unwrap().is_empty());

        root.state
            .apply_service_event(explorer_model::ExplorerEvent::OperationFinished {
                context: command.context().unwrap().clone(),
                outcome: explorer_model::OperationTerminal::Cancelled,
            });
        root.submit_folder_size_requests();
        root.submit_code_lines_requests(&entries);
        assert!(!directory_runtime.requests.lock().unwrap().is_empty());
        assert!(!code_runtime.requests.lock().unwrap().is_empty());
    }

    #[test]
    fn directory_facts_requests_follow_visible_count_columns_and_deduplicate() {
        let runtime = Arc::new(RecordingDirectoryFactsRuntimeV1::default());
        let mut root = ExplorerRoot::default();
        seed_active_visual_tab(&mut root.state, "Counts", true, false);
        root.attach_directory_facts_runtime(runtime.clone());

        hide_details_column_if_visible(&mut root.state, explorer_model::ColumnId::FileCount);
        hide_details_column_if_visible(&mut root.state, explorer_model::ColumnId::FolderCount);
        root.submit_folder_size_requests();
        assert!(runtime.requests.lock().unwrap().is_empty());

        root.state
            .toggle_details_column(explorer_model::ColumnId::FileCount);
        root.submit_folder_size_requests();
        let first = runtime.requests.lock().unwrap().clone();
        assert_eq!(first.len(), 2);
        assert!(first.iter().all(|request| request.require_directory_facts));

        root.state
            .toggle_details_column(explorer_model::ColumnId::FolderCount);
        root.submit_folder_size_requests();
        assert_eq!(runtime.requests.lock().unwrap().len(), first.len());

        hide_details_column_if_visible(&mut root.state, explorer_model::ColumnId::FileCount);
        hide_details_column_if_visible(&mut root.state, explorer_model::ColumnId::FolderCount);
        root.folder_size_requested.clear();
        root.submit_folder_size_requests();
        assert_eq!(runtime.requests.lock().unwrap().len(), first.len());
    }

    /// A cached listing is shown before its location resolves. The renderer and the service pump
    /// must then agree on the location, or each switches it back and every tick repaints.
    #[test]
    fn late_location_resolution_does_not_repaint_forever() {
        let runtime = Arc::new(RecordingDirectoryFactsRuntimeV1::default());
        let mut root = ExplorerRoot::default();
        root.attach_directory_facts_runtime(runtime);
        root.state
            .toggle_details_column(explorer_model::ColumnId::FileCount);
        let context = seed_loading_visual_tab(&mut root, "Before");
        root.submit_folder_size_requests();
        assert!(root.folder_size_location.is_some());

        root.state
            .apply_service_event(explorer_model::ExplorerEvent::LocationResolved {
                context: context.clone(),
                metadata: explorer_model::LocationMetadata {
                    descriptor: explorer_model::LocationDescriptor::file_system(r"C:\Resolved"),
                    display_title: "Resolved".to_owned(),
                    can_go_up: true,
                    can_write: true,
                },
            });
        assert_eq!(
            root.state.tabs().active_tab().generation,
            context.generation
        );

        root.pump_visual_column_runtime();
        root.submit_folder_size_requests();
        for _ in 0..3 {
            assert!(!root.pump_visual_column_runtime());
            root.submit_folder_size_requests();
        }
    }

    /// Seeds the visual fixture as a listing that is still loading, so later batches append.
    fn seed_loading_visual_tab(
        root: &mut ExplorerRoot,
        title: &str,
    ) -> explorer_model::RequestContext {
        let command = root.state.begin_active_location_load().unwrap();
        let context = command.context().cloned().unwrap();
        root.state
            .apply_service_event(explorer_model::ExplorerEvent::LocationResolved {
                context: context.clone(),
                metadata: explorer_model::LocationMetadata {
                    descriptor: explorer_model::LocationDescriptor::file_system(
                        r"C:\VisualFixture",
                    ),
                    display_title: title.to_owned(),
                    can_go_up: true,
                    can_write: true,
                },
            });
        root.state
            .apply_service_event(explorer_model::ExplorerEvent::DirectoryBatch {
                context: context.clone(),
                entries: super::visual_entries(title),
            });
        context
    }

    fn append_visual_rows(
        root: &mut ExplorerRoot,
        context: &explorer_model::RequestContext,
        rows: &[(u8, &str, bool)],
    ) {
        let entries = rows
            .iter()
            .map(|(identity, name, is_container)| explorer_model::FileEntry {
                id: explorer_model::ShellItemId::from_provider_bytes([*identity]).unwrap(),
                location: explorer_model::LocationDescriptor::file_system(format!(
                    r"C:\VisualFixture\{name}"
                )),
                display_name: (*name).to_owned(),
                is_container: *is_container,
                metadata: explorer_model::FileEntryMetadata::default(),
            })
            .collect();
        root.state
            .apply_service_event(explorer_model::ExplorerEvent::DirectoryBatch {
                context: context.clone(),
                entries,
            });
    }

    fn requested_names<T>(requests: &[T], path: impl Fn(&T) -> std::path::PathBuf) -> Vec<String> {
        let mut names = requests
            .iter()
            .map(|request| {
                let path = path(request).to_string_lossy().into_owned();
                path.rsplit(['\\', '/']).next().unwrap().to_owned()
            })
            .collect::<Vec<_>>();
        names.sort();
        names
    }

    #[test]
    fn folder_size_walk_covers_appended_rows_once_and_rewalks_after_requests_drop() {
        let runtime = Arc::new(RecordingDirectoryFactsRuntimeV1::default());
        let mut root = ExplorerRoot::default();
        let context = seed_loading_visual_tab(&mut root, "Walk");
        root.attach_directory_facts_runtime(runtime.clone());
        if !root
            .state
            .details_column_visible(explorer_model::ColumnId::FileCount)
        {
            root.state
                .toggle_details_column(explorer_model::ColumnId::FileCount);
        }
        let path = |request: &super::folder_size_column::FolderSizeRequestV1| request.path.clone();
        root.submit_folder_size_requests();
        assert_eq!(
            requested_names(&runtime.requests.lock().unwrap(), path),
            ["Archive", "Walk folder"]
        );

        runtime.requests.lock().unwrap().clear();
        append_visual_rows(
            &mut root,
            &context,
            &[(9, "Later", true), (10, "later.txt", false)],
        );
        root.submit_folder_size_requests();
        root.submit_folder_size_requests();
        assert_eq!(
            requested_names(&runtime.requests.lock().unwrap(), path),
            ["Later"]
        );

        // A retry or cancel drops a request; the next walk starts over and finds it again.
        runtime.requests.lock().unwrap().clear();
        root.folder_size_requested
            .retain(|(_, _, item_id, _)| item_id.provider_bytes() != [4]);
        root.submit_folder_size_requests();
        assert_eq!(
            requested_names(&runtime.requests.lock().unwrap(), path),
            ["Archive"]
        );

        // Renaming a walked row is a rewrite, so the walk restarts and requests it again.
        runtime.requests.lock().unwrap().clear();
        root.folder_size_requested.clear();
        root.submit_folder_size_requests();
        runtime.requests.lock().unwrap().clear();
        root.folder_size_requested
            .retain(|(_, _, item_id, _)| item_id.provider_bytes() != [1]);
        let requested_before = root.folder_size_requested.len();
        append_visual_rows(&mut root, &context, &[(1, "Walk folder renamed", true)]);
        root.folder_size_requested.insert((
            root.state.tabs().active_tab().id,
            root.state.tabs().active_tab().generation,
            explorer_model::ShellItemId::from_provider_bytes([200]).unwrap(),
            true,
        ));
        assert_eq!(root.folder_size_requested.len(), requested_before + 1);
        root.submit_folder_size_requests();
        assert_eq!(
            requested_names(&runtime.requests.lock().unwrap(), path),
            ["Walk folder renamed"]
        );
    }

    #[test]
    fn code_lines_walk_covers_appended_files_once_and_skips_a_hidden_column() {
        let runtime = Arc::new(RecordingCodeLinesRuntimeV1::default());
        let mut root = ExplorerRoot::default();
        let context = seed_loading_visual_tab(&mut root, "Lines");
        root.attach_code_lines_runtime(runtime.clone());
        let column = super::code_lines_column::CodeLinesColumnConfigV1::default()
            .descriptor
            .id;
        let path = |request: &super::code_lines_column::CodeLinesRequestV1| request.path.clone();
        let entries = root
            .state
            .tabs()
            .active_tab()
            .visible_snapshot()
            .unwrap()
            .shared_entries();
        root.submit_code_lines_requests(&entries);
        // Folders wait for directory facts under the default admission policy.
        assert_eq!(
            requested_names(&runtime.requests.lock().unwrap(), path),
            ["Lines notes.txt", "專案摘要.docx"]
        );

        runtime.requests.lock().unwrap().clear();
        append_visual_rows(
            &mut root,
            &context,
            &[(9, "later.rs", false), (10, "Later", true)],
        );
        root.submit_code_lines_requests(&entries);
        root.submit_code_lines_requests(&entries);
        assert_eq!(
            requested_names(&runtime.requests.lock().unwrap(), path),
            ["later.rs"]
        );

        // A refresh clears values and requests; every row is requested again.
        runtime.requests.lock().unwrap().clear();
        root.invalidate_background_columns_for_user_refresh();
        root.submit_code_lines_requests(&entries);
        assert_eq!(runtime.requests.lock().unwrap().len(), 3);

        // Hidden and not sorted by: nothing is computed until the column is shown again.
        runtime.requests.lock().unwrap().clear();
        root.invalidate_background_columns_for_user_refresh();
        hide_details_column_if_visible(&mut root.state, column.clone());
        root.submit_code_lines_requests(&entries);
        assert!(runtime.requests.lock().unwrap().is_empty());
        root.state.toggle_details_column(column);
        root.submit_code_lines_requests(&entries);
        assert_eq!(runtime.requests.lock().unwrap().len(), 3);
    }

    #[test]
    fn code_lines_hydration_does_not_pin_the_listing() {
        let runtime = Arc::new(RecordingCodeLinesRuntimeV1::default());
        let mut root = ExplorerRoot::default();
        seed_active_visual_tab(&mut root.state, "Pin", true, false);
        root.attach_code_lines_runtime(runtime);
        let tab = root.state.tabs().active_tab();
        let context = explorer_model::RequestContext::new(tab.id, tab.generation);
        let owners = |root: &ExplorerRoot| {
            Arc::strong_count(
                &root
                    .state
                    .tabs()
                    .active_tab()
                    .visible_snapshot()
                    .unwrap()
                    .shared_entries(),
            )
        };
        let before = owners(&root);
        root.begin_code_lines_contexts(context);
        // Another owner would make every incoming batch copy all rows.
        assert_eq!(owners(&root), before);
    }

    fn insert_completed_folder_aggregates(root: &mut ExplorerRoot) {
        let tab = root.state.tabs().active_tab();
        let context = explorer_model::RequestContext::new(tab.id, tab.generation);
        let entries = tab
            .visible_snapshot()
            .expect("seeded directory")
            .entries()
            .iter()
            .filter(|entry| entry.is_container)
            .cloned()
            .collect::<Vec<_>>();
        let visuals = root
            .folder_size_visuals
            .as_mut()
            .expect("directory facts visuals");
        visuals.begin_context(&context);
        for (index, entry) in entries.into_iter().enumerate() {
            visuals.insert_result(super::folder_size_column::FolderSizeResultV1 {
                context: context.clone(),
                item_id: entry.id,
                exact_bytes: Some(100 * (index as u64 + 1)),
                directory_facts: Some(super::folder_size_column::DirectoryFactsV1 {
                    mft_generation: 1,
                    file_count: index as u64 + 1,
                    folder_count: 1,
                }),
                partial: false,
                error: None,
            });
        }
    }

    #[test]
    fn watcher_refresh_keeps_folder_aggregates_and_does_not_resubmit() {
        let runtime = Arc::new(RecordingDirectoryFactsRuntimeV1::default());
        let mut root = ExplorerRoot::default();
        seed_active_visual_tab(&mut root.state, "Profile", true, false);
        root.attach_directory_facts_runtime(runtime.clone());
        root.submit_folder_size_requests();
        insert_completed_folder_aggregates(&mut root);
        let first = runtime.requests.lock().unwrap().len();
        assert!(first > 0);

        let tab = root.state.tabs().active_tab();
        let event = explorer_model::ExplorerEvent::DirectoryChanged {
            tab_id: tab.id,
            generation: tab.generation,
            changes: vec![explorer_model::DirectoryDelta::Overflow],
        };
        assert!(
            root.state
                .watcher_recovery_command(&event)
                .is_some_and(|command| matches!(
                    command,
                    explorer_model::ExplorerCommand::Refresh { .. }
                ))
        );

        root.submit_folder_size_requests();
        assert!(
            runtime.cancels.lock().unwrap().is_empty(),
            "in-flight profile walks must survive a watcher generation bump"
        );
        assert_eq!(runtime.requests.lock().unwrap().len(), first);
        let visuals = root.folder_size_visuals.as_ref().unwrap();
        let containers = root
            .state
            .tabs()
            .active_tab()
            .visible_snapshot()
            .unwrap()
            .entries()
            .iter()
            .filter(|entry| entry.is_container)
            .count();
        assert_eq!(visuals.values.len(), containers);
        assert!(
            visuals
                .values
                .values()
                .all(|value| value.exact_bytes.is_some())
        );
    }

    #[test]
    fn user_refresh_clears_folder_aggregates_and_resubmits() {
        let runtime = Arc::new(RecordingDirectoryFactsRuntimeV1::default());
        let mut root = ExplorerRoot::default();
        seed_active_visual_tab(&mut root.state, "Profile", true, false);
        root.attach_directory_facts_runtime(runtime.clone());
        root.submit_folder_size_requests();
        insert_completed_folder_aggregates(&mut root);

        root.invalidate_background_columns_for_user_refresh();
        assert!(
            root.state
                .begin_refresh_navigation()
                .is_some_and(|command| matches!(
                    command,
                    explorer_model::ExplorerCommand::Refresh { .. }
                ))
        );
        root.submit_folder_size_requests();

        assert_eq!(runtime.cancels.lock().unwrap().len(), 1);
        assert!(runtime.requests.lock().unwrap().len() > 2);
        assert!(
            root.folder_size_visuals
                .as_ref()
                .is_some_and(|visuals| visuals.values.is_empty())
        );
    }

    fn open_seeded_directory(state: &mut AppViewState, title: &str, path: &str, id_base: u8) {
        let location = explorer_model::LocationDescriptor::file_system(path);
        let Some(command) = state.begin_active_navigation(location.clone(), false) else {
            return;
        };
        let Some(context) = command.context().cloned() else {
            return;
        };
        let _ = state.apply_service_event(explorer_model::ExplorerEvent::LocationResolved {
            context: context.clone(),
            metadata: explorer_model::LocationMetadata {
                descriptor: location,
                display_title: title.to_owned(),
                can_go_up: true,
                can_write: true,
            },
        });
        let entries = super::visual_entries(title)
            .into_iter()
            .enumerate()
            .filter_map(|(index, mut entry)| {
                let identity = id_base.saturating_add(u8::try_from(index).ok()?);
                entry.id = explorer_model::ShellItemId::from_provider_bytes([identity])?;
                Some(entry)
            })
            .collect();
        let _ = state.apply_service_event(explorer_model::ExplorerEvent::DirectoryBatch {
            context: context.clone(),
            entries,
        });
        let _ =
            state.apply_service_event(explorer_model::ExplorerEvent::DirectoryFinished { context });
    }

    #[test]
    fn returning_to_a_folder_reuses_cached_extension_column_values() {
        let runtime = Arc::new(RecordingDirectoryFactsRuntimeV1::default());
        let mut root = ExplorerRoot::default();
        seed_active_visual_tab(&mut root.state, "Home", true, false);
        root.attach_directory_facts_runtime(runtime.clone());
        root.submit_folder_size_requests();
        insert_completed_folder_aggregates(&mut root);
        let home_values = root.folder_size_visuals.as_ref().unwrap().values.clone();
        let first = runtime.requests.lock().unwrap().len();
        assert!(!home_values.is_empty());

        open_seeded_directory(&mut root.state, "Other", r"C:\Temp", 20);
        root.submit_folder_size_requests();
        assert_eq!(runtime.cancels.lock().unwrap().len(), 1);
        assert!(
            root.folder_size_visuals
                .as_ref()
                .is_some_and(|visuals| !home_values
                    .iter()
                    .any(|(id, value)| visuals.values.get(id) == Some(value))),
            "the other folder must not keep the previous directory's aggregates"
        );
        let after_other = runtime.requests.lock().unwrap().len();
        assert!(after_other >= first);

        open_seeded_directory(&mut root.state, "Home", r"C:\VisualFixture", 1);
        root.submit_folder_size_requests();
        let visuals = root.folder_size_visuals.as_ref().unwrap();
        for (id, value) in &home_values {
            assert_eq!(visuals.values.get(id), Some(value));
        }
        assert_eq!(
            runtime.requests.lock().unwrap().len(),
            after_other,
            "returning to a cached folder must not remeasure extension columns"
        );
    }

    #[test]
    fn restored_visible_count_column_starts_current_folder_requests() {
        let runtime = Arc::new(RecordingDirectoryFactsRuntimeV1::default());
        let mut root = ExplorerRoot::default();
        seed_active_visual_tab(&mut root.state, "Restored Counts", true, false);
        root.attach_directory_facts_runtime(runtime.clone());

        root.submit_folder_size_requests();

        let requests = runtime.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert!(
            requests
                .iter()
                .all(|request| request.require_directory_facts)
        );
    }

    #[test]
    fn code_lines_unsupported_media_never_enters_request_queue() {
        let runtime = Arc::new(RecordingCodeLinesRuntimeV1 {
            visible_only: true,
            unsupported_extension: Some("mp4"),
            ..Default::default()
        });
        let mut root = ExplorerRoot::default();
        seed_active_visual_tab(&mut root.state, "Media", true, false);
        let mut files = root
            .state
            .tabs()
            .active_tab()
            .visible_snapshot()
            .unwrap()
            .entries()
            .iter()
            .filter(|entry| !entry.is_container)
            .cloned()
            .collect::<Vec<_>>();
        files[0].location = explorer_model::LocationDescriptor::file_system(r"C:\media\movie.MP4");
        files[1].location = explorer_model::LocationDescriptor::file_system(r"C:\media\main.rs");
        root.attach_code_lines_runtime(runtime.clone());
        root.submit_code_lines_requests(&files);
        root.submit_code_lines_requests(&files);
        let requests = runtime.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].path, files[1].location.path().unwrap());
        assert!(
            !root
                .code_lines_requested
                .iter()
                .any(|(_, _, _, id)| id == &files[0].id)
        );
    }

    #[test]
    fn viewport_only_column_queries_new_visible_files_once() {
        let runtime = Arc::new(RecordingCodeLinesRuntimeV1 {
            visible_only: true,
            ..Default::default()
        });
        let mut root = ExplorerRoot::default();
        seed_active_visual_tab(&mut root.state, "Viewport", true, false);
        let files = root
            .state
            .tabs()
            .active_tab()
            .visible_snapshot()
            .unwrap()
            .entries()
            .iter()
            .filter(|entry| !entry.is_container)
            .cloned()
            .collect::<Vec<_>>();
        assert_eq!(files.len(), 2);
        root.attach_code_lines_runtime(runtime.clone());
        root.submit_code_lines_requests(&files[..1]);
        root.submit_code_lines_requests(&files[..1]);
        assert_eq!(runtime.requests.lock().unwrap().len(), 1);
        assert_eq!(runtime.requests.lock().unwrap()[0].item_id, files[0].id);
        root.submit_code_lines_requests(&files[1..]);
        let requests = runtime.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[1].item_id, files[1].id);
    }

    #[test]
    fn code_lines_pump_updates_values_and_handles_removal_without_idle_redraw() {
        let runtime = Arc::new(RecordingCodeLinesRuntimeV1::default());
        let mut root = ExplorerRoot::default();
        seed_active_visual_tab(&mut root.state, "Pump", true, false);
        root.attach_code_lines_runtime(runtime.clone());
        root.pump_code_lines_runtime();
        let tab = root.state.tabs().active_tab();
        let context = explorer_model::RequestContext::new(tab.id, tab.generation);
        let id = tab.visible_snapshot().unwrap().entries()[0].id.clone();
        runtime
            .results
            .lock()
            .unwrap()
            .push(super::code_lines_column::CodeLinesResultV1 {
                context: context.clone(),
                item_id: id.clone(),
                error: None,
                value: Some(super::code_lines_column::CodeLinesValueV1 {
                    language: "Rust".into(),
                    code: 20,
                    comments: 3,
                    blanks: 2,
                    total: 25,
                }),
            });
        assert!(root.pump_code_lines_runtime());
        assert_eq!(root.code_lines_visuals[0].values[&id].code, 20);
        assert!(!root.pump_code_lines_runtime());
        runtime
            .results
            .lock()
            .unwrap()
            .push(super::code_lines_column::CodeLinesResultV1 {
                context,
                item_id: id.clone(),
                value: None,
                error: None,
            });
        assert!(root.pump_code_lines_runtime());
        assert!(!root.code_lines_visuals[0].values.contains_key(&id));
        assert!(!root.pump_code_lines_runtime());
        assert!(
            !root.code_lines_visuals[0].values.contains_key(&id),
            "idle hydration must not restore a removed result"
        );
    }

    #[test]
    fn hidden_file_count_blocks_folder_code_lines_without_starting_count_queries() {
        let facts = Arc::new(RecordingDirectoryFactsRuntimeV1::default());
        let code_lines = Arc::new(RecordingCodeLinesRuntimeV1::default());
        let mut root = ExplorerRoot::default();
        seed_active_visual_tab(&mut root.state, "Hidden Count", true, false);
        hide_details_column_if_visible(&mut root.state, explorer_model::ColumnId::FileCount);
        hide_details_column_if_visible(&mut root.state, explorer_model::ColumnId::FolderCount);
        root.attach_directory_facts_runtime(facts.clone());
        root.attach_code_lines_runtime(code_lines.clone());

        root.submit_folder_size_requests();
        root.submit_code_lines_requests(&[]);

        assert!(facts.requests.lock().unwrap().is_empty());
        let requests = code_lines.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        let containers = root
            .state
            .tabs()
            .active_tab()
            .visible_snapshot()
            .unwrap()
            .entries()
            .iter()
            .filter(|entry| entry.is_container)
            .map(|entry| entry.id.clone())
            .collect::<HashSet<_>>();
        assert!(
            requests
                .iter()
                .all(|request| !containers.contains(&request.item_id))
        );
        assert!(root.code_lines_visuals[0].admissions.values().all(|state| {
            *state == super::code_lines_column::FolderAdmissionStateV1::Unavailable
        }));
    }

    #[test]
    fn folder_admission_never_dispatches_without_exact_in_limit_facts() {
        let policy = super::code_lines_column::FolderAdmissionPolicyV1 {
            max_file_count: Some(999),
            max_folder_count: None,
        };
        assert_eq!(
            folder_admission_for_entry(
                true,
                policy,
                None,
                true,
                DirectoryFactsDemandV1 {
                    file_count: true,
                    folder_count: false
                },
            ),
            Err(super::code_lines_column::FolderAdmissionStateV1::Pending)
        );
        assert!(
            folder_admission_for_entry(
                false,
                policy,
                None,
                false,
                DirectoryFactsDemandV1::default(),
            )
            .is_ok()
        );
        let value = |file_count| super::folder_size_column::FolderSizeValueV1 {
            exact_bytes: Some(0),
            directory_facts: Some(super::folder_size_column::DirectoryFactsV1 {
                mft_generation: 8,
                file_count,
                folder_count: 0,
            }),
            partial: false,
            error: None,
            retry_after: None,
        };
        assert!(
            folder_admission_for_entry(
                true,
                policy,
                Some(&value(999)),
                true,
                DirectoryFactsDemandV1 {
                    file_count: true,
                    folder_count: false
                },
            )
            .is_ok()
        );
        assert_eq!(
            folder_admission_for_entry(
                true,
                policy,
                Some(&value(1_000)),
                true,
                DirectoryFactsDemandV1 {
                    file_count: true,
                    folder_count: false
                }
            ),
            Err(super::code_lines_column::FolderAdmissionStateV1::OverLimit)
        );
        let unavailable = super::folder_size_column::FolderSizeValueV1 {
            exact_bytes: None,
            directory_facts: None,
            partial: false,
            error: Some("MFT unavailable".to_owned()),
            retry_after: None,
        };
        assert_eq!(
            folder_admission_for_entry(
                true,
                policy,
                Some(&unavailable),
                true,
                DirectoryFactsDemandV1 {
                    file_count: true,
                    folder_count: false
                }
            ),
            Err(super::code_lines_column::FolderAdmissionStateV1::Unavailable)
        );

        let partial = super::folder_size_column::FolderSizeValueV1 {
            exact_bytes: Some(12),
            directory_facts: None,
            partial: true,
            error: None,
            retry_after: None,
        };
        assert_eq!(
            folder_admission_for_entry(
                true,
                policy,
                Some(&partial),
                true,
                DirectoryFactsDemandV1 {
                    file_count: true,
                    folder_count: false
                }
            ),
            Err(super::code_lines_column::FolderAdmissionStateV1::Unavailable)
        );
        assert_eq!(
            folder_admission_for_entry(
                true,
                policy,
                None,
                false,
                DirectoryFactsDemandV1 {
                    file_count: true,
                    folder_count: false
                }
            ),
            Err(super::code_lines_column::FolderAdmissionStateV1::Unavailable)
        );

        let both = super::code_lines_column::FolderAdmissionPolicyV1 {
            max_file_count: Some(999),
            max_folder_count: Some(3),
        };
        let value_with_counts =
            |file_count, folder_count| super::folder_size_column::FolderSizeValueV1 {
                exact_bytes: Some(0),
                directory_facts: Some(super::folder_size_column::DirectoryFactsV1 {
                    mft_generation: 9,
                    file_count,
                    folder_count,
                }),
                partial: false,
                error: None,
                retry_after: None,
            };
        assert!(
            folder_admission_for_entry(
                true,
                both,
                Some(&value_with_counts(999, 3)),
                true,
                DirectoryFactsDemandV1 {
                    file_count: true,
                    folder_count: true
                }
            )
            .is_ok()
        );
        assert_eq!(
            folder_admission_for_entry(
                true,
                both,
                Some(&value_with_counts(998, 4)),
                true,
                DirectoryFactsDemandV1 {
                    file_count: true,
                    folder_count: true
                }
            ),
            Err(super::code_lines_column::FolderAdmissionStateV1::OverLimit)
        );

        let unlimited = super::code_lines_column::FolderAdmissionPolicyV1::default();
        assert!(
            folder_admission_for_entry(
                true,
                unlimited,
                None,
                false,
                DirectoryFactsDemandV1::default()
            )
            .is_ok()
        );
    }

    #[test]
    fn hidden_count_columns_disable_limited_folder_admission_even_with_cached_facts() {
        let policy = super::code_lines_column::FolderAdmissionPolicyV1 {
            max_file_count: Some(999),
            max_folder_count: None,
        };
        let cached = super::folder_size_column::FolderSizeValueV1 {
            exact_bytes: Some(0),
            directory_facts: Some(super::folder_size_column::DirectoryFactsV1 {
                mft_generation: 12,
                file_count: 1,
                folder_count: 0,
            }),
            partial: false,
            error: None,
            retry_after: None,
        };

        assert_eq!(
            folder_admission_for_entry(
                true,
                policy,
                Some(&cached),
                true,
                DirectoryFactsDemandV1::default(),
            ),
            Err(super::code_lines_column::FolderAdmissionStateV1::Unavailable)
        );
    }

    #[test]
    fn each_declared_limit_requires_its_corresponding_visible_count_column() {
        let both = super::code_lines_column::FolderAdmissionPolicyV1 {
            max_file_count: Some(999),
            max_folder_count: Some(9),
        };
        assert!(!DirectoryFactsDemandV1::default().any());
        assert!(
            !DirectoryFactsDemandV1 {
                file_count: true,
                folder_count: false
            }
            .enables(both)
        );
        assert!(
            !DirectoryFactsDemandV1 {
                file_count: false,
                folder_count: true
            }
            .enables(both)
        );
        assert!(
            DirectoryFactsDemandV1 {
                file_count: true,
                folder_count: true
            }
            .enables(both)
        );
    }

    #[test]
    fn address_bar_recognizes_only_the_bare_cmd_command() {
        for input in ["cmd", " CMD ", "CmD"] {
            assert!(is_command_prompt_address(input));
        }
        for input in ["cmd.exe", "cmd /c dir", "C:\\cmd", "command"] {
            assert!(!is_command_prompt_address(input));
        }
    }

    struct SequenceExtensionPumpV1 {
        due: std::collections::VecDeque<bool>,
    }

    impl ExtensionUiPumpPortV1 for SequenceExtensionPumpV1 {
        fn poll_due(&mut self, _: Instant) -> bool {
            self.due.pop_front().unwrap_or(false)
        }
    }

    #[test]
    fn size_map_view_or_tab_switch_clears_requests_and_rejects_the_previous_session() {
        use crate::actions::ExplorerAction;

        let mut root = ExplorerRoot::new(UiTokens::default());
        let (tab_id, generation) = {
            let tab = root.state.tabs().active_tab();
            (tab.id, tab.generation)
        };
        let prior = explorer_model::RequestContext::new(tab_id, generation);
        let resumed = explorer_model::RequestContext::new(tab_id, generation);
        let item_id =
            explorer_model::ShellItemId::from_provider_bytes([0x51]).expect("fixture identity");
        root.size_map_visual_context = Some(prior.clone());
        root.size_map_visuals = Some(super::size_map_view::SizeMapVisualsV1 {
            values: std::collections::HashMap::from([(
                item_id.clone(),
                super::size_map_view::SizeMapMeasuredValueV1 {
                    exact_bytes: Some(1),
                    partial: false,
                    error: None,
                },
            )]),
            tree_nodes: std::collections::HashMap::new(),
        });
        root.size_map_requested
            .insert((tab_id, generation, item_id.clone()));

        root.invalidate_size_map_after_action(&ExplorerAction::SetViewMode(
            explorer_model::ViewMode::Details,
        ));
        assert!(root.size_map_visual_context.is_none());
        assert!(root.size_map_requested.is_empty());
        assert!(
            root.size_map_visuals
                .as_ref()
                .expect("Size Map visuals")
                .values
                .is_empty()
        );

        root.size_map_visual_context = Some(prior.clone());
        root.size_map_requested
            .insert((tab_id, generation, item_id.clone()));
        root.invalidate_size_map_after_action(&ExplorerAction::ActivateTab { tab_id });
        assert!(root.size_map_visual_context.is_none());
        assert!(root.size_map_requested.is_empty());

        let result = super::size_map_view::SizeMapMeasureResultV1 {
            context: prior,
            item_id,
            exact_bytes: Some(1),
            partial: false,
            error: None,
            tree_nodes: Vec::new(),
        };
        assert_ne!(result.context, resumed);
        assert!(!ExplorerRoot::size_map_result_is_current(&result, &resumed));
    }

    #[test]
    fn code_lines_context_is_cleared_before_the_next_render_snapshot() {
        let mut root = ExplorerRoot::new(UiTokens::default());
        let tab = root.state.tabs().active_tab();
        let previous = explorer_model::RequestContext::new(tab.id, tab.generation);
        let current = explorer_model::RequestContext::new(
            tab.id,
            explorer_model::Generation::new(tab.generation.value().saturating_add(1)),
        );
        let item =
            explorer_model::ShellItemId::from_provider_bytes([0x63]).expect("fixture identity");
        root.code_lines_location = tab.history.current().map(|entry| entry.location.clone());
        let mut code_lines = super::code_lines_column::CodeLinesColumnVisuals::new(
            super::code_lines_column::CodeLinesColumnConfigV1::default(),
        );
        code_lines.context = Some(previous.clone());
        code_lines.values = std::collections::HashMap::from([(
            item.clone(),
            super::code_lines_column::CodeLinesValueV1 {
                language: "Rust".to_owned(),
                code: 12,
                comments: 1,
                blanks: 1,
                total: 14,
            },
        )]);
        code_lines.errors =
            std::collections::HashMap::from([(item.clone(), "old error".to_owned())]);
        root.code_lines_visuals = vec![code_lines];
        let column_id = root.code_lines_visuals[0].config.descriptor.id.clone();
        root.code_lines_requested.insert((
            column_id.clone(),
            previous.tab_id,
            previous.generation,
            item.clone(),
        ));

        assert!(root.begin_code_lines_contexts(current.clone()));
        let visuals = &root.code_lines_visuals[0];
        assert_eq!(visuals.context.as_ref(), Some(&current));
        assert_eq!(visuals.values.get(&item).map(|value| value.code), Some(12));
        assert_eq!(
            root.code_lines_requested.iter().next(),
            Some(&(column_id, current.tab_id, current.generation, item.clone()))
        );

        let other = explorer_model::LocationDescriptor::file_system(r"C:\other");
        root.code_lines_visuals[0].activate_location(Some(&other));
        assert!(root.code_lines_visuals[0].values.is_empty());
        assert!(root.code_lines_visuals[0].errors.is_empty());
        let home = root
            .state
            .tabs()
            .active_tab()
            .history
            .current()
            .map(|entry| entry.location.clone())
            .expect("seeded location");
        root.code_lines_visuals[0].activate_location(Some(&home));
        assert_eq!(
            root.code_lines_visuals[0]
                .values
                .get(&item)
                .map(|value| value.code),
            Some(12)
        );
    }

    #[test]
    fn extension_pump_requests_one_notification_only_on_its_due_tick() {
        let mut pump: Box<dyn ExtensionUiPumpPortV1> = Box::new(SequenceExtensionPumpV1 {
            due: std::collections::VecDeque::from([false, false, true, false]),
        });
        let now = Instant::now();
        let decisions = (0..4)
            .map(|_| extension_ui_pump_due(Some(&mut pump), now))
            .collect::<Vec<_>>();
        assert_eq!(decisions, vec![false, false, true, false]);
    }

    #[test]
    fn folder_size_result_rejects_a_superseded_ui_generation() {
        let tab = explorer_model::TabId::new();
        let current = explorer_model::RequestContext::new(tab, explorer_model::Generation::new(2));
        let item_id = explorer_model::ShellItemId::from_provider_bytes(1_u64.to_le_bytes())
            .expect("stable item ID");
        let result = super::folder_size_column::FolderSizeResultV1 {
            context: explorer_model::RequestContext::new(
                current.tab_id,
                explorer_model::Generation::new(1),
            ),
            item_id,
            exact_bytes: Some(42),
            directory_facts: None,
            partial: false,
            error: None,
        };
        assert!(!folder_size_result_is_current(&result, &current));
        let current_result = super::folder_size_column::FolderSizeResultV1 {
            context: current.clone(),
            ..result.clone()
        };
        assert!(folder_size_result_is_current(&current_result, &current));

        let mut visuals = super::folder_size_column::FolderSizeColumnVisuals::new(
            super::folder_size_column::VisualColumnConfigV1::default(),
        );
        visuals.context = Some(result.context.clone());
        visuals.values.insert(
            result.item_id.clone(),
            super::folder_size_column::FolderSizeValueV1 {
                exact_bytes: Some(42),
                directory_facts: None,
                partial: false,
                error: None,
                retry_after: None,
            },
        );
        assert!(visuals.begin_context(&current));
        assert_eq!(
            visuals.value_for(&result.item_id),
            Some(42),
            "same-tab generation bumps keep measured aggregates so watcher refresh does not flash"
        );
        assert!(!visuals.begin_context(&current));
    }

    #[test]
    fn host_context_command_routes_to_existing_explorer_actions() {
        use explorer_model::ContextMenuHostCommand as Command;
        assert_eq!(
            action_for_host_context_command(Command::Open),
            ExplorerAction::OpenFocused
        );
        assert_eq!(
            action_for_host_context_command(Command::Cut),
            ExplorerAction::CutSelected
        );
        assert_eq!(
            action_for_host_context_command(Command::Copy),
            ExplorerAction::CopySelected
        );
        assert_eq!(
            action_for_host_context_command(Command::Paste),
            ExplorerAction::Paste
        );
        assert_eq!(
            action_for_host_context_command(Command::CopyPath),
            ExplorerAction::CopySelectedPaths
        );
        assert_eq!(
            action_for_host_context_command(Command::CreateShortcut),
            ExplorerAction::CreateShortcutSelected
        );
        assert_eq!(
            action_for_host_context_command(Command::CreateFolder),
            ExplorerAction::CreateFolder
        );
        assert_eq!(
            action_for_host_context_command(Command::Delete),
            ExplorerAction::RecycleDeleteSelected
        );
        assert_eq!(
            action_for_host_context_command(Command::Rename),
            ExplorerAction::BeginRenameFocused
        );
        assert_eq!(
            action_for_host_context_command(Command::Share),
            ExplorerAction::ShareSelected
        );
        assert_eq!(
            action_for_host_context_command(Command::PinToStart),
            ExplorerAction::PinSelectedToStart
        );
        assert_eq!(
            action_for_host_context_command(Command::ToggleQuickAccess),
            ExplorerAction::AddSelectedToFavorites
        );
        assert_eq!(
            action_for_host_context_command(Command::AddBookmark),
            ExplorerAction::AddSelectedToBookmarks
        );
        assert_eq!(
            action_for_host_context_command(Command::Properties),
            ExplorerAction::ShowPropertiesSelected
        );
    }

    #[test]
    fn remote_context_menu_ignores_pointer_updates_and_dismisses_for_commands() {
        assert!(!remote_context_menu_command_dismisses(
            &ExplorerAction::UpdateFileDrag {
                x: 12.0,
                y: 24.0,
                hovered_item: None
            }
        ));
        assert!(!remote_context_menu_command_dismisses(
            &ExplorerAction::ClearExternalDrag
        ));
        for action in [
            ExplorerAction::OpenFocused,
            ExplorerAction::OpenItem {
                row_index: 2,
                new_tab: true,
            },
            ExplorerAction::DownloadSelectedToDownloads,
            ExplorerAction::CutSelected,
            ExplorerAction::CopySelected,
            ExplorerAction::BeginRenameFocused,
            ExplorerAction::RecycleDeleteSelected,
            ExplorerAction::CreateFolder,
            ExplorerAction::CreateRemoteSymlink,
            ExplorerAction::CreateRemoteSymlinkToFolder { row_index: 2 },
            ExplorerAction::ShowRemoteBackgroundProperties,
            ExplorerAction::Paste,
            ExplorerAction::CopySelectedPaths,
            ExplorerAction::AddSelectedToBookmarks,
            ExplorerAction::ShowPropertiesSelected,
            ExplorerAction::RestoreSelected,
            ExplorerAction::RequestPermanentDelete,
            ExplorerAction::EmptyRecycleBin,
        ] {
            assert!(remote_context_menu_command_dismisses(&action));
        }
    }

    #[test]
    fn direct_remote_folder_shortcut_dispatches_without_an_editor_session() {
        let mut root = ExplorerRoot::new(UiTokens::default());
        let parent = explorer_model::LocationDescriptor::Virtual(
            explorer_model::VirtualLocationDescriptor {
                provider_id: "sftp".to_owned(),
                public_authority: Some("fixture".to_owned()),
                container_identity: [7; 16],
                container_generation: 1,
                entry_id: Some(1),
                provider_entry_key: None,
                components: vec!["home".to_owned(), "fixture".to_owned()],
            },
        );
        let command = root
            .state
            .begin_active_navigation(parent.clone(), false)
            .expect("remote navigation");
        let context = command.context().expect("context").clone();
        assert_eq!(
            root.state
                .apply_service_event(explorer_model::ExplorerEvent::LocationResolved {
                    context: context.clone(),
                    metadata: explorer_model::LocationMetadata {
                        descriptor: parent.clone(),
                        display_title: "fixture".to_owned(),
                        can_go_up: true,
                        can_write: true,
                    },
                }),
            explorer_model::WindowEventOutcome::Applied
        );
        let mut child = match &parent {
            explorer_model::LocationDescriptor::Virtual(location) => location.clone(),
            _ => unreachable!(),
        };
        child.components.push("photos".to_owned());
        child.entry_id = Some(2);
        let entry = explorer_model::FileEntry {
            id: explorer_model::ShellItemId::from_provider_bytes([2]).expect("item id"),
            display_name: "photos".to_owned(),
            location: explorer_model::LocationDescriptor::Virtual(child),
            is_container: true,
            metadata: explorer_model::FileEntryMetadata::default(),
        };
        let _ = root
            .state
            .apply_service_event(explorer_model::ExplorerEvent::DirectoryBatch {
                context: context.clone(),
                entries: vec![entry],
            });
        let _ = root
            .state
            .apply_service_event(explorer_model::ExplorerEvent::DirectoryFinished { context });

        let (sender, receiver) = std::sync::mpsc::channel();
        root.attach_remote_runtime_executors(
            Arc::new(move |parent, name, target, _| {
                sender.send((parent.clone(), name.clone(), target)).unwrap();
                let mut location = match parent {
                    explorer_model::LocationDescriptor::Virtual(location) => location,
                    _ => return Err("unexpected provider".to_owned()),
                };
                location.components.push(name.clone());
                location.entry_id = None;
                Ok(explorer_model::FileEntry {
                    id: explorer_model::ShellItemId::from_provider_bytes([3]).unwrap(),
                    display_name: name,
                    location: explorer_model::LocationDescriptor::Virtual(location),
                    is_container: false,
                    metadata: explorer_model::FileEntryMetadata::default(),
                })
            }),
            Arc::new(|_, _| Err("unused metadata executor".to_owned())),
        );

        assert!(root.create_remote_symlink_to_folder(0));
        assert_eq!(
            receiver.recv_timeout(Duration::from_secs(2)).unwrap(),
            (parent, "photos - 捷徑".to_owned(), "photos".to_owned())
        );
        assert_eq!(
            root.remote_runtime
                .as_ref()
                .and_then(|runtime| runtime.active_symlink.as_ref())
                .map(|active| active.session_id),
            Some(0)
        );
    }

    #[test]
    fn qos_presentation_boundary_accepts_current_generation_and_rejects_superseded_results() {
        let mut root = ExplorerRoot::new(UiTokens::default());
        let command = root
            .state
            .begin_active_location_load()
            .expect("directory load context");
        let current = command.context().expect("directory context").clone();
        let stale = explorer_model::RequestContext::new(
            current.tab_id,
            explorer_model::Generation::new(current.generation.value().saturating_add(1)),
        );
        let mut wrong_request = current.clone();
        wrong_request.request_id = explorer_common::RequestId::new();
        let current_event = explorer_model::ExplorerEvent::DirectoryFinished {
            context: current.clone(),
        };
        let stale_event = explorer_model::ExplorerEvent::DirectoryFinished { context: stale };
        let wrong_request_event = explorer_model::ExplorerEvent::DirectoryFinished {
            context: wrong_request,
        };

        assert!(root.accepts_presentation_event(&current_event));
        assert!(!root.accepts_presentation_event(&stale_event));
        assert!(!root.accepts_presentation_event(&wrong_request_event));
    }

    #[test]
    fn apk_terminal_is_admitted_after_native_menu_context_is_retired() {
        let mut root = ExplorerRoot::new(UiTokens::default());
        let command = root
            .state
            .begin_context_menu_request(None, 42, 100, 200, 10.0, 20.0, false, false)
            .expect("context menu request");
        let context = command.context().expect("context").clone();
        let event = |status| explorer_model::ExplorerEvent::ApkInstallStatus {
            context: context.clone(),
            apk_name: "endfield-hg-1-1.5.3.apk".to_owned(),
            device_name: "ASUSAI2501B".to_owned(),
            serial: "emulator-5554".to_owned(),
            status,
        };
        let started = event(explorer_model::ApkInstallStatus::Started);
        assert!(root.accepts_presentation_event(&started));
        assert_eq!(
            root.state.apply_service_event(started),
            explorer_model::WindowEventOutcome::Applied
        );
        context.cancellation.cancel();
        let terminal = event(explorer_model::ApkInstallStatus::Succeeded);
        assert!(
            root.accepts_presentation_event(&terminal),
            "an active APK notice, not the retired popup token, owns terminal admission"
        );
        assert_eq!(
            root.state.apply_service_event(terminal),
            explorer_model::WindowEventOutcome::Applied
        );
    }

    #[test]
    fn qos_presentation_boundary_rejects_unknown_operation_before_global_side_effects() {
        let mut root = ExplorerRoot::new(UiTokens::default());
        let tab = root.state().tabs().active_tab();
        let unknown = explorer_model::RequestContext::new(tab.id, tab.generation);
        let unknown_terminal = explorer_model::ExplorerEvent::OperationFinished {
            context: unknown,
            outcome: explorer_model::OperationTerminal::Finished,
        };
        assert!(!root.accepts_presentation_event(&unknown_terminal));

        let command = root
            .state
            .begin_file_operation(explorer_model::FileOperationRequest {
                kind: explorer_model::FileOperationKind::Copy {
                    items: Vec::new(),
                    destination: explorer_model::LocationDescriptor::file_system(r"C:\"),
                },
                flags: explorer_model::FileOperationFlags::default(),
            });
        let context = command.context().expect("operation context").clone();
        let correlated_terminal = explorer_model::ExplorerEvent::OperationFinished {
            context,
            outcome: explorer_model::OperationTerminal::Finished,
        };
        assert!(root.accepts_presentation_event(&correlated_terminal));
    }

    #[test]
    fn qos_enrichment_backlog_is_bounded_and_never_delays_foreground_delivery() {
        let mut root = ExplorerRoot::new(UiTokens::default());
        let tab = root.state().tabs().active_tab();
        let context = explorer_model::RequestContext::new(tab.id, tab.generation);
        let key = explorer_model::ShellIconKey {
            item_id: None,
            location: explorer_model::LocationDescriptor::file_system(r"C:\"),
            size_bucket: 16,
            dpi: 96,
            theme: explorer_model::ShellIconTheme::Light,
            association_generation: 0,
            overlay_generation: 0,
        };
        for _ in 0..=ENRICHMENT_SERVICE_EVENT_CAPACITY {
            root.enqueue_service_event(explorer_model::ExplorerEvent::ShellIconFailed {
                context: context.clone(),
                key: key.clone(),
                reason: explorer_model::ShellIconFallbackReason::ShellUnavailable,
            });
        }
        assert_eq!(
            root.pending_enrichment_events.len(),
            ENRICHMENT_SERVICE_EVENT_CAPACITY
        );
        assert_eq!(
            root.service_qos_snapshot_for_test().observations.overloads,
            1
        );
        assert!(root.enrichment_retry_needed);
        root.recover_discarded_enrichment();
        assert!(!root.enrichment_retry_needed);

        root.enqueue_service_event(explorer_model::ExplorerEvent::ClipboardChanged {
            state: explorer_model::ClipboardState::default(),
        });
        assert!(matches!(
            root.pop_next_service_event(),
            Some(explorer_model::ExplorerEvent::ClipboardChanged { .. })
        ));
    }

    #[test]
    fn qos_same_icon_key_rejects_a_superseded_request_context() {
        let mut root = ExplorerRoot::new(UiTokens::default());
        let tab = root.state().tabs().active_tab();
        let expected = explorer_model::RequestContext::new(tab.id, tab.generation);
        let superseded = explorer_model::RequestContext::new(tab.id, tab.generation);
        let key = explorer_model::ShellIconKey {
            item_id: None,
            location: explorer_model::LocationDescriptor::file_system(r"C:\"),
            size_bucket: 16,
            dpi: 96,
            theme: explorer_model::ShellIconTheme::Light,
            association_generation: 0,
            overlay_generation: 0,
        };
        root.pending_icon_keys.insert(key.clone());
        root.pending_icon_contexts
            .insert(key.clone(), expected.clone());

        let stale = explorer_model::ExplorerEvent::ShellIconFailed {
            context: superseded,
            key: key.clone(),
            reason: explorer_model::ShellIconFallbackReason::ShellUnavailable,
        };
        let current = explorer_model::ExplorerEvent::ShellIconFailed {
            context: expected,
            key,
            reason: explorer_model::ShellIconFallbackReason::ShellUnavailable,
        };
        assert!(!root.accepts_presentation_event(&stale));
        assert!(root.accepts_presentation_event(&current));
    }

    #[test]
    fn prelayout_icon_range_primes_one_bounded_first_viewport() {
        assert_eq!(super::prelayout_icon_range(100_000, false, 8), Some(0..8));
        assert_eq!(
            super::prelayout_icon_range(100_000, false, 16),
            Some(0..super::FILE_PRELAYOUT_ICON_PRIME_CAP)
        );
        assert_eq!(
            super::prelayout_icon_range(32, false, 16),
            Some(0..super::FILE_PRELAYOUT_ICON_PRIME_CAP)
        );
        assert_eq!(super::prelayout_icon_range(100_000, true, 16), None);
        assert_eq!(super::prime_top_icon_range(100_000, 0.0, 0..5, 16), 0..5);
        assert_eq!(super::prime_top_icon_range(100_000, 0.0, 0..0, 8), 0..8);
        assert_eq!(
            super::prime_top_icon_range(100_000, 400.0, 8..24, 16),
            8..24
        );
    }

    #[test]
    fn viewport_thumbnails_survive_overscan_and_scroll_moves_protection() {
        let mut cache = VisibleItemIconCache::default();
        let keys = (0..10)
            .map(|index| {
                super::navigation_pane::shell_icon_key(
                    &explorer_model::LocationDescriptor::file_system(format!(
                        r"D:\fixture\{index}.png"
                    )),
                    explorer_model::ShellIconTheme::Light,
                    96,
                )
            })
            .collect::<Vec<_>>();
        let texture = || {
            Arc::new(gpui::RenderImage::new(smallvec::smallvec![
                image::Frame::new(image::RgbaImage::new(512, 512))
            ]))
        };
        cache.set_thumbnail_byte_budget(3 * 1024 * 1024);
        cache.protected_keys = keys[..3].iter().cloned().collect();
        for key in &keys {
            cache.insert_thumbnail(key, texture());
        }
        assert!(
            keys[..3]
                .iter()
                .all(|key| cache.has_thumbnail_presentation(key))
        );
        assert_eq!(cache.stats().thumbnail_bytes, 3 * 1024 * 1024);
        assert_eq!(cache.stats().current_bytes, 0);
        // The viewport moves to the bottom. Cached top rows must yield their slots.
        cache.protected_keys = keys[7..].iter().cloned().collect();
        for key in keys[7..].iter().chain(keys[..7].iter()) {
            cache.insert_thumbnail(key, texture());
        }
        assert!(
            keys[7..]
                .iter()
                .all(|key| cache.has_thumbnail_presentation(key))
        );
        assert!(
            keys[..3]
                .iter()
                .all(|key| !cache.has_thumbnail_presentation(key))
        );
        assert!(cache.stats().thumbnail_bytes <= cache.stats().thumbnail_byte_budget);
    }

    #[test]
    fn icon_and_thumbnail_texture_quotas_do_not_evict_each_other() {
        let mut cache = VisibleItemIconCache::default();
        cache.set_byte_budget(1024 * 1024);
        cache.set_thumbnail_byte_budget(2 * 1024 * 1024);
        let keys = (0..5)
            .map(|index| {
                super::navigation_pane::shell_icon_key(
                    &explorer_model::LocationDescriptor::file_system(format!(
                        r"D:\fixture\{index}.png"
                    )),
                    explorer_model::ShellIconTheme::Light,
                    96,
                )
            })
            .collect::<Vec<_>>();
        let texture = || {
            Arc::new(gpui::RenderImage::new(smallvec::smallvec![
                image::Frame::new(image::RgbaImage::new(512, 512))
            ]))
        };
        cache.insert(&keys[0], texture());
        cache.insert_thumbnail(&keys[1], texture());
        cache.insert_thumbnail(&keys[2], texture());
        cache.insert_thumbnail(&keys[3], texture());
        assert!(cache.entries.contains_key(&keys[0]));
        assert!(!cache.entries.contains_key(&keys[1]));
        cache.insert(&keys[4], texture());
        assert!(!cache.entries.contains_key(&keys[0]));
        assert!(cache.has_thumbnail_presentation(&keys[2]));
        assert!(cache.has_thumbnail_presentation(&keys[3]));
        assert_eq!(cache.stats().current_bytes, 1024 * 1024);
        assert_eq!(cache.stats().thumbnail_bytes, 2 * 1024 * 1024);
        cache.set_byte_budget(1024 * 1024);
        assert_eq!(cache.stats().thumbnail_bytes, 2 * 1024 * 1024);
    }

    #[test]
    fn evicted_atlas_images_wait_for_visible_and_shared_cache_owners() {
        let mut cache = VisibleItemIconCache::default();
        let texture = Arc::new(gpui::RenderImage::new(smallvec::smallvec![
            image::Frame::new(image::RgbaImage::new(32, 32))
        ]));
        let key = super::navigation_pane::shell_icon_key(
            &explorer_model::LocationDescriptor::file_system(r"D:\fixture\image.png"),
            explorer_model::ShellIconTheme::Light,
            96,
        );
        let image_id = texture.id;
        let visible_snapshot = Arc::clone(&texture);
        let shared_base_cache = Arc::clone(&texture);
        assert!(cache.insert_thumbnail(&key, texture));
        // Registration is deduplicated even when a preview shares the same image.
        cache.track_atlas_image(&visible_snapshot);
        assert_eq!(cache.atlas_images.len(), 1);
        cache.clear_overlay_dependent();
        assert!(cache.take_unused_atlas_images().is_empty());
        drop(visible_snapshot);
        assert!(cache.take_unused_atlas_images().is_empty());
        drop(shared_base_cache);
        let released = cache.take_unused_atlas_images();
        assert_eq!(released.len(), 1);
        assert_eq!(released[0].id, image_id);
        assert!(cache.atlas_images.is_empty());
        assert!(cache.take_unused_atlas_images().is_empty());
    }

    #[test]
    fn repeated_thumbnail_zoom_replacements_release_old_atlas_images() {
        let mut cache = VisibleItemIconCache::default();
        cache.thumbnail_capacity = 1;
        for cycle in 0..64 {
            let key = super::navigation_pane::shell_icon_key(
                &explorer_model::LocationDescriptor::file_system(format!(
                    r"D:\fixture\folder-{}\image.png",
                    cycle % 4
                )),
                explorer_model::ShellIconTheme::Light,
                96,
            );
            let edge = if cycle % 2 == 0 { 32 } else { 256 };
            let texture = Arc::new(gpui::RenderImage::new(smallvec::smallvec![
                image::Frame::new(image::RgbaImage::new(edge, edge))
            ]));
            assert!(cache.insert_thumbnail(&key, texture));
            let released = cache.take_unused_atlas_images();
            assert_eq!(released.len(), usize::from(cycle > 0));
            assert_eq!(cache.atlas_images.len(), 1);
            assert_eq!(cache.entries.len(), 1);
        }
        cache.clear_overlay_dependent();
        assert_eq!(cache.take_unused_atlas_images().len(), 1);
        assert!(cache.atlas_images.is_empty());
    }

    #[test]
    fn icon_and_thumbnail_caches_have_independent_memory_budgets() {
        let mut settings = explorer_model::ViewSettings {
            mode: explorer_model::ViewMode::ExtraLargeIcons,
            ..explorer_model::ViewSettings::default()
        };
        settings.icon_size = 512;

        // The Shell texture budget is the per-item icon budget plus the shared base-icon budget.
        let base = settings.cache_budgets.base_icon_memory_mb;
        assert_eq!(super::icon_prime_cap(&settings, 192), 4);
        settings.cache_budgets.icon_memory_mb = 64 - base;
        assert_eq!(super::icon_prime_cap(&settings, 192), 8);
        settings.cache_budgets.icon_memory_mb = 1_024 - base;
        assert_eq!(super::icon_prime_cap(&settings, 192), 16);

        settings.cache_budgets.icon_memory_mb = 128 - base;
        settings.cache_budgets.thumbnail_memory_mb = 256;
        let budget = super::shell_texture_cache_byte_budget(&settings);
        assert_eq!(budget, 128 * 1024 * 1024);
        assert_eq!(
            super::thumbnail_pixel_cache_byte_budget(&settings),
            256 * 1024 * 1024
        );
        let mut cache = VisibleItemIconCache::default();
        cache.set_byte_budget(budget);
        for id in 0_u8..16 {
            let item_id = explorer_model::ShellItemId::from_provider_bytes([id + 1])
                .expect("stable item identity");
            let key = explorer_model::ShellIconKey {
                item_id: Some(item_id),
                location: explorer_model::LocationDescriptor::file_system(format!(
                    r"D:\fixture\max-{id}.png"
                )),
                size_bucket: 1_024,
                dpi: 192,
                theme: explorer_model::ShellIconTheme::Light,
                association_generation: 1,
                overlay_generation: 1,
            };
            assert!(cache.insert(
                &key,
                Arc::new(gpui::RenderImage::new(smallvec::SmallVec::<
                    [image::Frame; 1],
                >::new()))
            ));
        }
        let stats = cache.stats();
        assert_eq!(stats.entries, 16);
        assert_eq!(stats.evictions, 0);
        assert!(stats.current_bytes <= stats.byte_budget);
    }

    #[test]
    fn content_icons_recover_from_transient_shell_failure_without_navigation() {
        for dpi in [96, 144, 192] {
            for name in [
                "Automation.sln",
                "Automation.slnx",
                "launch.cmd",
                "HANDOFF.md",
                "start.bat",
                "LICENSE",
            ] {
                let entry = explorer_model::FileEntry {
                    id: explorer_model::ShellItemId::from_provider_bytes(name.as_bytes()).unwrap(),
                    location: explorer_model::LocationDescriptor::file_system(format!(
                        r"C:\portable\OpenKoikatsu\{name}"
                    )),
                    display_name: name.to_owned(),
                    is_container: false,
                    metadata: explorer_model::FileEntryMetadata::default(),
                };
                let service = Arc::new(RecordingService::default());
                let mut root = ExplorerRoot::for_directory_fixture(
                    UiTokens::default(),
                    vec![entry.clone()],
                    explorer_model::ViewMode::Content,
                );
                root.service = Some(service.clone());
                root.shell_icon_dpi = dpi;
                let tab = root.state.tabs().active_tab();
                let context = explorer_model::RequestContext::new(tab.id, tab.generation);
                root.submit_file_icon_loads(&context, std::slice::from_ref(&entry));
                let commands = std::mem::take(&mut *service.0.lock().unwrap());
                let key = commands
                    .into_iter()
                    .find_map(|command| match command {
                        explorer_model::ExplorerCommand::LoadShellIcon { key, .. }
                            if key.item_id.is_none() =>
                        {
                            Some(key)
                        }
                        _ => None,
                    })
                    .unwrap();
                let now = Instant::now();
                root.record_icon_failure(
                    &key,
                    explorer_model::ShellIconFallbackReason::ShellUnavailable,
                    now,
                );
                assert!(!root.negative_icon_keys.contains(&key));
                root.submit_file_icon_loads(&context, std::slice::from_ref(&entry));
                assert!(
                    service.0.lock().unwrap().is_empty(),
                    "do not retry on every render"
                );
                assert!(!root.wake_icon_retries(now + Duration::from_millis(499)));
                assert!(root.wake_icon_retries(now + Duration::from_millis(500)));
                root.submit_file_icon_loads(&context, std::slice::from_ref(&entry));
                assert!(service.0.lock().unwrap().iter().any(|command| matches!(command, explorer_model::ExplorerCommand::LoadShellIcon { key: retry, .. } if retry == &key)));
                let payload = explorer_model::ShellIconPayload::new(
                    key.clone(),
                    1,
                    1,
                    4,
                    vec![20, 40, 60, 255],
                    None,
                )
                .unwrap();
                root.remember_loaded_shell_texture(
                    &payload,
                    super::shell_icon_texture(&payload).unwrap(),
                );
                assert!(!root.icon_retries.contains_key(&key));
                let presentation =
                    crate::navigation_pane::file_icon_key_for_size(&entry, key.theme, dpi, 32);
                assert!(
                    root.navigation_icon_snapshot(&[entry])
                        .textures
                        .contains_key(&presentation),
                    "name={name} dpi={dpi}"
                );
            }
        }
    }

    #[test]
    fn permanent_icon_failure_does_not_schedule_retries() {
        let mut root = ExplorerRoot::default();
        let key = crate::navigation_pane::shell_icon_key(
            &explorer_model::LocationDescriptor::file_system(r"C:\unsupported"),
            explorer_model::ShellIconTheme::Dark,
            96,
        );
        root.record_icon_failure(
            &key,
            explorer_model::ShellIconFallbackReason::UnsupportedItem,
            Instant::now(),
        );
        assert!(root.negative_icon_keys.contains(&key));
        assert!(root.icon_retries.is_empty());
    }

    #[test]
    fn shared_type_icons_are_loaded_once_and_reused_for_other_files_and_directories() {
        for (suffix, folder) in [
            ("TXT", false),
            ("md", false),
            ("pdf", false),
            ("docx", false),
            ("xlsx", false),
            ("cmd", false),
            ("bat", false),
            ("sln", false),
            ("zip", false),
            ("7z", true),
            ("rar", true),
            ("unknown-type", false),
            ("", false),
            ("", true),
        ] {
            let service = Arc::new(RecordingService::default());
            let entries = (0u32..40)
                .map(|index| explorer_model::FileEntry {
                    id: explorer_model::ShellItemId::from_provider_bytes(index.to_le_bytes())
                        .unwrap(),
                    location: explorer_model::LocationDescriptor::file_system(format!(
                        r"C:\fixture\item-{index}.{suffix}"
                    )),
                    display_name: format!("item-{index}.{suffix}"),
                    is_container: folder,
                    metadata: explorer_model::FileEntryMetadata {
                        archive_member: folder && !suffix.is_empty(),
                        ..explorer_model::FileEntryMetadata::default()
                    },
                })
                .collect::<Vec<_>>();
            let mut root = ExplorerRoot::for_directory_fixture(
                UiTokens::default(),
                entries.clone(),
                explorer_model::ViewMode::Content,
            );
            root.service = Some(service.clone());
            let tab = root.state.tabs().active_tab();
            let context = explorer_model::RequestContext::new(tab.id, tab.generation);
            root.submit_file_icon_loads(&context, &entries);
            root.submit_file_icon_loads(&context, &entries);
            let commands = std::mem::take(&mut *service.0.lock().unwrap());
            let keys = commands
                .into_iter()
                .filter_map(|command| match command {
                    explorer_model::ExplorerCommand::LoadShellIcon { key, .. } => Some(key),
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(keys.len(), 1, "one type request, not one per row");
            assert!(keys[0].item_id.is_none());
            assert!(
                root.pending_icon_contexts.contains_key(&keys[0]),
                "a re-render must not discard the shared request's reply context"
            );
            let payload = explorer_model::ShellIconPayload::new(
                keys[0].clone(),
                1,
                1,
                4,
                vec![1, 2, 3, 255],
                None,
            )
            .unwrap();
            let texture = super::shell_icon_texture(&payload).unwrap();
            root.remember_loaded_shell_texture(&payload, Arc::clone(&texture));
            root.submit_file_icon_loads(&context, &entries);
            let mut other = entries[0].clone();
            other.id =
                explorer_model::ShellItemId::from_provider_bytes(b"other-directory").unwrap();
            other.location =
                explorer_model::LocationDescriptor::file_system(format!(r"D:\other\new.{suffix}"));
            root.submit_file_icon_loads(&context, std::slice::from_ref(&other));
            assert!(
                service.0.lock().unwrap().is_empty(),
                "cached type never re-requests each file"
            );
            let snapshot = root.navigation_icon_snapshot(&[other.clone()]);
            let key = crate::navigation_pane::file_icon_key_for_size(
                &other,
                keys[0].theme,
                keys[0].dpi,
                32,
            );
            assert!(Arc::ptr_eq(
                snapshot.textures.get(&key).expect("reused icon"),
                &texture
            ));
        }
    }

    #[test]
    fn ordinary_types_share_icons_but_executables_keep_their_own_artwork() {
        for class in [
            explorer_model::BaseIconClass::Folder,
            explorer_model::BaseIconClass::Extension("txt".to_owned()),
            explorer_model::BaseIconClass::Extension("md".to_owned()),
            explorer_model::BaseIconClass::ExtensionlessFile,
        ] {
            assert!(super::uses_shared_base_icon(&class));
            assert!(super::base_icon_request_location(&class).is_some());
        }
        let id = explorer_model::ShellItemId::from_provider_bytes([1]).unwrap();
        assert!(!super::uses_shared_base_icon(
            &explorer_model::BaseIconClass::Identity(id)
        ));
    }

    #[test]
    fn qos_visible_icons_and_thumbnails_remain_admitted_when_visual_refinement_is_shed() {
        let entry = explorer_model::FileEntry {
            id: explorer_model::ShellItemId::from_provider_bytes([91]).expect("identity"),
            location: explorer_model::LocationDescriptor::file_system(
                r"C:\fixture\visible-preview.jpg",
            ),
            display_name: "visible-preview.jpg".to_owned(),
            is_container: false,
            metadata: explorer_model::FileEntryMetadata {
                namespace_capabilities: explorer_model::NamespaceCapabilities::from_public_bits(
                    explorer_model::NamespaceCapabilities::THUMBNAIL,
                ),
                ..explorer_model::FileEntryMetadata::default()
            },
        };
        let mut root = ExplorerRoot::for_directory_fixture(
            UiTokens::default(),
            vec![entry.clone()],
            explorer_model::ViewMode::LargeIcons,
        );
        let service = Arc::new(RecordingService::default());
        root.service = Some(service.clone());
        for _ in 0..8 {
            let _ = root
                .service_qos
                .observe_pressure(explorer_jobs::PressureSample::new(1, 1, true));
        }
        assert!(
            root.service_qos
                .should_shed(explorer_jobs::QosWorkClass::VisualRefinement)
        );
        let tab = root.state.tabs().active_tab();
        let context = explorer_model::RequestContext::new(tab.id, tab.generation);

        root.submit_offscreen_file_icon_loads(&context, std::slice::from_ref(&entry));
        assert!(service.0.lock().unwrap().is_empty());

        // An expanded navigation tree may already own the global item-less icon keys. Those
        // requests must not consume the visible file viewport's independent capacity.
        for index in 0..super::FILE_VIEWPORT_ICON_REQUEST_CAP {
            root.pending_icon_keys.insert(explorer_model::ShellIconKey {
                item_id: None,
                location: explorer_model::LocationDescriptor::file_system(format!(
                    r"E:\navigation-child-{index}"
                )),
                size_bucket: 16,
                dpi: 96,
                theme: explorer_model::ShellIconTheme::Light,
                association_generation: 0,
                overlay_generation: 0,
            });
        }

        root.submit_file_icon_loads(&context, std::slice::from_ref(&entry));
        let commands = service.0.lock().unwrap();
        assert!(commands.iter().any(|command| matches!(
            command,
            explorer_model::ExplorerCommand::LoadShellIcon { key, .. }
                if key.item_id.is_none()
        )));
        assert!(commands.iter().any(|command| matches!(
            command,
            explorer_model::ExplorerCommand::LoadThumbnail { .. }
        )));
    }

    fn thumbnail_capable_entry(id: u8, extension: &str) -> explorer_model::FileEntry {
        explorer_model::FileEntry {
            id: explorer_model::ShellItemId::from_provider_bytes([id]).expect("identity"),
            location: explorer_model::LocationDescriptor::file_system(format!(
                r"C:\fixture\{id}.{extension}"
            )),
            display_name: format!("{id}.{extension}"),
            is_container: false,
            metadata: explorer_model::FileEntryMetadata {
                namespace_capabilities: explorer_model::NamespaceCapabilities::from_public_bits(
                    explorer_model::NamespaceCapabilities::THUMBNAIL,
                ),
                ..explorer_model::FileEntryMetadata::default()
            },
        }
    }

    #[test]
    fn shared_media_type_icons_keep_each_files_own_thumbnail_request() {
        for extension in ["png", "jpg", "mp4", "webp", "mkv"] {
            let entries = vec![
                thumbnail_capable_entry(1, extension),
                thumbnail_capable_entry(2, extension),
            ];
            let service = Arc::new(RecordingService::default());
            let mut root = ExplorerRoot::for_directory_fixture(
                UiTokens::default(),
                entries.clone(),
                explorer_model::ViewMode::LargeIcons,
            );
            root.service = Some(service.clone());
            let tab = root.state.tabs().active_tab();
            let context = explorer_model::RequestContext::new(tab.id, tab.generation);
            root.submit_file_icon_loads(&context, &entries);
            root.submit_file_icon_loads(&context, &entries);
            let commands = service.0.lock().unwrap();
            assert_eq!(
                commands
                    .iter()
                    .filter(|command| matches!(
                        command,
                        explorer_model::ExplorerCommand::LoadShellIcon { .. }
                    ))
                    .count(),
                1,
                "the fallback type icon is shared"
            );
            for entry in &entries {
                assert!(
                    commands.iter().any(|command| matches!(
                        command, explorer_model::ExplorerCommand::LoadThumbnail { key, .. }
                            if key.item_id == entry.id
                    )),
                    "each media file retains its own thumbnail"
                );
            }
            assert_eq!(root.pending_thumbnail_keys.len(), 2);
        }
    }

    #[test]
    fn obsolete_shell_size_does_not_starve_current_thumbnail_requests() {
        let entry = thumbnail_capable_entry(41, "jpg");
        let mut root = ExplorerRoot::for_directory_fixture(
            UiTokens::default(),
            vec![entry.clone()],
            explorer_model::ViewMode::LargeIcons,
        );
        let service = Arc::new(RecordingService::default());
        root.service = Some(service.clone());
        let tab = root.state.tabs().active_tab();
        let context = explorer_model::RequestContext::new(tab.id, tab.generation);
        for size_bucket in 16..80 {
            let mut key = super::file_icon_cache_key(
                &entry,
                explorer_model::ShellIconTheme::Light,
                96,
                size_bucket,
                root.icon_epochs.association(),
            );
            key.overlay_generation = root.icon_epochs.overlay();
            root.pending_icon_keys.insert(key.clone());
            root.pending_icon_contexts.insert(key, context.clone());
        }

        root.submit_file_icon_loads(&context, std::slice::from_ref(&entry));

        assert!(service.0.lock().unwrap().iter().any(|command| matches!(
            command,
            explorer_model::ExplorerCommand::LoadThumbnail { key, .. }
                if key.item_id == entry.id && key.physical_size == 108
        )));
    }

    #[test]
    fn thumbnail_admission_matches_the_shell_worker_capacity() {
        let root = ExplorerRoot::for_directory_fixture(
            UiTokens::default(),
            vec![thumbnail_capable_entry(40, "jpg")],
            explorer_model::ViewMode::LargeIcons,
        );

        assert_eq!(
            root.thumbnail_scheduler.stats().concurrency_limit,
            super::THUMBNAIL_CONCURRENCY_LIMIT
        );
        assert_eq!(super::THUMBNAIL_CONCURRENCY_LIMIT, 4);
    }

    #[test]
    fn offscreen_refinement_primes_only_one_bounded_top_viewport() {
        let entries = (1..=64)
            .map(|id| thumbnail_capable_entry(id, "jpg"))
            .collect::<Vec<_>>();
        let allowed = entries
            .iter()
            .take(super::FILE_PRELAYOUT_ICON_PRIME_CAP)
            .map(|entry| entry.id.clone())
            .collect::<HashSet<_>>();
        let mut root = ExplorerRoot::for_directory_fixture(
            UiTokens::default(),
            entries.clone(),
            explorer_model::ViewMode::ExtraLargeIcons,
        );
        root.service = Some(Arc::new(RecordingService::default()));
        let tab = root.state.tabs().active_tab();
        let context = explorer_model::RequestContext::new(tab.id, tab.generation);

        root.submit_offscreen_file_icon_loads(&context, &entries);

        assert_eq!(
            root.thumbnail_requests.len(),
            super::FILE_PRELAYOUT_ICON_PRIME_CAP
        );
        assert!(
            root.thumbnail_requests
                .keys()
                .all(|key| allowed.contains(&key.item_id))
        );
    }

    #[test]
    fn saturated_thumbnail_budget_does_not_starve_shell_icon_requests() {
        let entries = (1..=64)
            .map(|id| thumbnail_capable_entry(id, "exe"))
            .collect::<Vec<_>>();
        let mut root = ExplorerRoot::for_directory_fixture(
            UiTokens::default(),
            entries.clone(),
            explorer_model::ViewMode::LargeIcons,
        );
        let service = Arc::new(RecordingService::default());
        root.service = Some(service.clone());
        let tab = root.state.tabs().active_tab();
        let context = explorer_model::RequestContext::new(tab.id, tab.generation);
        for entry in &entries {
            root.pending_thumbnail_keys
                .insert(explorer_model::ThumbnailRequestKey {
                    item_id: entry.id.clone(),
                    physical_size: 108,
                    dpi: 96,
                    mode: explorer_model::ThumbnailMode::Thumbnail,
                    source_generation: context.generation.value(),
                    theme: explorer_model::ShellIconTheme::Light,
                    association_generation: root.icon_epochs.association(),
                    overlay_generation: root.icon_epochs.overlay(),
                });
        }

        root.submit_file_icon_loads(&context, &entries);

        let shell_count = service
            .0
            .lock()
            .unwrap()
            .iter()
            .filter(|command| matches!(command, explorer_model::ExplorerCommand::LoadShellIcon { key, .. } if key.item_id.is_some()))
            .count();
        assert_eq!(shell_count, super::FILE_VIEWPORT_ICON_REQUEST_CAP);
    }

    #[test]
    fn stale_thumbnail_demand_is_rejected_without_removing_cached_shell_fallback() {
        let entry = thumbnail_capable_entry(42, "jpg");
        let mut root = ExplorerRoot::for_directory_fixture(
            UiTokens::default(),
            vec![entry.clone()],
            explorer_model::ViewMode::LargeIcons,
        );
        let tab = root.state.tabs().active_tab();
        let context = explorer_model::RequestContext::new(tab.id, tab.generation);
        let presentation = super::file_icon_cache_key(
            &entry,
            explorer_model::ShellIconTheme::Light,
            96,
            crate::navigation_pane::view_icon_logical_size_for_settings(
                &root.state.view_settings(),
            ),
            root.icon_epochs.association(),
        );
        // Presentation keys carry the live overlay epoch, exactly as submit_file_icon_loads does.
        let mut presentation = presentation;
        presentation.overlay_generation = root.icon_epochs.overlay();
        let key = explorer_model::ThumbnailRequestKey {
            item_id: entry.id.clone(),
            physical_size: 108,
            dpi: 96,
            mode: explorer_model::ThumbnailMode::Thumbnail,
            source_generation: context.generation.value(),
            theme: explorer_model::ShellIconTheme::Light,
            association_generation: root.icon_epochs.association(),
            overlay_generation: root.icon_epochs.overlay(),
        };
        let fallback = Arc::new(gpui::RenderImage::new(smallvec::SmallVec::<
            [image::Frame; 1],
        >::new()));
        assert!(root.shell_icons.insert(&presentation, fallback));
        assert!(root.thumbnail_presentation_is_current(&key, &presentation, &context));

        let _ = dispatch_action(
            &mut root.state,
            ExplorerAction::SetViewMode(explorer_model::ViewMode::Tiles),
            ActionSource::Programmatic,
        );

        assert!(!root.thumbnail_presentation_is_current(&key, &presentation, &context));
        assert!(root.shell_icons.get(&presentation).is_some());
    }

    #[test]
    fn completed_thumbnail_cache_is_reused_for_a_compatible_view() {
        let entry = thumbnail_capable_entry(43, "jpg");
        let mut root = ExplorerRoot::for_directory_fixture(
            UiTokens::default(),
            vec![entry.clone()],
            explorer_model::ViewMode::LargeIcons,
        );
        let service = Arc::new(RecordingService::default());
        root.service = Some(service.clone());
        let tab = root.state.tabs().active_tab();
        let context = explorer_model::RequestContext::new(tab.id, tab.generation);
        let key = explorer_model::ThumbnailRequestKey {
            item_id: entry.id.clone(),
            physical_size: 108,
            dpi: 96,
            mode: explorer_model::ThumbnailMode::Thumbnail,
            source_generation: context.generation.value(),
            theme: explorer_model::ShellIconTheme::Light,
            association_generation: root.icon_epochs.association(),
            overlay_generation: root.icon_epochs.overlay(),
        };
        let pixels = explorer_model::ThumbnailPixels {
            width: 1,
            height: 1,
            stride: 4,
            bytes: vec![0, 0, 0, 255],
        };
        assert_eq!(
            root.thumbnail_memory_cache.insert(key, Arc::new(pixels)),
            explorer_jobs::CacheInsertOutcome::Inserted
        );

        root.submit_file_icon_loads(&context, std::slice::from_ref(&entry));

        assert!(!service.0.lock().unwrap().iter().any(|command| matches!(
            command,
            explorer_model::ExplorerCommand::LoadThumbnail { .. }
        )));
    }

    #[test]
    fn qos_visible_icon_overload_retries_without_another_navigation() {
        let entry = explorer_model::FileEntry {
            id: explorer_model::ShellItemId::from_provider_bytes([92]).expect("identity"),
            location: explorer_model::LocationDescriptor::file_system(
                r"C:\fixture\retry-visible.exe",
            ),
            display_name: "retry-visible.exe".to_owned(),
            is_container: false,
            metadata: explorer_model::FileEntryMetadata::default(),
        };
        let mut root = ExplorerRoot::for_directory_fixture(
            UiTokens::default(),
            vec![entry.clone()],
            explorer_model::ViewMode::Details,
        );
        root.service = Some(Arc::new(OverloadedService));
        let tab = root.state.tabs().active_tab();
        let context = explorer_model::RequestContext::new(tab.id, tab.generation);

        root.submit_file_icon_loads(&context, std::slice::from_ref(&entry));
        assert!(root.enrichment_retry_needed);

        let recovered = Arc::new(RecordingService::default());
        root.service = Some(recovered.clone());
        root.recover_discarded_enrichment();
        assert!(!root.enrichment_retry_needed);
        assert!(recovered.0.lock().unwrap().iter().any(|command| matches!(
            command,
            explorer_model::ExplorerCommand::LoadShellIcon { .. }
        )));
    }

    #[test]
    fn qos_command_overload_finishes_a_tracked_operation_instead_of_wedging_it() {
        let mut root = ExplorerRoot {
            service: Some(Arc::new(OverloadedService)),
            ..ExplorerRoot::default()
        };
        let command = root
            .state
            .begin_file_operation(explorer_model::FileOperationRequest {
                kind: explorer_model::FileOperationKind::Copy {
                    items: Vec::new(),
                    destination: explorer_model::LocationDescriptor::file_system(r"C:\"),
                },
                flags: explorer_model::FileOperationFlags::default(),
            });
        let request_id = command.context().expect("operation context").request_id;

        assert!(!root.submit_command(command));
        let record = root
            .state
            .operation_center()
            .get(request_id)
            .expect("tracked operation remains observable");
        assert_eq!(record.phase, explorer_model::OperationPhase::Failed);
        assert!(!root.navigation_started.contains_key(&request_id));
        assert_eq!(
            root.service_qos_snapshot_for_test().observations.overloads,
            1
        );
    }

    #[test]
    fn menu_input_is_restored_after_native_completion_and_remote_dismissal() {
        for outcome in [
            explorer_model::ContextMenuOutcome::Cancelled,
            explorer_model::ContextMenuOutcome::Invoked { command_offset: 7 },
        ] {
            let mut root = ExplorerRoot::default();
            let command = root
                .state
                .begin_context_menu_request(None, 1, 0, 0, 0.0, 0.0, true, false)
                .unwrap();
            root.prepare_menu_input(0);
            root.restore_menu_input_if_closed();
            assert!(
                root.menu_input_guard.is_some(),
                "keep English while the menu is open"
            );
            root.prepare_menu_input(0);
            root.state
                .apply_service_event(explorer_model::ExplorerEvent::ContextMenuFinished {
                    context: command.context().unwrap().clone(),
                    outcome,
                });
            root.restore_menu_input_if_closed();
            assert!(root.menu_input_guard.is_none());
        }
        let mut root = ExplorerRoot::default();
        root.state = AppViewState::with_initial_location(explorer_model::HistoryEntry::new(
            explorer_model::LocationDescriptor::try_virtual("adb", [7; 16], 1, None, Vec::new())
                .unwrap(),
            "remote",
        ));
        root.prepare_menu_input(0);
        assert!(
            root.state
                .begin_context_menu_request(None, 1, 0, 0, 0.0, 0.0, true, false)
                .is_none()
        );
        root.restore_menu_input_if_closed();
        assert!(root.menu_input_guard.is_some());
        root.state.close_remote_context_menu();
        root.restore_menu_input_if_closed();
        assert!(root.menu_input_guard.is_none());
    }

    #[test]
    fn qos_command_overload_completes_context_menu_and_preview_lifecycles() {
        let mut root = ExplorerRoot {
            service: Some(Arc::new(OverloadedService)),
            ..ExplorerRoot::default()
        };
        let menu = root
            .state
            .begin_context_menu_request(None, 1, 0, 0, 0.0, 0.0, true, false)
            .expect("background context menu request");
        root.prepare_menu_input(0);
        assert!(root.state.context_menu_pending());
        assert!(!root.submit_command(menu));
        assert!(!root.state.context_menu_pending());
        assert!(root.state.context_menu_error().is_some());
        assert!(root.menu_input_guard.is_none());

        let selection = explorer_model::PreviewSelection {
            item_id: explorer_model::ShellItemId::from_provider_bytes([1])
                .expect("preview identity"),
            location: explorer_model::LocationDescriptor::file_system(r"C:\preview.txt"),
            display_name: "preview.txt".to_owned(),
        };
        root.preview_coordinator.open().expect("open preview");
        root.preview_coordinator
            .select(
                &explorer_model::PreviewEligibility::SingleEligible(selection.clone()),
                Duration::ZERO,
            )
            .expect("schedule preview");
        let explorer_jobs::PreviewCoordinatorAction::Start { generation, .. } = root
            .preview_coordinator
            .poll(Duration::from_secs(1))
            .expect("poll preview")
            .expect("start preview")
        else {
            panic!("preview debounce must start the selected generation");
        };
        let tab = root.state.tabs().active_tab();
        let preview = explorer_model::ExplorerCommand::PreviewHost {
            context: explorer_model::RequestContext::new(tab.id, tab.generation),
            command: explorer_model::PreviewHostCommand::Start {
                selection,
                parent_window: 1,
                bounds: explorer_model::PreviewHostBounds {
                    generation,
                    left_physical: 0,
                    top_physical: 0,
                    width_physical: 100,
                    height_physical: 100,
                    dpi: 96,
                },
            },
        };
        assert!(!root.submit_command(preview));
        assert!(root.preview_thumbnail_failed);
        assert!(matches!(
            root.preview_coordinator.lifecycle(),
            explorer_model::PreviewLifecycle::Failed { generation: current, .. } if *current == generation
        ));
    }

    #[test]
    fn resolved_history_entries_project_native_window_titles() {
        for (location, display_title, expected) in [
            (
                explorer_model::LocationDescriptor::file_system(r"C:\"),
                "This PC",
                r"C:\",
            ),
            (
                explorer_model::LocationDescriptor::file_system(r"D:\test\資料夾"),
                "ignored",
                r"D:\test\資料夾",
            ),
            (
                explorer_model::LocationDescriptor::file_system(r"\\server\share\資料"),
                "ignored",
                r"\\server\share\資料",
            ),
            (
                explorer_model::LocationDescriptor::ParsingName(
                    "shell:MyComputerFolder".to_owned(),
                ),
                "本機",
                "本機",
            ),
        ] {
            let entry = explorer_model::HistoryEntry::new(location, display_title);
            assert_eq!(window_title_for_history_entry(Some(&entry)), expected);
        }
    }

    #[test]
    fn virtual_window_title_never_exposes_empty_or_internal_identity() {
        let empty = explorer_model::HistoryEntry::new(
            explorer_model::LocationDescriptor::ShellNamespace(vec![1]),
            "   ",
        );
        let internal = explorer_model::HistoryEntry::new(
            explorer_model::LocationDescriptor::ParsingName("super-explorer:home".to_owned()),
            "super-explorer:home",
        );
        assert_eq!(
            window_title_for_history_entry(Some(&empty)),
            "SuperExplorer"
        );
        assert_eq!(
            window_title_for_history_entry(Some(&internal)),
            "SuperExplorer"
        );
        assert_eq!(window_title_for_history_entry(None), "SuperExplorer");
    }

    #[test]
    fn active_window_title_ignores_address_draft_and_background_tab() {
        let fallback = explorer_model::HistoryEntry::new(
            explorer_model::LocationDescriptor::file_system(r"C:\fallback"),
            "fallback",
        );
        let mut first = explorer_model::TabState::new(explorer_model::HistoryEntry::new(
            explorer_model::LocationDescriptor::file_system(r"C:\background"),
            "background",
        ));
        first.view.address.enter_editing();
        first
            .view
            .address
            .update_draft(r"E:\not-resolved".to_owned());
        let second = explorer_model::TabState::new(explorer_model::HistoryEntry::new(
            explorer_model::LocationDescriptor::file_system(r"D:\active"),
            "active",
        ));
        let active = second.id;
        let mut tabs = explorer_model::ExplorerWindowState::from_restored_tabs(
            vec![first, second],
            active,
            fallback,
        )
        .expect("valid two-tab window");
        assert_eq!(active_window_title(&tabs), r"D:\active");

        tabs.tab_mut(tabs.tabs()[0].id)
            .expect("background tab")
            .view
            .address
            .navigation_failed("background failure".to_owned());
        assert_eq!(active_window_title(&tabs), r"D:\active");

        assert_eq!(tabs.close(active), explorer_model::TabCloseOutcome::Closed);
        assert_eq!(active_window_title(&tabs), r"C:\background");
    }

    #[test]
    fn correlated_directory_batches_are_coalesced_per_ui_transaction() {
        let context = explorer_model::RequestContext::new(
            explorer_model::TabId::new(),
            explorer_model::Generation::default(),
        );
        let make_entry = |id| explorer_model::FileEntry {
            id: explorer_model::ShellItemId::from_provider_bytes([id]).expect("identity"),
            display_name: format!("{id}.txt"),
            location: explorer_model::LocationDescriptor::file_system(format!(
                r"C:\fixture\{id}.txt"
            )),
            is_container: false,
            metadata: explorer_model::FileEntryMetadata::default(),
        };
        let events = coalesce_directory_events(vec![
            explorer_model::ExplorerEvent::DirectoryBatch {
                context: context.clone(),
                entries: vec![make_entry(1)],
            },
            explorer_model::ExplorerEvent::DirectoryBatch {
                context: context.clone(),
                entries: vec![make_entry(2)],
            },
        ]);
        assert_eq!(events.len(), 1);
        assert!(matches!(
            &events[0],
            explorer_model::ExplorerEvent::DirectoryBatch { entries, .. } if entries.len() == 2
        ));
    }

    #[test]
    fn item_overlay_epoch_invalidation_is_scoped_by_stable_identity() {
        let first = explorer_model::ShellItemId::from_provider_bytes([1]).expect("first");
        let second = explorer_model::ShellItemId::from_provider_bytes([2]).expect("second");
        let mut epochs = std::collections::HashMap::new();
        assert_eq!(advance_item_overlay_epoch(&mut epochs, &first), 1);
        assert_eq!(epochs.get(&first), Some(&1));
        assert_eq!(epochs.get(&second), None);
    }
    use crate::{
        DetailsColumnMenuPopupEntry, DetailsColumnPopupActivation,
        actions::{ActionOutcome, ActionSource, ExplorerAction, dispatch_action},
        focus::FocusSurface,
        layout::LayoutTokens,
        theme::{SemanticColorSlot, ThemeMode, ThemeTokens},
    };

    #[test]
    fn details_column_popup_model_classifies_visibility_rows_as_persistent() {
        let root = ExplorerRoot::default();
        let (entries, actions) =
            root.details_column_popup_model_for_test(&explorer_model::ColumnId::Name);
        let command_entries = entries
            .iter()
            .filter_map(|entry| match entry {
                DetailsColumnMenuPopupEntry::Item {
                    label,
                    enabled,
                    activation,
                    ..
                } => Some((label.as_str(), *enabled, *activation)),
                DetailsColumnMenuPopupEntry::Separator => None,
            })
            .collect::<Vec<_>>();
        assert!(
            command_entries
                .iter()
                .take(2)
                .all(|(_, _, activation)| *activation == DetailsColumnPopupActivation::Terminal),
            "auto-size commands stay terminal: {command_entries:?}"
        );
        let name = command_entries
            .iter()
            .find(|(label, _, _)| *label == "Name")
            .expect("Name row");
        assert!(!name.1, "Name remains disabled");
        assert_eq!(name.2, DetailsColumnPopupActivation::PersistentToggle);
        let size = command_entries
            .iter()
            .find(|(label, _, _)| *label == "Size")
            .expect("Size row");
        assert!(size.1);
        assert_eq!(size.2, DetailsColumnPopupActivation::PersistentToggle);
        assert_eq!(
            command_entries.len(),
            actions.len(),
            "separators must not consume command indices"
        );
        assert!(matches!(
            actions.first(),
            Some(ExplorerAction::AutoSizeDetailsColumn { .. })
        ));
        assert!(
            actions
                .iter()
                .any(|action| matches!(action, ExplorerAction::ToggleDetailsColumn(column) if *column == explorer_model::ColumnId::Size))
        );
        assert!(
            actions
                .iter()
                .any(|action| matches!(action, ExplorerAction::ToggleDetailsColumn(column) if *column == explorer_model::ColumnId::FileCount))
        );
        assert!(
            actions
                .iter()
                .any(|action| matches!(action, ExplorerAction::ToggleDetailsColumn(column) if *column == explorer_model::ColumnId::FolderCount))
        );
    }

    #[test]
    fn details_column_capture_coordinates_preserve_one_to_one_logical_drag_at_every_dpi() {
        for scale_factor in [1.0_f32, 1.25, 1.5, 1.75, 2.0] {
            let origin = physical_client_to_logical(200.0 * scale_factor, scale_factor).unwrap();
            let current = physical_client_to_logical(240.0 * scale_factor, scale_factor).unwrap();
            assert!(
                (current - origin - 40.0).abs() <= f32::EPSILON,
                "scale factor {scale_factor}"
            );

            let mut state = AppViewState::default();
            state.begin_details_column_resize(explorer_model::ColumnId::Name, origin);
            state.update_details_column_resize(current);
            assert_eq!(
                state
                    .view_settings()
                    .details_column_width(&explorer_model::ColumnId::Name),
                320,
                "scale factor {scale_factor} must not multiply the logical delta"
            );
        }
        assert_eq!(physical_client_to_logical(-150.0, 1.5), Some(-100.0));
        assert_eq!(physical_client_to_logical(20.0, 0.0), None);
        assert_eq!(physical_client_to_logical(20.0, f32::NAN), None);
        assert_eq!(physical_client_to_logical(f32::NAN, 2.0), None);
    }

    #[test]
    fn scrollbar_capture_coordinates_preserve_one_to_one_drag_at_every_dpi() {
        use crate::interaction::ScrollbarKind;

        for scale_factor in [1.0_f32, 1.25, 1.5, 1.75, 2.0] {
            let physical = (240.0 * scale_factor, 360.0 * scale_factor);
            assert_eq!(
                captured_scrollbar_axis_to_logical(
                    ScrollbarKind::FileViewHorizontal,
                    physical,
                    scale_factor,
                ),
                Some(240.0),
                "horizontal scale factor {scale_factor}"
            );
            assert_eq!(
                captured_scrollbar_axis_to_logical(ScrollbarKind::TabStrip, physical, scale_factor,),
                Some(240.0),
                "tab-strip scale factor {scale_factor}"
            );
            for kind in [ScrollbarKind::FileView, ScrollbarKind::Navigation] {
                assert_eq!(
                    captured_scrollbar_axis_to_logical(kind, physical, scale_factor),
                    Some(360.0),
                    "vertical {kind:?} scale factor {scale_factor}"
                );
            }
        }
        assert_eq!(
            captured_scrollbar_axis_to_logical(ScrollbarKind::FileView, (20.0, 40.0), 0.0,),
            None
        );
        assert_eq!(
            captured_scrollbar_axis_to_logical(
                ScrollbarKind::FileViewHorizontal,
                (f32::NAN, 40.0),
                1.5,
            ),
            None
        );
    }

    #[test]
    fn root_owns_the_single_theme_and_layout_source() {
        let root = ExplorerRoot::default();
        assert_eq!(root.tokens().theme, ThemeTokens::light());
        assert_eq!(root.tokens().layout, LayoutTokens::WINDOWS_11);
        assert_eq!(
            root.state().current_theme(),
            AppViewState::default().current_theme()
        );
        assert_eq!(root.state().tabs().tabs().len(), 1);
        assert_eq!(root.state().focused_surface(), FocusSurface::FileView);
    }

    #[test]
    fn pointer_motion_updates_do_not_end_active_text_editors() {
        let passive_actions = [
            ExplorerAction::UpdateMarquee {
                x: 1.0,
                y: 2.0,
                scroll_y: 0.0,
                viewport_width: 800.0,
            },
            ExplorerAction::EndMarquee,
            ExplorerAction::UpdateFileDrag {
                x: 1.0,
                y: 2.0,
                hovered_item: None,
            },
            ExplorerAction::UpdateExternalDrag {
                destination_row: None,
                target: explorer_model::DropTargetKind::FileView,
                pointer_y: 2.0,
                top: 0.0,
                bottom: 400.0,
                effect: explorer_model::DragEffect::Copy,
                right_button: false,
            },
            ExplorerAction::UpdateDetailsColumnResize { pointer_x: 10.0 },
            ExplorerAction::UpdateDetailsColumnDragPreview {
                column: explorer_model::ColumnId::DateModified,
                target: explorer_model::ColumnId::Type,
                pointer_x: 10.0,
                target_left: 0.0,
                target_right: 100.0,
            },
            ExplorerAction::CommitDetailsColumnDrag,
            ExplorerAction::CancelDetailsColumnDrag,
            ExplorerAction::UpdateSidePaneResize { pointer_x: 10.0 },
            ExplorerAction::UpdateScrollbarDrag { pointer_y: 10.0 },
            ExplorerAction::UpdateNavigationPaneResize { pointer_x: 10.0 },
            ExplorerAction::CancelFileDrag,
            ExplorerAction::EndDetailsColumnResize,
            ExplorerAction::EndSidePaneResize,
            ExplorerAction::EndScrollbarDrag {
                reason: crate::interaction::ScrollbarTerminal::PointerUp,
            },
            ExplorerAction::EndNavigationPaneResize,
        ];
        assert!(passive_actions.iter().all(is_passive_pointer_action));
        assert!(passive_actions.iter().all(|action| {
            !should_end_address_edit(action, ActionSource::Mouse)
                && !should_end_inline_rename(action, ActionSource::Mouse)
        }));

        let pointer_down_actions = [
            ExplorerAction::SelectItem { row_index: 0 },
            ExplorerAction::BeginMarquee {
                x: 1.0,
                y: 2.0,
                additive: false,
            },
            ExplorerAction::BeginFileDrag {
                x: 1.0,
                y: 2.0,
                button: explorer_model::DragButton::Left,
                deferred_row: None,
            },
            ExplorerAction::BeginScrollbarDrag {
                kind: crate::interaction::ScrollbarKind::FileView,
                grab_offset_y: 0.0,
            },
        ];
        assert!(
            pointer_down_actions
                .iter()
                .all(|action| !is_passive_pointer_action(action))
        );
        assert!(pointer_down_actions.iter().all(|action| {
            should_end_address_edit(action, ActionSource::Mouse)
                && should_end_inline_rename(action, ActionSource::Mouse)
        }));
        assert!(!should_end_address_edit(
            &ExplorerAction::UpdateAddressDraft("C:\\draft".to_owned()),
            ActionSource::Mouse,
        ));
        assert!(!should_end_inline_rename(
            &ExplorerAction::CommitInlineRename,
            ActionSource::Mouse,
        ));
        assert!(should_cancel_inline_rename(&ExplorerAction::ActivateTab {
            tab_id: explorer_model::TabId::new()
        }));
        assert!(should_cancel_inline_rename(
            &ExplorerAction::ActivateBookmark {
                id: explorer_model::BookmarkId::nil()
            }
        ));
        assert!(!should_cancel_inline_rename(&ExplorerAction::SelectItem {
            row_index: 0
        }));
    }

    fn key_event(key: &str, control: bool, alt: bool, shift: bool) -> gpui::KeyDownEvent {
        gpui::KeyDownEvent {
            keystroke: gpui::Keystroke {
                modifiers: gpui::Modifiers {
                    control,
                    alt,
                    shift,
                    ..gpui::Modifiers::default()
                },
                key: key.to_owned(),
                key_char: None,
            },
            is_held: false,
            prefer_character_input: false,
        }
    }

    #[test]
    fn column_view_keyboard_f2_and_delete_do_not_wait_for_a_details_row() {
        assert!(matches!(
            super::column_keyboard_command("f2", false),
            Some(ExplorerAction::BeginRenameFocused)
        ));
        assert!(super::column_keyboard_command("f2", true).is_none());
        assert!(matches!(
            super::column_keyboard_command("delete", false),
            Some(ExplorerAction::RecycleDeleteSelected)
        ));
        assert!(matches!(
            super::column_keyboard_command("delete", true),
            Some(ExplorerAction::RequestPermanentDelete)
        ));
    }

    #[test]
    fn column_cursor_keys_keep_shift_and_ctrl_on_the_active_column() {
        assert_eq!(
            super::column_cursor_key_action("down", true, false),
            Some(ExplorerAction::MoveColumnCursor {
                vertical: 1,
                horizontal: 0,
                shift: true,
                control: false,
            })
        );
        assert_eq!(
            super::column_cursor_key_action("up", true, true),
            Some(ExplorerAction::MoveColumnCursor {
                vertical: -1,
                horizontal: 0,
                shift: true,
                control: true,
            })
        );
        assert_eq!(
            super::column_cursor_key_action("down", false, true),
            Some(ExplorerAction::MoveColumnCursor {
                vertical: 1,
                horizontal: 0,
                shift: false,
                control: true,
            })
        );
        assert_eq!(
            super::column_cursor_key_action("left", false, true),
            Some(ExplorerAction::MoveColumnCursor {
                vertical: 0,
                horizontal: -1,
                shift: false,
                control: true,
            })
        );
        assert_eq!(
            super::column_cursor_key_action("space", false, true),
            Some(ExplorerAction::MoveColumnCursor {
                vertical: 0,
                horizontal: 0,
                shift: false,
                control: true,
            })
        );
        assert!(super::column_cursor_key_action("space", false, false).is_none());
        assert!(super::column_cursor_key_action("space", true, true).is_none());
        assert!(super::column_cursor_key_action("enter", false, false).is_none());
        assert!(super::column_cursor_key_action("a", false, true).is_none());
    }

    #[test]
    fn ctrl_v_after_switching_folders_pastes_without_clicking_the_file_list() {
        use super::{current_folder_paste_key_action, focus::FocusSurface};
        let ctrl_v = key_event("v", true, false, false);
        for surface in [
            FocusSurface::NavigationPane,
            FocusSurface::CommandBar,
            FocusSurface::TabStrip,
            FocusSurface::StatusBar,
            FocusSurface::PreviewPane,
            FocusSurface::WindowChrome,
        ] {
            assert_eq!(
                current_folder_paste_key_action(&ctrl_v, surface),
                Some(ExplorerAction::Paste),
                "{surface:?}"
            );
        }
        for text_surface in [FocusSurface::AddressBar, FocusSurface::Search] {
            assert_eq!(
                current_folder_paste_key_action(&ctrl_v, text_surface),
                None,
                "{text_surface:?} keeps Ctrl+V for text"
            );
        }
        for other in [
            key_event("v", false, false, false),
            key_event("v", true, false, true),
            key_event("v", true, true, false),
            key_event("c", true, false, false),
        ] {
            assert_eq!(
                current_folder_paste_key_action(&other, FocusSurface::NavigationPane),
                None
            );
        }
    }

    #[test]
    fn explorer_file_shortcuts_map_to_typed_actions_even_for_empty_folders() {
        let global = [
            ("a", true, ExplorerAction::SelectAllItems),
            ("i", true, ExplorerAction::InvertSelection),
            ("c", true, ExplorerAction::CopySelected),
            ("x", true, ExplorerAction::CutSelected),
            ("v", true, ExplorerAction::Paste),
            ("z", true, ExplorerAction::UndoCurrentFolder),
            ("y", true, ExplorerAction::RedoCurrentFolder),
            ("backspace", false, ExplorerAction::Up),
            ("f3", false, ExplorerAction::FocusSearch),
        ];
        for (key, control, expected) in global {
            assert_eq!(
                file_view_global_command_action(&key_event(key, control, false, false)),
                Some(expected)
            );
        }
        assert_eq!(
            file_view_global_command_action(&key_event("backspace", true, false, false)),
            None,
            "Ctrl+Backspace must not leave the folder"
        );
        assert_eq!(
            file_view_global_command_action(&key_event("left", false, true, false)),
            None,
            "Alt+Left stays on the window history-back binding"
        );

        let current = 7;
        assert_eq!(
            file_view_item_command_action(&key_event("enter", false, true, false), current),
            Some(ExplorerAction::ShowPropertiesSelected)
        );
        assert_eq!(
            file_view_item_command_action(&key_event("enter", true, false, false), current),
            Some(ExplorerAction::OpenItem {
                row_index: current,
                new_tab: true,
            })
        );
        assert_eq!(
            file_view_item_command_action(&key_event("space", true, false, false), current),
            Some(ExplorerAction::SelectAdditionalItem { row_index: current })
        );
        assert_eq!(
            file_view_item_command_action(&key_event("f2", false, false, false), current),
            Some(ExplorerAction::BeginRenameFocused)
        );
        assert_eq!(
            file_view_item_command_action(&key_event("delete", false, false, true), current),
            Some(ExplorerAction::RequestPermanentDelete)
        );
    }

    #[test]
    fn safe_mode_offer_is_removed_only_after_confirmation_observer_succeeds() {
        let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let failing_attempts = Arc::clone(&attempts);
        let mut root = ExplorerRoot::default();
        root.configure_safe_mode_offers(
            vec![SafeModeOfferV1 {
                presentation_token: 1,
                package_id: Some("example.plugin".to_owned()),
                primary_interface_namespace: Some(0x5345_0001),
                primary_interface_value: Some(7),
                operation: "RegistrarInProgress".to_owned(),
            }],
            Arc::new(move |_| {
                failing_attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Err("confirmation failed".to_owned())
            }),
        );
        root.confirm_safe_mode_offer(1);
        assert_eq!(root.safe_mode_offer_count(), 1);
        assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 1);

        root.configure_safe_mode_offers(root.safe_mode_offers.clone(), Arc::new(|_| Ok(())));
        root.confirm_safe_mode_offer(1);
        assert_eq!(root.safe_mode_offer_count(), 0);
    }

    #[test]
    fn safe_mode_defer_dismisses_only_the_prompt_without_confirmation() {
        let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let observed = Arc::clone(&attempts);
        let mut root = ExplorerRoot::default();
        root.configure_safe_mode_offers(
            vec![SafeModeOfferV1 {
                presentation_token: 1,
                package_id: Some("direct-5345001-0000000000000fa1".into()),
                primary_interface_namespace: Some(0x5345_0001),
                primary_interface_value: Some(4002),
                operation: "RegistrarInProgress".into(),
            }],
            Arc::new(move |_| {
                observed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            }),
        );
        root.safe_mode_details_expanded = true;
        root.defer_safe_mode_offer(1);
        assert_eq!(root.safe_mode_offer_count(), 0);
        assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert!(!root.safe_mode_details_expanded);
    }

    #[test]
    fn safe_mode_names_and_explanations_are_readable_and_localized() {
        let offer = SafeModeOfferV1 {
            presentation_token: 1,
            package_id: Some("direct-5345001-0000000000000fa1".into()),
            primary_interface_namespace: Some(0x5345_0001),
            primary_interface_value: Some(4002),
            operation: "RegistrarInProgress".into(),
        };
        for locale in [
            explorer_i18n::AppLocale::En,
            explorer_i18n::AppLocale::ZhTw,
            explorer_i18n::AppLocale::ZhCn,
        ] {
            let catalog = explorer_i18n::Catalog::new(locale);
            let name = super::safe_mode_extension_label(&offer, catalog);
            assert!(!name.contains("5345"));
            assert!(!name.starts_with("dialog-"));
            for key in [
                "dialog-safe-mode-unfinished-body",
                "dialog-safe-mode-unverified-body",
                "dialog-safe-mode-keep-disabled",
                "dialog-safe-mode-show-details",
                "dialog-confirm-reenable",
            ] {
                assert_ne!(catalog.t(key), key);
            }
        }
        assert_eq!(
            super::safe_mode_extension_label(
                &offer,
                explorer_i18n::Catalog::new(explorer_i18n::AppLocale::ZhTw)
            ),
            "檔案鎖定程序欄位"
        );
    }

    #[test]
    fn all_view_modes_have_clamped_spatial_keyboard_navigation() {
        for mode in explorer_model::ViewMode::ALL {
            let settings = explorer_model::ViewSettings {
                mode,
                ..explorer_model::ViewSettings::default()
            };
            assert_eq!(
                file_view_navigation_target(
                    &settings,
                    LayoutTokens::WINDOWS_11,
                    600.0,
                    4,
                    20,
                    "home"
                ),
                Some(0)
            );
            assert_eq!(
                file_view_navigation_target(
                    &settings,
                    LayoutTokens::WINDOWS_11,
                    600.0,
                    4,
                    20,
                    "end"
                ),
                Some(19)
            );
            let down = file_view_navigation_target(
                &settings,
                LayoutTokens::WINDOWS_11,
                600.0,
                4,
                20,
                "down",
            )
            .expect("down target");
            assert!(down > 4 && down < 20, "mode={mode:?} down={down}");
            assert_eq!(
                file_view_navigation_target(
                    &settings,
                    LayoutTokens::WINDOWS_11,
                    600.0,
                    19,
                    20,
                    "pagedown"
                ),
                Some(19)
            );
        }
        assert_eq!(
            file_view_navigation_target(
                &explorer_model::ViewSettings::default(),
                LayoutTokens::WINDOWS_11,
                600.0,
                0,
                0,
                "down"
            ),
            None
        );
    }

    #[test]
    fn icon_mode_down_arrow_uses_the_rendered_column_count() {
        let target = |mode, viewport_width| {
            let settings = explorer_model::ViewSettings {
                mode,
                ..explorer_model::ViewSettings::default()
            };
            file_view_navigation_target(
                &settings,
                LayoutTokens::WINDOWS_11,
                viewport_width,
                0,
                20,
                "down",
            )
        };
        assert_eq!(target(explorer_model::ViewMode::SmallIcons, 480.0), Some(2));
        assert_eq!(
            target(explorer_model::ViewMode::MediumIcons, 520.0),
            Some(4)
        );
        assert_eq!(target(explorer_model::ViewMode::LargeIcons, 600.0), Some(4));
    }

    #[test]
    fn windows_shell_texture_adapter_swaps_only_red_and_blue() {
        let mut pixels = vec![253, 212, 100, 255, 20, 40, 60, 80];
        prepare_shell_texture_pixels(&mut pixels);
        assert_eq!(pixels, [100, 212, 253, 255, 60, 40, 20, 80]);
    }

    #[test]
    fn texture_cache_is_lru_bounded_and_rejects_stale_association_or_overlay_results() {
        let mut cache = VisibleItemIconCache {
            capacity: 2,
            ..Default::default()
        };
        let texture = || {
            Arc::new(gpui::RenderImage::new(smallvec::SmallVec::<
                [image::Frame; 1],
            >::new()))
        };
        let key = |name: &str, generation| explorer_model::ShellIconKey {
            item_id: None,
            location: explorer_model::LocationDescriptor::file_system(format!(r"C:\{name}")),
            size_bucket: 20,
            dpi: 96,
            theme: explorer_model::ShellIconTheme::Light,
            association_generation: generation,
            overlay_generation: generation,
        };
        let first = key("first", 0);
        let second = key("second", 0);
        let third = key("third", 0);
        assert!(cache.insert(&first, texture()));
        assert!(cache.insert(&second, texture()));
        assert!(cache.get(&first).is_some());
        assert!(cache.insert(&third, texture()));
        assert!(cache.entries.contains_key(&first));
        assert!(!cache.entries.contains_key(&second));
        assert!(cache.entries.contains_key(&third));

        let current = key("first", 2);
        let stale = key("first", 1);
        assert!(cache.insert(&current, texture()));
        assert!(!cache.insert(&stale, texture()));
        let stale_overlay = explorer_model::ShellIconKey {
            association_generation: 3,
            overlay_generation: 1,
            ..current.clone()
        };
        assert!(!cache.insert(&stale_overlay, texture()));
        assert!(cache.entries.contains_key(&current));
        assert!(!cache.entries.contains_key(&first));

        cache.invalidate_environment(144, explorer_model::ShellIconTheme::Dark);
        assert!(cache.entries.is_empty());
    }

    #[test]
    fn a_late_shell_icon_cannot_restore_an_evicted_overlay_generation() {
        let mut root = ExplorerRoot::new(UiTokens::default());
        root.shell_icons.capacity = 1;
        let item = explorer_model::ShellItemId::from_provider_bytes(b"updated-icon").unwrap();
        let key = explorer_model::ShellIconKey {
            item_id: Some(item.clone()),
            location: explorer_model::LocationDescriptor::file_system(r"C:\updated-icon.txt"),
            size_bucket: 24,
            dpi: 96,
            theme: explorer_model::ShellIconTheme::Light,
            association_generation: root.icon_epochs.association(),
            overlay_generation: 7,
        };
        root.item_overlay_epochs
            .insert(item, key.overlay_generation);
        let load = |root: &mut ExplorerRoot, key| {
            let payload =
                explorer_model::ShellIconPayload::new(key, 1, 1, 4, vec![20, 40, 60, 255], None)
                    .unwrap();
            root.remember_loaded_shell_texture(
                &payload,
                super::shell_icon_texture(&payload).unwrap(),
            );
        };
        load(&mut root, key.clone());
        assert!(root.shell_icons.entries.contains_key(&key));
        let other = explorer_model::ShellIconKey {
            item_id: explorer_model::ShellItemId::from_provider_bytes(b"another-icon"),
            location: explorer_model::LocationDescriptor::file_system(r"C:\another-icon.txt"),
            overlay_generation: root.icon_epochs.overlay(),
            ..key.clone()
        };
        load(&mut root, other.clone());
        assert!(!root.shell_icons.by_location.contains_key(&key.location));
        let stale = explorer_model::ShellIconKey {
            overlay_generation: 6,
            ..key.clone()
        };
        load(&mut root, stale.clone());
        assert!(root.shell_icons.entries.contains_key(&other));
        assert!(!root.shell_icons.entries.contains_key(&stale));
        assert_eq!(root.shell_icons.stats().stale_rejections, 1);
        load(&mut root, key.clone());
        assert!(root.shell_icons.entries.contains_key(&key));
    }

    #[test]
    fn compressed_texture_cannot_replace_a_newer_generation() {
        let mut cache = VisibleItemIconCache::default();
        let texture = || {
            Arc::new(
                gpui::RenderImage::new_bc7_srgb(gpui::CompressedRaster {
                    kind: gpui::CompressedRasterKind::Icon,
                    width: 4,
                    height: 4,
                    padded_width: 4,
                    padded_height: 4,
                    row_pitch: 16,
                    blocks: Arc::from([0_u8; 16]),
                })
                .expect("valid compressed fixture"),
            )
        };
        let location = explorer_model::LocationDescriptor::file_system(r"C:\bc7-stale.png");
        let current = explorer_model::ShellIconKey {
            item_id: None,
            location: location.clone(),
            size_bucket: 20,
            dpi: 96,
            theme: explorer_model::ShellIconTheme::Light,
            association_generation: 9,
            overlay_generation: 9,
        };
        let stale = explorer_model::ShellIconKey {
            association_generation: 8,
            overlay_generation: 8,
            ..current.clone()
        };
        assert!(cache.insert(&current, texture()));
        assert!(!cache.insert(&stale, texture()));
        assert!(cache.entries.contains_key(&current));
        assert!(!cache.entries.contains_key(&stale));
        assert_eq!(cache.stats().stale_rejections, 1);
    }

    #[test]
    fn navigation_icon_lookup_survives_newer_file_view_key_replacing_exact_drive_key() {
        let mut cache = VisibleItemIconCache::default();
        let location = explorer_model::LocationDescriptor::file_system(r"C:\");
        let exact = crate::navigation_pane::shell_icon_key(
            &location,
            explorer_model::ShellIconTheme::Light,
            96,
        );
        let newer = explorer_model::ShellIconKey {
            item_id: Some(
                explorer_model::ShellItemId::from_provider_bytes([0x43])
                    .expect("stable C drive identity"),
            ),
            association_generation: 4,
            overlay_generation: 2,
            ..exact.clone()
        };
        let texture = Arc::new(gpui::RenderImage::new(smallvec::SmallVec::<
            [image::Frame; 1],
        >::new()));
        assert!(cache.insert(&exact, Arc::clone(&texture)));
        assert!(cache.insert(&newer, Arc::clone(&texture)));
        assert!(cache.entries.contains_key(&exact));
        cache.entries.remove(&exact);

        let (resolved_key, resolved_texture) = cache
            .get_compatible_navigation_icon(&location, explorer_model::ShellIconTheme::Light, 96)
            .expect("newer compatible drive icon remains available to navigation");
        assert_eq!(resolved_key, newer);
        assert!(Arc::ptr_eq(&resolved_texture, &texture));
    }

    #[test]
    fn shared_base_cache_is_bounded_and_returns_the_same_arc_texture() {
        let mut cache = BaseIconCache::default();
        let texture = Arc::new(gpui::RenderImage::new(smallvec::SmallVec::<
            [image::Frame; 1],
        >::new()));
        let key = explorer_model::BaseIconKey {
            class: explorer_model::BaseIconClass::Extension("jpg".to_owned()),
            size_bucket: 20,
            dpi: 96,
            theme: explorer_model::ShellIconTheme::Light,
            association_epoch: 1,
        };
        cache.insert(key.clone(), Arc::clone(&texture), 7);
        let first = cache.get(&key).expect("shared texture");
        let second = cache.get(&key).expect("shared texture");
        assert!(Arc::ptr_eq(&first, &second));
        assert!(cache.entries.len() <= super::BASE_ICON_CACHE_CAPACITY);
        assert!(cache.current_bytes <= cache.byte_budget);
    }

    #[test]
    fn maximum_folder_icon_prefers_exact_then_largest_compatible_shell_texture() {
        let texture = || {
            Arc::new(gpui::RenderImage::new(smallvec::SmallVec::<
                [image::Frame; 1],
            >::new()))
        };
        let item_id = explorer_model::ShellItemId::from_provider_bytes([0x51]).unwrap();
        let requested = explorer_model::ShellIconKey {
            item_id: Some(item_id.clone()),
            location: explorer_model::LocationDescriptor::file_system(r"D:\fixture\folder"),
            size_bucket: 512,
            dpi: 96,
            theme: explorer_model::ShellIconTheme::Light,
            association_generation: 7,
            overlay_generation: 3,
        };
        let smaller = explorer_model::ShellIconKey {
            size_bucket: 256,
            ..requested.clone()
        };
        let smallest = explorer_model::ShellIconKey {
            size_bucket: 96,
            ..requested.clone()
        };
        let incompatible = explorer_model::ShellIconKey {
            size_bucket: 384,
            theme: explorer_model::ShellIconTheme::Dark,
            ..requested.clone()
        };
        let largest_texture = texture();
        let exact_texture = texture();
        let mut cache = VisibleItemIconCache::default();
        assert!(cache.insert(&smallest, texture()));
        assert!(cache.insert(&smaller, Arc::clone(&largest_texture)));
        assert!(cache.insert(&incompatible, texture()));
        let selected = cache
            .get_compatible_file_icon(&requested)
            .expect("largest compatible Shell pixels");
        assert!(Arc::ptr_eq(&selected, &largest_texture));

        assert!(cache.insert(&requested, Arc::clone(&exact_texture)));
        let selected = cache
            .get_compatible_file_icon(&requested)
            .expect("exact Shell pixels");
        assert!(Arc::ptr_eq(&selected, &exact_texture));

        let wrong_context = explorer_model::ShellIconKey {
            dpi: 144,
            ..requested
        };
        assert!(cache.get_compatible_file_icon(&wrong_context).is_none());
    }

    #[test]
    fn maximum_folder_icon_uses_largest_compatible_shared_base_texture() {
        let key = explorer_model::BaseIconKey {
            class: explorer_model::BaseIconClass::Folder,
            size_bucket: 512,
            dpi: 96,
            theme: explorer_model::ShellIconTheme::Light,
            association_epoch: 4,
        };
        let smaller = explorer_model::BaseIconKey {
            size_bucket: 256,
            ..key.clone()
        };
        let incompatible = explorer_model::BaseIconKey {
            size_bucket: 384,
            association_epoch: 3,
            ..key.clone()
        };
        let selected_texture = Arc::new(gpui::RenderImage::new(smallvec::SmallVec::<
            [image::Frame; 1],
        >::new()));
        let mut cache = BaseIconCache::default();
        cache.insert(smaller, Arc::clone(&selected_texture), 11);
        cache.insert(
            incompatible,
            Arc::new(gpui::RenderImage::new(smallvec::SmallVec::<
                [image::Frame; 1],
            >::new())),
            12,
        );
        let selected = cache
            .get_compatible(&key)
            .expect("largest current-context folder base");
        assert!(Arc::ptr_eq(&selected, &selected_texture));
    }

    #[test]
    fn maximum_folder_icon_failed_exact_base_keeps_bounded_real_item_request_eligible() {
        let service = Arc::new(RecordingService::default());
        let mut root = ExplorerRoot {
            service: Some(service.clone()),
            ..ExplorerRoot::default()
        };
        root.state
            .set_view_mode(explorer_model::ViewMode::ExtraLargeIcons);
        root.state.zoom_view(1);
        root.state.zoom_view(1);
        let entry = explorer_model::FileEntry {
            id: explorer_model::ShellItemId::from_provider_bytes([0x52]).unwrap(),
            location: explorer_model::LocationDescriptor::file_system(r"D:\fixture\folder"),
            display_name: "folder".to_owned(),
            is_container: true,
            metadata: explorer_model::FileEntryMetadata::default(),
        };
        let tab = root.state.tabs().active_tab();
        let context = explorer_model::RequestContext::new(tab.id, tab.generation);
        let presentation = crate::navigation_pane::file_icon_key_for_size(
            &entry,
            explorer_model::ShellIconTheme::Light,
            96,
            512,
        );
        let failed_base = explorer_model::base_icon_key(
            &entry,
            presentation.size_bucket,
            96,
            explorer_model::ShellIconTheme::Light,
            root.icon_epochs.association(),
        );
        root.failed_base_icons.insert(failed_base);

        root.submit_file_icon_loads(&context, &[entry]);
        let commands = service.0.lock().unwrap();
        assert!(commands.iter().any(|command| matches!(
            command,
            explorer_model::ExplorerCommand::LoadShellIcon { key, .. }
                if key.item_id.is_some() && key.size_bucket == 512
        )));
        assert_eq!(
            commands
                .iter()
                .filter(|command| matches!(
                    command,
                    explorer_model::ExplorerCommand::LoadShellIcon { key, .. }
                        if key.item_id.is_some()
                ))
                .count(),
            1
        );
    }

    #[test]
    fn thumbnail_edge_fit_provenance_survives_snapshot_and_shell_replacement_is_conservative() {
        let mut root = ExplorerRoot::default();
        root.state
            .set_view_mode(explorer_model::ViewMode::ExtraLargeIcons);
        root.state.zoom_view(1);
        root.state.zoom_view(1);
        let entry = explorer_model::FileEntry {
            id: explorer_model::ShellItemId::from_provider_bytes([0x53]).unwrap(),
            location: explorer_model::LocationDescriptor::file_system(r"D:\fixture\photo.jpg"),
            display_name: "photo.jpg".to_owned(),
            is_container: false,
            metadata: explorer_model::FileEntryMetadata::default(),
        };
        let logical_size = crate::navigation_pane::view_icon_logical_size_for_settings(
            &root.state.view_settings(),
        );
        let mut cache_key = super::file_icon_cache_key(
            &entry,
            explorer_model::ShellIconTheme::Light,
            root.shell_icon_dpi,
            logical_size,
            root.icon_epochs.association(),
        );
        cache_key.overlay_generation = root.icon_epochs.overlay();
        let presentation_key = crate::navigation_pane::file_icon_key_for_size(
            &entry,
            explorer_model::ShellIconTheme::Light,
            root.shell_icon_dpi,
            logical_size,
        );
        let texture = || {
            Arc::new(gpui::RenderImage::new(smallvec::SmallVec::<
                [image::Frame; 1],
            >::new()))
        };

        assert!(root.shell_icons.insert_thumbnail(&cache_key, texture()));
        let thumbnail_snapshot = root.navigation_icon_snapshot(std::slice::from_ref(&entry));
        assert!(thumbnail_snapshot.textures.contains_key(&presentation_key));
        assert!(
            thumbnail_snapshot
                .thumbnail_keys
                .contains(&presentation_key)
        );

        assert!(root.shell_icons.insert(&cache_key, texture()));
        let shell_snapshot = root.navigation_icon_snapshot(std::slice::from_ref(&entry));
        assert!(shell_snapshot.textures.contains_key(&presentation_key));
        assert!(!shell_snapshot.thumbnail_keys.contains(&presentation_key));
    }

    #[derive(Default)]
    struct RecordingService(Mutex<Vec<explorer_model::ExplorerCommand>>);

    struct OverloadedService;

    impl explorer_model::ExplorerService for OverloadedService {
        fn submit(
            &self,
            _command: explorer_model::ExplorerCommand,
        ) -> Result<(), explorer_model::ExplorerServiceError> {
            Err(explorer_model::ExplorerServiceError::Overloaded)
        }

        fn try_recv(
            &self,
        ) -> Result<Option<explorer_model::ExplorerEvent>, explorer_model::ExplorerServiceError>
        {
            Ok(None)
        }
    }

    fn preview_fixture_root() -> (ExplorerRoot, Vec<explorer_model::FileEntry>) {
        let service = Arc::new(RecordingService::default());
        let mut root = ExplorerRoot {
            service: Some(service),
            ..ExplorerRoot::default()
        };
        let command = root
            .state
            .begin_active_location_load()
            .expect("preview fixture load");
        let context = command.context().expect("preview context").clone();
        assert_eq!(
            root.state
                .apply_service_event(explorer_model::ExplorerEvent::LocationResolved {
                    context: context.clone(),
                    metadata: explorer_model::LocationMetadata {
                        descriptor: explorer_model::LocationDescriptor::file_system(r"C:\preview"),
                        display_title: "preview".to_owned(),
                        can_go_up: true,
                        can_write: true,
                    },
                }),
            explorer_model::WindowEventOutcome::Applied
        );
        let entries = [(1, "first.jpg"), (2, "second.png"), (3, "unsupported.pdf")]
            .into_iter()
            .map(|(id, name)| explorer_model::FileEntry {
                id: explorer_model::ShellItemId::from_provider_bytes([id]).expect("preview id"),
                display_name: name.to_owned(),
                location: explorer_model::LocationDescriptor::file_system(format!(
                    r"C:\preview\{name}"
                )),
                is_container: false,
                metadata: explorer_model::FileEntryMetadata::default(),
            })
            .collect::<Vec<_>>();
        assert_eq!(
            root.state
                .apply_service_event(explorer_model::ExplorerEvent::DirectoryBatch {
                    context: context.clone(),
                    entries: entries.clone(),
                }),
            explorer_model::WindowEventOutcome::Applied
        );
        let _ = root
            .state
            .apply_service_event(explorer_model::ExplorerEvent::DirectoryFinished { context });
        root.state.toggle_preview_pane();
        (root, entries)
    }

    #[test]
    fn selected_image_preview_handles_loading_cache_corrupt_unsupported_multiple_and_stale_selection()
     {
        let (mut root, entries) = preview_fixture_root();
        assert!(root.state.select_row(0));
        root.synchronize_preview_thumbnail(Some(&entries[0]));
        let first_key = root.preview_thumbnail_key.clone().expect("loading key");
        assert!(root.preview_texture.is_none());
        assert!(!root.preview_thumbnail_failed);
        assert!(root.pending_thumbnail_keys.contains(&first_key));

        assert!(root.state.select_row_additive(1));
        root.synchronize_preview_thumbnail(None);
        assert!(root.preview_thumbnail_key.is_none());
        assert!(!root.pending_thumbnail_keys.contains(&first_key));

        root.state.clear_selection();
        assert!(root.state.select_row(2));
        root.synchronize_preview_thumbnail(Some(&entries[2]));
        assert!(root.preview_thumbnail_key.is_none());
        assert!(root.preview_texture.is_none());

        let corrupt = explorer_model::ThumbnailPixels {
            width: 2,
            height: 2,
            stride: 8,
            bytes: vec![0; 3],
        };
        assert!(thumbnail_texture(&corrupt).is_none());

        root.state.clear_selection();
        assert!(root.state.select_row(0));
        root.synchronize_preview_thumbnail(Some(&entries[0]));
        let cached_key = root.preview_thumbnail_key.clone().expect("cache key");
        root.synchronize_preview_thumbnail(None);
        let pixels = explorer_model::ThumbnailPixels {
            width: 2,
            height: 1,
            stride: 8,
            bytes: vec![0, 0, 255, 255, 0, 255, 0, 255],
        };
        assert_eq!(
            root.thumbnail_memory_cache
                .insert(cached_key.clone(), Arc::new(pixels)),
            explorer_jobs::CacheInsertOutcome::Inserted
        );
        root.synchronize_preview_thumbnail(Some(&entries[0]));
        assert!(root.preview_texture.is_some());
        assert!(!root.preview_thumbnail_failed);

        root.state.clear_selection();
        assert!(root.state.select_row(1));
        root.synchronize_preview_thumbnail(Some(&entries[1]));
        let second_key = root.preview_thumbnail_key.clone().expect("replacement key");
        assert_ne!(first_key.item_id, second_key.item_id);
        assert_eq!(second_key.item_id, entries[1].id);
        assert!(root.preview_texture.is_none());
    }

    #[test]
    #[cfg_attr(
        not(windows),
        ignore = "Windows path/platform semantics; Linux port tracked in docs/linux"
    )]
    fn column_integrated_image_preview_publishes_a_fitted_texture_and_drops_stale_pixels() {
        use crate::column_view::{
            ColumnHandlerPhase, ColumnPreviewRoute, column_handler_phase, integrated_preview_frame,
            preview_content_slot,
        };

        let (mut root, entries) = preview_fixture_root();
        root.state
            .set_drive_kind('C', explorer_model::DriveKind::Fixed);
        root.state.set_view_mode(explorer_model::ViewMode::Columns);
        root.state.ensure_column_branch();
        let column = root
            .state
            .column_strip_model()
            .expect("column strip")
            .active;
        let photo = &entries[0];
        assert!(
            root.state
                .activate_column_item(
                    column,
                    photo.id.clone(),
                    photo.location.clone(),
                    false,
                    false,
                    false,
                )
                .is_none()
        );
        root.synchronize_preview_thumbnail(Some(photo));
        let key = root
            .preview_thumbnail_key
            .clone()
            .expect("column jpeg schedules a thumbnail");
        assert!(root.preview_texture.is_none());
        root.synchronize_preview_thumbnail(None);
        let pixels = explorer_model::ThumbnailPixels {
            width: 400,
            height: 200,
            stride: 1600,
            bytes: vec![255; 400 * 200 * 4],
        };
        assert_eq!(
            root.thumbnail_memory_cache.insert(key, Arc::new(pixels)),
            explorer_jobs::CacheInsertOutcome::Inserted
        );
        root.synchronize_preview_thumbnail(Some(photo));
        let texture = root
            .preview_texture
            .clone()
            .expect("cached jpeg becomes the integrated preview texture");
        assert!(!root.preview_thumbnail_failed);
        let size = texture.size(0);
        let (slot_width, slot_height) = preview_content_slot(360.0, 480.0);
        let frame = integrated_preview_frame(
            ColumnPreviewRoute::ImageThumbnail,
            u32::from(size.width),
            u32::from(size.height),
            true,
            false,
            ColumnHandlerPhase::Inactive,
            slot_width,
            slot_height,
        );
        assert!(frame.show_image);
        assert!(!frame.host_handler);
        assert_eq!(frame.status_id, "chrome-preview-image-loaded");
        assert!(frame.image_width <= slot_width && frame.image_height <= slot_height);
        assert!((frame.image_width / frame.image_height - 2.0).abs() < 0.02);

        let replacement = &entries[1];
        assert!(
            root.state
                .activate_column_item(
                    column,
                    replacement.id.clone(),
                    replacement.location.clone(),
                    false,
                    false,
                    false,
                )
                .is_none()
        );
        root.synchronize_preview_thumbnail(Some(replacement));
        assert!(
            root.preview_texture.is_none(),
            "selecting a different image clears the previous texture before its replacement arrives"
        );
        assert_eq!(
            root.preview_thumbnail_key.as_ref().map(|key| &key.item_id),
            Some(&replacement.id)
        );
        let cleared = integrated_preview_frame(
            ColumnPreviewRoute::ImageThumbnail,
            400,
            200,
            false,
            false,
            ColumnHandlerPhase::Inactive,
            slot_width,
            slot_height,
        );
        assert!(!cleared.show_image);
        assert_eq!(cleared.status_id, "status-preview-loading");

        let notes = &entries[2];
        assert!(
            root.state
                .activate_column_item(
                    column,
                    notes.id.clone(),
                    notes.location.clone(),
                    false,
                    false,
                    false,
                )
                .is_none()
        );
        root.synchronize_preview_thumbnail(Some(notes));
        assert!(root.preview_texture.is_none());
        assert!(root.preview_thumbnail_key.is_none());
        root.preview_host_boundary = Some((101, 12, 24, 280, 180, 96));
        root.synchronize_preview_handler(Some(notes));
        let handler = integrated_preview_frame(
            ColumnPreviewRoute::PreviewHandler,
            0,
            0,
            false,
            root.preview_thumbnail_failed,
            column_handler_phase(root.preview_coordinator.lifecycle()),
            slot_width,
            slot_height,
        );
        assert!(!handler.show_image);
        assert!(handler.host_handler);
        assert_ne!(
            handler.status_id, "column-preview-folder",
            "a document must not be described as a folder"
        );
        assert_ne!(handler.status_id, "column-preview-offline");
    }

    #[test]
    #[cfg_attr(
        not(windows),
        ignore = "Windows path/platform semantics; Linux port tracked in docs/linux"
    )]
    fn column_view_selection_change_drops_stale_image_and_skips_offline_hydration() {
        let (mut root, entries) = preview_fixture_root();
        root.state
            .set_drive_kind('C', explorer_model::DriveKind::Fixed);
        root.state.set_view_mode(explorer_model::ViewMode::Columns);
        root.state.ensure_column_branch();
        let column = root
            .state
            .column_strip_model()
            .expect("column strip")
            .active;
        let photo = entries[0].clone();
        let second = entries[1].clone();
        let notes = entries[2].clone();
        assert!(
            root.state
                .activate_column_item(
                    column,
                    photo.id.clone(),
                    photo.location.clone(),
                    false,
                    false,
                    false,
                )
                .is_none()
        );
        root.synchronize_integrated_preview();
        let key = root.preview_thumbnail_key.clone().expect("jpeg schedules");
        root.preview_thumbnail_key = None;
        let pixels = explorer_model::ThumbnailPixels {
            width: 4,
            height: 2,
            stride: 16,
            bytes: vec![255; 4 * 2 * 4],
        };
        assert_eq!(
            root.thumbnail_memory_cache.insert(key, Arc::new(pixels)),
            explorer_jobs::CacheInsertOutcome::Inserted
        );
        root.synchronize_integrated_preview();
        assert!(root.preview_texture.is_some());

        assert!(
            root.state
                .activate_column_item(
                    column,
                    second.id.clone(),
                    second.location.clone(),
                    false,
                    false,
                    true,
                )
                .is_none()
        );
        root.synchronize_integrated_preview();
        assert!(root.preview_texture.is_none());
        assert!(root.preview_thumbnail_key.is_none());
        assert!(matches!(
            root.preview_coordinator.lifecycle(),
            explorer_model::PreviewLifecycle::Fallback { .. }
                | explorer_model::PreviewLifecycle::Idle
                | explorer_model::PreviewLifecycle::Closed
        ));

        root.state.clear_selection();
        root.synchronize_integrated_preview();
        assert!(root.preview_texture.is_none());
        assert!(root.state.integrated_preview_entry().is_none());

        assert!(
            root.state
                .activate_column_item(
                    column,
                    notes.id.clone(),
                    notes.location.clone(),
                    false,
                    false,
                    false,
                )
                .is_none()
        );
        root.synchronize_integrated_preview();
        assert!(root.preview_thumbnail_key.is_none());
        root.preview_host_boundary = Some((7, 0, 0, 200, 120, 96));
        root.synchronize_integrated_preview();
        assert!(
            root.preview_texture.is_none(),
            "a document must not keep the previous image"
        );

        let mut offline = photo.clone();
        offline.metadata.filesystem_attributes = 0x1000;
        assert!(
            root.state
                .activate_column_item(
                    column,
                    offline.id.clone(),
                    offline.location.clone(),
                    false,
                    false,
                    false,
                )
                .is_none()
        );
        root.synchronize_preview_thumbnail(Some(&offline));
        root.synchronize_preview_handler(Some(&offline));
        assert!(
            root.preview_thumbnail_key.is_none(),
            "offline placeholders are not hydrated"
        );
        assert!(root.preview_texture.is_none());
        assert!(matches!(
            root.preview_coordinator.lifecycle(),
            explorer_model::PreviewLifecycle::Fallback { .. }
                | explorer_model::PreviewLifecycle::Idle
                | explorer_model::PreviewLifecycle::Closed
        ));
    }

    #[test]
    fn preview_host_selection_boundary_resize_and_unload_use_typed_generation_commands() {
        let (mut root, entries) = preview_fixture_root();
        let service = Arc::new(RecordingService::default());
        root.service = Some(service.clone());
        root.preview_coordinator = explorer_jobs::PreviewCoordinator::new(Duration::ZERO);
        root.preview_host_boundary = Some((101, 20, 30, 320, 240, 144));
        root.state.clear_selection();
        assert!(root.state.select_row(2));
        root.synchronize_preview_handler(Some(&entries[2]));
        root.poll_preview_handler();

        let generation = service
            .0
            .lock()
            .expect("commands")
            .iter()
            .find_map(|command| match command {
                explorer_model::ExplorerCommand::PreviewHost {
                    command:
                        explorer_model::PreviewHostCommand::Start {
                            parent_window,
                            bounds,
                            ..
                        },
                    ..
                } => {
                    assert_eq!(*parent_window, 101);
                    assert_eq!(bounds.width_physical, 320);
                    assert_eq!(bounds.dpi, 144);
                    Some(bounds.generation)
                }
                _ => None,
            })
            .expect("typed preview start");
        root.apply_preview_host_terminal(&explorer_model::PreviewHostTerminal::Ready {
            generation,
            mode: explorer_model::PreviewInitializationMode::File,
        });

        root.state.clear_selection();
        assert!(root.state.select_row(0));
        root.synchronize_preview_handler(Some(&entries[0]));
        root.apply_preview_host_terminal(&explorer_model::PreviewHostTerminal::Failed {
            generation,
            error: explorer_model::PreviewHostError::Crash,
        });
        assert!(
            !root.preview_thumbnail_failed,
            "a superseded preview terminal cannot mark the replacement selection failed"
        );
        assert!(
            service
                .0
                .lock()
                .expect("commands")
                .iter()
                .any(|command| matches!(
                    command,
                    explorer_model::ExplorerCommand::PreviewHost {
                        command: explorer_model::PreviewHostCommand::Unload { generation: value },
                        ..
                    } if *value == generation
                ))
        );
    }

    #[test]
    fn preview_host_accelerator_key_mapping_is_bounded_to_win32_virtual_keys() {
        assert_eq!(super::preview_virtual_key("a"), Some(u32::from(b'A')));
        assert_eq!(super::preview_virtual_key("left"), Some(0x25));
        assert_eq!(super::preview_virtual_key("f12"), Some(0x7B));
        assert_eq!(super::preview_virtual_key("unknown"), None);
    }

    fn preview_key(key: &str, control: bool, alt: bool) -> gpui::KeyDownEvent {
        gpui::KeyDownEvent {
            keystroke: gpui::Keystroke {
                modifiers: gpui::Modifiers {
                    control,
                    alt,
                    ..gpui::Modifiers::default()
                },
                key: key.to_owned(),
                key_char: None,
            },
            is_held: false,
            prefer_character_input: false,
        }
    }

    fn recorded_preview_commands(
        service: &RecordingService,
    ) -> Vec<explorer_model::ExplorerCommand> {
        service.0.lock().expect("preview commands").clone()
    }

    fn latest_preview_start(
        commands: &[explorer_model::ExplorerCommand],
    ) -> explorer_model::PreviewHostBounds {
        commands
            .iter()
            .rev()
            .find_map(|command| match command {
                explorer_model::ExplorerCommand::PreviewHost {
                    command: explorer_model::PreviewHostCommand::Start { bounds, .. },
                    ..
                } => Some(*bounds),
                _ => None,
            })
            .expect("preview start")
    }

    fn preview_command_count(
        commands: &[explorer_model::ExplorerCommand],
        predicate: impl Fn(&explorer_model::PreviewHostCommand) -> bool,
    ) -> usize {
        commands
            .iter()
            .filter(|command| match command {
                explorer_model::ExplorerCommand::PreviewHost { command, .. } => predicate(command),
                _ => false,
            })
            .count()
    }

    #[test]
    #[cfg_attr(
        not(windows),
        ignore = "Windows path/platform semantics; Linux port tracked in docs/linux"
    )]
    fn column_preview_handler_bounds_follow_resize_and_dpi_and_accelerators_stay_scoped() {
        let (mut root, entries) = preview_fixture_root();
        let service = Arc::new(RecordingService::default());
        root.service = Some(service.clone());
        root.preview_coordinator = explorer_jobs::PreviewCoordinator::new(Duration::ZERO);
        root.state
            .set_drive_kind('C', explorer_model::DriveKind::Fixed);
        root.state.set_view_mode(explorer_model::ViewMode::Columns);
        root.state.ensure_column_branch();
        let column = root
            .state
            .column_strip_model()
            .expect("column strip")
            .active;
        let notes = &entries[2];
        assert!(
            root.state
                .activate_column_item(
                    column,
                    notes.id.clone(),
                    notes.location.clone(),
                    false,
                    false,
                    false,
                )
                .is_none()
        );
        root.synchronize_preview_handler(Some(notes));
        assert!(
            matches!(
                root.preview_coordinator.lifecycle(),
                explorer_model::PreviewLifecycle::Debouncing { .. }
            ),
            "a missing host rectangle must not fail the preview before layout"
        );
        root.poll_preview_handler();
        assert!(matches!(
            root.preview_coordinator.lifecycle(),
            explorer_model::PreviewLifecycle::Debouncing { .. }
        ));
        root.preview_host_boundary = Some((101, 40, 80, 280, 360, 96));
        root.poll_preview_handler();
        let started = latest_preview_start(&recorded_preview_commands(&service));
        assert_eq!(started.left_physical, 40);
        assert_eq!(started.width_physical, 280);
        assert_eq!(started.dpi, 96);
        root.apply_preview_host_terminal(&explorer_model::PreviewHostTerminal::Ready {
            generation: started.generation,
            mode: explorer_model::PreviewInitializationMode::File,
        });

        let before_resize = recorded_preview_commands(&service).len();
        root.apply_preview_host_boundary(101, 20, 80, 360, 340, 96);
        root.apply_preview_host_boundary(101, 20, 80, 360, 340, 96);
        root.apply_preview_host_boundary(101, 30, 90, 360, 340, 144);
        let commands = recorded_preview_commands(&service);
        let updates = commands[before_resize..]
            .iter()
            .filter_map(|command| match command {
                explorer_model::ExplorerCommand::PreviewHost {
                    command: explorer_model::PreviewHostCommand::SetBounds(bounds),
                    ..
                } => Some(*bounds),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(updates.len(), 2, "an unchanged rectangle is not resent");
        assert_eq!(updates[0].width_physical, 360);
        assert_eq!(updates[0].dpi, 96);
        assert_eq!(updates[1].left_physical, 30);
        assert_eq!(updates[1].dpi, 144);
        assert_eq!(updates[1].generation, started.generation);

        root.state.focus(FocusSurface::FileView);
        assert!(!root.forward_preview_accelerator(&preview_key("a", false, false)));
        root.state.focus(FocusSurface::PreviewPane);
        assert!(!root.forward_preview_accelerator(&preview_key("p", false, true)));
        assert!(!root.forward_preview_accelerator(&preview_key("l", true, false)));
        assert!(!root.forward_preview_accelerator(&preview_key("tab", false, false)));
        assert!(root.forward_preview_accelerator(&preview_key("a", false, false)));
        assert!(
            recorded_preview_commands(&service)
                .iter()
                .any(|command| matches!(
                    command,
                    explorer_model::ExplorerCommand::PreviewHost {
                        command: explorer_model::PreviewHostCommand::Accelerator {
                            virtual_key: key,
                            ..
                        },
                        ..
                    } if *key == u32::from(b'A')
                ))
        );
        assert_eq!(
            preview_command_count(&recorded_preview_commands(&service), |command| {
                matches!(
                    command,
                    explorer_model::PreviewHostCommand::Accelerator { .. }
                )
            }),
            1,
            "Alt+P, Ctrl+L, and Tab stay with the app"
        );
    }

    #[test]
    #[cfg_attr(
        not(windows),
        ignore = "Windows path/platform semantics; Linux port tracked in docs/linux"
    )]
    fn column_preview_handler_unloads_for_toggle_selection_tab_and_mode_and_recovers_after_timeout()
    {
        let (mut root, entries) = preview_fixture_root();
        let service = Arc::new(RecordingService::default());
        root.service = Some(service.clone());
        root.preview_coordinator = explorer_jobs::PreviewCoordinator::new(Duration::ZERO);
        root.preview_host_boundary = Some((101, 40, 80, 280, 360, 96));
        root.state
            .set_drive_kind('C', explorer_model::DriveKind::Fixed);
        root.state.set_view_mode(explorer_model::ViewMode::Columns);
        root.state.ensure_column_branch();
        let column = root
            .state
            .column_strip_model()
            .expect("column strip")
            .active;
        let notes = entries[2].clone();
        let photo = entries[0].clone();
        let activate = |root: &mut ExplorerRoot, entry: &explorer_model::FileEntry| {
            assert!(
                root.state
                    .activate_column_item(
                        column,
                        entry.id.clone(),
                        entry.location.clone(),
                        false,
                        false,
                        false,
                    )
                    .is_none()
            );
            root.synchronize_preview_handler(Some(entry));
        };
        activate(&mut root, &notes);
        root.poll_preview_handler();
        let generation = latest_preview_start(&recorded_preview_commands(&service)).generation;
        root.apply_preview_host_terminal(&explorer_model::PreviewHostTerminal::Ready {
            generation,
            mode: explorer_model::PreviewInitializationMode::File,
        });

        activate(&mut root, &photo);
        assert!(
            preview_command_count(&recorded_preview_commands(&service), |command| {
                matches!(
                    command,
                    explorer_model::PreviewHostCommand::Unload { generation: value }
                        if *value == generation
                )
            }) >= 1,
            "leaving the document unloads its handler"
        );
        root.apply_preview_host_terminal(&explorer_model::PreviewHostTerminal::Unloaded {
            generation,
        });
        assert!(
            !matches!(
                root.preview_coordinator.lifecycle(),
                explorer_model::PreviewLifecycle::Visible { .. }
                    | explorer_model::PreviewLifecycle::Loading { .. }
            ),
            "an image selection must not keep the document handler"
        );

        service.0.lock().expect("commands").clear();
        activate(&mut root, &notes);
        root.poll_preview_handler();
        let recovered = latest_preview_start(&recorded_preview_commands(&service)).generation;
        assert_ne!(recovered, generation);
        root.apply_preview_host_terminal(&explorer_model::PreviewHostTerminal::Failed {
            generation: recovered,
            error: explorer_model::PreviewHostError::Timeout(
                explorer_model::PreviewOperation::Render,
            ),
        });
        assert!(root.preview_thumbnail_failed);
        assert!(matches!(
            root.preview_coordinator.lifecycle(),
            explorer_model::PreviewLifecycle::Failed { .. }
        ));

        activate(&mut root, &photo);
        service.0.lock().expect("commands").clear();
        activate(&mut root, &notes);
        root.poll_preview_handler();
        let after_timeout = latest_preview_start(&recorded_preview_commands(&service)).generation;
        assert_ne!(after_timeout, recovered);
        root.apply_preview_host_terminal(&explorer_model::PreviewHostTerminal::Ready {
            generation: after_timeout,
            mode: explorer_model::PreviewInitializationMode::File,
        });
        assert!(!root.preview_thumbnail_failed);

        let before_toggle = recorded_preview_commands(&service).len();
        root.state.toggle_preview_pane();
        root.synchronize_preview_handler(Some(&notes));
        assert!(root.preview_host_boundary.is_none());
        assert!(
            recorded_preview_commands(&service)[before_toggle..]
                .iter()
                .any(|command| matches!(
                    command,
                    explorer_model::ExplorerCommand::PreviewHost {
                        command: explorer_model::PreviewHostCommand::Unload {
                            generation: value
                        },
                        ..
                    } if *value == after_timeout
                ))
        );
        root.apply_preview_host_terminal(&explorer_model::PreviewHostTerminal::Unloaded {
            generation: after_timeout,
        });
        assert!(matches!(
            root.preview_coordinator.lifecycle(),
            explorer_model::PreviewLifecycle::Closed
        ));
        root.state.toggle_preview_pane();
        root.preview_host_boundary = Some((101, 48, 88, 300, 320, 120));
        root.synchronize_preview_handler(Some(&notes));
        root.poll_preview_handler();
        let reopened = latest_preview_start(&recorded_preview_commands(&service));
        assert_eq!(reopened.width_physical, 300);
        assert_eq!(reopened.dpi, 120);
        assert_ne!(reopened.generation, after_timeout);
        root.apply_preview_host_terminal(&explorer_model::PreviewHostTerminal::Ready {
            generation: reopened.generation,
            mode: explorer_model::PreviewInitializationMode::File,
        });

        let first = root.state.tabs().active_tab_id();
        let _second = root.state.new_tab();
        root.synchronize_preview_handler(None);
        assert!(
            recorded_preview_commands(&service)
                .iter()
                .any(|command| matches!(
                    command,
                    explorer_model::ExplorerCommand::PreviewHost {
                        command: explorer_model::PreviewHostCommand::Unload {
                            generation: value
                        },
                        ..
                    } if *value == reopened.generation
                )),
            "switching tabs unloads the integrated handler"
        );
        root.apply_preview_host_terminal(&explorer_model::PreviewHostTerminal::Unloaded {
            generation: reopened.generation,
        });
        assert!(root.state.activate_tab(first));
        root.preview_host_boundary = Some((101, 48, 88, 300, 320, 120));
        root.synchronize_preview_handler(Some(&notes));
        root.poll_preview_handler();
        let restored = latest_preview_start(&recorded_preview_commands(&service)).generation;
        assert_ne!(restored, reopened.generation);
        root.apply_preview_host_terminal(&explorer_model::PreviewHostTerminal::Ready {
            generation: restored,
            mode: explorer_model::PreviewInitializationMode::File,
        });

        root.state.toggle_details_pane();
        root.state.set_view_mode(explorer_model::ViewMode::Details);
        assert!(!root.state.column_preview_open());
        root.synchronize_preview_handler(Some(&notes));
        assert!(root.preview_host_boundary.is_none());
        assert!(
            recorded_preview_commands(&service)
                .iter()
                .any(|command| matches!(
                    command,
                    explorer_model::ExplorerCommand::PreviewHost {
                        command: explorer_model::PreviewHostCommand::Unload {
                            generation: value
                        },
                        ..
                    } if *value == restored
                )),
            "leaving Columns when the ordinary preview pane is closed unloads the handler"
        );
        root.apply_preview_host_terminal(&explorer_model::PreviewHostTerminal::Failed {
            generation: restored,
            error: explorer_model::PreviewHostError::Crash,
        });
        assert!(
            matches!(
                root.preview_coordinator.lifecycle(),
                explorer_model::PreviewLifecycle::Closed
                    | explorer_model::PreviewLifecycle::Failed { .. }
                    | explorer_model::PreviewLifecycle::Unloading { .. }
            ),
            "a crash terminal cannot revive a closed preview"
        );
    }

    #[test]
    fn namespace_thumbnail_requests_require_the_public_shell_capability() {
        let entry = |id, capabilities| explorer_model::FileEntry {
            id: explorer_model::ShellItemId::from_provider_bytes([id]).expect("identity"),
            display_name: format!("namespace-{id}"),
            location: explorer_model::LocationDescriptor::ParsingName(format!("shell:test-{id}")),
            is_container: false,
            metadata: explorer_model::FileEntryMetadata {
                namespace_capabilities: explorer_model::NamespaceCapabilities::from_public_bits(
                    capabilities,
                ),
                ..explorer_model::FileEntryMetadata::default()
            },
        };
        assert!(!super::namespace_thumbnail_supported(&entry(
            1,
            explorer_model::NamespaceCapabilities::OPEN
        )));
        assert!(super::namespace_thumbnail_supported(&entry(
            2,
            explorer_model::NamespaceCapabilities::OPEN
                | explorer_model::NamespaceCapabilities::THUMBNAIL
        )));
    }

    #[test]
    fn negative_visible_result_prevents_repeat_shell_work_for_same_overlay_epoch() {
        let service = Arc::new(RecordingService::default());
        let mut root = ExplorerRoot {
            service: Some(service.clone()),
            ..ExplorerRoot::default()
        };
        let entry = explorer_model::FileEntry {
            id: explorer_model::ShellItemId::from_provider_bytes([91]).expect("identity"),
            location: explorer_model::LocationDescriptor::file_system(r"C:\fixture\one.txt"),
            display_name: "one.txt".to_owned(),
            is_container: false,
            metadata: explorer_model::FileEntryMetadata::default(),
        };
        let tab = root.state.tabs().active_tab();
        let context = explorer_model::RequestContext::new(tab.id, tab.generation);
        let presentation = crate::navigation_pane::file_icon_key_for_size(
            &entry,
            explorer_model::ShellIconTheme::Light,
            96,
            20,
        );
        let base_key = explorer_model::base_icon_key(
            &entry,
            presentation.size_bucket,
            96,
            explorer_model::ShellIconTheme::Light,
            root.icon_epochs.association(),
        );
        root.failed_base_icons.insert(base_key);
        let mut item_key = super::file_icon_cache_key(
            &entry,
            explorer_model::ShellIconTheme::Light,
            96,
            20,
            root.icon_epochs.association(),
        );
        item_key.overlay_generation = root.icon_epochs.overlay();
        root.remember_negative_icon(item_key);
        root.submit_file_icon_loads(&context, &[entry]);
        assert!(service.0.lock().unwrap().is_empty());
        assert_eq!(root.shell_icons.stats().negative_hits, 1);
    }

    #[test]
    fn file_icon_service_key_carries_generation_while_presentation_key_stays_stable() {
        let entry = explorer_model::FileEntry {
            id: explorer_model::ShellItemId::from_provider_bytes([7]).unwrap(),
            location: explorer_model::LocationDescriptor::file_system(r"D:\test\fixture.txt"),
            display_name: "fixture.txt".to_owned(),
            is_container: false,
            metadata: explorer_model::FileEntryMetadata::default(),
        };
        let presentation = crate::navigation_pane::file_icon_key_for_size(
            &entry,
            explorer_model::ShellIconTheme::Light,
            168,
            20,
        );
        let cache =
            super::file_icon_cache_key(&entry, explorer_model::ShellIconTheme::Light, 168, 20, 9);
        assert_eq!(cache.location, presentation.location);
        assert_eq!(cache.item_id, presentation.item_id);
        assert_eq!(cache.size_bucket, presentation.size_bucket);
        assert_eq!(cache.association_generation, 9);
        assert_eq!(cache.overlay_generation, 9);
        assert_eq!(presentation.association_generation, 0);
        assert_eq!(presentation.overlay_generation, 0);
    }

    impl explorer_model::ExplorerService for RecordingService {
        fn submit(
            &self,
            command: explorer_model::ExplorerCommand,
        ) -> Result<(), explorer_model::ExplorerServiceError> {
            self.0.lock().unwrap().push(command);
            Ok(())
        }

        fn try_recv(
            &self,
        ) -> Result<Option<explorer_model::ExplorerEvent>, explorer_model::ExplorerServiceError>
        {
            Ok(None)
        }
    }

    fn restored_tab_root_with_service(
        service: Arc<dyn explorer_model::ExplorerService>,
    ) -> (ExplorerRoot, explorer_model::TabId, explorer_model::TabId) {
        let first = explorer_model::TabState::new(explorer_model::HistoryEntry::new(
            explorer_model::LocationDescriptor::file_system(r"C:\restored-first"),
            "restored-first",
        ));
        let first_id = first.id;
        let second = explorer_model::TabState::new(explorer_model::HistoryEntry::new(
            explorer_model::LocationDescriptor::file_system(r"D:\restored-second"),
            "restored-second",
        ));
        let second_id = second.id;
        let tabs = explorer_model::ExplorerWindowState::from_restored_tabs(
            vec![first, second],
            first_id,
            explorer_model::HistoryEntry::new(
                explorer_model::LocationDescriptor::file_system(r"C:\fallback"),
                "fallback",
            ),
        )
        .expect("valid restored tabs");
        (
            ExplorerRoot::with_service_drag_threshold_and_restored_window(
                UiTokens::default(),
                service,
                (4.0, 4.0),
                tabs,
            ),
            first_id,
            second_id,
        )
    }

    #[test]
    fn file_scroll_position_is_independent_for_each_tab() {
        let mut root = ExplorerRoot::default();
        let first = root.state.tabs().active_tab_id();
        root.set_file_scroll_offset_for_test(800.0);
        root.pending_file_row_reveal = Some(42);

        let second = root.state.new_tab();
        root.sync_active_file_scroll();
        assert_eq!(root.file_scroll.offset().y, gpui::px(0.0));
        assert_eq!(root.pending_file_row_reveal, None);
        root.set_file_scroll_offset_for_test(50.0);

        assert!(root.state.activate_tab(first));
        root.sync_active_file_scroll();
        assert_eq!(root.file_scroll.offset().y, gpui::px(-800.0));

        assert!(root.state.activate_tab(second));
        root.sync_active_file_scroll();
        assert_eq!(root.file_scroll.offset().y, gpui::px(-50.0));

        assert_eq!(
            root.state.close_tab(first),
            explorer_model::TabCloseOutcome::Closed
        );
        root.prune_closed_file_scrolls();
        assert!(!root.inactive_file_scrolls.contains_key(&first));
    }

    fn navigation_command_count(commands: &[explorer_model::ExplorerCommand]) -> usize {
        commands
            .iter()
            .filter(|command| matches!(command, explorer_model::ExplorerCommand::Navigate { .. }))
            .count()
    }

    #[test]
    fn reopen_closed_window_failure_is_retryable_and_success_is_consumed_once() {
        let mut root = ExplorerRoot::default();
        root.attach_closed_window_bridge(
            1,
            Arc::new(|_, _| false),
            Arc::new(|| {
                vec![crate::state::ClosedWindowRecord {
                    id: 2,
                    title: "closed".into(),
                    tabs: Vec::new(),
                }]
            }),
        );
        assert_eq!(root.state.most_recent_closed_window(), Some(2));
        assert!(!root.restore_saved_window(2, None));
        assert_eq!(root.state.most_recent_closed_window(), Some(2));
        root.restore_closed_window = Some(Arc::new(|id, index| id == 2 && index.is_none()));
        assert!(root.restore_saved_window(2, None));
        root.refresh_closed_windows();
        assert_eq!(root.state.most_recent_closed_window(), None);
    }

    #[test]
    fn only_active_tab_changes_probe_for_an_idle_restored_directory() {
        let tab_id = explorer_model::TabId::new();
        for action in [
            ExplorerAction::ActivateTab { tab_id },
            ExplorerAction::NextTab,
            ExplorerAction::PreviousTab,
            ExplorerAction::ReopenClosed,
            ExplorerAction::CloseActiveTab,
            ExplorerAction::CloseTab { tab_id },
        ] {
            assert!(super::action_can_reveal_idle_restored_tab(&action));
        }
        assert!(!super::action_can_reveal_idle_restored_tab(
            &ExplorerAction::NewTab
        ));
        assert!(!super::action_can_reveal_idle_restored_tab(
            &ExplorerAction::Refresh
        ));
    }

    #[test]
    fn restored_background_activation_and_cycle_submit_one_idle_load() {
        let service = Arc::new(RecordingService::default());
        let (mut root, first_id, second_id) = restored_tab_root_with_service(service.clone());
        assert_eq!(navigation_command_count(&service.0.lock().unwrap()), 1);

        assert!(root.state.activate_tab(second_id));
        root.submit_idle_active_location_load();
        root.submit_idle_active_location_load();
        assert_eq!(navigation_command_count(&service.0.lock().unwrap()), 2);

        assert!(root.state.activate_tab(first_id));
        root.submit_idle_active_location_load();
        assert_eq!(navigation_command_count(&service.0.lock().unwrap()), 2);

        let reverse_service = Arc::new(RecordingService::default());
        let (mut reverse, _, reverse_second) =
            restored_tab_root_with_service(reverse_service.clone());
        assert!(reverse.state.activate_tab(reverse_second));
        reverse.submit_idle_active_location_load();
        assert!(reverse.state.cycle_tab(-1));
        reverse.submit_idle_active_location_load();
        assert_eq!(
            navigation_command_count(&reverse_service.0.lock().unwrap()),
            2
        );
    }

    #[test]
    fn closing_active_restored_tab_loads_the_idle_replacement_once() {
        let service = Arc::new(RecordingService::default());
        let (mut root, first_id, second_id) = restored_tab_root_with_service(service.clone());
        assert_eq!(
            root.state.close_tab(first_id),
            explorer_model::TabCloseOutcome::Closed
        );
        assert_eq!(root.state.tabs().active_tab_id(), second_id);
        root.submit_idle_active_location_load();
        root.submit_idle_active_location_load();
        assert_eq!(navigation_command_count(&service.0.lock().unwrap()), 2);
    }

    #[test]
    fn rejected_restored_tab_auto_load_becomes_retryable_error() {
        let (mut root, _, second_id) = restored_tab_root_with_service(Arc::new(OverloadedService));
        assert!(matches!(
            root.state.tabs().active_tab().directory,
            explorer_model::DirectoryState::Error { .. }
        ));
        assert!(root.state.activate_tab(second_id));
        root.submit_idle_active_location_load();
        assert!(matches!(
            root.state.tabs().active_tab().directory,
            explorer_model::DirectoryState::Error { .. }
        ));
        assert!(
            root.state
                .command_availability()
                .is_enabled(crate::state::CommandKind::Refresh)
        );
    }

    #[test]
    fn one_hundred_thousand_same_extension_rows_request_one_bounded_real_viewport() {
        let service = Arc::new(RecordingService::default());
        let mut root = ExplorerRoot {
            service: Some(service.clone()),
            ..ExplorerRoot::default()
        };
        let tab = root.state.tabs().active_tab();
        let context = explorer_model::RequestContext::new(tab.id, tab.generation);
        let entries = (0_u64..100_000)
            .map(|index| explorer_model::FileEntry {
                id: explorer_model::ShellItemId::from_provider_bytes(index.to_le_bytes()).unwrap(),
                location: explorer_model::LocationDescriptor::file_system(format!(
                    r"C:\fixture\{index}.txt"
                )),
                display_name: format!("{index}.txt"),
                is_container: false,
                metadata: explorer_model::FileEntryMetadata::default(),
            })
            .collect::<Vec<_>>();
        root.submit_file_icon_loads(&context, &entries);
        root.submit_file_icon_loads(&context, &entries);
        let commands = service.0.lock().unwrap();
        let icon_commands = commands
            .iter()
            .filter_map(|command| match command {
                explorer_model::ExplorerCommand::LoadShellIcon { key, .. } => Some(key),
                _ => None,
            })
            .collect::<Vec<_>>();
        // Plain same-extension rows have no per-item artwork or overlay, so the whole folder
        // shares one item-less base type-icon extraction, and the repeated pass is deduplicated.
        assert_eq!(icon_commands.len(), 1);
        assert!(icon_commands[0].item_id.is_none());
    }

    #[test]
    fn remote_rows_never_submit_windows_shell_enrichment_commands() {
        let service = Arc::new(RecordingService::default());
        let mut root = ExplorerRoot {
            service: Some(service.clone()),
            ..ExplorerRoot::default()
        };
        let tab = root.state.tabs().active_tab();
        let context = explorer_model::RequestContext::new(tab.id, tab.generation);
        let location = explorer_model::LocationDescriptor::Virtual(
            explorer_model::VirtualLocationDescriptor {
                provider_id: "adb".to_owned(),
                public_authority: Some("HA245TSY".to_owned()),
                container_identity: [9; 16],
                container_generation: 1,
                entry_id: Some(1),
                provider_entry_key: None,
                components: vec!["sdcard".to_owned()],
            },
        );
        let entry = explorer_model::FileEntry {
            id: explorer_model::ShellItemId::from_provider_bytes([9]).expect("identity"),
            location: location.clone(),
            display_name: "sdcard".to_owned(),
            is_container: true,
            metadata: explorer_model::FileEntryMetadata::default(),
        };

        root.submit_file_icon_loads(&context, &[entry]);
        root.submit_location_icon_loads(&context, [&location]);

        assert!(service.0.lock().unwrap().is_empty());
        assert!(root.pending_icon_keys.is_empty());
        assert!(root.pending_thumbnail_keys.is_empty());
    }

    fn attach_shared_sftp_address_login_observer(
        root: &mut ExplorerRoot,
    ) -> Arc<Mutex<Option<String>>> {
        let username_hint = Arc::new(Mutex::new(None));
        let captured_hint = Arc::clone(&username_hint);
        root.attach_sftp_address_login_observer(Arc::new(move |input| {
            let parsed = explorer_model::SftpAddressInput::parse(input)
                .map_err(|error| error.to_string())?;
            *captured_hint.lock().unwrap() = parsed.username_hint.clone();
            parsed
                .address
                .to_deterministic_location(1)
                .map(Some)
                .map_err(|error| error.to_string())
        }));
        username_hint
    }

    fn recv_sftp_address_login(
        root: &ExplorerRoot,
    ) -> Result<Option<explorer_model::LocationDescriptor>, String> {
        root.sftp_address_login
            .as_ref()
            .expect("login state")
            .receiver
            .recv_timeout(Duration::from_secs(1))
            .expect("background login result")
            .1
    }

    fn wait_for_sftp_address_login_pump(root: &mut ExplorerRoot) {
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            if root.pump_sftp_address_login() {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "SFTP address login did not complete"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn virtual_sftp_location(
        location: explorer_model::LocationDescriptor,
    ) -> explorer_model::VirtualLocationDescriptor {
        let explorer_model::LocationDescriptor::Virtual(location) = location else {
            panic!("expected virtual SFTP location");
        };
        location
    }

    #[test]
    fn standard_sftp_username_hint_is_intercepted_and_navigates_to_canonical_host() {
        let mut root = ExplorerRoot::default();
        let username_hint = attach_shared_sftp_address_login_observer(&mut root);

        assert!(
            root.begin_address_navigation("sftp://root@45.32.49.125/")
                .is_none(),
            "SFTP login must not block the GPUI action callback"
        );
        let location = recv_sftp_address_login(&root)
            .expect("login succeeds")
            .expect("canonical location");
        let location = virtual_sftp_location(location);
        assert_eq!(username_hint.lock().unwrap().as_deref(), Some("root"));
        assert_eq!(location.public_authority.as_deref(), Some("45.32.49.125"));
        assert!(location.components.is_empty());
    }

    #[test]
    fn host_only_sftp_address_still_navigates_without_username_hint() {
        let mut root = ExplorerRoot::default();
        let username_hint = attach_shared_sftp_address_login_observer(&mut root);

        assert!(
            root.begin_address_navigation("sftp://45.32.49.125/home/linuxuser")
                .is_none()
        );
        let location = recv_sftp_address_login(&root)
            .expect("login succeeds")
            .expect("canonical location");
        let location = virtual_sftp_location(location);
        assert_eq!(username_hint.lock().unwrap().as_deref(), None);
        assert_eq!(location.public_authority.as_deref(), Some("45.32.49.125"));
        assert_eq!(
            location.components,
            vec!["home".to_owned(), "linuxuser".to_owned()]
        );
    }

    #[test]
    fn reversed_sftp_authority_is_not_inferred_as_host_then_username() {
        let mut root = ExplorerRoot::default();
        let username_hint = attach_shared_sftp_address_login_observer(&mut root);

        assert!(
            root.begin_address_navigation("sftp://45.32.49.125@root/")
                .is_none()
        );
        let location = recv_sftp_address_login(&root)
            .expect("login succeeds")
            .expect("canonical location");
        let location = virtual_sftp_location(location);
        assert_eq!(
            username_hint.lock().unwrap().as_deref(),
            Some("45.32.49.125")
        );
        assert_eq!(location.public_authority.as_deref(), Some("root"));
        assert_ne!(location.public_authority.as_deref(), Some("45.32.49.125"));
    }

    #[test]
    fn malformed_sftp_user_info_fails_visibly_without_leaking_secret() {
        for input in [
            "sftp://root:secret@45.32.49.125/",
            "sftp://@45.32.49.125/",
            "sftp://root@@45.32.49.125/",
        ] {
            let mut root = ExplorerRoot::default();
            attach_shared_sftp_address_login_observer(&mut root);

            assert!(root.begin_address_navigation(input).is_none());
            wait_for_sftp_address_login_pump(&mut root);
            let error = root
                .state
                .tabs()
                .active_tab()
                .view
                .address
                .error
                .as_deref()
                .expect("visible invalid-address error");
            assert!(!error.contains("secret"), "{input}: {error}");
            assert!(!error.contains("root:secret"), "{input}: {error}");
            assert!(!error.is_empty(), "{input}");
        }
    }

    #[test]
    fn standard_ftp_username_hint_is_intercepted_and_navigates_to_canonical_host() {
        let mut root = ExplorerRoot::default();
        let username_hint = Arc::new(Mutex::new(None));
        let captured_hint = Arc::clone(&username_hint);
        root.attach_ftp_address_login_observer(Arc::new(move |input| {
            let parsed =
                explorer_model::FtpAddressInput::parse(input).map_err(|error| error.to_string())?;
            *captured_hint.lock().unwrap() = parsed.username_hint.clone();
            parsed
                .address
                .to_deterministic_location(1)
                .map(Some)
                .map_err(|error| error.to_string())
        }));
        assert!(
            root.begin_address_navigation("ftp://test@45.32.49.125/")
                .is_none()
        );
        let location = root
            .ftp_address_login
            .as_ref()
            .expect("login state")
            .receiver
            .recv_timeout(Duration::from_secs(1))
            .expect("background login result")
            .1
            .expect("login succeeds")
            .expect("canonical location");
        let explorer_model::LocationDescriptor::Virtual(location) = location else {
            panic!("expected virtual FTP location");
        };
        assert_eq!(username_hint.lock().unwrap().as_deref(), Some("test"));
        assert_eq!(location.public_authority.as_deref(), Some("45.32.49.125"));
        assert_eq!(location.provider_id, "ftp");
    }

    #[test]
    fn gdrive_email_address_is_intercepted_and_navigates_to_canonical_account() {
        let mut root = ExplorerRoot::default();
        root.attach_gdrive_address_login_observer(Arc::new(|input| {
            explorer_model::RemoteAddress::parse(input)
                .map_err(|error| error.to_string())
                .and_then(|address| {
                    address
                        .to_deterministic_location(1)
                        .map(Some)
                        .map_err(|error| error.to_string())
                })
        }));
        assert!(
            root.begin_address_navigation("gdrive://you@gmail.com/Work")
                .is_none()
        );
        let location = root
            .gdrive_address_login
            .as_ref()
            .expect("login state")
            .receiver
            .recv_timeout(Duration::from_secs(1))
            .expect("background login result")
            .1
            .expect("login succeeds")
            .expect("canonical location");
        let explorer_model::LocationDescriptor::Virtual(location) = location else {
            panic!("expected virtual Google Drive location");
        };
        assert_eq!(location.provider_id, "gdrive");
        assert_eq!(location.public_authority.as_deref(), Some("you@gmail.com"));
        assert_eq!(location.components, vec!["Work".to_owned()]);
    }

    #[test]
    fn gdrive_password_bearing_address_fails_without_leaking_secret() {
        let mut root = ExplorerRoot::default();
        root.attach_gdrive_address_login_observer(Arc::new(|input| {
            explorer_model::RemoteAddress::parse(input)
                .map_err(|error| error.to_string())
                .and_then(|address| {
                    address
                        .to_deterministic_location(1)
                        .map(Some)
                        .map_err(|error| error.to_string())
                })
        }));
        assert!(
            root.begin_address_navigation("gdrive://you:secret@gmail.com/")
                .is_none()
        );
        let error = root
            .gdrive_address_login
            .as_ref()
            .expect("login state")
            .receiver
            .recv_timeout(Duration::from_secs(1))
            .expect("background login result")
            .1
            .expect_err("password-bearing Google Drive URI is rejected");
        assert!(!error.contains("secret"));
    }

    #[test]
    fn dotfile_icon_request_uses_the_real_file_instead_of_a_synthetic_extensionless_path() {
        let service = Arc::new(RecordingService::default());
        let mut root = ExplorerRoot {
            service: Some(service.clone()),
            ..ExplorerRoot::default()
        };
        let tab = root.state.tabs().active_tab();
        let context = explorer_model::RequestContext::new(tab.id, tab.generation);
        let entry = explorer_model::FileEntry {
            id: explorer_model::ShellItemId::from_provider_bytes([0x47, 0x49, 0x54])
                .expect("identity"),
            location: explorer_model::LocationDescriptor::file_system(r"D:\UE_5.7\.gitignore"),
            display_name: ".gitignore".to_owned(),
            is_container: false,
            metadata: explorer_model::FileEntryMetadata::default(),
        };

        root.submit_file_icon_loads(&context, std::slice::from_ref(&entry));

        let commands = service.0.lock().unwrap();
        let icon_keys = commands
            .iter()
            .filter_map(|command| match command {
                explorer_model::ExplorerCommand::LoadShellIcon { key, .. } => Some(key),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(icon_keys.len(), 1);
        assert_eq!(icon_keys[0].item_id.as_ref(), Some(&entry.id));
        assert_eq!(icon_keys[0].location, entry.location);
        assert_ne!(
            icon_keys[0].location,
            explorer_model::LocationDescriptor::file_system(r"C:\__super_explorer_base_file__.")
        );
    }

    #[test]
    fn refresh_requests_a_new_thumbnail_when_the_file_size_changes() {
        let mut entry = thumbnail_capable_entry(9, "png");
        entry.metadata.size_bytes = Some(100);
        entry.metadata.modified_sort_key = Some(1);
        let mut root = ExplorerRoot::for_directory_fixture(
            UiTokens::default(),
            vec![entry.clone()],
            explorer_model::ViewMode::LargeIcons,
        );
        root.service = Some(Arc::new(RecordingService::default()));
        let tab = root.state.tabs().active_tab();
        let context = explorer_model::RequestContext::new(tab.id, tab.generation);
        let presentation = explorer_model::ShellIconKey {
            item_id: Some(entry.id.clone()),
            location: entry.location.clone(),
            size_bucket: 96,
            dpi: 96,
            theme: explorer_model::ShellIconTheme::Light,
            association_generation: 1,
            overlay_generation: 1,
        };
        let texture = Arc::new(gpui::RenderImage::new(smallvec::SmallVec::<
            [image::Frame; 1],
        >::new()));
        assert!(root.shell_icons.insert_thumbnail(&presentation, texture));
        root.thumbnail_content_stamps.insert(
            entry.id.clone(),
            super::ThumbnailContentStamp {
                size_bytes: Some(100),
                modified_sort_key: Some(1),
            },
        );

        entry.metadata.size_bytes = Some(240);
        root.submit_file_icon_loads(&context, std::slice::from_ref(&entry));

        assert!(
            !root.shell_icons.has_item_thumbnail(&entry.id),
            "stale thumbnail must leave the screen after the file size changes"
        );
        assert!(
            root.pending_thumbnail_keys
                .iter()
                .any(|key| key.item_id == entry.id),
            "the refreshed listing must request a replacement thumbnail"
        );
        assert_eq!(
            root.thumbnail_content_stamps
                .get(&entry.id)
                .map(|stamp| stamp.size_bytes),
            Some(Some(240))
        );
    }

    #[test]
    fn bottom_visible_thumbnails_replace_overscan_when_the_request_cap_is_full() {
        let entries = (0_u8..80)
            .map(|id| thumbnail_capable_entry(id, "png"))
            .collect::<Vec<_>>();
        let mut root = ExplorerRoot::for_directory_fixture(
            UiTokens::default(),
            entries.clone(),
            explorer_model::ViewMode::LargeIcons,
        );
        root.service = Some(Arc::new(RecordingService::default()));
        let tab = root.state.tabs().active_tab();
        let context = explorer_model::RequestContext::new(tab.id, tab.generation);
        root.submit_file_icon_loads(&context, &entries);
        assert_eq!(root.pending_thumbnail_keys.len(), entries.len());
        assert!(
            root.thumbnail_scheduler.stats().decoded_byte_limit
                >= usize::from(explorer_model::DEFAULT_THUMBNAIL_CACHE_MEMORY_MB) * 1024 * 1024
        );
        assert!(root.state.thumbnail_quota_notice().is_none());

        root.state.open_folder_options();
        root.state
            .update_folder_options(|settings| settings.cache_budgets.thumbnail_memory_mb = 32);
        root.state.apply_folder_options();
        root.shell_icon_dpi = 512;
        root.pending_thumbnail_keys.clear();
        root.thumbnail_requests.clear();
        root.thumbnail_presentations.clear();
        root.thumbnail_scheduler.clear();
        root.submit_file_icon_loads(&context, &entries);
        let cap = root.pending_thumbnail_keys.len();
        assert!(cap < entries.len());
        assert!(cap >= 16);
        assert_eq!(root.pending_thumbnail_keys.len(), cap);
        assert!(root.state.thumbnail_quota_notice().is_some());

        let mut visible_first = entries[64..].to_vec();
        visible_first.extend(entries[..64].iter().cloned());
        root.submit_file_icon_loads(&context, &visible_first);
        let bottom_ids = entries[64..]
            .iter()
            .map(|entry| entry.id.clone())
            .collect::<HashSet<_>>();
        let bottom_pending = root
            .pending_thumbnail_keys
            .iter()
            .filter(|key| bottom_ids.contains(&key.item_id))
            .count();
        assert_eq!(bottom_pending, entries.len() - 64);
        assert!(root.pending_thumbnail_keys.len() <= cap);
    }

    #[test]
    fn fast_scroll_replaces_visible_icon_consumers_without_growing_pending_work() {
        let service = Arc::new(RecordingService::default());
        let mut root = ExplorerRoot {
            service: Some(service.clone()),
            ..ExplorerRoot::default()
        };
        let tab = root.state.tabs().active_tab();
        let context = explorer_model::RequestContext::new(tab.id, tab.generation);
        let entries = (0_u64..128)
            .map(|index| explorer_model::FileEntry {
                id: explorer_model::ShellItemId::from_provider_bytes(index.to_le_bytes())
                    .expect("identity"),
                location: explorer_model::LocationDescriptor::file_system(format!(
                    r"C:\fixture\{index}.exe"
                )),
                display_name: format!("{index}.exe"),
                is_container: false,
                metadata: explorer_model::FileEntryMetadata::default(),
            })
            .collect::<Vec<_>>();
        root.submit_file_icon_loads(&context, &entries[..64]);
        assert_eq!(
            root.pending_icon_keys.len(),
            super::FILE_VIEWPORT_ICON_REQUEST_CAP
        );
        root.submit_file_icon_loads(&context, &entries[64..]);
        assert_eq!(
            root.pending_icon_keys.len(),
            super::FILE_VIEWPORT_ICON_REQUEST_CAP
        );
        assert_eq!(root.pending_visible_bases.len(), 0);
    }

    #[test]
    fn tortoise_git_refresh_invalidates_only_overlay_presentations_and_preserves_view_state() {
        let entry = explorer_model::FileEntry {
            id: explorer_model::ShellItemId::from_provider_bytes([44]).expect("identity"),
            location: explorer_model::LocationDescriptor::file_system(r"C:\fixture\one.txt"),
            display_name: "one.txt".to_owned(),
            is_container: false,
            metadata: explorer_model::FileEntryMetadata::default(),
        };
        let mut root = ExplorerRoot::for_directory_fixture(
            UiTokens::default(),
            vec![entry.clone()],
            explorer_model::ViewMode::Details,
        );
        let service = Arc::new(RecordingService::default());
        root.service = Some(service.clone());
        root.configure_tortoise_git_available(true);
        let _ = dispatch_action(
            &mut root.state,
            ExplorerAction::SelectItem { row_index: 0 },
            ActionSource::Mouse,
        );
        root.set_file_scroll_offset_for_test(123.0);

        let association_epoch = root.icon_epochs.association();
        let base_key = explorer_model::base_icon_key(
            &entry,
            20,
            96,
            explorer_model::ShellIconTheme::Light,
            association_epoch,
        );
        let base_texture = Arc::new(gpui::RenderImage::new(smallvec::SmallVec::<
            [image::Frame; 1],
        >::new()));
        root.base_icons
            .insert(base_key.clone(), Arc::clone(&base_texture), 1);

        let mut old_icon_key = super::file_icon_cache_key(
            &entry,
            explorer_model::ShellIconTheme::Light,
            96,
            20,
            association_epoch,
        );
        old_icon_key.overlay_generation = 8;
        assert!(root.shell_icons.insert(&old_icon_key, base_texture));
        root.item_overlay_epochs.insert(entry.id.clone(), 17);
        root.negative_icon_keys.insert(old_icon_key.clone());
        root.negative_icon_order.push_back(old_icon_key.clone());
        root.pending_icon_keys.insert(old_icon_key.clone());

        let thumbnail_key = explorer_model::ThumbnailRequestKey {
            item_id: entry.id.clone(),
            physical_size: 96,
            dpi: 96,
            mode: explorer_model::ThumbnailMode::Thumbnail,
            source_generation: 1,
            theme: explorer_model::ShellIconTheme::Light,
            association_generation: association_epoch,
            overlay_generation: 17,
        };
        root.pending_thumbnail_keys.insert(thumbnail_key.clone());
        root.thumbnail_presentations
            .insert(thumbnail_key, old_icon_key);

        let selected_before = root.state.tabs().active_tab().selection.clone();
        let history_before = root.state.tabs().active_tab().history.current().cloned();
        let view_before = root.state.view_settings();
        let scroll_before = root.file_scroll.offset();

        assert!(root.refresh_tortoise_git_status());
        assert_eq!(root.icon_epochs.association(), association_epoch);
        assert!(root.icon_epochs.overlay() > 17);
        assert!(root.item_overlay_epochs.is_empty());
        assert!(root.shell_icons.entries.is_empty());
        assert!(root.negative_icon_keys.is_empty());
        assert!(root.negative_icon_order.is_empty());
        assert!(root.pending_thumbnail_keys.is_empty());
        assert!(root.thumbnail_presentations.is_empty());
        assert!(root.base_icons.get(&base_key).is_some());
        assert_eq!(root.state.tabs().active_tab().selection, selected_before);
        assert_eq!(
            root.state.tabs().active_tab().history.current(),
            history_before.as_ref()
        );
        assert_eq!(root.state.view_settings(), view_before);
        assert_eq!(root.file_scroll.offset(), scroll_before);
        assert!(service.0.lock().unwrap().iter().any(|command| matches!(
            command,
            explorer_model::ExplorerCommand::LoadShellIcon { .. }
        )));
    }

    #[test]
    fn breadcrumb_locations_request_each_real_shell_icon_once() {
        let service = Arc::new(RecordingService::default());
        let mut root = ExplorerRoot {
            service: Some(service.clone()),
            ..ExplorerRoot::default()
        };
        let tab = root.state.tabs().active_tab();
        let context = explorer_model::RequestContext::new(tab.id, tab.generation);
        let locations = [
            explorer_model::LocationDescriptor::ParsingName("shell:MyComputerFolder".to_owned()),
            explorer_model::LocationDescriptor::file_system(r"D:\"),
            explorer_model::LocationDescriptor::file_system(r"D:\fixture"),
        ];
        root.submit_location_icon_loads(&context, locations.iter());
        root.submit_location_icon_loads(&context, locations.iter());
        let commands = service.0.lock().unwrap();
        assert_eq!(
            commands
                .iter()
                .filter(|command| matches!(
                    command,
                    explorer_model::ExplorerCommand::LoadShellIcon { .. }
                ))
                .count(),
            locations.len()
        );
    }

    #[test]
    fn navigation_initialization_requests_each_open_tab_location_icon_once() {
        let service = Arc::new(RecordingService::default());
        let first_location = explorer_model::LocationDescriptor::file_system(r"C:\first");
        let second_location = explorer_model::LocationDescriptor::file_system(r"D:\second");
        let first = explorer_model::TabState::new(explorer_model::HistoryEntry::new(
            first_location.clone(),
            "first",
        ));
        let second = explorer_model::TabState::new(explorer_model::HistoryEntry::new(
            second_location.clone(),
            "second",
        ));
        let active = second.id;
        let tabs = explorer_model::ExplorerWindowState::from_restored_tabs(
            vec![first, second],
            active,
            explorer_model::HistoryEntry::new(
                explorer_model::LocationDescriptor::file_system(r"C:\fallback"),
                "fallback",
            ),
        )
        .expect("valid two-tab window");
        let mut root = ExplorerRoot {
            state: AppViewState::with_restored_window_and_drag_threshold(tabs, (4.0, 4.0)),
            service: Some(service.clone()),
            ..ExplorerRoot::default()
        };

        root.submit_navigation_icon_loads();
        root.submit_navigation_icon_loads();

        let expected = [first_location, second_location].map(|location| {
            crate::navigation_pane::shell_icon_key(
                &location,
                explorer_model::ShellIconTheme::Light,
                root.shell_icon_dpi,
            )
        });
        let commands = service.0.lock().unwrap();
        for key in expected {
            assert_eq!(
                commands
                    .iter()
                    .filter(|command| matches!(
                        command,
                        explorer_model::ExplorerCommand::LoadShellIcon {
                            key: requested,
                            ..
                        } if requested == &key
                    ))
                    .count(),
                1,
                "each visible tab location is requested and deduplicated"
            );
        }
    }

    #[test]
    fn navigation_drive_icons_survive_file_visual_epochs_and_can_reload() {
        let location = explorer_model::LocationDescriptor::file_system(r"C:\");
        let navigation = crate::navigation_pane::shell_icon_key(
            &location,
            explorer_model::ShellIconTheme::Light,
            96,
        );
        let mut file = navigation.clone();
        file.item_id = explorer_model::ShellItemId::from_provider_bytes([201]);
        file.association_generation = 7;
        file.overlay_generation = 9;
        file.size_bucket = 256;
        let texture = Arc::new(gpui::RenderImage::new(smallvec::SmallVec::<
            [image::Frame; 1],
        >::new()));
        let mut cache = VisibleItemIconCache::default();
        assert!(cache.insert(&navigation, texture.clone()));
        assert!(cache.insert(&file, texture.clone()));
        assert!(cache.entries.contains_key(&navigation));
        cache.entries.remove(&navigation);
        assert!(cache.insert(&navigation, texture));
        let mut stale_file = file;
        stale_file.overlay_generation = 8;
        assert!(!cache.insert(
            &stale_file,
            Arc::new(gpui::RenderImage::new(smallvec::SmallVec::<
                [image::Frame; 1],
            >::new()))
        ));
    }

    #[test]
    #[cfg_attr(
        not(windows),
        ignore = "Windows path/platform semantics; Linux port tracked in docs/linux"
    )]
    fn navigation_drive_cache_misses_are_reloaded_once_and_failures_do_not_spin() {
        let service = Arc::new(RecordingService::default());
        let mut root = ExplorerRoot {
            service: Some(service.clone()),
            ..ExplorerRoot::default()
        };
        let drive = crate::navigation_pane::shell_icon_key(
            &explorer_model::LocationDescriptor::file_system(r"C:\"),
            explorer_model::ShellIconTheme::Light,
            96,
        );
        root.navigation_icon_snapshot(&[]);
        root.navigation_icon_snapshot(&[]);
        let count = |service: &RecordingService| {
            service
                .0
                .lock()
                .unwrap()
                .iter()
                .filter(|command| {
                    matches!(command,
            explorer_model::ExplorerCommand::LoadShellIcon { key, .. } if key == &drive)
                })
                .count()
        };
        assert_eq!(count(&service), 1);
        root.pending_icon_keys.remove(&drive);
        root.pending_icon_contexts.remove(&drive);
        root.navigation_icon_snapshot(&[]);
        assert_eq!(count(&service), 2);
        root.pending_icon_keys.remove(&drive);
        root.pending_icon_contexts.remove(&drive);
        root.remember_negative_icon(drive.clone());
        root.navigation_icon_snapshot(&[]);
        assert_eq!(count(&service), 2);
    }

    #[test]
    fn navigation_initialization_requests_one_generic_shell_folder_icon() {
        let service = Arc::new(RecordingService::default());
        let mut root = ExplorerRoot {
            service: Some(service.clone()),
            ..ExplorerRoot::default()
        };
        root.submit_navigation_icon_loads();
        root.submit_navigation_icon_loads();

        let generic_key = crate::navigation_pane::generic_breadcrumb_folder_icon_key(
            explorer_model::ShellIconTheme::Light,
            root.shell_icon_dpi,
            root.icon_epochs.association(),
        );
        let commands = service.0.lock().unwrap();
        assert_eq!(
            commands
                .iter()
                .filter(|command| matches!(
                    command,
                    explorer_model::ExplorerCommand::LoadShellIcon { key, .. }
                        if key == &generic_key
                ))
                .count(),
            1
        );
        assert!(root.pending_icon_keys.contains(&generic_key));
    }

    #[test]
    fn navigation_snapshot_exposes_the_current_generic_breadcrumb_texture() {
        let mut root = ExplorerRoot::default();
        let generic_key = crate::navigation_pane::generic_breadcrumb_folder_icon_key(
            explorer_model::ShellIconTheme::Light,
            root.shell_icon_dpi,
            root.icon_epochs.association(),
        );
        let texture = Arc::new(gpui::RenderImage::new(smallvec::SmallVec::<
            [image::Frame; 1],
        >::new()));
        assert!(root.shell_icons.insert(&generic_key, Arc::clone(&texture)));

        let snapshot = root.navigation_icon_snapshot(&[]);
        let captured = snapshot
            .textures
            .get(&generic_key)
            .expect("generic breadcrumb texture is included");
        assert!(Arc::ptr_eq(captured, &texture));
    }

    #[test]
    fn details_folder_shared_base_request_collides_with_navigation_generic_folder() {
        let theme = explorer_model::ShellIconTheme::Light;
        let dpi = 96;
        let association = 1;
        let generic =
            crate::navigation_pane::generic_breadcrumb_folder_icon_key(theme, dpi, association);
        let entry = explorer_model::FileEntry {
            id: explorer_model::ShellItemId::from_provider_bytes([0x24]).expect("identity"),
            location: explorer_model::LocationDescriptor::file_system(r"C:\Users\Public"),
            display_name: "Public".to_owned(),
            is_container: true,
            metadata: explorer_model::FileEntryMetadata::default(),
        };
        let mut request = crate::navigation_pane::file_icon_key_for_size(&entry, theme, dpi, 20);
        request.item_id = None;
        request.location = explorer_model::LocationDescriptor::file_system(
            crate::navigation_pane::GENERIC_SHELL_FOLDER_ICON_PATH,
        );
        request.association_generation = association;
        request.overlay_generation = 0;
        assert_eq!(
            request, generic,
            "Details 20px folder bases reuse the navigation generic folder key"
        );
    }

    #[test]
    fn navigation_snapshot_keeps_generic_folder_when_shared_base_consumed() {
        let mut root = ExplorerRoot::default();
        let generic_key = crate::navigation_pane::generic_breadcrumb_folder_icon_key(
            explorer_model::ShellIconTheme::Light,
            root.shell_icon_dpi,
            root.icon_epochs.association(),
        );
        let texture = Arc::new(gpui::RenderImage::new(smallvec::SmallVec::<
            [image::Frame; 1],
        >::new()));
        let base_key = explorer_model::BaseIconKey {
            class: explorer_model::BaseIconClass::Folder,
            size_bucket: generic_key.size_bucket,
            dpi: generic_key.dpi,
            theme: generic_key.theme,
            association_epoch: generic_key.association_generation,
        };
        root.base_icons.insert(base_key, Arc::clone(&texture), 41);
        assert!(
            root.shell_icons.get(&generic_key).is_none(),
            "the colliding Details-view base request stored pixels only in the shared folder cache"
        );

        let snapshot = root.navigation_icon_snapshot(&[]);
        let captured = snapshot
            .textures
            .get(&generic_key)
            .expect("WSL distro Folder rows still receive the generic Shell folder");
        assert!(Arc::ptr_eq(captured, &texture));
    }

    #[test]
    fn shared_base_load_also_publishes_generic_folder_to_shell_icons() {
        let mut root = ExplorerRoot::default();
        let generic_key = crate::navigation_pane::generic_breadcrumb_folder_icon_key(
            explorer_model::ShellIconTheme::Light,
            root.shell_icon_dpi,
            root.icon_epochs.association(),
        );
        let base_key = explorer_model::BaseIconKey {
            class: explorer_model::BaseIconClass::Folder,
            size_bucket: generic_key.size_bucket,
            dpi: generic_key.dpi,
            theme: generic_key.theme,
            association_epoch: generic_key.association_generation,
        };
        root.pending_base_icons
            .insert(generic_key.clone(), base_key.clone());
        let payload = explorer_model::ShellIconPayload::new(
            generic_key.clone(),
            1,
            1,
            4,
            vec![9, 8, 7, 6],
            None,
        )
        .expect("valid payload");
        let texture = Arc::new(gpui::RenderImage::new(smallvec::SmallVec::<
            [image::Frame; 1],
        >::new()));
        root.remember_loaded_shell_texture(&payload, Arc::clone(&texture));

        assert!(root.base_icons.entries.contains_key(&base_key));
        let published = root
            .shell_icons
            .get(&generic_key)
            .expect("generic folder remains visible to the navigation pane");
        assert!(Arc::ptr_eq(&published, &texture));
    }

    #[test]
    fn navigation_context_regression_reconciles_and_retries_dynamic_icons() {
        let service = Arc::new(RecordingService::default());
        let mut root = ExplorerRoot {
            service: Some(service.clone()),
            ..ExplorerRoot::default()
        };
        let parent = explorer_model::LocationDescriptor::file_system(r"D:\");
        assert!(root.state.toggle_navigation_node(parent.clone()));
        let command = root
            .state
            .begin_navigation_node_request(parent.clone())
            .expect("child enumeration request");
        let explorer_model::ExplorerCommand::EnumerateChildContainers {
            context,
            segment_id,
            menu_generation,
            ..
        } = command
        else {
            panic!("navigation command");
        };
        let child = explorer_model::LocationDescriptor::file_system(r"D:\AI_Pic");
        assert_eq!(
            root.state
                .apply_service_event(explorer_model::ExplorerEvent::ChildContainersBatch {
                    context,
                    segment_id,
                    menu_generation,
                    children: vec![explorer_model::BreadcrumbMenuItem {
                        display_name: "AI_Pic".to_owned(),
                        location: child.clone(),
                    }],
                }),
            explorer_model::WindowEventOutcome::Applied
        );
        root.submit_navigation_icon_loads();
        let child_key = crate::navigation_pane::shell_icon_key(
            &child,
            explorer_model::ShellIconTheme::Light,
            96,
        );
        assert!(service.0.lock().unwrap().iter().any(|command| matches!(
            command,
            explorer_model::ExplorerCommand::LoadShellIcon { key, .. } if key == &child_key
        )));

        root.pending_icon_keys.remove(&child_key);
        root.submit_navigation_icon_loads();
        assert_eq!(
            service
                .0
                .lock()
                .unwrap()
                .iter()
                .filter(|command| matches!(
                    command,
                    explorer_model::ExplorerCommand::LoadShellIcon { key, .. } if key == &child_key
                ))
                .count(),
            2,
            "a missed or failed dynamic icon is retried on reconciliation"
        );
    }

    #[gpui::test]
    fn app_theme_override_is_saved_and_shared_with_other_windows(cx: &mut gpui::TestAppContext) {
        let saved = Arc::new(Mutex::new(Vec::new()));
        let saved_changes = saved.clone();
        let owner = cx.add_window(move |window, cx| {
            let mut root = ExplorerRoot::default();
            root.observe_windows_appearance(window, cx);
            root.attach_durable_state_observer(
                Arc::new(move |_, _, _, _, _, _, theme| {
                    saved_changes.lock().expect("theme writes").push(theme);
                    true
                }),
                window,
                cx,
            );
            root
        });
        let peer = cx.add_window(|window, cx| {
            let root = ExplorerRoot::default();
            root.observe_windows_appearance(window, cx);
            root
        });
        for handle in [owner, peer] {
            handle
                .update(cx, |root, _, _| {
                    assert_eq!(
                        root.state.current_color_theme(),
                        crate::theme::ColorTheme::FollowWindows
                    );
                    assert_eq!(root.tokens.theme.mode, ThemeMode::Light);
                })
                .expect("open window");
        }
        owner
            .update(cx, |root, window, cx| {
                root.dispatch_action_for_test(
                    ExplorerAction::SetColorTheme(crate::theme::ColorTheme::OneDark),
                    ActionSource::Keyboard,
                    window,
                    cx,
                );
            })
            .expect("choose a custom palette");
        peer.update(cx, |root, _, _| {
            assert_eq!(
                root.state.current_color_theme(),
                crate::theme::ColorTheme::OneDark
            );
            assert_eq!(root.tokens.theme.mode, ThemeMode::Dark);
        })
        .expect("peer follows the saved preference");
        owner
            .update(cx, |root, window, cx| {
                root.dispatch_action_for_test(
                    ExplorerAction::SetColorTheme(crate::theme::ColorTheme::FollowWindows),
                    ActionSource::Keyboard,
                    window,
                    cx,
                );
            })
            .expect("return to the system theme");
        peer.update(cx, |root, _, _| {
            assert_eq!(root.tokens.theme.mode, ThemeMode::Light)
        })
        .expect("peer resumes following Windows");
        assert_eq!(
            saved.lock().expect("saved preferences").as_slice(),
            &[None, Some("one-dark".to_owned()), None]
        );
    }

    #[test]
    fn theme_action_synchronizes_every_root_semantic_provider_once() {
        let mut root = ExplorerRoot::default();
        let trace = dispatch_action(
            &mut root.state,
            ExplorerAction::ToggleTheme,
            ActionSource::Keyboard,
        );
        synchronize_theme(&mut root.tokens, &root.state);

        assert_eq!(trace.outcome, ActionOutcome::Handled);
        assert_eq!(root.state.current_theme(), ThemeMode::Dark);
        assert_eq!(root.tokens.theme.mode, ThemeMode::Dark);
        for slot in SemanticColorSlot::ALL {
            assert_eq!(
                root.tokens.theme.colors.get(slot),
                ThemeTokens::dark().colors.get(slot)
            );
        }
    }

    #[test]
    fn every_visual_fixture_state_has_distinct_deterministic_model_evidence() {
        let empty =
            ExplorerRoot::for_visual_fixture(UiTokens::default(), VisualFixtureState::Empty);
        assert!(
            empty
                .state
                .tabs()
                .active_tab()
                .visible_snapshot()
                .is_some_and(|snapshot| snapshot.entries().is_empty())
        );

        let populated =
            ExplorerRoot::for_visual_fixture(UiTokens::default(), VisualFixtureState::Populated);
        assert_eq!(
            populated
                .state
                .tabs()
                .active_tab()
                .visible_snapshot()
                .map(|snapshot| snapshot.entries().len()),
            Some(4)
        );

        let error =
            ExplorerRoot::for_visual_fixture(UiTokens::default(), VisualFixtureState::Error);
        assert!(matches!(
            error.state.tabs().active_tab().directory,
            explorer_model::DirectoryState::Error { .. }
        ));

        let multi =
            ExplorerRoot::for_visual_fixture(UiTokens::default(), VisualFixtureState::MultiTab);
        assert_eq!(multi.state.tabs().tabs().len(), 2);

        let operation =
            ExplorerRoot::for_visual_fixture(UiTokens::default(), VisualFixtureState::Operation);
        assert!(operation.state.operation_center().latest().is_some());

        let drag =
            ExplorerRoot::for_visual_fixture(UiTokens::default(), VisualFixtureState::DragCue);
        assert!(matches!(
            drag.state.drag_session().state(),
            explorer_model::DragSessionState::Dragging { .. }
        ));

        let search =
            ExplorerRoot::for_visual_fixture(UiTokens::default(), VisualFixtureState::Search);
        assert!(matches!(
            search.state.tabs().active_tab().search,
            explorer_model::TabSearchState::Partial { .. }
        ));

        let focused =
            ExplorerRoot::for_visual_fixture(UiTokens::default(), VisualFixtureState::Focused);
        assert_eq!(focused.state.focused_surface(), FocusSurface::Search);
    }

    #[test]
    fn synthetic_home_navigation_is_service_independent_and_bounded() {
        let mut root = ExplorerRoot::new(UiTokens::default());
        root.configure_quick_access(vec![explorer_model::PersistedQuickAccessPin {
            location: explorer_model::LocationDescriptor::file_system(r"C:\fixture"),
            display_name: "fixture".to_owned(),
            order: 0,
        }]);
        let command = root
            .state
            .begin_active_navigation(
                explorer_model::LocationDescriptor::synthetic(explorer_model::SyntheticRoot::Home),
                false,
            )
            .expect("home navigation");
        assert!(root.submit_command(command));
        let tab = root.state.tabs().active_tab();
        assert_eq!(
            tab.history.current().map(|entry| &entry.location),
            Some(&explorer_model::LocationDescriptor::synthetic(
                explorer_model::SyntheticRoot::Home,
            ))
        );
        assert_eq!(
            tab.visible_snapshot().map(|value| value.entries().len()),
            Some(1)
        );
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn restored_home_relists_after_the_locale_and_pins_are_configured() {
        let mut root = ExplorerRoot::new(UiTokens::default());
        root.configure_locale(
            explorer_model::AppLocale::ZhTw,
            None,
            explorer_model::AppLocale::ZhTw,
        );
        let this_pc =
            explorer_model::LocationDescriptor::ParsingName("shell:MyComputerFolder".to_owned());
        assert!(root.state.record_recent_location(
            this_pc.clone(),
            this_pc.editable_text(),
            now_seconds()
        ));
        let command = root
            .state
            .begin_active_navigation(
                explorer_model::LocationDescriptor::synthetic(explorer_model::SyntheticRoot::Home),
                false,
            )
            .expect("home navigation");
        assert!(root.submit_command(command));
        let names = |root: &ExplorerRoot| {
            root.state
                .tabs()
                .active_tab()
                .visible_snapshot()
                .map(|snapshot| {
                    snapshot
                        .entries()
                        .iter()
                        .map(|entry| entry.display_name.clone())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        };
        assert_eq!(names(&root), ["本機"]);

        root.configure_locale(
            explorer_model::AppLocale::En,
            None,
            explorer_model::AppLocale::En,
        );
        root.configure_quick_access(vec![explorer_model::PersistedQuickAccessPin {
            location: explorer_model::LocationDescriptor::file_system("/srv/pinned"),
            display_name: "pinned".to_owned(),
            order: 0,
        }]);
        root.refresh_ui_local_listings();
        let mut relisted = names(&root);
        relisted.sort();
        assert_eq!(relisted, ["This PC", "pinned"]);
    }

    fn now_seconds() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |value| value.as_secs())
    }

    #[test]
    fn synthetic_favorites_navigation_lists_folders_then_bookmarks() {
        let mut root = ExplorerRoot::new(UiTokens::default());
        let mut bookmarks = explorer_model::Bookmarks::default();
        assert!(bookmarks.begin_add_folder("super".into(), None).changed());
        let folder_id = bookmarks.folders()[0].id;
        assert!(
            bookmarks
                .begin_add_folder("nested".into(), Some(folder_id))
                .changed()
        );
        assert!(
            bookmarks
                .begin_add(
                    "portable".into(),
                    explorer_model::BookmarkTarget::FolderPath {
                        path: r"C:\portable".into(),
                    },
                )
                .changed()
        );
        assert!(
            bookmarks
                .begin_add(
                    "script".into(),
                    explorer_model::BookmarkTarget::LuaScript {
                        source: "return 1".into(),
                    },
                )
                .changed()
        );
        assert!(
            bookmarks
                .begin_add(
                    "tool".into(),
                    explorer_model::BookmarkTarget::FilePath {
                        path: r"\\server\share\tool.exe".into(),
                    },
                )
                .changed()
        );
        let file_bookmark_id = bookmarks
            .entries()
            .iter()
            .find(|bookmark| bookmark.name == "tool")
            .expect("file bookmark")
            .id;
        root.state.configure_bookmarks(bookmarks);
        let command = root
            .state
            .begin_active_navigation(
                explorer_model::LocationDescriptor::synthetic(
                    explorer_model::SyntheticRoot::Favorites,
                ),
                false,
            )
            .expect("favorites navigation");
        assert!(root.submit_command(command));
        let tab = root.state.tabs().active_tab();
        assert_eq!(
            tab.history.current().map(|entry| entry.location.clone()),
            Some(explorer_model::LocationDescriptor::synthetic(
                explorer_model::SyntheticRoot::Favorites
            ))
        );
        let snapshot = tab.visible_snapshot().expect("favorites snapshot");
        let names: Vec<_> = snapshot
            .entries()
            .iter()
            .map(|entry| entry.display_name.as_str())
            .collect();
        assert_eq!(names, ["super", "portable", "script", "tool"]);
        assert!(snapshot.entries()[0].is_container);
        assert!(snapshot.entries()[1].is_container);
        assert!(!snapshot.entries()[2].is_container);
        assert!(!snapshot.entries()[3].is_container);
        assert_eq!(root.state.bookmark_id_for_row(3), Some(file_bookmark_id));
        assert_eq!(
            snapshot.entries()[2].location.lua_bookmark_id(),
            Some(
                root.state
                    .bookmarks()
                    .entries()
                    .iter()
                    .find(|bookmark| bookmark.name == "script")
                    .expect("lua bookmark")
                    .id
            )
        );

        let nested = explorer_model::LocationDescriptor::favorites_folder(folder_id);
        let command = root
            .state
            .begin_active_navigation(nested.clone(), false)
            .expect("nested favorites navigation");
        assert!(root.submit_command(command));
        let tab = root.state.tabs().active_tab();
        assert_eq!(
            tab.history.current().map(|entry| entry.location.clone()),
            Some(nested)
        );
        let nested_names: Vec<_> = tab
            .visible_snapshot()
            .expect("nested snapshot")
            .entries()
            .iter()
            .map(|entry| entry.display_name.as_str())
            .collect();
        assert_eq!(nested_names, ["nested"]);
        assert!(root.state.active_presentation().can_go_up);
    }

    #[test]
    fn open_item_dispatches_lua_bookmarks_instead_of_shell_open() {
        let source = include_str!("lib.rs");
        let open_item = source
            .split("if let ExplorerAction::OpenItem { row_index, new_tab } = action")
            .nth(1)
            .expect("OpenItem handler");
        let handler = open_item
            .split("if let ExplorerAction::OpenExtensionViewItem")
            .next()
            .expect("OpenItem body");
        assert!(handler.contains("bookmark_id_for_row"));
        assert!(handler.contains("ActivateBookmark"));
        let open_focused = source
            .split("if action == ExplorerAction::OpenFocused")
            .nth(1)
            .expect("OpenFocused handler");
        let focused = open_focused
            .split("if action == ExplorerAction::CreateFolder")
            .next()
            .expect("OpenFocused body");
        assert!(focused.contains("bookmark_id_for_row"));
        assert!(focused.contains("ActivateBookmark"));
    }

    #[test]
    fn bookmark_activation_dismisses_browse_menus_before_target_lookup() {
        let source = include_str!("lib.rs");
        let branch = source
            .split("if let ExplorerAction::ActivateBookmark { id } = action")
            .nth(1)
            .expect("bookmark activation branch");
        let dismiss = branch
            .find("dismiss_bookmark_browse_menus")
            .expect("browse menus are dismissed");
        let lookup = branch
            .find(".bookmarks()")
            .expect("bookmark lookup follows dismissal");
        assert!(dismiss < lookup);
    }

    #[test]
    fn bookmark_drop_cue_and_place_are_handled_without_dismissing_the_open_folder() {
        let source = include_str!("lib.rs");
        assert!(
            source.contains("ExplorerAction::UpdateBookmarkDropCue"),
            "drag-move must keep the Firefox insert cue in view state"
        );
        assert!(
            source.contains("ExplorerAction::CommitBookmarkDrop"),
            "dropping on a caret or line must commit the live insert cue"
        );
        let cue = source
            .split("if let ExplorerAction::UpdateBookmarkDropCue")
            .nth(1)
            .expect("cue handler");
        assert!(
            cue.contains("update_bookmark_drop_cue"),
            "the cue action must write through the shared reducer"
        );
        let commit = source
            .split("if let ExplorerAction::CommitBookmarkDrop")
            .nth(1)
            .expect("commit handler");
        assert!(
            commit.contains("commit_bookmark_drop"),
            "CommitBookmarkDrop must apply the live insert cue from view state"
        );
    }

    #[test]
    fn bookmark_folder_menu_dismisses_on_window_blur_and_escape() {
        let source = include_str!("lib.rs");
        let render = source
            .split("impl Render for ExplorerRoot")
            .nth(1)
            .expect("root render exists");
        assert!(render.contains(
            "let window_deactivated = self.window_was_active && !window.is_window_active();"
        ));
        assert!(render.contains("if window_deactivated {"));
        assert!(render.contains("self.state.dismiss_bookmark_browse_menus();"));
        assert!(render.contains("this.state.bookmark_folder_menu().is_some()"));
        assert!(render.contains("event.keystroke.key == \"escape\""));
    }

    #[test]
    fn bookmark_toolbar_context_menu_ignores_passive_pointer_moves() {
        let source = include_str!("lib.rs");
        let dismiss = source
            .split("if self.state.bookmark_toolbar_context_menu().is_some()")
            .nth(1)
            .expect("toolbar context dismiss")
            .split("if self.state.bookmark_context_menu().is_some()")
            .next()
            .expect("toolbar context dismiss body");
        assert!(
            dismiss.contains("is_passive_pointer_action"),
            "file-view mouse moves must not dismiss the toolbar context menu"
        );
    }

    #[test]
    fn add_bookmark_folder_opens_create_editor_without_creating_first() {
        let source = include_str!("lib.rs");
        let add = source
            .split("if let ExplorerAction::AddBookmarkFolder { parent_id } = action")
            .nth(1)
            .expect("AddBookmarkFolder handler")
            .split("if let ExplorerAction::EditBookmarkFolder { id } = action")
            .next()
            .expect("AddBookmarkFolder body");
        assert!(
            add.contains("begin_new_bookmark_folder_editor"),
            "Add folder must open the compact create popup"
        );
        assert!(add.contains("present_bookmark_folder_editor_window"));
        assert!(
            !add.contains("add_bookmark_folder("),
            "Add folder must not create a folder before the user saves"
        );
        let edit = source
            .split("if let ExplorerAction::EditBookmarkFolder { id } = action")
            .nth(1)
            .expect("EditBookmarkFolder handler")
            .split("if action == ExplorerAction::CancelBookmarkFolderEditor")
            .next()
            .expect("EditBookmarkFolder body");
        assert!(edit.contains("begin_bookmark_folder_editor"));
        assert!(edit.contains("present_bookmark_folder_editor_window"));
    }

    #[test]
    fn bookmark_backup_parser_rejects_invalid_clipboard_without_partial_state() {
        assert!(super::parse_bookmark_backup("not bookmark json").is_err());
        let empty = explorer_model::Bookmarks::default();
        let encoded = serde_json::to_string(&empty).expect("serialize bookmark backup");
        assert_eq!(
            super::parse_bookmark_backup(&encoded).expect("parse bookmark backup"),
            empty
        );
    }
}
