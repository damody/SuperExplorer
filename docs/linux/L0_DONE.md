# L0 完成：Linux 能編譯、能開視窗瀏覽

這份文件是 L1–L4 接線的訊號。計畫見 [`docs/UBUNTU_SUPPORT_PLAN.md`](../UBUNTU_SUPPORT_PLAN.md) 第 4 節 L0。

- 合入 master 的 commit：見文末「Commit」。
- 驗證機器：Ubuntu 24.04（GNOME 46 / mutter 46.2，Wayland session＋Xwayland），Rust 1.98.1。

## 1. 驗證命令與結果

共同前綴（計畫第 5 節）：重編譯包在
`flock -o /home/damody/work/.heavy.lock systemd-run --user --scope -q -p MemoryMax=16G -p MemorySwapMax=0`；
連結 app 時加 `LIBRARY_PATH=$PWD/linkfix`（本機缺 `libxkbcommon-x11.so` 開發連結檔）。

| 命令（Linux，x86_64-unknown-linux-gnu） | 結果 |
|---|---|
| `cargo check --workspace --all-targets` | ✅ 通過，0 warning |
| `cargo clippy --workspace --all-targets` | ✅ 可完整跑完（`--keep-going` 下 exit 0）；見下方說明 |
| `cargo test --workspace --no-fail-fast` | ✅ 1752 passed、0 failed、107 ignored（其中 94 個是 L0 標的 Windows 語意測試，見 2.8，其餘是既有的 ignore）。另：explorer-remote 的 `transfer::tests::move_reports_partial_when_source_delete_fails`、`process_staging_quota_accepts_boundary_and_releases_exactly_once` 曾在整個 workspace 平行跑時偶發失敗一次（共用全域配額計數，算出 2^64−6），單獨跑 3/3 通過，不是 L0 改動的檔案 |
| `cargo build -p explorer-app` | ✅ `target/debug/SuperExplorer` |

**clippy `-D warnings`**：這個 repo 的 `[workspace.lints]` 開了 pedantic 等群組，master 本身就有約 1100 個
warning（explorer-ui 595、extension-host 119、mft 92、remote 72、model 43…，lib target 計），與平台無關，
Windows 上一樣存在，所以 `-D warnings` 在任何平台都不會過，L0 不處理既有基線。L0 做的是：
(1) 修掉讓 clippy 在 explorer-ui 中斷、跑不到 explorer-app 的 3 個 `expect_used` deny；
(2) 以「只看本分支改動過的行」比對 clippy 輸出（`git diff -U0 $(git merge-base origin/master HEAD)`
對上 `--message-format=short` 的檔案：行號），**L0 改動的行上 0 個 clippy 診斷**。
Linux 版 shim 為了跟 Windows API 同簽名而觸發的 `needless_pass_by_value`、`type_complexity` 等，
用 `#[expect(..., reason = "same signature as ...")]` 標明。

**Windows target**（`cargo check --target x86_64-pc-windows-msvc -p <crate>`，Linux 主機）：
explorer-common、explorer-model、explorer-jobs、explorer-i18n、explorer-extension-protocol、
explorer-extension-api、explorer-extension-ui-api、explorer-shell-linux（Windows 上是空 crate）、
explorer-test-support 通過。其餘（app、ui、shell-win、automation-win、mft、remote、search、setup、
extension-host/broker）卡在 C 的 build script：`ring`、`libsqlite3-sys`（bundled）、`mlua-sys`
需要 MSVC 的 `cl.exe`／`lib.exe`，`explorer-setup` 的 `embed-resource` 需要 `rc.exe`；本機沒有 MSVC 工具鏈，
只能在 Windows 上建置驗證。Windows 端的程式碼只做了 cfg 搬移（見第 2 節），沒有改邏輯；
唯一的跨平台行為修改是第 2.7 節的忙碌列修正與第 2.4 節的路徑組合（Windows 結果逐字相同）。

**實機開窗**（`docs/linux/images/`，皆為 1120×720 的視窗擷取）：

| 動作 | Wayland（mutter，`WAYLAND_DISPLAY`） | X11（Xwayland，`DISPLAY`） |
|---|---|---|
| 首次啟動開家目錄 | `wl_home.png` | `x11_home.png` |
| 新分頁、點麵包屑 `/` 瀏覽根目錄 | `wl_root.png` | `x11_root.png` |
| 點「Date modified」欄位排序（遞減） | `wl_sort.png` | `x11_sort.png` |
| 切回第一個分頁 | `wl_tabswitch.png` | `x11_tabswitch.png` |
| 帶路徑啟動（`SuperExplorer <dir>`）開新分頁 | — | `x11_demo.png` |
| 雙擊 `readme.txt`／`zeta.txt` 用預設程式開啟 | `wl_open.png`（gnome-text-editor 開啟） | `x11_open.png`（gnome-text-editor 行程以該檔啟動） |
| 開啟後忙碌列結束 | `wl_after_open.png` | `x11_open.png` |

