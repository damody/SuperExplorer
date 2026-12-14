//! "This PC" on Linux: user-visible mounts from `/proc/self/mountinfo` plus
//! `statvfs` capacity and sysfs device classification.

use std::{
    collections::HashMap,
    ffi::CString,
    os::unix::ffi::OsStrExt as _,
    path::{Path, PathBuf},
    sync::mpsc,
    time::Duration,
};

use explorer_model::{DriveAvailability, DriveKind, DriveMetadata};

/// One parsed `/proc/self/mountinfo` line.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MountInfo {
    pub mount_id: u32,
    pub parent_id: u32,
    pub major: u32,
    pub minor: u32,
    /// Root of the mount inside its filesystem (`/` unless a bind mount).
    pub root: PathBuf,
    pub mount_point: PathBuf,
    pub read_only: bool,
    pub fs_type: String,
    pub source: String,
}

/// A mount shown under "This PC".
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VisibleMount {
    pub info: MountInfo,
    pub drive: DriveMetadata,
    /// Block device node (`/dev/sdb1`) when the source is a block device.
    pub device: Option<PathBuf>,
    /// True when unmount/eject is offered (removable, loop, network, or user mount).
    pub can_unmount: bool,
    pub can_eject: bool,
}

impl VisibleMount {
    /// Label for the navigation pane: volume label, else mount directory name.
    /// `None` for `/` so the UI can localize "File System".
    pub fn display_label(&self) -> Option<String> {
        if let Some(label) = self
            .drive
            .volume_label
            .clone()
            .filter(|label| !label.is_empty())
        {
            return Some(label);
        }
        if self.info.mount_point == Path::new("/") {
            return None;
        }
        self.info
            .mount_point
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
    }
}

/// Parses mountinfo text. Malformed lines are skipped.
pub fn parse_mountinfo(text: &str) -> Vec<MountInfo> {
    text.lines().filter_map(parse_mountinfo_line).collect()
}

fn parse_mountinfo_line(line: &str) -> Option<MountInfo> {
    let (left, right) = line.split_once(" - ")?;
    let mut fields = left.split(' ');
    let mount_id = fields.next()?.parse().ok()?;
    let parent_id = fields.next()?.parse().ok()?;
    let (major, minor) = fields.next()?.split_once(':')?;
    let root = unescape_octal(fields.next()?);
    let mount_point = unescape_octal(fields.next()?);
    let options = fields.next()?;
    let mut right = right.split(' ');
    let fs_type = right.next()?.to_owned();
    let source = unescape_octal(right.next().unwrap_or("none"));
    let super_options = right.next().unwrap_or("");
    let read_only = options.split(',').any(|option| option == "ro")
        || super_options.split(',').any(|option| option == "ro");
    Some(MountInfo {
        mount_id,
        parent_id,
        major: major.parse().ok()?,
        minor: minor.parse().ok()?,
        root: PathBuf::from(root),
        mount_point: PathBuf::from(mount_point),
        read_only,
        fs_type,
        source,
    })
}

