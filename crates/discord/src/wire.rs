//! Discord's interface as this crate uses it: routes, objects and Gateway
//! payloads. The client and the mock server share these, so they cannot drift
//! apart. Ids are snowflakes: decimal strings that also encode a time.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Paths under `https://discord.com/api/v10`, in axum's syntax for the mock.
/// The client fills the braces with [`route`].
pub mod routes {
    pub const ME: &str = "/users/@me";
    pub const MY_CHANNELS: &str = "/users/@me/channels";
    pub const MY_GUILDS: &str = "/users/@me/guilds";
    pub const GUILD_CHANNELS: &str = "/guilds/{guild}/channels";
    pub const ACTIVE_THREADS: &str = "/guilds/{guild}/threads/active";
    pub const MESSAGES: &str = "/channels/{channel}/messages";
    pub const MESSAGE: &str = "/channels/{channel}/messages/{message}";
    pub const MY_REACTION: &str = "/channels/{channel}/messages/{message}/reactions/{emoji}/@me";
    pub const TYPING: &str = "/channels/{channel}/typing";
    pub const GATEWAY: &str = "/gateway/bot";
}

/// Fills a route's braces in order, encoding each value.
pub fn route(pattern: &str, values: &[&str]) -> String {
    let mut out = String::new();
    let mut values = values.iter();
    for part in pattern.split('/').skip(1) {
        out.push('/');
        match part.starts_with('{').then(|| values.next()).flatten() {
            Some(value) => out.push_str(&messaging_http::segment(value)),
            None => out.push_str(part),
        }
    }
    out
}

/// The body of any refused request.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ApiError {
    #[serde(default)]
    pub code: i64,
    #[serde(default)]
    pub message: String,
    /// Seconds, on HTTP 429.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_after: Option<f64>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct User {
    pub id: String,
    pub username: String,
    #[serde(default)]
    pub global_name: Option<String>,
    #[serde(default)]
    pub bot: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Guild {
    pub id: String,
    pub name: String,
}

pub mod channel_type {
    pub const TEXT: u8 = 0;
    pub const DIRECT: u8 = 1;
    pub const GROUP: u8 = 3;
    pub const ANNOUNCEMENT: u8 = 5;
    pub const ANNOUNCEMENT_THREAD: u8 = 10;
    pub const PUBLIC_THREAD: u8 = 11;
    pub const PRIVATE_THREAD: u8 = 12;
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Channel {
    pub id: String,
    /// One of [`channel_type`].
    #[serde(rename = "type")]
    pub kind: u8,
    #[serde(default)]
    pub name: Option<String>,
    /// May name a deleted message; still says when the channel was active.
    #[serde(default)]
    pub last_message_id: Option<String>,
    /// The other people in a direct message.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recipients: Vec<User>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Threads {
    pub threads: Vec<Channel>,
}

/// Opens (or finds) the direct message with someone.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CreateDirect {
    pub recipient_id: String,
}

/// Message types people write; the rest are notices such as joins and pins.
pub mod message_type {
    pub const DEFAULT: u8 = 0;
    pub const REPLY: u8 = 19;
    pub const SLASH_COMMAND: u8 = 20;
    pub const MENU_COMMAND: u8 = 23;
}

/// Message content: no `Debug`.
#[derive(Clone, Serialize, Deserialize)]
pub struct Message {
    pub id: String,
    pub channel_id: String,
    pub author: User,
    /// Empty when the app lacks the Message Content intent.
    #[serde(default)]
    pub content: String,
    pub timestamp: DateTime<Utc>,
    #[serde(default)]
    pub edited_timestamp: Option<DateTime<Utc>>,
    #[serde(default, rename = "type")]
    pub kind: u8,
    #[serde(default)]
    pub mentions: Vec<User>,
    #[serde(default)]
    pub attachments: Vec<Attachment>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reactions: Vec<Reaction>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_reference: Option<MessageReference>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webhook_id: Option<String>,
    /// Only on Gateway events, and absent for direct messages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guild_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MessageReference {
    #[serde(default)]
    pub message_id: Option<String>,
    /// When sending: refuse if that message is gone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fail_if_not_exists: Option<bool>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Attachment {
    pub id: String,
    pub filename: String,
    #[serde(default)]
    pub content_type: Option<String>,
    #[serde(default)]
    pub size: u64,
    /// Signed and short-lived; needs no token.
    pub url: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Reaction {
    pub count: u32,
    /// Whether this account is one of them. The others are not listed.
    pub me: bool,
    pub emoji: Emoji,
}

/// A Unicode emoji (`name` is the character) or a server's own (`id` set).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Emoji {
    pub id: Option<String>,
    pub name: Option<String>,
}

