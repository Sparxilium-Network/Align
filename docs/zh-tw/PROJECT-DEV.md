# Align 開發指南

> 最後修改：2026-12-24 ｜ 基於 commit：`f4ad0d6`

[English](../PROJECT-DEV.md)

開發者的入口文件。部署方式請見 [DEPLOY.md](DEPLOY.md)。

## 目錄結構

| 資料夾 | 內容 |
|---|---|
| `agent/` | `align-agent`，Rust。在每台主機的 Docker 中執行，是該主機所有 Minecraft 伺服器的父行程。 |
| `gui/` | `align-gui`，Rust + Slint 桌面程式，可同時連線多個 agent。 |
| `deploy/` | `docker-compose.yml`、`setup.sh`、`align-import.sh`、`folder-access.sh`（兩個腳本共用）、`.env.example` |
| `docs/` | 公開文件（英文為主，`docs/zh-tw/` 是繁體中文版） |

agent 和 GUI 是兩個獨立的 crate，沒有共用 workspace。兩者最初分別複製自 ABMPT-MCP 和 ABMPT-GUI。

## 運作方式

```
GUI ──SSH（align-rpc / align-upload / align-download）──> agent（Docker，主機網路）
                                                          ├─ java -jar …（伺服器 A）
                                                          └─ java -jar …（伺服器 B）
```

- **每台主機一個 agent，伺服器都是它的子行程。**
  - 伺服器輸出 `Done (` 時，agent 判定開機完成。
  - 關機時往 stdin 送 `stop`，超過時間就強制結束。
  - 主控台指令一律寫進 stdin。
  - 重啟 agent 會先停止它的伺服器。
- **一次只有一台開機。**
  - 其他啟動會排隊等待。
  - 操作進行時會鎖住該實例，但 `instance_stop` 仍可取消開機，排隊中的也可以。
  - Paper 會丟棄世界載入前收到的 `stop`，所以開機完成時 agent 會再送一次。
  - `force=true` 會立即結束行程，不存檔。
- **只走 SSH。**
  - 只接受公鑰登入（Ed25519、ECDSA P-384/P-521）。
  - 金鑰交換只允許 `mlkem768x25519-sha256`。
  - 拒絕 shell、exec、pty 和轉發。
  - 已登入的連線最多 8 條。尚未登入的另外限制：20 秒內要登入，每個位址最多 4 條、全部最多 32 條，超過時關閉最舊的。
  - 工具以 MCP JSON-RPC（rmcp）透過 `align-rpc` 傳送；jar 透過 `align-upload` 上傳，備好的檔案透過 `align-download` 下載。
- **管理員金鑰唯讀。**
  - `ALIGN_ADMIN_KEYS` 指向主機上由 root 擁有、以唯讀方式掛進容器的資料夾。agent 和所有插件都以 uid 10001 執行，無法新增金鑰。
  - agent 自己的 SSH 主機金鑰在 `/data/ssh`。插件讀到它的話，能在同一網路路徑上冒充 agent 欺騙 GUI，但無法登入 agent。
- **不插手伺服器設定。**
  - 只在新建實例時寫入 `eula.txt`、MOTD 和選填的埠，之後不再更動。
  - 不分配埠、不管理 `server.properties` 欄位、不用 RCON。
  - `properties_set` 只檢查值是否合法，不擁有任何欄位。
  - GUI 顯示的埠，是從伺服器自己的設定讀出來的；線上人數則用 Server List Ping 向該埠查詢。
- **更改實例。**
  - `instance_jars` 列出已儲存的核心 jar 與實例資料夾裡的 jar；`instance_update` 可換成其中任何一個，也能更改記憶體、Java、JVM 參數與自動啟動。除了自動啟動，都要先停止伺服器。
  - agent 不檢查 jar 與世界、插件、設定檔是否相容，由 GUI 顯示警告（`worker/settings.rs`）。
  - JVM 參數接在 Align 自己的參數後面。不接受 `-Xmx`，也不接受會讓 Java 執行其他程式的參數。
- **插件經由 GUI 安裝。**
  - 連到 Modrinth 與 Hangar 的是 GUI，不是 agent，而且只走 HTTPS。
  - GUI 把 jar 下載到暫存資料夾，檢查大小、網站公布的所有雜湊和壓縮檔內容，再像手動選的 jar 一樣上傳。全部檔案都下載並上傳完成後，才開始部署第一個。
  - jar 的來源以檔案的 SHA-512 記錄在 GUI 這台電腦上，檔名是設定檔旁的 `plugin-sources.json`。辨識插件時只把雜湊送到 Modrinth。
