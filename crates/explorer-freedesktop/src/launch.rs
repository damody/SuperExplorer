//! Launching applications from desktop entries, the default opener, and terminal emulators.
//!
//! Every child is spawned detached: stdio goes to `/dev/null`, it gets its own process group, and
//! a short-lived thread waits on it so it never lingers as a zombie.

use std::env;
use std::ffi::OsStr;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;

use crate::desktop_entry::DesktopEntry;
use crate::xdg;

/// Whether `path` is a regular file with an execute bit set.
pub(crate) fn is_executable(path: &Path) -> bool {
    path.metadata()
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

/// Locate an executable: a name containing `/` is checked directly, otherwise each `$PATH`
/// directory is searched.
pub fn find_in_path(name: &str) -> Option<PathBuf> {
    if name.is_empty() {
        return None;
    }
    if name.contains('/') {
        let path = PathBuf::from(name);
        return is_executable(&path).then_some(path);
    }
    let path_var = env::var_os("PATH")?;
    env::split_paths(&path_var)
        .filter(|dir| !dir.as_os_str().is_empty())
        .map(|dir| dir.join(name))
        .find(|candidate| is_executable(candidate))
}

fn not_found(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, what.to_owned())
}

/// Spawn `argv` detached in `cwd`, reaping it on a background thread. `on_exit` runs on that
/// thread with whether the child exited successfully.
fn spawn_detached_then<S, F>(argv: &[S], cwd: &Path, on_exit: F) -> io::Result<()>
where
    S: AsRef<OsStr>,
    F: FnOnce(bool) + Send + 'static,
{
    let (program, rest) = argv
        .split_first()
        .ok_or_else(|| not_found("empty command"))?;
    let mut child = Command::new(program)
        .args(rest)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()?;
    let reaper = thread::Builder::new()
        .name("explorer-launch-reaper".to_owned())
        .spawn(move || {
            let ok = child.wait().is_ok_and(|status| status.success());
            on_exit(ok);
        });
    // If the thread cannot be created the child is still running; it will be reparented when we
    // exit, so a failed reaper is not a launch failure.
    drop(reaper);
    Ok(())
}

fn spawn_detached<S: AsRef<OsStr>>(argv: &[S], cwd: &Path) -> io::Result<()> {
    spawn_detached_then(argv, cwd, |_| {})
}

fn fallback_dir() -> PathBuf {
    xdg::home_dir().unwrap_or_else(|| PathBuf::from("/"))
}

/// Working directory for launching `entry` on `files`: its `Path=` key when that exists, else
/// the first file's parent directory, else the home directory.
fn launch_dir(entry: &DesktopEntry, files: &[PathBuf]) -> PathBuf {
    if let Some(dir) = entry.working_dir.as_ref().filter(|dir| dir.is_dir()) {
        return dir.clone();
    }
    files
        .first()
        .and_then(|file| file.parent())
        .filter(|parent| !parent.as_os_str().is_empty() && parent.is_dir())
        .map_or_else(fallback_dir, Path::to_path_buf)
}

/// Launch `entry` with `files`. `Exec` is expanded (possibly into several processes, one per file
/// for `%f`/`%u`), wrapped in [`terminal_command`] when `Terminal=true`, and spawned detached.
///
/// # Errors
/// `Exec` cannot be expanded, no terminal is found for `Terminal=true`, or a spawn fails (the
/// remaining commands are still attempted).
pub fn launch(entry: &DesktopEntry, files: &[PathBuf]) -> io::Result<()> {
    let commands = entry
        .expand_exec(files)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
    let prefix = if entry.terminal {
        Some(terminal_command().ok_or_else(|| not_found("no terminal emulator found"))?)
    } else {
        None
    };
    let cwd = launch_dir(entry, files);
    let mut first_error = None;
    for argv in commands {
        let argv = match &prefix {
            Some(prefix) => prefix.iter().cloned().chain(argv).collect(),
            None => argv,
        };
        if let Err(error) = spawn_detached(&argv, &cwd) {
            first_error.get_or_insert(error);
        }
    }
    first_error.map_or(Ok(()), Err)
}

/// Argument that makes a known terminal run the rest of the command line, if one is needed.
fn exec_arg_for(program: &str) -> Option<&'static str> {
    match program {
        "gnome-terminal" | "kgx" => Some("--"),
        "xfce4-terminal" | "terminator" | "mate-terminal" => Some("-x"),
        "kitty" | "foot" => None,
        _ => Some("-e"),
    }
}

/// Option that sets the starting directory of a known terminal.
fn working_dir_arg(program: &str, dir: &Path) -> Option<String> {
    let dir = dir.to_string_lossy();
    match program {
        "gnome-terminal" | "xfce4-terminal" | "alacritty" | "mate-terminal" | "kgx" => {
            Some(format!("--working-directory={dir}"))
        }
        "konsole" => Some(format!("--workdir={dir}")),
        "kitty" => Some(format!("--directory={dir}")),
        _ => None,
    }
}

