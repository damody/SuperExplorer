//! Versioned Windows session storage with bounded reads and recoverable atomic replacement.

use std::{
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{self, Read as _, Write as _},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use explorer_common::RoadmapLimits;
use explorer_model::{
    LocationDescriptor, PersistedSessionEnvelope, SessionLoadOutcome, SessionLoadSource,
    SessionResetScope, SessionStore, SessionStoreError,
};

const STATE_DIRECTORY: [&str; 3] = ["RustGpuiExplorer", "state", "v1"];
const CURRENT_FILE: &str = "session.json";
const BACKUP_FILE: &str = "session.last-known-good.json";
const TEMP_FILE: &str = "session.pending.json";

/// Production filesystem adapter. The root is owned by this application only.
#[derive(Clone, Debug)]
pub struct WindowsSessionStore {
    root: PathBuf,
    limits: RoadmapLimits,
    #[cfg(test)]
    fault: Option<SessionStoreFault>,
}

impl WindowsSessionStore {
    /// Resolves `%LOCALAPPDATA%\RustGpuiExplorer\state\v1` without creating it.
    ///
    /// # Errors
    ///
    /// Returns unavailable when the Windows per-user application-data root is absent.
    pub fn from_environment(limits: RoadmapLimits) -> Result<Self, SessionStoreError> {
        let local = explorer_common::paths::local_app_data().ok_or_else(|| {
            SessionStoreError::Unavailable("LOCALAPPDATA is not available".to_owned())
        })?;
        Ok(Self::at_root(
            PathBuf::from(local).join(STATE_DIRECTORY.iter().collect::<PathBuf>()),
            limits,
        ))
    }

    /// Creates an adapter rooted at an explicitly application-owned directory.
    pub fn at_root(root: PathBuf, limits: RoadmapLimits) -> Self {
        Self {
            root,
            limits,
            #[cfg(test)]
            fault: None,
        }
    }

    /// The directory containing the current session and its atomic replacements.
    pub fn state_directory(&self) -> &Path {
        &self.root
    }

    /// Reads Quick Access without modifying session files. `None` indicates
    /// that an existing snapshot could not be read or validated.
    pub fn pinned_local_paths(&self) -> Option<Vec<PathBuf>> {
        let mut unavailable = false;
        for path in [self.current_path(), self.backup_path()] {
            match self.read_snapshot(&path) {
                Ok(Some(snapshot)) => {
                    return Some(
                        snapshot
                            .envelope
                            .payload
                            .quick_access
                            .into_iter()
                            .filter_map(|pin| match pin.location {
                                LocationDescriptor::FileSystem(path)
                                    if path.is_absolute()
                                        && explorer_model::network_unc_parts(&path).is_none() =>
                                {
                                    Some(path)
                                }
                                _ => None,
                            })
                            .collect(),
                    );
                }
                Ok(None) => {}
                Err(_) => unavailable = true,
            }
        }
        (!unavailable).then(Vec::new)
    }

    fn current_path(&self) -> PathBuf {
        self.root.join(CURRENT_FILE)
    }

    fn backup_path(&self) -> PathBuf {
        self.root.join(BACKUP_FILE)
    }

    fn temporary_path(&self) -> PathBuf {
        self.root.join(TEMP_FILE)
    }

    fn read_snapshot(&self, path: &Path) -> Result<Option<LoadedSnapshot>, ReadFailure> {
        let mut file = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(ReadFailure::Io(error)),
        };
        let maximum = self.limits.max_state_payload_bytes;
        let mut bytes = Vec::with_capacity(maximum.min(64 * 1024));
        io::Read::by_ref(&mut file)
            .take(u64::try_from(maximum).unwrap_or(u64::MAX).saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(ReadFailure::Io)?;
        PersistedSessionEnvelope::decode_or_migrate(&bytes, self.limits)
            .map(|(envelope, migrated)| Some(LoadedSnapshot { envelope, migrated }))
            .or_else(|error| {
                if matches!(
                    error,
                    explorer_model::SessionValidationError::ChecksumMismatch { .. }
                ) {
                    return Err(ReadFailure::Invalid(error.to_string()));
                }
                match PersistedSessionEnvelope::recover_window_set(&bytes, self.limits) {
                    Some((envelope, dropped)) => {
                        tracing::warn!(dropped, "Recovered session by dropping invalid windows");
                        Ok(Some(LoadedSnapshot {
                            envelope,
                            migrated: true,
                        }))
                    }
                    None => Err(ReadFailure::Invalid(error.to_string())),
                }
            })
    }

    fn quarantine(&self, path: &Path) -> io::Result<()> {
        if !path.exists() {
            return Ok(());
        }
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let mut name = OsString::from(
            path.file_name()
                .unwrap_or_else(|| std::ffi::OsStr::new("session")),
        );
        name.push(format!(".corrupt.{timestamp}"));
        fs::rename(path, self.root.join(name))
    }

    fn write_snapshot(&self, bytes: &[u8]) -> Result<(), SessionStoreError> {
        self.fail(SessionStoreFault::CreateDirectory)?;
        fs::create_dir_all(&self.root).map_err(map_io)?;
        let temporary = self.temporary_path();
        let _ = fs::remove_file(&temporary);

        self.fail(SessionStoreFault::OpenTemporary)?;
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temporary)
            .map_err(map_io)?;
        self.fail(SessionStoreFault::Write)?;
        if self.is_fault(SessionStoreFault::ShortWrite) {
            let midpoint = bytes.len().saturating_div(2);
            file.write_all(&bytes[..midpoint]).map_err(map_io)?;
            return Err(SessionStoreError::Io("short write".to_owned()));
        }
        file.write_all(bytes).map_err(map_io)?;
        self.fail(SessionStoreFault::Flush)?;
        file.sync_all().map_err(map_io)?;
        drop(file);
        self.fail(SessionStoreFault::Close)?;

        if self.current_path().exists() {
            self.fail(SessionStoreFault::BackupRotation)?;
        }
        self.fail(SessionStoreFault::Replace)?;
        replace_with_backup(&temporary, &self.current_path(), &self.backup_path()).map_err(map_io)
    }

    #[cfg(test)]
    fn with_fault(mut self, fault: SessionStoreFault) -> Self {
        self.fault = Some(fault);
        self
    }

    #[allow(
        clippy::unused_self,
        reason = "production and test builds intentionally share the same fault-check call sites"
    )]
    fn is_fault(&self, fault: SessionStoreFault) -> bool {
        #[cfg(test)]
        {
            self.fault == Some(fault)
        }
        #[cfg(not(test))]
        {
            let _ = fault;
            false
        }
    }

    fn fail(&self, fault: SessionStoreFault) -> Result<(), SessionStoreError> {
        if self.is_fault(fault) {
            return Err(match fault {
                SessionStoreFault::AccessDenied => SessionStoreError::AccessDenied,
                SessionStoreFault::StorageFull => SessionStoreError::StorageFull,
                _ => SessionStoreError::Io(fault.label().to_owned()),
            });
        }
        Ok(())
    }
}

