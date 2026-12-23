use crate::api::Api;
use crate::live;
use crate::message::{add_reaction, compose, content, edits, message, reacts, Memory};
use crate::wire::{self, kind, relation, routes, Content, Event, JoinedRoom, RelatesTo};
use chrono::Utc;
use messaging_core::{
    async_trait, Account, Availability, Capabilities, Conversation, ConversationId,
    ConversationKind, Cursor, Draft, ErrorCode, EventStream, Message, MessageId, MessagingClient,
    MessagingError, OutboundAttachment, Page, Participant, Presence, Reaction, Result, UserId,
};
use messaging_http::{route, Method};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};

const PAGE: usize = 100;
/// Homeservers refuse events over 64 KiB; the rest is for their own fields.
const MAX_CONTENT_BYTES: usize = 60 * 1024;
const TYPING_MS: u64 = 10_000;

pub struct MatrixOptions {
    /// The homeserver's address, such as `https://matrix.example.org`. A mock
    /// server may use `http` on loopback.
    pub homeserver: String,
    pub access_token: String,
    /// Bounds the live event buffer. When it is full, reading waits: the
    /// homeserver keeps the rest.
    pub event_capacity: usize,
}

impl MatrixOptions {
    pub fn new(homeserver: impl Into<String>, access_token: impl Into<String>) -> Self {
        Self {
            homeserver: homeserver.into(),
            access_token: access_token.into(),
            event_capacity: 256,
        }
    }
}

/// A Matrix account. Conversation ids are room ids and message ids are event
/// ids. Messages in threads are part of their room.
pub struct MatrixClient {
    inner: Arc<Inner>,
    event_capacity: usize,
}

pub(crate) struct Inner {
    pub api: Api,
    pub me: String,
    memory: Mutex<Memory>,
}

impl MatrixClient {
    /// Checks the token and learns whose it is.
    pub async fn connect(options: MatrixOptions) -> Result<Self> {
        let api = Api::new(&options.homeserver, options.access_token)?;
        let wire::WhoAmI { user_id } = api.get(routes::WHOAMI).await?;
        let inner = Inner { api, me: user_id, memory: Mutex::default() };
        Ok(Self { inner: Arc::new(inner), event_capacity: options.event_capacity })
    }

    /// Rooms this account was invited to and has not joined. They are not in
    /// [`MessagingClient::conversations`].
    pub async fn invitations(&self) -> Result<Vec<ConversationId>> {
        let sync = self.inner.overview().await?;
        Ok(sync.rooms.invite.into_keys().map(ConversationId::new).collect())
    }

    pub async fn join(&self, room: &ConversationId) -> Result<()> {
        let path = route(routes::JOIN, &[room_id(room)?]);
        let _: Value = self.inner.api.write(Method::POST, &path, &wire::Empty {}).await?;
        Ok(())
    }

