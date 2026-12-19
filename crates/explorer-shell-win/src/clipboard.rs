//! Shell-compatible OLE clipboard adapter owned entirely by the Shell STA.
#![allow(
    unsafe_code,
    reason = "Shell IDataObject, PIDL, HGLOBAL, and STGMEDIUM ownership require audited FFI"
)]

use std::{collections::HashMap, time::Duration};

use explorer_common::{ExplorerError, ExplorerErrorKind, RequestId};
use explorer_model::{
    ClipboardMode, ClipboardState, ConflictDecision, FileOperationFlags, FileOperationKind,
    FileOperationRequest, ItemDescriptor, OperationItemResult, OperationTerminal, TransferEffects,
};
use windows::Win32::{
    Foundation::{HGLOBAL, S_OK},
    System::{
        Com::{
            CoTaskMemFree, DATADIR_GET, DVASPECT_CONTENT, FORMATETC, IDataObject, STGMEDIUM,
            TYMED_HGLOBAL,
        },
        DataExchange::{
            CloseClipboard, CountClipboardFormats, EmptyClipboard, GetClipboardData,
            GetClipboardFormatNameW, GetClipboardSequenceNumber, IsClipboardFormatAvailable,
            OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
        },
        Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock},
        Ole::{
            CF_DIB, CF_HDROP, DROPEFFECT_COPY, DROPEFFECT_MOVE, OleFlushClipboard, OleGetClipboard,
            OleInitialize, OleSetClipboard, OleUninitialize, ReleaseStgMedium,
        },
    },
    UI::Shell::{
        BHID_DataObject, CFSTR_PASTESUCCEEDED, CFSTR_PERFORMEDDROPEFFECT,
        CFSTR_PREFERREDDROPEFFECT, DragQueryFileW, HDROP, ILFindLastID, SHCreateDataObject,
        SHCreateShellItemArrayFromIDLists,
    },
};

/// Returns the process-global Windows clipboard sequence without opening the clipboard.
#[must_use]
pub fn native_clipboard_sequence() -> u32 {
    // SAFETY: this observation is lock-free and retains no clipboard handles.
    unsafe { GetClipboardSequenceNumber() }
}

/// Reads only native file-drop clipboard data on a short-lived OLE STA. Text, HTML, and image
/// formats are ignored and never cleared, so file Paste cannot consume ordinary clipboard data.
pub fn read_native_file_clipboard()
-> Result<Option<(Vec<ItemDescriptor>, ClipboardMode)>, ExplorerError> {
    read_native_file_clipboard_with_token().map(|value| value.map(|(items, mode, _)| (items, mode)))
}

/// Reads a native file clipboard together with SuperExplorer's optional ownership token. The
/// token is advisory: standard external CF_HDROP providers do not need to publish it.
pub fn read_native_file_clipboard_with_token()
-> Result<Option<(Vec<ItemDescriptor>, ClipboardMode, Option<[u8; 32]>)>, ExplorerError> {
    // SAFETY: this function is called from a fresh worker thread and balances OLE initialization.
    unsafe { OleInitialize(None) }
        .map_err(|error| native_clipboard_error("initialize OLE clipboard worker", &error))?;
    let result = (|| {
        // SAFETY: format inspection does not acquire or mutate clipboard ownership.
        if unsafe { IsClipboardFormatAvailable(u32::from(CF_HDROP.0)) }.is_err() {
            return Ok(None);
        }
        let data = get_clipboard_with_retry("read native file clipboard", Duration::from_secs(2))?;
        let mode = preferred_mode(&data).unwrap_or(ClipboardMode::Copy);
        let token = read_binary_clipboard_format(
            &data,
            windows::core::w!("SuperExplorer.RemoteClipboardToken.v1"),
        )?;
        read_hdrop_items(&data).map(|items| Some((items, mode, token)))
    })();
    // SAFETY: balances the successful OleInitialize on this worker thread.
    unsafe { OleUninitialize() };
    result
}

fn read_binary_clipboard_format(
    data: &IDataObject,
    name: windows::core::PCWSTR,
) -> Result<Option<[u8; 32]>, ExplorerError> {
    // SAFETY: name is a live NUL-terminated registered clipboard format name.
    let format_id = unsafe { RegisterClipboardFormatW(name) };
    let Ok(cf_format) = u16::try_from(format_id) else {
        return Ok(None);
    };
    let format = FORMATETC {
        cfFormat: cf_format,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0.unsigned_abs(),
    };
    // A missing private format is the normal path for File Explorer and other applications.
    if unsafe { data.QueryGetData(&raw const format) }.is_err() {
        return Ok(None);
    }
    let Ok(mut medium) = Medium::get(data, &format) else {
        return Ok(None);
    };
    let memory = unsafe { medium.value.u.hGlobal };
    // SAFETY: the private format contract uses a movable HGLOBAL.
    if unsafe { GlobalSize(memory) } < 32 {
        medium.release();
        return Ok(None);
    }
    // SAFETY: GlobalSize proved at least 32 readable bytes and the medium remains live.
    let pointer = unsafe { GlobalLock(memory) }.cast::<u8>();
    if pointer.is_null() {
        medium.release();
        return Ok(None);
    }
    let mut token = [0_u8; 32];
    unsafe { std::ptr::copy_nonoverlapping(pointer, token.as_mut_ptr(), token.len()) };
    let _ = unsafe { GlobalUnlock(memory) };
    medium.release();
    Ok(Some(token))
}

/// Publishes local filesystem items as a standard Shell file clipboard object. Only file-drop
/// formats are authored; text and image clipboard payloads are never interpreted or merged.
pub fn publish_native_file_clipboard(
    items: Vec<ItemDescriptor>,
    mode: ClipboardMode,
) -> Result<(), ExplorerError> {
    publish_native_file_clipboard_with_token(items, mode, None)
}

pub fn publish_native_file_clipboard_with_token(
    items: Vec<ItemDescriptor>,
    mode: ClipboardMode,
    token: Option<[u8; 32]>,
) -> Result<(), ExplorerError> {
    use std::os::windows::ffi::OsStrExt as _;
    use windows::{
        Win32::{
            Foundation::HANDLE,
            UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_POPUP},
        },
        core::w,
    };
    if items.is_empty() {
        return Err(clipboard_error(
            ExplorerErrorKind::Input,
            "publish file clipboard",
            "請先選取至少一個項目。",
            "empty file selection",
        ));
    }
    // Eager CF_HDROP payload: DROPFILES header followed by a double-NUL-terminated
    // UTF-16 path list. No delayed COM object or private format enumeration is
    // left behind when this short-lived worker exits.
    let mut dropfiles = Vec::from(20_u32.to_le_bytes());
    dropfiles.extend_from_slice(&[0; 12]);
    dropfiles.extend_from_slice(&1_i32.to_le_bytes());
    for item in items {
        let path = item.location.path().ok_or_else(|| {
            clipboard_error(
                ExplorerErrorKind::Input,
                "publish file clipboard",
                "剪貼簿來源不是本機檔案。",
                "staged clipboard item has no filesystem path",
            )
        })?;
        for unit in path.as_os_str().encode_wide().chain(Some(0)) {
            dropfiles.extend_from_slice(&unit.to_le_bytes());
        }
    }
    dropfiles.extend_from_slice(&0_u16.to_le_bytes());
    let effect = if mode == ClipboardMode::Copy {
        DROPEFFECT_COPY.0
    } else {
        DROPEFFECT_MOVE.0
    };
    let mut formats = vec![(u32::from(CF_HDROP.0), ClipboardMemory::new(&dropfiles)?)];
    let effect_format = unsafe { RegisterClipboardFormatW(CFSTR_PREFERREDDROPEFFECT) };
    if effect_format == 0 {
        return Err(native_clipboard_error(
            "register clipboard effect",
            &windows::core::Error::from_win32(),
        ));
    }
    formats.push((effect_format, ClipboardMemory::new(&effect.to_le_bytes())?));
    if let Some(token) = token {
        let token_format =
            unsafe { RegisterClipboardFormatW(w!("SuperExplorer.RemoteClipboardToken.v1")) };
        if token_format == 0 {
            return Err(native_clipboard_error(
                "register clipboard token",
                &windows::core::Error::from_win32(),
            ));
        }
        formats.push((token_format, ClipboardMemory::new(&token)?));
    }
    // A hidden built-in window supplies a real clipboard owner. Every format is
    // rendered eagerly; Windows owns the transferred memory after its destruction.
    let owner = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("STATIC"),
            w!("SuperExplorer Clipboard Publisher"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            None,
            None,
        )
    }
    .map_err(|error| native_clipboard_error("create clipboard owner", &error))?;
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    let opened = loop {
        match unsafe { OpenClipboard(Some(owner)) } {
            Ok(()) => break Ok(()),
            Err(_) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10))
            }
            Err(error) => break Err(native_clipboard_error("open file clipboard", &error)),
        }
    };
    let result = opened.and_then(|()| {
        let result = (|| {
            unsafe { EmptyClipboard() }
                .map_err(|error| native_clipboard_error("replace file clipboard", &error))?;
            for (format, memory) in &mut formats {
                unsafe { SetClipboardData(*format, Some(HANDLE(memory.0.0))) }.map_err(
                    |error| native_clipboard_error("publish file clipboard format", &error),
                )?;
                memory.0 = HGLOBAL::default();
            }
            Ok(())
        })();
        let _ = unsafe { CloseClipboard() };
        result
    });
    let _ = unsafe { DestroyWindow(owner) };
    result
}

struct ClipboardMemory(HGLOBAL);
impl ClipboardMemory {
    fn new(bytes: &[u8]) -> Result<Self, ExplorerError> {
        let memory = Self(
            unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) }
                .map_err(|error| native_clipboard_error("allocate clipboard memory", &error))?,
        );
        let pointer = unsafe { GlobalLock(memory.0) }.cast::<u8>();
        if pointer.is_null() {
            return Err(native_clipboard_error(
                "lock clipboard memory",
                &windows::core::Error::from_win32(),
            ));
        }
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), pointer, bytes.len());
        }
        let _ = unsafe { GlobalUnlock(memory.0) };
        Ok(memory)
    }
}
impl Drop for ClipboardMemory {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            let _ = unsafe { windows::Win32::Foundation::GlobalFree(Some(self.0)) };
        }
    }
}

