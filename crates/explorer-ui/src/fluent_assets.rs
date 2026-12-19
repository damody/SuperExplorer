//! Embedded official Microsoft Fluent System Icons (20px regular) used by Explorer chrome.

use std::borrow::Cow;

use gpui::{AssetSource, SharedString};

#[derive(Clone, Copy, Debug, Default)]
pub struct ExplorerAssets;

impl AssetSource for ExplorerAssets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        if path == "lua/logo.gif" {
            return Ok(Some(Cow::Owned(decode_base64(LUA_LOGO_GIF_BASE64))));
        }
        if let Some(name) = path
            .strip_prefix("remote-file/")
            .and_then(|path| path.strip_suffix(".svg"))
        {
            return Ok(remote_file_glyph_svg(name).map(|(data, _)| {
                Cow::Owned(
                    String::from_utf8_lossy(data)
                        .replace("#212121", "currentColor")
                        .replacen("<svg ", "<svg fill=\"currentColor\" ", 1)
                        .into_bytes(),
                )
            }));
        }
        let Some(name) = path
            .strip_prefix("fluent/")
            .and_then(|path| path.strip_suffix(".svg"))
        else {
            return Ok(None);
        };
        Ok(fluent_path(name).map(|data| {
            Cow::Owned(
                format!(
                    r#"<svg width="20" height="20" viewBox="0 0 20 20" fill="none" xmlns="http://www.w3.org/2000/svg"><path d="{data}" fill="currentColor"/></svg>"#
                )
                .into_bytes(),
            )
        }))
    }

    fn list(&self, path: &str) -> gpui::Result<Vec<SharedString>> {
        if path == "remote-file" {
            return Ok(REMOTE_FILE_GLYPH_NAMES
                .into_iter()
                .map(|name| SharedString::from(format!("remote-file/{name}.svg")))
                .collect());
        }
        if path != "fluent" {
            return Ok(Vec::new());
        }
        Ok(crate::icons::ExplorerIcon::ALL
            .into_iter()
            .map(|icon| SharedString::from(icon.asset_path()))
            .collect())
    }
}

const REMOTE_FILE_GLYPH_NAMES: [&str; 24] = [
    "generic",
    "pdf",
    "text",
    "settings",
    "image",
    "archive",
    "audio",
    "video",
    "code",
    "script",
    "executable",
    "android",
    "word",
    "spreadsheet",
    "presentation",
    "notebook",
    "database",
    "mail",
    "font",
    "certificate",
    "disk-image",
    "web",
    "data",
    "markup",
];

fn remote_file_glyph_svg(name: &str) -> Option<(&'static [u8], bool)> {
    let asset = match name {
        "generic" => (
            include_bytes!("../assets/remote-file/fluent-color/generic.svg").as_slice(),
            false,
        ),
        "pdf" => (
            include_bytes!("../assets/remote-file/fluent-color/pdf.svg").as_slice(),
            true,
        ),
        "text" => (
            include_bytes!("../assets/remote-file/fluent-color/text.svg").as_slice(),
            false,
        ),
        "settings" => (
            include_bytes!("../assets/remote-file/fluent-color/settings.svg").as_slice(),
            false,
        ),
        "image" => (
            include_bytes!("../assets/remote-file/fluent-color/image.svg").as_slice(),
            false,
        ),
        "archive" => (
            include_bytes!("../assets/remote-file/fluent-color/archive.svg").as_slice(),
            true,
        ),
        "audio" => (
            include_bytes!("../assets/remote-file/fluent-color/audio.svg").as_slice(),
            false,
        ),
        "video" => (
            include_bytes!("../assets/remote-file/fluent-color/video.svg").as_slice(),
            false,
        ),
        "code" => (
            include_bytes!("../assets/remote-file/fluent-color/code.svg").as_slice(),
            false,
        ),
        "script" => (
            include_bytes!("../assets/remote-file/fluent-color/script.svg").as_slice(),
            true,
        ),
        "executable" => (
            include_bytes!("../assets/remote-file/fluent-color/executable.svg").as_slice(),
            false,
        ),
        "android" => (
            include_bytes!("../assets/remote-file/fluent-color/android.svg").as_slice(),
            false,
        ),
        "word" => (
            include_bytes!("../assets/remote-file/fluent-color/word.svg").as_slice(),
            true,
        ),
        "spreadsheet" => (
            include_bytes!("../assets/remote-file/fluent-color/spreadsheet.svg").as_slice(),
            false,
        ),
        "presentation" => (
            include_bytes!("../assets/remote-file/fluent-color/presentation.svg").as_slice(),
            true,
        ),
        "notebook" => (
            include_bytes!("../assets/remote-file/fluent-color/notebook.svg").as_slice(),
            false,
        ),
        "database" => (
            include_bytes!("../assets/remote-file/fluent-color/database.svg").as_slice(),
            false,
        ),
        "mail" => (
            include_bytes!("../assets/remote-file/fluent-color/mail.svg").as_slice(),
            false,
        ),
        "font" => (
            include_bytes!("../assets/remote-file/fluent-color/font.svg").as_slice(),
            true,
        ),
        "certificate" => (
            include_bytes!("../assets/remote-file/fluent-color/certificate.svg").as_slice(),
            false,
        ),
        "disk-image" => (
            include_bytes!("../assets/remote-file/fluent-color/disk-image.svg").as_slice(),
            true,
        ),
        "web" => (
            include_bytes!("../assets/remote-file/fluent-color/web.svg").as_slice(),
            false,
        ),
        "data" => (
            include_bytes!("../assets/remote-file/fluent-color/data.svg").as_slice(),
            false,
        ),
        "markup" => (
            include_bytes!("../assets/remote-file/fluent-color/markup.svg").as_slice(),
            false,
        ),
        _ => return None,
    };
    Some(asset)
}

