//! `teams::live` for JavaScript. One watch per session; it asks for credentials as
//! request id [`WATCH_REQUEST_ID`](super::credentials::WATCH_REQUEST_ID).

use super::{
    error,
    reads::{publish_message, TeamsIc3Message},
    Lifetime,
};
use messaging_core::notify::{GroupAlerts, NotifyPolicy, Reason};
use napi::{
    bindgen_prelude::Function,
    threadsafe_function::{ThreadsafeFunction, ThreadsafeFunctionCallMode},
    Result,
};
use napi_derive::napi;
use std::sync::Arc;
use teams::{
    live::{LiveEvent, LiveWatch},
    ErrorCode, Session,
};

#[napi(object)]
pub struct TeamsIc3NotifyPolicy {
    /// `all`, `mentionsAndReplies` (default) or `off`. Direct messages always notify.
    pub groups: Option<String>,
    /// Keep counting unread messages but notify nothing.
    pub do_not_disturb: Option<bool>,
}

impl TeamsIc3NotifyPolicy {
    pub(super) fn policy(&self) -> teams::Result<NotifyPolicy> {
        Ok(NotifyPolicy {
            groups: match self.groups.as_deref() {
                None | Some("mentionsAndReplies") => GroupAlerts::MentionsAndReplies,
                Some("all") => GroupAlerts::All,
                Some("off") => GroupAlerts::Off,
                Some(_) => return Err(teams::Error::new(ErrorCode::Configuration)),
            },
            do_not_disturb: self.do_not_disturb.unwrap_or(false),
            ..NotifyPolicy::default()
        })
    }
}

#[napi(object)]
pub struct TeamsIc3WatchOptions {
    /// Turns on notifications. Without it the watch only streams live events.
    pub notify: Option<TeamsIc3NotifyPolicy>,
}

/// One notification to show, replacing any earlier one for the same chat.
#[napi(object, object_from_js = false)]
pub struct TeamsIc3Notification {
    pub chat_id: String,
    pub message_id: String,
    /// Chat topic when known. Untrusted provider text.
    pub title: Option<String>,
    pub sender: Option<String>,
    /// One plain line, at most 140 characters. Untrusted provider text.
    pub preview: String,
    /// `direct`, `mention`, `reply` or `group`.
    pub reason: String,
    /// Unread messages in this chat, this one included.
    pub unread: u32,
    pub at: Option<String>,
}

#[napi(discriminant = "kind", discriminant_case = "camelCase", object_from_js = false)]
pub enum TeamsIc3LiveEvent {
    MessageAdded {
        message: TeamsIc3Message,
    },
    MessageEdited {
        message: TeamsIc3Message,
    },
    MessageDeleted {
        chat_id: String,
        message_id: String,
    },
    Typing {
        chat_id: String,
        user_id: String,
    },
    /// The account read the chat up to `messageId`, here or on another device.
    Read {
        chat_id: String,
        message_id: String,
    },
    /// Something changed that the stream did not carry: re-read the chat.
    Changed {
        chat_id: String,
        root_message_id: Option<String>,
    },
    /// Events may have been missed (`startup`, `reconnected`, `gap`,
    /// `overflow`, `disconnected`): re-read what is on screen.
    Reconcile {
        reason: String,
    },
    Notify {
        notification: TeamsIc3Notification,
        total_unread: u32,
    },
    /// A notified message was deleted: remove its notification.
    Retract {
        chat_id: String,
        message_id: String,
        total_unread: u32,
    },
    /// The chat was read: clear its notifications.
    Clear {
        chat_id: String,
        total_unread: u32,
    },
    /// The watch ended (`closed`, `unwatched` or an error code); no events follow.
    Stopped {
        reason: String,
    },
}

type Callback =
    ThreadsafeFunction<TeamsIc3LiveEvent, (), TeamsIc3LiveEvent, napi::Status, false, true>;