#[cfg(test)]
fn set_binary_clipboard_format(
    data: &IDataObject,
    name: windows::core::PCWSTR,
    bytes: &[u8],
) -> Result<(), ExplorerError> {
    // SAFETY: name is a live NUL-terminated clipboard format name.
    let format_id = unsafe { RegisterClipboardFormatW(name) };
    let cf_format = u16::try_from(format_id).map_err(|_| {
        clipboard_error(
            ExplorerErrorKind::Availability,
            "register private clipboard format",
            "無法註冊 SuperExplorer 檔案剪貼簿格式。",
            "registered clipboard format exceeded u16",
        )
    })?;
    // SAFETY: allocation is transferred to the data object after SetData succeeds.
    let memory = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) }
        .map_err(|error| native_clipboard_error("allocate private clipboard token", &error))?;
    // SAFETY: allocation has exactly bytes.len() writable bytes.
    let pointer = unsafe { GlobalLock(memory) }.cast::<u8>();
    if pointer.is_null() {
        return Err(clipboard_error(
            ExplorerErrorKind::Availability,
            "lock private clipboard token",
            "無法準備 SuperExplorer 檔案剪貼簿。",
            "GlobalLock returned null",
        ));
    }
    // SAFETY: source and destination are non-overlapping and valid for bytes.len().
    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), pointer, bytes.len()) };
    let _ = unsafe { GlobalUnlock(memory) };
    let format = FORMATETC {
        cfFormat: cf_format,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0.unsigned_abs(),
    };
    let medium = STGMEDIUM {
        tymed: TYMED_HGLOBAL.0.unsigned_abs(),
        u: windows::Win32::System::Com::STGMEDIUM_0 { hGlobal: memory },
        pUnkForRelease: std::mem::ManuallyDrop::new(None),
    };
    // SAFETY: frelease=true transfers ownership to IDataObject on success.
    unsafe { data.SetData(&raw const format, &raw const medium, true) }
        .map_err(|error| native_clipboard_error("set private clipboard token", &error))
}

#[cfg(test)]
pub(crate) static CLIPBOARD_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct PendingPaste {
    data: IDataObject,
    mode: ClipboardMode,
    clipboard_sequence: u32,
}

const fn background_paste_still_owns_clipboard(expected: u32, current: u32) -> bool {
    expected == current
}

pub(crate) struct ClipboardRuntime {
    owned: Option<IDataObject>,
    /// The owned object is still delay-rendered because its eager flush failed.
    unflushed: bool,
    pending_pastes: HashMap<RequestId, PendingPaste>,
    state: ClipboardState,
    generation: u64,
    sequence: u32,
    /// When the current clipboard content was first observed; names pasted clipboard images.
    changed_at: chrono::DateTime<chrono::Local>,
}

impl ClipboardRuntime {
    pub(crate) fn new() -> Self {
        // SAFETY: reads process-global clipboard sequence state without acquiring ownership.
        let sequence = unsafe { GetClipboardSequenceNumber() }.wrapping_sub(1);
        Self {
            owned: None,
            unflushed: false,
            pending_pastes: HashMap::new(),
            state: ClipboardState::None { generation: 0 },
            generation: 0,
            sequence,
            changed_at: chrono::Local::now(),
        }
    }

    pub(crate) fn changed_at(&self) -> chrono::DateTime<chrono::Local> {
        self.changed_at
    }

    pub(crate) fn state(&self) -> ClipboardState {
        self.state.clone()
    }

    pub(crate) fn copy_or_cut(
        &mut self,
        items: Vec<ItemDescriptor>,
        mode: ClipboardMode,
    ) -> Result<ClipboardState, ExplorerError> {
        if items.is_empty() {
            return Err(clipboard_error(
                ExplorerErrorKind::Input,
                "create Shell clipboard object",
                "請先選取至少一個項目。",
                "clipboard selection was empty",
            ));
        }
        let data = create_shell_data_object(&items)?;
        let effect = match mode {
            ClipboardMode::Copy => DROPEFFECT_COPY.0,
            ClipboardMode::Cut => DROPEFFECT_MOVE.0,
        };
        set_drop_effect(&data, CFSTR_PREFERREDDROPEFFECT, effect)?;
        // SAFETY: this thread initialized OLE; OLE retains its own IDataObject reference.
        set_clipboard_with_retry(&data)?;
        // Render every format now. Delay-rendered formats die with this STA's clipboard window,
        // so a crash or forced exit would otherwise leave only "DataObject"/"Ole Private Data"
        // behind and other apps (or our next process) could no longer paste the files.
        self.unflushed = flush_clipboard_with_retry()
            .inspect_err(|error| {
                tracing::warn!(%error, "failed to flush owned OLE clipboard after copy");
            })
            .is_err();
        self.owned = Some(data);
        self.generation = self.generation.saturating_add(1);
        // SAFETY: sequence is sampled after OleSetClipboard to identify later ownership changes.
        self.sequence = unsafe { GetClipboardSequenceNumber() };
        self.state = ClipboardState::Owned {
            mode,
            items,
            effects: match mode {
                ClipboardMode::Copy => TransferEffects::COPY,
                ClipboardMode::Cut => TransferEffects::MOVE,
            },
            generation: self.generation,
        };
        Ok(self.state())
    }

    pub(crate) fn poll_change(&mut self) -> Option<ClipboardState> {
        // SAFETY: sequence observation is lock-free and does not expose clipboard handles.
        let current = unsafe { GetClipboardSequenceNumber() };
        if current == self.sequence {
            return None;
        }
        self.sequence = current;
        self.changed_at = chrono::Local::now();
        self.owned = None;
        self.generation = self.generation.saturating_add(1);
        if clipboard_holds_only_image() {
            // Screenshots and "Copy image": Paste saves the bitmap as a JPEG, like Explorer.
            self.state = ClipboardState::External {
                effects: TransferEffects::COPY,
                item_count: Some(1),
                generation: self.generation,
            };
            return Some(self.state());
        }
        // SAFETY: format availability does not open or retain the clipboard.
        let has_hdrop = unsafe { IsClipboardFormatAvailable(u32::from(CF_HDROP.0)) }.is_ok();
        if !has_hdrop && virtual_files_available() {
            // Remote/streamed files (RustDesk, RDP, Outlook) have no local paths yet. Their
            // descriptor is not read here: rendering it can round-trip to the remote source.
            self.state = ClipboardState::External {
                effects: TransferEffects::COPY,
                item_count: None,
                generation: self.generation,
            };
            return Some(self.state());
        }
        if !has_hdrop {
            // SAFETY: the count distinguishes a genuinely empty clipboard from unsupported data.
            self.state = if unsafe { CountClipboardFormats() } == 0 {
                ClipboardState::None {
                    generation: self.generation,
                }
            } else if orphaned_ole_clipboard() {
                ClipboardState::Unsupported {
                    error: clipboard_error(
                        ExplorerErrorKind::Availability,
                        ClipboardState::ORPHANED_OPERATION,
                        "複製來源程式已關閉，剪貼簿中的檔案已失效。",
                        "clipboard owner exited without OleFlushClipboard; only OLE stubs remain",
                    ),
                    generation: self.generation,
                }
            } else {
                match shell_droppable_clipboard() {
                    // Formats we do not parse (FileName, URLs, app-specific transfer formats):
                    // a Shell folder's drop target accepts them, so Paste works as in Explorer.
                    Ok(None) => ClipboardState::External {
                        effects: TransferEffects::COPY,
                        item_count: None,
                        generation: self.generation,
                    },
                    Ok(Some(formats)) => ClipboardState::Unsupported {
                        error: clipboard_error(
                            ExplorerErrorKind::Availability,
                            "inspect clipboard formats",
                            "剪貼簿不包含可貼上的檔案。",
                            format!(
                                "clipboard contained formats but no CF_HDROP and the Shell drop \
                                 target declined them: {formats}"
                            ),
                        ),
                        generation: self.generation,
                    },
                    Err(error) => ClipboardState::Unsupported {
                        error,
                        generation: self.generation,
                    },
                }
            };
            return Some(self.state());
        }
        self.state = match external_clipboard_state(self.generation) {
            Ok(state) => state,
            Err(error) => ClipboardState::Unsupported {
                error,
                generation: self.generation,
            },
        };
        Some(self.state())
    }

    pub(crate) fn paste_request(
        &self,
        destination: explorer_model::LocationDescriptor,
        conflict: ConflictDecision,
    ) -> Result<(FileOperationRequest, IDataObject, ClipboardMode), ExplorerError> {
        let (items, data, mode) = if let (ClipboardState::Owned { mode, items, .. }, Some(data)) =
            (&self.state, &self.owned)
        {
            (items.clone(), data.clone(), *mode)
        } else {
            // SAFETY: returned interface is used and released on this OLE-initialized STA.
            let data = get_clipboard_with_retry("get OLE clipboard", Duration::from_secs(2))?;
            let items = read_hdrop_items(&data)?;
            let mode = preferred_mode(&data).unwrap_or(ClipboardMode::Copy);
            (items, data, mode)
        };
        let conflict = paste_conflict_for_request(mode, conflict, &items, &destination);
        let kind = match mode {
            ClipboardMode::Copy => FileOperationKind::Copy { items, destination },
            ClipboardMode::Cut => FileOperationKind::Move { items, destination },
        };
        Ok((
            FileOperationRequest {
                kind,
                flags: FileOperationFlags {
                    conflict,
                    ..FileOperationFlags::default()
                },
            },
            data,
            mode,
        ))
    }

    pub(crate) fn begin_background_paste(
        &mut self,
        request_id: RequestId,
        destination: explorer_model::LocationDescriptor,
        conflict: ConflictDecision,
    ) -> Result<FileOperationRequest, ExplorerError> {
        let (request, data, mode) = self.paste_request(destination, conflict)?;
        // SAFETY: sequence observation is lock-free and lets completion avoid clearing clipboard
        // content that the user copied while this background operation was running.
        let clipboard_sequence = unsafe { GetClipboardSequenceNumber() };
        self.pending_pastes.insert(
            request_id,
            PendingPaste {
                data,
                mode,
                clipboard_sequence,
            },
        );
        Ok(request)
    }

