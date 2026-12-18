# Linux（Ubuntu）交接

計畫：[`docs/UBUNTU_SUPPORT_PLAN.md`](../UBUNTU_SUPPORT_PLAN.md)。各線報告：[L0](L0_DONE.md)、[L1](L1_REPORT.md)（決策 [L1_DECISIONS](L1_DECISIONS.md)）、
[L2](L2_REPORT.md)、[L3](L3_REPORT.md)（決策 [L3_DECISIONS](L3_DECISIONS.md)）、[L4](L4_REPORT.md)。這份是 L5（整合驗收與收尾）的結果。

驗證機器：Ubuntu 24.04（GNOME 46、mutter 46.2）、x86_64、AMD Radeon 610M（Vulkan/RADV）、Rust 1.100.1。
GUI 驗收都在隔離的 headless GNOME Shell（`dbus-run-session`＋`gnome-shell --headless --wayland --virtual-monitor 1600x1000`，
私有 `XDG_*` 目錄）裡做，不碰使用者桌面；X11 用同一個 shell 裡的 rootful `Xwayland :91`＋fcitx5（XIM），輸入用 xdotool。

## 1. 功能狀態

狀態：✅ 實機驗過、🟡 部分（見備註）、⛔ 不適用。截圖都在 `docs/linux/images/`。

| 功能 | 狀態 | 證據／備註 |
|---|---|---|
| 編譯、開窗（Wayland／X11）、分頁、排序、開檔 | ✅ | L0；`input_wl_*`、`input_x11_*` |
| 網址列：POSIX 路徑、`~`、`file://`、`sftp://` | ✅ | L0；L5 `l5_sftp_*` |
| 輸入法：Wayland（text-input-v3）、X11（XIM） | ✅ | L0 `input_*_ime_*`；L5 候選窗跟著游標 `l5_x11_ime_candidate_at_caret`、`l5_x11_ime_follows_caret` |
| 檔案操作、衝突、取消、復原日誌、傳輸中心 | ✅ | L1 |
| 垃圾桶（freedesktop）：刪除、Nautilus 看得到並可還原 | ✅ | L1（Wayland）；L5（X11）`l5_x11_delete_in_nautilus_trash`、`l5_x11_nautilus_restore` |
| 剪貼簿與 Nautilus 互通 | ✅ | L1（Wayland）；L5（X11）`l5_x11_app_to_nautilus_copy`（反方向 `from_nautilus.txt` 貼進 app） |
| 拖放與 Nautilus 互通 | ✅ | L1（Wayland）；L5（X11）`l5_x11_app_drag_to_nautilus`、`l5_x11_nautilus_drag_to_app`（同檔案系統預設移動） |
| 圖示（icon theme）、縮圖（PNG/JPEG/SVG）、預覽（圖片、純文字） | ✅ | L2；PDF 縮圖本機 evince-thumbnailer 壞掉，回退圖示 |
| 預覽窗格不再顯示「extension service unavailable」 | ✅ | L5 `l5_preview_no_broker_warning` |
| 右鍵選單（GPUI 自繪）、開啟方式、在終端機開啟、壓縮／解壓 | ✅ | L2 |
| 命令列下拉選單：檢視、排序、擴充 | ✅ | L5 `l5_view_menu`、`l5_x11_sort_menu`、`l5_extensions_menu` |
| 詳細資料欄標題右鍵（自動調寬、顯示欄位） | ✅ | L5 `l5_details_column_menu` |
| 此電腦、XDG 目錄、GTK 書籤、掛載、退出（UDisks2） | ✅ | L3 |
| 搜尋（列舉、plocate） | 🟡 | L3；本機沒有 plocate 資料庫，plocate 只有單元測試 |
| 資料夾大小、File／Folder Count（inotify 索引） | ✅ | L3 |
| 鎖定行程欄＋右鍵「關閉所有鎖定的程序」 | ✅ | L5 `l5_lock_owner_column`、`l5_close_lock_owners_menu`（關閉後狀態列「The applications using the selected items were closed.」） |
| 內容（POSIX 權限 chmod） | ✅ | L2／L3 |
| 系統主題（portal） | ✅ | L3 |
| 擴充：`.so`、Lua、sealed 套件、8 個官方外掛 | ✅ | L4；L5 從 UI 驗 Size Map `l5_size_map`、Lua 批次建資料夾 `l5_lua_bulk_folders` |
| 7-Zip 虛擬資料夾（7zz／7z／bsdtar） | ✅ | L4 |
| ADB | ✅ | L4（實機） |
| SFTP：網址列 → zenity 登入 → 瀏覽 | ✅ | L5 `l5_sftp_login_dialog`、`l5_sftp_login_filled`、`l5_sftp_browse` |
| FTP、Google Drive | 🟡 | 程式在，沒有本機伺服器，未實機 |
| Windows Shell 擴充（IContextMenu、預覽處理常式、縮圖處理常式） | ⛔ | Linux 沒有對應物；broker 在 Linux 不啟用 |
| MFT／USN journal、Everything | ⛔ | 以 inotify 索引、plocate 取代 |
| 打包：`.deb`、tarball、`.desktop`、圖示 | ✅ | L4；L5 重新產生並檢查，見第 4 節 |

