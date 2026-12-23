//! The Discord client against the mock server.
use discord::mock::{escape_text, shown_text, Controller, MockServer, ME, TOKEN};
use discord::wire::channel_type;
use discord::{DiscordClient, DiscordOptions};
use messaging_core::*;
use messaging_testkit::conformance::{self, Harness, SendFault, Stored, Traits, RETRY_AFTER};
use messaging_testkit::Fault;
use std::time::Duration;

const SAM: &str = "200000000000000002";
const HOME: &str = "300000000000000003";
const MAIN: &str = "400000000000000004";
const SEND: &str = "/channels/400000000000000004/messages";

struct Discord {
    _server: MockServer,
    discord: Controller,
    client: DiscordClient,
}

async fn setup() -> Discord {
    setup_with(|_| {}).await
}

async fn setup_with(change: impl FnOnce(&mut DiscordOptions)) -> Discord {
    let server = MockServer::start().await;
    let discord = server.controller();
    discord.add_user(SAM, "Sam Lee");
    discord.add_server(HOME, "Home");
    discord.add_channel(HOME, MAIN, "general", channel_type::TEXT);
    let mut options = DiscordOptions { base_url: server.base_url(), ..DiscordOptions::new(TOKEN) };
    change(&mut options);
    let client = DiscordClient::connect(options).await.unwrap();
    Discord { _server: server, discord, client }
}

async fn next(stream: &mut EventStream) -> Event {
    tokio::time::timeout(Duration::from_secs(10), stream.next())
        .await
        .expect("an event in time")
        .expect("the stream is open")
}

/// The next new message; any reconcile on the way fails the test.
async fn next_message(stream: &mut EventStream) -> Message {
    loop {
        match next(stream).await {
            Event::MessageAdded(message) => return *message,
            Event::Reconcile(ReconcileReason::Startup) | Event::Status(_) => {}
            Event::Reconcile(reason) => panic!("nothing was missed, yet {reason:?}"),
            _ => panic!("expected a message"),
        }
    }
}

async fn list_all(client: &DiscordClient) -> Vec<Conversation> {
    let mut out = vec![];
    let mut cursor = None;
    loop {
        let page = client.conversations(cursor.as_ref()).await.unwrap();
        out.extend(page.items);
        match page.next {
            Some(next) => cursor = Some(next),
            None => return out,
        }
    }
}

#[async_trait]
impl Harness for Discord {
    fn client(&self) -> &dyn MessagingClient {
        &self.client
    }
    async fn live(&self) -> EventStream {
        let stream = self.client.events().unwrap();
        self.discord.connected(1, 0).await;
        stream
    }
    fn conversation(&self) -> ConversationId {
        MAIN.into()
    }
    fn other(&self) -> UserId {
        SAM.into()
    }
    async fn receive(&self, text: &str) -> MessageId {
        self.discord.post(MAIN, SAM, &escape_text(text)).into()
    }
    async fn receive_edit(&self, message: &MessageId, text: &str) {
        self.discord.edit(MAIN, message.as_str(), &escape_text(text));
    }
    async fn receive_delete(&self, message: &MessageId) {
        self.discord.delete(MAIN, message.as_str());
    }
    async fn receive_reaction(&self, message: &MessageId, key: &str, added: bool) {
        self.discord.react(MAIN, message.as_str(), SAM, key, added);
    }
    async fn receive_file(&self, name: &str, mime_type: &str, bytes: &[u8]) -> MessageId {
        self.discord.share_file(MAIN, SAM, name, mime_type, bytes).into()
    }
    fn stored(&self, conversation: &ConversationId) -> Vec<Stored> {
        let file =
            |f: &discord::wire::Attachment| (f.filename.clone(), self.discord.file(&f.id).unwrap());
        self.discord
            .messages(conversation.as_str())
            .iter()
            .map(|m| Stored {
                id: m.message.id.clone(),
                text: shown_text(&m.message),
                from_self: m.message.author.id == ME,
                reply_to: m.message.message_reference.clone().and_then(|r| r.message_id),
                mentions: m.message.mentions.iter().map(|u| u.id.clone()).collect(),
                files: m.message.attachments.iter().map(file).collect(),
                reactions: m.reactions.clone(),
            })
            .collect()
    }
    fn send_attempts(&self) -> usize {
        self.discord.controls().count("POST", "/messages")
    }
    fn fail_next_send(&self, fault: SendFault) {
        match fault {
            SendFault::RateLimited => self.discord.rate_limit_next("POST", SEND, RETRY_AFTER),
            SendFault::Forbidden => self.discord.refuse_next("POST", SEND, 403, 50013),
            SendFault::LostResponse => {
                self.discord.controls().fail_next("POST", SEND, Fault::LostResponse)
            }
        }
    }
    fn revoke(&self) {
        self.discord.revoke();
    }
    fn typed(&self) -> bool {
        self.discord.typing(MAIN) > 0
    }
    async fn drop_live(&self) {
        self.discord.drop_sockets();
    }
    fn traits(&self) -> Traits {
        Traits { reconciles: false, ..Traits::default() }
    }
}

