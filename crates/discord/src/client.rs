use crate::api::Api;
use crate::wire::{
    self, channel_type, message_type, route, routes, snowflake_time, Channel, Guild,
};
use crate::{live, text};
use messaging_core::{
    async_trait, Account, Attachment, AttachmentKind, Author, Body, Capabilities, Conversation,
    ConversationId, ConversationKind, Cursor, Draft, ErrorCode, EventStream, Mention, Message,
    MessageId, MessagingClient, MessagingError, Page, Reaction, Result, UserId,
};
use messaging_http::{multipart, Method};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

const PAGE: usize = 100;
const GUILD_PAGE: usize = 200;
/// Discord's limit for one message, counted after escaping.
const MAX_TEXT_CHARS: usize = 2000;
const MAX_FILES: usize = 10;
/// Discord's limit for one request.
const MAX_REQUEST_BYTES: usize = 25 * 1024 * 1024;

pub struct DiscordOptions {
    /// The bot token from the developer portal, without a `Bot ` prefix.
    pub token: String,
    /// Ask for the text of messages in servers. The app must have the Message
    /// Content intent switched on, or Discord refuses live events altogether.
    /// Without it, text arrives only in direct messages, in messages that
    /// mention the bot, and in its own.
    pub message_content: bool,
    /// `https://discord.com/api/v10`. A mock server may use `http` on loopback.
    pub base_url: String,
    /// Discord asks for the form `DiscordBot (<url>, <version>)`; an app should
    /// put its own address here.
    pub user_agent: String,
    /// Bounds the live event buffer; overflow becomes `Reconcile(Overflow)`.
    pub event_capacity: usize,
}

impl DiscordOptions {
    pub fn new(token: impl Into<String>) -> Self {
        Self {
            token: token.into(),
            message_content: true,
            base_url: "https://discord.com/api/v10".into(),
            user_agent: concat!("DiscordBot (messaging-sdk, ", env!("CARGO_PKG_VERSION"), ")")
                .into(),
            event_capacity: 256,
        }
    }
}

/// A Discord bot account. Conversation ids are channel ids; a thread is a
/// channel of its own.
pub struct DiscordClient {
    inner: Arc<Inner>,
    event_capacity: usize,
}

pub(crate) struct Inner {
    pub api: Api,
    pub message_content: bool,
    account: Account,
    /// Direct messages seen so far: Discord has no list of them for bots.
    direct: Mutex<BTreeMap<String, Channel>>,
}

impl DiscordClient {
    /// Checks the token and learns which bot it is.
    pub async fn connect(options: DiscordOptions) -> Result<Self> {
        let api = Api::new(&options.base_url, options.token, options.user_agent)?;
        let me: wire::User = api.get(routes::ME).await?;
        let account = Account {
            provider: "discord",
            display_name: Some(text::name(&me).to_owned()),
            id: UserId::new(me.id),
        };
        let inner = Inner {
            api,
            account,
            message_content: options.message_content,
            direct: Mutex::default(),
        };
        Ok(Self { inner: Arc::new(inner), event_capacity: options.event_capacity })
    }

    /// The direct message with one person, opened if needed. Discord limits
    /// how many a bot may open, so use it when someone asks for it.
    pub async fn open_direct(&self, user: &UserId) -> Result<ConversationId> {
        let body = wire::CreateDirect { recipient_id: snowflake(user.as_str())?.into() };
        let channel: Channel =
            self.inner.api.write(Method::POST, routes::MY_CHANNELS, &body).await?;
        let id = ConversationId::new(channel.id.clone());
        self.inner.remember_direct(channel);
        Ok(id)
    }

    fn target(&self, conversation: &ConversationId, message: &MessageId) -> Result<String> {
        let ids = [snowflake(conversation.as_str())?, snowflake(message.as_str())?];
        Ok(route(routes::MESSAGE, &ids))
    }

    fn reaction(
        &self,
        conversation: &ConversationId,
        message: &MessageId,
        key: &str,
    ) -> Result<String> {
        if key.is_empty() || key.len() > 100 {
            return Err(invalid());
        }
        let ids = [snowflake(conversation.as_str())?, snowflake(message.as_str())?, key];
        Ok(route(routes::MY_REACTION, &ids))
    }

    async fn guilds(&self, after: Option<&str>) -> Result<Vec<Guild>> {
        let mut path = format!("{}?limit={GUILD_PAGE}", routes::MY_GUILDS);
        if let Some(after) = after {
            path.push_str(&format!("&after={after}"));
        }
        self.inner.api.get(&path).await
    }

