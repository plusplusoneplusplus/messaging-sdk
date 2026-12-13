//! The merge rules every backend applies, so stores agree on what a write
//! means. A backend reads the stored row, calls these, and writes the result.

use crate::{Position, SyncState};
use chrono::{DateTime, Utc};
use messaging_core::{Body, Conversation, Message};

/// Merge an incoming copy of a conversation into the stored one. Fields the
/// incoming copy does not know (`None`) keep their stored value.
pub fn conversation(stored: Option<&Conversation>, incoming: &Conversation) -> Conversation {
    let mut out = incoming.clone();
    out.last_message = incoming.last_message.clone().map(|m| storable(&m));
    let Some(stored) = stored else { return out };
    out.title = out.title.or_else(|| stored.title.clone());
    out.unread = out.unread.or(stored.unread);
    out.unread_count = out.unread_count.or(stored.unread_count);
    out.read_up_to = out.read_up_to.or_else(|| stored.read_up_to.clone());
    out.last_activity = match (out.last_activity, stored.last_activity) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    };
    if out.last_message.is_none() {
        out.last_message = stored.last_message.clone();
    }
    out.muted = out.muted.or(stored.muted);
    out.pinned = out.pinned.or(stored.pinned);
    out.archived = out.archived.or(stored.archived);
    out
}

/// Merge an incoming copy of a message into the stored one.
///
/// - A deleted message stays deleted (`tombstoned` covers deletions seen
///   before the message itself).
/// - An older edit never replaces a newer one: an incoming copy loses when
///   the stored copy was edited later, or was edited and the incoming copy
///   was not.
/// - Fields the incoming copy does not know (`mentions`, `reactions`,
///   `author_name`, `reply_to`) keep their stored value.
pub fn message(stored: Option<&Message>, tombstoned: bool, incoming: &Message) -> Message {
    let incoming = storable(incoming);
    if tombstoned || stored.is_some_and(|s| s.deleted) || incoming.deleted {
        let base = stored.cloned().unwrap_or(incoming);
        return deleted(&base);
    }
    let Some(stored) = stored else { return incoming };
    let older = match (stored.edited_at, incoming.edited_at) {
        (Some(s), Some(i)) => i < s,
        (Some(_), None) => true,
        _ => false,
    };
    let mut out = if older { stored.clone() } else { incoming.clone() };
    out.mentions = out.mentions.or_else(|| stored.mentions.clone());
    out.author_name = out.author_name.or_else(|| stored.author_name.clone());
    out.reply_to = out.reply_to.or_else(|| stored.reply_to.clone());
    // Reactions change without an edit: the newest report wins either way.
    out.reactions = incoming.reactions.clone().or_else(|| stored.reactions.clone());
    out.sent_at = stored.sent_at.or(incoming.sent_at);
    out
}

/// The tombstone of a message: same identity and position, no content.
pub fn deleted(message: &Message) -> Message {
    let mut out = storable(message);
    out.deleted = true;
    out.body = Body::default();
    out.mentions = None;
    out.attachments.clear();
    out.reactions = None;
    out
}

/// What a store keeps of a message: everything but download handles.
pub fn storable(message: &Message) -> Message {
    let mut out = message.clone();
    for attachment in &mut out.attachments {
        attachment.source = None;
    }
    out
}

/// After a prune: drop ranges wholly before the cutoff, start a range that
/// crosses it at the oldest message kept, and mark history incomplete.
pub fn trim_ranges(state: &mut SyncState, oldest_kept: Option<&Position>, before: DateTime<Utc>) {
    state.history_complete = false;
    state.ranges.retain(|r| r.newest.at >= before);
    if let (Some(first), Some(oldest)) = (state.ranges.first_mut(), oldest_kept) {
        if first.oldest.at < before {
            first.oldest = oldest.clone();
        }
    }
}
