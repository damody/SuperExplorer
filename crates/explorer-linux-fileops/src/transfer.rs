//! `DataTransfer` semantics for Linux: clipboard copy/cut/paste, external drops, outbound drags
//! and launching an executable with dropped files.
//!
//! The system clipboard and drag source belong to the GPUI window on the UI thread, so the shell
//! service reaches them through [`DesktopTransfer`], which the app implements. Everything else —
//! encoding, cut bookkeeping, mapping drops to file operations — lives here and is tested with an
//! in-memory desktop.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
};

use explorer_common::{ExplorerError, ExplorerErrorKind};
use explorer_model::{
    ClipboardMode, ClipboardState, ConflictDecision, DragEffect, FileOperationFlags,
    FileOperationKind, FileOperationRequest, ItemDescriptor, LocationDescriptor, OperationTerminal,
    RequestId, ShellItemId, TransferEffects,
};

use crate::clipboard::{
    ClipboardFiles, MIME_GNOME_COPIED_FILES, MIME_TEXT_PLAIN_UTF8, OFFERED_TARGETS,
};

/// Desktop services owned by the UI thread (implemented with GPUI by the app).
pub trait DesktopTransfer: Send + Sync {
    /// Takes clipboard ownership with one payload per MIME type.
    fn write_clipboard(&self, formats: Vec<(String, Vec<u8>)>) -> bool;
    /// Reads one MIME type from the clipboard.
    fn read_clipboard(&self, mime_type: &str) -> Option<Vec<u8>>;
    /// MIME types currently on the clipboard.
    fn clipboard_types(&self) -> Vec<String>;
    /// Starts an outbound file drag for the pointer button that is held right now.
    fn start_drag(&self, paths: Vec<(PathBuf, bool)>) -> bool;
    /// Counter that changes whenever the clipboard contents change (0 when unknown).
    fn sequence(&self) -> u32 {
        0
    }
}

/// Resolves a dropped or pasted path to the provider identity the service uses for listings.
pub type ItemResolver = dyn Fn(&Path) -> Option<ItemDescriptor> + Send + Sync;

/// Clipboard and drag state of one shell service.
pub struct DataTransfer {
    desktop: Arc<dyn DesktopTransfer>,
    resolve: Arc<ItemResolver>,
    generation: u64,
    owned: Option<Owned>,
    pending_cut_pastes: HashMap<RequestId, Vec<u8>>,
}

struct Owned {
    mode: ClipboardMode,
    items: Vec<ItemDescriptor>,
    signature: Vec<u8>,
}

impl DataTransfer {
    pub fn new(desktop: Arc<dyn DesktopTransfer>, resolve: Arc<ItemResolver>) -> Self {
        Self {
            desktop,
            resolve,
            generation: 0,
            owned: None,
            pending_cut_pastes: HashMap::new(),
        }
    }

    /// `DataTransferRequest::Copy` / `Cut`.
    ///
    /// # Errors
    ///
    /// Fails when an item is not a local path or the desktop refuses clipboard ownership.
    pub fn copy_or_cut(
        &mut self,
        items: Vec<ItemDescriptor>,
        mode: ClipboardMode,
    ) -> Result<ClipboardState, ExplorerError> {
        let paths = items
            .iter()
            .map(|item| item.location.path().map(Path::to_path_buf))
            .collect::<Option<Vec<_>>>()
            .filter(|paths| !paths.is_empty())
            .ok_or_else(|| {
                transfer_error(
                    ExplorerErrorKind::Input,
                    "copy to clipboard",
                    "只有本機檔案可以放到剪貼簿。",
                    "clipboard item without a filesystem path",
                )
            })?;
        let files = ClipboardFiles { mode, paths };
        let formats = encode_all(&files);
        let signature = files.encode(MIME_GNOME_COPIED_FILES).unwrap_or_default();
        if !self.desktop.write_clipboard(formats) {
            return Err(transfer_error(
                ExplorerErrorKind::Availability,
                "copy to clipboard",
                "無法寫入剪貼簿，請先點一下視窗再試一次。",
                "desktop refused clipboard ownership",
            ));
        }
        self.generation += 1;
        self.owned = Some(Owned {
            mode,
            items,
            signature,
        });
        Ok(self.state())
    }