- **測試版。** 更新預設只提供正式版；使用者可在插件的詳細資料裡，允許某個專案使用 Beta 與 Alpha 版。這個選擇適用於該專案的所有實例，存在設定檔旁的 `plugin-tests.json`。檢查更新時會列出只有測試版的插件。依賴只要有正式版就一律用正式版。
- **其他 Minecraft 版本。** 預設只列出給伺服器版本用的檔案；在搜尋時勾選「含其他版本」才會列出其他的。這類檔案在搜尋、購物車與檢視畫面都會標示警告，安裝前要確認。可選依賴沒有相符的檔案時仍可勾選，警告相同；必要依賴不會自動採用不符的檔案。其他平台的檔案一律不列出。
- **插件購物車。**
  - 為一個實例選的版本會一起規劃、一次安裝。每個實例各有一個購物車，只存在記憶體，關閉 GUI 就清空。
  - 購物車是獨立的對話框，列出每個插件的說明、頁面、必要依賴與可選依賴；可選依賴有勾選才會安裝。
  - 選的插件共用依賴；依賴若也在購物車裡，以選的版本為準，不取最新版。
  - 無法規劃的插件會略過，並在檢視畫面列出。必要依賴沒有適合這台伺服器的版本時也會列出，並要求確認。裝好的會移出購物車，其餘留著。
  - 購物車裡已有另一個網站的同名插件時會先詢問：改用新的，或仍要兩個都加入。之後若發現兩個 jar 其實是同一個插件，會在做任何變更前停止安裝。
- **手動上傳 jar。**
  - 一次可以選多個。全部上傳後，先依 jar 內的插件名稱和已安裝的插件比對，這時還不會有任何變更。
  - 其中有檔案不是插件，或有兩個 jar 是同一個插件，就停止上傳。
  - 會取代已安裝的 jar 時，GUI 列出要刪除和換上的檔名，等使用者決定。被取代的 jar 由 agent 留作備份。
- **插件快照。** 每份快照是 `backups/<實例>/snapshots/` 裡的一個 ZIP，含全部或選定插件的 jar 與文字設定檔，不含資料庫等二進位檔。還原時伺服器必須已停止：先全部解開並檢查，再為目前的狀態建立快照，最後才替換。只換掉快照裡有的 jar 與設定檔，其他插件和檔案維持原樣。
- **以 rename 匯入。**
  - `align-import.sh` 以 root 在主機上執行，先確認伺服器沒在跑，再用 `rename(2)` 把資料夾搬到 `/srv/align/instances/<name>`。跨檔案系統時會以 EXDEV 失敗，不會偷偷改成複製。
  - 搬移前先決定伺服器 jar。容器這時看不到該資料夾，所以腳本把每個 jar 從標準輸入傳給 `align-agent server-jar` 判斷；有多個伺服器 jar 時詢問要用哪個。
  - 接著在容器內執行 `align-agent adopt <name>`，寫入 `meta/<name>.json`。
  - 執行中的 agent 每次列出實例時，都會讀到新的 meta 檔。

## Agent 模組（`agent/src`）

| 模組 | 職責 |
|---|---|
| `main.rs` | `serve`、`adopt`、`server-jar`、`fingerprint` 子指令；結束時停止所有伺服器 |
| `config.rs` | `ALIGN_*` 設定與資料資料夾結構 |
| `instance/mod.rs` | 實例登記、建立、匯入、修改、刪除、開關機、主控台 |
| `instance/process.rs` | 子行程、輸出擷取、開機完成與結束偵測 |
| `instance/{files,properties,plugins,world,download,stats}.rs` | 檔案工具、server.properties 型別檢查、插件部署與回復、啟用與停用（`.jar.disabled`）、世界重置、下載暫存、/proc 資源用量 |
| `instance/pending.rs` | 執行中的實例啟動後改了什麼、還在等重新啟動 |
| `instance/snapshots.rs` | 插件快照：每份一個 ZIP，含 jar 與文字設定檔；以及還原 |
| `remote/{ssh,mcp}.rs` | SSH 伺服器、管理員金鑰、三個 subsystem；工具定義（`AlignRpc`）與稽核包裝 |
| `remote/{upload,audit}.rs` | 上傳與下載暫存；稽核紀錄 |
| `jars/{fill,java,store}.rs` | 從 PaperMC 下載核心；從 Adoptium 下載 Java（檢查 SHA-256 與 GPG）；核心 jar 存放區 |
| `jars/jarinfo.rs` | 讀取插件或核心 jar 自帶的資訊 |
| `text/{props,logs}.rs` | 編輯 `server.properties`；解析日誌 |
| `text/{redact,mask}.rs` | 輸出過濾的預留機制；遮蔽設定檔中的機密值，沿用自 ABMPT，Align 中已停用（呼叫者都是管理員） |
| `fsguard.rs`、`slp.rs`、`util.rs` | 確保檔案路徑不超出實例資料夾；Server List Ping（線上人數）；共用函式，包含下載用的 HTTPS 用戶端 |

## GUI 模組（`gui`）

