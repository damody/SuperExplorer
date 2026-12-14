//! Shared error constructors so every subsystem reports failures the same way.

use explorer_common::{ExplorerError, ExplorerErrorKind};

/// Prefix of `ExplorerError::technical_detail` for commands this platform has not implemented.
pub const UNSUPPORTED_ON_LINUX_OPERATION_PREFIX: &str = "not yet supported on Linux";

/// A command whose subsystem has not been ported yet. Never panics; the dispatcher turns it into
/// the command's typed terminal event.
pub(crate) fn unsupported(operation: &str, phase: &str) -> ExplorerError {
    ExplorerError::new(
        ExplorerErrorKind::Availability,
        operation,
        false,
        "此平台尚未支援這項功能。",
        format!("{UNSUPPORTED_ON_LINUX_OPERATION_PREFIX}: {operation} (planned for {phase})"),
    )
}

pub(crate) fn cancelled(operation: &str) -> ExplorerError {
    ExplorerError::new(
        ExplorerErrorKind::Cancellation,
        operation,
        true,
        "已取消資料夾載入。",
        "request cancellation token was set",
    )
}

pub(crate) fn io_error(operation: &str, path: &std::path::Path, error: &std::io::Error) -> ExplorerError {
    let (kind, message) = match error.kind() {
        std::io::ErrorKind::NotFound => (ExplorerErrorKind::Availability, "找不到這個位置。"),
        std::io::ErrorKind::PermissionDenied => {
            (ExplorerErrorKind::Authorization, "無法存取資料夾，請檢查權限。")
        }
        _ => (ExplorerErrorKind::Availability, "無法讀取這個位置。"),
    };
    let mut result = ExplorerError::new(kind, operation, true, message, error.to_string())
        .with_location(path.to_string_lossy().into_owned());
    if let Some(code) = error.raw_os_error() {
        result = result.with_native_code(code);
    }
    result
}

pub(crate) fn input_error(operation: &str, message: &str, detail: &str) -> ExplorerError {
    ExplorerError::new(ExplorerErrorKind::Input, operation, false, message, detail)
}
