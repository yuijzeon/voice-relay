# Rust WebRTC voice relay

**English** | [正體中文](README.zh-TW.md)

Standalone Rust/str0m prototype. It forwards Opus without transcoding and translates JSON events over `oai-events`. The two WebRTC connections negotiate their own RTP payload type numbers. This project was not deployed and does not replace the existing Go relay.

## Run on the ARM64 runner

```sh
export PATH="$HOME/.cargo/bin:$PATH"
export CC=/opt/data/toolchains/zigcc AR=/opt/data/toolchains/zigar
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER="$CC"
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_RUSTFLAGS='-C link-self-contained=no'
cargo test --locked --offline
cargo run --locked --offline -- loopback
```

The project targets `aarch64-unknown-linux-musl` in its local Cargo configuration. The Zig wrappers and cached dependencies are runner prerequisites, not included in this source. For another environment use its native toolchain and override the target as needed.

## Verdict: VALIDATED for local loopback and real CPA smoke; iPhone acceptance pending

- Twelve Cargo tests passed, including the full loopback CLI regression. Thirteen additional loopback runs each passed all twenty checks.
- The relay now records UDP send failures per leg (down = client side, up = CPA side), with throttled logging and an end-of-session summary. A healthy loopback records zero failures on both legs; a dedicated loopback check and two unit tests assert this.
- The loopback harness had a pre-existing flake: str0m rtp_mode keeps at most one pending RTP packet between handle_input and poll_output, so the harness pump() dropped packets when it fed a burst of datagrams before draining outputs. The client-to-CPA count check failed intermittently under load (16-19 of 20 arrived). The pump now feeds one datagram, drains outputs, then repeats. All loopback runs pass after the fix.
- Two real localhost UDP connections negotiated WebRTC. Synthetic RTP was sent concurrently in both directions. All twenty packets per direction arrived unchanged at the payload, sequence, timestamp and marker levels. Both loopback legs negotiated the same Opus payload type; a differing payload type pair was not tested.
- Mute translation, chunked context, subtitles and tool-delegation notification passed. HTTP signalling was tested against mock CPA, including request format, authentication failure and upstream error handling. The RTP fixture is synthetic and does not measure decoded audio quality.
- The original handshake loop treated future deadlines as expired. It now yields until a timeout is due. RTP writes use the transmit stream already negotiated by SDP and drive the media queue with the current time.
- On the x86_64 CPA host, the real upstream probe passed using port 8348 and `VOICE_CPA_ICE_IP` set to the host's routable interface. An A/B probe with loopback upstream stayed in ICE Checking and received no audio; using the routable interface yielded 12.91 s connected, 646 outbound and 378 inbound RTP packets, 276 decoded audio frames, `session.started` and `input_audio.resumed`.
- `probe-cpa.sh` starts an ephemeral container with loopback-only HTTP signalling, secret files mounted read-only, and a routeable upstream ICE bind supplied as its second argument. It checks both RTP directions and stops the test container. It does not change production routing.
- The CPA origin is HTTP-only; keep it local or behind a trusted network boundary. iPhone audio/interruptions, long calls and production readiness were not verified. Do not replace the deployed Go relay on the strength of automated tests alone.
