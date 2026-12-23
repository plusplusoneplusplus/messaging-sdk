//! The Gateway: one WebSocket with heartbeats, resumed after a drop so that
//! Discord replays what was missed.

use crate::client::{emoji_key, is_content, Inner};
use crate::wire::{
    self, channel_type, close_ends_session, close_is_final, intents, op, routes, Payload,
};
use messaging_connector::ConnectorStatus as Status;
use messaging_core::{
    ErrorCode, Event, EventSender, MessageId, MessagingError, ReconcileReason, Result,
};
use messaging_http::{connect, jitter, Backoff, Frame, Socket};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use tokio::time::{sleep, sleep_until, timeout, Instant};

const HELLO: Duration = Duration::from_secs(15);

/// What is needed to pick up where a dropped connection stopped.
struct Session {
    id: String,
    url: String,
    seq: u64,
}

enum End {
    /// Connect again, resuming if there is still a session.
    Lost,
    /// Connecting again cannot help.
    Refused,
}

pub(crate) async fn run(inner: Arc<Inner>, sender: EventSender) {
    tokio::select! {
        _ = sender.closed() => {}
        _ = serve(&inner, &sender) => {}
    }
}

async fn serve(inner: &Inner, sender: &EventSender) {
    let mut session: Option<Session> = None;
    let mut backoff = Backoff::default();
    let mut started = false;
    loop {
        sender.send(Event::Status(Status::Connecting));
        let end = match open(inner, session.as_ref()).await {
            Ok((mut socket, interval)) => {
                pump(inner, sender, &mut socket, interval, &mut session, &mut started, &mut backoff)
                    .await
                // Dropped without a close frame: a normal close would end the
                // session on Discord's side.
            }
            Err(error) if error.code == ErrorCode::Authentication => End::Refused,
            Err(error) => {
                // The resume address may be the problem.
                session = None;
                if let Some(ms) = error.retry_after_ms {
                    sleep(Duration::from_millis(ms.into())).await;
                }
                End::Lost
            }
        };
        if matches!(end, End::Refused) {
            sender.send(Event::Status(Status::Error));
            sender.send(Event::Reconcile(ReconcileReason::Disconnected));
            return;
        }
        sender.send(Event::Status(Status::Disconnected));
        sleep(backoff.next_delay()).await;
    }
}

async fn open(inner: &Inner, session: Option<&Session>) -> Result<(Socket, Duration)> {
    let url = match session {
        Some(session) => session.url.clone(),
        None => inner.api.get::<wire::GatewayBot>(routes::GATEWAY).await?.url,
    };
    let mut socket = connect(&format!("{}/?v=10&encoding=json", url.trim_end_matches('/'))).await?;
    let hello = async {
        loop {
            match socket.next().await {
                Frame::Text(text) => return parse(&text).filter(|p| p.op == op::HELLO),
                Frame::Alive => {}
                Frame::Closed(_) => return None,
            }
        }
    };
    let hello = timeout(HELLO, hello)
        .await
        .ok()
        .flatten()
        .and_then(|p| read::<wire::Hello>(p.d))
        .ok_or_else(|| MessagingError::new(ErrorCode::Protocol))?;
    let (op, d) = match session {
        Some(session) => (
            op::RESUME,
            json!(wire::Resume {
                token: inner.api.token().into(),
                session_id: session.id.clone(),
                seq: session.seq,
            }),
        ),
        None => (
            op::IDENTIFY,
            json!(wire::Identify {
                token: inner.api.token().into(),
                intents: wanted(inner.message_content),
                properties: wire::Properties {
                    os: std::env::consts::OS.into(),
                    browser: "messaging-sdk".into(),
                    device: "messaging-sdk".into(),
                },
            }),
        ),
    };
    send(&mut socket, op, d).await?;
    Ok((socket, Duration::from_millis(hello.heartbeat_interval.max(1))))
}

fn wanted(message_content: bool) -> u32 {
    use intents::*;
    let content = if message_content { MESSAGE_CONTENT } else { 0 };
    GUILDS
        | GUILD_MESSAGES
        | GUILD_REACTIONS
        | GUILD_TYPING
        | DIRECT_MESSAGES
        | DIRECT_REACTIONS
        | DIRECT_TYPING
        | content
}

fn parse(text: &str) -> Option<Payload> {
    serde_json::from_str(text).ok()
}

fn read<T: DeserializeOwned>(value: Value) -> Option<T> {
    serde_json::from_value(value).ok()
}

async fn send(socket: &mut Socket, op: u8, d: Value) -> Result<()> {
    let payload = Payload { op, d, s: None, t: None };
    socket.send(serde_json::to_string(&payload).unwrap_or_default()).await
}

