//! freedesktop thumbnail spec (`~/.cache/thumbnails`) and generated thumbnails. TODO(L2).

use explorer_common::ExplorerError;
use explorer_model::{LocationDescriptor, RequestContext, ThumbnailRequestKey};

use crate::{errors::unsupported, service::ServiceContext};

/// Runs inline on the dispatcher: an implementation must start its own worker before doing I/O.
/// The failure maps to `ThumbnailTerminal::Fallback(Unsupported)`.
pub(crate) fn load_thumbnail(
    _service: &ServiceContext,
    _context: &RequestContext,
    _key: &ThumbnailRequestKey,
    _location: &LocationDescriptor,
    _cache_only: bool,
) -> Result<(), ExplorerError> {
    Err(unsupported("load thumbnail", "L2"))
}

pub(crate) fn clear_thumbnail_cache(
    _service: &ServiceContext,
    _context: &RequestContext,
) -> Result<(), ExplorerError> {
    Err(unsupported("clear thumbnail cache", "L2"))
}
