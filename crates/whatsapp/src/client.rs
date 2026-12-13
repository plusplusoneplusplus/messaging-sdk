//! `messaging-core` adapter (feature `client`): WhatsApp behind the shared
//! [`MessagingClient`] model. History is not available: WhatsApp only
//! delivers live messages to a linked device.

use crate::messaging::{failure, normalized};
use crate::{
    ConnectorObserver, ConnectorOptions, ConnectorStatus, InboundImage, InboundWAMessage,
    WhatsAppConnector, WhatsAppError, WhatsAppOutboundMedia,
};
use messaging_connector::{Mention as WireMention, SendOptions};
use messaging_core::{
    async_trait, Account, Attachment, AttachmentKind, AttachmentSource, Author, Body, Capabilities,
    Conversation, ConversationId, ConversationKind, Cursor, Draft, ErrorCode, Event, EventSender,
    EventStream, Message, MessageId, MessagingClient, MessagingError, Page, Result, UserId,
};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(60);

/// A WhatsApp linked device as a [`MessagingClient`]. Call [`start`](Self::start)
/// and read [`events`](MessagingClient::events) for pairing codes and messages.
pub struct WhatsAppClient {
    connector: WhatsAppConnector,
    events: Mutex<Option<EventStream>>,
}

impl WhatsAppClient {
    /// `capacity` bounds the event buffer; overflow becomes `Reconcile(Overflow)`.
    pub fn new(options: ConnectorOptions, capacity: usize) -> Self {
        let (sender, stream) = EventStream::channel(capacity);
        Self {
            connector: WhatsAppConnector::new(options, Arc::new(Forwarder(sender))),
            events: Mutex::new(Some(stream)),
        }
    }
    pub async fn start(&self) -> Result<()> {
        self.connector.start().await.map_err(|e| failure(e, false))
    }
    pub async fn stop(&self) {
        self.connector.stop().await
    }
    /// The underlying connector, for WhatsApp-only operations.
    pub fn connector(&self) -> &WhatsAppConnector {
        &self.connector
    }
}

struct Forwarder(EventSender);

#[async_trait]
impl ConnectorObserver for Forwarder {
    async fn on_message(&self, message: InboundWAMessage) {
        self.0.send(Event::MessageAdded(Box::new(to_message(message))));
    }
    fn on_qr(&self, qr: &str) {
        self.0.send(Event::Pairing { kind: "qr".into(), code: qr.into() });
    }
    fn on_status_change(&self, status: ConnectorStatus) {
        self.0.send(Event::Status(normalized(status)));
    }
}

struct Image(InboundImage);

#[async_trait]
impl AttachmentSource for Image {
    async fn download(&self, max_bytes: usize) -> Result<Vec<u8>> {
        self.0
            .download(max_bytes, DOWNLOAD_TIMEOUT, CancellationToken::new())
            .await
            .map_err(|e| failure(e, false))
    }
}

pub(crate) fn to_message(message: InboundWAMessage) -> Message {
    let mut out = Message::new(message.message_id, message.chat_jid.clone());
    // In a group the sender is the participant; in a direct chat it is the chat.
    let sender = message.participant_jid.unwrap_or(message.chat_jid);
    out.author = Some(Author::User(UserId::new(sender)));
    out.author_name = message.sender_name;
    out.from_self = message.from_me;
    out.body = Body::text(message.text);
    out.reply_to = message.quoted_message_id.map(MessageId::new);
    out.attachments = message
        .images
        .into_iter()
        .map(|image| Attachment {
            kind: AttachmentKind::Image,
            name: None,
            mime_type: Some(image.mime_type.clone()),
            size: None,
            source: Some(Arc::new(Image(image))),
        })
        .collect();
    out
}

fn invalid() -> MessagingError {
    MessagingError::new(ErrorCode::Invalid)
}

