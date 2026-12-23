//! N-API bindings for messaging-sdk: the Teams IC3 session, the WhatsApp
//! messaging connector, the local store and the chat session (Slack,
//! Telegram).
//!
//! Built on its own as `messaging-node.<triple>.node`, or linked as an rlib
//! into a host addon that bundles several SDKs' bindings. Everything here is
//! marshalling; the logic lives in the `teams`, `whatsapp`,
//! `slack`, `telegram-user`, `messaging-session` and `messaging-connector` crates.

#![deny(clippy::all)]
// Test builds compile the crate as a test binary, where the N-API proc
// macro's exported entry points look unused to rustc.
#![cfg_attr(test, allow(dead_code))]

mod messaging;
mod session;
mod slack_mock;
mod store;
mod teams;
mod telegram;
mod telegram_mock;

/// Referenced by a host addon that links this crate as an rlib, so the linker
/// keeps the crate (and the N-API registrations in it) in the final binary.
pub fn link() {}
