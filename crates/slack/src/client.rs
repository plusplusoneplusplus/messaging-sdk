use crate::api::Api;
use crate::wire::{self, Channel, ConversationsHistory, ConversationsReplies, File};
use crate::{emoji, live, text};
use chrono::{DateTime, Utc};
use messaging_core::{
    async_trait, Account, Attachment, AttachmentKind, Author, Availability, Body, Capabilities,
    Conversation, ConversationId, ConversationKind, Cursor, Draft, ErrorCode, EventStream, Message,
    MessageId, MessagingClient, MessagingError, OutboundAttachment, Page, Participant, Presence,
    Reaction, Result, UserId, Workspace,
};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

const PAGE: u32 = 100;
/// Slack returns threads oldest first, so a thread is read whole.
const THREAD_PAGES: usize = 20;
/// Slack cuts longer text.
const MAX_TEXT_CHARS: usize = 40_000;
const MAX_FILES: usize = 10;
const MAX_FILE_BYTES: usize = 100 * 1024 * 1024;
/// How long to wait for Slack to say which message an upload became.
const SHARE_CHECKS: usize = 20;
const SHARE_DELAY: Duration = Duration::from_millis(500);
const NAME_TIMEOUT: Duration = Duration::from_secs(5);
/// Unknown names looked up for one page of messages; the rest stay ids.
const NAME_LOOKUPS: usize = 20;
const MAX_CACHED: usize = 10_000;
/// Threads read for one page of a direct message.
const INLINE_THREADS: usize = 10;

pub struct SlackOptions {
    /// `xoxb-` acts as the app's bot, `xoxp-` as the person who installed it.
    pub token: String,
    /// `xapp-` with `connections:write`, for live events.
    pub app_token: Option<String>,
    /// `https://slack.com/api`. A mock server may use `http` on loopback.
    pub base_url: String,
    /// Bounds the live event buffer; overflow becomes `Reconcile(Overflow)`.
    pub event_capacity: usize,
}

impl SlackOptions {
    pub fn new(token: impl Into<String>) -> Self {
        Self {
            token: token.into(),
            app_token: None,
            base_url: "https://slack.com/api".into(),
            event_capacity: 256,
        }
    }
}

/// A signed-in Slack account. Conversation ids are Slack channel ids, or
/// `<channel>/<ts>` for one thread; message ids are Slack timestamps.
pub struct SlackClient {
    inner: Arc<Inner>,
    event_capacity: usize,
}

pub(crate) struct Inner {
    pub api: Api,
    account: Account,
    workspace: Workspace,
    cache: Mutex<Cache>,
    /// Slack splits events over all open sockets, so there can be only one.
    pub live: AtomicBool,
}

#[derive(Default)]
struct Cache {
    /// `None`: looked up without success.
    names: HashMap<String, Option<String>>,
    /// Which thread a message belongs to: `(channel, ts)` to the parent's ts.
    threads: HashMap<(String, String), String>,
    /// Group direct messages: their ids look like channels'.
    groups: HashSet<String>,
}

impl SlackClient {
    /// Checks the tokens and learns whose they are.
    pub async fn connect(options: SlackOptions) -> Result<Self> {
        let api = Api::new(&options.base_url, options.token, options.app_token)?;
        let me = api.call(&wire::AuthTest {}).await?;
        if api.has_app_token() {
            // Slack has no other check for this token. The address stays unused.
            api.call(&wire::AppsConnectionsOpen {}).await?;
        }
        let account =
            Account { provider: "slack", id: UserId::new(me.user_id), display_name: me.user };
        let workspace = Workspace { id: me.team_id, name: me.team };
        let inner = Inner {
            api,
            account,
            workspace,
            cache: Mutex::default(),
            live: AtomicBool::new(false),
        };
        Ok(Self { inner: Arc::new(inner), event_capacity: options.event_capacity })
    }

    /// The parent's ts for a reply. Slack wants the parent even when the
    /// draft answers a message inside a thread.
    async fn thread_root(&self, channel: &str, message: &MessageId) -> Result<String> {
        let ts = timestamp(message.as_str())?;
        let key = (channel.to_owned(), ts.to_owned());
        if let Some(root) = self.inner.cache().threads.get(&key) {
            return Ok(root.clone());
        }
        let request =
            ConversationsReplies { channel: channel.into(), ts: ts.into(), limit: 1, cursor: None };
        let found = self.inner.api.call(&request).await?.messages.into_iter().next();
        let root = found.and_then(|m| m.thread_ts).unwrap_or_else(|| ts.to_owned());
        self.inner.remember_thread(key, &root);
        Ok(root)
    }

