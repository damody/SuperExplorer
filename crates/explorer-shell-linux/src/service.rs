//! `LinuxShellService`: the `ExplorerService` endpoint used by the Linux app.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, PoisonError},
    thread,
};

use crossbeam_channel::{Receiver, Sender, TryRecvError, TrySendError};
use explorer_model::{
    CancellationToken, ExplorerCommand, ExplorerEvent, ExplorerService, ExplorerServiceError,
    RequestContext, RequestId,
};

/// Commands queued but not yet dispatched before `submit` reports overload.
const COMMAND_QUEUE_CAPACITY: usize = 4096;

/// State shared by the dispatcher and every per-request worker.
pub(crate) struct ServiceContext {
    events: Sender<ExplorerEvent>,
    active: Mutex<HashMap<RequestId, CancellationToken>>,
    pub(crate) watches: crate::watch::WatchRegistry,
    pub(crate) transfer: crate::clipboard::Transfer,
}

impl ServiceContext {
    /// Publishes one event; a dropped receiver only means the service is shutting down.
    pub(crate) fn publish(&self, event: ExplorerEvent) {
        let _ = self.events.send(event);
    }

    /// Sender for long-lived publishers (for example the mount-table watcher).
    pub(crate) fn event_sender(&self) -> Sender<ExplorerEvent> {
        self.events.clone()
    }

    pub(crate) fn register(&self, context: &RequestContext) {
        self.active
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(context.request_id, context.cancellation.clone());
    }

    pub(crate) fn unregister(&self, request_id: RequestId) {
        self.active
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&request_id);
    }

    pub(crate) fn cancel(&self, request_id: RequestId) {
        let token = self
            .active
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&request_id)
            .cloned();
        if let Some(token) = token {
            token.cancel();
        }
    }
}

/// Owned-protocol Linux service. Commands run off the caller's thread; events are drained with
/// [`ExplorerService::try_recv`].
pub struct LinuxShellService {
    commands: Sender<ExplorerCommand>,
    events: Receiver<ExplorerEvent>,
}

impl LinuxShellService {
    /// Starts the dispatcher thread.
    ///
    /// # Errors
    ///
    /// Returns the OS error when the dispatcher thread cannot be spawned.
    pub fn start() -> std::io::Result<Self> {
        Self::start_with_desktop(Arc::new(crate::clipboard::NoDesktop))
    }

    /// Starts the dispatcher with the app's clipboard and drag-source bridge.
    ///
    /// # Errors
    ///
    /// Returns the OS error when the dispatcher thread cannot be spawned.
    pub fn start_with_desktop(
        desktop: Arc<dyn explorer_linux_fileops::transfer::DesktopTransfer>,
    ) -> std::io::Result<Self> {
        let (command_sender, command_receiver) =
            crossbeam_channel::bounded::<ExplorerCommand>(COMMAND_QUEUE_CAPACITY);
        let (event_sender, event_receiver) = crossbeam_channel::unbounded();
        let context = Arc::new(ServiceContext {
            events: event_sender.clone(),
            active: Mutex::new(HashMap::new()),
            watches: crate::watch::WatchRegistry::new(event_sender),
            transfer: crate::clipboard::Transfer::new(desktop),
        });
        crate::clipboard::spawn_clipboard_watcher(&context);
        thread::Builder::new()
            .name("shell-linux-dispatch".to_owned())
            .spawn(move || {
                for command in command_receiver {
                    crate::dispatch::dispatch(&command, &context);
                }
            })?;
        Ok(Self {
            commands: command_sender,
            events: event_receiver,
        })
    }
}

impl ExplorerService for LinuxShellService {
    fn submit(&self, command: ExplorerCommand) -> Result<(), ExplorerServiceError> {
        self.commands.try_send(command).map_err(|error| match error {
            TrySendError::Full(_) => ExplorerServiceError::Overloaded,
            TrySendError::Disconnected(_) => ExplorerServiceError::Disconnected,
        })
    }

    fn try_recv(&self) -> Result<Option<ExplorerEvent>, ExplorerServiceError> {
        match self.events.try_recv() {
            Ok(event) => Ok(Some(event)),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => Err(ExplorerServiceError::Disconnected),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use explorer_model::{Generation, LocationDescriptor, TabId};

    use super::*;

    fn collect_until(
        service: &LinuxShellService,
        done: impl Fn(&ExplorerEvent) -> bool,
    ) -> Vec<ExplorerEvent> {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut events = Vec::new();
        while Instant::now() < deadline {
            match service.try_recv().expect("service alive") {
                Some(event) => {
                    let finished = done(&event);
                    events.push(event);
                    if finished {
                        return events;
                    }
                }
                None => thread::sleep(Duration::from_millis(5)),
            }
        }
        panic!("no terminal event within 5s: {events:?}");
    }

    #[test]
    fn navigate_streams_resolution_batches_and_one_terminal() {
        let root = tempfile::tempdir().expect("temp dir");
        for index in 0..300 {
            std::fs::write(root.path().join(format!("file-{index}.txt")), b"x").expect("write");
        }
        let service = LinuxShellService::start().expect("start");
        let context = RequestContext::new(TabId::new(), Generation::new(1));
        service
            .submit(ExplorerCommand::Navigate {
                context,
                location: LocationDescriptor::file_system(root.path()),
            })
            .expect("submit");
        let events = collect_until(&service, |event| {
            matches!(event, ExplorerEvent::DirectoryFinished { .. })
        });
        assert!(matches!(events[0], ExplorerEvent::LocationResolved { .. }));
        let listed = events
            .iter()
            .map(|event| match event {
                ExplorerEvent::DirectoryBatch { entries, .. } => entries.len(),
                _ => 0,
            })
            .sum::<usize>();
        assert_eq!(listed, 300);
    }

    #[test]
    fn worker_pool_commands_answer_with_their_typed_terminal() {
        let service = LinuxShellService::start().expect("start");
        let context = RequestContext::new(TabId::new(), Generation::new(1));
        service
            .submit(ExplorerCommand::ClearThumbnailCache { context })
            .expect("submit");
        let events = collect_until(&service, ExplorerEvent::is_terminal);
        // L2: clearing only removes this app's thumbnails, so it reports success.
        assert!(matches!(
            events.last(),
            Some(ExplorerEvent::ThumbnailCacheCleared { .. })
        ));
    }

    #[test]
    fn missing_folder_fails_navigation_without_panicking() {
        let service = LinuxShellService::start().expect("start");
        let context = RequestContext::new(TabId::new(), Generation::new(1));
        service
            .submit(ExplorerCommand::Navigate {
                context,
                location: LocationDescriptor::file_system("/nonexistent/superexplorer-l0"),
            })
            .expect("submit");
        let events = collect_until(&service, ExplorerEvent::is_terminal);
        assert!(matches!(events.last(), Some(ExplorerEvent::Failed { .. })));
    }
}
