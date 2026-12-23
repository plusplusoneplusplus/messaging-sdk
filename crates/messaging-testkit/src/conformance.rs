//! Checks every [`MessagingClient`] must pass, driven against its mock server.
//!
//! [`run`] makes a fresh [`Harness`] per check. Checks for an operation the
//! client's `Capabilities` do not claim are skipped, except that such an
//! operation must fail as `Unsupported` without reaching the network.

use async_trait::async_trait;
use messaging_core::{
    AttachmentKind, ConversationId, Cursor, Delivery, Draft, ErrorCode, Event, EventStream,
    Mention, Message, MessageId, MessagingClient, MessagingError, OutboundAttachment,
    ReconcileReason, UserId,
};
use std::collections::HashSet;
use std::future::Future;
use std::time::Duration;

/// A message as the mock server holds it, in the shared model's terms.
#[derive(Clone, Debug, Default)]
pub struct Stored {
    pub id: String,
    /// Plain text, with the network's own markup undone.
    pub text: String,
    pub from_self: bool,
    pub reply_to: Option<String>,
    pub mentions: Vec<String>,
    /// Name and bytes.
    pub files: Vec<(String, Vec<u8>)>,
    /// Reaction key and user.
    pub reactions: Vec<(String, String)>,
}

/// How the mock should treat the next send.
#[derive(Clone, Copy, Debug)]
pub enum SendFault {
    /// Refuse it for rate, asking for [`RETRY_AFTER`].
    RateLimited,
    /// Refuse it: the account may not write here.
    Forbidden,
    /// Accept and store it, then drop the connection.
    LostResponse,
}

/// The wait a [`SendFault::RateLimited`] answer asks for.
pub const RETRY_AFTER: Duration = Duration::from_secs(7);

/// One client connected to one mock server, plus the other person's hands.
///
/// Seed at least one conversation with one other person ([`Self::other`]) in
/// it. Methods with a default are for operations some networks lack; override
/// the ones the client's capabilities claim.
#[async_trait]
pub trait Harness: Send + Sync {
    fn client(&self) -> &dyn MessagingClient;
    /// Live events, with the connection already up.
    async fn live(&self) -> EventStream;
    fn conversation(&self) -> ConversationId;
    fn other(&self) -> UserId;

    /// The other person writes a message; returns its id.
    async fn receive(&self, text: &str) -> MessageId;
    /// The other person edits, deletes or reacts.
    async fn receive_edit(&self, _message: &MessageId, _text: &str) {
        unimplemented!("the client claims live edits")
    }
    async fn receive_delete(&self, _message: &MessageId) {
        unimplemented!("the client claims live deletes")
    }
    async fn receive_reaction(&self, _message: &MessageId, _key: &str, _added: bool) {
        unimplemented!("the client claims live reactions")
    }
    /// The other person shares a file.
    async fn receive_file(&self, _name: &str, _mime_type: &str, _bytes: &[u8]) -> MessageId {
        unimplemented!("the client claims received attachments")
    }

    /// Everything in a conversation, oldest first.
    fn stored(&self, conversation: &ConversationId) -> Vec<Stored>;
    /// Requests to send a message the server has seen, refused ones too.
    fn send_attempts(&self) -> usize;
    fn fail_next_send(&self, fault: SendFault);
    /// From now on the account's credential is refused.
    fn revoke(&self);

    /// The account's read position in [`Self::conversation`].
    fn read_up_to(&self) -> Option<MessageId> {
        unimplemented!("the client claims mark_read")
    }
    /// Whether the account showed as typing in [`Self::conversation`].
    fn typed(&self) -> bool {
        unimplemented!("the client claims typing")
    }
    /// Cut the live connection from the server's side.
    async fn drop_live(&self);

    /// What the network does. Everything defaults to `true`.
    fn traits(&self) -> Traits {
        Traits::default()
    }
}

/// Differences between networks that `Capabilities` does not describe.
#[derive(Clone, Copy, Debug)]
pub struct Traits {
    /// Live streams carry other people's edits.
    pub live_edits: bool,
    pub live_deletes: bool,
    pub live_reactions: bool,
    /// After a dropped connection the client says to reconcile. False when
    /// the network replays what was missed, so nothing needs re-reading.
    pub reconciles: bool,
}

