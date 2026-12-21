# 部署的信任邊界

2026-12-22

- 管理員金鑰檔在主機的 `/etc/align/admin_keys`（root:root 644），以唯讀方式掛到容器的 `/config`。agent 與插件同為 uid 10001，可以讀取但無法新增金鑰，因此插件拿不到管理權。
- SSH 主機金鑰在 `/data/ssh/host_ed25519`，插件讀得到。外洩的影響：對方可在網路路徑上冒充 agent，做中間人攻擊；但無法登入 agent。單一組織只裝信任插件的前提下可接受。
- 伺服器與 agent 同一使用者，插件可干擾 agent 的資料（meta、jars）。這是父行程架構的已知代價；若要隔離，需改用 systemd 加獨立使用者。
- 需要 root 的步驟（安裝 Docker、setup.sh、align-import.sh）一律寫成指令，由使用者自己在主機上執行。Agent 不代輸 sudo 密碼。
- SSH 預設監聽 `0.0.0.0:3320`（host 網路），setup.sh 會建議改成區網或 VPN 位址。
