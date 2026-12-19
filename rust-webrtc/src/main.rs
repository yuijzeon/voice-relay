mod config;
mod cpa;
mod http;
mod media;
mod session;
mod wire;

use std::process::ExitCode;

use config::Config;
use cpa::CpaClient;
use media::WebRtcRelay;
use tokio::net::TcpListener;

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "voice_relay_webrtc=info".into()),
        )
        .init();
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("voice-relay: {message}");
            ExitCode::from(2)
        }
    }
}

async fn run() -> Result<(), &'static str> {
    let config = Config::from_env()?;
    let cpa = CpaClient::new(&config.cpa_origin, &config.cpa_key)?;
    let relay = config.live.then(|| WebRtcRelay::new(config.phone_ip));
    let app = http::router(&config.bridge_key, cpa, relay.clone());
    let listener = TcpListener::bind((config.host.as_str(), config.port))
        .await
        .map_err(|_| "Cannot bind VOICE_HOST and VOICE_PORT.")?;
    tracing::info!(address = ?listener.local_addr().ok(), live = config.live, "voice relay listening");
    let stopping = relay.clone();
    let result = axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            shutdown_signal().await;
            if let Some(relay) = stopping {
                relay.begin_shutdown();
            }
        })
        .await;
    if let Some(relay) = relay {
        relay.shutdown().await;
    }
    result.map_err(|_| "HTTP server stopped unexpectedly.")
}

async fn shutdown_signal() {
    #[cfg(unix)]
    if let Ok(mut terminate) =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
    {
        tokio::select! { _ = tokio::signal::ctrl_c() => {}, _ = terminate.recv() => {} }
        return;
    }
    let _ = tokio::signal::ctrl_c().await;
}
