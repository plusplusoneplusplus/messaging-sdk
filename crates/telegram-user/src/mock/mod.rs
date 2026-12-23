//! A Telegram server for tests. It speaks MTProto over TCP, encryption
//! included, with Telegram's published types, and keeps one account's chats.
//! Two data centres: the account lives in the second, and what other people
//! share is stored in the first.
//!
//! Only the exchange that makes a new key is left out, because a client
//! accepts it from Telegram's own servers alone.

mod link;
mod password;
mod requests;

use crate::peers::Chat;
use crate::session::TelegramSession;
use chrono::Utc;
use grammers_tl_types::{enums, types};
use link::{blank, bytes, Link};
use password::Lock;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, Notify};
use tokio::task::JoinHandle;

/// The account's own user id.
pub const ME: i64 = 1000;
pub const API_ID: i32 = 12345;
pub const API_HASH: &str = "mock-app-hash";
pub const PHONE: &str = "+15550100";
pub const CODE: &str = "24680";
const KEY: [u8; 256] = [0x42; 256];
const HOME: i32 = 2;

/// How the next matching request goes wrong.
#[derive(Clone, Debug)]
pub enum Fault {
    /// Do nothing and answer with this error.
    Error { code: i32, name: String },
    /// Do the work, then drop the connection instead of answering.
    LostResponse,
}

impl Fault {
    pub fn error(code: i32, name: &str) -> Self {
        Self::Error { code, name: name.into() }
    }
    pub fn rate_limit(wait: Duration) -> Self {
        Self::Error { code: 420, name: format!("FLOOD_WAIT_{}", wait.as_secs()) }
    }
}

enum Out {
    Send(Vec<u8>),
    Close,
}

struct Connection {
    dc: i32,
    out: mpsc::UnboundedSender<Out>,
    /// It asked for something, so it is told what happens.
    active: bool,
}

struct StoredFile {
    dc: i32,
    bytes: Vec<u8>,
    media: enums::MessageMedia,
}

struct Room {
    title: String,
    members: Vec<i64>,
    broadcast: bool,
    pinned: bool,
    archived: bool,
    muted: bool,
    messages: Vec<enums::Message>,
    read_up_to: i32,
    typed: usize,
    /// When something last happened, to list the newest first.
    active: u64,
}

/// What happened, numbered: one log for the account, one per large group.
struct Log {
    pts: i32,
    /// Changes up to here are too old to repeat.
    forgotten: i32,
    entries: Vec<(i32, enums::Update)>,
}

impl Default for Log {
    fn default() -> Self {
        Self { pts: 1, forgotten: 0, entries: vec![] }
    }
}

#[derive(Default)]
struct State {
    ports: Vec<u16>,
    users: BTreeMap<i64, types::User>,
    rooms: HashMap<Chat, Room>,
    logs: HashMap<Option<i64>, Log>,
    files: HashMap<i64, StoredFile>,
    parts: HashMap<i64, BTreeMap<i32, Vec<u8>>>,
    signed_in: bool,
    lock: Option<Lock>,
    connections: Vec<Connection>,
    /// Names of the requests received, such as `messages.sendMessage`.
    seen: Vec<String>,
    faults: Vec<(Vec<String>, Fault)>,
    last_id: i64,
    clock: u64,
}

pub struct MockServer {
    controller: Controller,
    tasks: Vec<JoinHandle<()>>,
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.tasks.iter().for_each(JoinHandle::abort);
        self.controller.state().connections.clear();
    }
}

impl MockServer {
    /// Starts with an account that is signed in and has no chats.
    pub async fn start() -> Self {
        let controller = Controller::default();
        let mut tasks = vec![];
        let mut ports = vec![];
        for dc in 1..=HOME {
            let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind a loopback port");
            ports.push(listener.local_addr().expect("a bound address").port());
            let controller = controller.clone();
            tasks.push(tokio::spawn(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    tokio::spawn(serve(controller.clone(), dc, stream));
                }
            }));
        }
        let mut state = controller.state();
        state.ports = ports;
        state.signed_in = true;
        let mut me = user(ME, "Mock Me");
        me.is_self = true;
        state.users.insert(ME, me);
        drop(state);
        Self { controller, tasks }
    }

    pub fn controller(&self) -> Controller {
        self.controller.clone()
    }

    /// For `SignInOptions::mock`.
    pub fn address(&self) -> String {
        TelegramSession::new(API_ID, 1, &KEY, self.controller.state().ports.clone()).to_secret()
    }

    /// The finished sign-in of the mock's account.
    pub fn session(&self) -> TelegramSession {
        TelegramSession::new(API_ID, HOME, &KEY, self.controller.state().ports.clone())
    }
}

