//! freedesktop.org Trash specification 1.0.
//!
//! Files on the home filesystem go to `$XDG_DATA_HOME/Trash`; files on other mounts go to
//! `$topdir/.Trash/$uid` (only when `.Trash` is a sticky, non-symlink directory) or
//! `$topdir/.Trash-$uid`. Every trashed item gets an `info/<name>.trashinfo` created with
//! `O_EXCL` before the item is renamed into `files/<name>`, so Nautilus, Dolphin and `gio trash`
//! see the same entries and can restore them.

use std::{
    ffi::{OsStr, OsString},
    fs, io,
    os::unix::{
        ffi::{OsStrExt as _, OsStringExt as _},
        fs::{DirBuilderExt as _, MetadataExt as _, PermissionsExt as _},
    },
    path::{Component, Path, PathBuf},
};

use explorer_common::{ExplorerError, ExplorerErrorKind};

use crate::{
    error::io_error,
    uri::{percent_decode, percent_encode_path},
};

const INFO_SUFFIX: &str = ".trashinfo";
const STICKY_BIT: u32 = 0o1000;

/// One trash directory (the folder that holds `files/` and `info/`).
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct TrashDirectory {
    pub root: PathBuf,
    /// Mount point for a per-volume trash, whose `Path=` keys are relative to it. `None` for
    /// the home trash, whose keys are absolute.
    pub topdir: Option<PathBuf>,
}

impl TrashDirectory {
    pub fn files_dir(&self) -> PathBuf {
        self.root.join("files")
    }

    pub fn info_dir(&self) -> PathBuf {
        self.root.join("info")
    }
}

/// One entry of a trash directory.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TrashedItem {
    pub directory: TrashDirectory,
    /// Name inside `files/` (and of `info/<name>.trashinfo`).
    pub name: OsString,
    pub original_path: PathBuf,
    /// `DeletionDate` exactly as stored (`YYYY-MM-DDThh:mm:ss`, local time).
    pub deletion_date: String,
}

impl TrashedItem {
    pub fn files_path(&self) -> PathBuf {
        self.directory.files_dir().join(&self.name)
    }

    pub fn info_path(&self) -> PathBuf {
        let mut name = self.name.clone();
        name.push(INFO_SUFFIX);
        self.directory.info_dir().join(name)
    }

    /// Display name in the trash view: the original file name.
    pub fn original_name(&self) -> OsString {
        self.original_path
            .file_name()
            .map_or_else(|| self.name.clone(), OsStr::to_os_string)
    }
}

/// Entry point for trashing, listing, restoring and emptying.
#[derive(Clone, Debug)]
pub struct Trash {
    home: PathBuf,
    uid: u32,
    mount_points: Option<Vec<PathBuf>>,
}

impl Trash {
    /// Uses `$XDG_DATA_HOME/Trash` (default `~/.local/share/Trash`) and the current user's uid.
    ///
    /// # Errors
    ///
    /// Fails when neither `XDG_DATA_HOME` nor `HOME` is set or `/proc/self` is unreadable.
    pub fn from_env() -> Result<Self, ExplorerError> {
        let data_home = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .or_else(|| {
                std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share"))
            })
            .ok_or_else(|| {
                ExplorerError::new(
                    ExplorerErrorKind::Availability,
                    "locate trash",
                    false,
                    "找不到使用者的垃圾桶位置。",
                    "neither XDG_DATA_HOME nor HOME is set",
                )
            })?;
        Ok(Self::new(data_home.join("Trash"), current_uid()?))
    }

    pub const fn new(home: PathBuf, uid: u32) -> Self {
        Self {
            home,
            uid,
            mount_points: None,
        }
    }

    /// Restricts listing to these mount points instead of `/proc/self/mountinfo` (tests).
    #[must_use]
    pub fn with_mount_points(mut self, mount_points: Vec<PathBuf>) -> Self {
        self.mount_points = Some(mount_points);
        self
    }