    async fn send_files(
        &self,
        channel: &str,
        thread_ts: Option<String>,
        blocks: Vec<wire::Block>,
        files: Vec<OutboundAttachment>,
    ) -> Result<MessageId> {
        let api = &self.inner.api;
        let mut uploaded = vec![];
        for file in files {
            let request = wire::FilesGetUploadUrlExternal {
                filename: file.filename.clone(),
                length: file.bytes.len() as u64,
            };
            let target = api.call(&request).await?;
            api.upload(&target.upload_url, file.bytes).await?;
            uploaded.push(wire::UploadedFile { id: target.file_id, title: file.filename });
        }
        let first = uploaded[0].id.clone();
        let request = wire::FilesCompleteUploadExternal {
            files: json(&uploaded),
            channel_id: channel.into(),
            thread_ts,
            blocks: (!blocks.is_empty()).then(|| json(&blocks)),
        };
        let posted = api.call(&request).await?;
        let mut ts = posted.files.iter().find_map(|f| shared_ts(f, channel));
        // Posting happens in the background; the file then says where.
        for _ in 0..SHARE_CHECKS {
            if ts.is_some() {
                break;
            }
            tokio::time::sleep(SHARE_DELAY).await;
            let info = api.call(&wire::FilesInfo { file: first.clone() }).await;
            ts = info.ok().and_then(|reply| shared_ts(&reply.file, channel));
        }
        // It was accepted, so the caller must not send it again.
        ts.map(MessageId::new).ok_or_else(|| MessagingError::unknown(ErrorCode::Timeout))
    }

    /// Puts thread replies among a page of a chat's messages, by time.
    async fn add_replies(&self, target: &Target, messages: &mut Vec<wire::Message>) -> Result<()> {
        let started = |m: &&wire::Message| m.reply_count.is_some_and(|n| n > 0);
        let roots: Vec<_> =
            messages.iter().filter(started).take(INLINE_THREADS).map(|m| m.ts.clone()).collect();
        for root in roots {
            for reply in self.thread_messages(target, &root).await? {
                if messages.iter().all(|m| m.ts != reply.ts) {
                    messages.push(reply);
                }
            }
        }
        messages.sort_by_key(|m| std::cmp::Reverse(order(&m.ts)));
        Ok(())
    }

    async fn thread_messages(&self, target: &Target, root: &str) -> Result<Vec<wire::Message>> {
        let mut out = vec![];
        let mut cursor = None;
        for _ in 0..THREAD_PAGES {
            let request = ConversationsReplies {
                channel: target.channel.clone(),
                ts: root.into(),
                limit: 200,
                cursor,
            };
            let page = self.inner.api.call(&request).await?;
            out.extend(page.messages);
            if page.response_metadata.next_cursor.is_empty() {
                out.reverse();
                return Ok(out);
            }
            cursor = Some(page.response_metadata.next_cursor);
        }
        Err(MessagingError::new(ErrorCode::SizeLimit))
    }
}

impl Inner {
    fn cache(&self) -> MutexGuard<'_, Cache> {
        self.cache.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn remember_thread(&self, key: (String, String), root: &str) {
        let mut cache = self.cache();
        if cache.threads.len() >= MAX_CACHED {
            cache.threads.clear();
        }
        cache.threads.insert(key, root.to_owned());
    }

    /// A direct or group direct message, not a channel.
    fn is_chat(&self, channel: &str) -> bool {
        channel.starts_with('D') || self.cache().groups.contains(channel)
    }

    fn remember_groups(&self, channels: &[Channel]) {
        let groups = channels.iter().filter(|c| c.is_mpim).map(|c| c.id.clone());
        self.cache().groups.extend(groups);
    }

