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
    writes: Mutex<Vec<(String, Value)>>,
    methods: Mutex<Vec<String>>,
    headers: Mutex<Vec<HeaderMap>>,
}
#[async_trait]
impl HttpTransport for Mock {
    async fn execute(&self, request: HttpRequest) -> Result<HttpResponse> {
        self.urls.lock().unwrap().push(request.url.to_string());
        self.methods
            .lock()
            .unwrap()
            .push(request.method.to_string());
        self.headers.lock().unwrap().push(request.headers.clone());
        if let Some(body) = &request.body {
            self.writes.lock().unwrap().push((
                request.method.to_string(),
                serde_json::from_slice(body)
                    .unwrap_or_else(|_| json!(format!("{} raw bytes", body.len()))),
            ));
        }
        let (status, body) = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected request");
        // A string reply starting with RAW: is a non-JSON body.
        let body = match body.as_str().and_then(|s| s.strip_prefix("RAW:")) {
            Some(raw) => raw.as_bytes().to_vec(),
            None => serde_json::to_vec(&body).unwrap(),
        };
        Ok(HttpResponse {
            status,
            headers: HeaderMap::new(),
            body,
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

fn ic3_client(replies: Vec<(u16, Value)>) -> (TeamsMessagingClient, Arc<Mock>) {
    let mock = Arc::new(Mock {
        replies: Mutex::new(replies.into()),
        ..Mock::default()
    });
    let teams = TeamsClient::builder(Arc::new(Tokens))
        .transport(mock.clone())
        .ic3_region(ic3::Region::EuropeMiddleEastAfrica)
        .build()
        .unwrap();
    let session = teams.session(Account::new(
        TenantId::new("00000000-0000-0000-0000-000000000001").unwrap(),
        UserId::new(ME).unwrap(),
    ));
    (TeamsMessagingClient::new(session, Backend::Ic3, 16), mock)
}

fn ic3_message(chat: &str, id: &str, from: &str, kind: &str) -> Value {
    json!({
        "id": id, "conversationid": chat, "version": "1767225600000",
        "originalarrivaltime": "2026-01-01T00:00:00Z", "messagetype": kind,
        "from": format!("8:orgid:{from}"), "content": "synthetic message",
        "properties": {"mentions": "[]"}
    })
}

#[tokio::test]
async fn ic3_chat_list_reports_titles_unread_and_last_message() {
    let horizon = "1700000000000;1700000000001;1700000000000";
    let chat = |id: &str, kind: &str, topic: Option<&str>, horizon: Option<&str>, last: Value| {
        let mut row = json!({
            "id": id,
            "threadProperties": {"threadType": "chat", "productThreadType": kind},
            "properties": {},
            "lastMessage": last,
        });
        if let Some(topic) = topic {
            row["threadProperties"]["topic"] = json!(topic);
        }
        if let Some(horizon) = horizon {
            row["properties"]["consumptionhorizon"] = json!(horizon);
        }
        row
    };
    let (client, _) = ic3_client(vec![(
        200,
        json!({"conversations": [
            chat("19:a@unq.gbl.spaces", "OneToOneChat", None, Some(horizon),
                ic3_message("19:a@unq.gbl.spaces", "1700000000500", "other", "RichText/Html")),
            chat("19:b@thread.v2", "Chat", Some("Launch"), Some(horizon),
                ic3_message("19:b@thread.v2", "1700000000600", ME, "Text")),
            chat("19:c@thread.v2", "Chat", None, Some(horizon),
                ic3_message("19:c@thread.v2", "1700000000700", "other", "ThreadActivity/AddMember")),
            chat("19:d@thread.v2", "Chat", None, None,
                json!({"id": "1700000000800", "originalarrivaltime": "2026-01-02T00:00:00Z"})),
            chat("19:e@thread.v2", "Chat", None, Some(horizon), json!({})),
        ]}),
    )]);
    let page = client.conversations(None).await.unwrap();
    let rows = page.items;
    assert_eq!(rows.len(), 5);

    let direct = &rows[0];
    assert_eq!(direct.kind, ConversationKind::Direct);
    assert_eq!(direct.title, None);
    assert_eq!(direct.unread, Some(true));
    assert_eq!(
        direct.read_up_to.as_ref().unwrap().as_str(),
        "1700000000000"
    );
    assert!(direct.last_activity.is_some());
    let last = direct.last_message.as_ref().unwrap();
    assert_eq!(last.id.as_str(), "1700000000500");
    assert_eq!(last.conversation, direct.id);
    assert!(!last.from_self);
    assert_eq!(last.body.text, "synthetic message");

    // Newer, but my own message: nothing unread.
    assert_eq!(rows[1].title.as_deref(), Some("Launch"));
    assert_eq!(rows[1].unread, Some(false));
    assert!(rows[1].last_message.as_ref().unwrap().from_self);
    // A system event is not an unread message and has no preview.
    assert_eq!(rows[2].unread, Some(false));
    assert!(rows[2].last_message.is_none());
    assert!(rows[2].last_activity.is_some());
    // Missing read position and an unparsable last message stay unknown.
    assert_eq!(rows[3].unread, None);
    assert_eq!(rows[3].read_up_to, None);
    assert!(rows[3].last_message.is_none());
    assert!(rows[3].last_activity.is_some());
    // An empty chat has nothing unread.
    assert_eq!(rows[4].unread, Some(false));
    assert!(rows[4].last_activity.is_none());
}

#[tokio::test]
async fn ic3_mark_read_moves_the_read_position_of_chats_only() {
    let (ic3, mock) = ic3_client(vec![(200, json!({}))]);
    assert!(ic3.capabilities().mark_read);
    let chat = encode(&Conversation::Chat(ChatId::new("19:b@thread.v2").unwrap()));
    ic3.mark_read(&chat, &"1700000000600".into()).await.unwrap();
    let url = url::Url::parse(&mock.urls.lock().unwrap()[0]).unwrap();
    let path = percent_encoding::percent_decode_str(url.path())
        .decode_utf8()
        .unwrap()
        .into_owned();
    assert_eq!(
        path,
        "/api/chatsvc/emea/v1/users/ME/conversations/19:b@thread.v2/properties"
    );
    assert_eq!(url.query(), Some("name=consumptionhorizon"));
    let (method, body) = mock.writes.lock().unwrap()[0].clone();
    assert_eq!(method, "PUT");
    let horizon = body["consumptionhorizon"].as_str().unwrap();
    let parts: Vec<_> = horizon.split(';').collect();
    assert_eq!(parts.len(), 3);
    assert_eq!(parts[0], "1700000000600");
    assert!(parts[1].parse::<i64>().unwrap() > 0);
    assert_eq!(parts[2], "1700000000600");

    // Channels have no read position here; a non-IC3 id is rejected. No requests.
    let channel = encode(&Conversation::Channel {
        team: TeamId::new("team").unwrap(),
        channel: ChannelId::new("19:x@thread.tacv2").unwrap(),
    });
    assert_eq!(
        ic3.mark_read(&channel, &"1700000000600".into())
            .await
            .unwrap_err()
            .code,
        CoreCode::Unsupported
    );
    assert_eq!(
        ic3.mark_read(&chat, &"not-a-number".into())
            .await
            .unwrap_err()
            .code,
        CoreCode::Invalid
    );
    assert_eq!(mock.urls.lock().unwrap().len(), 1);

    // Without an IC3 region the capability is off.
    let (graph, _) = client(vec![]);
    assert!(!graph.capabilities().mark_read);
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
        (
            200,
            json!({"value":[{"id":"group","chatType":"group","topic":"Launch","lastUpdatedDateTime":"2026-01-01T00:00:00Z"}]}),
        ),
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
    assert_eq!(second.items[0].title.as_deref(), Some("Launch"));
    assert!(second.items[0].last_activity.is_some());
    // Graph has no read position.
    assert_eq!(second.items[0].unread, None);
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

fn path_and_query(url: &str) -> String {
    let url = url::Url::parse(url).unwrap();
    let path = percent_encoding::percent_decode_str(url.path())
        .decode_utf8()
        .unwrap()
        .into_owned();
    match url.query() {
        Some(query) => format!("{path}?{query}"),
        None => path,
    }
}

#[tokio::test]
async fn ic3_clients_write_to_chats_directly() {
    let ok = || (200, json!({}));
    let (ic3, mock) = ic3_client(vec![
        (200, json!({"OriginalArrivalTime": "1700000000900"})),
        ok(),
        ok(),
        ok(),
        ok(),
        ok(),
    ]);
    let caps = ic3.capabilities();
    assert!(caps.send && caps.edit && caps.delete && caps.react && caps.typing);
    let chat = encode(&Conversation::Chat(ChatId::new("19:b@thread.v2").unwrap()));
    let sent = ic3.send(&chat, Draft::text("hi")).await.unwrap();
    assert_eq!(sent.as_str(), "1700000000900");
    let id = messaging_core::MessageId::new("1700000000900");
    ic3.edit(&chat, &id, Draft::text("hi <there>"))
        .await
        .unwrap();
    ic3.react(&chat, &id, Some("heart")).await.unwrap();
    ic3.remove_reaction(&chat, &id, "heart").await.unwrap();
    ic3.set_typing(&chat).await.unwrap();
    ic3.delete(&chat, &id).await.unwrap();

    let base = "/api/chatsvc/emea/v1/users/ME/conversations/19:b@thread.v2";
    let urls: Vec<_> = mock
        .urls
        .lock()
        .unwrap()
        .iter()
        .map(|u| path_and_query(u))
        .collect();
    let methods = mock.methods.lock().unwrap().clone();
    let expected = [
        ("POST", format!("{base}/messages")),
        ("PUT", format!("{base}/messages/1700000000900")),
        (
            "PUT",
            format!("{base}/messages/1700000000900/properties?name=emotions"),
        ),
        (
            "DELETE",
            format!("{base}/messages/1700000000900/properties?name=emotions"),
        ),
        ("POST", format!("{base}/messages")),
        (
            "DELETE",
            format!("{base}/messages/1700000000900?behavior=softDelete"),
        ),
    ];
    assert_eq!(urls.len(), expected.len());
    for ((method, url), (want_method, want_url)) in methods.iter().zip(&urls).zip(&expected) {
        assert_eq!(
            (method.as_str(), url.as_str()),
            (*want_method, want_url.as_str())
        );
    }
    let writes = mock.writes.lock().unwrap().clone();
    assert_eq!(writes.len(), 5, "the soft delete has no body");
    assert_eq!(writes[1].1["content"], "hi &lt;there&gt;");
    assert_eq!(writes[1].1["id"], "1700000000900");
    assert_eq!(writes[2].1["emotions"]["key"], "heart");
    assert_eq!(writes[3].1, json!({"emotions": {"key": "heart"}}));
    assert_eq!(writes[4].1["messagetype"], "Control/Typing");
}

#[tokio::test]
async fn ic3_writes_reject_bad_targets_without_requests() {
    let (ic3, mock) = ic3_client(vec![]);
    let chat = encode(&Conversation::Chat(ChatId::new("19:b@thread.v2").unwrap()));
    let channel = encode(&Conversation::Channel {
        team: TeamId::new("team").unwrap(),
        channel: ChannelId::new("19:x@thread.tacv2").unwrap(),
    });
    let id = messaging_core::MessageId::new("1700000000900");
    let code = |r: messaging_core::Result<()>| r.unwrap_err().code;
    // Teams keeps several reactions per person: removal needs the key.
    assert_eq!(
        code(ic3.react(&chat, &id, None).await),
        CoreCode::Unsupported
    );
    assert_eq!(
        code(ic3.react(&chat, &id, Some("no spaces")).await),
        CoreCode::Invalid
    );
    assert_eq!(
        code(ic3.edit(&channel, &id, Draft::text("x")).await),
        CoreCode::Unsupported
    );
    assert_eq!(
        code(ic3.delete(&chat, &"abc".into()).await),
        CoreCode::Invalid
    );
    assert_eq!(code(ic3.set_typing(&channel).await), CoreCode::Unsupported);
    let mut reply = Draft::text("x");
    reply.reply_to = Some(id.clone());
    assert_eq!(
        code(ic3.edit(&chat, &id, reply).await),
        CoreCode::Unsupported
    );
    assert!(mock.urls.lock().unwrap().is_empty());

    // A Graph-backed client does not write to chats through IC3.
    let (graph, mock) = client(vec![]);
    let caps = graph.capabilities();
    assert!(!caps.edit && !caps.delete && !caps.typing);
    assert_eq!(code(graph.delete(&chat, &id).await), CoreCode::Unsupported);
    assert_eq!(
        code(graph.react(&chat, &id, Some("heart")).await),
        CoreCode::Unsupported
    );
    assert!(mock.urls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn ic3_messages_carry_files_inline_images_and_who_reacted() {
    let mut message = ic3_message("19:b@thread.v2", "1700000000900", "other", "RichText/Html");
    message["content"] = json!(
        "<p>see</p><img itemtype=\"http://schema.skype.com/AMSImage\" alt=\"chart.png\" \
         src=\"https://eu-api.asm.skype.com/v1/objects/0-weu-d1-abc/views/imgo\" itemid=\"0-weu-d1-abc\">"
    );
    message["properties"]["files"] = json!(json!([
        {"fileName": "Plan.docx", "fileType": "docx",
         "fileInfo": {"shareUrl": "https://contoso.sharepoint.com/plan"}},
        {"fileName": "unsafe.txt", "fileInfo": {"shareUrl": "http://example.com/x"}}
    ])
    .to_string());
    message["properties"]["emotions"] = json!([
        {"key": "like", "users": [
            {"mri": "8:orgid:00000000-0000-0000-0000-0000000000aa", "time": 1},
            {"mri": "8:orgid:00000000-0000-0000-0000-0000000000aa", "time": 2}
        ]}
    ]);
    let (client, _) = ic3_client(vec![
        (
            200,
            json!({"id": "19:b@thread.v2",
                   "threadProperties": {"threadType": "chat", "productThreadType": "Chat"}}),
        ),
        (200, json!({"messages": [message]})),
    ]);
    let chat = encode(&Conversation::Chat(ChatId::new("19:b@thread.v2").unwrap()));
    let page = client.messages(&chat, None).await.unwrap();
    let message = &page.items[0];

    let files: Vec<_> = message
        .attachments
        .iter()
        .map(|a| (a.kind, a.name.clone(), a.link.clone()))
        .collect();
    assert_eq!(
        files,
        vec![
            (
                messaging_core::AttachmentKind::File,
                Some("Plan.docx".to_owned()),
                Some("https://contoso.sharepoint.com/plan".to_owned())
            ),
            // Plain-HTTP links are dropped; the file itself stays.
            (
                messaging_core::AttachmentKind::File,
                Some("unsafe.txt".to_owned()),
                None
            ),
            (
                messaging_core::AttachmentKind::Image,
                Some("chart.png".to_owned()),
                Some("https://eu-api.asm.skype.com/v1/objects/0-weu-d1-abc/views/imgo".to_owned())
            ),
        ]
    );
    let reactions = message.reactions.as_ref().unwrap();
    assert_eq!(reactions.len(), 1);
    assert_eq!(reactions[0].key, "like");
    assert_eq!(reactions[0].users.len(), 1);
}

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nsynthetic";

fn chat_properties() -> (u16, Value) {
    (
        200,
        json!({"id": "19:b@thread.v2",
               "threadProperties": {"threadType": "chat", "productThreadType": "Chat"}}),
    )
}

#[tokio::test]
async fn ic3_chat_sends_link_mentions_quote_replies_and_show_images_inline() {
    let other = "00000000-0000-0000-0000-0000000000aa";
    let mut quoted = ic3_message("19:b@thread.v2", "1700000000100", other, "Text");
    quoted["imdisplayname"] = json!("Ann Lee");
    quoted["content"] = json!("the plan <draft>");
    let (ic3, mock) = ic3_client(vec![
        chat_properties(),
        (200, quoted),
        (201, json!({"id": "0-weu-d2-abc"})),
        (201, json!({})),
        (200, json!({"OriginalArrivalTime": "1700000000900"})),
    ]);
    let caps = ic3.capabilities();
    assert!(caps.mentions && caps.reply && caps.attachments_send);
    assert!(caps.attachments_receive && caps.download_attachments);
    let chat = encode(&Conversation::Chat(ChatId::new("19:b@thread.v2").unwrap()));
    let mut draft = Draft::text("thanks @Ann Lee & @Bo");
    draft.mentions = vec![
        messaging_core::Mention {
            user: messaging_core::UserId::new(other),
            display_name: "Ann Lee".into(),
        },
        messaging_core::Mention {
            user: messaging_core::UserId::new("00000000-0000-0000-0000-0000000000bb"),
            display_name: "Cy".into(),
        },
    ];
    draft.reply_to = Some(messaging_core::MessageId::new("1700000000100"));
    draft.attachments = vec![messaging_core::OutboundAttachment {
        bytes: PNG.to_vec(),
        filename: "C:\\pics\\chart.png".into(),
        mime_type: "image/png".into(),
    }];
    let sent = ic3.send(&chat, draft).await.unwrap();
    assert_eq!(sent.as_str(), "1700000000900");

    let urls = mock.urls.lock().unwrap().clone();
    let methods = mock.methods.lock().unwrap().clone();
    assert_eq!(
        methods[2..],
        ["POST".to_owned(), "PUT".to_owned(), "POST".to_owned()]
    );
    assert_eq!(
        urls[2],
        "https://eu-prod.asyncgw.teams.microsoft.com/v1/objects/"
    );
    assert_eq!(
        urls[3],
        "https://eu-prod.asyncgw.teams.microsoft.com/v1/objects/0-weu-d2-abc/content/imgpsh"
    );
    let headers = mock.headers.lock().unwrap().clone();
    assert_eq!(headers[2]["authorization"], "Bearer synthetic-token");
    assert!(headers[2]["user-agent"]
        .to_str()
        .unwrap()
        .contains("Teams/"));
    assert_eq!(headers[3]["content-type"], "application/octet-stream");

    let writes = mock.writes.lock().unwrap().clone();
    let create = &writes[0].1;
    assert_eq!(create["type"], "pish/image");
    assert_eq!(create["filename"], "chart.png");
    assert_eq!(create["permissions"]["19:b@thread.v2"], json!(["read"]));
    assert_eq!(writes[1].1, json!(format!("{} raw bytes", PNG.len())));
    let message = &writes[2].1;
    let content = message["content"].as_str().unwrap();
    assert!(content.starts_with(
        "<blockquote itemscope=\"\" itemtype=\"http://schema.skype.com/Reply\" itemid=\"1700000000100\">"
    ));
    assert!(content.contains(&format!(
        "<strong itemprop=\"mri\" itemid=\"8:orgid:{other}\">Ann Lee</strong>"
    )));
    assert!(content.contains("<p itemprop=\"preview\">the plan &lt;draft&gt;</p>"));
    // Ann is linked where the text names her; Cy is not named, so goes in front.
    assert!(content.contains(
        "</blockquote><span itemtype=\"http://schema.skype.com/Mention\" itemscope=\"\" itemid=\"1\">Cy</span> thanks \
         <span itemtype=\"http://schema.skype.com/Mention\" itemscope=\"\" itemid=\"0\">Ann Lee</span> &amp; @Bo"
    ));
    assert!(content.ends_with(
        "<p><img src=\"https://eu-api.asm.skype.com/v1/objects/0-weu-d2-abc/views/imgo\" \
         itemtype=\"http://schema.skype.com/AMSImage\" itemscope=\"\" alt=\"chart.png\" \
         id=\"x_0-weu-d2-abc\" itemid=\"0-weu-d2-abc\"></p>"
    ));
    assert_eq!(message["amsreferences"], json!(["0-weu-d2-abc"]));
    let mentions: Value =
        serde_json::from_str(message["properties"]["mentions"].as_str().unwrap()).unwrap();
    assert_eq!(mentions[0]["mri"], format!("8:orgid:{other}"));
    assert_eq!(mentions[0]["displayName"], "Ann Lee");
    assert_eq!(mentions[1]["itemid"], "1");
}

#[tokio::test]
async fn image_only_messages_need_no_text() {
    let (ic3, mock) = ic3_client(vec![
        (201, json!({"id": "0-weu-d2-abc"})),
        (201, json!({})),
        (200, json!({"OriginalArrivalTime": "1700000000900"})),
    ]);
    let chat = encode(&Conversation::Chat(ChatId::new("19:b@thread.v2").unwrap()));
    let mut draft = Draft::text("");
    draft.attachments = vec![messaging_core::OutboundAttachment {
        bytes: PNG.to_vec(),
        filename: "a.png".into(),
        mime_type: "image/png".into(),
    }];
    ic3.send(&chat, draft).await.unwrap();
    let writes = mock.writes.lock().unwrap().clone();
    assert!(writes[2].1["content"]
        .as_str()
        .unwrap()
        .starts_with("<p><img "));
}

#[tokio::test]
async fn unsupported_attachments_fail_before_any_request() {
    let (ic3, mock) = ic3_client(vec![]);
    let chat = encode(&Conversation::Chat(ChatId::new("19:b@thread.v2").unwrap()));
    let send = |mime: &str, bytes: &[u8], count: usize| {
        let mut draft = Draft::text("x");
        draft.attachments = (0..count)
            .map(|_| messaging_core::OutboundAttachment {
                bytes: bytes.to_vec(),
                filename: "f".into(),
                mime_type: mime.into(),
            })
            .collect();
        draft
    };
    let code = |r: messaging_core::Result<messaging_core::MessageId>| r.unwrap_err().code;
    assert_eq!(
        code(ic3.send(&chat, send("application/pdf", b"%PDF", 1)).await),
        CoreCode::Unsupported
    );
    assert_eq!(
        code(ic3.send(&chat, send("image/png", b"not png", 1)).await),
        CoreCode::Invalid
    );
    assert_eq!(
        code(ic3.send(&chat, send("image/png", PNG, 11)).await),
        CoreCode::SizeLimit
    );
    let mut mention = Draft::text("hi");
    mention.mentions = vec![messaging_core::Mention {
        user: messaging_core::UserId::new("not a <guid>"),
        display_name: "X".into(),
    }];
    assert_eq!(code(ic3.send(&chat, mention).await), CoreCode::Invalid);
    assert!(mock.urls.lock().unwrap().is_empty());

    // Graph clients send no attachments, and channels take none.
    let (graph, mock) = client(vec![]);
    assert!(!graph.capabilities().attachments_send);
    assert_eq!(
        code(graph.send(&chat, send("image/png", PNG, 1)).await),
        CoreCode::Unsupported
    );
    assert!(mock.urls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn received_quotes_become_replies_and_images_download_by_id() {
    let mut message = ic3_message("19:b@thread.v2", "1700000000900", "other", "RichText/Html");
    message["content"] = json!(
        "<blockquote itemscope=\"\" itemtype=\"http://schema.skype.com/Reply\" itemid=\"1700000000100\">\
         <strong itemprop=\"mri\">Ann</strong><p itemprop=\"preview\">old text</p></blockquote>\
         <p>new text</p><img itemtype=\"http://schema.skype.com/AMSImage\" \
         src=\"https://eu-api.asm.skype.com/v1/objects/0-weu-d1-abc/views/imgo\" itemid=\"0-weu-d1-abc\">"
    );
    let (client, mock) = ic3_client(vec![
        chat_properties(),
        (200, json!({"messages": [message]})),
        (200, json!("RAW:image bytes")),
        (200, json!("RAW:image bytes")),
    ]);
    let chat = encode(&Conversation::Chat(ChatId::new("19:b@thread.v2").unwrap()));
    let page = client.messages(&chat, None).await.unwrap();
    let message = &page.items[0];
    assert_eq!(message.reply_to.as_ref().unwrap().as_str(), "1700000000100");
    assert!(message.body.text.contains("new text"));
    assert!(!message.body.text.contains("old text"));
    let id = message.attachments[0].id.clone().unwrap();
    assert_eq!(id, "ams/eu-api.asm.skype.com/0-weu-d1-abc");
    let bytes = client
        .download_attachment(&chat, &message.id, &id, 1024)
        .await
        .unwrap();
    assert_eq!(bytes, b"image bytes");
    assert_eq!(
        mock.urls.lock().unwrap()[2],
        "https://eu-api.asm.skype.com/v1/objects/0-weu-d1-abc/views/imgo"
    );
    assert_eq!(
        client
            .download_attachment(&chat, &message.id, &id, 4)
            .await
            .unwrap_err()
            .code,
        CoreCode::SizeLimit
    );
    for bad in [
        "ams/evil.example/0-weu",
        "ams/eu-api.asm.skype.com/../x",
        "file/x",
    ] {
        assert_eq!(
            client
                .download_attachment(&chat, &message.id, bad, 1024)
                .await
                .unwrap_err()
                .code,
            CoreCode::Invalid,
            "{bad}"
        );
    }
    assert_eq!(mock.urls.lock().unwrap().len(), 4);
}
