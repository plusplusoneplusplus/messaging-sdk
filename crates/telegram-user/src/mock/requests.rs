//! What each request does.

use super::link::{answer, blank, bytes, constructor};
use super::password::SRP_ID;
use super::*;
use grammers_tl_types::{functions, name_for_id, Deserializable, Identifiable, RemoteCall};
use grammers_tl_types::{Cursor, Serializable};

type Reply = Result<Vec<u8>, (i32, String)>;
type Sender = mpsc::UnboundedSender<Out>;

const MSGS_ACK: u32 = 0x62d6b459;
/// The longest message Telegram takes.
const MAX_TEXT: usize = 4096;

fn refuse<T>(code: i32, name: &str) -> Result<T, (i32, String)> {
    Err((code, name.into()))
}

pub(super) fn handle(controller: &Controller, dc: i32, out: &Sender, id: i64, body: &[u8]) {
    // The protocol's own messages are answered without a wrapper.
    match constructor(body) {
        MSGS_ACK => return,
        functions::PingDelayDisconnect::CONSTRUCTOR_ID => {
            let ping: functions::PingDelayDisconnect = parse(body);
            let pong = types::Pong { msg_id: id, ping_id: ping.ping_id };
            let _ = out.send(Out::Send(bytes(enums::Pong::from(pong))));
            return;
        }
        functions::GetFutureSalts::CONSTRUCTOR_ID => {
            // One salt for good.
            let salt = types::FutureSalt { valid_since: 0, valid_until: i32::MAX, salt: 1 };
            let salts = grammers_tl_types::RawVec(vec![salt]);
            let salts = types::FutureSalts { req_msg_id: id, now: now(), salts };
            let _ = out.send(Out::Send(bytes(enums::FutureSalts::from(salts))));
            return;
        }
        _ => {}
    }
    let mut state = controller.state();
    let name = name_for_id(constructor(body)).to_owned();
    state.seen.push(name.clone());
    controller.asked.notify_waiters();
    let planned = state.faults.iter().position(|(names, _)| names.contains(&name));
    let fault = planned.map(|at| state.faults.remove(at).1);
    let reply = match &fault {
        Some(Fault::Error { code, name }) => refuse(*code, name),
        _ => state.answer(dc, out, body),
    };
    if matches!(fault, Some(Fault::LostResponse)) {
        let _ = out.send(Out::Close);
        return;
    }
    let reply = reply.unwrap_or_else(|(error_code, error_message)| {
        bytes(enums::RpcError::from(types::RpcError { error_code, error_message }))
    });
    let _ = out.send(Out::Send(answer(id, &reply)));
    if let Some(connection) = state.connections.iter_mut().find(|c| c.out.same_channel(out)) {
        connection.active = true;
    }
}

/// Reads a request and checks that nothing is left over.
fn parse<R: Deserializable>(body: &[u8]) -> R {
    let mut cursor = Cursor::from_slice(&body[4..]);
    let request = R::deserialize(&mut cursor).expect("a request in Telegram's schema");
    assert_eq!(cursor.pos(), body.len() - 4, "bytes after a request");
    request
}

/// An answer of the type the request asks for.
fn ok<R: RemoteCall>(value: R::Return) -> Reply
where
    R::Return: Serializable,
{
    Ok(value.to_bytes())
}

