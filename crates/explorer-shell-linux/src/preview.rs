//! Windows preview handlers have no Linux equivalent: `PreviewHost` always answers `Unsupported`
//! (decided in L2). The UI's built-in trusted bitmap/text preview keeps working.

use explorer_common::{ExplorerError, ExplorerErrorKind};
use explorer_model::{PreviewHostCommand, RequestContext};

use std::sync::Arc;

use crate::{errors::UNSUPPORTED_ON_LINUX_OPERATION_PREFIX, service::ServiceContext};

pub(crate) fn preview_host(
    _service: &Arc<ServiceContext>,
    _context: &RequestContext,
    _command: &PreviewHostCommand,
) -> Result<(), ExplorerError> {
    // The prefix keeps per-selection requests out of the error log; Availability maps to `PreviewHostError::Unsupported` in `dispatch::terminal_failure`.
    Err(ExplorerError::new(
        ExplorerErrorKind::Availability,
        "preview host",
        false,
        "Linux 不支援 Windows 預覽處理常式；改用內建預覽。",
        format!(
            "{UNSUPPORTED_ON_LINUX_OPERATION_PREFIX}: preview handlers are Windows-only (by design)"
        ),
    ))
}
