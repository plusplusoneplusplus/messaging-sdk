//! The offline send queue against a fake network.
use messaging_core::*;
use messaging_store::{
    AccountKey, FlushReport, MemoryStore, MessageStore, OutboxState, SyncEngine, SyncOptions,
};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Fake {
    /// Scripted results for the next sends; empty means success.
    results: Mutex<VecDeque<MessagingError>>,
    sent: Mutex<Vec<(String, String)>>,
}

#[async_trait]
impl MessagingClient for Fake {
    fn account(&self) -> Account {
        Account { provider: "fake", id: UserId::new("me"), display_name: None }
    }
    fn capabilities(&self) -> Capabilities {
        Capabilities { send: true, ..Default::default() }
    }
    async fn send(&self, conversation: &ConversationId, draft: Draft) -> Result<MessageId> {
        tokio::task::yield_now().await; // Let another flush run meanwhile.
        if let Some(error) = self.results.lock().unwrap().pop_front() {
            return Err(error);
        }
        let mut sent = self.sent.lock().unwrap();
        sent.push((conversation.as_str().to_owned(), draft.text));
        Ok(MessageId::new(format!("net-{}", sent.len())))
    }
}

fn setup() -> (Arc<Fake>, MemoryStore, SyncEngine) {
    let fake = Arc::new(Fake::default());
    let store = MemoryStore::new();
    let engine = SyncEngine::new(fake.clone(), Arc::new(store.clone()), SyncOptions::default());
    (fake, store, engine)
}

fn me() -> AccountKey {
    AccountKey::new("fake", "me")
}

async fn states(store: &MemoryStore) -> Vec<(String, OutboxState)> {
    store.outbox(&me()).await.unwrap().into_iter().map(|o| (o.text, o.state)).collect()
}

#[tokio::test]
async fn queued_sends_go_out_in_order_and_clear_once_stored() {
    let (fake, store, engine) = setup();
    let c: ConversationId = "c".into();
    let first = engine.queue_send(&c, &Draft::text("one")).await.unwrap();
    engine.queue_send(&c, &Draft::text("two")).await.unwrap();
    assert_eq!(first.state, OutboxState::Pending);
    assert_eq!(store.outbox(&me()).await.unwrap().len(), 2, "stored before any network call");

    let report = engine.flush_outbox().await.unwrap();
    assert_eq!(report, FlushReport { sent: 2, waiting: 0, needs_user: 0 });
    assert_eq!(
        *fake.sent.lock().unwrap(),
        [("c".into(), "one".into()), ("c".into(), "two".into())]
    );
    assert_eq!(
        states(&store).await,
        [
            ("one".into(), OutboxState::Sent { message: "net-1".into() }),
            ("two".into(), OutboxState::Sent { message: "net-2".into() })
        ],
        "kept until the message itself is stored"
    );
    // The first message arrives (live event or sync).
    let mut echo = Message::new("net-1", "c");
    echo.sent_at = Some(chrono::Utc::now());
    engine.apply_event(&Event::MessageAdded(Box::new(echo))).await.unwrap();
    engine.flush_outbox().await.unwrap();
    assert_eq!(states(&store).await.len(), 1);
    assert_eq!(fake.sent.lock().unwrap().len(), 2, "nothing sent twice");
}

