//! Linux counterpart of the File Explorer interception module.
//!
//! There is no `explorer.exe` to intercept. What remains is the tab hand-over between
//! `SuperExplorer` processes: a second `SuperExplorer <folder>` invocation forwards the folder to
//! the running instance through the `$XDG_RUNTIME_DIR` socket owned by
//! [`crate::launch_coordination`], and the main window drains the queue like on Windows.

use std::{
    collections::VecDeque,
    fs,
    path::PathBuf,
    sync::{Mutex, OnceLock},
};

use explorer_model::LocationDescriptor;
use explorer_ui::InterceptedTabEvent;
use serde::{Deserialize, Serialize};

static IN_PROCESS_QUEUE: OnceLock<Mutex<VecDeque<InterceptedTabRequest>>> = OnceLock::new();

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct InterceptedTabRequest {
    pub location: LocationDescriptor,
    pub selected_item: Option<LocationDescriptor>,
}

fn in_process_queue() -> &'static Mutex<VecDeque<InterceptedTabRequest>> {
    IN_PROCESS_QUEUE.get_or_init(|| Mutex::new(VecDeque::new()))
}

/// Enqueues a new tab request inside this `SuperExplorer` process.
pub fn enqueue_in_process_tab(
    location: LocationDescriptor,
    selected_item: Option<LocationDescriptor>,
) {
    if let Ok(mut queue) = in_process_queue().lock() {
        queue.push_back(InterceptedTabRequest {
            location,
            selected_item,
        });
    }
}

/// Sends the request to the running instance's launch socket.
pub fn forward_tab_to_running_instance(
    location: LocationDescriptor,
    selected_item: Option<LocationDescriptor>,
) -> bool {
    crate::launch_coordination::forward_tab_request(&InterceptedTabRequest {
        location,
        selected_item,
    })
}

/// Drains queued tab requests for the GPUI service pump of any window. Linux has no global
/// main-window handle, so the first pumping window takes them.
pub fn drain_intercepted_tabs(_window_hwnd: u64) -> Vec<InterceptedTabEvent> {
    let Ok(mut queue) = in_process_queue().lock() else {
        return Vec::new();
    };
    queue
        .drain(..)
        .map(|request| InterceptedTabEvent::Open {
            request_id: None,
            location: request.location,
            select_item: request.selected_item,
        })
        .collect()
}

/// Window activation from another process is not available on Linux, so this is a no-op.
pub const fn activate_window_for_intercepted_tabs(_window_hwnd: u64) {}

/// Parses a command-line target into a folder and an optional item to select. A file opens
/// its parent folder with the file selected; an empty target opens the home folder.
pub fn resolve_open_in_tab_request(raw: &str) -> (LocationDescriptor, Option<LocationDescriptor>) {
    let trimmed = raw.trim().trim_matches('"').trim();
    let trimmed = trimmed.strip_prefix("file://").unwrap_or(trimmed);
    if trimmed.is_empty() {
        let home = std::env::var_os("HOME").map_or_else(|| PathBuf::from("/"), PathBuf::from);
        return (LocationDescriptor::file_system(home), None);
    }
    let path = std::path::absolute(trimmed).unwrap_or_else(|_| PathBuf::from(trimmed));
    if fs::metadata(&path).is_ok_and(|meta| meta.is_file())
        && let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty())
    {
        return (
            LocationDescriptor::file_system(parent.to_path_buf()),
            Some(LocationDescriptor::file_system(path)),
        );
    }
    (LocationDescriptor::file_system(path), None)
}

pub const fn start_explorer_intercept() {}

pub const fn stop_explorer_intercept() {}

/// # Errors
///
/// Never fails: Linux has no stale File Explorer verb to redirect.
pub const fn open_in_file_explorer_after_stale_verb(_raw: &str) -> std::io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_targets_open_their_parent_with_the_file_selected() {
        let root = tempfile::tempdir().expect("temp dir");
        let file = root.path().join("a.txt");
        fs::write(&file, b"x").expect("write");
        let (folder, selected) = resolve_open_in_tab_request(&file.to_string_lossy());
        assert_eq!(folder, LocationDescriptor::file_system(root.path()));
        assert_eq!(selected, Some(LocationDescriptor::file_system(&file)));
        let (folder, selected) = resolve_open_in_tab_request(&root.path().to_string_lossy());
        assert_eq!(folder, LocationDescriptor::file_system(root.path()));
        assert_eq!(selected, None);
    }

    #[test]
    fn queued_requests_drain_once() {
        enqueue_in_process_tab(LocationDescriptor::file_system("/tmp"), None);
        assert_eq!(drain_intercepted_tabs(0).len(), 1);
        assert!(drain_intercepted_tabs(0).is_empty());
    }
}