    /// Current clipboard state; external contents are probed through the desktop.
    pub fn poll_state(&mut self) -> ClipboardState {
        if let Some(owned) = &self.owned {
            let still_ours = self
                .desktop
                .read_clipboard(MIME_GNOME_COPIED_FILES)
                .is_some_and(|bytes| bytes == owned.signature);
            if !still_ours {
                self.owned = None;
                self.generation += 1;
            }
        }
        self.state()
    }

    fn state(&self) -> ClipboardState {
        if let Some(owned) = &self.owned {
            return ClipboardState::Owned {
                mode: owned.mode,
                items: owned.items.clone(),
                effects: effects_for(owned.mode),
                generation: self.generation,
            };
        }
        let types = self.desktop.clipboard_types();
        let has_files = types
            .iter()
            .any(|mime| mime == MIME_GNOME_COPIED_FILES || mime == crate::clipboard::MIME_URI_LIST);
        if has_files {
            ClipboardState::External {
                effects: TransferEffects {
                    copy: true,
                    move_item: true,
                    link: false,
                },
                item_count: None,
                generation: self.generation,
            }
        } else {
            ClipboardState::None {
                generation: self.generation,
            }
        }
    }

    /// `DataTransferRequest::Paste`: turns the clipboard into a Copy or Move request.
    ///
    /// # Errors
    ///
    /// Returns an `Availability` error when the clipboard holds no local files.
    pub fn paste_request(
        &mut self,
        request_id: RequestId,
        destination: LocationDescriptor,
        conflict: ConflictDecision,
    ) -> Result<FileOperationRequest, ExplorerError> {
        let desktop = Arc::clone(&self.desktop);
        let files =
            ClipboardFiles::decode(|mime| desktop.read_clipboard(mime)).ok_or_else(|| {
                transfer_error(
                    ExplorerErrorKind::Availability,
                    "paste from clipboard",
                    "剪貼簿裡沒有可貼上的檔案。",
                    "no file list target on the clipboard",
                )
            })?;
        let items = self.resolve_items(&files.paths)?;
        if files.mode == ClipboardMode::Cut
            && let Some(signature) = desktop.read_clipboard(MIME_GNOME_COPIED_FILES)
        {
            self.pending_cut_pastes.insert(request_id, signature);
        }
        let conflict = paste_conflict(files.mode, conflict, &items, &destination);
        let kind = match files.mode {
            ClipboardMode::Copy => FileOperationKind::Copy { items, destination },
            ClipboardMode::Cut => FileOperationKind::Move { items, destination },
        };
        Ok(FileOperationRequest {
            kind,
            flags: FileOperationFlags {
                conflict,
                ..FileOperationFlags::default()
            },
        })
    }

    /// After a cut-paste finishes, clears the clipboard (as Nautilus does) when it still holds
    /// the same cut list, so the moved files cannot be pasted again.
    pub fn complete_paste(
        &mut self,
        request_id: RequestId,
        outcome: &OperationTerminal,
    ) -> Option<ClipboardState> {
        let signature = self.pending_cut_pastes.remove(&request_id)?;
        if matches!(outcome, OperationTerminal::Finished)
            && self
                .desktop
                .read_clipboard(MIME_GNOME_COPIED_FILES)
                .as_deref()
                == Some(signature.as_slice())
        {
            self.desktop
                .write_clipboard(vec![(MIME_TEXT_PLAIN_UTF8.to_owned(), Vec::new())]);
            self.owned = None;
            self.generation += 1;
        }
        Some(self.state())
    }

    pub fn abandon_paste(&mut self, request_id: RequestId) {
        self.pending_cut_pastes.remove(&request_id);
    }

