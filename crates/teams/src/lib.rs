//! Standalone Teams access. Message bodies are transient and never logged or cached.
//! Tokens come from a trusted, account-aware provider; this crate does not validate JWT signatures.
//! Default features include Graph and the `teams` CLI. Library consumers can
//! disable defaults and enable `graph` separately; MCP, IC3 and Trouter always compile.
pub mod auth;
pub mod azure_cli;
pub mod capabilities;
pub mod client;
#[cfg(feature = "client")]
pub mod client_adapter;
mod constants;
pub mod content;
pub mod error;
pub mod http;
pub mod ic3;
#[cfg(feature = "client")]
pub mod live;
pub mod mcp;
#[cfg(feature = "mock")]
pub mod mock;
pub mod models;
mod normalize;
pub mod notifications;
pub mod oauth;
pub mod session;
pub mod wire;

pub use client::{TeamsClient, TeamsClientBuilder};
#[cfg(feature = "client")]
pub use client_adapter::TeamsMessagingClient;
pub use error::{Delivery, Error, ErrorCode, Result};
pub use models::*;
pub use session::{OperationContext, Session};
pub use tokio_util::sync::CancellationToken;
