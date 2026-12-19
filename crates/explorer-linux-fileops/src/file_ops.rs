//! `ExecuteFileOperation` engine for local Linux paths.
//!
//! Semantics follow the Windows `IFileOperation` adapter: one `OperationProgress` with
//! `Preparing`, throttled `Transferring` updates carrying item and byte counts (the UI derives
//! the speed from `completed_bytes`), a `Finalizing` update, then exactly one terminal. Conflicts
//! honor `ConflictDecision` (Skip/Replace/KeepBoth; `Prompt` asks a [`ConflictResolver`]),
//! folders merge on Replace, Move uses `rename(2)` on the same filesystem and copy + delete
//! across filesystems. Copies keep permission bits, access/modification times and symlinks
//! (never followed); file data goes through `copy_file_range(2)` so btrfs/XFS can reflink.
//! Cancellation is checked between chunks and removes the partially written file.

use std::{
    collections::HashSet,
    ffi::{OsStr, OsString},
    fs::{self, File, FileTimes},
    io::{self, Read as _, Write as _},
    os::{
        fd::AsRawFd as _,
        unix::{
            ffi::OsStrExt as _,
            fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _},
        },
    },
    path::{Path, PathBuf},
    sync::mpsc::SyncSender,
    time::{Duration, Instant, SystemTime},
};

use explorer_common::{ExplorerError, ExplorerErrorKind};
use explorer_model::{
    CancellationToken, ConflictDecision, ExplorerEvent, FileOperationKind, FileOperationRequest,
    ItemDescriptor, LocationDescriptor, OperationItemOutcome, OperationItemResult,
    OperationProgress, OperationTerminal, RequestContext, ShellNewItemRecipe,
    TransferProgressPhase,
};

use crate::{
    error::{cancelled, input, io_error},
    trash::Trash,
};

const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);
const COPY_CHUNK: usize = 4 * 1024 * 1024;
const PART_SUFFIX: &str = ".superexplorer-part";

/// One name collision encountered while copying or moving.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Conflict {
    pub source: PathBuf,
    pub destination: PathBuf,
    pub source_is_dir: bool,
    pub destination_is_dir: bool,
}

/// Answer to a [`Conflict`]. `Replace` merges when both sides are folders.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConflictResolution {
    Replace,
    Skip,
    KeepBoth,
    Cancel,
}

/// Decides `ConflictDecision::Prompt` collisions. Implementations may show a dialog and
/// remember an "apply to all" choice internally.
pub trait ConflictResolver {
    fn resolve(&mut self, conflict: &Conflict) -> ConflictResolution;
}

/// Non-interactive `Prompt` policy: folders merge (as Windows' default answer), files are kept
/// side by side so nothing is overwritten without an explicit choice.
#[derive(Clone, Copy, Debug, Default)]
pub struct NonDestructiveResolver;

impl ConflictResolver for NonDestructiveResolver {
    fn resolve(&mut self, conflict: &Conflict) -> ConflictResolution {
        if conflict.source_is_dir && conflict.destination_is_dir {
            ConflictResolution::Replace
        } else {
            ConflictResolution::KeepBoth
        }
    }
}

/// Runs one request and publishes progress as `ExplorerEvent::OperationProgress`.
///
/// # Errors
///
/// Returns the failure of a single-item operation, or a validation error. Multi-item failures
/// are reported as `OperationTerminal::Partial`.
pub fn execute_with_events(
    context: &RequestContext,
    request: &FileOperationRequest,
    events: &SyncSender<ExplorerEvent>,
    resolver: &mut dyn ConflictResolver,
    trash: &Trash,
) -> Result<OperationTerminal, ExplorerError> {
    let mut sink = |progress: OperationProgress| {
        let _ = events.try_send(ExplorerEvent::OperationProgress {
            context: context.clone(),
            progress,
        });
    };
    execute(context, request, &mut sink, resolver, trash)
}

/// Runs one request. See the module documentation for the event contract.
///
/// # Errors
///
/// Same as [`execute_with_events`].
pub fn execute(
    context: &RequestContext,
    request: &FileOperationRequest,
    sink: &mut dyn FnMut(OperationProgress),
    resolver: &mut dyn ConflictResolver,
    trash: &Trash,
) -> Result<OperationTerminal, ExplorerError> {
    if context.cancellation.is_cancelled() {
        return Ok(OperationTerminal::Cancelled);
    }
    validate_request(request)?;
    let mut engine = Engine {
        cancel: context.cancellation.clone(),
        decision: request.flags.conflict,
        resolver,
        reporter: Reporter::new(sink),
    };
    let outcomes = match engine.run(&request.kind, trash) {
        Ok(outcomes) => outcomes,
        Err(Interrupted::Cancelled) => return Ok(OperationTerminal::Cancelled),
        Err(Interrupted::Failed(error)) => return Err(error),
    };
    if engine.cancel.is_cancelled()
        || outcomes
            .iter()
            .any(|outcome| outcome.result == OperationItemResult::Cancelled)
    {
        return Ok(OperationTerminal::Cancelled);
    }
    engine.reporter.phase = TransferProgressPhase::Finalizing;
    engine.reporter.emit();
    if outcomes
        .iter()
        .all(|outcome| outcome.result == OperationItemResult::Succeeded)
    {
        return Ok(OperationTerminal::Finished);
    }
    if let [single] = outcomes.as_slice()
        && let OperationItemResult::Failed(error) = &single.result
    {
        return Err(error.clone());
    }
    Ok(OperationTerminal::Partial { outcomes })
}

