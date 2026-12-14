//! Directory enumeration and entry metadata (Navigate, Refresh, columns).

use std::{
    fs,
    os::unix::{ffi::OsStrExt as _, fs::MetadataExt as _},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use explorer_common::ExplorerError;
use explorer_model::{
    ColumnCycleOutcome, ColumnFilesystemIdentity, ColumnListingTerminal, DriveKind, ExplorerEvent,
    FileEntry, FileEntryMetadata, LocationDescriptor, LocationMetadata, NamespaceCapabilities,
    RequestContext, ShellItemId,
};

use crate::{
    errors::{cancelled, input_error, io_error, unsupported},
    service::ServiceContext,
};

/// Entries per `DirectoryBatch`/`ColumnDirectoryBatch`; matches the Windows adapter's order of
/// magnitude so the UI's incremental insertion behaves the same.
const BATCH_ITEM_CAP: usize = 256;
/// Seconds between 1601-01-01 (Windows FILETIME epoch used by sort keys) and 1970-01-01.
const FILETIME_UNIX_OFFSET_SECONDS: u64 = 11_644_473_600;
const FILETIME_TICKS_PER_SECOND: u64 = 10_000_000;
const FILE_ATTRIBUTE_READONLY: u32 = 0x1;
const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;

/// Stable per-path identity. A path (not the inode) is used so a watcher can name removed items.
///
/// # Panics
///
/// Never: the prefix byte keeps the identity non-empty.
#[allow(
    clippy::expect_used,
    reason = "the leading prefix byte makes the identity non-empty, the only rejected input"
)]
pub fn filesystem_item_id(path: &Path) -> ShellItemId {
    let bytes = path.as_os_str().as_bytes();
    let mut identity = Vec::with_capacity(bytes.len() + 1);
    identity.push(b'P');
    identity.extend_from_slice(bytes);
    ShellItemId::from_provider_bytes(identity).expect("prefixed identity is never empty")
}

/// Builds the directory row for one local path, following symlinks for type and size.
pub fn local_file_entry(path: &Path) -> Option<FileEntry> {
    let link_metadata = fs::symlink_metadata(path).ok()?;
    let metadata = fs::metadata(path).unwrap_or(link_metadata);
    let display_name = path.file_name().map_or_else(
        || path.to_string_lossy().into_owned(),
        |name| name.to_string_lossy().into_owned(),
    );
    Some(entry_from_metadata(path.to_path_buf(), display_name, &metadata))
}

fn entry_from_metadata(path: PathBuf, display_name: String, metadata: &fs::Metadata) -> FileEntry {
    let is_container = metadata.is_dir();
    let mut attributes = 0;
    if display_name.starts_with('.') {
        attributes |= FILE_ATTRIBUTE_HIDDEN;
    }
    if is_container {
        attributes |= FILE_ATTRIBUTE_DIRECTORY;
    }
    if metadata.permissions().readonly() {
        attributes |= FILE_ATTRIBUTE_READONLY;
    }
    let modified = metadata.modified().ok();
    let created = metadata.created().ok();
    FileEntry {
        id: filesystem_item_id(&path),
        location: LocationDescriptor::file_system(path),
        is_container,
        metadata: FileEntryMetadata {
            modified_display: modified.map(format_time),
            modified_sort_key: modified.and_then(filetime_ticks),
            created_display: created.map(format_time),
            created_sort_key: created.and_then(filetime_ticks),
            size_bytes: (!is_container).then_some(metadata.len()),
            type_display: Some(type_display(&display_name, is_container)),
            filesystem_attributes: attributes,
            unix_mode: Some(metadata.mode()),
            namespace_capabilities: capabilities(is_container),
            ..FileEntryMetadata::default()
        },
        display_name,
    }
}

/// Converts a timestamp to the Windows FILETIME tick sort key the UI expects.
fn filetime_ticks(time: SystemTime) -> Option<u64> {
    let since_epoch = time.duration_since(UNIX_EPOCH).ok()?;
    since_epoch
        .as_secs()
        .checked_add(FILETIME_UNIX_OFFSET_SECONDS)?
        .checked_mul(FILETIME_TICKS_PER_SECOND)?
        .checked_add(u64::from(since_epoch.subsec_nanos() / 100))
}