    pub fn home_directory(&self) -> TrashDirectory {
        TrashDirectory {
            root: self.home.clone(),
            topdir: None,
        }
    }

    /// Moves `path` to the trash that belongs to its filesystem.
    ///
    /// # Errors
    ///
    /// Fails when the item is missing, its volume has no usable trash (the caller may offer a
    /// permanent delete instead), or the rename into the trash fails.
    pub fn trash(&self, path: &Path) -> Result<TrashedItem, ExplorerError> {
        let path = absolute_lexical(path)?;
        let metadata = fs::symlink_metadata(&path)
            .map_err(|error| io_error("move to trash", &path, &error))?;
        if path.parent().is_none() {
            return Err(unsupported(&path, "the filesystem root cannot be trashed"));
        }
        if path.starts_with(&self.home) {
            return Err(unsupported(&path, "item is already inside the trash"));
        }
        let home_device = self.home_trash_device();
        if home_device == Some(metadata.dev()) {
            let directory = self.home_directory();
            ensure_trash_dirs(&directory.root)?;
            return trash_into(&directory, &path);
        }
        let topdir = find_topdir(&path, metadata.dev())?;
        if topdir == Path::new("/") {
            return Err(unsupported(
                &path,
                "trashing on the root filesystem outside the home volume is not supported",
            ));
        }
        self.trash_in_topdir(&path, &topdir)
    }

    pub(crate) fn trash_in_topdir(
        &self,
        path: &Path,
        topdir: &Path,
    ) -> Result<TrashedItem, ExplorerError> {
        let directory = self
            .topdir_directory(topdir, true)
            .ok_or_else(|| unsupported(path, "no writable .Trash/$uid or .Trash-$uid"))?;
        trash_into(&directory, path)
    }

    /// Resolves (and optionally creates) the per-volume trash for `topdir`.
    pub fn topdir_directory(&self, topdir: &Path, create: bool) -> Option<TrashDirectory> {
        let shared = topdir.join(".Trash");
        if let Ok(metadata) = fs::symlink_metadata(&shared)
            && metadata.is_dir()
            && metadata.mode() & STICKY_BIT != 0
        {
            let root = shared.join(self.uid.to_string());
            if usable_trash_root(&root, self.uid, create) {
                return Some(TrashDirectory {
                    root,
                    topdir: Some(topdir.to_path_buf()),
                });
            }
        }
        let root = topdir.join(format!(".Trash-{}", self.uid));
        usable_trash_root(&root, self.uid, create).then(|| TrashDirectory {
            root,
            topdir: Some(topdir.to_path_buf()),
        })
    }

    /// Every existing trash directory: home first, then one per mounted volume.
    pub fn directories(&self) -> Vec<TrashDirectory> {
        let mut directories = vec![self.home_directory()];
        let mount_points = self.mount_points.clone().unwrap_or_else(read_mount_points);
        for mount_point in mount_points {
            if let Some(directory) = self.topdir_directory(&mount_point, false)
                && !directories.contains(&directory)
                && directory.root != self.home
            {
                directories.push(directory);
            }
        }
        directories
    }

    /// Lists all entries whose `files/` item still exists. Malformed info files are skipped.
    pub fn list(&self) -> Vec<TrashedItem> {
        let mut items = Vec::new();
        for directory in self.directories() {
            let Ok(entries) = fs::read_dir(directory.info_dir()) else {
                continue;
            };
            for entry in entries.flatten() {
                let file_name = entry.file_name();
                let Some(name) = file_name
                    .as_bytes()
                    .strip_suffix(INFO_SUFFIX.as_bytes())
                    .map(|name| OsString::from_vec(name.to_vec()))
                else {
                    continue;
                };
                let Ok(text) = fs::read(entry.path()) else {
                    continue;
                };
                let Some((original_path, deletion_date)) =
                    parse_trash_info(&String::from_utf8_lossy(&text), directory.topdir.as_deref())
                else {
                    continue;
                };
                let item = TrashedItem {
                    directory: directory.clone(),
                    name,
                    original_path,
                    deletion_date,
                };
                if fs::symlink_metadata(item.files_path()).is_ok() {
                    items.push(item);
                }
            }
        }
        items.sort_by(|left, right| right.deletion_date.cmp(&left.deletion_date));
        items
    }

