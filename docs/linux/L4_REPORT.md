# L4 報告：Linux 擴充平台、遠端檔案系統、測試工具、打包與文件

分支 `ubuntu-l4`，依 [UBUNTU_SUPPORT_PLAN.md](../UBUNTU_SUPPORT_PLAN.md) §4 L4 與 §5 共同規則完成。
測試機：Ubuntu（核心 7.0.0）、x86_64、AMD Radeon 610M（Vulkan/RADV）。

## 1. 完成項目

| 項目 | 內容 | 主要位置 |
|---|---|---|
| adb 路徑 | Linux 從 `PATH` 找 `adb`（只接受絕對路徑、要有執行位元）；平台工具下載網址依平台；解壓保留 `unix_mode` | `crates/explorer-remote/src/adb.rs`、`adb_tools.rs` |
| 遠端憑證 | Secret Service（oo7）→ 沒有金鑰圈時回退 `~/.local/share/superexplorer` 下 0600 的 AES-256-GCM 檔；`SUPEREXPLORER_CREDENTIAL_BACKEND=file\|secret-service` 可強制 | `crates/explorer-remote/src/credential_store.rs` |
| SFTP／FTP 登入 | Linux 用 `zenity --forms`（帳號＋密碼欄），退回 kdialog；兩者都沒有時顯示安裝提示 | `crates/explorer-app/src/remote_service.rs` |
| 傳輸 | 剩餘空間檢查改用 `statvfs` | `crates/explorer-remote/src/transfer.rs` |
| 測試用 SFTP 伺服器 | 唯讀 SFTP fixture（只綁 127.0.0.1） | `crates/explorer-remote/examples/sftp_fixture_server.rs` |
| IPC | Unix socket 傳輸（`FrameStream`/`FrameListener`、`SO_PEERCRED`）、子行程隔離（行程群組、`PR_SET_PDEATHSIG`、資源上限） | `crates/explorer-extension-protocol/src/unix.rs` |
| 外掛呼叫保護 | owner.lease＋`flock` 擁有者租約、死行程目錄回收、全域隔離（quarantine） | `crates/explorer-extension-host/src/plugin_call_guard.rs` |
| `.so` 外掛 | `dlopen(RTLD_NOW\|RTLD_LOCAL)`；sealed 套件在 Linux 用 `O_DIRECTORY\|O_NOFOLLOW` 目錄 fd＋拿掉寫入位元當租約；manifest 的 `sdk.target` 是平台欄位（`x86_64-unknown-linux-gnu`），原生項目是 `plugin/plugin.so`，Windows 套件維持 `plugin/plugin.dll`，舊 manifest 不變 | `dll_loader.rs`、`package_validation.rs`、`sepack_import.rs` |
| bundled tool | 以雜湊過的 fd `execve /proc/self/fd/<n>`、行程群組、PDEATHSIG、`RLIMIT_CORE=0`、只留 `TMPDIR`、結束時殺整個群組；取代 L0 的 stub | `crates/explorer-extension-host/src/bundled_tool_unix.rs` |
| 外掛安裝位置 | Linux 讀 `<prefix>/lib/superexplorer/plugins/*.sepack`，再讀執行檔旁 `plugins/` | `crates/explorer-app/src/application.rs` |
| 7-Zip 虛擬資料夾 | 從 `PATH` 依序找 `7zz`、`7z`、`7za`，最後退回 `bsdtar` | `crates/explorer-common/src/archive.rs` |
| 官方外掛打包 | `scripts/linux/build-plugins.sh` 把 8 個官方外掛建成 Linux `.sepack`（打包器 `sdk/tools/linux-sepack`） | |
| uitest | 程式名依平台、Windows 專屬案例明確 SKIP、每個案例一個行程群組、用 `/proc` 依 pgid 清點殘留 | `crates/explorer-uitest/src/lib.rs` |
| 打包 | `.desktop`、AppStream metainfo、hicolor 16–512 圖示、cargo-deb（裝到 `/usr`，登記 `inode/directory` 但不強制設為預設）、tarball＋`install.sh` | `packaging/linux/`、`scripts/linux/package.sh` |
| 檢查腳本 | `scripts/linux/check.sh`：fmt、check、clippy、test；`-p` 單一 crate 不拿 heavy.lock | |
| README | 三語（README.md、README.zh-TW.md、README.zh-CN.md）新增「Linux（Ubuntu）」章節：apt 依賴、建置與執行、打包與安裝、設為預設檔案管理員、Linux 上的擴充 | |

## 2. 驗收結果

