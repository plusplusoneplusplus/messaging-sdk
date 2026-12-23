//! The mock Telegram (`telegram_user::mock`) for Node tests, on loopback.
//! Chats go by the ids a session uses: `u7`, `g8` or `c9`.

use crate::store::{error, invalid};
use messaging_core::{ErrorCode, MessagingError};
use napi::{
    bindgen_prelude::{Buffer, PromiseRaw},
    Env, Result,
};
use napi_derive::napi;
use std::{sync::Mutex, time::Duration};
use telegram_user::mock::{
    Controller, Fault, MockServer, SentMessage, API_HASH, API_ID, CODE, PHONE,
};

#[napi(object, object_from_js = false)]
pub struct MockTelegramMessage {
    pub id: u32,
    pub from_self: bool,
    pub text: String,
    /// The message this one answers.
    pub reply_to: Option<u32>,
    pub has_file: bool,
    pub reactions: Vec<String>,
}

/// A server with only the account on it, signed in as user 1000 until
/// `revoke`. The methods ending in `As` act as another person.
#[napi]
pub struct NativeMockTelegramServer {
    server: Mutex<Option<MockServer>>,
    control: Controller,
    address: String,
    session: String,
}

#[napi]
impl NativeMockTelegramServer {
    #[napi]
    pub fn start(env: &Env) -> Result<PromiseRaw<'_, NativeMockTelegramServer>> {
        env.spawn_future(async {
            let server = MockServer::start().await;
            let (control, address) = (server.controller(), server.address());
            let session = server.session().to_secret();
            Ok(Self { server: Mutex::new(Some(server)), control, address, session })
        })
    }

    /// For a sign-in's `mockAddress`.
    #[napi(getter)]
    pub fn address(&self) -> String {
        self.address.clone()
    }

    /// The account's finished sign-in.
    #[napi(getter)]
    pub fn session(&self) -> String {
        self.session.clone()
    }

    #[napi(getter)]
    pub fn api_id(&self) -> i32 {
        API_ID
    }

    #[napi(getter)]
    pub fn api_hash(&self) -> String {
        API_HASH.into()
    }

    #[napi(getter)]
    pub fn phone(&self) -> String {
        PHONE.into()
    }

    /// The code every sign-in gets.
    #[napi(getter)]
    pub fn code(&self) -> String {
        CODE.into()
    }

    #[napi(getter)]
    pub fn signed_in(&self) -> bool {
        self.control.is_signed_in()
    }

    /// Later sign-ins need this password too.
    #[napi]
    pub fn set_password(&self, password: String) {
        self.control.set_password(&password);
    }

    /// Adds a person and the chat with them, `u<id>`.
    #[napi]
    pub fn add_user(&self, id: u32, name: String) {
        self.control.add_user(id.into(), &name);
    }

    /// `g<id>` makes a small group, `c<id>` a large one.
    #[napi]
    pub fn add_group(&self, chat_id: String, title: String, members: Vec<u32>) -> Result<()> {
        if !chat_id.starts_with(['g', 'c']) || chat_id[1..].parse::<u32>().is_err() {
            return Err(invalid());
        }
        let members: Vec<i64> = members.into_iter().map(Into::into).collect();
        self.control.add_group(&chat_id, &title, &members);
        Ok(())
    }

    #[napi]
    pub fn arrange(
        &self,
        chat_id: String,
        pinned: bool,
        archived: bool,
        muted: bool,
    ) -> Result<()> {
        self.known(&chat_id)?;
        self.control.arrange(&chat_id, pinned, archived, muted);
        Ok(())
    }

    /// Returns the message's id. The account itself is user 1000.
    #[napi]
    pub fn post_as(&self, user_id: u32, chat_id: String, text: String) -> Result<u32> {
        self.known(&chat_id)?;
        Ok(self.control.post(&chat_id, user_id.into(), &text) as u32)
    }

    #[napi]
    pub fn share_file_as(
        &self,
        user_id: u32,
        chat_id: String,
        name: String,
        mime_type: String,
        data: Buffer,
    ) -> Result<u32> {
        self.known(&chat_id)?;
        let id = self.control.share_file(&chat_id, user_id.into(), &name, &mime_type, &data);
        Ok(id as u32)
    }

    #[napi]
    pub fn edit(&self, chat_id: String, message_id: u32, text: String) -> Result<()> {
        let id = self.known_message(&chat_id, message_id)?;
        self.control.edit(&chat_id, id, &text);
        Ok(())
    }

    #[napi]
    pub fn delete(&self, chat_id: String, message_id: u32) -> Result<()> {
        let id = self.known_message(&chat_id, message_id)?;
        self.control.delete(&chat_id, id);
        Ok(())
    }

    #[napi]
    pub fn type_as(&self, user_id: u32, chat_id: String) -> Result<()> {
        self.known(&chat_id)?;
        self.control.type_in(&chat_id, user_id.into());
        Ok(())
    }

    /// Oldest first.
    #[napi]
    pub fn messages(&self, chat_id: String) -> Result<Vec<MockTelegramMessage>> {
        self.known(&chat_id)?;
        let message = |m: SentMessage| MockTelegramMessage {
            id: m.id as u32,
            from_self: m.from_self,
            text: m.text,
            reply_to: m.reply_to.map(|id| id as u32),
            has_file: m.file.is_some(),
            reactions: m.reactions.into_iter().map(|(emoji, _)| emoji).collect(),
        };
        Ok(self.control.sent(&chat_id).into_iter().map(message).collect())
    }

    #[napi]
    pub fn read_up_to(&self, chat_id: String) -> Result<u32> {
        self.known(&chat_id)?;
        Ok(self.control.read_up_to(&chat_id) as u32)
    }

    /// How often the account showed as typing.
    #[napi]
    pub fn typing_count(&self, chat_id: String) -> Result<u32> {
        self.known(&chat_id)?;
        Ok(self.control.typed(&chat_id) as u32)
    }

    /// Ends the sign-in, as from the list of devices on a phone.
    #[napi]
    pub fn revoke(&self) {
        self.control.revoke();
    }

    /// Answers the next call of a method, such as `messages.sendMessage`,
    /// with a Telegram error.
    #[napi]
    pub fn refuse_next(&self, method: String, status: i32, name: String) {
        self.control.fail_next(&[&method], Fault::error(status, &name));
    }

    /// Cuts every connection.
    #[napi]
    pub fn drop_connection(&self) {
        self.control.drop_connections();
    }

    /// Waits until the account asked `count` times in total where its live
    /// events stand, which it does whenever they start.
    #[napi]
    pub fn connected<'env>(&self, env: &'env Env, count: u32) -> Result<PromiseRaw<'env, ()>> {
        let control = self.control.clone();
        env.spawn_future(async move {
            let asked = control.wait_for("updates.getState", count as usize);
            tokio::time::timeout(Duration::from_secs(30), asked)
                .await
                .map_err(|_| error(MessagingError::new(ErrorCode::Timeout)))
        })
    }

    /// Stops the server. Idempotent.
    #[napi]
    pub fn close(&self) {
        self.server.lock().unwrap_or_else(|e| e.into_inner()).take();
    }

    fn known(&self, chat: &str) -> Result<()> {
        if !self.control.has_chat(chat) {
            return Err(invalid());
        }
        Ok(())
    }

    fn known_message(&self, chat: &str, id: u32) -> Result<i32> {
        self.known(chat)?;
        let found = self.control.sent(chat).iter().any(|m| m.id == id as i32);
        found.then_some(id as i32).ok_or_else(invalid)
    }
}
