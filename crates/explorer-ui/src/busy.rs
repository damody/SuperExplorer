//! Delayed loading indicator for any UI action that is still running after 0.5 s.
//!
//! Every user-triggered request and background UI task registers here when it starts and
//! leaves when it completes. Nothing is shown for work that finishes within
//! [`BUSY_REVEAL_DELAY`], so fast actions never flash a bar; anything slower gets an animated
//! progress bar with a label naming what is running.

use std::time::{Duration, Instant};

use explorer_model::{
    DataTransferRequest, ExplorerCommand, ExplorerEvent, OpenDisposition, RequestId, TabId,
};

/// Work that has run at least this long shows the loading bar.
pub const BUSY_REVEAL_DELAY: Duration = Duration::from_millis(500);

/// Entries older than this are dropped, so a request whose terminal was lost can never keep
/// the bar on screen forever.
pub const BUSY_MAXIMUM_AGE: Duration = Duration::from_mins(2);

/// What is running, as a localized message id.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum BusyKind {
    LoadingFolder,
    Searching,
    RunningCommand,
    Opening,
    Clipboard,
    LockOwners,
    ClearingCache,
    SigningIn,
    Remote,
    Bookmarks,
    LoadingPreview,
}

impl BusyKind {
    /// Fluent message id of the label.
    pub const fn message_id(self) -> &'static str {
        match self {
            Self::LoadingFolder => "busy-loading-folder",
            Self::Searching => "busy-searching",
            Self::RunningCommand => "busy-running-command",
            Self::Opening => "busy-opening",
            Self::Clipboard => "busy-clipboard",
            Self::LockOwners => "busy-lock-owners",
            Self::ClearingCache => "busy-clearing-cache",
            Self::SigningIn => "busy-signing-in",
            Self::Remote => "busy-remote",
            Self::Bookmarks => "busy-bookmarks",
            Self::LoadingPreview => "busy-loading-preview",
        }
    }
}

/// Work that is not a service request: logins, remote runtime calls, bookmark files, preview.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum BusyTask {
    SftpLogin,
    FtpLogin,
    GdriveLogin,
    NetworkLogin,
    RemoteProperties,
    RemoteSymlink,
    Bookmarks,
    PreviewContent,
    PreviewHandler,
}

impl BusyTask {
    pub const fn kind(self) -> BusyKind {
        match self {
            Self::SftpLogin | Self::FtpLogin | Self::GdriveLogin | Self::NetworkLogin => {
                BusyKind::SigningIn
            }
            Self::RemoteProperties | Self::RemoteSymlink => BusyKind::Remote,
            Self::Bookmarks => BusyKind::Bookmarks,
            Self::PreviewContent | Self::PreviewHandler => BusyKind::LoadingPreview,
        }
    }
}

/// Count of detached background jobs of one kind (bookmark files). Each job holds a guard for
/// its whole lifetime, so the count drops even when the job's result is discarded.
#[derive(Clone, Debug, Default)]
pub struct BusyCounter(std::sync::Arc<std::sync::atomic::AtomicUsize>);

/// Keeps a [`BusyCounter`] raised until dropped.
#[derive(Debug)]
pub struct BusyCounterGuard(std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl BusyCounter {
    #[must_use]
    pub fn start(&self) -> BusyCounterGuard {
        self.0.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        BusyCounterGuard(std::sync::Arc::clone(&self.0))
    }

    pub fn is_active(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::Acquire) > 0
    }
}

impl Drop for BusyCounterGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum BusyKey {
    Request(RequestId),
    Task(BusyTask),
}

#[derive(Clone, Copy, Debug)]
struct BusyEntry {
    key: BusyKey,
    tab: Option<TabId>,
    kind: BusyKind,
    started: Instant,
}

/// The bar to show now: the longest-running visible work.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BusyIndicator {
    pub kind: BusyKind,
    /// How many separate actions are still running past the reveal delay.
    pub count: usize,
}

/// In-flight UI work, ordered by start time.
#[derive(Clone, Debug, Default)]
pub struct BusyTracker {
    entries: Vec<BusyEntry>,
    /// Whether the last [`Self::needs_repaint`] check saw a visible indicator.
    shown: bool,
}

