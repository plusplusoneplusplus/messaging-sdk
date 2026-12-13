//! The SQLite store against the shared conformance checks, plus what only a
//! file-backed store can show: reopening, migrations, crash recovery,
//! retention by size.
#![cfg(feature = "sqlite")]
use chrono::{TimeZone, Utc};
use messaging_core::{Body, Message};
use messaging_store::*;

fn account() -> AccountKey {
    AccountKey::new("test", "me")
}

fn message(id: &str, second: i64, text: &str) -> Message {
    let mut m = Message::new(id, "c");
    m.sent_at = Some(Utc.timestamp_opt(1_767_225_600 + second, 123_456_789).unwrap());
    m.body = Body::text(text);
    m
}

#[tokio::test]
async fn in_memory_sqlite_passes_conformance() {
    conformance::run(|| async { SqliteStore::open_in_memory().unwrap() }).await;
}

#[tokio::test]
async fn file_store_passes_conformance() {
    let dirs = std::sync::Mutex::new(vec![]);
    conformance::run(|| {
        let dir = tempfile::tempdir().unwrap();
        let store = SqliteStore::open(&StoreHost::new(dir.path())).unwrap();
        dirs.lock().unwrap().push(dir);
        async move { store }
    })
    .await;
}

#[tokio::test]
async fn data_survives_reopen_and_exact_times_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let host = StoreHost::new(dir.path().join("nested"));
    {
        let store = SqliteStore::open(&host).unwrap();
        assert!(store.capabilities().persistent);
        assert!(!store.capabilities().encrypted);
        let mut txn = store.transaction(&account()).await.unwrap();
        txn.upsert_messages(&[message("m1", 0, "hello")]).await.unwrap();
        txn.commit().await.unwrap();
    }
    let store = SqliteStore::open(&host).unwrap();
    let got = store.message(&account(), &"c".into(), &"m1".into()).await.unwrap().unwrap();
    assert_eq!(got.body.text, "hello");
    assert_eq!(got.sent_at, message("m1", 0, "").sent_at, "nanoseconds kept");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(store.path().unwrap()).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0, "file readable by its owner only");
    }
}

#[tokio::test]
async fn in_flight_sends_become_unknown_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let host = StoreHost::new(dir.path());
    let item = |id: &str, state| OutboxItem {
        local_id: id.into(),
        conversation: "c".into(),
        text: "hi".into(),
        html: false,
        mentions: vec![],
        reply_to: None,
        created_at: Utc.timestamp_opt(1_767_225_600, 0).unwrap(),
        attempts: 1,
        state,
    };
    {
        let store = SqliteStore::open(&host).unwrap();
        let mut txn = store.transaction(&account()).await.unwrap();
        txn.put_outbox(&item("a", OutboxState::Sending)).await.unwrap();
        txn.put_outbox(&item("b", OutboxState::Pending)).await.unwrap();
        txn.commit().await.unwrap();
        // Within one run the state reads back as written.
        assert_eq!(store.outbox(&account()).await.unwrap()[0].state, OutboxState::Sending);
    }
    let store = SqliteStore::open(&host).unwrap();
    let states: Vec<_> =
        store.outbox(&account()).await.unwrap().into_iter().map(|o| o.state).collect();
    assert_eq!(states, [OutboxState::Unknown, OutboxState::Pending]);
}

#[tokio::test]
async fn a_store_from_a_newer_sdk_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let host = StoreHost::new(dir.path());
    drop(SqliteStore::open(&host).unwrap());
    let db =
        rusqlite::Connection::open(dir.path().join(messaging_store::sqlite::FILE_NAME)).unwrap();
    db.pragma_update(None, "user_version", 99).unwrap();
    drop(db);
    let error = SqliteStore::open(&host).err().unwrap();
    assert_eq!(error.code, ErrorCode::Unsupported);
}

