//! Long polling. Telegram repeats updates until the next request confirms
//! them, so nothing is lost while disconnected and nothing needs re-reading.

use crate::client::{conversation, reaction_key, Inner};
use crate::wire::{GetUpdates, MessageReactionUpdated, Update, ALLOWED_UPDATES};
use messaging_connector::ConnectorStatus as Status;
use messaging_core::{ErrorCode, Event, EventSender, MessageId, ReconcileReason};
use messaging_http::Backoff;
use serde_json::Value;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::sleep;

const POLL_SECONDS: u64 = 50;

pub(crate) async fn run(inner: Arc<Inner>, sender: EventSender) {
    tokio::select! {
        _ = sender.closed() => {}
        _ = serve(&inner, &sender) => {}
    }
    inner.reading.store(false, Ordering::Release);
}

async fn serve(inner: &Inner, sender: &EventSender) {
    let mut backoff = Backoff::default();
    let mut connected = false;
    let mut started = false;
    sender.deliver(Event::Status(Status::Connecting)).await;
    loop {
        let offset = inner.offset.load(Ordering::Acquire);
        let request = GetUpdates {
            offset: (offset > 0).then_some(offset),
            limit: 100,
            // The first request answers at once, to learn whether it works.
            timeout: if connected { POLL_SECONDS } else { 0 },
            allowed_updates: ALLOWED_UPDATES.map(Into::into).to_vec(),
        };
        match inner.api.call(&request).await {
            Ok(updates) => {
                if !connected {
                    connected = true;
                    backoff.reset();
                    sender.deliver(Event::Status(Status::Connected)).await;
                }
                if !std::mem::replace(&mut started, true) {
                    sender.deliver(Event::Reconcile(ReconcileReason::Startup)).await;
                }
                for update in updates {
                    let id = update["update_id"].as_i64();
                    deliver(inner, sender, update).await;
                    if let Some(id) = id {
                        inner.offset.store(id + 1, Ordering::Release);
                    }
                }
            }
            Err(failure) => {
                let refused = failure.error.code == ErrorCode::Authentication
                    || failure.status == 404
                    // A webhook takes the updates; removing it is not ours to do.
                    || (failure.status == 409 && failure.description.contains("webhook"));
                if refused {
                    sender.deliver(Event::Status(Status::Error)).await;
                    sender.deliver(Event::Reconcile(ReconcileReason::Disconnected)).await;
                    return;
                }
                if std::mem::replace(&mut connected, false) {
                    sender.deliver(Event::Status(Status::Disconnected)).await;
                }
                let asked = failure.error.retry_after_ms.map(|ms| Duration::from_millis(ms.into()));
                sleep(backoff.next_delay().max(asked.unwrap_or_default())).await;
            }
        }
    }
}

async fn deliver(inner: &Inner, sender: &EventSender, update: Value) {
    let Ok(update) = serde_json::from_value::<Update>(update) else { return };
    if let Some(message) = update.message.or(update.channel_post) {
        let about = conversation(&message);
        if let Some(message) = inner.message(*message) {
            let id = about.id.as_str().to_owned();
            let new = inner.known.lock().unwrap_or_else(|p| p.into_inner()).insert(id);
            if new {
                sender.deliver(Event::ConversationUpdated(Box::new(about))).await;
            }
            sender.deliver(Event::MessageAdded(Box::new(message))).await;
        }
    } else if let Some(message) = update.edited_message.or(update.edited_channel_post) {
        if let Some(message) = inner.message(*message) {
            sender.deliver(Event::MessageEdited(Box::new(message))).await;
        }
    } else if let Some(change) = update.message_reaction {
        for event in reactions(*change) {
            sender.deliver(event).await;
        }
    }
}

/// What one person's list of reactions gained and lost.
fn reactions(change: MessageReactionUpdated) -> Vec<Event> {
    let Some(user) = change.user else { return vec![] };
    let keys = |list: &[_]| list.iter().filter_map(reaction_key).collect::<Vec<_>>();
    let (old, new) = (keys(&change.old_reaction), keys(&change.new_reaction));
    let conversation = || change.chat.id.to_string().into();
    let message = || MessageId::new(change.message_id.to_string());
    let user = || user.id.to_string().into();
    let removed = old.iter().filter(|key| !new.contains(key)).map(|key| Event::ReactionRemoved {
        conversation: conversation(),
        message: message(),
        user: user(),
        key: key.clone(),
    });
    let added = new.iter().filter(|key| !old.contains(key)).map(|key| Event::ReactionChanged {
        conversation: conversation(),
        message: message(),
        user: user(),
        key: Some(key.clone()),
    });
    removed.chain(added).collect()
}
