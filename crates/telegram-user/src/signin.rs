//! Signing in: phone number, the code Telegram sends, and the password of
//! accounts that have one.

use crate::api::{describe, Api};
use crate::session::{start, Device, TelegramSession};
use grammers_crypto::two_factor_auth::{calculate_2fa, check_p_and_g};
use grammers_mtsender::InvocationError;
use grammers_tl_types::enums::auth::{Authorization, SentCode, SentCodeType};
use grammers_tl_types::enums::PasswordKdfAlgo;
use grammers_tl_types::{self as tl, functions};
use messaging_core::{ErrorCode, MessagingError, Result};
use messaging_http::Effect;

/// `api_id` and `api_hash` name the app; anyone gets a pair for their phone
/// number at my.telegram.org. No `Debug`.
pub struct SignInOptions {
    pub api_id: i32,
    pub api_hash: String,
    /// With the country code, such as `+44...`.
    pub phone: String,
    pub device: Device,
    /// A mock server's address, from `mock::MockServer::address`.
    pub mock: Option<String>,
}

/// Where the person finds the code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodeSent {
    /// A message in a Telegram app they are signed in to.
    App,
    Sms,
    Call,
    Email,
}

/// No `Debug`: a finished sign-in holds the session.
pub enum SignInStep {
    /// The account has a password. The hint is the person's own.
    Password {
        hint: Option<String>,
    },
    Done(TelegramSession),
}

/// A sign-in under way. Dropping it gives it up.
pub struct SignIn {
    api: Api,
    phone: String,
    code_hash: String,
    ports: Vec<u16>,
    sent: CodeSent,
}

fn failed(code: ErrorCode) -> MessagingError {
    MessagingError::new(code)
}

fn read(error: InvocationError) -> MessagingError {
    describe(&error, Effect::Read)
}

/// The data centre an answer sends the account to.
fn moved(error: &InvocationError) -> Option<i32> {
    match error {
        InvocationError::Rpc(rpc) if rpc.code == 303 => rpc.value.map(|dc| dc as i32),
        _ => None,
    }
}