雙擊檔案走 `ExplorerCommand::OpenItem{DefaultApplication}` → `explorer-shell-linux::open_with`
（`gio open`），log 中可見 `OpenItem` 動作與 request 結束。

擷取方式（不碰使用者桌面）：在 `dbus-run-session` 裡起獨立的
`gnome-shell --headless --wayland --virtual-monitor 1600x1000`（自己的 session bus 與 Wayland socket），
用 `org.gnome.Shell.Screenshot` 截圖、`org.gnome.Mutter.RemoteDesktop` 注入滑鼠。X11 部分：headless
mutter 的隨需 Xwayland 需要 systemd 啟動 X11 服務，在隔離 bus 裡會失敗，因此另起一個 rootful
`Xwayland :7`（視窗放在 headless shell 裡），用 `xdotool` 操作。app 的 `XDG_DATA_HOME`／`XDG_CONFIG_HOME`／
`XDG_CACHE_HOME` 指到暫存目錄，`MemoryMax=4G`。

## 2. 架構與決策記錄

### 2.1 工作區依賴（第 2 節第 2 點）
- `windows`、`windows-core`、`explorer-shell-win`、`explorer-automation-win`、`gpui_windows` 一律在
  `[target.'cfg(windows)'.dependencies]`；`gpui_linux`（`x11`＋`wayland` feature）與
  `explorer-shell-linux` 在 `[target.'cfg(target_os = "linux")'.dependencies]`。
- `explorer-shell-win`、`explorer-automation-win` 拿掉 `compile_error!`，改為 crate 層級 `#![cfg(windows)]`，
  非 Windows 編成空 crate，`cargo check --workspace` 在 Linux 可用。`explorer-shell-win/build.rs`
  在非 Windows 直接 return（不編 SEH C++）。
- **決策：`explorer-mft` 維持跨平台 crate**，只把依賴 Windows journal / size map 的 `mft_runtime`、
  `mft_sqlite` 模組 `cfg(windows)`。原因：app 無條件使用 `mft_focus`（焦點租約協定），它本來就設計成
  可在非 Windows 編譯；整個 crate gating 會讓 app 多出一批 cfg。Linux 上的 MFT 查詢由
  `explorer-app/src/platform/linux/mft_query.rs` 回「MFT 只在 Windows 提供」。
- **決策：`embed-resource` 保留為無條件 build-dependency**。build-dependency 的 target 區段是以 host
  判斷，若 gating 會讓「Linux 主機交叉編譯 Windows」時 build.rs 找不到 crate；它本身是純 Rust，
  在 Linux 只編譯不執行（各 build.rs 早已以 `CARGO_CFG_TARGET_OS` 判斷）。
- `rust-toolchain.toml` 的 `targets` 加 `x86_64-unknown-linux-gnu`。

### 2.2 只在 Windows 的 binary
`cargo build/test --workspace` 會連結所有 bin，`#![cfg(windows)]` 的 bin 在 Linux 會報 E0601（沒有 main）。
處理方式（Windows 程式碼一字未改，只搬位置）：
- `explorer-setup`：原 `main.rs` 搬成 `src/setup_windows.rs`（`mod ui` 以 `#[path]` 載入，`crate::` → `super::`），
  新 `main.rs` 在 Windows 呼叫它、其他平台印出「只在 Windows 提供」後 exit 1。
- `explorer-app` 的 `superexplorer-mft-helper`、`superexplorer-mft-service`、`superexplorer-quiesce`、
  `sftp_credential`：實作搬到 `src/platform/windows/bin_*.rs`，`src/bin/*.rs` 改成同樣的 shim。

### 2.3 explorer-app 平台分流（第 2 節第 4 點）
- GPUI 平台：Windows `gpui_windows::WindowsPlatform`；Linux `gpui_linux::current_platform(false)`，
  依 `WAYLAND_DISPLAY` / `DISPLAY` 自動選 Wayland 或 X11。主視窗 `app_id = "superexplorer"`
  （對應 L4 的 `superexplorer.desktop` `StartupWMClass`）。
- `crate::shell`：Windows 是 `pub use explorer_shell_win as shell`，Linux 是
  `src/platform/linux/shell.rs`，提供同名的型別與函式（`ShellStaHandle` 包 `LinuxShellService`）。
  app 內所有 `explorer_shell_win::` 機械式改成 `crate::shell::`（Windows 解析到同一個項目）。
