//! Chats and people as Telegram names them. It wants a hash with every id,
//! which it hands out with the chats and messages an account sees.

use grammers_tl_types::{self as tl, enums};
use messaging_core::{ConversationId, ErrorCode, MessagingError, Result, UserId};
use std::collections::{HashMap, VecDeque};

/// Messages whose chat and reactions are remembered.
const MAX_SEEN: usize = 50_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Chat {
    User(i64),
    /// A small group.
    Group(i64),
    /// A large group, which Telegram keeps as a kind of channel.
    Channel(i64),
}

impl Chat {
    pub(crate) fn of(peer: &enums::Peer) -> Self {
        match peer {
            enums::Peer::User(p) => Self::User(p.user_id),
            enums::Peer::Chat(p) => Self::Group(p.chat_id),
            enums::Peer::Channel(p) => Self::Channel(p.channel_id),
        }
    }

    pub(crate) fn id(self) -> ConversationId {
        let (kind, id) = match self {
            Self::User(id) => ('u', id),
            Self::Group(id) => ('g', id),
            Self::Channel(id) => ('c', id),
        };
        ConversationId::new(format!("{kind}{id}"))
    }

    pub(crate) fn parse(id: &ConversationId) -> Result<Self> {
        let invalid = || MessagingError::new(ErrorCode::Invalid);
        let (kind, number) = id.as_str().split_at_checked(1).ok_or_else(invalid)?;
        let number = number.parse().ok().filter(|n: &i64| *n > 0).ok_or_else(invalid)?;
        let chat = match kind {
            "u" => Self::User(number),
            "g" => Self::Group(number),
            "c" => Self::Channel(number),
            _ => return Err(invalid()),
        };
        // One spelling per chat.
        if chat.id() == *id {
            Ok(chat)
        } else {
            Err(invalid())
        }
    }

    /// Whoever writes as this peer: a person by number, else a group.
    pub(crate) fn author(self) -> UserId {
        match self {
            Self::User(id) => UserId::new(id.to_string()),
            chat => UserId::new(chat.id().as_str()),
        }
    }
}

struct Known {
    hash: Option<i64>,
    name: String,
    /// A chat this client shows.
    shown: bool,
}

/// Ids of messages in large groups count per group, all others per account.
type SeenKey = (Option<i64>, i32);

struct Seen {
    chat: Chat,
    /// Who reacted with what.
    reactions: Vec<(UserId, String)>,
}

pub(crate) struct Book {
    pub(crate) me: i64,
    known: HashMap<Chat, Known>,
    usernames: HashMap<String, i64>,
    seen: HashMap<SeenKey, Seen>,
    order: VecDeque<SeenKey>,
}

fn seen_key(chat: Chat, message: i32) -> SeenKey {
    match chat {
        Chat::Channel(id) => (Some(id), message),
        _ => (None, message),
    }
}

