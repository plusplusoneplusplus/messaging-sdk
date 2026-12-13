use chrono::{DateTime, Utc};
use messaging_core::{ConversationId, ErrorCode, Mention, Message, MessageId, UserId};

/// One signed-in account in a store. Several accounts can share a store;
/// nothing is ever visible across accounts.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AccountKey {
    pub provider: String,
    pub user: UserId,
}

impl AccountKey {
    pub fn new(provider: impl Into<String>, user: impl Into<UserId>) -> Self {
        Self { provider: provider.into(), user: user.into() }
    }
}

impl From<&messaging_core::Account> for AccountKey {
    fn from(account: &messaging_core::Account) -> Self {
        Self::new(account.provider, account.id.clone())
    }
}

/// Where a message sits in its conversation: sent time, then id. Stored
/// messages always have a sent time; the order is total.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Position {
    pub at: DateTime<Utc>,
    pub id: MessageId,
}

impl Position {
    pub fn new(at: DateTime<Utc>, id: impl Into<MessageId>) -> Self {
        Self { at, id: id.into() }
    }
    /// The message's position, or `None` when it has no sent time.
    pub fn of(message: &Message) -> Option<Self> {
        Some(Self { at: message.sent_at?, id: message.id.clone() })
    }
}

/// Which stored messages to read. Results are always newest first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MessageRange {
    /// The newest `limit` messages.
    Latest { limit: usize },
    /// Up to `limit` messages just before `position` (excluded).
    Before { position: Position, limit: usize },
    /// Up to `limit` messages just after `position` (excluded).
    After { position: Position, limit: usize },
}

/// A contiguous run of history the store holds without gaps.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeldRange {
    pub oldest: Position,
    pub newest: Position,
}

/// Sync bookkeeping for one conversation. The sync engine owns its meaning;
/// stores keep it as written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncState {
    pub conversation: ConversationId,
    /// Held runs, oldest first, not overlapping.
    pub ranges: Vec<HeldRange>,
    /// True once backfill reached the start of the conversation.
    pub history_complete: bool,
    pub synced_at: Option<DateTime<Utc>>,
}

impl SyncState {
    pub fn new(conversation: impl Into<ConversationId>) -> Self {
        Self {
            conversation: conversation.into(),
            ranges: vec![],
            history_complete: false,
            synced_at: None,
        }
    }
}

/// Where a queued send is. A send that ended `Unknown` is never retried
/// automatically: the user decides.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OutboxState {
    Pending,
    Sending,
    Sent { message: MessageId },
    Failed { code: ErrorCode },
    Unknown,
}

/// A queued send. Holds message text: no `Debug`.
#[derive(Clone)]
pub struct OutboxItem {
    /// Local id the app shows until the network assigns one. Unique per account.
    pub local_id: String,
    pub conversation: ConversationId,
    pub text: String,
    pub html: bool,
    pub mentions: Vec<Mention>,
    pub reply_to: Option<MessageId>,
    pub created_at: DateTime<Utc>,
    pub attempts: u32,
    pub state: OutboxState,
}

/// A local full-text search.
#[derive(Clone)]
pub struct SearchQuery {
    pub text: String,
    /// Only this conversation, when set.
    pub conversation: Option<ConversationId>,
    pub limit: usize,
}

/// One search result, newest first. Holds message text: no `Debug`.
#[derive(Clone)]
pub struct SearchHit {
    pub conversation: ConversationId,
    pub position: Position,
    /// Part of the message text around the match.
    pub snippet: String,
    /// Matched spans in `snippet`, as `(start, end)` character offsets.
    pub highlights: Vec<(usize, usize)>,
}

/// What a backend offers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StoreCapabilities {
    /// `search` works instead of returning `Unsupported`.
    pub search: bool,
    /// Data survives the process.
    pub persistent: bool,
    /// The backend encrypts data itself (beyond OS file protection).
    pub encrypted: bool,
}
