//! Sending and fetching files, which Telegram moves in parts.

use crate::api::Api;
use crate::message::File;
use grammers_tl_types::{self as tl, enums, functions, types};
use messaging_core::{ErrorCode, MessagingError, OutboundAttachment, Result};

const PART: usize = 512 * 1024;
/// Above this Telegram wants the other upload call.
const BIG: usize = 10 * 1024 * 1024;
/// 4,000 parts of 512 KB.
const MAX: usize = 4000 * PART;

pub(crate) fn random_id() -> Result<i64> {
    let mut bytes = [0; 8];
    getrandom::fill(&mut bytes).map_err(|_| MessagingError::new(ErrorCode::Protocol))?;
    Ok(i64::from_le_bytes(bytes))
}

/// Whether Telegram shows it as a picture; it refuses larger ones.
pub(crate) fn is_photo(file: &OutboundAttachment) -> bool {
    matches!(file.mime_type.as_str(), "image/jpeg" | "image/png") && file.bytes.len() <= BIG
}

/// Nobody sees the parts until a message uses them.
pub(crate) async fn upload(
    api: &Api,
    file: &OutboundAttachment,
    as_photo: bool,
) -> Result<enums::InputMedia> {
    if file.bytes.is_empty() {
        return Err(MessagingError::new(ErrorCode::Invalid));
    }
    if file.bytes.len() > MAX {
        return Err(MessagingError::new(ErrorCode::SizeLimit));
    }
    let id = random_id()?;
    let parts = file.bytes.len().div_ceil(PART) as i32;
    let big = file.bytes.len() > BIG;
    for (n, bytes) in (0..).zip(file.bytes.chunks(PART)) {
        let bytes = bytes.to_vec();
        if big {
            api.read(&functions::upload::SaveBigFilePart {
                file_id: id,
                file_part: n,
                file_total_parts: parts,
                bytes,
            })
            .await?;
        } else {
            api.read(&functions::upload::SaveFilePart { file_id: id, file_part: n, bytes }).await?;
        }
    }
    let name = file.filename.clone();
    let uploaded: enums::InputFile = if big {
        types::InputFileBig { id, parts, name }.into()
    } else {
        types::InputFile { id, parts, name, md5_checksum: String::new() }.into()
    };
    Ok(if as_photo {
        types::InputMediaUploadedPhoto {
            spoiler: false,
            live_photo: false,
            file: uploaded,
            stickers: None,
            ttl_seconds: None,
            video: None,
        }
        .into()
    } else {
        let name = types::DocumentAttributeFilename { file_name: file.filename.clone() };
        types::InputMediaUploadedDocument {
            nosound_video: false,
            force_file: false,
            spoiler: false,
            file: uploaded,
            thumb: None,
            mime_type: file.mime_type.clone(),
            attributes: vec![name.into()],
            stickers: None,
            video_cover: None,
            video_timestamp: None,
            ttl_seconds: None,
        }
        .into()
    })
}

pub(crate) async fn download(api: &Api, file: &File<'_>, max_bytes: usize) -> Result<Vec<u8>> {
    let too_big = || MessagingError::new(ErrorCode::SizeLimit);
    if file.size() > max_bytes as u64 {
        return Err(too_big());
    }
    let (dc, location): (_, enums::InputFileLocation) = match file {
        File::Photo(photo, size, _) => {
            let location = types::InputPhotoFileLocation {
                id: photo.id,
                access_hash: photo.access_hash,
                file_reference: photo.file_reference.clone(),
                thumb_size: size.clone(),
            };
            (photo.dc_id, location.into())
        }
        File::Document(document) => {
            let location = types::InputDocumentFileLocation {
                id: document.id,
                access_hash: document.access_hash,
                file_reference: document.file_reference.clone(),
                thumb_size: String::new(),
            };
            (document.dc_id, location.into())
        }
    };
    let mut out = vec![];
    loop {
        let request = functions::upload::GetFile {
            precise: false,
            cdn_supported: false,
            location: location.clone(),
            offset: out.len() as i64,
            limit: PART as i32,
        };
        let tl::enums::upload::File::File(part) = api.read_in(dc, &request).await? else {
            return Err(MessagingError::new(ErrorCode::Unsupported));
        };
        let last = part.bytes.len() < PART;
        out.extend(part.bytes);
        if out.len() > max_bytes {
            return Err(too_big());
        }
        if last {
            return Ok(out);
        }
    }
}
