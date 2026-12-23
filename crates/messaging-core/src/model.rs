use chrono::{DateTime, Utc};
use std::any::Any;
use std::fmt;
use std::sync::Arc;

macro_rules! id {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(String);
        impl $name {
            pub fn new(value: impl Into<String>) -> Self {
                Self(value.into())
            }
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }
        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
        impl From<&str> for $name {
            fn from(value: &str) -> Self {
                Self::new(value)
            }
        }
        impl From<String> for $name {
            fn from(value: String) -> Self {
                Self::new(value)
            }
        }
    };
}

id!(
    /// Opaque conversation id; its encoding belongs to the adapter.
    ConversationId
);
id!(
    /// Message id, unique within its conversation.
    MessageId
);
id!(
    /// A person or app on the network.
    UserId
);

/// The signed-in account a client acts as.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Account {
    pub provider: &'static str,
    pub id: UserId,
    pub display_name: Option<String>,
}

/// Where an account lives, on networks split into separate workspaces.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Workspace {
    pub id: String,
    /// Untrusted provider text.
    pub name: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ConversationKind {
    /// One-to-one chat.
    Direct,
    /// Group chat, including a WhatsApp group.
    Group,
    /// A Teams meeting chat.
    Meeting,
    /// A channel in a team or community.
    Channel,
    /// A reply thread under one channel post.
    Thread,
    /// The account's own notes chat.
    SelfNotes,
}

/// A conversation as a list row shows it. `None` means the adapter does not
/// know, not zero or empty.
#[derive(Clone)]
pub struct Conversation {
    pub id: ConversationId,
    pub kind: ConversationKind,
    /// Untrusted provider text.
    pub title: Option<String>,
    /// True when something after `read_up_to` is unread.
    pub unread: Option<bool>,
    /// Exact number of unread messages, for networks that report it.
    pub unread_count: Option<u32>,
    /// The account's read position: messages up to this id are read.
    pub read_up_to: Option<MessageId>,
    pub last_activity: Option<DateTime<Utc>>,
    /// Newest message, for a preview line.
    pub last_message: Option<Message>,
    pub muted: Option<bool>,
    pub pinned: Option<bool>,
    pub archived: Option<bool>,
}

impl Conversation {
    pub fn new(id: impl Into<ConversationId>, kind: ConversationKind) -> Self {
        Self {
            id: id.into(),
            kind,
            title: None,
            unread: None,
            unread_count: None,
            read_up_to: None,
            last_activity: None,
            last_message: None,
            muted: None,
            pinned: None,
            archived: None,
        }
    }
}

/// Omits the title and last message: they are provider content.
impl fmt::Debug for Conversation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Conversation")
            .field("id", &self.id)
            .field("kind", &self.kind)
            .field("unread", &self.unread)
            .field("unread_count", &self.unread_count)
            .field("read_up_to", &self.read_up_to)
            .field("last_activity", &self.last_activity)
            .field("muted", &self.muted)
            .field("pinned", &self.pinned)
            .field("archived", &self.archived)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Owner,
    Admin,
    Member,
    Guest,
}