impl SessionStore for WindowsSessionStore {
    fn load(&self) -> Result<SessionLoadOutcome, SessionStoreError> {
        let mut rejected = 0;
        for (path, source) in [
            (self.current_path(), SessionLoadSource::Current),
            (self.backup_path(), SessionLoadSource::LastKnownGood),
        ] {
            match self.read_snapshot(&path) {
                Ok(Some(loaded)) => {
                    if loaded.migrated {
                        self.save(&loaded.envelope)?;
                    }
                    return Ok(SessionLoadOutcome {
                        source,
                        envelope: Some(loaded.envelope),
                        rejected_artifacts: rejected,
                        migration_performed: loaded.migrated,
                    });
                }
                Ok(None) => {}
                Err(ReadFailure::Invalid(_reason)) => {
                    rejected += 1;
                    let _ = self.quarantine(&path);
                }
                Err(ReadFailure::Io(error)) => return Err(map_io(error)),
            }
        }
        Ok(SessionLoadOutcome {
            source: SessionLoadSource::Defaults,
            envelope: None,
            rejected_artifacts: rejected,
            migration_performed: false,
        })
    }

    fn save(&self, envelope: &PersistedSessionEnvelope) -> Result<(), SessionStoreError> {
        self.fail(SessionStoreFault::AccessDenied)?;
        self.fail(SessionStoreFault::StorageFull)?;
        let bytes = envelope
            .encode_pretty(self.limits)
            .map_err(|error| SessionStoreError::InvalidSnapshot(error.to_string()))?;
        self.write_snapshot(&bytes)
    }

