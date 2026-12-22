#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::todo,
        clippy::unimplemented
    )
)]
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use explorer_common::configure_background_command;
use explorer_extension_protocol::{
    BrokerRequestId, CONTEXT_MENU_PREPARE, ContextMenuPayload, Frame, FrameDecoder, MessageKind,
    OperationClass, PROTOCOL_VERSION, SessionNonce, StartPayload, authenticate,
};
use std::{
    io::{BufRead as _, Read as _, Write as _},
    process::{Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

const MAXIMUM_FRAME: usize = 4 * 1024 * 1024;

fn main() {
    if std::env::args().any(|arg| arg == "--version-json") {
        println!(
            r#"{{"protocol":{PROTOCOL_VERSION},"build":"{}","arch":"x64","role":"supervisor"}}"#,
            env!("CARGO_PKG_VERSION")
        );
        return;
    }
    if run().is_err() {
        std::process::exit(2);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let nonce = nonce_from_environment()?;
    let mut decoder = FrameDecoder::new(MAXIMUM_FRAME);
    let mut input = std::io::stdin().lock();
    let mut output = std::io::stdout().lock();
    let mut buffer = [0_u8; 16 * 1024];
    let mut handshaken = false;
    let mut last_request_id = 0_u64;
    // Only context menus benefit from keeping a spare with Shell handlers already loaded.
    // The general broker can acknowledge readiness without keeping an idle worker alive.
    let prewarm_context_menu =
        std::env::var_os(explorer_extension_broker::PREWARM_CONTEXT_MENU_ENV)
            .is_some_and(|value| value == "1");
    let mut pool: Option<WorkerPool> = None;
    let mut active_preview: Option<ActivePreview> = None;
    // Keep the initialized folder background ready while the pointer moves over its rows.
    let mut prepared_menus: [Option<(ContextMenuPayload, PreparedWorker)>; 2] = [None, None];
    let mut preview_quarantine =
        explorer_extension_broker::QuarantineRegistry::new(2, Duration::from_secs(60), 256);
    loop {
        let count = input.read(&mut buffer)?;
        if count == 0 {
            decoder.finish()?;
            return Ok(());
        }
        decoder.push(&buffer[..count])?;
        while let Some(request) = decoder.next_frame()? {
            authenticate(&request, nonce)?;
            let request_number = request.request_id.0;
            let (response, shutdown) = match request.kind {
                MessageKind::Hello if !handshaken && request_number == 0 => {
                    handshaken = true;
                    if prewarm_context_menu {
                        pool = Some(WorkerPool::start(CONTEXT_MENU_SPARES));
                    }
                    (
                        Frame::new(
                            MessageKind::HelloAck,
                            0,
                            nonce,
                            request.request_id,
                            compatibility_marker().into_bytes(),
                        ),
                        false,
                    )
                }
                MessageKind::Start if handshaken && request_number > last_request_id => {
                    last_request_id = request_number;
                    let preview_digest = preview_handler_digest(&request);
                    let start_payload = StartPayload::decode(&request.payload).ok();
                    let preview_session_start = start_payload.as_ref().is_some_and(|payload| {
                        payload.operation == OperationClass::Preview
                            && payload.flags & 0x4000_0000 != 0
                    });
                    let preview_session_command = start_payload.as_ref().is_some_and(|payload| {
                        payload.operation == OperationClass::Preview
                            && payload.flags & 0x2000_0000 != 0
                    });
                    let menu_prepare = start_payload.as_ref().filter(|start| {
                        start.operation == OperationClass::ContextMenu
                            && start.flags == (0x8000_0000 | CONTEXT_MENU_PREPARE)
                    });
                    let response = if let Some(start) = menu_prepare {
                        if let Some(pid) =
                            prepare_context_menu(&mut prepared_menus, pool.as_ref(), start)
                        {
                            terminal_with_feature(
                                nonce,
                                request.request_id,
                                pid,
                                "context-menu-preparing",
                            )
                        } else {
                            terminal(nonce, request.request_id, "context-menu-unavailable")
                        }
                    } else if preview_session_command {
                        let unload = start_payload.as_ref().is_some_and(|payload| {
                            matches!(
                                explorer_extension_protocol::PreviewMessage::decode(
                                    &payload.descriptor
                                ),
                                Ok(explorer_extension_protocol::PreviewMessage::Unload { .. })
                            )
                        });
                        let response =
                            run_preview_command(&request, nonce, active_preview.as_mut());
                        if unload {
                            drop(active_preview.take());
                        }
                        response
                    } else if preview_digest.as_ref().is_some_and(|digest| {
                        preview_quarantine.is_quarantined(digest, Instant::now())
                    }) {
                        terminal(nonce, request.request_id, "preview-quarantined")
                    } else if preview_session_start {
                        drop(active_preview.take());
                        let worker = take_worker(pool.as_ref(), false);
                        let (response, session) =
                            start_preview_session(&request, nonce, &mut output, worker);
                        active_preview = session;
                        response
                    } else {
                        let context_menu = start_payload.as_ref().is_some_and(|payload| {
                            payload.operation == OperationClass::ContextMenu
                        });
                        let prepared = start_payload
                            .as_ref()
                            .filter(|start| context_menu && start.flags == 0x8000_0000)
                            .and_then(|start| take_prepared_menu(&mut prepared_menus, start));
                        let worker = prepared.or_else(|| take_worker(pool.as_ref(), context_menu));
                        let response = run_worker(&request, nonce, &mut output, worker);
                        if let Some(digest) = preview_digest
                            && preview_terminal_is_failure(&response)
                        {
                            preview_quarantine.record_failure(digest, Instant::now());
                        }
                        response
                    };
                    (response, false)
                }
                MessageKind::Shutdown if handshaken && request_number > last_request_id => {
                    last_request_id = request_number;
                    active_preview = None;
                    (
                        Frame::new(
                            MessageKind::Terminal,
                            0,
                            nonce,
                            request.request_id,
                            b"shutdown".to_vec(),
                        ),
                        true,
                    )
                }
                MessageKind::Cancel if handshaken && request_number > last_request_id => {
                    last_request_id = request_number;
                    (terminal(nonce, request.request_id, "cancelled"), false)
                }
                _ => (terminal(nonce, request.request_id, "invalid-request"), true),
            };
            output.write_all(&response.encode(MAXIMUM_FRAME)?)?;
            output.flush()?;
            if shutdown {
                return Ok(());
            }
        }
    }
}

struct ActivePreview {
    worker: PreparedWorker,
    responses: mpsc::Receiver<String>,
    _reader: std::thread::JoinHandle<()>,
}

fn start_preview_session(
    request: &Frame,
    nonce: SessionNonce,
    output: &mut impl std::io::Write,
    worker: Option<PreparedWorker>,
) -> (Frame, Option<ActivePreview>) {
    let Some(mut worker) = worker else {
        return (
            terminal(nonce, request.request_id, "worker-spawn-failed"),
            None,
        );
    };
    let worker_pid = worker.child.id();
    let Some(input) = worker.input.as_mut() else {
        return (
            terminal_with_feature(nonce, request.request_id, worker_pid, "worker-pipe-failed"),
            None,
        );
    };
    if write_worker_packet(input, &request.payload).is_err() {
        return (
            terminal_with_feature(nonce, request.request_id, worker_pid, "worker-disconnect"),
            None,
        );
    }
    let progress = Frame::new(
        MessageKind::Progress,
        worker_pid,
        nonce,
        request.request_id,
        b"preview-worker-started".to_vec(),
    );
    if progress
        .encode(MAXIMUM_FRAME)
        .ok()
        .and_then(|frame| output.write_all(&frame).ok())
        .is_none()
        || output.flush().is_err()
    {
        return (
            terminal_with_feature(nonce, request.request_id, worker_pid, "client-disconnect"),
            None,
        );
    }
    let Some(stdout) = worker.output.take() else {
        return (
            terminal_with_feature(nonce, request.request_id, worker_pid, "worker-pipe-failed"),
            None,
        );
    };
    let (sender, responses) = mpsc::sync_channel(8);
    let reader = std::thread::spawn(move || {
        let mut reader = std::io::BufReader::new(stdout);
        loop {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => return,
                Ok(_) => {
                    let line = line.trim_end_matches(['\r', '\n']).to_owned();
                    if sender.send(line).is_err() {
                        return;
                    }
                }
            }
        }
    });
    match responses.recv_timeout(Duration::from_secs(10)) {
        Ok(response) if response.starts_with("preview-ready:") => (
            Frame::new(
                MessageKind::Terminal,
                worker_pid,
                nonce,
                request.request_id,
                response.into_bytes(),
            ),
            Some(ActivePreview {
                worker,
                responses,
                _reader: reader,
            }),
        ),
        Ok(response) => (
            Frame::new(
                MessageKind::Terminal,
                worker_pid,
                nonce,
                request.request_id,
                response.into_bytes(),
            ),
            None,
        ),
        Err(_) => (
            terminal_with_feature(nonce, request.request_id, worker_pid, "timeout"),
            None,
        ),
    }
}

fn run_preview_command(
    request: &Frame,
    nonce: SessionNonce,
    active: Option<&mut ActivePreview>,
) -> Frame {
    let Some(active) = active else {
        return terminal(nonce, request.request_id, "preview-not-active");
    };
    let Ok(start) = StartPayload::decode(&request.payload) else {
        return terminal(nonce, request.request_id, "preview-malformed");
    };
    if explorer_extension_protocol::PreviewMessage::decode(&start.descriptor).is_err() {
        return terminal(nonce, request.request_id, "preview-malformed");
    }
    let worker_pid = active.worker.child.id();
    let Some(input) = active.worker.input.as_mut() else {
        return terminal_with_feature(nonce, request.request_id, worker_pid, "worker-disconnect");
    };
    if write_worker_packet(input, &start.descriptor).is_err() {
        return terminal_with_feature(nonce, request.request_id, worker_pid, "worker-disconnect");
    }
    match active.responses.recv_timeout(Duration::from_secs(2)) {
        Ok(response) => Frame::new(
            MessageKind::Terminal,
            worker_pid,
            nonce,
            request.request_id,
            response.into_bytes(),
        ),
        Err(_) => terminal_with_feature(nonce, request.request_id, worker_pid, "timeout"),
    }
}

fn write_worker_packet(output: &mut impl std::io::Write, payload: &[u8]) -> std::io::Result<()> {
    let length = u32::try_from(payload.len())
        .map_err(|_| std::io::Error::other("worker packet is oversized"))?;
    output.write_all(&length.to_le_bytes())?;
    output.write_all(payload)?;
    output.flush()
}

fn preview_handler_digest(request: &Frame) -> Option<String> {
    let payload = StartPayload::decode(&request.payload).ok()?;
    if payload.operation != OperationClass::Preview || payload.flags & 0x2000_0000 != 0 {
        return None;
    }
    let identity = if payload.flags & 0x4000_0000 != 0 {
        explorer_extension_protocol::PreviewStartPayload::decode(&payload.descriptor)
            .ok()?
            .item_descriptor
    } else {
        payload.descriptor
    };
    Some({
        let hash = identity
            .iter()
            .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
                (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3)
            });
        format!("preview:{hash:016x}")
    })
}

