//! Provider-neutral messaging client model.
//!
//! A UI is written once against [`MessagingClient`]; each network (Teams,
//! WhatsApp, later Slack) provides an adapter. Every operation defaults to
//! `Unsupported`, and [`Capabilities`] tells a UI which ones an adapter
//! implements, so it can hide a button instead of failing.
//!
//! Rules shared with the provider crates: message bodies are transient and
//! have no `Debug` impl; cursors are opaque and only valid for the client
//! that issued them; a write that fails with [`Delivery::Unknown`] is never
//! replayed by this crate or its adapters.

mod client;
mod events;
mod model;
pub mod notify;

pub use async_trait::async_trait;
pub use client::*;
pub use events::*;
pub use messaging_connector::{Delivery, ErrorCode, MessagingError};
pub use model::*;

/// Result type for every client operation.
pub type Result<T> = std::result::Result<T, MessagingError>;

/// The error for an operation an adapter does not implement.
pub fn unsupported<T>() -> Result<T> {
    Err(MessagingError::new(ErrorCode::Unsupported))
}

#[cfg(test)]
mod tests;
