# L2：Linux 圖示、縮圖、預覽、開啟方式、右鍵選單

分支 `ubuntu-l2`（計畫見 `docs/UBUNTU_SUPPORT_PLAN.md` 第 4 節 L2）。

## 決策記錄

1. **獨立 crate `crates/explorer-freedesktop`**：freedesktop 相關的純函式庫（MIME、icon theme、點陣化、縮圖規格、desktop entry、mimeapps、啟動）放在這裡，只依賴 explorer-model／explorer-common，整個 crate `#![cfg(unix)]`。`explorer-shell-linux`（L0 建立）只負責把 ExplorerCommand 分派到這些函式，避免與 L0 的骨架檔案衝突，也讓其他 Linux 程式（擴充、測試工具）可重用。
2. **像素格式**：`ShellIconPayload.rgba` 與 `ThumbnailPixels.bytes` 在 Windows 實際都是 *premultiplied RGBA8*（UI 端 `prepare_shell_texture_pixels` 再 swap 成 BGRA）。Linux 產生同樣的 premultiplied RGBA8，tight stride。resvg 的 tiny-skia pixmap 本來就是 premultiplied RGBA；PNG 縮放在 premultiplied 空間做 Lanczos3 並夾住 channel ≤ alpha，避免透明邊緣出現黑邊。
3. **BC7 快取**：Windows 的 BC7 編碼與 icon disk cache 在 explorer-shell-win 內且綁 Windows 執行緒模型。Linux 第一版直接回 RGBA payload（`bc7: None`），UI 既有的 RGBA 路徑可用；圖示來源是本機 theme 檔，解碼一次後由 `raster::rasterize_cached`（以「檔案＋尺寸」為鍵）共用，UI 端本來就以 `BaseIconKey`（副檔名類別）快取，所以不需要磁碟 BC7 快取。縮圖則用 freedesktop 共用快取 `~/.cache/thumbnails`（與 Nautilus 共用）。
4. **MIME 判型**：讀 `update-mime-database` 編譯好的 `globs2`／`magic`／`aliases`／`subclasses`／`icons`／`generic-icons`。先比對檔名（literal → 最長 `*.ext` → 其他 glob，同權重取最長樣式）；唯一結果就不讀檔；多個候選或沒有結果才讀檔頭（最多 64 KiB）跑 magic；都不中時無 NUL 且為 UTF-8 視為 `text/plain`，否則 `application/octet-stream`。空檔案回 `text/plain`（GIO 回 `application/x-zerosize`，但它的圖示比較差）。
5. **Icon theme**：主題名稱依序取 `SUPEREXPLORER_ICON_THEME` 環境變數、`gsettings org.gnome.desktop.interface icon-theme`、KDE `kdeglobals [Icons] Theme`，最後 `hicolor`。查找照規格 FindBestIcon：同一主題先試所有候選名稱再往繼承主題走，最後 `hicolor`、`Adwaita`，再找 `/usr/share/pixmaps`。同尺寸有 PNG 與 SVG 時取 PNG（像素對齊）。深色模式若有 `<主題>-dark`（例如 Yaru-dark）就用它；高對比用 `HighContrast`。
6. **特殊資料夾**：家目錄 `user-home`、`user-dirs.dirs` 的桌面／下載／文件／音樂／圖片／影片／範本／公開、`/` 用 `drive-harddisk`、垃圾桶 `user-trash`、指向資料夾的 symlink 用 `folder-remote`；有執行權限的 ELF／未知二進位用 `application-x-executable`；`.desktop` 啟動器用自己的 `Icon=`。
