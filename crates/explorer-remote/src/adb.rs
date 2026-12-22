//! Android Debug Bridge process adapter.

use std::{
    collections::HashMap,
    ffi::OsString,
    io::{Read as _, Write as _},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::{Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, bail};
use explorer_common::configure_background_command;
use explorer_model::{CancellationToken, LocationDescriptor, VirtualLocationDescriptor};
use portable_pty::{CommandBuilder, PtyPair, PtySize, native_pty_system};

use crate::{RemoteEntry, RemoteEntryKind, RemoteMetadata, RemoteProvider};

const DEFAULT_COMMAND_TIMEOUT: Duration = Duration::from_secs(30);
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const MAX_CAPTURE_BYTES: u64 = 8 * 1024 * 1024;
const ADB_LIST_SCRIPT: &str = r#"
parent_path=$(printf '%s' "$parent_b64" | base64 -d) || exit 22
emit_entry() {
    entry_kind="$1"
    entry_path="$2"
    entry_name=${entry_path##*/}
    entry_hex=$(printf '%s' "$entry_name" | od -An -tx1 | tr -d '[:space:]') || exit 21
    entry_stat=$(stat -c '%f:%s:%Y' "$entry_path" 2>/dev/null || true)
    entry_mode=${entry_stat%%:*}
    entry_rest=${entry_stat#*:}
    entry_mtime=${entry_rest#*:}
    entry_size=''
    case "$entry_kind" in
        f) entry_size=${entry_rest%%:*} ;;
        lf|ld)
            entry_target_stat=$(stat -L -c '%s:%Y' "$entry_path" 2>/dev/null || true)
            if [ -n "$entry_target_stat" ]; then
                [ "$entry_kind" = lf ] && entry_size=${entry_target_stat%%:*}
                entry_mtime=${entry_target_stat#*:}
            fi
            ;;
    esac
    printf '%s\t%s\t%s\t%s\t%s\n' "$entry_kind" "$entry_hex" "$entry_mode" "$entry_size" "$entry_mtime"
}

[ -d "$parent_path" ] || exit 20
for entry_path in "$parent_path"/* "$parent_path"/.[!.]* "$parent_path"/..?*; do
    [ -e "$entry_path" ] || [ -L "$entry_path" ] || continue
    if [ ! -L "$entry_path" ]; then
        if [ -d "$entry_path" ]; then
            emit_entry d "$entry_path"
        else
            emit_entry f "$entry_path"
        fi
        continue
    fi

    current_path="$entry_path"
    visited_paths="
$current_path
"
    link_hops=0
    while [ -L "$current_path" ]; do
        if [ "$link_hops" -ge 40 ]; then
            emit_entry c "$entry_path"
            continue 2
        fi
        link_target=$(readlink "$current_path") || {
            emit_entry b "$entry_path"
            continue 2
        }
        case "$link_target" in
            /*) next_path="$link_target" ;;
            *) next_path="${current_path%/*}/$link_target" ;;
        esac
        case "$visited_paths" in
            *"
$next_path
"*)
                emit_entry c "$entry_path"
                continue 2
                ;;
        esac
        visited_paths="$visited_paths$next_path
"
        current_path="$next_path"
        link_hops=$((link_hops + 1))
    done

    if [ -d "$current_path" ]; then
        emit_entry ld "$entry_path"
    elif [ -e "$current_path" ]; then
        emit_entry lf "$entry_path"
    else
        emit_entry b "$entry_path"
    fi
done
"#;
const ADB_SYMLINK_SCRIPT: &str = r#"ln -s -- "$1" "$2""#;
const ADB_METADATA_SCRIPT: &str = r#"stat -c '%f|%s|%Y' -- "$1""#;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AdbDirectoryEntry {
    pub name: String,
    pub kind: RemoteEntryKind,
    pub unix_mode: Option<u32>,
    pub size: Option<u64>,
    pub modified_unix_seconds: Option<u64>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct AdbMetadata {
    unix_mode: u32,
    size: u64,
    modified_unix_seconds: u64,
}

/// Non-secret ADB device state reported by `adb devices -l`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AdbDevice {
    /// Unique device address used for locations and commands. It equals the reported serial
    /// unless several attached devices report the same serial; those get a `serial~tag` address.
    pub serial: String,
    /// Serial exactly as `adb devices -l` printed it. Not unique across cloned devices.
    pub reported_serial: String,
    /// ADB server transport id, valid only until the device or the ADB server reconnects.
    pub transport_id: Option<String>,
    pub model: Option<String>,
    pub state: AdbDeviceState,
}

impl AdbDevice {
    pub fn display_name(&self) -> &str {
        self.model.as_deref().unwrap_or(&self.serial)
    }

    pub const fn is_installable(&self) -> bool {
        matches!(self.state, AdbDeviceState::Device)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AdbDeviceState {
    Device,
    Offline,
    Unauthorized,
    Other,
}

/// Typed command runner so production process I/O is replaceable in tests.
pub trait AdbCommandRunner: Send + Sync {
    fn run(
        &self,
        executable: &Path,
        arguments: &[OsString],
        cancellation: &CancellationToken,
        timeout: Duration,
    ) -> Result<Output>;

    fn run_with_output(
        &self,
        executable: &Path,
        arguments: &[OsString],
        cancellation: &CancellationToken,
        timeout: Duration,
        output_callback: &(dyn Fn(&[u8]) + Send + Sync),
    ) -> Result<Output> {
        let output = self.run(executable, arguments, cancellation, timeout)?;
        output_callback(&output.stdout);
        output_callback(&output.stderr);
        Ok(output)
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SystemAdbCommandRunner;

impl AdbCommandRunner for SystemAdbCommandRunner {
    fn run(
        &self,
        executable: &Path,
        arguments: &[OsString],
        cancellation: &CancellationToken,
        timeout: Duration,
    ) -> Result<Output> {
        let mut command = Command::new(executable);
        command
            .args(arguments)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        configure_background_command(&mut command);
        let mut child = command
            .spawn()
            .with_context(|| format!("could not start adb at {}", executable.display()))?;
        let stdout = bounded_reader(child.stdout.take().context("ADB stdout was unavailable")?);
        let stderr = bounded_reader(child.stderr.take().context("ADB stderr was unavailable")?);
        let started = Instant::now();
        let status = loop {
            if cancellation.is_cancelled() {
                let _ = child.kill();
                let _ = child.wait();
                bail!("ADB command cancelled");
            }
            if started.elapsed() >= timeout {
                let _ = child.kill();
                let _ = child.wait();
                bail!("ADB command timed out");
            }
            if let Some(status) = child.try_wait().context("poll ADB process")? {
                break status;
            }
            thread::sleep(Duration::from_millis(20));
        };
        Ok(Output {
            status,
            stdout: stdout.recv().unwrap_or_default(),
            stderr: stderr.recv().unwrap_or_default(),
        })
    }

    fn run_with_output(
        &self,
        executable: &Path,
        arguments: &[OsString],
        cancellation: &CancellationToken,
        timeout: Duration,
        output_callback: &(dyn Fn(&[u8]) + Send + Sync),
    ) -> Result<Output> {
        let pair = match native_pty_system().openpty(adb_pty_size()) {
            Ok(pair) => pair,
            Err(error) => {
                let diagnostic = format!(
                    "SuperExplorer ADB progress: pseudo-terminal unavailable; using bounded pipe fallback: {error}\n"
                );
                invoke_adb_output_callback(output_callback, diagnostic.as_bytes());
                let output = self.run(executable, arguments, cancellation, timeout)?;
                output_callback(&output.stdout);
                output_callback(&output.stderr);
                return Ok(output);
            }
        };
        run_adb_in_pty(
            pair,
            executable,
            arguments,
            cancellation,
            timeout,
            output_callback,
        )
    }
}

const fn adb_pty_size() -> PtySize {
    PtySize {
        rows: 24,
        cols: 160,
        pixel_width: 0,
        pixel_height: 0,
    }
}

fn run_adb_in_pty(
    pair: PtyPair,
    executable: &Path,
    arguments: &[OsString],
    cancellation: &CancellationToken,
    timeout: Duration,
    output_callback: &(dyn Fn(&[u8]) + Send + Sync),
) -> Result<Output> {
    let mut command = CommandBuilder::new(executable);
    command.args(arguments);
    let mut child = pair
        .slave
        .spawn_command(command)
        .context("start ADB in pseudo-terminal")?;
    drop(pair.slave);
    let mut writer = pair
        .master
        .take_writer()
        .context("open ADB pseudo-terminal input")?;
    let mut reader = pair
        .master
        .try_clone_reader()
        .context("clone ADB pseudo-terminal reader")?;
    let (chunk_sender, chunk_receiver) = mpsc::sync_channel::<Vec<u8>>(32);
    thread::spawn(move || {
        let mut buffer = vec![0_u8; 16 * 1024];
        loop {
            match reader.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(read) if chunk_sender.send(buffer[..read].to_vec()).is_err() => break,
                Ok(_) => {}
            }
        }
    });
    let mut capture = Vec::new();
    let mut accept_chunk = |chunk: Vec<u8>| {
        if chunk.windows(4).any(|window| window == b"\x1b[6n") {
            let _ = writer.write_all(b"\x1b[1;1R");
            let _ = writer.flush();
        }
        invoke_adb_output_callback(output_callback, &chunk);
        let remaining = (MAX_CAPTURE_BYTES as usize).saturating_sub(capture.len());
        capture.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
    };
    let started = Instant::now();
    let status = loop {
        while let Ok(chunk) = chunk_receiver.try_recv() {
            accept_chunk(chunk);
        }
        if cancellation.is_cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            bail!("ADB command cancelled");
        }
        if started.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            bail!("ADB command timed out");
        }
        if let Some(status) = child
            .try_wait()
            .context("poll ADB pseudo-terminal process")?
        {
            break status;
        }
        thread::sleep(Duration::from_millis(20));
    };
    drop(pair.master);
    let drain_deadline = Instant::now() + Duration::from_secs(1);
    loop {
        let remaining = drain_deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        match chunk_receiver.recv_timeout(remaining.min(Duration::from_millis(50))) {
            Ok(chunk) => accept_chunk(chunk),
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
        }
    }
    #[cfg(windows)]
    let status = {
        use std::os::windows::process::ExitStatusExt as _;
        std::process::ExitStatus::from_raw(status.exit_code())
    };
    #[cfg(not(windows))]
    let status = {
        use std::os::unix::process::ExitStatusExt as _;
        std::process::ExitStatus::from_raw(status.exit_code() as i32)
    };
    Ok(Output {
        status,
        stdout: Vec::new(),
        stderr: capture,
    })
}

fn invoke_adb_output_callback(output_callback: &(dyn Fn(&[u8]) + Send + Sync), chunk: &[u8]) {
    if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        output_callback(chunk);
    })) {
        explorer_common::log_isolated_panic(
            "remote",
            "adb_output_callback",
            payload.as_ref(),
            Some(file!()),
        );
    }
}

fn bounded_reader(mut reader: impl std::io::Read + Send + 'static) -> mpsc::Receiver<Vec<u8>> {
    let (sender, receiver) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = reader
            .by_ref()
            .take(MAX_CAPTURE_BYTES)
            .read_to_end(&mut bytes);
        let _ = sender.send(bytes);
    });
    receiver
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum AdbProgressObservation {
    Percent(u8),
    Bytes { completed: u64, total: u64 },
}

#[derive(Default)]
struct AdbProgressParser {
    pending: Vec<u8>,
    in_escape: bool,
}

impl AdbProgressParser {
    fn push(&mut self, chunk: &[u8], mut observe: impl FnMut(AdbProgressObservation)) {
        for &byte in chunk {
            if self.in_escape {
                // CSI/OSC sequences end in an ASCII final byte.  ADB uses
                // cursor visibility and cursor-home sequences around each
                // progress frame; none of those bytes belong to the text.
                if byte.is_ascii_alphabetic() || byte == b'~' || byte == 0x07 {
                    self.in_escape = false;
                    if byte == b'H' {
                        self.flush(&mut observe);
                    }
                }
                continue;
            }
            if byte == 0x1b {
                self.in_escape = true;
                continue;
            }
            if matches!(byte, b'\r' | b'\n') {
                self.flush(&mut observe);
                continue;
            }
            self.pending.push(byte);
            if self.pending.len() > 16 * 1024 {
                self.pending.clear();
            }
        }
    }

    fn finish(&mut self, mut observe: impl FnMut(AdbProgressObservation)) {
        self.flush(&mut observe);
    }

    fn flush(&mut self, observe: &mut impl FnMut(AdbProgressObservation)) {
        if let Some(observation) = parse_adb_progress_frame(&self.pending) {
            observe(observation);
        }
        self.pending.clear();
    }
}

fn parse_adb_progress_frame(frame: &[u8]) -> Option<AdbProgressObservation> {
    let text = String::from_utf8_lossy(frame);
    // Multi-file ADB frames contain both an overall prefix and a per-file
    // percentage. Only the prefix applies to the aggregate transfer size.
    if let Some(rest) = text.trim_start().strip_prefix('[')
        && let Some((overall, _)) = rest.split_once(']')
    {
        return overall
            .trim()
            .strip_suffix('%')
            .and_then(|value| value.trim().parse::<u8>().ok())
            .filter(|percent| *percent <= 100)
            .map(AdbProgressObservation::Percent);
    }
    if let Some(bytes) = parse_adb_byte_pair(&text) {
        return Some(bytes);
    }
    for (percent_index, _) in text.match_indices('%').rev() {
        let prefix = &text[..percent_index];
        let digits = prefix
            .char_indices()
            .rev()
            .take_while(|(_, character)| character.is_ascii_digit() || character.is_whitespace())
            .map(|(_, character)| character)
            .collect::<String>()
            .chars()
            .rev()
            .collect::<String>();
        let percent = digits.trim().parse::<u8>().ok()?;
        if percent <= 100 {
            return Some(AdbProgressObservation::Percent(percent));
        }
    }
    None
}

fn parse_adb_byte_pair(text: &str) -> Option<AdbProgressObservation> {
    let bytes = text.as_bytes();
    for slash in text.match_indices('/').map(|(index, _)| index) {
        let mut start = slash;
        while start > 0 && (bytes[start - 1].is_ascii_digit() || bytes[start - 1] == b',') {
            start -= 1;
        }
        let mut end = slash + 1;
        while end < bytes.len() && (bytes[end].is_ascii_digit() || bytes[end] == b',') {
            end += 1;
        }
        let completed = text[start..slash].replace(',', "").parse::<u64>().ok()?;
        let total = text[slash + 1..end].replace(',', "").parse::<u64>().ok()?;
        if total > 0 && completed <= total {
            return Some(AdbProgressObservation::Bytes { completed, total });
        }
    }
    None
}

struct AdbProgressAdapter<'a> {
    expected_total: Option<u64>,
    completed: u64,
    progress: &'a (dyn Fn(u64) + Send + Sync),
}

impl<'a> AdbProgressAdapter<'a> {
    fn new(expected_total: Option<u64>, progress: &'a (dyn Fn(u64) + Send + Sync)) -> Self {
        Self {
            expected_total,
            completed: 0,
            progress,
        }
    }

    fn observe(&mut self, observation: AdbProgressObservation) {
        let cumulative = match observation {
            AdbProgressObservation::Percent(percent) => self
                .expected_total
                .and_then(|total| total.checked_mul(u64::from(percent)))
                .map(|bytes| bytes / 100),
            AdbProgressObservation::Bytes { completed, total } => self
                .expected_total
                .filter(|expected| *expected == total)
                .map(|_| completed),
        };
        if let Some(cumulative) = cumulative
            && cumulative > self.completed
        {
            (self.progress)(cumulative - self.completed);
            self.completed = cumulative;
        }
    }

    fn complete_success(&mut self) {
        if let Some(total) = self.expected_total
            && total > self.completed
        {
            (self.progress)(total - self.completed);
            self.completed = total;
        }
    }
}

/// ADB client that always supplies argument arrays rather than a shell command line.
pub struct AdbClient<R = SystemAdbCommandRunner> {
    executable: PathBuf,
    runner: R,
}

impl AdbClient {
    pub fn discover() -> Result<Self> {
        let executable = find_on_path(ADB_EXECUTABLE_NAME)
            .or_else(|| {
                ["ANDROID_HOME", "ANDROID_SDK_ROOT"]
                    .into_iter()
                    .filter_map(std::env::var_os)
                    .map(PathBuf::from)
                    .map(|root| root.join("platform-tools").join(ADB_EXECUTABLE_NAME))
                    .find(|path| path.is_file())
            })
            .with_context(|| {
                format!("Android Debug Bridge ({ADB_EXECUTABLE_NAME}) was not found")
            })?;
        Ok(Self::new(executable, SystemAdbCommandRunner))
    }
}

impl<R: AdbCommandRunner> AdbClient<R> {
    pub const fn new(executable: PathBuf, runner: R) -> Self {
        Self { executable, runner }
    }

    pub fn devices(&self) -> Result<Vec<AdbDevice>> {
        self.devices_cancellable(&CancellationToken::new())
    }

    pub fn devices_cancellable(&self, cancellation: &CancellationToken) -> Result<Vec<AdbDevice>> {
        let output = self.runner.run(
            &self.executable,
            &[OsString::from("devices"), OsString::from("-l")],
            cancellation,
            DEFAULT_COMMAND_TIMEOUT,
        )?;
        ensure_success(&output, "list devices")?;
        parse_devices(&String::from_utf8_lossy(&output.stdout))
    }

    pub fn install_apk(
        &self,
        serial: &str,
        apk: &Path,
        cancellation: &CancellationToken,
    ) -> Result<()> {
        if !apk.is_absolute()
            || !apk.is_file()
            || !apk
                .extension()
                .is_some_and(|value| value.eq_ignore_ascii_case("apk"))
        {
            bail!("APK must be an existing absolute local .apk file");
        }
        self.device_command(
            serial,
            [
                OsString::from("install"),
                OsString::from("-r"),
                apk.as_os_str().to_owned(),
            ],
            cancellation,
            TRANSFER_TIMEOUT,
            "install APK",
        )
    }

    /// Lists direct children of an Android directory. The directory is supplied as one argv
    /// element and never interpolated into a host shell command.
    pub fn list_directory(&self, serial: &str, path: &str) -> Result<Vec<AdbDirectoryEntry>> {
        self.list_directory_cancellable(serial, path, &CancellationToken::new())
    }

    pub fn list_directory_cancellable(
        &self,
        serial: &str,
        path: &str,
        cancellation: &CancellationToken,
    ) -> Result<Vec<AdbDirectoryEntry>> {
        validate_remote_path(path)?;
        let [selector, device] = self.device_selector(serial, cancellation)?;
        let output = self.runner.run(
            &self.executable,
            &[
                selector,
                device,
                OsString::from("shell"),
                OsString::from(format!(
                    "parent_b64={};\n{ADB_LIST_SCRIPT}",
                    encode_base64(path.as_bytes())
                )),
            ],
            cancellation,
            DEFAULT_COMMAND_TIMEOUT,
        )?;
        ensure_success(&output, "list directory")?;
        parse_directory_entries(&output.stdout)
    }

    /// Returns the ADB arguments that select one device. A plain serial uses `-s`; an address
    /// made for devices sharing a serial is resolved to the current transport id on every call,
    /// because transport ids are reassigned when the device or the ADB server reconnects.
    fn device_selector(
        &self,
        serial: &str,
        cancellation: &CancellationToken,
    ) -> Result<[OsString; 2]> {
        validate_serial(serial)?;
        if !serial.contains(DUPLICATE_SERIAL_SEPARATOR) {
            return Ok([OsString::from("-s"), OsString::from(serial)]);
        }
        let transport_id = self
            .devices_cancellable(cancellation)?
            .into_iter()
            .find(|device| device.serial == serial)
            .and_then(|device| device.transport_id)
            .context("ADB device is no longer attached")?;
        Ok([OsString::from("-t"), OsString::from(transport_id)])
    }

    fn device_command(
        &self,
        serial: &str,
        arguments: impl IntoIterator<Item = OsString>,
        cancellation: &CancellationToken,
        timeout: Duration,
        operation: &str,
    ) -> Result<()> {
        let mut full = self.device_selector(serial, cancellation)?.to_vec();
        full.extend(arguments);
        let output = self
            .runner
            .run(&self.executable, &full, cancellation, timeout)?;
        ensure_success(&output, operation)
    }

    fn device_command_with_output(
        &self,
        serial: &str,
        arguments: impl IntoIterator<Item = OsString>,
        cancellation: &CancellationToken,
        timeout: Duration,
        operation: &str,
        output_callback: &(dyn Fn(&[u8]) + Send + Sync),
    ) -> Result<()> {
        let mut full = self.device_selector(serial, cancellation)?.to_vec();
        full.extend(arguments);
        let output = self.runner.run_with_output(
            &self.executable,
            &full,
            cancellation,
            timeout,
            output_callback,
        )?;
        ensure_success(&output, operation)
    }

    pub fn push(
        &self,
        serial: &str,
        local: &Path,
        remote: &str,
        cancellation: &CancellationToken,
    ) -> Result<()> {
        validate_remote_path(remote)?;
        self.device_command(
            serial,
            [
                OsString::from("push"),
                local.as_os_str().to_owned(),
                OsString::from(remote),
            ],
            cancellation,
            TRANSFER_TIMEOUT,
            "push file",
        )
    }

    fn push_with_progress(
        &self,
        serial: &str,
        local: &Path,
        remote: &str,
        cancellation: &CancellationToken,
        expected_total: Option<u64>,
        progress: &(dyn Fn(u64) + Send + Sync),
    ) -> Result<()> {
        validate_remote_path(remote)?;
        let state = Mutex::new((
            AdbProgressParser::default(),
            AdbProgressAdapter::new(expected_total, progress),
        ));
        let result = self.device_command_with_output(
            serial,
            [
                OsString::from("push"),
                local.as_os_str().to_owned(),
                OsString::from(remote),
            ],
            cancellation,
            TRANSFER_TIMEOUT,
            "push file",
            &|chunk| {
                let mut state = state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let (parser, adapter) = &mut *state;
                parser.push(chunk, |observation| adapter.observe(observation));
            },
        );
        let mut state = state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (parser, adapter) = &mut *state;
        parser.finish(|observation| adapter.observe(observation));
        if result.is_ok() {
            adapter.complete_success();
        }
        result
    }

    pub fn pull(
        &self,
        serial: &str,
        remote: &str,
        local: &Path,
        cancellation: &CancellationToken,
    ) -> Result<()> {
        validate_remote_path(remote)?;
        self.device_command(
            serial,
            [
                OsString::from("pull"),
                OsString::from(remote),
                local.as_os_str().to_owned(),
            ],
            cancellation,
            TRANSFER_TIMEOUT,
            "pull file",
        )
    }

    fn pull_with_progress(
        &self,
        serial: &str,
        remote: &str,
        local: &Path,
        cancellation: &CancellationToken,
        expected_total: Option<u64>,
        progress: &(dyn Fn(u64) + Send + Sync),
    ) -> Result<()> {
        validate_remote_path(remote)?;
        let state = Mutex::new((
            AdbProgressParser::default(),
            AdbProgressAdapter::new(expected_total, progress),
        ));
        let result = self.device_command_with_output(
            serial,
            [
                OsString::from("pull"),
                OsString::from(remote),
                local.as_os_str().to_owned(),
            ],
            cancellation,
            TRANSFER_TIMEOUT,
            "pull file",
            &|chunk| {
                let mut state = state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let (parser, adapter) = &mut *state;
                parser.push(chunk, |observation| adapter.observe(observation));
            },
        );
        let mut state = state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (parser, adapter) = &mut *state;
        parser.finish(|observation| adapter.observe(observation));
        if result.is_ok() {
            adapter.complete_success();
        }
        result
    }

    pub fn mkdir(
        &self,
        serial: &str,
        remote: &str,
        cancellation: &CancellationToken,
    ) -> Result<()> {
        validate_remote_path(remote)?;
        self.device_command(
            serial,
            [
                OsString::from("shell"),
                OsString::from("mkdir"),
                OsString::from("-p"),
                OsString::from("--"),
                OsString::from(shell_quote(remote)),
            ],
            cancellation,
            DEFAULT_COMMAND_TIMEOUT,
            "create directory",
        )
    }

    pub fn symlink(
        &self,
        serial: &str,
        target: &str,
        remote: &str,
        cancellation: &CancellationToken,
    ) -> Result<()> {
        validate_remote_path(remote)?;
        validate_symlink_target(target)?;
        self.device_command(
            serial,
            [
                OsString::from("shell"),
                OsString::from("sh"),
                OsString::from("-c"),
                OsString::from(shell_quote(ADB_SYMLINK_SCRIPT)),
                OsString::from("superexplorer-symlink"),
                OsString::from(shell_quote(target)),
                OsString::from(shell_quote(remote)),
            ],
            cancellation,
            DEFAULT_COMMAND_TIMEOUT,
            "create symbolic link",
        )
    }

    fn metadata(
        &self,
        serial: &str,
        remote: &str,
        cancellation: &CancellationToken,
    ) -> Result<AdbMetadata> {
        validate_remote_path(remote)?;
        let [selector, device] = self.device_selector(serial, cancellation)?;
        let output = self.runner.run(
            &self.executable,
            &[
                selector,
                device,
                OsString::from("shell"),
                OsString::from("sh"),
                OsString::from("-c"),
                OsString::from(shell_quote(ADB_METADATA_SCRIPT)),
                OsString::from("superexplorer-metadata"),
                OsString::from(shell_quote(remote)),
            ],
            cancellation,
            DEFAULT_COMMAND_TIMEOUT,
        )?;
        ensure_success(&output, "read item metadata")?;
        parse_metadata(&output.stdout)
    }

    pub fn rename(
        &self,
        serial: &str,
        old: &str,
        new: &str,
        cancellation: &CancellationToken,
    ) -> Result<()> {
        validate_remote_path(old)?;
        validate_remote_path(new)?;
        self.device_command(
            serial,
            [
                OsString::from("shell"),
                OsString::from("mv"),
                OsString::from("--"),
                OsString::from(shell_quote(old)),
                OsString::from(shell_quote(new)),
            ],
            cancellation,
            DEFAULT_COMMAND_TIMEOUT,
            "rename item",
        )
    }

    pub fn delete(
        &self,
        serial: &str,
        remote: &str,
        recursive: bool,
        cancellation: &CancellationToken,
    ) -> Result<()> {
        validate_remote_path(remote)?;
        let mut arguments = vec![OsString::from("shell"), OsString::from("rm")];
        if recursive {
            arguments.push(OsString::from("-rf"));
        } else {
            arguments.push(OsString::from("-f"));
        }
        arguments.extend([OsString::from("--"), OsString::from(shell_quote(remote))]);
        let result = self.device_command(
            serial,
            arguments,
            cancellation,
            DEFAULT_COMMAND_TIMEOUT,
            "delete item",
        );
        if result.is_err() && recursive && !cancellation.is_cancelled() {
            // Android's emulated /sdcard FUSE can remove every child yet report ETXTBSY for the
            // now-empty directory immediately after a large transfer. A bounded exact-path rmdir
            // completes that already-authorized recursive deletion without widening its scope.
            if self
                .device_command(
                    serial,
                    [
                        OsString::from("shell"),
                        OsString::from("rmdir"),
                        OsString::from("--"),
                        OsString::from(shell_quote(remote)),
                    ],
                    cancellation,
                    DEFAULT_COMMAND_TIMEOUT,
                    "remove empty directory",
                )
                .is_ok()
            {
                return Ok(());
            }
        }
        result
    }

    pub fn chmod(
        &self,
        serial: &str,
        remote: &str,
        mode: u32,
        cancellation: &CancellationToken,
    ) -> Result<()> {
        validate_remote_path(remote)?;
        if mode & !0o7777 != 0 {
            bail!("ADB chmod mode contains non-permission bits");
        }
        self.device_command(
            serial,
            [
                OsString::from("shell"),
                OsString::from("chmod"),
                OsString::from(format!("{mode:04o}")),
                OsString::from("--"),
                OsString::from(shell_quote(remote)),
            ],
            cancellation,
            DEFAULT_COMMAND_TIMEOUT,
            "change item permissions",
        )
    }
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn encode_base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut output = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let bits = u32::from(chunk[0]) << 16
            | u32::from(chunk.get(1).copied().unwrap_or(0)) << 8
            | u32::from(chunk.get(2).copied().unwrap_or(0));
        output.push(TABLE[((bits >> 18) & 0x3f) as usize] as char);
        output.push(TABLE[((bits >> 12) & 0x3f) as usize] as char);
        output.push(if chunk.len() > 1 {
            TABLE[((bits >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        output.push(if chunk.len() > 2 {
            TABLE[(bits & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    output
}

pub struct AdbProvider<R = SystemAdbCommandRunner> {
    client: AdbClient<R>,
    devices: Mutex<HashMap<[u8; 16], String>>,
}

impl<R: AdbCommandRunner> AdbProvider<R> {
    pub fn new(client: AdbClient<R>) -> Self {
        Self {
            client,
            devices: Mutex::new(HashMap::new()),
        }
    }

    pub fn register_device(&self, identity: [u8; 16], serial: String) -> Result<()> {
        if identity == [0; 16] {
            bail!("ADB container identity is invalid");
        }
        validate_serial(&serial)?;
        self.devices
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(identity, serial);
        Ok(())
    }

    pub fn client_devices(&self) -> Result<Vec<AdbDevice>> {
        self.client.devices()
    }

    fn serial(&self, location: &VirtualLocationDescriptor) -> Result<String> {
        if let Some(serial) = self
            .devices
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&location.container_identity)
            .cloned()
        {
            if location.public_authority.as_deref() != Some(serial.as_str()) {
                bail!("ADB location authority does not match the registered device");
            }
            return Ok(serial);
        }
        for device in self.client.devices()? {
            if device.state == AdbDeviceState::Device
                && explorer_model::remote_container_identity(
                    explorer_model::RemoteProviderKind::Adb,
                    &device.serial,
                ) == location.container_identity
            {
                if location.public_authority.as_deref() != Some(device.serial.as_str()) {
                    bail!("ADB location authority does not match the discovered device");
                }
                self.register_device(location.container_identity, device.serial.clone())?;
                return Ok(device.serial);
            }
        }
        bail!("ADB device identity is not registered or the device is unavailable")
    }
}

impl<R: AdbCommandRunner> RemoteProvider for AdbProvider<R> {
    fn provider_id(&self) -> &'static str {
        "adb"
    }

    fn list(
        &self,
        location: &VirtualLocationDescriptor,
        cancellation: &CancellationToken,
    ) -> Result<Vec<RemoteEntry>> {
        crate::provider::validate_remote_location(location, "adb", true)?;
        let serial = self.serial(location)?;
        let parent = remote_path(location);
        self.client
            .list_directory_cancellable(&serial, &parent, cancellation)?
            .into_iter()
            .map(|raw| {
                let name = raw.name;
                let mut child = location.clone();
                child.components.push(name.clone());
                child.entry_id = None;
                Ok(RemoteEntry {
                    name,
                    location: LocationDescriptor::Virtual(child),
                    kind: raw.kind,
                    size: raw.size,
                    unix_mode: raw.unix_mode,
                    modified_unix_seconds: raw.modified_unix_seconds,
                })
            })
            .collect()
    }

    fn download(
        &self,
        source: &VirtualLocationDescriptor,
        local_destination: &Path,
        cancellation: &CancellationToken,
    ) -> Result<()> {
        crate::provider::validate_remote_location(source, "adb", false)?;
        self.client.pull(
            &self.serial(source)?,
            &remote_path(source),
            local_destination,
            cancellation,
        )
    }

    fn download_with_progress(
        &self,
        source: &VirtualLocationDescriptor,
        local_destination: &Path,
        cancellation: &CancellationToken,
        progress: &(dyn Fn(u64) + Send + Sync),
    ) -> Result<()> {
        crate::provider::validate_remote_location(source, "adb", false)?;
        let serial = self.serial(source)?;
        let remote = remote_path(source);
        let expected = crate::transfer::estimate_remote_tree_bytes(self, source, cancellation);
        self.client.pull_with_progress(
            &serial,
            &remote,
            local_destination,
            cancellation,
            expected,
            progress,
        )
    }

    fn upload(
        &self,
        local_source: &Path,
        destination: &VirtualLocationDescriptor,
        cancellation: &CancellationToken,
    ) -> Result<()> {
        crate::provider::validate_remote_location(destination, "adb", true)?;
        self.client.push(
            &self.serial(destination)?,
            local_source,
            &remote_path(destination),
            cancellation,
        )
    }

    fn upload_with_progress(
        &self,
        local_source: &Path,
        destination: &VirtualLocationDescriptor,
        cancellation: &CancellationToken,
        progress: &(dyn Fn(u64) + Send + Sync),
    ) -> Result<()> {
        crate::provider::validate_remote_location(destination, "adb", true)?;
        let serial = self.serial(destination)?;
        let remote_parent = remote_path(destination);
        let expected = crate::transfer::local_tree_bytes(local_source).ok();
        self.client.push_with_progress(
            &serial,
            local_source,
            &remote_parent,
            cancellation,
            expected,
            progress,
        )
    }

    fn create_directory(
        &self,
        location: &VirtualLocationDescriptor,
        cancellation: &CancellationToken,
    ) -> Result<()> {
        crate::provider::validate_remote_location(location, "adb", false)?;
        self.client.mkdir(
            &self.serial(location)?,
            &remote_path(location),
            cancellation,
        )
    }

    fn create_symlink(
        &self,
        location: &VirtualLocationDescriptor,
        target: &str,
        cancellation: &CancellationToken,
    ) -> Result<()> {
        crate::provider::validate_remote_location(location, "adb", false)?;
        self.client.symlink(
            &self.serial(location)?,
            target,
            &remote_path(location),
            cancellation,
        )
    }

    fn metadata(
        &self,
        location: &VirtualLocationDescriptor,
        cancellation: &CancellationToken,
    ) -> Result<RemoteMetadata> {
        crate::provider::validate_remote_location(location, "adb", true)?;
        let raw = self.client.metadata(
            &self.serial(location)?,
            &remote_path(location),
            cancellation,
        )?;
        Ok(RemoteMetadata {
            location: LocationDescriptor::Virtual(location.clone()),
            kind: kind_from_unix_mode(raw.unix_mode),
            size: Some(raw.size),
            unix_mode: Some(raw.unix_mode),
            modified_unix_seconds: Some(raw.modified_unix_seconds),
        })
    }

    fn rename(
        &self,
        source: &VirtualLocationDescriptor,
        destination: &VirtualLocationDescriptor,
        cancellation: &CancellationToken,
    ) -> Result<()> {
        crate::provider::validate_remote_location(source, "adb", false)?;
        crate::provider::validate_remote_location(destination, "adb", false)?;
        if source.container_identity != destination.container_identity {
            bail!("ADB rename cannot cross devices");
        }
        self.client.rename(
            &self.serial(source)?,
            &remote_path(source),
            &remote_path(destination),
            cancellation,
        )
    }

    fn delete(
        &self,
        location: &VirtualLocationDescriptor,
        recursive: bool,
        cancellation: &CancellationToken,
    ) -> Result<()> {
        crate::provider::validate_remote_location(location, "adb", false)?;
        self.client.delete(
            &self.serial(location)?,
            &remote_path(location),
            recursive,
            cancellation,
        )
    }

    fn set_unix_mode(
        &self,
        location: &VirtualLocationDescriptor,
        mode: u32,
        cancellation: &CancellationToken,
    ) -> Result<()> {
        crate::provider::validate_remote_location(location, "adb", false)?;
        self.client.chmod(
            &self.serial(location)?,
            &remote_path(location),
            mode,
            cancellation,
        )
    }
}

fn remote_path(location: &VirtualLocationDescriptor) -> String {
    if location.components.is_empty() {
        "/".to_owned()
    } else {
        format!("/{}", location.components.join("/"))
    }
}

/// File name of the ADB executable on the current host.
#[cfg(windows)]
pub const ADB_EXECUTABLE_NAME: &str = "adb.exe";
/// File name of the ADB executable on the current host.
#[cfg(not(windows))]
pub const ADB_EXECUTABLE_NAME: &str = "adb";

#[cfg(windows)]
pub(crate) fn find_on_path(name: &str) -> Option<PathBuf> {
    std::env::var_os("PATH")?
        .to_string_lossy()
        .split(';')
        .find_map(|entry| {
            let candidate = PathBuf::from(entry).join(name);
            candidate.is_file().then_some(candidate)
        })
}

/// Unix `PATH` lookup: entries are `:`-separated, empty entries are skipped rather than meaning
/// the current directory, and only regular files with an execute bit qualify.
#[cfg(not(windows))]
pub(crate) fn find_on_path(name: &str) -> Option<PathBuf> {
    find_in_search_path(&std::env::var_os("PATH")?, name)
}

#[cfg(not(windows))]
pub(crate) fn find_in_search_path(search_path: &std::ffi::OsStr, name: &str) -> Option<PathBuf> {
    std::env::split_paths(search_path)
        .filter(|entry| entry.is_absolute())
        .map(|entry| entry.join(name))
        .find(|candidate| is_executable_file(candidate))
}

#[cfg(not(windows))]
pub(crate) fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(path)
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

fn ensure_success(output: &Output, operation: &str) -> Result<()> {
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    bail!("ADB {operation} failed: {}", stderr.trim())
}

fn validate_serial(value: &str) -> Result<()> {
    if value.is_empty() || value.len() > 255 || value.contains(['\0', '\r', '\n']) {
        bail!("ADB device serial is invalid");
    }
    Ok(())
}

fn validate_remote_path(value: &str) -> Result<()> {
    if !value.starts_with('/') || value.contains('\0') || value.contains(['\r', '\n']) {
        bail!("ADB path is invalid");
    }
    Ok(())
}

fn validate_symlink_target(value: &str) -> Result<()> {
    if value.is_empty() || value.contains(['\0', '\r', '\n']) {
        bail!("ADB symbolic-link target is invalid");
    }
    Ok(())
}

fn kind_from_unix_mode(mode: u32) -> RemoteEntryKind {
    match mode & 0o170_000 {
        0o040_000 => RemoteEntryKind::Directory,
        0o120_000 => RemoteEntryKind::FileSymlink,
        _ => RemoteEntryKind::File,
    }
}

fn parse_metadata(stdout: &[u8]) -> Result<AdbMetadata> {
    let text = std::str::from_utf8(stdout)
        .context("ADB metadata output is not UTF-8")?
        .trim();
    let mut fields = text.split('|');
    let unix_mode = u32::from_str_radix(fields.next().context("ADB metadata has no mode")?, 16)
        .context("ADB metadata mode is invalid")?;
    let size = fields
        .next()
        .context("ADB metadata has no size")?
        .parse()
        .context("ADB metadata size is invalid")?;
    let modified_unix_seconds = fields
        .next()
        .context("ADB metadata has no modification time")?
        .parse()
        .context("ADB metadata modification time is invalid")?;
    if fields.next().is_some() {
        bail!("ADB metadata contains unexpected fields");
    }
    Ok(AdbMetadata {
        unix_mode,
        size,
        modified_unix_seconds,
    })
}

fn parse_directory_entries(stdout: &[u8]) -> Result<Vec<AdbDirectoryEntry>> {
    let stdout = std::str::from_utf8(stdout).context("ADB directory output is not UTF-8")?;
    stdout
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| {
            let mut fields = line.splitn(5, '\t');
            let token = fields.next().unwrap_or_default();
            let encoded_name = fields
                .next()
                .context("ADB directory record has no kind separator")?;
            let unix_mode = fields
                .next()
                .filter(|value| !value.is_empty())
                .and_then(|value| u32::from_str_radix(value, 16).ok());
            let size = fields.next().and_then(|value| value.parse::<u64>().ok());
            let modified_unix_seconds = fields
                .next()
                .and_then(|value| value.trim().parse::<u64>().ok());
            if encoded_name.len() % 2 != 0 || encoded_name.is_empty() {
                bail!("ADB directory record has an invalid encoded name");
            }
            let mut bytes = Vec::with_capacity(encoded_name.len() / 2);
            for pair in encoded_name.as_bytes().chunks_exact(2) {
                let digits = std::str::from_utf8(pair)
                    .context("ADB directory record name is not hexadecimal")?;
                bytes.push(
                    u8::from_str_radix(digits, 16)
                        .context("ADB directory record name is not hexadecimal")?,
                );
            }
            let name = String::from_utf8(bytes).context("ADB entry name is not UTF-8")?;
            if name.is_empty()
                || matches!(name.as_str(), "." | "..")
                || name.contains(['/', '\\', '\0', '\r', '\n'])
            {
                bail!("ADB directory record name is invalid");
            }
            let kind = match token {
                "f" => RemoteEntryKind::File,
                "d" => RemoteEntryKind::Directory,
                "lf" => RemoteEntryKind::FileSymlink,
                "ld" => RemoteEntryKind::DirectorySymlink,
                "b" => RemoteEntryKind::BrokenSymlink,
                "c" => RemoteEntryKind::CircularSymlink,
                _ => bail!("ADB directory record kind is invalid"),
            };
            Ok(AdbDirectoryEntry {
                name,
                kind,
                unix_mode,
                // Directory inode size is not the recursive folder size shown by Explorer.
                size: matches!(kind, RemoteEntryKind::File | RemoteEntryKind::FileSymlink)
                    .then_some(size)
                    .flatten(),
                modified_unix_seconds,
            })
        })
        .collect()
}

fn parse_devices(stdout: &str) -> Result<Vec<AdbDevice>> {
    let mut output = Vec::new();
    for line in stdout
        .lines()
        .skip_while(|line| !line.starts_with("List of devices"))
    {
        let mut fields = line.split_whitespace();
        let Some(serial) = fields.next() else {
            continue;
        };
        if serial == "List" || serial.starts_with('*') {
            continue;
        }
        let Some(state) = fields.next() else { continue };
        validate_serial(serial)?;
        let attributes = fields.collect::<Vec<_>>();
        let model = attributes
            .iter()
            .find_map(|field| field.strip_prefix("model:"))
            .or_else(|| {
                attributes
                    .iter()
                    .find_map(|field| field.strip_prefix("device:"))
            })
            .filter(|value| !value.is_empty())
            .map(|value| value.replace('_', " "));
        let transport_id = attributes
            .iter()
            .find_map(|field| field.strip_prefix("transport_id:"))
            .filter(|value| !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()))
            .map(str::to_owned);
        output.push(AdbDevice {
            serial: serial.to_owned(),
            reported_serial: serial.to_owned(),
            transport_id,
            model,
            state: match state {
                "device" => AdbDeviceState::Device,
                "offline" => AdbDeviceState::Offline,
                "unauthorized" => AdbDeviceState::Unauthorized,
                _ => AdbDeviceState::Other,
            },
        });
    }
    assign_unique_addresses(&mut output);
    Ok(output)
}

/// Separates the reported serial from the tag that tells apart devices sharing that serial.
const DUPLICATE_SERIAL_SEPARATOR: char = '~';

/// Cloned or unprovisioned phones often report the same serial (for example
/// `0123456789ABCDEF`), and `adb -s` refuses to pick between them. Such devices get the address
/// `serial~model`, which stays stable across reconnects; when the model does not tell them apart
/// either, the transport id is used instead.
fn assign_unique_addresses(devices: &mut [AdbDevice]) {
    let count = |devices: &[AdbDevice], address: &str| {
        devices
            .iter()
            .filter(|device| device.serial == address)
            .count()
    };
    let by_model = devices
        .iter()
        .map(|device| {
            if count(devices, &device.reported_serial) < 2 {
                return device.reported_serial.clone();
            }
            let tag = device
                .model
                .as_deref()
                .unwrap_or("device")
                .chars()
                .map(|character| {
                    if character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-') {
                        character
                    } else {
                        '_'
                    }
                })
                .collect::<String>();
            format!(
                "{}{DUPLICATE_SERIAL_SEPARATOR}{tag}",
                device.reported_serial
            )
        })
        .collect::<Vec<_>>();
    let addresses = devices
        .iter()
        .zip(&by_model)
        .map(|(device, address)| {
            let shared = by_model.iter().filter(|other| *other == address).count() > 1;
            match (&device.transport_id, shared) {
                (Some(transport_id), true) => {
                    format!("{address}{DUPLICATE_SERIAL_SEPARATOR}t{transport_id}")
                }
                _ => address.clone(),
            }
        })
        .collect::<Vec<_>>();
    for (device, address) in devices.iter_mut().zip(addresses) {
        device.serial = address;
    }
}

#[cfg(test)]
mod tests {
    use std::{
        ffi::OsString,
        path::Path,
        sync::{Arc, Mutex},
        time::Duration,
    };

    use explorer_model::CancellationToken;

    use super::*;

    #[test]
    fn progress_parser_handles_split_cr_lf_ansi_percent_and_byte_pair_frames() {
        let mut parser = AdbProgressParser::default();
        let mut observations = Vec::new();
        parser.push(b"[  7", |value| observations.push(value));
        parser.push(
            b"%] file\r440,401/1,048,576 bytes\n[ 42%] next\x1b[H",
            |value| observations.push(value),
        );
        parser.finish(|value| observations.push(value));
        assert_eq!(
            observations,
            vec![
                AdbProgressObservation::Percent(7),
                AdbProgressObservation::Bytes {
                    completed: 440_401,
                    total: 1_048_576,
                },
                AdbProgressObservation::Percent(42),
            ]
        );
    }

    #[test]
    fn progress_parser_handles_real_adb_cursor_visibility_and_home_frames() {
        let mut parser = AdbProgressParser::default();
        let mut observations = Vec::new();
        parser.push(b"\x1b[?25l[  0%] payload\x1b[H[ 17%] pay", |value| {
            observations.push(value)
        });
        parser.push(
            b"load\x1b[H[ 47%] payload\x1b[H[ 84%] payload\x1b[?25h",
            |value| observations.push(value),
        );
        parser.finish(|value| observations.push(value));
        assert_eq!(
            observations,
            vec![
                AdbProgressObservation::Percent(0),
                AdbProgressObservation::Percent(17),
                AdbProgressObservation::Percent(47),
                AdbProgressObservation::Percent(84),
            ]
        );
    }

    #[test]
    fn folder_progress_uses_overall_percentage_across_file_boundaries() {
        let mut parser = AdbProgressParser::default();
        let deltas = Mutex::new(Vec::new());
        let record = |delta| deltas.lock().unwrap().push(delta);
        let mut adapter = AdbProgressAdapter::new(Some(1_000), &record);
        parser.push(
            b"[ 10%] /folder/first: 90%\r[ 20%] /folder/first: 100%\r[ 30%] /folder/second: 5%\r",
            |value| adapter.observe(value),
        );
        assert_eq!(*deltas.lock().unwrap(), vec![100, 100, 100]);
        // Unknown overall progress must not use an unrelated per-file percentage.
        parser.push(b"[   ?] /folder/second: 99%\r", |value| {
            adapter.observe(value)
        });
        assert_eq!(*deltas.lock().unwrap(), vec![100, 100, 100]);
    }

    #[test]
    fn progress_parser_rejects_invalid_overflow_and_out_of_range_frames() {
        for frame in [
            b"[101%] bad\r".as_slice(),
            b"999999999999999999999999/2\n".as_slice(),
            b"9/8 bytes\r".as_slice(),
            b"unrelated terminal summary\n".as_slice(),
        ] {
            let mut parser = AdbProgressParser::default();
            let mut observations = Vec::new();
            parser.push(frame, |value| observations.push(value));
            assert!(
                observations.is_empty(),
                "unexpected observation for {frame:?}"
            );
        }
    }

    #[test]
    fn progress_adapter_is_monotonic_and_only_success_fills_rounding_remainder() {
        let deltas = Mutex::new(Vec::new());
        let record = |delta| {
            deltas.lock().unwrap().push(delta);
        };
        let mut adapter = AdbProgressAdapter::new(Some(1_001), &record);
        adapter.observe(AdbProgressObservation::Percent(10));
        adapter.observe(AdbProgressObservation::Percent(10));
        adapter.observe(AdbProgressObservation::Percent(5));
        adapter.observe(AdbProgressObservation::Percent(99));
        assert_eq!(*deltas.lock().unwrap(), vec![100, 890]);
        adapter.complete_success();
        assert_eq!(*deltas.lock().unwrap(), vec![100, 890, 11]);
    }

    #[test]
    fn progress_adapter_keeps_unknown_totals_indeterminate() {
        let bytes = std::sync::atomic::AtomicU64::new(0);
        let record = |delta| {
            bytes.fetch_add(delta, std::sync::atomic::Ordering::AcqRel);
        };
        let mut adapter = AdbProgressAdapter::new(None, &record);
        adapter.observe(AdbProgressObservation::Percent(50));
        adapter.observe(AdbProgressObservation::Bytes {
            completed: 50,
            total: 100,
        });
        adapter.complete_success();
        assert_eq!(bytes.load(std::sync::atomic::Ordering::Acquire), 0);
    }

    #[test]
    fn output_callback_panic_is_isolated() {
        invoke_adb_output_callback(&|_| panic!("fixture callback panic"), b"first");

        let delivered = std::sync::atomic::AtomicBool::new(false);
        invoke_adb_output_callback(
            &|_| delivered.store(true, std::sync::atomic::Ordering::Release),
            b"second",
        );
        assert!(delivered.load(std::sync::atomic::Ordering::Acquire));
    }

    #[derive(Clone)]
    struct FakeRunner {
        stdout: Arc<Vec<u8>>,
        arguments: Arc<Mutex<Vec<OsString>>>,
    }

    impl FakeRunner {
        fn with_stdout(stdout: impl Into<Vec<u8>>) -> Self {
            Self {
                stdout: Arc::new(stdout.into()),
                arguments: Arc::new(Mutex::new(Vec::new())),
            }
        }
    }

    impl AdbCommandRunner for FakeRunner {
        fn run(
            &self,
            _: &Path,
            arguments: &[OsString],
            cancellation: &CancellationToken,
            _: Duration,
        ) -> Result<Output> {
            if cancellation.is_cancelled() {
                bail!("fixture ADB command cancelled");
            }
            *self.arguments.lock().unwrap() = arguments.to_vec();
            Ok(Output {
                status: std::process::ExitStatus::default(),
                stdout: self.stdout.as_ref().clone(),
                stderr: Vec::new(),
            })
        }
    }

    #[derive(Clone, Copy)]
    struct StreamingRunner;

    impl AdbCommandRunner for StreamingRunner {
        fn run(
            &self,
            _: &Path,
            _: &[OsString],
            _: &CancellationToken,
            _: Duration,
        ) -> Result<Output> {
            Ok(Output {
                status: std::process::ExitStatus::default(),
                stdout: Vec::new(),
                stderr: Vec::new(),
            })
        }

        fn run_with_output(
            &self,
            _: &Path,
            _: &[OsString],
            _: &CancellationToken,
            _: Duration,
            output_callback: &(dyn Fn(&[u8]) + Send + Sync),
        ) -> Result<Output> {
            output_callback(b"[ 10%] payload\r[ 50");
            output_callback(b"%] payload\r");
            self.run(
                Path::new("fixture-adb.exe"),
                &[],
                &CancellationToken::new(),
                Duration::ZERO,
            )
        }
    }

    #[test]
    fn adb_client_streams_native_progress_and_success_fills_only_the_remainder() {
        let client = AdbClient::new(PathBuf::from("fixture-adb.exe"), StreamingRunner);
        let deltas = Mutex::new(Vec::new());
        client
            .push_with_progress(
                "emulator-5554",
                Path::new("payload.bin"),
                "/sdcard/Download",
                &CancellationToken::new(),
                Some(1_000),
                &|delta| deltas.lock().unwrap().push(delta),
            )
            .unwrap();
        assert_eq!(*deltas.lock().unwrap(), vec![100, 400, 500]);
    }

    struct FolderStreamingRunner;

    impl AdbCommandRunner for FolderStreamingRunner {
        fn run(
            &self,
            _: &Path,
            arguments: &[OsString],
            _: &CancellationToken,
            _: Duration,
        ) -> Result<Output> {
            let stdout = if arguments.iter().any(|arg| arg == "superexplorer-metadata") {
                b"41ed|4096|1700000000\n".to_vec()
            } else {
                // Include a nested directory to exercise aggregate traversal.
                let script = arguments.last().unwrap().to_string_lossy();
                if script.contains("parent_b64=L2ZvbGRlcg==;") {
                    b"f\t6669727374\t81a4\t200\nd\t6e6573746564\t41ed\t\n".to_vec()
                } else {
                    b"f\t7365636f6e64\t81a4\t800\n".to_vec()
                }
            };
            Ok(Output {
                status: std::process::ExitStatus::default(),
                stdout,
                stderr: Vec::new(),
            })
        }

        fn run_with_output(
            &self,
            _: &Path,
            _: &[OsString],
            _: &CancellationToken,
            _: Duration,
            output_callback: &(dyn Fn(&[u8]) + Send + Sync),
        ) -> Result<Output> {
            output_callback(b"[ 10%] folder/first: 50%\r");
            output_callback(b"[ 20%] folder/first: 100%\r[ 50%] folder/nested/second: 37%\r");
            Ok(Output {
                status: std::process::ExitStatus::default(),
                stdout: Vec::new(),
                stderr: Vec::new(),
            })
        }
    }

    #[test]
    fn adb_folder_upload_and_download_report_intermediate_aggregate_bytes() {
        let directory = tempfile::tempdir().unwrap();
        let folder = directory.path().join("folder");
        std::fs::create_dir_all(folder.join("nested")).unwrap();
        std::fs::write(folder.join("first"), [0; 200]).unwrap();
        std::fs::write(folder.join("nested/second"), [0; 800]).unwrap();
        let provider = AdbProvider::new(AdbClient::new(
            PathBuf::from("fixture-adb.exe"),
            FolderStreamingRunner,
        ));
        provider
            .register_device([9; 16], "device-9".to_owned())
            .unwrap();
        let location = VirtualLocationDescriptor {
            provider_id: "adb".to_owned(),
            public_authority: Some("device-9".to_owned()),
            container_identity: [9; 16],
            container_generation: 1,
            entry_id: None,
            provider_entry_key: None,
            components: vec!["folder".to_owned()],
        };
        let deltas = Mutex::new(Vec::new());
        let record = |delta| deltas.lock().unwrap().push(delta);
        provider
            .upload_with_progress(&folder, &location, &CancellationToken::new(), &record)
            .unwrap();
        assert_eq!(*deltas.lock().unwrap(), [100, 100, 300, 500]);
        deltas.lock().unwrap().clear();
        provider
            .download_with_progress(
                &location,
                directory.path(),
                &CancellationToken::new(),
                &record,
            )
            .unwrap();
        assert_eq!(*deltas.lock().unwrap(), [100, 100, 300, 500]);
    }

    #[derive(Clone, Copy)]
    struct FailingStreamingRunner;

    impl AdbCommandRunner for FailingStreamingRunner {
        fn run(
            &self,
            _: &Path,
            _: &[OsString],
            _: &CancellationToken,
            _: Duration,
        ) -> Result<Output> {
            bail!("fixture transfer failed")
        }

        fn run_with_output(
            &self,
            _: &Path,
            _: &[OsString],
            _: &CancellationToken,
            _: Duration,
            output_callback: &(dyn Fn(&[u8]) + Send + Sync),
        ) -> Result<Output> {
            output_callback(b"[ 25%] payload\r");
            bail!("fixture transfer failed")
        }
    }

    #[test]
    fn adb_client_failure_preserves_intermediate_progress_without_filling_total() {
        let client = AdbClient::new(PathBuf::from("fixture-adb.exe"), FailingStreamingRunner);
        let deltas = Mutex::new(Vec::new());
        assert!(
            client
                .pull_with_progress(
                    "emulator-5554",
                    "/sdcard/Download/payload.bin",
                    Path::new("payload.bin"),
                    &CancellationToken::new(),
                    Some(1_000),
                    &|delta| deltas.lock().unwrap().push(delta),
                )
                .is_err()
        );
        assert_eq!(*deltas.lock().unwrap(), vec![250]);
    }

    #[test]
    fn parses_authorized_and_unauthorized_devices() {
        let devices =
            parse_devices("List of devices attached\nabc device product:x\ndef unauthorized\n")
                .unwrap();
        assert_eq!(devices.len(), 2);
        assert_eq!(devices[0].model.as_deref(), None);
        assert_eq!(devices[0].state, AdbDeviceState::Device);
        assert_eq!(devices[1].state, AdbDeviceState::Unauthorized);
    }

    const TWIN_DEVICES: &str = "List of devices attached\n\
        0123456789ABCDEF device product:a model:V2602A device:a transport_id:5\n\
        0123456789ABCDEF device product:b model:k6993v1_64 device:b transport_id:7\n\
        emulator-5554 device product:c model:Pixel device:c transport_id:1\n";

    #[test]
    fn devices_sharing_a_serial_get_distinct_stable_addresses() {
        let devices = parse_devices(TWIN_DEVICES).unwrap();
        let addresses = devices
            .iter()
            .map(|device| device.serial.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            addresses,
            [
                "0123456789ABCDEF~V2602A",
                "0123456789ABCDEF~k6993v1_64",
                "emulator-5554"
            ]
        );
        assert!(
            devices[..2]
                .iter()
                .all(|device| device.reported_serial == "0123456789ABCDEF")
        );
        assert_eq!(devices[1].model.as_deref(), Some("k6993v1 64"));
    }

    #[test]
    fn identical_models_sharing_a_serial_fall_back_to_transport_id() {
        let devices = parse_devices(
            "List of devices attached\n\
             SAME device model:X transport_id:3\n\
             SAME device model:X transport_id:4\n",
        )
        .unwrap();
        assert_eq!(devices[0].serial, "SAME~X~t3");
        assert_eq!(devices[1].serial, "SAME~X~t4");
    }

    #[test]
    fn commands_for_a_shared_serial_select_the_device_by_transport_id() {
        let runner = FakeRunner::with_stdout(TWIN_DEVICES.as_bytes().to_vec());
        let client = AdbClient::new(PathBuf::from("fixture-adb.exe"), runner.clone());
        let _ = client.list_directory("0123456789ABCDEF~k6993v1_64", "/sdcard");
        assert_eq!(
            runner.arguments.lock().unwrap()[..3],
            [
                OsString::from("-t"),
                OsString::from("7"),
                OsString::from("shell")
            ]
        );
        assert!(
            client
                .list_directory("0123456789ABCDEF~gone", "/sdcard")
                .is_err()
        );
    }

    #[test]
    fn rejects_command_injection_in_path_or_serial() {
        assert!(validate_serial("serial\nother").is_err());
        assert!(validate_remote_path("sdcard/Download").is_err());
    }

    #[test]
    fn apk_install_uses_exact_serial_replace_flag_and_single_path_argument() {
        let directory = tempfile::tempdir().unwrap();
        let apk = directory.path().join("QQ 測試 & update.apk");
        std::fs::write(&apk, b"fixture").unwrap();
        let runner = FakeRunner::with_stdout(b"Success\n".to_vec());
        AdbClient::new(PathBuf::from("fixture-adb.exe"), runner.clone())
            .install_apk("emulator-5554", &apk, &CancellationToken::new())
            .unwrap();
        assert_eq!(
            *runner.arguments.lock().unwrap(),
            vec![
                OsString::from("-s"),
                OsString::from("emulator-5554"),
                OsString::from("install"),
                OsString::from("-r"),
                apk.into_os_string(),
            ]
        );
    }

    #[test]
    fn adb_shell_mutations_quote_paths_with_spaces_and_apostrophes() {
        assert_eq!(shell_quote("/sdcard/New folder"), "'/sdcard/New folder'");
        assert_eq!(
            shell_quote("/sdcard/owner's folder"),
            "'/sdcard/owner'\\''s folder'"
        );

        let runner = FakeRunner::with_stdout(Vec::new());
        let client = AdbClient::new(PathBuf::from("fixture-adb.exe"), runner.clone());
        client
            .mkdir(
                "emulator-5554",
                "/sdcard/New folder",
                &CancellationToken::new(),
            )
            .unwrap();
        let arguments = runner.arguments.lock().unwrap();
        assert_eq!(arguments.last().unwrap(), "'/sdcard/New folder'");
    }

    #[test]
    fn adb_symlink_uses_fixed_script_and_separate_quoted_arguments() {
        let runner = FakeRunner::with_stdout(Vec::new());
        let client = AdbClient::new(PathBuf::from("fixture-adb.exe"), runner.clone());
        let target = "../target with ' quote";
        let link = "/sdcard/Download/link with ' quote";
        client
            .symlink("emulator-5554", target, link, &CancellationToken::new())
            .unwrap();

        let arguments = runner.arguments.lock().unwrap();
        assert_eq!(arguments[2], "shell");
        assert_eq!(arguments[3], "sh");
        assert_eq!(arguments[4], "-c");
        assert_eq!(
            arguments[5],
            OsString::from(shell_quote(ADB_SYMLINK_SCRIPT))
        );
        assert!(!arguments[5].to_string_lossy().contains(target));
        assert!(!arguments[5].to_string_lossy().contains(link));
        assert_eq!(arguments[7], OsString::from(shell_quote(target)));
        assert_eq!(arguments[8], OsString::from(shell_quote(link)));
    }

    #[test]
    fn adb_metadata_parses_mode_size_and_modification_time() {
        let runner = FakeRunner::with_stdout(b"41ed|4096|1700000000\n".to_vec());
        let client = AdbClient::new(PathBuf::from("fixture-adb.exe"), runner.clone());
        let metadata = client
            .metadata(
                "emulator-5554",
                "/sdcard/Download",
                &CancellationToken::new(),
            )
            .unwrap();
        assert_eq!(metadata.unix_mode, 0o040755);
        assert_eq!(metadata.size, 4096);
        assert_eq!(metadata.modified_unix_seconds, 1_700_000_000);
        assert_eq!(
            kind_from_unix_mode(metadata.unix_mode),
            RemoteEntryKind::Directory
        );
        let arguments = runner.arguments.lock().unwrap();
        assert_eq!(
            arguments[5],
            OsString::from(shell_quote(ADB_METADATA_SCRIPT))
        );
        assert_eq!(arguments[7], "'/sdcard/Download'");
    }

    #[test]
    fn symbolic_link_targets_allow_dangling_paths_but_reject_control_bytes() {
        for allowed in ["missing", "../missing target", "/absolute/missing"] {
            assert!(validate_symlink_target(allowed).is_ok());
        }
        for rejected in ["", "bad\0target", "bad\ntarget", "bad\rtarget"] {
            assert!(validate_symlink_target(rejected).is_err());
        }
    }

    #[test]
    fn adb_chmod_uses_octal_permission_argument_and_rejects_type_bits() {
        let runner = FakeRunner::with_stdout(Vec::new());
        let client = AdbClient::new(PathBuf::from("fixture-adb.exe"), runner.clone());
        client
            .chmod(
                "emulator-5554",
                "/sdcard/owner's file",
                0o4750,
                &CancellationToken::new(),
            )
            .unwrap();
        let arguments = runner.arguments.lock().unwrap();
        assert_eq!(arguments[3], "chmod");
        assert_eq!(arguments[4], "4750");
        assert_eq!(arguments[5], "--");
        assert_eq!(arguments[6], "'/sdcard/owner'\\''s file'");
        drop(arguments);
        assert!(
            client
                .chmod(
                    "emulator-5554",
                    "/sdcard/file",
                    0o100644,
                    &CancellationToken::new()
                )
                .is_err()
        );
    }

    #[test]
    fn parses_every_structured_directory_kind_and_hostile_safe_names() {
        let entries = parse_directory_entries(
            b"f\t66696c65\nd\t646972\nlf\t66696c652d6c696e6b\nld\t6469722d6c696e6b\nb\t62726f6b656e\nc\t6379636c65\nf\t737061636520616e642009746162\n",
        )
        .unwrap();
        assert_eq!(
            entries,
            vec![
                AdbDirectoryEntry {
                    name: "file".to_owned(),
                    kind: RemoteEntryKind::File,
                    unix_mode: None,
                    size: None,
                    modified_unix_seconds: None,
                },
                AdbDirectoryEntry {
                    name: "dir".to_owned(),
                    kind: RemoteEntryKind::Directory,
                    unix_mode: None,
                    size: None,
                    modified_unix_seconds: None,
                },
                AdbDirectoryEntry {
                    name: "file-link".to_owned(),
                    kind: RemoteEntryKind::FileSymlink,
                    unix_mode: None,
                    size: None,
                    modified_unix_seconds: None,
                },
                AdbDirectoryEntry {
                    name: "dir-link".to_owned(),
                    kind: RemoteEntryKind::DirectorySymlink,
                    unix_mode: None,
                    size: None,
                    modified_unix_seconds: None,
                },
                AdbDirectoryEntry {
                    name: "broken".to_owned(),
                    kind: RemoteEntryKind::BrokenSymlink,
                    unix_mode: None,
                    size: None,
                    modified_unix_seconds: None,
                },
                AdbDirectoryEntry {
                    name: "cycle".to_owned(),
                    kind: RemoteEntryKind::CircularSymlink,
                    unix_mode: None,
                    size: None,
                    modified_unix_seconds: None,
                },
                AdbDirectoryEntry {
                    name: "space and \ttab".to_owned(),
                    kind: RemoteEntryKind::File,
                    unix_mode: None,
                    size: None,
                    modified_unix_seconds: None,
                },
            ]
        );
    }

    #[test]
    fn parses_directory_entry_modification_time() {
        let entries = parse_directory_entries(
            b"f\t66696c65\t81a4\t12\t1700000000\nd\t646972\t41ed\t\t1700000100\nf\t78\t81a4\t1\t\n",
        )
        .unwrap();
        assert_eq!(entries[0].modified_unix_seconds, Some(1_700_000_000));
        assert_eq!(entries[0].size, Some(12));
        assert_eq!(entries[1].modified_unix_seconds, Some(1_700_000_100));
        assert_eq!(entries[1].size, None);
        assert_eq!(entries[2].modified_unix_seconds, None);
    }

    #[test]
    fn parses_optional_hex_unix_mode_without_failing_the_entry() {
        let entries = parse_directory_entries(
            b"d\t416e64726f6964\t41ed\nf\t62726f6b656e\tnot-hex\nf\t6d697373696e67\n",
        )
        .unwrap();
        assert_eq!(entries[0].unix_mode, Some(0o040755));
        assert_eq!(entries[1].unix_mode, None);
        assert_eq!(entries[2].unix_mode, None);
    }

    #[test]
    fn rejects_malformed_or_unrepresentable_directory_records() {
        assert!(parse_directory_entries(b"wat\t66696c65\n").is_err());
        assert!(parse_directory_entries(b"f\t123\n").is_err());
        assert!(parse_directory_entries(b"f\t6261640a6e616d65\n").is_err());
        assert!(parse_directory_entries(b"f-no-tab\n").is_err());
    }

    #[test]
    fn adb_listing_preserves_file_sizes_but_does_not_report_directory_inode_sizes() {
        let runner = FakeRunner::with_stdout(
            b"f\t656d707479\t81a4\t0\nf\t6c61726765\t81a4\t5368709120\nd\t666f6c646572\t41ed\t4096\nlf\t6c696e6b\ta1ff\t123\nld\t6469726c696e6b\ta1ff\t4096\nf\t756e6b6e6f776e\t81a4\t\n".to_vec(),
        );
        let provider = AdbProvider::new(AdbClient::new(PathBuf::from("fixture-adb.exe"), runner));
        provider
            .register_device([9; 16], "device-9".to_owned())
            .unwrap();
        let location = VirtualLocationDescriptor {
            provider_id: "adb".to_owned(),
            public_authority: Some("device-9".to_owned()),
            container_identity: [9; 16],
            container_generation: 1,
            entry_id: None,
            provider_entry_key: None,
            components: vec!["data".to_owned()],
        };
        let entries = provider.list(&location, &CancellationToken::new()).unwrap();
        assert_eq!(
            entries.iter().map(|entry| entry.size).collect::<Vec<_>>(),
            [Some(0), Some(5_368_709_120), None, Some(123), None, None]
        );
        assert_eq!(entries[0].unix_mode, Some(0o100644));
        assert_eq!(entries[3].kind, RemoteEntryKind::FileSymlink);
    }

    #[test]
    fn unavailable_or_invalid_adb_file_sizes_remain_unknown() {
        let entries = parse_directory_entries(
            b"f\t61\t81a4\t-1\nf\t62\t81a4\t18446744073709551616\nf\t63\t81a4\tnot-a-size\nf\t64\t81a4\nf\t65\n",
        ).unwrap();
        assert!(entries.iter().all(|entry| entry.size.is_none()));
    }

    #[test]
    fn adb_listing_uses_fixed_script_and_encoded_parent_path() {
        let runner = FakeRunner::with_stdout(b"ld\t70686f746f73\n".to_vec());
        let client = AdbClient::new(PathBuf::from("fixture-adb.exe"), runner.clone());
        let entries = client
            .list_directory("emulator-5554", "/storage/emulated/0")
            .unwrap();
        assert_eq!(entries[0].kind, RemoteEntryKind::DirectorySymlink);

        let arguments = runner.arguments.lock().unwrap();
        assert_eq!(arguments[2], "shell");
        assert_eq!(arguments.len(), 4);
        let remote_command = arguments[3].to_string_lossy();
        assert!(remote_command.contains(ADB_LIST_SCRIPT));
        assert!(remote_command.starts_with("parent_b64=L3N0b3JhZ2UvZW11bGF0ZWQvMA==;"));
        assert!(!remote_command.contains("/storage/emulated/0"));
        assert_eq!(encode_base64(b"/"), "Lw==");
    }

    #[test]
    fn adb_provider_preserves_link_side_location_and_cancellation() {
        let runner = FakeRunner::with_stdout(b"ld\t6c696e6b\n".to_vec());
        let provider = AdbProvider::new(AdbClient::new(PathBuf::from("fixture-adb.exe"), runner));
        provider
            .register_device([9; 16], "device-9".to_owned())
            .unwrap();
        let location = VirtualLocationDescriptor {
            provider_id: "adb".to_owned(),
            public_authority: Some("device-9".to_owned()),
            container_identity: [9; 16],
            container_generation: 1,
            entry_id: None,
            provider_entry_key: None,
            components: vec!["data".to_owned()],
        };
        let entry = provider
            .list(&location, &CancellationToken::new())
            .unwrap()
            .pop()
            .unwrap();
        assert_eq!(entry.kind, RemoteEntryKind::DirectorySymlink);
        assert!(matches!(
            entry.location,
            LocationDescriptor::Virtual(child)
                if child.components == ["data".to_owned(), "link".to_owned()]
        ));

        let cancellation = CancellationToken::new();
        cancellation.cancel();
        assert!(provider.list(&location, &cancellation).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn unix_system_runner_captures_output_times_out_and_cancels() {
        let output = SystemAdbCommandRunner
            .run(
                Path::new("/bin/sh"),
                &[OsString::from("-c"), OsString::from("echo adb-fixture")],
                &CancellationToken::new(),
                Duration::from_secs(5),
            )
            .expect("run controlled command");
        assert!(output.status.success());
        assert!(String::from_utf8_lossy(&output.stdout).contains("adb-fixture"));

        let sleep = [OsString::from("-c"), OsString::from("sleep 30")];
        let error = SystemAdbCommandRunner
            .run(
                Path::new("/bin/sh"),
                &sleep,
                &CancellationToken::new(),
                Duration::from_millis(25),
            )
            .expect_err("controlled command must time out");
        assert!(error.to_string().contains("timed out"));

        let cancellation = CancellationToken::new();
        cancellation.cancel();
        let error = SystemAdbCommandRunner
            .run(
                Path::new("/bin/sh"),
                &sleep,
                &cancellation,
                Duration::from_secs(5),
            )
            .expect_err("controlled command must be cancelled");
        assert!(error.to_string().contains("cancelled"));
    }

    #[cfg(windows)]
    #[test]
    fn system_runner_captures_background_console_output() {
        let output = SystemAdbCommandRunner
            .run(
                Path::new("where.exe"),
                &[OsString::from("cmd.exe")],
                &CancellationToken::new(),
                Duration::from_secs(5),
            )
            .expect("run controlled console command");
        assert!(output.status.success());
        assert!(String::from_utf8_lossy(&output.stdout).contains("cmd.exe"));
    }

    #[cfg(windows)]
    #[test]
    fn system_runner_preserves_timeout() {
        let error = SystemAdbCommandRunner
            .run(
                Path::new("ping.exe"),
                &[
                    OsString::from("-n"),
                    OsString::from("30"),
                    OsString::from("127.0.0.1"),
                ],
                &CancellationToken::new(),
                Duration::from_millis(25),
            )
            .expect_err("controlled command must time out");
        assert!(error.to_string().contains("timed out"));
    }

    #[cfg(windows)]
    #[test]
    fn system_runner_preserves_cancellation() {
        let cancellation = CancellationToken::new();
        cancellation.cancel();
        let error = SystemAdbCommandRunner
            .run(
                Path::new("ping.exe"),
                &[
                    OsString::from("-n"),
                    OsString::from("30"),
                    OsString::from("127.0.0.1"),
                ],
                &cancellation,
                Duration::from_secs(5),
            )
            .expect_err("controlled command must be cancelled");
        assert!(error.to_string().contains("cancelled"));
    }

    #[test]
    fn real_adb_discovery_uses_hidden_system_runner_when_available() {
        let Ok(client) = AdbClient::discover() else {
            return;
        };
        let devices = client.devices().expect("query real ADB device inventory");
        assert!(devices.iter().all(|device| !device.serial.is_empty()));
    }

    #[test]
    fn real_adb_root_listing_uses_structured_probe_when_device_is_available() {
        let Ok(client) = AdbClient::discover() else {
            return;
        };
        let Some(device) = client
            .devices()
            .expect("query real ADB device inventory")
            .into_iter()
            .find(|device| device.state == AdbDeviceState::Device)
        else {
            return;
        };
        let entries = client
            .list_directory(&device.serial, "/")
            .expect("list real ADB root with structured probe");
        assert!(entries.iter().all(|entry| !entry.name.is_empty()));
        if let Some(sdcard) = entries.iter().find(|entry| entry.name == "sdcard") {
            assert_eq!(
                sdcard.kind,
                RemoteEntryKind::DirectorySymlink,
                "Android /sdcard must be navigable through its symbolic link",
            );
        }
    }

    #[test]
    fn real_adb_listing_file_size_matches_stat_when_device_is_available() {
        let Ok(client) = AdbClient::discover() else {
            return;
        };
        let Some(device) = client
            .devices()
            .expect("query ADB devices")
            .into_iter()
            .find(|device| device.state == AdbDeviceState::Device)
        else {
            return;
        };
        let entries = client
            .list_directory(&device.serial, "/system")
            .expect("list system files");
        assert!(
            entries
                .iter()
                .filter(|entry| entry.kind.is_container())
                .all(|entry| entry.size.is_none())
        );
        let file = entries
            .iter()
            .find(|entry| entry.kind == RemoteEntryKind::File && entry.size.is_some())
            .expect("a readable system file has a listed size");
        let metadata = client
            .metadata(
                &device.serial,
                &format!("/system/{}", file.name),
                &CancellationToken::new(),
            )
            .expect("read file stat");
        assert_eq!(file.size, Some(metadata.size));
    }

    #[test]
    fn real_adb_metadata_uses_a_delimiter_preserved_by_adb_shell() {
        let Ok(client) = AdbClient::discover() else {
            return;
        };
        let Some(device) = client
            .devices()
            .expect("query real ADB device inventory")
            .into_iter()
            .find(|device| device.state == AdbDeviceState::Device)
        else {
            return;
        };
        let metadata = client
            .metadata(&device.serial, "/data/local/tmp", &CancellationToken::new())
            .expect("read real ADB metadata through the fixed script");
        assert_eq!(
            kind_from_unix_mode(metadata.unix_mode),
            RemoteEntryKind::Directory
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn unix_path_lookup_requires_absolute_entries_and_execute_bit() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let plain = dir.path().join("plain");
        let runnable = dir.path().join("runnable");
        std::fs::create_dir_all(&plain).unwrap();
        std::fs::create_dir_all(&runnable).unwrap();
        std::fs::write(plain.join("adb"), b"x").unwrap();
        std::fs::set_permissions(plain.join("adb"), std::fs::Permissions::from_mode(0o644))
            .unwrap();
        std::fs::write(runnable.join("adb"), b"x").unwrap();
        std::fs::set_permissions(runnable.join("adb"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        let search = std::env::join_paths([
            PathBuf::from("relative-dir"),
            PathBuf::new(),
            plain.clone(),
            runnable.clone(),
        ])
        .unwrap();
        assert_eq!(
            find_in_search_path(&search, ADB_EXECUTABLE_NAME),
            Some(runnable.join("adb"))
        );
        let only_plain = std::env::join_paths([plain]).unwrap();
        assert_eq!(find_in_search_path(&only_plain, ADB_EXECUTABLE_NAME), None);
    }
}
