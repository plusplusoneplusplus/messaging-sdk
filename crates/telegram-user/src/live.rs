//! The live stream. Telegram numbers what happens to an account, so a dropped
//! connection loses nothing: the client asks for what came after the last
//! number it saw. Only after a long absence does it have to read again.

use crate::client::Inner;
use crate::message::{message, pairs, reactions};
use crate::peers::{input_channel, Chat};
use grammers_session::updates::{MessageBoxes, PrematureEndReason, UpdatesLike};
use grammers_tl_types::enums::updates::{ChannelDifference, Difference, State};
use grammers_tl_types::enums::{self, SendMessageAction, Update};
use grammers_tl_types::{functions, types};
use messaging_connector::ConnectorStatus as Status;
use messaging_core::{ErrorCode, Event, EventSender, MessagingError, ReconcileReason, UserId};
use messaging_http::Backoff;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, OwnedMutexGuard};
use tokio::time::{sleep, timeout_at};

const CHANNEL_LIMIT: i32 = 100;

type Updates = OwnedMutexGuard<mpsc::Receiver<UpdatesLike>>;
type Batch = (Vec<(Update, grammers_session::updates::State)>, Vec<enums::User>, Vec<enums::Chat>);

pub(crate) async fn run(inner: Arc<Inner>, updates: Updates, sender: EventSender) {
    let mut live = Live {
        inner: &inner,
        updates,
        sender: &sender,
        boxes: MessageBoxes::new(),
        connected: false,
        backoff: Backoff::default(),
    };
    tokio::select! {
        _ = sender.closed() => {}
        _ = live.serve() => {}
    }
}

struct Live<'a> {
    inner: &'a Inner,
    updates: Updates,
    sender: &'a EventSender,
    boxes: MessageBoxes,
    connected: bool,
    backoff: Backoff,
}

