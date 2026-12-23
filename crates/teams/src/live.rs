//! Live Teams events over Trouter, with new-message notifications decided by
//! `messaging_core::notify`: one stream for whoever shows the chats.

use crate::{
    client_adapter::{decode, encode, hint_event, to_conversation},
    notifications::{ChangeHint, NotificationOptions, ReconcileReason},
    CancellationToken, Chat, ChatId, ChatKind, Conversation as Target, MessageDetail, MessageId,
    Session, UserId,
};
use messaging_core::{
    notify::{Notification, Notifier, NotifyPolicy, Output},
    Conversation, ConversationId, ConversationKind, Event,
};
use std::{future::Future, sync::Mutex};

/// Events buffered between Trouter and this watch before a Reconcile(overflow).
const CAPACITY: usize = 256;

pub enum LiveEvent {
    MessageAdded {
        chat: ChatId,
        message: Box<MessageDetail>,
    },
    MessageEdited {
        chat: ChatId,
        message: Box<MessageDetail>,
    },
    MessageDeleted {
        chat: ChatId,
        message: MessageId,
    },
    Typing {
        chat: ChatId,
        user: UserId,
    },
    /// The account read the chat up to this message, here or on another device.
    Read {
        chat: ChatId,
        up_to: MessageId,
    },
    /// Something changed that the stream did not carry: re-read the chat.
    Changed {
        chat: ChatId,
        root: Option<MessageId>,
    },
    /// Events may have been missed: re-read what is on screen.
    Reconcile(ReconcileReason),
    /// Show this, replacing any earlier notification of the same chat.
    /// `chat` is the Teams chat id; `notification` names it as messaging-core does.
    Notify {
        chat: String,
        notification: Notification,
        total_unread: u32,
    },
    /// A notified message was deleted: remove its notification.
    Retract {
        chat: String,
        message: String,
        total_unread: u32,
    },
    /// The chat was read: clear its notifications.
    Clear {
        chat: String,
        total_unread: u32,
    },
    /// The watch ended (`closed`, `unwatched` or an error code); no events follow.
    Stopped {
        reason: String,
    },
}

type Sink = Box<dyn Fn(LiveEvent) + Send + Sync>;

pub struct LiveWatch {
    me: String,
    stop: CancellationToken,
    sink: Sink,
    notifier: Option<Mutex<Notifier>>,
}

impl LiveWatch {
    /// `me` is the session's user. Without a `policy` it only streams events.
    pub fn new(
        me: &UserId,
        policy: Option<NotifyPolicy>,
        stop: CancellationToken,
        sink: impl Fn(LiveEvent) + Send + Sync + 'static,
    ) -> Self {
        let me = me.as_str().to_owned();
        let notifier = policy.map(|policy| {
            Mutex::new(Notifier::new(
                messaging_core::UserId::new(me.clone()),
                policy,
            ))
        });
        Self {
            me,
            stop,
            sink: Box::new(sink),
            notifier,
        }
    }

    /// Streams `session`'s events until [`stop`](Self::stop) or the session
    /// closes, ending with `Stopped`. `store` takes each event in order,
    /// after the sink had it and before the next one.
    pub async fn run<F: Future<Output = ()>>(&self, session: &Session, store: impl Fn(Event) -> F) {
        let reason = self.stream(session, store).await;
        self.stop.cancel();
        self.emit(LiveEvent::Stopped { reason });
    }

    async fn stream<F: Future<Output = ()>>(
        &self,
        session: &Session,
        store: impl Fn(Event) -> F,
    ) -> String {
        let mut hints = match session.notifications_with_options(
            CAPACITY,
            session.notification_connector(),
            NotificationOptions { content: true },
        ) {
            Ok(hints) => hints,
            // Closed before the stream started: the same end as a later close.
            Err(_) if session.is_closed() => return "closed".to_owned(),
            Err(failure) => return format!("{:?}", failure.code),
        };
        let reason = loop {
            tokio::select! {
                biased;
                _ = self.stop.cancelled() => break "unwatched",
                hint = hints.next() => match hint {
                    Some(hint) => store(self.hint(hint)).await,
                    None => break "closed",
                },
            }
        };
        let _ = hints.close().await;
        if session.is_closed() {
            "closed"
        } else {
            reason
        }
        .to_owned()
    }

    pub fn stop(&self) {
        self.stop.cancel();
    }