fn preview_terminal_is_failure(response: &Frame) -> bool {
    response.payload == b"preview-unavailable"
        || response.payload == b"preview-malformed"
        || response.payload == b"worker-crash"
        || response.payload == b"worker-disconnect"
        || response.payload == b"timeout"
}

fn compatibility_marker() -> String {
    format!(
        r#"{{"protocol":{},"build":"{}","arch":"x64","role":"supervisor","pid":{}}}"#,
        PROTOCOL_VERSION,
        env!("CARGO_PKG_VERSION"),
        std::process::id()
    )
}

fn run_worker(
    request: &Frame,
    nonce: SessionNonce,
    output: &mut impl std::io::Write,
    worker: Option<PreparedWorker>,
) -> Frame {
    let Ok(payload) = StartPayload::decode(&request.payload) else {
        return terminal(nonce, request.request_id, "malformed-start");
    };
    let Some(mut worker) = worker else {
        return terminal(nonce, request.request_id, "worker-spawn-failed");
    };
    let worker_pid = worker.child.id();
    let Some(mut input) = worker.input.take() else {
        return terminal_with_feature(nonce, request.request_id, worker_pid, "worker-pipe-failed");
    };
    let Ok(worker_payload) = payload.encode() else {
        return terminal_with_feature(nonce, request.request_id, worker_pid, "malformed-start");
    };
    let Ok(worker_payload_length) = u32::try_from(worker_payload.len()) else {
        return terminal_with_feature(nonce, request.request_id, worker_pid, "malformed-start");
    };
    if input
        .write_all(&worker_payload_length.to_le_bytes())
        .and_then(|()| input.write_all(&worker_payload))
        .is_err()
    {
        return terminal_with_feature(nonce, request.request_id, worker_pid, "worker-disconnect");
    }
    drop(input);
    let progress = Frame::new(
        MessageKind::Progress,
        worker_pid,
        nonce,
        request.request_id,
        b"worker-started".to_vec(),
    );
    let Ok(progress) = progress.encode(MAXIMUM_FRAME) else {
        return terminal_with_feature(nonce, request.request_id, worker_pid, "protocol");
    };
    if output
        .write_all(&progress)
        .and_then(|()| output.flush())
        .is_err()
    {
        return terminal_with_feature(nonce, request.request_id, worker_pid, "client-disconnect");
    }
    let deadline = Instant::now()
        + match payload.operation {
            OperationClass::ContextMenu => Duration::from_secs(300),
            // Image providers can legitimately take several seconds on a cold cache or for a
            // large JPEG. They still run in a disposable worker, so this does not block the UI
            // or weaken crash isolation.
            OperationClass::Thumbnail => Duration::from_secs(8),
            _ => Duration::from_secs(3),
        };
    let Some(stdout) = worker.output.take() else {
        return terminal_with_feature(nonce, request.request_id, worker_pid, "worker-disconnect");
    };
    // Drain while the worker runs: thumbnail pixels exceed the pipe buffer and
    // a worker blocked in write_all cannot exit for the old wait-before-read path.
    let (sender, responses) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = stdout
            .take((MAXIMUM_FRAME + 1) as u64)
            .read_to_end(&mut bytes)
            .map(|_| bytes);
        let _ = sender.send(result);
    });
    let mut received = None;
    loop {
        if received.is_none() {
            match responses.try_recv() {
                Ok(Ok(bytes)) if bytes.len() <= MAXIMUM_FRAME => received = Some(bytes),
                Ok(Ok(_)) => {
                    return terminal_with_feature(
                        nonce,
                        request.request_id,
                        worker_pid,
                        "worker-oversized",
                    );
                }
                Ok(Err(_)) | Err(mpsc::TryRecvError::Disconnected) => {
                    return terminal_with_feature(
                        nonce,
                        request.request_id,
                        worker_pid,
                        "worker-disconnect",
                    );
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        match worker.child.try_wait() {
            Ok(Some(status)) if status.success() => {
                let bytes = match received.take() {
                    Some(bytes) => bytes,
                    None => match responses
                        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    {
                        Ok(Ok(bytes)) if bytes.len() <= MAXIMUM_FRAME => bytes,
                        Ok(Ok(_)) => {
                            return terminal_with_feature(
                                nonce,
                                request.request_id,
                                worker_pid,
                                "worker-oversized",
                            );
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            return terminal_with_feature(
                                nonce,
                                request.request_id,
                                worker_pid,
                                "timeout",
                            );
                        }
                        _ => {
                            return terminal_with_feature(
                                nonce,
                                request.request_id,
                                worker_pid,
                                "worker-disconnect",
                            );
                        }
                    },
                };
                return Frame::new(
                    MessageKind::Terminal,
                    worker_pid,
                    nonce,
                    request.request_id,
                    if bytes.is_empty() {
                        b"success".to_vec()
                    } else {
                        bytes
                    },
                );
            }
            Ok(Some(_)) => {
                return terminal_with_feature(
                    nonce,
                    request.request_id,
                    worker_pid,
                    "worker-crash",
                );
            }
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            Ok(None) => {
                let _ = worker.child.kill();
                let _ = worker.child.wait();
                return terminal_with_feature(nonce, request.request_id, worker_pid, "timeout");
            }
            Err(_) => {
                return terminal_with_feature(
                    nonce,
                    request.request_id,
                    worker_pid,
                    "worker-disconnect",
                );
            }
        }
    }
}

struct PreparedWorker {
    child: std::process::Child,
    input: Option<std::process::ChildStdin>,
    output: Option<std::process::ChildStdout>,
    _job: WorkerJob,
}

fn write_worker_request(
    input: &mut std::process::ChildStdin,
    start: &StartPayload,
) -> std::io::Result<()> {
    let bytes = start
        .encode()
        .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidData))?;
    let len = u32::try_from(bytes.len())
        .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidData))?;
    input.write_all(&len.to_le_bytes())?;
    input.write_all(&bytes)
}

