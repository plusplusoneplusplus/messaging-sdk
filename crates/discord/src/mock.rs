//! Discord in memory, for tests: the REST routes in [`wire`](crate::wire),
//! attachment downloads and the Gateway with sessions that can be resumed.
//!
//! [`MockServer::controller`] sets servers up, acts as other people and makes
//! requests fail.

use crate::text;
use crate::wire::*;
use axum::{
    body::Bytes,
    extract::{
        ws::{CloseFrame, Message as Frame, WebSocket, WebSocketUpgrade},
        DefaultBodyLimit, FromRequest, Multipart, Path, Query, Request, State as Shared,
    },
    http::{header::AUTHORIZATION, StatusCode},
    middleware::{from_fn_with_state, Next},
    response::{IntoResponse, Response},
    routing::{get, post, put},
    Json, Router,
};
use chrono::Utc;
use messaging_core::Draft;
use messaging_testkit::{Controls, Fault, Loopback};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::{mpsc, Notify};

pub const TOKEN: &str = "mock-token";
/// The bot the mock's token belongs to.
pub const ME: &str = "100000000000000001";

struct Room {
    guild: Option<String>,
    channel: Channel,
    /// Oldest first.
    messages: Vec<Posted>,
    typing: usize,
}

/// A message as the server keeps it.
#[derive(Clone)]
pub struct Posted {
    /// Its `reactions` are empty; see the field below.
    pub message: Message,
    /// Emoji key (the character, or `name:id`) and user id.
    pub reactions: Vec<(String, String)>,
    /// What the bot sent as `allowed_mentions`.
    pub allowed_mentions: Option<AllowedMentions>,
}

struct Session {
    intents: u32,
    /// Every event so far with its sequence number, for resuming.
    log: Vec<(u64, String)>,
    socket: Option<mpsc::UnboundedSender<Command>>,
}

enum Command {
    Send(String),
    Close(u16),
    Drop,
}

struct State {
    address: String,
    revoked: bool,
    content_allowed: bool,
    ignore_heartbeats: bool,
    heartbeat: Duration,
    next_id: u64,
    users: BTreeMap<String, User>,
    guilds: BTreeMap<String, Guild>,
    rooms: BTreeMap<String, Room>,
    files: HashMap<String, Vec<u8>>,
    sessions: BTreeMap<String, Session>,
    identified: usize,
    resumed: usize,
}

#[derive(Clone)]
struct Mock {
    state: Arc<Mutex<State>>,
    controls: Controls,
    changed: Arc<Notify>,
}

/// A running mock Discord. Dropping it stops the server.
pub struct MockServer {
    mock: Mock,
    server: Loopback,
}

impl MockServer {
    /// Starts with only the bot ([`ME`]), in no server.
    pub async fn start() -> Self {
        let state = State {
            address: String::new(),
            revoked: false,
            content_allowed: true,
            ignore_heartbeats: false,
            heartbeat: Duration::from_millis(41_250),
            next_id: 0,
            users: BTreeMap::new(),
            guilds: BTreeMap::new(),
            rooms: BTreeMap::new(),
            files: HashMap::new(),
            sessions: BTreeMap::new(),
            identified: 0,
            resumed: 0,
        };
        let mock = Mock {
            state: Arc::new(Mutex::new(state)),
            controls: Controls::default(),
            changed: Arc::default(),
        };
        let shared = mock.clone();
        let server = Loopback::start(move |address| {
            shared.lock().address = address.to_string();
            let api = Router::new()
                .route(routes::ME, get(me))
                .route(routes::MY_CHANNELS, post(open_direct))
                .route(routes::MY_GUILDS, get(guilds))
                .route(routes::GUILD_CHANNELS, get(guild_channels))
                .route(routes::ACTIVE_THREADS, get(active_threads))
                .route(routes::MESSAGES, get(history).post(create_message))
                .route(routes::MESSAGE, get(message).patch(edit_message).delete(delete_message))
                .route(routes::MY_REACTION, put(add_reaction).delete(remove_reaction))
                .route(routes::TYPING, post(typing))
                .route(routes::GATEWAY, get(gateway))
                .layer(from_fn_with_state(shared.clone(), authorize))
                .layer(DefaultBodyLimit::max(25 * 1024 * 1024));
            let router = Router::new()
                .nest("/api/v10", api)
                .route("/attachments/{id}", get(download))
                .route("/gateway/", get(connect))
                .route("/resume/", get(connect));
            let controls = shared.controls.clone();
            controls.wrap(router.with_state(shared))
        })
        .await;
        let out = Self { mock, server };
        out.controller().add_user(ME, "CoC");
        out.mock.lock().users.get_mut(ME).expect("just added").bot = true;
        out
    }

