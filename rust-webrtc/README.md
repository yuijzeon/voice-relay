# Rust/Tokio WebRTC voice relay

**English** | [正體中文](README.zh-TW.md)

`voice-relay-webrtc` is a standalone executable; it does not need the old `rust/` (str0m), Go, or .NET trees. Axum receives the signaling; reqwest exchanges SDP with CPA; two webrtc-rs peers each terminate one WebRTC connection. Opus RTP is neither decoded nor re-encoded: payload, sequence number, and timestamp are preserved; source RTP extensions/CSRC are stripped; and the destination leg applies its own SSRC and payload type. The phone leg uses the offer's Opus PT (PT 96 and 111 verified); the CPA leg uses PT 111. ICE, DTLS, SRTP, and SCTP are handled by webrtc-rs.

`main.rs` assembles `Config`, `CpaClient`, `WebRtcRelay`, and the HTTP router through constructors. `VoiceSession` owns in-call event translation, bounded per-direction FIFOs, and the teardown deadline; it holds no HTTP or WebRTC peers. Each direction has one control-message writer that starts draining its queue as soon as the destination data channel opens. At most 128 messages are buffered per direction; the oldest is evicted when full. The relay only processes JSON control messages up to 16 KiB.

## Build and run

Requires Linux/WSL, a C compiler, and the Rust 1.100.1 toolchain pinned by `rust-toolchain.toml`. From the repository root:

```sh
cd rust-webrtc
cargo build --release --locked
VOICE_SECRET_DIR=/path/to/private-secrets ./target/release/voice-relay-webrtc
```

- `VOICE_SECRET_DIR`: reads `bridge_key` and `cpa_key`. Non-empty `VOICE_BRIDGE_KEY`/`VOICE_CPA_KEY` override the files individually. The bridge key must be at least 32 bytes, and the two keys must differ. Keep production keys out of the command line and version control.
- `VOICE_HOST`, `VOICE_PORT`: default `127.0.0.1:8347`. The HTTP listener serves no TLS; put it behind an existing private HTTPS ingress.
- `CPA_ORIGIN`: default `http://127.0.0.1:8317`; upstream calls always use `/v1/realtime/calls`, a dedicated CPA bearer credential, and a 22-second timeout, with no environment proxy and no redirect following.
- `VOICE_CLIENT_ICE_IP`: optional; restricts the phone leg to collecting ICE host candidates for that local IP only. If the address is unavailable, call setup fails instead of falling back to another interface. The CPA leg is unaffected. No STUN/TURN is configured; both legs need reachable UDP host candidates.
- `VOICE_MODE=live` (default) creates two peers; `VOICE_MODE=frameless_bidi` performs HTTP signaling exchange only, without starting media relay. The legacy `VOICE_CAPTION_DELAY` has no effect.
- Live mode allows at most four concurrent calls; setup failure, cancellation, and teardown events/timeouts close both peers before releasing the slot. Calls last at most two hours; legs that never connect or stay disconnected for more than 30 seconds are cleaned up. SIGINT/SIGTERM stops accepting new calls and cleans up existing peers.

`GET /healthz` checks only the service process, not CPA. `POST /v1/live/sessions` uses the bridge bearer credential and accepts `transport: {type: "webrtc", sdp: "…"}` plus an optional `session`; on success it returns `protocol`, `session.id`, and the answer SDP. Keys, SDP, and event payloads are not written to application logs; do not enable debug/trace logging for the underlying WebRTC stack in production.

## Verification

```sh
cd rust-webrtc
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --release --locked

# Requires Python 3.13. The following creates an isolated test-only environment with uv.
uv venv --python 3.13 .venv
uv pip sync --python .venv/bin/python tests/requirements.txt
exe="${CARGO_TARGET_DIR:-target}/release/voice-relay-webrtc"
.venv/bin/python ../dotnet/tests/startup_config.py "$exe"
.venv/bin/python ../dotnet/tests/native_loopback.py "$exe" --phone-pt 96 --empty-controls
.venv/bin/python ../dotnet/tests/native_loopback.py "$exe" --phone-pt 111 --legacy-caption-delay 60000 --empty-controls
```

The probe scripts under `dotnet/tests/` are tracked on the `net-gstreamer` branch; check that branch out (or copy the directory) before running the commands above.

Set `PROBE_RELAY_ICE_IP=<locally reachable interface address>` to verify that the phone answer publishes only the specified candidate. The loopback uses the shared .NET test scripts with two independent aiortc peers and verifies authentication, CPA offer/answer, first-caption delivery without any follow-up event, FIFO, delegation, mute/unmute, and 30 decoded 48 kHz Opus audio frames per direction. It does not cover e2, the real CPA, or device/cross-network calls.

Local tests additionally verify that empty-text and binary data-channel messages do not disconnect the session, and that the next normal event still flows in both directions. Older webrtc-rs 0.14.0 mistook empty messages for EOF; 0.21.4 distinguishes the two. The Python lockfile is for local testing only.

Real-CPA regression: run `python tests/e2_call_survival.py --host <SSH destination> <candidate loopback port> <control loopback port>` from an aiortc client that can reach the e2 Tailnet media endpoint and has strictly configured SSH host keys. The test reuses the existing management credential on e2, returns neither the credential nor SDP output, and requires sustained two-way audio RTP for more than 30 seconds after the control channel opens; acceptance is at 43 seconds by default. This is a real-upstream check with synthetic audio, not a phone acceptance test.

Browser interop and latency regressions: `tests/native_browser_e2.py` measures RTP arrival and stalls through the real e2 CPA upstream using Chromium-synthesized voice; `tests/native_browser_lag.py` compares RTP relay latency between ICE Lite and full ICE. Both legs use full ICE: with webrtc-rs 0.21.4, when the upstream defaults to ICE Lite, the control channel stays open but upstream RTP stalls for roughly 5 seconds periodically, so this relay does not use ICE Lite.