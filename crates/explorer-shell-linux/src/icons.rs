//! MIME detection + freedesktop icon theme lookup. TODO(L2).

use explorer_common::ExplorerError;
use explorer_model::{RequestContext, ShellIconKey};

use std::sync::Arc;

use crate::{errors::unsupported, service::ServiceContext};

/// Runs inline on the dispatcher: an implementation must return quickly, moving I/O to its own
/// worker (clone the `Arc<ServiceContext>` into it and `publish` the terminal event from there).
/// The failure maps to `ShellIconFailed`, so the UI keeps its built-in fallback icons.
pub(crate) fn load_shell_icon(
    _service: &Arc<ServiceContext>,
    _context: &RequestContext,
    _key: &ShellIconKey,
) -> Result<(), ExplorerError> {
    Err(unsupported("load shell icon", "L2"))
}
