//! SQLite backend: one file per store, bundled SQLite (same version on every
//! platform), WAL, trigram FTS5 for search, optional SQLCipher encryption.
//!
//! Calls run on the caller's thread and hold one connection lock; each is
//! short. A host that must never block an async executor wraps calls in its
//! runtime's blocking pool.

use crate::codec::{decode, encode, ConversationRow, MessageRow, OutboxRow, SyncRow};
use crate::*;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use messaging_core::{Conversation, ConversationId, Cursor, Message, MessageId, Page};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

/// File name inside [`StoreHost::directory`].
pub const FILE_NAME: &str = "messages.sqlite3";

const SCHEMA: &[&str] = &[
    // 1: initial schema.
    "CREATE TABLE accounts (
        id INTEGER PRIMARY KEY,
        provider TEXT NOT NULL,
        user TEXT NOT NULL,
        UNIQUE (provider, user)
    );
    CREATE TABLE conversations (
        account INTEGER NOT NULL,
        id TEXT NOT NULL,
        activity INTEGER,
        data BLOB NOT NULL,
        PRIMARY KEY (account, id)
    );
    CREATE INDEX conversations_by_activity ON conversations (account, activity DESC, id);
    CREATE TABLE messages (
        rowid INTEGER PRIMARY KEY,
        account INTEGER NOT NULL,
        conversation TEXT NOT NULL,
        id TEXT NOT NULL,
        at INTEGER NOT NULL,
        data BLOB NOT NULL,
        UNIQUE (account, conversation, id)
    );
    CREATE INDEX messages_by_position ON messages (account, conversation, at, id);
    CREATE INDEX messages_by_time ON messages (account, at);
    CREATE TABLE tombstones (
        account INTEGER NOT NULL,
        conversation TEXT NOT NULL,
        id TEXT NOT NULL,
        PRIMARY KEY (account, conversation, id)
    );
    CREATE TABLE sync_state (
        account INTEGER NOT NULL,
        conversation TEXT NOT NULL,
        data BLOB NOT NULL,
        PRIMARY KEY (account, conversation)
    );
    CREATE TABLE outbox (
        account INTEGER NOT NULL,
        local_id TEXT NOT NULL,
        created_at INTEGER NOT NULL,
        data BLOB NOT NULL,
        PRIMARY KEY (account, local_id)
    );
    CREATE VIRTUAL TABLE messages_fts USING fts5(body, author, files, tokenize = 'trigram');",
];

fn storage<E>(_: E) -> MessagingError {
    MessagingError::new(ErrorCode::Storage)
}

fn invalid() -> MessagingError {
    MessagingError::new(ErrorCode::Invalid)
}

fn nanos(at: DateTime<Utc>) -> Result<i64> {
    at.timestamp_nanos_opt().ok_or_else(invalid)
}

/// A store in one SQLite file. Clones share the connection.
#[derive(Clone)]
pub struct SqliteStore {
    inner: Arc<Inner>,
}

struct Inner {
    connection: Mutex<Connection>,
    encrypted: bool,
    retention: Retention,
    path: Option<PathBuf>,
}

struct ConversationCursor {
    store: usize,
    account: AccountKey,
    activity: Option<i64>,
    id: String,
}

impl SqliteStore {
    /// Open (or create) the store in the host's directory, migrating it to
    /// the current schema. A store from a newer SDK version is refused
    /// rather than changed.
    pub fn open(host: &StoreHost) -> Result<Self> {
        std::fs::create_dir_all(&host.directory).map_err(storage)?;
        let path = host.directory.join(FILE_NAME);
        let connection = Connection::open(&path).map_err(storage)?;
        restrict_permissions(&path);
        let encrypted = apply_key(&connection, host)?;
        Self::init(connection, encrypted, host.retention, Some(path))
    }

    /// A store that lives only in memory, for tests.
    pub fn open_in_memory() -> Result<Self> {
        let connection = Connection::open_in_memory().map_err(storage)?;
        Self::init(connection, false, Retention::default(), None)
    }

