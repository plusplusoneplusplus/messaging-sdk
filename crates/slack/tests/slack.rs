//! The Slack client against the mock workspace.
use messaging_core::*;
use messaging_testkit::conformance::{self, Harness, SendFault, Stored, RETRY_AFTER};
use messaging_testkit::Fault;
use slack::mock::{escape_text, Controller, MockServer, Posted, APP_TOKEN, ME, TOKEN};
use slack::wire::{self, Block, Element, Section};
use slack::{SlackClient, SlackOptions};
use std::time::Duration;

const SAM: &str = "U0SAM";
const MAIN: &str = "C0MAIN";

struct Slack {
    _server: MockServer,
    slack: Controller,
    client: SlackClient,
}

async fn setup() -> Slack {
    let server = MockServer::start().await;
    let slack = server.controller();
    slack.add_user(SAM, "Sam Lee");
    slack.add_channel(MAIN, "general", &[SAM]);
    let client = SlackClient::connect(SlackOptions {
        app_token: Some(APP_TOKEN.into()),
        base_url: server.base_url(),
        ..SlackOptions::new(TOKEN)
    })
    .await
    .unwrap();
    Slack { _server: server, slack, client }
}

async fn next(stream: &mut EventStream) -> Event {
    tokio::time::timeout(Duration::from_secs(10), stream.next())
        .await
        .expect("an event in time")
        .expect("the stream is open")
}

/// The next event that is about content.
async fn next_content(stream: &mut EventStream) -> Event {
    loop {
        match next(stream).await {
            Event::Status(_) | Event::Reconcile(_) => {}
            event => return event,
        }
    }
}

impl Slack {
    /// What people see: the blocks when there are any, or else the text.
    fn shown(&self, posted: &Posted) -> Stored {
        let mut out = Stored {
            id: posted.message.ts.clone(),
            from_self: posted.message.user.as_deref() == Some(ME),
            reply_to: posted.message.thread_ts.clone().filter(|root| *root != posted.message.ts),
            ..Stored::default()
        };
        for Block::RichText { elements } in &posted.blocks {
            for Section::RichTextSection { elements } in elements {
                for element in elements {
                    match element {
                        Element::Text { text } => out.text.push_str(text),
                        Element::User { user_id } => out.mentions.push(user_id.clone()),
                    }
                }
            }
        }
        for file in &posted.message.files {
            let (name, bytes) = self.slack.file(&file.id).unwrap();
            out.files.push((name.unwrap(), bytes));
        }
        for reaction in &posted.message.reactions {
            assert_eq!(reaction.name, "+1");
            out.reactions.extend(reaction.users.iter().map(|u| ("👍".to_owned(), u.clone())));
        }
        out
    }
}

#[async_trait]
impl Harness for Slack {
    fn client(&self) -> &dyn MessagingClient {
        &self.client
    }
    async fn live(&self) -> EventStream {
        let stream = self.client.events().unwrap();
        self.slack.connected(1).await;
        stream
    }
    fn conversation(&self) -> ConversationId {
        MAIN.into()
    }
    fn other(&self) -> UserId {
        SAM.into()
    }
    async fn receive(&self, text: &str) -> MessageId {
        self.slack.post(MAIN, SAM, &escape_text(text)).into()
    }
    async fn receive_edit(&self, message: &MessageId, text: &str) {
        self.slack.edit(MAIN, message.as_str(), &escape_text(text));
    }
    async fn receive_delete(&self, message: &MessageId) {
        self.slack.delete(MAIN, message.as_str());
    }
    async fn receive_reaction(&self, message: &MessageId, _: &str, added: bool) {
        self.slack.react(MAIN, message.as_str(), SAM, "+1", added);
    }
    async fn receive_file(&self, name: &str, mime_type: &str, bytes: &[u8]) -> MessageId {
        self.slack.share_file(MAIN, SAM, name, mime_type, bytes).into()
    }
    fn stored(&self, conversation: &ConversationId) -> Vec<Stored> {
        self.slack.messages(conversation.as_str()).iter().map(|m| self.shown(m)).collect()
    }
    fn send_attempts(&self) -> usize {
        let controls = self.slack.controls();
        controls.count("POST", "/api/chat.postMessage")
            + controls.count("POST", "/api/files.completeUploadExternal")
    }
    fn fail_next_send(&self, fault: SendFault) {
        match fault {
            SendFault::RateLimited => self.slack.rate_limit_next("chat.postMessage", RETRY_AFTER),
            SendFault::Forbidden => self.slack.refuse_next("chat.postMessage", "not_in_channel"),
            SendFault::LostResponse => self.slack.controls().fail_next(
                "POST",
                "/api/chat.postMessage",
                Fault::LostResponse,
            ),
        }
    }
    fn revoke(&self) {
        self.slack.revoke();
    }
    fn read_up_to(&self) -> Option<MessageId> {
        self.slack.read_up_to(MAIN).map(Into::into)
    }
    async fn drop_live(&self) {
        self.slack.drop_socket();
    }
}

