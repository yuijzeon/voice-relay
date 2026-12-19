#!/usr/bin/env bash
set -euo pipefail
cd -- "$(dirname -- "$0")"
output=${1:-out}
shift $(( $# > 0 ? 1 : 0 ))
mkdir -p -- "$output"
output=$(realpath -- "$output")
export DOTNET_SYSTEM_GLOBALIZATION_INVARIANT=1
cc -shared -fPIC -O2 -Wall -Wextra -Werror relay.c -o "$output/libvoice-gst.so" \
  $(pkg-config --cflags --libs gstreamer-app-1.0 gstreamer-webrtc-1.0 gstreamer-sdp-1.0 gstreamer-rtp-1.0)
dotnet publish -c Release -r linux-x64 -o "$output" "$@"
