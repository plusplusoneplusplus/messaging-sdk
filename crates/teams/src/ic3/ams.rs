//! Teams' media service (AMS) for inline chat images: upload before a send,
//! download what a message shows. IC3 bearer credential, explicit region,
//! no retries. Image bytes are transient user content: never logged.

use super::{Region, WriteCredential};
use crate::{
    http::{retry_after, HttpRequest, HttpTransport, MAX_TRANSPORT_BYTES},
    normalize::protocol,
    ChatId, Delivery, Error, ErrorCode, OperationContext, Result,
};
use reqwest::{
    header::{HeaderMap, HeaderValue, ACCEPT, AUTHORIZATION, CONTENT_TYPE, USER_AGENT},
    Method,
};
use serde_json::{json, Value};
use std::{
    sync::Arc,
    time::{Duration, SystemTime},
};
use url::Url;

/// Largest image accepted for upload.
pub const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;
/// Images one message may carry.
pub const MAX_IMAGES: usize = 10;
/// Image types Teams shows inline.
pub const IMAGE_TYPES: [&str; 4] = ["image/png", "image/jpeg", "image/gif", "image/webp"];

const MAX_OBJECT_ID: usize = 256;
const MAX_ALT: usize = 256;
/// AMS rejects requests without a Teams web client identity.
const CLIENT_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 \
     (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0 Teams/25010307817";
const CLIENT_VERSION: &str = "1415/25010307817";

/// An uploaded image, ready to be placed in a message.
pub struct InlineImage {
    pub object_id: String,
    /// The `views/imgo` URL the message's `<img>` points at.
    pub view_url: Url,
    /// Short alt text (the file name).
    pub alt: String,
}

/// One image to upload. No `Debug`: bytes and name are user content.
pub struct ImageUpload {
    pub bytes: Vec<u8>,
    pub filename: String,
    pub mime_type: String,
}

impl ImageUpload {
    /// Checks type, size and that the bytes match the type; no network.
    pub fn validate(&self) -> Result<()> {
        if self.bytes.is_empty() || !IMAGE_TYPES.contains(&self.mime_type.as_str()) {
            return Err(Error::new(ErrorCode::Unsupported));
        }
        if self.bytes.len() > MAX_IMAGE_BYTES {
            return Err(Error::new(ErrorCode::Limit));
        }
        if !sniff(&self.bytes, &self.mime_type) {
            return Err(Error::new(ErrorCode::InvalidTarget));
        }
        Ok(())
    }
}

/// The bytes start like the declared image type.
fn sniff(bytes: &[u8], mime: &str) -> bool {
    match mime {
        "image/png" => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        "image/jpeg" => bytes.starts_with(&[0xff, 0xd8, 0xff]),
        "image/gif" => bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"),
        "image/webp" => bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP",
        _ => false,
    }
}

/// Media hosts for a region: (`ams` view host, `asyncgw` upload host).
fn hosts(region: Region) -> (&'static str, &'static str) {
    match region {
        Region::Americas => (
            "us-api.asm.skype.com",
            "us-prod.asyncgw.teams.microsoft.com",
        ),
        Region::EuropeMiddleEastAfrica => (
            "eu-api.asm.skype.com",
            "eu-prod.asyncgw.teams.microsoft.com",
        ),
        Region::AsiaPacific => (
            "as-api.asm.skype.com",
            "as-prod.asyncgw.teams.microsoft.com",
        ),
    }
}

/// A host the IC3 credential may be sent to for media.
pub(crate) fn media_host(host: &str) -> bool {
    let label = |rest: &str| {
        !rest.is_empty()
            && rest.len() <= 63
            && rest
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    };
    host.strip_suffix(".asm.skype.com").is_some_and(label)
        || host
            .strip_suffix(".asyncgw.teams.microsoft.com")
            .is_some_and(label)
}

pub(crate) fn valid_object_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_OBJECT_ID
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn alt_text(filename: &str) -> String {
    let name: String = filename
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_ALT)
        .collect();
    if name.trim().is_empty() {
        "image".into()
    } else {
        name
    }
}

pub struct AmsClient {
    region: Region,
    http: Arc<dyn HttpTransport>,
}

