//! Typed definition of the Teams chat service (IC3 chatsvc) and media
//! service (AMS) endpoints this SDK calls: the request bodies it sends, the
//! responses it reads, and [`Route`], which names the endpoint a request is
//! for. The client builds its write bodies from these types and the mock
//! server (feature `mock`) parses requests and answers with them, so the two
//! describe one interface.
//!
//! Field names follow the service's own spelling. Reads stay lenient on the
//! client side: a field the service leaves out is `None`, and fields this
//! SDK does not use are kept in `extra` so nothing is dropped on a round trip.
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use url::Url;

/// `properties.mentions` item type for a person mention.
pub const MENTION_TYPE: &str = "http://schema.skype.com/Mention";
/// The message type of a typing indicator.
pub const TYPING: &str = "Control/Typing";
/// The message type of an ordinary rich message.
pub const RICH_TEXT: &str = "RichText/Html";

/// One conversation (chat) as `GET conversations` and `GET conversations/{id}` return it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Conversation {
    pub id: String,
    #[serde(rename = "threadProperties", default)]
    pub thread_properties: ThreadProperties,
    #[serde(default)]
    pub properties: ConversationProperties,
    #[serde(
        rename = "lastMessage",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub last_message: Option<Message>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ThreadProperties {
    /// `chat` or `meeting` (channels and spaces use other values).
    #[serde(
        rename = "threadType",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub thread_type: Option<String>,
    /// `OneToOneChat`, `Chat` or `Meeting`.
    #[serde(
        rename = "productThreadType",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub product_thread_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ConversationProperties {
    /// The read position: `<message id>;<set at, ms>;<message id>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consumptionhorizon: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Paging data on a list response.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Metadata {
    /// The next (older) page, as an absolute URL on the same collection.
    #[serde(
        rename = "backwardLink",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub backward_link: Option<String>,
    #[serde(rename = "syncState", default, skip_serializing_if = "Option::is_none")]
    pub sync_state: Option<String>,
}

/// `GET conversations`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ConversationPage {
    pub conversations: Vec<Conversation>,
    #[serde(rename = "_metadata", default)]
    pub metadata: Metadata,
}

/// `GET conversations/{id}/messages`, newest first.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MessagePage {
    pub messages: Vec<Message>,
    #[serde(rename = "_metadata", default)]
    pub metadata: Metadata,
}

/// One message. The same shape is read from history and written to
/// `POST conversations/{id}/messages` (new message or typing) and
/// `PUT conversations/{id}/messages/{message}` (edit).
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Message {
    /// The arrival time in milliseconds, as digits. `-1` on a new message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversationid: Option<String>,
    /// The sender's MRI, `8:orgid:<user id>` for a person.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imdisplayname: Option<String>,
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub messagetype: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contenttype: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clientmessageid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub composetime: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub originalarrivaltime: Option<String>,
    /// Last change, in milliseconds, as digits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// The thread root, for a reply in a threaded conversation.
    #[serde(
        rename = "rootMessageId",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub root_message_id: Option<String>,
    /// Media objects the content's images point at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub amsreferences: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "MessageProperties::is_empty")]
    pub properties: MessageProperties,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MessageProperties {
    /// A JSON array of [`Mention`], as a string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mentions: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emotions: Option<Vec<Emotion>>,
    /// A JSON array of shared files, as a string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<String>,
    /// Set (milliseconds, as digits) once the message is deleted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deletetime: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edittime: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}
/// Message text never reaches a log: `Debug` shows only its length.
impl std::fmt::Debug for Message {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Message")
            .field("id", &self.id)
            .field("conversationid", &self.conversationid)
            .field("messagetype", &self.messagetype)
            .field("content_len", &self.content.len())
            .field("version", &self.version)
            .finish_non_exhaustive()
    }
}

impl MessageProperties {
    fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

/// One entry of `properties.mentions`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Mention {
    #[serde(rename = "@type")]
    pub kind: String,
    /// The `itemid` of the mention's span in the content.
    pub itemid: String,
    pub mri: String,
    #[serde(rename = "mentionType")]
    pub mention_type: String,
    #[serde(rename = "displayName")]
    pub display_name: String,
}

/// One reaction on a message, with who added it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Emotion {
    pub key: String,
    pub users: Vec<EmotionUser>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EmotionUser {
    pub mri: String,
    /// When it was added, in milliseconds.
    pub time: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
}

/// The answer to a new message.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SendResult {
    /// The new message's id.
    #[serde(rename = "OriginalArrivalTime")]
    pub original_arrival_time: u64,
}