- `crate::credentials`：Windows 是 `explorer_automation_win`，Linux 轉接 L4 的
  `explorer_remote::credential_store`（Secret Service → 加密檔）。
- Windows 專屬模組在 Linux 以 `#[cfg_attr(not(windows), path = "platform/linux/<模組>.rs")]` 換成同 API 的實作：
  `explorer_handoff`、`explorer_intercept`、`launch_coordination`、`win_e_hotkey`、`pointer_capture`、
  `system_theme`、`windows_prerequisites`、`mft_query`，以及 bin 的 `startup_privileges`。
  `explorer_import`、`startup_failure`、`main.rs` 只做 cfg（File Explorer 匯入、MessageBox、AllocConsole、
  native crash log、stale verb 轉交在 Linux 不存在）。
- 單一實例：`$XDG_RUNTIME_DIR/superexplorer/launch.sock`（`explorer_common::paths::runtime_dir()`，與 L4 的
  `runtime_socket_dir()` 同一目錄）。第一個一般啟動的行程 bind 並服務；之後的行程 `is_repeated()`，
  帶路徑啟動時把 `tab <json>` 轉給它（進 `explorer_intercept` 的佇列，由主視窗 drain 開新分頁）。
  **Linux 不能把別的行程的視窗拉到前景（Wayland 禁止）**，所以無參數的重複啟動會開自己的視窗
  （同 Nautilus）。視窗存在標記用 `window-<id>.lock` 的 `flock`。
- 命令列：Linux 接受裸路徑或 `file://` URI（`.desktop` 的 `%F`／`%U`），檔案會開它的資料夾並選取它。
- `BrokeredExplorerService`：Linux 上 `ShowContextMenu` 直接交給平台 shell（沒有要隔離的 Shell 擴充），
  其餘照舊（壓縮檔瀏覽、虛擬資料夾、可信點陣縮圖在 Linux 照常運作）。

### 2.4 資料路徑（第 2 節第 5 點）
`explorer_common::paths`：
- `local_app_data()` 取代所有 `std::env::var_os("LOCALAPPDATA")`（回傳型別同為 `Option<OsString>`，呼叫端不變）。
  Windows 結果完全相同；Linux 是 `$XDG_DATA_HOME/superexplorer`（預設 `~/.local/share/superexplorer`），
  呼叫端原本附加的 `SuperExplorer`、`RustGpuiExplorer` 子目錄都落在它底下。若設了 `LOCALAPPDATA`
  （測試隔離用）則優先使用。
- `config_dir()`（`~/.config/superexplorer`）、`cache_dir()`（`~/.cache/superexplorer`）、`runtime_dir()`。
- 原本有 5 處用 `"RustGpuiExplorer\\state\\v1"` 這種反斜線相對路徑（session、bookmark、history、
  bookmark history），在 Linux 會變成一個名字裡帶 `\` 的目錄；已改成以路徑元件組合
  （`["RustGpuiExplorer", "state", "v1"].iter().collect::<PathBuf>()`），Windows 結果逐字相同。
- 例外：`explorer-ui` 匯入 Chrome/Edge 書籤仍讀 `LOCALAPPDATA`（Windows 專屬路徑，Linux 自然略過）。

### 2.5 explorer-ui（5 個 Windows 檔）
- `drive_probe`：Linux 讀 `/proc/self/mountinfo` 找包含路徑的最長掛載點，依 fs type 分 Network／Optical／
  RamDisk／Removable（`/media`、`/run/media`）／Fixed；讀不到 mountinfo 時視為 Fixed。
- `menu_input`：Linux 用 `menu_input_stub.rs`（不切換鍵盤配置與 IME）。
- `pointer_capture`、`chrome`、`lib`：原本就沒有直接 Win32 呼叫，Linux 照常編譯。
- explorer-model 的分欄檢視資格：非 Windows 時任何絕對路徑都可用分欄，`column_resolved_key` 保留大小寫。

### 2.6 extension-host / broker
- L4 已把 extension-host 帶到 Linux（.so、sealed 套件、flock 租約）。L0 只保留：
  `bundled_tool` 在非 Windows 用 `bundled_tool_stub.rs`（mint 回 `Unsupported`，L4 會換成 Linux 實作）；
  crate 頂端對非 Windows 暫時 `allow(dead_code, unused_*)`（Windows 專用輔助函式在 Linux 未使用，L4 cfg 拆分後移除）。
- broker worker 的 Shell 操作（preview／context menu／thumbnail／namespace）在非 Windows 回
  `unsupported-platform`；`tests/process_boundary.rs` 整檔 `cfg(windows)`。
- **相依衝突修正**：L4 的 `oo7` 用 `tokio` feature，會把 `ashpd/tokio` 拉進來，與 `gpui_linux` 的
  `ashpd/async-io` 衝突（ashpd 編譯錯誤 "can't enable both async-io & tokio"）。改用 `oo7` 的 `async-std`
  （async-io 後端），`credential_store` 的 tokio `block_on` 仍可驅動它，測試通過。

### 2.7 實機驗證時修掉的問題
- **Linux 預設位置**：`AppViewState::default()` 與 session 還原的後備位置寫死 `C:\`，Linux 首次啟動會顯示
  「請輸入完整路徑。」。`application.rs` 新增 `default_fallback_location()`：Windows 仍是 `C:\`（"This PC"），
  Linux 是 `$HOME`（不是絕對路徑時用 `/`）；`explorer_root` 在沒有指定位置時於 Linux 傳入它。
- **「正在開啟…」忙碌列不消失（跨平台既有問題）**：預設應用程式開檔回 `OperationFinished`，但
  `accepts_presentation_event` 只放行作業中心裡的 request，事件在呈現邊界被丟掉，`BusyTracker` 永遠等不到終止。
  修正為：被擋下的事件若是終止事件，仍呼叫 `busy.observe_event` 結束對應等待（只移除該 request 的 busy 項目，
  不影響狀態套用）。Windows 走同一條路徑，同樣受益。

### 2.8 測試
Linux 上會失敗、但驗證的是 Windows 語意（磁碟代號路徑、`\` 分隔、cmd.exe、Windows 剪貼簿/租約等）的既有測試，
加上 `#[cfg_attr(not(windows), ignore = "Windows path/platform semantics; Linux port tracked in docs/linux")]`
（Windows 照常執行）；不能在 Linux 編譯的測試用 `#[cfg(windows)]`。清單：

