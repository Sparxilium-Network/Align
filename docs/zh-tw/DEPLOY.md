# 部署 Align agent

> 最後修改：2026-12-24 ｜ 基於 commit：`26e5a1e`

[English](../DEPLOY.md)

每台跑 Minecraft 伺服器的主機上，各跑一個 agent。agent 是一個 Docker 容器，那台主機的每個伺服器都由它啟動，是它的子行程；Align GUI 透過 SSH 連到它。

agent 不分配埠，也不改寫伺服器設定。伺服器的監聽位址，就是它自己的 `server.properties` 或 `velocity.toml` 裡寫的，跟你從 shell 直接啟動時完全一樣。只有新建伺服器時會寫入幾個初始值：`eula.txt`、MOTD，以及你有填的埠。

## 需求

- Linux，安裝 Docker Engine 和 Compose 外掛。Ubuntu 上執行：
  `sudo apt-get install -y docker.io docker-compose-v2`
- 建置映像檔需要約 2 GB 空間，另外加上伺服器本身需要的空間。

## 安裝

```sh
git clone https://github.com/Sparxilium-Network/Align.git align
cd align/deploy
sudo ./setup.sh
```

`setup.sh` 會詢問以下項目：

| 問題 | 預設值 | 說明 |
|---|---|---|
| 資料資料夾 | `/srv/align` | 所有實例、jar、備份和 Java 都放在這裡。請放在既有伺服器所在的同一顆硬碟，匯入時才不必複製。必須是新資料夾、空資料夾，或既有的 Align 資料資料夾。因為擁有者和權限會被改掉，系統資料夾、家目錄和有其他內容的資料夾都會被拒絕。之後再改不會搬移任何東西：Align 會從空資料夾重新開始，SSH 主機金鑰也會換新。 |
| GUI 位址 | `0.0.0.0:3320` | SSH 監聽位址。容器使用主機網路，建議填主機的區網或 VPN 位址。 |
| Minecraft EULA | 否 | 只有新建伺服器時需要。匯入的伺服器沿用它自己的 `eula.txt`。 |
| 管理員金鑰 | – | 用方向鍵和空白鍵勾選。清單包含已允許的金鑰，以及這台主機各帳號 `authorized_keys` 裡的金鑰（不會自動勾選）。也可以貼上公鑰，也就是 GUI 所用私鑰旁邊那個 `.pub` 檔的內容。支援 Ed25519、ECDSA P-384 或 P-521。 |

