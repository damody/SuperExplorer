//! State for the GPUI-drawn context menu used for local files on Linux, where there is no Shell
//! `IContextMenu`. The popup is rendered by `chrome::linux_menu`.

use std::{path::PathBuf, sync::Arc};

use super::AppViewState;

/// One "Open with" application.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct OpenWithChoice {
    pub(crate) desktop_id: String,
    pub(crate) name: String,
    pub(crate) is_default: bool,
}

/// Captured when the menu opens so later selection changes cannot redirect a command.
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent menu-row switches, mirroring RemoteContextMenuState"
)]
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LinuxContextMenuState {
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) background: bool,
    pub(crate) paste_available: bool,
    pub(crate) open_file_location: bool,
    pub(crate) item_row_index: Option<usize>,
    pub(crate) item_is_container: bool,
    /// Selected local paths (empty for the background menu). Shared: the menu state is cloned
    /// for every frame it is drawn, and a selection can hold thousands of paths.
    pub(crate) paths: Arc<[PathBuf]>,
    /// Folder "Open in Terminal" uses: the folder item itself or the current folder.
    pub(crate) terminal_directory: Option<PathBuf>,
    /// "Open with" applications, looked up when the flyout is first expanded: typing every
    /// selected file is too slow to do before the menu appears.
    pub(crate) open_with: Vec<OpenWithChoice>,
    pub(crate) open_with_loaded: bool,
    pub(crate) open_with_expanded: bool,
    pub(crate) set_default: bool,
    pub(crate) extractable: bool,
    /// The lock-owner column reports a process holding one of the items (same rule as Windows).
    pub(crate) close_lock_owners: bool,
    /// Set for navigation-pane menus: commands act on this folder, not the file selection.
    pub(crate) navigation_location: Option<explorer_model::LocationDescriptor>,
    /// The target lives in the trash view: restore / permanently delete / empty instead of the
    /// file commands.
    pub(crate) trash: bool,
}

impl LinuxContextMenuState {
    /// Every selected item is an archive `ExtractSelectedHere` understands.
    pub(crate) fn archives_only(paths: &[PathBuf]) -> bool {
        !paths.is_empty()
            && paths.iter().all(|path| {
                let name = path
                    .file_name()
                    .map(|name| name.to_string_lossy().to_ascii_lowercase())
                    .unwrap_or_default();
                [
                    ".zip", ".jar", ".tar", ".tar.gz", ".tgz", ".tar.bz2", ".tbz2", ".tar.xz",
                    ".txz", ".tar.zst", ".tzst", ".7z", ".rar",
                ]
                .iter()
                .any(|suffix| name.ends_with(suffix))
            })
    }
}

/// The trash view (`shell:RecycleBinFolder`), whose rows are the stored `…/Trash/files` items.
pub(crate) fn is_recycle_bin_location(location: &explorer_model::LocationDescriptor) -> bool {
    matches!(location, explorer_model::LocationDescriptor::ParsingName(value)
        if value.eq_ignore_ascii_case("shell:RecycleBinFolder"))
}

#[cfg(target_os = "linux")]
fn open_with_choices(paths: &[PathBuf]) -> Vec<OpenWithChoice> {
    explorer_freedesktop::shell::open_with_candidates(paths)
        .into_iter()
        .map(|app| OpenWithChoice {
            desktop_id: app.desktop_id,
            name: app.name,
            is_default: app.is_default,
        })
        .collect()
}

#[cfg(not(target_os = "linux"))]
fn open_with_choices(_paths: &[PathBuf]) -> Vec<OpenWithChoice> {
    Vec::new()
}

impl AppViewState {
    pub(crate) const fn linux_context_menu(&self) -> Option<&LinuxContextMenuState> {
        self.linux_context_menu.as_ref()
    }

    /// Linux mode: no Shell context menu, property sheet, or preview handlers.
    pub(crate) const fn in_window_local_context_menus(&self) -> bool {
        self.in_window_local_context_menus
    }

    /// Draws local file context menus in-window (Linux has no Shell `IContextMenu`).
    pub(crate) const fn set_in_window_local_context_menus(&mut self, enabled: bool) {
        self.in_window_local_context_menus = enabled;
    }

