# L1 決策記錄（檔案操作、垃圾桶、剪貼簿、拖放）

## 程式位置
- `crates/explorer-linux-fileops`：純函式庫層，只依賴 explorer-model／explorer-common（加 libc、chrono、tracing）。整個 crate 以 `#![cfg(unix)]` 包住，Windows 編譯時為空，不影響 Windows 建置。
  - `file_ops`：`execute()`／`execute_with_events()` 處理全部 `FileOperationKind`。
  - `trash`：freedesktop Trash spec 1.0（`Trash::trash/list/restore/delete_permanently/empty`）。
  - `clipboard`：`text/uri-list`、`x-special/gnome-copied-files`、`application/x-kde-cutselection`、`text/plain` 編解碼（`ClipboardFiles::encode/decode`）。
  - `uri`：`file://` 百分比編碼（非 UTF-8 檔名也能來回）。
- 不放進 `explorer-shell-linux`，避免與 L0 的骨架同時改同一 crate；L0 合入後由 `LinuxShellService` 依賴本 crate。

## 檔案操作語意（對齊 Windows `file_operation::execute`）
- 事件：`Preparing`（Copy/Move 先走訪來源算總位元組）→ 節流 100 ms 的 `Transferring`（第一筆資料一定送出）→ `Finalizing` → 單一 terminal。速度由 UI 依 `completed_bytes` 計算。
- Terminal：全部成功 `Finished`；有取消 `Cancelled`；單一項目失敗回 `Err`（UI 顯示為 Failed，同 Windows `PerformOperations` 失敗）；其他回 `Partial { outcomes }`（含 Succeeded／Skipped／Failed／Partial 每項結果，destination = 目的資料夾）。
- 衝突：`Skip` 略過、`Replace` 覆蓋（資料夾對資料夾＝合併，型別不同先刪目標）、`KeepBoth` 用 Windows 版相同的 `stem_N.ext` 命名。`Prompt`：交給 `ConflictResolver`；預設 `NonDestructiveResolver` 對資料夾合併（Windows 預設答案）、檔案保留兩者，不會未經確認就覆蓋。之後若要對話框，實作 resolver 即可。
- 複製到來源自己的資料夾：一律產生 `name_N` 副本（Windows 是「- 複製」，Linux 沿用 KeepBoth 命名規則，與本 app 的 KeepBoth 一致）。
- 移動：同 FS `rename(2)`；`EXDEV` 時 copy＋刪來源；中途取消或失敗會刪掉不完整的目的副本，來源保留。移到自己子資料夾回 Input 錯誤。
- 複製：`copy_file_range(2)`（4 MiB 一塊，btrfs/XFS 可 reflink；不支援時退回 read/write），先寫 `.<name>.superexplorer-part` 再 rename 蓋過，取消時刪掉暫存檔。保留權限位元、atime/mtime（資料夾最後才套用，以免唯讀資料夾無法填入、mtime 被改）、symlink 原樣複製（不跟隨，含懸空連結）。擁有者只有 root 時保留（同 `cp -p`）；xattr／ACL 不複製（記錄為已知限制）。FIFO／裝置／socket 回「不支援」錯誤。
- 永久刪除：不跟隨 symlink，逐項檢查取消；`confirmed=false` 回 Cancellation（同 Windows）。
- 重新命名：名稱不可空、`.`、`..`、含 `/` 或 NUL、超過 255 位元組；目標已存在回 Conflict（KeepBoth/Replace/Skip 各自處理）。
- `CreateShortcut`：在同資料夾建立 symlink「Link to <name>」（與 Nautilus「建立連結」一致）。
- `SetUnixMode`：`chmod(mode & 0o7777)`。
- 復原日誌：模型層 `OperationJournal` 只依 request＋`Finished` terminal 記錄 Rename／Move 的反向操作，本引擎的 Finished 語意與 Windows 相同即可運作。

## 垃圾桶
- 家目錄所在 FS → `$XDG_DATA_HOME/Trash`（`Path=` 絕對路徑）；其他掛載點 → `$topdir/.Trash/$uid`（`.Trash` 需為非 symlink、有 sticky bit 的資料夾）否則 `$topdir/.Trash-$uid`（0700），`Path=` 用相對 topdir 的路徑（與 gio 相同）。
- 家目錄不在 `/` 而檔案在 `/` 檔案系統上時拒絕（同 gio「系統內部掛載不支援垃圾桶」），回 Availability 錯誤，UI 可改提供永久刪除。
- `.trashinfo` 以 `O_EXCL` 先建立再 rename，名稱衝突用 `name.2.ext`、`name.3.ext`；`DeletionDate` 本地時間。
- 列舉來源：家目錄 trash＋`/proc/self/mountinfo` 每個掛載點的 trash。還原時重建缺少的上層資料夾；原位置已有同名項目回 Conflict（可選 keep both）；跨 FS 還原退回 copy＋刪除。清空會一併刪 `directorysizes`。本實作不寫 `directorysizes`（spec 為選用，gio 會自行重算）。

## 剪貼簿格式
- 寫出：`x-special/gnome-copied-files`（`copy|cut\nURI…`，無結尾換行）、`text/uri-list`（CRLF）、`application/x-kde-cutselection`、`text/plain`（路徑）。
- 讀入：優先 GNOME 目標（帶剪下/複製模式），其次 uri-list＋KDE cut 旗標；只接受本機 `file:` URI（`localhost` 可）。

## DataTransfer（`transfer` 模組）
- 系統剪貼簿與拖曳來源屬於 GPUI 視窗的 UI 執行緒，服務透過 `DesktopTransfer` trait 存取（app 以 gpui-ce fork 新增的 `App::write_clipboard_formats`／`read_clipboard_format`／`clipboard_format_types`、`Window::start_file_drag` 實作）。
- Copy/Cut：一次寫入 `x-special/gnome-copied-files`、`text/uri-list`、`application/x-kde-cutselection`、`text/plain`；狀態 `Owned`。之後若剪貼簿的 GNOME 內容與自己寫的不同即視為被別人取代。
- Paste：讀剪貼簿（GNOME 優先，再 uri-list＋KDE cut 旗標）→ Copy/Move request；剪下貼上完成後若剪貼簿仍是同一份剪下清單就清空（同 Nautilus），避免已移走的檔案再被貼一次。衝突規則同 Windows：剪下不允許 KeepBoth（改 Prompt）、在來源資料夾內複製貼上改 KeepBoth。
- DropExternal：Copy/Move 對應檔案操作；Link/None 回錯誤（同 Windows）。BeginDrag：交給桌面拖曳來源，立即回 Finished（Wayland／X11 拖曳不阻塞），放下到本 app 視窗時走一般 FileDrop → DropExternal。
- LaunchExecutable：以拖放的路徑為引數直接執行該程式。
- 外部拖入（Nautilus → app）：Wayland／X11 拖放沒有 OLE 的 allowed／preferred effect，gpui_linux 原本給的 `ExternalDropMetadata` 全是 false，UI 協商結果一律 None 而拒收。fork 的 `fast::transfer::inbound_drop_paths` 改為宣告 copy＋move 皆可、preferred 不指定，由 UI 照 Windows 規則決定（同磁碟區移動、跨磁碟區複製）。對 compositor／XDND 回報的動作維持 Copy，來源端（Nautilus）永遠不會自己刪檔；搬移由本 app 的檔案操作完成。拖曳中的 Ctrl／Shift 目前不改變效果（Linux 拖放事件不帶修飾鍵狀態），記為已知限制。