fn prepare_context_menu(
    slots: &mut [Option<(ContextMenuPayload, PreparedWorker)>; 2],
    pool: Option<&WorkerPool>,
    start: &StartPayload,
) -> Option<u32> {
    let payload = ContextMenuPayload::decode(&start.descriptor).ok()?;
    if !payload.matches_prepared(&payload) {
        return None;
    }
    let slot = &mut slots[usize::from(payload.background)];
    if let Some((previous, worker)) = slot.as_mut()
        && previous.matches_prepared(&payload)
        && matches!(worker.child.try_wait(), Ok(None))
    {
        return Some(worker.child.id());
    }
    drop(slot.take());
    let mut worker = take_worker(pool, true)?;
    if !worker
        .input
        .as_mut()
        .is_some_and(|input| write_worker_request(input, start).is_ok())
    {
        return None;
    }
    let pid = worker.child.id();
    *slot = Some((payload, worker));
    Some(pid)
}

fn take_prepared_menu(
    slots: &mut [Option<(ContextMenuPayload, PreparedWorker)>; 2],
    start: &StartPayload,
) -> Option<PreparedWorker> {
    let show = ContextMenuPayload::decode(&start.descriptor).ok()?;
    let (previous, mut worker) = slots[usize::from(show.background)].take()?;
    (previous.matches_prepared(&show) && matches!(worker.child.try_wait(), Ok(None)))
        .then_some(worker)
}