#[derive(Clone, Debug)]
pub struct Participant {
    pub id: UserId,
    pub display_name: Option<String>,
    pub role: Option<Role>,
    pub is_self: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Author {
    User(UserId),
    App(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mention {
    pub user: UserId,
    /// Required when sending. May be empty on received messages when the
    /// network only reports who was mentioned.
    pub display_name: String,
}

/// Message content. Transient provider content: no `Debug`, never log it.
#[derive(Clone, Default)]
pub struct Body {
    pub text: String,
    /// Provider HTML, untrusted: sanitize before rendering.
    pub untrusted_html: Option<String>,
    /// True when the provider or adapter cut the text short.
    pub truncated: bool,
}

impl Body {
    pub fn text(text: impl Into<String>) -> Self {
        Self { text: text.into(), ..Self::default() }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttachmentKind {
    Image,
    Video,
    Audio,
    File,
    Sticker,
    Link,
}

/// Lazily downloads one attachment, bounded by `max_bytes`.
#[async_trait::async_trait]
pub trait AttachmentSource: Send + Sync {
    async fn download(&self, max_bytes: usize) -> crate::Result<Vec<u8>>;
}

#[derive(Clone)]
pub struct Attachment {
    /// Opaque id for [`crate::MessagingClient::download_attachment`], when
    /// the adapter can fetch the file later. Pass it back as is.
    pub id: Option<String>,
    pub kind: AttachmentKind,
    pub name: Option<String>,
    pub mime_type: Option<String>,
    pub size: Option<u64>,
    /// HTTPS link that opens the item in the network's own app or site, when
    /// the network gives one. Untrusted provider text.
    pub link: Option<String>,
    pub source: Option<Arc<dyn AttachmentSource>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reaction {
    pub key: String,
    pub users: Vec<UserId>,
}

/// One message. Holds transient content: no `Debug`.
#[derive(Clone)]
pub struct Message {
    pub id: MessageId,
    pub conversation: ConversationId,
    pub author: Option<Author>,
    pub author_name: Option<String>,
    pub from_self: bool,
    pub sent_at: Option<DateTime<Utc>>,
    pub edited_at: Option<DateTime<Utc>>,
    pub deleted: bool,
    pub body: Body,
    /// `None` means unknown, not "no mentions".
    pub mentions: Option<Vec<Mention>>,
    pub reply_to: Option<MessageId>,
    /// Who wrote the `reply_to` message, when the network says so.
    pub reply_to_author: Option<UserId>,
    /// How many replies its thread has, when the network says so.
    pub reply_count: Option<u32>,
    pub attachments: Vec<Attachment>,
    /// `None` means the adapter did not read reactions.
    pub reactions: Option<Vec<Reaction>>,
}

impl Message {
    pub fn new(id: impl Into<MessageId>, conversation: impl Into<ConversationId>) -> Self {
        Self {
            id: id.into(),
            conversation: conversation.into(),
            author: None,
            author_name: None,
            from_self: false,
            sent_at: None,
            edited_at: None,
            deleted: false,
            body: Body::default(),
            mentions: None,
            reply_to: None,
            reply_to_author: None,
            reply_count: None,
            attachments: vec![],
            reactions: None,
        }
    }
}

/// A file to send. Bytes are plaintext; adapters validate size and type.
#[derive(Clone)]
pub struct OutboundAttachment {
    pub bytes: Vec<u8>,
    pub filename: String,
    pub mime_type: String,
}

/// What a user composes. Transient content: no `Debug`.
///
/// Mentions: an adapter links the first `@` + `display_name` in `text` to
/// that person; a mention whose name is not in the text goes in front of it.
/// `reply_to` quotes that message (a chat reply) or posts under it (a channel
/// thread), as the network does replies.
#[derive(Clone, Default)]
pub struct Draft {
    pub text: String,
    /// Send as HTML where the network supports it.
    pub html: bool,
    pub mentions: Vec<Mention>,
    pub reply_to: Option<MessageId>,
    pub attachments: Vec<OutboundAttachment>,
}

impl Draft {
    pub fn text(text: impl Into<String>) -> Self {
        Self { text: text.into(), ..Self::default() }
    }
}

/// One piece of a [`Draft`]'s text.
#[derive(Clone, Copy)]
pub enum Span<'a> {
    Text(&'a str),
    Mention(&'a Mention),
}

impl Draft {
    /// The text cut at its mentions, for networks that send a mention as its
    /// own token. Follows the mention rule above: a mention whose name is not
    /// in the text comes first, with a space after it.
    pub fn spans(&self) -> Vec<Span<'_>> {
        let mut front = vec![];
        let mut spans = vec![Span::Text(self.text.as_str())];
        for mention in &self.mentions {
            let label = format!("@{}", mention.display_name);
            let found = spans.iter().enumerate().find_map(|(index, span)| match span {
                Span::Text(text) => text.find(&label).map(|at| (index, *text, at)),
                Span::Mention(_) => None,
            });
            match found {
                Some((index, text, at)) => {
                    let parts = [
                        Span::Text(&text[..at]),
                        Span::Mention(mention),
                        Span::Text(&text[at + label.len()..]),
                    ];
                    spans.splice(index..=index, parts);
                }
                None => front.extend([Span::Mention(mention), Span::Text(" ")]),
            }
        }
        front.extend(spans);
        front.retain(|span| !matches!(span, Span::Text("")));
        front
    }
}

/// Opaque paging position. Only the client that issued it can read it back;
/// it cannot be built or inspected by callers.
#[derive(Clone)]
pub struct Cursor(Arc<dyn Any + Send + Sync>);

impl Cursor {
    /// For adapters: wrap the provider's own cursor.
    pub fn wrap<T: Any + Send + Sync>(value: T) -> Self {
        Self(Arc::new(value))
    }
    /// For adapters: read back a cursor this adapter issued.
    pub fn get<T: Any + Send + Sync>(&self) -> crate::Result<&T> {
        self.0
            .downcast_ref::<T>()
            .ok_or_else(|| crate::MessagingError::new(crate::ErrorCode::Invalid))
    }
}

impl fmt::Debug for Cursor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Cursor([opaque])")
    }
}

pub struct Page<T> {
    pub items: Vec<T>,
    pub next: Option<Cursor>,
}

impl<T> Page<T> {
    pub fn last(items: Vec<T>) -> Self {
        Self { items, next: None }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Availability {
    Available,
    Busy,
    DoNotDisturb,
    Away,
    Offline,
    Unknown,
}

#[derive(Clone, Debug)]
pub struct Presence {
    pub user: UserId,
    pub availability: Availability,
    pub status_text: Option<String>,
    pub last_seen: Option<DateTime<Utc>>,
}
