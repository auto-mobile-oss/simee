//! The files a prototype may use (#2530), by AutoMobile's `prototype-asset-contract.json`: images, fonts
//! and shaders go in one message, video, audio and captions in chunks. A file's type is read from its bytes.

/// The most one chunk of a media file holds.
pub const CHUNK_BYTES: usize = 1_048_576;
/// The longest asset id.
pub const MAX_ID_CHARS: usize = 256;
/// The most image, font and shader files one call takes, and their bytes together.
pub const MAX_FILES: usize = 32;
pub const MAX_TOTAL_BYTES: usize = 16_777_216;
/// Ids the device makes for its own media items.
const DEVICE_PREFIX: &str = "media:";

/// What a file is and how it travels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Kind {
    pub mime: &'static str,
    pub max_bytes: usize,
    /// Sent in chunks with a checksum, not whole.
    pub chunked: bool,
}

const fn whole(mime: &'static str, max_bytes: usize) -> Kind {
    Kind { mime, max_bytes, chunked: false }
}

const fn media(mime: &'static str, max_bytes: usize) -> Kind {
    Kind { mime, max_bytes, chunked: true }
}

const IMAGE: usize = 4_194_304;
const FONT: usize = 2_097_152;
const MEDIA: usize = 67_108_864;
const CAPTIONS: usize = 262_144;

/// The most media files a device holds for one prototype, and their bytes together (the contract's
/// `media.limits`). Images and fonts have their own count and total.
pub const MAX_MEDIA_FILES: usize = 16;
pub const MAX_MEDIA_TOTAL_BYTES: usize = 134_217_728;

/// The most bytes one file of a media type takes; `None` for a type that isn't media.
pub(crate) fn media_cap(mime: &str) -> Option<usize> {
    match mime {
        "video/mp4" | "video/webm" | "audio/mp4" | "audio/mpeg" | "audio/ogg" => Some(MEDIA),
        "text/vtt" => Some(CAPTIONS),
        _ => None,
    }
}

/// Whether `bytes` are the media type a sender declared, by the rules the device's upload applies: MP4
/// and M4A share the `ftyp` box, and captions are UTF-8 to the end.
pub(crate) fn media_matches(mime: &str, bytes: &[u8]) -> bool {
    match mime {
        "video/mp4" | "audio/mp4" => bytes.get(4..).is_some_and(|b| b.starts_with(b"ftyp")),
        "video/webm" => is_webm(bytes),
        "audio/mpeg" => is_mpeg(bytes),
        "audio/ogg" => bytes.starts_with(b"OggS"),
        "text/vtt" => is_captions(bytes) && std::str::from_utf8(bytes).is_ok(),
        _ => false,
    }
}

fn is_webm(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\x1a\x45\xdf\xa3")
}

/// An ID3 tag or an MPEG frame sync.
fn is_mpeg(bytes: &[u8]) -> bool {
    bytes.starts_with(b"ID3") || (bytes.first() == Some(&0xff) && bytes.get(1).is_some_and(|b| b & 0xe0 == 0xe0))
}

/// `WEBVTT` after an optional byte order mark, then white space or the end.
fn is_captions(bytes: &[u8]) -> bool {
    let text = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    text.starts_with(b"WEBVTT") && text.get(6).is_none_or(|b| b" \t\r\n".contains(b))
}

