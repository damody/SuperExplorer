//! Fast NTFS metadata index used by Size Map.

#![cfg(windows)]

use std::{
    collections::{BTreeMap, HashSet, VecDeque},
    ffi::c_void,
    fmt::Write as _,
    io::{BufReader, BufWriter, Read as _, Write as _},
    mem::size_of,
    os::windows::ffi::OsStrExt,
    path::Path,
};

use windows::{
    Win32::{
        Foundation::{CloseHandle, ERROR_HANDLE_EOF, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
        Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_ATTRIBUTE_DIRECTORY, FILE_GENERIC_READ,
            FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, GetFileInformationByHandle,
            OPEN_EXISTING,
        },
        System::{
            IO::DeviceIoControl,
            Ioctl::{FSCTL_ENUM_USN_DATA, FSCTL_GET_NTFS_FILE_RECORD, MFT_ENUM_DATA_V0},
            Threading::{TerminateProcess, WaitForSingleObject},
        },
        UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW},
    },
    core::{HRESULT, PCWSTR},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MftEntryV1<N = String> {
    pub reference: u64,
    pub parent_reference: u64,
    pub name: N,
    pub logical_bytes: u64,
    pub allocated_bytes: u64,
    pub is_directory: bool,
}

pub type MftEntryViewV1<'a> = MftEntryV1<&'a str>;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct NameRange {
    start: usize,
    len: usize,
}

const MFT_DIRECTORY_FLAG: u64 = 1 << 63;
const NAME_LENGTH_BITS: u32 = 10;
const OUT_OF_LINE_LENGTH: usize = (1 << NAME_LENGTH_BITS) - 1;
const NAME_OFFSET_MASK: u64 = (1 << (63 - NAME_LENGTH_BITS)) - 1;
const LONG_NAME_HEADER: usize = 16;

fn name_header_bytes(len: usize) -> usize {
    if len >= OUT_OF_LINE_LENGTH {
        LONG_NAME_HEADER
    } else {
        0
    }
}

pub(crate) fn filename_arena_bytes(len: usize) -> usize {
    len.saturating_add(name_header_bytes(len))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct StoredName(u64);

impl StoredName {
    fn new(range: NameRange, is_directory: bool) -> Self {
        // The offset supports arenas up to 8 PiB, above user address space on Windows.
        assert!(range.start as u64 <= NAME_OFFSET_MASK);
        let kind = if is_directory { MFT_DIRECTORY_FLAG } else { 0 };
        let len = range.len.min(OUT_OF_LINE_LENGTH) as u64;
        Self(range.start as u64 | (len << (63 - NAME_LENGTH_BITS)) | kind)
    }

    fn range(self, arena: &str) -> NameRange {
        let start = (self.0 & NAME_OFFSET_MASK) as usize;
        let mut len = ((self.0 & !MFT_DIRECTORY_FLAG) >> (63 - NAME_LENGTH_BITS)) as usize;
        if len == OUT_OF_LINE_LENGTH {
            let header = &arena[start..start + LONG_NAME_HEADER];
            let payload = usize::from_str_radix(header, 16).expect("stored long-name length");
            len = LONG_NAME_HEADER + payload;
        }
        NameRange { start, len }
    }

    fn is_directory(self) -> bool {
        self.0 & MFT_DIRECTORY_FLAG != 0
    }
}

/// The index keeps the file reference in the map key.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct StoredEntry {
    parent_reference: u64,
    name: StoredName,
    logical_bytes: u64,
    allocated_bytes: u64,
}

impl StoredEntry {
    fn new(entry: MftEntryViewV1<'_>, names: &mut String) -> Self {
        Self {
            parent_reference: entry.parent_reference,
            name: StoredName::new(append_name(names, entry.name), entry.is_directory),
            logical_bytes: entry.logical_bytes,
            allocated_bytes: entry.allocated_bytes,
        }
    }

    fn view(self, reference: u64, names: &str) -> MftEntryViewV1<'_> {
        MftEntryV1 {
            reference,
            parent_reference: self.parent_reference,
            name: read_name(names, self.name.range(names)),
            logical_bytes: self.logical_bytes,
            allocated_bytes: self.allocated_bytes,
            is_directory: self.name.is_directory(),
        }
    }
}

fn append_name(arena: &mut String, name: &str) -> NameRange {
    if name.is_empty() {
        return NameRange::default();
    }
    // Native NTFS names fit inline, including UTF-8 expansion from UTF-16.
    // Preserve longer strings from existing snapshots with a UTF-8-safe length header.
    let len = filename_arena_bytes(name.len());
    if arena.capacity() - arena.len() < len {
        arena.reserve_exact(len.max((arena.capacity() / 16).clamp(4096, 1024 * 1024)));
    }
    let range = NameRange {
        start: arena.len(),
        len,
    };
    if len != name.len() {
        let _ = write!(arena, "{:016x}", name.len());
    }
    arena.push_str(name);
    range
}

fn read_name(arena: &str, name: NameRange) -> &str {
    &arena[name.start + name_header_bytes(name.len)..name.start + name.len]
}

impl MftEntryV1 {
    fn as_view(&self) -> MftEntryViewV1<'_> {
        MftEntryV1 {
            reference: self.reference,
            parent_reference: self.parent_reference,
            name: self.name.as_str(),
            logical_bytes: self.logical_bytes,
            allocated_bytes: self.allocated_bytes,
            is_directory: self.is_directory,
        }
    }
}

#[derive(Debug, Default)]
pub struct MftIndexV1 {
    entries: BTreeMap<u64, StoredEntry>,
    children: BTreeMap<u64, Vec<u64>>,
    names: String,
    dead_name_bytes: usize,
    memory_cache: std::sync::OnceLock<MftIndexMemoryBreakdownV1>,
}

/// An immutable contiguous prefix of the reference-ordered volume records.
/// Durable eviction can write this view while the live index stays available.
#[derive(Clone, Copy)]
pub(crate) struct MftSnapshot<'a> {
    index: &'a MftIndexV1,
    max_reference: u64,
    count: usize,
}

impl<'a> MftSnapshot<'a> {
    pub(crate) fn len(self) -> usize {
        self.count
    }

    pub(crate) fn entries(self) -> impl Iterator<Item = MftEntryViewV1<'a>> {
        self.index.entries().take(self.count)
    }

    pub(crate) fn entry(self, reference: u64) -> Option<MftEntryViewV1<'a>> {
        (reference <= self.max_reference)
            .then(|| self.index.entry(reference))
            .flatten()
    }

    pub(crate) fn validate_topology(self, cancelled: impl FnMut() -> bool) -> Result<(), String> {
        let mut visited = HashSet::with_capacity(self.count);
        self.walk_topology(cancelled, |reference| visited.insert(reference))
    }

    fn walk_topology(
        self,
        mut cancelled: impl FnMut() -> bool,
        mut first_visit: impl FnMut(u64) -> bool,
    ) -> Result<(), String> {
        let mut pending = Vec::new();
        for (ordinal, (&reference, entry)) in self.index.entries.iter().take(self.count).enumerate()
        {
            if ordinal % 4096 == 0 && cancelled() {
                return Err("MFT topology validation cancelled".to_owned());
            }
            if reference == entry.parent_reference
                || entry.parent_reference > self.max_reference
                || !self.index.entries.contains_key(&entry.parent_reference)
            {
                pending.push(reference);
            }
        }
        if pending.is_empty() && self.count != 0 {
            return Err("MFT index contains no rooted topology".to_owned());
        }
        let mut visited = 0;
        while let Some(reference) = pending.pop() {
            if visited % 4096 == 0 && cancelled() {
                return Err("MFT topology validation cancelled".to_owned());
            }
            if !first_visit(reference) {
                return Err("MFT index contains a cyclic or multiply-parented topology".to_owned());
            }
            visited += 1;
            if let Some(children) = self.index.children.get(&reference) {
                pending.extend(
                    children
                        .iter()
                        .copied()
                        .filter(|child| *child <= self.max_reference),
                );
            }
        }
        if visited != self.count {
            return Err("MFT index contains a disconnected cycle".to_owned());
        }
        Ok(())
    }
}

impl Clone for MftIndexV1 {
    fn clone(&self) -> Self {
        // Arena and child list capacities can differ in the copy.
        Self {
            entries: self.entries.clone(),
            children: self.children.clone(),
            names: self.names.clone(),
            dead_name_bytes: self.dead_name_bytes,
            memory_cache: Default::default(),
        }
    }
}

/// Builds one index directly from a snapshot, without retaining owned
/// names and a second set of entries while reading the snapshot.
#[derive(Default)]
pub(crate) struct MftIndexBuilder {
    entries: BTreeMap<u64, StoredEntry>,
    names: String,
}

impl MftIndexBuilder {
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(crate) fn push(&mut self, entry: MftEntryViewV1<'_>) -> Result<(), String> {
        let std::collections::btree_map::Entry::Vacant(slot) = self.entries.entry(entry.reference)
        else {
            return Err("MFT snapshot contains duplicate references".to_owned());
        };
        slot.insert(StoredEntry::new(entry, &mut self.names));
        Ok(())
    }

    pub(crate) fn finish(
        mut self,
        mut cancelled: impl FnMut() -> bool,
    ) -> Result<MftIndexV1, String> {
        self.names.shrink_to_fit();
        let index = MftIndexV1 {
            children: build_child_links(&self.entries, &mut cancelled)?,
            entries: self.entries,
            names: self.names,
            dead_name_bytes: 0,
            memory_cache: Default::default(),
        };
        // Each unique record contributes at most one child edge, under its own
        // parent. A cycle cannot be reached from a root, and counting the
        // reachable records detects any cycle disconnected from every root.
        index.snapshot().walk_topology(cancelled, |_| true)?;
        Ok(index)
    }
}

