//! `std::io::Error` → `ExplorerError` mapping with user-facing messages.

use std::{io, path::Path};

use explorer_common::{ExplorerError, ExplorerErrorKind};

/// Converts an I/O failure into the shared error contract. The path is attached as the
/// location so the UI can show which item failed without parsing the technical detail.
pub fn io_error(operation: &'static str, path: &Path, error: &io::Error) -> ExplorerError {
    let (kind, message) = match error.kind() {
        io::ErrorKind::PermissionDenied => {
            (ExplorerErrorKind::Authorization, "沒有權限存取此項目。")
        }
        io::ErrorKind::NotFound => (
            ExplorerErrorKind::Availability,
            "找不到此項目，可能已被移動或刪除。",
        ),
        io::ErrorKind::AlreadyExists => (ExplorerErrorKind::Conflict, "目的地已有同名項目。"),
        io::ErrorKind::StorageFull => (ExplorerErrorKind::Availability, "磁碟空間不足。"),
        io::ErrorKind::ReadOnlyFilesystem => (ExplorerErrorKind::Authorization, "此磁碟區為唯讀。"),
        io::ErrorKind::DirectoryNotEmpty => (ExplorerErrorKind::Conflict, "資料夾不是空的。"),
        io::ErrorKind::InvalidFilename => (ExplorerErrorKind::Input, "名稱無效或太長。"),
        io::ErrorKind::ResourceBusy => (ExplorerErrorKind::Conflict, "此項目正由其他程式使用中。"),
        io::ErrorKind::CrossesDevices => {
            (ExplorerErrorKind::Internal, "無法跨磁碟區直接移動此項目。")
        }
        _ => (ExplorerErrorKind::Internal, "無法完成檔案操作。"),
    };
    let mut converted = ExplorerError::new(
        kind,
        operation,
        true,
        message,
        format!("{operation} {}: {error}", path.display()),
    )
    .with_location(path.display().to_string());
    if let Some(code) = error.raw_os_error() {
        converted = converted.with_native_code(code);
    }
    converted
}

pub fn cancelled(operation: &'static str) -> ExplorerError {
    ExplorerError::new(
        ExplorerErrorKind::Cancellation,
        operation,
        true,
        "已取消。",
        "operation cancelled by request",
    )
}

pub fn input(operation: &'static str, message: &str, detail: impl Into<String>) -> ExplorerError {
    ExplorerError::new(ExplorerErrorKind::Input, operation, true, message, detail)
}