完整的逐項對照見 [`docs/PARITY_MATRIX.md`](../PARITY_MATRIX.md) 新增的 Linux 欄。

## 2. L5 修正

| 問題 | 原因 | 修正 |
|---|---|---|
| 檢視／排序／擴充下拉選單打開就消失；網址列在 headless 打不了字 | render 每個影格只要視窗不是作用中就關選單、取消網址列編輯。headless mutter 不會 activate 視窗，所以開了就關 | 改成只在 active→inactive 那一刻做這些「失焦處理」（`window_was_active`）。真的失焦時行為與 Windows 相同 |
| 詳細資料欄標題右鍵沒反應 | app 在所有平台都掛 Win32 原生 popup 的 observer，Linux 版回 Unsupported | observer 只在 Windows 掛；Linux 用 explorer-ui 既有的 GPUI 欄位選單 |
| 預覽窗格底部「The extension service is unavailable.」 | broker 是 Windows 的 `explorer-extension-broker.exe`，Linux 找不到就報不可用 | broker 只隔離 Windows Shell 擴充，非 Windows 平台把 broker 狀態視為正常 |
| 鎖定行程沒有 GUI 入口 | — | Linux 右鍵選單加「關閉所有鎖定的程序」，出現條件同 Windows（鎖定行程欄回報有擁有者） |
| 鎖定行程欄整欄空白 | 每個項目各掃一次 `/proc`（29 個項目就 29 次），超過外掛的 5 秒期限 | `lock_owners::discover_each` 一次掃完並歸屬到每個項目；之後的逐檔查詢讀 2 秒內的結果 |
| X11 輸入法候選窗在視窗左下角 | gpui_elements 的可編輯文字從不呼叫 `invalidate_character_coordinates`，XIM 收不到 SpotLocation；另外游標在行尾（全選後）時 `bounds_for_range` 回 None | gpui-ce `cc31db5c74`（fork 分支 `fix/ime-caret-position`，已併入 main） |

## 3. 效能與資源

量測都用 `.deb` 解出來的 release 執行檔（`/usr/bin/superexplorer`），在 headless GNOME Shell（Wayland）裡跑；10 萬個空檔案的資料夾。
基準文件：[`docs/LARGE_DIRECTORY_PERFORMANCE_BASELINE.md`](../LARGE_DIRECTORY_PERFORMANCE_BASELINE.md)。