fn build_child_links(
    entries: &BTreeMap<u64, StoredEntry>,
    mut cancelled: impl FnMut() -> bool,
) -> Result<BTreeMap<u64, Vec<u64>>, String> {
    let mut children = BTreeMap::<u64, Vec<u64>>::new();
    for (ordinal, (&reference, entry)) in entries.iter().enumerate() {
        if ordinal % 4096 == 0 && cancelled() {
            return Err("MFT index construction cancelled".to_owned());
        }
        if reference != entry.parent_reference {
            children
                .entry(entry.parent_reference)
                .or_default()
                .push(reference);
        }
    }
    Ok(children)
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MftProjectedNodeV1 {
    pub reference: u64,
    pub parent_reference: Option<u64>,
    pub name: String,
    pub logical_bytes: u64,
    pub allocated_bytes: u64,
    pub is_directory: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MftAggregateV1 {
    pub logical_bytes: u64,
    pub allocated_bytes: u64,
    pub file_count: u64,
    pub directory_count: u64,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MftIndexMemoryBreakdownV1 {
    pub volume_index_bytes: usize,
    pub file_data_bytes: usize,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MftBoundedReadDiagnosticsV1 {
    pub scanned_entries: usize,
    pub observed_file_data_bytes: usize,
    pub volume_limit_hit: bool,
    pub file_limit_hit: bool,
}

#[derive(Debug)]
pub struct MftAggregateIndexV1 {
    totals: BTreeMap<u64, MftAggregateV1>,
    #[cfg(test)]
    worker_count: usize,
}

impl MftAggregateIndexV1 {
    pub fn build(index: &MftIndexV1, max_workers: usize) -> Result<Self, String> {
        let cancelled = std::sync::atomic::AtomicBool::new(false);
        Self::build_cancelled(index, max_workers, &cancelled)
    }

    pub fn build_cancelled(
        index: &MftIndexV1,
        max_workers: usize,
        cancelled: &std::sync::atomic::AtomicBool,
    ) -> Result<Self, String> {
        let roots = index
            .entries
            .iter()
            .filter_map(|(&reference, entry)| {
                (reference == entry.parent_reference
                    || !index.entries.contains_key(&entry.parent_reference))
                .then_some(reference)
            })
            .collect::<Vec<_>>();
        if roots.is_empty() && !index.entries.is_empty() {
            return Err("MFT aggregate index has no volume root".to_owned());
        }
        let mut tasks = VecDeque::new();
        for root in &roots {
            if let Some(children) = index.children.get(root) {
                tasks.extend(children.iter().copied());
            } else {
                tasks.push_back(*root);
            }
        }
        let worker_count = max_workers.clamp(1, 8).min(tasks.len().max(1));
        let tasks = std::sync::Mutex::new(tasks);
        let totals = std::sync::Mutex::new(BTreeMap::new());
        std::thread::scope(|scope| {
            for _ in 0..worker_count {
                scope.spawn(|| {
                    loop {
                        if cancelled.load(std::sync::atomic::Ordering::Acquire) {
                            break;
                        }
                        let task = tasks.lock().ok().and_then(|mut tasks| tasks.pop_front());
                        let Some(root) = task else { break };
                        let local = aggregate_component(index, root, cancelled);
                        if let Ok(mut totals) = totals.lock() {
                            totals.extend(local);
                        }
                    }
                });
            }
        });
        if cancelled.load(std::sync::atomic::Ordering::Acquire) {
            return Err("MFT aggregate build cancelled".to_owned());
        }
        let mut totals = totals
            .into_inner()
            .map_err(|_| "MFT aggregate workers failed")?;
        for root in roots {
            let Some(entry) = index.entries.get(&root) else {
                continue;
            };
            let mut total = direct_aggregate(entry);
            if let Some(children) = index.children.get(&root) {
                for child in children {
                    add_aggregate(&mut total, totals.get(child).copied().unwrap_or_default());
                }
            }
            totals.insert(root, total);
        }
        Ok(Self {
            totals,
            #[cfg(test)]
            worker_count,
        })
    }

    pub fn get(&self, reference: u64) -> Option<MftAggregateV1> {
        self.totals.get(&reference).copied()
    }

    pub fn estimated_resident_bytes(&self) -> usize {
        estimate_btree_bytes::<u64, MftAggregateV1>(self.totals.len())
    }

    /// Removes deterministic oldest-key records until the aggregate store is
    /// within its independent hard budget. Returns whether data was removed.
    pub fn trim_to_bytes(&mut self, limit: usize) -> bool {
        let mut trimmed = false;
        while self.estimated_resident_bytes() > limit && self.totals.len() > 1 {
            let Some(reference) = self.totals.keys().next().copied() else {
                break;
            };
            self.totals.remove(&reference);
            trimmed = true;
        }
        trimmed
    }

    #[cfg(test)]
    pub(crate) fn worker_count(&self) -> usize {
        self.worker_count
    }
}

fn aggregate_component(
    index: &MftIndexV1,
    root: u64,
    cancelled: &std::sync::atomic::AtomicBool,
) -> BTreeMap<u64, MftAggregateV1> {
    let mut traversal = Vec::new();
    let mut pending = vec![root];
    let mut visited = HashSet::new();
    while let Some(reference) = pending.pop() {
        if cancelled.load(std::sync::atomic::Ordering::Acquire) {
            return BTreeMap::new();
        }
        if !visited.insert(reference) {
            continue;
        }
        traversal.push(reference);
        if let Some(children) = index.children.get(&reference) {
            pending.extend(children.iter().copied());
        }
    }
    let mut totals = BTreeMap::new();
    for reference in traversal.into_iter().rev() {
        if cancelled.load(std::sync::atomic::Ordering::Acquire) {
            return BTreeMap::new();
        }
        let Some(entry) = index.entries.get(&reference) else {
            continue;
        };
        let mut total = direct_aggregate(entry);
        if let Some(children) = index.children.get(&reference) {
            for child in children {
                add_aggregate(&mut total, totals.get(child).copied().unwrap_or_default());
            }
        }
        totals.insert(reference, total);
    }
    totals
}

fn direct_aggregate(entry: &StoredEntry) -> MftAggregateV1 {
    MftAggregateV1 {
        logical_bytes: entry.logical_bytes,
        allocated_bytes: entry.allocated_bytes,
        file_count: u64::from(!entry.name.is_directory()),
        directory_count: u64::from(entry.name.is_directory()),
    }
}

fn add_aggregate(target: &mut MftAggregateV1, source: MftAggregateV1) {
    target.logical_bytes = target.logical_bytes.saturating_add(source.logical_bytes);
    target.allocated_bytes = target
        .allocated_bytes
        .saturating_add(source.allocated_bytes);
    target.file_count = target.file_count.saturating_add(source.file_count);
    target.directory_count = target
        .directory_count
        .saturating_add(source.directory_count);
}

impl MftIndexV1 {
    pub fn entries(&self) -> impl ExactSizeIterator<Item = MftEntryViewV1<'_>> {
        self.entries
            .iter()
            .map(|(&reference, entry)| entry.view(reference, &self.names))
    }

    pub fn entry(&self, reference: u64) -> Option<MftEntryViewV1<'_>> {
        self.entries
            .get(&reference)
            .map(|entry| entry.view(reference, &self.names))
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn from_entries(entries: BTreeMap<u64, MftEntryV1>) -> Self {
        Self::from_entries_cancelled(entries, || false).unwrap_or_else(|error| {
            tracing::error!(%error, "in-memory MFT construction failed");
            Self::default()
        })
    }

    fn from_entries_cancelled(
        entries: BTreeMap<u64, MftEntryV1>,
        mut cancelled: impl FnMut() -> bool,
    ) -> Result<Self, String> {
        let mut children = BTreeMap::<u64, Vec<u64>>::new();
        let mut names = String::with_capacity(entries.values().map(|entry| entry.name.len()).sum());
        let mut stored = BTreeMap::new();
        for (ordinal, (reference, entry)) in entries.into_iter().enumerate() {
            if ordinal % 4_096 == 0 && cancelled() {
                return Err("MFT index construction cancelled".to_owned());
            }
            if reference != entry.reference {
                return Err("MFT record reference does not match its index key".to_owned());
            }
            if reference != entry.parent_reference {
                children
                    .entry(entry.parent_reference)
                    .or_default()
                    .push(reference);
            }
            stored.insert(reference, StoredEntry::new(entry.as_view(), &mut names));
        }
        Ok(Self {
            entries: stored,
            children,
            names,
            dead_name_bytes: 0,
            memory_cache: Default::default(),
        })
    }

    pub fn try_from_entries(entries: BTreeMap<u64, MftEntryV1>) -> Result<Self, String> {
        Self::try_from_entries_cancelled(entries, || false)
    }

    pub fn try_from_entries_cancelled(
        entries: BTreeMap<u64, MftEntryV1>,
        mut cancelled: impl FnMut() -> bool,
    ) -> Result<Self, String> {
        let index = Self::from_entries_cancelled(entries, &mut cancelled)?;
        index.validate_topology_cancelled(&mut cancelled)?;
        Ok(index)
    }

    pub fn validate_topology(&self) -> Result<(), String> {
        self.validate_topology_cancelled(|| false)
    }

    pub(crate) fn validate_topology_cancelled(
        &self,
        cancelled: impl FnMut() -> bool,
    ) -> Result<(), String> {
        self.snapshot().validate_topology(cancelled)
    }

    pub(crate) fn snapshot(&self) -> MftSnapshot<'_> {
        MftSnapshot {
            index: self,
            max_reference: u64::MAX,
            count: self.entries.len(),
        }
    }

    pub fn projected_aggregate_bytes(&self) -> usize {
        estimate_btree_bytes::<u64, MftAggregateV1>(self.entries.len())
    }

    /// Selects the same prefix as removing the highest references until the
    /// serialized estimate fits. A non-empty index retains at least one row.
    pub(crate) fn persisted_snapshot(&self, limit: usize) -> MftSnapshot<'_> {
        let mut snapshot = MftSnapshot {
            index: self,
            max_reference: 0,
            count: 0,
        };
        let mut remaining = limit.saturating_sub(17);
        for (&reference, entry) in &self.entries {
            let range = entry.name.range(&self.names);
            let bytes = 37_usize.saturating_add(range.len - name_header_bytes(range.len));
            if snapshot.count != 0 && bytes > remaining {
                break;
            }
            remaining = remaining.saturating_sub(bytes);
            snapshot.max_reference = reference;
            snapshot.count += 1;
        }
        snapshot
    }

    pub fn trim_file_data_to_bytes(&mut self, limit: usize) -> bool {
        if self.names.capacity() <= limit {
            return false;
        }
        self.memory_cache.take();
        let mut trimmed = false;
        let mut used = self.names.len() - self.dead_name_bytes;
        for entry in self.entries.values_mut() {
            if used <= limit {
                break;
            }
            let len = entry.name.range(&self.names).len;
            if len != 0 {
                used -= len;
                self.dead_name_bytes += len;
                entry.name = StoredName::new(NameRange::default(), entry.name.is_directory());
                trimmed = true;
            }
        }
        self.compact_names();
        trimmed
    }

    fn remove_entry(&mut self, reference: u64) {
        if let Some(entry) = self.entries.remove(&reference) {
            self.dead_name_bytes += entry.name.range(&self.names).len;
        }
    }

    fn compact_names_if_needed(&mut self) {
        if self.dead_name_bytes >= 1024 * 1024 && self.dead_name_bytes >= self.names.len() / 8 {
            self.compact_names();
        }
    }

    fn compact_names(&mut self) {
        let mut compacted = String::with_capacity(self.names.len() - self.dead_name_bytes);
        for entry in self.entries.values_mut() {
            let range = append_name(
                &mut compacted,
                read_name(&self.names, entry.name.range(&self.names)),
            );
            entry.name = StoredName::new(range, entry.name.is_directory());
        }
        self.names = compacted;
        self.dead_name_bytes = 0;
        self.memory_cache.take();
    }

    pub fn trim_volume_index_to_bytes(&mut self, limit: usize) -> bool {
        self.memory_cache.take();
        let mut removed = HashSet::new();
        let mut child_capacity_bytes = self
            .children
            .values()
            .map(|references| references.capacity().saturating_mul(8))
            .sum::<usize>();
        // Retaining references does not shrink Vec capacity. Track the capacity
        // of removed child lists and tree lengths instead of walking the entire
        // index once for every evicted record (quadratic on large volumes).
        while estimate_btree_bytes::<u64, StoredEntry>(self.entries.len())
            .saturating_add(estimate_btree_bytes::<u64, Vec<u64>>(self.children.len()))
            .saturating_add(child_capacity_bytes)
            > limit
            && self.entries.len() > 1
        {
            let Some(reference) = self.entries.keys().next_back().copied() else {
                break;
            };
            self.remove_entry(reference);
            if let Some(children) = self.children.remove(&reference) {
                child_capacity_bytes =
                    child_capacity_bytes.saturating_sub(children.capacity().saturating_mul(8));
            }
            removed.insert(reference);
        }
        if !removed.is_empty() {
            for children in self.children.values_mut() {
                children.retain(|child| !removed.contains(child));
            }
        }
        self.compact_names_if_needed();
        !removed.is_empty()
    }
    pub fn estimated_resident_bytes(&self) -> usize {
        let breakdown = self.memory_breakdown();
        breakdown
            .volume_index_bytes
            .saturating_add(breakdown.file_data_bytes)
    }

    pub fn memory_breakdown(&self) -> MftIndexMemoryBreakdownV1 {
        *self.memory_cache.get_or_init(|| self.measure_memory())
    }

    fn measure_memory(&self) -> MftIndexMemoryBreakdownV1 {
        let entries = estimate_btree_bytes::<u64, StoredEntry>(self.entries.len());
        let children = estimate_btree_bytes::<u64, Vec<u64>>(self.children.len()).saturating_add(
            self.children
                .values()
                .map(|references| references.capacity().saturating_mul(8))
                .sum::<usize>(),
        );
        MftIndexMemoryBreakdownV1 {
            volume_index_bytes: entries.saturating_add(children),
            file_data_bytes: self.names.capacity(),
        }
    }
    pub fn apply_change(
        &mut self,
        change: &crate::mft_journal::MftChangeV2,
    ) -> Result<Vec<u64>, String> {
        use crate::mft_journal::MftChangeKindV2;

        if change.kind == MftChangeKindV2::Invalidate {
            return Err("MFT topology change requires recovery".to_owned());
        }

        let memory_before = self.memory_breakdown();
        let entries_before = self.entries.len();
        let children_before = self.children.len();
        let mut touched = vec![change.reference, change.parent_reference];
        if let Some(old) = self.entries.get(&change.reference) {
            touched.push(old.parent_reference);
        }
        touched.sort_unstable();
        touched.dedup();
        let capacity_before = touched
            .iter()
            .filter_map(|reference| self.children.get(reference))
            .map(|children| children.capacity() * 8)
            .sum::<usize>();
        let mut affected = self.ancestor_references(change.reference);
        let old = self.entries.get(&change.reference).copied();
        if let Some(old) = old
            && let Some(children) = self.children.get_mut(&old.parent_reference)
        {
            children.retain(|reference| *reference != change.reference);
        }
        match change.kind {
            MftChangeKindV2::Upsert => {
                let old_name =
                    old.map_or(NameRange::default(), |entry| entry.name.range(&self.names));
                let name = if read_name(&self.names, old_name) == change.name {
                    old_name
                } else {
                    self.dead_name_bytes += old_name.len;
                    append_name(&mut self.names, &change.name)
                };
                self.entries.insert(
                    change.reference,
                    StoredEntry {
                        parent_reference: change.parent_reference,
                        name: StoredName::new(name, change.is_directory),
                        logical_bytes: change.logical_bytes,
                        allocated_bytes: change.allocated_bytes,
                    },
                );
                let children = self.children.entry(change.parent_reference).or_default();
                if !children.contains(&change.reference) {
                    children.push(change.reference);
                }
                affected.extend(self.ancestor_references(change.reference));
            }
            MftChangeKindV2::Delete => {
                self.remove_entry(change.reference);
                self.children.remove(&change.reference);
            }
            MftChangeKindV2::Invalidate => {
                tracing::error!("MFT invalidate change reached mutation");
            }
        }
        affected.sort_unstable();
        affected.dedup();
        let capacity_after = touched
            .iter()
            .filter_map(|reference| self.children.get(reference))
            .map(|children| children.capacity() * 8)
            .sum::<usize>();
        self.compact_names_if_needed();
        let memory = MftIndexMemoryBreakdownV1 {
            volume_index_bytes: memory_before
                .volume_index_bytes
                .saturating_sub(estimate_btree_bytes::<u64, StoredEntry>(entries_before))
                .saturating_sub(estimate_btree_bytes::<u64, Vec<u64>>(children_before))
                .saturating_sub(capacity_before)
                .saturating_add(estimate_btree_bytes::<u64, StoredEntry>(self.entries.len()))
                .saturating_add(estimate_btree_bytes::<u64, Vec<u64>>(self.children.len()))
                .saturating_add(capacity_after),
            file_data_bytes: self.names.capacity(),
        };
        self.memory_cache.take();
        let _ = self.memory_cache.set(memory);
        Ok(affected)
    }

    pub fn ancestor_references(&self, reference: u64) -> Vec<u64> {
        let mut ancestors = Vec::new();
        let mut current = reference;
        for _ in 0..1024 {
            let Some(entry) = self.entries.get(&current) else {
                break;
            };
            ancestors.push(current);
            if entry.parent_reference == current {
                break;
            }
            current = entry.parent_reference;
        }
        ancestors
    }

    pub fn aggregate_subtree_bounded(
        &self,
        root_reference: u64,
        entry_limit: usize,
        mut cancelled: impl FnMut() -> bool,
    ) -> Result<MftAggregateV1, String> {
        if !self.entries.contains_key(&root_reference) {
            return Err("MFT root record is unavailable".to_owned());
        }
        let mut aggregate = MftAggregateV1::default();
        let mut pending = vec![root_reference];
        let mut visited = HashSet::new();
        while let Some(reference) = pending.pop() {
            if cancelled() || visited.len() >= entry_limit {
                return Err("MFT subtree aggregate exceeded its interactive bound".to_owned());
            }
            if !visited.insert(reference) {
                continue;
            }
            let entry = self
                .entries
                .get(&reference)
                .ok_or_else(|| "MFT subtree record is unavailable".to_owned())?;
            add_aggregate(&mut aggregate, direct_aggregate(entry));
            if let Some(children) = self.children.get(&reference) {
                pending.extend(children.iter().copied());
            }
        }
        Ok(aggregate)
    }

    pub fn project_subtree(
        &self,
        root_reference: u64,
        visible_limit: usize,
        mut cancelled: impl FnMut() -> bool,
    ) -> Result<Vec<MftProjectedNodeV1>, String> {
        if !self.entries.contains_key(&root_reference) {
            return Err("MFT root record is unavailable".to_owned());
        }
        let mut traversal = Vec::new();
        let mut pending = vec![root_reference];
        let mut visited = HashSet::new();
        while let Some(reference) = pending.pop() {
            if cancelled() {
                return Err("MFT projection cancelled".to_owned());
            }
            if !visited.insert(reference) {
                return Err("MFT projection rejected a cyclic topology".to_owned());
            }
            traversal.push(reference);
            if let Some(children) = self.children.get(&reference) {
                pending.extend(children.iter().copied());
            }
        }
        if traversal.len() > visible_limit {
            return Err("MFT projection exceeds the complete-subtree node limit".to_owned());
        }
        let mut logical_totals = BTreeMap::<u64, u64>::new();
        let mut allocated_totals = BTreeMap::<u64, u64>::new();
        for reference in traversal.iter().rev().copied() {
            let Some(entry) = self.entries.get(&reference) else {
                continue;
            };
            let logical = entry.logical_bytes.saturating_add(
                self.children
                    .get(&reference)
                    .into_iter()
                    .flatten()
                    .fold(0_u64, |sum, child| {
                        sum.saturating_add(logical_totals.get(child).copied().unwrap_or_default())
                    }),
            );
            let allocated = entry.allocated_bytes.saturating_add(
                self.children
                    .get(&reference)
                    .into_iter()
                    .flatten()
                    .fold(0_u64, |sum, child| {
                        sum.saturating_add(allocated_totals.get(child).copied().unwrap_or_default())
                    }),
            );
            logical_totals.insert(reference, logical);
            allocated_totals.insert(reference, allocated);
        }
        let mut projected = Vec::with_capacity(visible_limit.min(traversal.len()));
        let mut breadth = VecDeque::from([(root_reference, None)]);
        while let Some((reference, parent_reference)) = breadth.pop_front() {
            let Some(entry) = self.entry(reference) else {
                continue;
            };
            projected.push(MftProjectedNodeV1 {
                reference,
                parent_reference,
                name: entry.name.to_owned(),
                logical_bytes: logical_totals.get(&reference).copied().unwrap_or_default(),
                allocated_bytes: allocated_totals
                    .get(&reference)
                    .copied()
                    .unwrap_or_default(),
                is_directory: entry.is_directory,
            });
            if let Some(children) = self.children.get(&reference) {
                let mut children = children.clone();
                children.sort_unstable_by_key(|child| {
                    std::cmp::Reverse(logical_totals.get(child).copied().unwrap_or_default())
                });
                breadth.extend(children.into_iter().map(|child| (child, Some(reference))));
            }
        }
        Ok(projected)
    }
}

/// Approximate the resident allocation of a standard-library B-tree without
/// relying on its private node layout. Nodes hold several ordered entries, so
/// one pointer-sized allowance per entry is a conservative accounting margin
/// while avoiding the old HashMap capacity/control-byte overestimate.
const fn estimate_btree_bytes<K, V>(entries: usize) -> usize {
    entries
        .saturating_mul(std::mem::size_of::<(K, V)>().saturating_add(std::mem::size_of::<usize>()))
}

/// Conservative topology allowance used before a bounded SQLite load starts
/// allocating rows. It models one entry-map slot, one worst-case children-map
/// slot, and one child reference per MFT entry. The completed index is still
/// checked with `memory_breakdown`, so this is an admission ceiling rather than
/// a substitute for post-load accounting.
pub const fn maximum_entries_for_volume_budget(bytes: usize) -> usize {
    let entry_bytes =
        std::mem::size_of::<(u64, StoredEntry)>().saturating_add(std::mem::size_of::<usize>());
    let child_map_bytes =
        std::mem::size_of::<(u64, Vec<u64>)>().saturating_add(std::mem::size_of::<usize>());
    let worst_case_bytes = entry_bytes
        .saturating_add(child_map_bytes)
        .saturating_add(std::mem::size_of::<u64>());
    bytes / worst_case_bytes
}

pub fn write_index(path: &Path, index: &MftIndexV1) -> Result<(), String> {
    validate_helper_output_path(path)?;
    write_index_record(path, index)
}

pub fn write_service_index(path: &Path, index: &MftIndexV1) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| "MFT service cache path has no parent".to_owned())?;
    let expected = crate::mft_index_cache_root();
    let test_root = cfg!(test) && parent.starts_with(std::env::temp_dir());
    if (!test_root && parent != expected)
        || path.extension().and_then(|value| value.to_str()) != Some("tmp")
    {
        return Err("MFT service cache path is outside the fixed cache".to_owned());
    }
    write_index_record(path, index)
}

