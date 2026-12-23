//! What Telegram has and Slack has not: mutes of its own and a sign-in to end.
use messaging_core::{ConversationId, ErrorCode};
use messaging_session::{ChatSession, SessionEvent, SessionOptions};
use messaging_store::MemoryStore;
use std::sync::Arc;
use std::time::Duration;
use telegram_user::mock::MockServer;
use telegram_user::{Device, TelegramUserClient};
use tokio::sync::mpsc;

#[tokio::test]
async fn the_apps_mute_wins_over_the_networks() {
    let server = MockServer::start().await;
    let telegram = server.controller();
    // Quiet by the app, by Telegram, by neither, and by Telegram alone.
    for (id, name, muted) in
        [(1, "App", false), (2, "Net", true), (3, "Not", false), (4, "Un", true)]
    {
        telegram.add_user(id, name);
        telegram.post(&format!("u{id}"), id, "old");
        telegram.arrange(&format!("u{id}"), false, false, muted);
    }
    let device = Device { name: "Test".into(), app_version: "1".into() };
    let client = TelegramUserClient::connect(&server.session(), &device).await.unwrap();
    let mutes = [("u1".into(), true), ("u4".into(), false)].into();
    let options = SessionOptions { mutes, ..SessionOptions::default() };
    let (sender, mut events) = mpsc::unbounded_channel();
    let sink = move |event| drop(sender.send(event));
    let session =
        ChatSession::start(Arc::new(client), Arc::new(MemoryStore::new()), options, sink).unwrap();
    let mut until = async |wanted: fn(&SessionEvent) -> bool| -> SessionEvent {
        let found = async {
            loop {
                let event = events.recv().await.expect("events");
                if wanted(&event) {
                    return event;
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(20), found).await.expect("the event in time")
    };
    until(|e| matches!(e, SessionEvent::Refreshed)).await;
    let muted = |chats: Vec<messaging_core::Conversation>| {
        let mut all: Vec<(ConversationId, _)> =
            chats.into_iter().map(|c| (c.id, c.muted.unwrap())).collect();
        all.sort_by(|a, b| a.0.as_str().cmp(b.0.as_str()));
        all.into_iter().map(|(_, muted)| muted).collect::<Vec<_>>()
    };
    assert_eq!(muted(session.chats().await.unwrap()), [true, true, false, false]);
    let mut heard = vec![];
    for id in 1..=4 {
        telegram.post(&format!("u{id}"), id, "new");
    }
    while heard.len() < 2 {
        let event = until(|e| matches!(e, SessionEvent::Notify { .. })).await;
        let SessionEvent::Notify { notification, .. } = event else { unreachable!() };
        heard.push(notification.conversation.to_string());
    }
    assert_eq!(heard, ["u3", "u4"]);
    session.set_muted(&"u2".into(), false);
    telegram.post("u2", 2, "now heard");
    until(|e| matches!(e, SessionEvent::Notify { .. })).await;
    session.sign_out().await.unwrap();
    assert!(!telegram.is_signed_in());
    let error = session.sign_out().await.unwrap_err();
    assert_eq!(error.code, ErrorCode::Authentication);
}
