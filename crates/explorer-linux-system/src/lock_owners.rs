//! Lock-owner discovery on Linux: processes holding a path open through
//! `/proc/<pid>/fd`, memory maps, cwd, root, or exe. Closing sends SIGTERM and
//! escalates to SIGKILL after a timeout.
//!
//! `LockOwnerIdentity::creation_time_100ns` carries the process start time in
//! clock ticks since boot (`/proc/<pid>/stat` field 22) on Linux. Together
//! with the pid it rejects reused pids exactly like the Windows creation time.

use std::{
    collections::HashMap,
    ffi::OsStr,
    os::unix::ffi::OsStrExt as _,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use explorer_model::{
    LockOwner, LockOwnerApplicationType, LockOwnerCloseOutcome, LockOwnerCloseResult,
    LockOwnerEligibility, LockOwnerIdentity,
};

/// How a process references a resource; used only for display ordering.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum HoldKind {
    OpenFile,
    MemoryMap,
    WorkingDirectory,
    Executable,
    Root,
}

/// Facts read from `/proc/<pid>` for one process.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProcessFacts {
    pub pid: u32,
    pub start_ticks: u64,
    pub uid: u32,
    pub name: String,
    pub has_tty: bool,
    pub holds: Vec<HoldKind>,
}

/// Parses `/proc/<pid>/stat`, returning `(comm, tty_nr, starttime)`.
pub fn parse_stat(text: &str) -> Option<(String, i64, u64)> {
    // comm may contain spaces and parentheses; it ends at the last ')'.
    let open = text.find('(')?;
    let close = text.rfind(')')?;
    let comm = text.get(open + 1..close)?.to_owned();
    let rest: Vec<&str> = text.get(close + 1..)?.split_whitespace().collect();
    // rest[0] is field 3 (state); tty_nr is field 7; starttime is field 22.
    let tty = rest.get(4)?.parse().ok()?;
    let start = rest.get(19)?.parse().ok()?;
    Some((comm, tty, start))
}

/// Reads the real uid from `/proc/<pid>/status`.
pub fn parse_status_uid(text: &str) -> Option<u32> {
    text.lines()
        .find_map(|line| line.strip_prefix("Uid:"))
        .and_then(|values| values.split_whitespace().next())
        .and_then(|uid| uid.parse().ok())
}

/// Extracts mapped file paths from `/proc/<pid>/maps`.
pub fn parse_maps_paths(text: &str) -> impl Iterator<Item = &str> {
    text.lines().filter_map(|line| {
        // address perms offset dev inode pathname
        let mut fields = line.splitn(6, ' ');
        for _ in 0..5 {
            fields.next()?;
        }
        let path = fields.next()?.trim_start();
        path.starts_with('/')
            .then(|| path.trim_end_matches(" (deleted)"))
    })
}

/// True when `candidate` is `target` or (for a directory target) inside it.
pub fn path_matches(candidate: &Path, target: &Path, target_is_directory: bool) -> bool {
    candidate == target || (target_is_directory && candidate.starts_with(target))
}

fn read_link(path: PathBuf) -> Option<PathBuf> {
    std::fs::read_link(path).ok()
}

/// Paths one process references (cwd, chroot, exe, open fds, mapped files), read once.
fn process_references(directory: &Path) -> Vec<(PathBuf, HoldKind)> {
    let mut references = Vec::new();
    for (link, kind) in [
        ("cwd", HoldKind::WorkingDirectory),
        ("root", HoldKind::Root),
        ("exe", HoldKind::Executable),
    ] {
        if let Some(path) = read_link(directory.join(link))
            // `/` as root is universal; only report chroots into the target.
            && !(kind == HoldKind::Root && path == Path::new("/"))
        {
            references.push((path, kind));
        }
    }
    if let Ok(entries) = std::fs::read_dir(directory.join("fd")) {
        for entry in entries.flatten() {
            if let Some(path) = read_link(entry.path()) {
                references.push((path, HoldKind::OpenFile));
            }
        }
    }
    if let Ok(maps) = std::fs::read_to_string(directory.join("maps")) {
        references
            .extend(parse_maps_paths(&maps).map(|path| (PathBuf::from(path), HoldKind::MemoryMap)));
    }
    references
}

/// Kinds of reference that hit `target`, sorted and without duplicates.
fn holds_for(
    references: &[(PathBuf, HoldKind)],
    target: &Path,
    is_directory: bool,
) -> Vec<HoldKind> {
    let mut holds: Vec<HoldKind> = references
        .iter()
        .filter(|(path, _)| path_matches(path, target, is_directory))
        .map(|(_, kind)| *kind)
        .collect();
    holds.sort();
    holds.dedup();
    holds
}

