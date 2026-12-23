//! GPUI context menu for local files on Linux. It reuses the in-window remote menu's rows,
//! metrics and palette so it matches the app's other popup menus; "Open with" expands into a
//! flyout to the right of the menu.

use super::{
    ActionCallback, RemoteMenuCommand, RemoteMenuPlacement, context_menu_visual_tokens,
    remote_context_menu_position_with_size, remote_menu_text_command,
};
use crate::{UiTokens, actions::ExplorerAction, icons::ExplorerIcon, state::LinuxContextMenuState};
use explorer_i18n::Catalog;
use gpui::{IntoElement, MouseButton, Role, deferred, div, prelude::*, px};

fn command(label: String, action: ExplorerAction, icon: Option<ExplorerIcon>) -> RemoteMenuCommand {
    RemoteMenuCommand {
        label,
        action,
        icon,
        placement: RemoteMenuPlacement::Text,
        danger: false,
    }
}

/// Menu rows grouped into sections separated by dividers.
pub(super) fn linux_menu_sections(
    catalog: Catalog,
    menu: &LinuxContextMenuState,
) -> Vec<Vec<RemoteMenuCommand>> {
    if let Some(location) = &menu.navigation_location {
        return vec![vec![
            command(
                catalog.t("menu-open-in-new-tab"),
                ExplorerAction::OpenNavigationInNewTab {
                    location: location.clone(),
                },
                None,
            ),
            command(
                catalog.t("menu-open-in-terminal"),
                ExplorerAction::OpenTerminalHere,
                None,
            ),
        ]];
    }
    if menu.trash {
        return trash_menu_sections(catalog, menu.background);
    }
    if menu.background {
        let mut first = vec![command(
            catalog.t("menu-new-folder"),
            ExplorerAction::CreateFolder,
            Some(ExplorerIcon::New),
        )];
        if menu.paste_available {
            first.push(command(
                catalog.t("menu-paste"),
                ExplorerAction::Paste,
                Some(ExplorerIcon::Paste),
            ));
        }
        return vec![
            first,
            vec![command(
                catalog.t("menu-open-in-terminal"),
                ExplorerAction::OpenTerminalHere,
                None,
            )],
            vec![command(
                catalog.t("menu-properties"),
                ExplorerAction::ShowPropertiesSelected,
                Some(ExplorerIcon::Details),
            )],
        ];
    }
    let mut open = vec![command(
        catalog.t("menu-open"),
        ExplorerAction::OpenFocused,
        None,
    )];
    if menu.item_is_container
        && let Some(row_index) = menu.item_row_index
    {
        open.push(command(
            catalog.t("menu-open-in-new-tab"),
            ExplorerAction::OpenItem {
                row_index,
                new_tab: true,
            },
            None,
        ));
    }
    if !menu.item_is_container {
        open.push(command(
            format!("{}  ›", catalog.t("menu-open-with")),
            ExplorerAction::ToggleLinuxOpenWithMenu,
            None,
        ));
    }
    if menu.open_file_location {
        open.push(command(
            catalog.t("menu-open-file-location"),
            ExplorerAction::OpenFileLocation,
            None,
        ));
    }
    open.push(command(
        catalog.t("menu-open-in-terminal"),
        ExplorerAction::OpenTerminalHere,
        None,
    ));
    let mut edit = vec![
        command(
            catalog.t("menu-cut"),
            ExplorerAction::CutSelected,
            Some(ExplorerIcon::Cut),
        ),
        command(
            catalog.t("menu-copy"),
            ExplorerAction::CopySelected,
            Some(ExplorerIcon::Copy),
        ),
    ];
    if menu.paste_available && menu.item_is_container {
        edit.push(command(
            catalog.t("menu-paste"),
            ExplorerAction::Paste,
            Some(ExplorerIcon::Paste),
        ));
    }
    edit.push(command(
        catalog.t("menu-rename"),
        ExplorerAction::BeginRenameFocused,
        Some(ExplorerIcon::Rename),
    ));
    edit.push(RemoteMenuCommand {
        label: catalog.t("menu-delete"),
        action: ExplorerAction::RecycleDeleteSelected,
        icon: Some(ExplorerIcon::Delete),
        placement: RemoteMenuPlacement::Text,
        danger: true,
    });
    let mut archive = vec![command(
        catalog.t("menu-zip"),
        ExplorerAction::CompressSelectedToZip,
        None,
    )];
    if menu.extractable {
        archive.push(command(
            catalog.t("menu-extract-here"),
            ExplorerAction::ExtractSelectedHere,
            None,
        ));
    }
    let mut tail = vec![
        command(
            catalog.t("menu-copy-path"),
            ExplorerAction::CopySelectedPaths,
            Some(ExplorerIcon::Copy),
        ),
        command(
            catalog.t("menu-add-bookmark"),
            ExplorerAction::AddSelectedToBookmarks,
            Some(ExplorerIcon::Pin),
        ),
    ];
    if menu.close_lock_owners {
        tail.push(command(
            catalog.t("menu-close-lock-owners"),
            ExplorerAction::CloseSelectedLockOwners,
            None,
        ));
    }
    tail.push(command(
        catalog.t("menu-properties"),
        ExplorerAction::ShowPropertiesSelected,
        Some(ExplorerIcon::Details),
    ));
    vec![open, edit, archive, tail]
}

