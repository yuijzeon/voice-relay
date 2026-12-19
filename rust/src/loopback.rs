//! Loopback integration harness: a real client peer, a real CPA mock peer and
//! the Rust relay, all over real UDP on 127.0.0.1.
//!
//! Verifies:
//!   * bidirectional RTP forwarding with byte-identical Opus payloads
//!     (PT, seq, timestamp, marker preserved),
//!   * the "oai-events" data channel bridge with wire translation,
//!   * the HTTP signalling parity path against a mock CPA.

use std::io::Write;
use std::net::{ToSocketAddrs, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use str0m::channel::ChannelId;
use str0m::media::{Direction, MediaKind, Mid};
use str0m::net::{DatagramRecv, Protocol, Receive};
use str0m::rtp::{RtpWrite, SeqNo};
use str0m::change::{SdpAnswer, SdpOffer, SdpPendingOffer};
use str0m::{Candidate, Event, Input, Output, Rtc};

use crate::relay::{Exchange, RelaySession};
use crate::server::{RelayError, Server};

pub struct Report {
    pub checks: Vec<(String, bool, String)>,
}

impl Report {
    fn new() -> Report {
        Report { checks: Vec::new() }
    }
    fn record(&mut self, name: &str, ok: bool, detail: impl Into<String>) {
        self.checks.push((name.to_string(), ok, detail.into()));
    }
    pub fn all_ok(&self) -> bool {
        self.checks.iter().all(|(_, ok, _)| *ok)
    }
    pub fn print(&self) {
        for (name, ok, detail) in &self.checks {
            println!("[{}] {name}: {detail}", if *ok { "PASS" } else { "FAIL" });
        }
    }
}

// ---------------------------------------------------------------------------
// A str0m peer (client or CPA mock) driven manually from this thread.
// ---------------------------------------------------------------------------

pub struct Peer {
    pub name: String,
    pub rtc: Rtc,
    pub sock: UdpSocket,
    pub mid: Option<Mid>,
    pub channel_id: Option<ChannelId>,
    pending: Option<SdpPendingOffer>,
    pub rtp_received: Vec<RtpRecord>,
    pub text_received: Vec<serde_json::Value>,
    pub connected: bool,
}

#[derive(Debug, Clone)]
pub struct RtpRecord {
    pub payload: Vec<u8>,
    pub seq: u64,
    pub time: u32,
    pub pt: u8,
    pub marker: bool,
}

impl Peer {
    pub fn new() -> Peer {
        let now = Instant::now();
        let sock = UdpSocket::bind("127.0.0.1:0").expect("bind peer");
        let mut rtc = Rtc::builder().set_rtp_mode(true).build(now);
        let local = sock.local_addr().unwrap();
        rtc.add_local_candidate(Candidate::host(local, "udp").unwrap());
        Peer {
            name: String::new(),
            rtc,
            sock,
            mid: None,
            channel_id: None,
            pending: None,
            rtp_received: Vec::new(),
            text_received: Vec::new(),
            connected: false,
        }
    }

    /// Create the SDP offer (opus audio + "oai-events" channel).
    pub fn create_offer(&mut self) -> String {
        if std::env::var("VR_TRACE").is_ok() {
            eprintln!("[peer socks] {} creating offer", self.sock.local_addr().unwrap());
        }
        let mut change = self.rtc.sdp_api();
        let mid = change.add_media(MediaKind::Audio, Direction::SendRecv, None, None, None);
        let channel_id = change.add_channel("oai-events".to_string());
        self.mid = Some(mid);
        self.channel_id = Some(channel_id);
        let (offer, pending) = change.apply().expect("apply");
        self.pending = Some(pending);
        offer.to_sdp_string()
    }

    /// Accept an incoming offer (acts as answerer, e.g. the CPA mock).
    pub fn accept_offer(&mut self, offer_sdp: &str) -> Result<String, String> {
        let offer = SdpOffer::from_sdp_string(offer_sdp).map_err(|e| e.to_string())?;
        let answer = self
            .rtc
            .sdp_api()
            .accept_offer(offer)
            .map_err(|e| e.to_string())?;
        Ok(answer.to_sdp_string())
    }

    pub fn accept_answer(&mut self, answer_sdp: &str) -> Result<(), String> {
        let pending = self.pending.take().ok_or("no pending offer")?;
        let answer = SdpAnswer::from_sdp_string(answer_sdp).map_err(|e| e.to_string())?;
        self.rtc
            .sdp_api()
            .accept_answer(pending, answer)
            .map_err(|e| e.to_string())
    }

    /// Pump socket + outputs; collect events into rtp_received/text_received.
    pub fn pump(&mut self) {
        self.sock.set_nonblocking(true).ok();
        let local = self.sock.local_addr().unwrap();
        let trace_rx = std::env::var("VR_TRACE").is_ok();
        let trace = std::env::var("VR_TRACE").is_ok();
        let mut guard = 0u32;
        // str0m rtp_mode holds at most one pending RtpPacket between handle_input
        // and poll_output: session.rs keeps `pending_packet` as a single slot that
        // the next received packet overwrites. Feeding a whole burst of datagrams
        // before draining outputs therefore silently drops every RTP packet but
        // the last one per burst. Feed exactly one datagram, drain outputs, repeat.
        loop {
            let mut fed = false;
            let mut buf = [0u8; 2048];
            match self.sock.recv_from(&mut buf) {
                Ok((n, src)) => {
                    if trace_rx {
                        let head: String = buf[..n.min(20)].iter().map(|b| format!("{b:02x}")).collect();
                        eprintln!("[peer {} rx] {} bytes from {src} head={head}", self.name, n);
                    }
                    let input = Input::Receive(
                        Instant::now(),
                        Receive {
                            proto: Protocol::Udp,
                            source: src,
                            destination: local,
                            contents: DatagramRecv::try_from(&buf[..n]).unwrap(),
                        },
                    );
                    let _ = self.rtc.handle_input(input);
                    fed = true;
                }
                Err(_) => {}
            }
            // Drain outputs until nothing more is ready or a future timeout is scheduled.
            loop {
                let scheduled;
                loop {
                    match self.rtc.poll_output() {
                        Ok(Output::Timeout(t)) => {
                            scheduled = Some(t);
                            break;
                        }
                        Ok(Output::Transmit(t)) => {
                            if trace {
                                let c: &[u8] = &t.contents[..];
                                let head: String = c[..c.len().min(20)].iter().map(|b| format!("{b:02x}")).collect();
                                eprintln!("[peer {} tx] {} bytes -> {} head={head}", self.name, c.len(), t.destination);
                            }
                            let _ = self.sock.send_to(&t.contents[..], t.destination);
                        }
                        Ok(Output::Event(ev)) => match ev {
                            Event::Connected => self.connected = true,
                            Event::MediaAdded(m) if m.kind == MediaKind::Audio => self.mid = Some(m.mid),
                            Event::ChannelOpen(id, label) if label == "oai-events" => {
                                self.channel_id = Some(id);
                            }
                            Event::RtpPacket(p) => self.rtp_received.push(RtpRecord {
                                payload: p.payload.to_vec(),
                                seq: *p.seq_no,
                                time: p.time.numer() as u32,
                                pt: *p.header.payload_type,
                                marker: p.header.marker,
                            }),
                            Event::ChannelData(d) => {
                                if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&d.data) {
                                    self.text_received.push(v);
                                }
                            }
                            ref e if trace => {
                                eprintln!("[peer trace] {e:?}");
                            }
                            _ => {}
                        },
                        Err(_) => {
                            scheduled = None;
                            break;
                        }
                    }
                    guard += 1;
                    if guard > 100_000 {
                        return;
                    }
                }
                match scheduled {
                    Some(t) if t > Instant::now() => break,
                    Some(_) => {
                        let _ = self.rtc.handle_input(Input::Timeout(Instant::now()));
                        guard += 1;
                        if guard > 100_000 {
                            return;
                        }
                    }
                    None => break,
                }
            }
            if !fed {
                return;
            }
        }
    }

    /// Send one RTP packet on the declared tx stream.
    pub fn send_rtp(&mut self, seq: u16, time: u32, marker: bool, payload: Vec<u8>) {
        let now = Instant::now();
        let w = RtpWrite::new(
            self.opus_pt(),
            SeqNo::from(seq as u64),
            time,
            now,
            payload.into_boxed_slice(),
        )
        .marker(marker);
        let mid = self.mid.expect("no negotiated audio");
        if let Some(st) = self.rtc.direct_api().stream_tx_by_mid(mid, None) {
            st.write_rtp(w);
            self.rtc.handle_input(Input::Timeout(now)).expect("drive queued RTP");
        }
    }


    pub fn send_text(&mut self, json: &serde_json::Value) -> Result<(), String> {
        let cid = self.channel_id.expect("no offer created");
        let mut chan = self.rtc.channel(cid).ok_or("channel unavailable")?;
        let s = serde_json::to_string(json).unwrap();
        chan.write(false, s.as_bytes()).map_err(|e| e.to_string())?;
        Ok(())
    }

    fn opus_pt(&self) -> str0m::media::Pt {
        use str0m::format::Codec;
        self.rtc
            .codec_config()
            .find(|p| p.spec().codec == Codec::Opus)
            .map(|p| p.pt())
            .expect("opus not configured")
    }
}

