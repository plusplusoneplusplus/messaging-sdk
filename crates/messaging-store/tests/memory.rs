//! The in-memory store against the shared conformance checks.
use messaging_store::{conformance, MemoryStore, MessageStore};

#[tokio::test]
async fn memory_store_passes_conformance() {
    conformance::run(|| async { MemoryStore::new() }).await;
}

#[tokio::test]
async fn clones_share_data_and_cursors() {
    use messaging_core::{Conversation, ConversationKind};
    let store = MemoryStore::new();
    let clone = store.clone();
    let account = messaging_store::AccountKey::new("test", "me");
    let mut txn = store.transaction(&account).await.unwrap();
    txn.upsert_conversations(&[
        Conversation::new("a", ConversationKind::Direct),
        Conversation::new("b", ConversationKind::Direct),
    ])
    .await
    .unwrap();
    txn.commit().await.unwrap();
    let page = store.conversations(&account, 1, None).await.unwrap();
    let next = clone.conversations(&account, 1, page.next.as_ref()).await.unwrap();
    assert_eq!(next.items[0].id.as_str(), "b");
    // Another store's cursor is rejected.
    assert!(MemoryStore::new().conversations(&account, 1, page.next.as_ref()).await.is_err());
}
