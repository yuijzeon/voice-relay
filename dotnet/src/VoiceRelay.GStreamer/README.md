# GStreamer + .NET 10 Native AOT voice relay

The Linux x64 .NET voice relay uses authenticated HTTP/CPA signaling, event translations, and ordered control queues. Each call uses two GStreamer `webrtcbin` peers. A small C shim wraps GObject signals, copies incoming RTP buffers, strips per-leg RTP extensions and rewrites the negotiated Opus payload type before forwarding. It does not decode or re-encode forwarded audio. C# calls the shim via generated `LibraryImport` bindings. The service does not require GStreamer Sharp.

## Build and test on Ubuntu 26.04 x64

Install the .NET 10 SDK, then from this directory:

```sh
sudo apt-get install build-essential clang zlib1g-dev pkg-config python3-venv \
  libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev libgstreamer-plugins-bad1.0-dev \
  gstreamer1.0-tools gstreamer1.0-plugins-base gstreamer1.0-plugins-good \
  gstreamer1.0-plugins-bad gstreamer1.0-nice
bash build.sh out
python3 -m venv .venv
.venv/bin/pip install aiortc==1.17.2
.venv/bin/python ../../tests/native_loopback.py out/voice-relay-gstreamer
python3 ../../tests/startup_config.py out/voice-relay-gstreamer
python3 smoke.py out/voice-relay-gstreamer
.venv/bin/python channel_test.py out/voice-relay-gstreamer
```

If using a custom WSL toolchain, pass `-p:SysRoot=…` after the output argument. Keep the executable and `libvoice-gst.so` together; target systems also need compatible GStreamer libraries and plugins. `PROBE_RELAY_ICE_IP=<local IPv4>` on the loopback probe verifies that only candidates matching that address appear in the phone SDP while still exercising the call.

## Bundle and deploy without Docker

Build on Ubuntu 26.04 x64 as above. From this directory, build the bundle in a fresh staging directory and archive it:

```sh
stage=$(mktemp -d)
bash bundle-trial.sh out "$stage"
tar -C "$stage" -czf voice-relay-linux-x64.tar.gz .
```

Copy the archive to a compatible Linux x64 host and unpack it into a root-owned directory readable by the service account, for example `/opt/voice-relay-gstreamer`. The bundle contains the AOT executable, the C bridge, GStreamer plugins and their shared libraries. It still uses the host glibc: use a compatible host or rebuild on the target distribution. Neither Docker nor a system-wide GStreamer or .NET installation is required on the target.

For systemd, use the following service settings. Keep the existing credential files root-readable only, and set `CPA_ORIGIN` and `VOICE_CLIENT_ICE_IP` for the target host. The ICE address must belong to that host and be reachable by the phone; loopback is for HTTP ingress only.

```ini
[Service]
DynamicUser=yes
NoNewPrivileges=yes
ProtectSystem=strict
CacheDirectory=voice-relay-gstreamer
LoadCredential=bridge_key:/etc/hermes-cpa-voice/bridge_key
LoadCredential=cpa_key:/etc/hermes-cpa-voice/cpa_key
Environment=VOICE_HOST=127.0.0.1 VOICE_PORT=18347
Environment=LD_LIBRARY_PATH=/opt/voice-relay-gstreamer/lib
Environment=GST_PLUGIN_SYSTEM_PATH_1_0=
Environment=GST_PLUGIN_PATH_1_0=/opt/voice-relay-gstreamer/plugins
Environment=GST_REGISTRY_FORK=no GST_REGISTRY=/var/cache/voice-relay-gstreamer/registry.bin
ExecStart=/bin/sh -c 'export VOICE_SECRET_DIR="$${CREDENTIALS_DIRECTORY}"; exec /opt/voice-relay-gstreamer/voice-relay-gstreamer'
```

Run `systemctl daemon-reload`, start the unit, and check `curl --fail http://127.0.0.1:18347/healthz`. Then expose that backend through a separate Tailnet HTTPS route. Before changing the existing route, verify a real CPA exchange, the phone's ICE candidate, and a phone call with two-way audio, captions and hangup. Keep the previous backend available for rollback.

## Verified and pending

Linux x64 AOT with GStreamer 1.28.2 passed the SDP smoke check, independent aiortc data-channel and decoded audio checks, and the full HTTP-to-two-WebRTC-leg probe. The full probe received 30 decoded Opus frames in each direction with phone payload type 96 and CPA payload type 111; it also checked the first caption, event order, delegation, mute/unmute, and candidate filtering.

One sequential eight-second call on the same WSL host (both legs using payload type 111): GStreamer 55.53 MiB RSS and 8.87% of one logical core; Go 16.64 MiB and 6.37%. Each forwarded 390 measured packets per direction without observed loss or reordering. This is not an e2 or concurrent-load benchmark.

The e2 trial used the bundled deployment on backend port `18347`, first on a separate Tailnet port and then temporarily on the existing `8443` route with automatic rollback scheduled. A real CPA exchange returned HTTP 200 and the phone answer contained only the configured Tailnet candidate address. The user reported smooth iPhone audio; teardown and concurrent capacity were not verified in that trial. The diagnostic `--offer` and `--channel` modes use a local synthetic test source; neither is the service media path.