// ---------------------------------------------------------------------------
// The full media loopback scenario.
// ---------------------------------------------------------------------------



pub fn run_media_loopback() -> Report {
    str0m::crypto::from_feature_flags().install_process_default();
    let mut report = Report::new();

    let mut client = Peer::new();
    let mut cpa = Peer::new();
    let client_offer = client.create_offer();

    // Relay with an exchange that answers via the CPA mock peer.
    let mut relay = RelaySession::new("127.0.0.1").expect("relay session");
    // Live handle to the relay's UDP send-failure counters: shared with the
    // relay thread so the report can assert a healthy session produced none.
    let send_fail = relay.udp_send_fail_stats();
    let exchange: Exchange<'_> = Box::new(|local_offer: String| -> Result<(String, String), crate::relay::RelayError> {
        cpa.accept_offer(&local_offer)
            .map(|ans| (ans, "loopback-session-1".to_string()))
            .map_err(crate::relay::RelayError::from)
    });

    let (answer, session_id) = match relay.open(&client_offer, exchange) {
        Ok(v) => v,
        Err(e) => {
            report.record("sdp-exchange", false, e.to_string());
            report.print();
            return report;
        }
    };
    report.record(
        "sdp-exchange",
        session_id == "loopback-session-1" && answer.starts_with("v=0"),
        format!(
            "session_id={session_id}, answer starts v=0={}",
            answer.starts_with("v=0")
        ),
    );

    // Client accepts the relay's answer.
    if let Err(e) = client.accept_answer(&answer) {
        eprintln!("=== client offer ===\n{client_offer}");
        eprintln!("=== relay answer ===\n{answer}");
        report.record("client-accept-answer", false, e);
        report.print();
        return report;
    }

    // Run the relay on a background thread.
    std::thread::spawn(move || {
        relay.run(Duration::from_secs(20), Duration::from_secs(90));
    });

    // Wait for both peers to connect.
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline && !(client.connected && cpa.connected) {
        client.pump();
        cpa.pump();
        std::thread::sleep(Duration::from_millis(5));
    }
    report.record(
        "ice-dtls-connected",
        client.connected && cpa.connected,
        format!("client={} cpa={}", client.connected, cpa.connected),
    );
    if !(client.connected && cpa.connected) {
        report.print();
        return report;
    }

    // ---- RTP: both directions concurrently at the same audio cadence ----
    let n = 20usize;
    let base_time = 480_000u32;
    let client_pt = client.opus_pt_as_u8();
    let cpa_pt = cpa.opus_pt_as_u8();
    for i in 0..n {
        client.send_rtp(
            (1000 + i) as u16,
            base_time + (i as u32) * 960,
            i == 5, // marker on one packet
            deterministic_payload(i),
        );
        cpa.send_rtp(
            (2000 + i) as u16,
            960_000 + (i as u32) * 960,
            i == 7,
            deterministic_payload(100 + i),
        );
        client.pump();
        cpa.pump();
        std::thread::sleep(Duration::from_millis(20));
    }
    let sent: Vec<RtpRecord> = (0..n)
        .map(|i| RtpRecord {
            payload: deterministic_payload(i),
            seq: 1000 + i as u64,
            time: base_time + (i as u32) * 960,
            pt: client_pt,
            marker: i == 5,
        })
        .collect();

    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && (cpa.rtp_received.len() < n || client.rtp_received.len() < n) {
        client.pump();
        cpa.pump();
        std::thread::sleep(Duration::from_millis(5));
    }
    report.record(
        "rtp-client-to-cpa-count",
        cpa.rtp_received.len() >= n,
        format!("received {}/{}", cpa.rtp_received.len(), n),
    );
    report_rtp_parity(&mut report, "rtp-client-to-cpa", &sent, &cpa.rtp_received);


    let sent_back: Vec<RtpRecord> = (0..n)
        .map(|i| RtpRecord {
            payload: deterministic_payload(100 + i),
            seq: 2000 + i as u64,
            time: 960_000 + (i as u32) * 960,
            pt: cpa_pt,
            marker: i == 7,
        })
        .collect();

    report.record(
        "rtp-cpa-to-client-count",
        client.rtp_received.len() >= n,
        format!("received {}/{}", client.rtp_received.len(), n),
    );
    report_rtp_parity(&mut report, "rtp-cpa-to-client", &sent_back, &client.rtp_received);

    // ---- Text: client -> CPA (mute rename) -----------------------------
    let _ = client.send_text(&serde_json::json!({
        "type": "session.input_audio.mute",
        "extra": "keep-me"
    }));
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut found_pause = false;
    while Instant::now() < deadline && !found_pause {
        client.pump();
        cpa.pump();
        found_pause = cpa
            .text_received
            .iter()
            .any(|v| v["type"] == "input_audio.pause" && v["extra"] == "keep-me");
        std::thread::sleep(Duration::from_millis(5));
    }
    report.record(
        "text-client-to-cpa-mute-rename",
        found_pause,
        if found_pause {
            "input_audio.pause observed with fields preserved".into()
        } else {
            format!("events seen: {:?}", cpa.text_received)
        },
    );

    // ---- Text: client -> CPA (chunked append through relay) ------------
    let long = "語".repeat(600); // 1800 bytes -> 4 chunks of <=500 bytes
    let _ = client.send_text(&serde_json::json!({
        "type": "session.commentary.append",
        "content": long,
        "event_id": "ev9"
    }));
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut chunks: Vec<serde_json::Value> = Vec::new();
    while Instant::now() < deadline && chunks.len() < 4 {
        client.pump();
        cpa.pump();
        chunks = cpa
            .text_received
            .iter()
            .filter(|v| v["type"] == "session.context.append")
            .cloned()
            .collect();
        std::thread::sleep(Duration::from_millis(5));
    }
    let chunk_ok = chunks.len() == 4
        && chunks[0]["channel"] == "speakable"
        && chunks[0]["event_id"] == "ev9"
        && chunks[3]["event_id"] == "ev9_3"
        && chunks
            .iter()
            .all(|c| c["content"][0]["text"].as_str().unwrap().len() <= 500);
    report.record(
        "text-append-chunking-through-relay",
        chunk_ok,
        format!(
            "{} chunks, first event_id={}",
            chunks.len(),
            chunks
                .first()
                .map(|c| c["event_id"].to_string())
                .unwrap_or_default()
        ),
    );

    // ---- Text: CPA -> client (transcript decode) ------------------------
    let _ = cpa.send_text(&serde_json::json!({
        "type": "output_transcript.added",
        "item": { "text": "你好世界" },
        "start_ms": 5,
        "end_ms": 15
    }));
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut found_delta = false;
    while Instant::now() < deadline && !found_delta {
        cpa.pump();
        client.pump();
        found_delta = client.text_received.iter().any(|v| {
            v["type"] == "session.output_transcript.delta"
                && v["delta"] == "你好世界"
                && v["start_ms"] == 5
                && v["end_ms"] == 15
        });
        std::thread::sleep(Duration::from_millis(5));
    }
    report.record(
        "text-cpa-to-client-transcript-decode",
        found_delta,
        if found_delta {
            "session.output_transcript.delta observed".into()
        } else {
            format!("events seen: {:?}", client.text_received)
        },
    );

    // ---- Text: CPA -> client (delegation decode) -------------------------
    let _ = cpa.send_text(&serde_json::json!({
        "type": "delegation.created",
        "item": { "id": "d1", "type": "delegation", "target": "client" }
    }));
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut found_delegation = false;
    while Instant::now() < deadline && !found_delegation {
        cpa.pump();
        client.pump();
        found_delegation = client.text_received.iter().any(|v| {
            v["type"] == "session.delegation.created"
                && v["delegation"]["id"] == "d1"
                && v["delegation"]["target"] == "client"
        });
        std::thread::sleep(Duration::from_millis(5));
    }
    report.record(
        "text-cpa-to-client-delegation-decode",
        found_delegation,
        if found_delegation {
            "session.delegation.created observed".to_string()
        } else {
            "not observed".into()
        },
    );

    // ---- Regression: a healthy session records no UDP send failures ------
    let (fail_down, fail_up) = send_fail.snapshot();
    report.record(
        "udp-send-failures-zero",
        fail_down == 0 && fail_up == 0,
        format!("udp send failures: down={fail_down} up={fail_up}"),
    );

    report.print();
    report
}

