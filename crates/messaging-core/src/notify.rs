//! New-message notifications: one policy for every network.
//!
//! A [`Notifier`] reads the [`Event`]s a client already emits and decides
//! which new messages deserve a notification, keeping an unread count per
//! conversation for a badge. It does no I/O: the app turns [`Output`] into OS
//! notifications (replacing any earlier one with the same conversation, so a
//! burst in one chat shows as one notification with a count).

use crate::{
    AttachmentKind, Conversation, ConversationId, ConversationKind, Event, Message, MessageId,
    UserId,
};
use chrono::{DateTime, Utc};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;

/// Longest preview, in characters, before it is cut with an ellipsis.
pub const PREVIEW_CHARS: usize = 140;

/// Which messages outside direct chats notify. Direct messages always do.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GroupAlerts {
    /// Every message.
    All,
    /// Only messages that mention me or reply to one of my messages.
    #[default]
    MentionsAndReplies,
    /// None, not even mentions.
    Off,
}

#[derive(Clone, Debug)]
pub struct NotifyPolicy {
    /// Group and meeting chats.
    pub groups: GroupAlerts,
    /// Channels and their threads.
    pub channels: GroupAlerts,
    /// Keep counting unread messages but show nothing.
    pub do_not_disturb: bool,
    /// How many message ids to remember for de-duplication and replies.
    pub memory: usize,
}

impl Default for NotifyPolicy {
    fn default() -> Self {
        Self {
            groups: GroupAlerts::default(),
            channels: GroupAlerts::default(),
            do_not_disturb: false,
            memory: 4096,
        }
    }
}

/// Why a message notified.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    /// A direct (one-to-one) message, or a conversation of unknown kind.
    Direct,
    Mention,
    /// A reply to one of my messages.
    Reply,
    /// A group message, with [`GroupAlerts::All`].
    Group,
}

/// One notification to show. Holds a message preview: no `Debug` of content.
#[derive(Clone)]
pub struct Notification {
    pub conversation: ConversationId,
    pub message: MessageId,
    /// The conversation's title when known (chat topic, group name).
    pub title: Option<String>,
    pub sender: Option<String>,
    /// Plain text, one line, at most [`PREVIEW_CHARS`] characters.
    pub preview: String,
    pub reason: Reason,
    /// Unread messages in this conversation, this one included.
    pub unread: u32,
    pub at: Option<DateTime<Utc>>,
}

impl fmt::Debug for Notification {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Notification")
            .field("conversation", &self.conversation)
            .field("message", &self.message)
            .field("reason", &self.reason)
            .field("unread", &self.unread)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug)]
pub enum Output {
    /// Show, replacing any notification for the same conversation.
    Show(Notification),
    /// The message was deleted: remove its notification.
    Retract { conversation: ConversationId, message: MessageId },
    /// The conversation was read here or elsewhere: clear its notifications.
    Clear { conversation: ConversationId },
}

#[derive(Clone, Default)]
struct Info {
    kind: Option<ConversationKind>,
    title: Option<String>,
    muted: bool,
}

/// A bounded set that forgets its oldest entries.
struct Recent<T: std::hash::Hash + Eq + Clone> {
    order: VecDeque<T>,
    set: HashSet<T>,
    cap: usize,
}

impl<T: std::hash::Hash + Eq + Clone> Recent<T> {
    fn new(cap: usize) -> Self {
        Self { order: VecDeque::new(), set: HashSet::new(), cap: cap.max(1) }
    }
    /// False when already present.
    fn insert(&mut self, value: T) -> bool {
        if !self.set.insert(value.clone()) {
            return false;
        }
        self.order.push_back(value);
        if self.order.len() > self.cap {
            if let Some(old) = self.order.pop_front() {
                self.set.remove(&old);
            }
        }
        true
    }
    fn contains(&self, value: &T) -> bool {
        self.set.contains(value)
    }
    fn remove(&mut self, value: &T) -> bool {
        if self.set.remove(value) {
            self.order.retain(|v| v != value);
            true
        } else {
            false
        }
    }
}

type Key = (ConversationId, MessageId);

