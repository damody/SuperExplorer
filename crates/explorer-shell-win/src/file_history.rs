//! Replays file changes reported by this application's native operations.
#![allow(unsafe_code, reason = "Win32 rename without replacement requires FFI")]

use std::{
    path::{Path, PathBuf},
    sync::mpsc::sync_channel,
};

use explorer_common::{ExplorerError, ExplorerErrorKind};
use explorer_model::{
    FileOperationFlags, FileOperationKind, FileOperationRequest, ItemDescriptor,
    LocationDescriptor, RequestContext, ShellItemId,
};
use windows::{
    Win32::Storage::FileSystem::{MOVEFILE_COPY_ALLOWED, MoveFileExW},
    core::HSTRING,
};

const HISTORY_LIMIT: usize = 64;

#[derive(Default)]
pub(crate) struct FileHistory {
    undo: Vec<Vec<Change>>,
    redo: Vec<Vec<Change>>,
}

pub(crate) struct Change {
    path: PathBuf,
    identity: Vec<u8>,
    applied: bool,
    kind: ChangeKind,
}

enum ChangeKind {
    Move(PathBuf),
    Create(Option<PathBuf>),
    Delete(Option<PathBuf>),
}

impl FileHistory {
    pub(crate) fn record(&mut self, changes: Vec<Change>) {
        self.redo.clear();
        if changes.is_empty() {
            self.undo.clear();
            return;
        }
        if self.undo.len() == HISTORY_LIMIT {
            self.undo.remove(0);
        }
        self.undo.push(changes);
    }

    pub(crate) fn replay(
        &mut self,
        context: &RequestContext,
        redo: bool,
    ) -> Result<bool, ExplorerError> {
        let (source, destination) = if redo {
            (&mut self.redo, &mut self.undo)
        } else {
            (&mut self.undo, &mut self.redo)
        };
        let Some(changes) = source.last_mut() else {
            return Ok(false);
        };
        if redo {
            for change in changes {
                change.replay(context, true)?;
            }
        } else {
            for change in changes.iter_mut().rev() {
                change.replay(context, false)?;
            }
        }
        destination.extend(source.pop());
        Ok(true)
    }
}

impl Change {
    pub(crate) fn created(path: PathBuf) -> Option<Self> {
        let identity = identity(&path)?;
        Some(Self {
            path,
            identity,
            applied: true,
            kind: ChangeKind::Create(None),
        })
    }

    pub(crate) fn moved(source: PathBuf, destination: PathBuf) -> Option<Self> {
        if source.as_os_str() == destination.as_os_str() {
            return None;
        }
        let identity = identity(&destination)?;
        Some(Self {
            path: source,
            identity,
            applied: true,
            kind: ChangeKind::Move(destination),
        })
    }

    pub(crate) fn deleted(path: PathBuf, recycled: PathBuf) -> Option<Self> {
        if !recycled
            .components()
            .any(|part| part.as_os_str().eq_ignore_ascii_case("$Recycle.Bin"))
        {
            return None;
        }
        let identity = identity(&recycled)?;
        Some(Self {
            path,
            identity,
            applied: true,
            kind: ChangeKind::Delete(Some(recycled)),
        })
    }

    fn replay(&mut self, context: &RequestContext, redo: bool) -> Result<(), ExplorerError> {
        if self.applied == redo {
            return Ok(());
        }
        let path = self.path.as_path();
        match &mut self.kind {
            ChangeKind::Move(destination) => {
                let (from, to) = if redo {
                    (path, destination.as_path())
                } else {
                    (destination.as_path(), path)
                };
                check_identity(from, &self.identity)?;
                let from = HSTRING::from(from.as_os_str());
                let target = HSTRING::from(to.as_os_str());
                // SAFETY: both strings are live NUL-terminated paths. These flags forbid replacement.
                unsafe { MoveFileExW(&from, &target, MOVEFILE_COPY_ALLOWED) }
                    .map_err(|error| history_error(error.to_string()))?;
                self.identity =
                    identity(to).ok_or_else(|| history_error("cannot identify renamed item"))?;
            }
            ChangeKind::Create(recycled) | ChangeKind::Delete(recycled) => {
                if let Some(recycled_path) = recycled.as_ref() {
                    check_identity(recycled_path, &self.identity)?;
                    if !std::fs::symlink_metadata(path)
                        .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
                    {
                        return Err(history_error("original location is occupied"));
                    }
                    crate::context_menu::restore_recycled_file(recycled_path)?;
                    check_identity(path, &self.identity)?;
                    *recycled = None;
                } else {
                    check_identity(path, &self.identity)?;
                    *recycled = Some(recycle(context, path, &self.identity)?);
                }
            }
        }
        self.applied = redo;
        Ok(())
    }
}