/// Decodes `\040`-style octal escapes used by the kernel for spaces etc.
pub fn unescape_octal(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\\'
            && index + 3 < bytes.len()
            && bytes[index + 1..index + 4]
                .iter()
                .all(|byte| (b'0'..=b'7').contains(byte))
        {
            let code = (bytes[index + 1] - b'0') * 64
                + (bytes[index + 2] - b'0') * 8
                + (bytes[index + 3] - b'0');
            output.push(code);
            index += 4;
        } else {
            output.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8_lossy(&output).into_owned()
}

const SYSTEM_FS_TYPES: &[&str] = &[
    "autofs",
    "binfmt_misc",
    "bpf",
    "cgroup",
    "cgroup2",
    "configfs",
    "debugfs",
    "devpts",
    "devtmpfs",
    "efivarfs",
    "fuse.gvfsd-fuse",
    "fuse.portal",
    "fuse.snapfuse",
    "fusectl",
    "hugetlbfs",
    "mqueue",
    "nfsd",
    "nsfs",
    "overlay",
    "proc",
    "pstore",
    "ramfs",
    "rpc_pipefs",
    "securityfs",
    "selinuxfs",
    "squashfs",
    "sysfs",
    "tracefs",
    "tmpfs",
];

const NETWORK_FS_TYPES: &[&str] = &[
    "cifs",
    "smb3",
    "smbfs",
    "nfs",
    "nfs4",
    "9p",
    "afs",
    "ceph",
    "glusterfs",
    "fuse.sshfs",
    "fuse.rclone",
    "davfs",
];

const SYSTEM_PATH_PREFIXES: &[&str] = &[
    "/boot", "/efi", "/proc", "/sys", "/dev", "/run", "/snap", "/var", "/usr", "/tmp", "/root",
    "/opt", "/srv", "/etc", "/lib", "/bin", "/sbin",
];

const USER_MOUNT_PREFIXES: &[&str] = &["/media/", "/run/media/", "/mnt/"];

pub fn is_network_fs(fs_type: &str) -> bool {
    NETWORK_FS_TYPES.contains(&fs_type)
}

fn under(path: &Path, prefix: &str) -> bool {
    path.to_str().is_some_and(|text| text.starts_with(prefix))
}

/// True for mounts the user placed in a conventional removable/user area.
pub fn is_user_mount_area(path: &Path) -> bool {
    USER_MOUNT_PREFIXES.iter().any(|prefix| under(path, prefix))
}

/// GIO-like visibility: `/`, user mount areas, non-hidden home mounts, and
/// block/network filesystems outside system-internal directories.
pub fn should_display(info: &MountInfo, home: &Path) -> bool {
    let point = info.mount_point.as_path();
    if point == Path::new("/") {
        return true;
    }
    let user_area = is_user_mount_area(point);
    let in_home = point.starts_with(home)
        && point != home
        && !point
            .strip_prefix(home)
            .ok()
            .and_then(|relative| relative.components().next())
            .is_some_and(|first| first.as_os_str().as_bytes().starts_with(b"."));
    if SYSTEM_FS_TYPES.contains(&info.fs_type.as_str()) {
        // tmpfs/ramfs placed deliberately under /media or /mnt is user storage.
        return user_area && matches!(info.fs_type.as_str(), "tmpfs" | "ramfs");
    }
    if user_area || in_home {
        return true;
    }
    if SYSTEM_PATH_PREFIXES
        .iter()
        .any(|prefix| point == Path::new(prefix) || point.starts_with(Path::new(prefix)))
    {
        return false;
    }
    if point == home {
        return false;
    }
    info.source.starts_with("/dev/") || is_network_fs(&info.fs_type)
}

/// Removes over-mounted duplicates and hidden subdirectory bind mounts.
pub fn visible_mount_infos(infos: Vec<MountInfo>, home: &Path) -> Vec<MountInfo> {
    // The last mount on a path hides earlier ones.
    let mut topmost: HashMap<PathBuf, MountInfo> = HashMap::new();
    let mut order = Vec::new();
    for info in infos {
        if !topmost.contains_key(&info.mount_point) {
            order.push(info.mount_point.clone());
        }
        topmost.insert(info.mount_point.clone(), info);
    }
    let mut seen_devices = HashMap::<(u32, u32), PathBuf>::new();
    let mut visible = Vec::new();
    for point in order {
        let Some(info) = topmost.remove(&point) else {
            continue;
        };
        if !should_display(&info, home) {
            continue;
        }
        let is_bind_of_subdir = info.root != Path::new("/");
        let device_key = (info.major, info.minor);
        let block_backed = info.source.starts_with("/dev/");
        if block_backed && (is_bind_of_subdir || seen_devices.contains_key(&device_key)) {
            continue;
        }
        if block_backed {
            seen_devices.insert(device_key, point.clone());
        }
        visible.push(info);
    }
    visible
}

/// Capacity from `statvfs`, run on a helper thread so a dead network mount
/// cannot freeze the caller.
pub fn capacity(path: &Path, timeout: Duration) -> Option<(u64, u64)> {
    let path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let (sender, receiver) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("statvfs".into())
        .spawn(move || {
            let _ = sender.send(statvfs(&path));
        })
        .ok()?;
    receiver.recv_timeout(timeout).ok().flatten()
}

#[allow(unsafe_code, reason = "statvfs is the POSIX capacity API")]
fn statvfs(path: &CString) -> Option<(u64, u64)> {
    // SAFETY: zeroed statvfs is a valid out-parameter; `path` is NUL-terminated.
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: both pointers are live for the duration of the call.
    if unsafe { libc::statvfs(path.as_ptr(), &raw mut stat) } != 0 {
        return None;
    }
    let fragment = stat.f_frsize.max(1);
    Some((
        stat.f_blocks.saturating_mul(fragment),
        stat.f_bavail.saturating_mul(fragment),
    ))
}

/// Device facts read from sysfs for one block device number.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct BlockFacts {
    pub kind: Option<DriveKind>,
    pub is_loop: bool,
    pub ejectable: bool,
}

