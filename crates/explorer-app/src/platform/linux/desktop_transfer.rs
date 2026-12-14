//! GPUI-backed clipboard and drag source for the Linux shell service.
//!
//! The Wayland/X11 clipboard and drag source belong to GPUI's platform, which lives on the UI
//! thread. Service workers send requests over a channel and wait for the reply; a task on the UI
//! thread ([`install`]) serves them and samples the clipboard so [`GpuiDesktop::sequence`] (read
//! without blocking, also from the UI thread) changes whenever another program replaces it.

use std::{
    hash::{Hash as _, Hasher as _},
    path::PathBuf,
    sync::{
        Arc, Mutex, OnceLock, PoisonError,
        atomic::{AtomicU32, Ordering},
        mpsc,
    },
    thread::ThreadId,
    time::Duration,
};

use explorer_linux_fileops::{
    clipboard::{MIME_GNOME_COPIED_FILES, MIME_URI_LIST},
    transfer::DesktopTransfer,
};

/// Longest a worker waits for the UI thread before treating the clipboard as unavailable.
const REPLY_TIMEOUT: Duration = Duration::from_secs(3);
/// UI-thread service interval for queued requests.
const SERVE_INTERVAL: Duration = Duration::from_millis(15);
/// Clipboard sampling interval (in serve ticks) for change detection.
const SAMPLE_EVERY_TICKS: u32 = 60;

enum Request {
    Write(Vec<(String, Vec<u8>)>, mpsc::SyncSender<bool>),
    Read(String, mpsc::SyncSender<Option<Vec<u8>>>),
    Types(mpsc::SyncSender<Vec<String>>),
    Drag(Vec<(PathBuf, bool)>, mpsc::SyncSender<bool>),
}

pub struct GpuiDesktop {
    requests: Mutex<mpsc::Sender<Request>>,
    sequence: AtomicU32,
    ui_thread: OnceLock<ThreadId>,
}

struct Shared {
    desktop: Arc<GpuiDesktop>,
    receiver: Mutex<Option<mpsc::Receiver<Request>>>,
}

fn shared() -> &'static Shared {
    static SHARED: OnceLock<Shared> = OnceLock::new();
    SHARED.get_or_init(|| {
        let (sender, receiver) = mpsc::channel();
        Shared {
            desktop: Arc::new(GpuiDesktop {
                requests: Mutex::new(sender),
                sequence: AtomicU32::new(1),
                ui_thread: OnceLock::new(),
            }),
            receiver: Mutex::new(Some(receiver)),
        }
    })
}

/// The process-wide desktop bridge (requests queue until [`install`] runs).
pub fn desktop() -> Arc<GpuiDesktop> {
    Arc::clone(&shared().desktop)
}

/// Starts serving desktop requests on the UI thread. Call once from the application's `run`.
pub fn install(cx: &mut gpui::App) {
    let Some(receiver) = shared()
        .receiver
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take()
    else {
        return;
    };
    let desktop = desktop();
    let _ = desktop.ui_thread.set(std::thread::current().id());
    cx.spawn(async move |cx| {
        let mut tick = 0_u32;
        let mut last_signature = None;
        loop {
            cx.background_executor().timer(SERVE_INTERVAL).await;
            while let Ok(request) = receiver.try_recv() {
                cx.update(|cx| serve(cx, &desktop, request));
            }
            tick = tick.wrapping_add(1);
            if tick.is_multiple_of(SAMPLE_EVERY_TICKS) {
                let signature = cx.update(clipboard_signature);
                if last_signature.is_some_and(|last| last != signature) {
                    desktop.sequence.fetch_add(1, Ordering::Relaxed);
                }
                last_signature = Some(signature);
            }
        }
    })
    .detach();
}

fn serve(cx: &mut gpui::App, desktop: &GpuiDesktop, request: Request) {
    match request {
        Request::Write(formats, reply) => {
            let written = cx.write_clipboard_formats(formats);
            if written {
                desktop.sequence.fetch_add(1, Ordering::Relaxed);
            }
            let _ = reply.send(written);
        }
        Request::Read(mime_type, reply) => {
            let _ = reply.send(cx.read_clipboard_format(&mime_type));
        }
        Request::Types(reply) => {
            let _ = reply.send(cx.clipboard_format_types());
        }
        Request::Drag(paths, reply) => {
            let window = cx
                .active_window()
                .or_else(|| cx.windows().into_iter().next());
            let started = window.is_some_and(|window| {
                window
                    .update(cx, |_, window, _| {
                        window.start_file_drag(gpui::FileDragPaths::new(paths))
                    })
                    .unwrap_or(false)
            });
            let _ = reply.send(started);
        }
    }
}

/// Hash of the offered types plus the file list, so file-list changes are seen even when two
/// programs offer the same targets. Other payloads are not read (they may be large images).
fn clipboard_signature(cx: &mut gpui::App) -> u64 {
    let types = cx.clipboard_format_types();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    types.hash(&mut hasher);
    for mime in [MIME_GNOME_COPIED_FILES, MIME_URI_LIST] {
        if types.iter().any(|offered| offered == mime) {
            cx.read_clipboard_format(mime).hash(&mut hasher);
            break;
        }
    }
    hasher.finish()
}

impl GpuiDesktop {
    fn on_ui_thread(&self) -> bool {
        self.ui_thread
            .get()
            .is_some_and(|id| *id == std::thread::current().id())
    }

    fn ask<T>(&self, make: impl FnOnce(mpsc::SyncSender<T>) -> Request, fallback: T) -> T {
        if self.on_ui_thread() {
            // The UI thread serves these requests; waiting here would deadlock.
            tracing::warn!("desktop clipboard request issued from the UI thread; ignored");
            return fallback;
        }
        let (reply, response) = mpsc::sync_channel(1);
        let sent = self
            .requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .send(make(reply));
        if sent.is_err() {
            return fallback;
        }
        response.recv_timeout(REPLY_TIMEOUT).unwrap_or(fallback)
    }
}

impl DesktopTransfer for GpuiDesktop {
    fn write_clipboard(&self, formats: Vec<(String, Vec<u8>)>) -> bool {
        self.ask(|reply| Request::Write(formats, reply), false)
    }

    fn read_clipboard(&self, mime_type: &str) -> Option<Vec<u8>> {
        self.ask(|reply| Request::Read(mime_type.to_owned(), reply), None)
    }

    fn clipboard_types(&self) -> Vec<String> {
        self.ask(Request::Types, Vec::new())
    }

    fn start_drag(&self, paths: Vec<(PathBuf, bool)>) -> bool {
        self.ask(|reply| Request::Drag(paths, reply), false)
    }

    fn sequence(&self) -> u32 {
        self.sequence.load(Ordering::Relaxed)
    }
}