impl Default for Traits {
    fn default() -> Self {
        Self { live_edits: true, live_deletes: true, live_reactions: true, reconciles: true }
    }
}

const WAIT: Duration = Duration::from_secs(15);
/// Text each network has its own way to escape or format.
const TRICKY: &str = "a < b && c > d *not bold* _nor this_ `x` <@U1> &amp; @everyone\nline 2 👋🏽";
const REACTION: &str = "👍";
/// A valid 1x1 PNG.
pub const PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
    0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae,
    0x42, 0x60, 0x82,
];

/// Runs every check. Panics on the first failure, naming the check.
pub async fn run<H, F, Fut>(harness: F)
where
    H: Harness,
    F: Fn() -> Fut,
    Fut: Future<Output = H>,
{
    macro_rules! check {
        ($($name:ident),* $(,)?) => {$(
            eprintln!("conformance: {}", stringify!($name));
            $name(&harness().await).await;
        )*};
    }
    check!(
        unclaimed_operations_are_unsupported,
        lists_the_conversation_once,
        lists_people,
        history_pages_newest_first,
        sends_exactly_the_text,
        sends_replies,
        sends_mentions,
        sends_and_downloads_files,
        edits_and_deletes_its_own_message,
        reacts_and_takes_it_back,
        marks_read_and_types,
        creates_a_group,
        receives_messages_in_order,
        receives_changes,
        recovers_from_a_dropped_connection,
        rate_limits_carry_the_wait,
        refused_sends_are_rejected,
        lost_answers_are_never_replayed,
        a_refused_credential_is_an_authentication_error,
        foreign_ids_and_cursors_are_refused,
    );
}

/// `expect` without needing `Debug` on message content.
fn good<T>(result: messaging_core::Result<T>, what: &str) -> T {
    result.unwrap_or_else(|error| panic!("{what}: {error}"))
}

fn bad<T>(result: messaging_core::Result<T>, what: &str) -> MessagingError {
    result.err().unwrap_or_else(|| panic!("{what} should have failed"))
}

fn image() -> OutboundAttachment {
    OutboundAttachment {
        bytes: PNG.to_vec(),
        filename: "dot.png".into(),
        mime_type: "image/png".into(),
    }
}

fn last(h: &dyn Harness) -> Stored {
    h.stored(&h.conversation()).pop().expect("the server holds a message")
}

fn find(h: &dyn Harness, id: &MessageId) -> Option<Stored> {
    h.stored(&h.conversation()).into_iter().find(|m| m.id == id.as_str())
}

async fn history(h: &dyn Harness) -> Vec<Message> {
    let mut out = vec![];
    let mut cursor: Option<Cursor> = None;
    for _ in 0..100 {
        let page =
            good(h.client().messages(&h.conversation(), cursor.as_ref()).await, "read history");
        out.extend(page.items);
        match page.next {
            Some(next) => cursor = Some(next),
            None => return out,
        }
    }
    panic!("history paging never ends");
}

async fn wait_for<T>(
    stream: &mut EventStream,
    what: &str,
    mut pick: impl FnMut(Event) -> Option<T>,
) -> T {
    let found = tokio::time::timeout(WAIT, async {
        loop {
            match stream.next().await {
                Some(event) => {
                    if let Some(value) = pick(event) {
                        return value;
                    }
                }
                None => panic!("the event stream ended while waiting for {what}"),
            }
        }
    });
    found.await.unwrap_or_else(|_| panic!("no event for {what} within {WAIT:?}"))
}

