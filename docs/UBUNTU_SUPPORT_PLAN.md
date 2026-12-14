# SuperExplorer Ubuntu 支援計畫

建立日期：2026-12-14　基準 commit：`bf8438f`（master）

目標：在 Ubuntu 24.04+（x86_64；X11 與 Wayland）上建置、執行並安裝 SuperExplorer，提供與 Windows 版同一套 GPUI 介面，平台功能改用 Linux／freedesktop 對應機制。**Windows 版行為不得退步**：所有改動以 `cfg` 隔離，Windows 程式碼只做機械式 gating，不改邏輯。

## 1. 現況盤點（2026-12-14）

| crate | 行數 | Windows 耦合 | Linux 狀態 |
|---|---:|---|---|
| explorer-model / common / jobs / remote | 37k | 少量 cfg | **已能在 Linux `cargo check`** |
| explorer-ui | 98k | 5 檔（drive_probe、menu_input、chrome、pointer_capture、lib） | `windows` 為無條件依賴，需 gating |
| explorer-app | 44k | 29 檔、115 處 `cfg(windows)`；`main.rs` 直接 `compile_error!` | 需平台分流 |
| explorer-shell-win | 38k | 全部（COM/Shell/OLE/STA） | 維持 Windows 專用，Linux 另寫 |
| explorer-extension-host / broker | 45k | DLL、SEH guard、named pipe、job object | 需 `.so` 與 Unix 版 IPC |
| explorer-search / mft | 3k | MFT、Everything | MFT 不適用；Linux 換索引實作 |
| explorer-automation-win / setup / uitest | 6k | UIA、NSIS、registry | Linux 另案或停用 |
| vendor/gpui-ce（fork） | — | 已含 `gpui_linux`（x11/wayland）、`gpui_platform` | app 目前寫死 `gpui_windows::WindowsPlatform` |

核心介面：UI 透過 `explorer_model::ExplorerService`（`submit(ExplorerCommand)`／`try_recv() -> ExplorerEvent`）與平台互動。`ExplorerCommand` 共 18 種：Navigate、Refresh、ResolveAncestry、EnumerateChildContainers、EnumerateColumn、ResolveColumnCycle、OpenItem、Cancel、ExecuteFileOperation、ShowContextMenu、StartSearch、DataTransfer、LoadShellIcon、LoadThumbnail、ClearThumbnailCache、PreviewHost、DiscoverLockOwners、CloseLockOwners。Windows 由 `explorer-shell-win/src/sta.rs` 處理；Linux 版要新寫一個實作同一協定的服務，這是整個移植的主軸。

## 2. 架構決策

1. **新 crate `crates/explorer-shell-linux`**：`LinuxShellService` 實作 `ExplorerService`，內部依子系統分模組（`fs_enum`、`watch`、`namespace`、`file_ops`、`trash`、`clipboard`、`icons`、`thumbnails`、`preview`、`open_with`、`context_menu`、`search`、`lock_owners`、`mounts`、`properties`）。只在 `cfg(target_os = "linux")` 編譯。
2. **工作區分平台依賴**：`windows`、`explorer-shell-win`、`explorer-automation-win`、`explorer-mft`、`gpui_windows`、`embed-resource` 一律移到 `[target.'cfg(windows)'.dependencies]`；Linux 依賴放 `[target.'cfg(target_os = "linux")'.dependencies]`。`rust-toolchain.toml` 的 `targets` 加 `x86_64-unknown-linux-gnu`。
3. **GPUI 平台**：Linux 用 `gpui_linux`（同時開 `x11`、`wayland` feature，執行時依 `WAYLAND_DISPLAY` 自動選）。fork 缺的功能（對外拖曳、自訂 MIME 剪貼簿）在 `vendor/gpui-ce` 補，先推 submodule 再 bump 指標。
4. **app 層平台抽象**：在 `explorer-app` 新增 `platform` 模組，把啟動流程中 Windows 專屬步驟（提權降級、Win+E 熱鍵、explorer 攔截／handoff、MFT service、Windows prerequisites、AllocConsole）收斂成 `cfg(windows)`；Linux 走對應或略過。
5. **資料路徑**：`%APPDATA%`／`%LOCALAPPDATA%` 改經單一 helper（放 explorer-common），Linux 對應 XDG：設定 `~/.config/superexplorer`、資料 `~/.local/share/superexplorer`、快取 `~/.cache/superexplorer`、runtime `$XDG_RUNTIME_DIR/superexplorer`。Windows 路徑結果必須與現在完全一樣。
6. **不追求的東西**（Linux 明確不做，UI 要隱藏或停用並說明原因）：MFT、Everything、Windows Preview Handler、Shell 擴充快顯功能表、NSIS、UIA、registry、Restart Manager、Explorer 分頁匯入。

