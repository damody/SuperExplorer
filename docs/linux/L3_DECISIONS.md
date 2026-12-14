# L3 決策記錄（命名空間、掛載、搜尋、資料夾大小、鎖定行程、內容、主題）

## 程式位置
- 新 crate `crates/explorer-linux-system`：純 Linux 系統層（procfs/sysfs/XDG/D-Bus），不依賴 GPUI。
  不放進 `explorer-shell-linux`，是為了與 L0 同時進行時不搶同一個 crate 的 `Cargo.toml`/`lib.rs`；
  shell 服務與 explorer-app 都依賴它。整個 crate 以 `#![cfg(target_os = "linux")]` 包住，Windows 編譯為空 crate。

## 各模組
| 模組 | 內容 | 決策 |
|---|---|---|
| `xdg_dirs` | `user-dirs.dirs` 解析 | 值等於 `$HOME` 視為停用（規格）；`shell:Downloads` 等 Windows parsing name 對應到 XDG 目錄，讓共用導覽樹與舊工作階段可直接用。 |
| `bookmarks` | GTK bookmarks | 只匯入 `file://`（含 `file://localhost`）；sftp/smb 等由遠端 provider 自己的導覽項目負責。 |
| `mounts` | `/proc/self/mountinfo`＋`statvfs`＋sysfs | 可見規則仿 GIO：`/`、`/media`、`/run/media`、`/mnt`、家目錄下非隱藏掛載、其餘非系統路徑的區塊裝置或網路 FS。tmpfs 只有放在 `/media`、`/mnt` 才顯示（方便無實體裝置時驗證）。同一路徑多次掛載只留最上層；同一區塊裝置只列一次，子目錄 bind mount 不列。`statvfs` 在輔助執行緒做並設逾時，網路掛載掛死不會卡住呼叫端。 |
| `udisks` | 卸載／退出 | 先 UDisks2（`Manager.ResolveDevice` → `Filesystem.Unmount`；退出時 loop 裝置用 `Loop.Delete`，可退出媒體用 `Drive.Eject`，否則 `Drive.PowerOff`），失敗依序回退 `udisksctl unmount`、`gio mount -u`、`fusermount3/fusermount -u`（FUSE）、`umount`。 |
| `namespace` | `shell:` → Linux 位置、「此電腦」列 | 此電腦 = 存在的 XDG 目錄 ＋ 可見掛載（帶 `DriveMetadata` 容量條）；`shell:Libraries`、圖庫、OneDrive 等回 `Unsupported`。 |
| `search` | 搜尋引擎可用性、plocate | Linux 上 Everything、MFT 一律不可用；檔案列舉沿用 `explorer_search::search_filesystem`（遞迴時跳過 `/proc` `/sys` `/dev` `/run`，但明確以它們為根時照走）。plocate 只用來縮小候選，每筆再 `lstat`＋套用同一套查詢語意（`matches_path`），過期索引不會產生假結果；查詢沒有必然出現的檔名片段（例如只有 `size:`、OR、NOT）時回 `NotApplicable`，由呼叫端改用列舉。 |
| `folder_size` | 資料夾大小／檔案數／資料夾數 | 取代 MFT service：行程內共用索引（`FolderSizeIndex::shared()`，多視窗同一份），每個掃過的目錄記直接統計與子目錄，聚合值由下往上 memo；每個目錄一個 inotify watch（預算 = `max_user_watches/4`），事件只讓該目錄與祖先失效，重查時只掃髒目錄。超過預算的目錄 30 秒後重掃。語意對齊 MFT：不跨檔案系統、symlink 算檔案不跟隨、配置大小 = `st_blocks*512`。不寫 sqlite：Linux 沒有 USN journal，重開後無法驗證快取，持久化只會給出無法保證的數字。 |
| `lock_owners` | `/proc/*/fd`、`maps`、`cwd`、`root`、`exe` | `LockOwnerIdentity::creation_time_100ns` 在 Linux 放 `/proc/<pid>/stat` 第 22 欄 starttime（clock ticks），與 pid 一起防止 pid 重用。關閉前重新驗證身分；SIGTERM 等 5 秒，再 SIGKILL 等 2 秒。自己行程、pid 1、root 行程、他人行程不可關閉。 |
| `permissions` | 擁有者/群組/rwx、chmod、chgrp、symlink | 只提供本人可做的：擁有者或 root 才能 chmod；群組只能改成自己所屬群組；改擁有者需 root，不提供。 |
| `theme` | 深淺色 | 先讀 portal `org.freedesktop.appearance color-scheme`（`ReadOne`，回退 `Read`），portal 無偏好時用 gsettings `color-scheme`，再看 `gtk-theme` 是否 `-dark`。gpui_linux 本身已監聽 portal 變更，app 只在 portal 給「無偏好」時用這個做補充。 |