#[tokio::test]
async fn unknown_delivery_waits_for_the_user_and_holds_later_sends() {
    let (fake, store, engine) = setup();
    let (c, d): (ConversationId, ConversationId) = ("c".into(), "d".into());
    fake.results.lock().unwrap().push_back(MessagingError::unknown(ErrorCode::Timeout));
    let first = engine.queue_send(&c, &Draft::text("one")).await.unwrap();
    engine.queue_send(&c, &Draft::text("two")).await.unwrap();
    engine.queue_send(&d, &Draft::text("other chat")).await.unwrap();

    let report = engine.flush_outbox().await.unwrap();
    assert_eq!(report, FlushReport { sent: 1, waiting: 1, needs_user: 1 });
    assert_eq!(
        *fake.sent.lock().unwrap(),
        [("d".into(), "other chat".into())],
        "other chats go on"
    );
    // Flushing again never resends the unknown one.
    engine.flush_outbox().await.unwrap();
    assert_eq!(fake.sent.lock().unwrap().len(), 1);
    assert_eq!(states(&store).await[0], ("one".into(), OutboxState::Unknown));

    engine.retry_send(&first.local_id).await.unwrap();
    engine.flush_outbox().await.unwrap();
    let sent: Vec<_> = fake.sent.lock().unwrap().iter().map(|s| s.1.clone()).collect();
    assert_eq!(sent, ["other chat", "one", "two"], "order kept after the retry");
    let attempts = store.outbox(&me()).await.unwrap()[0].attempts;
    assert_eq!(attempts, 2);
}

#[tokio::test]
async fn retryable_errors_stay_pending_and_rejections_fail() {
    let (fake, store, engine) = setup();
    let c: ConversationId = "c".into();
    fake.results.lock().unwrap().push_back(MessagingError::new(ErrorCode::Network));
    engine.queue_send(&c, &Draft::text("one")).await.unwrap();
    assert_eq!(
        engine.flush_outbox().await.unwrap(),
        FlushReport { sent: 0, waiting: 1, needs_user: 0 }
    );
    assert_eq!(states(&store).await[0].1, OutboxState::Pending);
    assert_eq!(engine.flush_outbox().await.unwrap().sent, 1, "sent on the next flush");

    fake.results.lock().unwrap().push_back(MessagingError::new(ErrorCode::Rejected));
    let item = engine.queue_send(&c, &Draft::text("two")).await.unwrap();
    engine.flush_outbox().await.unwrap();
    assert_eq!(states(&store).await[1].1, OutboxState::Failed { code: ErrorCode::Rejected });
    engine.discard_send(&item.local_id).await.unwrap();
    assert_eq!(states(&store).await.len(), 1);
    assert_eq!(engine.discard_send("nope").await.unwrap_err().code, ErrorCode::NotFound);
    assert!(
        engine.retry_send(&store.outbox(&me()).await.unwrap()[0].local_id).await.is_err(),
        "only failed or unknown"
    );
}

#[tokio::test]
async fn attachments_are_not_queued() {
    let (_, _, engine) = setup();
    let mut draft = Draft::text("x");
    draft.attachments.push(OutboundAttachment {
        bytes: vec![1],
        filename: "a".into(),
        mime_type: "text/plain".into(),
    });
    assert_eq!(
        engine.queue_send(&"c".into(), &draft).await.err().map(|e| e.code),
        Some(ErrorCode::Unsupported)
    );
}

#[tokio::test]
async fn two_flushes_at_once_send_each_message_once() {
    let (fake, _, engine) = setup();
    let c: ConversationId = "c".into();
    engine.queue_send(&c, &Draft::text("one")).await.unwrap();
    engine.queue_send(&c, &Draft::text("two")).await.unwrap();
    let (a, b) = tokio::join!(engine.flush_outbox(), engine.flush_outbox());
    assert_eq!(a.unwrap().sent + b.unwrap().sent, 2);
    let sent: Vec<String> = fake.sent.lock().unwrap().iter().map(|(_, t)| t.clone()).collect();
    assert_eq!(sent, ["one", "two"]);
}

#[tokio::test]
async fn a_message_discarded_during_a_flush_is_not_sent() {
    let (fake, _, engine) = setup();
    let c: ConversationId = "c".into();
    engine.queue_send(&c, &Draft::text("one")).await.unwrap();
    let two = engine.queue_send(&c, &Draft::text("two")).await.unwrap();
    let (report, discarded) =
        tokio::join!(engine.flush_outbox(), engine.discard_send(&two.local_id));
    discarded.unwrap();
    assert_eq!(report.unwrap().sent, 1);
    assert_eq!(fake.sent.lock().unwrap().len(), 1);
}