impl Peer {
    fn opus_pt_as_u8(&self) -> u8 {
        use str0m::format::Codec;
        self.rtc
            .codec_config()
            .find(|p| p.spec().codec == Codec::Opus)
            .map(|p| *p.pt())
            .unwrap_or(111)
    }
}

fn report_rtp_parity(report: &mut Report, name: &str, sent: &[RtpRecord], received: &[RtpRecord]) {
    let mut mismatches = Vec::new();
    for s in sent {
        match received.iter().find(|r| r.seq == s.seq) {
            None => mismatches.push(format!("seq {} missing", s.seq)),
            Some(r) => {
                if r.payload != s.payload {
                    mismatches.push(format!("seq {} payload differs", s.seq));
                }
                if r.time != s.time {
                    mismatches.push(format!("seq {} time {} != {}", s.seq, r.time, s.time));
                }
                if r.pt != s.pt {
                    mismatches.push(format!("seq {} pt {} != {}", s.seq, r.pt, s.pt));
                }
                if r.marker != s.marker {
                    mismatches.push(format!("seq {} marker differs", s.seq));
                }
            }
        }
    }
    let ok = mismatches.is_empty();
    report.record(
        &format!("{name}-parity"),
        ok,
        if ok {
            format!(
                "{} packets: payload/pt/seq/timestamp/marker identical",
                sent.len()
            )
        } else {
            format!(
                "{} mismatches: {}",
                mismatches.len(),
                mismatches.join("; ")
            )
        },
    );
}

