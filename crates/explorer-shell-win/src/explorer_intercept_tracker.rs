//! Per-window progress of the live File Explorer interceptor.
//!
//! The interceptor thread must never block on one Explorer window: capture
//! retries, the late `/select` selection watch and the close retries are all
//! states advanced by the interceptor loop between message waits. Every timing
//! decision lives here as a pure function of [`Instant`], so it can be tested
//! without real windows; `explorer_tabs` performs the Win32 side effects.

use std::{
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

use explorer_model::LocationDescriptor;

use crate::explorer_tabs::InterceptedExplorerTab;

/// Pause between `IShellWindows` capture attempts of one window.
pub(crate) const CAPTURE_RETRY_INTERVAL: Duration = Duration::from_millis(20);
/// How long a hidden window is polled through `IShellWindows` before the
/// breadcrumb UI Automation fallback, which needs a visible window, starts.
pub(crate) const HIDDEN_CAPTURE_BUDGET: Duration = Duration::from_millis(500);
/// How long the UI Automation fallback may run before the window is given back.
pub(crate) const UIA_CAPTURE_BUDGET: Duration = Duration::from_millis(800);
/// How long a delivered tab without selection keeps its hidden window alive so
/// a `explorer.exe /select,` target that is selected after the location became
/// readable still reaches the tab.
pub(crate) const LATE_SELECTION_WINDOW: Duration = Duration::from_millis(300);
/// Pause between close requests posted to an intercepted window.
pub(crate) const CLOSE_RETRY_INTERVAL: Duration = Duration::from_millis(80);
/// How long an intercepted window may ignore close requests.
pub(crate) const CLOSE_DEADLINE: Duration = Duration::from_secs(5);

static NEXT_REQUEST_ID: AtomicU64 = AtomicU64::new(1);

/// What the live interceptor reports to its owner.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum InterceptedExplorerEvent {
    /// A tab of a newly opened Explorer window, delivered before that window
    /// is closed so the tab can open at once.
    Tab {
        request_id: u64,
        tab: InterceptedExplorerTab,
    },
    /// The item a `/select` launch selected only after its tab was delivered.
    /// Applies only while the tab from `request_id` still shows `location` and
    /// the user has not selected anything there.
    LateSelection {
        request_id: u64,
        location: LocationDescriptor,
        item: LocationDescriptor,
    },
}

/// Work the interceptor loop must do now for one tracked window.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Step {
    /// Read the window's tabs through `IShellWindows`.
    Capture,
    /// Read the window's tabs again, looking for a late selection.
    PollSelection,
    /// Post another close request.
    PostClose,
}

/// What the loop does after a capture attempt found no location.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MissOutcome {
    Retry,
    /// Show the window again and start the UI Automation breadcrumb fallback.
    StartUiaFallback,
    /// Stop intercepting this window; show it again when `restore` is set.
    GiveUp {
        restore: bool,
    },
}

/// What the loop does after posting a close request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CloseOutcome {
    Retrying,
    /// The window outlived [`CLOSE_DEADLINE`]; show it again when `restore` is
    /// set so it is not left hidden and unreachable.
    TimedOut {
        restore: bool,
    },
}

#[derive(Debug)]
enum Phase {
    Capturing {
        next_attempt: Instant,
        uia_at: Instant,
        give_up_at: Instant,
        uia_started: bool,
    },
    WatchingSelection {
        request_id: u64,
        location: LocationDescriptor,
        next_poll: Instant,
        until: Instant,
    },
    Closing {
        next_post: Instant,
        deadline: Instant,
    },
}

impl Phase {
    fn closing(now: Instant) -> Self {
        Self::Closing {
            next_post: now,
            deadline: now + CLOSE_DEADLINE,
        }
    }

    const fn next_due(&self) -> Instant {
        match self {
            Self::Capturing { next_attempt, .. } => *next_attempt,
            Self::WatchingSelection { next_poll, .. } => *next_poll,
            Self::Closing { next_post, .. } => *next_post,
        }
    }
}

#[derive(Debug)]
struct TrackedWindow {
    hwnd: isize,
    detected: Instant,
    hidden: bool,
    phase: Phase,
}

