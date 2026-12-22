//! A homeserver in memory, for tests: the routes in [`wire`](crate::wire),
//! with one timeline that syncs and pages read from.
//!
//! [`MockServer::controller`] sets rooms up, acts as other people and makes
//! requests fail.

use crate::message::{content, edits, reacts};
use crate::wire::*;
use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, Path, Query, Request, State as Shared},
    http::{header, HeaderMap, StatusCode},
    middleware::{from_fn_with_state, Next},
    response::{IntoResponse, Response},
    routing::{get, post, put},
    Json, Router,
};
use messaging_testkit::{Controls, Fault, Loopback};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::time::Instant;

pub const TOKEN: &str = "mock_access_token";
/// The account the mock's token belongs to.
pub const ME: &str = "@coc:mock.test";

#[derive(Clone, Default)]
struct Room {
    name: Option<String>,
    encrypted: bool,
    space: bool,
    direct: bool,
    members: BTreeSet<String>,
    invited: BTreeSet<String>,
    /// Where in the log the account joined.
    joined_at: usize,
    read_up_to: Option<String>,
    typing: usize,
}

enum Item {
    Timeline(Event),
    Ephemeral(Event),
}

#[derive(Default)]
struct State {
    address: String,
    revoked: bool,
    clock: i64,
    next_id: u64,
    /// Positions from before a change of epoch are no longer valid.
    epoch: usize,
    sync_limit: Option<usize>,
    redirect_downloads: bool,
    users: BTreeMap<String, String>,
    presence: BTreeMap<String, PresenceStatus>,
    rooms: BTreeMap<String, Room>,
    log: Vec<(String, Item)>,
    media: HashMap<String, (String, Vec<u8>)>,
    /// Transaction ids already used, and what they made.
    done: HashMap<String, String>,
    cut: usize,
    waiting: usize,
}

#[derive(Clone, Default)]
struct Mock {
    state: Arc<Mutex<State>>,
    controls: Controls,
    changed: Arc<Notify>,
}

/// A running mock homeserver. Dropping it stops the server.
pub struct MockServer {
    mock: Mock,
    server: Loopback,
}

impl MockServer {
    /// Starts with only the account ([`ME`]), in no room.
    pub async fn start() -> Self {
        let mock = Mock::default();
        let shared = mock.clone();
        let server = Loopback::start(move |address| {
            shared.lock().address = address.to_string();
            let api = Router::new()
                .route(routes::WHOAMI, get(whoami))
                .route(routes::SYNC, get(sync))
                .route(routes::CREATE_ROOM, post(create_room))
                .route(routes::JOIN, post(join))
                .route(routes::INVITE, post(invite))
                .route(routes::KICK, post(kick))
                .route(routes::MEMBERS, get(members))
                .route(routes::MESSAGES, get(messages))
                .route(routes::EVENT, get(event))
                .route(routes::ENCRYPTION, get(encryption))
                .route(routes::REACTIONS, get(reactions))
                .route(routes::SEND, put(send))
                .route(routes::REDACT, put(redact))
                .route(routes::READ_MARKERS, post(read_markers))
                .route(routes::TYPING, put(typing))
                .route(routes::PRESENCE, get(presence))
                .route(routes::UPLOAD, post(upload))
                .route(routes::DOWNLOAD, get(download))
                .layer(from_fn_with_state(shared.clone(), authorize))
                .layer(DefaultBodyLimit::max(50 * 1024 * 1024));
            let router = api.route("/cdn/{media}", get(cdn));
            let controls = shared.controls.clone();
            controls.wrap(router.with_state(shared))
        })
        .await;
        let out = Self { mock, server };
        out.controller().add_user(ME, "CoC");
        out
    }

    /// For [`MatrixOptions::homeserver`](crate::MatrixOptions).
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
    /// Request log and fault injection.
    pub fn controls(&self) -> &Controls {
        &self.0.controls
    }

    pub fn add_user(&self, id: &str, name: &str) {
        self.0.lock().users.insert(id.into(), name.into());
    }

    /// Adds a room with the account and `others` in it.
    pub fn add_room(&self, id: &str, name: Option<&str>, others: &[&str]) {
        let room = Room { name: name.map(Into::into), ..Room::default() };
        self.0.lock().add_room(id, room, others.iter().map(|o| o.to_string()));
        self.0.changed.notify_waiters();
    }

