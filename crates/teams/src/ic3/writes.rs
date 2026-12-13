use super::{MessageTarget, ReactionKey, Region, SELF_CHAT_ID};
use crate::{
    http::{
        retry_after, HttpRequest, HttpResponse, HttpTransport, ReqwestTransport, MAX_RESPONSE_BYTES,
    },
    normalize::protocol,
    *,
};
use chrono::Utc;
use reqwest::{
    header::{HeaderMap, HeaderValue, AUTHORIZATION, CONTENT_TYPE},
    Method,
};
use serde_json::{json, Value};
use std::{
    sync::Arc,
    time::{Duration, SystemTime},
};
use url::Url;

/// Caller-owned bearer credential. No authentication policy, JWT parsing or persistence.
/// Sender metadata is required only for message envelopes. Never Debug or Serialize.
pub struct WriteCredential {
    pub token: String,
    pub expires_at: SystemTime,
    pub sender: Option<UserId>,
    pub display_name: Option<String>,
}
pub struct MessageReceipt {
    pub conversation_id: ChatId,
    pub message_id: MessageId,
}
/// IC3 write primitives. Explicit region, no routing policy, recipient checks or replay.
pub struct Ic3Client {
    region: Region,
    http: Arc<dyn HttpTransport>,
}
impl Ic3Client {
    pub fn new(region: Region) -> Result<Self> {
        Ok(Self::with_transport(
            region,
            Arc::new(ReqwestTransport::new()?),
        ))
    }
    pub fn with_transport(region: Region, http: Arc<dyn HttpTransport>) -> Self {
        Self { region, http }
    }
    fn url(&self, segments: &[&str]) -> Result<Url> {
        let mut url = Url::parse(crate::constants::TEAMS_ORIGIN).expect("static origin");
        url.path_segments_mut()
            .expect("hierarchical origin")
            .extend(["api", "chatsvc", self.region.as_str(), "v1", "users", "ME"])
            .extend(segments.iter().copied());
        Ok(url)
    }
    async fn request(
        &self,
        credential: &WriteCredential,
        method: Method,
        url: Url,
        body: Option<Value>,
        mut headers: HeaderMap,
        ctx: &OperationContext,
    ) -> Result<HttpResponse> {
        if ctx.cancellation.is_cancelled() {
            return Err(Error::new(ErrorCode::Cancelled));
        }
        if tokio::time::Instant::now() >= ctx.deadline {
            return Err(Error::new(ErrorCode::Timeout));
        }
        if credential.token.is_empty()
            || credential
                .token
                .chars()
                .any(|c| c.is_control() || c.is_whitespace())
            || credential
                .expires_at
                .duration_since(SystemTime::now())
                .unwrap_or_default()
                < Duration::from_secs(30)
        {
            return Err(Error::new(ErrorCode::Authentication));
        }
        let mut auth = HeaderValue::from_str(&format!("Bearer {}", credential.token))
            .map_err(|_| Error::new(ErrorCode::Authentication))?;
        auth.set_sensitive(true);
        headers.insert(AUTHORIZATION, auth);
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert("accept", HeaderValue::from_static("application/json"));
        let request = HttpRequest {
            method,
            url,
            headers,
            body: body.map(|value| serde_json::to_vec(&value).expect("JSON value")),
        };
        let response = tokio::select! {
            biased;
            _ = ctx.cancellation.cancelled() => return Err(Error::new(ErrorCode::Cancelled).delivery(Delivery::Unknown)),
            _ = tokio::time::sleep_until(ctx.deadline) => return Err(Error::new(ErrorCode::Timeout).delivery(Delivery::Unknown)),
            value = self.http.execute(request) => value.map_err(|e| e.delivery(Delivery::Unknown))?,
        };
        if ctx.cancellation.is_cancelled() {
            return Err(Error::new(ErrorCode::Cancelled).delivery(Delivery::Unknown));
        }
        if tokio::time::Instant::now() >= ctx.deadline {
            return Err(Error::new(ErrorCode::Timeout).delivery(Delivery::Unknown));
        }
        if !(200..300).contains(&response.status) {
            return Err(Error::http(
                response.status,
                retry_after(&response.headers),
                true,
            ));
        }
        if response.body.len() > MAX_RESPONSE_BYTES {
            return Err(Error::new(ErrorCode::Limit).delivery(Delivery::Unknown));
        }
        Ok(response)
    }
    /// Send once to the explicit target. This does not infer membership or authorize a recipient.
    pub async fn send_message(
        &self,
        target: &MessageTarget,
        body: MessageBody,
        credential: &WriteCredential,
        ctx: &OperationContext,
    ) -> Result<MessageReceipt> {
        body.validate()?;
        if !body.mentions.is_empty() {
            return Err(Error::new(ErrorCode::Unsupported));
        }
        let chat = &target.conversation_id;
        if let Some(root) = &target.thread_root_id {
            if chat.as_str() == SELF_CHAT_ID
                || root.as_str().len() > 20
                || !root.as_str().bytes().all(|c| c.is_ascii_digit())
            {
                return Err(Error::new(ErrorCode::InvalidTarget));
            }
        }

        let route = match &target.thread_root_id {
            Some(root) => format!("{};messageid={}", chat.as_str(), root.as_str()),
            None => chat.as_str().to_owned(),
        };
        let url = self.url(&["conversations", &route, "messages"])?;
        let sender = format!(
            "8:orgid:{}",
            credential
                .sender
                .as_ref()
                .ok_or_else(|| Error::new(ErrorCode::Authentication))?
                .as_str()
        );
        let now = Utc::now().to_rfc3339();
        let content = html_content(body);
        let mut payload = json!({
            "id":"-1", "type":"Message", "conversationid":chat.as_str(),
            "conversationLink":format!("blah/{}", chat.as_str()), "from":sender, "fromUserId":sender,
            "composetime":now, "originalarrivaltime":now, "content":content, "messagetype":"RichText/Html",
            "contenttype":"Text", "clientmessageid":(uuid::Uuid::new_v4().as_u128() as u64 & 0x7fff_ffff_ffff_ffff).to_string(),
            "callId":"", "state":0, "version":"0", "amsreferences":[],
            "properties":{"importance":"","subject":"","title":"","cards":"[]","links":"[]","mentions":"[]",
                "onbehalfof":null,"files":"[]","policyViolation":null,"formatVariant":"TEAMS"}
        });
        if let Some(name) = &credential.display_name {
            payload["imdisplayname"] = json!(name);
        }
        let mut headers = HeaderMap::new();
        headers.insert(
            "behavioroverride",
            "redirectAs404".parse().expect("static header"),
        );
        let response = self
            .request(credential, Method::POST, url, Some(payload), headers, ctx)
            .await?;
        let result: Value = serde_json::from_slice(&response.body)
            .map_err(|_| protocol().delivery(Delivery::Unknown))?;
        let arrival = &result["OriginalArrivalTime"];
        let id = if let Some(id) = arrival
            .as_str()
            .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        {
            id.to_owned()
        } else if let Some(id) = arrival.as_u64().filter(|n| *n <= 9_007_199_254_740_991) {
            id.to_string()
        } else {
            return Err(protocol().delivery(Delivery::Unknown));
        };
        Ok(MessageReceipt {
            conversation_id: chat.clone(),
            message_id: MessageId::new(id).map_err(|_| protocol().delivery(Delivery::Unknown))?,
        })
    }
}