enum Interrupted {
    Cancelled,
    Failed(ExplorerError),
}

impl From<ExplorerError> for Interrupted {
    fn from(error: ExplorerError) -> Self {
        if error.kind == ExplorerErrorKind::Cancellation {
            Self::Cancelled
        } else {
            Self::Failed(error)
        }
    }
}

struct Reporter<'a> {
    sink: &'a mut dyn FnMut(OperationProgress),
    phase: TransferProgressPhase,
    total_items: usize,
    completed_items: usize,
    total_bytes: Option<u64>,
    completed_bytes: u64,
    current_item: Option<String>,
    last_emit: Option<Instant>,
}

impl<'a> Reporter<'a> {
    fn new(sink: &'a mut dyn FnMut(OperationProgress)) -> Self {
        Self {
            sink,
            phase: TransferProgressPhase::Preparing,
            total_items: 0,
            completed_items: 0,
            total_bytes: None,
            completed_bytes: 0,
            current_item: None,
            last_emit: None,
        }
    }

    fn emit(&mut self) {
        self.last_emit = Some(Instant::now());
        (self.sink)(OperationProgress {
            completed_items: self.completed_items,
            total_items: self.total_items,
            completed_bytes: self.completed_bytes,
            total_bytes: self.total_bytes,
            phase: self.phase,
            current_item: self.current_item.clone(),
        });
    }

    fn maybe_emit(&mut self) {
        if self
            .last_emit
            .is_none_or(|last| last.elapsed() >= PROGRESS_INTERVAL)
        {
            self.emit();
        }
    }

    fn add_bytes(&mut self, bytes: u64) {
        let first_bytes = self.completed_bytes == 0;
        self.completed_bytes = self.completed_bytes.saturating_add(bytes);
        // The first data chunk is always published so the transfer center leaves "preparing".
        if first_bytes {
            self.emit();
        } else {
            self.maybe_emit();
        }
    }

