//! Linux has no Shell context-menu handlers: the popup itself is drawn by GPUI in explorer-ui
//! (open, open with, cut/copy/paste, rename, delete, compress/extract, terminal, properties).
//! This module only executes the canonical verbs the UI sends without a popup
//! (`requested_verb`): compress to ZIP, extract here, and the trash's restore (`undelete`) and
//! empty (`empty`, confirmed by the UI first). Everything else reports Unsupported.

use std::{
    fs,
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
};

use explorer_common::{ExplorerError, ExplorerErrorKind};
use explorer_model::{
    ContextMenuOutcome, ContextMenuRequest, ExplorerEvent, RequestContext, ShellContextMenuTarget,
};

use crate::{errors::unsupported, service::ServiceContext};

/// Canonical verb used by the Windows "Compress to ZIP file" command.
pub const COMPRESS_TO_ZIP_VERB: &str = "Windows.CompressToZip";
/// Linux-only verb: extract each selected archive into a sibling folder.
pub const EXTRACT_HERE_VERB: &str = "superexplorer.extract";
/// Canonical verb of the Recycle Bin's "Restore" command.
pub const RESTORE_VERB: &str = "undelete";
/// Canonical verb of the Recycle Bin's "Empty Recycle Bin" command.
pub const EMPTY_TRASH_VERB: &str = "empty";

pub(crate) fn show_context_menu(
    service: &Arc<ServiceContext>,
    context: &RequestContext,
    request: &ContextMenuRequest,
) -> Result<(), ExplorerError> {
    let Some(verb) = request.requested_verb.as_deref() else {
        // The UI draws local Linux menus itself and never asks the service for a popup.
        return Err(unsupported("show context menu", "GPUI menu in explorer-ui"));
    };
    if let Some(job) = trash_verb_job(verb, &request.target) {
        return spawn_verb_job(service, context, "shell-linux-trash", job);
    }
    let ShellContextMenuTarget::Items { parent, items } = &request.target else {
        return Err(unsupported(verb_operation(verb), "background verbs"));
    };
    let paths = items
        .iter()
        .filter_map(|item| item.location.path().map(Path::to_path_buf))
        .collect::<Vec<_>>();
    let Some(parent) = parent.path().map(Path::to_path_buf) else {
        return Err(unsupported(
            verb_operation(verb),
            "non-filesystem locations",
        ));
    };
    if paths.is_empty() || paths.len() != items.len() {
        return Err(unsupported(verb_operation(verb), "non-filesystem items"));
    }
    let job: VerbJob = match verb {
        COMPRESS_TO_ZIP_VERB => Box::new(move || compress_to_zip(&parent, &paths).map(|_| ())),
        EXTRACT_HERE_VERB => Box::new(move || {
            for archive in &paths {
                extract_here(archive)?;
            }
            Ok(())
        }),
        other => {
            return Err(unsupported(
                verb_operation(other),
                "L3 / not applicable on Linux",
            ));
        }
    };
    spawn_verb_job(service, context, "shell-linux-archive", job)
}

type VerbJob = Box<dyn FnOnce() -> Result<(), ExplorerError> + Send>;

fn spawn_verb_job(
    service: &Arc<ServiceContext>,
    context: &RequestContext,
    thread_name: &str,
    job: VerbJob,
) -> Result<(), ExplorerError> {
    let service = Arc::clone(service);
    let context = context.clone();
    std::thread::Builder::new()
        .name(thread_name.to_owned())
        .spawn(move || {
            let outcome = match job() {
                Ok(()) => ContextMenuOutcome::Invoked { command_offset: 0 },
                Err(error) => ContextMenuOutcome::Failed { error },
            };
            service.publish(ExplorerEvent::ContextMenuFinished { context, outcome });
        })
        .map_err(|error| archive_error("start context menu worker", &error))?;
    Ok(())
}

/// Restore of trashed items and emptying the trash. `None` leaves the request to the other verbs.
fn trash_verb_job(verb: &str, target: &ShellContextMenuTarget) -> Option<VerbJob> {
    match (verb, target) {
        (RESTORE_VERB, ShellContextMenuTarget::Items { items, .. }) => {
            let paths = items
                .iter()
                .filter_map(|item| item.location.path().map(Path::to_path_buf))
                .collect::<Vec<_>>();
            if paths.is_empty()
                || paths.len() != items.len()
                || !paths.iter().all(|path| crate::trash::is_trashed_item(path))
            {
                return None;
            }
            Some(Box::new(move || {
                first_error(crate::trash::restore_from_trash(&paths).into_iter().filter_map(Result::err))
            }))
        }
        (EMPTY_TRASH_VERB, ShellContextMenuTarget::Background { parent })
            if crate::trash::is_trash_location(parent) =>
        {
            Some(Box::new(|| first_error(crate::trash::empty_trash())))
        }
        _ => None,
    }
}