fn write_index_record(path: &Path, index: &MftIndexV1) -> Result<(), String> {
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|error| error.to_string())?;
    let mut writer = BufWriter::new(file);
    writer
        .write_all(b"SEMFTIDX\x01")
        .map_err(|error| error.to_string())?;
    writer
        .write_all(&(index.entries.len() as u64).to_le_bytes())
        .map_err(|error| error.to_string())?;
    for entry in index.entries() {
        let name = entry.name.as_bytes();
        let name_length = u32::try_from(name.len()).map_err(|_| "MFT name is too long")?;
        writer
            .write_all(&entry.reference.to_le_bytes())
            .map_err(|error| error.to_string())?;
        writer
            .write_all(&entry.parent_reference.to_le_bytes())
            .map_err(|error| error.to_string())?;
        writer
            .write_all(&entry.logical_bytes.to_le_bytes())
            .map_err(|error| error.to_string())?;
        writer
            .write_all(&entry.allocated_bytes.to_le_bytes())
            .map_err(|error| error.to_string())?;
        writer
            .write_all(&[u8::from(entry.is_directory)])
            .map_err(|error| error.to_string())?;
        writer
            .write_all(&name_length.to_le_bytes())
            .map_err(|error| error.to_string())?;
        writer.write_all(name).map_err(|error| error.to_string())?;
    }
    writer.flush().map_err(|error| error.to_string())
}