fn deterministic_payload(i: usize) -> Vec<u8> {
    // 160 bytes of deterministic pseudo-random data (opus-sized frame).
    let mut v = Vec::with_capacity(160);
    let mut state = (i as u32).wrapping_mul(2654435761) ^ 0x5EED_D00D;
    for _ in 0..160 {
        state = state.wrapping_mul(1664525).wrapping_add(1013904223);
        v.push((state >> 16) as u8);
    }
    v
}

// ---------------------------------------------------------------------------
// HTTP parity against a mock CPA server.
// ---------------------------------------------------------------------------

pub struct CapturedRequest {
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

pub struct MockResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

pub struct MockCpa {
    pub addr: String,
    pub requests: Arc<Mutex<Vec<CapturedRequest>>>,
    stop: Arc<AtomicBool>,
}

impl MockCpa {
    /// Start a mock CPA on an ephemeral port. `responder` decides the reply.
    pub fn start(responder: impl Fn(&CapturedRequest) -> MockResponse + Send + 'static) -> MockCpa {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let requests: Arc<Mutex<Vec<CapturedRequest>>> = Arc::new(Mutex::new(Vec::new()));
        let responder = Arc::new(Mutex::new(responder));
        let stop = Arc::new(AtomicBool::new(true));
        let reqs = requests.clone();
        let stop2 = stop.clone();
        std::thread::spawn(move || {
            listener.set_nonblocking(true).expect("nonblocking listener");
            while stop2.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let reqs2 = reqs.clone();
                        let resp2 = responder.clone();
                        std::thread::spawn(move || {
                            if let Ok(cr) = read_http_request(&mut stream) {
                                let r = resp2.lock().unwrap()(&cr);
                                let mut out = format!("HTTP/1.1 {} X\r\n", r.status);
                                for (k, v) in &r.headers {
                                    out.push_str(&format!("{k}: {v}\r\n"));
                                }
                                out.push_str(&format!(
                                    "Content-Length: {}\r\nConnection: close\r\n\r\n",
                                    r.body.len()
                                ));
                                let _ = stream.write_all(out.as_bytes());
                                let _ = stream.write_all(r.body.as_bytes());
                                let _ = stream.flush();
                                reqs2.lock().unwrap().push(cr);
                            }
                        });
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(5)),
                }
            }
        });
        MockCpa {
            addr,
            requests,
            stop,
        }
    }
}

