//! `DataTransfer`: clipboard copy/cut/paste, external drops, outbound drags and executable drops.
//!
//! The clipboard and drag source belong to the app's UI thread; the app hands the service a
//! [`DesktopTransfer`] when it starts it (`LinuxShellService::start_with_desktop`). The protocol
//! logic lives in `explorer_linux_fileops::transfer`.

use std::{
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use explorer_common::ExplorerError;
use explorer_linux_fileops::transfer::{DataTransfer, DesktopTransfer};
use explorer_model::{
    ClipboardMode, DataTransferRequest, ExplorerEvent, ItemDescriptor, LocationDescriptor,
    OperationTerminal, RequestContext,
};

use crate::service::ServiceContext;

/// How often the service compares the desktop's clipboard sequence to publish `ClipboardChanged`.
const CLIPBOARD_POLL: Duration = Duration::from_millis(400);

/// Clipboard state owned by one service.
pub(crate) struct Transfer {
    desktop: Arc<dyn DesktopTransfer>,
    state: Mutex<DataTransfer>,
}

impl Transfer {
    pub(crate) fn new(desktop: Arc<dyn DesktopTransfer>) -> Self {
        let resolve = Arc::new(|path: &std::path::Path| {
            std::fs::symlink_metadata(path).ok()?;
            Some(ItemDescriptor {
                id: crate::fs_enum::filesystem_item_id(path),
                location: LocationDescriptor::file_system(path),
            })
        });
        Self {
            state: Mutex::new(DataTransfer::new(Arc::clone(&desktop), resolve)),
            desktop,
        }
    }

    fn lock(&self) -> MutexGuard<'_, DataTransfer> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Publishes `ClipboardChanged` whenever another program replaces the clipboard.
pub(crate) fn spawn_clipboard_watcher(service: &Arc<ServiceContext>) {
    let weak = Arc::downgrade(service);
    let spawned = std::thread::Builder::new()
        .name("shell-linux-clipboard".to_owned())
        .spawn(move || {
            let mut last = None;
            loop {
                std::thread::sleep(CLIPBOARD_POLL);
                let Some(service) = weak.upgrade() else {
                    return;
                };
                let sequence = service.transfer.desktop.sequence();
                if last.is_some_and(|last| last == sequence) {
                    continue;
                }
                let first = last.is_none();
                last = Some(sequence);
                if first && sequence == 0 {
                    continue;
                }
                let state = service.transfer.lock().poll_state();
                service.publish(ExplorerEvent::ClipboardChanged { state });
            }
        });
    if let Err(error) = spawned {
        tracing::warn!(%error, "clipboard watcher thread could not start");
    }
}

/// Runs on a request worker (see `dispatch::runs_on_worker`): clipboard access waits for the UI
/// thread and transfers can take minutes. Publishes the single `OperationFinished` itself.
pub(crate) fn data_transfer(
    service: &Arc<ServiceContext>,
    context: &RequestContext,
    request: &DataTransferRequest,
) -> Result<(), ExplorerError> {
    let terminal = match request.clone() {
        DataTransferRequest::Copy { items } => copy_or_cut(service, items, ClipboardMode::Copy),
        DataTransferRequest::Cut { items } => copy_or_cut(service, items, ClipboardMode::Cut),
        DataTransferRequest::Paste {
            destination,
            conflict,
        } => {
            let request =
                service
                    .transfer
                    .lock()
                    .paste_request(context.request_id, destination, conflict);
            match request {
                Ok(request) => {
                    let terminal = crate::file_ops::run_operation(service, context, &request);
                    if let Some(state) = service
                        .transfer
                        .lock()
                        .complete_paste(context.request_id, &terminal)
                    {
                        service.publish(ExplorerEvent::ClipboardChanged { state });
                    }
                    Ok(terminal)
                }
                Err(error) => Err(error),
            }
        }
        DataTransferRequest::DropExternal {
            sources,
            destination,
            effect,
            conflict,
        } => service
            .transfer
            .lock()
            .drop_request(&sources, destination, effect, conflict)
            .map(|request| crate::file_ops::run_operation(service, context, &request)),
        DataTransferRequest::BeginDrag { items, .. } => service.transfer.lock().begin_drag(&items),
        DataTransferRequest::LaunchExecutable { executable, paths } => {
            explorer_linux_fileops::transfer::launch_executable(&executable, &paths)
                .map(|()| OperationTerminal::Finished)
        }
    }?;
    service.publish(ExplorerEvent::OperationFinished {
        context: context.clone(),
        outcome: terminal,
    });
    Ok(())
}

fn copy_or_cut(
    service: &ServiceContext,
    items: Vec<ItemDescriptor>,
    mode: ClipboardMode,
) -> Result<OperationTerminal, ExplorerError> {
    let state = service.transfer.lock().copy_or_cut(items, mode)?;
    service.publish(ExplorerEvent::ClipboardChanged { state });
    Ok(OperationTerminal::Finished)
}

/// Desktop used when the service runs without a UI (tests, headless tools).
pub(crate) struct NoDesktop;

impl DesktopTransfer for NoDesktop {
    fn write_clipboard(&self, _formats: Vec<(String, Vec<u8>)>) -> bool {
        false
    }
    fn read_clipboard(&self, _mime_type: &str) -> Option<Vec<u8>> {
        None
    }
    fn clipboard_types(&self) -> Vec<String> {
        Vec::new()
    }
    fn start_drag(&self, _paths: Vec<(PathBuf, bool)>) -> bool {
        false
    }
}
