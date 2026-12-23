//! An in-memory Teams chat service for tests: the IC3 chatsvc endpoints and
//! the AMS media endpoints this SDK calls, with real state (people, chats,
//! members, messages, reactions, read positions, images) and the service's
//! error statuses. Requests and answers use the types in [`crate::wire`].
//!
//! [`MockTeamsServer`] is an [`HttpTransport`]: hand it to
//! [`crate::TeamsClientBuilder::transport`] and every request the SDK makes
//! is answered in process, whatever host it names. It is also a
//! [`NotificationConnector`]: hand it to
//! [`crate::TeamsClientBuilder::notification_connector`] and live events come
//! from it over the Trouter protocol (authenticate, `trouter.connected`,
//! registrar, then one request frame per change). Every change to a chat the
//! account is in reaches each registered connection: new, edited and deleted
//! messages, typing by others and the account's read position. A dropped
//! connection loses what changed until the client is registered again, as
//! with the real service. Drive it from a test with
//! [`MockTeamsServer::controller`].
use crate::{
    http::{HttpRequest, HttpResponse, HttpTransport},
    notifications::{NotificationConnector, NotificationSocket},
    wire::{self, trouter, Route},
    Error, ErrorCode, Result,
};
use async_trait::async_trait;
use chrono::{TimeZone, Utc};
use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION, RETRY_AFTER};
use serde::Serialize;
use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, Mutex},
};
use tokio::sync::mpsc;
use url::Url;

/// Message ids are arrival times in milliseconds, as on the real service:
/// the mock's clock starts at the current time and moves at least one
/// millisecond per change, so ids are unique, increasing and recent.
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}
const DEFAULT_PAGE: usize = 50;

/// The kind of a chat the mock holds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MockChatKind {
    OneOnOne,
    Group,
    Meeting,
}
impl MockChatKind {
    fn properties(self) -> (&'static str, &'static str) {
        match self {
            Self::OneOnOne => ("chat", "OneToOneChat"),
            Self::Group => ("chat", "Chat"),
            Self::Meeting => ("meeting", "Meeting"),
        }
    }
}

/// One request the mock answered, without its body or credentials.
#[derive(Clone, Debug, PartialEq)]
pub struct LoggedRequest {
    pub method: String,
    /// `None` for a request to an endpoint the mock does not know.
    pub route: Option<Route>,
    pub status: u16,
}

struct Chat {
    kind: MockChatKind,
    topic: Option<String>,
    members: Vec<String>,
    /// Oldest first.
    messages: Vec<wire::Message>,
    horizon: Option<String>,
    typing: usize,
}

struct Failure {
    route: Option<Route>,
    status: u16,
    retry_after: Option<u64>,
}

struct State {
    me: String,
    names: BTreeMap<String, String>,
    chats: BTreeMap<String, Chat>,
    objects: BTreeMap<String, (Vec<u8>, String)>,
    clock: u64,
    next_object: u64,
    failures: VecDeque<Failure>,
    signed_out: bool,
    log: Vec<LoggedRequest>,
    sockets: Vec<Socket>,
    next_socket: u64,
    next_frame: u64,
    refuse_connections: usize,
}

/// One live-event connection. `None` on `frames` closes it.
struct Socket {
    id: u64,
    surl: String,
    registered: bool,
    frames: mpsc::UnboundedSender<Option<String>>,
}

/// The mock Teams chat service. Cheap to clone; clones share state.
#[derive(Clone)]
pub struct MockTeamsServer {
    state: Arc<Mutex<State>>,
}

impl MockTeamsServer {
    /// A service whose signed-in account is the user `me` (an Entra object id).
    pub fn new(me: &str, my_name: &str) -> Self {
        let mut names = BTreeMap::new();
        names.insert(me.to_ascii_lowercase(), my_name.to_owned());
        Self {
            state: Arc::new(Mutex::new(State {
                me: me.to_ascii_lowercase(),
                names,
                chats: BTreeMap::new(),
                objects: BTreeMap::new(),
                clock: now_ms(),
                next_object: 1,
                failures: VecDeque::new(),
                signed_out: false,
                log: Vec::new(),
                sockets: Vec::new(),
                next_socket: 1,
                next_frame: 1,
                refuse_connections: 0,
            })),
        }
    }