    fn start_item(&mut self, path: &Path) {
        self.current_item = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned());
        self.maybe_emit();
    }

    fn finish_item(&mut self, completed_bytes_target: u64) {
        self.completed_items += 1;
        // Skips, renames and merges finish an item without streaming its bytes.
        self.completed_bytes = self.completed_bytes.max(completed_bytes_target);
        self.maybe_emit();
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Mode {
    Copy,
    Move,
}

/// Per top-level item bookkeeping: the first nested failure and whether anything landed.
#[derive(Default)]
struct ItemState {
    error: Option<ExplorerError>,
    changed: bool,
}

struct Engine<'a, 'b> {
    cancel: CancellationToken,
    decision: ConflictDecision,
    resolver: &'a mut dyn ConflictResolver,
    reporter: Reporter<'b>,
}

impl Engine<'_, '_> {
    fn check_cancel(&self) -> Result<(), ExplorerError> {
        if self.cancel.is_cancelled() {
            Err(cancelled("file operation"))
        } else {
            Ok(())
        }
    }

    fn run(
        &mut self,
        kind: &FileOperationKind,
        trash: &Trash,
    ) -> Result<Vec<OperationItemOutcome>, Interrupted> {
        match kind {
            FileOperationKind::Copy { items, destination } => {
                self.transfer(items, destination, Mode::Copy)
            }
            FileOperationKind::Move { items, destination } => {
                self.transfer(items, destination, Mode::Move)
            }
            FileOperationKind::RecycleDelete { items } => {
                Ok(self.per_item(items, None, |engine, path| {
                    engine.check_cancel()?;
                    trash.trash(path).map(|_| ())
                }))
            }
            FileOperationKind::PermanentDelete { items, .. } => {
                Ok(self.per_item(items, None, Engine::remove_tree))
            }
            FileOperationKind::CreateShortcut { items, destination } => {
                let destination = destination
                    .as_ref()
                    .map(|location| {
                        location.path().ok_or_else(|| {
                            input(
                                "create link",
                                "無法在這裡建立連結。",
                                "shortcut destination is not a local folder",
                            )
                        })
                    })
                    .transpose()?;
                Ok(self.per_item(items, None, |_, path| {
                    create_link(path, destination).map(|_| ())
                }))
            }
            FileOperationKind::Rename { item, new_name } => {
                let decision = self.decision;
                Ok(self.per_item(std::slice::from_ref(item), None, |_, path| {
                    rename_item(path, new_name, decision).map(|_| ())
                }))
            }
            FileOperationKind::SetUnixMode { item, mode } => {
                Ok(self.per_item(std::slice::from_ref(item), None, |_, path| {
                    fs::set_permissions(path, fs::Permissions::from_mode(mode & 0o7777))
                        .map_err(|error| io_error("change permissions", path, &error))
                }))
            }
            FileOperationKind::CreateFolder { parent, name } => {
                self.create(parent, name, &ShellNewItemRecipe::Folder)
            }
            FileOperationKind::CreateItem {
                parent,
                name,
                recipe,
            } => self.create(parent, name, recipe),
        }
    }

    fn create(
        &mut self,
        parent: &LocationDescriptor,
        name: &str,
        recipe: &ShellNewItemRecipe,
    ) -> Result<Vec<OperationItemOutcome>, Interrupted> {
        let parent_path = local_path(parent, "create item")?;
        self.reporter.total_items = 1;
        self.reporter.emit();
        let target = parent_path.join(name);
        let exists = fs::symlink_metadata(&target).is_ok();
        let result = if exists && self.decision == ConflictDecision::Skip {
            OperationItemResult::Skipped
        } else {
            let target = if exists && self.decision == ConflictDecision::KeepBoth {
                unique_sibling(&target)
            } else {
                target
            };
            match create_new_item(&target, recipe) {
                Ok(()) => OperationItemResult::Succeeded,
                Err(error) => OperationItemResult::Failed(error),
            }
        };
        self.reporter.finish_item(0);
        Ok(vec![OperationItemOutcome {
            item: None,
            destination: Some(parent.clone()),
            result,
        }])
    }

    /// Runs `action` for each item and records one outcome per item.
    fn per_item(
        &mut self,
        items: &[ItemDescriptor],
        destination: Option<&LocationDescriptor>,
        mut action: impl FnMut(&mut Self, &Path) -> Result<(), ExplorerError>,
    ) -> Vec<OperationItemOutcome> {
        self.reporter.total_items = items.len();
        self.reporter.emit();
        self.reporter.phase = TransferProgressPhase::Transferring;
        let mut outcomes = Vec::with_capacity(items.len());
        for item in items {
            if self.cancel.is_cancelled() {
                outcomes.push(outcome(item, destination, OperationItemResult::Cancelled));
                continue;
            }
            let result = match item.location.path() {
                Some(path) => {
                    self.reporter.start_item(path);
                    match action(self, path) {
                        Ok(()) => OperationItemResult::Succeeded,
                        Err(error) if error.kind == ExplorerErrorKind::Cancellation => {
                            OperationItemResult::Cancelled
                        }
                        Err(error) => OperationItemResult::Failed(error),
                    }
                }
                None => OperationItemResult::Failed(not_local("file operation")),
            };
            self.reporter.finish_item(0);
            outcomes.push(outcome(item, destination, result));
        }
        outcomes
    }

    fn transfer(
        &mut self,
        items: &[ItemDescriptor],
        destination: &LocationDescriptor,
        mode: Mode,
    ) -> Result<Vec<OperationItemOutcome>, Interrupted> {
        let destination_dir = local_path(destination, "transfer items")?;
        self.reporter.total_items = items.len();
        self.reporter.emit();

        // Preparing: measure every top-level item once so progress has a byte total.
        let mut sizes = Vec::with_capacity(items.len());
        let mut total = 0_u64;
        for item in items {
            let size = match item.location.path() {
                Some(path) if !(mode == Mode::Move && same_device(path, &destination_dir)) => {
                    self.tree_size(path)?
                }
                _ => 0,
            };
            sizes.push(size);
            total = total.saturating_add(size);
        }
        self.reporter.total_bytes = Some(total);
        self.reporter.phase = TransferProgressPhase::Transferring;
        self.reporter.emit();

        let mut reserved = HashSet::new();
        let mut outcomes = Vec::with_capacity(items.len());
        let mut bytes_done = 0_u64;
        for (item, size) in items.iter().zip(sizes) {
            bytes_done = bytes_done.saturating_add(size);
            if self.cancel.is_cancelled() {
                outcomes.push(outcome(
                    item,
                    Some(destination),
                    OperationItemResult::Cancelled,
                ));
                continue;
            }
            let result = match item.location.path() {
                Some(source) => {
                    self.reporter.start_item(source);
                    self.transfer_top(source, &destination_dir, mode, &mut reserved)
                }
                None => OperationItemResult::Failed(not_local("transfer items")),
            };
            self.reporter.finish_item(bytes_done);
            outcomes.push(outcome(item, Some(destination), result));
        }
        Ok(outcomes)
    }

    fn transfer_top(
        &mut self,
        source: &Path,
        destination_dir: &Path,
        mode: Mode,
        reserved: &mut HashSet<OsString>,
    ) -> OperationItemResult {
        let Some(name) = source.file_name() else {
            return OperationItemResult::Failed(input(
                "transfer items",
                "無法複製或移動根目錄。",
                format!("source has no file name: {}", source.display()),
            ));
        };
        if let Err(error) = fs::symlink_metadata(source) {
            return OperationItemResult::Failed(io_error("transfer items", source, &error));
        }
        if destination_dir.starts_with(source) {
            return OperationItemResult::Failed(input(
                "transfer items",
                "目的資料夾是來源資料夾的子資料夾。",
                format!(
                    "{} is inside {}",
                    destination_dir.display(),
                    source.display()
                ),
            ));
        }
        let mut target = destination_dir.join(name);
        let same_item = is_same_file(source, &target);
        if same_item {
            if mode == Mode::Move {
                return OperationItemResult::Succeeded;
            }
            // Copy into the source's own folder always creates a numbered sibling.
            target = unique_sibling_reserved(&target, reserved);
        } else if self.decision == ConflictDecision::KeepBoth
            && (fs::symlink_metadata(&target).is_ok() || reserved.contains(name))
        {
            target = unique_sibling_reserved(&target, reserved);
        }
        reserved.insert(target.file_name().unwrap_or(name).to_os_string());

        let mut state = ItemState::default();
        let placed = self.place(source, &target, mode, &mut state);
        match placed {
            Err(error) if error.kind == ExplorerErrorKind::Cancellation => {
                OperationItemResult::Cancelled
            }
            Err(error) => OperationItemResult::Failed(error),
            Ok(Placed::Skipped) if state.error.is_none() => OperationItemResult::Skipped,
            Ok(_) => match state.error {
                None => OperationItemResult::Succeeded,
                Some(error) if state.changed => OperationItemResult::Partial(error),
                Some(error) => OperationItemResult::Failed(error),
            },
        }
    }

    fn decide(
        &mut self,
        source: &Path,
        destination: &Path,
        destination_is_dir: bool,
    ) -> ConflictResolution {
        let source_is_dir = fs::symlink_metadata(source).is_ok_and(|metadata| metadata.is_dir());
        match self.decision {
            ConflictDecision::Replace => ConflictResolution::Replace,
            ConflictDecision::Skip => ConflictResolution::Skip,
            ConflictDecision::KeepBoth => ConflictResolution::KeepBoth,
            ConflictDecision::Prompt => self.resolver.resolve(&Conflict {
                source: source.to_path_buf(),
                destination: destination.to_path_buf(),
                source_is_dir,
                destination_is_dir,
            }),
        }
    }

    /// Copies or moves `source` to exactly `target`, resolving a collision at `target`.
    fn place(
        &mut self,
        source: &Path,
        target: &Path,
        mode: Mode,
        state: &mut ItemState,
    ) -> Result<Placed, ExplorerError> {
        self.check_cancel()?;
        let source_metadata = fs::symlink_metadata(source)
            .map_err(|error| io_error("read source item", source, &error))?;
        let mut target = target.to_path_buf();
        if let Ok(target_metadata) = fs::symlink_metadata(&target) {
            match self.decide(source, &target, target_metadata.is_dir()) {
                ConflictResolution::Cancel => return Err(cancelled("resolve conflict")),
                ConflictResolution::Skip => return Ok(Placed::Skipped),
                ConflictResolution::KeepBoth => target = unique_sibling(&target),
                ConflictResolution::Replace => {
                    if source_metadata.is_dir() && target_metadata.is_dir() {
                        self.merge(source, &target, mode, state)?;
                        return Ok(Placed::Done);
                    }
                    if source_metadata.is_dir() || target_metadata.is_dir() {
                        self.remove_tree(&target)?;
                    }
                    // file→file is replaced atomically by the rename below.
                }
            }
        }
        match mode {
            Mode::Move => match fs::rename(source, &target) {
                Ok(()) => {
                    state.changed = true;
                    Ok(Placed::Done)
                }
                Err(error) if error.kind() == io::ErrorKind::CrossesDevices => {
                    let created = self.copy_entry(source, &target, state);
                    match created {
                        Ok(()) if state.error.is_none() => {
                            self.remove_tree(source)?;
                            Ok(Placed::Done)
                        }
                        Ok(()) => Ok(Placed::Done),
                        Err(error) => {
                            // A cancelled or failed cross-volume move leaves the source intact
                            // and removes the incomplete copy.
                            let _ = remove_tree_quiet(&target);
                            Err(error)
                        }
                    }
                }
                Err(error) => Err(io_error("move item", source, &error)),
            },
            Mode::Copy => {
                self.copy_entry(source, &target, state)?;
                Ok(Placed::Done)
            }
        }
    }

    fn merge(
        &mut self,
        source: &Path,
        target: &Path,
        mode: Mode,
        state: &mut ItemState,
    ) -> Result<(), ExplorerError> {
        let entries =
            fs::read_dir(source).map_err(|error| io_error("read folder", source, &error))?;
        for entry in entries {
            let entry = entry.map_err(|error| io_error("read folder", source, &error))?;
            let child_target = target.join(entry.file_name());
            match self.place(&entry.path(), &child_target, mode, state) {
                Ok(_) => {}
                Err(error) if error.kind == ExplorerErrorKind::Cancellation => return Err(error),
                Err(error) => {
                    state.error.get_or_insert(error);
                }
            }
        }
        if mode == Mode::Move {
            // Skipped children keep the source folder alive; that is expected.
            let _ = fs::remove_dir(source);
        }
        Ok(())
    }

    /// Copies one entry to a free `target`, recursing into folders.
    fn copy_entry(
        &mut self,
        source: &Path,
        target: &Path,
        state: &mut ItemState,
    ) -> Result<(), ExplorerError> {
        self.check_cancel()?;
        let metadata = fs::symlink_metadata(source)
            .map_err(|error| io_error("read source item", source, &error))?;
        let file_type = metadata.file_type();
        if file_type.is_symlink() {
            let link = fs::read_link(source)
                .map_err(|error| io_error("read symbolic link", source, &error))?;
            replace_with(target, |path| std::os::unix::fs::symlink(&link, path))
                .map_err(|error| io_error("create symbolic link", target, &error))?;
            set_symlink_times(target, &metadata);
            preserve_owner(target, &metadata);
            state.changed = true;
            return Ok(());
        }
        if file_type.is_dir() {
            match fs::DirBuilder::new().mode(0o700).create(target) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists && target.is_dir() => {}
                Err(error) => return Err(io_error("create folder", target, &error)),
            }
            state.changed = true;
            let entries =
                fs::read_dir(source).map_err(|error| io_error("read folder", source, &error))?;
            for entry in entries {
                let entry = entry.map_err(|error| io_error("read folder", source, &error))?;
                let child_target = target.join(entry.file_name());
                let result = if fs::symlink_metadata(&child_target).is_ok() {
                    self.place(&entry.path(), &child_target, Mode::Copy, state)
                        .map(|_| ())
                } else {
                    self.copy_entry(&entry.path(), &child_target, state)
                };
                match result {
                    Ok(()) => {}
                    Err(error) if error.kind == ExplorerErrorKind::Cancellation => {
                        return Err(error);
                    }
                    Err(error) => {
                        state.error.get_or_insert(error);
                    }
                }
            }
            // Mode and times last: a read-only folder must stay writable while it is filled,
            // and adding children would bump the copied modification time.
            apply_metadata(target, &metadata);
            return Ok(());
        }
        if file_type.is_file() {
            self.copy_file(source, target, &metadata)?;
            state.changed = true;
            return Ok(());
        }
        Err(ExplorerError::new(
            ExplorerErrorKind::Input,
            "copy item",
            true,
            "不支援複製此種特殊檔案（裝置、FIFO 或 socket）。",
            format!("unsupported file type: {}", source.display()),
        )
        .with_location(source.display().to_string()))
    }

    /// Streams a regular file into `.<name>.superexplorer-part` next to `target`, then renames
    /// it over `target` so a replaced file is never left half-written.
    fn copy_file(
        &mut self,
        source: &Path,
        target: &Path,
        metadata: &fs::Metadata,
    ) -> Result<(), ExplorerError> {
        let part = part_path(target);
        let result = self.copy_file_data(source, &part);
        if let Err(error) = result {
            let _ = fs::remove_file(&part);
            return Err(error);
        }
        apply_metadata(&part, metadata);
        if let Err(error) = fs::rename(&part, target) {
            let _ = fs::remove_file(&part);
            return Err(io_error("finish copy", target, &error));
        }
        Ok(())
    }

    fn copy_file_data(&mut self, source: &Path, part: &Path) -> Result<(), ExplorerError> {
        let mut input =
            File::open(source).map_err(|error| io_error("open source file", source, &error))?;
        let mut output = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(part)
            .map_err(|error| io_error("create destination file", part, &error))?;
        let mut use_copy_range = true;
        let mut buffer = Vec::new();
        loop {
            self.check_cancel()?;
            let copied = if use_copy_range {
                match copy_file_range_chunk(&input, &output) {
                    Ok(copied) => copied,
                    Err(error) if copy_range_unsupported(&error) => {
                        use_copy_range = false;
                        continue;
                    }
                    Err(error) => return Err(io_error("copy file data", source, &error)),
                }
            } else {
                if buffer.is_empty() {
                    buffer = vec![0; 1024 * 1024];
                }
                let read = input
                    .read(&mut buffer)
                    .map_err(|error| io_error("read file", source, &error))?;
                output
                    .write_all(&buffer[..read])
                    .map_err(|error| io_error("write file", part, &error))?;
                read
            };
            if copied == 0 {
                break;
            }
            self.reporter.add_bytes(copied as u64);
        }
        output
            .flush()
            .map_err(|error| io_error("write file", part, &error))
    }

    fn tree_size(&self, path: &Path) -> Result<u64, ExplorerError> {
        self.check_cancel()?;
        let Ok(metadata) = fs::symlink_metadata(path) else {
            return Ok(0);
        };
        if metadata.is_file() {
            return Ok(metadata.len());
        }
        if !metadata.is_dir() {
            return Ok(0);
        }
        let mut total = 0_u64;
        if let Ok(entries) = fs::read_dir(path) {
            for entry in entries.flatten() {
                total = total.saturating_add(self.tree_size(&entry.path())?);
            }
        }
        Ok(total)
    }

    /// Removes a file, symlink or folder tree without following symlinks, checking for
    /// cancellation between entries.
    fn remove_tree(&mut self, path: &Path) -> Result<(), ExplorerError> {
        self.check_cancel()?;
        let metadata =
            fs::symlink_metadata(path).map_err(|error| io_error("delete item", path, &error))?;
        if metadata.is_dir() {
            let entries =
                fs::read_dir(path).map_err(|error| io_error("read folder", path, &error))?;
            for entry in entries {
                let entry = entry.map_err(|error| io_error("read folder", path, &error))?;
                self.remove_tree(&entry.path())?;
            }
            fs::remove_dir(path).map_err(|error| io_error("delete folder", path, &error))
        } else {
            fs::remove_file(path).map_err(|error| io_error("delete item", path, &error))
        }
    }
}

