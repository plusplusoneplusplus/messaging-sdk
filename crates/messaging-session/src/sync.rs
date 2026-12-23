//! The session's background work: live events in, and a sync that keeps the
//! stored chats current within the network's rate limit.

use crate::*;

/// How long the first sync waits for the live connection, so nothing falls
/// between the two.
const LIVE_WAIT: Duration = Duration::from_secs(10);
/// Before asking for a live stream again after one ended for good.
const LIVE_RETRY: Duration = Duration::from_secs(5 * 60);
const MIN_RATE_WAIT: Duration = Duration::from_secs(1);
/// Chats brought up to date between two `Refreshed` events.
const REFRESH_BATCH: usize = 10;

impl Inner {
    /// Applies live events until the network has none to offer.
    pub(crate) async fn follow(self: Arc<Self>) {
        loop {
            match self.client.events() {
                Ok(mut events) => {
                    while let Some(event) = events.next().await {
                        self.handle(event).await;
                    }
                    self.set_status(|s| s.live = false);
                }
                Err(error) if error.code == ErrorCode::Unsupported => {
                    self.wake.notify_one();
                    return;
                }
                Err(_) => {}
            }
            self.wake.notify_one();
            tokio::time::sleep(LIVE_RETRY).await;
        }
    }

    async fn handle(self: &Arc<Self>, event: Event) {
        match &event {
            Event::Status(status) => return self.set_status(|s| s.follow(*status)),
            Event::Reconcile(_) => {
                let _ = self.engine.apply_event(&event).await;
                self.give_up_current();
                return self.wake.notify_one();
            }
            Event::ConversationUpdated(row) => self.learn(std::slice::from_ref(row)),
            Event::MessageAdded(message) => {
                // A chat first seen live: learn its kind and name, or a
                // channel's message would alert like a direct one.
                let id = &message.conversation;
                let known = self.book().kinds.contains_key(id);
                if !known {
                    if let Ok(row) = self.client.conversation(id).await {
                        self.learn(std::slice::from_ref(&row));
                        if !is_channel(row.kind) {
                            let row = Event::ConversationUpdated(Box::new(row));
                            let _ = self.engine.apply_event(&row).await;
                        }
                    }
                }
            }
            _ => {}
        }
        if self.is_stored(&event) {
            // A store failure only costs a later sync, never the stream.
            let _ = self.engine.apply_event(&event).await;
        }
        let outputs = self.notifier().handle(&event);
        if let Event::ConversationChanged { conversation, .. } = &event {
            self.book().current.remove(conversation);
            self.wake.notify_one();
        }
        match event {
            Event::MessageAdded(message) => self.emit(SessionEvent::MessageAdded(message)),
            Event::MessageEdited(message) => self.emit(SessionEvent::MessageEdited(message)),
            Event::MessageDeleted { conversation, message } => {
                self.emit(SessionEvent::MessageDeleted { conversation, message })
            }
            Event::Typing { conversation, user } => {
                self.emit(SessionEvent::Typing { conversation, user })
            }
            Event::ConversationUpdated(row) => {
                self.emit(SessionEvent::Changed { conversation: row.id })
            }
            Event::Read { conversation, user, .. } if user == self.account.user => {
                self.emit(SessionEvent::Changed { conversation })
            }
            _ => {}
        }
        self.show(outputs);
    }

    /// Whether the event is about a chat, not a channel.
    fn is_stored(&self, event: &Event) -> bool {
        let id = match event {
            Event::MessageAdded(m) | Event::MessageEdited(m) => &m.conversation,
            Event::ConversationUpdated(row) => &row.id,
            Event::MessageDeleted { conversation, .. }
            | Event::ReactionChanged { conversation, .. }
            | Event::ReactionRemoved { conversation, .. }
            | Event::Read { conversation, .. }
            | Event::ConversationChanged { conversation, .. } => conversation,
            _ => return false,
        };
        self.book().kinds.get(id).is_some_and(|kind| !is_channel(*kind))
    }

    fn give_up_current(&self) {
        let mut book = self.book();
        book.misses += 1;
        book.current.clear();
    }

