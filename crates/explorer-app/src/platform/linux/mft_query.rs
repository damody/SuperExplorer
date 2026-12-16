//! Linux counterpart of the MFT service client. Folder aggregates come from the process-wide
//! inotify-maintained index in `explorer_linux_system::folder_size`, shared by every window;
//! the MFT diagnostics and cache-budget calls have no Linux equivalent and report unavailable.

const UNAVAILABLE: &str = "MFT 索引只在 Windows 提供。";

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FolderAggregateQueryV1 {
    pub generation: u64,
    pub logical_bytes: u64,
    pub allocated_bytes: u64,
    pub file_count: u64,
    pub directory_count: u64,
    /// True when an independently-budgeted structure was trimmed (lower bound only).
    pub partial: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FolderBatchRequestV1 {
    pub request_id: u64,
    pub path: std::path::PathBuf,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FolderBatchResultV1 {
    pub request_id: u64,
    pub result: Result<FolderAggregateQueryV1, String>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MftCacheDiagnosticsV1 {
    pub generation: u64,
    pub lru_bytes: u64,
    pub limit_bytes: u64,
    pub entry_count: u64,
    pub persisted_index_bytes: u64,
    pub hits: u64,
    pub misses: u64,
    pub volume_index_bytes: Option<u64>,
    pub file_data_bytes: Option<u64>,
    pub aggregate_bytes: Option<u64>,
    pub persisted_index_limit_bytes: Option<u64>,
    pub volume_index_limit_bytes: Option<u64>,
    pub file_data_limit_bytes: Option<u64>,
    pub aggregate_limit_bytes: Option<u64>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MftVolumeDiagnosticsV1 {
    pub volume: u8,
    pub mode: u8,
    pub schema: u8,
    pub migration_state: u8,
    pub recovery_reason: u8,
    pub transaction_last_outcome: u8,
    pub checkpoint_last_outcome: u8,
    pub exact: bool,
    pub observed_journal_id: u64,
    pub observed_next_usn: i64,
    pub observed_generation: u64,
    pub durable_journal_id: u64,
    pub durable_next_usn: i64,
    pub durable_generation: u64,
    pub pending_count: u64,
    pub pending_bytes: u64,
    pub last_successful_commit_ms: u64,
    pub focus_lease_count: u64,
    pub focus_expiry_remaining_ms: u64,
    pub main_bytes: u64,
    pub wal_bytes: u64,
    pub transaction_attempts: u64,
    pub transaction_failures: u64,
    pub checkpoint_attempts: u64,
    pub checkpoint_failures: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[expect(clippy::struct_field_names, reason = "same fields as the Windows type")]
pub struct MftCacheBudgetLimitsV1 {
    pub persisted_index_mb: u16,
    pub volume_index_mb: u16,
    pub file_data_mb: u16,
    pub aggregate_mb: u16,
    pub lru_mb: u16,
}

/// Measures each folder in request order (the caller sends visible folders first) and
/// publishes every result as soon as it is known.
///
/// Unreadable subfolders are skipped like `du` run as the user; the totals are reported as
/// exact because the recursive fallback could not read them either.
///
/// # Errors
///
/// Returns the publisher's error when the result receiver is gone.
pub fn query_folders_batch(
    requests: &[FolderBatchRequestV1],
    _cache_memory_mb: u16,
    cancelled: impl Fn() -> bool,
    mut publish: impl FnMut(FolderBatchResultV1) -> Result<(), String>,
) -> Result<(), String> {
    let index = explorer_linux_system::folder_size::FolderSizeIndex::shared();
    for request in requests {
        if cancelled() {
            return Ok(());
        }
        let result = match index.query(&request.path, &cancelled) {
            Ok(aggregate) => Ok(FolderAggregateQueryV1 {
                generation: index.generation(),
                logical_bytes: aggregate.logical_bytes,
                allocated_bytes: aggregate.allocated_bytes,
                file_count: aggregate.file_count,
                // The MFT aggregate counts the queried folder itself.
                directory_count: aggregate.directory_count.saturating_add(1),
                partial: false,
            }),
            Err(explorer_linux_system::folder_size::FolderSizeError::Cancelled) => return Ok(()),
            Err(error) => Err(error.to_string()),
        };
        publish(FolderBatchResultV1 {
            request_id: request.request_id,
            result,
        })?;
    }
    Ok(())
}

/// # Errors
///
/// Always: there is no MFT service on Linux.
pub fn query_diagnostics() -> Result<MftCacheDiagnosticsV1, String> {
    Err(UNAVAILABLE.to_owned())
}

/// # Errors
///
/// Always: there is no MFT service on Linux.
pub fn query_durability_diagnostics() -> Result<Vec<MftVolumeDiagnosticsV1>, String> {
    Err(UNAVAILABLE.to_owned())
}

/// # Errors
///
/// Always: there is no MFT service on Linux.
pub fn set_cache_budgets(_limits: MftCacheBudgetLimitsV1) -> Result<MftCacheBudgetLimitsV1, String> {
    Err(UNAVAILABLE.to_owned())
}
