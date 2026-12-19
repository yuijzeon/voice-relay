# voice-relay

[English](README.md) | **正體中文**

在 iPhone 上用 Hermes Live Chat 搭配 Codex Live，不需要修改 Hermes iOS app。

**請求流程：** Hermes iOS Live Chat → voice-relay → CLIProxyAPI (CPA) → Codex Live，由 CLIProxyAPI 以 Codex OAuth 進行驗證。

CLIProxyAPI 負責 Codex OAuth。中繼站不處理 OAuth 登入或 refresh token，只轉發 Opus 音訊（不轉碼），並在 WebRTC data channel 上翻譯 JSON 控制事件（session 啟動、靜音、字幕與工具委派通知）。

每個實作各自住在自己的分支；每個分支都是本文件加上恰好一個實作。它們都說同一套 HTTP 訊號協定與同一種祕密檔布局，因此可以針對同一個客戶端與後端互換。

預設分支：[`rust-webrtc`](https://github.com/yuijzeon/voice-relay/tree/rust-webrtc) —— 目前部署於 e2 的實作。

| 分支 | 技術棧 | 狀態 |
|------|--------|------|
| [`go-pion`](https://github.com/yuijzeon/voice-relay/tree/go-pion) | [pion WebRTC](https://github.com/pion/webrtc) (Go) | 曾部署；替代實作 |
| [`rust-str0m`](https://github.com/yuijzeon/voice-relay/tree/rust-str0m) | [str0m](https://github.com/algesten/str0m) (Rust) | 供 iPhone Live Chat 測試部署 |
| [`net-gstreamer`](https://github.com/yuijzeon/voice-relay/tree/net-gstreamer) | .NET Native AOT + GStreamer | Native AOT 候選人選 |
| [`rust-webrtc`](https://github.com/yuijzeon/voice-relay/tree/rust-webrtc) | [webrtc-rs](https://github.com/webrtc-rs/webrtc) (Rust) | 目前版本；部署於 e2 |

各實作的建置與驗證步驟見其目錄下的 README；每個實作都有兩種語言版本：英文 `README.md` 與正體中文 `README.zh-TW.md`。

## 憑證檔案

生產環境中，沒有任何二進位程式以命令列引數接收憑證。
它們在執行時從 `VOICE_SECRET_DIR` 指向的目錄，以純檔案讀取 `bridge_key` 與 `cpa_key`，
因此憑證可以唯讀掛載，永遠不會出現在 `argv` 或 repository 裡。