    /// Plain text must not end up in an encrypted room, so this asks each
    /// time: encryption can be turned on at any moment.
    async fn check_not_encrypted(&self, room: &str) -> Result<()> {
        match self.inner.api.get::<Value>(&route(routes::ENCRYPTION, &[room])).await {
            Ok(_) => Err(unsupported()),
            Err(error) if error.code == ErrorCode::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }

    async fn put(&self, room: &str, kind: &str, content: &Content) -> Result<MessageId> {
        let size = serde_json::to_vec(content).map_err(|_| invalid())?.len();
        if size > MAX_CONTENT_BYTES {
            return Err(MessagingError::new(ErrorCode::SizeLimit));
        }
        let api = &self.inner.api;
        let path = route(routes::SEND, &[room, kind, &api.transaction()]);
        let sent: wire::Sent = api.write(Method::PUT, &path, content).await?;
        Ok(MessageId::new(sent.event_id))
    }

    async fn redact(&self, room: &str, event: &str) -> Result<()> {
        let api = &self.inner.api;
        let path = route(routes::REDACT, &[room, event, &api.transaction()]);
        let _: wire::Sent = api.write(Method::PUT, &path, &wire::Empty {}).await?;
        Ok(())
    }

    /// Nobody sees an upload until a message names it, so it counts as a read.
    async fn attach(&self, file: OutboundAttachment, content: &mut Content) -> Result<()> {
        let size = file.bytes.len() as u64;
        let request = self
            .inner
            .api
            .request(Method::POST, routes::UPLOAD)
            .query(&[("filename", &file.filename)])
            .header("content-type", &file.mime_type)
            .body(file.bytes);
        let uploaded: wire::Uploaded = self.inner.api.read(request).await?;
        content.msgtype = Some(
            match file.mime_type.split('/').next() {
                Some("image") => "m.image",
                Some("video") => "m.video",
                Some("audio") => "m.audio",
                _ => "m.file",
            }
            .into(),
        );
        if content.body.as_deref().is_none_or(str::is_empty) {
            content.body = Some(file.filename.clone());
        }
        content.filename = Some(file.filename);
        content.url = Some(uploaded.content_uri);
        content.info = Some(wire::FileInfo {
            mimetype: Some(file.mime_type),
            size: Some(size),
            ..wire::FileInfo::default()
        });
        Ok(())
    }

    /// One request per person; returns those the server refused.
    async fn each_member(
        &self,
        conversation: &ConversationId,
        members: &[UserId],
        pattern: &str,
    ) -> Result<Vec<UserId>> {
        let path = route(pattern, &[room_id(conversation)?]);
        for member in members {
            user_id(member)?;
        }
        let mut failed = vec![];
        for member in members {
            let person = wire::Person { user_id: member.as_str().into() };
            let done: Result<Value> = self.inner.api.write(Method::POST, &path, &person).await;
            match done.map_err(|error| (error.code, error)) {
                Ok(_) => {}
                Err((ErrorCode::Permission | ErrorCode::NotFound | ErrorCode::Invalid, _)) => {
                    failed.push(member.clone())
                }
                Err((_, error)) => return Err(error),
            }
        }
        Ok(failed)
    }
}

impl Inner {
    pub fn memory(&self) -> MutexGuard<'_, Memory> {
        self.memory.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub async fn event(&self, room: &str, event: &str) -> Result<Event> {
        self.api.get(&route(routes::EVENT, &[room, event])).await
    }

    /// Every room with its name and newest message.
    pub async fn overview(&self) -> Result<wire::Sync> {
        let filter = json!({
            "presence": { "types": [] },
            "account_data": { "types": [kind::DIRECT] },
            "room": {
                "timeline": { "limit": 1, "types": [kind::MESSAGE, kind::ENCRYPTED] },
                "state": {
                    "types": [kind::NAME, kind::ALIAS, kind::CREATE, kind::MEMBER],
                    "lazy_load_members": true,
                },
                "ephemeral": { "types": [] },
                "account_data": { "types": [kind::FULLY_READ] },
            },
        });
        self.sync(filter, None, 0).await
    }

    pub async fn sync(
        &self,
        filter: Value,
        since: Option<&str>,
        timeout_ms: u64,
    ) -> Result<wire::Sync> {
        let mut query = vec![
            ("filter", filter.to_string()),
            ("timeout", timeout_ms.to_string()),
            // Reading must not show the account as online.
            ("set_presence", "offline".into()),
        ];
        query.extend(since.map(|since| ("since", since.to_owned())));
        self.api.read(self.api.request(Method::GET, routes::SYNC).query(&query)).await
    }