fn format_time(time: SystemTime) -> String {
    let local: chrono::DateTime<chrono::Local> = time.into();
    local.format("%Y/%m/%d %H:%M").to_string()
}

/// Placeholder type names until L2 resolves shared-mime-info comments.
fn type_display(name: &str, is_container: bool) -> String {
    if is_container {
        return "檔案資料夾".to_owned();
    }
    // A leading dot marks a hidden file, not an extension (`.bashrc` has none).
    match Path::new(name.trim_start_matches('.')).extension() {
        Some(extension) if !extension.is_empty() => {
            format!("{} 檔案", extension.to_string_lossy().to_uppercase())
        }
        _ => "檔案".to_owned(),
    }
}

/// Advertises the full local-filesystem capability set. Commands whose subsystem is not ported
/// yet still answer with a typed "unsupported" terminal, so later phases need no change here.
fn capabilities(is_container: bool) -> NamespaceCapabilities {
    let mut bits = NamespaceCapabilities::OPEN
        | NamespaceCapabilities::CONTEXT_MENU
        | NamespaceCapabilities::PIN
        | NamespaceCapabilities::COPY
        | NamespaceCapabilities::DROP
        | NamespaceCapabilities::RENAME
        | NamespaceCapabilities::DELETE
        | NamespaceCapabilities::PROPERTIES;
    if is_container {
        bits |= NamespaceCapabilities::ENUMERATE
            | NamespaceCapabilities::SEARCH
            | NamespaceCapabilities::PASTE;
    } else {
        bits |= NamespaceCapabilities::THUMBNAIL | NamespaceCapabilities::PREVIEW;
    }
    NamespaceCapabilities::from_public_bits(bits)
}

fn require_directory<'a>(
    operation: &str,
    location: &'a LocationDescriptor,
) -> Result<&'a Path, ExplorerError> {
    let Some(path) = location.path() else {
        return Err(unsupported(operation, "L3 (non-filesystem namespaces)"));
    };
    if !path.is_absolute() {
        return Err(input_error(
            operation,
            "請輸入完整路徑。",
            "relative filesystem path",
        ));
    }
    let metadata = fs::metadata(path).map_err(|error| io_error(operation, path, &error))?;
    if !metadata.is_dir() {
        return Err(input_error(
            operation,
            "這個位置不是資料夾。",
            "navigation target is not a directory",
        ));
    }
    Ok(path)
}

/// Streams a directory in batches. Returns `Ok(false)` when the sink stopped early.
fn enumerate_directory(
    context: &RequestContext,
    operation: &str,
    path: &Path,
    mut sink: impl FnMut(Vec<FileEntry>) -> bool,
) -> Result<bool, ExplorerError> {
    let reader = fs::read_dir(path).map_err(|error| io_error(operation, path, &error))?;
    let mut batch = Vec::with_capacity(BATCH_ITEM_CAP);
    for item in reader {
        if context.cancellation.is_cancelled() {
            return Err(cancelled(operation));
        }
        // Entries that vanish or deny stat between readdir and stat are skipped, like Explorer.
        let Ok(item) = item else {
            continue;
        };
        let child = item.path();
        let Ok(link_metadata) = item.metadata() else {
            continue;
        };
        let metadata = if link_metadata.file_type().is_symlink() {
            fs::metadata(&child).unwrap_or(link_metadata)
        } else {
            link_metadata
        };
        let display_name = item.file_name().to_string_lossy().into_owned();
        batch.push(entry_from_metadata(child, display_name, &metadata));
        if batch.len() >= BATCH_ITEM_CAP && !sink(std::mem::take(&mut batch)) {
            return Ok(false);
        }
    }
    if !batch.is_empty() && !sink(batch) {
        return Ok(false);
    }
    Ok(true)
}

