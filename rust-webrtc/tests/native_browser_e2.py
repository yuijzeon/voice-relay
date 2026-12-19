#!/usr/bin/env python3
"""Run native Chromium + synthetic speech sequentially through existing e2 listeners.
Only timing, counters and connection state leave the browser output; the managed
key stays on e2. SSH host key verification is mandatory. No route writes.
"""
import argparse, json, queue, subprocess, tempfile, threading, time
from pathlib import Path
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

JS=r'''<!doctype html><meta charset=utf-8><script>
const sleep=ms=>new Promise(r=>setTimeout(r,ms)); const post=(u,b)=>fetch(u,{method:'POST',body:JSON.stringify(b)});
const state=()=>[pc.connectionState,pc.iceConnectionState,pc.iceGatheringState];
const until=async(f,ms)=>{const t=performance.now()+ms;while(!f()){if(performance.now()>t)throw Error('deadline');await sleep(20)}};
let phase='init';const pc=new RTCPeerConnection({iceServers:[]});
(async()=>{
 const ctx=new AudioContext({sampleRate:48000});await ctx.resume();const wav=await ctx.decodeAudioData(await(await fetch('/speech')).arrayBuffer());
 const dest=ctx.createMediaStreamDestination(), constant=ctx.createConstantSource();constant.offset.value=0;constant.connect(dest);constant.start();
 const t=pc.addTransceiver(dest.stream.getAudioTracks()[0]);t.setCodecPreferences(RTCRtpSender.getCapabilities('audio').codecs.filter(c=>c.mimeType==='audio/opus'));
 let liveAnalyser, remoteAudio;pc.ontrack=e=>{const stream=new MediaStream([e.track]);remoteAudio=new Audio();remoteAudio.srcObject=stream;remoteAudio.volume=.1;remoteAudio.play().catch(()=>{});liveAnalyser=ctx.createAnalyser();const gain=ctx.createGain();gain.gain.value=0;ctx.createMediaStreamSource(stream).connect(liveAnalyser).connect(gain).connect(ctx.destination);};
 const dc=pc.createDataChannel('oai-events'), seen={}, turns=[];let opened=0, lastStart=0, lastAudible=0; const stamp=()=>Math.round(performance.now());
 dc.onmessage=e=>{let o;try{o=JSON.parse(e.data)}catch{return};const k=o.type;if(typeof k!=='string')return;
 const keys=['session.created','session.updated','session.update','input_audio_buffer.speech_started','input_audio_buffer.speech_stopped','session.input_transcript.delta','session.output_transcript.delta','response.created','response.done','response.audio.done','response.output_audio.done','response.output_audio.delta','response.audio.delta','error','session.delegation.created'];
 const tag=keys.includes(k)?k:'other';const row=seen[tag]??={n:0,firstMs:stamp()-opened};row.n++;
 if(turns.length&&keys.includes(k)){const turn=turns.at(-1);if(!(tag in turn.events))turn.events[tag]=stamp()-lastStart;}
 };
 function play(){const source=ctx.createBufferSource();source.buffer=wav;source.connect(dest); lastStart=stamp();turns.push({atMs:lastStart-opened,speechMs:Math.round(wav.duration*1000),events:{},audibleMs:null});source.start();}
 const start=stamp();phase='gather';await pc.setLocalDescription(await pc.createOffer());await until(()=>pc.iceGatheringState==='complete',8000);
 phase='signal';const r=await post('/signal',pc.localDescription.sdp);if(!r.ok)throw Error('HTTP '+r.status);const answer=(await r.json()).transport.sdp;
 await pc.setRemoteDescription({type:'answer',sdp:answer});phase='connect';await until(()=>pc.connectionState==='connected'&&dc.readyState==='open',18000);opened=stamp();
 const seconds=+new URL(location.href).searchParams.get('seconds');let counts=0;const buf=new Float32Array(2048), jit=[], buffer=[], windows=[];let initial=null,last=null;
 phase='measure';while(stamp()-opened<seconds*1000){
  const elapsed=stamp()-opened;if([3000,24000,45000][turns.length]<=elapsed)play();
  const a=[...(await pc.getStats()).values()];const rt=a.find(s=>s.type==='inbound-rtp'&&s.kind==='audio')||{},ot=a.find(s=>s.type==='outbound-rtp'&&s.kind==='audio')||{};const t=a.find(s=>s.type==='transport'&&s.selectedCandidatePairId);const pair=t&&a.find(s=>s.id===t.selectedCandidatePairId);
  const cur={ms:elapsed,tx:ot.packetsSent||0,rx:rt.packetsReceived||0,lost:rt.packetsLost||0,jb:rt.jitterBufferDelay||0,em:rt.jitterBufferEmittedCount||0,concealed:rt.concealedSamples||0,netRttMs:pair?.currentRoundTripTime!==undefined?1000*pair.currentRoundTripTime:null};initial??=cur;last=cur;
  if(rt.jitter!==undefined)jit.push(1000*rt.jitter);if(counts++%10===0)windows.push([elapsed,cur.tx,cur.rx]);
  if(liveAnalyser){liveAnalyser.getFloatTimeDomainData(buf);if(buf.some(v=>Math.abs(v)>.025)){if(turns.length&&stamp()-lastAudible>1400&&turns.at(-1).audibleMs===null)turns.at(-1).audibleMs=stamp()-lastStart;lastAudible=stamp();}};
  if(dc.readyState!=='open')break;await sleep(100);
 }
 jit.sort((a,b)=>a-b);const emitted=last.em-initial.em; const metrics={setupMs:opened-start,state:state(),channel:dc.readyState,durationMs:last.ms,tx:last.tx-initial.tx,rx:last.rx-initial.rx,lost:last.lost-initial.lost,jitterP95Ms:jit.length?jit[Math.ceil(.95*jit.length)-1]:null,meanJitterBufferMs:emitted?1000*(last.jb-initial.jb)/emitted:null,concealed:last.concealed-initial.concealed,networkRttMs:last.netRttMs,windows,seen,turns};
 if(dc.readyState==='open')dc.send(JSON.stringify({type:'session.close'}));await post('/result',metrics);pc.close();await ctx.close();
})().catch(e=>post('/result',{phase,state:state(),error:/^(deadline|HTTP \d+)$/.test(e.message)?e.message:e.name}).catch(()=>{}));
</script>'''

