# .NET Native AOT 語音中繼（GStreamer）

[English](README.md) | **正體中文**

.NET 版使用 GStreamer 作為即時 WebRTC 後端。原生發布支援 Linux x64；可在 WSL Ubuntu 建置與驗證。需要 .NET 10 SDK、clang、GStreamer 開發套件及執行階段外掛。完整相依清單、容器建置與部署設定請見 [GStreamer 手冊](src/VoiceRelay.GStreamer/README.md)。

從 repo 根目錄執行：

```sh
dotnet test dotnet/tests/VoiceRelay.Tests/VoiceRelay.Tests.csproj -p:PublishAot=false
bash dotnet/src/VoiceRelay.GStreamer/build.sh ../../out/linux-x64
```

自訂 WSL 工具鏈可在發布命令末尾加上 `-p:SysRoot="$HOME/.local/sysroot"`。發布後請將 `voice-relay-gstreamer` 與 `libvoice-gst.so` 放在同一目錄。

## 啟動與本機驗證

這是服務，不是桌面程式。從終端啟動，將 `VOICE_SECRET_DIR` 指向含 `bridge_key` 與 `cpa_key` 的受管目錄；不要把金鑰放到命令列或版控。缺少或不合規的金鑰會輸出設定提示並以狀態碼 2 結束。`/healthz` 只確認服務已啟動，不探測 CPA，也不驗證語音。

在 Python 3.11+ 虛擬環境安裝 `aiortc==1.17.2`，再執行下列探針。它們只使用 loopback、合成 Opus、假金鑰及模擬 CPA。

```sh
app=dotnet/out/linux-x64/voice-relay-gstreamer
python dotnet/tests/startup_config.py "$app"
python dotnet/tests/native_loopback.py "$app" --legacy-caption-delay 60000
```

字幕與其他控制事件共用有序佇列，不加入人工延遲；.NET 版忽略 `VOICE_CAPTION_DELAY`，不影響 Go 版的同名設定。合成媒體診斷只在明確傳入 `--offer` 或 `--channel` 時執行；正常啟動不會啟用它們。Go 與 Rust 是獨立實作，不受這個 .NET 建置流程影響。