| 項目 | Linux 結果 | 基準／目標 |
|---|---|---|
| 服務層列舉 10 萬筆（`explorer-shell-linux` example `navigate_timing`，release，熱快取） | 第一批約 1 ms，terminal 237–271 ms | Windows 參考 provider 5,922 ms |
| app 首屏（first viewport） | 17 ms（啟動即開該資料夾）；從其他資料夾用網址列導覽 75 ms | 第一批可立即顯示 |
| app 載完（terminal），不含 Code lines 外掛 | L5：**19.0 s**；修正後 **0.45 s**（見下方「全量載入修正」） | 基準文件沒有全量載入目標 |
| app 載完，含預設 8 個外掛（Code lines／tokei 啟用） | L5：**65–101 s**，期間 3 個執行緒滿載；修正後 **0.74 s** | 同上 |
| 不載任何外掛（直接跑 `target/release`） | 326 ms | — |
| 虛擬捲動 benchmark（`measures_large_directory_virtual_scroll_percentiles`，release） | 10,000 樣本：p50 0.00002 ms、p95 0.00003 ms、最大 0.0018 ms；輸入 p95 0.00002 ms（Windows 開發機：p95 0.0001 ms、最大 0.0061 ms） | p95 ≤ 16.7 ms、≤ 250 個實體列、輸入 p95 ≤ 50 ms |
| 閒置 CPU（demo 資料夾，60 s） | 0.8 % | — |
| 閒置 CPU（10 萬筆載完後，不含 tokei，30 s） | 1 % | — |
| 記憶體 VmRSS | demo 資料夾約 232 MB（HWM 237 MB）；10 萬筆不含 tokei 512 MB；含 tokei 約 700 MB | — |
| 執行緒數 | 74–82 | — |

![10 萬筆載完](images/l5_big100k_loaded.png)

**發現（跨平台共用程式，不是 Linux 才有）**：首屏和捲動都快，但「全部載完」被 UI 的 render 路徑拖慢。

- 服務層只要約 250 ms，但列舉以每批 64 筆送出（基準文件第 40 行）。每次 render 的
  `SubmitDetailsColumns`（`crates/explorer-ui/src/lib.rs` 的 `submit_folder_size_requests`／`submit_code_lines_requests`／`submit_size_map_requests`）
  都走過整份清單，10 萬筆時每次 20 ms（不含 tokei）到 93 ms（含 tokei），超過 4 ms 預算，於是 terminal 拖到 19 s。
- Code lines（tokei）外掛的 `visible_entries_only()` 是 `false`，會對全部 10 萬個檔案計算，欄位沒顯示也照算。結果陸續回來，每筆都觸發 render，
  主執行緒跟 2 個 worker 執行緒滿載 1–2 分鐘。gdb 抽樣的熱點：`process_code_lines_batch`（`from_utf8_lossy`、`encode_cache_value` 的 JSON 序列化、
  `is_canonical_structured_json` 驗證），以及主執行緒 `ExplorerWindowState::apply_event` 裡 `Arc::make_mut` 複製整份 `Vec<FileEntry>`
  （`CodeLinesVisuals::hydrated_entries` 持有強參照，`crates/explorer-ui/src/code_lines_column.rs:197`）。
- 這些都在 Windows 共用的程式裡，改了會影響 Windows 行為，所以 L5 不改，另開後續工作處理（見下方第 7 節）。

**全量載入修正（後續工作 1，已完成）**：同一個 10 萬筆資料夾，release（`cargo build --release -p explorer-app`，LTO thin），
headless GNOME Shell（Wayland），8 個外掛從 L5 的 `.deb` 解包目錄載入，啟動即開該資料夾；每格一次量測，terminal 取
「Explorer request reached terminal event」的 `terminal_micros`，CPU 是行程從啟動到 terminal 後 5 秒的 utime+stime。

