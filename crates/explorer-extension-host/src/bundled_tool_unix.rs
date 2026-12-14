//! Linux bundled-tool execution: the counterpart of `bundled_tool.rs`'s suspended process in a
//! kill-on-close Job Object.
//!
//! * The payload is opened `O_RDONLY | O_NOFOLLOW` and hashed on every execution; the child then
//!   `execve`s `/proc/self/fd/<n>` — the very descriptor that was hashed — so a path swapped
//!   after attestation can never run (Windows gets this from denying write/delete sharing).
//! * The child gets its own process group, `PR_SET_PDEATHSIG(SIGKILL)`, no core dumps, an empty
//!   environment except `TMPDIR`, and no inherited descriptors besides stdio and the payload.
//! * Timeout, cancellation, and drop kill the whole group (`kill(-pgid, SIGKILL)`), the Job
//!   Object's `TerminateJobObject` / `KILL_ON_JOB_CLOSE` contract.
#![allow(unsafe_code)]

use crate::runtime_authority::{AuthorityAdapterV1, AuthorityEnvelopeV1, RuntimeAuthorityV1};
use explorer_extension_api::{
    AbiToolExecutorV1, MAX_TOOL_ARGUMENT_BYTES_V1, MAX_TOOL_ARGUMENTS_V1, MAX_TOOL_OUTPUT_BYTES_V1,
    ToolExecuteOutcomeV1, ToolExecuteRequestV1, ToolExecuteStatusV1, ToolHandleV1,
};
use sha2::{Digest, Sha256};
use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Seek, SeekFrom},
    os::{
        fd::AsRawFd as _,
        unix::{
            fs::OpenOptionsExt as _,
            process::{CommandExt as _, ExitStatusExt as _},
        },
    },
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

/// A spawned tool process group, killed as a whole on drop.
struct ToolProcessV1 {
    child: Child,
    group: libc::pid_t,
    reaped: bool,
}

impl ToolProcessV1 {
    fn kill_group(&self) {
        // SAFETY: plain syscall on the group this executor created; a stale id only yields ESRCH
        // because the leader is not reaped (its id stays reserved) until `wait` below.
        unsafe {
            libc::kill(-self.group, libc::SIGKILL);
        }
    }

    fn terminate_and_reap(&mut self) {
        self.kill_group();
        if !self.reaped {
            let _ = self.child.wait();
            self.reaped = true;
        }
    }
}

impl Drop for ToolProcessV1 {
    fn drop(&mut self) {
        self.terminate_and_reap();
    }
}

fn spawn_from_attested_descriptor(
    payload: &File,
    arguments: &[String],
) -> io::Result<ToolProcessV1> {
    let descriptor = payload.as_raw_fd();
    let parent = unsafe { libc::getpid() };
    let mut command = Command::new(format!("/proc/self/fd/{descriptor}"));
    command
        .args(arguments)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    if let Some(temporary) = std::env::var_os("TMPDIR") {
        command.env("TMPDIR", temporary);
    }
    // SAFETY: the closure only performs async-signal-safe syscalls between fork and exec.
    unsafe {
        command.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL as libc::c_ulong) != 0 {
                return Err(io::Error::last_os_error());
            }
            if libc::getppid() != parent {
                return Err(io::Error::from(io::ErrorKind::BrokenPipe));
            }
            let no_core = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            if libc::setrlimit(libc::RLIMIT_CORE, &raw const no_core) != 0 {
                return Err(io::Error::last_os_error());
            }
            // The attested descriptor must survive exec so `/proc/self/fd/<n>` (and a script
            // interpreter reopening it) resolves to the hashed object.
            let flags = libc::fcntl(descriptor, libc::F_GETFD);
            if flags < 0 || libc::fcntl(descriptor, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = command.spawn()?;
    let group = libc::pid_t::try_from(child.id()).map_err(io::Error::other)?;
    Ok(ToolProcessV1 {
        child,
        group,
        reaped: false,
    })
}

fn bounded_pipe(
    mut pipe: impl Read + Send + 'static,
    limit: usize,
) -> thread::JoinHandle<io::Result<Vec<u8>>> {
    thread::spawn(move || {
        let mut bytes = Vec::new();
        pipe.by_ref()
            .take(limit as u64 + 1)
            .read_to_end(&mut bytes)?;
        Ok(bytes)
    })
}

#[derive(Clone)]
struct AttestedToolExecutorV1 {
    executable: PathBuf,
    /// Descriptor of the object attested at mint time. Unix cannot deny a same-user rename
    /// through an open descriptor, so every execution re-attests and runs the freshly hashed
    /// descriptor instead.
    _attested_payload: Arc<File>,
    size: u64,
    sha256: [u8; 32],
    authority: BundledToolAuthorityV1,
}

/// Opaque use-time grant minted only from one sealed contribution declaring
/// `tools.execute_bundled`. It contains no executable path or plugin bytes.
#[derive(Clone)]
pub struct BundledToolAuthorityV1 {
    runtime: Arc<RuntimeAuthorityV1>,
    envelope: AuthorityEnvelopeV1,
}

impl std::fmt::Debug for BundledToolAuthorityV1 {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("BundledToolAuthorityV1")
            .finish_non_exhaustive()
    }
}

