//! The client-server API as this crate uses it: routes, bodies and events. The
//! client and the mock server share these, so they cannot drift apart.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

/// Paths under the homeserver's address, in axum's syntax for the mock. The
/// client fills the braces with [`messaging_http::route`].
pub mod routes {
    pub const WHOAMI: &str = "/_matrix/client/v3/account/whoami";
    pub const SYNC: &str = "/_matrix/client/v3/sync";
    pub const CREATE_ROOM: &str = "/_matrix/client/v3/createRoom";
    pub const JOIN: &str = "/_matrix/client/v3/rooms/{room}/join";
    pub const INVITE: &str = "/_matrix/client/v3/rooms/{room}/invite";
    pub const KICK: &str = "/_matrix/client/v3/rooms/{room}/kick";
    pub const MEMBERS: &str = "/_matrix/client/v3/rooms/{room}/joined_members";
    pub const MESSAGES: &str = "/_matrix/client/v3/rooms/{room}/messages";
    pub const EVENT: &str = "/_matrix/client/v3/rooms/{room}/event/{event}";
    pub const ENCRYPTION: &str = "/_matrix/client/v3/rooms/{room}/state/m.room.encryption";
    pub const REACTIONS: &str =
        "/_matrix/client/v1/rooms/{room}/relations/{event}/m.annotation/m.reaction";
    pub const SEND: &str = "/_matrix/client/v3/rooms/{room}/send/{type}/{txn}";
    pub const REDACT: &str = "/_matrix/client/v3/rooms/{room}/redact/{event}/{txn}";
    pub const READ_MARKERS: &str = "/_matrix/client/v3/rooms/{room}/read_markers";
    pub const TYPING: &str = "/_matrix/client/v3/rooms/{room}/typing/{user}";
    pub const PRESENCE: &str = "/_matrix/client/v3/presence/{user}/status";
    pub const UPLOAD: &str = "/_matrix/media/v3/upload";
    pub const DOWNLOAD: &str = "/_matrix/client/v1/media/download/{server}/{media}";
}

/// Event types.
pub mod kind {
    pub const MESSAGE: &str = "m.room.message";
    pub const ENCRYPTED: &str = "m.room.encrypted";
    pub const REACTION: &str = "m.reaction";
    pub const REDACTION: &str = "m.room.redaction";
    pub const MEMBER: &str = "m.room.member";
    pub const NAME: &str = "m.room.name";
    pub const ALIAS: &str = "m.room.canonical_alias";
    pub const CREATE: &str = "m.room.create";
    pub const TYPING: &str = "m.typing";
    pub const RECEIPT: &str = "m.receipt";
    pub const DIRECT: &str = "m.direct";
    pub const FULLY_READ: &str = "m.fully_read";
}

/// The body of any refused request.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ApiError {
    #[serde(default)]
    pub errcode: String,
    #[serde(default)]
    pub error: String,
    /// Older form of the `Retry-After` header.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_after_ms: Option<u64>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Empty {}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WhoAmI {
    pub user_id: String,
}

/// Any event: in a timeline, in room state, or ephemeral (no id or sender).
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Event {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub content: Value,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub event_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub sender: String,
    /// Milliseconds.
    #[serde(default)]
    pub origin_server_ts: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_key: Option<String>,
    /// On redactions in rooms older than version 11; later in the content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redacts: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unsigned: Option<Unsigned>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Unsigned {
    #[serde(default, rename = "m.relations", skip_serializing_if = "Option::is_none")]
    pub relations: Option<Relations>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Relations {
    /// The newest valid edit.
    #[serde(default, rename = "m.replace", skip_serializing_if = "Option::is_none")]
    pub replace: Option<Box<Event>>,
}

/// Content of `m.room.message` and `m.reaction`.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Content {
    /// `m.text`, `m.image`, `m.file` and so on. Absent once redacted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub msgtype: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub formatted_body: Option<String>,
    /// With a file: its name, which makes `body` a caption if they differ.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    /// `mxc://<server>/<media>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub info: Option<FileInfo>,
    #[serde(default, rename = "m.mentions", skip_serializing_if = "Option::is_none")]
    pub mentions: Option<Mentions>,
    #[serde(default, rename = "m.new_content", skip_serializing_if = "Option::is_none")]
    pub new_content: Option<Box<Content>>,
    #[serde(default, rename = "m.relates_to", skip_serializing_if = "Option::is_none")]
    pub relates_to: Option<RelatesTo>,
    /// Kept so that editing a caption does not lose anything.
    #[serde(flatten)]
    pub other: Map<String, Value>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct FileInfo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mimetype: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    #[serde(flatten)]
    pub other: Map<String, Value>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Mentions {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub user_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub room: bool,
}

pub mod relation {
    pub const EDIT: &str = "m.replace";
    pub const REACTION: &str = "m.annotation";
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RelatesTo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rel_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_id: Option<String>,
    /// The emoji of a reaction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(default, rename = "m.in_reply_to", skip_serializing_if = "Option::is_none")]
    pub in_reply_to: Option<InReplyTo>,
    /// In a thread: the reply is only there for clients without threads.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_falling_back: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InReplyTo {
    pub event_id: String,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Sync {
    pub next_batch: String,
    #[serde(default)]
    pub rooms: Rooms,
    #[serde(default)]
    pub account_data: Events,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Rooms {
    #[serde(default)]
    pub join: BTreeMap<String, JoinedRoom>,
    #[serde(default)]
    pub invite: BTreeMap<String, Value>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Events {
    #[serde(default)]
    pub events: Vec<Event>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct JoinedRoom {
    #[serde(default)]
    pub state: Events,
    #[serde(default)]
    pub timeline: Timeline,
    #[serde(default)]
    pub ephemeral: Events,
    #[serde(default)]
    pub account_data: Events,
    #[serde(default)]
    pub summary: Summary,
    #[serde(default)]
    pub unread_notifications: Unread,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Timeline {
    #[serde(default)]
    pub events: Vec<Event>,
    /// Earlier events since the last sync were left out.
    #[serde(default)]
    pub limited: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Summary {
    /// Some other members, to name a room that has no name.
    #[serde(default, rename = "m.heroes", skip_serializing_if = "Vec::is_empty")]
    pub heroes: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Unread {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notification_count: Option<u32>,
}

/// A page of events, from `/messages` or `/relations`.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Chunk {
    #[serde(default)]
    pub chunk: Vec<Event>,
    /// Members who wrote them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub state: Vec<Event>,
    /// Where the next page of `/messages` starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<String>,
    /// The same for `/relations`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_batch: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct JoinedMembers {
    pub joined: BTreeMap<String, Member>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Member {
    #[serde(default)]
    pub display_name: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Sent {
    pub event_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CreateRoom {
    pub name: String,
    pub preset: String,
    pub invite: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RoomCreated {
    pub room_id: String,
}

/// Invites or removes one person.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Person {
    pub user_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReadMarkers {
    #[serde(rename = "m.fully_read")]
    pub fully_read: String,
    #[serde(rename = "m.read")]
    pub read: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SetTyping {
    pub typing: bool,
    /// Milliseconds.
    pub timeout: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PresenceStatus {
    /// `online`, `unavailable` or `offline`.
    pub presence: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_active_ago: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_msg: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Uploaded {
    pub content_uri: String,
}
