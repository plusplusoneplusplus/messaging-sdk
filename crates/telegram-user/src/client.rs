use crate::api::Api;
use crate::message::{compose, file, message, time};
use crate::peers::{input_channel, user_name, Book, Chat};
use crate::session::{Device, TelegramSession};
use crate::{files, live};
use grammers_tl_types::enums::{self, InputPeer, Update};
use grammers_tl_types::{functions, types};
use messaging_core::*;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::sync::OnceCell;

const PAGE: i32 = 100;
/// Files in one album.
const MAX_FILES: usize = 10;
const EVENT_BUFFER: usize = 1024;
const ARCHIVE: i32 = 1;

pub(crate) struct Inner {
    pub(crate) api: Api,
    account: Account,
    book: Mutex<Book>,
    /// Set once every chat was listed, so an unknown one does not exist.
    listed: OnceCell<()>,
}

/// One person's Telegram account. Clones share the connection.
#[derive(Clone)]
pub struct TelegramUserClient {
    inner: Arc<Inner>,
}

struct DialogsAfter {
    date: i32,
    message: i32,
    peer: InputPeer,
}

struct Before(i32);

struct PeopleFrom(i32);

fn error(code: ErrorCode) -> MessagingError {
    MessagingError::new(code)
}

fn message_id(id: &MessageId) -> Result<i32> {
    let number = id.as_str().parse().ok().filter(|n: &i32| *n > 0);
    number.ok_or_else(|| error(ErrorCode::Invalid))
}

/// Messages with the people and chats they name.
struct Found {
    messages: Vec<enums::Message>,
    users: Vec<enums::User>,
    chats: Vec<enums::Chat>,
}

impl From<enums::messages::Messages> for Found {
    fn from(answer: enums::messages::Messages) -> Self {
        use enums::messages::Messages;
        let (messages, users, chats) = match answer {
            Messages::Messages(m) => (m.messages, m.users, m.chats),
            Messages::Slice(m) => (m.messages, m.users, m.chats),
            Messages::ChannelMessages(m) => (m.messages, m.users, m.chats),
            Messages::NotModified(_) => (vec![], vec![], vec![]),
        };
        Self { messages, users, chats }
    }
}

impl Inner {
    pub(crate) fn book(&self) -> MutexGuard<'_, Book> {
        self.book.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn known(&self, chat: Chat) -> Result<Option<InputPeer>> {
        let book = self.book();
        match book.is_shown(chat) {
            Some(false) => Err(error(ErrorCode::NotFound)),
            Some(true) => Ok(book.input(chat)),
            None => Ok(None),
        }
    }

    /// Finds the hash a chat's id needs, listing the chats if it is new.
    async fn peer(&self, id: &ConversationId) -> Result<(Chat, InputPeer)> {
        let chat = Chat::parse(id)?;
        if let Some(peer) = self.known(chat)? {
            return Ok((chat, peer));
        }
        self.list_once().await?;
        let peer = self.known(chat)?.ok_or_else(|| error(ErrorCode::NotFound))?;
        Ok((chat, peer))
    }

    /// Learns the chats and the people in them.
    async fn list_once(&self) -> Result<()> {
        let listed = self
            .listed
            .get_or_try_init(|| async {
                let mut after = None;
                loop {
                    let page = self.dialogs(after.as_ref()).await?;
                    after = page.next;
                    if after.is_none() {
                        return Ok(());
                    }
                }
            })
            .await;
        listed.map(|_| ())
    }

    async fn dialogs(&self, after: Option<&Cursor>) -> Result<Page<Conversation>> {
        use enums::messages::Dialogs;
        let after = after.map(|cursor| cursor.get::<DialogsAfter>()).transpose()?;
        let request = functions::messages::GetDialogs {
            // They come with the first page.
            exclude_pinned: after.is_some(),
            folder_id: None,
            offset_date: after.map_or(0, |a| a.date),
            offset_id: after.map_or(0, |a| a.message),
            offset_peer: after.map_or(InputPeer::Empty, |a| a.peer.clone()),
            limit: PAGE,
            hash: 0,
        };
        let (dialogs, found, whole) = match self.api.read(&request).await? {
            Dialogs::Dialogs(d) => {
                let found = Found { messages: d.messages, users: d.users, chats: d.chats };
                (d.dialogs, found, true)
            }
            Dialogs::Slice(d) => {
                let found = Found { messages: d.messages, users: d.users, chats: d.chats };
                (d.dialogs, found, false)
            }
            Dialogs::NotModified(_) => return Ok(Page::last(vec![])),
        };
        let (items, last) = self.rows(dialogs, found);
        let next = last.filter(|_| !whole).map(Cursor::wrap);
        Ok(Page { items, next })
    }

