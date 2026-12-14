//! Linux stand-in for Windows high-contrast discovery.
//! TODO(L3): xdg-desktop-portal `org.freedesktop.appearance` (color-scheme, contrast).

use anyhow::Result;
use explorer_ui::UiTokens;

/// # Errors
///
/// Never fails on Linux; high-contrast themes are not detected yet.
pub const fn high_contrast_tokens() -> Result<Option<UiTokens>> {
    Ok(None)
}