async fn unclaimed_operations_are_unsupported(h: &dyn Harness) {
    let client = h.client();
    let can = client.capabilities();
    let (chat, message, user) = (h.conversation(), MessageId::new("1"), h.other());
    let people = [user.clone()];
    let before = h.send_attempts();
    macro_rules! refused {
        ($($claimed:expr, $call:expr);* $(;)?) => {$(
            if !$claimed {
                let error = bad($call.await, stringify!($claimed));
                assert_eq!(error.code, ErrorCode::Unsupported, "{}", stringify!($claimed));
                assert_eq!(error.delivery, Delivery::NotAttempted, "{}", stringify!($claimed));
            }
        )*};
    }
    refused!(
        can.sign_out, client.sign_out();
        can.conversations, client.conversations(None);
        can.participants, client.participants(&chat, None);
        can.history, client.messages(&chat, None);
        can.send, client.send(&chat, Draft::text("x"));
        can.attachments_send, client.send(&chat, Draft { attachments: vec![image()], ..Draft::text("x") });
        can.reply, client.send(&chat, Draft { reply_to: Some(message.clone()), ..Draft::text("x") });
        can.edit, client.edit(&chat, &message, Draft::text("x"));
        can.delete, client.delete(&chat, &message);
        can.react, client.react(&chat, &message, Some(REACTION));
        can.mark_read, client.mark_read(&chat, &message);
        can.typing, client.set_typing(&chat);
        can.create_group, client.create_group("x", &people);
        can.manage_members, client.add_members(&chat, &people);
        can.manage_members, client.remove_members(&chat, &people);
        can.presence, client.presence(&people);
        can.download_attachments, client.download_attachment(&chat, &message, "x", 10);
    );
    assert_eq!(h.send_attempts(), before, "an unsupported send reached the network");
}

async fn lists_the_conversation_once(h: &dyn Harness) {
    if !h.client().capabilities().conversations {
        return;
    }
    let mut seen = vec![];
    let mut cursor: Option<Cursor> = None;
    for _ in 0..100 {
        let page = good(h.client().conversations(cursor.as_ref()).await, "list conversations");
        seen.extend(page.items.into_iter().map(|c| c.id));
        match page.next {
            Some(next) => cursor = Some(next),
            None => {
                let unique: HashSet<_> = seen.iter().collect();
                assert_eq!(unique.len(), seen.len(), "a conversation is listed twice");
                assert!(seen.contains(&h.conversation()), "the conversation is not listed");
                return;
            }
        }
    }
    panic!("conversation paging never ends");
}

