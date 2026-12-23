//! One signed-in account as a chat app shows it, for any
//! [`MessagingClient`]: chats come from a local store that a background sync
//! and the live events keep in step, channels are read from the network, and
//! new messages turn into notifications.
//!
//! Direct and group chats are stored. Channels are not: an account can be in
//! hundreds of busy ones, and reading them all would use up its rate limit.
//!
//! A host starts a [`ChatSession`], shows what its reads return, and re-reads
//! on [`SessionEvent`]s. Message text never appears in errors or `Debug`.

mod sync;

use messaging_connector::{CancellationToken, ConnectorStatus};
use messaging_core::notify::{Notification, Notifier, NotifyPolicy, Output};
use messaging_core::{
    Account, Conversation, ConversationId, ConversationKind, Cursor, Draft, ErrorCode, Event,
    Message, MessageId, MessagingClient, MessagingError, Result, UserId, Workspace,
};
use messaging_store::{
    AccountKey, MessageRange, MessageStore, Position, SearchHit, SearchQuery, SyncEngine,
    SyncOptions,
};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::runtime::Handle;
use tokio::sync::Notify;

/// Messages per page read from the store.
const STORE_PAGE: usize = 50;
/// History pages read from the network for one page from the store.
const MAX_FILLS: usize = 5;
/// Chats in one list.
const MAX_CHATS: usize = 1000;
/// Network paging positions kept for later pages.
const MAX_CURSORS: usize = 200;

pub struct SessionOptions {
    pub policy: NotifyPolicy,
    /// Conversations muted (`true`) or not in the app, whatever the network
    /// has. The others are muted where the network has them muted.
    pub mutes: HashMap<ConversationId, bool>,
    /// How often to look for new chats, for reads on other devices and, while
    /// there are no live events, for new messages.
    pub refresh: Duration,
}

impl Default for SessionOptions {
    fn default() -> Self {
        Self {
            policy: NotifyPolicy::default(),
            mutes: HashMap::new(),
            refresh: Duration::from_secs(5 * 60),
        }
    }
}

/// Holds message content: no `Debug`.
#[derive(Clone)]
pub enum SessionEvent {
    MessageAdded(Box<Message>),
    MessageEdited(Box<Message>),
    MessageDeleted {
        conversation: ConversationId,
        message: MessageId,
    },
    Typing {
        conversation: ConversationId,
        user: UserId,
    },
    /// Re-read this conversation.
    Changed {
        conversation: ConversationId,
    },
    /// Re-read everything on screen.
    Refreshed,
    /// Show this, replacing any earlier notification of the conversation.
    Notify {
        notification: Notification,
        total_unread: u32,
    },
    /// A notified message was deleted: remove its notification.
    Retract {
        conversation: ConversationId,
        message: MessageId,
        total_unread: u32,
    },
    /// The conversation was read: clear its notifications.
    Clear {
        conversation: ConversationId,
        total_unread: u32,
    },
    Status(SessionStatus),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SessionStatus {
    /// The network refused the sign-in. Start a new session with a new one.
    pub signed_out: bool,
    /// Live events are arriving.
    pub live: bool,
}

/// Messages, newest first, and the token of the next older page.
pub struct MessagePage {
    pub messages: Vec<Message>,
    pub next: Option<String>,
}

type Sink = Box<dyn Fn(SessionEvent) + Send + Sync>;

/// See the crate documentation. Dropping it ends its background work.
pub struct ChatSession {
    inner: Arc<Inner>,
}

struct Inner {
    client: Arc<dyn MessagingClient>,
    store: Arc<dyn MessageStore>,
    engine: SyncEngine,
    account: AccountKey,
    sink: Sink,
    notifier: Mutex<Notifier>,
    book: Mutex<Book>,
    wake: Notify,
    stop: CancellationToken,
    runtime: Handle,
    refresh: Duration,
}

/// What the session knows beyond the store.
#[derive(Default)]
struct Book {
    kinds: HashMap<ConversationId, ConversationKind>,
    /// `None` until listed once.
    channels: Option<Vec<Conversation>>,
    mutes: HashMap<ConversationId, bool>,
    /// Chats whose stored copy has everything up to the live events.
    current: HashSet<ConversationId>,
    /// Counts how often `current` was given up.
    misses: u64,
    cursors: VecDeque<(String, ConversationId, Cursor)>,
    issued: u64,
    status: SessionStatus,
}

fn is_channel(kind: ConversationKind) -> bool {
    matches!(kind, ConversationKind::Channel | ConversationKind::Thread)
}

fn invalid() -> MessagingError {
    MessagingError::new(ErrorCode::Invalid)
}

impl ChatSession {
    /// Starts the background work on the current Tokio runtime. `sink` gets
    /// every event in order and must not block.
    pub fn start(
        client: Arc<dyn MessagingClient>,
        store: Arc<dyn MessageStore>,
        options: SessionOptions,
        sink: impl Fn(SessionEvent) + Send + Sync + 'static,
    ) -> Result<Self> {
        let runtime =
            Handle::try_current().map_err(|_| MessagingError::new(ErrorCode::Configuration))?;
        let mut notifier = Notifier::new(client.account().id, options.policy);
        options.mutes.iter().for_each(|(id, muted)| notifier.set_muted(id, *muted));
        let one_page = SyncOptions { conversation_pages: 1, history_pages: 1 };
        let engine = SyncEngine::new(client.clone(), store.clone(), one_page);
        let inner = Arc::new(Inner {
            account: engine.account().clone(),
            client,
            store,
            engine,
            sink: Box::new(sink),
            notifier: Mutex::new(notifier),
            book: Mutex::new(Book { mutes: options.mutes, ..Book::default() }),
            wake: Notify::new(),
            stop: CancellationToken::new(),
            runtime,
            refresh: options.refresh,
        });
        inner.spawn(|inner| async move { inner.follow().await });
        inner.spawn(|inner| async move { inner.keep_synced().await });
        Ok(Self { inner })
    }