fn process_facts(directory: &Path, pid: u32, holds: Vec<HoldKind>) -> Option<ProcessFacts> {
    let stat = std::fs::read_to_string(directory.join("stat")).ok()?;
    let (comm, tty, start_ticks) = parse_stat(&stat)?;
    let uid = std::fs::read_to_string(directory.join("status"))
        .ok()
        .and_then(|status| parse_status_uid(&status))?;
    let name = display_name(directory).unwrap_or(comm);
    Some(ProcessFacts {
        pid,
        start_ticks,
        uid,
        name,
        has_tty: tty != 0,
        holds,
    })
}

/// Inspects one process against the targets. `None` when it holds nothing.
pub fn inspect_process(
    proc_root: &Path,
    pid: u32,
    targets: &[(PathBuf, bool)],
) -> Option<ProcessFacts> {
    let directory = proc_root.join(pid.to_string());
    let references = process_references(&directory);
    let mut holds: Vec<HoldKind> = targets
        .iter()
        .flat_map(|(target, is_directory)| holds_for(&references, target, *is_directory))
        .collect();
    holds.sort();
    holds.dedup();
    if holds.is_empty() {
        return None;
    }
    process_facts(&directory, pid, holds)
}

/// Executable basename from cmdline argv[0], falling back to comm.
fn display_name(directory: &Path) -> Option<String> {
    let cmdline = std::fs::read(directory.join("cmdline")).ok()?;
    let argv0 = cmdline.split(|byte| *byte == 0).next()?;
    if argv0.is_empty() {
        return None;
    }
    let name = Path::new(OsStr::from_bytes(argv0)).file_name()?;
    Some(name.to_string_lossy().into_owned())
}

/// Process ids currently listed in `proc_root`.
pub fn list_pids(proc_root: &Path) -> Vec<u32> {
    std::fs::read_dir(proc_root)
        .map(|entries| {
            entries
                .flatten()
                .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
                .collect()
        })
        .unwrap_or_default()
}

/// Classifies the user's ability to close a process.
pub fn eligibility(facts: &ProcessFacts, explorer_pid: u32, user_id: u32) -> LockOwnerEligibility {
    if facts.pid == explorer_pid {
        LockOwnerEligibility::ThisApplication
    } else if facts.pid == 1 {
        LockOwnerEligibility::Critical
    } else if facts.uid == 0 && user_id != 0 {
        LockOwnerEligibility::System
    } else if facts.uid != user_id && user_id != 0 {
        LockOwnerEligibility::Protected
    } else {
        LockOwnerEligibility::Eligible
    }
}

/// Converts process facts into the shared lock-owner contract.
pub fn to_lock_owner(facts: &ProcessFacts, explorer_pid: u32, user_id: u32) -> LockOwner {
    LockOwner {
        identity: LockOwnerIdentity {
            process_id: facts.pid,
            creation_time_100ns: facts.start_ticks,
        },
        display_name: facts.name.clone(),
        application_type: if facts.pid == explorer_pid {
            LockOwnerApplicationType::Explorer
        } else if facts.pid == 1 {
            LockOwnerApplicationType::Critical
        } else if facts.has_tty {
            LockOwnerApplicationType::Console
        } else if facts.uid == 0 {
            LockOwnerApplicationType::Service
        } else {
            LockOwnerApplicationType::Unknown
        },
        restartable: false,
        eligibility: eligibility(facts, explorer_pid, user_id),
    }
}

/// Scans every process for holders of `resources`, stopping at `deadline`.
/// Returns `None` when the deadline elapsed or `cancelled` fired.
pub fn discover(
    resources: &[PathBuf],
    deadline: Instant,
    cancelled: &dyn Fn() -> bool,
) -> Option<Vec<LockOwner>> {
    discover_in(Path::new("/proc"), resources, deadline, cancelled)
}

pub fn discover_in(
    proc_root: &Path,
    resources: &[PathBuf],
    deadline: Instant,
    cancelled: &dyn Fn() -> bool,
) -> Option<Vec<LockOwner>> {
    let targets: Vec<(PathBuf, bool)> = resources
        .iter()
        .map(|path| {
            let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.clone());
            let is_directory = canonical.is_dir();
            (canonical, is_directory)
        })
        .collect();
    let (explorer_pid, user_id) = (std::process::id(), crate::permissions::current_uid());
    let mut owners = HashMap::new();
    for pid in list_pids(proc_root) {
        if cancelled() || Instant::now() >= deadline {
            return None;
        }
        if let Some(facts) = inspect_process(proc_root, pid, &targets) {
            owners.insert(pid, to_lock_owner(&facts, explorer_pid, user_id));
        }
    }
    let mut owners: Vec<_> = owners.into_values().collect();
    owners.sort_by(|left, right| {
        right
            .can_close()
            .cmp(&left.can_close())
            .then_with(|| left.display_name.cmp(&right.display_name))
            .then_with(|| left.identity.process_id.cmp(&right.identity.process_id))
    });
    Some(owners)
}

