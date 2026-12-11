//! Shared budget for tests that drive the real desktop (popups that capture the mouse and
//! keyboard, native drag loops, synthesized keystrokes, foreground changes, Explorer windows).
//!
//! Ordinary test runs must never touch the developer's mouse or keyboard. Every such test is
//! `#[ignore]`d and additionally opts in through [`DESKTOP_INPUT_TESTS_ENV`]. Even when opted in,
//! all of them together get [`DESKTOP_INPUT_BUDGET`] of wall-clock time across every test
//! process within [`BUDGET_WINDOW`]. Context-menu popups have a tighter sub-budget inside that
//! total: at most [`CONTEXT_MENU_MAX_RUNS`] runs and [`CONTEXT_MENU_BUDGET`] of time, summed.
//!
//! A test still holding the desktop when its remaining budget runs out aborts its whole
//! process: the OS then releases any capture, hook, or popup, so a stuck test can never leave
//! the machine unusable. Nothing is retried.
//!
//! Pressing the physical Esc key at any time while a desktop-input test process is alive
//! stops it immediately and unconditionally, and marks the ledger so no later desktop-input
//! test in the window runs either. (Tests post Escape as window messages; those never change
//! the physical key state this watches.)

use std::{
    fs::OpenOptions,
    io::Write as _,
    path::PathBuf,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// Set to `1` to let desktop-input tests run at all.
pub const DESKTOP_INPUT_TESTS_ENV: &str = "EXPLORER_DESKTOP_INPUT_TESTS";

/// Total time all desktop-input tests may hold the mouse and keyboard, summed.
pub const DESKTOP_INPUT_BUDGET: Duration = Duration::from_secs(3);

/// Context-menu popup runs allowed in total (each guard is one run).
pub const CONTEXT_MENU_MAX_RUNS: usize = 3;

/// Total time all context-menu popup runs may take, summed (inside [`DESKTOP_INPUT_BUDGET`]).
pub const CONTEXT_MENU_BUDGET: Duration = Duration::from_secs(1);

/// Spending older than this no longer counts against the budget.
pub const BUDGET_WINDOW: Duration = Duration::from_secs(10 * 60);

static IN_PROCESS: Mutex<()> = Mutex::new(());
static ESC_MONITOR: std::sync::Once = std::sync::Once::new();

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Input,
    ContextMenu,
}

impl Kind {
    const fn tag(self) -> &'static str {
        match self {
            Self::Input => "input",
            Self::ContextMenu => "menu",
        }
    }
}

/// Held for exactly the span in which a test may touch the desktop's input.
#[must_use = "the desktop budget is only held while the guard is alive"]
pub struct DesktopInputGuard {
    name: &'static str,
    kind: Kind,
    started: Instant,
    finished: Arc<AtomicBool>,
    _serial: MutexGuard<'static, ()>,
}

impl Drop for DesktopInputGuard {
    fn drop(&mut self) {
        self.finished.store(true, Ordering::Release);
        let spent = self.started.elapsed();
        record_spent(self.kind, spent);
        eprintln!(
            "desktop-input test {} used {} ms of the shared budget",
            self.name,
            spent.as_millis()
        );
    }
}

/// Starts a desktop-input span for `name`.
///
/// Returns `None` (the caller should return immediately) unless [`DESKTOP_INPUT_TESTS_ENV`] is
/// `1`. Panics when the shared budget is already spent. Aborts the process if the span outlives
/// the remaining budget.
#[must_use]
pub fn desktop_input_budget(name: &'static str) -> Option<DesktopInputGuard> {
    acquire(name, Kind::Input)
}

/// Like [`desktop_input_budget`] for one context-menu popup run, which additionally counts
/// against [`CONTEXT_MENU_MAX_RUNS`] and [`CONTEXT_MENU_BUDGET`].
#[must_use]
pub fn context_menu_budget(name: &'static str) -> Option<DesktopInputGuard> {
    acquire(name, Kind::ContextMenu)
}

/// Whether desktop-input tests are opted in for this run.
pub fn desktop_input_tests_enabled() -> bool {
    std::env::var(DESKTOP_INPUT_TESTS_ENV).as_deref() == Ok("1")
}

