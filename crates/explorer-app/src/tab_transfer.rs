//! Moves one tab between independently launched Windows explorer windows.

#![expect(
    unsafe_code,
    reason = "window hit testing and ownership use Win32 HWNDs"
)]

use std::{
    collections::HashMap,
    env, fs, io,
    io::Read as _,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::OnceLock,
    time::{Duration, Instant},
};

use explorer_model::{ExplorerWindowState, PersistedTab, TabId, TabState};
use explorer_ui::{TabTransferEvent, TabTransferPort};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use windows::{
    Win32::{
        Foundation::{HANDLE, HWND, POINT, RECT},
        Graphics::Gdi::{
            ClientToScreen, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO,
            MonitorFromPoint, ScreenToClient,
        },
        UI::HiDpi::GetDpiForWindow,
        UI::WindowsAndMessaging::{
            AllowSetForegroundWindow, GA_ROOT, GetAncestor, GetPropW, GetWindowRect,
            GetWindowThreadProcessId, RemovePropW, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER,
            SetForegroundWindow, SetPropW, SetWindowPos, WindowFromPoint,
        },
    },
    core::{PCWSTR, w},
};

use crate::explorer_import::{
    INITIAL_TABS_ENV, INITIAL_TABS_FILE_ENV, RESTORE_TAB_INDEX_ENV, RESTORE_WINDOW_ID_ENV,
    WIN_E_ENV,
};
use crate::tab_drag_preview::TabDragPreview;

const LAUNCH_ARGUMENT: &str = "--receive-moved-tab=";
const WINDOW_PROPERTY: PCWSTR = w!("SuperExplorer.TabTransfer.v1");
const WINDOW_SUPPORTS_TAB_PLACEMENT: usize = 2;
const MAX_PAYLOAD: u64 = 1024 * 1024;
const WAIT_FOR_RECEIPT: Duration = Duration::from_secs(45);
static DETACHED_WINDOW: OnceLock<(Uuid, POINT)> = OnceLock::new();

#[derive(Serialize, Deserialize)]
struct DetachedTab {
    tab: PersistedTab,
    x: i32,
    y: i32,
}

#[derive(Serialize, Deserialize)]
struct PlacedTab<T> {
    tab: T,
    drop_client_point: (f32, f32),
}

#[derive(Deserialize)]
#[serde(untagged)]
enum IncomingTab {
    Placed(PlacedTab<PersistedTab>),
    Existing(PersistedTab),
}

struct PendingMove {
    request: PathBuf,
    destination: PendingDestination,
    deadline: Instant,
}

enum PendingDestination {
    Window { hwnd: HWND, pid: u32 },
    NewProcess(Child),
}

impl PendingDestination {
    fn closed(&mut self) -> bool {
        match self {
            Self::Window { hwnd, pid } => unsafe {
                GetPropW(*hwnd, WINDOW_PROPERTY).is_invalid() || window_process(*hwnd) != Some(*pid)
            },
            Self::NewProcess(child) => child.try_wait().is_ok_and(|status| status.is_some()),
        }
    }
}

fn window_process(hwnd: HWND) -> Option<u32> {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    (pid != 0).then_some(pid)
}

pub struct WindowTabTransfer {
    hwnd: HWND,
    root: PathBuf,
    inbox: PathBuf,
    pending: HashMap<Uuid, PendingMove>,
    next_poll: Instant,
    preview: Option<TabDragPreview>,
}

impl WindowTabTransfer {
    pub fn register(raw_hwnd: u64) -> Option<Self> {
        Self::register_window(HWND(raw_hwnd as usize as *mut _), transfer_root())
    }

    fn register_window(hwnd: HWND, root: PathBuf) -> Option<Self> {
        let inbox = inbox_path(&root, std::process::id(), hwnd);
        // Older windows recognize any nonzero value as a tab destination.
        unsafe {
            SetPropW(
                hwnd,
                WINDOW_PROPERTY,
                Some(HANDLE(WINDOW_SUPPORTS_TAB_PLACEMENT as *mut _)),
            )
        }
        .ok()?;
        Some(Self {
            hwnd,
            root,
            inbox,
            pending: HashMap::new(),
            next_poll: Instant::now(),
            preview: None,
        })
    }

