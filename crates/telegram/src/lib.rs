//! Telegram behind [`messaging_core::MessagingClient`], over the Bot API with
//! long polling.
//!
//! The client is a bot. A person has to write to it first, or add it to a
//! group or channel. In groups it sees only commands, replies to it and
//! mentions, unless it is an administrator or its privacy mode is off (both
//! are set outside this crate).
//!
//! The Bot API has no chat list, no history and no notice of deletions, so an
//! app that wants those keeps what it receives, for example in
//! `messaging-store`.
//!
//! Tokens and message text are never logged and have no `Debug`. The token is
//! part of every request's address: do not log addresses in a proxy either.

mod api;
mod client;
mod live;
#[cfg(feature = "mock")]
pub mod mock;
mod text;
pub mod wire;

pub use client::{TelegramClient, TelegramOptions};
