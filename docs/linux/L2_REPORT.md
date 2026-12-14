# L2：Linux 圖示、縮圖、預覽、開啟方式、右鍵選單

分支 `ubuntu-l2`（計畫見 `docs/UBUNTU_SUPPORT_PLAN.md` 第 4 節 L2）。

## 決策記錄

1. **獨立 crate `crates/explorer-freedesktop`**：freedesktop 相關的純函式庫（MIME、icon theme、點陣化、縮圖規格、desktop entry、mimeapps、啟動）放在這裡，只依賴 explorer-model／explorer-common，整個 crate `#![cfg(unix)]`。`explorer-shell-linux`（L0 建立）只負責把 ExplorerCommand 分派到這些函式，避免與 L0 的骨架檔案衝突，也讓其他 Linux 程式（擴充、測試工具）可重用。
2. **像素格式**：`ShellIconPayload.rgba` 與 `ThumbnailPixels.bytes` 在 Windows 實際都是 *premultiplied RGBA8*（UI 端 `prepare_shell_texture_pixels` 再 swap 成 BGRA）。Linux 產生同樣的 premultiplied RGBA8，tight stride。resvg 的 tiny-skia pixmap 本來就是 premultiplied RGBA；PNG 縮放在 premultiplied 空間做 Lanczos3 並夾住 channel ≤ alpha，避免透明邊緣出現黑邊。
3. **BC7 快取**：Windows 的 BC7 編碼與 icon disk cache 在 explorer-shell-win 內且綁 Windows 執行緒模型。Linux 第一版直接回 RGBA payload（`bc7: None`），UI 既有的 RGBA 路徑可用；圖示來源是本機 theme 檔，解碼一次後由 `raster::rasterize_cached`（以「檔案＋尺寸」為鍵）共用，UI 端本來就以 `BaseIconKey`（副檔名類別）快取，所以不需要磁碟 BC7 快取。縮圖則用 freedesktop 共用快取 `~/.cache/thumbnails`（與 Nautilus 共用）。
4. **MIME 判型**：讀 `update-mime-database` 編譯好的 `globs2`／`magic`／`aliases`／`subclasses`／`icons`／`generic-icons`。先比對檔名（literal → 最長 `*.ext` → 其他 glob，同權重取最長樣式）；唯一結果就不讀檔；多個候選或沒有結果才讀檔頭（最多 64 KiB）跑 magic；都不中時無 NUL 且為 UTF-8 視為 `text/plain`，否則 `application/octet-stream`。空檔案回 `text/plain`（GIO 回 `application/x-zerosize`，但它的圖示比較差）。
5. **Icon theme**：主題名稱依序取 `SUPEREXPLORER_ICON_THEME` 環境變數、`gsettings org.gnome.desktop.interface icon-theme`、KDE `kdeglobals [Icons] Theme`，最後 `hicolor`。查找照規格 FindBestIcon：同一主題先試所有候選名稱再往繼承主題走，最後 `hicolor`、`Adwaita`，再找 `/usr/share/pixmaps`。同尺寸有 PNG 與 SVG 時取 PNG（像素對齊）。深色模式若有 `<主題>-dark`（例如 Yaru-dark）就用它；高對比用 `HighContrast`。
6. **特殊資料夾**：家目錄 `user-home`、`user-dirs.dirs` 的桌面／下載／文件／音樂／圖片／影片／範本／公開、`/` 用 `drive-harddisk`、垃圾桶 `user-trash`、指向資料夾的 symlink 用 `folder-remote`；有執行權限的 ELF／未知二進位用 `application-x-executable`；`.desktop` 啟動器用自己的 `Icon=`。
7. **縮圖快取**：讀寫 freedesktop 共用快取（`~/.cache/thumbnails/{normal,large,x-large,xx-large}`，檔名為 `file://` URI 的 MD5，URI 編碼照 GLib 規則以便與 Nautilus 共用），以 `Thumb::URI`、`Thumb::MTime`（與 `Thumb::Size`）驗證；需要 normal 但只有 large 時縮小使用。產生順序：image crate 支援的圖片型別 → 系統 `.thumbnailer`（直接 spawn、不經 shell、逾時 10 秒只殺自己的子行程）。產生器真的失敗才寫 `fail/superexplorer` 標記（不支援、逾時不寫）。
8. **清除縮圖快取**：Windows 版只清自己的磁碟快取、不碰系統 thumbcache。Linux 對應為刪掉 `fail/superexplorer` 與共用快取中 `Software=SuperExplorer` 的縮圖（本 app 產生的），其他程式產生的縮圖保留。
9. **開啟／開啟方式**：mimeapps.list 依規格順序（含 `$XDG_CURRENT_DESKTOP-mimeapps.list`、舊式 `defaults.list`、`mimeinfo.cache`），預設程式找不到時沿 MIME 父型別回退；「開啟方式」候選＝預設→Added→支援該型別者→支援父型別者，排除 Removed、Hidden、TryExec 不過、OnlyShowIn/NotShowIn 不合者。多選時只列能開啟全部檔案的程式。設定預設程式寫 `~/.config/mimeapps.list`（保留其他內容、暫存檔＋rename）。啟動時 `process_group(0)` 脫離、背景 thread 回收子行程；找不到 desktop entry 時回退 `gio open` → `xdg-open`。
10. **在終端機開啟**：gsettings `org.gnome.desktop.default-applications.terminal` → `x-terminal-emulator`（一律用 `-e`，Debian policy 只保證它）→ gnome-terminal／konsole／xfce4-terminal／kitty／alacritty／xterm，各自帶工作目錄參數。
11. **協定轉接**：`explorer_freedesktop::shell` 提供 `load_shell_icon`、`load_thumbnail`、`clear_thumbnail_cache`、`open_with_candidates`、`open_with`、`open_default`、`set_default_app`、`open_terminal`，`LinuxShellService` 直接呼叫。

