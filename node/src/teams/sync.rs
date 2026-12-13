//! The local store's sync engine on a Teams IC3 session. Network calls run
//! under the caller's request id, so credentials are asked for exactly like
//! for `request`.

use super::{credentials::REQUEST_ID, Lifetime};
use crate::store::{to_outbox, NativeMessageStore, StoreAccount, StoredOutboxItem};
use messaging_core::{Delivery, Draft, ErrorCode, MessagingError};
use messaging_store::{SyncEngine, SyncOptions};
use napi::{bindgen_prelude::PromiseRaw, Env, Error, Result};
use napi_derive::napi;
use std::sync::{Arc, Mutex};
use teams::{client_adapter::TeamsMessagingClient, Backend};

pub(super) type EngineSlot = Arc<Mutex<Option<Arc<SyncEngine>>>>;

pub(super) fn current(slot: &EngineSlot) -> Option<Arc<SyncEngine>> {
    slot.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The Teams error shape the TypeScript wrapper decodes.
fn error(value: MessagingError) -> Error {
    let code = match value.code {
        ErrorCode::Configuration => "Configuration",
        ErrorCode::Authentication => "Authentication",
        ErrorCode::Permission => "Permission",
        ErrorCode::NotFound => "NotFound",
        ErrorCode::RateLimited => "RateLimited",
        ErrorCode::Rejected => "Rejected",
        ErrorCode::Invalid => "InvalidTarget",
        ErrorCode::SizeLimit => "Limit",
        ErrorCode::Unsupported => "Unsupported",
        ErrorCode::Cancelled => "Cancelled",
        ErrorCode::Closed => "Closed",
        ErrorCode::Timeout => "Timeout",
        ErrorCode::Network | ErrorCode::Connection | ErrorCode::Disconnected => "Network",
        _ => "Protocol",
    };
    let delivery = match value.delivery {
        Delivery::NotAttempted => "NotAttempted",
        Delivery::Rejected => "Rejected",
        Delivery::Unknown => "Unknown",
    };
    Error::from_reason(format!("[teams-sdk:{code}:{delivery}::] Teams operation failed."))
}

fn closed() -> Error {
    error(MessagingError::new(ErrorCode::Closed))
}

#[napi(object)]
#[derive(Default)]
pub struct TeamsIc3SyncOptions {
    /// Chat list pages per sync (default 10).
    pub conversation_pages: Option<u32>,
    /// History pages per changed chat per sync (default 2).
    pub history_pages: Option<u32>,
}

#[napi(object, object_from_js = false)]
pub struct TeamsIc3SyncReport {
    pub conversations: u32,
    pub messages: u32,
    /// Chats still waiting for a history sync.
    pub pending: u32,
}

#[napi(object, object_from_js = false)]
pub struct TeamsIc3FlushReport {
    pub sent: u32,
    pub waiting: u32,
    pub needs_user: u32,
}

pub(super) fn attach(
    lifetime: &Arc<Lifetime>,
    store: &NativeMessageStore,
    options: TeamsIc3SyncOptions,
) -> Result<StoreAccount> {
    let bounded = |value: Option<u32>, default: usize| match value {
        None => Ok(default),
        Some(n @ 1..=100) => Ok(n as usize),
        Some(_) => Err(error(MessagingError::new(ErrorCode::Configuration))),
    };
    let options = SyncOptions {
        conversation_pages: bounded(options.conversation_pages, 10)?,
        history_pages: bounded(options.history_pages, 2)?,
    };
    if lifetime.cancellation.is_cancelled() {
        return Err(closed());
    }
    let session = lifetime
        .session
        .lock()
        .map_err(|_| closed())?
        .clone()
        .ok_or_else(|| error(MessagingError::new(ErrorCode::Invalid)))?;
    let client = Arc::new(TeamsMessagingClient::new(session, Backend::Ic3, 256));
    let engine = Arc::new(SyncEngine::new(client, Arc::new(store.store.clone()), options));
    let account = engine.account().clone();
    *lifetime.engine.lock().map_err(|_| closed())? = Some(engine);
    Ok(StoreAccount { provider: account.provider, user_id: account.user.as_str().to_owned() })
}

fn engine(lifetime: &Lifetime) -> Result<Arc<SyncEngine>> {
    if lifetime.cancellation.is_cancelled() {
        return Err(closed());
    }
    current(&lifetime.engine).ok_or_else(|| error(MessagingError::new(ErrorCode::Invalid)))
}

/// Registers the request id for cancellation; unregisters on drop.
struct Registered {
    lifetime: Arc<Lifetime>,
    id: u32,
    token: teams::CancellationToken,
}

impl Registered {
    fn new(lifetime: Arc<Lifetime>, id: u32) -> Result<Self> {
        let token = lifetime.cancellation.child_token();
        let mut requests = lifetime.requests.lock().map_err(|_| closed())?;
        if requests.contains_key(&id) {
            return Err(error(MessagingError::new(ErrorCode::Invalid)));
        }
        requests.insert(id, token.clone());
        drop(requests);
        Ok(Self { lifetime, id, token })
    }
}

impl Drop for Registered {
    fn drop(&mut self) {
        self.token.cancel();
        self.lifetime.requests.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.id);
    }
}

