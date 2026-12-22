use crate::check_url;
use futures_util::{SinkExt, StreamExt};
use messaging_core::{ErrorCode, MessagingError, Result};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_tungstenite::{
    tungstenite::{protocol::WebSocketConfig, Message},
    Connector, MaybeTlsStream, WebSocketStream,
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;

/// What arrived on a [`Socket`].
#[derive(Debug, PartialEq, Eq)]
pub enum Frame {
    Text(String),
    /// A ping or pong: the connection is alive.
    Alive,
    /// The server closed the connection, with its close code if it gave one.
    Closed(Option<u16>),
}

/// A client WebSocket carrying text frames.
pub struct Socket(WebSocketStream<MaybeTlsStream<TcpStream>>);

/// Opens a WebSocket: `wss`, or `ws` on loopback.
pub async fn connect(url: &str) -> Result<Socket> {
    let url = check_url(url)?;
    let configuration = |_| MessagingError::new(ErrorCode::Configuration);
    let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(configuration)?
        .with_root_certificates(roots)
        .with_no_client_auth();
    let limits = WebSocketConfig::default()
        .max_message_size(Some(MAX_FRAME_BYTES))
        .max_frame_size(Some(MAX_FRAME_BYTES));
    let connecting = tokio_tungstenite::connect_async_tls_with_config(
        url.as_str(),
        Some(limits),
        false,
        Some(Connector::Rustls(Arc::new(tls))),
    );
    let (socket, _) = tokio::time::timeout(CONNECT_TIMEOUT, connecting)
        .await
        .map_err(|_| MessagingError::new(ErrorCode::Timeout))?
        .map_err(|_| MessagingError::new(ErrorCode::Network))?;
    Ok(Socket(socket))
}

impl Socket {
    /// The next frame. A broken connection reads as `Closed(None)`.
    pub async fn next(&mut self) -> Frame {
        match self.0.next().await {
            Some(Ok(Message::Text(text))) => Frame::Text(text.as_str().to_owned()),
            Some(Ok(Message::Close(frame))) => Frame::Closed(frame.map(|f| f.code.into())),
            Some(Ok(_)) => Frame::Alive,
            Some(Err(_)) | None => Frame::Closed(None),
        }
    }
    pub async fn send(&mut self, text: String) -> Result<()> {
        self.0.send(Message::text(text)).await.map_err(|_| MessagingError::new(ErrorCode::Network))
    }
    /// Asks the server for a pong, to notice a dead connection.
    pub async fn ping(&mut self) -> Result<()> {
        self.0
            .send(Message::Ping(Default::default()))
            .await
            .map_err(|_| MessagingError::new(ErrorCode::Network))
    }
    pub async fn close(mut self) {
        let _ = tokio::time::timeout(Duration::from_secs(1), self.0.close(None)).await;
    }
}
