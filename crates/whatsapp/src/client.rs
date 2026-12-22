//! `messaging-core` adapter (feature `client`): WhatsApp behind the shared
//! [`MessagingClient`] model. History is not available: WhatsApp only
//! delivers live messages to a linked device.

use crate::messaging::{failure, normalized};
use crate::{
    ConnectorObserver, ConnectorOptions, ConnectorStatus, ConnectorUpdate, InboundImage,
    InboundWAMessage, WhatsAppBackend, WhatsAppConnector, WhatsAppError, WhatsAppOutboundMedia,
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
///
/// `B` is the connection: the real [`WhatsAppConnector`] by default, or any
/// [`WhatsAppBackend`], such as the test mock, through [`Self::with_backend`].
pub struct WhatsAppClient<B: WhatsAppBackend = WhatsAppConnector> {
    connector: B,
    events: Mutex<Option<EventStream>>,
}

impl WhatsAppClient {
    /// `capacity` bounds the event buffer; overflow becomes `Reconcile(Overflow)`.
    pub fn new(options: ConnectorOptions, capacity: usize) -> Self {
        Self::with_backend(|observer| WhatsAppConnector::new(options, observer), capacity)
    }
}

impl<B: WhatsAppBackend> WhatsAppClient<B> {
    /// A client over another backend. `make` gets the observer the backend
    /// must report messages, updates and status to.
    pub fn with_backend(
        make: impl FnOnce(Arc<dyn ConnectorObserver>) -> B,
        capacity: usize,
    ) -> Self {
        let (sender, stream) = EventStream::channel(capacity);
        Self { connector: make(Arc::new(Forwarder(sender))), events: Mutex::new(Some(stream)) }
    }
    pub async fn start(&self) -> Result<()> {
        self.connector.start().await.map_err(|e| failure(e, false))
    }
    pub async fn stop(&self) {
        self.connector.stop().await
    }
    /// The underlying connection, for WhatsApp-only operations.
    pub fn connector(&self) -> &B {
        &self.connector
    }
}

struct Forwarder(EventSender);

#[async_trait]
impl ConnectorObserver for Forwarder {
    async fn on_message(&self, message: InboundWAMessage) {
        self.0.send(Event::MessageAdded(Box::new(to_message(message))));
    }
    async fn on_update(&self, update: ConnectorUpdate) {
        if let Some(event) = update_event(update) {
            self.0.send(event);
        }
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
            id: None,
            kind: AttachmentKind::Image,
            name: None,
            mime_type: Some(image.mime_type.clone()),
            size: None,
            link: None,
            source: Some(Arc::new(Image(image))),
        })
        .collect();
    out
}

pub(crate) fn update_event(update: ConnectorUpdate) -> Option<Event> {
    Some(match update {
        ConnectorUpdate::Edited { chat_jid, message_id, sender_jid, text } => {
            let mut message = Message::new(message_id, chat_jid);
            message.author = Some(Author::User(UserId::new(sender_jid)));
            message.body = Body::text(text);
            message.edited_at = Some(whatsapp_rust::chrono::Utc::now());
            Event::MessageEdited(Box::new(message))
        }
        ConnectorUpdate::Revoked { chat_jid, message_id } => Event::MessageDeleted {
            conversation: ConversationId::new(chat_jid),
            message: MessageId::new(message_id),
        },
        ConnectorUpdate::Read { chat_jid, reader_jid, message_ids } => Event::Read {
            conversation: ConversationId::new(chat_jid),
            user: UserId::new(reader_jid),
            up_to: MessageId::new(message_ids.into_iter().last()?),
        },
        ConnectorUpdate::Typing { chat_jid, user_jid } => Event::Typing {
            conversation: ConversationId::new(chat_jid),
            user: UserId::new(user_jid),
        },
    })
}

fn invalid() -> MessagingError {
    MessagingError::new(ErrorCode::Invalid)
}

