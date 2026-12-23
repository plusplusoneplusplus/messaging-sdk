//! N-API bindings for the local message store (`messaging-store`): open a
//! SQLite store in a host-chosen directory and read conversations, messages,
//! search results and the send queue. The sync engine that fills it is bound
//! on the Teams session (`attachStore`).

use chrono::{DateTime, Utc};
use messaging_core::{Author, Conversation, ConversationKind, ErrorCode, Message, MessagingError};
use messaging_store::{
    AccountKey, MessageRange, MessageStore, OutboxItem, OutboxState, Position, Retention,
    SearchHit, SearchQuery, SqliteStore, StoreHost,
};
use napi::{bindgen_prelude::PromiseRaw, Env, Error, Result};
use napi_derive::napi;
use std::sync::Mutex;
use std::time::Duration;

pub(crate) fn error(value: MessagingError) -> Error {
    // Same shape as the messaging connector's errors: the neutral DTO only.
    Error::from_reason(format!("[messaging]{}", serde_json::to_string(&value.safe()).unwrap()))
}

pub(crate) fn invalid() -> Error {
    error(MessagingError::new(ErrorCode::Invalid))
}

const MAX_LIMIT: u32 = 1000;

pub(crate) fn limit(value: u32) -> Result<usize> {
    if value == 0 || value > MAX_LIMIT {
        return Err(invalid());
    }
    Ok(value as usize)
}

fn millis(at: DateTime<Utc>) -> f64 {
    at.timestamp_millis() as f64
}

fn from_millis(ms: f64) -> Result<DateTime<Utc>> {
    if !ms.is_finite() {
        return Err(invalid());
    }
    DateTime::from_timestamp_millis(ms as i64).ok_or_else(invalid)
}

#[napi(object)]
pub struct MessageStoreOptions {
    /// Directory the store owns; created if missing.
    pub directory: String,
    /// Default 90.
    pub max_age_days: Option<u32>,
    /// Default 1 GiB.
    pub max_bytes: Option<f64>,
}

#[napi(object)]
pub struct StoreAccount {
    pub provider: String,
    pub user_id: String,
}

impl StoreAccount {
    fn key(&self) -> AccountKey {
        AccountKey::new(self.provider.clone(), self.user_id.clone())
    }
}

#[napi(object, object_from_js = false)]
pub struct StoredAttachment {
    /// Opaque id for downloading the item, when the network can.
    pub id: Option<String>,
    /// image, video, audio, file, sticker or link.
    pub kind: String,
    pub name: Option<String>,
    pub mime_type: Option<String>,
    pub size: Option<f64>,
    /// HTTPS link to open the item; untrusted provider text.
    pub link: Option<String>,
}

#[napi(object, object_from_js = false)]
pub struct StoredReaction {
    pub key: String,
    pub user_ids: Vec<String>,
}

/// One stored message. Text and HTML are untrusted provider content.
#[napi(object, object_from_js = false)]
pub struct StoredMessage {
    pub id: String,
    pub conversation_id: String,
    pub author_id: Option<String>,
    pub author_name: Option<String>,
    pub from_self: bool,
    pub sent_at_ms: f64,
    pub edited_at_ms: Option<f64>,
    pub deleted: bool,
    pub text: String,
    pub html: Option<String>,
    pub reply_to: Option<String>,
    /// Replies in the message's thread, when the network says so.
    pub reply_count: Option<u32>,
    pub attachments: Vec<StoredAttachment>,
    pub reactions: Option<Vec<StoredReaction>>,
}

#[napi(object, object_from_js = false)]
pub struct StoredConversation {
    pub id: String,
    /// direct, group, meeting, channel, thread or self.
    pub kind: String,
    pub title: Option<String>,
    pub unread: Option<bool>,
    pub unread_count: Option<u32>,
    pub read_up_to: Option<String>,
    pub last_activity_ms: Option<f64>,
    pub last_message: Option<StoredMessage>,
    pub muted: Option<bool>,
    pub pinned: Option<bool>,
}

#[napi(object, object_from_js = false)]
pub struct StoredSearchHit {
    pub conversation_id: String,
    pub message_id: String,
    pub sent_at_ms: f64,
    pub snippet: String,
    /// `[start, end)` character offsets in `snippet`.
    pub highlights: Vec<Vec<u32>>,
}

#[napi(object, object_from_js = false)]
pub struct StoredOutboxItem {
    pub local_id: String,
    pub conversation_id: String,
    pub text: String,
    pub created_at_ms: f64,
    pub attempts: u32,
    /// pending, sending, sent, failed or unknown. failed and unknown wait for
    /// the user (retry or discard).
    pub state: String,
    pub sent_message_id: Option<String>,
    pub error_code: Option<String>,
}