| 情境 | 修正前（master 68fc12c） | 修正後 |
|---|---|---|
| 含 Code lines，冷快取（新的設定目錄，tokei 全部要算） | terminal **98.4 s**，CPU 316 s，`SubmitDetailsColumns` 超預算 325 次，VmHWM 730 MB | terminal **0.74 s**，CPU 14 s，超預算 9 次，VmHWM 681 MB |
| 含 Code lines，熱快取（同一設定目錄第二次開） | **88.6 s**，CPU 279 s，超預算 251 次 | **0.78 s**，CPU 15 s，超預算 9 次 |
| 停用兩個 Code lines 外掛（rust／lua tokei） | **23.9 s**，CPU 30 s，超預算 232 次，VmHWM 544 MB | **0.45 s**，CPU 2.4 s，超預算 0 次，VmHWM 480 MB |

修正內容（行為不變，只改工作量；各自有單元測試鎖住語意）：

1. `explorer-app` `ApplicationCodeLinesRuntimeV1::submit_code_lines_requests`：佇列去重原本是 `queued.iter().any(...)`，
   worker 一次拿走整個佇列、算的時候 UI 每批都往裡加，10 萬筆時變成平方級（gdb 抽樣 40 次有 23 次在這裡的 `memcmp`）。
   改成佇列旁邊放一個 `(item_id, path)` 的 `HashSet`（`QueuedCodeLinesRequestsV1`，跟佇列一起被拿走或清掉）。**這是最主要的一項。**
2. `explorer-ui` `submit_folder_size_requests`／`submit_code_lines_requests`：用 `SnapshotScanCursor` 只走上次之後新增的列。
   清單有改寫（列被更新、移除、重排）、換了分頁／generation／刪除中項目／欄位設定、或已送出的請求集合變小（重試、取消、重新整理）時，
   就從頭走一次。Code lines 的資料夾列每次都走，因為它們的准入狀態跟著資料夾大小結果變。`explorer-model` 的 `DirectorySnapshot`
   為此多了 `append_mark()`／`appended_since()`（每個 clone 有自己的 lineage，避免還原或替換的副本接續別人的進度）。
3. `CodeLinesColumnVisuals::hydrated_entries` 改成 `Weak`，不再讓每批 `Arc::make_mut` 複製整份 `Vec<FileEntry>`；hydrate 改走
   item cache 與清單中較小的一邊。
4. Code lines 這種「整份清單都要算」的欄，欄位隱藏且沒有用它排序時不送請求；重新顯示時從頭補送。
   （欄位顯示時仍然對全部檔案計算，排序需要完整的值；可見列專用的 lock-owner 欄不受影響。）

修正後 terminal 之後 tokei 仍在背景算完全部檔案，主執行緒抽樣 40 次有 24 次在事件迴圈等待（修正前幾乎都在 render）。

## 4. `.deb`

`cargo xtask`（L2）產生 `superexplorer_0.1.0-1_amd64.deb`：17.7 MB（tar 包 28.5 MB），`Installed-Size: 64635`。

- **Depends**：`libc6`、`libssl3t64`、`libxcb1`、`libxkbcommon-x11-0`、`libxkbcommon0`、`xdg-utils`
- **Recommends**：`gnome-keyring | kwalletmanager`、`adb`、`7zip | p7zip-full`；**Suggests**：`plocate`
- 49 個項目：
  - `/usr/bin/superexplorer`（52.9 MB，已 strip）
  - `/usr/lib/superexplorer/plugins/` 8 個 `.sepack`：lua-bulk-folder-generator、lua-tokei-code-lines-column、rust-7z-virtual-folder、
    rust-exif-rename-command、rust-folder-size-map-view、rust-folder-size-visual-column、rust-lock-owner-column、rust-tokei-code-lines-column
  - `.desktop`、AppStream metainfo、hicolor 圖示 16–512、`/usr/share/doc/superexplorer/`（README、copyright）
- 驗收的 GUI 量測都直接跑解出來的 `usr/bin/superexplorer`（外掛從相對的 `../lib/superexplorer/plugins` 載入）。
- 開發版直接跑 `target/release/SuperExplorer` 也要帶外掛時：`scripts/linux/install-dev-plugins.sh`（建 8 個 `.sepack` 並複製到
  `target/release/plugins/`，可重複執行；`--no-build` 只複製）。之後 `./target/release/SuperExplorer` 啟動就會載入（VERIFY_20261217 §7.6）。

