#![expect(
    unsafe_code,
    reason = "setup uses COM shortcuts, elevation, and a native installer wizard"
)]

// `ui.rs` stays next to main.rs; this module is loaded via `#[path]` from there.
#[path = "ui.rs"]
mod ui;

use anyhow::{Context, Result, bail};
use std::{
    env, fs,
    io::{Cursor, Read, Write},
    mem::size_of,
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::Duration,
};
use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};

const MAGIC: &[u8; 8] = b"SESETUP1";
pub(crate) const PRODUCT_NAME: &str = "SuperExplorer";
pub(crate) const PRODUCT_PUBLISHER: &str = "Damody";
const PRODUCT_URL: &str = "https://github.com/damody/SuperExplorer";
const PRODUCT_REG_KEY: &str = r"Software\SuperExplorer";
const PRODUCT_UNINSTALL_KEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Uninstall\SuperExplorer";
const SERVICE_NAME: &str = "SuperExplorerMft";
/// SCM default DACL (SYSTEM, Administrators, interactive and service users), with only the
/// start right (RP) added for interactive users (IU).
const SERVICE_SDDL: &str = "D:(A;;CCLCSWRPWPDTLOCRRC;;;SY)(A;;CCDCLCSWRPWPDTLOCRSDRCWDWO;;;BA)(A;;CCLCSWRPLOCRRC;;;IU)(A;;CCLCSWLOCRRC;;;SU)";
// Must match the verb the app registers in explorer_intercept.rs.
const DIRECTORY_SHELL_KEY: &str = r"Software\Classes\Directory\shell";
const DIRECTORY_SHELL_VERB: &str = "SuperExplorerOpen";
const DIRECTORY_SHELL_BACKUP_VALUE: &str = "SuperExplorerBackupDefault";

/// Keep setup's launch attempt and inherited console output even if the UI
/// exits before its own diagnostics can start. The app handles de-elevation.
fn launch_after_install(install_dir: &Path) -> Result<()> {
    let log_path = install_dir.join("startup-launch.log");
    let mut log = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .with_context(|| format!("create startup log {}", log_path.display()))?;
    let exe = install_dir.join("SuperExplorer.exe");
    writeln!(
        log,
        "\nLaunch time={:?} executable={}",
        std::time::SystemTime::now(),
        exe.display()
    )?;
    let result = Command::new(&exe)
        .current_dir(install_dir)
        .stdout(Stdio::from(log.try_clone()?))
        .stderr(Stdio::from(log.try_clone()?))
        .spawn();
    match result {
        Ok(child) => {
            writeln!(
                log,
                "Launched PID={}; startup success is not yet confirmed",
                child.id()
            )?;
        }
        Err(error) => {
            writeln!(log, "Launch failed: {error}")?;
            log.flush()?;
            return Err(error)
                .with_context(|| format!("launch {}; log: {}", exe.display(), log_path.display()));
        }
    }
    log.flush()?;
    Ok(())
}

pub(crate) fn main() {
    match run() {
        Ok(()) => {}
        Err(error) => {
            let text = format!("{error:#}");
            eprintln!("{text}");
            // Elevated/silent runs lose stderr; keep the reason where support can find it.
            let log = env::temp_dir().join("SuperExplorer-Setup.log");
            if let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(&log) {
                let _ = writeln!(
                    file,
                    "{:?} args={:?} error={text}",
                    std::time::SystemTime::now(),
                    env::args().skip(1).collect::<Vec<_>>()
                );
            }
            if !is_silent() {
                message_box("SuperExplorer Setup", &text);
            }
            std::process::exit(1);
        }
    }
}

fn run() -> Result<()> {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.iter().any(|arg| arg == "--create-installer") {
        return create_installer(&args);
    }
    if is_uninstall_request(&args) {
        if is_silent() || has_flag(&args, "--skip-service") {
            return uninstall(&args);
        }
        return ui::run_uninstall();
    }
    if is_silent()
        || has_flag(&args, "--skip-service")
        || flag_value(&args, "--install-directory").is_some()
    {
        return install(&args);
    }
    ui::run_install()
}

fn is_silent() -> bool {
    env::args().any(|arg| arg.eq_ignore_ascii_case("/s") || arg == "--silent")
}

fn is_uninstall_request(args: &[String]) -> bool {
    args.iter().any(|arg| arg == "--uninstall")
        || env::current_exe()
            .ok()
            .and_then(|path| {
                path.file_name()
                    .map(|name| name.to_string_lossy().eq_ignore_ascii_case("Uninstall.exe"))
            })
            .unwrap_or(false)
}