    /// A room the account's settings call a direct message.
    pub fn add_direct_message(&self, id: &str, other: &str) {
        let room = Room { direct: true, ..Room::default() };
        self.0.lock().add_room(id, room, [other.to_owned()]);
    }

    pub fn add_space(&self, id: &str, name: &str) {
        let room = Room { name: Some(name.into()), space: true, ..Room::default() };
        self.0.lock().add_room(id, room, []);
    }

    /// Someone invites the account to a room of theirs.
    pub fn invite(&self, id: &str, by: &str) {
        let room = Room {
            members: [by.to_owned()].into(),
            invited: [ME.to_owned()].into(),
            ..Room::default()
        };
        self.0.lock().rooms.insert(id.into(), room);
    }

    pub fn encrypt(&self, room: &str) {
        self.0.lock().rooms.get_mut(room).expect("the room exists").encrypted = true;
    }

    pub fn set_presence(&self, user: &str, status: PresenceStatus) {
        self.0.lock().presence.insert(user.into(), status);
    }

    /// Someone writes plain text; returns the event id.
    pub fn post(&self, room: &str, user: &str, text: &str) -> String {
        self.post_event(room, user, kind::MESSAGE, json!({ "msgtype": "m.text", "body": text }))
    }

    /// Any event from anyone.
    pub fn post_event(&self, room: &str, user: &str, kind: &str, content: Value) -> String {
        self.0.append(room, user, kind, content)
    }

    pub fn share_file(
        &self,
        room: &str,
        user: &str,
        name: &str,
        mime: &str,
        bytes: &[u8],
    ) -> String {
        let url = self.0.lock().store_media(mime, bytes.to_vec());
        let msgtype = if mime.starts_with("image/") { "m.image" } else { "m.file" };
        let info = json!({ "mimetype": mime, "size": bytes.len() });
        let content = json!({ "msgtype": msgtype, "body": name, "url": url, "info": info });
        self.post_event(room, user, kind::MESSAGE, content)
    }

    pub fn edit(&self, room: &str, user: &str, event: &str, text: &str) -> String {
        let content = json!({
            "msgtype": "m.text",
            "body": format!("* {text}"),
            "m.new_content": { "msgtype": "m.text", "body": text },
            "m.relates_to": { "rel_type": relation::EDIT, "event_id": event },
        });
        self.post_event(room, user, kind::MESSAGE, content)
    }

    /// Deletes any event, in the form rooms use since version 11.
    pub fn delete(&self, room: &str, user: &str, event: &str) {
        self.0.lock().strip(room, event);
        self.0.append(room, user, kind::REDACTION, json!({ "redacts": event }));
    }

    /// Returns the reaction's own event id.
    pub fn react(&self, room: &str, user: &str, event: &str, key: &str) -> String {
        let relates = json!({ "rel_type": relation::REACTION, "event_id": event, "key": key });
        self.post_event(room, user, kind::REACTION, json!({ "m.relates_to": relates }))
    }

    pub fn set_typing(&self, room: &str, users: &[&str]) {
        self.0.ephemeral(room, kind::TYPING, json!({ "user_ids": users }));
    }

    pub fn read(&self, room: &str, user: &str, event: &str) {
        self.0.ephemeral(
            room,
            kind::RECEIPT,
            json!({ event: { "m.read": { user: { "ts": 1 } } } }),
        );
    }

    /// Every timeline event of a room, oldest first. Deleted ones are empty.
    pub fn events(&self, room: &str) -> Vec<Event> {
        self.0.lock().timeline(room).map(|(_, event)| event.clone()).collect()
    }

    pub fn members(&self, room: &str) -> Vec<String> {
        let state = self.0.lock();
        state.rooms.get(room).map(|r| r.members.iter().cloned().collect()).unwrap_or_default()
    }

    /// By its `mxc://` address.
    pub fn file(&self, url: &str) -> Option<Vec<u8>> {
        let id = url.rsplit('/').next()?;
        self.0.lock().media.get(id).map(|(_, bytes)| bytes.clone())
    }

    pub fn read_up_to(&self, room: &str) -> Option<String> {
        self.0.lock().rooms.get(room)?.read_up_to.clone()
    }

    /// How often the account showed as typing.
    pub fn typing(&self, room: &str) -> usize {
        self.0.lock().rooms.get(room).map_or(0, |r| r.typing)
    }