#[async_trait]
impl MessagingClient for WhatsAppClient {
    /// The id is the opaque paired-account key; empty until paired.
    fn account(&self) -> Account {
        Account {
            provider: WhatsAppConnector::PROVIDER,
            id: UserId::new(self.connector.get_mirror_account_key().unwrap_or_default()),
            display_name: None,
        }
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            conversations: true,
            send: true,
            mentions: true,
            reply: true,
            attachments_send: true,
            attachments_receive: true,
            react: true,
            create_group: true,
            live_messages: true,
            ..Capabilities::default()
        }
    }

    /// One subscriber: a second call fails with `Invalid`.
    fn events(&self) -> Result<EventStream> {
        self.events.lock().unwrap().take().ok_or_else(invalid)
    }

    /// Groups only: WhatsApp has no server-side list of direct chats.
    async fn conversations(&self, cursor: Option<&Cursor>) -> Result<Page<Conversation>> {
        if cursor.is_some() {
            return Err(invalid());
        }
        let groups = self.connector.list_groups().await.map_err(|e| failure(e, false))?;
        Ok(Page::last(
            groups
                .into_iter()
                .map(|g| {
                    let mut c = Conversation::new(g.jid, ConversationKind::Group);
                    c.title = Some(g.name);
                    c
                })
                .collect(),
        ))
    }

    async fn send(&self, conversation: &ConversationId, draft: Draft) -> Result<MessageId> {
        if draft.html {
            return Err(MessagingError::new(ErrorCode::Unsupported));
        }
        if draft.attachments.len() > 1 {
            return Err(invalid());
        }
        let options = SendOptions {
            reply_to_id: draft.reply_to.map(|id| id.as_str().to_owned()),
            mentions: (!draft.mentions.is_empty()).then(|| {
                draft
                    .mentions
                    .iter()
                    .map(|m| WireMention {
                        id: m.user.as_str().to_owned(),
                        display_name: m.display_name.clone(),
                    })
                    .collect()
            }),
        };
        let jid = conversation.as_str();
        let result = match draft.attachments.into_iter().next() {
            Some(file) => {
                let media = WhatsAppOutboundMedia {
                    bytes: file.bytes,
                    filename: file.filename,
                    mime_type: file.mime_type,
                    caption: (!draft.text.is_empty()).then_some(draft.text),
                };
                self.connector.send_media(jid, media, options).await
            }
            None => self.connector.send(jid, &draft.text, options).await,
        };
        result.map(MessageId::new).map_err(|e| failure(e, true))
    }

    /// `None` removes this account's reaction.
    async fn react(
        &self,
        conversation: &ConversationId,
        message: &MessageId,
        key: Option<&str>,
    ) -> Result<()> {
        self.connector
            .react(conversation.as_str(), message.as_str(), key.unwrap_or(""))
            .await
            .map_err(|e| failure(e, true))
    }

    /// Creates an empty group; adding members is not supported yet.
    async fn create_group(&self, title: &str, members: &[UserId]) -> Result<ConversationId> {
        if !members.is_empty() {
            return Err(MessagingError::new(ErrorCode::Unsupported));
        }
        self.connector
            .create_group(title)
            .await
            .map(ConversationId::new)
            .map_err(|e: WhatsAppError| failure(e, true))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inbound(participant: Option<&str>) -> InboundWAMessage {
        InboundWAMessage {
            chat_jid: "123@g.us".into(),
            participant_jid: participant.map(Into::into),
            from_me: false,
            sender_jid: "123@g.us".into(),
            message_id: "M1".into(),
            quoted_message_id: Some("M0".into()),
            text: "hello".into(),
            sender_name: Some("Ana".into()),
            images: vec![],
        }
    }

    #[test]
    fn inbound_messages_map_to_the_shared_model() {
        let message = to_message(inbound(Some("555@s.whatsapp.net")));
        assert_eq!(message.id.as_str(), "M1");
        assert_eq!(message.conversation.as_str(), "123@g.us");
        assert_eq!(message.author, Some(Author::User("555@s.whatsapp.net".into())));
        assert_eq!(message.author_name.as_deref(), Some("Ana"));
        assert_eq!(message.body.text, "hello");
        assert_eq!(message.reply_to.as_ref().map(MessageId::as_str), Some("M0"));
        // A direct chat has no participant: the chat is the sender.
        let direct = to_message(inbound(None));
        assert_eq!(direct.author, Some(Author::User("123@g.us".into())));
    }

    #[tokio::test]
    async fn offline_client_reports_errors_and_gives_out_one_event_stream() {
        let dir = tempfile::tempdir().unwrap();
        let client = WhatsAppClient::new(ConnectorOptions::new(dir.path(), "test"), 8);
        assert!(client.capabilities().send);
        assert!(!client.capabilities().history);
        assert!(client.events().is_ok());
        assert_eq!(client.events().err().map(|e| e.code), Some(ErrorCode::Invalid));
        let send = client.send(&"123@g.us".into(), Draft::text("hi")).await.unwrap_err();
        assert_eq!(send.code, ErrorCode::Disconnected);
        let html = Draft { html: true, ..Draft::text("<b>hi</b>") };
        assert_eq!(
            client.send(&"123@g.us".into(), html).await.unwrap_err().code,
            ErrorCode::Unsupported
        );
        assert_eq!(
            client.create_group("g", &["a".into()]).await.unwrap_err().code,
            ErrorCode::Unsupported
        );
        assert!(client.messages(&"123@g.us".into(), None).await.is_err());
        assert_eq!(client.account().provider, "whatsapp");
    }
}
