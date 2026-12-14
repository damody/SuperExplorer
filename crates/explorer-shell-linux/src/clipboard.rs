//! `text/uri-list` + `x-special/gnome-copied-files` clipboard and data transfer.
//! TODO(L1): implement for X11 and Wayland.

use explorer_common::ExplorerError;
use explorer_model::{DataTransferRequest, RequestContext};

use std::sync::Arc;

use crate::{errors::unsupported, service::ServiceContext};

/// Runs inline on the dispatcher: an implementation must return quickly, moving I/O to its own
/// worker (clone the `Arc<ServiceContext>` into it and `publish` the terminal event from there).
pub(crate) fn data_transfer(
    _service: &Arc<ServiceContext>,
    _context: &RequestContext,
    _request: &DataTransferRequest,
) -> Result<(), ExplorerError> {
    Err(unsupported("data transfer", "L1"))
}
