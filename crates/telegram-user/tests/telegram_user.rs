//! The personal-account client against the mock Telegram server.
use grammers_tl_types::{enums, types};
use messaging_core::*;
use messaging_testkit::conformance::{self, Harness, SendFault, Stored, PNG, RETRY_AFTER};
use std::time::Duration;
use telegram_user::mock::{Controller, Fault, MockServer, API_HASH, API_ID, CODE, ME, PHONE};
use telegram_user::{
    CodeSent, Device, SignIn, SignInOptions, SignInStep, TelegramSession, TelegramUserClient,
};

const SAM: i64 = 7;
const SENDS: [&str; 3] = ["messages.sendMessage", "messages.sendMedia", "messages.sendMultiMedia"];

struct Telegram {
    server: MockServer,
    telegram: Controller,
    client: TelegramUserClient,
    main: &'static str,
}

fn device() -> Device {
    Device { name: "Test".into(), app_version: "1".into() }
}

async fn setup_in(main: &'static str) -> Telegram {
    let server = MockServer::start().await;
    let telegram = server.controller();
    telegram.add_user(SAM, "Sam Lee");
    if main != "u7" {
        telegram.add_group(main, "Main", &[SAM]);
    }
    telegram.post(main, SAM, "hello");
    let client = TelegramUserClient::connect(&server.session(), &device()).await.unwrap();
    Telegram { server, telegram, client, main }
}

async fn next(stream: &mut EventStream) -> Event {
    tokio::time::timeout(Duration::from_secs(10), stream.next())
        .await
        .expect("an event in time")
        .expect("the stream is open")
}

/// The next event that is not about the connection.
async fn next_content(stream: &mut EventStream) -> Event {
    loop {
        match next(stream).await {
            Event::Status(_) | Event::Reconcile(_) => {}
            event => return event,
        }
    }
}

async fn until(stream: &mut EventStream, wanted: fn(&Event) -> bool) -> Event {
    loop {
        let event = next(stream).await;
        if wanted(&event) {
            return event;
        }
    }
}

fn number(id: &MessageId) -> i32 {
    id.as_str().parse().unwrap()
}

fn refused<T>(result: Result<T>) -> MessagingError {
    result.err().expect("should have failed")
}

#[async_trait]
impl Harness for Telegram {
    fn client(&self) -> &dyn MessagingClient {
        &self.client
    }
    async fn live(&self) -> EventStream {
        let mut stream = self.client.events().unwrap();
        until(&mut stream, |event| matches!(event, Event::Reconcile(_))).await;
        stream
    }
    fn conversation(&self) -> ConversationId {
        self.main.into()
    }
    fn other(&self) -> UserId {
        SAM.to_string().into()
    }
    async fn receive(&self, text: &str) -> MessageId {
        self.telegram.post(self.main, SAM, text).to_string().into()
    }
    async fn receive_edit(&self, message: &MessageId, text: &str) {
        self.telegram.edit(self.main, number(message), text);
    }
    async fn receive_delete(&self, message: &MessageId) {
        self.telegram.delete(self.main, number(message));
    }
    async fn receive_reaction(&self, message: &MessageId, key: &str, added: bool) {
        self.telegram.react(self.main, number(message), SAM, added.then_some(key));
    }
    async fn receive_file(&self, name: &str, mime_type: &str, bytes: &[u8]) -> MessageId {
        self.telegram.share_file(self.main, SAM, name, mime_type, bytes).to_string().into()
    }
    fn stored(&self, conversation: &ConversationId) -> Vec<Stored> {
        let sent = self.telegram.sent(conversation.as_str()).into_iter();
        // Telegram does not keep a photo's name.
        sent.map(|m| Stored {
            id: m.id.to_string(),
            text: m.text,
            from_self: m.from_self,
            reply_to: m.reply_to.map(|id| id.to_string()),
            mentions: m.mentions.iter().map(i64::to_string).collect(),
            files: m.file.into_iter().map(|bytes| ("dot.png".into(), bytes)).collect(),
            reactions: m.reactions.into_iter().map(|(key, who)| (key, who.to_string())).collect(),
        })
        .collect()
    }
    fn send_attempts(&self) -> usize {
        SENDS.iter().map(|name| self.telegram.count(name)).sum()
    }
    fn fail_next_send(&self, fault: SendFault) {
        let fault = match fault {
            SendFault::RateLimited => Fault::rate_limit(RETRY_AFTER),
            SendFault::Forbidden => Fault::error(403, "CHAT_WRITE_FORBIDDEN"),
            SendFault::LostResponse => Fault::LostResponse,
        };
        self.telegram.fail_next(&SENDS, fault);
    }
    fn revoke(&self) {
        self.telegram.revoke();
    }
    fn read_up_to(&self) -> Option<MessageId> {
        Some(self.telegram.read_up_to(self.main).to_string().into())
    }
    fn typed(&self) -> bool {
        self.telegram.typed(self.main) > 0
    }
    async fn drop_live(&self) {
        self.telegram.drop_connections();
    }
    /// Telegram repeats what was missed.
    fn traits(&self) -> conformance::Traits {
        conformance::Traits { reconciles: false, ..Default::default() }
    }
}