fn read_http_request(stream: &mut std::net::TcpStream) -> std::io::Result<CapturedRequest> {
    use std::io::Read;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut buf = Vec::new();
    let mut b = [0u8; 1];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        stream.read_exact(&mut b)?;
        buf.push(b[0]);
        if buf.len() > 256 * 1024 {
            break;
        }
    }
    let split = buf
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, "no end of headers")
        })?;
    let head = String::from_utf8_lossy(&buf[..split]).to_string();
    let mut lines = head.lines();
    let _request_line = lines.next().unwrap_or("");
    let mut p = _request_line.split_whitespace();
    let _method = p.next().unwrap_or("");
    let path = p.next().unwrap_or("").to_string();
    let mut headers = Vec::new();
    let mut content_length = 0usize;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            if k.eq_ignore_ascii_case("content-length") {
                content_length = v.trim().parse().unwrap_or(0);
            }
            headers.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    let mut body = vec![0u8; content_length];
    if content_length > 0 {
        stream.read_exact(&mut body)?;
    }
    Ok(CapturedRequest {
        path,
        headers,
        body: String::from_utf8_lossy(&body).to_string(),
    })
}

/// HTTP parity scenario: spin up the Rust server + mock CPA and exercise the
/// contract end to end.
pub fn run_http_parity() -> Report {
    let mut report = Report::new();

    // Real answerer Rtc used by the mock CPA to answer relay offers.
    let answerer = Arc::new(Mutex::new(Peer::new()));
    let answerer2 = answerer.clone();
    std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(60);
        while Instant::now() < deadline {
            answerer2.lock().unwrap().pump();
            std::thread::sleep(Duration::from_millis(5));
        }
    });

    // Mock CPA that answers with a real SDP and a Location header.
    let mock = MockCpa::start({
        let answerer = answerer.clone();
        move |_cr: &CapturedRequest| {
            // Find the offer SDP inside the request body and answer it for real.
            let offer = serde_json::from_str::<serde_json::Value>(&_cr.body)
                .ok()
                .and_then(|v| v["sdp"].as_str().map(|s| s.to_string()))
                .unwrap_or_default();
            let fallback = "v=0\r\no=- 0 0 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\n".to_string();
            let answer = {
                let mut a = answerer.lock().unwrap();
                a.accept_offer(&offer).unwrap_or(fallback)
            };
            MockResponse {
                status: 201,
                headers: vec![(
                    "Location".to_string(),
                    "/v1/realtime/calls/mock-session-77".to_string(),
                )],
                body: answer,
            }
        }
    });

    let cpa_target = format!("http://{}/v1/realtime/calls", mock.addr);

    // Server with a real relay whose upstream is the mock CPA.
    let relay_fn: crate::server::RelayFunc = Arc::new(
        move |client_offer: String, mut exchange: Exchange<'_>| -> Result<(String, String), RelayError> {
            let mut relay_session = RelaySession::new("127.0.0.1")?;
            let result = relay_session.open(&client_offer, exchange)?;
            std::thread::spawn(move || {
                relay_session.run(Duration::from_secs(5), Duration::from_secs(10));
            });
            Ok(result)
        },
    );

    let server = Server::new(
        "test-bridge-key",
        "test-cpa-key",
        &format!("http://{}", mock.addr),
        Some(relay_fn),
    );
    let server_addr = bind_and_serve(server);

    // --- Case 1: happy path with relay -> protocol "live" ---
    let client_offer = {
        let mut p = Peer::new();
        p.create_offer()
    };
    let body = serde_json::json!({
        "transport": { "type": "webrtc", "sdp": client_offer },
        "session": {
            "instructions": "be brief",
            "audio": { "output": { "voice": "maple" } }
        }
    });
    let (status, resp, _) = http_post(&server_addr, "Bearer test-bridge-key", &body);
    let ok = status == 200
        && resp["session"]["id"] == "mock-session-77"
        && resp["transport"]["sdp"].as_str().unwrap_or("").starts_with("v=0")
        && resp["protocol"] == "live";
    report.record(
        "http-live-session-happy-path",
        ok,
        format!(
            "status={status} id={} protocol={}",
            resp["session"]["id"], resp["protocol"]
        ),
    );

    // Verify the upstream request carried the right headers/body.
    let reqs = mock.requests.lock().unwrap();
    let up = reqs.last();
    let header_ok = up.map_or(false, |r| {
        r.path == "/v1/realtime/calls"
            && r.headers
                .iter()
                .any(|(k, v)| k.eq_ignore_ascii_case("openai-alpha") && v == "quicksilver=v2")
            && r.headers
                .iter()
                .any(|(k, v)| k.eq_ignore_ascii_case("session-id") && !v.is_empty())
            && r.headers
                .iter()
                .any(|(k, v)| k.eq_ignore_ascii_case("thread-id") && !v.is_empty())
            && r.headers
                .iter()
                .any(|(k, v)| k.eq_ignore_ascii_case("x-session-id") && !v.is_empty())
            && r.headers.iter().any(
                |(k, v)| k.eq_ignore_ascii_case("authorization") && v == "Bearer test-cpa-key",
            )
    });
    let body_ok = up.map_or(false, |r| {
        let v: serde_json::Value = serde_json::from_str(&r.body).unwrap_or_default();
        v["session"]["model"] == "gpt-live-1.1-codex"
            && v["session"]["delegation"]["type"] == "client"
            && v["session"]["instructions"] == "be brief"
            && v["session"]["audio"]["output"]["voice"] == "maple"
            && v["sdp"].as_str().unwrap_or("").starts_with("v=0")
    });
    report.record(
        "http-upstream-request-headers-and-body",
        header_ok && body_ok,
        format!("headers_ok={header_ok} body_ok={body_ok}"),
    );
    drop(reqs);

    // --- Case 2: bad auth -> 401 ---
    let (status, resp, _) = http_post(&server_addr, "Bearer wrong", &body);
    report.record(
        "http-bad-auth-401",
        status == 401 && resp["error"] == "invalid bridge credential",
        format!("status={status}"),
    );

    // --- Case 3: malformed JSON -> 400 ---
    let (status, resp, _) = http_post_raw(&server_addr, "Bearer test-bridge-key", b"{not json");
    report.record(
        "http-malformed-json-400",
        status == 400 && resp["error"] == "invalid WebRTC session offer",
        format!("status={status}"),
    );

    // --- Case 4: unknown path -> 404 ---
    let (status, resp, _) = http_get(&format!("{server_addr}/nope"), "Bearer test-bridge-key");
    report.record(
        "http-unknown-path-404",
        status == 404 && resp["error"] == "not found",
        format!("status={status}"),
    );

    // --- Case 5: healthz ---
    let (status, resp, _) = http_get(&format!("{server_addr}/healthz"), "");
    report.record(
        "http-healthz",
        status == 200 && resp["status"] == "ok" && resp["upstream_checked"] == false,
        format!("status={status}"),
    );

    // --- Case 6: frameless_bidi mode (relay = None) ---
    let mock2 = MockCpa::start(|_cr: &CapturedRequest| MockResponse {
        status: 200,
        headers: vec![(
            "Location".to_string(),
            "/v1/realtime/calls/bidi-session-5".to_string(),
        )],
        body: "v=0\r\no=- 0 0 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\n".to_string(),
    });
    let server2 = Server::new("k", "ck", &format!("http://{}", mock2.addr), None);
    let addr2 = bind_and_serve(server2);
    let (status, resp, _) = http_post(&addr2, "Bearer k", &body);
    let ok = status == 200
        && resp["session"]["id"] == "bidi-session-5"
        && resp["protocol"] == "frameless_bidi";
    report.record(
        "http-frameless-bidi-mode",
        ok,
        format!(
            "status={} id={} protocol={}",
            status,
            resp["session"]["id"],
            resp["protocol"]
        ),
    );

    // --- Case 7: upstream 500 -> forwarded status ---
    let mock3 = MockCpa::start(|_cr: &CapturedRequest| MockResponse {
        status: 500,
        headers: vec![],
        body: "boom".to_string(),
    });
    let server3 = Server::new("k", "ck", &format!("http://{}", mock3.addr), None);
    let addr3 = bind_and_serve(server3);
    let (status, resp, _) = http_post(&addr3, "Bearer k", &body);
    report.record(
        "http-upstream-500-forwarded",
        status == 500 && resp["error"] == "CPA refused session",
        format!("status={status}"),
    );

    // --- Case 8: invalid session id in Location -> fallback to UUID ---
    let mock4 = MockCpa::start(|_cr: &CapturedRequest| MockResponse {
        status: 200,
        headers: vec![("Location".to_string(), "/calls/bad id!".to_string())],
        body: "v=0\r\no=- 0 0 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\n".to_string(),
    });
    let server4 = Server::new("k", "ck", &format!("http://{}", mock4.addr), None);
    let addr4 = bind_and_serve(server4);
    let (status, resp, _) = http_post(&addr4, "Bearer k", &body);
    let id = resp["session"]["id"].as_str().unwrap_or("");
    let uuid_like = id.len() == 36 && id.matches('-').count() == 4;
    report.record(
        "http-invalid-session-id-fallback",
        status == 200 && uuid_like,
        format!("status={status} id={id}"),
    );

    report.print();
    report
}

