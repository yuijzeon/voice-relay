//! str0m-based WebRTC audio relay — the Rust analogue of the Go `relay.go`.
//!
//! Two ICE legs per session:
//!   * `down` — faces the client (answers the client's SDP offer)
//!   * `up`   — faces CPA/upstream (relay is the offerer)
//!
//! RTP is forwarded opaquely: payload bytes, PT, seq, timestamp and marker are
//! all preserved. The "oai-events" data channel is translated through
//! [`crate::wire`].

use std::collections::VecDeque;
use std::net::UdpSocket;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use str0m::channel::ChannelId;
use str0m::media::{Direction, MediaKind, Mid};
use str0m::net::{DatagramRecv, Protocol, Receive};
use str0m::rtp::RtpWrite;
use str0m::change::{SdpAnswer, SdpOffer};
use str0m::{Candidate, Event, Input, Output, Rtc};

use crate::wire;

pub const DATA_CHANNEL_LABEL: &str = "oai-events";
pub const MAX_MESSAGE_SIZE: usize = 32768;
pub const PENDING_QUEUE_SIZE: usize = 128;
pub const MAX_SDP_SIZE: usize = 512 * 1024;

/// Error returned by the relay/exchange chain (mirrors Go's upstreamError).
#[derive(Debug)]
pub enum RelayError {
    /// Forward the upstream HTTP status to the caller.
    Upstream(u16),
    /// Generic failure -> 502.
    Other(String),
}

impl std::fmt::Display for RelayError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RelayError::Upstream(s) => write!(f, "upstream status {s}"),
            RelayError::Other(m) => write!(f, "{m}"),
        }
    }
}

impl From<String> for RelayError {
    fn from(m: String) -> RelayError {
        RelayError::Other(m)
    }
}

impl From<&str> for RelayError {
    fn from(m: &str) -> RelayError {
        RelayError::Other(m.to_string())
    }
}

/// Upstream exchange: hand a local SDP offer, get back (answer SDP, session id).
pub type Exchange<'a> = Box<dyn FnMut(String) -> Result<(String, String), RelayError> + 'a>;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Leg {
    Down,
    Up,
}

/// Per-leg UDP send-failure counters.
///
/// Cloneable: the counters live behind `Arc`s, so a clone can be handed to
/// another thread before the session moves and the live counts read later.
#[derive(Clone, Default)]
pub struct UdpSendFailStats {
    down: Arc<AtomicU64>,
    up: Arc<AtomicU64>,
}

impl UdpSendFailStats {
    /// Record one failed send on `leg`.
    ///
    /// Failures are always counted. The log line is throttled (first three
    /// per leg, then every hundredth) so a persistently broken path cannot
    /// flood the console at packet rate.
    fn note(&self, leg: Leg, err: &std::io::Error) {
        let (cell, name) = match leg {
            Leg::Down => (&self.down, "down"),
            Leg::Up => (&self.up, "up"),
        };
        let count = cell.fetch_add(1, Ordering::Relaxed) + 1;
        if count <= 3 || count % 100 == 0 {
            eprintln!("[relay tx fail {name}] #{count}: {err}");
        }
    }

    /// (send failures on the client-facing leg, on the upstream leg).
    pub fn snapshot(&self) -> (u64, u64) {
        (
            self.down.load(Ordering::Relaxed),
            self.up.load(Ordering::Relaxed),
        )
    }

    /// Total send failures across both legs.
    pub fn total(&self) -> u64 {
        let (down, up) = self.snapshot();
        down + up
    }
}

pub struct RelaySession {
    down_rtc: Rtc,
    down_sock: UdpSocket,
    down_mid: Mid,
    up_rtc: Rtc,
    up_sock: UdpSocket,
    up_mid: Mid,
    down_cid: Option<ChannelId>,
    up_cid: Option<ChannelId>,
    down_queue: VecDeque<String>,
    up_queue: VecDeque<String>,
    down_connected: bool,
    up_connected: bool,
    closed: bool,
    close_at: Option<Instant>,
    rtp_phone: u64,
    rtp_cpa: u64,
    dropped: u64,
    send_fail: UdpSendFailStats,
}