    /// Refuses the token from now on.
    pub fn revoke(&self) {
        self.0.lock().revoked = true;
        self.cut_syncs();
    }

    /// At most this many messages per room in one sync; the rest are skipped.
    pub fn limit_sync(&self, limit: usize) {
        self.0.lock().sync_limit = Some(limit);
    }

    /// Makes every position handed out so far invalid.
    pub fn forget_positions(&self) {
        self.0.lock().epoch += 1;
        self.cut_syncs();
    }

    /// Sends file downloads to another address, as large servers do.
    pub fn redirect_downloads(&self) {
        self.0.lock().redirect_downloads = true;
    }

    /// Ends waiting syncs with a gateway error.
    pub fn cut_syncs(&self) {
        self.0.lock().cut += 1;
        self.0.changed.notify_waiters();
    }

    /// Refuses the next request like a homeserver does.
    pub fn refuse_next(&self, method: &str, path: &str, status: u16, errcode: &str) {
        let body = json!({ "errcode": errcode, "error": "refused" }).to_string();
        self.0.controls.fail_next(method, path, Fault::status(status, body));
    }

    pub fn rate_limit_next(&self, method: &str, path: &str, wait: Duration) {
        let body = json!({
            "errcode": "M_LIMIT_EXCEEDED",
            "error": "Too many requests",
            "retry_after_ms": wait.as_millis() as u64,
        });
        self.0.controls.fail_next(method, path, Fault::status(429, body.to_string()));
    }

    /// Resolves once a sync is waiting for events.
    pub async fn syncing(&self) {
        while self.0.lock().waiting == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}

struct Refusal(u16, &'static str);

const FORBIDDEN: Refusal = Refusal(403, "M_FORBIDDEN");
const NOT_FOUND: Refusal = Refusal(404, "M_NOT_FOUND");
const UNKNOWN_POSITION: Refusal = Refusal(400, "M_UNKNOWN");

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        let status = StatusCode::from_u16(self.0).expect("a real status");
        let body =
            ApiError { errcode: self.1.into(), error: "refused".into(), retry_after_ms: None };
        (status, Json(body)).into_response()
    }
}

type Answer<T> = Result<Json<T>, Refusal>;

/// Whether a filter's `types` lets this kind through.
fn wanted(filter: &Value, kind: &str) -> bool {
    filter["types"].as_array().is_none_or(|types| types.iter().any(|t| t == kind))
}

impl State {
    fn new_event(&mut self, sender: &str, kind: &str, content: Value) -> Event {
        self.clock += 1;
        self.next_id += 1;
        Event {
            kind: kind.into(),
            content,
            event_id: format!("$event{}/+:x", self.next_id),
            sender: sender.into(),
            origin_server_ts: 1_700_000_000_000 + self.clock * 1000,
            ..Event::default()
        }
    }

    fn add_room(&mut self, id: &str, mut room: Room, others: impl IntoIterator<Item = String>) {
        room.members.insert(ME.into());
        room.members.extend(others);
        room.joined_at = self.log.len();
        self.rooms.insert(id.into(), room);
        let joined = self.member_event(ME);
        self.log.push((id.into(), Item::Timeline(joined)));
    }

    fn room(&mut self, id: &str) -> Result<&mut Room, Refusal> {
        self.rooms.get_mut(id).filter(|room| room.members.contains(ME)).ok_or(FORBIDDEN)
    }

