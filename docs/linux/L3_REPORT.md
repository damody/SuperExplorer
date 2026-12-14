# L3 完成報告：命名空間、掛載、搜尋、資料夾大小、鎖定行程、內容、主題

計畫見 [`docs/UBUNTU_SUPPORT_PLAN.md`](../UBUNTU_SUPPORT_PLAN.md) 第 4 節 L3；設計決策見 [`L3_DECISIONS.md`](L3_DECISIONS.md)。
驗證機器：Ubuntu 24.04（GNOME 46），Rust 1.98.1。

## 1. 交付內容

| 項目 | 位置 | 狀態 |
|---|---|---|
| Linux 系統層（XDG、GTK bookmarks、mountinfo＋statvfs＋sysfs、UDisks2、plocate、資料夾大小索引、/proc 鎖定行程、權限、portal 主題） | `crates/explorer-linux-system`（新 crate，34 個單元測試） | ✅ |
| Navigate：此電腦（XDG 資料夾＋掛載，掛載變更自動重新整理）、`shell:Downloads` 等 | `explorer-shell-linux/src/mounts.rs` | ✅ |
| StartSearch：檔案列舉、可選 plocate；MFT/Everything 在 Linux 停用並說明 | `explorer-shell-linux/src/search.rs`、`explorer-search`（跳過 /proc /sys /dev /run） | ✅ |
| DiscoverLockOwners / CloseLockOwners | `explorer-shell-linux/src/lock_owners.rs` | ✅（服務層；GUI 入口待 L2 右鍵選單） |
| 資料夾大小／File Count／Folder Count | `explorer-app/src/platform/linux/mft_query.rs` → `FolderSizeIndex::shared()` | ✅ |
| 系統主題（portal＋gsettings 後備、高對比） | `explorer-app/src/platform/linux/system_theme.rs`、`explorer-ui/src/theme.rs` | ✅ |
| 快速存取首次匯入 GTK bookmarks | `explorer-app/src/platform/linux/shell.rs` | ✅ |
| 導覽窗格 Linux 版、掛載列 ⏏ 退出 | `explorer-ui/src/navigation_pane_linux.rs`、`chrome.rs`、`lib.rs` | ✅ |
| 搜尋引擎設定的 Linux 標籤 | `explorer-ui/src/chrome.rs` | ✅ |
| 內容視窗：擁有者／群組／rwx／symlink 目標 | `explorer-ui/src/remote_properties_window.rs`、`state.rs`、`lib.rs` | ✅ 顯示與勾選；套用 chmod 需 L1 接上 `ExecuteFileOperation` |
| 新字串 12 個 × 20 語系 | `crates/explorer-i18n/locales/*` | ✅（`catalog_complete` 通過） |

## 2. 測試

| 命令 | 結果 |
|---|---|
| `cargo test -p explorer-linux-system` | ✅ 34 passed（含真實 `tail -f` 行程的鎖定偵測與 SIGTERM 關閉、inotify 增量失效、mountinfo/sysfs 假樹、fake plocate） |
| `cargo test -p explorer-shell-linux` | ✅ 9＋5 passed（`tests/l3_service.rs`：此電腦列出 `/` 含容量、Windows 專屬位置回失敗、列舉搜尋、MFT 偏好回退列舉、鎖定行程發現＋關閉） |
| `cargo test -p explorer-search` | ✅ 23 passed（修好 2 個原本在 Linux 失敗的 LazyIndex 測試） |
| `cargo test -p explorer-i18n` | ✅ |
| `cargo test -p explorer-ui -p explorer-app` | ✅ explorer-ui 631 passed、explorer-app 132 passed（另有既有的 ignore）。4＋1 個驗證 Windows 導覽樹的既有測試改呼叫平台中立的 `shared_navigation_items`，在 Linux 上仍檢查 Windows 樹的契約 |
| `cargo clippy --no-deps`（本線改動行） | ✅ 0 個診斷（`explorer-linux-system` 全 crate 0 warning） |
| `cargo check -p explorer-ui -p explorer-app --all-targets` | ✅ |

## 3. 實機驗收（Wayland，隔離的 headless GNOME Shell）

做法沿用 L0：`dbus-run-session` 裡起 `gnome-shell --headless --wayland --virtual-monitor 1600x1000`，
`org.gnome.Shell.Screenshot` 截圖、`org.gnome.Mutter.RemoteDesktop` 注入滑鼠鍵盤。另外把
`XDG_CONFIG_HOME` 指到暫存目錄，讓隔離 session 的 dconf 是私有的——切換深淺色只改暫存設定，
使用者桌面的 `color-scheme` 全程保持 `'default'`（有核對）。