    /// Display names for these users, from the cache or Slack. Names are a
    /// nicety: without the `users:read` scope people show as their ids.
    pub async fn names(&self, ids: impl IntoIterator<Item = String>) -> HashMap<String, String> {
        let mut out = HashMap::new();
        let mut lookups = 0;
        for id in ids {
            if out.contains_key(&id) {
                continue;
            }
            let cached = self.cache().names.get(&id).cloned();
            let name = match cached {
                Some(name) => name,
                None if lookups < NAME_LOOKUPS => {
                    lookups += 1;
                    let request = wire::UsersInfo { user: id.clone() };
                    let call = tokio::time::timeout(NAME_TIMEOUT, self.api.call(&request));
                    let answer = call.await;
                    let name = match &answer {
                        Ok(Ok(reply)) => display_name(&reply.user),
                        _ => None,
                    };
                    let settled = match &answer {
                        Ok(Ok(_)) => true,
                        // These will not change on the next try.
                        Ok(Err(e)) => {
                            matches!(e.code, ErrorCode::Permission | ErrorCode::NotFound)
                        }
                        Err(_) => false,
                    };
                    if settled {
                        let mut cache = self.cache();
                        if cache.names.len() >= MAX_CACHED {
                            cache.names.clear();
                        }
                        cache.names.insert(id.clone(), name.clone());
                    } else {
                        lookups = NAME_LOOKUPS;
                    }
                    name
                }
                None => None,
            };
            if let Some(name) = name {
                out.insert(id, name);
            }
        }
        out
    }

    /// Slack messages as shared ones, in the same order. System notices (joins,
    /// topic changes) are left out.
    pub async fn messages(
        &self,
        channel: &str,
        conversation: &ConversationId,
        messages: Vec<wire::Message>,
    ) -> Vec<Message> {
        let messages: Vec<_> = messages.into_iter().filter(is_content).collect();
        let people = messages.iter().flat_map(|m| {
            m.user.iter().cloned().chain(text::mentioned(&m.text)).collect::<Vec<_>>()
        });
        let names = self.names(people.collect::<Vec<_>>()).await;
        messages.into_iter().map(|m| self.message(channel, conversation, m, &names)).collect()
    }

    fn message(
        &self,
        channel: &str,
        conversation: &ConversationId,
        message: wire::Message,
        names: &HashMap<String, String>,
    ) -> Message {
        let root = message.thread_ts.clone().unwrap_or_else(|| message.ts.clone());
        self.remember_thread((channel.to_owned(), message.ts.clone()), &root);
        let mut out = Message::new(message.ts.clone(), conversation.clone());
        out.from_self = message.user.as_deref() == Some(self.account.id.as_str());
        out.author_name =
            message.username.or_else(|| message.user.as_ref().and_then(|u| names.get(u).cloned()));
        out.author = match (message.user, message.bot_id) {
            (Some(user), _) => Some(Author::User(user.into())),
            (None, Some(bot)) => Some(Author::App(bot)),
            (None, None) => None,
        };
        out.sent_at = time(&message.ts);
        out.edited_at = message.edited.and_then(|e| time(&e.ts));
        let (text, mentions) = text::plain(&message.text, names);
        out.body = Body::text(text);
        out.mentions = Some(mentions);
        out.reply_to = (root != message.ts).then(|| MessageId::new(root));
        out.reply_to_author = message.parent_user_id.map(UserId::new);
        out.reply_count = message.reply_count;
        out.attachments = message.files.into_iter().map(attachment).collect();
        out.reactions = Some(
            message
                .reactions
                .into_iter()
                .map(|r| Reaction {
                    key: emoji::from_name(&r.name),
                    users: r.users.into_iter().map(UserId::new).collect(),
                })
                .collect(),
        );
        out
    }
}

/// A channel, or one thread in it.
struct Target {
    channel: String,
    thread: Option<String>,
}

fn invalid() -> MessagingError {
    MessagingError::new(ErrorCode::Invalid)
}

fn unsupported() -> MessagingError {
    MessagingError::new(ErrorCode::Unsupported)
}

/// Slack ids are upper-case letters and digits.
fn slack_id(id: &str) -> Result<&str> {
    let valid = |c: char| c.is_ascii_uppercase() || c.is_ascii_digit();
    if (2..=64).contains(&id.len()) && id.chars().all(valid) {
        Ok(id)
    } else {
        Err(invalid())
    }
}