    fn reset(&self, scope: SessionResetScope) -> Result<(), SessionStoreError> {
        match scope {
            SessionResetScope::Session | SessionResetScope::AllRoadmapState => {
                for path in [
                    self.current_path(),
                    self.backup_path(),
                    self.temporary_path(),
                ] {
                    match fs::remove_file(path) {
                        Ok(()) => {}
                        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                        Err(error) => return Err(map_io(error)),
                    }
                }
                Ok(())
            }
            SessionResetScope::ViewSettings
            | SessionResetScope::QuickAccess
            | SessionResetScope::Window(_) => {
                let Some(mut envelope) = self.load()?.envelope else {
                    return Ok(());
                };
                match scope {
                    SessionResetScope::ViewSettings => {
                        for window in &mut envelope.payload.windows {
                            for tab in &mut window.tabs {
                                tab.view_settings =
                                    explorer_model::PersistedViewSettings::default();
                            }
                        }
                    }
                    SessionResetScope::QuickAccess => envelope.payload.quick_access.clear(),
                    SessionResetScope::Window(id) => {
                        envelope.payload.windows.retain(|window| window.window_id != id);
                    }
                    SessionResetScope::Session | SessionResetScope::AllRoadmapState => {}
                }
                envelope = PersistedSessionEnvelope::new(
                    envelope.write_generation.saturating_add(1),
                    envelope.provenance,
                    envelope.payload,
                    self.limits,
                )
                .map_err(|error| SessionStoreError::InvalidSnapshot(error.to_string()))?;
                self.save(&envelope)
            }
        }
    }
}

/// Serializes whole-envelope read-modify-write cycles across `SuperExplorer` processes.
struct SessionWriteMutex(SessionWriteMutexHandle);

#[cfg(windows)]
type SessionWriteMutexHandle = windows::Win32::Foundation::HANDLE;

#[cfg(not(windows))]
type SessionWriteMutexHandle = ();

#[cfg(windows)]
#[allow(
    unsafe_code,
    reason = "cross-process session writes require a named Win32 mutex and handle APIs"
)]
impl SessionWriteMutex {
    const NAME: &'static str = "Local\\SuperExplorer.SessionWrite.v1";

    fn acquire() -> Result<Self, SessionStoreError> {
        use windows::{
            Win32::{
                Foundation::{CloseHandle, WAIT_ABANDONED, WAIT_OBJECT_0},
                System::Threading::{CreateMutexW, WaitForSingleObject},
            },
            core::PCWSTR,
        };
        let wide: Vec<u16> = Self::NAME.encode_utf16().chain([0]).collect();
        // SAFETY: the name buffer is live and NUL-terminated for the duration of the call.
        let handle = unsafe { CreateMutexW(None, false, PCWSTR(wide.as_ptr())) }
            .map_err(|error| SessionStoreError::Io(format!("session write mutex: {error}")))?;
        // SAFETY: the handle is a live mutex handle returned above.
        let wait = unsafe { WaitForSingleObject(handle, 2_000) };
        if wait != WAIT_OBJECT_0 && wait != WAIT_ABANDONED {
            // SAFETY: the handle is owned here and not retained after failure.
            let _ = unsafe { CloseHandle(handle) };
            return Err(SessionStoreError::Io(
                "session write mutex timeout".to_owned(),
            ));
        }
        Ok(Self(handle))
    }
}

#[cfg(not(windows))]
impl SessionWriteMutex {
    fn acquire() -> Result<Self, SessionStoreError> {
        Ok(Self(()))
    }
}