async fn serve(controller: Controller, dc: i32, stream: TcpStream) {
    let _ = stream.set_nodelay(true);
    let (mut reader, mut writer) = stream.into_split();
    let (out, mut outbox) = mpsc::unbounded_channel();
    controller.state().connections.push(Connection { dc, out: out.clone(), active: false });
    let mut link = Link::new(KEY);
    // Read apart from writing, so no frame is dropped half read.
    let (frames, mut inbox) = mpsc::unbounded_channel();
    let reading = tokio::spawn(async move {
        while let Some(frame) = link::read_frame(&mut reader).await {
            if frames.send(frame).is_err() {
                return;
            }
        }
    });
    loop {
        tokio::select! {
            biased;
            item = outbox.recv() => match item {
                Some(Out::Send(body)) if link.write(&mut writer, &body).await => {}
                _ => break,
            },
            frame = inbox.recv() => {
                let Some(frame) = frame else { break };
                for (id, body) in link.open(frame) {
                    requests::handle(&controller, dc, &out, id, &body);
                }
            }
        }
    }
    reading.abort();
    controller.state().connections.retain(|c| !c.out.same_channel(&out));
}

fn now() -> i32 {
    Utc::now().timestamp() as i32
}

/// The secret number that goes with an id.
fn hash(id: i64) -> i64 {
    id * 7 + 1
}

fn user(id: i64, name: &str) -> types::User {
    let mut user: types::User = blank(&[]);
    let (first, last) = name.split_once(' ').unwrap_or((name, ""));
    user.id = id;
    user.access_hash = Some(hash(id));
    user.first_name = Some(first.into());
    user.last_name = Some(last.into()).filter(|last: &String| !last.is_empty());
    user
}

fn peer(chat: Chat) -> enums::Peer {
    match chat {
        Chat::User(user_id) => types::PeerUser { user_id }.into(),
        Chat::Group(chat_id) => types::PeerChat { chat_id }.into(),
        Chat::Channel(channel_id) => types::PeerChannel { channel_id }.into(),
    }
}

fn log_of(chat: Chat) -> Option<i64> {
    match chat {
        Chat::Channel(id) => Some(id),
        _ => None,
    }
}

impl State {
    fn chat(&self, chat: Chat) -> Option<enums::Chat> {
        let room = self.rooms.get(&chat)?;
        let photo = || bytes(enums::ChatPhoto::Empty);
        Some(match chat {
            Chat::User(_) => return None,
            Chat::Group(id) => {
                let fixed = [bytes(0i32), bytes(id), bytes(room.title.clone()), photo()];
                enums::Chat::Chat(blank(&fixed))
            }
            Chat::Channel(id) => {
                let title = bytes(room.title.clone());
                let mut chat: types::Channel =
                    blank(&[bytes(0i32), bytes(0i32), bytes(id), title, photo()]);
                chat.access_hash = Some(hash(id));
                chat.megagroup = !room.broadcast;
                chat.broadcast = room.broadcast;
                chat.into()
            }
        })
    }

    fn all_users(&self) -> Vec<enums::User> {
        self.users.values().cloned().map(Into::into).collect()
    }

    fn all_chats(&self) -> Vec<enums::Chat> {
        self.rooms.keys().filter_map(|chat| self.chat(*chat)).collect()
    }

    fn updates(&self, updates: Vec<enums::Update>) -> enums::Updates {
        types::Updates {
            updates,
            users: self.all_users(),
            chats: self.all_chats(),
            date: now(),
            seq: 0,
        }
        .into()
    }