fn program_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn gsettings_string(key: &str) -> Option<String> {
    let gsettings = find_in_path("gsettings")?;
    let output = Command::new(gsettings)
        .args([
            "get",
            "org.gnome.desktop.default-applications.terminal",
            key,
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    let text = text.trim();
    let text = text
        .strip_prefix('\'')
        .and_then(|rest| rest.strip_suffix('\''))
        .unwrap_or(text);
    Some(text.to_owned())
}

/// The terminal emulator executable and its program name, without any exec argument.
fn terminal_program() -> Option<(PathBuf, Option<String>)> {
    if let Some(exec) = gsettings_string("exec").filter(|exec| !exec.is_empty())
        && let Some(path) = find_in_path(&exec)
    {
        let exec_arg = gsettings_string("exec-arg");
        return Some((path, exec_arg));
    }
    [
        "x-terminal-emulator",
        "gnome-terminal",
        "konsole",
        "xfce4-terminal",
        "kitty",
        "alacritty",
        "xterm",
    ]
    .iter()
    .find_map(|name| find_in_path(name).map(|path| (path, None)))
}

/// The argv prefix that runs a command in a terminal emulator, for example
/// `["/usr/bin/x-terminal-emulator", "-e"]`; append the command to it.
///
/// Order: GNOME's `org.gnome.desktop.default-applications.terminal exec` (with its `exec-arg`),
/// `x-terminal-emulator`, then gnome-terminal, konsole, xfce4-terminal, kitty, alacritty, xterm.
/// `x-terminal-emulator` always gets `-e`, the only option Debian policy guarantees.
pub fn terminal_command() -> Option<Vec<String>> {
    let (path, gsettings_arg) = terminal_program()?;
    let name = program_name(&path);
    let arg = if name == "x-terminal-emulator" {
        Some("-e".to_owned())
    } else {
        gsettings_arg
            .filter(|arg| !arg.is_empty())
            .or_else(|| exec_arg_for(&name).map(str::to_owned))
    };
    let mut prefix = vec![path.to_string_lossy().into_owned()];
    prefix.extend(arg);
    Some(prefix)
}

/// Open a terminal emulator whose shell starts in `dir`.
///
/// # Errors
/// No terminal emulator is found or it cannot be spawned.
pub fn open_terminal_in(dir: &Path) -> io::Result<()> {
    let (path, _) = terminal_program().ok_or_else(|| not_found("no terminal emulator found"))?;
    let mut argv = vec![path.as_os_str().to_owned()];
    if let Some(arg) = working_dir_arg(&program_name(&path), dir) {
        argv.push(arg.into());
    }
    spawn_detached(&argv, dir)
}

/// Open `path` with the desktop's default handler: `gio open`, falling back to `xdg-open` when
/// gio is missing or reports failure. Used when no desktop entry was found.
///
/// # Errors
/// Neither `gio` nor `xdg-open` can be spawned.
pub fn open_with_default(path: &Path) -> io::Result<()> {
    let cwd = path
        .parent()
        .filter(|parent| parent.is_dir())
        .map_or_else(fallback_dir, Path::to_path_buf);
    let xdg_open = find_in_path("xdg-open");
    if let Some(gio) = find_in_path("gio") {
        let target = path.to_path_buf();
        let retry_cwd = cwd.clone();
        let retry = xdg_open.clone();
        let argv = [
            gio.into_os_string(),
            "open".into(),
            path.as_os_str().to_owned(),
        ];
        if spawn_detached_then(&argv, &cwd, move |ok| {
            if !ok && let Some(xdg_open) = retry {
                let _ = spawn_detached(&[xdg_open.as_os_str(), target.as_os_str()], &retry_cwd);
            }
        })
        .is_ok()
        {
            return Ok(());
        }
    }
    let xdg_open = xdg_open.ok_or_else(|| not_found("neither gio nor xdg-open is available"))?;
    spawn_detached(&[xdg_open.as_os_str(), path.as_os_str()], &cwd)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_in_path_finds_sh() {
        let sh = find_in_path("sh").expect("sh in PATH");
        assert!(is_executable(&sh));
        assert_eq!(find_in_path("/bin/sh"), Some(PathBuf::from("/bin/sh")));
        assert!(find_in_path("no-such-program-for-explorer-test").is_none());
        assert!(find_in_path("").is_none());
    }

    #[test]
    fn terminal_command_is_executable() {
        let has_x_term = find_in_path("x-terminal-emulator").is_some();
        let command = terminal_command();
        if has_x_term {
            assert!(command.is_some());
        }
        if let Some(command) = command {
            assert!(!command.is_empty());
            assert!(is_executable(Path::new(&command[0])), "{command:?}");
        }
    }

    #[test]
    fn terminal_arguments() {
        assert_eq!(exec_arg_for("gnome-terminal"), Some("--"));
        assert_eq!(exec_arg_for("konsole"), Some("-e"));
        assert_eq!(exec_arg_for("xfce4-terminal"), Some("-x"));
        assert_eq!(exec_arg_for("kitty"), None);
        assert_eq!(
            working_dir_arg("gnome-terminal", Path::new("/tmp/a b")).as_deref(),
            Some("--working-directory=/tmp/a b")
        );
        assert_eq!(working_dir_arg("xterm", Path::new("/tmp")), None);
    }

    #[test]
    fn detached_spawn_reaps_and_reports() {
        let (tx, rx) = std::sync::mpsc::channel();
        spawn_detached_then(&["true"], Path::new("/"), move |ok| {
            let _ = tx.send(ok);
        })
        .unwrap();
        assert_eq!(
            rx.recv_timeout(std::time::Duration::from_secs(10)),
            Ok(true)
        );
        assert!(spawn_detached(&["no-such-program-for-explorer-test"], Path::new("/")).is_err());
    }

    #[test]
    fn launch_dir_prefers_path_key_then_parent() {
        let mut entry = DesktopEntry::parse_with_locale(
            "[Desktop Entry]\nType=Application\nName=t\nExec=true\n",
            "t.desktop",
            Path::new(""),
            None,
        )
        .unwrap();
        assert_eq!(
            launch_dir(&entry, &[PathBuf::from("/usr/bin/env")]),
            PathBuf::from("/usr/bin")
        );
        entry.working_dir = Some(PathBuf::from("/"));
        assert_eq!(
            launch_dir(&entry, &[PathBuf::from("/usr/bin/env")]),
            PathBuf::from("/")
        );
    }
}