REMOTE='''import json, sys, urllib.request, urllib.error
from pathlib import Path
port, pid = sys.argv[1:3]
try:
    env=dict(e.split(b'=',1) for e in Path('/proc/'+pid+'/environ').read_bytes().split(b'\\0') if b'=' in e)
    key=(Path(env[b'CREDENTIALS_DIRECTORY'].decode())/'bridge_key').read_text().strip()
    req=urllib.request.Request('http://127.0.0.1:'+port+'/v1/live/sessions',data=sys.stdin.buffer.read(),headers={'Authorization':'Bearer '+key,'Content-Type':'application/json'})
    with urllib.request.urlopen(req,timeout=26) as r:
        obj=json.load(r)
        sys.stdout.write(json.dumps({'transport':{'sdp':obj['transport']['sdp']}}))
except urllib.error.HTTPError as err:
    sys.exit({401:11,400:12,502:13,503:14}.get(err.code,10))
except Exception:
    sys.exit(19)
'''

def run(args, port, unit):
    import shlex
    if not port.isdecimal() or not unit.replace('-','').isalnum():raise ValueError('invalid listener')
    ssh=[args.ssh,'-o','BatchMode=yes','-o','StrictHostKeyChecking=yes','-o','ConnectTimeout=6',args.host]
    pid=subprocess.run(ssh+[f'systemctl show -p MainPID --value {unit}.service'],capture_output=True,text=True,timeout=10).stdout.strip()
    if not pid.isdecimal() or int(pid)<=1:return {'error':'no PID'}
    remote=shlex.join(['sudo','-n','python3','-c',REMOTE,port,pid]);out=queue.Queue(1);speech=Path(args.wav).read_bytes()
    class H(BaseHTTPRequestHandler):
        def log_message(self,*a):pass
        def reply(self,n,b=b'',kind='application/json'):
            self.send_response(n);self.send_header('Content-Length',str(len(b)));self.send_header('Content-Type',kind);self.end_headers();self.wfile.write(b)
        def do_GET(self):
            if self.path=='/speech':self.reply(200,speech,'audio/wav')
            else:self.reply(200,JS.encode(),'text/html')
        def do_POST(self):
            try:
                n=int(self.headers['Content-Length']);
                if not 0<n<512000:return self.reply(413)
                b=json.loads(self.rfile.read(n))
                if self.path=='/signal':
                    res=subprocess.run(ssh+[remote],input=json.dumps({'transport':{'type':'webrtc','sdp':b}}).encode(),capture_output=True,timeout=35)
                    if res.returncode:return self.reply(520+min(res.returncode,79))
                    return self.reply(200,res.stdout)
                if self.path=='/result':out.put(b,timeout=2);return self.reply(200,b'null')
                return self.reply(404)
            except Exception:
                try:self.reply(502)
                except OSError:pass
    server=ThreadingHTTPServer(('127.0.0.1',0),H);threading.Thread(target=server.serve_forever,daemon=True).start()
    with tempfile.TemporaryDirectory() as prof:
        browser=subprocess.Popen([args.browser,'--autoplay-policy=no-user-gesture-required','--disable-background-networking',f'--user-data-dir={prof}',f'http://127.0.0.1:{server.server_port}/?seconds={args.seconds}'],stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
        try:
            limit=time.monotonic()+args.seconds+70
            while time.monotonic()<limit:
                try:return out.get(timeout=.25)
                except queue.Empty:
                    if browser.poll() is not None:return {'error':'browser exit','code':browser.returncode}
            return {'error':'browser timeout'}
        finally:
            if browser.poll() is None:browser.terminate();browser.wait(timeout=8)
            server.shutdown();server.server_close()

if __name__=='__main__':
    p=argparse.ArgumentParser();p.add_argument('browser');p.add_argument('wav');p.add_argument('host');p.add_argument('listeners',nargs='+');p.add_argument('--ssh',default='/mnt/c/Program Files/Git/usr/bin/ssh.exe');p.add_argument('--seconds',type=int,default=70);a=p.parse_args()
    ok=True
    for listener in a.listeners:
        port,unit=listener.split(':',1);r=run(a,port,unit);print(json.dumps({'port':port,**r}),flush=True)
        rate=r.get('rx',0)/max(r.get('durationMs',1)/1000,1)
        windows=r.get('windows',[]); start=0; longest=0
        for i in range(1,len(windows)):
            if windows[i][2]!=windows[i-1][2]:start=i
            longest=max(longest,windows[i][0]-windows[start][0])
        passed=r.get('tx',0)>100 and r.get('channel')=='open' and rate>=40 and longest<2900 and all(t['audibleMs'] is not None for t in r.get('turns',[]))
        print(json.dumps({'port':port,'gate':'PASS' if passed else 'FAIL','rxPerSecond':round(rate,2),'longestSampledRxStallMs':longest}),flush=True)
        ok &= passed
    raise SystemExit(not ok)