#[cfg(windows)]
#[allow(
    unsafe_code,
    reason = "releasing the named session-write mutex requires the owning handle APIs"
)]
impl Drop for SessionWriteMutex {
    fn drop(&mut self) {
        // SAFETY: the guard owns a live mutex handle acquired by this process.
        unsafe {
            let _ = windows::Win32::System::Threading::ReleaseMutex(self.0);
            let _ = windows::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

/// Wraps a session store so every process upserts only its own window into the on-disk set.
#[derive(Clone, Debug)]
pub struct MergingSessionStore {
    inner: WindowsSessionStore,
}

impl MergingSessionStore {
    /// Builds a merge adapter around the production filesystem store.
    pub fn new(inner: WindowsSessionStore) -> Self {
        Self { inner }
    }
}

impl SessionStore for MergingSessionStore {
    fn load(&self) -> Result<SessionLoadOutcome, SessionStoreError> {
        self.inner.load()
    }

    fn save(&self, envelope: &PersistedSessionEnvelope) -> Result<(), SessionStoreError> {
        let _guard = SessionWriteMutex::acquire()?;
        let base = self.inner.load().ok().and_then(|outcome| outcome.envelope);
        let Some(base) = base else {
            return self.inner.save(envelope);
        };
        let merged = base
            .merge_window_set(envelope, self.inner.limits)
            .map_err(|error| SessionStoreError::InvalidSnapshot(error.to_string()))?;
        self.inner.save(&merged)
    }

    fn reset(&self, scope: SessionResetScope) -> Result<(), SessionStoreError> {
        let _guard = SessionWriteMutex::acquire()?;
        self.inner.reset(scope)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SessionStoreFault {
    CreateDirectory,
    OpenTemporary,
    Write,
    ShortWrite,
    Flush,
    Close,
    BackupRotation,
    Replace,
    AccessDenied,
    StorageFull,
}

impl SessionStoreFault {
    const fn label(self) -> &'static str {
        match self {
            Self::CreateDirectory => "create directory",
            Self::OpenTemporary => "open temporary",
            Self::Write => "write",
            Self::ShortWrite => "short write",
            Self::Flush => "flush",
            Self::Close => "close",
            Self::BackupRotation => "backup rotation",
            Self::Replace => "replace",
            Self::AccessDenied => "access denied",
            Self::StorageFull => "storage full",
        }
    }
}

#[derive(Debug)]
enum ReadFailure {
    Invalid(String),
    Io(io::Error),
}

struct LoadedSnapshot {
    envelope: PersistedSessionEnvelope,
    migrated: bool,
}

#[allow(
    clippy::needless_pass_by_value,
    reason = "I/O Result::map_err supplies an owned error and this adapter is used directly"
)]
fn map_io(error: io::Error) -> SessionStoreError {
    match error.kind() {
        io::ErrorKind::PermissionDenied => SessionStoreError::AccessDenied,
        io::ErrorKind::StorageFull => SessionStoreError::StorageFull,
        _ => SessionStoreError::Io(format!("kind={:?}", error.kind())),
    }
}

#[cfg(windows)]
#[allow(
    unsafe_code,
    reason = "Windows atomic replacement requires NUL-terminated path pointers for the duration of the FFI call"
)]
pub(crate) fn replace_with_backup(
    temporary: &Path,
    current: &Path,
    backup: &Path,
) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt as _;
    use windows::{
        Win32::Storage::FileSystem::{
            MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
            REPLACEFILE_WRITE_THROUGH, ReplaceFileW,
        },
        core::PCWSTR,
    };

    fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain(Some(0)).collect()
    }

    let temporary_wide = wide(temporary);
    let current_wide = wide(current);
    let backup_wide = wide(backup);
    let temporary_pcwstr = PCWSTR(temporary_wide.as_ptr());
    let current_pcwstr = PCWSTR(current_wide.as_ptr());
    if current.exists() {
        let backup_pcwstr = PCWSTR(backup_wide.as_ptr());
        // SAFETY: all pointers reference live, NUL-terminated UTF-16 buffers for this call.
        unsafe {
            ReplaceFileW(
                current_pcwstr,
                temporary_pcwstr,
                backup_pcwstr,
                REPLACEFILE_WRITE_THROUGH,
                None,
                None,
            )
        }
        .map_err(io::Error::other)
    } else {
        // SAFETY: both pointers reference live, NUL-terminated UTF-16 buffers for this call.
        unsafe {
            MoveFileExW(
                temporary_pcwstr,
                current_pcwstr,
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        }
        .map_err(io::Error::other)
    }
}

#[cfg(not(windows))]
pub(crate) fn replace_with_backup(
    temporary: &Path,
    current: &Path,
    backup: &Path,
) -> io::Result<()> {
    if current.exists() {
        let _ = fs::remove_file(backup);
        fs::rename(current, backup)?;
    }
    fs::rename(temporary, current)
}

