//! GPUI-drawn Linux context menu (open, open with, terminal, properties…). TODO(L2).

use explorer_common::ExplorerError;
use explorer_model::{ContextMenuRequest, RequestContext};

use std::sync::Arc;

use crate::{errors::unsupported, service::ServiceContext};

pub(crate) fn show_context_menu(
    _service: &Arc<ServiceContext>,
    _context: &RequestContext,
    _request: &ContextMenuRequest,
) -> Result<(), ExplorerError> {
    Err(unsupported("show context menu", "L2"))
}
