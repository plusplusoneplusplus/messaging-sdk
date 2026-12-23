//! The Telegram client against the mock Bot API.
use messaging_core::*;
use messaging_testkit::conformance::{self, Harness, SendFault, Stored, Traits, RETRY_AFTER};
use messaging_testkit::Fault;
use serde_json::json;
use std::time::Duration;
use telegram::mock::{Controller, MockServer, ME, TOKEN, USERNAME};
use telegram::wire::{Entity, File, ReactionType};
use telegram::{TelegramClient, TelegramOptions};

const SAM: i64 = 2002;
const MAIN: i64 = -100300;

struct Telegram {
    server: MockServer,
    telegram: Controller,
    client: TelegramClient,
}

async fn setup() -> Telegram {
    setup_with(256).await
}

async fn setup_with(event_capacity: usize) -> Telegram {
    let server = MockServer::start().await;
    let telegram = server.controller();
    telegram.add_user(SAM, "Sam", Some("Lee"));
    telegram.add_chat(MAIN, "supergroup", "Main");
    let options = TelegramOptions {
        base_url: server.base_url(),
        event_capacity,
        ..TelegramOptions::new(TOKEN)
    };
    let client = TelegramClient::connect(options).await.unwrap();
    Telegram { server, telegram, client }
}

fn main_chat() -> ConversationId {
    ConversationId::new(MAIN.to_string())
}

async fn next(stream: &mut EventStream) -> Event {
    tokio::time::timeout(Duration::from_secs(10), stream.next())
        .await
        .expect("an event in time")
        .expect("the stream is open")
}

async fn next_message(stream: &mut EventStream) -> Message {
    loop {
        match next(stream).await {
            Event::MessageAdded(message) => return *message,
            Event::MessageEdited(_) => panic!("expected a new message"),
            Event::Reconcile(reason) if reason != ReconcileReason::Startup => {
                panic!("nothing was missed, yet {reason:?}")
            }
            _ => {}
        }
    }
}

/// Reads until the stream ends; whether it said it was disconnected.
async fn ends(mut stream: EventStream) -> bool {
    let ended = async {
        let mut failed = false;
        while let Some(event) = stream.next().await {
            failed |= matches!(event, Event::Reconcile(ReconcileReason::Disconnected));
        }
        failed
    };
    tokio::time::timeout(Duration::from_secs(10), ended).await.unwrap()
}

fn emoji(reaction: &ReactionType) -> String {
    match reaction {
        ReactionType::Emoji { emoji } => emoji.clone(),
        other => format!("{other:?}"),
    }
}

#[async_trait]
impl Harness for Telegram {
    fn client(&self) -> &dyn MessagingClient {
        &self.client
    }
    async fn live(&self) -> EventStream {
        let stream = self.client.events().unwrap();
        self.telegram.polling().await;
        stream
    }
    fn conversation(&self) -> ConversationId {
        main_chat()
    }
    fn other(&self) -> UserId {
        SAM.to_string().into()
    }
    async fn receive(&self, text: &str) -> MessageId {
        self.telegram.post(MAIN, SAM, text).to_string().into()
    }
    async fn receive_edit(&self, message: &MessageId, text: &str) {
        self.telegram.edit(MAIN, message.as_str().parse().unwrap(), text);
    }
    async fn receive_reaction(&self, message: &MessageId, key: &str, added: bool) {
        let keys: &[&str] = if added { &[key] } else { &[] };
        self.telegram.react(MAIN, message.as_str().parse().unwrap(), SAM, keys);
    }
    async fn receive_file(&self, name: &str, mime_type: &str, bytes: &[u8]) -> MessageId {
        self.telegram.share_file(MAIN, SAM, name, mime_type, bytes).to_string().into()
    }
    fn stored(&self, conversation: &ConversationId) -> Vec<Stored> {
        let chat = conversation.as_str().parse().unwrap();
        self.telegram
            .messages(chat)
            .into_iter()
            .map(|posted| {
                let m = posted.message;
                let entities = m.entities.iter().chain(&m.caption_entities);
                let file =
                    |f: File| (f.file_name.unwrap(), self.telegram.file(&f.file_id).unwrap());
                Stored {
                    id: m.message_id.to_string(),
                    mentions: entities
                        .filter_map(|e| e.user.as_ref())
                        .map(|u| u.id.to_string())
                        .collect(),
                    text: m.text.or(m.caption).unwrap_or_default(),
                    from_self: m.from.is_some_and(|u| u.id == ME),
                    reply_to: m.reply_to_message.map(|p| p.message_id.to_string()),
                    files: m.document.into_iter().map(file).collect(),
                    reactions: posted
                        .reactions
                        .iter()
                        .map(|(reaction, by)| (emoji(reaction), by.to_string()))
                        .collect(),
                }
            })
            .collect()
    }
    fn send_attempts(&self) -> usize {
        let count = |method| self.telegram.controls().count("POST", method);
        count("/sendMessage") + count("/sendDocument") + count("/sendMediaGroup")
    }
    fn fail_next_send(&self, fault: SendFault) {
        match fault {
            SendFault::RateLimited => self.telegram.rate_limit_next("sendMessage", RETRY_AFTER),
            SendFault::Forbidden => self.telegram.refuse_next(
                "sendMessage",
                403,
                "Forbidden: bot was kicked from the supergroup chat",
            ),
            SendFault::LostResponse => {
                self.telegram.controls().fail_next("POST", "/sendMessage", Fault::LostResponse)
            }
        }
    }
    fn revoke(&self) {
        self.telegram.revoke();
    }
    fn typed(&self) -> bool {
        self.telegram.typing(MAIN) > 0
    }
    async fn drop_live(&self) {
        self.telegram.cut_polls();
    }
    fn traits(&self) -> Traits {
        Traits { live_deletes: false, reconciles: false, ..Traits::default() }
    }
}