## explorer-search 的跨平台修正
- `LazyIndex::cached_entries` 的子路徑前綴寫死 `\`，Linux 上兩個測試失敗；改成 `std::path::MAIN_SEPARATOR`（Windows 結果不變）。

## 第二階段接線決策

- **Navigate 命名空間根**（`explorer-shell-linux/src/mounts.rs`）：`fs_enum::navigate` 開頭先問
  `mounts::navigate_namespace`。`shell:MyComputerFolder` 列出 XDG 資料夾＋可見掛載（含容量）；該分頁登記到
  mountinfo `POLLPRI` 監看，掛載表一變就送 `DirectoryDelta::Overflow` 讓 UI 重新整理（插拔隨身碟即時反映）。
  `shell:Downloads` 等轉成對應的 XDG 路徑再列舉；`shell:Libraries`、圖庫等回「這個位置在 Linux 上不提供」；
  `shell:RecycleBinFolder` 交 L1。標題依 `LC_ALL`/`LC_MESSAGES`/`LANG` 選 Fluent 語系（服務端拿不到 UI 語系設定）。
- **搜尋引擎**：不新增 `SearchEnginePreference` 變體（會牽動 Windows 的設定序列化與窮舉 match）。Linux 上
  「Everything」那一格由 plocate 承擔，設定視窗在 Linux 顯示為「plocate 索引」；沒裝 plocate 或資料庫時停用並說明。
  MFT 在 Linux 顯示「MFT 索引只存在於 Windows 的 NTFS 磁碟區」。plocate 結果以 `SearchBackend::LocalIndex` 回報。
- **StartSearch / DiscoverLockOwners / CloseLockOwners** 加入 `dispatch::runs_on_worker`，在 request 執行緒跑。
- **資料夾大小**：`platform/linux/mft_query.rs` 的 `query_folders_batch` 改用 `FolderSizeIndex::shared()`，
  `directory_count` 加 1（MFT 聚合含資料夾本身，UI 會減 1）。讀不到的子資料夾當作 `du` 以一般使用者執行的結果，
  回報為精確值（`partial=false`）；若標 partial，UI 會重試後改走同樣讀不到的遞迴掃描，最後什麼都不顯示。
  狀態列在 Linux 顯示「Folder size: inotify index」。
- **主題**：gpui_linux 已直接追 portal `color-scheme`。portal 回「無偏好」時（非 GNOME 桌面、portal 缺席）由
  app 背景執行緒每 3 秒讀 `theme::detect()`（gsettings `color-scheme`、`gtk-theme` 名稱）寫入
  `explorer_ui::theme::set_platform_dark_hint`，`windows_dark_from_appearance` 取「GPUI 深色 或 平台提示」。
  Windows 不設這個提示，行為不變。高對比：portal `contrast`=1 或 gsettings `a11y.interface high-contrast`
  → 套 Windows「高對比黑／白」配色。
- **快速存取首次匯入**：`snapshot_windows_explorer_pinned_folders` 在 Linux 匯入 GTK bookmarks（仍存在的資料夾）。
- **導覽窗格**：不改 Windows 的樹建構；Linux 對同一棵樹做後處理（`navigation_pane_linux.rs`）：拿掉圖庫、OneDrive、
  媒體櫃、網路、WSL、磁碟代號列；桌面／下載…改指 XDG 路徑（停用或不存在就不列）；「此電腦」下加每個掛載點
  （`/` 顯示「檔案系統」）。掛載資訊 2 秒快取、不做 `statvfs`（死掉的網路掛載不會卡住繪製）。
- **退出**：可卸載的掛載列右側顯示 ⏏；點擊 → `ExplorerAction::EjectNavigationMount` → 背景執行
  `udisks::unmount(Eject)`，結果用狀態提示顯示。所有 UDisks2 呼叫帶 `auth.no_user_interaction=true`、
  `udisksctl` 帶 `--no-user-interaction`、外部指令 20 秒逾時：檔案管理員的卸載永遠不跳 polkit 密碼視窗，
  需要授權時直接失敗並顯示原因。卸載成功後的退出／斷電／刪 loop 為盡力而為，失敗不影響「已可安全移除」。
- **內容視窗**：Linux 沒有 Shell 屬性頁，本機單一項目的「內容」改開既有的 POSIX 權限視窗（原本給 SFTP/ADB 用），
  rwx 勾選經 `FileOperationKind::SetUnixMode`（L1 的檔案操作）套用；另顯示擁有者、群組、symlink 目標
  （目標不存在標示「不存在」）、非擁有者時提示「只有擁有者可以變更這些權限」。