fn recycle(
    context: &RequestContext,
    path: &Path,
    identity: &[u8],
) -> Result<PathBuf, ExplorerError> {
    let id = ShellItemId::from_provider_bytes(identity.to_vec())
        .ok_or_else(|| history_error("invalid file identity"))?;
    let request = FileOperationRequest {
        kind: FileOperationKind::RecycleDelete {
            items: vec![ItemDescriptor {
                id,
                location: LocationDescriptor::file_system(path),
            }],
        },
        flags: FileOperationFlags::default(),
    };
    let (events, _receiver) = sync_channel(8);
    let mut changes = Vec::new();
    crate::file_operation::execute_recorded(context, &request, &events, &mut changes)?;
    if let Some(Change {
        kind: ChangeKind::Delete(Some(recycled)),
        ..
    }) = changes.pop()
    {
        return Ok(recycled);
    }
    Err(history_error("Windows did not return the recycled item"))
}

fn identity(path: &Path) -> Option<Vec<u8>> {
    let metadata = std::fs::symlink_metadata(path).ok()?;
    use std::os::windows::fs::MetadataExt as _;
    use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return None;
    }
    crate::navigation::filesystem_identity(path, metadata.is_dir()).ok()
}

fn check_identity(path: &Path, expected: &[u8]) -> Result<(), ExplorerError> {
    if identity(path).as_deref() == Some(expected) {
        Ok(())
    } else {
        Err(history_error(
            "recorded file is missing or has been replaced",
        ))
    }
}

