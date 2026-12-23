//! Discord behind [`messaging_core::MessagingClient`]: REST API v10 for reads
//! and writes, the Gateway for live events.
//!
//! The client is a bot. Discord does not allow programs to sign in as a
//! person, so there is no user-account mode. A bot sees the servers it was
//! added to and direct messages people start with it.
//!
//! Reading what people write in servers needs the Message Content intent,
//! switched on for the app in Discord's developer portal.
//!
//! Tokens and message text are never logged and have no `Debug`.

mod api;
mod client;
mod live;
#[cfg(feature = "mock")]
pub mod mock;
mod text;
pub mod wire;

pub use client::{DiscordClient, DiscordOptions};