    fn timeline<'a>(
        &'a self,
        room: &'a str,
    ) -> impl DoubleEndedIterator<Item = (usize, &'a Event)> {
        self.log.iter().enumerate().filter_map(move |(at, (id, item))| match item {
            Item::Timeline(event) if id == room => Some((at, event)),
            _ => None,
        })
    }

    fn find<'a>(&'a self, room: &'a str, event: &str) -> Result<&'a Event, Refusal> {
        self.timeline(room).map(|(_, e)| e).find(|e| e.event_id == event).ok_or(NOT_FOUND)
    }

    /// Deletes what an event says; its type and sender stay.
    fn strip(&mut self, room: &str, event: &str) {
        for (id, item) in &mut self.log {
            if let Item::Timeline(found) = item {
                if id == room && found.event_id == event {
                    found.content = json!({});
                }
            }
        }
    }

    /// An event as reads show it: the newest edit comes along.
    fn view(&self, room: &str, event: &Event) -> Event {
        let edit = self.timeline(room).map(|(_, e)| e).rev().find(|e| {
            e.sender == event.sender
                && content(e).is_some_and(|c| edits(&c) == Some(event.event_id.as_str()))
        });
        let mut out = event.clone();
        if let Some(edit) = edit.filter(|_| event.content.get("msgtype").is_some()) {
            let relations = Relations { replace: Some(Box::new(edit.clone())) };
            out.unsigned = Some(Unsigned { relations: Some(relations) });
        }
        out
    }

    fn member_event(&self, user: &str) -> Event {
        let name = self.users.get(user);
        Event {
            kind: kind::MEMBER.into(),
            content: json!({ "membership": "join", "displayname": name }),
            event_id: format!("$member-{user}"),
            sender: user.into(),
            state_key: Some(user.into()),
            ..Event::default()
        }
    }

    fn room_state(&self, room: &Room) -> Vec<Event> {
        let state = |kind: &str, content: Value| Event {
            kind: kind.into(),
            content,
            event_id: format!("$state-{kind}"),
            sender: ME.into(),
            state_key: Some(String::new()),
            ..Event::default()
        };
        let create = if room.space { json!({ "type": "m.space" }) } else { json!({}) };
        let mut out = vec![state(kind::CREATE, create)];
        out.extend(room.name.as_ref().map(|name| state(kind::NAME, json!({ "name": name }))));
        out.extend(room.members.iter().map(|user| self.member_event(user)));
        out
    }

    fn position(&self, at: usize) -> String {
        format!("s{}-{at}", self.epoch)
    }

    fn parse_position(&self, text: &str) -> Result<usize, Refusal> {
        text.strip_prefix(&format!("s{}-", self.epoch))
            .and_then(|at| at.parse().ok())
            .filter(|at| *at <= self.log.len())
            .ok_or(UNKNOWN_POSITION)
    }

    fn store_media(&mut self, mime: &str, bytes: Vec<u8>) -> String {
        self.next_id += 1;
        let id = format!("media{}", self.next_id);
        self.media.insert(id.clone(), (mime.into(), bytes));
        format!("mxc://mock.test/{id}")
    }

    /// What happened from `since` on, or an overview without it.
    fn sync(&self, since: Option<usize>, filter: &Value) -> Sync {
        let filter = &filter["room"];
        let from = since.unwrap_or(0);
        let limit = filter["timeline"]["limit"].as_u64().unwrap_or(10) as usize;
        let limit = self.sync_limit.filter(|_| since.is_some()).unwrap_or(limit);
        let mut out = Sync { next_batch: self.position(self.log.len()), ..Sync::default() };
        for (id, room) in &self.rooms {
            if room.invited.contains(ME) {
                out.rooms.invite.insert(id.clone(), json!({ "invite_state": { "events": [] } }));
            }
            if !room.members.contains(ME) {
                continue;
            }
            let new = since.is_none_or(|since| room.joined_at >= since);
            let mut events: Vec<_> = self
                .timeline(id)
                .filter(|(at, event)| *at >= from && wanted(&filter["timeline"], &event.kind))
                .map(|(_, event)| self.view(id, event))
                .collect();
            let limited = events.len() > limit;
            events.drain(..events.len().saturating_sub(limit));
            let ephemeral: Vec<_> = self.log[from..]
                .iter()
                .filter_map(|(room, item)| match item {
                    Item::Ephemeral(e) if room == id && wanted(&filter["ephemeral"], &e.kind) => {
                        Some(e.clone())
                    }
                    _ => None,
                })
                .collect();
            if !new && events.is_empty() && ephemeral.is_empty() {
                continue;
            }
            let state = match new {
                true => self.room_state(room),
                false => vec![],
            };
            let marker = room.read_up_to.as_ref().map(|event| Event {
                kind: kind::FULLY_READ.into(),
                content: json!({ "event_id": event }),
                ..Event::default()
            });
            let unread = self
                .timeline(id)
                .rev()
                .take_while(|(_, e)| Some(&e.event_id) != room.read_up_to.as_ref())
                .filter(|(_, e)| e.kind == kind::MESSAGE && e.sender != ME)
                .count();
            let joined = JoinedRoom {
                state: Events { events: state },
                timeline: Timeline { events, limited },
                ephemeral: Events { events: ephemeral },
                account_data: Events { events: marker.into_iter().collect() },
                summary: Summary {
                    heroes: room.members.iter().filter(|m| *m != ME).take(5).cloned().collect(),
                },
                unread_notifications: Unread { notification_count: Some(unread as u32) },
            };
            out.rooms.join.insert(id.clone(), joined);
        }
        if since.is_none() {
            let direct: Vec<_> = self.rooms.iter().filter(|(_, r)| r.direct).collect();
            let mut by_user: BTreeMap<&String, Vec<&String>> = BTreeMap::new();
            for (id, room) in direct {
                for user in room.members.iter().filter(|m| *m != ME) {
                    by_user.entry(user).or_default().push(id);
                }
            }
            out.account_data.events = vec![Event {
                kind: kind::DIRECT.into(),
                content: json!(by_user),
                ..Event::default()
            }];
        }
        out
    }
}