    pub(crate) fn complete_background_paste(
        &mut self,
        request_id: RequestId,
        outcome: &OperationTerminal,
    ) -> Option<ClipboardState> {
        let pending = self.pending_pastes.remove(&request_id)?;
        // SAFETY: sequence observation does not acquire or retain clipboard storage.
        let current_sequence = unsafe { GetClipboardSequenceNumber() };
        if !background_paste_still_owns_clipboard(pending.clipboard_sequence, current_sequence) {
            let _ = self.poll_change();
            return Some(self.state());
        }
        self.complete_paste(&pending.data, pending.mode, outcome);
        Some(self.state())
    }

    pub(crate) fn abandon_background_paste(&mut self, request_id: RequestId) {
        self.pending_pastes.remove(&request_id);
    }

    pub(crate) fn complete_paste(
        &mut self,
        data: &IDataObject,
        mode: ClipboardMode,
        outcome: &OperationTerminal,
    ) {
        let finished = matches!(outcome, OperationTerminal::Finished);
        if finished && mode == ClipboardMode::Cut {
            let _ = set_drop_effect(data, CFSTR_PERFORMEDDROPEFFECT, DROPEFFECT_MOVE.0);
            let _ = set_drop_effect(data, CFSTR_PASTESUCCEEDED, DROPEFFECT_MOVE.0);
            if self.owned.is_some() {
                // SAFETY: clearing after a completed owned move prevents stale cut data from being
                // pasted again; OLE releases the system-held reference.
                let _ = unsafe { OleSetClipboard(None::<&IDataObject>) };
                self.owned = None;
                self.generation = self.generation.saturating_add(1);
                self.state = ClipboardState::None {
                    generation: self.generation,
                };
                // SAFETY: sample the sequence produced by clearing ownership.
                self.sequence = unsafe { GetClipboardSequenceNumber() };
            }
            // Explorer-owned cut data must remain on the clipboard so the source can observe
            // Performed DropEffect / Paste Succeeded and delete the originals itself.
        } else if let (
            ClipboardState::Owned {
                mode: ClipboardMode::Cut,
                items,
                ..
            },
            OperationTerminal::Partial { outcomes },
        ) = (&mut self.state, outcome)
        {
            items.retain(|item| {
                !outcomes.iter().any(|outcome| {
                    outcome.item.as_ref().is_some_and(|done| done.id == item.id)
                        && outcome.result == OperationItemResult::Succeeded
                })
            });
            let remaining = items.clone();
            if !remaining.is_empty() {
                let _ = self.copy_or_cut(remaining, ClipboardMode::Cut);
            }
        }
    }

    pub(crate) fn shutdown(&mut self) {
        // Copy already flushed eagerly; this only covers a copy whose eager flush failed.
        if self.owned.is_some() && self.unflushed {
            // SAFETY: flush asks OLE to render delayed formats before releasing our final ref.
            if let Err(error) = flush_clipboard_with_retry() {
                tracing::warn!(%error, "failed to flush owned OLE clipboard during shutdown");
            }
        }
        self.owned = None;
        self.pending_pastes.clear();
    }
}

fn paste_conflict_for_mode(mode: ClipboardMode, conflict: ConflictDecision) -> ConflictDecision {
    if mode == ClipboardMode::Cut && conflict == ConflictDecision::KeepBoth {
        ConflictDecision::Prompt
    } else {
        conflict
    }
}

fn paste_conflict_for_request(
    mode: ClipboardMode,
    conflict: ConflictDecision,
    items: &[ItemDescriptor],
    destination: &explorer_model::LocationDescriptor,
) -> ConflictDecision {
    let conflict = paste_conflict_for_mode(mode, conflict);
    if mode != ClipboardMode::Copy || conflict != ConflictDecision::Prompt || items.is_empty() {
        return conflict;
    }
    let Some(destination) = destination.path() else {
        return conflict;
    };
    let copies_within_source_folder = items.iter().all(|item| {
        item.location
            .path()
            .and_then(std::path::Path::parent)
            .is_some_and(|parent| {
                parent
                    .to_string_lossy()
                    .eq_ignore_ascii_case(&destination.to_string_lossy())
            })
    });
    if copies_within_source_folder {
        // File Explorer treats Ctrl+C/Ctrl+V in the same folder as "make a copy", not as a
        // replace prompt against the source item itself. KeepBoth also supplies deterministic
        // collision-safe names when the operation is dispatched by our background Shell STA.
        ConflictDecision::KeepBoth
    } else {
        conflict
    }
}

impl Drop for ClipboardRuntime {
    fn drop(&mut self) {
        self.shutdown();
    }
}

pub(crate) fn create_shell_data_object(
    items: &[ItemDescriptor],
) -> Result<IDataObject, ExplorerError> {
    let absolute = items
        .iter()
        .map(|item| crate::navigation::location_absolute_pidl(&item.location))
        .collect::<Result<Vec<_>, _>>()?;
    let pointers = absolute
        .iter()
        .map(crate::navigation::OwnedPidl::as_ptr)
        .collect::<Vec<_>>();
    let common_parent = items
        .first()
        .and_then(|item| item.location.path())
        .and_then(std::path::Path::parent)
        .filter(|parent| {
            items.iter().all(|item| {
                item.location
                    .path()
                    .and_then(std::path::Path::parent)
                    .is_some_and(|candidate| candidate == *parent)
            })
        });
    if let Some(parent) = common_parent {
        let parent = crate::navigation::location_absolute_pidl(
            &explorer_model::LocationDescriptor::file_system(parent),
        )?;
        // SAFETY: every complete child PIDL remains live, so its final relative ID remains live
        // through SHCreateDataObject. The common parent was verified above.
        let relative = absolute
            .iter()
            .map(|child| unsafe { ILFindLastID(child.as_ptr()) }.cast_const())
            .collect::<Vec<_>>();
        // SAFETY: parent and relative children remain live through creation; the returned
        // IDataObject owns the Shell formats expected by Explorer drop targets.
        return unsafe {
            SHCreateDataObject(Some(parent.as_ptr()), Some(&relative), None::<&IDataObject>)
        }
        .map_err(|error| native_clipboard_error("create Shell data object", &error));
    }

    // Mixed-parent and non-filesystem selections retain the general Shell item-array path.
    // SAFETY: every absolute PIDL remains live through creation; the array owns its items.
    let array = unsafe { SHCreateShellItemArrayFromIDLists(&pointers) }
        .map_err(|error| native_clipboard_error("create Shell item array", &error))?;
    let data_object_handler = BHID_DataObject;
    // SAFETY: standard Shell binding yields an owned IDataObject for path/non-path combinations.
    unsafe {
        array.BindToHandler(
            None::<&windows::Win32::System::Com::IBindCtx>,
            &raw const data_object_handler,
        )
    }
    .map_err(|error| native_clipboard_error("bind Shell IDataObject", &error))
}

/// An OLE clipboard whose owner exited without `OleFlushClipboard` loses every delay-rendered
/// format, including `CF_HDROP`, and keeps nothing but OLE's own "DataObject"/"Ole Private Data".
fn orphaned_ole_clipboard() -> bool {
    let stubs = [
        windows::core::w!("DataObject"),
        windows::core::w!("Ole Private Data"),
    ]
    .into_iter()
    // SAFETY: names are live NUL-terminated strings; availability does not open the clipboard.
    .map(|name| unsafe { RegisterClipboardFormatW(name) })
    .filter(|&format| format != 0 && unsafe { IsClipboardFormatAvailable(format) }.is_ok())
    .count();
    // SAFETY: counting formats neither opens nor retains the clipboard.
    stubs > 0 && usize::try_from(unsafe { CountClipboardFormats() }).is_ok_and(|n| n == stubs)
}

/// Shell transfer formats that carry files without local paths. Remote-desktop tools (RustDesk,
/// RDP, AnyDesk, TeamViewer, ...), mail clients, archives, and phones offer files this way; the
/// destination folder's Shell drop target streams them exactly as File Explorer's Paste does.
const SHELL_TRANSFER_FORMATS: [windows::core::PCWSTR; 3] = [
    windows::Win32::UI::Shell::CFSTR_FILEDESCRIPTORW,
    windows::Win32::UI::Shell::CFSTR_FILEDESCRIPTORA,
    windows::Win32::UI::Shell::CFSTR_SHELLIDLIST,
];

/// Files offered through Shell transfer formats instead of local `CF_HDROP` paths.
fn virtual_files_available() -> bool {
    SHELL_TRANSFER_FORMATS.into_iter().any(|name| {
        // SAFETY: names are live NUL-terminated strings; availability does not open the clipboard.
        let format = unsafe { RegisterClipboardFormatW(name) };
        format != 0 && unsafe { IsClipboardFormatAvailable(format) }.is_ok()
    })
}

/// Probes whether a Shell file-system folder would accept the clipboard as a copy. Returns
/// `None` when it would, or the offered format names (for diagnostics) when it would not.
fn shell_droppable_clipboard() -> Result<Option<String>, ExplorerError> {
    let data = get_clipboard_with_retry("inspect OLE clipboard", Duration::from_millis(250))?;
    let probe = explorer_model::LocationDescriptor::file_system(std::env::temp_dir());
    if crate::file_operation::shell_drop_target_accepts_copy(&data, &probe)? {
        return Ok(None);
    }
    Ok(Some(clipboard_format_names(&data)))
}