#[tokio::test]
async fn passes_conformance() {
    conformance::run(setup).await;
}

#[tokio::test]
async fn a_bad_token_fails_to_connect() {
    let server = MockServer::start().await;
    let options = DiscordOptions { base_url: server.base_url(), ..DiscordOptions::new("wrong") };
    let error = DiscordClient::connect(options).await.err().unwrap();
    assert_eq!(error.code, ErrorCode::Authentication);
}

#[tokio::test]
async fn lists_channels_threads_and_known_direct_messages() {
    let d = setup().await;
    d.discord.add_channel(HOME, "5", "a thread", channel_type::PUBLIC_THREAD);
    d.discord.add_channel(HOME, "6", "a category", 4);
    d.discord.add_server("7", "Work");
    d.discord.add_channel("7", "8", "news", channel_type::ANNOUNCEMENT);
    d.discord.add_direct_message("9", SAM);
    let mut live = d.live().await;
    d.discord.post("9", SAM, "psst");
    assert_eq!(next_message(&mut live).await.body.text, "psst");

    let mut rows = list_all(&d.client).await;
    rows.sort_by(|a, b| a.id.as_str().cmp(b.id.as_str()));
    let shown: Vec<_> =
        rows.iter().map(|c| (c.id.as_str(), c.kind, c.title.as_deref().unwrap())).collect();
    assert!(
        shown
            == [
                (MAIN, ConversationKind::Channel, "Home / general"),
                ("5", ConversationKind::Thread, "Home / a thread"),
                ("8", ConversationKind::Channel, "Work / news"),
                ("9", ConversationKind::Direct, "Sam Lee"),
            ]
    );
    assert!(rows[3].last_activity.is_some());
    // Opening it again finds the same one.
    assert_eq!(d.client.open_direct(&SAM.into()).await.unwrap().as_str(), "9");
}

#[tokio::test]
async fn only_listed_people_are_notified() {
    let d = setup().await;
    let text = format!("@everyone <@{SAM}> @Sam Lee");
    d.client.send(&MAIN.into(), Draft::text(text.clone())).await.unwrap();
    let sent = d.discord.messages(MAIN).pop().unwrap();
    let allowed = sent.allowed_mentions.unwrap();
    assert!(allowed.parse.is_empty() && allowed.users.is_empty() && !allowed.replied_user);
    assert!(sent.message.mentions.is_empty());
    assert_eq!(shown_text(&sent.message), text);
}

#[tokio::test]
async fn notices_are_left_out_and_webhooks_are_apps() {
    let d = setup().await;
    d.discord.post_with(MAIN, SAM, "", |m| m.kind = 7);
    d.discord.post_with(MAIN, SAM, "built", |m| m.webhook_id = Some("77".into()));
    let page = d.client.messages(&MAIN.into(), None).await.unwrap();
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].author, Some(Author::App("77".into())));
}

#[tokio::test]
async fn previews_are_not_edits_and_bulk_deletes_are_deletes() {
    let d = setup().await;
    let mut live = d.live().await;
    let one = d.discord.post(MAIN, SAM, "https://a.b/x_y");
    let two = d.discord.post(MAIN, SAM, "two");
    assert_eq!(next_message(&mut live).await.body.text, "https://a.b/x_y");
    next_message(&mut live).await;
    d.discord.add_preview(MAIN, &one);
    d.discord.delete_many(MAIN, &[&one, &two]);
    for id in [one, two] {
        match next(&mut live).await {
            Event::MessageDeleted { message, .. } => assert_eq!(message.as_str(), id),
            _ => panic!("expected a deletion"),
        }
    }
}

