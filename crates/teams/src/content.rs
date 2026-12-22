//! Rich content carried by IC3 chat messages: shared files, inline images
//! and reactions. Parsing only reads metadata; nothing is downloaded. All
//! names and URLs are untrusted provider text, bounded and validated here.

use crate::{normalize::name, UserId};
use serde_json::Value;

const MAX_ITEMS: usize = 50;
const MAX_URL: usize = 2048;
const MAX_ID: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttachmentKind {
    /// An inline image stored in Teams' media service (AMS).
    Image,
    /// A file shared from OneDrive or SharePoint.
    File,
}

/// One file or image in a message. No `Debug`: names and URLs are user content.
#[derive(Clone, PartialEq, Eq)]
pub struct AttachmentRef {
    pub kind: AttachmentKind,
    /// File name as shown in Teams.
    pub name: Option<String>,
    /// File extension Teams reports (`docx`, `png`, ...), lower case.
    pub file_type: Option<String>,
    /// HTTPS link that opens the file (a share link when Teams has one).
    pub url: Option<url::Url>,
    /// Media-service object id of an inline image.
    pub object_id: Option<String>,
}

impl AttachmentRef {
    /// `ams/<media host or empty>/<object id>` for an inline image that
    /// [`crate::Session::ic3_download_image`] can fetch; `None` for files
    /// (they open by link).
    pub fn download_id(&self) -> Option<String> {
        if self.kind != AttachmentKind::Image {
            return None;
        }
        let object = self.object_id.as_deref()?;
        let host = self
            .url
            .as_ref()
            .and_then(|u| u.host_str())
            .filter(|h| crate::ic3::media_host(h))
            .unwrap_or("");
        Some(format!("ams/{host}/{object}"))
    }

    /// Splits a [`Self::download_id`] into (media host, object id).
    pub fn parse_download_id(id: &str) -> Option<(Option<&str>, &str)> {
        let mut parts = id.splitn(3, '/');
        let (Some("ams"), Some(host), Some(object)) = (parts.next(), parts.next(), parts.next())
        else {
            return None;
        };
        Some(((!host.is_empty()).then_some(host), object))
    }
}

/// One reaction and who added it.
#[derive(Clone, PartialEq, Eq)]
pub struct ReactionRef {
    pub key: String,
    pub users: Vec<UserId>,
}

/// IC3 sometimes sends JSON-valued properties as strings.
fn json_property(value: &Value) -> Value {
    match value.as_str() {
        Some(text) if text.len() <= 256 * 1024 => serde_json::from_str(text).unwrap_or(Value::Null),
        Some(_) => Value::Null,
        None => value.clone(),
    }
}

fn https(value: &Value) -> Option<url::Url> {
    let text = value
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= MAX_URL)?;
    let url = url::Url::parse(text).ok()?;
    (url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.host().is_some())
    .then_some(url)
}

fn file_type(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 16 && s.bytes().all(|b| b.is_ascii_alphanumeric()))
        .map(str::to_ascii_lowercase)
}

/// Shared files from `properties.files`.
pub(crate) fn files(properties: &Value) -> Vec<AttachmentRef> {
    let value = json_property(&properties["files"]);
    let Some(items) = value.as_array() else {
        return vec![];
    };
    items
        .iter()
        .take(MAX_ITEMS)
        .filter(|item| item.is_object() && item["state"].as_str().is_none_or(|s| s == "active"))
        .map(|item| {
            let info = &item["fileInfo"];
            AttachmentRef {
                kind: AttachmentKind::File,
                name: name(&item["fileName"]).or_else(|| name(&item["title"])),
                file_type: file_type(&item["fileType"]).or_else(|| file_type(&item["type"])),
                url: https(&info["shareUrl"])
                    .or_else(|| https(&info["fileUrl"]))
                    .or_else(|| https(&item["objectUrl"])),
                object_id: None,
            }
        })
        .collect()
}