impl BundledToolAuthorityV1 {
    pub(crate) fn from_host(
        runtime: Arc<RuntimeAuthorityV1>,
        envelope: AuthorityEnvelopeV1,
    ) -> Self {
        Self { runtime, envelope }
    }

    fn revalidate(&self) -> bool {
        self.runtime
            .revalidate(&self.envelope, AuthorityAdapterV1::Tool)
            .is_ok()
    }
}

impl AbiToolExecutorV1 for AttestedToolExecutorV1 {
    fn execute(&self, request: ToolExecuteRequestV1) -> ToolExecuteOutcomeV1 {
        let rejected = || outcome(ToolExecuteStatusV1::REJECTED, -1, Vec::new(), Vec::new());
        let failed = || outcome(ToolExecuteStatusV1::FAILED, -1, Vec::new(), Vec::new());
        if !self.authority.revalidate()
            || request.arguments.len() > MAX_TOOL_ARGUMENTS_V1
            || request
                .arguments
                .iter()
                .any(|v| v.len() > MAX_TOOL_ARGUMENT_BYTES_V1)
            || request.max_output_bytes as usize > MAX_TOOL_OUTPUT_BYTES_V1
            || request.timeout_millis == 0
        {
            return rejected();
        }
        let Ok((verified_payload, size, sha256)) = open_and_attest_payload(&self.executable) else {
            return rejected();
        };
        if size != self.size || sha256 != self.sha256 {
            return rejected();
        }
        if !self.authority.revalidate() {
            return rejected();
        }
        let arguments = request
            .arguments
            .iter()
            .map(|value| value.as_str().to_owned())
            .collect::<Vec<_>>();
        let Ok(mut process) = spawn_from_attested_descriptor(&verified_payload, &arguments) else {
            return failed();
        };
        drop(verified_payload);
        let (Some(stdout), Some(stderr)) =
            (process.child.stdout.take(), process.child.stderr.take())
        else {
            return failed();
        };
        let stdout = bounded_pipe(stdout, request.max_output_bytes as usize);
        let stderr = bounded_pipe(stderr, request.max_output_bytes as usize);
        let deadline = Instant::now() + Duration::from_millis(u64::from(request.timeout_millis));
        let status = loop {
            if !self.authority.revalidate() {
                process.terminate_and_reap();
                let _ = stdout.join();
                let _ = stderr.join();
                return outcome(ToolExecuteStatusV1::CANCELLED, -1, Vec::new(), Vec::new());
            }
            match process.child.try_wait() {
                Ok(Some(status)) => {
                    process.reaped = true;
                    break status;
                }
                Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(5)),
                Ok(None) => {
                    process.terminate_and_reap();
                    let _ = stdout.join();
                    let _ = stderr.join();
                    return outcome(ToolExecuteStatusV1::TIMED_OUT, -1, Vec::new(), Vec::new());
                }
                Err(_) => return failed(),
            }
        };
        // Descendants that kept the pipes open must not outlive the tool.
        process.kill_group();
        // A failed exec (bad ELF, missing interpreter) surfaces as the spawn error above; a
        // signal-terminated tool reports 128 + signal like a shell.
        let exit_code = status
            .code()
            .or_else(|| status.signal().map(|signal| 128 + signal))
            .unwrap_or(-1);
        let stdout = stdout.join().ok().and_then(Result::ok).unwrap_or_default();
        let stderr = stderr.join().ok().and_then(Result::ok).unwrap_or_default();
        let limit = request.max_output_bytes as usize;
        if stdout.len().saturating_add(stderr.len()) > limit {
            return outcome(
                ToolExecuteStatusV1::OUTPUT_TRUNCATED,
                exit_code,
                stdout.into_iter().take(limit).collect(),
                Vec::new(),
            );
        }
        outcome(ToolExecuteStatusV1::COMPLETED, exit_code, stdout, stderr)
    }
}

