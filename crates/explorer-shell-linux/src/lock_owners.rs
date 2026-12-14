//! `DiscoverLockOwners` / `CloseLockOwners` on Linux: `/proc/*/fd`, `maps`, `cwd`
//! scanning, and SIGTERM then SIGKILL (the UI already asks for confirmation).

use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

use explorer_common::{ExplorerError, ExplorerErrorKind};
use explorer_linux_system::lock_owners::{CloseTimeouts, close_owner, discover};
use explorer_model::{
    ExplorerEvent, LockOwnerCloseRequest, LockOwnerCloseResult, LockOwnerCloseTerminal,
    LockOwnerDiscoveryRequest, LockOwnerDiscoveryTerminal, RequestContext,
};

use crate::service::ServiceContext;

/// Same order of magnitude as the Windows Restart Manager deadline.
const DISCOVERY_DEADLINE: Duration = Duration::from_secs(10);

fn local_paths(resources: &[explorer_model::LocationDescriptor]) -> Vec<PathBuf> {
    resources
        .iter()
        .filter_map(|resource| resource.path().map(ToOwned::to_owned))
        .collect()
}

/// Runs on a request worker.
#[expect(clippy::unnecessary_wraps, reason = "dispatch handler signature")]
pub(crate) fn discover_lock_owners(
    service: &std::sync::Arc<ServiceContext>,
    context: &RequestContext,
    request: &LockOwnerDiscoveryRequest,
) -> Result<(), ExplorerError> {
    let paths = local_paths(&request.resources);
    let outcome = if paths.is_empty() {
        LockOwnerDiscoveryTerminal::Unavailable(ExplorerError::new(
            ExplorerErrorKind::Availability,
            "discover lock owners",
            false,
            "這個位置無法查詢使用中的程式。",
            "no local filesystem resources",
        ))
    } else {
        let cancellation = context.cancellation.clone();
        match discover(&paths, Instant::now() + DISCOVERY_DEADLINE, &|| {
            cancellation.is_cancelled()
        }) {
            Some(owners) if owners.is_empty() => LockOwnerDiscoveryTerminal::Empty,
            Some(owners) => LockOwnerDiscoveryTerminal::Ready(owners),
            None if context.cancellation.is_cancelled() => LockOwnerDiscoveryTerminal::Cancelled,
            None => LockOwnerDiscoveryTerminal::DeadlineElapsed,
        }
    };
    service.publish(ExplorerEvent::LockOwnersDiscovered {
        context: context.clone(),
        outcome,
    });
    Ok(())
}

/// Runs on a request worker.
#[expect(clippy::unnecessary_wraps, reason = "dispatch handler signature")]
pub(crate) fn close_lock_owners(
    service: &std::sync::Arc<ServiceContext>,
    context: &RequestContext,
    request: &LockOwnerCloseRequest,
) -> Result<(), ExplorerError> {
    let mut outcomes = Vec::with_capacity(request.owners.len());
    for identity in &request.owners {
        if context.cancellation.is_cancelled() {
            service.publish(ExplorerEvent::LockOwnersClosed {
                context: context.clone(),
                outcome: LockOwnerCloseTerminal::Cancelled,
            });
            return Ok(());
        }
        let cancellation = context.cancellation.clone();
        outcomes.push(close_owner(*identity, CloseTimeouts::default(), &|| {
            cancellation.is_cancelled()
        }));
    }
    let all_closed = outcomes.iter().all(|outcome| {
        matches!(
            outcome.result,
            LockOwnerCloseResult::Closed | LockOwnerCloseResult::AlreadyExited
        )
    });
    service.publish(ExplorerEvent::LockOwnersClosed {
        context: context.clone(),
        outcome: if all_closed {
            LockOwnerCloseTerminal::Closed(outcomes)
        } else {
            LockOwnerCloseTerminal::Partial(outcomes)
        },
    });
    Ok(())
}
