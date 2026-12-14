//! freedesktop.org Thumbnail Managing Standard.
//!
//! Implements the shared thumbnail cache under `$XDG_CACHE_HOME/thumbnails`
//! (<https://specifications.freedesktop.org/thumbnail-spec/latest/>): cache lookup and
//! validation through the PNG `Thumb::URI` / `Thumb::MTime` / `Thumb::Size` text chunks,
//! failure markers under `fail/superexplorer`, generation through the `image` crate for raster
//! formats it understands, and external `*.thumbnailer` programs for everything else.
//!
//! Every function that touches the cache has a public form that resolves the cache root from
//! the environment and a `*_in` form that takes the root (`$XDG_CACHE_HOME`, the directory that
//! *contains* `thumbnails/`) explicitly, so callers and tests never need to mutate the
//! process-global environment.

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, BufWriter, Cursor};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use explorer_model::ThumbnailPixels;
use image::imageops::FilterType;
use image::{DynamicImage, ImageFormat, ImageReader, Limits, RgbaImage};

use crate::xdg;

/// Upper bound for allocations made while decoding a source image.
pub const MAX_DECODE_ALLOC: u64 = 256 * 1024 * 1024;
/// Cached thumbnails larger than this are ignored instead of being read into memory.
const MAX_CACHE_FILE_BYTES: u64 = 64 * 1024 * 1024;
/// Name of this application's directory under `thumbnails/fail/`.
const FAIL_APP: &str = "superexplorer";
const SOFTWARE: &str = "SuperExplorer";
const POLL_INTERVAL: Duration = Duration::from_millis(10);

/// One of the size buckets defined by the specification.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum ThumbnailSize {
    /// 128×128, `normal/`.
    Normal,
    /// 256×256, `large/`.
    Large,
    /// 512×512, `x-large/`.
    XLarge,
    /// 1024×1024, `xx-large/`.
    XXLarge,
}

impl ThumbnailSize {
    /// All buckets, smallest first.
    pub const ALL: [Self; 4] = [Self::Normal, Self::Large, Self::XLarge, Self::XXLarge];

    /// Maximum edge length of the bucket in pixels.
    pub const fn pixels(self) -> u32 {
        match self {
            Self::Normal => 128,
            Self::Large => 256,
            Self::XLarge => 512,
            Self::XXLarge => 1024,
        }
    }

    /// Directory name under `thumbnails/`.
    pub const fn dir_name(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Large => "large",
            Self::XLarge => "x-large",
            Self::XXLarge => "xx-large",
        }
    }

    /// Smallest bucket whose edge is at least `pixels`; requests above 1024 get `XXLarge`.
    pub const fn for_pixels(pixels: u32) -> Self {
        if pixels <= 128 {
            Self::Normal
        } else if pixels <= 256 {
            Self::Large
        } else if pixels <= 512 {
            Self::XLarge
        } else {
            Self::XXLarge
        }
    }

    /// This bucket followed by every larger bucket.
    pub fn this_and_larger(self) -> impl Iterator<Item = Self> {
        Self::ALL.into_iter().filter(move |bucket| *bucket >= self)
    }
}

/// Where a returned thumbnail came from.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Origin {
    /// A valid entry of the shared on-disk cache (possibly from a larger bucket, downscaled).
    DiskCache,
    /// Freshly produced by the `image` crate or an external thumbnailer.
    Generated,
}

/// Thumbnail lookup or generation failure.
#[derive(Debug)]
pub enum ThumbnailError {
    /// No generator handles this file type.
    Unsupported,
    /// A generator was tried and failed, or a previous failure is recorded in the cache.
    Failed(String),
    /// An external thumbnailer exceeded its time budget and was killed.
    Timeout,
    /// `$XDG_CACHE_HOME` (and `$HOME`) are not set, so there is no cache directory.
    NoCacheDir,
    /// Filesystem error.
    Io(io::Error),
}

impl fmt::Display for ThumbnailError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported => formatter.write_str("no thumbnailer supports this file type"),
            Self::Failed(reason) => write!(formatter, "thumbnail generation failed: {reason}"),
            Self::Timeout => formatter.write_str("thumbnailer timed out"),
            Self::NoCacheDir => formatter.write_str("no XDG cache directory is available"),
            Self::Io(error) => write!(formatter, "thumbnail I/O error: {error}"),
        }
    }
}

impl std::error::Error for ThumbnailError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for ThumbnailError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Environment used by the thumbnail pipeline, resolved once and passed explicitly.
#[derive(Clone, Debug, Default)]
pub struct ThumbnailContext {
    /// `$XDG_CACHE_HOME`; `thumbnails/` lives directly beneath it.
    pub cache_root: Option<PathBuf>,
    /// Data directories searched for `thumbnailers/*.thumbnailer`, most important first.
    pub data_dirs: Vec<PathBuf>,
    /// `$PATH` used to resolve `TryExec` and the `Exec` program.
    pub search_path: Option<OsString>,
}

impl ThumbnailContext {
    /// Context from the process environment (`xdg::cache_home`, `xdg::all_data_dirs`, `$PATH`).
    pub fn from_env() -> Self {
        Self {
            cache_root: xdg::cache_home(),
            data_dirs: xdg::all_data_dirs(),
            search_path: std::env::var_os("PATH"),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// URIs and cache paths
// ---------------------------------------------------------------------------------------------

/// Bytes left unescaped in the path of a `file://` URI.
///
/// This is RFC 3986 `unreserved` plus `/` and the sub-delimiters `GLib`'s `g_filename_to_uri`
/// keeps (`! $ & ' ( ) * + , = : @`). Matching `GLib` byte-for-byte matters: the cache file name
/// is the MD5 of the URI, so any other escaping would never hit thumbnails written by GNOME.
fn is_uri_path_safe(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'-' | b'.'
                | b'_'
                | b'~'
                | b'/'
                | b'!'
                | b'$'
                | b'&'
                | b'\''
                | b'('
                | b')'
                | b'*'
                | b'+'
                | b','
                | b'='
                | b':'
                | b'@'
        )
}

fn percent_encode_path(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(bytes.len() + 8);
    for &byte in bytes {
        if is_uri_path_safe(byte) {
            out.push(char::from(byte));
        } else {
            out.push('%');
            out.push(char::from(HEX[usize::from(byte >> 4)]));
            out.push(char::from(HEX[usize::from(byte & 0x0F)]));
        }
    }
    out
}

/// Canonical `file://` URI of `path` (made absolute against the working directory if needed).
///
/// Every byte outside the safe set is percent-encoded with upper-case hex, so non-UTF-8 file
/// names are representable.
pub fn file_uri(path: &Path) -> String {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
    };
    format!(
        "file://{}",
        percent_encode_path(absolute.as_os_str().as_bytes())
    )
}

/// Lower-case hex MD5 of `uri`, the cache file stem.
pub fn uri_hash(uri: &str) -> String {
    format!("{:x}", md5::compute(uri.as_bytes()))
}

fn thumbnails_dir(cache_root: &Path) -> PathBuf {
    cache_root.join("thumbnails")
}

/// `<cache_root>/thumbnails/<bucket>/<md5(uri)>.png`.
pub fn cache_path_in(cache_root: &Path, uri: &str, size: ThumbnailSize) -> PathBuf {
    thumbnails_dir(cache_root)
        .join(size.dir_name())
        .join(format!("{}.png", uri_hash(uri)))
}

/// `$XDG_CACHE_HOME/thumbnails/<bucket>/<md5(uri)>.png`.
pub fn cache_path(uri: &str, size: ThumbnailSize) -> Option<PathBuf> {
    xdg::cache_home().map(|root| cache_path_in(&root, uri, size))
}

/// `<cache_root>/thumbnails/fail/superexplorer/<md5(uri)>.png`.
pub fn failed_path_in(cache_root: &Path, uri: &str) -> PathBuf {
    thumbnails_dir(cache_root)
        .join("fail")
        .join(FAIL_APP)
        .join(format!("{}.png", uri_hash(uri)))
}

/// Whether `path` lies inside `<cache_root>/thumbnails` (such files are never thumbnailed into
/// the cache themselves).
pub fn is_in_thumbnail_cache_in(cache_root: &Path, path: &Path) -> bool {
    let dir = thumbnails_dir(cache_root);
    if path.starts_with(&dir) {
        return true;
    }
    match (fs::canonicalize(path), fs::canonicalize(&dir)) {
        (Ok(path), Ok(dir)) => path.starts_with(dir),
        _ => false,
    }
}

// ---------------------------------------------------------------------------------------------
// Source metadata and PNG text chunks
// ---------------------------------------------------------------------------------------------

/// Identity of a source file as recorded in the thumbnail's text chunks.
#[derive(Clone, Debug, Eq, PartialEq)]
struct SourceInfo {
    uri: String,
    mtime: i64,
    size: u64,
}

impl SourceInfo {
    fn of(path: &Path) -> io::Result<Self> {
        let metadata = fs::metadata(path)?;
        Ok(Self {
            uri: file_uri(path),
            mtime: metadata.mtime(),
            size: metadata.len(),
        })
    }

