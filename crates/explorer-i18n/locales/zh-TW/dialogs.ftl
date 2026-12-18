# SuperExplorer dialogs: Folder Options, About, bookmarks, properties, lock owner, plugins.

dialog-transfer-conflict-title = 目標已存在
dialog-transfer-conflict-body = 要覆蓋目標中同名的檔案嗎？選擇取消會停止這次傳輸。若為資料夾，目標中其他檔案會保留。
dialog-transfer-overwrite = 覆蓋
dialogs-folder-options = 資料夾選項
dialog-about = 關於 SuperExplorer
dialog-version = 版本
dialog-build-date = 編譯日期
dialog-author = 作者
dialog-purpose = 用途：{ $value }
dialog-author-line = 作者：{ $name } — { $bio } · { $date }
dialog-community = 社群：{ $url }
dialog-plugin-safe-mode-title = Plugin Safe Mode
dialog-plugin-safe-mode-body = Plugin Safe Mode 已啟用。勾選要重新啟用的 Plugin，按 Apply 或 OK，然後重新啟動 SuperExplorer。
dialog-safe-mode-confirm-title = 擴充功能已暫時停用
dialog-safe-mode-confirm-aria = 擴充功能已暫時停用：{ $package }
dialog-suspect-package = 受影響的功能：{ $package }
dialog-interface = Interface: { $value }
dialog-operation = Operation: { $value }
dialog-confirm-reenable = 允許下次啟動重新載入
dialog-bookmark-action = 書籤操作
dialog-delete-bookmark = 刪除書籤
dialog-delete-bookmark-prompt = 刪除書籤「{ $name }」？
dialog-delete-bookmark-note = 這會移除書籤，不會刪除磁碟上的檔案。
dialog-delete-bookmark-folder = 刪除書籤資料夾
dialog-delete-bookmark-folder-prompt = 刪除書籤資料夾「{ $name }」？
dialog-delete-bookmark-folder-note = 這會移除資料夾以及其中 { $count } 個項目，不會刪除磁碟上的檔案。
dialog-rename-bookmark-folder = 重新命名書籤資料夾
dialog-new-bookmark-toolbar-folder = 新增書籤工具列
dialog-bookmark-library = 收藏庫
dialog-new-shortcut = 新增捷徑
dialog-new-remote-shortcut = 新增遠端捷徑
dialog-shortcut-name = 捷徑名稱
dialog-shortcut-target = 目標路徑
dialog-create-remote-shortcut = 建立遠端捷徑
dialog-cancel-new-shortcut = 取消新增捷徑
dialog-properties = { $name } - 內容
dialog-properties-aria = { $name } 內容
dialog-general = 一般
dialog-file-type = 檔案類型：{ $value }
dialog-location = 位置：{ $value }
dialog-size = 大小：{ $value }
dialog-date-created = 建立日期：{ $value }
dialog-date-modified = 修改日期：{ $value }
dialog-permissions = 權限：{ $mode }
dialog-file-in-use = 檔案正在使用中
dialog-items-in-use = 部分項目正在使用中
dialog-lock-owner-body = Windows 無法刪除選取的 { $count } 個項目，因為其他應用程式正在使用它。
dialog-apps-using-file = 正在使用檔案的應用程式
dialog-close-results = 關閉應用程式的結果
dialog-new-bookmark = 新增書籤
dialog-edit-bookmark = 編輯書籤
dialog-name-accelerator = 名稱 (N)
dialog-location-accelerator = 位置 (L)
dialog-url-accelerator = 網址 (U)
dialog-path-accelerator = 路徑 (U)
dialog-tags-accelerator = 標籤 (T)
dialog-tags-placeholder = 以逗號分隔每個標籤
dialog-tags-hint = 使用標籤搜尋與整理書籤
dialog-show-editor-on-save = 儲存時顯示編輯器 (S)
dialog-lua-source = Lua 原始碼（僅可使用唯讀 current_folder）
dialog-folder-path-editable = 資料夾路徑（可編輯）
dialog-file-path-editable = 檔案路徑（可編輯）
dialog-root = 根目錄
dialog-folder-options-scrollbar = 資料夾選項垂直捲動列
dialog-new-bookmark-default = 新書籤
dialog-new-folder-default = 新資料夾
dialog-new-shortcut-default = 新捷徑
dialog-shortcut-name-invalid = 捷徑名稱必須是目前資料夾內的一個有效名稱。
dialog-shortcut-target-invalid = 請輸入有效的目標路徑。
dialog-shortcut-window-closed = 主視窗已關閉，無法建立捷徑。
dialog-folder-changed = 目前資料夾已變更，請重新開啟新增捷徑視窗。
dialog-remote-unavailable = 遠端服務目前無法使用。
dialog-shortcut-in-progress = 另一個捷徑正在建立中。
dialog-allowed = 已允許
dialog-not-allowed = 未允許
dialog-read = 讀取
dialog-write = 寫入
dialog-execute = 執行
dialog-owner = 擁有者
dialog-group = 群組
dialog-others = 其他
dialog-remote-folder = 遠端資料夾
dialog-remote-file = 遠端檔案
dialog-unavailable = 無法取得
dialog-bytes = { $value } 位元組
dialog-extension-author-bio = SuperExplorer 與官方範例擴充功能作者
dialog-extension-purpose-folder-size = 顯示檔案大小並在背景遞迴計算資料夾總大小。
dialog-extension-purpose-size-map = 以面積圖呈現目前資料夾內各項目的空間占用。
dialog-extension-purpose-tokei = 使用 Rust 與 tokei 統計檔案或資料夾中的程式碼行數。
dialog-extension-purpose-lua-tokei = 示範以 Lua 擴充功能統計程式碼行數。
dialog-extension-purpose-lock-owner = 顯示目前鎖定檔案的程式或服務擁有者。
dialog-extension-purpose-exif = 依相片 EXIF 拍攝資訊批次產生重新命名建議。
dialog-extension-purpose-7z = 將 7-Zip 壓縮檔以可瀏覽的虛擬資料夾呈現。
dialog-extension-purpose-bulk-folder = 依使用者指定的樣板一次建立多個資料夾。
dialog-extension-folder-size = Folder size column
dialog-extension-size-map = Size Map
dialog-extension-main-code-lines = Main code lines
dialog-extension-code-lines = Code lines
dialog-extension-lock-owner = Lock owner
dialog-extension-exif = Rename from EXIF
dialog-extension-7z = 7-Zip virtual folder
dialog-extension-bulk-folder = Bulk folder generator
dialog-git-hash = Git 雜湊
dialog-release-date-line = 發行日期：{ $value }
dialog-reset = 重設
dialog-reset-prompt = 要重設 { $label } 嗎？只會移除已儲存的狀態，不會變更目前的檔案。
dialog-reset-session-label = 已儲存的視窗與分頁
dialog-reset-view-label = 已儲存的檢視設定
dialog-reset-quick-access-label = 快速存取釘選項目
dialog-reset-all-label = 所有已儲存的 Explorer 狀態
dialog-permanent-delete-prompt = 要永久刪除 { $count } 個項目嗎？此動作無法復原。
dialog-gdrive-trash-prompt = 要將 { $count } 個項目移到 Google Drive 垃圾桶嗎？可在 drive.google.com 還原 30 天。這不是 Windows 資源回收筒。
dialog-permanent-delete-aria = 永久刪除 { $count } 個項目
dialog-gdrive-trash-aria = 將 { $count } 個項目移到 Google Drive 垃圾桶