fn flag_value<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter()
        .position(|arg| arg == name)
        .and_then(|index| args.get(index + 1))
        .map(String::as_str)
}

fn has_flag(args: &[String], name: &str) -> bool {
    args.iter().any(|arg| arg == name)
}

fn create_installer(args: &[String]) -> Result<()> {
    let payload =
        PathBuf::from(flag_value(args, "--payload-dir").context("missing --payload-dir")?);
    let output = PathBuf::from(flag_value(args, "--output").context("missing --output")?);
    let stub = env::current_exe().context("current setup stub")?;
    let zip_bytes = zip_directory(&payload)?;
    let mut stub_bytes =
        fs::read(&stub).with_context(|| format!("read stub {}", stub.display()))?;
    stub_bytes.extend_from_slice(&zip_bytes);
    stub_bytes.extend_from_slice(&(zip_bytes.len() as u64).to_le_bytes());
    stub_bytes.extend_from_slice(MAGIC);
    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&output, stub_bytes).with_context(|| format!("write {}", output.display()))?;
    println!("created installer {}", output.display());
    Ok(())
}

fn zip_directory(root: &Path) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    {
        let mut zip = ZipWriter::new(Cursor::new(&mut bytes));
        let options =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        add_zip_tree(&mut zip, root, Path::new(""), options)?;
        zip.finish()?;
    }
    Ok(bytes)
}

fn add_zip_tree(
    zip: &mut ZipWriter<Cursor<&mut Vec<u8>>>,
    abs: &Path,
    rel: &Path,
    options: SimpleFileOptions,
) -> Result<()> {
    for entry in fs::read_dir(abs).with_context(|| format!("read {}", abs.display()))? {
        let entry = entry?;
        let name = entry.file_name();
        let child_rel = rel.join(&name);
        let child_rel_text = child_rel.to_string_lossy().replace('\\', "/");
        if child_rel_text.contains("..") {
            bail!("payload path is not safe: {child_rel_text}");
        }
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            add_zip_tree(zip, &entry.path(), &child_rel, options)?;
        } else if file_type.is_file() {
            zip.start_file(&child_rel_text, options)?;
            let data = fs::read(entry.path())?;
            zip.write_all(&data)?;
        }
    }
    Ok(())
}

fn read_overlay() -> Result<Vec<u8>> {
    let exe = env::current_exe().context("current installer")?;
    let bytes = fs::read(&exe).with_context(|| format!("read {}", exe.display()))?;
    if bytes.len() < 16 || &bytes[bytes.len() - 8..] != MAGIC {
        bail!("this SuperExplorer setup binary has no payload; rebuild with --create-installer");
    }
    let size_offset = bytes.len() - 16;
    let zip_size =
        u64::from_le_bytes(bytes[size_offset..size_offset + 8].try_into().unwrap()) as usize;
    let zip_start = size_offset
        .checked_sub(zip_size)
        .context("installer overlay is truncated")?;
    Ok(bytes[zip_start..size_offset].to_vec())
}

fn extract_overlay(dest: &Path) -> Result<PathBuf> {
    let zip_bytes = read_overlay()?;
    let mut archive = ZipArchive::new(Cursor::new(zip_bytes))?;
    for index in 0..archive.len() {
        let mut file = archive.by_index(index)?;
        let name = file
            .enclosed_name()
            .context("zip entry is not safe")?
            .to_path_buf();
        let out = dest.join(&name);
        if file.is_dir() {
            fs::create_dir_all(&out)?;
            continue;
        }
        if let Some(parent) = out.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        fs::write(&out, bytes)?;
    }
    Ok(dest.to_path_buf())
}

pub(crate) fn payload_version() -> String {
    let Ok(bytes) = read_overlay() else {
        return String::new();
    };
    let Ok(mut archive) = ZipArchive::new(Cursor::new(bytes)) else {
        return String::new();
    };
    let Ok(mut file) = archive.by_name("setup-version.txt") else {
        return String::new();
    };
    let mut text = String::new();
    let _ = file.read_to_string(&mut text);
    text.trim().to_owned()
}

/// `%SystemRoot%\System32`, resolved from the environment so setup never assumes
/// Windows lives on `C:`. Absolute system binaries keep elevated setup off `PATH`.
fn system32_dir() -> PathBuf {
    ["SystemRoot", "windir"]
        .into_iter()
        .find_map(|variable| env::var_os(variable).filter(|value| !value.is_empty()))
        .map(PathBuf::from)
        .or_else(|| {
            env::var_os("SystemDrive")
                .filter(|value| !value.is_empty())
                .map(|drive| {
                    PathBuf::from(drive)
                        .join(std::path::MAIN_SEPARATOR_STR)
                        .join("Windows")
                })
        })
        .unwrap_or_else(|| PathBuf::from(r"\Windows"))
        .join("System32")
}