/// Every Explorer window the interceptor has taken but not yet seen destroyed.
#[derive(Debug, Default)]
pub(crate) struct InterceptTracker {
    windows: Vec<TrackedWindow>,
}

impl InterceptTracker {
    pub(crate) fn contains(&self, hwnd: isize) -> bool {
        self.windows.iter().any(|window| window.hwnd == hwnd)
    }

    pub(crate) fn tracked_hwnds(&self) -> Vec<isize> {
        self.windows.iter().map(|window| window.hwnd).collect()
    }

    /// Whether the interceptor keeps `hwnd` hidden.
    pub(crate) fn is_hidden(&self, hwnd: isize) -> bool {
        self.find(hwnd).is_some_and(|window| window.hidden)
    }

    pub(crate) fn detected_at(&self, hwnd: isize) -> Option<Instant> {
        self.find(hwnd).map(|window| window.detected)
    }

    /// Starts intercepting `hwnd`, which the caller has just hidden.
    ///
    /// A window that is already tracked is not taken again, so one window can
    /// never produce two tabs.
    pub(crate) fn begin(&mut self, hwnd: isize, now: Instant) -> bool {
        if self.contains(hwnd) {
            return false;
        }
        self.windows.push(TrackedWindow {
            hwnd,
            detected: now,
            hidden: true,
            phase: Phase::Capturing {
                next_attempt: now,
                uia_at: now + HIDDEN_CAPTURE_BUDGET,
                give_up_at: now + HIDDEN_CAPTURE_BUDGET + UIA_CAPTURE_BUDGET,
                uia_started: false,
            },
        });
        true
    }

    /// Lists the windows whose next step is due.
    pub(crate) fn due(&self, now: Instant) -> Vec<(isize, Step)> {
        self.windows
            .iter()
            .filter(|window| window.phase.next_due() <= now)
            .map(|window| {
                let step = match window.phase {
                    Phase::Capturing { .. } => Step::Capture,
                    Phase::WatchingSelection { .. } => Step::PollSelection,
                    Phase::Closing { .. } => Step::PostClose,
                };
                (window.hwnd, step)
            })
            .collect()
    }

    /// Time until the earliest due step, or `None` while nothing is tracked.
    pub(crate) fn next_due_in(&self, now: Instant) -> Option<Duration> {
        self.windows
            .iter()
            .map(|window| window.phase.next_due().saturating_duration_since(now))
            .min()
    }

    /// Records the tabs read from a capturing window and returns them as
    /// events to deliver before any close request is posted.
    ///
    /// A single tab without selection is watched for [`LATE_SELECTION_WINDOW`]
    /// before closing. Tabs read by UI Automation carry no selection and the
    /// window is already visible, so it closes right away.
    pub(crate) fn captured(
        &mut self,
        hwnd: isize,
        tabs: Vec<InterceptedExplorerTab>,
        from_uia: bool,
        now: Instant,
    ) -> Vec<InterceptedExplorerEvent> {
        let Some(window) = self.find_mut(hwnd) else {
            return Vec::new();
        };
        if tabs.is_empty() || !matches!(window.phase, Phase::Capturing { .. }) {
            return Vec::new();
        }
        let watch = !from_uia && tabs.len() == 1 && tabs[0].selected_item.is_none();
        let events = tabs
            .into_iter()
            .map(|tab| InterceptedExplorerEvent::Tab {
                request_id: NEXT_REQUEST_ID.fetch_add(1, Ordering::Relaxed),
                tab,
            })
            .collect::<Vec<_>>();
        window.phase = match (&events[..], watch) {
            ([InterceptedExplorerEvent::Tab { request_id, tab }], true) => {
                Phase::WatchingSelection {
                    request_id: *request_id,
                    location: tab.location.clone(),
                    next_poll: now + CAPTURE_RETRY_INTERVAL,
                    until: now + LATE_SELECTION_WINDOW,
                }
            }
            _ => Phase::closing(now),
        };
        events
    }

