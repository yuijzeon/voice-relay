use rtc::{
    ice::mdns::MulticastDnsMode,
    peer_connection::transport::RTCDtlsRole,
    rtp_transceiver::rtp_sender::{
        RTCRtpCodec, RTCRtpCodecParameters, RTCRtpCodingParameters, RTCRtpEncodingParameters,
        RtpCodecKind,
    },
};
use std::{
    future::Future,
    net::IpAddr,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore, watch},
    time::{self, Instant},
};
use tokio_util::{
    sync::CancellationToken,
    task::{TaskTracker, task_tracker::TaskTrackerToken},
};
use webrtc::{
    data_channel::{DataChannel, DataChannelEvent},
    media_stream::{
        MediaStreamTrack,
        track_local::{TrackLocal, static_rtp::TrackLocalStaticRTP},
        track_remote::{TrackRemote, TrackRemoteEvent},
    },
    peer_connection::{
        MediaEngine, PeerConnection, PeerConnectionBuilder, PeerConnectionEventHandler,
        RTCIceGatheringState, RTCPeerConnectionState as PeerState, RTCSessionDescription, Registry,
        SettingEngineBuilder, register_default_interceptors,
    },
};

use crate::{
    cpa::ExchangeError,
    session::{CallEnd, ConnectionState, ConnectionWatch, Leg, MAX_CALL_DURATION, VoiceSession},
};

#[cfg(test)]
mod tests;

const MAX_SESSIONS: usize = 4;
const CPA_PT: u8 = 111;
const CONTROL_LABEL: &str = "oai-events";

#[derive(Debug, thiserror::Error)]
pub(crate) enum SetupError {
    #[error("relay is busy or stopping")]
    Unavailable,
    #[error("setup failed at {0}")]
    Media(&'static str),
    #[error(transparent)]
    Cpa(#[from] ExchangeError),
}

impl SetupError {
    pub(crate) fn stage(&self) -> &'static str {
        match self {
            Self::Unavailable => "admission",
            Self::Media(stage) => stage,
            Self::Cpa(_) => "CPA exchange",
        }
    }
}

#[derive(Clone)]
pub(crate) struct WebRtcRelay {
    slots: Arc<Semaphore>,
    stopping: CancellationToken,
    calls: TaskTracker,
    phone_ip: Option<IpAddr>,
}

struct Call {
    stop: CancellationToken,
    phone: Option<Peer>,
    cpa: Option<Peer>,
    _reservation: (OwnedSemaphorePermit, TaskTrackerToken),
}

impl Call {
    async fn close(self) {
        self.stop.cancel();
        // The reservation stays owned by this call until both peers close.
        for peer in [&self.phone, &self.cpa].into_iter().flatten() {
            let _ = peer.close().await;
        }
        for peer in [&self.phone, &self.cpa].into_iter().flatten() {
            peer.events.audio_tasks.close();
            peer.events.audio_tasks.wait().await;
        }
        let totals = |peer: &Option<Peer>| {
            peer.as_ref()
                .map_or((0, 0), |peer| peer.events.rtp.totals())
        };
        let (phone_rtp_received, phone_rtp_enqueue_failures) = totals(&self.phone);
        let (cpa_rtp_received, cpa_rtp_enqueue_failures) = totals(&self.cpa);
        tracing::info!(
            phone_rtp_received,
            phone_rtp_enqueue_failures,
            cpa_rtp_received,
            cpa_rtp_enqueue_failures,
            "call ended: RTP totals by source leg"
        );
    }
}

impl WebRtcRelay {
    pub(crate) fn new(phone_ip: Option<IpAddr>) -> Self {
        Self {
            slots: Arc::new(Semaphore::new(MAX_SESSIONS)),
            stopping: CancellationToken::new(),
            calls: TaskTracker::new(),
            phone_ip,
        }
    }

    fn reserve(&self) -> Result<Call, SetupError> {
        let token = self.calls.token();
        let permit = self
            .slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| SetupError::Unavailable)?;
        if self.stopping.is_cancelled() {
            return Err(SetupError::Unavailable);
        }
        Ok(Call {
            stop: self.stopping.child_token(),
            phone: None,
            cpa: None,
            _reservation: (permit, token),
        })
    }

    pub(crate) fn begin_shutdown(&self) {
        self.stopping.cancel();
        self.slots.close();
    }

    pub(crate) async fn shutdown(&self) {
        self.begin_shutdown();
        self.calls.close();
        self.calls.wait().await;
    }

