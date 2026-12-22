// Windows-only crate: on other targets it compiles to an empty library so
// `cargo check --workspace` works everywhere (Linux uses explorer-shell-linux).
#![cfg(windows)]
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
//! Windows-only adapter boundary for Shell, COM, OLE, and native operations.
#![allow(
    clippy::must_use_candidate,
    reason = "Shell value factories and observations do not require universal consumption annotations"
)]

mod clipboard;
pub use clipboard::{
    native_clipboard_sequence, publish_native_file_clipboard,
    publish_native_file_clipboard_with_token, read_native_file_clipboard,
    read_native_file_clipboard_with_token,
};
mod context_menu;
mod context_menu_cache;
mod context_menu_theme;
mod directory_indexer;
mod document_search;
pub use document_search::document_search_worker;
mod drag_drop;
mod filezilla;
pub use filezilla::try_filezilla_drop;
mod everything;
pub use everything::{IndexedFolderEntryV1, query_folder_index};
mod bc7_codec;
mod bc7_pipeline;
mod explorer_handoff;
mod explorer_intercept_tracker;
mod explorer_pins;
mod explorer_tabs;
mod extension;
mod file_history;
mod file_operation;
mod icon;
mod icon_disk_cache;
mod icon_raw_cache;
mod immersive_popup;
mod shell_reveal;
pub use bc7_codec::{Bc7PipelineStatsV1, bc7_pipeline_stats};
pub use bc7_pipeline::{Bc7JobStatsV1, job_stats as bc7_job_stats};
pub use icon_disk_cache::{
    ShellBc7RuntimeGatesV1, ShellDiskCacheStatsV1, icon_disk_cache_stats,
    set_shell_bc7_runtime_gates, set_shell_disk_cache_limits, shell_bc7_runtime_gates,
    thumbnail_disk_cache_stats,
};
mod namespace;
mod native_crash;
pub use native_crash::install_native_crash_log;
mod native;
mod navigation;
mod preview;
mod process_current_directory;
mod restart_manager;
mod search;
pub use search::{indexed_launcher_paths, probe_search_engine_availability};
mod shell_new;
mod sta;
mod thumbnail;
mod watcher;

pub use context_menu::{
    ContextMenuQuerySnapshot, ContextMenuResourceSnapshot, OwnedPopupActivation,
    context_menu_message_waker,
    OwnedPopupMenuEntry, OwnedPopupMenuItem, PersistentPopupEvent, PersistentPopupPublisher,
    execute_in_worker as execute_context_menu_in_worker,
    execute_prepared_in_worker as execute_prepared_context_menu_in_worker,
    owned_popup_command_policies, persistent_popup_session, prewarm_context_menu_handlers,
    pump_context_menu_messages,
    query_in_worker as query_context_menu_in_worker,
    query_in_worker_with_profile as query_context_menu_in_worker_with_profile,
    query_snapshot_in_worker_with_profile as query_context_menu_snapshot_in_worker_with_profile,
    show_owned_popup_menu, show_owned_popup_menu_with_persistence,
};
pub use drag_drop::{
    DragResourceSnapshot, RightDragChoice, SystemDragThreshold, choose_right_drag_effect,
    dropped_file_operation, modifiers_from_key_state, negotiate_native_effect,
    requested_cross_filesystem_drag_effect, take_last_native_drag_effect,
};
pub use explorer_handoff::{
    ExplorerHandoffWindow, explorer_is_showing_target, explorer_open_target,
    open_file_explorer_windows,
};
pub use explorer_intercept_tracker::InterceptedExplorerEvent;
pub use explorer_pins::snapshot_windows_explorer_pinned_folders;
pub use explorer_tabs::{
    ExplorerTabSnapshot, ExplorerWindowSnapshot, InterceptedExplorerTab, close_explorer_windows,
    descriptor_from_explorer_path, location_from_explorer_path, run_live_explorer_interceptor,
    snapshot_open_explorer_windows,
};
pub use extension::tortoise_git_is_installed;
pub use namespace::inspect_namespace_item;
pub use native::NativeResourceSnapshot;
pub use navigation::{
    DIRECTORY_BATCH_BYTE_CAP, DIRECTORY_BATCH_ITEM_CAP, open_default, open_default_detached,
};
pub use preview::{
    AttachedPreviewSession, PreviewHandlerHost, PreviewLookup, render_preview_in_worker,
};
pub use process_current_directory::{
    CurrentDirectoryOwnerBatchTerminal, CurrentDirectoryOwnerMatch,
    discover_current_directory_owners_read_only,
};
pub use restart_manager::discover_lock_owners_read_only;
pub use shell_new::{registered_shell_new_items, registered_shell_new_items_in_worker};
pub use shell_reveal::{
    ShellRevealWindow, reveal_in_registered_application, run_download_reveal_resident,
};
pub use sta::{
    ShellDomainDiagnostics, ShellStaEndpointError, ShellStaError, ShellStaHandle, ShellStaState,
    StaResourceSnapshot,
};
pub use thumbnail::{clear_thumbnail_disk_cache, load_shell_thumbnail, load_shell_thumbnail_rgba};