enum Placed {
    Done,
    Skipped,
}

fn outcome(
    item: &ItemDescriptor,
    destination: Option<&LocationDescriptor>,
    result: OperationItemResult,
) -> OperationItemOutcome {
    OperationItemOutcome {
        item: Some(item.clone()),
        destination: destination.cloned(),
        result,
    }
}

fn not_local(operation: &'static str) -> ExplorerError {
    ExplorerError::new(
        ExplorerErrorKind::Availability,
        operation,
        false,
        "此位置不是本機檔案系統路徑。",
        "location descriptor has no filesystem path",
    )
}

fn local_path(
    location: &LocationDescriptor,
    operation: &'static str,
) -> Result<PathBuf, ExplorerError> {
    location
        .path()
        .map(Path::to_path_buf)
        .ok_or_else(|| not_local(operation))
}

fn validate_request(request: &FileOperationRequest) -> Result<(), ExplorerError> {
    if let FileOperationKind::CreateItem { recipe, .. } = &request.kind
        && let Err(error) = recipe.validate()
    {
        return Err(input(
            "validate ShellNew recipe",
            "無法安全地建立此檔案類型。",
            format!("invalid owned ShellNew recipe: {error:?}"),
        ));
    }
    match &request.kind {
        FileOperationKind::CreateFolder { name, .. }
        | FileOperationKind::CreateItem { name, .. }
        | FileOperationKind::Rename { new_name: name, .. } => validate_name(name),
        FileOperationKind::PermanentDelete {
            confirmed: false, ..
        } => Err(ExplorerError::new(
            ExplorerErrorKind::Cancellation,
            "permanent delete confirmation",
            true,
            "已取消永久刪除。",
            "permanent delete request was not explicitly confirmed",
        )),
        FileOperationKind::Copy { items, .. }
        | FileOperationKind::Move { items, .. }
        | FileOperationKind::RecycleDelete { items }
        | FileOperationKind::PermanentDelete { items, .. }
        | FileOperationKind::CreateShortcut { items, .. }
            if items.is_empty() =>
        {
            Err(input(
                "validate file operation",
                "請先選取至少一個項目。",
                "operation item list was empty",
            ))
        }
        _ => Ok(()),
    }
}