    fn merge_target(&self, target: HWND) -> bool {
        target != self.hwnd && !unsafe { GetPropW(target, WINDOW_PROPERTY) }.is_invalid()
    }

    fn preview_at(&mut self, target: HWND, point: POINT, title: &str, can_show_content: bool) {
        let merge = self.merge_target(target);
        if self.preview.is_none() {
            self.preview = TabDragPreview::new(self.hwnd, can_show_content);
        }
        if let Some(preview) = &mut self.preview {
            preview.position(point, if merge { target } else { self.hwnd }, title, merge);
        }
    }

    fn drop_window(&self, (x, y): (i32, i32)) -> Option<(HWND, POINT)> {
        let mut point = POINT { x, y };
        if !unsafe { ClientToScreen(self.hwnd, &mut point) }.as_bool() {
            return None;
        }
        let window = unsafe { WindowFromPoint(point) };
        Some((unsafe { GetAncestor(window, GA_ROOT) }, point))
    }

    fn send_to_window(&self, hwnd: HWND, ticket: Uuid, payload: &[u8]) -> io::Result<PendingMove> {
        let pid = window_process(hwnd).ok_or(io::ErrorKind::NotFound)?;
        let request = publish_to_inbox(&inbox_path(&self.root, pid, hwnd), ticket, payload)?;
        let _ = unsafe { AllowSetForegroundWindow(pid) };
        Ok(PendingMove {
            request,
            destination: PendingDestination::Window { hwnd, pid },
            deadline: Instant::now() + WAIT_FOR_RECEIPT,
        })
    }

    fn send_to_new_window(&self, ticket: Uuid, payload: &[u8]) -> io::Result<PendingMove> {
        let exe = env::current_exe()?;
        let request = launch_path(&self.root, ticket);
        write_atomic(&request, payload)?;
        let child = Command::new(exe)
            .arg(format!("{LAUNCH_ARGUMENT}{ticket}"))
            .env_remove(WIN_E_ENV)
            .env_remove(INITIAL_TABS_ENV)
            .env_remove(INITIAL_TABS_FILE_ENV)
            .env_remove(RESTORE_WINDOW_ID_ENV)
            .env_remove(RESTORE_TAB_INDEX_ENV)
            .env_remove("EXPLORER_INITIAL_PATH")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        match child {
            Ok(child) => {
                let _ = unsafe { AllowSetForegroundWindow(child.id()) };
                Ok(PendingMove {
                    request,
                    destination: PendingDestination::NewProcess(child),
                    deadline: Instant::now() + WAIT_FOR_RECEIPT,
                })
            }
            Err(error) => {
                let _ = fs::remove_file(request);
                Err(error)
            }
        }
    }
}

impl TabTransferPort for WindowTabTransfer {
    fn preview(&mut self, title: &str, can_show_content: bool, client_point: (i32, i32)) {
        let Some((target, point)) = self.drop_window(client_point) else {
            self.clear_preview();
            return;
        };
        self.preview_at(target, point, title, can_show_content);
    }

    fn clear_preview(&mut self) {
        self.preview.take();
    }

    fn send(&mut self, tab: &PersistedTab, client_point: (i32, i32)) -> Option<u128> {
        let (target, point) = self.drop_window(client_point)?;
        let ticket = Uuid::new_v4();
        let detach = !self.merge_target(target);
        let payload = if detach {
            serde_json::to_vec(&DetachedTab {
                tab: tab.clone(),
                x: point.x,
                y: point.y,
            })
        } else {
            merged_tab_payload(tab, target, point)
        }
        .ok()?;
        if payload.len() as u64 > MAX_PAYLOAD {
            return None;
        }
        let pending = if detach {
            self.send_to_new_window(ticket, &payload)
        } else {
            self.send_to_window(target, ticket, &payload)
        };
        match pending {
            Ok(pending) => {
                self.pending.insert(ticket, pending);
                Some(ticket.as_u128())
            }
            Err(error) => {
                tracing::warn!(%error, "could not send moved tab");
                None
            }
        }
    }

