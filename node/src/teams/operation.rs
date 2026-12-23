use super::{
    credentials::{Provider, REQUEST_ID},
    error,
    reads::{
        Collection, NativeTeamsIc3Cursor, RequestState, TeamsIc3ChatPage, TeamsIc3HistoryPage,
    },
    Lifetime,
};
use napi::{
    bindgen_prelude::{Buffer, PromiseRaw, Reference},
    Env, Result,
};
use napi_derive::napi;
use std::{sync::Arc, time::Duration};
use teams::{
    content::AttachmentRef,
    ic3::{
        AmsClient, Ic3Client, ImageUpload, MessageTarget, Quote, ReactionKey, Region, RichParts,
        WriteCredential,
    },
    ChatId, Delivery, ErrorCode, Mention, MessageBody, MessageId, UserId,
};

#[napi(discriminant = "type", discriminant_case = "camelCase", object_to_js = false)]
pub enum TeamsIc3Content {
    Text { value: String },
    Html { value: String },
}

/// A person to link in the message: the first `@displayName` in the text,
/// or in front of it when the text does not name them.
#[napi(object, object_to_js = false)]
pub struct TeamsIc3Mention {
    pub user_id: String,
    pub display_name: String,
}

/// The message a chat reply quotes, as the caller has it.
#[napi(object, object_to_js = false)]
pub struct TeamsIc3Quote {
    pub message_id: String,
    pub author_id: Option<String>,
    pub author_name: String,
    /// Plain text; shortened to a preview.
    pub preview: String,
}

/// An image shown inline: PNG, JPEG, GIF or WebP, at most 10 MB.
#[napi(object, object_to_js = false)]
pub struct TeamsIc3Image {
    pub data: Buffer,
    pub filename: String,
    pub mime_type: String,
}

#[napi(discriminant = "kind", discriminant_case = "camelCase", object_to_js = false)]
pub enum TeamsIc3Request {
    ListChats {
        cursor: Option<Reference<NativeTeamsIc3Cursor>>,
    },
    ReadMessages {
        conversation_id: String,
        thread_root_id: Option<String>,
        cursor: Option<Reference<NativeTeamsIc3Cursor>>,
    },
    SendMessage {
        conversation_id: String,
        thread_root_id: Option<String>,
        content: TeamsIc3Content,
        mentions: Option<Vec<TeamsIc3Mention>>,
        quote: Option<TeamsIc3Quote>,
        /// Uploaded first; up to 10.
        images: Option<Vec<TeamsIc3Image>>,
    },
    SetReaction {
        conversation_id: String,
        message_id: String,
        reaction: String,
    },
    EditMessage {
        conversation_id: String,
        message_id: String,
        content: TeamsIc3Content,
        mentions: Option<Vec<TeamsIc3Mention>>,
    },
    DeleteMessage {
        conversation_id: String,
        message_id: String,
    },
    RemoveReaction {
        conversation_id: String,
        message_id: String,
        reaction: String,
    },
    SendTyping {
        conversation_id: String,
    },
    MarkRead {
        conversation_id: String,
        up_to_message_id: String,
    },
    /// One inline image by a message attachment's `attachmentId`.
    DownloadImage {
        attachment_id: String,
        /// Default and maximum 16 MB.
        max_bytes: Option<u32>,
    },
}
#[napi(discriminant = "kind", discriminant_case = "camelCase", object_from_js = false)]
pub enum TeamsIc3Result {
    Chats { page: TeamsIc3ChatPage },
    Messages { page: TeamsIc3HistoryPage },
    Sent { message_id: String },
    ReactionSet {},
    MessageEdited {},
    MessageDeleted {},
    ReactionRemoved {},
    TypingSent {},
    ReadMarked {},
    ImageDownloaded { data: Buffer },
}

enum Request {
    Read(Collection, Option<teams::Cursor>),
    Send(MessageTarget, MessageBody, Option<Quote>, Vec<ImageUpload>),
    React(ChatId, MessageId, ReactionKey),
    Edit(ChatId, MessageId, MessageBody),
    Delete(ChatId, MessageId),
    Unreact(ChatId, MessageId, ReactionKey),
    Typing(ChatId),
    MarkRead(ChatId, MessageId),
    Download(Option<String>, String, usize),
}

const MAX_DOWNLOAD: usize = 16 * 1024 * 1024;

fn body(
    content: TeamsIc3Content,
    mentions: Option<Vec<TeamsIc3Mention>>,
) -> teams::Result<MessageBody> {
    let mut body = match content {
        TeamsIc3Content::Text { value } => MessageBody::text(value),
        TeamsIc3Content::Html { value } => MessageBody::html(value),
    };
    body.mentions = mentions
        .unwrap_or_default()
        .into_iter()
        .map(|m| Ok(Mention { user: UserId::new(m.user_id)?, display_name: m.display_name }))
        .collect::<teams::Result<_>>()?;
    Ok(body)
}

