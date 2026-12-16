//! Local drive media probe used only to decide whether Columns may be effective.
#![cfg_attr(windows, allow(
    unsafe_code,
    reason = "GetDriveTypeW is a bounded Win32 query with a NUL-terminated root"
))]

#[cfg(windows)]
use std::path::{Component, PathBuf};
use std::path::Path;

use explorer_model::DriveKind;

#[cfg(windows)]
pub fn probe_drive_kind(path: &Path) -> DriveKind {
    let mut root = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(_) => root.push(component.as_os_str()),
            Component::RootDir => {
                root.push(component.as_os_str());
                break;
            }
            _ => break,
        }
    }
    if root.as_os_str().is_empty() {
        return DriveKind::Unknown;
    }
    drive_kind_from_root(&root)
}

#[cfg(windows)]
fn drive_kind_from_root(path: &Path) -> DriveKind {
    let wide = std::os::windows::ffi::OsStrExt::encode_wide(path.as_os_str())
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();
    let root = windows::core::PCWSTR(wide.as_ptr());
    // SAFETY: `wide` is a live NUL-terminated drive root for this call only.
    let raw = unsafe { windows::Win32::Storage::FileSystem::GetDriveTypeW(root) };
    match raw {
        2 => DriveKind::Removable,
        3 => DriveKind::Fixed,
        4 => DriveKind::Network,
        5 => DriveKind::Optical,
        6 => DriveKind::RamDisk,
        _ => DriveKind::Unknown,
    }
}

/// Linux: classify the mount that contains `path` using `/proc/self/mountinfo`.
#[cfg(not(windows))]
pub fn probe_drive_kind(path: &Path) -> DriveKind {
    if !path.has_root() {
        return DriveKind::Unknown;
    }
    std::fs::read_to_string("/proc/self/mountinfo")
        .ok()
        .and_then(|mountinfo| containing_mount(&mountinfo, path))
        .map_or(DriveKind::Fixed, |(mount_point, fs_type, source)| {
            classify_mount(&mount_point, &fs_type, &source)
        })
}

/// Longest mount point that is a prefix of `path`: `(mount point, fs type, source)`.
#[cfg(not(windows))]
fn containing_mount(mountinfo: &str, path: &Path) -> Option<(String, String, String)> {
    mountinfo
        .lines()
        .filter_map(|line| {
            // `<id> <parent> <maj:min> <root> <mount point> <options> [optional...] - <type> <source> ...`
            let (left, right) = line.split_once(" - ")?;
            let mount_point = unescape_mountinfo(left.split(' ').nth(4)?);
            let mut right = right.split(' ');
            let fs_type = right.next()?.to_owned();
            let source = unescape_mountinfo(right.next().unwrap_or_default());
            path.starts_with(&mount_point)
                .then_some((mount_point, fs_type, source))
        })
        .max_by_key(|(mount_point, _, _)| mount_point.len())
}

/// mountinfo escapes space, tab, newline and backslash as `\ooo` octal.
#[cfg(not(windows))]
fn unescape_mountinfo(field: &str) -> String {
    let bytes = field.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\\'
            && let Some(octal) = field.get(index + 1..index + 4)
            && let Ok(value) = u8::from_str_radix(octal, 8)
        {
            output.push(value);
            index += 4;
            continue;
        }
        output.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&output).into_owned()
}

#[cfg(not(windows))]
fn classify_mount(mount_point: &str, fs_type: &str, source: &str) -> DriveKind {
    let fs_type = fs_type.to_ascii_lowercase();
    if matches!(
        fs_type.as_str(),
        "nfs" | "nfs4" | "cifs" | "smb3" | "smbfs" | "fuse.sshfs" | "9p" | "afs" | "ceph"
    ) || fs_type.starts_with("fuse.gvfs")
    {
        DriveKind::Network
    } else if matches!(fs_type.as_str(), "iso9660" | "udf") {
        DriveKind::Optical
    } else if matches!(fs_type.as_str(), "tmpfs" | "ramfs") {
        DriveKind::RamDisk
    } else if mount_point.starts_with("/media/")
        || mount_point.starts_with("/run/media/")
        || source.starts_with("/dev/sd") && mount_point.starts_with("/mnt/")
    {
        DriveKind::Removable
    } else {
        DriveKind::Fixed
    }
}

#[cfg(all(test, not(windows)))]
mod tests {
    use super::*;

    const MOUNTINFO: &str = "\
22 1 259:2 / / rw,relatime shared:1 - ext4 /dev/nvme0n1p2 rw
30 22 0:26 / /run rw,nosuid shared:5 - tmpfs tmpfs rw
40 22 8:17 / /media/user/My\\040Disk rw shared:9 - vfat /dev/sdb1 rw
41 22 0:50 / /mnt/share rw - cifs //server/share rw
";

    #[test]
    fn longest_mount_prefix_decides_the_drive_kind() {
        let kind = |path: &str| {
            containing_mount(MOUNTINFO, Path::new(path))
                .map(|(mount, fs_type, source)| classify_mount(&mount, &fs_type, &source))
        };
        assert_eq!(kind("/home/user"), Some(DriveKind::Fixed));
        assert_eq!(kind("/run/user/1000"), Some(DriveKind::RamDisk));
        assert_eq!(kind("/media/user/My Disk/photos"), Some(DriveKind::Removable));
        assert_eq!(kind("/mnt/share/docs"), Some(DriveKind::Network));
    }
}
