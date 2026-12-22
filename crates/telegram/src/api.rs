//! Calls Bot API methods and turns Telegram's errors into shared ones.

use crate::wire::{Method, Outcome};
use messaging_core::{ErrorCode, MessagingError, Result};
use messaging_http::{
    client, execute, lost, multipart, refused, segment, status_error, Client, Effect, Endpoint,
    RequestBuilder, MAX_JSON_BYTES,
};
use serde_json::Value;
use std::time::Duration;

/// Longer than any poll, and enough for the largest upload.
const TIMEOUT: Duration = Duration::from_secs(120);

pub(crate) struct Api {
    http: Client,
    base: Endpoint,
    token: String,
}

/// A failed call. Telegram's own words are kept for the few cases where only
/// they tell what happened; they are never shown.
pub(crate) struct Failure {
    pub error: MessagingError,
    pub status: u16,
    pub description: String,
}

impl From<MessagingError> for Failure {
    fn from(error: MessagingError) -> Self {
        Self { error, status: 0, description: String::new() }
    }
}

impl From<Failure> for MessagingError {
    fn from(failure: Failure) -> Self {
        failure.error
    }
}

/// Telegram answers most refusals with 400 and explains only in words.
fn bad_request(description: &str) -> ErrorCode {
    let has = |parts: &[&str]| parts.iter().any(|part| description.contains(part));
    if has(&["not found", "message_id_invalid", "upgraded to a supergroup"]) {
        ErrorCode::NotFound
    } else if has(&["too long", "too big", "too large"]) {
        ErrorCode::SizeLimit
    } else if has(&[
        "not enough rights",
        "forbidden",
        "can't be",
        "have no rights",
        "admin_required",
    ]) {
        ErrorCode::Permission
    } else if has(&["reaction_invalid", "empty", "invalid"]) {
        ErrorCode::Invalid
    } else {
        ErrorCode::Rejected
    }
}

impl Api {
    pub fn new(base: &str, token: String) -> Result<Self> {
        // The token becomes part of the address, so its shape matters.
        let shape = |(id, secret): (&str, &str)| {
            !id.is_empty()
                && id.chars().all(|c| c.is_ascii_digit())
                && !secret.is_empty()
                && secret.chars().all(|c| c.is_ascii_alphanumeric() || "_-".contains(c))
        };
        if !token.split_once(':').is_some_and(shape) {
            return Err(MessagingError::new(ErrorCode::Authentication));
        }
        Ok(Self { http: client(TIMEOUT)?, base: Endpoint::new(base)?, token })
    }

    fn post<M: Method>(&self) -> RequestBuilder {
        self.http.post(self.base.join(&format!("/bot{}/{}", self.token, M::NAME)))
    }

    pub async fn call<M: Method>(&self, request: &M) -> std::result::Result<M::Reply, Failure> {
        self.run::<M>(self.post::<M>().json(request)).await
    }

    /// The same call as a form, with the files its `attach://` values name.
    pub async fn upload<M: Method>(
        &self,
        request: &M,
        files: Vec<(String, multipart::Part)>,
    ) -> std::result::Result<M::Reply, Failure> {
        let invalid = || MessagingError::new(ErrorCode::Invalid);
        let Ok(Value::Object(fields)) = serde_json::to_value(request) else {
            return Err(invalid().into());
        };
        let mut form = multipart::Form::new();
        for (name, value) in fields {
            let value = match value {
                Value::String(text) => text,
                other => other.to_string(),
            };
            form = form.text(name, value);
        }
        for (name, part) in files {
            form = form.part(name, part);
        }
        self.run::<M>(self.post::<M>().multipart(form)).await
    }

    async fn run<M: Method>(
        &self,
        request: RequestBuilder,
    ) -> std::result::Result<M::Reply, Failure> {
        let effect = if M::WRITES { Effect::Write } else { Effect::Read };
        let response = execute(request, effect, MAX_JSON_BYTES).await?;
        let outcome: Outcome = match serde_json::from_slice(&response.body) {
            Ok(outcome) => outcome,
            Err(_) if response.ok() => return Err(lost(ErrorCode::Protocol, effect).into()),
            Err(_) => return Err(status_error(response.status, effect, None).into()),
        };
        if outcome.ok {
            let reply = outcome.result.and_then(|result| serde_json::from_value(result).ok());
            return reply.ok_or_else(|| lost(ErrorCode::Protocol, effect).into());
        }
        let status = outcome.error_code.unwrap_or(response.status);
        let description = outcome.description.unwrap_or_default().to_lowercase();
        let wait = outcome.parameters.and_then(|p| p.retry_after).map(Duration::from_secs);
        let error = match status {
            400 => refused(bad_request(&description), effect, None),
            status => status_error(status, effect, wait),
        };
        Err(Failure { error, status, description })
    }

    /// `path` is a `file_path` from `getFile`.
    pub async fn download(&self, path: &str, max_bytes: usize) -> Result<Vec<u8>> {
        if path.split('/').any(|part| matches!(part, "" | "." | "..")) {
            return Err(MessagingError::new(ErrorCode::Protocol));
        }
        let path: Vec<_> = path.split('/').map(segment).collect();
        let url = self.base.join(&format!("/file/bot{}/{}", self.token, path.join("/")));
        let response = execute(self.http.get(url), Effect::Read, max_bytes).await?;
        match response.status {
            200 => Ok(response.body),
            status => Err(status_error(status, Effect::Read, response.retry_after())),
        }
    }
}