    /// Spec validity rules: URI and `MTime` must be present and equal; Size, if present, too.
    fn matches(&self, text: &HashMap<String, String>) -> bool {
        if text.get("Thumb::URI").map(String::as_str) != Some(self.uri.as_str()) {
            return false;
        }
        let Some(mtime) = text.get("Thumb::MTime").and_then(|raw| parse_mtime(raw)) else {
            return false;
        };
        if mtime != self.mtime {
            return false;
        }
        match text.get("Thumb::Size") {
            Some(raw) => raw.trim().parse::<u64>().ok() == Some(self.size),
            None => true,
        }
    }
}

fn parse_mtime(raw: &str) -> Option<i64> {
    let raw = raw.trim();
    raw.parse::<i64>().ok().or_else(|| {
        // Some writers store fractional seconds; the spec compares whole seconds.
        let (whole, _) = raw.split_once('.')?;
        whole.parse::<i64>().ok()
    })
}

/// Collects `tEXt` and uncompressed `iTXt` chunks of a PNG byte stream.
fn png_text_chunks(bytes: &[u8]) -> Option<HashMap<String, String>> {
    const SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
    let mut rest = bytes.strip_prefix(SIGNATURE)?;
    let mut text = HashMap::new();
    while rest.len() >= 12 {
        let length = usize::try_from(u32::from_be_bytes(rest[0..4].try_into().ok()?)).ok()?;
        let kind = &rest[4..8];
        let end = 8usize.checked_add(length)?;
        let data = rest.get(8..end)?;
        rest = rest.get(end.checked_add(4)?..)?;
        match kind {
            b"tEXt" => {
                if let Some(nul) = data.iter().position(|&byte| byte == 0) {
                    let keyword = latin1(&data[..nul]);
                    text.entry(keyword)
                        .or_insert_with(|| latin1(&data[nul + 1..]));
                }
            }
            b"iTXt" => {
                if let Some((keyword, value)) = parse_itxt(data) {
                    text.entry(keyword).or_insert(value);
                }
            }
            b"IEND" => break,
            _ => {}
        }
    }
    Some(text)
}

fn latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|&byte| char::from(byte)).collect()
}

fn parse_itxt(data: &[u8]) -> Option<(String, String)> {
    let nul = data.iter().position(|&byte| byte == 0)?;
    let keyword = latin1(&data[..nul]);
    let rest = data.get(nul + 1..)?;
    let (&compressed, rest) = rest.split_first()?;
    if compressed != 0 {
        return None;
    }
    let rest = rest.get(1..)?; // compression method
    let language_end = rest.iter().position(|&byte| byte == 0)?;
    let rest = rest.get(language_end + 1..)?;
    let translated_end = rest.iter().position(|&byte| byte == 0)?;
    let value = std::str::from_utf8(rest.get(translated_end + 1..)?).ok()?;
    Some((keyword, value.to_owned()))
}

fn read_small_file(path: &Path) -> Option<Vec<u8>> {
    let metadata = fs::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_CACHE_FILE_BYTES {
        return None;
    }
    fs::read(path).ok()
}

fn decode_limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_alloc = Some(MAX_DECODE_ALLOC);
    limits
}

fn decode_png_bytes(bytes: &[u8]) -> Result<DynamicImage, ThumbnailError> {
    let mut reader = ImageReader::with_format(Cursor::new(bytes), ImageFormat::Png);
    reader.limits(decode_limits());
    reader
        .decode()
        .map_err(|error| ThumbnailError::Failed(error.to_string()))
}

/// Size that fits `width`×`height` inside a `max`×`max` box, keeping the aspect ratio and never
/// enlarging.
fn fit_within(width: u32, height: u32, max: u32) -> (u32, u32) {
    let longest = width.max(height);
    if longest <= max || longest == 0 {
        return (width, height);
    }
    let scale = |edge: u32| -> u32 {
        let scaled =
            (u64::from(edge) * u64::from(max) + u64::from(longest) / 2) / u64::from(longest);
        u32::try_from(scaled).unwrap_or(max).clamp(1, max)
    };
    (scale(width), scale(height))
}

fn shrink_to(image: DynamicImage, max: u32) -> RgbaImage {
    let (width, height) = fit_within(image.width(), image.height(), max);
    if (width, height) == (image.width(), image.height()) {
        image.into_rgba8()
    } else {
        image
            .resize_exact(width, height, FilterType::Triangle)
            .into_rgba8()
    }
}

// ---------------------------------------------------------------------------------------------
// Cache reads and failure markers
// ---------------------------------------------------------------------------------------------

fn read_valid_cache_file(file: &Path, source: &SourceInfo) -> Option<DynamicImage> {
    let bytes = read_small_file(file)?;
    let text = png_text_chunks(&bytes)?;
    if !source.matches(&text) {
        return None;
    }
    decode_png_bytes(&bytes).ok()
}

fn read_cached_for(
    cache_root: &Path,
    source: &SourceInfo,
    size: ThumbnailSize,
) -> Option<RgbaImage> {
    size.this_and_larger().find_map(|bucket| {
        let file = cache_path_in(cache_root, &source.uri, bucket);
        read_valid_cache_file(&file, source).map(|image| shrink_to(image, size.pixels()))
    })
}

/// Valid cached thumbnail of `path` for `size` under `cache_root`, falling back to larger
/// buckets (downscaled to `size`).
pub fn read_cached_in(cache_root: &Path, path: &Path, size: ThumbnailSize) -> Option<RgbaImage> {
    let source = SourceInfo::of(path).ok()?;
    read_cached_for(cache_root, &source, size)
}