pub(crate) fn default_install_dir() -> Result<PathBuf> {
    let program_files = env::var_os("ProgramW6432")
        .or_else(|| env::var_os("ProgramFiles"))
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            env::var_os("SystemDrive")
                .filter(|value| !value.is_empty())
                .map(|drive| {
                    PathBuf::from(drive)
                        .join(std::path::MAIN_SEPARATOR_STR)
                        .join("Program Files")
                })
        })
        .context("Program Files is unavailable")?;
    Ok(program_files.join(PRODUCT_NAME))
}

fn install(args: &[String]) -> Result<()> {
    let skip_service = has_flag(args, "--skip-service");
    let install_dir = flag_value(args, "--install-directory")
        .map(PathBuf::from)
        .unwrap_or(default_install_dir()?);
    install_to(install_dir, skip_service, |_, _| {})
}

pub(crate) fn install_to(
    install_dir: PathBuf,
    skip_service: bool,
    mut progress: impl FnMut(&str, u32),
) -> Result<()> {
    if !skip_service {
        ensure_administrator(&install_dir)?;
    }
    progress("Preparing files", 8);
    let staging = tempfile::tempdir().context("payload staging")?;
    extract_overlay(staging.path()).context("extract installer payload")?;
    progress("Closing SuperExplorer", 18);
    let quiesce = staging.path().join("superexplorer-quiesce.exe");
    if quiesce.is_file() {
        run_checked(
            Command::new(&quiesce)
                .arg("--install-directory")
                .arg(&install_dir),
            "close running SuperExplorer",
        )?;
    }
    if !skip_service {
        progress("Stopping SuperExplorer MFT Service", 32);
        stop_service().context("stop SuperExplorer MFT Service")?;
    }
    progress("Copying program files", 55);
    fs::create_dir_all(install_dir.join("plugins"))
        .with_context(|| format!("create {}", install_dir.display()))?;
    copy_tree(staging.path(), &install_dir).context("copy program files")?;
    let uninstaller = install_dir.join("Uninstall.exe");
    fs::copy(env::current_exe()?, &uninstaller)
        .with_context(|| format!("write {}", uninstaller.display()))?;
    if !skip_service {
        progress("Configuring Windows service", 78);
        configure_service(&install_dir).context("configure SuperExplorer MFT Service")?;
        write_uninstall_registry(&install_dir).context("register uninstaller")?;
        progress("Creating shortcuts", 90);
        create_shortcut(
            &install_dir.join("SuperExplorer.exe"),
            &desktop_dir()?.join(format!("{PRODUCT_NAME}.lnk")),
        )?;
        let start_menu = start_menu_dir()?.join(PRODUCT_NAME);
        fs::create_dir_all(&start_menu)?;
        create_shortcut(
            &install_dir.join("SuperExplorer.exe"),
            &start_menu.join(format!("{PRODUCT_NAME}.lnk")),
        )?;
    }
    progress("Finishing", 100);
    let version = fs::read_to_string(install_dir.join("setup-version.txt"))
        .unwrap_or_else(|_| "unknown".to_owned());
    println!(
        "installed SuperExplorer {version} to {}",
        install_dir.display()
    );
    Ok(())
}

pub(crate) fn uninstall(args: &[String]) -> Result<()> {
    let skip_service = has_flag(args, "--skip-service");
    let install_dir = flag_value(args, "--install-directory")
        .map(PathBuf::from)
        .or_else(|| {
            env::current_exe()
                .ok()
                .and_then(|path| path.parent().map(Path::to_path_buf))
        })
        .context("unable to resolve uninstall directory")?;
    if !skip_service {
        ensure_administrator(&install_dir)?;
    }
    let quiesce = install_dir.join("superexplorer-quiesce.exe");
    if quiesce.is_file() {
        run_checked(
            Command::new(&quiesce)
                .arg("--install-directory")
                .arg(&install_dir),
            "close running SuperExplorer",
        )?;
    }
    // A closed or killed app can leave its folder verb behind; once the
    // executable is deleted, opening any folder would fail.
    restore_directory_shell_verb();
    if !skip_service {
        stop_service()?;
        delete_service()?;
        let _ = fs::remove_file(desktop_dir()?.join(format!("{PRODUCT_NAME}.lnk")));
        let start_menu = start_menu_dir()?.join(PRODUCT_NAME);
        let _ = fs::remove_file(start_menu.join(format!("{PRODUCT_NAME}.lnk")));
        let _ = fs::remove_dir(&start_menu);
        delete_reg_key(PRODUCT_UNINSTALL_KEY);
        delete_reg_key(PRODUCT_REG_KEY);
    }
    remove_installed_files(&install_dir)?;
    println!("uninstalled SuperExplorer from {}", install_dir.display());
    Ok(())
}

fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let dest = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            fs::create_dir_all(&dest)?;
            copy_tree(&entry.path(), &dest)?;
        } else {
            fs::copy(entry.path(), &dest).with_context(|| {
                format!("copy {} -> {}", entry.path().display(), dest.display())
            })?;
        }
    }
    Ok(())
}

fn remove_installed_files(install_dir: &Path) -> Result<()> {
    let files = [
        "SuperExplorer.exe",
        "explorer-extension-broker.exe",
        "superexplorer-mft-helper.exe",
        "superexplorer-mft-service.exe",
        "superexplorer-shell-reveal.exe",
        "superexplorer-indexed-search.exe",
        "explorer-extension-worker.exe",
        "superexplorer-quiesce.exe",
        "Everything64.dll",
        "setup-version.txt",
        "Uninstall.exe",
    ];
    for name in files {
        let _ = fs::remove_file(install_dir.join(name));
    }
    let plugins = install_dir.join("plugins");
    if plugins.is_dir() {
        for entry in fs::read_dir(&plugins)? {
            let entry = entry?;
            let _ = fs::remove_file(entry.path());
        }
        let _ = fs::remove_dir(&plugins);
    }
    let _ = fs::remove_dir(install_dir);
    Ok(())
}

fn run_checked(command: &mut Command, action: &str) -> Result<String> {
    let output = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .with_context(|| format!("launch {action}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    if !output.status.success() {
        bail!("{action} failed: {stdout}{stderr}");
    }
    Ok(stdout)
}

fn sc(args: &[&str]) -> Result<(i32, String)> {
    let output = Command::new(system32_dir().join("sc.exe"))
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .context("launch sc.exe")?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok((output.status.code().unwrap_or(1), text))
}

fn stop_service() -> Result<()> {
    let (code, text) = sc(&["query", SERVICE_NAME])?;
    if code != 0 && text.contains("1060") {
        return Ok(());
    }
    if text.to_ascii_uppercase().contains("STOPPED") {
        return Ok(());
    }
    let (stop_code, stop_text) = sc(&["stop", SERVICE_NAME])?;
    if stop_code != 0
        && !stop_text.contains("1061")
        && !stop_text.contains("1062")
        && !stop_text.contains("1060")
    {
        bail!("unable to stop {SERVICE_NAME}: {stop_text}");
    }
    for _ in 0..20 {
        let (query_code, query_text) = sc(&["query", SERVICE_NAME])?;
        if query_code != 0 && query_text.contains("1060") {
            return Ok(());
        }
        if query_text.to_ascii_uppercase().contains("STOPPED") {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(500));
    }
    let _ = Command::new(system32_dir().join("taskkill.exe"))
        .args(["/F", "/FI", &format!("SERVICES eq {SERVICE_NAME}")])
        .output();
    for _ in 0..10 {
        let (_, query_text) = sc(&["query", SERVICE_NAME])?;
        if query_text.contains("1060") || query_text.to_ascii_uppercase().contains("STOPPED") {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(500));
    }
    bail!("{SERVICE_NAME} did not enter STOPPED")
}

fn configure_service(install_dir: &Path) -> Result<()> {
    let bin = install_dir.join("superexplorer-mft-service.exe");
    let quoted = format!("\"{}\"", bin.display());
    let (code, text) = sc(&["query", SERVICE_NAME])?;
    if code != 0 {
        let (create_code, create_text) = sc(&[
            "create",
            SERVICE_NAME,
            "type=",
            "own",
            "binPath=",
            &quoted,
            "start=",
            "auto",
            "obj=",
            "LocalSystem",
            "DisplayName=",
            "SuperExplorer MFT Service",
        ])?;
        if create_code != 0 {
            bail!("unable to create {SERVICE_NAME}: {create_text}");
        }
    } else {
        let (config_code, config_text) = sc(&[
            "config",
            SERVICE_NAME,
            "type=",
            "own",
            "binPath=",
            &quoted,
            "start=",
            "auto",
            "obj=",
            "LocalSystem",
            "DisplayName=",
            "SuperExplorer MFT Service",
        ])?;
        if config_code != 0 {
            bail!("unable to configure {SERVICE_NAME}: {config_text} {text}");
        }
    }
    let _ = sc(&[
        "description",
        SERVICE_NAME,
        "Read-only NTFS metadata index for SuperExplorer folder snapshots",
    ]);
    // Default service DACL plus RP (start) for interactive users, so SuperExplorer can bring a
    // stopped service back. Users still cannot stop (WP), reconfigure, or delete it.
    let (sd_code, sd_text) = sc(&["sdset", SERVICE_NAME, SERVICE_SDDL])?;
    if sd_code != 0 {
        bail!("unable to set {SERVICE_NAME} permissions: {sd_text}");
    }
    // Restart after a crash or an error exit instead of staying stopped until reinstall.
    let (failure_code, failure_text) = sc(&[
        "failure",
        SERVICE_NAME,
        "reset=",
        "86400",
        "actions=",
        "restart/5000/restart/5000/restart/30000",
    ])?;
    if failure_code != 0 {
        bail!("unable to configure {SERVICE_NAME} recovery: {failure_text}");
    }
    let _ = sc(&["failureflag", SERVICE_NAME, "1"]);
    let (start_code, start_text) = sc(&["start", SERVICE_NAME])?;
    if start_code != 0 && !start_text.to_ascii_uppercase().contains("RUNNING") {
        bail!("unable to start {SERVICE_NAME}: {start_text}");
    }
    for _ in 0..30 {
        let (_, query_text) = sc(&["query", SERVICE_NAME])?;
        if query_text.to_ascii_uppercase().contains("RUNNING") {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(500));
    }
    bail!("{SERVICE_NAME} did not enter RUNNING")
}

fn delete_service() -> Result<()> {
    let (code, text) = sc(&["delete", SERVICE_NAME])?;
    if code != 0 && !text.contains("1060") {
        bail!("unable to delete {SERVICE_NAME}: {text}");
    }
    Ok(())
}

pub(crate) fn ensure_administrator_for_ui() -> Result<()> {
    ensure_administrator(&default_install_dir()?)
}

fn ensure_administrator(install_dir: &Path) -> Result<()> {
    if is_administrator() {
        return Ok(());
    }
    if is_silent() {
        bail!(
            "SuperExplorer setup must run as administrator to install into {}",
            install_dir.display()
        );
    }
    relaunch_elevated()?;
    std::process::exit(0);
}

fn is_administrator() -> bool {
    use windows::Win32::{
        Foundation::CloseHandle,
        Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation},
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };
    unsafe {
        let mut token = Default::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION::default();
        let mut returned = 0;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some(std::ptr::from_mut(&mut elevation).cast()),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut returned,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok && elevation.TokenIsElevated != 0
    }
}

