//! The mock Slack workspace (`slack::mock`) for Node tests, on a loopback
//! address a session's `baseUrl` can name.

use crate::store::{error, invalid};
use messaging_core::{ErrorCode, MessagingError};
use napi::{
    bindgen_prelude::{Buffer, PromiseRaw},
    Env, Result,
};
use napi_derive::napi;
use slack::mock::{Controller, MockServer, APP_TOKEN, ME, TOKEN};
use std::{sync::Mutex, time::Duration};

#[napi(object, object_from_js = false)]
pub struct MockSlackMessage {
    /// The message id.
    pub ts: String,
    pub user_id: Option<String>,
    pub text: String,
    /// The first message of its thread.
    pub thread_ts: Option<String>,
    pub file_names: Vec<String>,
    /// Slack emoji names.
    pub reactions: Vec<String>,
}

/// A workspace with only the signed-in account, `U0ME`, in it. The methods
/// ending in `As` act as another person.
#[napi]
pub struct NativeMockSlackServer {
    server: Mutex<Option<MockServer>>,
    control: Controller,
    base_url: String,
}

#[napi]
impl NativeMockSlackServer {
    #[napi]
    pub fn start(env: &Env) -> Result<PromiseRaw<'_, NativeMockSlackServer>> {
        env.spawn_future(async {
            let server = MockServer::start().await;
            let (control, base_url) = (server.controller(), server.base_url());
            Ok(Self { server: Mutex::new(Some(server)), control, base_url })
        })
    }

    #[napi(getter)]
    pub fn base_url(&self) -> String {
        self.base_url.clone()
    }

    #[napi(getter)]
    pub fn token(&self) -> String {
        TOKEN.into()
    }

    #[napi(getter)]
    pub fn app_token(&self) -> String {
        APP_TOKEN.into()
    }

    #[napi(getter)]
    pub fn user_id(&self) -> String {
        ME.into()
    }

    #[napi]
    pub fn add_user(&self, user_id: String, name: String) {
        self.control.add_user(&user_id, &name);
    }

    /// Adds a channel with the account and `others` in it.
    #[napi]
    pub fn add_channel(&self, channel_id: String, name: String, others: Vec<String>) {
        let others: Vec<_> = others.iter().map(String::as_str).collect();
        self.control.add_channel(&channel_id, &name, &others);
    }

    #[napi]
    pub fn add_direct_message(&self, channel_id: String, other: String) {
        self.control.add_direct_message(&channel_id, &other);
    }

    #[napi]
    pub fn add_group_message(&self, channel_id: String, others: Vec<String>) {
        let others: Vec<_> = others.iter().map(String::as_str).collect();
        self.control.add_group_message(&channel_id, &others);
    }

    /// `text` is in Slack's markup, so `<@U0ME>` mentions the account.
    /// Returns the message's ts.
    #[napi]
    pub fn post_as(
        &self,
        user_id: String,
        channel_id: String,
        text: String,
        thread_ts: Option<String>,
    ) -> Result<String> {
        self.known(&channel_id)?;
        Ok(match thread_ts {
            Some(root) => self.control.reply(&channel_id, &root, &user_id, &text),
            None => self.control.post(&channel_id, &user_id, &text),
        })
    }

    #[napi]
    pub fn share_file_as(
        &self,
        user_id: String,
        channel_id: String,
        name: String,
        mime_type: String,
        data: Buffer,
    ) -> Result<String> {
        self.known(&channel_id)?;
        Ok(self.control.share_file(&channel_id, &user_id, &name, &mime_type, &data))
    }

    #[napi]
    pub fn edit(&self, channel_id: String, ts: String, text: String) -> Result<()> {
        self.known_message(&channel_id, &ts)?;
        self.control.edit(&channel_id, &ts, &text);
        Ok(())
    }

    #[napi]
    pub fn delete(&self, channel_id: String, ts: String) -> Result<()> {
        self.known_message(&channel_id, &ts)?;
        self.control.delete(&channel_id, &ts);
        Ok(())
    }

    /// Oldest first, thread replies included.
    #[napi]
    pub fn messages(&self, channel_id: String) -> Vec<MockSlackMessage> {
        let message = |m: slack::wire::Message| MockSlackMessage {
            ts: m.ts,
            user_id: m.user,
            text: m.text,
            thread_ts: m.thread_ts,
            file_names: m.files.into_iter().filter_map(|f| f.name).collect(),
            reactions: m.reactions.into_iter().map(|r| r.name).collect(),
        };
        self.control.messages(&channel_id).into_iter().map(|p| message(p.message)).collect()
    }

    #[napi]
    pub fn read_up_to(&self, channel_id: String) -> Option<String> {
        self.control.read_up_to(&channel_id)
    }

    /// Refuses the token from now on.
    #[napi]
    pub fn revoke(&self) {
        self.control.revoke();
    }

    /// Answers the next call of a Web API method with a Slack error code.
    #[napi]
    pub fn refuse_next(&self, method: String, code: String) {
        self.control.refuse_next(&method, &code);
    }

    /// Cuts the live connection.
    #[napi]
    pub fn drop_connection(&self) {
        self.control.drop_socket();
    }

    /// Waits until `count` live connections were made in total.
    #[napi]
    pub fn connected<'env>(&self, env: &'env Env, count: u32) -> Result<PromiseRaw<'env, ()>> {
        let control = self.control.clone();
        env.spawn_future(async move {
            tokio::time::timeout(Duration::from_secs(30), control.connected(count as usize))
                .await
                .map_err(|_| error(MessagingError::new(ErrorCode::Timeout)))
        })
    }

    /// Stops the server. Idempotent.
    #[napi]
    pub fn close(&self) {
        self.server.lock().unwrap_or_else(|e| e.into_inner()).take();
    }

    fn known(&self, channel: &str) -> Result<()> {
        if self.control.members(channel).is_empty() {
            return Err(invalid());
        }
        Ok(())
    }

    fn known_message(&self, channel: &str, ts: &str) -> Result<()> {
        if self.control.messages(channel).iter().all(|m| m.message.ts != ts) {
            return Err(invalid());
        }
        Ok(())
    }
}
