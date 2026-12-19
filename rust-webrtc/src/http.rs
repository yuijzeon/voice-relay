#[cfg(test)]
mod tests;

use std::{sync::Arc, time::Duration};

use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Request, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::{Value, json};
use subtle::ConstantTimeEq;

use crate::{
    cpa::{CpaClient, ExchangeError, MAX_BODY, new_call_id},
    media::{SetupError, WebRtcRelay},
};

#[derive(Clone)]
struct Signaling {
    bridge_auth: Arc<[u8]>,
    cpa: CpaClient,
    relay: Option<WebRtcRelay>,
}

pub(crate) fn router(bridge: &str, cpa: CpaClient, relay: Option<WebRtcRelay>) -> Router {
    Router::new()
        .route("/healthz", get(health).head(not_found))
        .route("/v1/live/sessions", post(open))
        .fallback(not_found)
        .method_not_allowed_fallback(not_found)
        .with_state(Signaling {
            bridge_auth: format!("Bearer {bridge}").into_bytes().into(),
            cpa,
            relay,
        })
}

fn json_response(status: StatusCode, value: Value) -> Response {
    (status, [(header::CACHE_CONTROL, "no-store")], Json(value)).into_response()
}

fn error(status: StatusCode, message: &str) -> Response {
    json_response(status, json!({"error": message}))
}

async fn not_found() -> Response {
    error(StatusCode::NOT_FOUND, "not found")
}

async fn health() -> Response {
    json_response(
        StatusCode::OK,
        json!({"status":"ok","upstream_checked":false}),
    )
}

async fn open(State(state): State<Signaling>, request: Request) -> Response {
    let headers = request.headers();
    if !headers
        .get(header::AUTHORIZATION)
        .is_some_and(|actual| bool::from(actual.as_bytes().ct_eq(&state.bridge_auth)))
    {
        return error(StatusCode::UNAUTHORIZED, "invalid bridge credential");
    }
    let size = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);
    if headers.contains_key(header::TRANSFER_ENCODING) || size == 0 {
        return error(StatusCode::BAD_REQUEST, "invalid body size");
    }
    if size > MAX_BODY as u64 {
        return error(StatusCode::PAYLOAD_TOO_LARGE, "invalid body size");
    }
    let Ok(Ok(bytes)) = tokio::time::timeout(
        Duration::from_secs(10),
        to_bytes(request.into_body(), MAX_BODY),
    )
    .await
    else {
        return error(StatusCode::BAD_REQUEST, "invalid body size");
    };
    let invalid_offer = || error(StatusCode::BAD_REQUEST, "invalid WebRTC session offer");
    let Ok(root) = serde_json::from_slice::<Value>(&bytes) else {
        return invalid_offer();
    };
    let transport = &root["transport"];
    let Some(offer) = transport["sdp"]
        .as_str()
        .filter(|s| s.starts_with("v=0") && transport["type"] == "webrtc")
    else {
        return invalid_offer();
    };
    let call = new_call_id();
    let options = root["session"].clone();
    let exchange = move |sdp| async move { state.cpa.exchange(sdp, &call, &options).await };
    let (protocol, result) = match &state.relay {
        Some(relay) => ("live", relay.open(offer.to_owned(), exchange).await),
        None => (
            "frameless_bidi",
            exchange(offer.to_owned()).await.map_err(SetupError::from),
        ),
    };
    match result {
        Ok((answer, id)) if answer.starts_with("v=0") && answer.len() <= MAX_BODY => json_response(
            StatusCode::OK,
            json!({
                "protocol":protocol,"session":{"id":id},"transport":{"type":"webrtc","sdp":answer},
            }),
        ),
        Ok(_) | Err(SetupError::Cpa(ExchangeError::InvalidAnswer)) => {
            error(StatusCode::BAD_GATEWAY, "CPA returned no valid SDP answer")
        }
        Err(SetupError::Cpa(ExchangeError::Refused(status))) => error(
            if status.is_client_error() || status.is_server_error() {
                status
            } else {
                StatusCode::BAD_GATEWAY
            },
            "CPA refused session",
        ),
        Err(failure) => {
            // Never include outbound URLs, HTTP payloads, SDP or credentials in logs.
            tracing::warn!(stage = failure.stage(), "voice relay setup failed");
            error(StatusCode::BAD_GATEWAY, "WebRTC relay setup failed")
        }
    }
}