    pub(crate) async fn open<F>(
        &self,
        offer: String,
        exchange: impl FnOnce(String) -> F + Send + 'static,
    ) -> Result<(String, String), SetupError>
    where
        F: Future<Output = Result<(String, String), ExchangeError>> + Send + 'static,
    {
        let phone_pt = opus_pt(&offer).ok_or(SetupError::Media("phone Opus payload"))?;
        let mut call = self.reserve()?;
        let stop = call.stop.clone();
        let pending = stop.clone().drop_guard();
        let (reply, answer) = tokio::sync::oneshot::channel();
        let relay = self.clone();
        tokio::spawn(async move {
            let result = tokio::select! {
                biased;
                _ = stop.cancelled() => Err(SetupError::Unavailable),
                result = time::timeout(Duration::from_secs(35), relay.negotiate(&mut call, &offer, phone_pt, exchange)) => {
                    result.unwrap_or(Err(SetupError::Media("setup deadline")))
                }
            };
            match result {
                Ok((answer, id, session)) => {
                    if reply.send(Ok((answer, id))).is_ok() {
                        supervise(&call, session).await;
                    }
                }
                Err(error) => {
                    let _ = reply.send(Err(error));
                }
            }
            call.close().await;
        });
        let result = answer.await.map_err(|_| SetupError::Unavailable)?;
        pending.disarm();
        result
    }

    async fn negotiate<F>(
        &self,
        call: &mut Call,
        offer: &str,
        phone_pt: u8,
        exchange: impl FnOnce(String) -> F,
    ) -> Result<(String, String, Arc<VoiceSession>), SetupError>
    where
        F: Future<Output = Result<(String, String), ExchangeError>>,
    {
        let session = Arc::new(VoiceSession::new());
        let phone = create_peer(phone_pt, self.phone_ip, Leg::Phone, &session, &call.stop)
            .await
            .map_err(|err| {
                tracing::debug!(%err, "create phone peer");
                SetupError::Media("create phone peer")
            })?;
        call.phone = Some(phone);
        let cpa = create_peer(CPA_PT, None, Leg::Cpa, &session, &call.stop)
            .await
            .map_err(|err| {
                tracing::debug!(%err, "create CPA peer");
                SetupError::Media("create CPA peer")
            })?;
        let cpa = call.cpa.insert(cpa);
        let phone = call.phone.as_ref().expect("phone peer registered");
        let channel = cpa
            .pc
            .create_data_channel(CONTROL_LABEL, None)
            .await
            .map_err(|_| SetupError::Media("create CPA control channel"))?;
        bind_control(channel, Leg::Cpa, session.clone(), call.stop.clone());

        // Add local audio before applying the phone offer so it uses the offered MID.
        configure_audio(phone, cpa, &call.stop).await?;
        configure_audio(cpa, phone, &call.stop).await?;
        let phone_offer = RTCSessionDescription::offer(phone_bundle_offer(offer))
            .map_err(|_| SetupError::Media("parse phone offer"))?;
        phone
            .pc
            .set_remote_description(phone_offer)
            .await
            .map_err(|_| SetupError::Media("apply phone offer"))?;
        let local = cpa
            .pc
            .create_offer(None)
            .await
            .map_err(|_| SetupError::Media("create CPA offer"))?;
        let (answer, id) = exchange(local_sdp(cpa, local).await?).await?;
        if opus_pt(&answer) != Some(CPA_PT) {
            return Err(SetupError::Media("CPA Opus payload"));
        }
        let cpa_answer = RTCSessionDescription::answer(answer)
            .map_err(|_| SetupError::Media("parse CPA answer"))?;
        cpa.pc
            .set_remote_description(cpa_answer)
            .await
            .map_err(|_| SetupError::Media("apply CPA answer"))?;
        let local = phone
            .pc
            .create_answer(None)
            .await
            .map_err(|_| SetupError::Media("create phone answer"))?;
        let answer = local_sdp(phone, local).await?;
        if opus_pt(&answer) != Some(phone_pt) {
            return Err(SetupError::Media("phone answer Opus payload"));
        }
        if let Some(ip) = self.phone_ip
            && !answer
                .lines()
                .filter_map(candidate_ip)
                .any(|candidate| candidate == ip)
        {
            return Err(SetupError::Media(
                "configured phone ICE candidate unavailable",
            ));
        }
        Ok((answer, id, session))
    }
}

