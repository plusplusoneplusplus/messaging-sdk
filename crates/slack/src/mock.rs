//! A Slack workspace in memory, for tests: the Web API methods in
//! [`wire`](crate::wire), file upload and download, and Socket Mode.
//!
//! [`MockServer::controller`] sets the workspace up, acts as other people and
//! makes requests fail. Answers follow Slack: refusals are HTTP 200 with
//! `ok: false`, only rate limits are HTTP 429.

use crate::text::escape;
use crate::wire::*;
use axum::{
    body::Bytes,
    extract::{
        ws::{Message as Frame, WebSocket, WebSocketUpgrade},
        Path, State as Shared,
    },
    http::{header::AUTHORIZATION, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Router,
};
use messaging_testkit::{Controls, Fault, Loopback};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::{mpsc, Notify};

pub const TOKEN: &str = "xoxp-mock";
pub const APP_TOKEN: &str = "xapp-mock";
/// The account the mock's token belongs to.
pub const ME: &str = "U0ME";
/// The workspace's id.
pub const TEAM: &str = "T0MOCK";

type Refusal = &'static str;

struct Room {
    channel: Channel,
    members: Vec<String>,
    /// Oldest first, thread replies included.
    messages: Vec<Posted>,
    read_up_to: Option<String>,
}

/// A message and what people see of it.
#[derive(Clone)]
pub struct Posted {
    pub message: Message,
    /// The rich text blocks it was sent with, if any.
    pub blocks: Vec<Block>,
}

struct Stored {
    file: File,
    bytes: Vec<u8>,
}

#[derive(Default)]
struct State {
    address: String,
    revoked: bool,
    /// Microseconds of the newest ts.
    clock: i64,
    next_id: u64,
    users: BTreeMap<String, User>,
    away: HashSet<String>,
    rooms: BTreeMap<String, Room>,
    files: HashMap<String, Stored>,
    tickets: HashSet<String>,
    socket: Option<mpsc::UnboundedSender<Command>>,
    /// Sent or waiting events nobody has acknowledged: envelope id to text.
    unanswered: Vec<(String, String)>,
    connections: usize,
}

enum Command {
    Send(String),
    Drop,
}

#[derive(Clone, Default)]
struct Mock {
    state: Arc<Mutex<State>>,
    controls: Controls,
    changed: Arc<Notify>,
}

/// A running mock Slack. Dropping it stops the server.
pub struct MockServer {
    mock: Mock,
    server: Loopback,
}

impl MockServer {
    /// Starts an empty workspace with only the account ([`ME`]) in it.
    pub async fn start() -> Self {
        let mock = Mock::default();
        let shared = mock.clone();
        let server = Loopback::start(move |address| {
            shared.lock().address = address.to_string();
            let router = Router::new()
                .route("/api/{method}", post(call))
                .route("/upload/{id}", post(upload))
                .route("/files/{id}", get(download))
                .route("/link/{ticket}", get(link));
            let controls = shared.controls.clone();
            controls.wrap(router.with_state(shared))
        })
        .await;
        let out = Self { mock, server };
        out.controller().add_user(ME, "CoC");
        out
    }

    /// For [`SlackOptions::base_url`](crate::SlackOptions).
    pub fn base_url(&self) -> String {
        format!("{}/api", self.server.url())
    }

    pub fn controller(&self) -> Controller {
        Controller(self.mock.clone())
    }
}

/// Sets up and drives a [`MockServer`].
#[derive(Clone)]
pub struct Controller(Mock);

impl Controller {
    /// Request log and fault injection. Web API paths are `/api/<method>`.
    pub fn controls(&self) -> &Controls {
        &self.0.controls
    }

    pub fn add_user(&self, id: &str, name: &str) {
        let profile = Profile { display_name: name.into(), real_name: name.into() };
        let user = User { id: id.into(), name: Some(name.to_lowercase()), profile };
        self.0.lock().users.insert(id.into(), user);
    }

    pub fn set_away(&self, user: &str) {
        self.0.lock().away.insert(user.into());
    }

    /// Adds a channel with the account and `others` in it.
    pub fn add_channel(&self, id: &str, name: &str, others: &[&str]) {
        let channel = Channel { id: id.into(), name: Some(name.into()), ..Channel::default() };
        self.0.lock().add_room(channel, others.iter().map(|o| o.to_string()).collect());
    }

    pub fn add_direct_message(&self, id: &str, other: &str) {
        let channel =
            Channel { id: id.into(), user: Some(other.into()), is_im: true, ..Channel::default() };
        self.0.lock().add_room(channel, vec![other.into()]);
    }

    pub fn add_group_message(&self, id: &str, others: &[&str]) {
        let channel = Channel {
            id: id.into(),
            name: Some(format!("mpdm-{}-1", others.join("--").to_lowercase())),
            is_mpim: true,
            ..Channel::default()
        };
        self.0.lock().add_room(channel, others.iter().map(|o| o.to_string()).collect());
    }

    /// The account read up to `ts` on another device.
    pub fn read_elsewhere(&self, channel: &str, ts: &str) {
        self.0.lock().room(channel).expect("the channel exists").read_up_to = Some(ts.into());
    }

    /// Someone writes `text`, in Slack's own markup (see [`escape_text`]).
    /// Returns the message's ts.
    pub fn post(&self, channel: &str, user: &str, text: &str) -> String {
        self.post_message(
            channel,
            Message { user: Some(user.into()), text: text.into(), ..Message::default() },
        )
    }

    pub fn reply(&self, channel: &str, thread_ts: &str, user: &str, text: &str) -> String {
        self.post_message(
            channel,
            Message {
                user: Some(user.into()),
                text: text.into(),
                thread_ts: Some(thread_ts.into()),
                ..Message::default()
            },
        )
    }

    /// Any message, for subtypes and apps. Its ts is assigned here.
    pub fn post_message(&self, channel: &str, message: Message) -> String {
        self.0.publish(channel, message, vec![]).expect("the channel exists")
    }

    pub fn share_file(
        &self,
        channel: &str,
        user: &str,
        name: &str,
        mimetype: &str,
        bytes: &[u8],
    ) -> String {
        let file = {
            let mut state = self.0.lock();
            let id = state.new_file(name, bytes.len() as u64);
            let stored = state.files.get_mut(&id).expect("just added");
            stored.bytes = bytes.to_vec();
            stored.file.mimetype = Some(mimetype.into());
            stored.file.clone()
        };
        self.post_message(
            channel,
            Message {
                user: Some(user.into()),
                subtype: Some("file_share".into()),
                files: vec![file],
                ..Message::default()
            },
        )
    }

    pub fn edit(&self, channel: &str, ts: &str, text: &str) {
        self.0.edit(channel, ts, text, vec![]).expect("the message exists");
    }

    pub fn delete(&self, channel: &str, ts: &str) {
        self.0.delete(channel, ts).expect("the message exists");
    }

    /// `name` is a Slack emoji name.
    pub fn react(&self, channel: &str, ts: &str, user: &str, name: &str, added: bool) {
        self.0.react(channel, ts, user, name, added).expect("the message exists");
    }

    /// Oldest first, thread replies included.
    pub fn messages(&self, channel: &str) -> Vec<Posted> {
        self.0.lock().rooms.get(channel).map(|r| r.messages.clone()).unwrap_or_default()
    }

    pub fn file(&self, id: &str) -> Option<(Option<String>, Vec<u8>)> {
        self.0.lock().files.get(id).map(|f| (f.file.name.clone(), f.bytes.clone()))
    }

    pub fn members(&self, channel: &str) -> Vec<String> {
        self.0.lock().rooms.get(channel).map(|r| r.members.clone()).unwrap_or_default()
    }

    pub fn read_up_to(&self, channel: &str) -> Option<String> {
        self.0.lock().rooms.get(channel).and_then(|r| r.read_up_to.clone())
    }

    /// Refuses the token from now on.
    pub fn revoke(&self) {
        self.0.lock().revoked = true;
    }

    /// The next post is refused with a Slack error code.
    pub fn refuse_next(&self, method: &str, error: &str) {
        let body = json!({ "ok": false, "error": error }).to_string();
        self.0.controls.fail_next("POST", &format!("/api/{method}"), Fault::status(200, body));
    }

    pub fn rate_limit_next(&self, method: &str, wait: Duration) {
        let fault = Fault::status(429, r#"{"ok":false,"error":"ratelimited"}"#)
            .header("retry-after", &wait.as_secs().to_string());
        self.0.controls.fail_next("POST", &format!("/api/{method}"), fault);
    }

    /// Cuts the live connection without a goodbye.
    pub fn drop_socket(&self) {
        if let Some(socket) = self.0.lock().socket.take() {
            let _ = socket.send(Command::Drop);
        }
    }

    /// Sends the current socket a `disconnect` notice with this reason.
    pub fn ask_to_reconnect(&self, reason: &str) {
        let notice = Envelope::Disconnect { reason: reason.into() };
        if let Some(socket) = &self.0.lock().socket {
            let _ = socket.send(Command::Send(to_json(&notice)));
        }
    }

    /// Repeats an event as Slack does when it saw no acknowledgement.
    pub fn repeat_event(&self, callback: &EventCallback) {
        self.0.emit_callback(callback);
    }

    /// Sends any text on the live connection.
    pub fn send_raw(&self, text: &str) {
        if let Some(socket) = &self.0.lock().socket {
            let _ = socket.send(Command::Send(text.into()));
        }
    }

    pub fn unanswered(&self) -> usize {
        self.0.lock().unanswered.len()
    }

    /// Waits until `count` live connections have been made in total.
    pub async fn connected(&self, count: usize) {
        loop {
            let changed = self.0.changed.notified();
            if self.0.lock().connections >= count {
                return;
            }
            let _ = tokio::time::timeout(Duration::from_millis(100), changed).await;
        }
    }

    pub fn connections(&self) -> usize {
        self.0.lock().connections
    }
}

/// Plain text as Slack stores it.
pub fn escape_text(text: &str) -> String {
    escape(text)
}

fn to_json<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_string(value).expect("wire types serialize")
}

impl State {
    fn new_id(&mut self, prefix: &str) -> String {
        self.next_id += 1;
        format!("{prefix}{:06}", self.next_id)
    }

    fn new_ts(&mut self) -> String {
        self.clock = (self.clock + 1).max(chrono::Utc::now().timestamp_micros());
        format!("{}.{:06}", self.clock / 1_000_000, self.clock % 1_000_000)
    }

    fn add_room(&mut self, channel: Channel, others: Vec<String>) {
        let mut members = vec![ME.to_owned()];
        members.extend(others);
        let id = channel.id.clone();
        self.rooms.insert(id, Room { channel, members, messages: vec![], read_up_to: None });
    }

    fn room(&mut self, channel: &str) -> Result<&mut Room, Refusal> {
        self.rooms.get_mut(channel).ok_or("channel_not_found")
    }

    fn message(&mut self, channel: &str, ts: &str) -> Result<&mut Posted, Refusal> {
        let room = self.room(channel)?;
        room.messages.iter_mut().find(|m| m.message.ts == ts).ok_or("message_not_found")
    }

    fn new_file(&mut self, name: &str, size: u64) -> String {
        let id = self.new_id("F");
        let file = File {
            id: id.clone(),
            name: Some(name.into()),
            mimetype: Some(match name.rsplit('.').next() {
                Some("png") => "image/png".into(),
                _ => "application/octet-stream".into(),
            }),
            size: Some(size),
            mode: Some("hosted".into()),
            url_private_download: Some(format!("http://{}/files/{id}", self.address)),
            permalink: Some(format!("https://mock.slack.com/files/{id}")),
            ..File::default()
        };
        self.files.insert(id.clone(), Stored { file, bytes: vec![] });
        id
    }
}

fn page<T: Clone>(
    items: &[T],
    limit: u32,
    cursor: Option<&str>,
) -> Result<(Vec<T>, Paging), Refusal> {
    let start: usize = match cursor {
        Some(cursor) => {
            cursor.strip_prefix("at:").and_then(|n| n.parse().ok()).ok_or("invalid_cursor")?
        }
        None => 0,
    };
    let end = (start + limit.clamp(1, 999) as usize).min(items.len());
    let next_cursor = if end < items.len() { format!("at:{end}") } else { String::new() };
    Ok((items.get(start..end).unwrap_or_default().to_vec(), Paging { next_cursor }))
}

impl Mock {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("mock state")
    }

    fn emit(&self, event: Event) {
        let event_id = self.lock().new_id("Ev");
        self.emit_callback(&EventCallback { event_id, event });
    }

    fn emit_callback(&self, callback: &EventCallback) {
        let mut state = self.lock();
        let envelope_id = state.new_id("env-");
        let text = to_json(&Envelope::EventsApi {
            envelope_id: envelope_id.clone(),
            payload: callback.clone(),
        });
        state.unanswered.push((envelope_id, text.clone()));
        if let Some(socket) = &state.socket {
            let _ = socket.send(Command::Send(text));
        }
    }

    fn publish(
        &self,
        channel: &str,
        mut message: Message,
        blocks: Vec<Block>,
    ) -> Result<String, Refusal> {
        let ts = {
            let mut state = self.lock();
            let ts = state.new_ts();
            message.ts = ts.clone();
            let share = Share { ts: ts.clone() };
            for file in &message.files {
                if let Some(stored) = state.files.get_mut(&file.id) {
                    let shares = stored.file.shares.get_or_insert_default();
                    shares.public.entry(channel.into()).or_default().push(share.clone());
                }
            }
            if let Some(root) = message.thread_ts.clone() {
                let parent = state.message(channel, &root).map_err(|_| "thread_not_found")?;
                parent.message.thread_ts = Some(root);
                parent.message.reply_count = Some(parent.message.reply_count.unwrap_or(0) + 1);
                message.parent_user_id = parent.message.user.clone();
            }
            let room = state.room(channel)?;
            room.messages.push(Posted { message: message.clone(), blocks });
            ts
        };
        self.emit(Event::Message(Box::new(MessageEvent {
            channel: channel.into(),
            message,
            ..MessageEvent::default()
        })));
        Ok(ts)
    }

    fn edit(&self, channel: &str, ts: &str, text: &str, blocks: Vec<Block>) -> Result<(), Refusal> {
        let (notice, message) = {
            let mut state = self.lock();
            let notice = state.new_ts();
            let posted = state.message(channel, ts)?;
            posted.message.text = text.into();
            posted.message.edited = Some(Edited { ts: notice.clone() });
            posted.blocks = blocks;
            (notice, posted.message.clone())
        };
        self.notice(channel, "message_changed", notice, Some(message), None);
        Ok(())
    }

    fn delete(&self, channel: &str, ts: &str) -> Result<(), Refusal> {
        let notice = {
            let mut state = self.lock();
            state.message(channel, ts)?;
            state.room(channel)?.messages.retain(|m| m.message.ts != ts);
            state.new_ts()
        };
        self.notice(channel, "message_deleted", notice, None, Some(ts.into()));
        Ok(())
    }

    fn notice(
        &self,
        channel: &str,
        subtype: &str,
        ts: String,
        changed: Option<Message>,
        deleted_ts: Option<String>,
    ) {
        let message = Message { ts, subtype: Some(subtype.into()), ..Message::default() };
        let event = MessageEvent { channel: channel.into(), changed, deleted_ts, message };
        self.emit(Event::Message(Box::new(event)));
    }

    fn react(
        &self,
        channel: &str,
        ts: &str,
        user: &str,
        name: &str,
        added: bool,
    ) -> Result<(), Refusal> {
        {
            let mut state = self.lock();
            let reactions = &mut state.message(channel, ts)?.message.reactions;
            let mine = |r: &Reaction| r.name == name && r.users.iter().any(|u| u == user);
            match (added, reactions.iter().any(mine)) {
                (true, true) => return Err("already_reacted"),
                (false, false) => return Err("no_reaction"),
                (true, false) => match reactions.iter_mut().find(|r| r.name == name) {
                    Some(reaction) => reaction.users.push(user.into()),
                    None => reactions.push(Reaction {
                        name: name.into(),
                        users: vec![user.into()],
                        count: 0,
                    }),
                },
                (false, true) => {
                    for reaction in reactions.iter_mut().filter(|r| r.name == name) {
                        reaction.users.retain(|u| u != user);
                    }
                }
            }
            reactions.retain(|r| !r.users.is_empty());
            reactions.iter_mut().for_each(|r| r.count = r.users.len() as u32);
        }
        let item = ReactionItem { kind: "message".into(), channel: channel.into(), ts: ts.into() };
        let event = ReactionEvent { user: user.into(), reaction: name.into(), item };
        self.emit(match added {
            true => Event::ReactionAdded(event),
            false => Event::ReactionRemoved(event),
        });
        Ok(())
    }

    fn dispatch(&self, method: &str, body: &[u8]) -> Result<Value, Refusal> {
        macro_rules! route {
            ($($request:ident => $handler:expr),* $(,)?) => {
                match method {
                    $($request::NAME => {
                        let request: $request =
                            serde_urlencoded::from_bytes(body).map_err(|_| "invalid_arguments")?;
                        let handler: fn(&Mock, $request)
                            -> Result<<$request as Method>::Reply, Refusal> = $handler;
                        let reply = handler(self, request)?;
                        Ok(serde_json::to_value(reply).expect("wire types serialize"))
                    })*
                    _ => Err("unknown_method"),
                }
            };
        }
        route!(
            AuthTest => |_, _| Ok(AuthTestReply {
                team_id: TEAM.into(),
                team: Some("Mock workspace".into()),
                user_id: ME.into(),
                user: Some("coc".into()),
                bot_id: Some("B0ME".into()),
            }),
            UsersConversations => |mock, request| {
                let state = mock.lock();
                let all: Vec<_> = state.rooms.values().map(|r| r.channel.clone()).collect();
                let (channels, response_metadata) =
                    page(&all, request.limit, request.cursor.as_deref())?;
                Ok(ChannelsReply { channels, response_metadata })
            },
            ConversationsInfo => |mock, request| {
                let mut state = mock.lock();
                let room = state.room(&request.channel)?;
                let latest = room
                    .messages
                    .iter()
                    .rev()
                    .find(|m| m.message.thread_ts.as_ref().is_none_or(|root| *root == m.message.ts));
                let channel = Channel {
                    last_read: Some(room.read_up_to.clone().unwrap_or("0000000000.000000".into())),
                    latest: latest.map(|m| m.message.clone()),
                    ..room.channel.clone()
                };
                Ok(OpenReply { channel })
            },
            ConversationsMembers => |mock, request| {
                let members = mock.lock().room(&request.channel)?.members.clone();
                let (members, response_metadata) =
                    page(&members, request.limit, request.cursor.as_deref())?;
                Ok(MembersReply { members, response_metadata })
            },
            ConversationsHistory => |mock, request| {
                let mut state = mock.lock();
                let shown: Vec<_> = state
                    .room(&request.channel)?
                    .messages
                    .iter()
                    .rev()
                    .map(|m| m.message.clone())
                    .filter(|m| m.thread_ts.as_ref().is_none_or(|root| *root == m.ts))
                    .collect();
                messages_reply(&shown, request.limit, request.cursor.as_deref())
            },
            ConversationsReplies => |mock, request| {
                let mut state = mock.lock();
                let named = state
                    .message(&request.channel, &request.ts)
                    .map_err(|_| "thread_not_found")?;
                let root = named.message.thread_ts.clone().unwrap_or(request.ts);
                let thread: Vec<_> = state
                    .room(&request.channel)?
                    .messages
                    .iter()
                    .map(|m| m.message.clone())
                    .filter(|m| m.ts == root || m.thread_ts.as_ref() == Some(&root))
                    .collect();
                messages_reply(&thread, request.limit, request.cursor.as_deref())
            },
            ChatPostMessage => |mock, request| {
                let blocks = parse_blocks(&request.blocks)?;
                let message = Message {
                    user: Some(ME.into()),
                    bot_id: Some("B0ME".into()),
                    text: request.text,
                    thread_ts: request.thread_ts,
                    ..Message::default()
                };
                let ts = mock.publish(&request.channel, message, blocks)?;
                Ok(PostedReply { channel: request.channel, ts })
            },
            ChatUpdate => |mock, request| {
                let blocks = parse_blocks(&request.blocks)?;
                mock.own_message(&request.channel, &request.ts, "cant_update_message")?;
                mock.edit(&request.channel, &request.ts, &request.text, blocks)?;
                Ok(PostedReply { channel: request.channel, ts: request.ts })
            },
            ChatDelete => |mock, request| {
                mock.own_message(&request.channel, &request.ts, "cant_delete_message")?;
                mock.delete(&request.channel, &request.ts)?;
                Ok(PostedReply { channel: request.channel, ts: request.ts })
            },
            ReactionsAdd => |mock, request| {
                mock.react(&request.channel, &request.timestamp, ME, &request.name, true)?;
                Ok(Empty {})
            },
            ReactionsRemove => |mock, request| {
                mock.react(&request.channel, &request.timestamp, ME, &request.name, false)?;
                Ok(Empty {})
            },
            ConversationsMark => |mock, request| {
                mock.lock().room(&request.channel)?.read_up_to = Some(request.ts);
                Ok(Empty {})
            },
            ConversationsOpen => |mock, request| {
                let mut state = mock.lock();
                let users: Vec<String> = request.users.split(',').map(Into::into).collect();
                if users.iter().any(|u| !state.users.contains_key(u)) {
                    return Err("user_not_found");
                }
                let direct = users.len() == 1;
                let channel = Channel {
                    id: state.new_id(if direct { "D" } else { "G" }),
                    user: direct.then(|| users[0].clone()),
                    is_im: direct,
                    is_mpim: !direct,
                    ..Channel::default()
                };
                state.add_room(channel.clone(), users);
                Ok(OpenReply { channel })
            },
            ConversationsInvite => |mock, request| {
                let mut state = mock.lock();
                if !state.users.contains_key(&request.users) {
                    return Err("cant_invite");
                }
                let room = state.room(&request.channel)?;
                if room.members.contains(&request.users) {
                    return Err("already_in_channel");
                }
                room.members.push(request.users);
                Ok(OpenReply { channel: room.channel.clone() })
            },
            ConversationsKick => |mock, request| {
                let mut state = mock.lock();
                let room = state.room(&request.channel)?;
                let before = room.members.len();
                room.members.retain(|m| *m != request.user);
                if room.members.len() == before { Err("cant_kick_self") } else { Ok(Empty {}) }
            },
            UsersInfo => |mock, request| {
                let user = mock.lock().users.get(&request.user).cloned().ok_or("user_not_found")?;
                Ok(UserReply { user })
            },
            UsersGetPresence => |mock, request| {
                let away = mock.lock().away.contains(&request.user);
                Ok(PresenceReply { presence: if away { "away" } else { "active" }.into() })
            },
            FilesGetUploadUrlExternal => |mock, request| {
                let mut state = mock.lock();
                let file_id = state.new_file(&request.filename, request.length);
                let upload_url = format!("http://{}/upload/{file_id}", state.address);
                Ok(UploadUrlReply { upload_url, file_id })
            },
            FilesCompleteUploadExternal => |mock, request| {
                let uploaded: Vec<UploadedFile> =
                    serde_json::from_str(&request.files).map_err(|_| "invalid_arguments")?;
                let blocks = parse_blocks(request.blocks.as_deref().unwrap_or("[]"))?;
                let files = {
                    let state = mock.lock();
                    let mut files = vec![];
                    for file in &uploaded {
                        let stored = state.files.get(&file.id).ok_or("file_not_found")?;
                        if stored.file.size != Some(stored.bytes.len() as u64) {
                            return Err("file_not_found");
                        }
                        files.push(stored.file.clone());
                    }
                    files
                };
                let message = Message {
                    user: Some(ME.into()),
                    subtype: Some("file_share".into()),
                    text: blocks_as_text(&blocks),
                    thread_ts: request.thread_ts,
                    files,
                    ..Message::default()
                };
                mock.publish(&request.channel_id, message, blocks)?;
                // Like Slack, the answer does not say where the file went yet.
                let brief = |f: UploadedFile| File { id: f.id, ..File::default() };
                Ok(FilesReply { files: uploaded.into_iter().map(brief).collect() })
            },
            FilesInfo => |mock, request| {
                let state = mock.lock();
                let stored = state.files.get(&request.file).ok_or("file_not_found")?;
                Ok(FileReply { file: stored.file.clone() })
            },
            AppsConnectionsOpen => |mock, _| {
                let mut state = mock.lock();
                let ticket = state.new_id("ticket");
                state.tickets.insert(ticket.clone());
                Ok(ConnectionReply { url: format!("ws://{}/link/{ticket}", state.address) })
            },
        )
    }

    fn own_message(&self, channel: &str, ts: &str, refusal: Refusal) -> Result<(), Refusal> {
        match self.lock().message(channel, ts)?.message.user.as_deref() {
            Some(ME) => Ok(()),
            _ => Err(refusal),
        }
    }
}