    /// Tells the connections that listen, except the one named.
    fn push(&self, update: enums::Update, except: Option<&mpsc::UnboundedSender<Out>>) {
        let body = bytes(self.updates(vec![update]));
        for to in self.connections.iter().filter(|c| c.active && c.dc == HOME) {
            if !except.is_some_and(|out| to.out.same_channel(out)) {
                let _ = to.out.send(Out::Send(body.clone()));
            }
        }
    }

    /// Numbers a change of a chat and remembers it.
    fn log(&mut self, chat: Chat, make: impl FnOnce(i32) -> enums::Update) -> enums::Update {
        let log = self.logs.entry(log_of(chat)).or_default();
        log.pts += 1;
        let update = make(log.pts);
        log.entries.push((log.pts, update.clone()));
        self.clock += 1;
        if let Some(room) = self.rooms.get_mut(&chat) {
            room.active = self.clock;
        }
        update
    }

    fn next_message_id(&self, chat: Chat) -> i32 {
        let shares = |other: &Chat| log_of(*other) == log_of(chat);
        let rooms = self.rooms.iter().filter(|(other, _)| shares(other));
        rooms.flat_map(|(_, room)| &room.messages).map(enums::Message::id).max().unwrap_or(0) + 1
    }

    fn next_id(&mut self) -> i64 {
        self.last_id += 1;
        5000 + self.last_id
    }

    fn write(&mut self, chat: Chat, from: i64, text: &str) -> types::Message {
        let id = self.next_message_id(chat);
        let mut message: types::Message =
            blank(&[bytes(0i32), bytes(0i32), bytes(id), bytes(peer(chat))]);
        message.date = now();
        message.message = text.into();
        message.out = from == ME;
        message.post = self.rooms.get(&chat).is_some_and(|room| room.broadcast);
        // Telegram leaves it out where the chat says it.
        let said = matches!(chat, Chat::User(_)) || message.post;
        message.from_id = (!said).then(|| peer(Chat::User(from)));
        message
    }

    /// Stores a new message and says what happened.
    fn add(&mut self, chat: Chat, message: enums::Message) -> enums::Update {
        self.room(chat).messages.push(message.clone());
        self.log(chat, |pts| match chat {
            Chat::Channel(_) => {
                types::UpdateNewChannelMessage { message, pts, pts_count: 1 }.into()
            }
            _ => types::UpdateNewMessage { message, pts, pts_count: 1 }.into(),
        })
    }

    fn room(&mut self, chat: Chat) -> &mut Room {
        self.rooms.get_mut(&chat).expect("a chat of the mock")
    }

    fn change(
        &mut self,
        chat: Chat,
        id: i32,
        change: impl FnOnce(&mut types::Message),
    ) -> Option<enums::Update> {
        let found = self.rooms.get_mut(&chat)?.messages.iter_mut().find(|m| m.id() == id)?;
        let enums::Message::Message(message) = found else { return None };
        change(message);
        let message = found.clone();
        Some(self.log(chat, |pts| match chat {
            Chat::Channel(_) => {
                types::UpdateEditChannelMessage { message, pts, pts_count: 1 }.into()
            }
            _ => types::UpdateEditMessage { message, pts, pts_count: 1 }.into(),
        }))
    }

    fn remove(&mut self, chat: Chat, id: i32) -> Option<enums::Update> {
        let messages = &mut self.rooms.get_mut(&chat)?.messages;
        let at = messages.iter().position(|m| m.id() == id)?;
        messages.remove(at);
        let messages = vec![id];
        Some(self.log(chat, |pts| {
            match chat {
                Chat::Channel(channel_id) => {
                    types::UpdateDeleteChannelMessages { channel_id, messages, pts, pts_count: 1 }
                        .into()
                }
                _ => types::UpdateDeleteMessages { messages, pts, pts_count: 1 }.into(),
            }
        }))
    }