    /// The chats to show, and where the next page starts.
    fn rows(
        &self,
        dialogs: Vec<enums::Dialog>,
        found: Found,
    ) -> (Vec<Conversation>, Option<DialogsAfter>) {
        let mut book = self.book();
        book.learn(&found.users, &found.chats);
        let newest: HashMap<(Chat, i32), &enums::Message> = found
            .messages
            .iter()
            .filter_map(|m| match m {
                enums::Message::Message(m) => Some((Chat::of(&m.peer_id), m.id)),
                enums::Message::Service(m) => Some((Chat::of(&m.peer_id), m.id)),
                enums::Message::Empty(_) => None,
            })
            .zip(&found.messages)
            .collect();
        let mut rows = vec![];
        let mut last = None;
        for dialog in dialogs {
            let enums::Dialog::Dialog(dialog) = dialog else { continue };
            let chat = Chat::of(&dialog.peer);
            let top = newest.get(&(chat, dialog.top_message)).copied();
            let date = match top {
                Some(enums::Message::Message(m)) => m.date,
                Some(enums::Message::Service(m)) => m.date,
                _ => 0,
            };
            if let (Some(peer), true) = (book.input(chat), date > 0) {
                last = Some(DialogsAfter { date, message: dialog.top_message, peer });
            }
            if book.is_shown(chat) != Some(true) {
                continue;
            }
            let kind = match chat {
                Chat::User(id) if id == book.me => ConversationKind::SelfNotes,
                Chat::User(_) => ConversationKind::Direct,
                _ => ConversationKind::Group,
            };
            let mut row = Conversation::new(chat.id(), kind);
            row.title = book.name(chat).map(ToOwned::to_owned);
            row.unread = Some(dialog.unread_count > 0 || dialog.unread_mark);
            row.unread_count = Some(dialog.unread_count.max(0) as u32);
            row.read_up_to =
                Some(dialog.read_inbox_max_id).filter(|id| *id > 0).map(|id| id.to_string().into());
            row.last_activity = time(date).filter(|_| date > 0);
            row.last_message = top.and_then(|m| message(m, &mut book));
            let enums::PeerNotifySettings::Settings(notify) = &dialog.notify_settings;
            let now = chrono::Utc::now().timestamp();
            row.muted = Some(notify.mute_until.is_some_and(|until| i64::from(until) > now));
            row.pinned = Some(dialog.pinned);
            row.archived = Some(dialog.folder_id == Some(ARCHIVE));
            rows.push(row);
        }
        (rows, last)
    }

    fn messages(&self, found: Found) -> Vec<Message> {
        let mut book = self.book();
        book.learn(&found.users, &found.chats);
        found.messages.iter().filter_map(|m| message(m, &mut book)).collect()
    }

    async fn fetch(&self, peer: &InputPeer, id: i32) -> Result<types::Message> {
        let wanted = vec![types::InputMessageId { id }.into()];
        let answer = match input_channel(peer) {
            Some(channel) => {
                self.api.read(&functions::channels::GetMessages { channel, id: wanted }).await?
            }
            None => self.api.read(&functions::messages::GetMessages { id: wanted }).await?,
        };
        let messages = Found::from(answer).messages;
        messages
            .into_iter()
            .find_map(|m| match m {
                enums::Message::Message(m) if m.id == id => Some(m),
                _ => None,
            })
            .ok_or_else(|| error(ErrorCode::NotFound))
    }

