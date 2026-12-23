//! Stable row encoding for persistent backends: private serde mirrors of the
//! core model, so the core types need no serde and stored rows survive
//! additions (unknown fields are ignored, missing ones default). Holds
//! message text: no `Debug` on anything here.

use crate::{HeldRange, OutboxItem, OutboxState, Position, SyncState};
use chrono::{DateTime, Utc};
use messaging_core::{
    Attachment, AttachmentKind, Author, Body, Conversation, ConversationKind, ErrorCode, Mention,
    Message, Reaction, UserId,
};
use serde::{Deserialize, Serialize};

fn corrupt(_: serde_json::Error) -> crate::MessagingError {
    crate::MessagingError::new(ErrorCode::Storage)
}

pub(crate) fn encode<T: Serialize>(value: &T) -> crate::Result<Vec<u8>> {
    serde_json::to_vec(value).map_err(corrupt)
}

pub(crate) fn decode<'a, T: Deserialize<'a>>(bytes: &'a [u8]) -> crate::Result<T> {
    serde_json::from_slice(bytes).map_err(corrupt)
}

#[derive(Serialize, Deserialize)]
pub(crate) struct MessageRow {
    id: String,
    conversation: String,
    #[serde(default)]
    author: Option<AuthorRow>,
    #[serde(default)]
    author_name: Option<String>,
    #[serde(default)]
    from_self: bool,
    #[serde(default)]
    sent_at: Option<DateTime<Utc>>,
    #[serde(default)]
    edited_at: Option<DateTime<Utc>>,
    #[serde(default)]
    deleted: bool,
    #[serde(default)]
    text: String,
    #[serde(default)]
    html: Option<String>,
    #[serde(default)]
    truncated: bool,
    #[serde(default)]
    mentions: Option<Vec<(String, String)>>,
    #[serde(default)]
    reply_to: Option<String>,
    #[serde(default)]
    reply_to_author: Option<String>,
    #[serde(default)]
    reply_count: Option<u32>,
    #[serde(default)]
    attachments: Vec<AttachmentRow>,
    #[serde(default)]
    reactions: Option<Vec<(String, Vec<String>)>>,
}

#[derive(Serialize, Deserialize)]
enum AuthorRow {
    User(String),
    App(String),
}

#[derive(Serialize, Deserialize)]
struct AttachmentRow {
    #[serde(default)]
    id: Option<String>,
    kind: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    mime_type: Option<String>,
    #[serde(default)]
    size: Option<u64>,
    #[serde(default)]
    link: Option<String>,
}

fn kind_name(kind: AttachmentKind) -> &'static str {
    match kind {
        AttachmentKind::Image => "image",
        AttachmentKind::Video => "video",
        AttachmentKind::Audio => "audio",
        AttachmentKind::File => "file",
        AttachmentKind::Sticker => "sticker",
        AttachmentKind::Link => "link",
    }
}

fn kind_of(name: &str) -> AttachmentKind {
    match name {
        "image" => AttachmentKind::Image,
        "video" => AttachmentKind::Video,
        "audio" => AttachmentKind::Audio,
        "sticker" => AttachmentKind::Sticker,
        "link" => AttachmentKind::Link,
        _ => AttachmentKind::File,
    }
}

impl From<&Message> for MessageRow {
    fn from(m: &Message) -> Self {
        Self {
            id: m.id.as_str().into(),
            conversation: m.conversation.as_str().into(),
            author: m.author.as_ref().map(|a| match a {
                Author::User(u) => AuthorRow::User(u.as_str().into()),
                Author::App(name) => AuthorRow::App(name.clone()),
            }),
            author_name: m.author_name.clone(),
            from_self: m.from_self,
            sent_at: m.sent_at,
            edited_at: m.edited_at,
            deleted: m.deleted,
            text: m.body.text.clone(),
            html: m.body.untrusted_html.clone(),
            truncated: m.body.truncated,
            mentions: m.mentions.as_ref().map(|list| {
                list.iter().map(|x| (x.user.as_str().into(), x.display_name.clone())).collect()
            }),
            reply_to: m.reply_to.as_ref().map(|id| id.as_str().into()),
            reply_to_author: m.reply_to_author.as_ref().map(|id| id.as_str().into()),
            reply_count: m.reply_count,
            attachments: m
                .attachments
                .iter()
                .map(|a| AttachmentRow {
                    id: a.id.clone(),
                    kind: kind_name(a.kind).into(),
                    name: a.name.clone(),
                    mime_type: a.mime_type.clone(),
                    size: a.size,
                    link: a.link.clone(),
                })
                .collect(),
            reactions: m.reactions.as_ref().map(|list| {
                list.iter()
                    .map(|r| (r.key.clone(), r.users.iter().map(|u| u.as_str().into()).collect()))
                    .collect()
            }),
        }
    }
}

