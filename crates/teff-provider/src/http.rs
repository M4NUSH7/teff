//! HTTP plumbing shared by the adapters: the client, retry before the first stream byte,
//! error classification of failed responses, and the SSE event stream.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use eventsource_stream::{EventStreamError, Eventsource};
use futures_util::{Stream, StreamExt};
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use reqwest::{Client, Method, Request, Response, StatusCode};

use crate::error::ProviderError;
use crate::keys::Secret;
use crate::provider::ProviderEntry;

/// teff identifies itself by name; gateways such as OpenCode Go ask clients not to send a
/// generic HTTP-library user agent.
pub const USER_AGENT: &str = concat!("teff/", env!("CARGO_PKG_VERSION"));

/// The shared client. TLS is configured through reqwest's own rustls backend; nothing
/// installs a process-wide crypto provider.
pub fn client() -> Result<Client, ProviderError> {
    Client::builder()
        .tls_backend_rustls()
        .user_agent(USER_AGENT)
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(300))
        .build()
        .map_err(|e| ProviderError::Network {
            detail: e.to_string(),
        })
}

/// Transient failures retry `retries` times with doubling backoff, and only before the
/// response arrives: once a stream has started, nothing retries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    pub retries: u32,
    pub backoff: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        RetryPolicy {
            retries: 2,
            backoff: Duration::from_millis(500),
        }
    }
}

/// Turns a failed response (status, headers, redacted body) into an error. Most formats use
/// [`classify`]; Gemini passes `classify_gemini`.
pub type Classifier = fn(StatusCode, &HeaderMap, &str, SystemTime) -> ProviderError;

/// Sends `request` (rebuilt for each attempt) and returns a successful response, or the
/// error `classify` makes of it. Error text has `key` redacted. This is the only retry
/// loop: every adapter goes through it.
pub async fn send(
    client: &Client,
    provider: &str,
    build: impl Fn() -> Result<Request, ProviderError>,
    policy: RetryPolicy,
    key: Option<&Secret>,
    classify: Classifier,
) -> Result<Response, ProviderError> {
    let mut attempt = 0;
    loop {
        let request = build()?;
        // [SOT:provider:pace-seam] Every attempt shares the provider's configured request spacing.
        crate::pace::wait_configured(provider).await;
        let err = match client.execute(request).await {
            Ok(resp) if resp.status().is_success() => return Ok(resp),
            Ok(resp) => failed(resp, key, classify).await,
            Err(e) => network(&e, key),
        };
        if !err.is_transient() || attempt >= policy.retries {
            return Err(err);
        }
        tokio::time::sleep(policy.backoff * 2u32.pow(attempt)).await;
        attempt += 1;
    }
}

async fn failed(resp: Response, key: Option<&Secret>, classify: Classifier) -> ProviderError {
    let status = resp.status();
    let headers = resp.headers().clone();
    let body = resp.text().await.unwrap_or_default();
    let body = match key {
        Some(k) => k.redact(&body),
        None => body,
    };
    classify(status, &headers, &body, SystemTime::now())
}

/// The OpenCode session header (OpenCode Go "Where can I use it?" documentation): Zen and Go
/// route and cache by a stable per-conversation id.
pub const OPENCODE_SESSION_HEADER: &str = "x-opencode-session";

/// Whether `entry` is an OpenCode gateway, which wants [`OPENCODE_SESSION_HEADER`].
pub fn is_opencode(entry: &ProviderEntry) -> bool {
    entry.id.starts_with("opencode") || entry.base_url.contains("opencode.ai")
}

/// An id for requests that carry no session of their own; stable for one adapter instance.
pub fn fallback_session() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!("teff-{:x}-{:x}", std::process::id(), nanos)
}

/// How an adapter's key goes on the wire.
#[derive(Debug, Clone, Copy)]
pub enum KeyHeader {
    /// `Authorization: Bearer <key>`
    Bearer,
    /// `<name>: <key>`
    Named(&'static str),
}

/// A request to `url` with the provider's configured headers and the key header (marked
/// sensitive, so `Debug` of the request never prints it).
pub fn request(
    entry: &ProviderEntry,
    key: Option<&Secret>,
    key_header: KeyHeader,
    method: Method,
    url: &str,
) -> Result<Request, ProviderError> {
    let url = url.parse().map_err(|_| ProviderError::BadRequest {
        message: format!("invalid URL `{url}`"),
    })?;
    let mut request = Request::new(method, url);
    let headers = request.headers_mut();
    for (name, value) in &entry.headers {
        let name =
            HeaderName::from_bytes(name.as_bytes()).map_err(|_| ProviderError::BadRequest {
                message: format!("invalid header name `{name}`"),
            })?;
        let value = HeaderValue::from_str(value).map_err(|_| ProviderError::BadRequest {
            message: format!("invalid value for header `{name}`"),
        })?;
        headers.insert(name, value);
    }
    if let Some(key) = key {
        let (name, text) = match key_header {
            KeyHeader::Bearer => (AUTHORIZATION, format!("Bearer {}", key.expose())),
            KeyHeader::Named(name) => (HeaderName::from_static(name), key.expose().to_string()),
        };
        let mut value = HeaderValue::from_str(&text).map_err(|_| ProviderError::Auth)?;
        value.set_sensitive(true);
        headers.insert(name, value);
    }
    Ok(request)
}

/// A JSON `POST`: [`request`] plus `content-type`, any `extra` fixed headers, the OpenCode
/// session header where the gateway wants one, and the body. `session` is the request's
/// session id; `fallback` is used when it has none.
#[allow(clippy::too_many_arguments)]
pub fn post_json(
    entry: &ProviderEntry,
    key: Option<&Secret>,
    key_header: KeyHeader,
    url: &str,
    body: &str,
    session: Option<&str>,
    fallback: &str,
    extra: &[(&'static str, &'static str)],
) -> Result<Request, ProviderError> {
    let mut request = request(entry, key, key_header, Method::POST, url)?;
    let headers = request.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    for (name, value) in extra {
        headers.insert(
            HeaderName::from_static(name),
            HeaderValue::from_static(value),
        );
    }
    if is_opencode(entry) {
        let value = HeaderValue::from_str(session.unwrap_or(fallback)).map_err(|_| {
            ProviderError::BadRequest {
                message: "session id is not a valid header value".into(),
            }
        })?;
        headers.insert(HeaderName::from_static(OPENCODE_SESSION_HEADER), value);
    }
    *request.body_mut() = Some(body.to_string().into());
    Ok(request)
}

pub fn network(e: &reqwest::Error, key: Option<&Secret>) -> ProviderError {
    let mut detail = e.to_string();
    let mut source = std::error::Error::source(e);
    while let Some(s) = source {
        detail.push_str(": ");
        detail.push_str(&s.to_string());
        source = s.source();
    }
    let detail = match key {
        Some(k) => k.redact(&detail),
        None => detail,
    };
    ProviderError::Network { detail }
}

/// The `data` payloads of a server-sent event stream. Comment lines are skipped.
pub fn sse_data(resp: Response) -> impl Stream<Item = Result<String, ProviderError>> + Send {
    resp.bytes_stream().eventsource().map(|event| match event {
        Ok(event) => Ok(event.data),
        Err(EventStreamError::Transport(e)) => Err(network(&e, None)),
        Err(EventStreamError::Utf8(e)) => Err(ProviderError::Decode {
            detail: e.to_string(),
        }),
        Err(EventStreamError::Parser(e)) => Err(ProviderError::Decode {
            detail: e.to_string(),
        }),
    })
}
