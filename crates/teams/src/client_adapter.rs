//! `messaging-core` adapter (feature `client`): a Teams [`Session`] behind the
//! shared [`MessagingClient`] model.
//!
//! Conversation ids are `chat/<chat>`, `channel/<team>/<channel>` or
//! `thread/<team>/<channel>/<root>`, each part percent-encoded. Live events are
//! Trouter change hints: the UI re-reads a conversation on
//! `ConversationChanged` and everything on `Reconcile`.

use crate::ic3::{ImageUpload, Quote, ReactionKey, RichParts, IMAGE_TYPES, MAX_IMAGES};
use crate::notifications::{ChangeHint, NotificationOptions, ReconcileReason as TeamsReconcile};
use crate::{
    Author as TeamsAuthor, Backend, ChannelId, Chat, ChatId, ChatKind, Conversation as Target,
    ConversationRef, Cursor as TeamsCursor, Delivery as TeamsDelivery, Destination,
    Error as TeamsError, ErrorCode as TeamsCode, Mention as TeamsMention, MessageBody,
    MessageDetail, MessageId as TeamsMessageId, OperationContext, Session, TeamId,
    UserId as TeamsUserId,
};
use messaging_core::{
    async_trait, Account, Attachment, AttachmentKind, Author, Body, Capabilities, Conversation,
    ConversationId, ConversationKind, Cursor, Delivery, Draft, ErrorCode, Event, EventStream,
    Mention, Message, MessageId, MessagingClient, MessagingError, Page, Participant, Reaction,
    ReconcileReason, Result, UserId,
};
use percent_encoding::{percent_decode_str, utf8_percent_encode, NON_ALPHANUMERIC};
use std::time::Duration;

const PROVIDER: &str = "teams";
const TIMEOUT: Duration = Duration::from_secs(30);

/// A Teams session as a [`MessagingClient`]. Reads use `backend`; sends follow
/// the client's configured routes.
pub struct TeamsMessagingClient {
    session: Session,
    backend: Backend,
    event_capacity: usize,
}

impl TeamsMessagingClient {
    /// `event_capacity` (1 to 1024) bounds the Trouter hint buffer.
    pub fn new(session: Session, backend: Backend, event_capacity: usize) -> Self {
        Self {
            session,
            backend,
            event_capacity,
        }
    }
    /// The underlying session, for Teams-only operations (teams, channels).
    pub fn session(&self) -> &Session {
        &self.session
    }
    /// A client reading through IC3 is the user's own client: it writes to
    /// chats directly through IC3 (send, edit, delete, any reaction, typing).
    fn ic3_writes(&self) -> bool {
        self.backend == Backend::Ic3 && self.session.enabled(Backend::Ic3).is_ok()
    }
    fn ic3_chat(&self, id: &ConversationId) -> Result<ChatId> {
        match decode(id)? {
            Target::Chat(chat) if self.ic3_writes() => Ok(chat),
            _ => Err(MessagingError::new(ErrorCode::Unsupported)),
        }
    }
    fn reference(&self, id: &ConversationId) -> Result<ConversationRef> {
        let target = decode(id)?;
        self.session
            .conversation(self.backend, target)
            .map_err(map_error)
    }
}

impl TeamsMessagingClient {
    async fn send_ic3_chat(
        &self,
        conversation: &ConversationId,
        chat: &ChatId,
        body: MessageBody,
        draft: &Draft,
    ) -> Result<MessageId> {
        let uploads = images(draft)?;
        let quote = match &draft.reply_to {
            Some(id) => Some(self.quote(conversation, id).await?),
            None => None,
        };
        // One deadline per image: uploads are the slow part.
        let mut images = Vec::with_capacity(uploads.len());
        for image in uploads {
            images.push(
                self.session
                    .ic3_upload_image(chat, image, &ctx())
                    .await
                    .map_err(map_error)?,
            );
        }
        let target = crate::ic3::MessageTarget {
            conversation_id: chat.clone(),
            thread_root_id: None,
        };
        self.session
            .ic3_send_rich(&target, body, RichParts { quote, images }, &ctx())
            .await
            .map(|m| MessageId::new(m.id().as_str()))
            .map_err(map_error)
    }

