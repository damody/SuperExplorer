//! Linux stand-in for Win32 mouse capture. GPUI's X11/Wayland backends keep delivering pointer
//! events to the window that started a drag, so no native capture session is needed.

use explorer_ui::PointerCaptureSession;

pub(crate) struct NativePointerCapture;

impl NativePointerCapture {
    pub(crate) fn acquire(_hwnd_value: isize) -> Option<Box<dyn PointerCaptureSession>> {
        None
    }
}
