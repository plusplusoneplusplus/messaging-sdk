//! The sync engine against a fake network and the in-memory store.
use chrono::{DateTime, TimeZone, Utc};
use messaging_core::*;
use messaging_store::{
    AccountKey, HeldRange, MemoryStore, MessageRange, MessageStore, Position, SyncEngine,
    SyncOptions,
};
use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};

const PAGE: usize = 2;

fn at(minute: i64) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap() + chrono::Duration::minutes(minute)
}

fn msg(conversation: &str, minute: i64) -> Message {
    let mut m = Message::new(format!("m{minute:03}"), conversation);
    m.sent_at = Some(at(minute));
    m.body = Body::text(format!("text {minute}"));
    m
}

/// A network with conversations and newest-first history, `PAGE` per page.
#[derive(Default)]
struct Fake {
    conversations: Mutex<Vec<Conversation>>,
    history: Mutex<HashMap<ConversationId, Vec<Message>>>,
    reads: Mutex<usize>,
    /// Runs once, right after the next history page was read.
    after_read: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Runs once, right after the next conversation list was read.
    after_list: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl Fake {
    fn post(&self, conversation: &str, minute: i64) {
        let message = msg(conversation, minute);
        let mut rows = self.conversations.lock().unwrap();
        match rows.iter_mut().find(|c| c.id.as_str() == conversation) {
            Some(row) => {
                row.last_activity = message.sent_at;
                row.last_message = Some(message.clone());
            }
            None => {
                let mut row = Conversation::new(conversation, ConversationKind::Group);
                row.last_activity = message.sent_at;
                row.last_message = Some(message.clone());
                rows.push(row);
            }
        }
        self.history.lock().unwrap().entry(conversation.into()).or_default().insert(0, message);
    }
}

#[async_trait]
impl MessagingClient for Fake {
    fn account(&self) -> Account {
        Account { provider: "fake", id: UserId::new("me"), display_name: None }
    }
    fn capabilities(&self) -> Capabilities {
        Capabilities { conversations: true, history: true, ..Default::default() }
    }
    async fn conversations(&self, _: Option<&Cursor>) -> Result<Page<Conversation>> {
        let page = Page::last(self.conversations.lock().unwrap().clone());
        if let Some(hook) = self.after_list.lock().unwrap().take() {
            hook();
        }
        Ok(page)
    }
    async fn messages(
        &self,
        conversation: &ConversationId,
        cursor: Option<&Cursor>,
    ) -> Result<Page<Message>> {
        *self.reads.lock().unwrap() += 1;
        let offset = cursor.map(|c| *c.get::<usize>().unwrap()).unwrap_or(0);
        let all = self.history.lock().unwrap().get(conversation).cloned().unwrap_or_default();
        let items: Vec<_> = all.iter().skip(offset).take(PAGE).cloned().collect();
        let next = (offset + PAGE < all.len()).then(|| Cursor::wrap(offset + PAGE));
        if let Some(hook) = self.after_read.lock().unwrap().take() {
            hook();
        }
        Ok(Page { items, next })
    }
}

fn setup(pages: usize) -> (Arc<Fake>, MemoryStore, SyncEngine) {
    let fake = Arc::new(Fake::default());
    let store = MemoryStore::new();
    let engine = SyncEngine::new(
        fake.clone(),
        Arc::new(store.clone()),
        SyncOptions { conversation_pages: 1, history_pages: pages },
    );
    (fake, store, engine)
}

fn me() -> AccountKey {
    AccountKey::new("fake", "me")
}

fn range(oldest: i64, newest: i64) -> HeldRange {
    HeldRange {
        oldest: Position::new(at(oldest), format!("m{oldest:03}")),
        newest: Position::new(at(newest), format!("m{newest:03}")),
    }
}

async fn held(store: &MemoryStore, conversation: &str) -> (Vec<HeldRange>, bool) {
    let state = store.sync_state(&me(), &conversation.into()).await.unwrap().unwrap();
    (state.ranges, state.history_complete)
}

async fn stored_ids(store: &MemoryStore, conversation: &str) -> Vec<String> {
    let rows = store
        .messages(&me(), &conversation.into(), MessageRange::Latest { limit: 100 })
        .await
        .unwrap();
    rows.iter().map(|m| m.id.as_str().to_owned()).collect()
}

#[tokio::test]
async fn first_sync_pulls_conversations_and_short_history_completely() {
    let (fake, store, engine) = setup(2);
    for minute in 0..3 {
        fake.post("c", minute);
    }
    let report = engine.sync_once().await.unwrap();
    assert_eq!(report.conversations, 1);
    assert_eq!(report.messages, 3);
    assert_eq!(report.pending, 0);
    assert_eq!(held(&store, "c").await, (vec![range(0, 2)], true));
    // Nothing changed: no history is read again.
    let reads = *fake.reads.lock().unwrap();
    engine.sync_once().await.unwrap();
    assert_eq!(*fake.reads.lock().unwrap(), reads);
}

#[tokio::test]
async fn a_new_message_syncs_until_it_meets_what_is_held() {
    let (fake, store, engine) = setup(1);
    for minute in 0..10 {
        fake.post("c", minute);
    }
    engine.sync_once().await.unwrap();
    assert_eq!(held(&store, "c").await, (vec![range(8, 9)], false));
    fake.post("c", 10);
    engine.sync_once().await.unwrap();
    assert_eq!(held(&store, "c").await, (vec![range(8, 10)], false), "joined, no gap");
}

#[tokio::test]
async fn a_gap_stays_recorded_until_backfill_fills_it() {
    let (fake, store, engine) = setup(1);
    for minute in 0..6 {
        fake.post("c", minute);
    }
    engine.sync_once().await.unwrap();
    for minute in 6..11 {
        fake.post("c", minute);
    }
    engine.sync_once().await.unwrap();
    assert_eq!(
        held(&store, "c").await,
        (vec![range(4, 5), range(9, 10)], false),
        "gap 6..8 recorded"
    );
    // Continues from where the last walk stopped.
    assert_eq!(engine.backfill(&"c".into(), 2).await.unwrap(), 4);
    assert_eq!(held(&store, "c").await, (vec![range(4, 10)], false), "gap filled and joined");
    engine.backfill(&"c".into(), 10).await.unwrap();
    assert_eq!(held(&store, "c").await, (vec![range(0, 10)], true));
    assert_eq!(stored_ids(&store, "c").await.len(), 11);
    assert_eq!(engine.backfill(&"c".into(), 10).await.unwrap(), 0, "complete: nothing to read");
}

#[tokio::test]
async fn backfill_after_restart_pages_from_the_newest_again() {
    let (fake, store, engine) = setup(1);
    for minute in 0..6 {
        fake.post("c", minute);
    }
    engine.sync_once().await.unwrap();
    // A new engine has no cursor; history is re-read and merged.
    let engine = SyncEngine::new(fake.clone(), Arc::new(store.clone()), SyncOptions::default());
    engine.backfill(&"c".into(), 10).await.unwrap();
    assert_eq!(held(&store, "c").await, (vec![range(0, 5)], true));
    assert_eq!(stored_ids(&store, "c").await.len(), 6);
}

#[tokio::test]
async fn live_messages_extend_the_newest_range_and_the_list_row() {
    let (fake, store, engine) = setup(2);
    for minute in 0..3 {
        fake.post("c", minute);
    }
    engine.sync_once().await.unwrap();
    let mut live = msg("c", 3);
    live.sent_at = None;
    live.author = Some(Author::User(UserId::new("ada")));
    engine.apply_event(&Event::MessageAdded(Box::new(live))).await.unwrap();
    let (ranges, _) = held(&store, "c").await;
    assert_eq!(ranges.len(), 1);
    assert_eq!(ranges[0].newest.id.as_str(), "m003", "live message joins the range");
    let row = store.conversation(&me(), &"c".into()).await.unwrap().unwrap();
    assert_eq!(row.last_message.as_ref().map(|m| m.id.as_str()), Some("m003"));
    assert_eq!(row.unread, Some(true));

    engine
        .apply_event(&Event::Read {
            conversation: "c".into(),
            user: UserId::new("me"),
            up_to: "m003".into(),
        })
        .await
        .unwrap();
    let row = store.conversation(&me(), &"c".into()).await.unwrap().unwrap();
    assert_eq!(row.read_up_to.as_ref().map(|m| m.as_str()), Some("m003"));
    assert_eq!(row.unread, Some(false));
}

#[tokio::test]
async fn a_hint_or_reconcile_stops_live_bridging_and_marks_stale() {
    let (fake, store, engine) = setup(2);
    fake.post("c", 0);
    fake.post("d", 0);
    engine.sync_once().await.unwrap();
    engine
        .apply_event(&Event::ConversationChanged { conversation: "c".into(), thread: None })
        .await
        .unwrap();
    assert_eq!(engine.pending().unwrap(), [ConversationId::new("c")]);
    engine.apply_event(&Event::MessageAdded(Box::new(msg("c", 5)))).await.unwrap();
    let (ranges, _) = held(&store, "c").await;
    assert_eq!(ranges[0].newest.id.as_str(), "m000", "no bridge over a missed message");
    engine.apply_event(&Event::Reconcile(ReconcileReason::Overflow)).await.unwrap();
    let reads = *fake.reads.lock().unwrap();
    engine.sync_once().await.unwrap();
    assert_eq!(*fake.reads.lock().unwrap() - reads, 2, "every stored conversation re-read");
    assert!(engine.pending().unwrap().is_empty());
}

#[tokio::test]
async fn deletions_and_reactions_apply_to_stored_messages() {
    let (fake, store, engine) = setup(2);
    fake.post("c", 0);
    fake.post("c", 1);
    engine.sync_once().await.unwrap();
    let c: ConversationId = "c".into();
    let react = |user: &str, key: Option<&str>| Event::ReactionChanged {
        conversation: c.clone(),
        message: "m001".into(),
        user: UserId::new(user),
        key: key.map(Into::into),
    };
    engine.apply_event(&react("ada", Some("like"))).await.unwrap();
    engine.apply_event(&react("bo", Some("like"))).await.unwrap();
    engine.apply_event(&react("bo", Some("heart"))).await.unwrap();
    engine.apply_event(&react("ada", None)).await.unwrap();
    let m = store.message(&me(), &c, &"m001".into()).await.unwrap().unwrap();
    let mut got: Vec<_> =
        m.reactions.unwrap().into_iter().map(|r| (r.key, r.users.len())).collect();
    got.sort();
    assert_eq!(got, [("heart".to_owned(), 1), ("like".to_owned(), 1)]);
    let removed = Event::ReactionRemoved {
        conversation: c.clone(),
        message: "m001".into(),
        user: UserId::new("bo"),
        key: "like".into(),
    };
    engine.apply_event(&removed).await.unwrap();
    let m = store.message(&me(), &c, &"m001".into()).await.unwrap().unwrap();
    let left: Vec<_> = m.reactions.unwrap().into_iter().map(|r| r.key).collect();
    assert_eq!(left, ["heart"], "only the removed one goes");

    engine
        .apply_event(&Event::MessageDeleted { conversation: c.clone(), message: "m000".into() })
        .await
        .unwrap();
    // A later full re-read brings the old copy back from the network.
    engine.backfill(&c, 5).await.unwrap();
    let m = store.message(&me(), &c, &"m000".into()).await.unwrap().unwrap();
    assert!(m.deleted && m.body.text.is_empty(), "stays deleted");
}

#[tokio::test]
async fn a_message_for_an_unknown_conversation_marks_it_for_sync() {
    let (fake, store, engine) = setup(2);
    fake.post("c", 0);
    engine.apply_event(&Event::MessageAdded(Box::new(msg("c", 0)))).await.unwrap();
    assert_eq!(engine.pending().unwrap(), [ConversationId::new("c")]);
    assert!(store.message(&me(), &"c".into(), &"m000".into()).await.unwrap().is_some());
    engine.sync_once().await.unwrap();
    assert!(store.conversation(&me(), &"c".into()).await.unwrap().is_some());
}

#[tokio::test]
async fn a_long_absence_leaves_a_gap_that_backfill_fills_even_when_the_start_is_held() {
    let (fake, store, engine) = setup(1);
    fake.post("c", 0);
    engine.sync_once().await.unwrap();
    assert_eq!(held(&store, "c").await, (vec![range(0, 0)], true));
    for minute in 1..9 {
        fake.post("c", minute);
    }
    engine.sync_once().await.unwrap();
    assert_eq!(held(&store, "c").await, (vec![range(0, 0), range(7, 8)], true));
    engine.backfill(&"c".into(), 10).await.unwrap();
    assert_eq!(held(&store, "c").await, (vec![range(0, 8)], true));
    assert_eq!(stored_ids(&store, "c").await.len(), 9);
    assert_eq!(engine.backfill(&"c".into(), 10).await.unwrap(), 0);
}

#[tokio::test]
async fn an_empty_conversation_that_filled_up_is_still_backfilled() {
    let (fake, store, engine) = setup(1);
    engine.sync_conversation(&"c".into()).await.unwrap();
    assert_eq!(held(&store, "c").await, (vec![], true));
    for minute in 0..6 {
        fake.post("c", minute);
    }
    engine.sync_once().await.unwrap();
    assert_eq!(held(&store, "c").await, (vec![range(4, 5)], false));
    engine.backfill(&"c".into(), 10).await.unwrap();
    assert_eq!(stored_ids(&store, "c").await.len(), 6);
}

#[tokio::test]
async fn a_miss_during_a_walk_outlives_the_walk() {
    let (fake, store, engine) = setup(1);
    let engine = Arc::new(engine);
    fake.post("c", 0);
    let (hook_fake, hook_engine) = (fake.clone(), engine.clone());
    *fake.after_read.lock().unwrap() = Some(Box::new(move || {
        // Posted after the page was read; the stream only hints at it.
        hook_fake.post("c", 1);
        let hint = Event::ConversationChanged { conversation: "c".into(), thread: None };
        let mut hint = Box::pin(hook_engine.apply_event(&hint));
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        assert!(hint.as_mut().poll(&mut cx).is_ready());
    }));
    engine.sync_once().await.unwrap();
    assert_eq!(engine.pending().unwrap(), [ConversationId::new("c")]);
    fake.post("c", 2);
    engine.apply_event(&Event::MessageAdded(Box::new(msg("c", 2)))).await.unwrap();
    assert_eq!(held(&store, "c").await.0, [range(0, 0)], "no bridge over the missed message");
    engine.sync_once().await.unwrap();
    assert_eq!(stored_ids(&store, "c").await.len(), 3);
}

#[tokio::test]
async fn a_list_read_before_a_live_message_keeps_that_message_as_the_last() {
    let (fake, store, engine) = setup(1);
    let engine = Arc::new(engine);
    fake.post("c", 0);
    engine.sync_once().await.unwrap();
    fake.conversations.lock().unwrap()[0].unread = Some(false);
    let (hook_fake, hook_engine) = (fake.clone(), engine.clone());
    *fake.after_list.lock().unwrap() = Some(Box::new(move || {
        hook_fake.post("c", 1);
        let live = Event::MessageAdded(Box::new(msg("c", 1)));
        let mut live = Box::pin(hook_engine.apply_event(&live));
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        assert!(live.as_mut().poll(&mut cx).is_ready());
    }));
    engine.sync_once().await.unwrap();
    let last = || async {
        let row = store.conversation(&me(), &"c".into()).await.unwrap().unwrap();
        (row.last_message.unwrap().id.to_string(), row.unread)
    };
    assert_eq!(last().await, ("m001".to_owned(), Some(true)));

    // A last message that is gone from the list goes from the row too.
    let first = msg("c", 0);
    let mut row = fake.conversations.lock().unwrap()[0].clone();
    (row.last_activity, row.last_message) = (first.sent_at, Some(first));
    fake.conversations.lock().unwrap()[0] = row;
    engine.sync_once().await.unwrap();
    assert_eq!(last().await.0, "m000");
}

#[tokio::test]
async fn pruned_messages_are_not_marked_held_by_a_resumed_backfill() {
    let (fake, store, engine) = setup(2);
    for minute in 0..8 {
        fake.post("c", minute);
    }
    engine.sync_once().await.unwrap();
    assert_eq!(held(&store, "c").await, (vec![range(4, 7)], false));
    store.prune(&me(), at(6)).await.unwrap();
    engine.backfill(&"c".into(), 10).await.unwrap();
    // The walk resumed below 4, so 5 is still missing.
    assert_eq!(held(&store, "c").await, (vec![range(0, 4), range(6, 7)], true));
    engine.backfill(&"c".into(), 10).await.unwrap();
    assert_eq!(held(&store, "c").await, (vec![range(0, 7)], true));
    assert_eq!(stored_ids(&store, "c").await.len(), 8);
}