## 5. 已知限制

功能面：

- **衝突沒有對話框**：資料夾一律合併、檔案一律保留兩者（L1_DECISIONS）。
- **拖放不帶修飾鍵**：Ctrl／Shift 不會改變拖放效果；同檔案系統預設移動、不同則複製。
- **剪下後從系統剪貼簿貼上**，傳輸中心標籤顯示「Copy」（檔案確實被移動，只有標籤錯）。
- **稀疏檔**：`copy_file_range` 不保留空洞；xattr／ACL 不複製；FIFO 與裝置檔回「不支援」。
- **資料夾大小快取只在記憶體**（沒有 USN journal 可證明重開後仍正確）；inotify watch 預算是 `max_user_watches/4`。
- **plocate** 需要使用者自己裝並建資料庫；沒有時設定裡顯示停用原因。
- **SFTP 只能連 22 埠**：`SftpAddressInput` 的 authority 不允許 `:`（Windows 一樣）。登入框是 zenity（退回 kdialog），不是 GPUI。
  使用者名稱留空時用網址的 `user@` 或已存設定檔的名稱（對話框寫「empty user name: se」）。後續工作 2 重測：網址 `sftp://se@127.0.0.1`、
  只填密碼，登入成功並存成 `username: "se"`（[截圖](images/perf_sftp_blank_user.png)）。L5 那次失敗是測試注入鍵盤時漏字：RemoteDesktop
  keysym 注入會吃掉點擊後的第一個字（實測 zenity 收到 `e-test`），密碼錯就是「SFTP authentication failed」。產品程式沒問題，
  已把空白名稱的解析抽成 `linux_login::resolve_login`／`parse_forms_output` 並加測試。
- **SFTP／ADB 修改日期欄空白**（fixture 與 adb 列目錄沒給；未與 Windows 對照）。
- **FTP、Google Drive** 沒有本機伺服器，未實機。
- **重複啟動不會把既有視窗拉到前景**（Wayland 限制），開新視窗。
- **`.deb` 不強制設為預設檔案管理員**，只登記 MimeType；README 有 `xdg-mime` 指令。
- **PDF 縮圖**靠系統 thumbnailer；本機 evince-thumbnailer 壞掉，回退圖示。
- **無障礙（AT-SPI）**未驗證；分數縮放（125%／150%）未實機。

測試環境（不是產品問題，但重現驗收時會遇到）：

- headless mutter 不會 activate 視窗；L5 已讓 app 不依賴「視窗是作用中」才能開選單、編輯網址列。
- RemoteDesktop 的 keysym 注入：Alt、Ctrl 修飾鍵與 Escape 常常到不了 GPUI，用 evdev keycode（`Alt+P` = 56+25、`Esc` = 1、`Enter` = 28）。
- rootful Xwayland 在 headless shell 裡偶爾因 `lock_pointer` 參數為 null 而結束（Xwayland 自己的 log），重開即可。
- 本機 inotify instance 已用到 124/128（整台機器共用），app 曾記錄一次「directory watcher could not start」。

## 6. 需要在 Windows 上確認的項目

這台機器無法建置 Windows target（`ring` 需要 MSVC），所以以下改動只在 Linux 編過。各線都把 Windows 程式碼留在
`cfg(windows)` 分支或用執行期旗標分流，但共用檔案有被動到，請在 Windows 上：

1. `cargo check --workspace --all-targets`、`cargo clippy --workspace --all-targets`、`cargo test --workspace`。
2. 特別跑：`cargo test -p explorer-extension-host`（L4 動了 cfg 與 plugin_call_guard）、`-p explorer-ui`（L2／L3／L5 的狀態與 render）、
   `-p explorer-app`、`-p explorer-setup`、`-p explorer-uitest`。
