# voice-relay

Use Hermes Live Chat on an iPhone with Codex Live, without modifying the Hermes iOS app.

**Request flow:** Hermes iOS Live Chat → voice-relay → CLIProxyAPI (CPA) → Codex Live, authenticated by CLIProxyAPI using Codex OAuth.

CLIProxyAPI handles Codex OAuth. The relay does not handle the OAuth login or refresh tokens. It forwards Opus audio without transcoding and translates JSON control events (session start, mute, subtitles, and tool-delegation notifications) on the WebRTC data channel.

Two independent implementations live side by side:

| Directory | Stack | Status |
|-----------|-------|--------|
| [`go/`](go/) | [pion WebRTC](https://github.com/pion/webrtc) (Go) | Previously deployed; alternative implementation |
| [`rust/`](rust/) | [str0m](https://github.com/algesten/str0m) (Rust) | Deployed in my setup for iPhone Live Chat testing |

Both speak the same HTTP signaling protocol and the same secret-file layout,
so they can be swapped against the same client and backend.

## Build and test

### Go (`go/`)

```sh
cd go
go build .          # produces the relay binary
go test ./...       # unit + wire + e2e tests
```

Environment (defaults in parentheses):

- `VOICE_SECRET_DIR` — directory holding `bridge_key` and `cpa_key` files
  (`/run/voice-secrets`).
- `VOICE_HOST` / `VOICE_PORT` — listen address (`127.0.0.1:8342`).
- `CPA_ORIGIN` — upstream voice backend URL (`http://127.0.0.1:8317`).
- `VOICE_CAPTION_DELAY` — optional caption delay in seconds (`0`).
- `VOICE_CLIENT_ICE_IP` — optional client-side ICE bind address.

### Rust (`rust/`)

```sh
cd rust
cargo test --locked          # unit tests + integration tests
cargo run --release -- loopback   # full loopback verification
```

See [`rust/README.md`](rust/README.md) for toolchain notes and the current
verification verdict (validated for local loopback and a real CPA smoke
test; iPhone acceptance still pending).

## Secrets

Neither binary takes credentials as command-line arguments in production.
Both read `bridge_key` and `cpa_key` as plain files from the directory named
by `VOICE_SECRET_DIR` at runtime, so credentials can be mounted read-only
and never appear in `argv` or the repository.