/// The value of `attribute` in one HTML start tag (single or double quotes).
fn attribute<'a>(tag: &'a str, attribute: &str) -> Option<&'a str> {
    let lower = tag.to_ascii_lowercase();
    let mut from = 0;
    while let Some(at) = lower[from..].find(attribute) {
        let start = from + at;
        from = start + attribute.len();
        let boundary = start == 0 || lower.as_bytes()[start - 1].is_ascii_whitespace();
        let rest = tag[from..].trim_start();
        if !boundary || !rest.starts_with('=') {
            continue;
        }
        let rest = rest[1..].trim_start();
        let quote = rest.chars().next().filter(|c| *c == '"' || *c == '\'')?;
        let end = rest[1..].find(quote)?;
        return Some(&rest[1..1 + end]);
    }
    None
}

fn object_id(value: &str) -> Option<String> {
    (!value.is_empty()
        && value.len() <= MAX_ID
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
    .then(|| value.to_owned())
}

/// Inline images in message HTML (`<img itemtype=".../AMSImage">`).
pub(crate) fn inline_images(html: &str) -> Vec<AttachmentRef> {
    let mut out = Vec::new();
    let lower = html.to_ascii_lowercase();
    let mut from = 0;
    while out.len() < MAX_ITEMS {
        let Some(at) = lower[from..].find("<img") else {
            break;
        };
        let start = from + at;
        let Some(len) = lower[start..].find('>') else {
            break;
        };
        let tag = &html[start..start + len];
        from = start + len;
        let ams = attribute(tag, "itemtype").is_some_and(|t| t.ends_with("/AMSImage"));
        if !ams {
            continue;
        }
        let src = attribute(tag, "src").map(html_escape::decode_html_entities);
        let url = src
            .as_deref()
            .and_then(|s| https(&Value::String(s.to_owned())));
        let id = attribute(tag, "itemid").and_then(object_id).or_else(|| {
            let path = url.as_ref()?.path().to_owned();
            let rest = path.strip_prefix("/v1/objects/")?;
            object_id(rest.split('/').next()?)
        });
        if id.is_none() && url.is_none() {
            continue;
        }
        out.push(AttachmentRef {
            kind: AttachmentKind::Image,
            name: attribute(tag, "alt").and_then(|a| {
                name(&Value::String(
                    html_escape::decode_html_entities(a).into_owned(),
                ))
            }),
            file_type: None,
            url,
            object_id: id,
        });
    }
    out
}

/// A chat reply's quote (`<blockquote itemtype=".../Reply" itemid="<id>">`):
/// the quoted message id and the HTML without the quote. `None` when the
/// message quotes nothing.
pub(crate) fn split_quote(html: &str) -> Option<(String, String)> {
    let lower = html.to_ascii_lowercase();
    let mut from = 0;
    loop {
        let start = from + lower[from..].find("<blockquote")?;
        let len = lower[start..].find('>')?;
        let tag = &html[start..start + len];
        from = start + len;
        let reply =
            attribute(tag, "itemtype").is_some_and(|t| t.ends_with("schema.skype.com/Reply"));
        let id = attribute(tag, "itemid").filter(|id| {
            !id.is_empty() && id.len() <= 20 && id.bytes().all(|b| b.is_ascii_digit())
        });
        let (true, Some(id)) = (reply, id) else {
            continue;
        };
        let close = from + lower[from..].find("</blockquote>")?;
        let end = close + "</blockquote>".len();
        let rest = html[end..].trim_start();
        return Some((id.to_owned(), format!("{}{}", &html[..start], rest)));
    }
}

/// Reactions from `properties.emotions`; `None` when IC3 sent none or an
/// unreadable shape (unknown, not "no reactions").
pub(crate) fn reactions(properties: &Value) -> Option<Vec<ReactionRef>> {
    let value = json_property(properties.get("emotions")?);
    let items = value.as_array()?;
    let mut out = Vec::new();
    for item in items.iter().take(MAX_ITEMS) {
        let key = item["key"]
            .as_str()
            .filter(|k| !k.is_empty() && k.len() <= 64 && !k.chars().any(char::is_control))?;
        let mut users = Vec::new();
        for user in item["users"].as_array()?.iter().take(500) {
            let Some(id) = user["mri"]
                .as_str()
                .and_then(|m| m.strip_prefix("8:orgid:"))
            else {
                continue;
            };
            let Ok(id) = uuid::Uuid::parse_str(id) else {
                continue;
            };
            let Ok(id) = UserId::new(id.to_string()) else {
                continue;
            };
            if !users.contains(&id) {
                users.push(id);
            }
        }
        if !users.is_empty() {
            out.push(ReactionRef {
                key: key.to_owned(),
                users,
            });
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn files_read_names_types_and_https_links_only() {
        let props = json!({"files": json!([
            {"fileName": "Plan.docx", "fileType": "DOCX", "state": "active",
             "fileInfo": {"shareUrl": "https://contoso-my.sharepoint.com/:w:/g/abc", "fileUrl": "https://contoso-my.sharepoint.com/Plan.docx"}},
            {"title": "notes.txt", "type": "txt", "objectUrl": "http://insecure.example/notes.txt"},
            {"fileName": "gone.pdf", "state": "deleted"},
            "junk"
        ]).to_string()});
        let files = files(&props);
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].name.as_deref(), Some("Plan.docx"));
        assert_eq!(files[0].file_type.as_deref(), Some("docx"));
        assert_eq!(
            files[0].url.as_ref().unwrap().as_str(),
            "https://contoso-my.sharepoint.com/:w:/g/abc"
        );
        assert_eq!(files[1].name.as_deref(), Some("notes.txt"));
        assert!(files[1].url.is_none());
        assert!(super::files(&json!({"files": "not json"})).is_empty());
        assert!(super::files(&json!({})).is_empty());
    }

    #[test]
    fn reply_quotes_are_split_from_the_text() {
        let html = r#"<blockquote itemscope="" itemtype="http://schema.skype.com/Reply" itemid="1790000000001"><strong itemprop="mri" itemid="8:orgid:u">Ann</strong><p itemprop="preview">hi</p></blockquote> <p>sure</p>"#;
        let (id, rest) = split_quote(html).unwrap();
        assert_eq!(id, "1790000000001");
        assert_eq!(rest, "<p>sure</p>");
        assert!(split_quote("<blockquote>plain quote</blockquote>ok").is_none());
        assert!(split_quote(
            r#"<blockquote itemtype="http://schema.skype.com/Reply" itemid="x1">q</blockquote>"#
        )
        .is_none());
        assert!(split_quote("<p>no quote</p>").is_none());
    }

    #[test]
    fn inline_images_come_from_ams_img_tags() {
        let html = r#"<p>look</p><img src="https://us-api.asm.skype.com/v1/objects/0-wus-d1-abc/views/imgo" itemtype="http://schema.skype.com/AMSImage" alt="chart.png" itemid="0-wus-d1-abc"><IMG SRC='https://us-api.asm.skype.com/v1/objects/0-wus-d2-def/views/imgo?x=1&amp;y=2' ITEMTYPE='http://schema.skype.com/AMSImage'><img src="https://example.com/emoji.png">"#;
        let images = inline_images(html);
        assert_eq!(images.len(), 2);
        assert_eq!(images[0].object_id.as_deref(), Some("0-wus-d1-abc"));
        assert_eq!(images[0].name.as_deref(), Some("chart.png"));
        assert_eq!(images[1].object_id.as_deref(), Some("0-wus-d2-def"));
        assert_eq!(images[1].url.as_ref().unwrap().query(), Some("x=1&y=2"));
        assert!(inline_images("<img itemtype=\"http://schema.skype.com/AMSImage\" src=\"javascript:x\" itemid=\"../x\">").is_empty());
    }

    #[test]
    fn reactions_list_each_user_once() {
        let a = "8:orgid:6a0c9b62-1111-4222-8333-944455556666";
        let props = json!({"emotions": json!([
            {"key": "like", "users": [{"mri": a}, {"mri": a}, {"mri": "28:bot"}]},
            {"key": "heart", "users": []}
        ]).to_string()});
        let reactions = reactions(&props).unwrap();
        assert_eq!(reactions.len(), 1);
        assert_eq!(reactions[0].key, "like");
        assert_eq!(reactions[0].users.len(), 1);
        assert!(super::reactions(&json!({})).is_none());
        assert!(super::reactions(&json!({"emotions": "[{\"key\":\"like\"}]"})).is_none());
    }
}
