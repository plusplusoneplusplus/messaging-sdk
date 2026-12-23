use crate::*;
use async_trait::async_trait;

/// What an adapter implements. A UI checks these before offering an action.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Capabilities {
    pub conversations: bool,
    pub participants: bool,
    pub history: bool,
    pub send: bool,
    pub html: bool,
    pub mentions: bool,
    pub reply: bool,
    pub attachments_send: bool,
    pub attachments_receive: bool,
    /// Received attachments can be fetched later by id with
    /// [`MessagingClient::download_attachment`].
    pub download_attachments: bool,
    pub edit: bool,
    pub delete: bool,
    pub react: bool,
    pub mark_read: bool,
    pub typing: bool,
    pub create_group: bool,
    /// Add and remove group members.
    pub manage_members: bool,
    pub presence: bool,
    pub search: bool,
    /// Live events with full messages, not only change hints.
    pub live_messages: bool,
    /// Change hints only: the UI re-reads on `ConversationChanged`.
    pub change_hints: bool,
    /// The network lists this sign-in with the account and can end it.
    pub sign_out: bool,
}

/// One signed-in account on one network. Every method defaults to
/// `Unsupported`; adapters override what [`Capabilities`] advertises.
#[async_trait]
pub trait MessagingClient: Send + Sync {
    fn account(&self) -> Account;
    fn capabilities(&self) -> Capabilities;
    /// `None` on networks without workspaces.
    fn workspace(&self) -> Option<Workspace> {
        None
    }

    /// Ends the sign-in on the network; the client is of no use after it.
    async fn sign_out(&self) -> Result<()> {
        unsupported()
    }

    /// The live event stream. Adapters may allow only one subscriber.
    fn events(&self) -> Result<EventStream> {
        unsupported()
    }

    async fn conversations(&self, _cursor: Option<&Cursor>) -> Result<Page<Conversation>> {
        unsupported()
    }
    /// One conversation with what a list may leave out: its last message and
    /// the account's read position.
    async fn conversation(&self, _conversation: &ConversationId) -> Result<Conversation> {
        unsupported()
    }
    async fn participants(
        &self,
        _conversation: &ConversationId,
        _cursor: Option<&Cursor>,
    ) -> Result<Page<Participant>> {
        unsupported()
    }
    /// Newest first.
    async fn messages(
        &self,
        _conversation: &ConversationId,
        _cursor: Option<&Cursor>,
    ) -> Result<Page<Message>> {
        unsupported()
    }

    /// A message and the replies in its thread, newest first.
    async fn thread(
        &self,
        _conversation: &ConversationId,
        _root: &MessageId,
        _cursor: Option<&Cursor>,
    ) -> Result<Page<Message>> {
        unsupported()
    }

    async fn send(&self, _conversation: &ConversationId, _draft: Draft) -> Result<MessageId> {
        unsupported()
    }
    async fn edit(
        &self,
        _conversation: &ConversationId,
        _message: &MessageId,
        _draft: Draft,
    ) -> Result<()> {
        unsupported()
    }
    async fn delete(&self, _conversation: &ConversationId, _message: &MessageId) -> Result<()> {
        unsupported()
    }
    /// `key` is an emoji or the network's reaction name; `None` removes it.
    async fn react(
        &self,
        _conversation: &ConversationId,
        _message: &MessageId,
        _key: Option<&str>,
    ) -> Result<()> {
        unsupported()
    }

    /// Remove the account's `key` reaction. The default calls `react(None)`,
    /// right for networks with one reaction per person.
    async fn remove_reaction(
        &self,
        conversation: &ConversationId,
        message: &MessageId,
        _key: &str,
    ) -> Result<()> {
        self.react(conversation, message, None).await
    }

    async fn mark_read(&self, _conversation: &ConversationId, _up_to: &MessageId) -> Result<()> {
        unsupported()
    }
    async fn set_typing(&self, _conversation: &ConversationId) -> Result<()> {
        unsupported()
    }

    async fn create_group(&self, _title: &str, _members: &[UserId]) -> Result<ConversationId> {
        unsupported()
    }

    /// Add people to a group. Returns the ones the network refused.
    async fn add_members(
        &self,
        _conversation: &ConversationId,
        _members: &[UserId],
    ) -> Result<Vec<UserId>> {
        unsupported()
    }
    /// Remove people from a group. Returns the ones the network refused.
    async fn remove_members(
        &self,
        _conversation: &ConversationId,
        _members: &[UserId],
    ) -> Result<Vec<UserId>> {
        unsupported()
    }

    async fn presence(&self, _users: &[UserId]) -> Result<Vec<Presence>> {
        unsupported()
    }

    /// Fetch one received attachment by the [`Attachment::id`] this adapter
    /// issued, at most `max_bytes` (larger is `SizeLimit`). Works without the
    /// message, so a client or store that kept only the id can show it.
    async fn download_attachment(
        &self,
        _conversation: &ConversationId,
        _message: &MessageId,
        _attachment: &str,
        _max_bytes: usize,
    ) -> Result<Vec<u8>> {
        unsupported()
    }
}
