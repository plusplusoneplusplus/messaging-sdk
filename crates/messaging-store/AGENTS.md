# messaging-store

Local message store for `messaging-core` clients. Design: phase 4 of the messaging-sdk plan (local message store).

- `MessageStore` is the storage trait; every write goes through `StoreTxn` and is invisible until `commit`. A dropped transaction changes nothing.
- Merge rules live once in `merge` (deleted stays deleted, older edits never win, unknown fields keep stored values, download handles are never stored). Backends call them; they do not re-implement them.
- Every backend runs `conformance::run` in its tests. A new rule gets a conformance check first.
- The host owns location, key and retention (`StoreHost`, `KeyProvider`, `Retention`, default 90 days or 1 GiB). The crate never picks a directory or stores a key.
- Message text and keys have no `Debug` and are never logged. No tokens are stored.
- Backends: `MemoryStore` (tests, no disk). Planned: SQLite (all platforms, FTS5 search, optional encryption), then the sync engine, offline send queue, search in the core model and Node bindings.