    /// The quote block for a chat reply: author and a short text preview.
    async fn quote(&self, conversation: &ConversationId, id: &MessageId) -> Result<Quote> {
        let reference = self.reference(conversation)?;
        let id = TeamsMessageId::new(id.as_str()).map_err(|_| invalid())?;
        let message = self
            .session
            .message_ref(&reference, id.clone())
            .map_err(map_error)?;
        let detail = self
            .session
            .detail(&message, &ctx())
            .await
            .map_err(map_error)?;
        let author = match detail.metadata.author {
            Some(TeamsAuthor::User(user)) => Some(user),
            _ => None,
        };
        Ok(Quote {
            message_id: id,
            author,
            author_name: detail.sender_name.unwrap_or_default(),
            preview: detail.text,
        })
    }
}

fn ctx() -> OperationContext {
    OperationContext::with_timeout(TIMEOUT)
}

fn invalid() -> MessagingError {
    MessagingError::new(ErrorCode::Invalid)
}

pub(crate) fn map_error(error: TeamsError) -> MessagingError {
    let code = match error.code {
        TeamsCode::Configuration => ErrorCode::Configuration,
        TeamsCode::Unsupported => ErrorCode::Unsupported,
        TeamsCode::InvalidTarget | TeamsCode::UnsafeCursor => ErrorCode::Invalid,
        TeamsCode::Authentication => ErrorCode::Authentication,
        TeamsCode::Permission => ErrorCode::Permission,
        TeamsCode::NotFound => ErrorCode::NotFound,
        TeamsCode::RateLimited => ErrorCode::RateLimited,
        TeamsCode::Rejected => ErrorCode::Rejected,
        TeamsCode::Protocol => ErrorCode::Protocol,
        TeamsCode::Limit => ErrorCode::SizeLimit,
        TeamsCode::Cancelled => ErrorCode::Cancelled,
        TeamsCode::Closed => ErrorCode::Closed,
        TeamsCode::Timeout => ErrorCode::Timeout,
        TeamsCode::Network => ErrorCode::Network,
    };
    let delivery = match error.delivery {
        TeamsDelivery::NotAttempted => Delivery::NotAttempted,
        TeamsDelivery::Rejected => Delivery::Rejected,
        TeamsDelivery::Unknown => Delivery::Unknown,
    };
    MessagingError {
        code,
        delivery,
        retryable: matches!(code, ErrorCode::RateLimited) && delivery != Delivery::Unknown,
        retry_after_ms: error
            .retry_after
            .map(|d| d.as_millis().min(u32::MAX as u128) as u32),
    }
    .safe()
}

fn part(value: &str) -> String {
    utf8_percent_encode(value, NON_ALPHANUMERIC).to_string()
}

/// Encodes a Teams target as an opaque conversation id.
pub fn encode(target: &Target) -> ConversationId {
    ConversationId::new(match target {
        Target::Chat(chat) => format!("chat/{}", part(chat.as_str())),
        Target::Channel { team, channel } => {
            format!("channel/{}/{}", part(team.as_str()), part(channel.as_str()))
        }
        Target::Replies {
            team,
            channel,
            root,
        } => format!(
            "thread/{}/{}/{}",
            part(team.as_str()),
            part(channel.as_str()),
            part(root.as_str())
        ),
    })
}

/// Decodes an id made by [`encode`]; anything else is `Invalid`.
pub fn decode(id: &ConversationId) -> Result<Target> {
    let parts: Vec<String> = id
        .as_str()
        .split('/')
        .map(|p| percent_decode_str(p).decode_utf8().map(|s| s.into_owned()))
        .collect::<std::result::Result<_, _>>()
        .map_err(|_| invalid())?;
    let bad = |_| invalid();
    match parts.as_slice() {
        [kind, chat] if kind == "chat" => Ok(Target::Chat(ChatId::new(chat).map_err(bad)?)),
        [kind, team, channel] if kind == "channel" => Ok(Target::Channel {
            team: TeamId::new(team).map_err(bad)?,
            channel: ChannelId::new(channel).map_err(bad)?,
        }),
        [kind, team, channel, root] if kind == "thread" => Ok(Target::Replies {
            team: TeamId::new(team).map_err(bad)?,
            channel: ChannelId::new(channel).map_err(bad)?,
            root: TeamsMessageId::new(root).map_err(bad)?,
        }),
        _ => Err(invalid()),
    }
}