impl State {
    fn answer(&mut self, dc: i32, out: &Sender, body: &[u8]) -> Reply {
        macro_rules! route {
            ($($request:ty => $run:expr),* $(,)?) => {
                match constructor(body) {
                    $(<$request>::CONSTRUCTOR_ID => {
                        let run: fn(&mut State, $request, i32, &Sender) -> Result<_, _> = $run;
                        run(self, parse(body), dc, out).and_then(ok::<$request>)
                    })*
                    other => panic!("the mock does not answer {}", name_for_id(other)),
                }
            };
        }
        use functions::*;
        // Its type has the wrapped request in it.
        if constructor(body) == 0xda9b0d0d {
            return Ok(bytes(self.config(dc)));
        }
        let open = [
            auth::SendCode::CONSTRUCTOR_ID,
            auth::SignIn::CONSTRUCTOR_ID,
            auth::CheckPassword::CONSTRUCTOR_ID,
            auth::ImportAuthorization::CONSTRUCTOR_ID,
            account::GetPassword::CONSTRUCTOR_ID,
        ];
        let imported = dc != HOME && constructor(body) == upload::GetFile::CONSTRUCTOR_ID;
        let at_home = self.signed_in && dc == HOME;
        if !open.contains(&constructor(body)) && !at_home && !(imported && self.signed_in) {
            return refuse(401, "AUTH_KEY_UNREGISTERED");
        }
        route! {
            auth::SendCode => |_, r, dc, _| {
                if r.api_id != API_ID || r.api_hash != API_HASH {
                    return refuse(400, "API_ID_INVALID");
                }
                if r.phone_number != PHONE {
                    return refuse(400, "PHONE_NUMBER_INVALID");
                }
                if dc != HOME {
                    return refuse(303, "PHONE_MIGRATE_2");
                }
                Ok(types::auth::SentCode {
                    r#type: types::auth::SentCodeTypeApp { length: 5 }.into(),
                    phone_code_hash: "code-hash".into(),
                    next_type: None,
                    timeout: None,
                }
                .into())
            },
            auth::SignIn => |state, r, _, _| {
                if r.phone_code_hash != "code-hash" || r.phone_code.as_deref() != Some(CODE) {
                    return refuse(400, "PHONE_CODE_INVALID");
                }
                if state.lock.is_some() {
                    return refuse(401, "SESSION_PASSWORD_NEEDED");
                }
                Ok(state.sign_in())
            },
            auth::CheckPassword => |state, r, _, _| {
                let enums::InputCheckPasswordSrp::Srp(proof) = r.password else {
                    return refuse(400, "PASSWORD_HASH_INVALID");
                };
                let lock = state.lock.as_ref().expect("a password to check");
                if proof.srp_id != SRP_ID || !lock.opens(&proof.a, &proof.m1) {
                    return refuse(400, "PASSWORD_HASH_INVALID");
                }
                Ok(state.sign_in())
            },
            auth::ExportAuthorization => |_, r, _, _| {
                Ok(types::auth::ExportedAuthorization { id: ME, bytes: vec![r.dc_id as u8] }.into())
            },
            auth::ImportAuthorization => |state, r, dc, _| {
                if r.id != ME || r.bytes != [dc as u8] {
                    return refuse(400, "AUTH_BYTES_INVALID");
                }
                Ok(state.authorization())
            },
            auth::LogOut => |state, _, _, _| {
                state.signed_in = false;
                Ok(types::auth::LoggedOut { future_auth_token: None }.into())
            },
            account::GetPassword => |state, _, _, _| {
                let mut settings: types::account::Password = blank(&[
                    bytes(0i32),
                    bytes(enums::PasswordKdfAlgo::Unknown),
                    bytes(enums::SecurePasswordKdfAlgo::Unknown),
                ]);
                if let Some(lock) = &state.lock {
                    settings.has_password = true;
                    settings.current_algo = Some(lock.algorithm().into());
                    settings.srp_b = Some(lock.public());
                    settings.srp_id = Some(SRP_ID);
                    settings.hint = Some("the usual".into());
                }
                Ok(settings.into())
            },
            users::GetUsers => |state, r, _, _| {
                assert_eq!(r.id, [enums::InputUser::UserSelf]);
                Ok(vec![state.users[&ME].clone().into()])
            },
            updates::GetState => |state, _, _, _| Ok(state.position()),
            updates::GetDifference => |state, r, _, _| Ok(state.difference(r.pts, r.date)),
            updates::GetChannelDifference => |state, r, _, _| {
                let enums::InputChannel::Channel(channel) = &r.channel else {
                    return refuse(400, "CHANNEL_INVALID");
                };
                Ok(state.channel_difference(channel.channel_id, r.pts))
            },
            messages::GetDialogs => |state, r, _, _| state.dialogs(r),
            messages::GetPeerDialogs => |state, r, _, _| {
                let mut chats = vec![];
                for peer in &r.peers {
                    let enums::InputDialogPeer::Peer(p) = peer else {
                        return refuse(400, "PEER_ID_INVALID");
                    };
                    chats.push(state.find(&p.peer)?);
                }
                let (dialogs, messages) = state.dialog_rows(&chats);
                Ok(types::messages::PeerDialogs {
                    dialogs,
                    messages,
                    chats: state.all_chats(),
                    users: state.all_users(),
                    state: state.position(),
                }
                .into())
            },
            messages::GetHistory => |state, r, _, _| {
                let chat = state.find(&r.peer)?;
                let all = &state.rooms[&chat].messages;
                let older = |m: &&enums::Message| r.offset_id == 0 || m.id() < r.offset_id;
                let page = all.iter().rev().filter(older).take(r.limit.min(100) as usize);
                let (page, count) = (page.cloned().collect(), all.len() as i32);
                Ok(state.found(chat, page, count))
            },
            messages::GetMessages => |state, r, _, _| {
                let rooms = state.rooms.iter().filter(|(chat, _)| log_of(**chat).is_none());
                let all: Vec<_> = rooms.flat_map(|(_, room)| &room.messages).cloned().collect();
                Ok(state.picked(Chat::User(ME), &all, &r.id))
            },
            channels::GetMessages => |state, r, _, _| {
                let chat = state.find_channel(&r.channel)?;
                let all = state.rooms[&chat].messages.clone();
                Ok(state.picked(chat, &all, &r.id))
            },
            messages::GetFullChat => |state, r, _, _| {
                let Some(room) = state.rooms.get(&Chat::Group(r.chat_id)) else {
                    return refuse(400, "CHAT_ID_INVALID");
                };
                let person = |user_id: &i64| match *user_id {
                    ME => types::ChatParticipantCreator { user_id: ME, rank: None }.into(),
                    user_id => {
                        types::ChatParticipant { user_id, inviter_id: ME, date: now(), rank: None }
                            .into()
                    }
                };
                let participants = types::ChatParticipants {
                    chat_id: r.chat_id,
                    participants: room.members.iter().map(person).collect(),
                    version: 1,
                };
                let full: types::ChatFull = blank(&[
                    bytes(0i32),
                    bytes(r.chat_id),
                    bytes(String::new()),
                    bytes(enums::ChatParticipants::from(participants)),
                    bytes(notify_settings(false)),
                ]);
                Ok(types::messages::ChatFull {
                    full_chat: full.into(),
                    chats: state.all_chats(),
                    users: state.all_users(),
                }
                .into())
            },
            channels::GetParticipants => |state, r, _, _| {
                let chat = state.find_channel(&r.channel)?;
                let members = &state.rooms[&chat].members;
                let person = |user_id: &i64| {
                    let mut person: types::ChannelParticipant = blank(&[]);
                    person.user_id = *user_id;
                    person.into()
                };
                let page = members.iter().skip(r.offset as usize).take(r.limit as usize);
                Ok(types::channels::ChannelParticipants {
                    count: members.len() as i32,
                    participants: page.map(person).collect(),
                    chats: state.all_chats(),
                    users: state.all_users(),
                }
                .into())
            },
            messages::SendMessage => |state, r, _, out| {
                let chat = state.find(&r.peer)?;
                if r.message.trim().is_empty() {
                    return refuse(400, "MESSAGE_EMPTY");
                }
                let update =
                    state.send(chat, r.message, r.entities, r.reply_to, None, Some(out))?;
                let sent = sent(&update);
                Ok(match (chat, &update) {
                    // Telegram answers in short where the client knows the rest.
                    (Chat::User(_), enums::Update::NewMessage(new)) => {
                        types::UpdateShortSentMessage {
                            out: true,
                            id: sent.id,
                            pts: new.pts,
                            pts_count: new.pts_count,
                            date: sent.date,
                            media: None,
                            entities: sent.entities.clone(),
                            ttl_period: None,
                        }
                        .into()
                    }
                    _ => {
                        let id = types::UpdateMessageId { id: sent.id, random_id: r.random_id };
                        state.updates(vec![id.into(), update])
                    }
                })
            },
            messages::SendMedia => |state, r, _, out| {
                let chat = state.find(&r.peer)?;
                let media = state.media(r.media)?;
                let update =
                    state.send(chat, r.message, r.entities, r.reply_to, Some(media), Some(out))?;
                let id = types::UpdateMessageId { id: sent(&update).id, random_id: r.random_id };
                Ok(state.updates(vec![id.into(), update]))
            },
            messages::UploadMedia => |state, r, _, _| {
                state.find(&r.peer)?;
                state.media(r.media)
            },
            messages::SendMultiMedia => |state, r, _, out| {
                let chat = state.find(&r.peer)?;
                let mut updates = vec![];
                for enums::InputSingleMedia::Media(item) in r.multi_media {
                    let uploaded = matches!(
                        item.media,
                        enums::InputMedia::UploadedPhoto(_) | enums::InputMedia::UploadedDocument(_)
                    );
                    if uploaded {
                        return refuse(400, "MEDIA_INVALID");
                    }
                    let media = Some(state.media(item.media)?);
                    let reply_to = r.reply_to.clone();
                    let update =
                        state.send(chat, item.message, item.entities, reply_to, media, Some(out))?;
                    let id =
                        types::UpdateMessageId { id: sent(&update).id, random_id: item.random_id };
                    updates.extend([id.into(), update]);
                }
                Ok(state.updates(updates))
            },
            messages::EditMessage => |state, r, _, _| {
                let chat = state.find(&r.peer)?;
                let text = r.message.unwrap_or_default();
                let before = state.rooms[&chat].messages.iter().find_map(|m| match m {
                    enums::Message::Message(m) if m.id == r.id => Some((m.out, m.message.clone())),
                    _ => None,
                });
                match before {
                    None => return refuse(400, "MESSAGE_ID_INVALID"),
                    Some((false, _)) => return refuse(403, "MESSAGE_AUTHOR_REQUIRED"),
                    Some((_, before)) if before == text => {
                        return refuse(400, "MESSAGE_NOT_MODIFIED")
                    }
                    _ => {}
                }
                let entities = state.entities(r.entities);
                let update = state.change(chat, r.id, |message| {
                    message.message = text;
                    message.entities = entities;
                    message.edit_date = Some(now());
                });
                Ok(state.updates(update.into_iter().collect()))
            },
            messages::DeleteMessages => |state, r, _, out| {
                assert!(r.revoke, "deleted only for oneself");
                let mut count = 0;
                for id in r.id {
                    let holds = |room: &Room| room.messages.iter().any(|m| m.id() == id);
                    let mut rooms = state.rooms.iter().filter(|(chat, _)| log_of(**chat).is_none());
                    let chat = rooms.find(|(_, room)| holds(room)).map(|(chat, _)| *chat);
                    let update = chat.and_then(|chat| state.remove(chat, id));
                    if let Some(update) = update {
                        state.push(update, Some(out));
                        count += 1;
                    }
                }
                Ok(state.affected(None, count))
            },
            channels::DeleteMessages => |state, r, _, out| {
                let chat = state.find_channel(&r.channel)?;
                let mut count = 0;
                for id in r.id {
                    if let Some(update) = state.remove(chat, id) {
                        state.push(update, Some(out));
                        count += 1;
                    }
                }
                Ok(state.affected(log_of(chat), count))
            },
            messages::SendReaction => |state, r, _, out| {
                let chat = state.find(&r.peer)?;
                let key = r.reaction.unwrap_or_default().into_iter().next().map(|key| match key {
                    enums::Reaction::Emoji(r) => r.emoticon,
                    _ => panic!("the mock takes only emoji"),
                });
                if key.as_ref().is_some_and(|key| key.contains('\u{fe0f}')) {
                    return refuse(400, "REACTION_INVALID");
                }
                let Some(update) = state.react(chat, r.msg_id, ME, key.as_deref()) else {
                    return refuse(400, "MESSAGE_ID_INVALID");
                };
                state.push(update.clone(), Some(out));
                Ok(state.updates(vec![update]))
            },
            messages::ReadHistory => |state, r, _, out| {
                let chat = state.find(&r.peer)?;
                state.read_by_me(chat, r.max_id, out);
                Ok(state.affected(None, 1))
            },
            channels::ReadHistory => |state, r, _, out| {
                let chat = state.find_channel(&r.channel)?;
                state.read_by_me(chat, r.max_id, out);
                Ok(true)
            },
            messages::SetTyping => |state, r, _, _| {
                let chat = state.find(&r.peer)?;
                state.room(chat).typed += 1;
                Ok(true)
            },
            messages::CreateChat => |state, r, _, _| {
                let id = state.next_id();
                let mut members = vec![ME];
                for user in &r.users {
                    match user {
                        enums::InputUser::User(u) if u.access_hash == hash(u.user_id) => {
                            members.push(u.user_id)
                        }
                        _ => return refuse(400, "USER_ID_INVALID"),
                    }
                }
                state.clock += 1;
                let room = Room {
                    title: r.title,
                    members,
                    broadcast: false,
                    pinned: false,
                    archived: false,
                    muted: false,
                    messages: vec![],
                    read_up_to: 0,
                    typed: 0,
                    active: state.clock,
                };
                state.rooms.insert(Chat::Group(id), room);
                let mut updates = state.updates(vec![]);
                if let enums::Updates::Updates(updates) = &mut updates {
                    updates.chats = state.chat(Chat::Group(id)).into_iter().collect();
                }
                Ok(types::messages::InvitedUsers { updates, missing_invitees: vec![] }.into())
            },
            upload::SaveFilePart => |state, r, _, _| {
                state.parts.entry(r.file_id).or_default().insert(r.file_part, r.bytes);
                Ok(true)
            },
            upload::SaveBigFilePart => |state, r, _, _| {
                state.parts.entry(r.file_id).or_default().insert(r.file_part, r.bytes);
                Ok(true)
            },
            upload::GetFile => |state, r, dc, _| {
                let (id, access_hash, size) = match r.location {
                    enums::InputFileLocation::InputPhotoFileLocation(l) => {
                        (l.id, l.access_hash, l.thumb_size)
                    }
                    enums::InputFileLocation::InputDocumentFileLocation(l) => {
                        (l.id, l.access_hash, l.thumb_size)
                    }
                    _ => return refuse(400, "LOCATION_INVALID"),
                };
                let Some(file) = state.files.get(&id).filter(|_| access_hash == hash(id)) else {
                    return refuse(400, "LOCATION_INVALID");
                };
                if file.dc != dc {
                    return refuse(303, &format!("FILE_MIGRATE_{}", file.dc));
                }
                assert!(matches!(size.as_str(), "" | "x"), "not the largest size");
                assert!(r.limit % 4096 == 0 && r.offset % i64::from(r.limit) == 0, "a bad part");
                let rest = file.bytes.iter().skip(r.offset as usize);
                Ok(types::upload::File {
                    r#type: enums::storage::FileType::FileUnknown,
                    mtime: 0,
                    bytes: rest.take(r.limit as usize).copied().collect(),
                }
                .into())
            },
        }
    }