impl Live<'_> {
    async fn send(&self, event: Event) {
        self.sender.deliver(event).await;
    }

    async fn up(&mut self) {
        if !std::mem::replace(&mut self.connected, true) {
            self.backoff.reset();
            self.send(Event::Status(Status::Connected)).await;
        }
    }

    async fn down(&mut self) {
        if std::mem::replace(&mut self.connected, false) {
            self.send(Event::Status(Status::Disconnected)).await;
        }
    }

    /// Waits before another try. `false` when the sign-in was ended.
    async fn failed(&mut self, error: MessagingError) -> bool {
        if error.code == ErrorCode::Authentication {
            self.send(Event::Status(Status::Error)).await;
            self.send(Event::Reconcile(ReconcileReason::Disconnected)).await;
            return false;
        }
        if error.code != ErrorCode::RateLimited {
            self.down().await;
        }
        let asked = Duration::from_millis(error.retry_after_ms.unwrap_or_default().into());
        sleep(self.backoff.next_delay().max(asked)).await;
        true
    }

    async fn serve(&mut self) {
        let api = &self.inner.api;
        self.send(Event::Status(Status::Connecting)).await;
        loop {
            match api.read(&functions::updates::GetState {}).await {
                Ok(State::State(state)) => {
                    self.boxes.set_state(state);
                    break;
                }
                Err(error) => {
                    if !self.failed(error).await {
                        return;
                    }
                }
            }
        }
        self.up().await;
        self.send(Event::Reconcile(ReconcileReason::Startup)).await;
        loop {
            let deadline = self.boxes.check_deadlines();
            if let Some(request) = self.boxes.get_difference() {
                match api.read(&request).await {
                    Ok(answer) => {
                        self.up().await;
                        let gap = matches!(answer, Difference::TooLong(_));
                        let batch = self.boxes.apply_difference(answer);
                        self.batch(batch).await;
                        if gap {
                            self.send(Event::Reconcile(ReconcileReason::Gap)).await;
                        }
                    }
                    Err(error) => {
                        if !self.failed(error).await {
                            return;
                        }
                    }
                }
                continue;
            }
            if let Some(request) = self.boxes.get_channel_difference() {
                if !self.channel(request).await {
                    return;
                }
                continue;
            }
            match timeout_at(deadline.into(), self.updates.recv()).await {
                Ok(Some(updates)) => {
                    if matches!(updates, UpdatesLike::ConnectionClosed) {
                        self.down().await;
                    }
                    self.skipped(&updates).await;
                    // A gap makes the next round ask for what is missing.
                    if let Ok(batch) = self.boxes.process_updates(updates) {
                        self.batch(batch).await;
                    }
                }
                Ok(None) => return self.down().await,
                Err(_) => {}
            }
        }
    }

    /// Reads what one large group missed. `false` when the sign-in was ended.
    async fn channel(&mut self, mut request: functions::updates::GetChannelDifference) -> bool {
        let enums::InputChannel::Channel(asked) = &request.channel else { return true };
        let chat = Chat::Channel(asked.channel_id);
        let peer = {
            let book = self.inner.book();
            // Broadcast channels are not shown, so not followed either.
            book.input(chat).filter(|_| book.is_shown(chat) == Some(true))
        };
        let Some(channel) = peer.as_ref().and_then(input_channel) else {
            self.boxes.end_channel_difference(PrematureEndReason::Banned);
            return true;
        };
        request.channel = channel;
        request.limit = CHANNEL_LIMIT;
        match self.inner.api.read(&request).await {
            Ok(answer) => {
                let gap = matches!(answer, ChannelDifference::TooLong(_));
                let batch = self.boxes.apply_channel_difference(answer);
                self.batch(batch).await;
                if gap {
                    self.changed(chat).await;
                }
            }
            Err(error) if matches!(error.code, ErrorCode::Permission | ErrorCode::NotFound) => {
                self.boxes.end_channel_difference(PrematureEndReason::Banned);
                self.changed(chat).await;
            }
            // Telegram has trouble with this group alone.
            Err(error) if error.code == ErrorCode::Rejected => {
                self.boxes.end_channel_difference(PrematureEndReason::TemporaryServerIssues);
                self.changed(chat).await;
            }
            Err(error) => return self.failed(error).await,
        }
        true
    }

    /// Large groups Telegram only says have changed. The boxes read what is
    /// new where they know the last number, which is not so for a group that
    /// was quiet since the start.
    async fn skipped(&self, updates: &UpdatesLike) {
        let list = match updates {
            UpdatesLike::Updates(enums::Updates::Updates(u)) => &u.updates,
            UpdatesLike::Updates(enums::Updates::Combined(u)) => &u.updates,
            _ => return,
        };
        for update in list {
            if let Update::ChannelTooLong(u) = update {
                self.changed(Chat::Channel(u.channel_id)).await;
            }
        }
    }

    async fn changed(&self, chat: Chat) {
        if self.inner.book().is_shown(chat) != Some(false) {
            self.send(Event::ConversationChanged { conversation: chat.id(), thread: None }).await;
        }
    }

    async fn batch(&self, (updates, users, chats): Batch) {
        self.inner.book().learn(&users, &chats);
        for (update, _) in updates {
            self.update(update).await;
        }
    }

    async fn update(&self, update: Update) {
        match update {
            Update::NewMessage(types::UpdateNewMessage { message, .. })
            | Update::NewChannelMessage(types::UpdateNewChannelMessage { message, .. }) => {
                self.message(message, true).await
            }
            Update::EditMessage(types::UpdateEditMessage { message, .. })
            | Update::EditChannelMessage(types::UpdateEditChannelMessage { message, .. }) => {
                self.message(message, false).await
            }
            Update::DeleteMessages(u) => {
                for id in u.messages {
                    // Telegram leaves out the chat. One not read since the start
                    // stays until its chat is read again.
                    let chat = self.inner.book().chat_of(id);
                    if let Some(chat) = chat {
                        self.deleted(chat, id).await;
                    }
                }
            }
            Update::DeleteChannelMessages(u) => {
                for id in u.messages {
                    self.deleted(Chat::Channel(u.channel_id), id).await;
                }
            }
            Update::MessageReactions(u) => self.reacted(u).await,
            Update::UserTyping(u) => {
                self.typing(Chat::User(u.user_id), Chat::User(u.user_id), &u.action).await
            }
            Update::ChatUserTyping(u) => {
                self.typing(Chat::Group(u.chat_id), Chat::of(&u.from_id), &u.action).await
            }
            Update::ChannelUserTyping(u) => {
                self.typing(Chat::Channel(u.channel_id), Chat::of(&u.from_id), &u.action).await
            }
            Update::ReadHistoryInbox(u) => self.read_by_me(Chat::of(&u.peer), u.max_id).await,
            Update::ReadChannelInbox(u) => {
                self.read_by_me(Chat::Channel(u.channel_id), u.max_id).await
            }
            Update::ReadHistoryOutbox(u) => {
                // In a group Telegram does not say who.
                if let chat @ Chat::User(_) = Chat::of(&u.peer) {
                    self.read(chat, chat.author(), u.max_id).await;
                }
            }
            Update::NotifySettings(types::UpdateNotifySettings {
                peer: enums::NotifyPeer::Peer(p),
                ..
            }) => self.changed(Chat::of(&p.peer)).await,
            Update::Channel(u) => self.changed(Chat::Channel(u.channel_id)).await,
            Update::ChannelTooLong(u) => self.changed(Chat::Channel(u.channel_id)).await,
            _ => {}
        }
    }

    async fn message(&self, found: enums::Message, new: bool) {
        // A service message tells of a new title, picture or member.
        if let enums::Message::Service(service) = &found {
            return self.changed(Chat::of(&service.peer_id)).await;
        }
        let shared = message(&found, &mut self.inner.book()).map(Box::new);
        if let Some(message) = shared {
            self.send(match new {
                true => Event::MessageAdded(message),
                false => Event::MessageEdited(message),
            })
            .await;
        }
    }

    async fn deleted(&self, chat: Chat, message: i32) {
        if self.inner.book().is_shown(chat) == Some(false) {
            return;
        }
        let message = message.to_string().into();
        self.send(Event::MessageDeleted { conversation: chat.id(), message }).await;
    }

    async fn typing(&self, chat: Chat, user: Chat, action: &SendMessageAction) {
        if matches!(action, SendMessageAction::SendMessageTypingAction) {
            self.send(Event::Typing { conversation: chat.id(), user: user.author() }).await;
        }
    }

    async fn read_by_me(&self, chat: Chat, up_to: i32) {
        let me = Chat::User(self.inner.book().me).author();
        self.read(chat, me, up_to).await;
    }

    async fn read(&self, chat: Chat, user: UserId, up_to: i32) {
        if self.inner.book().is_shown(chat) == Some(false) {
            return;
        }
        let up_to = up_to.to_string().into();
        self.send(Event::Read { conversation: chat.id(), user, up_to }).await;
    }

    /// Telegram repeats the whole list; tell what is different in it.
    async fn reacted(&self, update: types::UpdateMessageReactions) {
        let chat = Chat::of(&update.peer);
        let (now, before) = {
            let mut book = self.inner.book();
            if book.is_shown(chat) == Some(false) {
                return;
            }
            let (found, complete) = reactions(Some(&update.reactions), book.me);
            let now = pairs(&found);
            let before = book.see(chat, update.msg_id, now.clone());
            (now, before.filter(|_| complete))
        };
        let Some(before) = before else { return self.changed(chat).await };
        let message = || update.msg_id.to_string().into();
        for (user, key) in before.iter().filter(|pair| !now.contains(pair)) {
            self.send(Event::ReactionRemoved {
                conversation: chat.id(),
                message: message(),
                user: user.clone(),
                key: key.clone(),
            })
            .await;
        }
        for (user, key) in now.iter().filter(|pair| !before.contains(pair)) {
            self.send(Event::ReactionChanged {
                conversation: chat.id(),
                message: message(),
                user: user.clone(),
                key: Some(key.clone()),
            })
            .await;
        }
    }
}
