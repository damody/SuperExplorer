//! Default-application launching, "Open with" choices, and `mimeapps.list` defaults. The
//! freedesktop logic lives in `explorer_freedesktop::shell`; this module adapts it to the service.

use std::{io, path::Path};

use explorer_common::ExplorerError;
use explorer_model::{ExplorerEvent, ItemDescriptor, OperationTerminal, RequestContext};

use crate::{errors::unsupported, service::ServiceContext};

/// Opens `path` with its default application (`mimeapps.list` → `.desktop` launch), falling back
/// to `gio open` and `xdg-open` when no desktop entry handles the type.
///
/// # Errors
///
/// Returns the launch error when neither the default application nor the fallbacks start.
pub fn open_default(path: &Path) -> io::Result<()> {
    explorer_freedesktop::shell::open_default(path)
        .map_err(|error| io::Error::other(error.technical_detail))
}

/// Fire-and-forget variant for callers on the UI thread; the launcher is reaped on a thread.
///
/// # Errors
///
/// Returns the spawn error of `xdg-open` when it cannot be started.
pub fn open_default_detached(path: &Path) -> io::Result<()> {
    // Desktop-entry launches already detach and reap the child on a thread.
    open_default(path)
}

pub use explorer_freedesktop::shell::{
    OpenWithApp, open_terminal, open_with, open_with_candidates, set_default_app,
};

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
