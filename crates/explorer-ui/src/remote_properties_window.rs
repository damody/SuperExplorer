//! Dedicated Windows-style Properties window for one ADB or SFTP item.

use explorer_i18n::{AppLocale, Catalog, FluentArgs};
use gpui::{
    App, Bounds, Context, FocusHandle, Focusable, IntoElement, Render, Role, SharedString, Window,
    WindowBounds, WindowHandle, WindowOptions, div, prelude::*, px, size,
};

use crate::{ExplorerRoot, UiTokens};

fn owner_catalog(owner: WindowHandle<ExplorerRoot>, cx: &mut App) -> Catalog {
    owner
        .update(cx, |root, _, _| root.catalog())
        .unwrap_or_else(|_| Catalog::new(AppLocale::ZhTw))
}

fn properties_title(catalog: Catalog, name: &str) -> String {
    let mut args = FluentArgs::new();
    args.set("name", name);
    catalog.t_args("dialog-properties", &args)
}

#[derive(Clone)]
pub struct RemotePropertiesWindowSnapshotV1 {
    pub entry: explorer_model::FileEntry,
    pub mode: u32,
}

/// Linux local items add owner, group, and link-target rows above the permission grid.
#[cfg(target_os = "linux")]
const PROPERTIES_WINDOW_HEIGHT: f32 = 760.0;
#[cfg(not(target_os = "linux"))]
const PROPERTIES_WINDOW_HEIGHT: f32 = 620.0;

pub fn remote_properties_window_options(
    cx: &App,
    snapshot: &RemotePropertiesWindowSnapshotV1,
    title: impl Into<SharedString>,
) -> WindowOptions {
    remote_properties_window_options_on_display(cx, snapshot, None, title)
}

pub fn remote_properties_window_options_on_display(
    cx: &App,
    _snapshot: &RemotePropertiesWindowSnapshotV1,
    display_id: Option<gpui::DisplayId>,
    title: impl Into<SharedString>,
) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            display_id,
            size(px(590.0), px(PROPERTIES_WINDOW_HEIGHT)),
            cx,
        ))),
        titlebar: Some(gpui::TitlebarOptions {
            title: Some(title.into()),
            ..Default::default()
        }),
        kind: gpui::WindowKind::Normal,
        is_resizable: false,
        window_min_size: Some(size(px(520.0), px(560.0))),
        ..Default::default()
    }
}

pub struct RemotePropertiesWindow {
    tokens: UiTokens,
    /// Owner, group, and symlink target of a local Linux item, read once per snapshot.
    #[cfg(target_os = "linux")]
    local_facts: Option<explorer_linux_system::permissions::UnixPermissions>,
    owner: WindowHandle<ExplorerRoot>,
    snapshot: RemotePropertiesWindowSnapshotV1,
    original_mode: u32,
    mode: u32,
    root_focus: FocusHandle,
    confirm_focus: FocusHandle,
}

impl RemotePropertiesWindow {
    pub fn new(
        tokens: UiTokens,
        owner: WindowHandle<ExplorerRoot>,
        snapshot: RemotePropertiesWindowSnapshotV1,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let root_focus = cx.focus_handle();
        let confirm_focus = cx.focus_handle();
        confirm_focus.focus(window, cx);
        let mode = snapshot.mode & 0o7777;
        Self {
            tokens,
            #[cfg(target_os = "linux")]
            local_facts: local_facts(&snapshot.entry),
            owner,
            snapshot,
            original_mode: mode,
            mode,
            root_focus,
            confirm_focus,
        }
    }

    pub fn replace_snapshot(
        &mut self,
        snapshot: RemotePropertiesWindowSnapshotV1,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mode = snapshot.mode & 0o7777;
        #[cfg(target_os = "linux")]
        {
            self.local_facts = local_facts(&snapshot.entry);
        }
        self.snapshot = snapshot;
        self.original_mode = mode;
        self.mode = mode;
        window.set_window_title(&properties_title(
            owner_catalog(self.owner, cx),
            &self.snapshot.entry.display_name,
        ));
        self.confirm_focus.focus(window, cx);
        cx.notify();
        window.refresh();
    }

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.mode != self.original_mode {
            let entry = self.snapshot.entry.clone();
            let mode = self.mode;
            let owner = self.owner;
            let _ = owner.update(cx, |root, _, _| {
                root.apply_remote_properties_from_window(entry, mode);
            });
        }
        window.remove_window();
    }

    fn toggle(&mut self, mask: u32, cx: &mut Context<Self>) {
        if mask != 0 && mask & !0o7777 == 0 {
            self.mode ^= mask;
            cx.notify();
        }
    }
}