    fn config(&self, dc: i32) -> enums::Config {
        let option = |(id, port): (i32, &u16)| {
            let mut option: types::DcOption = blank(&[]);
            option.r#static = true;
            option.id = id;
            option.ip_address = "127.0.0.1".into();
            option.port = i32::from(*port);
            option.into()
        };
        let options: Vec<enums::DcOption> = (1..).zip(&self.ports).map(option).collect();
        let config: types::Config = blank(&[
            bytes(0i32),
            bytes(now()),
            bytes(now() + 3600),
            bytes(false),
            bytes(dc),
            bytes(options),
        ]);
        config.into()
    }

    fn authorization(&self) -> enums::auth::Authorization {
        types::auth::Authorization {
            setup_password_required: false,
            otherwise_relogin_days: None,
            tmp_sessions: None,
            future_auth_token: None,
            user: self.users[&ME].clone().into(),
        }
        .into()
    }

    fn sign_in(&mut self) -> enums::auth::Authorization {
        self.signed_in = true;
        self.authorization()
    }

    fn position(&self) -> enums::updates::State {
        let pts = self.logs.get(&None).map_or(1, |log| log.pts);
        types::updates::State { pts, qts: 0, date: now(), seq: 0, unread_count: 0 }.into()
    }

    fn difference(&self, pts: i32, date: i32) -> enums::updates::Difference {
        let none = Log::default();
        let log = self.logs.get(&None).unwrap_or(&none);
        if pts < log.forgotten {
            return types::updates::DifferenceTooLong { pts: log.pts }.into();
        }
        let (mut new_messages, mut other_updates) = (vec![], vec![]);
        for (_, update) in log.entries.iter().filter(|(at, _)| *at > pts) {
            match update {
                enums::Update::NewMessage(new) => new_messages.push(new.message.clone()),
                other => other_updates.push(other.clone()),
            }
        }
        // Large groups are only named; their changes are asked for apart.
        for channel in self.logs.keys() {
            let newest = channel
                .and_then(|id| self.rooms.get(&Chat::Channel(id)))
                .and_then(|room| room.messages.last());
            let date_of = |m: &enums::Message| match m {
                enums::Message::Message(m) => m.date,
                enums::Message::Service(m) => m.date,
                enums::Message::Empty(_) => 0,
            };
            if let (Some(channel_id), true) = (*channel, newest.map_or(0, date_of) >= date) {
                other_updates.push(types::UpdateChannelTooLong { channel_id, pts: None }.into());
            }
        }
        types::updates::Difference {
            new_messages,
            new_encrypted_messages: vec![],
            other_updates,
            chats: self.all_chats(),
            users: self.all_users(),
            state: self.position(),
        }
        .into()
    }

