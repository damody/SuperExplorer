//! Dual-layer File Explorer launch interception while SuperExplorer is running.
//!
//! Layer 1 registers a temporary user-scoped `Directory\shell` verb in
//! `HKCU\Software\Classes\Directory\shell` so `ShellExecute("open", "<folder>")`
//! from external applications invokes `SuperExplorer.exe --open-in-tab "<folder>"`
//! directly with zero window flash, and restores the prior registry state on exit.
//!
//! Layer 2 runs a background `SetWinEventHook` + `IShellWindows` STA observer that
//! captures direct `explorer.exe` launches (such as `SHOpenFolderAndSelectItems` or
//! `explorer.exe /select,"<file>"`), extracts both the folder location and any
//! selected item, closes the transient Explorer window, and opens a new tab in the
//! active `SuperExplorer` window with the target item selected.

#![expect(
    unsafe_code,
    reason = "Directory\\shell verb registration and mutex coordination use Win32 APIs"
)]

use std::{
    collections::VecDeque,
    env, fs,
    io::Read as _,
    os::windows::fs::OpenOptionsExt as _,
    path::{Path, PathBuf},
    sync::{
        Mutex, OnceLock, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, SystemTime},
};

use explorer_model::LocationDescriptor;
use explorer_shell_win::InterceptedExplorerEvent;
use explorer_ui::InterceptedTabEvent;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use windows::{
    Win32::{
        Foundation::{CloseHandle, ERROR_SUCCESS, GENERIC_READ, WAIT_ABANDONED, WAIT_OBJECT_0, WIN32_ERROR},
        Storage::FileSystem::{DELETE, FILE_FLAG_DELETE_ON_CLOSE},
        System::{
            Registry::{
                HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ,
                REG_VALUE_TYPE, RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegDeleteValueW,
                RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
            },
            Threading::{CreateMutexW, INFINITE, ReleaseMutex, WaitForSingleObject},
        },
    },
    core::PCWSTR,
};

const INTERCEPT_OWNER_MUTEX: &str = "Local\\SuperExplorer.ExplorerInterceptOwner.v1";
const DIRECTORY_SHELL_SUBKEY: &str = r"Software\Classes\Directory\shell";
const SUPEREXPLORER_VERB_NAME: &str = "SuperExplorerOpen";
const SUPEREXPLORER_BACKUP_VALUE: &str = "SuperExplorerBackupDefault";
const BACKGROUND_TAB_CLAIM_INTERVAL: Duration = Duration::from_millis(300);

static IN_PROCESS_QUEUE: OnceLock<Mutex<VecDeque<InterceptedTabEvent>>> = OnceLock::new();
static STOPPED: AtomicBool = AtomicBool::new(false);
static STARTED: OnceLock<Mutex<bool>> = OnceLock::new();
/// Serializes verb registration against shutdown so the owner thread cannot
/// re-register after [`stop_explorer_intercept`] restored the prior default.
static REGISTRATION: Mutex<()> = Mutex::new(());

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct InterceptedTabRequest {
    pub location: LocationDescriptor,
    pub selected_item: Option<LocationDescriptor>,
    #[serde(default)]
    reuse_matching_tab: bool,
    #[serde(default)]
    prefer_existing_tab_across_windows: bool,
}

fn in_process_queue() -> &'static Mutex<VecDeque<InterceptedTabEvent>> {
    IN_PROCESS_QUEUE.get_or_init(|| Mutex::new(VecDeque::new()))
}

/// Enqueues a new tab request inside the running `SuperExplorer` process.
///
/// The window that drains the request opens the tab and then brings itself to
/// the foreground (see [`activate_window_for_intercepted_tabs`]), so the
/// activated window is always the one showing the requested folder.
pub fn enqueue_in_process_tab(
    location: LocationDescriptor,
    selected_item: Option<LocationDescriptor>,
) {
    push_in_process_event(InterceptedTabEvent::Open {
        request_id: None,
        location,
        select_item: selected_item,
    });
}

