//! Slack's interface as this crate uses it: one request and one reply type per
//! Web API method, plus Socket Mode envelopes. The client and the mock server
//! share these, so they cannot drift apart.
//!
//! Every method is `POST <base>/<name>` with form fields and a bearer token.
//! The answer is `{"ok": true, ...reply}` or `{"ok": false, "error": "code"}`.

use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::collections::BTreeMap;

/// Which token a method takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Token {
    /// The bot or user token.
    Main,
    /// The app-level token.
    App,
}

/// One Web API method.
pub trait Method: Serialize + DeserializeOwned {
    const NAME: &'static str;
    /// Whether it changes something people can see.
    const WRITES: bool = false;
    const TOKEN: Token = Token::Main;
    type Reply: Serialize + DeserializeOwned;
}

macro_rules! method {
    ($request:ident => $name:literal, $reply:ty $(, $key:ident = $value:expr)*) => {
        impl Method for $request {
            const NAME: &'static str = $name;
            $(method!(@ $key $value);)*
            type Reply = $reply;
        }
    };
    (@ writes $value:expr) => { const WRITES: bool = $value; };
    (@ token $value:expr) => { const TOKEN: Token = $value; };
}

/// Whether a call worked. Read before the reply itself.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Outcome {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// A reply with nothing in it but `ok`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Empty {}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Paging {
    /// Empty or absent on the last page.
    #[serde(default)]
    pub next_cursor: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AuthTest {}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AuthTestReply {
    pub team_id: String,
    /// The workspace's name.
    #[serde(default)]
    pub team: Option<String>,
    pub user_id: String,
    #[serde(default)]
    pub user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_id: Option<String>,
}
method!(AuthTest => "auth.test", AuthTestReply);

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UsersConversations {
    /// Comma-separated `public_channel`, `private_channel`, `mpim`, `im`.
    pub types: String,
    pub exclude_archived: bool,
    pub limit: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct ChannelsReply {
    pub channels: Vec<Channel>,
    #[serde(default)]
    pub response_metadata: Paging,
}
method!(UsersConversations => "users.conversations", ChannelsReply);

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Channel {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The other person in a direct message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(default)]
    pub is_im: bool,
    #[serde(default)]
    pub is_mpim: bool,
    #[serde(default)]
    pub is_archived: bool,
    /// The account's read position. Only `conversations.info` gives this and
    /// `latest`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_read: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest: Option<Message>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ConversationsInfo {
    pub channel: String,
}
method!(ConversationsInfo => "conversations.info", OpenReply);

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ConversationsMembers {
    pub channel: String,
    pub limit: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MembersReply {
    pub members: Vec<String>,
    #[serde(default)]
    pub response_metadata: Paging,
}
method!(ConversationsMembers => "conversations.members", MembersReply);

/// Newest first. Thread replies are not included unless also sent to the channel.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ConversationsHistory {
    pub channel: String,
    pub limit: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct MessagesReply {
    pub messages: Vec<Message>,
    #[serde(default)]
    pub has_more: bool,
    #[serde(default)]
    pub response_metadata: Paging,
}
method!(ConversationsHistory => "conversations.history", MessagesReply);

/// The parent message and its replies, oldest first. `ts` may name either.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ConversationsReplies {
    pub channel: String,
    pub ts: String,
    pub limit: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}
method!(ConversationsReplies => "conversations.replies", MessagesReply);

