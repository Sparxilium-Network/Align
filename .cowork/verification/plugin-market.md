# 插件功能驗證

日期：2026-12-23

環境：Windows 上的 GUI，連到本機的 agent；實例是只有核心標示的假伺服器（Paper 1.21.4、Folia 1.21.4、Velocity 3.4.0），沒有真的開機。插件與網站都是真的。

自動測試：GUI 75 項通過、agent 67 項通過（最後一次為加入插件詳細資料後）。clippy 皆無警告。

## 搜尋、更新、匯出
- Modrinth：搜尋、圖片、版本清單、安裝 EssentialsX Chat 並帶入依賴 EssentialsX。
- 辨識舊版 Chunky、檢查更新、更新 1.4.28 → 1.4.40（舊 jar 進入備份）、停用。
- Hangar 對 Folia：安裝 ViaBackwards 並帶入 ViaVersion，需先勾選確認。
- Velocity：能列出 LuckPerms 的 Velocity 版本。過程中發現核心版本帶有 `(git-…)` 時認不出來，已修正。
- 匯出：ZIP 內容與雜湊正確；腳本實際執行後下載的檔案雜湊相符，再次執行不覆蓋既有檔案。
- 真的 Paper 1.21.11：以這些功能下載的 EssentialsX、EssentialsX Chat 與 Chunky 都能開機載入。

## 購物車
- 選 VeinMiner Enchantment 與 WorldEdit，切換到別的實例再切回來仍在；檢視時自動補上依賴 VeinMiner，一次裝好三個 jar 後購物車清空。
- 先加入 Modrinth 的 Chunky，再加入 Hangar 的 Chunky 會出現提醒；選「仍要加入」後安裝，會在變更前停止，插件資料夾的檔案雜湊不變。
- 搜尋與購物車畫面看過極簡深色、柔和淺色，以及 900 px 寬的英文畫面。
- 只有單元測試：「改用這個」、核心更換後要求重新選擇。

## 手動上傳多個 jar
- 一次選 Chunky、WorldEdit 與 ViaVersion，對話框列出要刪除與換上的檔名。
- 「只裝新插件」只多了 ViaVersion；「刪除現有檔案並安裝」換掉三個 jar 並各留一份備份，停用中的 Chunky 仍是停用。
- 對話框只看過極簡深色的中文畫面。

## 插件詳細資料
- Modrinth（EssentialsX Chat）與 Hangar（ViaVersion）的圖片、說明、作者、網站與依賴都正確顯示；來源不明的插件顯示首字與「不明」。
- 「設定檔」按鈕會切換到該插件的資料夾。連到舊版 agent 時顯示提示，其餘資料照常。
- 對話框看過極簡深色與柔和淺色的中文畫面；英文只看過清單。

## 2026-12-24：個別插件允許測試版
- 以只發佈 Beta 的 Pl3xMap 實測：未允許時提示它只有測試版；在詳細資料勾選後立即重新檢查，找到新的 Beta 並標示類型。
- 該 Beta 標示需要 Fabric API（沒有 Paper 版）：安裝前列出並要求確認，確認後更新成功，舊 jar 留有備份。

## 2026-12-24：購物車對話框
- 以 VeinMiner Enchantment（一個必要依賴）與 Multiverse-Core（四個可選依賴）實測：圖片、說明與依賴名稱都有顯示；勾選兩個可選依賴後，檢視畫面與實際安裝的五個 jar 相符，裝好後購物車清空。
- 移出購物車後，選取的插件正確更新。看過極簡深色中文與柔和淺色英文。
- 未測：依賴很多而需要捲動時、窄視窗、Hangar 的插件。

## 未測
- 詳細資料裡的網站按鈕（會開啟瀏覽器）、Velocity 插件的詳細資料（只有單元測試）。
- 在 Linux 主機上實際操作這些功能、Velocity 插件的實際安裝。
- 安裝中途失敗或斷線。
- 系統的多選檔案視窗（測試時直接指定路徑）。
