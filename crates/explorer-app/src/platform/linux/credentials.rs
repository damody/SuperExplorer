//! Linux counterpart of the Windows Credential Manager helpers (`explorer_automation_win`).
//!
//! Secrets go through `explorer_remote::credential_store` (Secret Service, falling back to a
//! 0600 encrypted file); the Windows function names are kept for the shared call sites.

use explorer_automation::{AutomationError, AutomationErrorKind};

fn credential_error(operation: &str, error: &anyhow::Error) -> AutomationError {
    tracing::warn!(%error, operation, "Linux credential store failed");
    AutomationError::new(
        AutomationErrorKind::Unavailable,
        operation,
        true,
        "無法存取系統密碼庫。",
    )
}

/// # Errors
///
/// Returns an error when neither the Secret Service nor the encrypted file store is usable.
pub fn load_windows_credential(key: &str) -> Result<Option<String>, AutomationError> {
    explorer_remote::credential_store::load_credential(key)
        .map_err(|error| credential_error("credential.load", &error))
}

/// # Errors
///
/// Returns an error when neither the Secret Service nor the encrypted file store is usable.
#[expect(
    clippy::needless_pass_by_value,
    reason = "same signature as explorer_automation_win"
)]
pub fn store_windows_credential(key: &str, secret: String) -> Result<(), AutomationError> {
    explorer_remote::credential_store::store_credential(key, &secret)
        .map_err(|error| credential_error("credential.store", &error))
}

/// # Errors
///
/// Returns an error when neither the Secret Service nor the encrypted file store is usable.
pub fn remove_windows_credential(key: &str) -> Result<(), AutomationError> {
    explorer_remote::credential_store::remove_credential(key)
        .map_err(|error| credential_error("credential.remove", &error))
}