/// Which messages to read: the newest, or next to a position. Newest first.
#[napi(object)]
pub struct StoredMessagesQuery {
    pub limit: u32,
    pub before_ms: Option<f64>,
    pub before_id: Option<String>,
    pub after_ms: Option<f64>,
    pub after_id: Option<String>,
}

impl StoredMessagesQuery {
    fn range(&self) -> Result<MessageRange> {
        let limit = limit(self.limit)?;
        let position =
            |ms: f64, id: &String| Ok::<_, Error>(Position::new(from_millis(ms)?, id.clone()));
        match (&self.before_ms, &self.before_id, &self.after_ms, &self.after_id) {
            (None, None, None, None) => Ok(MessageRange::Latest { limit }),
            (Some(ms), Some(id), None, None) => {
                Ok(MessageRange::Before { position: position(*ms, id)?, limit })
            }
            (None, None, Some(ms), Some(id)) => {
                Ok(MessageRange::After { position: position(*ms, id)?, limit })
            }
            _ => Err(invalid()),
        }
    }
}

pub(crate) fn kind_name(kind: ConversationKind) -> &'static str {
    match kind {
        ConversationKind::Direct => "direct",
        ConversationKind::Group => "group",
        ConversationKind::Meeting => "meeting",
        ConversationKind::Channel => "channel",
        ConversationKind::Thread => "thread",
        ConversationKind::SelfNotes => "self",
    }
}

pub(crate) fn to_message(m: Message) -> StoredMessage {
    use messaging_core::AttachmentKind as K;
    StoredMessage {
        id: m.id.as_str().into(),
        conversation_id: m.conversation.as_str().into(),
        author_id: m.author.as_ref().map(|a| match a {
            Author::User(u) => u.as_str().into(),
            Author::App(name) => name.clone(),
        }),
        author_name: m.author_name,
        from_self: m.from_self,
        sent_at_ms: m.sent_at.map(millis).unwrap_or_default(),
        edited_at_ms: m.edited_at.map(millis),
        deleted: m.deleted,
        text: m.body.text,
        html: m.body.untrusted_html,
        reply_to: m.reply_to.map(|id| id.as_str().into()),
        reply_count: m.reply_count,
        attachments: m
            .attachments
            .into_iter()
            .map(|a| StoredAttachment {
                id: a.id,
                kind: match a.kind {
                    K::Image => "image",
                    K::Video => "video",
                    K::Audio => "audio",
                    K::File => "file",
                    K::Sticker => "sticker",
                    K::Link => "link",
                }
                .into(),
                name: a.name,
                mime_type: a.mime_type,
                size: a.size.map(|s| s as f64),
                link: a.link,
            })
            .collect(),
        reactions: m.reactions.map(|list| {
            list.into_iter()
                .map(|r| StoredReaction {
                    key: r.key,
                    user_ids: r.users.iter().map(|u| u.as_str().into()).collect(),
                })
                .collect()
        }),
    }
}

pub(crate) fn to_conversation(c: Conversation) -> StoredConversation {
    StoredConversation {
        id: c.id.as_str().into(),
        kind: kind_name(c.kind).into(),
        title: c.title,
        unread: c.unread,
        unread_count: c.unread_count,
        read_up_to: c.read_up_to.map(|id| id.as_str().into()),
        last_activity_ms: c.last_activity.map(millis),
        last_message: c.last_message.map(to_message),
        muted: c.muted,
        pinned: c.pinned,
    }
}

pub(crate) fn to_hit(h: SearchHit) -> StoredSearchHit {
    StoredSearchHit {
        conversation_id: h.conversation.as_str().into(),
        message_id: h.position.id.as_str().into(),
        sent_at_ms: millis(h.position.at),
        snippet: h.snippet,
        highlights: h.highlights.into_iter().map(|(s, e)| vec![s as u32, e as u32]).collect(),
    }
}

pub(crate) fn to_outbox(o: OutboxItem) -> StoredOutboxItem {
    let (state, sent, code) = match o.state {
        OutboxState::Pending => ("pending", None, None),
        OutboxState::Sending => ("sending", None, None),
        OutboxState::Sent { message } => ("sent", Some(message.as_str().to_owned()), None),
        OutboxState::Failed { code } => ("failed", None, Some(format!("{code:?}"))),
        OutboxState::Unknown => ("unknown", None, None),
    };
    StoredOutboxItem {
        local_id: o.local_id,
        conversation_id: o.conversation.as_str().into(),
        text: o.text,
        created_at_ms: millis(o.created_at),
        attempts: o.attempts,
        state: state.into(),
        sent_message_id: sent,
        error_code: code,
    }
}