impl Drop for PreparedWorker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Takes the spare worker for this request.
///
/// On the context-menu lane a context menu gets the warmest pooled spare, or a fresh prewarming
/// worker when the pool is empty. A prewarmed spare has loaded third-party Shell extensions, so
/// any other operation on that lane gets a fresh, unwarmed worker instead.
fn take_worker(pool: Option<&WorkerPool>, context_menu: bool) -> Option<PreparedWorker> {
    if let Some(pool) = pool.filter(|_| context_menu) {
        return pool.take().or_else(|| prepare_worker(true).ok());
    }
    prepare_worker(false).ok()
}

/// Keep the first right-click warm without holding a second copy of the Shell handlers idle.
const CONTEXT_MENU_SPARES: usize = 1;

/// Delay replenishment while the foreground right-click is querying Shell handlers.
///
/// A spare is handed out exactly when a menu starts. That menu's own Shell query then needs
/// 75-330 ms warm, and its real rows replace the remembered ones within about 550 ms. A new
/// spare starting meanwhile loads the same handler DLLs cold (about 1.4 s of CPU and disk).
const REFILL_DELAY: Duration = Duration::from_millis(700);

/// How often a full pool checks that its spares are still alive. A spare can die while
/// loading a third-party handler; a dead one is also dropped whenever a spare is taken.
const PRUNE_INTERVAL: Duration = Duration::from_secs(5);