3. 實機看一次：
   - 失焦處理（L5）：開檢視／排序選單、網址列編輯、重新命名時切到別的視窗，選單要關、網址列要取消、重新命名要提交（與以前一樣）。
   - 詳細資料欄標題右鍵仍是原生 Win32 popup（L5 只在 Linux 不掛 observer）。
   - 預覽窗格的 broker 狀態訊息（broker 不在時仍要顯示）。
   - 文字輸入框的 IME 候選窗位置（gpui-ce `cc31db5c74` 讓可編輯文字在游標移動時回報位置；Windows 本來就用拉取式，應無差別）。
   - 右鍵選單、拖放、剪貼簿、垃圾桶都走原本的 Shell 路徑（Linux 版只在 `in_window_local_context_menus` 旗標開啟時用）。
4. 外掛：Windows `.sepack` 的 manifest（`sdk.target`、`plugin/plugin.dll`）格式沒變，舊套件應照常匯入。
5. 請在 Windows 對照 10 萬筆全量載入：同一個 10 萬個空檔案的資料夾，含預設外掛（Code lines 啟用），看 log 的
   「Explorer request reached terminal event」`terminal_micros`。Linux 修正前 88–98 s、修正後 0.74 s（第 3 節「全量載入修正」）；
   這些改動在共用程式（`explorer-model` `navigation.rs`、`explorer-ui` `lib.rs`／`code_lines_column.rs`、`explorer-app` `application.rs`），
   Windows 應有同樣幅度的改善。另外確認：Code lines 欄隱藏時不再計算，重新顯示後數值會補上；開著欄位時數值、排序與以前一樣。

各線動過的共用檔案（perf＝第 3 節「全量載入修正」與 SFTP 測試；不含只在 Linux 編譯的 crate：`explorer-shell-linux`、`explorer-freedesktop`、`explorer-linux-fileops`、
`explorer-linux-system`、`*/platform/linux/*`、`*_unix.rs`；也不含 20 個語系 `.ftl` 新增的字串）：

