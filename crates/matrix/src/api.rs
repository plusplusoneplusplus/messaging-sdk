//! Calls to the homeserver and its errors as shared ones.

use crate::wire::ApiError;
use messaging_core::{ErrorCode, MessagingError, Result};
use messaging_http::{
    check_url, client, execute, header, lost, refused, status_error, Client, Effect, Endpoint,
    Method, RequestBuilder,
};
use serde::{de::DeserializeOwned, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(120);
/// The first sync of an account with many rooms is large.
const MAX_BYTES: usize = 32 * 1024 * 1024;

pub(crate) struct Api {
    http: Client,
    base: Endpoint,
    token: String,
    sent: AtomicU64,
}

impl Api {
    pub fn new(base: &str, token: String) -> Result<Self> {
        Ok(Self {
            http: client(TIMEOUT)?,
            base: Endpoint::new(base)?,
            token,
            sent: AtomicU64::new(0),
        })
    }

    /// A transaction id: the server ignores a second write with the same one.
    pub fn transaction(&self) -> String {
        let now = chrono::Utc::now().timestamp_micros();
        format!("{now}.{}.{}", std::process::id(), self.sent.fetch_add(1, Ordering::Relaxed))
    }

    pub fn request(&self, method: Method, path: &str) -> RequestBuilder {
        self.http.request(method, self.base.join(path)).bearer_auth(&self.token)
    }

    async fn run<T: DeserializeOwned>(&self, request: RequestBuilder, effect: Effect) -> Result<T> {
        let response = execute(request, effect, MAX_BYTES).await?;
        if response.ok() {
            return serde_json::from_slice(&response.body)
                .map_err(|_| lost(ErrorCode::Protocol, effect));
        }
        let error: ApiError = serde_json::from_slice(&response.body).unwrap_or_default();
        if error.errcode == "M_DUPLICATE_ANNOTATION" {
            // The reaction is already there, which is what was asked for.
            return serde_json::from_value(serde_json::json!({ "event_id": "" }))
                .map_err(|_| refused(ErrorCode::Rejected, effect, None));
        }
        let wait =
            response.retry_after().or_else(|| error.retry_after_ms.map(Duration::from_millis));
        Err(match error.errcode.as_str() {
            "M_UNKNOWN_TOKEN" | "M_MISSING_TOKEN" | "M_USER_DEACTIVATED" | "M_USER_LOCKED" => {
                refused(ErrorCode::Authentication, effect, None)
            }
            "M_LIMIT_EXCEEDED" => refused(ErrorCode::RateLimited, effect, wait),
            "M_FORBIDDEN" => refused(ErrorCode::Permission, effect, None),
            "M_NOT_FOUND" => refused(ErrorCode::NotFound, effect, None),
            "M_TOO_LARGE" => refused(ErrorCode::SizeLimit, effect, None),
            "M_INVALID_PARAM" | "M_BAD_JSON" | "M_MISSING_PARAM" => {
                refused(ErrorCode::Invalid, effect, None)
            }
            _ => status_error(response.status, effect, wait),
        })
    }

    pub async fn read<T: DeserializeOwned>(&self, request: RequestBuilder) -> Result<T> {
        self.run(request, Effect::Read).await
    }

    pub async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        self.read(self.request(Method::GET, path)).await
    }

    pub async fn write<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: &impl Serialize,
    ) -> Result<T> {
        self.run(self.request(method, path).json(body), Effect::Write).await
    }

    /// Fetches a file, following one redirect to wherever the homeserver
    /// keeps its files. The token stays with the homeserver.
    pub async fn download(&self, path: &str, max_bytes: usize) -> Result<Vec<u8>> {
        let mut response =
            execute(self.request(Method::GET, path), Effect::Read, max_bytes).await?;
        if matches!(response.status, 307 | 308) {
            let location = response.headers.get(header::LOCATION).and_then(|l| l.to_str().ok());
            let url = location
                .and_then(|l| check_url(l).ok())
                .ok_or_else(|| MessagingError::new(ErrorCode::Protocol))?;
            response = execute(self.http.get(url), Effect::Read, max_bytes).await?;
        }
        match response.status {
            200 => Ok(response.body),
            status => Err(status_error(status, Effect::Read, response.retry_after())),
        }
    }
}
