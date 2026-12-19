#!/usr/bin/env python3
"""Native Chromium loopback. Prints numeric measurements only."""
import argparse, json, os, queue, socket, subprocess, tempfile, threading, time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.request import Request, urlopen
from urllib.error import HTTPError

HTML=r'''<!doctype html><meta charset=utf-8><script>
const sleep=ms=>new Promise(r=>setTimeout(r,ms));
const post=async(u,b)=>{const r=await fetch(u,{method:'POST',body:JSON.stringify(b)});if(!r.ok)throw Error(`${u}:${r.status}`);return r.json()};
const until=async(f,ms)=>{let t=performance.now()+ms;while(!f()){if(performance.now()>t)throw Error('timeout');await sleep(10)}};
const local=async(p,d)=>{await p.setLocalDescription(d);await until(()=>p.iceGatheringState==='complete',6000);return p.localDescription.sdp};
const sum=(a)=>{a.sort((a,b)=>a-b);return {n:a.length,p50:a.length?+a[Math.ceil(a.length*.5)-1].toFixed(3):null,p95:a.length?+a[Math.ceil(a.length*.95)-1].toFixed(3):null,max:a.length?+a.at(-1).toFixed(3):null}};
let phase='init', peers=[];
const states=()=>peers.map(p=>[p.connectionState,p.iceConnectionState]);
(async()=>{
 const params=new URL(location.href).searchParams, duration=+params.get('seconds')*1000, burst=+params.get('burst');
 const ctx=new AudioContext({sampleRate:48000}); await ctx.resume();
 const tone=f=>{const o=ctx.createOscillator(),g=ctx.createGain(),d=ctx.createMediaStreamDestination();o.frequency.value=f;g.gain.value=.16;o.connect(g).connect(d);o.start();return d.stream.getAudioTracks()[0]};
 peers=[0,1].map(()=>new RTCPeerConnection({iceServers:[]})); const [phone,cpa]=peers;
 const analyser=[], sample=[];
 const playback=[];
 peers.forEach((p,i)=>p.ontrack=e=>{const stream=new MediaStream([e.track]), el=new Audio();el.srcObject=stream;el.volume=.1;el.play().catch(()=>{});playback[i]=el;const a=ctx.createAnalyser(),m=ctx.createGain();m.gain.value=0;ctx.createMediaStreamSource(stream).connect(a).connect(m).connect(ctx.destination);analyser[i]=a;sample[i]=new Float32Array(a.fftSize)});
 const onlyOpus=t=>t.setCodecPreferences(RTCRtpSender.getCapabilities('audio').codecs.filter(c=>c.mimeType==='audio/opus'));
 onlyOpus(phone.addTransceiver(tone(440)));
 const channels=[phone.createDataChannel('oai-events'),null], pending=[new Map(),new Map()], latency=[[],[]], expected=[0,0], request=new Map(), response=[];
 let seq=0;
 const emit=(i,kind='fixture.ping')=>{const id=seq++,t=performance.now();pending[i].set(id,t);expected[i]++;if(kind==='fixture.request')request.set(id,t);channels[i].send(JSON.stringify({type:kind,id}));};
 const collect=(i,e)=>{const o=JSON.parse(e.data),t=performance.now();if(o.type==='fixture.echo'){if(request.has(o.id)){response.push(t-request.get(o.id));request.delete(o.id)};return};const p=pending[1-i];if(p.has(o.id)){latency[1-i].push(t-p.get(o.id));p.delete(o.id)}if(o.type==='fixture.request')channels[i].send(JSON.stringify({type:'fixture.echo',id:o.id}));};
 channels[0].onmessage=e=>collect(0,e);cpa.ondatachannel=e=>{channels[1]=e.channel;e.channel.onmessage=e=>collect(1,e)};
 const began=performance.now();phase='gather'; const offer=await local(phone,await phone.createOffer());
 phase='exchange'; const phoneAnswer=post('/session',offer).catch(e=>e);const cpaOffer=await Promise.race([post('/offer',null),phoneAnswer.then(v=>{if(v instanceof Error)throw v;return new Promise(()=>{})})]);
 await cpa.setRemoteDescription({type:'offer',sdp:cpaOffer});const tr=cpa.getTransceivers()[0];onlyOpus(tr);await tr.sender.replaceTrack(tone(720));tr.direction='sendrecv';
 await post('/answer',await local(cpa,await cpa.createAnswer()));const ans=await phoneAnswer;if(ans instanceof Error)throw ans;
 await phone.setRemoteDescription({type:'answer',sdp:ans});phase='connect';
 await until(()=>peers.every(p=>p.connectionState==='connected')&&channels.every(c=>c?.readyState==='open'),14000);const setupMs=+(performance.now()-began).toFixed(1);
 const stats=async p=>{const all=[...(await p.getStats()).values()];const r=all.find(s=>s.type==='inbound-rtp'&&s.kind==='audio')||{};const o=all.find(s=>s.type==='outbound-rtp'&&s.kind==='audio')||{};
 return {sent:o.packetsSent||0,received:r.packetsReceived||0,lost:r.packetsLost||0,jitter:r.jitter||0,buffer:r.jitterBufferDelay||0,emitted:r.jitterBufferEmittedCount||0,concealed:r.concealedSamples||0};};
 phase='measure';const start=performance.now(),base=await Promise.all(peers.map(stats));let end=base,prev=base,burstAt=start+1000;
 const j=[[],[]], stalls=[0,0], audible=[0,0], maxBuffered=[0,0];let samples=0;
 const timer=setInterval(()=>{emit(0,'fixture.request');emit(1)},100);
 try {while(performance.now()-start<duration){const t=performance.now();if(burst&&t>=burstAt){burstAt+=1500;for(let i=0;i<burst;i++){emit(0);emit(1)}};
 end=await Promise.all(peers.map(stats));for(let i=0;i<2;i++){j[i].push(1000*end[i].jitter);stalls[i]+=end[i].received===prev[i].received;maxBuffered[i]=Math.max(maxBuffered[i],channels[i].bufferedAmount);if(analyser[i]){analyser[i].getFloatTimeDomainData(sample[i]);audible[i]+=sample[i].some(v=>Math.abs(v)>.02)}};samples++;prev=end;await sleep(100)}}finally{clearInterval(timer)}
 await sleep(400);
 const legs=end.map((v,i)=>{const b=base[i],n=v.emitted-b.emitted;return {sent:v.sent-b.sent,received:v.received-b.received,lost:v.lost-b.lost,jitterMs:sum(j[i]),bufferMeanMs:n?+(1000*(v.buffer-b.buffer)/n).toFixed(2):null,concealed:v.concealed-b.concealed,stalls:stalls[i],audible:audible[i],samples}});
 await post('/result',{setupMs,states:states(),legs,eventOneWayMs:latency.map((a,i)=>({expected:expected[i],...sum(a)})),responseRttMs:sum(response),unanswered:request.size,maxBuffered});peers.forEach(p=>p.close());await ctx.close();
})().catch(e=>post('/result',{phase,states:states(),error:/^(timeout|\/[a-z]+:\d+)$/.test(e.message)?e.message:e.name}).catch(()=>{}));
</script>'''