    fn channel_difference(&self, id: i64, pts: i32) -> enums::updates::ChannelDifference {
        let log = &self.logs[&Some(id)];
        if pts < log.forgotten {
            let (dialogs, messages) = self.dialog_rows(&[Chat::Channel(id)]);
            let mut dialog = dialogs.into_iter().next().expect("the group's row");
            if let enums::Dialog::Dialog(dialog) = &mut dialog {
                dialog.pts = Some(log.pts);
            }
            return types::updates::ChannelDifferenceTooLong {
                r#final: true,
                timeout: None,
                dialog,
                messages,
                chats: self.all_chats(),
                users: self.all_users(),
            }
            .into();
        }
        let (mut new_messages, mut other_updates) = (vec![], vec![]);
        for (_, update) in log.entries.iter().filter(|(at, _)| *at > pts) {
            match update {
                enums::Update::NewChannelMessage(new) => new_messages.push(new.message.clone()),
                other => other_updates.push(other.clone()),
            }
        }
        types::updates::ChannelDifference {
            r#final: true,
            pts: log.pts,
            timeout: None,
            new_messages,
            other_updates,
            chats: self.all_chats(),
            users: self.all_users(),
        }
        .into()
    }

    fn find(&self, input: &enums::InputPeer) -> Result<Chat, (i32, String)> {
        let (chat, valid, name) = match input {
            enums::InputPeer::PeerSelf => (Chat::User(ME), true, "PEER_ID_INVALID"),
            enums::InputPeer::User(p) => {
                let valid = p.access_hash == hash(p.user_id);
                (Chat::User(p.user_id), valid, "PEER_ID_INVALID")
            }
            enums::InputPeer::Chat(p) => (Chat::Group(p.chat_id), true, "CHAT_ID_INVALID"),
            enums::InputPeer::Channel(p) => {
                let valid = p.access_hash == hash(p.channel_id);
                (Chat::Channel(p.channel_id), valid, "CHANNEL_INVALID")
            }
            _ => return refuse(400, "PEER_ID_INVALID"),
        };
        if valid && self.rooms.contains_key(&chat) {
            Ok(chat)
        } else {
            refuse(400, name)
        }
    }

