//! Windows preview handlers have no Linux equivalent: `PreviewHost` always answers `Unsupported`.
//! The UI's built-in bitmap/text preview keeps working. TODO(L2): confirm, keep as-is.

use explorer_common::ExplorerError;
use explorer_model::{PreviewHostCommand, RequestContext};

use crate::{errors::unsupported, service::ServiceContext};

pub(crate) fn preview_host(
    _service: &ServiceContext,
    _context: &RequestContext,
    _command: &PreviewHostCommand,
) -> Result<(), ExplorerError> {
    Err(unsupported("preview host", "L2"))
}