/// `PUT` / `DELETE conversations/{id}/messages/{message}/properties?name=emotions`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EmotionUpdate {
    pub emotions: EmotionKey,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EmotionKey {
    pub key: String,
    /// When it was set, in milliseconds. Left out on removal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<i64>,
}

/// `PUT conversations/{id}/properties?name=consumptionhorizon`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HorizonUpdate {
    pub consumptionhorizon: String,
}

/// `GET threads/{id}?view=msnp24Equivalent`: a chat's roster.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Thread {
    pub id: String,
    #[serde(default)]
    pub properties: ThreadProperties,
    #[serde(default)]
    pub members: Vec<Member>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Member {
    /// The member's MRI.
    pub id: String,
    #[serde(
        rename = "friendlyName",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub friendly_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
}

/// AMS `POST /v1/objects/`: create a media object before uploading it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CreateObject {
    #[serde(rename = "type")]
    pub kind: String,
    /// Who may read it: conversation id to `["read"]`.
    pub permissions: BTreeMap<String, Vec<String>>,
    #[serde(rename = "sharingMode")]
    pub sharing_mode: String,
    pub filename: String,
}
/// The answer to [`CreateObject`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CreatedObject {
    pub id: String,
}

/// Live events: the Trouter push channel and its registrar.
///
/// Trouter is a WebSocket speaking socket.io v0.9 frames
/// (`kind:id:endpoint:data`). The client authenticates with a `5:::` event,
/// the service answers `trouter.connected` with a forwarding URL, the client
/// registers that URL with the registrar, and from then on every chat change
/// arrives as a `3:::` request frame whose body is an [`EventBody`]. The
/// client answers each request frame and each `+` ack.
pub mod trouter {
    use super::{Map, Message, Value};
    use serde::{Deserialize, Serialize};

    /// `5:::` event names.
    pub const AUTHENTICATE: &str = "user.authenticate";
    pub const CONNECTED: &str = "trouter.connected";
    /// Events were dropped on the service side: re-read what is on screen.
    pub const MESSAGE_LOSS: &str = "trouter.message_loss";

    /// `EventBody::kind` for a chat change.
    pub const EVENT_MESSAGE: &str = "EventMessage";
    /// `EventBody::resource_type` values.
    pub const NEW_MESSAGE: &str = "NewMessage";
    pub const EDITED_MESSAGE: &str = "EditedMessage";
    pub const CONVERSATION_UPDATE: &str = "ConversationUpdate";

    /// A `5:::` event frame's JSON.
    #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
    pub struct Event {
        pub name: String,
        #[serde(default)]
        pub args: Vec<Value>,
    }
    /// `trouter.connected`'s first argument.
    #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
    pub struct Connected {
        /// The forwarding URL to register.
        pub surl: String,
        #[serde(flatten)]
        pub extra: Map<String, Value>,
    }
    /// A `3:::` request frame's JSON.
    #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
    pub struct Request {
        pub id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub method: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub url: Option<String>,
        /// An [`EventBody`], as a JSON string.
        pub body: String,
    }
    /// What changed.
    #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
    pub struct EventBody {
        #[serde(rename = "type")]
        pub kind: String,
        #[serde(rename = "resourceType")]
        pub resource_type: String,
        #[serde(
            rename = "resourceLink",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        pub resource_link: Option<String>,
        pub resource: Value,
    }
    /// The resource of a `NewMessage` or `EditedMessage`: the message as
    /// history returns it, plus where it was posted. A deleted message comes
    /// as an `EditedMessage` with `properties.deletetime`.
    #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
    pub struct MessageResource {
        #[serde(flatten)]
        pub message: Message,
        /// The chat's URL on the chat service, ending `conversations/{chat}`.
        #[serde(rename = "conversationLink")]
        pub conversation_link: String,
    }
    /// The resource of a `ConversationUpdate`: the account's own read
    /// position changed (read on another device, or by this one).
    #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
    pub struct ConversationResource {
        pub id: String,
        pub properties: ConversationResourceProperties,
    }
    #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
    pub struct ConversationResourceProperties {
        /// `{message id};{time};{message id}`, as the client writes it.
        pub consumptionhorizon: String,
    }