fn validate_helper_output_path(path: &Path) -> Result<(), String> {
    let temporary = std::env::temp_dir();
    if path.parent() != Some(temporary.as_path()) {
        return Err("MFT helper output must be directly inside the user Temp directory".to_owned());
    }
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    if !name.starts_with("superexplorer-mft-") || !name.ends_with(".idx") {
        return Err("MFT helper output has an invalid name".to_owned());
    }
    Ok(())
}

pub fn read_index(path: &Path) -> Result<MftIndexV1, String> {
    read_index_bounded(path, usize::MAX, usize::MAX).map(|(index, _)| index)
}

pub fn read_index_bounded(
    path: &Path,
    volume_limit_bytes: usize,
    file_limit_bytes: usize,
) -> Result<(MftIndexV1, bool), String> {
    let file = std::fs::File::open(path).map_err(|error| error.to_string())?;
    let mut reader = BufReader::new(file);
    let mut magic = [0_u8; 9];
    reader
        .read_exact(&mut magic)
        .map_err(|error| error.to_string())?;
    if &magic != b"SEMFTIDX\x01" {
        return Err("unsupported MFT index format".to_owned());
    }
    let count = read_stream_u64(&mut reader)?;
    let _ = usize::try_from(count).map_err(|_| "MFT index is too large")?;
    let mut index = MftIndexV1::default();
    let mut name_buffer = Vec::new();
    let maximum_entries = volume_limit_bytes / 1_024;
    let mut file_bytes = 0_usize;
    let mut complete = true;
    for _ in 0..count {
        if index.entries.len() >= maximum_entries {
            complete = false;
            break;
        }
        let reference = normalize_ntfs_reference(read_stream_u64(&mut reader)?);
        let parent_reference = normalize_ntfs_reference(read_stream_u64(&mut reader)?);
        let logical_bytes = read_stream_u64(&mut reader)?;
        let allocated_bytes = read_stream_u64(&mut reader)?;
        let mut directory = [0_u8; 1];
        reader
            .read_exact(&mut directory)
            .map_err(|error| error.to_string())?;
        let mut name_length = [0_u8; 4];
        reader
            .read_exact(&mut name_length)
            .map_err(|error| error.to_string())?;
        let name_length = u32::from_le_bytes(name_length) as usize;
        if name_length > 64 * 1024 {
            return Err("MFT index name exceeds the safety limit".to_owned());
        }
        let arena_bytes = filename_arena_bytes(name_length);
        let name = if file_bytes.saturating_add(arena_bytes) <= file_limit_bytes {
            name_buffer.resize(name_length, 0);
            reader
                .read_exact(&mut name_buffer)
                .map_err(|error| error.to_string())?;
            file_bytes = file_bytes.saturating_add(arena_bytes);
            std::str::from_utf8(&name_buffer).map_err(|error| error.to_string())?
        } else {
            let skipped = std::io::copy(
                &mut std::io::Read::by_ref(&mut reader).take(name_length as u64),
                &mut std::io::sink(),
            )
            .map_err(|error| error.to_string())?;
            if skipped != name_length as u64 {
                return Err("MFT index name is truncated".to_owned());
            }
            complete = false;
            ""
        };
        let stored = StoredEntry::new(
            MftEntryV1 {
                reference,
                parent_reference,
                name,
                logical_bytes,
                allocated_bytes,
                is_directory: directory[0] != 0,
            },
            &mut index.names,
        );
        if let Some(replaced) = index.entries.insert(reference, stored) {
            // Legacy snapshots normalize sequence numbers and keep the last
            // row when multiple records have the same normalized reference.
            index.dead_name_bytes += replaced.name.range(&index.names).len;
            index.compact_names_if_needed();
        }
    }
    if index.dead_name_bytes == 0 {
        index.names.shrink_to_fit();
    } else {
        index.compact_names();
    }
    index.children = build_child_links(&index.entries, || false)?;
    Ok((index, complete))
}

fn read_stream_u64(reader: &mut impl std::io::Read) -> Result<u64, String> {
    let mut bytes = [0_u8; 8];
    reader
        .read_exact(&mut bytes)
        .map_err(|error| error.to_string())?;
    Ok(u64::from_le_bytes(bytes))
}

struct HandleGuard(HANDLE);

impl Drop for HandleGuard {
    #[expect(
        unsafe_code,
        reason = "releasing an NTFS volume or file handle requires Win32 CloseHandle"
    )]
    fn drop(&mut self) {
        // SAFETY: the guard owns the handle returned by CreateFileW.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

pub fn file_reference_number(path: &Path) -> Result<u64, String> {
    let info = file_information(path)?;
    // NTFS file IDs encode a 48-bit MFT record number plus a 16-bit sequence.
    // FSCTL_ENUM_USN_DATA indexes records by the record-number component, so
    // normalize handle-derived IDs to the same identity domain.
    Ok(normalize_ntfs_reference(
        (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
    ))
}

const fn normalize_ntfs_reference(reference: u64) -> u64 {
    reference & 0x0000_FFFF_FFFF_FFFF
}

#[expect(
    unsafe_code,
    reason = "reading link count and identity requires raw Win32 file metadata APIs"
)]
fn file_information(path: &Path) -> Result<BY_HANDLE_FILE_INFORMATION, String> {
    let wide = path
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect::<Vec<_>>();
    // SAFETY: the UTF-16 path is terminated and remains alive for the call.
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            windows::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
    }
    .map_err(|error| error.to_string())?;
    let handle = HandleGuard(handle);
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: `info` is valid writable storage and the handle remains owned.
    unsafe { GetFileInformationByHandle(handle.0, &mut info) }
        .map_err(|error| error.to_string())?;
    Ok(info)
}

pub fn read_volume_index(
    path: &Path,
    cancelled: impl FnMut() -> bool,
) -> Result<MftIndexV1, String> {
    let (index, diagnostics) = read_volume_index_bounded(path, usize::MAX, usize::MAX, cancelled)?;
    if diagnostics.volume_limit_hit || diagnostics.file_limit_hit {
        return Err("MFT enumeration did not prove a complete volume index".to_owned());
    }
    Ok(index)
}

