//! Signing in to a personal Telegram account from JavaScript.

use crate::store::error;
use messaging_core::{ErrorCode, MessagingError};
use napi::{bindgen_prelude::PromiseRaw, Env, Result};
use napi_derive::napi;
use std::sync::{Arc, Mutex};
use telegram_user::{CodeSent, Device, SignIn, SignInOptions, SignInStep};

/// How the account's list of devices names this app.
#[napi(object, object_to_js = false)]
pub struct TelegramDevice {
    pub name: String,
    pub app_version: String,
}

impl From<TelegramDevice> for Device {
    fn from(device: TelegramDevice) -> Self {
        Self { name: device.name, app_version: device.app_version }
    }
}

/// Never log this.
#[napi(object, object_to_js = false)]
pub struct TelegramSignInOptions {
    /// Names the app, with `apiHash`: from my.telegram.org.
    pub api_id: i32,
    pub api_hash: String,
    /// With the country code, such as `+44...`.
    pub phone: String,
    pub device: TelegramDevice,
    /// A mock server's `address`.
    pub mock_address: Option<String>,
}

/// Never log this.
#[napi(object, object_from_js = false)]
pub struct TelegramSignInStep {
    /// The finished sign-in, which reads and writes as the person: keep it in
    /// the system's secret store. Missing while the account's password is.
    pub session: Option<String>,
    /// The person's own hint for the password.
    pub password_hint: Option<String>,
}

impl From<SignInStep> for TelegramSignInStep {
    fn from(step: SignInStep) -> Self {
        match step {
            SignInStep::Password { hint } => Self { session: None, password_hint: hint },
            SignInStep::Done(session) => {
                Self { session: Some(session.to_secret()), password_hint: None }
            }
        }
    }
}

#[napi]
pub struct NativeTelegramSignIn {
    sign_in: Mutex<Option<Arc<SignIn>>>,
    sent: CodeSent,
}

#[napi]
impl NativeTelegramSignIn {
    #[napi]
    pub fn start<'env>(
        env: &'env Env,
        options: TelegramSignInOptions,
    ) -> Result<PromiseRaw<'env, NativeTelegramSignIn>> {
        let options = SignInOptions {
            api_id: options.api_id,
            api_hash: options.api_hash,
            phone: options.phone,
            device: options.device.into(),
            mock: options.mock_address,
        };
        env.spawn_future(async move {
            let sign_in = SignIn::start(options).await.map_err(error)?;
            let sent = sign_in.code_sent();
            Ok(Self { sign_in: Mutex::new(Some(Arc::new(sign_in))), sent })
        })
    }

    /// Where the code went.
    #[napi(getter, ts_return_type = "'app' | 'sms' | 'call' | 'email'")]
    pub fn code_sent(&self) -> &'static str {
        match self.sent {
            CodeSent::App => "app",
            CodeSent::Sms => "sms",
            CodeSent::Call => "call",
            CodeSent::Email => "email",
        }
    }

    #[napi]
    pub fn code<'env>(
        &self,
        env: &'env Env,
        code: String,
    ) -> Result<PromiseRaw<'env, TelegramSignInStep>> {
        let sign_in = self.current()?;
        env.spawn_future(async move { Ok(sign_in.code(&code).await.map_err(error)?.into()) })
    }

    #[napi]
    pub fn password<'env>(
        &self,
        env: &'env Env,
        password: String,
    ) -> Result<PromiseRaw<'env, TelegramSignInStep>> {
        let sign_in = self.current()?;
        env.spawn_future(
            async move { Ok(sign_in.password(&password).await.map_err(error)?.into()) },
        )
    }

    /// Gives the sign-in up. Idempotent.
    #[napi]
    pub fn close(&self) {
        self.sign_in.lock().unwrap_or_else(|e| e.into_inner()).take();
    }

    fn current(&self) -> Result<Arc<SignIn>> {
        let sign_in = self.sign_in.lock().unwrap_or_else(|e| e.into_inner()).clone();
        sign_in.ok_or_else(|| error(MessagingError::new(ErrorCode::Closed)))
    }
}
