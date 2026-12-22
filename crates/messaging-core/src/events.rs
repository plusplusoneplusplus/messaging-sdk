use crate::{Conversation, ConversationId, Message, MessageId, Presence, UserId};
use messaging_connector::ConnectorStatus;
use tokio::sync::mpsc;

/// Why a client must re-read state instead of trusting the event stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReconcileReason {
    Startup,
    Reconnected,
    Gap,
    Overflow,
    Disconnected,
}

/// One event from any network. Adapters that only get change hints send
/// `ConversationChanged`; the UI re-reads that conversation.
#[derive(Clone)]
pub enum Event {
    MessageAdded(Box<Message>),
    MessageEdited(Box<Message>),
    MessageDeleted {
        conversation: ConversationId,
        message: MessageId,
    },
    /// `user` added the `key` reaction. `None` means they have none left.
    ReactionChanged {
        conversation: ConversationId,
        message: MessageId,
        user: UserId,
        key: Option<String>,
    },
    /// `user` took back one reaction, on networks where a person can have
    /// several on one message.
    ReactionRemoved {
        conversation: ConversationId,
        message: MessageId,
        user: UserId,
        key: String,
    },
    Typing {
        conversation: ConversationId,
        user: UserId,
    },
    Read {
        conversation: ConversationId,
        user: UserId,
        up_to: MessageId,
    },
    ConversationUpdated(Box<Conversation>),
    /// Something changed; re-read the conversation (or one thread in it).
    ConversationChanged {
        conversation: ConversationId,
        thread: Option<MessageId>,
    },
    PresenceChanged(Box<Presence>),
    IncomingCall {
        conversation: ConversationId,
        from: Option<UserId>,
    },
    Status(ConnectorStatus),
    /// Show this pairing code or QR payload to the user.
    Pairing {
        kind: String,
        code: String,
    },
    Reconcile(ReconcileReason),
}

/// A bounded event stream. When the buffer overflows, events are dropped and
/// the next event that fits is replaced by `Reconcile(Overflow)`, which tells
/// the UI to re-read everything.
pub struct EventStream {
    receiver: mpsc::Receiver<Event>,
}

impl EventStream {
    /// For adapters: a stream and the sender that feeds it.
    pub fn channel(capacity: usize) -> (EventSender, Self) {
        let (sender, receiver) = mpsc::channel(capacity.max(1));
        (EventSender { sender, overflowed: Default::default() }, Self { receiver })
    }
    /// The next event, or `None` once the client is closed.
    pub async fn next(&mut self) -> Option<Event> {
        self.receiver.recv().await
    }
}

/// Adapter side of an [`EventStream`]. [`Self::send`] never blocks
/// the network task.
#[derive(Clone)]
pub struct EventSender {
    sender: mpsc::Sender<Event>,
    overflowed: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl EventSender {
    pub fn send(&self, event: Event) {
        use std::sync::atomic::Ordering;
        if self.overflowed.load(Ordering::Acquire) {
            // A full reconcile re-reads everything, so it replaces this event.
            if self.sender.try_send(Event::Reconcile(ReconcileReason::Overflow)).is_ok() {
                self.overflowed.store(false, Ordering::Release);
            }
            return;
        }
        if let Err(mpsc::error::TrySendError::Full(_)) = self.sender.try_send(event) {
            self.overflowed.store(true, Ordering::Release);
        }
    }
    /// Waits for room instead of dropping the event. For networks that hold
    /// events until they are confirmed and have no history to re-read.
    /// `false` when the stream is gone.
    pub async fn deliver(&self, event: Event) -> bool {
        self.sender.send(event).await.is_ok()
    }
    pub fn is_closed(&self) -> bool {
        self.sender.is_closed()
    }
    /// Resolves once the stream is dropped, so adapters can stop their tasks.
    pub async fn closed(&self) {
        self.sender.closed().await
    }
}
