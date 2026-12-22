//! Behaviour every [`MessageStore`] backend must show. A backend's tests
//! call [`run`] with a factory for empty stores:
//!
//! ```ignore
//! #[tokio::test]
//! async fn conformance() {
//!     messaging_store::conformance::run(|| async { MyStore::open_temp().await }).await;
//! }
//! ```
//!
//! Checks panic with the name of the rule that failed.

use crate::*;
use chrono::{DateTime, TimeZone, Utc};
use messaging_core::{
    Attachment, AttachmentKind, Body, Conversation, ConversationId, ConversationKind, Message,
    Reaction, UserId,
};
use std::future::Future;

/// Run every check, each on a fresh store from `new_store`.
pub async fn run<S, F, Fut>(new_store: F)
where
    S: MessageStore,
    F: Fn() -> Fut,
    Fut: Future<Output = S>,
{
    conversations_page_by_latest_activity(&new_store().await).await;
    conversation_merge_keeps_known_fields(&new_store().await).await;
    message_ranges_are_newest_first(&new_store().await).await;
    writes_wait_for_commit(&new_store().await).await;
    invalid_rows_are_rejected(&new_store().await).await;
    deleted_messages_stay_deleted(&new_store().await).await;
    older_edits_never_win(&new_store().await).await;
    download_handles_are_not_stored(&new_store().await).await;
    sync_state_round_trips(&new_store().await).await;
    outbox_keeps_send_order(&new_store().await).await;
    search_finds_text_names_and_files(&new_store().await).await;
    search_treats_wildcards_as_text(&new_store().await).await;
    prune_drops_old_messages_and_trims_ranges(&new_store().await).await;
    accounts_are_isolated_and_wiped(&new_store().await).await;
    remove_conversation_drops_its_messages(&new_store().await).await;
}

fn me() -> AccountKey {
    AccountKey::new("test", "me")
}

fn at(minute: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap() + chrono::Duration::minutes(minute.into())
}

fn message(conversation: &str, id: &str, minute: u32, text: &str) -> Message {
    let mut m = Message::new(id, conversation);
    m.sent_at = Some(at(minute));
    m.body = Body::text(text);
    m
}

fn conversation(id: &str, minute: Option<u32>) -> Conversation {
    let mut c = Conversation::new(id, ConversationKind::Group);
    c.last_activity = minute.map(at);
    c
}

async fn write<S: MessageStore>(store: &S, f: impl FnOnce(&mut Vec<Message>)) {
    let mut rows = vec![];
    f(&mut rows);
    let mut txn = store.transaction(&me()).await.unwrap();
    txn.upsert_messages(&rows).await.unwrap();
    txn.commit().await.unwrap();
}

fn ids(messages: &[Message]) -> Vec<&str> {
    messages.iter().map(|m| m.id.as_str()).collect()
}

async fn conversations_page_by_latest_activity<S: MessageStore>(store: &S) {
    let mut txn = store.transaction(&me()).await.unwrap();
    txn.upsert_conversations(&[
        conversation("a", Some(1)),
        conversation("b", Some(3)),
        conversation("c", None),
        conversation("d", Some(2)),
    ])
    .await
    .unwrap();
    txn.commit().await.unwrap();
    let first = store.conversations(&me(), 2, None).await.unwrap();
    let got: Vec<_> = first.items.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(got, ["b", "d"], "conversations: newest activity first");
    let second = store.conversations(&me(), 2, first.next.as_ref()).await.unwrap();
    let got: Vec<_> = second.items.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(got, ["a", "c"], "conversations: unknown activity last");
    assert!(second.next.is_none(), "conversations: last page has no cursor");
    let foreign = messaging_core::Cursor::wrap(1u8);
    assert_eq!(
        store.conversations(&me(), 2, Some(&foreign)).await.err().map(|e| e.code),
        Some(ErrorCode::Invalid),
        "conversations: foreign cursor rejected"
    );
    let other = AccountKey::new("test", "other");
    assert!(
        store.conversations(&other, 2, first.next.as_ref()).await.is_err(),
        "conversations: cursor bound to its account"
    );
}