/// Bind the server on an ephemeral port and run its accept loop on a thread.
fn bind_and_serve(server: Server) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            match stream {
                Ok(stream) => {
                    let server = server.clone_for_conn();
                    std::thread::spawn(move || {
                        let _ = server.serve_one(stream);
                    });
                }
                Err(e) => eprintln!("[server] accept: {e}"),
            }
        }
    });
    addr
}

/// POST helper using a raw TCP client.
fn http_post(
    addr: &str,
    auth: &str,
    body: &serde_json::Value,
) -> (u16, serde_json::Value, Vec<(String, String)>) {
    http_post_raw(addr, auth, serde_json::to_vec(body).unwrap().as_slice())
}

fn http_post_raw(
    addr: &str,
    auth: &str,
    body: &[u8],
) -> (u16, serde_json::Value, Vec<(String, String)>) {
    request_raw(addr, "POST", "/v1/live/sessions", auth, Some(body))
}

fn http_get(addr: &str, auth: &str) -> (u16, serde_json::Value, Vec<(String, String)>) {
    request_raw(addr, "GET", "/", auth, None)
}

fn request_raw(
    addr: &str,
    method: &str,
    path: &str,
    auth: &str,
    body: Option<&[u8]>,
) -> (u16, serde_json::Value, Vec<(String, String)>) {
    use std::io::{Read, Write};
    use std::net::TcpStream;
    // addr may carry a path suffix (e.g. "127.0.0.1:1234/healthz").
    let (host, suffix) = match addr.find('/') {
        Some(i) => (&addr[..i], &addr[i..]),
        None => (addr, "/"),
    };
    let path = if path == "/" && suffix != "/" { suffix } else { path };
    let mut stream = TcpStream::connect(host).expect("connect server");
    stream.set_read_timeout(Some(Duration::from_secs(10))).ok();
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\n");
    if !auth.is_empty() {
        req.push_str(&format!("Authorization: {auth}\r\n"));
    }
    match body {
        Some(b) => {
            req.push_str(&format!(
                "Content-Type: application/json\r\nContent-Length: {}\r\n",
                b.len()
            ));
        }
        None => req.push_str("Content-Length: 0\r\n"),
    }
    req.push_str("Connection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).expect("write request");
    if let Some(b) = body {
        stream.write_all(b).expect("write body");
    }
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).expect("read response");
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .unwrap_or(raw.len());
    let head = String::from_utf8_lossy(&raw[..split]).to_string();
    let body_bytes = &raw[split.min(raw.len())..];
    let status = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let mut headers = Vec::new();
    for line in head.lines().skip(1) {
        if let Some((k, v)) = line.split_once(':') {
            headers.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    let json: serde_json::Value =
        serde_json::from_slice(body_bytes).unwrap_or(serde_json::Value::Null);
    (status, json, headers)
}

/// The exchange used by the test relay: POST the local offer to the mock CPA.
fn http_exchange(target: &str, cpa_key: &str, local_offer: String) -> Result<(String, String), String> {
    use std::io::{Read, Write};
    use std::net::TcpStream;
    let url = target.trim_end_matches('/');
    let rest = url
        .strip_prefix("http://")
        .ok_or("only http supported")?;
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    let path = format!("/{}", path);
    let addrs: Vec<_> = authority.to_socket_addrs().map_err(|e| e.to_string())?.collect();
    let mut stream = TcpStream::connect(addrs.first().ok_or("no addr")?).map_err(|e| e.to_string())?;
    stream.set_read_timeout(Some(Duration::from_secs(10))).ok();
    let payload = serde_json::json!({
        "sdp": local_offer,
        "session": { "model": "gpt-live-1.1-codex", "delegation": { "type": "client" } }
    });
    let payload = serde_json::to_vec(&payload).unwrap();
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: {authority}\r\nContent-Type: application/json\r\nAuthorization: Bearer {cpa_key}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        payload.len()
    );
    stream.write_all(req.as_bytes()).map_err(|e| e.to_string())?;
    stream.write_all(&payload).map_err(|e| e.to_string())?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).map_err(|e| e.to_string())?;
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or("malformed response")?;
    let head = String::from_utf8_lossy(&raw[..split]).to_string();
    let body = String::from_utf8_lossy(&raw[split + 4..]).to_string();
    let status = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let mut location = String::new();
    for line in head.lines().skip(1) {
        if let Some((k, v)) = line.split_once(':') {
            if k.eq_ignore_ascii_case("location") {
                location = v.trim().to_string();
            }
        }
    }
    if !(200..300).contains(&status) {
        return Err(format!("upstream status {status}"));
    }
    let id = location
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or("")
        .to_string();
    Ok((body, id))
}
