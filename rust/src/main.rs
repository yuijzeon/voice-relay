//! voice-relay-rust CLI.
//!
//!   voice-relay-rust loopback          run the full loopback verification
//!   voice-relay-rust serve --addr HOST:PORT --bridge-key KEY \
//!       --cpa-origin URL [--cpa-key KEY] [--ice-ip IP]
//!                                      run the HTTP signaling server

use std::sync::Arc;
use std::time::Duration;

use voice_relay_rust::{loopback, relay, server};

struct StdLog;
impl log::Log for StdLog {
    fn enabled(&self, m: &log::Metadata) -> bool {
        m.level() <= log::Level::Debug
    }
    fn log(&self, record: &log::Record) {
        if self.enabled(record.metadata()) {
            eprintln!("[{} {}] {}", record.level(), record.target(), record.args());
        }
    }
    fn flush(&self) {}
}

fn main() {
    log::set_logger(&StdLog).ok();
    log::set_max_level(if std::env::var_os("VR_TRACE").is_some() {
        log::LevelFilter::Debug
    } else {
        log::LevelFilter::Warn
    });
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(|s| s.as_str()) {
        Some("loopback") => {
            println!("== media loopback ==");
            let media = loopback::run_media_loopback();
            println!("\n== http parity ==");
            let http = loopback::run_http_parity();
            let ok = media.all_ok() && http.all_ok();
            println!("\noverall: {}", if ok { "PASS" } else { "FAIL" });
            std::process::exit(if ok { 0 } else { 1 });
        }
        Some("serve") => {
            let mut addr = "127.0.0.1:8080".to_string();
            let mut bridge_key = String::new();
            let mut cpa_origin = String::new();
            let mut cpa_key = String::new();
            let mut ice_ip = String::new();
            // Use mounted secret files so credentials need not appear in argv.
            if let Some(dir) = std::env::var_os("VOICE_SECRET_DIR") {
                let read = |name| {
                    std::fs::read_to_string(std::path::Path::new(&dir).join(name))
                        .map(|value| value.trim().to_owned())
                        .unwrap_or_default()
                };
                bridge_key = read("bridge_key");
                cpa_key = read("cpa_key");
                if bridge_key.is_empty() || cpa_key.is_empty() {
                    eprintln!("VOICE_SECRET_DIR requires readable, nonempty bridge_key and cpa_key files");
                    std::process::exit(2);
                }
            }
            let mut i = 2;
            while i < args.len() {
                if i + 1 >= args.len() {
                    eprintln!("missing value for {}", args[i]);
                    std::process::exit(2);
                }
                match args[i].as_str() {
                    "--addr" => {
                        addr = args[i + 1].clone();
                        i += 2;
                    }
                    "--bridge-key" => {
                        bridge_key = args[i + 1].clone();
                        i += 2;
                    }
                    "--cpa-origin" => {
                        cpa_origin = args[i + 1].clone();
                        i += 2;
                    }
                    "--cpa-key" => {
                        cpa_key = args[i + 1].clone();
                        i += 2;
                    }
                    "--ice-ip" => {
                        ice_ip = args[i + 1].clone();
                        i += 2;
                    }
                    other => {
                        eprintln!("unknown flag {other}");
                        std::process::exit(2);
                    }
                }
            }
            if bridge_key.is_empty() || cpa_origin.is_empty() {
                eprintln!("usage: serve --addr HOST:PORT --bridge-key KEY --cpa-origin URL [--cpa-key KEY] [--ice-ip IP]");
                std::process::exit(2);
            }
            let relay_fn: server::RelayFunc = Arc::new(move |client_offer, exchange: relay::Exchange<'_>| {
                let mut session =
                    relay::RelaySession::new(&ice_ip).map_err(server::RelayError::Other)?;
                let result = session.open(&client_offer, exchange)?;
                std::thread::spawn(move || {
                    session.run(Duration::from_secs(20), Duration::from_secs(3600));
                });
                Ok(result)
            });
            let srv = server::Server::new(&bridge_key, &cpa_key, &cpa_origin, Some(relay_fn));
            if let Err(e) = srv.serve(&addr) {
                eprintln!("serve: {e}");
                std::process::exit(1);
            }
        }
        _ => {
            eprintln!(
                "usage: voice-relay-rust <loopback|serve> [args]\n\
                 \n\
                 commands:\n\
                 \x20 loopback   run bidirectional RTP + text-event + HTTP parity verification\n\
                 \x20 serve      run the HTTP signaling server"
            );
            std::process::exit(2);
        }
    }
}
