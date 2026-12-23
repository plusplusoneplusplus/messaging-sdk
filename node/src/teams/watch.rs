//! Live Teams events over Trouter, plus new-message notifications decided by
//! `messaging_core::notify`. One watch per session; it asks for credentials as
//! request id [`WATCH_REQUEST_ID`](super::credentials::WATCH_REQUEST_ID).

use super::{
    error,
    reads::{publish_message, TeamsIc3Message},
    Lifetime,
};
use messaging_core::{
    notify::{GroupAlerts, Notifier, NotifyPolicy, Output, Reason},
    Conversation as CoreConversation, ConversationId, ConversationKind,
};
use napi::{
    bindgen_prelude::Function,
    threadsafe_function::{ThreadsafeFunction, ThreadsafeFunctionCallMode},
    Result,
};
use napi_derive::napi;
use std::sync::{Arc, Mutex};
use teams::{
    client_adapter::{encode, hint_event, to_conversation},
    notifications::{ChangeHint, NotificationOptions, ReconcileReason},
    CancellationToken, Chat, ChatId, ChatKind, Conversation as Target, ErrorCode, Session,
};

/// Events buffered between Trouter and this watch before a Reconcile(overflow).
const CAPACITY: usize = 256;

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
type Sink = Box<dyn Fn(TeamsIc3LiveEvent) + Send + Sync>;

pub(super) struct Watch {
    stop: CancellationToken,
    sink: Sink,
    notifier: Option<Mutex<Notifier>>,
    /// The session's attached store, if any: every event is applied to it.
    engine: super::sync::EngineSlot,
}

impl Watch {
    fn emit(&self, event: TeamsIc3LiveEvent) {
        if !self.stop.is_cancelled() || matches!(event, TeamsIc3LiveEvent::Stopped { .. }) {
            (self.sink)(event);
        }
    }

    fn with_notifier<T>(&self, f: impl FnOnce(&mut Notifier) -> T) -> Option<T> {
        self.notifier.as_ref().map(|n| f(&mut n.lock().unwrap_or_else(|e| e.into_inner())))
    }