    /// For [`DiscordOptions::base_url`](crate::DiscordOptions).
    pub fn base_url(&self) -> String {
        format!("{}/api/v10", self.server.url())
    }

    pub fn controller(&self) -> Controller {
        Controller(self.mock.clone())
    }
}

/// Sets up and drives a [`MockServer`]. Ids are strings of digits.
#[derive(Clone)]
pub struct Controller(Mock);

impl Controller {
    /// Request log and fault injection. API paths start with `/api/v10`.
    pub fn controls(&self) -> &Controls {
        &self.0.controls
    }

    pub fn add_user(&self, id: &str, name: &str) {
        let user = User {
            id: id.into(),
            username: name.to_lowercase().replace(' ', "."),
            global_name: Some(name.into()),
            bot: false,
        };
        self.0.lock().users.insert(id.into(), user);
    }

    pub fn add_server(&self, id: &str, name: &str) {
        self.0.lock().guilds.insert(id.into(), Guild { id: id.into(), name: name.into() });
    }

    /// `kind` is one of [`channel_type`].
    pub fn add_channel(&self, server: &str, id: &str, name: &str, kind: u8) {
        let channel =
            Channel { id: id.into(), kind, name: Some(name.into()), ..Channel::default() };
        self.0.lock().add_room(Some(server.into()), channel);
    }

    /// A direct message `user` opened with the bot.
    pub fn add_direct_message(&self, id: &str, user: &str) {
        let mut state = self.0.lock();
        let recipients = vec![state.users[user].clone()];
        let kind = channel_type::DIRECT;
        state.add_room(None, Channel { id: id.into(), kind, recipients, ..Channel::default() });
    }

    /// Someone writes `text`, in Discord's Markdown (see [`escape_text`]).
    /// Returns the message's id.
    pub fn post(&self, channel: &str, user: &str, text: &str) -> String {
        self.post_with(channel, user, text, |_| {})
    }

    /// Like [`Self::post`], with changes to the message before it is stored.
    pub fn post_with(
        &self,
        channel: &str,
        user: &str,
        text: &str,
        change: impl FnOnce(&mut Message),
    ) -> String {
        let mut message = self.0.lock().draft(channel, user, text);
        change(&mut message);
        self.0.publish(message, None).id
    }

    pub fn share_file(
        &self,
        channel: &str,
        user: &str,
        name: &str,
        content_type: &str,
        bytes: &[u8],
    ) -> String {
        let file = self.0.lock().add_file(name, Some(content_type.into()), bytes.to_vec());
        self.post_with(channel, user, "", |message| message.attachments.push(file))
    }

    pub fn edit(&self, channel: &str, message: &str, text: &str) {
        self.0.edit(channel, message, text, None).ok().expect("the message exists");
    }

    /// Discord finishes a link preview: an update that is not an edit.
    pub fn add_preview(&self, channel: &str, message: &str) {
        let shown = self.0.lock().find(channel, message).ok().expect("it exists").message.clone();
        self.0.emit("MESSAGE_UPDATE", channel, &shown);
    }

    pub fn delete(&self, channel: &str, message: &str) {
        self.0.delete(channel, message).ok().expect("the message exists");
    }

    /// A moderator deletes several at once.
    pub fn delete_many(&self, channel: &str, messages: &[&str]) {
        let ids: Vec<String> = messages.iter().map(|m| m.to_string()).collect();
        if let Some(room) = self.0.lock().rooms.get_mut(channel) {
            room.messages.retain(|m| !ids.contains(&m.message.id));
        }
        let event = MessageDeleteBulk { ids, channel_id: channel.into() };
        self.0.emit("MESSAGE_DELETE_BULK", channel, &event);
    }