    /// `DataTransferRequest::DropExternal`: files dropped onto a folder.
    ///
    /// # Errors
    ///
    /// Fails for non-local sources and for `None`/`Link` effects.
    pub fn drop_request(
        &self,
        sources: &[LocationDescriptor],
        destination: LocationDescriptor,
        effect: DragEffect,
        conflict: ConflictDecision,
    ) -> Result<FileOperationRequest, ExplorerError> {
        let paths = sources
            .iter()
            .map(|source| source.path().map(Path::to_path_buf))
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| {
                transfer_error(
                    ExplorerErrorKind::Input,
                    "resolve external drop",
                    "拖曳來源不是可用的檔案系統項目",
                    "non-filesystem source",
                )
            })?;
        let items = self.resolve_items(&paths)?;
        let kind = match effect {
            DragEffect::Copy => FileOperationKind::Copy { items, destination },
            DragEffect::Move => FileOperationKind::Move { items, destination },
            DragEffect::None | DragEffect::Link => {
                return Err(transfer_error(
                    ExplorerErrorKind::Input,
                    "resolve external drop",
                    "此拖放效果尚未支援",
                    "none/link cannot create copy or move operation",
                ));
            }
        };
        Ok(FileOperationRequest {
            kind,
            flags: FileOperationFlags {
                conflict,
                ..FileOperationFlags::default()
            },
        })
    }

    /// `DataTransferRequest::BeginDrag`: hands the selection to the desktop drag source.
    ///
    /// # Errors
    ///
    /// Fails when no item is local or the desktop cannot start a drag (button already released).
    pub fn begin_drag(&self, items: &[ItemDescriptor]) -> Result<OperationTerminal, ExplorerError> {
        let paths: Vec<(PathBuf, bool)> = items
            .iter()
            .filter_map(|item| item.location.path())
            .map(|path| (path.to_path_buf(), path.is_dir()))
            .collect();
        if paths.is_empty() {
            return Err(transfer_error(
                ExplorerErrorKind::Input,
                "begin drag",
                "只有本機檔案可以拖曳到其他程式。",
                "drag without filesystem items",
            ));
        }
        if self.desktop.start_drag(paths) {
            Ok(OperationTerminal::Finished)
        } else {
            Err(transfer_error(
                ExplorerErrorKind::Availability,
                "begin drag",
                "無法開始拖曳。",
                "desktop drag source declined",
            ))
        }
    }

    fn resolve_items(&self, paths: &[PathBuf]) -> Result<Vec<ItemDescriptor>, ExplorerError> {
        paths
            .iter()
            .map(|path| {
                (self.resolve)(path).ok_or_else(|| {
                    transfer_error(
                        ExplorerErrorKind::Availability,
                        "resolve transfer source",
                        "找不到要貼上或拖放的項目，可能已被移動或刪除。",
                        format!("unresolvable source: {}", path.display()),
                    )
                    .with_location(path.display().to_string())
                })
            })
            .collect()
    }
}

/// Resolver that identifies an existing path by its bytes (used when the service has none).
pub fn path_item(path: &Path) -> Option<ItemDescriptor> {
    use std::os::unix::ffi::OsStrExt as _;
    std::fs::symlink_metadata(path).ok()?;
    Some(ItemDescriptor {
        id: ShellItemId::from_provider_bytes(path.as_os_str().as_bytes().to_vec())?,
        location: LocationDescriptor::file_system(path),
    })
}

/// `DataTransferRequest::LaunchExecutable`: runs the program with each path as an argument.
///
/// # Errors
///
/// Fails when the program cannot be spawned.
pub fn launch_executable(executable: &Path, paths: &[PathBuf]) -> Result<(), ExplorerError> {
    std::process::Command::new(executable)
        .args(paths)
        .current_dir(executable.parent().unwrap_or_else(|| Path::new("/")))
        .spawn()
        .map(|_| ())
        .map_err(|error| crate::io_error("launch dropped executable", executable, &error))
}

fn encode_all(files: &ClipboardFiles) -> Vec<(String, Vec<u8>)> {
    OFFERED_TARGETS
        .iter()
        .filter_map(|mime| files.encode(mime).map(|bytes| ((*mime).to_owned(), bytes)))
        .collect()
}

