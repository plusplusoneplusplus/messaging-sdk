use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Answers one connection with `reply` and closes it.
async fn once(reply: &'static str) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut buffer = [0; 4096];
        let _ = stream.read(&mut buffer).await;
        let _ = stream.write_all(reply.as_bytes()).await;
    });
    url
}

async fn post(url: &str, max: usize) -> Result<Response> {
    execute(client(Duration::from_secs(5)).unwrap().post(url), Effect::Write, max).await
}

#[test]
fn plain_http_is_for_loopback_only() {
    for good in ["https://slack.com/api/", "wss://gateway.discord.gg", "http://127.0.0.1:9"] {
        assert!(check_url(good).is_ok(), "{good}");
    }
    for bad in [
        "http://slack.com",
        "ws://10.0.0.1",
        "http://localhost.example.com",
        "http://127.0.0.1.example.com",
        "https://user:secret@slack.com",
        "file:///etc/passwd",
        "nonsense",
    ] {
        assert_eq!(check_url(bad).unwrap_err().code, ErrorCode::Configuration, "{bad}");
    }
    assert_eq!(
        Endpoint::new("https://slack.com/api/").unwrap().join("/x"),
        "https://slack.com/api/x"
    );
}

#[test]
fn segments_cannot_leave_their_place_in_the_path() {
    assert_eq!(segment("../a b?c#d"), "..%2Fa%20b%3Fc%23d");
    assert_eq!(segment("👍"), "%F0%9F%91%8D");
}

#[tokio::test]
async fn a_write_with_no_answer_is_unknown_and_a_refused_connection_is_not() {
    let url = once("").await;
    let error = post(&url, 10).await.err().unwrap();
    assert_eq!((error.code, error.delivery), (ErrorCode::Network, Delivery::Unknown));
    // The listener is gone now, so nothing can be sent.
    let error = post(&url, 10).await.err().unwrap();
    assert_eq!((error.code, error.delivery), (ErrorCode::Network, Delivery::NotAttempted));
}

#[tokio::test]
async fn a_cut_answer_to_a_write_is_unknown() {
    let url = once("HTTP/1.1 200 OK\r\ncontent-length: 50\r\n\r\npart").await;
    assert_eq!(post(&url, 100).await.err().unwrap().delivery, Delivery::Unknown);
}

#[tokio::test]
async fn bodies_are_bounded_and_redirects_are_not_followed() {
    let url = once("HTTP/1.1 200 OK\r\ncontent-length: 20\r\n\r\n01234567890123456789").await;
    assert_eq!(post(&url, 10).await.err().unwrap().code, ErrorCode::SizeLimit);
    let url =
        once("HTTP/1.1 302 Found\r\nlocation: http://127.0.0.1:1\r\ncontent-length: 0\r\n\r\n")
            .await;
    assert_eq!(post(&url, 10).await.unwrap().status, 302);
}

#[test]
fn statuses_keep_delivery_and_retry_hints() {
    let limited = status_error(429, Effect::Write, Some(Duration::from_millis(1500)));
    assert_eq!(limited.delivery, Delivery::Rejected);
    assert!(limited.retryable);
    assert_eq!(limited.retry_after_ms, Some(1500));
    let broken = status_error(502, Effect::Write, None);
    assert_eq!((broken.delivery, broken.retryable), (Delivery::Unknown, false));
    assert_eq!(status_error(502, Effect::Read, None).delivery, Delivery::NotAttempted);
}

#[test]
fn backoff_grows_to_a_minute_and_resets() {
    let mut backoff = Backoff::default();
    assert!(backoff.next_delay() <= Duration::from_secs(1));
    let last = (0..100).map(|_| backoff.next_delay()).last().unwrap();
    assert!(last >= Duration::from_secs(30) && last <= Duration::from_secs(60));
    backoff.reset();
    assert!(backoff.next_delay() <= Duration::from_secs(1));
}

#[test]
fn routes_take_values_as_single_segments() {
    let path = route("/rooms/{room}/send/{id}", &["!a/b:c", "1?x"]);
    assert_eq!(path, "/rooms/%21a%2Fb%3Ac/send/1%3Fx");
}
