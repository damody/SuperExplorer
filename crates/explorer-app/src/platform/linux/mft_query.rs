//! Linux stand-in for the MFT service client. The NTFS MFT index does not exist on Linux, so
//! every query reports it unavailable and the folder-size UI falls back to enumeration.
//! TODO(L3): a Linux folder-size service with the same result types.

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

/// # Errors
///
/// Always: there is no MFT service on Linux.
pub fn query_folders_batch(
    _requests: &[FolderBatchRequestV1],
    _cache_memory_mb: u16,
    _cancelled: impl Fn() -> bool,
    _publish: impl FnMut(FolderBatchResultV1) -> Result<(), String>,
) -> Result<(), String> {
    Err(UNAVAILABLE.to_owned())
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
