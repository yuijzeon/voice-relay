# voice-relay

Voice relay for the Hermes phone-call pipeline. It bridges a WebRTC client
(the phone) and the CPA voice backend: Opus audio is forwarded without
transcoding, and JSON control events (session start, mute, subtitles,
tool-delegation notifications) are translated over an `oai-events` style
HTTP channel.

Two independent implementations live side by side:

| Directory | Stack | Status |
|-----------|-------|--------|
| [`go/`](go/) | [pion WebRTC](https://github.com/pion/webrtc) (Go) | Deployed version |
| [`rust/`](rust/) | [str0m](https://github.com/algesten/str0m) (Rust) | Prototype, not deployed |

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