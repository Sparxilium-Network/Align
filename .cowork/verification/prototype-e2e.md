# 原型實測紀錄

2026-12-22，測試主機（Ubuntu 26.04，Docker 29.10，8 核心）。

## 已通過（透過 SSH `align-rpc`，與 GUI 相同協定）
- setup.sh 建置並啟動，主機金鑰指紋與 ssh-keyscan 取得的一致。
- 下載 Paper 1.21.11（2.1 秒）、建立實例並寫入埠、自動下載 Java 21。
- 開機 24.6 秒判定完成；主控台指令經 stdin 執行，輸出出現在日誌；主控台 `stop` 被擋下。
- 修改 server-port 後重啟，GUI 顯示新的埠；關機約 3 秒，exit code 0，未強制結束。
- 檔案編輯有備份；`../../ssh/host_ed25519` 被拒絕。
- GUI 實際連線：實例清單、狀態圖表、主控台、設定檔樹狀清單正常。

## 過程中修正
- GUI 設定檔頁仍提到機密值遮蔽，Align 已不遮蔽，移除該說明。
- 匯入腳本新增符號連結檢查：絕對路徑或指向資料夾外的連結在容器內無效，世界若是連結會被重新產生。現在會列出並詢問。
- 匯入腳本的 chown 加上 `-h`，明確不更動連結目標的擁有者。

## 匯入實測（使用者以 root 執行）
- 伺服器仍在 screen 執行時：拒絕，並指出行程。
- 來源在 tmpfs（不同檔案系統）：拒絕，沒有任何變更。
- 同一檔案系統、246 MB 的 Paper 1.21.4：約 1 秒完成（含 chown 與登記），搬移前後 inode 相同，證明是 rename。
- 不必重啟 agent 就出現在清單；沿用原本的 jar 與埠，自動選 Java 21，12.2 秒開機。日誌沒有「No existing world data」，未產生新世界。
- 兩台伺服器同時執行正常。

## 待測
- 數百 GB 且檔案數很多的伺服器（rename 是瞬間，但 chown、連結檢查與執行中偵測會隨檔案數增加）。`--allow-copy` 已在容器中測過，見 `data-loss-fixes.md`，尚未在真實主機上使用。
- 玩家在後端間切換（兩台測試後端版本不同，同一個用戶端進不去）、代理與後端在不同主機、Folia、主機重新開機後的自動啟動（升級 agent 後的自動啟動已測過，見 `review-fixes.md`）。

## 軟體類型顯示（2026-12-22）
- agent 新增 software 與 software_version 欄位（讀核心 jar，依檔案大小與修改時間快取），GUI 顯示 Paper／Folia／Velocity 標籤與版本。

## Velocity 實測（2026-12-22）
- Velocity 4.4.1 下載、建立並寫入 bind 埠、1.3 秒開機；接上 Paper 1.21.4 與 1.21.11 兩台後端，modern forwarding。
- 用自寫的最小客戶端（協定 769，離線模式）經代理登入，成功進入 1.21.4 後端；後端記到玩家的真實 IP，GUI 所用的人數（代理與後端）都是 1。
- 不經代理直連後端會被拒絕（This server requires you to connect with Velocity）。
- 測試期間代理曾設 online-mode=false，測完已改回 true。兩台測試後端的 paper-global.yml 當時是 online-mode: false。
- 2026-12-24 改為 true 後，以正版帳號經代理（online-mode=true）登入 1.21.4 後端成功，後端記到正版 UUID，代理與後端的人數都是 1。
