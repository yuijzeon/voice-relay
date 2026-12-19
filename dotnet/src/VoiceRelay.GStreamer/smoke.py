"""Run against the published Linux Native AOT executable."""
import subprocess
import sys


def main(executable):
    result = subprocess.run([executable, '--offer'], check=True, capture_output=True, text=True, timeout=15)
    sdp = result.stdout.splitlines()
    assert 'v=0' in sdp, result.stdout
    assert any(line.startswith('m=application ') and 'webrtc-datachannel' in line for line in sdp), result.stdout
    assert any(line.startswith('m=audio ') for line in sdp), result.stdout
    assert 'a=rtpmap:111 OPUS/48000/2' in [line[:13] + line[13:].upper() for line in sdp], result.stdout
    assert any(line.startswith('a=candidate:') for line in sdp), result.stdout
    print('Native AOT: GStreamer emitted an SDP offer with Opus, data channel and ICE candidates')


if __name__ == '__main__':
    main(sys.argv[1])
