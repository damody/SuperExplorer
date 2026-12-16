//! MIME detection + freedesktop icon theme lookup through `explorer_freedesktop::shell`.

use explorer_common::{ExplorerError, ExplorerErrorKind};
use explorer_model::{ExplorerEvent, RequestContext, ShellIconFallbackReason, ShellIconKey};

use std::sync::Arc;

use crate::service::ServiceContext;

/// Queues the lookup on the icon pool and returns immediately; the worker publishes exactly one
/// `ShellIconLoaded` or `ShellIconFailed`.
pub(crate) fn load_shell_icon(
    service: &Arc<ServiceContext>,
    context: &RequestContext,
    key: &ShellIconKey,
) -> Result<(), ExplorerError> {
    let service = Arc::clone(service);
    let context = context.clone();
    let key = key.clone();
    let queued = crate::media_workers::spawn_icon(move || {
        let event = if context.cancellation.is_cancelled() {
            ExplorerEvent::ShellIconFailed {
                context,
                key,
                reason: ShellIconFallbackReason::ShellUnavailable,
            }
        } else {
            match explorer_freedesktop::shell::load_shell_icon(&key) {
                Ok(payload) => ExplorerEvent::ShellIconLoaded { context, payload },
                Err(error) => {
                    tracing::debug!(%error, location = ?key.location, "Linux icon lookup failed");
                    ExplorerEvent::ShellIconFailed {
                        context,
                        key,
                        reason: ShellIconFallbackReason::UnsupportedItem,
                    }
                }
            }
        };
        service.publish(event);
    });
    if queued {
        Ok(())
    } else {
        Err(ExplorerError::new(
            ExplorerErrorKind::Internal,
            "load shell icon",
            true,
            "圖示工作執行緒已停止。",
            "icon worker pool closed",
        ))
    }
}
