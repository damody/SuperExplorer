//! A non-interactive Windows preview that follows a tab past its source window.

#![expect(
    unsafe_code,
    reason = "the drag preview owns a Win32 window and DWM thumbnail"
)]

use windows::{
    Win32::{
        Foundation::{COLORREF, HWND, POINT, RECT},
        Graphics::{
            Dwm::{
                DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION,
                DWM_TNP_SOURCECLIENTAREAONLY, DWM_TNP_VISIBLE, DwmRegisterThumbnail,
                DwmUnregisterThumbnail, DwmUpdateThumbnailProperties,
            },
            Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint},
        },
        UI::{
            HiDpi::GetDpiForWindow,
            WindowsAndMessaging::{
                CreateWindowExW, DestroyWindow, GetClientRect, HWND_TOPMOST, LWA_ALPHA,
                SWP_NOACTIVATE, SWP_SHOWWINDOW, SetLayeredWindowAttributes, SetWindowPos,
                SetWindowTextW, WS_CAPTION, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
                WS_EX_TRANSPARENT, WS_POPUP,
            },
        },
    },
    core::{BOOL, PCWSTR, w},
};

pub(crate) struct TabDragPreview {
    window: HWND,
    thumbnail: Option<isize>,
    last: Option<(bool, u32)>,
}

impl TabDragPreview {
    #[cfg(test)]
    pub(crate) fn window_handle(&self) -> HWND {
        self.window
    }

    pub(crate) fn new(source: HWND, show_content: bool) -> Option<Self> {
        // Layered transparent windows are ignored for mouse targeting across processes.
        let window = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_TRANSPARENT,
                w!("STATIC"),
                PCWSTR::null(),
                WS_POPUP | WS_CAPTION,
                0,
                0,
                0,
                0,
                None,
                None,
                None,
                None,
            )
        }
        .ok()?;
        let mut preview = Self {
            window,
            thumbnail: None,
            last: None,
        };
        unsafe { SetLayeredWindowAttributes(window, COLORREF(0), 230, LWA_ALPHA) }.ok()?;
        if show_content {
            preview.thumbnail = unsafe { DwmRegisterThumbnail(window, source) }.ok();
        }
        Some(preview)
    }

    pub(crate) fn position(&mut self, point: POINT, dpi_window: HWND, title: &str, merge: bool) {
        let dpi = unsafe { GetDpiForWindow(dpi_window) }.max(96);
        let pixels = |logical: i32| logical * dpi as i32 / 96;
        let show_thumbnail = !merge && self.thumbnail.is_some();
        let width = pixels(if show_thumbnail { 380 } else { 242 });
        let height = pixels(if show_thumbnail { 240 } else { 41 });
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let area = unsafe {
            let monitor = MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST);
            GetMonitorInfoW(monitor, &mut info)
                .as_bool()
                .then_some(info.rcWork)
        };
        let (x, y) = preview_origin(point, width, height, pixels(18), area);
        let changed = self.last != Some((merge, dpi));
        if changed {
            let prefix = if merge { "+ " } else { "" };
            let title: Vec<u16> = prefix
                .encode_utf16()
                .chain(
                    title
                        .chars()
                        .take(160)
                        .filter(|ch| *ch != '\0')
                        .collect::<String>()
                        .encode_utf16(),
                )
                .chain([0])
                .collect();
            let _ = unsafe { SetWindowTextW(self.window, PCWSTR(title.as_ptr())) };
        }
        if unsafe {
            SetWindowPos(
                self.window,
                Some(HWND_TOPMOST),
                x,
                y,
                width,
                height,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )
        }
        .is_ok()
            && changed
        {
            self.last = Some((merge, dpi));
            self.update_thumbnail(show_thumbnail);
        }
    }

    fn update_thumbnail(&self, visible: bool) {
        let Some(thumbnail) = self.thumbnail else {
            return;
        };
        let mut client = RECT::default();
        if unsafe { GetClientRect(self.window, &mut client) }.is_err() {
            return;
        }
        let properties = DWM_THUMBNAIL_PROPERTIES {
            dwFlags: DWM_TNP_RECTDESTINATION
                | DWM_TNP_VISIBLE
                | DWM_TNP_OPACITY
                | DWM_TNP_SOURCECLIENTAREAONLY,
            rcDestination: client,
            opacity: 255,
            fVisible: BOOL::from(visible),
            fSourceClientAreaOnly: BOOL::from(true),
            ..Default::default()
        };
        let _ = unsafe { DwmUpdateThumbnailProperties(thumbnail, &properties) };
    }
}

impl Drop for TabDragPreview {
    fn drop(&mut self) {
        if let Some(thumbnail) = self.thumbnail {
            let _ = unsafe { DwmUnregisterThumbnail(thumbnail) };
        }
        let _ = unsafe { DestroyWindow(self.window) };
    }
}

fn preview_origin(
    point: POINT,
    width: i32,
    height: i32,
    offset: i32,
    area: Option<RECT>,
) -> (i32, i32) {
    let Some(area) = area else {
        return (point.x + offset, point.y + offset);
    };
    let position = |cursor: i32, span: i32, start: i32, end: i32| {
        let after = cursor + offset;
        let origin = if after + span <= end {
            after
        } else {
            cursor - offset - span
        };
        origin.clamp(start, start.max(end - span))
    };
    (
        position(point.x, width, area.left, area.right),
        position(point.y, height, area.top, area.bottom),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_follows_the_release_monitor_without_covering_the_pointer_when_it_fits() {
        let work = RECT {
            left: -1000,
            top: -300,
            right: 0,
            bottom: 500,
        };
        assert_eq!(
            preview_origin(POINT { x: -900, y: -200 }, 380, 240, 18, Some(work)),
            (-882, -182)
        );
        assert_eq!(
            preview_origin(POINT { x: -10, y: 480 }, 380, 240, 18, Some(work)),
            (-408, 222)
        );
    }
}