## 3. Windows ↔ Linux 對應表

| 功能 | Windows 現行 | Linux 實作 |
|---|---|---|
| 列舉／屬性 | IShellFolder、FindFirstFile | `std::fs` + `statx`（建立時間）、`rustix`；隱藏檔 = 開頭 `.` |
| 監看 | ReadDirectoryChangesW | `notify`（inotify），溢位時整頁重整 |
| 命名空間根 | 此電腦、快速存取、文件庫、資源回收筒、網路 | 首頁、XDG 使用者目錄、「此電腦」= 掛載點清單、快速存取 = GTK bookmarks（`~/.config/gtk-3.0/bookmarks`）＋釘選、垃圾桶、`/`；網路 = 既有 SFTP/FTP/ADB/GDrive provider |
| 磁碟／掛載 | GetLogicalDrives、drive_probe | `/proc/self/mountinfo` + `statvfs`；卸載／退出走 UDisks2（`zbus`），失敗回退 `udisksctl`／`gio` |
| 開啟 | ShellExecute | `.desktop` 預設程式（mimeapps.list）＋`gio launch`／`xdg-open` 回退；可執行檔詢問後執行 |
| 開啟方式 | Open With 對話框 | 解析 `/usr/share/applications`、`~/.local/share/applications` 的 `.desktop` 與 MimeType；GPUI 內清單 |
| 檔案操作 | IFileOperation | 自寫 copy/move/rename/mkdir，含進度、衝突、取消、復原日誌；同 FS `rename`，跨 FS copy+delete；保留權限與時間 |
| 刪除 | 資源回收筒 | freedesktop Trash spec（家目錄＋各掛載點 `.Trash-$UID`），可還原；Shift+Del 永久刪除 |
| 剪貼簿 | CF_HDROP、Preferred DropEffect | `text/uri-list` + `x-special/gnome-copied-files`（cut/copy），X11 與 Wayland 都要；與 Nautilus／Dolphin 互通 |
| 拖放 | OLE | 拖入：gpui 既有 file drop；拖出：fork 補 XDND／`wl_data_source`，MIME `text/uri-list` |
| 快顯功能表 | IContextMenu + immersive popup | GPUI 自繪（沿用 app 既有彈出選單樣式）：開啟、開啟方式、剪下/複製/貼上、重新命名、刪除、壓縮/解壓、在終端機開啟、內容；外掛指令照常 |
| 圖示 | SHGetFileInfo、overlay | shared-mime-info 判型（`xdg-mime`/magic）→ freedesktop icon theme（目前主題，從 gsettings/portal 取）→ SVG 用 `resvg` 點陣化；接回既有 BC7 快取 |
| 縮圖 | IThumbnailCache | freedesktop thumbnail spec：先讀 `~/.cache/thumbnails`，缺則用 `image` 產生，其他型別呼叫系統 `.thumbnailer` |
| 預覽 | Preview Handler | 只用既有可信點陣／文字預覽；PreviewHost 回「不支援」 |
| 搜尋 | Everything / MFT / 列舉 | 列舉（已有）＋可選 `plocate`；MFT/Everything 在 Linux 停用並顯示原因 |
| 資料夾大小/數量 | MFT service | 背景掃描服務（同一 sqlite schema），inotify 增量更新；共享給多視窗 |
| 鎖定行程 | Restart Manager | 掃 `/proc/*/fd`、`/proc/*/maps`、`cwd`；關閉 = SIGTERM→逾時 SIGKILL（需確認） |
| 內容／權限 | 安全性頁籤 | 擁有者/群組/rwx、chmod/chown（本人可改的部分）、symlink 目標 |
| 單一實例／多視窗 | named mutex/pipe | `$XDG_RUNTIME_DIR` Unix socket |
| 主題 | registry | xdg-desktop-portal Settings `color-scheme`（`zbus`），回退 gsettings |
| 擴充 | DLL、SEH guard、job object | `.so`（manifest 加平台欄位）、`catch_unwind` + 子行程隔離、`prctl(PR_SET_PDEATHSIG)` + process group；Lua 套件原樣 |
| 遠端 | adb.exe 路徑等 | PATH 中的 `adb`；其餘 provider 原樣 |
| 安裝 | NSIS | `.deb`（`cargo-deb`）＋ tarball；`.desktop`、hicolor 圖示、`inode/directory` MIME 關聯（可選設為預設檔案管理員） |
| 自動化測試 | UIA | `explorer-uitest` quick suite 改為可在 Linux 跑的部分；headful 驗證用 Xvfb＋截圖 |

