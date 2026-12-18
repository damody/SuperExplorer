//! Linux adaptation of the shared navigation tree: XDG user folders replace the
//! Windows known folders, "This PC" lists the visible mounts, and Windows-only
//! roots (Gallery, `OneDrive`, Libraries, Network, WSL, drive letters) are hidden.

use std::{
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

use explorer_i18n::Catalog;
use explorer_linux_system::{
    mounts::{MountInfo, classify, labels_by_device, parse_mountinfo, visible_mount_infos},
    xdg_dirs::{UserDirKind, UserDirs},
};
use explorer_model::{DriveKind, LocationDescriptor};

use super::{NavigationIcon, NavigationItem, NavigationItemAvailability, NavigationItemKind};

/// Rows of the shared tree that have no Linux counterpart.
const WINDOWS_ONLY_IDS: [&str; 5] = ["gallery", "onedrive", "libraries", "network", "linux"];
const WINDOWS_ONLY_ID_PREFIXES: [&str; 3] = ["drive-", "network-host-", "linux-distro-"];

const PLACES_TTL: Duration = Duration::from_secs(2);

/// One mount row for the navigation pane.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct MountRow {
    pub label: Option<String>,
    pub path: PathBuf,
    pub kind: DriveKind,
    pub can_unmount: bool,
}

#[derive(Clone, Debug)]
struct LinuxPlaces {
    updated_at: Instant,
    user_dirs: Vec<(UserDirKind, PathBuf)>,
    mounts: Vec<MountRow>,
}

fn probe_places() -> LinuxPlaces {
    let dirs = UserDirs::load();
    let user_dirs = dirs.existing(&UserDirKind::ALL);
    let mounts = std::fs::read_to_string("/proc/self/mountinfo")
        .map(|text| mount_rows(parse_mountinfo(&text), &dirs.home))
        .unwrap_or_default();
    LinuxPlaces {
        updated_at: Instant::now(),
        user_dirs,
        mounts,
    }
}

/// Capacity is not needed here, so no `statvfs` (a dead network mount cannot stall rendering).
pub(crate) fn mount_rows(infos: Vec<MountInfo>, home: &Path) -> Vec<MountRow> {
    let labels = labels_by_device(Path::new("/dev/disk/by-label"));
    classify(
        visible_mount_infos(infos, home),
        Path::new("/sys"),
        &labels,
        |_, _| None,
    )
    .into_iter()
    .map(|mount| MountRow {
        label: mount.display_label(),
        path: mount.info.mount_point,
        kind: mount.drive.kind,
        can_unmount: mount.can_unmount,
    })
    .collect()
}

/// Cached XDG folders and mounts; refreshed at most every [`PLACES_TTL`].
fn cached_places() -> LinuxPlaces {
    static CACHE: OnceLock<Mutex<Option<LinuxPlaces>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(None));
    let mut guard = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    match guard.as_ref() {
        Some(places) if places.updated_at.elapsed() < PLACES_TTL => places.clone(),
        _ => {
            let fresh = probe_places();
            *guard = Some(fresh.clone());
            fresh
        }
    }
}

fn user_dir_for_row(id: &str) -> Option<UserDirKind> {
    Some(match id {
        "desktop" => UserDirKind::Desktop,
        "downloads" => UserDirKind::Download,
        "documents" => UserDirKind::Documents,
        "pictures" => UserDirKind::Pictures,
        "music" => UserDirKind::Music,
        "videos" => UserDirKind::Videos,
        _ => return None,
    })
}

fn mount_icon(kind: DriveKind) -> NavigationIcon {
    match kind {
        DriveKind::Network => NavigationIcon::Network,
        _ => NavigationIcon::Drive,
    }
}

pub(super) fn adapt_navigation_items(
    catalog: Catalog,
    items: Vec<NavigationItem>,
) -> Vec<NavigationItem> {
    adapt_with_places(catalog, items, &cached_places())
}