#[tokio::test]
async fn passes_conformance_in_a_direct_chat() {
    conformance::run(|| setup_in("u7")).await;
}

#[tokio::test]
async fn passes_conformance_in_a_small_group() {
    conformance::run(|| setup_in("g8")).await;
}

#[tokio::test]
async fn passes_conformance_in_a_large_group() {
    conformance::run(|| setup_in("c9")).await;
}

fn options(server: &MockServer) -> SignInOptions {
    SignInOptions {
        api_id: API_ID,
        api_hash: API_HASH.into(),
        phone: PHONE.into(),
        device: device(),
        mock: Some(server.address()),
    }
}

#[tokio::test]
async fn signs_in_with_a_code_and_keeps_the_session() {
    let server = MockServer::start().await;
    server.controller().revoke();
    // The first data centre sends the client to the account's own.
    let sign_in = SignIn::start(options(&server)).await.unwrap();
    assert_eq!(sign_in.code_sent(), CodeSent::App);
    assert_eq!(refused(sign_in.code("11111").await).code, ErrorCode::Invalid);
    let SignInStep::Done(session) = sign_in.code(&format!(" {CODE} ")).await.unwrap() else {
        panic!("no password was set")
    };
    drop(sign_in);
    let secret = session.to_secret();
    assert!(secret.len() < 2560, "Windows keeps no longer secret");
    let session = TelegramSession::from_secret(&secret).unwrap();
    let client = TelegramUserClient::connect(&session, &device()).await.unwrap();
    let account = client.account();
    assert_eq!((account.provider, account.id.as_str()), ("telegram", "1000"));
    assert_eq!(account.display_name.as_deref(), Some("Mock Me"));
    client.sign_out().await.unwrap();
    assert!(!server.controller().is_signed_in());
    let error = refused(TelegramUserClient::connect(&session, &device()).await);
    assert_eq!(error.code, ErrorCode::Authentication);
}

#[tokio::test]
async fn signs_in_with_a_password() {
    let server = MockServer::start().await;
    server.controller().revoke();
    server.controller().set_password("correct horse");
    let sign_in = SignIn::start(options(&server)).await.unwrap();
    let SignInStep::Password { hint } = sign_in.code(CODE).await.unwrap() else {
        panic!("the account has a password")
    };
    assert_eq!(hint.as_deref(), Some("the usual"));
    assert_eq!(refused(sign_in.password("wrong").await).code, ErrorCode::Invalid);
    assert!(!server.controller().is_signed_in());
    let step = sign_in.password("correct horse").await.unwrap();
    assert!(matches!(step, SignInStep::Done(_)));
    assert!(server.controller().is_signed_in());
}

#[tokio::test]
async fn a_sign_in_says_what_is_wrong() {
    let server = MockServer::start().await;
    let phone = SignInOptions { phone: "+1".into(), ..options(&server) };
    assert_eq!(refused(SignIn::start(phone).await).code, ErrorCode::Invalid);
    let app = SignInOptions { api_hash: "x".into(), ..options(&server) };
    assert_eq!(refused(SignIn::start(app).await).code, ErrorCode::Configuration);
    let wait = Fault::rate_limit(Duration::from_secs(30));
    server.controller().fail_next(&["auth.sendCode"], wait);
    let error = refused(SignIn::start(options(&server)).await);
    assert_eq!((error.code, error.retry_after_ms), (ErrorCode::RateLimited, Some(30_000)));
    let sign_in = SignIn::start(options(&server)).await.unwrap();
    server.controller().fail_next(&["auth.signIn"], Fault::error(400, "PHONE_CODE_EXPIRED"));
    assert_eq!(refused(sign_in.code(CODE).await).code, ErrorCode::Timeout);
    for secret in ["", "{}", r#"{"api_id":1,"dc":2,"key":"AAAA"}"#] {
        assert_eq!(refused(TelegramSession::from_secret(secret)).code, ErrorCode::Configuration);
    }
}