    /// Records a capture attempt that found no location.
    pub(crate) fn capture_missed(&mut self, hwnd: isize, now: Instant) -> MissOutcome {
        let Some(index) = self.index(hwnd) else {
            return MissOutcome::GiveUp { restore: false };
        };
        let window = &mut self.windows[index];
        let Phase::Capturing {
            next_attempt,
            uia_at,
            give_up_at,
            uia_started,
        } = &mut window.phase
        else {
            return MissOutcome::Retry;
        };
        if now >= *give_up_at {
            let restore = window.hidden;
            self.windows.remove(index);
            return MissOutcome::GiveUp { restore };
        }
        *next_attempt = now + CAPTURE_RETRY_INTERVAL;
        if !*uia_started && now >= *uia_at {
            *uia_started = true;
            window.hidden = false;
            return MissOutcome::StartUiaFallback;
        }
        MissOutcome::Retry
    }

    /// Records the tabs read while watching for a late selection and returns
    /// the follow-up event when the watched tab gained one.
    pub(crate) fn selection_polled(
        &mut self,
        hwnd: isize,
        tabs: &[InterceptedExplorerTab],
        now: Instant,
    ) -> Option<InterceptedExplorerEvent> {
        let window = self.find_mut(hwnd)?;
        let Phase::WatchingSelection {
            request_id,
            location,
            next_poll,
            until,
        } = &mut window.phase
        else {
            return None;
        };
        let found = tabs
            .iter()
            .filter(|tab| tab.location == *location)
            .find_map(|tab| tab.selected_item.clone());
        if let Some(item) = found {
            let event = InterceptedExplorerEvent::LateSelection {
                request_id: *request_id,
                location: location.clone(),
                item,
            };
            window.phase = Phase::closing(now);
            return Some(event);
        }
        if now >= *until {
            window.phase = Phase::closing(now);
        } else {
            *next_poll = now + CAPTURE_RETRY_INTERVAL;
        }
        None
    }

    /// Records a posted close request.
    pub(crate) fn close_posted(&mut self, hwnd: isize, now: Instant) -> CloseOutcome {
        let Some(index) = self.index(hwnd) else {
            return CloseOutcome::Retrying;
        };
        let window = &mut self.windows[index];
        let Phase::Closing {
            next_post,
            deadline,
        } = &mut window.phase
        else {
            return CloseOutcome::Retrying;
        };
        if now >= *deadline {
            let restore = window.hidden;
            self.windows.remove(index);
            return CloseOutcome::TimedOut { restore };
        }
        *next_post = now + CLOSE_RETRY_INTERVAL;
        CloseOutcome::Retrying
    }

    /// Forgets a destroyed window and returns when it was detected.
    pub(crate) fn window_gone(&mut self, hwnd: isize) -> Option<Instant> {
        let index = self.index(hwnd)?;
        Some(self.windows.remove(index).detected)
    }

    /// Gives back every window whose tab was not delivered yet, because
    /// interception is stopping or pausing, and returns the hidden ones the
    /// caller must show again. Windows whose tab was delivered keep closing.
    pub(crate) fn release_pending(&mut self, now: Instant) -> Vec<isize> {
        let mut restore = Vec::new();
        self.windows.retain_mut(|window| match window.phase {
            Phase::Capturing { .. } => {
                if window.hidden {
                    restore.push(window.hwnd);
                }
                false
            }
            Phase::WatchingSelection { .. } => {
                window.phase = Phase::closing(now);
                true
            }
            Phase::Closing { .. } => true,
        });
        restore
    }

    fn index(&self, hwnd: isize) -> Option<usize> {
        self.windows.iter().position(|window| window.hwnd == hwnd)
    }

    fn find(&self, hwnd: isize) -> Option<&TrackedWindow> {
        self.windows.iter().find(|window| window.hwnd == hwnd)
    }