/// When the pool should start its next spare: `None` when it is full, otherwise the time left
/// to wait.
fn refill_delay(alive: usize, capacity: usize, since_activity: Duration) -> Option<Duration> {
    if alive >= capacity {
        return None;
    }
    Some(REFILL_DELAY.saturating_sub(since_activity))
}

/// The spare that has been prewarming longest. Every spare starts warming when it starts, so
/// the oldest is the warmest.
fn warmest_spare(started: &[Instant]) -> Option<usize> {
    started
        .iter()
        .enumerate()
        .min_by_key(|(_, started)| **started)
        .map(|(index, _)| index)
}

struct Spare {
    worker: PreparedWorker,
    started: Instant,
}

struct PoolState {
    spares: Vec<Spare>,
    /// When a spare was last handed out, or when the pool started.
    last_activity: Instant,
    closed: bool,
}

impl PoolState {
    /// Drops spares that already exited; their Drop reaps the process.
    fn prune_dead(&mut self) {
        self.spares
            .retain_mut(|spare| matches!(spare.worker.child.try_wait(), Ok(None)));
    }
}

type SharedPool = std::sync::Arc<(std::sync::Mutex<PoolState>, std::sync::Condvar)>;

/// Prewarmed context-menu spares, refilled by one background thread so a refill never blocks
/// the request loop.
///
/// Every spare is in its own kill-on-close Job Object owned by this broker: dropping the pool
/// (shutdown, stdin EOF when the app exits or crashes) kills and reaps them, and if the broker
/// itself dies (crash, installer quiesce) the kernel closes those Job handles and kills them.
struct WorkerPool {
    shared: SharedPool,
    refill: Option<std::thread::JoinHandle<()>>,
}