## 4. 分期與子對話分工

依賴順序：**L0 → (L1 ∥ L2 ∥ L3 ∥ L4) → L5**。L1–L4 在 L0 合進 master 前先做「純函式庫層」（只依賴 explorer-model/common 的模組＋單元測試），L0 合進後再接線。

### L0 基礎：Linux 能編譯、能開視窗瀏覽
- 工作區依賴 target gating（第 2 節第 2 點）；拿掉 `explorer-app`、`explorer-shell-win` 對 Linux 的 `compile_error!` 分流（shell-win 不再被 Linux 依賴）。
- 建立 `explorer-shell-linux` 骨架：`LinuxShellService`，先完成 Navigate、Refresh、ResolveAncestry、EnumerateChildContainers、EnumerateColumn、ResolveColumnCycle、Cancel、OpenItem（xdg-open）與 watch；其他命令回明確的「尚未支援」事件，不 panic。
- `explorer-app` 平台分流、GPUI 用 `gpui_linux`；XDG 路徑 helper；Unix socket 單一實例。
- explorer-ui 的 5 個 Windows 檔案 gating（drive_probe 改用 mountinfo）。
- 完成條件：`cargo check --workspace`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 在 Linux 通過；`cargo run -p explorer-app` 能在 X11 與 Wayland 開窗、瀏覽 `/`、家目錄、切分頁、排序、開檔。提交 `docs/linux/L0_DONE.md`（內容：commit、驗證結果）作為 L1–L4 接線的訊號。

### L1 檔案操作、垃圾桶、剪貼簿、拖放
- ExecuteFileOperation 全套（含衝突、取消、復原日誌、跨 FS、進度速度、傳輸中心）。
- Trash spec 實作與「垃圾桶」命名空間（列出、還原、清空）。
- 剪貼簿 `text/uri-list` / `x-special/gnome-copied-files`；DataTransfer；本機↔遠端 provider 複製沿用既有路徑。
- gpui fork：對外拖曳與自訂 MIME 剪貼簿（X11＋Wayland）。
- 驗收：與 Nautilus 互相複製貼上、拖放；刪除後可在 Nautilus 垃圾桶看到並還原。

### L2 圖示、縮圖、預覽、開啟方式、快顯功能表
- MIME 判型、icon theme、SVG 點陣化、接 BC7 快取；LoadShellIcon/LoadThumbnail/ClearThumbnailCache。
- 預覽：沿用可信點陣／文字；PreviewHost 回不支援。
- 開啟方式清單、設定預設程式（寫 `~/.config/mimeapps.list`）。
- ShowContextMenu 的 Linux 版（GPUI 自繪），含「在終端機開啟」（`x-terminal-emulator`／gsettings 預設終端）。

