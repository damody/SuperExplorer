//! Linux namespace roots for Navigate: `shell:` parsing names shared with the
//! Windows navigation tree resolve to XDG places, and "This PC" lists the XDG
//! user folders plus the visible mounts (`/proc/self/mountinfo` + `statvfs`).
//! A "This PC" tab refreshes itself when the mount table changes.

use std::{
    collections::HashMap,
    os::fd::AsRawFd as _,
    sync::{Mutex, OnceLock, PoisonError},
};

use crossbeam_channel::Sender;
use explorer_common::ExplorerError;
use explorer_linux_system::{
    mounts::list_visible_mounts,
    namespace::{LinuxPlace, THIS_PC_PARSING_NAME, resolve_parsing_name, this_pc_entries},
    xdg_dirs::{UserDirKind, UserDirs},
};
use explorer_model::{
    DirectoryDelta, ExplorerEvent, Generation, LocationDescriptor, LocationMetadata,
    RequestContext, TabId,
};

use crate::{
    errors::{cancelled, input_error, unsupported},
    service::ServiceContext,
};

/// Folders shown above the drives in "This PC", Explorer order.
pub const THIS_PC_FOLDERS: [UserDirKind; 6] = [
    UserDirKind::Desktop,
    UserDirKind::Download,
    UserDirKind::Documents,
    UserDirKind::Pictures,
    UserDirKind::Music,
    UserDirKind::Videos,
];

/// Localized catalog following `LANG`/`LC_ALL`, used for namespace titles.
pub(crate) fn catalog() -> explorer_i18n::Catalog {
    let tag = ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .filter_map(|name| std::env::var(name).ok())
        .find(|value| !value.is_empty() && value != "C" && value != "POSIX")
        .unwrap_or_else(|| "en-US".to_owned());
    let tag = tag
        .split(['.', '@'])
        .next()
        .unwrap_or("en")
        .replace('_', "-");
    explorer_i18n::Catalog::new(explorer_i18n::AppLocale::negotiate(&tag))
}

/// Handles Navigate for non-path descriptors. Returns `None` for filesystem
/// paths so the caller lists them normally.
pub(crate) fn navigate_namespace(
    service: &ServiceContext,
    context: &RequestContext,
    location: &LocationDescriptor,
) -> Option<Result<(), ExplorerError>> {
    const OPERATION: &str = "navigate";
    let LocationDescriptor::ParsingName(name) = location else {
        return match location {
            LocationDescriptor::KnownFolder(_) => {
                Some(Err(unsupported(OPERATION, "Windows known folder")))
            }
            _ => None,
        };
    };
    let dirs = UserDirs::load();
    match resolve_parsing_name(name, &dirs) {
        Some(LinuxPlace::Directory(path)) => Some(crate::fs_enum::navigate(
            service,
            context,
            &LocationDescriptor::file_system(path),
        )),
        Some(LinuxPlace::ThisPc) => Some(navigate_this_pc(service, context, location, &dirs)),
        Some(LinuxPlace::Trash) => Some(Err(unsupported(OPERATION, "L1 (trash namespace)"))),
        Some(LinuxPlace::Unsupported) => Some(Err(input_error(
            OPERATION,
            "這個位置在 Linux 上不提供。",
            "namespace location is Windows-only or its XDG directory is disabled",
        ))),
        None => None,
    }
}

