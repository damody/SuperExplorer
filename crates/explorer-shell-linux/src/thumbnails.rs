//! freedesktop thumbnail spec (`~/.cache/thumbnails`) and generated thumbnails. TODO(L2).

use explorer_common::ExplorerError;
use explorer_model::{LocationDescriptor, RequestContext, ThumbnailRequestKey};

use std::sync::Arc;

use crate::{errors::unsupported, service::ServiceContext};

/// Runs inline on the dispatcher: an implementation must return quickly, moving I/O to its own
/// worker (clone the `Arc<ServiceContext>` into it and `publish` the terminal event from there).
/// The failure maps to `ThumbnailTerminal::Fallback(Unsupported)`.
pub(crate) fn load_thumbnail(
    _service: &Arc<ServiceContext>,
    _context: &RequestContext,
    _key: &ThumbnailRequestKey,
    _location: &LocationDescriptor,
    _cache_only: bool,
) -> Result<(), ExplorerError> {
    Err(unsupported("load thumbnail", "L2"))
}

pub(crate) fn clear_thumbnail_cache(
    _service: &Arc<ServiceContext>,
    _context: &RequestContext,
) -> Result<(), ExplorerError> {
    Err(unsupported("clear thumbnail cache", "L2"))
}