    /// Finds the entry whose `files/` path is `path` (used by the trash namespace view).
    pub fn item_for_files_path(&self, path: &Path) -> Option<TrashedItem> {
        let name = path.file_name()?;
        let files_dir = path.parent()?;
        let directory = self
            .directories()
            .into_iter()
            .find(|directory| directory.files_dir() == files_dir)?;
        let mut info_name = name.to_os_string();
        info_name.push(INFO_SUFFIX);
        let text = fs::read(directory.info_dir().join(info_name)).ok()?;
        let (original_path, deletion_date) =
            parse_trash_info(&String::from_utf8_lossy(&text), directory.topdir.as_deref())?;
        Some(TrashedItem {
            directory,
            name: name.to_os_string(),
            original_path,
            deletion_date,
        })
    }

    /// Moves an entry back to its original location and removes its info file. The original
    /// parent is recreated when missing.
    ///
    /// # Errors
    ///
    /// Returns a `Conflict` error when something already exists at the original path and
    /// `keep_both` is false; with `keep_both` the item is restored under a numbered name.
    pub fn restore(&self, item: &TrashedItem, keep_both: bool) -> Result<PathBuf, ExplorerError> {
        let mut target = item.original_path.clone();
        if fs::symlink_metadata(&target).is_ok() {
            if !keep_both {
                return Err(ExplorerError::new(
                    ExplorerErrorKind::Conflict,
                    "restore from trash",
                    true,
                    "原位置已有同名項目。",
                    format!("restore target exists: {}", target.display()),
                )
                .with_location(target.display().to_string()));
            }
            target = crate::file_ops::unique_sibling(&target);
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| io_error("restore from trash", parent, &error))?;
        }
        let source = item.files_path();
        match fs::rename(&source, &target) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::CrossesDevices => {
                crate::file_ops::copy_tree_then_remove(&source, &target)?;
            }
            Err(error) => return Err(io_error("restore from trash", &source, &error)),
        }
        let _ = fs::remove_file(item.info_path());
        Ok(target)
    }

    /// Permanently deletes one trash entry.
    ///
    /// # Errors
    ///
    /// Fails when the stored item cannot be removed; the info file is kept in that case.
    pub fn delete_permanently(&self, item: &TrashedItem) -> Result<(), ExplorerError> {
        remove_any(&item.files_path())?;
        let _ = fs::remove_file(item.info_path());
        Ok(())
    }

    /// Empties every trash directory. Returns per-entry failures; others are still removed.
    pub fn empty(&self) -> Vec<ExplorerError> {
        let mut failures = Vec::new();
        for directory in self.directories() {
            for dir in [directory.files_dir(), directory.info_dir()] {
                let Ok(entries) = fs::read_dir(&dir) else {
                    continue;
                };
                for entry in entries.flatten() {
                    if let Err(error) = remove_any(&entry.path()) {
                        failures.push(error);
                    }
                }
            }
            let _ = fs::remove_file(directory.root.join("directorysizes"));
        }
        failures
    }

    /// True when no trash directory has any entry (used for the trash icon state).
    pub fn is_empty(&self) -> bool {
        self.directories().iter().all(|directory| {
            fs::read_dir(directory.files_dir()).map_or(true, |mut entries| entries.next().is_none())
        })
    }

    fn home_trash_device(&self) -> Option<u64> {
        // The home trash may not exist yet; its nearest existing ancestor has the same device.
        self.home
            .ancestors()
            .find_map(|ancestor| fs::metadata(ancestor).ok())
            .map(|metadata| metadata.dev())
    }
}