    pub fn account(&self) -> Account {
        self.inner.client.account()
    }

    pub fn workspace(&self) -> Option<Workspace> {
        self.inner.client.workspace()
    }

    pub fn status(&self) -> SessionStatus {
        self.inner.book().status
    }

    /// Unread messages that count for a badge, since the session started.
    pub fn total_unread(&self) -> u32 {
        self.inner.notifier().total_unread()
    }

    /// What a conversation is, once the session has met it: every one an
    /// event names, and every one listed or read.
    pub fn kind(&self, id: &ConversationId) -> Option<ConversationKind> {
        self.inner.book().kinds.get(id).copied()
    }

    /// The direct and group chats someone has written in, newest activity
    /// first, from the store.
    pub async fn chats(&self) -> Result<Vec<Conversation>> {
        let inner = &self.inner;
        let page = inner.store.conversations(&inner.account, MAX_CHATS, None).await?;
        let book = inner.book();
        let shown = |c: &Conversation| c.last_activity.is_some() && c.archived != Some(true);
        let muted = |mut c: Conversation| {
            c.muted = Some(book.mutes.get(&c.id).copied().or(c.muted).unwrap_or(false));
            c
        };
        Ok(page.items.into_iter().filter(shown).map(muted).collect())
    }

    /// The channels the account is in, by name.
    pub async fn channels(&self) -> Result<Vec<Conversation>> {
        let known = self.inner.book().channels.clone();
        match known {
            Some(channels) => Ok(channels),
            None => {
                self.inner.list().await?;
                Ok(self.inner.book().channels.clone().unwrap_or_default())
            }
        }
    }

    /// One page of a conversation: a chat's from the store, which first gets
    /// what it lacks, a channel's from the network.
    pub async fn messages(
        &self,
        id: &ConversationId,
        page_token: Option<&str>,
    ) -> Result<MessagePage> {
        if is_channel(self.inner.kind(id).await?) {
            self.inner.network_page(id, page_token).await
        } else {
            self.inner.stored_page(id, page_token).await
        }
    }

    /// A message and the replies to it, oldest first.
    pub async fn thread(&self, id: &ConversationId, root: &MessageId) -> Result<Vec<Message>> {
        let page = self.inner.client.thread(id, root, None).await;
        let mut messages = self.inner.checked(page)?.items;
        messages.reverse();
        Ok(messages)
    }

    pub async fn send(&self, id: &ConversationId, draft: Draft) -> Result<MessageId> {
        let inner = &self.inner;
        let sent = inner.checked(inner.client.send(id, draft).await)?;
        // The live event may be slower than the app's next read.
        if inner.kind(id).await.is_ok_and(|kind| !is_channel(kind)) {
            let _ = inner.engine.sync_conversation(id).await;
        }
        Ok(sent)
    }

    pub async fn edit(&self, id: &ConversationId, message: &MessageId, draft: Draft) -> Result<()> {
        let inner = &self.inner;
        inner.checked(inner.client.edit(id, message, draft).await)?;
        if inner.stored(id, message).await {
            let _ = inner.engine.sync_conversation(id).await;
        }
        Ok(())
    }

    pub async fn delete(&self, id: &ConversationId, message: &MessageId) -> Result<()> {
        let inner = &self.inner;
        inner.checked(inner.client.delete(id, message).await)?;
        if inner.stored(id, message).await {
            let event =
                Event::MessageDeleted { conversation: id.clone(), message: message.clone() };
            let _ = inner.engine.apply_event(&event).await;
        }
        Ok(())
    }