#[tokio::test]
async fn passes_conformance() {
    conformance::run(setup).await;
}

#[tokio::test]
async fn a_bad_token_or_address_fails_to_connect() {
    let server = MockServer::start().await;
    let bad = SlackOptions { base_url: server.base_url(), ..SlackOptions::new("xoxp-wrong") };
    let error = SlackClient::connect(bad).await.err().unwrap();
    assert_eq!(error.code, ErrorCode::Authentication);
    let options = SlackOptions { base_url: server.base_url(), ..SlackOptions::new(TOKEN) };
    let bad = SlackOptions { app_token: Some("xapp-wrong".into()), ..options };
    let error = SlackClient::connect(bad).await.err().unwrap();
    assert_eq!(error.code, ErrorCode::Authentication);
    let plain = SlackOptions { base_url: "http://slack.com/api".into(), ..SlackOptions::new("x") };
    let error = SlackClient::connect(plain).await.err().unwrap();
    assert_eq!(error.code, ErrorCode::Configuration);
}

#[tokio::test]
async fn without_an_app_token_there_are_no_live_events() {
    let server = MockServer::start().await;
    let options = SlackOptions { base_url: server.base_url(), ..SlackOptions::new(TOKEN) };
    let client = SlackClient::connect(options).await.unwrap();
    assert!(!client.capabilities().live_messages);
    assert_eq!(client.events().err().unwrap().code, ErrorCode::Unsupported);
}

#[tokio::test]
async fn threads_read_newest_first_and_replies_go_to_the_parent() {
    let s = setup().await;
    let root = s.slack.post(MAIN, SAM, "root");
    let first = s.slack.reply(MAIN, &root, SAM, "one");
    // Answering a reply still lands in the parent's thread.
    let draft = Draft { reply_to: Some(first.clone().into()), ..Draft::text("two") };
    let second = s.client.send(&MAIN.into(), draft).await.unwrap();
    let thread = ConversationId::new(format!("{MAIN}/{root}"));
    let third = s.client.send(&thread, Draft::text("three")).await.unwrap();

    let page = s.client.messages(&thread, None).await.unwrap();
    let ids: Vec<_> = page.items.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, [third.as_str(), second.as_str(), &first, &root]);
    assert!(page.items[0].conversation == thread);
    assert_eq!(page.items[0].reply_to.as_ref().unwrap().as_str(), root);
    assert!(page.items[3].reply_to.is_none());
    let channel = s.client.messages(&MAIN.into(), None).await.unwrap();
    assert_eq!(channel.items.len(), 1, "a channel page leaves replies to the thread");
}

#[tokio::test]
async fn names_kinds_and_presence_are_filled_in() {
    let s = setup().await;
    s.slack.add_direct_message("D0SAM", SAM);
    s.slack.set_away(SAM);
    let mut rows = s.client.conversations(None).await.unwrap().items;
    rows.sort_by(|a, b| a.id.cmp(&b.id));
    assert_eq!(rows[0].kind, ConversationKind::Channel);
    assert_eq!(rows[0].title.as_deref(), Some("general"));
    assert_eq!(rows[1].kind, ConversationKind::Direct);
    assert_eq!(rows[1].title.as_deref(), Some("Sam Lee"));

    s.slack.post(MAIN, SAM, "hello <@U0ME>, see <https://a.b|the docs>");
    let message = s.client.messages(&MAIN.into(), None).await.unwrap().items.remove(0);
    assert_eq!(message.author_name.as_deref(), Some("Sam Lee"));
    assert_eq!(message.body.text, "hello @CoC, see the docs (https://a.b)");
    assert_eq!(message.mentions.unwrap()[0].user.as_str(), ME);
    // Names come from the cache after the first look-up.
    let lookups = s.slack.controls().count("POST", "/api/users.info");
    s.client.messages(&MAIN.into(), None).await.unwrap();
    assert_eq!(s.slack.controls().count("POST", "/api/users.info"), lookups);

    let presence = s.client.presence(&[SAM.into(), ME.into()]).await.unwrap();
    assert_eq!(presence[0].availability, Availability::Away);
    assert_eq!(presence[1].availability, Availability::Available);
}

