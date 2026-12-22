//! The conformance suite against a small in-memory network: a correct client
//! passes, and common adapter mistakes are caught.
use messaging_core::*;
use messaging_testkit::conformance::{self, Harness, SendFault, Stored, RETRY_AFTER};
use std::sync::{Arc, Mutex, MutexGuard};

/// A mistake the client can be told to make.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Bug {
    None,
    RetriesSends,
    OldestFirst,
    EscapesText,
    ClaimsNothingButTypes,
}

#[derive(Default)]
struct State {
    messages: Vec<(ConversationId, Stored)>,
    live: Option<EventSender>,
    fault: Option<SendFault>,
    attempts: usize,
    revoked: bool,
    read: Option<MessageId>,
    typed: bool,
}

struct Memory {
    bug: Bug,
    state: Arc<Mutex<State>>,
}

fn fail<T>(code: ErrorCode) -> Result<T> {
    Err(MessagingError::new(code))
}

impl Memory {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }
    fn known(&self, id: &ConversationId) -> Result<()> {
        if self.state().revoked {
            fail(ErrorCode::Authentication)
        } else if ["main", "group"].contains(&id.as_str()) {
            Ok(())
        } else {
            fail(ErrorCode::NotFound)
        }
    }
    fn emit(&self, event: Event) {
        if let Some(live) = &self.state().live {
            live.send(event);
        }
    }
    fn store(&self, chat: &ConversationId, mut message: Stored) -> MessageId {
        let mut state = self.state();
        message.id = format!("{:04}", state.messages.len() + 1);
        let id = MessageId::new(message.id.clone());
        state.messages.push((chat.clone(), message));
        id
    }
    fn change(&self, id: &MessageId, edit: impl FnOnce(&mut Stored)) -> Result<()> {
        let mut state = self.state();
        match state.messages.iter_mut().find(|(_, m)| m.id == id.as_str()) {
            Some((_, message)) => {
                edit(message);
                Ok(())
            }
            None => fail(ErrorCode::NotFound),
        }
    }
    fn message(&self, chat: &ConversationId, stored: &Stored) -> Message {
        let mut out = Message::new(stored.id.clone(), chat.clone());
        let user = if stored.from_self { "me" } else { "sam" };
        out.author = Some(Author::User(user.into()));
        out.from_self = stored.from_self;
        out.sent_at = Some(Default::default());
        out.body = Body::text(match self.bug {
            Bug::EscapesText => stored.text.replace('&', "&amp;"),
            _ => stored.text.clone(),
        });
        out.reply_to = stored.reply_to.clone().map(MessageId::new);
        out.mentions = Some(
            stored
                .mentions
                .iter()
                .map(|m| Mention { user: m.as_str().into(), display_name: String::new() })
                .collect(),
        );
        out.attachments = stored
            .files
            .iter()
            .map(|(name, bytes)| Attachment {
                id: Some(name.clone()),
                kind: AttachmentKind::Image,
                name: Some(name.clone()),
                mime_type: None,
                size: Some(bytes.len() as u64),
                link: None,
                source: None,
            })
            .collect();
        out
    }
}

#[async_trait]
impl MessagingClient for Memory {
    fn account(&self) -> Account {
        Account { provider: "memory", id: "me".into(), display_name: None }
    }
    fn capabilities(&self) -> Capabilities {
        if self.bug == Bug::ClaimsNothingButTypes {
            return Capabilities::default();
        }
        Capabilities {
            conversations: true,
            participants: true,
            history: true,
            send: true,
            mentions: true,
            reply: true,
            attachments_send: true,
            attachments_receive: true,
            download_attachments: true,
            edit: true,
            delete: true,
            react: true,
            mark_read: true,
            typing: true,
            create_group: true,
            live_messages: true,
            ..Capabilities::default()
        }
    }
    fn events(&self) -> Result<EventStream> {
        let (sender, stream) = EventStream::channel(64);
        self.state().live = Some(sender);
        Ok(stream)
    }
    async fn conversations(&self, _: Option<&Cursor>) -> Result<Page<Conversation>> {
        Ok(Page::last(vec![Conversation::new("main", ConversationKind::Direct)]))
    }
    async fn participants(
        &self,
        _: &ConversationId,
        _: Option<&Cursor>,
    ) -> Result<Page<Participant>> {
        let person = |id: &str| Participant {
            id: id.into(),
            display_name: None,
            role: None,
            is_self: id == "me",
        };
        Ok(Page::last(vec![person("me"), person("sam")]))
    }
    async fn messages(
        &self,
        chat: &ConversationId,
        cursor: Option<&Cursor>,
    ) -> Result<Page<Message>> {
        self.known(chat)?;
        let from = cursor.map(|c| c.get::<usize>()).transpose()?.copied().unwrap_or(0);
        let mut all = self.stored(chat);
        if self.bug != Bug::OldestFirst {
            all.reverse();
        }
        let next = (all.len() > from + 50).then(|| Cursor::wrap(from + 50));
        let items = all.iter().skip(from).take(50).map(|m| self.message(chat, m)).collect();
        Ok(Page { items, next })
    }
    async fn send(&self, chat: &ConversationId, draft: Draft) -> Result<MessageId> {
        self.known(chat)?;
        self.state().attempts += 1;
        let fault = self.state().fault.take();
        let message = Stored {
            from_self: true,
            text: draft.text,
            reply_to: draft.reply_to.map(|r| r.to_string()),
            mentions: draft.mentions.iter().map(|m| m.user.to_string()).collect(),
            files: draft.attachments.into_iter().map(|a| (a.filename, a.bytes)).collect(),
            ..Stored::default()
        };
        let refused = |code| MessagingError {
            code,
            delivery: Delivery::Rejected,
            retryable: false,
            retry_after_ms: None,
        };
        match fault {
            Some(_) if self.bug == Bug::RetriesSends => {
                self.state().attempts += 1;
                Ok(self.store(chat, message))
            }
            Some(SendFault::RateLimited) => Err(MessagingError {
                retryable: true,
                retry_after_ms: Some(RETRY_AFTER.as_millis() as u32),
                ..refused(ErrorCode::RateLimited)
            }),
            Some(SendFault::Forbidden) => Err(refused(ErrorCode::Permission)),
            Some(SendFault::LostResponse) => {
                self.store(chat, message);
                Err(MessagingError::unknown(ErrorCode::Network))
            }
            None => Ok(self.store(chat, message)),
        }
    }
    async fn edit(&self, _: &ConversationId, id: &MessageId, draft: Draft) -> Result<()> {
        self.change(id, |m| m.text = draft.text)
    }
    async fn delete(&self, _: &ConversationId, id: &MessageId) -> Result<()> {
        self.state().messages.retain(|(_, m)| m.id != id.as_str());
        Ok(())
    }
    async fn react(&self, _: &ConversationId, id: &MessageId, key: Option<&str>) -> Result<()> {
        self.change(id, |m| {
            m.reactions = key.map(|k| (k.into(), "me".into())).into_iter().collect()
        })
    }
    async fn mark_read(&self, _: &ConversationId, id: &MessageId) -> Result<()> {
        self.state().read = Some(id.clone());
        Ok(())
    }
    async fn set_typing(&self, _: &ConversationId) -> Result<()> {
        self.state().typed = true;
        Ok(())
    }
    async fn create_group(&self, _: &str, _: &[UserId]) -> Result<ConversationId> {
        Ok("group".into())
    }
    async fn download_attachment(
        &self,
        _: &ConversationId,
        id: &MessageId,
        name: &str,
        max_bytes: usize,
    ) -> Result<Vec<u8>> {
        let mut found = None;
        self.change(id, |m| found = m.files.iter().find(|f| f.0 == name).cloned())?;
        match found {
            Some((_, bytes)) if bytes.len() <= max_bytes => Ok(bytes),
            Some(_) => fail(ErrorCode::SizeLimit),
            None => fail(ErrorCode::NotFound),
        }
    }
}