#[cfg(target_os = "linux")]
fn local_facts(
    entry: &explorer_model::FileEntry,
) -> Option<explorer_linux_system::permissions::UnixPermissions> {
    entry
        .location
        .path()
        .and_then(|path| explorer_linux_system::permissions::UnixPermissions::read(path).ok())
}

impl Focusable for RemotePropertiesWindow {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.root_focus.clone()
    }
}

impl Render for RemotePropertiesWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let catalog = owner_catalog(self.owner, cx);
        let colors = self.tokens.theme.colors;
        let entry = self.snapshot.entry.clone();
        window.set_window_title(&properties_title(catalog, &entry.display_name));
        let mut aria_args = FluentArgs::new();
        aria_args.set("name", entry.display_name.clone());
        let location = match &entry.location {
            explorer_model::LocationDescriptor::Virtual(remote) => format!(
                "{}://{}/{}",
                remote.provider_id,
                remote.public_authority.as_deref().unwrap_or("remote"),
                remote.components.join("/")
            ),
            explorer_model::LocationDescriptor::FileSystem(path) => path
                .parent()
                .unwrap_or(path)
                .to_string_lossy()
                .into_owned(),
            _ => catalog.t("dialog-unavailable"),
        };
        let type_name = entry.metadata.type_display.clone().unwrap_or_else(|| {
            if entry.is_container {
                catalog.t("dialog-remote-folder")
            } else {
                catalog.t("dialog-remote-file")
            }
        });
        let size = entry.metadata.size_bytes.map_or_else(
            || catalog.t("dialog-unavailable"),
            |value| {
                let mut args = FluentArgs::new();
                args.set("value", value.to_string());
                catalog.t_args("dialog-bytes", &args)
            },
        );
        let labeled = |key, value: String| {
            let mut args = FluentArgs::new();
            args.set("value", value);
            catalog.t_args(key, &args)
        };
        let mut permission_grid = div().flex().flex_col().gap(px(7.0)); // token-lint: allow
        for (label_key, read, write, execute) in [
            ("dialog-owner", 0o400, 0o200, 0o100),
            ("dialog-group", 0o040, 0o020, 0o010),
            ("dialog-others", 0o004, 0o002, 0o001),
        ] {
            permission_grid = permission_grid.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(14.0)) // token-lint: allow
                    .child(div().w(px(72.0)).child(catalog.t(label_key))) // token-lint: allow
                    .child(permission_button(
                        catalog.t("dialog-read"),
                        read,
                        self.mode,
                        colors,
                        cx,
                    ))
                    .child(permission_button(
                        catalog.t("dialog-write"),
                        write,
                        self.mode,
                        colors,
                        cx,
                    ))
                    .child(permission_button(
                        catalog.t("dialog-execute"),
                        execute,
                        self.mode,
                        colors,
                        cx,
                    )),
            );
        }
        let mut mode_args = FluentArgs::new();
        mode_args.set("mode", format!("{:04o}", self.mode));
        div()
            .id("remote-properties-window")
            .role(Role::Dialog)
            .aria_label(catalog.t_args("dialog-properties-aria", &aria_args))
            .size_full()
            .track_focus(&self.root_focus)
            .capture_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                match event.keystroke.key.as_str() {
                    "enter" => {
                        cx.stop_propagation();
                        this.confirm(window, cx);
                    }
                    "escape" => {
                        cx.stop_propagation();
                        window.remove_window();
                    }
                    _ => {}
                }
            }))
            .p(px(26.0)) // token-lint: allow
            .flex()
            .flex_col()
            .gap(px(15.0)) // token-lint: allow
            .bg(colors.surface.to_gpui())
            .child(div().text_size(px(21.0)).child(entry.display_name))
            .child(catalog.t("dialog-general"))
            .child(div().h(px(1.0)).bg(colors.divider.to_gpui())) // token-lint: allow
            .child(labeled("dialog-file-type", type_name))
            .child(labeled("dialog-location", location))
            .child(labeled("dialog-size", size))
            .when_some(entry.metadata.created_display, |view, value| {
                view.child(labeled("dialog-date-created", value))
            })
            .when_some(entry.metadata.modified_display, |view, value| {
                view.child(labeled("dialog-date-modified", value))
            })
            .child(div().h(px(1.0)).bg(colors.divider.to_gpui())) // token-lint: allow
            .children(self.local_fact_rows(catalog))
            .child(catalog.t_args("dialog-permissions", &mode_args))
            .child(permission_grid)
            .child(div().flex_1())
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(10.0)) // token-lint: allow
                    .child(
                        div()
                            .id("remote-properties-cancel")
                            .role(Role::Button)
                            .cursor_pointer()
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(colors.divider.to_gpui())
                            .px(px(18.0)) // token-lint: allow
                            .py(px(7.0)) // token-lint: allow
                            .hover(|style| style.bg(colors.control_hover.to_gpui()))
                            .child(catalog.t("menu-cancel"))
                            .on_click(|_, window, _| window.remove_window()),
                    )
                    .child(
                        div()
                            .id("remote-properties-confirm")
                            .role(Role::Button)
                            .track_focus(&self.confirm_focus)
                            .cursor_pointer()
                            .rounded(px(6.0))
                            .border(px(2.0))
                            .border_color(colors.focus.to_gpui())
                            .px(px(18.0)) // token-lint: allow
                            .py(px(6.0)) // token-lint: allow
                            .hover(|style| style.bg(colors.control_hover.to_gpui()))
                            .child(catalog.t("menu-ok"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.confirm(window, cx);
                            })),
                    ),
            )
    }
}