    async fn guild_channels(&self, guild: &Guild) -> Result<Vec<Conversation>> {
        let api = &self.inner.api;
        let id = [guild.id.as_str()];
        let mut channels: Vec<Channel> = api.get(&route(routes::GUILD_CHANNELS, &id)).await?;
        let active: wire::Threads = api.get(&route(routes::ACTIVE_THREADS, &id)).await?;
        channels.extend(active.threads);
        Ok(channels.into_iter().filter_map(|c| conversation(c, Some(guild))).collect())
    }
}

impl Inner {
    fn direct(&self) -> MutexGuard<'_, BTreeMap<String, Channel>> {
        self.direct.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn remember_direct(&self, channel: Channel) {
        let mut direct = self.direct();
        if direct.len() < 10_000 || direct.contains_key(&channel.id) {
            direct.insert(channel.id.clone(), channel);
        }
    }

    pub fn me(&self) -> &str {
        self.account.id.as_str()
    }

    pub fn message(&self, message: wire::Message) -> Message {
        let mut out = Message::new(message.id, message.channel_id);
        out.from_self = message.author.id == self.me();
        out.author_name = Some(text::name(&message.author).to_owned());
        out.author = Some(match message.webhook_id {
            Some(webhook) => Author::App(webhook),
            None => Author::User(message.author.id.into()),
        });
        out.sent_at = Some(message.timestamp);
        out.edited_at = message.edited_timestamp;
        out.body = Body::text(text::plain(&message.content, &message.mentions));
        out.mentions = Some(
            message
                .mentions
                .iter()
                .map(|u| Mention {
                    user: u.id.as_str().into(),
                    display_name: text::name(u).to_owned(),
                })
                .collect(),
        );
        out.reply_to = message
            .message_reference
            .filter(|_| message.kind == message_type::REPLY)
            .and_then(|r| r.message_id)
            .map(MessageId::new);
        out.attachments = message.attachments.into_iter().map(attachment).collect();
        out.reactions = Some(
            message
                .reactions
                .into_iter()
                .map(|r| Reaction {
                    key: emoji_key(&r.emoji),
                    // Discord only says whether this account is among them.
                    users: r.me.then(|| self.account.id.clone()).into_iter().collect(),
                })
                .collect(),
        );
        out
    }
}

fn invalid() -> MessagingError {
    MessagingError::new(ErrorCode::Invalid)
}

fn unsupported() -> MessagingError {
    MessagingError::new(ErrorCode::Unsupported)
}

fn snowflake(id: &str) -> Result<&str> {
    if (1..=20).contains(&id.len()) && id.chars().all(|c| c.is_ascii_digit()) {
        Ok(id)
    } else {
        Err(invalid())
    }
}

/// Messages people and apps write, not notices such as joins and pins.
pub(crate) fn is_content(message: &wire::Message) -> bool {
    use message_type::*;
    matches!(message.kind, DEFAULT | REPLY | SLASH_COMMAND | MENU_COMMAND)
}

/// The emoji itself, or `name:id` for a server's own.
pub(crate) fn emoji_key(emoji: &wire::Emoji) -> String {
    let name = emoji.name.as_deref().unwrap_or("_");
    match &emoji.id {
        Some(id) => format!("{name}:{id}"),
        None => name.to_owned(),
    }
}

fn attachment(file: wire::Attachment) -> Attachment {
    let mime = file.content_type.as_deref().unwrap_or_default();
    Attachment {
        kind: match mime.split('/').next().unwrap_or_default() {
            "image" => AttachmentKind::Image,
            "video" => AttachmentKind::Video,
            "audio" => AttachmentKind::Audio,
            _ => AttachmentKind::File,
        },
        id: Some(file.id),
        name: Some(file.filename),
        size: Some(file.size),
        link: Some(file.url).filter(|url| url.starts_with("https://")),
        mime_type: file.content_type,
        source: None,
    }
}