    /// Syncs at the start, when events may have been missed and now and then.
    pub(crate) async fn keep_synced(self: Arc<Self>) {
        let _ = tokio::time::timeout(LIVE_WAIT, self.wake.notified()).await;
        loop {
            // Failures are retried next time; a refused sign-in shows in
            // the status.
            let _ = self.sync().await;
            let _ = tokio::time::timeout(self.refresh, self.wake.notified()).await;
            let live = self.book().status.live;
            if !live {
                self.give_up_current();
            }
        }
    }

    async fn sync(self: &Arc<Self>) -> Result<()> {
        let listed = self.list().await?;
        let stored = self.store.conversations(&self.account, MAX_CHATS, None).await?.items;
        let mut chats: Vec<_> =
            listed.iter().filter(|row| !is_channel(row.kind)).map(|row| row.id.clone()).collect();
        // The ones used last come first: a rate limit can stretch this.
        let rank: HashMap<_, _> = stored.iter().enumerate().map(|(i, c)| (&c.id, i)).collect();
        chats.sort_by_key(|id| rank.get(id).copied().unwrap_or(usize::MAX));
        let unread: HashSet<_> =
            stored.iter().filter(|c| c.unread == Some(true)).map(|c| &c.id).collect();
        let mut done = 0;
        for id in &chats {
            let current = self.book().current.contains(id);
            if current && !unread.contains(id) {
                continue;
            }
            loop {
                let result = match current {
                    // Perhaps read on another device.
                    true => self.refresh_row(id).await.map(drop),
                    false => self.refresh_chat(id).await,
                };
                match result {
                    Err(error) if error.code == ErrorCode::RateLimited => wait(&error).await,
                    Err(error) if error.code == ErrorCode::Authentication => return Err(error),
                    _ => break,
                }
            }
            done += 1;
            if done % REFRESH_BATCH == 0 {
                self.emit(SessionEvent::Refreshed);
            }
        }
        self.emit(SessionEvent::Refreshed);
        Ok(())
    }

    /// Reads the whole conversation list and stores the chats in it.
    pub(crate) async fn list(&self) -> Result<Vec<Conversation>> {
        let mut rows = vec![];
        let mut cursor = None;
        loop {
            let page = match self.client.conversations(cursor.as_ref()).await {
                Err(error) if error.code == ErrorCode::RateLimited => {
                    wait(&error).await;
                    continue;
                }
                page => self.checked(page)?,
            };
            rows.extend(page.items);
            cursor = page.next;
            if cursor.is_none() {
                break;
            }
        }
        self.learn(&rows);
        let (mut channels, chats): (Vec<_>, Vec<_>) =
            rows.iter().cloned().partition(|row| is_channel(row.kind));
        for row in chats {
            let _ = self.engine.apply_event(&Event::ConversationUpdated(Box::new(row))).await;
        }
        channels.sort_by_cached_key(|c| c.title.as_deref().unwrap_or_default().to_lowercase());
        self.book().channels = Some(channels);
        Ok(rows)
    }

    /// Reads a chat's last message and read position, where the list has none.
    async fn refresh_row(&self, id: &ConversationId) -> Result<bool> {
        match self.checked(self.client.conversation(id).await) {
            Ok(row) => {
                self.learn(std::slice::from_ref(&row));
                let named = row.title.is_some();
                let row = Event::ConversationUpdated(Box::new(row));
                self.engine.apply_event(&row).await?;
                Ok(named)
            }
            Err(error) if error.code == ErrorCode::Unsupported => Ok(true),
            Err(error) => Err(error),
        }
    }

    /// Brings one stored chat up to date with the network.
    pub(crate) async fn refresh_chat(&self, id: &ConversationId) -> Result<()> {
        let misses = self.book().misses;
        let named = self.refresh_row(id).await?;
        self.checked(self.engine.sync_conversation(id).await)?;
        let mut book = self.book();
        // Not when something was missed meanwhile, or its name is still to come.
        if named && book.misses == misses {
            book.current.insert(id.clone());
        }
        Ok(())
    }
}

async fn wait(error: &MessagingError) {
    let asked = Duration::from_millis(error.retry_after_ms.unwrap_or_default().into());
    tokio::time::sleep(asked.max(MIN_RATE_WAIT)).await;
}