fn lock_pool(shared: &SharedPool) -> std::sync::MutexGuard<'_, PoolState> {
    shared
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl WorkerPool {
    fn start(capacity: usize) -> Self {
        let shared: SharedPool = std::sync::Arc::new((
            std::sync::Mutex::new(PoolState {
                spares: Vec::with_capacity(capacity),
                last_activity: Instant::now()
                    .checked_sub(REFILL_DELAY)
                    .unwrap_or_else(Instant::now),
                closed: false,
            }),
            std::sync::Condvar::new(),
        ));
        let refill_shared = std::sync::Arc::clone(&shared);
        let refill = std::thread::Builder::new()
            .name("context-menu-spare-refill".to_owned())
            .spawn(move || refill_pool(&refill_shared, capacity))
            .ok();
        Self { shared, refill }
    }

    /// Hands out the warmest live spare and wakes the refill thread.
    fn take(&self) -> Option<PreparedWorker> {
        let mut state = lock_pool(&self.shared);
        state.prune_dead();
        let started = state
            .spares
            .iter()
            .map(|spare| spare.started)
            .collect::<Vec<_>>();
        state.last_activity = Instant::now();
        let spare = warmest_spare(&started).map(|index| state.spares.swap_remove(index).worker);
        drop(state);
        self.shared.1.notify_all();
        spare
    }
}

impl Drop for WorkerPool {
    fn drop(&mut self) {
        lock_pool(&self.shared).closed = true;
        self.shared.1.notify_all();
        if let Some(refill) = self.refill.take() {
            let _ = refill.join();
        }
        // Dropping each PreparedWorker kills and reaps its process.
        lock_pool(&self.shared).spares.clear();
    }
}

fn refill_pool(shared: &SharedPool, capacity: usize) {
    let mut state = lock_pool(shared);
    loop {
        if state.closed {
            return;
        }
        state.prune_dead();
        let wait = refill_delay(state.spares.len(), capacity, state.last_activity.elapsed());
        match wait {
            None => {
                state = shared
                    .1
                    .wait_timeout(state, PRUNE_INTERVAL)
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .0;
            }
            Some(wait) if !wait.is_zero() => {
                state = shared
                    .1
                    .wait_timeout(state, wait)
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .0;
            }
            Some(_) => {
                drop(state);
                let worker = prepare_worker(true);
                state = lock_pool(shared);
                match worker {
                    // A worker started after shutdown began is dropped (killed) right here.
                    Ok(worker) if !state.closed => state.spares.push(Spare {
                        worker,
                        started: Instant::now(),
                    }),
                    Ok(_) => return,
                    // Spawning failed (executable missing, Job limits): retry later rather
                    // than spinning; requests still fall back to a fresh worker.
                    Err(()) => {
                        state = shared
                            .1
                            .wait_timeout(state, PRUNE_INTERVAL)
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .0;
                    }
                }
            }
        }
    }
}

fn prepare_worker(prewarm_context_menu: bool) -> Result<PreparedWorker, ()> {
    let executable = std::env::current_exe()
        .ok()
        .and_then(|path| {
            path.parent()
                .map(|parent| parent.join("explorer-extension-worker.exe"))
        })
        .ok_or(())?;
    let mut command = Command::new(executable);
    if prewarm_context_menu {
        command.arg("--prewarm-context-menu");
    }
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    configure_background_command(&mut command);
    let job = WorkerJob::create().map_err(|_| ())?;
    let mut child = command.spawn().map_err(|_| ())?;
    if job.assign(&child).is_err() {
        let _ = child.kill();
        let _ = child.wait();
        return Err(());
    }
    let Some(input) = child.stdin.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(());
    };
    let Some(output) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(());
    };
    Ok(PreparedWorker {
        child,
        input: Some(input),
        output: Some(output),
        _job: job,
    })
}

#[cfg(windows)]
struct WorkerJob(windows::Win32::Foundation::HANDLE);

#[cfg(windows)]
#[allow(
    unsafe_code,
    reason = "WorkerJob uniquely owns a kernel handle whose operations are valid across Windows threads"
)]
unsafe impl Send for WorkerJob {}

