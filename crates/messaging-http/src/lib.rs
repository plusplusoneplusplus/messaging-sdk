//! HTTP and WebSocket transport for adapters over a public web API.
//!
//! Rules every adapter gets from here: HTTPS only (plain HTTP and `ws` are
//! accepted for loopback, so tests can use a local mock server), no redirects,
//! no automatic retries, bounded bodies, and errors that carry delivery
//! evidence but never a URL, a token or provider text.

mod socket;

pub use reqwest::{header, multipart, Client, Method, RequestBuilder};
pub use socket::{connect, Frame, Socket};
pub use url::Url;

use messaging_core::{Delivery, ErrorCode, MessagingError, Result};
use reqwest::header::HeaderMap;
use serde::de::DeserializeOwned;
use std::time::{Duration, SystemTime};

/// Largest JSON response an adapter accepts.
pub const MAX_JSON_BYTES: usize = 4 * 1024 * 1024;

fn is_loopback(url: &Url) -> bool {
    match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        _ => false,
    }
}

/// Checks a URL the adapter is about to use. Encrypted schemes are always
/// accepted; plain ones only for a loopback address. Credentials in the URL
/// are refused.
pub fn check_url(url: &str) -> Result<Url> {
    let url = Url::parse(url).map_err(|_| MessagingError::new(ErrorCode::Configuration))?;
    let secure = matches!(url.scheme(), "https" | "wss");
    let local = matches!(url.scheme(), "http" | "ws") && is_loopback(&url);
    let clean = url.username().is_empty() && url.password().is_none() && url.host().is_some();
    if (secure || local) && clean {
        Ok(url)
    } else {
        Err(MessagingError::new(ErrorCode::Configuration))
    }
}

/// A base URL checked by [`check_url`], without a trailing slash.
#[derive(Clone)]
pub struct Endpoint(String);

impl Endpoint {
    pub fn new(url: &str) -> Result<Self> {
        Ok(Self(check_url(url)?.as_str().trim_end_matches('/').to_owned()))
    }
    /// `path` starts with `/` and is already encoded.
    pub fn join(&self, path: &str) -> String {
        format!("{}{path}", self.0)
    }
}

/// Fills a route's `{braces}` in order, encoding each value.
pub fn route(pattern: &str, values: &[&str]) -> String {
    let mut out = String::new();
    let mut values = values.iter();
    for part in pattern.split('/').skip(1) {
        out.push('/');
        match part.starts_with('{').then(|| values.next()).flatten() {
            Some(value) => out.push_str(&segment(value)),
            None => out.push_str(part),
        }
    }
    out
}

/// Percent-encodes one path segment.
pub fn segment(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// A client that never redirects or retries.
pub fn client(timeout: Duration) -> Result<Client> {
    Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(Duration::from_secs(10))
        .timeout(timeout)
        .build()
        .map_err(|_| MessagingError::new(ErrorCode::Configuration))
}

/// Whether a request changes something, which decides what a failure means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    Read,
    Write,
}