/// Trash rows: restore or permanently delete the items; the background empties the trash. Both
/// destructive commands go through the app's confirmation dialog.
fn trash_menu_sections(catalog: Catalog, background: bool) -> Vec<Vec<RemoteMenuCommand>> {
    if background {
        return vec![vec![RemoteMenuCommand {
            label: catalog.t("menu-empty-recycle-bin"),
            action: ExplorerAction::EmptyRecycleBin,
            icon: Some(ExplorerIcon::Delete),
            placement: RemoteMenuPlacement::Text,
            danger: true,
        }]];
    }
    vec![
        vec![
            command(
                catalog.t("menu-restore-from-trash"),
                ExplorerAction::RestoreSelected,
                None,
            ),
            RemoteMenuCommand {
                label: catalog.t("menu-permanent-delete"),
                action: ExplorerAction::RequestPermanentDelete,
                icon: Some(ExplorerIcon::Delete),
                placement: RemoteMenuPlacement::Text,
                danger: true,
            },
        ],
        vec![command(
            catalog.t("menu-copy"),
            ExplorerAction::CopySelected,
            Some(ExplorerIcon::Copy),
        )],
        vec![command(
            catalog.t("menu-properties"),
            ExplorerAction::ShowPropertiesSelected,
            Some(ExplorerIcon::Details),
        )],
    ]
}

/// Rows of the "Open with" flyout: applications (default first, marked), then the toggle that
/// makes the chosen application the default.
pub(super) fn open_with_rows(
    catalog: Catalog,
    menu: &LinuxContextMenuState,
) -> Vec<RemoteMenuCommand> {
    let mut rows = menu
        .open_with
        .iter()
        .map(|choice| {
            let label = if choice.is_default {
                format!("{}  ✓", choice.name)
            } else {
                choice.name.clone()
            };
            command(
                label,
                ExplorerAction::OpenSelectedWith {
                    desktop_id: choice.desktop_id.clone(),
                },
                None,
            )
        })
        .collect::<Vec<_>>();
    if rows.is_empty() {
        rows.push(command(
            catalog.t("menu-open-with-none"),
            ExplorerAction::CloseRemoteContextMenu,
            None,
        ));
    } else {
        let mark = if menu.set_default { "☑" } else { "☐" };
        rows.push(command(
            format!("{mark} {}", catalog.t("menu-open-with-set-default")),
            ExplorerAction::ToggleLinuxOpenWithSetDefault,
            None,
        ));
    }
    rows
}

