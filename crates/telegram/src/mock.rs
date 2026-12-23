//! The Bot API in memory, for tests: the methods in [`wire`](crate::wire),
//! file downloads and long polling with updates kept until confirmed.
//!
//! [`MockServer::controller`] sets chats up, acts as other people and makes
//! requests fail.

use crate::wire::*;
use axum::{
    extract::{DefaultBodyLimit, FromRequest, Multipart, Path, Request, State as Shared},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use messaging_testkit::{Controls, Fault, Loopback};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::Notify;

pub const TOKEN: &str = "1001:mock-token";
/// The bot the mock's token belongs to, and its username.
pub const ME: i64 = 1001;
pub const USERNAME: &str = "coc_mock_bot";

/// Some of the emoji Telegram accepts as reactions.
const REACTIONS: [&str; 6] = ["👍", "👎", "❤", "🔥", "🎉", "👀"];

/// A message as the server keeps it.
#[derive(Clone)]
pub struct Posted {
    pub message: Message,
    pub reactions: Vec<(ReactionType, i64)>,
}

#[derive(Default)]
struct Room {
    chat: Chat,
    /// Oldest first.
    messages: Vec<Posted>,
    typing: usize,
}

#[derive(Default)]
struct State {
    revoked: bool,
    webhook: bool,
    clock: i64,
    next_update: i64,
    users: BTreeMap<i64, User>,
    rooms: BTreeMap<i64, Room>,
    files: HashMap<String, (File, Vec<u8>)>,
    updates: Vec<Value>,
    /// Bumped to end waiting polls: a new reader, or a cut connection.
    reader: usize,
    cut: usize,
    waiting: usize,
}

#[derive(Clone, Default)]
struct Mock {
    state: Arc<Mutex<State>>,
    controls: Controls,
    changed: Arc<Notify>,
}

/// A running mock Bot API. Dropping it stops the server.
pub struct MockServer {
    mock: Mock,
    server: Loopback,
}

impl MockServer {
    /// Starts with only the bot ([`ME`]), in no chat.
    pub async fn start() -> Self {
        let mock = Mock::default();
        let shared = mock.clone();
        let server = Loopback::start(move |_| {
            let router = Router::new()
                .route("/{bot}/{method}", post(call))
                .route("/file/{bot}/documents/{id}", get(download))
                .layer(DefaultBodyLimit::max(52 * 1024 * 1024));
            let controls = shared.controls.clone();
            controls.wrap(router.with_state(shared))
        })
        .await;
        mock.lock().users.insert(
            ME,
            User {
                id: ME,
                is_bot: true,
                first_name: "CoC".into(),
                last_name: None,
                username: Some(USERNAME.into()),
            },
        );
        Self { mock, server }
    }

    /// For [`TelegramOptions::base_url`](crate::TelegramOptions).
    pub fn base_url(&self) -> String {
        self.server.url()
    }

    pub fn controller(&self) -> Controller {
        Controller(self.mock.clone())
    }
}

/// Sets up and drives a [`MockServer`].
#[derive(Clone)]
pub struct Controller(Mock);

impl Controller {
    /// Request log and fault injection. Paths are `/bot<token>/<method>`.
    pub fn controls(&self) -> &Controls {
        &self.0.controls
    }

    pub fn add_user(&self, id: i64, first_name: &str, last_name: Option<&str>) {
        let user = User {
            id,
            first_name: first_name.into(),
            last_name: last_name.map(Into::into),
            ..User::default()
        };
        self.0.lock().users.insert(id, user);
    }

    /// `kind` is `group`, `supergroup` or `channel`.
    pub fn add_chat(&self, id: i64, kind: &str, title: &str) {
        let chat = Chat { id, kind: kind.into(), title: Some(title.into()), ..Chat::default() };
        self.0.lock().rooms.insert(id, Room { chat, ..Room::default() });
    }

    /// A direct chat has the id of the person in it.
    pub fn add_direct_chat(&self, user: i64) {
        let mut state = self.0.lock();
        let User { first_name, last_name, .. } = state.users[&user].clone();
        let first_name = Some(first_name);
        let chat =
            Chat { id: user, kind: "private".into(), first_name, last_name, ..Chat::default() };
        state.rooms.insert(user, Room { chat, ..Room::default() });
    }

    /// Someone writes; returns the message's id.
    pub fn post(&self, chat: i64, user: i64, text: &str) -> i64 {
        self.post_with(chat, user, |message| message.text = Some(text.into()))
    }

    /// Someone posts whatever `fill` puts into an empty message.
    pub fn post_with(&self, chat: i64, user: i64, fill: impl FnOnce(&mut Message)) -> i64 {
        let mut state = self.0.lock();
        let mut message = state.draft(chat, user).ok().expect("the chat exists");
        fill(&mut message);
        let id = message.message_id;
        let kind = if message.chat.kind == "channel" { "channel_post" } else { "message" };
        state.update(kind, json!(message));
        state.store(message);
        drop(state);
        self.0.changed.notify_waiters();
        id
    }

    pub fn share_file(&self, chat: i64, user: i64, name: &str, mime: &str, bytes: &[u8]) -> i64 {
        let file = self.0.lock().add_file(name, mime, bytes.to_vec());
        self.post_with(chat, user, |message| message.document = Some(file))
    }

    pub fn edit(&self, chat: i64, message: i64, text: &str) {
        let mut state = self.0.lock();
        let now = state.now();
        let posted = state.find(chat, message).ok().expect("the message exists");
        posted.message.text = Some(text.into());
        posted.message.edit_date = Some(now);
        let shown = json!(posted.message);
        state.update("edited_message", shown);
        drop(state);
        self.0.changed.notify_waiters();
    }

    /// Replaces someone's reactions.
    pub fn react(&self, chat: i64, message: i64, user: i64, emoji: &[&str]) {
        let new: Vec<_> =
            emoji.iter().map(|e| ReactionType::Emoji { emoji: e.to_string() }).collect();
        let mut state = self.0.lock();
        let about = state.rooms[&chat].chat.clone();
        let person = state.users[&user].clone();
        let posted = state.find(chat, message).ok().expect("the message exists");
        let (old, others): (Vec<_>, Vec<_>) =
            std::mem::take(&mut posted.reactions).into_iter().partition(|(_, by)| *by == user);
        posted.reactions = others;
        posted.reactions.extend(new.iter().map(|r| (r.clone(), user)));
        let change = MessageReactionUpdated {
            chat: about,
            message_id: message,
            user: Some(person),
            old_reaction: old.into_iter().map(|(reaction, _)| reaction).collect(),
            new_reaction: new,
        };
        state.update("message_reaction", json!(change));
        drop(state);
        self.0.changed.notify_waiters();
    }

    /// Queues any update, for shapes this crate does not know.
    pub fn send_raw(&self, kind: &str, value: Value) {
        self.0.lock().update(kind, value);
        self.0.changed.notify_waiters();
    }

    /// Oldest first.
    pub fn messages(&self, chat: i64) -> Vec<Posted> {
        self.0.lock().rooms.get(&chat).map(|r| r.messages.clone()).unwrap_or_default()
    }

    pub fn file(&self, id: &str) -> Option<Vec<u8>> {
        self.0.lock().files.get(id).map(|(_, bytes)| bytes.clone())
    }

    /// How often the bot showed as typing.
    pub fn typing(&self, chat: i64) -> usize {
        self.0.lock().rooms.get(&chat).map_or(0, |r| r.typing)
    }

    /// Updates nobody has confirmed yet.
    pub fn unconfirmed(&self) -> usize {
        self.0.lock().updates.len()
    }

    /// Refuses the token from now on.
    pub fn revoke(&self) {
        self.0.lock().revoked = true;
        self.cut_polls();
    }

    /// Pretends another program set a webhook for this bot.
    pub fn set_webhook(&self) {
        self.0.lock().webhook = true;
        self.cut_polls();
    }

    /// Ends waiting polls with a gateway error, as Telegram often does.
    pub fn cut_polls(&self) {
        self.0.lock().cut += 1;
        self.0.changed.notify_waiters();
    }

    /// Refuses the next call to a method.
    pub fn refuse_next(&self, method: &str, status: u16, description: &str) {
        let body = json!({ "ok": false, "error_code": status, "description": description });
        let fault = Fault::status(status, body.to_string());
        self.0.controls.fail_next("POST", &format!("/{method}"), fault);
    }

    pub fn rate_limit_next(&self, method: &str, wait: Duration) {
        let body = json!({
            "ok": false,
            "error_code": 429,
            "description": "Too Many Requests: retry later",
            "parameters": { "retry_after": wait.as_secs() },
        });
        let fault = Fault::status(429, body.to_string());
        self.0.controls.fail_next("POST", &format!("/{method}"), fault);
    }

    /// Resolves once a poll is waiting for updates.
    pub async fn polling(&self) {
        while self.0.lock().waiting == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}

struct Refusal(u16, &'static str);

const CHAT_NOT_FOUND: Refusal = Refusal(400, "Bad Request: chat not found");

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        let status = StatusCode::from_u16(self.0).expect("a real status");
        let body = Outcome {
            error_code: Some(self.0),
            description: Some(self.1.into()),
            ..Outcome::default()
        };
        (status, Json(body)).into_response()
    }
}

/// Uploaded files by the name of their part: file name, type and bytes.
type Files = HashMap<String, (String, String, Vec<u8>)>;

impl State {
    fn now(&mut self) -> i64 {
        self.clock += 1;
        1_700_000_000 + self.clock
    }

    fn update(&mut self, kind: &str, value: Value) {
        self.next_update += 1;
        self.updates.push(json!({ "update_id": self.next_update, kind: value }));
    }

    fn find(&mut self, chat: i64, message: i64) -> Result<&mut Posted, Refusal> {
        let room = self.rooms.get_mut(&chat).ok_or(CHAT_NOT_FOUND)?;
        let mut messages = room.messages.iter_mut();
        messages
            .find(|m| m.message.message_id == message)
            .ok_or(Refusal(400, "Bad Request: message to edit not found"))
    }

    fn own(&mut self, chat: i64, message: i64) -> Result<&mut Posted, Refusal> {
        let posted = self.find(chat, message)?;
        match posted.message.from.as_ref() {
            Some(user) if user.id == ME => Ok(posted),
            _ => Err(Refusal(400, "Bad Request: message can't be edited")),
        }
    }

    fn draft(&mut self, chat: i64, user: i64) -> Result<Message, Refusal> {
        let date = self.now();
        let room = self.rooms.get(&chat).ok_or(CHAT_NOT_FOUND)?;
        let mut message = Message {
            // Numbered per chat; the clock keeps growing after deletions.
            message_id: self.clock,
            date,
            chat: room.chat.clone(),
            ..Message::default()
        };
        match room.chat.kind.as_str() {
            "channel" => message.sender_chat = Some(room.chat.clone()),
            _ => message.from = self.users.get(&user).cloned(),
        }
        Ok(message)
    }

    fn store(&mut self, message: Message) {
        let room = self.rooms.get_mut(&message.chat.id).expect("the chat exists");
        room.messages.push(Posted { message, reactions: vec![] });
    }

    /// A message from the bot; bots get no update for those.
    fn send(
        &mut self,
        chat: i64,
        topic: Option<i64>,
        reply: Option<ReplyParameters>,
        fill: impl FnOnce(&mut Message),
    ) -> Result<Message, Refusal> {
        let mut message = self.draft(chat, ME)?;
        if let Some(reply) = reply {
            let parent = self
                .find(chat, reply.message_id)
                .map_err(|_| Refusal(400, "Bad Request: message to be replied not found"))?;
            message.reply_to_message = Some(Box::new(parent.message.clone()));
        }
        message.message_thread_id = topic;
        message.is_topic_message = topic.is_some();
        fill(&mut message);
        self.store(message.clone());
        Ok(message)
    }

    fn add_file(&mut self, name: &str, mime: &str, bytes: Vec<u8>) -> File {
        let id = format!("file-{}", self.files.len() + 1);
        let file = File {
            file_id: id.clone(),
            file_name: Some(name.into()),
            mime_type: Some(mime.into()),
            file_size: Some(bytes.len() as u64),
            file_path: None,
        };
        self.files.insert(id, (file.clone(), bytes));
        file
    }

    fn attach(&mut self, files: &mut Files, name: &str) -> Result<File, Refusal> {
        let part = name.strip_prefix("attach://").and_then(|part| files.remove(part));
        let (name, mime, bytes) = part.ok_or(Refusal(400, "Bad Request: file not found"))?;
        Ok(self.add_file(&name, &mime, bytes))
    }
}

fn check_text(text: &str, limit: usize, too_long: &'static str) -> Result<(), Refusal> {
    if text.encode_utf16().count() > limit {
        return Err(Refusal(400, too_long));
    }
    Ok(())
}

impl Mock {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("mock state")
    }

    fn dispatch(&self, method: &str, body: Value, mut files: Files) -> Result<Value, Refusal> {
        let mut state = self.lock();
        let state = &mut *state;
        let files = &mut files;
        macro_rules! route {
            ($($request:ident => $handler:expr),* $(,)?) => {
                match method {
                    $($request::NAME => {
                        let request: $request = serde_json::from_value(body)
                            .map_err(|_| Refusal(400, "Bad Request: can't parse the request"))?;
                        let handler: fn(&mut State, &mut Files, $request)
                            -> Result<<$request as Method>::Reply, Refusal> = $handler;
                        Ok(json!(handler(state, files, request)?))
                    })*
                    _ => Err(Refusal(404, "Not Found")),
                }
            };
        }
        const TOO_LONG: &str = "Bad Request: message is too long";
        const CAPTION_TOO_LONG: &str = "Bad Request: message caption is too long";
        route!(
            GetMe => |state, _, _| Ok(state.users[&ME].clone()),
            SendMessage => |state, _, r| {
                check_text(&r.text, 4096, TOO_LONG)?;
                if r.text.trim().is_empty() {
                    return Err(Refusal(400, "Bad Request: message text is empty"));
                }
                state.send(r.chat_id, r.message_thread_id, r.reply_parameters, |message| {
                    message.text = Some(r.text);
                    message.entities = r.entities;
                })
            },
            SendDocument => |state, files, r| {
                check_text(&r.caption, 1024, CAPTION_TOO_LONG)?;
                let file = state.attach(files, &r.document)?;
                state.send(r.chat_id, r.message_thread_id, r.reply_parameters, |message| {
                    message.document = Some(file);
                    message.caption = Some(r.caption).filter(|c| !c.is_empty());
                    message.caption_entities = r.caption_entities;
                })
            },
            SendMediaGroup => |state, files, r| {
                if !(2..=10).contains(&r.media.len()) {
                    return Err(Refusal(400, "Bad Request: wrong number of media"));
                }
                let mut sent = vec![];
                for InputMedia::Document { media, caption, caption_entities } in r.media {
                    check_text(&caption, 1024, CAPTION_TOO_LONG)?;
                    let file = state.attach(files, &media)?;
                    let reply = r.reply_parameters.clone();
                    sent.push(state.send(r.chat_id, r.message_thread_id, reply, |message| {
                        message.document = Some(file);
                        message.caption = Some(caption).filter(|c| !c.is_empty());
                        message.caption_entities = caption_entities;
                    })?);
                }
                Ok(sent)
            },
            EditMessageText => |state, _, r| {
                check_text(&r.text, 4096, TOO_LONG)?;
                let now = state.now();
                let message = &mut state.own(r.chat_id, r.message_id)?.message;
                match &message.text {
                    None => {
                        return Err(Refusal(400, "Bad Request: there is no text in the message to edit"))
                    }
                    Some(text) if *text == r.text => {
                        return Err(Refusal(400, "Bad Request: message is not modified"))
                    }
                    Some(_) => {}
                }
                message.text = Some(r.text);
                message.entities = r.entities;
                message.edit_date = Some(now);
                Ok(message.clone())
            },
            EditMessageCaption => |state, _, r| {
                check_text(&r.caption, 1024, CAPTION_TOO_LONG)?;
                let now = state.now();
                let message = &mut state.own(r.chat_id, r.message_id)?.message;
                message.caption = Some(r.caption);
                message.caption_entities = r.caption_entities;
                message.edit_date = Some(now);
                Ok(message.clone())
            },
            DeleteMessage => |state, _, r| {
                state
                    .own(r.chat_id, r.message_id)
                    .map_err(|_| Refusal(400, "Bad Request: message can't be deleted"))?;
                let room = state.rooms.get_mut(&r.chat_id).ok_or(CHAT_NOT_FOUND)?;
                room.messages.retain(|m| m.message.message_id != r.message_id);
                Ok(true)
            },
            SetMessageReaction => |state, _, r| {
                let allowed = |reaction: &ReactionType| match reaction {
                    ReactionType::Emoji { emoji } => REACTIONS.contains(&emoji.as_str()),
                    ReactionType::CustomEmoji { .. } => true,
                    _ => false,
                };
                if r.reaction.len() > 1 || !r.reaction.iter().all(allowed) {
                    return Err(Refusal(400, "Bad Request: REACTION_INVALID"));
                }
                let reactions = &mut state.find(r.chat_id, r.message_id)?.reactions;
                reactions.retain(|(_, by)| *by != ME);
                reactions.extend(r.reaction.into_iter().map(|reaction| (reaction, ME)));
                Ok(true)
            },
            SendChatAction => |state, _, r| {
                state.rooms.get_mut(&r.chat_id).ok_or(CHAT_NOT_FOUND)?.typing += 1;
                Ok(true)
            },
            GetFile => |state, _, r| {
                let (file, bytes) = state
                    .files
                    .get(&r.file_id)
                    .ok_or(Refusal(400, "Bad Request: invalid file_id"))?;
                if bytes.len() > 20 * 1024 * 1024 {
                    return Err(Refusal(400, "Bad Request: file is too big"));
                }
                let file_path = Some(format!("documents/{}", file.file_id));
                Ok(File { file_path, ..file.clone() })
            },
        )
    }

    async fn updates(&self, request: GetUpdates) -> Response {
        const TAKEN: Refusal = Refusal(
            409,
            "Conflict: terminated by other getUpdates request; \
             make sure that only one bot instance is running",
        );
        let until = tokio::time::Instant::now() + Duration::from_secs(request.timeout);
        let (reader, cut) = {
            let mut state = self.lock();
            if let Some(offset) = request.offset {
                state.updates.retain(|u| u["update_id"].as_i64() >= Some(offset));
            }
            state.reader += 1;
            (state.reader, state.cut)
        };
        self.changed.notify_waiters();
        loop {
            let changed = self.changed.notified();
            {
                let mut state = self.lock();
                if state.webhook {
                    return Refusal(
                        409,
                        "Conflict: can't use getUpdates method while webhook is active",
                    )
                    .into_response();
                }
                if state.reader != reader {
                    return TAKEN.into_response();
                }
                if state.cut != cut {
                    return (StatusCode::BAD_GATEWAY, "<html>502</html>").into_response();
                }
                let wanted = |update: &&Value| {
                    request.allowed_updates.iter().any(|kind| update.get(kind).is_some())
                };
                let ready: Vec<_> = state
                    .updates
                    .iter()
                    .filter(wanted)
                    .take(request.limit as usize)
                    .cloned()
                    .collect();
                if !ready.is_empty() || tokio::time::Instant::now() >= until {
                    return answer(json!(ready));
                }
                state.waiting += 1;
            }
            let waited = Waiting(self);
            let _ = tokio::time::timeout_at(
                until.min(tokio::time::Instant::now() + Duration::from_millis(100)),
                changed,
            )
            .await;
            drop(waited);
        }
    }
}

