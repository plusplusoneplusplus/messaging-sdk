use napi::{bindgen_prelude::PromiseRaw, Env, Error, Result};
use napi_derive::napi;
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use teams::{ic3::Region, CancellationToken, ErrorCode, OperationContext, Session, TeamsClient};

fn error(value: teams::Error) -> Error {
    Error::from_reason(format!(
        "[teams-sdk:{:?}:{:?}:{}:{}] Teams operation failed.",
        value.code,
        value.delivery,
        value.status.map(|status| status.to_string()).unwrap_or_default(),
        value.retry_after.map(|delay| delay.as_millis().to_string()).unwrap_or_default(),
    ))
}

#[napi(object)]
pub struct TeamsIc3SessionOptions {
    pub region: String,
    pub timeout_ms: Option<u32>,
}

#[napi(object)]
pub struct TeamsIc3Account {
    pub tenant_id: String,
    pub user_id: String,
}

impl TeamsIc3SessionOptions {
    fn validate(&self) -> teams::Result<Region> {
        let invalid = || teams::Error::new(ErrorCode::Configuration);
        if !(100..=30_000).contains(&self.timeout_ms.unwrap_or(30_000)) {
            return Err(invalid());
        }
        match self.region.as_str() {
            "amer" => Ok(Region::Americas),
            "emea" => Ok(Region::EuropeMiddleEastAfrica),
            "apac" => Ok(Region::AsiaPacific),
            _ => Err(invalid()),
        }
    }
    fn timeout(&self) -> Duration {
        Duration::from_millis(self.timeout_ms.unwrap_or(30_000) as u64)
    }
}

#[derive(Default)]
struct Lifetime {
    started: AtomicBool,
    cancellation: CancellationToken,
    session: Mutex<Option<Session>>,
    requests: Mutex<std::collections::HashMap<u32, CancellationToken>>,
    watch: Mutex<Option<Arc<teams::live::LiveWatch>>>,
    engine: sync::EngineSlot,
    /// Set by `useMockServer`: every request and live event goes to it.
    mock: Mutex<Option<teams::mock::MockTeamsServer>>,
}

impl Lifetime {
    fn check(&self, ctx: &OperationContext) -> teams::Result<()> {
        if self.cancellation.is_cancelled() {
            return Err(teams::Error::new(ErrorCode::Closed));
        }
        if tokio::time::Instant::now() >= ctx.deadline {
            return Err(teams::Error::new(ErrorCode::Timeout));
        }
        Ok(())
    }

    fn begin(&self, timeout: Duration) -> teams::Result<OperationContext> {
        let mut ctx = OperationContext::with_timeout(timeout);
        ctx.cancellation = self.cancellation.clone();
        self.check(&ctx)?;
        if self.started.swap(true, Ordering::AcqRel) {
            return Err(teams::Error::new(ErrorCode::InvalidTarget));
        }
        Ok(ctx)
    }

    fn publish(&self, ctx: &OperationContext, session: Session) -> teams::Result<TeamsIc3Account> {
        let mut current = self.session.lock().map_err(|_| {
            session.close();
            teams::Error::new(ErrorCode::Closed)
        })?;
        if let Err(failure) = self.check(ctx) {
            session.close();
            return Err(failure);
        }
        let account = session.account();
        let result = TeamsIc3Account {
            tenant_id: account.tenant.as_str().to_owned(),
            user_id: account.user.as_str().to_owned(),
        };
        *current = Some(session);
        Ok(result)
    }

    pub(super) fn transport(&self) -> Option<Arc<dyn teams::http::HttpTransport>> {
        self.mock().map(|server| Arc::new(server) as Arc<dyn teams::http::HttpTransport>)
    }

