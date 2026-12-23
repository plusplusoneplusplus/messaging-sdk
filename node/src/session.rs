//! `messaging-session` for JavaScript: one signed-in account with its chats,
//! channels, live events and notifications. Each network has a constructor of
//! its own; the rest is the same for all.

use crate::store::{
    error, invalid, kind_name, limit, to_conversation, to_hit, to_message, NativeMessageStore,
    StoredConversation, StoredMessage, StoredSearchHit,
};
use crate::telegram::TelegramDevice;
use messaging_core::notify::{GroupAlerts, NotifyPolicy, Reason};
use messaging_core::{
    Draft, ErrorCode, Mention, MessagingClient, MessagingError, OutboundAttachment,
};
use messaging_session::{ChatSession, SessionEvent, SessionOptions, SessionStatus};
use messaging_store::{MessageStore, SearchQuery};
use napi::{
    bindgen_prelude::{Buffer, Function, PromiseRaw},
    threadsafe_function::{ThreadsafeFunction, ThreadsafeFunctionCallMode},
    Env, Result,
};
use napi_derive::napi;
use slack::{SlackClient, SlackOptions};
use std::{
    future::Future,
    sync::{Arc, Mutex},
};
use telegram_user::{TelegramSession, TelegramUserClient};

/// Largest attachment JavaScript may ask for.
const MAX_DOWNLOAD: u32 = 100 * 1024 * 1024;

#[napi(object)]
pub struct SessionNotifyPolicy {
    /// `all`, `mentionsAndReplies` (default) or `off`, for group chats.
    /// Direct messages always notify.
    pub groups: Option<String>,
    /// The same choices for channels.
    pub channels: Option<String>,
    /// Keep counting unread messages but notify nothing.
    pub do_not_disturb: Option<bool>,
}

fn alerts(name: Option<&str>) -> Result<GroupAlerts> {
    Ok(match name {
        None | Some("mentionsAndReplies") => GroupAlerts::MentionsAndReplies,
        Some("all") => GroupAlerts::All,
        Some("off") => GroupAlerts::Off,
        Some(_) => return Err(invalid()),
    })
}

impl SessionNotifyPolicy {
    fn policy(&self) -> Result<NotifyPolicy> {
        Ok(NotifyPolicy {
            groups: alerts(self.groups.as_deref())?,
            channels: alerts(self.channels.as_deref())?,
            do_not_disturb: self.do_not_disturb.unwrap_or(false),
            ..NotifyPolicy::default()
        })
    }
}

/// Tokens: never log this.
#[napi(object, object_to_js = false)]
pub struct SlackSessionOptions {
    /// `xoxp-` (acts as the person) or `xoxb-` (as the app's bot).
    pub token: String,
    /// `xapp-` with `connections:write`, for live events.
    pub app_token: Option<String>,
    /// Another address for the Web API: HTTPS, or HTTP on loopback for a mock.
    pub base_url: Option<String>,
    pub notify: Option<SessionNotifyPolicy>,
    /// Conversations muted in the app.
    pub muted: Option<Vec<String>>,
}

/// A finished sign-in: never log this.
#[napi(object, object_to_js = false)]
pub struct TelegramSessionOptions {
    /// What `NativeTelegramSignIn` ended with.
    pub session: String,
    pub device: TelegramDevice,
    pub notify: Option<SessionNotifyPolicy>,
    /// Conversations muted in the app.
    pub muted: Option<Vec<String>>,
    /// Conversations the app keeps loud, even where Telegram has them muted.
    pub unmuted: Option<Vec<String>>,
}

/// What the person chose in the app.
struct Choices {
    notify: Option<SessionNotifyPolicy>,
    muted: Option<Vec<String>>,
    unmuted: Option<Vec<String>>,
}

#[napi(object, object_from_js = false)]
pub struct SessionAccount {
    pub provider: String,
    pub user_id: String,
    pub display_name: Option<String>,
    pub workspace_id: Option<String>,
    /// Untrusted provider text.
    pub workspace_name: Option<String>,
}

