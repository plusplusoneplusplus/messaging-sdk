//! Matrix events as shared messages and back.

use crate::wire::{kind, relation, Content, Event, FileInfo, Mentions};
use chrono::DateTime;
use messaging_core::{
    Attachment, AttachmentKind, Author, Body, Draft, Mention, Message, MessageId, Reaction, Span,
};
use std::collections::HashMap;

/// Shown for messages only the sender's and readers' own devices can read.
const ENCRYPTED: &str = "🔒 Encrypted message";
/// People expect a bounded cache in a long-running app.
const MAX_REMEMBERED: usize = 10_000;

pub(crate) fn content(event: &Event) -> Option<Content> {
    serde_json::from_value(event.content.clone()).ok()
}

/// The message an event edits.
pub(crate) fn edits(content: &Content) -> Option<&str> {
    let relates = content.relates_to.as_ref()?;
    (relates.rel_type.as_deref() == Some(relation::EDIT) && content.new_content.is_some())
        .then_some(relates.event_id.as_deref()?)
}

/// The message an event reacts to, and with what.
pub(crate) fn reacts(event: &Event) -> Option<(String, String)> {
    let relates = content(event)?.relates_to?;
    (event.kind == kind::REACTION && relates.rel_type.as_deref() == Some(relation::REACTION))
        .then_some((relates.event_id?, relates.key?))
}

/// What the client learnt from events that later ones refer to.
#[derive(Default)]
pub(crate) struct Memory {
    /// User id to display name.
    names: HashMap<String, String>,
    /// Reaction event id to message, emoji and user: taking a reaction back
    /// names only the event.
    reactions: HashMap<String, (String, String, String)>,
}

impl Memory {
    pub fn learn(&mut self, event: &Event) {
        if event.kind == kind::MEMBER {
            let name = event.content["displayname"].as_str().filter(|name| !name.is_empty());
            if let (Some(user), Some(name)) = (&event.state_key, name) {
                self.name(user, name);
            }
        } else if let Some((message, key)) = reacts(event) {
            if self.reactions.len() >= MAX_REMEMBERED {
                self.reactions.clear();
            }
            self.reactions.insert(event.event_id.clone(), (message, key, event.sender.clone()));
        }
    }

    pub fn name(&mut self, user: &str, name: &str) {
        if self.names.len() < MAX_REMEMBERED || self.names.contains_key(user) {
            self.names.insert(user.into(), name.into());
        }
    }

    pub fn named(&self, user: &str) -> Option<&String> {
        self.names.get(user)
    }

    pub fn forget_reaction(&mut self, event: &str) -> Option<(String, String, String)> {
        self.reactions.remove(event)
    }
}

/// An event as a message, with its newest edit. `None` if it is not one, or
/// was deleted.
pub(crate) fn message(
    room: &str,
    event: &Event,
    edit: Option<&Event>,
    me: &str,
    memory: &Memory,
) -> Option<Message> {
    let mut out = Message::new(event.event_id.as_str(), room);
    out.from_self = event.sender == me;
    out.author = Some(Author::User(event.sender.as_str().into()));
    out.author_name = memory.named(&event.sender).cloned();
    out.sent_at = DateTime::from_timestamp_millis(event.origin_server_ts);
    let original = match event.kind.as_str() {
        kind::MESSAGE => content(event)?,
        kind::ENCRYPTED if event.content.get("ciphertext").is_some() => {
            out.body = Body::text(ENCRYPTED);
            return Some(out);
        }
        _ => return None,
    };
    if edits(&original).is_some() {
        return None;
    }
    let relates = original.relates_to.clone();
    let reply = relates.filter(|r| !r.is_falling_back).and_then(|r| r.in_reply_to);
    let shown = match edit.filter(|edit| edit.sender == event.sender) {
        Some(edit) => {
            out.edited_at = DateTime::from_timestamp_millis(edit.origin_server_ts);
            *content(edit)?.new_content?
        }
        None => original,
    };
    let body = shown.body.unwrap_or_default();
    let kind = match shown.msgtype.as_deref()? {
        "m.image" => Some(AttachmentKind::Image),
        "m.video" => Some(AttachmentKind::Video),
        "m.audio" => Some(AttachmentKind::Audio),
        "m.file" => Some(AttachmentKind::File),
        _ => None,
    };
    if let (Some(kind), Some(url)) = (kind, shown.url) {
        let FileInfo { mimetype, size, .. } = shown.info.unwrap_or_default();
        // Without a separate name, the body is the name and not a caption.
        let name = shown.filename.unwrap_or_else(|| body.clone());
        out.body = Body::text(if name == body { String::new() } else { body });
        out.attachments = vec![Attachment {
            kind,
            id: Some(url),
            name: Some(name),
            mime_type: mimetype,
            size,
            link: None,
            source: None,
        }];
    } else {
        out.body = Body::text(match &reply {
            Some(_) => without_quote(&body).to_owned(),
            None => body,
        });
    }
    out.reply_to = reply.map(|parent| MessageId::new(parent.event_id));
    out.mentions = shown.mentions.map(|mentions| {
        let mention = |user: String| Mention {
            display_name: memory.named(&user).cloned().unwrap_or_default(),
            user: user.into(),
        };
        mentions.user_ids.into_iter().map(mention).collect()
    });
    Some(out)
}