## 已知限制（第一階段）
- 本機的 `evince-thumbnailer` 對任何 PDF 都以 exit 254 結束（手動在 shell 執行也一樣），所以 PDF 縮圖在這台機器上會回 ProviderFailure，改顯示類型圖示；程式路徑以 `cp` 假 thumbnailer 的單元測試驗證。
- debug build 解碼 10000×5622 JPEG 約 20 秒（release 會快很多）；縮圖在服務的背景執行緒產生，不阻塞 UI，第二次起由磁碟快取讀取（約 30 ms）。

## 第二階段：接進 LinuxShellService 與 app

### 接線（`crates/explorer-shell-linux`）
| 命令 | 實作 |
|---|---|
| LoadShellIcon | `icons.rs` → 圖示工作池（2 執行緒，`media_workers.rs`）→ `explorer_freedesktop::shell::load_shell_icon` → `ShellIconLoaded`／`ShellIconFailed` |
| LoadThumbnail | `thumbnails.rs` → 縮圖工作池（`min(thumbnail_concurrency, 4)`，與圖示分開，慢的外部 thumbnailer 不會卡列圖示）→ `ThumbnailFinished` |
| ClearThumbnailCache | 縮圖工作池 → 只刪本 app 產生的縮圖 → `ThumbnailCacheCleared{success}` |
| PreviewHost | 永久回 Unsupported（`UNSUPPORTED_ON_LINUX_OPERATION_PREFIX` 前綴，不寫 error log）；UI 照常用內建可信點陣／文字預覽 |
| OpenItem（DefaultApplication） | `open_default` → mimeapps 預設 `.desktop` 啟動，找不到才 `gio open`／`xdg-open` |
| ShowContextMenu | 只處理不顯示選單的 verb：`Windows.CompressToZip`（zip crate，寫暫存檔再 rename）、`superexplorer.extract`（zip 自己解、tar.* 用系統 `tar`、7z/rar 用 `7zz`/`7z`；拒絕 `..`／絕對路徑成員，失敗刪除半成品資料夾，不還原 setuid）。其他 verb 回 Unsupported。 |

app 端（`crates/explorer-app`）：
- `brokered_service.rs`：Linux 上可信點陣解碼器不處理的縮圖（非 jpg/png…、或超過它 128 MB 上限的大圖）改在同一個背景執行緒呼叫 `crate::shell::load_thumbnail_blocking`（freedesktop），不再送到 Linux 不支援的 broker worker。Windows 路徑不變（`cfg`）。
- `platform/linux/shell.rs`：`launch_command_prompt` 改用 freedesktop 的終端機選擇（gsettings → x-terminal-emulator → …）。
- `application.rs`：Linux 啟動時 `root.enable_in_window_local_context_menus()`。