async fn lists_people(h: &dyn Harness) {
    if !h.client().capabilities().participants {
        return;
    }
    let mut people = vec![];
    let mut cursor: Option<Cursor> = None;
    loop {
        let page = good(
            h.client().participants(&h.conversation(), cursor.as_ref()).await,
            "list participants",
        );
        people.extend(page.items);
        match page.next {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    assert!(people.iter().any(|p| p.id == h.other() && !p.is_self), "the other person is missing");
    let me = h.client().account().id;
    assert!(people.iter().all(|p| p.is_self == (p.id == me)), "is_self is wrong");
}

async fn history_pages_newest_first(h: &dyn Harness) {
    if !h.client().capabilities().history {
        return;
    }
    let mut sent = vec![];
    // More than one page on every network's default page size would be slow;
    // adapters page at 100 or less, so 120 crosses a boundary.
    for n in 0..120 {
        sent.push(h.receive(&format!("message {n}")).await);
    }
    sent.reverse();
    let read = history(h).await;
    let ids: Vec<_> = read.iter().take(sent.len()).map(|m| m.id.clone()).collect();
    assert!(ids == sent, "history is not newest first and complete");
    let newest = &read[0];
    assert_eq!(newest.body.text, "message 119");
    assert!(newest.conversation == h.conversation() && !newest.from_self);
    assert!(newest.sent_at.is_some(), "history without a time cannot be ordered");
    let author = newest.author.clone();
    assert_eq!(author, Some(messaging_core::Author::User(h.other())), "wrong author");
    let unique: HashSet<_> = read.iter().map(|m| &m.id).collect();
    assert_eq!(unique.len(), read.len(), "a message is on two pages");
}

async fn sends_exactly_the_text(h: &dyn Harness) {
    let can = h.client().capabilities();
    if !can.send {
        return;
    }
    let id = good(h.client().send(&h.conversation(), Draft::text(TRICKY)).await, "send");
    let stored = last(h);
    assert_eq!(stored.id, id.as_str(), "send returned another id");
    assert_eq!(stored.text, TRICKY, "the text changed on the way out");
    assert!(stored.from_self && stored.mentions.is_empty(), "text alone must not mention anyone");
    if can.history {
        let read = history(h).await;
        let mine = read.iter().find(|m| m.id == id).expect("the sent message is in history");
        assert_eq!(mine.body.text, TRICKY, "the text changed on the way back");
        assert!(mine.from_self, "from_self is wrong");
    }
}

async fn sends_replies(h: &dyn Harness) {
    let can = h.client().capabilities();
    if !(can.send && can.reply) {
        return;
    }
    let question = h.receive("question?").await;
    let draft = Draft { reply_to: Some(question.clone()), ..Draft::text("answer") };
    let id = good(h.client().send(&h.conversation(), draft).await, "reply");
    let stored = find(h, &id).expect("the reply is stored");
    assert_eq!(stored.reply_to.as_deref(), Some(question.as_str()));
    assert_eq!(stored.text, "answer");
}

async fn sends_mentions(h: &dyn Harness) {
    let can = h.client().capabilities();
    if !(can.send && can.mentions) {
        return;
    }
    let mention = Mention { user: h.other(), display_name: "Sam Lee".into() };
    let draft = Draft { mentions: vec![mention], ..Draft::text("hi @Sam Lee, <b> ready?") };
    let id = good(h.client().send(&h.conversation(), draft).await, "send a mention");
    let stored = find(h, &id).expect("the message is stored");
    assert_eq!(stored.mentions, [h.other().as_str()]);
    if can.history {
        let read = history(h).await;
        let mentions = read[0].mentions.clone().unwrap_or_default();
        assert!(mentions.iter().any(|m| m.user == h.other()), "history lost the mention");
    }
}

async fn sends_and_downloads_files(h: &dyn Harness) {
    let can = h.client().capabilities();
    let chat = h.conversation();
    if can.send && can.attachments_send {
        let draft = Draft { attachments: vec![image()], ..Draft::text("a dot & more") };
        let id = good(h.client().send(&chat, draft).await, "send a file");
        let stored = find(h, &id).expect("the id send returned holds the file");
        assert_eq!(stored.files, [("dot.png".to_owned(), PNG.to_vec())]);
        assert_eq!(stored.text, "a dot & more");
    }
    if !can.attachments_receive {
        return;
    }
    let mut live = h.live().await;
    let id = h.receive_file("dot.png", "image/png", PNG).await;
    let message = wait_for(&mut live, "a received file", |event| match event {
        Event::MessageAdded(m) if m.id == id => Some(m),
        _ => None,
    })
    .await;
    assert_eq!(message.attachments.len(), 1, "one file was shared");
    let file = &message.attachments[0];
    assert!(file.kind == AttachmentKind::Image, "a PNG is an image");
    if can.download_attachments {
        let key = file.id.as_deref().expect("a downloadable attachment has an id");
        let client = h.client();
        let bytes = good(client.download_attachment(&chat, &id, key, 1 << 20).await, "download");
        assert_eq!(bytes, PNG);
        let error = bad(client.download_attachment(&chat, &id, key, 8).await, "a small limit");
        assert_eq!(error.code, ErrorCode::SizeLimit);
    } else {
        let source = file.source.as_ref().expect("a received file has a source");
        assert_eq!(good(source.download(1 << 20).await, "download"), PNG);
    }
}

async fn edits_and_deletes_its_own_message(h: &dyn Harness) {
    let can = h.client().capabilities();
    let chat = h.conversation();
    if !can.send {
        return;
    }
    let id = good(h.client().send(&chat, Draft::text("first")).await, "send");
    if can.edit {
        good(h.client().edit(&chat, &id, Draft::text(TRICKY)).await, "edit");
        assert_eq!(find(h, &id).expect("still there").text, TRICKY);
    }
    if can.delete {
        good(h.client().delete(&chat, &id).await, "delete");
        assert!(find(h, &id).is_none(), "the message is still on the server");
    }
}

async fn reacts_and_takes_it_back(h: &dyn Harness) {
    let can = h.client().capabilities();
    if !can.react {
        return;
    }
    let chat = h.conversation();
    let id = h.receive("react to this").await;
    good(h.client().react(&chat, &id, Some(REACTION)).await, "react");
    let me = h.client().account().id;
    let expected = [(REACTION.to_owned(), me.as_str().to_owned())];
    assert_eq!(find(h, &id).expect("still there").reactions, expected);
    if can.history {
        let read = history(h).await;
        if let Some(reactions) = &read[0].reactions {
            assert_eq!(reactions[0].key, REACTION, "history spells the reaction differently");
        }
    }
    good(h.client().remove_reaction(&chat, &id, REACTION).await, "remove the reaction");
    assert!(find(h, &id).expect("still there").reactions.is_empty());
}

async fn marks_read_and_types(h: &dyn Harness) {
    let can = h.client().capabilities();
    let chat = h.conversation();
    if can.mark_read {
        h.receive("one").await;
        let id = h.receive("two").await;
        good(h.client().mark_read(&chat, &id).await, "mark read");
        assert_eq!(h.read_up_to(), Some(id));
    }
    if can.typing {
        good(h.client().set_typing(&chat).await, "type");
        assert!(h.typed(), "the server saw no typing");
    }
}

async fn creates_a_group(h: &dyn Harness) {
    let can = h.client().capabilities();
    if !(can.create_group && can.send) {
        return;
    }
    let group = good(h.client().create_group("Plans", &[h.other()]).await, "create a group");
    let id = good(h.client().send(&group, Draft::text("hello")).await, "send to the new group");
    assert!(h.stored(&group).iter().any(|m| m.id == id.as_str()));
}

async fn receives_messages_in_order(h: &dyn Harness) {
    if !h.client().capabilities().live_messages {
        return;
    }
    let mut live = h.live().await;
    let mut sent = vec![];
    for n in 0..5 {
        sent.push(h.receive(&format!("live {n} <&>")).await);
    }
    let mut got = vec![];
    while got.len() < sent.len() {
        let message = wait_for(&mut live, "a new message", |event| match event {
            Event::MessageAdded(m) if m.conversation == h.conversation() => Some(m),
            _ => None,
        })
        .await;
        assert_eq!(message.body.text, format!("live {} <&>", got.len()));
        assert!(!message.from_self, "from_self is wrong");
        assert_eq!(message.author, Some(messaging_core::Author::User(h.other())));
        got.push(message.id);
    }
    assert!(got == sent, "live messages are out of order or repeated");
}

async fn receives_changes(h: &dyn Harness) {
    if !h.client().capabilities().live_messages {
        return;
    }
    let network = h.traits();
    let mut live = h.live().await;
    let id = h.receive("before").await;
    if network.live_edits {
        h.receive_edit(&id, "after").await;
        let text = wait_for(&mut live, "an edit", |event| match event {
            Event::MessageEdited(m) if m.id == id => Some(m.body.text),
            _ => None,
        })
        .await;
        assert_eq!(text, "after");
    }
    if network.live_reactions {
        h.receive_reaction(&id, REACTION, true).await;
        let (user, key) = wait_for(&mut live, "a reaction", |event| match event {
            Event::ReactionChanged { message, user, key, .. } if message == id => Some((user, key)),
            _ => None,
        })
        .await;
        assert_eq!((user, key.as_deref()), (h.other(), Some(REACTION)));
        h.receive_reaction(&id, REACTION, false).await;
        wait_for(&mut live, "a removed reaction", |event| match event {
            Event::ReactionChanged { message, key: None, .. } if message == id => Some(()),
            Event::ReactionRemoved { message, key, .. } if message == id && key == REACTION => {
                Some(())
            }
            _ => None,
        })
        .await;
    }
    if network.live_deletes {
        h.receive_delete(&id).await;
        wait_for(&mut live, "a deletion", |event| match event {
            Event::MessageDeleted { message, .. } if message == id => Some(()),
            _ => None,
        })
        .await;
    }
}

async fn recovers_from_a_dropped_connection(h: &dyn Harness) {
    if !h.client().capabilities().live_messages {
        return;
    }
    let mut live = h.live().await;
    let first = h.receive("before the drop").await;
    wait_for(&mut live, "the first message", |event| match event {
        Event::MessageAdded(m) if m.id == first => Some(()),
        _ => None,
    })
    .await;
    h.drop_live().await;
    if h.traits().reconciles {
        wait_for(&mut live, "a reconcile after the drop", |event| match event {
            Event::Reconcile(ReconcileReason::Reconnected | ReconcileReason::Gap) => Some(()),
            _ => None,
        })
        .await;
    }
    let second = h.receive("after the drop").await;
    wait_for(&mut live, "a message after the drop", |event| match event {
        Event::MessageAdded(m) if m.id == first => panic!("the first message came twice"),
        Event::MessageAdded(m) if m.id == second => Some(()),
        _ => None,
    })
    .await;
}

async fn failed_send(h: &dyn Harness, fault: SendFault) -> (MessagingError, bool) {
    let before = h.send_attempts();
    h.fail_next_send(fault);
    let error = bad(h.client().send(&h.conversation(), Draft::text("once")).await, "a failed send");
    assert_eq!(h.send_attempts(), before + 1, "a failed send must not be retried");
    let stored = h.stored(&h.conversation()).iter().any(|m| m.text == "once");
    (error, stored)
}

async fn rate_limits_carry_the_wait(h: &dyn Harness) {
    if !h.client().capabilities().send {
        return;
    }
    let (error, stored) = failed_send(h, SendFault::RateLimited).await;
    assert!(!stored);
    assert_eq!((error.code, error.delivery), (ErrorCode::RateLimited, Delivery::Rejected));
    assert!(error.retryable);
    assert_eq!(error.retry_after_ms, Some(RETRY_AFTER.as_millis() as u32));
}

async fn refused_sends_are_rejected(h: &dyn Harness) {
    if !h.client().capabilities().send {
        return;
    }
    let (error, _) = failed_send(h, SendFault::Forbidden).await;
    assert_eq!((error.code, error.delivery), (ErrorCode::Permission, Delivery::Rejected));
    assert!(!error.retryable);
}

async fn lost_answers_are_never_replayed(h: &dyn Harness) {
    if !h.client().capabilities().send {
        return;
    }
    let (error, stored) = failed_send(h, SendFault::LostResponse).await;
    assert!(stored, "the harness should store the message before losing the answer");
    assert_eq!(error.delivery, Delivery::Unknown);
    assert!(!error.retryable && error.retry_after_ms.is_none());
}

async fn a_refused_credential_is_an_authentication_error(h: &dyn Harness) {
    let can = h.client().capabilities();
    h.revoke();
    if can.history {
        let error = bad(h.client().messages(&h.conversation(), None).await, "a read");
        assert_eq!(error.code, ErrorCode::Authentication);
    }
    if can.send {
        let error = bad(h.client().send(&h.conversation(), Draft::text("x")).await, "a send");
        assert_eq!(error.code, ErrorCode::Authentication);
        assert_ne!(error.delivery, Delivery::Unknown);
    }
}

async fn foreign_ids_and_cursors_are_refused(h: &dyn Harness) {
    let can = h.client().capabilities();
    struct Foreign;
    if can.history {
        let cursor = Cursor::wrap(Foreign);
        let error = bad(h.client().messages(&h.conversation(), Some(&cursor)).await, "a cursor");
        assert_eq!(error.code, ErrorCode::Invalid);
    }
    if can.send {
        for id in ["", "../../etc", "no such conversation?x=1#y"] {
            let id = ConversationId::new(id);
            let error = bad(h.client().send(&id, Draft::text("x")).await, "a made-up conversation");
            assert!(
                matches!(error.code, ErrorCode::Invalid | ErrorCode::NotFound),
                "a made-up conversation gave {error}"
            );
        }
    }
}
