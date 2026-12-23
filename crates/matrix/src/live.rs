//! The sync loop. Each answer says where the next one starts, so a dropped
//! connection loses nothing.

use crate::client::{direct_rooms, Inner};
use crate::message::{content, edits, message, reacts};
use crate::wire::{self, kind, JoinedRoom};
use messaging_connector::ConnectorStatus as Status;
use messaging_core::{ErrorCode, Event, EventSender, ReconcileReason};
use messaging_http::Backoff;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use tokio::time::sleep;

const POLL_MS: u64 = 30_000;

pub(crate) async fn run(inner: Arc<Inner>, sender: EventSender) {
    let mut live = Live::new(&inner, &sender);
    tokio::select! {
        _ = sender.closed() => {}
        _ = live.serve() => {}
    }
}

struct Live<'a> {
    inner: &'a Inner,
    sender: &'a EventSender,
    since: Option<String>,
    known: HashSet<String>,
    direct: HashSet<String>,
    /// Who is typing in each room: the server repeats the whole list.
    typing: HashMap<String, HashSet<String>>,
}

impl<'a> Live<'a> {
    fn new(inner: &'a Inner, sender: &'a EventSender) -> Self {
        Self {
            inner,
            sender,
            since: None,
            known: HashSet::new(),
            direct: HashSet::new(),
            typing: HashMap::new(),
        }
    }

    async fn send(&self, event: Event) {
        self.sender.deliver(event).await;
    }

    async fn serve(&mut self) {
        let mut backoff = Backoff::default();
        let mut connected = false;
        let mut started = false;
        self.send(Event::Status(Status::Connecting)).await;
        loop {
            let first = self.since.is_none();
            let answer = match self.since.as_deref() {
                None => self.inner.overview().await,
                // After a failure, ask for an answer at once to see it works.
                since => {
                    self.inner.sync(filter(), since, if connected { POLL_MS } else { 0 }).await
                }
            };
            match answer {
                Ok(sync) => {
                    if !std::mem::replace(&mut connected, true) {
                        backoff.reset();
                        self.send(Event::Status(Status::Connected)).await;
                    }
                    self.since = Some(sync.next_batch.clone());
                    if sync.account_data.events.iter().any(|e| e.kind == kind::DIRECT) {
                        self.direct = direct_rooms(&sync);
                    }
                    if first {
                        self.known = sync.rooms.join.into_keys().collect();
                        let reason = match std::mem::replace(&mut started, true) {
                            true => ReconcileReason::Reconnected,
                            false => ReconcileReason::Startup,
                        };
                        self.send(Event::Reconcile(reason)).await;
                        continue;
                    }
                    for (id, room) in sync.rooms.join {
                        self.room(id, room).await;
                    }
                }
                Err(error) if error.code == ErrorCode::Authentication => {
                    self.send(Event::Status(Status::Error)).await;
                    self.send(Event::Reconcile(ReconcileReason::Disconnected)).await;
                    return;
                }
                Err(error) => {
                    // The server no longer knows our place: start over.
                    if matches!(error.code, ErrorCode::Invalid | ErrorCode::Rejected) {
                        self.since = None;
                    }
                    if std::mem::replace(&mut connected, false) {
                        self.send(Event::Status(Status::Disconnected)).await;
                    }
                    let asked = error.retry_after_ms.map(|ms| Duration::from_millis(ms.into()));
                    sleep(backoff.next_delay().max(asked.unwrap_or_default())).await;
                }
            }
        }
    }

    async fn room(&mut self, id: String, room: JoinedRoom) {
        {
            let mut memory = self.inner.memory();
            room.state.events.iter().chain(&room.timeline.events).for_each(|e| memory.learn(e));
        }
        if self.known.insert(id.clone()) {
            match self.inner.conversation(&id, &room, &self.direct) {
                Some(new) => self.send(Event::ConversationUpdated(Box::new(new))).await,
                None => return,
            }
        }
        if room.timeline.limited {
            // The messages between are only in the history.
            self.changed(&id).await;
        }
        for event in room.timeline.events {
            self.event(&id, event).await;
        }
        for event in room.ephemeral.events {
            self.ephemeral(&id, event).await;
        }
    }