async fn conversation_merge_keeps_known_fields<S: MessageStore>(store: &S) {
    let mut full = conversation("a", Some(5));
    full.title = Some("Launch".into());
    full.muted = Some(true);
    full.read_up_to = Some("m1".into());
    let mut txn = store.transaction(&me()).await.unwrap();
    txn.upsert_conversations(&[full]).await.unwrap();
    txn.commit().await.unwrap();
    let mut partial = conversation("a", Some(4));
    partial.unread = Some(true);
    let mut txn = store.transaction(&me()).await.unwrap();
    txn.upsert_conversations(&[partial]).await.unwrap();
    txn.commit().await.unwrap();
    let got = store.conversation(&me(), &"a".into()).await.unwrap().unwrap();
    assert_eq!(got.title.as_deref(), Some("Launch"), "conversation merge: title kept");
    assert_eq!(got.muted, Some(true), "conversation merge: muted kept");
    assert_eq!(got.read_up_to.as_ref().map(|m| m.as_str()), Some("m1"));
    assert_eq!(got.unread, Some(true), "conversation merge: new field applied");
    assert_eq!(got.last_activity, Some(at(5)), "conversation merge: activity never goes back");
}

async fn message_ranges_are_newest_first<S: MessageStore>(store: &S) {
    write(store, |rows| {
        for (i, id) in ["m1", "m2", "m3", "m4", "m5"].iter().enumerate() {
            rows.push(message("c", id, i as u32, "x"));
        }
        // Same time: the id breaks the tie.
        rows.push(message("c", "m3b", 2, "x"));
    })
    .await;
    let c: ConversationId = "c".into();
    let latest = store.messages(&me(), &c, MessageRange::Latest { limit: 3 }).await.unwrap();
    assert_eq!(ids(&latest), ["m5", "m4", "m3b"], "ranges: latest");
    let before = store
        .messages(
            &me(),
            &c,
            MessageRange::Before { position: Position::new(at(2), "m3b"), limit: 2 },
        )
        .await
        .unwrap();
    assert_eq!(ids(&before), ["m3", "m2"], "ranges: before excludes the position");
    let after = store
        .messages(&me(), &c, MessageRange::After { position: Position::new(at(1), "m2"), limit: 2 })
        .await
        .unwrap();
    assert_eq!(ids(&after), ["m3b", "m3"], "ranges: after takes the nearest, newest first");
    let missing = store.messages(&me(), &"none".into(), MessageRange::Latest { limit: 3 }).await;
    assert!(missing.unwrap().is_empty(), "ranges: unknown conversation is empty");
    let one = store.message(&me(), &c, &"m2".into()).await.unwrap().unwrap();
    assert_eq!(one.sent_at, Some(at(1)), "message: read by id");
}

async fn writes_wait_for_commit<S: MessageStore>(store: &S) {
    let mut txn = store.transaction(&me()).await.unwrap();
    txn.upsert_messages(&[message("c", "m1", 0, "x")]).await.unwrap();
    txn.upsert_conversations(&[conversation("c", Some(0))]).await.unwrap();
    assert!(
        store.message(&me(), &"c".into(), &"m1".into()).await.unwrap().is_none(),
        "transactions: nothing visible before commit"
    );
    drop(txn);
    assert!(
        store.conversation(&me(), &"c".into()).await.unwrap().is_none(),
        "transactions: a dropped transaction changes nothing"
    );
}

async fn invalid_rows_are_rejected<S: MessageStore>(store: &S) {
    let mut undated = message("c", "m2", 0, "x");
    undated.sent_at = None;
    let mut txn = store.transaction(&me()).await.unwrap();
    let error = txn.upsert_messages(&[message("c", "m1", 0, "x"), undated]).await.unwrap_err();
    assert_eq!(error.code, ErrorCode::Invalid, "messages need a sent time");
    txn.commit().await.unwrap();
    assert!(
        store.message(&me(), &"c".into(), &"m1".into()).await.unwrap().is_none(),
        "a rejected call keeps none of its rows"
    );
}

