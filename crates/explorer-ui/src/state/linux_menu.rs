//! State for the GPUI-drawn context menu used for local files on Linux, where there is no Shell
//! `IContextMenu`. The popup is rendered by `chrome::linux_menu`.

use std::path::PathBuf;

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
    /// Selected local paths (empty for the background menu).
    pub(crate) paths: Vec<PathBuf>,
    /// Folder "Open in Terminal" uses: the folder item itself or the current folder.
    pub(crate) terminal_directory: Option<PathBuf>,
    pub(crate) open_with: Vec<OpenWithChoice>,
    pub(crate) open_with_expanded: bool,
    pub(crate) set_default: bool,
    pub(crate) extractable: bool,
    /// Set for navigation-pane menus: commands act on this folder, not the file selection.
    pub(crate) navigation_location: Option<explorer_model::LocationDescriptor>,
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
        let Some(parent_path) = parent.path() else {
            return false;
        };
        let paths = items
            .iter()
            .filter_map(|item| item.location.path().map(std::path::Path::to_path_buf))
            .collect::<Vec<_>>();
        if paths.len() != items.len() {
            return false;
        }
        let background = items.is_empty();
        let item_is_container = paths.len() == 1 && paths[0].is_dir();
        let terminal_directory = if background {
            Some(parent_path.to_path_buf())
        } else if item_is_container {
            Some(paths[0].clone())
        } else {
            Some(parent_path.to_path_buf())
        };
        let open_with = if background || item_is_container {
            Vec::new()
        } else {
            open_with_choices(&paths)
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
            paths,
            terminal_directory,
            open_with,
            open_with_expanded: false,
            set_default: false,
            navigation_location: None,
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
            paths: Vec::new(),
            terminal_directory: Some(path),
            open_with: Vec::new(),
            open_with_expanded: false,
            set_default: false,
            extractable: false,
            navigation_location: Some(location),
        });
    }

    pub(crate) fn toggle_linux_open_with(&mut self) -> bool {
        let Some(menu) = self.linux_context_menu.as_mut() else {
            return false;
        };
        menu.open_with_expanded = !menu.open_with_expanded;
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
            return menu.paths.clone();
        }
        self.selected_items()
            .iter()
            .filter_map(|item| item.location.path().map(std::path::Path::to_path_buf))
            .collect()
    }

    /// Single local item selected: open the Unix permission dialog shared with SFTP/ADB.
    pub(crate) fn open_local_unix_properties(&mut self) -> bool {
        if !self.in_window_local_context_menus {
            return false;
        }
        let tab = self.tabs.active_tab();
        let Some(snapshot) = tab.visible_snapshot() else {
            return false;
        };
        let mut selected = snapshot
            .entries()
            .iter()
            .filter(|entry| tab.selection.contains(&entry.id));
        let (Some(entry), None) = (selected.next(), selected.next()) else {
            return false;
        };
        if entry.location.path().is_none() {
            return false;
        }
        let Some(mode) = entry.metadata.unix_mode else {
            return false;
        };
        self.remote_properties = Some(super::RemotePropertiesState {
            entry: entry.clone(),
            original_mode: mode & 0o7777,
            mode: mode & 0o7777,
        });
        true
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
    fn archive_detection_requires_every_item() {
        let zip = PathBuf::from("/tmp/a.ZIP");
        let tar = PathBuf::from("/tmp/b.tar.gz");
        let text = PathBuf::from("/tmp/c.txt");
        assert!(LinuxContextMenuState::archives_only(&[zip.clone(), tar]));
        assert!(!LinuxContextMenuState::archives_only(&[zip, text]));
        assert!(!LinuxContextMenuState::archives_only(&[]));
    }
}