fn kind(kind: ChatKind) -> ConversationKind {
    match kind {
        ChatKind::OneOnOne => ConversationKind::Direct,
        ChatKind::Group => ConversationKind::Group,
        ChatKind::Meeting => ConversationKind::Meeting,
    }
}

fn teams_cursor(cursor: Option<&Cursor>) -> Result<Option<&TeamsCursor>> {
    cursor.map(|c| c.get::<TeamsCursor>()).transpose()
}

fn next(cursor: Option<TeamsCursor>) -> Option<Cursor> {
    cursor.map(Cursor::wrap)
}

/// One Teams message as a messaging-core message in `conversation`.
pub fn to_message(detail: MessageDetail, conversation: &ConversationId, me: &str) -> Message {
    let meta = detail.metadata;
    let id = meta.reference.id().as_str().to_owned();
    let mut out = Message::new(id.clone(), conversation.clone());
    out.from_self = matches!(&meta.author, Some(TeamsAuthor::User(u)) if u.as_str() == me);
    out.author = meta.author.map(|a| match a {
        TeamsAuthor::User(user) => Author::User(UserId::new(user.as_str())),
        TeamsAuthor::Application(app) => Author::App(app),
    });
    out.author_name = detail.sender_name;
    out.sent_at = Some(meta.created_at);
    out.edited_at = (meta.modified_at != meta.created_at).then_some(meta.modified_at);
    out.deleted = meta.deleted;
    out.body = Body {
        text: detail.text,
        untrusted_html: detail.untrusted_html,
        truncated: detail.text_truncated || detail.html_truncated,
    };
    out.mentions = detail.mentioned_users.map(|users| {
        users
            .into_iter()
            .map(|u| Mention {
                user: UserId::new(u.as_str()),
                display_name: String::new(),
            })
            .collect()
    });
    out.reply_to = detail
        .quoted_message_id
        .or(detail.root_message_id)
        .filter(|root| root.as_str() != id)
        .map(|root| MessageId::new(root.as_str()));
    out.attachments = detail
        .attachments
        .into_iter()
        .map(|a| Attachment {
            id: a.download_id(),
            kind: match a.kind {
                crate::content::AttachmentKind::Image => AttachmentKind::Image,
                crate::content::AttachmentKind::File => AttachmentKind::File,
            },
            mime_type: None,
            size: None,
            link: a.url.map(String::from),
            name: a.name,
            source: None,
        })
        .collect();
    out.reactions = detail.reactions.map(|reactions| {
        reactions
            .into_iter()
            .map(|r| Reaction {
                key: r.key,
                users: r
                    .users
                    .into_iter()
                    .map(|u| UserId::new(u.as_str()))
                    .collect(),
            })
            .collect()
    });
    out
}

/// One IC3 or Graph chat list row as a messaging-core conversation. `me` is
/// the signed-in user's id, for the last message's `from_self`.
pub fn to_conversation(chat: Chat, me: &str) -> Conversation {
    let id = encode(chat.reference.conversation());
    let mut out = Conversation::new(id.clone(), kind(chat.kind));
    out.title = chat.title;
    out.unread = chat.unread;
    out.read_up_to = chat.read_up_to.map(|m| MessageId::new(m.as_str()));
    out.last_activity = chat.last_activity;
    out.last_message = chat.last_message.map(|m| to_message(m, &id, me));
    out
}

