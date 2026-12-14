//! Properties-dialog permission facts: owner, group, rwx bits, chmod/chgrp,
//! and symlink targets.

use std::{
    ffi::{CStr, CString, OsStr},
    os::unix::{
        ffi::OsStrExt as _,
        fs::{MetadataExt as _, PermissionsExt as _},
    },
    path::{Path, PathBuf},
};

/// Permission class (owner / group / others).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PermissionClass {
    Owner,
    Group,
    Others,
}

/// One rwx access bit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Access {
    Read,
    Write,
    Execute,
}

/// Returns the mode bit for `class`/`access`.
pub const fn mode_bit(class: PermissionClass, access: Access) -> u32 {
    let shift = match class {
        PermissionClass::Owner => 6,
        PermissionClass::Group => 3,
        PermissionClass::Others => 0,
    };
    let bit = match access {
        Access::Read => 4,
        Access::Write => 2,
        Access::Execute => 1,
    };
    bit << shift
}

/// Owned permission snapshot for one item (from `lstat`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UnixPermissions {
    /// Full `st_mode` including the file type bits.
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub owner_name: Option<String>,
    pub group_name: Option<String>,
    /// Raw link target for symbolic links.
    pub symlink_target: Option<PathBuf>,
    /// Resolved absolute target, `None` when dangling.
    pub symlink_resolved: Option<PathBuf>,
    /// True when the current user owns the item (or is root) and may chmod.
    pub can_change_mode: bool,
}

impl UnixPermissions {
    /// Reads permissions without following a final symlink.
    ///
    /// # Errors
    ///
    /// Returns the `lstat` error.
    pub fn read(path: &Path) -> std::io::Result<Self> {
        let metadata = std::fs::symlink_metadata(path)?;
        let is_symlink = metadata.file_type().is_symlink();
        let own_uid = current_uid();
        Ok(Self {
            mode: metadata.mode(),
            uid: metadata.uid(),
            gid: metadata.gid(),
            owner_name: user_name(metadata.uid()),
            group_name: group_name(metadata.gid()),
            symlink_target: is_symlink.then(|| std::fs::read_link(path).ok()).flatten(),
            symlink_resolved: is_symlink
                .then(|| std::fs::canonicalize(path).ok())
                .flatten(),
            can_change_mode: own_uid == 0 || own_uid == metadata.uid(),
        })
    }

    pub const fn permission_bits(&self) -> u32 {
        self.mode & 0o7777
    }

    pub const fn has(&self, class: PermissionClass, access: Access) -> bool {
        self.mode & mode_bit(class, access) != 0
    }

    /// `rwxr-xr-x (0755)` style text shared with the details column.
    pub fn symbolic(&self) -> String {
        explorer_model::format_unix_mode(Some(self.mode))
    }
}

/// Returns `bits` with one access bit toggled to `enabled`.
pub const fn with_access(bits: u32, class: PermissionClass, access: Access, enabled: bool) -> u32 {
    let bit = mode_bit(class, access);
    if enabled { bits | bit } else { bits & !bit }
}

/// Applies permission bits (`0o7777` mask) to `path`, following symlinks like chmod(1).
///
/// # Errors
///
/// Returns the chmod error (typically `EPERM` when not the owner).
pub fn set_mode(path: &Path, bits: u32) -> std::io::Result<()> {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(bits & 0o7777))
}

/// Changes only the group of `path` (owner changes require root).
///
/// # Errors
///
/// Returns the lchown error.
pub fn set_group(path: &Path, gid: u32) -> std::io::Result<()> {
    std::os::unix::fs::lchown(path, None, Some(gid))
}

/// Groups the current user may assign with chgrp: primary plus supplementary.
pub fn assignable_groups() -> Vec<(u32, String)> {
    let mut gids = supplementary_groups();
    let primary = current_gid();
    if !gids.contains(&primary) {
        gids.insert(0, primary);
    }
    gids.into_iter()
        .map(|gid| (gid, group_name(gid).unwrap_or_else(|| gid.to_string())))
        .collect()
}

#[allow(unsafe_code, reason = "getuid has no preconditions")]
pub fn current_uid() -> u32 {
    // SAFETY: getuid cannot fail and touches no memory.
    unsafe { libc::getuid() }
}

#[allow(unsafe_code, reason = "getgid has no preconditions")]
pub fn current_gid() -> u32 {
    // SAFETY: getgid cannot fail and touches no memory.
    unsafe { libc::getgid() }
}

#[allow(unsafe_code, reason = "getgroups fills a caller-sized buffer")]
fn supplementary_groups() -> Vec<u32> {
    // SAFETY: a zero size queries the count without writing.
    let count = unsafe { libc::getgroups(0, std::ptr::null_mut()) };
    let Ok(length) = usize::try_from(count) else {
        return Vec::new();
    };
    let mut groups = vec![0 as libc::gid_t; length];
    // SAFETY: the buffer holds `count` entries for the duration of the call.
    let written = unsafe { libc::getgroups(count, groups.as_mut_ptr()) };
    groups.truncate(usize::try_from(written).unwrap_or(0));
    groups
}

/// Looks up the user name for `uid` through NSS.
#[allow(unsafe_code, reason = "getpwuid_r is the reentrant NSS lookup")]
pub fn user_name(uid: u32) -> Option<String> {
    with_passwd(uid, |passwd| {
        // SAFETY: pw_name is a NUL-terminated string inside the live buffer.
        Some(
            unsafe { CStr::from_ptr(passwd.pw_name) }
                .to_string_lossy()
                .into_owned(),
        )
    })
}