#[expect(
    unsafe_code,
    reason = "bounded NTFS MFT enumeration requires Win32 volume handles and DeviceIoControl"
)]
// SAFETY: The owned volume handle, enumeration cursor, output buffer, and byte
// counter remain live for each synchronous call; returned record lengths are
// validated before parsing and cancellation is checked between calls.
pub fn read_volume_index_bounded(
    path: &Path,
    volume_limit_bytes: usize,
    file_limit_bytes: usize,
    mut cancelled: impl FnMut() -> bool,
) -> Result<(MftIndexV1, MftBoundedReadDiagnosticsV1), String> {
    let volume = volume_device_path(path)?;
    let wide = std::ffi::OsStr::new(&volume)
        .encode_wide()
        .chain([0])
        .collect::<Vec<_>>();
    // SAFETY: the device path is terminated and remains alive for the call.
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            FILE_GENERIC_READ.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            Default::default(),
            None,
        )
    }
    .map_err(|error| error.to_string())?;
    let handle = HandleGuard(handle);
    let mut cursor = MFT_ENUM_DATA_V0 {
        StartFileReferenceNumber: 0,
        LowUsn: 0,
        HighUsn: i64::MAX,
    };
    let mut output = vec![0_u8; 1024 * 1024];
    let mut record_buffer = vec![0_u8; 64 * 1024];
    let mut entries = BTreeMap::new();
    let mut names = String::new();
    let mut dead_name_bytes = 0;
    let maximum_entries = maximum_entries_for_volume_budget(volume_limit_bytes);
    let mut estimated_file_bytes = 0_usize;
    let mut diagnostics = MftBoundedReadDiagnosticsV1::default();
    'scan: loop {
        if cancelled() {
            return Err("MFT scan cancelled".to_owned());
        }
        let mut returned = 0_u32;
        // SAFETY: both buffers are valid for their advertised sizes and the
        // synchronous call receives no OVERLAPPED pointer.
        let result = unsafe {
            DeviceIoControl(
                handle.0,
                FSCTL_ENUM_USN_DATA,
                Some((&raw const cursor).cast::<c_void>()),
                size_of::<MFT_ENUM_DATA_V0>() as u32,
                Some(output.as_mut_ptr().cast::<c_void>()),
                output.len() as u32,
                Some(&mut returned),
                None,
            )
        };
        if let Err(error) = result {
            if is_mft_enumeration_eof(error.code()) {
                break;
            }
            return Err(format!(
                "FSCTL_ENUM_USN_DATA failed after {} records at MFT cursor {}: {error}",
                entries.len(),
                cursor.StartFileReferenceNumber,
            ));
        }
        let returned = returned as usize;
        if returned <= 8 {
            break;
        }
        cursor.StartFileReferenceNumber = read_u64(&output, 0).ok_or("invalid MFT cursor")?;
        let mut offset = 8_usize;
        while offset + 60 <= returned {
            let record_length = read_u32(&output, offset).unwrap_or_default() as usize;
            if record_length < 60 || offset.saturating_add(record_length) > returned {
                break;
            }
            let major = read_u16(&output, offset + 4).unwrap_or_default();
            if major == 2 {
                let reference =
                    normalize_ntfs_reference(read_u64(&output, offset + 8).unwrap_or_default());
                let parent_reference =
                    normalize_ntfs_reference(read_u64(&output, offset + 16).unwrap_or_default());
                let attributes = read_u32(&output, offset + 52).unwrap_or_default();
                let name_len = read_u16(&output, offset + 56).unwrap_or_default() as usize;
                let name_offset = read_u16(&output, offset + 58).unwrap_or_default() as usize;
                let name_start = offset.saturating_add(name_offset);
                let name_end = name_start.saturating_add(name_len);
                if name_end <= offset + record_length && name_len.is_multiple_of(2) {
                    if entries.len() >= maximum_entries {
                        diagnostics.volume_limit_hit = true;
                        break 'scan;
                    }
                    let utf16_name = output[name_start..name_end]
                        .chunks_exact(2)
                        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                        .collect::<Vec<_>>();
                    let decoded_name = String::from_utf16_lossy(&utf16_name);
                    diagnostics.observed_file_data_bytes = diagnostics
                        .observed_file_data_bytes
                        .saturating_add(decoded_name.len());
                    let next_file = estimated_file_bytes.saturating_add(decoded_name.len());
                    let name = if next_file <= file_limit_bytes {
                        estimated_file_bytes = next_file;
                        append_name(&mut names, &decoded_name)
                    } else {
                        diagnostics.file_limit_hit = true;
                        NameRange::default()
                    };
                    let (logical_bytes, allocated_bytes) =
                        if attributes & FILE_ATTRIBUTE_DIRECTORY.0 == 0 {
                            read_file_sizes_with_buffer(handle.0, reference, &mut record_buffer)
                                .unwrap_or_default()
                        } else {
                            (0, 0)
                        };
                    if let Some(old) = entries.insert(
                        reference,
                        StoredEntry {
                            parent_reference,
                            name: StoredName::new(
                                name,
                                attributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0,
                            ),
                            logical_bytes,
                            allocated_bytes,
                        },
                    ) {
                        dead_name_bytes += old.name.range(&names).len;
                    }
                    diagnostics.scanned_entries = diagnostics.scanned_entries.saturating_add(1);
                }
            }
            offset += record_length;
        }
    }
    let mut children = BTreeMap::<u64, Vec<u64>>::new();
    for (&reference, entry) in &entries {
        if reference != entry.parent_reference {
            children
                .entry(entry.parent_reference)
                .or_default()
                .push(reference);
        }
    }
    let mut index = MftIndexV1 {
        entries,
        children,
        names,
        dead_name_bytes,
        memory_cache: Default::default(),
    };
    index.trim_file_data_to_bytes(file_limit_bytes);
    if index.memory_breakdown().volume_index_bytes > volume_limit_bytes {
        diagnostics.volume_limit_hit = true;
        index.trim_volume_index_to_bytes(volume_limit_bytes);
    }
    Ok((index, diagnostics))
}

fn is_mft_enumeration_eof(code: HRESULT) -> bool {
    code == HRESULT::from_win32(ERROR_HANDLE_EOF.0)
}

#[expect(
    unsafe_code,
    reason = "elevated MFT helper launch and bounded teardown require Win32 process APIs"
)]
// SAFETY: All launch buffers outlive ShellExecuteExW, the returned process
// handle enters HandleGuard, and timeout termination/wait applies only to it.
pub fn read_volume_index_with_helper(
    path: &Path,
    mut cancelled: impl FnMut() -> bool,
) -> Result<MftIndexV1, String> {
    match read_volume_index(path, &mut cancelled) {
        Ok(index) => return Ok(index),
        Err(direct_error) if cancelled() => return Err(direct_error),
        Err(_) => {}
    }
    let executable = std::env::current_exe().map_err(|error| error.to_string())?;
    let helper = executable
        .parent()
        .ok_or("application executable has no parent directory")?
        .join("superexplorer-mft-helper.exe");
    if !helper.is_file() {
        return Err(format!("MFT helper is missing: {}", helper.display()));
    }
    let output = std::env::temp_dir().join(format!(
        "superexplorer-mft-{}-{}.idx",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|error| error.to_string())?
            .as_nanos()
    ));
    let parameters = format!("\"{}\" \"{}\"", path.display(), output.display());
    let verb = "runas\0".encode_utf16().collect::<Vec<_>>();
    let helper_wide = helper
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect::<Vec<_>>();
    let parameters_wide = parameters.encode_utf16().chain([0]).collect::<Vec<_>>();
    let mut execute = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(helper_wide.as_ptr()),
        lpParameters: PCWSTR(parameters_wide.as_ptr()),
        nShow: 0,
        ..Default::default()
    };
    // SAFETY: all UTF-16 buffers outlive the synchronous launch call and the
    // structure size matches this target architecture.
    unsafe { ShellExecuteExW(&raw mut execute) }.map_err(|error| error.to_string())?;
    if execute.hProcess.is_invalid() {
        return Err("elevated MFT helper returned no process handle".to_owned());
    }
    let process = HandleGuard(execute.hProcess);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        if cancelled() || std::time::Instant::now() >= deadline {
            // SAFETY: this is the exact helper process created above; ending it
            // prevents an elevated orphan from continuing after its bounded
            // non-elevated requester has cancelled or timed out.
            let _ = unsafe { TerminateProcess(process.0, 5) }; // architecture-check: allow bounded elevated MFT helper cleanup
            let _ = std::fs::remove_file(&output);
            return Err(if cancelled() {
                "elevated MFT helper was cancelled".to_owned()
            } else {
                "elevated MFT helper timed out".to_owned()
            });
        }
        // SAFETY: the helper process handle remains owned by `process`.
        match unsafe { WaitForSingleObject(process.0, 100) } {
            WAIT_OBJECT_0 => break,
            WAIT_TIMEOUT => continue,
            _ => {
                let _ = std::fs::remove_file(&output);
                return Err("waiting for elevated MFT helper failed".to_owned());
            }
        }
    }
    let result = read_index(&output);
    let _ = std::fs::remove_file(&output);
    result
}

#[allow(dead_code)]
fn read_file_sizes(handle: HANDLE, reference: u64) -> Option<(u64, u64)> {
    let mut output = vec![0_u8; 64 * 1024];
    read_file_sizes_with_buffer(handle, reference, &mut output)
}

#[expect(
    unsafe_code,
    reason = "reading an NTFS file record requires DeviceIoControl with raw buffers"
)]
fn read_file_sizes_with_buffer(
    handle: HANDLE,
    reference: u64,
    output: &mut [u8],
) -> Option<(u64, u64)> {
    let input = reference as i64;
    let mut returned = 0_u32;
    // SAFETY: buffers are valid and the operation is synchronous.
    unsafe {
        DeviceIoControl(
            handle,
            FSCTL_GET_NTFS_FILE_RECORD,
            Some((&raw const input).cast::<c_void>()),
            size_of::<i64>() as u32,
            Some(output.as_mut_ptr().cast::<c_void>()),
            output.len() as u32,
            Some(&mut returned),
            None,
        )
    }
    .ok()?;
    if returned < 16 {
        return None;
    }
    let record_len = read_u32(output, 8)? as usize;
    let record = output.get(12..12 + record_len)?;
    parse_unnamed_data_sizes(record)
}