impl From<LiveEvent> for TeamsIc3LiveEvent {
    fn from(event: LiveEvent) -> Self {
        let text = |id: &str| id.to_owned();
        match event {
            LiveEvent::MessageAdded { chat, message } => {
                Self::MessageAdded { message: publish_message(&chat, *message) }
            }
            LiveEvent::MessageEdited { chat, message } => {
                Self::MessageEdited { message: publish_message(&chat, *message) }
            }
            LiveEvent::MessageDeleted { chat, message } => Self::MessageDeleted {
                chat_id: text(chat.as_str()),
                message_id: text(message.as_str()),
            },
            LiveEvent::Typing { chat, user } => {
                Self::Typing { chat_id: text(chat.as_str()), user_id: text(user.as_str()) }
            }
            LiveEvent::Read { chat, up_to } => {
                Self::Read { chat_id: text(chat.as_str()), message_id: text(up_to.as_str()) }
            }
            LiveEvent::Changed { chat, root } => Self::Changed {
                chat_id: text(chat.as_str()),
                root_message_id: root.map(|r| text(r.as_str())),
            },
            LiveEvent::Reconcile(reason) => Self::Reconcile { reason: reason.name().into() },
            LiveEvent::Notify { chat, notification: n, total_unread } => Self::Notify {
                notification: TeamsIc3Notification {
                    chat_id: chat,
                    message_id: text(n.message.as_str()),
                    title: n.title,
                    sender: n.sender,
                    preview: n.preview,
                    reason: match n.reason {
                        Reason::Direct => "direct",
                        Reason::Mention => "mention",
                        Reason::Reply => "reply",
                        Reason::Group => "group",
                    }
                    .into(),
                    unread: n.unread,
                    at: n.at.map(|at| at.to_rfc3339()),
                },
                total_unread,
            },
            LiveEvent::Retract { chat, message, total_unread } => {
                Self::Retract { chat_id: chat, message_id: message, total_unread }
            }
            LiveEvent::Clear { chat, total_unread } => Self::Clear { chat_id: chat, total_unread },
            LiveEvent::Stopped { reason } => Self::Stopped { reason },
        }
    }
}

pub(super) fn start(
    lifetime: &Arc<Lifetime>,
    options: TeamsIc3WatchOptions,
    callback: Function<'_, TeamsIc3LiveEvent, ()>,
) -> Result<()> {
    let session: Session = lifetime
        .session
        .lock()
        .map_err(|_| error(teams::Error::new(ErrorCode::Closed)))?
        .clone()
        .ok_or_else(|| error(teams::Error::new(ErrorCode::InvalidTarget)))?;
    if lifetime.cancellation.is_cancelled() {
        return Err(error(teams::Error::new(ErrorCode::Closed)));
    }
    let policy = options.notify.map(|policy| policy.policy()).transpose().map_err(error)?;
    let callback: Callback =
        callback.build_threadsafe_function().callee_handled::<false>().weak::<true>().build()?;
    let watch = Arc::new(LiveWatch::new(
        &session.account().user,
        policy,
        lifetime.cancellation.child_token(),
        move |event| {
            callback.call(event.into(), ThreadsafeFunctionCallMode::NonBlocking);
        },
    ));
    {
        let mut current = lifetime.watch.lock().unwrap_or_else(|e| e.into_inner());
        if current.as_ref().is_some_and(|w| !w.is_stopped()) {
            return Err(error(teams::Error::new(ErrorCode::InvalidTarget)));
        }
        *current = Some(watch.clone());
    }
    // The session's attached store, if any: every event is applied to it.
    let store = lifetime.engine.clone();
    napi::bindgen_prelude::spawn(async move {
        watch
            .run(&session, |event| {
                let engine = super::sync::current(&store);
                async move {
                    // A store failure only costs a later reconcile, never the stream.
                    if let Some(engine) = engine {
                        let _ = engine.apply_event(&event).await;
                    }
                }
            })
            .await;
    });
    Ok(())
}

pub(super) fn stop(lifetime: &Lifetime) {
    if let Some(watch) = lifetime.watch.lock().unwrap_or_else(|e| e.into_inner()).take() {
        watch.stop();
    }
}

pub(super) fn current(lifetime: &Lifetime) -> Option<Arc<LiveWatch>> {
    lifetime.watch.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

#[cfg(test)]
mod tests;