    /// Opens the GPUI menu for a local file system target. Returns `false` (leaving the Shell
    /// path untouched) for non-filesystem targets or on platforms with a Shell context menu.
    pub(super) fn open_linux_context_menu(
        &mut self,
        target: &explorer_model::ShellContextMenuTarget,
        client_x: f32,
        client_y: f32,
        item_row_index: Option<usize>,
    ) -> bool {
        if !self.in_window_local_context_menus {
            return false;
        }
        let (parent, items) = match target {
            explorer_model::ShellContextMenuTarget::Items { parent, items } => {
                (parent, items.as_slice())
            }
            explorer_model::ShellContextMenuTarget::Background { parent } => (parent, &[][..]),
        };
        let trash = is_recycle_bin_location(parent);
        let parent_path = match parent.path() {
            Some(path) => Some(path.to_path_buf()),
            None if trash => None,
            None => return false,
        };
        let paths = items
            .iter()
            .filter_map(|item| item.location.path().map(std::path::Path::to_path_buf))
            .collect::<Vec<_>>();
        if paths.len() != items.len() {
            return false;
        }
        let background = items.is_empty();
        let close_lock_owners = items
            .iter()
            .any(|item| self.context_lock_owner_items.contains(&item.id));
        let item_is_container = paths.len() == 1 && paths[0].is_dir();
        let terminal_directory = if trash {
            None
        } else if item_is_container && !background {
            Some(paths[0].clone())
        } else {
            parent_path
        };
        self.linux_context_menu = Some(LinuxContextMenuState {
            x: client_x.max(0.0),
            y: client_y.max(0.0),
            background,
            paste_available: self.paste_available(),
            open_file_location: !background && self.can_open_focused_file_location(),
            item_row_index,
            item_is_container,
            extractable: LinuxContextMenuState::archives_only(&paths),
            close_lock_owners,
            paths: paths.into(),
            terminal_directory,
            open_with: Vec::new(),
            // Nothing to look up for these targets.
            open_with_loaded: background || item_is_container || trash,
            open_with_expanded: false,
            set_default: false,
            navigation_location: None,
            trash,
        });
        true
    }

    /// Navigation-pane folder menu: open in a new tab and open in Terminal.
    pub(super) fn open_linux_navigation_context_menu(
        &mut self,
        location: explorer_model::LocationDescriptor,
        path: PathBuf,
        client_x: f32,
        client_y: f32,
    ) {
        self.linux_context_menu = Some(LinuxContextMenuState {
            x: client_x.max(0.0),
            y: client_y.max(0.0),
            background: false,
            paste_available: false,
            open_file_location: false,
            item_row_index: None,
            item_is_container: true,
            paths: Arc::from(Vec::new()),
            terminal_directory: Some(path),
            open_with: Vec::new(),
            open_with_loaded: true,
            open_with_expanded: false,
            set_default: false,
            extractable: false,
            close_lock_owners: false,
            navigation_location: Some(location),
            trash: false,
        });
    }

    pub(crate) fn toggle_linux_open_with(&mut self) -> bool {
        let Some(menu) = self.linux_context_menu.as_mut() else {
            return false;
        };
        menu.open_with_expanded = !menu.open_with_expanded;
        if menu.open_with_expanded && !menu.open_with_loaded {
            menu.open_with = open_with_choices(&menu.paths);
            menu.open_with_loaded = true;
        }
        true
    }

    pub(crate) fn toggle_linux_open_with_set_default(&mut self) -> bool {
        let Some(menu) = self.linux_context_menu.as_mut() else {
            return false;
        };
        menu.set_default = !menu.set_default;
        true
    }

    /// Selected local files for "Open with": the captured menu target, else the live selection.
    pub(crate) fn linux_open_with_paths(&self) -> Vec<PathBuf> {
        if let Some(menu) = &self.linux_context_menu
            && !menu.paths.is_empty()
        {
            return menu.paths.to_vec();
        }
        self.selected_items()
            .iter()
            .filter_map(|item| item.location.path().map(std::path::Path::to_path_buf))
            .collect()
    }