def run(browser, relay, seconds, burst):
    ab, ba, out = [queue.Queue(1) for _ in range(3)]
    key, cpa = [os.urandom(32).hex() for _ in range(2)]
    with socket.socket() as s:
        s.bind(('127.0.0.1',0)); port=s.getsockname()[1]
    class H(BaseHTTPRequestHandler):
        def log_message(self,*args): pass
        def reply(self,n,b=b'',kind='application/json',headers=()):
            self.send_response(n);self.send_header('Content-Length',str(len(b)));self.send_header('Content-Type',kind)
            for k,v in headers:self.send_header(k,v)
            self.end_headers();self.wfile.write(b)
        def do_GET(self): self.reply(200,HTML.encode(),'text/html')
        def do_POST(self):
            try:
                n=int(self.headers['Content-Length'])
                if not 0<n<512000:return self.reply(413)
                b=json.loads(self.rfile.read(n))
                if self.path=='/v1/realtime/calls':
                    if self.headers.get('Authorization')!='Bearer '+cpa:return self.reply(401)
                    ab.put(b['sdp'],timeout=10);return self.reply(201,ba.get(timeout=13).encode(),'application/sdp',[('Location','/v1/realtime/calls/fixture')])
                if self.path=='/offer':return self.reply(200,json.dumps(ab.get(timeout=18)).encode())
                if self.path=='/answer':ba.put(b,timeout=2);return self.reply(200,b'null')
                if self.path=='/result':out.put(b,timeout=2);return self.reply(200,b'null')
                if self.path=='/session':
                    req=Request(f'http://127.0.0.1:{port}/v1/live/sessions',json.dumps({'transport':{'type':'webrtc','sdp':b}}).encode(),{'Authorization':'Bearer '+key,'Content-Type':'application/json'})
                    with urlopen(req,timeout=22) as r:return self.reply(200,json.dumps(json.load(r)['transport']['sdp']).encode())
                self.reply(404)
            except HTTPError as e:self.reply(e.code)
            except (OSError, ValueError, KeyError, queue.Empty, queue.Full):
                try:self.reply(502)
                except OSError:pass
    server=ThreadingHTTPServer(('127.0.0.1',0),H);threading.Thread(target=server.serve_forever,daemon=True).start()
    env={k:v for k,v in os.environ.items() if not k.startswith(('VOICE_','CPA_','RUST_LOG'))}
    env.update(VOICE_HOST='127.0.0.1',VOICE_PORT=str(port),CPA_ORIGIN=f'http://127.0.0.1:{server.server_port}',VOICE_BRIDGE_KEY=key,VOICE_CPA_KEY=cpa,RUST_LOG='voice_relay_webrtc=info')
    with tempfile.TemporaryDirectory() as profile,tempfile.TemporaryFile() as log:
        proc=subprocess.Popen([relay],env=env,stdout=log,stderr=subprocess.STDOUT);chrome=None
        try:
            for _ in range(80):
                if proc.poll() is not None:raise RuntimeError('relay exited')
                try:
                    with urlopen(f'http://127.0.0.1:{port}/healthz',timeout=.5) as r:
                        if r.status==200:break
                except OSError:time.sleep(.05)
            else:raise RuntimeError('health deadline')
            chrome=subprocess.Popen([browser,'--autoplay-policy=no-user-gesture-required','--disable-background-networking',f'--user-data-dir={profile}',f'http://127.0.0.1:{server.server_port}/?seconds={seconds}&burst={burst}'],stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
            deadline=time.monotonic()+40+seconds
            while time.monotonic()<deadline:
                try:metrics=out.get(timeout=.25);break
                except queue.Empty:
                    if chrome.poll() is not None:raise RuntimeError(f'Chromium exit {chrome.returncode}')
            else:raise RuntimeError('Chromium result deadline')
        finally:
            if chrome and chrome.poll() is None:chrome.terminate();chrome.wait(timeout=6)
            proc.terminate();proc.wait(timeout=8);server.shutdown();server.server_close()
        log.seek(0)
        aggregates=[s.split('VOICE-PROBE-AGG ',1)[1].strip() for line in log if 'VOICE-PROBE-AGG ' in (s:=line.decode(errors='replace'))]
        if aggregates: metrics['relayMetrics']=aggregates
    return metrics

if __name__=='__main__':
    p=argparse.ArgumentParser();p.add_argument('browser');p.add_argument('relays',nargs='+');p.add_argument('--seconds',type=int,default=10);p.add_argument('--burst',type=int,default=0);a=p.parse_args();ok=True
    for relay in a.relays:
        try:r=run(str(Path(a.browser).resolve()),str(Path(relay).resolve()),a.seconds,a.burst)
        except (RuntimeError,OSError,subprocess.TimeoutExpired) as e:r={'error':str(e)}
        print(json.dumps({'relay':relay,'burst':a.burst,**r}),flush=True)
        ok &= len(r.get('legs',[]))==2 and all(l['received']>20 and l['audible'] for l in r['legs']) and r.get('responseRttMs',{}).get('n',0)>5
    raise SystemExit(not ok)