    fn find_channel(&self, input: &enums::InputChannel) -> Result<Chat, (i32, String)> {
        match input {
            enums::InputChannel::Channel(c) => self.find(
                &types::InputPeerChannel { channel_id: c.channel_id, access_hash: c.access_hash }
                    .into(),
            ),
            _ => refuse(400, "CHANNEL_INVALID"),
        }
    }

    fn found(
        &self,
        chat: Chat,
        messages: Vec<enums::Message>,
        count: i32,
    ) -> enums::messages::Messages {
        let (chats, users, topics) = (self.all_chats(), self.all_users(), vec![]);
        if let Some(log) = log_of(chat).map(|id| self.logs.get(&Some(id))) {
            let pts = log.map_or(1, |log| log.pts);
            return types::messages::ChannelMessages {
                inexact: false,
                pts,
                count,
                offset_id_offset: None,
                messages,
                topics,
                chats,
                users,
            }
            .into();
        }
        if count as usize == messages.len() {
            return types::messages::Messages { messages, topics, chats, users }.into();
        }
        types::messages::MessagesSlice {
            inexact: false,
            count,
            next_rate: None,
            offset_id_offset: None,
            search_flood: None,
            messages,
            topics,
            chats,
            users,
        }
        .into()
    }

    fn picked(
        &self,
        chat: Chat,
        all: &[enums::Message],
        ids: &[enums::InputMessage],
    ) -> enums::messages::Messages {
        let pick = |wanted: &enums::InputMessage| {
            let enums::InputMessage::Id(wanted) = wanted else { panic!("an unknown kind of id") };
            let found = all.iter().find(|m| m.id() == wanted.id).cloned();
            found.unwrap_or_else(|| types::MessageEmpty { id: wanted.id, peer_id: None }.into())
        };
        let messages: Vec<_> = ids.iter().map(pick).collect();
        let count = messages.len() as i32;
        self.found(chat, messages, count)
    }

