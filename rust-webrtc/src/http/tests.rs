use super::*;
use axum::http::Method;
use tokio::{net::TcpListener, task::JoinHandle};

async fn serve(app: Router) -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (origin, task)
}

#[tokio::test]
async fn only_get_is_a_health_check() {
    let (origin, task) = serve(router(
        "bridge",
        CpaClient::new("http://127.0.0.1:1", "fixture-upstream").unwrap(),
        None,
    ))
    .await;
    let response = reqwest::Client::new()
        .request(Method::HEAD, format!("{origin}/healthz"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    task.abort();
}

#[tokio::test]
async fn frameless_exchange_preserves_contract_without_using_bridge_credential_upstream() {
    let (upstream, upstream_task) = serve(Router::new().route("/v1/realtime/calls", post(
        |headers: axum::http::HeaderMap, Json(body): Json<Value>| async move {
            assert_eq!(headers[header::AUTHORIZATION], "Bearer fixture-upstream");
            assert_eq!(headers["openai-alpha"], "quicksilver=v2");
            let id = headers["session-id"].to_str().unwrap();
            assert!(uuid::Uuid::parse_str(id).is_ok());
            assert_eq!(headers["thread-id"], id);
            assert_eq!(headers["x-session-id"], id);
            assert_eq!(body, json!({"sdp":"v=0\r\nfixture offer","session":{
                "model":"gpt-live-1.1-codex","delegation":{"type":"client"},"instructions":"hello",
                "initial_items":[{"type":"fixture"}],"audio":{"output":{"voice":"sol"}},
            }}));
            (StatusCode::CREATED, [(header::LOCATION, "/v1/realtime/calls/call_123")], "v=0\r\nfixture answer")
        },
    ))).await;
    let (origin, task) = serve(router(
        "bridge",
        CpaClient::new(&upstream, "fixture-upstream").unwrap(),
        None,
    ))
    .await;
    let response = reqwest::Client::new().post(format!("{origin}/v1/live/sessions")).bearer_auth("bridge")
        .json(&json!({"transport":{"type":"webrtc","sdp":"v=0\r\nfixture offer"},"session":{
            "instructions":"hello","input":[{"type":"fixture"}],"audio":{"output":{"voice":"sol"}},"model":"ignored",
        }})).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(
        response.json::<Value>().await.unwrap(),
        json!({"protocol":"frameless_bidi","session":{"id":"call_123"},"transport":{"type":"webrtc","sdp":"v=0\r\nfixture answer"}})
    );
    task.abort();
    upstream_task.abort();
}
