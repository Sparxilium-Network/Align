# GUI 程式結構

日期：2026-12-22

- `main.rs` 原本約 1,700 行，視窗接線、狀態、指令、事件與畫面更新都在同一個檔案。改為依職責拆開，再依分頁分檔。
- 流程：`ui/callbacks.rs` 把按鈕動作變成 `Cmd` → `worker/` 執行並更新 `State` → `ui/push.rs` 把 `State` 複製到視窗。
- `State` 依分頁分成 `console`、`plugins`、`market`、`files`、`props`、`core`、`create`、`prompts`，新功能應放進自己的部分與自己的 `worker/` 檔案。
- `push.rs` 各部分的套用順序有意義：`create`、`selection` 會改目前選取的實例，要在後面各分頁之前；狀態列在檔案樹之後。
- 這次只搬移程式，不改行為。已知的問題另外處理，不混在這次改動裡。
- 沒有拆的部分：agent 的 `AlignRpc` 只是薄薄一層工具入口，拆開沒有好處；`app.slint` 的 `AppWindow` 較長但不影響修改，之後再整理。
- 新增 GUI 原始檔時，要加進 `text/i18n.rs` 測試的 `SOURCES`，否則翻譯 key 會被誤判為沒有使用。

驗證（拆分當時）：GUI 測試 35 項通過，clippy 無警告（含 `capture` feature）。新舊版本連到同一台測試主機截圖 13 張，靜態畫面逐位元相同，其餘差異只有即時的 CPU 數字與指令插入日誌的先後。

## 2026-12-23：依功能分資料夾
- 使用者希望像 Java package 一樣整理。Rust 的對應做法是模組資料夾：agent 新增 `remote/`、`jars/`、`text/`，GUI 新增 `ui/`、`text/`。
- 只有一個檔案、或到處都用到的模組（`config`、`fsguard`、`util`、`ssh`、`state` 等）留在最外層，不為了分類而多包一層。
- 只搬檔案與改引用路徑，行為不變。agent 68 項、GUI 75 項測試通過，clippy 無警告。
