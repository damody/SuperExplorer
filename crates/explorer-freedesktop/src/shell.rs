//! Protocol adapters used by `LinuxShellService`: they turn `explorer_model` icon, thumbnail,
//! and open-with requests into freedesktop lookups and owned results.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use explorer_common::{ExplorerError, ExplorerErrorKind};
use explorer_model::{
    LocationDescriptor, RequestContext, ShellIconFallbackReason, ShellIconKey, ShellIconPayload,
    ThumbnailFallbackReason, ThumbnailMode, ThumbnailRequestKey, ThumbnailSource,
    ThumbnailTerminal,
};

use crate::desktop_entry::{self, DesktopEntry};
use crate::icon_theme::Appearance;
use crate::icons;
use crate::launch;
use crate::mime::MimeDatabase;
use crate::mimeapps::Associations;
use crate::thumbnail::{self, ThumbnailError, ThumbnailSize};

/// External thumbnailers (evince, ffmpegthumbnailer, …) get this long before the request falls
/// back to the type icon.
const THUMBNAILER_TIMEOUT: Duration = Duration::from_secs(10);

fn display_scale(dpi: u16) -> u32 {
    (u32::from(dpi.max(96)) + 48) / 96
}

fn icon_error(operation: &'static str, detail: impl Into<String>) -> ExplorerError {
    ExplorerError::new(
        ExplorerErrorKind::Availability,
        operation,
        true,
        "無法載入 Linux 圖示。",
        detail,
    )
}

/// Rows that share one icon (all folders, all files of one extension) are requested through
/// placeholder paths built by the UI (`C:\__super_explorer_folder_base__`,
/// `C:\__super_explorer_base__.<ext>`); they never exist on disk.
enum SharedIcon {
    Folder,
    Named(String),
}

fn shared_icon_sentinel(path: &Path) -> Option<SharedIcon> {
    let raw = path.to_str()?;
    let name = raw.rsplit('\\').next()?;
    if !raw.contains('\\') || path.exists() {
        return None;
    }
    if name == "__super_explorer_folder_base__" {
        return Some(SharedIcon::Folder);
    }
    name.strip_prefix("__super_explorer_base__")
        .map(|rest| SharedIcon::Named(format!("file{rest}")))
}

/// Resolves and rasterizes the icon for a Shell icon key.
///
/// # Errors
///
/// Returns an availability error when no theme icon exists or rasterization fails.
pub fn load_shell_icon(key: &ShellIconKey) -> Result<ShellIconPayload, ExplorerError> {
    let size = u32::from(key.size_bucket.clamp(8, 1024));
    let scale = display_scale(key.dpi);
    let appearance = Appearance::from(key.theme);
    let (resolved, fallback) = match &key.location {
        LocationDescriptor::FileSystem(path) if let Some(sentinel) = shared_icon_sentinel(path) => {
            let resolved = match sentinel {
                SharedIcon::Folder => {
                    icons::icon_for_names(&["folder".to_owned()], size, scale, appearance)
                }
                SharedIcon::Named(name) => {
                    icons::icon_for_name(&name, false, size, scale, appearance)
                }
            };
            (resolved, None)
        }
        LocationDescriptor::FileSystem(path) => {
            match icons::icon_for_path(path, size, scale, appearance) {
                Some(resolved) => (Some(resolved), None),
                None => (
                    icons::icon_for_names(
                        &["application-x-generic".to_owned()],
                        size,
                        scale,
                        appearance,
                    ),
                    Some(ShellIconFallbackReason::UnsupportedItem),
                ),
            }
        }
        LocationDescriptor::Virtual(location) => {
            let name = location
                .components
                .last()
                .map(String::as_str)
                .unwrap_or_default();
            // Virtual rows do not carry a container flag here; names without an extension are
            // far more often folders on remote providers.
            let looks_like_folder = location.components.is_empty() || !name.contains('.');
            (
                icons::icon_for_name(name, looks_like_folder, size, scale, appearance),
                None,
            )
        }
        LocationDescriptor::ShellNamespace(_)
        | LocationDescriptor::ParsingName(_)
        | LocationDescriptor::KnownFolder(_) => (
            icons::icon_for_names(&["folder".to_owned()], size, scale, appearance),
            Some(ShellIconFallbackReason::UnsupportedItem),
        ),
    };
    let resolved = resolved
        .ok_or_else(|| icon_error("load_shell_icon", "no icon theme provides a matching icon"))?;
    (*resolved.bitmap)
        .clone()
        .into_payload(key.clone(), fallback)
        .map_err(|error| icon_error("load_shell_icon", format!("{error:?}")))
}

fn expired(context: &RequestContext) -> Option<ThumbnailFallbackReason> {
    if context.cancellation.is_cancelled() {
        Some(ThumbnailFallbackReason::Cancelled)
    } else if context.deadline.is_elapsed_at(Instant::now()) {
        Some(ThumbnailFallbackReason::Timeout)
    } else {
        None
    }
}

