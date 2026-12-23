//! Local message store for [`messaging_core`] clients.
//!
//! [`MessageStore`] is the storage boundary: it keeps conversations,
//! messages, sync bookkeeping and the offline send queue for one or more
//! accounts, and applies every write through a [`StoreTxn`] so a sync batch
//! lands whole or not at all. Backends implement it; the merge rules every
//! backend must follow live once in [`merge`] and are checked by
//! [`conformance::run`], so all platforms behave the same.
//!
//! The host (the app) decides where the data lives and how it is protected
//! with a [`StoreHost`]: a directory, an optional key from the platform key
//! store, and retention limits. The SDK never chooses a location itself.
//!
//! Rules shared with the other crates: message bodies have no `Debug` impl
//! and are never logged; tokens are never stored; provider HTML, names and
//! links stay untrusted. Attachment download handles
//! ([`messaging_core::Attachment::source`]) are never stored.

#[cfg(feature = "sqlite")]
mod codec;
pub mod conformance;
mod host;
mod memory;
pub mod merge;
mod ranges;
#[cfg(feature = "sqlite")]
pub mod sqlite;
mod store;
pub mod sync;
pub mod text;
mod types;

pub use host::*;
pub use memory::MemoryStore;
#[cfg(feature = "sqlite")]
pub use sqlite::SqliteStore;
pub use store::*;
pub use sync::{FlushReport, SyncEngine, SyncOptions, SyncReport};
pub use types::*;

pub use messaging_core::{ErrorCode, MessagingError, Result};