    /// `emoji` is the character, or `name:id` for a server's own.
    pub fn react(&self, channel: &str, message: &str, user: &str, emoji: &str, added: bool) {
        self.0.react(channel, message, user, emoji, added).ok().expect("the message exists");
    }

    /// Oldest first.
    pub fn messages(&self, channel: &str) -> Vec<Posted> {
        self.0.lock().rooms.get(channel).map(|r| r.messages.clone()).unwrap_or_default()
    }

    pub fn file(&self, id: &str) -> Option<Vec<u8>> {
        self.0.lock().files.get(id).cloned()
    }

    /// How often the bot showed as typing.
    pub fn typing(&self, channel: &str) -> usize {
        self.0.lock().rooms.get(channel).map_or(0, |r| r.typing)
    }

    /// Refuses the token from now on.
    pub fn revoke(&self) {
        self.0.lock().revoked = true;
    }

    /// Whether the app has the Message Content intent switched on.
    pub fn allow_message_content(&self, allowed: bool) {
        self.0.lock().content_allowed = allowed;
    }

    /// Refuses the next request like Discord does, with its own error code.
    pub fn refuse_next(&self, method: &str, path: &str, status: u16, code: i64) {
        let body = json!({ "message": "refused", "code": code }).to_string();
        self.0.controls.fail_next(method, path, Fault::status(status, body));
    }

    /// The wait is only in the body, as for a limit shared with other bots.
    pub fn rate_limit_next(&self, method: &str, path: &str, wait: Duration) {
        let body = json!({
            "message": "You are being rate limited.",
            "retry_after": wait.as_secs_f64(),
            "global": false,
        });
        self.0.controls.fail_next(method, path, Fault::status(429, body.to_string()));
    }

    /// For Gateway connections made from now on.
    pub fn set_heartbeat(&self, interval: Duration) {
        self.0.lock().heartbeat = interval;
    }

    /// Stops answering heartbeats, like a connection that died silently.
    pub fn ignore_heartbeats(&self, ignore: bool) {
        self.0.lock().ignore_heartbeats = ignore;
    }

    /// Cuts every live connection without a goodbye. Sessions stay.
    pub fn drop_sockets(&self) {
        self.0.command(|| Command::Drop);
    }

    pub fn close_sockets(&self, code: u16) {
        self.0.command(|| Command::Close(code));
    }

    /// Asks every client to connect again.
    pub fn ask_to_reconnect(&self) {
        self.send_raw(&frame(op::RECONNECT, Value::Null));
    }

    /// Forgets sessions, so that resuming one fails.
    pub fn forget_sessions(&self) {
        self.0.lock().sessions.clear();
    }

    /// Sends any text on every live connection.
    pub fn send_raw(&self, text: &str) {
        self.0.command(|| Command::Send(text.into()));
    }

    /// How many sessions were started, and how often one was resumed.
    pub fn sessions(&self) -> (usize, usize) {
        let state = self.0.lock();
        (state.identified, state.resumed)
    }

    /// Waits until that many sessions were started and resumed in total.
    pub async fn connected(&self, started: usize, resumed: usize) {
        loop {
            let changed = self.0.changed.notified();
            let now = self.sessions();
            if now.0 >= started && now.1 >= resumed {
                return;
            }
            let _ = tokio::time::timeout(Duration::from_millis(100), changed).await;
        }
    }
}

/// Plain text as someone would have to type it for it to show literally.
pub fn escape_text(plain: &str) -> String {
    text::compose(&Draft::text(plain))
}

/// What people read when Discord shows a message.
pub fn shown_text(message: &Message) -> String {
    text::plain(&message.content, &message.mentions)
}

struct Refusal(u16, i64, &'static str);

const UNKNOWN_CHANNEL: Refusal = Refusal(404, 10003, "Unknown Channel");
const UNKNOWN_MESSAGE: Refusal = Refusal(404, 10008, "Unknown Message");
const UNKNOWN_EMOJI: Refusal = Refusal(400, 10014, "Unknown Emoji");
const NOT_YOURS: Refusal = Refusal(403, 50005, "Cannot edit a message authored by another user");
const EMPTY: Refusal = Refusal(400, 50006, "Cannot send an empty message");
const INVALID: Refusal = Refusal(400, 50035, "Invalid Form Body");

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        let status = StatusCode::from_u16(self.0).expect("a real status");
        let body = ApiError { code: self.1, message: self.2.into(), retry_after: None };
        (status, Json(body)).into_response()
    }
}