impl SignIn {
    /// Asks Telegram to send a code. `Invalid` means the phone number,
    /// `Configuration` the app's id or hash.
    pub async fn start(options: SignInOptions) -> Result<Self> {
        let SignInOptions { api_id, api_hash, phone, device, mock } = options;
        let data = match &mock {
            Some(address) => TelegramSession::from_secret(address)?.data()?,
            None => start(&[], None),
        };
        let ports = match &mock {
            Some(address) => TelegramSession::from_secret(address)?.ports().to_vec(),
            None => vec![],
        };
        let api = Api::new(api_id, data, &device);
        let request = functions::auth::SendCode {
            phone_number: phone.clone(),
            api_id,
            api_hash,
            settings: tl::types::CodeSettings {
                allow_flashcall: false,
                current_number: false,
                allow_app_hash: false,
                allow_missed_call: false,
                allow_firebase: false,
                unknown_number: false,
                logout_tokens: None,
                token: None,
                app_sandbox: None,
            }
            .into(),
        };
        let mut answer = api.raw(&request).await;
        if let Some(dc) = answer.as_ref().err().and_then(moved) {
            api.move_to(dc).await?;
            answer = api.raw(&request).await;
        }
        let code = match answer {
            Ok(SentCode::Code(code)) => code,
            Ok(_) => return Err(failed(ErrorCode::Unsupported)),
            Err(error) if error.is("PHONE_NUMBER_*") => return Err(failed(ErrorCode::Invalid)),
            Err(error) if error.is("API_ID_*") => return Err(failed(ErrorCode::Configuration)),
            Err(error) => return Err(read(error)),
        };
        let sent = match code.r#type {
            SentCodeType::App(_) => CodeSent::App,
            SentCodeType::Sms(_)
            | SentCodeType::SmsWord(_)
            | SentCodeType::SmsPhrase(_)
            | SentCodeType::FragmentSms(_)
            | SentCodeType::FirebaseSms(_) => CodeSent::Sms,
            SentCodeType::EmailCode(_) => CodeSent::Email,
            SentCodeType::SetUpEmailRequired(_) => return Err(failed(ErrorCode::Unsupported)),
            _ => CodeSent::Call,
        };
        Ok(Self { api, phone, code_hash: code.phone_code_hash, ports, sent })
    }

    pub fn code_sent(&self) -> CodeSent {
        self.sent
    }

    /// `Invalid` is a wrong code, which can be tried again, `Timeout` one
    /// that is too old, and `NotFound` a number without a Telegram account.
    pub async fn code(&self, code: &str) -> Result<SignInStep> {
        let request = functions::auth::SignIn {
            phone_number: self.phone.clone(),
            phone_code_hash: self.code_hash.clone(),
            phone_code: Some(code.trim().into()),
            email_verification: None,
        };
        match self.api.raw(&request).await {
            Ok(answer) => self.finish(answer),
            Err(error) if error.is("SESSION_PASSWORD_NEEDED") => {
                let hint = self.password_settings().await?.hint;
                Ok(SignInStep::Password { hint })
            }
            Err(error) if error.is("PHONE_CODE_EXPIRED") => Err(failed(ErrorCode::Timeout)),
            Err(error) if error.is("PHONE_CODE_*") => Err(failed(ErrorCode::Invalid)),
            Err(error) => Err(read(error)),
        }
    }

    /// The password never leaves this machine; Telegram gets a proof of it.
    /// `Invalid` is a wrong one.
    pub async fn password(&self, password: &str) -> Result<SignInStep> {
        let settings = self.password_settings().await?;
        let protocol = || failed(ErrorCode::Protocol);
        let (Some(PasswordKdfAlgo::Sha256Sha256Pbkdf2Hmacsha512iter100000Sha256ModPow(algo)), id) =
            (settings.current_algo, settings.srp_id)
        else {
            return Err(failed(ErrorCode::Unsupported));
        };
        let (srp_id, srp_b) = (id.ok_or_else(protocol)?, settings.srp_b.ok_or_else(protocol)?);
        let password = password.to_owned();
        // A second of arithmetic.
        let proof = tokio::task::spawn_blocking(move || {
            if !(2..=7).contains(&algo.g) || srp_b.len() > 256 || !check_p_and_g(&algo.p, &algo.g) {
                return Err(protocol());
            }
            let mut secret = vec![0; 256];
            getrandom::fill(&mut secret).map_err(|_| failed(ErrorCode::Protocol))?;
            let (salt1, salt2, p, g) = (&algo.salt1, &algo.salt2, &algo.p, &algo.g);
            Ok(calculate_2fa(salt1, salt2, p, g, srp_b, secret, password))
        });
        let (m1, a) = proof.await.map_err(|_| failed(ErrorCode::Protocol))??;
        let request = functions::auth::CheckPassword {
            password: tl::types::InputCheckPasswordSrp { srp_id, a: a.to_vec(), m1: m1.to_vec() }
                .into(),
        };
        match self.api.raw(&request).await {
            Ok(answer) => self.finish(answer),
            Err(error) if error.is("PASSWORD_HASH_INVALID") => Err(failed(ErrorCode::Invalid)),
            Err(error) => Err(read(error)),
        }
    }

    async fn password_settings(&self) -> Result<tl::types::account::Password> {
        let tl::enums::account::Password::Password(settings) =
            self.api.read(&functions::account::GetPassword {}).await?;
        Ok(settings)
    }

    fn finish(&self, answer: Authorization) -> Result<SignInStep> {
        match answer {
            Authorization::Authorization(_) => Ok(SignInStep::Done(self.api.export(&self.ports)?)),
            Authorization::SignUpRequired(_) => Err(failed(ErrorCode::NotFound)),
        }
    }
}