    fn dialogs(
        &self,
        r: functions::messages::GetDialogs,
    ) -> Result<enums::messages::Dialogs, (i32, String)> {
        let mut chats: Vec<Chat> = self
            .rooms
            .iter()
            .filter(|(_, room)| !room.messages.is_empty() || room.members.len() > 1)
            .map(|(chat, _)| *chat)
            .collect();
        chats.sort_by_key(|chat| {
            let room = &self.rooms[chat];
            (!room.pinned, std::cmp::Reverse(room.active))
        });
        let total = chats.len();
        if r.exclude_pinned {
            chats.retain(|chat| !self.rooms[chat].pinned);
        }
        if r.offset_peer != enums::InputPeer::Empty {
            let after = self.find(&r.offset_peer)?;
            let at = chats.iter().position(|chat| *chat == after).map_or(0, |at| at + 1);
            chats.drain(..at);
        }
        let whole = r.offset_peer == enums::InputPeer::Empty && chats.len() <= r.limit as usize;
        chats.truncate(r.limit as usize);
        let (dialogs, messages) = self.dialog_rows(&chats);
        let (chats, users) = (self.all_chats(), self.all_users());
        Ok(if whole {
            types::messages::Dialogs { dialogs, messages, chats, users }.into()
        } else {
            let count = total as i32;
            types::messages::DialogsSlice { count, dialogs, messages, chats, users }.into()
        })
    }