| 檔案 | 數量 | 測試 |
|---|---|---|
| `crates/explorer-app/src/application.rs` | 3 | `folder_size_batch_preserves_visible_order_and_one_view_generation`、`focused_folder_size_generation_is_claimed_before_earlier_directories`、`enqueueing_a_focused_folder_preempts_in_flight_drive_scans` |
| `crates/explorer-app/src/remote_service.rs` | 3 | `remote_copy_immediately_pastes_through_internal_clipboard_to_local_folder`、`adb_clipboard_pastes_to_sftp_and_other_registered_virtual_providers`、`failed_virtual_upload_keeps_copy_clipboard_and_cleans_staging` |
| `crates/explorer-automation/src/process_host.rs` | 1 | `native_host_captures_background_console_output` |
| `crates/explorer-automation/src/runtime.rs` | 2 | `file_api_uses_each_invocations_captured_task_directory`、`lua_can_call_deepseek_contract_and_write_atomic_txt` |
| `crates/explorer-automation/src/summary.rs` | 1 | `summary_is_written_atomically_relative_to_captured_cwd` |
| `crates/explorer-automation/src/task.rs` | 1 | `relative_paths_and_children_keep_captured_cwd` |
| `crates/explorer-model/src/column_view.rs` | 16 | `eligibility_accepts_local_fixed_and_removable_drive_directories_only`、`nested_folder_selection_keeps_ancestors_and_records_one_history_step`、`sibling_selection_drops_descendants_before_the_new_branch_loads`、`ancestor_file_selection_makes_the_containing_folder_current`、`junction_cycle_stops_extension_and_keeps_the_ancestor`、`refresh_drops_invalid_descendants_and_keeps_a_navigable_ancestor`、`coordinator_prioritizes_visible_columns_and_rejects_stale_revisions`、`auxiliary_load_holds_its_slot_until_one_terminal_and_prefers_visible_columns`、`column_view_load_isolation_keeps_other_tabs_until_one_terminal`、`out_of_order_completion_applies_only_the_matching_request`、`resize_narrow_window_and_dpi_keep_logical_width_selection_and_ancestors`、`keyboard_vertical_and_modifier_selection_stay_inside_one_column`、`navigated_location_stays_on_the_deepest_directory_when_focus_moves_left`、`vertical_offset_clamps_empty_short_and_extreme_viewports_and_reveals_ends`、`ctrl_toggle_replaces_a_different_column_instead_of_leaking_it`、`truncation_drops_the_anchor_so_the_next_shift_cannot_revive_it` |
| `crates/explorer-model/src/drag_drop.rs` | 2 | `left_drag_filesystem_default_matches_explorer_same_and_cross_volume_semantics`、`left_drag_rejects_self_descendant_and_same_parent_move_but_allows_copy` |
| `crates/explorer-model/src/namespace.rs` | 1 | `quick_access_and_home_are_stable_deduplicated_and_privacy_filtered` |
| `crates/explorer-model/src/navigation.rs` | 2 | `filesystem_breadcrumbs_distinguish_drive_folder_and_archive_icons`、`breadcrumb_roving_focus_menu_pages_and_typeahead_are_tab_local_state` |
| `crates/explorer-model/src/protocol.rs` | 1 | `base_icon_classifier_shares_normal_classes_and_preserves_special_identity` |
| `crates/explorer-test-support/src/lib.rs` | 2 | `destructive_guard_rejects_root_outside_and_unresolved_targets`、`safe_root_guard_rejects_drive_workspace_and_user_profile` |
| `crates/explorer-ui/src/chrome.rs` | 6 | `operation_failure_row_includes_source_target_stage_code_and_reason`、`operation_failure_rows_keep_distinct_sftp_reasons_and_fallback`、`left_drag_effect_uses_live_modifiers_and_real_destination_volume`、`localized_search_hint_uses_resolved_leaf_even_while_address_is_edited`、`search_hint_uses_committed_path_leaf_when_title_and_ancestry_are_stale`、`search_hint_keeps_drive_root_and_namespace_fallbacks` |
| `crates/explorer-ui/src/column_view.rs` | 2 | `column_drop_names_the_folder_under_the_pointer`、`column_view_long_names_truncate_and_divider_drag_survives_rerenders` |
| `crates/explorer-ui/src/harness.rs` | 1 | `disabled_navigation_clicks_and_shortcuts_never_fake_state` |
| `crates/explorer-ui/src/lib.rs` | 5 | `column_integrated_image_preview_publishes_a_fitted_texture_and_drops_stale_pixels`、`column_view_selection_change_drops_stale_image_and_skips_offline_hydration`、`column_preview_handler_bounds_follow_resize_and_dpi_and_accelerators_stay_scoped`、`column_preview_handler_unloads_for_toggle_selection_tab_and_mode_and_recovers_after_timeout`、`navigation_drive_cache_misses_are_reloaded_once_and_failures_do_not_spin` |
| `crates/explorer-ui/src/state.rs` | 45 | `default_state_has_real_tab_availability_and_token_values`、`column_executable_drop_uses_ancestor_target_and_never_queues_copy`、`left_drag_external_drop_routes_background_and_folder_to_typed_request`、`left_drag_external_drop_rejects_self_descendant_and_same_parent_move_targets`、`right_drag_requires_terminal_choice_and_rejects_changed_target_generation`、`back_forward_and_up_create_real_commands_and_commit_only_on_success`、`rows_create_folder_navigation_or_default_file_open_commands`、`deleting_items_match_descendants_and_case_without_matching_sibling_prefixes`、`column_view_preference_survives_unsupported_locations_and_alt_p_is_independent`、`column_view_folder_click_navigates_without_treating_ancestors_as_the_current_folder`、`column_view_archive_navigation_keeps_columns_and_previews_members_read_only`、`column_view_file_open_uses_the_selected_item_and_default_application`、`column_view_reveals_the_active_folder_when_entering_a_deep_path`、`column_view_horizontal_navigation_uses_the_measured_file_surface`、`column_view_width_drag_clamps_one_column_and_cancels_when_stale`、`column_view_vertical_offsets_clamp_to_each_columns_rows`、`column_view_large_directory_materializes_only_the_visible_window`、`column_view_vertical_navigation_reveals_the_focused_row`、`column_preview_routes_image_folder_offline_and_multiple_without_false_loading`、`column_preview_tab_order_follows_the_integrated_preview_and_leaves_the_ordinary_pane_alone`、`column_view_shift_ctrl_keyboard_and_clear_share_selection_preview_and_commands`、`column_shift_and_ctrl_arrows_keep_selection_in_the_active_column`、`column_view_ancestor_selection_keeps_parent_and_survives_tab_and_truncation`、`column_view_clicked_folder_remains_the_f2_target_after_child_load`、`column_view_vertical_scrollbar_drags_only_its_column_and_cancels_when_stale`、`column_view_ancestor_commands_use_that_column_instead_of_the_rightmost_selection`、`column_view_drag_open_and_drop_use_the_ancestor_identity`、`column_view_paste_and_drop_use_the_selected_folder_not_the_rightmost_column`、`cross_column_hover_drop_moves_the_child_file_into_the_ancestor_sibling`、`column_view_refresh_reloads_ancestors_and_drops_a_missing_branch_child`、`column_empty_current_folder_keeps_parent_and_does_not_look_ready`、`column_empty_ancestor_is_not_ready_when_cache_has_rows`、`column_loading_partial_keeps_rows_and_loading_status`、`column_error_with_previous_rows_is_not_an_empty_folder`、`column_error_without_rows_is_not_ready_and_parent_stays_usable`、`column_refresh_after_removed_folder_does_not_revive_descendants`、`column_view_auxiliary_loads_follow_the_visible_strip_until_one_terminal`、`column_view_inactive_terminal_preserves_the_active_tab_branch`、`column_view_tab_loads_survive_switch_close_and_details`、`column_view_cycle_identity_event_keeps_the_ancestor`、`column_view_stale_cycle_reply_does_not_navigate_after_intent_changes`、`column_view_creation_uses_the_active_column_unfiltered_snapshot`、`column_view_columns_command_stays_disabled_on_unsupported_locations`、`column_view_every_level_uses_the_filtered_sorted_order`、`successful_delete_invalidates_the_source_parent_even_before_watcher_delivery` |