#[cfg(test)]
mod tests {
    use explorer_model::{
        ExplorerWindowState, HistoryEntry, LocationDescriptor, PersistedQuickAccessPin,
        PersistedRect, PersistedWindowId, PersistedWindowPlacement, SessionProvenance,
        SyntheticRoot,
    };
    use tempfile::TempDir;

    use super::*;

    fn snapshot(generation: u64) -> PersistedSessionEnvelope {
        let window = ExplorerWindowState::new(HistoryEntry::new(
            LocationDescriptor::synthetic(SyntheticRoot::Home),
            "Home",
        ));
        PersistedSessionEnvelope::project(
            &window,
            PersistedWindowPlacement {
                normal_bounds: PersistedRect {
                    left: 10,
                    top: 10,
                    width: 1000,
                    height: 700,
                },
                source_work_area: PersistedRect {
                    left: 0,
                    top: 0,
                    width: 1920,
                    height: 1080,
                },
                source_dpi: 96,
                maximized: false,
            },
            &[PersistedQuickAccessPin {
                location: LocationDescriptor::synthetic(SyntheticRoot::QuickAccess),
                display_name: "Quick Access".to_owned(),
                order: 0,
            }],
            true,
            None,
            generation,
            SessionProvenance {
                app_version: "test".to_owned(),
                app_revision: "fixture".to_owned(),
                windows_build: "test".to_owned(),
            },
            RoadmapLimits::default(),
        )
        .expect("valid fixture")
    }

    fn snapshot_with_id(window_id: u64, generation: u64) -> PersistedSessionEnvelope {
        let window = ExplorerWindowState::new(HistoryEntry::new(
            LocationDescriptor::synthetic(SyntheticRoot::Home),
            "Home",
        ));
        PersistedSessionEnvelope::project_window(
            PersistedWindowId::new(window_id),
            &window,
            PersistedWindowPlacement {
                normal_bounds: PersistedRect {
                    left: 10,
                    top: 10,
                    width: 1000,
                    height: 700,
                },
                source_work_area: PersistedRect {
                    left: 0,
                    top: 0,
                    width: 1920,
                    height: 1080,
                },
                source_dpi: 96,
                maximized: false,
            },
            &[],
            &explorer_model::Bookmarks::default(),
            true,
            None,
            None,
            generation,
            SessionProvenance {
                app_version: "test".to_owned(),
                app_revision: "fixture".to_owned(),
                windows_build: "test".to_owned(),
            },
            RoadmapLimits::default(),
        )
        .expect("valid window fixture")
    }

    #[test]
    fn replacement_rotates_last_known_good_and_loads_current() {
        let directory = TempDir::new().expect("temporary directory");
        let store =
            WindowsSessionStore::at_root(directory.path().join("state"), RoadmapLimits::default());
        store.save(&snapshot(1)).expect("first save");
        store.save(&snapshot(2)).expect("second save");
        let loaded = store.load().expect("load");
        assert_eq!(loaded.source, SessionLoadSource::Current);
        assert_eq!(loaded.envelope.expect("snapshot").write_generation, 2);
        let backup = store
            .read_snapshot(&store.backup_path())
            .expect("backup read")
            .expect("backup");
        assert_eq!(backup.envelope.write_generation, 1);
    }

    #[test]
    fn corrupt_current_is_retained_and_backup_recovers() {
        let directory = TempDir::new().expect("temporary directory");
        let store =
            WindowsSessionStore::at_root(directory.path().join("state"), RoadmapLimits::default());
        store.save(&snapshot(1)).expect("first save");
        store.save(&snapshot(2)).expect("second save");
        fs::write(store.current_path(), b"truncated").expect("corrupt current");
        let loaded = store.load().expect("recover");
        assert_eq!(loaded.source, SessionLoadSource::LastKnownGood);
        assert_eq!(loaded.rejected_artifacts, 1);
        assert_eq!(loaded.envelope.expect("backup").write_generation, 1);
        let retained = fs::read_dir(&store.root)
            .expect("state listing")
            .filter_map(Result::ok)
            .any(|entry| entry.file_name().to_string_lossy().contains(".corrupt."));
        assert!(retained);
    }