type Answer<T> = Result<Json<T>, Refusal>;

fn frame(op: u8, d: Value) -> String {
    to_json(&Payload { op, d, s: None, t: None })
}

fn to_json<T: Serialize>(value: &T) -> String {
    serde_json::to_string(value).expect("wire types serialize")
}

fn emoji(key: &str) -> Emoji {
    match key.split_once(':') {
        Some((name, id)) => Emoji { id: Some(id.into()), name: Some(name.into()) },
        None => Emoji { id: None, name: Some(key.into()) },
    }
}

/// Users named by `<@id>` tokens that no backslash cancels.
fn mentioned(text: &str) -> Vec<&str> {
    text.match_indices("<@")
        .filter(|(at, _)| !text[..*at].ends_with('\\'))
        .filter_map(|(at, _)| text[at + 2..].split_once('>'))
        .map(|(id, _)| id)
        .collect()
}

impl State {
    /// Snowflakes made now, always increasing.
    fn new_id(&mut self) -> String {
        let now = (Utc::now().timestamp_millis() - EPOCH_MS) as u64;
        self.next_id = (self.next_id + 1).max(now << 22);
        self.next_id.to_string()
    }

    fn add_room(&mut self, guild: Option<String>, channel: Channel) {
        let id = channel.id.clone();
        self.rooms.insert(id, Room { guild, channel, messages: vec![], typing: 0 });
    }

    fn room(&mut self, channel: &str) -> Result<&mut Room, Refusal> {
        self.rooms.get_mut(channel).ok_or(UNKNOWN_CHANNEL)
    }

    fn find(&mut self, channel: &str, message: &str) -> Result<&mut Posted, Refusal> {
        let room = self.room(channel)?;
        room.messages.iter_mut().find(|m| m.message.id == message).ok_or(UNKNOWN_MESSAGE)
    }

    fn mentions(&self, text: &str, allowed: Option<&AllowedMentions>) -> Vec<User> {
        mentioned(text)
            .into_iter()
            .filter(|id| allowed.is_none_or(|a| a.users.iter().any(|u| u == id)))
            .filter_map(|id| self.users.get(id).cloned())
            .collect()
    }

    fn draft(&mut self, channel: &str, author: &str, text: &str) -> Message {
        Message {
            id: self.new_id(),
            channel_id: channel.into(),
            author: self.users[author].clone(),
            content: text.into(),
            timestamp: Utc::now(),
            edited_timestamp: None,
            kind: message_type::DEFAULT,
            mentions: self.mentions(text, None),
            attachments: vec![],
            reactions: vec![],
            message_reference: None,
            webhook_id: None,
            guild_id: None,
        }
    }

    fn add_file(&mut self, name: &str, content_type: Option<String>, bytes: Vec<u8>) -> Attachment {
        let id = self.new_id();
        let file = Attachment {
            filename: name.into(),
            content_type,
            size: bytes.len() as u64,
            url: format!("http://{}/attachments/{id}", self.address),
            id: id.clone(),
        };
        self.files.insert(id, bytes);
        file
    }
}

/// A message as history shows it to the bot.
fn view(posted: &Posted) -> Message {
    let mut message = posted.message.clone();
    let mut counts: Vec<Reaction> = vec![];
    for (key, user) in &posted.reactions {
        let emoji = emoji(key);
        let at = counts.iter().position(|r| r.emoji == emoji).unwrap_or_else(|| {
            counts.push(Reaction { count: 0, me: false, emoji });
            counts.len() - 1
        });
        counts[at].count += 1;
        counts[at].me |= user == ME;
    }
    message.reactions = counts;
    message
}