/// Linux names may contain anything except `/` and NUL, up to 255 bytes; `.`/`..` are reserved.
fn validate_name(name: &str) -> Result<(), ExplorerError> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains(['/', '\0'])
        || name.len() > 255
    {
        return Err(input(
            "validate item name",
            "名稱不可為空、不可為 . 或 ..，也不可包含 /，且長度不可超過 255 位元組。",
            format!("invalid Linux file name ({} bytes)", name.len()),
        ));
    }
    Ok(())
}

fn rename_item(
    source: &Path,
    new_name: &str,
    decision: ConflictDecision,
) -> Result<PathBuf, ExplorerError> {
    let parent = source.parent().ok_or_else(|| {
        input(
            "rename item",
            "無法重新命名根目錄。",
            format!("no parent: {}", source.display()),
        )
    })?;
    let mut target = parent.join(new_name);
    if target == source {
        return Ok(target);
    }
    if fs::symlink_metadata(&target).is_ok() && !is_same_file(source, &target) {
        match decision {
            ConflictDecision::KeepBoth => target = unique_sibling(&target),
            ConflictDecision::Replace
                if !fs::symlink_metadata(&target).is_ok_and(|metadata| metadata.is_dir()) => {}
            ConflictDecision::Skip => return Ok(source.to_path_buf()),
            _ => {
                return Err(ExplorerError::new(
                    ExplorerErrorKind::Conflict,
                    "rename item",
                    true,
                    "此位置已有同名的項目。",
                    format!("rename target exists: {}", target.display()),
                )
                .with_location(target.display().to_string()));
            }
        }
    }
    fs::rename(source, &target).map_err(|error| io_error("rename item", source, &error))?;
    Ok(target)
}

