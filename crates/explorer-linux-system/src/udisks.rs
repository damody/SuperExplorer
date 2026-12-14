//! Unmount and eject through `UDisks2` (system D-Bus), with `udisksctl`, `gio`,
//! `fusermount`, and `umount` fallbacks.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use zbus::{
    blocking::{Connection, Proxy},
    zvariant::{OwnedObjectPath, Value},
};

const DESTINATION: &str = "org.freedesktop.UDisks2";

/// What the user asked for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UnmountAction {
    /// Unmount the filesystem only.
    Unmount,
    /// Unmount, then eject media / power off the drive / detach a loop device.
    Eject,
}

/// Which mechanism finished the request (for diagnostics and the report).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UnmountMethod {
    UDisks2,
    Command(String),
}

/// Unmount target described by the mount table.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UnmountTarget {
    pub mount_point: PathBuf,
    pub device: Option<PathBuf>,
    pub fs_type: String,
}

/// Unmounts (and optionally ejects) `target`.
///
/// # Errors
///
/// Returns every attempted mechanism's message when all of them fail.
pub fn unmount(target: &UnmountTarget, action: UnmountAction) -> Result<UnmountMethod, String> {
    let mut errors = Vec::new();
    if let Some(device) = &target.device {
        match udisks_unmount(device, action) {
            Ok(()) => return Ok(UnmountMethod::UDisks2),
            Err(error) => errors.push(format!("UDisks2: {error}")),
        }
    }
    for command in fallback_commands(target) {
        match run(&command) {
            Ok(()) => {
                if action == UnmountAction::Eject
                    && let Some(device) = &target.device
                {
                    // Best effort: the filesystem is already safe to remove.
                    let device = device.to_string_lossy().into_owned();
                    let detach = if device.starts_with("/dev/loop") {
                        "loop-delete"
                    } else {
                        "power-off"
                    };
                    let _ = run(&[
                        "udisksctl".into(),
                        detach.into(),
                        "--no-user-interaction".into(),
                        "-b".into(),
                        device,
                    ]);
                }
                return Ok(UnmountMethod::Command(command.join(" ")));
            }
            Err(error) => errors.push(error),
        }
    }
    Err(errors.join("; "))
}

/// Ordered command-line fallbacks for `target`.
pub fn fallback_commands(target: &UnmountTarget) -> Vec<Vec<String>> {
    let point = target.mount_point.to_string_lossy().into_owned();
    let mut commands = Vec::new();
    if let Some(device) = &target.device {
        let device = device.to_string_lossy().into_owned();
        commands.push(vec![
            "udisksctl".into(),
            "unmount".into(),
            "--no-user-interaction".into(),
            "-b".into(),
            device,
        ]);
    }
    commands.push(vec![
        "gio".into(),
        "mount".into(),
        "-u".into(),
        point.clone(),
    ]);
    if target.fs_type.starts_with("fuse") {
        commands.push(vec!["fusermount3".into(), "-u".into(), point.clone()]);
        commands.push(vec!["fusermount".into(), "-u".into(), point.clone()]);
    }
    commands.push(vec!["umount".into(), point]);
    commands
}

/// Longest a fallback command may run; a hung FUSE daemon or network share must not
/// keep the caller waiting forever.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(20);

fn run(command: &[String]) -> Result<(), String> {
    let Some((program, arguments)) = command.split_first() else {
        return Err("empty command".into());
    };
    let mut child = Command::new(program)
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("{program}: {error}"))?;
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() > COMMAND_TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{}: timed out", command.join(" ")));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(error) => return Err(format!("{program}: {error}")),
        }
    };
    if status.success() {
        Ok(())
    } else {
        let mut stderr = String::new();
        if let Some(mut pipe) = child.stderr.take() {
            let _ = std::io::Read::read_to_string(&mut pipe, &mut stderr);
        }
        Err(format!("{}: {}", command.join(" "), stderr.trim()))
    }
}

/// Every call is non-interactive: an unmount from the file manager must never pop a
/// polkit password dialog; it fails instead and the error is shown.
fn no_options() -> HashMap<&'static str, Value<'static>> {
    HashMap::from([("auth.no_user_interaction", Value::Bool(true))])
}

fn udisks_unmount(device: &Path, action: UnmountAction) -> Result<(), String> {
    let connection = Connection::system().map_err(|error| error.to_string())?;
    let block = resolve_block_object(&connection, device)?;
    let filesystem = Proxy::new(
        &connection,
        DESTINATION,
        block.as_str(),
        "org.freedesktop.UDisks2.Filesystem",
    )
    .map_err(|error| error.to_string())?;
    filesystem
        .call_method("Unmount", &(no_options(),))
        .map_err(|error| format!("Unmount: {error}"))?;
    if action == UnmountAction::Unmount {
        return Ok(());
    }
    // The filesystem is unmounted and safe to remove; detaching the drive is best effort
    // (a loop device set up by `udisksctl loop-setup` usually auto-clears anyway).
    if let Err(error) = eject_block(&connection, &block) {
        tracing::info!(%error, device = %device.display(), "unmounted; eject step skipped");
    }
    Ok(())
}