    /// One reaction per person; `None` takes it back.
    fn react(&mut self, chat: Chat, id: i32, who: i64, key: Option<&str>) -> Option<enums::Update> {
        let messages = &mut self.rooms.get_mut(&chat)?.messages;
        let message = messages.iter_mut().find_map(|m| match m {
            enums::Message::Message(m) if m.id == id => Some(m),
            _ => None,
        })?;
        let mut all = match message.reactions.take() {
            Some(enums::MessageReactions::Reactions(r)) => r.recent_reactions.unwrap_or_default(),
            None => vec![],
        };
        all.retain(|enums::MessagePeerReaction::Reaction(r)| r.peer_id != peer(Chat::User(who)));
        if let Some(key) = key {
            let reaction = types::MessagePeerReaction {
                big: false,
                unread: false,
                my: who == ME,
                peer_id: peer(Chat::User(who)),
                date: now(),
                reaction: types::ReactionEmoji { emoticon: key.into() }.into(),
            };
            all.push(reaction.into());
        }
        let mut results: Vec<types::ReactionCount> = vec![];
        for enums::MessagePeerReaction::Reaction(r) in &all {
            let chosen_order = r.my.then_some(0);
            match results.iter_mut().find(|count| count.reaction == r.reaction) {
                Some(count) => {
                    count.count += 1;
                    count.chosen_order = count.chosen_order.or(chosen_order);
                }
                None => results.push(types::ReactionCount {
                    chosen_order,
                    reaction: r.reaction.clone(),
                    count: 1,
                }),
            }
        }
        let reactions: enums::MessageReactions = types::MessageReactions {
            min: false,
            can_see_list: true,
            reactions_as_tags: false,
            results: results.into_iter().map(Into::into).collect(),
            recent_reactions: Some(all),
            top_reactors: None,
        }
        .into();
        message.reactions = Some(reactions.clone());
        let update = types::UpdateMessageReactions {
            peer: peer(chat),
            msg_id: id,
            top_msg_id: None,
            saved_peer_id: None,
            reactions,
        };
        Some(update.into())
    }

    fn keep_file(
        &mut self,
        dc: i32,
        name: &str,
        mime_type: &str,
        bytes: Vec<u8>,
        photo: bool,
    ) -> i64 {
        let id = self.next_id();
        let size = bytes.len();
        let reference = b"ref".to_vec();
        let media = if photo {
            let sizes =
                [("s", 10, 10, 9), ("x", 800, 600, size as i32)].map(|(kind, w, h, size)| {
                    types::PhotoSize { r#type: kind.into(), w, h, size }.into()
                });
            let photo = types::Photo {
                has_stickers: false,
                id,
                access_hash: hash(id),
                file_reference: reference,
                date: now(),
                sizes: sizes.into(),
                video_sizes: None,
                dc_id: dc,
            };
            let mut media: types::MessageMediaPhoto = blank(&[]);
            media.photo = Some(photo.into());
            media.into()
        } else {
            let name = types::DocumentAttributeFilename { file_name: name.into() };
            let document = types::Document {
                id,
                access_hash: hash(id),
                file_reference: reference,
                date: now(),
                mime_type: mime_type.into(),
                size: size as i64,
                thumbs: None,
                video_thumbs: None,
                dc_id: dc,
                attributes: vec![name.into()],
            };
            let mut media: types::MessageMediaDocument = blank(&[]);
            media.document = Some(document.into());
            enums::MessageMedia::Document(media)
        };
        self.files.insert(id, StoredFile { dc, bytes, media });
        id
    }
}

/// A message the server holds, in plain words.
pub struct SentMessage {
    pub id: i32,
    pub from_self: bool,
    pub text: String,
    pub reply_to: Option<i32>,
    /// People named by their id.
    pub mentions: Vec<i64>,
    pub file: Option<Vec<u8>>,
    /// Emoji and who set it.
    pub reactions: Vec<(String, i64)>,
}

impl SentMessage {
    fn new(message: &types::Message, files: &HashMap<i64, StoredFile>) -> Self {
        let mention = |entity: &enums::MessageEntity| match entity {
            enums::MessageEntity::MentionName(mention) => Some(mention.user_id),
            _ => None,
        };
        let file = message.media.as_ref().and_then(|media| match media {
            enums::MessageMedia::Photo(media) => media.photo.as_ref().map(enums::Photo::id),
            enums::MessageMedia::Document(media) => {
                media.document.as_ref().map(enums::Document::id)
            }
            _ => None,
        });
        let reactions = message
            .reactions
            .iter()
            .flat_map(|enums::MessageReactions::Reactions(r)| r.recent_reactions.iter().flatten());
        let reaction = |enums::MessagePeerReaction::Reaction(r): &enums::MessagePeerReaction| match (
            &r.reaction,
            &r.peer_id,
        ) {
            (enums::Reaction::Emoji(emoji), enums::Peer::User(user)) => {
                Some((emoji.emoticon.clone(), user.user_id))
            }
            _ => None,
        };
        Self {
            id: message.id,
            from_self: message.out,
            text: message.message.clone(),
            reply_to: message.reply_to.as_ref().and_then(|reply| match reply {
                enums::MessageReplyHeader::Header(header) => header.reply_to_msg_id,
                _ => None,
            }),
            mentions: message.entities.iter().flatten().filter_map(mention).collect(),
            file: file.and_then(|id| files.get(&id)).map(|file| file.bytes.clone()),
            reactions: reactions.filter_map(reaction).collect(),
        }
    }
}

/// The hands of everyone else on Telegram. Clones share the server. Chats go
/// by the ids the client uses, `u7`, `g8` or `c9`.
#[derive(Clone, Default)]
pub struct Controller {
    state: Arc<Mutex<State>>,
    /// Something was asked.
    asked: Arc<Notify>,
}

fn chat(id: &str) -> Chat {
    Chat::parse(&id.into()).expect("an id such as u7, g8 or c9")
}

impl Controller {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Adds a person and the chat with them, `u<id>`.
    pub fn add_user(&self, id: i64, name: &str) {
        self.state().users.insert(id, user(id, name));
        self.add_room(Chat::User(id), name, &[], false);
    }