impl RelaySession {
    pub fn new(ice_ip: &str) -> Result<RelaySession, String> {
        let now = Instant::now();
        let down_sock = bind(ice_ip)?;
        // The phone and CPA may need different local network interfaces.
        let up_ip = std::env::var("VOICE_CPA_ICE_IP").unwrap_or_else(|_| ice_ip.to_owned());
        let up_sock = bind(&up_ip)?;
        let down_rtc = new_rtc(now, &down_sock)?;
        let up_rtc = new_rtc(now, &up_sock)?;
        if std::env::var("VR_TRACE").is_ok() {
            eprintln!("[relay socks] down={} up={}", down_sock.local_addr().unwrap(), up_sock.local_addr().unwrap());
        }
        Ok(RelaySession {
            down_rtc,
            down_sock,
            down_mid: Mid::from("0"),
            up_rtc,
            up_sock,
            up_mid: Mid::from("0"),
            down_cid: None,
            up_cid: None,
            down_queue: VecDeque::new(),
            up_queue: VecDeque::new(),
            down_connected: false,
            up_connected: false,
            closed: false,
            close_at: None,
            rtp_phone: 0,
            rtp_cpa: 0,
            dropped: 0,
            send_fail: UdpSendFailStats::default(),
        })
    }

    /// Perform the SDP exchange: answer the client offer, create the upstream
    /// offer, run `exchange` against CPA, accept its answer.
    /// Returns (answer SDP for the client, upstream session id).
    pub fn open(
        &mut self,
        client_offer_sdp: &str,
        mut exchange: Exchange<'_>,
    ) -> Result<(String, String), RelayError> {
        if client_offer_sdp.len() > MAX_SDP_SIZE {
            return Err("client offer too large".into());
        }
        let offer = SdpOffer::from_sdp_string(client_offer_sdp)
            .map_err(|e| format!("bad client offer: {e}"))?;
        self.down_mid = parse_first_mid(client_offer_sdp).ok_or("no mid in client offer")?;
        let down_answer = self
            .down_rtc
            .sdp_api()
            .accept_offer(offer)
            .map_err(|e| format!("accept_offer: {e}"))?;
        let down_answer_str = down_answer.to_sdp_string();

        // Build the upstream offer: opus audio + "oai-events" data channel.
        let mut change = self.up_rtc.sdp_api();
        self.up_mid = change.add_media(MediaKind::Audio, Direction::SendRecv, None, None, None);
        change.add_channel(DATA_CHANNEL_LABEL.to_string());
        let (up_offer, pending) = change
            .apply()
            .ok_or_else(|| "upstream sdp apply returned None".to_string())?;

        let (answer_sdp, session_id) = exchange(up_offer.to_sdp_string())?;
        if !answer_sdp.starts_with("v=0") {
            let head: String = answer_sdp.chars().take(40).collect();
            return Err(RelayError::Other(format!("upstream answer malformed: {head}")));
        }
        if answer_sdp.len() > MAX_SDP_SIZE {
            return Err("upstream answer too large".into());
        }
        let answer = SdpAnswer::from_sdp_string(&answer_sdp)
            .map_err(|e| format!("bad upstream answer: {e}"))?;
        if std::env::var_os("VR_METADATA").is_some() {
            for line in answer_sdp.lines().filter(|line| line.starts_with("a=candidate:")) {
                let fields: Vec<_> = line.split_whitespace().collect();
                if fields.len() >= 8 {
                    eprintln!("[relay] CPA candidate transport={} addr={}:{} type={}", fields[2], fields[4], fields[5], fields[7]);
                }
            }
        }
        self.up_rtc
            .sdp_api()
            .accept_answer(pending, answer)
            .map_err(|e| format!("accept_answer: {e}"))?;


        Ok((down_answer_str, session_id))
    }