| 檔案 | 職責 |
|---|---|
| `src/main.rs`、`src/config.rs` | 啟動；設定檔 |
| `src/msg.rs`、`src/state.rs` | 視窗與背景工作之間的指令與事件；背景工作的狀態，每個分頁一份 |
| `src/worker/` | 背景工作的主迴圈與輪詢（`mod.rs`；各來源在背景讀取，互不等待）；各分頁或對話框的指令與結果處理，一個分頁一個檔案 |
| `src/market/` | Modrinth 與 Hangar 用戶端、含依賴的安裝計畫、下載檢查、圖片、匯出。會阻塞執行緒；移植自 Smart Plugin Assistant |
| `src/ui/{callbacks,push,cart}.rs` | 各分頁按鈕與欄位的動作；把狀態複製到視窗；購物車的各列 |
| `src/ui/{view,settings_ui,window}.rs` | 把 agent 資料轉成畫面資料；設定頁；無邊框視窗的移動、縮放與關閉 |
| `src/text/i18n.rs` | `locales/*.json` 的文字（兩種語言的 key 必須相同） |
| `src/text/{highlight,ansi}.rs` | 設定檔編輯器與主控台的上色 |
| `src/pending.rs` | 在清單、分頁與各列標示伺服器尚未套用的變更 |
| `src/ssh.rs` | SSH 用戶端：主機金鑰釘選、金鑰、三個 subsystem |
| `src/capture.rs` | 擷取執行中視窗的截圖（只在 `capture` feature 編入） |
| `ui/app.slint` | 主視窗：Rust 會用到的所有屬性與 callback，以及下列各部分的接線 |
| `ui/theme.slint`、`ui/types.slint` | 兩種風格的顏色、圓角與尺寸（各有深色與淺色）及其他全域資料；Rust 傳給視窗的資料列 |
| `ui/{instance_list,instance_header,settings}.slint` | 左側清單；目前實例的名稱、狀態與按鈕；設定頁 |
| `ui/tabs/` | 實例的各個分頁，一個分頁一個檔案 |
| `ui/dialogs/` | 對話框，一個一檔；`market.slint` 包含尋找插件、檢視安裝內容與匯出；`cart.slint` 是購物車；`instance_settings.slint` 是 jar、記憶體、Java 與 JVM 參數 |
| `ui/controls/` | 按鈕、輸入框、下拉選單、分頁（`widgets.slint`）、線條圖示、標題列、捲軸、日誌、設定檔編輯器、視窗縮放邊框 |
| `assets/` | 圖示與字型，見 [gui/assets/README.zh-TW.md](../../gui/assets/README.zh-TW.md) |

**風格。** `Theme.skin` 是 0（極簡線條）或 1（圓潤柔和），各有深色與淺色。

- 控制項與 `Palette` 從 `controls/widgets.slint` 匯入，不要用 `std-widgets.slint` 的版本；`ListView` 與 `ScrollView` 仍用標準元件。
- 顏色一律取自 `Theme`，不要寫死色碼。
- 新增畫面後，四種組合都要檢查。

## 版本號

`agent/src/version.txt` 記錄 agent 與 GUI 共用的版本號，共四個數字，例如 `0.1.0.0`。每個有更動程式碼的 commit 都要把最後一個數字加 1，只改文件的不用。`Cargo.toml` 裡的版本不作此用途，因為 Cargo 只允許三個數字。GUI 在「關於」頁顯示自己的版本，連線時顯示 agent 的版本；agent 沒有跟著重建時，兩者會不同。

## 相依套件

- **`russh`**：不使用預設 feature。只開啟 `preferred()` 會提供的演算法與 Align 接受的金鑰類型；agent 與 GUI 提供的演算法必須相同。
- **agent 的 HTTPS**：一律經由 `util::http_client()`，只信任內建在程式裡的 Mozilla 根憑證，不使用容器的憑證。
- 更新前後都要在兩個 crate 執行 `cargo audit`。`russh` 升大版本後，還要測試舊 GUI 連新 agent、新 GUI 連舊 agent。

## 建置與測試

Cargo 的建置輸出位置由 `.cargo/config.toml` 決定。這是本機設定，不納入 git；沒有這個檔時，輸出會放在各 crate 的 `target/`。

```sh
cd agent && cargo test && cargo clippy --all-targets
cd gui   && cargo test && cargo clippy --all-targets
```

agent 的 SSH 測試會在 127.0.0.1 上啟動真正的 SSH 伺服器，並以 GUI 的方式和它溝通。

檢查外觀時，用 `--features capture` 建置並設定 `ALIGN_GUI_CAPTURE=<資料夾>`，GUI 會把截圖存到該處後結束。

- `ALIGN_GUI_CAPTURE_INPUT`：依序執行點擊、輸入文字與截圖（見 `capture.rs` 的 `input_steps`）。
- `ALIGN_GUI_CAPTURE_MS`：每一步的間隔。
- `ALIGN_GUI_CONFIG`：改用另一份設定檔。

Docker 映像檔由 `deploy/setup.sh` 建置（`docker compose --env-file /etc/align/align.env up -d --build`）。