    fn dialog_rows(&self, chats: &[Chat]) -> (Vec<enums::Dialog>, Vec<enums::Message>) {
        let (mut rows, mut messages) = (vec![], vec![]);
        for chat in chats {
            let room = &self.rooms[chat];
            let newest = room.messages.last();
            messages.extend(newest.cloned());
            let unread = room.messages.iter().filter(|m| match m {
                enums::Message::Message(m) => !m.out && m.id > room.read_up_to,
                _ => false,
            });
            let mut row: types::Dialog = blank(&[
                bytes(0i32),
                bytes(peer(*chat)),
                bytes(newest.map_or(0, enums::Message::id)),
                bytes(room.read_up_to),
                bytes(0i32),
                bytes(unread.count() as i32),
                bytes(0i32),
                bytes(0i32),
                bytes(0i32),
                bytes(notify_settings(room.muted)),
            ]);
            row.pinned = room.pinned;
            row.folder_id = Some(i32::from(room.archived));
            rows.push(row.into());
        }
        (rows, messages)
    }

    /// Entities as the server stores them.
    fn entities(
        &self,
        sent: Option<Vec<enums::MessageEntity>>,
    ) -> Option<Vec<enums::MessageEntity>> {
        let keep = |entity| match entity {
            enums::MessageEntity::InputMessageEntityMentionName(e) => {
                let user_id = match e.user_id {
                    enums::InputUser::UserSelf => ME,
                    enums::InputUser::User(u) if u.access_hash == hash(u.user_id) => u.user_id,
                    _ => return None,
                };
                let (offset, length) = (e.offset, e.length);
                Some(types::MessageEntityMentionName { offset, length, user_id }.into())
            }
            other => Some(other),
        };
        sent.map(|entities| entities.into_iter().filter_map(keep).collect())
    }