/// Reads the real uid without `unsafe`: `/proc/self` is owned by the calling process's uid.
fn current_uid() -> Result<u32, ExplorerError> {
    fs::metadata("/proc/self")
        .map(|metadata| metadata.uid())
        .map_err(|error| io_error("read current uid", Path::new("/proc/self"), &error))
}

fn unsupported(path: &Path, detail: &str) -> ExplorerError {
    ExplorerError::new(
        ExplorerErrorKind::Availability,
        "move to trash",
        true,
        "此位置不支援垃圾桶，可改用永久刪除。",
        format!("{detail}: {}", path.display()),
    )
    .with_location(path.display().to_string())
}

fn absolute_lexical(path: &Path) -> Result<PathBuf, ExplorerError> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|error| io_error("move to trash", path, &error))?
            .join(path)
    };
    let mut normalized = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::ParentDir => {
                normalized.pop();
            }
            Component::CurDir => {}
            other => normalized.push(other),
        }
    }
    Ok(normalized)
}

/// Walks up from `path` while the parent stays on the same device; the last one is the mount
/// point. Parents are canonicalized so a symlinked directory resolves to its real volume.
fn find_topdir(path: &Path, device: u64) -> Result<PathBuf, ExplorerError> {
    let parent = path.parent().unwrap_or(path);
    let mut current =
        fs::canonicalize(parent).map_err(|error| io_error("locate trash", parent, &error))?;
    loop {
        let Some(next) = current.parent() else {
            return Ok(current);
        };
        match fs::metadata(next) {
            Ok(metadata) if metadata.dev() == device => current = next.to_path_buf(),
            _ => return Ok(current),
        }
    }
}

fn usable_trash_root(root: &Path, uid: u32, create: bool) -> bool {
    match fs::symlink_metadata(root) {
        Ok(metadata) => metadata.is_dir() && metadata.uid() == uid,
        Err(error) if error.kind() == io::ErrorKind::NotFound && create => {
            fs::DirBuilder::new().mode(0o700).create(root).is_ok()
                && ensure_trash_dirs(root).is_ok()
        }
        Err(_) => false,
    }
}

fn ensure_trash_dirs(root: &Path) -> Result<(), ExplorerError> {
    for dir in [root.to_path_buf(), root.join("files"), root.join("info")] {
        match fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)
        {
            Ok(()) => {}
            Err(error) => return Err(io_error("create trash directory", &dir, &error)),
        }
    }
    Ok(())
}

fn trash_into(directory: &TrashDirectory, path: &Path) -> Result<TrashedItem, ExplorerError> {
    ensure_trash_dirs(&directory.root)?;
    let original_name = path
        .file_name()
        .ok_or_else(|| unsupported(path, "path has no file name"))?;
    let key_path = match &directory.topdir {
        Some(topdir) => path.strip_prefix(topdir).unwrap_or(path).to_path_buf(),
        None => path.to_path_buf(),
    };
    let deletion_date = chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string();
    let contents = format!(
        "[Trash Info]\nPath={}\nDeletionDate={deletion_date}\n",
        percent_encode_path(&key_path)
    );
    let is_dir = fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir());
    let info_dir = directory.info_dir();
    for ordinal in 1..=10_000_u32 {
        let name = numbered_trash_name(original_name, ordinal, is_dir);
        let mut info_name = name.clone();
        info_name.push(INFO_SUFFIX);
        let info_path = info_dir.join(&info_name);
        let file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&info_path);
        let mut file = match file {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(io_error("write trash info", &info_path, &error)),
        };
        // Another program may have left an orphan in files/ without an info file.
        let files_path = directory.files_dir().join(&name);
        if fs::symlink_metadata(&files_path).is_ok() {
            drop(file);
            let _ = fs::remove_file(&info_path);
            continue;
        }
        let written =
            io::Write::write_all(&mut file, contents.as_bytes()).and_then(|()| file.sync_all());
        drop(file);
        if let Err(error) = written {
            let _ = fs::remove_file(&info_path);
            return Err(io_error("write trash info", &info_path, &error));
        }
        if let Err(error) = fs::rename(path, &files_path) {
            let _ = fs::remove_file(&info_path);
            return Err(io_error("move to trash", path, &error));
        }
        return Ok(TrashedItem {
            directory: directory.clone(),
            name,
            original_path: path.to_path_buf(),
            deletion_date,
        });
    }
    Err(unsupported(
        path,
        "ten thousand trash names were already taken",
    ))
}