/// Home directory from the passwd database.
#[allow(unsafe_code, reason = "getpwuid_r is the reentrant NSS lookup")]
pub fn passwd_home(uid: u32) -> Option<PathBuf> {
    with_passwd(uid, |passwd| {
        // SAFETY: pw_dir is a NUL-terminated string inside the live buffer.
        let bytes = unsafe { CStr::from_ptr(passwd.pw_dir) }.to_bytes();
        Some(PathBuf::from(OsStr::from_bytes(bytes)))
    })
}

#[allow(unsafe_code, reason = "getpwuid_r is the reentrant NSS lookup")]
fn with_passwd<T>(uid: u32, read: impl FnOnce(&libc::passwd) -> Option<T>) -> Option<T> {
    let mut buffer = vec![0 as libc::c_char; 16 * 1024];
    // SAFETY: zeroed passwd is a valid out-parameter.
    let mut passwd: libc::passwd = unsafe { std::mem::zeroed() };
    let mut result = std::ptr::null_mut();
    // SAFETY: every pointer refers to live storage sized as passed.
    let status = unsafe {
        libc::getpwuid_r(
            uid,
            &raw mut passwd,
            buffer.as_mut_ptr(),
            buffer.len(),
            &raw mut result,
        )
    };
    if status != 0 || result.is_null() {
        return None;
    }
    read(&passwd)
}

/// Looks up the group name for `gid` through NSS.
#[allow(unsafe_code, reason = "getgrgid_r is the reentrant NSS lookup")]
pub fn group_name(gid: u32) -> Option<String> {
    let mut buffer = vec![0 as libc::c_char; 64 * 1024];
    // SAFETY: zeroed group is a valid out-parameter.
    let mut group: libc::group = unsafe { std::mem::zeroed() };
    let mut result = std::ptr::null_mut();
    // SAFETY: every pointer refers to live storage sized as passed.
    let status = unsafe {
        libc::getgrgid_r(
            gid,
            &raw mut group,
            buffer.as_mut_ptr(),
            buffer.len(),
            &raw mut result,
        )
    };
    if status != 0 || result.is_null() {
        return None;
    }
    // SAFETY: gr_name is a NUL-terminated string inside the live buffer.
    Some(
        unsafe { CStr::from_ptr(group.gr_name) }
            .to_string_lossy()
            .into_owned(),
    )
}

/// Checks effective access with `access(2)` semantics (`faccessat` + `AT_EACCESS`).
#[allow(unsafe_code, reason = "faccessat is the POSIX access check")]
pub fn effective_access(path: &Path, access: Access) -> bool {
    let Ok(path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    let mode = match access {
        Access::Read => libc::R_OK,
        Access::Write => libc::W_OK,
        Access::Execute => libc::X_OK,
    };
    // SAFETY: path is NUL-terminated and outlives the call.
    unsafe { libc::faccessat(libc::AT_FDCWD, path.as_ptr(), mode, libc::AT_EACCESS) == 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toggles_bits() {
        let bits = 0o644;
        assert_eq!(
            with_access(bits, PermissionClass::Owner, Access::Execute, true),
            0o744
        );
        assert_eq!(
            with_access(bits, PermissionClass::Others, Access::Read, false),
            0o640
        );
        assert_eq!(mode_bit(PermissionClass::Group, Access::Write), 0o020);
    }

    #[test]
    fn reads_and_changes_permissions() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("f");
        std::fs::write(&file, "x").unwrap();
        set_mode(&file, 0o640).unwrap();
        let permissions = UnixPermissions::read(&file).unwrap();
        assert_eq!(permissions.permission_bits(), 0o640);
        assert!(permissions.has(PermissionClass::Owner, Access::Write));
        assert!(!permissions.has(PermissionClass::Others, Access::Read));
        assert!(permissions.can_change_mode);
        assert_eq!(permissions.uid, current_uid());
        assert!(permissions.owner_name.is_some());
        assert!(permissions.symbolic().starts_with("-rw-r-----"));
        assert!(effective_access(&file, Access::Read));
        assert!(!effective_access(&file, Access::Execute));

        let link = temp.path().join("l");
        std::os::unix::fs::symlink("f", &link).unwrap();
        let link_permissions = UnixPermissions::read(&link).unwrap();
        assert_eq!(
            link_permissions.symlink_target.as_deref(),
            Some(Path::new("f"))
        );
        assert_eq!(
            link_permissions.symlink_resolved,
            Some(std::fs::canonicalize(&file).unwrap())
        );
        let dangling = temp.path().join("d");
        std::os::unix::fs::symlink("missing", &dangling).unwrap();
        assert_eq!(
            UnixPermissions::read(&dangling).unwrap().symlink_resolved,
            None
        );

        let groups = assignable_groups();
        assert!(groups.iter().any(|(gid, _)| *gid == current_gid()));
        set_group(&file, current_gid()).unwrap();
    }

    #[test]
    fn resolves_root_names() {
        assert_eq!(user_name(0).as_deref(), Some("root"));
        assert_eq!(group_name(0).as_deref(), Some("root"));
        assert_eq!(passwd_home(0).as_deref(), Some(Path::new("/root")));
    }
}
