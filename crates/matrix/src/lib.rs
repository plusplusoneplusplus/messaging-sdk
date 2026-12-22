//! Matrix behind [`messaging_core::MessagingClient`], over the client-server
//! API of any homeserver.
//!
//! The client is an ordinary account, signed in with an access token. It does
//! not do end-to-end encryption: encrypted messages show as a placeholder, and
//! it refuses to write into encrypted rooms, because that would put plain text
//! where people expect none.
//!
//! Tokens and message text are never logged and have no `Debug`.

mod api;
mod client;
mod live;
mod message;
#[cfg(feature = "mock")]
pub mod mock;
pub mod wire;

pub use client::{MatrixClient, MatrixOptions};
