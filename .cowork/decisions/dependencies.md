# 相依套件

2026-12-24

- 使用者要求更新到最新。先做相容更新，再另外升大版本：agent 的 `russh`、`reqwest`、`pgp`、`zip`、`sha2`、`rand`、`toml_edit`，GUI 的 `russh`。
- `russh` 0.67 把演算法拆成 feature。只開啟實際提供的：ML-KEM、AES-GCM、ECDSA 金鑰，GUI 另加有密語的私鑰。RSA、SHA-1 與傳統 DH 沒有編入，加密限制與更新前相同。
- `reqwest` 0.13 預設改用系統的根憑證。agent 改為明確指定 Mozilla 根憑證（`webpki-root-certs`），行為與更新前相同，不受容器內憑證影響。
- `rustls` 不再建議用 `ring` 作為加密後端（不支援後量子金鑰交換），agent 對外的 HTTPS 改用 `aws-lc-rs`。SSH 仍使用 `ring`。
- `cargo audit`：更新後 agent 與 GUI 都沒有安全公告，只剩「已停止維護」的提示。`chrono` 與 `serde_yaml_ng` 帶入的 `unsafe-libyaml` 是直接使用的，日後可考慮更換；GUI 其餘的來自介面套件。

## 驗證
- 自動測試：agent 在 Windows 75 項、Linux 79 項，GUI 75 項，全部通過；clippy 無警告。
- 以新映像檔執行：產生主機金鑰、下載並檢查 Java 21（SHA-256 與 GPG）、下載 Paper 1.21.4、開機、上傳並更新 Chunky，雜湊都相符。
- 新舊版本互連：新 GUI 連新舊 agent、舊 GUI 連新 agent、OpenSSH 連新 agent 都正常。只提供傳統金鑰交換的用戶端會被拒絕。
- 新 GUI 的插件搜尋與圖片正常。
- 未測：新映像檔在 Linux 主機上執行、P-384 與 P-521 金鑰的實際登入。
