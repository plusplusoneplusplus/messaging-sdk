//! An in-memory WhatsApp for tests: a [`WhatsAppBackend`] with real state
//! (contacts, groups, members, messages, reactions, read receipts) that
//! answers like the connector does, with the same [`WhatsAppError`]s, and
//! reports to its observer the way the connector reports live traffic.
//!
//! Build a client on it with
//! `WhatsAppClient::with_backend(|observer| server.backend(observer), capacity)`,
//! then drive it with [`MockWhatsAppServer::controller`].
use crate::{
    validate_whatsapp_media, ConnectorObserver, ConnectorStatus, ConnectorUpdate, InboundWAMessage,
    SendOptions, WhatsAppBackend, WhatsAppError, WhatsAppGroup, WhatsAppOutboundMedia,
};
use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, Mutex},
};
use whatsapp_rust::async_trait;

/// The backend call a test can make fail.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MockOp {
    Start,
    ListGroups,
    Send,
    SendMedia,
    React,
    Edit,
    Revoke,
    MarkRead,
    Typing,
    AddMembers,
    RemoveMembers,
    CreateGroup,
}

/// One message the mock stores. Test data only.
#[derive(Clone, Debug, PartialEq)]
pub struct MockMessage {
    pub id: String,
    /// The sender's JID.
    pub sender: String,
    pub text: String,
    pub quoted: Option<String>,
    /// Mentioned JIDs.
    pub mentions: Vec<String>,
    /// MIME type and file name of a sent image or document.
    pub media: Option<(String, String)>,
    /// Sender JID to emoji.
    pub reactions: BTreeMap<String, String>,
    pub edited: bool,
    pub revoked: bool,
}

struct Group {
    name: String,
    members: Vec<String>,
}

#[derive(Default)]
struct State {
    me: String,
    names: BTreeMap<String, String>,
    /// People who refuse being added to groups.
    private: Vec<String>,
    groups: BTreeMap<String, Group>,
    /// Chat JID to messages, oldest first.
    chats: BTreeMap<String, Vec<MockMessage>>,
    /// Chat JID to message ids the account sent read receipts for.
    receipts: BTreeMap<String, Vec<String>>,
    typing: BTreeMap<String, usize>,
    connected: bool,
    next: u64,
    failures: VecDeque<(MockOp, WhatsAppError)>,
}

/// The mock WhatsApp. Cheap to clone; clones share state.
#[derive(Clone)]
pub struct MockWhatsAppServer {
    state: Arc<Mutex<State>>,
    observer: Arc<Mutex<Option<Arc<dyn ConnectorObserver>>>>,
}

/// A user JID for a phone number, e.g. `jid("15550000002")`.
pub fn jid(number: &str) -> String {
    format!("{number}@s.whatsapp.net")
}

fn valid_jid(value: &str) -> Result<(), WhatsAppError> {
    let (user, server) = value.split_once('@').ok_or(WhatsAppError::Invalid)?;
    if user.is_empty()
        || value.chars().any(char::is_whitespace)
        || !matches!(server, "s.whatsapp.net" | "g.us" | "lid")
    {
        return Err(WhatsAppError::Invalid);
    }
    Ok(())
}

impl MockWhatsAppServer {
    /// A WhatsApp whose linked account is `me` (a JID).
    pub fn new(me: &str, my_name: &str) -> Self {
        let mut names = BTreeMap::new();
        names.insert(me.to_owned(), my_name.to_owned());
        Self {
            state: Arc::new(Mutex::new(State { me: me.to_owned(), names, ..State::default() })),
            observer: Arc::new(Mutex::new(None)),
        }
    }

    /// The backend for one client: reports to `observer`.
    pub fn backend(&self, observer: Arc<dyn ConnectorObserver>) -> Self {
        *self.observer.lock().unwrap() = Some(observer);
        self.clone()
    }

    pub fn controller(&self) -> MockWhatsAppController {
        MockWhatsAppController { server: self.clone() }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn observer(&self) -> Option<Arc<dyn ConnectorObserver>> {
        self.observer.lock().unwrap().clone()
    }

    /// Fails with a queued error for `op`, or `Disconnected` before `start`.
    fn check(&self, op: MockOp) -> Result<std::sync::MutexGuard<'_, State>, WhatsAppError> {
        let mut state = self.lock();
        if let Some(at) = state.failures.iter().position(|(o, _)| *o == op) {
            let (_, error) = state.failures.remove(at).expect("found");
            return Err(error);
        }
        if !state.connected && op != MockOp::Start {
            return Err(WhatsAppError::Disconnected);
        }
        Ok(state)
    }
}

