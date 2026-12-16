//! Linux namespace roots: maps the shared `shell:` parsing names onto XDG
//! places and builds the "This PC" listing from the mount table.

use std::path::{Path, PathBuf};

use explorer_model::{
    FileEntry, FileEntryMetadata, LocationDescriptor, NamespaceCapabilities, ShellItemId,
};

use crate::{
    mounts::VisibleMount,
    xdg_dirs::{UserDirKind, UserDirs},
};

/// Parsing name of "This PC" shared with the Windows navigation tree.
pub const THIS_PC_PARSING_NAME: &str = "shell:MyComputerFolder";
/// Parsing name of the trash shared with the Windows navigation tree.
pub const TRASH_PARSING_NAME: &str = "shell:RecycleBinFolder";

/// A resolved Linux namespace target.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LinuxPlace {
    /// A real directory (XDG user dir, home, or `/`).
    Directory(PathBuf),
    /// Mount list ("This PC").
    ThisPc,
    /// freedesktop Trash (owned by the trash module).
    Trash,
    /// Recognized but not available on Linux (Libraries, Gallery, Control Panel…).
    Unsupported,
}

/// Resolves a `shell:` parsing name. Returns `None` for unknown names so the
/// caller can report "not found" instead of guessing.
pub fn resolve_parsing_name(name: &str, dirs: &UserDirs) -> Option<LinuxPlace> {
    if let Some(kind) = UserDirKind::from_shell_parsing_name(name) {
        return Some(dirs.get(kind).map_or(LinuxPlace::Unsupported, |path| {
            LinuxPlace::Directory(path.to_owned())
        }));
    }
    let lower = name.to_ascii_lowercase();
    Some(match lower.as_str() {
        "shell:mycomputerfolder" | "shell:::{20d04fe0-3aea-1069-a2d8-08002b30309d}" => {
            LinuxPlace::ThisPc
        }
        "shell:recyclebinfolder" | "shell:::{645ff040-5081-101b-9f08-00aa002f954e}" => {
            LinuxPlace::Trash
        }
        "shell:profile" | "shell:userprofiles" | "shell:homefolder" => {
            LinuxPlace::Directory(dirs.home.clone())
        }
        "shell:libraries"
        | "shell:::{e88865ea-0e1c-4e20-9aa6-edcd0212c87c}"
        | "shell:controlpanelfolder"
        | "shell:networkplacesfolder"
        | "shell:onedrive" => LinuxPlace::Unsupported,
        _ if lower == explorer_model::LINUX_NAMESPACE.to_ascii_lowercase() => {
            LinuxPlace::Directory(PathBuf::from("/"))
        }
        _ => return None,
    })
}

/// Stable identity for a namespace row built from its path.
pub fn path_identity(path: &Path) -> Option<ShellItemId> {
    use std::os::unix::ffi::OsStrExt as _;
    let mut bytes = b"linux-path:".to_vec();
    bytes.extend_from_slice(path.as_os_str().as_bytes());
    ShellItemId::from_provider_bytes(bytes)
}

fn container_capabilities() -> NamespaceCapabilities {
    NamespaceCapabilities::from_public_bits(
        NamespaceCapabilities::ENUMERATE
            | NamespaceCapabilities::OPEN
            | NamespaceCapabilities::PIN
            | NamespaceCapabilities::COPY
            | NamespaceCapabilities::PASTE
            | NamespaceCapabilities::DROP
            | NamespaceCapabilities::SEARCH
            | NamespaceCapabilities::PROPERTIES
            | NamespaceCapabilities::CONTEXT_MENU,
    )
}

