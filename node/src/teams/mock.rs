//! The in-memory Teams chat service (`teams::mock`) for Node tests: a
//! session given one with `useMockServer` sends every chat and media request
//! to it instead of Teams. Live events (Trouter) are not mocked: `watch`
//! fails with `Unsupported` on such a session.
use napi::bindgen_prelude::Buffer;
use napi_derive::napi;
use teams::mock::{MockChatKind, MockController, MockTeamsServer};

#[napi(object)]
pub struct MockTeamsMessage {
    pub id: String,
    /// The sender's user id.
    pub from_user_id: Option<String>,
    pub content: String,
    pub message_type: String,
    pub root_message_id: Option<String>,
    pub deleted: bool,
    pub edited: bool,
    pub image_ids: Vec<String>,
    /// The `properties.mentions` JSON the client sent.
    pub mentions_json: Option<String>,
}

#[napi(object)]
pub struct MockTeamsRequest {
    pub method: String,
    /// The endpoint, e.g. `PostMessage`; `None` for an unknown one.
    pub route: Option<String>,
    pub status: u32,
}

/// An in-memory Teams chat service whose account is `userId`.
#[napi]
pub struct NativeMockTeamsServer {
    pub(super) server: MockTeamsServer,
    control: MockController,
}

#[napi]
impl NativeMockTeamsServer {
    #[napi(constructor)]
    pub fn new(user_id: String, display_name: String) -> Self {
        let server = MockTeamsServer::new(&user_id, &display_name);
        let control = server.controller();
        Self { server, control }
    }

    #[napi]
    pub fn add_user(&self, user_id: String, display_name: String) {
        self.control.add_user(&user_id, &display_name);
    }

    /// `kind` is `oneOnOne`, `group` or `meeting`. Returns the chat id.
    #[napi]
    pub fn create_chat(
        &self,
        kind: String,
        topic: Option<String>,
        members: Vec<String>,
    ) -> napi::Result<String> {
        let kind = match kind.as_str() {
            "oneOnOne" => MockChatKind::OneOnOne,
            "group" => MockChatKind::Group,
            "meeting" => MockChatKind::Meeting,
            _ => return Err(napi::Error::from_reason("kind must be oneOnOne, group or meeting")),
        };
        let members: Vec<&str> = members.iter().map(String::as_str).collect();
        Ok(self.control.create_chat(kind, topic.as_deref(), &members))
    }

    /// Post `html` as `userId`. Returns the message id.
    #[napi]
    pub fn post_as(&self, user_id: String, chat_id: String, html: String) -> String {
        self.control.post_as(&user_id, &chat_id, &html)
    }

    #[napi]
    pub fn react_as(&self, user_id: String, chat_id: String, message_id: String, key: String) {
        self.control.react_as(&user_id, &chat_id, &message_id, &key);
    }

    /// Answer the next request with `status` instead of doing it.
    #[napi]
    pub fn fail_next(&self, status: u32, retry_after_seconds: Option<u32>) {
        self.control.fail_next(None, status as u16, retry_after_seconds.map(u64::from));
    }

    /// Every request fails with 401 from now on.
    #[napi]
    pub fn sign_out(&self) {
        self.control.sign_out();
    }

    /// The chat's messages, oldest first.
    #[napi]
    pub fn messages(&self, chat_id: String) -> Vec<MockTeamsMessage> {
        self.control
            .messages(&chat_id)
            .into_iter()
            .map(|m| MockTeamsMessage {
                id: m.id.unwrap_or_default(),
                from_user_id: m
                    .from
                    .as_deref()
                    .and_then(|f| f.strip_prefix("8:orgid:"))
                    .map(str::to_owned),
                content: m.content,
                message_type: m.messagetype,
                root_message_id: m.root_message_id,
                deleted: m.properties.deletetime.is_some(),
                edited: m.properties.edittime.is_some(),
                image_ids: m.amsreferences.unwrap_or_default(),
                mentions_json: m.properties.mentions,
            })
            .collect()
    }

    #[napi]
    pub fn read_position(&self, chat_id: String) -> Option<String> {
        self.control.read_position(&chat_id)
    }

    #[napi]
    pub fn typing_count(&self, chat_id: String) -> u32 {
        self.control.typing_count(&chat_id) as u32
    }

    /// The bytes of an uploaded image.
    #[napi]
    pub fn image(&self, image_id: String) -> Option<Buffer> {
        self.control.object(&image_id).map(Buffer::from)
    }

    #[napi]
    pub fn requests(&self) -> Vec<MockTeamsRequest> {
        self.control
            .requests()
            .into_iter()
            .map(|r| MockTeamsRequest {
                method: r.method,
                route: r.route.map(|route| {
                    let name = format!("{route:?}");
                    name.split([' ', '{']).next().unwrap_or_default().to_owned()
                }),
                status: r.status as u32,
            })
            .collect()
    }
}