/// Reports the first per-item failure; the rest are logged.
fn first_error(errors: impl IntoIterator<Item = ExplorerError>) -> Result<(), ExplorerError> {
    let mut errors = errors.into_iter();
    let Some(first) = errors.next() else {
        return Ok(());
    };
    for error in errors {
        tracing::warn!(%error, "trash operation failed for another item");
    }
    Err(first)
}

fn verb_operation(verb: &str) -> &'static str {
    match verb {
        COMPRESS_TO_ZIP_VERB => "compress to zip",
        EXTRACT_HERE_VERB => "extract here",
        RESTORE_VERB => "restore from trash",
        EMPTY_TRASH_VERB => "empty trash",
        "properties" => "properties",
        _ => "context menu verb",
    }
}

fn archive_error(operation: &'static str, error: &dyn std::fmt::Display) -> ExplorerError {
    ExplorerError::new(
        ExplorerErrorKind::Availability,
        operation,
        true,
        "壓縮或解壓縮失敗。",
        error.to_string(),
    )
}

/// `base.ext`, then `base (2).ext`, `base (3).ext`… inside `directory`.
fn unique_path(directory: &Path, base: &str, extension: Option<&str>) -> PathBuf {
    let name = |suffix: &str| match extension {
        Some(extension) => format!("{base}{suffix}.{extension}"),
        None => format!("{base}{suffix}"),
    };
    let first = directory.join(name(""));
    if fs::symlink_metadata(&first).is_err() {
        return first;
    }
    (2_u32..=u32::MAX)
        .map(|index| directory.join(name(&format!(" ({index})"))))
        .find(|candidate| fs::symlink_metadata(candidate).is_err())
        .unwrap_or(first)
}

/// Archive name like Windows: the single item's name, or the first item's name for a selection.
fn zip_base_name(items: &[PathBuf]) -> String {
    let first = &items[0];
    let name = first.file_name().map_or_else(
        || "Archive".to_owned(),
        |name| name.to_string_lossy().into_owned(),
    );
    if first.is_dir() {
        return name;
    }
    Path::new(&name)
        .file_stem()
        .map_or(name.clone(), |stem| stem.to_string_lossy().into_owned())
}

/// Compresses `items` into a new ZIP inside `parent` and returns its path. The archive is
/// written to a hidden temporary file first so a failure never leaves a truncated ZIP.
///
/// # Errors
///
/// Returns an error when an item cannot be read or the archive cannot be written.
pub fn compress_to_zip(parent: &Path, items: &[PathBuf]) -> Result<PathBuf, ExplorerError> {
    const OPERATION: &str = "compress to zip";
    if items.is_empty() {
        return Err(archive_error(OPERATION, &"no items selected"));
    }
    let target = unique_path(parent, &zip_base_name(items), Some("zip"));
    let temporary = parent.join(format!(
        ".{}.superexplorer-part",
        target.file_name().unwrap_or_default().to_string_lossy()
    ));
    let result = (|| -> io::Result<()> {
        let file = fs::File::create(&temporary)?;
        let mut writer = zip::ZipWriter::new(io::BufWriter::new(file));
        for item in items {
            let root = item.parent().unwrap_or(parent);
            add_to_zip(&mut writer, root, item)?;
        }
        writer.finish().map_err(io::Error::other)?.flush()?;
        fs::rename(&temporary, &target)
    })();
    if let Err(error) = result {
        let _ = fs::remove_file(&temporary);
        return Err(
            archive_error(OPERATION, &error).with_location(target.to_string_lossy().into_owned())
        );
    }
    Ok(target)
}

fn add_to_zip<W: Write + io::Seek>(
    writer: &mut zip::ZipWriter<W>,
    root: &Path,
    path: &Path,
) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let metadata = fs::symlink_metadata(path)?;
    let relative = path
        .strip_prefix(root)
        .map_err(io::Error::other)?
        .to_string_lossy()
        .replace('\\', "/");
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .unix_permissions(metadata.permissions().mode() & 0o7777);
    if metadata.is_dir() {
        writer
            .add_directory(format!("{relative}/"), options)
            .map_err(io::Error::other)?;
        let mut children = fs::read_dir(path)?.collect::<Result<Vec<_>, _>>()?;
        children.sort_by_key(fs::DirEntry::file_name);
        for child in children {
            add_to_zip(writer, root, &child.path())?;
        }
    } else if metadata.is_file() {
        writer
            .start_file(relative, options)
            .map_err(io::Error::other)?;
        io::copy(&mut fs::File::open(path)?, writer)?;
    }
    // Symlinks and special files are skipped, as Windows' ZIP folder does for reparse points.
    Ok(())
}

