//! FileZilla exposes one temporary directory for an entire remote selection.
//! Its copy hook confirms the active drag and sends the target back to FileZilla.
use std::{os::windows::ffi::OsStrExt, path::Path};
use windows::{
    Win32::{
        System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
        UI::{
            Shell::{FO_COPY, ICopyHookW},
            WindowsAndMessaging::IDNO,
        },
    },
    core::{GUID, PCWSTR},
};

const FILEZILLA_COPY_HOOK: GUID = GUID::from_u128(0xdb70412e_eec9_479c_bba9_be36bfdda41b);

fn is_candidate(source: &Path) -> bool {
    source
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix("fz3-"))
        .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
        && source.parent().is_some_and(|parent| {
            let temp = std::env::temp_dir();
            parent == temp || parent.as_os_str().eq_ignore_ascii_case(temp.as_os_str())
        })
}

/// Called on the OLE drop thread. Only IDNO means FileZilla claimed the drag.
/// A normal directory with a similar name still follows the usual transfer path.
#[expect(
    unsafe_code,
    reason = "calling the registered FileZilla ICopyHookW on the OLE thread"
)]
pub fn try_filezilla_drop(source: &Path, directory: &Path) -> bool {
    if !is_candidate(source) || !directory.is_absolute() {
        return false;
    }
    let Some(name) = source.file_name() else {
        return false;
    };
    // GetTarget strips the final component of the would-be copied directory.
    let destination = directory.join(name);
    let wide = |path: &Path| {
        path.as_os_str()
            .encode_wide()
            .chain([0])
            .collect::<Vec<_>>()
    };
    let src = wide(source);
    let dst = wide(&destination);
    if dst.len() > 32767 || src[..src.len() - 1].contains(&0) || dst[..dst.len() - 1].contains(&0) {
        return false;
    }
    // SAFETY: OLE initialized this apartment. Both terminated buffers and the
    // apartment-local interface stay alive through the synchronous callback.
    unsafe {
        let Ok(hook) =
            CoCreateInstance::<_, ICopyHookW>(&FILEZILLA_COPY_HOOK, None, CLSCTX_INPROC_SERVER)
        else {
            return false;
        };
        hook.CopyCallback(
            None,
            FO_COPY,
            0,
            PCWSTR(src.as_ptr()),
            0,
            PCWSTR(dst.as_ptr()),
            0,
        ) == IDNO.0 as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filezilla_candidates_are_limited_to_numeric_temp_children() {
        let temp = std::env::temp_dir();
        assert!(is_candidate(&temp.join("fz3-17976906566590")));
        for name in ["fz3-", "fz3-123.txt", "fz3-abc", "other/fz3-123", "other"] {
            assert!(!is_candidate(&temp.join(name)));
        }
    }

    #[test]
    #[ignore = "requires the registered FileZilla 3 copy hook and no active FileZilla drag"]
    #[expect(
        unsafe_code,
        reason = "simulate the FileZilla source on an isolated OLE test thread"
    )]
    fn filezilla_hook_returns_the_full_unicode_drop_path() {
        use windows::{
            Win32::{
                Foundation::{ERROR_ALREADY_EXISTS, GetLastError, INVALID_HANDLE_VALUE},
                System::{
                    Memory::{
                        CreateFileMappingW, FILE_MAP_ALL_ACCESS, MapViewOfFile, PAGE_READWRITE,
                        UnmapViewOfFile,
                    },
                    Ole::{OleInitialize, OleUninitialize},
                },
            },
            core::{Owned, w},
        };
        let temp = std::env::temp_dir();
        let name = "fz3-17976906566590";
        let source = temp.join(name);
        let directory = temp.join("拖放 測試");
        let expected = directory.join(name);
        let source_units: Vec<_> = source.as_os_str().encode_wide().collect();
        let expected_units: Vec<_> = expected.as_os_str().encode_wide().collect();
        assert!(source_units.len() < 32767 && expected_units.len() < 32767);
        // SAFETY: Never write an existing mapping. Our new 64 KiB section is zeroed,
        // aligned, and no Rust buffer reference spans the COM callback.
        unsafe {
            let mapping = Owned::new(
                CreateFileMappingW(
                    INVALID_HANDLE_VALUE,
                    None,
                    PAGE_READWRITE,
                    0,
                    65536,
                    w!("FileZilla3DragDropExtMapping"),
                )
                .unwrap(),
            );
            assert_ne!(GetLastError(), ERROR_ALREADY_EXISTS);
            OleInitialize(None).unwrap();
            let view = MapViewOfFile(*mapping, FILE_MAP_ALL_ACCESS, 0, 0, 65536);
            assert!(!view.Value.is_null());
            let bytes = view.Value.cast::<u8>();
            bytes.write(2);
            bytes.add(1).write(1);
            let path = bytes.add(2).cast::<u16>();
            path.copy_from_nonoverlapping(source_units.as_ptr(), source_units.len());
            let handled = try_filezilla_drop(&source, &directory);
            let response = bytes.add(1).read();
            let actual = std::slice::from_raw_parts(path, expected_units.len() + 1).to_vec();
            UnmapViewOfFile(view).unwrap();
            OleUninitialize();
            assert!(handled);
            assert_eq!(response, 2);
            assert_eq!(actual, [expected_units, vec![0]].concat());
        }
    }
}
