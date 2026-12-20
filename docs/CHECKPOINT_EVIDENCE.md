# 2026-07-26 checkpoint evidence

## 2026-12-20 延後配置 DirectX 材質後的同機重測

- 採原本交錯比較的 12 點取樣設定。最新 SuperDesktop 在同一台 Windows 11 私有桌面跑完第一輪，開始選單關閉與開啟時的私有記憶體 P95 分別為 106.63 MiB 與 127.55 MiB，兩階段各三個程序。WinRust v0.8.7 的 `topbar --preview start` 接著三次以 `0xC0000005` 結束，其中一次已開啟視窗但在暖機期間結束。該次未完成雙方對照。
- SuperDesktop 取樣與 WinRust 啟動錯誤位於 `SuperDesktop/target/paired-start-current-1797747030288`。此處的單輪資料與前幾節的預覽比較使用的暖機和取樣長度不同，應各自解讀。

## 2026-12-20 SuperExplorer 啟動後的 broker 與 worker 程序數

- Windows 11 build 26300 私有桌面使用同一套 release 執行檔，每輪建立新的應用程式設定、外掛狀態和空白資料夾。開啟後立即取樣兩輪，等待 18 秒再取樣兩輪，每輪 12 個樣本。四輪取樣均為 `SuperExplorer`、一個 `explorer-extension-broker` 和一個 `explorer-extension-worker`，且均正常退出。留在背景的兩個程序用於預熱檔案右鍵選單，測試期間未啟用檔案預覽。
- 一開始的兩輪，整棵程序樹的私有記憶體 P95 為 278.13–279.38 MiB，worker 約 23.15–24.43 MiB，平均 CPU 為單一邏輯核心的 8.06–10.04%。暖機後整棵程序樹為 191.99–192.76 MiB，worker 約 17.80–17.98 MiB，broker 約 0.89 MiB。暖機後的兩輪均未量到 broker 或 worker 的 CPU 時間增加。
- 使用 `SuperDesktop/scripts/PrivateDesktopFixture.cs` 啟動隔離 GUI，並以 `SuperDesktop/scripts/measure-desktop-process-tree.ps1` 取樣。測試未重新安裝套件，執行檔雜湊、診斷和各次取樣位於 `target/native-marker-coordination-322d2c9f/broker-idle-1797746851316`。

## 2026-12-20 SuperExplorer 共用外掛狀態下的並行啟動

- 瀏覽器測試初次並行啟動兩個一般組建的視窗時，其中一個因外掛標記狀態錯誤退出。用隔離目錄讓 8 個執行緒同步啟動、執行呼叫與結束，連續 8 輪可重現誤拒及狀態讀取錯誤。
- 啟動掃描、確認復原及結束清理現在依同一個狀態目錄取得互斥檔案鎖。鎖檔位於標記目錄旁，保留既有標記格式。異常的鎖檔會拒絕使用並保留原檔。
- Windows release 的外掛標記測試通過 20 項，包含並行壓力測試、異常鎖檔、既有當機紀錄與安全模式確認。完整外掛主機套件為 306 項通過、2 項失敗、1 項略過。從改動前重現相同兩項檔案串流授權測試失敗。
- 一般 release 與 `uitest-support` release 建置通過。Chrome 159 與 Firefox 162 各兩次啟動兩個實際的 SuperExplorer GUI 視窗，為每組視窗共用一個隔離外掛狀態目錄。每輪確認兩個外掛啟動記錄均已建立、兩個視窗均未進入安全模式，並在保留兩個原視窗的情況下選中下載檔。兩套瀏覽器分別測試前景及背景分頁，另用 Chrome 複驗每視窗有獨立外掛狀態目錄的流程。
- 使用 `scripts/verify-browser-download-reveal.py --shared-extension-state` 可重跑共用狀態案例。測試專用的安全模式探針用獨立暫存檔發布，讓同時啟動的兩個視窗都能寫入。原始紀錄位於 `target/native-marker-coordination-322d2c9f` 下的 `shared-browser-1797746688728` 及 `repeat-browser-1797746729818`。GUI 測試沿用登入工作階段的 Windows Shell，正式 Shell 接管仍待驗收。

## 2026-12-20 瀏覽器下載選檔直接重用背景分頁

- SuperExplorer 向 Windows Shell 登錄視窗內仍開啟的本機資料夾，重複路徑只登錄一次。分頁關閉或改到其他資料夾時撤銷對應登錄。收到背景資料夾的選檔要求時，使用既有的分頁比對與選檔流程切回該分頁。
- Chrome 159.0.8154.108 和 Firefox 162.0.1 實測各開啟兩個 SuperExplorer 視窗。目標視窗原有兩個分頁，瀏覽器選檔後切回下載分頁並選取 `下載 β.txt`。目標視窗仍是原本兩個分頁，另一個含同名檔案的視窗維持零選取，兩個視窗均保留原控制代碼，也無備援啟動紀錄。兩套瀏覽器另通過前景分頁複驗。報告位於 `target/browser-reveal-background-1797745599649` 與 `target/browser-reveal-active-1797745623337`。
- 五項 Shell 選檔測試通過，包括同一視窗同時登錄兩個資料夾、撤銷其中一個後另一個仍可選檔，以及 Chrome 型式的 PIDL、釘選變化和常駐程序的冷啟動與退出。
- 用 `--background-tab` 搭配本文件下節的 `--explorer` 參數可重跑背景分頁案例。GUI 使用包含原有工作樹修改的 `uitest-support` 組建，為每個測試視窗隔離外掛及使用者狀態。測試沿用登入工作階段的 Windows Shell，正式 Shell 接管仍待獨立實測。

## 2026-12-20 Chrome 與 Firefox 重用現有視窗選取下載檔

- Chrome 159.0.8154.108 與 Firefox 162.0.1 在 Windows 11 的登入工作階段用獨立瀏覽器設定檔下載 `下載 β.txt`，再從無視窗瀏覽器的下載清單發出「在資料夾中顯示」。兩輪各有兩個實際的 SuperExplorer 視窗。Windows UI Automation 確認已有下載資料夾的視窗選取一個項目，另一個有同名檔案的視窗維持零選取。兩個原視窗的控制代碼及程序編號都保留，也沒有出現備援啟動記錄。原始報告位於 `target/browser-reveal-warm-1797745106701`。
- 由 WebDriver 按下按鈕到 UI Automation 確認選取，兩輪分別為 844 ms 和 1,094 ms，包含瀏覽器操作與 UI Automation 程序啟動。原有的兩個冷啟動參數測試也重跑通過，記錄位於 `target/browser-reveal-cold-recheck-1797745106701`。
- 初次並行啟動遇到一般組建的共用外掛標記狀態拒絕。通過的測試用 `cargo build --locked --offline --release -p explorer-app --bin SuperExplorer --features uitest-support` 建置 GUI，並核對每個視窗都使用各自的測試外掛狀態目錄。重跑時為 `scripts/verify-browser-download-reveal.py` 加上 `--explorer target/release/SuperExplorer.exe`。本輪沿用 Windows Shell 和獨立的測試資料夾，正式 Shell 接管後的流程仍待實機複驗。

## 2026-12-20 Chrome 與 Firefox 下載後交接選檔

