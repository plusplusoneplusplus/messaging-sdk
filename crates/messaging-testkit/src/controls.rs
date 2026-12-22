use axum::{
    body::Body,
    extract::{Request, State},
    middleware::{from_fn_with_state, Next},
    response::Response,
    Router,
};
use std::sync::{Arc, Mutex, MutexGuard};

/// How the next matching request goes wrong.
#[derive(Clone, Debug)]
pub enum Fault {
    /// Answer with this and do nothing.
    Status { status: u16, headers: Vec<(String, String)>, body: String },
    /// Do the work, then drop the connection instead of answering.
    LostResponse,
}

impl Fault {
    pub fn status(status: u16, body: impl Into<String>) -> Self {
        Self::Status { status, headers: vec![], body: body.into() }
    }
    pub fn header(self, name: &str, value: &str) -> Self {
        match self {
            Self::Status { status, mut headers, body } => {
                headers.push((name.into(), value.into()));
                Self::Status { status, headers, body }
            }
            other => other,
        }
    }
}

/// One request a mock received. No query, headers or body: they can hold
/// tokens and message text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seen {
    pub method: String,
    pub path: String,
}

struct Planned {
    method: String,
    path: String,
    fault: Fault,
}

#[derive(Default)]
struct Inner {
    seen: Vec<Seen>,
    planned: Vec<Planned>,
}

/// Request log and fault injection for a mock's router. Clones share state.
#[derive(Clone, Default)]
pub struct Controls(Arc<Mutex<Inner>>);

impl Controls {
    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.0.lock().expect("mock controls")
    }
    /// Put the log and the planned faults in front of a router.
    pub fn wrap(&self, router: Router) -> Router {
        router.layer(from_fn_with_state(self.clone(), intercept))
    }
    /// The next `method` request whose path contains `path` gets `fault`.
    /// Planned faults are used once each, in order.
    pub fn fail_next(&self, method: &str, path: &str, fault: Fault) {
        self.inner().planned.push(Planned { method: method.into(), path: path.into(), fault });
    }
    pub fn requests(&self) -> Vec<Seen> {
        self.inner().seen.clone()
    }
    /// How many `method` requests had a path containing `path`.
    pub fn count(&self, method: &str, path: &str) -> usize {
        self.inner().seen.iter().filter(|s| s.method == method && s.path.contains(path)).count()
    }
    fn record(&self, method: &str, path: &str) -> Option<Fault> {
        let mut inner = self.inner();
        inner.seen.push(Seen { method: method.into(), path: path.into() });
        let index =
            inner.planned.iter().position(|p| p.method == method && path.contains(&p.path))?;
        Some(inner.planned.remove(index).fault)
    }
}

async fn intercept(State(controls): State<Controls>, request: Request, next: Next) -> Response {
    match controls.record(request.method().as_str(), request.uri().path()) {
        None => next.run(request).await,
        Some(Fault::Status { status, headers, body }) => {
            // Read the request first, as a real server would.
            let _ = http_body_util::BodyExt::collect(request.into_body()).await;
            let mut response = Response::builder().status(status);
            for (name, value) in headers {
                response = response.header(name, value);
            }
            response.body(Body::from(body)).expect("a planned fault is a valid response")
        }
        Some(Fault::LostResponse) => {
            next.run(request).await;
            // An error in the body makes the server cut the connection.
            Response::new(Body::from_stream(futures_util::stream::once(async {
                Err::<bytes::Bytes, _>(std::io::Error::other("lost response"))
            })))
        }
    }
}
