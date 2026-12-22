//! The Bot API as this crate uses it: one struct per method with its reply
//! type, and the objects inside. The client and the mock server share these,
//! so they cannot drift apart.

use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::Value;

/// One Bot API method. The struct is its parameters.
pub trait Method: Serialize + DeserializeOwned {
    const NAME: &'static str;
    /// Whether it changes something people can see.
    const WRITES: bool;
    type Reply: Serialize + DeserializeOwned;
}

macro_rules! method {
    ($request:ident, $name:literal, writes: $writes:literal, $reply:ty) => {
        impl Method for $request {
            const NAME: &'static str = $name;
            const WRITES: bool = $writes;
            type Reply = $reply;
        }
    };
}

/// The envelope around every answer.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Outcome {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parameters: Option<ResponseParameters>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ResponseParameters {
    /// Seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_after: Option<u64>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct User {
    pub id: i64,
    pub is_bot: bool,
    pub first_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Chat {
    pub id: i64,
    /// `private`, `group`, `supergroup` or `channel`.
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_name: Option<String>,
}

/// Message content: no `Debug`.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Message {
    pub message_id: i64,
    /// The forum topic, when `is_topic_message`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_thread_id: Option<i64>,
    #[serde(default)]
    pub is_topic_message: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<User>,
    /// Set when a channel or an anonymous administrator wrote it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender_chat: Option<Chat>,
    pub date: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edit_date: Option<i64>,
    pub chat: Chat,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to_message: Option<Box<Message>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub entities: Vec<Entity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caption: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub caption_entities: Vec<Entity>,
    /// One picture in several sizes, smallest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub photo: Vec<File>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub document: Option<File>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video: Option<File>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_note: Option<File>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio: Option<File>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice: Option<File>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sticker: Option<File>,
}

/// Any received file; most kinds carry only some of these.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct File {
    pub file_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_size: Option<u64>,
    /// Only from `getFile`: where to download it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_path: Option<String>,
}

/// A formatted stretch of text. Offsets count UTF-16 code units.
#[derive(Clone, Serialize, Deserialize)]
pub struct Entity {
    #[serde(rename = "type")]
    pub kind: String,
    pub offset: usize,
    pub length: usize,
    /// For `text_link`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// For `text_mention`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<User>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ReactionType {
    Emoji {
        emoji: String,
    },
    CustomEmoji {
        custom_emoji_id: String,
    },
    Paid,
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct MessageReactionUpdated {
    pub chat: Chat,
    pub message_id: i64,
    /// Absent when the person is anonymous.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<User>,
    pub old_reaction: Vec<ReactionType>,
    pub new_reaction: Vec<ReactionType>,
}

/// One update; at most one of the optional fields is set.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Update {
    pub update_id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<Box<Message>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edited_message: Option<Box<Message>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_post: Option<Box<Message>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edited_channel_post: Option<Box<Message>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_reaction: Option<Box<MessageReactionUpdated>>,
}

/// The kinds of update this crate reads. Reactions must be asked for by name.
pub const ALLOWED_UPDATES: [&str; 5] =
    ["message", "edited_message", "channel_post", "edited_channel_post", "message_reaction"];

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct GetMe {}
method!(GetMe, "getMe", writes: false, User);

/// Waits up to `timeout` seconds for updates. `offset` confirms every update
/// before it; unconfirmed ones are kept for 24 hours and sent again.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct GetUpdates {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<i64>,
    pub limit: u32,
    pub timeout: u64,
    pub allowed_updates: Vec<String>,
}
// Left as JSON so that one odd update cannot block the ones behind it.
method!(GetUpdates, "getUpdates", writes: false, Vec<Value>);

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReplyParameters {
    pub message_id: i64,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct SendMessage {
    pub chat_id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_thread_id: Option<i64>,
    pub text: String,
    #[serde(default)]
    pub entities: Vec<Entity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_parameters: Option<ReplyParameters>,
}
method!(SendMessage, "sendMessage", writes: true, Message);

/// Multipart: `document` names the part with the file, `attach://<part>`.
#[derive(Clone, Serialize, Deserialize)]
pub struct SendDocument {
    pub chat_id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_thread_id: Option<i64>,
    pub document: String,
    pub caption: String,
    #[serde(default)]
    pub caption_entities: Vec<Entity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_parameters: Option<ReplyParameters>,
}
method!(SendDocument, "sendDocument", writes: true, Message);

/// Two to ten files shown together; each becomes a message of its own.
#[derive(Clone, Serialize, Deserialize)]
pub struct SendMediaGroup {
    pub chat_id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_thread_id: Option<i64>,
    pub media: Vec<InputMedia>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_parameters: Option<ReplyParameters>,
}
method!(SendMediaGroup, "sendMediaGroup", writes: true, Vec<Message>);

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum InputMedia {
    Document {
        /// `attach://<part>`.
        media: String,
        #[serde(default)]
        caption: String,
        #[serde(default)]
        caption_entities: Vec<Entity>,
    },
}

#[derive(Clone, Serialize, Deserialize)]
pub struct EditMessageText {
    pub chat_id: i64,
    pub message_id: i64,
    pub text: String,
    #[serde(default)]
    pub entities: Vec<Entity>,
}
method!(EditMessageText, "editMessageText", writes: true, Message);

/// Edits the text of a message that has a file.
#[derive(Clone, Serialize, Deserialize)]
pub struct EditMessageCaption {
    pub chat_id: i64,
    pub message_id: i64,
    pub caption: String,
    #[serde(default)]
    pub caption_entities: Vec<Entity>,
}
method!(EditMessageCaption, "editMessageCaption", writes: true, Message);

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DeleteMessage {
    pub chat_id: i64,
    pub message_id: i64,
}
method!(DeleteMessage, "deleteMessage", writes: true, bool);

/// Replaces the bot's reactions; a bot can have one per message.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SetMessageReaction {
    pub chat_id: i64,
    pub message_id: i64,
    pub reaction: Vec<ReactionType>,
}
method!(SetMessageReaction, "setMessageReaction", writes: true, bool);

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SendChatAction {
    pub chat_id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_thread_id: Option<i64>,
    pub action: String,
}
method!(SendChatAction, "sendChatAction", writes: true, bool);

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GetFile {
    pub file_id: String,
}
method!(GetFile, "getFile", writes: false, File);