    pub async fn react(&self, id: &ConversationId, message: &MessageId, key: &str) -> Result<()> {
        self.inner.checked(self.inner.client.react(id, message, Some(key)).await)
    }

    pub async fn set_typing(&self, id: &ConversationId) -> Result<()> {
        self.inner.checked(self.inner.client.set_typing(id).await)
    }

    /// Moves the read position on the network and clears notifications.
    pub async fn mark_read(&self, id: &ConversationId, up_to: &MessageId) -> Result<()> {
        let inner = &self.inner;
        inner.checked(inner.client.mark_read(id, up_to).await)?;
        let event = Event::Read {
            conversation: id.clone(),
            user: inner.account.user.clone(),
            up_to: up_to.clone(),
        };
        let _ = inner.engine.apply_event(&event).await;
        self.viewed(id);
        Ok(())
    }

    /// Clears the conversation's notifications without telling the network.
    pub fn viewed(&self, id: &ConversationId) {
        let cleared = self.inner.notifier().mark_read(id);
        self.inner.show(cleared.into_iter().collect());
    }

    /// Mutes or unmutes in this app only.
    pub fn set_muted(&self, id: &ConversationId, muted: bool) {
        self.inner.book().mutes.insert(id.clone(), muted);
        self.inner.notifier().set_muted(id, muted);
    }

    pub fn set_policy(&self, policy: NotifyPolicy) {
        self.inner.notifier().set_policy(policy);
    }

    pub async fn download(
        &self,
        id: &ConversationId,
        message: &MessageId,
        attachment: &str,
        max_bytes: usize,
    ) -> Result<Vec<u8>> {
        let client = &self.inner.client;
        self.inner.checked(client.download_attachment(id, message, attachment, max_bytes).await)
    }

    /// Searches the stored chats.
    pub async fn search(&self, query: &SearchQuery) -> Result<Vec<SearchHit>> {
        self.inner.store.search(&self.inner.account, query).await
    }

    /// Ends the sign-in on the network. `Unsupported` where it has none to end.
    pub async fn sign_out(&self) -> Result<()> {
        self.inner.client.sign_out().await
    }

    /// Forgets everything stored for the account. Close the session first
    /// when it should stay forgotten.
    pub async fn wipe(&self) -> Result<()> {
        self.inner.store.wipe(&self.inner.account).await
    }

    /// Ends the background work; no events follow.
    pub fn close(&self) {
        self.inner.stop.cancel();
    }
}

impl Drop for ChatSession {
    fn drop(&mut self) {
        self.close();
    }
}

impl Inner {
    fn book(&self) -> MutexGuard<'_, Book> {
        self.book.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn notifier(&self) -> MutexGuard<'_, Notifier> {
        self.notifier.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Runs `work` in the background until it ends or the session does.
    fn spawn<F>(self: &Arc<Self>, work: impl FnOnce(Arc<Self>) -> F)
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        let stop = self.stop.clone();
        let work = work(self.clone());
        self.runtime.spawn(async move {
            tokio::select! {
                biased;
                _ = stop.cancelled() => {}
                _ = work => {}
            }
        });
    }

    fn emit(&self, event: SessionEvent) {
        if !self.stop.is_cancelled() {
            (self.sink)(event);
        }
    }

    fn show(&self, outputs: Vec<Output>) {
        if outputs.is_empty() {
            return;
        }
        let total_unread = self.notifier().total_unread();
        for output in outputs {
            self.emit(match output {
                Output::Show(notification) => SessionEvent::Notify { notification, total_unread },
                Output::Retract { conversation, message } => {
                    SessionEvent::Retract { conversation, message, total_unread }
                }
                Output::Clear { conversation } => {
                    SessionEvent::Clear { conversation, total_unread }
                }
            });
        }
    }

    fn set_status(&self, change: impl FnOnce(&mut SessionStatus)) {
        let mut book = self.book();
        let before = book.status;
        change(&mut book.status);
        let status = book.status;
        drop(book);
        if status != before {
            self.emit(SessionEvent::Status(status));
        }
    }

    /// Notices a refused sign-in in any answer.
    fn checked<T>(&self, result: Result<T>) -> Result<T> {
        match &result {
            Ok(_) => self.set_status(|s| s.signed_out = false),
            Err(error) if error.code == ErrorCode::Authentication => {
                self.set_status(|s| s.signed_out = true)
            }
            Err(_) => {}
        }
        result
    }

    async fn stored(&self, id: &ConversationId, message: &MessageId) -> bool {
        matches!(self.store.message(&self.account, id, message).await, Ok(Some(_)))
    }