fn acquire(name: &'static str, kind: Kind) -> Option<DesktopInputGuard> {
    if !desktop_input_tests_enabled() {
        eprintln!(
            "skipping desktop-input test {name}: set {DESKTOP_INPUT_TESTS_ENV}=1 to let it use the real mouse and keyboard"
        );
        return None;
    }
    start_escape_monitor();
    let serial = IN_PROCESS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let ledger = ledger_in_window();
    if ledger.escape_stopped {
        eprintln!("skipping desktop-input test {name}: stopped by the Esc key");
        return None;
    }
    let mut remaining = DESKTOP_INPUT_BUDGET.saturating_sub(ledger.total);
    assert!(
        !remaining.is_zero(),
        "desktop-input budget of {DESKTOP_INPUT_BUDGET:?} is spent; {name} did not run"
    );
    if kind == Kind::ContextMenu {
        assert!(
            ledger.menu_runs < CONTEXT_MENU_MAX_RUNS,
            "context-menu tests already ran {CONTEXT_MENU_MAX_RUNS} times; {name} did not run"
        );
        let menu_remaining = CONTEXT_MENU_BUDGET.saturating_sub(ledger.menu_time);
        assert!(
            !menu_remaining.is_zero(),
            "context-menu budget of {CONTEXT_MENU_BUDGET:?} is spent; {name} did not run"
        );
        remaining = remaining.min(menu_remaining);
    }
    let finished = Arc::new(AtomicBool::new(false));
    let watchdog_finished = Arc::clone(&finished);
    let started = Instant::now();
    std::thread::Builder::new()
        .name("desktop-input-watchdog".to_owned())
        .spawn(move || {
            while started.elapsed() < remaining {
                if watchdog_finished.load(Ordering::Acquire) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            if watchdog_finished.load(Ordering::Acquire) {
                return;
            }
            record_spent(kind, remaining);
            eprintln!(
                "desktop-input test {name} ran out of its remaining {remaining:?}; aborting the test process to release the mouse and keyboard"
            );
            std::process::abort();
        })
        .expect("start desktop-input watchdog");
    Some(DesktopInputGuard {
        name,
        kind,
        started,
        finished,
        _serial: serial,
    })
}

fn ledger_path() -> PathBuf {
    std::env::temp_dir().join("superexplorer-desktop-input-budget.log")
}

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis())
}

#[derive(Default)]
struct Ledger {
    escape_stopped: bool,
    total: Duration,
    menu_time: Duration,
    menu_runs: usize,
}

fn ledger_in_window() -> Ledger {
    let mut ledger = Ledger::default();
    let Ok(text) = std::fs::read_to_string(ledger_path()) else {
        return ledger;
    };
    let cutoff = now_ms().saturating_sub(BUDGET_WINDOW.as_millis());
    for line in text.lines() {
        let mut fields = line.split(' ');
        let (Some(at), Some(ms)) = (fields.next(), fields.next()) else {
            continue;
        };
        let (Ok(at), Ok(ms)) = (at.parse::<u128>(), ms.parse::<u64>()) else {
            continue;
        };
        if at < cutoff {
            continue;
        }
        let spent = Duration::from_millis(ms);
        ledger.total += spent;
        let tag = fields.next();
        if tag == Some(ESCAPE_TAG) {
            ledger.escape_stopped = true;
        }
        if tag == Some(Kind::ContextMenu.tag()) {
            ledger.menu_time += spent;
            ledger.menu_runs += 1;
        }
    }
    ledger
}

fn record_spent(kind: Kind, spent: Duration) {
    append_ledger(spent, kind.tag());
}

const ESCAPE_TAG: &str = "esc";

fn append_ledger(spent: Duration, tag: &str) {
    if let Ok(mut file) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(ledger_path())
    {
        let _ = writeln!(file, "{} {} {tag}", now_ms(), spent.as_millis());
    }
}

/// Watches the physical Esc key for the rest of this process once any desktop-input test
/// starts; a press aborts the process at once.
fn start_escape_monitor() {
    ESC_MONITOR.call_once(|| {
        let _ = std::thread::Builder::new()
            .name("desktop-input-escape".to_owned())
            .spawn(|| {
                // Ignore an Esc that was already down (or a stale press bit) when we started.
                let _ = escape_pressed();
                loop {
                    if escape_pressed() {
                        append_ledger(Duration::ZERO, ESCAPE_TAG);
                        eprintln!("Esc pressed: stopping desktop-input tests immediately");
                        std::process::abort();
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            });
    });
}

#[cfg(windows)]
#[allow(unsafe_code, reason = "reads the physical Esc key state from user32")]
fn escape_pressed() -> bool {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetAsyncKeyState(virtual_key: i32) -> i16;
    }
    const VK_ESCAPE: i32 = 0x1B;
    // SAFETY: GetAsyncKeyState takes a plain virtual-key code and has no other inputs.
    let state = unsafe { GetAsyncKeyState(VK_ESCAPE) };
    // High bit: down now. Low bit: pressed since the previous call (catches short taps).
    state < 0 || state & 1 != 0
}

#[cfg(not(windows))]
fn escape_pressed() -> bool {
    false
}