合計 94 個。另有整檔 `#![cfg(windows)]`：`explorer-setup/tests/pack_install.rs`、`explorer-extension-broker/tests/process_boundary.rs`；`explorer-app/src/startup.rs` 的 COM 初始化測試、`explorer-test-support` 的 reparse symlink 測試、`explorer-mft` 依賴 Windows 常數的測試為 `#[cfg(windows)]`。`remote_service` 的 3 個（剪貼簿貼到虛擬提供者）是因為 Linux 原生剪貼簿仍是 stub，L1 接上後應恢復。

這些多半要等對應的 Linux 功能（分欄、拖放、命名空間）完成後改寫成平台中立的測試資料，屬 L5 範圍。

## 3. LinuxShellService：模組／分派函式對照表

`crates/explorer-shell-linux`（整個 crate `#![cfg(target_os = "linux")]`）。`dispatch.rs` 每個命令一個分支、
呼叫一個子系統函式；函式回 `Err` 時由 `dispatch::terminal_failure` 轉成該命令的型別化終止事件
（與 `explorer-shell-win` 的 `command_terminal_failure` 相同對應），不會 panic。

| 命令 | 分派到 | 狀態 | 接手 |
|---|---|---|---|
| Navigate / Refresh | `fs_enum::navigate` | ✅ `LocationResolved` → `DirectoryBatch`×N（每批 256）→ `DirectoryFinished`，之後 `watch` 重設該分頁監看 | L3：`ParsingName`（此電腦、`shell:Downloads`…）先問 `explorer_linux_system::namespace` |
| OpenItem（CurrentTab/NewTab） | `fs_enum::navigate` | ✅ | — |
| OpenItem（DefaultApplication） | `open_with::open_item` | ✅ `gio open` → `xdg-open`，成功回 `OperationFinished::Finished` | L2：改呼叫 `explorer_freedesktop::shell::open_default` |
| ResolveAncestry | `namespace::resolve_ancestry` | ✅ `/` 為磁碟圖示段＋每層資料夾；合成根回 `Empty` | L3 |
| EnumerateChildContainers | `namespace::enumerate_child_containers` | ✅ 非隱藏子資料夾、名稱排序 | — |
| EnumerateColumn | `fs_enum::enumerate_column` | ✅ | — |
| ResolveColumnCycle | `fs_enum::resolve_column_cycle` | ✅ `F`＋dev＋inode 身分 | — |
| Cancel | `ServiceContext::cancel` | ✅ 取消該 request 的 `CancellationToken` | — |
| ExecuteFileOperation | `file_ops::execute_file_operation` | ⏳ 回 Unsupported → `OperationFinished::Failed` | L1：`explorer_linux_fileops::file_ops::execute_with_events` |
| DataTransfer | `clipboard::data_transfer` | ⏳ | L1 |
| ShowContextMenu | `context_menu::show_context_menu` | ⏳ → `ContextMenuFinished::Failed` | L2 |
| LoadShellIcon | `icons::load_shell_icon` | ⏳ → `ShellIconFailed`（UI 用內建圖示） | L2：`explorer_freedesktop::shell::load_shell_icon` |
| LoadThumbnail | `thumbnails::load_thumbnail` | ⏳ → `ThumbnailTerminal::Fallback(Unsupported)`；但 app 的 broker 層已先對 jpg/png/… 自行解碼，所以圖片縮圖在 Linux 已可見 | L2 |
| ClearThumbnailCache | `thumbnails::clear_thumbnail_cache` | ⏳ → `ThumbnailCacheCleared{success:false}` | L2 |
| PreviewHost | `preview::preview_host` | 永久 Unsupported（Windows Preview Handler） | — |
| StartSearch | `search::start_search` | ⏳ → `SearchFinished::Failed` | L3：`explorer_search::search_filesystem`＋`explorer_linux_system::search` |
| DiscoverLockOwners / CloseLockOwners | `lock_owners::*` | ⏳ | L3：`explorer_linux_system::lock_owners` |
| （無命令） | `trash`、`mounts`、`properties` | 預留空模組 | L1 / L3 |