/// Valid cached thumbnail of `path` for `size`, falling back to larger buckets.
pub fn read_cached(path: &Path, size: ThumbnailSize) -> Option<RgbaImage> {
    read_cached_in(&xdg::cache_home()?, path, size)
}

fn is_failed_for(cache_root: &Path, source: &SourceInfo) -> bool {
    read_small_file(&failed_path_in(cache_root, &source.uri))
        .and_then(|bytes| png_text_chunks(&bytes))
        .is_some_and(|text| source.matches(&text))
}

/// Whether a still-valid failure marker for `path` exists under `cache_root`.
pub fn is_failed_in(cache_root: &Path, path: &Path) -> bool {
    SourceInfo::of(path).is_ok_and(|source| is_failed_for(cache_root, &source))
}

/// Whether a still-valid failure marker for `path` exists in `fail/superexplorer`.
pub fn is_failed(path: &Path) -> bool {
    xdg::cache_home().is_some_and(|root| is_failed_in(&root, path))
}

fn mark_failed_for(cache_root: &Path, source: &SourceInfo) -> Result<(), ThumbnailError> {
    let marker = RgbaImage::new(1, 1);
    let file = failed_path_in(cache_root, &source.uri);
    write_thumbnail_png(cache_root, &file, &marker, &metadata_chunks(source, None))
}

/// Records a failure marker for `path` under `cache_root`.
///
/// # Errors
///
/// Fails when the source cannot be stat'ed or the marker cannot be written.
pub fn mark_failed_in(cache_root: &Path, path: &Path) -> Result<(), ThumbnailError> {
    mark_failed_for(cache_root, &SourceInfo::of(path)?)
}

/// Records a failure marker for `path` in `fail/superexplorer`.
///
/// # Errors
///
/// Fails without a cache directory, when the source cannot be stat'ed, or on write errors.
pub fn mark_failed(path: &Path) -> Result<(), ThumbnailError> {
    mark_failed_in(&xdg::cache_home().ok_or(ThumbnailError::NoCacheDir)?, path)
}

// ---------------------------------------------------------------------------------------------
// Writing
// ---------------------------------------------------------------------------------------------

fn metadata_chunks(source: &SourceInfo, mime: Option<&str>) -> Vec<(&'static str, String)> {
    let mut chunks = vec![
        ("Thumb::URI", source.uri.clone()),
        ("Thumb::MTime", source.mtime.to_string()),
        ("Thumb::Size", source.size.to_string()),
    ];
    if let Some(mime) = mime.filter(|mime| !mime.is_empty() && mime.is_ascii()) {
        chunks.push(("Thumb::Mimetype", mime.to_owned()));
    }
    chunks.push(("Software", SOFTWARE.to_owned()));
    chunks
}

fn create_private_dirs(cache_root: &Path, dir: &Path) -> io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    // Tighten every directory we own below the cache root (they may pre-exist with 0755).
    let thumbnails = thumbnails_dir(cache_root);
    let mut current = Some(dir);
    while let Some(path) = current {
        if !path.starts_with(&thumbnails) {
            break;
        }
        let permissions = fs::metadata(path)?.permissions();
        if permissions.mode() & 0o077 != 0 {
            fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
        }
        current = path.parent();
    }
    Ok(())
}

static UNIQUE: AtomicU64 = AtomicU64::new(0);

fn unique_suffix() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.subsec_nanos());
    format!(
        "{}.{}.{nanos}",
        std::process::id(),
        UNIQUE.fetch_add(1, Ordering::Relaxed)
    )
}