fn create_new_item(target: &Path, recipe: &ShellNewItemRecipe) -> Result<(), ExplorerError> {
    let create_file = |data: &[u8]| -> Result<(), ExplorerError> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(target)
            .map_err(|error| io_error("create item", target, &error))?;
        file.write_all(data)
            .map_err(|error| io_error("create item", target, &error))
    };
    match recipe {
        ShellNewItemRecipe::Folder => {
            fs::create_dir(target).map_err(|error| io_error("create folder", target, &error))
        }
        ShellNewItemRecipe::EmptyFile => create_file(&[]),
        ShellNewItemRecipe::Data(data) => create_file(data),
        ShellNewItemRecipe::TemplateFile(template) => {
            let data =
                fs::read(template).map_err(|error| io_error("read template", template, &error))?;
            create_file(&data)
        }
    }
}

/// Creates `Link to <name>` (numbered if taken) next to `path`, like Nautilus "Make Link".
fn create_link(path: &Path, destination: Option<&Path>) -> Result<PathBuf, ExplorerError> {
    let name = path.file_name().ok_or_else(|| {
        input(
            "create link",
            "無法為根目錄建立連結。",
            format!("no file name: {}", path.display()),
        )
    })?;
    let mut link_name = OsString::from("Link to ");
    link_name.push(name);
    let mut link = if let Some(destination) = destination {
        destination.join(link_name)
    } else {
        path.with_file_name(link_name)
    };
    if fs::symlink_metadata(&link).is_ok() {
        link = unique_sibling(&link);
    }
    std::os::unix::fs::symlink(path, &link)
        .map_err(|error| io_error("create link", &link, &error))?;
    Ok(link)
}

