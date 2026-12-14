//! `/proc/*/fd`, `maps`, `cwd` scanning and SIGTERM/SIGKILL closing. TODO(L3).

use explorer_common::ExplorerError;
use explorer_model::{LockOwnerCloseRequest, LockOwnerDiscoveryRequest, RequestContext};

use std::sync::Arc;

use crate::{errors::unsupported, service::ServiceContext};

/// Runs inline on the dispatcher: an implementation must return quickly, moving I/O to its own
/// worker (clone the `Arc<ServiceContext>` into it and `publish` the terminal event from there).
pub(crate) fn discover_lock_owners(
    _service: &Arc<ServiceContext>,
    _context: &RequestContext,
    _request: &LockOwnerDiscoveryRequest,
) -> Result<(), ExplorerError> {
    Err(unsupported("discover lock owners", "L3"))
}

pub(crate) fn close_lock_owners(
    _service: &Arc<ServiceContext>,
    _context: &RequestContext,
    _request: &LockOwnerCloseRequest,
) -> Result<(), ExplorerError> {
    Err(unsupported("close lock owners", "L3"))
}
