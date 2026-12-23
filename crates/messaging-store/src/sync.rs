//! The sync engine: the only writer to a store. It pulls conversations and
//! history from a [`MessagingClient`], applies live events, and keeps
//! [`SyncState`] ranges so gaps are fetched later instead of missed.
//!
//! How a host drives it:
//!
//! 1. Start reading the client's event stream, then call [`SyncEngine::sync_once`].
//! 2. Pass every event to [`SyncEngine::apply_event`].
//! 3. Call `sync_once` again on a timer, after `Reconcile`, and when the app
//!    wakes (iOS background refresh, desktop resume).
//! 4. Call [`SyncEngine::backfill`] when the user scrolls past what is held.
//!
//! Network history is newest first and its cursors cannot be stored, so a
//! backfill after a restart pages from the newest message again; held
//! messages are merged, not duplicated.

use crate::*;
use chrono::Utc;
use messaging_core::{
    Conversation, ConversationId, Cursor, Delivery, Draft, Event, Message, MessageId,
    MessagingClient, Reaction,
};
use messaging_rules::marks::Marks;
use messaging_rules::outbox::{self, Outcome, Phase, Visit};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

/// Limits for one engine.
#[derive(Clone, Copy, Debug)]
pub struct SyncOptions {
    /// Conversation list pages per `sync_conversations`.
    pub conversation_pages: usize,
    /// History pages per conversation per `sync_once`.
    pub history_pages: usize,
}

impl Default for SyncOptions {
    fn default() -> Self {
        Self { conversation_pages: 10, history_pages: 2 }
    }
}

/// What one sync call did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SyncReport {
    pub conversations: usize,
    pub messages: usize,
    /// Conversations still waiting for a sync (failed or over budget).
    pub pending: usize,
}

#[derive(Default)]
struct State {
    /// Whether live messages extend the newest range, and whether history
    /// must be read again.
    marks: HashMap<ConversationId, Marks>,
    /// Every stored conversation must be re-read (after a reconcile).
    reconcile_all: bool,
    /// Where an unfinished history walk continues, and the oldest message
    /// the walk already held (so the next run joins its range).
    cursors: HashMap<ConversationId, (Cursor, Position)>,
    /// Conversations that got a live message since the last list page was asked for.
    live_since_page: HashSet<ConversationId>,
}

impl State {
    fn marks(&mut self, id: &ConversationId) -> &mut Marks {
        self.marks.entry(id.clone()).or_insert_with(Marks::new)
    }
}

/// Keeps one account's store in step with its network.
pub struct SyncEngine {
    client: Arc<dyn MessagingClient>,
    store: Arc<dyn MessageStore>,
    account: AccountKey,
    options: SyncOptions,
    state: Mutex<State>,
    /// Held while a conversation's `SyncState` or list row is read, changed and written.
    ranges: tokio::sync::Mutex<()>,
    /// Held for a whole flush, so two flushes never send the same item.
    sending: tokio::sync::Mutex<()>,
}

fn storage<E>(_: E) -> MessagingError {
    MessagingError::new(ErrorCode::Storage)
}

impl SyncEngine {
    pub fn new(
        client: Arc<dyn MessagingClient>,
        store: Arc<dyn MessageStore>,
        options: SyncOptions,
    ) -> Self {
        let account = AccountKey::from(&client.account());
        Self {
            client,
            store,
            account,
            options,
            state: Mutex::default(),
            ranges: Default::default(),
            sending: Default::default(),
        }
    }

    pub fn account(&self) -> &AccountKey {
        &self.account
    }

