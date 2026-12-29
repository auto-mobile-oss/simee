//! One media file on its way to a device (#4053): what `put_prototype_asset_begin`, `_chunk` and `_commit`
//! may say, by the rules both devices apply (`PrototypeMediaUploadReceiver.kt` and `.swift`). The host runs
//! every upload through an [`Outgoing`] first, so a file that changed while it was sent, or isn't what it
//! declares, is refused here with the device's own [`Refusal`]. Limits: `media` in AutoMobile's
//! `prototype-asset-contract.json`.

use crate::asset::{CHUNK_BYTES, MAX_ID_CHARS};
use sha2::{Digest as _, Sha256};

/// The most bytes of a video or an audio file, and of a caption file.
pub const MAX_MEDIA_BYTES: u64 = 67_108_864;
pub const MAX_CAPTION_BYTES: u64 = 262_144;
/// The most bytes of an image that becomes a device media item ([`Outgoing::begin_item`]).
pub const MAX_ITEM_IMAGE_BYTES: u64 = 33_554_432;
/// The most bytes of a voice note, or of audio a host puts on a device as an item.
pub const MAX_ITEM_AUDIO_BYTES: u64 = 33_554_432;
/// The most media files a device holds, sent and on their way, and their bytes together.
pub const MAX_COUNT: usize = 16;
pub const MAX_TOTAL_BYTES: u64 = 134_217_728;
/// The first bytes of a file, which decide its type.
pub const HEAD_BYTES: usize = 16;

/// Why an upload was refused; [`Refusal::code`] is the wire's `mediaCode`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    InvalidId,
    UnsupportedMimeType,
    Empty,
    TooLarge,
    InvalidSha256,
    CountLimit,
    TotalLimit,
    UnknownUpload,
    OffsetMismatch,
    EmptyChunk,
    ChunkTooLarge,
    InvalidBase64,
    Overflow,
    Truncated,
    Sha256Mismatch,
    ContentMismatch,
    NotUtf8,
    StorageFailure,
}

impl Refusal {
    pub const ALL: [Refusal; 18] = [
        Refusal::InvalidId,
        Refusal::UnsupportedMimeType,
        Refusal::Empty,
        Refusal::TooLarge,
        Refusal::InvalidSha256,
        Refusal::CountLimit,
        Refusal::TotalLimit,
        Refusal::UnknownUpload,
        Refusal::OffsetMismatch,
        Refusal::EmptyChunk,
        Refusal::ChunkTooLarge,
        Refusal::InvalidBase64,
        Refusal::Overflow,
        Refusal::Truncated,
        Refusal::Sha256Mismatch,
        Refusal::ContentMismatch,
        Refusal::NotUtf8,
        Refusal::StorageFailure,
    ];

    pub fn code(self) -> &'static str {
        match self {
            Refusal::InvalidId => "invalid_id",
            Refusal::UnsupportedMimeType => "unsupported_mime_type",
            Refusal::Empty => "empty",
            Refusal::TooLarge => "too_large",
            Refusal::InvalidSha256 => "invalid_sha256",
            Refusal::CountLimit => "count_limit",
            Refusal::TotalLimit => "total_limit",
            Refusal::UnknownUpload => "unknown_upload",
            Refusal::OffsetMismatch => "offset_mismatch",
            Refusal::EmptyChunk => "empty_chunk",
            Refusal::ChunkTooLarge => "chunk_too_large",
            Refusal::InvalidBase64 => "invalid_base64",
            Refusal::Overflow => "overflow",
            Refusal::Truncated => "truncated",
            Refusal::Sha256Mismatch => "sha256_mismatch",
            Refusal::ContentMismatch => "content_mismatch",
            Refusal::NotUtf8 => "not_utf8",
            Refusal::StorageFailure => "storage_failure",
        }
    }

    /// The refusal a device's `mediaCode` names.
    pub fn from_code(code: &str) -> Option<Refusal> {
        Refusal::ALL.into_iter().find(|r| r.code() == code)
    }
}