fn relaunch_elevated() -> Result<()> {
    use windows::{
        Win32::UI::Shell::ShellExecuteW,
        Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
        core::{PCWSTR, w},
    };
    let exe = wide(&env::current_exe()?);
    let params = wide(&env::args().skip(1).collect::<Vec<_>>().join(" "));
    let dir = wide(env::current_dir()?);
    let result = unsafe {
        ShellExecuteW(
            None,
            w!("runas"),
            PCWSTR(exe.as_ptr()),
            PCWSTR(params.as_ptr()),
            PCWSTR(dir.as_ptr()),
            SW_SHOWNORMAL,
        )
    };
    if result.0 as usize <= 32 {
        bail!("unable to elevate SuperExplorer setup");
    }
    Ok(())
}

fn wide(value: impl AsRef<Path>) -> Vec<u16> {
    value
        .as_ref()
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect()
}

fn message_box(title: &str, body: &str) {
    use windows::{
        Win32::UI::WindowsAndMessaging::{MB_OK, MessageBoxW},
        core::PCWSTR,
    };
    let title = wide(Path::new(title));
    let body = wide(Path::new(body));
    unsafe {
        let _ = MessageBoxW(None, PCWSTR(body.as_ptr()), PCWSTR(title.as_ptr()), MB_OK);
    }
}