/// Loads a content thumbnail (or, for [`ThumbnailMode::IconOnly`], the type icon) fitted inside
/// `key.physical_size`.
pub fn load_thumbnail(
    context: &RequestContext,
    key: &ThumbnailRequestKey,
    location: &LocationDescriptor,
    cache_only: bool,
    maximum_decoded_bytes: usize,
) -> ThumbnailTerminal {
    if let Some(reason) = expired(context) {
        return ThumbnailTerminal::Fallback(reason);
    }
    let requested = u32::from(key.physical_size.clamp(16, 1024));
    if key.mode == ThumbnailMode::IconOnly {
        let icon_key = ShellIconKey {
            item_id: Some(key.item_id.clone()),
            location: location.clone(),
            size_bucket: key.physical_size,
            dpi: key.dpi,
            theme: key.theme,
            association_generation: key.association_generation,
            overlay_generation: key.overlay_generation,
        };
        return match load_shell_icon(&icon_key) {
            Ok(payload) => ready(
                ThumbnailSource::ShellIcon,
                explorer_model::ThumbnailPixels {
                    width: u32::from(payload.width),
                    height: u32::from(payload.height),
                    stride: payload.stride,
                    bytes: payload.rgba,
                },
                maximum_decoded_bytes,
            ),
            Err(_) => ThumbnailTerminal::Fallback(ThumbnailFallbackReason::Unsupported),
        };
    }
    let Some(path) = location.path() else {
        return ThumbnailTerminal::Fallback(ThumbnailFallbackReason::Unsupported);
    };
    if path.is_dir() {
        return ThumbnailTerminal::Fallback(ThumbnailFallbackReason::Unsupported);
    }
    let size = ThumbnailSize::for_pixels(requested);
    if cache_only {
        return thumbnail::read_cached(path, size).map_or(
            ThumbnailTerminal::Fallback(ThumbnailFallbackReason::Offline),
            |image| {
                fitted(
                    ThumbnailSource::DiskCache,
                    &image,
                    requested,
                    maximum_decoded_bytes,
                )
            },
        );
    }
    let (mime, _) = MimeDatabase::global().type_for_path(path);
    let outcome = thumbnail::load_or_generate(path, &mime, requested, THUMBNAILER_TIMEOUT);
    if let Some(reason) = expired(context) {
        return ThumbnailTerminal::Fallback(reason);
    }
    match outcome {
        Ok((image, origin)) => {
            let source = match origin {
                thumbnail::Origin::DiskCache => ThumbnailSource::DiskCache,
                thumbnail::Origin::Generated => ThumbnailSource::Provider,
            };
            fitted(source, &image, requested, maximum_decoded_bytes)
        }
        Err(ThumbnailError::Unsupported) => {
            ThumbnailTerminal::Fallback(ThumbnailFallbackReason::Unsupported)
        }
        Err(ThumbnailError::Timeout) => {
            ThumbnailTerminal::Fallback(ThumbnailFallbackReason::Timeout)
        }
        Err(error) => {
            tracing::debug!(%error, path = %path.display(), "Linux thumbnail provider failed");
            ThumbnailTerminal::Fallback(ThumbnailFallbackReason::ProviderFailure)
        }
    }
}

fn fitted(
    source: ThumbnailSource,
    image: &image::RgbaImage,
    requested: u32,
    maximum: usize,
) -> ThumbnailTerminal {
    let (width, height) = image.dimensions();
    let image = if width.max(height) > requested {
        let longest = u64::from(width.max(height));
        let scale = |value: u32| {
            u32::try_from(u64::from(value) * u64::from(requested) / longest)
                .unwrap_or(1)
                .max(1)
        };
        image::imageops::resize(
            image,
            scale(width),
            scale(height),
            image::imageops::FilterType::Triangle,
        )
    } else {
        image.clone()
    };
    ready(source, thumbnail::to_premultiplied_rgba(image), maximum)
}

fn ready(
    source: ThumbnailSource,
    pixels: explorer_model::ThumbnailPixels,
    maximum: usize,
) -> ThumbnailTerminal {
    if pixels.validate(maximum).is_err() {
        return ThumbnailTerminal::Fallback(ThumbnailFallbackReason::ResourceLimit);
    }
    ThumbnailTerminal::Ready { source, pixels }
}

/// Clears thumbnails this application created; other applications' cache entries are kept,
/// mirroring the Windows build which never clears the system thumbnail cache.
pub fn clear_thumbnail_cache() -> bool {
    thumbnail::clear_cache(true).is_ok()
}

