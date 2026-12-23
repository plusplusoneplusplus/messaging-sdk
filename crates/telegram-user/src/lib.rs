//! Telegram behind [`messaging_core::MessagingClient`], as a person's own
//! account: it reads and writes their chats the way the Telegram apps do. The
//! `telegram` crate is the bot client.
//!
//! The protocol and its types come from the `grammers` crates, generated from
//! Telegram's published schema. This crate signs in ([`SignIn`]), keeps the
//! peers Telegram asks for by hash, and maps chats, messages and updates.
//!
//! Broadcast channels are left out: Telegram's terms ask an app that shows
//! them to show their sponsored messages too. Secret chats live on one device
//! and are not available to any other.
//!
//! Sessions, sign-in codes and message text are never logged and have no
//! `Debug`.

mod api;
mod client;
mod files;
mod live;
mod message;
#[cfg(feature = "mock")]
pub mod mock;
mod peers;
mod session;
mod signin;

pub use client::TelegramUserClient;
pub use session::{Device, TelegramSession};
pub use signin::{CodeSent, SignIn, SignInOptions, SignInStep};