fn create_shortcut(target: &Path, link: &Path) -> Result<()> {
    use windows::{
        Win32::System::Com::{
            CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
            CoUninitialize, IPersistFile,
        },
        Win32::UI::Shell::{IShellLinkW, ShellLink},
        core::{Interface, PCWSTR},
    };
    if let Some(parent) = link.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("create shortcut folder {}", parent.display()))?;
    }
    let target_wide = wide(target);
    let link_wide = wide(link);
    // SAFETY: COM is initialized for this call only and every pointer outlives its call.
    let initialized = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
    let result = (|| unsafe {
        let link_obj: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link_obj.SetPath(PCWSTR(target_wide.as_ptr()))?;
        let persist: IPersistFile = link_obj.cast()?;
        persist.Save(PCWSTR(link_wide.as_ptr()), true)
    })();
    if initialized {
        // SAFETY: balances the successful CoInitializeEx above on this thread.
        unsafe { CoUninitialize() };
    }
    result.with_context(|| format!("create shortcut {}", link.display()))
}

/// Resolves the user's real shell folder. `%USERPROFILE%\Desktop` does not exist when the Desktop
/// is redirected (OneDrive backup, another drive), which failed setup with 0x80070003.
fn known_folder(id: &windows::core::GUID, label: &str) -> Result<PathBuf> {
    use windows::Win32::{
        System::Com::CoTaskMemFree,
        UI::Shell::{KF_FLAG_CREATE, SHGetKnownFolderPath},
    };
    // SAFETY: the GUID is a valid known-folder id; the returned buffer is freed below.
    let raw = unsafe { SHGetKnownFolderPath(id, KF_FLAG_CREATE, None) }
        .with_context(|| format!("locate the {label} folder"))?;
    // SAFETY: SHGetKnownFolderPath returned a NUL-terminated CoTaskMem string.
    let path = unsafe { raw.to_string() };
    // SAFETY: frees the string allocated by SHGetKnownFolderPath exactly once.
    unsafe { CoTaskMemFree(Some(raw.0.cast())) };
    Ok(PathBuf::from(path.with_context(|| {
        format!("decode the {label} folder path")
    })?))
}

fn desktop_dir() -> Result<PathBuf> {
    known_folder(&windows::Win32::UI::Shell::FOLDERID_Desktop, "Desktop")
}

fn start_menu_dir() -> Result<PathBuf> {
    known_folder(&windows::Win32::UI::Shell::FOLDERID_Programs, "Start menu")
}

fn write_uninstall_registry(install_dir: &Path) -> Result<()> {
    let version = fs::read_to_string(install_dir.join("setup-version.txt"))
        .unwrap_or_else(|_| "0.0.0.0".to_owned())
        .trim()
        .to_owned();
    let uninstall = format!("\"{}\\Uninstall.exe\"", install_dir.display());
    set_reg_sz(
        PRODUCT_REG_KEY,
        "InstallDir",
        &install_dir.display().to_string(),
    )?;
    set_reg_sz(PRODUCT_UNINSTALL_KEY, "DisplayName", PRODUCT_NAME)?;
    set_reg_sz(PRODUCT_UNINSTALL_KEY, "DisplayVersion", &version)?;
    set_reg_sz(PRODUCT_UNINSTALL_KEY, "Publisher", PRODUCT_PUBLISHER)?;
    set_reg_sz(PRODUCT_UNINSTALL_KEY, "URLInfoAbout", PRODUCT_URL)?;
    set_reg_sz(
        PRODUCT_UNINSTALL_KEY,
        "InstallLocation",
        &install_dir.display().to_string(),
    )?;
    set_reg_sz(
        PRODUCT_UNINSTALL_KEY,
        "DisplayIcon",
        &install_dir.join("SuperExplorer.exe").display().to_string(),
    )?;
    set_reg_sz(PRODUCT_UNINSTALL_KEY, "UninstallString", &uninstall)?;
    Ok(())
}

/// Writes HKLM directly. Spawning `reg.exe` failed on machines where Windows is not on C: or
/// where policy/antivirus blocks reg.exe, and only surfaced as an opaque "reg.exe add".
fn set_reg_sz(key: &str, name: &str, value: &str) -> Result<()> {
    set_reg_sz_under(
        windows::Win32::System::Registry::HKEY_LOCAL_MACHINE,
        "HKLM",
        key,
        name,
        value,
    )
}