/// Installed applications, rescanned at most every few seconds. Menus ask for candidates on the
/// UI thread, so repeated right-clicks must not re-parse every `.desktop` file.
fn installed_applications() -> Arc<Vec<DesktopEntry>> {
    const MAX_AGE: Duration = Duration::from_secs(5);
    type Cache = Mutex<Option<(Instant, Arc<Vec<DesktopEntry>>)>>;
    static CACHE: OnceLock<Cache> = OnceLock::new();
    let mut cache = CACHE
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((loaded, apps)) = cache.as_ref()
        && loaded.elapsed() < MAX_AGE
    {
        return Arc::clone(apps);
    }
    let apps = Arc::new(desktop_entry::scan_applications());
    *cache = Some((Instant::now(), Arc::clone(&apps)));
    apps
}

/// One "Open with" choice.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OpenWithApp {
    pub desktop_id: String,
    pub name: String,
    pub icon: Option<String>,
    pub is_default: bool,
}

/// The MIME type of `path` followed by its ancestors.
pub fn mime_chain(path: &Path) -> Vec<String> {
    let database = MimeDatabase::global();
    let (mime, _) = database.type_for_path(path);
    database.ancestry(&mime)
}

/// Applications that can open every path, default first. Types are taken from the first path;
/// applications that do not support a later path's type are dropped.
pub fn open_with_candidates(paths: &[PathBuf]) -> Vec<OpenWithApp> {
    let Some(first) = paths.first() else {
        return Vec::new();
    };
    let chain = mime_chain(first);
    // A large selection is mostly a handful of types: resolve each distinct type once.
    let mut others: Vec<Vec<String>> = Vec::new();
    for path in &paths[1..] {
        let other = mime_chain(path);
        if other != chain && !others.contains(&other) {
            others.push(other);
        }
    }
    candidates_for_chains(&chain, &others)
}

fn candidates_for_chains(chain: &[String], others: &[Vec<String>]) -> Vec<OpenWithApp> {
    let apps = installed_applications();
    let associations = Associations::load();
    let default_id = associations
        .default_app(chain, &apps)
        .map(|entry| entry.id.clone());
    let others = others
        .iter()
        .map(|other| {
            associations
                .candidates(other, &apps)
                .into_iter()
                .map(|candidate| candidate.id.as_str())
                .collect::<std::collections::HashSet<_>>()
        })
        .collect::<Vec<_>>();
    associations
        .candidates(chain, &apps)
        .into_iter()
        .filter(|entry| others.iter().all(|ids| ids.contains(entry.id.as_str())))
        .map(|entry| OpenWithApp {
            desktop_id: entry.id.clone(),
            name: entry.name.clone(),
            icon: entry.icon.clone(),
            is_default: Some(&entry.id) == default_id.as_ref(),
        })
        .collect()
}

fn find_app(desktop_id: &str) -> Option<DesktopEntry> {
    installed_applications()
        .iter()
        .find(|entry| entry.id == desktop_id)
        .cloned()
}

fn open_error(detail: impl Into<String>) -> ExplorerError {
    ExplorerError::new(
        ExplorerErrorKind::Availability,
        "open_item",
        true,
        "無法開啟這個項目。",
        detail,
    )
}

/// Launches `paths` with a specific application.
///
/// # Errors
///
/// Returns an error when the application is not installed or cannot be started.
pub fn open_with(desktop_id: &str, paths: &[PathBuf]) -> Result<(), ExplorerError> {
    let entry = find_app(desktop_id)
        .ok_or_else(|| open_error(format!("application {desktop_id} is not installed")))?;
    launch::launch(&entry, paths).map_err(|error| open_error(error.to_string()))
}

/// Opens `path` with its default application, falling back to `gio open`/`xdg-open`.
///
/// # Errors
///
/// Returns an error when neither the default application nor the fallbacks can start.
pub fn open_default(path: &Path) -> Result<(), ExplorerError> {
    let apps = installed_applications();
    let chain = mime_chain(path);
    if let Some(entry) = Associations::load().default_app(&chain, &apps)
        && launch::launch(entry, &[path.to_path_buf()]).is_ok()
    {
        return Ok(());
    }
    launch::open_with_default(path).map_err(|error| open_error(error.to_string()))
}

/// Makes `desktop_id` the default application for the type of `path`.
///
/// # Errors
///
/// Returns an error when `mimeapps.list` cannot be written.
pub fn set_default_app(path: &Path, desktop_id: &str) -> Result<(), ExplorerError> {
    let (mime, _) = MimeDatabase::global().type_for_path(path);
    crate::mimeapps::set_default(&mime, desktop_id).map_err(|error| {
        ExplorerError::new(
            ExplorerErrorKind::Availability,
            "set_default_application",
            true,
            "無法設定預設程式。",
            error.to_string(),
        )
    })
}

