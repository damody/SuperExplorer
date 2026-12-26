//! Exhaustive UI-action latency and smoke gate.
//!
//! Every `ExplorerAction` variant gets one representative sample that operates on a realistic
//! window state (10,000-entry directory, selection, two tabs, bookmark tree). Each sample is
//! dispatched through both pointer and keyboard sources, from a fresh copy of the fixture and in
//! one long sequential session, and must:
//!
//! * not panic, and
//! * return within [`UI_REACTION_BUDGET`] (100 ms, debug build).
//!
//! Two layers are covered:
//!
//! 1. the synchronous reducer `actions::dispatch_action` on `AppViewState`, and
//! 2. the full window handler `ExplorerRoot::handle_action` (via `dispatch_action_for_test`) in a
//!    GPUI `TestAppContext`, which is the same entry point used by the secondary-window
//!    dispatchers (`dispatch_bookmark_manager_action`, `dispatch_folder_options_action`,
//!    `dispatch_bookmark_editor_action`, `dispatch_transfer_window_action`, ...).
//!
//! Completeness is enforced twice: `setup_for` is an exhaustive `match` with no wildcard arm, so
//! a new variant fails to compile until it is classified here, and a runtime check compares the
//! sample names with every `Self::Variant` arm parsed from `ExplorerAction::name()`.

use std::{
    collections::BTreeSet,
    time::{Duration, Instant},
};

use gpui::AppContext as _;

use explorer_model::{
    BookmarkFolderId, BookmarkId, BookmarkTarget, BreadcrumbSegmentId, ColumnId, DragButton,
    DragEffect, DropTargetKind, ExplorerEvent, FileEntry, FileEntryMetadata, HistoryEntry,
    LocationDescriptor, LocationMetadata, MenuFocusMovement, NamespaceCapabilities,
    SessionResetScope, ShellItemId, SortDirection, TabId, TransferEffects, ViewMode,
};

use crate::{
    actions::{
        ActionSource, AppMenuPage, BookmarkPathKind, ExplorerAction, FolderOptionSliderId,
        FolderOptionsPage, NavigationHistoryDirection, PermanentDeleteDialogTarget,
        dispatch_action,
    },
    cache_inspector::CacheInspectorSource,
    extension_commands::ExifRenamePreset,
    focus::FocusSurface,
    interaction::{ScrollbarKind, ScrollbarTerminal},
    layout::LogicalPx,
    state::{AppViewState, BookmarkDropCue, LocaleChoice},
    theme::ColorTheme,
};

/// Every UI reaction must finish inside this budget; slower work belongs on a background job.
const UI_REACTION_BUDGET: Duration = Duration::from_millis(100);
/// Total reducer time for the whole sample list (both sources) in a debug build.
const REDUCER_TOTAL_BUDGET: Duration = Duration::from_secs(5);
const ENTRY_COUNT: usize = 10_000;

// ---------------------------------------------------------------------------------------------
// Fixture
// ---------------------------------------------------------------------------------------------

#[derive(Clone)]
pub(crate) struct Fixture {
    pub(crate) state: AppViewState,
    parent: LocationDescriptor,
    big: LocationDescriptor,
    folder: FileEntry,
    file: FileEntry,
    folder_row: usize,
    file_row: usize,
    last_row: usize,
    first_tab: TabId,
    second_tab: TabId,
    bookmark: BookmarkId,
    second_bookmark: BookmarkId,
    spare_bookmark: BookmarkId,
    bookmark_folder: BookmarkFolderId,
}

fn capabilities(container: bool) -> NamespaceCapabilities {
    let mut bits = NamespaceCapabilities::OPEN
        | NamespaceCapabilities::COPY
        | NamespaceCapabilities::DELETE
        | NamespaceCapabilities::RENAME
        | NamespaceCapabilities::PROPERTIES
        | NamespaceCapabilities::CONTEXT_MENU
        | NamespaceCapabilities::PIN;
    if container {
        bits |= NamespaceCapabilities::ENUMERATE
            | NamespaceCapabilities::DROP
            | NamespaceCapabilities::PASTE;
    } else {
        bits |= NamespaceCapabilities::THUMBNAIL | NamespaceCapabilities::PREVIEW;
    }
    NamespaceCapabilities::from_public_bits(bits)
}

pub(crate) fn fixture_entry(parent: &str, index: usize) -> FileEntry {
    let container = index % 10 == 0;
    let extension = ["txt", "jpg", "rs", "pdf", "zip"][index % 5];
    let display_name = if container {
        format!("dir-{index:05}")
    } else {
        format!("file-{index:05}.{extension}")
    };
    let mut identity = b"UL".to_vec();
    identity.extend_from_slice(parent.as_bytes());
    identity.extend_from_slice(&index.to_le_bytes());
    let numeric = u64::try_from(index).unwrap_or(u64::MAX);
    FileEntry {
        id: ShellItemId::from_provider_bytes(identity).expect("fixture identity"),
        location: LocationDescriptor::file_system(format!(r"{parent}\{display_name}")),
        display_name,
        is_container: container,
        metadata: FileEntryMetadata {
            modified_display: Some(format!(
                "2026-{:02}-{:02} 12:00",
                1 + index % 12,
                1 + index % 28
            )),
            modified_sort_key: Some(numeric.wrapping_mul(2_654_435_761) % 1_000_000),
            size_bytes: (!container).then_some(numeric.saturating_mul(4_099) % 50_000_000),
            type_display: Some(if container {
                "File folder".to_owned()
            } else {
                format!("{} File", extension.to_ascii_uppercase())
            }),
            namespace_capabilities: capabilities(container),
            ..FileEntryMetadata::default()
        },
    }
}

pub(crate) fn complete_load(
    state: &mut AppViewState,
    command: &explorer_model::ExplorerCommand,
    location: &LocationDescriptor,
    entries: Vec<FileEntry>,
) {
    let context = command.context().expect("navigation context").clone();
    let _ = state.apply_service_event(ExplorerEvent::LocationResolved {
        context: context.clone(),
        metadata: LocationMetadata {
            descriptor: location.clone(),
            display_title: "fixture".to_owned(),
            can_go_up: true,
            can_write: true,
        },
    });
    for chunk in entries.chunks(2_048) {
        let _ = state.apply_service_event(ExplorerEvent::DirectoryBatch {
            context: context.clone(),
            entries: chunk.to_vec(),
        });
    }
    let _ = state.apply_service_event(ExplorerEvent::DirectoryFinished { context });
}

fn bookmark_tree() -> explorer_model::Bookmarks {
    let mut bookmarks = explorer_model::Bookmarks::default();
    let _ = bookmarks.begin_add_folder("Work".to_owned(), None);
    let folder = bookmarks.folders()[0].id;
    let _ = bookmarks.begin_add(
        "Fixture".to_owned(),
        BookmarkTarget::Folder {
            location: LocationDescriptor::file_system(r"C:\fixture"),
        },
    );
    let _ = bookmarks.begin_add(
        "Big".to_owned(),
        BookmarkTarget::Folder {
            location: LocationDescriptor::file_system(r"C:\fixture\big"),
        },
    );
    let _ = bookmarks.begin_add_to(
        "Notes".to_owned(),
        BookmarkTarget::FilePath {
            path: r"C:\fixture\big\file-00001.jpg".to_owned(),
        },
        Some(folder),
    );
    let _ = bookmarks.begin_add_separator(None);
    for index in 0..200 {
        let _ = bookmarks.begin_add_to(
            format!("Deep {index}"),
            BookmarkTarget::FolderPath {
                path: format!(r"C:\fixture\big\dir-{:05}", index * 10),
            },
            Some(folder),
        );
    }
    bookmarks
}