/// Enqueues what the live File Explorer interceptor reported: a tab to open,
/// or the late `/select` target of a tab it already delivered.
fn enqueue_intercepted_event(event: InterceptedExplorerEvent) {
    push_in_process_event(match event {
        InterceptedExplorerEvent::Tab { request_id, tab } => InterceptedTabEvent::Open {
            request_id: Some(request_id),
            location: tab.location,
            select_item: tab.selected_item,
        },
        InterceptedExplorerEvent::LateSelection {
            request_id,
            location,
            item,
        } => InterceptedTabEvent::LateSelection {
            request_id,
            location,
            item,
        },
    });
}

fn push_in_process_event(event: InterceptedTabEvent) {
    if let Ok(mut queue) = in_process_queue().lock() {
        queue.push_back(event);
    }
}

/// Forwards a tab request from a secondary CLI invocation to the running `SuperExplorer`
/// instance if one has a live window.
pub fn forward_tab_to_running_instance(
    location: LocationDescriptor,
    selected_item: Option<LocationDescriptor>,
) -> bool {
    forward_to_running_instance(InterceptedTabRequest {
        location,
        selected_item,
        reuse_matching_tab: false,
        prefer_existing_tab_across_windows: false,
    })
}

pub fn forward_reusing_tab(
    location: LocationDescriptor,
    selected_item: Option<LocationDescriptor>,
) -> bool {
    forward_to_running_instance(InterceptedTabRequest {
        location,
        selected_item,
        reuse_matching_tab: true,
        prefer_existing_tab_across_windows: false,
    })
}

fn forward_to_running_instance(mut request: InterceptedTabRequest) -> bool {
    let (window, has_peer) = if request.reuse_matching_tab {
        crate::launch_coordination::find_existing_window_and_peer()
    } else {
        (crate::launch_coordination::find_existing_window(), false)
    };
    let Some(window) = window else {
        return false;
    };
    request.prefer_existing_tab_across_windows = has_peer;
    // This process was started by the shell for the user's own action, so it may
    // hand its foreground right to the running instance that opens the tab.
    let _ = unsafe {
        windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(
            u32::MAX, // ASFW_ANY
        )
    };
    let dir = intercept_queue_dir();
    if !write_queued_tab_request(&dir, &request) {
        return false;
    }
    // Windows can deny activation to a background caller. The running app's
    // queue still accepts the selection and its window can try activation again.
    if !has_peer {
        let _ = crate::launch_coordination::activate_window(window);
    }
    true
}

/// Drains both in-process and cross-process intercepted tab requests for the GPUI
/// service pump of the window `window_hwnd`.
///
/// Every window pumps this source; only the main window drains while it is
/// alive, so requests do not land in an arbitrary background window. The
/// window that took a request activates itself after opening the tabs through
/// [`activate_window_for_intercepted_tabs`].
pub fn drain_intercepted_tabs(window_hwnd: u64) -> Vec<InterceptedTabEvent> {
    let main = crate::explorer_handoff::main_hwnd();
    if main != 0 && main != window_hwnd && is_live_window(main) {
        return Vec::new();
    }
    let mut out = Vec::new();
    if let Ok(mut queue) = in_process_queue().lock() {
        out.extend(queue.drain(..));
    }
    for request in drain_queued_tab_files(&intercept_queue_dir(), SystemTime::now(), |location| {
        crate::explorer_handoff::live_window_has_tab(window_hwnd, location)
    }) {
        out.push(request.into_event());
    }
    out
}

impl InterceptedTabRequest {
    fn into_event(self) -> InterceptedTabEvent {
        if self.reuse_matching_tab {
            InterceptedTabEvent::OpenOrReuse {
                location: self.location,
                select_item: self.selected_item,
            }
        } else {
            InterceptedTabEvent::Open {
                request_id: None,
                location: self.location,
                select_item: self.selected_item,
            }
        }
    }
}

/// Brings `window_hwnd` to the foreground after it opened intercepted tabs.
///
/// Runs on a worker thread: lifting the foreground lock joins the input queue
/// of the foreground thread, usually the `explorer.exe` thread whose window was
/// just intercepted, and the GPUI thread must never wait on that.
pub fn activate_window_for_intercepted_tabs(window_hwnd: u64) {
    crate::win_e_hotkey::activate_hwnd_in_background(window_hwnd);
}