/// Archive kinds `extract_here` understands.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ArchiveKind {
    Zip,
    Tar,
    SevenZip,
}

/// Classifies by file name; `None` means "not an archive this build can extract".
#[allow(
    clippy::case_sensitive_file_extension_comparisons,
    reason = "the name is lower-cased first; multi-part suffixes like .tar.gz need ends_with"
)]
pub fn archive_kind(path: &Path) -> Option<ArchiveKind> {
    let name = path.file_name()?.to_string_lossy().to_ascii_lowercase();
    let tar_suffixes = [
        ".tar", ".tar.gz", ".tgz", ".tar.bz2", ".tbz2", ".tar.xz", ".txz", ".tar.zst", ".tzst",
    ];
    if name.ends_with(".zip") || name.ends_with(".jar") || name.ends_with(".apk") {
        Some(ArchiveKind::Zip)
    } else if tar_suffixes.iter().any(|suffix| name.ends_with(suffix)) {
        Some(ArchiveKind::Tar)
    } else if [".7z", ".rar"].iter().any(|suffix| name.ends_with(suffix)) {
        Some(ArchiveKind::SevenZip)
    } else {
        None
    }
}

fn archive_stem(path: &Path) -> String {
    let name = path.file_name().map_or_else(
        || "Archive".to_owned(),
        |name| name.to_string_lossy().into_owned(),
    );
    let lower = name.to_ascii_lowercase();
    for suffix in [".tar.gz", ".tar.bz2", ".tar.xz", ".tar.zst"] {
        if lower.ends_with(suffix) {
            return name[..name.len() - suffix.len()].to_owned();
        }
    }
    Path::new(&name)
        .file_stem()
        .map_or(name.clone(), |stem| stem.to_string_lossy().into_owned())
}

/// Extracts `archive` into a new sibling folder named after it and returns that folder.
///
/// # Errors
///
/// Returns an error for unsupported formats, unsafe member paths, missing tools, or I/O failure;
/// the partially extracted folder is removed on failure.
pub fn extract_here(archive: &Path) -> Result<PathBuf, ExplorerError> {
    const OPERATION: &str = "extract here";
    let kind = archive_kind(archive)
        .ok_or_else(|| archive_error(OPERATION, &"not a supported archive format"))?;
    let parent = archive
        .parent()
        .ok_or_else(|| archive_error(OPERATION, &"archive has no parent folder"))?;
    let destination = unique_path(parent, &archive_stem(archive), None);
    fs::create_dir(&destination).map_err(|error| archive_error(OPERATION, &error))?;
    let result = match kind {
        ArchiveKind::Zip => extract_zip(archive, &destination),
        ArchiveKind::Tar => run_tool(
            "tar",
            &[
                "-xf".as_ref(),
                archive.as_os_str(),
                "-C".as_ref(),
                destination.as_os_str(),
                "--no-same-owner".as_ref(),
            ],
        ),
        ArchiveKind::SevenZip => {
            let tool = ["7zz", "7z", "7za"]
                .into_iter()
                .find(|tool| explorer_freedesktop::launch::find_in_path(tool).is_some());
            match tool {
                Some(tool) => {
                    let output = format!("-o{}", destination.display());
                    run_tool(
                        tool,
                        &[
                            "x".as_ref(),
                            "-y".as_ref(),
                            output.as_ref(),
                            archive.as_os_str(),
                        ],
                    )
                }
                None => Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "7-Zip (7z/7zz) is not installed",
                )),
            }
        }
    };
    if let Err(error) = result {
        let _ = fs::remove_dir_all(&destination);
        return Err(
            archive_error(OPERATION, &error).with_location(archive.to_string_lossy().into_owned())
        );
    }
    Ok(destination)
}

fn run_tool(program: &str, args: &[&std::ffi::OsStr]) -> io::Result<()> {
    let status = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("{program} exited with {status}")))
    }
}

