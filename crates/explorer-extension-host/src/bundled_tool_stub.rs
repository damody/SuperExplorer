//! Non-Windows stand-in for `bundled_tool.rs` (Job Object sandboxed tool execution).
//!
//! TODO(L4): Linux implementation with process groups, `PR_SET_PDEATHSIG` and an attested,
//! read-only payload. Until then minting a tool handle reports `Unsupported`.

use crate::runtime_authority::{AuthorityEnvelopeV1, RuntimeAuthorityV1};
use explorer_extension_api::ToolHandleV1;
use std::{io, path::PathBuf, sync::Arc};

/// Opaque use-time grant minted only from one sealed contribution declaring
/// `tools.execute_bundled`. It contains no executable path or plugin bytes.
#[derive(Clone)]
pub struct BundledToolAuthorityV1 {
    _runtime: Arc<RuntimeAuthorityV1>,
    _envelope: AuthorityEnvelopeV1,
}

impl std::fmt::Debug for BundledToolAuthorityV1 {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("BundledToolAuthorityV1")
            .finish_non_exhaustive()
    }
}

impl BundledToolAuthorityV1 {
    pub(crate) fn from_host(
        runtime: Arc<RuntimeAuthorityV1>,
        envelope: AuthorityEnvelopeV1,
    ) -> Self {
        Self {
            _runtime: runtime,
            _envelope: envelope,
        }
    }
}

/// Bundled tool execution is not available on this platform yet.
///
/// # Errors
///
/// Always returns [`io::ErrorKind::Unsupported`].
pub fn mint_attested_tool_handle_v1(
    _executable: PathBuf,
    _authority: BundledToolAuthorityV1,
) -> Result<ToolHandleV1, io::Error> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "bundled tool execution is not yet supported on this platform (TODO(L4))",
    ))
}