#[cfg(windows)]
#[allow(
    unsafe_code,
    reason = "Windows Job Object creation, limit configuration, assignment, and handle cleanup require audited FFI"
)]
impl WorkerJob {
    fn create() -> windows::core::Result<Self> {
        use std::mem::size_of_val;
        use windows::Win32::System::JobObjects::{
            CreateJobObjectW, JOB_OBJECT_LIMIT_ACTIVE_PROCESS, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOB_OBJECT_LIMIT_PROCESS_MEMORY, JOB_OBJECT_LIMIT_PROCESS_TIME,
            JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JobObjectExtendedLimitInformation, SetInformationJobObject,
        };
        let handle = unsafe { CreateJobObjectW(None, None) }?;
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
            | JOB_OBJECT_LIMIT_ACTIVE_PROCESS
            | JOB_OBJECT_LIMIT_PROCESS_MEMORY
            | JOB_OBJECT_LIMIT_PROCESS_TIME
            // A user-selected Shell verb may legitimately launch 7zG, Code, Git, or another
            // external application. Without silent breakaway that process inherits this worker's
            // one-process Job and CreateProcess fails with ERROR_NOT_ENOUGH_QUOTA (1816).
            | JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK;
        limits.BasicLimitInformation.ActiveProcessLimit = 1;
        limits.BasicLimitInformation.PerProcessUserTimeLimit = 50_000_000;
        limits.ProcessMemoryLimit = 256 * 1024 * 1024;
        unsafe {
            SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                u32::try_from(size_of_val(&limits)).unwrap_or(u32::MAX),
            )
        }?;
        Ok(Self(handle))
    }

    fn assign(&self, child: &std::process::Child) -> windows::core::Result<()> {
        use std::os::windows::io::AsRawHandle as _;
        use windows::Win32::{Foundation::HANDLE, System::JobObjects::AssignProcessToJobObject};
        unsafe { AssignProcessToJobObject(self.0, HANDLE(child.as_raw_handle())) }
    }
}

#[cfg(windows)]
#[allow(
    unsafe_code,
    reason = "the uniquely owned Job Object handle is closed exactly once"
)]
impl Drop for WorkerJob {
    fn drop(&mut self) {
        let _ = unsafe { windows::Win32::Foundation::CloseHandle(self.0) };
    }
}

#[cfg(not(windows))]
struct WorkerJob;

#[cfg(not(windows))]
impl WorkerJob {
    fn create() -> std::io::Result<Self> {
        Ok(Self)
    }
    fn assign(&self, _child: &std::process::Child) -> std::io::Result<()> {
        Ok(())
    }
}

fn terminal(nonce: SessionNonce, id: BrokerRequestId, text: &str) -> Frame {
    terminal_with_feature(nonce, id, 0, text)
}

fn terminal_with_feature(
    nonce: SessionNonce,
    id: BrokerRequestId,
    feature_bits: u32,
    text: &str,
) -> Frame {
    Frame::new(
        MessageKind::Terminal,
        feature_bits,
        nonce,
        id,
        text.as_bytes().to_vec(),
    )
}

fn nonce_from_environment() -> Result<SessionNonce, Box<dyn std::error::Error>> {
    let text = std::env::var("EXPLORER_BROKER_NONCE")?;
    if text.len() != 32 {
        return Err("invalid nonce length".into());
    }
    let mut bytes = [0_u8; 16];
    for (index, slot) in bytes.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&text[index * 2..index * 2 + 2], 16)?;
    }
    Ok(SessionNonce(bytes))
}

#[cfg(test)]
mod pool_tests {
    use super::{REFILL_DELAY, refill_delay, warmest_spare};
    use std::time::{Duration, Instant};

    #[test]
    fn a_full_pool_does_not_refill() {
        assert_eq!(refill_delay(2, 2, Duration::ZERO), None);
        assert_eq!(refill_delay(3, 2, Duration::from_secs(60)), None);
    }

    #[test]
    fn first_spare_is_immediate_and_refill_gives_the_foreground_query_a_head_start() {
        assert_eq!(refill_delay(0, 1, REFILL_DELAY), Some(Duration::ZERO));
        assert_eq!(refill_delay(0, 1, Duration::ZERO), Some(REFILL_DELAY));
    }