impl RemotePropertiesWindow {
    /// Owner / group / link-target lines for local Linux items; empty elsewhere.
    #[cfg(target_os = "linux")]
    fn local_fact_rows(&self, catalog: Catalog) -> Vec<String> {
        let Some(facts) = self.local_facts.as_ref() else {
            return Vec::new();
        };
        let labeled = |key, value: String| {
            let mut args = FluentArgs::new();
            args.set("value", value);
            catalog.t_args(key, &args)
        };
        let mut rows = vec![
            labeled(
                "dialog-owner-name",
                facts
                    .owner_name
                    .clone()
                    .unwrap_or_else(|| facts.uid.to_string()),
            ),
            labeled(
                "dialog-group-name",
                facts
                    .group_name
                    .clone()
                    .unwrap_or_else(|| facts.gid.to_string()),
            ),
        ];
        if let Some(target) = &facts.symlink_target {
            let resolved = facts.symlink_resolved.as_ref().map_or_else(
                || catalog.t("dialog-link-target-missing"),
                |path| path.to_string_lossy().into_owned(),
            );
            rows.push(labeled(
                "dialog-link-target",
                format!("{} → {resolved}", target.to_string_lossy()),
            ));
        }
        if !facts.can_change_mode {
            rows.push(catalog.t("dialog-permissions-owner-only"));
        }
        rows
    }

    #[cfg(not(target_os = "linux"))]
    #[expect(clippy::unused_self, reason = "same call shape as the Linux rows")]
    fn local_fact_rows(&self, _catalog: Catalog) -> Vec<String> {
        Vec::new()
    }
}

fn permission_button(
    label: String,
    mask: u32,
    mode: u32,
    colors: crate::theme::SemanticColors,
    cx: &mut Context<RemotePropertiesWindow>,
) -> impl IntoElement {
    let checked = mode & mask != 0;
    div()
        .id(format!("remote-properties-permission-{mask:o}"))
        .role(Role::Button)
        .cursor_pointer()
        .rounded(px(4.0))
        .px(px(4.0)) // token-lint: allow
        .py(px(2.0)) // token-lint: allow
        .hover(|style| style.bg(colors.control_hover.to_gpui()))
        .flex()
        .items_center()
        .gap(px(5.0)) // token-lint: allow
        .child(
            div()
                .w(px(14.0)) // token-lint: allow
                .h(px(14.0)) // token-lint: allow
                .border_1()
                .border_color(colors.text_secondary.to_gpui())
                .when(checked, |box_element| {
                    box_element
                        .p(px(2.0)) // token-lint: allow
                        .child(div().size_full().bg(colors.accent.to_gpui()))
                }),
        )
        .child(label)
        .on_click(cx.listener(move |this, _, _, cx| this.toggle(mask, cx)))
}

#[cfg(test)]
mod tests {
    #[test]
    fn properties_use_a_normal_window_with_default_enter_confirmation() {
        let source = include_str!("remote_properties_window.rs");
        assert!(source.contains("WindowKind::Normal"));
        assert!(source.contains("confirm_focus.focus(window, cx)"));
        assert!(source.contains("\"enter\" =>"));
        assert!(source.contains("this.confirm(window, cx)"));
        assert!(source.contains("remote-properties-confirm"));
        assert!(source.contains("window.remove_window()"));
    }
}
