//! Live events end to end: TeamsMessagingClient::events against the mock
//! Teams service's Trouter connection.
use async_trait::async_trait;
use messaging_core::{Draft, Event, EventStream, MessagingClient, ReconcileReason};
use std::{
    sync::Arc,
    time::{Duration, SystemTime},
};
use teams::{
    auth::{AccessToken, Audience, TokenProvider},
    client_adapter::encode,
    mock::{MockChatKind, MockController, MockTeamsServer},
    *,
};

const ME: &str = "00000000-0000-0000-0000-000000000002";
const ANN: &str = "00000000-0000-0000-0000-0000000000aa";

struct Tokens;
#[async_trait]
impl TokenProvider for Tokens {
    async fn acquire(&self, account: &Account, audience: Audience, _: bool) -> Result<AccessToken> {
        Ok(AccessToken {
            account: account.clone(),
            audience,
            expires_at: SystemTime::now() + Duration::from_secs(3600),
            secret: "synthetic-token".to_owned(),
        })
    }
}

fn setup() -> (TeamsMessagingClient, MockController) {
    let server = MockTeamsServer::new(ME, "Me Self");
    let control = server.controller();
    control.add_user(ANN, "Ann Lee");
    let teams = TeamsClient::builder(Arc::new(Tokens))
        .transport(Arc::new(server.clone()))
        .notification_connector(Arc::new(server))
        .ic3_region(ic3::Region::Americas)
        .build()
        .unwrap();
    let session = teams.session(Account::new(
        TenantId::new("00000000-0000-0000-0000-000000000001").unwrap(),
        UserId::new(ME).unwrap(),
    ));
    (
        TeamsMessagingClient::new(session, Backend::Ic3, 64),
        control,
    )
}

fn id(chat: &str) -> messaging_core::ConversationId {
    encode(&Conversation::Chat(ChatId::new(chat).unwrap()))
}

async fn next(events: &mut EventStream) -> Event {
    tokio::time::timeout(Duration::from_secs(10), events.next())
        .await
        .expect("an event within 10 s")
        .expect("stream open")
}

async fn reconcile(events: &mut EventStream) -> ReconcileReason {
    match next(events).await {
        Event::Reconcile(reason) => reason,
        _ => panic!("expected a reconcile"),
    }
}

/// Start the stream and wait until the mock delivers to it.
async fn live(client: &TeamsMessagingClient) -> EventStream {
    let mut events = client.events().unwrap();
    assert_eq!(reconcile(&mut events).await, ReconcileReason::Startup);
    assert_eq!(reconcile(&mut events).await, ReconcileReason::Reconnected);
    events
}

fn text(message: &messaging_core::Message) -> String {
    message
        .body
        .text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[tokio::test]
async fn streams_messages_edits_deletes_typing_and_read_positions() {
    let (client, control) = setup();
    let chat = control.create_chat(MockChatKind::OneOnOne, None, &[ANN]);
    let mut events = live(&client).await;
    assert_eq!(control.connections(), 1);

    let hello = control.post_as(ANN, &chat, "<p>hello there</p>");
    let Event::MessageAdded(message) = next(&mut events).await else {
        panic!("expected a new message");
    };
    assert_eq!(message.id.as_str(), hello);
    assert_eq!(message.conversation, id(&chat));
    assert_eq!(message.author_name.as_deref(), Some("Ann Lee"));
    assert_eq!(text(&message), "hello there");

    control.edit_as(ANN, &chat, &hello, "<p>hello again</p>");
    let Event::MessageEdited(message) = next(&mut events).await else {
        panic!("expected an edit");
    };
    assert_eq!(text(&message), "hello again");

    control.typing_as(ANN, &chat);
    assert!(matches!(next(&mut events).await,
        Event::Typing { conversation, user } if conversation == id(&chat) && user.as_str() == ANN));

    control.delete_as(ANN, &chat, &hello);
    assert!(matches!(next(&mut events).await,
        Event::MessageDeleted { conversation, message } if conversation == id(&chat) && message.as_str() == hello));

    // The account's own writes come back too, as on another device.
    let mine = client
        .send(&id(&chat), Draft::text("on my way"))
        .await
        .unwrap();
    let Event::MessageAdded(message) = next(&mut events).await else {
        panic!("expected my message");
    };
    assert_eq!(message.id, mine);

    client.mark_read(&id(&chat), &mine).await.unwrap();
    assert!(matches!(next(&mut events).await,
        Event::Read { up_to, user, .. } if up_to == mine && user.as_str() == ME));
    let later = control.post_as(ANN, &chat, "<p>one more</p>");
    let _ = next(&mut events).await;
    control.read_elsewhere(&chat, &later);
    assert!(matches!(next(&mut events).await,
        Event::Read { up_to, .. } if up_to.as_str() == later));
}

#[tokio::test]
async fn a_dropped_connection_reconnects_and_asks_for_a_resync() {
    let (client, control) = setup();
    let chat = control.create_chat(MockChatKind::Group, Some("Plans"), &[ANN]);
    let mut events = live(&client).await;

    // Refused twice, then back: one disconnect, one reconnect.
    control.refuse_connections(2);
    control.drop_connections();
    let missed = control.post_as(ANN, &chat, "<p>while you were away</p>");
    assert_eq!(reconcile(&mut events).await, ReconcileReason::Disconnected);
    let mut reasons = vec![];
    loop {
        let reason = reconcile(&mut events).await;
        reasons.push(reason);
        if reason == ReconcileReason::Reconnected {
            break;
        }
    }
    assert_eq!(
        reasons,
        [
            ReconcileReason::Disconnected,
            ReconcileReason::Disconnected,
            ReconcileReason::Reconnected
        ]
    );
    // The missed message was not pushed; the resync finds it in history.
    let history = client.messages(&id(&chat), None).await.unwrap();
    assert!(history.items.iter().any(|m| m.id.as_str() == missed));

    let after = control.post_as(ANN, &chat, "<p>back again</p>");
    let Event::MessageAdded(message) = next(&mut events).await else {
        panic!("live again after reconnecting");
    };
    assert_eq!(message.id.as_str(), after);

    control.lose_events();
    assert_eq!(reconcile(&mut events).await, ReconcileReason::Gap);
}

#[tokio::test]
async fn a_signed_out_account_is_not_registered_again() {
    let (client, control) = setup();
    let chat = control.create_chat(MockChatKind::Group, None, &[ANN]);
    let mut events = live(&client).await;
    control.sign_out();
    control.drop_connections();
    assert_eq!(reconcile(&mut events).await, ReconcileReason::Disconnected);
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(control.connections(), 0);
    control.post_as(ANN, &chat, "<p>unseen</p>");
    // Only further disconnects: no message, no reconnect.
    while let Ok(Some(event)) =
        tokio::time::timeout(Duration::from_millis(500), events.next()).await
    {
        assert!(matches!(
            event,
            Event::Reconcile(ReconcileReason::Disconnected)
        ));
    }
}