async fn deleted_messages_stay_deleted<S: MessageStore>(store: &S) {
    let c: ConversationId = "c".into();
    write(store, |rows| rows.push(message("c", "m1", 0, "secret"))).await;
    let mut txn = store.transaction(&me()).await.unwrap();
    txn.tombstone(&c, &["m1".into(), "m2".into()]).await.unwrap();
    txn.commit().await.unwrap();
    // Older copies arrive later (backfill after being offline).
    write(store, |rows| {
        rows.push(message("c", "m1", 0, "secret"));
        rows.push(message("c", "m2", 1, "secret too"));
    })
    .await;
    for id in ["m1", "m2"] {
        let got = store.message(&me(), &c, &id.into()).await.unwrap().unwrap();
        assert!(got.deleted, "tombstones: {id} stays deleted");
        assert!(got.body.text.is_empty(), "tombstones: {id} keeps no text");
    }
    if store.capabilities().search {
        let hits = store
            .search(&me(), &SearchQuery { text: "secret".into(), conversation: None, limit: 10 })
            .await
            .unwrap();
        assert!(hits.is_empty(), "tombstones: deleted text is not searchable");
    }
}

async fn older_edits_never_win<S: MessageStore>(store: &S) {
    let c: ConversationId = "c".into();
    let mut edited = message("c", "m1", 0, "v2");
    edited.edited_at = Some(at(10));
    edited.reactions = Some(vec![Reaction { key: "like".into(), users: vec![UserId::new("u")] }]);
    edited.author_name = Some("Ada".into());
    write(store, |rows| rows.push(edited)).await;
    write(store, |rows| rows.push(message("c", "m1", 0, "v1"))).await;
    let got = store.message(&me(), &c, &"m1".into()).await.unwrap().unwrap();
    assert_eq!(got.body.text, "v2", "edits: an unedited copy does not replace an edit");
    let mut older = message("c", "m1", 0, "v1.5");
    older.edited_at = Some(at(5));
    write(store, |rows| rows.push(older)).await;
    let got = store.message(&me(), &c, &"m1".into()).await.unwrap().unwrap();
    assert_eq!(got.body.text, "v2", "edits: an older edit does not replace a newer one");
    let mut newer = message("c", "m1", 0, "v3");
    newer.edited_at = Some(at(20));
    write(store, |rows| rows.push(newer)).await;
    let got = store.message(&me(), &c, &"m1".into()).await.unwrap().unwrap();
    assert_eq!(got.body.text, "v3", "edits: a newer edit wins");
    assert_eq!(got.reactions.as_ref().map(Vec::len), Some(1), "unknown reactions keep stored");
    assert_eq!(got.author_name.as_deref(), Some("Ada"), "unknown author name keeps stored");
}

async fn download_handles_are_not_stored<S: MessageStore>(store: &S) {
    struct Source;
    #[async_trait::async_trait]
    impl messaging_core::AttachmentSource for Source {
        async fn download(&self, _: usize) -> Result<Vec<u8>> {
            Ok(vec![])
        }
    }
    let mut m = message("c", "m1", 0, "file");
    m.attachments.push(Attachment {
        id: Some("att-1".into()),
        kind: AttachmentKind::File,
        name: Some("Plan.docx".into()),
        mime_type: None,
        size: Some(10),
        link: Some("https://example.com/plan".into()),
        source: Some(std::sync::Arc::new(Source)),
    });
    write(store, |rows| rows.push(m)).await;
    let got = store.message(&me(), &"c".into(), &"m1".into()).await.unwrap().unwrap();
    let a = &got.attachments[0];
    assert!(a.source.is_none(), "attachments: download handle not stored");
    assert_eq!(a.id.as_deref(), Some("att-1"), "attachments: id kept for later download");
    assert_eq!(a.name.as_deref(), Some("Plan.docx"));
    assert_eq!(a.link.as_deref(), Some("https://example.com/plan"));
    assert_eq!(a.size, Some(10));
}

async fn sync_state_round_trips<S: MessageStore>(store: &S) {
    let mut state = SyncState::new("c");
    state
        .ranges
        .push(HeldRange { oldest: Position::new(at(0), "m1"), newest: Position::new(at(3), "m4") });
    state.synced_at = Some(at(4));
    let mut txn = store.transaction(&me()).await.unwrap();
    txn.set_sync_state(&state).await.unwrap();
    txn.commit().await.unwrap();
    let got = store.sync_state(&me(), &"c".into()).await.unwrap();
    assert_eq!(got, Some(state), "sync state: stored as written");
    assert_eq!(store.sync_state(&me(), &"x".into()).await.unwrap(), None);
}

fn queued(local_id: &str, minute: u32) -> OutboxItem {
    OutboxItem {
        local_id: local_id.into(),
        conversation: "c".into(),
        text: format!("text {local_id}"),
        html: false,
        mentions: vec![],
        reply_to: None,
        created_at: at(minute),
        attempts: 0,
        state: OutboxState::Pending,
    }
}

