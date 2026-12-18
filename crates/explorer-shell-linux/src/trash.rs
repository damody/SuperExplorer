//! freedesktop.org Trash: the trash view (`shell:RecycleBinFolder`), restore and empty.
//! Moving to the trash is `FileOperationKind::RecycleDelete` in `file_ops`.

use std::path::{Path, PathBuf};

use explorer_common::ExplorerError;
use explorer_linux_fileops::trash::{Trash, TrashedItem};
use explorer_model::{
    ExplorerEvent, FileEntry, FileOperationKind, LocationDescriptor, LocationMetadata,
    NamespaceCapabilities, RequestContext,
};

use crate::service::ServiceContext;

/// Rows per `DirectoryBatch`, same as directory listings.
const BATCH: usize = 256;

/// The current user's trash (home trash plus per-volume trashes).
pub(crate) fn trash() -> Trash {
    Trash::from_env().unwrap_or_else(|error| {
        tracing::warn!(%error, "trash location unavailable; trash operations will fail");
        Trash::new(PathBuf::from("/nonexistent/superexplorer-trash"), u32::MAX)
    })
}

/// Lists every trashed item. Rows show the original name; the row's location is the stored item
/// (`…/Trash/files/<name>`), so open, copy and drag act on the real file, and `title_display`
/// carries the original folder.
pub(crate) fn navigate(
    service: &ServiceContext,
    context: &RequestContext,
    location: &LocationDescriptor,
) -> Result<(), ExplorerError> {
    let trash = trash();
    service.publish(ExplorerEvent::LocationResolved {
        context: context.clone(),
        metadata: LocationMetadata {
            descriptor: location.clone(),
            display_title: crate::mounts::catalog().t("nav-recycle-bin"),
            can_go_up: false,
            can_write: false,
        },
    });
    let entries: Vec<FileEntry> = trash.list().iter().filter_map(trash_entry).collect();
    for batch in entries.chunks(BATCH) {
        if context.cancellation.is_cancelled() {
            return Err(crate::errors::cancelled("list trash"));
        }
        service.publish(ExplorerEvent::DirectoryBatch {
            context: context.clone(),
            entries: batch.to_vec(),
        });
    }
    service.publish(ExplorerEvent::DirectoryFinished {
        context: context.clone(),
    });
    service
        .watches
        .watch(context, &trash.home_directory().files_dir());
    Ok(())
}

fn trash_entry(item: &TrashedItem) -> Option<FileEntry> {
    let mut entry = crate::fs_enum::local_file_entry(&item.files_path())?;
    entry.display_name = item.original_name().to_string_lossy().into_owned();
    entry.metadata.title_display = item
        .original_path
        .parent()
        .map(|parent| parent.display().to_string());
    entry.metadata.namespace_capabilities = trashed_capabilities(entry.is_container);
    Some(entry)
}

/// Trashed rows can be opened, copied, restored or deleted for good; renaming, pinning or dropping
/// into them would detach the stored file from its `.trashinfo`.
fn trashed_capabilities(is_container: bool) -> NamespaceCapabilities {
    let mut bits = NamespaceCapabilities::OPEN
        | NamespaceCapabilities::CONTEXT_MENU
        | NamespaceCapabilities::COPY
        | NamespaceCapabilities::DELETE
        | NamespaceCapabilities::RESTORE
        | NamespaceCapabilities::PROPERTIES;
    if !is_container {
        bits |= NamespaceCapabilities::THUMBNAIL | NamespaceCapabilities::PREVIEW;
    }
    NamespaceCapabilities::from_public_bits(bits)
}

/// Whether `location` is the trash view (`shell:RecycleBinFolder`).
pub(crate) fn is_trash_location(location: &LocationDescriptor) -> bool {
    matches!(location, LocationDescriptor::ParsingName(value)
        if value.eq_ignore_ascii_case(explorer_linux_system::namespace::TRASH_PARSING_NAME))
}

/// Moves trashed items (given by their `…/Trash/files/<name>` path) back to where they came from.
/// Items whose original location is taken are restored next to it under a numbered name.
pub fn restore_from_trash(paths: &[PathBuf]) -> Vec<Result<PathBuf, ExplorerError>> {
    let trash = trash();
    paths
        .iter()
        .map(|path| {
            let item = trash.item_for_files_path(path).ok_or_else(|| {
                explorer_linux_fileops::io_error(
                    "restore from trash",
                    path,
                    &std::io::Error::from(std::io::ErrorKind::NotFound),
                )
            })?;
            trash.restore(&item, true)
        })
        .collect()
}

/// Permanently deletes everything in every trash. Returns per-item failures.
pub fn empty_trash() -> Vec<ExplorerError> {
    trash().empty()
}

/// Whether `path` is an item stored in one of the user's trashes.
pub fn is_trashed_item(path: &Path) -> bool {
    trash().item_for_files_path(path).is_some()
}

/// After a move or permanent delete out of a trash, drops the now orphaned `.trashinfo` files so
/// other file managers do not list ghosts.
pub(crate) fn forget_removed_entries(trash: &Trash, kind: &FileOperationKind) {
    let (FileOperationKind::Move { items, .. } | FileOperationKind::PermanentDelete { items, .. }) =
        kind
    else {
        return;
    };
    let directories = trash.directories();
    for item in items {
        let Some(path) = item.location.path() else {
            continue;
        };
        if std::fs::symlink_metadata(path).is_ok() {
            continue;
        }
        let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
            continue;
        };
        if let Some(directory) = directories.iter().find(|dir| dir.files_dir() == parent) {
            let mut info = name.to_os_string();
            info.push(".trashinfo");
            let _ = std::fs::remove_file(directory.info_dir().join(info));
        }
    }
}