impl Mock {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("mock state")
    }

    fn command(&self, make: impl Fn() -> Command) {
        for session in self.lock().sessions.values() {
            if let Some(socket) = &session.socket {
                let _ = socket.send(make());
            }
        }
    }

    /// Tells every session about something that happened in `channel`.
    fn emit<T: Serialize>(&self, name: &str, channel: &str, event: &T) {
        let mut state = self.lock();
        let guild = state.rooms.get(channel).and_then(|r| r.guild.clone());
        let mut data = serde_json::to_value(event).expect("wire types serialize");
        if let Some(guild) = &guild {
            data["guild_id"] = json!(guild);
        }
        for session in state.sessions.values_mut() {
            let mut data = data.clone();
            // Discord blanks what the app has no right to read.
            let named = |m: &Value| m["id"] == ME;
            let readable = guild.is_none()
                || session.intents & intents::MESSAGE_CONTENT != 0
                || data["author"]["id"] == ME
                || data["mentions"].as_array().is_some_and(|m| m.iter().any(named));
            if name.starts_with("MESSAGE_") && data.get("content").is_some() && !readable {
                data["content"] = json!("");
                data["attachments"] = json!([]);
            }
            session.dispatch(name, data);
        }
    }

    fn publish(&self, message: Message, allowed_mentions: Option<AllowedMentions>) -> Message {
        {
            let mut state = self.lock();
            let room = state.room(&message.channel_id).ok().expect("the channel exists");
            room.channel.last_message_id = Some(message.id.clone());
            room.messages.push(Posted {
                message: message.clone(),
                reactions: vec![],
                allowed_mentions,
            });
        }
        self.emit("MESSAGE_CREATE", &message.channel_id, &message);
        message
    }

    fn edit(
        &self,
        channel: &str,
        id: &str,
        text: &str,
        allowed: Option<AllowedMentions>,
    ) -> Result<Message, Refusal> {
        let shown = {
            let mut state = self.lock();
            let mentions = state.mentions(text, allowed.as_ref());
            let posted = state.find(channel, id)?;
            posted.message.content = text.into();
            posted.message.edited_timestamp = Some(Utc::now());
            posted.message.mentions = mentions;
            posted.allowed_mentions = allowed;
            view(posted)
        };
        self.emit("MESSAGE_UPDATE", channel, &shown);
        Ok(shown)
    }

    fn delete(&self, channel: &str, id: &str) -> Result<(), Refusal> {
        {
            let mut state = self.lock();
            state.find(channel, id)?;
            state.room(channel)?.messages.retain(|m| m.message.id != id);
        }
        let event = MessageDelete { id: id.into(), channel_id: channel.into() };
        self.emit("MESSAGE_DELETE", channel, &event);
        Ok(())
    }

    fn react(
        &self,
        channel: &str,
        message: &str,
        user: &str,
        key: &str,
        added: bool,
    ) -> Result<(), Refusal> {
        // A word is no emoji; a server's own is `name:id`.
        if key.is_ascii() && !key.contains(':') {
            return Err(UNKNOWN_EMOJI);
        }
        {
            let mut state = self.lock();
            let reactions = &mut state.find(channel, message)?.reactions;
            let entry = (key.to_owned(), user.to_owned());
            // Repeating either request is fine and changes nothing.
            if reactions.contains(&entry) == added {
                return Ok(());
            }
            match added {
                true => reactions.push(entry),
                false => reactions.retain(|r| *r != entry),
            }
        }
        let name = if added { "MESSAGE_REACTION_ADD" } else { "MESSAGE_REACTION_REMOVE" };
        let event = ReactionEvent {
            user_id: user.into(),
            channel_id: channel.into(),
            message_id: message.into(),
            emoji: emoji(key),
        };
        self.emit(name, channel, &event);
        Ok(())
    }
}

impl Session {
    fn dispatch(&mut self, name: &str, d: Value) {
        let s = self.log.last().map_or(1, |(seq, _)| seq + 1);
        let payload = Payload { op: op::DISPATCH, d, s: Some(s), t: Some(name.into()) };
        let text = to_json(&payload);
        self.log.push((s, text.clone()));
        if let Some(socket) = &self.socket {
            let _ = socket.send(Command::Send(text));
        }
    }
}

