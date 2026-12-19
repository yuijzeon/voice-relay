//! Two str0m peers directly connected (no relay): does the real-time pump
//! pattern complete ICE + DTLS at all?
use std::time::{Duration, Instant};
use voice_relay_rust::loopback::Peer;

struct StdLog;
impl log::Log for StdLog {
    fn enabled(&self, m: &log::Metadata) -> bool { m.level() <= log::Level::Debug }
    fn log(&self, r: &log::Record) {
        if self.enabled(r.metadata()) { eprintln!("[{} {}] {}", r.level(), r.target(), r.args()); }
    }
    fn flush(&self) {}
}

#[test]
fn two_peers_connect_directly() {
    log::set_logger(&StdLog).ok();
    log::set_max_level(log::LevelFilter::Debug);
    str0m::crypto::from_feature_flags().install_process_default();
    let mut a = Peer::new();
    a.name = "A".into();
    let mut b = Peer::new();
    b.name = "B".into();
    let offer = a.create_offer();
    let answer = b.accept_offer(&offer).expect("b accepts offer");
    a.accept_answer(&answer).expect("a accepts answer");

    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline && !(a.connected && b.connected) {
        a.pump();
        b.pump();
        std::thread::sleep(Duration::from_millis(5));
    }
    eprintln!("a.connected={} b.connected={}", a.connected, b.connected);
    assert!(a.connected && b.connected, "peers failed to connect");
}