/// Windows-compatible numbered name: `stem_N.ext` for files, `name_N` for folders.
pub fn numbered_copy_name(source: &Path, ordinal: u32) -> OsString {
    let file_name = source.file_name().unwrap_or_default();
    let is_dir = fs::symlink_metadata(source).is_ok_and(|metadata| metadata.is_dir());
    let bytes = file_name.as_bytes();
    let dot = (!is_dir)
        .then(|| bytes.iter().rposition(|&byte| byte == b'.'))
        .flatten()
        .filter(|&dot| dot > 0 && dot + 1 < bytes.len());
    let mut name = Vec::with_capacity(bytes.len() + 4);
    let dot = dot.unwrap_or(bytes.len());
    name.extend_from_slice(&bytes[..dot]);
    name.extend_from_slice(format!("_{ordinal}").as_bytes());
    name.extend_from_slice(&bytes[dot..]);
    OsStr::from_bytes(&name).to_os_string()
}

/// First free numbered sibling of `path` (see [`numbered_copy_name`]).
pub fn unique_sibling(path: &Path) -> PathBuf {
    unique_sibling_reserved(path, &mut HashSet::new())
}

fn unique_sibling_reserved(path: &Path, reserved: &mut HashSet<OsString>) -> PathBuf {
    for ordinal in 1..=1_000_000_u32 {
        let name = numbered_copy_name(path, ordinal);
        let candidate = path.with_file_name(&name);
        if fs::symlink_metadata(&candidate).is_err() && !reserved.contains(&name) {
            return candidate;
        }
    }
    path.with_file_name(format!(
        "{}_{}",
        path.file_name().unwrap_or_default().to_string_lossy(),
        std::process::id()
    ))
}