/// A refusal and what it is about.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{message} ({})", .code.code())]
pub struct Refused {
    pub code: Refusal,
    pub message: String,
}

fn refuse<T>(code: Refusal, message: impl Into<String>) -> Result<T, Refused> {
    Err(Refused { code, message: message.into() })
}

/// The most bytes a file of a media type holds; `None` for a type that isn't media.
fn max_bytes(mime: &str) -> Option<u64> {
    match mime {
        "video/mp4" | "video/webm" | "audio/mp4" | "audio/mpeg" | "audio/ogg" => Some(MAX_MEDIA_BYTES),
        "text/vtt" => Some(MAX_CAPTION_BYTES),
        _ => None,
    }
}

/// [`max_bytes`] of a file that becomes a device media item: a picture, a video or a voice note.
fn max_item_bytes(mime: &str) -> Option<u64> {
    match mime {
        "image/png" | "image/jpeg" | "image/webp" => Some(MAX_ITEM_IMAGE_BYTES),
        "video/mp4" | "video/webm" => Some(MAX_MEDIA_BYTES),
        "audio/mp4" | "audio/mpeg" | "audio/ogg" => Some(MAX_ITEM_AUDIO_BYTES),
        _ => None,
    }
}

/// Whether a file that starts with `head` (its first [`HEAD_BYTES`], or all of a shorter one) is a `mime`.
/// MP4 and M4A share the `ftyp` box.
pub fn signature_matches(mime: &str, head: &[u8]) -> bool {
    match mime {
        "video/mp4" | "audio/mp4" => head.get(4..).is_some_and(|b| b.starts_with(b"ftyp")),
        "image/png" => head.starts_with(b"\x89PNG\r\n\x1a\n"),
        "image/jpeg" => head.starts_with(b"\xff\xd8\xff"),
        "image/webp" => head.starts_with(b"RIFF") && head.get(8..).is_some_and(|b| b.starts_with(b"WEBP")),
        "video/webm" => head.starts_with(b"\x1a\x45\xdf\xa3"),
        "audio/mpeg" => head.starts_with(b"ID3") || matches!(head, [0xff, second, ..] if second & 0xe0 == 0xe0),
        "audio/ogg" => head.starts_with(b"OggS"),
        "text/vtt" => {
            let text = head.strip_prefix(b"\xef\xbb\xbf").unwrap_or(head);
            text.strip_prefix(b"WEBVTT").is_some_and(|rest| rest.first().is_none_or(|b| b" \t\r\n".contains(b)))
        }
        _ => false,
    }
}

/// A UTF-8 check whose characters may span chunks.
#[derive(Debug, Default)]
struct Utf8Check {
    /// The start of a character the last chunk cut off, at most three bytes.
    cut: Vec<u8>,
}

impl Utf8Check {
    fn accept(&mut self, bytes: &[u8]) -> bool {
        let mut text = std::mem::take(&mut self.cut);
        text.extend_from_slice(bytes);
        match std::str::from_utf8(&text) {
            Ok(_) => true,
            Err(e) if e.error_len().is_none() => {
                self.cut = text.split_off(e.valid_up_to());
                true
            }
            Err(_) => false,
        }
    }
}

/// One upload, checked as it is sent: [`Outgoing::begin`], each [`Outgoing::chunk`] in order, then
/// [`Outgoing::finish`] before the commit. It keeps none of the bytes but the first few.
#[derive(Debug)]
pub struct Outgoing {
    mime: String,
    size: u64,
    sha256: String,
    sent: u64,
    head: Vec<u8>,
    signature_checked: bool,
    digest: Sha256,
    utf8: Option<Utf8Check>,
}

impl Outgoing {
    /// The begin rules that don't depend on what the device already holds.
    pub fn begin(id: &str, mime: &str, size: u64, sha256: &str) -> Result<Outgoing, Refused> {
        Outgoing::checked(id, mime, size, sha256, max_bytes(mime))
    }

