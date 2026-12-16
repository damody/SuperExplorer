//! Linux system appearance: high contrast and the dark-mode fallback for desktops whose
//! portal reports no color-scheme preference (`gpui_linux` already follows the portal itself).

use std::{sync::Once, time::Duration};

use anyhow::Result;
use explorer_ui::{
    UiTokens,
    theme::{Rgba8, SystemColorRole, ThemeTokens},
};

/// How often the gsettings fallback is re-read; portal changes reach GPUI immediately.
const APPEARANCE_POLL: Duration = Duration::from_secs(3);

/// Returns a high-contrast palette when the desktop asks for one. Also starts, once, the
/// background monitor that feeds `explorer_ui::theme::set_platform_dark_hint`.
///
/// # Errors
///
/// Never fails on Linux; an unreachable portal means "not high contrast".
pub fn high_contrast_tokens() -> Result<Option<UiTokens>> {
    start_appearance_monitor();
    let (preference, _) = explorer_linux_system::theme::detect();
    if !explorer_linux_system::theme::high_contrast() {
        return Ok(None);
    }
    let dark = preference.is_dark();
    Ok(Some(UiTokens {
        theme: ThemeTokens::windows_high_contrast(|role| high_contrast_color(role, dark)),
        ..UiTokens::default()
    }))
}

/// Windows' "High Contrast Black" / "High Contrast White" system colors.
const fn high_contrast_color(role: SystemColorRole, dark: bool) -> Rgba8 {
    match (role, dark) {
        (
            SystemColorRole::Window | SystemColorRole::ButtonFace | SystemColorRole::HighlightText,
            true,
        )
        | (SystemColorRole::HighlightText | SystemColorRole::WindowText, false) => {
            Rgba8::opaque(0, 0, 0)
        }
        (SystemColorRole::GrayText, true) => Rgba8::opaque(0x3f, 0xf2, 0x3f),
        (SystemColorRole::Highlight, true) => Rgba8::opaque(0x1a, 0xeb, 0xff),
        (SystemColorRole::Hotlight, true) => Rgba8::opaque(0xff, 0xff, 0),
        (SystemColorRole::WindowText, true)
        | (SystemColorRole::Window | SystemColorRole::ButtonFace, false) => {
            Rgba8::opaque(0xff, 0xff, 0xff)
        }
        (SystemColorRole::GrayText, false) => Rgba8::opaque(0x60, 0, 0),
        (SystemColorRole::Highlight, false) => Rgba8::opaque(0x37, 0, 0x6e),
        (SystemColorRole::Hotlight, false) => Rgba8::opaque(0, 0, 0x9f),
    }
}

fn start_appearance_monitor() {
    static STARTED: Once = Once::new();
    STARTED.call_once(|| {
        let spawned = std::thread::Builder::new()
            .name("linux-appearance".to_owned())
            .spawn(|| {
                loop {
                    let (preference, source) = explorer_linux_system::theme::detect();
                    explorer_ui::theme::set_platform_dark_hint(preference.is_dark());
                    tracing::trace!(?preference, ?source, "Linux appearance sampled");
                    std::thread::sleep(APPEARANCE_POLL);
                }
            });
        if let Err(error) = spawned {
            tracing::warn!(%error, "Linux appearance monitor could not start");
        }
    });
}