### 右鍵選單（GPUI 自繪，`crates/explorer-ui`）
- 決策：Linux 沒有 Shell `IContextMenu`，所以本機檔案的右鍵選單由 UI 直接畫，不經 service 往返。沿用遠端（SFTP/ADB）選單的列元件、尺寸與配色（`remote_menu_text_command`、`context_menu_visual_tokens`），外觀與 app 其他彈出選單一致。
- 以執行期開關 `AppViewState::in_window_local_context_menus` 控制，只有 Linux app 啟動時打開；預設關閉，所以 Windows 行為與既有 Windows 語意測試完全不變。
- 檔案項目：開啟、開啟方式 ›（右側子選單列出候選程式，預設程式打 ✓，最後一列「一律使用選取的應用程式」切換後再選程式會寫入 `~/.config/mimeapps.list`）、開啟檔案路徑（搜尋結果時）、在終端機中開啟、剪下、複製、（資料夾）貼上、重新命名、刪除、壓縮成 ZIP 檔案、（全部是壓縮檔時）解壓縮到這裡、複製路徑、加入書籤、內容。
- 資料夾項目：開啟、在新分頁開啟、在終端機中開啟（該資料夾），其餘同上（無開啟方式）。
- 背景：新增資料夾、貼上、在終端機中開啟、內容。
- 導覽窗格資料夾：在新分頁開啟、在終端機中開啟（作用在該資料夾，不是檔案選取）。
- 剪下／複製／貼上／重新命名／刪除走既有 ExplorerAction → `ExecuteFileOperation`／`DataTransfer`，由 L1 的實作處理（L1 已合入 master）。
- 內容：送出既有的 `ShowPropertiesSelected`；Linux 本機項目由 L3 的 `open_remote_properties`（POSIX 權限視窗）處理。L2 原本也寫了同樣的路徑，合併 L3 後移除，避免重複。
- 外掛指令：`CommandPlacementV1::CONTEXT_MENU` 在 Windows 的右鍵選單也沒有被任何 UI 消費（只在 extension-host 註冊驗證），外掛指令照常出現在「Extensions」選單，Linux 與 Windows 一致，所以右鍵選單不另外加。
- 新字串 `menu-open-with`、`menu-open-with-set-default`、`menu-open-in-terminal`、`menu-extract-here`、`menu-open-with-none` 加進 20 個語系的 `desktop.ftl`（zh-TW/zh-CN/ja/ko 翻譯，其餘英文，與該檔既有做法相同）。

### 圖示：共用類別的佔位路徑
UI 對「所有資料夾」「同副檔名的檔案」只請求一次圖示，位置是 Windows 佔位路徑（`C:\__super_explorer_folder_base__`、`C:\__super_explorer_base__.<ext>`）。Linux 端辨認這些佔位（含 `\` 且不存在），分別回主題的 `folder` 與依副檔名判型的圖示；第一次實機時資料夾顯示成通用檔案圖示就是這個原因，已修正並加測試。

## 實機驗收（2026-12-14／15，Ubuntu 24.04，GNOME 46 headless Wayland）

方式同 L0：`dbus-run-session` 裡起獨立的 `gnome-shell --headless --wayland --virtual-monitor 1600x1000`，用 `org.gnome.Shell.Screenshot` 截圖、`org.gnome.Mutter.RemoteDesktop` 注入滑鼠與鍵盤（keysym 注入的 Alt 修飾鍵不會送達，Alt+P 改用 evdev keycode）。app 的 `XDG_DATA_HOME`／`XDG_CONFIG_HOME`／`XDG_CACHE_HOME` 指到暫存目錄（縮圖快取不碰使用者的 `~/.cache`），`MemoryMax=4G`。測試資料夾含子資料夾、zip、tar.gz、PDF、PNG、10000×5622 JPEG、SVG、txt/md/rs/sh。

| 項目 | 結果 | 截圖 |
|---|---|---|
| 詳細資料檢視圖示 | ✅ Yaru 主題：資料夾（含中文名）、PDF、PNG、Rust、Markdown、shell script、zip／gzip、文字檔。修正前資料夾顯示通用圖示（見上方「佔位路徑」） | `images/l2_details_icons.png` |
| 大圖示檢視＋縮圖 | ✅ PNG／JPEG 由 app 既有可信解碼器產生；超大 JPEG 與 SVG 走 freedesktop（SVG 經系統 `librsvg.thumbnailer`，寫進 `thumbnails/normal/`）；PDF 因本機 evince-thumbnailer 壞掉寫入 `fail/superexplorer` 並顯示類型圖示 | `images/l2_icon_view_thumbnails.png` |
| 預覽窗格 | ✅ 圖片用內建可信點陣預覽（10000×5622 JPEG 在 debug build 約 20 秒後出現）；txt/md 用分欄檢視既有的內建文字讀取器顯示在側邊預覽窗格（Linux 才開，Windows 仍走 Preview Handler）。PreviewHost 改由 Linux shell 回 Unsupported | `images/l2_preview_pane.png`、`images/l2_preview_text.png` |
| 右鍵選單（檔案） | ✅ GPUI 自繪，樣式同遠端選單 | `images/l2_context_menu.png` |
| 開啟方式 | ✅ 子選單列出 Text Editor（預設 ✓）與「一律使用選取的應用程式」；點選後以 `gnome-text-editor file:///…/notes.txt` 啟動（`%U`） | `images/l2_open_with.png`、`images/l2_open_with_launched.png` |
| 壓縮成 ZIP | ✅ `notes.txt` → `notes.zip` | — |
| 解壓縮到這裡 | ✅ `pkg.tar.gz` → `pkg/notes.txt`（壓縮檔才出現此項） | `images/l2_context_menu_archive.png` |
| 在終端機中開啟 | ✅ 以 `gnome-terminal`（x-terminal-emulator）在該資料夾啟動（`/proc/<pid>/cwd` 正確）；headless 隔離 session 沒有 systemd 啟動 gnome-terminal-server，所以看不到視窗，屬測試環境限制 | — |
| 內容 | ✅ 合併 L1／L3 後：POSIX 權限視窗（路徑、擁有者、群組、rwx），勾選擁有者執行按確定 → `notes.txt` 由 664 變 764，狀態列顯示「Change permissions … → 0764 \| Done」 | `images/l2_properties.png` |
| 資料夾右鍵選單＋複製／貼上 | ✅ 資料夾選單有「在新分頁開啟」「貼上」；在 `main.rs` 選「複製」後在資料夾選「貼上」產生 `main_1.rs`（app 既有規則：右鍵貼上用目前資料夾，見測試 `context_paste_uses_current_folder_for_background_file_and_folder_hits`） | `images/l2_context_menu_folder.png` |

