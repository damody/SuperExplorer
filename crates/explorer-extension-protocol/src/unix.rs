//! Linux transport and child-lifecycle primitives for the broker protocol.
//!
//! Windows connects app, broker, and worker with anonymous pipes, duplicates capability handles,
//! and places every worker in a kill-on-close Job Object. The Linux equivalents here are:
//!
//! * [`FrameStream`]: the same checked [`Frame`] stream over a `SOCK_STREAM` Unix socket, either a
//!   `socketpair` inherited by one child ([`FrameStream::pair`] / [`FrameStream::from_inherited`])
//!   or a named socket under `$XDG_RUNTIME_DIR` ([`FrameListener`]). Every connection checks the
//!   peer's kernel credentials (`SO_PEERCRED`), so another user can never attach.
//! * [`IsolatedChild`]: spawns a worker in its own process group with `PR_SET_PDEATHSIG`, optional
//!   `PR_SET_NO_NEW_PRIVS`, and resource limits (address space, CPU seconds, open files, no core
//!   dumps). Dropping it kills the whole group, which is the Job Object's
//!   `KILL_ON_JOB_CLOSE` contract.

use std::{
    ffi::OsString,
    fs,
    io::{self, Read as _, Write as _},
    os::{
        fd::{AsFd as _, AsRawFd, FromRawFd as _, OwnedFd, RawFd},
        unix::{
            fs::{DirBuilderExt as _, FileTypeExt as _, MetadataExt as _, PermissionsExt as _},
            net::{UnixListener, UnixStream},
            process::CommandExt as _,
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus},
    thread,
    time::{Duration, Instant},
};

use rustix::process::{Pid, Resource, Rlimit, Signal};

use crate::{Frame, FrameDecoder, ProtocolError};

/// Environment variable naming the inherited socket descriptor of a [`FrameStream::pair`] child.
pub const INHERITED_SOCKET_ENV: &str = "EXPLORER_BROKER_SOCKET_FD";

#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    #[error("broker transport I/O failed: {0}")]
    Io(#[from] io::Error),
    #[error(transparent)]
    Protocol(#[from] ProtocolError),
    #[error("broker peer uid {actual} does not match uid {expected}")]
    PeerRejected { expected: u32, actual: u32 },
    #[error("inherited broker socket is missing or invalid")]
    InvalidInheritedSocket,
    #[error("broker transport timed out")]
    Timeout,
}

impl From<rustix::io::Errno> for TransportError {
    fn from(error: rustix::io::Errno) -> Self {
        Self::Io(error.into())
    }
}

/// A bidirectional, length-checked frame stream over one Unix socket.
#[derive(Debug)]
pub struct FrameStream {
    stream: UnixStream,
    decoder: FrameDecoder,
    maximum: usize,
}

impl FrameStream {
    /// Wraps a connected socket after verifying that the peer runs as the current user.
    ///
    /// # Errors
    /// Returns `PeerRejected` for a foreign uid, or the `SO_PEERCRED` I/O error.
    pub fn new(stream: UnixStream, maximum: usize) -> Result<Self, TransportError> {
        let credentials = rustix::net::sockopt::socket_peercred(stream.as_fd())?;
        let expected = rustix::process::getuid().as_raw();
        let actual = credentials.uid.as_raw();
        if actual != expected {
            return Err(TransportError::PeerRejected { expected, actual });
        }
        Ok(Self {
            stream,
            decoder: FrameDecoder::new(maximum),
            maximum,
        })
    }

    /// Creates a connected parent/child pair. Pass the second half to
    /// [`IsolatedChild::spawn`]; it is inherited under [`INHERITED_SOCKET_ENV`] and the parent's
    /// copy closes when the `OwnedFd` drops after spawning.
    ///
    /// # Errors
    /// Returns the `socketpair` error.
    pub fn pair(maximum: usize) -> Result<(Self, OwnedFd), TransportError> {
        let (parent, child) = UnixStream::pair()?;
        Ok((Self::new(parent, maximum)?, OwnedFd::from(child)))
    }

    /// Adopts the socket a parent passed with [`IsolatedChild::spawn`]. The descriptor must be a
    /// stream socket whose peer is this process's parent.
    ///
    /// # Errors
    /// Returns `InvalidInheritedSocket` when the variable, descriptor, or peer does not match.
    #[allow(
        unsafe_code,
        reason = "the descriptor number comes from the parent and is validated as an open socket \
                  connected to the parent before ownership is taken"
    )]
    pub fn from_inherited(maximum: usize) -> Result<Self, TransportError> {
        let raw: RawFd = std::env::var(INHERITED_SOCKET_ENV)
            .ok()
            .and_then(|value| value.parse().ok())
            .filter(|fd| *fd > 2)
            .ok_or(TransportError::InvalidInheritedSocket)?;
        // SAFETY: `fcntl_getfd` only inspects the descriptor; a closed number yields EBADF.
        let borrowed = unsafe { std::os::fd::BorrowedFd::borrow_raw(raw) };
        rustix::io::fcntl_getfd(borrowed).map_err(|_| TransportError::InvalidInheritedSocket)?;
        let stat =
            rustix::fs::fstat(borrowed).map_err(|_| TransportError::InvalidInheritedSocket)?;
        if rustix::fs::FileType::from_raw_mode(stat.st_mode) != rustix::fs::FileType::Socket {
            return Err(TransportError::InvalidInheritedSocket);
        }
        let peer = rustix::net::sockopt::socket_peercred(borrowed)
            .map_err(|_| TransportError::InvalidInheritedSocket)?;
        if rustix::process::getppid() != Some(peer.pid) {
            return Err(TransportError::InvalidInheritedSocket);
        }
        // SAFETY: the descriptor is open, is a socket connected to our parent, and nothing else in
        // this process owns it (the parent passed it for exactly this adoption).
        let stream = unsafe { UnixStream::from_raw_fd(raw) };
        // Grandchildren must not inherit the broker channel.
        rustix::io::fcntl_setfd(&stream, rustix::io::FdFlags::CLOEXEC)?;
        Self::new(stream, maximum)
    }

    /// Process id of the connected peer.
    ///
    /// # Errors
    /// Returns the `SO_PEERCRED` I/O error.
    pub fn peer_pid(&self) -> Result<u32, TransportError> {
        let credentials = rustix::net::sockopt::socket_peercred(self.stream.as_fd())?;
        Ok(credentials.pid.as_raw_nonzero().get().unsigned_abs())
    }

    /// Bounds every blocking read; `None` waits forever.
    ///
    /// # Errors
    /// Returns the `setsockopt` error.
    pub fn set_read_timeout(&self, timeout: Option<Duration>) -> Result<(), TransportError> {
        self.stream.set_read_timeout(timeout)?;
        Ok(())
    }

    /// Writes one complete frame.
    ///
    /// # Errors
    /// Returns `Oversized` for frames above the stream bound, or the write error.
    pub fn send(&mut self, frame: &Frame) -> Result<(), TransportError> {
        let bytes = frame.encode(self.maximum)?;
        self.stream.write_all(&bytes)?;
        self.stream.flush()?;
        Ok(())
    }

    /// Reads until one complete frame arrives. `Ok(None)` is a clean disconnect on a frame
    /// boundary.
    ///
    /// # Errors
    /// Returns `Timeout` when the read timeout elapses, `UnexpectedEof` for a truncated frame, or
    /// any decode error.
    pub fn recv(&mut self) -> Result<Option<Frame>, TransportError> {
        let mut buffer = [0_u8; 16 * 1024];
        loop {
            if let Some(frame) = self.decoder.next_frame()? {
                return Ok(Some(frame));
            }
            let count = match self.stream.read(&mut buffer) {
                Ok(count) => count,
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    return Err(TransportError::Timeout);
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error.into()),
            };
            if count == 0 {
                std::mem::replace(&mut self.decoder, FrameDecoder::new(self.maximum)).finish()?;
                return Ok(None);
            }
            self.decoder.push(&buffer[..count])?;
        }
    }

    /// Half-closes the write side so the peer reads EOF after pending frames.
    ///
    /// # Errors
    /// Returns the `shutdown` error.
    pub fn finish_writes(&self) -> Result<(), TransportError> {
        self.stream.shutdown(std::net::Shutdown::Write)?;
        Ok(())
    }
}