    fn init(
        mut connection: Connection,
        encrypted: bool,
        retention: Retention,
        path: Option<PathBuf>,
    ) -> Result<Self> {
        // Before any table exists: lets enforce_retention give space back.
        connection.pragma_update(None, "auto_vacuum", "INCREMENTAL").map_err(storage)?;
        connection.pragma_update(None, "journal_mode", "WAL").map_err(storage)?;
        connection.pragma_update(None, "synchronous", "NORMAL").map_err(storage)?;
        connection.pragma_update(None, "secure_delete", "ON").map_err(storage)?;
        migrate(&mut connection)?;
        recover_outbox(&mut connection)?;
        Ok(Self {
            inner: Arc::new(Inner {
                connection: Mutex::new(connection),
                encrypted,
                retention,
                path,
            }),
        })
    }

    /// The file, when the store has one.
    pub fn path(&self) -> Option<&std::path::Path> {
        self.inner.path.as_deref()
    }

    fn lock(&self) -> Result<MutexGuard<'_, Connection>> {
        self.inner.connection.lock().map_err(storage)
    }

    fn id(&self) -> usize {
        Arc::as_ptr(&self.inner) as usize
    }

    /// Bytes the stored data uses (free pages excluded).
    pub fn size_bytes(&self) -> Result<u64> {
        let db = self.lock()?;
        used_bytes(&db)
    }

    /// Apply the host's retention: drop messages older than `max_age`, then
    /// the oldest messages until the store fits in `max_bytes`, and give the
    /// freed space back to the OS. Returns how many messages were removed.
    pub fn enforce_retention(&self, now: DateTime<Utc>) -> Result<u64> {
        let retention = self.inner.retention;
        let max_age = chrono::Duration::from_std(retention.max_age).map_err(|_| invalid())?;
        let mut db = self.lock()?;
        let mut removed = prune_all(&mut db, nanos(now - max_age)?)?;
        // Each round drops the oldest tenth of the messages store-wide.
        for _ in 0..100 {
            compact(&db)?;
            if used_bytes(&db)? <= retention.max_bytes {
                break;
            }
            let count: i64 =
                db.query_row("SELECT count(*) FROM messages", [], |r| r.get(0)).map_err(storage)?;
            if count == 0 {
                break;
            }
            let cutoff: i64 = db
                .query_row(
                    "SELECT at FROM messages ORDER BY at LIMIT 1 OFFSET ?",
                    [(count / 10).max(1) - 1],
                    |r| r.get(0),
                )
                .map_err(storage)?;
            removed += prune_all(&mut db, cutoff + 1)?;
        }
        compact(&db)?;
        Ok(removed)
    }
}

