//! Icon rasterization (PNG through `image`, SVG through `resvg`) into the premultiplied RGBA8
//! square bitmaps carried by `explorer_model::ShellIconPayload`.

use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use explorer_model::{
    ShellIconFallbackReason, ShellIconKey, ShellIconPayload, ShellIconPayloadError,
};
use image::imageops::FilterType;
use resvg::{tiny_skia, usvg};

/// Icon sources larger than this are treated as corrupt rather than decoded.
const MAX_ICON_FILE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_ICON_SIZE: u32 = 1024;
const CACHE_ENTRIES: usize = 1024;

/// Square premultiplied RGBA8 bitmap with a tight stride.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IconBitmap {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl IconBitmap {
    pub fn stride(&self) -> u32 {
        self.width * 4
    }

    /// Wraps the pixels in a validated Shell icon payload.
    ///
    /// # Errors
    ///
    /// Propagates [`ShellIconPayloadError`] for dimensions that do not fit the payload.
    pub fn into_payload(
        self,
        key: ShellIconKey,
        fallback_reason: Option<ShellIconFallbackReason>,
    ) -> Result<ShellIconPayload, ShellIconPayloadError> {
        let width = u16::try_from(self.width).map_err(|_| ShellIconPayloadError::ZeroDimension)?;
        let height =
            u16::try_from(self.height).map_err(|_| ShellIconPayloadError::ZeroDimension)?;
        let stride = self.stride();
        ShellIconPayload::new(key, width, height, stride, self.rgba, fallback_reason)
    }
}

#[derive(Debug)]
pub enum RasterError {
    Io(std::io::Error),
    TooLarge,
    InvalidSize,
    Decode(String),
}

impl fmt::Display for RasterError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(formatter, "icon read failed: {error}"),
            Self::TooLarge => formatter.write_str("icon source exceeds the size limit"),
            Self::InvalidSize => formatter.write_str("requested icon size is invalid"),
            Self::Decode(detail) => write!(formatter, "icon decode failed: {detail}"),
        }
    }
}

impl std::error::Error for RasterError {}

/// Rasterizes an icon file to a `size`×`size` canvas, preserving aspect ratio and centering.
///
/// # Errors
///
/// Returns [`RasterError`] when the file cannot be read or decoded or `size` is out of range.
pub fn rasterize_file(path: &Path, size: u32) -> Result<IconBitmap, RasterError> {
    if size == 0 || size > MAX_ICON_SIZE {
        return Err(RasterError::InvalidSize);
    }
    let length = fs::metadata(path).map_err(RasterError::Io)?.len();
    if length > MAX_ICON_FILE_BYTES {
        return Err(RasterError::TooLarge);
    }
    let data = fs::read(path).map_err(RasterError::Io)?;
    let is_svg = path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            extension.eq_ignore_ascii_case("svg") || extension.eq_ignore_ascii_case("svgz")
        });
    if is_svg {
        rasterize_svg(&data, path.parent(), size)
    } else {
        rasterize_bitmap(&data, size)
    }
}

/// Rasterizes SVG (or gzip-compressed SVGZ) bytes.
///
/// # Errors
///
/// Returns [`RasterError::Decode`] for malformed documents.
pub fn rasterize_svg(
    data: &[u8],
    resources_dir: Option<&Path>,
    size: u32,
) -> Result<IconBitmap, RasterError> {
    if size == 0 || size > MAX_ICON_SIZE {
        return Err(RasterError::InvalidSize);
    }
    let options = usvg::Options {
        resources_dir: resources_dir.map(Path::to_path_buf),
        ..usvg::Options::default()
    };
    let tree = usvg::Tree::from_data(data, &options)
        .map_err(|error| RasterError::Decode(error.to_string()))?;
    let source = tree.size();
    let longest = source.width().max(source.height());
    if longest <= 0.0 {
        return Err(RasterError::Decode("empty SVG canvas".to_owned()));
    }
    #[allow(clippy::cast_precision_loss, reason = "icon sizes are at most 1024")]
    let target = size as f32;
    let scale = target / longest;
    let offset_x = (target - source.width() * scale) / 2.0;
    let offset_y = (target - source.height() * scale) / 2.0;
    let mut pixmap = tiny_skia::Pixmap::new(size, size).ok_or(RasterError::InvalidSize)?;
    let transform =
        tiny_skia::Transform::from_scale(scale, scale).post_translate(offset_x, offset_y);
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    Ok(IconBitmap {
        width: size,
        height: size,
        rgba: pixmap.take(),
    })
}

