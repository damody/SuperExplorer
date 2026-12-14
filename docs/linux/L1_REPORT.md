# L1：Linux 檔案操作、垃圾桶、剪貼簿、拖放 — 驗收報告

分支 `ubuntu-l1`（計畫見 `docs/UBUNTU_SUPPORT_PLAN.md` 第 4 節 L1），決策記錄見 `docs/linux/L1_DECISIONS.md`。

## 交付內容
- `crates/explorer-linux-fileops`（新 crate，`#![cfg(unix)]`）：檔案操作引擎、freedesktop Trash、剪貼簿格式、`DataTransfer` 協定邏輯。單元測試 36 項。
- `explorer-shell-linux`：`ExecuteFileOperation`、`DataTransfer` 接上引擎（在 request worker 上同步執行，取消權杖有效）；垃圾桶命名空間 `shell:RecycleBinFolder`（經 L3 的 `LinuxPlace::Trash` 路由）；剪貼簿變更監看 → `ClipboardChanged`。另外匯出 `restore_from_trash`／`empty_trash`／`is_trashed_item` 給右鍵選單（L2/L3）使用。
- `explorer-app`（Linux）：`platform/linux/desktop_transfer.rs` 在 UI 執行緒代理 GPUI 剪貼簿與拖曳來源；`native_clipboard_sequence`／`read_native_file_clipboard_with_token`／`publish_native_file_clipboard_with_token` 實作。
- `explorer-model`：Unix 上同一檔案系統（`st_dev`）的拖放預設改為「移動」。
- gpui-ce fork（`damody/gpui-ce-explorer` main）：
  - `App::write_clipboard_formats`／`clipboard_format_types`／`read_clipboard_format`（Wayland `wl_data_source` 與 X11 selection 皆支援自訂 MIME）。
  - `Window::start_file_drag`：X11 XDND v5 對外拖曳來源（Wayland 沿用 upstream `wl_data_device.start_drag`）。
  - 外部拖入的 `ExternalDropMetadata` 宣告 copy＋move（原本全 false，UI 會拒收所有 Linux 拖入）。

## 驗收環境
- 為了不干擾使用者桌面，另起一個隔離的 GNOME Shell：`dbus-run-session gnome-shell --headless --wayland --virtual-monitor 1600x1000`（私有 D-Bus、獨立 XDG 目錄），Nautilus 也在這個 session 內啟動。
- 輸入用 Mutter `RemoteDesktop` D-Bus（自寫 Rust 小工具注入滑鼠鍵盤），截圖用 `ScreenCast` ＋ pipewire。
- 先前（L0 合入前）也在實際桌面用 GPUI 探針程式驗證過 fork 的剪貼簿／拖曳層（X11 寫讀與拖曳、Wayland 寫入 → Nautilus 貼上、Nautilus 剪下 → 探針讀取、探針拖曳 → Nautilus）。