fn location_title(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.to_string_lossy().into_owned(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// Navigate / Refresh / OpenItem(tab): `LocationResolved`, `DirectoryBatch`*, `DirectoryFinished`,
/// then (re)arms the tab's watcher.
pub(crate) fn navigate(
    service: &ServiceContext,
    context: &RequestContext,
    location: &LocationDescriptor,
) -> Result<(), ExplorerError> {
    const OPERATION: &str = "navigate";
    if context.cancellation.is_cancelled() {
        return Err(cancelled(OPERATION));
    }
    if !crate::mounts::is_this_pc(location) {
        crate::mounts::forget_tab(context.tab_id);
    }
    if let Some(result) = crate::mounts::navigate_namespace(service, context, location) {
        return result;
    }
    let path = match require_directory(OPERATION, location) {
        Ok(path) => path,
        Err(error) => {
            service.watches.unwatch(context.tab_id);
            return Err(error);
        }
    };
    let can_write = fs::metadata(path).is_ok_and(|metadata| !metadata.permissions().readonly());
    service.publish(ExplorerEvent::LocationResolved {
        context: context.clone(),
        metadata: LocationMetadata {
            descriptor: location.clone(),
            display_title: location_title(path),
            can_go_up: path.parent().is_some(),
            can_write,
        },
    });
    let completed = enumerate_directory(context, OPERATION, path, |entries| {
        service.publish(ExplorerEvent::DirectoryBatch {
            context: context.clone(),
            entries,
        });
        !context.cancellation.is_cancelled()
    })?;
    if !completed || context.cancellation.is_cancelled() {
        return Err(cancelled(OPERATION));
    }
    service.publish(ExplorerEvent::DirectoryFinished {
        context: context.clone(),
    });
    service.watches.watch(context, path);
    Ok(())
}

/// One auxiliary column listing; never touches tab history or the tab watcher.
pub(crate) fn enumerate_column(
    service: &ServiceContext,
    context: &RequestContext,
    location: &LocationDescriptor,
    branch_revision: u64,
) -> Result<(), ExplorerError> {
    const OPERATION: &str = "enumerate column";
    if let Some(error) = explorer_model::column_listing_rejected(location, DriveKind::Fixed) {
        return Err(error);
    }
    if context.cancellation.is_cancelled() {
        return Err(cancelled(OPERATION));
    }
    let path = require_directory(OPERATION, location)?;
    let mut entry_count = 0_usize;
    let completed = enumerate_directory(context, OPERATION, path, |entries| {
        entry_count = entry_count.saturating_add(entries.len());
        service.publish(ExplorerEvent::ColumnDirectoryBatch {
            context: context.clone(),
            branch_revision,
            location: location.clone(),
            entries,
        });
        !context.cancellation.is_cancelled()
    })?;
    if !completed || context.cancellation.is_cancelled() {
        return Err(cancelled(OPERATION));
    }
    service.publish(ExplorerEvent::ColumnDirectoryFinished {
        context: context.clone(),
        branch_revision,
        location: location.clone(),
        outcome: if entry_count == 0 {
            ColumnListingTerminal::Empty
        } else {
            ColumnListingTerminal::Finished
        },
    });
    Ok(())
}

/// `F` + device (8 bytes LE) + inode (16 bytes LE): detects bind mounts / symlinks that point back
/// at an ancestor even when the literal paths differ.
fn column_identity(path: &Path) -> Result<ColumnFilesystemIdentity, ExplorerError> {
    let metadata =
        fs::metadata(path).map_err(|error| io_error("read item identity", path, &error))?;
    let mut bytes = Vec::with_capacity(25);
    bytes.push(b'F');
    bytes.extend_from_slice(&metadata.dev().to_le_bytes());
    bytes.extend_from_slice(&u128::from(metadata.ino()).to_le_bytes());
    ColumnFilesystemIdentity::from_bytes(&bytes).ok_or_else(|| {
        input_error(
            "read item identity",
            "無法確認這個資料夾是否指回上層。",
            "filesystem identity was not a resolved file id",
        )
    })
}

pub(crate) fn resolve_column_cycle(
    service: &ServiceContext,
    context: &RequestContext,
    location: &LocationDescriptor,
    ancestors: &[LocationDescriptor],
    branch_revision: u64,
    column: usize,
    item: &ShellItemId,
) -> Result<(), ExplorerError> {
    const OPERATION: &str = "resolve column cycle";
    if context.cancellation.is_cancelled() {
        return Err(cancelled(OPERATION));
    }
    let outcome = column_cycle_outcome(context, location, ancestors)?;
    service.publish(ExplorerEvent::ColumnCycleResolved {
        context: context.clone(),
        branch_revision,
        column,
        item: item.clone(),
        location: location.clone(),
        outcome,
    });
    Ok(())
}

fn column_cycle_outcome(
    context: &RequestContext,
    location: &LocationDescriptor,
    ancestors: &[LocationDescriptor],
) -> Result<ColumnCycleOutcome, ExplorerError> {
    if let Some(error) = explorer_model::column_listing_rejected(location, DriveKind::Fixed) {
        return Ok(ColumnCycleOutcome::Unsupported(error));
    }
    let Some(path) = location.path() else {
        return Ok(ColumnCycleOutcome::Unsupported(unsupported(
            "resolve column cycle",
            "L3",
        )));
    };
    let child = match column_identity(path) {
        Ok(identity) => identity,
        Err(error) => return Ok(ColumnCycleOutcome::Failed(error)),
    };
    let mut identities = Vec::with_capacity(ancestors.len().saturating_add(1));
    for ancestor in ancestors {
        if context.cancellation.is_cancelled() {
            return Err(cancelled("resolve column cycle"));
        }
        if let Some(error) = explorer_model::column_listing_rejected(ancestor, DriveKind::Fixed) {
            return Ok(ColumnCycleOutcome::Unsupported(error));
        }
        let Some(ancestor_path) = ancestor.path() else {
            return Ok(ColumnCycleOutcome::Failed(input_error(
                "resolve column cycle",
                "無法確認這個資料夾是否指回上層。",
                "column ancestor has no filesystem path",
            )));
        };
        let identity = match column_identity(ancestor_path) {
            Ok(identity) => identity,
            Err(error) => return Ok(ColumnCycleOutcome::Failed(error)),
        };
        if identity == child {
            return Ok(ColumnCycleOutcome::Cycle {
                matched: ancestor.clone(),
            });
        }
        identities.push((ancestor.clone(), identity));
    }
    identities.push((location.clone(), child));
    Ok(ColumnCycleOutcome::Distinct { identities })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sort_keys_use_windows_filetime_ticks() {
        let time = UNIX_EPOCH + std::time::Duration::from_secs(1);
        assert_eq!(
            filetime_ticks(time),
            Some((FILETIME_UNIX_OFFSET_SECONDS + 1) * FILETIME_TICKS_PER_SECOND)
        );
    }

    #[test]
    fn type_names_follow_extension() {
        assert_eq!(type_display("a.txt", false), "TXT 檔案");
        assert_eq!(type_display("Makefile", false), "檔案");
        assert_eq!(type_display(".bashrc", false), "檔案");
        assert_eq!(type_display(".config.json", false), "JSON 檔案");
        assert_eq!(type_display("dir", true), "檔案資料夾");
    }

    #[test]
    fn entries_mark_dotfiles_hidden_and_folders_as_containers() {
        let root = tempfile::tempdir().expect("temp dir");
        fs::create_dir(root.path().join("sub")).expect("mkdir");
        fs::write(root.path().join(".hidden"), b"x").expect("write");
        let folder = local_file_entry(&root.path().join("sub")).expect("folder entry");
        assert!(folder.is_container);
        assert_eq!(folder.metadata.size_bytes, None);
        let hidden = local_file_entry(&root.path().join(".hidden")).expect("file entry");
        assert!(!hidden.is_container);
        assert_eq!(hidden.metadata.size_bytes, Some(1));
        assert_ne!(hidden.metadata.filesystem_attributes & FILE_ATTRIBUTE_HIDDEN, 0);
        assert_eq!(
            hidden.id,
            filesystem_item_id(&root.path().join(".hidden")),
            "ids are path-derived so watcher removals can name them"
        );
    }

    #[test]
    fn column_identity_matches_for_same_directory() {
        let root = tempfile::tempdir().expect("temp dir");
        let a = column_identity(root.path()).expect("identity");
        let b = column_identity(&root.path().join(".")).expect("identity");
        assert_eq!(a, b);
    }
}