fn timestamp(ts: &str) -> Result<&str> {
    let digits = |s: &str| !s.is_empty() && s.len() <= 20 && s.chars().all(|c| c.is_ascii_digit());
    match ts.split_once('.') {
        Some((seconds, fraction)) if digits(seconds) && digits(fraction) => Ok(ts),
        _ => Err(invalid()),
    }
}

fn target(id: &ConversationId) -> Result<Target> {
    let (channel, thread) = match id.as_str().split_once('/') {
        Some((channel, thread)) => (channel, Some(timestamp(thread)?.to_owned())),
        None => (id.as_str(), None),
    };
    Ok(Target { channel: slack_id(channel)?.to_owned(), thread })
}

/// Sorts timestamps by time.
fn order(ts: &str) -> (u64, u64) {
    let (seconds, fraction) = ts.split_once('.').unwrap_or((ts, ""));
    (seconds.parse().unwrap_or(0), fraction.parse().unwrap_or(0))
}

/// `1355517523.000005` is seconds and microseconds.
fn time(ts: &str) -> Option<DateTime<Utc>> {
    let (seconds, micros) = ts.split_once('.')?;
    let micros: u32 = format!("{micros:0<6}").get(..6)?.parse().ok()?;
    DateTime::from_timestamp(seconds.parse().ok()?, micros * 1000)
}

fn display_name(user: &wire::User) -> Option<String> {
    [&user.profile.display_name, &user.profile.real_name]
        .into_iter()
        .chain(user.name.as_ref())
        .find(|name| !name.is_empty())
        .cloned()
}

/// People's and apps' messages, not notices about the channel.
pub(crate) fn is_content(message: &wire::Message) -> bool {
    matches!(
        message.subtype.as_deref(),
        None | Some("file_share" | "thread_broadcast" | "bot_message" | "me_message")
    )
}

fn attachment(file: File) -> Attachment {
    let mime = file.mimetype.unwrap_or_default();
    Attachment {
        kind: match mime.split('/').next().unwrap_or_default() {
            "image" => AttachmentKind::Image,
            "video" => AttachmentKind::Video,
            "audio" => AttachmentKind::Audio,
            _ => AttachmentKind::File,
        },
        id: (!file.is_external && file.mode.as_deref() != Some("external")).then_some(file.id),
        name: file.name,
        mime_type: Some(mime).filter(|m| !m.is_empty()),
        size: file.size,
        link: file.permalink.filter(|link| link.starts_with("https://")),
        source: None,
    }
}

/// The message a file was posted as in this channel.
fn shared_ts(file: &File, channel: &str) -> Option<String> {
    let shares = file.shares.as_ref()?;
    let places = shares.public.get(channel).or_else(|| shares.private.get(channel))?;
    places.last().map(|share| share.ts.clone())
}

fn json<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

fn paging(cursor: Option<&Cursor>) -> Result<Option<String>> {
    cursor.map(|c| c.get::<SlackCursor>().map(|c| c.0.clone())).transpose()
}

struct SlackCursor(String);

fn next(paging: wire::Paging) -> Option<Cursor> {
    (!paging.next_cursor.is_empty()).then(|| Cursor::wrap(SlackCursor(paging.next_cursor)))
}

fn check_text(draft: &Draft) -> Result<()> {
    if draft.html {
        return Err(unsupported());
    }
    for mention in &draft.mentions {
        slack_id(mention.user.as_str())?;
    }
    if draft.text.chars().count() > MAX_TEXT_CHARS {
        return Err(MessagingError::new(ErrorCode::SizeLimit));
    }
    Ok(())
}

fn check_files(files: &[OutboundAttachment]) -> Result<()> {
    if files.len() > MAX_FILES || files.iter().any(|f| f.bytes.len() > MAX_FILE_BYTES) {
        return Err(MessagingError::new(ErrorCode::SizeLimit));
    }
    if files.iter().any(|f| f.bytes.is_empty() || f.filename.is_empty()) {
        return Err(invalid());
    }
    Ok(())
}

fn conversation(channel: Channel, names: &HashMap<String, String>) -> Conversation {
    let kind = if channel.is_im {
        ConversationKind::Direct
    } else if channel.is_mpim {
        ConversationKind::Group
    } else {
        ConversationKind::Channel
    };
    let mut out = Conversation::new(channel.id, kind);
    out.title = match &channel.user {
        Some(user) if channel.is_im => names.get(user).cloned(),
        // Made up by Slack from handles: `mpdm-ana--ben--1`.
        _ if channel.is_mpim => None,
        _ => channel.name,
    };
    out.archived = Some(channel.is_archived);
    out
}

