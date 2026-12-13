use crate::*;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use messaging_core::{Conversation, ConversationId, Cursor, Message, MessageId, Page};

/// Local storage for conversations, messages, sync state and the send queue.
///
/// Reads are scoped to one account. Writes go through [`StoreTxn`]: nothing
/// is visible until `commit`, and a dropped transaction changes nothing.
/// Every backend follows the rules in [`crate::merge`] and passes
/// [`crate::conformance::run`].
#[async_trait]
pub trait MessageStore: Send + Sync {
    fn capabilities(&self) -> StoreCapabilities;

    /// Start a write batch for one account.
    async fn transaction(&self, account: &AccountKey) -> Result<Box<dyn StoreTxn>>;

    async fn conversation(
        &self,
        account: &AccountKey,
        id: &ConversationId,
    ) -> Result<Option<Conversation>>;

    /// Most recent activity first (unknown activity last), then by id. A
    /// cursor is only valid for the store and account that issued it.
    async fn conversations(
        &self,
        account: &AccountKey,
        limit: usize,
        cursor: Option<&Cursor>,
    ) -> Result<Page<Conversation>>;

    async fn message(
        &self,
        account: &AccountKey,
        conversation: &ConversationId,
        id: &MessageId,
    ) -> Result<Option<Message>>;

    /// Newest first.
    async fn messages(
        &self,
        account: &AccountKey,
        conversation: &ConversationId,
        range: MessageRange,
    ) -> Result<Vec<Message>>;

    async fn sync_state(
        &self,
        account: &AccountKey,
        conversation: &ConversationId,
    ) -> Result<Option<SyncState>>;

    /// Queued sends, oldest first.
    async fn outbox(&self, account: &AccountKey) -> Result<Vec<OutboxItem>>;

    /// Full-text search over message text, sender names and file names,
    /// newest first, skipping deleted messages. `Unsupported` unless
    /// [`StoreCapabilities::search`].
    async fn search(&self, _account: &AccountKey, _query: &SearchQuery) -> Result<Vec<SearchHit>> {
        messaging_core::unsupported()
    }

    /// Drop messages sent before `before`, and trim sync ranges to match.
    /// The send queue is kept. Returns how many messages were removed.
    async fn prune(&self, account: &AccountKey, before: DateTime<Utc>) -> Result<u64>;

    /// Remove everything stored for the account (sign-out).
    async fn wipe(&self, account: &AccountKey) -> Result<()>;
}

/// One atomic write batch for one account.
#[async_trait]
pub trait StoreTxn: Send {
    /// Insert or merge conversations ([`crate::merge::conversation`]).
    async fn upsert_conversations(&mut self, rows: &[Conversation]) -> Result<()>;
    /// Remove a conversation with its messages and sync state.
    async fn remove_conversation(&mut self, id: &ConversationId) -> Result<()>;
    /// Insert or merge messages ([`crate::merge::message`]). A message
    /// without `sent_at` is `Invalid` and nothing from the call is kept.
    async fn upsert_messages(&mut self, rows: &[Message]) -> Result<()>;
    /// Mark messages deleted. The mark holds even for ids not stored yet, so
    /// an older copy fetched later stays deleted.
    async fn tombstone(&mut self, conversation: &ConversationId, ids: &[MessageId]) -> Result<()>;
    async fn set_sync_state(&mut self, state: &SyncState) -> Result<()>;
    /// Insert or replace a queued send by `local_id`.
    async fn put_outbox(&mut self, item: &OutboxItem) -> Result<()>;
    async fn remove_outbox(&mut self, local_id: &str) -> Result<()>;
    async fn commit(self: Box<Self>) -> Result<()>;
}

/// One buffered write. Holds message text: no `Debug`.
pub enum WriteOp {
    Conversations(Vec<Conversation>),
    RemoveConversation(ConversationId),
    Messages(Vec<Message>),
    Tombstone(ConversationId, Vec<MessageId>),
    Sync(SyncState),
    PutOutbox(OutboxItem),
    RemoveOutbox(String),
}

/// Where a [`BatchTxn`] sends its writes on commit. A backend applies the
/// whole batch atomically or not at all, using [`crate::merge`].
pub trait BatchSink: Send + Sync + 'static {
    fn apply(&self, account: &AccountKey, ops: Vec<WriteOp>) -> Result<()>;
}

/// A [`StoreTxn`] that validates and buffers writes, then hands them to a
/// [`BatchSink`] on commit. Backends use it so validation lives once.
pub struct BatchTxn<S: BatchSink> {
    sink: S,
    account: AccountKey,
    ops: Vec<WriteOp>,
}

impl<S: BatchSink> BatchTxn<S> {
    pub fn new(sink: S, account: AccountKey) -> Self {
        Self { sink, account, ops: vec![] }
    }
}

fn invalid() -> Result<()> {
    Err(MessagingError::new(ErrorCode::Invalid))
}

#[async_trait]
impl<S: BatchSink> StoreTxn for BatchTxn<S> {
    async fn upsert_conversations(&mut self, rows: &[Conversation]) -> Result<()> {
        self.ops.push(WriteOp::Conversations(rows.to_vec()));
        Ok(())
    }
    async fn remove_conversation(&mut self, id: &ConversationId) -> Result<()> {
        self.ops.push(WriteOp::RemoveConversation(id.clone()));
        Ok(())
    }
    async fn upsert_messages(&mut self, rows: &[Message]) -> Result<()> {
        if rows.iter().any(|m| m.sent_at.is_none()) {
            return invalid();
        }
        self.ops.push(WriteOp::Messages(rows.to_vec()));
        Ok(())
    }
    async fn tombstone(&mut self, conversation: &ConversationId, ids: &[MessageId]) -> Result<()> {
        self.ops.push(WriteOp::Tombstone(conversation.clone(), ids.to_vec()));
        Ok(())
    }
    async fn set_sync_state(&mut self, state: &SyncState) -> Result<()> {
        self.ops.push(WriteOp::Sync(state.clone()));
        Ok(())
    }
    async fn put_outbox(&mut self, item: &OutboxItem) -> Result<()> {
        if item.local_id.is_empty() {
            return invalid();
        }
        self.ops.push(WriteOp::PutOutbox(item.clone()));
        Ok(())
    }
    async fn remove_outbox(&mut self, local_id: &str) -> Result<()> {
        self.ops.push(WriteOp::RemoveOutbox(local_id.to_owned()));
        Ok(())
    }
    async fn commit(self: Box<Self>) -> Result<()> {
        let BatchTxn { sink, account, ops } = *self;
        if ops.is_empty() {
            return Ok(());
        }
        sink.apply(&account, ops)
    }
}