pub(crate) fn build_fixture() -> Fixture {
    let parent = LocationDescriptor::file_system(r"C:\fixture");
    let big = LocationDescriptor::file_system(r"C:\fixture\big");
    let mut state =
        AppViewState::with_initial_location(HistoryEntry::new(parent.clone(), "fixture"));
    // Avoid a live GetDriveTypeW probe and make Columns eligible.
    state.set_drive_kind('C', explorer_model::DriveKind::Fixed);
    let command = state.begin_active_location_load().expect("initial load");
    complete_load(
        &mut state,
        &command,
        &parent,
        (0..64)
            .map(|index| fixture_entry(r"C:\fixture", index))
            .collect(),
    );
    let command = state
        .begin_active_navigation(big.clone(), false)
        .expect("navigate into large folder");
    complete_load(
        &mut state,
        &command,
        &big,
        (0..ENTRY_COUNT)
            .map(|index| fixture_entry(r"C:\fixture\big", index))
            .collect(),
    );
    state.configure_bookmarks(bookmark_tree());
    state.set_tortoise_git_available(true);

    let first_tab = state.tabs().active_tab_id();
    let second_tab = state.new_tab();
    assert!(
        state.activate_tab(first_tab),
        "first tab can be reactivated"
    );

    let entries = state
        .tabs()
        .active_tab()
        .visible_snapshot()
        .expect("large folder is ready")
        .entries()
        .to_vec();
    assert_eq!(entries.len(), ENTRY_COUNT, "fixture rows are visible");
    let folder_row = entries
        .iter()
        .position(|entry| entry.is_container)
        .expect("folder row");
    let file_row = entries
        .iter()
        .position(|entry| !entry.is_container)
        .expect("file row");
    let _ = state.select_row(file_row);
    let _ = state.toggle_row(file_row + 2);
    let _ = state.toggle_row(file_row + 4);
    state.focus(FocusSurface::FileView);

    let bookmarks = state.bookmarks();
    let bookmark_folder = bookmarks.folders()[0].id;
    let root_entries: Vec<_> = bookmarks
        .entries()
        .iter()
        .filter(|entry| entry.parent_id.is_none() && entry.target != BookmarkTarget::Separator)
        .map(|entry| entry.id)
        .collect();
    let spare_bookmark = bookmarks
        .entries()
        .iter()
        .find(|entry| entry.name == "Notes")
        .expect("foldered bookmark")
        .id;
    let fixture = Fixture {
        parent,
        big,
        folder: entries[folder_row].clone(),
        file: entries[file_row].clone(),
        folder_row,
        file_row,
        last_row: entries.len() - 1,
        first_tab,
        second_tab,
        bookmark: root_entries[0],
        second_bookmark: root_entries[1],
        spare_bookmark,
        bookmark_folder,
        state,
    };
    // Untimed warm-up pass: a running window has already initialized its thread-local Fluent
    // catalogs and lazy statics, so the first measured action must not pay that one-time cost.
    for action in samples(&fixture) {
        let mut state = fixture.state.clone();
        apply_setup(&mut state, &fixture, setup_for(&action));
        let _ = dispatch_action(&mut state, action, ActionSource::Programmatic);
    }
    fixture
}

// ---------------------------------------------------------------------------------------------
// Samples
// ---------------------------------------------------------------------------------------------