| 資料夾存取權 | 沒有人 | 哪些主機帳號不用 root 就能開啟伺服器資料夾，見[下方說明](#在主機上開啟伺服器資料夾)。 |

清單由 [gum](https://github.com/charmbracelet/gum) 顯示，系統套件庫有的話會用 apt 自動安裝。沒有 gum，或以 `sudo ALIGN_SETUP_PLAIN=1 ./setup.sh` 執行時，同樣的步驟改用純文字提示。要移除金鑰，執行 `sudo ./setup.sh settings` 並取消勾選。

腳本完成的事：

- 寫入 `/etc/align/align.env`。
- 寫入 `/etc/align/admin_keys`。這個檔案由 root 擁有，以唯讀方式掛進容器。
- 把資料資料夾交給 uid 10001。
- 建置映像檔並啟動容器。

最後會印出 SSH 主機金鑰指紋。第一次連線時，請和 GUI 顯示的指紋比對。

不支援金鑰前面的選項（例如 `from=`、`command=`）。setup.sh 會在清單標示這類金鑰，寫入時去掉選項並顯示警告：每把管理員金鑰都有完整控制權。

已經安裝過的主機執行 `sudo ./setup.sh` 時，會先問要「只升級」（保留所有設定，重新建置後重啟）、「更改設定」，還是更改資料夾存取權。用 `sudo ./setup.sh upgrade`、`settings` 或 `access` 可以略過這個問題。`git pull` 之後選擇升級即可。

重啟或升級 agent 時，它管理的伺服器都會停止。只有開啟自動啟動的會自己再啟動，其他的要從 GUI 手動啟動。

伺服器在啟動或停止時卡住，可以在 GUI 按「強制停止」。行程會立即結束，不會儲存世界。

一般停止會等 `ALIGN_STOP_TIMEOUT_SECS` 秒（預設 90），超過才強制結束。還在開機的伺服器最多會等兩次：先等開機完成，再等存檔。如果設定超過 110 秒，請把 `docker-compose.yml` 的 `stop_grace_period` 也調高到該值的兩倍以上，否則 Docker 可能在存檔完成前就結束伺服器。

原始碼資料夾裡沒有任何設定：可以刪掉、重新 clone，再執行 `sudo ./setup.sh upgrade`。舊版放在 `deploy/.env` 的設定會自動搬到 `/etc/align/align.env`；如果那個檔案已經不在，則從既有的容器讀回。自己執行 Docker Compose 時，請加上 `--env-file /etc/align/align.env`。

## 匯入既有伺服器

先停止伺服器。只要還有行程在使用這個資料夾，腳本就會拒絕匯入，在其他容器裡執行的也算。然後執行：

```sh
sudo ./align-import.sh /home/mc/lobby lobby
```

- **搬移方式**：資料夾會被**搬移**（rename）到 `<data>/instances/lobby/`。不管是 1 MB 還是 300 GB，rename 花的時間都一樣，不會複製任何東西。
- **跨檔案系統時**：rename 只能在同一個檔案系統內進行。資料夾如果在另一顆硬碟、另一個分割區、btrfs subvolume 或 ZFS dataset 上，腳本會停下來，不做任何改動。這時有兩個選擇：
  - 用 `sudo ./setup.sh` 把資料資料夾改到那顆硬碟。只適合 Align 還沒有任何伺服器時。
  - 加上 `--allow-copy` 重新執行。腳本會先顯示大小和剩餘空間並詢問，確認後才複製。要等副本比對過（檔名、大小、時間）、寫入硬碟並登記完成，而且原本的資料夾在這段期間沒有變動，才會刪除原本的資料夾。在那之前任何一步失敗，都會移除副本，保留原本的資料夾。
- **選項**：
  - 搬移之前會先從資料夾找出伺服器 jar（Paper、Folia 或 Velocity）。有好幾個時會用選單詢問，啟動腳本裡寫的那個排在最前面；取消的話，資料夾會留在原位。
  - `--jar paper.jar` 直接指定 jar，不詢問。不是在終端機執行時，有多個 jar 就必須指定。
  - `--memory 4G` 設定記憶體上限，預設 2G。
  - `--java 21` 指定 Java 版本。預設依 jar 的 Minecraft 版本自動選擇；沒有安裝的話，會從 Adoptium 下載。
- **符號連結**：絕對路徑的連結，或指向資料夾外的連結（例如放在另一顆硬碟的世界），在容器內無法使用。腳本會先列出並詢問，確認後才搬移。
- **擁有者**：會改成 uid 10001。資料夾內的檔案內容不會被修改。

## 在主機上開啟伺服器資料夾

除了 root，其他帳號都打不開資料資料夾，因為設定檔和備份常含有密碼。用 GUI 編輯檔案不需要這項權限。要讓某個帳號進去（例如使用 SFTP），執行：

```sh
sudo ./setup.sh access
```

勾選帳號，再為每個帳號選「唯讀」或「讀寫」。這個步驟不會重啟任何東西。取消勾選就會收回權限。

- **範圍**：`<data>/instances/` 與 `<data>/backups/`，之後建立或匯入的伺服器也包含在內。SSH 主機金鑰、稽核紀錄與實例設定仍然不開放。
- **讀寫的風險**：能寫入的帳號可以換掉 jar，等於能以伺服器的帳號執行任何程式。這些修改不會自動備份，也不會出現在稽核紀錄。
- **例外的檔案**：伺服器只給自己用的檔案（權限 600）仍然讀不到；用 `cp` 放進去的檔案，伺服器可能無法修改。再執行一次上面的指令，兩者都會修好。
- **檔案系統**：硬碟必須支援 POSIX ACL。ext4、XFS、btrfs 都支援；ZFS 要設定 `acltype=posixacl`。

## 網路

- **伺服器埠**：伺服器直接綁定主機的埠，原本的防火牆規則照常生效。
- **proxy 後面的後端**：通常設 `online-mode=false`。請綁到私有位址（`server-ip`），或用防火牆限制只有 proxy 能連進來。
- **GUI 埠（3320）**：只開放給管理員使用的網路。
- **RCON**：不需要，主控台走伺服器的標準輸入。如果你還是要開，請用防火牆擋住它的埠。

## Velocity

Align 不會替你串接代理和後端，請自己在設定檔中設定（都可以在 GUI 的「設定檔」分頁編輯）：

1. 建立或匯入代理，先啟動一次，讓它產生 `forwarding.secret`。
2. 代理的 `velocity.toml`：設定 `player-info-forwarding-mode = "modern"`，並在 `[servers]` 以 `名稱 = "位址:埠"` 列出後端。範例項目請刪除，`[forced-hosts]` 裡的也要刪。
3. 每台 Paper 或 Folia 後端：
   - `server.properties` 設定 `online-mode=false`。
   - `config/paper-global.yml` 的 `proxies.velocity` 設定 `enabled: true`、`online-mode: true`（與代理的 `online-mode` 一致），`secret` 填入 `forwarding.secret` 的內容。
4. 重新啟動後端和代理。

這樣設定的後端會拒絕直接連進來的玩家，但仍請用防火牆擋住它的埠。這個 secret 等同密碼：拿到的人可以用任何名字進入後端。

## 脫離 Align

每個實例都是普通的伺服器資料夾 `<data>/instances/<name>/`：

- 匯入的伺服器：jar 在資料夾裡。
- Align 建立的伺服器：jar 在 `<data>/jars/`。

想不透過 Align 執行某台伺服器：

1. 停止容器。
2. 把資料夾搬出來，用 `chown` 改回你的使用者。
3. 照以前的方式啟動：`java -Xmx2G -jar <jar> --nogui`。

## 檔案位置

主機上（`<data>` 是資料資料夾，預設為 `/srv/align`）：

| 路徑 | 內容 |
|---|---|
| `/etc/align/align.env` | setup.sh 寫入的設定：資料資料夾、GUI 位址、EULA、各項上限（只有 root 能讀） |
| `/etc/align/admin_keys` | GUI 管理員金鑰（root 擁有，容器內唯讀） |
| `/etc/align/folder_access` | 可以開啟伺服器資料夾的主機帳號（只有 root 能讀） |
| `<data>/instances/<name>/` | 伺服器資料夾 |
| `<data>/meta/<name>.json` | 每個實例的設定（jar、記憶體、Java、自動啟動） |
| `<data>/jars/` | 從 PaperMC 下載或上傳的核心 jar |
| `<data>/java/` | 從 Adoptium 下載的 Java |
| `<data>/backups/` | 編輯檔案、變更插件、刪除插件資料夾內容前的備份，以及插件快照。其中的設定檔可能含有密碼。**重置世界不會備份**；刪除實例時，它的備份也會一併刪除。舊備份不會自動清除，請偶爾檢查占用的空間。 |
| `<data>/uploads/`、`<data>/downloads/` | GUI 與 agent 之間傳輸中的暫存檔案 |
| `<data>/ssh/host_ed25519` | agent 的 SSH 主機金鑰 |
| `<data>/audit/audit.jsonl` | 每位管理員做了哪些變更 |

插件自己的設定放在 `<data>/instances/<name>/plugins/<插件名>/`。大部分插件要等伺服器第一次載入它時，才會建立這個資料夾。

執行 GUI 的電腦上，位於家目錄的 `.config/align-gui/`：

| 檔案 | 內容 |
|---|---|
| `config.json` | 來源、已信任的主機金鑰與偏好設定。只記錄私鑰的路徑，不含私鑰本身。 |
| `plugin-sources.json` | 已安裝的插件各來自哪個網站。換電腦時請一併複製，否則要重新辨識才能檢查更新。 |
| `cache/images/` | 插件圖片，可以刪除 |