    /// `None` for a space, which holds rooms and not messages.
    pub fn conversation(
        &self,
        id: &str,
        room: &JoinedRoom,
        direct: &HashSet<String>,
    ) -> Option<Conversation> {
        let state = |kind: &str| {
            let mut all = room.state.events.iter().chain(&room.timeline.events);
            all.rfind(|e| e.kind == kind && e.state_key.as_deref() == Some(""))
        };
        let text = |kind: &str, field: &str| {
            let found = state(kind)?.content[field].as_str()?;
            (!found.is_empty()).then(|| found.to_owned())
        };
        if text(kind::CREATE, "type").as_deref() == Some("m.space") {
            return None;
        }
        let mut memory = self.memory();
        room.state.events.iter().chain(&room.timeline.events).for_each(|e| memory.learn(e));
        let people = || {
            let name = |user: &String| memory.named(user).unwrap_or(user).clone();
            let names: Vec<_> = room.summary.heroes.iter().map(name).collect();
            (!names.is_empty()).then(|| names.join(", "))
        };
        let kind = match direct.contains(id) {
            true => ConversationKind::Direct,
            false => ConversationKind::Group,
        };
        let mut out = Conversation::new(id, kind);
        out.title = text(kind::NAME, "name").or_else(|| text(kind::ALIAS, "alias")).or_else(people);
        out.unread_count = room.unread_notifications.notification_count;
        out.unread = out.unread_count.map(|count| count > 0);
        out.read_up_to = room
            .account_data
            .events
            .iter()
            .find(|e| e.kind == kind::FULLY_READ)
            .and_then(|e| e.content["event_id"].as_str())
            .map(MessageId::new);
        out.last_message = room
            .timeline
            .events
            .iter()
            .rev()
            .find_map(|event| message(id, event, None, &self.me, &memory));
        out.last_activity = out.last_message.as_ref().and_then(|m| m.sent_at);
        Some(out)
    }
}

/// Rooms the account calls direct messages.
pub(crate) fn direct_rooms(sync: &wire::Sync) -> HashSet<String> {
    let direct = sync.account_data.events.iter().find(|e| e.kind == kind::DIRECT);
    let lists = direct.and_then(|e| e.content.as_object()).into_iter().flat_map(|m| m.values());
    lists
        .filter_map(Value::as_array)
        .flatten()
        .filter_map(|room| room.as_str().map(ToOwned::to_owned))
        .collect()
}

fn invalid() -> MessagingError {
    MessagingError::new(ErrorCode::Invalid)
}

fn unsupported() -> MessagingError {
    MessagingError::new(ErrorCode::Unsupported)
}

fn identifier(id: &str, sigil: char) -> Result<&str> {
    let rest = id.strip_prefix(sigil).ok_or_else(invalid)?;
    let clean = !rest.is_empty() && id.len() <= 255 && !rest.contains(char::is_whitespace);
    clean.then_some(id).ok_or_else(invalid)
}

fn room_id(conversation: &ConversationId) -> Result<&str> {
    identifier(conversation.as_str(), '!')
}

fn event_id(message: &MessageId) -> Result<&str> {
    identifier(message.as_str(), '$')
}

fn user_id(user: &UserId) -> Result<&str> {
    identifier(user.as_str(), '@').and_then(|id| id.contains(':').then_some(id).ok_or_else(invalid))
}

fn check_draft(draft: &Draft) -> Result<()> {
    if draft.html {
        return Err(unsupported());
    }
    draft.mentions.iter().try_for_each(|mention| user_id(&mention.user).map(drop))
}

/// Where the next, older page starts, with the edits and reactions seen so
/// far: they come before the messages they belong to.
struct Older {
    from: String,
    edits: HashMap<String, Event>,
    reactions: HashMap<String, Vec<Reaction>>,
}

#[async_trait]
impl MessagingClient for MatrixClient {
    fn account(&self) -> Account {
        let me = &self.inner.me;
        Account {
            provider: "matrix",
            display_name: self.inner.memory().named(me).cloned(),
            id: UserId::new(me.clone()),
        }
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
            typing: true,
            create_group: true,
            manage_members: true,
            presence: true,
            live_messages: true,
            ..Capabilities::default()
        }
    }

    /// The homeserver's sync. Needs a Tokio runtime. After a drop it goes on
    /// where it stopped; when it had to skip messages in a room, that room
    /// comes as `ConversationChanged`.
    fn events(&self) -> Result<EventStream> {
        let runtime = tokio::runtime::Handle::try_current()
            .map_err(|_| MessagingError::new(ErrorCode::Configuration))?;
        let (sender, stream) = EventStream::channel(self.event_capacity);
        runtime.spawn(live::run(self.inner.clone(), sender));
        Ok(stream)
    }