#[async_trait]
impl MessagingClient for SlackClient {
    fn account(&self) -> Account {
        self.inner.account.clone()
    }

    fn workspace(&self) -> Option<Workspace> {
        Some(self.inner.workspace.clone())
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            conversations: true,
            participants: true,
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
            mark_read: true,
            create_group: true,
            manage_members: true,
            presence: true,
            live_messages: self.inner.api.has_app_token(),
            ..Capabilities::default()
        }
    }

    /// Socket Mode events. Needs the app token, a Tokio runtime and one
    /// subscriber at a time. A thread reply arrives in its channel with
    /// `reply_to` set to the thread's first message.
    fn events(&self) -> Result<EventStream> {
        if !self.inner.api.has_app_token() {
            return Err(unsupported());
        }
        let runtime = tokio::runtime::Handle::try_current()
            .map_err(|_| MessagingError::new(ErrorCode::Configuration))?;
        if self.inner.live.swap(true, Ordering::AcqRel) {
            return Err(MessagingError::new(ErrorCode::Rejected));
        }
        let (sender, stream) = EventStream::channel(self.event_capacity);
        runtime.spawn(live::run(self.inner.clone(), sender));
        Ok(stream)
    }

    /// The conversations the account is in. Slack's list has no read state or
    /// last message; [`MessagingClient::conversation`] does.
    async fn conversations(&self, cursor: Option<&Cursor>) -> Result<Page<Conversation>> {
        let request = wire::UsersConversations {
            types: "public_channel,private_channel,mpim,im".into(),
            exclude_archived: true,
            limit: PAGE,
            cursor: paging(cursor)?,
        };
        let page = self.inner.api.call(&request).await?;
        self.inner.remember_groups(&page.channels);
        let people: Vec<_> = page.channels.iter().filter_map(|c| c.user.clone()).collect();
        let names = self.inner.names(people).await;
        Ok(Page {
            items: page.channels.into_iter().map(|c| conversation(c, &names)).collect(),
            next: next(page.response_metadata),
        })
    }

    async fn conversation(&self, conversation_id: &ConversationId) -> Result<Conversation> {
        let id = target(conversation_id)?.channel;
        let mut channel =
            self.inner.api.call(&wire::ConversationsInfo { channel: id.clone() }).await?.channel;
        self.inner.remember_groups(std::slice::from_ref(&channel));
        // `latest` may be a notice, or missing.
        let mut latest = channel.latest.take().filter(is_content);
        if latest.is_none() {
            let request = ConversationsHistory { channel: id.clone(), limit: 10, cursor: None };
            let page = self.inner.api.call(&request).await?;
            latest = page.messages.into_iter().find(is_content);
        }
        let last_read = channel.last_read.take();
        let group = channel.is_mpim;
        let names = self.inner.names(channel.user.clone()).await;
        let mut out = conversation(channel, &names);
        if group {
            let people = self.participants(conversation_id, None).await?.items;
            let names: Vec<_> =
                people.into_iter().filter(|p| !p.is_self).filter_map(|p| p.display_name).collect();
            out.title = (!names.is_empty()).then(|| names.join(", "));
        }
        let latest = self.inner.messages(&id, &out.id, latest.into_iter().collect()).await;
        out.last_message = latest.into_iter().next();
        out.last_activity = out.last_message.as_ref().and_then(|m| m.sent_at);
        // Empty when nothing was ever read.
        out.unread = last_read.as_ref().map(|read| {
            let newer = |m: &Message| !m.from_self && order(m.id.as_str()) > order(read);
            out.last_message.as_ref().is_some_and(newer)
        });
        out.read_up_to = last_read.filter(|ts| timestamp(ts).is_ok()).map(MessageId::new);
        Ok(out)
    }

    async fn participants(
        &self,
        conversation: &ConversationId,
        cursor: Option<&Cursor>,
    ) -> Result<Page<Participant>> {
        let request = wire::ConversationsMembers {
            channel: target(conversation)?.channel,
            limit: PAGE,
            cursor: paging(cursor)?,
        };
        let page = self.inner.api.call(&request).await?;
        let names = self.inner.names(page.members.clone()).await;
        let person = |id: String| Participant {
            display_name: names.get(&id).cloned(),
            is_self: id == self.inner.account.id.as_str(),
            role: None,
            id: id.into(),
        };
        Ok(Page {
            items: page.members.into_iter().map(person).collect(),
            next: next(page.response_metadata),
        })
    }

    /// A channel's own messages, or for a thread id the whole thread. Direct
    /// messages come with the replies in their threads: people write there
    /// without noticing, and a chat shows one list.
    async fn messages(
        &self,
        conversation: &ConversationId,
        cursor: Option<&Cursor>,
    ) -> Result<Page<Message>> {
        let target = target(conversation)?;
        let cursor = paging(cursor)?;
        let (messages, next) = match &target.thread {
            Some(root) => (self.thread_messages(&target, root).await?, None),
            None => {
                let request =
                    ConversationsHistory { channel: target.channel.clone(), limit: PAGE, cursor };
                let page = self.inner.api.call(&request).await?;
                let mut messages = page.messages;
                if self.inner.is_chat(&target.channel) {
                    self.add_replies(&target, &mut messages).await?;
                }
                (messages, next(page.response_metadata))
            }
        };
        let items = self.inner.messages(&target.channel, conversation, messages).await;
        Ok(Page { items, next })
    }

    async fn thread(
        &self,
        conversation: &ConversationId,
        root: &MessageId,
        _cursor: Option<&Cursor>,
    ) -> Result<Page<Message>> {
        let target = target(conversation)?;
        let messages = self.thread_messages(&target, timestamp(root.as_str())?).await?;
        Ok(Page::last(self.inner.messages(&target.channel, conversation, messages).await))
    }

    /// Text is sent literally. `reply_to` answers in that message's thread.
    /// Up to 10 files of 100 MB go out as one message with the text.
    async fn send(&self, conversation: &ConversationId, draft: Draft) -> Result<MessageId> {
        let target = target(conversation)?;
        check_text(&draft)?;
        check_files(&draft.attachments)?;
        let (text, blocks) = text::compose(&draft);
        if blocks.is_empty() && draft.attachments.is_empty() {
            return Err(invalid());
        }
        let thread_ts = match (target.thread, &draft.reply_to) {
            (Some(root), _) => Some(root),
            (None, Some(message)) => Some(self.thread_root(&target.channel, message).await?),
            (None, None) => None,
        };
        if !draft.attachments.is_empty() {
            return self.send_files(&target.channel, thread_ts, blocks, draft.attachments).await;
        }
        let request = wire::ChatPostMessage {
            channel: target.channel,
            text,
            blocks: json(&blocks),
            thread_ts,
        };
        self.inner.api.call(&request).await.map(|posted| MessageId::new(posted.ts))
    }

    /// The account's own messages.
    async fn edit(
        &self,
        conversation: &ConversationId,
        message: &MessageId,
        draft: Draft,
    ) -> Result<()> {
        let target = target(conversation)?;
        check_text(&draft)?;
        if draft.reply_to.is_some() || !draft.attachments.is_empty() {
            return Err(unsupported());
        }
        let (text, blocks) = text::compose(&draft);
        if blocks.is_empty() {
            return Err(invalid());
        }
        let request = wire::ChatUpdate {
            channel: target.channel,
            ts: timestamp(message.as_str())?.into(),
            text,
            blocks: json(&blocks),
        };
        self.inner.api.call(&request).await.map(drop)
    }

    async fn delete(&self, conversation: &ConversationId, message: &MessageId) -> Result<()> {
        let request = wire::ChatDelete {
            channel: target(conversation)?.channel,
            ts: timestamp(message.as_str())?.into(),
        };
        self.inner.api.call(&request).await.map(drop)
    }

    /// An emoji or a Slack emoji name. `None` is unsupported: a person can
    /// have several, so use [`MessagingClient::remove_reaction`].
    async fn react(
        &self,
        conversation: &ConversationId,
        message: &MessageId,
        key: Option<&str>,
    ) -> Result<()> {
        let request = wire::ReactionsAdd {
            channel: target(conversation)?.channel,
            timestamp: timestamp(message.as_str())?.into(),
            name: emoji::to_name(key.ok_or_else(unsupported)?).ok_or_else(invalid)?,
        };
        self.inner.api.call(&request).await.map(drop)
    }

    async fn remove_reaction(
        &self,
        conversation: &ConversationId,
        message: &MessageId,
        key: &str,
    ) -> Result<()> {
        let request = wire::ReactionsRemove {
            channel: target(conversation)?.channel,
            timestamp: timestamp(message.as_str())?.into(),
            name: emoji::to_name(key).ok_or_else(invalid)?,
        };
        self.inner.api.call(&request).await.map(drop)
    }

    async fn mark_read(&self, conversation: &ConversationId, up_to: &MessageId) -> Result<()> {
        let request = wire::ConversationsMark {
            channel: target(conversation)?.channel,
            ts: timestamp(up_to.as_str())?.into(),
        };
        self.inner.api.call(&request).await.map(drop)
    }

    /// A group direct message with one to eight people. Slack gives these no
    /// title, so `title` is not used.
    async fn create_group(&self, _title: &str, members: &[UserId]) -> Result<ConversationId> {
        if members.is_empty() || members.len() > 8 {
            return Err(invalid());
        }
        let users: Vec<_> =
            members.iter().map(|m| slack_id(m.as_str())).collect::<Result<Vec<_>>>()?;
        let request = wire::ConversationsOpen { users: users.join(",") };
        self.inner.api.call(&request).await.map(|opened| ConversationId::new(opened.channel.id))
    }

    /// Channels only: a group direct message keeps its members.
    async fn add_members(
        &self,
        conversation: &ConversationId,
        members: &[UserId],
    ) -> Result<Vec<UserId>> {
        let channel = target(conversation)?.channel;
        let mut failed = vec![];
        for member in members {
            let user = slack_id(member.as_str())?.to_owned();
            let request = wire::ConversationsInvite { channel: channel.clone(), users: user };
            keep_refused(self.inner.api.call(&request).await, member, &mut failed)?;
        }
        Ok(failed)
    }

    async fn remove_members(
        &self,
        conversation: &ConversationId,
        members: &[UserId],
    ) -> Result<Vec<UserId>> {
        let channel = target(conversation)?.channel;
        let mut failed = vec![];
        for member in members {
            let user = slack_id(member.as_str())?.to_owned();
            let request = wire::ConversationsKick { channel: channel.clone(), user };
            keep_refused(self.inner.api.call(&request).await, member, &mut failed)?;
        }
        Ok(failed)
    }

    async fn presence(&self, users: &[UserId]) -> Result<Vec<Presence>> {
        let mut out = vec![];
        for user in users {
            let request = wire::UsersGetPresence { user: slack_id(user.as_str())?.into() };
            let reply = self.inner.api.call(&request).await?;
            out.push(Presence {
                user: user.clone(),
                availability: match reply.presence.as_str() {
                    "active" => Availability::Available,
                    "away" => Availability::Away,
                    _ => Availability::Unknown,
                },
                status_text: None,
                last_seen: None,
            });
        }
        Ok(out)
    }

    async fn download_attachment(
        &self,
        _conversation: &ConversationId,
        _message: &MessageId,
        attachment: &str,
        max_bytes: usize,
    ) -> Result<Vec<u8>> {
        let request = wire::FilesInfo { file: slack_id(attachment)?.into() };
        let file = self.inner.api.call(&request).await?.file;
        if file.is_external || file.mode.as_deref() == Some("external") {
            return Err(unsupported());
        }
        if file.size.is_some_and(|size| size > max_bytes as u64) {
            return Err(MessagingError::new(ErrorCode::SizeLimit));
        }
        let url =
            file.url_private_download.ok_or_else(|| MessagingError::new(ErrorCode::NotFound))?;
        self.inner.api.download(&url, max_bytes).await
    }
}

/// Collects a person Slack refused; anything that is not about the person
/// (sign-in, rate limit, network, a missing scope or channel) stops the call.
fn keep_refused<T>(result: Result<T>, member: &UserId, failed: &mut Vec<UserId>) -> Result<()> {
    match result {
        Ok(_) => Ok(()),
        Err(error) if error.code == ErrorCode::Rejected => {
            failed.push(member.clone());
            Ok(())
        }
        Err(error) => Err(error),
    }
}
