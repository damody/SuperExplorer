//! Linux stand-in for Windows process prerequisites. GPUI's Linux backends handle per-output
//! scaling themselves, so there is nothing to configure before the first window.

use thiserror::Error;

/// Outcome of requesting per-monitor DPI awareness.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DpiAwarenessOutcome {
    Applied,
    AlreadyConfigured,
}

/// Failure to configure a required process prerequisite (never produced on Linux).
#[derive(Debug, Error)]
pub enum WindowsPrerequisiteError {
    #[error("process prerequisite failed with {hresult:#010x}")]
    DpiAwareness { hresult: i32 },
}

/// # Errors
///
/// Never fails on Linux.
pub const fn initialize_dpi_awareness() -> Result<DpiAwarenessOutcome, WindowsPrerequisiteError> {
    Ok(DpiAwarenessOutcome::AlreadyConfigured)
}
