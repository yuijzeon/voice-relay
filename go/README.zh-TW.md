# Go 中繼站（pion WebRTC）

[English](README.md) | **正體中文**

```sh
cd go
go build .          # 產出中繼站二進位程式
go test ./...       # 單元＋wire＋端對端測試
```

環境變數（括號為預設值）：

- `VOICE_SECRET_DIR` —— 放 `bridge_key` 與 `cpa_key` 檔案的目錄（`/run/voice-secrets`）。
- `VOICE_HOST` / `VOICE_PORT` —— 監聽位置（`127.0.0.1:8342`）。
- `CPA_ORIGIN` —— 上游語音後端 URL（`http://127.0.0.1:8317`）。
- `VOICE_CAPTION_DELAY` —— 選填，字幕延遲（秒）（`0`）。
- `VOICE_CLIENT_ICE_IP` —— 選填，客戶端側 ICE 綁定位址。

請求流程與分支索引見 repository 根目錄的 README。