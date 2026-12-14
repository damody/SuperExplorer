//! Copy / move / rename / mkdir / delete with progress, conflicts, undo journal.
//! TODO(L1): implement; deletion goes through `crate::trash`.

use explorer_common::ExplorerError;
use explorer_model::{FileOperationRequest, RequestContext};

use crate::{errors::unsupported, service::ServiceContext};

/// Runs inline on the dispatcher: an implementation must start its own worker before doing I/O.
pub(crate) fn execute_file_operation(
    _service: &ServiceContext,
    _context: &RequestContext,
    _request: &FileOperationRequest,
) -> Result<(), ExplorerError> {
    Err(unsupported("execute file operation", "L1"))
}