驗收用的是 `scripts/linux/package.sh` 產生的 `.deb`。沒有 sudo，所以用 `dpkg-deb -x` 解到暫存目錄後，直接執行裡面的
`usr/bin/superexplorer`。外掛從 `usr/lib/superexplorer/plugins` 載入，`XDG_*` 也指到暫存目錄。

執行環境是獨立的 headless GNOME Shell（Wayland，1600×1000）。截圖走 `org.gnome.Shell.Screenshot`，滑鼠鍵盤輸入走
Mutter RemoteDesktop。

### 2.1 擴充（Lua 與 `.so`）——通過

![外掛欄位](images/l4_plugin_columns.png)

`.so` 外掛：

- **資料夾大小條**（`rust-folder-size-visual-column`）：顯示比例條與大小。

Lua 外掛：

- **程式碼行數**（`lua-tokei-code-lines-column`）：`src` 顯示 4001。
- 這個值來自 Lua 外掛，不是 Rust 版：資料欄快取 `data-column-cache/v1/lua-code-lines` 記錄 `language: "Lua/tokei", code: 4001`。
- Rust 版 `rust-tokei-code-lines-column` 也跑了，結果是 3827，存在 `rust-code-lines`。
- 沒有原始碼的資料夾顯示 `Unsupported source`。

7-Zip 虛擬資料夾（`.so`）：

![7z 虛擬資料夾](images/l4_7z_virtual_folder.png)

- `sample.7z` 在清單裡顯示成資料夾，雙擊可進入並列出 `file1.txt`、`file2.txt`。
- 用的是系統的 `7z`。

**沒有從 UI 驗到的外掛**：

- Size Map 檢視（`rust-folder-size-map-view`）和 Lua 批次建資料夾命令（`lua-bulk-folder-generator`），一個要從「檢視」選單進，
  一個要從右鍵選單進。在這個分支上，右鍵選單顯示「此平台尚未支援這項功能。」（屬於 L1–L3 的範圍），工具列下拉選單在 headless
  Shell 也沒有展開，所以 UI 上點不到。
- 這兩個外掛已經用整合測試 `tests/linux_sepack_packages.rs` 驗過：8 個套件都能匯入、封存（seal）並載入。

### 2.2 ADB——通過（實機）

裝置是共用手機 `0123456789ABCDEF`（k6993v1_64_144hz），流程照共用手機規則：

- 先用 noclobber 建鎖檔，成功後才 `adb start-server`。
- 電量 100%。
- 只做唯讀瀏覽。
- 結束後確認鎖檔是自己的，才刪除。

![ADB 根目錄](images/l4_adb_root.png)
![ADB sdcard](images/l4_adb_sdcard.png)

結果：

- 側欄的「Phones」會自動列出裝置。
- 點進去能看到根目錄，權限欄正確，例如 `drwxr-xr-x (0755)`。
- 能再進入 `sdcard`，清單裡有檔案大小和類型。
- 修改日期欄是空的。這可能是 adb 列目錄本來就沒有給，或是 Linux 特有的問題，沒有拿 Windows 對照，列為後續。

### 2.3 SFTP——provider 層通過，UI 入口被網址列 bug 擋住

伺服器是 `sftp_fixture_server`（帳號 `se`，密碼 `se-test`）。

provider 層用 `sftp_auth_probe` 測，這次也順便修好了它，原本少帶主機 authority 而跑不起來：

| 測試 | 結果 |
|---|---|
| 正確密碼＋正確主機指紋 | `authenticated=true entries=3`，列出 `photos`、`projects`、`readme.txt` |
| 錯誤密碼 | `SFTP authentication failed` |
| 錯誤主機指紋 | `Unknown server key`（主機指紋固定（pinning）有效） |

UI 上沒有驗到：

- SFTP 在 app 裡只能從網址列輸入 `sftp://…` 進去。網址列打字目前不會進文字框，這是 L0 報告記錄的已知 bug，Wayland／X11 都一樣。
- 所以 zenity 登入框沒能在 app 裡實際彈出。登入框的程式碼有編譯進 release。
- 為了讓 app 連 22 埠，驗收時另外架了私有網路命名空間：`unshare -rn` 搭配 `ip_unprivileged_port_start=0`，fixture 在裡面綁 :22。
  這個環境可以重複使用。

### 2.4 `.deb`——通過

`superexplorer_0.1.0-1_amd64.deb` 的欄位：

- `Depends: libc6 (>= 2.39), libssl3t64 (>= 3.0.0), libxcb1 (>= 1.12), libxkbcommon-x11-0 (>= 0.5.0), libxkbcommon0 (>= 0.5.0), xdg-utils`