impl Book {
    pub(crate) fn new(me: i64) -> Self {
        Self {
            me,
            known: HashMap::new(),
            usernames: HashMap::new(),
            seen: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    pub(crate) fn learn(&mut self, users: &[enums::User], chats: &[enums::Chat]) {
        for user in users {
            let enums::User::User(user) = user else { continue };
            // A shortened entry's hash is not good for requests.
            if user.min && self.known.contains_key(&Chat::User(user.id)) {
                continue;
            }
            if let Some(name) = &user.username {
                self.usernames.insert(name.to_lowercase(), user.id);
            }
            let known = Known {
                hash: user.access_hash.filter(|_| !user.min),
                name: user_name(user),
                shown: true,
            };
            self.known.insert(Chat::User(user.id), known);
        }
        for chat in chats {
            let (key, hash, name, shown, min) = match chat {
                enums::Chat::Chat(c) => {
                    let gone = c.left || c.deactivated || c.migrated_to.is_some();
                    (Chat::Group(c.id), Some(0), &c.title, !gone, false)
                }
                enums::Chat::Channel(c) => {
                    let shown = c.megagroup && !c.gigagroup && !c.monoforum && !c.left;
                    (Chat::Channel(c.id), c.access_hash.filter(|_| !c.min), &c.title, shown, c.min)
                }
                enums::Chat::Forbidden(c) => (Chat::Group(c.id), None, &c.title, false, false),
                enums::Chat::ChannelForbidden(c) => {
                    (Chat::Channel(c.id), None, &c.title, false, false)
                }
                _ => continue,
            };
            if min && self.known.contains_key(&key) {
                continue;
            }
            self.known.insert(key, Known { hash, name: name.clone(), shown });
        }
    }

    pub(crate) fn name(&self, chat: Chat) -> Option<&str> {
        self.known.get(&chat).map(|known| known.name.as_str())
    }

    pub(crate) fn username(&self, name: &str) -> Option<i64> {
        self.usernames.get(&name.to_lowercase()).copied()
    }

    /// `None` until something about the chat was read.
    pub(crate) fn is_shown(&self, chat: Chat) -> Option<bool> {
        match chat {
            Chat::User(id) if id == self.me => Some(true),
            _ => self.known.get(&chat).map(|known| known.shown),
        }
    }

    /// What requests take, once the chat's hash is known.
    pub(crate) fn input(&self, chat: Chat) -> Option<enums::InputPeer> {
        let hash = || self.known.get(&chat).and_then(|known| known.hash);
        Some(match chat {
            Chat::User(id) if id == self.me => enums::InputPeer::PeerSelf,
            Chat::User(user_id) => {
                tl::types::InputPeerUser { user_id, access_hash: hash()? }.into()
            }
            Chat::Group(chat_id) => tl::types::InputPeerChat { chat_id }.into(),
            Chat::Channel(channel_id) => {
                tl::types::InputPeerChannel { channel_id, access_hash: hash()? }.into()
            }
        })
    }

    pub(crate) fn input_user(&self, user: i64) -> Option<enums::InputUser> {
        match self.input(Chat::User(user))? {
            enums::InputPeer::PeerSelf => Some(enums::InputUser::UserSelf),
            enums::InputPeer::User(p) => {
                Some(tl::types::InputUser { user_id: p.user_id, access_hash: p.access_hash }.into())
            }
            _ => None,
        }
    }

    /// Remembers a message's chat, which a deletion leaves out, and its
    /// reactions. Answers the reactions it had, `None` if it is new.
    pub(crate) fn see(
        &mut self,
        chat: Chat,
        message: i32,
        reactions: Vec<(UserId, String)>,
    ) -> Option<Vec<(UserId, String)>> {
        let key = seen_key(chat, message);
        let before = self.seen.insert(key, Seen { chat, reactions });
        if before.is_none() {
            self.order.push_back(key);
            if self.order.len() > MAX_SEEN {
                if let Some(oldest) = self.order.pop_front() {
                    self.seen.remove(&oldest);
                }
            }
        }
        before.map(|seen| seen.reactions)
    }

    /// Where a message of a small group or a person was, if it was seen.
    pub(crate) fn chat_of(&self, message: i32) -> Option<Chat> {
        self.seen.get(&(None, message)).map(|seen| seen.chat)
    }
}

pub(crate) fn user_name(user: &tl::types::User) -> String {
    if user.deleted {
        return "Deleted account".into();
    }
    let parts = [user.first_name.as_deref(), user.last_name.as_deref()];
    let name = parts.into_iter().flatten().collect::<Vec<_>>().join(" ");
    match name.trim() {
        "" => user.username.clone().unwrap_or_else(|| user.id.to_string()),
        name => name.to_owned(),
    }
}

pub(crate) fn input_channel(peer: &enums::InputPeer) -> Option<enums::InputChannel> {
    match peer {
        enums::InputPeer::Channel(p) => Some(
            tl::types::InputChannel { channel_id: p.channel_id, access_hash: p.access_hash }.into(),
        ),
        _ => None,
    }
}