    pub fn set_username(&self, id: i64, username: &str) {
        let mut state = self.state();
        state.users.get_mut(&id).expect("a user").username = Some(username.into());
    }

    fn add_room(&self, chat: Chat, title: &str, members: &[i64], broadcast: bool) {
        let mut state = self.state();
        state.clock += 1;
        let room = Room {
            title: title.into(),
            members: [&[ME], members].concat(),
            broadcast,
            pinned: false,
            archived: false,
            muted: false,
            messages: vec![],
            read_up_to: 0,
            typed: 0,
            active: state.clock,
        };
        state.rooms.insert(chat, room);
    }

    /// `g<id>` makes a small group, `c<id>` a large one.
    pub fn add_group(&self, id: &str, title: &str, members: &[i64]) {
        self.add_room(chat(id), title, members, false);
    }

    /// A channel only its owner writes in, `c<id>`.
    pub fn add_broadcast(&self, id: &str, title: &str) {
        self.add_room(chat(id), title, &[], true);
    }

    pub fn arrange(&self, id: &str, pinned: bool, archived: bool, muted: bool) {
        let mut state = self.state();
        let room = state.room(chat(id));
        (room.pinned, room.archived, room.muted) = (pinned, archived, muted);
    }

    /// `from` writes in a chat; answers the message's id.
    pub fn post(&self, id: &str, from: i64, text: &str) -> i32 {
        self.post_with(id, from, text, |_| {})
    }

    /// The same, for a message with more than text.
    pub fn post_with(
        &self,
        id: &str,
        from: i64,
        text: &str,
        more: impl FnOnce(&mut types::Message),
    ) -> i32 {
        let mut state = self.state();
        let mut message = state.write(chat(id), from, text);
        more(&mut message);
        let update = state.add(chat(id), message.clone().into());
        state.push(update, None);
        message.id
    }

    pub fn share_file(&self, id: &str, from: i64, name: &str, mime_type: &str, file: &[u8]) -> i32 {
        let media = {
            let mut state = self.state();
            let photo = mime_type == "image/jpeg";
            let file = state.keep_file(1, name, mime_type, file.to_vec(), photo);
            state.files[&file].media.clone()
        };
        self.post_with(id, from, "", |message| message.media = Some(media))
    }

    pub fn edit(&self, id: &str, message: i32, text: &str) {
        let mut state = self.state();
        let update = state.change(chat(id), message, |message| {
            message.message = text.into();
            message.edit_date = Some(now());
        });
        state.push(update.expect("a message to edit"), None);
    }

    pub fn delete(&self, id: &str, message: i32) {
        let mut state = self.state();
        let update = state.remove(chat(id), message).expect("a message to delete");
        state.push(update, None);
    }