    async fn changed(&self, room: &str) {
        self.send(Event::ConversationChanged { conversation: room.into(), thread: None }).await;
    }

    async fn event(&self, room: &str, event: wire::Event) {
        match event.kind.as_str() {
            kind::MESSAGE | kind::ENCRYPTED => {
                let target = content(&event).and_then(|c| edits(&c).map(ToOwned::to_owned));
                if let Some(target) = target {
                    return self.edited(room, &target, event).await;
                }
                let found = self.message(room, &event, None);
                if let Some(message) = found {
                    self.send(Event::MessageAdded(message)).await;
                }
            }
            kind::REACTION => {
                if let Some((message, key)) = reacts(&event) {
                    self.send(Event::ReactionChanged {
                        conversation: room.into(),
                        message: message.into(),
                        user: event.sender.into(),
                        key: Some(key),
                    })
                    .await;
                }
            }
            kind::REDACTION => {
                let target = event.redacts.as_deref().or(event.content["redacts"].as_str());
                if let Some(target) = target {
                    self.redacted(room, target).await;
                }
            }
            kind::NAME => self.changed(room).await,
            _ => {}
        }
    }

    fn message(
        &self,
        room: &str,
        event: &wire::Event,
        edit: Option<&wire::Event>,
    ) -> Option<Box<messaging_core::Message>> {
        message(room, event, edit, &self.inner.me, &self.inner.memory()).map(Box::new)
    }

    /// An edit holds only the new text, so the rest comes from the original.
    async fn edited(&self, room: &str, target: &str, edit: wire::Event) {
        match self.inner.event(room, target).await {
            Ok(original) if original.sender == edit.sender => {
                let found = self.message(room, &original, Some(&edit));
                if let Some(message) = found {
                    self.send(Event::MessageEdited(message)).await;
                }
            }
            Ok(_) => {}
            Err(_) => self.changed(room).await,
        }
    }

    async fn redacted(&self, room: &str, target: &str) {
        let reaction = self.inner.memory().forget_reaction(target);
        if let Some((message, key, user)) = reaction {
            self.send(Event::ReactionRemoved {
                conversation: room.into(),
                message: message.into(),
                user: user.into(),
                key,
            })
            .await;
            return;
        }
        // Deleting leaves the event's type but not what it was about.
        match self.inner.event(room, target).await {
            Ok(event) if matches!(event.kind.as_str(), kind::MESSAGE | kind::ENCRYPTED) => {
                self.send(Event::MessageDeleted {
                    conversation: room.into(),
                    message: target.into(),
                })
                .await
            }
            _ => self.changed(room).await,
        }
    }

    async fn ephemeral(&mut self, room: &str, event: wire::Event) {
        match event.kind.as_str() {
            kind::TYPING => {
                let users = event.content["user_ids"].as_array().into_iter().flatten();
                let now: HashSet<String> = users
                    .filter_map(Value::as_str)
                    .filter(|user| *user != self.inner.me)
                    .map(ToOwned::to_owned)
                    .collect();
                let before = self.typing.insert(room.into(), now.clone()).unwrap_or_default();
                for user in now.difference(&before) {
                    self.send(Event::Typing {
                        conversation: room.into(),
                        user: user.as_str().into(),
                    })
                    .await;
                }
            }
            kind::RECEIPT => {
                let receipts = event.content.as_object().into_iter().flatten();
                for (up_to, by_kind) in receipts {
                    for user in by_kind["m.read"].as_object().into_iter().flat_map(|m| m.keys()) {
                        self.send(Event::Read {
                            conversation: room.into(),
                            user: user.as_str().into(),
                            up_to: up_to.as_str().into(),
                        })
                        .await;
                    }
                }
            }
            _ => {}
        }
    }
}

fn filter() -> Value {
    json!({
        "presence": { "types": [] },
        "account_data": { "types": [kind::DIRECT] },
        "room": {
            "timeline": { "limit": 100, "lazy_load_members": true },
            "state": { "lazy_load_members": true },
            "ephemeral": { "types": [kind::TYPING, kind::RECEIPT] },
            "account_data": { "types": [] },
        },
    })
}