impl Mock {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("mock state")
    }

    fn append(&self, room: &str, sender: &str, kind: &str, content: Value) -> String {
        let id = {
            let mut state = self.lock();
            let event = state.new_event(sender, kind, content);
            let id = event.event_id.clone();
            state.log.push((room.into(), Item::Timeline(event)));
            id
        };
        self.changed.notify_waiters();
        id
    }

    fn ephemeral(&self, room: &str, kind: &str, content: Value) {
        let event = Event { kind: kind.into(), content, ..Event::default() };
        self.lock().log.push((room.into(), Item::Ephemeral(event)));
        self.changed.notify_waiters();
    }
}

async fn authorize(Shared(mock): Shared<Mock>, request: Request, next: Next) -> Response {
    let sent = request.headers().get(header::AUTHORIZATION).and_then(|v| v.to_str().ok());
    if sent != Some(&format!("Bearer {TOKEN}")) || mock.lock().revoked {
        return Refusal(401, "M_UNKNOWN_TOKEN").into_response();
    }
    next.run(request).await
}

async fn whoami() -> Json<WhoAmI> {
    Json(WhoAmI { user_id: ME.into() })
}

#[derive(Deserialize)]
struct SyncQuery {
    since: Option<String>,
    #[serde(default)]
    timeout: u64,
    filter: String,
}

/// Counts a sync as waiting until it wakes or its connection goes away.
struct Waiting<'a>(&'a Mock);

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.lock().waiting -= 1;
    }
}

async fn sync(Shared(mock): Shared<Mock>, Query(query): Query<SyncQuery>) -> Response {
    let Ok(filter) = serde_json::from_str::<Value>(&query.filter) else {
        return Refusal(400, "M_INVALID_PARAM").into_response();
    };
    let until = Instant::now() + Duration::from_millis(query.timeout);
    let cut = mock.lock().cut;
    loop {
        let changed = mock.changed.notified();
        {
            let mut state = mock.lock();
            if state.cut != cut {
                return (StatusCode::BAD_GATEWAY, "<html>502</html>").into_response();
            }
            let since = match query.since.as_deref().map(|s| state.parse_position(s)).transpose() {
                Ok(since) => since,
                Err(refusal) => return refusal.into_response(),
            };
            let news = state.sync(since, &filter);
            if since.is_none() || !news.rooms.join.is_empty() || Instant::now() >= until {
                return Json(news).into_response();
            }
            state.waiting += 1;
        }
        let waited = Waiting(&mock);
        let nap = Instant::now() + Duration::from_millis(100);
        let _ = tokio::time::timeout_at(until.min(nap), changed).await;
        drop(waited);
    }
}

async fn create_room(
    Shared(mock): Shared<Mock>,
    Json(request): Json<CreateRoom>,
) -> Answer<RoomCreated> {
    let mut state = mock.lock();
    state.next_id += 1;
    let room_id = format!("!room{}:mock.test", state.next_id);
    let invited = request.invite.into_iter().collect();
    let room = Room { name: Some(request.name), invited, ..Room::default() };
    state.add_room(&room_id, room, []);
    Ok(Json(RoomCreated { room_id }))
}

async fn join(Shared(mock): Shared<Mock>, Path(room): Path<String>) -> Answer<Value> {
    let mut state = mock.lock();
    let now = state.log.len();
    let found = state.rooms.get_mut(&room).ok_or(NOT_FOUND)?;
    if !found.invited.remove(ME) {
        return Err(FORBIDDEN);
    }
    found.members.insert(ME.into());
    found.joined_at = now;
    let joined = state.member_event(ME);
    state.log.push((room.clone(), Item::Timeline(joined)));
    drop(state);
    mock.changed.notify_waiters();
    Ok(Json(json!({ "room_id": room })))
}

