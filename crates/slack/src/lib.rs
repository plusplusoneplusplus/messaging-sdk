//! Slack behind [`messaging_core::MessagingClient`]: the Web API for reads and
//! writes, Socket Mode for live events.
//!
//! The token decides who the client is. A bot token (`xoxb-`) acts as the
//! app's bot user and sees the conversations it was added to; a user token
//! (`xoxp-`) acts as that person. Live events also need the app's app-level
//! token (`xapp-`, scope `connections:write`).
//!
//! Tokens and message text are never logged and have no `Debug`.

mod api;
mod client;
mod emoji;
mod live;
#[cfg(feature = "mock")]
pub mod mock;
mod text;
pub mod wire;

pub use client::{SlackClient, SlackOptions};
