use std::{collections::VecDeque, sync::Mutex, time::Duration};
use tokio::{sync::Notify, time::Instant};

use crate::wire;

#[cfg(test)]
mod tests;

const OUTBOX_LIMIT: usize = 128;
const CONTROL_LIMIT: usize = 16_384; // relay JSON policy, independent of SCTP receive buffer

pub(crate) const MAX_CALL_DURATION: Duration = Duration::from_secs(2 * 60 * 60);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConnectionState {
    Connected,
    Pending,
    Terminal,
}

impl ConnectionState {
    pub(crate) fn is_terminal(self) -> bool {
        self == Self::Terminal
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CallEnd {
    PeerDeadline,
    SessionDeadline(&'static str),
}

#[derive(Default)]
pub(crate) struct ConnectionWatch {
    unhealthy_since: Option<Instant>,
}

impl ConnectionWatch {
    pub(crate) fn end_reason(
        &mut self,
        session: &VoiceSession,
        now: Instant,
        states: [ConnectionState; 2],
    ) -> Option<CallEnd> {
        if states.into_iter().any(ConnectionState::is_terminal) {
            return Some(CallEnd::PeerDeadline);
        }
        if states == [ConnectionState::Connected; 2] {
            self.unhealthy_since = None;
        } else if now.duration_since(*self.unhealthy_since.get_or_insert(now))
            >= Duration::from_secs(30)
        {
            return Some(CallEnd::PeerDeadline);
        }
        session
            .end_reason(now, states[1] == ConnectionState::Connected)
            .map(CallEnd::SessionDeadline)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Leg {
    Phone,
    Cpa,
}

impl Leg {
    fn opposite(self) -> Self {
        match self {
            Self::Phone => Self::Cpa,
            Self::Cpa => Self::Phone,
        }
    }
}

/// In-call policy: control-event routing, pending FIFO queues, and deadlines.
/// No HTTP, WebRTC peers, or background tasks are owned by this domain object.
pub(crate) struct VoiceSession {
    outboxes: [Outbox; 2],
    deadlines: Mutex<Deadlines>,
}

#[derive(Default)]
struct Outbox {
    queue: Mutex<VecDeque<String>>,
    changed: Notify,
}

#[derive(Default)]
struct Deadlines {
    watchdog: Watchdog,
    close: Option<Instant>,
}

#[derive(Default)]
enum Watchdog {
    #[default]
    Idle,
    AudioDone(Instant),
    Updated(Instant),
}

impl VoiceSession {
    pub(crate) fn new() -> Self {
        Self {
            outboxes: Default::default(),
            deadlines: Mutex::default(),
        }
    }

    fn outbox(&self, leg: Leg) -> &Outbox {
        &self.outboxes[match leg {
            Leg::Phone => 0,
            Leg::Cpa => 1,
        }]
    }

    pub(crate) fn receive(&self, leg: Leg, data: &[u8], now: Instant) {
        if data.len() > CONTROL_LIMIT {
            return;
        }
        let Ok(raw) = std::str::from_utf8(data) else {
            return;
        };
        let Ok(event) = serde_json::from_str::<serde_json::Value>(raw) else {
            return;
        };
        if !event.is_object() {
            return;
        }
        let kind = event["type"].as_str().unwrap_or_default();
        {
            let mut deadlines = self.deadlines.lock().unwrap();
            match (leg, kind, &deadlines.watchdog) {
                (Leg::Phone, "response.audio.done", Watchdog::Idle) => {
                    deadlines.watchdog = Watchdog::AudioDone(now + Duration::from_secs(30));
                }
                (Leg::Cpa, "session.update", Watchdog::AudioDone(_)) => {
                    deadlines.watchdog = Watchdog::Updated(now + Duration::from_secs(10));
                }
                (Leg::Phone, "session.close", _) => {
                    deadlines
                        .close
                        .get_or_insert(now + Duration::from_millis(500));
                }
                _ => {}
            }
        }
        let outbox = self.outbox(leg.opposite());
        {
            let mut queue = outbox.queue.lock().unwrap();
            for text in wire::translate(leg, event, raw) {
                if queue.len() >= OUTBOX_LIMIT {
                    queue.pop_front();
                }
                queue.push_back(text);
            }
        }
        outbox.changed.notify_one();
    }

    pub(crate) fn pop(&self, leg: Leg) -> Option<String> {
        self.outbox(leg).queue.lock().unwrap().pop_front()
    }

    pub(crate) async fn changed(&self, leg: Leg) {
        self.outbox(leg).changed.notified().await;
    }

    #[cfg(test)]
    pub(crate) fn expired(&self, now: Instant, cpa_connected: bool) -> bool {
        self.end_reason(now, cpa_connected).is_some()
    }

    fn end_reason(&self, now: Instant, cpa_connected: bool) -> Option<&'static str> {
        let deadlines = self.deadlines.lock().unwrap();
        if deadlines.close.is_some_and(|deadline| now >= deadline) {
            return Some("phone_requested_close");
        }
        match deadlines.watchdog {
            Watchdog::AudioDone(deadline) if cpa_connected && now >= deadline => {
                Some("audio_done_timeout")
            }
            Watchdog::Updated(deadline) if cpa_connected && now >= deadline => {
                Some("session_update_timeout")
            }
            _ => None,
        }
    }
}