fn clipboard_format_names(data: &IDataObject) -> String {
    // SAFETY: enumeration only describes formats; no storage medium is rendered.
    let Ok(formats) = (unsafe { data.EnumFormatEtc(DATADIR_GET.0.unsigned_abs()) }) else {
        return "<unenumerable>".to_owned();
    };
    let mut names = Vec::new();
    let mut entry = [FORMATETC::default()];
    // SAFETY: the one-element buffer is live and the enumerator writes at most one entry.
    while unsafe { formats.Next(&mut entry, None) } == S_OK && names.len() < 32 {
        let id = entry[0].cfFormat;
        let mut buffer = [0_u16; 128];
        // SAFETY: buffer is writable for its full length.
        let length = unsafe { GetClipboardFormatNameW(u32::from(id), &mut buffer) };
        names.push(match usize::try_from(length) {
            Ok(length) if length > 0 => String::from_utf16_lossy(&buffer[..length]),
            _ => format!("#{id}"),
        });
        if !entry[0].ptd.is_null() {
            // SAFETY: the enumerator transfers ownership of a non-null target device.
            unsafe { CoTaskMemFree(Some(entry[0].ptd.cast_const().cast())) };
        }
    }
    names.join(", ")
}

/// True when the clipboard carries a bitmap but no files, as after a screenshot or "Copy image".
pub(crate) fn clipboard_holds_only_image() -> bool {
    // SAFETY: availability does not open or retain the clipboard; CF_DIB is synthesized from
    // CF_BITMAP and CF_DIBV5 when an application offers only those.
    unsafe { IsClipboardFormatAvailable(u32::from(CF_HDROP.0)) }.is_err()
        && !virtual_files_available()
        && unsafe { IsClipboardFormatAvailable(u32::from(CF_DIB.0)) }.is_ok()
}

/// Saves the clipboard bitmap into `destination` as `<copied_at>.jpg`, the way File Explorer
/// pastes an image. An existing name gets a ` (2)`, ` (3)`, ... suffix instead of being replaced.
pub(crate) fn paste_clipboard_image(
    destination: &explorer_model::LocationDescriptor,
    copied_at: chrono::DateTime<chrono::Local>,
) -> Result<std::path::PathBuf, ExplorerError> {
    let explorer_model::LocationDescriptor::FileSystem(folder) = destination else {
        return Err(clipboard_error(
            ExplorerErrorKind::Availability,
            "paste clipboard image",
            "圖片只能貼到本機資料夾。",
            "clipboard image paste requires a filesystem destination",
        ));
    };
    let dib = read_clipboard_dib()?;
    let image = decode_dib(&dib)?;
    let stem = copied_at.format("%Y%m%d_%H%M%S").to_string();
    let target = (1..)
        .map(|index| match index {
            1 => folder.join(format!("{stem}.jpg")),
            _ => folder.join(format!("{stem} ({index}).jpg")),
        })
        .find(|path| !path.exists())
        .unwrap_or_else(|| folder.join(format!("{stem}.jpg")));
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&target)
        .map_err(|error| image_paste_error(&target, &error))?;
    let mut writer = std::io::BufWriter::new(file);
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut writer, 95)
        .encode_image(&image)
        .map_err(|error| image_paste_error(&target, &error))?;
    std::io::Write::flush(&mut writer).map_err(|error| image_paste_error(&target, &error))?;
    Ok(target)
}

fn image_paste_error(target: &std::path::Path, error: &dyn std::fmt::Display) -> ExplorerError {
    clipboard_error(
        ExplorerErrorKind::Availability,
        "paste clipboard image",
        "無法將剪貼簿圖片存成檔案。",
        format!("{}: {error}", target.display()),
    )
}

