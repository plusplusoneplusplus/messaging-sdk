//! The mock server plumbing: loopback, in-process, request log and faults.
use axum::{routing::post, Router};
use messaging_core::Delivery;
use messaging_http::{client, execute, Effect};
use messaging_testkit::{Controls, Fault, InProcess, Loopback, Seen};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

fn counting(controls: &Controls) -> (Router, Arc<AtomicUsize>) {
    let done = Arc::new(AtomicUsize::new(0));
    let counter = done.clone();
    let router = Router::new().route(
        "/send",
        post(move || async move { counter.fetch_add(1, Ordering::SeqCst).to_string() }),
    );
    (controls.wrap(router), done)
}

#[tokio::test]
async fn faults_apply_once_and_a_lost_answer_still_does_the_work() {
    let controls = Controls::default();
    let (router, done) = counting(&controls);
    let server = Loopback::start(|_| router).await;
    let http = client(Duration::from_secs(5)).unwrap();
    let url = format!("{}/send?token=secret", server.url());
    controls.fail_next("POST", "/send", Fault::status(429, "slow").header("retry-after", "3"));
    controls.fail_next("POST", "/send", Fault::LostResponse);

    let limited = execute(http.post(&url), Effect::Write, 100).await.unwrap();
    assert_eq!((limited.status, limited.retry_after()), (429, Some(Duration::from_secs(3))));
    assert_eq!(done.load(Ordering::SeqCst), 0);
    let lost = execute(http.post(&url), Effect::Write, 100).await.err().unwrap();
    assert_eq!((lost.delivery, done.load(Ordering::SeqCst)), (Delivery::Unknown, 1));
    assert_eq!(execute(http.post(&url), Effect::Write, 100).await.unwrap().body, b"1");

    assert_eq!(controls.count("POST", "/send"), 3);
    let seen = Seen { method: "POST".into(), path: "/send".into() };
    assert_eq!(controls.requests()[0], seen, "the log leaves out the query");
}

#[tokio::test]
async fn the_same_router_answers_without_a_socket() {
    let controls = Controls::default();
    let (router, done) = counting(&controls);
    let server = InProcess::new(router);
    let request =
        || axum::http::Request::builder().method("POST").uri("/send").body(vec![]).unwrap();
    assert_eq!(server.call(request()).await.unwrap().body(), b"0");
    controls.fail_next("POST", "/send", Fault::LostResponse);
    assert!(server.call(request()).await.is_none());
    assert_eq!(done.load(Ordering::SeqCst), 2);
}
