# 素材

> 最後修改：2026-12-22 ｜ 基於 commit：`ee80bbf`

[English](README.md) ｜ 繁體中文

| 檔案 | 用途 |
| --- | --- |
| `icons/align.svg` | 圖示的向量原稿：字母 A，橫槓是對齊線 |
| `icons/align.ico` | 由 `align.svg` 產生（16 與 24 px 的橫槓較粗、不留邊），含 16、24、32、48、64、128、256 px（PNG 壓縮），由 `build.rs` 以 winresource 編進 `align-gui.exe` |
| `icons/align-256.png` | 256 px 版本，GUI 內嵌為視窗、標題列與關於頁的圖示（`ui/*.slint`），也顯示在 README 上方 |
| `fonts/NotoSansTC-VariableFont_wght.ttf` | 使用者提供的 `Noto_Sans_TC.zip` 中的可變字重字型，原樣取出；Slint 編譯時內嵌為 GUI 的預設字型 |
| `fonts/OFL.txt` | Noto Sans TC 的授權（SIL Open Font License 1.1） |

