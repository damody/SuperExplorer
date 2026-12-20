//! Windows launch classification for File Explorer-style repeated invocations.

use std::{ffi::OsStr, os::windows::ffi::OsStrExt};

use windows::{
    Win32::{
        Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND},
        System::Threading::{CreateMutexW, OpenMutexW, SYNCHRONIZATION_ACCESS_RIGHTS},
    },
    core::PCWSTR,
};

const SESSION_MUTEX_NAME: &str = r"Local\SuperExplorer.LaunchSession.v1";

// Auto-close fixtures can exercise repeated launches with separate markers.
fn fixture_launch_scope() -> Option<String> {
    #[cfg(feature = "uitest-support")]
    {
        std::env::var_os("EXPLORER_AUTO_CLOSE_MS")?;
        let scope = std::env::var("SUPEREXPLORER_UITEST_LAUNCH_SCOPE").ok()?;
        (scope.len() == 32 && scope.bytes().all(|byte| byte.is_ascii_hexdigit())).then_some(scope)
    }
    #[cfg(not(feature = "uitest-support"))]
    None
}

fn scoped_mutex_name(base: &str) -> Vec<u16> {
    let scoped = fixture_launch_scope().map(|scope| format!("{base}.{scope}"));
    OsStr::new(scoped.as_deref().unwrap_or(base))
        .encode_wide()
        .chain(Some(0))
        .collect()
}

/// Explicit navigation, Win+E and History requests must create their requested window.
pub const fn should_activate_existing_window(repeated: bool, explicit_target: bool) -> bool {
    repeated && !explicit_target
}

pub fn activate_existing_window() -> bool {
    find_existing_window().is_some_and(activate_window)
}

/// Finds the existing main window of this exact executable, in desktop Z order.
pub(crate) fn find_existing_window() -> Option<HWND> {
    search_existing_windows(false).0
}

pub(crate) fn find_existing_window_and_peer() -> (Option<HWND>, bool) {
    search_existing_windows(true)
}

fn search_existing_windows(look_for_peer: bool) -> (Option<HWND>, bool) {
    use windows::Win32::{
        Foundation::LPARAM,
        System::Threading::{
            OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
            QueryFullProcessImageNameW,
        },
        UI::WindowsAndMessaging::{
            EnumWindows, GW_OWNER, GetWindow, GetWindowThreadProcessId, IsWindowVisible,
        },
    };
    use windows::core::{BOOL, PWSTR};

    struct Search {
        executable: std::path::PathBuf,
        window: Option<HWND>,
        look_for_peer: bool,
        has_peer: bool,
    }
    // SAFETY: EnumWindows invokes this synchronously while Search is exclusively borrowed.
    #[expect(
        unsafe_code,
        reason = "enumerating and activating a sibling main window requires Win32"
    )]
    unsafe extern "system" fn visit(hwnd: HWND, data: LPARAM) -> BOOL {
        let search = unsafe { &mut *(data.0 as *mut Search) };
        if !unsafe { IsWindowVisible(hwnd) }.as_bool()
            || unsafe { GetWindow(hwnd, GW_OWNER) }.is_ok_and(|owner| !owner.is_invalid())
        {
            return BOOL(1);
        }
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if pid == std::process::id() {
            return BOOL(1);
        }
        let Ok(process) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
        else {
            return BOOL(1);
        };
        let mut buffer = vec![0_u16; 32_768];
        let mut length = buffer.len() as u32;
        let result = unsafe {
            QueryFullProcessImageNameW(
                process,
                PROCESS_NAME_WIN32,
                PWSTR(buffer.as_mut_ptr()),
                &mut length,
            )
        };
        let _ = unsafe { CloseHandle(process) };
        if result.is_ok() {
            let path =
                std::path::PathBuf::from(String::from_utf16_lossy(&buffer[..length as usize]));
            if path
                .to_string_lossy()
                .eq_ignore_ascii_case(&search.executable.to_string_lossy())
            {
                if search.window.is_some() {
                    search.has_peer = true;
                    return BOOL(0);
                }
                search.window = Some(hwnd);
                return BOOL(i32::from(search.look_for_peer));
            }
        }
        BOOL(1)
    }
    let Ok(executable) = std::env::current_exe() else {
        return (None, false);
    };
    let mut search = Search {
        executable,
        window: None,
        look_for_peer,
        has_peer: false,
    };
    // SAFETY: Search and the callback remain live throughout synchronous enumeration.
    #[expect(
        unsafe_code,
        reason = "finding a verified sibling window requires Win32"
    )]
    unsafe {
        let _ = EnumWindows(Some(visit), LPARAM((&raw mut search) as isize));
    }
    (search.window, search.has_peer)
}

pub(crate) fn activate_window(window: HWND) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        IsIconic, SW_RESTORE, SetForegroundWindow, ShowWindow,
    };
    #[expect(
        unsafe_code,
        reason = "restoring and activating a sibling window requires Win32"
    )]
    unsafe {
        if IsIconic(window).as_bool() {
            let _ = ShowWindow(window, SW_RESTORE);
        }
        SetForegroundWindow(window).as_bool()
    }
}

/// Whether this invocation should participate in repeated-launch detection.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LaunchKind {
    /// A normal user launch.
    Ordinary,
    /// A diagnostic, fixture, auto-close, or plugin-development launch.
    Isolated,
}

impl LaunchKind {
    /// Classifies a launch without mutating process state.
    pub fn classify(diagnostics_console: bool, plugin_dlls_present: bool) -> Self {
        if diagnostics_console
            || plugin_dlls_present
            || std::env::var_os("EXPLORER_VISUAL_FIXTURE").is_some()
            || (std::env::var_os("EXPLORER_AUTO_CLOSE_MS").is_some()
                && fixture_launch_scope().is_none())
            || std::env::var_os("SUPEREXPLORER_DISABLE_REPEATED_LAUNCH_DETECTION").is_some()
        {
            Self::Isolated
        } else {
            Self::Ordinary
        }
    }
}

