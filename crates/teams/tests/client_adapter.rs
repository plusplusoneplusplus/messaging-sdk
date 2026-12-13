//! The messaging-core adapter over a mocked Graph transport.
use async_trait::async_trait;
use messaging_core::{
    ConversationKind, Delivery as CoreDelivery, Draft, ErrorCode as CoreCode, MessagingClient,
};
use reqwest::header::HeaderMap;
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};
use teams::client_adapter::{decode, encode};
use teams::{
    auth::{AccessToken, Audience, TokenProvider},
    http::{HttpRequest, HttpResponse, HttpTransport},
    *,
};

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

#[derive(Default)]
struct Mock {
    replies: Mutex<VecDeque<(u16, Value)>>,
    urls: Mutex<Vec<String>>,
}
#[async_trait]
impl HttpTransport for Mock {
    async fn execute(&self, request: HttpRequest) -> Result<HttpResponse> {
        self.urls.lock().unwrap().push(request.url.to_string());
        let (status, body) = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected request");
        Ok(HttpResponse {
            status,
            headers: HeaderMap::new(),
            body: serde_json::to_vec(&body).unwrap(),
        })
    }
}

const ME: &str = "00000000-0000-0000-0000-000000000002";

fn client(replies: Vec<(u16, Value)>) -> (TeamsMessagingClient, Arc<Mock>) {
    let mock = Arc::new(Mock {
        replies: Mutex::new(replies.into()),
        ..Mock::default()
    });
    let teams = TeamsClient::builder(Arc::new(Tokens))
        .transport(mock.clone())
        .build()
        .unwrap();
    let session = teams.session(Account::new(
        TenantId::new("00000000-0000-0000-0000-000000000001").unwrap(),
        UserId::new(ME).unwrap(),
    ));
    (TeamsMessagingClient::new(session, Backend::Graph, 16), mock)
}

#[test]
fn conversation_ids_round_trip_and_reject_anything_else() {
    let targets = [
        Conversation::Chat(ChatId::new("19:abc/def@thread.v2").unwrap()),
        Conversation::Channel {
            team: TeamId::new("team").unwrap(),
            channel: ChannelId::new("19:x@thread.tacv2").unwrap(),
        },
        Conversation::Replies {
            team: TeamId::new("team").unwrap(),
            channel: ChannelId::new("ch").unwrap(),
            root: MessageId::new("1700000000000").unwrap(),
        },
    ];
    for target in targets {
        assert_eq!(decode(&encode(&target)).unwrap(), target);
    }
    for bad in ["", "chat", "chat/a/b", "dm/a", "channel/a", "chat/%FF"] {
        assert_eq!(
            decode(&bad.into()).unwrap_err().code,
            CoreCode::Invalid,
            "{bad}"
        );
    }
}

#[tokio::test]
async fn lists_chats_pages_and_maps_messages() {
    let next = "https://graph.microsoft.com/v1.0/me/chats?$skiptoken=second";
    let (client, mock) = client(vec![
        (
            200,
            json!({"value":[{"id":"chat","chatType":"oneOnOne"}],"@odata.nextLink":next}),
        ),
        (200, json!({"value":[{"id":"group","chatType":"group"}]})),
        (
            200,
            json!({"value":[
                {"id":"2","createdDateTime":"2026-01-01T00:00:00Z","lastModifiedDateTime":"2026-01-01T01:00:00Z",
                 "from":{"user":{"id":ME,"displayName":"Me"}},"body":{"contentType":"html","content":"<b>hi</b>"},"mentions":[]}
            ]}),
        ),
    ]);
    let first = client.conversations(None).await.unwrap();
    assert_eq!(first.items[0].kind, ConversationKind::Direct);
    let second = client.conversations(first.next.as_ref()).await.unwrap();
    assert_eq!(second.items[0].kind, ConversationKind::Group);
    assert_eq!(mock.urls.lock().unwrap()[1], next);

    let chat = second.items[0].id.clone();
    let page = client.messages(&chat, None).await.unwrap();
    let message = &page.items[0];
    assert_eq!(message.id.as_str(), "2");
    assert_eq!(message.conversation, chat);
    assert!(message.from_self);
    assert!(message.edited_at.is_some());
    assert_eq!(message.body.untrusted_html.as_deref(), Some("<b>hi</b>"));
    assert_eq!(message.mentions.as_ref().map(Vec::len), Some(0));
    // A cursor from another collection type is rejected before any request.
    let foreign = messaging_core::Cursor::wrap(7u8);
    assert_eq!(
        client
            .conversations(Some(&foreign))
            .await
            .err()
            .unwrap()
            .code,
        CoreCode::Invalid
    );
    assert_eq!(mock.urls.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn sends_to_chats_channels_and_threads() {
    let (client, mock) = client(vec![
        (201, json!({"id":"m1"})),
        (201, json!({"id":"m2"})),
        (201, json!({"id":"m3"})),
    ]);
    let chat = encode(&Conversation::Chat(ChatId::new("chat").unwrap()));
    let channel = encode(&Conversation::Channel {
        team: TeamId::new("team").unwrap(),
        channel: ChannelId::new("channel").unwrap(),
    });
    let thread = encode(&Conversation::Replies {
        team: TeamId::new("team").unwrap(),
        channel: ChannelId::new("channel").unwrap(),
        root: MessageId::new("root").unwrap(),
    });
    assert_eq!(
        client.send(&chat, Draft::text("a")).await.unwrap().as_str(),
        "m1"
    );
    let reply = Draft {
        reply_to: Some("root".into()),
        ..Draft::text("b")
    };
    assert_eq!(client.send(&channel, reply).await.unwrap().as_str(), "m2");
    assert_eq!(
        client
            .send(&thread, Draft::text("c"))
            .await
            .unwrap()
            .as_str(),
        "m3"
    );
    let urls = mock.urls.lock().unwrap().clone();
    assert!(urls[0].ends_with("/chats/chat/messages"));
    assert!(urls[1].ends_with("/teams/team/channels/channel/messages/root/replies"));
    assert!(urls[2].ends_with("/teams/team/channels/channel/messages/root/replies"));

    let unsupported = [
        client
            .send(
                &chat,
                Draft {
                    reply_to: Some("x".into()),
                    ..Draft::text("d")
                },
            )
            .await,
        client
            .send(
                &chat,
                Draft {
                    attachments: vec![messaging_core::OutboundAttachment {
                        bytes: vec![1],
                        filename: "f".into(),
                        mime_type: "text/plain".into(),
                    }],
                    ..Draft::text("e")
                },
            )
            .await,
    ];
    for result in unsupported {
        assert_eq!(result.unwrap_err().code, CoreCode::Unsupported);
    }
    assert_eq!(
        client
            .react(&channel, &"m2".into(), Some("heart"))
            .await
            .unwrap_err()
            .code,
        CoreCode::Unsupported
    );
    assert_eq!(
        mock.urls.lock().unwrap().len(),
        3,
        "rejected before any request"
    );
}

#[tokio::test]
async fn uncertain_writes_are_reported_and_never_marked_retryable() {
    let (client, _) = client(vec![(503, json!({}))]);
    let chat = encode(&Conversation::Chat(ChatId::new("chat").unwrap()));
    let error = client.send(&chat, Draft::text("a")).await.unwrap_err();
    assert_eq!(error.delivery, CoreDelivery::Unknown);
    assert!(!error.retryable);
    let caps = client.capabilities();
    assert!(caps.history && caps.send && caps.change_hints && !caps.live_messages);
}
