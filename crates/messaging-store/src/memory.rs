use crate::*;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use messaging_core::{Conversation, ConversationId, Cursor, Message, MessageId, Page};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};

/// A store that keeps everything in memory: for tests and for apps that want
/// nothing on disk. Clones share the same data.
#[derive(Clone, Default)]
pub struct MemoryStore {
    data: Arc<Mutex<HashMap<AccountKey, AccountData>>>,
    /// Tells this store's cursors apart from another store's.
    id: Arc<()>,
}

impl MemoryStore {
    pub fn new() -> Self {
        Self::default()
    }
    fn lock(&self) -> Result<MutexGuard<'_, HashMap<AccountKey, AccountData>>> {
        self.data.lock().map_err(|_| MessagingError::new(ErrorCode::Storage))
    }
}

#[derive(Default)]
struct AccountData {
    conversations: HashMap<ConversationId, Conversation>,
    messages: HashMap<ConversationId, Thread>,
    sync: HashMap<ConversationId, SyncState>,
    outbox: Vec<OutboxItem>,
}

#[derive(Default)]
struct Thread {
    by_position: BTreeMap<Position, Message>,
    positions: HashMap<MessageId, Position>,
    tombstones: HashSet<MessageId>,
}

struct ConversationCursor {
    store: usize,
    account: AccountKey,
    key: (std::cmp::Reverse<Option<DateTime<Utc>>>, ConversationId),
}

fn order_key(c: &Conversation) -> (std::cmp::Reverse<Option<DateTime<Utc>>>, ConversationId) {
    // Reverse puts newer first; `None` sorts before `Some`, so reversed it
    // comes last.
    (std::cmp::Reverse(c.last_activity), c.id.clone())
}

fn invalid<T>() -> Result<T> {
    Err(MessagingError::new(ErrorCode::Invalid))
}

#[async_trait]
impl MessageStore for MemoryStore {
    fn capabilities(&self) -> StoreCapabilities {
        StoreCapabilities { search: true, persistent: false, encrypted: false }
    }

    async fn transaction(&self, account: &AccountKey) -> Result<Box<dyn StoreTxn>> {
        Ok(Box::new(MemoryTxn { store: self.clone(), account: account.clone(), ops: vec![] }))
    }

    async fn conversation(
        &self,
        account: &AccountKey,
        id: &ConversationId,
    ) -> Result<Option<Conversation>> {
        Ok(self.lock()?.get(account).and_then(|a| a.conversations.get(id).cloned()))
    }

    async fn conversations(
        &self,
        account: &AccountKey,
        limit: usize,
        cursor: Option<&Cursor>,
    ) -> Result<Page<Conversation>> {
        let after = match cursor {
            Some(cursor) => {
                let c = cursor.get::<ConversationCursor>()?;
                if c.store != Arc::as_ptr(&self.id) as usize || &c.account != account {
                    return invalid();
                }
                Some(c.key.clone())
            }
            None => None,
        };
        let data = self.lock()?;
        let mut rows: Vec<_> = data
            .get(account)
            .map(|a| a.conversations.values().cloned().collect())
            .unwrap_or_default();
        rows.sort_by_key(order_key);
        let mut rows: Vec<_> =
            rows.into_iter().filter(|c| after.as_ref().is_none_or(|k| &order_key(c) > k)).collect();
        let more = rows.len() > limit;
        rows.truncate(limit);
        let next = match rows.last() {
            Some(last) if more => Some(Cursor::wrap(ConversationCursor {
                store: Arc::as_ptr(&self.id) as usize,
                account: account.clone(),
                key: order_key(last),
            })),
            _ => None,
        };
        Ok(Page { items: rows, next })
    }

    async fn message(
        &self,
        account: &AccountKey,
        conversation: &ConversationId,
        id: &MessageId,
    ) -> Result<Option<Message>> {
        let data = self.lock()?;
        let Some(thread) = data.get(account).and_then(|a| a.messages.get(conversation)) else {
            return Ok(None);
        };
        Ok(thread.positions.get(id).and_then(|p| thread.by_position.get(p)).cloned())
    }