    fn state(&self) -> Result<std::sync::MutexGuard<'_, State>> {
        self.state.lock().map_err(storage)
    }

    /// Conversations waiting for a history sync.
    pub fn pending(&self) -> Result<Vec<ConversationId>> {
        let state = self.state()?;
        let mut out: Vec<_> =
            state.marks.iter().filter(|(_, m)| m.stale).map(|(id, _)| id.clone()).collect();
        out.sort();
        Ok(out)
    }

    /// Refresh the conversation list, then the history of every conversation
    /// that changed, is new, or was marked stale.
    pub async fn sync_once(&self) -> Result<SyncReport> {
        let mut report =
            SyncReport { conversations: self.sync_conversations().await?, ..Default::default() };
        if std::mem::take(&mut self.state()?.reconcile_all) {
            let mut cursor = None;
            loop {
                let page = self.store.conversations(&self.account, 200, cursor.as_ref()).await?;
                let mut state = self.state()?;
                page.items.iter().for_each(|c| state.marks(&c.id).missed());
                drop(state);
                match page.next {
                    Some(next) => cursor = Some(next),
                    None => break,
                }
            }
        }
        for id in self.pending()? {
            match self.sync_conversation(&id).await {
                Ok(count) => report.messages += count,
                // Kept stale; the next sync_once retries. Auth and
                // permission errors stop the run so the host can act.
                Err(error)
                    if matches!(error.code, ErrorCode::Authentication | ErrorCode::Permission) =>
                {
                    return Err(error)
                }
                Err(_) => {}
            }
        }
        report.pending = self.pending()?.len();
        Ok(report)
    }

    /// Pull the conversation list. A conversation that is new, has newer
    /// activity than stored, or has no sync state is marked for a history
    /// sync. Returns how many rows were read.
    pub async fn sync_conversations(&self) -> Result<usize> {
        let mut cursor: Option<Cursor> = None;
        let mut count = 0;
        for _ in 0..self.options.conversation_pages.max(1) {
            self.state()?.live_since_page.clear();
            let mut page = self.client.conversations(cursor.as_ref()).await?;
            let gate = self.ranges.lock().await;
            let live = std::mem::take(&mut self.state()?.live_since_page);
            let mut changed = vec![];
            for row in &mut page.items {
                let stored = self.store.conversation(&self.account, &row.id).await?;
                let newer = match (&stored, row.last_activity) {
                    (None, _) => true,
                    (Some(s), Some(at)) => s.last_activity.is_none_or(|old| at > old),
                    (Some(_), None) => false,
                };
                let unsynced = self.store.sync_state(&self.account, &row.id).await?.is_none();
                if newer || unsynced {
                    changed.push(row.id.clone());
                }
                // The page can be older than a live message that came while it was read.
                if live.contains(&row.id)
                    && stored.is_some_and(|s| s.last_activity > row.last_activity)
                {
                    (row.last_message, row.unread, row.unread_count) = (None, None, None);
                }
            }
            let mut txn = self.store.transaction(&self.account).await?;
            txn.upsert_conversations(&page.items).await?;
            txn.commit().await?;
            drop(gate);
            count += page.items.len();
            let mut state = self.state()?;
            changed.iter().for_each(|id| state.marks(id).missed());
            drop(state);
            match page.next {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
        Ok(count)
    }

    /// Fetch the newest history of one conversation until it meets what is
    /// held (or the page budget runs out, leaving a gap below for
    /// [`Self::backfill`]). Returns how many messages were read.
    pub async fn sync_conversation(&self, id: &ConversationId) -> Result<usize> {
        let began_at = self.state()?.marks(id).misses;
        let count = self.walk(id, None, true, self.options.history_pages).await?;
        // Stays stale when something was missed since the walk began.
        self.state()?.marks(id).walked(began_at);
        Ok(count)
    }

    /// Fetch older history below what is held, up to `pages` pages.
    /// Returns how many messages were read; 0 once nothing is missing.
    pub async fn backfill(&self, id: &ConversationId, pages: usize) -> Result<usize> {
        let stored = self.store.sync_state(&self.account, id).await?;
        if stored.as_ref().is_some_and(ranges::whole) {
            return Ok(0);
        }
        let resume = self.state()?.cursors.remove(id);
        self.walk(id, resume, false, pages).await
    }

    async fn walk(
        &self,
        id: &ConversationId,
        resume: Option<(Cursor, Position)>,
        stop_at_held: bool,
        pages: usize,
    ) -> Result<usize> {
        let stored = self.store.sync_state(&self.account, id).await?;
        let newest_held = stored.and_then(|s| s.ranges.last().map(|r| r.newest.clone()));
        let (mut cursor, anchor) = match resume {
            Some((cursor, anchor)) => (Some(cursor), Some(anchor)),
            None => (None, None),
        };
        let mut fetched: Vec<Message> = vec![];
        let mut met_held = false;
        let mut reached_start = false;
        for _ in 0..pages.max(1) {
            let page = self.client.messages(id, cursor.as_ref()).await?;
            let now = Utc::now();
            for mut message in page.items {
                message.conversation = id.clone();
                message.sent_at.get_or_insert(now);
                if newest_held
                    .as_ref()
                    .is_some_and(|held| Position::of(&message).is_some_and(|p| &p <= held))
                {
                    met_held = true;
                }
                fetched.push(message);
            }
            match page.next {
                None => {
                    reached_start = true;
                    cursor = None;
                    break;
                }
                Some(next) => cursor = Some(next),
            }
            if met_held && stop_at_held {
                break;
            }
        }
        let oldest = fetched.iter().filter_map(Position::of).min();
        // A resumed walk saw everything below its anchor. One from the newest
        // page saw everything there was, held messages included.
        let top =
            anchor.or_else(|| fetched.iter().filter_map(Position::of).chain(newest_held).max());
        let run = match (oldest, top) {
            (Some(oldest), Some(top)) => Some((oldest, top)),
            (None, Some(top)) if reached_start => Some((top.clone(), top)),
            _ => None,
        };

        let gate = self.ranges.lock().await;
        let mut state = self
            .store
            .sync_state(&self.account, id)
            .await?
            .unwrap_or_else(|| SyncState::new(id.clone()));
        match &run {
            Some((oldest, top)) => ranges::walked(&mut state, oldest, top, reached_start),
            None => state.history_complete |= reached_start,
        }
        state.synced_at = Some(Utc::now());
        let mut txn = self.store.transaction(&self.account).await?;
        txn.upsert_messages(&fetched).await?;
        txn.set_sync_state(&state).await?;
        txn.commit().await?;
        drop(gate);

        let mut engine = self.state()?;
        match (cursor, run) {
            (Some(cursor), Some((oldest, _))) if !reached_start => {
                engine.cursors.insert(id.clone(), (cursor, oldest));
            }
            _ => {
                engine.cursors.remove(id);
            }
        }
        Ok(fetched.len())
    }

    /// Change the reactions of a held message; one that is not held is skipped.
    async fn live_reactions(
        &self,
        conversation: &ConversationId,
        message: &MessageId,
        change: impl FnOnce(&mut Vec<Reaction>),
    ) -> Result<()> {
        let Some(mut stored) = self.store.message(&self.account, conversation, message).await?
        else {
            return Ok(());
        };
        let mut reactions = stored.reactions.take().unwrap_or_default();
        change(&mut reactions);
        reactions.retain(|r| !r.users.is_empty());
        stored.reactions = Some(reactions);
        let mut txn = self.store.transaction(&self.account).await?;
        txn.upsert_messages(&[stored]).await?;
        txn.commit().await
    }

    /// Apply one live event. Events that mean something was missed mark
    /// conversations stale for the next [`Self::sync_once`].
    pub async fn apply_event(&self, event: &Event) -> Result<()> {
        match event {
            Event::MessageAdded(message) => self.live_message(message, true).await,
            Event::MessageEdited(message) => self.live_message(message, false).await,
            Event::MessageDeleted { conversation, message } => {
                let mut txn = self.store.transaction(&self.account).await?;
                txn.tombstone(conversation, std::slice::from_ref(message)).await?;
                txn.commit().await
            }
            Event::ReactionChanged { conversation, message, user, key } => {
                self.live_reactions(conversation, message, |reactions| match key {
                    Some(key) => match reactions.iter_mut().find(|r| &r.key == key) {
                        Some(r) if !r.users.contains(user) => r.users.push(user.clone()),
                        Some(_) => {}
                        None => {
                            reactions.push(Reaction { key: key.clone(), users: vec![user.clone()] })
                        }
                    },
                    None => reactions.iter_mut().for_each(|r| r.users.retain(|u| u != user)),
                })
                .await
            }
            Event::ReactionRemoved { conversation, message, user, key } => {
                self.live_reactions(conversation, message, |reactions| {
                    for r in reactions.iter_mut().filter(|r| &r.key == key) {
                        r.users.retain(|u| u != user);
                    }
                })
                .await
            }
            Event::Read { conversation, user, up_to } if *user == self.account.user => {
                let Some(mut row) = self.store.conversation(&self.account, conversation).await?
                else {
                    return Ok(());
                };
                row.unread = row.last_message.as_ref().map(|m| &m.id != up_to);
                row.read_up_to = Some(up_to.clone());
                self.write_conversation(row).await
            }
            Event::ConversationUpdated(row) => self.write_conversation((**row).clone()).await,
            Event::ConversationChanged { conversation, .. } => {
                // Something arrived that the stream did not carry: a later
                // live message must not bridge over it.
                self.state()?.marks(conversation).missed();
                Ok(())
            }
            Event::Reconcile(_) => {
                let mut state = self.state()?;
                state.marks.values_mut().for_each(Marks::missed);
                state.reconcile_all = true;
                Ok(())
            }
            _ => Ok(()),
        }
    }

    async fn write_conversation(&self, row: Conversation) -> Result<()> {
        let mut txn = self.store.transaction(&self.account).await?;
        txn.upsert_conversations(&[row]).await?;
        txn.commit().await
    }

    async fn live_message(&self, message: &Message, added: bool) -> Result<()> {
        let mut message = message.clone();
        message.sent_at.get_or_insert_with(Utc::now);
        let id = message.conversation.clone();
        let position =
            Position::of(&message).ok_or_else(|| MessagingError::new(ErrorCode::Invalid))?;
        let _gate = self.ranges.lock().await;
        let live = self.state()?.marks(&id).live;
        let mut txn = self.store.transaction(&self.account).await?;
        txn.upsert_messages(std::slice::from_ref(&message)).await?;
        if added && live {
            let mut state = self
                .store
                .sync_state(&self.account, &id)
                .await?
                .unwrap_or_else(|| SyncState::new(id.clone()));
            ranges::extended(&mut state, &position);
            txn.set_sync_state(&state).await?;
        }
        if added {
            self.state()?.live_since_page.insert(id.clone());
            match self.store.conversation(&self.account, &id).await? {
                Some(mut row) => {
                    if row.last_activity.is_none_or(|at| Some(at) <= message.sent_at) {
                        row.last_activity = message.sent_at;
                        row.last_message = Some(message.clone());
                        if !message.from_self {
                            row.unread = Some(true);
                        }
                    }
                    txn.upsert_conversations(&[row]).await?;
                }
                None => {
                    self.state()?.marks(&id).missed();
                }
            }
        }
        txn.commit().await
    }
}

/// What one [`SyncEngine::flush_outbox`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FlushReport {
    pub sent: usize,
    /// Left queued for a later flush (retryable errors, or behind an item
    /// that waits for the user).
    pub waiting: usize,
    /// Need the user: failed, or delivery unknown.
    pub needs_user: usize,
}

