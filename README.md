# voice-relay

**English** | [正體中文](README.zh-TW.md)

Use Hermes Live Chat on an iPhone with Codex Live, without modifying the Hermes iOS app.

**Request flow:** Hermes iOS Live Chat → voice-relay → CLIProxyAPI (CPA) → Codex Live, authenticated by CLIProxyAPI using Codex OAuth.

CLIProxyAPI handles Codex OAuth. The relay does not handle the OAuth login or refresh tokens. It forwards Opus audio without transcoding and translates JSON control events (session start, mute, subtitles, and tool-delegation notifications) on the WebRTC data channel.

Each implementation lives on its own branch; every branch is this document plus exactly one implementation, and they all speak the same HTTP signaling protocol and the same secret-file layout, so they can be swapped against the same client and backend.

Default branch: [`rust-webrtc`](https://github.com/yuijzeon/voice-relay/tree/rust-webrtc) — the implementation currently deployed on e2.

| Branch | Stack | Status |
|--------|-------|--------|
| [`go-pion`](https://github.com/yuijzeon/voice-relay/tree/go-pion) | [pion WebRTC](https://github.com/pion/webrtc) (Go) | Previously deployed; alternative implementation |
| [`rust-str0m`](https://github.com/yuijzeon/voice-relay/tree/rust-str0m) | [str0m](https://github.com/algesten/str0m) (Rust) | Deployed for iPhone Live Chat testing |
| [`net-gstreamer`](https://github.com/yuijzeon/voice-relay/tree/net-gstreamer) | .NET Native AOT + GStreamer | Native AOT candidate |
| [`rust-webrtc`](https://github.com/yuijzeon/voice-relay/tree/rust-webrtc) | [webrtc-rs](https://github.com/webrtc-rs/webrtc) (Rust) | Current; deployed on e2 |

Build and verification steps for each implementation are in its own directory. Every implementation ships two README versions: English (`README.md`) and Traditional Chinese (`README.zh-TW.md`).

## Secrets

No binary takes credentials as command-line arguments in production.
They read `bridge_key` and `cpa_key` as plain files from the directory named
by `VOICE_SECRET_DIR` at runtime, so credentials can be mounted read-only
and never appear in `argv` or the repository.