const fn effects_for(mode: ClipboardMode) -> TransferEffects {
    match mode {
        ClipboardMode::Copy => TransferEffects::COPY,
        ClipboardMode::Cut => TransferEffects::MOVE,
    }
}

/// Same rules as the Windows adapter: a cut never "keeps both", and copying into the items' own
/// folder makes numbered copies instead of prompting against the sources.
fn paste_conflict(
    mode: ClipboardMode,
    conflict: ConflictDecision,
    items: &[ItemDescriptor],
    destination: &LocationDescriptor,
) -> ConflictDecision {
    if mode == ClipboardMode::Cut && conflict == ConflictDecision::KeepBoth {
        return ConflictDecision::Prompt;
    }
    if mode != ClipboardMode::Copy || conflict != ConflictDecision::Prompt || items.is_empty() {
        return conflict;
    }
    let Some(destination) = destination.path() else {
        return conflict;
    };
    let within_source_folder = items.iter().all(|item| {
        item.location
            .path()
            .and_then(Path::parent)
            .is_some_and(|parent| parent == destination)
    });
    if within_source_folder {
        ConflictDecision::KeepBoth
    } else {
        conflict
    }
}

fn transfer_error(
    kind: ExplorerErrorKind,
    operation: &'static str,
    message: &str,
    detail: impl Into<String>,
) -> ExplorerError {
    ExplorerError::new(kind, operation, true, message, detail)
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    #[derive(Default)]
    struct FakeDesktop {
        clipboard: Mutex<Vec<(String, Vec<u8>)>>,
        drags: Mutex<Vec<Vec<(PathBuf, bool)>>>,
    }

    impl DesktopTransfer for FakeDesktop {
        fn write_clipboard(&self, formats: Vec<(String, Vec<u8>)>) -> bool {
            *self.clipboard.lock().unwrap() = formats;
            true
        }
        fn read_clipboard(&self, mime_type: &str) -> Option<Vec<u8>> {
            self.clipboard
                .lock()
                .unwrap()
                .iter()
                .find(|(mime, _)| mime == mime_type)
                .map(|(_, bytes)| bytes.clone())
        }
        fn clipboard_types(&self) -> Vec<String> {
            self.clipboard
                .lock()
                .unwrap()
                .iter()
                .map(|(mime, _)| mime.clone())
                .collect()
        }
        fn start_drag(&self, paths: Vec<(PathBuf, bool)>) -> bool {
            self.drags.lock().unwrap().push(paths);
            true
        }
    }

    fn setup() -> (
        tempfile::TempDir,
        Arc<FakeDesktop>,
        DataTransfer,
        Vec<ItemDescriptor>,
    ) {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("a b.txt");
        std::fs::write(&file, b"1").unwrap();
        let desktop = Arc::new(FakeDesktop::default());
        let transfer = DataTransfer::new(desktop.clone(), Arc::new(path_item));
        let items = vec![path_item(&file).unwrap()];
        (temp, desktop, transfer, items)
    }

    #[test]
    fn copy_publishes_every_target_and_reports_owned_state() {
        let (_temp, desktop, mut transfer, items) = setup();
        let state = transfer
            .copy_or_cut(items.clone(), ClipboardMode::Copy)
            .unwrap();
        assert!(matches!(
            state,
            ClipboardState::Owned {
                mode: ClipboardMode::Copy,
                ..
            }
        ));
        assert_eq!(desktop.clipboard_types(), OFFERED_TARGETS);
        let gnome = desktop.read_clipboard(MIME_GNOME_COPIED_FILES).unwrap();
        assert!(
            String::from_utf8(gnome)
                .unwrap()
                .starts_with("copy\nfile:///")
        );

        // Another program takes the clipboard with text only.
        desktop.write_clipboard(vec![(MIME_TEXT_PLAIN_UTF8.to_owned(), b"x".to_vec())]);
        assert!(matches!(transfer.poll_state(), ClipboardState::None { .. }));
    }

    #[test]
    fn cut_paste_moves_and_clears_clipboard_after_success() {
        let (temp, desktop, mut transfer, items) = setup();
        transfer
            .copy_or_cut(items.clone(), ClipboardMode::Cut)
            .unwrap();
        let request_id = RequestId::new();
        let destination = LocationDescriptor::file_system(temp.path().join("d"));
        let request = transfer
            .paste_request(request_id, destination.clone(), ConflictDecision::KeepBoth)
            .unwrap();
        assert_eq!(request.flags.conflict, ConflictDecision::Prompt);
        assert_eq!(request.kind, FileOperationKind::Move { items, destination });
        let state = transfer
            .complete_paste(request_id, &OperationTerminal::Finished)
            .unwrap();
        assert!(matches!(state, ClipboardState::None { .. }));
        assert_eq!(desktop.read_clipboard(MIME_GNOME_COPIED_FILES), None);
    }

    #[test]
    fn external_dolphin_clipboard_pastes_as_move() {
        let (temp, desktop, mut transfer, _) = setup();
        let path = temp.path().join("a b.txt");
        desktop.write_clipboard(vec![
            (
                crate::clipboard::MIME_URI_LIST.to_owned(),
                crate::clipboard::encode_uri_list(std::slice::from_ref(&path)),
            ),
            (
                crate::clipboard::MIME_KDE_CUT_SELECTION.to_owned(),
                b"1".to_vec(),
            ),
        ]);
        assert!(matches!(
            transfer.poll_state(),
            ClipboardState::External { .. }
        ));
        let request = transfer
            .paste_request(
                RequestId::new(),
                LocationDescriptor::file_system(temp.path().join("d")),
                ConflictDecision::Prompt,
            )
            .unwrap();
        assert!(matches!(request.kind, FileOperationKind::Move { .. }));
    }

    #[test]
    fn copy_paste_into_source_folder_keeps_both() {
        let (temp, _desktop, mut transfer, items) = setup();
        transfer.copy_or_cut(items, ClipboardMode::Copy).unwrap();
        let request = transfer
            .paste_request(
                RequestId::new(),
                LocationDescriptor::file_system(temp.path()),
                ConflictDecision::Prompt,
            )
            .unwrap();
        assert_eq!(request.flags.conflict, ConflictDecision::KeepBoth);
    }

    #[test]
    fn paste_without_files_and_missing_sources_fail() {
        let (temp, desktop, mut transfer, _) = setup();
        let destination = LocationDescriptor::file_system(temp.path());
        let error = transfer
            .paste_request(
                RequestId::new(),
                destination.clone(),
                ConflictDecision::Prompt,
            )
            .unwrap_err();
        assert_eq!(error.kind, ExplorerErrorKind::Availability);
        desktop.write_clipboard(vec![(
            MIME_GNOME_COPIED_FILES.to_owned(),
            b"copy\nfile:///nonexistent/zzz".to_vec(),
        )]);
        assert!(
            transfer
                .paste_request(RequestId::new(), destination, ConflictDecision::Prompt)
                .is_err()
        );
    }

    #[test]
    fn drops_map_effects_and_drag_reaches_desktop() {
        let (temp, desktop, transfer, items) = setup();
        let sources = vec![items[0].location.clone()];
        let destination = LocationDescriptor::file_system(temp.path().join("d"));
        let request = transfer
            .drop_request(
                &sources,
                destination.clone(),
                DragEffect::Move,
                ConflictDecision::Skip,
            )
            .unwrap();
        assert!(matches!(request.kind, FileOperationKind::Move { .. }));
        assert_eq!(request.flags.conflict, ConflictDecision::Skip);
        assert!(
            transfer
                .drop_request(
                    &sources,
                    destination,
                    DragEffect::Link,
                    ConflictDecision::Skip
                )
                .is_err()
        );
        assert_eq!(
            transfer.begin_drag(&items).unwrap(),
            OperationTerminal::Finished
        );
        assert_eq!(
            desktop.drags.lock().unwrap()[0][0].0,
            temp.path().join("a b.txt")
        );
    }
}
