# 匯入既有伺服器：rename，不複製

2026-12-22

## 使用者需求
匯入要用 mv，不能用 cp：300 GB 以上的伺服器複製會爆空間又花很久。

## 決策（使用者選定）
- 由主機端 `deploy/align-import.sh`（root）執行。容器內無法跨 bind mount rename，也無法 chown。
- 同一檔案系統：用 perl `rename()` 直接呼叫 rename(2)，失敗就回報 EXDEV，不會像 `mv` 那樣自動改成複製。不依賴 `mv --no-copy`，因為較新的 Ubuntu 可能改用 uutils coreutils，行為不一定相同。
- 跨檔案系統（另一顆硬碟、分割區、btrfs subvolume、ZFS dataset、不同 bind mount）：預設拒絕且不做任何變更。加 `--allow-copy` 才會先顯示 du/df、詢問、`cp -a` 到 `.partial`，再 rename，最後才刪除來源。
- 匯入前檢查：名稱格式、目標不存在、未登記、來源與資料資料夾互不包含、沒有行程的 cwd 在來源內（伺服器必須已停止）、容器正在執行。
- 搬移後執行 `chown -R 10001:10001`（只改 metadata，不複製資料），再 `docker exec align align-agent adopt <name>` 寫入 meta。執行中的 agent 每次列出實例時會重新掃描 meta 資料夾。
- adopt 只在資料夾內剛好有一個 Paper/Folia/Velocity jar 時自動選用，否則必須用 `--jar` 指定。jar 路徑經 fsguard 檢查，不能跳出資料夾。

## 跨檔案系統的機率
單一磁碟、預設安裝時通常是同一個檔案系統。以下情況則不同：伺服器放在另一顆資料碟、LVM/ZFS/btrfs 分開切的磁碟區，或 /srv 單獨掛載。setup.sh 會提醒把資料資料夾放在既有伺服器所在的硬碟。

## 2026-12-22：複製流程與執行中偵測改寫
- 原問題：複製中斷後會留下 `.partial`，重跑時 `cp -a` 會把來源複製到它裡面，接著刪除來源，留下錯亂的實例。
- 改為每次用新的暫存資料夾，任何失敗或中斷都會移除。順序：複製、比對清單（類型、大小、時間、連結、路徑）、`sync -f`、chown、改名、登記、再次確認來源沒有行程使用且沒有變動，最後才刪除來源。
- 比對只看 metadata，不重讀內容：數百 GB 全部重讀要花很久，讀寫錯誤則由 cp 與 sync 回報。
- 執行中偵測改用裝置編號加 inode，比對所有行程的 cwd 與開啟的檔案。原本只比 cwd 路徑，其他容器內或從別處啟動的伺服器會漏掉。
- 還沒執行過 setup.sh（沒有 .env）時，腳本原本會不說原因就結束，已修正。