| crate | 檔案（動過的線） |
|---|---|
| `(workspace)` | `Cargo.toml`（L0 L1 L2 L3） |
| `explorer-app` | `Cargo.toml`（L0 L1 L3 L4）、`src/application.rs`（L0 L1 L2 L4 L5 perf）、`src/archive_service.rs`（L0）、`src/bin/installer_quiesce.rs`（L0）、`src/bin/mft_helper.rs`（L0）、`src/bin/mft_service.rs`（L0）、`src/bin/sftp_credential.rs`（L0）、`src/bookmark_store.rs`（L0）、`src/brokered_service.rs`（L0 L2）、`src/explorer_import.rs`（L0）、`src/folder_size_service.rs`（L0）、`src/lib.rs`（L0）、`src/main.rs`（L0）、`src/mft_focus.rs`（L0）、`src/mft_migration.rs`（L0）、`src/mft_persistence.rs`（L0）、`src/platform/windows/bin_installer_quiesce.rs`（L0）、`src/platform/windows/bin_mft_helper.rs`（L0）、`src/platform/windows/bin_mft_service.rs`（L0）、`src/platform/windows/bin_sftp_credential.rs`（L0）、`src/remote_service.rs`（L0 L4 perf）、`src/session_lifecycle.rs`（L0）、`src/session_store.rs`（L0）、`src/startup.rs`（L0）、`src/startup_failure.rs`（L0）、`tests/extension_platform_architecture.rs`（L0）、`tests/product_identity.rs`（L0） |
| `explorer-automation-win` | `Cargo.toml`（L0）、`src/lib.rs`（L0） |
| `explorer-automation` | `src/process_host.rs`（L0）、`src/runtime.rs`（L0）、`src/summary.rs`（L0）、`src/task.rs`（L0） |
| `explorer-common` | `src/archive.rs`（L0 L4）、`src/diagnostics.rs`（L0）、`src/lib.rs`（L0）、`src/paths.rs`（L0） |
| `explorer-extension-broker` | `Cargo.toml`（L0）、`src/bin/worker.rs`（L0 L4）、`tests/process_boundary.rs`（L0） |
| `explorer-extension-host` | `Cargo.toml`（L0 L4）、`src/contribution_gate.rs`（L4）、`src/dll_loader.rs`（L4）、`src/lib.rs`（L0 L4）、`src/native_lifecycle.rs`（L4）、`src/package_resolver.rs`（L4）、`src/package_source.rs`（L4）、`src/package_validation.rs`（L4）、`src/plugin_call_guard.rs`（L4）、`src/sepack_import.rs`（L4）、`tests/package_lifecycle.rs`（L4） |
| `explorer-extension-protocol` | `Cargo.toml`（L4）、`src/lib.rs`（L4） |
| `explorer-mft` | `src/lib.rs`（L0） |
| `explorer-model` | `src/column_view.rs`（L0）、`src/drag_drop.rs`（L0 L1）、`src/lib.rs`（perf）、`src/namespace.rs`（L0）、`src/navigation.rs`（L0 perf）、`src/protocol.rs`（L0） |
| `explorer-remote` | `Cargo.toml`（L4）、`examples/sftp_fixture_server.rs`（L4）、`src/adb.rs`（L4）、`src/adb_tools.rs`（L4）、`src/bin/sftp_auth_probe.rs`（L4）、`src/credential_store.rs`（L4）、`src/ftp.rs`（L4）、`src/gdrive.rs`（L0）、`src/lib.rs`（L4）、`src/provider.rs`（L0）、`src/transfer.rs`（L4） |
| `explorer-search` | `src/address.rs`（L0）、`src/engine.rs`（L3）、`src/lib.rs`（L3）、`src/local_index.rs`（L0 L3） |
| `explorer-setup` | `src/main.rs`（L0）、`src/setup_windows.rs`（L0）、`src/ui.rs`（L0）、`tests/pack_install.rs`（L0） |
| `explorer-shell-win` | `Cargo.toml`（L0）、`build.rs`（L0）、`src/lib.rs`（L0） |
| `explorer-test-support` | `src/lib.rs`（L0） |
| `explorer-ui` | `Cargo.toml`（L0 L2 L3）、`src/actions.rs`（L2 L3）、`src/cache_inspector.rs`（L0）、`src/chrome.rs`（L0 L2 L3）、`src/code_lines_column.rs`（perf）、`src/column_view.rs`（L0）、`src/drive_probe.rs`（L0）、`src/folder_size_column.rs`（L3）、`src/harness.rs`（L0）、`src/lib.rs`（L0 L2 L3 L5 perf）、`src/menu_input_stub.rs`（L0）、`src/navigation_pane.rs`（L3）、`src/remote_properties_window.rs`（L3）、`src/state.rs`（L0 L2 L3）、`src/theme.rs`（L3）、`src/ui_latency_tests.rs`（L2 L3）、`tests/render_structure.rs`（L0）、`src/chrome/linux_menu.rs`（L2 L5）、`src/state/linux_menu.rs`（L2 L5） |
| `explorer-uitest` | `src/lib.rs`（L4） |
| `vendor/gpui-ce`（fork） | `crates/gpui_linux`（L1：剪貼簿自訂 MIME、X11 對外拖曳、拖入效果）、`crates/gpui_elements/src/editable_text`（L5：IME 游標位置，所有平台都會編到） |

## 7. 後續工作

1. ~~大資料夾全量載入~~：已完成（第 3 節「全量載入修正」）；Windows 對照見第 6 節第 5 項。
   還沒動的同類問題：`explorer-app` `queue_folder_size_request` 的資料夾大小佇列去重也是線性掃描，子資料夾非常多（數萬個）時會同樣變慢；
   `CodeLinesColumnVisuals::render_snapshot` 每次 render 複製整份值表（10 萬筆時抽樣偶爾看到，未成為瓶頸）。
2. ~~SFTP 登入框使用者名稱留空時的驗證失敗~~：不是產品問題（第 5 節），已加測試。