/// `name`, then `stem.2.ext`, `stem.3.ext`, … (directories: `name.2`, …).
fn numbered_trash_name(original: &OsStr, ordinal: u32, is_dir: bool) -> OsString {
    if ordinal == 1 {
        return original.to_os_string();
    }
    let bytes = original.as_bytes();
    let split = (!is_dir)
        .then(|| bytes.iter().rposition(|&byte| byte == b'.'))
        .flatten()
        .filter(|&dot| dot > 0);
    let mut name = Vec::with_capacity(bytes.len() + 4);
    let dot = split.unwrap_or(bytes.len());
    name.extend_from_slice(&bytes[..dot]);
    name.extend_from_slice(format!(".{ordinal}").as_bytes());
    name.extend_from_slice(&bytes[dot..]);
    OsString::from_vec(name)
}

/// Parses a `.trashinfo` body into `(original absolute path, deletion date)`.
pub fn parse_trash_info(text: &str, topdir: Option<&Path>) -> Option<(PathBuf, String)> {
    let mut in_group = false;
    let mut path = None;
    let mut date = None;
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        if line.starts_with('[') {
            in_group = line == "[Trash Info]";
            continue;
        }
        if !in_group {
            continue;
        }
        if let Some(value) = line.strip_prefix("Path=") {
            path = Some(PathBuf::from(OsString::from_vec(percent_decode(value))));
        } else if let Some(value) = line.strip_prefix("DeletionDate=") {
            date = Some(value.to_owned());
        }
    }
    let path = path?;
    let path = if path.is_absolute() {
        path
    } else {
        topdir?.join(path)
    };
    Some((path, date.unwrap_or_default()))
}

fn remove_any(path: &Path) -> Result<(), ExplorerError> {
    let metadata =
        fs::symlink_metadata(path).map_err(|error| io_error("delete permanently", path, &error))?;
    let result = if metadata.is_dir() {
        // Trashed read-only directories would otherwise refuse removal of their children.
        make_tree_writable(path);
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    };
    result.map_err(|error| io_error("delete permanently", path, &error))
}

fn make_tree_writable(path: &Path) {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return;
    };
    if !metadata.is_dir() {
        return;
    }
    let mode = metadata.mode();
    if mode & 0o700 != 0o700 {
        let _ = fs::set_permissions(path, fs::Permissions::from_mode((mode | 0o700) & 0o7777));
    }
    if let Ok(entries) = fs::read_dir(path) {
        for entry in entries.flatten() {
            make_tree_writable(&entry.path());
        }
    }
}

/// Parses mount points from `/proc/self/mountinfo` (field 5, octal escapes decoded).
pub fn read_mount_points() -> Vec<PathBuf> {
    fs::read_to_string("/proc/self/mountinfo")
        .map(|text| parse_mountinfo(&text))
        .unwrap_or_default()
}

pub fn parse_mountinfo(text: &str) -> Vec<PathBuf> {
    text.lines()
        .filter_map(|line| line.split(' ').nth(4))
        .map(|field| PathBuf::from(OsString::from_vec(unescape_octal(field))))
        .collect()
}