/// The offline send queue. Sends go out in order per conversation; a send
/// whose delivery is unknown (or that failed) holds back the ones after it
/// in that conversation until the user retries or discards it.
impl SyncEngine {
    /// Queue a message. It is stored before any network call, so it survives
    /// going offline or a restart. Attachments are not queued.
    pub async fn queue_send(
        &self,
        conversation: &ConversationId,
        draft: &Draft,
    ) -> Result<OutboxItem> {
        if !draft.attachments.is_empty() {
            return messaging_core::unsupported();
        }
        let now = Utc::now();
        let item = OutboxItem {
            local_id: local_id(now),
            conversation: conversation.clone(),
            text: draft.text.clone(),
            html: draft.html,
            mentions: draft.mentions.clone(),
            reply_to: draft.reply_to.clone(),
            created_at: now,
            attempts: 0,
            state: OutboxState::Pending,
        };
        let mut txn = self.store.transaction(&self.account).await?;
        txn.put_outbox(&item).await?;
        txn.commit().await?;
        Ok(item)
    }

    /// Send what is queued, oldest first. A sent item stays (as `Sent`)
    /// until its message is stored, so the app can keep showing it.
    pub async fn flush_outbox(&self) -> Result<FlushReport> {
        let _sending = self.sending.lock().await;
        let mut report = FlushReport::default();
        let mut blocked: HashSet<ConversationId> = HashSet::new();
        for mut item in self.store.outbox(&self.account).await? {
            match outbox::visit(&phase(&item.state), blocked.contains(&item.conversation)) {
                Visit::Done => {
                    self.clear_stored(&item).await?;
                    continue;
                }
                Visit::NeedsUser => {
                    blocked.insert(item.conversation.clone());
                    report.needs_user += 1;
                    continue;
                }
                Visit::Wait => {
                    report.waiting += 1;
                    continue;
                }
                Visit::Send => {}
            }
            if self.outbox_item(&item.local_id).await.is_err() {
                continue; // Discarded since the flush began.
            }
            item.state = OutboxState::Sending;
            item.attempts += 1;
            self.put_outbox(&item).await?;
            let draft = Draft {
                text: item.text.clone(),
                html: item.html,
                mentions: item.mentions.clone(),
                reply_to: item.reply_to.clone(),
                attachments: vec![],
            };
            let result = self.client.send(&item.conversation, draft).await;
            let settled = outbox::settle(&outcome(&result));
            if outbox::holds_back(&settled) {
                blocked.insert(item.conversation.clone());
            }
            match settled {
                Phase::Sent => report.sent += 1,
                Phase::Pending => report.waiting += 1,
                _ => report.needs_user += 1,
            }
            item.state = match (settled, result) {
                (Phase::Sent, Ok(message)) => OutboxState::Sent { message },
                (Phase::Pending, _) => OutboxState::Pending,
                (Phase::Failed, Err(error)) => OutboxState::Failed { code: error.code },
                _ => OutboxState::Unknown,
            };
            self.put_outbox(&item).await?;
        }
        Ok(report)
    }