fn menu_panel(
    id: &'static str,
    label: String,
    tokens: &UiTokens,
    sections: Vec<Vec<RemoteMenuCommand>>,
    left: f32,
    top: f32,
    index_base: usize,
    callback: Option<&ActionCallback>,
) -> impl IntoElement {
    let visual = context_menu_visual_tokens(*tokens);
    let mut index = index_base;
    let mut children = Vec::new();
    for (section_index, section) in sections.into_iter().enumerate() {
        if section.is_empty() {
            continue;
        }
        if section_index > 0 && !children.is_empty() {
            children.push(
                div()
                    .h(px(1.0))
                    .my(px(3.0))
                    .ml(px(visual.divider_left_inset))
                    .mr(px(visual.divider_right_inset))
                    .bg(visual.border)
                    .into_any_element(),
            );
        }
        for row in section {
            children.push(remote_menu_text_command(
                index,
                row,
                *tokens,
                callback.cloned(),
            ));
            index += 1;
        }
    }
    div()
        .id(id)
        .role(Role::Menu)
        .aria_label(label)
        .occlude()
        .absolute()
        .left(px(left))
        .top(px(top))
        .w(px(visual.width))
        .py(px(visual.outer_padding))
        .font_family(tokens.typography.family.primary)
        .border(px(1.0))
        .border_color(visual.border)
        .bg(visual.surface)
        .shadow(vec![visual.shadow])
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .children(children)
}