#[tokio::test]
async fn chats_have_names_kinds_and_state() {
    let t = setup_in("u7").await;
    t.telegram.add_group("g8", "Plans", &[SAM]);
    t.telegram.add_group("c9", "Big", &[SAM]);
    t.telegram.add_broadcast("c10", "News");
    t.telegram.post("c10", ME, "sponsored elsewhere");
    t.telegram.add_user(ME, "Mock Me");
    t.telegram.post("u1000", ME, "a note");
    t.telegram.post("g8", SAM, "one");
    t.telegram.post("c9", ME, "two");
    t.telegram.arrange("g8", true, false, true);
    t.telegram.arrange("c9", false, true, false);
    let rows = t.client.conversations(None).await.unwrap().items;
    let shown: Vec<_> =
        rows.iter().map(|c| (c.id.as_str(), c.kind, c.title.as_deref().unwrap())).collect();
    use ConversationKind::*;
    let expected = [
        ("g8", Group, "Plans"),
        ("c9", Group, "Big"),
        ("u1000", SelfNotes, "Mock Me"),
        ("u7", Direct, "Sam Lee"),
    ];
    assert_eq!(shown, expected, "the broadcast channel is left out");
    assert_eq!((rows[0].pinned, rows[0].muted), (Some(true), Some(true)));
    assert_eq!((rows[1].archived, rows[1].unread), (Some(true), Some(false)));
    assert_eq!((rows[3].unread_count, rows[3].muted), (Some(1), Some(false)));
    let last = rows[0].last_message.as_ref().unwrap();
    assert_eq!((last.body.text.as_str(), last.author_name.as_deref()), ("one", Some("Sam Lee")));
    t.client.mark_read(&"u7".into(), &rows[3].last_message.as_ref().unwrap().id).await.unwrap();
    let row = t.client.conversation(&"u7".into()).await.unwrap();
    assert_eq!((row.unread, row.unread_count), (Some(false), Some(0)));
    assert!(row.read_up_to.is_some());
    for id in ["c10", "u8", "x7", "u07", "u-7", "u"] {
        let code = refused(t.client.messages(&id.into(), None).await).code;
        assert!(matches!(code, ErrorCode::NotFound | ErrorCode::Invalid), "{id}: {code:?}");
    }
}