/// Turns client events into notifications. One per signed-in account.
pub struct Notifier {
    me: UserId,
    policy: NotifyPolicy,
    started: DateTime<Utc>,
    conversations: HashMap<ConversationId, Info>,
    unread: HashMap<ConversationId, u32>,
    seen: Recent<Key>,
    mine: Recent<Key>,
    shown: Recent<Key>,
}

impl Notifier {
    /// Messages sent before now never notify (no flood after a reconnect).
    pub fn new(me: UserId, policy: NotifyPolicy) -> Self {
        Self::starting_at(me, policy, Utc::now())
    }

    pub fn starting_at(me: UserId, policy: NotifyPolicy, started: DateTime<Utc>) -> Self {
        let cap = policy.memory;
        Self {
            me,
            policy,
            started,
            conversations: HashMap::new(),
            unread: HashMap::new(),
            seen: Recent::new(cap),
            mine: Recent::new(cap),
            shown: Recent::new(cap),
        }
    }

    pub fn policy(&self) -> &NotifyPolicy {
        &self.policy
    }

    pub fn set_policy(&mut self, policy: NotifyPolicy) {
        self.policy = policy;
    }

    /// Learn kinds, titles and mute state from a conversation list.
    pub fn update_conversations(&mut self, conversations: &[Conversation]) {
        for conversation in conversations {
            self.learn(conversation);
        }
    }

    /// Mute or unmute one conversation in the app.
    pub fn set_muted(&mut self, conversation: &ConversationId, muted: bool) {
        self.conversations.entry(conversation.clone()).or_default().muted = muted;
    }

    /// The user opened or read a conversation in this app.
    pub fn mark_read(&mut self, conversation: &ConversationId) -> Option<Output> {
        self.clear(conversation)
    }

    pub fn unread(&self, conversation: &ConversationId) -> u32 {
        self.unread.get(conversation).copied().unwrap_or(0)
    }

    /// For an app badge.
    pub fn total_unread(&self) -> u32 {
        self.unread.values().fold(0u32, |sum, n| sum.saturating_add(*n))
    }

    pub fn handle(&mut self, event: &Event) -> Vec<Output> {
        match event {
            Event::MessageAdded(message) => self.added(message).into_iter().collect(),
            Event::MessageDeleted { conversation, message } => {
                let key = (conversation.clone(), message.clone());
                if self.shown.remove(&key) {
                    if let Some(n) = self.unread.get_mut(conversation) {
                        *n = n.saturating_sub(1);
                    }
                    vec![Output::Retract {
                        conversation: conversation.clone(),
                        message: message.clone(),
                    }]
                } else {
                    vec![]
                }
            }
            Event::Read { conversation, user, .. } if *user == self.me => {
                self.clear(conversation).into_iter().collect()
            }
            Event::ConversationUpdated(conversation) => {
                self.learn(conversation);
                vec![]
            }
            _ => vec![],
        }
    }

    fn learn(&mut self, conversation: &Conversation) {
        let info = self.conversations.entry(conversation.id.clone()).or_default();
        info.kind = Some(conversation.kind);
        if conversation.title.is_some() {
            info.title = conversation.title.clone();
        }
        if let Some(muted) = conversation.muted {
            info.muted = muted;
        }
    }

    fn clear(&mut self, conversation: &ConversationId) -> Option<Output> {
        match self.unread.remove(conversation) {
            Some(n) if n > 0 => Some(Output::Clear { conversation: conversation.clone() }),
            _ => None,
        }
    }

    /// Networks give send times in whole milliseconds, some in whole seconds,
    /// so compare those: a message sent in the one this started in is new.
    fn is_old(&self, sent_at: DateTime<Utc>) -> bool {
        match sent_at.timestamp_subsec_millis() {
            0 => sent_at.timestamp() < self.started.timestamp(),
            _ => sent_at.timestamp_millis() < self.started.timestamp_millis(),
        }
    }