/// `$XDG_RUNTIME_DIR/superexplorer`, or `/tmp/superexplorer-<uid>` when no runtime dir exists.
/// The directory is created `0700` and must be owned by the current user.
///
/// # Errors
/// Fails when the directory cannot be created or is owned by someone else / shared.
pub fn runtime_socket_dir() -> io::Result<PathBuf> {
    let uid = rustix::process::getuid().as_raw();
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute() && path.is_dir())
        .map_or_else(
            || std::env::temp_dir().join(format!("superexplorer-{uid}")),
            |runtime| runtime.join("superexplorer"),
        );
    ensure_private_dir(&dir)?;
    Ok(dir)
}

fn ensure_private_dir(dir: &Path) -> io::Result<()> {
    match fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    let metadata = fs::symlink_metadata(dir)?;
    if !metadata.is_dir()
        || metadata.uid() != rustix::process::getuid().as_raw()
        || metadata.permissions().mode() & 0o077 != 0
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} is not a private directory", dir.display()),
        ));
    }
    Ok(())
}

/// A named listening socket; the socket file is removed on drop.
#[derive(Debug)]
pub struct FrameListener {
    listener: UnixListener,
    path: PathBuf,
    maximum: usize,
}

impl FrameListener {
    /// Binds `<dir>/<name>.sock`, replacing a stale socket file left by a crashed owner.
    ///
    /// # Errors
    /// Fails for unsafe names, a non-socket file in the way, a live owner, or bind errors.
    pub fn bind(dir: &Path, name: &str, maximum: usize) -> Result<Self, TransportError> {
        if name.is_empty()
            || name.len() > 64
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
            || name.starts_with('.')
        {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid socket name").into());
        }
        ensure_private_dir(dir)?;
        let path = dir.join(format!("{name}.sock"));
        if let Ok(metadata) = fs::symlink_metadata(&path) {
            if !metadata.file_type().is_socket() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "socket path is occupied by a non-socket",
                )
                .into());
            }
            if UnixStream::connect(&path).is_ok() {
                return Err(io::Error::new(
                    io::ErrorKind::AddrInUse,
                    "another process owns this socket",
                )
                .into());
            }
            fs::remove_file(&path)?;
        }
        let listener = UnixListener::bind(&path)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        Ok(Self {
            listener,
            path,
            maximum,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Accepts one same-user connection, waiting at most `timeout`. Connections from other uids
    /// are dropped and waiting continues.
    ///
    /// # Errors
    /// Returns `Timeout` when no acceptable peer connects in time.
    pub fn accept(&self, timeout: Duration) -> Result<FrameStream, TransportError> {
        let deadline = Instant::now() + timeout;
        self.listener.set_nonblocking(true)?;
        loop {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    stream.set_nonblocking(false)?;
                    match FrameStream::new(stream, self.maximum) {
                        Ok(stream) => return Ok(stream),
                        Err(TransportError::PeerRejected { .. }) => {}
                        Err(error) => return Err(error),
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    if Instant::now() >= deadline {
                        return Err(TransportError::Timeout);
                    }
                    thread::sleep(Duration::from_millis(5));
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error.into()),
            }
        }
    }
}