fn html_content(body: MessageBody) -> String {
    if body.content_type == ContentType::Html {
        body.content
    } else {
        html_escape::encode_safe(&body.content)
            .replace("\r\n", "\n")
            .replace('\r', "\n")
            .replace('\n', "<br>")
    }
}

fn check_message_id(message: &MessageId) -> Result<()> {
    if message.as_str().len() > 20 || !message.as_str().bytes().all(|b| b.is_ascii_digit()) {
        return Err(Error::new(ErrorCode::InvalidTarget));
    }
    Ok(())
}

impl Ic3Client {
    /// Replace the content of one of the account's own messages.
    pub async fn edit_message(
        &self,
        conversation: &ChatId,
        message: &MessageId,
        body: MessageBody,
        credential: &WriteCredential,
        ctx: &OperationContext,
    ) -> Result<()> {
        body.validate()?;
        if !body.mentions.is_empty() {
            return Err(Error::new(ErrorCode::Unsupported));
        }
        check_message_id(message)?;
        let url = self.url(&[
            "conversations",
            conversation.as_str(),
            "messages",
            message.as_str(),
        ])?;
        let payload = json!({
            "id": message.as_str(), "conversationid": conversation.as_str(),
            "content": html_content(body), "messagetype": "RichText/Html", "contenttype": "Text",
            "properties": {"mentions": "[]"}
        });
        self.request(
            credential,
            Method::PUT,
            url,
            Some(payload),
            HeaderMap::new(),
            ctx,
        )
        .await?;
        Ok(())
    }

