//! Linux launch coordination: single instance through a Unix socket in
//! `$XDG_RUNTIME_DIR/superexplorer`, per-window presence through `flock`ed files.
//!
//! * The first ordinary process binds `launch.sock` and serves it on a background thread.
//! * Later processes see the socket alive (`is_repeated`) and may forward a tab request,
//!   which the first process queues through [`crate::explorer_intercept`].
//! * Raising another process's window is not possible portably (Wayland forbids it), so
//!   [`activate_existing_window`] reports `false` and a plain repeated launch opens its own
//!   window, like Nautilus does.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, BufRead as _, BufReader, Write as _},
    os::unix::net::{UnixListener, UnixStream},
    path::PathBuf,
    time::Duration,
};

const SOCKET_NAME: &str = "launch.sock";
const TAB_REQUEST_PREFIX: &str = "tab ";
const SOCKET_TIMEOUT: Duration = Duration::from_secs(2);

/// Explicit navigation, Win+E and History requests must create their requested window.
pub const fn should_activate_existing_window(repeated: bool, explicit_target: bool) -> bool {
    repeated && !explicit_target
}

/// Window activation across processes is unavailable on Linux (see module docs).
pub const fn activate_existing_window() -> bool {
    false
}

fn runtime_dir() -> io::Result<PathBuf> {
    let directory = explorer_common::paths::runtime_dir();
    fs::create_dir_all(&directory)?;
    Ok(directory)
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
            || std::env::var_os("EXPLORER_AUTO_CLOSE_MS").is_some()
            || std::env::var_os("SUPEREXPLORER_DISABLE_REPEATED_LAUNCH_DETECTION").is_some()
        {
            Self::Isolated
        } else {
            Self::Ordinary
        }
    }
}

/// Holds the launch socket (first process) for its full UI lifetime.
pub struct LaunchSession {
    socket_path: Option<PathBuf>,
    repeated: bool,
}

impl LaunchSession {
    /// Binds the launch socket, or detects that a live process already owns it.
    ///
    /// # Errors
    ///
    /// Returns the I/O error when the runtime directory or socket cannot be created.
    pub fn acquire() -> io::Result<Self> {
        let socket_path = runtime_dir()?.join(SOCKET_NAME);
        if UnixStream::connect(&socket_path).is_ok() {
            return Ok(Self {
                socket_path: None,
                repeated: true,
            });
        }
        // Nobody answers: any leftover file is a stale socket from a crashed process.
        let _ = fs::remove_file(&socket_path);
        let listener = UnixListener::bind(&socket_path)?;
        std::thread::Builder::new()
            .name("superexplorer-launch".to_owned())
            .spawn(move || serve(&listener))?;
        Ok(Self {
            socket_path: Some(socket_path),
            repeated: false,
        })
    }

    /// Returns whether an earlier ordinary `SuperExplorer` process is alive.
    pub const fn is_repeated(&self) -> bool {
        self.repeated
    }
}

impl Drop for LaunchSession {
    fn drop(&mut self) {
        if let Some(path) = self.socket_path.take() {
            let _ = fs::remove_file(path);
        }
    }
}

fn serve(listener: &UnixListener) {
    for stream in listener.incoming() {
        let Ok(stream) = stream else {
            continue;
        };
        let _ = stream.set_read_timeout(Some(SOCKET_TIMEOUT));
        let mut reader = BufReader::new(&stream);
        let mut line = String::new();
        if reader.read_line(&mut line).is_err() {
            continue;
        }
        let accepted = line
            .trim_end()
            .strip_prefix(TAB_REQUEST_PREFIX)
            .and_then(|json| {
                serde_json::from_str::<crate::explorer_intercept::InterceptedTabRequest>(json).ok()
            })
            .map(|request| {
                crate::explorer_intercept::enqueue_in_process_tab(
                    request.location,
                    request.selected_item,
                );
            })
            .is_some();
        let mut writer = &stream;
        let _ = writer.write_all(if accepted { b"ok\n" } else { b"error\n" });
    }
}

/// Sends one tab request to the running instance and waits for its acknowledgement.
pub(crate) fn forward_tab_request(request: &crate::explorer_intercept::InterceptedTabRequest) -> bool {
    let Ok(json) = serde_json::to_string(request) else {
        return false;
    };
    let Ok(directory) = runtime_dir() else {
        return false;
    };
    let Ok(mut stream) = UnixStream::connect(directory.join(SOCKET_NAME)) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(SOCKET_TIMEOUT));
    let _ = stream.set_write_timeout(Some(SOCKET_TIMEOUT));
    if stream
        .write_all(format!("{TAB_REQUEST_PREFIX}{json}\n").as_bytes())
        .is_err()
    {
        return false;
    }
    let mut reply = String::new();
    BufReader::new(&stream).read_line(&mut reply).is_ok() && reply.trim_end() == "ok"
}

fn window_lock_path(window_id: u64) -> io::Result<PathBuf> {
    Ok(runtime_dir()?.join(format!("window-{window_id}.lock")))
}

/// Holds the per-window presence lock until this process exits.
pub struct WindowPresence {
    _file: File,
}

impl WindowPresence {
    /// Marks one persisted window as running in this process.
    ///
    /// # Errors
    ///
    /// Returns the I/O error when the lock file cannot be created or is held elsewhere.
    pub fn acquire(window_id: u64) -> io::Result<Self> {
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(window_lock_path(window_id)?)?;
        file.try_lock().map_err(io::Error::other)?;
        Ok(Self { _file: file })
    }
}

/// Returns whether another live process currently holds this window's presence lock.
pub fn window_presence_held(window_id: u64) -> bool {
    let Ok(path) = window_lock_path(window_id) else {
        return false;
    };
    let Ok(file) = File::open(path) else {
        return false;
    };
    // Shared probing fails only while an exclusive holder is alive.
    file.try_lock_shared().is_err()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_targets_never_reuse_a_window() {
        assert!(should_activate_existing_window(true, false));
        assert!(!should_activate_existing_window(true, true));
        assert!(!should_activate_existing_window(false, false));
    }

    #[test]
    fn window_presence_is_visible_until_dropped() {
        let window_id = u64::from(std::process::id()) << 20 | 0xabc;
        let presence = WindowPresence::acquire(window_id).expect("presence");
        // `flock` locks are per open file description, so the same process observes them too.
        assert!(window_presence_held(window_id));
        drop(presence);
        assert!(!window_presence_held(window_id));
        let _ = fs::remove_file(window_lock_path(window_id).expect("path"));
    }
}