    pub fn react(&self, id: &str, message: i32, who: i64, key: Option<&str>) {
        let mut state = self.state();
        let update = state.react(chat(id), message, who, key).expect("a message to react to");
        state.push(update, None);
    }

    /// Gives a group a new name, which shows as a line in the chat.
    pub fn rename(&self, id: &str, title: &str) {
        let mut state = self.state();
        let key = chat(id);
        state.room(key).title = title.into();
        let action = types::MessageActionChatEditTitle { title: title.into() };
        let line: types::MessageService = blank(&[
            bytes(0i32),
            bytes(state.next_message_id(key)),
            bytes(peer(key)),
            bytes(now()),
            bytes(enums::MessageAction::from(action)),
        ]);
        let update = state.add(key, line.into());
        state.push(update, None);
    }

    pub fn type_in(&self, id: &str, who: i64) {
        let action = enums::SendMessageAction::SendMessageTypingAction;
        let from_id = peer(Chat::User(who));
        let update = match chat(id) {
            Chat::User(user_id) => {
                types::UpdateUserTyping { user_id, top_msg_id: None, action }.into()
            }
            Chat::Group(chat_id) => types::UpdateChatUserTyping { chat_id, from_id, action }.into(),
            Chat::Channel(channel_id) => {
                types::UpdateChannelUserTyping { channel_id, top_msg_id: None, from_id, action }
                    .into()
            }
        };
        self.state().push(update, None);
    }

    /// The other person reads up to a message.
    pub fn read(&self, id: &str, up_to: i32) {
        let mut state = self.state();
        let update = state.log(chat(id), |pts| {
            types::UpdateReadHistoryOutbox {
                peer: peer(chat(id)),
                max_id: up_to,
                pts,
                pts_count: 1,
            }
            .into()
        });
        state.push(update, None);
    }

    pub fn has_chat(&self, id: &str) -> bool {
        Chat::parse(&id.into()).is_ok_and(|chat| self.state().rooms.contains_key(&chat))
    }

    /// What a chat holds, oldest first, without lines such as a new name.
    pub fn sent(&self, id: &str) -> Vec<SentMessage> {
        let state = self.state();
        let messages = state.rooms.get(&chat(id)).into_iter().flat_map(|room| &room.messages);
        let plain = messages.filter_map(|message| match message {
            enums::Message::Message(message) => Some(SentMessage::new(message, &state.files)),
            _ => None,
        });
        plain.collect()
    }

    pub fn read_up_to(&self, id: &str) -> i32 {
        self.state().room(chat(id)).read_up_to
    }

    /// How often the account showed as typing.
    pub fn typed(&self, id: &str) -> usize {
        self.state().room(chat(id)).typed
    }

    /// How many requests of this name came, such as `messages.sendMessage`.
    pub fn count(&self, name: &str) -> usize {
        self.state().seen.iter().filter(|seen| *seen == name).count()
    }

    /// Waits until a request of this name came `times` times.
    pub async fn wait_for(&self, name: &str, times: usize) {
        loop {
            let asked = self.asked.notified();
            if self.count(name) >= times {
                return;
            }
            asked.await;
        }
    }

    /// The next request with one of these names gets `fault`.
    pub fn fail_next(&self, names: &[&str], fault: Fault) {
        let names = names.iter().map(|name| (*name).to_owned()).collect();
        self.state().faults.push((names, fault));
    }

    /// The account asks for a password from the next sign-in on.
    pub fn set_password(&self, password: &str) {
        self.state().lock = Some(Lock::new(password));
    }

    /// Ends the sign-in, as from the list of devices on a phone.
    pub fn revoke(&self) {
        self.state().signed_in = false;
    }

    pub fn is_signed_in(&self) -> bool {
        self.state().signed_in
    }

    /// Cuts every connection.
    pub fn drop_connections(&self) {
        for connection in self.state().connections.drain(..) {
            let _ = connection.out.send(Out::Close);
        }
    }

    /// Stops repeating what happened so far, as after a long absence.
    pub fn forget_changes(&self) {
        for log in self.state().logs.values_mut() {
            log.forgotten = log.pts;
        }
    }
}
