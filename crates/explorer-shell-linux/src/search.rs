//! Enumeration search (+ optional plocate). TODO(L3).

use explorer_common::ExplorerError;
use explorer_model::{LocationDescriptor, RequestContext, SearchEnginePreference, SearchInput};

use crate::{errors::unsupported, service::ServiceContext};

/// Runs inline on the dispatcher: an implementation must start its own worker before doing I/O.
pub(crate) fn start_search(
    _service: &ServiceContext,
    _context: &RequestContext,
    _location: &LocationDescriptor,
    _input: &SearchInput,
    _engine: SearchEnginePreference,
) -> Result<(), ExplorerError> {
    Err(unsupported("start search", "L3"))
}