    async fn kind(&self, id: &ConversationId) -> Result<ConversationKind> {
        let known = self.book().kinds.get(id).copied();
        if let Some(kind) = known {
            return Ok(kind);
        }
        if let Some(row) = self.store.conversation(&self.account, id).await? {
            return Ok(row.kind);
        }
        let row = self.checked(self.client.conversation(id).await)?;
        self.learn(std::slice::from_ref(&row));
        Ok(row.kind)
    }

    fn learn(&self, rows: &[Conversation]) {
        let mut book = self.book();
        book.kinds.extend(rows.iter().map(|row| (row.id.clone(), row.kind)));
        let mut notifier = self.notifier();
        notifier.update_conversations(rows);
        for row in rows {
            if let Some(muted) = book.mutes.get(&row.id) {
                notifier.set_muted(&row.id, *muted);
            }
        }
    }

    async fn stored_page(
        self: &Arc<Self>,
        id: &ConversationId,
        page_token: Option<&str>,
    ) -> Result<MessagePage> {
        let before = page_token.map(parse_position).transpose()?;
        let range = || match &before {
            None => MessageRange::Latest { limit: STORE_PAGE },
            Some(position) => {
                MessageRange::Before { position: position.clone(), limit: STORE_PAGE }
            }
        };
        if before.is_none() && !self.book().current.contains(id) {
            // Show what is held at once; newer messages follow.
            let id = id.clone();
            self.spawn(|inner| async move {
                if inner.refresh_chat(&id).await.is_ok() {
                    inner.emit(SessionEvent::Changed { conversation: id });
                }
            });
        }
        let mut messages = self.store.messages(&self.account, id, range()).await?;
        for _ in 0..MAX_FILLS {
            if self.is_whole_page(id, before.as_ref(), &messages).await? {
                break;
            }
            match self.checked(self.engine.backfill(id, 1).await) {
                Ok(0) => break,
                Ok(_) => messages = self.store.messages(&self.account, id, range()).await?,
                Err(error) if messages.is_empty() => return Err(error),
                Err(_) => break,
            }
        }
        let oldest = messages.last().and_then(Position::of);
        let more = messages.len() == STORE_PAGE;
        Ok(MessagePage { next: oldest.filter(|_| more).map(|p| position_token(&p)), messages })
    }

    /// Whether a full page came from the store without a gap in it, such as
    /// one left by a long time offline.
    async fn is_whole_page(
        &self,
        id: &ConversationId,
        before: Option<&Position>,
        messages: &[Message],
    ) -> Result<bool> {
        let newest = before.cloned().or_else(|| messages.first().and_then(Position::of));
        let (Some(newest), Some(oldest)) = (newest, messages.last().and_then(Position::of)) else {
            return Ok(false);
        };
        let state = self.store.sync_state(&self.account, id).await?;
        let held = state.is_some_and(|state| {
            state.ranges.iter().any(|r| r.oldest <= oldest && newest <= r.newest)
        });
        Ok(held && messages.len() == STORE_PAGE)
    }

    async fn network_page(
        &self,
        id: &ConversationId,
        page_token: Option<&str>,
    ) -> Result<MessagePage> {
        let cursor = match page_token {
            None => None,
            Some(token) => {
                let book = self.book();
                let found = book.cursors.iter().find(|(t, c, _)| t == token && c == id);
                Some(found.ok_or_else(invalid)?.2.clone())
            }
        };
        let page = self.checked(self.client.messages(id, cursor.as_ref()).await)?;
        let next = page.next.map(|cursor| {
            let mut book = self.book();
            book.issued += 1;
            let token = format!("page:{}", book.issued);
            book.cursors.push_back((token.clone(), id.clone(), cursor));
            if book.cursors.len() > MAX_CURSORS {
                book.cursors.pop_front();
            }
            token
        });
        Ok(MessagePage { messages: page.items, next })
    }
}

/// `at:<nanoseconds>:<message id>`.
fn position_token(position: &Position) -> String {
    let at = position.at.timestamp_nanos_opt().unwrap_or_default();
    format!("at:{at}:{}", position.id)
}

fn parse_position(token: &str) -> Result<Position> {
    let mut parts = token.splitn(3, ':');
    match (parts.next(), parts.next().and_then(|at| at.parse().ok()), parts.next()) {
        (Some("at"), Some(at), Some(id)) if !id.is_empty() => {
            Ok(Position::new(chrono::DateTime::from_timestamp_nanos(at), id))
        }
        _ => Err(invalid()),
    }
}

impl SessionStatus {
    fn follow(&mut self, status: ConnectorStatus) {
        match status {
            ConnectorStatus::Connected => self.live = true,
            ConnectorStatus::Disconnected | ConnectorStatus::Error => self.live = false,
            _ => {}
        }
    }
}