impl State {
    fn id(&mut self) -> String {
        self.next += 1;
        format!("3EB0MOCK{:012X}", self.next)
    }
    /// Can the account write to this chat?
    fn reachable(&self, chat: &str) -> Result<(), WhatsAppError> {
        valid_jid(chat)?;
        if chat.ends_with("@g.us") {
            match self.groups.get(chat) {
                Some(group) if group.members.contains(&self.me) => Ok(()),
                // Sending to a group the account is not in fails on the server.
                _ => Err(WhatsAppError::Send),
            }
        } else {
            Ok(())
        }
    }
    fn find(&mut self, chat: &str, id: &str) -> Option<&mut MockMessage> {
        self.chats.get_mut(chat)?.iter_mut().find(|m| m.id == id)
    }
    fn store(&mut self, chat: &str, message: MockMessage) {
        self.chats.entry(chat.to_owned()).or_default().push(message);
    }
}

/// Test-side handle: seed contacts and groups, act as other people, inject
/// failures and read back what the client sent.
pub struct MockWhatsAppController {
    server: MockWhatsAppServer,
}

impl MockWhatsAppController {
    pub fn add_contact(&self, jid: &str, name: &str) {
        self.server.lock().names.insert(jid.to_owned(), name.to_owned());
    }
    /// This person's privacy settings refuse being added to groups.
    pub fn refuse_group_adds(&self, jid: &str) {
        self.server.lock().private.push(jid.to_owned());
    }
    /// A group someone else made with the account in it; returns its JID.
    pub fn create_group(&self, name: &str, members: &[&str]) -> String {
        let mut state = self.server.lock();
        state.next += 1;
        let jid = format!("1203630{:011}@g.us", state.next);
        let mut all = vec![state.me.clone()];
        all.extend(members.iter().map(|m| (*m).to_owned()));
        state.groups.insert(jid.clone(), Group { name: name.to_owned(), members: all });
        jid
    }
    /// The group's members.
    pub fn members(&self, group: &str) -> Vec<String> {
        self.server.lock().groups.get(group).map(|g| g.members.clone()).unwrap_or_default()
    }
    /// A message from `sender` in `chat` (a group JID, or the sender's own
    /// JID for a direct chat), delivered to the client as live traffic.
    pub async fn post_as(&self, sender: &str, chat: &str, text: &str) -> String {
        let (id, name) = {
            let mut state = self.server.lock();
            let id = state.id();
            let name = state.names.get(sender).cloned();
            state.store(
                chat,
                MockMessage {
                    id: id.clone(),
                    sender: sender.to_owned(),
                    text: text.to_owned(),
                    quoted: None,
                    mentions: Vec::new(),
                    media: None,
                    reactions: BTreeMap::new(),
                    edited: false,
                    revoked: false,
                },
            );
            (id, name)
        };
        if let Some(observer) = self.server.observer() {
            let group = chat.ends_with("@g.us");
            observer
                .on_message(InboundWAMessage {
                    chat_jid: chat.to_owned(),
                    participant_jid: group.then(|| sender.to_owned()),
                    from_me: false,
                    sender_jid: chat.to_owned(),
                    message_id: id.clone(),
                    quoted_message_id: None,
                    text: text.to_owned(),
                    sender_name: name,
                    images: Vec::new(),
                })
                .await;
        }
        id
    }
    /// `sender` edits their message.
    pub async fn edit_as(&self, sender: &str, chat: &str, id: &str, text: &str) {
        if let Some(message) = self.server.lock().find(chat, id) {
            message.text = text.to_owned();
            message.edited = true;
        }
        self.update(ConnectorUpdate::Edited {
            chat_jid: chat.to_owned(),
            message_id: id.to_owned(),
            sender_jid: sender.to_owned(),
            text: text.to_owned(),
        })
        .await;
    }
    /// The sender deletes their message for everyone.
    pub async fn revoke_as(&self, chat: &str, id: &str) {
        if let Some(message) = self.server.lock().find(chat, id) {
            message.revoked = true;
        }
        self.update(ConnectorUpdate::Revoked {
            chat_jid: chat.to_owned(),
            message_id: id.to_owned(),
        })
        .await;
    }
    /// `reader` reads messages up to `id`.
    pub async fn read_as(&self, reader: &str, chat: &str, id: &str) {
        self.update(ConnectorUpdate::Read {
            chat_jid: chat.to_owned(),
            reader_jid: reader.to_owned(),
            message_ids: vec![id.to_owned()],
        })
        .await;
    }
    pub async fn typing_as(&self, user: &str, chat: &str) {
        self.update(ConnectorUpdate::Typing {
            chat_jid: chat.to_owned(),
            user_jid: user.to_owned(),
        })
        .await;
    }
    async fn update(&self, update: ConnectorUpdate) {
        if let Some(observer) = self.server.observer() {
            observer.on_update(update).await;
        }
    }
    /// Make the next `op` call fail with `error`.
    pub fn fail_next(&self, op: MockOp, error: WhatsAppError) {
        self.server.lock().failures.push_back((op, error));
    }
    /// Drop the connection, as a network loss does.
    pub fn disconnect(&self) {
        self.server.lock().connected = false;
        if let Some(observer) = self.server.observer() {
            observer.on_status_change(ConnectorStatus::Disconnected);
        }
    }
    /// The chat's messages, oldest first.
    pub fn messages(&self, chat: &str) -> Vec<MockMessage> {
        self.server.lock().chats.get(chat).cloned().unwrap_or_default()
    }
    /// Message ids the account sent read receipts for.
    pub fn receipts(&self, chat: &str) -> Vec<String> {
        self.server.lock().receipts.get(chat).cloned().unwrap_or_default()
    }
    pub fn typing_count(&self, chat: &str) -> usize {
        self.server.lock().typing.get(chat).copied().unwrap_or(0)
    }
}