pub(super) fn linux_context_menu(
    tokens: &UiTokens,
    catalog: Catalog,
    menu: &LinuxContextMenuState,
    window_width: f32,
    window_height: f32,
    callback: Option<&ActionCallback>,
) -> impl IntoElement {
    let visual = context_menu_visual_tokens(*tokens);
    let sections = linux_menu_sections(catalog, menu);
    let row_count = sections.iter().map(Vec::len).sum::<usize>();
    #[allow(clippy::cast_precision_loss, reason = "a menu has a handful of rows")]
    let height = row_count as f32 * visual.row_height
        + sections.len() as f32 * 7.0
        + visual.outer_padding * 2.0;
    let (left, top) = remote_context_menu_position_with_size(
        menu.x,
        menu.y,
        window_width,
        window_height,
        visual.width,
        height.min(visual.maximum_height),
    );
    let flyout = menu.open_with_expanded.then(|| {
        let rows = open_with_rows(catalog, menu);
        #[allow(clippy::cast_precision_loss, reason = "a menu has a handful of rows")]
        let flyout_height = rows.len() as f32 * visual.row_height + visual.outer_padding * 2.0;
        // Prefer the right side; flip left when the window edge is too close.
        let flyout_left = if left + visual.width * 2.0 <= window_width {
            left + visual.width - 4.0
        } else {
            (left - visual.width + 4.0).max(0.0)
        };
        let anchor_top = top + visual.outer_padding + visual.row_height;
        let flyout_top = anchor_top.min((window_height - flyout_height).max(0.0));
        menu_panel(
            "linux-open-with-menu",
            catalog.t("menu-open-with"),
            tokens,
            vec![rows],
            flyout_left,
            flyout_top,
            100,
            callback,
        )
    });
    let close = ExplorerAction::CloseRemoteContextMenu;
    let close_cb = callback.cloned();
    let close_right = close.clone();
    let close_right_cb = callback.cloned();
    div()
        .id("linux-context-overlay")
        .absolute()
        .inset_0()
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            if let Some(cb) = close_cb.as_ref() {
                cb(&close, window, cx);
            }
        })
        .on_mouse_down(MouseButton::Right, move |_, window, cx| {
            if let Some(cb) = close_right_cb.as_ref() {
                cb(&close_right, window, cx);
            }
        })
        .child(
            deferred(
                div()
                    .child(menu_panel(
                        "linux-context-menu",
                        catalog.t("chrome-remote-file-context"),
                        tokens,
                        sections,
                        left,
                        top,
                        0,
                        callback,
                    ))
                    .when_some(flyout, ParentElement::child),
            )
            .with_priority(300),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::linux_menu::OpenWithChoice;

    fn menu() -> LinuxContextMenuState {
        LinuxContextMenuState {
            x: 10.0,
            y: 10.0,
            background: false,
            paste_available: true,
            open_file_location: false,
            item_row_index: Some(0),
            item_is_container: false,
            paths: vec!["/tmp/a.zip".into()].into(),
            terminal_directory: Some("/tmp".into()),
            open_with: vec![
                OpenWithChoice {
                    desktop_id: "a.desktop".to_owned(),
                    name: "Archive Manager".to_owned(),
                    is_default: true,
                },
                OpenWithChoice {
                    desktop_id: "b.desktop".to_owned(),
                    name: "Other".to_owned(),
                    is_default: false,
                },
            ],
            open_with_loaded: true,
            open_with_expanded: true,
            close_lock_owners: false,
            set_default: false,
            extractable: true,
            navigation_location: None,
            trash: false,
        }
    }

    fn actions(sections: &[Vec<RemoteMenuCommand>]) -> Vec<&'static str> {
        sections
            .iter()
            .flatten()
            .map(|row| row.action.name())
            .collect()
    }

    #[test]
    fn file_menu_lists_linux_commands_in_order() {
        let catalog = Catalog::new(explorer_i18n::AppLocale::En);
        let names = actions(&linux_menu_sections(catalog, &menu()));
        assert_eq!(
            names,
            [
                "OpenFocused",
                "ToggleLinuxOpenWithMenu",
                "OpenTerminalHere",
                "CutSelected",
                "CopySelected",
                "BeginRenameFocused",
                "RecycleDeleteSelected",
                "CompressSelectedToZip",
                "ExtractSelectedHere",
                "CopySelectedPaths",
                "AddSelectedToBookmarks",
                "ShowPropertiesSelected",
            ]
        );
        let mut locked = menu();
        locked.close_lock_owners = true;
        let names = actions(&linux_menu_sections(catalog, &locked));
        assert_eq!(
            names[names.len() - 2..],
            ["CloseSelectedLockOwners", "ShowPropertiesSelected"]
        );
    }

    #[test]
    fn folder_background_and_navigation_menus_differ() {
        let catalog = Catalog::new(explorer_i18n::AppLocale::En);
        let mut folder = menu();
        folder.item_is_container = true;
        folder.extractable = false;
        let names = actions(&linux_menu_sections(catalog, &folder));
        assert!(names.contains(&"OpenItem") && names.contains(&"Paste"));
        assert!(
            !names.contains(&"ToggleLinuxOpenWithMenu") && !names.contains(&"ExtractSelectedHere")
        );
        let mut background = menu();
        background.background = true;
        assert_eq!(
            actions(&linux_menu_sections(catalog, &background)),
            [
                "CreateFolder",
                "Paste",
                "OpenTerminalHere",
                "ShowPropertiesSelected"
            ]
        );
        let mut navigation = menu();
        navigation.navigation_location =
            Some(explorer_model::LocationDescriptor::file_system("/tmp"));
        assert_eq!(
            actions(&linux_menu_sections(catalog, &navigation)),
            ["OpenNavigationInNewTab", "OpenTerminalHere"]
        );
    }

    #[test]
    fn trash_menus_restore_delete_and_empty_with_confirmation() {
        let catalog = Catalog::new(explorer_i18n::AppLocale::En);
        let mut item = menu();
        item.trash = true;
        let sections = linux_menu_sections(catalog, &item);
        assert_eq!(
            actions(&sections),
            [
                "RestoreSelected",
                "RequestPermanentDelete",
                "CopySelected",
                "ShowPropertiesSelected"
            ]
        );
        assert_eq!(sections[0][0].label, "Restore");
        assert!(sections[0][1].danger);
        let mut background = item;
        background.background = true;
        let sections = linux_menu_sections(catalog, &background);
        assert_eq!(actions(&sections), ["EmptyRecycleBin"]);
        assert_eq!(sections[0][0].label, "Empty Recycle Bin");
        assert!(sections[0][0].danger);
    }

    #[test]
    fn open_with_flyout_marks_default_and_offers_set_default() {
        let catalog = Catalog::new(explorer_i18n::AppLocale::En);
        let rows = open_with_rows(catalog, &menu());
        assert_eq!(rows.len(), 3);
        assert!(rows[0].label.contains("Archive Manager") && rows[0].label.contains('✓'));
        assert_eq!(
            rows[2].action,
            ExplorerAction::ToggleLinuxOpenWithSetDefault
        );
        let mut empty = menu();
        empty.open_with.clear();
        let rows = open_with_rows(catalog, &empty);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].action, ExplorerAction::CloseRemoteContextMenu);
    }
}