/// Classifies a block device via `<sysfs>/dev/block/MAJ:MIN`.
pub fn block_facts(sysfs: &Path, major: u32, minor: u32) -> BlockFacts {
    let link = sysfs.join("dev/block").join(format!("{major}:{minor}"));
    let Ok(device) = std::fs::canonicalize(&link) else {
        return BlockFacts::default();
    };
    let name = device
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    // Partitions carry a `partition` file; their whole disk is the parent.
    let disk = if device.join("partition").exists() {
        device
            .parent()
            .map_or_else(|| device.clone(), Path::to_owned)
    } else {
        device.clone()
    };
    let read_flag = |file: &str| {
        std::fs::read_to_string(disk.join(file)).is_ok_and(|value| value.trim() == "1")
    };
    let is_loop = name.starts_with("loop") || disk.join("loop").is_dir();
    let usb = device.to_string_lossy().contains("/usb");
    let optical = name.starts_with("sr");
    let removable = read_flag("removable") || usb;
    let kind = if optical {
        DriveKind::Optical
    } else if removable || is_loop {
        DriveKind::Removable
    } else {
        DriveKind::Fixed
    };
    BlockFacts {
        kind: Some(kind),
        is_loop,
        ejectable: removable || optical,
    }
}

/// Maps `/dev/disk/by-label/<escaped label>` symlinks to their device nodes.
pub fn labels_by_device(by_label: &Path) -> HashMap<PathBuf, String> {
    let mut labels = HashMap::new();
    let Ok(entries) = std::fs::read_dir(by_label) else {
        return labels;
    };
    for entry in entries.flatten() {
        let Ok(target) = std::fs::canonicalize(entry.path()) else {
            continue;
        };
        let label = decode_udev_label(&entry.file_name().to_string_lossy());
        labels.insert(target, label);
    }
    labels
}

/// Decodes udev's `\x20` escapes in by-label names.
pub fn decode_udev_label(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\\'
            && bytes.get(index + 1) == Some(&b'x')
            && let Some(hex) = value.get(index + 2..index + 4)
            && let Ok(byte) = u8::from_str_radix(hex, 16)
        {
            output.push(byte);
            index += 4;
            continue;
        }
        output.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&output).into_owned()
}

/// Reads the live mount table and returns the user-visible "This PC" mounts.
///
/// # Errors
///
/// Returns the error from reading `/proc/self/mountinfo`.
pub fn list_visible_mounts(home: &Path) -> std::io::Result<Vec<VisibleMount>> {
    let text = std::fs::read_to_string("/proc/self/mountinfo")?;
    let labels = labels_by_device(Path::new("/dev/disk/by-label"));
    Ok(classify(
        visible_mount_infos(parse_mountinfo(&text), home),
        Path::new("/sys"),
        &labels,
        |path, network| {
            capacity(
                path,
                if network {
                    Duration::from_millis(800)
                } else {
                    Duration::from_secs(2)
                },
            )
        },
    ))
}

