//! Messages between Telegram's form and the shared one.

use crate::peers::{Book, Chat};
use chrono::{DateTime, Utc};
use grammers_tl_types::enums::{
    self, Document, DocumentAttribute as Attribute, MessageEntity as Entity, MessageMedia, Photo,
    PhotoSize,
};
use grammers_tl_types::types;
use messaging_core::{
    Attachment, AttachmentKind, Author, Body, Draft, Mention, Message, Reaction, Span, UserId,
};

pub(crate) fn time(seconds: i32) -> Option<DateTime<Utc>> {
    DateTime::from_timestamp(seconds.into(), 0)
}

pub(crate) fn emoji(reaction: &enums::Reaction) -> Option<&str> {
    match reaction {
        enums::Reaction::Emoji(r) => Some(&r.emoticon),
        // Paid ones, and pictures only Telegram has.
        _ => None,
    }
}

/// The people behind each reaction, as far as Telegram names them. The flag
/// says that it named everyone.
pub(crate) fn reactions(found: Option<&enums::MessageReactions>, me: i64) -> (Vec<Reaction>, bool) {
    let Some(enums::MessageReactions::Reactions(found)) = found else { return (vec![], true) };
    let recent = found.recent_reactions.as_deref().unwrap_or_default();
    let mut complete = !found.min;
    let mut out = vec![];
    for enums::ReactionCount::Count(count) in &found.results {
        let Some(key) = emoji(&count.reaction) else { continue };
        let mut users: Vec<UserId> = recent
            .iter()
            .map(|enums::MessagePeerReaction::Reaction(r)| r)
            .filter(|r| r.reaction == count.reaction)
            .map(|r| Chat::of(&r.peer_id).author())
            .collect();
        let me = Chat::User(me).author();
        if count.chosen_order.is_some() && !users.contains(&me) {
            users.push(me);
        }
        complete &= users.len() == count.count as usize;
        out.push(Reaction { key: key.to_owned(), users });
    }
    (out, complete)
}

pub(crate) fn pairs(reactions: &[Reaction]) -> Vec<(UserId, String)> {
    let pair = |r: &Reaction| r.users.iter().map(|u| (u.clone(), r.key.clone())).collect();
    reactions.iter().flat_map::<Vec<_>, _>(pair).collect()
}

/// `None` for chats this client leaves out, and for what is not a person's
/// message, such as someone joining.
pub(crate) fn message(found: &enums::Message, book: &mut Book) -> Option<Message> {
    let enums::Message::Message(found) = found else { return None };
    let chat = Chat::of(&found.peer_id);
    if book.is_shown(chat) == Some(false) || (found.post && matches!(chat, Chat::Channel(_))) {
        return None;
    }
    let me = book.me;
    let from = match &found.from_id {
        Some(peer) => Chat::of(peer),
        None if found.out => Chat::User(me),
        None => chat,
    };
    let mut out = Message::new(found.id.to_string(), chat.id());
    out.author = Some(Author::User(from.author()));
    out.author_name = book.name(from).map(ToOwned::to_owned);
    out.from_self = found.out || from == Chat::User(me);
    out.sent_at = time(found.date);
    // Telegram also counts a reaction as an edit, one it says to hide.
    out.edited_at = found.edit_date.filter(|_| !found.edit_hide).and_then(time);
    let entities = found.entities.as_deref().unwrap_or_default();
    out.body = Body::text(plain(&found.message, entities));
    out.mentions = Some(mentions(found, entities, book));
    out.reply_to = replied_to(found.reply_to.as_ref()).map(|id| id.to_string().into());
    let (reactions, _) = reactions(found.reactions.as_ref(), me);
    book.see(chat, found.id, pairs(&reactions));
    out.reactions = Some(reactions);
    if let Some(media) = &found.media {
        match file(media) {
            Some(file) => out.attachments.push(file.attachment()),
            None if out.body.text.is_empty() => out.body = Body::text(stand_in(media)),
            None => {}
        }
    }
    Some(out)
}

fn replied_to(header: Option<&enums::MessageReplyHeader>) -> Option<i32> {
    let Some(enums::MessageReplyHeader::Header(header)) = header else { return None };
    // A message in a topic points at the topic, unless it answers someone.
    let only_topic = header.forum_topic && header.reply_to_top_id.is_none();
    header.reply_to_msg_id.filter(|_| header.reply_to_peer_id.is_none() && !only_topic)
}

/// The text with the address after each link that hides one.
fn plain(text: &str, entities: &[Entity]) -> String {
    let mut links: Vec<_> = entities
        .iter()
        .filter_map(|entity| match entity {
            Entity::TextUrl(link) => Some(link),
            _ => None,
        })
        .collect();
    if links.is_empty() {
        return text.to_owned();
    }
    let mut units: Vec<u16> = text.encode_utf16().collect();
    links.sort_by_key(|link| std::cmp::Reverse(link.offset));
    for link in links {
        let Some((start, end)) = range(&units, link.offset, link.length) else { continue };
        if String::from_utf16_lossy(&units[start..end]) != link.url {
            units.splice(end..end, format!(" ({})", link.url).encode_utf16());
        }
    }
    String::from_utf16_lossy(&units)
}

fn range(units: &[u16], offset: i32, length: i32) -> Option<(usize, usize)> {
    let start = usize::try_from(offset).ok()?;
    let end = start.checked_add(usize::try_from(length).ok()?)?;
    (end <= units.len()).then_some((start, end))
}