fn read_clipboard_dib() -> Result<Vec<u8>, ExplorerError> {
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    // SAFETY: the clipboard is closed below on every path after a successful open.
    while unsafe { OpenClipboard(None) }.is_err() {
        if std::time::Instant::now() >= deadline {
            return Err(clipboard_error(
                ExplorerErrorKind::Availability,
                "open image clipboard",
                "剪貼簿正被其他程式使用，請稍後再試。",
                "OpenClipboard kept failing while reading CF_DIB",
            ));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let result = (|| {
        // SAFETY: the clipboard is open; the returned HGLOBAL stays owned by the clipboard.
        let handle = unsafe { GetClipboardData(u32::from(CF_DIB.0)) }
            .map_err(|error| native_clipboard_error("read clipboard image", &error))?;
        let memory = HGLOBAL(handle.0);
        // SAFETY: CF_DIB is an HGLOBAL; the lock is released before the clipboard closes.
        let size = unsafe { GlobalSize(memory) };
        let pointer = unsafe { GlobalLock(memory) }.cast::<u8>();
        if pointer.is_null() || size == 0 {
            return Err(clipboard_error(
                ExplorerErrorKind::Availability,
                "read clipboard image",
                "剪貼簿圖片已失效。",
                "CF_DIB handle could not be locked",
            ));
        }
        // SAFETY: GlobalSize bytes are readable while the handle is locked.
        let bytes = unsafe { std::slice::from_raw_parts(pointer, size) }.to_vec();
        let _ = unsafe { GlobalUnlock(memory) };
        Ok(bytes)
    })();
    // SAFETY: balances the successful OpenClipboard above.
    let _ = unsafe { CloseClipboard() };
    result
}

/// Decodes a packed CF_DIB (BITMAPINFOHEADER, optional masks/palette, pixels) into RGB. Alpha is
/// dropped without compositing: screenshots often carry a meaningless zero alpha channel.
fn decode_dib(dib: &[u8]) -> Result<image::DynamicImage, ExplorerError> {
    let invalid = |detail: String| {
        clipboard_error(
            ExplorerErrorKind::Availability,
            "decode clipboard image",
            "剪貼簿圖片格式無法辨識。",
            detail,
        )
    };
    let decoder =
        image::codecs::bmp::BmpDecoder::new_without_file_header(std::io::Cursor::new(dib))
            .map_err(|error| invalid(error.to_string()))?;
    let image =
        image::DynamicImage::from_decoder(decoder).map_err(|error| invalid(error.to_string()))?;
    Ok(image::DynamicImage::ImageRgb8(image.to_rgb8()))
}

/// True when the clipboard has no local paths, so Paste must go through the Shell drop path.
pub(crate) fn clipboard_holds_only_virtual_files() -> bool {
    // SAFETY: availability and counting neither open nor retain the clipboard.
    unsafe { IsClipboardFormatAvailable(u32::from(CF_HDROP.0)) }.is_err()
        && unsafe { CountClipboardFormats() } != 0
}

/// Pastes clipboard data without `CF_HDROP` (virtual files, FileName, app-specific formats) by
/// handing the live clipboard object to the destination folder's Shell drop target, like File
/// Explorer. Runs on a dedicated worker STA because the Shell streams the file contents
/// (possibly from another machine) inside `Drop`.
pub(crate) fn paste_virtual_files(
    destination: &explorer_model::LocationDescriptor,
) -> Result<OperationTerminal, ExplorerError> {
    let data = get_clipboard_with_retry("get OLE clipboard", Duration::from_secs(2))?;
    // The Shell drop target decides which of the offered formats it can consume.
    if !virtual_files_available()
        && !crate::file_operation::shell_drop_target_accepts_copy(&data, destination)?
    {
        return Err(clipboard_error(
            ExplorerErrorKind::Availability,
            "inspect virtual clipboard files",
            "剪貼簿不包含可貼上的檔案。",
            format!(
                "the Shell drop target declined the clipboard formats: {}",
                clipboard_format_names(&data)
            ),
        ));
    }
    crate::file_operation::drop_data_object_as_copy(&data, destination)?;
    Ok(OperationTerminal::Finished)
}

fn external_clipboard_state(generation: u64) -> Result<ClipboardState, ExplorerError> {
    let started = std::time::Instant::now();
    // SAFETY: interface stays on the initialized STA and is dropped before return.
    let data = get_clipboard_with_retry("inspect OLE clipboard", Duration::from_millis(250))?;
    let count = read_hdrop_count(&data)?;
    validate_inspection_duration(started.elapsed())?;
    let mode = preferred_mode(&data).unwrap_or(ClipboardMode::Copy);
    Ok(ClipboardState::External {
        effects: match mode {
            ClipboardMode::Copy => TransferEffects::COPY,
            ClipboardMode::Cut => TransferEffects::MOVE,
        },
        item_count: Some(count),
        generation,
    })
}

fn get_clipboard_with_retry(
    operation: &'static str,
    retry_budget: Duration,
) -> Result<IDataObject, ExplorerError> {
    let deadline = std::time::Instant::now() + retry_budget;
    loop {
        // SAFETY: every returned interface is confined to the caller's initialized STA.
        match unsafe { OleGetClipboard() } {
            Ok(data) => return Ok(data),
            Err(error)
                if error.code().0 == -2_147_221_040 && std::time::Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => return Err(native_clipboard_error(operation, &error)),
        }
    }
}

fn set_clipboard_with_retry(data: &IDataObject) -> Result<(), ExplorerError> {
    let deadline = std::time::Instant::now() + Duration::from_millis(500);
    loop {
        // SAFETY: OLE retains its own reference on success; the caller keeps `data` live.
        match unsafe { OleSetClipboard(data) } {
            Ok(()) => return Ok(()),
            Err(error)
                if error.code().0 == -2_147_221_040 && std::time::Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => return Err(native_clipboard_error("set OLE clipboard", &error)),
        }
    }
}

fn flush_clipboard_with_retry() -> Result<(), ExplorerError> {
    retry_clipboard_flush(|| unsafe { OleFlushClipboard() })
}

fn retry_clipboard_flush(
    mut flush: impl FnMut() -> windows::core::Result<()>,
) -> Result<(), ExplorerError> {
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        // SAFETY: the publisher's OLE STA and IDataObject remain live until
        // Windows has materialized the clipboard formats for other consumers.
        match flush() {
            Ok(()) => return Ok(()),
            Err(error)
                if error.code().0 == -2_147_221_040 && std::time::Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => {
                return Err(native_clipboard_error(
                    "flush published file clipboard",
                    &error,
                ));
            }
        }
    }
}

#[cfg(test)]
fn clear_clipboard_with_retry() -> Result<(), ExplorerError> {
    let deadline = std::time::Instant::now() + Duration::from_millis(500);
    loop {
        // SAFETY: a null data object releases the current OLE clipboard object; this STA remains
        // initialized for the entire retry loop.
        match unsafe { OleSetClipboard(None::<&IDataObject>) } {
            Ok(()) => return Ok(()),
            Err(error)
                if error.code().0 == -2_147_221_040 && std::time::Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => return Err(native_clipboard_error("clear OLE clipboard", &error)),
        }
    }
}

fn validate_inspection_duration(elapsed: Duration) -> Result<(), ExplorerError> {
    if elapsed <= Duration::from_millis(250) {
        return Ok(());
    }
    Err(clipboard_error(
        ExplorerErrorKind::Availability,
        "inspect slow clipboard object",
        "剪貼簿提供者回應過慢，請稍後再試。",
        format!("clipboard IDataObject inspection took {elapsed:?}"),
    ))
}

fn read_hdrop_count(data: &IDataObject) -> Result<usize, ExplorerError> {
    let format = hdrop_format();
    // SAFETY: QueryGetData reads the initialized FORMATETC and retains no pointer.
    let supported = unsafe { data.QueryGetData(&raw const format) };
    if supported.is_err() {
        return Err(clipboard_error(
            ExplorerErrorKind::Availability,
            "inspect clipboard formats",
            "剪貼簿不包含可貼上的檔案。",
            format!("CF_HDROP unavailable: {supported:?}"),
        ));
    }
    let mut medium = Medium::get(data, &format)?;
    // SAFETY: CF_HDROP with TYMED_HGLOBAL guarantees the union contains an HDROP-compatible HGLOBAL.
    let hdrop = HDROP(unsafe { medium.value.u.hGlobal.0 });
    // SAFETY: u32::MAX asks for the file count and no destination buffer is supplied.
    let count = unsafe { DragQueryFileW(hdrop, u32::MAX, None) };
    medium.release();
    usize::try_from(count).map_err(|_| {
        clipboard_error(
            ExplorerErrorKind::Internal,
            "read clipboard item count",
            "剪貼簿項目數量無效。",
            "HDROP count did not fit usize",
        )
    })
}

fn read_hdrop_items(data: &IDataObject) -> Result<Vec<ItemDescriptor>, ExplorerError> {
    let format = hdrop_format();
    let mut medium = Medium::get(data, &format)?;
    // SAFETY: format contract is CF_HDROP/TYMED_HGLOBAL.
    let hdrop = HDROP(unsafe { medium.value.u.hGlobal.0 });
    // SAFETY: count query retains nothing.
    let count = unsafe { DragQueryFileW(hdrop, u32::MAX, None) };
    let mut items = Vec::with_capacity(usize::try_from(count).unwrap_or(0));
    for index in 0..count {
        // SAFETY: null buffer query returns UTF-16 length excluding terminator.
        let length = unsafe { DragQueryFileW(hdrop, index, None) };
        let mut buffer = vec![0_u16; usize::try_from(length).unwrap_or(0).saturating_add(1)];
        // SAFETY: buffer is writable and includes terminator capacity.
        let copied = unsafe { DragQueryFileW(hdrop, index, Some(&mut buffer)) };
        buffer.truncate(usize::try_from(copied).unwrap_or(0));
        let path = std::path::PathBuf::from(String::from_utf16_lossy(&buffer));
        let is_directory = std::fs::metadata(&path)
            .map_err(|error| {
                clipboard_error(
                    ExplorerErrorKind::Availability,
                    "inspect clipboard source",
                    "剪貼簿中的檔案已不存在或無法存取。",
                    error.to_string(),
                )
            })?
            .is_dir();
        let id = explorer_model::ShellItemId::from_provider_bytes(
            crate::navigation::filesystem_identity(&path, is_directory)?,
        )
        .ok_or_else(|| {
            clipboard_error(
                ExplorerErrorKind::Internal,
                "build clipboard item identity",
                "The clipboard item could not be identified.",
                "native filesystem identity was empty",
            )
        })?;
        items.push(ItemDescriptor {
            id,
            location: explorer_model::LocationDescriptor::file_system(path),
        });
    }
    medium.release();
    if items.is_empty() {
        Err(clipboard_error(
            ExplorerErrorKind::Availability,
            "read clipboard files",
            "剪貼簿不包含可貼上的檔案。",
            "CF_HDROP contained zero files",
        ))
    } else {
        Ok(items)
    }
}

fn preferred_mode(data: &IDataObject) -> Option<ClipboardMode> {
    let effect = drop_effect(data, CFSTR_PREFERREDDROPEFFECT)?;
    if effect & DROPEFFECT_MOVE.0 != 0 {
        Some(ClipboardMode::Cut)
    } else {
        Some(ClipboardMode::Copy)
    }
}

pub(crate) fn drop_effect(data: &IDataObject, name: windows::core::PCWSTR) -> Option<u32> {
    // SAFETY: predefined constant is a valid NUL-terminated format name.
    let format_id = unsafe { RegisterClipboardFormatW(name) };
    if format_id == 0 {
        return None;
    }
    let format = FORMATETC {
        cfFormat: u16::try_from(format_id).ok()?,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: u32::try_from(TYMED_HGLOBAL.0).ok()?,
    };
    let mut medium = Medium::get(data, &format).ok()?;
    // SAFETY: preferred-drop-effect is a DWORD in HGLOBAL.
    let pointer = unsafe { GlobalLock(medium.value.u.hGlobal) }.cast::<u32>();
    if pointer.is_null() {
        medium.release();
        return None;
    }
    // SAFETY: format specifies at least one DWORD and pointer remains locked.
    let effect = unsafe { pointer.read_unaligned() };
    // SAFETY: balances successful GlobalLock; a false return may mean the lock count reached zero.
    let _ = unsafe { GlobalUnlock(medium.value.u.hGlobal) };
    medium.release();
    Some(effect)
}

pub(crate) fn set_drop_effect(
    data: &IDataObject,
    name: windows::core::PCWSTR,
    effect: u32,
) -> Result<(), ExplorerError> {
    // SAFETY: constant name is NUL-terminated.
    let format_id = unsafe { RegisterClipboardFormatW(name) };
    let cf_format = u16::try_from(format_id).map_err(|_| {
        clipboard_error(
            ExplorerErrorKind::Availability,
            "register clipboard effect format",
            "無法註冊 Windows 剪貼簿格式。",
            "registered clipboard format exceeded u16",
        )
    })?;
    // SAFETY: movable global allocation is transferred to IDataObject on successful SetData.
    let memory = unsafe { GlobalAlloc(GMEM_MOVEABLE, size_of::<u32>()) }
        .map_err(|error| native_clipboard_error("allocate clipboard effect", &error))?;
    // SAFETY: allocation is at least one DWORD and remains locked during the write.
    let pointer = unsafe { GlobalLock(memory) }.cast::<u32>();
    if pointer.is_null() {
        return Err(clipboard_error(
            ExplorerErrorKind::Availability,
            "lock clipboard effect",
            "無法準備 Windows 剪貼簿效果。",
            "GlobalLock returned null",
        ));
    }
    // SAFETY: pointer references one allocated DWORD.
    unsafe { pointer.write_unaligned(effect) };
    // SAFETY: balances GlobalLock before transferring HGLOBAL ownership.
    let _ = unsafe { GlobalUnlock(memory) };
    let format = FORMATETC {
        cfFormat: cf_format,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0.unsigned_abs(),
    };
    let medium = STGMEDIUM {
        tymed: TYMED_HGLOBAL.0.unsigned_abs(),
        u: windows::Win32::System::Com::STGMEDIUM_0 { hGlobal: memory },
        pUnkForRelease: std::mem::ManuallyDrop::new(None),
    };
    // SAFETY: frelease=true transfers the HGLOBAL to IDataObject on success.
    unsafe { data.SetData(&raw const format, &raw const medium, true) }
        .map_err(|error| native_clipboard_error("set clipboard drop effect", &error))
}

fn hdrop_format() -> FORMATETC {
    FORMATETC {
        cfFormat: CF_HDROP.0,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0.unsigned_abs(),
    }
}

struct Medium {
    value: STGMEDIUM,
    released: bool,
}

impl Medium {
    fn get(data: &IDataObject, format: &FORMATETC) -> Result<Self, ExplorerError> {
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let value = loop {
            // SAFETY: format pointer is live; returned STGMEDIUM ownership is released by this guard.
            match unsafe { data.GetData(format) } {
                Ok(value) => break value,
                Err(error)
                    if error.code().0 == -2_147_221_040 && std::time::Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => {
                    return Err(native_clipboard_error("read clipboard format", &error));
                }
            }
        };
        Ok(Self {
            value,
            released: false,
        })
    }

    fn release(&mut self) {
        if !self.released {
            // SAFETY: this guard owns the STGMEDIUM exactly once.
            unsafe { ReleaseStgMedium(&raw mut self.value) };
            self.released = true;
        }
    }
}

impl Drop for Medium {
    fn drop(&mut self) {
        self.release();
    }
}

fn native_clipboard_error(operation: &'static str, error: &windows::core::Error) -> ExplorerError {
    clipboard_error(
        ExplorerErrorKind::Availability,
        operation,
        "Windows 剪貼簿暫時無法完成要求。",
        error.to_string(),
    )
    .with_native_code(error.code().0)
}

fn clipboard_error(
    kind: ExplorerErrorKind,
    operation: &'static str,
    user: &'static str,
    detail: impl Into<String>,
) -> ExplorerError {
    ExplorerError::new(kind, operation, true, user, detail)
}

#[cfg(test)]
mod tests {
    use std::{process::Command, time::Duration};

    use explorer_common::RequestId;
    use explorer_model::{
        ClipboardMode, ClipboardState, ConflictDecision, ItemDescriptor, LocationDescriptor,
        OperationTerminal, ShellItemId, TransferEffects,
    };
    use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};

    use super::{
        CLIPBOARD_TEST_LOCK, ClipboardRuntime, background_paste_still_owns_clipboard,
        clear_clipboard_with_retry, create_shell_data_object, drop_effect, paste_conflict_for_mode,
        paste_conflict_for_request, read_binary_clipboard_format, set_binary_clipboard_format,
        set_clipboard_with_retry, set_drop_effect, validate_inspection_duration,
    };

    #[test]
    fn short_lived_file_publisher_persists_paths_and_private_token() {
        let _guard = CLIPBOARD_TEST_LOCK.lock().expect("clipboard lock");
        let fixture = explorer_test_support::OwnedTempFixture::new().expect("fixture");
        let path = fixture
            .create_file("daq.zip", b"zip fixture")
            .expect("file");
        let item = ItemDescriptor {
            id: ShellItemId::from_provider_bytes([8]).expect("identity"),
            location: LocationDescriptor::file_system(path.clone()),
        };
        std::thread::spawn(move || {
            super::publish_native_file_clipboard_with_token(
                vec![item],
                ClipboardMode::Copy,
                Some([0x3a; 32]),
            )
        })
        .join()
        .expect("publisher thread")
        .expect("publication must flush before teardown");
        let snapshot = std::thread::spawn(super::read_native_file_clipboard_with_token)
            .join()
            .expect("reader thread")
            .expect("native read")
            .expect("file clipboard must survive publisher exit");
        assert_eq!(snapshot.0.len(), 1);
        assert_eq!(
            snapshot.0[0]
                .location
                .path()
                .expect("path")
                .canonicalize()
                .expect("canonical path"),
            path
        );
        assert_eq!(snapshot.1, ClipboardMode::Copy);
        assert_eq!(snapshot.2, Some([0x3a; 32]));
    }

    #[test]
    fn native_file_publication_retries_clipboard_contention() {
        use windows::Win32::System::DataExchange::{CloseClipboard, OpenClipboard};
        let _guard = CLIPBOARD_TEST_LOCK.lock().expect("clipboard lock");
        let fixture = explorer_test_support::OwnedTempFixture::new().expect("fixture");
        let path = fixture.create_file("held.zip", b"held").expect("file");
        let (ready, receiver) = std::sync::mpsc::channel();
        let blocker = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            while unsafe { OpenClipboard(None) }.is_err() {
                assert!(std::time::Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(10));
            }
            ready.send(()).expect("ready");
            std::thread::sleep(Duration::from_millis(100));
            unsafe { CloseClipboard() }.expect("close clipboard");
        });
        receiver
            .recv_timeout(Duration::from_secs(2))
            .expect("blocker ready");
        let started = std::time::Instant::now();
        super::publish_native_file_clipboard_with_token(
            vec![ItemDescriptor {
                id: ShellItemId::from_provider_bytes([8]).expect("identity"),
                location: LocationDescriptor::file_system(path),
            }],
            ClipboardMode::Copy,
            Some([4; 32]),
        )
        .expect("publish retries busy clipboard");
        assert!(started.elapsed() >= Duration::from_millis(50));
        blocker.join().expect("blocker");
        let snapshot = super::read_native_file_clipboard_with_token()
            .expect("read")
            .expect("file data");
        assert_eq!(snapshot.2, Some([4; 32]));
    }

    #[test]
    fn clipboard_flush_retries_openclipboard_failure_instead_of_reporting_success() {
        let mut attempts = 0;
        super::retry_clipboard_flush(|| {
            attempts += 1;
            if attempts < 3 {
                Err(windows::core::Error::from_hresult(windows::core::HRESULT(
                    -2_147_221_040,
                )))
            } else {
                Ok(())
            }
        })
        .expect("recoverable OpenClipboard contention");
        assert_eq!(attempts, 3);
        assert!(
            super::retry_clipboard_flush(|| Err(windows::core::Error::from_hresult(
                windows::core::HRESULT(-2_147_467_259)
            )))
            .is_err()
        );
    }

    #[test]
    fn background_paste_never_overwrites_a_newer_clipboard_sequence() {
        assert!(background_paste_still_owns_clipboard(42, 42));
        assert!(!background_paste_still_owns_clipboard(42, 43));
        assert!(!background_paste_still_owns_clipboard(u32::MAX, 0));
    }

    #[test]
    fn private_remote_token_round_trips_without_becoming_required_for_hdrop() {
        let _guard = CLIPBOARD_TEST_LOCK.lock().expect("clipboard lock");
        unsafe { OleInitialize(None) }.expect("initialize OLE");
        let fixture = explorer_test_support::OwnedTempFixture::new().expect("fixture");
        let path = fixture.create_file("token.txt", b"token").expect("file");
        let item = ItemDescriptor {
            id: ShellItemId::from_provider_bytes([7]).expect("identity"),
            location: LocationDescriptor::file_system(path),
        };
        let data = create_shell_data_object(&[item]).expect("Shell data object");
        assert_eq!(
            read_binary_clipboard_format(
                &data,
                windows::core::w!("SuperExplorer.RemoteClipboardToken.v1")
            )
            .expect("missing token is supported"),
            None
        );
        let token = [0x5a; 32];
        set_binary_clipboard_format(
            &data,
            windows::core::w!("SuperExplorer.RemoteClipboardToken.v1"),
            &token,
        )
        .expect("set token");
        assert_eq!(
            read_binary_clipboard_format(
                &data,
                windows::core::w!("SuperExplorer.RemoteClipboardToken.v1")
            )
            .expect("read token"),
            Some(token)
        );
        drop(data);
        unsafe { OleUninitialize() };
    }

    #[test]
    fn keep_both_is_limited_to_copy_paste() {
        assert_eq!(
            paste_conflict_for_mode(ClipboardMode::Copy, ConflictDecision::KeepBoth),
            ConflictDecision::KeepBoth
        );
        assert_eq!(
            paste_conflict_for_mode(ClipboardMode::Cut, ConflictDecision::KeepBoth),
            ConflictDecision::Prompt
        );
    }

    #[test]
    fn same_folder_copy_paste_uses_collision_safe_copy_names() {
        let item = ItemDescriptor {
            id: ShellItemId::from_provider_bytes([1]).expect("identity"),
            location: LocationDescriptor::file_system(r"C:\Fixture\Item.txt"),
        };
        assert_eq!(
            paste_conflict_for_request(
                ClipboardMode::Copy,
                ConflictDecision::Prompt,
                std::slice::from_ref(&item),
                &LocationDescriptor::file_system(r"c:\fixture"),
            ),
            ConflictDecision::KeepBoth
        );
        assert_eq!(
            paste_conflict_for_request(
                ClipboardMode::Copy,
                ConflictDecision::Prompt,
                &[item],
                &LocationDescriptor::file_system(r"C:\Elsewhere"),
            ),
            ConflictDecision::Prompt
        );
    }

    #[test]
    #[allow(
        clippy::assertions_on_constants,
        reason = "the public transfer-effect constants are the contract under test"
    )]
    fn clipboard_domain_effects_are_explicit() {
        assert!(TransferEffects::COPY.copy);
        assert!(TransferEffects::MOVE.move_item);
        let state = ClipboardState::Owned {
            mode: ClipboardMode::Cut,
            items: vec![],
            effects: TransferEffects::MOVE,
            generation: 1,
        };
        assert!(matches!(state, ClipboardState::Owned { generation: 1, .. }));
    }

    #[test]
    fn external_shell_object_and_unsupported_clear_release_owned_state() {
        let _guard = CLIPBOARD_TEST_LOCK.lock().expect("clipboard lock");
        // SAFETY: this test owns one STA-like thread and balances OLE initialization below.
        unsafe { OleInitialize(None) }.expect("initialize OLE");
        let fixture = explorer_test_support::OwnedTempFixture::new().expect("fixture");
        let first = fixture.create_file("first.txt", b"first").expect("first");
        let second = fixture
            .create_file("second.txt", b"second")
            .expect("second");
        let items = [first, second]
            .into_iter()
            .enumerate()
            .map(|(index, path)| ItemDescriptor {
                id: ShellItemId::from_provider_bytes(vec![u8::try_from(index + 1).unwrap()])
                    .unwrap(),
                location: LocationDescriptor::file_system(path),
            })
            .collect::<Vec<_>>();
        let data = create_shell_data_object(&items).expect("Shell IDataObject");
        set_drop_effect(
            &data,
            windows::Win32::UI::Shell::CFSTR_PREFERREDDROPEFFECT,
            windows::Win32::System::Ole::DROPEFFECT_COPY.0,
        )
        .expect("preferred effect");
        let mut runtime = ClipboardRuntime::new();
        // SAFETY: OLE retains a reference and the runtime deliberately does not own this object.
        set_clipboard_with_retry(&data).expect("external clipboard object");
        assert!(matches!(
            runtime.poll_change(),
            Some(ClipboardState::External {
                item_count: Some(2),
                ..
            })
        ));
        let destination = fixture.create_dir("destination").expect("destination");
        let (request, _, mode) = runtime
            .paste_request(
                LocationDescriptor::file_system(destination),
                ConflictDecision::Prompt,
            )
            .expect("external paste request");
        assert_eq!(mode, ClipboardMode::Copy);
        assert!(matches!(
            request.kind,
            explorer_model::FileOperationKind::Copy { ref items, .. } if items.len() == 2
        ));

        set_drop_effect(
            &data,
            windows::Win32::UI::Shell::CFSTR_PREFERREDDROPEFFECT,
            windows::Win32::System::Ole::DROPEFFECT_MOVE.0,
        )
        .expect("preferred move effect");
        set_clipboard_with_retry(&data).expect("external cut clipboard object");
        assert!(matches!(
            runtime.poll_change(),
            Some(ClipboardState::External {
                effects,
                item_count: Some(2),
                ..
            }) if effects == TransferEffects::MOVE
        ));
        let cut_destination = fixture
            .create_dir("cut-destination")
            .expect("cut destination");
        let (cut_request, _, cut_mode) = runtime
            .paste_request(
                LocationDescriptor::file_system(cut_destination),
                ConflictDecision::Prompt,
            )
            .expect("external cut paste request");
        assert_eq!(cut_mode, ClipboardMode::Cut);
        assert!(matches!(
            cut_request.kind,
            explorer_model::FileOperationKind::Move { ref items, .. } if items.len() == 2
        ));

        let stale = fixture.create_file("stale.txt", b"stale").expect("stale");
        let stale_item = ItemDescriptor {
            id: ShellItemId::from_provider_bytes([99]).unwrap(),
            location: LocationDescriptor::file_system(&stale),
        };
        let stale_data = create_shell_data_object(&[stale_item]).expect("stale data object");
        set_clipboard_with_retry(&stale_data).expect("set stale data object");
        std::fs::remove_file(&stale).expect("remove stale source");
        assert!(
            ClipboardRuntime::new()
                .paste_request(
                    LocationDescriptor::file_system(fixture.root()),
                    ConflictDecision::Prompt,
                )
                .is_err()
        );

        // SAFETY: clears this test thread's OLE clipboard object before switching to raw formats.
        clear_clipboard_with_retry().expect("clear OLE clipboard");
        let external_text = Command::new("powershell.exe")
            .args([
                "-STA",
                "-NoProfile",
                "-Command",
                "Add-Type -AssemblyName System.Windows.Forms; for($i=0;$i -lt 20;$i++){ try { [Windows.Forms.Clipboard]::SetText('unsupported'); exit 0 } catch { Start-Sleep -Milliseconds 50 } }; exit 1",
            ])
            .output()
            .expect("external Unicode text provider");
        assert!(external_text.status.success());
        assert!(matches!(
            runtime.poll_change(),
            Some(ClipboardState::Unsupported { .. })
        ));

        clear_clipboard_with_retry().expect("clear OLE clipboard");
        assert!(matches!(
            runtime.poll_change(),
            Some(ClipboardState::None { .. })
        ));
        drop(runtime);
        // SAFETY: balances this test's OleInitialize after all COM objects are dropped.
        unsafe { OleUninitialize() };
    }

    #[test]
    fn explorer_cut_paste_notifies_source_and_leaves_clipboard_for_explorer() {
        let _guard = CLIPBOARD_TEST_LOCK.lock().expect("clipboard lock");
        unsafe { OleInitialize(None) }.expect("initialize OLE");
        let fixture = explorer_test_support::OwnedTempFixture::new().expect("fixture");
        let path = fixture.create_file("cut.txt", b"cut").expect("file");
        let item = ItemDescriptor {
            id: ShellItemId::from_provider_bytes([3]).expect("identity"),
            location: LocationDescriptor::file_system(path),
        };
        let data = create_shell_data_object(&[item]).expect("Shell data object");
        set_drop_effect(
            &data,
            windows::Win32::UI::Shell::CFSTR_PREFERREDDROPEFFECT,
            windows::Win32::System::Ole::DROPEFFECT_MOVE.0,
        )
        .expect("preferred move effect");
        let mut runtime = ClipboardRuntime::new();
        set_clipboard_with_retry(&data).expect("external cut clipboard");
        assert!(matches!(
            runtime.poll_change(),
            Some(ClipboardState::External {
                effects,
                ..
            }) if effects == TransferEffects::MOVE
        ));
        let request_id = RequestId::new();
        runtime
            .begin_background_paste(
                request_id,
                LocationDescriptor::file_system(fixture.create_dir("destination").expect("dest")),
                ConflictDecision::Prompt,
            )
            .expect("begin external cut paste");
        let state = runtime
            .complete_background_paste(request_id, &OperationTerminal::Finished)
            .expect("complete external cut paste");
        assert!(matches!(
            state,
            ClipboardState::External {
                effects,
                ..
            } if effects == TransferEffects::MOVE
        ));
        assert_eq!(
            drop_effect(&data, windows::Win32::UI::Shell::CFSTR_PERFORMEDDROPEFFECT),
            Some(windows::Win32::System::Ole::DROPEFFECT_MOVE.0)
        );
        assert_eq!(
            drop_effect(&data, windows::Win32::UI::Shell::CFSTR_PASTESUCCEEDED),
            Some(windows::Win32::System::Ole::DROPEFFECT_MOVE.0)
        );
        drop(data);
        drop(runtime);
        unsafe { OleUninitialize() };
    }

    #[test]
    fn non_path_shell_item_creates_an_owned_data_object() {
        let _guard = CLIPBOARD_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        unsafe { OleInitialize(None) }.expect("OLE initialize");
        let item = ItemDescriptor {
            id: ShellItemId::from_provider_bytes([0x51]).expect("id"),
            location: LocationDescriptor::ParsingName("shell:RecycleBinFolder".to_owned()),
        };
        let data = create_shell_data_object(&[item]).expect("namespace IDataObject");
        drop(data);
        let mut runtime = ClipboardRuntime::new();
        runtime
            .copy_or_cut(
                vec![ItemDescriptor {
                    id: ShellItemId::from_provider_bytes([0x52]).expect("id"),
                    location: LocationDescriptor::ParsingName("shell:RecycleBinFolder".to_owned()),
                }],
                ClipboardMode::Copy,
            )
            .expect("owned namespace clipboard");
        let (request, _, _) = runtime
            .paste_request(
                LocationDescriptor::ParsingName("shell:Desktop".to_owned()),
                ConflictDecision::Prompt,
            )
            .expect("namespace paste request");
        assert!(matches!(
            request.kind,
            explorer_model::FileOperationKind::Copy { .. }
        ));
        unsafe { OleUninitialize() };
    }

    #[test]
    fn owned_copy_survives_owner_thread_teardown_without_shutdown() {
        let _guard = CLIPBOARD_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let fixture = explorer_test_support::OwnedTempFixture::new().expect("fixture");
        let folder = fixture.create_dir("Plugin").expect("folder");
        let item = ItemDescriptor {
            id: ShellItemId::from_provider_bytes([0x61]).expect("identity"),
            location: LocationDescriptor::file_system(folder.clone()),
        };
        // A crashed or killed owner never reaches ClipboardRuntime::shutdown; the OLE clipboard
        // window dies with its thread and only already-rendered formats survive.
        std::thread::spawn(move || {
            unsafe { OleInitialize(None) }.expect("initialize OLE");
            let mut runtime = ClipboardRuntime::new();
            runtime
                .copy_or_cut(vec![item], ClipboardMode::Copy)
                .expect("owned copy");
            std::mem::forget(runtime);
            unsafe { OleUninitialize() };
        })
        .join()
        .expect("owner thread");
        let (items, mode) = std::thread::spawn(super::read_native_file_clipboard)
            .join()
            .expect("reader thread")
            .expect("native read")
            .expect("copied folder must outlive its owner thread");
        assert_eq!(mode, ClipboardMode::Copy);
        assert_eq!(items.len(), 1);
        assert_eq!(
            items[0]
                .location
                .path()
                .expect("path")
                .canonicalize()
                .expect("canonical"),
            folder.canonicalize().expect("canonical folder")
        );
    }

    #[test]
    fn unflushed_clipboard_from_a_dead_owner_is_reported_as_orphaned() {
        let _guard = CLIPBOARD_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let fixture = explorer_test_support::OwnedTempFixture::new().expect("fixture");
        let path = fixture.create_file("lost.txt", b"lost").expect("file");
        let mut runtime = ClipboardRuntime::new();
        // Another app publishes a delay-rendered Shell object and exits without flushing.
        std::thread::spawn(move || {
            unsafe { OleInitialize(None) }.expect("initialize OLE");
            let data = create_shell_data_object(&[ItemDescriptor {
                id: ShellItemId::from_provider_bytes([0x63]).expect("identity"),
                location: LocationDescriptor::file_system(path),
            }])
            .expect("Shell data object");
            set_clipboard_with_retry(&data).expect("set OLE clipboard");
            drop(data);
            unsafe { OleUninitialize() };
        })
        .join()
        .expect("dead owner thread");
        let state = runtime.poll_change().expect("clipboard changed");
        assert!(state.is_orphaned(), "{state:?}");
        unsafe { OleInitialize(None) }.expect("initialize OLE");
        clear_clipboard_with_retry().expect("clear OLE clipboard");
        unsafe { OleUninitialize() };
    }

    #[test]
    fn flushed_owned_cut_is_cleared_after_completed_paste() {
        let _guard = CLIPBOARD_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        unsafe { OleInitialize(None) }.expect("initialize OLE");
        let fixture = explorer_test_support::OwnedTempFixture::new().expect("fixture");
        let path = fixture.create_file("move.txt", b"move").expect("file");
        let mut runtime = ClipboardRuntime::new();
        runtime
            .copy_or_cut(
                vec![ItemDescriptor {
                    id: ShellItemId::from_provider_bytes([0x62]).expect("identity"),
                    location: LocationDescriptor::file_system(path),
                }],
                ClipboardMode::Cut,
            )
            .expect("owned cut");
        assert_eq!(runtime.poll_change(), None);
        let request_id = RequestId::new();
        runtime
            .begin_background_paste(
                request_id,
                LocationDescriptor::file_system(fixture.create_dir("dest").expect("dest")),
                ConflictDecision::Prompt,
            )
            .expect("begin owned cut paste");
        assert!(matches!(
            runtime.complete_background_paste(request_id, &OperationTerminal::Finished),
            Some(ClipboardState::None { .. })
        ));
        assert!(
            unsafe {
                windows::Win32::System::DataExchange::IsClipboardFormatAvailable(u32::from(
                    windows::Win32::System::Ole::CF_HDROP.0,
                ))
            }
            .is_err()
        );
        drop(runtime);
        unsafe { OleUninitialize() };
    }

    #[test]
    fn virtual_files_without_hdrop_are_pasteable_through_the_shell() {
        let _guard = CLIPBOARD_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        unsafe { OleInitialize(None) }.expect("initialize OLE");
        let fixture = explorer_test_support::OwnedTempFixture::new().expect("fixture");
        let source = fixture
            .create_file("remote.txt", b"streamed through FileContents")
            .expect("source");
        let archive = fixture.root().join("remote.zip");
        let zipped = Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-Command",
                &format!(
                    "Compress-Archive -LiteralPath '{}' -DestinationPath '{}'",
                    source.display(),
                    archive.display()
                ),
            ])
            .status()
            .expect("compress fixture");
        assert!(zipped.success());
        // Items inside Compressed Folders are offered like RustDesk/RDP files: descriptors and
        // streamed contents, but no local CF_HDROP path.
        let data = create_shell_data_object(&[ItemDescriptor {
            id: ShellItemId::from_provider_bytes([0x64]).expect("identity"),
            location: LocationDescriptor::ParsingName(
                archive
                    .join("remote.txt")
                    .to_string_lossy()
                    .trim_start_matches(r"\\?\")
                    .to_owned(),
            ),
        }])
        .expect("virtual data object");
        let mut runtime = ClipboardRuntime::new();
        set_clipboard_with_retry(&data).expect("set OLE clipboard");
        assert!(super::clipboard_holds_only_virtual_files());
        // The generic probe used for unrecognised formats agrees with the Shell drop target.
        assert_eq!(super::shell_droppable_clipboard().expect("probe"), None);
        assert!(matches!(
            runtime.poll_change(),
            Some(ClipboardState::External {
                item_count: None,
                ..
            })
        ));
        let destination = fixture.create_dir("paste-here").expect("destination");
        let outcome =
            super::paste_virtual_files(&LocationDescriptor::file_system(destination.clone()))
                .expect("virtual paste");
        assert_eq!(outcome, OperationTerminal::Finished);
        assert_eq!(
            std::fs::read(destination.join("remote.txt")).expect("pasted file"),
            b"streamed through FileContents"
        );
        clear_clipboard_with_retry().expect("clear OLE clipboard");
        drop(data);
        drop(runtime);
        unsafe { OleUninitialize() };
    }

    /// Stores `bytes` in `data` under the registered clipboard format `name` as an HGLOBAL.
    fn put_hglobal(
        data: &windows::Win32::System::Com::IDataObject,
        name: windows::core::PCWSTR,
        lindex: i32,
        bytes: &[u8],
    ) {
        use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
        let format = unsafe { RegisterClipboardFormatW(name) };
        put_hglobal_format(
            data,
            u16::try_from(format).expect("format id"),
            lindex,
            bytes,
        );
    }

    fn put_hglobal_format(
        data: &windows::Win32::System::Com::IDataObject,
        format: u16,
        lindex: i32,
        bytes: &[u8],
    ) {
        use windows::Win32::System::{
            Com::{DVASPECT_CONTENT, FORMATETC, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL},
            Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock},
        };
        let memory = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) }.expect("alloc");
        let pointer = unsafe { GlobalLock(memory) }.cast::<u8>();
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), pointer, bytes.len()) };
        let _ = unsafe { GlobalUnlock(memory) };
        let formatetc = FORMATETC {
            cfFormat: format,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex,
            tymed: TYMED_HGLOBAL.0.unsigned_abs(),
        };
        let medium = STGMEDIUM {
            tymed: TYMED_HGLOBAL.0.unsigned_abs(),
            u: STGMEDIUM_0 { hGlobal: memory },
            pUnkForRelease: std::mem::ManuallyDrop::new(None),
        };
        unsafe { data.SetData(&raw const formatetc, &raw const medium, true) }.expect("set data");
    }

    fn utf16z(text: &str) -> Vec<u8> {
        text.encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect()
    }

    #[test]
    fn clipboard_image_pastes_as_timestamped_jpeg() {
        use windows::Win32::{
            System::{Com::IDataObject, Ole::CF_DIB},
            UI::Shell::SHCreateDataObject,
        };
        let _guard = CLIPBOARD_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        unsafe { OleInitialize(None) }.expect("initialize OLE");
        // A 2x2 bottom-up 32bpp BI_RGB DIB with zero alpha, as screenshot tools publish it.
        let mut dib = Vec::new();
        for value in [40_u32, 2, 2] {
            dib.extend_from_slice(&value.to_le_bytes());
        }
        dib.extend_from_slice(&1_u16.to_le_bytes());
        dib.extend_from_slice(&32_u16.to_le_bytes());
        dib.extend_from_slice(&[0; 24]);
        for bgra in [
            [0, 0, 255, 0],
            [0, 255, 0, 0],
            [255, 0, 0, 0],
            [255, 255, 255, 0],
        ] {
            dib.extend_from_slice(&bgra);
        }
        let data: IDataObject =
            unsafe { SHCreateDataObject(None, None, None::<&IDataObject>) }.expect("data object");
        put_hglobal_format(&data, CF_DIB.0, -1, &dib);
        let mut runtime = ClipboardRuntime::new();
        set_clipboard_with_retry(&data).expect("set OLE clipboard");
        assert!(super::clipboard_holds_only_image());
        let state = runtime.poll_change();
        assert!(
            matches!(
                state,
                Some(ClipboardState::External {
                    item_count: Some(1),
                    ..
                })
            ),
            "{state:?}"
        );
        let fixture = explorer_test_support::OwnedTempFixture::new().expect("fixture");
        let destination = fixture.create_dir("image-paste").expect("destination");
        let copied_at = chrono::TimeZone::with_ymd_and_hms(&chrono::Local, 2026, 11, 2, 21, 11, 15)
            .single()
            .expect("local time");
        for name in ["20261102_211115.jpg", "20261102_211115 (2).jpg"] {
            let path = super::paste_clipboard_image(
                &LocationDescriptor::file_system(destination.clone()),
                copied_at,
            )
            .expect("image paste");
            assert_eq!(path, destination.join(name));
        }
        for name in ["20261102_211115.jpg", "20261102_211115 (2).jpg"] {
            let bytes = std::fs::read(destination.join(name)).expect(name);
            let image = image::load_from_memory_with_format(&bytes, image::ImageFormat::Jpeg)
                .expect("valid JPEG");
            assert_eq!((image.width(), image.height()), (2, 2));
        }
        clear_clipboard_with_retry().expect("clear OLE clipboard");
        drop(data);
        drop(runtime);
        unsafe { OleUninitialize() };
    }

    #[test]
    fn text_only_clipboard_stays_unsupported_and_names_its_formats() {
        use windows::Win32::{System::Com::IDataObject, UI::Shell::SHCreateDataObject};
        let _guard = CLIPBOARD_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        unsafe { OleInitialize(None) }.expect("initialize OLE");
        let data: IDataObject =
            unsafe { SHCreateDataObject(None, None, None::<&IDataObject>) }.expect("data object");
        put_hglobal(
            &data,
            windows::core::w!("SuperExplorer.Test.PlainText"),
            -1,
            &utf16z("not a file"),
        );
        let mut runtime = ClipboardRuntime::new();
        set_clipboard_with_retry(&data).expect("set OLE clipboard");
        let state = runtime.poll_change();
        let Some(ClipboardState::Unsupported { error, .. }) = state else {
            panic!("text-only clipboard must not be pasteable: {state:?}");
        };
        assert!(
            error
                .technical_detail
                .contains("SuperExplorer.Test.PlainText"),
            "{}",
            error.technical_detail
        );
        let fixture = explorer_test_support::OwnedTempFixture::new().expect("fixture");
        let destination = fixture.create_dir("text-paste").expect("destination");
        assert!(
            super::paste_virtual_files(&LocationDescriptor::file_system(destination.clone()))
                .is_err()
        );
        assert_eq!(std::fs::read_dir(&destination).expect("list").count(), 0);
        clear_clipboard_with_retry().expect("clear OLE clipboard");
        drop(data);
        drop(runtime);
        unsafe { OleUninitialize() };
    }

    #[test]
    fn third_party_ansi_descriptor_files_paste_through_the_shell() {
        use windows::Win32::{
            System::Com::IDataObject,
            UI::Shell::{
                CFSTR_FILECONTENTS, CFSTR_FILEDESCRIPTORA, FD_FILESIZE, FILEDESCRIPTORA,
                FILEGROUPDESCRIPTORA, SHCreateDataObject,
            },
        };
        let put = put_hglobal;
        let _guard = CLIPBOARD_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        unsafe { OleInitialize(None) }.expect("initialize OLE");
        let contents = b"bytes from a remote desktop session";
        // Like AnyDesk/TeamViewer-style providers: a plain IDataObject that carries only the
        // legacy ANSI descriptor and streamed contents, no local path and no Shell items.
        let data: IDataObject =
            unsafe { SHCreateDataObject(None, None, None::<&IDataObject>) }.expect("data object");
        let mut descriptor = FILEDESCRIPTORA {
            dwFlags: FD_FILESIZE.0 as u32,
            nFileSizeLow: u32::try_from(contents.len()).expect("size"),
            ..Default::default()
        };
        for (slot, byte) in descriptor.cFileName.iter_mut().zip(b"remote-ansi.txt") {
            *slot = i8::try_from(*byte).expect("ASCII file name");
        }
        let group = FILEGROUPDESCRIPTORA {
            cItems: 1,
            fgd: [descriptor],
        };
        let group_bytes = unsafe {
            std::slice::from_raw_parts(
                (&raw const group).cast::<u8>(),
                size_of::<FILEGROUPDESCRIPTORA>(),
            )
        };
        put(&data, CFSTR_FILEDESCRIPTORA, -1, group_bytes);
        put(&data, CFSTR_FILECONTENTS, 0, contents);
        let mut runtime = ClipboardRuntime::new();
        set_clipboard_with_retry(&data).expect("set OLE clipboard");
        assert!(super::clipboard_holds_only_virtual_files());
        assert!(matches!(
            runtime.poll_change(),
            Some(ClipboardState::External {
                item_count: None,
                ..
            })
        ));
        let fixture = explorer_test_support::OwnedTempFixture::new().expect("fixture");
        let destination = fixture.create_dir("remote-paste").expect("destination");
        let outcome =
            super::paste_virtual_files(&LocationDescriptor::file_system(destination.clone()))
                .expect("virtual paste");
        assert_eq!(outcome, OperationTerminal::Finished);
        assert_eq!(
            std::fs::read(destination.join("remote-ansi.txt")).expect("pasted file"),
            contents
        );
        clear_clipboard_with_retry().expect("clear OLE clipboard");
        drop(data);
        drop(runtime);
        unsafe { OleUninitialize() };
    }

    #[test]
    fn slow_clipboard_probe_becomes_recoverable_error() {
        let error = validate_inspection_duration(Duration::from_millis(251))
            .expect_err("slow provider must fail explicitly");
        assert!(error.recoverable);
        assert_eq!(error.kind, explorer_common::ExplorerErrorKind::Availability);
        assert!(validate_inspection_duration(Duration::from_millis(10)).is_ok());
    }
}