/// A SQLite message store in one directory. Clones of the native handle
/// share one connection; the file closes once `close` has run and every
/// clone (in-flight reads, an attached session's engine) is gone.
#[napi]
pub struct NativeMessageStore {
    store: Mutex<Option<SqliteStore>>,
}

impl NativeMessageStore {
    pub(crate) fn handle(&self) -> Result<SqliteStore> {
        self.store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or_else(|| error(MessagingError::new(ErrorCode::Closed)))
    }
}

#[napi]
impl NativeMessageStore {
    #[napi(constructor)]
    pub fn new(options: MessageStoreOptions) -> Result<Self> {
        if options.directory.trim().is_empty() {
            return Err(invalid());
        }
        let mut host = StoreHost::new(&options.directory);
        let defaults = Retention::default();
        let days = options.max_age_days.unwrap_or(90);
        if days == 0 {
            return Err(invalid());
        }
        let bytes = options.max_bytes.unwrap_or(defaults.max_bytes as f64);
        if !bytes.is_finite() || bytes < 1_048_576.0 {
            return Err(invalid());
        }
        host.retention = Retention {
            max_age: Duration::from_secs(u64::from(days) * 86_400),
            max_bytes: bytes as u64,
        };
        Ok(Self { store: Mutex::new(Some(SqliteStore::open(&host).map_err(error)?)) })
    }

    /// Most recent activity first.
    #[napi]
    pub fn conversations<'env>(
        &self,
        env: &'env Env,
        account: StoreAccount,
        max: u32,
    ) -> Result<PromiseRaw<'env, Vec<StoredConversation>>> {
        let store = self.handle()?;
        let max = limit(max)?;
        env.spawn_future(async move {
            let page = store.conversations(&account.key(), max, None).await.map_err(error)?;
            Ok(page.items.into_iter().map(to_conversation).collect())
        })
    }

    #[napi]
    pub fn messages<'env>(
        &self,
        env: &'env Env,
        account: StoreAccount,
        conversation_id: String,
        query: StoredMessagesQuery,
    ) -> Result<PromiseRaw<'env, Vec<StoredMessage>>> {
        let store = self.handle()?;
        let range = query.range()?;
        env.spawn_future(async move {
            let rows = store
                .messages(&account.key(), &conversation_id.into(), range)
                .await
                .map_err(error)?;
            Ok(rows.into_iter().map(to_message).collect())
        })
    }

    /// Case-insensitive full-text search, newest first.
    #[napi]
    pub fn search<'env>(
        &self,
        env: &'env Env,
        account: StoreAccount,
        text: String,
        conversation_id: Option<String>,
        max: u32,
    ) -> Result<PromiseRaw<'env, Vec<StoredSearchHit>>> {
        let store = self.handle()?;
        let query =
            SearchQuery { text, conversation: conversation_id.map(Into::into), limit: limit(max)? };
        env.spawn_future(async move {
            let hits = store.search(&account.key(), &query).await.map_err(error)?;
            Ok(hits.into_iter().map(to_hit).collect())
        })
    }

    #[napi]
    pub fn outbox<'env>(
        &self,
        env: &'env Env,
        account: StoreAccount,
    ) -> Result<PromiseRaw<'env, Vec<StoredOutboxItem>>> {
        let store = self.handle()?;
        env.spawn_future(async move {
            Ok(store
                .outbox(&account.key())
                .await
                .map_err(error)?
                .into_iter()
                .map(to_outbox)
                .collect())
        })
    }

    /// Remove everything stored for the account (sign-out).
    #[napi]
    pub fn wipe<'env>(
        &self,
        env: &'env Env,
        account: StoreAccount,
    ) -> Result<PromiseRaw<'env, ()>> {
        let store = self.handle()?;
        env.spawn_future(async move { store.wipe(&account.key()).await.map_err(error) })
    }

    /// Apply the retention limits now. Returns how many messages were removed.
    #[napi]
    pub fn enforce_retention(&self) -> Result<f64> {
        Ok(self.handle()?.enforce_retention(Utc::now()).map_err(error)? as f64)
    }

    #[napi]
    pub fn size_bytes(&self) -> Result<f64> {
        Ok(self.handle()?.size_bytes().map_err(error)? as f64)
    }

    /// Release this handle. Later calls fail with `Closed`. Idempotent.
    #[napi]
    pub fn close(&self) {
        self.store.lock().unwrap_or_else(|e| e.into_inner()).take();
    }
}