async fn invite(
    Shared(mock): Shared<Mock>,
    Path(room): Path<String>,
    Json(person): Json<Person>,
) -> Answer<Empty> {
    let mut state = mock.lock();
    let known = state.users.contains_key(&person.user_id);
    let room = state.room(&room)?;
    if !known || room.members.contains(&person.user_id) {
        return Err(FORBIDDEN);
    }
    room.invited.insert(person.user_id);
    Ok(Json(Empty {}))
}

async fn kick(
    Shared(mock): Shared<Mock>,
    Path(room): Path<String>,
    Json(person): Json<Person>,
) -> Answer<Empty> {
    let mut state = mock.lock();
    let room = state.room(&room)?;
    let known = room.members.remove(&person.user_id) | room.invited.remove(&person.user_id);
    known.then_some(Json(Empty {})).ok_or(FORBIDDEN)
}

async fn members(Shared(mock): Shared<Mock>, Path(room): Path<String>) -> Answer<JoinedMembers> {
    let mut state = mock.lock();
    let members = state.room(&room)?.members.clone();
    let member = |id: String| {
        let display_name = state.users.get(&id).cloned();
        (id, Member { display_name })
    };
    Ok(Json(JoinedMembers { joined: members.into_iter().map(member).collect() }))
}

#[derive(Deserialize)]
struct PageQuery {
    dir: Option<String>,
    from: Option<String>,
    limit: usize,
    filter: Option<String>,
}

async fn messages(
    Shared(mock): Shared<Mock>,
    Path(room): Path<String>,
    Query(query): Query<PageQuery>,
) -> Answer<Chunk> {
    let mut state = mock.lock();
    state.room(&room)?;
    if query.dir.as_deref() != Some("b") {
        return Err(Refusal(400, "M_MISSING_PARAM"));
    }
    let filter: Value = serde_json::from_str(query.filter.as_deref().unwrap_or("{}"))
        .map_err(|_| Refusal(400, "M_INVALID_PARAM"))?;
    let before = match &query.from {
        Some(from) => state.parse_position(from)?,
        None => state.log.len(),
    };
    let mut older = state
        .timeline(&room)
        .rev()
        .filter(|(at, event)| *at < before && wanted(&filter, &event.kind))
        .peekable();
    let (mut chunk, mut last) = (vec![], 0);
    while let Some((at, event)) = older.next_if(|_| chunk.len() < query.limit) {
        chunk.push(state.view(&room, event));
        last = at;
    }
    let end = older.peek().map(|_| state.position(last));
    let senders: BTreeSet<_> = chunk.iter().map(|e| e.sender.clone()).collect();
    let members = senders.iter().map(|user| state.member_event(user)).collect();
    Ok(Json(Chunk { chunk, state: members, end, next_batch: None }))
}

async fn event(
    Shared(mock): Shared<Mock>,
    Path((room, event)): Path<(String, String)>,
) -> Answer<Event> {
    let mut state = mock.lock();
    state.room(&room)?;
    let found = state.find(&room, &event)?;
    Ok(Json(state.view(&room, found)))
}

async fn encryption(Shared(mock): Shared<Mock>, Path(room): Path<String>) -> Answer<Value> {
    match mock.lock().room(&room)?.encrypted {
        true => Ok(Json(json!({ "algorithm": "m.megolm.v1.aes-sha2" }))),
        false => Err(NOT_FOUND),
    }
}

async fn reactions(
    Shared(mock): Shared<Mock>,
    Path((room, target)): Path<(String, String)>,
    Query(query): Query<PageQuery>,
) -> Answer<Chunk> {
    let mut state = mock.lock();
    state.room(&room)?;
    let skip = query.from.and_then(|from| from.parse().ok()).unwrap_or(0);
    let all: Vec<_> = state
        .timeline(&room)
        .map(|(_, event)| event)
        .rev()
        .filter(|event| reacts(event).is_some_and(|(message, _)| message == target))
        .cloned()
        .collect();
    let next = skip + query.limit;
    let next_batch = (all.len() > next).then(|| next.to_string());
    let chunk = all.into_iter().skip(skip).take(query.limit).collect();
    Ok(Json(Chunk { chunk, next_batch, ..Chunk::default() }))
}