    /// Delete one of the account's own messages (Teams keeps a tombstone).
    pub async fn delete_message(
        &self,
        conversation: &ChatId,
        message: &MessageId,
        credential: &WriteCredential,
        ctx: &OperationContext,
    ) -> Result<()> {
        check_message_id(message)?;
        let mut url = self.url(&[
            "conversations",
            conversation.as_str(),
            "messages",
            message.as_str(),
        ])?;
        url.query_pairs_mut().append_pair("behavior", "softDelete");
        self.request(credential, Method::DELETE, url, None, HeaderMap::new(), ctx)
            .await?;
        Ok(())
    }

    /// Remove the account's reaction `reaction` from one message.
    pub async fn remove_reaction(
        &self,
        conversation: &ChatId,
        message: &MessageId,
        reaction: &ReactionKey,
        credential: &WriteCredential,
        ctx: &OperationContext,
    ) -> Result<()> {
        check_message_id(message)?;
        let mut url = self.url(&[
            "conversations",
            conversation.as_str(),
            "messages",
            message.as_str(),
            "properties",
        ])?;
        url.query_pairs_mut().append_pair("name", "emotions");
        self.request(
            credential,
            Method::DELETE,
            url,
            Some(json!({"emotions": {"key": reaction.as_str()}})),
            HeaderMap::new(),
            ctx,
        )
        .await?;
        Ok(())
    }

    /// Tell the chat the account is typing. Fire and forget: lasts a few seconds.
    pub async fn send_typing(
        &self,
        conversation: &ChatId,
        credential: &WriteCredential,
        ctx: &OperationContext,
    ) -> Result<()> {
        if conversation.as_str() == SELF_CHAT_ID {
            return Err(Error::new(ErrorCode::Unsupported));
        }
        let url = self.url(&["conversations", conversation.as_str(), "messages"])?;
        self.request(
            credential,
            Method::POST,
            url,
            Some(json!({"content": "", "messagetype": "Control/Typing", "contenttype": "Application/Message"})),
            HeaderMap::new(),
            ctx,
        )
        .await?;
        Ok(())
    }
}

impl Ic3Client {
    /// Set the read position (IC3 "consumption horizon") of one chat to one
    /// message id. Idempotent: setting the same position again is harmless.
    pub async fn set_read_position(
        &self,
        conversation: &ChatId,
        up_to: &MessageId,
        credential: &WriteCredential,
        ctx: &OperationContext,
    ) -> Result<()> {
        check_message_id(up_to)?;
        let mut url = self.url(&["conversations", conversation.as_str(), "properties"])?;
        url.query_pairs_mut()
            .append_pair("name", "consumptionhorizon");
        let horizon = format!(
            "{};{};{}",
            up_to.as_str(),
            Utc::now().timestamp_millis(),
            up_to.as_str()
        );
        self.request(
            credential,
            Method::PUT,
            url,
            Some(json!({ "consumptionhorizon": horizon })),
            HeaderMap::new(),
            ctx,
        )
        .await?;
        Ok(())
    }

    /// Set one exact protocol reaction. The caller chooses its meaning and retry policy.
    pub async fn set_reaction(
        &self,
        conversation: &ChatId,
        message: &MessageId,
        reaction: &ReactionKey,
        credential: &WriteCredential,
        ctx: &OperationContext,
    ) -> Result<()> {
        let mut url = self.url(&[
            "conversations",
            conversation.as_str(),
            "messages",
            message.as_str(),
            "properties",
        ])?;
        url.query_pairs_mut().append_pair("name", "emotions");
        let mut headers = HeaderMap::new();
        headers.insert(
            "behavioroverride",
            HeaderValue::from_static("redirectAs404"),
        );
        self.request(
            credential,
            Method::PUT,
            url,
            Some(
                json!({"emotions":{"key":reaction.as_str(),"value":Utc::now().timestamp_millis()}}),
            ),
            headers,
            ctx,
        )
        .await?;
        Ok(())
    }
}