    /// The user chose to send a failed or unknown item again.
    pub async fn retry_send(&self, local_id: &str) -> Result<()> {
        let mut item = self.outbox_item(local_id).await?;
        if !outbox::may_retry(&phase(&item.state)) {
            return Err(MessagingError::new(ErrorCode::Invalid));
        }
        item.state = OutboxState::Pending;
        self.put_outbox(&item).await
    }

    /// The user dropped a queued item.
    pub async fn discard_send(&self, local_id: &str) -> Result<()> {
        self.outbox_item(local_id).await?;
        self.remove_outbox(local_id).await
    }

    /// Drop a sent item once its message is stored.
    async fn clear_stored(&self, item: &OutboxItem) -> Result<()> {
        let OutboxState::Sent { message } = &item.state else { return Ok(()) };
        if self.store.message(&self.account, &item.conversation, message).await?.is_some() {
            self.remove_outbox(&item.local_id).await?;
        }
        Ok(())
    }

    async fn outbox_item(&self, local_id: &str) -> Result<OutboxItem> {
        self.store
            .outbox(&self.account)
            .await?
            .into_iter()
            .find(|o| o.local_id == local_id)
            .ok_or_else(|| MessagingError::new(ErrorCode::NotFound))
    }

    async fn put_outbox(&self, item: &OutboxItem) -> Result<()> {
        let mut txn = self.store.transaction(&self.account).await?;
        txn.put_outbox(item).await?;
        txn.commit().await
    }

    async fn remove_outbox(&self, local_id: &str) -> Result<()> {
        let mut txn = self.store.transaction(&self.account).await?;
        txn.remove_outbox(local_id).await?;
        txn.commit().await
    }
}

fn local_id(now: chrono::DateTime<Utc>) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!("local-{}-{}", now.timestamp_micros(), NEXT.fetch_add(1, Ordering::Relaxed))
}

pub(crate) fn phase(state: &OutboxState) -> Phase {
    match state {
        OutboxState::Pending => Phase::Pending,
        OutboxState::Sending => Phase::Sending,
        OutboxState::Sent { .. } => Phase::Sent,
        OutboxState::Failed { .. } => Phase::Failed,
        OutboxState::Unknown => Phase::Unknown,
    }
}

fn outcome(result: &Result<MessageId>) -> Outcome {
    let (maybe_delivered, temporary) = match result {
        Ok(_) => (true, false),
        Err(error) => (
            error.delivery == Delivery::Unknown,
            error.retryable
                || matches!(
                    error.code,
                    ErrorCode::Network | ErrorCode::Timeout | ErrorCode::RateLimited
                ),
        ),
    };
    Outcome { accepted: result.is_ok(), maybe_delivered, temporary }
}