/// "This PC" rows: XDG user folders first, then visible mounts with drive
/// metadata (capacity bars and removable/network kinds).
///
/// `root_label` is the localized name for `/` (e.g. "File System").
pub fn this_pc_entries(
    dirs: &UserDirs,
    mounts: &[VisibleMount],
    folder_kinds: &[UserDirKind],
    root_label: &str,
) -> Vec<FileEntry> {
    let mut entries = Vec::new();
    for (_, path) in dirs.existing(folder_kinds) {
        let Some(id) = path_identity(&path) else {
            continue;
        };
        entries.push(FileEntry {
            id,
            display_name: path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
            location: LocationDescriptor::FileSystem(path),
            is_container: true,
            metadata: FileEntryMetadata {
                namespace_capabilities: container_capabilities(),
                ..FileEntryMetadata::default()
            },
        });
    }
    for mount in mounts {
        let path = mount.info.mount_point.clone();
        let Some(id) = path_identity(&path) else {
            continue;
        };
        entries.push(FileEntry {
            id,
            display_name: mount
                .display_label()
                .unwrap_or_else(|| root_label.to_owned()),
            location: LocationDescriptor::FileSystem(path),
            is_container: true,
            metadata: FileEntryMetadata {
                type_display: mount.drive.filesystem_name.clone(),
                drive: Some(mount.drive.clone()),
                namespace_capabilities: container_capabilities(),
                ..FileEntryMetadata::default()
            },
        });
    }
    entries
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mounts::{MountInfo, VisibleMount};
    use explorer_model::{DriveAvailability, DriveKind, DriveMetadata};

    fn dirs(home: &Path) -> UserDirs {
        UserDirs::parse(home, "XDG_MUSIC_DIR=\"$HOME/\"\n")
    }

    #[test]
    fn resolves_shared_parsing_names() {
        let dirs = dirs(Path::new("/home/u"));
        assert_eq!(
            resolve_parsing_name("shell:Downloads", &dirs),
            Some(LinuxPlace::Directory("/home/u/Downloads".into()))
        );
        assert_eq!(
            resolve_parsing_name("shell:My Music", &dirs),
            Some(LinuxPlace::Unsupported),
            "disabled XDG dir"
        );
        assert_eq!(
            resolve_parsing_name("shell:MyComputerFolder", &dirs),
            Some(LinuxPlace::ThisPc)
        );
        assert_eq!(
            resolve_parsing_name("shell:RecycleBinFolder", &dirs),
            Some(LinuxPlace::Trash)
        );
        assert_eq!(
            resolve_parsing_name("shell:Libraries", &dirs),
            Some(LinuxPlace::Unsupported)
        );
        assert_eq!(resolve_parsing_name("shell:Nope", &dirs), None);
    }

    #[test]
    fn this_pc_lists_folders_then_mounts() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::create_dir(temp.path().join("Downloads")).unwrap();
        let dirs = UserDirs::parse(temp.path(), "");
        let mount = |point: &str, label: Option<&str>| VisibleMount {
            info: MountInfo {
                mount_id: 1,
                parent_id: 0,
                major: 8,
                minor: 1,
                root: "/".into(),
                mount_point: point.into(),
                read_only: false,
                fs_type: "ext4".into(),
                source: "/dev/sda1".into(),
            },
            drive: DriveMetadata {
                kind: DriveKind::Fixed,
                availability: DriveAvailability::Available,
                volume_label: label.map(str::to_owned),
                filesystem_name: Some("ext4".into()),
                total_bytes: Some(10),
                available_bytes: Some(4),
            },
            device: Some("/dev/sda1".into()),
            can_unmount: false,
            can_eject: false,
        };
        let entries = this_pc_entries(
            &dirs,
            &[mount("/", None), mount("/media/u/x", Some("Backup"))],
            &UserDirKind::ALL,
            "File System",
        );
        let names: Vec<_> = entries
            .iter()
            .map(|entry| entry.display_name.as_str())
            .collect();
        assert_eq!(names, ["Downloads", "File System", "Backup"]);
        assert_eq!(
            entries[1].metadata.drive.as_ref().unwrap().used_fraction(),
            Some(0.6)
        );
        assert!(entries.iter().all(|entry| entry.is_container));
    }
}