// Official Lua logo from https://www.lua.org/images/lua-logo.gif.
// Copyright (c) 1998 Lua.org; graphic design by Alexandre Nakonechnyj.
// Embedded unchanged under the logo permission published at https://www.lua.org/images/.
const LUA_LOGO_GIF_BASE64: &str = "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";

fn decode_base64(input: &str) -> Vec<u8> {
    let mut output = Vec::with_capacity(input.len() * 3 / 4);
    let mut accumulator = 0_u32;
    let mut bits = 0_u8;
    for byte in input.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            _ => continue,
        };
        accumulator = (accumulator << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            output.push((accumulator >> bits) as u8);
            accumulator &= (1_u32 << bits).saturating_sub(1);
        }
    }
    output
}

#[allow(
    clippy::too_many_lines,
    reason = "pinned upstream Fluent SVG path data is kept exhaustive and auditable"
)]
fn fluent_path(name: &str) -> Option<&'static str> {
    Some(match name {
        "undo" => {
            "M5 2.5a.5.5 0 0 0-1 0v4.9c0 .33.27.6.6.6h4.9a.5.5 0 0 0 0-1H5.9l3.48-3.02a4 4 0 0 1 5.25 6.04l-8.17 7.1a.5.5 0 0 0 .65.76l8.17-7.1a5 5 0 0 0-6.56-7.55L5 6.46z"
        }
        "redo" => {
            "M15 2.5a.5.5 0 0 1 1 0v4.9a.6.6 0 0 1-.6.6h-4.9a.5.5 0 0 1 0-1h3.6l-3.48-3.02a4 4 0 1 0-5.24 6.04l8.17 7.1a.5.5 0 1 1-.66.76l-8.17-7.1a5 5 0 1 1 6.56-7.55L15 6.46z"
        }
        "back" => {
            "M9.15898 16.8666C9.36292 17.0528 9.67918 17.0384 9.86536 16.8345C10.0515 16.6305 10.0371 16.3143 9.8332 16.1281L3.66535 10.4974H17.4961C17.7722 10.4974 17.9961 10.2735 17.9961 9.99736C17.9961 9.72122 17.7722 9.49736 17.4961 9.49736H3.66824L9.8332 3.86927C10.0371 3.68309 10.0515 3.36684 9.86536 3.16289C9.67918 2.95895 9.36292 2.94456 9.15898 3.13074L2.24263 9.44478C2.10268 9.57254 2.02285 9.74008 2.00314 9.91323C1.99851 9.94058 1.99609 9.96869 1.99609 9.99736C1.99609 10.0242 1.99821 10.0506 2.00229 10.0763C2.02047 10.2522 2.10058 10.4229 2.24263 10.5526L9.15898 16.8666Z"
        }
        "forward" => {
            "M10.8371 3.13074C10.6332 2.94456 10.3169 2.95895 10.1307 3.16289C9.94456 3.36683 9.95895 3.68309 10.1629 3.86927L16.3307 9.5H2.5C2.22386 9.5 2 9.72386 2 10C2 10.2761 2.22386 10.5 2.5 10.5H16.3279L10.1629 16.1281C9.95895 16.3143 9.94456 16.6305 10.1307 16.8345C10.3169 17.0384 10.6332 17.0528 10.8371 16.8666L17.7535 10.5526C17.8934 10.4248 17.9732 10.2573 17.993 10.0841C17.9976 10.0568 18 10.0287 18 10C18 9.97313 17.9979 9.94675 17.9938 9.92103C17.9756 9.74512 17.8955 9.57446 17.7535 9.44478L10.8371 3.13074Z"
        }
        "up" => {
            "M3.13269 9.16094C2.94651 9.36488 2.96091 9.68113 3.16485 9.86731C3.36879 10.0535 3.68504 10.0391 3.87122 9.83515L9.50195 3.6673L9.50195 17.498C9.50195 17.7742 9.72581 17.998 10.002 17.998C10.2781 17.998 10.502 17.7742 10.502 17.498L10.502 3.67019L16.13 9.83515C16.3162 10.0391 16.6325 10.0535 16.8364 9.86731C17.0404 9.68113 17.0548 9.36488 16.8686 9.16094L10.5545 2.24458C10.4268 2.10464 10.2592 2.02481 10.0861 2.0051C10.0587 2.00046 10.0306 1.99805 10.002 1.99805C9.97508 1.99805 9.9487 2.00017 9.92298 2.00425C9.74708 2.02242 9.57641 2.10253 9.44673 2.24458L3.13269 9.16094Z"
        }
        "refresh" => {
            "M4 10C4 6.68629 6.68629 4 10 4C11.7766 4 13.3732 4.77191 14.4723 6H12.5C12.2239 6 12 6.22386 12 6.5C12 6.77614 12.2239 7 12.5 7H15.5C15.7761 7 16 6.77614 16 6.5V3.5C16 3.22386 15.7761 3 15.5 3C15.2239 3 15 3.22386 15 3.5V5.10109C13.7299 3.80499 11.9591 3 10 3C6.13401 3 3 6.13401 3 10C3 13.866 6.13401 17 10 17C13.866 17 17 13.866 17 10C17 9.8191 16.9931 9.6397 16.9796 9.46207C16.9587 9.18673 16.7185 8.98049 16.4431 9.00144C16.1678 9.02239 15.9615 9.26258 15.9825 9.53793C15.9941 9.69034 16 9.84443 16 10C16 13.3137 13.3137 16 10 16C6.68629 16 4 13.3137 4 10Z"
        }
        "new" => {
            "M6 10C6 9.72386 6.22386 9.5 6.5 9.5H9.5V6.5C9.5 6.22386 9.72386 6 10 6C10.2761 6 10.5 6.22386 10.5 6.5V9.5H13.5C13.7761 9.5 14 9.72386 14 10C14 10.2761 13.7761 10.5 13.5 10.5H10.5V13.5C10.5 13.7761 10.2761 14 10 14C9.72386 14 9.5 13.7761 9.5 13.5V10.5H6.5C6.22386 10.5 6 10.2761 6 10ZM10 18C14.4183 18 18 14.4183 18 10C18 5.58172 14.4183 2 10 2C5.58172 2 2 5.58172 2 10C2 14.4183 5.58172 18 10 18ZM10 17C6.13401 17 3 13.866 3 10C3 6.13401 6.13401 3 10 3C13.866 3 17 6.13401 17 10C17 13.866 13.866 17 10 17Z"
        }
        "add" => {
            "M10 2.5C10.2761 2.5 10.5 2.72386 10.5 3V9.5H17C17.2761 9.5 17.5 9.72386 17.5 10C17.5 10.2761 17.2761 10.5 17 10.5H10.5V17C10.5 17.2761 10.2761 17.5 10 17.5C9.72386 17.5 9.5 17.2761 9.5 17V10.5H3C2.72386 10.5 2.5 10.2761 2.5 10C2.5 9.72386 2.72386 9.5 3 9.5H9.5V3C9.5 2.72386 9.72386 2.5 10 2.5Z"
        }
        "cut" => {
            "M5.91939 2.22774C5.769 1.99615 5.45933 1.93033 5.22774 2.08072C4.99615 2.23112 4.93033 2.54079 5.08072 2.77238L9.40382 9.42936L7.4809 12.3904C7.04398 12.1419 6.53857 12 6 12C4.34315 12 3 13.3431 3 15C3 16.6569 4.34315 18 6 18C7.65685 18 9 16.6569 9 15C9 14.2446 8.72078 13.5543 8.25991 13.0269L10 10.3474L11.7401 13.0269C11.2792 13.5543 11 14.2446 11 15C11 16.6569 12.3431 18 14 18C15.6569 18 17 16.6569 17 15C17 13.3431 15.6569 12 14 12C13.4614 12 12.956 12.1419 12.5191 12.3904L5.91939 2.22774ZM14 17C12.8954 17 12 16.1046 12 15C12 13.8954 12.8954 13 14 13C15.1046 13 16 13.8954 16 15C16 16.1046 15.1046 17 14 17ZM4 15C4 13.8954 4.89543 13 6 13C7.10457 13 8 13.8954 8 15C8 16.1046 7.10457 17 6 17C4.89543 17 4 16.1046 4 15ZM11.1924 8.51133L10.5962 7.59329L14.0806 2.22774C14.231 1.99615 14.5407 1.93033 14.7723 2.08072C15.0039 2.23112 15.0697 2.54079 14.9193 2.77238L11.1924 8.51133Z"
        }
        "copy" => {
            "M7 7H5.5C4.67157 7 4 7.67157 4 8.5V14.5C4 15.3284 4.67157 16 5.5 16H9.5C10.1529 16 10.707 15.5823 10.9131 15H11.9502C11.7186 16.1411 10.7095 17 9.5 17H5.5C4.11929 17 3 15.8807 3 14.5V8.5C3 7.11929 4.11929 6 5.5 6H7V7ZM14.5 3C15.8807 3 17 4.11929 17 5.5V11.5C17 12.8807 15.8807 14 14.5 14H10.5C9.11929 14 8 12.8807 8 11.5V5.5C8 4.11929 9.11929 3 10.5 3H14.5ZM10.5 4C9.67157 4 9 4.67157 9 5.5V11.5C9 12.3284 9.67157 13 10.5 13H14.5C15.3284 13 16 12.3284 16 11.5V5.5C16 4.67157 15.3284 4 14.5 4H10.5Z"
        }
        "paste" => {
            "M4.5 4H6.08535C6.29127 4.5826 6.84689 5 7.5 5H10.5C11.1531 5 11.7087 4.5826 11.9146 4H13.5C13.7761 4 14 4.22386 14 4.5V5.5C14 5.77614 14.2239 6 14.5 6C14.7761 6 15 5.77614 15 5.5V4.5C15 3.67157 14.3284 3 13.5 3H11.9146C11.7087 2.4174 11.1531 2 10.5 2H7.5C6.84689 2 6.29127 2.4174 6.08535 3H4.5C3.67157 3 3 3.67157 3 4.5V16.5C3 17.3284 3.67157 18 4.5 18H7.5C7.77614 18 8 17.7761 8 17.5C8 17.2239 7.77614 17 7.5 17H4.5C4.22386 17 4 16.7761 4 16.5V4.5C4 4.22386 4.22386 4 4.5 4ZM7.5 4C7.22386 4 7 3.77614 7 3.5C7 3.22386 7.22386 3 7.5 3H10.5C10.7761 3 11 3.22386 11 3.5C11 3.77614 10.7761 4 10.5 4H7.5ZM10.5 7C9.67157 7 9 7.67157 9 8.5V16.5C9 17.3284 9.67157 18 10.5 18H15.5C16.3284 18 17 17.3284 17 16.5V8.5C17 7.67157 16.3284 7 15.5 7H10.5ZM10 8.5C10 8.22386 10.2239 8 10.5 8H15.5C15.7761 8 16 8.22386 16 8.5V16.5C16 16.7761 15.7761 17 15.5 17H10.5C10.2239 17 10 16.7761 10 16.5V8.5Z"
        }
        "rename" => {
            "M8.5 2C8.22386 2 8 2.22386 8 2.5C8 2.77614 8.22386 3 8.5 3H9.5V17H8.5C8.22386 17 8 17.2239 8 17.5C8 17.7761 8.22386 18 8.5 18H11.5C11.7761 18 12 17.7761 12 17.5C12 17.2239 11.7761 17 11.5 17H10.5V3H11.5C11.7761 3 12 2.77614 12 2.5C12 2.22386 11.7761 2 11.5 2H8.5ZM4.5 4H8.5V5H4.5C3.67157 5 3 5.67157 3 6.5V13.5C3 14.3284 3.67157 15 4.5 15H8.5V16H4.5C3.11929 16 2 14.8807 2 13.5V6.5C2 5.11929 3.11929 4 4.5 4ZM15.5 15H11.5V16H15.5C16.8807 16 18 14.8807 18 13.5V6.5C18 5.11929 16.8807 4 15.5 4H11.5V5H15.5C16.3284 5 17 5.67157 17 6.5V13.5C17 14.3284 16.3284 15 15.5 15Z"
        }
        "share" => {
            "M9.49994 2.99983C9.77601 2.99983 9.99982 3.22379 9.99994 3.49983C9.99991 3.77595 9.77606 3.99983 9.49994 3.99983H5.99994C4.89544 3.99983 4.00006 4.89537 3.99994 5.99983V13.9998C3.99997 15.1044 4.89539 15.9998 5.99994 15.9998H13.9999C15.1045 15.9998 15.9999 15.1044 15.9999 13.9998V12.4998C16.0001 12.2238 16.2239 11.9998 16.4999 11.9998C16.776 11.9998 16.9998 12.2238 16.9999 12.4998V13.9998C16.9999 15.6567 15.6568 16.9998 13.9999 16.9998H5.99994C4.34311 16.9998 2.99997 15.6567 2.99994 13.9998V5.99983C3.00006 4.34308 4.34316 2.99983 5.99994 2.99983H9.49994ZM13.2968 2.0428C13.477 1.96273 13.6883 1.99586 13.8349 2.12776L18.8349 6.62776C18.9401 6.72253 18.9999 6.85821 18.9999 6.99983C18.9999 7.14148 18.9401 7.2771 18.8349 7.3719L13.8349 11.8719C13.6882 12.0039 13.4771 12.037 13.2968 11.9569C13.1165 11.8765 13 11.6972 12.9999 11.4998V9.33968C11.5991 9.46788 10.3347 10.1192 9.29974 10.9481C8.28548 11.7605 7.52478 12.716 7.10541 13.4324L6.9472 13.7235C6.84349 13.9308 6.61037 14.0394 6.3847 13.9862C6.15928 13.9327 5.99997 13.7315 5.99994 13.4998C5.99997 11.4515 6.38151 9.21555 7.51849 7.47639C8.60923 5.8083 10.3673 4.64297 12.9999 4.51253V2.49983L13.0048 2.42659C13.0296 2.25912 13.1391 2.11304 13.2968 2.0428ZM13.9999 4.99983C13.9999 5.27595 13.7761 5.49983 13.4999 5.49983C10.9124 5.49983 9.32304 6.54517 8.35638 8.02327C7.67093 9.07163 7.28303 10.3628 7.11029 11.7069C7.54271 11.187 8.06927 10.6528 8.67474 10.1678C9.943 9.15206 11.6004 8.31526 13.4999 8.31526C13.776 8.31526 13.9997 8.53928 13.9999 8.81526V10.3758L17.7509 6.99983L13.9999 3.62288V4.99983Z"
        }
        "delete" => {
            "M8.5 4H11.5C11.5 3.17157 10.8284 2.5 10 2.5C9.17157 2.5 8.5 3.17157 8.5 4ZM7.5 4C7.5 2.61929 8.61929 1.5 10 1.5C11.3807 1.5 12.5 2.61929 12.5 4H17.5C17.7761 4 18 4.22386 18 4.5C18 4.77614 17.7761 5 17.5 5H16.4456L15.2521 15.3439C15.0774 16.8576 13.7957 18 12.2719 18H7.72813C6.20431 18 4.92256 16.8576 4.7479 15.3439L3.55437 5H2.5C2.22386 5 2 4.77614 2 4.5C2 4.22386 2.22386 4 2.5 4H7.5ZM5.74131 15.2292C5.85775 16.2384 6.71225 17 7.72813 17H12.2719C13.2878 17 14.1422 16.2384 14.2587 15.2292L15.439 5H4.56101L5.74131 15.2292ZM8.5 7.5C8.77614 7.5 9 7.72386 9 8V14C9 14.2761 8.77614 14.5 8.5 14.5C8.22386 14.5 8 14.2761 8 14V8C8 7.72386 8.22386 7.5 8.5 7.5ZM12 8C12 7.72386 11.7761 7.5 11.5 7.5C11.2239 7.5 11 7.72386 11 8V14C11 14.2761 11.2239 14.5 11.5 14.5C11.7761 14.5 12 14.2761 12 14V8Z"
        }
        "sort" => {
            "M2.35355 7.35418L4.99792 4.70981V16.5C4.99792 16.7761 5.22178 17 5.49792 17C5.77407 17 5.99792 16.7761 5.99792 16.5V4.7053L8.64682 7.3542C8.84209 7.54946 9.15867 7.54946 9.35393 7.3542C9.54919 7.15893 9.54919 6.84235 9.35393 6.64709L5.86386 3.15701L5.85387 3.14675C5.81608 3.10895 5.77374 3.07847 5.72861 3.05531C5.65697 3.01841 5.57828 2.99998 5.49959 3L5.49792 3C5.3441 3 5.20649 3.06947 5.11477 3.17874L1.64645 6.64707C1.45118 6.84233 1.45118 7.15891 1.64645 7.35418C1.84171 7.54944 2.15829 7.54944 2.35355 7.35418ZM17.6468 12.6458L15.0025 15.2902L15.0025 3.5C15.0025 3.22386 14.7786 3 14.5025 3C14.2263 3 14.0025 3.22386 14.0025 3.5L14.0025 15.2947L11.3536 12.6458C11.1583 12.4505 10.8417 12.4505 10.6464 12.6458C10.4512 12.8411 10.4512 13.1577 10.6464 13.3529L14.1365 16.843L14.1465 16.8533C14.1843 16.891 14.2266 16.9215 14.2718 16.9447C14.3434 16.9816 14.4221 17 14.5008 17L14.5025 17C14.6563 17 14.7939 16.9305 14.8856 16.8213L18.3539 13.3529C18.5492 13.1577 18.5492 12.8411 18.3539 12.6458C18.1587 12.4506 17.8421 12.4506 17.6468 12.6458Z"
        }
        "view" => {
            "M3 6C3 4.34315 4.34315 3 6 3H14C15.6569 3 17 4.34315 17 6V14C17 15.6569 15.6569 17 14 17H6C4.34315 17 3 15.6569 3 14V6ZM6 4C4.89543 4 4 4.89543 4 6V7.05767L9.5 7.00478V4H6ZM10.5 4V12H16V6C16 4.89543 15.1046 4 14 4H10.5ZM16 13H10.5V16H14C15.1046 16 16 15.1046 16 14V13ZM9.5 16V8.00483L4 8.05772V14C4 15.1046 4.89543 16 6 16H9.5Z"
        }
        "more" => {
            "M6.25 10C6.25 10.6904 5.69036 11.25 5 11.25C4.30964 11.25 3.75 10.6904 3.75 10C3.75 9.30964 4.30964 8.75 5 8.75C5.69036 8.75 6.25 9.30964 6.25 10ZM11.25 10C11.25 10.6904 10.6904 11.25 10 11.25C9.30964 11.25 8.75 10.6904 8.75 10C8.75 9.30964 9.30964 8.75 10 8.75C10.6904 8.75 11.25 9.30964 11.25 10ZM15 11.25C15.6904 11.25 16.25 10.6904 16.25 10C16.25 9.30964 15.6904 8.75 15 8.75C14.3096 8.75 13.75 9.30964 13.75 10C13.75 10.6904 14.3096 11.25 15 11.25Z"
        }
        "details" => {
            "M6.75 8C7.16421 8 7.5 7.66421 7.5 7.25C7.5 6.83579 7.16421 6.5 6.75 6.5C6.33579 6.5 6 6.83579 6 7.25C6 7.66421 6.33579 8 6.75 8ZM7.5 10.25C7.5 10.6642 7.16421 11 6.75 11C6.33579 11 6 10.6642 6 10.25C6 9.83579 6.33579 9.5 6.75 9.5C7.16421 9.5 7.5 9.83579 7.5 10.25ZM6.75 14C7.16421 14 7.5 13.6642 7.5 13.25C7.5 12.8358 7.16421 12.5 6.75 12.5C6.33579 12.5 6 12.8358 6 13.25C6 13.6642 6.33579 14 6.75 14ZM9 7.5C9 7.22386 9.22386 7 9.5 7H13.5C13.7761 7 14 7.22386 14 7.5C14 7.77614 13.7761 8 13.5 8H9.5C9.22386 8 9 7.77614 9 7.5ZM9.5 10C9.22386 10 9 10.2239 9 10.5C9 10.7761 9.22386 11 9.5 11H13.5C13.7761 11 14 10.7761 14 10.5C14 10.2239 13.7761 10 13.5 10H9.5ZM9 13.5C9 13.2239 9.22386 13 9.5 13H13.5C13.7761 13 14 13.2239 14 13.5C14 13.7761 13.7761 14 13.5 14H9.5C9.22386 14 9 13.7761 9 13.5ZM5.75 3H14.25C15.7688 3 17 4.23122 17 5.75V14.25C17 15.7688 15.7688 17 14.25 17H5.75C4.23122 17 3 15.7688 3 14.25V5.75C3 4.23122 4.23122 3 5.75 3ZM4 5.75V14.25C4 15.2165 4.7835 16 5.75 16H14.25C15.2165 16 16 15.2165 16 14.25V5.75C16 4.7835 15.2165 4 14.25 4H5.75C4.7835 4 4 4.7835 4 5.75Z"
        }
        "search" => {
            "M13.7291 14.4362C12.5924 15.411 11.115 16 9.5 16C5.91015 16 3 13.0899 3 9.5C3 5.91015 5.91015 3 9.5 3C13.0899 3 16 5.91015 16 9.5C16 11.115 15.411 12.5924 14.4361 13.7292L17.8535 17.1465C18.0487 17.3417 18.0487 17.6583 17.8535 17.8536C17.6799 18.0271 17.4105 18.0464 17.2156 17.9114L17.1464 17.8536L13.7291 14.4362ZM13.0196 13.7266C13.276 13.5128 13.5127 13.2761 13.7265 13.0197C14.5216 12.0659 15 10.8388 15 9.5C15 6.46243 12.5376 4 9.5 4C6.46243 4 4 6.46243 4 9.5C4 12.5376 6.46243 15 9.5 15C10.8388 15 12.0658 14.5217 13.0196 13.7266Z"
        }
        "close" => {
            "M4.08859 4.21569L4.14645 4.14645C4.32001 3.97288 4.58944 3.9536 4.78431 4.08859L4.85355 4.14645L10 9.293L15.1464 4.14645C15.32 3.97288 15.5894 3.9536 15.7843 4.08859L15.8536 4.14645C16.0271 4.32001 16.0464 4.58944 15.9114 4.78431L15.8536 4.85355L10.707 10L15.8536 15.1464C16.0271 15.32 16.0464 15.5894 15.9114 15.7843L15.8536 15.8536C15.68 16.0271 15.4106 16.0464 15.2157 15.9114L15.1464 15.8536L10 10.707L4.85355 15.8536C4.67999 16.0271 4.41056 16.0464 4.21569 15.9114L4.14645 15.8536C3.97288 15.68 3.9536 15.4106 4.08859 15.2157L4.14645 15.1464L9.293 10L4.14645 4.85355C3.97288 4.67999 3.9536 4.41056 4.08859 4.21569L4.14645 4.14645L4.08859 4.21569Z"
        }
        "chevron" => {
            "M7.64582 4.14708C7.84073 3.95147 8.15731 3.9509 8.35292 4.14582L13.8374 9.6108C14.0531 9.82574 14.0531 10.1751 13.8374 10.39L8.35292 15.855C8.15731 16.0499 7.84073 16.0493 7.64582 15.8537C7.4509 15.6581 7.45147 15.3415 7.64708 15.1466L12.8117 10.0004L7.64708 4.85418C7.45147 4.65927 7.4509 4.34269 7.64582 4.14708Z"
        }
        "chevron-down" => {
            "M15.8537 7.64582C16.0493 7.84073 16.0499 8.15731 15.855 8.35292L10.39 13.8374C10.1751 14.0531 9.82574 14.0531 9.6108 13.8374L4.14582 8.35292C3.9509 8.15731 3.95147 7.84073 4.14708 7.64582C4.34269 7.4509 4.65927 7.45147 4.85418 7.64708L10.0004 12.8117L15.1466 7.64708C15.3415 7.45147 15.6581 7.4509 15.8537 7.64582Z"
        }
        "minimize" => {
            "M3 10C3 9.72386 3.22386 9.5 3.5 9.5H16.5C16.7761 9.5 17 9.72386 17 10C17 10.2761 16.7761 10.5 16.5 10.5H3.5C3.22386 10.5 3 10.2761 3 10Z"
        }
        "maximize" => {
            "M3 6C3 4.34315 4.34315 3 6 3H14C15.6569 3 17 4.34315 17 6V14C17 15.6569 15.6569 17 14 17H6C4.34315 17 3 15.6569 3 14V6ZM6 4C4.89543 4 4 4.89543 4 6V14C4 15.1046 4.89543 16 6 16H14C15.1046 16 16 15.1046 16 14V6C16 4.89543 15.1046 4 14 4H6Z"
        }
        "restore" => {
            "M6.08539 4H5.05005C5.28168 2.85888 6.29056 2 7.50004 2H14C16.2092 2 18 3.79086 18 6V12.5C18 13.7095 17.1412 14.7184 16 14.95V13.9146C16.5826 13.7087 17 13.1531 17 12.5V6C17 4.34315 15.6569 3 14 3H7.50004C6.84693 3 6.29131 3.4174 6.08539 4ZM4.5 5C3.11929 5 2 6.11929 2 7.5V15.5C2 16.8807 3.11929 18 4.5 18H12.5C13.8807 18 15 16.8807 15 15.5V7.5C15 6.11929 13.8807 5 12.5 5H4.5ZM3 7.5C3 6.67157 3.67157 6 4.5 6H12.5C13.3284 6 14 6.67157 14 7.5V15.5C14 16.3284 13.3284 17 12.5 17H4.5C3.67157 17 3 16.3284 3 15.5V7.5Z"
        }
        "window" => {
            "M6 3C4.34315 3 3 4.34315 3 6V14C3 15.6569 4.34315 17 6 17H14C15.6569 17 17 15.6569 17 14V6C17 4.34315 15.6569 3 14 3H6ZM4 6C4 4.89543 4.89543 4 6 4H14C15.1046 4 16 4.89543 16 6L4 6ZM4 7H16V14C16 15.1046 15.1046 16 14 16H6C4.89543 16 4 15.1046 4 14V7Z"
        }
        "folder" => {
            "M4.5 3C3.11929 3 2 4.11929 2 5.5V14.5C2 15.8807 3.11929 17 4.5 17H15.5C16.8807 17 18 15.8807 18 14.5V7.5C18 6.11929 16.8807 5 15.5 5H9.70711L8.21967 3.51256C7.89148 3.18437 7.44636 3 6.98223 3H4.5ZM3 5.5C3 4.67157 3.67157 4 4.5 4H6.98223C7.18115 4 7.37191 4.07902 7.51256 4.21967L8.79289 5.5L7.43934 6.85355C7.34557 6.94732 7.21839 7 7.08579 7H3V5.5ZM3 8H7.08579C7.48361 8 7.86514 7.84196 8.14645 7.56066L9.70711 6H15.5C16.3284 6 17 6.67157 17 7.5V14.5C17 15.3284 16.3284 16 15.5 16H4.5C3.67157 16 3 15.3284 3 14.5V8Z"
        }
        "app-folder" => {
            "M5 6C5 5.44772 5.44772 5 6 5H8C8.55228 5 9 5.44772 9 6V8C9 8.55228 8.55228 9 8 9H6C5.44772 9 5 8.55228 5 8V6ZM8 6H6V8H8V6ZM5 12C5 11.4477 5.44772 11 6 11H8C8.55228 11 9 11.4477 9 12V14C9 14.5523 8.55228 15 8 15H6C5.44772 15 5 14.5523 5 14V12ZM8 12H6V14H8V12ZM12 5C11.4477 5 11 5.44772 11 6V8C11 8.55228 11.4477 9 12 9H14C14.5523 9 15 8.55228 15 8V6C15 5.44772 14.5523 5 14 5H12ZM12 6H14V8H12V6ZM11 12C11 11.4477 11.4477 11 12 11H14C14.5523 11 15 11.4477 15 12V14C15 14.5523 14.5523 15 14 15H12C11.4477 15 11 14.5523 11 14V12ZM14 12H12V14H14V12ZM5 2C3.34315 2 2 3.34315 2 5V15C2 16.6569 3.34315 18 5 18H15C16.6569 18 18 16.6569 18 15V5C18 3.34315 16.6569 2 15 2H5ZM3 5C3 3.89543 3.89543 3 5 3H15C16.1046 3 17 3.89543 17 5V15C17 16.1046 16.1046 17 15 17H5C3.89543 17 3 16.1046 3 15V5Z"
        }
        "menu" => {
            "M2 4.5C2 4.22386 2.22386 4 2.5 4H17.5C17.7761 4 18 4.22386 18 4.5C18 4.77614 17.7761 5 17.5 5H2.5C2.22386 5 2 4.77614 2 4.5ZM2 10C2 9.72386 2.22386 9.5 2.5 9.5H17.5C17.7761 9.5 18 9.72386 18 10C18 10.2761 17.7761 10.5 17.5 10.5H2.5C2.22386 10.5 2 10.2761 2 10ZM2.5 15C2.22386 15 2 15.2239 2 15.5C2 15.7761 2.22386 16 2.5 16H17.5C17.7761 16 18 15.7761 18 15.5C18 15.2239 17.7761 15 17.5 15H2.5Z"
        }
        "pin" => {
            "M10.1221 3.13715C10.7326 1.91616 12.3599 1.65208 13.3251 2.61737L17.382 6.67419C18.3472 7.63947 18.0832 9.26676 16.8622 9.87726L13.4037 11.6065C13.0751 11.7708 12.8183 12.0499 12.6818 12.391L11.2459 15.981C10.9792 16.6476 10.1179 16.8244 9.61027 16.3167L7 13.7064L3.70711 16.9993H3V16.2922L6.29289 12.9993L3.68262 10.3891C3.17498 9.88142 3.35177 9.02011 4.01834 8.75348L7.60829 7.3175C7.94939 7.18106 8.22855 6.92419 8.39285 6.5956L10.1221 3.13715ZM12.618 3.32447C12.1354 2.84183 11.3217 2.97387 11.0165 3.58437L9.28727 7.04282C9.01345 7.59046 8.54818 8.01858 7.97968 8.24598L4.38973 9.68196L10.3174 15.6096L11.7534 12.0197C11.9808 11.4512 12.4089 10.9859 12.9565 10.7121L16.415 8.98283C17.0255 8.67758 17.1575 7.86394 16.6749 7.3813L12.618 3.32447Z"
        }
        "star" => {
            "M9.1 2.65a1 1 0 0 1 1.8 0l1.93 3.91 4.32.63a1 1 0 0 1 .55 1.7l-3.12 3.05.74 4.3a1 1 0 0 1-1.45 1.05L10 15.86l-3.87 2.03a1 1 0 0 1-1.45-1.05l.74-4.3-3.12-3.04a1 1 0 0 1 .55-1.71l4.32-.63L9.1 2.65Z"
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_explorer_icon_has_embedded_offline_svg() {
        let assets = ExplorerAssets;
        for icon in crate::icons::ExplorerIcon::ALL {
            let data = assets.load(&icon.asset_path()).unwrap().unwrap();
            let text = std::str::from_utf8(&data).unwrap();
            assert!(text.contains("<svg"));
            assert!(text.contains("currentColor"));
        }
    }

    #[test]
    fn remote_file_categories_use_unique_offline_fluent_svg_payloads() {
        let assets = ExplorerAssets;
        let listed = assets.list("remote-file").unwrap();
        assert_eq!(listed.len(), REMOTE_FILE_GLYPH_NAMES.len());
        let mut payloads = std::collections::HashSet::new();
        for name in REMOTE_FILE_GLYPH_NAMES {
            let path = format!("remote-file/{name}.svg");
            let data = assets.load(&path).unwrap().expect("embedded remote glyph");
            let text = std::str::from_utf8(&data).unwrap();
            assert!(text.contains("viewBox=\"0 0 20 20\""), "{name}");
            assert!(!text.contains("<text"), "{name}");
            assert!(!text.contains("href=\"http"), "{name}");
            assert!(payloads.insert(text.to_owned()), "duplicate glyph: {name}");
        }
    }

    #[test]
    fn every_remote_asset_is_gpui_visible_and_tintable() {
        let assets = ExplorerAssets;
        for name in REMOTE_FILE_GLYPH_NAMES {
            let data = assets
                .load(&format!("remote-file/{name}.svg"))
                .unwrap()
                .unwrap();
            let text = std::str::from_utf8(&data).unwrap();
            assert!(text.contains("<path"), "missing visible geometry: {name}");
            assert!(text.contains("currentColor"), "not tintable: {name}");
            assert!(!text.contains("#212121"), "default paint leaked: {name}");
            for unsupported in [
                "gradient",
                "url(#",
                "<script",
                "<image",
                "href=",
                "<foreignObject",
                "filter=",
                "mask=",
            ] {
                assert!(!text.contains(unsupported), "{name}: {unsupported}");
            }
        }
    }

    #[test]
    fn vendored_fluent_notice_covers_every_remote_asset() {
        let notice = include_str!("../assets/remote-file/fluent-color/NOTICE.md");
        assert!(notice.contains("@fluentui/svg-icons` version `1.1.339"));
        assert!(include_str!("../assets/remote-file/fluent-color/LICENSE").contains("MIT License"));
        for name in REMOTE_FILE_GLYPH_NAMES {
            assert!(notice.contains(&format!("`{name}.svg`")), "{name}");
        }
    }

    #[test]
    fn official_lua_logo_is_embedded_offline_as_the_original_gif() {
        let data = ExplorerAssets.load("lua/logo.gif").unwrap().unwrap();
        assert_eq!(&data[..6], b"GIF87a");
        assert_eq!(data.len(), 4_232);
    }
}