async fn send(
    Shared(mock): Shared<Mock>,
    Path((room, kind, txn)): Path<(String, String, String)>,
    Json(body): Json<Value>,
) -> Answer<Sent> {
    let key = format!("{room} {kind} {txn}");
    {
        let mut state = mock.lock();
        state.room(&room)?;
        if let Some(event_id) = state.done.get(&key).cloned() {
            return Ok(Json(Sent { event_id }));
        }
        let new = Event { kind: kind.clone(), content: body.clone(), ..Event::default() };
        if let Some(reaction) = reacts(&new) {
            state.find(&room, &reaction.0)?;
            let same =
                |(_, e): (usize, &Event)| e.sender == ME && reacts(e).as_ref() == Some(&reaction);
            if state.timeline(&room).any(same) {
                return Err(Refusal(400, "M_DUPLICATE_ANNOTATION"));
            }
        }
    }
    let event_id = mock.append(&room, ME, &kind, body);
    mock.lock().done.insert(key, event_id.clone());
    Ok(Json(Sent { event_id }))
}

/// The account is no moderator here: it can delete only what it wrote.
async fn redact(
    Shared(mock): Shared<Mock>,
    Path((room, target, _)): Path<(String, String, String)>,
) -> Answer<Sent> {
    let event_id = {
        let mut state = mock.lock();
        state.room(&room)?;
        if state.find(&room, &target)?.sender != ME {
            return Err(FORBIDDEN);
        }
        state.strip(&room, &target);
        let mut event = state.new_event(ME, kind::REDACTION, json!({}));
        event.redacts = Some(target);
        let id = event.event_id.clone();
        state.log.push((room, Item::Timeline(event)));
        id
    };
    mock.changed.notify_waiters();
    Ok(Json(Sent { event_id }))
}

async fn read_markers(
    Shared(mock): Shared<Mock>,
    Path(room): Path<String>,
    Json(markers): Json<ReadMarkers>,
) -> Answer<Empty> {
    let mut state = mock.lock();
    state.find(&room, &markers.read)?;
    state.room(&room)?.read_up_to = Some(markers.fully_read);
    Ok(Json(Empty {}))
}

async fn typing(
    Shared(mock): Shared<Mock>,
    Path((room, user)): Path<(String, String)>,
    Json(body): Json<SetTyping>,
) -> Answer<Empty> {
    if user != ME {
        return Err(FORBIDDEN);
    }
    mock.lock().room(&room)?.typing += usize::from(body.typing);
    mock.ephemeral(&room, kind::TYPING, json!({ "user_ids": [ME] }));
    Ok(Json(Empty {}))
}

async fn presence(Shared(mock): Shared<Mock>, Path(user): Path<String>) -> Answer<PresenceStatus> {
    mock.lock().presence.get(&user).cloned().map(Json).ok_or(FORBIDDEN)
}

async fn upload(Shared(mock): Shared<Mock>, headers: HeaderMap, body: Bytes) -> Json<Uploaded> {
    let mime = headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok());
    let mime = mime.unwrap_or("application/octet-stream").to_owned();
    Json(Uploaded { content_uri: mock.lock().store_media(&mime, body.to_vec()) })
}

async fn download(
    Shared(mock): Shared<Mock>,
    Path((_, media)): Path<(String, String)>,
) -> Response {
    let state = mock.lock();
    match state.media.get(&media) {
        Some(_) if state.redirect_downloads => {
            let location = format!("http://{}/cdn/{media}", state.address);
            (StatusCode::TEMPORARY_REDIRECT, [(header::LOCATION, location)]).into_response()
        }
        Some((mime, bytes)) => {
            ([(header::CONTENT_TYPE, mime.clone())], bytes.clone()).into_response()
        }
        None => NOT_FOUND.into_response(),
    }
}

/// The other address belongs to someone else, so the token must not get here.
async fn cdn(
    Shared(mock): Shared<Mock>,
    Path(media): Path<String>,
    headers: HeaderMap,
) -> Response {
    match mock.lock().media.get(&media) {
        Some((_, bytes)) if !headers.contains_key(header::AUTHORIZATION) => {
            bytes.clone().into_response()
        }
        _ => StatusCode::BAD_REQUEST.into_response(),
    }
}