async fn authorize(Shared(mock): Shared<Mock>, request: Request, next: Next) -> Response {
    let sent = request.headers().get(AUTHORIZATION).and_then(|v| v.to_str().ok());
    if sent != Some(&format!("Bot {TOKEN}")) || mock.lock().revoked {
        return Refusal(401, 0, "401: Unauthorized").into_response();
    }
    next.run(request).await
}

async fn me(Shared(mock): Shared<Mock>) -> Json<User> {
    Json(mock.lock().users[ME].clone())
}

async fn open_direct(
    Shared(mock): Shared<Mock>,
    Json(request): Json<CreateDirect>,
) -> Answer<Channel> {
    let mut state = mock.lock();
    let user = state.users.get(&request.recipient_id).cloned().ok_or(INVALID)?;
    let open = state.rooms.values().find(|r| {
        r.channel.kind == channel_type::DIRECT
            && r.channel.recipients.iter().any(|u| u.id == user.id)
    });
    if let Some(room) = open {
        return Ok(Json(room.channel.clone()));
    }
    let channel = Channel {
        id: state.new_id(),
        kind: channel_type::DIRECT,
        recipients: vec![user],
        ..Channel::default()
    };
    state.add_room(None, channel.clone());
    Ok(Json(channel))
}

#[derive(Deserialize)]
struct Paging {
    limit: Option<usize>,
    before: Option<String>,
    after: Option<String>,
}

fn number(id: &str) -> u64 {
    id.parse().unwrap_or_default()
}

async fn guilds(Shared(mock): Shared<Mock>, Query(paging): Query<Paging>) -> Answer<Vec<Guild>> {
    let limit = paging.limit.unwrap_or(200);
    if !(1..=200).contains(&limit) {
        return Err(INVALID);
    }
    let after = number(paging.after.as_deref().unwrap_or("0"));
    let mut all: Vec<_> = mock.lock().guilds.values().cloned().collect();
    all.sort_by_key(|g| number(&g.id));
    Ok(Json(all.into_iter().filter(|g| number(&g.id) > after).take(limit).collect()))
}

fn is_thread(kind: u8) -> bool {
    use channel_type::*;
    matches!(kind, ANNOUNCEMENT_THREAD | PUBLIC_THREAD | PRIVATE_THREAD)
}

fn channels(mock: &Mock, guild: &str, threads: bool) -> Result<Vec<Channel>, Refusal> {
    let state = mock.lock();
    if !state.guilds.contains_key(guild) {
        return Err(Refusal(404, 10004, "Unknown Guild"));
    }
    Ok(state
        .rooms
        .values()
        .filter(|r| r.guild.as_deref() == Some(guild) && is_thread(r.channel.kind) == threads)
        .map(|r| r.channel.clone())
        .collect())
}

async fn guild_channels(
    Shared(mock): Shared<Mock>,
    Path(guild): Path<String>,
) -> Answer<Vec<Channel>> {
    channels(&mock, &guild, false).map(Json)
}

async fn active_threads(Shared(mock): Shared<Mock>, Path(guild): Path<String>) -> Answer<Threads> {
    Ok(Json(Threads { threads: channels(&mock, &guild, true)? }))
}

async fn history(
    Shared(mock): Shared<Mock>,
    Path(channel): Path<String>,
    Query(paging): Query<Paging>,
) -> Answer<Vec<Message>> {
    let limit = paging.limit.unwrap_or(50);
    if !(1..=100).contains(&limit) {
        return Err(INVALID);
    }
    let before = paging.before.as_deref().map_or(u64::MAX, number);
    let mut state = mock.lock();
    let messages = state.room(&channel)?.messages.iter().rev();
    Ok(Json(messages.filter(|m| number(&m.message.id) < before).take(limit).map(view).collect()))
}

async fn message(
    Shared(mock): Shared<Mock>,
    Path((channel, id)): Path<(String, String)>,
) -> Answer<Message> {
    Ok(Json(view(mock.lock().find(&channel, &id)?)))
}

type Upload = (String, Option<String>, Vec<u8>);

