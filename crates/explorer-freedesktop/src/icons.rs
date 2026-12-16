//! End-to-end icon resolution: path or MIME type → theme icon file → premultiplied bitmap.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::icon_theme::{self, Appearance, IconLookup};
use crate::mime::MimeDatabase;
use crate::raster::{self, IconBitmap};

/// A rasterized theme icon and where it came from.
#[derive(Clone, Debug)]
pub struct ResolvedIcon {
    pub source: PathBuf,
    pub mime: Option<String>,
    pub bitmap: Arc<IconBitmap>,
}

/// Rasterizes the first resolvable name at `size` device pixels (`scale` is the integer
/// display scale used to prefer `@2x` theme directories).
pub fn icon_for_names(
    names: &[String],
    size: u32,
    scale: u32,
    appearance: Appearance,
) -> Option<ResolvedIcon> {
    let lookup = IconLookup::global();
    let theme =
        icon_theme::theme_for_appearance(lookup, &icon_theme::configured_theme_name(), appearance);
    let scale = scale.max(1);
    // Theme sizes are logical; ask for the logical size at the display scale.
    let logical = (size / scale).max(1);
    let source = lookup.find_icon(&theme, names, logical, scale)?;
    let bitmap = raster::rasterize_cached(&source, size).ok()?;
    Some(ResolvedIcon {
        source,
        mime: None,
        bitmap,
    })
}

/// Icon for a local file system object.
pub fn icon_for_path(
    path: &Path,
    size: u32,
    scale: u32,
    appearance: Appearance,
) -> Option<ResolvedIcon> {
    let database = MimeDatabase::global();
    let (mut names, mime) = icon_theme::icon_names_for_path(database, path);
    if mime == "application/x-desktop"
        && let Some(icon) = desktop_file_icon(path)
    {
        names.insert(0, icon);
    }
    let mut resolved = icon_for_names(&names, size, scale, appearance)?;
    resolved.mime = Some(mime);
    Some(resolved)
}

/// Icon for an item known only by name (remote providers, archive members).
pub fn icon_for_name(
    file_name: &str,
    is_container: bool,
    size: u32,
    scale: u32,
    appearance: Appearance,
) -> Option<ResolvedIcon> {
    let names = icon_theme::icon_names_for_name(MimeDatabase::global(), file_name, is_container);
    icon_for_names(&names, size, scale, appearance)
}

/// Icon for a MIME type.
pub fn icon_for_mime(
    mime: &str,
    size: u32,
    scale: u32,
    appearance: Appearance,
) -> Option<ResolvedIcon> {
    let names = MimeDatabase::global().icon_names(mime);
    let mut resolved = icon_for_names(&names, size, scale, appearance)?;
    resolved.mime = Some(mime.to_owned());
    Some(resolved)
}

/// The `Icon=` of a `.desktop` launcher, so launchers show their application artwork.
fn desktop_file_icon(path: &Path) -> Option<String> {
    let metadata = fs::metadata(path).ok()?;
    if metadata.len() > 256 * 1024 {
        return None;
    }
    let text = fs::read_to_string(path).ok()?;
    let mut in_entry = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
        } else if in_entry && let Some(value) = line.strip_prefix("Icon=") {
            let value = value.trim();
            return (!value.is_empty()).then(|| value.to_owned());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn visible(bitmap: &IconBitmap) -> bool {
        bitmap
            .rgba
            .iter()
            .skip(3)
            .step_by(4)
            .filter(|alpha| **alpha > 0)
            .count()
            > (bitmap.width * bitmap.height / 16) as usize
    }

    #[test]
    fn system_icons_render_for_folders_text_and_images() {
        if !IconLookup::global().has_theme("hicolor") {
            return;
        }
        let folder =
            icon_for_path(Path::new("/tmp"), 32, 1, Appearance::Light).expect("folder icon");
        assert_eq!((folder.bitmap.width, folder.bitmap.height), (32, 32));
        assert!(visible(&folder.bitmap), "{:?}", folder.source);
        for name in ["notes.txt", "photo.png", "archive.tar.gz", "unknown.zzzz"] {
            let icon = icon_for_name(name, false, 48, 1, Appearance::Dark)
                .unwrap_or_else(|| panic!("{name}"));
            assert!(visible(&icon.bitmap), "{name}: {:?}", icon.source);
        }
        let hidpi = icon_for_mime("text/plain", 64, 2, Appearance::Light).expect("hidpi");
        assert_eq!(hidpi.bitmap.width, 64);
    }

    #[test]
    fn desktop_launchers_use_their_icon_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.desktop");
        fs::write(
            &path,
            "[Desktop Action x]\nIcon=wrong\n[Desktop Entry]\nName=App\nIcon= my-app \n",
        )
        .unwrap();
        assert_eq!(desktop_file_icon(&path).as_deref(), Some("my-app"));
    }
}
