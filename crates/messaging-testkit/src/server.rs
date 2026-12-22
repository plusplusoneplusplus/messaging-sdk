use axum::{body::Body, http, Router};
use http_body_util::BodyExt;
use std::net::SocketAddr;
use tokio::task::JoinHandle;
use tower::ServiceExt;

/// A mock server on a free loopback port. Dropping it stops the server.
pub struct Loopback {
    address: SocketAddr,
    task: JoinHandle<()>,
}

impl Loopback {
    /// The address comes first, for routers whose answers contain their URL.
    pub async fn start(router: impl FnOnce(SocketAddr) -> Router) -> Self {
        let listener =
            tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind a loopback port");
        let address = listener.local_addr().expect("a bound listener has an address");
        let router = router(address);
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        Self { address, task }
    }
    pub fn address(&self) -> SocketAddr {
        self.address
    }
    /// `http://127.0.0.1:<port>`, no trailing slash.
    pub fn url(&self) -> String {
        format!("http://{}", self.address)
    }
}

impl Drop for Loopback {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Answers requests from a router without a socket, for clients with their own
/// transport trait. WebSocket routes need [`Loopback`].
#[derive(Clone)]
pub struct InProcess(Router);

impl InProcess {
    pub fn new(router: Router) -> Self {
        Self(router)
    }
    /// `None` means the answer was lost ([`Fault::LostResponse`](crate::Fault)):
    /// the transport reports a network error, as it would for a dropped connection.
    pub async fn call(&self, request: http::Request<Vec<u8>>) -> Option<http::Response<Vec<u8>>> {
        let request = request.map(Body::from);
        let Ok(response) = self.0.clone().oneshot(request).await;
        let (parts, body) = response.into_parts();
        let bytes = body.collect().await.ok()?.to_bytes();
        Some(http::Response::from_parts(parts, bytes.to_vec()))
    }
}