/// What `bytes` are, by signature; `name` (the file's) decides only for a shader, which is plain text.
pub fn kind(name: &str, bytes: &[u8]) -> Option<Kind> {
    let at = |i: usize, what: &[u8]| bytes.get(i..).is_some_and(|b| b.starts_with(what));
    Some(match () {
        () if at(0, b"\x89PNG\r\n\x1a\n") => whole("image/png", IMAGE),
        () if at(0, b"\xff\xd8\xff") => whole("image/jpeg", IMAGE),
        () if at(0, b"RIFF") && at(8, b"WEBP") => whole("image/webp", IMAGE),
        () if at(0, &[0, 1, 0, 0]) || at(0, b"true") => whole("font/ttf", FONT),
        () if at(0, b"OTTO") => whole("font/otf", FONT),
        () if at(4, b"ftyp") && (at(8, b"M4A") || at(8, b"M4B")) => media("audio/mp4", MEDIA),
        () if at(4, b"ftyp") => media("video/mp4", MEDIA),
        () if is_webm(bytes) => media("video/webm", MEDIA),
        () if at(0, b"OggS") => media("audio/ogg", MEDIA),
        () if is_mpeg(bytes) => media("audio/mpeg", MEDIA),
        () if is_captions(bytes) => media("text/vtt", CAPTIONS),
        () if name.to_ascii_lowercase().ends_with(".agsl") && std::str::from_utf8(bytes).is_ok() => {
            whole("application/vnd.automobile.agsl", 16_384)
        }
        () => return None,
    })
}

/// Whether `id` is one the device makes for its own media items.
pub(crate) fn is_device_id(id: &str) -> bool {
    id.starts_with(DEVICE_PREFIX)
}

/// The kind of the asset `id` holding `bytes`, or why it can't be one.
pub fn check(id: &str, name: &str, bytes: &[u8]) -> Result<Kind, String> {
    check_sized(id, name, bytes, bytes.len() as u64)
}

/// [`check`] for a file of `size` bytes that starts with `bytes`: a media file is known by its first few.
pub fn check_sized(id: &str, name: &str, bytes: &[u8], size: u64) -> Result<Kind, String> {
    if id.is_empty() || id.encode_utf16().count() > MAX_ID_CHARS {
        return Err(format!("an asset's `id` is 1 to {MAX_ID_CHARS} characters"));
    }
    if is_device_id(id) {
        return Err(format!("asset `{id}`: ids that start with {DEVICE_PREFIX} are the device's own"));
    }
    if size == 0 {
        return Err(format!("asset `{id}`: {name} is empty"));
    }
    let kind = kind(name, bytes).ok_or_else(|| {
        format!("asset `{id}`: {name} isn't a PNG, JPEG or WebP image, a TTF or OTF font, an .agsl shader, or an MP4, WebM, MP3, M4A, Ogg or WebVTT file")
    })?;
    if size > kind.max_bytes as u64 {
        return Err(format!("asset `{id}`: {name} is {size} bytes; {} takes at most {}", kind.mime, kind.max_bytes));
    }
    Ok(kind)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn a_file_is_what_its_bytes_say() {
        for (bytes, mime, chunked) in [
            (b"\x89PNG\r\n\x1a\nxx".as_slice(), "image/png", false),
            (b"RIFF\0\0\0\0WEBPVP8 ", "image/webp", false),
            (b"OTTO\0", "font/otf", false),
            (b"\0\0\0\x18ftypisom", "video/mp4", true),
            (b"\0\0\0\x18ftypM4A ", "audio/mp4", true),
            (b"\xef\xbb\xbfWEBVTT\n", "text/vtt", true),
            (b"\xff\xfb\x90", "audio/mpeg", true),
        ] {
            let k = check("a", "file.bin", bytes).unwrap();
            assert_eq!((k.mime, k.chunked), (mime, chunked));
        }
        assert_eq!(check("s", "glow.agsl", b"half4 main(float2 p) {}").unwrap().mime, "application/vnd.automobile.agsl");
    }

    #[test]
    fn a_bad_id_or_file_is_refused_by_name() {
        let png = b"\x89PNG\r\n\x1a\n";
        assert!(check("", "a.png", png).unwrap_err().contains("1 to 256"));
        assert!(check("media:1", "a.png", png).unwrap_err().contains("device's own"));
        assert!(check("a", "a.png", b"").unwrap_err().contains("is empty"));
        assert!(check("a", "a.gif", b"GIF89a").unwrap_err().contains("isn't a PNG"));
        let mut big = png.to_vec();
        big.resize(IMAGE + 1, 0);
        assert!(check("a", "a.png", &big).unwrap_err().contains("at most 4194304"));
    }
}