    #[test]
    fn pinned_local_paths_respects_empty_current_and_reads_backup_without_quarantine() {
        let directory = TempDir::new().expect("temporary directory");
        let limits = RoadmapLimits::default();
        let store = WindowsSessionStore::at_root(directory.path().join("state"), limits);
        let local = directory.path().join("釘選資料夾");
        let original = snapshot(1);
        let mut payload = original.payload;
        payload.quick_access.push(PersistedQuickAccessPin {
            location: LocationDescriptor::FileSystem(local.clone()),
            display_name: "釘選資料夾".to_owned(),
            order: 1,
        });
        let pinned =
            PersistedSessionEnvelope::new(1, original.provenance, payload, limits).unwrap();
        store.save(&pinned).unwrap();
        assert_eq!(store.pinned_local_paths(), Some(vec![local.clone()]));

        store.save(&snapshot(2)).unwrap();
        assert_eq!(store.pinned_local_paths(), Some(Vec::new()));
        fs::write(store.current_path(), b"broken current").unwrap();
        assert_eq!(store.pinned_local_paths(), Some(vec![local]));
        assert_eq!(fs::read(store.current_path()).unwrap(), b"broken current");
        fs::write(store.backup_path(), b"broken backup").unwrap();
        assert_eq!(store.pinned_local_paths(), None);
    }

    #[test]
    fn every_pre_replace_fault_preserves_last_valid_snapshot() {
        let faults = [
            SessionStoreFault::CreateDirectory,
            SessionStoreFault::OpenTemporary,
            SessionStoreFault::Write,
            SessionStoreFault::ShortWrite,
            SessionStoreFault::Flush,
            SessionStoreFault::Close,
            SessionStoreFault::BackupRotation,
            SessionStoreFault::Replace,
            SessionStoreFault::AccessDenied,
            SessionStoreFault::StorageFull,
        ];
        for fault in faults {
            let directory = TempDir::new().expect("temporary directory");
            let root = directory.path().join("state");
            let healthy = WindowsSessionStore::at_root(root.clone(), RoadmapLimits::default());
            healthy.save(&snapshot(1)).expect("baseline");
            let failing =
                WindowsSessionStore::at_root(root, RoadmapLimits::default()).with_fault(fault);
            assert!(failing.save(&snapshot(2)).is_err(), "{fault:?}");
            assert_eq!(
                healthy
                    .load()
                    .expect("load baseline")
                    .envelope
                    .expect("snapshot")
                    .write_generation,
                1,
                "{fault:?}"
            );
        }
    }

    #[test]
    fn reset_scopes_do_not_delete_unrelated_app_data_or_bookmarks() {
        let directory = TempDir::new().expect("temporary directory");
        let store =
            WindowsSessionStore::at_root(directory.path().join("state"), RoadmapLimits::default());
        store.save(&snapshot(1)).expect("save");
        let unrelated = directory.path().join("logs.txt");
        fs::write(&unrelated, b"keep").expect("unrelated");
        let bookmark = directory
            .path()
            .join("bookmarks")
            .join("v1")
            .join("bookmarks.json");
        fs::create_dir_all(bookmark.parent().expect("bookmark parent")).expect("bookmark root");
        fs::write(&bookmark, b"independent bookmarks").expect("bookmark fixture");
        store
            .reset(SessionResetScope::QuickAccess)
            .expect("reset pins");
        assert!(
            store
                .load()
                .expect("load")
                .envelope
                .expect("snapshot")
                .payload
                .quick_access
                .is_empty()
        );
        store
            .reset(SessionResetScope::Session)
            .expect("reset session");
        assert_eq!(
            store.load().expect("defaults").source,
            SessionLoadSource::Defaults
        );
        assert_eq!(
            fs::read(&bookmark).expect("bookmarks preserved"),
            b"independent bookmarks"
        );
        store.save(&snapshot(2)).expect("save after session reset");
        store
            .reset(SessionResetScope::AllRoadmapState)
            .expect("reset all state");
        assert_eq!(
            fs::read(&bookmark).expect("bookmarks preserved"),
            b"independent bookmarks"
        );
        assert!(unrelated.exists());
    }