fn is_live_window(hwnd: u64) -> bool {
    use windows::Win32::{Foundation::HWND, UI::WindowsAndMessaging::IsWindow};
    unsafe { IsWindow(Some(HWND(hwnd as *mut std::ffi::c_void))) }.as_bool()
}

/// Parses an `--open-in-tab` argument or `/select,<path>` target into a folder
/// [`LocationDescriptor`] and an optional item to select.
pub fn resolve_open_in_tab_request(raw: &str) -> (LocationDescriptor, Option<LocationDescriptor>) {
    let trimmed = raw.trim().trim_matches('"').trim();
    if trimmed.is_empty() {
        return (
            LocationDescriptor::ParsingName("shell:MyComputerFolder".to_owned()),
            None,
        );
    }
    if let Some(rest) = strip_select_prefix(trimmed) {
        let item_raw = rest.trim().trim_matches('"').trim();
        if !item_raw.is_empty() {
            let item_path = PathBuf::from(item_raw);
            if let Some(parent) = item_path.parent().filter(|p| !p.as_os_str().is_empty()) {
                return (
                    LocationDescriptor::file_system(parent.to_path_buf()),
                    Some(LocationDescriptor::file_system(item_path)),
                );
            }
        }
    }
    let descriptor = explorer_shell_win::descriptor_from_explorer_path(trimmed);
    if let LocationDescriptor::FileSystem(path) = &descriptor
        && fs::metadata(path).is_ok_and(|meta| meta.is_file())
        && let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty())
    {
        return (
            LocationDescriptor::file_system(parent.to_path_buf()),
            Some(LocationDescriptor::file_system(path.clone())),
        );
    }
    (descriptor, None)
}

fn strip_select_prefix(value: &str) -> Option<&str> {
    let prefixes = ["/select,", "-select,"];
    for prefix in prefixes {
        // Compare as bytes: the argument may start with multi-byte characters
        // (e.g. a CJK path), so slicing the str at prefix.len() can split a char.
        if value
            .as_bytes()
            .get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix.as_bytes()))
        {
            // The matched head is pure ASCII, so prefix.len() is a char boundary.
            return Some(&value[prefix.len()..]);
        }
    }
    None
}

/// Starts both layers of File Explorer interception for the lifetime of this process.
pub fn start_explorer_intercept() {
    let started = STARTED.get_or_init(|| Mutex::new(false));
    let Ok(mut guard) = started.lock() else {
        return;
    };
    if *guard {
        return;
    }
    *guard = true;
    drop(guard);
    STOPPED.store(false, Ordering::Release);
    register_while_running();
    thread::Builder::new()
        .name("superexplorer-explorer-intercept".into())
        .spawn(intercept_owner_loop)
        .ok();
}

/// Stops File Explorer interception and restores the `HKCU\Software\Classes\Directory\shell`
/// default verb.
///
/// Must run from GPUI's quit callback: the Windows platform ends `run` with
/// `ExitProcess`, so code placed after the GPUI run loop never executes.
/// Only the process that started interception touches the registry, so a
/// fixture or failed launch cannot remove another instance's verb.
pub fn stop_explorer_intercept() {
    let _registration = REGISTRATION.lock().unwrap_or_else(PoisonError::into_inner);
    STOPPED.store(true, Ordering::Release);
    let was_started = STARTED
        .get()
        .and_then(|guard| guard.lock().ok())
        .is_some_and(|mut started| std::mem::replace(&mut *started, false));
    if was_started {
        unregister_directory_shell_verb();
    }
}

/// Handles an `--open-in-tab` launch that no live `SuperExplorer` window can take.
///
/// The `Directory\shell` verb outlived its owner (crash, forced termination or
/// sign-out). File Explorer is restored as the folder handler first, so later
/// folder opens stop reaching `SuperExplorer` and `explorer.exe` cannot route
/// this folder back through the stale verb into a launch loop.
///
/// # Errors
///
/// Returns the error from spawning `explorer.exe`.
pub fn open_in_file_explorer_after_stale_verb(raw: &str) -> std::io::Result<()> {
    unregister_directory_shell_verb();
    let explorer = env::var_os("WINDIR").map_or_else(
        || PathBuf::from("explorer.exe"),
        |dir| PathBuf::from(dir).join("explorer.exe"),
    );
    std::process::Command::new(explorer)
        .arg(raw.trim().trim_matches('"'))
        .spawn()
        .map(drop)
}