    /// Run the event loop until closed or `lifetime` elapses.
    pub fn run(&mut self, connect_timeout: Duration, lifetime: Duration) {
        let start = Instant::now();
        while !self.closed && start.elapsed() < lifetime {
            self.drain_sock(Leg::Down);
            let down = self.drain_outputs(Leg::Down);
            self.drain_sock(Leg::Up);
            let up = self.drain_outputs(Leg::Up);
            let down = down.min(self.drain_outputs(Leg::Down));
            if let Some(at) = self.close_at {
                if Instant::now() >= at {
                    self.closed = true;
                    break;
                }
            }
            if (!self.down_connected || !self.up_connected) && start.elapsed() > connect_timeout {
                eprintln!(
                    "[relay] connect timeout (down={} up={})",
                    self.down_connected, self.up_connected
                );
                break;
            }
            let mut deadline = down.min(up).min(start + lifetime);
            if let Some(at) = self.close_at { deadline = deadline.min(at); }
            if !self.down_connected || !self.up_connected {
                deadline = deadline.min(start + connect_timeout);
            }
            if self.closed { break; }
            if let Err(err) = wait_for_udp(&self.down_sock, &self.up_sock, deadline) {
                eprintln!("[relay] socket wait failed: {err}");
                break;
            }
        }
        let (fail_down, fail_up) = self.send_fail.snapshot();
        eprintln!(
            "[relay] session end: rtp_phone={} rtp_cpa={} dropped={} udp_tx_fail down={} up={}",
            self.rtp_phone, self.rtp_cpa, self.dropped, fail_down, fail_up
        );
    }

    /// Live handle to the per-leg UDP send-failure counters.
    ///
    /// The clone shares this session's counters, so it can be read from
    /// another thread (or after the session moves) while the relay runs.
    pub fn udp_send_fail_stats(&self) -> UdpSendFailStats {
        self.send_fail.clone()
    }

    /// Record the outcome of one outbound datagram on `leg`.
    fn note_send_result(&self, leg: Leg, result: std::io::Result<usize>) {
        if let Err(err) = result {
            self.send_fail.note(leg, &err);
        }
    }

    /// (rtp client->cpa, rtp cpa->client, dropped, udp send failures down, up)
    pub fn stats(&self) -> (u64, u64, u64, u64, u64) {
        let (fail_down, fail_up) = self.send_fail.snapshot();
        (
            self.rtp_phone,
            self.rtp_cpa,
            self.dropped,
            fail_down,
            fail_up,
        )
    }

    fn drain_sock(&mut self, leg: Leg) {
        match leg {
            Leg::Down => Self::drain_sock_inner(&mut self.down_rtc, &self.down_sock, Leg::Down),
            Leg::Up => Self::drain_sock_inner(&mut self.up_rtc, &self.up_sock, Leg::Up),
        }
    }