    #[test]
    fn a_pool_with_a_warm_spare_waits_for_the_handed_out_menu_query() {
        assert_eq!(refill_delay(1, 2, Duration::ZERO), Some(REFILL_DELAY));
        assert_eq!(
            refill_delay(1, 2, Duration::from_millis(200)),
            REFILL_DELAY.checked_sub(Duration::from_millis(200))
        );
        assert_eq!(refill_delay(1, 2, REFILL_DELAY * 3), Some(Duration::ZERO));
    }

    #[test]
    fn the_oldest_spare_is_handed_out_first() {
        let now = Instant::now();
        let older = now.checked_sub(Duration::from_secs(3)).unwrap_or(now);
        assert_eq!(warmest_spare(&[]), None);
        assert_eq!(warmest_spare(&[now]), Some(0));
        assert_eq!(warmest_spare(&[now, older]), Some(1));
        assert_eq!(warmest_spare(&[older, now]), Some(0));
    }
}

#[cfg(all(test, windows))]
mod tests {
    use std::{process::Command, time::Duration};

    use super::WorkerJob;

    fn worker_with_output(length: usize) -> super::PreparedWorker {
        let mut command = Command::new("powershell.exe");
        command
            .args([
                "-NoProfile",
                "-Command",
                &format!(
                    "[Console]::OpenStandardOutput().Write([byte[]]::new({length}),0,{length})"
                ),
            ])
            .stdin(super::Stdio::piped())
            .stdout(super::Stdio::piped())
            .stderr(super::Stdio::null());
        explorer_common::configure_background_command(&mut command);
        let mut child = command.spawn().unwrap();
        let job = WorkerJob::create().unwrap();
        job.assign(&child).unwrap();
        super::PreparedWorker {
            input: child.stdin.take(),
            output: child.stdout.take(),
            child,
            _job: job,
        }
    }

    fn run_output_worker(length: usize) -> super::Frame {
        let nonce = super::SessionNonce([1; 16]);
        let request = super::Frame::new(
            super::MessageKind::Start,
            0,
            nonce,
            super::BrokerRequestId(1),
            super::StartPayload {
                operation: explorer_extension_protocol::OperationClass::Thumbnail,
                flags: 0,
                descriptor: Vec::new(),
            }
            .encode()
            .unwrap(),
        );
        super::run_worker(
            &request,
            nonce,
            &mut Vec::new(),
            Some(worker_with_output(length)),
        )
    }

    #[test]
    fn thumbnail_worker_output_larger_than_pipe_capacity_is_drained_before_exit() {
        let started = std::time::Instant::now();
        let response = run_output_worker(1024 * 1024);
        assert_eq!(response.payload.len(), 1024 * 1024);
        assert!(response.payload.iter().all(|byte| *byte == 0));
        assert!(started.elapsed() < Duration::from_secs(8));
    }

    #[test]
    fn thumbnail_worker_output_remains_bounded() {
        let response = run_output_worker(super::MAXIMUM_FRAME + 1);
        assert_eq!(response.payload, b"worker-oversized");
    }

    #[test]
    fn worker_job_allows_user_invoked_shell_command_child_to_break_away() {
        use std::os::windows::process::CommandExt as _;

        let script = concat!(
            "$ErrorActionPreference='Stop'; ",
            "Start-Sleep -Milliseconds 500; ",
            "$child=Start-Process -FilePath $env:ComSpec ",
            "-ArgumentList '/d','/c','exit','0' -Wait -PassThru; ",
            "exit $child.ExitCode"
        );
        let system_root = std::env::var_os("SystemRoot").expect("SystemRoot is set on Windows");
        let powershell = std::path::Path::new(&system_root)
            .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
        let mut parent = Command::new(powershell)
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .creation_flags(0x0800_0000)
            .spawn()
            .expect("spawn controlled worker parent");
        let job = WorkerJob::create().expect("create constrained worker job");
        job.assign(&parent)
            .expect("assign controlled worker parent");

        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let status = loop {
            if let Some(status) = parent.try_wait().expect("poll controlled worker parent") {
                break status;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "controlled worker parent timed out"
            );
            std::thread::sleep(Duration::from_millis(25));
        };
        assert!(
            status.success(),
            "an explicitly launched external command must not fail with ERROR_NOT_ENOUGH_QUOTA"
        );
    }
}