/// Run a read-only engine call under `id`; cancelling drops it.
async fn read<T>(
    registered: Registered,
    future: impl std::future::Future<Output = messaging_core::Result<T>>,
) -> Result<T> {
    let token = registered.token.clone();
    let id = registered.id;
    tokio::select! {
        biased;
        _ = token.cancelled() => Err(error(MessagingError::new(ErrorCode::Cancelled))),
        value = REQUEST_ID.scope(id, future) => value.map_err(error),
    }
}

pub(super) fn sync_once<'env>(
    env: &'env Env,
    lifetime: Arc<Lifetime>,
    id: u32,
) -> Result<PromiseRaw<'env, TeamsIc3SyncReport>> {
    let engine = engine(&lifetime)?;
    let registered = Registered::new(lifetime, id)?;
    env.spawn_future(async move {
        let report = read(registered, engine.sync_once()).await?;
        Ok(TeamsIc3SyncReport {
            conversations: report.conversations as u32,
            messages: report.messages as u32,
            pending: report.pending as u32,
        })
    })
}

pub(super) fn backfill<'env>(
    env: &'env Env,
    lifetime: Arc<Lifetime>,
    id: u32,
    conversation: String,
    pages: u32,
) -> Result<PromiseRaw<'env, u32>> {
    if !(1..=100).contains(&pages) {
        return Err(error(MessagingError::new(ErrorCode::Configuration)));
    }
    let engine = engine(&lifetime)?;
    let registered = Registered::new(lifetime, id)?;
    env.spawn_future(async move {
        let conversation = conversation.into();
        Ok(read(registered, engine.backfill(&conversation, pages as usize)).await? as u32)
    })
}

pub(super) fn queue_send<'env>(
    env: &'env Env,
    lifetime: &Lifetime,
    conversation: String,
    text: String,
) -> Result<PromiseRaw<'env, StoredOutboxItem>> {
    if text.trim().is_empty() {
        return Err(error(MessagingError::new(ErrorCode::Invalid)));
    }
    let engine = engine(lifetime)?;
    env.spawn_future(async move {
        let item =
            engine.queue_send(&conversation.into(), &Draft::text(text)).await.map_err(error)?;
        Ok(to_outbox(item))
    })
}

pub(super) fn flush<'env>(
    env: &'env Env,
    lifetime: Arc<Lifetime>,
    id: u32,
) -> Result<PromiseRaw<'env, TeamsIc3FlushReport>> {
    let engine = engine(&lifetime)?;
    let registered = Registered::new(lifetime, id)?;
    env.spawn_future(async move {
        // Never dropped half way: a cancelled send would stay `Sending`.
        let report = REQUEST_ID.scope(registered.id, engine.flush_outbox()).await.map_err(error)?;
        drop(registered);
        Ok(TeamsIc3FlushReport {
            sent: report.sent as u32,
            waiting: report.waiting as u32,
            needs_user: report.needs_user as u32,
        })
    })
}

pub(super) fn retry<'env>(
    env: &'env Env,
    lifetime: &Lifetime,
    local_id: String,
) -> Result<PromiseRaw<'env, ()>> {
    let engine = engine(lifetime)?;
    env.spawn_future(async move { engine.retry_send(&local_id).await.map_err(error) })
}

pub(super) fn discard<'env>(
    env: &'env Env,
    lifetime: &Lifetime,
    local_id: String,
) -> Result<PromiseRaw<'env, ()>> {
    let engine = engine(lifetime)?;
    env.spawn_future(async move { engine.discard_send(&local_id).await.map_err(error) })
}