fn encode_png(
    writer: impl io::Write,
    image: &RgbaImage,
    text: &[(&'static str, String)],
) -> Result<(), ThumbnailError> {
    let png_error = |error: png::EncodingError| ThumbnailError::Failed(error.to_string());
    let mut encoder = png::Encoder::new(writer, image.width(), image.height());
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    for (keyword, value) in text {
        encoder
            .add_text_chunk((*keyword).to_owned(), value.clone())
            .map_err(png_error)?;
    }
    let mut writer = encoder.write_header().map_err(png_error)?;
    writer.write_image_data(image.as_raw()).map_err(png_error)?;
    writer.finish().map_err(png_error)
}

/// Writes `image` to `file` atomically (sibling temp file + rename) with mode 0600.
fn write_thumbnail_png(
    cache_root: &Path,
    file: &Path,
    image: &RgbaImage,
    text: &[(&'static str, String)],
) -> Result<(), ThumbnailError> {
    let dir = file
        .parent()
        .ok_or_else(|| ThumbnailError::Failed("cache path has no parent".to_owned()))?;
    create_private_dirs(cache_root, dir)?;
    let mut temp_name = file.file_name().unwrap_or_default().to_os_string();
    temp_name.push(format!(".{}.tmp", unique_suffix()));
    let temp = dir.join(temp_name);
    let result = (|| {
        let handle = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)?;
        let mut buffered = BufWriter::new(handle);
        encode_png(&mut buffered, image, text)?;
        buffered
            .into_inner()
            .map_err(io::IntoInnerError::into_error)?
            .sync_all()?;
        fs::rename(&temp, file)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

/// Stores `image` as the `size` thumbnail of `path` under `cache_root`.
///
/// # Errors
///
/// Fails when the source cannot be stat'ed or the PNG cannot be written.
pub fn store_in(
    cache_root: &Path,
    path: &Path,
    size: ThumbnailSize,
    image: &RgbaImage,
    mime: Option<&str>,
) -> Result<(), ThumbnailError> {
    store_for(cache_root, &SourceInfo::of(path)?, size, image, mime)
}

fn store_for(
    cache_root: &Path,
    source: &SourceInfo,
    size: ThumbnailSize,
    image: &RgbaImage,
    mime: Option<&str>,
) -> Result<(), ThumbnailError> {
    let file = cache_path_in(cache_root, &source.uri, size);
    write_thumbnail_png(cache_root, &file, image, &metadata_chunks(source, mime))
}

/// Stores `image` as the `size` thumbnail of `path` in `$XDG_CACHE_HOME/thumbnails`.
///
/// # Errors
///
/// Fails without a cache directory, when the source cannot be stat'ed, or on write errors.
pub fn store(
    path: &Path,
    size: ThumbnailSize,
    image: &RgbaImage,
    mime: Option<&str>,
) -> Result<(), ThumbnailError> {
    let root = xdg::cache_home().ok_or(ThumbnailError::NoCacheDir)?;
    store_in(&root, path, size, image, mime)
}

// ---------------------------------------------------------------------------------------------
// Generation through the image crate
// ---------------------------------------------------------------------------------------------

/// MIME types decoded in-process by the `image` crate.
pub fn image_crate_supports(mime: &str) -> bool {
    let mime = mime.trim().to_ascii_lowercase();
    matches!(
        mime.as_str(),
        "image/png"
            | "image/apng"
            | "image/jpeg"
            | "image/jpg"
            | "image/pjpeg"
            | "image/gif"
            | "image/bmp"
            | "image/x-bmp"
            | "image/x-ms-bmp"
            | "image/webp"
            | "image/tiff"
            | "image/x-icon"
            | "image/vnd.microsoft.icon"
            | "image/x-tga"
            | "image/x-targa"
            | "image/x-portable-anymap"
            | "image/x-portable-bitmap"
            | "image/x-portable-graymap"
            | "image/x-portable-pixmap"
            | "image/x-qoi"
            | "image/qoi"
            | "image/vnd.radiance"
            | "image/x-exr"
            | "image/x-dds"
            | "image/vnd-ms.dds"
            | "image/x-farbfeld"
    )
}

fn decode_path(path: &Path) -> Result<DynamicImage, ThumbnailError> {
    let mut reader = ImageReader::open(path)?.with_guessed_format()?;
    if reader.format().is_none() {
        return Err(ThumbnailError::Unsupported);
    }
    reader.limits(decode_limits());
    reader.decode().map_err(|error| match error {
        image::ImageError::Unsupported(_) => ThumbnailError::Unsupported,
        // Truncated or malformed data surfaces as an I/O error from inside the decoder.
        image::ImageError::IoError(error)
            if matches!(
                error.kind(),
                io::ErrorKind::UnexpectedEof | io::ErrorKind::InvalidData
            ) =>
        {
            ThumbnailError::Failed(error.to_string())
        }
        image::ImageError::IoError(error) => ThumbnailError::Io(error),
        other => ThumbnailError::Failed(other.to_string()),
    })
}

/// Decodes `path` with the `image` crate (allocations capped at [`MAX_DECODE_ALLOC`]) and
/// shrinks it to fit `size`, keeping the aspect ratio and never enlarging.
///
/// # Errors
///
/// `Unsupported` for unknown formats, `Failed` for corrupt or over-limit images, `Io` otherwise.
pub fn generate_with_image_crate(
    path: &Path,
    size: ThumbnailSize,
) -> Result<RgbaImage, ThumbnailError> {
    Ok(shrink_to(decode_path(path)?, size.pixels()))
}

// ---------------------------------------------------------------------------------------------
// External thumbnailers
// ---------------------------------------------------------------------------------------------

/// A parsed `*.thumbnailer` file.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Thumbnailer {
    /// File name without `.thumbnailer`; an earlier data dir shadows later ones with this id.
    pub id: String,
    /// Location of the `.thumbnailer` file.
    pub source: PathBuf,
    pub try_exec: Option<String>,
    pub exec: String,
    pub mime_types: Vec<String>,
}

impl Thumbnailer {
    /// Whether this thumbnailer declares `mime` (case-insensitive; `type/*` wildcards allowed).
    pub fn handles(&self, mime: &str) -> bool {
        let mime = mime.trim();
        self.mime_types.iter().any(|declared| {
            declared.eq_ignore_ascii_case(mime)
                || declared.strip_suffix("/*").is_some_and(|major| {
                    mime.split_once('/')
                        .is_some_and(|(candidate, _)| candidate.eq_ignore_ascii_case(major))
                })
        })
    }
}

/// Parses the `[Thumbnailer Entry]` group of a `.thumbnailer` key file.
pub fn parse_thumbnailer(contents: &str, source: &Path) -> Option<Thumbnailer> {
    let mut in_entry = false;
    let mut try_exec = None;
    let mut exec = None;
    let mut mime_types = Vec::new();
    for line in contents.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            in_entry = line == "[Thumbnailer Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "TryExec" if !value.is_empty() => try_exec = Some(value.to_owned()),
            "Exec" if !value.is_empty() => exec = Some(value.to_owned()),
            "MimeType" => {
                mime_types = value
                    .split(';')
                    .map(str::trim)
                    .filter(|mime| !mime.is_empty())
                    .map(str::to_owned)
                    .collect();
            }
            _ => {}
        }
    }
    let id = source
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    Some(Thumbnailer {
        id,
        source: source.to_path_buf(),
        try_exec,
        exec: exec?,
        mime_types,
    })
}

fn is_executable(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|metadata| metadata.is_file() && metadata.mode() & 0o111 != 0)
}

/// Resolves `program` like `execvp` would: paths with a `/` as-is, bare names through `PATH`.
fn find_program(program: &OsStr, search_path: Option<&OsStr>) -> Option<PathBuf> {
    let candidate = Path::new(program);
    if program.as_bytes().contains(&b'/') {
        return is_executable(candidate).then(|| candidate.to_path_buf());
    }
    std::env::split_paths(search_path?)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(program))
        .find(|path| is_executable(path))
}

fn thumbnailer_available(thumbnailer: &Thumbnailer, search_path: Option<&OsStr>) -> bool {
    if let Some(try_exec) = &thumbnailer.try_exec
        && find_program(OsStr::new(try_exec), search_path).is_none()
    {
        return false;
    }
    split_exec(&thumbnailer.exec)
        .and_then(|words| words.into_iter().next())
        .is_some_and(|program| find_program(OsStr::from_bytes(&program), search_path).is_some())
}

fn thumbnailer_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension() == Some(OsStr::new("thumbnailer")))
        .collect();
    files.sort();
    files
}

/// First usable thumbnailer for `mime` across `data_dirs` (earlier dirs win, and a thumbnailer
/// file shadows same-named files in later dirs).
pub fn find_thumbnailer_in(
    data_dirs: &[PathBuf],
    search_path: Option<&OsStr>,
    mime: &str,
) -> Option<Thumbnailer> {
    let mut seen = HashSet::new();
    for dir in data_dirs {
        for file in thumbnailer_files(&dir.join("thumbnailers")) {
            let Some(stem) = file.file_stem().map(OsStr::to_os_string) else {
                continue;
            };
            if !seen.insert(stem) {
                continue;
            }
            let Some(thumbnailer) = fs::read_to_string(&file)
                .ok()
                .and_then(|contents| parse_thumbnailer(&contents, &file))
            else {
                continue;
            };
            if thumbnailer.handles(mime) && thumbnailer_available(&thumbnailer, search_path) {
                return Some(thumbnailer);
            }
        }
    }
    None
}

/// First usable system thumbnailer for `mime` from the XDG data directories and `$PATH`.
pub fn find_thumbnailer(mime: &str) -> Option<Thumbnailer> {
    let search_path = std::env::var_os("PATH");
    find_thumbnailer_in(&xdg::all_data_dirs(), search_path.as_deref(), mime)
}

/// Splits an `Exec` line into words with shell-like quoting, without invoking a shell.
///
/// Whitespace separates words; `'…'` is literal; inside `"…"` a backslash escapes `"`, `\`,
/// `$` and `` ` ``; elsewhere a backslash escapes the next byte. Returns `None` on an
/// unterminated quote or trailing backslash.
pub fn split_exec(line: &str) -> Option<Vec<Vec<u8>>> {
    let bytes = line.as_bytes();
    let mut words = Vec::new();
    let mut current = Vec::new();
    let mut in_word = false;
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        index += 1;
        match byte {
            b' ' | b'\t' | b'\n' | b'\r' => {
                if in_word {
                    words.push(std::mem::take(&mut current));
                    in_word = false;
                }
            }
            b'\'' => {
                in_word = true;
                let close = bytes[index..].iter().position(|&byte| byte == b'\'')?;
                current.extend_from_slice(&bytes[index..index + close]);
                index += close + 1;
            }
            b'"' => {
                in_word = true;
                loop {
                    let &next = bytes.get(index)?;
                    index += 1;
                    match next {
                        b'"' => break,
                        b'\\' if matches!(bytes.get(index), Some(b'"' | b'\\' | b'$' | b'`')) => {
                            current.push(bytes[index]);
                            index += 1;
                        }
                        other => current.push(other),
                    }
                }
            }
            b'\\' => {
                in_word = true;
                current.push(*bytes.get(index)?);
                index += 1;
            }
            other => {
                in_word = true;
                current.push(other);
            }
        }
    }
    if in_word {
        words.push(current);
    }
    Some(words)
}