fn messages_reply(
    all: &[Message],
    limit: u32,
    cursor: Option<&str>,
) -> Result<MessagesReply, Refusal> {
    let (messages, response_metadata) = page(all, limit, cursor)?;
    let has_more = !response_metadata.next_cursor.is_empty();
    Ok(MessagesReply { messages, has_more, response_metadata })
}

fn parse_blocks(text: &str) -> Result<Vec<Block>, Refusal> {
    serde_json::from_str(text).map_err(|_| "invalid_blocks")
}

fn blocks_as_text(blocks: &[Block]) -> String {
    let mut out = String::new();
    for Block::RichText { elements } in blocks {
        for Section::RichTextSection { elements } in elements {
            for element in elements {
                match element {
                    Element::Text { text } => out.push_str(&escape(text)),
                    Element::User { user_id } => out.push_str(&format!("<@{user_id}>")),
                }
            }
        }
    }
    out
}

fn refusal(error: &str) -> Response {
    axum_json(&json!({ "ok": false, "error": error }))
}

fn axum_json(value: &Value) -> Response {
    ([("content-type", "application/json")], value.to_string()).into_response()
}

async fn call(
    Shared(mock): Shared<Mock>,
    Path(method): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let token = if method == AppsConnectionsOpen::NAME { APP_TOKEN } else { TOKEN };
    let sent = headers.get(AUTHORIZATION).and_then(|v| v.to_str().ok()).unwrap_or_default();
    if sent != format!("Bearer {token}") || mock.lock().revoked {
        return refusal("invalid_auth");
    }
    match mock.dispatch(&method, &body) {
        Ok(mut reply) => {
            reply["ok"] = Value::Bool(true);
            axum_json(&reply)
        }
        Err(error) => refusal(error),
    }
}

