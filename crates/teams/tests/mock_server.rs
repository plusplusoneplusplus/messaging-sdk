//! TeamsMessagingClient end to end against the mock Teams chat service.
use async_trait::async_trait;
use messaging_core::{ConversationKind, Draft, ErrorCode as CoreCode, MessagingClient};
use std::{
    sync::Arc,
    time::{Duration, SystemTime},
};
use teams::{
    auth::{AccessToken, Audience, TokenProvider},
    client_adapter::encode,
    mock::{MockChatKind, MockController, MockTeamsServer},
    wire::Route,
    *,
};

const ME: &str = "00000000-0000-0000-0000-000000000002";
const ANN: &str = "00000000-0000-0000-0000-0000000000aa";
const BO: &str = "00000000-0000-0000-0000-0000000000bb";
const PNG: &[u8] = b"\x89PNG\r\n\x1a\nsynthetic";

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
    control.add_user(BO, "Bo Chen");
    let teams = TeamsClient::builder(Arc::new(Tokens))
        .transport(Arc::new(server))
        .ic3_region(ic3::Region::Americas)
        .build()
        .unwrap();
    let session = teams.session(Account::new(
        TenantId::new("00000000-0000-0000-0000-000000000001").unwrap(),
        UserId::new(ME).unwrap(),
    ));
    (
        TeamsMessagingClient::new(session, Backend::Ic3, 16),
        control,
    )
}