#[tokio::test]
async fn passes_conformance() {
    conformance::run(setup).await;
}

#[tokio::test]
async fn a_bad_token_fails_to_connect() {
    let server = MockServer::start().await;
    for token in ["1:wrong", "no-colon", "1:a/../b", ""] {
        let options =
            TelegramOptions { base_url: server.base_url(), ..TelegramOptions::new(token) };
        let error = TelegramClient::connect(options).await.err().unwrap();
        assert_eq!(error.code, ErrorCode::Authentication);
    }
    assert_eq!(server.controller().controls().requests().len(), 1, "odd tokens are not sent");
}

#[tokio::test]
async fn a_conversation_is_described_before_its_first_message() {
    let t = setup().await;
    t.telegram.add_direct_chat(SAM);
    let mut live = t.live().await;
    t.telegram.post(SAM, SAM, "one");
    t.telegram.post(SAM, SAM, "two");
    let described = loop {
        match next(&mut live).await {
            Event::ConversationUpdated(conversation) => break conversation,
            Event::MessageAdded(_) => panic!("the message came first"),
            _ => {}
        }
    };
    assert_eq!(described.kind, ConversationKind::Direct);
    assert_eq!(described.title.as_deref(), Some("Sam Lee"));
    for text in ["one", "two"] {
        match next(&mut live).await {
            Event::MessageAdded(message) => assert_eq!(message.body.text, text),
            _ => panic!("described twice"),
        }
    }
}

#[tokio::test]
async fn topics_are_conversations_of_their_own() {
    let t = setup().await;
    let opener = t.telegram.post(MAIN, SAM, "opener");
    let mut live = t.live().await;
    next_message(&mut live).await;
    let parent = t.telegram.messages(MAIN).remove(0).message;
    t.telegram.post_with(MAIN, SAM, |m| {
        m.text = Some("in a topic".into());
        m.message_thread_id = Some(opener);
        m.is_topic_message = true;
        m.reply_to_message = Some(Box::new(parent));
    });
    let message = next_message(&mut live).await;
    assert_eq!(message.conversation.as_str(), format!("{MAIN}/{opener}"));
    assert!(message.reply_to.is_none(), "it answers nobody");
    t.client.send(&message.conversation, Draft::text("ok")).await.unwrap();
    let sent = t.telegram.messages(MAIN).pop().unwrap().message;
    assert_eq!(sent.message_thread_id, Some(opener));
}

#[tokio::test]
async fn several_files_share_one_text() {
    let t = setup().await;
    let file = |name: &str| OutboundAttachment {
        bytes: name.as_bytes().to_vec(),
        filename: name.into(),
        mime_type: "text/plain".into(),
    };
    let draft = Draft { attachments: vec![file("a"), file("b")], ..Draft::text("both") };
    let id = t.client.send(&main_chat(), draft).await.unwrap();
    let stored = t.stored(&main_chat());
    assert_eq!(stored[0].id, id.as_str());
    assert_eq!((stored[0].text.as_str(), stored[1].text.as_str()), ("both", ""));
    assert_eq!(stored[1].files, [("b".to_owned(), b"b".to_vec())]);
    // Its text is edited in place, and saving it unchanged is no error.
    for _ in 0..2 {
        t.client.edit(&main_chat(), &id, Draft::text("changed")).await.unwrap();
    }
    assert_eq!(t.stored(&main_chat())[0].text, "changed");
}