/// Decodes a raster image and fits it into a square canvas.
///
/// # Errors
///
/// Returns [`RasterError::Decode`] when `image` cannot decode the bytes.
pub fn rasterize_bitmap(data: &[u8], size: u32) -> Result<IconBitmap, RasterError> {
    if size == 0 || size > MAX_ICON_SIZE {
        return Err(RasterError::InvalidSize);
    }
    let mut reader = image::ImageReader::new(std::io::Cursor::new(data))
        .with_guessed_format()
        .map_err(|error| RasterError::Decode(error.to_string()))?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    let decoded = reader
        .decode()
        .map_err(|error| RasterError::Decode(error.to_string()))?
        .into_rgba8();
    Ok(fit_square(&decoded, size))
}

/// Scales straight-alpha RGBA into a centered `size`×`size` premultiplied canvas.
pub fn fit_square(source: &image::RgbaImage, size: u32) -> IconBitmap {
    let (width, height) = source.dimensions();
    let longest = width.max(height).max(1);
    let fitted_width = (u64::from(width) * u64::from(size) / u64::from(longest)).max(1);
    let fitted_height = (u64::from(height) * u64::from(size) / u64::from(longest)).max(1);
    let fitted_width = u32::try_from(fitted_width).unwrap_or(size);
    let fitted_height = u32::try_from(fitted_height).unwrap_or(size);
    let scaled = if (fitted_width, fitted_height) == (width, height) {
        source.clone()
    } else {
        // Resample in premultiplied space so transparent edges do not bleed dark fringes.
        let mut premultiplied = source.clone();
        premultiply_in_place(&mut premultiplied);
        let mut resized = image::imageops::resize(
            &premultiplied,
            fitted_width,
            fitted_height,
            FilterType::Lanczos3,
        );
        clamp_premultiplied(&mut resized);
        let mut canvas = image::RgbaImage::new(size, size);
        image::imageops::overlay(
            &mut canvas,
            &resized,
            i64::from((size - fitted_width) / 2),
            i64::from((size - fitted_height) / 2),
        );
        return IconBitmap {
            width: size,
            height: size,
            rgba: canvas.into_raw(),
        };
    };
    let mut canvas = image::RgbaImage::new(size, size);
    image::imageops::replace(
        &mut canvas,
        &scaled,
        i64::from((size - fitted_width) / 2),
        i64::from((size - fitted_height) / 2),
    );
    premultiply_in_place(&mut canvas);
    IconBitmap {
        width: size,
        height: size,
        rgba: canvas.into_raw(),
    }
}

/// Converts straight alpha to premultiplied alpha.
pub fn premultiply_in_place(image: &mut image::RgbaImage) {
    for pixel in image.pixels_mut() {
        let alpha = u16::from(pixel[3]);
        for channel in &mut pixel.0[..3] {
            *channel = u8::try_from((u16::from(*channel) * alpha + 127) / 255).unwrap_or(u8::MAX);
        }
    }
}

/// Lanczos ringing may push a color channel above alpha; clamp to a valid premultiplied value.
fn clamp_premultiplied(image: &mut image::RgbaImage) {
    for pixel in image.pixels_mut() {
        let alpha = pixel[3];
        for channel in &mut pixel.0[..3] {
            *channel = (*channel).min(alpha);
        }
    }
}

