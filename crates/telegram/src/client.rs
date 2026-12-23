use crate::api::{Api, Failure};
use crate::wire::{self, ReactionType};
use crate::{live, text};
use messaging_core::{
    async_trait, Account, Attachment, AttachmentKind, Author, Body, Capabilities, Conversation,
    ConversationId, ConversationKind, Draft, ErrorCode, EventStream, Message, MessageId,
    MessagingClient, MessagingError, OutboundAttachment, Result, UserId,
};
use messaging_http::multipart;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

/// Limits for text alone and for text beside a file, in UTF-16 units.
const MAX_TEXT: usize = 4096;
const MAX_CAPTION: usize = 1024;
const MAX_FILES: usize = 10;
const MAX_UPLOAD_BYTES: usize = 50 * 1024 * 1024;
/// Marks a reaction key that is a custom emoji's id, not a character.
const CUSTOM: &str = "custom_emoji:";

pub struct TelegramOptions {
    /// The bot token from BotFather.
    pub token: String,
    /// `https://api.telegram.org`, or a self-hosted Bot API server. A mock
    /// server may use `http` on loopback.
    pub base_url: String,
    /// Bounds the live event buffer. When it is full, reading waits: Telegram
    /// keeps what was not read for 24 hours.
    pub event_capacity: usize,
}

impl TelegramOptions {
    pub fn new(token: impl Into<String>) -> Self {
        Self {
            token: token.into(),
            base_url: "https://api.telegram.org".into(),
            event_capacity: 256,
        }
    }
}

/// A Telegram bot account. A conversation id is a chat id, or
/// `<chat id>/<topic id>` for a topic in a forum group.
pub struct TelegramClient {
    inner: Arc<Inner>,
    event_capacity: usize,
}

pub(crate) struct Inner {
    pub api: Api,
    me: wire::User,
    /// Set while a stream is reading: Telegram allows one reader per bot.
    pub reading: AtomicBool,
    /// The first update not handed to a stream yet.
    pub offset: AtomicI64,
    /// Conversations already described to the app.
    pub known: Mutex<HashSet<String>>,
}

impl TelegramClient {
    /// Checks the token and learns which bot it is.
    pub async fn connect(options: TelegramOptions) -> Result<Self> {
        let api = Api::new(&options.base_url, options.token)?;
        let me = api.call(&wire::GetMe {}).await.map_err(|failure| match failure.status {
            // Telegram's answer to a token that belongs to no bot.
            404 => MessagingError::new(ErrorCode::Authentication),
            _ => failure.error,
        })?;
        let inner = Inner {
            api,
            me,
            reading: AtomicBool::new(false),
            offset: AtomicI64::new(0),
            known: Mutex::default(),
        };
        Ok(Self { inner: Arc::new(inner), event_capacity: options.event_capacity })
    }

    async fn send_files(
        &self,
        chat: Target,
        caption: String,
        caption_entities: Vec<wire::Entity>,
        reply_parameters: Option<wire::ReplyParameters>,
        attachments: Vec<OutboundAttachment>,
    ) -> Result<wire::Message> {
        let size: usize = attachments.iter().map(|a| a.bytes.len()).sum();
        if attachments.len() > MAX_FILES
            || size > MAX_UPLOAD_BYTES
            || caption.encode_utf16().count() > MAX_CAPTION
        {
            return Err(MessagingError::new(ErrorCode::SizeLimit));
        }
        let count = attachments.len();
        let mut files = vec![];
        for (n, file) in attachments.into_iter().enumerate() {
            let part = multipart::Part::bytes(file.bytes)
                .file_name(file.filename)
                .mime_str(&file.mime_type)
                .map_err(|_| invalid())?;
            files.push((format!("file{n}"), part));
        }
        let api = &self.inner.api;
        if count == 1 {
            let request = wire::SendDocument {
                chat_id: chat.id,
                message_thread_id: chat.topic,
                document: "attach://file0".into(),
                caption,
                caption_entities,
                reply_parameters,
            };
            return Ok(api.upload(&request, files).await?);
        }
        let mut text = Some((caption, caption_entities));
        let media = (0..count)
            .map(|n| {
                let (caption, caption_entities) = text.take().unwrap_or_default();
                wire::InputMedia::Document {
                    media: format!("attach://file{n}"),
                    caption,
                    caption_entities,
                }
            })
            .collect();
        let request = wire::SendMediaGroup {
            chat_id: chat.id,
            message_thread_id: chat.topic,
            media,
            reply_parameters,
        };
        let sent = api.upload(&request, files).await?;
        sent.into_iter().next().ok_or_else(|| MessagingError::unknown(ErrorCode::Protocol))
    }

