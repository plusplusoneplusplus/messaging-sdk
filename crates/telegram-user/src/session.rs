//! What a signed-in account keeps between runs.

use base64::{engine::general_purpose::STANDARD as BASE64, Engine};
use grammers_session::types::DcOption;
use grammers_session::SessionData;
use messaging_core::{ErrorCode, MessagingError, Result};
use serde::{Deserialize, Serialize};
use std::net::{Ipv4Addr, SocketAddrV4};

/// How the account's list of devices names this app.
#[derive(Clone, Debug)]
pub struct Device {
    pub name: String,
    pub app_version: String,
}

/// A signed-in account. Whoever holds it can read and write as the person,
/// so it belongs in the system's secret store: no `Debug`.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TelegramSession {
    pub(crate) api_id: i32,
    /// The data centre that holds the account.
    pub(crate) dc: i32,
    /// Base64 of the 256-byte key shared with it.
    key: String,
    /// Loopback ports of a mock server, one per data centre.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    ports: Vec<u16>,
}

fn unreadable() -> MessagingError {
    MessagingError::new(ErrorCode::Configuration)
}

impl TelegramSession {
    pub(crate) fn new(api_id: i32, dc: i32, key: &[u8; 256], ports: Vec<u16>) -> Self {
        Self { api_id, dc, key: BASE64.encode(key), ports }
    }

    /// The text to keep, below the 2,560 bytes Windows allows a secret.
    pub fn to_secret(&self) -> String {
        serde_json::to_string(self).expect("a session is plain data")
    }

    pub fn from_secret(secret: &str) -> Result<Self> {
        let session: Self = serde_json::from_str(secret).map_err(|_| unreadable())?;
        session.key()?;
        Ok(session)
    }

    fn key(&self) -> Result<[u8; 256]> {
        let key = BASE64.decode(&self.key).map_err(|_| unreadable())?;
        key.try_into().map_err(|_| unreadable())
    }

    pub(crate) fn data(&self) -> Result<SessionData> {
        let key = self.key()?;
        let mut data = start(&self.ports, Some(key));
        data.home_dc = self.dc;
        data.dc_options.get_mut(&self.dc).ok_or_else(unreadable)?.auth_key = Some(key);
        Ok(data)
    }

    pub(crate) fn ports(&self) -> &[u16] {
        &self.ports
    }
}

/// Telegram's data centres, or a mock server's. A mock can't prove that it is
/// Telegram, which making a new key takes, so its key is agreed beforehand.
pub(crate) fn start(ports: &[u16], mock_key: Option<[u8; 256]>) -> SessionData {
    let mut data = SessionData::default();
    if !ports.is_empty() {
        data.home_dc = 1;
        data.dc_options.clear();
        for (id, port) in (1..).zip(ports) {
            let ipv4 = SocketAddrV4::new(Ipv4Addr::LOCALHOST, *port);
            let ipv6 = std::net::SocketAddrV6::new(ipv4.ip().to_ipv6_mapped(), *port, 0, 0);
            data.dc_options.insert(id, DcOption { id, ipv4, ipv6, auth_key: mock_key });
        }
    }
    data
}