/// Creates a message. With files this is the `payload_json` part of a
/// multipart body and file `n` is the part `files[n]`.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct CreateMessage {
    pub content: String,
    pub allowed_mentions: AllowedMentions,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_reference: Option<MessageReference>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<NewAttachment>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct EditMessage {
    pub content: String,
    pub allowed_mentions: AllowedMentions,
}

/// Who may be notified, whatever the text says.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AllowedMentions {
    /// Kinds to read from the text; always empty here.
    pub parse: Vec<String>,
    pub users: Vec<String>,
    pub replied_user: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NewAttachment {
    /// The `n` of its `files[n]` part.
    pub id: u32,
    pub filename: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GatewayBot {
    pub url: String,
}

pub mod intents {
    pub const GUILDS: u32 = 1 << 0;
    pub const GUILD_MESSAGES: u32 = 1 << 9;
    pub const GUILD_REACTIONS: u32 = 1 << 10;
    pub const GUILD_TYPING: u32 = 1 << 11;
    pub const DIRECT_MESSAGES: u32 = 1 << 12;
    pub const DIRECT_REACTIONS: u32 = 1 << 13;
    pub const DIRECT_TYPING: u32 = 1 << 14;
    /// Privileged: must be switched on in the developer portal.
    pub const MESSAGE_CONTENT: u32 = 1 << 15;
}

pub mod op {
    pub const DISPATCH: u8 = 0;
    pub const HEARTBEAT: u8 = 1;
    pub const IDENTIFY: u8 = 2;
    pub const RESUME: u8 = 6;
    pub const RECONNECT: u8 = 7;
    pub const INVALID_SESSION: u8 = 9;
    pub const HELLO: u8 = 10;
    pub const HEARTBEAT_ACK: u8 = 11;
}

/// Any Gateway payload, both directions.
#[derive(Clone, Serialize, Deserialize)]
pub struct Payload {
    pub op: u8,
    #[serde(default)]
    pub d: Value,
    /// Sequence number, on dispatches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub s: Option<u64>,
    /// Event name, on dispatches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub t: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Hello {
    /// Milliseconds.
    pub heartbeat_interval: u64,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Identify {
    pub token: String,
    pub intents: u32,
    pub properties: Properties,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Properties {
    pub os: String,
    pub browser: String,
    pub device: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Resume {
    pub token: String,
    pub session_id: String,
    pub seq: u64,
}

/// `READY`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Ready {
    pub session_id: String,
    pub resume_gateway_url: String,
}

/// `MESSAGE_DELETE`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MessageDelete {
    pub id: String,
    pub channel_id: String,
}
/// `MESSAGE_DELETE_BULK`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MessageDeleteBulk {
    pub ids: Vec<String>,
    pub channel_id: String,
}
/// `MESSAGE_REACTION_ADD` and `MESSAGE_REACTION_REMOVE`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReactionEvent {
    pub user_id: String,
    pub channel_id: String,
    pub message_id: String,
    pub emoji: Emoji,
}
/// `MESSAGE_REACTION_REMOVE_ALL` and `MESSAGE_REACTION_REMOVE_EMOJI`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReactionsCleared {
    pub channel_id: String,
    pub message_id: String,
}
/// `TYPING_START`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TypingStart {
    pub channel_id: String,
    pub user_id: String,
}

/// Gateway close codes after which connecting again cannot help: a bad token,
/// a bad shard, a bad API version, or intents that are wrong or not allowed.
pub fn close_is_final(code: u16) -> bool {
    matches!(code, 4004 | 4010..=4014)
}
/// Close codes after which the old session cannot be resumed.
pub fn close_ends_session(code: u16) -> bool {
    matches!(code, 1000 | 1001 | 4003 | 4007 | 4009)
}

/// Milliseconds of the first second of 2015, where snowflake times start.
pub const EPOCH_MS: i64 = 1_420_070_400_000;

/// When a snowflake id was made.
pub fn snowflake_time(id: &str) -> Option<DateTime<Utc>> {
    let id: u64 = id.parse().ok()?;
    DateTime::from_timestamp_millis((id >> 22) as i64 + EPOCH_MS)
}
