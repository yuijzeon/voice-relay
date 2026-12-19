#!/usr/bin/env bash
# For matching Ubuntu x64 hosts; the target must have a compatible glibc.
set -euo pipefail
build=$(realpath "$1")
out=$2
mkdir -p "$out/lib" "$out/plugins"
cp "$build/voice-relay-gstreamer" "$build/libvoice-gst.so" "$out/"
for element in appsrc webrtcbin nicesrc dtlssrtpenc sctpenc rtpbin srtpenc rtprtxsend rtpstorage rtpulpfecenc rtpopuspay queue capsfilter fakesink; do
  plugin=$(LC_ALL=C gst-inspect-1.0 "$element" | awk '$1=="Filename" {print $2}')
  test -f "$plugin"
  cp "$plugin" "$out/plugins/"
done
for library in "$out/libvoice-gst.so" "$out/plugins/"*.so; do
  while read -r name source; do
    case "$name" in libc.so.*|libm.so.*|libpthread.so.*|librt.so.*|libdl.so.*|ld-linux*) continue;; esac
    test -f "$source"
    cp -L "$source" "$out/lib/$name"
  done < <(ldd "$library" | awk '$2=="=>" {print $1, $3}')
done