/// The JSON body, and files by the number in their part's name.
async fn read_message(request: Request) -> Option<(CreateMessage, BTreeMap<u32, Upload>)> {
    let kind = request.headers().get("content-type")?.to_str().ok()?.to_owned();
    if !kind.starts_with("multipart/form-data") {
        let body = Bytes::from_request(request, &()).await.ok()?;
        return Some((serde_json::from_slice(&body).ok()?, BTreeMap::new()));
    }
    let mut form = Multipart::from_request(request, &()).await.ok()?;
    let (mut body, mut files) = (None, BTreeMap::new());
    while let Some(field) = form.next_field().await.ok()? {
        let name = field.name()?.to_owned();
        if name == "payload_json" {
            body = serde_json::from_slice(&field.bytes().await.ok()?).ok();
        } else {
            let id = name.strip_prefix("files[")?.strip_suffix(']')?.parse().ok()?;
            let filename = field.file_name()?.to_owned();
            let kind = field.content_type().map(ToOwned::to_owned);
            files.insert(id, (filename, kind, field.bytes().await.ok()?.to_vec()));
        }
    }
    Some((body?, files))
}

async fn create_message(
    Shared(mock): Shared<Mock>,
    Path(channel): Path<String>,
    request: Request,
) -> Answer<Message> {
    let (body, mut files) = read_message(request).await.ok_or(INVALID)?;
    if body.content.chars().count() > 2000 {
        return Err(INVALID);
    }
    if body.content.trim().is_empty() && files.is_empty() {
        return Err(EMPTY);
    }
    let message = {
        let mut state = mock.lock();
        state.room(&channel)?;
        let mut message = state.draft(&channel, ME, &body.content);
        message.mentions = state.mentions(&body.content, Some(&body.allowed_mentions));
        if let Some(reference) = &body.message_reference {
            let target = reference.message_id.as_deref().unwrap_or_default();
            let author = state.find(&channel, target).map_err(|_| INVALID)?.message.author.clone();
            message.kind = message_type::REPLY;
            message.message_reference = Some(MessageReference {
                message_id: Some(target.into()),
                fail_if_not_exists: None,
            });
            if body.allowed_mentions.replied_user {
                message.mentions.push(author);
            }
        }
        for described in &body.attachments {
            let (_, kind, bytes) = files.remove(&described.id).ok_or(INVALID)?;
            message.attachments.push(state.add_file(&described.filename, kind, bytes));
        }
        message
    };
    Ok(Json(mock.publish(message, Some(body.allowed_mentions))))
}

async fn edit_message(
    Shared(mock): Shared<Mock>,
    Path((channel, id)): Path<(String, String)>,
    Json(body): Json<EditMessage>,
) -> Answer<Message> {
    if mock.lock().find(&channel, &id)?.message.author.id != ME {
        return Err(NOT_YOURS);
    }
    mock.edit(&channel, &id, &body.content, Some(body.allowed_mentions)).map(Json)
}

/// The mock's bot is no moderator: it can delete only its own messages.
async fn delete_message(
    Shared(mock): Shared<Mock>,
    Path((channel, id)): Path<(String, String)>,
) -> Result<StatusCode, Refusal> {
    if mock.lock().find(&channel, &id)?.message.author.id != ME {
        return Err(Refusal(403, 50013, "Missing Permissions"));
    }
    mock.delete(&channel, &id).map(|()| StatusCode::NO_CONTENT)
}

async fn add_reaction(
    Shared(mock): Shared<Mock>,
    Path((channel, id, emoji)): Path<(String, String, String)>,
) -> Result<StatusCode, Refusal> {
    mock.react(&channel, &id, ME, &emoji, true).map(|()| StatusCode::NO_CONTENT)
}

async fn remove_reaction(
    Shared(mock): Shared<Mock>,
    Path((channel, id, emoji)): Path<(String, String, String)>,
) -> Result<StatusCode, Refusal> {
    mock.react(&channel, &id, ME, &emoji, false).map(|()| StatusCode::NO_CONTENT)
}

async fn typing(
    Shared(mock): Shared<Mock>,
    Path(channel): Path<String>,
) -> Result<StatusCode, Refusal> {
    mock.lock().room(&channel)?.typing += 1;
    let event = TypingStart { channel_id: channel.clone(), user_id: ME.into() };
    mock.emit("TYPING_START", &channel, &event);
    Ok(StatusCode::NO_CONTENT)
}