fn navigate_this_pc(
    service: &ServiceContext,
    context: &RequestContext,
    location: &LocationDescriptor,
    dirs: &UserDirs,
) -> Result<(), ExplorerError> {
    const OPERATION: &str = "navigate";
    service.watches.unwatch(context.tab_id);
    let catalog = catalog();
    service.publish(ExplorerEvent::LocationResolved {
        context: context.clone(),
        metadata: LocationMetadata {
            descriptor: location.clone(),
            display_title: catalog.t("nav-this-pc"),
            can_go_up: false,
            can_write: false,
        },
    });
    let mounts = list_visible_mounts(&dirs.home).map_err(|error| {
        crate::errors::io_error(
            OPERATION,
            std::path::Path::new("/proc/self/mountinfo"),
            &error,
        )
    })?;
    if context.cancellation.is_cancelled() {
        return Err(cancelled(OPERATION));
    }
    let entries = this_pc_entries(
        dirs,
        &mounts,
        &THIS_PC_FOLDERS,
        &catalog.t("nav-file-system"),
    );
    service.publish(ExplorerEvent::DirectoryBatch {
        context: context.clone(),
        entries,
    });
    service.publish(ExplorerEvent::DirectoryFinished {
        context: context.clone(),
    });
    watch_mount_table(service.event_sender(), context.tab_id, context.generation);
    Ok(())
}

/// True when `location` is the shared "This PC" parsing name.
pub(crate) fn is_this_pc(location: &LocationDescriptor) -> bool {
    matches!(location, LocationDescriptor::ParsingName(name) if name.eq_ignore_ascii_case(THIS_PC_PARSING_NAME))
}

struct MountWatch {
    events: Sender<ExplorerEvent>,
    tabs: HashMap<TabId, Generation>,
}

fn mount_watch() -> &'static Mutex<Option<MountWatch>> {
    static WATCH: OnceLock<Mutex<Option<MountWatch>>> = OnceLock::new();
    WATCH.get_or_init(|| Mutex::new(None))
}

/// Registers a "This PC" tab for mount-table refreshes.
fn watch_mount_table(events: Sender<ExplorerEvent>, tab_id: TabId, generation: Generation) {
    let mut guard = mount_watch().lock().unwrap_or_else(PoisonError::into_inner);
    let start = guard.is_none();
    let watch = guard.get_or_insert_with(|| MountWatch {
        events: events.clone(),
        tabs: HashMap::new(),
    });
    watch.events = events;
    watch.tabs.insert(tab_id, generation);
    drop(guard);
    if start {
        let spawned = std::thread::Builder::new()
            .name("shell-linux-mounts".to_owned())
            .spawn(poll_mount_table);
        if let Err(error) = spawned {
            tracing::warn!(%error, "mount table watcher could not start");
        }
    }
}

/// Stops mount refreshes for a tab that navigated elsewhere.
pub(crate) fn forget_tab(tab_id: TabId) {
    if let Some(watch) = mount_watch()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_mut()
    {
        watch.tabs.remove(&tab_id);
    }
}

/// The kernel flags `/proc/self/mountinfo` with POLLPRI when the table changes.
#[allow(
    unsafe_code,
    reason = "poll(2) is the documented mountinfo change notification"
)]
fn poll_mount_table() {
    let Ok(file) = std::fs::File::open("/proc/self/mountinfo") else {
        return;
    };
    let mut descriptor = libc::pollfd {
        fd: file.as_raw_fd(),
        events: libc::POLLPRI,
        revents: 0,
    };
    loop {
        descriptor.revents = 0;
        // SAFETY: one live pollfd for the duration of the call.
        let ready = unsafe { libc::poll(&raw mut descriptor, 1, 2_000) };
        if ready < 0 {
            return;
        }
        if ready == 0 || descriptor.revents & libc::POLLPRI == 0 {
            continue;
        }
        // Reading the table from the start re-arms the notification.
        let mut reader = &file;
        let _ = std::io::Seek::seek(&mut reader, std::io::SeekFrom::Start(0));
        let _ = std::io::Read::read_to_end(&mut reader, &mut Vec::new());
        let guard = mount_watch().lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(watch) = guard.as_ref() {
            for (tab_id, generation) in &watch.tabs {
                let _ = watch.events.send(ExplorerEvent::DirectoryChanged {
                    tab_id: *tab_id,
                    generation: *generation,
                    changes: vec![DirectoryDelta::Overflow],
                });
            }
        }
    }
}