/// Counts a poll as waiting until it wakes or its connection goes away.
struct Waiting<'a>(&'a Mock);

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.lock().waiting -= 1;
    }
}

fn answer(result: Value) -> Response {
    Json(Outcome { ok: true, result: Some(result), ..Outcome::default() }).into_response()
}

async fn call(
    Shared(mock): Shared<Mock>,
    Path((bot, method)): Path<(String, String)>,
    request: Request,
) -> Response {
    if bot != format!("bot{TOKEN}") || mock.lock().revoked {
        return Refusal(401, "Unauthorized").into_response();
    }
    let Some((body, files)) = read(request).await else {
        return Refusal(400, "Bad Request: can't parse the request").into_response();
    };
    if method == GetUpdates::NAME {
        return match serde_json::from_value(body) {
            Ok(request) => mock.updates(request).await,
            Err(_) => Refusal(400, "Bad Request: can't parse the request").into_response(),
        };
    }
    match mock.dispatch(&method, body, files) {
        Ok(result) => answer(result),
        Err(refusal) => refusal.into_response(),
    }
}

/// Parameters as JSON, or as form fields with objects written as JSON.
async fn read(request: Request) -> Option<(Value, Files)> {
    let kind = request.headers().get("content-type")?.to_str().ok()?.to_owned();
    if !kind.starts_with("multipart/form-data") {
        return Some((Json::from_request(request, &()).await.ok()?.0, Files::new()));
    }
    let mut form = Multipart::from_request(request, &()).await.ok()?;
    let (mut body, mut files) = (Map::new(), Files::new());
    while let Some(field) = form.next_field().await.ok()? {
        let name = field.name()?.to_owned();
        if let Some(filename) = field.file_name().map(ToOwned::to_owned) {
            let mime = field.content_type().unwrap_or("application/octet-stream").to_owned();
            files.insert(name, (filename, mime, field.bytes().await.ok()?.to_vec()));
            continue;
        }
        let text = field.text().await.ok()?;
        let value = match name.as_str() {
            "caption" | "document" => Value::String(text),
            _ => serde_json::from_str(&text).ok()?,
        };
        body.insert(name, value);
    }
    Some((Value::Object(body), files))
}

async fn download(Shared(mock): Shared<Mock>, Path((bot, id)): Path<(String, String)>) -> Response {
    if bot != format!("bot{TOKEN}") {
        return Refusal(401, "Unauthorized").into_response();
    }
    match mock.lock().files.get(&id) {
        Some((_, bytes)) => bytes.clone().into_response(),
        None => Refusal(404, "Not Found").into_response(),
    }
}