/// Rejects absolute paths and `..` so a crafted archive cannot write outside `destination`.
fn safe_member_path(destination: &Path, name: &str) -> Option<PathBuf> {
    let relative = Path::new(name);
    let mut result = destination.to_path_buf();
    for component in relative.components() {
        match component {
            Component::Normal(part) => result.push(part),
            Component::CurDir => {}
            _ => return None,
        }
    }
    (result != destination).then_some(result)
}

fn extract_zip(archive: &Path, destination: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mut zip = zip::ZipArchive::new(fs::File::open(archive)?).map_err(io::Error::other)?;
    for index in 0..zip.len() {
        let mut member = zip.by_index(index).map_err(io::Error::other)?;
        let Some(target) = safe_member_path(destination, member.name()) else {
            return Err(io::Error::other(format!(
                "unsafe member path {}",
                member.name()
            )));
        };
        if member.is_dir() {
            fs::create_dir_all(&target)?;
            continue;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut output = fs::File::create(&target)?;
        let mut buffer = vec![0_u8; 64 * 1024];
        loop {
            let read = member.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            output.write_all(&buffer[..read])?;
        }
        if let Some(mode) = member.unix_mode() {
            // Never restore setuid/setgid bits from an archive.
            fs::set_permissions(&target, fs::Permissions::from_mode(mode & 0o777))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zip_round_trip_keeps_tree_names_and_unique_targets() {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().join("相片");
        fs::create_dir_all(folder.join("sub")).unwrap();
        fs::write(folder.join("a.txt"), b"hello").unwrap();
        fs::write(folder.join("sub/b.bin"), [0_u8, 1, 2]).unwrap();
        let file = temp.path().join("note.md");
        fs::write(&file, b"# note").unwrap();

        let zip = compress_to_zip(temp.path(), &[folder.clone(), file.clone()]).unwrap();
        assert_eq!(zip, temp.path().join("相片.zip"));
        let second = compress_to_zip(temp.path(), std::slice::from_ref(&file)).unwrap();
        assert_eq!(second, temp.path().join("note.zip"));
        let third = compress_to_zip(temp.path(), std::slice::from_ref(&file)).unwrap();
        assert_eq!(third, temp.path().join("note (2).zip"));
        assert!(fs::read_dir(temp.path()).unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with("superexplorer-part")
        }));

        fs::remove_dir_all(&folder).unwrap();
        let extracted = extract_here(&zip).unwrap();
        assert_eq!(extracted, temp.path().join("相片"));
        assert_eq!(fs::read(extracted.join("相片/a.txt")).unwrap(), b"hello");
        assert_eq!(
            fs::read(extracted.join("相片/sub/b.bin")).unwrap(),
            [0, 1, 2]
        );
        assert_eq!(fs::read(extracted.join("note.md")).unwrap(), b"# note");
    }

    #[test]
    fn tar_archives_extract_with_system_tar() {
        if explorer_freedesktop::launch::find_in_path("tar").is_none() {
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("src");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("x.txt"), b"x").unwrap();
        let archive = temp.path().join("bundle.tar.gz");
        run_tool(
            "tar",
            &[
                "-czf".as_ref(),
                archive.as_os_str(),
                "-C".as_ref(),
                source.as_os_str(),
                "x.txt".as_ref(),
            ],
        )
        .unwrap();
        let extracted = extract_here(&archive).unwrap();
        assert_eq!(extracted, temp.path().join("bundle"));
        assert_eq!(fs::read(extracted.join("x.txt")).unwrap(), b"x");
    }

    #[test]
    fn unsafe_and_unknown_archives_are_rejected_without_leftovers() {
        let temp = tempfile::tempdir().unwrap();
        let archive = temp.path().join("evil.zip");
        let mut writer = zip::ZipWriter::new(fs::File::create(&archive).unwrap());
        writer
            .start_file("../escape.txt", zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.write_all(b"bad").unwrap();
        writer.finish().unwrap();
        assert!(extract_here(&archive).is_err());
        assert!(!temp.path().join("escape.txt").exists());
        assert!(!temp.path().join("evil").exists(), "partial folder removed");
        let text = temp.path().join("plain.txt");
        fs::write(&text, b"t").unwrap();
        assert!(extract_here(&text).is_err());
        assert_eq!(archive_kind(Path::new("a.TAR.XZ")), Some(ArchiveKind::Tar));
        assert_eq!(
            archive_kind(Path::new("a.rar")),
            Some(ArchiveKind::SevenZip)
        );
        assert_eq!(archive_stem(Path::new("/x/pkg-1.0.tar.gz")), "pkg-1.0");
    }
}
