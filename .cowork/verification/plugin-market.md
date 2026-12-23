# 插件功能驗證

日期：2026-12-23

環境：Windows 上的 GUI，連到本機 127.0.0.1 的 agent；實例是只有核心標示的假伺服器（Paper 1.21.4、Folia 1.21.4、Velocity 3.4.0），沒有真的開機。插件與網站都是真的。

- 自動測試：agent 63 項、GUI 68 項通過，clippy 無警告。
- Modrinth：搜尋、圖片、版本清單、安裝 EssentialsX Chat 並帶入依賴 EssentialsX。
- 辨識舊版 Chunky、檢查更新、更新 1.4.28 → 1.4.40（舊 jar 進入備份）、停用。
- Hangar 對 Folia：安裝 ViaBackwards 並帶入 ViaVersion，需先勾選確認。
- Velocity：能列出 LuckPerms 的 Velocity 版本。過程中發現核心版本帶有 `(git-…)` 時認不出來，已修正。
- 匯出：ZIP 內容與雜湊正確；腳本實際執行後下載的檔案雜湊相符，再次執行不覆蓋既有檔案。

補測（真的 Paper 1.21.11）：以這些功能下載的 EssentialsX、EssentialsX Chat 與 Chunky 都能開機載入。

購物車（2026-12-23，同一套假伺服器）：GUI 測試 72 項通過，clippy 無警告。實際選了 VeinMiner Enchantment 與 WorldEdit，切換到別的實例再切回來仍在；檢視時自動補上依賴 VeinMiner，一次裝好三個 jar 後購物車清空。中英文、深淺色與 900 px 寬的畫面都看過。重複提醒：先加入 Modrinth 的 Chunky，再加入 Hangar 的 Chunky 會出現提醒；選「仍要加入」後安裝，會在變更前停止，插件資料夾的檔案雜湊不變。「改用這個」只有單元測試。安裝中途失敗與核心更換後的提示沒有實際操作過（核心不符只有單元測試）。

手動上傳多個 jar（2026-12-23，同一套假伺服器）：GUI 測試 74 項通過，clippy 無警告。一次選 Chunky、WorldEdit 與 ViaVersion，對話框列出要刪除與換上的檔名；「只裝新插件」只多了 ViaVersion，「刪除並安裝」換掉三個 jar 並各留一份備份，停用中的 Chunky 仍是停用。系統的多選檔案視窗沒有實際操作過，測試時直接指定路徑。

未測：Linux 上的新版 agent、測試主機（agent 仍是舊版）、Velocity 的實際安裝、中途斷線。

已知：柔和風格在視窗寬度約 1090 px 以下時，標題列按鈕會把內容撐出畫面，這是原本就有的問題。