「⏳」的錯誤 `technical_detail` 以 `explorer_shell_linux::UNSUPPORTED_ON_LINUX_OPERATION_PREFIX` 開頭並寫明階段。

## 4. 給 L1–L4 的接線說明

共通：
1. 從最新 master 開 worktree。只改自己子系統的模組檔與 `dispatch.rs` 裡**自己那一個分支**（每個分支一行呼叫，
   衝突面最小）。需要新依賴時在 `crates/explorer-shell-linux/Cargo.toml` 的
   `[target.'cfg(target_os = "linux")'.dependencies]` 加一行。
2. **執行緒**：`dispatch::runs_on_worker` 列出的命令（導覽、分欄、麵包屑、OpenItem）在獨立執行緒跑；
   其他命令在 dispatcher 執行緒同步呼叫，**handler 必須立即返回**——做 I/O 的請自己開執行緒，
   handler 拿到的是 `&Arc<ServiceContext>`，`Arc::clone` 進執行緒後用 `service.publish(event)` 送出唯一的
   terminal。也可以把命令加進 `runs_on_worker`，改由分派層開執行緒。
3. 取消：`context.cancellation.is_cancelled()`；`Cancel{request_id}` 已會觸發對應 token。
4. 失敗一律回 `Err(ExplorerError)`，不要自己發 terminal，`terminal_failure` 會發對的型別。