#[cfg(not(feature = "sqlcipher"))]
#[tokio::test]
async fn a_key_without_sqlcipher_is_refused_not_ignored() {
    struct Key;
    impl KeyProvider for Key {
        fn database_key(&self) -> Result<StoreKey> {
            Ok(StoreKey::new(vec![7; 32]))
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let mut host = StoreHost::new(dir.path());
    host.key = Some(std::sync::Arc::new(Key));
    assert_eq!(SqliteStore::open(&host).err().unwrap().code, ErrorCode::Unsupported);
}

#[tokio::test]
async fn retention_drops_old_then_oldest_until_it_fits() {
    let dir = tempfile::tempdir().unwrap();
    let mut host = StoreHost::new(dir.path());
    host.retention =
        Retention { max_age: std::time::Duration::from_secs(3600), max_bytes: u64::MAX };
    let store = SqliteStore::open(&host).unwrap();
    let big = "x".repeat(4000);
    let rows: Vec<_> = (0..300).map(|i| message(&format!("m{i:03}"), i * 60, &big)).collect();
    let mut txn = store.transaction(&account()).await.unwrap();
    txn.upsert_messages(&rows).await.unwrap();
    txn.commit().await.unwrap();
    // "Now" is 2 hours after the first message: the first hour goes.
    let now = rows[0].sent_at.unwrap() + chrono::Duration::hours(2);
    assert_eq!(store.enforce_retention(now).unwrap(), 60);
    drop(store);

    let store = SqliteStore::open(&host).unwrap();
    let full = store.size_bytes().unwrap();
    drop(store);
    // Room for roughly half of what is left.
    host.retention.max_bytes = full / 2;
    let store = SqliteStore::open(&host).unwrap();
    let removed = store.enforce_retention(now).unwrap();
    assert!(removed > 0 && removed < 240, "some, not all, of the oldest go: {removed}");
    assert!(store.size_bytes().unwrap() <= full / 2);
    let left =
        store.messages(&account(), &"c".into(), MessageRange::Latest { limit: 1 }).await.unwrap();
    assert_eq!(left[0].id.as_str(), "m299", "the newest message stays");
}

#[tokio::test]
async fn a_failing_write_rolls_back_the_whole_batch() {
    let store = SqliteStore::open_in_memory().unwrap();
    let mut far = message("m2", 0, "far");
    // Past the range the store can order: rejected at commit.
    far.sent_at = Some(Utc.with_ymd_and_hms(2400, 1, 1, 0, 0, 0).unwrap());
    let mut txn = store.transaction(&account()).await.unwrap();
    txn.upsert_messages(&[message("m1", 0, "near")]).await.unwrap();
    txn.upsert_messages(&[far]).await.unwrap();
    assert_eq!(txn.commit().await.unwrap_err().code, ErrorCode::Invalid);
    assert!(store.message(&account(), &"c".into(), &"m1".into()).await.unwrap().is_none());
}

#[cfg(feature = "sqlcipher")]
#[tokio::test]
async fn encrypted_store_needs_the_right_key() {
    struct Key(u8);
    impl KeyProvider for Key {
        fn database_key(&self) -> Result<StoreKey> {
            Ok(StoreKey::new(vec![self.0; 32]))
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let mut host = StoreHost::new(dir.path());
    host.key = Some(std::sync::Arc::new(Key(7)));
    {
        let store = SqliteStore::open(&host).unwrap();
        assert!(store.capabilities().encrypted);
        let mut txn = store.transaction(&account()).await.unwrap();
        txn.upsert_messages(&[message("m1", 0, "plaintext marker")]).await.unwrap();
        txn.commit().await.unwrap();
    }
    let bytes = std::fs::read(dir.path().join(messaging_store::sqlite::FILE_NAME)).unwrap();
    assert!(!bytes.windows(9).any(|w| w == b"plaintext"), "no plaintext on disk");
    let store = SqliteStore::open(&host).unwrap();
    assert!(store.message(&account(), &"c".into(), &"m1".into()).await.unwrap().is_some());
    drop(store);
    host.key = Some(std::sync::Arc::new(Key(8)));
    assert_eq!(SqliteStore::open(&host).err().unwrap().code, ErrorCode::Authentication);
}
