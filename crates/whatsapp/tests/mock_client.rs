//! WhatsAppClient end to end against the mock WhatsApp backend.
use messaging_core::{
    ConversationId, Draft, ErrorCode, Event, EventStream, Mention, MessageId, MessagingClient,
    OutboundAttachment, UserId,
};
use whatsapp::mock::{jid, MockOp, MockWhatsAppController, MockWhatsAppServer};
use whatsapp::{WhatsAppClient, WhatsAppError};

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nsynthetic";

async fn setup() -> (WhatsAppClient<MockWhatsAppServer>, MockWhatsAppController, EventStream) {
    let server = MockWhatsAppServer::new(&jid("15550000001"), "Me");
    let control = server.controller();
    control.add_contact(&jid("15550000002"), "Ana");
    control.add_contact(&jid("15550000003"), "Ben");
    let client = WhatsAppClient::with_backend(|observer| server.backend(observer), 32);
    let mut events = client.events().unwrap();
    client.start().await.unwrap();
    assert!(matches!(events.next().await, Some(Event::Status(_))));
    (client, control, events)
}

fn id(value: &str) -> ConversationId {
    ConversationId::new(value)
}

#[tokio::test]
async fn groups_and_live_messages() {
    let (client, control, mut events) = setup().await;
    let ana = jid("15550000002");
    let group = control.create_group("Family", &[&ana]);
    let page = client.conversations(None).await.unwrap();
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].title.as_deref(), Some("Family"));

    let posted = control.post_as(&ana, &group, "dinner at 7").await;
    let Some(Event::MessageAdded(message)) = events.next().await else { panic!("no message") };
    assert_eq!(message.id.as_str(), posted);
    assert_eq!(message.body.text, "dinner at 7");
    assert_eq!(message.author_name.as_deref(), Some("Ana"));

    control.edit_as(&ana, &group, &posted, "dinner at 8").await;
    let Some(Event::MessageEdited(edited)) = events.next().await else { panic!("no edit") };
    assert_eq!(edited.body.text, "dinner at 8");
    control.typing_as(&ana, &group).await;
    assert!(matches!(events.next().await, Some(Event::Typing { .. })));
    control.revoke_as(&group, &posted).await;
    assert!(matches!(events.next().await, Some(Event::MessageDeleted { .. })));
    assert!(client.account().id.as_str().starts_with("mock-"));
}

#[tokio::test]
async fn send_reply_react_edit_and_delete() {
    let (client, control, _events) = setup().await;
    let ana = jid("15550000002");
    let group = control.create_group("Team", &[&ana]);
    let asked = control.post_as(&ana, &group, "ready?").await;

    let mut draft = Draft::text("yes @Ana");
    draft.reply_to = Some(MessageId::new(asked.clone()));
    draft.mentions = vec![Mention { user: UserId::new(ana.clone()), display_name: "Ana".into() }];
    let sent = client.send(&id(&group), draft).await.unwrap();
    client.react(&id(&group), &MessageId::new(asked.clone()), Some("👍")).await.unwrap();
    client.edit(&id(&group), &sent, Draft::text("yes, now")).await.unwrap();
    client.mark_read(&id(&group), &MessageId::new(asked.clone())).await.unwrap();
    client.set_typing(&id(&group)).await.unwrap();

    let messages = control.messages(&group);
    let mine = messages.iter().find(|m| m.id == sent.as_str()).unwrap();
    assert_eq!(mine.text, "yes, now");
    assert!(mine.edited);
    assert_eq!(mine.quoted.as_deref(), Some(asked.as_str()));
    assert_eq!(mine.mentions, std::slice::from_ref(&ana));
    assert_eq!(messages[0].reactions.get(&jid("15550000001")).map(String::as_str), Some("👍"));
    assert_eq!(control.receipts(&group), std::slice::from_ref(&asked));
    assert_eq!(control.typing_count(&group), 1);

    client.react(&id(&group), &MessageId::new(asked.clone()), None).await.unwrap();
    assert!(control.messages(&group)[0].reactions.is_empty());
    // Only the account's own messages can be edited or deleted.
    let err = client.delete(&id(&group), &MessageId::new(asked)).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::Send);
    client.delete(&id(&group), &sent).await.unwrap();
    assert!(control.messages(&group)[1].revoked);
}

#[tokio::test]
async fn images_groups_and_members() {
    let (client, control, _events) = setup().await;
    let (ana, ben) = (jid("15550000002"), jid("15550000003"));
    let direct = id(&ana);
    let mut draft = Draft::text("look");
    draft.attachments = vec![OutboundAttachment {
        bytes: PNG.to_vec(),
        filename: "a.png".into(),
        mime_type: "image/png".into(),
    }];
    client.send(&direct, draft).await.unwrap();
    let sent = &control.messages(&ana)[0];
    assert_eq!(sent.media, Some(("image/png".into(), "a.png".into())));
    assert_eq!(sent.text, "look");

    control.refuse_group_adds(&ben);
    let group = client
        .create_group("Trip", &[UserId::new(ana.clone()), UserId::new(ben.clone())])
        .await
        .unwrap();
    assert_eq!(control.members(group.as_str()), [jid("15550000001"), ana.clone()]);
    let refused = client.add_members(&group, &[UserId::new(ben.clone())]).await.unwrap();
    assert_eq!(refused, [UserId::new(ben)]);
    let refused = client.remove_members(&group, &[UserId::new(ana)]).await.unwrap();
    assert!(refused.is_empty());
    assert_eq!(control.members(group.as_str()), [jid("15550000001")]);
}

#[tokio::test]
async fn failures_reach_the_caller() {
    let (client, control, _events) = setup().await;
    let group = control.create_group("G", &[]);
    control.fail_next(MockOp::Send, WhatsAppError::Timeout);
    let err = client.send(&id(&group), Draft::text("hi")).await.unwrap_err();
    assert_eq!(err.delivery, messaging_core::Delivery::Unknown);
    assert!(control.messages(&group).is_empty());

    // A group receipt needs a message this client saw.
    let err = client.mark_read(&id(&group), &MessageId::new("unknown")).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::Invalid);
    let err = client.send(&id("not a jid"), Draft::text("hi")).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::Invalid);

    control.disconnect();
    let err = client.send(&id(&group), Draft::text("hi")).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::Disconnected);
    assert_eq!(err.delivery, messaging_core::Delivery::NotAttempted);
}