    fn mock(&self) -> Option<teams::mock::MockTeamsServer> {
        self.mock.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn close(&self) {
        self.cancellation.cancel();
        for token in self.requests.lock().unwrap_or_else(|e| e.into_inner()).values() {
            token.cancel();
        }
        if let Some(session) = self.session.lock().unwrap_or_else(|e| e.into_inner()).take() {
            session.close();
        }
        // Drop the attached engine so its store handle (and file) can close.
        self.engine.lock().unwrap_or_else(|e| e.into_inner()).take();
    }
}

/// Account-pinned IC3 access; connection alone does not establish live authorization.
#[napi]
pub struct NativeTeamsIc3Session {
    options: TeamsIc3SessionOptions,
    region: Region,
    lifetime: Arc<Lifetime>,
    credentials: Mutex<Option<Arc<credentials::Provider>>>,
}

impl NativeTeamsIc3Session {
    fn credentials(&self) -> Result<Arc<credentials::Provider>> {
        self.credentials
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or_else(|| error(teams::Error::new(ErrorCode::Closed)))
    }
}

#[napi]
impl NativeTeamsIc3Session {
    #[napi(constructor)]
    pub fn new(
        options: TeamsIc3SessionOptions,
        credentials: napi::bindgen_prelude::Function<
            '_,
            credentials::TeamsIc3CredentialRequest,
            napi::bindgen_prelude::Promise<credentials::TeamsIc3Credential>,
        >,
    ) -> Result<Self> {
        Ok(Self {
            region: options.validate().map_err(error)?,
            options,
            lifetime: Arc::default(),
            credentials: Mutex::new(Some(Arc::new(credentials::Provider::new(credentials)?))),
        })
    }

    /// Pins trusted provider metadata without making a Teams request.
    #[napi]
    pub fn connect(&self, credential: credentials::TeamsIc3Credential) -> Result<TeamsIc3Account> {
        let ctx = self.lifetime.begin(self.options.timeout()).map_err(error)?;
        credential.expiry().map_err(error)?;
        let account = credential.account().map_err(error)?;
        let mut builder = TeamsClient::builder(self.credentials()?).ic3_region(self.region);
        if let Some(server) = self.lifetime.mock() {
            builder = builder
                .transport(Arc::new(server.clone()))
                .notification_connector(Arc::new(server));
        }
        let session = builder.build().map_err(error)?.session(account);
        self.lifetime.publish(&ctx, session).map_err(error)
    }

    /// Send every request to `server` and take live events from it instead
    /// of Teams. Call before `connect`.
    #[napi]
    pub fn use_mock_server(&self, server: &mock::NativeMockTeamsServer) -> Result<()> {
        if self.lifetime.started.load(Ordering::Acquire) {
            return Err(error(teams::Error::new(ErrorCode::InvalidTarget)));
        }
        *self.lifetime.mock.lock().unwrap_or_else(|e| e.into_inner()) = Some(server.server.clone());
        Ok(())
    }

    #[napi]
    pub fn dispose(&self) {
        self.lifetime.close();
        self.credentials.lock().unwrap_or_else(|e| e.into_inner()).take();
    }