#[cfg(unix)]
fn restrict_permissions(path: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    // Best effort: the host's directory protection is the real boundary.
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
fn restrict_permissions(_: &std::path::Path) {}

#[cfg(feature = "sqlcipher")]
fn apply_key(connection: &Connection, host: &StoreHost) -> Result<bool> {
    let Some(provider) = &host.key else { return Ok(false) };
    let key = provider.database_key()?;
    if key.bytes().len() != 32 {
        return Err(invalid());
    }
    let hex: String = key.bytes().iter().map(|b| format!("{b:02x}")).collect();
    let hex = StoreKey::new(hex.into_bytes());
    let literal = format!("\"x'{}'\"", std::str::from_utf8(hex.bytes()).map_err(storage)?);
    connection.pragma_update(None, "key", &literal).map_err(storage)?;
    // A wrong key shows up on the first read.
    connection
        .query_row("SELECT count(*) FROM sqlite_master", [], |r| r.get::<_, i64>(0))
        .map_err(|_| MessagingError::new(ErrorCode::Authentication))?;
    Ok(true)
}

#[cfg(not(feature = "sqlcipher"))]
fn apply_key(_: &Connection, host: &StoreHost) -> Result<bool> {
    // Never fall back to an unencrypted file when the host asked for a key.
    if host.key.is_some() {
        return Err(MessagingError::new(ErrorCode::Unsupported));
    }
    Ok(false)
}

fn migrate(db: &mut Connection) -> Result<()> {
    let version: i64 =
        db.pragma_query_value(None, "user_version", |r| r.get(0)).map_err(storage)?;
    let known = SCHEMA.len() as i64;
    if version > known {
        return Err(MessagingError::new(ErrorCode::Unsupported));
    }
    for (index, sql) in SCHEMA.iter().enumerate().skip(version as usize) {
        let tx = db.transaction().map_err(storage)?;
        tx.execute_batch(sql).map_err(storage)?;
        tx.pragma_update(None, "user_version", index as i64 + 1).map_err(storage)?;
        tx.commit().map_err(storage)?;
    }
    Ok(())
}

/// A send that was in flight when the process stopped may have reached the
/// network: it becomes `Unknown`, never retried blindly.
fn recover_outbox(db: &mut Connection) -> Result<()> {
    let tx = db.transaction().map_err(storage)?;
    let rows: Vec<(i64, String, Vec<u8>)> = {
        let mut stmt = tx.prepare("SELECT account, local_id, data FROM outbox").map_err(storage)?;
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .map_err(storage)?
            .collect::<rusqlite::Result<_>>()
            .map_err(storage)?;
        rows
    };
    for (account, local_id, data) in rows {
        let mut item: OutboxItem = decode::<OutboxRow>(&data)?.into();
        if item.state == OutboxState::Sending {
            item.state = OutboxState::Unknown;
            tx.execute(
                "UPDATE outbox SET data = ? WHERE account = ? AND local_id = ?",
                params![encode(&OutboxRow::from(&item))?, account, local_id],
            )
            .map_err(storage)?;
        }
    }
    tx.commit().map_err(storage)
}

/// Merge the search index's segments (deletes only mark rows until then)
/// and return free pages to the OS.
fn compact(db: &Connection) -> Result<()> {
    db.execute_batch(
        "INSERT INTO messages_fts (messages_fts) VALUES ('optimize');
         PRAGMA incremental_vacuum;",
    )
    .map_err(storage)
}

fn used_bytes(db: &Connection) -> Result<u64> {
    let get = |name: &str| -> Result<i64> {
        db.pragma_query_value(None, name, |r| r.get(0)).map_err(storage)
    };
    let pages = get("page_count")? - get("freelist_count")?;
    Ok((pages.max(0) as u64) * get("page_size")? as u64)
}

fn account_id(db: &Connection, account: &AccountKey) -> Result<Option<i64>> {
    db.query_row(
        "SELECT id FROM accounts WHERE provider = ? AND user = ?",
        params![account.provider, account.user.as_str()],
        |r| r.get(0),
    )
    .optional()
    .map_err(storage)
}

fn ensure_account(tx: &Transaction<'_>, account: &AccountKey) -> Result<i64> {
    tx.execute(
        "INSERT OR IGNORE INTO accounts (provider, user) VALUES (?, ?)",
        params![account.provider, account.user.as_str()],
    )
    .map_err(storage)?;
    account_id(tx, account)?.ok_or_else(|| MessagingError::new(ErrorCode::Storage))
}

fn read_message(
    db: &Connection,
    account: i64,
    conversation: &str,
    id: &str,
) -> Result<Option<(i64, Message)>> {
    let row: Option<(i64, Vec<u8>)> = db
        .query_row(
            "SELECT rowid, data FROM messages WHERE account = ? AND conversation = ? AND id = ?",
            params![account, conversation, id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(storage)?;
    match row {
        Some((rowid, data)) => Ok(Some((rowid, decode::<MessageRow>(&data)?.into()))),
        None => Ok(None),
    }
}

/// Lowercased search columns: matching is case-insensitive the same way as
/// [`crate::text::snippet`].
fn index_message(tx: &Transaction<'_>, rowid: i64, message: &Message) -> Result<()> {
    tx.execute("DELETE FROM messages_fts WHERE rowid = ?", [rowid]).map_err(storage)?;
    if message.deleted {
        return Ok(());
    }
    let files: Vec<&str> = message.attachments.iter().filter_map(|a| a.name.as_deref()).collect();
    tx.execute(
        "INSERT INTO messages_fts (rowid, body, author, files) VALUES (?, ?, ?, ?)",
        params![
            rowid,
            message.body.text.to_lowercase(),
            message.author_name.as_deref().unwrap_or_default().to_lowercase(),
            files.join("\n").to_lowercase()
        ],
    )
    .map_err(storage)?;
    Ok(())
}

fn write_message(
    tx: &Transaction<'_>,
    account: i64,
    rowid: Option<i64>,
    message: &Message,
) -> Result<()> {
    let at = nanos(message.sent_at.ok_or_else(invalid)?)?;
    let data = encode(&MessageRow::from(message))?;
    let rowid = match rowid {
        Some(rowid) => {
            tx.execute(
                "UPDATE messages SET at = ?, data = ? WHERE rowid = ?",
                params![at, data, rowid],
            )
            .map_err(storage)?;
            rowid
        }
        None => {
            tx.execute(
                "INSERT INTO messages (account, conversation, id, at, data) VALUES (?, ?, ?, ?, ?)",
                params![account, message.conversation.as_str(), message.id.as_str(), at, data],
            )
            .map_err(storage)?;
            tx.last_insert_rowid()
        }
    };
    index_message(tx, rowid, message)
}

fn apply(tx: &Transaction<'_>, account: i64, op: WriteOp) -> Result<()> {
    match op {
        WriteOp::Conversations(rows) => {
            for row in rows {
                let stored: Option<Vec<u8>> = tx
                    .query_row(
                        "SELECT data FROM conversations WHERE account = ? AND id = ?",
                        params![account, row.id.as_str()],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(storage)?;
                let stored: Option<Conversation> = match stored {
                    Some(data) => Some(decode::<ConversationRow>(&data)?.into()),
                    None => None,
                };
                let merged = merge::conversation(stored.as_ref(), &row);
                let activity = merged.last_activity.map(nanos).transpose()?;
                tx.execute(
                    "INSERT INTO conversations (account, id, activity, data) VALUES (?, ?, ?, ?)
                     ON CONFLICT (account, id) DO UPDATE SET activity = excluded.activity, data = excluded.data",
                    params![account, merged.id.as_str(), activity, encode(&ConversationRow::from(&merged))?],
                )
                .map_err(storage)?;
            }
        }
        WriteOp::RemoveConversation(id) => {
            let id = id.as_str();
            tx.execute(
                "DELETE FROM messages_fts WHERE rowid IN
                 (SELECT rowid FROM messages WHERE account = ? AND conversation = ?)",
                params![account, id],
            )
            .map_err(storage)?;
            for sql in [
                "DELETE FROM messages WHERE account = ? AND conversation = ?",
                "DELETE FROM tombstones WHERE account = ? AND conversation = ?",
                "DELETE FROM sync_state WHERE account = ? AND conversation = ?",
                "DELETE FROM conversations WHERE account = ? AND id = ?",
            ] {
                tx.execute(sql, params![account, id]).map_err(storage)?;
            }
        }
        WriteOp::Messages(rows) => {
            for row in rows {
                let (conversation, id) = (row.conversation.as_str(), row.id.as_str());
                let stored = read_message(tx, account, conversation, id)?;
                let tombstoned = tx
                    .query_row(
                        "SELECT 1 FROM tombstones WHERE account = ? AND conversation = ? AND id = ?",
                        params![account, conversation, id],
                        |_| Ok(()),
                    )
                    .optional()
                    .map_err(storage)?
                    .is_some();
                let merged = merge::message(stored.as_ref().map(|(_, m)| m), tombstoned, &row);
                write_message(tx, account, stored.map(|(rowid, _)| rowid), &merged)?;
            }
        }
        WriteOp::Tombstone(conversation, ids) => {
            for id in ids {
                tx.execute(
                    "INSERT OR IGNORE INTO tombstones (account, conversation, id) VALUES (?, ?, ?)",
                    params![account, conversation.as_str(), id.as_str()],
                )
                .map_err(storage)?;
                if let Some((rowid, message)) =
                    read_message(tx, account, conversation.as_str(), id.as_str())?
                {
                    write_message(tx, account, Some(rowid), &merge::deleted(&message))?;
                }
            }
        }
        WriteOp::Sync(state) => {
            tx.execute(
                "INSERT INTO sync_state (account, conversation, data) VALUES (?, ?, ?)
                 ON CONFLICT (account, conversation) DO UPDATE SET data = excluded.data",
                params![account, state.conversation.as_str(), encode(&SyncRow::from(&state))?],
            )
            .map_err(storage)?;
        }
        WriteOp::PutOutbox(item) => {
            tx.execute(
                "INSERT INTO outbox (account, local_id, created_at, data) VALUES (?, ?, ?, ?)
                 ON CONFLICT (account, local_id) DO UPDATE SET created_at = excluded.created_at, data = excluded.data",
                params![account, item.local_id, nanos(item.created_at)?, encode(&OutboxRow::from(&item))?],
            )
            .map_err(storage)?;
        }
        WriteOp::RemoveOutbox(local_id) => {
            tx.execute(
                "DELETE FROM outbox WHERE account = ? AND local_id = ?",
                params![account, local_id],
            )
            .map_err(storage)?;
        }
    }
    Ok(())
}

/// Remove messages before `cutoff` (nanoseconds) for every account.
fn prune_all(db: &mut Connection, cutoff: i64) -> Result<u64> {
    let accounts: Vec<i64> = {
        let mut stmt = db.prepare("SELECT id FROM accounts").map_err(storage)?;
        let rows = stmt
            .query_map([], |r| r.get(0))
            .map_err(storage)?
            .collect::<rusqlite::Result<_>>()
            .map_err(storage)?;
        rows
    };
    let tx = db.transaction().map_err(storage)?;
    let mut removed = 0;
    for account in accounts {
        removed += prune_account(&tx, account, cutoff)?;
    }
    tx.commit().map_err(storage)?;
    Ok(removed)
}

fn prune_account(tx: &Transaction<'_>, account: i64, cutoff: i64) -> Result<u64> {
    let conversations: Vec<String> = {
        let mut stmt = tx
            .prepare("SELECT DISTINCT conversation FROM messages WHERE account = ? AND at < ?")
            .map_err(storage)?;
        let rows = stmt
            .query_map(params![account, cutoff], |r| r.get(0))
            .map_err(storage)?
            .collect::<rusqlite::Result<_>>()
            .map_err(storage)?;
        rows
    };
    if conversations.is_empty() {
        return Ok(0);
    }
    tx.execute(
        "DELETE FROM messages_fts WHERE rowid IN (SELECT rowid FROM messages WHERE account = ? AND at < ?)",
        params![account, cutoff],
    )
    .map_err(storage)?;
    let removed = tx
        .execute("DELETE FROM messages WHERE account = ? AND at < ?", params![account, cutoff])
        .map_err(storage)? as u64;
    let before = DateTime::from_timestamp_nanos(cutoff);
    for conversation in conversations {
        let stored: Option<Vec<u8>> = tx
            .query_row(
                "SELECT data FROM sync_state WHERE account = ? AND conversation = ?",
                params![account, conversation],
                |r| r.get(0),
            )
            .optional()
            .map_err(storage)?;
        let Some(stored) = stored else { continue };
        let mut state: SyncState = decode::<SyncRow>(&stored)?.into();
        let oldest: Option<Vec<u8>> = tx
            .query_row(
                "SELECT data FROM messages WHERE account = ? AND conversation = ? ORDER BY at, id LIMIT 1",
                params![account, conversation],
                |r| r.get(0),
            )
            .optional()
            .map_err(storage)?;
        let oldest = match oldest {
            Some(data) => Position::of(&Message::from(decode::<MessageRow>(&data)?)),
            None => None,
        };
        merge::trim_ranges(&mut state, oldest.as_ref(), before);
        tx.execute(
            "UPDATE sync_state SET data = ? WHERE account = ? AND conversation = ?",
            params![encode(&SyncRow::from(&state))?, account, conversation],
        )
        .map_err(storage)?;
    }
    Ok(removed)
}

impl BatchSink for SqliteStore {
    fn apply(&self, account: &AccountKey, ops: Vec<WriteOp>) -> Result<()> {
        let mut db = self.lock()?;
        let tx = db.transaction().map_err(storage)?;
        let id = ensure_account(&tx, account)?;
        for op in ops {
            apply(&tx, id, op)?;
        }
        // Dropping `tx` on an error above rolls everything back.
        tx.commit().map_err(storage)
    }
}

fn decode_messages(rows: Vec<Vec<u8>>) -> Result<Vec<Message>> {
    rows.into_iter().map(|data| Ok(decode::<MessageRow>(&data)?.into())).collect()
}

fn escape_like(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('%');
    for c in text.chars() {
        if matches!(c, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('%');
    out
}

#[async_trait]
impl MessageStore for SqliteStore {
    fn capabilities(&self) -> StoreCapabilities {
        StoreCapabilities {
            search: true,
            persistent: self.inner.path.is_some(),
            encrypted: self.inner.encrypted,
        }
    }

    async fn transaction(&self, account: &AccountKey) -> Result<Box<dyn StoreTxn>> {
        Ok(Box::new(BatchTxn::new(self.clone(), account.clone())))
    }

    async fn conversation(
        &self,
        account: &AccountKey,
        id: &ConversationId,
    ) -> Result<Option<Conversation>> {
        let db = self.lock()?;
        let Some(account) = account_id(&db, account)? else { return Ok(None) };
        let data: Option<Vec<u8>> = db
            .query_row(
                "SELECT data FROM conversations WHERE account = ? AND id = ?",
                params![account, id.as_str()],
                |r| r.get(0),
            )
            .optional()
            .map_err(storage)?;
        data.map(|d| Ok(decode::<ConversationRow>(&d)?.into())).transpose()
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
                if c.store != self.id() || &c.account != account {
                    return Err(invalid());
                }
                Some((c.activity, c.id.clone()))
            }
            None => None,
        };
        let db = self.lock()?;
        let Some(id) = account_id(&db, account)? else { return Ok(Page::last(vec![])) };
        // Newest activity first, unknown activity last, then id.
        let (filter, activity, last_id) = match &after {
            None => ("1", None, String::new()),
            Some((Some(a), last)) => (
                "(activity < ?2 OR (activity = ?2 AND id > ?3) OR activity IS NULL)",
                Some(*a),
                last.clone(),
            ),
            Some((None, last)) => ("(activity IS NULL AND id > ?3)", None, last.clone()),
        };
        let sql = format!(
            "SELECT activity, id, data FROM conversations WHERE account = ?1 AND {filter}
             ORDER BY activity IS NULL, activity DESC, id LIMIT ?4"
        );
        let mut stmt = db.prepare(&sql).map_err(storage)?;
        let rows: Vec<(Option<i64>, String, Vec<u8>)> = stmt
            .query_map(params![id, activity, last_id, limit as i64 + 1], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .map_err(storage)?
            .collect::<rusqlite::Result<_>>()
            .map_err(storage)?;
        let more = rows.len() > limit;
        let mut items = vec![];
        let mut last = None;
        for (activity, id, data) in rows.into_iter().take(limit) {
            items.push(Conversation::from(decode::<ConversationRow>(&data)?));
            last = Some((activity, id));
        }
        let next = match last {
            Some((activity, id)) if more => Some(Cursor::wrap(ConversationCursor {
                store: self.id(),
                account: account.clone(),
                activity,
                id,
            })),
            _ => None,
        };
        Ok(Page { items, next })
    }

    async fn message(
        &self,
        account: &AccountKey,
        conversation: &ConversationId,
        id: &MessageId,
    ) -> Result<Option<Message>> {
        let db = self.lock()?;
        let Some(account) = account_id(&db, account)? else { return Ok(None) };
        Ok(read_message(&db, account, conversation.as_str(), id.as_str())?.map(|(_, m)| m))
    }

    async fn messages(
        &self,
        account: &AccountKey,
        conversation: &ConversationId,
        range: MessageRange,
    ) -> Result<Vec<Message>> {
        let db = self.lock()?;
        let Some(account) = account_id(&db, account)? else { return Ok(vec![]) };
        let base = "SELECT data FROM messages WHERE account = ?1 AND conversation = ?2";
        let (sql, at, id, limit, reverse) = match range {
            MessageRange::Latest { limit } => (
                format!("{base} ORDER BY at DESC, id DESC LIMIT ?5"),
                0,
                String::new(),
                limit,
                false,
            ),
            MessageRange::Before { position, limit } => (
                format!("{base} AND (at, id) < (?3, ?4) ORDER BY at DESC, id DESC LIMIT ?5"),
                nanos(position.at)?,
                position.id.as_str().to_owned(),
                limit,
                false,
            ),
            MessageRange::After { position, limit } => (
                format!("{base} AND (at, id) > (?3, ?4) ORDER BY at, id LIMIT ?5"),
                nanos(position.at)?,
                position.id.as_str().to_owned(),
                limit,
                true,
            ),
        };
        let mut stmt = db.prepare(&sql).map_err(storage)?;
        let rows: Vec<Vec<u8>> = stmt
            .query_map(params![account, conversation.as_str(), at, id, limit as i64], |r| r.get(0))
            .map_err(storage)?
            .collect::<rusqlite::Result<_>>()
            .map_err(storage)?;
        let mut out = decode_messages(rows)?;
        if reverse {
            out.reverse();
        }
        Ok(out)
    }

    async fn sync_state(
        &self,
        account: &AccountKey,
        conversation: &ConversationId,
    ) -> Result<Option<SyncState>> {
        let db = self.lock()?;
        let Some(account) = account_id(&db, account)? else { return Ok(None) };
        let data: Option<Vec<u8>> = db
            .query_row(
                "SELECT data FROM sync_state WHERE account = ? AND conversation = ?",
                params![account, conversation.as_str()],
                |r| r.get(0),
            )
            .optional()
            .map_err(storage)?;
        data.map(|d| Ok(decode::<SyncRow>(&d)?.into())).transpose()
    }

    async fn outbox(&self, account: &AccountKey) -> Result<Vec<OutboxItem>> {
        let db = self.lock()?;
        let Some(account) = account_id(&db, account)? else { return Ok(vec![]) };
        let mut stmt = db
            .prepare("SELECT data FROM outbox WHERE account = ? ORDER BY created_at, local_id")
            .map_err(storage)?;
        let rows: Vec<Vec<u8>> = stmt
            .query_map([account], |r| r.get(0))
            .map_err(storage)?
            .collect::<rusqlite::Result<_>>()
            .map_err(storage)?;
        rows.into_iter().map(|d| Ok(decode::<OutboxRow>(&d)?.into())).collect()
    }

    async fn search(&self, account: &AccountKey, query: &SearchQuery) -> Result<Vec<SearchHit>> {
        let needle: Vec<char> = query.text.trim().chars().collect();
        if needle.is_empty() {
            return Err(invalid());
        }
        let db = self.lock()?;
        let Some(account) = account_id(&db, account)? else { return Ok(vec![]) };
        let pattern = escape_like(&query.text.trim().to_lowercase());
        let mut stmt = db
            .prepare(
                "SELECT m.data FROM messages_fts f JOIN messages m ON m.rowid = f.rowid
                 WHERE m.account = ?1 AND (?2 IS NULL OR m.conversation = ?2)
                   AND (f.body LIKE ?3 ESCAPE '\\' OR f.author LIKE ?3 ESCAPE '\\' OR f.files LIKE ?3 ESCAPE '\\')
                 ORDER BY m.at DESC, m.id DESC LIMIT ?4",
            )
            .map_err(storage)?;
        let rows: Vec<Vec<u8>> = stmt
            .query_map(
                params![
                    account,
                    query.conversation.as_ref().map(|c| c.as_str()),
                    pattern,
                    query.limit as i64
                ],
                |r| r.get(0),
            )
            .map_err(storage)?
            .collect::<rusqlite::Result<_>>()
            .map_err(storage)?;
        let mut hits = vec![];
        for message in decode_messages(rows)? {
            let fields = std::iter::once(message.body.text.as_str())
                .chain(message.author_name.as_deref())
                .chain(message.attachments.iter().filter_map(|a| a.name.as_deref()));
            for field in fields {
                if let Some((snippet, span)) = text::snippet(field, &needle) {
                    let Some(position) = Position::of(&message) else { break };
                    hits.push(SearchHit {
                        conversation: message.conversation.clone(),
                        position,
                        snippet,
                        highlights: vec![span],
                    });
                    break;
                }
            }
        }
        Ok(hits)
    }

    async fn prune(&self, account: &AccountKey, before: DateTime<Utc>) -> Result<u64> {
        let mut db = self.lock()?;
        let Some(account) = account_id(&db, account)? else { return Ok(0) };
        let tx = db.transaction().map_err(storage)?;
        let removed = prune_account(&tx, account, nanos(before)?)?;
        tx.commit().map_err(storage)?;
        Ok(removed)
    }

    async fn wipe(&self, account: &AccountKey) -> Result<()> {
        let mut db = self.lock()?;
        let Some(account) = account_id(&db, account)? else { return Ok(()) };
        let tx = db.transaction().map_err(storage)?;
        tx.execute(
            "DELETE FROM messages_fts WHERE rowid IN (SELECT rowid FROM messages WHERE account = ?)",
            [account],
        )
        .map_err(storage)?;
        for sql in [
            "DELETE FROM messages WHERE account = ?",
            "DELETE FROM tombstones WHERE account = ?",
            "DELETE FROM sync_state WHERE account = ?",
            "DELETE FROM outbox WHERE account = ?",
            "DELETE FROM conversations WHERE account = ?",
            "DELETE FROM accounts WHERE id = ?",
        ] {
            tx.execute(sql, [account]).map_err(storage)?;
        }
        tx.commit().map_err(storage)
    }
}