/// Holds this process's named-mutex reference for its full UI lifetime.
pub struct LaunchSession {
    handle: HANDLE,
    repeated: bool,
}

impl LaunchSession {
    /// Opens or creates the login-session-scoped launch marker.
    ///
    /// # Errors
    ///
    /// Returns the Windows error reported when the named mutex cannot be opened
    /// or created.
    pub fn acquire() -> windows::core::Result<Self> {
        let name = scoped_mutex_name(SESSION_MUTEX_NAME);
        // SAFETY: `name` is a live, NUL-terminated UTF-16 buffer for the duration
        // of the call. The default security descriptor and non-owning mutex mode
        // require no additional pointer lifetimes.
        #[expect(
            unsafe_code,
            reason = "creating the login-session launch marker requires Win32 CreateMutexW"
        )]
        let handle = unsafe { CreateMutexW(None, false, PCWSTR(name.as_ptr()))? };
        // SAFETY: GetLastError has no parameters and reads this thread's last-error value.
        #[expect(
            unsafe_code,
            reason = "detecting whether CreateMutexW opened an existing marker requires GetLastError"
        )]
        let repeated = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
        Ok(Self { handle, repeated })
    }

    /// Returns whether an earlier ordinary `SuperExplorer` process is alive.
    pub const fn is_repeated(&self) -> bool {
        self.repeated
    }
}

/// Holds the per-window presence marker until this process exits.
pub struct WindowPresence {
    handle: HANDLE,
}

impl WindowPresence {
    /// Marks one persisted window as running in this process.
    ///
    /// # Errors
    ///
    /// Returns the Windows error when the named mutex cannot be created.
    pub fn acquire(window_id: u64) -> windows::core::Result<Self> {
        let name = window_presence_name(window_id);
        // SAFETY: `name` is a live, NUL-terminated UTF-16 buffer. The mutex is
        // not initially owned; the handle itself is the presence marker.
        #[expect(
            unsafe_code,
            reason = "marking a live Explorer window requires Win32 CreateMutexW"
        )]
        let handle = unsafe { CreateMutexW(None, false, PCWSTR(name.as_ptr()))? };
        Ok(Self { handle })
    }
}

impl Drop for WindowPresence {
    fn drop(&mut self) {
        // SAFETY: `handle` is the valid handle returned by CreateMutexW and is
        // closed exactly once by this guard.
        #[expect(
            unsafe_code,
            reason = "releasing the Win32 window presence handle requires CloseHandle"
        )]
        let _ = unsafe { CloseHandle(self.handle) };
    }
}

/// Returns whether another live process currently holds this window's presence marker.
pub fn window_presence_held(window_id: u64) -> bool {
    let name = window_presence_name(window_id);
    // SAFETY: `name` is a live, NUL-terminated UTF-16 buffer. A successful open
    // only proves the mutex exists; the handle is closed immediately.
    #[expect(
        unsafe_code,
        reason = "checking a live Explorer window requires Win32 OpenMutexW"
    )]
    let Ok(handle) = (unsafe {
        OpenMutexW(
            SYNCHRONIZATION_ACCESS_RIGHTS(0x0010_0000),
            false,
            PCWSTR(name.as_ptr()),
        )
    }) else {
        return false;
    };
    // SAFETY: `handle` was just opened and is closed exactly once here.
    #[expect(
        unsafe_code,
        reason = "releasing the probed window presence handle requires CloseHandle"
    )]
    let _ = unsafe { CloseHandle(handle) };
    true
}

fn window_presence_name(window_id: u64) -> Vec<u16> {
    scoped_mutex_name(&format!(r"Local\SuperExplorer.Window.{window_id}"))
}

impl Drop for LaunchSession {
    fn drop(&mut self) {
        // SAFETY: `handle` is the valid handle returned by CreateMutexW and is
        // closed exactly once by this guard.
        #[expect(
            unsafe_code,
            reason = "releasing the Win32 launch marker handle requires CloseHandle"
        )]
        let _ = unsafe { CloseHandle(self.handle) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_repeat_activates_existing_tabs_but_explicit_launches_do_not() {
        assert!(should_activate_existing_window(true, false));
        assert!(!should_activate_existing_window(false, false));
        assert!(!should_activate_existing_window(true, true));
        assert!(!should_activate_existing_window(false, true));
    }

    #[test]
    fn plugin_development_launch_is_isolated() {
        assert_eq!(LaunchKind::classify(false, true), LaunchKind::Isolated);
        assert_eq!(LaunchKind::classify(true, false), LaunchKind::Isolated);
    }

    #[test]
    fn ordinary_launch_has_no_plugin_override() {
        if std::env::var_os("EXPLORER_VISUAL_FIXTURE").is_none()
            && std::env::var_os("EXPLORER_AUTO_CLOSE_MS").is_none()
            && std::env::var_os("SUPEREXPLORER_DISABLE_REPEATED_LAUNCH_DETECTION").is_none()
        {
            assert_eq!(LaunchKind::classify(false, false), LaunchKind::Ordinary);
        }
    }

    #[test]
    fn second_mutex_guard_observes_existing_process_marker() {
        let first = LaunchSession::acquire().expect("first launch marker");
        let second = LaunchSession::acquire().expect("second launch marker");
        assert!(first.is_repeated() || second.is_repeated());
        assert!(second.is_repeated());
    }
}