fn parse_unnamed_data_sizes(record: &[u8]) -> Option<(u64, u64)> {
    if record.get(0..4)? != b"FILE" {
        return None;
    }
    let mut offset = read_u16(record, 20)? as usize;
    while offset + 16 <= record.len() {
        let kind = read_u32(record, offset)?;
        if kind == u32::MAX {
            break;
        }
        let length = read_u32(record, offset + 4)? as usize;
        if length < 16 || offset + length > record.len() {
            break;
        }
        let non_resident = *record.get(offset + 8)? != 0;
        let name_length = *record.get(offset + 9)?;
        if kind == 0x80 && name_length == 0 {
            if non_resident {
                return Some((
                    read_u64(record, offset + 48)?,
                    read_u64(record, offset + 40)?,
                ));
            }
            let logical = u64::from(read_u32(record, offset + 16)?);
            return Some((logical, logical));
        }
        offset += length;
    }
    Some((0, 0))
}

pub fn volume_device_path(path: &Path) -> Result<String, String> {
    let text = path.to_string_lossy();
    let bytes = text.as_bytes();
    if bytes.len() < 2 || bytes[1] != b':' || !bytes[0].is_ascii_alphabetic() {
        return Err("MFT fast path requires a local drive-letter path".to_owned());
    }
    Ok(format!(r"\\.\{}:", (bytes[0] as char).to_ascii_uppercase()))
}

pub fn volume_serial_number(path: &Path) -> Result<u64, String> {
    Ok(u64::from(file_information(path)?.dwVolumeSerialNumber))
}

#[expect(
    unsafe_code,
    reason = "refreshing an NTFS entry requires opening the raw volume handle"
)]
pub fn current_entry(
    root: &Path,
    reference: u64,
    parent_reference: u64,
    name: String,
    is_directory: bool,
) -> Result<MftEntryV1, String> {
    let volume = volume_device_path(root)?;
    let wide = std::ffi::OsStr::new(&volume)
        .encode_wide()
        .chain([0])
        .collect::<Vec<_>>();
    // SAFETY: the UTF-16 device path is terminated and alive for the call.
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            FILE_GENERIC_READ.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            Default::default(),
            None,
        )
    }
    .map_err(|error| error.to_string())?;
    let handle = HandleGuard(handle);
    let (logical_bytes, allocated_bytes) = if is_directory {
        (0, 0)
    } else {
        read_file_sizes(handle.0, reference)
            .ok_or_else(|| "MFT record is no longer available".to_owned())?
    };
    Ok(MftEntryV1 {
        reference,
        parent_reference,
        name,
        logical_bytes,
        allocated_bytes,
        is_directory,
    })
}

fn read_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    Some(u16::from_le_bytes(
        bytes.get(offset..offset + 2)?.try_into().ok()?,
    ))
}

fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        bytes.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