fn register_while_running() {
    let _registration = REGISTRATION.lock().unwrap_or_else(PoisonError::into_inner);
    if STOPPED.load(Ordering::Acquire) {
        return;
    }
    if let Ok(exe) = env::current_exe() {
        register_directory_shell_verb(&exe);
    }
}

fn intercept_owner_loop() {
    let wide: Vec<u16> = INTERCEPT_OWNER_MUTEX.encode_utf16().chain([0]).collect();
    let Ok(mutex) = (unsafe { CreateMutexW(None, false, PCWSTR(wide.as_ptr())) }) else {
        return;
    };
    loop {
        if STOPPED.load(Ordering::Acquire) {
            break;
        }
        let wait = unsafe { WaitForSingleObject(mutex, INFINITE) };
        if wait != WAIT_OBJECT_0 && wait != WAIT_ABANDONED {
            break;
        }
        if STOPPED.load(Ordering::Acquire) {
            let _ = unsafe { ReleaseMutex(mutex) };
            break;
        }
        register_while_running();
        explorer_shell_win::run_live_explorer_interceptor(
            || STOPPED.load(Ordering::Acquire),
            crate::explorer_handoff::is_handoff_in_progress,
            enqueue_intercepted_event,
        );
        let _ = unsafe { ReleaseMutex(mutex) };
        if STOPPED.load(Ordering::Acquire) {
            break;
        }
        thread::sleep(Duration::from_millis(250));
    }
    let _ = unsafe { CloseHandle(mutex) };
}

pub(crate) fn format_open_in_tab_command(exe: &Path) -> String {
    format!("\"{}\" --open-in-tab \"%1\"", exe.display())
}

fn register_directory_shell_verb(exe: &Path) {
    let command = format_open_in_tab_command(exe);
    let command_subkey = format!(r"{DIRECTORY_SHELL_SUBKEY}\{SUPEREXPLORER_VERB_NAME}\command");
    let cmd_key = match create_hkcu_key(&command_subkey) {
        Ok(key) => key,
        Err(status) => return report_registration_failure("create verb command key", status),
    };
    if let Err(status) = set_reg_sz(cmd_key, None, &command) {
        report_registration_failure("write verb command", status);
    }
    let _ = unsafe { RegCloseKey(cmd_key) };

    let shell_key = match create_hkcu_key(DIRECTORY_SHELL_SUBKEY) {
        Ok(key) => key,
        Err(status) => return report_registration_failure("open Directory\\shell key", status),
    };
    let current_default = query_reg_sz(shell_key, None).unwrap_or_default();
    if current_default != SUPEREXPLORER_VERB_NAME {
        let _ = set_reg_sz(
            shell_key,
            Some(SUPEREXPLORER_BACKUP_VALUE),
            &current_default,
        );
    }
    if let Err(status) = set_reg_sz(shell_key, None, SUPEREXPLORER_VERB_NAME) {
        report_registration_failure("set default folder verb", status);
    }
    let _ = unsafe { RegCloseKey(shell_key) };
}

fn report_registration_failure(step: &str, status: WIN32_ERROR) {
    let error = windows::core::Error::from(status.to_hresult());
    explorer_common::record_process_error_message(
        explorer_common::ErrorSeverity::Warning,
        "explorer_intercept",
        "register_directory_shell_verb",
        &format!("{step} failed: {error}"),
        Some(file!()),
    );
}