/// Images for an IC3 chat send, checked before any network call.
fn images(draft: &Draft) -> Result<Vec<ImageUpload>> {
    if draft.attachments.len() > MAX_IMAGES {
        return Err(MessagingError::new(ErrorCode::SizeLimit));
    }
    draft
        .attachments
        .iter()
        .map(|a| {
            if !IMAGE_TYPES.contains(&a.mime_type.as_str()) {
                return Err(MessagingError::new(ErrorCode::Unsupported));
            }
            let image = ImageUpload {
                bytes: a.bytes.clone(),
                filename: a.filename.clone(),
                mime_type: a.mime_type.clone(),
            };
            image.validate().map_err(map_error)?;
            Ok(image)
        })
        .collect()
}

fn body(draft: &Draft) -> Result<MessageBody> {
    let mut body = if draft.html {
        MessageBody::html(&draft.text)
    } else {
        MessageBody::text(&draft.text)
    };
    body.mentions = draft
        .mentions
        .iter()
        .map(|m| {
            Ok(TeamsMention {
                user: TeamsUserId::new(m.user.as_str()).map_err(|_| invalid())?,
                display_name: m.display_name.clone(),
            })
        })
        .collect::<Result<_>>()?;
    Ok(body)
}

fn reconcile(reason: TeamsReconcile) -> ReconcileReason {
    match reason {
        TeamsReconcile::Startup => ReconcileReason::Startup,
        TeamsReconcile::Reconnected => ReconcileReason::Reconnected,
        TeamsReconcile::Gap => ReconcileReason::Gap,
        TeamsReconcile::Overflow => ReconcileReason::Overflow,
        TeamsReconcile::Disconnected => ReconcileReason::Disconnected,
    }
}

/// One Trouter hint as the messaging-core event [`TeamsMessagingClient::events`]
/// would emit for it, for callers that read [`Session::notifications_with_options`]
/// themselves.
pub fn hint_event(hint: ChangeHint, me: &str) -> Event {
    match hint {
        ChangeHint::Message(live) => {
            let live = *live;
            let conversation = encode(&Target::Chat(live.conversation));
            let message = Box::new(to_message(live.detail, &conversation, me));
            if live.edited {
                Event::MessageEdited(message)
            } else {
                Event::MessageAdded(message)
            }
        }
        ChangeHint::Deleted {
            conversation,
            message,
        } => Event::MessageDeleted {
            conversation: encode(&Target::Chat(conversation)),
            message: MessageId::new(message.as_str()),
        },
        ChangeHint::Typing { conversation, user } => Event::Typing {
            conversation: encode(&Target::Chat(conversation)),
            user: UserId::new(user.as_str()),
        },
        ChangeHint::Read {
            conversation,
            up_to,
        } => Event::Read {
            conversation: encode(&Target::Chat(conversation)),
            user: UserId::new(me),
            up_to: MessageId::new(up_to.as_str()),
        },
        ChangeHint::Changed { conversation, root } => Event::ConversationChanged {
            conversation: encode(&Target::Chat(conversation)),
            thread: root.map(|r| MessageId::new(r.as_str())),
        },
        ChangeHint::Reconcile(reason) => Event::Reconcile(reconcile(reason)),
    }
}

#[async_trait]
impl MessagingClient for TeamsMessagingClient {
    fn account(&self) -> Account {
        Account {
            provider: PROVIDER,
            id: UserId::new(self.session.account().user.as_str()),
            display_name: None,
        }
    }

    fn capabilities(&self) -> Capabilities {
        use crate::capabilities::Operation;
        let open = !self.session.is_closed();
        let ic3 = open && self.ic3_writes();
        Capabilities {
            conversations: open,
            participants: open,
            history: open,
            send: self.session.supports(Operation::ChatSend)
                || self.session.supports(Operation::ChannelSend)
                || ic3,
            html: true,
            mentions: ic3,
            reply: self.session.supports(Operation::ChannelReply) || ic3,
            attachments_send: ic3,
            attachments_receive: open && self.backend == Backend::Ic3,
            download_attachments: open && self.session.enabled(Backend::Ic3).is_ok(),
            react: self.session.supports(Operation::ChannelLike) || ic3,
            edit: ic3,
            delete: ic3,
            typing: ic3,
            mark_read: open && self.session.enabled(Backend::Ic3).is_ok(),
            change_hints: open,
            live_messages: open && self.backend == Backend::Ic3,
            ..Capabilities::default()
        }
    }