/// Message content: no `Debug`.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Message {
    pub ts: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtype: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    /// `&`, `<` and `>` are escaped; `<@U1>`, `<#C1>` and `<url>` are tokens.
    #[serde(default)]
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_ts: Option<String>,
    /// On a reply: who started the thread.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_user_id: Option<String>,
    /// On a message that started a thread.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_count: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edited: Option<Edited>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<File>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reactions: Vec<Reaction>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Edited {
    pub ts: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Reaction {
    pub name: String,
    /// May list fewer people than `count` on busy messages.
    pub users: Vec<String>,
    pub count: u32,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct File {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mimetype: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// `external` files live on another host: never send it the token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default)]
    pub is_external: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url_private_download: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permalink: Option<String>,
    /// Where the file was posted. Filled in a moment after an upload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shares: Option<Shares>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Shares {
    #[serde(default)]
    pub public: BTreeMap<String, Vec<Share>>,
    #[serde(default)]
    pub private: BTreeMap<String, Vec<Share>>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Share {
    pub ts: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ChatPostMessage {
    pub channel: String,
    /// For notifications; people see `blocks`.
    pub text: String,
    /// A JSON array of [`Block`].
    pub blocks: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_ts: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PostedReply {
    pub channel: String,
    pub ts: String,
}
method!(ChatPostMessage => "chat.postMessage", PostedReply, writes = true);

#[derive(Clone, Serialize, Deserialize)]
pub struct ChatUpdate {
    pub channel: String,
    pub ts: String,
    pub text: String,
    pub blocks: String,
}
method!(ChatUpdate => "chat.update", PostedReply, writes = true);

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ChatDelete {
    pub channel: String,
    pub ts: String,
}
method!(ChatDelete => "chat.delete", PostedReply, writes = true);

/// A rich text block, the only kind this crate sends.
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Block {
    RichText { elements: Vec<Section> },
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Section {
    RichTextSection { elements: Vec<Element> },
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Element {
    Text { text: String },
    User { user_id: String },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReactionsAdd {
    pub channel: String,
    pub timestamp: String,
    pub name: String,
}
method!(ReactionsAdd => "reactions.add", Empty, writes = true);
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReactionsRemove {
    pub channel: String,
    pub timestamp: String,
    pub name: String,
}
method!(ReactionsRemove => "reactions.remove", Empty, writes = true);

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ConversationsMark {
    pub channel: String,
    pub ts: String,
}
method!(ConversationsMark => "conversations.mark", Empty, writes = true);

/// Opens a direct message (one user) or a group direct message (up to eight).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ConversationsOpen {
    /// Comma-separated.
    pub users: String,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct OpenReply {
    pub channel: Channel,
}
method!(ConversationsOpen => "conversations.open", OpenReply, writes = true);

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ConversationsInvite {
    pub channel: String,
    pub users: String,
}
method!(ConversationsInvite => "conversations.invite", OpenReply, writes = true);
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ConversationsKick {
    pub channel: String,
    pub user: String,
}
method!(ConversationsKick => "conversations.kick", Empty, writes = true);

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UsersInfo {
    pub user: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UserReply {
    pub user: User,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct User {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub profile: Profile,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Profile {
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub real_name: String,
}
method!(UsersInfo => "users.info", UserReply);

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UsersGetPresence {
    pub user: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PresenceReply {
    /// `active` or `away`.
    pub presence: String,
}
method!(UsersGetPresence => "users.getPresence", PresenceReply);

/// Step 1 of an upload. Step 2 posts the bytes to `upload_url`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FilesGetUploadUrlExternal {
    pub filename: String,
    pub length: u64,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct UploadUrlReply {
    pub upload_url: String,
    pub file_id: String,
}
method!(FilesGetUploadUrlExternal => "files.getUploadURLExternal", UploadUrlReply);

/// Step 3: post the uploaded files as one message.
#[derive(Clone, Serialize, Deserialize)]
pub struct FilesCompleteUploadExternal {
    /// A JSON array of [`UploadedFile`].
    pub files: String,
    pub channel_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_ts: Option<String>,
    /// The message's text, a JSON array of [`Block`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocks: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UploadedFile {
    pub id: String,
    pub title: String,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct FilesReply {
    pub files: Vec<File>,
}
method!(FilesCompleteUploadExternal => "files.completeUploadExternal", FilesReply, writes = true);

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FilesInfo {
    pub file: String,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct FileReply {
    pub file: File,
}
method!(FilesInfo => "files.info", FileReply);

/// Asks for a Socket Mode WebSocket address, good for one connection.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AppsConnectionsOpen {}
#[derive(Clone, Serialize, Deserialize)]
pub struct ConnectionReply {
    pub url: String,
}
method!(AppsConnectionsOpen => "apps.connections.open", ConnectionReply, token = Token::App);

/// Server to client on the Socket Mode socket.
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Envelope {
    Hello {},
    /// `warning` and `refresh_requested`: open a new connection.
    /// `link_disabled`: Socket Mode was turned off for the app.
    Disconnect {
        #[serde(default)]
        reason: String,
    },
    EventsApi {
        envelope_id: String,
        payload: EventCallback,
    },
    #[serde(other)]
    Other,
}

/// Client to server: every envelope with an id must be acknowledged, or Slack
/// sends it again.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Ack {
    pub envelope_id: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct EventCallback {
    /// The same on every delivery of one event.
    #[serde(default)]
    pub event_id: String,
    pub event: Event,
}

/// The events this crate reads.
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    Message(Box<MessageEvent>),
    ReactionAdded(ReactionEvent),
    ReactionRemoved(ReactionEvent),
    #[serde(other)]
    Other,
}

/// A new message, or with subtype `message_changed` or `message_deleted` a
/// notice about an older one.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct MessageEvent {
    pub channel: String,
    /// `message_changed`: the message as it is now.
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "message")]
    pub changed: Option<Message>,
    /// `message_deleted`: which message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deleted_ts: Option<String>,
    #[serde(flatten)]
    pub message: Message,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReactionEvent {
    pub user: String,
    pub reaction: String,
    pub item: ReactionItem,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ReactionItem {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub channel: String,
    #[serde(default)]
    pub ts: String,
}