fn images(images: Option<Vec<TeamsIc3Image>>) -> teams::Result<Vec<ImageUpload>> {
    let images = images.unwrap_or_default();
    if images.len() > teams::ic3::MAX_IMAGES {
        return Err(teams::Error::new(ErrorCode::Limit));
    }
    Ok(images
        .into_iter()
        .map(|i| ImageUpload {
            bytes: i.data.to_vec(),
            filename: i.filename,
            mime_type: i.mime_type,
        })
        .collect())
}
impl Request {
    fn new(request: TeamsIc3Request, read: &RequestState) -> teams::Result<Self> {
        let (collection, cursor) = match request {
            TeamsIc3Request::ListChats { cursor } => (Collection::Chats, cursor),
            TeamsIc3Request::ReadMessages { conversation_id, thread_root_id, cursor } => {
                let chat = ChatId::new(conversation_id)?;
                (
                    match thread_root_id {
                        Some(root) => Collection::ThreadHistory(chat, MessageId::new(root)?),
                        None => Collection::History(chat),
                    },
                    cursor,
                )
            }
            TeamsIc3Request::SendMessage {
                conversation_id,
                thread_root_id,
                content,
                mentions,
                quote,
                images: uploads,
            } => {
                let quote = quote
                    .map(|q| {
                        Ok::<_, teams::Error>(Quote {
                            message_id: MessageId::new(q.message_id)?,
                            author: q.author_id.map(UserId::new).transpose()?,
                            author_name: q.author_name,
                            preview: q.preview,
                        })
                    })
                    .transpose()?;
                return Ok(Self::Send(
                    MessageTarget {
                        conversation_id: ChatId::new(conversation_id)?,
                        thread_root_id: thread_root_id.map(MessageId::new).transpose()?,
                    },
                    body(content, mentions)?,
                    quote,
                    images(uploads)?,
                ));
            }
            TeamsIc3Request::SetReaction { conversation_id, message_id, reaction } => {
                return Ok(Self::React(
                    ChatId::new(conversation_id)?,
                    MessageId::new(message_id)?,
                    ReactionKey::new(reaction)?,
                ))
            }
            TeamsIc3Request::EditMessage { conversation_id, message_id, content, mentions } => {
                return Ok(Self::Edit(
                    ChatId::new(conversation_id)?,
                    MessageId::new(message_id)?,
                    body(content, mentions)?,
                ))
            }
            TeamsIc3Request::DownloadImage { attachment_id, max_bytes } => {
                let (host, object) = AttachmentRef::parse_download_id(&attachment_id)
                    .ok_or_else(|| teams::Error::new(ErrorCode::InvalidTarget))?;
                let max = max_bytes.map(|n| n as usize).unwrap_or(MAX_DOWNLOAD).min(MAX_DOWNLOAD);
                return Ok(Self::Download(host.map(str::to_owned), object.to_owned(), max));
            }
            TeamsIc3Request::DeleteMessage { conversation_id, message_id } => {
                return Ok(Self::Delete(ChatId::new(conversation_id)?, MessageId::new(message_id)?))
            }
            TeamsIc3Request::RemoveReaction { conversation_id, message_id, reaction } => {
                return Ok(Self::Unreact(
                    ChatId::new(conversation_id)?,
                    MessageId::new(message_id)?,
                    ReactionKey::new(reaction)?,
                ))
            }
            TeamsIc3Request::SendTyping { conversation_id } => {
                return Ok(Self::Typing(ChatId::new(conversation_id)?))
            }
            TeamsIc3Request::MarkRead { conversation_id, up_to_message_id } => {
                return Ok(Self::MarkRead(
                    ChatId::new(conversation_id)?,
                    MessageId::new(up_to_message_id)?,
                ))
            }
        };
        let cursor = read.cursor(&collection, cursor.as_deref())?;
        Ok(Self::Read(collection, cursor))
    }
}

struct Pending {
    read: Arc<RequestState>,
    id: u32,
}
impl Drop for Pending {
    fn drop(&mut self) {
        self.read.ctx.cancellation.cancel();
        self.read.owner.requests.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.id);
    }
}

pub(super) fn request<'env>(
    env: &'env Env,
    lifetime: Arc<Lifetime>,
    provider: Arc<Provider>,
    region: Region,
    timeout: Duration,
    id: u32,
    request: TeamsIc3Request,
) -> Result<PromiseRaw<'env, TeamsIc3Result>> {
    if !(Duration::from_millis(100)..=Duration::from_secs(300)).contains(&timeout) {
        return Err(error(teams::Error::new(ErrorCode::Configuration)));
    }
    let read = RequestState::new(lifetime.clone(), timeout).map_err(error)?;
    let request = Request::new(request, &read).map_err(error)?;
    let write = !matches!(request, Request::Read(..) | Request::Download(..));
    {
        let mut requests =
            lifetime.requests.lock().map_err(|_| error(teams::Error::new(ErrorCode::Closed)))?;
        if requests.contains_key(&id) {
            return Err(error(teams::Error::new(ErrorCode::InvalidTarget)));
        }
        requests.insert(id, read.ctx.cancellation.clone());
    }
    let pending = Pending { read, id };
    let future = async move {
        let result = REQUEST_ID
            .scope(id, request.execute(&pending.read, &provider, region, id))
            .await
            .map_err(error)?;
        Ok((pending, result))
    };
    env.spawn_future_with_callback(future, move |_, (pending, result)| {
        pending.read.check().map_err(|mut failure| {
            if write {
                failure.delivery = Delivery::Unknown;
            }
            error(failure)
        })?;
        Ok(result)
    })
}