#[async_trait]
impl WhatsAppBackend for MockWhatsAppServer {
    async fn start(&self) -> Result<(), WhatsAppError> {
        self.check(MockOp::Start)?.connected = true;
        if let Some(observer) = self.observer() {
            observer.on_status_change(ConnectorStatus::Connected);
        }
        Ok(())
    }
    async fn stop(&self) {
        self.lock().connected = false;
        if let Some(observer) = self.observer() {
            observer.on_status_change(ConnectorStatus::Disconnected);
        }
    }
    fn account_key(&self) -> Option<String> {
        let state = self.lock();
        state.connected.then(|| format!("mock-{}", state.me))
    }
    async fn list_groups(&self) -> Result<Vec<WhatsAppGroup>, WhatsAppError> {
        let state = self.check(MockOp::ListGroups)?;
        Ok(state
            .groups
            .iter()
            .filter(|(_, g)| g.members.contains(&state.me))
            .map(|(jid, g)| WhatsAppGroup { jid: jid.clone(), name: g.name.clone() })
            .collect())
    }
    async fn send(
        &self,
        jid: &str,
        text: &str,
        options: SendOptions,
    ) -> Result<String, WhatsAppError> {
        let mut state = self.check(MockOp::Send)?;
        state.reachable(jid)?;
        let id = state.id();
        let me = state.me.clone();
        // A reply quotes only a message the account has seen.
        let quoted = options
            .reply_to_id
            .filter(|q| state.chats.get(jid).is_some_and(|c| c.iter().any(|m| &m.id == q)));
        state.store(
            jid,
            MockMessage {
                id: id.clone(),
                sender: me,
                text: text.to_owned(),
                quoted,
                mentions: options.mentions.unwrap_or_default().into_iter().map(|m| m.id).collect(),
                media: None,
                reactions: BTreeMap::new(),
                edited: false,
                revoked: false,
            },
        );
        Ok(id)
    }
    async fn send_media(
        &self,
        jid: &str,
        media: WhatsAppOutboundMedia,
        options: SendOptions,
    ) -> Result<String, WhatsAppError> {
        validate_whatsapp_media(&media)?;
        let id = self.send(jid, media.caption.as_deref().unwrap_or(""), options).await?;
        if let Some(message) = self.lock().find(jid, &id) {
            message.media = Some((media.mime_type, media.filename));
        }
        Ok(id)
    }
    async fn react(
        &self,
        chat_jid: &str,
        message_id: &str,
        emoji: &str,
    ) -> Result<(), WhatsAppError> {
        if message_id.is_empty() {
            return Err(WhatsAppError::Invalid);
        }
        let mut state = self.check(MockOp::React)?;
        state.reachable(chat_jid)?;
        let me = state.me.clone();
        let message = state.find(chat_jid, message_id).ok_or(WhatsAppError::Send)?;
        if emoji.is_empty() {
            message.reactions.remove(&me);
        } else {
            message.reactions.insert(me, emoji.to_owned());
        }
        Ok(())
    }
    async fn edit(
        &self,
        chat_jid: &str,
        message_id: &str,
        text: &str,
    ) -> Result<(), WhatsAppError> {
        if message_id.is_empty() {
            return Err(WhatsAppError::Invalid);
        }
        let mut state = self.check(MockOp::Edit)?;
        state.reachable(chat_jid)?;
        let me = state.me.clone();
        // WhatsApp refuses edits to others' or deleted messages.
        let message = state
            .find(chat_jid, message_id)
            .filter(|m| m.sender == me && !m.revoked)
            .ok_or(WhatsAppError::Send)?;
        message.text = text.to_owned();
        message.edited = true;
        Ok(())
    }
    async fn revoke(&self, chat_jid: &str, message_id: &str) -> Result<(), WhatsAppError> {
        if message_id.is_empty() {
            return Err(WhatsAppError::Invalid);
        }
        let mut state = self.check(MockOp::Revoke)?;
        state.reachable(chat_jid)?;
        let me = state.me.clone();
        let message = state
            .find(chat_jid, message_id)
            .filter(|m| m.sender == me)
            .ok_or(WhatsAppError::Send)?;
        message.revoked = true;
        message.text.clear();
        Ok(())
    }
    async fn mark_read(&self, chat_jid: &str, message_id: &str) -> Result<(), WhatsAppError> {
        if message_id.is_empty() {
            return Err(WhatsAppError::Invalid);
        }
        valid_jid(chat_jid)?;
        let mut state = self.check(MockOp::MarkRead)?;
        // Like the connector: a group receipt needs the sender of a message it saw.
        if chat_jid.ends_with("@g.us") && state.find(chat_jid, message_id).is_none() {
            return Err(WhatsAppError::Invalid);
        }
        state.receipts.entry(chat_jid.to_owned()).or_default().push(message_id.to_owned());
        Ok(())
    }
    async fn typing(&self, chat_jid: &str) -> Result<(), WhatsAppError> {
        valid_jid(chat_jid)?;
        let mut state = self.check(MockOp::Typing)?;
        *state.typing.entry(chat_jid.to_owned()).or_default() += 1;
        Ok(())
    }
    async fn add_members(
        &self,
        group_jid: &str,
        members: &[String],
    ) -> Result<Vec<String>, WhatsAppError> {
        self.change(MockOp::AddMembers, group_jid, members, true)
    }
    async fn remove_members(
        &self,
        group_jid: &str,
        members: &[String],
    ) -> Result<Vec<String>, WhatsAppError> {
        self.change(MockOp::RemoveMembers, group_jid, members, false)
    }
    async fn create_group_with(
        &self,
        name: &str,
        members: &[String],
    ) -> Result<String, WhatsAppError> {
        if name.trim().is_empty() {
            return Err(WhatsAppError::Invalid);
        }
        for member in members {
            valid_jid(member)?;
        }
        let mut state = self.check(MockOp::CreateGroup)?;
        state.next += 1;
        let jid = format!("1203630{:011}@g.us", state.next);
        let mut all = vec![state.me.clone()];
        all.extend(members.iter().filter(|m| !state.private.contains(m)).cloned());
        state.groups.insert(jid.clone(), Group { name: name.to_owned(), members: all });
        Ok(jid)
    }
}

impl MockWhatsAppServer {
    fn change(
        &self,
        op: MockOp,
        group_jid: &str,
        members: &[String],
        add: bool,
    ) -> Result<Vec<String>, WhatsAppError> {
        if !group_jid.ends_with("@g.us") || members.is_empty() {
            return Err(WhatsAppError::Invalid);
        }
        valid_jid(group_jid)?;
        for member in members {
            valid_jid(member)?;
        }
        let mut state = self.check(op)?;
        state.reachable(group_jid)?;
        let private = state.private.clone();
        let group = state.groups.get_mut(group_jid).expect("reachable group");
        let mut refused = Vec::new();
        for member in members {
            let present = group.members.contains(member);
            match (add, present) {
                (true, false) if !private.contains(member) => group.members.push(member.clone()),
                (false, true) => group.members.retain(|m| m != member),
                _ => refused.push(member.clone()),
            }
        }
        Ok(refused)
    }
}
