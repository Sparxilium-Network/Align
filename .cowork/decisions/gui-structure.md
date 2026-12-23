# GUI 程式結構

日期：2026-12-22

- `main.rs` 原本約 1,700 行，視窗接線、狀態、指令、事件與畫面更新都在同一個檔案。改為依職責拆開，再依分頁分檔。
- 流程：`ui/callbacks.rs` 把按鈕動作變成 `Cmd` → `worker/` 執行並更新 `State` → `ui/push.rs` 把 `State` 複製到視窗。
- `State` 依分頁分成 `console`、`plugins`、`market`、`files`、`props`、`core`、`create`、`prompts`，新功能應放進自己的部分與自己的 `worker/` 檔案。
- `push.rs` 各部分的套用順序有意義：`create`、`selection` 會改目前選取的實例，要在後面各分頁之前；狀態列在檔案樹之後。
- 這次只搬移程式，不改行為。已知的問題另外處理，不混在這次改動裡。
- 沒有拆的部分：agent 的 `AlignRpc` 只是薄薄一層工具入口，拆開沒有好處。
- 新增 GUI 原始檔時，要加進 `text/i18n.rs` 測試的 `SOURCES`，否則翻譯 key 會被誤判為沒有使用。

驗證（拆分當時）：GUI 測試 35 項通過，clippy 無警告（含 `capture` feature）。新舊版本連到同一台測試主機截圖 13 張，靜態畫面逐位元相同，其餘差異只有即時的 CPU 數字與指令插入日誌的先後。

## 2026-12-23：依功能分資料夾
- 使用者希望像 Java package 一樣整理。Rust 的對應做法是模組資料夾：agent 新增 `remote/`、`jars/`、`text/`，GUI 新增 `ui/`、`text/`。
- 只有一個檔案、或到處都用到的模組（`config`、`fsguard`、`util`、`ssh`、`state` 等）留在最外層，不為了分類而多包一層。
- 只搬檔案與改引用路徑，行為不變。agent 68 項、GUI 75 項測試通過，clippy 無警告。

## 2026-12-23：拆分 app.slint
- 原本 1,455 行，拆後 532 行。各分頁、對話框、實例清單與標題各自成檔，共用元件放 `ui/controls/`。
- `AppWindow` 保留所有給 Rust 用的屬性與 callback，名稱不變，所以 Rust 端不必修改。剩下的行數多半是這些宣告與接線。
- 沒有改用 Slint 的 global 傳資料：接線雖然多幾行，但每個元件需要什麼在宣告處就看得到。
- 新的分頁或對話框自成一檔，由 `app.slint` 接線；有翻譯 key 的 `.slint` 也要加進 `text/i18n.rs` 的 `SOURCES`。
- 驗證：新舊兩版連到同一個 agent，15 張靜態畫面與 26 張點擊、輸入後的畫面逐位元相同（深色極簡風格）。另以新版實際執行啟動、送指令、儲存設定檔與 server.properties、停止、重置世界、刪除實例。建立實例與檔案下載、插件上傳沒有實際執行到底。