pub struct Response {
    pub status: u16,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

impl Response {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
    /// Reads a JSON body. After a write, an unreadable answer leaves the
    /// outcome unknown.
    pub fn json<T: DeserializeOwned>(&self, effect: Effect) -> Result<T> {
        serde_json::from_slice(&self.body).map_err(|_| lost(ErrorCode::Protocol, effect))
    }
    pub fn retry_after(&self) -> Option<Duration> {
        retry_after(&self.headers)
    }
}

/// An error after the request may have reached the network.
pub fn lost(code: ErrorCode, effect: Effect) -> MessagingError {
    match effect {
        Effect::Read => MessagingError::new(code),
        Effect::Write => MessagingError::unknown(code),
    }
}

/// An error the provider answered with: the write did not happen.
pub fn refused(code: ErrorCode, effect: Effect, retry_after: Option<Duration>) -> MessagingError {
    MessagingError {
        code,
        delivery: match effect {
            Effect::Read => Delivery::NotAttempted,
            Effect::Write => Delivery::Rejected,
        },
        retryable: code == ErrorCode::RateLimited,
        retry_after_ms: retry_after.map(|d| d.as_millis().min(u32::MAX as u128) as u32),
    }
}

/// The error for an HTTP status, when the body says nothing more precise.
pub fn status_error(status: u16, effect: Effect, retry_after: Option<Duration>) -> MessagingError {
    match status {
        401 => refused(ErrorCode::Authentication, effect, None),
        403 => refused(ErrorCode::Permission, effect, None),
        404 => refused(ErrorCode::NotFound, effect, None),
        413 => refused(ErrorCode::SizeLimit, effect, None),
        429 => refused(ErrorCode::RateLimited, effect, retry_after),
        408 | 504 => lost(ErrorCode::Timeout, effect),
        400..=499 => refused(ErrorCode::Rejected, effect, None),
        _ => lost(ErrorCode::Network, effect),
    }
}

/// `Retry-After` in seconds (whole or fractional) or as a date.
pub fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    let text = headers.get("retry-after")?.to_str().ok()?.trim();
    seconds(text.parse().ok()).or_else(|| {
        httpdate::parse_http_date(text)
            .ok()
            .map(|date| date.duration_since(SystemTime::now()).unwrap_or_default())
    })
}

/// A provider's "retry after" number of seconds, if it is a usable one.
pub fn seconds(value: Option<f64>) -> Option<Duration> {
    value.and_then(|s| Duration::try_from_secs_f64(s).ok())
}

/// Sends one request once. Any status is returned; error bodies are cut at
/// 64 KB, and a success body over `max_bytes` is `SizeLimit`.
pub async fn execute(
    request: RequestBuilder,
    effect: Effect,
    max_bytes: usize,
) -> Result<Response> {
    let failed = |error: reqwest::Error| {
        if error.is_builder() {
            MessagingError::new(ErrorCode::Invalid)
        } else if error.is_connect() {
            // No connection, so nothing was sent.
            MessagingError::new(ErrorCode::Network)
        } else if error.is_timeout() {
            lost(ErrorCode::Timeout, effect)
        } else {
            lost(ErrorCode::Network, effect)
        }
    };
    let mut response = request.send().await.map_err(failed)?;
    let status = response.status().as_u16();
    let headers = response.headers().clone();
    let success = (200..300).contains(&status);
    if success && response.content_length().is_some_and(|n| n > max_bytes as u64) {
        return Err(lost(ErrorCode::SizeLimit, effect));
    }
    let limit = if success { max_bytes } else { 64 * 1024 };
    let mut body = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) if chunk.len() <= limit - body.len() => body.extend_from_slice(&chunk),
            Ok(Some(_)) if success => return Err(lost(ErrorCode::SizeLimit, effect)),
            Ok(Some(_)) | Ok(None) => break,
            // The status already says the request was refused.
            Err(_) if !success => break,
            Err(error) => return Err(failed(error)),
        }
    }
    Ok(Response { status, headers, body })
}

/// Reconnect delays: 1 s doubling to 60 s, with jitter so many clients do not
/// reconnect at once.
#[derive(Debug, Default)]
pub struct Backoff {
    failures: u32,
}

impl Backoff {
    pub fn reset(&mut self) {
        self.failures = 0;
    }
    pub fn next_delay(&mut self) -> Duration {
        let ceiling = 1000u64 << self.failures.min(6);
        self.failures = self.failures.saturating_add(1);
        let ceiling = ceiling.min(60_000);
        Duration::from_millis(ceiling / 2 + rand::random_range(0..=ceiling / 2))
    }
}

/// A random number in `[0, 1)`, for heartbeat jitter.
pub fn jitter() -> f64 {
    rand::random()
}

#[cfg(test)]
mod tests;