各線：
- **L1**：`file_ops.rs` → `explorer_linux_fileops::file_ops::execute_with_events`（進度事件用
  `ExplorerEvent::OperationProgress`）；`clipboard.rs` 實作 `DataTransfer`；剪貼簿序號與讀寫
  在 app 端是 `crate::shell::{native_clipboard_sequence, read_native_file_clipboard_with_token,
  publish_native_file_clipboard_with_token, requested_cross_filesystem_drag_effect,
  take_last_native_drag_effect}`（`explorer-app/src/platform/linux/shell.rs`，目前是 stub）。
  垃圾桶命名空間：`trash.rs`。
- **L2**：`icons.rs`、`thumbnails.rs`、`open_with.rs`、`context_menu.rs` 改呼叫 `explorer_freedesktop::shell`；
  縮圖可數秒，請放背景執行緒。app 端「在終端機開啟」是 `crate::shell::launch_command_prompt`、
  「新增」項目是 `registered_shell_new_items_in_worker`、詳細資料欄標題選單是
  `show_owned_popup_menu_with_persistence`（目前回 Unsupported），圖示/縮圖快取統計是
  `icon_disk_cache_stats` 等，都在 `platform/linux/shell.rs`。
- **L3**：Navigate 遇到 `ParsingName`/`KnownFolder` 時在 `fs_enum::navigate` 開頭（或新函式）轉交
  `explorer_linux_system::namespace`；`search.rs`、`lock_owners.rs`、`mounts.rs`、`properties.rs`。
  app 端：`platform/linux/mft_query.rs`（資料夾大小）、`system_theme.rs`（目前回 None）、
  `shell::probe_search_engine_availability`、`shell::discover_*lock_owners*`、
  `shell::snapshot_windows_explorer_pinned_folders`（可改匯入 GTK bookmarks）、
  `session_lifecycle::primary_monitor_work_area`（Linux 回 None）。
- **L4**：`explorer-extension-host/src/bundled_tool_stub.rs` 換成 Linux 實作後可移除 lib.rs 頂端的
  非 Windows `allow`；`explorer-extension-broker/src/bin/worker.rs` 的非 Windows `execute_operation`。
  打包：binary 是 `target/release/SuperExplorer`，命令列吃 `%F`／`%U`。

## 5. 已知限制（L0 範圍內刻意不做）
- 無參數重複啟動不會把既有視窗拉到前景（Wayland 限制），而是開新視窗。
- 圖示、右鍵選單、檔案操作、搜尋等在 L1–L3 接線前顯示「此平台尚未支援這項功能。」。資料夾大小在 Linux
  走既有的遞迴掃描後備（MFT 查詢回「只在 Windows 提供」），截圖中可見。
- **網址列輸入（已修正，見下方「網址列輸入與 IME」）**：原先記錄的「字元進不去」是測試環境造成的——
  沒有視窗管理員的 X server 與 headless mutter 的注入 session 之間，視窗拿不到鍵盤焦點
  （`is_window_active()` 為 false），app 依 Windows 行為在視窗失焦時取消網址列編輯。真正的 Linux 問題是
  `/usr/share` 這類 POSIX 路徑送出後被解析器拒絕，已修正。