/// Process-wide rasterization cache keyed by source file and size. Many rows share one MIME
/// icon, so the theme file is decoded once per size.
///
/// # Errors
///
/// Returns [`RasterError`] when the source cannot be rasterized.
pub fn rasterize_cached(path: &Path, size: u32) -> Result<Arc<IconBitmap>, RasterError> {
    type Cache = Mutex<HashMap<(PathBuf, u32), Arc<IconBitmap>>>;
    static CACHE: OnceLock<Cache> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let key = (path.to_path_buf(), size);
    if let Some(hit) = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&key)
    {
        return Ok(Arc::clone(hit));
    }
    let bitmap = Arc::new(rasterize_file(path, size)?);
    let mut cache = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if cache.len() >= CACHE_ENTRIES {
        cache.clear();
    }
    cache.insert(key, Arc::clone(&bitmap));
    Ok(bitmap)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SVG: &[u8] =
        br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="8" viewBox="0 0 16 8">
        <rect width="16" height="8" fill="#ff0000" fill-opacity="0.5"/></svg>"##;

    #[test]
    fn svg_is_scaled_to_fit_and_centered_with_premultiplied_alpha() {
        let bitmap = rasterize_svg(SVG, None, 32).unwrap();
        assert_eq!((bitmap.width, bitmap.height), (32, 32));
        assert_eq!(bitmap.rgba.len(), 32 * 32 * 4);
        let pixel = |x: usize, y: usize| &bitmap.rgba[(y * 32 + x) * 4..(y * 32 + x) * 4 + 4];
        assert_eq!(
            pixel(16, 2)[3],
            0,
            "letterbox above the 2:1 artwork stays transparent"
        );
        let center = pixel(16, 16);
        assert!((126..=129).contains(&center[3]), "{center:?}");
        assert!(
            center[0] <= center[3] && center[0] >= center[3] - 1,
            "premultiplied red"
        );
        assert_eq!(center[1], 0);
    }

    #[test]
    fn png_is_decoded_resized_and_premultiplied() {
        let mut source = image::RgbaImage::new(64, 32);
        for pixel in source.pixels_mut() {
            *pixel = image::Rgba([200, 100, 50, 128]);
        }
        let mut encoded = Vec::new();
        source
            .write_to(
                &mut std::io::Cursor::new(&mut encoded),
                image::ImageFormat::Png,
            )
            .unwrap();
        let bitmap = rasterize_bitmap(&encoded, 16).unwrap();
        assert_eq!((bitmap.width, bitmap.height), (16, 16));
        let center = &bitmap.rgba[(8 * 16 + 8) * 4..(8 * 16 + 8) * 4 + 4];
        assert_eq!(center[3], 128);
        assert!((99..=101).contains(&center[0]), "{center:?}");
        assert_eq!(bitmap.rgba[3], 0, "row 0 is letterbox");
    }

    #[test]
    fn same_size_png_is_premultiplied_without_resampling() {
        let source = image::RgbaImage::from_pixel(4, 4, image::Rgba([255, 255, 255, 51]));
        let bitmap = fit_square(&source, 4);
        assert_eq!(&bitmap.rgba[..4], &[51, 51, 51, 51]);
    }

    #[test]
    fn bitmap_converts_to_validated_payload() {
        let bitmap = rasterize_svg(SVG, None, 16).unwrap();
        let key = ShellIconKey {
            item_id: None,
            location: explorer_model::LocationDescriptor::file_system("/tmp/a.txt"),
            size_bucket: 16,
            dpi: 96,
            theme: explorer_model::ShellIconTheme::Light,
            association_generation: 0,
            overlay_generation: 0,
        };
        let payload = bitmap.into_payload(key, None).unwrap();
        assert_eq!(
            (payload.width, payload.height, payload.stride),
            (16, 16, 64)
        );
    }

    #[test]
    fn invalid_inputs_are_rejected() {
        assert!(matches!(
            rasterize_svg(b"not svg", None, 16),
            Err(RasterError::Decode(_))
        ));
        assert!(matches!(
            rasterize_svg(SVG, None, 0),
            Err(RasterError::InvalidSize)
        ));
        assert!(matches!(
            rasterize_bitmap(b"garbage", 16),
            Err(RasterError::Decode(_))
        ));
    }
}