/// Values substituted into a thumbnailer's `Exec` field codes.
#[derive(Clone, Debug)]
pub struct ExecArgs<'a> {
    /// `%s`: requested edge length in pixels.
    pub size: u32,
    /// `%u`: source URI.
    pub uri: &'a str,
    /// `%i`: source path.
    pub input: &'a Path,
    /// `%o`: output PNG path.
    pub output: &'a Path,
}

/// Splits `exec` into argv and expands `%s %u %i %o %%` inside each word (substituted values
/// are never re-split). Unknown field codes are dropped.
pub fn expand_exec(exec: &str, values: &ExecArgs<'_>) -> Option<Vec<OsString>> {
    let size = values.size.to_string();
    let words = split_exec(exec)?;
    let argv: Vec<OsString> = words
        .into_iter()
        .map(|word| {
            let mut out = Vec::with_capacity(word.len());
            let mut iter = word.into_iter();
            while let Some(byte) = iter.next() {
                if byte != b'%' {
                    out.push(byte);
                    continue;
                }
                match iter.next() {
                    Some(b's') => out.extend_from_slice(size.as_bytes()),
                    Some(b'u') => out.extend_from_slice(values.uri.as_bytes()),
                    Some(b'i') => out.extend_from_slice(values.input.as_os_str().as_bytes()),
                    Some(b'o') => out.extend_from_slice(values.output.as_os_str().as_bytes()),
                    Some(b'%') => out.push(b'%'),
                    _ => {}
                }
            }
            OsString::from_vec(out)
        })
        .collect();
    (!argv.is_empty() && !argv[0].is_empty()).then_some(argv)
}

/// Private scratch directory for one thumbnailer run; removed on drop.
struct ScratchDir(PathBuf);

impl ScratchDir {
    fn create() -> io::Result<Self> {
        let path = std::env::temp_dir().join(format!("superexplorer-thumb-{}", unique_suffix()));
        DirBuilder::new().mode(0o700).create(&path)?;
        Ok(Self(path))
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run_thumbnailer_with(
    thumbnailer: &Thumbnailer,
    path: &Path,
    size: ThumbnailSize,
    timeout: Duration,
    search_path: Option<&OsStr>,
) -> Result<RgbaImage, ThumbnailError> {
    let absolute = std::path::absolute(path)?;
    let uri = file_uri(&absolute);
    let scratch = ScratchDir::create()?;
    let output = scratch.0.join("thumbnail.png");
    let argv = expand_exec(
        &thumbnailer.exec,
        &ExecArgs {
            size: size.pixels(),
            uri: &uri,
            input: &absolute,
            output: &output,
        },
    )
    .ok_or_else(|| ThumbnailError::Failed(format!("invalid Exec in {}", thumbnailer.id)))?;
    let program = find_program(&argv[0], search_path).unwrap_or_else(|| PathBuf::from(&argv[0]));
    let mut child = Command::new(program)
        .args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        let now = Instant::now();
        if now >= deadline {
            // Only the child we spawned is killed; reap it so no zombie is left behind.
            let _ = child.kill();
            let _ = child.wait();
            return Err(ThumbnailError::Timeout);
        }
        std::thread::sleep(POLL_INTERVAL.min(deadline - now));
    };
    if !status.success() {
        return Err(ThumbnailError::Failed(format!(
            "{} exited with {status}",
            thumbnailer.id
        )));
    }
    let mut reader = ImageReader::open(&output)
        .map_err(|error| {
            ThumbnailError::Failed(format!("{} produced no output: {error}", thumbnailer.id))
        })?
        .with_guessed_format()?;
    reader.limits(decode_limits());
    let image = reader
        .decode()
        .map_err(|error| ThumbnailError::Failed(error.to_string()))?;
    Ok(shrink_to(image, size.pixels()))
}

/// Runs `thumbnailer` for `path`, killing it after `timeout`, and returns its output shrunk to
/// fit `size`.
///
/// # Errors
///
/// `Timeout` when the deadline passes, `Failed` on a bad exit status or unreadable output.
pub fn run_thumbnailer(
    thumbnailer: &Thumbnailer,
    path: &Path,
    size: ThumbnailSize,
    timeout: Duration,
) -> Result<RgbaImage, ThumbnailError> {
    let search_path = std::env::var_os("PATH");
    run_thumbnailer_with(thumbnailer, path, size, timeout, search_path.as_deref())
}

// ---------------------------------------------------------------------------------------------
// High-level entry point
// ---------------------------------------------------------------------------------------------

fn generate(
    context: &ThumbnailContext,
    path: &Path,
    mime: &str,
    size: ThumbnailSize,
    timeout: Duration,
) -> Result<RgbaImage, ThumbnailError> {
    let mut last_error = ThumbnailError::Unsupported;
    if image_crate_supports(mime) {
        match generate_with_image_crate(path, size) {
            Ok(image) => return Ok(image),
            Err(error @ ThumbnailError::Io(_)) => return Err(error),
            Err(error) => last_error = error,
        }
    }
    if let Some(thumbnailer) =
        find_thumbnailer_in(&context.data_dirs, context.search_path.as_deref(), mime)
    {
        return run_thumbnailer_with(
            &thumbnailer,
            path,
            size,
            timeout,
            context.search_path.as_deref(),
        );
    }
    Err(last_error)
}

/// [`load_or_generate`] with an explicit environment.
///
/// # Errors
///
/// See [`load_or_generate`].
pub fn load_or_generate_with(
    context: &ThumbnailContext,
    path: &Path,
    mime: &str,
    requested_px: u32,
    timeout: Duration,
) -> Result<(RgbaImage, Origin), ThumbnailError> {
    let size = ThumbnailSize::for_pixels(requested_px);
    let Some(cache_root) = context.cache_root.as_deref() else {
        return generate(context, path, mime, size, timeout)
            .map(|image| (image, Origin::Generated));
    };
    if is_in_thumbnail_cache_in(cache_root, path) {
        // Never thumbnail the thumbnail cache into itself.
        return generate_with_image_crate(path, size).map(|image| (image, Origin::Generated));
    }
    let source = SourceInfo::of(&std::path::absolute(path)?)?;
    if let Some(image) = read_cached_for(cache_root, &source, size) {
        return Ok((image, Origin::DiskCache));
    }
    if is_failed_for(cache_root, &source) {
        return Err(ThumbnailError::Failed(
            "previous thumbnail attempt failed".to_owned(),
        ));
    }
    match generate(context, path, mime, size, timeout) {
        Ok(image) => {
            // A cache write failure (read-only home, full disk) must not hide the thumbnail.
            let _ = store_for(cache_root, &source, size, &image, Some(mime));
            Ok((image, Origin::Generated))
        }
        Err(error @ ThumbnailError::Failed(_)) => {
            let _ = mark_failed_for(cache_root, &source);
            Err(error)
        }
        // Unsupported types are not recorded (it would add a marker for every plain file), and
        // timeouts may be transient load, so neither writes a failure marker.
        Err(error) => Err(error),
    }
}

/// Cached-or-new thumbnail of `path` (type `mime`) for a `requested_px` box.
///
/// Order: valid cache entry (this bucket or larger) → recorded failure → `image` crate for the
/// raster types it supports → the first matching system thumbnailer. New thumbnails are stored
/// in the shared cache; generator failures are recorded under `fail/superexplorer`. Files inside
/// the thumbnail cache are decoded directly and never cached.
///
/// # Errors
///
/// `Unsupported` when nothing handles `mime`, `Failed` for generator or recorded failures,
/// `Timeout` when an external thumbnailer was killed, `Io` when the source cannot be read.
pub fn load_or_generate(
    path: &Path,
    mime: &str,
    requested_px: u32,
    timeout: Duration,
) -> Result<(RgbaImage, Origin), ThumbnailError> {
    load_or_generate_with(
        &ThumbnailContext::from_env(),
        path,
        mime,
        requested_px,
        timeout,
    )
}

// ---------------------------------------------------------------------------------------------
// Pixel conversion and cache maintenance
// ---------------------------------------------------------------------------------------------

fn premultiply(channel: u8, alpha: u8) -> u8 {
    let value = (u16::from(channel) * u16::from(alpha) + 127) / 255;
    u8::try_from(value).unwrap_or(u8::MAX)
}

/// Converts straight-alpha RGBA to premultiplied RGBA8 with `stride = width * 4`.
pub fn to_premultiplied_rgba(image: RgbaImage) -> ThumbnailPixels {
    let (width, height) = image.dimensions();
    let mut bytes = image.into_raw();
    for pixel in bytes.as_chunks_mut::<4>().0 {
        let alpha = pixel[3];
        if alpha != u8::MAX {
            pixel[0] = premultiply(pixel[0], alpha);
            pixel[1] = premultiply(pixel[1], alpha);
            pixel[2] = premultiply(pixel[2], alpha);
        }
    }
    ThumbnailPixels {
        width,
        height,
        stride: width.saturating_mul(4),
        bytes,
    }
}

fn remove_dir_if_present(dir: &Path) -> io::Result<()> {
    match fs::remove_dir_all(dir) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Deletes `fail/superexplorer` and the shared-cache thumbnails this application wrote
/// (`Software=SuperExplorer`); with `only_ours == false` every `*.png` file directly in the size
/// bucket directories under `cache_root`, including other applications' thumbnails.
///
/// # Errors
///
/// Returns the first filesystem error other than a missing directory.
pub fn clear_cache_in(cache_root: &Path, only_ours: bool) -> io::Result<()> {
    let thumbnails = thumbnails_dir(cache_root);
    remove_dir_if_present(&thumbnails.join("fail").join(FAIL_APP))?;
    for bucket in ThumbnailSize::ALL {
        let entries = match fs::read_dir(thumbnails.join(bucket.dir_name())) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            let ours = || {
                read_small_file(&path)
                    .and_then(|bytes| png_text_chunks(&bytes))
                    .is_some_and(|text| text.get("Software").map(String::as_str) == Some(SOFTWARE))
            };
            if entry.file_type()?.is_file()
                && path.extension() == Some(OsStr::new("png"))
                && (!only_ours || ours())
            {
                match fs::remove_file(&path) {
                    Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                    _ => {}
                }
            }
        }
    }
    Ok(())
}

/// [`clear_cache_in`] for `$XDG_CACHE_HOME`.
///
/// # Errors
///
/// Fails without a cache directory or on filesystem errors.
pub fn clear_cache(only_ours: bool) -> io::Result<()> {
    let root = xdg::cache_home()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no XDG cache directory"))?;
    clear_cache_in(&root, only_ours)
}

// ---------------------------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::time::SystemTime;