async fn outbox_keeps_send_order<S: MessageStore>(store: &S) {
    let mut txn = store.transaction(&me()).await.unwrap();
    txn.put_outbox(&queued("b", 2)).await.unwrap();
    txn.put_outbox(&queued("a", 1)).await.unwrap();
    txn.put_outbox(&queued("c", 3)).await.unwrap();
    txn.commit().await.unwrap();
    let mut sending = queued("a", 1);
    sending.state = OutboxState::Unknown;
    sending.attempts = 1;
    let mut txn = store.transaction(&me()).await.unwrap();
    txn.put_outbox(&sending).await.unwrap();
    txn.remove_outbox("c").await.unwrap();
    txn.commit().await.unwrap();
    let got = store.outbox(&me()).await.unwrap();
    let order: Vec<_> = got.iter().map(|o| o.local_id.as_str()).collect();
    assert_eq!(order, ["a", "b"], "outbox: oldest first, removed items gone");
    assert_eq!(got[0].state, OutboxState::Unknown, "outbox: state replaced by local id");
    assert_eq!(got[0].attempts, 1);
    let mut txn = store.transaction(&me()).await.unwrap();
    assert!(txn.put_outbox(&queued("", 0)).await.is_err(), "outbox: local id required");
}

async fn search_finds_text_names_and_files<S: MessageStore>(store: &S) {
    if !store.capabilities().search {
        let query = SearchQuery { text: "x".into(), conversation: None, limit: 1 };
        assert_eq!(
            store.search(&me(), &query).await.err().map(|e| e.code),
            Some(ErrorCode::Unsupported),
            "search: Unsupported when not offered"
        );
        return;
    }
    write(store, |rows| {
        rows.push(message("c", "m1", 0, "The Quarterly plan is ready"));
        rows.push(message("d", "m2", 1, "see the quarterly numbers"));
        let mut named = message("c", "m3", 2, "hello");
        named.author_name = Some("Quarterly Bot".into());
        rows.push(named);
        let mut file = message("c", "m4", 3, "");
        file.attachments.push(Attachment {
            id: None,
            kind: AttachmentKind::File,
            name: Some("quarterly.xlsx".into()),
            mime_type: None,
            size: None,
            link: None,
            source: None,
        });
        rows.push(file);
        rows.push(message("c", "m5", 4, "unrelated"));
    })
    .await;
    let query = |text: &str, conversation: Option<&str>| SearchQuery {
        text: text.into(),
        conversation: conversation.map(Into::into),
        limit: 10,
    };
    let hits = store.search(&me(), &query("QUARTERLY", None)).await.unwrap();
    let got: Vec<_> = hits.iter().map(|h| h.position.id.as_str()).collect();
    assert_eq!(got, ["m4", "m3", "m2", "m1"], "search: case-insensitive, newest first");
    let first = hits.iter().find(|h| h.position.id.as_str() == "m1").unwrap();
    let (start, end) = first.highlights[0];
    let marked: String = first.snippet.chars().skip(start).take(end - start).collect();
    assert_eq!(marked, "Quarterly", "search: highlight covers the match");
    let scoped = store.search(&me(), &query("quarterly", Some("d"))).await.unwrap();
    assert_eq!(scoped.len(), 1, "search: scoped to one conversation");
    assert_eq!(scoped[0].conversation.as_str(), "d");
    let other = store.search(&AccountKey::new("test", "other"), &query("quarterly", None)).await;
    assert!(other.unwrap().is_empty(), "search: scoped to the account");
}

