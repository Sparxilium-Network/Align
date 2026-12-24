# .cowork 索引

| 檔案 | 摘要 | 關鍵字 |
|------|------|--------|
| `decisions/architecture.md` | Align 架構：Docker agent 當伺服器父行程、只走 SSH、不管理埠與設定，從 ABMPT 移除的項目，以及非 UTF-8 設定檔的處理 | architecture, docker, ssh, parent-process, abmpt, encoding |
| `decisions/agent-process-control.md` | 主控台輸出讀取、關閉 agent 時不再啟動伺服器、開機中停止與強制停止 | agent, process, console, encoding, shutdown, boot, stop, force |
| `decisions/dependencies.md` | 套件升級時的選擇：SSH 演算法、根憑證、加密後端 | dependencies, cargo, audit, russh, reqwest, rustls |
| `decisions/import-by-rename.md` | 匯入既有伺服器用主機端 rename，跨檔案系統預設拒絕，`--allow-copy` 才複製；選擇伺服器 jar、複製流程與執行中偵測 | import, adopt, rename, exdev, mv, copy, running, jar, menu |
| `decisions/deployment-trust.md` | 管理員金鑰唯讀掛載、主機金鑰風險、sudo 步驟由使用者執行、資料資料夾檢查、主機設定的位置 | admin_keys, uid, sudo, host-key, security, data-folder, env, settings, upgrade |
| `decisions/folder-access.md` | 主機帳號以 ACL 存取伺服器資料夾與備份的做法與驗證 | access, acl, sftp, permission, setup |
| `decisions/gui-skins.md` | GUI 兩種風格、自製元件的理由與注意事項 | gui, skin, theme, slint, widgets |
| `decisions/file-list.md` | 設定檔清單漏檔案的原因、數量限制與讀取順序 | files, config, list, limit, truncated |
| `decisions/gui-settings-files.md` | GUI 設定檔損壞或讀不到時的處理 | gui, settings, config, corrupt, encoding |
| `decisions/gui-structure.md` | GUI 程式依職責與分頁拆檔、狀態分組、畫面更新順序與驗證結果；兩邊的模組資料夾 | gui, agent, module, folder, structure, state, worker, refactor |
| `decisions/app-icon.md` | 改用字母 A 圖示的理由、向量原稿與小尺寸處理 | icon, logo, svg, ico |
| `decisions/plugin-market.md` | 插件從 Modrinth 與 Hangar 安裝更新的做法、測試版與其他 Minecraft 版本、購物車、手動上傳多個 jar、圖片與詳細資料、來源紀錄、啟用停用、匯出 | plugin, cart, upload, modrinth, hangar, sha512, disable, export, beta, version |
| `decisions/plugin-snapshots.md` | 插件快照的內容範圍、存放位置與還原規則 | plugin, snapshot, restore, backup, config |
| `decisions/instance-settings.md` | 更換實例的版本或 jar、記憶體、Java、JVM 參數與常用參數的做法、警告與驗證 | instance, jar, version, memory, java, jvm, gc, zgc, aikar |
| `decisions/pending-changes.md` | 判斷與標示重新啟動後才生效的變更 | pending, restart, plugin, properties, highlight |
| `decisions/ssh-connection-limits.md` | 已登入與尚未登入的 SSH 連線分開限制、登入期限 | ssh, connection, limit, login, timeout |
| `decisions/world-reset.md` | 部分重置只刪區塊、保留種子與玩家資料，終界龍戰鬥重設 | world, reset, seed, legacy, dragon, nbt |
| `verification/data-loss-fixes.md` | 匯入、setup.sh、世界重置、設定檔編碼修正的驗證結果與未測項目 | import, reset, encoding, verification |
| `verification/dependencies.md` | 2026-12-24 套件升級後的測試、新舊版本互連與未測項目 | dependencies, verification, russh, download |
| `verification/gui-skins.md` | GUI 風格的截圖與互動測試結果、窄視窗已知問題、未測項目 | gui, skin, capture, verification |
| `verification/pending-changes.md` | 尚未生效標示的實測結果與未測項目 | pending, restart, verification |
| `verification/plugin-market.md` | 插件搜尋、購物車、多檔上傳、詳細資料、更新、停用、匯出的實測結果與未測項目 | plugin, cart, upload, modrinth, hangar, verification |
| `verification/plugin-snapshots.md` | 插件快照建立與還原的實測結果與未測項目 | plugin, snapshot, restore, verification |
| `verification/prototype-e2e.md` | 測試主機上的原型實測結果、過程中修正與待測項目 | e2e, verification, import, gui |
| `verification/review-fixes.md` | 審查問題修正的驗證結果、測試主機上的複測與未測項目 | verification, console, stop, ssh, setup, gui, upgrade |
