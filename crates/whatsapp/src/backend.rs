//! [`WhatsAppBackend`]: everything [`crate::WhatsAppClient`] needs from a
//! WhatsApp connection. [`WhatsAppConnector`] is the real one, over
//! whatsapp-rust; `mock::MockWhatsAppServer` (feature `mock`) is an
//! in-memory one for tests. WhatsApp's own wire protocol is end-to-end
//! encrypted, so this trait, not the network, is where a test server plugs in.
//!
//! Events reach the client through the [`crate::ConnectorObserver`] the
//! backend was built with. Errors are the connector's [`WhatsAppError`]s, with
//! the same meaning: `Disconnected` before `start` or after `stop`, `Invalid`
//! for a malformed JID or message id, `Send` / `Timeout` when delivery is unknown.
use crate::{SendOptions, WhatsAppConnector, WhatsAppError, WhatsAppGroup, WhatsAppOutboundMedia};
use whatsapp_rust::async_trait;

#[async_trait]
pub trait WhatsAppBackend: Send + Sync + 'static {
    /// Connect, pairing first when needed. Status and pairing codes arrive
    /// through the observer.
    async fn start(&self) -> Result<(), WhatsAppError>;
    async fn stop(&self);
    /// The opaque paired-account key; `None` until paired.
    fn account_key(&self) -> Option<String>;
    /// Groups the account is in.
    async fn list_groups(&self) -> Result<Vec<WhatsAppGroup>, WhatsAppError>;
    /// Send text; returns the new message id.
    async fn send(
        &self,
        jid: &str,
        text: &str,
        options: SendOptions,
    ) -> Result<String, WhatsAppError>;
    /// Send one image or document; returns the new message id.
    async fn send_media(
        &self,
        jid: &str,
        media: WhatsAppOutboundMedia,
        options: SendOptions,
    ) -> Result<String, WhatsAppError>;
    /// Set the account's reaction; an empty `emoji` removes it.
    async fn react(
        &self,
        chat_jid: &str,
        message_id: &str,
        emoji: &str,
    ) -> Result<(), WhatsAppError>;
    /// Replace the text of one of the account's own messages.
    async fn edit(&self, chat_jid: &str, message_id: &str, text: &str)
        -> Result<(), WhatsAppError>;
    /// Delete one of the account's own messages for everyone.
    async fn revoke(&self, chat_jid: &str, message_id: &str) -> Result<(), WhatsAppError>;
    /// Send a read receipt. In a group, only for a message this backend saw.
    async fn mark_read(&self, chat_jid: &str, message_id: &str) -> Result<(), WhatsAppError>;
    async fn typing(&self, chat_jid: &str) -> Result<(), WhatsAppError>;
    /// Returns the JIDs WhatsApp refused.
    async fn add_members(
        &self,
        group_jid: &str,
        members: &[String],
    ) -> Result<Vec<String>, WhatsAppError>;
    /// Returns the JIDs WhatsApp refused.
    async fn remove_members(
        &self,
        group_jid: &str,
        members: &[String],
    ) -> Result<Vec<String>, WhatsAppError>;
    /// Create a group with members; returns its JID.
    async fn create_group_with(
        &self,
        name: &str,
        members: &[String],
    ) -> Result<String, WhatsAppError>;
}

#[async_trait]
impl WhatsAppBackend for WhatsAppConnector {
    async fn start(&self) -> Result<(), WhatsAppError> {
        WhatsAppConnector::start(self).await
    }
    async fn stop(&self) {
        WhatsAppConnector::stop(self).await
    }
    fn account_key(&self) -> Option<String> {
        self.get_mirror_account_key()
    }
    async fn list_groups(&self) -> Result<Vec<WhatsAppGroup>, WhatsAppError> {
        WhatsAppConnector::list_groups(self).await
    }
    async fn send(
        &self,
        jid: &str,
        text: &str,
        options: SendOptions,
    ) -> Result<String, WhatsAppError> {
        WhatsAppConnector::send(self, jid, text, options).await
    }
    async fn send_media(
        &self,
        jid: &str,
        media: WhatsAppOutboundMedia,
        options: SendOptions,
    ) -> Result<String, WhatsAppError> {
        WhatsAppConnector::send_media(self, jid, media, options).await
    }
    async fn react(
        &self,
        chat_jid: &str,
        message_id: &str,
        emoji: &str,
    ) -> Result<(), WhatsAppError> {
        WhatsAppConnector::react(self, chat_jid, message_id, emoji).await
    }
    async fn edit(
        &self,
        chat_jid: &str,
        message_id: &str,
        text: &str,
    ) -> Result<(), WhatsAppError> {
        WhatsAppConnector::edit(self, chat_jid, message_id, text).await
    }
    async fn revoke(&self, chat_jid: &str, message_id: &str) -> Result<(), WhatsAppError> {
        WhatsAppConnector::revoke(self, chat_jid, message_id).await
    }
    async fn mark_read(&self, chat_jid: &str, message_id: &str) -> Result<(), WhatsAppError> {
        WhatsAppConnector::mark_read(self, chat_jid, message_id).await
    }
    async fn typing(&self, chat_jid: &str) -> Result<(), WhatsAppError> {
        WhatsAppConnector::typing(self, chat_jid).await
    }
    async fn add_members(
        &self,
        group_jid: &str,
        members: &[String],
    ) -> Result<Vec<String>, WhatsAppError> {
        WhatsAppConnector::add_members(self, group_jid, members).await
    }
    async fn remove_members(
        &self,
        group_jid: &str,
        members: &[String],
    ) -> Result<Vec<String>, WhatsAppError> {
        WhatsAppConnector::remove_members(self, group_jid, members).await
    }
    async fn create_group_with(
        &self,
        name: &str,
        members: &[String],
    ) -> Result<String, WhatsAppError> {
        WhatsAppConnector::create_group_with(self, name, members).await
    }
}