#[napi(object, object_from_js = false)]
pub struct SessionState {
    /// The network refused the sign-in: connect again with a new one.
    pub signed_out: bool,
    /// Live events are arriving.
    pub live: bool,
}

impl From<SessionStatus> for SessionState {
    fn from(status: SessionStatus) -> Self {
        Self { signed_out: status.signed_out, live: status.live }
    }
}

/// Newest first.
#[napi(object, object_from_js = false)]
pub struct SessionMessagePage {
    pub messages: Vec<StoredMessage>,
    /// Pass it back for the next older page.
    pub next: Option<String>,
}

#[napi(object, object_to_js = false)]
pub struct SessionMention {
    pub user_id: String,
    pub display_name: String,
}

#[napi(object, object_to_js = false)]
pub struct SessionFile {
    pub data: Buffer,
    pub filename: String,
    pub mime_type: String,
}

#[napi(object, object_to_js = false)]
pub struct SessionDraft {
    /// Plain text.
    pub text: String,
    pub mentions: Option<Vec<SessionMention>>,
    /// Answers this message, in its thread where the network has threads.
    pub reply_to: Option<String>,
    pub files: Option<Vec<SessionFile>>,
}

impl From<SessionDraft> for Draft {
    fn from(draft: SessionDraft) -> Self {
        let mention =
            |m: SessionMention| Mention { user: m.user_id.into(), display_name: m.display_name };
        let file = |f: SessionFile| OutboundAttachment {
            bytes: f.data.into(),
            filename: f.filename,
            mime_type: f.mime_type,
        };
        Self {
            text: draft.text,
            html: false,
            mentions: draft.mentions.unwrap_or_default().into_iter().map(mention).collect(),
            reply_to: draft.reply_to.map(Into::into),
            attachments: draft.files.unwrap_or_default().into_iter().map(file).collect(),
        }
    }
}

/// One notification to show, replacing any earlier one of the conversation.
#[napi(object, object_from_js = false)]
pub struct SessionNotification {
    pub conversation_id: String,
    pub message_id: String,
    /// The chat's or channel's name. Untrusted provider text.
    pub title: Option<String>,
    pub sender: Option<String>,
    /// One plain line, at most 140 characters. Untrusted provider text.
    pub preview: String,
    /// `direct`, `mention`, `reply` or `group`.
    pub reason: String,
    /// Unread messages in the conversation, this one included.
    pub unread: u32,
    pub at_ms: Option<f64>,
}

#[napi(discriminant = "kind", discriminant_case = "camelCase", object_from_js = false)]
pub enum MessagingSessionEvent {
    MessageAdded {
        message: StoredMessage,
    },
    MessageEdited {
        message: StoredMessage,
    },
    MessageDeleted {
        conversation_id: String,
        message_id: String,
    },
    Typing {
        conversation_id: String,
        user_id: String,
    },
    /// Re-read this conversation.
    Changed {
        conversation_id: String,
    },
    /// Re-read everything on screen.
    Refreshed,
    Notify {
        notification: SessionNotification,
        total_unread: u32,
    },
    /// A notified message was deleted: remove its notification.
    Retract {
        conversation_id: String,
        message_id: String,
        total_unread: u32,
    },
    /// The conversation was read: clear its notifications.
    Clear {
        conversation_id: String,
        total_unread: u32,
    },
    Status {
        state: SessionState,
    },
}