fn history_error(detail: impl Into<String>) -> ExplorerError {
    ExplorerError::new(
        ExplorerErrorKind::Availability,
        "replay file operation",
        true,
        "無法復原或重做這項檔案操作。",
        detail,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_folder_move_round_trips_and_refuses_an_occupied_destination() {
        let _apartment = crate::sta::ApartmentGuard::initialize().expect("STA");
        let fixture = tempfile::tempdir().expect("fixture");
        let source = fixture.path().join("source");
        let destination = fixture.path().join("destination");
        let moved = destination.join("source");
        std::fs::create_dir(&source).expect("source");
        std::fs::create_dir(&destination).expect("destination");
        std::fs::write(source.join("fixture.txt"), b"fixture").expect("file");
        let request = crate::drag_drop::external_drop_request(
            &[LocationDescriptor::file_system(&source)],
            LocationDescriptor::file_system(&destination),
            explorer_model::DragEffect::Move,
            explorer_model::ConflictDecision::Prompt,
        )
        .expect("move request");
        let context = RequestContext::new(
            explorer_model::TabId::new(),
            explorer_model::Generation::new(1),
        );
        let (events, _receiver) = sync_channel(8);
        let mut changes = Vec::new();
        crate::file_operation::execute_recorded(&context, &request, &events, &mut changes)
            .expect("move");
        assert_eq!(changes.len(), 1);
        let mut history = FileHistory::default();
        history.record(changes);
        std::fs::create_dir(&source).expect("occupied destination");
        assert!(history.replay(&context, false).is_err());
        assert!(moved.join("fixture.txt").exists());
        std::fs::remove_dir(&source).expect("remove empty fixture directory");
        assert!(history.replay(&context, false).expect("undo"));
        assert!(source.join("fixture.txt").exists());
        assert!(history.replay(&context, true).expect("redo"));
        assert!(moved.join("fixture.txt").exists());
    }

    #[test]
    #[ignore = "recycles and restores a fixture-only Windows file"]
    fn created_file_round_trips_through_recycle_bin() {
        let _apartment = crate::sta::ApartmentGuard::initialize().expect("STA");
        let fixture = tempfile::tempdir().expect("fixture");
        let path = fixture.path().join("owned-history-fixture.txt");
        std::fs::write(&path, b"fixture").expect("file");
        let context = RequestContext::new(
            explorer_model::TabId::new(),
            explorer_model::Generation::new(1),
        );
        let mut history = FileHistory::default();
        history.record(vec![
            Change::created(path.clone()).expect("fixture identity"),
        ]);
        assert!(history.replay(&context, false).expect("undo"));
        assert!(!path.exists());
        assert!(history.replay(&context, true).expect("redo"));
        assert_eq!(std::fs::read(&path).expect("restored file"), b"fixture");
    }

    #[test]
    #[ignore = "recycles and restores fixture-only Windows files"]
    fn history_records_native_create_rename_copy_shortcut_and_delete() {
        let _apartment = crate::sta::ApartmentGuard::initialize().expect("STA");
        let fixture = tempfile::tempdir().expect("fixture");
        let parent = LocationDescriptor::file_system(fixture.path());
        let original = fixture.path().join("original.txt");
        let renamed = fixture.path().join("renamed.txt");
        let destination = fixture.path().join("destination");
        std::fs::create_dir(&destination).expect("destination");
        let folder = LocationDescriptor::file_system(&destination);
        let copied = destination.join("renamed.txt");
        let context = RequestContext::new(
            explorer_model::TabId::new(),
            explorer_model::Generation::new(1),
        );
        let item = |path: &Path| ItemDescriptor {
            id: ShellItemId::from_provider_bytes(b"owned-file-fixture".to_vec())
                .expect("fixture id"),
            location: LocationDescriptor::file_system(path),
        };
        let operations = [
            FileOperationKind::CreateItem {
                parent,
                name: "original.txt".to_owned(),
                recipe: explorer_model::ShellNewItemRecipe::Data(b"test file".to_vec()),
            },
            FileOperationKind::Rename {
                item: item(&original),
                new_name: "renamed.txt".to_owned(),
            },
            FileOperationKind::Copy {
                items: vec![item(&renamed)],
                destination: folder.clone(),
            },
            FileOperationKind::CreateShortcut {
                items: vec![item(&renamed)],
                destination: Some(folder),
            },
            FileOperationKind::RecycleDelete {
                items: vec![item(&copied)],
            },
        ];
        let (events, _receiver) = sync_channel(32);
        let mut history = FileHistory::default();
        for kind in operations {
            let operation = FileOperationRequest {
                kind,
                flags: FileOperationFlags::default(),
            };
            let mut changes = Vec::new();
            let result = crate::file_operation::execute_recorded(
                &context,
                &operation,
                &events,
                &mut changes,
            )
            .expect("fixture operation");
            assert_eq!(result, explorer_model::OperationTerminal::Finished);
            assert_eq!(changes.len(), 1, "missing history for {:?}", operation.kind);
            history.record(changes);
        }
        assert!(!copied.exists());
        for _ in 0..5 {
            assert!(
                history
                    .replay(&context, false)
                    .expect("undo native operation")
            );
        }
        assert!(!original.exists());
        assert!(!renamed.exists());
        assert_eq!(
            std::fs::read_dir(&destination)
                .expect("destination")
                .count(),
            0
        );
        for _ in 0..5 {
            assert!(
                history
                    .replay(&context, true)
                    .expect("redo native operation")
            );
        }
        assert_eq!(std::fs::read(&renamed).expect("renamed file"), b"test file");
        assert!(!copied.exists());
        assert_eq!(
            std::fs::read_dir(&destination)
                .expect("destination")
                .count(),
            1
        );
        assert!(
            history
                .replay(&context, false)
                .expect("restore fixture for cleanup")
        );
    }
}