fn phone_bundle_offer(sdp: &str) -> String {
    // We answer with one BUNDLE transport. Balanced offers can advertise
    // fallback ICE transports for the other bundled m-lines. webrtc-rs
    // expects a single ICE transport when parsing, so only present the offered
    // bundle tag's transport to it. Never rewrite the tag or DTLS attributes.
    let mut sections = vec![Vec::new()];
    for line in sdp.lines() {
        if line.starts_with("m=") {
            sections.push(Vec::new());
        }
        sections.last_mut().unwrap().push(line);
    }
    let mut groups = sections[0]
        .iter()
        .filter_map(|line| line.strip_prefix("a=group:BUNDLE "));
    let Some(group) = groups.next() else {
        return sdp.to_owned();
    };
    let members: Vec<_> = group.split_ascii_whitespace().collect();
    if groups.next().is_some() || members.len() < 2 || members.len() != sections.len() - 1 {
        return sdp.to_owned();
    }
    fn mid<'a>(section: &[&'a str]) -> Option<&'a str> {
        section.iter().find_map(|line| line.strip_prefix("a=mid:"))
    }
    let mids: Vec<_> = sections[1..].iter().map(|section| mid(section)).collect();
    let unique: std::collections::HashSet<_> = members.iter().copied().collect();
    let offered: std::collections::HashSet<_> = mids.iter().flatten().copied().collect();
    if unique.len() != members.len() || unique != offered {
        return sdp.to_owned();
    }
    let mut normalized = String::with_capacity(sdp.len());
    for (index, section) in sections.iter().enumerate() {
        let fallback = index != 0 && mids[index - 1] != Some(members[0]);
        for line in section {
            if fallback
                && (line.starts_with("a=ice-ufrag:")
                    || line.starts_with("a=ice-pwd:")
                    || line.starts_with("a=candidate:")
                    || *line == "a=end-of-candidates")
            {
                continue;
            }
            normalized.push_str(line);
            normalized.push_str("\r\n");
        }
    }
    normalized
}

fn opus_pt(sdp: &str) -> Option<u8> {
    let mut audio = false;
    for line in sdp.lines() {
        if line.starts_with("m=") {
            audio = line.starts_with("m=audio ");
        }
        if audio
            && let Some(rest) = line.strip_prefix("a=rtpmap:")
            && let Some((pt, codec)) = rest.split_once(' ')
            && codec.trim().eq_ignore_ascii_case("opus/48000/2")
            && let Ok(pt @ 96..=127) = pt.parse()
        {
            return Some(pt);
        }
    }
    None
}

fn candidate_ip(line: &str) -> Option<IpAddr> {
    line.strip_prefix("a=candidate:")?
        .split_ascii_whitespace()
        .nth(4)?
        .parse()
        .ok()
}

const MIME_TYPE_OPUS: &str = "audio/opus";

fn opus() -> RTCRtpCodec {
    RTCRtpCodec {
        mime_type: MIME_TYPE_OPUS.to_owned(),
        clock_rate: 48_000,
        channels: 2,
        sdp_fmtp_line: "minptime=10;useinbandfec=1".to_owned(),
        ..Default::default()
    }
}

#[derive(Clone)]
struct Peer {
    pc: Arc<dyn PeerConnection>,
    pt: u8,
    events: Arc<PeerEvents>,
}

impl Peer {
    fn connection_state(&self) -> PeerState {
        *self.events.state.borrow()
    }

    async fn close(&self) -> webrtc::error::Result<()> {
        self.pc.close().await?;
        self.events.state.send_replace(PeerState::Closed);
        Ok(())
    }
}

#[derive(Default)]
struct RtpCounters {
    received: AtomicU64,
    enqueue_failures: AtomicU64,
}

impl RtpCounters {
    fn received(&self) {
        self.received.fetch_add(1, Ordering::Relaxed);
    }