- **X11 IME 候選窗位置**：fcitx5（XIM）的候選窗出現在視窗左下角而不是游標旁。gpui_linux 的 XIM 會送
  SpotLocation，但 fcitx 沒有採用；屬 vendor/gpui-ce 的 XIM 實作，需另開 gpui-ce PR 處理。Wayland
  （text-input-v3）的預編字串顯示在輸入框內。
- 以 SIGTERM 結束 app 後，下次啟動會跳「An extension was temporarily disabled」（擴充載入保護記錄未清），
  與 Windows 強制結束的行為相同；`$XDG_RUNTIME_DIR/superexplorer/window-*.lock` 不會被刪（flock 標記，
  殘檔無害）。
- `clippy --workspace -- -D warnings`：見第 1 節說明。

## Commit

分支 `ubuntu-l0`（從 `origin/master` 開出），以一般 merge 併入 master（無 ours/theirs 策略、無 force push）：

- `20a93b3` 功能（WIP）：L0 Linux 編譯與 explorer-shell-linux 骨架
- `bbb3cbf` 合併 origin/master（L1–L4 第一階段）並修正 Linux 相依衝突
- `1323a58` 修正：Linux 預設開家目錄、開檔後忙碌列會結束、資料路徑不再用反斜線
- `38427d8` 合併 origin/master（L1 DataTransfer）
- 本文件所在的 commit：完成報告、截圖、clippy 清理

第 1 節的驗證結果是在 `38427d8` 之後（含本文件 commit 的程式碼改動）跑的。

## 網址列輸入與 IME（L0 後續修正）

**原因**：Windows 的網址列只接受磁碟機路徑、UNC 與 `shell:`。`explorer_search::parse_address` 在 Linux 把
`/usr/share` 當成「不是絕對路徑」拒絕，送出後顯示 NavigationError。修正（只在 `cfg(not(windows))`）：
接受 `/` 開頭的絕對路徑、`~` 與 `~/…`（`$HOME`）、本機 `file://` URI（含 `%XX` 解碼，`file://localhost/…`
可，`file://主機/…` 拒絕）。Windows 的解析與錯誤訊息完全不變。單元測試
`linux_addresses_accept_absolute_home_and_file_uri_paths`。

鍵盤字元本身一直能進輸入框：gpui_linux 只在 app 的 key-down 沒有 `stop_propagation` 時才把 `key_char`
送進 InputHandler，而網址列編輯時 explorer-ui 不攔一般字元，所以這條路徑正常。

**實機驗證**（全部在隔離的 `dbus-run-session`＋headless GNOME Shell 裡，fcitx5 用 scratch 的
`XDG_CONFIG_HOME`，不碰使用者桌面與 `~/.config/fcitx5`）：

| 項目 | Wayland（mutter，text-input-v3） | X11（Xwayland＋fcitx5 XIM） |
|---|---|---|
| 輸入 `/usr/share` | `input_wl_address_typed.png` | — |
| Enter 後導覽到 `/usr/share`（麵包屑 `/ › usr › share`、282 項） | `input_wl_address_navigated.png` | `input_x11_address_navigated.png` |
| fcitx5 拼音預編字串 | `input_wl_ime_preedit.png`（`zhong wen` 顯示在輸入框內） | `input_x11_ime_candidates.png`（候選窗 中文／中温／…） |
| 選字送出 | `input_wl_ime_commit.png`（你好） | `input_x11_ime_commit.png`（你好） |

Wayland 的 IME 走 mutter text-input-v3 → GNOME Shell 的 IBus 用戶端 → fcitx5 的 ibusfrontend
（`IBUS_ADDRESS` 指向該 session bus，fcitx5 須在 GNOME Shell 之前起來，否則 Shell 不會重試）。
ibus-daemon 本身沒有安裝中文引擎，所以 IBus 路徑以 fcitx5 的 IBus 相容層代替。

測試環境注意事項（給之後做實機驗證的人）：
- headless mutter 只有在 RemoteDesktop session 存在時座位才有鍵盤，session 結束視窗就失焦；
  點擊與打字要在同一個注入 session 內完成。
- 無視窗管理員的 X server（rootful Xwayland）要先 `xdotool windowfocus` 才會有 FocusIn。
- 不要在隔離 bus 上先呼叫 `fcitx5-remote`：D-Bus activation 會用使用者的設定與真實 DISPLAY 啟動一個
  fcitx5，結束時會改寫 `~/.config/fcitx5` 與 `~/.config/ibus/bus/*`。