/// One representative instance of every action, ordered so the sequential run also visits the
/// Begin -> Update -> End phases of each gesture.
#[allow(
    clippy::too_many_lines,
    reason = "one flat, auditable list of every action"
)]
fn samples(fx: &Fixture) -> Vec<ExplorerAction> {
    use ExplorerAction as A;
    let folder = fx.folder.clone();
    let file = fx.file.clone();
    let drop_paths = vec![std::path::PathBuf::from(
        r"C:\ui-latency-nonexistent-drop\a.txt",
    )];
    vec![
        A::Back,
        A::Forward,
        A::OpenNavigationHistory {
            direction: NavigationHistoryDirection::Back,
        },
        A::MoveNavigationHistoryFocus { direction: 1 },
        A::SetNavigationHistoryFocus { index: 0 },
        A::ActivateNavigationHistory {
            direction: NavigationHistoryDirection::Back,
            steps: 1,
        },
        A::CloseNavigationHistory,
        A::Up,
        A::Refresh,
        A::FocusAddress,
        A::EnterAddressEdit,
        A::UpdateAddressDraft(r"C:\fixture\big\dir-00010".to_owned()),
        A::SubmitAddress(fx.big.editable_text()),
        A::CancelAddressEdit,
        A::ActivateBreadcrumbSegment {
            location: fx.parent.clone(),
        },
        A::OpenBreadcrumbChildren {
            segment_id: BreadcrumbSegmentId(0),
        },
        A::RetryBreadcrumbChildren {
            segment_id: BreadcrumbSegmentId(0),
        },
        A::ToggleBreadcrumbOverflow,
        A::MoveBreadcrumbSegmentFocus { direction: -1 },
        A::MoveBreadcrumbMenuFocus {
            movement: MenuFocusMovement::Next,
        },
        A::SetBreadcrumbMenuFocus { index: 0 },
        A::TypeAheadBreadcrumbMenu {
            text: "d".to_owned(),
        },
        A::CloseBreadcrumbMenu,
        A::ActivateBreadcrumbChild {
            location: folder.location.clone(),
        },
        A::ActivateNavigationItem {
            location: fx.parent.clone(),
        },
        A::ToggleNavigationNode {
            location: fx.parent.clone(),
        },
        // Never a mount point, so the Linux handler stops before any unmount command.
        A::EjectNavigationMount {
            location: LocationDescriptor::file_system("/nonexistent/superexplorer-latency-mount"),
        },
        A::ShowNavigationContextMenu {
            location: Some(fx.parent.clone()),
            owner_window: 0,
            x: 40,
            y: 40,
            client_x: 40.0,
            client_y: 40.0,
            extended_verbs: false,
        },
        A::CloseNavigationFallbackContextMenu,
        A::OpenNavigationInNewTab {
            location: fx.parent.clone(),
        },
        A::FocusSearch,
        A::ClearSearch,
        A::FocusNext,
        A::FocusPrevious,
        A::SubmitFocusedInput,
        A::CancelFocusedInput,
        A::RestorePreviousFocus,
        A::NewTab,
        A::ReopenClosed,
        A::ActivateTab {
            tab_id: fx.first_tab,
        },
        A::ReorderTab {
            tab_id: fx.second_tab,
            destination_index: 0,
        },
        A::ReorderTabBeside {
            tab_id: fx.second_tab,
            target_id: fx.first_tab,
            before: false,
        },
        A::BeginTabWindowDrag {
            tab_id: fx.second_tab,
        },
        A::UpdateTabWindowDrag {
            client_point: Some((-60, 140)),
        },
        A::FinishTabWindowDrag {
            client_x: -60,
            client_y: 140,
        },
        A::NextTab,
        A::PreviousTab,
        A::OpenItem {
            row_index: fx.folder_row,
            new_tab: true,
        },
        A::OpenExtensionViewItem {
            item_id: folder.id.clone(),
            location: folder.location.clone(),
            is_container: true,
            new_tab: true,
        },
        A::OpenFocused,
        A::OpenFileLocation,
        A::SelectItem {
            row_index: fx.file_row,
        },
        A::SelectAdditionalItem {
            row_index: fx.file_row + 1,
        },
        A::SelectRange {
            row_index: fx.last_row,
            additive: false,
        },
        A::FocusItem {
            row_index: fx.file_row,
        },
        A::SelectAllItems,
        A::InvertSelection,
        A::ClearSelection,
        A::TypeAheadFileView {
            text: "file-05".to_owned(),
        },
        A::ClearFileViewTypeAhead,
        A::BeginRenameFocused,
        A::CommitInlineRename,
        A::CancelInlineRename,
        A::RequestPermanentDelete,
        A::MovePermanentDeleteDialogFocus { direction: 1 },
        A::SetPermanentDeleteDialogFocus {
            target: PermanentDeleteDialogTarget::Cancel,
        },
        A::ConfirmPermanentDelete,
        A::CancelPermanentDelete,
        A::CloseLockOwnersAndRetry,
        A::CloseSelectedLockOwners,
        A::RetryLockedDelete,
        A::MoveLockedDeleteDialogFocus { direction: 1 },
        A::CancelLockedDeleteRecovery,
        A::BeginMarquee {
            x: 40.0,
            y: 40.0,
            additive: false,
        },
        A::UpdateMarquee {
            x: 600.0,
            y: 4_000.0,
            scroll_y: 0.0,
            viewport_width: 900.0,
        },
        A::EndMarquee,
        A::CreateFolder,
        A::CreateRemoteSymlink,
        A::CreateRemoteSymlinkToFolder {
            row_index: fx.folder_row,
        },
        A::ShowRemoteBackgroundProperties,
        A::ToggleLinuxOpenWithMenu,
        A::ToggleLinuxOpenWithSetDefault,
        A::OpenSelectedWith {
            desktop_id: "org.example.Viewer.desktop".to_owned(),
        },
        A::OpenTerminalHere,
        A::ExtractSelectedHere,
        A::ToggleNewMenu,
        A::MoveNewMenuFocus { direction: 1 },
        A::CreateNewItem { index: 0 },
        A::CloseNewMenu,
        A::SelectItem {
            row_index: fx.file_row,
        },
        A::RecycleDeleteSelected,
        A::CreateShortcutSelected,
        A::CopySelected,
        A::CutSelected,
        A::Paste,
        A::DownloadSelectedToDownloads,
        A::ShareSelected,
        A::PinSelectedToStart,
        A::ShowPropertiesSelected,
        A::ToggleRemotePermission { mask: 0o200 },
        A::ApplyRemoteProperties,
        A::CloseRemoteProperties,
        A::RestoreSelected,
        A::EmptyRecycleBin,
        A::UndoCurrentFolder,
        A::RedoCurrentFolder,
        A::CompressSelectedToZip,
        A::AddSelectedToFavorites,
        A::AddSelectedToBookmarks,
        A::ToggleCurrentFolderBookmark {
            screen_x: 400,
            screen_y: 80,
        },
        A::ActivateBookmark { id: fx.bookmark },
        A::LaunchRunRecord { index: 0 },
        A::RevealRunRecord { index: 0 },
        A::OpenBookmarkInNewTab { id: fx.bookmark },
        A::OpenBookmarkContextMenu {
            id: fx.bookmark,
            x: 120.0,
            y: 60.0,
        },
        A::CloseBookmarkContextMenu,
        A::RequestRemoveBookmark {
            id: fx.spare_bookmark,
        },
        A::OpenBookmarkToolbarContextMenu {
            parent_id: None,
            x: 300.0,
            y: 60.0,
        },
        A::CloseBookmarkToolbarContextMenu,
        A::AddPathBookmark {
            parent_id: Some(fx.bookmark_folder),
            kind: BookmarkPathKind::Folder,
        },
        A::CloseRemoteContextMenu,
        A::AddLuaBookmark,
        A::EditBookmark { id: fx.bookmark },
        A::SelectBookmarkDestination {
            parent_id: Some(fx.bookmark_folder),
        },
        A::SaveBookmarkEditor,
        A::CancelBookmarkEditor,
        A::AddBookmarkFolder { parent_id: None },
        A::EditBookmarkFolder {
            id: fx.bookmark_folder,
        },
        A::SaveBookmarkFolderEditor,
        A::CancelBookmarkFolderEditor,
        A::RemoveBookmarkFolder {
            id: fx.bookmark_folder,
        },
        A::CancelRemoveBookmarkFolder,
        A::ConfirmRemoveBookmarkFolder,
        A::RemoveEditingBookmark,
        A::ToggleBookmarkManager,
        A::ImportBookmarksFromClipboard,
        A::BackupBookmarksToClipboard,
        A::AddBookmarkSeparator { parent_id: None },
        A::UndoBookmarkChange,
        A::RedoBookmarkChange,
        A::ExportBookmarksHtml,
        A::ImportBookmarksHtml,
        A::BackupBookmarksToDisk,
        A::RestoreBookmarksBackup {
            path: r"C:\ui-latency-nonexistent\bookmarks.json".to_owned(),
        },
        A::ImportBookmarksFromBrowsers,
        A::ToggleBookmarkOverflow,
        A::ToggleBookmarkFolderMenu {
            id: fx.bookmark_folder,
        },
        A::ToggleBookmarkFolderExpanded {
            id: fx.bookmark_folder,
        },
        A::MoveBookmark {
            id: fx.bookmark,
            destination: 1,
        },
        A::MoveBookmarkToFolder {
            id: fx.second_bookmark,
            parent_id: Some(fx.bookmark_folder),
        },
        A::PlaceBookmark {
            id: fx.second_bookmark,
            parent_id: None,
            destination: 0,
        },
        A::UpdateBookmarkDropCue {
            cue: Some(BookmarkDropCue::ToolbarInsert {
                target_id: fx.second_bookmark,
                before: true,
            }),
        },
        A::CommitBookmarkDrop { id: fx.bookmark },
        A::RemoveBookmark {
            id: fx.spare_bookmark,
        },
        A::CopySelectedPaths,
        A::OpenAboutDialog,
        A::CloseAboutDialog,
        A::HandoffToFileExplorer,
        A::OpenFolderOptions,
        A::SetFolderOptionsPage(FolderOptionsPage::View),
        A::ToggleFolderOptionExtension { index: 0 },
        A::OpenExtensionAuthorWebsite { index: 0 },
        A::OpenExtensionCommunityWebsite { index: 0 },
        A::InvokeExtensionCommand {
            contribution_id: "bulk-new-folders".to_owned(),
        },
        A::CloseExtensionCommandPanel,
        A::RunBulkFolderPreset { count: 3 },
        A::RunExifRenamePreset {
            preset: ExifRenamePreset::DateTime,
        },
        A::ToggleFolderOptionItemCheckBoxes,
        A::ToggleFolderOptionFileNameExtensions,
        A::ToggleFolderOptionHiddenItems,
        A::ToggleFolderOptionCompactView,
        A::ToggleFolderOptionAlwaysShowIcons,
        A::SetFolderOptionIconCacheMemoryMb(64),
        A::SetFolderOptionThumbnailCacheMemoryMb(128),
        A::SetFolderOptionMftCacheMemoryMb(64),
        A::SetFolderOptionCacheBudgets(explorer_model::CacheBudgetSettingsV1::default()),
        A::SetFolderOptionTabMinWidth(120),
        A::SetFolderOptionTabMaxWidth(240),
        A::ToggleFolderOptionMultiRowTabs,
        A::SetFolderOptionTabRowCount(2),
        A::BeginFolderOptionSliderDrag {
            slider: FolderOptionSliderId::TabMinWidth,
            min: 80,
            max: 400,
            step: 1,
            left: 10.0,
            width: 200.0,
            pointer_x: 50.0,
        },
        A::EndFolderOptionSliderDrag,
        A::ClearThumbnailCache,
        A::OpenCacheInspector,
        A::SetCacheInspectorSource(CacheInspectorSource::ThumbnailMemory),
        A::CloseCacheInspector,
        A::ToggleFolderOptionDetailsPane,
        A::ToggleFolderOptionPreviewPane,
        A::SetFolderOptionLocaleChoice(LocaleChoice::FollowWindows),
        A::ToggleFolderOptionsLanguagePicker,
        A::SetFolderOptionSearchEngine(explorer_model::SearchEnginePreference::FileEnumeration),
        A::ToggleFolderOptionMft,
        A::SetFolderOptionTheme(ColorTheme::OneDark),
        A::ToggleRestorePreviousSession,
        A::ResetSavedSession,
        A::CancelSavedStateReset,
        A::ResetSavedViewSettings,
        A::ResetAllSavedExplorerState,
        A::ConfirmSavedStateReset,
        A::RetrySavedStateReset,
        A::RetryExtensionBroker,
        A::ResetFolderOptions,
        A::ApplyFolderOptions,
        A::ConfirmFolderOptions,
        A::CloseFolderOptions,
        A::BeginFileDrag {
            x: 20.0,
            y: 20.0,
            button: DragButton::Left,
            deferred_row: None,
        },
        A::UpdateFileDrag {
            x: 240.0,
            y: 260.0,
            hovered_item: None,
        },
        A::CancelFileDrag,
        A::BeginContextItemGesture {
            column_index: None,
            item_id: file.id.clone(),
            x: 40.0,
            y: 120.0,
            extended_verbs: false,
        },
        A::PrepareContextMenu {
            item_id: Some(file.id.clone()),
            extended_verbs: false,
        },
        A::DropExternal {
            paths: drop_paths.clone(),
            destination_row: Some(fx.folder_row),
            effect: DragEffect::Copy,
            right_button: false,
            allowed: TransferEffects::COPY,
        },
        A::UpdateExternalDrag {
            destination_row: Some(fx.folder_row),
            target: DropTargetKind::FolderItem,
            pointer_y: 100.0,
            top: 90.0,
            bottom: 112.0,
            effect: DragEffect::Copy,
            right_button: false,
        },
        A::ClearExternalDrag,
        A::ResolveRightDrop {
            effect: DragEffect::Copy,
        },
        A::ShowContextMenu {
            item_id: Some(file.id.clone()),
            column_index: None,
            owner_window: 0,
            x: 200,
            y: 200,
            client_x: 200.0,
            client_y: 200.0,
            keyboard_invoked: true,
            extended_verbs: false,
        },
        A::CancelOperation {
            request_id: explorer_common::RequestId::new(),
        },
        A::ToggleSortMenu,
        A::MoveSortMenuFocus { direction: 1 },
        A::SetSortMenuFocus { index: 0 },
        A::CloseSortMenu,
        A::ToggleMoreMenu,
        A::MoveMoreMenuFocus { direction: 1 },
        A::SetMoreMenuFocus { index: 0 },
        A::ToggleMoreThemeSubmenu,
        A::CloseMoreMenu,
        A::ToggleTransferPanel,
        A::CloseTransferPanel,
        A::ToggleExtensionsMenu,
        A::CloseExtensionsMenu,
        A::RefreshTortoiseGitStatus,
        A::ToggleViewMenu,
        A::MoveViewMenuFocus { direction: 1 },
        A::SetViewMenuFocus { index: 0 },
        A::ToggleViewShowSubmenu,
        A::ToggleViewThemeSubmenu,
        A::CloseViewMenu,
        A::SetColorTheme(ColorTheme::WindowsDark),
        A::SetViewMode(ViewMode::MediumIcons),
        A::SetExtensionView {
            view_id: "size-map".to_owned(),
        },
        A::ZoomView { direction: 1 },
        A::SetViewMode(ViewMode::Details),
        A::SetColumnId(ColumnId::Size),
        A::SetSortDirection(SortDirection::Descending),
        A::SetDetailsColumnWidth {
            column: ColumnId::Size,
            width: 140,
        },
        A::MoveDetailsColumn {
            column: ColumnId::Size,
            before: Some(ColumnId::Type),
        },
        A::UpdateDetailsColumnDragPreview {
            column: ColumnId::Size,
            target: ColumnId::Type,
            pointer_x: 300.0,
            target_left: 250.0,
            target_right: 350.0,
        },
        A::CommitDetailsColumnDrag,
        A::CancelDetailsColumnDrag,
        A::AutoSizeDetailsColumn {
            column: ColumnId::Name,
        },
        A::OpenDetailsColumnMenu {
            column: ColumnId::Size,
            owner_window: 0,
            screen_x: 100,
            screen_y: 100,
            pointer_x: 100.0,
            pointer_y: 20.0,
        },
        A::CloseDetailsColumnMenu,
        A::OpenDetailsFilterMenu {
            column: ColumnId::Type,
        },
        A::ToggleDetailsFilter {
            column: ColumnId::Type,
            key: "JPG File".to_owned(),
        },
        A::ClearDetailsFilter {
            column: ColumnId::Type,
        },
        A::CloseDetailsFilterMenu,
        A::ToggleDetailsColumn(ColumnId::DateCreated),
        A::SetDetailsColumnVisibility {
            column: ColumnId::DateCreated,
            visible: true,
            session_id: 0,
        },
        A::ToggleFolderSizeProportionalBar,
        A::ToggleCodeLinesDetail,
        A::AutoSizeAllDetailsColumns,
        A::BeginDetailsColumnResize {
            column: ColumnId::Size,
            pointer_x: 400.0,
        },
        A::UpdateDetailsColumnResize { pointer_x: 430.0 },
        A::EndDetailsColumnResize,
        A::BeginSidePaneResize { pointer_x: 900.0 },
        A::UpdateSidePaneResize { pointer_x: 880.0 },
        A::EndSidePaneResize,
        A::ResetSidePaneWidth,
        A::AdjustSidePaneWidth { direction: 1 },
        A::UpdatePreviewHostBoundary {
            parent_window: 0,
            left_physical: 900,
            top_physical: 100,
            width_physical: 300,
            height_physical: 500,
            dpi: 96,
        },
        A::BeginScrollbarDrag {
            kind: ScrollbarKind::FileView,
            grab_offset_y: 5.0,
        },
        A::UpdateScrollbarDrag { pointer_y: 300.0 },
        A::EndScrollbarDrag {
            reason: ScrollbarTerminal::PointerUp,
        },
        A::ToggleDetailsPane,
        A::TogglePreviewPane,
        A::ToggleItemCheckBoxes,
        A::ToggleFileNameExtensions,
        A::ToggleHiddenItems,
        A::ToggleCompactView,
        A::ToggleTheme,
        A::ToggleAppMenu,
        A::SetAppMenuPage(AppMenuPage::History),
        A::MoveAppMenuFocus { direction: 1 },
        A::SetAppMenuFocus { index: 0 },
        A::AppendAppMenuHistoryQuery {
            text: "fix".to_owned(),
        },
        A::BackspaceAppMenuHistoryQuery,
        A::AppMenuZoom { direction: -1 },
        A::ClearRecentHistory,
        A::ToggleClosedWindowExpanded { id: 1 },
        A::CloseAppMenu,
        A::OpenBookmarkManagerHistory,
        A::RestoreClosedWindow {
            id: 1,
            tab_index: None,
        },
        A::ResizeNavigationPane {
            width: LogicalPx::new(260.0),
        },
        A::BeginNavigationPaneResize { pointer_x: 250.0 },
        A::UpdateNavigationPaneResize { pointer_x: 280.0 },
        A::EndNavigationPaneResize,
        A::ResetNavigationPaneWidth,
        A::AdjustNavigationPaneWidth { direction: 1 },
        // Columns family.
        A::SetViewMode(ViewMode::Columns),
        A::PressColumnRow {
            column_index: 0,
            item_id: folder.id.clone(),
            location: folder.location.clone(),
            is_container: true,
            x: 40.0,
            y: 40.0,
            shift: false,
            control: false,
        },
        A::FinishColumnPress,
        A::DropOnColumn {
            column_index: 0,
            folder_id: Some(folder.id.clone()),
            paths: drop_paths,
            effect: DragEffect::Copy,
            right_button: false,
            allowed: TransferEffects::COPY,
        },
        A::ActivateColumnItem {
            column_index: 0,
            item_id: folder.id.clone(),
            location: folder.location.clone(),
            is_container: true,
            shift: false,
            control: false,
        },
        A::OpenColumnItem {
            column_index: 0,
            item_id: file.id.clone(),
            location: file.location.clone(),
            is_container: false,
        },
        A::MoveColumnCursor {
            vertical: 1,
            horizontal: 0,
            shift: false,
            control: false,
        },
        A::SetColumnWidth {
            column_index: 0,
            width: 260,
        },
        A::BeginColumnWidthResize {
            column_index: 0,
            pointer_x: 260.0,
        },
        A::UpdateColumnWidthResize { pointer_x: 300.0 },
        A::EndColumnWidthResize,
        A::SetColumnPreviewWidth { width: 320 },
        A::SetColumnScroll {
            column_index: 0,
            offset: 500.0,
        },
        A::SetColumnHorizontalOffset { offset: 50.0 },
        A::BeginColumnPreviewResize { pointer_x: 800.0 },
        A::UpdateColumnPreviewResize { pointer_x: 780.0 },
        A::EndColumnPreviewResize,
        A::BeginColumnHorizontalScroll {
            track_left: 0.0,
            track_width: 800.0,
            grab_offset: 5.0,
            minimum_thumb: 24.0,
        },
        A::UpdateColumnHorizontalScroll { pointer_x: 100.0 },
        A::EndColumnHorizontalScroll,
        A::BeginColumnVerticalScroll {
            column_index: 0,
            track_top: 0.0,
            track_height: 600.0,
            grab_offset: 5.0,
            minimum_thumb: 24.0,
        },
        A::UpdateColumnVerticalScroll { pointer_y: 200.0 },
        A::EndColumnVerticalScroll,
        A::SetViewMode(ViewMode::Details),
        // Destructive window/tab lifetime actions last.
        A::CloseTab {
            tab_id: fx.second_tab,
        },
        A::CloseActiveTab,
        A::CloseWindow,
    ]
}

