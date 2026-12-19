# Rust WebRTC 語音中繼

[English](README.md) | **正體中文**

獨立的 Rust/str0m 原型。它不轉碼地轉發 Opus，並在 `oai-events` 上翻譯 JSON 事件。兩條 WebRTC 連線各自協商自己的 RTP payload type 編號。這個專案不曾部署，也沒有取代既有的 Go 中繼站。

## 在 ARM64 runner 上執行

```sh
export PATH="$HOME/.cargo/bin:$PATH"
export CC=/opt/data/toolchains/zigcc AR=/opt/data/toolchains/zigar
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER="$CC"
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_RUSTFLAGS='-C link-self-contained=no'
cargo test --locked --offline
cargo run --locked --offline -- loopback
```

專案在本機 Cargo 設定中 targeting `aarch64-unknown-linux-musl`。Zig wrapper 與快取的 dependencies 是 runner 的前置需求，不包含在此原始碼中。換到別的環境時，使用其原生 toolchain 並依需要覆蓋 target。

## 結論：本機 loopback 與真實 CPA 煙霧測試已驗證；iPhone 驗收待補

- 12 個 Cargo 測試全數通過，包括完整的 loopback CLI 迴歸。另外 13 次 loopback 執行每次也都通過全部 20 項檢查。
- 中繼站現在會記錄每一 leg 的 UDP 傳送失敗（down = 客戶端側、up = CPA 側），附節流 log 與 session 結束時的總結。健康的 loopback 在兩 leg 都記錄零失敗；有專門的 loopback 檢查與兩個單元測試斷言這點。
- loopback harness 原有一個既有的 flake：str0m 的 rtp_mode 在 handle_input 與 poll_output 之間最多只保留一個 pending RTP 封包，所以 harness 的 pump() 在灌入一串 datagram 後才排空輸出時會丟封包。client 到 CPA 的封包計數檢查在負載下間歇性失敗（20 個只到 16–19 個）。現在 pump 改成餵一個 datagram、排空輸出、再重複。修正後所有 loopback 執行都通過。
- 兩條真實的 localhost UDP 連線完成了 WebRTC 協商。合成的 RTP 在兩個方向同時傳送。每個方向 20 個封包全部在 payload、sequence number、timestamp 與 marker 層級原封不動抵達。兩條 loopback leg 協商到相同的 Opus payload type；不同 payload type 的組合未測。
- 靜音翻譯、chunked context、字幕與工具委派通知皆通過。HTTP 訊號對 mock CPA 測試過，包括請求格式、驗證失敗與上游錯誤處理。RTP fixture 是合成的，不量測解碼後的音質。
- 原本的 handshake loop 把未來的 deadline 視為已過期。現在會 yield 到 timeout 到期為止。RTP 寫入使用 SDP 已協定的 transmit stream，並以當前時間驅動 media queue。
- 在 x86_64 CPA 主機上，真實上游 probe 使用 port 8348 與設為主機可路由介面的 `VOICE_CPA_ICE_IP` 通過。與 loopback 上游的 A/B probe 停在 ICE Checking 且收不到音訊；改用可路由介面後得到 12.91 秒連線、646 個出站與 378 個入站 RTP 封包、276 個解碼音訊 frame、`session.started` 與 `input_audio.resumed`。
- `probe-cpa.sh` 啟動一個暫時性容器，只有 loopback 的 HTTP 訊號、唯讀掛載祕密檔，並以第二個引數提供可路由的上游 ICE bind。它檢查兩個 RTP 方向後停止測試容器。不改動生產路由。
- CPA origin 是純 HTTP；保持在本機或信得過的網路邊界後面。iPhone 音訊／中斷、長通話與生產就緒度未驗證。不要只憑自動化測試就取代已部署的 Go 中繼站。