#[tokio::test]
async fn a_servers_own_emoji_keep_their_id() {
    let d = setup().await;
    let id = d.discord.post(MAIN, SAM, "x");
    let (chat, message) = (MAIN.into(), id.into());
    d.client.react(&chat, &message, Some("wave:12")).await.unwrap();
    let read = d.client.messages(&chat, None).await.unwrap().items.remove(0);
    let reactions = read.reactions.unwrap();
    assert_eq!((reactions[0].key.as_str(), &reactions[0].users[..]), ("wave:12", &[ME.into()][..]));
    let error = d.client.react(&chat, &message, Some("shrug")).await.err().unwrap();
    assert_eq!((error.code, error.delivery), (ErrorCode::Invalid, Delivery::Rejected));
}

#[tokio::test]
async fn a_resumed_session_misses_nothing() {
    let d = setup().await;
    let mut live = d.live().await;
    d.discord.post(MAIN, SAM, "one");
    assert_eq!(next_message(&mut live).await.body.text, "one");
    d.discord.ask_to_reconnect();
    d.discord.post(MAIN, SAM, "two");
    d.discord.connected(1, 1).await;
    d.discord.post(MAIN, SAM, "three");
    assert_eq!(next_message(&mut live).await.body.text, "two");
    assert_eq!(next_message(&mut live).await.body.text, "three");
    assert_eq!(d.discord.sessions(), (1, 1));
    assert_eq!(d.discord.controls().count("GET", "/resume/"), 1, "resumed at the given address");
}

#[tokio::test]
async fn a_lost_session_starts_over_and_says_so() {
    let d = setup().await;
    let mut live = d.live().await;
    d.discord.post(MAIN, SAM, "one");
    next_message(&mut live).await;
    d.discord.drop_sockets();
    d.discord.forget_sessions();
    loop {
        if let Event::Reconcile(reason) = next(&mut live).await {
            assert_eq!(reason, ReconcileReason::Reconnected);
            break;
        }
    }
    assert_eq!(d.discord.sessions(), (2, 0));
}

#[tokio::test]
async fn silence_after_a_heartbeat_means_a_dead_connection() {
    let d = setup().await;
    d.discord.set_heartbeat(Duration::from_millis(100));
    d.discord.ignore_heartbeats(true);
    let _live = d.live().await;
    tokio::time::timeout(Duration::from_secs(10), d.discord.connected(1, 1)).await.unwrap();
}

#[tokio::test]
async fn a_missing_intent_ends_the_stream() {
    let d = setup().await;
    d.discord.allow_message_content(false);
    let mut live = d.client.events().unwrap();
    let ended = async {
        let mut failed = false;
        while let Some(event) = live.next().await {
            failed |= matches!(event, Event::Reconcile(ReconcileReason::Disconnected));
        }
        failed
    };
    assert!(tokio::time::timeout(Duration::from_secs(10), ended).await.unwrap());
    assert_eq!(d.discord.controls().count("GET", "/gateway/bot"), 1, "it did not try again");
}

#[tokio::test]
async fn without_the_intent_text_still_comes_when_mentioned() {
    let d = setup_with(|options| options.message_content = false).await;
    d.discord.allow_message_content(false);
    let mut live = d.live().await;
    d.discord.post(MAIN, SAM, "secret");
    d.discord.post(MAIN, SAM, &format!("<@{ME}> hello"));
    assert_eq!(next_message(&mut live).await.body.text, "");
    assert_eq!(next_message(&mut live).await.body.text, "@CoC hello");
}

#[tokio::test]
async fn limits_are_checked_before_sending() {
    let d = setup().await;
    let chat = MAIN.into();
    let long = d.client.send(&chat, Draft::text("x".repeat(2001))).await.err().unwrap();
    assert_eq!((long.code, long.delivery), (ErrorCode::SizeLimit, Delivery::NotAttempted));
    assert_eq!(d.send_attempts(), 0);
    d.discord.refuse_next("POST", SEND, 413, 40005);
    let error = d.client.send(&chat, Draft::text("x")).await.err().unwrap();
    assert_eq!((error.code, error.delivery), (ErrorCode::SizeLimit, Delivery::Rejected));
}