fn adapt_with_places(
    catalog: Catalog,
    items: Vec<NavigationItem>,
    places: &LinuxPlaces,
) -> Vec<NavigationItem> {
    let mut adapted = Vec::with_capacity(items.len() + places.mounts.len());
    for mut item in items {
        if WINDOWS_ONLY_IDS.contains(&item.id.as_str())
            || WINDOWS_ONLY_ID_PREFIXES
                .iter()
                .any(|prefix| item.id.starts_with(prefix))
        {
            continue;
        }
        if let Some(kind) = user_dir_for_row(&item.id) {
            // Disabled or missing XDG folders are left out, like Nautilus.
            let Some((_, path)) = places
                .user_dirs
                .iter()
                .find(|(candidate, _)| *candidate == kind)
            else {
                continue;
            };
            let location = LocationDescriptor::file_system(path);
            item.icon_location = Some(location.clone());
            item.location = Some(location);
            adapted.push(item);
            continue;
        }
        if item.id == "quick-access" {
            // Windows marks an empty Quick access unavailable (its pins come from the Shell); on
            // Linux it is the app's own list and stays reachable, empty or not.
            item.availability = NavigationItemAvailability::Available;
        }
        let is_this_pc = item.id == "this-pc";
        adapted.push(item);
        if is_this_pc {
            for mount in &places.mounts {
                let label = mount
                    .label
                    .clone()
                    .unwrap_or_else(|| catalog.t("nav-file-system"));
                let location = LocationDescriptor::file_system(&mount.path);
                adapted.push(NavigationItem {
                    id: if mount.can_unmount {
                        format!(
                            "{}{}",
                            super::EJECTABLE_MOUNT_ID_PREFIX,
                            mount.path.display()
                        )
                    } else {
                        format!("mount-{}", mount.path.display())
                    },
                    label,
                    kind: NavigationItemKind::Location,
                    icon: Some(mount_icon(mount.kind)),
                    icon_location: None,
                    location: Some(location),
                    depth: 1,
                    pinned: false,
                    expanded: false,
                    availability: NavigationItemAvailability::Available,
                });
            }
        }
    }
    adapted
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linux_tree_drops_windows_roots_and_lists_mounts() {
        let catalog = Catalog::new(explorer_i18n::AppLocale::En);
        let places = LinuxPlaces {
            updated_at: Instant::now(),
            user_dirs: vec![(UserDirKind::Download, PathBuf::from("/home/u/下載"))],
            mounts: vec![
                MountRow {
                    label: None,
                    path: "/".into(),
                    kind: DriveKind::Fixed,
                    can_unmount: false,
                },
                MountRow {
                    label: Some("USB".into()),
                    path: "/media/u/USB".into(),
                    kind: DriveKind::Removable,
                    can_unmount: true,
                },
            ],
        };
        let shared = super::super::shared_navigation_items(catalog, Vec::new());
        let items = adapt_with_places(catalog, shared, &places);
        let ids: Vec<_> = items.iter().map(|item| item.id.as_str()).collect();
        for hidden in [
            "gallery",
            "onedrive",
            "libraries",
            "network",
            "desktop",
            "music",
        ] {
            assert!(!ids.contains(&hidden), "{hidden} should be hidden: {ids:?}");
        }
        let downloads = items.iter().find(|item| item.id == "downloads").unwrap();
        assert_eq!(
            downloads.location,
            Some(LocationDescriptor::file_system("/home/u/下載"))
        );
        let this_pc = ids.iter().position(|id| *id == "this-pc").unwrap();
        assert_eq!(items[this_pc + 1].label, "File System");
        assert_eq!(items[this_pc + 2].label, "USB");
        assert_eq!(items[this_pc + 2].depth, 1);
        assert!(!super::super::is_ejectable_mount(&items[this_pc + 1]));
        assert!(super::super::is_ejectable_mount(&items[this_pc + 2]));
        assert!(ids.contains(&"recycle-bin"));
        assert!(ids.contains(&"home"));
        let quick_access = items.iter().find(|item| item.id == "quick-access").unwrap();
        assert_eq!(
            quick_access.availability,
            NavigationItemAvailability::Available,
            "no pins yet must not show the unavailable icon"
        );
    }
}
