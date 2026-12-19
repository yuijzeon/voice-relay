#!/usr/bin/env python3
"""Exercise a native relay as a child process with two independent aiortc peers."""
import argparse
import asyncio
import json
import os
import re
import socket
import statistics
import subprocess
import tempfile
import time
from pathlib import Path

from aiortc import AudioStreamTrack, RTCConfiguration, RTCPeerConnection, RTCSessionDescription
from aiortc.codecs import CODECS

BRIDGE = "fixture-bridge-" + "x" * 40
CPA = "fixture-upstream"


async def http(port, method, path, payload=None, token=None):
    reader, writer = await asyncio.open_connection("127.0.0.1", port)
    body = b"" if payload is None else json.dumps(payload).encode()
    auth = f"Authorization: Bearer {token}\r\n" if token else ""
    try:
        writer.write((f"{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n"
                      f"Content-Type: application/json\r\nContent-Length: {len(body)}\r\n{auth}\r\n").encode() + body)
        await writer.drain()
        header = await reader.readuntil(b"\r\n\r\n")
        if b"transfer-encoding: chunked" in header.lower():
            chunks = []
            while size := int((await reader.readline()).split(b";", 1)[0], 16):
                chunks.append(await reader.readexactly(size))
                assert await reader.readexactly(2) == b"\r\n"
            body = b"".join(chunks)
        else:
            body = await reader.read()
        return int(header.split()[1]), body
    finally:
        writer.close()
        await writer.wait_closed()


def opus(sdp):
    return int(re.search(r"^a=rtpmap:(\d+) opus/48000/2\s*$", sdp, re.M | re.I)[1])


async def until(check, name, seconds=15):
    async with asyncio.timeout(seconds):
        while not check():
            await asyncio.sleep(0.02)
    print(name, flush=True)


