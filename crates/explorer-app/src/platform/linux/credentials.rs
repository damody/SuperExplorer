//! Linux stand-in for Windows Credential Manager (`explorer_automation_win` credentials).
//!
//! TODO(L4): Secret Service (libsecret / `org.freedesktop.secrets`) with an encrypted-file
//! fallback. Until then secrets live only in this process's memory: a saved SFTP password
//! works for the current session and is asked again after restart. Nothing touches disk.

use std::{
    collections::HashMap,
    sync::{Mutex, OnceLock, PoisonError},
};

use explorer_automation::AutomationError;

fn vault() -> &'static Mutex<HashMap<String, String>> {
    static VAULT: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    VAULT.get_or_init(|| Mutex::new(HashMap::new()))
}

/// # Errors
///
/// Never fails on Linux.
pub fn load_windows_credential(key: &str) -> Result<Option<String>, AutomationError> {
    Ok(vault()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(key)
        .cloned())
}

/// # Errors
///
/// Never fails on Linux.
pub fn store_windows_credential(key: &str, secret: String) -> Result<(), AutomationError> {
    vault()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(key.to_owned(), secret);
    Ok(())
}

/// # Errors
///
/// Never fails on Linux.
pub fn remove_windows_credential(key: &str) -> Result<(), AutomationError> {
    vault()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(key);
    Ok(())
}