#[tokio::test]
async fn system_notices_are_left_out_and_apps_are_apps() {
    let s = setup().await;
    let notice = |subtype: &str| wire::Message {
        subtype: Some(subtype.into()),
        text: "joined".into(),
        ..wire::Message::default()
    };
    s.slack.post_message(MAIN, notice("channel_join"));
    s.slack.post_message(
        MAIN,
        wire::Message {
            bot_id: Some("B0CI".into()),
            username: Some("CI".into()),
            ..notice("bot_message")
        },
    );
    let page = s.client.messages(&MAIN.into(), None).await.unwrap();
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].author, Some(Author::App("B0CI".into())));
    assert_eq!(page.items[0].author_name.as_deref(), Some("CI"));
}

#[tokio::test]
async fn members_slack_refuses_are_returned() {
    let s = setup().await;
    s.slack.add_user("U0ADA", "Ada");
    let main = MAIN.into();
    let failed = s.client.add_members(&main, &["U0ADA".into(), "U0GHOST".into()]).await.unwrap();
    assert_eq!(failed, [UserId::new("U0GHOST")]);
    assert_eq!(s.slack.members(MAIN), [ME, SAM, "U0ADA"]);
    assert!(s.client.remove_members(&main, &["U0ADA".into()]).await.unwrap().is_empty());
    assert_eq!(s.slack.members(MAIN), [ME, SAM]);
}

#[tokio::test]
async fn a_planned_refresh_misses_nothing_and_repeats_nothing() {
    let s = setup().await;
    let mut live = s.live().await;
    let first = s.slack.post(MAIN, SAM, "one");
    assert!(
        matches!(next_content(&mut live).await, Event::MessageAdded(m) if m.id.as_str() == first)
    );
    s.slack.ask_to_reconnect("refresh_requested");
    let second = s.slack.post(MAIN, SAM, "two");
    s.slack.connected(2).await;
    let third = s.slack.post(MAIN, SAM, "three");
    for expected in [second, third] {
        match next(&mut live).await {
            Event::MessageAdded(m) => assert_eq!(m.id.as_str(), expected),
            Event::Reconcile(reason) => panic!("nothing was missed, yet {reason:?}"),
            _ => panic!("expected a message"),
        }
    }
}

#[tokio::test]
async fn repeated_and_unknown_envelopes_are_acknowledged_once_delivered() {
    let s = setup().await;
    let mut live = s.live().await;
    let callback = |id: &str, ts: &str| wire::EventCallback {
        event_id: id.into(),
        event: wire::Event::Message(Box::new(wire::MessageEvent {
            channel: MAIN.into(),
            message: wire::Message {
                ts: ts.into(),
                user: Some(SAM.into()),
                ..wire::Message::default()
            },
            ..wire::MessageEvent::default()
        })),
    };
    s.slack.repeat_event(&callback("EvA", "1.000001"));
    s.slack.repeat_event(&callback("EvA", "1.000001"));
    s.slack.send_raw(r#"{"type":"slash_commands","envelope_id":"x","payload":{}}"#);
    s.slack.send_raw("not json");
    s.slack.repeat_event(&callback("EvB", "2.000001"));
    for expected in ["1.000001", "2.000001"] {
        match next_content(&mut live).await {
            Event::MessageAdded(m) => assert_eq!(m.id.as_str(), expected),
            _ => panic!("expected a message"),
        }
    }
    for _ in 0..100 {
        if s.slack.unanswered() == 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("an envelope was never acknowledged");
}

#[tokio::test]
async fn turning_socket_mode_off_ends_the_stream() {
    let s = setup().await;
    let mut live = s.live().await;
    assert_eq!(s.client.events().err().unwrap().code, ErrorCode::Rejected, "one at a time");
    s.slack.ask_to_reconnect("link_disabled");
    let ended = async {
        let mut disconnected = false;
        while let Some(event) = live.next().await {
            disconnected |= matches!(event, Event::Reconcile(ReconcileReason::Disconnected));
        }
        disconnected
    };
    assert!(tokio::time::timeout(Duration::from_secs(10), ended).await.unwrap());
    assert_eq!(s.slack.connections(), 1);
}

#[tokio::test]
async fn server_errors_on_a_write_leave_it_unknown() {
    let s = setup().await;
    s.slack.refuse_next("chat.postMessage", "internal_error");
    let error = s.client.send(&MAIN.into(), Draft::text("x")).await.err().unwrap();
    assert_eq!(error.delivery, Delivery::Unknown);
    // Reads can simply be tried again.
    s.slack.refuse_next("conversations.history", "internal_error");
    let error = s.client.messages(&MAIN.into(), None).await.err().unwrap();
    assert_eq!(error.delivery, Delivery::NotAttempted);
}