async fn upload(Shared(mock): Shared<Mock>, Path(id): Path<String>, body: Bytes) -> Response {
    match mock.lock().files.get_mut(&id) {
        Some(stored) => {
            stored.bytes = body.to_vec();
            format!("OK - {}", body.len()).into_response()
        }
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn download(
    Shared(mock): Shared<Mock>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let sent = headers.get(AUTHORIZATION).and_then(|v| v.to_str().ok()).unwrap_or_default();
    if sent != format!("Bearer {TOKEN}") {
        // Slack sends browsers to its sign-in page instead of refusing.
        return (StatusCode::FOUND, [("location", "https://slack.com/")]).into_response();
    }
    match mock.lock().files.get(&id) {
        Some(stored) => stored.bytes.clone().into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn link(
    Shared(mock): Shared<Mock>,
    Path(ticket): Path<String>,
    upgrade: WebSocketUpgrade,
) -> Response {
    if !mock.lock().tickets.remove(&ticket) {
        return StatusCode::FORBIDDEN.into_response();
    }
    upgrade.on_upgrade(move |socket| serve_socket(mock, socket))
}

async fn serve_socket(mock: Mock, mut socket: WebSocket) {
    let (sender, mut commands) = mpsc::unbounded_channel();
    let _ = sender.send(Command::Send(to_json(&Envelope::Hello {})));
    {
        let mut state = mock.lock();
        // Slack repeats what the last connection did not acknowledge.
        for (_, text) in &state.unanswered {
            let _ = sender.send(Command::Send(text.clone()));
        }
        state.socket = Some(sender);
        state.connections += 1;
    }
    mock.changed.notify_waiters();
    loop {
        tokio::select! {
            command = commands.recv() => match command {
                Some(Command::Send(text)) => {
                    if socket.send(Frame::Text(text.into())).await.is_err() {
                        return;
                    }
                }
                Some(Command::Drop) => return,
                // A newer connection took over; this one only listens for
                // late acknowledgements until the client closes it.
                None => match socket.recv().await {
                    Some(Ok(frame)) => acknowledge(&mock, frame),
                    _ => return,
                },
            },
            frame = socket.recv() => match frame {
                Some(Ok(frame)) => acknowledge(&mock, frame),
                _ => return,
            },
        }
    }
}

fn acknowledge(mock: &Mock, frame: Frame) {
    let Frame::Text(text) = frame else { return };
    if let Ok(ack) = serde_json::from_str::<Ack>(&text) {
        mock.lock().unanswered.retain(|(id, _)| *id != ack.envelope_id);
    }
}