    fn find_mut(&mut self, hwnd: isize) -> Option<&mut TrackedWindow> {
        self.windows.iter_mut().find(|window| window.hwnd == hwnd)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab(path: &str, selected: Option<&str>) -> InterceptedExplorerTab {
        InterceptedExplorerTab {
            location: LocationDescriptor::file_system(path),
            display_title: path.to_owned(),
            selected_item: selected.map(LocationDescriptor::file_system),
        }
    }

    fn request_id(event: &InterceptedExplorerEvent) -> u64 {
        match event {
            InterceptedExplorerEvent::Tab { request_id, .. }
            | InterceptedExplorerEvent::LateSelection { request_id, .. } => *request_id,
        }
    }

    #[test]
    fn tab_is_delivered_before_any_close_is_posted() {
        let start = Instant::now();
        let mut tracker = InterceptTracker::default();
        assert!(tracker.begin(7, start));
        assert_eq!(tracker.due(start), vec![(7, Step::Capture)]);
        let events = tracker.captured(7, vec![tab(r"C:\a", Some(r"C:\a\f.txt"))], false, start);
        assert_eq!(events.len(), 1);
        assert!(matches!(
            &events[0],
            InterceptedExplorerEvent::Tab { tab, .. }
                if tab.selected_item == Some(LocationDescriptor::file_system(r"C:\a\f.txt"))
        ));
        // Only after delivery does the window ask to be closed.
        assert_eq!(tracker.due(start), vec![(7, Step::PostClose)]);
    }

    #[test]
    fn window_is_never_captured_twice() {
        let start = Instant::now();
        let mut tracker = InterceptTracker::default();
        assert!(tracker.begin(7, start));
        assert!(!tracker.begin(7, start));
        assert_eq!(
            tracker
                .captured(7, vec![tab(r"C:\a", Some(r"C:\a\f"))], false, start)
                .len(),
            1
        );
        assert!(
            tracker
                .captured(7, vec![tab(r"C:\a", Some(r"C:\a\f"))], false, start)
                .is_empty()
        );
        assert!(
            tracker
                .captured(99, vec![tab(r"C:\a", None)], false, start)
                .is_empty()
        );
    }

    #[test]
    fn hidden_window_is_restored_when_capture_fails() {
        let start = Instant::now();
        let mut tracker = InterceptTracker::default();
        tracker.begin(7, start);
        assert_eq!(tracker.capture_missed(7, start), MissOutcome::Retry);
        assert_eq!(
            tracker.next_due_in(start),
            Some(CAPTURE_RETRY_INTERVAL),
            "retries are timed, not slept"
        );
        let uia = start + HIDDEN_CAPTURE_BUDGET;
        assert!(tracker.is_hidden(7));
        assert_eq!(
            tracker.capture_missed(7, uia),
            MissOutcome::StartUiaFallback
        );
        assert!(!tracker.is_hidden(7));
        assert_eq!(tracker.capture_missed(7, uia), MissOutcome::Retry);
        // The UIA fallback already showed the window, so nothing to restore.
        let end = start + HIDDEN_CAPTURE_BUDGET + UIA_CAPTURE_BUDGET;
        assert_eq!(
            tracker.capture_missed(7, end),
            MissOutcome::GiveUp { restore: false }
        );
        assert!(!tracker.contains(7));
    }

    #[test]
    fn hidden_window_that_skipped_the_fallback_is_restored_on_give_up() {
        let start = Instant::now();
        let mut tracker = InterceptTracker::default();
        tracker.begin(7, start);
        let end = start + HIDDEN_CAPTURE_BUDGET + UIA_CAPTURE_BUDGET;
        assert_eq!(
            tracker.capture_missed(7, end),
            MissOutcome::GiveUp { restore: true }
        );
    }

    #[test]
    fn stop_or_pause_restores_hidden_pending_windows_and_keeps_closing_delivered_ones() {
        let start = Instant::now();
        let mut tracker = InterceptTracker::default();
        tracker.begin(1, start);
        tracker.begin(2, start);
        tracker.begin(3, start);
        tracker.captured(2, vec![tab(r"C:\b", None)], false, start);
        tracker.captured(3, vec![tab(r"C:\c", Some(r"C:\c\x"))], false, start);
        assert_eq!(tracker.release_pending(start), vec![1]);
        assert!(!tracker.contains(1));
        assert_eq!(
            tracker.due(start),
            vec![(2, Step::PostClose), (3, Step::PostClose)]
        );
    }

    #[test]
    fn close_is_reposted_until_deadline_then_window_is_restored() {
        let start = Instant::now();
        let mut tracker = InterceptTracker::default();
        tracker.begin(7, start);
        tracker.captured(7, vec![tab(r"C:\a", Some(r"C:\a\f"))], false, start);
        assert_eq!(tracker.close_posted(7, start), CloseOutcome::Retrying);
        assert!(tracker.due(start).is_empty());
        assert_eq!(tracker.next_due_in(start), Some(CLOSE_RETRY_INTERVAL));
        let later = start + CLOSE_RETRY_INTERVAL;
        assert_eq!(tracker.due(later), vec![(7, Step::PostClose)]);
        assert_eq!(tracker.close_posted(7, later), CloseOutcome::Retrying);
        assert_eq!(
            tracker.close_posted(7, start + CLOSE_DEADLINE),
            CloseOutcome::TimedOut { restore: true }
        );
        assert!(!tracker.contains(7));
    }

    #[test]
    fn destroyed_window_is_forgotten() {
        let start = Instant::now();
        let mut tracker = InterceptTracker::default();
        tracker.begin(7, start);
        tracker.captured(7, vec![tab(r"C:\a", Some(r"C:\a\f"))], false, start);
        assert_eq!(tracker.window_gone(7), Some(start));
        assert_eq!(tracker.window_gone(7), None);
        assert_eq!(tracker.next_due_in(start), None);
    }

    #[test]
    fn late_selection_follows_the_delivered_tab() {
        let start = Instant::now();
        let mut tracker = InterceptTracker::default();
        tracker.begin(7, start);
        let events = tracker.captured(7, vec![tab(r"C:\a", None)], false, start);
        let id = request_id(&events[0]);
        assert!(tracker.due(start).is_empty());
        let poll = start + CAPTURE_RETRY_INTERVAL;
        assert_eq!(tracker.due(poll), vec![(7, Step::PollSelection)]);
        assert_eq!(
            tracker.selection_polled(7, &[tab(r"C:\a", None)], poll),
            None
        );
        let later = poll + CAPTURE_RETRY_INTERVAL;
        // A different folder's selection is not the watched tab's.
        assert_eq!(
            tracker.selection_polled(7, &[tab(r"C:\other", Some(r"C:\other\x"))], later),
            None
        );
        let event = tracker
            .selection_polled(7, &[tab(r"C:\a", Some(r"C:\a\f.txt"))], later)
            .expect("late selection");
        assert_eq!(
            event,
            InterceptedExplorerEvent::LateSelection {
                request_id: id,
                location: LocationDescriptor::file_system(r"C:\a"),
                item: LocationDescriptor::file_system(r"C:\a\f.txt"),
            }
        );
        assert_eq!(tracker.due(later), vec![(7, Step::PostClose)]);
    }

    #[test]
    fn late_selection_watch_is_bounded() {
        let start = Instant::now();
        let mut tracker = InterceptTracker::default();
        tracker.begin(7, start);
        tracker.captured(7, vec![tab(r"C:\a", None)], false, start);
        let end = start + LATE_SELECTION_WINDOW;
        assert_eq!(tracker.selection_polled(7, &[], end), None);
        assert_eq!(tracker.due(end), vec![(7, Step::PostClose)]);
    }

    #[test]
    fn uia_capture_and_multi_tab_windows_close_without_watching() {
        let start = Instant::now();
        let mut tracker = InterceptTracker::default();
        tracker.begin(1, start);
        tracker.begin(2, start);
        tracker.captured(1, vec![tab(r"C:\a", None)], true, start);
        let events = tracker.captured(
            2,
            vec![tab(r"C:\a", None), tab(r"C:\b", None)],
            false,
            start,
        );
        assert_ne!(request_id(&events[0]), request_id(&events[1]));
        assert_eq!(
            tracker.due(start),
            vec![(1, Step::PostClose), (2, Step::PostClose)]
        );
    }
}