fn part_path(target: &Path) -> PathBuf {
    let mut name = OsString::from(".");
    name.push(target.file_name().unwrap_or_default());
    name.push(PART_SUFFIX);
    target.with_file_name(name)
}

fn is_same_file(left: &Path, right: &Path) -> bool {
    match (fs::symlink_metadata(left), fs::symlink_metadata(right)) {
        (Ok(left), Ok(right)) => left.dev() == right.dev() && left.ino() == right.ino(),
        _ => false,
    }
}

fn same_device(source: &Path, destination_dir: &Path) -> bool {
    match (fs::symlink_metadata(source), fs::metadata(destination_dir)) {
        (Ok(source), Ok(destination)) => source.dev() == destination.dev(),
        _ => false,
    }
}

/// Creates `path` with `create`, first removing a leftover symlink/file of the same name.
fn replace_with(path: &Path, create: impl Fn(&Path) -> io::Result<()>) -> io::Result<()> {
    match create(path) {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            fs::remove_file(path)?;
            create(path)
        }
        other => other,
    }
}

fn apply_metadata(path: &Path, metadata: &fs::Metadata) {
    if let Err(error) =
        fs::set_permissions(path, fs::Permissions::from_mode(metadata.mode() & 0o7777))
    {
        tracing::debug!(path = %path.display(), %error, "copy: could not preserve permissions");
    }
    let times = FileTimes::new()
        .set_accessed(metadata.accessed().unwrap_or_else(|_| SystemTime::now()))
        .set_modified(metadata.modified().unwrap_or_else(|_| SystemTime::now()));
    // Directories open read-only on Linux, which is enough for futimens.
    if let Ok(file) = File::open(path)
        && let Err(error) = file.set_times(times)
    {
        tracing::debug!(path = %path.display(), %error, "copy: could not preserve times");
    }
    preserve_owner(path, metadata);
}

/// Ownership can only be given away by root; ordinary users keep their own uid like `cp -p`.
fn preserve_owner(path: &Path, metadata: &fs::Metadata) {
    if fs::metadata("/proc/self").is_ok_and(|me| me.uid() == 0) {
        let _ = std::os::unix::fs::lchown(path, Some(metadata.uid()), Some(metadata.gid()));
    }
}

#[allow(
    unsafe_code,
    reason = "utimensat with AT_SYMLINK_NOFOLLOW has no std wrapper"
)]
fn set_symlink_times(path: &Path, metadata: &fs::Metadata) {
    let Ok(c_path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return;
    };
    let times = [
        libc::timespec {
            tv_sec: metadata.atime(),
            tv_nsec: metadata.atime_nsec(),
        },
        libc::timespec {
            tv_sec: metadata.mtime(),
            tv_nsec: metadata.mtime_nsec(),
        },
    ];
    // SAFETY: c_path is NUL-terminated and times points to two initialized timespecs.
    unsafe {
        libc::utimensat(
            libc::AT_FDCWD,
            c_path.as_ptr(),
            times.as_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        );
    }
}

#[allow(
    unsafe_code,
    reason = "copy_file_range has no std wrapper with chunked progress"
)]
fn copy_file_range_chunk(input: &File, output: &File) -> io::Result<usize> {
    // SAFETY: both descriptors are open for the call's duration; null offsets use and advance
    // the file positions, and the length is bounded.
    let copied = unsafe {
        libc::copy_file_range(
            input.as_raw_fd(),
            std::ptr::null_mut(),
            output.as_raw_fd(),
            std::ptr::null_mut(),
            COPY_CHUNK,
            0,
        )
    };
    usize::try_from(copied).map_err(|_| io::Error::last_os_error())
}

fn copy_range_unsupported(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error(),
        Some(libc::ENOSYS | libc::EXDEV | libc::EINVAL | libc::EOPNOTSUPP | libc::EPERM)
    )
}

fn remove_tree_quiet(path: &Path) -> io::Result<()> {
    if fs::symlink_metadata(path)?.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

/// Moves a tree across filesystems without progress (trash restore fallback).
pub(crate) fn copy_tree_then_remove(source: &Path, target: &Path) -> Result<(), ExplorerError> {
    let mut sink = |_: OperationProgress| {};
    let mut resolver = NonDestructiveResolver;
    let mut engine = Engine {
        cancel: CancellationToken::new(),
        decision: ConflictDecision::Skip,
        resolver: &mut resolver,
        reporter: Reporter::new(&mut sink),
    };
    let mut state = ItemState::default();
    engine.copy_entry(source, target, &mut state)?;
    if let Some(error) = state.error {
        return Err(error);
    }
    engine.remove_tree(source)
}

#[cfg(test)]
mod tests;
