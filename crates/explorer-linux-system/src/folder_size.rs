//! Folder size / File Count / Folder Count on Linux.
//!
//! Replaces the Windows MFT service with a process-wide directory index:
//! each scanned directory keeps its direct totals and child list, aggregates
//! are memoized bottom-up, and an inotify watch per scanned directory
//! invalidates exactly the changed directory plus its ancestors. Re-querying
//! after a change therefore rescans only the dirty directories. Every window
//! in the process shares [`FolderSizeIndex::shared`].
//!
//! Semantics follow the MFT aggregate: one filesystem only (mount points
//! below the root are not descended), symlinks are counted as files and not
//! followed, `allocated_bytes` is `st_blocks * 512`.

use std::{
    collections::{HashMap, HashSet},
    os::unix::fs::MetadataExt as _,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use notify::{EventKind, RecursiveMode, Watcher as _};

/// Recursive totals for one folder, mirroring `FolderAggregateQueryV1`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FolderAggregate {
    pub logical_bytes: u64,
    pub allocated_bytes: u64,
    pub file_count: u64,
    pub directory_count: u64,
    /// Some entries were unreadable; the numbers are a lower bound.
    pub partial: bool,
}

impl FolderAggregate {
    fn add(&mut self, other: &Self) {
        self.logical_bytes = self.logical_bytes.saturating_add(other.logical_bytes);
        self.allocated_bytes = self.allocated_bytes.saturating_add(other.allocated_bytes);
        self.file_count = self.file_count.saturating_add(other.file_count);
        self.directory_count = self.directory_count.saturating_add(other.directory_count);
        self.partial |= other.partial;
    }
}

/// Query failures.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FolderSizeError {
    Cancelled,
    NotADirectory,
    Unavailable(String),
}

impl std::fmt::Display for FolderSizeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled => formatter.write_str("folder size query cancelled"),
            Self::NotADirectory => formatter.write_str("folder size target is not a directory"),
            Self::Unavailable(detail) => write!(formatter, "folder size unavailable: {detail}"),
        }
    }
}

/// Tunables; defaults suit an interactive file manager.
#[derive(Clone, Copy, Debug)]
pub struct FolderSizeConfig {
    /// Maximum inotify watches this index may hold.
    pub max_watches: usize,
    /// Records older than this without a watch are rescanned on query.
    pub unwatched_ttl: Duration,
    /// Directory records kept before the index is reset.
    pub max_records: usize,
}

impl Default for FolderSizeConfig {
    fn default() -> Self {
        let system_limit = std::fs::read_to_string("/proc/sys/fs/inotify/max_user_watches")
            .ok()
            .and_then(|value| value.trim().parse::<usize>().ok())
            .unwrap_or(8192);
        Self {
            // Leave most watches to editors, IDEs, and the directory view.
            max_watches: (system_limit / 4).clamp(256, 65_536),
            unwatched_ttl: Duration::from_secs(30),
            max_records: 2_000_000,
        }
    }
}

#[derive(Clone, Debug)]
struct DirRecord {
    direct: FolderAggregate,
    children: Vec<PathBuf>,
    aggregate: Option<FolderAggregate>,
    watched: bool,
    scanned_at: Instant,
}

#[derive(Default)]
struct State {
    records: HashMap<PathBuf, DirRecord>,
    watched: HashSet<PathBuf>,
    scanning: HashSet<PathBuf>,
    dirty_while_scanning: HashSet<PathBuf>,
}

/// Invalidation hook: receives each directory whose totals changed.
pub type ChangeListener = Arc<dyn Fn(&Path) + Send + Sync>;

/// Shared folder aggregate index.
pub struct FolderSizeIndex {
    config: FolderSizeConfig,
    state: Arc<Mutex<State>>,
    watcher: Mutex<Option<notify::RecommendedWatcher>>,
    generation: Arc<AtomicU64>,
    listener: Arc<Mutex<Option<ChangeListener>>>,
}