    /// Joined rooms, all at once, newest first.
    async fn conversations(&self, cursor: Option<&Cursor>) -> Result<Page<Conversation>> {
        if cursor.is_some() {
            return Err(invalid());
        }
        let sync = self.inner.overview().await?;
        let direct = direct_rooms(&sync);
        let rooms = sync.rooms.join.iter();
        let mut items: Vec<_> =
            rooms.filter_map(|(id, room)| self.inner.conversation(id, room, &direct)).collect();
        items.sort_by_key(|c| std::cmp::Reverse(c.last_activity));
        Ok(Page::last(items))
    }

    async fn participants(
        &self,
        conversation: &ConversationId,
        cursor: Option<&Cursor>,
    ) -> Result<Page<Participant>> {
        if cursor.is_some() {
            return Err(invalid());
        }
        let path = route(routes::MEMBERS, &[room_id(conversation)?]);
        let members: wire::JoinedMembers = self.inner.api.get(&path).await?;
        let mut memory = self.inner.memory();
        let people = members.joined.into_iter().map(|(user, member)| {
            if let Some(name) = &member.display_name {
                memory.name(&user, name);
            }
            Participant {
                is_self: user == self.inner.me,
                id: user.into(),
                display_name: member.display_name,
                role: None,
            }
        });
        Ok(Page::last(people.collect()))
    }

    async fn messages(
        &self,
        conversation: &ConversationId,
        cursor: Option<&Cursor>,
    ) -> Result<Page<Message>> {
        let room = room_id(conversation)?;
        let (from, mut edited, mut reactions) = match cursor {
            Some(cursor) => {
                let older = cursor.get::<Older>()?;
                (Some(older.from.clone()), older.edits.clone(), older.reactions.clone())
            }
            None => (None, HashMap::new(), HashMap::new()),
        };
        let filter = json!({
            "types": [kind::MESSAGE, kind::ENCRYPTED, kind::REACTION],
            "lazy_load_members": true,
        });
        let mut query = vec![
            ("dir", "b".to_owned()),
            ("limit", PAGE.to_string()),
            ("filter", filter.to_string()),
        ];
        query.extend(from.map(|from| ("from", from)));
        let api = &self.inner.api;
        let path = route(routes::MESSAGES, &[room]);
        let page: wire::Chunk = api.read(api.request(Method::GET, &path).query(&query)).await?;
        let mut memory = self.inner.memory();
        page.state.iter().chain(&page.chunk).for_each(|event| memory.learn(event));
        let mut items = vec![];
        for event in page.chunk {
            if let Some((target, key)) = reacts(&event) {
                add_reaction(reactions.entry(target).or_default(), key, event.sender);
                continue;
            }
            let target = content(&event).and_then(|c| edits(&c).map(ToOwned::to_owned));
            if let Some(target) = target {
                // Newest first, so the first one wins.
                edited.entry(target).or_insert(event);
                continue;
            }
            let bundled = event.unsigned.as_ref().and_then(|u| u.relations.as_ref());
            let edit = edited.remove(&event.event_id);
            let edit = edit.as_ref().or(bundled.and_then(|r| r.replace.as_deref()));
            if let Some(mut found) = message(room, &event, edit, &self.inner.me, &memory) {
                let mut list = reactions.remove(&event.event_id).unwrap_or_default();
                // Oldest first, as people added them.
                list.reverse();
                list.iter_mut().for_each(|r| r.users.reverse());
                found.reactions = Some(list);
                items.push(found);
            }
        }
        let next = page.end.map(|from| Cursor::wrap(Older { from, edits: edited, reactions }));
        Ok(Page { items, next })
    }