async fn gateway(Shared(mock): Shared<Mock>) -> Json<GatewayBot> {
    Json(GatewayBot { url: format!("ws://{}/gateway", mock.lock().address) })
}

async fn download(
    Shared(mock): Shared<Mock>,
    Path(id): Path<String>,
    request: Request,
) -> Response {
    // The real file host has no use for the token, so it must not get it.
    if request.headers().contains_key(AUTHORIZATION) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    match mock.lock().files.get(&id) {
        Some(bytes) => bytes.clone().into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

#[derive(Deserialize)]
struct Version {
    v: u8,
    encoding: String,
}

async fn connect(
    Shared(mock): Shared<Mock>,
    Query(version): Query<Version>,
    upgrade: WebSocketUpgrade,
) -> Response {
    if version.v != 10 || version.encoding != "json" {
        return StatusCode::BAD_REQUEST.into_response();
    }
    upgrade.on_upgrade(move |socket| async move { serve_socket(mock, socket).await })
}

async fn serve_socket(mock: Mock, mut socket: WebSocket) {
    let (sender, mut commands) = mpsc::unbounded_channel();
    let hello = Hello { heartbeat_interval: mock.lock().heartbeat.as_millis() as u64 };
    let _ = sender.send(Command::Send(frame(op::HELLO, json!(hello))));
    loop {
        tokio::select! {
            command = commands.recv() => match command {
                Some(Command::Send(text)) => {
                    if socket.send(Frame::Text(text.into())).await.is_err() {
                        return;
                    }
                }
                Some(Command::Close(code)) => {
                    let close = CloseFrame { code, reason: "".into() };
                    let _ = socket.send(Frame::Close(Some(close))).await;
                    return;
                }
                Some(Command::Drop) | None => return,
            },
            frame = socket.recv() => match frame {
                Some(Ok(Frame::Text(text))) => receive(&mock, &sender, &text),
                Some(Ok(_)) => {}
                _ => return,
            },
        }
    }
}

fn parse<T: DeserializeOwned>(value: Value) -> Option<T> {
    serde_json::from_value(value).ok()
}

fn receive(mock: &Mock, sender: &mpsc::UnboundedSender<Command>, text: &str) {
    let close = |code| {
        let _ = sender.send(Command::Close(code));
    };
    let Ok(payload) = serde_json::from_str::<Payload>(text) else { return close(4002) };
    let mut state = mock.lock();
    match payload.op {
        op::HEARTBEAT if state.ignore_heartbeats => {}
        op::HEARTBEAT => {
            let _ = sender.send(Command::Send(frame(op::HEARTBEAT_ACK, Value::Null)));
        }
        op::IDENTIFY => {
            let Some(identify) = parse::<Identify>(payload.d) else { return close(4002) };
            if identify.token != TOKEN || state.revoked {
                return close(4004);
            }
            if identify.intents & intents::MESSAGE_CONTENT != 0 && !state.content_allowed {
                return close(4014);
            }
            let session_id = format!("session-{}", state.new_id());
            let ready = Ready {
                session_id: session_id.clone(),
                resume_gateway_url: format!("ws://{}/resume", state.address),
            };
            let mut session =
                Session { intents: identify.intents, log: vec![], socket: Some(sender.clone()) };
            session.dispatch("READY", json!(ready));
            state.sessions.insert(session_id, session);
            state.identified += 1;
        }
        op::RESUME => {
            let Some(resume) = parse::<Resume>(payload.d) else { return close(4002) };
            if resume.token != TOKEN || state.revoked {
                return close(4004);
            }
            let Some(session) = state.sessions.get_mut(&resume.session_id) else {
                let _ = sender.send(Command::Send(frame(op::INVALID_SESSION, json!(false))));
                return;
            };
            for (_, missed) in session.log.iter().filter(|(seq, _)| *seq > resume.seq) {
                let _ = sender.send(Command::Send(missed.clone()));
            }
            session.socket = Some(sender.clone());
            session.dispatch("RESUMED", json!({}));
            state.resumed += 1;
        }
        _ => return close(4001),
    }
    drop(state);
    mock.changed.notify_waiters();
}