async def benchmark_media(client, cpa, pid, duration):
    # Compare packets at the two local test peers, not at the upstream service.
    # SSRC/PT may change at the relay, so correlate sequence and timestamp.
    peers = (client, cpa)
    sent, received = ({}, {}), ([], [])
    pt = (111, 111)
    restores = []
    for index, peer in enumerate(peers):
        tr = peer.getTransceivers()[0]
        transport = tr.sender.transport
        receiver = tr.receiver
        send, receive = transport._send_rtp, receiver._handle_rtp_packet

        async def traced_send(data, index=index, send=send):
            if len(data) >= 12 and data[1] & 127 == pt[index]:
                seq = int.from_bytes(data[2:4], "big")
                timestamp = int.from_bytes(data[4:8], "big")
                sent[index][seq, timestamp] = time.monotonic_ns()
            await send(data)

        async def traced_receive(packet, *args, index=index, receive=receive, **kwargs):
            received[index].append(((packet.sequence_number, packet.timestamp), time.monotonic_ns()))
            await receive(packet, *args, **kwargs)

        transport._send_rtp = traced_send
        receiver._handle_rtp_packet = traced_receive
        restores.append((transport, receiver, send, receive))

    def cpu_ticks():
        fields = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
        return int(fields[11]) + int(fields[12])

    try:
        start, ticks = time.monotonic(), cpu_ticks()
        await asyncio.sleep(duration)
        elapsed = time.monotonic() - start
        cpu = 100 * (cpu_ticks() - ticks) / os.sysconf("SC_CLK_TCK") / elapsed
        rss = int(re.search(r"^VmRSS:\s+(\d+)", Path(f"/proc/{pid}/status").read_text(), re.M)[1])
        print(f"CPU={cpu:.2f}% of one logical core, RSS={rss / 1024:.2f} MiB, duration={elapsed:.2f}s")
    finally:
        for transport, receiver, send, receive in restores:
            transport._send_rtp, receiver._handle_rtp_packet = send, receive

    for index, label in enumerate(("phone -> CPA", "CPA -> phone")):
        packets = sent[index]
        keys = list(packets)
        # Trim both edges to avoid counting packets still in flight at teardown.
        eligible = {key: i for i, key in enumerate(keys) if 5 <= i < len(keys) - 5}
        seen, delays, out_of_order, last = set(), [], 0, -1
        for key, at in received[1 - index]:
            if key not in eligible or key in seen:
                continue
            seen.add(key)
            position = eligible[key]
            out_of_order += position < last
            last = max(last, position)
            delays.append((at - packets[key]) / 1e6)
        assert len(delays) > 20, f"insufficient matched packets: {label}, sent={len(packets)}, matched={len(delays)}"
        p95 = sorted(delays)[(95 * len(delays) + 99) // 100 - 1]
        print(f"{label}: n={len(delays)}, loss={len(eligible) - len(seen)}/{len(eligible)}, "
              f"out_of_order={out_of_order}, RTP one-way p50={statistics.median(delays):.3f} ms p95={p95:.3f} ms")


async def run(executable, phone_pt, duration, legacy_caption_delay, empty_controls=False):
    config = RTCConfiguration(iceServers=[])
    client, cpa = RTCPeerConnection(config), RTCPeerConnection(config)
    tracks = {}
    client.on("track", lambda track: tracks.__setitem__("phone", track))
    cpa.on("track", lambda track: tracks.__setitem__("cpa", track))
    phone_events, upstream_events = asyncio.Queue(), asyncio.Queue()
    early_caption = asyncio.Event()
    channel = client.createDataChannel("oai-events")
    channel.on("message", lambda text: phone_events.put_nowait(json.loads(text)))
    cpa.addTrack(AudioStreamTrack())
    upstream_error = asyncio.get_running_loop().create_future()
    upstream_channel = None

    @cpa.on("datachannel")
    def upstream_channel_ready(dc):
        nonlocal upstream_channel
        upstream_channel = dc
        dc.on("message", lambda text: upstream_events.put_nowait(json.loads(text)))
        dc.send(json.dumps({"type": "output_transcript.added", "item": {"text": "FIRST"}}))
        early_caption.set()

    async def upstream(reader, writer):
        try:
            head = (await reader.readuntil(b"\r\n\r\n")).decode().split("\r\n")
            headers = {k.lower(): v.strip() for k, v in (line.split(":", 1) for line in head[1:] if line)}
            assert head[0].split()[:2] == ["POST", "/v1/realtime/calls"]
            assert headers["authorization"] == "Bearer " + CPA
            offer = json.loads(await reader.readexactly(int(headers["content-length"])))
            assert opus(offer["sdp"]) == 111
            await cpa.setRemoteDescription(RTCSessionDescription(offer["sdp"], "offer"))
            await cpa.setLocalDescription(await cpa.createAnswer())
            answer = cpa.localDescription.sdp.encode()
            assert opus(answer.decode()) == 111
            writer.write((f"HTTP/1.1 201 Created\r\nLocation: /v1/realtime/calls/fixture-call\r\n"
                          f"Content-Length: {len(answer)}\r\nConnection: close\r\n\r\n").encode() + answer)
            await writer.drain()
        except Exception as error:
            if not upstream_error.done():
                upstream_error.set_result(error)
        finally:
            writer.close()
            await writer.wait_closed()

    server = await asyncio.start_server(upstream, "127.0.0.1", 0)
    with socket.socket() as port_socket:
        port_socket.bind(("127.0.0.1", 0))
        port = port_socket.getsockname()[1]
    env = dict(os.environ, VOICE_HOST="127.0.0.1", VOICE_PORT=str(port),
               CPA_ORIGIN=f"http://127.0.0.1:{server.sockets[0].getsockname()[1]}",
               VOICE_BRIDGE_KEY=BRIDGE, VOICE_CPA_KEY=CPA, VOICE_CAPTION_DELAY=legacy_caption_delay, VOICE_MODE="live",
               VOICE_CLIENT_ICE_IP=os.environ.get("PROBE_RELAY_ICE_IP", ""), VOICE_SECRET_DIR="", DOTNET_ROOT="/nonexistent")
    with tempfile.TemporaryDirectory() as secrets, tempfile.TemporaryFile() as log:
        os.chmod(secrets, 0o700)
        (Path(secrets) / "bridge_key").write_text(BRIDGE)
        (Path(secrets) / "cpa_key").write_text(CPA)
        env["VOICE_SECRET_DIR"] = secrets
        t0 = time.monotonic()
        proc = subprocess.Popen([str(Path(executable).resolve())], cwd=Path(executable).resolve().parent,
                                env=env, stdout=log, stderr=subprocess.STDOUT)
        try:
            async with asyncio.timeout(55 + duration):
                while True:
                    assert proc.poll() is None, f"relay exited: {proc.returncode}"
                    try:
                        status, body = await http(port, "GET", "/healthz")
                    except OSError:
                        await asyncio.sleep(0.02)
                        continue
                    assert status == 200 and b'"status":"ok"' in body
                    print(f"healthz OK; startup {1000 * (time.monotonic() - t0):.0f} ms", flush=True)
                    break
                assert (await http(port, "POST", "/v1/live/sessions", {}, "invalid"))[0] == 401
                assert (await http(port, "POST", "/v1/live/sessions", {}, BRIDGE))[0] == 400
                client.addTrack(AudioStreamTrack())
                codec = next(codec for codec in CODECS["audio"] if codec.mimeType.lower() == "audio/opus")
                old_pt = codec.payloadType
                try:
                    codec.payloadType = phone_pt
                    await client.setLocalDescription(await client.createOffer())
                finally:
                    codec.payloadType = old_pt
                offer = client.localDescription.sdp
                assert opus(offer) == phone_pt
                t0 = time.monotonic()
                status, body = await http(port, "POST", "/v1/live/sessions", {"transport": {"type": "webrtc", "sdp": offer}}, BRIDGE)
                if upstream_error.done():
                    raise upstream_error.result()
                assert status == 200, (status, body)
                result = json.loads(body)
                assert result["protocol"] == "live" and result["session"]["id"] == "fixture-call"
                answer = result["transport"]["sdp"]
                assert opus(answer) == phone_pt
                if env["VOICE_CLIENT_ICE_IP"]:
                    candidates = {line.split()[4] for line in answer.splitlines() if line.startswith("a=candidate:")}
                    assert candidates == {env["VOICE_CLIENT_ICE_IP"]}, candidates
                await asyncio.wait_for(early_caption.wait(), 12)
                await asyncio.sleep(0.25)
                await client.setRemoteDescription(RTCSessionDescription(answer, "answer"))
                await until(lambda: channel.readyState == "open" and cpa.connectionState == "connected" and client.connectionState == "connected", "both WebRTC legs connected")
                print(f"session established; client PT {phone_pt}, CPA PT 111, {1000 * (time.monotonic() - t0):.0f} ms (includes early caption wait)")
                first = await asyncio.wait_for(phone_events.get(), 5)
                assert (first["type"], first["delta"]) == ("session.output_transcript.delta", "FIRST"), first
                print("early first caption arrived without a follow-up event")
                if empty_controls:
                    for source, events, control, expected in (
                        (upstream_channel, phone_events, {"type": "fixture.upstream"}, "fixture.upstream"),
                        (channel, upstream_events, {"type": "fixture.phone"}, "fixture.phone"),
                    ):
                        for empty in ("", b""):
                            source.send(empty)
                            source.send(json.dumps(control))
                            event = await asyncio.wait_for(events.get(), 5)
                            assert event["type"] == expected
                    print("empty text/binary controls did not close either data channel")
                upstream_channel.send(json.dumps({"type": "output_transcript.added", "item": {"text": "SECOND"}}))
                upstream_channel.send(json.dumps({"type": "delegation.created", "item": {"id": "fixture-task", "type": "delegation", "target": "client"}}))
                assert (await asyncio.wait_for(phone_events.get(), 5))["delta"] == "SECOND"
                delegated = await asyncio.wait_for(phone_events.get(), 5)
                assert (delegated["type"], delegated["delegation"]["id"]) == ("session.delegation.created", "fixture-task")
                for event in ("mute", "unmute"):
                    channel.send(json.dumps({"type": "session.input_audio." + event}))
                for expected in ("input_audio.pause", "input_audio.resume"):
                    assert (await asyncio.wait_for(upstream_events.get(), 5))["type"] == expected
                print("caption ordering, delegation, mute/unmute OK")
                async def frames(track):
                    async with asyncio.timeout(12):
                        return [await track.recv() for _ in range(30)]
                a, b = await asyncio.gather(frames(tracks["phone"]), frames(tracks["cpa"]))
                assert all(f.samples > 0 and f.sample_rate == 48000 for f in a + b)
                print(f"decoded Opus frames: CPA -> phone {len(a)}, phone -> CPA {len(b)}")
                if duration:
                    await benchmark_media(client, cpa, proc.pid, duration)
        except BaseException:
            log.seek(0)
            print(log.read().decode(errors="replace")[-6000:], flush=True)
            raise
        finally:
            await asyncio.gather(client.close(), cpa.close())
            server.close()
            await server.wait_closed()
            if proc.poll() is None:
                proc.terminate()
                try:
                    proc.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("executable")
    parser.add_argument("--phone-pt", type=int, choices=(96, 111), default=96)
    parser.add_argument("--benchmark-seconds", type=int, choices=range(3, 121), metavar="3..120", default=0)
    parser.add_argument("--legacy-caption-delay", default="0", help="Legacy setting to pass to the relay; use 60000 to verify .NET ignores it")
    parser.add_argument("--empty-controls", action="store_true", help="Test empty text and binary controls on both legs")
    args = parser.parse_args()
    if args.benchmark_seconds and (os.name != "posix" or not Path("/proc/self/stat").is_file() or args.phone_pt != 111):
        parser.error("benchmark requires Linux and --phone-pt 111 for the Go baseline")
    asyncio.run(run(args.executable, args.phone_pt, args.benchmark_seconds, args.legacy_caption_delay, args.empty_controls))
