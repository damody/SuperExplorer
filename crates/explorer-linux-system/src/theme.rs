//! System light/dark preference: xdg-desktop-portal `color-scheme`, falling
//! back to GNOME gsettings (`color-scheme`, then a `-dark` GTK theme name).

use std::{
    process::{Command, Stdio},
    time::Duration,
};

use zbus::{
    blocking::{Connection, Proxy},
    zvariant::{OwnedValue, Value},
};

/// Desktop color-scheme preference.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ColorSchemePreference {
    NoPreference,
    PreferDark,
    PreferLight,
}

impl ColorSchemePreference {
    /// Portal values: 0 = no preference, 1 = prefer dark, 2 = prefer light.
    pub const fn from_portal(value: u32) -> Self {
        match value {
            1 => Self::PreferDark,
            2 => Self::PreferLight,
            _ => Self::NoPreference,
        }
    }

    pub const fn is_dark(self) -> bool {
        matches!(self, Self::PreferDark)
    }
}

/// Where the answer came from.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ColorSchemeSource {
    Portal,
    GsettingsColorScheme,
    GtkThemeName,
    Default,
}

/// Parses `gsettings get org.gnome.desktop.interface color-scheme` output.
pub fn parse_gsettings_color_scheme(output: &str) -> Option<ColorSchemePreference> {
    match output.trim().trim_matches('\'') {
        "prefer-dark" => Some(ColorSchemePreference::PreferDark),
        "prefer-light" => Some(ColorSchemePreference::PreferLight),
        "default" => Some(ColorSchemePreference::NoPreference),
        _ => None,
    }
}

/// Treats GTK theme names such as `Adwaita-dark` or `Yaru-dark` as dark.
pub fn gtk_theme_is_dark(output: &str) -> bool {
    let name = output.trim().trim_matches('\'').to_ascii_lowercase();
    name.ends_with("-dark") || name.ends_with(":dark") || name.contains("-dark-")
}

/// Detects the preference, trying the portal first.
pub fn detect() -> (ColorSchemePreference, ColorSchemeSource) {
    if let Some(preference) = portal_color_scheme() {
        // A portal answering "no preference" may sit on top of a desktop that
        // only exposes a dark GTK theme; let gsettings refine that case.
        if preference != ColorSchemePreference::NoPreference {
            return (preference, ColorSchemeSource::Portal);
        }
    }
    detect_gsettings()
}

/// gsettings-only detection (also used when no session bus is reachable).
pub fn detect_gsettings() -> (ColorSchemePreference, ColorSchemeSource) {
    if let Some(output) = gsettings("color-scheme")
        && let Some(preference) = parse_gsettings_color_scheme(&output)
        && preference != ColorSchemePreference::NoPreference
    {
        return (preference, ColorSchemeSource::GsettingsColorScheme);
    }
    if let Some(output) = gsettings("gtk-theme")
        && gtk_theme_is_dark(&output)
    {
        return (
            ColorSchemePreference::PreferDark,
            ColorSchemeSource::GtkThemeName,
        );
    }
    (
        ColorSchemePreference::NoPreference,
        ColorSchemeSource::Default,
    )
}

/// Reads `org.freedesktop.appearance color-scheme` from the Settings portal.
pub fn portal_color_scheme() -> Option<ColorSchemePreference> {
    portal_appearance_u32("color-scheme").map(ColorSchemePreference::from_portal)
}

/// High contrast: portal `org.freedesktop.appearance contrast` (1 = higher), falling back to
/// GNOME's `org.gnome.desktop.a11y.interface high-contrast`.
pub fn high_contrast() -> bool {
    if let Some(value) = portal_appearance_u32("contrast") {
        return value == 1;
    }
    gsettings_in("org.gnome.desktop.a11y.interface", "high-contrast")
        .is_some_and(|output| output.trim() == "true")
}

fn portal_appearance_u32(key: &str) -> Option<u32> {
    let connection = Connection::session().ok()?;
    let proxy = Proxy::new(
        &connection,
        "org.freedesktop.portal.Desktop",
        "/org/freedesktop/portal/desktop",
        "org.freedesktop.portal.Settings",
    )
    .ok()?;
    // ReadOne (v2) returns the value directly; Read (v1) wraps it in a variant.
    let value: OwnedValue = proxy
        .call("ReadOne", &("org.freedesktop.appearance", key))
        .or_else(|_| proxy.call("Read", &("org.freedesktop.appearance", key)))
        .ok()?;
    portal_value_to_u32(&value)
}

fn portal_value_to_u32(value: &OwnedValue) -> Option<u32> {
    // The v1 `Read` method wraps the value in an extra variant.
    match &**value {
        Value::U32(number) => Some(*number),
        Value::Value(inner) => match &**inner {
            Value::U32(number) => Some(*number),
            _ => None,
        },
        _ => None,
    }
}

fn gsettings(key: &str) -> Option<String> {
    gsettings_in("org.gnome.desktop.interface", key)
}

fn gsettings_in(schema: &str, key: &str) -> Option<String> {
    let mut child = Command::new("gsettings")
        .args(["get", schema, key])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    // gsettings can block on a wedged dconf; never stall the caller.
    let started = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) | Err(_) => return None,
            Ok(None) if started.elapsed() > Duration::from_secs(2) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
    let mut output = String::new();
    std::io::Read::read_to_string(&mut child.stdout.take()?, &mut output).ok()?;
    Some(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_portal_and_gsettings_values() {
        assert_eq!(
            ColorSchemePreference::from_portal(1),
            ColorSchemePreference::PreferDark
        );
        assert_eq!(
            ColorSchemePreference::from_portal(2),
            ColorSchemePreference::PreferLight
        );
        assert_eq!(
            ColorSchemePreference::from_portal(7),
            ColorSchemePreference::NoPreference
        );
        assert_eq!(
            parse_gsettings_color_scheme("'prefer-dark'\n"),
            Some(ColorSchemePreference::PreferDark)
        );
        assert_eq!(parse_gsettings_color_scheme("'bogus'"), None);
        assert!(gtk_theme_is_dark("'Yaru-dark'\n"));
        assert!(gtk_theme_is_dark("'Adwaita-dark'"));
        assert!(!gtk_theme_is_dark("'Yaru'"));
    }

    #[test]
    fn unwraps_portal_variants() {
        let direct = OwnedValue::from(1_u32);
        assert_eq!(portal_value_to_u32(&direct), Some(1));
        let nested = OwnedValue::try_from(Value::Value(Box::new(Value::U32(2)))).unwrap();
        assert_eq!(portal_value_to_u32(&nested), Some(2));
    }

    #[test]
    fn detection_never_panics_without_a_desktop() {
        let _ = detect();
    }
}