impl From<SessionEvent> for MessagingSessionEvent {
    fn from(event: SessionEvent) -> Self {
        match event {
            SessionEvent::MessageAdded(m) => Self::MessageAdded { message: to_message(*m) },
            SessionEvent::MessageEdited(m) => Self::MessageEdited { message: to_message(*m) },
            SessionEvent::MessageDeleted { conversation, message } => Self::MessageDeleted {
                conversation_id: conversation.to_string(),
                message_id: message.to_string(),
            },
            SessionEvent::Typing { conversation, user } => Self::Typing {
                conversation_id: conversation.to_string(),
                user_id: user.to_string(),
            },
            SessionEvent::Changed { conversation } => {
                Self::Changed { conversation_id: conversation.to_string() }
            }
            SessionEvent::Refreshed => Self::Refreshed,
            SessionEvent::Notify { notification: n, total_unread } => Self::Notify {
                notification: SessionNotification {
                    conversation_id: n.conversation.to_string(),
                    message_id: n.message.to_string(),
                    title: n.title,
                    sender: n.sender,
                    preview: n.preview,
                    reason: match n.reason {
                        Reason::Direct => "direct",
                        Reason::Mention => "mention",
                        Reason::Reply => "reply",
                        Reason::Group => "group",
                    }
                    .into(),
                    unread: n.unread,
                    at_ms: n.at.map(|at| at.timestamp_millis() as f64),
                },
                total_unread,
            },
            SessionEvent::Retract { conversation, message, total_unread } => Self::Retract {
                conversation_id: conversation.to_string(),
                message_id: message.to_string(),
                total_unread,
            },
            SessionEvent::Clear { conversation, total_unread } => {
                Self::Clear { conversation_id: conversation.to_string(), total_unread }
            }
            SessionEvent::Status(status) => Self::Status { state: status.into() },
        }
    }
}

type Callback =
    ThreadsafeFunction<MessagingSessionEvent, (), MessagingSessionEvent, napi::Status, false, true>;

/// One signed-in account. The store it was made with may hold others too.
#[napi]
pub struct NativeMessagingSession {
    /// `None` once closed, so the store's files are free without waiting for
    /// JavaScript to collect this object.
    session: Mutex<Option<Arc<ChatSession>>>,
}

impl NativeMessagingSession {
    fn session(&self) -> Result<Arc<ChatSession>> {
        self.session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or_else(|| error(MessagingError::new(ErrorCode::Closed)))
    }

    fn run<'env, T, F>(
        &self,
        env: &'env Env,
        work: impl FnOnce(Arc<ChatSession>) -> F,
    ) -> Result<PromiseRaw<'env, T>>
    where
        T: napi::bindgen_prelude::ToNapiValue + Send + 'static,
        F: Future<Output = messaging_core::Result<T>> + Send + 'static,
    {
        let work = work(self.session()?);
        env.spawn_future(async move { work.await.map_err(error) })
    }
}

impl NativeMessagingSession {
    /// Starts a session on the client that `connect` signs in.
    fn start<'env>(
        env: &'env Env,
        store: &NativeMessageStore,
        choices: Choices,
        on_event: Function<'_, MessagingSessionEvent, ()>,
        connect: impl Future<Output = messaging_core::Result<Arc<dyn MessagingClient>>> + Send + 'static,
    ) -> Result<PromiseRaw<'env, Self>> {
        let store: Arc<dyn MessageStore> = Arc::new(store.handle()?);
        let policy = choices.notify.map(|p| p.policy()).transpose()?.unwrap_or_default();
        let mutes = [(choices.muted, true), (choices.unmuted, false)];
        let mutes = mutes
            .into_iter()
            .flat_map(|(ids, muted)| ids.into_iter().flatten().map(move |id| (id.into(), muted)))
            .collect();
        let callback: Callback = on_event
            .build_threadsafe_function()
            .callee_handled::<false>()
            .weak::<true>()
            .build()?;
        env.spawn_future(async move {
            let client = connect.await.map_err(error)?;
            let options = SessionOptions { policy, mutes, ..SessionOptions::default() };
            let session = ChatSession::start(client, store, options, move |event| {
                callback.call(event.into(), ThreadsafeFunctionCallMode::NonBlocking);
            })
            .map_err(error)?;
            Ok(Self { session: Mutex::new(Some(Arc::new(session))) })
        })
    }
}