fn conversation(channel: Channel, guild: Option<&Guild>) -> Option<Conversation> {
    use channel_type::*;
    let kind = match channel.kind {
        TEXT | ANNOUNCEMENT => ConversationKind::Channel,
        ANNOUNCEMENT_THREAD | PUBLIC_THREAD | PRIVATE_THREAD => ConversationKind::Thread,
        DIRECT => ConversationKind::Direct,
        GROUP => ConversationKind::Group,
        // Voice channels, categories and forums hold no messages of their own.
        _ => return None,
    };
    let mut out = Conversation::new(channel.id, kind);
    out.title = match (channel.name, guild) {
        (Some(name), Some(guild)) => Some(format!("{} / {name}", guild.name)),
        (Some(name), None) => Some(name),
        (None, _) => {
            let people: Vec<_> = channel.recipients.iter().map(text::name).collect();
            (!people.is_empty()).then(|| people.join(", "))
        }
    };
    out.last_activity = channel.last_message_id.as_deref().and_then(snowflake_time);
    Some(out)
}

struct Before(String);

/// Servers still to list, and where the next page of servers starts.
struct Servers {
    left: Vec<Guild>,
    after: Option<String>,
}

#[async_trait]
impl MessagingClient for DiscordClient {
    fn account(&self) -> Account {
        self.inner.account.clone()
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            conversations: true,
            history: true,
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

    /// Gateway events. Needs a Tokio runtime; each call opens its own
    /// connection, closed when the stream is dropped.
    fn events(&self) -> Result<EventStream> {
        let runtime = tokio::runtime::Handle::try_current()
            .map_err(|_| MessagingError::new(ErrorCode::Configuration))?;
        let (sender, stream) = EventStream::channel(self.event_capacity);
        runtime.spawn(live::run(self.inner.clone(), sender));
        Ok(stream)
    }

    /// Text channels and active threads, one server per page, after the direct
    /// messages this client has seen. A page can be empty.
    async fn conversations(&self, cursor: Option<&Cursor>) -> Result<Page<Conversation>> {
        let (mut left, mut after) = match cursor {
            None => {
                let direct: Vec<_> = self.inner.direct().values().cloned().collect();
                let start = Servers { left: vec![], after: Some("0".into()) };
                return Ok(Page {
                    items: direct.into_iter().filter_map(|c| conversation(c, None)).collect(),
                    next: Some(Cursor::wrap(start)),
                });
            }
            Some(cursor) => {
                let servers = cursor.get::<Servers>()?;
                (servers.left.clone(), servers.after.clone())
            }
        };
        if left.is_empty() {
            if let Some(from) = after.take() {
                left = self.guilds(Some(&from)).await?;
                after = (left.len() == GUILD_PAGE).then(|| left[GUILD_PAGE - 1].id.clone());
            }
        }
        if left.is_empty() {
            return Ok(Page::last(vec![]));
        }
        let guild = left.remove(0);
        let items = self.guild_channels(&guild).await?;
        let more = !left.is_empty() || after.is_some();
        Ok(Page { items, next: more.then(|| Cursor::wrap(Servers { left, after })) })
    }

    /// `reactions` name this account at most: Discord's history does not list
    /// who else reacted.
    async fn messages(
        &self,
        conversation: &ConversationId,
        cursor: Option<&Cursor>,
    ) -> Result<Page<Message>> {
        let channel = snowflake(conversation.as_str())?;
        let mut path = format!("{}?limit={PAGE}", route(routes::MESSAGES, &[channel]));
        if let Some(cursor) = cursor {
            path.push_str(&format!("&before={}", cursor.get::<Before>()?.0));
        }
        let page: Vec<wire::Message> = self.inner.api.get(&path).await?;
        let next = (page.len() == PAGE).then(|| Cursor::wrap(Before(page[PAGE - 1].id.clone())));
        let items = page.into_iter().filter(is_content).map(|m| self.inner.message(m)).collect();
        Ok(Page { items, next })
    }

    /// Text is sent literally, up to 2000 characters. `reply_to` quotes that
    /// message and notifies its author. Only people in `mentions` are
    /// notified, whatever the text says.
    async fn send(&self, conversation: &ConversationId, draft: Draft) -> Result<MessageId> {
        let channel = snowflake(conversation.as_str())?;
        let (content, users) = content(&draft)?;
        if content.is_empty() && draft.attachments.is_empty() {
            return Err(invalid());
        }
        let size: usize = draft.attachments.iter().map(|a| a.bytes.len()).sum();
        if draft.attachments.len() > MAX_FILES || size > MAX_REQUEST_BYTES {
            return Err(MessagingError::new(ErrorCode::SizeLimit));
        }
        let message_reference = match &draft.reply_to {
            Some(message) => Some(wire::MessageReference {
                message_id: Some(snowflake(message.as_str())?.into()),
                fail_if_not_exists: Some(true),
            }),
            None => None,
        };
        let mut body = wire::CreateMessage {
            content,
            allowed_mentions: wire::AllowedMentions {
                parse: vec![],
                users,
                replied_user: draft.reply_to.is_some(),
            },
            message_reference,
            attachments: vec![],
        };
        let path = route(routes::MESSAGES, &[channel]);
        let api = &self.inner.api;
        let sent: wire::Message = if draft.attachments.is_empty() {
            api.write(Method::POST, &path, &body).await?
        } else {
            let mut form = multipart::Form::new();
            for (id, file) in draft.attachments.into_iter().enumerate() {
                let filename = file.filename;
                body.attachments
                    .push(wire::NewAttachment { id: id as u32, filename: filename.clone() });
                let part = multipart::Part::bytes(file.bytes)
                    .file_name(filename)
                    .mime_str(&file.mime_type)
                    .map_err(|_| invalid())?;
                form = form.part(format!("files[{id}]"), part);
            }
            let payload = serde_json::to_string(&body).map_err(|_| invalid())?;
            api.upload(&path, form.text("payload_json", payload)).await?
        };
        Ok(MessageId::new(sent.id))
    }

    /// The bot's own messages.
    async fn edit(
        &self,
        conversation: &ConversationId,
        message: &MessageId,
        draft: Draft,
    ) -> Result<()> {
        let path = self.target(conversation, message)?;
        if draft.reply_to.is_some() || !draft.attachments.is_empty() {
            return Err(unsupported());
        }
        let (content, users) = content(&draft)?;
        if content.is_empty() {
            return Err(invalid());
        }
        let allowed_mentions = wire::AllowedMentions { users, ..wire::AllowedMentions::default() };
        let body = wire::EditMessage { content, allowed_mentions };
        let _: wire::Message = self.inner.api.write(Method::PATCH, &path, &body).await?;
        Ok(())
    }

    async fn delete(&self, conversation: &ConversationId, message: &MessageId) -> Result<()> {
        self.inner.api.act(Method::DELETE, &self.target(conversation, message)?).await
    }

    /// An emoji, or `name:id` for a server's own. `None` is unsupported: a
    /// bot can have several, so use [`MessagingClient::remove_reaction`].
    async fn react(
        &self,
        conversation: &ConversationId,
        message: &MessageId,
        key: Option<&str>,
    ) -> Result<()> {
        let path = self.reaction(conversation, message, key.ok_or_else(unsupported)?)?;
        self.inner.api.act(Method::PUT, &path).await
    }

    async fn remove_reaction(
        &self,
        conversation: &ConversationId,
        message: &MessageId,
        key: &str,
    ) -> Result<()> {
        self.inner.api.act(Method::DELETE, &self.reaction(conversation, message, key)?).await
    }

    /// Shows for ten seconds or until the bot writes.
    async fn set_typing(&self, conversation: &ConversationId) -> Result<()> {
        let path = route(routes::TYPING, &[snowflake(conversation.as_str())?]);
        self.inner.api.act(Method::POST, &path).await
    }

    async fn download_attachment(
        &self,
        conversation: &ConversationId,
        message: &MessageId,
        attachment: &str,
        max_bytes: usize,
    ) -> Result<Vec<u8>> {
        // Links expire, so read a fresh one from the message.
        let path = self.target(conversation, message)?;
        let message: wire::Message = self.inner.api.get(&path).await?;
        let file = message
            .attachments
            .into_iter()
            .find(|a| a.id == attachment)
            .ok_or_else(|| MessagingError::new(ErrorCode::NotFound))?;
        if file.size > max_bytes as u64 {
            return Err(MessagingError::new(ErrorCode::SizeLimit));
        }
        self.inner.api.download(&file.url, max_bytes).await
    }
}

/// The escaped text and who may be notified.
fn content(draft: &Draft) -> Result<(String, Vec<String>)> {
    if draft.html {
        return Err(unsupported());
    }
    let users = draft
        .mentions
        .iter()
        .map(|m| snowflake(m.user.as_str()).map(ToOwned::to_owned))
        .collect::<Result<Vec<_>>>()?;
    let content = text::compose(draft);
    if content.chars().count() > MAX_TEXT_CHARS || users.len() > 100 {
        return Err(MessagingError::new(ErrorCode::SizeLimit));
    }
    Ok((content, users))
}
