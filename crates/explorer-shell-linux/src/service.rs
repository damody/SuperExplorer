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
}

impl ServiceContext {
    /// Publishes one event; a dropped receiver only means the service is shutting down.
    pub(crate) fn publish(&self, event: ExplorerEvent) {
        let _ = self.events.send(event);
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
        let (command_sender, command_receiver) =
            crossbeam_channel::bounded::<ExplorerCommand>(COMMAND_QUEUE_CAPACITY);
        let (event_sender, event_receiver) = crossbeam_channel::unbounded();
        let context = Arc::new(ServiceContext {
            events: event_sender.clone(),
            active: Mutex::new(HashMap::new()),
            watches: crate::watch::WatchRegistry::new(event_sender),
        });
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