    #[napi]
    pub fn request<'env>(
        &self,
        env: &'env Env,
        request_id: u32,
        request: operation::TeamsIc3Request,
        timeout_ms: Option<u32>,
    ) -> Result<PromiseRaw<'env, operation::TeamsIc3Result>> {
        operation::request(
            env,
            self.lifetime.clone(),
            self.credentials()?,
            self.region,
            timeout_ms.map(|ms| Duration::from_millis(ms as u64)).unwrap_or(self.options.timeout()),
            request_id,
            request,
        )
    }

    /// Stream live events (and notifications, with `options.notify`) to
    /// `on_event` until `unwatch`, `dispose` or a `stopped` event. One at a time.
    #[napi]
    pub fn watch(
        &self,
        options: watch::TeamsIc3WatchOptions,
        on_event: napi::bindgen_prelude::Function<'_, watch::TeamsIc3LiveEvent, ()>,
    ) -> Result<()> {
        self.credentials()?;
        watch::start(&self.lifetime, options, on_event)
    }

    #[napi]
    pub fn unwatch(&self) {
        watch::stop(&self.lifetime);
    }

    /// Change the notification policy of the running watch.
    #[napi]
    pub fn set_notify_policy(&self, policy: watch::TeamsIc3NotifyPolicy) -> Result<()> {
        let policy = policy.policy().map_err(error)?;
        match watch::current(&self.lifetime) {
            Some(watch) if watch.set_policy(policy) => Ok(()),
            _ => Err(error(teams::Error::new(ErrorCode::InvalidTarget))),
        }
    }

    /// Mute or unmute one chat's notifications in this app.
    #[napi]
    pub fn set_chat_muted(&self, chat_id: String, muted: bool) -> Result<()> {
        let chat = teams::ChatId::new(chat_id).map_err(error)?;
        match watch::current(&self.lifetime) {
            Some(watch) if watch.set_muted(&chat, muted) => Ok(()),
            _ => Err(error(teams::Error::new(ErrorCode::InvalidTarget))),
        }
    }

    /// The user opened a chat in this app: clear its notifications.
    #[napi]
    pub fn chat_viewed(&self, chat_id: String) -> Result<()> {
        let chat = teams::ChatId::new(chat_id).map_err(error)?;
        if let Some(watch) = watch::current(&self.lifetime) {
            watch.read(&chat);
        }
        Ok(())
    }

    /// Keep `store` in step with this account: live events from `watch` are
    /// applied to it, and the sync methods below fill it. Needs `connect`.
    #[napi]
    pub fn attach_store(
        &self,
        store: &crate::store::NativeMessageStore,
        options: Option<sync::TeamsIc3SyncOptions>,
    ) -> Result<crate::store::StoreAccount> {
        sync::attach(&self.lifetime, store, options.unwrap_or_default())
    }

    /// Refresh the chat list and the history of chats that changed.
    #[napi]
    pub fn sync_once<'env>(
        &self,
        env: &'env Env,
        request_id: u32,
    ) -> Result<PromiseRaw<'env, sync::TeamsIc3SyncReport>> {
        sync::sync_once(env, self.lifetime.clone(), request_id)
    }

    /// Read older history of one stored conversation, up to `pages` pages.
    #[napi]
    pub fn backfill<'env>(
        &self,
        env: &'env Env,
        request_id: u32,
        conversation_id: String,
        pages: u32,
    ) -> Result<PromiseRaw<'env, u32>> {
        sync::backfill(env, self.lifetime.clone(), request_id, conversation_id, pages)
    }

    /// Queue a text message for `flushOutbox`; stored before any network call.
    #[napi]
    pub fn queue_send<'env>(
        &self,
        env: &'env Env,
        conversation_id: String,
        text: String,
    ) -> Result<PromiseRaw<'env, crate::store::StoredOutboxItem>> {
        sync::queue_send(env, &self.lifetime, conversation_id, text)
    }

    /// Send what is queued, oldest first. Not cancellable once started.
    #[napi]
    pub fn flush_outbox<'env>(
        &self,
        env: &'env Env,
        request_id: u32,
    ) -> Result<PromiseRaw<'env, sync::TeamsIc3FlushReport>> {
        sync::flush(env, self.lifetime.clone(), request_id)
    }

    /// The user chose to send a failed or unknown item again.
    #[napi]
    pub fn retry_send<'env>(
        &self,
        env: &'env Env,
        local_id: String,
    ) -> Result<PromiseRaw<'env, ()>> {
        sync::retry(env, &self.lifetime, local_id)
    }

    /// The user dropped a queued item.
    #[napi]
    pub fn discard_send<'env>(
        &self,
        env: &'env Env,
        local_id: String,
    ) -> Result<PromiseRaw<'env, ()>> {
        sync::discard(env, &self.lifetime, local_id)
    }

    #[napi]
    pub fn cancel(&self, request_id: u32) {
        if let Some(token) =
            self.lifetime.requests.lock().unwrap_or_else(|e| e.into_inner()).get(&request_id)
        {
            token.cancel();
        }
    }
}

impl Drop for NativeTeamsIc3Session {
    fn drop(&mut self) {
        self.lifetime.close();
    }
}

#[cfg(test)]
mod tests;

mod reads;

mod credentials;

mod operation;

mod watch;

mod mock;
mod sync;
