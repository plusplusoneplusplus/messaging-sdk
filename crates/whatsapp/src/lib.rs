//! Standalone WhatsApp connector. Authentication uses a private SQLite store;
//! Baileys JSON auth directories are not imported. No Node runtime required.

#[cfg(feature = "client")]
mod client;
mod connector;
mod media;
mod messaging;
mod types;

#[cfg(feature = "client")]
pub use client::WhatsAppClient;
pub use connector::WhatsAppConnector;
pub use media::{validate_whatsapp_media, InboundImage, WHATSAPP_MEDIA_MAX_BYTES};
pub use types::*;
pub use whatsapp_rust::async_trait;