/// Which service commands are user-visible waits. File operations, paste and drops already have
/// the Operation Center bar; icons and thumbnails are per-row background work; a context menu
/// with a popup is on screen while it waits for the user, and a drag is a modal gesture.
pub fn busy_kind_for_command(command: &ExplorerCommand) -> Option<BusyKind> {
    match command {
        ExplorerCommand::Navigate { .. }
        | ExplorerCommand::Refresh { .. }
        | ExplorerCommand::EnumerateChildContainers { .. }
        | ExplorerCommand::EnumerateColumn { .. }
        | ExplorerCommand::ResolveColumnCycle { .. } => Some(BusyKind::LoadingFolder),
        ExplorerCommand::StartSearch { .. } => Some(BusyKind::Searching),
        ExplorerCommand::OpenItem { disposition, .. } => Some(match disposition {
            OpenDisposition::DefaultApplication => BusyKind::Opening,
            OpenDisposition::CurrentTab | OpenDisposition::NewTab => BusyKind::LoadingFolder,
        }),
        ExplorerCommand::ShowContextMenu { request, .. } => request
            .requested_verb
            .is_some()
            .then_some(BusyKind::RunningCommand),
        ExplorerCommand::DataTransfer { request, .. } => match request {
            DataTransferRequest::Copy { .. } | DataTransferRequest::Cut { .. } => {
                Some(BusyKind::Clipboard)
            }
            DataTransferRequest::LaunchExecutable { .. } => Some(BusyKind::Opening),
            _ => None,
        },
        ExplorerCommand::DiscoverLockOwners { .. } | ExplorerCommand::CloseLockOwners { .. } => {
            Some(BusyKind::LockOwners)
        }
        ExplorerCommand::ClearThumbnailCache { .. } => Some(BusyKind::ClearingCache),
        _ => None,
    }
}

impl BusyTracker {
    /// Registers a submitted command when it is a user-visible wait. A new folder load or search
    /// on a tab replaces that tab's previous one, which the service supersedes.
    pub fn begin_command(&mut self, command: &ExplorerCommand, now: Instant) {
        let (Some(kind), Some(context)) = (busy_kind_for_command(command), command.context())
        else {
            return;
        };
        if matches!(kind, BusyKind::LoadingFolder | BusyKind::Searching)
            && matches!(
                command,
                ExplorerCommand::Navigate { .. }
                    | ExplorerCommand::Refresh { .. }
                    | ExplorerCommand::StartSearch { .. }
                    | ExplorerCommand::OpenItem { .. }
            )
        {
            self.entries.retain(|entry| {
                !(entry.tab == Some(context.tab_id)
                    && entry.kind == kind
                    && matches!(entry.key, BusyKey::Request(_)))
            });
        }
        self.end_request(context.request_id);
        self.entries.push(BusyEntry {
            key: BusyKey::Request(context.request_id),
            tab: Some(context.tab_id),
            kind,
            started: now,
        });
    }

    /// Removes the request an event completes.
    pub fn observe_event(&mut self, event: &ExplorerEvent) {
        if event.is_terminal()
            && let Some(context) = event.context()
        {
            self.end_request(context.request_id);
        }
    }

    pub fn end_request(&mut self, request_id: RequestId) {
        self.entries
            .retain(|entry| entry.key != BusyKey::Request(request_id));
    }

    /// Keeps a background task's entry in step with whether it is running. The start time of a
    /// task that keeps running is preserved.
    pub fn set_task(&mut self, task: BusyTask, running: bool, now: Instant) {
        let key = BusyKey::Task(task);
        let present = self.entries.iter().any(|entry| entry.key == key);
        if running && !present {
            self.entries.push(BusyEntry {
                key,
                tab: None,
                kind: task.kind(),
                started: now,
            });
        } else if !running && present {
            self.entries.retain(|entry| entry.key != key);
        }
    }

    /// The indicator to draw at `now`, if any work has run past the reveal delay.
    pub fn indicator(&self, now: Instant) -> Option<BusyIndicator> {
        let mut visible = self.entries.iter().filter(|entry| {
            let age = now.saturating_duration_since(entry.started);
            age >= BUSY_REVEAL_DELAY && age < BUSY_MAXIMUM_AGE
        });
        let oldest = visible.next()?;
        Some(BusyIndicator {
            kind: oldest.kind,
            count: 1 + visible.count(),
        })
    }

    /// True when the indicator appeared, changed or disappeared since the last call, so the
    /// service pump repaints exactly at the 0.5 s reveal. Also drops stale entries.
    pub fn needs_repaint(&mut self, now: Instant) -> bool {
        self.entries
            .retain(|entry| now.saturating_duration_since(entry.started) < BUSY_MAXIMUM_AGE);
        let shown = self.indicator(now).is_some();
        let changed = shown != self.shown;
        self.shown = shown;
        changed
    }

