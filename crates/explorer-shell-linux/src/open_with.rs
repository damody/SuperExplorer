//! Default-application launching. TODO(L2): Open With list and `mimeapps.list` defaults.

use std::{
    io,
    path::Path,
    process::{Command, Stdio},
};

use explorer_common::ExplorerError;
use explorer_model::{ExplorerEvent, ItemDescriptor, OperationTerminal, RequestContext};

use crate::{errors::unsupported, service::ServiceContext};

fn quiet(command: &mut Command) -> &mut Command {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
}

/// Opens `path` with its default application: `gio open`, falling back to `xdg-open`.
/// Waits for the launcher (not the application) so failures are reported.
///
/// # Errors
///
/// Returns the last launcher error when neither launcher succeeds.
pub fn open_default(path: &Path) -> io::Result<()> {
    let mut last_error = io::Error::new(io::ErrorKind::NotFound, "no launcher available");
    for (program, args) in [("gio", &["open"][..]), ("xdg-open", &[][..])] {
        match quiet(Command::new(program).args(args).arg(path)).status() {
            Ok(status) if status.success() => return Ok(()),
            Ok(status) => {
                last_error = io::Error::other(format!("{program} exited with {status}"));
            }
            Err(error) => last_error = error,
        }
    }
    Err(last_error)
}

/// Fire-and-forget variant for callers on the UI thread; the launcher is reaped on a thread.
///
/// # Errors
///
/// Returns the spawn error of `xdg-open` when it cannot be started.
pub fn open_default_detached(path: &Path) -> io::Result<()> {
    let mut child = quiet(Command::new("xdg-open").arg(path)).spawn()?;
    std::thread::Builder::new()
        .name("xdg-open-reaper".to_owned())
        .spawn(move || {
            let _ = child.wait();
        })?;
    Ok(())
}

pub(crate) fn open_item(
    service: &ServiceContext,
    context: &RequestContext,
    item: &ItemDescriptor,
) -> Result<(), ExplorerError> {
    const OPERATION: &str = "open item";
    let Some(path) = item.location.path() else {
        return Err(unsupported(OPERATION, "L3 (non-filesystem namespaces)"));
    };
    open_default(path).map_err(|error| {
        ExplorerError::new(
            explorer_common::ExplorerErrorKind::Availability,
            OPERATION,
            true,
            "找不到可開啟這個檔案的應用程式。",
            error.to_string(),
        )
        .with_location(path.to_string_lossy().into_owned())
    })?;
    service.publish(ExplorerEvent::OperationFinished {
        context: context.clone(),
        outcome: OperationTerminal::Finished,
    });
    Ok(())
}