    /// The files as media of a message that is yet to be sent.
    async fn media(
        &self,
        peer: &InputPeer,
        files: &[OutboundAttachment],
    ) -> Result<Vec<enums::InputMedia>> {
        // An album holds pictures or files, never both.
        let photos = files.iter().all(files::is_photo);
        let mut out = vec![];
        for file in files {
            out.push(files::upload(&self.api, file, photos).await?);
        }
        if out.len() == 1 {
            return Ok(out);
        }
        let mut stored = vec![];
        for media in out {
            let request = functions::messages::UploadMedia {
                business_connection_id: None,
                peer: peer.clone(),
                media,
            };
            stored.push(match self.api.read(&request).await? {
                enums::MessageMedia::Photo(types::MessageMediaPhoto {
                    photo: Some(enums::Photo::Photo(p)),
                    ..
                }) => types::InputMediaPhoto {
                    spoiler: false,
                    live_photo: false,
                    id: types::InputPhoto {
                        id: p.id,
                        access_hash: p.access_hash,
                        file_reference: p.file_reference,
                    }
                    .into(),
                    ttl_seconds: None,
                    video: None,
                }
                .into(),
                enums::MessageMedia::Document(types::MessageMediaDocument {
                    document: Some(enums::Document::Document(d)),
                    ..
                }) => types::InputMediaDocument {
                    spoiler: false,
                    id: types::InputDocument {
                        id: d.id,
                        access_hash: d.access_hash,
                        file_reference: d.file_reference,
                    }
                    .into(),
                    video_cover: None,
                    video_timestamp: None,
                    ttl_seconds: None,
                    query: None,
                }
                .into(),
                _ => return Err(error(ErrorCode::Protocol)),
            });
        }
        Ok(stored)
    }
}

/// The id Telegram gave the message sent as `random_id`.
fn sent_id(answer: enums::Updates, random_id: i64) -> Result<MessageId> {
    let updates = match answer {
        enums::Updates::UpdateShortSentMessage(sent) => return Ok(sent.id.to_string().into()),
        enums::Updates::Updates(updates) => updates.updates,
        enums::Updates::Combined(updates) => updates.updates,
        _ => vec![],
    };
    let id = updates.into_iter().find_map(|update| match update {
        Update::MessageId(sent) if sent.random_id == random_id => Some(sent.id),
        _ => None,
    });
    id.map(|id| id.to_string().into()).ok_or(MessagingError::unknown(ErrorCode::Protocol))
}

impl TelegramUserClient {
    /// Connects with a finished sign-in. `Authentication` means that it was
    /// ended, here or on another device.
    pub async fn connect(session: &TelegramSession, device: &Device) -> Result<Self> {
        let api = Api::new(session.api_id, session.data()?, device);
        let request = functions::users::GetUsers { id: vec![enums::InputUser::UserSelf] };
        let users = api.read(&request).await?;
        let Some(enums::User::User(me)) = users.first() else {
            return Err(error(ErrorCode::Protocol));
        };
        let account = Account {
            provider: "telegram",
            id: Chat::User(me.id).author(),
            display_name: Some(user_name(me)),
        };
        let mut book = Book::new(me.id);
        book.learn(&users, &[]);
        let (book, listed) = (Mutex::new(book), OnceCell::new());
        Ok(Self { inner: Arc::new(Inner { api, account, book, listed }) })
    }
}

