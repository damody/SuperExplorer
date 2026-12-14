//! Enumeration search (+ optional plocate). TODO(L3).

use explorer_common::ExplorerError;
use explorer_model::{LocationDescriptor, RequestContext, SearchEnginePreference, SearchInput};

use std::sync::Arc;

use crate::{errors::unsupported, service::ServiceContext};

/// Runs inline on the dispatcher: an implementation must return quickly, moving I/O to its own
/// worker (clone the `Arc<ServiceContext>` into it and `publish` the terminal event from there).
pub(crate) fn start_search(
    _service: &Arc<ServiceContext>,
    _context: &RequestContext,
    _location: &LocationDescriptor,
    _input: &SearchInput,
    _engine: SearchEnginePreference,
) -> Result<(), ExplorerError> {
    Err(unsupported("start search", "L3"))
}