impl FolderSizeIndex {
    /// Process-wide index shared by every window.
    pub fn shared() -> &'static Self {
        static SHARED: OnceLock<FolderSizeIndex> = OnceLock::new();
        SHARED.get_or_init(|| Self::new(FolderSizeConfig::default()))
    }

    pub fn new(config: FolderSizeConfig) -> Self {
        let state = Arc::new(Mutex::new(State::default()));
        let generation = Arc::new(AtomicU64::new(1));
        let listener: Arc<Mutex<Option<ChangeListener>>> = Arc::new(Mutex::new(None));
        let watcher = {
            let state = Arc::clone(&state);
            let generation = Arc::clone(&generation);
            let listener = Arc::clone(&listener);
            notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                let changed = match event {
                    Ok(event) => handle_event(&state, &event),
                    // A broken watch stream means we can no longer trust anything.
                    Err(_) => reset_all(&state),
                };
                if changed.is_empty() {
                    return;
                }
                generation.fetch_add(1, Ordering::AcqRel);
                let callback = listener
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone();
                if let Some(callback) = callback {
                    for path in &changed {
                        callback(path);
                    }
                }
            })
            .ok()
        };
        Self {
            config,
            state,
            watcher: Mutex::new(watcher),
            generation,
            listener,
        }
    }

    /// Monotonic counter bumped whenever any cached total is invalidated.
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// Installs the invalidation listener (replacing a previous one).
    pub fn set_change_listener(&self, listener: Option<ChangeListener>) {
        *self
            .listener
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = listener;
    }

    /// Number of directories currently indexed (diagnostics).
    pub fn record_count(&self) -> usize {
        self.lock().records.len()
    }

    /// Number of inotify watches held (diagnostics).
    pub fn watch_count(&self) -> usize {
        self.lock().watched.len()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Returns the recursive totals for `root`, scanning only directories that
    /// are missing or invalidated. Cancellation keeps finished directories.
    ///
    /// # Errors
    ///
    /// Returns `Cancelled`, `NotADirectory`, or `Unavailable` for an unreadable root.
    pub fn query(
        &self,
        root: &Path,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<FolderAggregate, FolderSizeError> {
        let root = std::fs::canonicalize(root)
            .map_err(|error| FolderSizeError::Unavailable(error.to_string()))?;
        let metadata = std::fs::metadata(&root)
            .map_err(|error| FolderSizeError::Unavailable(error.to_string()))?;
        if !metadata.is_dir() {
            return Err(FolderSizeError::NotADirectory);
        }
        if let Some(aggregate) = self.cached(&root) {
            return Ok(aggregate);
        }
        let device = metadata.dev();
        // Post-order traversal with an explicit stack: (path, children visited).
        let mut stack = vec![(root.clone(), false)];
        while let Some((path, expanded)) = stack.pop() {
            if cancelled() {
                return Err(FolderSizeError::Cancelled);
            }
            if expanded {
                self.fold(&path);
                continue;
            }
            let children = if let Some(children) = self.fresh_children(&path) {
                children
            } else {
                {
                    let watched = self.begin_scan(&path);
                    let record = match scan_directory(&path, device, path == root, cancelled) {
                        Ok(record) => record,
                        Err(error) => {
                            self.lock().scanning.remove(&path);
                            return Err(error);
                        }
                    };
                    let children = record.children.clone();
                    self.insert(path.clone(), record, watched);
                    children
                }
            };
            stack.push((path.clone(), true));
            let state = self.lock();
            for child in children {
                let done = state
                    .records
                    .get(&child)
                    .is_some_and(|record| record.aggregate.is_some() && self.fresh(record));
                if !done {
                    stack.push((child, false));
                }
            }
        }
        // Read without the freshness check: this traversal just produced it.
        self.lock()
            .records
            .get(&root)
            .and_then(|record| record.aggregate)
            .ok_or_else(|| {
                FolderSizeError::Unavailable("folder changed while it was being measured".into())
            })
    }

    fn fresh(&self, record: &DirRecord) -> bool {
        record.watched || record.scanned_at.elapsed() < self.config.unwatched_ttl
    }

    fn cached(&self, path: &Path) -> Option<FolderAggregate> {
        let state = self.lock();
        let record = state.records.get(path)?;
        if !self.fresh(record) {
            return None;
        }
        record.aggregate
    }

    fn fresh_children(&self, path: &Path) -> Option<Vec<PathBuf>> {
        let state = self.lock();
        let record = state.records.get(path)?;
        self.fresh(record).then(|| record.children.clone())
    }

    /// Computes `path`'s aggregate from its direct totals and children.
    /// A child invalidated concurrently leaves the aggregate unset so the
    /// outer loop reports the race instead of a wrong number.
    fn fold(&self, path: &Path) {
        let mut state = self.lock();
        let Some(record) = state.records.get(path) else {
            return;
        };
        let mut total = record.direct;
        for child in &record.children {
            match state.records.get(child).and_then(|child| child.aggregate) {
                Some(aggregate) => total.add(&aggregate),
                None => return,
            }
        }
        if let Some(record) = state.records.get_mut(path) {
            record.aggregate = Some(total);
        }
    }

    /// Registers the inotify watch before a directory is scanned so no change
    /// between scan and watch is lost. The watcher is never called while the
    /// state lock is held: the notify thread takes that lock in its callback,
    /// and `watch()` waits for the notify thread.
    fn begin_scan(&self, path: &Path) -> bool {
        let (already_watched, budget_left) = {
            let mut state = self.lock();
            state.scanning.insert(path.to_owned());
            (
                state.watched.contains(path),
                state.watched.len() < self.config.max_watches,
            )
        };
        if already_watched {
            return true;
        }
        if !budget_left {
            return false;
        }
        let added = self
            .watcher
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_mut()
            .is_some_and(|watcher| watcher.watch(path, RecursiveMode::NonRecursive).is_ok());
        if added {
            self.lock().watched.insert(path.to_owned());
        }
        added
    }

    fn insert(&self, path: PathBuf, mut record: DirRecord, watched: bool) {
        let mut state = self.lock();
        state.scanning.remove(&path);
        record.watched = watched;
        if state.dirty_while_scanning.remove(&path) {
            // A change raced the scan: keep the numbers for this answer but
            // force the next query to rescan.
            record.watched = false;
            record.scanned_at = Instant::now()
                .checked_sub(self.config.unwatched_ttl)
                .unwrap_or_else(Instant::now);
        }
        if state.records.len() >= self.config.max_records {
            state.records.clear();
            let watched = std::mem::take(&mut state.watched);
            drop(state);
            self.unwatch_all(watched);
            state = self.lock();
            record.watched = false;
        }
        state.records.insert(path, record);
    }

    fn unwatch_all(&self, watched: HashSet<PathBuf>) {
        if let Some(watcher) = self
            .watcher
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_mut()
        {
            for path in watched {
                let _ = watcher.unwatch(&path);
            }
        }
    }

    /// Drops cached totals for `path` and its ancestors (manual refresh).
    pub fn invalidate(&self, path: &Path) {
        let mut state = self.lock();
        state.records.remove(path);
        invalidate_ancestors(&mut state, path);
        drop(state);
        self.generation.fetch_add(1, Ordering::AcqRel);
    }
}

fn scan_directory(
    path: &Path,
    device: u64,
    is_root: bool,
    cancelled: &dyn Fn() -> bool,
) -> Result<DirRecord, FolderSizeError> {
    let mut direct = FolderAggregate::default();
    let mut children = Vec::new();
    let entries = match std::fs::read_dir(path) {
        Ok(entries) => entries,
        Err(error) if is_root => return Err(FolderSizeError::Unavailable(error.to_string())),
        Err(_) => {
            direct.partial = true;
            return Ok(DirRecord {
                direct,
                children,
                aggregate: None,
                watched: false,
                scanned_at: Instant::now(),
            });
        }
    };
    for entry in entries {
        if cancelled() {
            return Err(FolderSizeError::Cancelled);
        }
        let Ok(entry) = entry else {
            direct.partial = true;
            continue;
        };
        let Ok(metadata) = entry.metadata() else {
            direct.partial = true;
            continue;
        };
        if metadata.is_dir() {
            direct.directory_count += 1;
            // Mount points below the root belong to another volume.
            if metadata.dev() == device {
                children.push(entry.path());
            }
        } else {
            direct.file_count += 1;
            direct.logical_bytes = direct.logical_bytes.saturating_add(metadata.len());
            direct.allocated_bytes = direct
                .allocated_bytes
                .saturating_add(metadata.blocks().saturating_mul(512));
        }
    }
    Ok(DirRecord {
        direct,
        children,
        aggregate: None,
        watched: false,
        scanned_at: Instant::now(),
    })
}

fn invalidate_ancestors(state: &mut State, path: &Path) {
    let mut current = path.parent();
    while let Some(directory) = current {
        if let Some(record) = state.records.get_mut(directory) {
            record.aggregate = None;
        }
        current = directory.parent();
    }
}

fn remove_subtree(state: &mut State, path: &Path) {
    state
        .records
        .retain(|candidate, _| !candidate.starts_with(path));
    state
        .watched
        .retain(|candidate| !candidate.starts_with(path));
}

/// Applies one inotify event; returns the directories whose totals changed.
fn handle_event(state: &Mutex<State>, event: &notify::Event) -> Vec<PathBuf> {
    let mut state = state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if event.need_rescan() {
        let changed: Vec<PathBuf> = state.records.keys().cloned().collect();
        state.records.clear();
        // Watches stay registered; new records will reuse them.
        return changed;
    }
    if matches!(event.kind, EventKind::Access(_)) {
        return Vec::new();
    }
    let mut changed = Vec::new();
    for path in &event.paths {
        let directory_removed = matches!(
            event.kind,
            EventKind::Remove(_) | EventKind::Modify(notify::event::ModifyKind::Name(_))
        ) && state.records.contains_key(path);
        if directory_removed {
            remove_subtree(&mut state, path);
        }
        // The watched directory itself changed (e.g. its own attributes).
        if state.records.contains_key(path) && !directory_removed {
            if let Some(record) = state.records.get_mut(path) {
                record.aggregate = None;
            }
            invalidate_ancestors(&mut state, path);
            changed.push(path.clone());
        }
        if let Some(parent) = path.parent() {
            if state.scanning.contains(parent) {
                state.dirty_while_scanning.insert(parent.to_owned());
            }
            if state.records.remove(parent).is_some() {
                changed.push(parent.to_owned());
            }
            invalidate_ancestors(&mut state, parent);
        }
    }
    changed
}

fn reset_all(state: &Mutex<State>) -> Vec<PathBuf> {
    let mut state = state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let changed = state.records.keys().cloned().collect();
    state.records.clear();
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, bytes: usize) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, vec![b'x'; bytes]).unwrap();
    }

    fn wait_until(index: &FolderSizeIndex, generation: u64) {
        let started = Instant::now();
        while index.generation() == generation && started.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn eventually(
        index: &FolderSizeIndex,
        root: &Path,
        done: impl Fn(&FolderAggregate) -> bool,
    ) -> FolderAggregate {
        let started = Instant::now();
        loop {
            if let Ok(aggregate) = index.query(root, &|| false)
                && (done(&aggregate) || started.elapsed() > Duration::from_secs(5))
            {
                return aggregate;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn aggregates_nested_tree() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        write(&root.join("a.bin"), 10);
        write(&root.join("sub/b.bin"), 20);
        write(&root.join("sub/deep/c.bin"), 30);
        std::fs::create_dir(root.join("empty")).unwrap();
        std::os::unix::fs::symlink("/", root.join("link-to-root")).unwrap();
        let index = FolderSizeIndex::new(FolderSizeConfig::default());
        let aggregate = index.query(root, &|| false).unwrap();
        assert_eq!(aggregate.file_count, 4, "three files plus one symlink");
        assert_eq!(aggregate.directory_count, 3);
        assert!(aggregate.logical_bytes >= 60);
        assert!(!aggregate.partial);
        let sub = index.query(&root.join("sub"), &|| false).unwrap();
        assert_eq!(
            (sub.file_count, sub.directory_count, sub.logical_bytes),
            (2, 1, 50)
        );
    }

    #[test]
    fn inotify_invalidates_only_dirty_path() {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        write(&root.join("x/1.bin"), 100);
        write(&root.join("y/2.bin"), 200);
        let index = FolderSizeIndex::new(FolderSizeConfig::default());
        assert_eq!(index.query(&root, &|| false).unwrap().logical_bytes, 300);
        assert!(index.watch_count() >= 3);

        let generation = index.generation();
        write(&root.join("x/3.bin"), 50);
        wait_until(&index, generation);
        assert!(
            index
                .lock()
                .records
                .get(&root.join("y"))
                .unwrap()
                .aggregate
                .is_some()
        );
        // Create and the content write arrive as separate events; a query may land between
        // them, so wait until the index converges instead of trusting the first event.
        let after = eventually(&index, &root, |aggregate| aggregate.logical_bytes == 350);
        assert_eq!(after.file_count, 3);

        let generation = index.generation();
        std::fs::remove_dir_all(root.join("y")).unwrap();
        wait_until(&index, generation);
        let after = eventually(&index, &root, |aggregate| aggregate.logical_bytes == 150);
        assert_eq!(after.directory_count, 1);
    }

    #[test]
    fn cancellation_and_errors() {
        let temp = tempfile::tempdir().unwrap();
        write(&temp.path().join("f"), 1);
        let index = FolderSizeIndex::new(FolderSizeConfig::default());
        assert_eq!(
            index.query(temp.path(), &|| true),
            Err(FolderSizeError::Cancelled)
        );
        assert_eq!(
            index.query(&temp.path().join("f"), &|| false),
            Err(FolderSizeError::NotADirectory)
        );
        assert!(matches!(
            index.query(&temp.path().join("missing"), &|| false),
            Err(FolderSizeError::Unavailable(_))
        ));
    }

    #[test]
    fn unwatched_records_expire() {
        let temp = tempfile::tempdir().unwrap();
        write(&temp.path().join("a"), 5);
        let index = FolderSizeIndex::new(FolderSizeConfig {
            max_watches: 0,
            unwatched_ttl: Duration::ZERO,
            max_records: 100,
        });
        assert_eq!(
            index.query(temp.path(), &|| false).unwrap().logical_bytes,
            5
        );
        write(&temp.path().join("b"), 7);
        assert_eq!(
            index.query(temp.path(), &|| false).unwrap().logical_bytes,
            12
        );
    }
}