    fn drain(&mut self) -> Vec<TabTransferEvent> {
        let now = Instant::now();
        if now < self.next_poll {
            return Vec::new();
        }
        self.next_poll = now + Duration::from_millis(120);
        let mut events = Vec::new();
        self.pending.retain(|ticket, entry| {
            let receipt = receipt_path(&self.root, *ticket);
            // Check closure first so a receipt written just before exit still wins.
            let unavailable = now >= entry.deadline || entry.destination.closed();
            let accepted = fs::read(&receipt)
                .ok()
                .and_then(|bytes| match bytes.as_slice() {
                    b"1" => Some(true),
                    b"0" => Some(false),
                    _ => None,
                });
            if let Some(accepted) = accepted.or(unavailable.then_some(false)) {
                let _ = fs::remove_file(&entry.request);
                let _ = fs::remove_file(receipt);
                events.push(TabTransferEvent::Finished {
                    ticket: ticket.as_u128(),
                    accepted,
                });
                return false;
            }
            true
        });
        if let Ok(entries) = fs::read_dir(&self.inbox) {
            for entry in entries.flatten().take(16) {
                let path = entry.path();
                let Some(ticket) = file_ticket(&path) else {
                    continue;
                };
                let Ok(incoming) = read_payload::<IncomingTab>(&path) else {
                    let _ = fs::remove_file(path);
                    self.respond(ticket.as_u128(), false);
                    continue;
                };
                if fs::remove_file(path).is_ok() {
                    let (tab, drop_client_point) = match incoming {
                        IncomingTab::Placed(placed) => (placed.tab, Some(placed.drop_client_point)),
                        IncomingTab::Existing(tab) => (tab, None),
                    };
                    events.push(TabTransferEvent::Incoming {
                        ticket: ticket.as_u128(),
                        tab: Box::new(tab),
                        drop_client_point,
                    });
                }
            }
        }
        // Apply arrivals first so a simultaneous move cannot close the recipient's window.
        events.sort_by_key(|event| matches!(event, TabTransferEvent::Finished { .. }));
        events
    }

    fn respond(&mut self, ticket: u128, accepted: bool) {
        write_receipt(&self.root, Uuid::from_u128(ticket), accepted);
        if accepted {
            let hwnd = self.hwnd.0 as usize;
            let _ = std::thread::Builder::new()
                .name("tab-merge-focus".into())
                .spawn(move || {
                    let _ = unsafe { SetForegroundWindow(HWND(hwnd as *mut _)) };
                });
        }
    }
}

impl Drop for WindowTabTransfer {
    fn drop(&mut self) {
        let _ = unsafe { RemovePropW(self.hwnd, WINDOW_PROPERTY) };
        let _ = fs::remove_dir(&self.inbox);
        for (ticket, entry) in &self.pending {
            let _ = fs::remove_file(&entry.request);
            let _ = fs::remove_file(receipt_path(&self.root, *ticket));
        }
    }
}

pub fn is_launch_argument(argument: &str) -> bool {
    argument
        .strip_prefix(LAUNCH_ARGUMENT)
        .is_some_and(|ticket| Uuid::parse_str(ticket).is_ok())
}

pub fn launch_ticket() -> Option<Uuid> {
    let argument = env::args_os().nth(1)?;
    Uuid::parse_str(argument.to_str()?.strip_prefix(LAUNCH_ARGUMENT)?).ok()
}

pub fn consume_launch(ticket: Uuid) -> Option<ExplorerWindowState> {
    let path = launch_path(&transfer_root(), ticket);
    let DetachedTab { tab, x, y } = read_payload(&path).ok()?;
    fs::remove_file(path).ok()?;
    let id = TabId::new();
    let tab = TabState::from_restored(id, tab.moved_history(), tab.view_settings.to_runtime())?;
    let fallback = tab.history.current()?.clone();
    let window = ExplorerWindowState::from_restored_tabs(vec![tab], id, fallback).ok()?;
    DETACHED_WINDOW.set((ticket, POINT { x, y })).ok()?;
    Some(window)
}

