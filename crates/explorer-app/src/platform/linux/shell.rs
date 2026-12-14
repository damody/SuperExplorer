//! Linux implementation of the `explorer_shell_win` surface the application composes.
//!
//! On Windows `crate::shell` is a plain re-export of `explorer_shell_win`; on Linux it is this
//! module. Items keep the Windows names so the composition root stays platform-neutral; each
//! stub names the porting phase (see `docs/UBUNTU_SUPPORT_PLAN.md`) that replaces it.

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        mpsc::{Receiver, SyncSender},
    },
    time::{Duration, Instant},
};

use explorer_common::{ExplorerError, ExplorerErrorKind};
use explorer_model::{
    CancellationToken, ClipboardMode, DragEffect, ExplorerCommand, ExplorerEvent, ExplorerService,
    ExplorerServiceError, ItemDescriptor, LocationDescriptor, LockOwner,
    LockOwnerDiscoveryRequest, LockOwnerDiscoveryTerminal, PersistedQuickAccessPin,
    SearchEngineAvailability, ShellNewItemDescriptor,
};
use explorer_shell_linux::LinuxShellService;

#[path = "desktop_transfer.rs"]
pub mod desktop_transfer;

fn unsupported(operation: &str, phase: &str) -> ExplorerError {
    ExplorerError::new(
        ExplorerErrorKind::Availability,
        operation,
        false,
        "此平台尚未支援這項功能。",
        format!(
            "{}: {operation} (planned for {phase})",
            explorer_shell_linux::UNSUPPORTED_ON_LINUX_OPERATION_PREFIX
        ),
    )
}

// ---------------------------------------------------------------------------------------------
// Service handle (Windows: the Shell STA).

/// Startup/shutdown failure of the platform shell service.
#[derive(Debug, thiserror::Error)]
pub enum ShellStaError {
    #[error("failed to start the Linux shell service: {0}")]
    Spawn(#[source] std::io::Error),
}

/// Owns the [`LinuxShellService`]; mirrors `ShellStaHandle`'s lifecycle API.
pub struct ShellStaHandle {
    service: Arc<LinuxShellService>,
}

impl ShellStaHandle {
    /// # Errors
    ///
    /// Returns [`ShellStaError::Spawn`] when the dispatcher thread cannot start.
    pub fn start() -> Result<Self, ShellStaError> {
        Ok(Self {
            service: Arc::new(
                LinuxShellService::start_with_desktop(desktop_transfer::desktop())
                    .map_err(ShellStaError::Spawn)?,
            ),
        })
    }

    /// Workers are detached per request and exit with the process.
    ///
    /// # Errors
    ///
    /// Never fails on Linux.
    pub const fn shutdown_and_join(&self, _timeout: Duration) -> Result<(), ShellStaError> {
        Ok(())
    }
}

impl ExplorerService for ShellStaHandle {
    fn submit(&self, command: ExplorerCommand) -> Result<(), ExplorerServiceError> {
        self.service.submit(command)
    }

    fn try_recv(&self) -> Result<Option<ExplorerEvent>, ExplorerServiceError> {
        self.service.try_recv()
    }
}

/// Windows installs a vectored exception logger; Rust panics are already logged on Linux.
pub const fn install_native_crash_log() {}

/// Describes the platform boundary without exposing native types to consumers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ShellPlatform {
    pub requires_sta: bool,
}

