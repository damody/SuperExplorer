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
