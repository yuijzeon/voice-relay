# Rust/Tokio WebRTC 語音中繼

[English](README.md) | **正體中文**

`voice-relay-webrtc` 是獨立執行檔，不需要舊的 `rust/`（str0m）、Go 或 .NET。Axum 接收 signaling；reqwest 向 CPA 換取 SDP；兩個 webrtc-rs peer 各自終止 WebRTC。Opus RTP 不解碼、不重新編碼：保留 payload、sequence number 和 timestamp，移除來源 RTP extensions/CSRC，由目的 leg 套用自己的 SSRC 與 payload type。電話 leg 使用 offer 的 Opus PT（已驗證 96 與 111），CPA leg 使用 PT 111。ICE、DTLS、SRTP、SCTP 都由 webrtc-rs 處理。

`main.rs` 以建構式組裝 `Config`、`CpaClient`、`WebRtcRelay` 與 HTTP router。`VoiceSession` 管理通話內的事件轉換、雙向有界 FIFO 和結束期限；不持有 HTTP 或 WebRTC peer。每方向各一個控制訊息 writer，目的 data channel 一開啟便開始排空佇列。每方向最多暫存 128 筆，滿時淘汰最舊訊息；中繼只處理不超過 16 KiB 的 JSON 控制訊息。

## 建置與執行

需要 Linux／WSL、C 編譯器，以及 `rust-toolchain.toml` 指定的 Rust 1.100.1。從 repo 根目錄：

```sh
cd rust-webrtc
cargo build --release --locked
VOICE_SECRET_DIR=/path/to/private-secrets ./target/release/voice-relay-webrtc
```

- `VOICE_SECRET_DIR`：讀取 `bridge_key` 與 `cpa_key`。非空的 `VOICE_BRIDGE_KEY`／`VOICE_CPA_KEY` 可分別覆蓋檔案。Bridge key 至少 32 bytes，兩個 key 不可相同。不要將正式 key 放入命令列或版控。
- `VOICE_HOST`、`VOICE_PORT`：預設 `127.0.0.1:8347`。HTTP listener 不提供 TLS；請置於既有的私有 HTTPS ingress 後面。
- `CPA_ORIGIN`：預設 `http://127.0.0.1:8317`；上游請求固定使用 `/v1/realtime/calls`、獨立 CPA Bearer 憑證與 22 秒逾時，不使用環境 proxy 或跟隨重新導向。
- `VOICE_CLIENT_ICE_IP`：選填，限制電話 leg 只收集該本機 IP 的 ICE host candidate；若該位址不可用，建立通話失敗，不回傳其他介面位址。CPA leg 不受此設定影響。未設定 STUN／TURN；兩 leg 都需要可達的 UDP host candidate。
- `VOICE_MODE=live`（預設）建立兩個 peer；`VOICE_MODE=frameless_bidi` 只進行 HTTP 換信令，不啟動媒體中繼。舊參數 `VOICE_CAPTION_DELAY` 不生效。
- Live 模式最多四通並行；設定失敗、取消、終止事件／逾時會關閉兩個 peer 再釋放名額。通話最長兩小時；兩 leg 未連線或斷線超過 30 秒會清理。SIGINT／SIGTERM 停止接收新通話並清理現存 peer。

`GET /healthz` 只測服務程序，不檢查 CPA。`POST /v1/live/sessions` 使用 bridge Bearer 憑證，接收 `transport: {type: "webrtc", sdp: "…"}` 與選填的 `session`；成功回傳 `protocol`、`session.id` 與 answer SDP。不在應用程式 log 中輸出金鑰、SDP 或事件內容；請勿在正式環境開啟底層 WebRTC 的 debug/trace log。

## 驗證

```sh
cd rust-webrtc
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --release --locked

# 需 Python 3.13。以下用 uv 建立僅供測試的隔離環境。
uv venv --python 3.13 .venv
uv pip sync --python .venv/bin/python tests/requirements.txt
exe="${CARGO_TARGET_DIR:-target}/release/voice-relay-webrtc"
.venv/bin/python ../dotnet/tests/startup_config.py "$exe"
.venv/bin/python ../dotnet/tests/native_loopback.py "$exe" --phone-pt 96 --empty-controls
.venv/bin/python ../dotnet/tests/native_loopback.py "$exe" --phone-pt 111 --legacy-caption-delay 60000 --empty-controls
```

`dotnet/tests/` 下的探測腳本位於 `net-gstreamer` 分支；執行上述指令前請先檢出該分支（或複製該目錄）。

可加 `PROBE_RELAY_ICE_IP=<本機可達的介面位址>` 驗證電話 answer 只公布指定 candidate。Loopback 使用共用的 .NET 測試腳本與兩個獨立的 aiortc peer，驗證鑑權、CPA offer/answer、首則字幕不需後續事件即送達、FIFO、delegation、mute/unmute、雙向各 30 個 48 kHz Opus 解碼音訊 frame。這不涵蓋 e2、真實 CPA 或裝置／跨網路通話。

本機測試另外驗證空文字／二進位 data-channel 訊息不會斷線，且兩方向仍可傳送下一則正常事件。舊版 webrtc-rs 0.14.0 會把空訊息誤判為 EOF；0.21.4 可區分兩者。Python lock 僅用於本機測試。

真實 CPA 回歸測試：從可達 e2 Tailnet 媒體端點且已嚴格設定 SSH 主機金鑰的 aiortc 客戶端執行 `python tests/e2_call_survival.py --host <SSH 目的地> <候選 loopback port> <對照 loopback port>`。測試使用 e2 上既有管理憑證，不回傳憑證或輸出 SDP，並要求每組在開啟控制通道後超過 30 秒持續有雙向音訊 RTP，預設在 43 秒驗收。這是合成音訊的真實上游驗證，不等同手機驗收。

瀏覽器互通與延遲回歸：`tests/native_browser_e2.py` 以 Chromium 合成語音經真實 e2 CPA 上游量測 RTP 抵達與停滯；`tests/native_browser_lag.py` 比對 ICE Lite 與完整 ICE 的 RTP 轉送延遲。兩個 leg 都使用完整 ICE：webrtc-rs 0.21.4 對上游預設 ICE Lite 時，控制通道雖保持開啟，上游 RTP 仍會週期性停頓約 5 秒，因此本中繼不使用 ICE Lite。