impl Request {
    async fn execute(
        self,
        state: &RequestState,
        provider: &Provider,
        region: Region,
        id: u32,
    ) -> teams::Result<TeamsIc3Result> {
        match self {
            Request::Read(collection, cursor) => match collection {
                Collection::Chats => {
                    let page = state.chats(cursor.as_ref()).await?;
                    if let Some(watch) = super::watch::current(&state.owner) {
                        watch.learn(&page.items, state.session.account().user.as_str());
                    }
                    Ok(TeamsIc3Result::Chats { page: state.publish_chats(page)? })
                }
                Collection::History(ref chat) | Collection::ThreadHistory(ref chat, _) => {
                    let root = match &collection {
                        Collection::ThreadHistory(_, root) => Some(root),
                        _ => None,
                    };
                    let page = state.history(chat, root, cursor.as_ref()).await?;
                    let next = state.continuation(collection.clone(), page.next.clone());
                    let mut page = state.publish_history(chat.clone(), page)?;
                    page.next = next;
                    Ok(TeamsIc3Result::Messages { page })
                }
            },
            request => {
                let credential = tokio::select! {
                    biased;
                    _ = state.owner.cancellation.cancelled() => return Err(teams::Error::new(ErrorCode::Closed)),
                    _ = state.ctx.cancellation.cancelled() => return Err(teams::Error::new(ErrorCode::Cancelled)),
                    _ = tokio::time::sleep_until(state.ctx.deadline) => return Err(teams::Error::new(ErrorCode::Timeout)),
                    result = provider.get(id, true, false) => result?,
                };
                if credential.account()? != *state.session.account() {
                    return Err(teams::Error::new(ErrorCode::Authentication));
                }
                state.check()?;
                let credential = WriteCredential {
                    expires_at: credential.expiry()?,
                    sender: Some(teams::UserId::new(credential.user_id)?),
                    display_name: credential.display_name,
                    token: credential.token,
                };
                let http = state.owner.transport();
                let client = match &http {
                    Some(http) => Ic3Client::with_transport(region, http.clone()),
                    None => Ic3Client::new(region)?,
                };
                let media = || match &http {
                    Some(http) => Ok(AmsClient::with_transport(region, http.clone())),
                    None => AmsClient::new(region),
                };
                match request {
                    Request::Send(target, body, quote, uploads) => {
                        for image in &uploads {
                            image.validate()?;
                        }
                        let media = media()?;
                        let mut images = Vec::with_capacity(uploads.len());
                        for image in uploads {
                            images.push(
                                media
                                    .upload_image(
                                        &target.conversation_id,
                                        image,
                                        &credential,
                                        &state.ctx,
                                    )
                                    .await?,
                            );
                        }
                        client
                            .send_rich(
                                &target,
                                body,
                                RichParts { quote, images },
                                &credential,
                                &state.ctx,
                            )
                            .await
                            .map(|receipt| TeamsIc3Result::Sent {
                                message_id: receipt.message_id.as_str().into(),
                            })
                    }
                    Request::Download(host, object, max) => media()?
                        .download_image(&object, host.as_deref(), max, &credential, &state.ctx)
                        .await
                        .map(|bytes| TeamsIc3Result::ImageDownloaded { data: bytes.into() }),
                    Request::React(chat, message, reaction) => client
                        .set_reaction(&chat, &message, &reaction, &credential, &state.ctx)
                        .await
                        .map(|_| TeamsIc3Result::ReactionSet {}),
                    Request::Edit(chat, message, body) => client
                        .edit_message(&chat, &message, body, &credential, &state.ctx)
                        .await
                        .map(|_| TeamsIc3Result::MessageEdited {}),
                    Request::Delete(chat, message) => client
                        .delete_message(&chat, &message, &credential, &state.ctx)
                        .await
                        .map(|_| TeamsIc3Result::MessageDeleted {}),
                    Request::Unreact(chat, message, reaction) => client
                        .remove_reaction(&chat, &message, &reaction, &credential, &state.ctx)
                        .await
                        .map(|_| TeamsIc3Result::ReactionRemoved {}),
                    Request::Typing(chat) => client
                        .send_typing(&chat, &credential, &state.ctx)
                        .await
                        .map(|_| TeamsIc3Result::TypingSent {}),
                    Request::MarkRead(chat, up_to) => {
                        client.set_read_position(&chat, &up_to, &credential, &state.ctx).await?;
                        if let Some(watch) = super::watch::current(&state.owner) {
                            watch.read(&chat);
                        }
                        Ok(TeamsIc3Result::ReadMarked {})
                    }
                    Request::Read(..) => unreachable!(),
                }
            }
        }
    }
}