### 預覽窗格的 Linux 調整
- `brokered_service.rs`：Linux 的 PreviewHost 直接交給平台 shell（回 Unsupported），不送 broker worker。
- `explorer-ui`：Linux 模式（同一個 `in_window_local_context_menus` 開關）下，側邊預覽窗格對 txt/md 使用分欄預覽既有的 `PreviewContentController` 讀取器並顯示文字；Windows 模式完全不變。

## 測試
- `cargo test -p explorer-freedesktop`（59）、`-p explorer-shell-linux`（12，含壓縮／解壓縮、路徑穿越拒絕）、`-p explorer-ui --lib`（636，含 Linux 選單 6 個）、`-p explorer-app --lib`（131）、`-p explorer-i18n`（目錄完整性）全過。
- clippy：本分支改動的行 0 個診斷（比對方式同 L0_DONE 第 1 節）。`explorer-freedesktop` 在 Windows target `cargo check` 通過；其他改到的 crate 依賴 MSVC 工具鏈，需使用者在 Windows 建置確認（Windows 程式碼只有 `cfg` 分流，邏輯未改）。

## 後續（不在 L2 範圍，記錄給 L5／相關子對話）
1. **命令列下拉選單在 Linux 不顯示**：「檢視」「排序」等 `semantic_button_with_popup` 的選單，點擊後 `ToggleViewMenu`／`ToggleSortMenu` 有分派，但畫面上沒有選單（同一時間右鍵選單的 `deferred` 覆蓋層正常）。驗收時改用狀態列按鈕切換大圖示、Alt+P 開預覽窗格。
2. **詳細資料欄標題右鍵選單**：app 端 `show_owned_popup_menu_with_persistence` 在 Linux 仍回 Unsupported（Windows 是原生 Win32 popup），需要改成 GPUI 自繪；建議與第 1 點一起處理。
3. 第一輪驗收時 L1 的 `ExecuteFileOperation` 尚未合入；合併 master（含 L1 `fd9184f`、L3 `a21be91`）後重新實機驗證「內容」改權限與複製／貼上，皆正常（見上表）。
4. **擴充服務狀態**：預覽窗格底部顯示「The extension service is unavailable.」，來源是 broker 健康狀態（L4）。
5. **鍵盤注入**：RemoteDesktop keysym 注入時 Alt 修飾鍵不會送達 GPUI（Alt+P 變成輸入 p），keycode 注入正常；屬 headless 測試工具限制，或與 L0 記錄的鍵盤問題相關。
6. 本機 `evince-thumbnailer` 壞掉（PDF 縮圖），`inotify` 監看數用盡（log：Too many open files）是機器環境問題。
