//! Copy / move / rename / mkdir / delete with progress, conflicts, undo journal.
//! TODO(L1): implement; deletion goes through `crate::trash`.

use explorer_common::ExplorerError;
use explorer_model::{FileOperationRequest, RequestContext};

use std::sync::Arc;

use crate::{errors::unsupported, service::ServiceContext};

/// Runs inline on the dispatcher: an implementation must return quickly, moving I/O to its own
/// worker (clone the `Arc<ServiceContext>` into it and `publish` the terminal event from there).
pub(crate) fn execute_file_operation(
    _service: &Arc<ServiceContext>,
    _context: &RequestContext,
    _request: &FileOperationRequest,
) -> Result<(), ExplorerError> {
    Err(unsupported("execute file operation", "L1"))
}
