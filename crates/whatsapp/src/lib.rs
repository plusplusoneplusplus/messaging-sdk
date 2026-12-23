//! Standalone WhatsApp connector. Authentication uses a private SQLite store;
//! Baileys JSON auth directories are not imported. No Node runtime required.

mod backend;
#[cfg(feature = "client")]
mod client;
mod connector;
mod media;
mod messaging;
#[cfg(feature = "mock")]
pub mod mock;
mod types;

pub use backend::WhatsAppBackend;
#[cfg(feature = "client")]
pub use client::WhatsAppClient;
pub use connector::WhatsAppConnector;
pub use media::{validate_whatsapp_media, InboundImage, WHATSAPP_MEDIA_MAX_BYTES};
pub use types::*;
pub use whatsapp_rust::async_trait;