    fn write_png(path: &Path, width: u32, height: u32) {
        let image = RgbaImage::from_fn(width, height, |x, y| {
            image::Rgba([x.to_le_bytes()[0], y.to_le_bytes()[0], 128, 255])
        });
        image.save_with_format(path, ImageFormat::Png).unwrap();
    }

    fn set_mtime(path: &Path, seconds: u64) {
        let file = File::options().write(true).open(path).unwrap();
        file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds))
            .unwrap();
    }

    #[test]
    fn thumbnail_size_buckets() {
        assert_eq!(ThumbnailSize::for_pixels(0), ThumbnailSize::Normal);
        assert_eq!(ThumbnailSize::for_pixels(128), ThumbnailSize::Normal);
        assert_eq!(ThumbnailSize::for_pixels(129), ThumbnailSize::Large);
        assert_eq!(ThumbnailSize::for_pixels(512), ThumbnailSize::XLarge);
        assert_eq!(ThumbnailSize::for_pixels(4096), ThumbnailSize::XXLarge);
        assert_eq!(ThumbnailSize::XLarge.dir_name(), "x-large");
        assert_eq!(ThumbnailSize::XXLarge.dir_name(), "xx-large");
        let larger: Vec<_> = ThumbnailSize::Large.this_and_larger().collect();
        assert_eq!(
            larger,
            [
                ThumbnailSize::Large,
                ThumbnailSize::XLarge,
                ThumbnailSize::XXLarge
            ]
        );
    }

    #[test]
    fn thumbnail_file_uri_encoding() {
        assert_eq!(
            file_uri(Path::new("/home/a b/c.png")),
            "file:///home/a%20b/c.png"
        );
        assert_eq!(
            file_uri(Path::new("/tmp/照片.jpg")),
            "file:///tmp/%E7%85%A7%E7%89%87.jpg"
        );
        assert_eq!(file_uri(Path::new("/x/#1%.png")), "file:///x/%231%25.png");
        assert_eq!(
            file_uri(Path::new("/x/a-b_c.d~e(1)+f,g=h:i@j!k$l&m'n*")),
            "file:///x/a-b_c.d~e(1)+f,g=h:i@j!k$l&m'n*"
        );
        assert_eq!(file_uri(Path::new("/x/?;[]")), "file:///x/%3F%3B%5B%5D");
        let raw = OsStr::from_bytes(b"/x/\xff\x01");
        assert_eq!(file_uri(Path::new(raw)), "file:///x/%FF%01");
    }

    #[test]
    fn thumbnail_md5_matches_spec_example() {
        assert_eq!(
            uri_hash("file:///home/jens/photos/me.png"),
            "c6ee772d9e49320e97ec29a7eb5b1697"
        );
        let path = cache_path_in(
            Path::new("/c"),
            "file:///home/jens/photos/me.png",
            ThumbnailSize::Large,
        );
        assert_eq!(
            path,
            Path::new("/c/thumbnails/large/c6ee772d9e49320e97ec29a7eb5b1697.png")
        );
    }

    #[test]
    fn thumbnail_store_read_roundtrip_and_mtime_invalidation() {
        let temp = tempfile::tempdir().unwrap();
        let cache = temp.path().join("cache");
        let source = temp.path().join("photo one.png");
        write_png(&source, 300, 150);
        set_mtime(&source, 1_700_000_000);

        assert!(read_cached_in(&cache, &source, ThumbnailSize::Normal).is_none());
        let image = generate_with_image_crate(&source, ThumbnailSize::Normal).unwrap();
        store_in(
            &cache,
            &source,
            ThumbnailSize::Normal,
            &image,
            Some("image/png"),
        )
        .unwrap();

        let file = cache_path_in(&cache, &file_uri(&source), ThumbnailSize::Normal);
        assert_eq!(fs::metadata(&file).unwrap().mode() & 0o777, 0o600);
        assert_eq!(
            fs::metadata(file.parent().unwrap()).unwrap().mode() & 0o777,
            0o700
        );
        let text = png_text_chunks(&fs::read(&file).unwrap()).unwrap();
        assert_eq!(text["Thumb::URI"], file_uri(&source));
        assert_eq!(text["Thumb::MTime"], "1700000000");
        assert_eq!(text["Thumb::Mimetype"], "image/png");
        assert_eq!(text["Software"], "SuperExplorer");

        let cached = read_cached_in(&cache, &source, ThumbnailSize::Normal).unwrap();
        assert_eq!(cached.dimensions(), (128, 64));
        assert_eq!(cached, image);

        set_mtime(&source, 1_700_000_001);
        assert!(read_cached_in(&cache, &source, ThumbnailSize::Normal).is_none());
    }

    #[test]
    fn thumbnail_size_chunk_mismatch_invalidates() {
        let temp = tempfile::tempdir().unwrap();
        let cache = temp.path().join("cache");
        let source = temp.path().join("a.png");
        write_png(&source, 10, 10);
        store_in(
            &cache,
            &source,
            ThumbnailSize::Normal,
            &RgbaImage::new(10, 10),
            None,
        )
        .unwrap();
        let mtime = fs::metadata(&source).unwrap().modified().unwrap();
        // Same mtime, different length: Thumb::Size no longer matches.
        fs::write(&source, b"different contents").unwrap();
        File::options()
            .write(true)
            .open(&source)
            .unwrap()
            .set_modified(mtime)
            .unwrap();
        assert!(read_cached_in(&cache, &source, ThumbnailSize::Normal).is_none());
    }

    #[test]
    fn thumbnail_larger_bucket_is_downscaled() {
        let temp = tempfile::tempdir().unwrap();
        let cache = temp.path().join("cache");
        let source = temp.path().join("big.png");
        write_png(&source, 1000, 500);
        let large = generate_with_image_crate(&source, ThumbnailSize::Large).unwrap();
        assert_eq!(large.dimensions(), (256, 128));
        store_in(&cache, &source, ThumbnailSize::Large, &large, None).unwrap();

        let normal = read_cached_in(&cache, &source, ThumbnailSize::Normal).unwrap();
        assert_eq!(normal.dimensions(), (128, 64));
        // A smaller bucket never satisfies a larger request.
        assert!(read_cached_in(&cache, &source, ThumbnailSize::XLarge).is_none());
    }

    #[test]
    fn thumbnail_failed_marker() {
        let temp = tempfile::tempdir().unwrap();
        let cache = temp.path().join("cache");
        let source = temp.path().join("broken.png");
        fs::write(&source, b"not a png").unwrap();
        set_mtime(&source, 1_600_000_000);
        assert!(!is_failed_in(&cache, &source));
        mark_failed_in(&cache, &source).unwrap();
        assert!(is_failed_in(&cache, &source));
        let marker = failed_path_in(&cache, &file_uri(&source));
        assert!(marker.ends_with(format!(
            "thumbnails/fail/superexplorer/{}.png",
            uri_hash(&file_uri(&source))
        )));
        let decoded = image::open(&marker).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (1, 1));
        set_mtime(&source, 1_600_000_005);
        assert!(!is_failed_in(&cache, &source));
    }

    #[test]
    fn thumbnail_image_crate_keeps_aspect_and_never_upscales() {
        let temp = tempfile::tempdir().unwrap();
        let tall = temp.path().join("tall.png");
        write_png(&tall, 100, 400);
        let image = generate_with_image_crate(&tall, ThumbnailSize::Normal).unwrap();
        assert_eq!(image.dimensions(), (32, 128));

        let small = temp.path().join("small.png");
        write_png(&small, 40, 20);
        let image = generate_with_image_crate(&small, ThumbnailSize::XXLarge).unwrap();
        assert_eq!(image.dimensions(), (40, 20));

        let text = temp.path().join("plain.png");
        fs::write(&text, b"hello").unwrap();
        assert!(generate_with_image_crate(&text, ThumbnailSize::Normal).is_err());
        assert_eq!(fit_within(1, 5000, 128), (1, 128));
    }

    #[test]
    fn thumbnail_parse_thumbnailer_file() {
        let contents = "# comment\n[Other]\nExec=nope\n[Thumbnailer Entry]\n\
            TryExec=gdk-pixbuf-thumbnailer\n\
            Exec=gdk-pixbuf-thumbnailer -s %s %u %o\n\
            MimeType=image/png;image/jpeg; image/x-foo ;\n";
        let parsed =
            parse_thumbnailer(contents, Path::new("/d/thumbnailers/gdk.thumbnailer")).unwrap();
        assert_eq!(parsed.id, "gdk");
        assert_eq!(parsed.try_exec.as_deref(), Some("gdk-pixbuf-thumbnailer"));
        assert_eq!(parsed.exec, "gdk-pixbuf-thumbnailer -s %s %u %o");
        assert_eq!(
            parsed.mime_types,
            ["image/png", "image/jpeg", "image/x-foo"]
        );
        assert!(parsed.handles("IMAGE/PNG"));
        assert!(!parsed.handles("image/gif"));
        assert!(
            parse_thumbnailer("[Thumbnailer Entry]\nMimeType=a/b;\n", Path::new("x")).is_none()
        );
    }

    #[test]
    fn thumbnail_exec_splitting_and_expansion() {
        let words = split_exec(r#"a "b c" 'd "e"' f\ g "h\"i\\j" '' x"y"z"#).unwrap();
        let words: Vec<&[u8]> = words.iter().map(Vec::as_slice).collect();
        assert_eq!(
            words,
            [
                &b"a"[..],
                b"b c",
                b"d \"e\"",
                b"f g",
                b"h\"i\\j",
                b"",
                b"xyz"
            ]
        );
        assert!(split_exec("\"open").is_none());
        assert!(split_exec("'open").is_none());
        assert!(split_exec("trail\\").is_none());

        let argv = expand_exec(
            "thumb -s %s --uri=%u \"%i\" %o 100%% %z",
            &ExecArgs {
                size: 256,
                uri: "file:///a%20b.png",
                input: Path::new("/a b.png"),
                output: Path::new("/tmp/out.png"),
            },
        )
        .unwrap();
        assert_eq!(
            argv,
            [
                "thumb",
                "-s",
                "256",
                "--uri=file:///a%20b.png",
                "/a b.png",
                "/tmp/out.png",
                "100%",
                ""
            ]
            .map(OsString::from)
        );
    }

    #[test]
    fn thumbnail_premultiply_values() {
        let image = RgbaImage::from_raw(
            3,
            1,
            vec![200, 100, 50, 255, 200, 100, 50, 128, 200, 100, 50, 0],
        )
        .unwrap();
        let pixels = to_premultiplied_rgba(image);
        assert_eq!((pixels.width, pixels.height, pixels.stride), (3, 1, 12));
        assert_eq!(
            pixels.bytes,
            [200, 100, 50, 255, 100, 50, 25, 128, 0, 0, 0, 0]
        );
    }

    fn write_thumbnailer(data_dir: &Path, name: &str, contents: &str) {
        let dir = data_dir.join("thumbnailers");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(format!("{name}.thumbnailer")), contents).unwrap();
    }

    fn system_path() -> Option<OsString> {
        std::env::var_os("PATH").or_else(|| Some(OsString::from("/usr/bin:/bin")))
    }

    #[test]
    fn thumbnail_find_thumbnailer_priority_and_try_exec() {
        let temp = tempfile::tempdir().unwrap();
        let first = temp.path().join("first");
        let second = temp.path().join("second");
        write_thumbnailer(
            &first,
            "missing",
            "[Thumbnailer Entry]\nTryExec=definitely-not-a-real-program-xyz\nExec=x %o\nMimeType=video/x-test;\n",
        );
        write_thumbnailer(
            &first,
            "shadow",
            "[Thumbnailer Entry]\nExec=cp %i %o\nMimeType=text/x-other;\n",
        );
        write_thumbnailer(
            &second,
            "shadow",
            "[Thumbnailer Entry]\nExec=cp %i %o\nMimeType=video/x-test;\n",
        );
        write_thumbnailer(
            &second,
            "zzz",
            "[Thumbnailer Entry]\nTryExec=cp\nExec=cp %i %o\nMimeType=video/x-test;\n",
        );
        let dirs = [first, second];
        let path = system_path();
        let found = find_thumbnailer_in(&dirs, path.as_deref(), "video/x-test").unwrap();
        // `missing` fails TryExec; `shadow` in `second` is hidden by `first/shadow.thumbnailer`.
        assert_eq!(found.id, "zzz");
        let other = find_thumbnailer_in(&dirs, path.as_deref(), "text/x-other").unwrap();
        assert!(other.source.starts_with(&dirs[0]));
        assert!(find_thumbnailer_in(&dirs, path.as_deref(), "application/x-none").is_none());
    }

    #[test]
    fn thumbnail_run_thumbnailer_success_and_timeout() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("in put.png");
        write_png(&source, 600, 300);
        let path = system_path();

        let copy = parse_thumbnailer(
            "[Thumbnailer Entry]\nExec=cp \"%i\" %o\nMimeType=x/y;\n",
            Path::new("copy.thumbnailer"),
        )
        .unwrap();
        let image = run_thumbnailer_with(
            &copy,
            &source,
            ThumbnailSize::Normal,
            Duration::from_secs(10),
            path.as_deref(),
        )
        .unwrap();
        assert_eq!(image.dimensions(), (128, 64));

        let sleepy = parse_thumbnailer(
            "[Thumbnailer Entry]\nExec=sleep 5\nMimeType=x/y;\n",
            Path::new("sleepy.thumbnailer"),
        )
        .unwrap();
        let started = Instant::now();
        let result = run_thumbnailer_with(
            &sleepy,
            &source,
            ThumbnailSize::Normal,
            Duration::from_millis(200),
            path.as_deref(),
        );
        assert!(matches!(result, Err(ThumbnailError::Timeout)));
        assert!(started.elapsed() < Duration::from_secs(3));

        let failing = parse_thumbnailer(
            "[Thumbnailer Entry]\nExec=false %o\nMimeType=x/y;\n",
            Path::new("false.thumbnailer"),
        )
        .unwrap();
        let result = run_thumbnailer_with(
            &failing,
            &source,
            ThumbnailSize::Normal,
            Duration::from_secs(10),
            path.as_deref(),
        );
        assert!(matches!(result, Err(ThumbnailError::Failed(_))));
    }

    #[test]
    fn thumbnail_load_or_generate_flow() {
        let temp = tempfile::tempdir().unwrap();
        let cache = temp.path().join("cache");
        let data = temp.path().join("data");
        write_thumbnailer(
            &data,
            "copy",
            "[Thumbnailer Entry]\nExec=cp %i %o\nMimeType=application/x-pngish;\n",
        );
        let context = ThumbnailContext {
            cache_root: Some(cache.clone()),
            data_dirs: vec![data],
            search_path: system_path(),
        };
        let timeout = Duration::from_secs(10);

        let source = temp.path().join("pic.png");
        write_png(&source, 512, 256);
        let (image, origin) =
            load_or_generate_with(&context, &source, "image/png", 100, timeout).unwrap();
        assert_eq!((image.dimensions(), origin), ((128, 64), Origin::Generated));
        let (image, origin) =
            load_or_generate_with(&context, &source, "image/png", 100, timeout).unwrap();
        assert_eq!((image.dimensions(), origin), ((128, 64), Origin::DiskCache));

        // External thumbnailer path.
        let other = temp.path().join("doc.bin");
        write_png(&other, 300, 300);
        let (image, origin) =
            load_or_generate_with(&context, &other, "application/x-pngish", 256, timeout).unwrap();
        assert_eq!(
            (image.dimensions(), origin),
            ((256, 256), Origin::Generated)
        );

        // Unsupported: no marker written.
        let text = temp.path().join("notes.txt");
        fs::write(&text, b"hi").unwrap();
        assert!(matches!(
            load_or_generate_with(&context, &text, "text/plain", 128, timeout),
            Err(ThumbnailError::Unsupported)
        ));
        assert!(!is_failed_in(&cache, &text));

        // Corrupt image: failure recorded, second call short-circuits.
        let broken = temp.path().join("broken.png");
        fs::write(&broken, b"\x89PNG\r\n\x1a\ngarbage").unwrap();
        assert!(matches!(
            load_or_generate_with(&context, &broken, "image/png", 128, timeout),
            Err(ThumbnailError::Failed(_))
        ));
        assert!(is_failed_in(&cache, &broken));
        assert!(matches!(
            load_or_generate_with(&context, &broken, "image/png", 128, timeout),
            Err(ThumbnailError::Failed(_))
        ));

        // Files inside the cache are decoded but never cached.
        let cached_file = cache_path_in(&cache, &file_uri(&source), ThumbnailSize::Normal);
        let (_, origin) =
            load_or_generate_with(&context, &cached_file, "image/png", 128, timeout).unwrap();
        assert_eq!(origin, Origin::Generated);
        let inner = cache_path_in(&cache, &file_uri(&cached_file), ThumbnailSize::Normal);
        assert!(!inner.exists());
    }

    #[test]
    fn thumbnail_clear_cache() {
        let temp = tempfile::tempdir().unwrap();
        let cache = temp.path().join("cache");
        let source = temp.path().join("a.png");
        write_png(&source, 10, 10);
        store_in(
            &cache,
            &source,
            ThumbnailSize::Large,
            &RgbaImage::new(4, 4),
            None,
        )
        .unwrap();
        mark_failed_in(&cache, &source).unwrap();
        let keep = cache.join("thumbnails/large/keep.txt");
        fs::write(&keep, b"x").unwrap();
        let other_app = cache.join("thumbnails/fail/gnome-thumbnail-factory");
        fs::create_dir_all(&other_app).unwrap();

        // A thumbnail written by another application (no Software=SuperExplorer).
        let foreign = cache.join("thumbnails/large/foreign.png");
        write_png(&foreign, 4, 4);

        clear_cache_in(&cache, true).unwrap();
        assert!(!cache.join("thumbnails/fail/superexplorer").exists());
        assert!(read_cached_in(&cache, &source, ThumbnailSize::Large).is_none());
        assert!(foreign.exists(), "other applications' thumbnails survive");

        clear_cache_in(&cache, false).unwrap();
        assert!(!foreign.exists());
        assert!(keep.exists());
        assert!(other_app.exists());
        assert!(cache.join("thumbnails/large").is_dir());
        clear_cache_in(&temp.path().join("missing"), false).unwrap();
    }
}
