//! freedesktop thumbnail spec (`~/.cache/thumbnails`) and generated thumbnails through
//! `explorer_freedesktop::shell`.

use explorer_common::{ExplorerError, ExplorerErrorKind, RoadmapLimits};
use explorer_model::{ExplorerEvent, LocationDescriptor, RequestContext, ThumbnailRequestKey};

use std::sync::Arc;

use crate::service::ServiceContext;

fn pool_closed(operation: &'static str) -> ExplorerError {
    ExplorerError::new(
        ExplorerErrorKind::Internal,
        operation,
        true,
        "縮圖工作執行緒已停止。",
        "thumbnail worker pool closed",
    )
}

/// Runs one thumbnail request on the caller's (worker) thread. The app's brokered service uses
/// it for types its trusted in-process decoder does not handle.
pub fn load_thumbnail_blocking(
    context: &RequestContext,
    key: &ThumbnailRequestKey,
    location: &LocationDescriptor,
    cache_only: bool,
) -> explorer_model::ThumbnailTerminal {
    explorer_freedesktop::shell::load_thumbnail(
        context,
        key,
        location,
        cache_only,
        RoadmapLimits::default().thumbnail_memory_bytes,
    )
}

/// Queues the request on the thumbnail pool; the worker publishes one `ThumbnailFinished`.
pub(crate) fn load_thumbnail(
    service: &Arc<ServiceContext>,
    context: &RequestContext,
    key: &ThumbnailRequestKey,
    location: &LocationDescriptor,
    cache_only: bool,
) -> Result<(), ExplorerError> {
    let service = Arc::clone(service);
    let context = context.clone();
    let key = key.clone();
    let location = location.clone();
    let queued = crate::media_workers::spawn_thumbnail(move || {
        let outcome = explorer_freedesktop::shell::load_thumbnail(
            &context,
            &key,
            &location,
            cache_only,
            RoadmapLimits::default().thumbnail_memory_bytes,
        );
        service.publish(ExplorerEvent::ThumbnailFinished {
            context,
            key,
            outcome,
        });
    });
    if queued {
        Ok(())
    } else {
        Err(pool_closed("load thumbnail"))
    }
}

/// Deletes the thumbnails this application created (other applications' entries in the shared
/// cache stay, as the Windows build never clears the system thumbnail cache).
pub(crate) fn clear_thumbnail_cache(
    service: &Arc<ServiceContext>,
    context: &RequestContext,
) -> Result<(), ExplorerError> {
    let service = Arc::clone(service);
    let context = context.clone();
    let queued = crate::media_workers::spawn_thumbnail(move || {
        let success = explorer_freedesktop::shell::clear_thumbnail_cache();
        service.publish(ExplorerEvent::ThumbnailCacheCleared { context, success });
    });
    if queued {
        Ok(())
    } else {
        Err(pool_closed("clear thumbnail cache"))
    }
}