impl AmsClient {
    pub fn new(region: Region) -> Result<Self> {
        Ok(Self::with_transport(
            region,
            Arc::new(crate::http::ReqwestTransport::new()?),
        ))
    }
    pub fn with_transport(region: Region, http: Arc<dyn HttpTransport>) -> Self {
        Self { region, http }
    }

    fn view_url(&self, host: &str, object_id: &str) -> Result<Url> {
        let mut url = Url::parse(&format!("https://{host}/")).map_err(|_| protocol())?;
        url.path_segments_mut()
            .map_err(|_| protocol())?
            .extend(["v1", "objects", object_id, "views", "imgo"]);
        Ok(url)
    }

    async fn request(
        &self,
        credential: &WriteCredential,
        method: Method,
        url: Url,
        body: Option<(Vec<u8>, &'static str)>,
        ctx: &OperationContext,
        write: bool,
    ) -> Result<Vec<u8>> {
        if !url.host_str().is_some_and(media_host) || url.scheme() != "https" {
            return Err(Error::new(ErrorCode::InvalidTarget));
        }
        if ctx.cancellation.is_cancelled() {
            return Err(Error::new(ErrorCode::Cancelled));
        }
        if tokio::time::Instant::now() >= ctx.deadline {
            return Err(Error::new(ErrorCode::Timeout));
        }
        if credential.token.is_empty()
            || credential
                .token
                .chars()
                .any(|c| c.is_control() || c.is_whitespace())
            || credential
                .expires_at
                .duration_since(SystemTime::now())
                .unwrap_or_default()
                < Duration::from_secs(30)
        {
            return Err(Error::new(ErrorCode::Authentication));
        }
        let mut headers = HeaderMap::new();
        let mut auth = HeaderValue::from_str(&format!("Bearer {}", credential.token))
            .map_err(|_| Error::new(ErrorCode::Authentication))?;
        auth.set_sensitive(true);
        headers.insert(AUTHORIZATION, auth);
        headers.insert(USER_AGENT, HeaderValue::from_static(CLIENT_USER_AGENT));
        headers.insert(
            "x-ms-client-version",
            HeaderValue::from_static(CLIENT_VERSION),
        );
        headers.insert("x-ms-migration", HeaderValue::from_static("True"));
        headers.insert(
            "x-ams-post-sharing-mode",
            HeaderValue::from_static("Inline"),
        );
        headers.insert(
            ACCEPT,
            HeaderValue::from_static("application/json, image/*"),
        );
        let body = body.map(|(bytes, content_type)| {
            headers.insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
            bytes
        });
        let unknown = |error: Error| {
            if write {
                error.delivery(Delivery::Unknown)
            } else {
                error
            }
        };
        let request = HttpRequest {
            method,
            url,
            headers,
            body,
        };
        let response = tokio::select! {
            biased;
            _ = ctx.cancellation.cancelled() => return Err(unknown(Error::new(ErrorCode::Cancelled))),
            _ = tokio::time::sleep_until(ctx.deadline) => return Err(unknown(Error::new(ErrorCode::Timeout))),
            value = self.http.execute(request) => value.map_err(unknown)?,
        };
        if !(200..300).contains(&response.status) {
            return Err(Error::http(
                response.status,
                retry_after(&response.headers),
                write,
            ));
        }
        if response.body.len() > MAX_TRANSPORT_BYTES {
            return Err(Error::new(ErrorCode::Limit));
        }
        Ok(response.body)
    }

    /// Create a media object readable by `conversation`'s members and upload
    /// the image into it. Nothing is sent to the chat yet.
    pub async fn upload_image(
        &self,
        conversation: &ChatId,
        image: ImageUpload,
        credential: &WriteCredential,
        ctx: &OperationContext,
    ) -> Result<InlineImage> {
        image.validate()?;
        let (view_host, upload_host) = hosts(self.region);
        let alt = alt_text(&image.filename);
        let mut create =
            Url::parse(&format!("https://{upload_host}/v1/objects/")).map_err(|_| protocol())?;
        create.set_query(None);
        let mut permissions = serde_json::Map::new();
        permissions.insert(conversation.as_str().to_owned(), json!(["read"]));
        let payload = json!({
            "type": "pish/image",
            "permissions": permissions,
            "sharingMode": "Inline",
            "filename": alt,
        });
        let created = self
            .request(
                credential,
                Method::POST,
                create,
                Some((
                    serde_json::to_vec(&payload).expect("JSON value"),
                    "application/json",
                )),
                ctx,
                true,
            )
            .await?;
        let created: Value = serde_json::from_slice(&created).map_err(|_| protocol())?;
        let object_id = created["id"]
            .as_str()
            .filter(|id| valid_object_id(id))
            .ok_or_else(protocol)?
            .to_owned();
        let mut content = Url::parse(&format!("https://{upload_host}/")).map_err(|_| protocol())?;
        content
            .path_segments_mut()
            .map_err(|_| protocol())?
            .extend(["v1", "objects", &object_id, "content", "imgpsh"]);
        self.request(
            credential,
            Method::PUT,
            content,
            Some((image.bytes, "application/octet-stream")),
            ctx,
            true,
        )
        .await?;
        Ok(InlineImage {
            view_url: self.view_url(view_host, &object_id)?,
            object_id,
            alt,
        })
    }

    /// The full image of one media object, from `host` (a media host the
    /// message named) or the region's view host. At most `max_bytes`.
    pub async fn download_image(
        &self,
        object_id: &str,
        host: Option<&str>,
        max_bytes: usize,
        credential: &WriteCredential,
        ctx: &OperationContext,
    ) -> Result<Vec<u8>> {
        if !valid_object_id(object_id) {
            return Err(Error::new(ErrorCode::InvalidTarget));
        }
        let host = match host {
            Some(host) if media_host(host) => host,
            Some(_) => return Err(Error::new(ErrorCode::InvalidTarget)),
            None => hosts(self.region).0,
        };
        let url = self.view_url(host, object_id)?;
        let bytes = self
            .request(credential, Method::GET, url, None, ctx, false)
            .await?;
        if bytes.len() > max_bytes {
            return Err(Error::new(ErrorCode::Limit));
        }
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_hosts_are_an_allowlist() {
        assert!(media_host("us-api.asm.skype.com"));
        assert!(media_host("eu-prod.asyncgw.teams.microsoft.com"));
        assert!(!media_host("asm.skype.com"));
        assert!(!media_host("evil.com"));
        assert!(!media_host("x.asm.skype.com.evil.com"));
        assert!(!media_host("a.b.asm.skype.com"));
        assert!(!media_host("US-API.asm.skype.com"));
    }

    #[test]
    fn uploads_must_be_real_images_of_a_shown_type() {
        let png = |bytes: &[u8], mime: &str| ImageUpload {
            bytes: bytes.to_vec(),
            filename: "a.png".into(),
            mime_type: mime.into(),
        };
        assert!(png(b"\x89PNG\r\n\x1a\nxx", "image/png").validate().is_ok());
        assert!(png(b"RIFF\0\0\0\0WEBPVP8 ", "image/webp")
            .validate()
            .is_ok());
        assert_eq!(
            png(b"%PDF-1.7", "application/pdf")
                .validate()
                .unwrap_err()
                .code,
            ErrorCode::Unsupported
        );
        assert_eq!(
            png(b"not a png", "image/png").validate().unwrap_err().code,
            ErrorCode::InvalidTarget
        );
        assert_eq!(
            png(b"", "image/png").validate().unwrap_err().code,
            ErrorCode::Unsupported
        );
        let big = ImageUpload {
            bytes: [b"\x89PNG\r\n\x1a\n".as_slice(), &vec![0; MAX_IMAGE_BYTES]].concat(),
            filename: "big.png".into(),
            mime_type: "image/png".into(),
        };
        assert_eq!(big.validate().unwrap_err().code, ErrorCode::Limit);
    }

    #[test]
    fn alt_text_is_the_bare_file_name() {
        assert_eq!(alt_text("C:\\pics\\chart.png"), "chart.png");
        assert_eq!(alt_text("/tmp/a\nb.png"), "ab.png");
        assert_eq!(alt_text(""), "image");
    }
}