impl Drop for FrameListener {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Connects to a [`FrameListener`] socket.
///
/// # Errors
/// Returns the connect error or `PeerRejected` when the listener runs as another user.
pub fn connect(path: &Path, maximum: usize) -> Result<FrameStream, TransportError> {
    FrameStream::new(UnixStream::connect(path)?, maximum)
}

/// Kernel limits applied inside an isolated child before `exec`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct IsolationLimits {
    /// `RLIMIT_AS`; the Windows worker Job uses 256 MiB of committed memory.
    pub address_space_bytes: Option<u64>,
    /// `RLIMIT_CPU`; the Windows worker Job uses 5 s of user time.
    pub cpu_seconds: Option<u64>,
    /// `RLIMIT_NOFILE`.
    pub open_files: Option<u64>,
    /// Sets `PR_SET_NO_NEW_PRIVS` so setuid helpers cannot raise privileges.
    pub no_new_privileges: bool,
}

impl IsolationLimits {
    /// Limits matching the Windows shell-extension worker Job Object. Address space is larger
    /// than the Windows commit limit because `RLIMIT_AS` also counts reserved mappings.
    pub const WORKER: Self = Self {
        address_space_bytes: Some(1024 * 1024 * 1024),
        cpu_seconds: Some(5),
        open_files: Some(256),
        no_new_privileges: true,
    };
    /// Lifetime coupling only: no resource ceilings (for the long-lived broker supervisor).
    pub const SUPERVISOR: Self = Self {
        address_space_bytes: None,
        cpu_seconds: None,
        open_files: None,
        no_new_privileges: true,
    };
}