fn unescape_octal(field: &str) -> Vec<u8> {
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\\'
            && index + 3 < bytes.len()
            && bytes[index + 1..=index + 3]
                .iter()
                .all(|digit| (b'0'..=b'7').contains(digit))
        {
            let value = (u32::from(bytes[index + 1] - b'0') << 6)
                | (u32::from(bytes[index + 2] - b'0') << 3)
                | u32::from(bytes[index + 3] - b'0');
            out.push(u8::try_from(value).unwrap_or(b'?'));
            index += 4;
            continue;
        }
        out.push(bytes[index]);
        index += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (tempfile::TempDir, Trash, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("data/Trash");
        let work = temp.path().join("work");
        fs::create_dir_all(&work).unwrap();
        let trash = Trash::new(home, current_uid().unwrap()).with_mount_points(Vec::new());
        (temp, trash, work)
    }

    #[test]
    fn trash_writes_info_and_restore_round_trips() {
        let (_temp, trash, work) = fixture();
        let file = work.join("報告 1%.txt");
        fs::write(&file, b"hello").unwrap();
        let item = trash.trash(&file).unwrap();
        assert!(!file.exists());
        assert_eq!(fs::read(item.files_path()).unwrap(), b"hello");
        let info = fs::read_to_string(item.info_path()).unwrap();
        assert!(info.starts_with("[Trash Info]\nPath=/"));
        assert!(info.contains("%E5%A0%B1%E5%91%8A%201%25.txt"));
        assert!(info.contains("DeletionDate="));

        let listed = trash.list();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].original_path, file);
        assert_eq!(
            trash.item_for_files_path(&item.files_path()),
            Some(item.clone())
        );

        assert_eq!(trash.restore(&listed[0], false).unwrap(), file);
        assert_eq!(fs::read(&file).unwrap(), b"hello");
        assert!(!item.info_path().exists());
        assert!(trash.is_empty());
    }

    #[test]
    fn duplicate_names_get_numbered_entries() {
        let (_temp, trash, work) = fixture();
        let mut names = Vec::new();
        for _ in 0..3 {
            let file = work.join("a.tar.gz");
            fs::write(&file, b"x").unwrap();
            names.push(trash.trash(&file).unwrap().name);
        }
        assert_eq!(names, ["a.tar.gz", "a.tar.2.gz", "a.tar.3.gz"]);
        let dir = work.join("d");
        fs::create_dir(&dir).unwrap();
        trash.trash(&dir).unwrap();
        fs::create_dir(&dir).unwrap();
        assert_eq!(trash.trash(&dir).unwrap().name, "d.2");
        assert_eq!(trash.list().len(), 5);
    }

    #[test]
    fn restore_conflict_requires_keep_both() {
        let (_temp, trash, work) = fixture();
        let file = work.join("a.txt");
        fs::write(&file, b"old").unwrap();
        let item = trash.trash(&file).unwrap();
        fs::write(&file, b"new").unwrap();
        let error = trash.restore(&item, false).unwrap_err();
        assert_eq!(error.kind, ExplorerErrorKind::Conflict);
        let restored = trash.restore(&item, true).unwrap();
        assert_ne!(restored, file);
        assert_eq!(fs::read(restored).unwrap(), b"old");
        assert_eq!(fs::read(&file).unwrap(), b"new");
    }

    #[test]
    fn restore_recreates_missing_parent() {
        let (_temp, trash, work) = fixture();
        let nested = work.join("p/q");
        fs::create_dir_all(&nested).unwrap();
        fs::write(nested.join("f"), b"1").unwrap();
        let item = trash.trash(&nested.join("f")).unwrap();
        fs::remove_dir_all(work.join("p")).unwrap();
        trash.restore(&item, false).unwrap();
        assert!(nested.join("f").exists());
    }

    #[test]
    fn empty_and_delete_permanently_remove_read_only_trees() {
        let (_temp, trash, work) = fixture();
        let dir = work.join("ro");
        fs::create_dir_all(dir.join("inner")).unwrap();
        fs::write(dir.join("inner/f"), b"1").unwrap();
        fs::set_permissions(dir.join("inner"), fs::Permissions::from_mode(0o500)).unwrap();
        let first = trash.trash(&dir).unwrap();
        fs::write(work.join("x"), b"1").unwrap();
        trash.trash(&work.join("x")).unwrap();
        trash.delete_permanently(&first).unwrap();
        assert_eq!(trash.list().len(), 1);
        assert!(trash.empty().is_empty());
        assert!(trash.list().is_empty());
        assert!(trash.is_empty());
    }

    #[test]
    fn topdir_trash_uses_relative_paths_and_prefers_sticky_shared_trash() {
        let (temp, trash, _work) = fixture();
        let topdir = temp.path().join("volume");
        fs::create_dir_all(topdir.join("docs")).unwrap();
        fs::write(topdir.join("docs/a b"), b"1").unwrap();
        let item = trash
            .trash_in_topdir(&topdir.join("docs/a b"), &topdir)
            .unwrap();
        assert_eq!(
            item.directory.root,
            topdir.join(format!(".Trash-{}", trash.uid))
        );
        let info = fs::read_to_string(item.info_path()).unwrap();
        assert!(info.contains("\nPath=docs/a%20b\n"), "{info}");
        let listed = trash.clone().with_mount_points(vec![topdir.clone()]).list();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].original_path, topdir.join("docs/a b"));

        let shared = topdir.join(".Trash");
        fs::create_dir(&shared).unwrap();
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o1777)).unwrap();
        fs::write(topdir.join("b"), b"2").unwrap();
        let item = trash.trash_in_topdir(&topdir.join("b"), &topdir).unwrap();
        assert_eq!(item.directory.root, shared.join(trash.uid.to_string()));

        // A non-sticky .Trash must be ignored.
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o777)).unwrap();
        fs::write(topdir.join("c"), b"3").unwrap();
        let item = trash.trash_in_topdir(&topdir.join("c"), &topdir).unwrap();
        assert_eq!(
            item.directory.root,
            topdir.join(format!(".Trash-{}", trash.uid))
        );
        assert_eq!(
            trash.clone().with_mount_points(vec![topdir]).list().len(),
            2,
            "only the trash chosen by the spec for this volume is listed"
        );
    }

    #[test]
    fn parses_relative_and_absolute_info() {
        assert_eq!(
            parse_trash_info(
                "[Trash Info]\r\nPath=%2Fa%20b\r\nDeletionDate=2026-12-14T10:00:00\r\n",
                None
            ),
            Some((PathBuf::from("/a b"), "2026-12-14T10:00:00".to_owned()))
        );
        assert_eq!(
            parse_trash_info("[Trash Info]\nPath=x/y\n", Some(Path::new("/mnt/u"))),
            Some((PathBuf::from("/mnt/u/x/y"), String::new()))
        );
        assert_eq!(parse_trash_info("[Other]\nPath=/a\n", None), None);
        assert_eq!(parse_trash_info("[Trash Info]\nPath=rel\n", None), None);
    }

    #[test]
    fn mountinfo_mount_points_decode_octal_escapes() {
        let text = "36 35 98:0 / /mnt/my\\040disk rw,noatime master:1 - ext3 /dev/root rw\n\
                    37 35 98:0 / / rw - ext4 /dev/sda1 rw\n";
        assert_eq!(
            parse_mountinfo(text),
            [PathBuf::from("/mnt/my disk"), PathBuf::from("/")]
        );
    }

    #[test]
    fn trash_refuses_items_inside_trash() {
        let (_temp, trash, work) = fixture();
        fs::write(work.join("f"), b"1").unwrap();
        let item = trash.trash(&work.join("f")).unwrap();
        assert!(trash.trash(&item.files_path()).is_err());
    }
}
