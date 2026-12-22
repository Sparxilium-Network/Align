# 尚未生效標示的驗證

日期：2026-12-23

環境：Windows 上的 agent 與 GUI，真的 Paper 1.21.11 build 133（Java 25），插件 EssentialsX、EssentialsX Chat、Chunky。

- 自動測試：agent 66 項、GUI 69 項通過，clippy 無警告。
- 剛開機時沒有任何標示；三個插件都實際載入。
- 啟用插件、修改 `motd` 與 `max-players`、編輯兩個設定檔後，都正確列出；`level-seed` 沒有列入。
- 重新啟動後標示全部消失。
- `/whitelist` 後再改其他設定，原本會誤報 `white-list`，修正後不再出現。
- 截圖檢查極簡深色、柔和淺色，以及 900 px 寬的英文畫面。

未測：Linux 主機、Folia 與 Velocity、`plugins/update/`。更新、停用與移除已載入的插件只有單元測試，因為 Windows 會鎖住使用中的 jar，無法實測。

已知：柔和風格在視窗寬度約 1090 px 以下時，標題列按鈕把內容撐出畫面，橫幅的重新啟動按鈕也會看不到。這是原本就有的版面問題。
