//! Socket Mode: one WebSocket, replaced whenever Slack asks for it.

use crate::client::{is_content, Inner};
use crate::emoji;
use crate::wire::{Ack, AppsConnectionsOpen, Envelope, Event as SlackEvent, EventCallback};
use messaging_connector::ConnectorStatus as Status;
use messaging_core::{
    ConversationId, ErrorCode, Event, EventSender, MessageId, MessagingError, ReconcileReason,
    Result, UserId,
};
use messaging_http::{connect, Backoff, Frame, Socket};
use std::collections::{HashSet, VecDeque};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

/// Slack pings every few seconds; after this much silence we ask, and after
/// the same again the connection counts as dead.
const QUIET: Duration = Duration::from_secs(30);
const HELLO: Duration = Duration::from_secs(15);

enum End {
    /// Slack is about to close this socket and asked for a new one first.
    Replace,
    Lost,
    /// Socket Mode was turned off in the app's settings.
    Disabled,
}

/// Remembers recent event ids: Slack repeats an event it saw no answer to.
#[derive(Default)]
struct Recent {
    ids: HashSet<String>,
    order: VecDeque<String>,
}

impl Recent {
    fn is_new(&mut self, id: &str) -> bool {
        if id.is_empty() {
            return true;
        }
        if !self.ids.insert(id.to_owned()) {
            return false;
        }
        self.order.push_back(id.to_owned());
        if self.order.len() > 1000 {
            if let Some(old) = self.order.pop_front() {
                self.ids.remove(&old);
            }
        }
        true
    }
}

/// Runs until the stream is dropped or Slack refuses the app for good.
pub(crate) async fn run(inner: Arc<Inner>, sender: EventSender) {
    tokio::select! {
        _ = sender.closed() => {}
        _ = serve(&inner, &sender) => {}
    }
    inner.live.store(false, Ordering::Release);
}

async fn serve(inner: &Inner, sender: &EventSender) {
    let mut recent = Recent::default();
    let mut backoff = Backoff::default();
    let mut started = false;
    loop {
        sender.send(Event::Status(Status::Connecting));
        let mut socket = match open(inner).await {
            Ok(socket) => socket,
            Err(error) if is_final(&error) => {
                sender.send(Event::Status(Status::Error));
                sender.send(Event::Reconcile(ReconcileReason::Disconnected));
                return;
            }
            Err(error) => {
                let asked = error.retry_after_ms.map(|ms| Duration::from_millis(ms.into()));
                tokio::time::sleep(backoff.next_delay().max(asked.unwrap_or_default())).await;
                continue;
            }
        };
        sender.send(Event::Status(Status::Connected));
        sender.send(Event::Reconcile(match started {
            true => ReconcileReason::Reconnected,
            false => ReconcileReason::Startup,
        }));
        started = true;
        loop {
            match pump(inner, sender, &mut socket, &mut recent, &mut backoff).await {
                // The new socket is up before the old one goes, and Slack
                // repeats what the old one did not answer, so nothing is missed.
                End::Replace => match open(inner).await {
                    Ok(new) => std::mem::replace(&mut socket, new).close().await,
                    Err(_) => break,
                },
                End::Lost => break,
                End::Disabled => {
                    sender.send(Event::Status(Status::Error));
                    sender.send(Event::Reconcile(ReconcileReason::Disconnected));
                    return;
                }
            }
        }
        sender.send(Event::Status(Status::Disconnected));
        tokio::time::sleep(backoff.next_delay()).await;
    }
}

fn is_final(error: &MessagingError) -> bool {
    matches!(
        error.code,
        ErrorCode::Authentication | ErrorCode::Permission | ErrorCode::Configuration
    )
}