/// Opens the user's terminal in `directory`.
///
/// # Errors
///
/// Returns an error when no terminal emulator is installed.
pub fn open_terminal(directory: &Path) -> Result<(), ExplorerError> {
    launch::open_terminal_in(directory).map_err(|error| {
        ExplorerError::new(
            ExplorerErrorKind::Availability,
            "open_terminal",
            true,
            "找不到可用的終端機程式。",
            error.to_string(),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use explorer_model::{ShellIconTheme, ShellItemId, TabId};

    fn context() -> RequestContext {
        RequestContext::new(TabId::new(), explorer_model::Generation::new(1))
    }

    #[test]
    fn open_with_candidates_agree_for_one_and_many_files_of_a_type() {
        let dir = tempfile::tempdir().expect("temp dir");
        let paths = (0..50)
            .map(|index| {
                let path = dir.path().join(format!("note-{index}.txt"));
                std::fs::write(&path, b"text").expect("write");
                path
            })
            .collect::<Vec<_>>();
        // Same type for every file: the selection offers exactly what one file offers.
        assert_eq!(
            open_with_candidates(&paths),
            open_with_candidates(&paths[..1])
        );
        assert!(open_with_candidates(&[]).is_empty());
    }

    #[test]
    fn shared_icon_placeholders_map_to_folder_and_extension_icons() {
        assert!(matches!(
            shared_icon_sentinel(Path::new(r"C:\__super_explorer_folder_base__")),
            Some(SharedIcon::Folder)
        ));
        assert!(matches!(
            shared_icon_sentinel(Path::new(r"C:\__super_explorer_base__.png")),
            Some(SharedIcon::Named(name)) if name == "file.png"
        ));
        assert!(matches!(
            shared_icon_sentinel(Path::new(r"C:\__super_explorer_base__.")),
            Some(SharedIcon::Named(name)) if name == "file."
        ));
        assert!(shared_icon_sentinel(Path::new("/tmp/a.png")).is_none());
    }

    #[test]
    fn dpi_maps_to_integer_scale() {
        assert_eq!(display_scale(96), 1);
        assert_eq!(display_scale(120), 1);
        assert_eq!(display_scale(144), 2);
        assert_eq!(display_scale(192), 2);
        assert_eq!(display_scale(0), 1);
    }

    #[test]
    fn thumbnails_are_fitted_inside_the_requested_size() {
        let image = image::RgbaImage::from_pixel(400, 200, image::Rgba([10, 20, 30, 255]));
        let ThumbnailTerminal::Ready { pixels, .. } =
            fitted(ThumbnailSource::Provider, &image, 96, usize::MAX)
        else {
            panic!("expected pixels");
        };
        assert_eq!((pixels.width, pixels.height), (96, 48));
        let tiny = image::RgbaImage::new(10, 10);
        let ThumbnailTerminal::Ready { pixels, .. } =
            fitted(ThumbnailSource::Provider, &tiny, 96, usize::MAX)
        else {
            panic!("expected pixels");
        };
        assert_eq!(pixels.width, 10, "never upscaled");
        assert!(matches!(
            fitted(ThumbnailSource::Provider, &image, 96, 16),
            ThumbnailTerminal::Fallback(ThumbnailFallbackReason::ResourceLimit)
        ));
    }

    #[test]
    fn folders_and_virtual_locations_do_not_produce_content_thumbnails() {
        let key = ThumbnailRequestKey {
            item_id: ShellItemId::from_provider_bytes([1]).unwrap(),
            physical_size: 96,
            dpi: 96,
            mode: ThumbnailMode::Thumbnail,
            source_generation: 1,
            theme: ShellIconTheme::Light,
            association_generation: 0,
            overlay_generation: 0,
        };
        let folder = LocationDescriptor::file_system(std::env::temp_dir());
        assert_eq!(
            load_thumbnail(&context(), &key, &folder, false, usize::MAX),
            ThumbnailTerminal::Fallback(ThumbnailFallbackReason::Unsupported)
        );
        let cancelled = context();
        cancelled.cancellation.cancel();
        assert_eq!(
            load_thumbnail(&cancelled, &key, &folder, false, usize::MAX),
            ThumbnailTerminal::Fallback(ThumbnailFallbackReason::Cancelled)
        );
    }

    #[test]
    fn shell_icon_payload_matches_requested_bucket_when_theme_installed() {
        if !crate::icon_theme::IconLookup::global().has_theme("hicolor") {
            return;
        }
        let key = ShellIconKey {
            item_id: None,
            location: LocationDescriptor::file_system(std::env::temp_dir()),
            size_bucket: 32,
            dpi: 96,
            theme: ShellIconTheme::Dark,
            association_generation: 0,
            overlay_generation: 0,
        };
        let payload = load_shell_icon(&key).unwrap();
        assert_eq!(
            (payload.width, payload.height, payload.stride),
            (32, 32, 128)
        );
        assert_eq!(payload.key, key);
    }
}