#[async_trait]
impl Harness for Memory {
    fn client(&self) -> &dyn MessagingClient {
        self
    }
    async fn live(&self) -> EventStream {
        self.events().unwrap()
    }
    fn conversation(&self) -> ConversationId {
        "main".into()
    }
    fn other(&self) -> UserId {
        "sam".into()
    }
    async fn receive(&self, text: &str) -> MessageId {
        self.receive_all(Stored { text: text.into(), ..Stored::default() })
    }
    async fn receive_edit(&self, id: &MessageId, text: &str) {
        self.change(id, |m| m.text = text.into()).unwrap();
        let mut message = Message::new(id.clone(), "main");
        message.body = Body::text(text);
        self.emit(Event::MessageEdited(Box::new(message)));
    }
    async fn receive_delete(&self, id: &MessageId) {
        self.emit(Event::MessageDeleted { conversation: "main".into(), message: id.clone() });
    }
    async fn receive_reaction(&self, id: &MessageId, key: &str, added: bool) {
        self.emit(Event::ReactionChanged {
            conversation: "main".into(),
            message: id.clone(),
            user: "sam".into(),
            key: added.then(|| key.into()),
        });
    }
    async fn receive_file(&self, name: &str, _: &str, bytes: &[u8]) -> MessageId {
        let files = vec![(name.into(), bytes.to_vec())];
        self.receive_all(Stored { files, ..Stored::default() })
    }
    fn stored(&self, chat: &ConversationId) -> Vec<Stored> {
        self.state().messages.iter().filter(|(c, _)| c == chat).map(|(_, m)| m.clone()).collect()
    }
    fn send_attempts(&self) -> usize {
        self.state().attempts
    }
    fn fail_next_send(&self, fault: SendFault) {
        self.state().fault = Some(fault);
    }
    fn revoke(&self) {
        self.state().revoked = true;
    }
    fn read_up_to(&self) -> Option<MessageId> {
        self.state().read.clone()
    }
    fn typed(&self) -> bool {
        self.state().typed
    }
    async fn drop_live(&self) {
        self.emit(Event::Reconcile(ReconcileReason::Reconnected));
    }
}

impl Memory {
    fn receive_all(&self, message: Stored) -> MessageId {
        let chat = "main".into();
        let id = self.store(&chat, message);
        let stored = self.stored(&chat).pop().unwrap();
        self.emit(Event::MessageAdded(Box::new(self.message(&chat, &stored))));
        id
    }
}

async fn run(bug: Bug) {
    conformance::run(|| async move { Memory { bug, state: Default::default() } }).await
}

#[tokio::test]
async fn a_correct_client_passes() {
    run(Bug::None).await;
}

#[tokio::test]
#[should_panic(expected = "a failed send should have failed")]
async fn a_client_that_retries_sends_is_caught() {
    run(Bug::RetriesSends).await;
}

#[tokio::test]
#[should_panic(expected = "history is not newest first")]
async fn oldest_first_history_is_caught() {
    run(Bug::OldestFirst).await;
}

#[tokio::test]
#[should_panic(expected = "the text changed on the way back")]
async fn leftover_escaping_is_caught() {
    run(Bug::EscapesText).await;
}

#[tokio::test]
#[should_panic(expected = "should have failed")]
async fn an_operation_that_works_but_is_not_claimed_is_caught() {
    run(Bug::ClaimsNothingButTypes).await;
}