/// Like [`discover`] for a batch, attributing owners to each resource: one `/proc` pass instead
/// of one per resource. Returns `None` when the deadline elapsed or `cancelled` fired.
pub fn discover_each(
    resources: &[PathBuf],
    deadline: Instant,
    cancelled: &dyn Fn() -> bool,
) -> Option<Vec<Vec<LockOwner>>> {
    discover_each_in(Path::new("/proc"), resources, deadline, cancelled)
}

pub fn discover_each_in(
    proc_root: &Path,
    resources: &[PathBuf],
    deadline: Instant,
    cancelled: &dyn Fn() -> bool,
) -> Option<Vec<Vec<LockOwner>>> {
    let targets: Vec<(PathBuf, bool)> = resources
        .iter()
        .map(|path| {
            let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.clone());
            let is_directory = canonical.is_dir();
            (canonical, is_directory)
        })
        .collect();
    let (explorer_pid, user_id) = (std::process::id(), crate::permissions::current_uid());
    let mut owners = vec![Vec::new(); targets.len()];
    for pid in list_pids(proc_root) {
        if cancelled() || Instant::now() >= deadline {
            return None;
        }
        let directory = proc_root.join(pid.to_string());
        let references = process_references(&directory);
        let mut facts = None;
        for (index, (target, is_directory)) in targets.iter().enumerate() {
            let holds = holds_for(&references, target, *is_directory);
            if holds.is_empty() {
                continue;
            }
            if facts.is_none() {
                facts = process_facts(&directory, pid, holds);
            }
            if let Some(facts) = &facts {
                owners[index].push(to_lock_owner(facts, explorer_pid, user_id));
            }
        }
    }
    Some(owners)
}

/// Current start ticks for `pid`, or `None` when it has exited.
pub fn current_start_ticks(proc_root: &Path, pid: u32) -> Option<u64> {
    let stat = std::fs::read_to_string(proc_root.join(pid.to_string()).join("stat")).ok()?;
    // A zombie still has a stat file but has already released its resources.
    let state = stat.get(stat.rfind(')')? + 2..)?.chars().next()?;
    if state == 'Z' || state == 'X' {
        return None;
    }
    parse_stat(&stat).map(|(_, _, start)| start)
}