impl ShellPlatform {
    pub const fn linux() -> Self {
        Self {
            requires_sta: false,
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Opening items and terminals.

/// Opens a location with its default application without blocking the caller.
///
/// # Errors
///
/// Returns an error for non-filesystem locations or when no launcher can be spawned.
#[expect(
    clippy::needless_pass_by_value,
    reason = "same signature as explorer_shell_win"
)]
pub fn open_default_detached(descriptor: LocationDescriptor) -> Result<(), ExplorerError> {
    let Some(path) = descriptor.path() else {
        return Err(unsupported("open item", "L3"));
    };
    explorer_shell_linux::open_default_detached(path).map_err(|error| {
        ExplorerError::new(
            ExplorerErrorKind::Availability,
            "open item",
            true,
            "找不到可開啟這個檔案的應用程式。",
            error.to_string(),
        )
    })
}

/// freedesktop thumbnail (shared `~/.cache/thumbnails`, image crate, system `.thumbnailer`) for
/// requests the trusted in-process raster decoder declined. Blocks the calling worker thread.
pub fn load_thumbnail_blocking(
    context: &explorer_model::RequestContext,
    key: &explorer_model::ThumbnailRequestKey,
    location: &LocationDescriptor,
    cache_only: bool,
) -> explorer_model::ThumbnailTerminal {
    explorer_shell_linux::load_thumbnail_blocking(context, key, location, cache_only)
}

/// Opens the desktop's terminal (gsettings default terminal, `x-terminal-emulator`, then common
/// emulators) in `working_directory`, or the home folder when none is given.
///
/// # Errors
///
/// Returns an error when no terminal emulator can be started.
pub fn launch_command_prompt(working_directory: Option<&Path>) -> std::io::Result<()> {
    let directory = working_directory
        .map(Path::to_path_buf)
        .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("/"));
    explorer_shell_linux::open_terminal(&directory)
        .map_err(|error| std::io::Error::other(error.technical_detail))
}

// ---------------------------------------------------------------------------------------------
// Clipboard and drag & drop: `x-special/gnome-copied-files` / `text/uri-list` through the GPUI
// clipboard bridge (`desktop_transfer`).

/// Private target carrying the ownership token of a clipboard this app published.
const TOKEN_MIME: &str = "application/x-superexplorer-clipboard-token";

/// Changes whenever the clipboard contents change; never blocks (safe on the UI thread).
pub fn native_clipboard_sequence() -> u32 {
    use explorer_linux_fileops::transfer::DesktopTransfer as _;
    desktop_transfer::desktop().sequence()
}

/// Reads local files from the clipboard (GNOME, KDE and uri-list targets).
///
/// # Errors
///
/// Never; an empty or non-file clipboard reads as `None`.
#[expect(clippy::type_complexity, reason = "same signature as explorer_shell_win")]
pub fn read_native_file_clipboard_with_token()
-> Result<Option<(Vec<ItemDescriptor>, ClipboardMode, Option<[u8; 32]>)>, ExplorerError> {
    use explorer_linux_fileops::transfer::DesktopTransfer as _;
    let desktop = desktop_transfer::desktop();
    let Some(files) =
        explorer_linux_fileops::clipboard::ClipboardFiles::decode(|mime| desktop.read_clipboard(mime))
    else {
        return Ok(None);
    };
    let items = files
        .paths
        .iter()
        .map(|path| ItemDescriptor {
            id: explorer_shell_linux::filesystem_item_id(path),
            location: LocationDescriptor::file_system(path),
        })
        .collect();
    let token = desktop
        .read_clipboard(TOKEN_MIME)
        .and_then(|bytes| <[u8; 32]>::try_from(bytes.as_slice()).ok());
    Ok(Some((items, files.mode, token)))
}

