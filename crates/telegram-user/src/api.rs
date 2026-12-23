//! Calls to Telegram's data centres, with what a failure means.

use crate::session::{Device, TelegramSession};
use grammers_mtsender::{
    ConnectionParams, InvocationError, NoRetries, SenderPool, SenderPoolHandle,
};
use grammers_session::storages::MemorySession;
use grammers_session::updates::UpdatesLike;
use grammers_session::{Session, SessionData};
use grammers_tl_types::{self as tl, functions, RemoteCall};
use messaging_core::{ErrorCode, MessagingError, Result};
use messaging_http::{lost, refused, Effect};
use std::collections::HashSet;
use std::io;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, Mutex};

const TIMEOUT: Duration = Duration::from_secs(60);

type Raw<T> = std::result::Result<T, InvocationError>;

pub(crate) struct Api {
    pub(crate) api_id: i32,
    handle: SenderPoolHandle,
    session: Arc<MemorySession>,
    /// Held by the one live stream.
    pub(crate) updates: Arc<Mutex<mpsc::Receiver<UpdatesLike>>>,
    /// Other data centres that know the account.
    visited: Mutex<HashSet<i32>>,
}

impl Api {
    /// Connects on the first call.
    pub(crate) fn new(api_id: i32, data: SessionData, device: &Device) -> Self {
        let session = Arc::new(MemorySession::from(data));
        let params = ConnectionParams {
            device_model: device.name.clone(),
            system_version: std::env::consts::OS.into(),
            app_version: device.app_version.clone(),
            system_lang_code: "en".into(),
            lang_code: "en".into(),
            // A repeated send could post twice; callers decide what to repeat.
            retry_policy: Box::new(NoRetries),
            updates_channel_capacity: 1000.try_into().expect("not zero"),
            ..Default::default()
        };
        let pool = SenderPool::with_configuration(session.clone(), api_id, params);
        // Ends when the last handle is dropped.
        tokio::spawn(pool.runner.run());
        Self {
            api_id,
            handle: pool.handle.thin,
            session,
            updates: Arc::new(Mutex::new(pool.updates)),
            visited: Mutex::default(),
        }
    }

    fn home(&self) -> Raw<i32> {
        self.session.home_dc_id().map_err(|error| InvocationError::Session(Box::new(error)))
    }

    async fn raw_in<R: RemoteCall>(&self, dc: i32, request: &R) -> Raw<R::Return> {
        match tokio::time::timeout(TIMEOUT, self.handle.invoke_in_dc(dc, request)).await {
            Ok(answer) => answer,
            Err(_) => Err(InvocationError::Io(io::ErrorKind::TimedOut.into())),
        }
    }

    /// One attempt, with Telegram's own error.
    pub(crate) async fn raw<R: RemoteCall>(&self, request: &R) -> Raw<R::Return> {
        self.raw_in(self.home()?, request).await
    }

    pub(crate) async fn read<R: RemoteCall>(&self, request: &R) -> Result<R::Return> {
        let answer = match self.raw(request).await {
            // The connection was gone, which shows only when it is used.
            Err(InvocationError::Io(e)) if e.kind() != io::ErrorKind::TimedOut => {
                self.raw(request).await
            }
            answer => answer,
        };
        answer.map_err(|error| describe(&error, Effect::Read))
    }

    pub(crate) async fn write<R: RemoteCall>(&self, request: &R) -> Result<R::Return> {
        self.raw(request).await.map_err(|error| describe(&error, Effect::Write))
    }

    /// Asks the data centre that holds a file, first telling it who asks.
    pub(crate) async fn read_in<R: RemoteCall>(&self, dc: i32, request: &R) -> Result<R::Return> {
        let read = |error: InvocationError| describe(&error, Effect::Read);
        if dc != self.home().map_err(read)? {
            let mut visited = self.visited.lock().await;
            if !visited.contains(&dc) {
                let export = functions::auth::ExportAuthorization { dc_id: dc };
                let tl::enums::auth::ExportedAuthorization::Authorization(pass) =
                    self.read(&export).await?;
                let import =
                    functions::auth::ImportAuthorization { id: pass.id, bytes: pass.bytes };
                self.raw_in(dc, &import).await.map_err(read)?;
                visited.insert(dc);
            }
        }
        self.raw_in(dc, request).await.map_err(read)
    }

    /// Makes `dc` the account's data centre, as Telegram asked.
    pub(crate) async fn move_to(&self, dc: i32) -> Result<()> {
        let from = self.home().map_err(|error| describe(&error, Effect::Read))?;
        self.handle.disconnect_from_dc(from);
        self.session.set_home_dc_id(dc).await.map_err(|_| MessagingError::new(ErrorCode::Storage))
    }

    /// The key this account is signed in with, to keep.
    pub(crate) fn export(&self, ports: &[u16]) -> Result<TelegramSession> {
        let failed = |_| MessagingError::new(ErrorCode::Storage);
        let dc = self.session.home_dc_id().map_err(failed)?;
        let key = self.session.dc_option(dc).map_err(failed)?.and_then(|option| option.auth_key);
        let key = key.ok_or_else(|| MessagingError::new(ErrorCode::Authentication))?;
        Ok(TelegramSession::new(self.api_id, dc, &key, ports.to_vec()))
    }
}

pub(crate) fn describe(error: &InvocationError, effect: Effect) -> MessagingError {
    let rpc = match error {
        InvocationError::Rpc(rpc) => rpc,
        InvocationError::Io(e) if e.kind() == io::ErrorKind::TimedOut => {
            return lost(ErrorCode::Timeout, effect)
        }
        InvocationError::Io(_) | InvocationError::Transport(_) => {
            return lost(ErrorCode::Network, effect)
        }
        InvocationError::Deserialize(_) => return lost(ErrorCode::Protocol, effect),
        _ => return lost(ErrorCode::Connection, effect),
    };
    let wait = rpc.value.map(|seconds| Duration::from_secs(seconds.into()));
    let code = match (rpc.code, rpc.name.as_str()) {
        (401, _) | (_, "AUTH_KEY_DUPLICATED") => ErrorCode::Authentication,
        (420, _) => return refused(ErrorCode::RateLimited, effect, wait),
        (_, "PEER_FLOOD") => ErrorCode::RateLimited,
        (403, _) | (_, "CHANNEL_PRIVATE" | "USER_BANNED_IN_CHANNEL" | "CHAT_RESTRICTED") => {
            ErrorCode::Permission
        }
        (_, name) if name.ends_with("_FORBIDDEN") || name.ends_with("ADMIN_REQUIRED") => {
            ErrorCode::Permission
        }
        (_, name) if name.ends_with("_TOO_LONG") || name.ends_with("_TOO_BIG") => {
            ErrorCode::SizeLimit
        }
        (
            400,
            "PEER_ID_INVALID" | "CHANNEL_INVALID" | "CHAT_ID_INVALID" | "USER_ID_INVALID"
            | "MESSAGE_ID_INVALID" | "MSG_ID_INVALID",
        ) => ErrorCode::NotFound,
        (400..=499, _) => ErrorCode::Rejected,
        _ => return lost(ErrorCode::Network, effect),
    };
    refused(code, effect, None)
}
