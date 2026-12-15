# 無人值守 24 小時總結（2026-12-14 20:54 ～ 12-15 20:55）

計畫：[`docs/UBUNTU_SUPPORT_PLAN.md`](../UBUNTU_SUPPORT_PLAN.md)。交接與完整功能狀態：[`LINUX_HANDOFF.md`](LINUX_HANDOFF.md)。

## 結果

- master：`1ac758d`（計畫）→ `764a216`，49 個 commit。L0–L5 與後續工作全部合入；所有臨時 worktree 已刪，主 checkout 已同步。
- vendor/gpui-ce 指標 `cc31db5`（fork main 上；含 Linux 自訂 MIME 剪貼簿、X11 對外拖曳、IME 游標位置）。
- 無仍在執行的子對話。

| 線 | 內容 | 報告 |
|---|---|---|
| L0 | workspace 在 Linux 編譯、`explorer-shell-linux`、gpui_linux（Wayland／X11）、XDG 路徑、單一實例、網址列與 IME | [L0_DONE](L0_DONE.md) |
| L1 | 檔案操作、freedesktop 垃圾桶、剪貼簿與拖放（與 Nautilus 互通，Wayland＋X11） | [L1_REPORT](L1_REPORT.md)、[L1_DECISIONS](L1_DECISIONS.md) |
| L2 | MIME／圖示主題／縮圖／預覽／開啟方式／GPUI 右鍵選單 | [L2_REPORT](L2_REPORT.md) |
| L3 | 此電腦、掛載與退出、搜尋、資料夾大小（inotify 索引）、鎖定行程、權限、主題 | [L3_REPORT](L3_REPORT.md)、[L3_DECISIONS](L3_DECISIONS.md) |
| L4 | `.so`／Lua 外掛、sealed 套件、7z、ADB、SFTP、uitest、`.deb`／tarball、README 三語 | [L4_REPORT](L4_REPORT.md) |
| L5 | 下拉選單、欄標題選單、broker 狀態、鎖定行程入口、X11 IME、全功能驗收、效能量測 | [LINUX_HANDOFF](LINUX_HANDOFF.md) |
| 後續 | 10 萬筆資料夾全量載入 88–98 s → 0.74 s（共用程式）；SFTP 空白使用者名稱測試 | LINUX_HANDOFF 第 3、5 節 |

## 未完成／未驗證

- Windows 端：本機沒有 MSVC，app／ui／shell-win 等無法對 Windows target 編譯。請照 LINUX_HANDOFF 第 6 節在 Windows 建置確認，特別是第 5 點「10 萬筆全量載入對照」。
- 環境限制未實機：plocate（無資料庫）、FTP、Google Drive（無伺服器）、AT-SPI 無障礙、分數縮放。
- 已知限制（LINUX_HANDOFF 第 5 節）：衝突無對話框、拖放不看修飾鍵、SFTP 只能 22 埠、資料夾大小快取只在記憶體等。
- clippy `-D warnings`：master 原本就有約 1100 個 pedantic 警告（各平台皆然），只確認新改動行沒有新增。

## 督導期間處理的事

- 2026-12-14 21:4x：heavy.lock 被 rUnrealInsights 的巢狀 `flock` 孤兒行程自我死結卡住，依 PID 停掉後恢復。
- 「網址列無法輸入」（L0 已知問題）交回 L0 修好；L5 因 cron 回合不能開新 session，由 L2 session 接手；後續效能工作由 L3 session 接手。
- 抽查所有 commit：無 force／ours、無 submodule mode change；Windows 端改動皆為 `cfg` 搬移或以 `cfg!(windows)` 保持原行為。
