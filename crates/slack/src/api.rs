//! Calls Web API methods and turns Slack's errors into shared ones.

use crate::wire::{Method, Outcome, Token};
use messaging_core::{ErrorCode, MessagingError, Result};
use messaging_http::{
    check_url, execute, lost, refused, status_error, Client, Effect, Endpoint, Url, MAX_JSON_BYTES,
};
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(30);
/// The only host that may receive the token besides the API itself.
const FILE_HOST: &str = "files.slack.com";

pub(crate) struct Api {
    http: Client,
    base: Endpoint,
    /// Set when the API itself is a local mock: its host may serve files too.
    local: Option<Url>,
    token: String,
    app_token: Option<String>,
}

fn effect<M: Method>() -> Effect {
    if M::WRITES {
        Effect::Write
    } else {
        Effect::Read
    }
}

impl Api {
    pub fn new(base: &str, token: String, app_token: Option<String>) -> Result<Self> {
        let url = check_url(base)?;
        Ok(Self {
            http: messaging_http::client(TIMEOUT)?,
            base: Endpoint::new(base)?,
            local: (url.scheme() == "http").then_some(url),
            token,
            app_token,
        })
    }

    pub fn has_app_token(&self) -> bool {
        self.app_token.is_some()
    }

    pub async fn call<M: Method>(&self, request: &M) -> Result<M::Reply> {
        let effect = effect::<M>();
        let token = match M::TOKEN {
            Token::Main => &self.token,
            Token::App => self
                .app_token
                .as_ref()
                .ok_or_else(|| MessagingError::new(ErrorCode::Configuration))?,
        };
        let request = self
            .http
            .post(self.base.join(&format!("/{}", M::NAME)))
            .bearer_auth(token)
            .form(request);
        let response = execute(request, effect, MAX_JSON_BYTES).await?;
        if !response.ok() {
            return Err(status_error(response.status, effect, response.retry_after()));
        }
        let outcome: Outcome = response.json(effect)?;
        if !outcome.ok {
            let code = outcome.error.unwrap_or_default();
            return Err(slack_error(&code, effect, response.retry_after()));
        }
        response.json(effect)
    }

    /// Checks a URL Slack gave us before the token or a file goes to it.
    fn file_url(&self, url: &str) -> Result<Url> {
        let url = check_url(url)?;
        let slack = url.scheme() == "https" && url.host_str() == Some(FILE_HOST);
        let mock = self.local.as_ref().is_some_and(|l| l.origin() == url.origin());
        if slack || mock {
            Ok(url)
        } else {
            Err(MessagingError::new(ErrorCode::Protocol))
        }
    }

    /// Step 2 of an upload. Nothing is visible to people yet.
    pub async fn upload(&self, url: &str, bytes: Vec<u8>) -> Result<()> {
        let request = self
            .http
            .post(self.file_url(url)?)
            .header("content-type", "application/octet-stream")
            .body(bytes);
        let response = execute(request, Effect::Read, MAX_JSON_BYTES).await?;
        if response.ok() {
            Ok(())
        } else {
            Err(status_error(response.status, Effect::Read, response.retry_after()))
        }
    }

    pub async fn download(&self, url: &str, max_bytes: usize) -> Result<Vec<u8>> {
        let request = self.http.get(self.file_url(url)?).bearer_auth(&self.token);
        let response = execute(request, Effect::Read, max_bytes).await?;
        // Without the files:read scope Slack redirects to a sign-in page.
        match response.status {
            200 => Ok(response.body),
            300..=399 => Err(MessagingError::new(ErrorCode::Permission)),
            status => Err(status_error(status, Effect::Read, response.retry_after())),
        }
    }
}

fn slack_error(code: &str, effect: Effect, retry_after: Option<Duration>) -> MessagingError {
    let code = match code {
        // Slack says part of the work may have happened.
        "fatal_error" | "internal_error" | "service_unavailable" | "team_added_to_org" => {
            return lost(ErrorCode::Network, effect)
        }
        "request_timeout" => return lost(ErrorCode::Timeout, effect),
        "ratelimited" | "rate_limited" | "message_limit_exceeded" => ErrorCode::RateLimited,
        "invalid_auth"
        | "not_authed"
        | "account_inactive"
        | "token_revoked"
        | "token_expired"
        | "user_removed_from_team"
        | "team_disabled" => ErrorCode::Authentication,
        "missing_scope"
        | "no_permission"
        | "not_in_channel"
        | "is_archived"
        | "access_denied"
        | "restricted_action"
        | "not_allowed_token_type"
        | "ekm_access_denied"
        | "team_access_not_granted"
        | "app_access_restricted"
        | "cant_update_message"
        | "cant_delete_message"
        | "edit_window_closed"
        | "accesslimited" => ErrorCode::Permission,
        "channel_not_found" | "message_not_found" | "user_not_found" | "file_not_found"
        | "thread_not_found" | "file_deleted" | "users_not_found" => ErrorCode::NotFound,
        "msg_too_long" | "msg_blocks_too_long" | "file_too_large" => ErrorCode::SizeLimit,
        "invalid_cursor" | "invalid_arguments" | "invalid_name" | "no_text" | "invalid_blocks" => {
            ErrorCode::Invalid
        }
        "method_not_supported_for_channel_type" => ErrorCode::Unsupported,
        _ => ErrorCode::Rejected,
    };
    refused(code, effect, retry_after)
}
