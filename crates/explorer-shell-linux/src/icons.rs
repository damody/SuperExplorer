//! MIME detection + freedesktop icon theme lookup. TODO(L2).

use explorer_common::ExplorerError;
use explorer_model::{RequestContext, ShellIconKey};

use crate::{errors::unsupported, service::ServiceContext};

/// Runs inline on the dispatcher: an implementation must start its own worker before doing I/O.
/// The failure maps to `ShellIconFailed`, so the UI keeps its built-in fallback icons.
pub(crate) fn load_shell_icon(
    _service: &ServiceContext,
    _context: &RequestContext,
    _key: &ShellIconKey,
) -> Result<(), ExplorerError> {
    Err(unsupported("load shell icon", "L2"))
}