/// A child in its own process group that dies with its parent and whose whole group is killed
/// on drop.
///
/// `PR_SET_PDEATHSIG` is tied to the spawning *thread*: spawn from a thread that lives as long as
/// the child should (the broker client thread), never from a short-lived helper thread. Children
/// that call `setsid` leave the group, like Job breakaway on Windows; the death signal still
/// covers the direct child.
#[derive(Debug)]
pub struct IsolatedChild {
    child: Option<Child>,
    group: Pid,
}

impl IsolatedChild {
    /// Spawns `command` isolated per `limits`. When `socket` is given (the child half of
    /// [`FrameStream::pair`]) it is inherited and announced through [`INHERITED_SOCKET_ENV`].
    ///
    /// # Errors
    /// Returns the spawn error, including a failed limit in the child before `exec`.
    #[allow(
        unsafe_code,
        reason = "pre_exec runs only async-signal-safe raw syscalls (prctl, setrlimit, fcntl, \
                  getppid) between fork and exec"
    )]
    pub fn spawn(
        mut command: Command,
        limits: IsolationLimits,
        socket: Option<OwnedFd>,
    ) -> io::Result<Self> {
        let parent = rustix::process::getpid();
        let socket_fd = socket.as_ref().map(AsRawFd::as_raw_fd);
        if let Some(fd) = socket_fd {
            command.env(INHERITED_SOCKET_ENV, OsString::from(fd.to_string()));
        }
        command.process_group(0);
        // SAFETY: the closure allocates nothing and only performs raw syscalls through rustix.
        unsafe {
            command.pre_exec(move || {
                rustix::process::set_parent_process_death_signal(Some(Signal::KILL))?;
                // The parent may have exited between fork and prctl; then the death signal
                // would never fire, so bail out instead of running orphaned.
                if rustix::process::getppid() != Some(parent) {
                    return Err(io::Error::from(io::ErrorKind::BrokenPipe));
                }
                set_limit(Resource::As, limits.address_space_bytes)?;
                set_limit(Resource::Cpu, limits.cpu_seconds)?;
                set_limit(Resource::Nofile, limits.open_files)?;
                set_limit(Resource::Core, Some(0))?;
                if limits.no_new_privileges {
                    rustix::thread::set_no_new_privs(true)?;
                }
                if let Some(fd) = socket_fd {
                    let borrowed = std::os::fd::BorrowedFd::borrow_raw(fd);
                    rustix::io::fcntl_setfd(borrowed, rustix::io::FdFlags::empty())?;
                }
                Ok(())
            });
        }
        let child = command.spawn()?;
        drop(socket);
        let group = Pid::from_child(&child);
        Ok(Self {
            child: Some(child),
            group,
        })
    }

    pub fn id(&self) -> u32 {
        self.group.as_raw_nonzero().get().unsigned_abs()
    }

    /// Takes stdio handles or other `Child` state.
    pub fn child_mut(&mut self) -> Option<&mut Child> {
        self.child.as_mut()
    }

    /// Non-blocking exit check.
    ///
    /// # Errors
    /// Returns the `waitpid` error.
    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        match self.child.as_mut() {
            Some(child) => child.try_wait(),
            None => Ok(None),
        }
    }

    /// Asks the group to stop (SIGTERM), then kills it (SIGKILL) after `grace`, and reaps the
    /// leader.
    ///
    /// # Errors
    /// Returns the `waitpid` error.
    pub fn terminate(&mut self, grace: Duration) -> io::Result<Option<ExitStatus>> {
        let Some(mut child) = self.child.take() else {
            return Ok(None);
        };
        let _ = rustix::process::kill_process_group(self.group, Signal::TERM);
        let deadline = Instant::now() + grace;
        loop {
            if let Some(status) = child.try_wait()? {
                // Leader is gone; stragglers in the group still get the hard stop.
                let _ = rustix::process::kill_process_group(self.group, Signal::KILL);
                return Ok(Some(status));
            }
            if Instant::now() >= deadline {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let _ = rustix::process::kill_process_group(self.group, Signal::KILL);
        child.wait().map(Some)
    }
}

impl Drop for IsolatedChild {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = rustix::process::kill_process_group(self.group, Signal::KILL);
            let _ = child.wait();
        }
    }
}