    fn drain_sock_inner(rtc: &mut Rtc, sock: &UdpSocket, leg: Leg) {
        sock.set_nonblocking(true).ok();
        let local = sock.local_addr().unwrap_or_else(|_| "0.0.0.0:0".parse().unwrap());
        let trace = std::env::var("VR_TRACE").is_ok();
        // Process one datagram before draining RTC output and servicing the other leg.
        for _ in 0..1 {
            let mut buf = [0u8; 2048];
            match sock.recv_from(&mut buf) {
                Ok((n, src)) => {
                    if trace {
                        let head: String = buf[..n.min(20)].iter().map(|b| format!("{b:02x}")).collect();
                        eprintln!("[relay rx {leg:?}] {} bytes from {src} head={head}", n);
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
                    rtc.handle_input(input);
                }
                Err(_) => break,
            }
        }
    }

    fn drain_outputs(&mut self, leg: Leg) -> Instant {
        let trace = std::env::var("VR_TRACE").is_ok();
        let mut guard = 0u32;
        loop {
            let mut timed_out: Option<Instant> = None;
            loop {
                let out = {
                    let rtc = self.rtc_mut(leg);
                    rtc.poll_output()
                };
                match out {
                    Ok(Output::Timeout(t)) => {
                        timed_out = Some(t);
                        break;
                    }
                    Ok(Output::Transmit(t)) => {
                        let sock = self.sock(leg);
                        if trace {
                            let c: &[u8] = &t.contents[..];
                            let head: String = c[..c.len().min(20)].iter().map(|b| format!("{b:02x}")).collect();
                            eprintln!("[relay tx] {} bytes -> {} head={head}", c.len(), t.destination);
                        }
                        let result = sock.send_to(&t.contents[..], t.destination);
                        self.note_send_result(leg, result);
                    }
                    Ok(Output::Event(ev)) => self.handle_event(leg, ev),
                    Err(e) => {
                        if trace {
                            eprintln!("[relay poll err {leg:?}] {e}");
                        }
                        self.closed = true;
                        return Instant::now();
                    }
                }
                guard += 1;
                if guard > 100_000 {
                    return Instant::now();
                }
            }
            // A future deadline is not an input yet. Yield so the other
            // leg and the UDP socket can make progress before it expires.
            let now = Instant::now();
            let deadline = timed_out.expect("timeout set");
            if deadline > now {
                return deadline;
            }
            let rtc = self.rtc_mut(leg);
            let _ = rtc.handle_input(Input::Timeout(now));
            guard += 1;
            if guard > 100_000 {
                return Instant::now();
            }
        }
    }

    fn rtc_mut(&mut self, leg: Leg) -> &mut Rtc {
        if leg == Leg::Down {
            &mut self.down_rtc
        } else {
            &mut self.up_rtc
        }
    }

    fn sock(&self, leg: Leg) -> &UdpSocket {
        if leg == Leg::Down {
            &self.down_sock
        } else {
            &self.up_sock
        }
    }

    fn handle_event(&mut self, leg: Leg, ev: Event) {
        if std::env::var("VR_TRACE").is_ok() {
            eprintln!("[relay event {leg:?}] {ev:?}");
        }
        match ev {
            Event::IceConnectionStateChange(state) if std::env::var_os("VR_METADATA").is_some() => {
                eprintln!("[relay] leg={leg:?} ICE={state:?}");
            }
            Event::Connected => {
                if std::env::var_os("VR_METADATA").is_some() {
                    eprintln!("[relay] leg={leg:?} connected");
                }
                if leg == Leg::Down {
                    self.down_connected = true;
                } else {
                    self.up_connected = true;
                }
            }
            Event::RtpPacket(pkt) => {
                let (target, mid) = if leg == Leg::Down {
                    (Leg::Up, self.up_mid)
                } else {
                    (Leg::Down, self.down_mid)
                };
                if leg == Leg::Down {
                    self.rtp_phone += 1;
                } else {
                    self.rtp_cpa += 1;
                }
                // Payload type numbers are negotiated independently on each leg.
                let source = self.rtc_mut(leg);
                if !source.codec_config().find(|p| p.pt() == pkt.header.payload_type)
                    .is_some_and(|p| p.spec().codec == str0m::format::Codec::Opus)
                {
                    self.dropped += 1;
                    return;
                }
                let rtc = self.rtc_mut(target);
                let pt = rtc.media(mid).and_then(|media| {
                    rtc.codec_config().find(|p| {
                        p.spec().codec == str0m::format::Codec::Opus
                            && media.remote_pts().contains(&p.pt())
                    }).map(|p| p.pt())
                });
                let Some(pt) = pt else {
                    self.dropped += 1;
                    return;
                };
                let now = Instant::now();
                let w = RtpWrite::new(
                    pt,
                    pkt.seq_no,
                    pkt.header.timestamp,
                    now,
                    pkt.payload.clone(),
                )
                .marker(pkt.header.marker);
                if let Some(st) = rtc.direct_api().stream_tx_by_mid(mid, None) {
                    st.write_rtp(w);
                    if rtc.handle_input(Input::Timeout(now)).is_err() {
                        self.dropped += 1;
                    }
                } else {
                    self.dropped += 1;
                }
            }
            Event::ChannelOpen(id, label) => {
                if label == DATA_CHANNEL_LABEL {
                    if std::env::var_os("VR_METADATA").is_some() {
                        eprintln!("[relay] leg={leg:?} channel=open");
                    }
                    if leg == Leg::Down {
                        self.down_cid = Some(id);
                    } else {
                        self.up_cid = Some(id);
                    }
                    self.flush(leg);
                }
            }
            Event::ChannelData(d) => {
                let cid = if leg == Leg::Down {
                    self.down_cid
                } else {
                    self.up_cid
                };
                if cid != Some(d.id) {
                    return;
                }
                if d.data.len() > MAX_MESSAGE_SIZE {
                    self.dropped += 1;
                    return;
                }
                let text = String::from_utf8_lossy(&d.data).to_string();
                let parsed: serde_json::Value = match serde_json::from_str(&text) {
                    Ok(v) => v,
                    Err(_) => {
                        self.dropped += 1;
                        return;
                    }
                };
                let obj = match parsed.as_object() {
                    Some(o) => o.clone(),
                    None => {
                        self.dropped += 1;
                        return;
                    }
                };
                if leg == Leg::Down {
                    // client -> CPA: encode()
                    let (events, _changed) = wire::encode(&obj);
                    for e in &events {
                        self.enqueue(Leg::Up, serde_json::to_string(e).unwrap());
                    }
                    if obj.get("type").and_then(|t| t.as_str()) == Some("session.close") {
                        self.close_at = Some(Instant::now() + Duration::from_millis(500));
                    }
                } else {
                    // CPA -> client: decode()
                    let out = wire::decode(&obj);
                    self.enqueue(Leg::Down, serde_json::to_string(&out).unwrap());
                }
            }
            _ => {}
        }
    }

    fn enqueue(&mut self, dest: Leg, payload: String) {
        if dest == Leg::Down {
            self.down_queue.push_back(payload);
            while self.down_queue.len() > PENDING_QUEUE_SIZE {
                self.down_queue.pop_front();
            }
        } else {
            self.up_queue.push_back(payload);
            while self.up_queue.len() > PENDING_QUEUE_SIZE {
                self.up_queue.pop_front();
            }
        }
        self.flush(dest);
    }

    fn flush(&mut self, dest: Leg) {
        loop {
            let cid = if dest == Leg::Down {
                self.down_cid
            } else {
                self.up_cid
            };
            let Some(cid) = cid else { return };
            let payload = if dest == Leg::Down {
                self.down_queue.pop_front()
            } else {
                self.up_queue.pop_front()
            };
            let Some(payload) = payload else { return };
            let rtc = self.rtc_mut(dest);
            let mut ok = false;
            if let Some(mut chan) = rtc.channel(cid) {
                ok = chan.write(false, payload.as_bytes()).is_ok();
            }
            if !ok {
                // channel not writable yet — put it back and retry later
                if dest == Leg::Down {
                    self.down_queue.push_front(payload);
                } else {
                    self.up_queue.push_front(payload);
                }
                return;
            }
        }
    }
}

fn wait_for_udp(down: &UdpSocket, up: &UdpSocket, deadline: Instant) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    let mut fds = [down, up].map(|socket| libc::pollfd {
        fd: socket.as_raw_fd(), events: libc::POLLIN, revents: 0,
    });
    let remaining = deadline.saturating_duration_since(Instant::now());
    let timeout = libc::timespec {
        tv_sec: remaining.as_secs() as _, tv_nsec: remaining.subsec_nanos() as _,
    };
    // Both sockets outlive this call; ppoll writes only into the local fd array.
    let result = unsafe { libc::ppoll(fds.as_mut_ptr(), fds.len() as _, &timeout, std::ptr::null()) };
    if result < 0 {
        let err = std::io::Error::last_os_error();
        if err.kind() != std::io::ErrorKind::Interrupted { return Err(err); }
    }
    Ok(())
}