    /// [`Outgoing::begin`] for a file that becomes a device media item (#4055), which an image may too.
    pub fn begin_item(id: &str, mime: &str, size: u64, sha256: &str) -> Result<Outgoing, Refused> {
        Outgoing::checked(id, mime, size, sha256, max_item_bytes(mime))
    }

    fn checked(id: &str, mime: &str, size: u64, sha256: &str, most: Option<u64>) -> Result<Outgoing, Refused> {
        if crate::asset::is_device_id(id) {
            return refuse(Refusal::InvalidId, "ids that start with media: are the device's own");
        }
        if id.is_empty() || id.encode_utf16().count() > MAX_ID_CHARS {
            return refuse(Refusal::InvalidId, format!("a media asset's id is 1 to {MAX_ID_CHARS} characters"));
        }
        let Some(most) = most else {
            return refuse(Refusal::UnsupportedMimeType, format!("{mime:?} isn't a media type a prototype takes"));
        };
        if size == 0 {
            return refuse(Refusal::Empty, "the file is empty");
        }
        if size > most {
            return refuse(Refusal::TooLarge, format!("the file is {size} bytes; {mime} takes at most {most}"));
        }
        if sha256.len() != 64 || !sha256.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            return refuse(Refusal::InvalidSha256, "the sha256 is 64 lowercase hex characters");
        }
        Ok(Outgoing {
            mime: mime.to_owned(),
            size,
            sha256: sha256.to_owned(),
            sent: 0,
            head: Vec::with_capacity(HEAD_BYTES),
            signature_checked: false,
            digest: Sha256::new(),
            utf8: (mime == "text/vtt").then(Utf8Check::default),
        })
    }

    /// The next bytes, which start at `offset` of the file.
    pub fn chunk(&mut self, offset: u64, bytes: &[u8]) -> Result<(), Refused> {
        let length = bytes.len() as u64;
        if offset != self.sent {
            return refuse(Refusal::OffsetMismatch, format!("a chunk at {offset}; {} is next", self.sent));
        }
        if bytes.is_empty() {
            return refuse(Refusal::EmptyChunk, "a chunk with no bytes");
        }
        if bytes.len() > CHUNK_BYTES {
            return refuse(Refusal::ChunkTooLarge, format!("a chunk holds at most {CHUNK_BYTES} bytes"));
        }
        if length > self.size - self.sent {
            return refuse(Refusal::Overflow, format!("the file grew past the {} bytes it was declared with", self.size));
        }
        let room = HEAD_BYTES - self.head.len();
        self.head.extend(bytes.iter().take(room));
        if self.head.len() == HEAD_BYTES {
            self.check_signature()?;
        }
        if self.utf8.as_mut().is_some_and(|check| !check.accept(bytes)) {
            return refuse(Refusal::NotUtf8, "WebVTT captions are UTF-8");
        }
        self.digest.update(bytes);
        self.sent += length;
        Ok(())
    }

    /// Whether what was sent is the file that was declared.
    pub fn finish(mut self) -> Result<(), Refused> {
        if self.sent != self.size {
            return refuse(Refusal::Truncated, format!("the file ended after {} of {} bytes", self.sent, self.size));
        }
        self.check_signature()?;
        if self.utf8.is_some_and(|check| !check.cut.is_empty()) {
            return refuse(Refusal::NotUtf8, "WebVTT captions are UTF-8");
        }
        let actual: String = self.digest.finalize().iter().map(|b| format!("{b:02x}")).collect();
        if actual != self.sha256 {
            return refuse(Refusal::Sha256Mismatch, "the bytes don't match the declared sha256");
        }
        Ok(())
    }

    fn check_signature(&mut self) -> Result<(), Refused> {
        if !self.signature_checked && !signature_matches(&self.mime, &self.head) {
            return refuse(Refusal::ContentMismatch, format!("the bytes aren't {}", self.mime));
        }
        self.signature_checked = true;
        Ok(())
    }
}