#[cfg(test)]
pub(crate) fn live_explorer_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Opens a new Command Prompt, using the current Explorer folder when available.
pub fn launch_command_prompt(working_directory: Option<&std::path::Path>) -> std::io::Result<()> {
    use std::os::windows::process::CommandExt as _;

    const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
    let mut command = std::process::Command::new("cmd.exe");
    command.creation_flags(CREATE_NEW_CONSOLE);
    if let Some(directory) = working_directory.filter(|directory| directory.is_dir()) {
        command.current_dir(directory);
    }
    command.spawn().map(|_| ())
}

/// Returns one bounded owned snapshot for a disposable namespace worker.
/// No PIDL or COM interface leaves the caller's apartment.
///
/// # Errors
/// Returns a typed Shell error when the location cannot be resolved or enumerated.
pub fn enumerate_namespace_in_worker(
    location: &explorer_model::LocationDescriptor,
    maximum_items: usize,
) -> Result<Vec<explorer_model::FileEntry>, explorer_common::ExplorerError> {
    let resolved = navigation::resolve_location(location)?;
    let context = explorer_model::RequestContext::new(
        explorer_model::TabId::new(),
        explorer_model::Generation::new(1),
    );
    let mut entries = Vec::new();
    navigation::enumerate_directory(&context, &resolved, |event| {
        if let explorer_model::ExplorerEvent::DirectoryBatch { entries: batch, .. } = event {
            let remaining = maximum_items.saturating_sub(entries.len());
            entries.extend(batch.into_iter().take(remaining));
        }
        entries.len() < maximum_items
    })?;
    Ok(entries)
}

impl explorer_model::ExplorerService for ShellStaHandle {
    fn submit(
        &self,
        command: explorer_model::ExplorerCommand,
    ) -> Result<(), explorer_model::ExplorerServiceError> {
        ShellStaHandle::submit(self, command).map_err(|error| match error {
            ShellStaEndpointError::CommandQueueFull => {
                explorer_model::ExplorerServiceError::Overloaded
            }
            ShellStaEndpointError::CommandEndpointDisconnected
            | ShellStaEndpointError::EventEndpointDisconnected => {
                explorer_model::ExplorerServiceError::Disconnected
            }
            ShellStaEndpointError::Poisoned => explorer_model::ExplorerServiceError::Internal,
        })
    }

    fn try_recv(
        &self,
    ) -> Result<Option<explorer_model::ExplorerEvent>, explorer_model::ExplorerServiceError> {
        self.try_recv_event().map_err(|error| match error {
            ShellStaEndpointError::CommandQueueFull => {
                explorer_model::ExplorerServiceError::Overloaded
            }
            ShellStaEndpointError::CommandEndpointDisconnected
            | ShellStaEndpointError::EventEndpointDisconnected => {
                explorer_model::ExplorerServiceError::Disconnected
            }
            ShellStaEndpointError::Poisoned => explorer_model::ExplorerServiceError::Internal,
        })
    }
}

/// Describes the platform boundary without exposing Win32 types to consumers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ShellPlatform {
    pub requires_sta: bool,
}

impl ShellPlatform {
    /// Returns the Windows Shell apartment policy.
    pub const fn windows() -> Self {
        Self { requires_sta: true }
    }
}