    pub fn is_stopped(&self) -> bool {
        self.stop.is_cancelled()
    }

    fn emit(&self, event: LiveEvent) {
        if !self.stop.is_cancelled() || matches!(event, LiveEvent::Stopped { .. }) {
            (self.sink)(event);
        }
    }

    fn with_notifier<T>(&self, f: impl FnOnce(&mut Notifier) -> T) -> Option<T> {
        self.notifier
            .as_ref()
            .map(|n| f(&mut n.lock().unwrap_or_else(|e| e.into_inner())))
    }

    fn outputs(&self, outputs: Vec<Output>) {
        for output in outputs {
            let total_unread = self.with_notifier(|n| n.total_unread()).unwrap_or(0);
            self.emit(match output {
                Output::Show(notification) => LiveEvent::Notify {
                    chat: chat_id(&notification.conversation),
                    notification,
                    total_unread,
                },
                Output::Retract {
                    conversation,
                    message,
                } => LiveEvent::Retract {
                    chat: chat_id(&conversation),
                    message: message.as_str().to_owned(),
                    total_unread,
                },
                Output::Clear { conversation } => LiveEvent::Clear {
                    chat: chat_id(&conversation),
                    total_unread,
                },
            });
        }
    }

    /// Learn chat kinds, titles and read state from a chat list page.
    pub fn learn(&self, chats: &[Chat]) {
        self.with_notifier(|n| {
            let conversations: Vec<Conversation> = chats
                .iter()
                .cloned()
                .map(|chat| to_conversation(chat, &self.me))
                .collect();
            n.update_conversations(&conversations);
        });
    }

    /// The user read a chat in this app (or marked it read).
    pub fn read(&self, chat: &ChatId) {
        if let Some(Some(output)) = self.with_notifier(|n| n.mark_read(&conversation(chat))) {
            self.outputs(vec![output]);
        }
    }

    /// False when the watch has no notifications.
    pub fn set_muted(&self, chat: &ChatId, muted: bool) -> bool {
        self.with_notifier(|n| n.set_muted(&conversation(chat), muted))
            .is_some()
    }

    /// False when the watch has no notifications.
    pub fn set_policy(&self, policy: NotifyPolicy) -> bool {
        self.with_notifier(|n| n.set_policy(policy)).is_some()
    }

    /// Emits what one change means and returns it as messaging-core's event.
    /// [`run`](Self::run) calls this for each change.
    pub fn hint(&self, hint: ChangeHint) -> Event {
        let core = hint_event(hint.clone(), &self.me);
        self.emit(match hint {
            ChangeHint::Message(live) => {
                let live = *live;
                if let Some(kind) = live.detail.chat_kind {
                    // A chat first seen live: learn its kind before deciding.
                    self.with_notifier(|n| {
                        n.update_conversations(&[Conversation::new(
                            conversation(&live.conversation),
                            match kind {
                                ChatKind::OneOnOne => ConversationKind::Direct,
                                ChatKind::Group => ConversationKind::Group,
                                ChatKind::Meeting => ConversationKind::Meeting,
                            },
                        )])
                    });
                }
                let (chat, message) = (live.conversation, Box::new(live.detail));
                if live.edited {
                    LiveEvent::MessageEdited { chat, message }
                } else {
                    LiveEvent::MessageAdded { chat, message }
                }
            }
            ChangeHint::Deleted {
                conversation: chat,
                message,
            } => LiveEvent::MessageDeleted { chat, message },
            ChangeHint::Typing {
                conversation: chat,
                user,
            } => LiveEvent::Typing { chat, user },
            ChangeHint::Read {
                conversation: chat,
                up_to,
            } => LiveEvent::Read { chat, up_to },
            ChangeHint::Changed {
                conversation: chat,
                root,
            } => LiveEvent::Changed { chat, root },
            ChangeHint::Reconcile(reason) => LiveEvent::Reconcile(reason),
        });
        if let Some(outputs) = self.with_notifier(|n| n.handle(&core)) {
            self.outputs(outputs);
        }
        core
    }
}

fn conversation(chat: &ChatId) -> ConversationId {
    encode(&Target::Chat(chat.clone()))
}

/// Back from a messaging-core id to the Teams chat id.
fn chat_id(id: &ConversationId) -> String {
    match decode(id) {
        Ok(Target::Chat(chat)) => chat.as_str().to_owned(),
        _ => id.as_str().to_owned(),
    }
}