fn set_reg_sz_under(
    root: windows::Win32::System::Registry::HKEY,
    root_name: &str,
    key: &str,
    name: &str,
    value: &str,
) -> Result<()> {
    use windows::{
        Win32::{
            Foundation::ERROR_SUCCESS,
            System::Registry::{
                HKEY, KEY_SET_VALUE, KEY_WOW64_64KEY, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey,
                RegCreateKeyExW, RegSetValueExW,
            },
        },
        core::PCWSTR,
    };
    let key_wide = wide(Path::new(key));
    let name_wide = wide(Path::new(name));
    let value_wide: Vec<u16> = value.encode_utf16().chain(Some(0)).collect();
    let mut handle = HKEY::default();
    // SAFETY: both strings are NUL-terminated and outlive the call; `handle` is writable.
    let status = unsafe {
        RegCreateKeyExW(
            root,
            PCWSTR(key_wide.as_ptr()),
            Some(0),
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE | KEY_WOW64_64KEY,
            None,
            &raw mut handle,
            None,
        )
    };
    if status != ERROR_SUCCESS {
        return Err(windows::core::Error::from(status.to_hresult()))
            .with_context(|| format!(r"create registry key {root_name}\{key}"));
    }
    // SAFETY: the byte view covers exactly the live UTF-16 buffer including its terminator.
    let bytes = unsafe {
        std::slice::from_raw_parts(value_wide.as_ptr().cast::<u8>(), value_wide.len() * 2)
    };
    // SAFETY: `handle` was opened with KEY_SET_VALUE above and is closed below.
    let status = unsafe {
        RegSetValueExW(
            handle,
            PCWSTR(name_wide.as_ptr()),
            Some(0),
            REG_SZ,
            Some(bytes),
        )
    };
    // SAFETY: closes the key opened above exactly once.
    let _ = unsafe { RegCloseKey(handle) };
    if status != ERROR_SUCCESS {
        return Err(windows::core::Error::from(status.to_hresult()))
            .with_context(|| format!(r"write registry value {root_name}\{key}\{name}"));
    }
    Ok(())
}

/// Removes the `HKCU\...\Directory\shell` verb the app registers while running
/// and restores the default verb it replaced, so folders open in File Explorer.
fn restore_directory_shell_verb() {
    use windows::{
        Win32::System::Registry::{
            HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_SZ, REG_VALUE_TYPE, RegCloseKey,
            RegDeleteTreeW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
        },
        core::PCWSTR,
    };
    let key_wide = wide(DIRECTORY_SHELL_KEY);
    let mut handle = HKEY::default();
    // SAFETY: the key name is NUL-terminated and `handle` is writable.
    let opened = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(key_wide.as_ptr()),
            Some(0),
            KEY_READ | KEY_WRITE,
            &raw mut handle,
        )
    };
    if opened.is_err() {
        return;
    }
    let read = |name: &[u16]| -> Option<String> {
        let mut buffer = [0_u16; 512];
        let mut bytes = u32::try_from(size_of::<[u16; 512]>()).ok()?;
        let mut kind = REG_VALUE_TYPE::default();
        // SAFETY: `name` is NUL-terminated (or empty for the default value) and
        // `bytes` describes the writable buffer.
        let status = unsafe {
            RegQueryValueExW(
                handle,
                if name.is_empty() {
                    PCWSTR::null()
                } else {
                    PCWSTR(name.as_ptr())
                },
                None,
                Some(&raw mut kind),
                Some(buffer.as_mut_ptr().cast()),
                Some(&raw mut bytes),
            )
        };
        if status.is_err() || kind != REG_SZ {
            return None;
        }
        let len = buffer
            .iter()
            .position(|&ch| ch == 0)
            .unwrap_or(buffer.len());
        Some(String::from_utf16_lossy(&buffer[..len]))
    };
    let verb_wide = wide(DIRECTORY_SHELL_VERB);
    let backup_wide = wide(DIRECTORY_SHELL_BACKUP_VALUE);
    if read(&[]).as_deref() == Some(DIRECTORY_SHELL_VERB) {
        match read(&backup_wide) {
            Some(prior) if !prior.is_empty() && prior != DIRECTORY_SHELL_VERB => {
                let prior_wide = wide(&prior);
                // SAFETY: the value bytes come from a live NUL-terminated buffer.
                let _ = unsafe {
                    RegSetValueExW(
                        handle,
                        PCWSTR::null(),
                        Some(0),
                        REG_SZ,
                        Some(std::slice::from_raw_parts(
                            prior_wide.as_ptr().cast(),
                            prior_wide.len() * 2,
                        )),
                    )
                };
            }
            _ => {
                // SAFETY: deletes the default value of the opened key.
                let _ = unsafe { RegDeleteValueW(handle, PCWSTR::null()) };
            }
        }
    }
    // SAFETY: names are NUL-terminated and the key is closed exactly once.
    unsafe {
        let _ = RegDeleteValueW(handle, PCWSTR(backup_wide.as_ptr()));
        let _ = RegDeleteTreeW(handle, PCWSTR(verb_wide.as_ptr()));
        let _ = RegCloseKey(handle);
    }
}