/// Publishes local files on the clipboard for every file manager, with an optional private
/// ownership token.
///
/// # Errors
///
/// Fails for non-local items or when the desktop refuses clipboard ownership.
#[expect(
    clippy::needless_pass_by_value,
    reason = "same signature as explorer_shell_win"
)]
pub fn publish_native_file_clipboard_with_token(
    items: Vec<ItemDescriptor>,
    mode: ClipboardMode,
    token: Option<[u8; 32]>,
) -> Result<(), ExplorerError> {
    use explorer_linux_fileops::{clipboard, transfer::DesktopTransfer as _};
    let paths = items
        .iter()
        .map(|item| item.location.path().map(Path::to_path_buf))
        .collect::<Option<Vec<PathBuf>>>()
        .ok_or_else(|| unsupported("publish virtual items to the clipboard", "L1"))?;
    let files = clipboard::ClipboardFiles { mode, paths };
    let mut formats: Vec<(String, Vec<u8>)> = clipboard::OFFERED_TARGETS
        .iter()
        .filter_map(|mime| files.encode(mime).map(|bytes| ((*mime).to_owned(), bytes)))
        .collect();
    if let Some(token) = token {
        formats.push((TOKEN_MIME.to_owned(), token.to_vec()));
    }
    if desktop_transfer::desktop().write_clipboard(formats) {
        Ok(())
    } else {
        Err(ExplorerError::new(
            ExplorerErrorKind::Availability,
            "publish file clipboard",
            true,
            "無法寫入剪貼簿，請先點一下視窗再試一次。",
            "desktop refused clipboard ownership",
        ))
    }
}

/// Cross-filesystem drags copy, as in Explorer and Nautilus; the drop target applies Shift itself.
pub const fn requested_cross_filesystem_drag_effect() -> DragEffect {
    DragEffect::Copy
}

pub const fn take_last_native_drag_effect() -> Option<DragEffect> {
    None
}

/// Drag start distance in physical pixels (GTK's default `gtk-dnd-drag-threshold` is 8).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SystemDragThreshold {
    pub x: i32,
    pub y: i32,
}

impl SystemDragThreshold {
    pub const fn current() -> Self {
        Self { x: 8, y: 8 }
    }

    #[allow(
        clippy::cast_precision_loss,
        reason = "drag metrics are small integral values"
    )]
    pub fn logical_at_scale(self, scale: f32) -> (f32, f32) {
        let scale = if scale.is_finite() {
            scale.max(0.01)
        } else {
            1.0
        };
        (self.x as f32 / scale, self.y as f32 / scale)
    }
}