    /// Trouter events: full chat messages, deletions and typing for an IC3
    /// client, change hints otherwise. Needs a Tokio runtime and the IC3 audience; each
    /// call opens a new socket, closed when the stream is dropped.
    fn events(&self) -> Result<EventStream> {
        let runtime = tokio::runtime::Handle::try_current()
            .map_err(|_| MessagingError::new(ErrorCode::Configuration))?;
        let options = NotificationOptions {
            content: self.backend == Backend::Ic3,
        };
        let mut hints = self
            .session
            .notifications_with_options(
                self.event_capacity,
                self.session.notification_connector(),
                options,
            )
            .map_err(map_error)?;
        let me = self.session.account().user.as_str().to_owned();
        let (sender, stream) = EventStream::channel(self.event_capacity);
        runtime.spawn(async move {
            loop {
                tokio::select! {
                    _ = sender.closed() => break,
                    hint = hints.next() => match hint {
                        Some(hint) => sender.send(hint_event(hint, &me)),
                        None => break,
                    },
                }
            }
            let _ = hints.close().await;
        });
        Ok(stream)
    }

    /// Chats only. Channels come from `session().teams()` and `channels()`;
    /// encode them with [`encode`] to read or post.
    async fn conversations(&self, cursor: Option<&Cursor>) -> Result<Page<Conversation>> {
        let me = self.session.account().user.as_str().to_owned();
        let page = self
            .session
            .chats(self.backend, teams_cursor(cursor)?, &ctx())
            .await
            .map_err(map_error)?;
        Ok(Page {
            items: page
                .items
                .into_iter()
                .map(|chat| to_conversation(chat, &me))
                .collect(),
            next: next(page.next),
        })
    }

    async fn participants(
        &self,
        conversation: &ConversationId,
        cursor: Option<&Cursor>,
    ) -> Result<Page<Participant>> {
        let reference = self.reference(conversation)?;
        let page = self
            .session
            .participants(&reference, teams_cursor(cursor)?, &ctx())
            .await
            .map_err(map_error)?;
        Ok(Page {
            items: page
                .items
                .into_iter()
                .map(|p| Participant {
                    id: UserId::new(p.user.as_str()),
                    display_name: p.display_name,
                    role: None,
                    is_self: p.is_self,
                })
                .collect(),
            next: next(page.next),
        })
    }

    async fn messages(
        &self,
        conversation: &ConversationId,
        cursor: Option<&Cursor>,
    ) -> Result<Page<Message>> {
        let reference = self.reference(conversation)?;
        let page = self
            .session
            .history(&reference, teams_cursor(cursor)?, &ctx())
            .await
            .map_err(map_error)?;
        let me = self.session.account().user.as_str().to_owned();
        Ok(Page {
            items: page
                .items
                .into_iter()
                .map(|m| to_message(m, conversation, &me))
                .collect(),
            next: next(page.next),
        })
    }

