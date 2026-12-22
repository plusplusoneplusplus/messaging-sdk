//! The Matrix client against the mock homeserver.
use matrix::mock::{Controller, MockServer, ME, TOKEN};
use matrix::wire::{kind, Content, PresenceStatus};
use matrix::{MatrixClient, MatrixOptions};
use messaging_core::*;
use messaging_testkit::conformance::{self, Harness, SendFault, Stored, Traits, PNG, RETRY_AFTER};
use messaging_testkit::Fault;
use serde_json::json;
use std::time::Duration;

const SAM: &str = "@sam:mock.test";
const MAIN: &str = "!main:mock.test";
const SEND: &str = "/send/m.room.message/";

struct Matrix {
    _server: MockServer,
    matrix: Controller,
    client: MatrixClient,
}

async fn setup() -> Matrix {
    let server = MockServer::start().await;
    let matrix = server.controller();
    matrix.add_user(SAM, "Sam Lee");
    matrix.add_room(MAIN, Some("Main"), &[SAM]);
    let client = MatrixClient::connect(MatrixOptions::new(server.base_url(), TOKEN)).await.unwrap();
    Matrix { _server: server, matrix, client }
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

#[async_trait]
impl Harness for Matrix {
    fn client(&self) -> &dyn MessagingClient {
        &self.client
    }
    async fn live(&self) -> EventStream {
        let stream = self.client.events().unwrap();
        self.matrix.syncing().await;
        stream
    }
    fn conversation(&self) -> ConversationId {
        MAIN.into()
    }
    fn other(&self) -> UserId {
        SAM.into()
    }
    async fn receive(&self, text: &str) -> MessageId {
        self.matrix.post(MAIN, SAM, text).into()
    }
    async fn receive_edit(&self, message: &MessageId, text: &str) {
        self.matrix.edit(MAIN, SAM, message.as_str(), text);
    }
    async fn receive_delete(&self, message: &MessageId) {
        self.matrix.delete(MAIN, SAM, message.as_str());
    }
    async fn receive_reaction(&self, message: &MessageId, key: &str, added: bool) {
        if added {
            self.matrix.react(MAIN, SAM, message.as_str(), key);
            return;
        }
        let mut events = self.matrix.events(MAIN).into_iter().rev();
        let reaction = events.find(|e| e.kind == kind::REACTION && e.sender == SAM).unwrap();
        self.matrix.delete(MAIN, SAM, &reaction.event_id);
    }
    async fn receive_file(&self, name: &str, mime_type: &str, bytes: &[u8]) -> MessageId {
        self.matrix.share_file(MAIN, SAM, name, mime_type, bytes).into()
    }
    /// Applies edits and reactions the way Matrix clients do.
    fn stored(&self, conversation: &ConversationId) -> Vec<Stored> {
        let mut out: Vec<Stored> = vec![];
        for event in self.matrix.events(conversation.as_str()) {
            let content: Content = serde_json::from_value(event.content).unwrap();
            let relates = content.relates_to.clone().unwrap_or_default();
            let target = out.iter().position(|m| Some(&m.id) == relates.event_id.as_ref());
            match (event.kind.as_str(), target) {
                (kind::REACTION, Some(at)) => {
                    out[at].reactions.push((relates.key.unwrap(), event.sender))
                }
                (kind::MESSAGE, Some(at)) if content.new_content.is_some() => {
                    out[at].text = content.new_content.unwrap().body.unwrap();
                }
                (kind::MESSAGE, _) if content.msgtype.is_some() => {
                    let body = content.body.unwrap();
                    let file = content.url.map(|url| self.matrix.file(&url).unwrap());
                    let name = content.filename.unwrap_or_else(|| body.clone());
                    out.push(Stored {
                        id: event.event_id,
                        text: if file.is_some() && name == body { String::new() } else { body },
                        from_self: event.sender == ME,
                        reply_to: relates.in_reply_to.map(|r| r.event_id),
                        mentions: content.mentions.unwrap_or_default().user_ids,
                        files: file.into_iter().map(|bytes| (name.clone(), bytes)).collect(),
                        reactions: vec![],
                    });
                }
                _ => {}
            }
        }
        out
    }
    fn send_attempts(&self) -> usize {
        self.matrix.controls().count("PUT", SEND)
    }
    fn fail_next_send(&self, fault: SendFault) {
        match fault {
            SendFault::RateLimited => self.matrix.rate_limit_next("PUT", SEND, RETRY_AFTER),
            SendFault::Forbidden => self.matrix.refuse_next("PUT", SEND, 403, "M_FORBIDDEN"),
            SendFault::LostResponse => {
                self.matrix.controls().fail_next("PUT", SEND, Fault::LostResponse)
            }
        }
    }
    fn revoke(&self) {
        self.matrix.revoke();
    }
    fn read_up_to(&self) -> Option<MessageId> {
        self.matrix.read_up_to(MAIN).map(Into::into)
    }
    fn typed(&self) -> bool {
        self.matrix.typing(MAIN) > 0
    }
    async fn drop_live(&self) {
        self.matrix.cut_syncs();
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
async fn a_bad_token_or_address_fails_to_connect() {
    let server = MockServer::start().await;
    let error = MatrixClient::connect(MatrixOptions::new(server.base_url(), "wrong")).await;
    assert_eq!(error.err().unwrap().code, ErrorCode::Authentication);
    let error = MatrixClient::connect(MatrixOptions::new("http://matrix.org", TOKEN)).await;
    assert_eq!(error.err().unwrap().code, ErrorCode::Configuration);
}

#[tokio::test]
async fn encrypted_rooms_are_never_written_to() {
    let m = setup().await;
    m.matrix.encrypt(MAIN);
    let id = m.matrix.post_event(MAIN, SAM, kind::ENCRYPTED, json!({ "ciphertext": "x" }));
    let error = m.client.send(&MAIN.into(), Draft::text("secret")).await.err().unwrap();
    assert_eq!((error.code, error.delivery), (ErrorCode::Unsupported, Delivery::NotAttempted));
    let file = OutboundAttachment {
        bytes: PNG.to_vec(),
        filename: "a.png".into(),
        mime_type: "image/png".into(),
    };
    let draft = Draft { attachments: vec![file], ..Draft::text("") };
    assert!(m.client.send(&MAIN.into(), draft).await.is_err());
    let error = m.client.edit(&MAIN.into(), &id.into(), Draft::text("secret")).await;
    assert_eq!(error.err().unwrap().code, ErrorCode::Unsupported);
    let controls = m.matrix.controls();
    assert_eq!(controls.count("PUT", "/send/") + controls.count("POST", "/upload"), 0);
    // What others write there is at least visible.
    let page = m.client.messages(&MAIN.into(), None).await.unwrap();
    assert_eq!(page.items[0].body.text, "🔒 Encrypted message");
}

#[tokio::test]
async fn rooms_have_names_kinds_and_unread_counts() {
    let m = setup().await;
    m.matrix.add_direct_message("!dm:mock.test", SAM);
    m.matrix.add_space("!space:mock.test", "Space");
    m.matrix.invite("!new:mock.test", SAM);
    m.matrix.post(MAIN, SAM, "one");
    m.matrix.post("!dm:mock.test", SAM, "two");
    let rooms = m.client.conversations(None).await.unwrap().items;
    assert_eq!(rooms.len(), 2, "a space is no conversation and an invitation is none yet");
    assert_eq!(rooms[0].kind, ConversationKind::Direct);
    assert_eq!(rooms[0].title.as_deref(), Some("Sam Lee"));
    let last = rooms[0].last_message.as_ref().unwrap();
    assert_eq!((last.body.text.as_str(), last.author_name.as_deref()), ("two", Some("Sam Lee")));
    assert_eq!(rooms[1].title.as_deref(), Some("Main"));
    assert_eq!((rooms[1].kind, rooms[1].unread_count), (ConversationKind::Group, Some(1)));

    let mut live = m.live().await;
    let invited = m.client.invitations().await.unwrap();
    assert_eq!(invited, [ConversationId::new("!new:mock.test")]);
    m.client.join(&invited[0]).await.unwrap();
    match next_content(&mut live).await {
        Event::ConversationUpdated(c) => assert_eq!(c.id, invited[0]),
        _ => panic!("expected the new room"),
    }
    assert!(m.client.invitations().await.unwrap().is_empty());
}

#[tokio::test]
async fn history_applies_edits_and_reactions_across_pages() {
    let m = setup().await;
    let first = m.matrix.post(MAIN, SAM, "first");
    let gone = m.matrix.post(MAIN, SAM, "gone");
    for n in 0..150 {
        m.matrix.post(MAIN, SAM, &n.to_string());
    }
    m.matrix.react(MAIN, SAM, &first, "🎉");
    m.client.react(&MAIN.into(), &first.clone().into(), Some("🎉")).await.unwrap();
    m.matrix.edit(MAIN, SAM, &first, "older edit");
    m.matrix.edit(MAIN, SAM, &first, "changed");
    m.matrix.delete(MAIN, SAM, &gone);
    let newest = m.client.messages(&MAIN.into(), None).await.unwrap();
    let older = m.client.messages(&MAIN.into(), newest.next.as_ref()).await.unwrap();
    assert!(older.next.is_none());
    assert_eq!(newest.items.len() + older.items.len(), 151, "deleted messages are left out");
    let message = older.items.last().unwrap();
    assert_eq!((message.id.as_str(), message.body.text.as_str()), (first.as_str(), "changed"));
    assert!(message.edited_at.is_some());
    let reactions = message.reactions.as_ref().unwrap();
    assert_eq!(reactions.len(), 1);
    assert_eq!(reactions[0].users, [UserId::new(SAM), UserId::new(ME)]);
    // Reacting twice is fine.
    m.client.react(&MAIN.into(), &first.into(), Some("🎉")).await.unwrap();
}

#[tokio::test]
async fn an_edited_caption_keeps_its_file_and_reply() {
    let m = setup().await;
    let question = m.receive("which?").await;
    let file = OutboundAttachment {
        bytes: PNG.to_vec(),
        filename: "a.png".into(),
        mime_type: "image/png".into(),
    };
    let draft =
        Draft { attachments: vec![file], reply_to: Some(question.clone()), ..Draft::text("this") };
    let id = m.client.send(&MAIN.into(), draft).await.unwrap();
    m.client.edit(&MAIN.into(), &id, Draft::text("this one")).await.unwrap();
    let message = m.client.messages(&MAIN.into(), None).await.unwrap().items.remove(0);
    assert_eq!((message.id, message.body.text.as_str()), (id, "this one"));
    assert_eq!(message.attachments[0].name.as_deref(), Some("a.png"));
    assert_eq!(message.reply_to.as_ref(), Some(&question));
    let error = m.client.edit(&MAIN.into(), &question, Draft::text("x")).await.err().unwrap();
    assert_eq!(error.code, ErrorCode::Permission);
}

#[tokio::test]
async fn a_skipped_stretch_is_a_changed_conversation() {
    let m = setup().await;
    let mut live = m.live().await;
    m.matrix.limit_sync(2);
    m.matrix.cut_syncs();
    for n in 0..5 {
        m.matrix.post(MAIN, SAM, &n.to_string());
    }
    match next_content(&mut live).await {
        Event::ConversationChanged { conversation, .. } => assert_eq!(conversation.as_str(), MAIN),
        _ => panic!("the gap must be told first"),
    }
    for text in ["3", "4"] {
        match next_content(&mut live).await {
            Event::MessageAdded(message) => assert_eq!(message.body.text, text),
            _ => panic!("expected a message"),
        }
    }
}

#[tokio::test]
async fn an_unknown_position_starts_over_and_a_bad_token_ends() {
    let m = setup().await;
    let mut live = m.live().await;
    m.matrix.forget_positions();
    loop {
        if let Event::Reconcile(ReconcileReason::Reconnected) = next(&mut live).await {
            break;
        }
    }
    m.matrix.revoke();
    let ended = async {
        let mut failed = false;
        while let Some(event) = live.next().await {
            failed |= matches!(event, Event::Reconcile(ReconcileReason::Disconnected));
        }
        failed
    };
    assert!(tokio::time::timeout(Duration::from_secs(10), ended).await.unwrap());
}

#[tokio::test]
async fn typing_and_reading_are_told_once() {
    let m = setup().await;
    let id = m.matrix.post(MAIN, SAM, "x");
    let mut live = m.live().await;
    m.matrix.set_typing(MAIN, &[SAM, ME]);
    m.matrix.set_typing(MAIN, &[SAM]);
    m.matrix.read(MAIN, SAM, &id);
    match next_content(&mut live).await {
        Event::Typing { user, .. } => assert_eq!(user.as_str(), SAM),
        _ => panic!("expected typing"),
    }
    match next_content(&mut live).await {
        Event::Read { user, up_to, .. } => assert_eq!((user.as_str(), up_to.as_str()), (SAM, &*id)),
        _ => panic!("expected a receipt"),
    }
}

#[tokio::test]
async fn people_the_server_refuses_are_returned() {
    let m = setup().await;
    m.matrix.add_user("@ada:mock.test", "Ada");
    let people = [UserId::new("@ada:mock.test"), UserId::new("@ghost:mock.test")];
    let failed = m.client.add_members(&MAIN.into(), &people).await.unwrap();
    assert_eq!(failed, people[1..]);
    assert!(m.client.remove_members(&MAIN.into(), &[SAM.into()]).await.unwrap().is_empty());
    assert_eq!(m.matrix.members(MAIN), [ME]);

    let status = PresenceStatus { presence: "unavailable".into(), ..PresenceStatus::default() };
    m.matrix.set_presence(SAM, status);
    let seen = m.client.presence(&[SAM.into(), ME.into()]).await.unwrap();
    assert_eq!(seen[0].availability, Availability::Away);
    assert_eq!(seen[1].availability, Availability::Unknown);
}

#[tokio::test]
async fn downloads_follow_the_server_without_the_token() {
    let m = setup().await;
    m.matrix.redirect_downloads();
    let id = m.receive_file("a.png", "image/png", PNG).await;
    let message = m.client.messages(&MAIN.into(), None).await.unwrap().items.remove(0);
    let key = message.attachments[0].id.clone().unwrap();
    let bytes = m.client.download_attachment(&MAIN.into(), &id, &key, 1 << 20).await.unwrap();
    assert_eq!(bytes, PNG);
    for odd in ["https://a.b/c", "mxc://a", "mxc://a/../x", "mxc://a/b/c"] {
        let error = m.client.download_attachment(&MAIN.into(), &id, odd, 9).await.err().unwrap();
        assert_eq!(error.code, ErrorCode::Invalid);
    }
}