/// Joins parsed mounts with device facts and capacity.
pub fn classify<S: std::hash::BuildHasher>(
    infos: Vec<MountInfo>,
    sysfs: &Path,
    labels: &HashMap<PathBuf, String, S>,
    mut capacity_of: impl FnMut(&Path, bool) -> Option<(u64, u64)>,
) -> Vec<VisibleMount> {
    infos
        .into_iter()
        .map(|info| {
            let network = is_network_fs(&info.fs_type);
            let device = info.source.starts_with("/dev/").then(|| {
                std::fs::canonicalize(&info.source).unwrap_or_else(|_| info.source.clone().into())
            });
            let facts = if device.is_some() {
                block_facts(sysfs, info.major, info.minor)
            } else {
                BlockFacts::default()
            };
            let kind = if network {
                DriveKind::Network
            } else if matches!(info.fs_type.as_str(), "tmpfs" | "ramfs") {
                DriveKind::RamDisk
            } else {
                facts.kind.unwrap_or(DriveKind::Unknown)
            };
            let capacity = capacity_of(&info.mount_point, network);
            let user_area = is_user_mount_area(&info.mount_point);
            let can_unmount = info.mount_point != Path::new("/")
                && (network
                    || facts.is_loop
                    || facts.ejectable
                    || user_area
                    || info.fs_type.starts_with("fuse"));
            let volume_label = device
                .as_ref()
                .and_then(|device| labels.get(device).cloned());
            VisibleMount {
                drive: DriveMetadata {
                    kind,
                    availability: if capacity.is_some() {
                        DriveAvailability::Available
                    } else {
                        DriveAvailability::Unknown
                    },
                    volume_label,
                    filesystem_name: Some(info.fs_type.clone()),
                    total_bytes: capacity.map(|(total, _)| total),
                    available_bytes: capacity.map(|(_, available)| available),
                },
                device,
                can_unmount,
                can_eject: facts.ejectable || facts.is_loop,
                info,
            }
        })
        .collect()
}

/// Finds the mount containing `path` (longest mount-point prefix).
pub fn mount_for_path<'a>(mounts: &'a [MountInfo], path: &Path) -> Option<&'a MountInfo> {
    mounts
        .iter()
        .filter(|mount| path.starts_with(&mount.mount_point))
        .max_by_key(|mount| mount.mount_point.components().count())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\