fn set_limit(resource: Resource, value: Option<u64>) -> io::Result<()> {
    if let Some(value) = value {
        rustix::process::setrlimit(
            resource,
            Rlimit {
                current: Some(value),
                maximum: Some(value),
            },
        )?;
    }
    Ok(())
}

/// SIGTERM, then SIGKILL after `grace`, for a process this program started but no longer holds a
/// `Child` for (the Windows path uses `TerminateProcess`). Ids `0` and `1` and our own pid are
/// refused.
pub fn terminate_process_by_id(process_id: u32, grace: Duration) {
    let Some(pid) = i32::try_from(process_id).ok().and_then(Pid::from_raw) else {
        return;
    };
    if process_id <= 1 || pid == rustix::process::getpid() {
        return;
    }
    if rustix::process::kill_process(pid, Signal::TERM).is_err() {
        return;
    }
    let deadline = Instant::now() + grace;
    while Instant::now() < deadline {
        if rustix::process::test_kill_process(pid).is_err() {
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
    let _ = rustix::process::kill_process(pid, Signal::KILL);
}

#[cfg(test)]
mod tests {
    use std::process::Stdio;

    use super::*;
    use crate::{BrokerRequestId, MAXIMUM_FRAME_BYTES, MessageKind, SessionNonce};

    fn frame(id: u64, payload: &[u8]) -> Frame {
        Frame::new(
            MessageKind::Hello,
            0,
            SessionNonce([7; 16]),
            BrokerRequestId(id),
            payload.to_vec(),
        )
    }

    fn alive(pid: u32) -> bool {
        // A zombie still answers kill(0); read the state to distinguish it.
        fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
            stat.rsplit_once(')')
                .and_then(|(_, rest)| rest.split_whitespace().next())
                .is_some_and(|state| state != "Z")
        })
    }

    fn wait_until(mut condition: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if condition() {
                return true;
            }
            thread::sleep(Duration::from_millis(20));
        }
        false
    }

    #[test]
    fn pair_round_trips_frames_and_reports_clean_eof() {
        let (mut parent, child) = FrameStream::pair(MAXIMUM_FRAME_BYTES).unwrap();
        let mut child = FrameStream::new(UnixStream::from(child), MAXIMUM_FRAME_BYTES).unwrap();
        parent.send(&frame(1, b"hello")).unwrap();
        parent.send(&frame(2, &vec![9; 100_000])).unwrap();
        assert_eq!(child.recv().unwrap(), Some(frame(1, b"hello")));
        assert_eq!(child.recv().unwrap().unwrap().payload.len(), 100_000);
        parent.finish_writes().unwrap();
        assert_eq!(child.recv().unwrap(), None);
        assert_eq!(child.peer_pid().unwrap(), std::process::id());
    }

    #[test]
    fn truncated_frame_and_timeout_are_errors() {
        let (left, right) = UnixStream::pair().unwrap();
        let mut reader = FrameStream::new(right, MAXIMUM_FRAME_BYTES).unwrap();
        reader
            .set_read_timeout(Some(Duration::from_millis(30)))
            .unwrap();
        assert!(matches!(reader.recv(), Err(TransportError::Timeout)));
        let bytes = frame(3, b"partial").encode(MAXIMUM_FRAME_BYTES).unwrap();
        (&left).write_all(&bytes[..20]).unwrap();
        drop(left);
        reader.set_read_timeout(None).unwrap();
        assert!(matches!(
            reader.recv(),
            Err(TransportError::Protocol(ProtocolError::UnexpectedEof))
        ));
    }

    #[test]
    fn listener_accepts_same_user_and_cleans_up() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("rt");
        let listener = FrameListener::bind(&root, "broker-test", MAXIMUM_FRAME_BYTES).unwrap();
        let path = listener.path().to_owned();
        assert_eq!(
            fs::metadata(&root).unwrap().permissions().mode() & 0o777,
            0o700
        );
        let client = thread::spawn(move || {
            let mut stream = connect(&path, MAXIMUM_FRAME_BYTES).unwrap();
            stream.send(&frame(5, b"ping")).unwrap();
        });
        let mut server = listener.accept(Duration::from_secs(5)).unwrap();
        assert_eq!(server.recv().unwrap(), Some(frame(5, b"ping")));
        client.join().unwrap();
        assert!(matches!(
            FrameListener::bind(&root, "../escape", MAXIMUM_FRAME_BYTES),
            Err(TransportError::Io(_))
        ));
        let socket = listener.path().to_owned();
        drop(listener);
        assert!(!socket.exists());
    }

    #[test]
    fn stale_socket_is_replaced_but_live_one_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("rt");
        let first = FrameListener::bind(&root, "single", MAXIMUM_FRAME_BYTES).unwrap();
        assert!(FrameListener::bind(&root, "single", MAXIMUM_FRAME_BYTES).is_err());
        let path = first.path().to_owned();
        drop(first);
        // Simulate a crashed owner: std's listener leaves its socket file behind on drop.
        drop(UnixListener::bind(&path).unwrap());
        assert!(path.exists());
        let _second = FrameListener::bind(&root, "single", MAXIMUM_FRAME_BYTES).unwrap();
    }

    #[test]
    fn shared_runtime_dir_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let shared = dir.path().join("shared");
        fs::create_dir(&shared).unwrap();
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(FrameListener::bind(&shared, "x", MAXIMUM_FRAME_BYTES).is_err());
    }

    #[test]
    fn isolated_child_gets_limits_group_and_socket() {
        let (mut parent, child_socket) = FrameStream::pair(MAXIMUM_FRAME_BYTES).unwrap();
        let mut command = Command::new("/bin/sh");
        command.args([
            "-c",
            // Report the inherited fd, limits, and process group through the socket fd.
            r#"printf '%s %s %s %s' "$EXPLORER_BROKER_SOCKET_FD" "$(ulimit -t)" "$(ulimit -c)" "$(cut -d' ' -f5 /proc/$$/stat)" >&"$EXPLORER_BROKER_SOCKET_FD""#,
        ]);
        command.stdout(Stdio::null());
        let mut child =
            IsolatedChild::spawn(command, IsolationLimits::WORKER, Some(child_socket)).unwrap();
        let status = child.child_mut().unwrap().wait().unwrap();
        assert!(status.success(), "{status:?}");
        let mut text = String::new();
        parent.stream.read_to_string(&mut text).unwrap();
        let fields = text.split(' ').collect::<Vec<_>>();
        assert_eq!(fields.len(), 4, "{text:?}");
        assert!(fields[0].parse::<i32>().unwrap() > 2);
        assert_eq!(fields[1], "5");
        assert_eq!(fields[2], "0");
        assert_eq!(fields[3], child.id().to_string());
    }

    #[test]
    fn dropping_isolated_child_kills_whole_group() {
        let mut command = Command::new("/bin/sh");
        // The grandchild inherits the group; print its pid then wait.
        command.args(["-c", "sleep 60 & echo $!; wait"]);
        command.stdout(Stdio::piped());
        let mut child = IsolatedChild::spawn(command, IsolationLimits::SUPERVISOR, None).unwrap();
        let leader = child.id();
        let mut stdout = child.child_mut().unwrap().stdout.take().unwrap();
        let mut line = Vec::new();
        let mut byte = [0_u8; 1];
        while stdout.read(&mut byte).unwrap() == 1 && byte[0] != b'\n' {
            line.push(byte[0]);
        }
        let grandchild: u32 = String::from_utf8(line).unwrap().trim().parse().unwrap();
        assert!(alive(leader) && alive(grandchild));
        drop(child);
        assert!(wait_until(|| !alive(grandchild)), "grandchild survived");
        assert!(!alive(leader));
    }

    #[test]
    fn child_dies_with_spawning_thread() {
        // PR_SET_PDEATHSIG fires when the *thread* that forked exits, which is also how the
        // signal fires when the whole parent process dies. Spawn from a short-lived thread and
        // leak the guard so only the death signal can stop the child.
        let pid = thread::spawn(|| {
            let mut command = Command::new("/bin/sleep");
            command.arg("60");
            let child = IsolatedChild::spawn(command, IsolationLimits::SUPERVISOR, None).unwrap();
            let pid = child.id();
            std::mem::forget(child);
            pid
        })
        .join()
        .unwrap();
        assert!(
            wait_until(|| !alive(pid)),
            "child outlived its parent thread"
        );
    }

    #[test]
    fn terminate_process_by_id_refuses_self_and_init() {
        terminate_process_by_id(0, Duration::ZERO);
        terminate_process_by_id(1, Duration::ZERO);
        terminate_process_by_id(std::process::id(), Duration::ZERO);
    }
}