    #[test]
    fn merging_store_upserts_only_the_writers_window() {
        let limits = RoadmapLimits::default();
        let directory = TempDir::new().expect("temporary directory");
        let store = MergingSessionStore::new(WindowsSessionStore::at_root(
            directory.path().join("state"),
            limits,
        ));
        store
            .save(&snapshot_with_id(10, 1))
            .expect("save first window");
        store
            .save(&snapshot_with_id(20, 2))
            .expect("save second window");
        let loaded = store.load().expect("load").envelope.expect("envelope");
        assert_eq!(loaded.payload.windows.len(), 2);
        assert_eq!(loaded.payload.windows[0].window_id.get(), 10);
        assert_eq!(loaded.payload.windows[1].window_id.get(), 20);

        store
            .save(&snapshot_with_id(10, 3))
            .expect("update first window");
        let reloaded = store.load().expect("reload").envelope.expect("envelope");
        assert_eq!(reloaded.payload.windows.len(), 2);
        assert_eq!(
            reloaded
                .payload
                .windows
                .last()
                .expect("last")
                .window_id
                .get(),
            10
        );

        store
            .reset(SessionResetScope::Window(PersistedWindowId::new(10)))
            .expect("remove the emptied source window");
        let reloaded = store.load().unwrap().envelope.unwrap();
        assert_eq!(reloaded.payload.windows.len(), 1);
        assert_eq!(reloaded.payload.windows[0].window_id.get(), 20);

        store
            .reset(SessionResetScope::Window(PersistedWindowId::new(20)))
            .expect("remove the last saved window");
        let reloaded = store.load().unwrap().envelope.unwrap();
        assert!(reloaded.payload.windows.is_empty());
    }

    #[test]
    fn invalid_window_is_dropped_without_discarding_siblings() {
        let directory = TempDir::new().expect("temporary directory");
        let store = MergingSessionStore::new(WindowsSessionStore::at_root(
            directory.path().join("state"),
            RoadmapLimits::default(),
        ));
        store.save(&snapshot_with_id(10, 1)).expect("save a");
        store.save(&snapshot_with_id(20, 2)).expect("save b");

        let current = directory.path().join("state").join("session.json");
        let bytes = fs::read(&current).expect("read current");
        let mut value: serde_json::Value = serde_json::from_slice(&bytes).expect("value");
        value["payload"]["windows"][0]["unexpected"] = serde_json::json!(true);
        fs::write(
            &current,
            serde_json::to_vec(&value).expect("tampered bytes"),
        )
        .expect("write tampered current");

        let outcome = store.load().expect("recover");
        assert_eq!(outcome.source, SessionLoadSource::Current);
        let loaded = outcome.envelope.expect("recovered envelope");
        assert_eq!(loaded.payload.windows.len(), 1);
        assert_eq!(loaded.payload.windows[0].window_id.get(), 20);
    }

    #[test]
    fn checksum_mismatch_is_not_salvaged_by_window_recovery() {
        let directory = TempDir::new().expect("temporary directory");
        let store =
            WindowsSessionStore::at_root(directory.path().join("state"), RoadmapLimits::default());
        store.save(&snapshot(1)).expect("baseline");
        store.save(&snapshot(2)).expect("current");
        let bytes = fs::read(store.current_path()).expect("read current");
        let mut value: serde_json::Value = serde_json::from_slice(&bytes).expect("value");
        value["write_generation"] = serde_json::json!(999);
        fs::write(
            store.current_path(),
            serde_json::to_vec(&value).expect("tampered bytes"),
        )
        .expect("write tampered current");

        let loaded = store.load().expect("fall back to backup");
        assert_eq!(loaded.source, SessionLoadSource::LastKnownGood);
        assert_eq!(loaded.rejected_artifacts, 1);
    }

    #[test]
    fn prior_schema_migrates_and_rewrites_current_exactly_once() {
        let directory = TempDir::new().expect("temporary directory");
        let store =
            WindowsSessionStore::at_root(directory.path().join("state"), RoadmapLimits::default());
        fs::create_dir_all(&store.root).expect("state root");
        fs::write(
            store.current_path(),
            include_bytes!("../../explorer-model/src/fixtures/session_v0.json"),
        )
        .expect("legacy state");

        let first = store.load().expect("migrate");
        assert!(first.migration_performed);
        assert_eq!(first.envelope.expect("migrated").write_generation, 8);
        let second = store.load().expect("load rewritten current");
        assert!(!second.migration_performed);
        assert_eq!(second.envelope.expect("current").write_generation, 8);
    }
}
