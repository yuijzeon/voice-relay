use std::time::Duration;

use reqwest::{Client, StatusCode, Url, header};
use serde_json::{Value, json};
use uuid::Uuid;

pub(crate) const MAX_BODY: usize = 512 * 1024;

#[derive(Clone)]
pub(crate) struct CpaClient {
    http: Client,
    target: Url,
    authorization: header::HeaderValue,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum ExchangeError {
    #[error("upstream refused session")]
    Refused(StatusCode),
    #[error("upstream transport failed")]
    Transport(#[from] reqwest::Error),
    #[error("upstream returned invalid SDP")]
    InvalidAnswer,
}

impl CpaClient {
    pub(crate) fn new(origin: &str, key: &str) -> Result<Self, &'static str> {
        let target = Url::parse(&format!(
            "{}/v1/realtime/calls",
            origin.trim_end_matches('/')
        ))
        .ok()
        .filter(|url| {
            matches!(url.scheme(), "http" | "https")
                && url.has_host()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
        })
        .ok_or("Invalid CPA_ORIGIN.")?;
        let mut authorization = header::HeaderValue::from_str(&format!("Bearer {key}"))
            .map_err(|_| "Invalid CPA credential.")?;
        authorization.set_sensitive(true);
        let http = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(22))
            .build()
            .map_err(|_| "Cannot configure CPA HTTP client.")?;
        Ok(Self {
            http,
            target,
            authorization,
        })
    }

    pub(crate) async fn exchange(
        &self,
        sdp: String,
        call: &str,
        requested: &Value,
    ) -> Result<(String, String), ExchangeError> {
        let mut response = self
            .http
            .post(self.target.clone())
            .header(header::AUTHORIZATION, self.authorization.clone())
            .header("OpenAI-Alpha", "quicksilver=v2")
            .header("session-id", call)
            .header("thread-id", call)
            .header("x-session-id", call)
            .json(&json!({"sdp":sdp,"session":session_options(requested)}))
            .send()
            .await?;
        if !response.status().is_success() {
            return Err(ExchangeError::Refused(response.status()));
        }
        let id = response
            .headers()
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim_end_matches('/').rsplit('/').next())
            .filter(|id| valid_id(id))
            .unwrap_or(call)
            .to_owned();
        if response
            .content_length()
            .is_some_and(|n| n > MAX_BODY as u64)
        {
            return Err(ExchangeError::InvalidAnswer);
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            if chunk.len() > MAX_BODY - body.len() {
                return Err(ExchangeError::InvalidAnswer);
            }
            body.extend_from_slice(&chunk);
        }
        let answer = String::from_utf8(body)
            .ok()
            .filter(|s| s.starts_with("v=0"))
            .ok_or(ExchangeError::InvalidAnswer)?;
        Ok((answer, id))
    }
}

pub(crate) fn new_call_id() -> String {
    Uuid::new_v4().to_string()
}

fn valid_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn session_options(input: &Value) -> Value {
    let mut options = json!({"model":"gpt-live-1.1-codex","delegation":{"type":"client"}});
    if let Some(value) = input["instructions"].as_str() {
        options["instructions"] = json!(value);
    }
    if let Some(items) = input["input"].as_array().filter(|items| !items.is_empty()) {
        options["initial_items"] = json!(items);
    }
    if let Some(
        voice @ ("sol" | "arbor" | "breeze" | "cove" | "ember" | "maple" | "spruce" | "vale"),
    ) = input["audio"]["output"]["voice"].as_str()
    {
        options["audio"] = json!({"output":{"voice":voice}});
    }
    options
}