fn eject_block(connection: &Connection, block: &OwnedObjectPath) -> Result<(), String> {
    // Loop devices detach instead of ejecting a drive.
    if loop_backing_file(connection, block).is_some() {
        let loop_proxy = Proxy::new(
            connection,
            DESTINATION,
            block.as_str(),
            "org.freedesktop.UDisks2.Loop",
        )
        .map_err(|error| error.to_string())?;
        return loop_proxy
            .call_method("Delete", &(no_options(),))
            .map(|_| ())
            .map_err(|error| format!("Loop.Delete: {error}"));
    }
    let block_proxy = Proxy::new(
        connection,
        DESTINATION,
        block.as_str(),
        "org.freedesktop.UDisks2.Block",
    )
    .map_err(|error| error.to_string())?;
    let drive: OwnedObjectPath = block_proxy
        .get_property("Drive")
        .map_err(|error| format!("Block.Drive: {error}"))?;
    if drive.as_str() == "/" {
        return Ok(());
    }
    let drive_proxy = Proxy::new(
        connection,
        DESTINATION,
        drive.as_str(),
        "org.freedesktop.UDisks2.Drive",
    )
    .map_err(|error| error.to_string())?;
    let ejectable = drive_proxy
        .get_property::<bool>("Ejectable")
        .unwrap_or(false);
    let can_power_off = drive_proxy
        .get_property::<bool>("CanPowerOff")
        .unwrap_or(false);
    if ejectable {
        drive_proxy
            .call_method("Eject", &(no_options(),))
            .map_err(|error| format!("Drive.Eject: {error}"))?;
    } else if can_power_off {
        drive_proxy
            .call_method("PowerOff", &(no_options(),))
            .map_err(|error| format!("Drive.PowerOff: {error}"))?;
    }
    Ok(())
}

fn loop_backing_file(connection: &Connection, block: &OwnedObjectPath) -> Option<Vec<u8>> {
    Proxy::new(
        connection,
        DESTINATION,
        block.as_str(),
        "org.freedesktop.UDisks2.Loop",
    )
    .ok()?
    .get_property::<Vec<u8>>("BackingFile")
    .ok()
}

fn resolve_block_object(connection: &Connection, device: &Path) -> Result<OwnedObjectPath, String> {
    let manager = Proxy::new(
        connection,
        DESTINATION,
        "/org/freedesktop/UDisks2/Manager",
        "org.freedesktop.UDisks2.Manager",
    )
    .map_err(|error| error.to_string())?;
    let mut spec: HashMap<&str, Value<'_>> = HashMap::new();
    let device_text = device.to_string_lossy().into_owned();
    spec.insert("path", Value::from(device_text.as_str()));
    let resolved: Vec<OwnedObjectPath> = manager
        .call("ResolveDevice", &(spec, no_options()))
        .map_err(|error| format!("ResolveDevice: {error}"))?;
    if let Some(path) = resolved.into_iter().next() {
        return Ok(path);
    }
    // Older UDisks2 without ResolveDevice results: derive the object name.
    let name = device
        .file_name()
        .ok_or_else(|| "device has no name".to_owned())?
        .to_string_lossy()
        .replace('-', "_2d");
    OwnedObjectPath::try_from(format!("/org/freedesktop/UDisks2/block_devices/{name}"))
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallbacks_prefer_udisksctl_then_gio_then_umount() {
        let target = UnmountTarget {
            mount_point: "/media/u/USB".into(),
            device: Some("/dev/sdb1".into()),
            fs_type: "vfat".into(),
        };
        let commands = fallback_commands(&target);
        assert_eq!(
            commands[0],
            [
                "udisksctl",
                "unmount",
                "--no-user-interaction",
                "-b",
                "/dev/sdb1"
            ]
        );
        assert_eq!(commands[1], ["gio", "mount", "-u", "/media/u/USB"]);
        assert_eq!(commands.last().unwrap(), &["umount", "/media/u/USB"]);
    }

    #[test]
    fn fuse_mounts_try_fusermount() {
        let target = UnmountTarget {
            mount_point: "/home/u/remote".into(),
            device: None,
            fs_type: "fuse.sshfs".into(),
        };
        let commands = fallback_commands(&target);
        assert_eq!(commands[0][0], "gio");
        assert!(commands.iter().any(|command| command[0] == "fusermount3"));
    }
}
