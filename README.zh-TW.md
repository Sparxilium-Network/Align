<div align="center">

<img src="gui/assets/icons/align-256.png" alt="Align" width="128" height="128">

# Align

**用一個桌面程式管理你自己的 Minecraft 伺服器**

[English](README.md) | 繁體中文

</div>

> 最後修改：2026-12-24 ｜ 基於 commit：`f4ad0d6`

Align 管理你自己主機上的 Paper、Folia 和 Velocity 伺服器。每台主機在 Docker 中跑一個小型 agent，由它啟動伺服器；Align 桌面程式透過 SSH 連到每個 agent。

- 開機、關機、重啟，即時查看主控台和日誌；卡住時可以強制停止
- 更換伺服器的版本或 jar，設定記憶體、Java 版本與 JVM 參數
- 編輯設定檔和 `server.properties`、管理插件，自動備份
- 從 Modrinth 與 Hangar 搜尋插件、加入購物車後連同依賴一次安裝；也能更新、啟用或停用插件，並可匯出成 ZIP 或下載腳本
- 為全部或選定的插件連同設定檔建立快照，需要時還原
- 標示執行中的伺服器還沒套用的變更：清單、分頁與每一列都會醒目顯示
- 重置整個世界或個別維度（永久刪除，不會備份）。只重置個別維度時，會保留種子和玩家資料
- 需要時自動從 PaperMC 下載 Paper、Folia、Velocity，從 Adoptium 下載 Java
- 不必複製就能把既有的伺服器資料夾搬進來
- 不替你管理埠或設定：每台伺服器保留自己的設定

> **狀態：原型。** 尚未經過正式環境測試。

## 安裝

在每台主機上（Linux 加 Docker）：

```sh
git clone https://github.com/Sparxilium-Network/Align.git align
cd align/deploy
sudo ./setup.sh
sudo ./align-import.sh /既有/伺服器/路徑 lobby   # 選用，每台伺服器執行一次
```

接著在桌面程式的「設定 > 來源」加入這台主機。

詳細說明：[docs/zh-tw/DEPLOY.md](docs/zh-tw/DEPLOY.md)。開發者請看：[docs/zh-tw/PROJECT-DEV.md](docs/zh-tw/PROJECT-DEV.md)。

## 授權

AGPL-3.0，見 [LICENSE](LICENSE)。
