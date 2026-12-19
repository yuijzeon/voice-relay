# .NET Native AOT voice relay (GStreamer)

**English** | [正體中文](README.zh-TW.md)

The .NET implementation uses GStreamer as its real-time WebRTC backend. Native publishing supports Linux x64; you can build and verify on WSL Ubuntu. It requires the .NET 10 SDK, clang, the GStreamer development packages, and the runtime plugins. For the full dependency list, container build, and deployment configuration, see the [GStreamer manual](src/VoiceRelay.GStreamer/README.md).

Run from the repository root:

```sh
dotnet test dotnet/tests/VoiceRelay.Tests/VoiceRelay.Tests.csproj -p:PublishAot=false
bash dotnet/src/VoiceRelay.GStreamer/build.sh ../../out/linux-x64
```

For a custom WSL toolchain, append `-p:SysRoot="$HOME/.local/sysroot"` to the end of the publish command. After publishing, keep `voice-relay-gstreamer` and `libvoice-gst.so` in the same directory.

## Startup and local verification

This is a service, not a desktop application. Start it from a terminal with `VOICE_SECRET_DIR` pointing at a managed directory that contains `bridge_key` and `cpa_key`; do not put keys on the command line or in version control. A missing or non-conforming key prints a configuration hint and exits with status code 2. `/healthz` only confirms that the service is up; it does not probe CPA or verify audio.

Install `aiortc==1.17.2` in a Python 3.11+ virtual environment, then run the probes below. They use loopback only, with synthetic Opus, fake keys, and a mocked CPA.

```sh
app=dotnet/out/linux-x64/voice-relay-gstreamer
python dotnet/tests/startup_config.py "$app"
python dotnet/tests/native_loopback.py "$app" --legacy-caption-delay 60000
```

Captions and other control events share one ordered queue with no artificial delay; the .NET implementation ignores `VOICE_CAPTION_DELAY`, which does not affect the same-named Go setting. Synthetic-media diagnostics run only when `--offer` or `--channel` is passed explicitly; normal startup does not enable them. Go and Rust are independent implementations and are unaffected by this .NET build flow.