#[async_trait]
impl MessagingClient for TelegramUserClient {
    fn account(&self) -> Account {
        self.inner.account.clone()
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
            live_messages: true,
            sign_out: true,
            ..Capabilities::default()
        }
    }

    /// Takes this app off the account's list of devices.
    async fn sign_out(&self) -> Result<()> {
        self.inner.api.write(&functions::auth::LogOut {}).await.map(drop)
    }

    /// One stream at a time.
    fn events(&self) -> Result<EventStream> {
        let updates = self.inner.api.updates.clone();
        let updates = updates.try_lock_owned().map_err(|_| error(ErrorCode::Invalid))?;
        let (sender, stream) = EventStream::channel(EVENT_BUFFER);
        tokio::spawn(live::run(self.inner.clone(), updates, sender));
        Ok(stream)
    }

    async fn conversations(&self, cursor: Option<&Cursor>) -> Result<Page<Conversation>> {
        self.inner.dialogs(cursor).await
    }

    async fn conversation(&self, conversation: &ConversationId) -> Result<Conversation> {
        let (_, peer) = self.inner.peer(conversation).await?;
        let peers = vec![types::InputDialogPeer { peer }.into()];
        let enums::messages::PeerDialogs::Dialogs(found) =
            self.inner.api.read(&functions::messages::GetPeerDialogs { peers }).await?;
        let messages = Found { messages: found.messages, users: found.users, chats: found.chats };
        let (rows, _) = self.inner.rows(found.dialogs, messages);
        rows.into_iter().next().ok_or_else(|| error(ErrorCode::NotFound))
    }

    async fn participants(
        &self,
        conversation: &ConversationId,
        cursor: Option<&Cursor>,
    ) -> Result<Page<Participant>> {
        use enums::{ChannelParticipant as InLarge, ChatParticipant as InSmall};
        let (chat, peer) = self.inner.peer(conversation).await?;
        let me = self.inner.book().me;
        let mut next = None;
        let people: Vec<(i64, Role)> = match (chat, input_channel(&peer)) {
            (Chat::User(id), _) if id == me => vec![(me, Role::Member)],
            (Chat::User(id), _) => vec![(me, Role::Member), (id, Role::Member)],
            (Chat::Channel(_), Some(channel)) => {
                let from = cursor.map(|c| c.get::<PeopleFrom>()).transpose()?.map_or(0, |c| c.0);
                let request = functions::channels::GetParticipants {
                    channel,
                    filter: enums::ChannelParticipantsFilter::ChannelParticipantsRecent,
                    offset: from,
                    limit: PAGE,
                    hash: 0,
                };
                let enums::channels::ChannelParticipants::Participants(found) =
                    self.inner.api.read(&request).await?
                else {
                    return Ok(Page::last(vec![]));
                };
                self.inner.book().learn(&found.users, &found.chats);
                let read = found.participants.len() as i32;
                if read > 0 && from + read < found.count {
                    next = Some(Cursor::wrap(PeopleFrom(from + read)));
                }
                let role = |person| match person {
                    InLarge::Participant(p) => Some((p.user_id, Role::Member)),
                    InLarge::ParticipantSelf(p) => Some((p.user_id, Role::Member)),
                    InLarge::Creator(p) => Some((p.user_id, Role::Owner)),
                    InLarge::Admin(p) => Some((p.user_id, Role::Admin)),
                    _ => None,
                };
                found.participants.into_iter().filter_map(role).collect()
            }
            (Chat::Group(chat_id), _) => {
                let enums::messages::ChatFull::Full(found) =
                    self.inner.api.read(&functions::messages::GetFullChat { chat_id }).await?;
                self.inner.book().learn(&found.users, &found.chats);
                let enums::ChatFull::Full(full) = found.full_chat else {
                    return Err(error(ErrorCode::Protocol));
                };
                let enums::ChatParticipants::Participants(people) = full.participants else {
                    return Err(error(ErrorCode::Permission));
                };
                let role = |person| match person {
                    InSmall::Participant(p) => (p.user_id, Role::Member),
                    InSmall::Creator(p) => (p.user_id, Role::Owner),
                    InSmall::Admin(p) => (p.user_id, Role::Admin),
                };
                people.participants.into_iter().map(role).collect()
            }
            _ => return Err(error(ErrorCode::Protocol)),
        };
        let book = self.inner.book();
        let person = |(id, role)| Participant {
            id: Chat::User(id).author(),
            display_name: book.name(Chat::User(id)).map(ToOwned::to_owned),
            role: Some(role),
            is_self: id == me,
        };
        Ok(Page { items: people.into_iter().map(person).collect(), next })
    }

    async fn messages(
        &self,
        conversation: &ConversationId,
        cursor: Option<&Cursor>,
    ) -> Result<Page<Message>> {
        let before = cursor.map(|c| c.get::<Before>()).transpose()?.map_or(0, |c| c.0);
        let (_, peer) = self.inner.peer(conversation).await?;
        let request = functions::messages::GetHistory {
            peer,
            offset_id: before,
            offset_date: 0,
            add_offset: 0,
            limit: PAGE,
            max_id: 0,
            min_id: 0,
            hash: 0,
        };
        let found = Found::from(self.inner.api.read(&request).await?);
        let oldest = found.messages.last().map(enums::Message::id);
        let full = found.messages.len() >= PAGE as usize;
        let next = oldest.filter(|id| full && *id > 1).map(|id| Cursor::wrap(Before(id)));
        Ok(Page { items: self.inner.messages(found), next })
    }

    async fn send(&self, conversation: &ConversationId, draft: Draft) -> Result<MessageId> {
        let reply_to = draft.reply_to.as_ref().map(message_id).transpose()?;
        let empty = draft.text.is_empty() && draft.mentions.is_empty();
        if (empty && draft.attachments.is_empty()) || draft.attachments.len() > MAX_FILES {
            return Err(error(ErrorCode::Invalid));
        }
        let (_, peer) = self.inner.peer(conversation).await?;
        let (text, entities) = compose(&draft, &self.inner.book());
        let reply_to = reply_to.map(|reply_to_msg_id| {
            types::InputReplyToMessage {
                reply_to_msg_id,
                top_msg_id: None,
                reply_to_peer_id: None,
                quote_text: None,
                quote_entities: None,
                quote_offset: None,
                quote_rich: None,
                monoforum_peer_id: None,
                todo_item_id: None,
                poll_option: None,
            }
            .into()
        });
        let mut media = self.inner.media(&peer, &draft.attachments).await?;
        let random_id = files::random_id()?;
        let api = &self.inner.api;
        let answer = match media.len() {
            0 => {
                let request = functions::messages::SendMessage {
                    no_webpage: false,
                    silent: false,
                    background: false,
                    clear_draft: false,
                    noforwards: false,
                    update_stickersets_order: false,
                    invert_media: false,
                    allow_paid_floodskip: false,
                    peer,
                    reply_to,
                    message: text,
                    random_id,
                    reply_markup: None,
                    entities,
                    schedule_date: None,
                    schedule_repeat_period: None,
                    send_as: None,
                    quick_reply_shortcut: None,
                    effect: None,
                    allow_paid_stars: None,
                    suggested_post: None,
                    rich_message: None,
                };
                api.write(&request).await?
            }
            1 => {
                let request = functions::messages::SendMedia {
                    silent: false,
                    background: false,
                    clear_draft: false,
                    noforwards: false,
                    update_stickersets_order: false,
                    invert_media: false,
                    allow_paid_floodskip: false,
                    peer,
                    reply_to,
                    media: media.remove(0),
                    message: text,
                    random_id,
                    reply_markup: None,
                    entities,
                    schedule_date: None,
                    schedule_repeat_period: None,
                    send_as: None,
                    quick_reply_shortcut: None,
                    effect: None,
                    allow_paid_stars: None,
                    suggested_post: None,
                };
                api.write(&request).await?
            }
            _ => {
                let mut caption = Some((random_id, text, entities));
                let mut multi_media = vec![];
                for media in media {
                    // The first item's text shows under the album.
                    let (random_id, message, entities) = match caption.take() {
                        Some(caption) => caption,
                        None => (files::random_id()?, String::new(), None),
                    };
                    multi_media.push(
                        types::InputSingleMedia { media, random_id, message, entities }.into(),
                    );
                }
                let request = functions::messages::SendMultiMedia {
                    silent: false,
                    background: false,
                    clear_draft: false,
                    noforwards: false,
                    update_stickersets_order: false,
                    invert_media: false,
                    allow_paid_floodskip: false,
                    peer,
                    reply_to,
                    multi_media,
                    schedule_date: None,
                    send_as: None,
                    quick_reply_shortcut: None,
                    effect: None,
                    allow_paid_stars: None,
                };
                api.write(&request).await?
            }
        };
        sent_id(answer, random_id)
    }

    async fn edit(
        &self,
        conversation: &ConversationId,
        message: &MessageId,
        draft: Draft,
    ) -> Result<()> {
        let id = message_id(message)?;
        let (_, peer) = self.inner.peer(conversation).await?;
        let (text, entities) = compose(&draft, &self.inner.book());
        let request = functions::messages::EditMessage {
            no_webpage: false,
            invert_media: false,
            peer,
            id,
            message: Some(text),
            media: None,
            reply_markup: None,
            entities,
            schedule_date: None,
            schedule_repeat_period: None,
            quick_reply_shortcut_id: None,
            rich_message: None,
        };
        match self.inner.api.raw(&request).await {
            Err(error) if error.is("MESSAGE_NOT_MODIFIED") => Ok(()),
            answer => answer
                .map(drop)
                .map_err(|error| crate::api::describe(&error, messaging_http::Effect::Write)),
        }
    }

    /// Deletes it for everyone.
    async fn delete(&self, conversation: &ConversationId, message: &MessageId) -> Result<()> {
        let id = vec![message_id(message)?];
        let (_, peer) = self.inner.peer(conversation).await?;
        let api = &self.inner.api;
        let answer = match input_channel(&peer) {
            Some(channel) => {
                api.write(&functions::channels::DeleteMessages { channel, id }).await?
            }
            None => api.write(&functions::messages::DeleteMessages { revoke: true, id }).await?,
        };
        let enums::messages::AffectedMessages::Messages(done) = answer;
        // Telegram answers the same way when it deleted nothing.
        if done.pts_count == 0 {
            let refused = messaging_http::Effect::Write;
            return Err(messaging_http::refused(ErrorCode::NotFound, refused, None));
        }
        Ok(())
    }

    async fn react(
        &self,
        conversation: &ConversationId,
        message: &MessageId,
        key: Option<&str>,
    ) -> Result<()> {
        let msg_id = message_id(message)?;
        let (_, peer) = self.inner.peer(conversation).await?;
        // Telegram's own reactions come without the "show as emoji" mark.
        let emoji = |key: &str| {
            let emoticon = key.trim_end_matches('\u{fe0f}').to_owned();
            types::ReactionEmoji { emoticon }.into()
        };
        let request = functions::messages::SendReaction {
            big: false,
            add_to_recent: false,
            peer,
            msg_id,
            reaction: Some(key.map(emoji).into_iter().collect()),
        };
        self.inner.api.write(&request).await.map(drop)
    }

    async fn mark_read(&self, conversation: &ConversationId, up_to: &MessageId) -> Result<()> {
        let max_id = message_id(up_to)?;
        let (_, peer) = self.inner.peer(conversation).await?;
        let api = &self.inner.api;
        match input_channel(&peer) {
            Some(channel) => {
                api.write(&functions::channels::ReadHistory { channel, max_id }).await.map(drop)
            }
            None => api.write(&functions::messages::ReadHistory { peer, max_id }).await.map(drop),
        }
    }

    async fn set_typing(&self, conversation: &ConversationId) -> Result<()> {
        let (_, peer) = self.inner.peer(conversation).await?;
        let request = functions::messages::SetTyping {
            peer,
            top_msg_id: None,
            action: enums::SendMessageAction::SendMessageTypingAction,
        };
        self.inner.api.write(&request).await.map(drop)
    }

    async fn create_group(&self, title: &str, members: &[UserId]) -> Result<ConversationId> {
        let known = || -> Option<Vec<_>> {
            let book = self.inner.book();
            members.iter().map(|id| book.input_user(id.as_str().parse().ok()?)).collect()
        };
        let mut users = known();
        if users.is_none() {
            self.inner.list_once().await?;
            users = known();
        }
        let users = users.ok_or_else(|| error(ErrorCode::NotFound))?;
        let request =
            functions::messages::CreateChat { users, title: title.into(), ttl_period: None };
        let enums::messages::InvitedUsers::Users(made) = self.inner.api.write(&request).await?;
        let (users, chats) = match made.updates {
            enums::Updates::Updates(u) => (u.users, u.chats),
            enums::Updates::Combined(u) => (u.users, u.chats),
            _ => (vec![], vec![]),
        };
        self.inner.book().learn(&users, &chats);
        let made = chats.iter().find_map(|chat| match chat {
            enums::Chat::Chat(chat) => Some(Chat::Group(chat.id).id()),
            _ => None,
        });
        made.ok_or(MessagingError::unknown(ErrorCode::Protocol))
    }

    async fn download_attachment(
        &self,
        conversation: &ConversationId,
        message: &MessageId,
        attachment: &str,
        max_bytes: usize,
    ) -> Result<Vec<u8>> {
        let id = message_id(message)?;
        let (_, peer) = self.inner.peer(conversation).await?;
        // The address of a file expires, so read a new one.
        let found = self.inner.fetch(&peer, id).await?;
        let file = found.media.as_ref().and_then(file).filter(|file| file.id() == attachment);
        let file = file.ok_or_else(|| error(ErrorCode::NotFound))?;
        files::download(&self.inner.api, &file, max_bytes).await
    }
}