fn attest_file(file: &File) -> io::Result<(u64, [u8; 32])> {
    let mut file = file.try_clone()?;
    file.seek(SeekFrom::Start(0))?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "attested tool payload is not a regular file",
        ));
    }
    let mut digest = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
    }
    Ok((metadata.len(), digest.finalize().into()))
}

fn open_and_attest_payload(path: &PathBuf) -> io::Result<(Arc<File>, u64, [u8; 32])> {
    let file = Arc::new(
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)?,
    );
    let (size, sha256) = attest_file(&file)?;
    Ok((file, size, sha256))
}

fn outcome(
    status: ToolExecuteStatusV1,
    exit_code: i32,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
) -> ToolExecuteOutcomeV1 {
    ToolExecuteOutcomeV1 {
        status,
        exit_code,
        stdout: stdout.into(),
        stderr: stderr.into(),
    }
}

/// Mint only after the package validator has checked target, digest, size, and license inventory.
///
/// # Errors
///
/// Returns `NotFound` for a relative or missing payload, or the open/attestation error.
pub fn mint_attested_tool_handle_v1(
    executable: PathBuf,
    authority: BundledToolAuthorityV1,
) -> Result<ToolHandleV1, io::Error> {
    if !executable.is_absolute() || !executable.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "attested tool payload unavailable",
        ));
    }
    let executable = executable.canonicalize()?;
    let (attested_payload, size, sha256) = open_and_attest_payload(&executable)?;
    Ok(ToolHandleV1::from_host(AttestedToolExecutorV1 {
        executable,
        _attested_payload: attested_payload,
        size,
        sha256,
        authority,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime_authority::AuthorityClaimsV1;
    use std::io::Write;

    fn tool_authority_for(capability: &str) -> BundledToolAuthorityV1 {
        let runtime = Arc::new(RuntimeAuthorityV1::new().unwrap());
        let envelope = runtime
            .issue(AuthorityClaimsV1 {
                package_id: "tool-test".into(),
                feature_id: "tool".into(),
                interface_id: "tool".into(),
                incarnation: 1,
                capability: capability.into(),
                authorized_root_sha256: "a".repeat(64),
                location_generation: 1,
                item_generation: 1,
                refresh_generation: 1,
                container_generation: 1,
                job_generation: 1,
            })
            .unwrap();
        BundledToolAuthorityV1::from_host(runtime, envelope)
    }

    fn tool_authority() -> BundledToolAuthorityV1 {
        tool_authority_for("tools.execute_bundled")
    }

    fn request(
        test_name: &str,
        timeout_millis: u32,
        max_output_bytes: u32,
    ) -> ToolExecuteRequestV1 {
        ToolExecuteRequestV1 {
            arguments: vec![
                "--exact".into(),
                format!("bundled_tool::tests::{test_name}").into(),
                "--nocapture".into(),
                "--test-threads=1".into(),
            ]
            .into(),
            timeout_millis,
            max_output_bytes,
        }
    }

    #[test]
    fn child_fixture_echo() {
        if std::env::args().any(|argument| argument == "--exact") {
            assert!(std::env::var_os("PATH").is_none());
            assert!(std::env::var_os("HOME").is_none());
        }
        println!("shell-free-child-ok");
    }

    #[test]
    fn child_fixture_large_output() {
        println!("{}", "x".repeat(16 * 1024));
        eprintln!("{}", "y".repeat(16 * 1024));
    }

    #[test]
    fn child_fixture_slow() {
        thread::sleep(Duration::from_millis(1_000));
    }

    #[test]
    fn child_fixture_nonzero_exit() {
        if std::env::args().any(|argument| argument == "--exact") {
            panic!("intentional nonzero fixture");
        }
    }

    #[test]
    fn attested_descriptor_process_completes_with_allowlisted_environment() {
        let executable = std::env::current_exe().unwrap().canonicalize().unwrap();
        let handle = mint_attested_tool_handle_v1(executable, tool_authority()).unwrap();
        let result = handle.execute(request("child_fixture_echo", 10_000, 4_096));
        assert_eq!(result.status, ToolExecuteStatusV1::COMPLETED);
        assert_eq!(result.exit_code, 0);
        assert!(String::from_utf8_lossy(&result.stdout).contains("shell-free-child-ok"));
    }

    #[test]
    fn timeout_cancel_and_output_truncation_are_distinct_terminals() {
        let executable = std::env::current_exe().unwrap().canonicalize().unwrap();
        let timed = mint_attested_tool_handle_v1(executable.clone(), tool_authority()).unwrap();
        assert_eq!(
            timed
                .execute(request("child_fixture_slow", 25, 4_096))
                .status,
            ToolExecuteStatusV1::TIMED_OUT
        );

        // A tiny script keeps attestation instant; it also proves interpreters can reopen the
        // inherited `/proc/self/fd/<n>` path.
        let directory = tempfile::tempdir().unwrap();
        let script = directory.path().join("slow-tool");
        std::fs::write(&script, b"#!/bin/sh\necho started\nexec sleep 20\n").unwrap();
        std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        let authority = tool_authority();
        let runtime = Arc::clone(&authority.runtime);
        let cancelled = mint_attested_tool_handle_v1(script, authority).unwrap();
        let started = Instant::now();
        let worker = thread::spawn(move || {
            cancelled.execute(ToolExecuteRequestV1 {
                arguments: Vec::new().into(),
                timeout_millis: 30_000,
                max_output_bytes: 4_096,
            })
        });
        thread::sleep(Duration::from_millis(500));
        runtime.revoke_feature("tool-test", "tool").unwrap();
        assert_eq!(
            worker.join().unwrap().status,
            ToolExecuteStatusV1::CANCELLED
        );
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "group was killed promptly"
        );

        let truncated = mint_attested_tool_handle_v1(executable, tool_authority()).unwrap();
        let result = truncated.execute(request("child_fixture_large_output", 10_000, 128));
        assert_eq!(result.status, ToolExecuteStatusV1::OUTPUT_TRUNCATED);
        assert!(result.stdout.len() <= 128);
        assert!(result.stderr.is_empty());
    }

    #[test]
    fn spawn_failure_and_nonzero_exit_are_truthful() {
        let directory = tempfile::tempdir().unwrap();
        let invalid = directory.path().join("not-a-process");
        std::fs::write(&invalid, b"not an ELF image").unwrap();
        let handle = mint_attested_tool_handle_v1(invalid, tool_authority()).unwrap();
        assert_eq!(
            handle.execute(request("unused", 1_000, 1_024)).status,
            ToolExecuteStatusV1::FAILED
        );

        let executable = std::env::current_exe().unwrap().canonicalize().unwrap();
        let handle = mint_attested_tool_handle_v1(executable, tool_authority()).unwrap();
        let result = handle.execute(request("child_fixture_nonzero_exit", 10_000, 4_096));
        assert_eq!(result.status, ToolExecuteStatusV1::COMPLETED);
        assert_ne!(result.exit_code, 0);
        assert!(String::from_utf8_lossy(&result.stderr).contains("intentional nonzero fixture"));
    }

    #[test]
    fn refuses_path_lookup_and_unbounded_request() {
        assert!(mint_attested_tool_handle_v1(PathBuf::from("tokei"), tool_authority()).is_err());
        let missing = std::env::temp_dir().join("superexplorer-missing-attested-tool");
        assert!(mint_attested_tool_handle_v1(missing, tool_authority()).is_err());
        assert_eq!(MAX_TOOL_OUTPUT_BYTES_V1, 8 * 1024 * 1024);
    }

    #[test]
    fn payload_tampered_or_substituted_after_attestation_is_rejected_before_spawn() {
        let directory = tempfile::tempdir().unwrap();
        let payload = directory.path().join("tool");
        std::fs::copy(std::env::current_exe().unwrap(), &payload).unwrap();
        let handle = mint_attested_tool_handle_v1(payload.clone(), tool_authority()).unwrap();
        File::options()
            .append(true)
            .open(&payload)
            .unwrap()
            .write_all(b"tampered")
            .unwrap();
        let empty = ToolExecuteRequestV1 {
            arguments: Vec::new().into(),
            timeout_millis: 1_000,
            max_output_bytes: 1_024,
        };
        assert_eq!(
            handle.execute(empty.clone()).status,
            ToolExecuteStatusV1::REJECTED
        );

        // Name substitution: Unix allows the rename, but the replacement fails re-attestation.
        let substituted = mint_attested_tool_handle_v1(
            {
                std::fs::copy(std::env::current_exe().unwrap(), &payload).unwrap();
                payload.clone()
            },
            tool_authority(),
        )
        .unwrap();
        std::fs::rename(&payload, directory.path().join("moved")).unwrap();
        std::fs::write(&payload, b"#!/bin/sh\necho substituted\n").unwrap();
        assert_eq!(
            substituted.execute(empty).status,
            ToolExecuteStatusV1::REJECTED
        );
    }

    #[test]
    fn symlinked_payload_is_refused() {
        let directory = tempfile::tempdir().unwrap();
        let link = directory.path().join("tool");
        std::os::unix::fs::symlink(std::env::current_exe().unwrap(), &link).unwrap();
        // mint canonicalizes the path itself; a later swap to a symlink is refused at execute.
        let handle = mint_attested_tool_handle_v1(link.clone(), tool_authority()).unwrap();
        drop(handle);
        assert!(open_and_attest_payload(&link).is_err());
    }

    #[test]
    fn wrong_capability_and_feature_revoke_reject_before_spawn() {
        let executable = std::env::current_exe().unwrap().canonicalize().unwrap();
        let wrong =
            mint_attested_tool_handle_v1(executable.clone(), tool_authority_for("filesystem.read"))
                .unwrap();
        let request = ToolExecuteRequestV1 {
            arguments: Vec::new().into(),
            timeout_millis: 1_000,
            max_output_bytes: 1_024,
        };
        assert_eq!(
            wrong.execute(request.clone()).status,
            ToolExecuteStatusV1::REJECTED
        );

        let authority = tool_authority();
        let runtime = Arc::clone(&authority.runtime);
        let handle = mint_attested_tool_handle_v1(executable, authority).unwrap();
        assert_eq!(runtime.revoke_feature("tool-test", "tool"), Ok(1));
        assert_eq!(
            handle.execute(request).status,
            ToolExecuteStatusV1::REJECTED
        );
    }
}