/// Message text with HTML spacing collapsed.
fn text(message: &messaging_core::Message) -> String {
    message
        .body
        .text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn id(chat: &str) -> messaging_core::ConversationId {
    encode(&Conversation::Chat(ChatId::new(chat).unwrap()))
}

#[tokio::test]
async fn lists_chats_newest_first_with_unread_and_previews() {
    let (client, control) = setup();
    let quiet = control.create_chat(MockChatKind::Group, Some("Quiet"), &[ANN, BO]);
    let dm = control.create_chat(MockChatKind::OneOnOne, None, &[ANN]);
    control.post_as(ANN, &quiet, "<p>old news</p>");
    let latest = control.post_as(ANN, &dm, "<p>are you there?</p>");

    let page = client.conversations(None).await.unwrap();
    let ids: Vec<_> = page.items.iter().map(|c| c.id.clone()).collect();
    assert_eq!(ids, [id(&dm), id(&quiet)]);
    let first = &page.items[0];
    assert_eq!(first.kind, ConversationKind::Direct);
    assert_eq!(first.unread, None, "no read position yet");
    let preview = first.last_message.as_ref().unwrap();
    assert_eq!(preview.id.as_str(), latest);
    assert_eq!(preview.author_name.as_deref(), Some("Ann Lee"));
    assert!(!preview.from_self);
    assert_eq!(page.items[1].title.as_deref(), Some("Quiet"));

    client
        .mark_read(&id(&dm), &messaging_core::MessageId::new(latest.clone()))
        .await
        .unwrap();
    assert!(control.read_position(&dm).unwrap().starts_with(&latest));
    let page = client.conversations(None).await.unwrap();
    assert_eq!(page.items[0].unread, Some(false));
    control.post_as(ANN, &dm, "<p>hello?</p>");
    let page = client.conversations(None).await.unwrap();
    assert_eq!(page.items[0].unread, Some(true));
}

#[tokio::test]
async fn history_pages_and_participants() {
    let (client, control) = setup();
    let chat = control.create_chat(MockChatKind::Group, Some("Busy"), &[ANN, BO]);
    for n in 0..60 {
        control.post_as(
            if n % 2 == 0 { ANN } else { BO },
            &chat,
            &format!("<p>{n}</p>"),
        );
    }
    let first = client.messages(&id(&chat), None).await.unwrap();
    assert_eq!(first.items.len(), 50);
    assert_eq!(text(&first.items[0]), "59");
    let second = client
        .messages(&id(&chat), first.next.as_ref())
        .await
        .unwrap();
    assert_eq!(second.items.len(), 10);
    assert_eq!(text(&second.items[9]), "0");
    assert!(second.next.is_none());

    let people = client.participants(&id(&chat), None).await.unwrap();
    let mut names: Vec<_> = people
        .items
        .iter()
        .map(|p| p.display_name.clone().unwrap_or_default())
        .collect();
    names.sort();
    assert_eq!(names, ["Ann Lee", "Bo Chen", "Me Self"]);
}

#[tokio::test]
async fn send_edit_react_and_delete_round_trip() {
    let (client, control) = setup();
    let chat = control.create_chat(MockChatKind::Group, None, &[ANN]);
    let asked = control.post_as(ANN, &chat, "<p>lunch?</p>");

    let mut draft = Draft::text("sure @Ann Lee");
    draft.mentions = vec![messaging_core::Mention {
        user: messaging_core::UserId::new(ANN),
        display_name: "Ann Lee".into(),
    }];
    draft.reply_to = Some(messaging_core::MessageId::new(asked.clone()));
    let sent = client.send(&id(&chat), draft).await.unwrap();

    let history = client.messages(&id(&chat), None).await.unwrap();
    let mine = &history.items[0];
    assert_eq!(mine.id, sent);
    assert!(mine.from_self);
    assert_eq!(
        mine.reply_to.as_ref().map(|m| m.as_str()),
        Some(asked.as_str())
    );
    let mentioned: Vec<_> = mine
        .mentions
        .iter()
        .flatten()
        .map(|m| m.user.as_str().to_owned())
        .collect();
    assert_eq!(mentioned, [ANN]);
    assert_eq!(text(mine), "sure Ann Lee");

    client
        .edit(&id(&chat), &sent, Draft::text("sure, 12:30"))
        .await
        .unwrap();
    client.react(&id(&chat), &sent, Some("like")).await.unwrap();
    control.react_as(ANN, &chat, sent.as_str(), "like");
    let history = client.messages(&id(&chat), None).await.unwrap();
    let mine = &history.items[0];
    assert_eq!(text(mine), "sure, 12:30");
    assert!(mine.edited_at.is_some() || mine.sent_at.is_some());
    let likes = &mine.reactions.as_ref().unwrap()[0];
    assert_eq!(likes.key, "like");
    assert_eq!(likes.users.len(), 2);

    client
        .remove_reaction(&id(&chat), &sent, "like")
        .await
        .unwrap();
    client.set_typing(&id(&chat)).await.unwrap();
    assert_eq!(control.typing_count(&chat), 1);
    client.delete(&id(&chat), &sent).await.unwrap();
    let history = client.messages(&id(&chat), None).await.unwrap();
    assert!(history.items[0].deleted);

    // Someone else's message can't be edited or deleted.
    let theirs = messaging_core::MessageId::new(asked);
    let err = client.delete(&id(&chat), &theirs).await.unwrap_err();
    assert_eq!(err.code, CoreCode::Permission);
}

#[tokio::test]
async fn images_upload_send_and_download() {
    let (client, control) = setup();
    let chat = control.create_chat(MockChatKind::OneOnOne, None, &[ANN]);
    let mut draft = Draft::text("");
    draft.attachments = vec![messaging_core::OutboundAttachment {
        bytes: PNG.to_vec(),
        filename: "chart.png".into(),
        mime_type: "image/png".into(),
    }];
    client.send(&id(&chat), draft).await.unwrap();

    let stored = control.messages(&chat);
    let object = stored[0].amsreferences.clone().unwrap().remove(0);
    assert_eq!(control.object(&object).as_deref(), Some(PNG));

    let history = client.messages(&id(&chat), None).await.unwrap();
    let message = &history.items[0];
    let image = &message.attachments[0];
    let bytes = client
        .download_attachment(
            &id(&chat),
            &message.id,
            image.id.as_deref().unwrap(),
            1 << 20,
        )
        .await
        .unwrap();
    assert_eq!(bytes, PNG);
}

#[tokio::test]
async fn service_errors_reach_the_caller() {
    let (client, control) = setup();
    let chat = control.create_chat(MockChatKind::Group, None, &[ANN]);

    control.fail_next(
        Some(Route::PostMessage {
            chat: chat.clone(),
            root: None,
        }),
        429,
        Some(7),
    );
    let err = client
        .send(&id(&chat), Draft::text("hi"))
        .await
        .unwrap_err();
    assert_eq!(err.code, CoreCode::RateLimited);
    assert!(
        control.messages(&chat).is_empty(),
        "throttled send stored nothing"
    );
    client.send(&id(&chat), Draft::text("hi")).await.unwrap();

    // A chat the account is not in looks missing.
    let Err(err) = client.messages(&id("19:elsewhere@thread.v2"), None).await else {
        panic!("read a chat the account is not in");
    };
    assert_eq!(err.code, CoreCode::NotFound);

    control.sign_out();
    let Err(err) = client.conversations(None).await else {
        panic!("listed chats while signed out");
    };
    assert_eq!(err.code, CoreCode::Authentication);
    assert!(control
        .requests()
        .iter()
        .any(|r| r.status == 401 && r.route == Some(Route::ListConversations)));
}