/// Opens a socket and waits for Slack to say hello on it.
async fn open(inner: &Inner) -> Result<Socket> {
    let url = inner.api.call(&AppsConnectionsOpen {}).await?.url;
    let mut socket = connect(&url).await?;
    let hello = async {
        loop {
            match socket.next().await {
                Frame::Text(text) => match serde_json::from_str(&text) {
                    Ok(Envelope::Hello {}) => return Ok(()),
                    _ => return Err(MessagingError::new(ErrorCode::Protocol)),
                },
                Frame::Alive => {}
                Frame::Closed(_) => return Err(MessagingError::new(ErrorCode::Network)),
            }
        }
    };
    tokio::time::timeout(HELLO, hello)
        .await
        .map_err(|_| MessagingError::new(ErrorCode::Timeout))??;
    Ok(socket)
}

async fn pump(
    inner: &Inner,
    sender: &EventSender,
    socket: &mut Socket,
    recent: &mut Recent,
    backoff: &mut Backoff,
) -> End {
    let mut asked = false;
    loop {
        let text = match tokio::time::timeout(QUIET, socket.next()).await {
            Ok(Frame::Text(text)) => text,
            Ok(Frame::Alive) => {
                asked = false;
                continue;
            }
            Ok(Frame::Closed(_)) => return End::Lost,
            Err(_) if asked || socket.ping().await.is_err() => return End::Lost,
            Err(_) => {
                asked = true;
                continue;
            }
        };
        asked = false;
        backoff.reset();
        match serde_json::from_str(&text) {
            Ok(Envelope::EventsApi { envelope_id, payload }) => {
                let ack = serde_json::to_string(&Ack { envelope_id }).unwrap_or_default();
                if socket.send(ack).await.is_err() {
                    return End::Lost;
                }
                if recent.is_new(&payload.event_id) {
                    deliver(inner, sender, payload).await;
                }
            }
            Ok(Envelope::Disconnect { reason }) => {
                return match reason.as_str() {
                    "link_disabled" => End::Disabled,
                    _ => End::Replace,
                }
            }
            Ok(Envelope::Hello {}) => {}
            // Slash commands and buttons need an answer too, and so does an
            // event shaped in a way this crate does not know.
            Ok(Envelope::Other) | Err(_) => {
                if let Ok(ack) = serde_json::from_str::<Ack>(&text) {
                    let ack = serde_json::to_string(&ack).unwrap_or_default();
                    if socket.send(ack).await.is_err() {
                        return End::Lost;
                    }
                }
            }
        }
    }
}

async fn deliver(inner: &Inner, sender: &EventSender, payload: EventCallback) {
    match payload.event {
        SlackEvent::Message(event) => {
            let conversation = ConversationId::new(event.channel.clone());
            let subtype = event.message.subtype.clone();
            let deleted = |ts: String| Event::MessageDeleted {
                conversation: conversation.clone(),
                message: MessageId::new(ts),
            };
            let (message, edited) = match (subtype.as_deref(), event.changed, event.deleted_ts) {
                (Some("message_deleted"), _, Some(ts)) => return sender.send(deleted(ts)),
                // A deleted message with replies stays as a placeholder.
                (Some("message_changed"), Some(m), _)
                    if m.subtype.as_deref() == Some("tombstone") =>
                {
                    return sender.send(deleted(m.ts))
                }
                (Some("message_changed"), Some(m), _) => (m, true),
                (_, None, _) if is_content(&event.message) => (event.message, false),
                _ => return,
            };
            let mut found =
                inner.messages(&event.channel, &conversation, vec![message]).await.into_iter();
            if let Some(message) = found.next().map(Box::new) {
                sender.send(match edited {
                    true => Event::MessageEdited(message),
                    false => Event::MessageAdded(message),
                });
            }
        }
        SlackEvent::ReactionAdded(event) if event.item.kind == "message" => {
            sender.send(Event::ReactionChanged {
                conversation: ConversationId::new(event.item.channel),
                message: MessageId::new(event.item.ts),
                user: UserId::new(event.user),
                key: Some(emoji::from_name(&event.reaction)),
            })
        }
        SlackEvent::ReactionRemoved(event) if event.item.kind == "message" => {
            sender.send(Event::ReactionRemoved {
                conversation: ConversationId::new(event.item.channel),
                message: MessageId::new(event.item.ts),
                user: UserId::new(event.user),
                key: emoji::from_name(&event.reaction),
            })
        }
        _ => {}
    }
}