    /// Seed the service and act as other people, as a test would.
    pub fn controller(&self) -> MockController {
        MockController {
            server: self.clone(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Where a chat lives on the chat service, as event resources name it.
fn conversation_link(chat: &str) -> String {
    format!("https://teams.cloud.microsoft/api/chatsvc/amer/v1/users/ME/conversations/{chat}")
}

fn mri(user: &str) -> String {
    format!("8:orgid:{user}")
}

fn rfc3339(ms: u64) -> String {
    Utc.timestamp_millis_opt(ms as i64)
        .single()
        .expect("valid time")
        .to_rfc3339()
}

/// Test-side handle: seed people and chats, act as another person, inject
/// failures and read back what the SDK sent.
pub struct MockController {
    server: MockTeamsServer,
}

impl MockController {
    /// Add a person the account can chat with.
    pub fn add_user(&self, id: &str, name: &str) {
        self.server
            .lock()
            .names
            .insert(id.to_ascii_lowercase(), name.to_owned());
    }

    /// Create a chat with the account and `others` in it; returns its id.
    pub fn create_chat(&self, kind: MockChatKind, topic: Option<&str>, others: &[&str]) -> String {
        let mut state = self.server.lock();
        let id = format!("19:mock{}@thread.v2", state.chats.len() + 1);
        let mut members = vec![state.me.clone()];
        members.extend(others.iter().map(|u| u.to_ascii_lowercase()));
        state.chats.insert(
            id.clone(),
            Chat {
                kind,
                topic: topic.map(str::to_owned),
                members,
                messages: Vec::new(),
                horizon: None,
                typing: 0,
            },
        );
        id
    }

    /// Post a message as `user` (a member), as if they wrote it in Teams.
    /// Returns its id. `html` is the message content.
    pub fn post_as(&self, user: &str, chat: &str, html: &str) -> String {
        let mut state = self.server.lock();
        let user = user.to_ascii_lowercase();
        let name = state.names.get(&user).cloned();
        let id = state.tick();
        let room = state.chats.get_mut(chat).expect("mock chat exists");
        assert!(room.members.contains(&user), "poster must be a member");
        room.messages.push(wire::Message {
            id: Some(id.to_string()),
            conversationid: None,
            from: Some(mri(&user)),
            imdisplayname: name,
            content: html.to_owned(),
            messagetype: wire::RICH_TEXT.to_owned(),
            contenttype: Some("Text".to_owned()),
            originalarrivaltime: Some(rfc3339(id)),
            composetime: Some(rfc3339(id)),
            version: Some(id.to_string()),
            properties: wire::MessageProperties {
                mentions: Some("[]".to_owned()),
                ..Default::default()
            },
            ..Default::default()
        });
        let id = id.to_string();
        state.publish_message(chat, &id, trouter::NEW_MESSAGE);
        id
    }

    /// Edit `user`'s own message, as if they changed it in Teams.
    pub fn edit_as(&self, user: &str, chat: &str, message: &str, html: &str) {
        let mut state = self.server.lock();
        let now = state.tick();
        let stored = state
            .message_mut(chat, message)
            .expect("mock message exists");
        assert_eq!(
            stored.from.as_deref(),
            Some(mri(&user.to_ascii_lowercase()).as_str()),
            "only the author edits"
        );
        stored.content = html.to_owned();
        stored.properties.edittime = Some(now.to_string());
        stored.version = Some(now.to_string());
        state.publish_message(chat, message, trouter::EDITED_MESSAGE);
    }

    /// Delete `user`'s own message, as if they deleted it in Teams.
    pub fn delete_as(&self, user: &str, chat: &str, message: &str) {
        let mut state = self.server.lock();
        let now = state.tick();
        let stored = state
            .message_mut(chat, message)
            .expect("mock message exists");
        assert_eq!(
            stored.from.as_deref(),
            Some(mri(&user.to_ascii_lowercase()).as_str()),
            "only the author deletes"
        );
        stored.content.clear();
        stored.properties.deletetime = Some(now.to_string());
        stored.version = Some(now.to_string());
        state.publish_message(chat, message, trouter::EDITED_MESSAGE);
    }

    /// Show `user` typing in a chat.
    pub fn typing_as(&self, user: &str, chat: &str) {
        let mut state = self.server.lock();
        let user = user.to_ascii_lowercase();
        let id = state.tick();
        assert!(
            state
                .chats
                .get(chat)
                .expect("mock chat exists")
                .members
                .contains(&user),
            "typer must be a member"
        );
        let typing = wire::Message {
            id: Some(id.to_string()),
            conversationid: Some(chat.to_owned()),
            from: Some(mri(&user)),
            messagetype: wire::TYPING.to_owned(),
            originalarrivaltime: Some(rfc3339(id)),
            ..Default::default()
        };
        state.publish(chat, trouter::NEW_MESSAGE, message_resource(chat, typing));
    }

    /// Move the account's read position in a chat as another of its devices
    /// would (the account read up to `message` elsewhere).
    pub fn read_elsewhere(&self, chat: &str, message: &str) {
        let mut state = self.server.lock();
        let now = state.tick();
        let horizon = format!("{message};{now};{message}");
        state.chats.get_mut(chat).expect("mock chat exists").horizon = Some(horizon.clone());
        state.publish_horizon(chat, horizon);
    }

    /// Drop every live-event connection, as a network change or a service
    /// restart does. Changes until the client registers again are not sent.
    pub fn drop_connections(&self) {
        for socket in self.server.lock().sockets.drain(..) {
            let _ = socket.frames.send(None);
        }
    }

    /// Refuse the next `count` live-event connection attempts.
    pub fn refuse_connections(&self, count: usize) {
        self.server.lock().refuse_connections = count;
    }

    /// Tell every connection that the service dropped some of its events
    /// (`trouter.message_loss`): the client should re-read.
    pub fn lose_events(&self) {
        let state = self.server.lock();
        let event = trouter::Event {
            name: trouter::MESSAGE_LOSS.to_owned(),
            args: vec![],
        };
        let frame = format!(
            "5:1+::{}",
            serde_json::to_string(&event).expect("serializable")
        );
        for socket in state.sockets.iter().filter(|s| s.registered) {
            let _ = socket.frames.send(Some(frame.clone()));
        }
    }

    /// Live-event connections registered to receive events.
    pub fn connections(&self) -> usize {
        self.server
            .lock()
            .sockets
            .iter()
            .filter(|s| s.registered)
            .count()
    }

    /// React to a message as `user`.
    pub fn react_as(&self, user: &str, chat: &str, message: &str, key: &str) {
        let mut state = self.server.lock();
        let time = state.tick() as i64;
        let message = state
            .message_mut(chat, message)
            .expect("mock message exists");
        add_emotion(message, key, &mri(&user.to_ascii_lowercase()), time);
    }

    /// Upload an image as another person; returns its object id.
    pub fn upload_object(&self, bytes: &[u8], filename: &str) -> String {
        self.server
            .lock()
            .new_object(bytes.to_vec(), filename.to_owned())
    }

    /// Answer the next request for `route` (any request when `None`) with
    /// `status` instead of doing it.
    pub fn fail_next(&self, route: Option<Route>, status: u16, retry_after: Option<u64>) {
        self.server.lock().failures.push_back(Failure {
            route,
            status,
            retry_after,
        });
    }

    /// Make every request fail with 401, as an expired or revoked sign-in does.
    pub fn sign_out(&self) {
        self.server.lock().signed_out = true;
    }

    /// The chat's messages, oldest first, as the service stores them.
    pub fn messages(&self, chat: &str) -> Vec<wire::Message> {
        self.server
            .lock()
            .chats
            .get(chat)
            .map(|c| c.messages.clone())
            .unwrap_or_default()
    }

    /// The account's read position in a chat.
    pub fn read_position(&self, chat: &str) -> Option<String> {
        self.server.lock().chats.get(chat)?.horizon.clone()
    }

    /// How many typing indicators the account sent to a chat.
    pub fn typing_count(&self, chat: &str) -> usize {
        self.server.lock().chats.get(chat).map_or(0, |c| c.typing)
    }

    /// The bytes of an uploaded media object.
    pub fn object(&self, id: &str) -> Option<Vec<u8>> {
        self.server.lock().objects.get(id).map(|(b, _)| b.clone())
    }

    /// Every request answered so far.
    pub fn requests(&self) -> Vec<LoggedRequest> {
        self.server.lock().log.clone()
    }
}

fn add_emotion(message: &mut wire::Message, key: &str, who: &str, time: i64) {
    let emotions = message.properties.emotions.get_or_insert_with(Vec::new);
    let entry = match emotions.iter_mut().position(|e| e.key == key) {
        Some(at) => &mut emotions[at],
        None => {
            emotions.push(wire::Emotion {
                key: key.to_owned(),
                users: Vec::new(),
            });
            emotions.last_mut().expect("just pushed")
        }
    };
    if !entry.users.iter().any(|u| u.mri.eq_ignore_ascii_case(who)) {
        entry.users.push(wire::EmotionUser {
            mri: who.to_owned(),
            time,
            value: Some(time.to_string()),
        });
    }
}

fn message_resource(chat: &str, message: wire::Message) -> serde_json::Value {
    serde_json::to_value(trouter::MessageResource {
        message,
        conversation_link: conversation_link(chat),
    })
    .expect("serializable")
}

impl State {
    /// Send one change to every registered connection, if the account is in
    /// the chat.
    fn publish(&mut self, chat: &str, resource_type: &str, resource: serde_json::Value) {
        if !self
            .chats
            .get(chat)
            .is_some_and(|c| c.members.contains(&self.me))
        {
            return;
        }
        let body = trouter::EventBody {
            kind: trouter::EVENT_MESSAGE.to_owned(),
            resource_type: resource_type.to_owned(),
            resource_link: Some(conversation_link(chat)),
            resource,
        };
        let id = self.next_frame;
        self.next_frame += 1;
        let request = trouter::Request {
            id,
            method: Some("POST".to_owned()),
            url: Some("/v4/f/mock/messaging".to_owned()),
            body: serde_json::to_string(&body).expect("serializable"),
        };
        let frame = format!(
            "3:::{}",
            serde_json::to_string(&request).expect("serializable")
        );
        for socket in self.sockets.iter().filter(|s| s.registered) {
            let _ = socket.frames.send(Some(frame.clone()));
        }
    }
    fn publish_message(&mut self, chat: &str, id: &str, resource_type: &str) {
        let Some(message) = self
            .chats
            .get(chat)
            .and_then(|c| c.messages.iter().find(|m| m.id.as_deref() == Some(id)))
            .map(|m| self.outgoing(chat, m))
        else {
            return;
        };
        self.publish(chat, resource_type, message_resource(chat, message));
    }
    fn publish_horizon(&mut self, chat: &str, horizon: String) {
        let resource = trouter::ConversationResource {
            id: chat.to_owned(),
            properties: trouter::ConversationResourceProperties {
                consumptionhorizon: horizon,
            },
        };
        let resource = serde_json::to_value(resource).expect("serializable");
        self.publish(chat, trouter::CONVERSATION_UPDATE, resource);
    }
    fn tick(&mut self) -> u64 {
        self.clock = (self.clock + 1).max(now_ms());
        self.clock
    }
    fn new_object(&mut self, bytes: Vec<u8>, filename: String) -> String {
        let id = format!("0-mock-d1-{:032x}", self.next_object);
        self.next_object += 1;
        self.objects.insert(id.clone(), (bytes, filename));
        id
    }
    fn message_mut(&mut self, chat: &str, id: &str) -> Option<&mut wire::Message> {
        self.chats
            .get_mut(chat)?
            .messages
            .iter_mut()
            .find(|m| m.id.as_deref() == Some(id))
    }
    fn conversation(&self, id: &str, chat: &Chat) -> wire::Conversation {
        let (thread_type, product) = chat.kind.properties();
        let last = chat
            .messages
            .iter()
            .rev()
            .find(|m| m.root_message_id.is_none())
            .map(|m| self.outgoing(id, m));
        wire::Conversation {
            id: id.to_owned(),
            thread_properties: wire::ThreadProperties {
                thread_type: Some(thread_type.to_owned()),
                product_thread_type: Some(product.to_owned()),
                topic: chat.topic.clone(),
                ..Default::default()
            },
            properties: wire::ConversationProperties {
                consumptionhorizon: chat.horizon.clone(),
                ..Default::default()
            },
            last_message: last,
            ..Default::default()
        }
    }
    fn outgoing(&self, chat: &str, message: &wire::Message) -> wire::Message {
        let mut message = message.clone();
        message.conversationid = Some(chat.to_owned());
        message
    }
}

/// A JSON or byte answer.
struct Reply {
    status: u16,
    body: Vec<u8>,
    retry_after: Option<u64>,
}
fn json(status: u16, value: &impl Serialize) -> Reply {
    Reply {
        status,
        body: serde_json::to_vec(value).expect("JSON value"),
        retry_after: None,
    }
}
fn status(status: u16) -> Reply {
    json(status, &serde_json::json!({"errorCode": status}))
}

/// The value of `cursor` on a list URL: how many rows earlier pages showed.
fn offset(url: &Url) -> usize {
    url.query_pairs()
        .find(|(k, _)| k == "mockOffset")
        .and_then(|(_, v)| v.parse().ok())
        .unwrap_or(0)
}
fn page_size(url: &Url) -> usize {
    url.query_pairs()
        .find(|(k, _)| k == "pageSize")
        .and_then(|(_, v)| v.parse().ok())
        .filter(|n| *n > 0)
        .unwrap_or(DEFAULT_PAGE)
}
/// The link to the page after `shown` rows, on the request's own collection.
fn next_link(url: &Url, shown: usize, total: usize) -> Option<String> {
    (shown < total).then(|| {
        let mut next = url.clone();
        let size = page_size(url);
        next.query_pairs_mut()
            .clear()
            .append_pair("pageSize", &size.to_string())
            .append_pair("mockOffset", &shown.to_string());
        next.to_string()
    })
}

impl MockTeamsServer {
    fn answer(&self, request: &HttpRequest) -> (Option<Route>, Reply) {
        let route = Route::parse(request.method.as_str(), &request.url);
        let mut state = self.lock();
        let authorized = request
            .headers
            .get(AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .is_some_and(|t| !t.is_empty());
        if !authorized || state.signed_out {
            return (route, status(401));
        }
        if let Some(at) = state
            .failures
            .iter()
            .position(|f| f.route.is_none() || f.route == route)
        {
            let failure = state.failures.remove(at).expect("found");
            let mut reply = status(failure.status);
            reply.retry_after = failure.retry_after;
            return (route, reply);
        }
        let Some(route) = route else {
            return (None, status(404));
        };
        let reply = state.route(&route, request);
        (Some(route), reply)
    }
}

impl State {
    fn member_chat(&self, chat: &str) -> Option<&Chat> {
        self.chats
            .get(chat)
            .filter(|c| c.members.contains(&self.me))
    }

    fn route(&mut self, route: &Route, request: &HttpRequest) -> Reply {
        let url = &request.url;
        let body = request.body.as_deref().unwrap_or_default();
        match route {
            Route::ListConversations => {
                let mut rows: Vec<_> = self
                    .chats
                    .iter()
                    .filter(|(_, c)| c.members.contains(&self.me))
                    .map(|(id, c)| self.conversation(id, c))
                    .collect();
                // Most recent activity first; an empty chat sorts last.
                rows.sort_by(|a, b| {
                    let key =
                        |c: &wire::Conversation| c.last_message.as_ref().and_then(|m| m.id.clone());
                    key(b).cmp(&key(a))
                });
                let (skip, size, total) = (offset(url), page_size(url), rows.len());
                let conversations: Vec<_> = rows.into_iter().skip(skip).take(size).collect();
                let shown = skip + conversations.len();
                json(
                    200,
                    &wire::ConversationPage {
                        conversations,
                        metadata: wire::Metadata {
                            backward_link: next_link(url, shown, total),
                            sync_state: None,
                        },
                    },
                )
            }
            Route::GetConversation { chat } => match self.member_chat(chat) {
                Some(c) => json(200, &self.conversation(chat, c)),
                None => status(404),
            },
            Route::GetThread { chat } => match self.member_chat(chat) {
                Some(c) => json(
                    200,
                    &wire::Thread {
                        id: chat.clone(),
                        properties: wire::ThreadProperties {
                            thread_type: Some(c.kind.properties().0.to_owned()),
                            ..Default::default()
                        },
                        members: c
                            .members
                            .iter()
                            .map(|u| wire::Member {
                                id: mri(u),
                                friendly_name: self.names.get(u).cloned(),
                                role: Some("User".to_owned()),
                            })
                            .collect(),
                        ..Default::default()
                    },
                ),
                None => status(404),
            },
            Route::ListMessages { chat, root } => {
                let Some(c) = self.member_chat(chat) else {
                    return status(404);
                };
                let rows: Vec<_> = c
                    .messages
                    .iter()
                    .rev()
                    .filter(|m| match root {
                        None => m.root_message_id.is_none(),
                        Some(root) => {
                            m.root_message_id.as_deref() == Some(root)
                                || m.id.as_deref() == Some(root)
                        }
                    })
                    .map(|m| self.outgoing(chat, m))
                    .collect();
                let (skip, size, total) = (offset(url), page_size(url), rows.len());
                let messages: Vec<_> = rows.into_iter().skip(skip).take(size).collect();
                let shown = skip + messages.len();
                json(
                    200,
                    &wire::MessagePage {
                        messages,
                        metadata: wire::Metadata {
                            backward_link: next_link(url, shown, total),
                            sync_state: None,
                        },
                    },
                )
            }
            Route::GetMessage { chat, message } => {
                let Some(c) = self.member_chat(chat) else {
                    return status(404);
                };
                match c.messages.iter().find(|m| m.id.as_deref() == Some(message)) {
                    Some(m) => json(200, &self.outgoing(chat, m)),
                    None => status(404),
                }
            }
            Route::PostMessage { chat, root } => {
                let Ok(sent) = serde_json::from_slice::<wire::Message>(body) else {
                    return status(400);
                };
                let me = self.me.clone();
                let name = self.names.get(&me).cloned();
                if self.member_chat(chat).is_none() {
                    return status(404);
                }
                if sent.messagetype == wire::TYPING {
                    self.chats.get_mut(chat).expect("member chat").typing += 1;
                    return json(201, &serde_json::json!({}));
                }
                if sent.messagetype != wire::RICH_TEXT && sent.messagetype != "Text" {
                    return status(400);
                }
                if sent.conversationid.as_deref() != Some(chat.as_str())
                    || sent.from.as_deref().map(str::to_ascii_lowercase) != Some(mri(&me))
                {
                    return status(400);
                }
                for object in sent.amsreferences.iter().flatten() {
                    if !self.objects.contains_key(object) {
                        return status(400);
                    }
                }
                if let Some(root) = root {
                    let c = self.chats.get(chat).expect("member chat");
                    if !c.messages.iter().any(|m| m.id.as_deref() == Some(root)) {
                        return status(404);
                    }
                }
                let id = self.tick();
                let stored = wire::Message {
                    id: Some(id.to_string()),
                    conversationid: None,
                    from: Some(mri(&me)),
                    imdisplayname: name.or(sent.imdisplayname),
                    content: sent.content,
                    messagetype: sent.messagetype,
                    contenttype: sent.contenttype,
                    clientmessageid: sent.clientmessageid,
                    composetime: Some(rfc3339(id)),
                    originalarrivaltime: Some(rfc3339(id)),
                    version: Some(id.to_string()),
                    root_message_id: root.clone(),
                    amsreferences: sent.amsreferences.filter(|r| !r.is_empty()),
                    properties: wire::MessageProperties {
                        mentions: sent.properties.mentions,
                        files: sent.properties.files,
                        ..Default::default()
                    },
                    extra: Default::default(),
                };
                self.chats
                    .get_mut(chat)
                    .expect("member chat")
                    .messages
                    .push(stored);
                self.publish_message(chat, &id.to_string(), trouter::NEW_MESSAGE);
                json(
                    201,
                    &wire::SendResult {
                        original_arrival_time: id,
                    },
                )
            }
            Route::EditMessage { chat, message } => {
                let Ok(edit) = serde_json::from_slice::<wire::Message>(body) else {
                    return status(400);
                };
                let me = mri(&self.me);
                let now = self.tick();
                if self.member_chat(chat).is_none() {
                    return status(404);
                }
                let Some(stored) = self.message_mut(chat, message) else {
                    return status(404);
                };
                if !stored
                    .from
                    .as_deref()
                    .is_some_and(|f| f.eq_ignore_ascii_case(&me))
                    || stored.properties.deletetime.is_some()
                {
                    return status(403);
                }
                stored.content = edit.content;
                stored.properties.mentions = edit.properties.mentions;
                stored.properties.edittime = Some(now.to_string());
                stored.version = Some(now.to_string());
                self.publish_message(chat, message, trouter::EDITED_MESSAGE);
                json(200, &serde_json::json!({}))
            }
            Route::DeleteMessage { chat, message } => {
                let me = mri(&self.me);
                let now = self.tick();
                if self.member_chat(chat).is_none() {
                    return status(404);
                }
                let Some(stored) = self.message_mut(chat, message) else {
                    return status(404);
                };
                if !stored
                    .from
                    .as_deref()
                    .is_some_and(|f| f.eq_ignore_ascii_case(&me))
                {
                    return status(403);
                }
                stored.content.clear();
                stored.properties.deletetime = Some(now.to_string());
                stored.version = Some(now.to_string());
                self.publish_message(chat, message, trouter::EDITED_MESSAGE);
                json(200, &serde_json::json!({}))
            }
            Route::SetEmotion { chat, message } | Route::RemoveEmotion { chat, message } => {
                let Ok(update) = serde_json::from_slice::<wire::EmotionUpdate>(body) else {
                    return status(400);
                };
                let me = mri(&self.me);
                let now = self.tick() as i64;
                if self.member_chat(chat).is_none() {
                    return status(404);
                }
                let Some(stored) = self.message_mut(chat, message) else {
                    return status(404);
                };
                if matches!(route, Route::SetEmotion { .. }) {
                    add_emotion(stored, &update.emotions.key, &me, now);
                } else if let Some(emotions) = &mut stored.properties.emotions {
                    for entry in emotions.iter_mut().filter(|e| e.key == update.emotions.key) {
                        entry.users.retain(|u| !u.mri.eq_ignore_ascii_case(&me));
                    }
                    emotions.retain(|e| !e.users.is_empty());
                }
                json(200, &serde_json::json!({}))
            }
            Route::SetHorizon { chat } => {
                let Ok(update) = serde_json::from_slice::<wire::HorizonUpdate>(body) else {
                    return status(400);
                };
                match self.chats.get_mut(chat) {
                    Some(c) if c.members.contains(&self.me) => {
                        c.horizon = Some(update.consumptionhorizon.clone());
                        self.publish_horizon(chat, update.consumptionhorizon);
                        json(200, &serde_json::json!({}))
                    }
                    _ => status(404),
                }
            }
            Route::CreateObject => {
                let Ok(create) = serde_json::from_slice::<wire::CreateObject>(body) else {
                    return status(400);
                };
                if create.kind != "pish/image"
                    || create
                        .permissions
                        .keys()
                        .any(|c| self.member_chat(c).is_none())
                {
                    return status(400);
                }
                let id = self.new_object(Vec::new(), create.filename);
                json(201, &wire::CreatedObject { id })
            }
            Route::UploadObject { object } => match self.objects.get_mut(object) {
                Some(stored) => {
                    stored.0 = body.to_vec();
                    json(201, &serde_json::json!({}))
                }
                None => status(404),
            },
            Route::Register => {
                let Ok(registration) = serde_json::from_slice::<trouter::Registration>(body) else {
                    return status(400);
                };
                let Some(path) = registration.transports.trouter.first().map(|t| &t.path) else {
                    return status(400);
                };
                match self.sockets.iter_mut().find(|s| &s.surl == path) {
                    Some(socket) => {
                        socket.registered = true;
                        json(201, &serde_json::json!({}))
                    }
                    None => status(400),
                }
            }
            Route::ViewObject { object } => match self.objects.get(object) {
                Some((bytes, _)) => Reply {
                    status: 200,
                    body: bytes.clone(),
                    retry_after: None,
                },
                None => status(404),
            },
        }
    }
}

#[async_trait]
impl HttpTransport for MockTeamsServer {
    async fn execute(&self, request: HttpRequest) -> Result<HttpResponse> {
        let (route, reply) = self.answer(&request);
        self.lock().log.push(LoggedRequest {
            method: request.method.to_string(),
            route,
            status: reply.status,
        });
        let mut headers = HeaderMap::new();
        if let Some(seconds) = reply.retry_after {
            headers.insert(RETRY_AFTER, HeaderValue::from(seconds));
        }
        Ok(HttpResponse {
            status: reply.status,
            headers,
            body: reply.body,
        })
    }
}

/// One live-event connection to the mock.
struct MockSocket {
    server: MockTeamsServer,
    id: u64,
    frames: mpsc::UnboundedReceiver<Option<String>>,
}

#[async_trait]
impl NotificationConnector for MockTeamsServer {
    async fn connect(&self, _url: Url) -> Result<Box<dyn NotificationSocket>> {
        let mut state = self.lock();
        if state.refuse_connections > 0 {
            state.refuse_connections -= 1;
            return Err(Error::new(ErrorCode::Network));
        }
        let id = state.next_socket;
        state.next_socket += 1;
        let (sender, frames) = mpsc::unbounded_channel();
        state.sockets.push(Socket {
            id,
            surl: format!("https://trouter.mock.invalid/v4/f/{id}/"),
            registered: false,
            frames: sender,
        });
        Ok(Box::new(MockSocket {
            server: self.clone(),
            id,
            frames,
        }))
    }
}

#[async_trait]
impl NotificationSocket for MockSocket {
    async fn send(&mut self, frame: String) -> Result<()> {
        // Acks and heartbeats need no answer; authentication gets the
        // forwarding URL to register. The bearer token is checked by the
        // registrar, as the real service does.
        let Some(event) = frame
            .strip_prefix("5:::")
            .and_then(|json| serde_json::from_str::<trouter::Event>(json).ok())
        else {
            return Ok(());
        };
        if event.name != trouter::AUTHENTICATE {
            return Ok(());
        }
        let state = self.server.lock();
        let Some(socket) = state.sockets.iter().find(|s| s.id == self.id) else {
            return Err(Error::new(ErrorCode::Network));
        };
        let connected = trouter::Event {
            name: trouter::CONNECTED.to_owned(),
            args: vec![serde_json::to_value(trouter::Connected {
                surl: socket.surl.clone(),
                extra: Default::default(),
            })
            .expect("serializable")],
        };
        let frame = format!(
            "5:::{}",
            serde_json::to_string(&connected).expect("serializable")
        );
        let _ = socket.frames.send(Some(frame));
        Ok(())
    }
    async fn receive(&mut self) -> Result<Option<String>> {
        Ok(self.frames.recv().await.flatten())
    }
}

impl Drop for MockSocket {
    fn drop(&mut self) {
        self.server.lock().sockets.retain(|s| s.id != self.id);
    }
}