// ---------------------------------------------------------------------------------------------
// Owned popup menus (details-column header menu). TODO(L2): GPUI-drawn popup.

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum OwnedPopupActivation {
    #[default]
    Terminal,
    PersistentToggle,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OwnedPopupMenuItem {
    pub label: String,
    pub checked: bool,
    pub enabled: bool,
    pub activation: OwnedPopupActivation,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum OwnedPopupMenuEntry {
    Item(OwnedPopupMenuItem),
    Separator,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PersistentPopupEvent {
    pub session_id: u64,
    pub command_index: usize,
    pub checked: bool,
}

#[derive(Clone, Debug)]
pub struct PersistentPopupPublisher {
    _tx: SyncSender<PersistentPopupEvent>,
}

pub fn persistent_popup_session(
    _session_id: u64,
) -> (PersistentPopupPublisher, Receiver<PersistentPopupEvent>) {
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    (PersistentPopupPublisher { _tx: tx }, rx)
}

/// # Errors
///
/// Always: native popup menus are Win32-only; the UI keeps its in-window menus.
pub fn show_owned_popup_menu_with_persistence(
    _owner_window: u64,
    _x: i32,
    _y: i32,
    _entries: &[OwnedPopupMenuEntry],
    _dark: bool,
    _immersive: bool,
    _persistence: Option<&PersistentPopupPublisher>,
) -> Result<Option<usize>, ExplorerError> {
    Err(unsupported("show owned popup menu", "L2"))
}

// ---------------------------------------------------------------------------------------------
// Lock owners: `/proc/*/fd`, `/proc/*/cwd`, `/proc/*/maps` (explorer-linux-system).

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CurrentDirectoryOwnerMatch {
    pub resource_index: usize,
    pub owners: Vec<LockOwner>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CurrentDirectoryOwnerBatchTerminal {
    Complete(Vec<CurrentDirectoryOwnerMatch>),
    Cancelled,
    DeadlineElapsed,
    Unavailable(ExplorerError),
}

/// One `/proc` pass answers a whole lock-owner column batch. The per-file query the column makes
/// right after reads these owners instead of scanning `/proc` again for every file.
static RECENT_OWNER_SCAN: std::sync::Mutex<
    Option<(Instant, std::collections::HashMap<PathBuf, Vec<LockOwner>>)>,
> = std::sync::Mutex::new(None);
const RECENT_OWNER_SCAN_TTL: Duration = Duration::from_secs(2);

fn recent_owners(path: &Path) -> Option<Vec<LockOwner>> {
    let scan = RECENT_OWNER_SCAN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (scanned_at, owners) = scan.as_ref()?;
    (scanned_at.elapsed() <= RECENT_OWNER_SCAN_TTL)
        .then(|| owners.get(path).cloned())
        .flatten()
}

/// Processes holding each resource (cwd, open files, or maps inside it), in one `/proc` pass.
pub fn discover_current_directory_owners_read_only(
    resources: &[PathBuf],
    is_cancelled: &(dyn Fn() -> bool + Sync),
    deadline: Option<Instant>,
) -> CurrentDirectoryOwnerBatchTerminal {
    let deadline = deadline.unwrap_or_else(|| Instant::now() + Duration::from_secs(10));
    let Some(per_resource) =
        explorer_linux_system::lock_owners::discover_each(resources, deadline, &|| is_cancelled())
    else {
        return if is_cancelled() {
            CurrentDirectoryOwnerBatchTerminal::Cancelled
        } else {
            CurrentDirectoryOwnerBatchTerminal::DeadlineElapsed
        };
    };
    *RECENT_OWNER_SCAN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((
        Instant::now(),
        resources.iter().cloned().zip(per_resource.iter().cloned()).collect(),
    ));
    let matches = per_resource
        .into_iter()
        .enumerate()
        .filter(|(_, owners)| !owners.is_empty())
        .map(|(resource_index, owners)| CurrentDirectoryOwnerMatch {
            resource_index,
            owners,
        })
        .collect();
    CurrentDirectoryOwnerBatchTerminal::Complete(matches)
}

/// Discover-only `/proc` scan used by the extension composition root. No process-control
/// operation is reachable through this function.
pub fn discover_lock_owners_read_only(
    request: &LockOwnerDiscoveryRequest,
    cancellation: &CancellationToken,
) -> LockOwnerDiscoveryTerminal {
    let paths: Vec<PathBuf> = request
        .resources
        .iter()
        .filter_map(|resource| resource.path().map(ToOwned::to_owned))
        .collect();
    if paths.is_empty() {
        return LockOwnerDiscoveryTerminal::Empty;
    }
    let recent: Option<Vec<LockOwner>> = paths
        .iter()
        .map(|path| recent_owners(path))
        .collect::<Option<Vec<_>>>()
        .map(|owners| owners.into_iter().flatten().collect());
    if let Some(owners) = recent {
        return if owners.is_empty() {
            LockOwnerDiscoveryTerminal::Empty
        } else {
            LockOwnerDiscoveryTerminal::Ready(owners)
        };
    }
    match explorer_linux_system::lock_owners::discover(
        &paths,
        Instant::now() + Duration::from_secs(10),
        &|| cancellation.is_cancelled(),
    ) {
        Some(owners) if owners.is_empty() => LockOwnerDiscoveryTerminal::Empty,
        Some(owners) => LockOwnerDiscoveryTerminal::Ready(owners),
        None if cancellation.is_cancelled() => LockOwnerDiscoveryTerminal::Cancelled,
        None => LockOwnerDiscoveryTerminal::DeadlineElapsed,
    }
}

// ---------------------------------------------------------------------------------------------
// Search, folder index, caches.

/// MFT does not exist on Linux; the Everything slot is plocate (when installed with a
/// database); file enumeration works for local paths.
pub fn probe_search_engine_availability(location: &LocationDescriptor) -> SearchEngineAvailability {
    explorer_linux_system::search::engine_availability(
        location,
        explorer_linux_system::search::plocate_available().is_some(),
    )
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IndexedFolderEntryV1 {
    pub path: PathBuf,
    pub bytes: u64,
    pub is_directory: bool,
}

/// # Errors
///
/// Always: the Everything index is Windows-only. TODO(L3): Linux folder-size service.
pub fn query_folder_index(
    _root: &Path,
    _max_entries: usize,
    _cancelled: impl Fn() -> bool,
) -> Result<Vec<IndexedFolderEntryV1>, String> {
    Err("Everything 索引只在 Windows 提供。".to_owned())
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ShellDiskCacheStatsV1 {
    pub bytes: u64,
    pub limit_bytes: u64,
    pub entries: u64,
    pub hits: u64,
    pub misses: u64,
    pub rejections: u64,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Bc7PipelineStatsV1 {
    pub active_encoders: u64,
    pub peak_active_encoders: u64,
    pub active_staging_bytes: u64,
    pub peak_staging_bytes: u64,
    pub encode_count: u64,
    pub encode_errors: u64,
    pub total_encode_micros: u64,
    pub max_encode_micros: u64,
    pub staging_limit_bytes: u64,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Bc7JobStatsV1 {
    pub queued_jobs: u64,
    pub queue_limit: u64,
    pub peak_queued_jobs: u64,
    pub active_jobs: u64,
    pub concurrency_limit: u64,
    pub peak_active_jobs: u64,
    pub reserved_staging_bytes: u64,
    pub staging_limit_bytes: u64,
    pub peak_reserved_staging_bytes: u64,
    pub submitted_jobs: u64,
    pub completed_jobs: u64,
    pub duplicate_jobs: u64,
    pub overload_rejections: u64,
    pub oversized_rejections: u64,
    pub cancelled_jobs: u64,
    pub stale_jobs: u64,
    pub persist_errors: u64,
    pub fallbacks: u64,
}

/// TODO(L2): report the Linux icon/thumbnail caches.
pub fn icon_disk_cache_stats() -> ShellDiskCacheStatsV1 {
    ShellDiskCacheStatsV1::default()
}

pub fn thumbnail_disk_cache_stats() -> ShellDiskCacheStatsV1 {
    ShellDiskCacheStatsV1::default()
}

pub fn bc7_pipeline_stats() -> Bc7PipelineStatsV1 {
    Bc7PipelineStatsV1::default()
}

pub fn bc7_job_stats() -> Bc7JobStatsV1 {
    Bc7JobStatsV1::default()
}

pub const fn set_shell_disk_cache_limits(_icon_bytes: u64, _thumbnail_bytes: u64) {}

pub const fn set_shell_bc7_runtime_gates(_icon_enabled: bool, _thumbnail_enabled: bool) {}

// ---------------------------------------------------------------------------------------------
// Windows-only integrations with no Linux counterpart.

pub const fn tortoise_git_is_installed() -> bool {
    false
}

/// TODO(L2): `~/Templates` (`XDG_TEMPLATES_DIR`) entries as "New" items.
pub fn registered_shell_new_items_in_worker() -> Vec<ShellNewItemDescriptor> {
    Vec::new()
}

/// First-launch Quick Access seed: the GTK bookmarks (`~/.config/gtk-3.0/bookmarks`) that
/// Nautilus and the GTK file chooser share, keeping only folders that still exist.
///
/// # Errors
///
/// Never fails; an unreadable bookmarks file imports nothing.
pub fn snapshot_windows_explorer_pinned_folders() -> Result<Vec<PersistedQuickAccessPin>, String> {
    let home = explorer_linux_system::xdg_dirs::home_dir();
    Ok(explorer_linux_system::bookmarks::load(&home)
        .into_iter()
        .filter(|bookmark| bookmark.path.is_dir())
        .zip(0_u32..)
        .map(|(bookmark, order)| PersistedQuickAccessPin {
            location: LocationDescriptor::file_system(bookmark.path),
            display_name: bookmark.label,
            order,
        })
        .collect())
}