/// Older clients put the message they answer in front, as `> <@user> text`.
fn without_quote(body: &str) -> &str {
    if !(body.starts_with("> <@") || body.starts_with("> * <@")) {
        return body;
    }
    let mut rest = body;
    while rest.starts_with("> ") {
        rest = rest.split_once('\n').map_or("", |(_, after)| after);
    }
    rest.strip_prefix('\n').unwrap_or(rest)
}

pub(crate) fn add_reaction(list: &mut Vec<Reaction>, key: String, user: String) {
    match list.iter_mut().find(|r| r.key == key) {
        Some(reaction) => reaction.users.push(user.into()),
        None => list.push(Reaction { key, users: vec![user.into()] }),
    }
}

/// Plain text for a new message. The text is literal: formatting is added only
/// to link the people it names.
pub(crate) fn compose(draft: &Draft) -> Content {
    let mut out = Content {
        msgtype: Some("m.text".into()),
        // Present even when empty, so that nobody is notified by name.
        mentions: Some(Mentions::default()),
        ..Content::default()
    };
    let (mut body, mut html, mut users) = (String::new(), String::new(), vec![]);
    for span in draft.spans() {
        match span {
            Span::Text(text) => {
                body.push_str(text);
                html.push_str(&escape(text));
            }
            Span::Mention(mention) => {
                let (user, name) = (mention.user.as_str(), &mention.display_name);
                body.push_str(&format!("@{name}"));
                let link = messaging_http::segment(user);
                let name = escape(name);
                html.push_str(&format!("<a href=\"https://matrix.to/#/{link}\">@{name}</a>"));
                if !users.contains(&mention.user.as_str().to_owned()) {
                    users.push(user.to_owned());
                }
            }
        }
    }
    if !users.is_empty() {
        out.format = Some("org.matrix.custom.html".into());
        out.formatted_body = Some(html);
        out.mentions = Some(Mentions { user_ids: users, room: false });
    }
    out.body = Some(body);
    out
}

fn escape(text: &str) -> String {
    let text = text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    text.replace('"', "&quot;").replace('\n', "<br>")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn event(content: serde_json::Value) -> Event {
        Event {
            kind: kind::MESSAGE.into(),
            event_id: "$1".into(),
            sender: "@sam:x".into(),
            content,
            ..Event::default()
        }
    }
    fn text(content: serde_json::Value) -> String {
        message("!r", &event(content), None, "@me:x", &Memory::default()).unwrap().body.text
    }

    #[test]
    fn quoted_fallbacks_are_removed_only_from_replies() {
        let body = "> <@ada:x> one\n> two\n\nanswer\n> mine";
        let reply = json!({ "m.in_reply_to": { "event_id": "$0" } });
        let sent = json!({ "msgtype": "m.text", "body": body, "m.relates_to": reply });
        assert_eq!(text(sent), "answer\n> mine");
        assert_eq!(text(json!({ "msgtype": "m.text", "body": body })), body);
        let own = json!({ "msgtype": "m.text", "body": "> quote\nme", "m.relates_to": reply });
        assert_eq!(text(own), "> quote\nme");
    }

    #[test]
    fn someone_elses_edit_changes_nothing() {
        let original = event(json!({ "msgtype": "m.text", "body": "mine" }));
        let mut edit = event(json!({
            "msgtype": "m.text", "body": "* yours",
            "m.new_content": { "msgtype": "m.text", "body": "yours" },
            "m.relates_to": { "rel_type": "m.replace", "event_id": "$1" },
        }));
        edit.sender = "@eve:x".into();
        let shown = message("!r", &original, Some(&edit), "@me:x", &Memory::default()).unwrap();
        assert_eq!(shown.body.text, "mine");
        assert!(shown.edited_at.is_none());
    }

    #[test]
    fn mentions_are_links_and_the_rest_is_escaped() {
        let mention = Mention { user: "@sam:x".into(), display_name: "Sam <3".into() };
        let draft = Draft { mentions: vec![mention], ..Draft::text("a&b @Sam <3\n!") };
        let content = compose(&draft);
        assert_eq!(content.body.unwrap(), "a&b @Sam <3\n!");
        assert_eq!(
            content.formatted_body.unwrap(),
            "a&amp;b <a href=\"https://matrix.to/#/%40sam%3Ax\">@Sam &lt;3</a><br>!"
        );
        assert!(compose(&Draft::text("<b>")).formatted_body.is_none());
    }
}