pub fn confirm_launch(raw_hwnd: u64) {
    if let Some(&(ticket, point)) = DETACHED_WINDOW.get() {
        // Moving a GPUI window can synchronously send WM_MOVE to its owning thread.
        let _ = std::thread::Builder::new()
            .name("detached-tab-placement".into())
            .spawn(move || {
                place_detached_window(HWND(raw_hwnd as usize as *mut _), point);
            });
        write_receipt(&transfer_root(), ticket, true);
    }
}

fn place_detached_window(hwnd: HWND, point: POINT) {
    let mut monitor = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let mut bounds = RECT::default();
    // Win32 reports both the cursor and work area in screen coordinates.
    unsafe {
        if !GetMonitorInfoW(
            MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST),
            &mut monitor,
        )
        .as_bool()
            || GetWindowRect(hwnd, &mut bounds).is_err()
        {
            return;
        }
        let area = monitor.rcWork;
        let max_x = area.left.max(area.right - (bounds.right - bounds.left));
        let max_y = area.top.max(area.bottom - (bounds.bottom - bounds.top));
        let _ = SetWindowPos(
            hwnd,
            None,
            (point.x - 80).clamp(area.left, max_x),
            (point.y - 22).clamp(area.top, max_y),
            0,
            0,
            SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOZORDER,
        );
    }
}

fn transfer_root() -> PathBuf {
    env::var_os("LOCALAPPDATA")
        .map_or_else(env::temp_dir, PathBuf::from)
        .join("SuperExplorer")
        .join("tab-transfers")
}

fn inbox_path(root: &Path, pid: u32, hwnd: HWND) -> PathBuf {
    root.join(format!("{pid}-{:x}", hwnd.0 as usize))
}

fn launch_path(root: &Path, ticket: Uuid) -> PathBuf {
    root.join("launch").join(format!("{ticket}.json"))
}

fn receipt_path(root: &Path, ticket: Uuid) -> PathBuf {
    root.join("receipts").join(format!("{ticket}.ack"))
}

fn file_ticket(path: &Path) -> Option<Uuid> {
    if path.extension()?.to_str()? != "json" {
        return None;
    }
    Uuid::parse_str(path.file_stem()?.to_str()?).ok()
}

fn publish_to_inbox(inbox: &Path, ticket: Uuid, payload: &[u8]) -> io::Result<PathBuf> {
    let request = inbox.join(format!("{ticket}.json"));
    write_atomic(&request, payload)?;
    Ok(request)
}

fn merged_tab_payload(
    tab: &PersistedTab,
    target: HWND,
    mut point: POINT,
) -> serde_json::Result<Vec<u8>> {
    let capability = unsafe { GetPropW(target, WINDOW_PROPERTY) }.0 as usize;
    if capability != WINDOW_SUPPORTS_TAB_PLACEMENT {
        return serde_json::to_vec(tab);
    }
    let dpi = unsafe { GetDpiForWindow(target) };
    if dpi == 0 || !unsafe { ScreenToClient(target, &mut point) }.as_bool() {
        return serde_json::to_vec(tab);
    }
    let scale = dpi as f32 / 96.0;
    let placed = serde_json::to_vec(&PlacedTab {
        tab,
        drop_client_point: (point.x as f32 / scale, point.y as f32 / scale),
    })?;
    if placed.len() as u64 > MAX_PAYLOAD {
        return serde_json::to_vec(tab);
    }
    Ok(placed)
}