    /// The registrar's `POST registrations` body.
    #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
    pub struct Registration {
        #[serde(rename = "clientDescription")]
        pub client_description: Value,
        #[serde(rename = "registrationId")]
        pub registration_id: String,
        #[serde(rename = "nodeId", default)]
        pub node_id: String,
        pub transports: Transports,
    }
    #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
    pub struct Transports {
        #[serde(rename = "TROUTER")]
        pub trouter: Vec<Transport>,
    }
    #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
    pub struct Transport {
        #[serde(default)]
        pub context: String,
        /// The forwarding URL from [`Connected::surl`].
        pub path: String,
        pub ttl: u64,
    }
}

/// The endpoint a request is for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    /// `GET conversations`
    ListConversations,
    /// `GET conversations/{chat}`
    GetConversation { chat: String },
    /// `GET conversations/{chat}[;messageid={root}]/messages`
    ListMessages { chat: String, root: Option<String> },
    /// `GET conversations/{chat}/messages/{message}`
    GetMessage { chat: String, message: String },
    /// `POST conversations/{chat}[;messageid={root}]/messages`: a message or typing.
    PostMessage { chat: String, root: Option<String> },
    /// `PUT conversations/{chat}/messages/{message}`
    EditMessage { chat: String, message: String },
    /// `DELETE conversations/{chat}/messages/{message}?behavior=softDelete`
    DeleteMessage { chat: String, message: String },
    /// `PUT conversations/{chat}/messages/{message}/properties?name=emotions`
    SetEmotion { chat: String, message: String },
    /// `DELETE conversations/{chat}/messages/{message}/properties?name=emotions`
    RemoveEmotion { chat: String, message: String },
    /// `PUT conversations/{chat}/properties?name=consumptionhorizon`
    SetHorizon { chat: String },
    /// `GET threads/{chat}`
    GetThread { chat: String },
    /// AMS `POST /v1/objects/`
    CreateObject,
    /// AMS `PUT /v1/objects/{object}/content/imgpsh`
    UploadObject { object: String },
    /// AMS `GET /v1/objects/{object}/views/imgo`
    ViewObject { object: String },
    /// Registrar `POST registrations`: send live events to a Trouter connection.
    Register,
}