    fn outputs(&self, outputs: Vec<Output>) {
        for output in outputs {
            let total = self.with_notifier(|n| n.total_unread()).unwrap_or(0);
            self.emit(match output {
                Output::Show(n) => TeamsIc3LiveEvent::Notify {
                    notification: TeamsIc3Notification {
                        chat_id: chat_id(&n.conversation),
                        message_id: n.message.as_str().to_owned(),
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
                    total_unread: total,
                },
                Output::Retract { conversation, message } => TeamsIc3LiveEvent::Retract {
                    chat_id: chat_id(&conversation),
                    message_id: message.as_str().to_owned(),
                    total_unread: total,
                },
                Output::Clear { conversation } => TeamsIc3LiveEvent::Clear {
                    chat_id: chat_id(&conversation),
                    total_unread: total,
                },
            });
        }
    }

    /// Learn chat kinds, titles and read state from a chat list page.
    pub(super) fn learn(&self, chats: &[Chat], me: &str) {
        self.with_notifier(|n| {
            let conversations: Vec<CoreConversation> =
                chats.iter().cloned().map(|chat| to_conversation(chat, me)).collect();
            n.update_conversations(&conversations);
        });
    }

    /// The user read a chat in this app (or marked it read).
    pub(super) fn read(&self, chat: &ChatId) {
        if let Some(Some(output)) = self.with_notifier(|n| n.mark_read(&conversation(chat))) {
            self.outputs(vec![output]);
        }
    }

    pub(super) fn set_muted(&self, chat: &ChatId, muted: bool) -> bool {
        self.with_notifier(|n| n.set_muted(&conversation(chat), muted)).is_some()
    }

    pub(super) fn set_policy(&self, policy: NotifyPolicy) -> bool {
        self.with_notifier(|n| n.set_policy(policy)).is_some()
    }

    fn hint(&self, hint: ChangeHint, me: &str) -> messaging_core::Event {
        let core = hint_event(hint.clone(), me);
        let event = match hint {
            ChangeHint::Message(live) => {
                let live = *live;
                if let Some(kind) = live.detail.chat_kind {
                    // A chat first seen live: learn its kind before deciding.
                    self.with_notifier(|n| {
                        n.update_conversations(&[CoreConversation::new(
                            conversation(&live.conversation),
                            match kind {
                                ChatKind::OneOnOne => ConversationKind::Direct,
                                ChatKind::Group => ConversationKind::Group,
                                ChatKind::Meeting => ConversationKind::Meeting,
                            },
                        )])
                    });
                }
                let message = publish_message(&live.conversation, live.detail);
                if live.edited {
                    TeamsIc3LiveEvent::MessageEdited { message }
                } else {
                    TeamsIc3LiveEvent::MessageAdded { message }
                }
            }
            ChangeHint::Deleted { conversation, message } => TeamsIc3LiveEvent::MessageDeleted {
                chat_id: conversation.as_str().to_owned(),
                message_id: message.as_str().to_owned(),
            },
            ChangeHint::Typing { conversation, user } => TeamsIc3LiveEvent::Typing {
                chat_id: conversation.as_str().to_owned(),
                user_id: user.as_str().to_owned(),
            },
            ChangeHint::Read { conversation, up_to } => TeamsIc3LiveEvent::Read {
                chat_id: conversation.as_str().to_owned(),
                message_id: up_to.as_str().to_owned(),
            },
            ChangeHint::Changed { conversation, root } => TeamsIc3LiveEvent::Changed {
                chat_id: conversation.as_str().to_owned(),
                root_message_id: root.map(|r| r.as_str().to_owned()),
            },
            ChangeHint::Reconcile(reason) => TeamsIc3LiveEvent::Reconcile {
                reason: match reason {
                    ReconcileReason::Startup => "startup",
                    ReconcileReason::Reconnected => "reconnected",
                    ReconcileReason::Gap => "gap",
                    ReconcileReason::Overflow => "overflow",
                    ReconcileReason::Disconnected => "disconnected",
                }
                .into(),
            },
        };
        self.emit(event);
        if let Some(outputs) = self.with_notifier(|n| n.handle(&core)) {
            self.outputs(outputs);
        }
        core
    }
}

fn conversation(chat: &ChatId) -> ConversationId {
    encode(&Target::Chat(chat.clone()))
}

/// Back from a messaging-core id to the raw IC3 chat id the JS side uses.
fn chat_id(id: &ConversationId) -> String {
    match teams::client_adapter::decode(id) {
        Ok(Target::Chat(chat)) => chat.as_str().to_owned(),
        _ => id.as_str().to_owned(),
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
    let me = session.account().user.as_str().to_owned();
    let notifier = options
        .notify
        .map(|policy| {
            policy.policy().map(|policy| {
                Mutex::new(Notifier::new(messaging_core::UserId::new(me.clone()), policy))
            })
        })
        .transpose()
        .map_err(error)?;
    let callback: Callback =
        callback.build_threadsafe_function().callee_handled::<false>().weak::<true>().build()?;
    let sink: Sink = Box::new(move |event| {
        callback.call(event, ThreadsafeFunctionCallMode::NonBlocking);
    });
    let watch = Arc::new(Watch {
        stop: lifetime.cancellation.child_token(),
        sink,
        notifier,
        engine: lifetime.engine.clone(),
    });
    {
        let mut current = lifetime.watch.lock().unwrap_or_else(|e| e.into_inner());
        if current.as_ref().is_some_and(|w| !w.stop.is_cancelled()) {
            return Err(error(teams::Error::new(ErrorCode::InvalidTarget)));
        }
        *current = Some(watch.clone());
    }
    napi::bindgen_prelude::spawn(async move {
        let reason = run(&session, &watch, &me).await;
        watch.stop.cancel();
        watch.emit(TeamsIc3LiveEvent::Stopped { reason });
    });
    Ok(())
}

async fn run(session: &Session, watch: &Watch, me: &str) -> String {
    let mut hints = match session.notifications_with_options(
        CAPACITY,
        session.notification_connector(),
        NotificationOptions { content: true },
    ) {
        Ok(hints) => hints,
        // Disposed before the stream started: the same end as a later dispose.
        Err(_) if session.is_closed() => return "closed".to_owned(),
        Err(failure) => return format!("{:?}", failure.code),
    };
    let reason = loop {
        tokio::select! {
            biased;
            _ = watch.stop.cancelled() => break "unwatched".to_owned(),
            hint = hints.next() => match hint {
                Some(hint) => {
                    let core = watch.hint(hint, me);
                    // In order, before the next event; a store failure only
                    // costs a later reconcile, never the stream.
                    if let Some(engine) = super::sync::current(&watch.engine) {
                        let _ = engine.apply_event(&core).await;
                    }
                }
                None => break "closed".to_owned(),
            },
        }
    };
    let _ = hints.close().await;
    if session.is_closed() {
        "closed".to_owned()
    } else {
        reason
    }
}

pub(super) fn stop(lifetime: &Lifetime) {
    if let Some(watch) = lifetime.watch.lock().unwrap_or_else(|e| e.into_inner()).take() {
        watch.stop.cancel();
    }
}

pub(super) fn current(lifetime: &Lifetime) -> Option<Arc<Watch>> {
    lifetime.watch.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

#[cfg(test)]
mod tests;