    pub(crate) fn begin_extract_here_request(
        &mut self,
        owner_window: u64,
    ) -> Option<explorer_model::ExplorerCommand> {
        self.begin_context_verb_request(owner_window, "superexplorer.extract")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn background_menu_opens_in_window_only_when_enabled() {
        let location = explorer_model::LocationDescriptor::file_system(std::env::temp_dir());
        let mut state =
            AppViewState::with_initial_location(explorer_model::HistoryEntry::new(location, "tmp"));
        let shell = state.begin_context_menu_request(None, 7, 1, 2, 30.0, 40.0, true, false);
        assert!(
            matches!(
                shell,
                Some(explorer_model::ExplorerCommand::ShowContextMenu { .. })
            ),
            "disabled: the platform Shell menu is requested"
        );
        let mut state = AppViewState::with_initial_location(explorer_model::HistoryEntry::new(
            explorer_model::LocationDescriptor::file_system(std::env::temp_dir()),
            "tmp",
        ));
        state.set_in_window_local_context_menus(true);
        assert!(
            state
                .begin_context_menu_request(None, 7, 1, 2, 30.0, 40.0, true, false)
                .is_none()
        );
        let menu = state.linux_context_menu().expect("in-window menu");
        assert!(menu.background && menu.navigation_location.is_none());
        assert_eq!((menu.x, menu.y), (30.0, 40.0));
        assert_eq!(
            menu.terminal_directory.as_deref(),
            Some(std::env::temp_dir().as_path())
        );
        assert!(state.app_context_menu_open());
        assert!(state.toggle_linux_open_with());
        assert!(state.linux_context_menu().unwrap().open_with_expanded);
        state.close_remote_context_menu();
        assert!(!state.app_context_menu_open());
    }

    #[test]
    fn navigation_menu_targets_the_pane_folder() {
        let mut state = AppViewState::with_initial_location(explorer_model::HistoryEntry::new(
            explorer_model::LocationDescriptor::file_system(std::env::temp_dir()),
            "tmp",
        ));
        state.set_in_window_local_context_menus(true);
        let folder = explorer_model::LocationDescriptor::file_system("/usr");
        assert!(
            state
                .begin_navigation_context_menu_request(
                    Some(folder.clone()),
                    1,
                    0,
                    0,
                    5.0,
                    6.0,
                    false
                )
                .is_none()
        );
        let menu = state.linux_context_menu().expect("navigation menu");
        assert_eq!(menu.navigation_location.as_ref(), Some(&folder));
        assert_eq!(
            menu.terminal_directory.as_deref(),
            Some(std::path::Path::new("/usr"))
        );
    }

    #[test]
    fn file_menu_opens_without_typing_the_selection_and_loads_open_with_on_expand() {
        let folder = std::env::temp_dir();
        let mut state = AppViewState::with_initial_location(explorer_model::HistoryEntry::new(
            explorer_model::LocationDescriptor::file_system(&folder),
            "tmp",
        ));
        state.set_in_window_local_context_menus(true);
        let items = (0..3)
            .map(|index| {
                let name = format!("superexplorer-missing-{index}.txt");
                explorer_model::ItemDescriptor {
                    id: explorer_model::ShellItemId::from_provider_bytes(name.clone().into_bytes())
                        .expect("id"),
                    location: explorer_model::LocationDescriptor::file_system(folder.join(name)),
                }
            })
            .collect::<Vec<_>>();
        let target = explorer_model::ShellContextMenuTarget::Items {
            parent: explorer_model::LocationDescriptor::file_system(&folder),
            items,
        };
        assert!(state.open_linux_context_menu(&target, 1.0, 2.0, Some(0)));
        let menu = state.linux_context_menu().expect("file menu");
        assert_eq!(menu.paths.len(), 3);
        assert!(
            !menu.open_with_loaded && menu.open_with.is_empty(),
            "applications are looked up when the flyout opens, not before the menu appears"
        );
        assert!(state.toggle_linux_open_with());
        let menu = state.linux_context_menu().expect("file menu");
        assert!(menu.open_with_expanded && menu.open_with_loaded);
        // Collapsing and expanding again reuses the loaded list.
        assert!(state.toggle_linux_open_with());
        assert!(state.toggle_linux_open_with());
        assert!(state.linux_context_menu().unwrap().open_with_loaded);
    }

    fn trash_location() -> explorer_model::LocationDescriptor {
        explorer_model::LocationDescriptor::ParsingName("shell:RecycleBinFolder".to_owned())
    }

    /// Linux mode showing the trash with one row per name, rows stored under a fake trash.
    fn trash_state(names: &[&str]) -> AppViewState {
        let mut state = AppViewState::with_initial_location(explorer_model::HistoryEntry::new(
            trash_location(),
            "Recycle Bin",
        ));
        state.set_in_window_local_context_menus(true);
        let command = state.begin_active_location_load().expect("load command");
        let context = command.context().expect("context").clone();
        let _ = state.apply_service_event(explorer_model::ExplorerEvent::LocationResolved {
            context: context.clone(),
            metadata: explorer_model::LocationMetadata {
                descriptor: trash_location(),
                display_title: "Recycle Bin".to_owned(),
                can_go_up: false,
                can_write: false,
            },
        });
        let entries = names
            .iter()
            .map(|name| explorer_model::FileEntry {
                id: explorer_model::ShellItemId::from_provider_bytes(name.as_bytes().to_vec())
                    .expect("id"),
                display_name: (*name).to_owned(),
                location: explorer_model::LocationDescriptor::file_system(format!(
                    "/home/u/.local/share/Trash/files/{name}"
                )),
                is_container: false,
                metadata: explorer_model::FileEntryMetadata {
                    namespace_capabilities: explorer_model::NamespaceCapabilities::from_public_bits(
                        explorer_model::NamespaceCapabilities::RESTORE
                            | explorer_model::NamespaceCapabilities::DELETE
                            | explorer_model::NamespaceCapabilities::COPY
                            | explorer_model::NamespaceCapabilities::CONTEXT_MENU,
                    ),
                    ..Default::default()
                },
            })
            .collect();
        let _ = state.apply_service_event(explorer_model::ExplorerEvent::DirectoryBatch {
            context: context.clone(),
            entries,
        });
        let _ =
            state.apply_service_event(explorer_model::ExplorerEvent::DirectoryFinished { context });
        state
    }

    #[test]
    fn trash_rows_and_background_open_the_trash_menu() {
        let mut state = trash_state(&["a.txt", "b.txt"]);
        assert!(state.select_row(0));
        let id = explorer_model::ShellItemId::from_provider_bytes(b"a.txt".to_vec()).unwrap();
        assert!(
            state
                .begin_context_menu_request(Some(id), 7, 1, 2, 30.0, 40.0, true, false)
                .is_none(),
            "drawn in-window, never the unsupported Shell popup"
        );
        let menu = state.linux_context_menu().expect("trash item menu");
        assert!(menu.trash && !menu.background);
        assert_eq!(
            *menu.paths,
            [PathBuf::from("/home/u/.local/share/Trash/files/a.txt")]
        );
        assert!(menu.terminal_directory.is_none() && menu.open_with.is_empty());
        let Some(explorer_model::ExplorerCommand::ShowContextMenu { request, .. }) =
            state.begin_restore_request(9)
        else {
            panic!("restore crosses the service boundary as the undelete verb");
        };
        assert_eq!(request.requested_verb.as_deref(), Some("undelete"));

        state.close_remote_context_menu();
        assert!(
            state
                .begin_context_menu_request(None, 7, 1, 2, 30.0, 40.0, true, false)
                .is_none()
        );
        let menu = state.linux_context_menu().expect("trash background menu");
        assert!(menu.trash && menu.background);
    }

    #[test]
    fn empty_trash_asks_first_and_confirm_sends_the_empty_verb() {
        let mut state = trash_state(&["a.txt", "b.txt", "c.txt"]);
        assert!(state.begin_empty_recycle_bin_confirmation());
        assert_eq!(state.permanent_delete_confirmation_count(), Some(3));
        assert!(state.permanent_delete_confirmation_empties_recycle_bin());
        assert!(
            state.confirm_permanent_delete().is_none(),
            "emptying never turns into a per-item delete"
        );
        assert!(state.cancel_permanent_delete_confirmation());
        assert!(state.confirm_empty_recycle_bin(5).is_none(), "cancel sends nothing");

        assert!(state.begin_empty_recycle_bin_confirmation());
        let Some(explorer_model::ExplorerCommand::ShowContextMenu { request, .. }) =
            state.confirm_empty_recycle_bin(5)
        else {
            panic!("confirmed empty sends the service verb");
        };
        assert_eq!(request.requested_verb.as_deref(), Some("empty"));
        assert!(matches!(
            request.target,
            explorer_model::ShellContextMenuTarget::Background { ref parent }
                if *parent == trash_location()
        ));
        assert_eq!(state.permanent_delete_confirmation_count(), None);

        let mut empty = trash_state(&[]);
        assert!(
            !empty.begin_empty_recycle_bin_confirmation(),
            "nothing to confirm in an empty trash"
        );
    }

    #[test]
    fn archive_detection_requires_every_item() {
        let zip = PathBuf::from("/tmp/a.ZIP");
        let tar = PathBuf::from("/tmp/b.tar.gz");
        let text = PathBuf::from("/tmp/c.txt");
        assert!(LinuxContextMenuState::archives_only(&[zip.clone(), tar]));
        assert!(!LinuxContextMenuState::archives_only(&[zip, text]));
        assert!(!LinuxContextMenuState::archives_only(&[]));
    }
}
