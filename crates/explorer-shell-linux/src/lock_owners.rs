//! `/proc/*/fd`, `maps`, `cwd` scanning and SIGTERM/SIGKILL closing. TODO(L3).

use explorer_common::ExplorerError;
use explorer_model::{LockOwnerCloseRequest, LockOwnerDiscoveryRequest, RequestContext};

use crate::{errors::unsupported, service::ServiceContext};

/// Runs inline on the dispatcher: an implementation must start its own worker before doing I/O.
pub(crate) fn discover_lock_owners(
    _service: &ServiceContext,
    _context: &RequestContext,
    _request: &LockOwnerDiscoveryRequest,
) -> Result<(), ExplorerError> {
    Err(unsupported("discover lock owners", "L3"))
}

pub(crate) fn close_lock_owners(
    _service: &ServiceContext,
    _context: &RequestContext,
    _request: &LockOwnerCloseRequest,
) -> Result<(), ExplorerError> {
    Err(unsupported("close lock owners", "L3"))
}