22 1 0:21 / /proc rw,nosuid,nodev,noexec,relatime shared:12 - proc proc rw
24 1 0:5 / /dev rw,nosuid,relatime shared:2 - devtmpfs udev rw,size=8G
26 1 0:25 / /run rw,nosuid,nodev,noexec,relatime shared:5 - tmpfs tmpfs rw,size=1G
28 1 259:2 / / rw,relatime shared:1 - ext4 /dev/nvme0n1p2 rw,errors=remount-ro
30 28 259:1 / /boot/efi rw,relatime shared:3 - vfat /dev/nvme0n1p1 rw
31 28 7:1 / /snap/core/1 ro,nodev,relatime shared:9 - squashfs /dev/loop1 ro
40 26 8:17 / /media/u/USB\\040Stick rw,nosuid,nodev,relatime shared:20 - vfat /dev/sdb1 rw
41 28 0:50 / /mnt/share rw,relatime shared:21 - cifs //nas/share rw
42 28 0:51 / /mnt/ram rw,relatime shared:22 - tmpfs tmpfs rw
43 28 259:2 /home/u/src /srv/bind rw,relatime shared:1 - ext4 /dev/nvme0n1p2 rw
44 28 0:52 / /home/u/remote rw,relatime shared:23 - fuse.sshfs u@h:/ rw
45 28 0:53 / /home/u/.cache/doc rw,relatime shared:24 - fuse.portal portal rw
46 28 259:3 / /data rw,relatime shared:25 - xfs /dev/nvme0n1p3 rw
";

    #[test]
    fn parses_mountinfo_with_escapes() {
        let infos = parse_mountinfo(SAMPLE);
        assert_eq!(infos.len(), 13);
        let usb = &infos[6];
        assert_eq!(usb.mount_point, Path::new("/media/u/USB Stick"));
        assert_eq!((usb.major, usb.minor), (8, 17));
        assert_eq!(usb.fs_type, "vfat");
        assert_eq!(usb.source, "/dev/sdb1");
        assert!(infos[5].read_only);
        assert!(!infos[3].read_only);
    }

    #[test]
    fn filters_virtual_and_system_mounts() {
        let visible = visible_mount_infos(parse_mountinfo(SAMPLE), Path::new("/home/u"));
        let points: Vec<_> = visible
            .iter()
            .map(|info| info.mount_point.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            points,
            vec![
                "/",
                "/media/u/USB Stick",
                "/mnt/share",
                "/mnt/ram",
                "/home/u/remote",
                "/data"
            ]
        );
    }

    #[test]
    fn topmost_overmount_wins() {
        let text = "\
50 1 8:1 / /media/u/x rw - ext4 /dev/sda1 rw
51 50 8:2 / /media/u/x rw - ext4 /dev/sda2 rw
";
        let visible = visible_mount_infos(parse_mountinfo(text), Path::new("/home/u"));
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].source, "/dev/sda2");
    }

    #[test]
    fn classifies_with_fake_sysfs() {
        let temp = tempfile::tempdir().unwrap();
        let sys = temp.path();
        let usb_disk = sys.join("devices/pci0000:00/usb1/1-1/block/sdb");
        std::fs::create_dir_all(usb_disk.join("sdb1")).unwrap();
        std::fs::write(usb_disk.join("removable"), "1\n").unwrap();
        std::fs::write(usb_disk.join("sdb1/partition"), "1\n").unwrap();
        std::fs::create_dir_all(sys.join("dev/block")).unwrap();
        std::os::unix::fs::symlink(usb_disk.join("sdb1"), sys.join("dev/block/8:17")).unwrap();
        let facts = block_facts(sys, 8, 17);
        assert_eq!(facts.kind, Some(DriveKind::Removable));
        assert!(facts.ejectable);

        let infos = visible_mount_infos(parse_mountinfo(SAMPLE), Path::new("/home/u"));
        let mounts = classify(infos, sys, &HashMap::new(), |_, _| Some((100, 40)));
        let usb = mounts
            .iter()
            .find(|mount| mount.info.mount_point == Path::new("/media/u/USB Stick"))
            .unwrap();
        assert_eq!(usb.drive.kind, DriveKind::Removable);
        assert!(usb.can_unmount && usb.can_eject);
        assert_eq!(usb.display_label().as_deref(), Some("USB Stick"));
        let root = mounts
            .iter()
            .find(|mount| mount.info.mount_point == Path::new("/"))
            .unwrap();
        assert!(!root.can_unmount);
        assert_eq!(root.display_label(), None);
        let share = mounts
            .iter()
            .find(|mount| mount.info.mount_point == Path::new("/mnt/share"))
            .unwrap();
        assert_eq!(share.drive.kind, DriveKind::Network);
        assert!(share.can_unmount);
        let ram = mounts
            .iter()
            .find(|mount| mount.info.mount_point == Path::new("/mnt/ram"))
            .unwrap();
        assert_eq!(ram.drive.kind, DriveKind::RamDisk);
        assert_eq!(ram.drive.total_bytes, Some(100));
    }

    #[test]
    fn decodes_udev_labels_and_finds_containing_mount() {
        assert_eq!(decode_udev_label("My\\x20Disk"), "My Disk");
        let infos = parse_mountinfo(SAMPLE);
        assert_eq!(
            mount_for_path(&infos, Path::new("/media/u/USB Stick/a/b")).map(|mount| mount.mount_id),
            Some(40)
        );
        assert_eq!(
            mount_for_path(&infos, Path::new("/home/u/x")).map(|mount| mount.mount_id),
            Some(28)
        );
    }

    #[test]
    fn live_mount_table_contains_root() {
        let mounts = list_visible_mounts(Path::new("/nonexistent-home")).unwrap();
        assert!(
            mounts
                .iter()
                .any(|mount| mount.info.mount_point == Path::new("/"))
        );
    }
}
