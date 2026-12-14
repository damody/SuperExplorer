//! `text/uri-list` + `x-special/gnome-copied-files` clipboard and data transfer.
//! TODO(L1): implement for X11 and Wayland.

use explorer_common::ExplorerError;
use explorer_model::{DataTransferRequest, RequestContext};

use crate::{errors::unsupported, service::ServiceContext};

/// Runs inline on the dispatcher: an implementation must start its own worker before doing I/O.
pub(crate) fn data_transfer(
    _service: &ServiceContext,
    _context: &RequestContext,
    _request: &DataTransferRequest,
) -> Result<(), ExplorerError> {
    Err(unsupported("data transfer", "L1"))
}