    fn added(&mut self, message: &Message) -> Option<Output> {
        let key = (message.conversation.clone(), message.id.clone());
        if !self.seen.insert(key.clone()) {
            return None;
        }
        if message.from_self {
            self.mine.insert(key);
            // Writing in a conversation means it was read.
            return self.clear(&message.conversation);
        }
        if message.deleted || message.sent_at.is_some_and(|at| self.is_old(at)) {
            return None;
        }
        let info = self.conversations.get(&message.conversation).cloned().unwrap_or_default();
        if info.muted {
            return None;
        }
        let mentioned = message
            .mentions
            .as_ref()
            .is_some_and(|mentions| mentions.iter().any(|m| m.user == self.me));
        let replied = message.reply_to_author.as_ref() == Some(&self.me)
            || message
                .reply_to
                .as_ref()
                .is_some_and(|id| self.mine.contains(&(message.conversation.clone(), id.clone())));
        let channel =
            matches!(info.kind, Some(ConversationKind::Channel | ConversationKind::Thread));
        let alerts = if channel { self.policy.channels } else { self.policy.groups };
        let direct = matches!(
            info.kind,
            None | Some(ConversationKind::Direct) | Some(ConversationKind::SelfNotes)
        );
        let reason = if direct {
            Some(Reason::Direct)
        } else if alerts == GroupAlerts::Off {
            None
        } else if mentioned {
            Some(Reason::Mention)
        } else if replied {
            Some(Reason::Reply)
        } else {
            (alerts == GroupAlerts::All).then_some(Reason::Group)
        };
        if channel && reason.is_none() {
            // Channels are busy: only what is meant for me counts as unread.
            return None;
        }
        let unread = self.unread.entry(message.conversation.clone()).or_insert(0);
        *unread = unread.saturating_add(1);
        let unread = *unread;
        let reason = reason?;
        if self.policy.do_not_disturb {
            return None;
        }
        self.shown.insert(key);
        Some(Output::Show(Notification {
            conversation: message.conversation.clone(),
            message: message.id.clone(),
            title: info.title,
            sender: message.author_name.clone(),
            preview: preview(message),
            reason,
            unread,
            at: message.sent_at,
        }))
    }
}

