# messaging-store

Local message store for `messaging-core` clients.

- `MessageStore` is the storage trait. Every write goes through `StoreTxn` and is invisible until `commit`; a dropped transaction changes nothing.
- Merge rules live once, in `merge`: deleted stays deleted, older edits never win, unknown fields keep stored values. Backends call them and do not re-implement them.
- Every backend (`MemoryStore`, `SqliteStore`) runs `conformance::run` in its tests. A new rule gets a conformance check first.
- The host owns location, key and retention (`StoreHost`, `KeyProvider`, `Retention`; default 90 days or 1 GiB).
- Message text and keys have no `Debug` and are never logged. No tokens or download handles are stored.
- Node bindings: `node/src/store.rs` (reads) and `node/src/teams/sync.rs` (sync on the Teams session).

## SqliteStore

- One file in `StoreHost::directory`. `rusqlite` must share its `libsqlite3-sys` version with the whatsapp crate.
- Schema steps live in `SCHEMA`, applied in order. Never edit a shipped step, append one. A file from a newer SDK is refused, never changed.
- Rows are JSON with defaults for missing fields, so adding a model field needs no migration.
- Search results must match `MemoryStore`.
- Encryption is OS file protection for now; a host key is refused (`Unsupported`), never ignored.
- Calls are short and hold one lock on the caller's thread; async hosts wrap them in a blocking pool.

## SyncEngine

- The only writer to a store. Hosts start the event stream first, call `sync_once`, feed every event to `apply_event`, call `sync_once` again on a timer, on wake and after `Reconcile`, and `backfill` when the user scrolls back.
- Range, live/stale and send-queue decisions live in `messaging-rules` and are proved there; `ranges.rs` only turns positions into ranks. Change the rule and its proof, not the caller.
- `SyncState.ranges` are runs held without gaps. A gap is recorded, never bridged over, so missed messages are always found again.
- Authentication and permission errors stop `sync_once`; other errors leave that conversation stale for the next run.

## Send queue

- `queue_send` stores the item before any network call; `flush_outbox` sends oldest first.
- One flush runs at a time (`SyncEngine::sending`); the proof that nothing is sent twice relies on it.
- Nothing is resent on its own after an unknown delivery: `Unknown` and `Failed` wait for the user (`retry_send`, `discard_send`) and hold back later sends in that conversation. Temporary errors stay `Pending` for the next flush.
- Attachments are not queued (`Unsupported`).