    async fn messages(
        &self,
        account: &AccountKey,
        conversation: &ConversationId,
        range: MessageRange,
    ) -> Result<Vec<Message>> {
        let data = self.lock()?;
        let Some(thread) = data.get(account).and_then(|a| a.messages.get(conversation)) else {
            return Ok(vec![]);
        };
        let all = &thread.by_position;
        Ok(match range {
            MessageRange::Latest { limit } => all.values().rev().take(limit).cloned().collect(),
            MessageRange::Before { position, limit } => {
                all.range(..position).rev().take(limit).map(|(_, m)| m.clone()).collect()
            }
            MessageRange::After { position, limit } => {
                use std::ops::Bound::{Excluded, Unbounded};
                let mut out: Vec<_> = all
                    .range((Excluded(position), Unbounded))
                    .take(limit)
                    .map(|(_, m)| m.clone())
                    .collect();
                out.reverse();
                out
            }
        })
    }

    async fn sync_state(
        &self,
        account: &AccountKey,
        conversation: &ConversationId,
    ) -> Result<Option<SyncState>> {
        Ok(self.lock()?.get(account).and_then(|a| a.sync.get(conversation).cloned()))
    }

    async fn outbox(&self, account: &AccountKey) -> Result<Vec<OutboxItem>> {
        Ok(self.lock()?.get(account).map(|a| a.outbox.clone()).unwrap_or_default())
    }

    async fn search(&self, account: &AccountKey, query: &SearchQuery) -> Result<Vec<SearchHit>> {
        let needle: Vec<char> = query.text.trim().chars().collect();
        if needle.is_empty() {
            return invalid();
        }
        let data = self.lock()?;
        let Some(account) = data.get(account) else { return Ok(vec![]) };
        let mut hits = vec![];
        for (conversation, thread) in &account.messages {
            if query.conversation.as_ref().is_some_and(|c| c != conversation) {
                continue;
            }
            for (position, message) in &thread.by_position {
                if message.deleted {
                    continue;
                }
                let fields = std::iter::once(message.body.text.as_str())
                    .chain(message.author_name.as_deref())
                    .chain(message.attachments.iter().filter_map(|a| a.name.as_deref()));
                for field in fields {
                    if let Some(hit) = snippet(field, &needle) {
                        hits.push(SearchHit {
                            conversation: conversation.clone(),
                            position: position.clone(),
                            snippet: hit.0,
                            highlights: vec![hit.1],
                        });
                        break;
                    }
                }
            }
        }
        hits.sort_by(|a, b| b.position.cmp(&a.position));
        hits.truncate(query.limit);
        Ok(hits)
    }

    async fn prune(&self, account: &AccountKey, before: DateTime<Utc>) -> Result<u64> {
        let mut data = self.lock()?;
        let Some(account) = data.get_mut(account) else { return Ok(0) };
        let mut removed = 0u64;
        for (conversation, thread) in account.messages.iter_mut() {
            let old: Vec<Position> =
                thread.by_position.keys().take_while(|p| p.at < before).cloned().collect();
            if old.is_empty() {
                continue;
            }
            for position in &old {
                thread.by_position.remove(position);
                thread.positions.remove(&position.id);
            }
            removed += old.len() as u64;
            if let Some(state) = account.sync.get_mut(conversation) {
                trim_ranges(state, thread.by_position.keys().next(), before);
            }
        }
        Ok(removed)
    }

    async fn wipe(&self, account: &AccountKey) -> Result<()> {
        self.lock()?.remove(account);
        Ok(())
    }
}

/// After a prune: drop ranges wholly before the cutoff, start a range that
/// crosses it at the oldest message kept, and mark history incomplete.
fn trim_ranges(state: &mut SyncState, oldest_kept: Option<&Position>, before: DateTime<Utc>) {
    state.history_complete = false;
    state.ranges.retain(|r| r.newest.at >= before);
    if let (Some(first), Some(oldest)) = (state.ranges.first_mut(), oldest_kept) {
        if first.oldest.at < before {
            first.oldest = oldest.clone();
        }
    }
}

/// The text around the first case-insensitive match of `needle`, with the
/// match's character span inside it.
fn snippet(text: &str, needle: &[char]) -> Option<(String, (usize, usize))> {
    const CONTEXT: usize = 40;
    let chars: Vec<char> = text.chars().collect();
    let same = |a: char, b: char| a == b || a.to_lowercase().eq(b.to_lowercase());
    let start = (0..chars.len()).find(|&i| {
        i + needle.len() <= chars.len() && needle.iter().zip(&chars[i..]).all(|(n, c)| same(*n, *c))
    })?;
    let from = start.saturating_sub(CONTEXT);
    let to = (start + needle.len() + CONTEXT).min(chars.len());
    let snippet: String = chars[from..to].iter().collect();
    Some((snippet, (start - from, start - from + needle.len())))
}