    async fn forward<T, E>(&self, write: impl Future<Output = Result<T, E>>) {
        if write.await.is_err() {
            self.enqueue_failures.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn totals(&self) -> (u64, u64) {
        (
            self.received.load(Ordering::Relaxed),
            self.enqueue_failures.load(Ordering::Relaxed),
        )
    }
}

struct PeerEvents {
    leg: Leg,
    session: Arc<VoiceSession>,
    stop: CancellationToken,
    state: watch::Sender<PeerState>,
    gathered: watch::Sender<RTCIceGatheringState>,
    control_bound: Arc<AtomicBool>,
    audio_destination: OnceLock<(Arc<TrackLocalStaticRTP>, u32, u8)>,
    audio_tasks: TaskTracker,
    rtp: Arc<RtpCounters>,
}

#[async_trait::async_trait]
impl PeerConnectionEventHandler for PeerEvents {
    async fn on_ice_gathering_state_change(&self, state: RTCIceGatheringState) {
        self.gathered.send_replace(state);
    }

    async fn on_connection_state_change(&self, state: PeerState) {
        self.state.send_replace(state);
        if !self.stop.is_cancelled() {
            tracing::info!(leg = ?self.leg, ?state, "peer state changed");
        }
        if connection_state(state).is_terminal() {
            self.stop.cancel();
        }
    }

    async fn on_data_channel(&self, channel: Arc<dyn DataChannel>) {
        // Channel queries and I/O must not block the WebRTC driver callback.
        let (leg, session, stop, bound) = (
            self.leg,
            self.session.clone(),
            self.stop.clone(),
            self.control_bound.clone(),
        );
        tokio::spawn(async move {
            let valid = matches!(leg, Leg::Phone)
                && !stop.is_cancelled()
                && channel
                    .label()
                    .await
                    .is_ok_and(|label| label == CONTROL_LABEL)
                && matches!(channel.ordered().await, Ok(true))
                && matches!(channel.max_packet_life_time().await, Ok(None))
                && matches!(channel.max_retransmits().await, Ok(None))
                && !bound.swap(true, Ordering::AcqRel);
            if valid {
                bind_control(channel, leg, session, stop);
            } else {
                let _ = channel.close().await;
            }
        });
    }

    async fn on_track(&self, remote: Arc<dyn TrackRemote>) {
        let Some((local, ssrc, pt)) = self.audio_destination.get().cloned() else {
            return;
        };
        let stop = self.stop.clone();
        let rtp = self.rtp.clone();
        self.audio_tasks.spawn(async move {
            tokio::select! {
                _ = stop.cancelled() => {},
                _ = async {
                    while let Some(event) = remote.poll().await {
                        if let TrackRemoteEvent::OnRtpPacket(mut packet) = event {
                            rtp.received();
                            if !remote.codec(packet.header.ssrc).await.is_some_and(|codec| codec.mime_type.eq_ignore_ascii_case(MIME_TYPE_OPUS)) {
                                continue;
                            }
                            // Extensions and CSRCs are local to each leg.
                            packet.header.ssrc = ssrc;
                            packet.header.payload_type = pt;
                            packet.header.extension = false;
                            packet.header.extension_profile = 0;
                            packet.header.extensions.clear();
                            packet.header.csrc.clear();
                            rtp.forward(local.write_rtp(packet)).await;
                        }
                    }
                } => {},
            }
        });
    }
}

async fn create_peer(
    pt: u8,
    ip: Option<IpAddr>,
    leg: Leg,
    session: &Arc<VoiceSession>,
    stop: &CancellationToken,
) -> webrtc::error::Result<Peer> {
    let settings = SettingEngineBuilder::new()
        .with_multicast_dns_mode(MulticastDnsMode::QueryOnly)
        // Both legs use full ICE. The CPA leg needs reciprocal connectivity
        // checks to sustain media with the real upstream; ICE Lite yielded
        // recurring ~5 s gaps despite both DataChannels staying open.
        // On the phone leg, the full-ICE offerer initiates SCTP. Select the
        // passive answering role so only one endpoint initiates the association.
        .with_answering_dtls_role(RTCDtlsRole::Server)
        .with_include_loopback_candidate(ip.is_some_and(|ip| ip.is_loopback()))
        .build();
    let addrs = ip.map_or_else(
        || vec!["0.0.0.0:0".to_owned(), "[::]:0".to_owned()],
        |ip| vec![std::net::SocketAddr::new(ip, 0).to_string()],
    );
    let mut engine = MediaEngine::default();
    engine.register_codec(
        RTCRtpCodecParameters {
            rtp_codec: opus(),
            payload_type: pt,
        },
        RtpCodecKind::Audio,
    )?;
    let registry = register_default_interceptors(Registry::new(), &mut engine)?;
    let events = Arc::new(PeerEvents {
        leg,
        session: session.clone(),
        stop: stop.clone(),
        state: watch::Sender::new(PeerState::New),
        gathered: watch::Sender::new(RTCIceGatheringState::New),
        control_bound: Arc::new(AtomicBool::new(false)),
        audio_destination: OnceLock::new(),
        audio_tasks: TaskTracker::new(),
        rtp: Arc::default(),
    });
    let pc = PeerConnectionBuilder::new()
        .with_media_engine(engine)
        .with_setting_engine(settings)
        .with_interceptor_registry(registry)
        .with_handler(events.clone())
        .with_udp_addrs(addrs)
        .build()
        .await?;
    Ok(Peer {
        pc: Arc::new(pc),
        pt,
        events,
    })
}

async fn local_sdp(peer: &Peer, local: RTCSessionDescription) -> Result<String, SetupError> {
    let mut gathered = peer.events.gathered.subscribe();
    peer.pc
        .set_local_description(local)
        .await
        .map_err(|_| SetupError::Media("set local SDP"))?;
    time::timeout(
        Duration::from_secs(5),
        gathered.wait_for(|state| *state == RTCIceGatheringState::Complete),
    )
    .await
    .map_err(|_| SetupError::Media("ICE gathering deadline"))?
    .map_err(|_| SetupError::Media("ICE gathering stopped"))?;
    let sdp = peer
        .pc
        .local_description()
        .await
        .ok_or(SetupError::Media("local SDP unavailable"))?
        .sdp;
    if !sdp.lines().any(|line| line.starts_with("a=candidate:")) {
        return Err(SetupError::Media("no local ICE candidate"));
    }
    Ok(sdp)
}

async fn configure_audio(
    destination: &Peer,
    source: &Peer,
    stop: &CancellationToken,
) -> Result<(), SetupError> {
    let ssrc = u32::from_ne_bytes(uuid::Uuid::new_v4().as_bytes()[..4].try_into().unwrap()).max(1);
    let local = Arc::new(TrackLocalStaticRTP::new(MediaStreamTrack::new(
        "codex-live".to_owned(),
        "audio".to_owned(),
        "audio".to_owned(),
        RtpCodecKind::Audio,
        vec![RTCRtpEncodingParameters {
            codec: opus(),
            rtp_coding_parameters: RTCRtpCodingParameters {
                ssrc: Some(ssrc),
                ..Default::default()
            },
            ..Default::default()
        }],
    )));
    destination
        .pc
        .add_track(local.clone())
        .await
        .map_err(|_| SetupError::Media("add Opus track"))?;
    source
        .events
        .audio_destination
        .set((local.clone(), ssrc, destination.pt))
        .map_err(|_| SetupError::Media("duplicate audio destination"))?;
    let stop = stop.clone();
    tokio::spawn(async move {
        tokio::select! {
            _ = stop.cancelled() => {},
            _ = async { while local.poll().await.is_some() {} } => {},
        }
    });
    Ok(())
}

fn bind_control(
    channel: Arc<dyn DataChannel>,
    leg: Leg,
    session: Arc<VoiceSession>,
    stop: CancellationToken,
) {
    tokio::spawn(async move {
        let send = async {
            loop {
                if let Some(text) = session.pop(leg) {
                    if channel.send_text(&text).await.is_err() {
                        tracing::info!(?leg, "control channel send failed");
                        break;
                    }
                } else {
                    session.changed(leg).await;
                }
            }
        };
        let opened = watch::Sender::new(false);
        let mut ready = opened.subscribe();
        let receive = async {
            while let Some(event) = channel.poll().await {
                match event {
                    DataChannelEvent::OnOpen => {
                        opened.send_replace(true);
                    }
                    DataChannelEvent::OnMessage(message) => {
                        session.receive(leg, &message.data, Instant::now());
                    }
                    DataChannelEvent::OnClose => break,
                    _ => {}
                }
            }
            tracing::info!(?leg, "control channel closed");
        };
        tokio::select! {
            biased;
            _ = stop.cancelled() => {},
            _ = receive => {},
            _ = async { if ready.wait_for(|open| *open).await.is_ok() { send.await; } } => {},
        }
        stop.cancel();
    });
}

fn connection_state(state: PeerState) -> ConnectionState {
    match state {
        PeerState::Connected => ConnectionState::Connected,
        PeerState::Failed | PeerState::Closed => ConnectionState::Terminal,
        _ => ConnectionState::Pending,
    }
}

async fn supervise(call: &Call, session: Arc<VoiceSession>) {
    let phone = call.phone.as_ref().expect("phone peer negotiated");
    let cpa = call.cpa.as_ref().expect("CPA peer negotiated");
    let limit = time::sleep(MAX_CALL_DURATION);
    tokio::pin!(limit);
    let mut tick = time::interval(Duration::from_millis(100));
    let mut watch = ConnectionWatch::default();
    loop {
        tokio::select! {
            _ = call.stop.cancelled() => break,
            _ = &mut limit => { tracing::info!("maximum call duration reached"); break; },
            now = tick.tick() => {
                let states = [phone.connection_state(), cpa.connection_state()];
                match watch.end_reason(&session, now, states.map(connection_state)) {
                    Some(CallEnd::PeerDeadline) => {
                        tracing::info!(phone = ?states[0], cpa = ?states[1], "peer connection deadline reached");
                        break;
                    }
                    Some(CallEnd::SessionDeadline(reason)) => {
                        tracing::info!(reason, "session deadline reached");
                        break;
                    }
                    None => {}
                }
            }
        }
    }
}
