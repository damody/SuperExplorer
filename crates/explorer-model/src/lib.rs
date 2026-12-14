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
//! Pure application state with no GPUI, filesystem, or COM dependencies.
#![allow(
    clippy::must_use_candidate,
    reason = "the model exposes many inexpensive constructors and state queries; requiring every caller to consume them would add noise without preventing resource loss"
)]

mod bookmark;
mod cache_budget;
mod cache_telemetry;
mod column_view;
mod context_menu;
mod domain;
mod drag_drop;
mod file_presentation;
mod lock_recovery;
mod namespace;
mod navigation;
mod operation;
mod preview;
mod protocol;
mod remote;
mod session;
mod thumbnail;
mod window;

use explorer_common::LifecyclePhase;

pub use bookmark::{
    Bookmark, BookmarkFolder, BookmarkFolderId, BookmarkId, BookmarkMutation, BookmarkTarget,
    Bookmarks,
};
pub use cache_budget::{
    CACHE_BUDGET_DESCRIPTORS_V1, CACHE_BUDGET_SLIDER_STOPS_MB_V1, CacheBudgetDescriptorV1,
    CacheBudgetIdV1, CacheBudgetSettingsV1, DEFAULT_FOLDER_SIZE_CACHE_TTL_SECONDS,
    FOLDER_SIZE_CACHE_TTL_MAX_SECONDS, FOLDER_SIZE_CACHE_TTL_SLIDER_STOPS_SECONDS_V1,
    cache_budget_descriptor,
};
pub use cache_telemetry::{
    Bc7PipelineTelemetryV1, CacheTelemetryAvailabilityV1, CacheTelemetryCategoryV1,
    CacheTelemetryCountersV1, CacheTelemetryEntryV1, CacheTelemetryIdV1,
    CacheTelemetrySnapshotErrorV1, CacheTelemetrySnapshotV1, CacheTelemetrySubtotalV1,
    CacheTelemetryValueV1, MAX_CACHE_TELEMETRY_ENTRIES,
};
pub use column_view::{
    COLUMN_LOAD_CONCURRENCY, COLUMN_PREVIEW_WIDTH_DEFAULT, COLUMN_PREVIEW_WIDTH_MAX,
    COLUMN_PREVIEW_WIDTH_MIN, COLUMN_ROW_HEIGHT, COLUMN_STRIP_MIN_SPAN, COLUMN_WIDTH_DEFAULT,
    COLUMN_WIDTH_MAX, COLUMN_WIDTH_MIN, ColumnBranch, ColumnBranchStore, ColumnCycleOutcome,
    ColumnFault, ColumnFilesystemIdentity, ColumnLevel, ColumnLoadCoordinator, ColumnLoadRequest,
    ColumnNavigationSession, ColumnPhase, ColumnSelectEffect, clamp_column_horizontal_offset,
    column_layout_spans, column_listing_rejected, column_resolved_key, column_visible_row_bounds,
    columns_location_eligible, effective_view_mode, filesystem_column_chain,
    normalized_column_preview_width, normalized_column_width, normalized_column_widths,
    reveal_column_offset, visible_column_range,
};
pub use context_menu::{
    ContextMenuColorScheme, ContextMenuHostCommand, ContextMenuInvocationProfile,
    ContextMenuOutcome, ContextMenuPaletteRgb8, ContextMenuRequest, ContextMenuSession,
    ContextMenuSessionState, ContextMenuVisualMetrics, MenuPoint,
    WINDOWS_CONTEXT_MENU_DARK_PALETTE, WINDOWS_CONTEXT_MENU_LIGHT_PALETTE,
    WINDOWS_CONTEXT_MENU_VISUAL_METRICS,
};
pub use domain::{
    CancellationRegistration, CancellationSignalReport, CancellationToken, FileSystemKind,
    Generation, LINUX_NAMESPACE, LocationDescriptor, LocationDescriptorValidationError,
    MAX_LOCATION_DESCRIPTOR_BYTES, RequestContext, RequestRejection, ShellItemId, SyntheticRoot,
    TabId, VirtualLocationDescriptor, is_wsl_distribution_root_path, is_wsl_unc_path,
    network_unc_parts, wsl_unc_distribution_name,
};
pub use drag_drop::{
    AutoScrollDirection, DragButton, DragEffect, DragModifiers, DragSession, DragSessionState,
    DropTargetKind, DropTargetSnapshot, default_filesystem_drop_effect,
    filesystem_drop_destination_is_valid, negotiate_effect, negotiate_filesystem_drop_effect,
};
pub use explorer_common::RequestId;
pub use explorer_i18n::AppLocale;
pub use file_presentation::{
    RemoteFileIconKind, RemoteFilePresentation, classify_remote_file_name,
};
pub use lock_recovery::{
    DeleteLockKind, LockOwner, LockOwnerApplicationType, LockOwnerCloseOutcome,
    LockOwnerCloseRequest, LockOwnerCloseResult, LockOwnerCloseTerminal, LockOwnerDiscoveryRequest,
    LockOwnerDiscoveryTerminal, LockOwnerEligibility, LockOwnerIdentity,
};
pub use namespace::{
    DynamicColumnDescriptor, HomeAggregationState, NamespaceAvailability, NamespaceCapabilities,
    NamespaceCommand, NamespaceItem, NamespaceRoot, PropertyKey, PropertyValue,
    QuickAccessMutation, QuickAccessPin, QuickAccessPins, RecentItems, RecentNamespaceItem,
    ShellIdentity, UnavailableReason, aggregate_home, aggregate_home_state,
    namespace_command_enabled,
};
pub use navigation::{
    AddressBarMode, AddressBarState, BreadcrumbIconHint, BreadcrumbMenuItem, BreadcrumbSegment,
    BreadcrumbSegmentId, ColumnAlignment, ColumnApplicability, ColumnCost, ColumnDescriptor,
    ColumnFileSystems, ColumnId, ColumnIdError, ColumnLayoutEntry, ColumnRegistry,
    ColumnRegistryError, ColumnSortSemantics, ColumnValueType, DEFAULT_ICON_CACHE_MEMORY_MB,
    DEFAULT_MFT_FOLDER_CACHE_MEMORY_MB, DEFAULT_TAB_MAX_WIDTH, DEFAULT_TAB_MIN_WIDTH,
    DEFAULT_TAB_ROW_COUNT, DEFAULT_THUMBNAIL_CACHE_MEMORY_MB, DirectorySnapshot, DirectoryState,
    DriveAvailability, DriveKind, DriveMetadata, FileEntry, FileEntryMetadata, HistoryEntry,
    MAX_ICON_CACHE_MEMORY_MB, MAX_MFT_FOLDER_CACHE_MEMORY_MB, MAX_TAB_MAX_WIDTH, MAX_TAB_MIN_WIDTH,
    MAX_TAB_ROW_COUNT, MAX_THUMBNAIL_CACHE_MEMORY_MB, MIN_MFT_FOLDER_CACHE_MEMORY_MB,
    MIN_TAB_MAX_WIDTH, MIN_TAB_MIN_WIDTH, MIN_TAB_ROW_COUNT, MenuFocusMovement, NavigationHistory,
    OrderedColumnLayout, PresentationChange, SelectionModel, SnapshotAppendMark, SortDescriptor,
    SortDirection, TAB_MIN_WIDTH_STEP, TabRequestScopes, TabSearchState, TabState, TabViewState,
    ViewAnchor, ViewMode, ViewSettings, default_icon_size_for_mode, effective_icon_size,
    format_unix_mode, location_breadcrumbs, normalized_icon_cache_memory_mb,
    normalized_mft_folder_cache_memory_mb, normalized_tab_max_width, normalized_tab_min_width,
    normalized_tab_row_count, normalized_thumbnail_cache_memory_mb,
};
pub use operation::{
    JournalEntry, JournalInverse, JournalPreimage, JournalValidation, OperationCenterState,
    OperationJournal, OperationPhase, OperationRecord, OperationStateError, RenameCommitTrigger,
    RenameEditorState, WindowsFileNameError, validate_windows_file_name,
};
pub use preview::{
    PreviewDeadlinePolicy, PreviewEligibility, PreviewFallback, PreviewHandlerIdentity,
    PreviewHostBounds, PreviewHostCommand, PreviewHostError, PreviewHostTerminal,
    PreviewInitializationMode, PreviewLifecycle, PreviewOperation, PreviewRegistrationSource,
    PreviewRequestIdentity, PreviewSelection, PreviewTransitionError,
};
pub use protocol::{
    ApkInstallStatus, BaseIconClass, BaseIconKey, Bc7RasterPayload, BreadcrumbTerminal,
    ClipboardMode, ClipboardState, ColumnListingTerminal, CompressedRasterKind, ConflictDecision,
    DataTransferRequest, DirectoryDelta, ExplorerCommand, ExplorerEvent, ExplorerService,
    ExplorerServiceError, FileOperationFlags, FileOperationKind, FileOperationRequest,
    IconInvalidationEpochs, ItemDescriptor, LocationMetadata, OpenDisposition,
    OperationItemOutcome, OperationItemResult, OperationProgress, OperationTerminal, SearchBackend,
    SearchEngineAvailability, SearchEngineFacts, SearchEnginePreference, SearchEngineSupport,
    SearchInput, SearchSourcePhase, SearchSourceStatus, SearchTerminal, ShellContextMenuTarget,
    ShellIconFallbackReason, ShellIconKey, ShellIconPayload, ShellIconPayloadError, ShellIconTheme,
    ShellNewItemDescriptor, ShellNewItemRecipe, ShellNewValidationError, TerminalLedger,
    TerminalViolation, TransferEffects, TransferProgressPhase, base_icon_key, classify_base_icon,
    is_executable_drop_target, normalize_apk_notice_text, search_engine_availability,
};
pub use remote::{
    FtpAddressInput, FtpAuthKind, FtpDataMode, FtpEncoding, FtpProfile, FtpProfileError,
    FtpSecurityMode, GDRIVE_CONNECT_LOCATION, GdriveProfile, GdriveProfileError,
    HostIdentityCollapse, NetworkPlace, NetworkPlaceChange, RemoteAddress, RemoteAddressError,
    RemoteProviderCapabilities, RemoteProviderKind, SftpAddressInput, SftpProfile,
    SftpProfileError, classify_network_place_update, collapse_ftp_profiles_to_host,
    collapse_sftp_profiles_to_host, is_gdrive_connect_location, is_remote_provider_id,
    new_remote_container_identity, remember_network_place, remote_container_identity,
};
pub use session::{
    MAX_PERSISTED_WINDOWS, PersistedColumn, PersistedColumnLayoutEntry, PersistedColumnWidths,
    PersistedExtensionSort, PersistedHistoryEntry, PersistedQuickAccessPin, PersistedRect,
    PersistedSessionEnvelope, PersistedSessionPayload, PersistedSort, PersistedSortDirection,
    PersistedTab, PersistedViewMode, PersistedViewSettings, PersistedWindow, PersistedWindowId,
    PersistedWindowPlacement, RestorePlan, SESSION_SCHEMA_VERSION, SessionLoadOutcome,
    SessionLoadSource, SessionProvenance, SessionResetScope, SessionStore, SessionStoreError,
    SessionValidationError,
};
pub use thumbnail::{
    ThumbnailConsumer, ThumbnailFallbackReason, ThumbnailMode, ThumbnailPixelError,
    ThumbnailPixels, ThumbnailPriority, ThumbnailProviderOutcome, ThumbnailRequest,
    ThumbnailRequestKey, ThumbnailSource, ThumbnailStatus, ThumbnailTerminal, ThumbnailViewport,
    normalize_thumbnail_provider_outcome, view_mode_thumbnail_policy,
};
pub use window::{
    ExplorerWindowState, TabCloseOutcome, TabPresentationSnapshot, TabStateInvariantError,
    WindowEventOutcome, WindowInvariantError,
};

/// Transitional source alias for callers that have not yet renamed their event labels. Runtime
/// state is `ColumnId`; new APIs must name that type directly.
pub type SortColumn = ColumnId;

/// Compatibility constants for pre-layout UI controls. Width preferences themselves live only in
/// `OrderedColumnLayout`.
pub struct DetailsColumnWidths;

impl DetailsColumnWidths {
    pub const MINIMUM: u16 = OrderedColumnLayout::MINIMUM_WIDTH;
    pub const MAXIMUM: u16 = OrderedColumnLayout::MAXIMUM_WIDTH;
}

/// The smallest composition state used while the workspace is bootstrapped.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WorkspaceModel {
    lifecycle: LifecyclePhase,
}

impl WorkspaceModel {
    /// Creates the initial model before services are started.
    pub const fn new() -> Self {
        Self {
            lifecycle: LifecyclePhase::Created,
        }
    }

    /// Returns the current process lifecycle visible to the model.
    pub const fn lifecycle(&self) -> LifecyclePhase {
        self.lifecycle
    }
}

impl Default for WorkspaceModel {
    fn default() -> Self {
        Self::new()
    }
}
