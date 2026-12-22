//! REST calls and Discord's errors as shared ones.

use crate::wire::ApiError;
use messaging_core::{ErrorCode, MessagingError, Result};
use messaging_http::{
    check_url, client, execute, multipart, refused, seconds, status_error, Client, Effect,
    Endpoint, Method, RequestBuilder, Url, MAX_JSON_BYTES,
};
use serde::{de::DeserializeOwned, Serialize};
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(60);
/// Where received files live. They are fetched without the token.
const FILE_HOSTS: [&str; 2] = ["cdn.discordapp.com", "media.discordapp.net"];

pub(crate) struct Api {
    http: Client,
    base: Endpoint,
    /// Set when the API is a local mock: its host may serve files too.
    local: Option<Url>,
    token: String,
    user_agent: String,
}

impl Api {
    pub fn new(base: &str, token: String, user_agent: String) -> Result<Self> {
        let url = check_url(base)?;
        Ok(Self {
            http: client(TIMEOUT)?,
            base: Endpoint::new(base)?,
            local: (url.scheme() == "http").then_some(url),
            token,
            user_agent,
        })
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    fn request(&self, method: Method, path: &str) -> RequestBuilder {
        self.http
            .request(method, self.base.join(path))
            .header("authorization", format!("Bot {}", self.token))
            .header("user-agent", &self.user_agent)
    }

    async fn run(&self, request: RequestBuilder, effect: Effect) -> Result<Vec<u8>> {
        let response = execute(request, effect, MAX_JSON_BYTES).await?;
        if response.ok() {
            return Ok(response.body);
        }
        let error: ApiError = serde_json::from_slice(&response.body).unwrap_or_default();
        let wait = response.retry_after().or_else(|| seconds(error.retry_after));
        Err(match error.code {
            // The file or the whole request is too large.
            40005 => refused(ErrorCode::SizeLimit, effect, None),
            // Unknown emoji; a body Discord could not accept.
            10014 | 50035 => refused(ErrorCode::Invalid, effect, None),
            // Not possible in this kind of channel.
            50008 | 50024 => refused(ErrorCode::Unsupported, effect, None),
            _ => status_error(response.status, effect, wait),
        })
    }

    pub async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        let body = self.run(self.request(Method::GET, path), Effect::Read).await?;
        serde_json::from_slice(&body).map_err(|_| MessagingError::new(ErrorCode::Protocol))
    }

    /// A write with a JSON body and a JSON answer.
    pub async fn write<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: &impl Serialize,
    ) -> Result<T> {
        self.written(self.request(method, path).json(body)).await
    }

    pub async fn upload<T: DeserializeOwned>(
        &self,
        path: &str,
        form: multipart::Form,
    ) -> Result<T> {
        self.written(self.request(Method::POST, path).multipart(form)).await
    }

    async fn written<T: DeserializeOwned>(&self, request: RequestBuilder) -> Result<T> {
        let body = self.run(request, Effect::Write).await?;
        serde_json::from_slice(&body).map_err(|_| MessagingError::unknown(ErrorCode::Protocol))
    }

    /// A write with neither.
    pub async fn act(&self, method: Method, path: &str) -> Result<()> {
        let request = self.request(method, path).header("content-length", "0");
        self.run(request, Effect::Write).await.map(drop)
    }

    pub async fn download(&self, url: &str, max_bytes: usize) -> Result<Vec<u8>> {
        let url = check_url(url)?;
        let discord = url.scheme() == "https"
            && url.host_str().is_some_and(|host| FILE_HOSTS.contains(&host));
        let mock = self.local.as_ref().is_some_and(|l| l.origin() == url.origin());
        if !(discord || mock) {
            return Err(MessagingError::new(ErrorCode::Protocol));
        }
        let response = execute(self.http.get(url), Effect::Read, max_bytes).await?;
        match response.status {
            200 => Ok(response.body),
            status => Err(status_error(status, Effect::Read, response.retry_after())),
        }
    }
}