fn unregister_directory_shell_verb() {
    if let Some(shell_key) = open_hkcu_key_rw(DIRECTORY_SHELL_SUBKEY) {
        let current_default = query_reg_sz(shell_key, None).unwrap_or_default();
        let backup = query_reg_sz(shell_key, Some(SUPEREXPLORER_BACKUP_VALUE));
        if current_default == SUPEREXPLORER_VERB_NAME {
            match backup.as_deref() {
                Some(prior) if !prior.is_empty() && prior != SUPEREXPLORER_VERB_NAME => {
                    let _ = set_reg_sz(shell_key, None, prior);
                }
                _ => {
                    let _ = delete_reg_value(shell_key, None);
                }
            }
        }
        let _ = delete_reg_value(shell_key, Some(SUPEREXPLORER_BACKUP_VALUE));
        let verb_wide: Vec<u16> = SUPEREXPLORER_VERB_NAME.encode_utf16().chain([0]).collect();
        let _ = unsafe { RegDeleteTreeW(shell_key, PCWSTR(verb_wide.as_ptr())) };
        let _ = unsafe { RegCloseKey(shell_key) };
    }
}

fn create_hkcu_key(subkey: &str) -> Result<HKEY, WIN32_ERROR> {
    let wide: Vec<u16> = subkey.encode_utf16().chain([0]).collect();
    let mut key = HKEY::default();
    let status = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(wide.as_ptr()),
            Some(0),
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_READ | KEY_WRITE,
            None,
            &raw mut key,
            None,
        )
    };
    if status == ERROR_SUCCESS {
        Ok(key)
    } else {
        Err(status)
    }
}

fn open_hkcu_key_rw(subkey: &str) -> Option<HKEY> {
    let wide: Vec<u16> = subkey.encode_utf16().chain([0]).collect();
    let mut key = HKEY::default();
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(wide.as_ptr()),
            Some(0),
            KEY_READ | KEY_WRITE,
            &raw mut key,
        )
    };
    (status == ERROR_SUCCESS).then_some(key)
}

fn query_reg_sz(key: HKEY, name: Option<&str>) -> Option<String> {
    let wide: Option<Vec<u16>> = name.map(|value| value.encode_utf16().chain([0]).collect());
    let name_ptr = wide
        .as_ref()
        .map_or(PCWSTR::null(), |buf| PCWSTR(buf.as_ptr()));
    let mut kind = REG_VALUE_TYPE::default();
    let mut byte_len = 0_u32;
    let status = unsafe {
        RegQueryValueExW(
            key,
            name_ptr,
            None,
            Some(&raw mut kind),
            None,
            Some(&raw mut byte_len),
        )
    };
    if status != ERROR_SUCCESS || kind != REG_SZ || byte_len == 0 {
        return None;
    }
    let mut buffer = vec![0_u8; byte_len as usize];
    let status = unsafe {
        RegQueryValueExW(
            key,
            name_ptr,
            None,
            Some(&raw mut kind),
            Some(buffer.as_mut_ptr()),
            Some(&raw mut byte_len),
        )
    };
    if status != ERROR_SUCCESS {
        return None;
    }
    let u16_len = (byte_len as usize) / 2;
    let wide_slice = unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast::<u16>(), u16_len) };
    let trimmed_len = wide_slice
        .iter()
        .position(|&ch| ch == 0)
        .unwrap_or(wide_slice.len());
    Some(String::from_utf16_lossy(&wide_slice[..trimmed_len]))
}

fn set_reg_sz(key: HKEY, name: Option<&str>, value: &str) -> Result<(), WIN32_ERROR> {
    let name_wide: Option<Vec<u16>> = name.map(|n| n.encode_utf16().chain([0]).collect());
    let name_ptr = name_wide
        .as_ref()
        .map_or(PCWSTR::null(), |buf| PCWSTR(buf.as_ptr()));
    let value_wide: Vec<u16> = value.encode_utf16().chain([0]).collect();
    let bytes = unsafe {
        std::slice::from_raw_parts(value_wide.as_ptr().cast::<u8>(), value_wide.len() * 2)
    };
    let status = unsafe { RegSetValueExW(key, name_ptr, Some(0), REG_SZ, Some(bytes)) };
    if status == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(status)
    }
}