// ---------------------------------------------------------------------------------------------
// Per-variant preconditions (compile-time exhaustive)
// ---------------------------------------------------------------------------------------------

/// Preconditions applied (untimed) before a sample runs on a fresh fixture so the action reaches
/// its real handler instead of being reported Disabled.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Setup {
    None,
    NavigationHistoryMenu,
    AddressEdit,
    ActiveSearch,
    FocusMoved,
    ClosedTab,
    InlineRename,
    PermanentDeleteDialog,
    Marquee,
    NewMenu,
    BookmarkEditor,
    BookmarkFolderEditor,
    BookmarkFolderDelete,
    FolderOptions,
    SessionReset,
    DragCandidate,
    SortMenu,
    MoreMenu,
    ViewMenu,
    ExtensionsMenu,
    DetailsColumnDrag,
    DetailsColumnResize,
    DetailsColumnMenu,
    DetailsFilterMenu,
    SidePaneResize,
    ScrollbarDrag,
    AppMenuHistory,
    NavigationDivider,
    AboutDialog,
    TransferPanel,
    BookmarkContextMenu,
    Columns,
    ColumnWidthResize,
    ColumnPreviewResize,
    ColumnHorizontalScroll,
    ColumnVerticalScroll,
}

/// Exhaustive on purpose: adding an `ExplorerAction` variant fails to compile until it is
/// classified here (and `samples` gains an instance, enforced by the runtime name check).
#[allow(
    clippy::too_many_lines,
    reason = "exhaustive per-variant classification"
)]
fn setup_for(action: &ExplorerAction) -> Setup {
    use ExplorerAction as A;
    match action {
        A::Back
        | A::Forward
        | A::OpenNavigationHistory { .. }
        | A::Up
        | A::Refresh
        | A::FocusAddress
        | A::EnterAddressEdit
        | A::ActivateBreadcrumbSegment { .. }
        | A::OpenBreadcrumbChildren { .. }
        | A::RetryBreadcrumbChildren { .. }
        | A::ToggleBreadcrumbOverflow
        | A::CloseBreadcrumbMenu
        | A::MoveBreadcrumbSegmentFocus { .. }
        | A::MoveBreadcrumbMenuFocus { .. }
        | A::SetBreadcrumbMenuFocus { .. }
        | A::TypeAheadBreadcrumbMenu { .. }
        | A::ActivateBreadcrumbChild { .. }
        | A::ActivateNavigationItem { .. }
        | A::ToggleNavigationNode { .. }
        | A::EjectNavigationMount { .. }
        | A::ShowNavigationContextMenu { .. }
        | A::CloseNavigationFallbackContextMenu
        | A::OpenNavigationInNewTab { .. }
        | A::FocusSearch
        | A::FocusNext
        | A::FocusPrevious
        | A::SubmitFocusedInput
        | A::NewTab
        | A::CloseActiveTab
        | A::ActivateTab { .. }
        | A::CloseTab { .. }
        | A::ReorderTab { .. }
        | A::ReorderTabBeside { .. }
        | A::BeginTabWindowDrag { .. }
        | A::UpdateTabWindowDrag { .. }
        | A::FinishTabWindowDrag { .. }
        | A::NextTab
        | A::PreviousTab
        | A::OpenItem { .. }
        | A::OpenExtensionViewItem { .. }
        | A::OpenFocused
        | A::OpenFileLocation
        | A::SelectItem { .. }
        | A::SelectAdditionalItem { .. }
        | A::SelectRange { .. }
        | A::FocusItem { .. }
        | A::SelectAllItems
        | A::InvertSelection
        | A::ClearSelection
        | A::TypeAheadFileView { .. }
        | A::ClearFileViewTypeAhead
        | A::BeginRenameFocused
        | A::RequestPermanentDelete
        | A::CloseLockOwnersAndRetry
        | A::CloseSelectedLockOwners
        | A::RetryLockedDelete
        | A::CancelLockedDeleteRecovery
        | A::MoveLockedDeleteDialogFocus { .. }
        | A::BeginMarquee { .. }
        | A::CreateFolder
        | A::CreateRemoteSymlink
        | A::CreateRemoteSymlinkToFolder { .. }
        | A::ShowRemoteBackgroundProperties
        | A::ToggleLinuxOpenWithMenu
        | A::ToggleLinuxOpenWithSetDefault
        | A::OpenSelectedWith { .. }
        | A::OpenTerminalHere
        | A::ExtractSelectedHere
        | A::ToggleNewMenu
        | A::RecycleDeleteSelected
        | A::CreateShortcutSelected
        | A::CopySelected
        | A::CutSelected
        | A::Paste
        | A::DownloadSelectedToDownloads
        | A::ShareSelected
        | A::PinSelectedToStart
        | A::ShowPropertiesSelected
        | A::CloseRemoteProperties
        | A::ToggleRemotePermission { .. }
        | A::ApplyRemoteProperties
        | A::RestoreSelected
        | A::EmptyRecycleBin
        | A::UndoCurrentFolder
        | A::RedoCurrentFolder
        | A::CompressSelectedToZip
        | A::AddSelectedToFavorites
        | A::AddSelectedToBookmarks
        | A::ToggleCurrentFolderBookmark { .. }
        | A::ActivateBookmark { .. }
        | A::LaunchRunRecord { .. }
        | A::RevealRunRecord { .. }
        | A::OpenBookmarkInNewTab { .. }
        | A::OpenBookmarkContextMenu { .. }
        | A::RequestRemoveBookmark { .. }
        | A::OpenBookmarkToolbarContextMenu { .. }
        | A::CloseBookmarkToolbarContextMenu
        | A::AddPathBookmark { .. }
        | A::CloseRemoteContextMenu
        | A::AddLuaBookmark
        | A::EditBookmark { .. }
        | A::AddBookmarkFolder { .. }
        | A::EditBookmarkFolder { .. }
        | A::RemoveBookmarkFolder { .. }
        | A::ToggleBookmarkManager
        | A::ImportBookmarksFromClipboard
        | A::BackupBookmarksToClipboard
        | A::AddBookmarkSeparator { .. }
        | A::UndoBookmarkChange
        | A::RedoBookmarkChange
        | A::ExportBookmarksHtml
        | A::ImportBookmarksHtml
        | A::BackupBookmarksToDisk
        | A::RestoreBookmarksBackup { .. }
        | A::ImportBookmarksFromBrowsers
        | A::ToggleBookmarkOverflow
        | A::ToggleBookmarkFolderMenu { .. }
        | A::ToggleBookmarkFolderExpanded { .. }
        | A::RemoveBookmark { .. }
        | A::MoveBookmark { .. }
        | A::MoveBookmarkToFolder { .. }
        | A::PlaceBookmark { .. }
        | A::CommitBookmarkDrop { .. }
        | A::UpdateBookmarkDropCue { .. }
        | A::CopySelectedPaths
        | A::OpenAboutDialog
        | A::HandoffToFileExplorer
        | A::OpenFolderOptions
        | A::InvokeExtensionCommand { .. }
        | A::CloseExtensionCommandPanel
        | A::BeginFileDrag { .. }
        | A::BeginContextItemGesture { .. }
        | A::PrepareContextMenu { .. }
        | A::DropExternal { .. }
        | A::UpdateExternalDrag { .. }
        | A::ClearExternalDrag
        | A::ResolveRightDrop { .. }
        | A::ShowContextMenu { .. }
        | A::CancelOperation { .. }
        | A::ToggleSortMenu
        | A::ToggleMoreMenu
        | A::ToggleTransferPanel
        | A::ToggleExtensionsMenu
        | A::RefreshTortoiseGitStatus
        | A::ToggleViewMenu
        | A::SetColorTheme(_)
        | A::SetViewMode(_)
        | A::SetExtensionView { .. }
        | A::ZoomView { .. }
        | A::SetColumnId(_)
        | A::SetSortDirection(_)
        | A::SetDetailsColumnWidth { .. }
        | A::MoveDetailsColumn { .. }
        | A::UpdateDetailsColumnDragPreview { .. }
        | A::AutoSizeDetailsColumn { .. }
        | A::OpenDetailsColumnMenu { .. }
        | A::OpenDetailsFilterMenu { .. }
        | A::ToggleDetailsColumn(_)
        | A::SetDetailsColumnVisibility { .. }
        | A::ToggleFolderSizeProportionalBar
        | A::ToggleCodeLinesDetail
        | A::AutoSizeAllDetailsColumns
        | A::BeginDetailsColumnResize { .. }
        | A::BeginSidePaneResize { .. }
        | A::ResetSidePaneWidth
        | A::AdjustSidePaneWidth { .. }
        | A::UpdatePreviewHostBoundary { .. }
        | A::BeginScrollbarDrag { .. }
        | A::ToggleDetailsPane
        | A::TogglePreviewPane
        | A::ToggleItemCheckBoxes
        | A::ToggleFileNameExtensions
        | A::ToggleHiddenItems
        | A::ToggleCompactView
        | A::ToggleTheme
        | A::CloseWindow
        | A::ToggleAppMenu
        | A::OpenBookmarkManagerHistory
        | A::RestoreClosedWindow { .. }
        | A::ResizeNavigationPane { .. }
        | A::BeginNavigationPaneResize { .. }
        | A::ResetNavigationPaneWidth
        | A::AdjustNavigationPaneWidth { .. } => Setup::None,
        A::CloseNavigationHistory
        | A::MoveNavigationHistoryFocus { .. }
        | A::SetNavigationHistoryFocus { .. }
        | A::ActivateNavigationHistory { .. } => Setup::NavigationHistoryMenu,
        A::UpdateAddressDraft(_) | A::SubmitAddress(_) | A::CancelAddressEdit => Setup::AddressEdit,
        A::ClearSearch | A::CancelFocusedInput => Setup::ActiveSearch,
        A::RestorePreviousFocus => Setup::FocusMoved,
        A::ReopenClosed => Setup::ClosedTab,
        A::CommitInlineRename | A::CancelInlineRename => Setup::InlineRename,
        A::ConfirmPermanentDelete
        | A::CancelPermanentDelete
        | A::MovePermanentDeleteDialogFocus { .. }
        | A::SetPermanentDeleteDialogFocus { .. } => Setup::PermanentDeleteDialog,
        A::UpdateMarquee { .. } | A::EndMarquee => Setup::Marquee,
        A::CloseNewMenu | A::MoveNewMenuFocus { .. } | A::CreateNewItem { .. } => Setup::NewMenu,
        A::SaveBookmarkEditor
        | A::CancelBookmarkEditor
        | A::SelectBookmarkDestination { .. }
        | A::RemoveEditingBookmark => Setup::BookmarkEditor,
        A::SaveBookmarkFolderEditor | A::CancelBookmarkFolderEditor => Setup::BookmarkFolderEditor,
        A::ConfirmRemoveBookmarkFolder | A::CancelRemoveBookmarkFolder => {
            Setup::BookmarkFolderDelete
        }
        A::CloseFolderOptions
        | A::SetFolderOptionsPage(_)
        | A::ToggleFolderOptionExtension { .. }
        | A::OpenExtensionAuthorWebsite { .. }
        | A::OpenExtensionCommunityWebsite { .. }
        | A::RunBulkFolderPreset { .. }
        | A::RunExifRenamePreset { .. }
        | A::ToggleFolderOptionItemCheckBoxes
        | A::ToggleFolderOptionFileNameExtensions
        | A::ToggleFolderOptionHiddenItems
        | A::ToggleFolderOptionCompactView
        | A::ToggleFolderOptionAlwaysShowIcons
        | A::SetFolderOptionIconCacheMemoryMb(_)
        | A::SetFolderOptionThumbnailCacheMemoryMb(_)
        | A::SetFolderOptionMftCacheMemoryMb(_)
        | A::SetFolderOptionCacheBudgets(_)
        | A::SetFolderOptionTabMinWidth(_)
        | A::SetFolderOptionTabMaxWidth(_)
        | A::ToggleFolderOptionMultiRowTabs
        | A::SetFolderOptionTabRowCount(_)
        | A::BeginFolderOptionSliderDrag { .. }
        | A::EndFolderOptionSliderDrag
        | A::ClearThumbnailCache
        | A::OpenCacheInspector
        | A::SetCacheInspectorSource(_)
        | A::CloseCacheInspector
        | A::ToggleFolderOptionDetailsPane
        | A::ToggleFolderOptionPreviewPane
        | A::SetFolderOptionLocaleChoice(_)
        | A::ToggleFolderOptionsLanguagePicker
        | A::SetFolderOptionSearchEngine(_)
        | A::ToggleFolderOptionMft
        | A::SetFolderOptionTheme(_)
        | A::ToggleRestorePreviousSession
        | A::ResetSavedSession
        | A::ResetSavedViewSettings
        | A::ResetAllSavedExplorerState
        | A::RetryExtensionBroker
        | A::ResetFolderOptions
        | A::ApplyFolderOptions
        | A::ConfirmFolderOptions => Setup::FolderOptions,
        A::ConfirmSavedStateReset | A::CancelSavedStateReset | A::RetrySavedStateReset => {
            Setup::SessionReset
        }
        A::UpdateFileDrag { .. } | A::CancelFileDrag => Setup::DragCandidate,
        A::CloseSortMenu | A::MoveSortMenuFocus { .. } | A::SetSortMenuFocus { .. } => {
            Setup::SortMenu
        }
        A::CloseMoreMenu
        | A::MoveMoreMenuFocus { .. }
        | A::SetMoreMenuFocus { .. }
        | A::ToggleMoreThemeSubmenu => Setup::MoreMenu,
        A::CloseViewMenu
        | A::MoveViewMenuFocus { .. }
        | A::SetViewMenuFocus { .. }
        | A::ToggleViewShowSubmenu
        | A::ToggleViewThemeSubmenu => Setup::ViewMenu,
        A::CloseExtensionsMenu => Setup::ExtensionsMenu,
        A::CommitDetailsColumnDrag | A::CancelDetailsColumnDrag => Setup::DetailsColumnDrag,
        A::UpdateDetailsColumnResize { .. } | A::EndDetailsColumnResize => {
            Setup::DetailsColumnResize
        }
        A::CloseDetailsColumnMenu => Setup::DetailsColumnMenu,
        A::ToggleDetailsFilter { .. }
        | A::ClearDetailsFilter { .. }
        | A::CloseDetailsFilterMenu => Setup::DetailsFilterMenu,
        A::UpdateSidePaneResize { .. } | A::EndSidePaneResize => Setup::SidePaneResize,
        A::UpdateScrollbarDrag { .. } | A::EndScrollbarDrag { .. } => Setup::ScrollbarDrag,
        A::CloseAppMenu
        | A::SetAppMenuPage(_)
        | A::MoveAppMenuFocus { .. }
        | A::SetAppMenuFocus { .. }
        | A::AppendAppMenuHistoryQuery { .. }
        | A::BackspaceAppMenuHistoryQuery
        | A::AppMenuZoom { .. }
        | A::ClearRecentHistory
        | A::ToggleClosedWindowExpanded { .. } => Setup::AppMenuHistory,
        A::UpdateNavigationPaneResize { .. } | A::EndNavigationPaneResize => {
            Setup::NavigationDivider
        }
        A::CloseAboutDialog => Setup::AboutDialog,
        A::CloseTransferPanel => Setup::TransferPanel,
        A::CloseBookmarkContextMenu => Setup::BookmarkContextMenu,
        A::PressColumnRow { .. }
        | A::FinishColumnPress
        | A::DropOnColumn { .. }
        | A::ActivateColumnItem { .. }
        | A::OpenColumnItem { .. }
        | A::MoveColumnCursor { .. }
        | A::SetColumnWidth { .. }
        | A::BeginColumnWidthResize { .. }
        | A::SetColumnPreviewWidth { .. }
        | A::SetColumnScroll { .. }
        | A::SetColumnHorizontalOffset { .. }
        | A::BeginColumnPreviewResize { .. }
        | A::BeginColumnHorizontalScroll { .. }
        | A::BeginColumnVerticalScroll { .. } => Setup::Columns,
        A::UpdateColumnWidthResize { .. } | A::EndColumnWidthResize => Setup::ColumnWidthResize,
        A::UpdateColumnPreviewResize { .. } | A::EndColumnPreviewResize => {
            Setup::ColumnPreviewResize
        }
        A::UpdateColumnHorizontalScroll { .. } | A::EndColumnHorizontalScroll => {
            Setup::ColumnHorizontalScroll
        }
        A::UpdateColumnVerticalScroll { .. } | A::EndColumnVerticalScroll => {
            Setup::ColumnVerticalScroll
        }
    }
}