- Windows 11 build 26300 上的 Chrome 159.0.8154.108 與 Firefox 162.0.1 各用獨立設定檔及無視窗模式，從本機 HTTP 測試頁下載 `下載 β.txt`。在兩套瀏覽器的下載清單點選「在資料夾中顯示」後，目前工作樹建置的 `superexplorer-shell-reveal.exe` 各交給測試接收端兩個引數，分別為 `/select,` 和包含中文資料夾及 Unicode 檔名的完整路徑。兩筆都逐字比對通過。原始資料位於 `target/browser-shell-reveal-1797744171988/chrome-verified` 與 `target/browser-shell-reveal-1797744171988/firefox-verified`。
- 私有 Windows 桌面上的 Chrome 未取得選檔交接，同一桌面的原生 Shell 對照也回傳 `0x80004004`。成功的測試使用正常登入工作階段的 Shell 和瀏覽器的無視窗模式。這輪驗證瀏覽器到常駐程序及冷啟動引數，正式接管與實際 GUI 視窗選取仍待生產模式複驗。
- 同一版常駐程式另通過三項 Windows 原生測試，涵蓋目標資料夾已有兩個已註冊視窗、釘選改動後即時更新註冊，以及兩個冷啟動選檔後關閉監督管線即結束。另有兩項路徑比對測試通過。
- `scripts/verify-browser-download-reveal.py` 可在裝有 Rust、Selenium 和對應 WebDriver 的 Windows 登入工作階段重跑。傳入 `chrome` 或 `firefox`，以及 `--executable`、`--driver`、`--reveal` 和新的 `--output` 目錄。測試會建立自己的瀏覽器設定檔和測試接收端。 [ChromeDriver 版本選擇](https://developer.chrome.com/docs/chromedriver/downloads/version-selection) [geckodriver 0.37.1](https://github.com/mozilla/geckodriver/releases/tag/v0.37.1)

## 2026-12-20 DirectX 縮放與開始選單首繪複驗

- Windows 11 私有桌面分別使用 DirectComposition 和 HWND 交換鏈。兩個模式各通過六個畫面，涵蓋純底色、首次繪製向量路徑、向量路徑加巢狀內容模糊及背景模糊、放大後重繪、縮小後回到純底色，以及縮小後單獨套用模糊。測試確認繪製尺寸及 Direct3D 記錄，未逐像素比對。376 項單元測試通過。原始資料位於 `SuperDesktop/target/directx-targets-smoke-1797743945652`。
- 對照版和延後配置暫存材質版共用工作列主機，依舊、新、新、舊各開關開始選單十次。舊版暖開首繪中位數為 17、15 ms，新版為 16、14 ms。兩輪的最慢暖開分別為 20、19 ms 及 18、16 ms。這裡量測滑鼠放開訊息至首繪，原始資料位於 `SuperDesktop/target/start-lazy-latency-abba-1797743820239`。

## 2026-12-20 DirectX 延後配置路徑與模糊暫存材質

- DirectX 視窗只在場景首次繪製路徑或使用模糊濾鏡時配置對應的暫存材質。視窗調整大小或重建裝置後，暫存材質依新的尺寸在首次用到時重新建立。
- Windows 11 私有桌面用同一套工作列、開始選單、主機和取樣設定量測前後各兩次。完整開始選單開啟時的私有記憶體 P95 由 230.06–230.58 MiB 降至 127.42–127.64 MiB，關閉後由 159.36–161.92 MiB 降至 125.03–125.06 MiB。開啟時的工作集仍約 159–164 MiB。兩版皆有三個程序。候選版數據位於 `SuperDesktop/target/start-lazy-directx-1797743342268`，對照版位於 `SuperDesktop/target/start-render-attribution-1797743068432`。
- 另外從實際工作列按鈕開關開始選單十次，暖開首繪中位數為 17 ms，最慢一次 127 ms，其中該次從開始處理到首繪為 17.4 ms。此輪涵蓋開始選單正常繪製與關閉，向量路徑和模糊效果在視窗縮放後的實機畫面仍待獨立複驗。

## 2026-12-20 開始選單記憶體的繪製與圖示拆解

- 同一個 SuperDesktop release 在 Windows 11 私有桌面輪流開啟完整選單、停用圖示載入的選單，以及相同尺寸的純底色視窗，各兩輪。應用程式清單的背景載入在三種模式都照常執行。開啟前私有記憶體 P95 約 128–130 MiB，完整選單開啟時為 230.06–230.58 MiB，停用圖示時為 218.20–218.46 MiB，純底色時為 209.78–209.81 MiB。即使只畫底色，開啟視窗仍增加約 81 MiB。
- 關閉五秒後，純底色模式回到 130.32–130.60 MiB，完整選單仍為 159.36–161.92 MiB。此測試使用六個取樣點並啟用動作紀錄，與上一輪的取樣設定有異。原始資料位於 `SuperDesktop/target/start-render-attribution-1797743068432`。

## 2026-12-20 開始選單的私有記憶體與 WinRust 預覽

- 同一台 Windows 11 build 26300 以 SuperDesktop、WinRust、WinRust、SuperDesktop 的順序執行隔離預覽。SuperDesktop 工作列的私有記憶體 P95 為 118.46–118.95 MiB，開啟開始選單後兩輪均為 176.44 MiB，增加 57.49–57.98 MiB。額外配置集中在介面主程序。全程有三個程序，未發出檔案搜尋，也未啟動 MFT 索引查詢程序。開啟前的平均 CPU 為單一邏輯核心的 7.06–7.89%，開啟後為 6.50–6.92%。
- WinRust 從 v0.8.7 原始碼建置，使用其 `topbar --preview start`，只啟動開始面板。兩輪量得單一程序、17.76–18.15 MiB 私有記憶體 P95，取樣期間未量到 CPU 增量。有一輪首次啟動以 `0xC0000005` 結束，重試成功。兩套預覽涵蓋的功能不同，完整工作列與 Shell 仍需同模式比較。原始資料與執行檔雜湊位於 `SuperDesktop/target/paired-start-1797742737277`。 [WinRust v0.8.7](https://github.com/Lemxy/WinRust/releases/tag/v0.8.7)

## 2026-12-20 開始搜尋選取與退格

- 搜尋框有焦點時可用 Ctrl+A 選取整段查詢，之後直接輸入或刪除。退格以完整字素為單位處理組合字元與表情符號。文字替換與選取刪除包含 UTF-16 範圍測試。
- 375 項既有測試、1 項新增測試與 release 建置通過。Windows 11 私有桌面從開始及工作列搜尋開啟同一入口，實際送出組合字元與一次退格後恢復計算結果，清除後也在 5 ms 內結束隔離的舊索引查詢。Ctrl+A 的實體按鍵、選取外觀與中文 IME 互動仍待互動桌面複驗。紀錄位於 `SuperDesktop/target/start-input-editing-1797741981454`。

## 2026-12-20 開始選單清除搜尋與取消索引查詢

- 開始選單搜尋框有文字時會顯示「清除搜尋」。清除後保留原本的開始選單頁面，焦點回到搜尋框，並取消正在執行的背景查詢。工作列搜尋等共用入口沿用同一個搜尋框。
- Windows 11 私有桌面用刻意延遲的索引查詢重現舊查詢仍在執行。點擊清除後，本機舊結果消失，隔離的索引查詢程序約 14 ms 後結束。接著輸入新查詢可以取得新索引結果，舊結果未回到畫面。375 項測試與 release 建置通過。紀錄位於 `SuperDesktop/target/start-clear-search-925cda2f45294c35b0e44d500f60ba1b`。
- 四輪私有桌面預覽共用相同的服務程序，依舊版、新版、新版、舊版交替量測。開始選單暖開首繪中位數舊版兩輪皆為 17 ms，新版為 16 ms、18 ms，兩版單次最高均為 20 ms。每輪平均閒置 CPU 舊版為單一邏輯核心的 6.0–6.8%，新版為 5.4–5.8%。私有記憶體 P95 分別為 130.04–131.39 MiB 與 129.19–130.48 MiB，峰值均為三個程序。每版只量測兩輪，原始數據在同一紀錄目錄的 `comparison/comparison.json`。

## 2026-12-20 網路與電源面板的 Windows 設定入口

- 「網路與電源」面板提供「網路設定」及「電源設定」按鈕，分別開啟 Windows 的網路與網際網路、電源與睡眠頁面。Wi-Fi 清單與電源狀態仍由原有主機提供。開啟設定時會請求顯示視窗，且無需向 Windows 保留新程序的控制代碼。 [Windows 設定 URI](https://learn.microsoft.com/en-us/windows/apps/develop/launch/launch-settings)
- Windows 11 私有桌面用 UI Automation 找到工作列與兩個按鈕，再以滑鼠訊息點擊。每次點擊各派送一次正確的 URI。隔離測試使用記錄替身，實際 Settings 視窗顯示仍待互動桌面複驗。另在試用的專用狀態主機中斷後，工作列約 793 ms 收到新主機的狀態。358 項 Windows 平台、工作列介面及桌面程式測試通過，release 建置及 20 種語系的新增按鈕文字驗證通過。紀錄位於 `SuperDesktop/target/network-power-settings-119d5dfdc8aa4744881b8abc850dda52`。

## 2026-12-20 從磁碟用量在 SuperExplorer 開啟根目錄

- Windows 11 私有桌面從工作列右鍵開啟「系統效能」，進入「磁碟用量」後分別點擊 C 槽和 D 槽的開啟按鈕。隔離的 SuperExplorer 子程序各自顯示預期的根目錄項目，結束後的工作階段記錄也逐一確認為所選根目錄。驗證只讀取兩個磁碟的根目錄，測試設定與記錄皆寫入獨立目錄。
- `SuperDesktop/scripts/verify-disk-usage-handoff.ps1` 可用指定的 SuperExplorer 執行檔及磁碟重跑這條流程。Explorer bridge、Windows 平台、工作列介面與桌面程式共 374 項測試通過。兩次實測使用相同的 SuperExplorer release 產物，雜湊與紀錄位於 `SuperDesktop/target/disk-usage-handoff-b170258bbc52480abb462b9c695f29c6`。

## 2026-12-20 程序記憶體顯示私有配置合計

- 「程序記憶體」依目前選取的範圍顯示私有配置合計及成功讀取的程序數。相關程序沿用執行檔名稱篩選，會包含各個正在執行的實例。無法讀取的程序仍列出，只有已讀取的私有配置計入合計。各列仍分別顯示私有配置及工作集。 [Windows 程序記憶體計數器](https://learn.microsoft.com/en-us/windows/win32/api/psapi/ns-psapi-process_memory_counters_ex)
- Windows 11 私有桌面從工作列右鍵開啟系統效能，以 UI Automation 切換相關程序與所有程序，確認兩個範圍均顯示本身的合計和讀取範圍。Windows 平台、工作列介面與桌面程式共 358 項測試通過，release 建置及效能分頁取樣複驗通過。新增文字通過全部 20 種語系的解析測試。
- 完整語系套件仍有兩項既有失敗，分別為既有桌面訊息缺少對應翻譯及 CPU 群組文字的測試參數缺漏。已從改動前的提交重現。紀錄位於 `SuperDesktop/target/process-memory-summary-f6fe482834f7487494d47f280b1d367f`。

## 2026-12-20 系統效能只在總覽取樣

- 總覽開啟時，每秒在背景讀取 CPU、實體記憶體與程序數量。切到程序記憶體或磁碟用量時停止總覽取樣。回到總覽後，CPU 百分比以重新取得的兩個樣本計算。程序記憶體和磁碟用量繼續在進入分頁或按重新整理時各載入一次。
- Windows 平台、工作列介面與桌面程式共 356 項測試通過，release 建置通過。兩輪 Windows 11 私有桌面預覽驗證相同效能視窗會重用、總覽在兩個明細分頁均停止取樣、返回後取得新樣本，以及視窗正常關閉。紀錄位於 `SuperDesktop/target/performance-sampling-9981717710864ac5b936d0f03c2278cf`。
- 四輪隔離工作列預覽使用相同服務程序，依舊版、新版、新版、舊版交替量測。每輪平均閒置 CPU 舊版為單一邏輯核心的 5.76–7.11%，新版為 5.74–6.33%。私有記憶體 P95 分別為 128.80–130.51 MiB 與 128.67–129.79 MiB，峰值均為三個程序。開始選單暖開首繪中位數為 16–19 ms 與 17–21 ms，單次最高為 19 ms 與 26 ms。每版只有兩輪，此比較記錄正常工作列預覽，未量測效能明細分頁的 CPU 差異。原始數據在同一紀錄目錄的 `comparison/comparison.json`。

## 2026-12-20 解除安裝前確認通知套件的歸屬與移除結果

- 獨立與合併解除安裝器先核對目前 Windows 使用者的通知套件外部安裝路徑，再以完整套件名稱移除。套件不存在時可繼續解除安裝。若套件屬於其他目錄、查詢或移除失敗、或移除後仍有登錄，解除安裝會停止並保留安裝檔案。合併版在停止或移除 MFT 服務前完成這項檢查。 [Microsoft Remove-AppxPackage](https://learn.microsoft.com/en-us/powershell/module/appx/remove-appxpackage)
- Windows PowerShell 5.1 與 PowerShell 7 各通過 6 項解除登錄和 14 項安裝回復案例。13 項 NSIS 元件案例通過，包含移除失敗時保留兩個元件檔案，以及修復故障後重新執行解除安裝。MFT 服務生命週期契約通過。唯讀探測亦確認目前有一筆真實通知套件登錄，且它拒絕無關安裝目錄。
- 獨立與合併安裝器的 NSIS `/WX` 建置通過，取出的通知套件腳本與原始碼雜湊相符。實際解除登錄使用替身驗證，整套 MSIX 解除安裝仍待隔離 Windows 實測。紀錄位於 `target/installer-unregister-1797738191228`。

## 2026-12-20 安裝失敗時回復新增的通知套件憑證信任

- SuperDesktop 安裝或升級失敗後，已成功回復套件登錄時，會撤除本次新增的通知套件憑證信任。安裝之前已存在的信任會保留。套件登錄回復失敗時會保留信任與可用的檔案備份，供後續復原。 [Windows PowerShell 憑證提供者](https://learn.microsoft.com/en-us/powershell/module/microsoft.powershell.security/about/about_certificate_provider)
- Windows PowerShell 5.1 與 PowerShell 7 各通過 14 項隔離案例，包括簽章驗證失敗、檔案被鎖定、首次部署失敗、升級回復及信任撤除失敗。套件部署與憑證存放區使用替身，安裝檔案的備份與還原使用實際檔案。另有 12 項 NSIS 元件選擇案例與 22 項 Shell 安裝器和 Guardian 測試通過。
- 獨立與合併安裝器均以 NSIS `/WX` 封裝，取出的回復腳本 SHA-256 與原始碼一致。用合併安裝器取出的程式執行 Shell 接管預檢及 Guardian 探測，確認未修改目前使用者的 Shell 值或建立回復檔。實際的 MSIX 部署、憑證存放區回復與重啟接管仍待在隔離 Windows 實測。紀錄位於 `SuperDesktop/target/installer-trust-rollback-f103b1dea6b84d9abdfc732c5fa686ca`。

## 2026-12-20 移除螢幕時關閉工作列的浮動面板

- 工作列與螢幕解除連結時，會關閉該工作列開啟的開始選單、視窗預覽、跳躍清單、工作檢視、通知溢出及系統浮動面板。開始選單關閉前仍會儲存已調整的尺寸。集中設定視窗可繼續操作。
- Windows 11 私有桌面用模擬的第二螢幕執行兩輪。移除前，快捷鍵會重用第二螢幕上的開始選單。移除後，原選單視窗已關閉，快捷鍵會在主螢幕開啟。接回後，原工作列可重新開啟開始選單。Release 建置通過，Windows 平台與桌面程式共 237 項測試通過，包含跨螢幕視窗分組。另通過工作列停駐、設定重啟保存及視窗遮蔽更新的隔離複驗。實體熱插拔仍待實測。紀錄位於 `SuperDesktop/target/taskbar-detached-popups-cefc1e55c27541618c8169b76e441b47`。

## 2026-12-20 虛擬桌面視窗遮蔽與工作列更新

- Windows 11 私有桌面重複三次新增、DWM 遮蔽、解除遮蔽及關閉測試視窗。工作列的應用程式按鈕依序出現、消失、恢復及移除。從呼叫遮蔽操作到工作列更新為 31–32 ms，解除遮蔽同為 31–32 ms。三輪時鐘皆持續更新，工作列每輪只複製一次設定快照。[Microsoft DWM 視窗屬性](https://learn.microsoft.com/en-us/windows/win32/api/dwmapi/ne-dwmapi-dwmwindowattribute)
- Windows 平台與桌面程式共 237 項測試通過，原生測試確認兩種遮蔽通知在下一次定期全量掃描前更新視窗清單。Release 建置通過。測試只操作專用視窗，互動桌面的 Win+Ctrl+方向鍵切換和真實跨桌面移動仍待實測。原始紀錄位於 `SuperDesktop/target/virtual-desktop-events-2ba7a6a85cd446219d181e036e4be9c2/verified-1` 至 `verified-3`。

## 2026-12-20 工作列補查全螢幕狀態

- 工作列因前景全螢幕視窗而隱藏時，每約 500 ms 複查一次前景狀態。若漏掉視窗通知，仍可發現全螢幕已退出或切換。正常閒置且視窗監聽有效時，仍由視窗事件更新。DWM 已遮蔽的視窗也不再被當作可見的全螢幕視窗。
- 237 項 Windows 平台與桌面程式測試及 release 建置通過，涵蓋補查期限、全螢幕篩選、螢幕識別及原生工作列恢復時的座標。
- 在 Windows 11 私有桌面驗證工作列會反映測試視窗的新增與關閉，16 次工作列呈現只複製一次視窗清單。四種視窗狀態的工作列點選測試皆保留視窗座標，Windows 在私有桌面拒絕前景切換，實際全螢幕進出仍待互動桌面複驗。紀錄位於 `SuperDesktop/target/fullscreen-recheck-546a78d4b91f41c3b26112759e8a4296`。
- 新舊版使用同一組服務程序，依舊版、新版、新版、舊版交替量測。正常閒置時，每輪平均 CPU 舊版為單核心的 7.92–7.99%，新版為 5.74–7.00%。私有記憶體 P95 分別為 128.27–130.06 MiB 與 128.68–128.80 MiB，每輪最多三個程序。開始選單暖開中位數分別為 16–17 ms 與 16–18 ms，單次最高分別為 19 ms 與 26 ms。每個版本只量測兩輪，數字僅記錄這次預覽的觀測結果。

## 2026-12-20 從工作列右鍵設定切換停駐位置

- Windows 11 私有桌面從工作列右鍵設定頁切換「工作列位置」，以原生客戶區座標確認工作列當場從底部移到頂端。切換後與重啟後，搜尋開啟的開始選單皆在頂端工作列下方 15 個實體像素。
- 重啟後開啟頂端工作列的右鍵設定，切回底部時恢復原有座標，開始選單也回到工作列上方。與高對比及減少動態效果合併驗證通過，頂端及底部的定位單元測試通過。
- 頂端開始選單的十次點擊量測中，暖開首繪中位數為 17 ms，最大 19 ms。證據位於 `SuperDesktop/target/taskbar-docking-616ee41cfa044bc4b70d0afd905b802d`。
- `SuperDesktop/scripts/verify-taskbar-settings-entry.ps1 -VerifyDocking` 驗證的是保留 Windows 桌面的預覽。正式 Shell 模式的工作區保留仍待獨立驗收。

## 2026-12-20 從工作列右鍵設定高對比與減少動態效果

- 工作列接到外觀變更時，會記錄實際採用的外觀，再重繪各視窗。Windows 11 私有桌面使用正式工作列右鍵設定頁，捲動到外觀區，開啟高對比及減少動態效果。兩個開關儲存在隔離設定檔。
- 重新啟動預覽後，設定頁仍顯示兩個開關已開啟。測試也檢查工作列在高對比套用後有新畫面，並複驗開始選單能從搜尋圖示開啟。373 項單元測試及 release 建置通過。
- `SuperDesktop/scripts/verify-taskbar-settings-entry.ps1 -VerifyAppearance` 可重跑驗證。未開啟外觀測試的原有設定流程及開始選單捲軸拖曳也通過。證據位於 `SuperDesktop/target/taskbar-appearance-entry-f339a023caf9437e904a7b6ddde0ad09`。

## 2026-12-20 從工作列右鍵開啟集中設定

- Windows 11 私有桌面右鍵點擊實際工作列空白區，從選單開啟「工作列設定」。在設定頁將搜尋從隱藏改為圖示，並關閉開始選單應用程式分類。新出現的搜尋圖示可立即開啟開始選單，原先顯示的「開發工具」分類已隱藏。
- 使用同一隔離設定檔重開預覽，右鍵仍可開啟設定頁，兩項設定保留且繼續生效。137 項工作列介面與設定儲存單元測試通過。驗證腳本為 `SuperDesktop/scripts/verify-taskbar-settings-entry.ps1`，證據位於 `SuperDesktop/target/taskbar-settings-entry-405c081796d747bca5f0a22b74009158`。

## 2026-12-20 從開始搜尋定位並選取檔案

- `verify-start-folder-handoff.ps1 -VerifyReveal` 加測開始搜尋結果的右鍵「開啟檔案路徑」。Windows 11 私有桌面使用 SuperExplorer 工作樹的 debug 建置，驗證啟動橋接開啟包含中文、重音字母、空格、括號與表情符號的目標。檔案清單同時顯示對照檔，UI Automation 驗證只選取指定的檔案。
- 這輪使用獨立設定及冷啟動程序，並複驗從開始搜尋直接開啟兩個資料夾。已開啟視窗的瀏覽器下載定位另有先前的原生測試紀錄。
- 啟動橋接的 Unicode 路徑參數測試與 SuperExplorer 的兩項選檔命令解析測試通過。隔離結果及執行檔 SHA-256 位於 `SuperDesktop/target/start-file-reveal-5260a6209e184a49b8d6d51f1645489c`。

## 2026-12-20 從開始搜尋開啟真實 SuperExplorer 視窗

- Windows 11 私有桌面透過開始按鈕輸入並選擇「下載」及「專案 å & [文件]」。正式啟動橋接各自啟動一個 SuperExplorer 測試程序，實際看到兩個資料夾內不同的測試檔案列，包含中文、重音字母和表情符號。測試確認視窗屬於橋接啟動的程序。
- SuperExplorer 使用當前工作樹的 debug 建置，包含原有本機編輯。測試使用獨立設定、執行檔副本及自動關閉。這輪涵蓋冷啟動，既有視窗重用另有原生測試紀錄。
- 已知資料夾備援搜尋複測處理「下載」花費 78 ms。開始按鈕及工作列搜尋共用輸入的複測也通過，啟動橋接與資料夾重用參數共 17 項單元測試通過。實際交接腳本為 `SuperDesktop/scripts/verify-start-folder-handoff.ps1`。紀錄與執行檔 SHA-256 位於 `SuperDesktop/target/start-folder-handoff-9a78c0e3d2cc429c89cae6f2c96dbcbc`。

## 2026-12-20 啟動器快捷鍵重用已開的開始選單

- Windows 鍵與搜尋快捷鍵先找已開啟開始選單的工作列。第二螢幕上已有開始選單時，搜尋快捷鍵在同一視窗將焦點交給搜尋框，Windows 鍵關閉該視窗。沒有已開啟的開始選單時，沿用現有的工作列選擇。
- Windows 11 私有桌面用模擬的第二螢幕驗證相同的快捷鍵路由。搜尋前後的視窗識別一致，主螢幕沒有建立第二個開始選單，切換動作會關閉第二螢幕的視窗。全域快捷鍵的實體按鍵仍待正式 Shell 互動驗收。
- 私有桌面也透過實際的開始與搜尋按鈕及文字輸入訊息測試。從開始選單輸入 `=2+3` 得到 5，按搜尋後在同一視窗續輸入 `*4` 得到 14。關閉後直接用搜尋按鈕開啟，也可立即輸入 `=9*9` 得到 81。
- 355 項測試與 release 建置通過。開始按鈕暖開首繪中位數為 17 ms，最大 24 ms。紀錄位於 `SuperDesktop/target/launcher-entry-c855b8d2cece4f61b39a7faa654ac5d4`。

## 2026-12-20 通知區省下未變動的完整快照

- 通知區檢查沿用原有頻率，並附帶目前顯示的快照版本。版本相同時只回傳確認，通知內容有變動或主機重連時仍回傳完整快照。舊主機拒絕新格式時，該連線改用原有的完整快照請求。
- Windows 11 私有桌面確認真實通知區圖示可新增、移除，且主機重連後仍可操作。新版約 1.15 秒閒置期間收到兩次未變動確認及零次完整快照。另用 8 個 32×32 像素圖示測量單次回覆，完整快照為 146,614 bytes，未變動確認為 62 bytes，均含換行。
- 新版桌面搭配舊通知主機的複測也通過新增、移除及重連。同一段閒置期間回到兩次完整快照，確認版本混用時仍能更新通知區。
- Windows 11 預覽交錯比較的四輪均有三個程序。整棵程序樹的平均 CPU 以單一邏輯核心計，舊版為 7.18–7.89%，新版為 6.47–7.34%。通知主機本身分別為 1.44–2.15% 與 1.32–1.73%，範圍有重疊。私有記憶體 P95 分別為 130.02–130.65 MiB 與 129.13–130.24 MiB。
- 開始選單暖開首繪中位數在舊版兩輪均為 17 ms，新版兩輪均為 16 ms。暖開最大值分別為 20 ms 與 19 ms。
- 130 項應用程式、通知主機及通訊協定測試與 release 建置通過。紀錄位於 `SuperDesktop/target/notification-conditional-c089f70286184b3eb037fbeb8efda785`。

## 2026-12-20 工作列重用設定快照

- 工作列每次檢查先借用目前的設定。需要更新介面且設定有變動時才建立新的快照。時鐘、視窗及其他畫面變動沿用上一份工作列設定。
- Windows 11 私有桌面建立及關閉測試視窗，工作列正常更新，時鐘持續運作。14 次畫面同步只建立 1 份設定快照。212 項桌面程式與工作列測試及 release 建置通過。
- 從開始選單釘選程式至工作列、實際啟動，再取消釘選均通過。37 次畫面同步共建立 3 份設定快照，對應初始設定與兩次釘選變更。測試會等重新開啟的開始選單公布可點擊的區段及項目，消除了原本在 UI Automation 樹尚未就緒時的誤判。
- Windows 11 預覽的四輪閒置測試皆有三個程序。整棵程序樹的平均 CPU 以單一邏輯核心計，舊版為 6.05–6.06%，新版為 5.38–6.14%，兩組範圍重疊。私有記憶體 P95 分別為 132.36–132.90 MiB 與 129.38–131.96 MiB。
- 開始選單暖開首繪中位數舊版為 15–16 ms，新版兩輪皆為 15 ms。暖開最大值分別為 24 ms 與 18 ms。記錄位於 `SuperDesktop/target/taskbar-settings-reuse-d9afc6f12d3b460b98fc5cb262b35267`。

## 2026-12-20 工作列閒置與暖機後開始選單交錯比較

- `SuperDesktop/scripts/compare-desktop-previews.ps1` 以舊、新、新、舊順序執行兩組比較。閒置量測先暖機 5 秒，取樣 18 次。開始選單量測等工作列就緒後等待 5 秒，再以實際開始按鈕開關十次。結果保留每輪資料與各執行檔、相鄰主機的 SHA-256。
- Windows 11 私有預覽保留 Windows 桌面，兩版使用同一組相鄰主機。舊版為先前桌面傳輸比較的輪詢組，新版包含系統狀態、自動隱藏及工作列訂閱的喚醒改動。這個情境量測預覽程序樹，正式 Shell 接管需要獨立驗收。
- 閒置時四輪均有三個程序。全程序樹平均 CPU 以單一邏輯核心計，舊版為 5.23–6.16%，新版為 6.10–6.73%。主程序本身分別為 0.91–1.88% 與 1.95–2.47%。私有記憶體 P95 分別為 129.20–129.64 MiB 與 129.61–130.34 MiB。
- 舊版兩輪開始選單暖開首繪中位數為 17、18 ms，最大 22 ms。新版中位數為 15、16 ms，最大 26 ms。四輪的首次首繪為 15–16 ms。原始量測與 `comparison.json` 位於 `SuperDesktop/target/preview-compare-8bbdbfe1c9af4c679a2559f7eb9c4517`。

## 2026-12-20 開始選單實際拖曳右側捲軸

- Windows 11 私有桌面載入 96 個測試捷徑。將「所有應用程式」右側滑塊往下拖 270 個實體像素時，清單離開原位置，再拖回去可恢復原本第一列的位置。測試使用實際視窗滑鼠訊息。
- 開啟清單時兩次皆請求 11 個圖示。拖曳經過多個位置追加 31 個，另一輪使用滾輪追加 15 個。四項返回區域複測亦通過。返回測試中通知主機曾逾時，約 1.77 秒後重連並更新快照。
- `SuperDesktop/scripts/verify-start-viewport-icons.ps1 -UseScrollbar` 可重跑拖曳測試。共用測試滑鼠拖曳後，工作列釘選順序與三次啟動檢查也通過。紀錄位於 `SuperDesktop/target/start-scrollbar-verify-15b95a97cc994071bdc31d4c8547087e`。

## 2026-12-20 開始選單返回區域複驗

- Windows 11 私有桌面在「所有應用程式」及「開發工具」各執行兩次返回。點擊標題列最右側，或標題下方距選單左側 1 個實體像素的位置，四次皆回到已釘選首頁。
- `SuperDesktop/scripts/verify-start-back-navigation.ps1` 以選單內容區的實際螢幕座標測試點擊，避開原生視窗的縮放邊框。測試使用獨立設定和測試捷徑。證據位於 `SuperDesktop/target/start-back-0137cdcb3dec4cb6b560a5c77873e8e1`。

## 2026-12-20 工作列狀態訂閱依事件喚醒

- Shell 模式下，工作列狀態接收端等待快照、管線中斷、重連期限或退出通知，取代每 50 ms 檢查一次快照。連續快照仍只保留最近一份。介面沿用既有的工作列刷新節奏。
- Windows 11 測試結束該次啟動的工作列狀態主機，確認接收端從等候中收到管線關閉通知，並在 1,028 ms 後收到替換主機的快照，含原有的 1 秒重試間隔。訂閱探針在 5 秒閒置期間送出一次訂閱，未收到額外快照。實際測試使用獨立主機程序，正式 Shell 接管仍待互動驗收。
- 94 項單元測試、1 項實際主機重連測試，以及 release 建置通過。原始資料位於 `SuperDesktop/target/taskbar-wake-3670ad95b1784b55860188d312dcf454`。
- 同版的私有桌面預覽中，開始按鈕冷開首繪為 20 ms，暖開中位數為 19 ms，最大 22 ms。

## 2026-12-20 工作列自動隱藏共用更新迴圈

- 自動隱藏併入工作列原有的更新迴圈，減少一個每 50 ms 喚醒的計時器。工作列顯示期間，螢幕邊緣偵測執行緒會休眠。工作列隱藏後才喚醒執行緒，沿用 50 ms 的滑鼠位置取樣。關閉工作列時會通知休眠中的執行緒退出。
- 211 項桌面程式與工作列單元測試，以及 release 建置通過。
- Windows 11 私有桌面關閉自動隱藏，使用 Windows 執行緒計數器量測。螢幕邊緣偵測執行緒的切換次數，舊版在 10.69 秒內為 215 次，新版在 10.88 秒內為 0 次。兩版預覽均正常退出。實體滑鼠觸碰螢幕邊緣的顯示行為仍待互動桌面驗證。證據位於 `SuperDesktop/target/auto-hide-counters-44a2cb2e40384faeaf8de1e2fa397d27`。
- 同版底端開始按鈕冷開首繪為 18 ms，暖開中位數為 17 ms，最大 22 ms。

## 2026-12-20 系統狀態執行緒等到取樣時間或操作通知

- SuperDesktop 的系統狀態執行緒依下一次取樣的時間等待，取代原有每 50 ms 醒來檢查的迴圈。系統狀態仍每 500 ms 取樣。音量等操作與結束程式都使用原有的通知通道喚醒執行緒。
- 99 項桌面程式與系統狀態主機單元測試通過，涵蓋命令排序、音量整併，以及在長時間等待時收到通知即可結束。
- Windows 11 私有桌面實際停止該次預覽的狀態主機，工作列清除舊快照，並在 1,145 ms 後接收新程序的快照。預覽正常退出，紀錄位於 `SuperDesktop/target/status-deadline-0918363adf154f7abb4eb8d482513682/reconnect`。
- Windows 11 私有桌面依舊、新、新、舊交錯比較，每輪暖機 5 秒並取樣 18 次，均觀察到三個程序。舊、新版整棵程序樹的平均 CPU 分別為單一邏輯核心的 8.61–11.54% 與 8.91–9.94%，兩組範圍重疊。私有記憶體 P95 分別為 117.58–119.49 與 118.89–119.57 MiB。原始資料位於 `SuperDesktop/target/status-deadline-0918363adf154f7abb4eb8d482513682`。
- 同版底端開始按鈕冷開首繪為 24 ms，暖開中位數為 25 ms，最大 29 ms。

## 2026-12-20 桌面檔案操作依事件更新

- 桌面以檔案操作的開始、進度及完成訊號更新介面。閒置時等待訊號，取代原本每 50 ms 查詢一次傳輸狀態的迴圈。單一檔案傳輸最多每 50 ms 回報一次進度，快速連續的通知合併讀取，完成後重新整理桌面。
- 122 項桌面與桌面程式單元測試通過。Windows 隔離資料夾中實際複製含繁中名稱的測試檔，驗證接收端收到完成通知並保留正確的檔案內容。工作忙碌時拒絕新的操作也會送出通知。
- Windows 11 私有桌面使用同一張桌布，開啟完整桌面及工作列，依舊、新、新、舊交錯比較。每輪暖機 5 秒、取樣 18 次，均觀察到三個程序。舊、新版整棵程序樹平均 CPU 分別為單一邏輯核心的 8.79–11.27% 與 7.01–9.99%，本體分別為 3.34–3.89% 與 3.24–4.99%，兩組範圍有重疊。私有記憶體 P95 分別為 323.20–332.79 與 331.38–333.77 MiB。原始資料位於 `SuperDesktop/target/desktop-transfer-idle-a3a8dea5144a41f588a7ad8db7b70fc3`。
- 同版底端開始按鈕暖開首繪中位數為 17 ms，最大 20 ms。

## 2026-12-20 開始選單依清單可見範圍讀取圖示

- 「所有應用程式」、分類和搜尋結果會優先讀取可見區域前後的圖示。捲動時才排入新範圍，鍵盤選取到畫面外時會捲到該列。開啟另一個分類或變更查詢時，結果清單回到頂端。
- Windows 11 隔離試用的「所有應用程式」含 96 個測試捷徑。開啟時排入 11 次圖示讀取，大幅捲動後才追加 15 次。209 項桌面程式與工作列單元測試通過，包含捲到清單中段及清單縮短後的範圍計算。證據位於 `SuperDesktop/target/start-viewport-icons-final-1739493859bb4bdea7f862d74f7af487`。
- 同版底端開始按鈕暖開首繪中位數為 22 ms，最大 25 ms。以 `Calculator` 搜到「小算盤」花費 423 ms，以「下載」找到隔離的下載資料夾花費 70 ms。

## 2026-12-20 開始選單重開時重用應用程式圖示

- 開始選單在同一個 SuperDesktop 程序內共用最多 64 個應用程式圖示。有效圖示可在重開時直接顯示。已載入的圖示在 30 秒後重新查詢，查無圖示的結果保留 5 秒。檔案圖示沿用該次選單的快取。
- Windows 11 隔離桌面以一個釘選捷徑做舊、新、新、舊四輪比較。新版兩輪首次開啟在背景讀取圖示，後續各 9 次重開都在首繪使用已取得的圖示。暖開首繪中位數舊版為 18、19 ms，新版為 19、17 ms。208 項工作列和桌面程式測試通過，包含快取容量及成功、失敗結果的有效期。證據位於 `SuperDesktop/target/start-warm-icons-cfacae051de3440d9e7bdd0fcb5d87b8`。
- 一般分類版面快速關閉時，已開始讀取的應用程式圖示也會在完成後留下。最新版複測 9 次暖開，有 8 次首繪直接帶出 12–27 個圖示，暖開首繪中位數為 22 ms。單一釘選捷徑的 9 次暖開亦全部帶出圖示。

## 2026-12-20 拖曳調整工作列釘選順序

- 工作列可將已釘選的桌面程式拖到另一個釘選的位置。拖曳時顯示程式預覽與目標提示，放開後儲存新順序。拖到空白處只結束拖曳。
- Windows 11 隔離測試將三個釘選的第一個移到最後，確認剩餘項目依序前移。拖至空白處沒有新增排序紀錄，再點第一格兩次均啟動原第二個程式，重開後再點第一格仍啟動同一個程式。207 項桌面程式與工作列單元測試通過，工作列範例亦編譯通過。證據位於 `SuperDesktop/target/taskbar-pin-reorder-95eb9911f2e145c89444ea60b658f2af`。
- 同版複驗一般、最大化、最小化後還原的一般及最大化視窗，四組視窗外框與顯示狀態皆維持原值。隔離桌面拒絕切換前景焦點。底端開始按鈕暖開首繪中位數為 21 ms，最大 23 ms。

## 2026-12-20 從開始選單管理工作列釘選

- 開始選單會在背景辨識桌面執行檔及可直接啟動的 Windows 捷徑，右鍵提供「釘選到工作列」與「從工作列取消釘選」。工作列、開始選單各自保留釘選設定。帶有命令列參數、要求系統管理員權限或使用特殊啟動方式的捷徑仍可從原捷徑開啟。
- Windows 11 隔離測試從「公用程式與工具」選擇捷徑並釘到工作列，點擊新增項目後在程式所在資料夾啟動了含繁中與空格名稱的執行檔，接著從開始選單取消工作列釘選。原本的開始釘選仍保留，原有定位檔案及捷徑測試亦通過。357 項單元測試通過，包含已初始化 COM 執行緒上的捷徑處理及帶參數捷徑的分流。證據位於 `SuperDesktop/target/start-taskbar-pin-final-ab8c2dd57a4b4c78b370ee9625b7aee8`。
- 同版底端開始按鈕暖開首繪中位數為 20 ms，最大 23 ms。9 次暖開中有 8 次在首繪前備好應用程式清單。

## 2026-12-20 從開始選單開啟檔案位置

- 本機檔案與傳統應用程式捷徑的右鍵選單加入「開啟檔案路徑」。定位與開啟資料夾會在背景檢核路徑及啟動 SuperExplorer。SuperExplorer 接到獨立的 `/select,` 與完整路徑參數後沿用既有選檔流程。
- Windows 11 隔離桌面用正式開始選單分別定位應用程式捷徑及含繁中、空格、方括號和 `&` 的最近使用文件。測試接收端各收到一次完整的原生參數。檔案、應用程式與既有釘選的右鍵操作一併通過。證據位於 `SuperDesktop/target/start-reveal-final-dd8a0e48d172462db167e1a9da019d47`。
- 同版底端開始按鈕十次開關的暖開首繪中位數為 18 ms，最大 21 ms。9 次暖開中有 8 次在首繪前備好應用程式清單。
- 222 項單元測試通過。另以獨立 Windows 程序量測發現，第一次原生啟動使用的控制代碼數從 61 增至 66，後續 11 次維持 66。已調整啟動器測試，於暖機後檢查連續八次啟動是否累積控制代碼。原始驗證程式位於 `SuperDesktop/target/bridge-handle-observation-8425a1428053499587bc47baf8d31d75`。

## 2026-12-20 從開始選單右鍵管理釘選

- 在已釘選、最近使用、應用程式分類、所有應用程式與搜尋結果中，右鍵可開啟「釘選到開始」或「從開始取消釘選」。開始選單留在原頁，釘選變動沿用原有設定檔與鍵盤釘選路徑。
- Windows 11 隔離桌面按實際選單操作，先取消釘選「顯示設定」，再從「建議」把它釘回去，最後從「公用程式與工具」釘選隔離的應用程式捷徑。確認三次變動已寫入設定檔，最近使用項目仍保留。215 項桌面程式、工作列與語系單元測試通過。證據位於 `SuperDesktop/target/start-item-menu-6122522f8faa4dd4bda4d3f811965ed9`。
- 同版完成底端開始按鈕十次開關。從點擊到首繪的暖開中位數為 23 ms，最大 26 ms，9 次暖開中有 8 次在首繪前備好應用程式清單。

## 2026-12-20 開始選單重開時直接顯示應用程式清單

- 當一般應用程式與 Windows 套件的快取都還有效，而且已釘選與最近使用的項目都能從清單取得，開始選單重開時會直接以完整內容進行首繪。初次開啟、快取過期、背景刷新中或需要從磁碟還原歷史路徑時，選單會先顯示並在背景補齊項目。
- Windows 11 隔離桌面以實際按鈕測試上下停駐，各開關十次。底端與頂端各有 8 次暖開在首繪前備好清單，舊版皆為 0 次。底端與頂端暖開首繪中位數皆為 20 ms，舊版為 20 與 19 ms。新版最大值分別為 22 與 24 ms，舊版均為 21 ms。
- 206 項單元測試通過，涵蓋快取鎖定、過期及歷史項目需背景還原時的分流。最新版隔離試用用 `Calculator` 搜尋在 387 ms 找到「小算盤」，用「下載」在 67 ms 找到隔離的下載資料夾。證據位於 `SuperDesktop/target/start-warm-home-618bad0e9b704c80be502ff2795d6f5a`。

## 2026-12-20 工作列背景載入圖示

- 從 Windows 視窗和檔案讀取圖示的工作改在背景執行。工作列可先顯示、點擊，圖示到齊後只更新內容，按鈕寬度依目前的標籤設定決定。工作列快取會移除已關閉視窗及舊螢幕縮放尺寸的圖示，並保留同一個來源的查無圖示結果。
- Windows 11 隔離桌面使用同一組 16 個釘選項目交錯量測舊、新、新、舊四輪。從啟動程序到工作列就緒，舊版為 4,072、1,380 ms，新版為 1,305、1,158 ms。新版本的兩次開始按鈕從點擊至首繪為 22、24 ms，在圖示就緒前即完成。舊版本分別為 37、20 ms。每版各兩次，包含系統快取差異。
- 無釘選項目的閒置複測同樣交錯四輪，每輪暖機 5 秒後取樣 18 次，均觀察到三個程序。整棵程序樹平均 CPU 為單一邏輯核心的 9.43–11.52% 與 8.27–9.47%，兩組範圍有重疊。舊版私有記憶體 P95 約 130 MiB，新版為 131–133 MiB。工作集 P95 分別為 127–132 與 127 MiB。
- 345 項單元測試通過。正式隔離預覽確認了繁中及空格路徑的釘選圖示可從背景更新，關閉後可再次啟動程式。四種視窗狀態的切換測試仍保留外框與最大化狀態。隔離桌面拒絕前景焦點切換。證據位於 `SuperDesktop/target/taskbar-icons-d985fd2de6d94be19b3bb122253cb923`。

## 2026-12-20 工作列保留已釘選的桌面程式

- 已釘選的 Windows 桌面執行檔即使關閉所有視窗，仍照釘選順序顯示。左鍵和右鍵的「開啟」都能從原路徑啟動程式。若程式已在另一個螢幕執行，會還原並嘗試將現有視窗帶到前景，沿用保留位置與大小的切換路徑。尚未執行的程式不顯示執行中底線，右鍵可取消釘選。
- 344 項單元測試通過，包含釘選排序、同一路徑去重、沒有視窗的螢幕和右鍵動作。Windows 隔離桌面用含繁中與空格的路徑，實際從工作列連續兩次啟動並確認程式退出後仍可再開。證據位於 `SuperDesktop/target/taskbar-pinned-launch-749aea9051c947a6b8efe2d5bcfec8b8`。
- 同版隔離複測一般視窗、最大化與從兩種最小化狀態還原，四組外框座標均維持一致。隔離桌面拒絕前景焦點切換，互動桌面的焦點切換仍待實機確認。證據位於 `SuperDesktop/target/taskbar-pin-placement-22e9644df2df4599988cfd8ee17eaf42`。

## 2026-12-20 群組預覽與 Alt+Tab 的視窗切換

- 群組預覽和 Alt+Tab 在切換視窗前核對視窗控制代碼與程序，沿用保留位置和大小的還原路徑，已退役或已離開工作列的卡片會被拒絕。Alt+Tab 會略過工具視窗、遮蔽視窗和 SuperDesktop 自己的介面。現有前景視窗放在切換清單的第一個位置，其餘保留 Windows 的列舉順序。 [Windows 視窗列舉](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-enumwindows)
- 343 項單元測試通過，包含 Alt+Tab 的篩選、起始位置，以及控制代碼與程序不符時拒絕動作。隔離桌面實際點擊群組卡片，確認原先最大化的視窗從最小化還原後仍保留外框，且舊卡片被拒絕。隔離環境的焦點與雙視窗測試清理仍有未通過的項目。證據位於 `SuperDesktop/target/taskbar-group-verified-20b690db34d6459293798f031de33fbe`。

## 2026-12-20 依螢幕實體尺寸準備桌布

- 完整桌面的大型 JPEG 和 PNG 在背景等比縮小，依最大螢幕實體尺寸準備足以覆蓋畫面的圖像。桌面各視窗共用同一份圖像，維持原本的填滿置中裁切。較小的圖像和原本可播放的動畫格式沿用 GPUI 載入方式。
- 373 項單元測試通過。新增測試驗證大圖填滿直向與橫向螢幕的比例，較小的圖不會預先放大，PNG 的靜態縮放路徑也通過。
- 這台螢幕的實體解析度為 3840×2160。原先的 4K 夾具與螢幕同尺寸，隔離測試確認它沿用原本的載入方式。4K 交錯複測的私有記憶體 P95 舊版為 527.13–527.75 MiB，新版為 530.88–533.64 MiB，工作集 P95 分別為 212.34–213.19 與 213.07–213.35 MiB。縮放另外用 5K 夾具驗證。
- 同一張 5120×2880 JPEG 的隔離試用中，新版將桌布轉為 3840×2160 並繪出畫面。舊、新版各量測一輪，完整桌面程序樹的私有記憶體 P95 從 603.65 MiB 降至 531.76 MiB，工作集 P95 從 262.02 MiB 降至 212.92 MiB。兩輪均為三個程序。原始資料位於 `SuperDesktop/target/wallpaper-output-size-cf3fd092c1004d3182153bdd8c0fccbd`。

## 2026-12-20 通知區略過重複快照並處理主機重連

- 通知快照與上次相同時，工作列略過畫面同步。只有通知歷史變動時，更新通知中心資料，系統匣圖示沿用目前排列。主機重連後會建立新的通知版本序列，可接受比舊主機低的版本。
- 351 項單元測試通過。Windows 私有桌面用原生 `Shell_NotifyIcon` 新增和移除測試圖示，並只終止該次試用的通知主機。主機從 PID 58848 重啟為 57748，工作列接受新主機的快照，圖示可重新加入與移除。隔離驗證紀錄位於 `SuperDesktop/target/taskbar-notification-idle-d9bbd89e043742c9a61517af2057c559`。
- 使用同一組提供程式交錯量測舊、新、新、舊四輪，均觀察到三個程序。整棵程序樹平均 CPU 分別為單一邏輯核心的 5.96–6.62% 與 6.55–6.74%，本體平均 CPU 分別為 1.78–2.25% 與 1.95–2.26%。總私有記憶體 P95 為 130.68–131.61 MiB 與 129.90–131.33 MiB。這組 CPU 數據範圍有重疊。
- 另外各開一次 30 秒追蹤，兩版都記錄到 30 次時鐘更新，工作列進入畫面同步的次數由 105 次降至 44 次。

## 2026-12-20 工作列時鐘同步與閒置複測

- 工作列按 Windows 本機時間的秒界線取樣，收到校時通知或從睡眠恢復時會立即重新取樣。畫面仍顯示秒數。狀態主機只更新時間戳時，工作列略過該次畫面同步。系統面板開啟時仍在原有間隔處理控制項狀態。 [Windows 本機時間](https://learn.microsoft.com/en-us/windows/win32/api/sysinfoapi/nf-sysinfoapi-getlocaltime) [Windows 校時通知](https://learn.microsoft.com/en-us/windows/win32/sysinfo/wm-timechange)
- 340 項單元測試通過，涵蓋跨日、即時校時、相同秒數及只有狀態時間戳改變。Windows 原生視窗測試也驗證校時通知與顯示幾何、睡眠恢復通知各自保留。
- 在保留 Windows 桌面的隔離試用，依舊、新、新、舊交錯量測，提供程式的執行檔雜湊相同。每輪暖機 5 秒並採樣 18 次，均觀察到三個程序。整棵程序樹平均 CPU 為單一邏輯核心的 5.10–6.25% 與 5.91–6.11%，SuperDesktop 本體分別為 1.87–2.34% 與 1.49–2.34%。總私有記憶體 P95 分別為 130.04–131.17 MiB 與 130.36–130.66 MiB。本次量測的 CPU 範圍有重疊。
- 另一次開啟診斷記錄的 30 秒試用捕捉到 30 次時鐘更新。暖機後的間隔為 990–1056 ms，整個工作列共進行 86 次畫面同步。實際開始按鈕十次開關的暖開首繪中位數為 14 ms、最大 24 ms。量測位於 `SuperDesktop/target/taskbar-clock-idle-025e50e156204caaaf9706592c0d57c9`。

## 2026-12-20 工作列點擊使用即時視窗狀態

- 按下單一視窗的工作列按鈕時，會核對該按鈕記錄的視窗控制代碼與程序，並讀取當下的前景及最小化狀態。點擊已在前景的視窗才會切換為最小化。這條路徑直接讀取目標視窗。 [Windows 前景視窗限制](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-setforegroundwindow)
- Windows 私有桌面把滑鼠訊息送到實際工作列按鈕。一般、最大化、從最小化還原為一般，以及從最小化還原為最大化四種案例均保留預期的外框四邊與顯示狀態。Windows 拒絕在這個隔離桌面切換前景焦點，實際取得焦點待互動驗收。338 項單元測試通過，其中原生測試也驗證使用已變更程序的識別值會被拒絕。
- 同版完成十次實際開始按鈕開關，暖開首繪中位數為 14 ms、最大 16 ms。紀錄位於 `SuperDesktop/target/taskbar-live-activation-final-d9b92aefce7c4eda932aeffb8cfcd987`。

## 2026-12-20 開始選單重用分類與排序結果

- 應用程式清單更新時會產生排序與分類索引。首頁、分類及所有應用程式清單共用索引，介面重繪時省去重新分類及排序。回歸測試驗證清單新增與移除項目後會更新分組，原有名稱排序仍適用。
- 337 項單元測試通過。隔離 release 再用 `Calculator` 找到同一個「小算盤」套件，於 328 ms 出現，「下載」捷徑於 75 ms 出現。調整前後的開始按鈕暖開首繪中位數均為 15 ms。由啟動回呼至清單就緒的暖開中位數分別為 16.63 ms 與 16.86 ms。紀錄位於 `SuperDesktop/target/precomputed-start-groups-ae850f8e13d04a659cda7604d3e6beaf`。

## 2026-12-20 依套件識別碼分類應用程式

- Windows 內建封裝應用程式依套件識別碼分類。小算盤與記事本進入公用程式與工具，相機與小畫家進入創意，終端機進入開發工具。開始搜尋也接受這些已知套件的英文名稱，釘選與近期項目沿用系統語言名稱。 [Windows 應用程式識別碼](https://learn.microsoft.com/en-us/windows/configuration/store/find-aumid)
- 336 項單元測試通過。兩輪隔離 release 使用「小算盤」及 `Calculator` 搜尋同一個 Windows 套件，結果分別於 345 ms 與 347 ms 出現。傳統捷徑在 77–80 ms 出現，磁碟索引在 804 ms 回傳。實際開始按鈕暖開首繪中位數為 15 ms。紀錄位於 `SuperDesktop/target/localized-start-apps-fa15a0ed235742088784bb67eabdf0fd`。

## 2026-12-20 開始選單列出 Windows 封裝應用程式

- 已安裝的 Windows 封裝應用程式會從系統的應用程式資料夾加入分類和搜尋。傳統捷徑會先顯示，封裝清單及圖示在背景載入。可保存釘選和歷史，開啟指令使用 Windows 的應用程式啟用介面。 [Windows 應用程式識別碼](https://learn.microsoft.com/en-us/windows/configuration/store/find-aumid) [Windows 應用程式啟用介面](https://learn.microsoft.com/en-us/windows/win32/api/shobjidl_core/nf-shobjidl_core-iapplicationactivationmanager-activateapplication)
- 335 項單元測試通過。另執行的原生測試在 325 ms 列出 45 個封裝應用程式並讀到可見的圖示像素。隔離 release 搜尋「小算盤」於 343 ms 取得預期的應用程式識別碼，開始選單首繪約 12 ms，傳統清單約 13 ms 就緒。這輪驗證搜尋和開啟指令，實際顯示應用程式視窗待互動驗收。
- 同版繁中「下載」捷徑在 72 ms 出現，傳統捷徑在 72 ms 出現，索引檔案在 845 ms 出現。停用索引時，本機檔案於 71 ms 出現。實際開始按鈕十次開關的暖開首繪中位數為 15 ms。原始資料位於 `SuperDesktop/target/packaged-start-apps-b8ef3216f4e846de91b714312933abf1`。

## 2026-12-20 開始選單重用應用程式清單

- 開始選單的清單和應用程式搜尋共用捷徑目錄掃描。搜尋可重用 30 秒內載入、未達容量上限的清單，命中時直接從記憶體篩選。清單過期、達上限或無匹配時，會掃描捷徑目錄。搜尋保留含副檔名與繁中字的捷徑名稱比對。
- 334 項單元測試通過，4 項既有測試略過。隔離 release 輸入 `notepad.exe`，兩輪試用都找到名稱含繁中的測試捷徑。索引啟用時應用程式結果為 68–71 ms，停用時為 72 ms。原有的檔案驗證也通過，磁碟索引結果為 811–845 ms。另驗證「下載」捷徑於 77 ms 回傳，實際開始按鈕十次開關的暖開首繪中位數為 15 ms、最大 16 ms。原始資料位於 `SuperDesktop/target/warm-start-apps-62935d0bd3a149bcb919a56b694aea7e` 與 `SuperDesktop/target/warm-start-apps-repeat-38230409b7b0459d8537a1913bb7d6da`。

## 2026-12-20 開始選單並行搜尋本機檔案與磁碟索引

- 常用資料夾捷徑、本機掃描及既有磁碟索引同時查詢，各自完成即可顯示結果。單次索引查詢上限調為 1.4 秒，整體檔案搜尋仍有 2 秒上限。回歸測試刻意阻塞本機掃描，確認索引能先顯示，且在本機掃描逾時後保留結果。
- 333 項單元測試通過，4 項既有測試略過。早期兩次 release 試用的本機結果正常，索引結果未出現。加入索引耗時診斷後，同一版 release 五次試用皆取得 `notepad.exe`，索引結果 801–842 ms，本機結果 72–79 ms。停用索引時，本機結果 68–78 ms。繁中「下載」捷徑在隔離桌面於 65 ms 回傳正確路徑。
- 實際開始按鈕完成十次開關，首次首繪 18 ms，暖開中位數 14 ms、最大 20 ms。原始資料位於 `SuperDesktop/target/parallel-start-trace-d6c2b8447bc64bc0bb1b9b58989d08fb` 與 `SuperDesktop/target/parallel-start-repeat-5c180df607a54ed392b5ed1eeabcc334`。

## 2026-12-20 開始搜尋常用資料夾捷徑

- 輸入「下載」、「文件」或「桌面」及對應英文名稱，會找到 Windows 目前使用的資料夾位置。結果沿用 SuperExplorer 的資料夾開啟指令。
- release 隔離試用實際在開始搜尋輸入「下載」，於 66 ms 取得預期的資料夾開啟指令，指向包含繁中、空格及符號的測試路徑。一般檔案搜尋在索引啟用時於 72 ms 回傳本機結果、762 ms 回傳索引結果。索引停用時於 73 ms 回傳本機結果。
- 332 項單元測試通過，4 項既有測試略過。先前一次平行測試遇到 Shell 圖示的 GDI 數量檢查失敗，重跑通過。實際開始按鈕完成十次開關，暖開至首繪的中位數為 15 ms，最大 17 ms。紀錄位於 `SuperDesktop/target/known-folder-shortcuts-22094744c7574ef0b79b6341f8121daf`。

## 2026-12-20 開始選單搜尋 Windows 已知資料夾

- 本機檔案備援搜尋使用 Windows 目前登錄的桌面、文件和下載位置，支援將資料夾移到其他磁碟或同步目錄。單一位置無法取得時沿用使用者設定檔裡的對應資料夾。已有的釘選和最近使用項目仍可在舊路徑讀取。隔離試用指定了其他使用者設定檔時，搜尋範圍保持在該設定檔。 [Windows 已知資料夾 API](https://learn.microsoft.com/en-us/windows/win32/api/shlobj_core/nf-shlobj_core-shgetknownfolderpath)
- 331 項單元測試通過，包含從替身的重新導向目錄搜尋繁中檔名、合併相同的搜尋根目錄及驗證隔離設定檔。第一次 release 驗證的本機結果正常，索引結果未在期限內回傳。重跑時本機結果 81 ms、索引結果 761 ms，停用索引時本機結果 77 ms。實際開始按鈕暖開首繪中位數 16 ms。紀錄位於 `target/registered-explorer-691421985617464aad901adfa8ef1db9`。
- 同一執行檔追加三輪驗證均通過，索引結果於 778–836 ms 回傳，有索引及停用索引時的本機結果分別為 74–76 ms 與 67–80 ms。

## 2026-12-20 獨立 SuperDesktop 解析已安裝的 SuperExplorer

- 檔案總管啟動、定位檔案、索引查詢、正式 Shell 的下載定位程序與桌面圖示共用 SuperExplorer 路徑解析。既有候選都找不到時，會讀取 Windows 64 位元及 32 位元登錄檢視中的 SuperExplorer 安裝目錄，沿用原有的可執行檔驗證。 [Windows 登錄讀取介面](https://learn.microsoft.com/en-us/windows/win32/api/winreg/nf-winreg-reggetvaluew)
- 從與兩套程式安裝位置分離的目錄啟動隔離試用，未設定檔案總管執行檔。舊版找不到桌面捷徑的圖示，新版從安裝登錄選到 SuperExplorer 並顯示圖示。237 項單元測試通過，包含本機旁置執行檔優先、略過失效安裝目錄及產生帶有繁中、空格與符號的資料夾啟動路徑。隔離試用紀錄位於 `target/registered-explorer-691421985617464aad901adfa8ef1db9`。

## 2026-12-20 SuperDesktop 獨立索引查詢程式與安裝封裝

- 修正 SuperExplorer 測試安裝器的查詢程式漏包，也在獨立 SuperDesktop 安裝器加入自己的查詢程式。開始搜尋優先使用相鄰於所選 SuperExplorer 的查詢程式。找不到時會使用與 SuperDesktop 一同安裝的副本。查詢仍使用現有磁碟索引與原有本機備援流程。
- 在隔離試用用實際磁碟索引查詢 `notepad.exe`。搭配缺少查詢程式的舊版 SuperExplorer 時，本機結果 75 ms、索引結果 895 ms。以同版 SuperDesktop 單獨啟動時，本機結果 78 ms、索引結果 803 ms。兩種測試停用索引後，本機結果仍分別在 72 ms 與 80 ms 回傳。
- 219 項 SuperDesktop 單元測試及 12 項安裝回復替身案例通過。SuperExplorer 自有安裝器另驗證解除安裝只移除自有查詢程式。獨立與合併 NSIS 封裝均編譯成功，從三種安裝器取出的查詢程式 SHA-256 都與 release 相符。測試產物在 `target/launcher-companion-a28273ce8ecd4ea5bed2339e795c450f` 與 `dist/SuperExplorer-Test-Setup-1.2026.12.20-x64.exe`。本輪只封裝和讀取安裝器，系統實際安裝與 MSIX 部署另待實機驗收。

## 2026-12-20 SuperDesktop 開始按鈕延遲與繁中設定搜尋

- 在獨立 Windows 桌面，將滑鼠按下及放開訊息送到實際的開始按鈕。上下停駐各完成十次開關。從送出滑鼠放開到 GPUI 產生首繪，底端首次 19 ms，暖開中位數 15 ms、最大 18 ms。頂端首次 21 ms，暖開中位數 15 ms、最大 17 ms。量測包含 Windows 訊息佇列與 GPUI 按鈕處理，終點為程式首繪。 [Windows 滑鼠放開訊息](https://learn.microsoft.com/en-us/windows/win32/inputdev/wm-lbuttonup)
- 繁中介面的開始搜尋會以繁中顯示 Windows 設定。用「顯示」或 `display` 都能找到同一個「顯示設定」，並沿用既有識別值和開啟指令。330 項單元測試通過，涵蓋設定結果在檔案提供程式逾時前回傳及取消舊查詢。新版底端開關複測暖開中位數 14 ms。
- 隔離預覽以 release 查詢程式測試檔案搜尋。有索引時本機結果 74 ms、索引結果 837 ms，停用索引時本機結果 75 ms。這台電腦目前安裝的舊版 SuperExplorer 缺少相鄰的索引查詢程式，驗證腳本現在會直接報出這項前置條件。測試資料位於 `SuperDesktop/target/start-button-4da19d27d3f8453c9823128d7500f8da`。

## 2026-12-20 SuperDesktop 動態效果與正式試用狀態主機複測

- 在「工作列設定 → 外觀」加入「減少動態效果」。開啟後工作列保留注意提示及未定進度條，停止閃動和滑動。開關沿用已存在的無障礙設定，儲存後立即套用。191 項桌面程式與工作列單元測試通過，包含開關、保留其他外觀偏好以及靜止指示的顯示。工作列範例編譯通過。
- 修正私人桌面測試器後，以正常的「試用時保留 Windows 桌面」設定交錯比較狀態主機舊版與新版。應用程式與其他提供程式相同，每輪暖機 5 秒並取得 18 筆樣本。整棵程序樹的平均 CPU 從單一邏輯核心的 13.05–15.19% 降至 4.72–5.93%，狀態主機本身從 9.68–10.00% 降至 2.05–2.46%。原始資料位於 `SuperDesktop/target/taskbar-presentation-c5aa25ad6a3a4270a119f4249118877e/status-paired-*`。

## 2026-12-20 SuperDesktop 工作列閒置介面更新

- 工作列維持原本的事件讀取頻率。視窗、設定、外觀、螢幕、前景全螢幕狀態、通知與狀態資料有變動時才進入 GPUI 更新，閒置時仍定時同步時鐘。視窗注意力、未定進度動畫及失敗的幾何更新保留原本的重試頻率。
- 在同一個 Windows 11 私有桌面開啟「試用時保留 Windows 桌面」，按舊、新、新、舊交錯量測，每輪暖機 5 秒並取樣 18 次。整棵程序樹的平均 CPU 從單一邏輯核心的 6.62–7.32% 到 5.99–6.00%。SuperDesktop 本體為 1.96–2.20% 到 1.05–2.08%，兩組範圍有重疊。總私有記憶體 P95 約 129–131 MiB，四輪均為三個程序。
- Windows 原生私有視窗建立與結束後，測試確認工作列清單各更新一次，時鐘持續更新。329 項單元測試通過。同版隱藏預覽完成十次開始選單開關，暖開首繪中位數 15.69 ms，從啟動回呼起算。原始記錄位於 `SuperDesktop/target/taskbar-presentation-c5aa25ad6a3a4270a119f4249118877e`。

## 2026-12-20 SuperDesktop 試用時保留 Windows 桌面

- 在「工作列設定 → 外觀」新增「試用時保留 Windows 桌面」。預設關閉。重新開啟試用時讀取此設定，開啟後保留 SuperDesktop 工作列及開始選單，桌布與桌面圖示由原生 Windows 桌面提供。設定僅適用試用。隔離 Windows 測試驗證預設、開啟、關閉三次啟動，工作列各一個，SuperDesktop 桌面視窗數依序為 1、0、1。347 項單元測試通過，包含預設值、儲存格式及設定切換。
- 修正私有桌面測試器清除環境變數的方式，也修正在無頂層視窗時，Windows 列舉可能回傳 false 卻沿用先前錯誤碼的啟動問題。先前的完整與純工作列比較啟用了合成視窗資料，保留為該測試情境的記錄。這輪以同一個 release 的正常試用設定交錯量測四次，每次暖機 5 秒並取得 18 筆樣本。完整試用的私有記憶體 P95 為 531–532 MiB，保留 Windows 桌面時為 129–130 MiB。四輪均為三個程序。平均 CPU 分別為單一邏輯核心的 8.94–9.87% 與 8.65–9.41%。
- 相同執行檔的隱藏預覽另通過十次開始選單開關，暖開首繪中位數為 13.62 ms，從啟動回呼起算。上述記憶體是 SuperDesktop 程序樹的數值。Windows Explorer 自身未納入，各輪量測皆在隔離桌面執行。啟動與交錯量測紀錄位於 `SuperDesktop/target/preview-options-5bebcc59e58a40458638eab1403f7248`。 [Windows 視窗列舉](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-enumwindows)

## 2026-12-20 SuperDesktop 桌布與工作列記憶體拆解

- 在同一個隔離桌面與執行檔，不開工作列，只換同色的 3840×2160 與 1×1 JPEG。依大、小、小、大各執行一輪。私有記憶體 P95 大圖為 468.7–468.9 MiB，小圖為 377.2–377.3 MiB。工作集 P95 分別為 172.7–172.9 與 109.0–109.2 MiB。這組實驗量出桌布尺寸對桌面渲染的影響。
- 新增限時的「只量工作列」驗證入口。一次 release 取樣的私有記憶體 P95 為 123.7 MiB，工作集總和 P95 為 123.5 MiB，平均 CPU 為單一邏輯核心的 2.55%，程序峰值為三個。這一輪的主程式包含後續修正，與上節的完整預覽屬不同雜湊，仍須用同一個新版執行檔交錯複測配置差距。83 項桌面程式測試通過，也確認正式執行入口拒絕啟用這個限時模式。原始資料位於 `SuperDesktop/target/private-preview-baseline-127fa27412d44a68924fdbe4b650ad42`。

## 2026-12-20 SuperDesktop 完整隔離預覽與程序拆解

- 開始選單定位與閒置量測共用獨立 Windows 桌面。測試只啟動限時試用程序，並使用各自的暫存設定。上下停駐各通過十次開始選單開關與定位驗證，暖開首繪中位數分別為 16.64 ms 與 13.92 ms，計時從啟動回呼開始。 [Windows 程序的桌面連線](https://learn.microsoft.com/en-us/windows/desktop/winstation/thread-connection-to-a-desktop)
- Windows 11 build 26300，以相同的 release SuperDesktop、不同版本的狀態主機交錯執行舊、新、新、舊四輪。每輪暖機 5 秒，採樣 18 次。整棵程序樹平均 CPU 從單一邏輯核心的 8.03–8.40% 降至 2.78–2.90%，狀態主機本身從 7.10–7.78% 降至 2.24%。四輪均正常退出。腳本檢查每筆樣本的各程序數字可加回整棵樹。
- 四輪都觀察到三個程序：SuperDesktop、通知主機及狀態主機。每輪的總私有記憶體 P95 為 529–537 MiB，其中 SuperDesktop 本體約 523–532 MiB。工作集總和 P95 為 211–212 MiB。這組閒置資料沒有 SuperExplorer 或 MFT 程序。另一次單獨的桌面預覽只有 SuperDesktop 一個程序，私有記憶體 P95 為 469 MiB。兩種預覽的程序配置、取樣與雜湊位於 `SuperDesktop/target/private-preview-baseline-127fa27412d44a68924fdbe4b650ad42`。
- WinRust 也有由 Explorer 提供桌面、由 WinRust 提供工作列的選裝模式。與 WinRust 實測比較時要記錄這個開關，並以相同功能範圍比較。 [WinRust 原生桌面模式](https://github.com/Lemxy/WinRust/blob/main/docs/native-desktop.md)

## 2026-12-20 SuperDesktop 工作列視窗切換

- 已顯示的應用程式視窗切到前景時保留現有位置和大小。收到最小化視窗的切換要求時，只執行一次 Windows 還原，避免額外的顯示指令把原先最大化的視窗改回一般大小。 [Windows 視窗顯示狀態](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-showwindow)
- Win32 回歸測試以一般及最大化測試視窗驗證處理前後的外框四邊與最大化狀態，涵蓋原本可見及最小化後還原。舊版在最大化案例失敗，修正後通過。Windows 平台與桌面程式單元測試通過。

## 2026-12-20 SuperDesktop 狀態主機與工作列閒置複測

- 移除狀態主機每 200 ms 的重複取樣。Windows 11 build 26300 依舊版、新版、新版、舊版交錯啟動四個隔離程序。每次暖機後量測 8 秒無請求與 24 次間隔 500 ms 的狀態查詢。無請求時以單一邏輯核心計算的 CPU 使用率從 5.85–6.24% 降為兩輪均未量到用量。有請求時從 7.28–7.93% 降至 2.21–2.60%。私有記憶體峰值從 2.86–3.13 MiB 降至 2.57 MiB。新版查詢延遲 P95 為 34.24–34.76 ms，舊版為 32.53–34.17 ms，四輪均成功回傳全部快照。
- 工作列關閉自動隱藏且狀態穩定時，略過游標讀取、視窗注意力查詢及 GPUI 更新。198 項單元測試通過，另外通過實際狀態主機斷線後重新連線測試及隔離 release 的系統效能視窗驗證。
- 更換主機前後各量測十次隱藏預覽的開始選單開關。啟動回呼至 GPUI 首繪的暖開中位數分別為 13.63 ms 與 13.13 ms。原始記錄位於 `target/status-host-workload-dc52e890229f4f60b2b3494d8c7b3cd9`。正式工作列的整體閒置 CPU、滑鼠點擊延遲與硬體轉換仍待實機量測。

## 2026-12-20 SuperDesktop 磁碟用量

- 「系統效能」新增「磁碟用量」，顯示具磁碟代號的本機固定磁碟標籤、目前使用者可用容量及已用百分比。切到分頁或按重新整理時，才在背景讀取 Windows 容量資訊。每列可透過原有的 SuperExplorer 資料夾入口開啟磁碟根目錄。 [Windows 磁碟容量 API](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-getdiskfreespaceexw)
- 207 項 Windows 測試通過，包含實際系統磁碟、64 位元容量與 Explorer 資料夾啟動規格。隔離 release 驗證了磁碟取樣並正常關閉視窗。紀錄位於 `SuperDesktop/target/disk-usage-bd72646f60f64411871f5727886fc3d0`。同版完成十次開始選單開關，暖開首幀中位數 12.94 ms。紀錄位於 `SuperDesktop/target/start-after-disk-usage-bd72646f60f64411871f5727886fc3d0`。

## 2026-12-20 SuperDesktop 程序記憶體

- 「系統效能」新增「程序記憶體」，分欄顯示 PID、私有配置與工作集，依私有配置排序。預設顯示 SuperDesktop、SuperExplorer 及相關程序，可切換至所有程序。進入分頁或按重新整理才在背景查詢一次，無法讀取的程序仍顯示名稱及 PID。 [Windows 程序記憶體計數器](https://learn.microsoft.com/en-us/windows/win32/api/psapi/ns-psapi-process_memory_counters_ex)
- 192 項 Windows 測試通過。隔離 release 實際讀到了測試程序的私有配置與工作集，驗證重新開啟仍共用同一個視窗，紀錄位於 `SuperDesktop/target/process-memory-7c2df48e4ff44b3892e886f9d6aa758d`。同一 release 完成十次開始選單開關，暖開首幀中位數 14.63 ms，紀錄位於 `SuperDesktop/target/start-after-process-memory-7c2df48e4ff44b3892e886f9d6aa758d`。

## 2026-12-20 SuperDesktop 唯讀系統效能

- 工作列右鍵新增「系統效能」，顯示 CPU、實體記憶體用量和程序數。視窗開啟後才開始背景取樣，間隔一秒。多個工作列共用一個檢視，關閉視窗即停止取樣。Windows 有多個處理器群組時，CPU 欄位會標示取樣的群組。 [Windows GetSystemTimes](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getsystemtimes)
- 190 項 Windows 測試通過。隔離 release 預覽驗證重複開啟共用同一個視窗、取得實際系統數值與正常關閉。紀錄位於 `SuperDesktop/target/system-performance-a83969dd37644ebf8fa8c987a90c0af4`。同版完成十次開始選單開關，暖開首幀中位數 13.95 ms，計時範圍為啟動器回呼至 GPUI 首繪。紀錄位於 `SuperDesktop/target/start-after-performance-a83969dd37644ebf8fa8c987a90c0af4`。

## 2026-12-20 SuperDesktop 通知套件註冊與回復

- 安裝器先暫存新版檔案並備份已安裝的 SuperDesktop 檔案。同版本且登錄健康的通知套件沿用原登錄。其他版本交由 Windows 套件部署更新。出現部署錯誤時回復舊檔案，若登錄已改變則嘗試回到先前的套件版本。回復未完成時保留備份。 [Microsoft 外部位置套件文件](https://learn.microsoft.com/en-us/windows/apps/desktop/modernize/grant-identity-to-nonpackaged-apps)
- Windows PowerShell 5.1 的 9 個隔離案例通過，涵蓋檔案被鎖定、註冊錯誤、登錄與檔案回復、首次註冊失敗及回復失敗時保留備份。Windows 套件部署和憑證操作在案例中使用替身。另以唯讀模式核對目前已安裝套件的版本、狀態、外部路徑和本機簽章。測試位於 `target/installer-identity-fixture-cb80aea0d95c46a6bd5cca0ce84aa4bc`。通知元件的 9 項 Rust 測試與安裝器選裝的 12 項案例通過。NSIS 封裝位於 `target/installer-identity-verified-7e6a64b719f64a44af89adbc493399a3`。由 Windows 實際完成 MSIX 更新和整套安裝器回復仍待隔離環境驗收。

## 2026-12-20 SuperDesktop 合併安裝器選裝

- 全新安裝預設只選取 SuperExplorer。可在元件頁勾選 SuperDesktop，或以 `/S /SUPERDESKTOP` 明確選裝。既有合併安裝在升級時保留 SuperDesktop。獨立安裝由原有安裝程式維護，合併安裝器只會移除由自己安裝的 SuperDesktop。
- Windows 執行 `scripts/test_installer_component_selection.ps1` 通過 12 個案例，涵蓋全新安裝、明確選裝、新舊安裝紀錄升級、安裝位置衝突和移除範圍。測試執行正式的 NSIS 選擇與所有權分流，透過隔離檔案與環境值驗證，不註冊服務或套件。報告位於 `target/installer-selection-067ad9f83a60437bac72bcd4bdce3f49`。兩種正式安裝程式的封裝位於 `target/installer-component-final-6e29e3e1e6c14cf6b5d43819c806f10e`。MSIX 註冊、安裝失敗回滾與正式 Shell 接管仍待隔離 Windows 實機驗收。

## 2026-12-20 SuperDesktop 安裝器試用入口

- 兩種安裝器完成頁的「試用 SuperDesktop」預設不勾選。桌面及一般開始選單捷徑啟動試用。開始選單的「SuperDesktop Shell」捷徑供使用者明確選擇接管。試用的工作列右鍵可直接關閉試用，只有正式 Shell 模式提供回到預設 Explorer 的選項。
- 桌面版與合併版均以 NSIS 3.12、`/WX` 和 release 檔案成功封裝至 `target/installer-preview-ed4a0f73ed284d2e9e5789e668b5aa05`。兩組建置契約與 188 項 Rust 測試通過。相同的 release 執行檔在隱藏試用完成十次開始選單開關，紀錄位於 `SuperDesktop/target/start-after-installer-preview-0ce3d4641f834c50b84ebe37c19406af`。實際安裝與升級使用隔離 Windows 環境另行驗收。

- 安裝器在更新或移除前先檢查目標安裝路徑。該路徑的 SuperDesktop 或 Guardian 仍在執行時會停止安裝作業。移除前另確認目前使用者的 Shell 登錄值未指向該安裝路徑。兩種受保護名稱都用隔離程序驗證，確認程序維持執行且其他安裝路徑可繼續。紀錄位於 `target/install-guard-native-d8880a7c7e68446dbe230f7c284b16af`。Shell 安裝器與 Guardian 共 22 項測試通過。安裝器封裝位於 `target/installer-quiesce-guard-1ec86bd4079b4febaf904697b7bfec4f`。

## 2026-12-20 SuperDesktop 工作列停駐位置

- 工作列設定可切換頂端和底部，舊設定預設為底部。開始選單、工作列預覽、右鍵選單和系統面板會朝螢幕內側開啟。程式預覽使用 Windows 工作區邊緣，Shell 模式使用螢幕邊緣。
- Windows 通過 229 項測試，包括頂端的高 DPI 負座標定位、設定相容與儲存、上下兩側的原生兩像素區域，以及切到前景時保留視窗位置。頂端在正式 Shell 模式的實際工作區保留仍待驗收。

- Windows 隔離桌面各完成十次頂端與底部的開始選單開關。原生客戶區座標確認選單開在頂端工作列下方 15 px、底部工作列上方 27 px。另以隱藏預覽量測暖開首幀中位數，頂端 14.52 ms、底部 13.52 ms。這段計時涵蓋啟動器回呼至 GPUI 首次繪製。資料位於 `SuperDesktop/target/placement-{top,bottom}-366273e9f1e344ecb7862b1cc95c9f68` 與 `SuperDesktop/target/start-after-dock-{top,bottom}-366273e9f1e344ecb7862b1cc95c9f68`。
- 解除工作列鎖定後，自動隱藏以含調整大小邊框的實際視窗原點計算裁切。原生測試驗證上下兩側各保留兩個客戶區像素。四組測試共 229 項通過、3 項沿用忽略設定。

## 2026-12-20 SuperDesktop 依螢幕顯示工作列視窗

- 工作列設定新增「只顯示此螢幕的視窗」。啟用後，各螢幕先篩選所在的視窗，再套用應用程式分組。無法辨識螢幕的視窗顯示在主螢幕。預設維持各工作列顯示所有視窗，只啟用主工作列時也保留完整清單。
- Windows 原生工作列測試通過 24 項，確認視窗位置事件會更新螢幕歸屬，無須等待全量掃描。雙螢幕模型測試涵蓋同一應用程式跨螢幕分組、移動後更新和切回共用清單。設定儲存 18 項、工作列介面 104 項和應用程式 81 項測試通過。隱藏 release 預覽的工作列建立複驗位於 `SuperDesktop/target/taskbar-discovery-after-window-filter-135f5cc01c264229b3841ab60efec0b6`。實體雙螢幕拖移仍待實測。
- 同一 release 以預設設定完成十次隔離的開始選單開關，第一次首幀 15.23 ms，九次暖開首幀中位數 14.20 ms。計時範圍為啟動器回呼到 GPUI 首次繪製。紀錄位於 `SuperDesktop/target/start-after-window-filter-f97502f12d324d2d837a43588c2046b7`。

## 2026-12-20 SuperDesktop 新螢幕工作列建立

- 生產環境的顯示器事件和定期檢查都使用同一個工作列建立流程。啟用「所有螢幕」時，新偵測到的螢幕會建立工作列，已知螢幕沿用原本的工作列。新增工作列時保留前景焦點，設定切換會在下一次刷新時生效。
- Windows 隱藏 release 預覽加入模擬的第二螢幕，驗證僅顯示主螢幕時維持一個工作列，切換為所有螢幕後只增加一個。重複枚舉未建立重複視窗，第二個工作列的開始按鈕可開關選單。開始選單索引與本機備援搜尋同時通過複驗，`superdesktop-app` 的 80 項測試通過。紀錄位於 `SuperDesktop/target/taskbar-monitor-discovery-bdd431a4155140849d366803e121b261` 與 `SuperDesktop/target/start-after-taskbar-discovery-93fee63e51994f158880957403cd85b0`。實體熱插拔和工作區保留仍待實機驗收。
- 工作列的右鍵選單、設定頁、工作檢視、視窗預覽與系統面板，會在使用者開啟時讀取該工作列目前綁定的螢幕。虛擬拓撲測試加入右鍵選單從主螢幕左側移到右側的定位驗證。

## 2026-12-20 SuperDesktop 已有工作列的螢幕移除與重連

- 拔除已綁定的螢幕時，工作列會隱藏並釋出原先保留的工作區。螢幕回來後先以新的座標與 DPI 定位，再依全螢幕狀態決定是否顯示。自動隱藏改用最新螢幕座標。若位移失敗，工作列會保持隱藏並重試。
- Windows 原生測試驗證隱藏、移動及恢復時保留前景視窗。虛擬拓撲把第二螢幕從主螢幕左側移除，再從右側接回，驗證新座標、DPI 和位移失敗時的重試。`superdesktop-app` 測試通過 80 項。實體熱插拔、工作區保留恢復，以及第一次接上新螢幕時建立工作列仍待驗收。
- 重新開啟開始選單及調整工作列高度，都使用重連後的螢幕座標。開始選單也會讀取當前工作列列數。虛擬拓撲測試確認選單由左側移至右側，增加列數時選單底部跟著提高。隱藏 release 預覽完成十次開始選單開關，暖開首幀中位數為 14.77 ms，紀錄位於 `SuperDesktop/target/start-opening-reconnect-ab4cd93dfdc44c15970622f47aa18e4d`。

## 2026-12-20 SuperDesktop 安裝器與 Guardian 回歸複驗

- Windows 執行 `cargo test --locked --offline -p shell-installer -p superdesktop-guardian`，共 21 項測試通過。涵蓋驗證失敗時回復原值、回復失敗時保留復原紀錄、不合規程序被拒絕，以及 Guardian 回報父程序身分和復原結果。測試使用記憶體登錄替身與隔離的暫存位置。實機 Shell 接管及安裝器升級另有獨立驗收。

## 2026-12-20 SuperExplorer 多視窗選檔分流

- 多個 SuperExplorer 視窗開啟時，要求重用分頁的命令會保留 300 ms，讓已有目標資料夾的視窗優先領取。背景分頁與作用中分頁使用相同的路徑比較。若沒有視窗領取，其他視窗便能處理請求並開啟目標資料夾。只有一個視窗時直接處理。
- Windows 獨立壓力測試用 8 個讀取端競爭 256 筆請求，排他控制代碼讓每筆請求只被領取一次。最初以重新命名取得請求所有權的版本，在應用程式測試中重複送出請求，因此改用排他刪除控制代碼。獨立測試位於 `target/intercept-claim-native-4a42202ba8d14128bb3d3fbcd237ca72`。
- Windows release 的 6 項攔截佇列測試通過，涵蓋背景分頁優先及逾時後的開啟流程。其中 4 個讀取端競爭 32 筆請求的測試另連續跑了 12 次。視窗快照測試也確認帶有結尾分隔符、大小寫差異及 `\\?\` 的路徑能比對到對應視窗的背景分頁。測試在保留既有編輯的工作樹執行，這輪未重跑真實瀏覽器下載。

## 2026-12-20 SuperExplorer 分頁拖曳與跨程序合併複驗

- Windows 私有桌面測試確認，拖曳預覽在放開前即從獨立分頁預覽變為合併預覽。切換過程沿用同一個預覽視窗，放開前尚未傳送分頁。另通過三項原生測試，涵蓋跨程序接收、只有目的視窗能取得分頁，以及目的視窗關閉後保留來源分頁。使用目前工作樹編譯的 release 測試執行檔，原有工作樹編輯一併參與編譯。

## 2026-12-20 SuperDesktop 開始選單索引搜尋驗收

- Windows 11 隱藏預覽透過正式工作列回呼開啟搜尋，再經開始選單的輸入處理送出 `notepad.exe`。兩組測試的本機檔案在 72 至 75 ms 出現在結果中，系統磁碟索引結果在 804 至 845 ms 補上，原本的本機結果保留。隔離到沒有索引的環境時，本機結果在 69 至 79 ms 出現。各次預覽皆正常退出，使用中的桌面與預覽程序維持原狀。
- 同一份 release 另跑十次開始選單開關，首幀 17.52 ms，暖開首幀中位數 15.56 ms。`superdesktop-app` 80 項與 `taskbar-ui` 103 項測試通過。搜尋與開啟報告分別位於 `SuperDesktop/target/start-indexed-verification-92b51891de764a27a3b32308db74f18c` 和 `SuperDesktop/target/start-opening-after-index-d913fdbe43bb49aea45bfe49c043b17e`。本輪驗證到搜尋結果送達開始選單，未操作檔案或完整安裝器升級。

## 2026-12-20 SuperDesktop 接入既有 SuperExplorer 索引

- 共用啟動器先顯示本機搜尋結果，再由短暫的查詢程序唯讀取用已就緒的 NTFS 索引。候選路徑以目前使用者身分驗證，取消搜尋會停止查詢程序。查詢有時間和結果數上限，索引缺失時本機結果仍可使用。資料庫格式與 MFT 壓縮設定沿用既有實作。
- Windows 11 實測以 `notepad.exe` 查詢已安裝的系統磁碟索引。正式 bridge 測試在 771 ms 取得桌面、文件與下載範圍外的有效檔案。另以隔離的空索引位置與空查詢驗證兩者皆正常回傳空清單。開始選單與應用程式回歸測試通過。本輪驗證到查詢程序及 bridge，完整安裝器升級和開始選單端到端操作待驗收。

## 2026-12-20 SuperDesktop 共用搜尋的資料夾結果

- 開始選單、工作列搜尋和選用快捷鍵共用的搜尋現在能按名稱找出資料夾，並沿用 SuperExplorer 的開啟與視窗重用路徑。文件結果保留副檔名與路徑原始大小寫，最近使用清單還原資料夾名稱。Windows 測試使用含中文字、空格和句點的資料夾，以及混合大小寫副檔名的文件，驗證結果、開啟命令和歷史還原。檔案提供程式目前仍使用桌面、文件與下載資料夾的有限範圍掃描。SuperExplorer 全碟搜尋介面與正式 Shell 啟動流程仍待整合驗收。
- Windows 11 build 26300 使用相同的 9,001 檔案測試資料，各送出七次查詢。減少掃描時重複查詢檔案類型後，應用程式、設定與檔案一起搜尋的提供程式往返時間中位數從 221.94 ms 降到 18.55 ms，最慢一次從 235.71 ms 降到 27.32 ms。此量測範圍是提供程式往返。報告位於 `SuperDesktop/target/folder-search-compare-7768d015cbeb4617af979a071e4119ff`。

## 2026-12-20 SuperDesktop 工作列事件與中斷重連

- 在 Windows 11 build 26300 強制終止測試專用工作列狀態程序。正式客戶端偵測中斷後 1,030 ms 重新訂閱並套用完整快照，包含原先的一秒重試延遲。回歸測試把新程序的時間戳設為較早，確認 Windows 校時後仍能接受新連線，並拒絕舊連線的更新。獨立提供程式的五秒閒置驗證只發出一次訂閱，期間沒有額外快照。
- Windows 私有視窗的新增、改名和移除事件均能更新視窗清單。合成顯示器、工作區與電源訊息通過合併測試。模擬第二螢幕移除、重新連線與 DPI 變更後，既有工作列重新計算位置。實體熱插拔、實際睡眠喚醒及為新接螢幕建立工作列仍須驗證或實作。

## 2026-12-20 SuperDesktop 共用系統狀態程序

- Windows 11 build 26300 的一組隔離配對複測中，兩版以相同的提供程式完成 18 筆完整桌面預覽閒置樣本並正常退出。共用系統狀態程序後，該程序從 2 個降為 1 個，整個程序樹峰值從 5 個降為 4 個，平均 CPU 從單核心的 30.44% 降至 14.71%，P95 私有記憶體從 565.8 MiB 降至 529.0 MiB。另以原生測試終止測試專用的狀態程序，確認客戶端能啟動新程序並重新取得快照。樣本位於 `SuperDesktop/target/status-worker-perf-0eab9f6c81d34bfabdfa9dfe43552f46`。

## 2026-12-20 SuperDesktop 完整預覽效能複測

- Windows 11 build 26300，以相同的 release 提供程式和淺色設定，比較先前保留的基準執行檔與 `7bd0e437`。開始選單暖開首幀中位數從 18.53 ms 到 20.34 ms。完整桌面預覽的閒置 CPU 平均由單核心的 9.62% 到 28.08%，P95 私有記憶體由 785.2 MiB 到 529.0 MiB，P95 工作集總和由 142.6 MiB 到 235.2 MiB。兩次峰值都是 5 個程序。舊版在 18 個樣本收齊後退出逾時，新版正常退出。
- 另做四秒分程序量測，兩個版本皆同時執行兩個 `system-status-host.exe`。該次複查的總 CPU 差距比完整取樣小，尚需重複量測才能歸因。結果與執行檔 SHA-256 位於 `SuperDesktop/target/matched-perf-9d81ead2f6d04cd9bf6ecd3b8a7eae60`。

## 2026-12-20 SuperDesktop 虛擬桌面工作檢視

- Windows 原生測試用獨立的頂層視窗確認可讀取桌面識別值及目前桌面的歸屬。回歸測試確認，其他桌面遮蔽的視窗仍可用於辨識桌面，當前桌面隱藏的視窗會排除。隔離的 `taskbar_settings_headful --surface task-view` 用兩個模擬桌面確認介面顯示視窗標題、目前桌面及視窗數量。模擬移動後更新兩側清單。真實跨桌面移動仍待實測。Windows 的公開介面支援查詢視窗歸屬與請求移動視窗，並未提供列舉或切換桌面的操作。[Windows IVirtualDesktopManager](https://learn.microsoft.com/en-us/windows/desktop/api/shobjidl_core/nn-shobjidl_core-ivirtualdesktopmanager)

## 2026-12-20 SuperDesktop 外觀設定頁

- 在隔離的 Windows 設定視窗，從「跟隨 Windows」以滑鼠切到「淺色」，用 Enter 切到「深色」，再開啟高對比，畫面立即更新。關閉及重啟後仍顯示深色及高對比。三次變更將測試設定檔的修訂版從 11 更新至 14，也保留工作列對齊、列數及減少動態效果的設定。另將同一份設定交給 SuperDesktop 預覽，確認載入高對比並完成開始選單繪製。日誌與設定檔位於 `SuperDesktop/target/appearance-settings-6a0c6bedcdc84fe2a01db1054604717f`。

## 2026-12-20 SuperDesktop 外觀跟隨系統

- Windows 隔離預覽分三種設定檔測試。跟隨系統解析為當時的深色，另外兩個設定檔分別解析為淺色與高對比。三次皆繪製開始選單、完成操作流程並正常退出。日誌位於 `SuperDesktop/target/appearance-verified-5672364a5fdf4a5b88210efbcc810ddd`。Win32 測試另送出合成的系統色彩事件，確認會觸發一次外觀更新。
- 實測期間曾在讀取高對比後錯誤釋放 Windows 保留的色彩配置指標，導致預覽偶發異常退出。修正後只讀取高對比旗標，三種預覽均完成驗證。[Microsoft System.Private.Windows.Core 的 Win32 實作](https://source.dot.net/System.Private.Windows.Core/Windows/Win32/PInvokeCore.SystemParametersInfo.cs.html)

## 2026-12-20 SuperDesktop 全螢幕工作列

- Windows 隔離預覽搭配另一個測試程序。一般含標題列的視窗最大化時，工作列維持顯示。切入無邊框全螢幕後，預覽只記錄一次工作列隱藏，按 Escape 退出時只記錄一次恢復。Win32 測試另確認其他螢幕的識別值不會隱藏該工作列，隱藏與恢復保留原有尺寸和位置，期間更新幾何也不會提早顯示。實機預覽涵蓋單一螢幕及測試程式的無邊框模式。紀錄與測試程式位於 `SuperDesktop/target/fullscreen-fixture-fdad714ee64f41378a7febc8f869b35d`。

## 2026-12-20 SuperDesktop 系統面板鍵盤操作

- 在 Windows 用 `taskbar_show_all_headful --mode panels --event-log <path>` 驗證音量滑桿從 40% 按兩次向右方向鍵後依序調成 45% 和 50%，每次只產生一個請求。用 Tab、Enter 或空白鍵操作降低音量、靜音、提高音量、切換測試輸入設定和開啟語言偏好，各自只產生一個事件。行事曆顯示測試日期所在的月份，Escape 可關閉面板。測試只記錄命令，音量與輸入法使用隔離的測試資料。事件紀錄位於 `SuperDesktop/target/panel-keyboard-d3bb6c9d4e914bfe8c08a685c6cfde51/events.txt`。

## 2026-12-20 SuperDesktop 工作列按鍵單次觸發

- 用 `taskbar_show_all_headful --mode status --event-log <path>` 隔離重現。修正前，滑鼠點一下音量再按一次 Enter 產生三個音量事件，其中 Enter 觸發了兩次。修正後，用滑鼠、Enter 或空白鍵操作音量、網路與電源、輸入語言、時鐘、開始、搜尋、應用程式按鈕和顯示桌面，每個輸入各產生一個對應事件。Shift+F10 在應用程式按鈕上派送該應用程式的快顯功能表動作。測試只記錄事件。前後紀錄分別位於 `SuperDesktop/target/taskbar-button-baseline-6d4fb801d4b94f9a92c588a826034e64/events.txt` 和 `SuperDesktop/target/taskbar-button-fixed-5fb0d36870ac4348897e4b7325ce7484/events.txt`。

## 2026-12-20 SuperDesktop 系統匣鍵盤操作

- 在 Windows 執行 `taskbar_show_all_headful --mode populated --event-log <path>` 的隔離視窗。用滑鼠開啟含三個圖示的面板，Tab 後按 Enter、再 Tab 後按 Space 各觸發一次且各自指向正確圖示。Shift+Tab 後按 Shift+F10 只觸發第一個圖示的快顯功能表動作。Escape 關閉面板，從保留焦點的「顯示所有系統匣圖示」按 Enter 只重新開啟一次。事件紀錄位於 `SuperDesktop/target/tray-keyboard-d3e8a94ba06d4f99bff2d67cc8ca201c/events.txt`。

## 2026-12-19 SuperDesktop 工作列設定鍵盤操作

- 在 Windows 執行隔離的 `taskbar_settings_headful --surface settings-keyboard`。驗證 Space 展開設定區段，Tab 後按 Enter 可切換搜尋圖示，方向鍵略過無法操作的小工具並切換開始選單分類，Tab 後按 Enter 只切換啟動器快捷鍵，Shift+Tab 可回到分類。Page Down 後捲軸由 0 移到約 67%，Escape 關閉測試視窗。測試設定只保留在測試程序內。

## 2026-12-19 瀏覽器下載選檔與釘選即時更新

- Windows 11 build 26300 與 Microsoft Edge 159.0.4402.55 使用隔離的瀏覽器設定檔，從本機 HTTP 測試頁下載純文字檔，再於 `edge://downloads/all` 點該檔的「開啟所屬資料夾」。當時測試資料夾沒有開啟視窗。由 `fc3f941d` 建置的常駐程序啟動隔離的測試接收端，收到分開的 `/select,` 和完整檔案路徑，與下載目的地逐字相符。
- 本機證據位於 `target/edge-reveal-probe-936e8bfd42ab499e92b1d05e0e4d1a01` 的 `fixture.json`、`fixture.py` 與 `selection.txt`。實測使用獨立資料夾註冊及測試接收端，涵蓋 Edge 到 Windows Shell、常駐程序及啟動參數的交接。
- 使用相同 Windows 與 Edge 版本另測兩個已開啟的 SuperExplorer 視窗。點擊 Edge 下載項目的「開啟所屬資料夾」後，下載資料夾原有視窗的檔案列反白，狀態列顯示已選取一個項目。另一個含同名檔案的視窗維持未選取，兩個原程序全程存活，隔離環境也沒有產生備援啟動紀錄。實測使用 `95315511-dirty` 工作樹建置的 GUI，瀏覽器及視窗各用獨立的設定檔。證據位於 `target/edge-reveal-warm-035af7650dd745f1b21fc1de1c922723` 的 `fixture.py`、`fixture.json` 與 `selection-verified.txt`。
- `native_pin_change_updates_registrations_without_replacing_known_windows` 驗證 Win32 目錄變更通知後，新增的釘選可在 Shell 找到，取消的釘選已撤銷，既有已知資料夾的視窗控制代碼保持相同。另有選檔常駐程序結束及多視窗選擇的隔離測試。
- 在 Windows 原生 Shell 重跑兩個已註冊視窗與冷啟動接收端測試。涵蓋以 `/` 註冊、帶結尾分隔符的資料夾，以及含中文、重音字母和表情符號的檔名。路徑比較的回歸測試涵蓋磁碟路徑的混用斜線及大小寫、不同檔名、磁碟根與磁碟相對路徑，以及 `\\?\` 路徑的特殊分隔符語意。
- 正式接管後的 Chrome 與 Firefox 操作仍待實測。

## 2026-07-27 真實 D: 排序與欄寬

- `scripts/smoke_sort_columns.ps1` 直接啟動 production app 至只讀 `D:\`，以 UIA InvokePattern 點四個 details headers 與 command Sort menu，再用實體滑鼠拖曳四個 separator 並在視窗外釋放、雙擊 auto-size。
- 最終證據 `target/sort-column-evidence/20260727-final5/report.json`：15 個真實 Shell items 在名稱、修改日期、類型、大小的兩方向都保持相同 identity set；選取的 `AI_Pic Folder` stable identity 未丟失；command menu 最終套用名稱遞減。
- 四欄 physical width 分別由 490→612、261→373、201→311、157→268，均於 window bounds 外 mouse-up 後生效；auto-size 後為 384、279、266、154。model tests另覆蓋 MINIMUM/MAXIMUM clamp、非作用中 tab 隔離、view/window terminal 與 1900 logical px 的水平 overflow。

## Search chrome 與分頁隔離（2026-07-27）

- 搜尋框使用 Explorer 尺寸 token、左側 search glyph 與右側可操作/可存取的清除按鈕；清除 Loading search 會取消 cancellation token、恢復原資料夾 snapshot，且不清掉該分頁的查詢歷史。
- `clear_search_cancels_work_restores_directory_and_keeps_history_per_tab` 驗證兩分頁歷史互不污染。
- 175% DPI headful capture：`target/visual-evidence/20260727-search-clear/screenshot.png`、`metadata.json`、`diagnostics.json`。
- `real_d_unicode_and_parsing_name_two_tab_state_isolation` 逐一以真實 `D:\`、位於 D 槽的巢狀 Unicode fixture、`shell:MyComputerFolder` 建立同 location 的兩分頁，驗證 history、selection、search、address draft 與 view anchor 隔離；temporary fixture 由 RAII 清除。
- `end_to_end_two_tab_search_replacement_navigation_cancel_and_partial_fallback` 於 2026-07-27 重跑通過；輸出在 `target/search-evidence/20260727-regression/two-tab-search.log`，涵蓋快速 replacement、navigation cancellation、Windows Search unavailable/fallback、partial terminal 與兩分頁隔離。

## Windows high contrast、dark D: baseline 與完整滑鼠控制（2026-07-27）

- Production startup 現在以 `SPI_GETHIGHCONTRAST` 讀取 Windows 狀態，啟用時以 `GetSysColor` 將 14 個 semantic slots 映射至 `COLOR_WINDOW`、`WINDOWTEXT`、`BTNFACE`、`GRAYTEXT`、`HIGHLIGHT`、`HIGHLIGHTTEXT`、`HOTLIGHT`，而非用 alpha 或固定 RGB 模擬。
- `scripts/smoke_high_contrast.ps1` 快照 HIGHCONTRAST flags，實機由 126 暫時切至 127，擷取後在 `finally` 還原為 126。`target/high-contrast-evidence/20260727-final-v2` 證明 app diagnostics 的 surface/text/selection 與當下 system colors 完全一致，disabled 與 selected 使用不同且 alpha=255 的顏色；人工檢視黃框、青色 focus/selection、白色 divider 均可辨識。
- `scripts/capture_dark_explorer_baseline.ps1` 快照並暫設 `AppsUseLightTheme=0`、廣播 theme change、恢復最小化的真實 D: Explorer，再擷取 Explorer 與 app，最後還原原登錄值。正式證據 `target/explorer-reference-evidence/dark-final-v3`：Explorer 2685×1621、app 1984×1272、兩者 DPI 168（175%）；cross-app common-region diff 為 31.974665%，只供逐區 review，不當作 self-regression gate。真實 D: dark screenshot 已人工確認為有效內容而非最小化/空白 frame。
- `scripts/smoke_mouse_controls.ps1` 對 11 個 enabled GPUI controls 逐一擷取 hover/pressed 並要求 frame hash 不同；對 Back、Forward、Paste、More 四個 disabled controls 要求 hover 前後 hash 相同。divider 由真實 `WM_LBUTTONDOWN/MOUSEMOVE/LBUTTONUP` 產生 Begin/EndNavigationPaneResize trace。
- Caption 不以 client button 假設驗證：腳本先由 UI Automation 取得實體 bounds、送 client move 同步 GPUI hit-test，再確認 `HTMINBUTTON=8`、`HTMAXBUTTON=9`、`HTCLOSE=20`，以 non-client mouse down/up 驗證 IsIconic、IsZoomed、restore 與 clean close。正式證據為 `target/mouse-evidence/20260727-all-v10`。

## 原生文字輸入、Windows IME 與 UI Automation（2026-07-27）

- Address 與 Search 已改用 `gpui_elements::editable_text`，共享 GPUI-CE 的文字輸入 bindings、selection、caret、marked composition 與 IME handler；Explorer 自有的 Tab、Shift+Tab、Enter、Escape 維持在文字輸入 context 中明確路由。
- `scripts/smoke_ime.ps1` 透過真實 Win+Space TSF 切換至 Microsoft Pinyin，確認目標 UI thread HKL 為 `0x8040804`、LANGID 為 `0x0804`，在 Search 輸入 `ceshi` 並以 Space 提交「测试」。隱私安全 trace 只記錄 byte/char 數與 `contains_cjk=true`，不記錄輸入內容；composition 結束後 `Ctrl+Shift+D` 仍由 Explorer dispatcher 處理，程式 exit 0。
- IME 證據：`target/ime-evidence/20260727-pinyin-final`，包含 composition、commit、後續快捷鍵三張 `PrintWindow` 截圖、各自 SHA-256、實際 HKL、diagnostics 與 stdout/stderr。175% DPI 實機驗證曾發現搜尋框被固定邏輯寬度推離畫面，已縮減 address/search 邏輯寬度並以最終截圖確認兩欄完整可見。
- `scripts/smoke_accessibility.ps1` 以 Windows `.NET UIAutomationClient` RawViewWalker 檢查 production AccessKit tree。最終證據 `target/accessibility-evidence/20260727-uia-final` 有 30 個 live nodes、29 個具名 nodes，涵蓋 Window、TabItem、Button、Document、Edit、Pane、Separator、ListItem、StatusBar；address/search 均為可鍵盤聚焦的 `ControlType.Edit`，active tab 與 selected row 的 selected state 正確。
- UI Automation 的 global focused element 為相同 process 的 application Window；目前 Windows AccessKit bridge 未在 RawViewWalker 的子節點回報 `HasKeyboardFocus=true`。焦點實際路由另由 `target/keyboard-evidence/20260727-editable-final` 的真實前景鍵盤事件與逐 surface `handled_surface` trace 交叉證明。啟用 AccessKit 後關窗會留下上游 bridge 的 invalid-window-handle diagnostic，但 lifecycle、exit code 與 UIA report 都乾淨完成。
- 引入 editable text 後，Windows debug UI thread 在預設 1 MiB PE stack 會於初次排版溢位；`explorer-app/build.rs` 對 MSVC binary 明確設定 `/STACK:8388608`，最終 IME、UIA、keyboard smoke 與 51 個 UI unit tests 均在該 production binary 通過。

## Windows Explorer D: light reference and cross-app diff

- 使用者提供的 D: 參考圖保存於 `target/explorer-reference-evidence/explorer-d-drive-light.png`，
  2667×1603、SHA-256 `8244D6C0DE21B6194C86151C9F6DF6187CD01FEC4D4B0FF36CCC608D42527A71`。
- `scripts/capture_explorer_reference.ps1` 透過 `Shell.Application` 以 LocationURL
  `file:///D:/` 找到真正 Explorer HWND，於 DWM present 後使用
  `PrintWindow(PW_RENDERFULLCONTENT)` 擷取；證據：
  `target/explorer-reference-evidence/d-drive-light-175`。
- Explorer：Windows build 26200、Explorer `10.0.26100.8875`、light、Microsoft
  JhengHei UI/system UI、DPI 168（175%）、2685×1621。
- app：`target/explorer-reference-evidence/app-light-175`，同機、light、同 font、DPI
  168，2684×1620。1×1 px 尺寸差是 1.75 scaling rounding tolerance。
- cross-app diff：`target/explorer-reference-evidence/light-diff-175`；4,348,080 pixels
  比較後 1,012,319 pixels 超過 12/channel（23.281977%），mean max-channel delta
  12.4103。這不是 self-regression pass/fail gate，而是區域差異證據。
- 已依 reference 修正結構順序為 tab → address/search → command → content，並補上
  selected row、active/inactive selected semantic fill。仍可見差異：Explorer 的完整
  namespace navigation、details columns/metadata、系統 icons、較完整 command set 與精確
  typography 尚未達 parity；這些差異沒有被 baseline approval 隱藏。

## Interaction fixture evidence

- 路徑：`target/interaction-evidence/{hover,pressed,focused-light,focused-dark,disabled,selected}`。
- hover/pressed 由 Win32 mouse messages 實際命中 `+ New`；相同 1984×1272 capture
  的像素差異為 7,080（0.280546%），唯一 bounding box `(33,103)-(164,158)`。
- focused-light/focused-dark 顯示 Search focus ring；disabled 顯示不可用 navigation 與
  file commands；selected 顯示一個 stable-identity selection 與 `1 selected` status。
- active/inactive 由 `WM_ACTIVATEAPP/WM_NCACTIVATE/WM_ACTIVATE` 驅動 GPUI production
  activation path；兩張 1599×992 capture 有 77,169 pixels 不同（4.864999%），差異
  bounds `(33,32)-(1586,311)`，涵蓋 non-client chrome、active tab 與 selected row。
- metadata 保存 OS/Explorer/app/GPUI revision、theme、logical/physical size、font、
  screenshot/diagnostics SHA-256。實際 DPI 168（175%）與預期 100% 不符，僅作
  interaction fixture 證據，不作 DPI baseline。

本文件記錄實際執行結果；`target/` 路徑是本機 ignored artifacts，不是提交後仍存在的固定連結。

## 成品啟停與 panic

- Tester：Codex；Windows 11 Professional x64 10.0.26200 Build 26200；Explorer `10.0.26100.8875`；實際 window DPI 168（175%）；NVIDIA GeForce RTX 5090。
- Release lifecycle：`scripts/smoke_windows_lifecycle.ps1 -Profile release -SkipBuild` 通過。視窗從 1134×727 resize 至 1254×807，`WM_CLOSE` 後 exit 0，依序寫入 `window_ready`、`application_stopped`、`clean_shutdown`。
- 完整 window-state evidence：`target/smoke-evidence/20260726T161136893Z-1c5da15d8eea4e68a592686a94984007`。流程為 ready → resize → minimize/restore → maximize/restore → close；`IsIconic`/`IsZoomed` 驗證成功，四張 `PrintWindow(PW_RENDERFULLCONTENT)` 圖片只包含目標 HWND，不會擷取後方使用者視窗。
- Ready snapshot：120 threads、860 process handles、46 GDI handles、21 User handles、70,430,720 bytes working set。完成視窗互動後：120 threads、864 process handles、46 GDI handles、22 User handles、69,574,656 bytes working set；短流程沒有 thread/GDI成長，handle/User差異分別 +4/+1。
- Controlled panic：release `explorer-app.exe` 在 `EXPLORER_TEST_PANIC=1` 下 exit 101；指定 log 具有 `panic` event、版本、thread、location 與受控訊息，測試 sensitive root 未出現在 log。evidence：`target/panic-evidence/20260726T155330224Z-20cc00c9693949f9801b9b44d43d1bfb`。
- Panic 後立即執行上一個 lifecycle case 仍通過，證明沒有留下會阻止下次啟動的半寫程序狀態。
- 已知差異：GPUI-CE 在 `WM_CLOSE` 後仍輸出 invalid-window-handle tracing error；使用者可見流程、ordered cleanup 與 exit code 不受影響，但此差異不能當作已修復。

## Release startup 與資源基線

### UI callback percentile benchmark

- 命令：`cargo test -p explorer-ui --release performance::tests::measures_production_dispatcher_callback_percentiles -- --ignored --nocapture --exact`。
- 每個 workload 20,000 samples，直接呼叫 production `dispatch_action`，release optimized、
  無 debugger；主機為 Ryzen 9 9950X3D、128 GiB、Windows build 26200。
- ResizeNavigationPane：median 100 ns、p95 200 ns、max 105,400 ns、`over_4ms=0`。
- ToggleTheme：median 100 ns、p95 100 ns、max 22,500 ns、`over_4ms=0`。
- FocusTraversal：median 100 ns、p95 100 ns、max 44,900 ns、`over_4ms=0`。
- 無超過 4 ms 樣本，因此沒有慢樣本原因。production root 仍逐 callback 記錄 duration，
  超過 budget 時發出 warning。headful interaction captures 均先收到 GPUI
  `on_next_frame` ready marker，再以 `DwmFlush` 同步 compositor 並用
  `PrintWindow(PW_RENDERFULLCONTENT)` 擷取；六個狀態皆產生完整 frame，未出現半繪製或
  timeout。這是 frame-present 診斷，不宣稱 GPU frame-time percentile。

- Harness：`scripts/smoke_windows_repeated.ps1 -Profile release -Runs 10 -SkipBuild`，從 process launch 量到 `window_ready`，每個樣本是全新 process。
- Hardware：AMD Ryzen 9 9950X3D（16C/32T）、128 GiB RAM、RTX 5090；debugger 未附加。量測時仍有互動式 Codex 工作負載，並非隔離 benchmark runner，這是數值限制。
- Evidence：`target/smoke-repeat-evidence/20260726T155100288Z-ca78545b2b64483297621adddb87322f`。
- 第一個 post-build process（cold）286.445 ms；其餘 9 個 warm processes median 262.962 ms、p95 313.247 ms；全部 10 個 median 263.384 ms、p95 313.247 ms。
- 10/10 exit 0、無殘留 PID、每輪 diagnostics flush 完整。threads 119–120、process handles 886–902、GDI handles 固定 48、User handles 25–26、peak working set 73,207,808–76,001,280 bytes；沒有逐輪單調成長。
- 目標 800 ms cold／400 ms warm 在此機器達成。此結果是短週期 process soak，不取代同一 process 的長時間 navigation/operation queue soak。
- `scripts/smoke_windows_repeated.ps1` 的每輪 lifecycle包含resize與close；window-state harness另驗證minimize/maximize。所有 service request在close前到達terminal，沒有殘留process。這能驗證navigation-free短soak，不宣稱長時間全能力queue soak。

## Cargo、架構與 OpenSpec

- `cargo fmt --all --check`：exit 0。
- `cargo check --workspace --locked`：exit 0。
- `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings`：exit 0。
- `cargo test --workspace --locked`：exit 0；包含 real-folder、destructive operation、OLE Clipboard、native drag cancel、Shell context menu 與 search E2E。三個昂貴／headful案例保持 explicit ignored，需以專用命令執行。
- `scripts/check_architecture.ps1`：UI 無 Shell/Windows dependency 或同步 filesystem I/O；`explorer-test-support` 只出現在 app/Shell 的 dev dependency graph。
- `Cargo.lock` SHA-256：`6466888933319B163D9B06C5347A93090A2045384A61E42A0BFE98004D005995`，gates 前後無 diff。
- GPUI-CE submodule：`gpui-ce/gpui-ce` commit `f9740c88e5f799cef36c14662e3bccff9e0ca363`；workspace 使用 path package `gpui 0.2.2` / `gpui_windows 0.1.0`。
- `openspec validate build-rust-gpui-windows-explorer --strict`：valid。`openspec status --change ...`：proposal/design/specs/tasks 4/4 complete。

## Production safety review

- UI graph 無 COM/Shell 型別；apartment-affine COM interfaces 只在 Shell STA 或獨立 OLE/menu worker 內存活，不裸跨 thread。
- 所有 destructive integration targets 由 owned temporary-root guard 驗證；drive root、workspace、user profile、unresolved target 與 reparse escape 都被拒絕。
- Clipboard/OLE 的 `IDataObject`、`STGMEDIUM`、`HGLOBAL`、PIDL、HMENU、HWND 與 kernel handle 均由明確 RAII/transfer contract 管理；unsafe call sites 有 `SAFETY` ownership/thread/cleanup 理由。
- terminal ledger、generation、cancellation 與 timeout tests 覆蓋 exactly-once terminal、stale rejection、late worker suppression、bounded cancel 與 timeout recovery。
- Review 移除沒有 production consumer 的預留 `OwnedPropVariant`/`into_raw`；COM progress mutex poison 改為記錄並恢復，避免 panic 穿越 FFI callback。
- 剩餘 production `expect` 僅位於 constructor/window/parser/PIDL/buffer bounds 的局部已證明 invariant；它們不處理使用者輸入或 native failure。固定 RGB 掃描為 0；semantic colors 由 theme provider 統一供應。

## 視覺 fixture

- Fixture 支援 `empty`、`populated`、`error`、`multi-tab`、`operation`、`drag-cue`、`search` 七種 deterministic model state；不依賴真實 C:\ 內容。
- 2026-07-26 在實際 175% DPI 擷取七種 light state，位於 `target/visual-state-evidence/<state>`。DPI metadata 明確為 expected 100%、actual 168 DPI、`matches_expectation=false`，所以只能證明 state/harness，不是正式 DPI baseline。
- `DwmFlush` 在 ready marker 後同步 compositor，避免 CopyFromScreen 擷取半完成 frame；multi-tab、drag cue、operation center、partial search 與 error 畫面均經實際檢視。
- 100/125/150/200%、high contrast、Explorer 同尺寸 light/dark diff、Narrator/IME 與第三方 extension 仍需對應實機環境；沒有把這些 case 宣稱為通過。
# Capability soak（2026-07-27）

- 命令：`scripts/run_capability_soak.ps1 -Runs 3 -OutputDirectory target/capability-soak-evidence/20260726-full-3run-v3`。
- 完整機器可讀報告：`target/capability-soak-evidence/20260726-full-3run-v3/report.json`；摘要：同目錄 `report.md`；每個 workload 另保存 stdout/stderr。
- 七個 workload 各三輪皆 exit 0，且無殘留 descendant process；個別測試內的 queue、resource 與 disk oracle 亦全部通過。
- nearest-rank median / p95（ms）：multi-tab 679.235 / 709.372、folder-100k 27455.837 / 27733.315、file-operations 3559.957 / 4108.492、clipboard-ole 7105.789 / 7171.620、ole-drag 1133.466 / 1153.978、context-menu 1689.678 / 1729.507、search-100k 31793.046 / 32652.389。
- 全輪峰值：clipboard-ole 78 threads、2064 handles、206,696,448 bytes working set；context-menu 43 threads、1028 handles；folder-100k 115,015,680 bytes working set。GDI/USER 與逐輪資料保存在 JSON。
# Headful keyboard-only traversal（2026-07-27）

- production root 現在持有並追蹤同一個 GPUI `FocusHandle`；視窗建立時即聚焦，Tab／Shift+Tab 透過正式 key binding 與 typed dispatcher 移動，不是測試專用 state mutation。
- `scripts/smoke_keyboard_navigation.ps1` 使用 foreground Win32 keyboard events，全程不送 pointer click；依序驗證 FileView → StatusBar → WindowChrome → TabStrip → CommandBar → AddressBar → Search → NavigationPane → FileView、反向 traversal、Ctrl+L、Ctrl+F、Ctrl+Shift+D 與 Alt+F4。
- 證據：`target/keyboard-evidence/20260727-headful-v7`，含 14 張逐步 `PrintWindow` 截圖、11 個相異 frame hash、`report.json`、fixture diagnostics 與 clean lifecycle log。light command-bar ring、dark address ring 已人工檢視清楚可辨。
- 執行時 production trace 對每步回報正確的 `handled_surface`，所有 action outcome 均為 `Handled`，Alt+F4 走 `CloseWindow` 並 exit 0；未觀察到焦點遺失或 binding 衝突。
- 此測試也找到並修正先前 root 無 GPUI focus owner、原生按鍵無法進入 dispatch tree 的真實缺陷；artifact finalizer 改用 staging PE 寫入 manifest，以避免新連結 binary 的短暫共享鎖。
