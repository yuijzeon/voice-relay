"""Independent aiortc peer for the published Native AOT GStreamer CLI."""
import asyncio
import sys

from aiortc import RTCPeerConnection, RTCSessionDescription


async def run(executable):
    proc = await asyncio.create_subprocess_exec(executable, '--channel', stdin=asyncio.subprocess.PIPE,
                                                stdout=asyncio.subprocess.PIPE)
    pc = RTCPeerConnection()
    echoed = asyncio.get_running_loop().create_future()
    audio = asyncio.get_running_loop().create_future()

    @pc.on('track')
    def on_track(track):
        if track.kind == 'audio' and not audio.done():
            audio.set_result(track)

    @pc.on('datachannel')
    def on_channel(channel):
        assert channel.label == 'oai-events'
        channel.on('message', lambda msg: echoed.set_result(msg) if not echoed.done() else None)
        channel.send('透過 GStreamer')

    try:
        size = int(await asyncio.wait_for(proc.stdout.readline(), 8))
        offer = (await asyncio.wait_for(proc.stdout.readexactly(size), 5)).decode()
        await pc.setRemoteDescription(RTCSessionDescription(offer, 'offer'))
        await pc.setLocalDescription(await pc.createAnswer())
        answer = pc.localDescription.sdp.encode()
        proc.stdin.write(str(len(answer)).encode() + b'\n' + answer)
        await proc.stdin.drain()
        assert await asyncio.wait_for(echoed, 10) == '透過 GStreamer'
        track = await asyncio.wait_for(audio, 5)
        for _ in range(10):
            frame = await asyncio.wait_for(track.recv(), 4)
            assert frame.sample_rate == 48000 and frame.samples > 0
        print('Native AOT: aiortc decoded ten GStreamer Opus frames')
        proc.stdin.close()
        assert await asyncio.wait_for(proc.wait(), 5) == 0
        print('Native AOT: independent aiortc peer exchanged UTF-8 text over the GStreamer data channel')
    finally:
        if proc.returncode is None:
            proc.kill()
            await proc.wait()
        await pc.close()


asyncio.run(run(sys.argv[1]))
