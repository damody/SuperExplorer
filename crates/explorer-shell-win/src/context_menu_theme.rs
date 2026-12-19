//! Keeps Win32 popup rendering in the same color mode as application-owned menus.
#![allow(
    unsafe_code,
    reason = "optional UxTheme entry points require the Win32 loader ABI"
)]

use std::sync::{Mutex, OnceLock};

use windows::{
    Win32::System::{
        LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
        SystemInformation::{
            OSVERSIONINFOEXW, VER_BUILDNUMBER, VerSetConditionMask, VerifyVersionInfoW,
        },
        SystemServices::VER_GREATER_EQUAL,
    },
    core::{PCSTR, w},
};

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
enum PreferredAppMode {
    Default = 0,
    AllowDark = 1,
    ForceLight = 3,
}

struct NativeMenuTheme {
    set_mode: unsafe extern "system" fn(PreferredAppMode) -> i32,
    flush_menus: unsafe extern "system" fn(),
    current: Mutex<Option<PreferredAppMode>>,
}

pub(crate) fn apply_native_menu_theme(dark: bool, high_contrast: bool) {
    static API: OnceLock<Option<NativeMenuTheme>> = OnceLock::new();
    let Some(api) = API.get_or_init(NativeMenuTheme::load) else {
        return;
    };
    let mode = if high_contrast {
        PreferredAppMode::Default
    } else if dark {
        PreferredAppMode::AllowDark
    } else {
        PreferredAppMode::ForceLight
    };
    let mut current = api
        .current
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if *current == Some(mode) {
        return;
    }
    // SAFETY: load resolved both functions on a compatible OS and retains their module.
    unsafe {
        (api.set_mode)(mode);
        (api.flush_menus)();
    }
    *current = Some(mode);
}

impl NativeMenuTheme {
    fn load() -> Option<Self> {
        // Ordinal 135 had a different signature before Windows 10 build 18362.
        let mut version = OSVERSIONINFOEXW {
            dwOSVersionInfoSize: size_of::<OSVERSIONINFOEXW>() as u32,
            dwBuildNumber: 18362,
            ..Default::default()
        };
        // SAFETY: the mask and initialized version structure select a minimum OS build check.
        unsafe {
            let condition = VerSetConditionMask(0, VER_BUILDNUMBER, VER_GREATER_EQUAL as u8);
            VerifyVersionInfoW(&raw mut version, VER_BUILDNUMBER, condition).ok()?;
        }
        // SAFETY: only the system copy is loaded. The library remains loaded for the process,
        // matching the lifetime of the cached function pointers.
        let module =
            unsafe { LoadLibraryExW(w!("uxtheme.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }
                .ok()?;
        // SAFETY: these ordinals name SetPreferredAppMode and FlushMenuThemes on the checked
        // Windows builds. An unavailable export leaves native menus under the OS defaults.
        let set_mode = unsafe { GetProcAddress(module, PCSTR(135_usize as *const u8)) }?;
        let flush_menus = unsafe { GetProcAddress(module, PCSTR(136_usize as *const u8)) }?;
        Some(Self {
            set_mode: unsafe {
                std::mem::transmute::<_, unsafe extern "system" fn(PreferredAppMode) -> i32>(
                    set_mode,
                )
            },
            flush_menus: unsafe {
                std::mem::transmute::<_, unsafe extern "system" fn()>(flush_menus)
            },
            current: Mutex::new(None),
        })
    }
}
