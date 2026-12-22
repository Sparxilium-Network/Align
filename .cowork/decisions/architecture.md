# Align 架構決策

2026-12-22

## 結論
- 每台主機一個 agent（Docker 容器，`network_mode: host`，uid 10001），是該主機所有 Minecraft 伺服器的父行程。GUI 透過 SSH 連線，可同時管理多台主機。
- 從 ABMPT-MCP 與 ABMPT-GUI 複製後改寫（同為使用者自己的 AGPL-3.0 專案）。

## 為何選父行程 + Docker，而非 systemd + FIFO
- 開機完成判斷、存檔後關機、逾時強制結束、stdin 主控台、Java 自動下載，在 ABMPT 中都已實作並測過，直接沿用，工作量最小。
- 安裝只需 setup.sh，不必寫 unit、polkit 或 FIFO。
- 代價：重啟或升級 agent 時，該主機的伺服器全部停機。跑 proxy 的主機升級時，所有玩家都會斷線。已告知使用者，由使用者接受。

## 從 ABMPT 移除
- HTTPS/MCP 端點、token、TLS、一次性上傳網址：只剩 GUI 一種客戶端，SSH 就夠了。
- 埠分配、受管的 server.properties 欄位、Velocity 後端巢狀與 velocity.toml 管理、RCON、預設插件（Modrinth）、instance_initialize：正式環境由管理員自己設定，Align 不插手。
- TPS（原本靠 RCON 取得）。線上人數改用 Server List Ping，查詢伺服器自己設定的埠。
- 設定檔遮蔽：所有呼叫者都是管理員金鑰，`mask_secrets` 固定為 false。

## 保留
- SSH 規則：只接受公鑰（Ed25519/ECDSA P-384/P-521）、只允許 ML-KEM kex、拒絕 shell/exec/pty/轉發。
- 檔案工具、備份、插件部署與回復、世界重置、PaperMC 與 Adoptium 下載（含 SHA-256 與 GPG 檢查）、稽核紀錄。
- 主控台阻擋 `stop`/`restart`（Velocity：`shutdown`/`end`），讓 agent 掌握伺服器狀態。

## 已確認
- User-Agent 為 `Align/<ver> (https://github.com/Sparxilium-Network/Align)`，使用者已確認 repo 網址。

## 2026-12-22：非 UTF-8 的 server.properties
- 原問題：讀取失敗會被當成空檔，寫回後其他設定全部消失。
- 改為比照 Minecraft：不是 UTF-8 就以 ISO-8859-1 逐位元組讀取，寫回時沒改到的位元組完全不變；其他讀取錯誤直接回報，不寫入。
- 通用檔案編輯器仍只接受 UTF-8，會拒絕開啟，不會改壞檔案。