async fn search_treats_wildcards_as_text<S: MessageStore>(store: &S) {
    if !store.capabilities().search {
        return;
    }
    write(store, |rows| {
        rows.push(message("c", "m1", 0, "100% done"));
        rows.push(message("c", "m2", 1, "1000 done"));
        rows.push(message("c", "m3", 2, "a_b and a\\b"));
        rows.push(message("c", "m4", 3, "Émile ÉTÉ"));
    })
    .await;
    let find = |text: &str| SearchQuery { text: text.into(), conversation: None, limit: 10 };
    let ids = |hits: Vec<SearchHit>| -> Vec<String> {
        hits.into_iter().map(|h| h.position.id.as_str().to_owned()).collect()
    };
    assert_eq!(
        ids(store.search(&me(), &find("0%")).await.unwrap()),
        ["m1"],
        "search: % is literal"
    );
    assert_eq!(
        ids(store.search(&me(), &find("a_b")).await.unwrap()),
        ["m3"],
        "search: _ is literal"
    );
    assert_eq!(
        ids(store.search(&me(), &find("a\\b")).await.unwrap()),
        ["m3"],
        "search: \\ is literal"
    );
    assert_eq!(
        ids(store.search(&me(), &find("été")).await.unwrap()),
        ["m4"],
        "search: non-ASCII case"
    );
    assert_eq!(
        ids(store.search(&me(), &find("é")).await.unwrap()),
        ["m4"],
        "search: one character"
    );
    assert!(store.search(&me(), &find("  ")).await.is_err(), "search: empty query is Invalid");
}

async fn prune_drops_old_messages_and_trims_ranges<S: MessageStore>(store: &S) {
    write(store, |rows| {
        for i in 0..5u32 {
            rows.push(message("c", &format!("m{i}"), i, "x"));
        }
    })
    .await;
    let mut state = SyncState::new("c");
    state.history_complete = true;
    state
        .ranges
        .push(HeldRange { oldest: Position::new(at(0), "m0"), newest: Position::new(at(4), "m4") });
    let mut txn = store.transaction(&me()).await.unwrap();
    txn.set_sync_state(&state).await.unwrap();
    txn.put_outbox(&queued("q", 0)).await.unwrap();
    txn.commit().await.unwrap();
    assert_eq!(store.prune(&me(), at(2)).await.unwrap(), 2, "prune: count removed");
    let left =
        store.messages(&me(), &"c".into(), MessageRange::Latest { limit: 10 }).await.unwrap();
    assert_eq!(ids(&left), ["m4", "m3", "m2"]);
    let state = store.sync_state(&me(), &"c".into()).await.unwrap().unwrap();
    assert!(!state.history_complete, "prune: history no longer complete");
    assert_eq!(
        state.ranges[0].oldest,
        Position::new(at(2), "m2"),
        "prune: range starts at oldest kept"
    );
    assert_eq!(store.outbox(&me()).await.unwrap().len(), 1, "prune: send queue kept");
}

async fn accounts_are_isolated_and_wiped<S: MessageStore>(store: &S) {
    let other = AccountKey::new("test", "other");
    write(store, |rows| rows.push(message("c", "m1", 0, "mine"))).await;
    let mut txn = store.transaction(&other).await.unwrap();
    txn.upsert_messages(&[message("c", "m1", 0, "theirs")]).await.unwrap();
    txn.put_outbox(&queued("q", 0)).await.unwrap();
    txn.commit().await.unwrap();
    let mine = store.message(&me(), &"c".into(), &"m1".into()).await.unwrap().unwrap();
    assert_eq!(mine.body.text, "mine", "accounts: same ids do not collide");
    store.wipe(&other).await.unwrap();
    assert!(store.message(&other, &"c".into(), &"m1".into()).await.unwrap().is_none());
    assert!(store.outbox(&other).await.unwrap().is_empty(), "wipe: send queue gone");
    assert!(
        store.message(&me(), &"c".into(), &"m1".into()).await.unwrap().is_some(),
        "wipe: other accounts untouched"
    );
}

async fn remove_conversation_drops_its_messages<S: MessageStore>(store: &S) {
    let mut txn = store.transaction(&me()).await.unwrap();
    txn.upsert_conversations(&[conversation("c", Some(0)), conversation("d", Some(0))])
        .await
        .unwrap();
    txn.upsert_messages(&[message("c", "m1", 0, "x"), message("d", "m1", 0, "y")]).await.unwrap();
    txn.set_sync_state(&SyncState::new("c")).await.unwrap();
    txn.commit().await.unwrap();
    let mut txn = store.transaction(&me()).await.unwrap();
    txn.remove_conversation(&"c".into()).await.unwrap();
    txn.commit().await.unwrap();
    assert!(store.conversation(&me(), &"c".into()).await.unwrap().is_none());
    assert!(store.message(&me(), &"c".into(), &"m1".into()).await.unwrap().is_none());
    assert!(store.sync_state(&me(), &"c".into()).await.unwrap().is_none());
    assert!(store.message(&me(), &"d".into(), &"m1".into()).await.unwrap().is_some());
}