    /// Chats and channels. A thread id, or `reply_to` on a channel, replies
    /// under that root post. IC3 clients in chats: `reply_to` quotes that
    /// message, mentions are linked, and image attachments (PNG, JPEG, GIF,
    /// WebP; up to 10 of 10 MB) are shown inline. Other files are unsupported.
    async fn send(&self, conversation: &ConversationId, draft: Draft) -> Result<MessageId> {
        let body = body(&draft)?;
        let target = decode(conversation)?;
        if let Target::Chat(chat) = &target {
            if self.ic3_writes() {
                return self.send_ic3_chat(conversation, chat, body, &draft).await;
            }
        }
        if !draft.attachments.is_empty() {
            return Err(MessagingError::new(ErrorCode::Unsupported));
        }
        let root = match (&target, &draft.reply_to) {
            (
                Target::Replies {
                    team,
                    channel,
                    root,
                },
                _,
            ) => Some((
                Target::Channel {
                    team: team.clone(),
                    channel: channel.clone(),
                },
                root.clone(),
            )),
            (Target::Channel { .. }, Some(reply_to)) => Some((
                target.clone(),
                TeamsMessageId::new(reply_to.as_str()).map_err(|_| invalid())?,
            )),
            (Target::Chat(_), Some(_)) => return Err(MessagingError::new(ErrorCode::Unsupported)),
            _ => None,
        };
        let sent = match root {
            Some((channel, root)) => {
                let channel = self
                    .session
                    .conversation(self.backend, channel)
                    .map_err(map_error)?;
                let parent = self
                    .session
                    .message_ref(&channel, root)
                    .map_err(map_error)?;
                self.session.reply(&parent, body, &ctx()).await
            }
            None => {
                let destination = match target {
                    Target::Chat(chat) => Destination::Chat(chat),
                    Target::Channel { team, channel } => Destination::Channel { team, channel },
                    Target::Replies { .. } => unreachable!("handled as a reply"),
                };
                self.session.send(destination, body, &ctx()).await
            }
        };
        sent.map(|m| MessageId::new(m.id().as_str()))
            .map_err(map_error)
    }

    /// IC3 clients: inline images from chat messages, by the attachment id
    /// [`to_message`] set. Files are opened by link instead.
    async fn download_attachment(
        &self,
        _conversation: &ConversationId,
        _message: &MessageId,
        attachment: &str,
        max_bytes: usize,
    ) -> Result<Vec<u8>> {
        if self.session.enabled(Backend::Ic3).is_err() {
            return Err(MessagingError::new(ErrorCode::Unsupported));
        }
        let (host, object) =
            crate::content::AttachmentRef::parse_download_id(attachment).ok_or_else(invalid)?;
        self.session
            .ic3_download_image(object, host, max_bytes, &ctx())
            .await
            .map_err(map_error)
    }

    /// Chats only, through IC3: moves the read position up to `up_to`.
    async fn mark_read(&self, conversation: &ConversationId, up_to: &MessageId) -> Result<()> {
        let Target::Chat(chat) = decode(conversation)? else {
            return Err(MessagingError::new(ErrorCode::Unsupported));
        };
        let up_to = TeamsMessageId::new(up_to.as_str()).map_err(|_| invalid())?;
        self.session
            .ic3_mark_read(&chat, &up_to, &ctx())
            .await
            .map_err(map_error)
    }

    /// IC3 clients: any reaction key on chat messages. Channels: only
    /// `"like"`. `None` is unsupported: Teams keeps several reactions per
    /// person, so use [`MessagingClient::remove_reaction`].
    async fn react(
        &self,
        conversation: &ConversationId,
        message: &MessageId,
        key: Option<&str>,
    ) -> Result<()> {
        let Some(key) = key else {
            return Err(MessagingError::new(ErrorCode::Unsupported));
        };
        if let Target::Chat(_) = decode(conversation)? {
            let chat = self.ic3_chat(conversation)?;
            let reaction = ReactionKey::new(key).map_err(|_| invalid())?;
            let id = TeamsMessageId::new(message.as_str()).map_err(|_| invalid())?;
            return self
                .session
                .ic3_set_reaction(&chat, &id, &reaction, &ctx())
                .await
                .map_err(map_error);
        }
        if key != "like" {
            return Err(MessagingError::new(ErrorCode::Unsupported));
        }
        let reference = self.reference(conversation)?;
        let id = TeamsMessageId::new(message.as_str()).map_err(|_| invalid())?;
        let message = self
            .session
            .message_ref(&reference, id)
            .map_err(map_error)?;
        self.session.like(&message, &ctx()).await.map_err(map_error)
    }