| 驗收項目 | 截圖 | 結果 |
|---|---|---|
| 導覽窗格：首頁、快速存取、桌面／下載…（XDG 路徑）、此電腦 → 檔案系統、`/data`；沒有圖庫/OneDrive/媒體櫃/網路 | `images/l3_home_folder_sizes.png` | ✅ |
| 資料夾大小／檔案數／資料夾數（家目錄 34 個資料夾，首次 6.3 秒） | `images/l3_home_folder_sizes.png` | ✅ |
| 此電腦：裝置與磁碟（總大小、可用空間）＋XDG 資料夾 | `images/l3_this_pc_mounts.png` | ✅ |
| 插入裝置：`udisksctl loop-setup` 64 MB vfat 映像（標籤 L3TEST），開著的「此電腦」分頁自動出現 L3TEST | `images/l3_this_pc_mounts.png` | ✅ |
| 導覽窗格出現 L3TEST 與 ⏏ | `images/l3_nav_mount_eject_button.png` | ✅ |
| 按 ⏏：UDisks2 卸載，提示「L3TEST was ejected and can be removed safely.」，列表與導覽窗格移除該項 | `images/l3_eject_done.png` | ✅ |
| 子資料夾內新增 2 MB＋1 個資料夾後按重新整理：`build` 2.9 MB→4.8 MB、檔案 1→2、資料夾 0→1，該批 0 ms（只重掃髒目錄） | `images/l3_folder_size_refresh.png` | ✅ |
| 搜尋 `port`：4 筆（資料夾、symlink、.md、子資料夾內 .txt） | `images/l3_search_enumeration.png` | ✅（遠端注入的前兩個字元在焦點切換前遺失，實際查詢是 `port`） |
| Alt+Enter 內容：擁有者、群組、權限 0640、rwx 勾選（改成 0644 即時反映） | `images/l3_properties_permissions.png` | ✅ 顯示；按確定後由 `ExecuteFileOperation` 執行，master 上 L1 還是 stub（回「planned for L1」），L1 接上後即生效 |
| 深色：隔離 session 設 `prefer-dark` → 視窗轉深色；設回 `default` → 轉回淺色 | `images/l3_theme_dark.png`、`images/l3_theme_light.png` | ✅ |
| 鎖定行程 | — | GUI 入口（右鍵「關閉使用中的程式」、擴充欄位選單）走 L2 的右鍵/彈出選單，目前 Linux 仍未支援；以 `tests/l3_service.rs` 透過 `LinuxShellService` 驗證：真實 `tail -f` 被找到、`can_close`、SIGTERM 關閉回 `Closed` |

## 4. 驗收時修掉的問題

1. **卸載後的退出步驟會要求互動式授權**：UDisks2 `Loop.Delete` 對 `udisksctl loop-setup` 建立的 loop
   需要授權（`NotAuthorizedCanObtain`）。第一版沒帶 `auth.no_user_interaction`，呼叫會等待桌面的 polkit 代理
   （可能在使用者的實體桌面跳出密碼視窗，約 1 分鐘後我結束了自己的 app 行程，請求隨之取消）。已改為所有
   UDisks2 呼叫都不互動、`udisksctl` 加 `--no-user-interaction`、外部指令 20 秒逾時；卸載成功後退出步驟失敗只記錄，
   不影響「可安全移除」的結果。
2. **資料夾大小索引死鎖**：持有狀態鎖時呼叫 `watcher.watch()`，而 inotify 執行緒的 callback 正在等同一把鎖
   （`read_dir` 會觸發 IN_OPEN）。改成先登記 watch（不持鎖）再掃描，掃描期間的變更記為 dirty。
3. 內容視窗多了三列後確定/取消按鈕被擠出視窗：Linux 上視窗高度改 760。
4. 狀態列在 Linux 顯示「Folder size: inotify index」而不是「MFT service」。

## 5. 已知限制與交接

- **鎖定行程、內容視窗的 chmod 套用**分別等 L2（右鍵／彈出選單）與 L1（`ExecuteFileOperation`）接上；
  本線的服務與函式庫都已就緒並有測試。
- 資料夾大小快取只在記憶體：Linux 沒有 USN journal，重開 app 後無法證明舊數字仍正確，所以不寫 sqlite。
  inotify watch 預算為 `max_user_watches/4`（本機 16384）；超過預算的目錄 30 秒後重掃。
- 和 Windows 一樣，資料夾大小欄在使用者重新整理時才重新查詢；差別只在 Linux 由 inotify 保證重查只掃變動的目錄。
- plocate 在本機未安裝（無 `/var/lib/plocate/plocate.db`），設定中該選項顯示停用與原因；plocate 路徑以假 plocate
  腳本的單元測試驗證。
- 「此電腦」與標題的語系取自 `LANG`（服務端拿不到 UI 語系偏好）；導覽窗格的「檔案系統」依 UI 語系。
- 視窗「最大化」按鈕在 headless mutter 下沒有反應（L0 範圍，未追查）。