    /// Text is sent literally. One file at a time; the text is its caption.
    /// Only people in `mentions` are notified by name. Encrypted rooms are
    /// `Unsupported`.
    async fn send(&self, conversation: &ConversationId, draft: Draft) -> Result<MessageId> {
        let room = room_id(conversation)?;
        check_draft(&draft)?;
        if draft.attachments.len() > 1 {
            return Err(unsupported());
        }
        let mut content = compose(&draft);
        if draft.attachments.is_empty() && content.body.as_deref().is_none_or(str::is_empty) {
            return Err(invalid());
        }
        if let Some(parent) = &draft.reply_to {
            let event_id = event_id(parent)?.to_owned();
            content.relates_to = Some(RelatesTo {
                in_reply_to: Some(wire::InReplyTo { event_id }),
                ..RelatesTo::default()
            });
        }
        self.check_not_encrypted(room).await?;
        if let Some(file) = draft.attachments.into_iter().next() {
            self.attach(file, &mut content).await?;
        }
        self.put(room, kind::MESSAGE, &content).await
    }

    /// The account's own messages. A file stays; its caption changes.
    async fn edit(
        &self,
        conversation: &ConversationId,
        message: &MessageId,
        draft: Draft,
    ) -> Result<()> {
        let (room, target) = (room_id(conversation)?, event_id(message)?);
        check_draft(&draft)?;
        if draft.reply_to.is_some() || !draft.attachments.is_empty() {
            return Err(unsupported());
        }
        if draft.text.is_empty() {
            return Err(invalid());
        }
        self.check_not_encrypted(room).await?;
        // The server would accept an edit of someone else's message, and
        // everybody would ignore it.
        let original = self.inner.event(room, target).await?;
        if original.sender != self.inner.me || original.kind != kind::MESSAGE {
            return Err(MessagingError::new(ErrorCode::Permission));
        }
        let original = content(&original).ok_or_else(invalid)?;
        if original.msgtype.is_none() || edits(&original).is_some() {
            return Err(MessagingError::new(ErrorCode::NotFound));
        }
        let mut new = compose(&draft);
        if original.url.is_some() {
            new = Content {
                filename: original.filename.or(original.body),
                body: new.body,
                format: new.format,
                formatted_body: new.formatted_body,
                mentions: new.mentions,
                relates_to: None,
                ..original
            };
        }
        let fallback = Content {
            msgtype: Some("m.text".into()),
            body: new.body.as_ref().map(|body| format!("* {body}")),
            mentions: new.mentions.clone(),
            relates_to: Some(RelatesTo {
                rel_type: Some(relation::EDIT.into()),
                event_id: Some(target.into()),
                ..RelatesTo::default()
            }),
            new_content: Some(Box::new(new)),
            ..Content::default()
        };
        self.put(room, kind::MESSAGE, &fallback).await.map(drop)
    }

    async fn delete(&self, conversation: &ConversationId, message: &MessageId) -> Result<()> {
        self.redact(room_id(conversation)?, event_id(message)?).await
    }

    /// Any emoji or short text. `None` is unsupported: an account can have
    /// several, so use [`MessagingClient::remove_reaction`].
    async fn react(
        &self,
        conversation: &ConversationId,
        message: &MessageId,
        key: Option<&str>,
    ) -> Result<()> {
        let (room, target) = (room_id(conversation)?, event_id(message)?);
        let key = key.ok_or_else(unsupported)?;
        if key.is_empty() {
            return Err(invalid());
        }
        let content = Content {
            relates_to: Some(RelatesTo {
                rel_type: Some(relation::REACTION.into()),
                event_id: Some(target.into()),
                key: Some(key.into()),
                ..RelatesTo::default()
            }),
            ..Content::default()
        };
        self.put(room, kind::REACTION, &content).await.map(drop)
    }

