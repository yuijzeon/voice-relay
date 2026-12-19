"""Authorized e2 CPA regression: compare isolated localhost relay ports over SSH."""
import argparse
import asyncio
import json
import shlex
import subprocess
import time

from aiortc import AudioStreamTrack, RTCConfiguration, RTCPeerConnection, RTCSessionDescription

REMOTE = '''
import sys, urllib.request
from pathlib import Path
try:
    key = Path('/etc/hermes-cpa-voice/bridge_key').read_text().strip()
    req = urllib.request.Request('http://127.0.0.1:' + sys.argv[1] + '/v1/live/sessions', data=sys.stdin.buffer.read(), headers={'Authorization': 'Bearer ' + key, 'Content-Type': 'application/json'})
    with urllib.request.urlopen(req, timeout=30) as response:
        sys.stdout.buffer.write(response.read())
except Exception:
    sys.exit(1)
'''


async def audio_packets(pc):
    stats = (await pc.getStats()).values()
    return [sum(getattr(report, metric) for report in stats
                if report.type == direction and report.kind == 'audio')
            for direction, metric in (('outbound-rtp', 'packetsSent'), ('inbound-rtp', 'packetsReceived'))]


async def probe(host, port, duration):
    pc = RTCPeerConnection(RTCConfiguration(iceServers=[]))
    pc.addTrack(AudioStreamTrack())
    channel = pc.createDataChannel('oai-events')
    opened, closed = asyncio.Event(), asyncio.Event()
    channel.on('open', opened.set)
    channel.on('close', closed.set)

    try:
        await pc.setLocalDescription(await pc.createOffer())
        offer = json.dumps({'transport': {'type': 'webrtc', 'sdp': pc.localDescription.sdp}})
        remote = shlex.join(['sudo', '-n', 'python3', '-c', REMOTE, str(port)])
        result = await asyncio.to_thread(
            subprocess.run,
            ['ssh', '-o', 'BatchMode=yes', '-o', 'StrictHostKeyChecking=yes', host, remote],
            input=offer, text=True, capture_output=True, timeout=35,
        )
        if result.returncode:
            print(f'{port} signaling failed ({result.returncode})', flush=True)
            return False
        await pc.setRemoteDescription(RTCSessionDescription(json.loads(result.stdout)['transport']['sdp'], 'answer'))
        await asyncio.wait_for(opened.wait(), 15)
        start = time.monotonic()
        print(f'{port} control open', flush=True)
        try:
            await asyncio.wait_for(closed.wait(), 30)
        except TimeoutError:
            before = await audio_packets(pc)
            try:
                await asyncio.wait_for(closed.wait(), max(0, duration - (time.monotonic() - start)))
            except TimeoutError:
                after = await audio_packets(pc)
                tx, rx = [end - begin for begin, end in zip(before, after, strict=True)]
                print(f'{port} after {duration}s: control={channel.readyState} peer={pc.connectionState}; '
                      f'audio RTP since 30s tx={tx} rx={rx}', flush=True)
                return channel.readyState == 'open' and pc.connectionState == 'connected' and tx > 0 and rx > 0
        print(f'{port} closed at {time.monotonic() - start:.1f}s ({pc.connectionState})', flush=True)
        return False
    except TimeoutError:
        print(f'{port} timed out before control opened', flush=True)
        return False
    except Exception as error:
        print(f'{port} probe failed ({type(error).__name__})', flush=True)
        return False
    finally:
        await pc.close()


async def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--host', required=True, help='Strictly configured SSH destination')
    parser.add_argument('--seconds', type=int, default=43)
    parser.add_argument('ports', nargs='+', type=int)
    args = parser.parse_args()
    if args.seconds <= 30 or not all(1 <= port <= 65535 for port in args.ports):
        parser.error('require a duration over 30 seconds and valid ports')
    results = await asyncio.gather(*(probe(args.host, port, args.seconds) for port in args.ports))
    return 0 if all(results) else 1


if __name__ == '__main__':
    raise SystemExit(asyncio.run(main()))
