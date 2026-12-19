"""Compare normal WebRTC session creation on e2 without exporting credentials."""
import asyncio
import json
import subprocess
import sys

from aiortc import AudioStreamTrack, RTCConfiguration, RTCPeerConnection

REMOTE = '''
import json, sys, urllib.request, urllib.error
from pathlib import Path
key = Path('/etc/hermes-cpa-voice/bridge_key').read_text().strip()
body = sys.stdin.buffer.read()
for port in map(int, sys.argv[1:]):
    req = urllib.request.Request(f'http://127.0.0.1:{port}/v1/live/sessions', data=body,
        headers={'Authorization': 'Bearer ' + key, 'Content-Type': 'application/json'})
    try:
        with urllib.request.urlopen(req, timeout=32) as res:
            result = json.load(res)
            sdp = result.get('transport', {}).get('sdp', '')
            candidates = [line.split()[4] for line in sdp.splitlines() if line.startswith('a=candidate:')]
            assert sdp.startswith('v=0') and set(candidates) == {'100.84.144.47'}, (port, candidates)
            print(port, res.status, 'SDP answer: valid; tailnet ICE:', ','.join(candidates), flush=True)
    except urllib.error.HTTPError as exc:
        print(port, exc.code, json.load(exc).get('error', ''), flush=True)
        sys.exit(1)
'''


async def main(target, ports):
    pc = RTCPeerConnection(RTCConfiguration(iceServers=[]))
    try:
        pc.addTrack(AudioStreamTrack())
        pc.createDataChannel('oai-events')
        await pc.setLocalDescription(await pc.createOffer())
        offer = json.dumps({'transport': {'type': 'webrtc', 'sdp': pc.localDescription.sdp}})
        import shlex
        remote_command = shlex.join(['sudo', '-n', 'python3', '-c', REMOTE, *map(str, ports)])
        subprocess.run(['ssh', '-o', 'BatchMode=yes', '-o', 'StrictHostKeyChecking=yes', target,
                        remote_command], input=offer, text=True, check=True, timeout=75)
    finally:
        await pc.close()


if __name__ == '__main__':
    asyncio.run(main(sys.argv[1], [int(port) for port in sys.argv[2:]] or [8350, 18346]))