    async fn set_reaction(
        &self,
        conversation: &ConversationId,
        message: &MessageId,
        reaction: Vec<ReactionType>,
    ) -> Result<()> {
        let request = wire::SetMessageReaction {
            chat_id: target(conversation)?.id,
            message_id: message_id(message)?,
            reaction,
        };
        self.inner.api.call(&request).await?;
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct Target {
    id: i64,
    topic: Option<i64>,
}

fn invalid() -> MessagingError {
    MessagingError::new(ErrorCode::Invalid)
}

fn target(conversation: &ConversationId) -> Result<Target> {
    let (id, topic) = match conversation.as_str().split_once('/') {
        Some((id, topic)) => (id, Some(positive(topic)?)),
        None => (conversation.as_str(), None),
    };
    let id = id.parse().ok().filter(|id| *id != 0).ok_or_else(invalid)?;
    Ok(Target { id, topic })
}

fn message_id(message: &MessageId) -> Result<i64> {
    positive(message.as_str())
}

fn positive(id: &str) -> Result<i64> {
    id.parse().ok().filter(|id| *id > 0).ok_or_else(invalid)
}

pub(crate) fn reaction_key(reaction: &ReactionType) -> Option<String> {
    match reaction {
        ReactionType::Emoji { emoji } => Some(emoji.clone()),
        ReactionType::CustomEmoji { custom_emoji_id } => Some(format!("{CUSTOM}{custom_emoji_id}")),
        ReactionType::Paid => Some("⭐".into()),
        ReactionType::Unknown => None,
    }
}

fn reaction(key: &str) -> ReactionType {
    match key.strip_prefix(CUSTOM) {
        Some(id) => ReactionType::CustomEmoji { custom_emoji_id: id.into() },
        // Telegram lists emoji without the "show in colour" mark.
        None => ReactionType::Emoji { emoji: key.replace('\u{fe0f}', "") },
    }
}

fn conversation_id(message: &wire::Message) -> String {
    match message.message_thread_id.filter(|_| message.is_topic_message) {
        Some(topic) => format!("{}/{topic}", message.chat.id),
        None => message.chat.id.to_string(),
    }
}

fn attachments(message: &mut wire::Message) -> Vec<Attachment> {
    use AttachmentKind::*;
    let photo = message.photo.pop().map(|mut photo| {
        photo.mime_type = Some("image/jpeg".into());
        photo
    });
    let document_kind = match message.document.as_ref().and_then(|d| d.mime_type.as_deref()) {
        Some(mime) if mime.starts_with("image/") => Image,
        Some(mime) if mime.starts_with("video/") => Video,
        Some(mime) if mime.starts_with("audio/") => Audio,
        _ => File,
    };
    let files = [
        (Image, photo),
        (document_kind, message.document.take()),
        (Video, message.video.take()),
        (Video, message.video_note.take()),
        (Audio, message.audio.take()),
        (Audio, message.voice.take()),
        (Image, message.sticker.take()),
    ];
    files
        .into_iter()
        .filter_map(|(kind, file)| Some((kind, file?)))
        .map(|(kind, file)| Attachment {
            kind,
            id: Some(file.file_id),
            name: file.file_name,
            mime_type: file.mime_type,
            size: file.file_size,
            link: None,
            source: None,
        })
        .collect()
}

impl Inner {
    /// `None` for notices such as someone joining, which hold neither text
    /// nor a file.
    pub fn message(&self, mut message: wire::Message) -> Option<Message> {
        let (body, entities) = match (message.text.take(), message.caption.take()) {
            (Some(text), _) => (text, std::mem::take(&mut message.entities)),
            (None, Some(caption)) => (caption, std::mem::take(&mut message.caption_entities)),
            (None, None) => (String::new(), vec![]),
        };
        let attachments = attachments(&mut message);
        if body.is_empty() && attachments.is_empty() {
            return None;
        }
        let mut out = Message::new(message.message_id.to_string(), conversation_id(&message));
        out.body = Body::text(text::plain(&body, &entities));
        out.mentions = Some(text::mentions(&body, &entities, &self.me));
        out.attachments = attachments;
        out.sent_at = chrono::DateTime::from_timestamp(message.date, 0);
        out.edited_at = message.edit_date.and_then(|at| chrono::DateTime::from_timestamp(at, 0));
        // An anonymous administrator also has a stand-in `from`.
        (out.author, out.author_name) = match (message.sender_chat, message.from) {
            (Some(chat), _) => (Some(Author::App(chat.id.to_string())), chat.title),
            (None, Some(user)) => {
                out.from_self = user.id == self.me.id;
                (Some(Author::User(user.id.to_string().into())), Some(text::name(&user)))
            }
            (None, None) => (None, None),
        };
        // In a topic, every message formally answers the one that opened it.
        let opener = message.message_thread_id.filter(|_| message.is_topic_message);
        out.reply_to = message
            .reply_to_message
            .filter(|parent| Some(parent.message_id) != opener)
            .map(|parent| MessageId::new(parent.message_id.to_string()));
        Some(out)
    }
}

pub(crate) fn conversation(message: &wire::Message) -> Conversation {
    let chat = &message.chat;
    let topic = message.is_topic_message && message.message_thread_id.is_some();
    let kind = match chat.kind.as_str() {
        _ if topic => ConversationKind::Thread,
        "private" => ConversationKind::Direct,
        "channel" => ConversationKind::Channel,
        _ => ConversationKind::Group,
    };
    let mut out = Conversation::new(conversation_id(message), kind);
    out.title = chat.title.clone().or_else(|| {
        let names: Vec<_> = [&chat.first_name, &chat.last_name].into_iter().flatten().collect();
        (!names.is_empty()).then(|| names.into_iter().cloned().collect::<Vec<_>>().join(" "))
    });
    out.last_activity = chrono::DateTime::from_timestamp(message.date, 0);
    out
}

/// The text to write and who it names.
fn content(draft: &Draft) -> Result<(String, Vec<wire::Entity>)> {
    if draft.html {
        return Err(MessagingError::new(ErrorCode::Unsupported));
    }
    let (text, entities) = text::compose(draft).ok_or_else(invalid)?;
    if text.encode_utf16().count() > MAX_TEXT {
        return Err(MessagingError::new(ErrorCode::SizeLimit));
    }
    Ok((text, entities))
}

/// Saving the same text again is fine.
fn unless_unchanged<T>(
    result: std::result::Result<T, Failure>,
) -> std::result::Result<(), Failure> {
    match result {
        Err(failure) if failure.description.contains("message is not modified") => Ok(()),
        other => other.map(drop),
    }
}

#[async_trait]
impl MessagingClient for TelegramClient {
    fn account(&self) -> Account {
        let me = &self.inner.me;
        Account {
            provider: "telegram",
            id: UserId::new(me.id.to_string()),
            display_name: Some(text::name(me)),
        }
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            send: true,
            mentions: true,
            reply: true,
            attachments_send: true,
            attachments_receive: true,
            download_attachments: true,
            edit: true,
            delete: true,
            react: true,
            typing: true,
            live_messages: true,
            ..Capabilities::default()
        }
    }

    /// Updates by long polling. Needs a Tokio runtime. One stream at a time,
    /// and no other program may read the same bot: Telegram gives each update
    /// to one reader. A bot with a webhook ends the stream at once.
    ///
    /// Each conversation comes as `ConversationUpdated` before its first
    /// message. People's reactions come only from groups and channels where
    /// the bot is an administrator, and from direct chats. Deletions never do.
    fn events(&self) -> Result<EventStream> {
        let runtime = tokio::runtime::Handle::try_current()
            .map_err(|_| MessagingError::new(ErrorCode::Configuration))?;
        if self.inner.reading.swap(true, Ordering::AcqRel) {
            return Err(MessagingError::new(ErrorCode::Rejected));
        }
        let (sender, stream) = EventStream::channel(self.event_capacity);
        runtime.spawn(live::run(self.inner.clone(), sender));
        Ok(stream)
    }

    /// Text is sent literally, but Telegram itself turns web addresses,
    /// `@usernames` and `/commands` in it into links. Files go as documents,
    /// so pictures are not recompressed; with several, each is a message of
    /// its own and the id is that of the first, which holds the text.
    /// Mentions reach only people Telegram lets the bot mention: those who
    /// wrote to it or share a group with it.
    async fn send(&self, conversation: &ConversationId, draft: Draft) -> Result<MessageId> {
        let chat = target(conversation)?;
        let (text, entities) = content(&draft)?;
        let reply_parameters = match &draft.reply_to {
            Some(message) => Some(wire::ReplyParameters { message_id: message_id(message)? }),
            None => None,
        };
        let sent = if !draft.attachments.is_empty() {
            self.send_files(chat, text, entities, reply_parameters, draft.attachments).await?
        } else if text.trim().is_empty() {
            return Err(invalid());
        } else {
            let request = wire::SendMessage {
                chat_id: chat.id,
                message_thread_id: chat.topic,
                text,
                entities,
                reply_parameters,
            };
            self.inner.api.call(&request).await?
        };
        Ok(MessageId::new(sent.message_id.to_string()))
    }

    /// The bot's own messages; files stay as they are.
    async fn edit(
        &self,
        conversation: &ConversationId,
        message: &MessageId,
        draft: Draft,
    ) -> Result<()> {
        let (chat_id, message_id) = (target(conversation)?.id, message_id(message)?);
        if draft.reply_to.is_some() || !draft.attachments.is_empty() {
            return Err(MessagingError::new(ErrorCode::Unsupported));
        }
        let (text, entities) = content(&draft)?;
        if text.trim().is_empty() {
            return Err(invalid());
        }
        let api = &self.inner.api;
        let request = wire::EditMessageText { chat_id, message_id, text, entities };
        match unless_unchanged(api.call(&request).await) {
            // Text beside a file is edited with another method.
            Err(failure) if failure.description.contains("no text in the message") => {
                let wire::EditMessageText { text, entities, .. } = request;
                let request = wire::EditMessageCaption {
                    chat_id,
                    message_id,
                    caption: text,
                    caption_entities: entities,
                };
                Ok(unless_unchanged(api.call(&request).await)?)
            }
            other => Ok(other?),
        }
    }

    /// Telegram allows this for 48 hours after sending.
    async fn delete(&self, conversation: &ConversationId, message: &MessageId) -> Result<()> {
        let request = wire::DeleteMessage {
            chat_id: target(conversation)?.id,
            message_id: message_id(message)?,
        };
        self.inner.api.call(&request).await?;
        Ok(())
    }

    /// One of the emoji Telegram allows, or `custom_emoji:<id>`. A bot has one
    /// reaction per message, so this replaces the last.
    async fn react(
        &self,
        conversation: &ConversationId,
        message: &MessageId,
        key: Option<&str>,
    ) -> Result<()> {
        if key.is_some_and(str::is_empty) {
            return Err(invalid());
        }
        self.set_reaction(conversation, message, key.map(reaction).into_iter().collect()).await
    }

    /// Clears the bot's one reaction, whichever it is.
    async fn remove_reaction(
        &self,
        conversation: &ConversationId,
        message: &MessageId,
        _key: &str,
    ) -> Result<()> {
        self.set_reaction(conversation, message, vec![]).await
    }

    /// Shows for five seconds or until the bot writes.
    async fn set_typing(&self, conversation: &ConversationId) -> Result<()> {
        let chat = target(conversation)?;
        let request = wire::SendChatAction {
            chat_id: chat.id,
            message_thread_id: chat.topic,
            action: "typing".into(),
        };
        self.inner.api.call(&request).await?;
        Ok(())
    }

    /// Up to 20 MB, Telegram's limit for bots.
    async fn download_attachment(
        &self,
        _conversation: &ConversationId,
        _message: &MessageId,
        attachment: &str,
        max_bytes: usize,
    ) -> Result<Vec<u8>> {
        let request = wire::GetFile { file_id: attachment.into() };
        let file = self.inner.api.call(&request).await?;
        if file.file_size.is_some_and(|size| size > max_bytes as u64) {
            return Err(MessagingError::new(ErrorCode::SizeLimit));
        }
        let path = file.file_path.ok_or_else(|| MessagingError::new(ErrorCode::NotFound))?;
        self.inner.api.download(&path, max_bytes).await
    }
}
