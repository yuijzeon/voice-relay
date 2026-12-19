# Go relay (pion WebRTC)

**English** | [正體中文](README.zh-TW.md)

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

See the repository root README for the request flow and the branch index.