ftp-sign-in = 登入 { $host }
ftp-sign-in-unencrypted = 登入 { $host } — 此連線未加密

dialog-safe-mode-unfinished-body = 上次載入或使用這個擴充功能時，留下了未完成的記錄。可能是程式突然關閉，也可能是記錄沒有正確清除；這不代表擴充功能一定故障。

dialog-safe-mode-unverified-body = 無法確認擴充功能的載入記錄是否完整，因此已暫停載入擴充功能。

dialog-safe-mode-reenable-help = 保持停用仍可繼續使用其他功能。選擇重新載入會清除這筆保護記錄，並在下次啟動時再次嘗試載入。

dialog-safe-mode-show-details = 顯示技術詳細資料

dialog-safe-mode-hide-details = 隱藏技術詳細資料

dialog-safe-mode-package-id = 套件代碼：

dialog-safe-mode-keep-disabled = 繼續使用

dialog-safe-mode-extension-lock-owners = 檔案鎖定程序欄位

dialog-safe-mode-extension-code-lines = 程式碼行數欄位

dialog-safe-mode-extension-folder-size = 資料夾大小欄位

dialog-safe-mode-extension-size-map = 空間使用量地圖

dialog-safe-mode-extension-unknown = 無法辨識名稱的擴充功能
dialog-owner-name = 擁有者：{ $value }
dialog-group-name = 群組：{ $value }
dialog-link-target = 連結目標：{ $value }
dialog-link-target-missing = （不存在）
dialog-permissions-owner-only = 只有擁有者可以變更這些權限。
dialog-empty-recycle-bin-prompt = 要永久刪除資源回收筒中的全部 { $count } 個項目嗎？此動作無法復原。
dialog-empty-recycle-bin-aria = 清空資源回收筒
