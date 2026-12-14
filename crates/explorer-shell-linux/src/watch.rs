//! inotify-backed directory watching (via `notify`) for the active location of each tab.
//!
//! Membership changes (create/remove/rename) publish `DirectoryDelta::Overflow` so the UI
//! re-lists the folder, exactly like the Windows `ReadDirectoryChangesW` adapter. Content or
//! attribute changes of visible entries publish `Upsert` rows so sizes and dates stay fresh.
//! Dotfile membership changes are ignored, matching Windows' hidden/system filter.

use std::{
    collections::{BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
};

use crossbeam_channel::{RecvTimeoutError, Sender};
use explorer_model::{DirectoryDelta, ExplorerEvent, Generation, RequestContext, TabId};
use notify::{
    EventKind, RecommendedWatcher, RecursiveMode, Watcher as _,
    event::ModifyKind,
};

/// Bursts (unpacking an archive, `git checkout`) collapse into one refresh.
const COALESCE_WINDOW: Duration = Duration::from_millis(150);

struct WatchSession {
    // Dropping the watcher stops inotify and disconnects the coalescer thread.
    _watcher: RecommendedWatcher,
}

pub(crate) struct WatchRegistry {
    events: Sender<ExplorerEvent>,
    sessions: Mutex<HashMap<TabId, WatchSession>>,
}

impl WatchRegistry {
    pub(crate) fn new(events: Sender<ExplorerEvent>) -> Self {
        Self {
            events,
            sessions: Mutex::new(HashMap::new()),
        }
    }

    /// Replaces the tab's watcher with one for `directory`. Failure is logged, never fatal:
    /// the listing stays valid and only live updates are lost.
    pub(crate) fn watch(&self, context: &RequestContext, directory: &Path) {
        self.unwatch(context.tab_id);
        match start_session(
            self.events.clone(),
            context.tab_id,
            context.generation,
            directory,
        ) {
            Ok(session) => {
                self.sessions
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(context.tab_id, session);
            }
            Err(error) => {
                tracing::warn!(%error, path = %directory.display(), "directory watcher could not start");
            }
        }
    }

    pub(crate) fn unwatch(&self, tab_id: TabId) {
        let removed = self
            .sessions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&tab_id);
        drop(removed);
    }
}

fn start_session(
    events: Sender<ExplorerEvent>,
    tab_id: TabId,
    generation: Generation,
    directory: &Path,
) -> notify::Result<WatchSession> {
    let (raw_sender, raw_receiver) = crossbeam_channel::unbounded::<notify::Result<notify::Event>>();
    let mut watcher = notify::recommended_watcher(move |event| {
        let _ = raw_sender.send(event);
    })?;
    watcher.watch(directory, RecursiveMode::NonRecursive)?;
    let directory = directory.to_path_buf();
    std::thread::Builder::new()
        .name("shell-linux-watch".to_owned())
        .spawn(move || {
            while let Ok(first) = raw_receiver.recv() {
                let mut pending = PendingChanges::default();
                pending.absorb(first, &directory);
                let deadline = Instant::now() + COALESCE_WINDOW;
                loop {
                    match raw_receiver.recv_deadline(deadline) {
                        Ok(event) => pending.absorb(event, &directory),
                        Err(RecvTimeoutError::Timeout) => break,
                        Err(RecvTimeoutError::Disconnected) => return,
                    }
                }
                if let Some(changes) = pending.into_changes() {
                    let event = ExplorerEvent::DirectoryChanged {
                        tab_id,
                        generation,
                        changes,
                    };
                    if events.send(event).is_err() {
                        return;
                    }
                }
            }
        })
        .map_err(|error| notify::Error::generic(&error.to_string()))?;
    Ok(WatchSession { _watcher: watcher })
}

#[derive(Default)]
struct PendingChanges {
    overflow: bool,
    updated: BTreeSet<PathBuf>,
}

fn is_hidden(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| name.to_string_lossy().starts_with('.'))
}

impl PendingChanges {
    fn absorb(&mut self, event: notify::Result<notify::Event>, directory: &Path) {
        let Ok(event) = event else {
            self.overflow = true;
            return;
        };
        if event.need_rescan() {
            self.overflow = true;
            return;
        }
        let visible = |path: &PathBuf| path == directory || !is_hidden(path);
        match event.kind {
            EventKind::Access(_) => {}
            EventKind::Modify(ModifyKind::Data(_) | ModifyKind::Metadata(_)) => {
                self.updated.extend(
                    event
                        .paths
                        .into_iter()
                        .filter(|path| path.parent() == Some(directory) && !is_hidden(path)),
                );
            }
            EventKind::Create(_)
            | EventKind::Remove(_)
            | EventKind::Modify(_)
            | EventKind::Any
            | EventKind::Other => {
                if event.paths.is_empty() || event.paths.iter().any(visible) {
                    self.overflow = true;
                }
            }
        }
    }

    fn into_changes(self) -> Option<Vec<DirectoryDelta>> {
        if self.overflow {
            return Some(vec![DirectoryDelta::Overflow]);
        }
        let changes = self
            .updated
            .into_iter()
            .map(|path| match crate::fs_enum::local_file_entry(&path) {
                Some(entry) => DirectoryDelta::Upsert(entry),
                None => DirectoryDelta::Remove(crate::fs_enum::filesystem_item_id(&path)),
            })
            .collect::<Vec<_>>();
        (!changes.is_empty()).then_some(changes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use explorer_model::{CancellationToken, RequestContext, TabId};

    fn wait_for_change(
        receiver: &crossbeam_channel::Receiver<ExplorerEvent>,
    ) -> Option<Vec<DirectoryDelta>> {
        let deadline = Instant::now() + Duration::from_secs(5);
        while let Ok(event) = receiver.recv_deadline(deadline) {
            if let ExplorerEvent::DirectoryChanged { changes, .. } = event {
                return Some(changes);
            }
        }
        None
    }

    #[test]
    fn new_visible_file_overflows_and_hidden_file_is_ignored() {
        let root = tempfile::tempdir().expect("temp dir");
        let (sender, receiver) = crossbeam_channel::unbounded();
        let registry = WatchRegistry::new(sender);
        let mut context = RequestContext::new(TabId::new(), Generation::new(1));
        context.cancellation = CancellationToken::new();
        registry.watch(&context, root.path());

        std::fs::write(root.path().join(".hidden"), b"x").expect("write hidden");
        std::thread::sleep(COALESCE_WINDOW * 3);
        assert!(receiver.try_recv().is_err(), "dotfile creation must not refresh");

        std::fs::write(root.path().join("visible.txt"), b"x").expect("write visible");
        let changes = wait_for_change(&receiver).expect("watcher event");
        assert!(changes.contains(&DirectoryDelta::Overflow));
        registry.unwatch(context.tab_id);
    }
}