### L3 命名空間、掛載、搜尋、資料夾大小、鎖定行程、內容、主題
- 首頁、XDG 目錄、GTK bookmarks 匯入成快速存取、「此電腦」掛載清單、卸載／退出（UDisks2）。
- StartSearch（列舉＋plocate）；搜尋引擎選單在 Linux 只列可用者。
- 資料夾大小／File Count／Folder Count 背景掃描服務取代 MFT（UI 欄位共用）。
- DiscoverLockOwners/CloseLockOwners（/proc 掃描）。
- 內容對話框權限頁；系統主題偵測（portal）。

### L4 擴充平台、遠端、測試工具、打包
- extension-host / broker：`.so` 載入、Unix socket IPC、子行程生命週期、Lua 套件；內建外掛（資料夾大小長條、Size Map、程式碼行數、7-Zip 虛擬資料夾＝Linux 用 `7z`/`7zz`）在 Linux 可用。
- explorer-remote 在 Linux 找 `adb`、憑證儲存（Secret Service 或加密檔，對應 Windows Credential Manager）。
- explorer-uitest quick suite 可在 Linux 跑；新增 `scripts/linux/check.sh`（fmt -p、check、clippy、test）。
- `.deb`、`.desktop`、圖示、tarball；README 三語加 Linux 章節。

### L5 整合驗收（L1–L4 都進 master 後）
- 全功能走查清單（對照 docs/PARITY_MATRIX.md 標出 Linux 欄）、X11/Wayland 雙環境、大資料夾效能（對照 docs/LARGE_DIRECTORY_PERFORMANCE_BASELINE.md）、記憶體與閒置 CPU。
- 產出 `docs/linux/LINUX_HANDOFF.md`：功能狀態、已知限制、使用者要在 Windows 端確認的項目。

## 5. 共同規則（每個子對話都要遵守）

- 從最新 `origin/master` 開臨時 worktree，做完合進 master 推上去後刪 worktree；推前 `git fetch` 並一般 merge/rebase，禁止 `-s ours`、`-X ours/theirs`、force push；推完確認遠端新 commit 的內容仍在。
- submodule（vendor/gpui-ce、SuperDesktop）先推 submodule 自己的 repo，再 bump 指標；指標必須是遠端存在的 commit。commit 前看 `git diff --cached --summary`，出現 mode change 160000/120000 就停；只 add 自己改的檔案，不用 `git add -A`／`commit -a`。worktree 內用 `git submodule update --init`，不可用 symlink，也不可 `submodule deinit`。
- 編譯資源：`--workspace` 或 explorer-app/explorer-ui 等含 GPUI 的建置用 `flock -o /home/damody/work/.heavy.lock systemd-run --user --scope -q -p MemoryMax=16G -p MemorySwapMax=0 cargo …`；單一小 crate 用 `systemd-run --user --scope -q -p MemoryMax=4G cargo … -j 4`，不拿鎖。不要設 RUSTFLAGS（會蓋掉 mold 設定）。
- 執行 GUI 時不可放在 heavy.lock 底下。只停自己啟動的行程（記 PID），不可依名稱 kill。
- 連結缺 `libxkbcommon-x11.so` 時：`mkdir -p linkfix && ln -sf /usr/lib/x86_64-linux-gnu/libxkbcommon-x11.so.0 linkfix/libxkbcommon-x11.so`，再 `LIBRARY_PATH=$PWD/linkfix cargo …`。本機沒有 sudo，不裝系統套件。
- 不跑 `cargo fmt --all`；只對自己改到的 crate `cargo fmt -p <crate>`，且確認不會重排別人的檔案。
- Windows 不退步：Windows 程式碼只做 `cfg` 搬移；能 `cargo check --target x86_64-pc-windows-msvc -p <crate>` 的 crate 就檢查（含 C build script 的會因沒有 MSVC 失敗，記錄即可）。Windows 端最終由使用者建置確認。
- 遇到模稜兩可自己決定、寫進 commit 訊息或 `docs/linux/` 的決策記錄，不要停下來問使用者。
- commit 訊息沿用 repo 慣例（繁中「功能：」「修正：」前綴）。