fn delete_reg_value(key: HKEY, name: Option<&str>) -> bool {
    let name_wide: Option<Vec<u16>> = name.map(|n| n.encode_utf16().chain([0]).collect());
    let name_ptr = name_wide
        .as_ref()
        .map_or(PCWSTR::null(), |buf| PCWSTR(buf.as_ptr()));
    let status = unsafe { RegDeleteValueW(key, name_ptr) };
    status == ERROR_SUCCESS
}

fn intercept_queue_dir() -> PathBuf {
    env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(env::temp_dir)
        .join("SuperExplorer")
        .join("intercept-tabs")
}

fn write_queued_tab_request(dir: &Path, request: &InterceptedTabRequest) -> bool {
    if fs::create_dir_all(dir).is_err() {
        return false;
    }
    let Ok(bytes) = serde_json::to_vec(request) else {
        return false;
    };
    let id = Uuid::new_v4();
    let tmp_path = dir.join(format!("req-{id}.tmp"));
    let final_path = dir.join(format!("req-{id}.json"));
    if fs::write(&tmp_path, bytes).is_err() {
        return false;
    }
    if fs::rename(&tmp_path, &final_path).is_err() {
        let _ = fs::remove_file(&tmp_path);
        return false;
    }
    true
}

fn drain_queued_tab_files(
    dir: &Path,
    now: SystemTime,
    has_open_tab: impl Fn(&LocationDescriptor) -> bool,
) -> Vec<InterceptedTabRequest> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
        })
        .collect::<Vec<_>>();
    files.sort();
    let mut out = Vec::new();
    for path in files {
        let age = fs::metadata(&path)
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|modified| now.duration_since(modified).ok());
        if age.is_some_and(|age| age < BACKGROUND_TAB_CLAIM_INTERVAL)
            && let Ok(raw) = fs::read_to_string(&path)
            && let Ok(request) = serde_json::from_str::<InterceptedTabRequest>(&raw)
            && request.prefer_existing_tab_across_windows
            && !has_open_tab(&request.location)
        {
            continue;
        }
        // An exclusive delete-on-close handle makes delivery a single claim,
        // even when two processes have already enumerated the same file.
        let Ok(mut claimed) = fs::OpenOptions::new()
            .access_mode(GENERIC_READ.0 | DELETE.0)
            .share_mode(0)
            .custom_flags(FILE_FLAG_DELETE_ON_CLOSE.0)
            .open(&path)
        else {
            continue;
        };
        let mut raw = String::new();
        if claimed.read_to_string(&mut raw).is_ok()
            && let Ok(request) = serde_json::from_str::<InterceptedTabRequest>(&raw)
        {
            out.push(request);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_windows_deliver_each_queued_selection_once() {
        const REQUESTS: usize = 32;
        const WINDOWS: usize = 4;
        let directory = tempfile::tempdir().unwrap();
        let expected: Vec<_> = (0..REQUESTS)
            .map(|index| InterceptedTabRequest {
                location: LocationDescriptor::file_system(r"D:\Downloads"),
                selected_item: Some(LocationDescriptor::file_system(format!(
                    r"D:\Downloads\報告 {index}.txt"
                ))),
                reuse_matching_tab: true,
                prefer_existing_tab_across_windows: false,
            })
            .collect();
        for request in &expected {
            assert!(write_queued_tab_request(directory.path(), request));
        }
        let ready = std::sync::Barrier::new(WINDOWS);
        let choices = thread::scope(|scope| {
            let readers: Vec<_> = (0..WINDOWS)
                .map(|_| {
                    scope.spawn(|| {
                        ready.wait();
                        drain_queued_tab_files(directory.path(), SystemTime::now(), |_| false)
                    })
                })
                .collect();
            readers
                .into_iter()
                .flat_map(|reader| reader.join().unwrap())
                .collect::<Vec<_>>()
        });
        let mut deliveries = choices;
        deliveries.extend(drain_queued_tab_files(directory.path(), SystemTime::now(), |_| false));
        assert_eq!(deliveries.len(), expected.len());
        assert!(expected.iter().all(|request| deliveries.contains(request)));
        assert!(drain_queued_tab_files(directory.path(), SystemTime::now(), |_| false).is_empty());
    }

    #[test]
    fn background_matching_tab_takes_priority_and_unmatched_requests_still_open() {
        let directory = tempfile::tempdir().unwrap();
        let request = InterceptedTabRequest {
            location: LocationDescriptor::file_system(r"D:\下載"),
            selected_item: Some(LocationDescriptor::file_system(r"D:\下載\報告.txt")),
            reuse_matching_tab: true,
            prefer_existing_tab_across_windows: true,
        };
        assert!(write_queued_tab_request(directory.path(), &request));
        let request_path = fs::read_dir(directory.path()).unwrap().next().unwrap().unwrap().path();
        let written = request_path.metadata().unwrap().modified().unwrap();
        assert!(drain_queued_tab_files(directory.path(), written, |_| false).is_empty());
        let reused = drain_queued_tab_files(directory.path(), written, |location| {
            location == &request.location
        });
        assert_eq!(reused, vec![request.clone()]);

        assert!(write_queued_tab_request(directory.path(), &request));
        let fallback = drain_queued_tab_files(
            directory.path(),
            SystemTime::now() + BACKGROUND_TAB_CLAIM_INTERVAL,
            |_| false,
        );
        assert_eq!(fallback, vec![request]);
    }

    #[test]
    fn resolve_open_in_tab_request_parses_folders_and_select_targets() {
        let (folder, selected) = resolve_open_in_tab_request(r"D:\SuperExplorer\crates");
        assert_eq!(
            folder,
            LocationDescriptor::file_system(r"D:\SuperExplorer\crates")
        );
        assert_eq!(selected, None);

        let (folder, selected) =
            resolve_open_in_tab_request(r#"/select,"D:\SuperExplorer\Cargo.toml""#);
        assert_eq!(folder, LocationDescriptor::file_system(r"D:\SuperExplorer"));
        assert_eq!(
            selected,
            Some(LocationDescriptor::file_system(
                r"D:\SuperExplorer\Cargo.toml"
            ))
        );
    }

    #[test]
    fn strip_select_prefix_handles_multibyte_input_without_panicking() {
        // '人' spans bytes 6..9, so slicing at the 8-byte prefix length used to panic.
        assert_eq!(strip_select_prefix("D:\\ab人工智慧"), None);
        assert_eq!(strip_select_prefix("人"), None);
        assert_eq!(
            strip_select_prefix("/SELECT,D:\\人\\a.txt"),
            Some("D:\\人\\a.txt")
        );
        assert_eq!(strip_select_prefix("-select,人"), Some("人"));
    }

    #[test]
    fn queued_tab_files_round_trip_and_delete() {
        let temp = tempfile::tempdir().expect("tempdir");
        let first = InterceptedTabRequest {
            location: LocationDescriptor::file_system(r"D:\SuperExplorer"),
            selected_item: Some(LocationDescriptor::file_system(
                r"D:\SuperExplorer\Cargo.toml",
            )),
            reuse_matching_tab: true,
            prefer_existing_tab_across_windows: false,
        };
        assert!(write_queued_tab_request(temp.path(), &first));
        let drained = drain_queued_tab_files(temp.path(), SystemTime::now(), |_| false);
        assert_eq!(drained, vec![first.clone()]);
        assert!(matches!(
            first.clone().into_event(),
            InterceptedTabEvent::OpenOrReuse { .. }
        ));
        let mut old_wire_format = serde_json::to_value(first).unwrap();
        old_wire_format
            .as_object_mut()
            .unwrap()
            .remove("reuse_matching_tab");
        let old_request: InterceptedTabRequest = serde_json::from_value(old_wire_format).unwrap();
        assert!(matches!(
            old_request.into_event(),
            InterceptedTabEvent::Open { .. }
        ));
        assert!(drain_queued_tab_files(temp.path(), SystemTime::now(), |_| false).is_empty());
    }

    #[test]
    fn format_open_in_tab_command_quotes_executable_and_placeholder() {
        let cmd = format_open_in_tab_command(Path::new(
            r"C:\Program Files\SuperExplorer\SuperExplorer.exe",
        ));
        assert_eq!(
            cmd,
            r#""C:\Program Files\SuperExplorer\SuperExplorer.exe" --open-in-tab "%1""#
        );
    }
}