    async fn remove_reaction(
        &self,
        conversation: &ConversationId,
        message: &MessageId,
        key: &str,
    ) -> Result<()> {
        let (room, target) = (room_id(conversation)?, event_id(message)?);
        let path = route(routes::REACTIONS, &[room, target]);
        let api = &self.inner.api;
        let mut from: Option<String> = None;
        loop {
            let mut query = vec![("limit", PAGE.to_string())];
            query.extend(from.map(|from| ("from", from)));
            let page: wire::Chunk = api.read(api.request(Method::GET, &path).query(&query)).await?;
            let mine = |event: &&Event| {
                event.sender == self.inner.me && reacts(event).is_some_and(|(_, k)| k == key)
            };
            if let Some(event) = page.chunk.iter().find(mine) {
                return self.redact(room, &event.event_id).await;
            }
            from = Some(page.next_batch.ok_or_else(|| MessagingError::new(ErrorCode::NotFound))?);
        }
    }

    /// Other people in the room can see how far the account has read.
    async fn mark_read(&self, conversation: &ConversationId, up_to: &MessageId) -> Result<()> {
        let path = route(routes::READ_MARKERS, &[room_id(conversation)?]);
        let event = event_id(up_to)?;
        let body = wire::ReadMarkers { fully_read: event.into(), read: event.into() };
        let _: Value = self.inner.api.write(Method::POST, &path, &body).await?;
        Ok(())
    }

    /// Shows for ten seconds or until the account writes.
    async fn set_typing(&self, conversation: &ConversationId) -> Result<()> {
        let path = route(routes::TYPING, &[room_id(conversation)?, &self.inner.me]);
        let body = wire::SetTyping { typing: true, timeout: TYPING_MS };
        let _: Value = self.inner.api.write(Method::PUT, &path, &body).await?;
        Ok(())
    }

    /// A private room without encryption. `members` are invited and take part
    /// once they accept.
    async fn create_group(&self, title: &str, members: &[UserId]) -> Result<ConversationId> {
        let invite = members
            .iter()
            .map(|member| user_id(member).map(ToOwned::to_owned))
            .collect::<Result<_>>()?;
        let body = wire::CreateRoom { name: title.into(), preset: "private_chat".into(), invite };
        let created: wire::RoomCreated =
            self.inner.api.write(Method::POST, routes::CREATE_ROOM, &body).await?;
        Ok(ConversationId::new(created.room_id))
    }

    /// Invites people; they take part once they accept.
    async fn add_members(
        &self,
        conversation: &ConversationId,
        members: &[UserId],
    ) -> Result<Vec<UserId>> {
        self.each_member(conversation, members, routes::INVITE).await
    }

    async fn remove_members(
        &self,
        conversation: &ConversationId,
        members: &[UserId],
    ) -> Result<Vec<UserId>> {
        self.each_member(conversation, members, routes::KICK).await
    }

    /// `Unknown` where the homeserver does not share presence; many do not.
    async fn presence(&self, users: &[UserId]) -> Result<Vec<Presence>> {
        let mut out = vec![];
        for user in users {
            let path = route(routes::PRESENCE, &[user_id(user)?]);
            let status = match self.inner.api.get::<wire::PresenceStatus>(&path).await {
                Ok(status) => status,
                Err(e) if matches!(e.code, ErrorCode::Permission | ErrorCode::NotFound) => {
                    wire::PresenceStatus::default()
                }
                Err(error) => return Err(error),
            };
            let ago = status.last_active_ago.and_then(chrono::Duration::try_milliseconds);
            out.push(Presence {
                user: user.clone(),
                availability: match status.presence.as_str() {
                    "online" => Availability::Available,
                    "unavailable" => Availability::Away,
                    "offline" => Availability::Offline,
                    _ => Availability::Unknown,
                },
                status_text: status.status_msg,
                last_seen: ago.and_then(|ago| Utc::now().checked_sub_signed(ago)),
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
        let (server, media) = attachment
            .strip_prefix("mxc://")
            .and_then(|rest| rest.split_once('/'))
            .filter(|(server, media)| {
                let clean = |s: &str| !matches!(s, "" | "." | "..") && !s.contains('/');
                clean(server) && clean(media)
            })
            .ok_or_else(invalid)?;
        self.inner.api.download(&route(routes::DOWNLOAD, &[server, media]), max_bytes).await
    }
}