fn bind(ice_ip: &str) -> Result<UdpSocket, String> {
    // Spike scope: an empty ice_ip means loopback (127.0.0.1); 0.0.0.0 is not
    // a valid ICE candidate address.
    let ip = if ice_ip.is_empty() { "127.0.0.1" } else { ice_ip };
    let addr = format!("{ip}:0");
    UdpSocket::bind(&addr).map_err(|e| format!("bind {addr}: {e}"))
}

fn new_rtc(now: Instant, sock: &UdpSocket) -> Result<Rtc, String> {
    let mut rtc = Rtc::builder().set_rtp_mode(true).build(now);
    let local = sock.local_addr().map_err(|e| e.to_string())?;
    let cand = Candidate::host(local, "udp").map_err(|e| e.to_string())?;
    rtc.add_local_candidate(cand);
    Ok(rtc)
}

/// Extract the first `a=mid:` value from an SDP (used for the client leg).
fn parse_first_mid(sdp: &str) -> Option<Mid> {
    let mut in_audio = false;
    for line in sdp.lines() {
        let t = line.trim();
        if t.starts_with("m=") {
            in_audio = t.starts_with("m=audio");
            continue;
        }
        if in_audio && t.starts_with("a=mid:") {
            return Some(Mid::from(&t["a=mid:".len()..]));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_err() -> std::io::Error {
        std::io::Error::new(std::io::ErrorKind::Other, "synthetic send failure")
    }

    /// Regression: each leg's UDP send failures are counted separately and
    /// clones of the stats handle share the session's live counters.
    #[test]
    fn send_fail_counters_are_per_leg() {
        let stats = UdpSendFailStats::default();
        assert_eq!(stats.snapshot(), (0, 0));
        assert_eq!(stats.total(), 0);

        stats.note(Leg::Down, &synthetic_err());
        stats.note(Leg::Down, &synthetic_err());
        assert_eq!(stats.snapshot(), (2, 0), "down failures must not touch up");

        stats.note(Leg::Up, &synthetic_err());
        assert_eq!(stats.snapshot(), (2, 1));
        assert_eq!(stats.total(), 3);

        // A clone shares the same counters: the handle taken before the
        // session moves must observe failures recorded later.
        let handle = stats.clone();
        stats.note(Leg::Up, &synthetic_err());
        assert_eq!(handle.snapshot(), (2, 2));
        assert_eq!(handle.total(), 4);
    }

    /// Regression: the relay records send failures on both legs through the
    /// same path the event loop uses for every `Output::Transmit`; successful
    /// sends never increment the failure counters.
    #[test]
    fn session_records_udp_send_failures_on_both_legs() {
        str0m::crypto::from_feature_flags().install_process_default();
        let session = RelaySession::new("127.0.0.1").expect("bind relay sockets");

        // Handle obtained before the session would move to another thread.
        let handle = session.udp_send_fail_stats();
        assert_eq!(handle.snapshot(), (0, 0));

        session.note_send_result(Leg::Down, Err(synthetic_err()));
        session.note_send_result(Leg::Down, Ok(12));
        session.note_send_result(Leg::Up, Err(synthetic_err()));
        session.note_send_result(Leg::Up, Err(synthetic_err()));

        // One down failure (the Ok send does not count), two up failures.
        assert_eq!(handle.snapshot(), (1, 2));
        assert_eq!(session.stats(), (0, 0, 0, 1, 2));
    }
}