fn mentions(found: &types::Message, entities: &[Entity], book: &Book) -> Vec<Mention> {
    let units: Vec<u16> = found.message.encode_utf16().collect();
    let label = |offset, length| {
        let (start, end) = range(&units, offset, length)?;
        let label = String::from_utf16_lossy(&units[start..end]);
        Some(label.strip_prefix('@').map(ToOwned::to_owned).unwrap_or(label))
    };
    let mut out: Vec<Mention> = vec![];
    let mut add = |user: i64, display_name: String| {
        let user = Chat::User(user).author();
        if !out.iter().any(|m| m.user == user) {
            out.push(Mention { user, display_name });
        }
    };
    for entity in entities {
        match entity {
            Entity::MentionName(e) => add(e.user_id, label(e.offset, e.length).unwrap_or_default()),
            Entity::Mention(e) => {
                let label = label(e.offset, e.length).unwrap_or_default();
                if let Some(user) = book.username(&label) {
                    add(user, label);
                }
            }
            _ => {}
        }
    }
    // Set for a mention by any name, and for a reply to one's own message.
    if found.mentioned {
        add(book.me, book.name(Chat::User(book.me)).unwrap_or_default().to_owned());
    }
    out
}

/// What a message without text or file says.
fn stand_in(media: &MessageMedia) -> String {
    match media {
        MessageMedia::Geo(_) | MessageMedia::GeoLive(_) => "📍 Location".into(),
        MessageMedia::Venue(m) => format!("📍 {}, {}", m.title, m.address),
        MessageMedia::Contact(m) => {
            let name = format!("{} {}", m.first_name, m.last_name);
            format!("👤 {} {}", name.trim(), m.phone_number)
        }
        MessageMedia::Poll(m) => {
            let enums::Poll::Poll(poll) = &m.poll;
            let enums::TextWithEntities::Entities(question) = &poll.question;
            format!("📊 {}", question.text)
        }
        MessageMedia::Dice(m) => m.emoticon.clone(),
        MessageMedia::WebPage(_) | MessageMedia::Empty => String::new(),
        _ => "[Open Telegram to see this message]".into(),
    }
}

/// A draft as text and the mentions in it.
pub(crate) fn compose(draft: &Draft, book: &Book) -> (String, Option<Vec<Entity>>) {
    let mut text = String::new();
    let mut entities = vec![];
    for span in draft.spans() {
        match span {
            Span::Text(part) => text.push_str(part),
            Span::Mention(mention) => {
                let label = format!("@{}", mention.display_name);
                let user = mention.user.as_str().parse().ok().and_then(|id| book.input_user(id));
                if let Some(user_id) = user {
                    let entity = types::InputMessageEntityMentionName {
                        offset: text.encode_utf16().count() as i32,
                        length: label.encode_utf16().count() as i32,
                        user_id,
                    };
                    entities.push(entity.into());
                }
                text.push_str(&label);
            }
        }
    }
    (text, Some(entities).filter(|e| !e.is_empty()))
}

/// A photo or document on Telegram's servers.
pub(crate) enum File<'a> {
    /// With its largest size.
    Photo(&'a types::Photo, String, i32),
    Document(&'a types::Document),
}

pub(crate) fn file(media: &MessageMedia) -> Option<File<'_>> {
    match media {
        MessageMedia::Photo(m) => {
            let Some(Photo::Photo(photo)) = &m.photo else { return None };
            let sizes = photo.sizes.iter().filter_map(|size| match size {
                PhotoSize::Size(s) => Some((&s.r#type, s.w * s.h, s.size)),
                PhotoSize::Progressive(s) => Some((&s.r#type, s.w * s.h, *s.sizes.last()?)),
                _ => None,
            });
            let (kind, _, bytes) = sizes.max_by_key(|(_, area, _)| *area)?;
            Some(File::Photo(photo, kind.clone(), bytes))
        }
        MessageMedia::Document(m) => match &m.document {
            Some(Document::Document(document)) => Some(File::Document(document)),
            _ => None,
        },
        _ => None,
    }
}

impl File<'_> {
    pub(crate) fn id(&self) -> String {
        match self {
            Self::Photo(photo, ..) => format!("p{}", photo.id),
            Self::Document(document) => format!("d{}", document.id),
        }
    }

    pub(crate) fn size(&self) -> u64 {
        match self {
            Self::Photo(_, _, bytes) => (*bytes).max(0) as u64,
            Self::Document(document) => document.size.max(0) as u64,
        }
    }

    fn attachment(&self) -> Attachment {
        let (kind, name, mime_type) = match self {
            Self::Photo(..) => (AttachmentKind::Image, None, "image/jpeg".to_owned()),
            Self::Document(document) => {
                let name = document.attributes.iter().find_map(|a| match a {
                    Attribute::Filename(name) => Some(name.file_name.clone()),
                    _ => None,
                });
                (document_kind(document), name, document.mime_type.clone())
            }
        };
        Attachment {
            id: Some(self.id()),
            kind,
            name,
            mime_type: Some(mime_type),
            size: Some(self.size()),
            link: None,
            source: None,
        }
    }
}

fn document_kind(document: &types::Document) -> AttachmentKind {
    let has = |wanted: fn(&Attribute) -> bool| document.attributes.iter().any(wanted);
    if has(|a| matches!(a, Attribute::Sticker(_))) {
        AttachmentKind::Sticker
    } else if has(|a| matches!(a, Attribute::Video(_))) {
        AttachmentKind::Video
    } else if has(|a| matches!(a, Attribute::Audio(_))) {
        AttachmentKind::Audio
    } else if document.mime_type.starts_with("image/") {
        AttachmentKind::Image
    } else {
        AttachmentKind::File
    }
}