    /// Whether any work is in flight (shown or not yet due).
    pub fn is_active(&self) -> bool {
        !self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use explorer_model::{Generation, LocationDescriptor, RequestContext};

    fn context(tab: TabId) -> RequestContext {
        RequestContext::new(tab, Generation::new(1))
    }

    fn navigate(context: &RequestContext) -> ExplorerCommand {
        ExplorerCommand::Navigate {
            context: context.clone(),
            location: LocationDescriptor::file_system(r"C:\Windows"),
        }
    }

    fn finished(context: &RequestContext) -> ExplorerEvent {
        ExplorerEvent::DirectoryFinished {
            context: context.clone(),
        }
    }

    #[test]
    fn work_finishing_within_half_a_second_never_shows_the_bar() {
        let start = Instant::now();
        let request = context(TabId::new());
        let mut busy = BusyTracker::default();
        busy.begin_command(&navigate(&request), start);
        assert!(busy.is_active());
        assert_eq!(busy.indicator(start + Duration::from_millis(499)), None);
        assert!(!busy.needs_repaint(start + Duration::from_millis(499)));
        busy.observe_event(&finished(&request));
        assert!(!busy.is_active());
        assert_eq!(busy.indicator(start + Duration::from_secs(1)), None);
    }

    #[test]
    fn slow_work_reveals_at_half_a_second_and_hides_on_its_terminal() {
        let start = Instant::now();
        let request = context(TabId::new());
        let mut busy = BusyTracker::default();
        busy.begin_command(&navigate(&request), start);
        let due = start + BUSY_REVEAL_DELAY;
        assert_eq!(
            busy.indicator(due),
            Some(BusyIndicator {
                kind: BusyKind::LoadingFolder,
                count: 1
            })
        );
        assert!(
            busy.needs_repaint(due),
            "repaint exactly when the bar appears"
        );
        assert!(!busy.needs_repaint(due + Duration::from_millis(16)));
        busy.observe_event(&ExplorerEvent::Failed {
            context: request.clone(),
            error: explorer_common::ExplorerError::new(
                explorer_common::ExplorerErrorKind::Availability,
                "navigate",
                true,
                "offline",
                "offline",
            ),
        });
        assert_eq!(busy.indicator(due), None);
        assert!(busy.needs_repaint(due), "repaint when the bar disappears");
    }

    #[test]
    fn a_new_navigation_on_the_same_tab_replaces_the_superseded_one() {
        let start = Instant::now();
        let (first_tab, second_tab) = (TabId::new(), TabId::new());
        let superseded = context(first_tab);
        let other = context(second_tab);
        let replacement = context(first_tab);
        let mut busy = BusyTracker::default();
        busy.begin_command(&navigate(&superseded), start);
        busy.begin_command(&navigate(&other), start);
        busy.begin_command(&navigate(&replacement), start + Duration::from_millis(300));
        let later = start + Duration::from_millis(600);
        // The other tab is past the delay; the first tab's replacement is not yet.
        assert_eq!(busy.indicator(later).map(|shown| shown.count), Some(1));
        busy.observe_event(&finished(&other));
        assert_eq!(busy.indicator(later), None);
        assert!(busy.indicator(start + Duration::from_millis(800)).is_some());
    }

    #[test]
    fn background_tasks_keep_their_start_and_stale_entries_expire() {
        let start = Instant::now();
        let mut busy = BusyTracker::default();
        busy.set_task(BusyTask::SftpLogin, true, start);
        busy.set_task(
            BusyTask::SftpLogin,
            true,
            start + Duration::from_millis(400),
        );
        assert_eq!(
            busy.indicator(start + BUSY_REVEAL_DELAY)
                .map(|shown| shown.kind),
            Some(BusyKind::SigningIn)
        );
        busy.set_task(BusyTask::SftpLogin, false, start + Duration::from_secs(1));
        assert!(!busy.is_active());
        busy.begin_command(&navigate(&context(TabId::new())), start);
        assert!(!busy.needs_repaint(start + BUSY_MAXIMUM_AGE));
        assert!(!busy.is_active(), "a lost terminal cannot pin the bar");
    }

    #[test]
    fn counter_stays_raised_until_every_job_guard_drops() {
        let jobs = BusyCounter::default();
        assert!(!jobs.is_active());
        let first = jobs.start();
        let second = jobs.clone().start();
        drop(first);
        assert!(jobs.is_active());
        drop(second);
        assert!(!jobs.is_active());
    }

    #[test]
    fn waits_with_their_own_ui_are_not_double_reported() {
        let target = explorer_model::ShellContextMenuTarget::Background {
            parent: LocationDescriptor::file_system(r"C:\"),
        };
        let request = context(TabId::new());
        let menu = |verb: Option<&str>| ExplorerCommand::ShowContextMenu {
            context: request.clone(),
            request: explorer_model::ContextMenuRequest {
                target: target.clone(),
                owner_window: 0,
                point: explorer_model::MenuPoint { x: 0, y: 0 },
                keyboard_invoked: false,
                invocation_profile: explorer_model::ContextMenuInvocationProfile::Explorer,
                color_scheme: explorer_model::ContextMenuColorScheme::Light,
                immersive_native_context_menus: true,
                paste_available: false,
                open_file_location: false,
                close_lock_owners: false,
                requested_verb: verb.map(str::to_owned),
                deadline_ms: 2_000,
            },
        };
        assert_eq!(busy_kind_for_command(&menu(None)), None);
        assert_eq!(
            busy_kind_for_command(&menu(Some("properties"))),
            Some(BusyKind::RunningCommand)
        );
        assert_eq!(
            busy_kind_for_command(&ExplorerCommand::Cancel {
                request_id: request.request_id
            }),
            None
        );
    }
}