fn read_payload<T: serde::de::DeserializeOwned>(path: &Path) -> io::Result<T> {
    let file = fs::File::open(path)?;
    if file.metadata()?.len() > MAX_PAYLOAD {
        return Err(io::ErrorKind::InvalidData.into());
    }
    serde_json::from_reader(file.take(MAX_PAYLOAD)).map_err(io::Error::other)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temporary = path.with_extension("tmp");
    let result = fs::write(&temporary, bytes).and_then(|()| fs::rename(&temporary, path));
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

fn write_receipt(root: &Path, ticket: Uuid, accepted: bool) {
    if let Err(error) = write_atomic(
        &receipt_path(root, ticket),
        if accepted { b"1" } else { b"0" },
    ) {
        tracing::warn!(%error, "could not confirm moved tab");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use explorer_model::{HistoryEntry, LocationDescriptor};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_OVERLAPPEDWINDOW,
    };

    struct TestWindow(HWND);

    impl TestWindow {
        fn new() -> Self {
            Self(unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("STATIC"),
                    w!("SuperExplorer tab transfer fixture"),
                    WS_OVERLAPPEDWINDOW,
                    0,
                    0,
                    160,
                    100,
                    None,
                    None,
                    None,
                    None,
                )
                .unwrap()
            })
        }

        fn register(&self, root: &Path) -> WindowTabTransfer {
            WindowTabTransfer::register_window(self.0, root.to_owned()).unwrap()
        }
    }

    impl Drop for TestWindow {
        fn drop(&mut self) {
            let _ = unsafe { DestroyWindow(self.0) };
        }
    }

    #[test]
    fn moved_tab_reaches_only_the_registered_window_and_requires_a_receipt() {
        let directory = tempfile::tempdir().unwrap();
        let source_window = TestWindow::new();
        let destination_window = TestWindow::new();
        let control_window = TestWindow::new();
        let mut source = source_window.register(directory.path());
        let mut destination = destination_window.register(directory.path());
        let mut control = control_window.register(directory.path());
        let mut origin = POINT::default();
        assert!(unsafe { ClientToScreen(source_window.0, &mut origin) }.as_bool());
        let (_, point) = source.drop_window((-60, 140)).unwrap();
        assert_eq!((point.x, point.y), (origin.x - 60, origin.y + 140));
        let tab = PersistedTab::from_runtime(&TabState::new(HistoryEntry::new(
            LocationDescriptor::file_system(r"D:\fixture"),
            "fixture",
        )))
        .unwrap();
        unsafe {
            SetPropW(
                destination_window.0,
                WINDOW_PROPERTY,
                Some(HANDLE(1usize as *mut _)),
            )
        }
        .unwrap();
        let payload = merged_tab_payload(&tab, destination_window.0, point).unwrap();
        assert_eq!(
            serde_json::from_slice::<PersistedTab>(&payload).unwrap(),
            tab
        );
        let ticket = Uuid::new_v4();
        let pending = source
            .send_to_window(destination_window.0, ticket, &payload)
            .unwrap();
        assert!(pending.request.starts_with(&destination.inbox));
        source.pending.insert(ticket, pending);

        assert!(source.drain().is_empty());
        assert!(control.drain().is_empty());
        let events = destination.drain();
        assert!(
            matches!(&events[..], [TabTransferEvent::Incoming { ticket: received, tab: received_tab, drop_client_point: None }]
            if *received == ticket.as_u128() && **received_tab == tab)
        );
        destination.next_poll = Instant::now();
        assert!(destination.drain().is_empty());
        source.next_poll = Instant::now();
        assert!(source.drain().is_empty());
        write_receipt(directory.path(), ticket, true);
        source.next_poll = Instant::now();
        assert!(matches!(
            &source.drain()[..],
            [TabTransferEvent::Finished { accepted: true, .. }]
        ));
        assert!(!receipt_path(directory.path(), ticket).exists());

        let unclaimed = Uuid::new_v4();
        let mut pending = source
            .send_to_window(destination_window.0, unclaimed, &payload)
            .unwrap();
        let request = pending.request.clone();
        pending.deadline = Instant::now();
        source.pending.insert(unclaimed, pending);
        source.next_poll = Instant::now();
        assert!(matches!(
            &source.drain()[..],
            [TabTransferEvent::Finished {
                accepted: false,
                ..
            }]
        ));
        assert!(!request.exists());
    }

    #[test]
    fn vanished_destination_releases_the_source_before_timeout_and_preserves_written_receipts() {
        let directory = tempfile::tempdir().unwrap();
        let source_window = TestWindow::new();
        let mut source = source_window.register(directory.path());
        for confirm in [false, true] {
            let ticket = Uuid::new_v4();
            let destination_window = TestWindow::new();
            let destination = destination_window.register(directory.path());
            let pending = source
                .send_to_window(destination_window.0, ticket, b"test ticket")
                .unwrap();
            let request = pending.request.clone();
            source.pending.insert(ticket, pending);
            if confirm {
                write_receipt(directory.path(), ticket, true);
            }
            drop(destination);
            drop(destination_window);
            source.next_poll = Instant::now();
            assert!(
                matches!(&source.drain()[..], [TabTransferEvent::Finished { ticket: id, accepted }]
                if *id == ticket.as_u128() && *accepted == confirm)
            );
            assert!(!request.exists());
        }
    }

    const PEER_FIXTURE_ROOT: &str = "SUPEREXPLORER_TAB_TRANSFER_PEER_TEST_ROOT";

    #[test]
    fn moved_tab_reaches_a_registered_window_in_another_process() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let mut child = Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                "tab_transfer::tests::receive_tab_in_peer_process",
                "--ignored",
            ])
            .env(PEER_FIXTURE_ROOT, root)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let source_window = TestWindow::new();
        let mut source = source_window.register(root);
        let deadline = Instant::now() + Duration::from_secs(8);
        let hwnd = loop {
            if let Ok(raw) = fs::read_to_string(root.join("ready.txt")) {
                break HWND(raw.parse::<usize>().unwrap() as *mut _);
            }
            assert!(
                Instant::now() < deadline && child.try_wait().unwrap().is_none(),
                "peer did not register a window"
            );
            std::thread::sleep(Duration::from_millis(15));
        };
        assert_eq!(window_process(hwnd), Some(child.id()));
        assert!(!unsafe { GetPropW(hwnd, WINDOW_PROPERTY) }.is_invalid());
        let tab = PersistedTab::from_runtime(&TabState::new(HistoryEntry::new(
            LocationDescriptor::file_system(r"D:\peer fixture"),
            "peer fixture",
        )))
        .unwrap();
        let ticket = Uuid::new_v4();
        let mut point = POINT { x: 40, y: 18 };
        assert!(unsafe { ClientToScreen(hwnd, &mut point) }.as_bool());
        let payload = merged_tab_payload(&tab, hwnd, point).unwrap();
        let sent = source.send_to_window(hwnd, ticket, &payload).unwrap();
        source.pending.insert(ticket, sent);
        assert!(child.wait().unwrap().success());
        assert!(
            matches!(&source.drain()[..], [TabTransferEvent::Finished { ticket: received, accepted: true }]
            if *received == ticket.as_u128())
        );
    }

    #[test]
    #[ignore = "creates private Windows desktop windows without switching the interactive desktop"]
    fn native_hover_shows_a_merge_preview_before_the_tab_is_sent() {
        use windows::Win32::{
            System::{
                StationsAndDesktops::{
                    CloseDesktop, CreateDesktopW, DESKTOP_CONTROL_FLAGS, DESKTOP_CREATEWINDOW,
                    DESKTOP_READOBJECTS, DESKTOP_WRITEOBJECTS, GetThreadDesktop, HDESK,
                    SetThreadDesktop,
                },
                Threading::GetCurrentThreadId,
            },
            UI::WindowsAndMessaging::{GetWindowTextW, IsWindow, IsWindowVisible, SWP_SHOWWINDOW},
        };

        struct PrivateDesktop {
            original: HDESK,
            isolated: HDESK,
        }
        impl Drop for PrivateDesktop {
            fn drop(&mut self) {
                unsafe {
                    let _ = SetThreadDesktop(self.original);
                    let _ = CloseDesktop(self.isolated);
                }
            }
        }

        std::thread::spawn(|| {
            let name = windows::core::HSTRING::from(format!("SuperExplorerTabTest-{}", Uuid::new_v4()));
            let desktop = unsafe {
                PrivateDesktop {
                    original: GetThreadDesktop(GetCurrentThreadId()).unwrap(),
                    isolated: CreateDesktopW(
                        &name, PCWSTR::null(), None, DESKTOP_CONTROL_FLAGS(0),
                        DESKTOP_CREATEWINDOW.0 | DESKTOP_READOBJECTS.0 | DESKTOP_WRITEOBJECTS.0, None,
                    ).unwrap(),
                }
            };
            unsafe { SetThreadDesktop(desktop.isolated) }.unwrap();
            let directory = tempfile::tempdir().unwrap();
            let source_window = TestWindow::new();
            let destination_window = TestWindow::new();
            let mut source = source_window.register(directory.path());
            let mut destination = destination_window.register(directory.path());
            unsafe {
                SetWindowPos(source_window.0, None, 40, 40, 240, 180, SWP_NOACTIVATE | SWP_SHOWWINDOW).unwrap();
                SetWindowPos(destination_window.0, None, 400, 40, 250, 180, SWP_NOACTIVATE | SWP_SHOWWINDOW).unwrap();
            }
            // WindowFromPoint is tied to the input desktop. Use the registered fixture HWND
            // on this private desktop so preview painting can be checked without switching it.
            source.preview_at(source_window.0, POINT { x: 80, y: 120 }, "Fixture tab", true);
            let preview = source.preview.as_ref().unwrap().window_handle();
            let mut caption = [0_u16; 64];
            let length = unsafe { GetWindowTextW(preview, &mut caption) } as usize;
            assert_eq!(String::from_utf16_lossy(&caption[..length]), "Fixture tab");
            source.preview_at(destination_window.0, POINT { x: 470, y: 120 }, "Fixture tab", false);
            assert_eq!(source.preview.as_ref().unwrap().window_handle(), preview);
            assert!(unsafe { IsWindowVisible(preview) }.as_bool());
            let length = unsafe { GetWindowTextW(preview, &mut caption) } as usize;
            assert_eq!(String::from_utf16_lossy(&caption[..length]), "+ Fixture tab");
            assert!(source.pending.is_empty());
            assert!(destination.drain().is_empty());

            source.clear_preview();
            assert!(!unsafe { IsWindow(Some(preview)) }.as_bool());
            let tab = PersistedTab::from_runtime(&TabState::new(HistoryEntry::new(
                LocationDescriptor::file_system(r"D:\fixture"), "Fixture tab",
            ))).unwrap();
            let ticket = Uuid::new_v4();
            let pending = source.send_to_window(destination_window.0, ticket, &serde_json::to_vec(&tab).unwrap()).unwrap();
            source.pending.insert(ticket, pending);
            destination.next_poll = Instant::now();
            assert!(matches!(destination.drain().as_slice(), [TabTransferEvent::Incoming { ticket: received, tab: received_tab, drop_client_point: None }]
                if *received == ticket.as_u128() && **received_tab == tab));
        }).join().unwrap();
    }

    #[test]
    #[ignore = "launched by the native cross-process tab transfer test"]
    fn receive_tab_in_peer_process() {
        let Some(root) = env::var_os(PEER_FIXTURE_ROOT).map(PathBuf::from) else {
            return;
        };
        let window = TestWindow::new();
        let mut endpoint = window.register(&root);
        write_atomic(
            &root.join("ready.txt"),
            (window.0.0 as usize).to_string().as_bytes(),
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            if let [
                TabTransferEvent::Incoming {
                    ticket,
                    tab,
                    drop_client_point,
                },
            ] = endpoint.drain().as_slice()
            {
                assert_eq!(
                    tab.current.location,
                    LocationDescriptor::file_system(r"D:\peer fixture")
                );
                let scale = unsafe { GetDpiForWindow(window.0) } as f32 / 96.0;
                assert_eq!(*drop_client_point, Some((40.0 / scale, 18.0 / scale)));
                write_receipt(&root, Uuid::from_u128(*ticket), true);
                return;
            }
            assert!(
                Instant::now() < deadline,
                "no tab arrived at the peer window"
            );
            std::thread::sleep(Duration::from_millis(15));
        }
    }
}