/// One plain line: whitespace collapsed, control characters dropped, cut at
/// [`PREVIEW_CHARS`]. Attachments without text name their kind.
pub fn preview(message: &Message) -> String {
    let text: String = message
        .body
        .text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    let text = if text.is_empty() {
        match message.attachments.first().map(|a| a.kind) {
            Some(AttachmentKind::Image) => "[Image]".to_owned(),
            Some(AttachmentKind::Video) => "[Video]".to_owned(),
            Some(AttachmentKind::Audio) => "[Audio]".to_owned(),
            Some(AttachmentKind::Sticker) => "[Sticker]".to_owned(),
            Some(AttachmentKind::File) => "[File]".to_owned(),
            Some(AttachmentKind::Link) => "[Link]".to_owned(),
            None => String::new(),
        }
    } else {
        text
    };
    if text.chars().count() <= PREVIEW_CHARS {
        return text;
    }
    let mut cut: String = text.chars().take(PREVIEW_CHARS - 1).collect();
    cut.push('…');
    cut
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Attachment, Body, Mention};
    use chrono::Duration;

    const ME: &str = "me";

    fn notifier(policy: NotifyPolicy) -> Notifier {
        let mut n = Notifier::starting_at(ME.into(), policy, Utc::now() - Duration::minutes(1));
        n.update_conversations(&[
            Conversation::new("dm", ConversationKind::Direct),
            {
                let mut g = Conversation::new("group", ConversationKind::Group);
                g.title = Some("Launch".into());
                g
            },
            {
                let mut m = Conversation::new("muted", ConversationKind::Direct);
                m.muted = Some(true);
                m
            },
        ]);
        n
    }

    fn message(conversation: &str, id: &str, text: &str) -> Message {
        let mut m = Message::new(id, conversation);
        m.author = Some(crate::Author::User("other".into()));
        m.author_name = Some("Ana".into());
        m.body = Body::text(text);
        m.sent_at = Some(Utc::now());
        m
    }

    fn added(m: Message) -> Event {
        Event::MessageAdded(Box::new(m))
    }

    fn shown(outputs: &[Output]) -> Option<&Notification> {
        outputs.iter().find_map(|o| match o {
            Output::Show(n) => Some(n),
            _ => None,
        })
    }

    #[test]
    fn a_message_sent_in_the_millisecond_the_watch_starts_is_new() {
        let sent = DateTime::from_timestamp_millis(1_700_000_000_123).unwrap();
        let started = sent + Duration::microseconds(400);
        let mut n = Notifier::starting_at(ME.into(), NotifyPolicy::default(), started);
        let mut at = |id: &str, sent_at| {
            let mut m = message("dm", id, "hi");
            m.sent_at = Some(sent_at);
            shown(&n.handle(&added(m))).is_some()
        };
        assert!(at("same", sent));
        assert!(!at("before", sent - Duration::milliseconds(1)));
        // Some networks only give whole seconds.
        let second = |at: DateTime<Utc>| DateTime::from_timestamp(at.timestamp(), 0).unwrap();
        assert!(at("second", second(started)));
        assert!(!at("second before", second(started) - Duration::seconds(1)));
    }

    #[test]
    fn direct_messages_notify_once_and_count_unread() {
        let mut n = notifier(NotifyPolicy::default());
        let out = n.handle(&added(message("dm", "1", "hi\n  there")));
        let note = shown(&out).expect("direct message notifies");
        assert_eq!(note.reason, Reason::Direct);
        assert_eq!(note.preview, "hi there");
        assert_eq!(note.sender.as_deref(), Some("Ana"));
        assert_eq!(note.unread, 1);
        assert!(!format!("{note:?}").contains("hi there"));
        // The same message again (reconnect, two streams) is ignored.
        assert!(n.handle(&added(message("dm", "1", "hi"))).is_empty());
        let out = n.handle(&added(message("dm", "2", "again")));
        assert_eq!(shown(&out).unwrap().unread, 2);
        assert_eq!(n.total_unread(), 2);
    }

    #[test]
    fn groups_notify_on_mentions_and_replies_by_default() {
        let mut n = notifier(NotifyPolicy::default());
        assert!(n.handle(&added(message("group", "1", "chatter"))).is_empty());
        // Still counted as unread.
        assert_eq!(n.unread(&"group".into()), 1);

        let mut mention = message("group", "2", "@me look");
        mention.mentions = Some(vec![Mention { user: ME.into(), display_name: "Me".into() }]);
        let out = n.handle(&added(mention));
        let note = shown(&out).unwrap();
        assert_eq!(note.reason, Reason::Mention);
        assert_eq!(note.title.as_deref(), Some("Launch"));

        let mut mine = message("group", "3", "my post");
        mine.from_self = true;
        n.handle(&added(mine));
        let mut reply = message("group", "4", "answer");
        reply.reply_to = Some("3".into());
        assert_eq!(shown(&n.handle(&added(reply))).unwrap().reason, Reason::Reply);

        let mut all = notifier(NotifyPolicy { groups: GroupAlerts::All, ..Default::default() });
        assert_eq!(
            shown(&all.handle(&added(message("group", "1", "x")))).unwrap().reason,
            Reason::Group
        );
        let mut off = notifier(NotifyPolicy { groups: GroupAlerts::Off, ..Default::default() });
        let mut mention = message("group", "1", "x");
        mention.mentions = Some(vec![Mention { user: ME.into(), display_name: String::new() }]);
        assert!(off.handle(&added(mention)).is_empty());
    }

    #[test]
    fn own_old_muted_and_unknown_conversations() {
        let mut n = notifier(NotifyPolicy::default());
        let mut old = message("dm", "1", "before start");
        old.sent_at = Some(Utc::now() - Duration::hours(1));
        assert!(n.handle(&added(old)).is_empty());
        assert!(n.handle(&added(message("muted", "1", "x"))).is_empty());
        assert_eq!(n.unread(&"muted".into()), 0);
        // A conversation the list never showed counts as direct.
        assert_eq!(
            shown(&n.handle(&added(message("new-chat", "1", "x")))).unwrap().reason,
            Reason::Direct
        );
        n.set_muted(&"dm".into(), true);
        assert!(n.handle(&added(message("dm", "9", "x"))).is_empty());
    }

    #[test]
    fn reading_writing_and_deleting_clear_or_retract() {
        let mut n = notifier(NotifyPolicy::default());
        n.handle(&added(message("dm", "1", "x")));
        n.handle(&added(message("dm", "2", "y")));
        let out =
            n.handle(&Event::MessageDeleted { conversation: "dm".into(), message: "2".into() });
        assert!(matches!(&out[..], [Output::Retract { message, .. }] if message.as_str() == "2"));
        assert_eq!(n.unread(&"dm".into()), 1);
        // Deleting a message that never notified does nothing.
        assert!(n
            .handle(&Event::MessageDeleted { conversation: "dm".into(), message: "x".into() })
            .is_empty());

        // Someone else reading changes nothing; me reading elsewhere clears.
        let read = |user: &str| Event::Read {
            conversation: "dm".into(),
            user: user.into(),
            up_to: "1".into(),
        };
        assert!(n.handle(&read("other")).is_empty());
        assert!(matches!(&n.handle(&read(ME))[..], [Output::Clear { .. }]));
        assert_eq!(n.total_unread(), 0);
        assert!(n.handle(&read(ME)).is_empty(), "nothing left to clear");

        // Replying from this or another device clears too.
        n.handle(&added(message("dm", "3", "z")));
        let mut mine = message("dm", "4", "ok");
        mine.from_self = true;
        assert!(matches!(&n.handle(&added(mine))[..], [Output::Clear { .. }]));
        n.handle(&added(message("dm", "5", "z")));
        assert!(matches!(n.mark_read(&"dm".into()), Some(Output::Clear { .. })));
    }

    #[test]
    fn channels_only_count_what_is_for_me() {
        let mut n = notifier(NotifyPolicy { groups: GroupAlerts::All, ..Default::default() });
        n.update_conversations(&[Conversation::new("channel", ConversationKind::Channel)]);
        assert!(n.handle(&added(message("channel", "1", "chatter"))).is_empty());
        assert_eq!(n.total_unread(), 0);
        let mut mention = message("channel", "2", "hi");
        mention.mentions = Some(vec![Mention { user: ME.into(), display_name: "Me".into() }]);
        let out = n.handle(&added(mention));
        assert_eq!(shown(&out).unwrap().reason, Reason::Mention);
        // A reply to a message sent before this client started.
        let mut reply = message("channel", "3", "yes");
        reply.reply_to = Some("old".into());
        reply.reply_to_author = Some(ME.into());
        assert_eq!(shown(&n.handle(&added(reply))).unwrap().reason, Reason::Reply);
        assert_eq!(n.total_unread(), 2);
    }

    #[test]
    fn do_not_disturb_counts_without_showing() {
        let mut n = notifier(NotifyPolicy { do_not_disturb: true, ..Default::default() });
        assert!(n.handle(&added(message("dm", "1", "x"))).is_empty());
        assert_eq!(n.total_unread(), 1);
    }

    #[test]
    fn previews_are_one_bounded_line_or_name_the_attachment() {
        let long = "word ".repeat(100);
        let p = preview(&message("dm", "1", &long));
        assert_eq!(p.chars().count(), PREVIEW_CHARS);
        assert!(p.ends_with('…'));
        assert_eq!(preview(&message("dm", "1", "a\u{7}b\tc")), "ab c");
        let mut image = message("dm", "1", "");
        image.attachments.push(Attachment {
            id: None,
            kind: AttachmentKind::Image,
            name: None,
            mime_type: None,
            size: None,
            link: None,
            source: None,
        });
        assert_eq!(preview(&image), "[Image]");
    }

    #[test]
    fn memory_is_bounded() {
        let mut n = notifier(NotifyPolicy { memory: 2, ..Default::default() });
        for id in ["1", "2", "3"] {
            n.handle(&added(message("dm", id, "x")));
        }
        // "1" was forgotten, so it would notify again; the bound holds.
        assert!(shown(&n.handle(&added(message("dm", "1", "x")))).is_some());
        assert!(n.handle(&added(message("dm", "3", "x"))).is_empty());
    }
}
