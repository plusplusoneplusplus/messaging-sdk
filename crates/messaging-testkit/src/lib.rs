//! What a provider's mock server and tests share. For tests only: no client
//! crate depends on it outside its `mock` feature.
//!
//! - [`Loopback`] serves an axum router on `127.0.0.1`; [`InProcess`] answers
//!   from the same router without a socket.
//! - [`Controls`] records which requests arrived (never bodies or tokens) and
//!   makes chosen ones fail, including the awkward case where the server does
//!   the work and its answer is lost.
//! - [`conformance`] runs the same checks against every
//!   [`MessagingClient`](messaging_core::MessagingClient).

pub mod conformance;
mod controls;
mod server;

pub use controls::{Controls, Fault, Seen};
pub use server::{InProcess, Loopback};