fn enter_columns(state: &mut AppViewState) {
    state.set_view_mode(ViewMode::Columns);
    state.ensure_column_branch();
}

fn apply_setup(state: &mut AppViewState, fx: &Fixture, setup: Setup) {
    match setup {
        Setup::None => {}
        Setup::NavigationHistoryMenu => {
            let _ = state.open_navigation_history_menu(NavigationHistoryDirection::Back);
        }
        Setup::AddressEdit => {
            state.enter_address_edit();
            state.focus(FocusSurface::AddressBar);
        }
        Setup::ActiveSearch => {
            state.begin_search_editing();
            let _ = state.begin_active_search("file-0".to_owned());
            state.focus(FocusSurface::Search);
        }
        Setup::FocusMoved => {
            state.focus(FocusSurface::Search);
        }
        Setup::ClosedTab => {
            let _ = state.close_tab(fx.second_tab);
        }
        Setup::InlineRename => {
            let _ = state.focus_row(fx.file_row);
            let _ = state.begin_focused_inline_rename();
        }
        Setup::PermanentDeleteDialog => {
            let _ = state.begin_permanent_delete_confirmation();
        }
        Setup::Marquee => {
            let _ = state.begin_marquee(40.0, 40.0, false);
        }
        Setup::NewMenu => state.toggle_new_menu(),
        Setup::BookmarkEditor => state.begin_bookmark_editor(Some(fx.bookmark)),
        Setup::BookmarkFolderEditor => state.begin_bookmark_folder_editor(fx.bookmark_folder),
        Setup::BookmarkFolderDelete => state.request_bookmark_folder_delete(fx.bookmark_folder),
        Setup::FolderOptions => state.open_folder_options(),
        Setup::SessionReset => {
            state.open_folder_options();
            state.begin_session_reset_confirmation(SessionResetScope::Session);
        }
        Setup::DragCandidate => {
            let _ = state.begin_drag_candidate(20.0, 20.0, DragButton::Left);
        }
        Setup::SortMenu => state.toggle_sort_menu(),
        Setup::MoreMenu => state.toggle_more_menu(),
        Setup::ViewMenu => state.toggle_view_menu(),
        Setup::ExtensionsMenu => state.toggle_extensions_menu(),
        Setup::DetailsColumnDrag => {
            let _ = state.update_details_column_drag_preview(
                ColumnId::Size,
                ColumnId::Type,
                300.0,
                250.0,
                350.0,
            );
        }
        Setup::DetailsColumnResize => state.begin_details_column_resize(ColumnId::Size, 400.0),
        Setup::DetailsColumnMenu => state.open_details_column_menu_at(ColumnId::Size, 100.0, 20.0),
        Setup::DetailsFilterMenu => state.open_details_filter_menu(ColumnId::Type),
        Setup::SidePaneResize => {
            let _ = state.begin_side_pane_resize(900.0);
        }
        Setup::ScrollbarDrag => {
            let _ = state.begin_scrollbar_drag(ScrollbarKind::FileView, 5.0);
        }
        Setup::AppMenuHistory => {
            state.toggle_app_menu();
            state.set_app_menu_page(AppMenuPage::History);
        }
        Setup::NavigationDivider => {
            let _ = state.begin_divider_drag(250.0);
        }
        Setup::AboutDialog => state.open_about_dialog(),
        Setup::TransferPanel => state.toggle_transfer_panel(),
        Setup::BookmarkContextMenu => state.open_bookmark_context_menu(fx.bookmark, 120.0, 60.0),
        Setup::Columns => enter_columns(state),
        Setup::ColumnWidthResize => {
            enter_columns(state);
            let _ = state.begin_column_width_resize(0, 260.0);
        }
        Setup::ColumnPreviewResize => {
            enter_columns(state);
            let _ = state.begin_column_preview_resize(800.0);
        }
        Setup::ColumnHorizontalScroll => {
            enter_columns(state);
            let _ = state.begin_column_horizontal_scroll(0.0, 800.0, 5.0, 24.0);
        }
        Setup::ColumnVerticalScroll => {
            enter_columns(state);
            let _ = state.begin_column_vertical_scroll(0, 0.0, 600.0, 5.0, 24.0);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Completeness
// ---------------------------------------------------------------------------------------------

/// Every `Self::Variant` arm of `ExplorerAction::name()`, which is itself an exhaustive match.
fn declared_action_names() -> BTreeSet<String> {
    let source = include_str!("actions.rs");
    let start = source
        .find("pub fn name(&self) -> &'static str {")
        .expect("ExplorerAction::name exists");
    // Windows checkouts convert line endings to CRLF.
    let body = source[start..].replace("\r\n", "\n");
    let end = body
        .find("\n    }\n}")
        .expect("end of ExplorerAction::name");
    body[..end]
        .lines()
        .filter_map(|line| line.trim_start().strip_prefix("Self::"))
        .map(|rest| {
            rest.chars()
                .take_while(|character| character.is_ascii_alphanumeric() || *character == '_')
                .collect::<String>()
        })
        .collect()
}

#[test]
fn ui_latency_samples_cover_every_explorer_action_variant() {
    let fx = build_fixture();
    let sampled: BTreeSet<String> = samples(&fx)
        .iter()
        .map(|action| action.name().to_owned())
        .collect();
    let declared = declared_action_names();
    assert!(declared.len() > 250, "parsed {} names", declared.len());
    let missing: Vec<_> = declared.difference(&sampled).collect();
    let unknown: Vec<_> = sampled.difference(&declared).collect();
    assert!(
        missing.is_empty() && unknown.is_empty(),
        "ui_latency samples out of sync with ExplorerAction: missing={missing:?} unknown={unknown:?}"
    );
    // Touch the exhaustive classifier so it is not dead code in this configuration.
    for action in samples(&fx) {
        let _ = setup_for(&action);
    }
}

// ---------------------------------------------------------------------------------------------
// Measurement helpers
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct Sample {
    layer: &'static str,
    mode: &'static str,
    action: &'static str,
    source: ActionSource,
    elapsed: Duration,
    handled: Option<bool>,
}

fn report(samples: &mut [Sample], title: &str) {
    samples.sort_by(|left, right| right.elapsed.cmp(&left.elapsed));
    println!("--- {title}: {} dispatches, slowest 10 ---", samples.len());
    for sample in samples.iter().take(10) {
        println!(
            "{:>10.3} ms  {:<8} {:<10} {:?} {} handled={:?}",
            sample.elapsed.as_secs_f64() * 1_000.0,
            sample.layer,
            sample.mode,
            sample.source,
            sample.action,
            sample.handled,
        );
    }
}

fn assert_budget(samples: &[Sample]) {
    let over: Vec<String> = samples
        .iter()
        .filter(|sample| sample.elapsed >= UI_REACTION_BUDGET)
        .map(|sample| {
            format!(
                "{}/{} {} via {:?}: {:.1} ms",
                sample.layer,
                sample.mode,
                sample.action,
                sample.source,
                sample.elapsed.as_secs_f64() * 1_000.0
            )
        })
        .collect();
    assert!(
        over.is_empty(),
        "UI actions exceeded the {UI_REACTION_BUDGET:?} synchronous budget (move the work to a \
         background command):\n{}",
        over.join("\n")
    );
}

const SOURCES: [ActionSource; 2] = [ActionSource::Mouse, ActionSource::Keyboard];

// ---------------------------------------------------------------------------------------------
// Layer 1: reducer (`dispatch_action` on `AppViewState`)
// ---------------------------------------------------------------------------------------------

#[test]
fn ui_latency_reducer_fresh_state_every_action_under_budget() {
    let fx = build_fixture();
    let mut measured = Vec::new();
    let mut handled = 0_usize;
    for action in samples(&fx) {
        for source in SOURCES {
            let mut state = fx.state.clone();
            apply_setup(&mut state, &fx, setup_for(&action));
            let started = Instant::now();
            let trace = dispatch_action(&mut state, action.clone(), source);
            let elapsed = started.elapsed();
            assert_eq!(trace.action_name, action.name());
            assert_eq!(trace.source, source);
            let was_handled = trace.outcome == crate::actions::ActionOutcome::Handled;
            handled += usize::from(was_handled);
            measured.push(Sample {
                layer: "reducer",
                mode: "fresh",
                action: action.name(),
                source,
                elapsed,
                handled: Some(was_handled),
            });
        }
    }
    let total: Duration = measured.iter().map(|sample| sample.elapsed).sum();
    let disabled: BTreeSet<&str> = measured
        .iter()
        .filter(|sample| sample.handled == Some(false))
        .map(|sample| sample.action)
        .collect();
    println!(
        "reducer/fresh: {} dispatches, {handled} handled, total {total:?}; disabled in fixture: \
         {disabled:?}",
        measured.len()
    );
    assert!(
        handled * 10 >= measured.len() * 8,
        "fixture should reach the real handler for most actions: {handled}/{}",
        measured.len()
    );
    assert!(total < REDUCER_TOTAL_BUDGET, "reducer total {total:?}");
    report(&mut measured, "reducer/fresh");
    assert_budget(&measured);
}

#[test]
fn ui_latency_reducer_sequential_session_every_action_under_budget() {
    let fx = build_fixture();
    let mut measured = Vec::new();
    for source in SOURCES {
        let mut state = fx.state.clone();
        for action in samples(&fx) {
            let started = Instant::now();
            let trace = dispatch_action(&mut state, action.clone(), source);
            let elapsed = started.elapsed();
            measured.push(Sample {
                layer: "reducer",
                mode: "sequence",
                action: action.name(),
                source,
                elapsed,
                handled: Some(trace.outcome == crate::actions::ActionOutcome::Handled),
            });
        }
    }
    let total: Duration = measured.iter().map(|sample| sample.elapsed).sum();
    println!(
        "reducer/sequence: {} dispatches, total {total:?}",
        measured.len()
    );
    assert!(total < REDUCER_TOTAL_BUDGET, "reducer total {total:?}");
    report(&mut measured, "reducer/sequence");
    assert_budget(&measured);
}

// ---------------------------------------------------------------------------------------------
// Layer 2: full window handler (`ExplorerRoot::handle_action`) in a GPUI test window
// ---------------------------------------------------------------------------------------------

pub(crate) fn open_root(
    cx: &mut gpui::TestAppContext,
    state: &AppViewState,
) -> gpui::WindowHandle<crate::ExplorerRoot> {
    let state = state.clone();
    cx.open_window(
        gpui::size(gpui::px(1_280.0), gpui::px(800.0)),
        move |_, _| {
            let mut root = crate::ExplorerRoot::new(crate::UiTokens::default());
            root.state = state;
            root
        },
    )
}

/// Dispatches through the production window handler; `None` when the window is gone.
fn dispatch_in_window(
    cx: &mut gpui::TestAppContext,
    window: gpui::WindowHandle<crate::ExplorerRoot>,
    prepare: Option<(&Fixture, Setup)>,
    action: &ExplorerAction,
    source: ActionSource,
) -> Option<Duration> {
    let action = action.clone();
    window
        .update(cx, move |root, window, cx| {
            if let Some((fx, setup)) = prepare {
                root.state = fx.state.clone();
                apply_setup(&mut root.state, fx, setup);
            }
            let started = Instant::now();
            root.dispatch_action_for_test(action, source, window, cx);
            started.elapsed()
        })
        .ok()
}

#[gpui::test]
fn ui_latency_window_handler_fresh_state_every_action_under_budget(cx: &mut gpui::TestAppContext) {
    let fx = build_fixture();
    let mut measured = Vec::new();
    let mut window = open_root(cx, &fx.state);
    for action in samples(&fx) {
        for source in SOURCES {
            let elapsed =
                dispatch_in_window(cx, window, Some((&fx, setup_for(&action))), &action, source)
                    .unwrap_or_else(|| panic!("window unavailable before {}", action.name()));
            measured.push(Sample {
                layer: "window",
                mode: "fresh",
                action: action.name(),
                source,
                elapsed,
                handled: None,
            });
            // Let spawned foreground/background follow-ups settle so they cannot leak into the
            // next measurement, then replace a window that the action legitimately closed.
            cx.run_until_parked();
            if window.update(cx, |_, _, _| ()).is_err() {
                window = open_root(cx, &fx.state);
            }
        }
    }
    let total: Duration = measured.iter().map(|sample| sample.elapsed).sum();
    println!(
        "window/fresh: {} dispatches, total {total:?}",
        measured.len()
    );
    report(&mut measured, "window/fresh");
    assert_budget(&measured);
}

#[gpui::test]
fn ui_latency_window_handler_sequential_session_every_action_under_budget(
    cx: &mut gpui::TestAppContext,
) {
    let fx = build_fixture();
    let mut measured = Vec::new();
    for source in SOURCES {
        let mut window = open_root(cx, &fx.state);
        for action in samples(&fx) {
            let elapsed = match dispatch_in_window(cx, window, None, &action, source) {
                Some(elapsed) => elapsed,
                None => {
                    window = open_root(cx, &fx.state);
                    dispatch_in_window(cx, window, None, &action, source)
                        .unwrap_or_else(|| panic!("fresh window rejected {}", action.name()))
                }
            };
            measured.push(Sample {
                layer: "window",
                mode: "sequence",
                action: action.name(),
                source,
                elapsed,
                handled: None,
            });
            cx.run_until_parked();
        }
    }
    let total: Duration = measured.iter().map(|sample| sample.elapsed).sum();
    println!(
        "window/sequence: {} dispatches, total {total:?}",
        measured.len()
    );
    report(&mut measured, "window/sequence");
    assert_budget(&measured);
}

/// Rendering is part of the reaction the user sees: after each action the next frame (layout +
/// paint of the 10,000-row view through the virtualized list) must also fit the budget.
#[gpui::test]
#[cfg_attr(
    debug_assertions,
    ignore = "release-only frame gate: an unoptimized full-window draw costs 70-110 ms for every action alike"
)]
fn ui_latency_window_frame_after_every_action_under_budget(cx: &mut gpui::TestAppContext) {
    let fx = build_fixture();
    let mut measured = Vec::new();
    let mut window = open_root(cx, &fx.state);
    let any: gpui::AnyWindowHandle = window.into();
    cx.update_window(any, |_, window, cx| window.draw(cx).clear(cx))
        .expect("initial frame");
    for action in samples(&fx) {
        if matches!(action, ExplorerAction::CloseWindow) {
            continue;
        }
        let source = ActionSource::Mouse;
        if dispatch_in_window(cx, window, Some((&fx, setup_for(&action))), &action, source)
            .is_none()
        {
            window = open_root(cx, &fx.state);
            continue;
        }
        cx.run_until_parked();
        let any: gpui::AnyWindowHandle = window.into();
        let Ok(elapsed) = cx.update_window(any, |_, window, cx| {
            let started = Instant::now();
            window.draw(cx).clear(cx);
            started.elapsed()
        }) else {
            window = open_root(cx, &fx.state);
            continue;
        };
        measured.push(Sample {
            layer: "frame",
            mode: "fresh",
            action: action.name(),
            source,
            elapsed,
            handled: None,
        });
    }
    report(&mut measured, "frame/fresh");
    assert_budget(&measured);
}

// ---------------------------------------------------------------------------------------------
// Secondary-window entry points
// ---------------------------------------------------------------------------------------------

type SecondaryDispatcher = fn(
    &mut crate::ExplorerRoot,
    ExplorerAction,
    ActionSource,
    &mut gpui::Window,
    &mut gpui::Context<crate::ExplorerRoot>,
);

/// The bookmark manager/editor/action/delete windows, Folder Options, the transfer center and
/// the Details column popup all forward into the owning `ExplorerRoot` through these public
/// dispatchers. Each is driven with the action family its window emits.
#[gpui::test]
fn ui_latency_secondary_window_dispatchers_under_budget(cx: &mut gpui::TestAppContext) {
    let bookmark_family = |name: &str| name.contains("Bookmark");
    let folder_options_family = |name: &str| {
        name.contains("FolderOption")
            || name.contains("CacheInspector")
            || name.contains("Saved")
            || name.contains("ThumbnailCache")
            || name.contains("Extension")
            || name.contains("RestorePreviousSession")
    };
    let transfer_family = |name: &str| name.contains("TransferPanel") || name == "CancelOperation";
    let details_family = |name: &str| name.contains("Details");
    let dispatchers: [(&str, SecondaryDispatcher, &dyn Fn(&str) -> bool); 8] = [
        (
            "bookmark_manager",
            |root, action, source, window, cx| {
                root.dispatch_bookmark_manager_action(action, source, window, cx);
            },
            &bookmark_family,
        ),
        (
            "bookmark_editor",
            |root, action, source, window, cx| {
                root.dispatch_bookmark_editor_action(action, source, window, cx);
            },
            &bookmark_family,
        ),
        (
            "bookmark_action_window",
            |root, action, source, window, cx| {
                root.dispatch_bookmark_action_window_action(action, source, window, cx);
            },
            &bookmark_family,
        ),
        (
            "bookmark_folder_editor",
            |root, action, source, window, cx| {
                root.dispatch_bookmark_folder_editor_action(action, source, window, cx);
            },
            &bookmark_family,
        ),
        (
            "bookmark_folder_delete",
            |root, action, source, window, cx| {
                root.dispatch_bookmark_folder_delete_window_action(action, source, window, cx);
            },
            &bookmark_family,
        ),
        (
            "folder_options",
            |root, action, source, window, cx| {
                let _ = root.dispatch_folder_options_action(action, source, window, cx);
            },
            &folder_options_family,
        ),
        (
            "transfer_window",
            |root, action, source, window, cx| {
                root.dispatch_transfer_window_action(action, source, window, cx);
            },
            &transfer_family,
        ),
        (
            "details_column_popup",
            |root, action, _source, window, cx| {
                root.dispatch_details_column_popup_action(action, window, cx);
            },
            &details_family,
        ),
    ];
    let fx = build_fixture();
    let window = open_root(cx, &fx.state);
    let mut measured = Vec::new();
    for (label, dispatch, family) in dispatchers {
        let mut covered = 0_usize;
        for action in samples(&fx)
            .into_iter()
            .filter(|action| family(action.name()))
        {
            covered += 1;
            let setup = setup_for(&action);
            let name = action.name();
            let elapsed = window
                .update(cx, |root, window, cx| {
                    root.state = fx.state.clone();
                    apply_setup(&mut root.state, &fx, setup);
                    let started = Instant::now();
                    dispatch(root, action, ActionSource::Mouse, window, cx);
                    started.elapsed()
                })
                .unwrap_or_else(|_| panic!("{label}: window closed by {name}"));
            cx.run_until_parked();
            measured.push(Sample {
                layer: label,
                mode: "fresh",
                action: name,
                source: ActionSource::Mouse,
                elapsed,
                handled: None,
            });
        }
        assert!(covered > 0, "{label} has no sampled actions");
    }
    report(&mut measured, "secondary dispatchers");
    assert_budget(&measured);
}