fn delete_reg_key(key: &str) {
    delete_reg_key_under(windows::Win32::System::Registry::HKEY_LOCAL_MACHINE, key);
}

fn delete_reg_key_under(root: windows::Win32::System::Registry::HKEY, key: &str) {
    use windows::{
        Win32::System::Registry::{
            HKEY, KEY_ALL_ACCESS, KEY_WOW64_64KEY, RegCloseKey, RegDeleteKeyExW, RegDeleteTreeW,
            RegOpenKeyExW,
        },
        core::PCWSTR,
    };
    let key_wide = wide(Path::new(key));
    let mut handle = HKEY::default();
    // SAFETY: the key name is NUL-terminated and `handle` is writable.
    let opened = unsafe {
        RegOpenKeyExW(
            root,
            PCWSTR(key_wide.as_ptr()),
            Some(0),
            KEY_ALL_ACCESS | KEY_WOW64_64KEY,
            &raw mut handle,
        )
    };
    if opened.is_err() {
        // Absent keys are already uninstalled; uninstall stays best-effort like before.
        return;
    }
    // SAFETY: removes every subkey/value under the opened key, then the key itself.
    unsafe {
        let _ = RegDeleteTreeW(handle, PCWSTR::null());
        let _ = RegCloseKey(handle);
        let _ = RegDeleteKeyExW(root, PCWSTR(key_wide.as_ptr()), KEY_WOW64_64KEY.0, None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcut_folders_come_from_the_shell_not_userprofile() {
        for folder in [desktop_dir().unwrap(), start_menu_dir().unwrap()] {
            assert!(folder.is_dir(), "{} must exist", folder.display());
        }
    }

    #[test]
    fn registry_values_are_written_and_removed_without_reg_exe() {
        use windows::Win32::System::Registry::HKEY_CURRENT_USER;
        let key = format!(r"Software\SuperExplorerSetupTest-{}", std::process::id());
        set_reg_sz_under(
            HKEY_CURRENT_USER,
            "HKCU",
            &key,
            "InstallDir",
            r"D:\Apps\超級",
        )
        .expect("write registry value");
        let query = || {
            Command::new("reg.exe")
                .args(["query", &format!(r"HKCU\{key}"), "/v", "InstallDir"])
                .output()
                .expect("query registry")
        };
        let found = query();
        assert!(found.status.success(), "value must exist after writing");
        assert!(String::from_utf8_lossy(&found.stdout).contains(r"D:\Apps\"));
        delete_reg_key_under(HKEY_CURRENT_USER, &key);
        assert!(!query().status.success(), "key must be removed");
        delete_reg_key_under(HKEY_CURRENT_USER, &key);
    }

    #[test]
    fn missing_installed_app_returns_error_and_leaves_launch_log() {
        let install_dir = tempfile::tempdir().unwrap();
        let error = launch_after_install(install_dir.path()).unwrap_err();
        let log = fs::read_to_string(install_dir.path().join("startup-launch.log")).unwrap();
        assert!(log.contains("Launch failed:"));
        assert!(log.contains("SuperExplorer.exe"));
        assert!(format!("{error:#}").contains("startup-launch.log"));
    }

    #[test]
    fn removal_owns_the_explorer_indexed_search_helper() {
        let installation = tempfile::tempdir().unwrap();
        let helper = installation.path().join("superexplorer-indexed-search.exe");
        let companion = installation.path().join("superdesktop-indexed-search.exe");
        fs::write(&helper, b"SuperExplorer helper").unwrap();
        fs::write(&companion, b"SuperDesktop helper").unwrap();
        remove_installed_files(installation.path()).unwrap();
        assert!(!helper.exists());
        assert_eq!(fs::read(companion).unwrap(), b"SuperDesktop helper");
    }

    #[test]
    fn packs_and_extracts_payload_without_service() {
        let payload = tempfile::tempdir().unwrap();
        fs::write(payload.path().join("hello.txt"), b"ok").unwrap();
        fs::write(payload.path().join("setup-version.txt"), "1.2.3.4").unwrap();
        let packed = payload.path().join("packed.exe");
        create_installer(&[
            "--create-installer".into(),
            "--payload-dir".into(),
            payload.path().display().to_string(),
            "--output".into(),
            packed.display().to_string(),
        ])
        .unwrap();
        let bytes = fs::read(&packed).unwrap();
        assert!(bytes.ends_with(MAGIC));
    }
}