#[async_trait]
impl<B: WhatsAppBackend> MessagingClient for WhatsAppClient<B> {
    /// The id is the opaque paired-account key; empty until paired.
    fn account(&self) -> Account {
        Account {
            provider: WhatsAppConnector::PROVIDER,
            id: UserId::new(self.connector.account_key().unwrap_or_default()),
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
            edit: true,
            delete: true,
            mark_read: true,
            typing: true,
            create_group: true,
            manage_members: true,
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

    /// Text only; this account's own messages.
    async fn edit(
        &self,
        conversation: &ConversationId,
        message: &MessageId,
        draft: Draft,
    ) -> Result<()> {
        if draft.html
            || !draft.attachments.is_empty()
            || !draft.mentions.is_empty()
            || draft.reply_to.is_some()
        {
            return Err(MessagingError::new(ErrorCode::Unsupported));
        }
        self.connector
            .edit(conversation.as_str(), message.as_str(), &draft.text)
            .await
            .map_err(|e| failure(e, true))
    }

    /// Deletes for everyone; this account's own messages.
    async fn delete(&self, conversation: &ConversationId, message: &MessageId) -> Result<()> {
        self.connector
            .revoke(conversation.as_str(), message.as_str())
            .await
            .map_err(|e| failure(e, true))
    }

    /// Sends a read receipt for `up_to`. In groups, only for messages this
    /// client received since it started (`Invalid` otherwise).
    async fn mark_read(&self, conversation: &ConversationId, up_to: &MessageId) -> Result<()> {
        self.connector
            .mark_read(conversation.as_str(), up_to.as_str())
            .await
            .map_err(|e| failure(e, true))
    }

    async fn set_typing(&self, conversation: &ConversationId) -> Result<()> {
        self.connector.typing(conversation.as_str()).await.map_err(|e| failure(e, true))
    }

    /// Members are JIDs. WhatsApp may leave out people whose privacy
    /// settings refuse being added; read the participants to check.
    async fn create_group(&self, title: &str, members: &[UserId]) -> Result<ConversationId> {
        self.connector
            .create_group_with(title, &jids(members))
            .await
            .map(ConversationId::new)
            .map_err(|e: WhatsAppError| failure(e, true))
    }

    async fn add_members(
        &self,
        conversation: &ConversationId,
        members: &[UserId],
    ) -> Result<Vec<UserId>> {
        self.connector
            .add_members(conversation.as_str(), &jids(members))
            .await
            .map(|refused| refused.into_iter().map(UserId::new).collect())
            .map_err(|e| failure(e, true))
    }

    async fn remove_members(
        &self,
        conversation: &ConversationId,
        members: &[UserId],
    ) -> Result<Vec<UserId>> {
        self.connector
            .remove_members(conversation.as_str(), &jids(members))
            .await
            .map(|refused| refused.into_iter().map(UserId::new).collect())
            .map_err(|e| failure(e, true))
    }
}

fn jids(members: &[UserId]) -> Vec<String> {
    members.iter().map(|m| m.as_str().to_owned()).collect()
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
    fn updates_map_to_shared_events() {
        let edited = update_event(ConnectorUpdate::Edited {
            chat_jid: "123@g.us".into(),
            message_id: "M1".into(),
            sender_jid: "555@s.whatsapp.net".into(),
            text: "fixed".into(),
        });
        match edited {
            Some(Event::MessageEdited(message)) => {
                assert_eq!(message.id.as_str(), "M1");
                assert_eq!(message.conversation.as_str(), "123@g.us");
                assert_eq!(message.body.text, "fixed");
                assert!(message.edited_at.is_some());
                assert_eq!(message.author, Some(Author::User("555@s.whatsapp.net".into())));
            }
            _ => panic!("expected an edit"),
        }
        assert!(matches!(
            update_event(ConnectorUpdate::Revoked { chat_jid: "c".into(), message_id: "M2".into() }),
            Some(Event::MessageDeleted { message, .. }) if message.as_str() == "M2"
        ));
        assert!(matches!(
            update_event(ConnectorUpdate::Read {
                chat_jid: "c".into(),
                reader_jid: "r".into(),
                message_ids: vec!["M1".into(), "M3".into()],
            }),
            Some(Event::Read { up_to, .. }) if up_to.as_str() == "M3"
        ));
        assert!(update_event(ConnectorUpdate::Read {
            chat_jid: "c".into(),
            reader_jid: "r".into(),
            message_ids: vec![],
        })
        .is_none());
        assert!(matches!(
            update_event(ConnectorUpdate::Typing { chat_jid: "c".into(), user_jid: "u".into() }),
            Some(Event::Typing { user, .. }) if user.as_str() == "u"
        ));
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
        // Members must be JIDs; checked before connecting.
        assert_eq!(
            client.create_group("g", &["a".into()]).await.unwrap_err().code,
            ErrorCode::Invalid
        );
        let caps = client.capabilities();
        assert!(caps.edit && caps.delete && caps.mark_read && caps.typing && caps.manage_members);
        let chat: ConversationId = "123@g.us".into();
        let id: MessageId = "M1".into();
        let html = Draft { html: true, ..Draft::text("<b>hi</b>") };
        assert_eq!(client.edit(&chat, &id, html).await.unwrap_err().code, ErrorCode::Unsupported);
        for error in [
            client.edit(&chat, &id, Draft::text("fixed")).await.unwrap_err(),
            client.delete(&chat, &id).await.unwrap_err(),
            client.mark_read(&chat, &id).await.unwrap_err(),
            client.set_typing(&chat).await.unwrap_err(),
            client.add_members(&chat, &["555@s.whatsapp.net".into()]).await.unwrap_err(),
        ] {
            assert_eq!(error.code, ErrorCode::Disconnected);
            assert_eq!(error.delivery, messaging_core::Delivery::NotAttempted);
        }
        assert_eq!(client.delete(&chat, &"".into()).await.unwrap_err().code, ErrorCode::Invalid);
        // Members change only in groups, and needs at least one member.
        let direct: ConversationId = "555@s.whatsapp.net".into();
        assert_eq!(
            client.add_members(&direct, &["1@s.whatsapp.net".into()]).await.unwrap_err().code,
            ErrorCode::Invalid
        );
        assert_eq!(client.remove_members(&chat, &[]).await.unwrap_err().code, ErrorCode::Invalid);
        assert!(client.messages(&"123@g.us".into(), None).await.is_err());
        assert_eq!(client.account().provider, "whatsapp");
    }
}
