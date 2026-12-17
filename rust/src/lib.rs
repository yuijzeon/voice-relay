//! voice-relay-rust — a standalone Rust spike replicating the Go voice relay
//! (WebRTC audio passthrough +
//! "oai-events" data-channel translation + HTTP signalling).

pub mod loopback;
pub mod relay;
pub mod server;
pub mod wire;