`dpkg-deb -c` 共 49 行，內容包括：

- `/usr/bin/superexplorer`（49 MB，已 strip）
- `/usr/share/applications/superexplorer.desktop`
- `/usr/share/metainfo/io.github.damody.SuperExplorer.metainfo.xml`
- `/usr/share/icons/hicolor/{16,24,32,48,64,128,256,512}x…/apps/superexplorer.png`
- `/usr/share/doc/superexplorer/{README.md,copyright}`
- `/usr/lib/superexplorer/plugins/` 下 8 個官方 `.sepack`

另外也產出了 `superexplorer-0.1.0-linux-x86_64.tar.gz`。

### 2.5 自動化測試（Linux）

| crate | 結果 |
|---|---|
| explorer-remote | 89 過；另外對真實 gnome-keyring 做了一次 Secret Service 存取往返 |
| explorer-extension-protocol | 18 過 |
| explorer-extension-host | 294 過（含啟用到全平台的 3 個掃描測試）；`.so` 與 8 套件整合測試（ignored、以環境變數驅動）通過 |
| explorer-uitest | 18 過；實際跑 quick suite：`runner-unit-tests` PASS，Windows 專屬案例明確 SKIP |

## 3. 驗收中找到並修好的 bug

**Linux 異常結束後，外掛全部被停用，按「允許下次載入」也失敗**（commit 47be36c）。

- 現象：app 被 SIGTERM 或當掉後，下次啟動會跳出「An extension was temporarily disabled」。按 Allow 也會失敗，錯誤是
  `native marker state is unavailable or unsafe`。L0 報告提到的「SIGTERM 後跳保護對話框」就是這個問題。
- 原因：Windows 上，owner handle 會隨行程結束一起刪掉；Linux 上 `owner.lease` 檔會留下。啟動掃描時 `remove_dir` 碰到非空目錄就
  失敗，整個外掛系統被標成不安全。如果還有第二個殘留目錄，Allow 隔離完第一個後重掃又會失敗。
- 修正：先刪 `owner.lease` 再刪目錄，然後 fsync 父目錄。原本只在 Windows 跑的 3 個掃描測試改成全平台執行。
- 實機確認：SIGTERM 後重開，沒有跳對話框，殘留目錄被清掉，也沒有產生 quarantine 目錄。

## 4. 決策紀錄

- **平台欄位**沿用既有的 `sdk.target`，不新增欄位，所以 Windows manifest 完全相容。目標平台不符的套件會在匯入時被拒，
  不會走到載入。
- **憑證**優先用 Secret Service，回退到加密檔。金鑰圈沒有解鎖或沒有安裝時，仍然可以記住密碼。
- **登入框**先用 zenity，原因是 GPUI 還沒有通用的密碼輸入對話框。zenity 是 Ubuntu 預設就有的；KDE 退回 kdialog。
- **`.deb` 不強制設為預設檔案管理員**，只登記 MimeType。README 有寫手動設定的 `xdg-mime` 指令。
- **7z** 依序找 `7zz`（7-Zip 官方）、`7z`／`7za`（p7zip），最後退回 `bsdtar`。
- **SFTP 埠**：`explorer_model::SftpAddressInput` 的 authority 不允許 `:`，所以只能連 22 埠，Windows 也一樣。這是 model 的設計
  限制，本分支沒有改。provider 本身支援任意埠。

## 5. 未驗證與後續

- **Windows 交叉檢查**：`cargo check --target x86_64-pc-windows-msvc` 在 `ring` 的 C build script 失敗（需要 MSVC），所以無法在
  這台機器驗證。Windows 程式碼只有 cfg 搬移；`plugin_call_guard.rs` 的修正只改 `cfg(not(windows))` 分支和測試的 cfg。
  需要在 Windows 機器上跑一次 `cargo test -p explorer-extension-host`。
- **網址列打字**（L0 已知 bug）：修好後才能從 UI 驗 SFTP／FTP 登入框和 SFTP 瀏覽。
- **右鍵選單與工具列下拉選單**：要等 L1–L3 接線後，才能從 UI 驗 Size Map 和 Lua 命令外掛。
- **SFTP 非 22 埠**：需要放寬 model 的 authority 規則，Windows 與 Linux 都會受影響。
- **ADB 修改日期欄是空的**：需要拿 Windows 對照，確認是不是 Linux 特有的問題。
- **zenity 是外部對話框**：長期應該改成 GPUI 內建的登入視窗。