fn read_u64(bytes: &[u8], offset: usize) -> Option<u64> {
    Some(u64::from_le_bytes(
        bytes.get(offset..offset + 8)?.try_into().ok()?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mft_enumeration_treats_handle_eof_as_success_only() {
        assert!(is_mft_enumeration_eof(HRESULT::from_win32(
            ERROR_HANDLE_EOF.0
        )));
        assert!(!is_mft_enumeration_eof(HRESULT::from_win32(5)));
    }

    fn budget_fixture(entries: usize) -> MftIndexV1 {
        let mut records = BTreeMap::new();
        records.insert(
            1,
            MftEntryV1 {
                reference: 1,
                parent_reference: 1,
                name: "root".to_owned(),
                logical_bytes: 0,
                allocated_bytes: 0,
                is_directory: true,
            },
        );
        for reference in 2..=entries as u64 {
            records.insert(
                reference,
                MftEntryV1 {
                    reference,
                    parent_reference: 1,
                    name: format!("record-{reference:08}-with-name"),
                    logical_bytes: reference,
                    allocated_bytes: reference,
                    is_directory: false,
                },
            );
        }
        MftIndexV1::from_entries(records)
    }

    #[test]
    fn bounded_legacy_read_preserves_normalized_duplicates_and_budget_order() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("fixture.semftidx");
        let early = (2_u64 << 48) | 20;
        let late = (3_u64 << 48) | 20;
        let leaf = (2_u64 << 48) | 30;
        let entry = |reference, parent_reference, name: &str, is_directory| MftEntryV1 {
            reference,
            parent_reference,
            name: name.to_owned(),
            logical_bytes: 7,
            allocated_bytes: 12,
            is_directory,
        };
        let fixture = MftIndexV1::from_entries(BTreeMap::from([
            (10, entry(10, 10, "root", true)),
            (early, entry(early, 10, "first", true)),
            (leaf, entry(leaf, early, "leaf", false)),
            (late, entry(late, 10, "新", true)),
        ]));
        write_index_record(&path, &fixture).unwrap();

        let index = read_index(&path).unwrap();
        assert_eq!(index.entries().len(), 3);
        assert_eq!(index.entry(20).unwrap().name, "新");
        assert_eq!(index.entry(30).unwrap().parent_reference, 20);
        assert_eq!(
            index
                .aggregate_subtree_bounded(20, 3, || false)
                .unwrap()
                .file_count,
            1
        );

        let (name_limited, complete) = read_index_bounded(&path, usize::MAX, 13).unwrap();
        assert!(!complete);
        assert_eq!(name_limited.entry(20).unwrap().name, "");
        assert_eq!(name_limited.entry(30).unwrap().name, "leaf");

        let (record_limited, complete) = read_index_bounded(&path, 2 * 1024, usize::MAX).unwrap();
        assert!(!complete);
        assert_eq!(record_limited.entries().len(), 2);
        assert_eq!(record_limited.entry(20).unwrap().name, "first");
    }

    #[test]
    #[ignore = "explicit memory comparison using a generated one-million-record legacy snapshot"]
    fn benchmark_legacy_snapshot_read() {
        let path = std::env::var_os("SUPEREXPLORER_MFT_LEGACY_BENCH_PATH")
            .map(std::path::PathBuf::from)
            .expect("set SUPEREXPLORER_MFT_LEGACY_BENCH_PATH");
        let entries = 1_000_000;
        if std::env::var_os("SUPEREXPLORER_MFT_LEGACY_BENCH_SEED").is_some() {
            write_index_record(&path, &budget_fixture(entries)).unwrap();
            return;
        }
        let started = std::time::Instant::now();
        let index = read_index(&path).unwrap();
        let load_us = started.elapsed().as_micros();
        assert_eq!(index.entries().len(), entries);
        assert_eq!(
            index.entry(entries as u64).unwrap().name,
            "record-01000000-with-name"
        );
        let memory = index.memory_breakdown();
        println!(
            "legacy_load_us={load_us} records={entries} volume_index_bytes={} file_data_bytes={}",
            memory.volume_index_bytes, memory.file_data_bytes,
        );
    }

    #[test]
    #[ignore = "explicit memory comparison on a fixed 250,000-record index"]
    fn reports_fixed_index_memory_baseline() {
        let started = std::time::Instant::now();
        let index = budget_fixture(250_000);
        assert_eq!(index.entries().len(), 250_000);
        let memory = index.memory_breakdown();
        println!(
            "records=250000 volume_index_bytes={} file_data_bytes={} build_ms={}",
            memory.volume_index_bytes,
            memory.file_data_bytes,
            started.elapsed().as_millis(),
        );
    }

    #[test]
    fn persisted_snapshot_keeps_lowest_references_without_removing_live_entries() {
        let entry = |reference, parent_reference, name: &str| MftEntryV1 {
            reference,
            parent_reference,
            name: name.to_owned(),
            logical_bytes: reference,
            allocated_bytes: reference,
            is_directory: true,
        };
        let index = MftIndexV1::from_entries(BTreeMap::from([
            (5, entry(5, 5, "root")),
            (9, entry(9, u64::MAX, "child")),
            (u64::MAX, entry(u64::MAX, 5, "later")),
        ]));
        let before = index.memory_breakdown();
        let prefix = index.persisted_snapshot(17 + 37 + 4 + 37 + 5);
        assert_eq!(
            prefix
                .entries()
                .map(|entry| entry.reference)
                .collect::<Vec<_>>(),
            [5, 9]
        );
        // A retained entry whose parent was removed becomes a root in the incomplete view.
        prefix.validate_topology(|| false).unwrap();
        assert!(prefix.entry(u64::MAX).is_none());
        assert_eq!(
            index
                .persisted_snapshot(0)
                .entries()
                .next()
                .unwrap()
                .reference,
            5
        );
        assert_eq!(index.snapshot().len(), 3);
        assert_eq!(index.entry(u64::MAX).unwrap().name, "later");
        assert_eq!(index.memory_breakdown(), before);
    }

    #[test]
    fn incremental_memory_matches_full_measurement_after_mutations_and_clones() {
        use crate::mft_journal::{MftChangeKindV2, MftChangeV2};
        let mut index = budget_fixture(128);
        for ordinal in 0..256 {
            let reference = 3 + ordinal % 126;
            let change = MftChangeV2 {
                kind: if ordinal % 5 == 0 {
                    MftChangeKindV2::Delete
                } else {
                    MftChangeKindV2::Upsert
                },
                reference,
                parent_reference: if ordinal % 3 == 0 { 1 } else { 2 },
                name: "n".repeat((1 + ordinal % 80) as usize),
                logical_bytes: 0,
                allocated_bytes: 0,
                is_directory: false,
                reason: 0,
            };
            index.apply_change(&change).unwrap();
            assert_eq!(index.memory_breakdown(), index.measure_memory());
        }
        let cloned = index.clone();
        assert_eq!(cloned.memory_breakdown(), cloned.measure_memory());
        index.trim_file_data_to_bytes(64);
        assert_eq!(index.memory_breakdown(), index.measure_memory());
        index.trim_volume_index_to_bytes(4096);
        assert_eq!(index.memory_breakdown(), index.measure_memory());
    }

    #[test]
    fn filename_arena_compacts_renames_and_keeps_live_utf8_names() {
        use crate::mft_journal::{MftChangeKindV2, MftChangeV2};
        let mut index = budget_fixture(12);
        let survivor = index.entry(3).unwrap().name.to_owned();
        let mut change = MftChangeV2 {
            kind: MftChangeKindV2::Upsert,
            reference: 2,
            parent_reference: 1,
            name: String::new(),
            logical_bytes: 42,
            allocated_bytes: 4096,
            is_directory: false,
            reason: 0,
        };
        let long_name = "檔".repeat(400);
        for revision in 0..1800 {
            change.name = format!("{long_name}{revision}");
            index.apply_change(&change).unwrap();
        }
        assert_eq!(index.entry(2).unwrap().name, change.name);
        assert_eq!(index.entry(3).unwrap().name, survivor);
        assert!(index.names.len() < 1024 * 1024);
        let before = index.memory_breakdown();
        index.apply_change(&change).unwrap();
        assert_eq!(index.memory_breakdown(), before);
        let mut cloned = index.clone();
        assert!(cloned.trim_file_data_to_bytes(64));
        assert!(cloned.memory_breakdown().file_data_bytes <= 64);
        assert!(cloned.entry(1).unwrap().is_directory);
        assert!(!cloned.entry(2).unwrap().is_directory);
        assert_eq!(index.entry(2).unwrap().name, change.name);
    }

    #[test]
    fn packed_name_kind_keeps_complete_ranges_and_record_kind() {
        #[cfg(target_pointer_width = "64")]
        assert_eq!(size_of::<StoredEntry>(), 32);
        for is_directory in [false, true] {
            let mut names = String::new();
            for name in [
                String::new(),
                "é".repeat(511),
                "x".repeat(OUT_OF_LINE_LENGTH),
                "家".repeat(400),
            ] {
                let range = append_name(&mut names, &name);
                let stored = StoredName::new(range, is_directory);
                assert_eq!(stored.range(&names), range);
                assert_eq!(read_name(&names, range), name);
                assert_eq!(stored.is_directory(), is_directory);
            }
            let range = NameRange {
                start: NAME_OFFSET_MASK as usize,
                len: 1022,
            };
            assert_eq!(StoredName::new(range, is_directory).range(""), range);
        }
    }

    #[test]
    fn large_volume_trim_keeps_budget_accounting_and_child_links_consistent() {
        let mut index = budget_fixture(20_000);
        let started = std::time::Instant::now();
        assert!(index.trim_volume_index_to_bytes(300_000));
        assert!(index.memory_breakdown().volume_index_bytes <= 300_000);
        assert!(index.entries.contains_key(&1));
        assert!(
            index
                .children
                .values()
                .flatten()
                .all(|reference| index.entries.contains_key(reference))
        );
        index.validate_topology().unwrap();
        println!("20,000-record budget trim: {:?}", started.elapsed());
    }

    #[test]
    fn sqlite_admission_uses_topology_layout_instead_of_a_one_kibibyte_row_guess() {
        let available = 404 * 1024 * 1024;
        let maximum = maximum_entries_for_volume_budget(available);

        // A real multi-million-entry volume can fit this topology budget. The
        // former `bytes / 1024` guess admitted fewer than 414k rows and kept
        // such a foreground volume permanently partial despite ample memory.
        assert!(maximum >= 2_261_604);
        assert!(maximum < available);
    }

    #[test]
    #[ignore = "requires an explicitly selected real NTFS volume"]
    fn real_large_volume_fits_structure_derived_topology_and_name_budgets() {
        let root = std::env::var_os("SUPEREXPLORER_REAL_MFT_VOLUME")
            .map(std::path::PathBuf::from)
            .expect("SUPEREXPLORER_REAL_MFT_VOLUME must name an NTFS root");
        let (index, diagnostics) =
            read_volume_index_bounded(&root, 1_024 * 1024 * 1024, 256 * 1024 * 1024, || false)
                .expect("bounded real-volume scan");
        assert!(!diagnostics.volume_limit_hit);
        assert!(!diagnostics.file_limit_hit);
        assert_eq!(diagnostics.scanned_entries, index.entries.len());
        assert!(!index.entries.is_empty());
        let memory = index.memory_breakdown();
        assert!(memory.volume_index_bytes <= 1_024 * 1024 * 1024);
        assert!(memory.file_data_bytes <= 256 * 1024 * 1024);
    }

    #[test]
    fn independent_structure_trims_do_not_clear_unrelated_store() {
        let original = budget_fixture(512);
        let mut file_trimmed = original.clone();
        let topology_before = file_trimmed.memory_breakdown().volume_index_bytes;
        assert!(file_trimmed.trim_file_data_to_bytes(64));
        assert!(file_trimmed.memory_breakdown().file_data_bytes <= 64);
        assert_eq!(
            file_trimmed.memory_breakdown().volume_index_bytes,
            topology_before
        );

        let mut aggregate = MftAggregateIndexV1::build(&original, 8).unwrap();
        assert!(aggregate.trim_to_bytes(256));
        assert!(aggregate.estimated_resident_bytes() <= 256 || aggregate.totals.len() == 1);
        assert_eq!(original.entries.len(), 512);
    }

    #[test]
    fn subtree_aggregate_is_exact_without_building_the_whole_volume_and_is_bounded() {
        let index = budget_fixture(4);
        let aggregate = index.aggregate_subtree_bounded(1, 4, || false).unwrap();
        assert_eq!(aggregate.logical_bytes, 9);
        assert_eq!(aggregate.allocated_bytes, 9);
        assert_eq!(aggregate.file_count, 3);
        assert_eq!(aggregate.directory_count, 1);
        assert!(
            index
                .aggregate_subtree_bounded(1, 2, || false)
                .unwrap_err()
                .contains("interactive bound")
        );
    }

    #[test]
    fn snapshot_builder_counts_rooted_records_and_rejects_disconnected_cycles() {
        let entry = |reference, parent_reference| MftEntryV1 {
            reference,
            parent_reference,
            name: "entry",
            logical_bytes: 0,
            allocated_bytes: 0,
            is_directory: true,
        };
        let mut forest = MftIndexBuilder::default();
        for edge in [entry(1, 1), entry(2, 1), entry(3, 99), entry(4, 3)] {
            forest.push(edge).unwrap();
        }
        assert!(forest.push(entry(2, 3)).is_err());
        assert_eq!(forest.finish(|| false).unwrap().entries().len(), 4);

        let mut cyclic = MftIndexBuilder::default();
        for edge in [entry(1, 1), entry(2, 3), entry(3, 2), entry(4, 3)] {
            cyclic.push(edge).unwrap();
        }
        assert!(
            cyclic
                .finish(|| false)
                .unwrap_err()
                .contains("disconnected cycle")
        );
    }

    #[test]
    fn owned_index_rejects_a_reference_that_differs_from_its_key() {
        let reference = u64::MAX - 1;
        let entry = MftEntryV1 {
            reference,
            parent_reference: reference,
            name: "資料".to_owned(),
            logical_bytes: 0,
            allocated_bytes: 0,
            is_directory: true,
        };
        let index =
            MftIndexV1::try_from_entries(BTreeMap::from([(reference, entry.clone())])).unwrap();
        assert_eq!(index.entry(reference), Some(entry.as_view()));
        assert!(
            MftIndexV1::try_from_entries(BTreeMap::from([(reference - 1, entry)]))
                .unwrap_err()
                .contains("index key")
        );
    }

    #[test]
    fn persisted_topology_rejects_cycles_and_projection_is_bounded() {
        let cyclic = BTreeMap::from([
            (
                1,
                MftEntryV1 {
                    reference: 1,
                    parent_reference: 2,
                    name: "one".into(),
                    logical_bytes: 0,
                    allocated_bytes: 0,
                    is_directory: true,
                },
            ),
            (
                2,
                MftEntryV1 {
                    reference: 2,
                    parent_reference: 1,
                    name: "two".into(),
                    logical_bytes: 0,
                    allocated_bytes: 0,
                    is_directory: true,
                },
            ),
        ]);
        assert!(MftIndexV1::try_from_entries(cyclic).is_err());

        let mut unchecked = MftIndexV1::from_entries(BTreeMap::new());
        let fixture = budget_fixture(2);
        unchecked.entries = fixture.entries;
        unchecked.names = fixture.names;
        unchecked.children = BTreeMap::from([(1, vec![2]), (2, vec![1])]);
        assert!(unchecked.project_subtree(1, 10, || false).is_err());
    }

    #[test]
    fn parses_resident_unnamed_data_size() {
        let mut record = vec![0_u8; 96];
        record[0..4].copy_from_slice(b"FILE");
        record[20..22].copy_from_slice(&48_u16.to_le_bytes());
        record[48..52].copy_from_slice(&0x80_u32.to_le_bytes());
        record[52..56].copy_from_slice(&32_u32.to_le_bytes());
        record[64..68].copy_from_slice(&1234_u32.to_le_bytes());
        record[80..84].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(parse_unnamed_data_sizes(&record), Some((1234, 1234)));
    }

    #[test]
    fn parses_nonresident_unnamed_data_sizes() {
        let mut record = vec![0_u8; 128];
        record[0..4].copy_from_slice(b"FILE");
        record[20..22].copy_from_slice(&48_u16.to_le_bytes());
        record[48..52].copy_from_slice(&0x80_u32.to_le_bytes());
        record[52..56].copy_from_slice(&72_u32.to_le_bytes());
        record[56] = 1;
        record[88..96].copy_from_slice(&8192_u64.to_le_bytes());
        record[96..104].copy_from_slice(&5000_u64.to_le_bytes());
        record[120..124].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(parse_unnamed_data_sizes(&record), Some((5000, 8192)));
    }

    #[test]
    fn opt_in_volume_smoke_reads_mft_index() {
        let Ok(root) = std::env::var("SUPEREXPLORER_MFT_TEST_ROOT") else {
            return;
        };
        let index = read_volume_index(Path::new(&root), || false)
            .unwrap_or_else(|error| panic!("MFT smoke failed for {root}: {error}"));
        assert!(!index.entries.is_empty());
        let reference = file_reference_number(Path::new(&root)).unwrap();
        assert!(index.entries.contains_key(&reference));
    }

    #[test]
    fn opt_in_service_index_builds_requested_aggregate() {
        let Ok(root) = std::env::var("SUPEREXPLORER_MFT_TEST_ROOT") else {
            return;
        };
        let letter = root.chars().next().unwrap().to_ascii_uppercase();
        let path = crate::mft_index_cache_root().join(format!("{letter}.semftidx"));
        let index = read_index(&path).unwrap();
        let aggregate = MftAggregateIndexV1::build(&index, 8).unwrap();
        let estimated_bytes = index
            .estimated_resident_bytes()
            .saturating_add(aggregate.estimated_resident_bytes());
        println!(
            "MFT BTree cache estimate: records={} bytes={estimated_bytes}",
            index.entries.len()
        );
        assert!(
            estimated_bytes <= 512 * 1024 * 1024,
            "real volume aggregate must fit the configured 512 MiB cache"
        );
        let reference = file_reference_number(Path::new(&root)).unwrap();
        assert!(
            aggregate.get(reference).is_some(),
            "requested FRN {reference} is absent from {} MFT records",
            index.entries.len()
        );
    }

    #[test]
    fn opt_in_service_index_covers_visible_child_directories() {
        let Ok(root) = std::env::var("SUPEREXPLORER_MFT_TEST_PARENT") else {
            return;
        };
        let letter = root.chars().next().unwrap().to_ascii_uppercase();
        let path = crate::mft_index_cache_root().join(format!("{letter}.semftidx"));
        let index = read_index(&path).unwrap();
        let aggregate = MftAggregateIndexV1::build(&index, 8).unwrap();
        let missing = std::fs::read_dir(&root)
            .unwrap()
            .flatten()
            .filter(|entry| {
                use std::os::windows::fs::MetadataExt as _;
                entry.metadata().is_ok_and(|metadata| {
                    metadata.is_dir() && metadata.file_attributes() & (0x2 | 0x4) == 0
                })
            })
            .filter(|entry| {
                file_reference_number(&entry.path())
                    .ok()
                    .is_none_or(|reference| aggregate.get(reference).is_none())
            })
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert!(missing.is_empty(), "MFT aggregate missing: {missing:?}");
    }

    #[test]
    fn helper_index_round_trips_without_overwriting() {
        let path = std::env::temp_dir().join(format!(
            "superexplorer-mft-test-{}-{}.idx",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let entry = MftEntryV1 {
            reference: 42,
            parent_reference: 5,
            name: "資料夾".to_owned(),
            logical_bytes: 123,
            allocated_bytes: 4096,
            is_directory: false,
        };
        let index = MftIndexV1::from_entries(BTreeMap::from([(entry.reference, entry.clone())]));
        write_index(&path, &index).unwrap();
        assert!(
            write_index(&path, &index).is_err(),
            "helper output cannot overwrite a file"
        );
        let restored = read_index(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        assert_eq!(restored.entry(42), Some(entry.as_view()));
    }

    #[test]
    fn projection_rejects_truncation_instead_of_publishing_incomplete_zero() {
        let root = MftEntryV1 {
            reference: 1,
            parent_reference: 1,
            name: "root".to_owned(),
            logical_bytes: 0,
            allocated_bytes: 0,
            is_directory: true,
        };
        let file = MftEntryV1 {
            reference: 2,
            parent_reference: 1,
            name: "data.bin".to_owned(),
            logical_bytes: 4096,
            allocated_bytes: 4096,
            is_directory: false,
        };
        let index = MftIndexV1::from_entries(BTreeMap::from([(1, root), (2, file)]));

        let error = index.project_subtree(1, 1, || false).unwrap_err();
        assert!(error.contains("complete-subtree node limit"));
    }

    #[test]
    fn aggregate_index_reuses_exact_totals_and_never_exceeds_eight_workers() {
        let mut entries = BTreeMap::new();
        let root = MftEntryV1 {
            reference: 1,
            parent_reference: 1,
            name: "root".to_owned(),
            logical_bytes: 0,
            allocated_bytes: 0,
            is_directory: true,
        };
        entries.insert(1, root);
        for directory in 2_u64..=17 {
            entries.insert(
                directory,
                MftEntryV1 {
                    reference: directory,
                    parent_reference: 1,
                    name: format!("d{directory}"),
                    logical_bytes: 0,
                    allocated_bytes: 0,
                    is_directory: true,
                },
            );
            let file = directory + 100;
            entries.insert(
                file,
                MftEntryV1 {
                    reference: file,
                    parent_reference: directory,
                    name: format!("f{file}"),
                    logical_bytes: directory,
                    allocated_bytes: directory * 2,
                    is_directory: false,
                },
            );
        }
        let index = MftIndexV1::from_entries(entries);
        let aggregates = MftAggregateIndexV1::build(&index, 64).unwrap();
        assert_eq!(aggregates.worker_count(), 8);
        assert_eq!(aggregates.get(2).unwrap().logical_bytes, 2);
        assert_eq!(aggregates.get(2).unwrap().file_count, 1);
        assert_eq!(
            aggregates.get(1).unwrap().logical_bytes,
            (2_u64..=17).sum::<u64>()
        );
        assert_eq!(aggregates.get(1).unwrap().directory_count, 17);
    }

    #[test]
    fn delta_move_reports_old_and_new_ancestor_chains() {
        let mut index = MftIndexV1::from_entries(BTreeMap::from([
            (
                1,
                MftEntryV1 {
                    reference: 1,
                    parent_reference: 1,
                    name: "root".into(),
                    logical_bytes: 0,
                    allocated_bytes: 0,
                    is_directory: true,
                },
            ),
            (
                2,
                MftEntryV1 {
                    reference: 2,
                    parent_reference: 1,
                    name: "old".into(),
                    logical_bytes: 0,
                    allocated_bytes: 0,
                    is_directory: true,
                },
            ),
            (
                3,
                MftEntryV1 {
                    reference: 3,
                    parent_reference: 1,
                    name: "new".into(),
                    logical_bytes: 0,
                    allocated_bytes: 0,
                    is_directory: true,
                },
            ),
            (
                4,
                MftEntryV1 {
                    reference: 4,
                    parent_reference: 2,
                    name: "file".into(),
                    logical_bytes: 1,
                    allocated_bytes: 1,
                    is_directory: false,
                },
            ),
        ]));
        let affected = index
            .apply_change(&crate::mft_journal::MftChangeV2 {
                kind: crate::mft_journal::MftChangeKindV2::Upsert,
                reference: 4,
                parent_reference: 3,
                name: "renamed".into(),
                logical_bytes: 9,
                allocated_bytes: 16,
                is_directory: false,
                reason: 0,
            })
            .unwrap();
        assert_eq!(affected, vec![1, 2, 3, 4]);
        assert!(!index.children[&2].contains(&4));
        assert!(index.children[&3].contains(&4));
        assert_eq!(index.entries[&4].logical_bytes, 9);
    }

    #[test]
    fn delta_mutation_matrix_updates_affected_aggregates_and_retains_unrelated_topology() {
        use crate::mft_journal::{MftChangeKindV2, MftChangeV2};

        let entry =
            |reference, parent_reference, name: &str, logical_bytes, is_directory| MftEntryV1 {
                reference,
                parent_reference,
                name: name.into(),
                logical_bytes,
                allocated_bytes: logical_bytes,
                is_directory,
            };
        let mut index = MftIndexV1::from_entries(BTreeMap::from([
            (1, entry(1, 1, "root", 0, true)),
            (2, entry(2, 1, "old", 0, true)),
            (3, entry(3, 1, "new", 0, true)),
            (4, entry(4, 2, "payload.bin", 10, false)),
            (5, entry(5, 3, "unrelated.bin", 7, false)),
        ]));
        let change = |kind, reference, parent_reference, name: &str, logical_bytes| MftChangeV2 {
            kind,
            reference,
            parent_reference,
            name: name.into(),
            logical_bytes,
            allocated_bytes: logical_bytes,
            is_directory: false,
            reason: 0,
        };
        let totals = |index: &MftIndexV1| MftAggregateIndexV1::build(index, 1).unwrap();

        index
            .apply_change(&change(MftChangeKindV2::Upsert, 4, 2, "payload.bin", 20))
            .unwrap();
        assert_eq!(totals(&index).get(2).unwrap().logical_bytes, 20); // grow
        assert_eq!(totals(&index).get(3).unwrap().logical_bytes, 7); // unrelated retained

        index
            .apply_change(&change(MftChangeKindV2::Upsert, 4, 2, "payload.bin", 3))
            .unwrap();
        assert_eq!(totals(&index).get(2).unwrap().logical_bytes, 3); // truncate/overwrite

        index
            .apply_change(&change(MftChangeKindV2::Upsert, 6, 2, "created.bin", 5))
            .unwrap();
        assert_eq!(totals(&index).get(2).unwrap().logical_bytes, 8); // create
        index
            .apply_change(&change(MftChangeKindV2::Delete, 6, 2, "created.bin", 0))
            .unwrap();
        assert_eq!(totals(&index).get(2).unwrap().logical_bytes, 3); // delete

        index
            .apply_change(&change(MftChangeKindV2::Upsert, 4, 2, "renamed.bin", 3))
            .unwrap();
        assert_eq!(index.entry(4).unwrap().name, "renamed.bin"); // same-parent rename
        assert_eq!(totals(&index).get(2).unwrap().logical_bytes, 3);

        index
            .apply_change(&change(MftChangeKindV2::Upsert, 4, 3, "moved.bin", 3))
            .unwrap();
        assert_eq!(totals(&index).get(2).unwrap().logical_bytes, 0); // old ancestry
        assert_eq!(totals(&index).get(3).unwrap().logical_bytes, 10); // new ancestry

        index
            .apply_change(&change(MftChangeKindV2::Upsert, 7, 3, "hard-link.bin", 3))
            .unwrap();
        let linked = totals(&index);
        assert_eq!(linked.get(3).unwrap().logical_bytes, 13);
        assert_eq!(linked.get(3).unwrap().file_count, 3); // each directory entry counts

        let entries_before = index.entries.clone();
        let children_before = index.children.clone();
        assert!(
            index
                .apply_change(&change(MftChangeKindV2::Invalidate, 4, 3, "ambiguous", 0))
                .is_err()
        );
        assert_eq!(index.entries, entries_before);
        assert_eq!(index.children, children_before); // recovery request is all-or-nothing
        assert_eq!(index.entries[&5].logical_bytes, 7); // unrelated cache input retained
    }
}