#[allow(unsafe_code, reason = "kill(2) is the only process-signalling API")]
fn send_signal(pid: u32, signal: libc::c_int) -> Result<(), std::io::Error> {
    let pid =
        libc::pid_t::try_from(pid).map_err(|_| std::io::Error::from_raw_os_error(libc::ESRCH))?;
    // SAFETY: kill has no memory-safety preconditions; pid is a positive process id.
    if unsafe { libc::kill(pid, signal) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// Timeouts for [`close_owner`].
#[derive(Clone, Copy, Debug)]
pub struct CloseTimeouts {
    pub terminate: Duration,
    pub kill: Duration,
}

impl Default for CloseTimeouts {
    fn default() -> Self {
        Self {
            terminate: Duration::from_secs(5),
            kill: Duration::from_secs(2),
        }
    }
}

/// Sends SIGTERM, waits, then SIGKILL. Identity is re-validated first so a
/// reused pid is never signalled.
pub fn close_owner(
    identity: LockOwnerIdentity,
    timeouts: CloseTimeouts,
    cancelled: &dyn Fn() -> bool,
) -> LockOwnerCloseOutcome {
    let proc_root = Path::new("/proc");
    let result = (|| {
        if identity.process_id == std::process::id() || identity.process_id <= 1 {
            return LockOwnerCloseResult::Protected;
        }
        match current_start_ticks(proc_root, identity.process_id) {
            None => return LockOwnerCloseResult::AlreadyExited,
            Some(start) if start != identity.creation_time_100ns => {
                return LockOwnerCloseResult::StaleIdentity;
            }
            Some(_) => {}
        }
        let exited = |limit: Duration| {
            let started = Instant::now();
            while started.elapsed() < limit {
                if current_start_ticks(proc_root, identity.process_id)
                    != Some(identity.creation_time_100ns)
                {
                    return true;
                }
                if cancelled() {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            false
        };
        if let Err(error) = send_signal(identity.process_id, libc::SIGTERM) {
            return signal_error(&error);
        }
        if exited(timeouts.terminate) {
            return LockOwnerCloseResult::Closed;
        }
        if cancelled() {
            return LockOwnerCloseResult::Refused;
        }
        if let Err(error) = send_signal(identity.process_id, libc::SIGKILL) {
            return signal_error(&error);
        }
        if exited(timeouts.kill) {
            LockOwnerCloseResult::Closed
        } else {
            LockOwnerCloseResult::Timeout
        }
    })();
    LockOwnerCloseOutcome { identity, result }
}

fn signal_error(error: &std::io::Error) -> LockOwnerCloseResult {
    match error.raw_os_error() {
        Some(libc::ESRCH) => LockOwnerCloseResult::AlreadyExited,
        Some(libc::EPERM) => LockOwnerCloseResult::Denied,
        _ => LockOwnerCloseResult::Refused,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn parses_stat_with_odd_comm() {
        let text = "1234 (my (weird) app) S 1 1234 1234 34816 1234 4194560 100 0 0 0 1 2 0 0 20 0 1 0 987654 1000 100 18446744073709551615";
        assert_eq!(
            parse_stat(text),
            Some(("my (weird) app".to_owned(), 34816, 987_654))
        );
    }

    #[test]
    fn parses_maps_and_status() {
        let maps = "7f00-7f01 r-xp 00000000 08:01 1234                       /usr/lib/libc.so.6\n7f01-7f02 rw-p 00000000 00:00 0 \n7f02-7f03 r--p 00000000 08:01 99     /tmp/a b.dat (deleted)\n7f03-7f04 rw-p 00000000 00:00 0                          [heap]\n";
        let paths: Vec<_> = parse_maps_paths(maps).collect();
        assert_eq!(paths, vec!["/usr/lib/libc.so.6", "/tmp/a b.dat"]);
        assert_eq!(
            parse_status_uid("Name:\tx\nUid:\t1000\t1000\t1000\t1000\n"),
            Some(1000)
        );
    }

    #[test]
    fn directory_targets_match_descendants() {
        assert!(path_matches(Path::new("/a/b/c"), Path::new("/a/b"), true));
        assert!(!path_matches(Path::new("/a/bc"), Path::new("/a/b"), true));
        assert!(!path_matches(Path::new("/a/b/c"), Path::new("/a/b"), false));
    }

    #[test]
    fn eligibility_rules() {
        let facts = |pid, uid| ProcessFacts {
            pid,
            start_ticks: 1,
            uid,
            name: "x".into(),
            has_tty: false,
            holds: vec![HoldKind::OpenFile],
        };
        assert_eq!(
            eligibility(&facts(10, 1000), 10, 1000),
            LockOwnerEligibility::ThisApplication
        );
        assert_eq!(
            eligibility(&facts(1, 0), 10, 1000),
            LockOwnerEligibility::Critical
        );
        assert_eq!(
            eligibility(&facts(20, 0), 10, 1000),
            LockOwnerEligibility::System
        );
        assert_eq!(
            eligibility(&facts(20, 1001), 10, 1000),
            LockOwnerEligibility::Protected
        );
        assert_eq!(
            eligibility(&facts(20, 1000), 10, 1000),
            LockOwnerEligibility::Eligible
        );
    }

    #[test]
    fn discovers_and_closes_a_real_holder() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("locked.txt");
        std::fs::write(&file, "x").unwrap();
        // `tail -f` keeps the file open until signalled.
        let mut child = Command::new("tail")
            .arg("-f")
            .arg(&file)
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut owners = Vec::new();
        while Instant::now() < deadline {
            owners = discover(std::slice::from_ref(&file), deadline, &|| false).unwrap();
            if owners.iter().any(|owner| owner.identity.process_id == pid) {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let owner = owners
            .iter()
            .find(|owner| owner.identity.process_id == pid)
            .expect("tail holds the file")
            .clone();
        assert!(owner.can_close());
        assert_eq!(owner.display_name, "tail");
        let each = discover_each(
            &[file.clone(), temp.path().join("absent")],
            deadline,
            &|| false,
        )
        .unwrap();
        assert!(each[0].iter().any(|owner| owner.identity.process_id == pid));
        assert!(each[1].is_empty());
        // Directory resources match descendants too.
        let by_directory = discover(&[temp.path().to_owned()], deadline, &|| false).unwrap();
        assert!(
            by_directory
                .iter()
                .any(|owner| owner.identity.process_id == pid)
        );

        let stale = close_owner(
            LockOwnerIdentity {
                process_id: pid,
                creation_time_100ns: owner.identity.creation_time_100ns + 1,
            },
            CloseTimeouts::default(),
            &|| false,
        );
        assert_eq!(stale.result, LockOwnerCloseResult::StaleIdentity);

        let closed = close_owner(owner.identity, CloseTimeouts::default(), &|| false);
        // The child is a zombie until reaped, which counts as exited.
        assert_eq!(closed.result, LockOwnerCloseResult::Closed);
        let _ = child.wait();
        let again = close_owner(owner.identity, CloseTimeouts::default(), &|| false);
        assert_eq!(again.result, LockOwnerCloseResult::AlreadyExited);
    }
}