    /// IC3 clients, chats only.
    async fn remove_reaction(
        &self,
        conversation: &ConversationId,
        message: &MessageId,
        key: &str,
    ) -> Result<()> {
        let chat = self.ic3_chat(conversation)?;
        let reaction = ReactionKey::new(key).map_err(|_| invalid())?;
        let id = TeamsMessageId::new(message.as_str()).map_err(|_| invalid())?;
        self.session
            .ic3_remove_reaction(&chat, &id, &reaction, &ctx())
            .await
            .map_err(map_error)
    }

    /// IC3 clients, chats only; the account's own messages.
    async fn edit(
        &self,
        conversation: &ConversationId,
        message: &MessageId,
        draft: Draft,
    ) -> Result<()> {
        let chat = self.ic3_chat(conversation)?;
        if draft.reply_to.is_some() || !draft.attachments.is_empty() {
            return Err(MessagingError::new(ErrorCode::Unsupported));
        }
        let body = body(&draft)?;
        let id = TeamsMessageId::new(message.as_str()).map_err(|_| invalid())?;
        self.session
            .ic3_edit(&chat, &id, body, &ctx())
            .await
            .map_err(map_error)
    }

    /// IC3 clients, chats only; the account's own messages.
    async fn delete(&self, conversation: &ConversationId, message: &MessageId) -> Result<()> {
        let chat = self.ic3_chat(conversation)?;
        let id = TeamsMessageId::new(message.as_str()).map_err(|_| invalid())?;
        self.session
            .ic3_delete(&chat, &id, &ctx())
            .await
            .map_err(map_error)
    }

    /// IC3 clients, chats only.
    async fn set_typing(&self, conversation: &ConversationId) -> Result<()> {
        let chat = self.ic3_chat(conversation)?;
        self.session
            .ic3_typing(&chat, &ctx())
            .await
            .map_err(map_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn change_hints_become_conversation_events() {
        let hint = ChangeHint::Changed {
            conversation: ChatId::new("19:a@thread.v2").unwrap(),
            root: Some(TeamsMessageId::new("5").unwrap()),
        };
        match hint_event(hint, "me") {
            Event::ConversationChanged {
                conversation,
                thread,
            } => {
                assert_eq!(
                    decode(&conversation).unwrap(),
                    Target::Chat(ChatId::new("19:a@thread.v2").unwrap())
                );
                assert_eq!(thread.unwrap().as_str(), "5");
            }
            _ => panic!("expected a change"),
        }
        assert!(matches!(
            hint_event(ChangeHint::Reconcile(TeamsReconcile::Gap), "me"),
            Event::Reconcile(ReconcileReason::Gap)
        ));
        let chat = ChatId::new("19:a@thread.v2").unwrap();
        match hint_event(
            ChangeHint::Deleted {
                conversation: chat.clone(),
                message: TeamsMessageId::new("7").unwrap(),
            },
            "me",
        ) {
            Event::MessageDeleted {
                conversation,
                message,
            } => {
                assert_eq!(decode(&conversation).unwrap(), Target::Chat(chat.clone()));
                assert_eq!(message.as_str(), "7");
            }
            _ => panic!("expected a deletion"),
        }
        match hint_event(
            ChangeHint::Typing {
                conversation: chat.clone(),
                user: TeamsUserId::new("other").unwrap(),
            },
            "me",
        ) {
            Event::Typing { conversation, user } => {
                assert_eq!(decode(&conversation).unwrap(), Target::Chat(chat));
                assert_eq!(user.as_str(), "other");
            }
            _ => panic!("expected typing"),
        }
    }

    #[test]
    fn errors_keep_delivery_and_retry_hints() {
        let mut error = TeamsError::new(TeamsCode::RateLimited);
        error.retry_after = Some(Duration::from_secs(2));
        let mapped = map_error(error);
        assert_eq!(mapped.code, ErrorCode::RateLimited);
        assert!(mapped.retryable);
        assert_eq!(mapped.retry_after_ms, Some(2000));
        let mut unknown = TeamsError::new(TeamsCode::Timeout);
        unknown.delivery = TeamsDelivery::Unknown;
        let mapped = map_error(unknown);
        assert_eq!(mapped.delivery, Delivery::Unknown);
        assert!(!mapped.retryable);
    }
}