    fn send(
        &mut self,
        chat: Chat,
        text: String,
        entities: Option<Vec<enums::MessageEntity>>,
        reply_to: Option<enums::InputReplyTo>,
        media: Option<enums::MessageMedia>,
        out: Option<&Sender>,
    ) -> Result<enums::Update, (i32, String)> {
        if text.chars().count() > MAX_TEXT {
            return refuse(400, "MESSAGE_TOO_LONG");
        }
        let mut message = self.write(chat, ME, &text);
        message.entities = self.entities(entities);
        message.media = media;
        if let Some(enums::InputReplyTo::Message(to)) = reply_to {
            if !self.rooms[&chat].messages.iter().any(|m| m.id() == to.reply_to_msg_id) {
                return refuse(400, "REPLY_MESSAGE_ID_INVALID");
            }
            let mut header: types::MessageReplyHeader = blank(&[]);
            header.reply_to_msg_id = Some(to.reply_to_msg_id);
            message.reply_to = Some(header.into());
        }
        let update = self.add(chat, message.into());
        self.push(update.clone(), out);
        Ok(update)
    }

    fn media(&mut self, input: enums::InputMedia) -> Result<enums::MessageMedia, (i32, String)> {
        let mut take = |file: enums::InputFile| {
            let (id, parts, name) = match file {
                enums::InputFile::File(f) => (f.id, f.parts, f.name),
                enums::InputFile::Big(f) => (f.id, f.parts, f.name),
                _ => return refuse(400, "FILE_PARTS_INVALID"),
            };
            let found = self.parts.remove(&id).unwrap_or_default();
            if found.len() != parts as usize {
                return refuse(400, "FILE_PARTS_INVALID");
            }
            Ok((name, found.into_values().flatten().collect::<Vec<u8>>()))
        };
        let id = match input {
            enums::InputMedia::UploadedPhoto(media) => {
                let (name, bytes) = take(media.file)?;
                self.keep_file(HOME, &name, "image/jpeg", bytes, true)
            }
            enums::InputMedia::UploadedDocument(media) => {
                let (name, bytes) = take(media.file)?;
                self.keep_file(HOME, &name, &media.mime_type, bytes, false)
            }
            enums::InputMedia::Photo(types::InputMediaPhoto {
                id: enums::InputPhoto::Photo(photo),
                ..
            }) => photo.id,
            enums::InputMedia::Document(types::InputMediaDocument {
                id: enums::InputDocument::Document(document),
                ..
            }) => document.id,
            _ => return refuse(400, "MEDIA_INVALID"),
        };
        match self.files.get(&id) {
            Some(file) => Ok(file.media.clone()),
            None => refuse(400, "MEDIA_INVALID"),
        }
    }

    fn affected(&self, channel: Option<i64>, count: i32) -> enums::messages::AffectedMessages {
        let pts = self.logs.get(&channel).map_or(1, |log| log.pts);
        types::messages::AffectedMessages { pts, pts_count: count }.into()
    }

    fn read_by_me(&mut self, chat: Chat, max_id: i32, out: &Sender) {
        self.room(chat).read_up_to = max_id;
        let update = match chat {
            // Tells the number, but does not use one up.
            Chat::Channel(channel_id) => types::UpdateReadChannelInbox {
                folder_id: None,
                channel_id,
                max_id,
                still_unread_count: 0,
                pts: self.logs.entry(log_of(chat)).or_default().pts,
            }
            .into(),
            _ => self.log(chat, |pts| {
                types::UpdateReadHistoryInbox {
                    folder_id: None,
                    peer: peer(chat),
                    top_msg_id: None,
                    max_id,
                    still_unread_count: 0,
                    pts,
                    pts_count: 1,
                }
                .into()
            }),
        };
        self.push(update, Some(out));
    }
}

fn notify_settings(muted: bool) -> enums::PeerNotifySettings {
    let mut settings: types::PeerNotifySettings = blank(&[]);
    settings.mute_until = muted.then_some(i32::MAX);
    settings.into()
}

fn sent(update: &enums::Update) -> types::Message {
    match update {
        enums::Update::NewMessage(types::UpdateNewMessage {
            message: enums::Message::Message(message),
            ..
        })
        | enums::Update::NewChannelMessage(types::UpdateNewChannelMessage {
            message: enums::Message::Message(message),
            ..
        }) => message.clone(),
        _ => panic!("not a sent message"),
    }
}