impl Route {
    /// The endpoint for `method` and `url`, or `None` for one this SDK never calls.
    pub fn parse(method: &str, url: &Url) -> Option<Self> {
        let segments: Vec<String> = url
            .path_segments()?
            .map(|s| {
                percent_encoding::percent_decode_str(s)
                    .decode_utf8_lossy()
                    .into_owned()
            })
            .collect();
        let segments: Vec<&str> = segments.iter().map(String::as_str).collect();
        let query = |name: &str| {
            url.query_pairs()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.into_owned())
        };
        let own = |s: &str| s.to_owned();
        let scoped = |s: &str| match s.split_once(";messageid=") {
            Some((chat, root)) => (chat.to_owned(), Some(root.to_owned())),
            None => (s.to_owned(), None),
        };
        match (method, segments.as_slice()) {
            ("POST", ["v1", "objects", ""]) | ("POST", ["v1", "objects"]) => {
                Some(Self::CreateObject)
            }
            ("PUT", ["v1", "objects", object, "content", "imgpsh"]) => Some(Self::UploadObject {
                object: own(object),
            }),
            ("GET", ["v1", "objects", object, "views", "imgo"]) => Some(Self::ViewObject {
                object: own(object),
            }),
            ("POST", ["registrar", "prod", "V2", "registrations"]) => Some(Self::Register),
            ("GET", ["api", "chatsvc", _, "v1", "threads", chat]) => {
                Some(Self::GetThread { chat: own(chat) })
            }
            (method, ["api", "chatsvc", _, "v1", "users", "ME", "conversations", rest @ ..]) => {
                match (method, rest) {
                    ("GET", []) => Some(Self::ListConversations),
                    ("GET", [chat]) => Some(Self::GetConversation { chat: own(chat) }),
                    ("GET", [chat, "messages"]) => {
                        let (chat, root) = scoped(chat);
                        Some(Self::ListMessages { chat, root })
                    }
                    ("POST", [chat, "messages"]) => {
                        let (chat, root) = scoped(chat);
                        Some(Self::PostMessage { chat, root })
                    }
                    ("GET", [chat, "messages", message]) => Some(Self::GetMessage {
                        chat: own(chat),
                        message: own(message),
                    }),
                    ("PUT", [chat, "messages", message]) => Some(Self::EditMessage {
                        chat: own(chat),
                        message: own(message),
                    }),
                    ("DELETE", [chat, "messages", message]) => Some(Self::DeleteMessage {
                        chat: own(chat),
                        message: own(message),
                    }),
                    ("PUT", [chat, "messages", message, "properties"])
                        if query("name").as_deref() == Some("emotions") =>
                    {
                        Some(Self::SetEmotion {
                            chat: own(chat),
                            message: own(message),
                        })
                    }
                    ("DELETE", [chat, "messages", message, "properties"])
                        if query("name").as_deref() == Some("emotions") =>
                    {
                        Some(Self::RemoveEmotion {
                            chat: own(chat),
                            message: own(message),
                        })
                    }
                    ("PUT", [chat, "properties"])
                        if query("name").as_deref() == Some("consumptionhorizon") =>
                    {
                        Some(Self::SetHorizon { chat: own(chat) })
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn route(method: &str, url: &str) -> Option<Route> {
        Route::parse(method, &Url::parse(url).unwrap())
    }

    #[test]
    fn routes_cover_every_endpoint() {
        let base = "https://teams.cloud.microsoft/api/chatsvc/amer/v1/users/ME/conversations";
        assert_eq!(route("GET", base), Some(Route::ListConversations));
        assert_eq!(
            route(
                "GET",
                &format!("{base}/19:a@thread.v2;messageid=17/messages?pageSize=50")
            ),
            Some(Route::ListMessages {
                chat: "19:a@thread.v2".into(),
                root: Some("17".into())
            })
        );
        assert_eq!(
            route(
                "PUT",
                &format!("{base}/c/messages/1/properties?name=emotions")
            ),
            Some(Route::SetEmotion {
                chat: "c".into(),
                message: "1".into()
            })
        );
        assert_eq!(
            route("PUT", &format!("{base}/c/messages/1/properties?name=other")),
            None
        );
        assert_eq!(
            route(
                "PUT",
                &format!("{base}/c/properties?name=consumptionhorizon")
            ),
            Some(Route::SetHorizon { chat: "c".into() })
        );
        assert_eq!(
            route(
                "GET",
                "https://teams.cloud.microsoft/api/chatsvc/emea/v1/threads/c?view=x"
            ),
            Some(Route::GetThread { chat: "c".into() })
        );
        assert_eq!(
            route(
                "POST",
                "https://us-prod.asyncgw.teams.microsoft.com/v1/objects/"
            ),
            Some(Route::CreateObject)
        );
        assert_eq!(
            route(
                "GET",
                "https://us-api.asm.skype.com/v1/objects/0-x/views/imgo"
            ),
            Some(Route::ViewObject {
                object: "0-x".into()
            })
        );
    }

    #[test]
    fn messages_keep_fields_they_do_not_name() {
        let raw = serde_json::json!({
            "id": "1", "conversationid": "c", "content": "hi", "messagetype": "Text",
            "callId": "", "properties": {"mentions": "[]", "importance": ""}
        });
        let message: Message = serde_json::from_value(raw.clone()).unwrap();
        assert_eq!(message.properties.mentions.as_deref(), Some("[]"));
        assert_eq!(serde_json::to_value(&message).unwrap(), raw);
    }
}
