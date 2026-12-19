use super::*;

#[test]
fn bundled_balanced_offer_uses_only_transport_from_bundle_tag() {
    let offer = "v=0\r\na=group:BUNDLE audio data\r\nm=audio 9 UDP/TLS/RTP/SAVPF 96\r\na=mid:audio\r\na=ice-ufrag:primary\r\na=ice-pwd:primary-password\r\na=candidate:tag\r\na=end-of-candidates\r\nm=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\na=mid:data\r\na=ice-ufrag:fallback\r\na=ice-pwd:fallback-password\r\na=candidate:fallback\r\na=end-of-candidates\r\na=sctp-port:5000\r\n";
    let result = phone_bundle_offer(offer);
    assert!(
        result.contains("a=ice-ufrag:primary\r\na=ice-pwd:primary-password\r\na=candidate:tag")
    );
    assert!(!result.contains("fallback"));
    assert!(result.contains("a=mid:data\r\na=sctp-port:5000\r\n"));
}

#[test]
fn unbundled_offer_transport_is_not_modified() {
    let offer = "v=0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 96\r\na=mid:audio\r\na=ice-ufrag:audio\r\nm=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\na=mid:data\r\na=ice-ufrag:data\r\n";
    assert_eq!(phone_bundle_offer(offer), offer);
}

#[tokio::test]
async fn closing_twice_releases_exactly_one_real_slot() {
    let relay = WebRtcRelay::new(None);
    let mut calls: Vec<_> = (0..MAX_SESSIONS)
        .map(|_| relay.reserve().unwrap())
        .collect();
    assert!(relay.reserve().is_err());
    let call = calls.pop().unwrap();
    call.stop.cancel();
    call.stop.cancel();
    drop(call);
    let replacement = relay.reserve().expect("exactly one slot freed");
    assert!(relay.reserve().is_err());
    drop(replacement);
    drop(calls);
    relay.shutdown().await;
}

#[tokio::test]
async fn dropping_setup_closes_registered_peer_before_freeing_slot() {
    let relay = WebRtcRelay::new(None);
    let calls: Vec<_> = (1..MAX_SESSIONS)
        .map(|_| relay.reserve().unwrap())
        .collect();
    let mut pending = relay.reserve().unwrap();
    let peer = create_peer(
        111,
        None,
        Leg::Phone,
        &Arc::new(VoiceSession::new()),
        &pending.stop,
    )
    .await
    .unwrap();
    pending.peers.push(peer.clone());
    drop(pending);
    assert!(relay.reserve().is_err(), "peer cleanup still owns the slot");
    drop(calls);
    relay.shutdown().await;
    assert_eq!(peer.connection_state(), PeerState::Closed);
    assert_eq!(relay.slots.available_permits(), MAX_SESSIONS);
    assert!(relay.reserve().is_err(), "no admission after shutdown");
}

#[test]
fn transient_disconnection_deadline_is_relative_and_resets() {
    let start = Instant::now();
    let mut watch = ConnectionWatch::default();
    let bad = [PeerState::Connected, PeerState::Disconnected];
    let good = [PeerState::Connected; 2];
    assert!(!watch.expired(start, good));
    let outage = start + Duration::from_secs(90);
    assert!(!watch.expired(outage, bad));
    assert!(!watch.expired(outage + Duration::from_secs(29), bad));
    assert!(!watch.expired(outage + Duration::from_secs(30), good));
    let next_outage = outage + Duration::from_secs(60);
    assert!(!watch.expired(next_outage, bad));
    assert!(watch.expired(next_outage + Duration::from_secs(30), bad));
}