async fn pump(
    inner: &Inner,
    sender: &EventSender,
    socket: &mut Socket,
    interval: Duration,
    session: &mut Option<Session>,
    started: &mut bool,
    backoff: &mut Backoff,
) -> End {
    // A random first beat keeps many clients from beating together.
    let mut beat = Instant::now() + interval.mul_f64(jitter());
    let mut answered = true;
    let mut seq = session.as_ref().map(|s| s.seq);
    loop {
        let frame = tokio::select! {
            frame = socket.next() => frame,
            _ = sleep_until(beat) => {
                // No answer to the last beat: the connection is dead.
                if !answered || send(socket, op::HEARTBEAT, json!(seq)).await.is_err() {
                    return End::Lost;
                }
                answered = false;
                beat = Instant::now() + interval;
                continue;
            }
        };
        let payload = match frame {
            Frame::Text(text) => match parse(&text) {
                Some(payload) => payload,
                None => continue,
            },
            Frame::Alive => continue,
            Frame::Closed(Some(code)) if close_is_final(code) => return End::Refused,
            Frame::Closed(code) => {
                if code.is_some_and(close_ends_session) {
                    *session = None;
                }
                return End::Lost;
            }
        };
        match payload.op {
            op::HEARTBEAT_ACK => answered = true,
            op::HEARTBEAT => {
                if send(socket, op::HEARTBEAT, json!(seq)).await.is_err() {
                    return End::Lost;
                }
            }
            op::RECONNECT => return End::Lost,
            op::INVALID_SESSION => {
                if payload.d != json!(true) {
                    *session = None;
                }
                return End::Lost;
            }
            op::DISPATCH => {
                seq = payload.s.or(seq);
                match payload.t.as_deref().unwrap_or_default() {
                    "READY" => {
                        let Some(ready) = read::<wire::Ready>(payload.d) else { return End::Lost };
                        *session = Some(Session {
                            id: ready.session_id,
                            url: ready.resume_gateway_url,
                            seq: seq.unwrap_or_default(),
                        });
                        backoff.reset();
                        sender.send(Event::Status(Status::Connected));
                        sender.send(Event::Reconcile(match std::mem::replace(started, true) {
                            true => ReconcileReason::Reconnected,
                            false => ReconcileReason::Startup,
                        }));
                    }
                    // Everything missed has been replayed.
                    "RESUMED" => {
                        backoff.reset();
                        sender.send(Event::Status(Status::Connected));
                    }
                    name => deliver(inner, sender, name, payload.d),
                }
                if let (Some(session), Some(seq)) = (session.as_mut(), seq) {
                    session.seq = seq;
                }
            }
            _ => {}
        }
    }
}

fn deliver(inner: &Inner, sender: &EventSender, name: &str, data: Value) {
    let event = match name {
        "MESSAGE_CREATE" => read::<wire::Message>(data)
            .filter(is_content)
            .inspect(|m| learn_direct(inner, m))
            .map(|m| Event::MessageAdded(Box::new(inner.message(m)))),
        // Also sent when Discord adds a link preview; only edits have a time.
        "MESSAGE_UPDATE" => read::<wire::Message>(data)
            .filter(|m| is_content(m) && m.edited_timestamp.is_some())
            .map(|m| Event::MessageEdited(Box::new(inner.message(m)))),
        "MESSAGE_DELETE" => read::<wire::MessageDelete>(data).map(|d| Event::MessageDeleted {
            conversation: d.channel_id.into(),
            message: d.id.into(),
        }),
        "MESSAGE_DELETE_BULK" => {
            if let Some(deleted) = read::<wire::MessageDeleteBulk>(data) {
                for id in deleted.ids {
                    sender.send(Event::MessageDeleted {
                        conversation: deleted.channel_id.as_str().into(),
                        message: id.into(),
                    });
                }
            }
            None
        }
        "MESSAGE_REACTION_ADD" => {
            read::<wire::ReactionEvent>(data).map(|r| Event::ReactionChanged {
                key: Some(emoji_key(&r.emoji)),
                conversation: r.channel_id.into(),
                message: r.message_id.into(),
                user: r.user_id.into(),
            })
        }
        "MESSAGE_REACTION_REMOVE" => {
            read::<wire::ReactionEvent>(data).map(|r| Event::ReactionRemoved {
                key: emoji_key(&r.emoji),
                conversation: r.channel_id.into(),
                message: r.message_id.into(),
                user: r.user_id.into(),
            })
        }
        "MESSAGE_REACTION_REMOVE_ALL" | "MESSAGE_REACTION_REMOVE_EMOJI" => {
            read::<wire::ReactionsCleared>(data).map(|c| Event::ConversationChanged {
                conversation: c.channel_id.into(),
                thread: Some(MessageId::new(c.message_id)),
            })
        }
        "TYPING_START" => read::<wire::TypingStart>(data)
            .filter(|t| t.user_id != inner.me())
            .map(|t| Event::Typing { conversation: t.channel_id.into(), user: t.user_id.into() }),
        _ => None,
    };
    if let Some(event) = event {
        sender.send(event);
    }
}

/// A message is the only sign a bot gets that someone opened a direct message.
fn learn_direct(inner: &Inner, message: &wire::Message) {
    if message.guild_id.is_none() && message.author.id != inner.me() {
        inner.remember_direct(wire::Channel {
            id: message.channel_id.clone(),
            kind: channel_type::DIRECT,
            name: None,
            last_message_id: Some(message.id.clone()),
            recipients: vec![message.author.clone()],
        });
    }
}