#[tokio::test]
async fn mentions_links_and_channel_posts_are_read() {
    let t = setup().await;
    t.telegram.add_chat(-100400, "channel", "News");
    let mut live = t.live().await;
    t.telegram.post_with(-100400, SAM, |m| {
        m.text = Some(format!("@{USERNAME} docs"));
        let entity = |kind: &str, offset, length| Entity {
            kind: kind.into(),
            offset,
            length,
            url: None,
            user: None,
        };
        m.entities = vec![
            entity("mention", 0, USERNAME.len() + 1),
            Entity {
                url: Some("https://a.b".into()),
                ..entity("text_link", USERNAME.len() + 2, 4)
            },
        ];
    });
    let message = next_message(&mut live).await;
    assert_eq!(message.body.text, format!("@{USERNAME} docs (https://a.b)"));
    assert_eq!(message.mentions.unwrap()[0].user.as_str(), ME.to_string());
    assert_eq!(message.author, Some(Author::App("-100400".into())));
    assert_eq!(message.author_name.as_deref(), Some("News"));
}

#[tokio::test]
async fn updates_it_does_not_know_are_confirmed_and_skipped() {
    let t = setup().await;
    let mut live = t.live().await;
    t.telegram.send_raw("message", json!({ "message_id": "not a number" }));
    t.telegram.post_with(MAIN, SAM, |_| {}); // Someone joined.
    t.telegram.post(MAIN, SAM, "hello");
    assert_eq!(next_message(&mut live).await.body.text, "hello");
    tokio::time::timeout(Duration::from_secs(10), async {
        while t.telegram.unconfirmed() > 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("everything read is confirmed");
}

#[tokio::test]
async fn a_slow_reader_loses_nothing() {
    let t = setup_with(1).await;
    for n in 0..150 {
        t.telegram.post(MAIN, SAM, &n.to_string());
    }
    let mut live = t.client.events().unwrap();
    for n in 0..150 {
        assert_eq!(next_message(&mut live).await.body.text, n.to_string());
    }
}

#[tokio::test]
async fn one_stream_at_a_time_and_the_next_goes_on_where_it_stopped() {
    let t = setup().await;
    let mut live = t.live().await;
    assert_eq!(t.client.events().err().unwrap().code, ErrorCode::Rejected);
    t.telegram.post(MAIN, SAM, "one");
    assert_eq!(next_message(&mut live).await.body.text, "one");
    drop(live);
    t.telegram.post(MAIN, SAM, "two");
    let mut live = loop {
        match t.client.events() {
            Ok(stream) => break stream,
            Err(_) => tokio::time::sleep(Duration::from_millis(10)).await,
        }
    };
    assert_eq!(next_message(&mut live).await.body.text, "two");
}

#[tokio::test]
async fn a_webhook_or_a_revoked_token_ends_the_stream() {
    let t = setup().await;
    t.telegram.set_webhook();
    assert!(ends(t.client.events().unwrap()).await);
    let t = setup().await;
    let live = t.live().await;
    t.telegram.revoke();
    assert!(ends(live).await);
    drop(t.server);
}

#[tokio::test]
async fn limits_and_odd_reactions_are_refused() {
    let t = setup().await;
    let chat = main_chat();
    let long = t.client.send(&chat, Draft::text("x".repeat(4097))).await.err().unwrap();
    assert_eq!((long.code, long.delivery), (ErrorCode::SizeLimit, Delivery::NotAttempted));
    let id = t.receive("x").await;
    let error = t.client.react(&chat, &id, Some("🦀")).await.err().unwrap();
    assert_eq!((error.code, error.delivery), (ErrorCode::Invalid, Delivery::Rejected));
    t.client.react(&chat, &id, Some("❤️")).await.unwrap();
    assert_eq!(t.stored(&chat)[0].reactions[0].0, "❤");
    let error = t.client.delete(&chat, &id).await.err().unwrap();
    assert_eq!(error.code, ErrorCode::Permission);
}