enum Op {
    Conversations(Vec<Conversation>),
    RemoveConversation(ConversationId),
    Messages(Vec<Message>),
    Tombstone(ConversationId, Vec<MessageId>),
    Sync(SyncState),
    PutOutbox(OutboxItem),
    RemoveOutbox(String),
}

struct MemoryTxn {
    store: MemoryStore,
    account: AccountKey,
    ops: Vec<Op>,
}

#[async_trait]
impl StoreTxn for MemoryTxn {
    async fn upsert_conversations(&mut self, rows: &[Conversation]) -> Result<()> {
        self.ops.push(Op::Conversations(rows.to_vec()));
        Ok(())
    }
    async fn remove_conversation(&mut self, id: &ConversationId) -> Result<()> {
        self.ops.push(Op::RemoveConversation(id.clone()));
        Ok(())
    }
    async fn upsert_messages(&mut self, rows: &[Message]) -> Result<()> {
        if rows.iter().any(|m| m.sent_at.is_none()) {
            return invalid();
        }
        self.ops.push(Op::Messages(rows.to_vec()));
        Ok(())
    }
    async fn tombstone(&mut self, conversation: &ConversationId, ids: &[MessageId]) -> Result<()> {
        self.ops.push(Op::Tombstone(conversation.clone(), ids.to_vec()));
        Ok(())
    }
    async fn set_sync_state(&mut self, state: &SyncState) -> Result<()> {
        self.ops.push(Op::Sync(state.clone()));
        Ok(())
    }
    async fn put_outbox(&mut self, item: &OutboxItem) -> Result<()> {
        if item.local_id.is_empty() {
            return invalid();
        }
        self.ops.push(Op::PutOutbox(item.clone()));
        Ok(())
    }
    async fn remove_outbox(&mut self, local_id: &str) -> Result<()> {
        self.ops.push(Op::RemoveOutbox(local_id.to_owned()));
        Ok(())
    }
    async fn commit(self: Box<Self>) -> Result<()> {
        let MemoryTxn { store, account, ops } = *self;
        let mut data = store.lock()?;
        let data = data.entry(account).or_default();
        for op in ops {
            apply(data, op);
        }
        Ok(())
    }
}

fn apply(data: &mut AccountData, op: Op) {
    match op {
        Op::Conversations(rows) => {
            for row in rows {
                let merged = merge::conversation(data.conversations.get(&row.id), &row);
                data.conversations.insert(row.id.clone(), merged);
            }
        }
        Op::RemoveConversation(id) => {
            data.conversations.remove(&id);
            data.messages.remove(&id);
            data.sync.remove(&id);
        }
        Op::Messages(rows) => {
            for row in rows {
                let thread = data.messages.entry(row.conversation.clone()).or_default();
                let stored_at = thread.positions.get(&row.id).cloned();
                let stored = stored_at.as_ref().and_then(|p| thread.by_position.get(p));
                let merged = merge::message(stored, thread.tombstones.contains(&row.id), &row);
                if let Some(old) = stored_at {
                    thread.by_position.remove(&old);
                }
                let Some(position) = Position::of(&merged) else { continue };
                thread.positions.insert(merged.id.clone(), position.clone());
                thread.by_position.insert(position, merged);
            }
        }
        Op::Tombstone(conversation, ids) => {
            let thread = data.messages.entry(conversation).or_default();
            for id in ids {
                if let Some(position) = thread.positions.get(&id) {
                    if let Some(message) = thread.by_position.get_mut(position) {
                        *message = merge::deleted(message);
                    }
                }
                thread.tombstones.insert(id);
            }
        }
        Op::Sync(state) => {
            data.sync.insert(state.conversation.clone(), state);
        }
        Op::PutOutbox(item) => {
            data.outbox.retain(|o| o.local_id != item.local_id);
            data.outbox.push(item);
            data.outbox
                .sort_by(|a, b| (a.created_at, &a.local_id).cmp(&(b.created_at, &b.local_id)));
        }
        Op::RemoveOutbox(local_id) => data.outbox.retain(|o| o.local_id != local_id),
    }
}
