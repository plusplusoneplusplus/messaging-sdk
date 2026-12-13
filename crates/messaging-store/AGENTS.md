# messaging-store

Local message store for `messaging-core` clients. Design: phase 4 of the messaging-sdk plan (local message store).

- `MessageStore` is the storage trait; every write goes through `StoreTxn` and is invisible until `commit`. A dropped transaction changes nothing.
- Merge rules live once in `merge` (deleted stays deleted, older edits never win, unknown fields keep stored values, download handles are never stored). Backends call them; they do not re-implement them.
- Every backend runs `conformance::run` in its tests. A new rule gets a conformance check first.
- The host owns location, key and retention (`StoreHost`, `KeyProvider`, `Retention`, default 90 days or 1 GiB). The crate never picks a directory or stores a key.
- Message text and keys have no `Debug` and are never logged. No tokens are stored.
- Backends: `MemoryStore` (tests, no disk) and `SqliteStore` (default `sqlite` feature, every platform). Node: `node/src/store.rs` (`NativeMessageStore`, reads) and `node/src/teams/sync.rs` (engine on the Teams session; network calls run under the JS request id so credentials resolve; `flushOutbox` is never cancelled mid-send; watch events are applied in order).

## SqliteStore

- One file, `messages.sqlite3`, in `StoreHost::directory` (created if missing; the file is owner-only on Unix). Bundled SQLite through `rusqlite` 0.41, which must share `libsqlite3-sys` 0.39 with the whatsapp crate.
- Schema versions are `PRAGMA user_version`, applied in order from `SCHEMA`; never edit a shipped step, append one. A file from a newer SDK is refused (`Unsupported`), never changed.
- Rows are JSON through private mirrors in `codec` (missing fields default), so model additions need no migration. Times are stored exactly (nanoseconds) and ordered by `(at, id)`.
- Search: trigram FTS5 over lowercased text, author and file names; `LIKE` with escaped wildcards picks candidates, `text::snippet` confirms and highlights, so results match `MemoryStore`.
- A send left `Sending` when the process stopped reads back as `Unknown` after reopening; it is never retried on its own.
- `enforce_retention(now)` drops messages older than `max_age`, then the oldest tenth per round until the store fits `max_bytes`, then compacts the index and returns free pages.
- Encryption: OS file protection for now. A host key is refused (`Unsupported`), never ignored: SQLCipher waits until the workspace's shared libsqlite3-sys (pinned to 0.39 by the whatsapp crate) can move past the SQLCipher release with a known advisory.
- Calls hold one connection lock on the caller's thread and are short; hosts that must not block an async executor wrap them in a blocking pool.

## SyncEngine

- The only writer to a store. Hosts start the event stream first, call `sync_once`, feed every event to `apply_event`, call `sync_once` again on a timer, after `Reconcile` and on wake, and `backfill` when the user scrolls past what is held.
- `SyncState.ranges` are runs held without gaps. A newest-first walk joins the top range only when it reaches a held message; otherwise it leaves a recorded gap. `merge_ranges` merges overlapping runs only. Reaching the start of history marks it complete.
- Live `MessageAdded` extends the top range only for conversations synced since the last reconcile; `ConversationChanged` and `Reconcile` stop that and mark conversations stale, so a missed message is never bridged over.
- Network cursors are not stored: backfill continues a walk within one engine, and after a restart pages from the newest again (held messages merge).
- Messages without a sent time get the time they were seen. Authentication and permission errors stop `sync_once`; other per-conversation errors leave it stale for the next run.

## Send queue

- `queue_send` stores the item before any network call; `flush_outbox` sends oldest first. Success marks it `Sent { message }` and it stays until that message is stored, so the app can keep showing it.
- Delivery unknown becomes `Unknown`, a rejection `Failed`; both wait for the user (`retry_send`, `discard_send`) and hold back later sends in that conversation. Network, timeout, rate limit and retryable errors stay `Pending` for the next flush. Nothing is ever resent on its own after an unknown delivery. Attachments are not queued (`Unsupported`).
