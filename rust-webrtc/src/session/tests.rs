use super::*;
use serde_json::{Value, json};

fn pop_json(session: &VoiceSession, leg: Leg) -> Value {
    serde_json::from_str(&session.pop(leg).expect("queued event")).unwrap()
}

#[test]
fn preopen_caption_and_delegation_leave_in_arrival_order() {
    let session = VoiceSession::new();
    let now = Instant::now();
    for event in [
        json!({"type":"output_transcript.added","item":{"text":"FIRST"}}),
        json!({"type":"output_transcript.added","item":{"text":"SECOND"}}),
        json!({"type":"delegation.created","item":{"id":"task","type":"delegation","target":"client"}}),
    ] {
        session.receive(Leg::Cpa, event.to_string().as_bytes(), now);
    }
    assert_eq!(pop_json(&session, Leg::Phone)["delta"], "FIRST");
    assert_eq!(pop_json(&session, Leg::Phone)["delta"], "SECOND");
    assert_eq!(pop_json(&session, Leg::Phone)["delegation"]["id"], "task");
    assert!(session.pop(Leg::Phone).is_none());
}

#[test]
fn full_outbox_retains_latest_128_in_fifo_order() {
    let session = VoiceSession::new();
    for index in 0..130 {
        session.receive(
            Leg::Phone,
            format!(r#"{{ "index":{index} }}"#).as_bytes(),
            Instant::now(),
        );
    }
    for index in 2..130 {
        assert_eq!(
            session.pop(Leg::Cpa).unwrap(),
            format!(r#"{{ "index":{index} }}"#)
        );
    }
    assert!(session.pop(Leg::Cpa).is_none());
}

#[test]
fn delegation_context_chunks_on_utf8_boundaries() {
    let session = VoiceSession::new();
    let text = "中".repeat(167);
    let event = json!({"type":"session.thinking.append","event_id":"event","delegation_id":"task","content":text});
    session.receive(Leg::Phone, event.to_string().as_bytes(), Instant::now());
    let first = pop_json(&session, Leg::Cpa);
    let second = pop_json(&session, Leg::Cpa);
    assert_eq!(first["type"], "delegation.context.append");
    assert_eq!(first["delegation_item_id"], "task");
    assert_eq!(first["channel"], "commentary");
    assert_eq!(first["event_id"], "event");
    assert_eq!(second["event_id"], "event_1");
    assert_eq!(first["content"][0]["text"].as_str().unwrap().len(), 498);
    assert_eq!(second["content"][0]["text"], "中");
}

#[test]
fn watchdog_uses_phase_transition_not_session_age() {
    let session = VoiceSession::new();
    let old = Instant::now();
    assert!(!session.expired(old + Duration::from_secs(60), true));
    let done = old + Duration::from_secs(100);
    session.receive(Leg::Phone, br#"{"type":"response.audio.done"}"#, done);
    assert!(!session.expired(done + Duration::from_secs(29), true));
    assert!(session.expired(done + Duration::from_secs(30), true));
    assert!(!session.expired(done + Duration::from_secs(30), false));
    let update = done + Duration::from_secs(20);
    session.receive(Leg::Cpa, br#"{"type":"session.update"}"#, update);
    assert!(!session.expired(update + Duration::from_secs(9), true));
    assert!(session.expired(update + Duration::from_secs(10), true));
}

#[test]
fn explicit_close_leaves_a_grace_period_for_forwarding() {
    let session = VoiceSession::new();
    let now = Instant::now();
    session.receive(Leg::Phone, br#"{"type":"session.close"}"#, now);
    assert_eq!(pop_json(&session, Leg::Cpa)["type"], "session.close");
    assert!(!session.expired(now + Duration::from_millis(499), false));
    assert!(session.expired(now + Duration::from_millis(500), false));
}

#[test]
fn terminal_peer_takes_precedence_over_phone_close() {
    let session = VoiceSession::new();
    let mut watch = ConnectionWatch::default();
    let now = Instant::now();
    session.receive(Leg::Phone, br#"{"type":"session.close"}"#, now);
    let due = now + Duration::from_millis(500);
    assert_eq!(
        watch.end_reason(&session, due, [ConnectionState::Connected; 2]),
        Some(CallEnd::SessionDeadline("phone_requested_close")),
    );
    for states in [
        [ConnectionState::Terminal, ConnectionState::Connected],
        [ConnectionState::Connected, ConnectionState::Terminal],
    ] {
        assert_eq!(
            watch.end_reason(&session, due, states),
            Some(CallEnd::PeerDeadline)
        );
    }
}

#[test]
fn transient_disconnection_deadline_is_relative_and_resets() {
    let session = VoiceSession::new();
    let start = Instant::now();
    let mut watch = ConnectionWatch::default();
    let bad = [ConnectionState::Connected, ConnectionState::Pending];
    let good = [ConnectionState::Connected; 2];
    assert_eq!(watch.end_reason(&session, start, good), None);
    let outage = start + Duration::from_secs(90);
    assert_eq!(watch.end_reason(&session, outage, bad), None);
    assert_eq!(
        watch.end_reason(&session, outage + Duration::from_secs(29), bad),
        None
    );
    assert_eq!(
        watch.end_reason(&session, outage + Duration::from_secs(30), good),
        None
    );
    let next_outage = outage + Duration::from_secs(60);
    assert_eq!(watch.end_reason(&session, next_outage, bad), None);
    assert_eq!(
        watch.end_reason(&session, next_outage + Duration::from_secs(30), bad),
        Some(CallEnd::PeerDeadline)
    );
}
