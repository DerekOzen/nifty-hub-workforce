//! HTTP transport to the Nifty Hub endpoint, behind a trait so the engine can be tested offline.

use crate::api::Request;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use std::time::Duration;

#[derive(Debug, Clone, PartialEq)]
pub enum ApiError {
    /// No connection, DNS failure, timeout. Retry with backoff.
    Network(String),
    /// 401: device revoked or enrolment code invalid. Never retried in a loop.
    Unauthorized(String),
    /// 5xx or an unreadable 2xx body. Keep everything and retry.
    Server(u16, String),
    /// Any other 4xx. The payload is dropped and logged so it can't block the queue.
    Client(u16, String),
}

impl ApiError {
    pub fn is_retryable(&self) -> bool {
        matches!(self, ApiError::Network(_) | ApiError::Server(..))
    }
    pub fn message(&self) -> &str {
        match self {
            ApiError::Network(m) | ApiError::Unauthorized(m) | ApiError::Server(_, m) | ApiError::Client(_, m) => m,
        }
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ApiError::Network(m) => write!(f, "network error: {m}"),
            ApiError::Unauthorized(m) => write!(f, "unauthorized: {m}"),
            ApiError::Server(c, m) => write!(f, "server error {c}: {m}"),
            ApiError::Client(c, m) => write!(f, "rejected {c}: {m}"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Reply {
    pub body: serde_json::Value,
    /// From the HTTP `Date` header, used to correct local clock drift before the first heartbeat.
    pub server_date: Option<DateTime<Utc>>,
    /// Local time when the request was sent and when the reply arrived (for drift correction).
    pub sent_local: DateTime<Utc>,
    pub received_local: DateTime<Utc>,
}

#[async_trait]
pub trait Transport: Send + Sync {
    async fn call(&self, token: Option<&str>, req: &Request) -> Result<Reply, ApiError>;
}

pub struct HttpTransport {
    client: reqwest::Client,
    endpoint: String,
}

impl HttpTransport {
    pub fn new(endpoint: impl Into<String>, agent_version: &str) -> anyhow::Result<Self> {
        let os = if cfg!(target_os = "macos") { "macOS" } else { "Windows" };
        let client = reqwest::Client::builder()
            .user_agent(format!("NiftyHubWorkforce/{agent_version} ({os})"))
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(60))
            .build()?;
        Ok(Self { client, endpoint: endpoint.into() })
    }
}

/// Pulls `{ "error": "..." }` out of an error body, without ever echoing request content.
fn error_message(body: &str) -> String {
    serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(|s| s.to_string()))
        .unwrap_or_else(|| {
            let t: String = body.chars().take(200).collect();
            if t.trim().is_empty() {
                "no details".into()
            } else {
                t
            }
        })
}

#[async_trait]
impl Transport for HttpTransport {
    async fn call(&self, token: Option<&str>, req: &Request) -> Result<Reply, ApiError> {
        let sent_local = Utc::now();
        let mut rb = self.client.post(&self.endpoint).json(req);
        if let Some(t) = token {
            rb = rb.bearer_auth(t);
        }
        let resp = rb.send().await.map_err(|e| ApiError::Network(e.without_url().to_string()))?;
        let received_local = Utc::now();
        let status = resp.status().as_u16();
        let server_date = resp
            .headers()
            .get(reqwest::header::DATE)
            .and_then(|h| h.to_str().ok())
            .and_then(|s| httpdate::parse_http_date(s).ok())
            .map(DateTime::<Utc>::from);
        let text = resp.text().await.map_err(|e| ApiError::Network(e.without_url().to_string()))?;
        match status {
            200..=299 => {
                let body = if text.trim().is_empty() {
                    serde_json::Value::Object(Default::default())
                } else {
                    serde_json::from_str(&text)
                        .map_err(|_| ApiError::Server(status, "response was not JSON".into()))?
                };
                Ok(Reply { body, server_date, sent_local, received_local })
            }
            401 => Err(ApiError::Unauthorized(error_message(&text))),
            400..=499 => Err(ApiError::Client(status, error_message(&text))),
            _ => Err(ApiError::Server(status, error_message(&text))),
        }
    }
}