impl From<MessageRow> for Message {
    fn from(r: MessageRow) -> Self {
        let mut m = Message::new(r.id, r.conversation);
        m.author = r.author.map(|a| match a {
            AuthorRow::User(u) => Author::User(UserId::new(u)),
            AuthorRow::App(name) => Author::App(name),
        });
        m.author_name = r.author_name;
        m.from_self = r.from_self;
        m.sent_at = r.sent_at;
        m.edited_at = r.edited_at;
        m.deleted = r.deleted;
        m.body = Body { text: r.text, untrusted_html: r.html, truncated: r.truncated };
        m.mentions = r.mentions.map(|list| {
            list.into_iter()
                .map(|(user, display_name)| Mention { user: UserId::new(user), display_name })
                .collect()
        });
        m.reply_to = r.reply_to.map(Into::into);
        m.reply_to_author = r.reply_to_author.map(Into::into);
        m.reply_count = r.reply_count;
        m.attachments = r
            .attachments
            .into_iter()
            .map(|a| Attachment {
                id: a.id,
                kind: kind_of(&a.kind),
                name: a.name,
                mime_type: a.mime_type,
                size: a.size,
                link: a.link,
                source: None,
            })
            .collect();
        m.reactions = r.reactions.map(|list| {
            list.into_iter()
                .map(|(key, users)| Reaction {
                    key,
                    users: users.into_iter().map(UserId::new).collect(),
                })
                .collect()
        });
        m
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct ConversationRow {
    id: String,
    kind: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    unread: Option<bool>,
    #[serde(default)]
    unread_count: Option<u32>,
    #[serde(default)]
    read_up_to: Option<String>,
    #[serde(default)]
    last_activity: Option<DateTime<Utc>>,
    #[serde(default)]
    last_message: Option<MessageRow>,
    #[serde(default)]
    muted: Option<bool>,
    #[serde(default)]
    pinned: Option<bool>,
    #[serde(default)]
    archived: Option<bool>,
}

fn conversation_kind_name(kind: ConversationKind) -> &'static str {
    match kind {
        ConversationKind::Direct => "direct",
        ConversationKind::Group => "group",
        ConversationKind::Meeting => "meeting",
        ConversationKind::Channel => "channel",
        ConversationKind::Thread => "thread",
        ConversationKind::SelfNotes => "self",
    }
}

fn conversation_kind_of(name: &str) -> ConversationKind {
    match name {
        "direct" => ConversationKind::Direct,
        "meeting" => ConversationKind::Meeting,
        "channel" => ConversationKind::Channel,
        "thread" => ConversationKind::Thread,
        "self" => ConversationKind::SelfNotes,
        _ => ConversationKind::Group,
    }
}

impl From<&Conversation> for ConversationRow {
    fn from(c: &Conversation) -> Self {
        Self {
            id: c.id.as_str().into(),
            kind: conversation_kind_name(c.kind).into(),
            title: c.title.clone(),
            unread: c.unread,
            unread_count: c.unread_count,
            read_up_to: c.read_up_to.as_ref().map(|m| m.as_str().into()),
            last_activity: c.last_activity,
            last_message: c.last_message.as_ref().map(MessageRow::from),
            muted: c.muted,
            pinned: c.pinned,
            archived: c.archived,
        }
    }
}

impl From<ConversationRow> for Conversation {
    fn from(r: ConversationRow) -> Self {
        let mut c = Conversation::new(r.id, conversation_kind_of(&r.kind));
        c.title = r.title;
        c.unread = r.unread;
        c.unread_count = r.unread_count;
        c.read_up_to = r.read_up_to.map(Into::into);
        c.last_activity = r.last_activity;
        c.last_message = r.last_message.map(Message::from);
        c.muted = r.muted;
        c.pinned = r.pinned;
        c.archived = r.archived;
        c
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct SyncRow {
    conversation: String,
    #[serde(default)]
    ranges: Vec<[(DateTime<Utc>, String); 2]>,
    #[serde(default)]
    history_complete: bool,
    #[serde(default)]
    synced_at: Option<DateTime<Utc>>,
}

impl From<&SyncState> for SyncRow {
    fn from(s: &SyncState) -> Self {
        let pos = |p: &Position| (p.at, p.id.as_str().to_owned());
        Self {
            conversation: s.conversation.as_str().into(),
            ranges: s.ranges.iter().map(|r| [pos(&r.oldest), pos(&r.newest)]).collect(),
            history_complete: s.history_complete,
            synced_at: s.synced_at,
        }
    }
}

impl From<SyncRow> for SyncState {
    fn from(r: SyncRow) -> Self {
        let pos = |(at, id): (DateTime<Utc>, String)| Position::new(at, id);
        Self {
            conversation: r.conversation.into(),
            ranges: r
                .ranges
                .into_iter()
                .map(|[oldest, newest]| HeldRange { oldest: pos(oldest), newest: pos(newest) })
                .collect(),
            history_complete: r.history_complete,
            synced_at: r.synced_at,
        }
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct OutboxRow {
    local_id: String,
    conversation: String,
    text: String,
    #[serde(default)]
    html: bool,
    #[serde(default)]
    mentions: Vec<(String, String)>,
    #[serde(default)]
    reply_to: Option<String>,
    created_at: DateTime<Utc>,
    #[serde(default)]
    attempts: u32,
    state: StateRow,
}

#[derive(Serialize, Deserialize)]
enum StateRow {
    Pending,
    Sending,
    Sent(String),
    Failed(ErrorCode),
    Unknown,
}

impl From<&OutboxItem> for OutboxRow {
    fn from(o: &OutboxItem) -> Self {
        Self {
            local_id: o.local_id.clone(),
            conversation: o.conversation.as_str().into(),
            text: o.text.clone(),
            html: o.html,
            mentions: o
                .mentions
                .iter()
                .map(|m| (m.user.as_str().into(), m.display_name.clone()))
                .collect(),
            reply_to: o.reply_to.as_ref().map(|m| m.as_str().into()),
            created_at: o.created_at,
            attempts: o.attempts,
            state: match &o.state {
                OutboxState::Pending => StateRow::Pending,
                OutboxState::Sending => StateRow::Sending,
                OutboxState::Sent { message } => StateRow::Sent(message.as_str().into()),
                OutboxState::Failed { code } => StateRow::Failed(*code),
                OutboxState::Unknown => StateRow::Unknown,
            },
        }
    }
}

impl From<OutboxRow> for OutboxItem {
    fn from(r: OutboxRow) -> Self {
        Self {
            local_id: r.local_id,
            conversation: r.conversation.into(),
            text: r.text,
            html: r.html,
            mentions: r
                .mentions
                .into_iter()
                .map(|(user, display_name)| Mention { user: UserId::new(user), display_name })
                .collect(),
            reply_to: r.reply_to.map(Into::into),
            created_at: r.created_at,
            attempts: r.attempts,
            state: match r.state {
                StateRow::Pending => OutboxState::Pending,
                StateRow::Sending => OutboxState::Sending,
                StateRow::Sent(id) => OutboxState::Sent { message: id.into() },
                StateRow::Failed(code) => OutboxState::Failed { code },
                StateRow::Unknown => OutboxState::Unknown,
            },
        }
    }
}