## 結果（Wayland）
| 項目 | 結果 | 截圖 |
|---|---|---|
| app 複製（Ctrl+C）→ Nautilus 貼上 | 通過；Nautilus 收到 `x-special/gnome-copied-files` 複製出檔案 | [l1_wl_app_to_nautilus](images/l1_wl_app_to_nautilus.png) |
| app 在同一資料夾複製貼上 | 通過；產生 `報告 1_1.txt`（KeepBoth 命名） | 同上 |
| Nautilus 剪下 → app 貼上（Ctrl+V） | 通過；app 讀到 `text/plain;charset=utf-8`、`text/uri-list`、`x-special/gnome-copied-files`，檔案從 Nautilus 資料夾移走 | [l1_wl_nautilus_cut_to_app](images/l1_wl_nautilus_cut_to_app.png) |
| app 拖曳 → Nautilus | 通過；Nautilus 收到檔案（複製） | [l1_wl_app_drag_to_nautilus](images/l1_wl_app_drag_to_nautilus.png) |
| Nautilus 拖曳 → app | 修正後通過（原本 effect 一律 None 被拒收，見 fork 修正）；同名衝突走 KeepBoth 產生 `from_nautilus_1.txt` | [l1_wl_nautilus_drag_to_app](images/l1_wl_nautilus_drag_to_app.png) |
| app 刪除（Delete）→ Nautilus 垃圾桶看得到 | 通過；`.trashinfo` 的 `Path=` 百分比編碼、`DeletionDate` 正確，Nautilus 垃圾桶列出原檔名 | [l1_wl_app_delete_in_nautilus_trash](images/l1_wl_app_delete_in_nautilus_trash.png) |
| 在 Nautilus「從垃圾桶還原」 | 通過；檔案回到原資料夾，app 的監看即時顯示 | [l1_wl_nautilus_restore](images/l1_wl_nautilus_restore.png) |
| Nautilus 丟進垃圾桶的項目 | 出現在 `$XDG_DATA_HOME/Trash`，app 的垃圾桶命名空間可列出 | — |
| 大檔複製進度與取消（6 GB） | 通過；傳輸中心顯示速度（約 820 MB/s）與百分比，按「Cancel」後顯示 Cancelled，目的端不留暫存檔 | [進度](images/l1_wl_large_copy_progress.png)、[取消後](images/l1_wl_cancel_after.png) |
| 協定層取消（自動測試） | `cancel_command_stops_a_large_copy`：2 GiB 複製中送 `ExplorerCommand::Cancel`，回 `Cancelled`、目的資料夾為空 | — |

## 結果（X11）
- 隔離的 headless GNOME Shell 無法啟動 Xwayland（`Error starting X11 services: … org.freedesktop.systemd1 exited with status 1`，私有 D-Bus 上沒有 systemd user 實例），所以 app＋Nautilus 的 X11 組合沒在 headless 內跑。
- X11 路徑另外在實際桌面（Xwayland `:0`）用 GPUI 探針驗證過：自訂 MIME 寫入／讀取（TARGETS 正確列出）、XDND v5 對外拖曳（Enter/Position/Drop/Finished）、放到自己視窗收到檔案。這部分與 app 共用同一套 `DesktopTransfer` 實作，差別只在 gpui_linux 後端。
- 拖入（Nautilus → app）在 X11 走同一個 `inbound_drop_paths`，修正同時套用。

## 已知限制／後續
- 同檔案系統拖放原本一律變成「複製」：`explorer_model::default_filesystem_drop_effect` 只認得 Windows 磁碟代號。已在 Unix 改比對 `st_dev`（來源不跟隨 symlink、目的為資料夾本身），同檔案系統預設「移動」、不同則「複製」，並加上單元測試。這個修正是在 GUI 驗收之後才加入的，所以 GUI 截圖裡仍是「複製」。
- 拖放時的 Ctrl／Shift 修飾鍵目前不會改變效果（Linux 拖放事件沒有帶修飾鍵狀態）。
- 從系統剪貼簿貼上「剪下」的項目時，傳輸中心的標籤顯示「Copy | Copy 0 items」：標籤是 UI 在讀到剪貼簿之前就產生的。檔案實際上是被移動，數量也正確，只有標籤錯。這需要 UI（L3）依 `OperationProgress` 更新標籤。
- `copy_file_range` 在 ext4 上不保留稀疏檔的空洞（6 GB 稀疏檔複製後實際佔用 6 GB），與 `cp` 預設的 `--sparse=auto` 不同。之後可改用 `SEEK_DATA`／`SEEK_HOLE` 略過空洞。
- 驗收中 app 記錄過一次「directory watcher could not start: Too many open files」：使用者的 inotify instance 已用到 124/128（`fs.inotify.max_user_instances`，整台機器共用），不是本 app 的 fd 洩漏（app 只開 45 個 fd、1 個 inotify）。L0 的監看可以考慮共用同一個 inotify instance。
- 舊版 build 在 Nautilus 拖入被拒之後，有一次 app 收不到鍵盤事件；換新 build 後，連續做外拖、拖入都沒再發生，所以沒有再追。
- 衝突處理沒有對話框：`Prompt` 對資料夾一律合併、對檔案一律保留兩者（`NonDestructiveResolver`），見 L1_DECISIONS。
- xattr／ACL 不會被複製；FIFO 與裝置檔會回「不支援」錯誤。