#[napi]
impl NativeMessagingSession {
    /// Checks the tokens with Slack and starts the session.
    #[napi]
    pub fn connect_slack<'env>(
        env: &'env Env,
        store: &NativeMessageStore,
        options: SlackSessionOptions,
        #[napi(ts_arg_type = "(event: MessagingSessionEvent) => void")] on_event: Function<
            '_,
            MessagingSessionEvent,
            (),
        >,
    ) -> Result<PromiseRaw<'env, NativeMessagingSession>> {
        let mut slack = SlackOptions::new(options.token);
        slack.app_token = options.app_token;
        if let Some(base_url) = options.base_url {
            slack.base_url = base_url;
        }
        let choices = Choices { notify: options.notify, muted: options.muted, unmuted: None };
        Self::start(env, store, choices, on_event, async move {
            Ok(Arc::new(SlackClient::connect(slack).await?) as Arc<dyn MessagingClient>)
        })
    }

    /// Checks the sign-in with Telegram and starts the session.
    #[napi]
    pub fn connect_telegram<'env>(
        env: &'env Env,
        store: &NativeMessageStore,
        options: TelegramSessionOptions,
        #[napi(ts_arg_type = "(event: MessagingSessionEvent) => void")] on_event: Function<
            '_,
            MessagingSessionEvent,
            (),
        >,
    ) -> Result<PromiseRaw<'env, NativeMessagingSession>> {
        let session = TelegramSession::from_secret(&options.session).map_err(error)?;
        let device = options.device.into();
        let choices =
            Choices { notify: options.notify, muted: options.muted, unmuted: options.unmuted };
        Self::start(env, store, choices, on_event, async move {
            let client = TelegramUserClient::connect(&session, &device).await?;
            Ok(Arc::new(client) as Arc<dyn MessagingClient>)
        })
    }

    #[napi]
    pub fn account(&self) -> Result<SessionAccount> {
        let session = self.session()?;
        let account = session.account();
        let workspace = session.workspace();
        Ok(SessionAccount {
            provider: account.provider.into(),
            user_id: account.id.to_string(),
            display_name: account.display_name,
            workspace_id: workspace.as_ref().map(|w| w.id.clone()),
            workspace_name: workspace.and_then(|w| w.name),
        })
    }

    #[napi]
    pub fn state(&self) -> Result<SessionState> {
        Ok(self.session()?.status().into())
    }

    #[napi]
    pub fn total_unread(&self) -> Result<u32> {
        Ok(self.session()?.total_unread())
    }

    /// `direct`, `group`, `channel`..., once the session has met it.
    #[napi]
    pub fn kind(&self, conversation_id: String) -> Result<Option<&'static str>> {
        Ok(self.session()?.kind(&conversation_id.into()).map(kind_name))
    }

    /// Direct and group chats, newest activity first.
    #[napi]
    pub fn chats<'env>(&self, env: &'env Env) -> Result<PromiseRaw<'env, Vec<StoredConversation>>> {
        self.run(
            env,
            |s| async move { Ok(s.chats().await?.into_iter().map(to_conversation).collect()) },
        )
    }

    /// The channels the account is in, by name.
    #[napi]
    pub fn channels<'env>(
        &self,
        env: &'env Env,
    ) -> Result<PromiseRaw<'env, Vec<StoredConversation>>> {
        self.run(env, |s| async move {
            Ok(s.channels().await?.into_iter().map(to_conversation).collect())
        })
    }

    #[napi]
    pub fn messages<'env>(
        &self,
        env: &'env Env,
        conversation_id: String,
        page: Option<String>,
    ) -> Result<PromiseRaw<'env, SessionMessagePage>> {
        self.run(env, |s| async move {
            let page = s.messages(&conversation_id.into(), page.as_deref()).await?;
            let messages = page.messages.into_iter().map(to_message).collect();
            Ok(SessionMessagePage { messages, next: page.next })
        })
    }

    /// A message and the replies to it, oldest first.
    #[napi]
    pub fn thread<'env>(
        &self,
        env: &'env Env,
        conversation_id: String,
        root_message_id: String,
    ) -> Result<PromiseRaw<'env, Vec<StoredMessage>>> {
        self.run(env, |s| async move {
            let messages = s.thread(&conversation_id.into(), &root_message_id.into()).await?;
            Ok(messages.into_iter().map(to_message).collect())
        })
    }

    /// Returns the new message's id.
    #[napi]
    pub fn send<'env>(
        &self,
        env: &'env Env,
        conversation_id: String,
        draft: SessionDraft,
    ) -> Result<PromiseRaw<'env, String>> {
        let draft = Draft::from(draft);
        self.run(
            env,
            |s| async move { Ok(s.send(&conversation_id.into(), draft).await?.to_string()) },
        )
    }

    #[napi]
    pub fn edit<'env>(
        &self,
        env: &'env Env,
        conversation_id: String,
        message_id: String,
        draft: SessionDraft,
    ) -> Result<PromiseRaw<'env, ()>> {
        let draft = Draft::from(draft);
        self.run(env, |s| async move {
            s.edit(&conversation_id.into(), &message_id.into(), draft).await
        })
    }

    #[napi]
    pub fn delete<'env>(
        &self,
        env: &'env Env,
        conversation_id: String,
        message_id: String,
    ) -> Result<PromiseRaw<'env, ()>> {
        self.run(
            env,
            |s| async move { s.delete(&conversation_id.into(), &message_id.into()).await },
        )
    }

    /// `reaction` is an emoji or the network's name for one.
    #[napi]
    pub fn react<'env>(
        &self,
        env: &'env Env,
        conversation_id: String,
        message_id: String,
        reaction: String,
    ) -> Result<PromiseRaw<'env, ()>> {
        self.run(env, |s| async move {
            s.react(&conversation_id.into(), &message_id.into(), &reaction).await
        })
    }

    #[napi]
    pub fn set_typing<'env>(
        &self,
        env: &'env Env,
        conversation_id: String,
    ) -> Result<PromiseRaw<'env, ()>> {
        self.run(env, |s| async move { s.set_typing(&conversation_id.into()).await })
    }

    /// Moves the read position on the network and clears notifications.
    #[napi]
    pub fn mark_read<'env>(
        &self,
        env: &'env Env,
        conversation_id: String,
        message_id: String,
    ) -> Result<PromiseRaw<'env, ()>> {
        self.run(
            env,
            |s| async move { s.mark_read(&conversation_id.into(), &message_id.into()).await },
        )
    }

    /// Clears notifications without telling the network.
    #[napi]
    pub fn viewed(&self, conversation_id: String) -> Result<()> {
        self.session()?.viewed(&conversation_id.into());
        Ok(())
    }

    #[napi]
    pub fn set_muted(&self, conversation_id: String, muted: bool) -> Result<()> {
        self.session()?.set_muted(&conversation_id.into(), muted);
        Ok(())
    }

    #[napi]
    pub fn set_notify_policy(&self, policy: SessionNotifyPolicy) -> Result<()> {
        self.session()?.set_policy(policy.policy()?);
        Ok(())
    }

    #[napi]
    pub fn download<'env>(
        &self,
        env: &'env Env,
        conversation_id: String,
        message_id: String,
        attachment_id: String,
        max_bytes: u32,
    ) -> Result<PromiseRaw<'env, Buffer>> {
        if max_bytes == 0 || max_bytes > MAX_DOWNLOAD {
            return Err(invalid());
        }
        self.run(env, |s| async move {
            let bytes = s
                .download(
                    &conversation_id.into(),
                    &message_id.into(),
                    &attachment_id,
                    max_bytes as usize,
                )
                .await?;
            Ok(bytes.into())
        })
    }

    /// Searches the stored chats, newest first.
    #[napi]
    pub fn search<'env>(
        &self,
        env: &'env Env,
        text: String,
        conversation_id: Option<String>,
        max: u32,
    ) -> Result<PromiseRaw<'env, Vec<StoredSearchHit>>> {
        let query =
            SearchQuery { text, conversation: conversation_id.map(Into::into), limit: limit(max)? };
        self.run(
            env,
            |s| async move { Ok(s.search(&query).await?.into_iter().map(to_hit).collect()) },
        )
    }

    /// Ends the sign-in on the network, where it has one to end.
    #[napi]
    pub fn sign_out<'env>(&self, env: &'env Env) -> Result<PromiseRaw<'env, ()>> {
        self.run(env, |s| async move { s.sign_out().await })
    }

    /// Ends the live connection and lets go of the store; no events follow and
    /// later calls fail with `Closed`. Idempotent.
    #[napi]
    pub fn close(&self) {
        if let Some(session) = self.session.lock().unwrap_or_else(|e| e.into_inner()).take() {
            session.close();
        }
    }
}