#[tokio::test]
async fn long_chat_lists_come_in_pages() {
    let t = setup_in("u7").await;
    for id in 100..350 {
        t.telegram.add_user(id, "Someone");
        t.telegram.post(&format!("u{id}"), id, "hi");
    }
    t.telegram.arrange("u120", true, false, false);
    let mut seen = std::collections::HashSet::new();
    let mut cursor = None;
    loop {
        let page = t.client.conversations(cursor.as_ref()).await.unwrap();
        for row in page.items {
            assert!(seen.insert(row.id.to_string()), "{} came twice", row.id);
        }
        cursor = page.next;
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(seen.len(), 251);
    // A client that never listed them finds one by its id.
    let fresh = TelegramUserClient::connect(&t.server.session(), &device()).await.unwrap();
    fresh.send(&"u101".into(), Draft::text("hello")).await.unwrap();
}

#[tokio::test]
async fn text_keeps_links_mentions_and_stand_ins() {
    let t = setup_in("g8").await;
    t.telegram.set_username(SAM, "sam_lee");
    t.client.conversations(None).await.unwrap();
    let post = |text: &str, more: &dyn Fn(&mut types::Message)| {
        t.telegram.post_with("g8", SAM, text, more).to_string()
    };
    let link = |offset, length| {
        let url = "https://example.com/a".to_owned();
        enums::MessageEntity::from(types::MessageEntityTextUrl { offset, length, url })
    };
    post("👋 see here", &|m| m.entities = Some(vec![link(7, 4)]));
    post("ask @sam_lee", &|m| {
        let mention = types::MessageEntityMention { offset: 4, length: 8 };
        m.entities = Some(vec![mention.into()]);
        m.mentioned = true;
    });
    post("", &|m| {
        let dice =
            types::MessageMediaDice { value: 3, emoticon: "🎲".into(), game_outcome: None };
        m.media = Some(dice.into());
    });
    post("in a topic", &|m| m.reply_to = Some(reply(1, true, None)));
    post("answer in a topic", &|m| m.reply_to = Some(reply(1, true, Some(2))));
    t.telegram.rename("g8", "New name");
    let page = t.client.messages(&"g8".into(), None).await.unwrap().items;
    let texts: Vec<_> = page.iter().rev().skip(1).map(|m| m.body.text.as_str()).collect();
    assert_eq!(
        texts,
        [
            "👋 see here (https://example.com/a)",
            "ask @sam_lee",
            "🎲",
            "in a topic",
            "answer in a topic"
        ],
        "a new name is no message"
    );
    let mentions: Vec<_> =
        page[3].mentions.as_ref().unwrap().iter().map(|m| m.user.as_str()).collect();
    assert_eq!(mentions, ["7", "1000"]);
    assert_eq!((page[1].reply_to.clone(), page[0].reply_to.clone()), (None, Some("1".into())));
}

fn reply(to: i32, forum_topic: bool, top: Option<i32>) -> enums::MessageReplyHeader {
    types::MessageReplyHeader {
        reply_to_scheduled: false,
        forum_topic,
        quote: false,
        reply_to_ephemeral: false,
        reply_to_msg_id: Some(to),
        reply_to_peer_id: None,
        reply_from: None,
        reply_media: None,
        reply_to_top_id: top,
        quote_text: None,
        quote_entities: None,
        quote_offset: None,
        todo_item_id: None,
        poll_option: None,
        quote_rich: None,
    }
    .into()
}

fn picture(name: &str, mime_type: &str, bytes: Vec<u8>) -> OutboundAttachment {
    OutboundAttachment { bytes, filename: name.into(), mime_type: mime_type.into() }
}

#[tokio::test]
async fn several_files_go_as_one_album() {
    let t = setup_in("u7").await;
    let chat = &"u7".into();
    let png = |name: &str| picture(name, "image/png", PNG.to_vec());
    let draft = Draft { attachments: vec![png("a.png"), png("b.png")], ..Draft::text("two") };
    let id = t.client.send(chat, draft).await.unwrap();
    let sent = t.telegram.sent("u7");
    let [.., first, second] = sent.as_slice() else { panic!("two messages") };
    assert_eq!((first.id.to_string(), first.text.as_str()), (id.to_string(), "two"));
    assert!(second.file.is_some() && second.from_self);
    // A file among pictures makes all of them files.
    let text = picture("c.txt", "text/plain", b"text".to_vec());
    let draft = Draft { attachments: vec![png("a.png"), text], ..Draft::default() };
    t.client.send(chat, draft).await.unwrap();
    let page = t.client.messages(chat, None).await.unwrap().items;
    let file = &page[0].attachments[0];
    assert_eq!((file.name.as_deref(), file.kind), (Some("c.txt"), AttachmentKind::File));
    assert_eq!(page[1].attachments[0].name.as_deref(), Some("a.png"));
    let many = vec![png("a.png"); 11];
    let error = refused(t.client.send(chat, Draft { attachments: many, ..Draft::default() }).await);
    assert_eq!(error.code, ErrorCode::Invalid);
}

#[tokio::test]
async fn large_files_go_and_come_in_parts() {
    let t = setup_in("u7").await;
    let chat = &"u7".into();
    for size in [512 * 1024 * 3, 11 * 1024 * 1024 + 5] {
        let bytes: Vec<u8> = (0..size).map(|n: usize| (n * 31 % 251) as u8).collect();
        let file = picture("big.bin", "application/octet-stream", bytes.clone());
        let draft = Draft { attachments: vec![file], ..Draft::default() };
        let id = t.client.send(chat, draft).await.unwrap();
        let page = t.client.messages(chat, None).await.unwrap().items;
        let file = page[0].attachments[0].id.clone().unwrap();
        let read = t.client.download_attachment(chat, &id, &file, size).await.unwrap();
        assert!(read == bytes, "the file changed on the way");
        let error = refused(t.client.download_attachment(chat, &id, "p1", size).await);
        assert_eq!(error.code, ErrorCode::NotFound);
    }
}

#[tokio::test]
async fn live_events_tell_of_typing_reading_and_changes() {
    let t = setup_in("u7").await;
    t.telegram.add_group("g8", "Plans", &[SAM]);
    t.telegram.add_broadcast("c10", "News");
    let mut live = t.live().await;
    t.telegram.post("c10", ME, "not shown");
    t.telegram.type_in("g8", SAM);
    let Event::Typing { conversation, user } = next_content(&mut live).await else { panic!() };
    assert_eq!((conversation.as_str(), user.as_str()), ("g8", "7"));
    let id = t.client.send(&"u7".into(), Draft::text("read me")).await.unwrap();
    let Event::MessageAdded(mine) = next_content(&mut live).await else { panic!() };
    assert!(mine.id == id && mine.from_self && mine.body.text == "read me");
    t.telegram.read("u7", number(&id));
    let Event::Read { user, up_to, .. } = next_content(&mut live).await else { panic!() };
    assert!(user.as_str() == "7" && up_to == id);
    t.telegram.rename("g8", "Other plans");
    let Event::ConversationChanged { conversation, .. } = next_content(&mut live).await else {
        panic!()
    };
    assert_eq!(conversation.as_str(), "g8");
    assert_eq!(
        t.client.conversation(&"g8".into()).await.unwrap().title.as_deref(),
        Some("Other plans")
    );
    assert!(refused(t.client.events()).code == ErrorCode::Invalid, "a second stream");
    drop(live);
    tokio::time::sleep(Duration::from_millis(50)).await;
    t.live().await;
}

#[tokio::test]
async fn an_absence_too_long_to_repeat_says_to_read_again() {
    for main in ["u7", "c9"] {
        let t = setup_in(main).await;
        let mut live = t.live().await;
        t.telegram.post(main, SAM, "first");
        until(&mut live, |event| matches!(event, Event::MessageAdded(_))).await;
        t.telegram.fail_next(&["updates.getDifference"], Fault::error(500, "INTERNAL"));
        t.telegram.drop_connections();
        t.telegram.post(main, SAM, "missed");
        t.telegram.forget_changes();
        until(&mut live, |event| match event {
            Event::MessageAdded(_) => panic!("the mock forgot it"),
            Event::Reconcile(reason) => *reason == ReconcileReason::Gap,
            Event::ConversationChanged { conversation, .. } => conversation.as_str() == "c9",
            _ => false,
        })
        .await;
        let id = t.telegram.post(main, SAM, "after");
        let event = until(&mut live, |event| matches!(event, Event::MessageAdded(_))).await;
        let Event::MessageAdded(message) = event else { unreachable!() };
        assert_eq!(message.id.as_str(), id.to_string());
    }
}

#[tokio::test]
async fn an_ended_sign_in_ends_the_stream() {
    let t = setup_in("u7").await;
    let mut live = t.live().await;
    t.telegram.revoke();
    t.telegram.drop_connections();
    until(&mut live, |event| matches!(event, Event::Reconcile(ReconcileReason::Disconnected)))
        .await;
    assert!(live.next().await.is_none());
}

#[tokio::test]
async fn refused_writes_change_nothing() {
    let t = setup_in("u7").await;
    let chat = &"u7".into();
    let theirs = t.telegram.post("u7", SAM, "theirs").to_string().into();
    let error = refused(t.client.edit(chat, &theirs, Draft::text("mine")).await);
    assert_eq!((error.code, error.delivery), (ErrorCode::Permission, Delivery::Rejected));
    assert_eq!(refused(t.client.delete(chat, &"999".into()).await).code, ErrorCode::NotFound);
    assert_eq!(refused(t.client.delete(chat, &"x".into()).await).code, ErrorCode::Invalid);
    let long = Draft::text("a".repeat(5000));
    assert_eq!(refused(t.client.send(chat, long).await).code, ErrorCode::SizeLimit);
    let mine = t.client.send(chat, Draft::text("same")).await.unwrap();
    t.client.edit(chat, &mine, Draft::text("same")).await.unwrap();
    // The app's picker marks some emoji; Telegram takes them bare.
    t.client.react(chat, &theirs, Some("❤️")).await.unwrap();
}
