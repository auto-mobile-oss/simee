//! Which HTTP bodies are text (#879): the content type's rules and the bytes' own, as pure logic.
//!
//! A textual type (`text/*`, JSON, XML, JavaScript, form data, `+json` and `+xml` suffixes) is
//! text when its bytes decode under its `charset`; a binary type (images, audio, video, fonts,
//! archives, protobuf, wasm) never is, whatever its bytes happen to hold; no type, or one nobody
//! knows, is text when the bytes are valid UTF-8 with no control characters.

/// How a body should be shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A type that names text.
    Text,
    /// A type that names binary data.
    Binary,
    /// A missing or unknown type: the bytes decide.
    Unknown,
}

/// The media type of a `Content-Type` value: lower case, without parameters.
fn media_type(content_type: &str) -> String {
    content_type.split(';').next().unwrap_or("").trim().to_ascii_lowercase()
}

/// What a content type says about its body.
pub fn kind(content_type: Option<&str>) -> Kind {
    let Some(ct) = content_type else { return Kind::Unknown };
    let m = media_type(ct);
    let (top, sub) = m.split_once('/').unwrap_or((m.as_str(), ""));
    if top == "image" {
        // SVG is XML.
        return if sub == "svg+xml" { Kind::Text } else { Kind::Binary };
    }
    if matches!(top, "audio" | "video" | "font" | "model") {
        return Kind::Binary;
    }
    if top == "text" || sub.ends_with("+json") || sub.ends_with("+xml") {
        return Kind::Text;
    }
    if top == "application" {
        if matches!(
            sub,
            "json"
                | "xml"
                | "javascript"
                | "x-javascript"
                | "ecmascript"
                | "x-www-form-urlencoded"
                | "graphql"
                | "x-ndjson"
                | "yaml"
                | "x-yaml"
                | "toml"
                | "x-sh"
                | "xhtml"
        ) {
            return Kind::Text;
        }
        if matches!(
            sub,
            "octet-stream" | "pdf" | "zip" | "gzip" | "x-gzip" | "zstd" | "x-protobuf" | "protobuf" | "grpc" | "wasm" | "x-tar"
        ) {
            return if sub == "octet-stream" { Kind::Unknown } else { Kind::Binary };
        }
    }
    Kind::Unknown
}

/// The `charset` parameter of a `Content-Type` value, lower case, unquoted.
fn charset(content_type: &str) -> Option<String> {
    content_type.split(';').skip(1).find_map(|p| {
        let (k, v) = p.split_once('=')?;
        k.trim().eq_ignore_ascii_case("charset").then(|| v.trim().trim_matches('"').to_ascii_lowercase())
    })
}

/// Whether `s` has a control character (other than tab, newline, carriage return and form feed):
/// text from a server that sent no type must not have them.
fn has_control(s: &str) -> bool {
    s.chars().any(|c| c.is_control() && !matches!(c, '\t' | '\n' | '\r' | '\x0c'))
}

/// How a body's bytes are laid out as text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Charset {
    Utf8,
    /// Windows-1252, which browsers also read ISO-8859-1 and `latin1` as.
    Windows1252,
    Utf16Le,
    Utf16Be,
}

/// The layout a body's byte order mark or `charset` names, and the bytes after the mark. A mark
/// wins over the parameter, as it does in browsers; `utf-16` with no mark is little endian; a
/// charset nobody here reads (and none) is UTF-8.
fn layout<'a>(content_type: Option<&str>, bytes: &'a [u8]) -> (Charset, &'a [u8]) {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return (Charset::Utf8, rest);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return (Charset::Utf16Le, rest);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return (Charset::Utf16Be, rest);
    }
    let named = match content_type.and_then(charset).as_deref() {
        Some(
            "iso-8859-1" | "iso8859-1" | "iso_8859-1" | "latin1" | "latin-1" | "l1" | "windows-1252" | "cp1252" | "x-cp1252" | "us-ascii"
            | "ascii",
        ) => Charset::Windows1252,
        Some("utf-16" | "utf-16le" | "ucs-2") => Charset::Utf16Le,
        Some("utf-16be") => Charset::Utf16Be,
        _ => Charset::Utf8,
    };
    (named, bytes)
}

/// Windows-1252's 0x80..=0x9F; the five it leaves undefined stay the C1 control of that value.
const CP1252_HIGH: [char; 32] = [
    '\u{20AC}', '\u{81}', '\u{201A}', '\u{0192}', '\u{201E}', '\u{2026}', '\u{2020}', '\u{2021}', '\u{02C6}', '\u{2030}', '\u{0160}',
    '\u{2039}', '\u{0152}', '\u{8D}', '\u{017D}', '\u{8F}', '\u{90}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}', '\u{2022}',
    '\u{2013}', '\u{2014}', '\u{02DC}', '\u{2122}', '\u{0161}', '\u{203A}', '\u{0153}', '\u{9D}', '\u{017E}', '\u{0178}',
];

fn from_windows_1252(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| if (0x80..=0x9F).contains(&b) { CP1252_HIGH[usize::from(b - 0x80)] } else { char::from(b) }).collect()
}

/// UTF-16 text; `None` for an odd length or an unpaired surrogate.
fn from_utf16(bytes: &[u8], big_endian: bool) -> Option<String> {
    if !bytes.len().is_multiple_of(2) {
        return None;
    }
    let units = bytes.as_chunks::<2>().0.iter().map(|&c| if big_endian { u16::from_be_bytes(c) } else { u16::from_le_bytes(c) });
    char::decode_utf16(units).collect::<Result<String, _>>().ok()
}

/// `bytes` cut back to the last whole character of `layout`: a body cut short by a capture limit
/// ends inside a character, which is no reason to call it binary.
fn whole_characters(layout: Charset, bytes: &[u8]) -> &[u8] {
    match layout {
        Charset::Utf8 => match std::str::from_utf8(bytes) {
            // An incomplete character at the very end; anything else is real invalid UTF-8.
            Err(e) if e.error_len().is_none() => &bytes[..e.valid_up_to()],
            _ => bytes,
        },
        Charset::Windows1252 => bytes,
        Charset::Utf16Le | Charset::Utf16Be => {
            let mut end = bytes.len() & !1;
            if let Some(last) = end.checked_sub(2).map(|i| [bytes[i], bytes[i + 1]]) {
                let unit = if layout == Charset::Utf16Be { u16::from_be_bytes(last) } else { u16::from_le_bytes(last) };
                // A high surrogate at the end waits for a low one that was cut off.
                if (0xD800..0xDC00).contains(&unit) {
                    end -= 2;
                }
            }
            &bytes[..end]
        }
    }
}

/// `bytes` as text, or `None` when they are binary: by the content type's kind, then by the
/// byte order mark or `charset` (UTF-8; ISO-8859-1 and Windows-1252 as Windows-1252; `ascii` and
/// `us-ascii` also as Windows-1252, which agrees with ASCII on every ASCII byte and reads the
/// rest as its own characters rather than refusing them; UTF-16 either way round; another charset
/// is read as UTF-8), the mark dropped. Bytes that don't decode under their layout (invalid UTF-8, an odd UTF-16 length, an
/// unpaired surrogate) are binary.
pub fn decode(content_type: Option<&str>, bytes: &[u8]) -> Option<String> {
    decode_body(content_type, bytes, false)
}

/// [`decode`] for a body that may have been cut short (`truncated`): a cut inside a character
/// (UTF-8 mid-sequence, UTF-16 at an odd byte or between surrogates) drops that partial character
/// and decodes the rest, where [`decode`] would call the body binary. The caller says the body
/// was cut.
pub fn decode_body(content_type: Option<&str>, bytes: &[u8], truncated: bool) -> Option<String> {
    let kind = kind(content_type);
    if kind == Kind::Binary {
        return None;
    }
    let (layout, bytes) = layout(content_type, bytes);
    let bytes = if truncated { whole_characters(layout, bytes) } else { bytes };
    let text = match layout {
        Charset::Utf8 => String::from_utf8(bytes.to_vec()).ok()?,
        Charset::Windows1252 => {
            // Any byte is a character in Windows-1252, so a body with no type of its own, named
            // Windows-1252 or Latin-1 by a parameter alone, must be mostly ASCII to count as text.
            if kind == Kind::Unknown && bytes.iter().filter(|&&b| b >= 0x80).count() * 10 > bytes.len() {
                return None;
            }
            from_windows_1252(bytes)
        }
        Charset::Utf16Le => from_utf16(bytes, false)?,
        Charset::Utf16Be => from_utf16(bytes, true)?,
    };
    // A type that names text is text; one that doesn't must look like it.
    (kind == Kind::Text || !has_control(&text)).then_some(text)
}

/// The first `max` bytes of `text`, cut at a character boundary, and whether anything was cut.
pub fn cap(text: &str, max: usize) -> (&str, bool) {
    if text.len() <= max {
        return (text, false);
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    (&text[..end], true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_types() {
        for t in [
            "text/html; charset=utf-8",
            "TEXT/PLAIN",
            "text/css",
            "application/json",
            "application/json; charset=utf-8",
            "application/ld+json",
            "application/xml",
            "application/atom+xml",
            "image/svg+xml",
            "application/javascript",
            "application/x-www-form-urlencoded",
            "application/graphql",
        ] {
            assert_eq!(kind(Some(t)), Kind::Text, "{t}");
        }
    }

    #[test]
    fn binary_types() {
        for t in [
            "image/png",
            "image/jpeg",
            "audio/mpeg",
            "video/mp4",
            "font/woff2",
            "application/pdf",
            "application/zip",
            "application/x-protobuf",
        ] {
            assert_eq!(kind(Some(t)), Kind::Binary, "{t}");
        }
        for t in [None, Some("application/octet-stream"), Some("x/unheard-of"), Some("")] {
            assert_eq!(kind(t), Kind::Unknown, "{t:?}");
        }
    }

    #[test]
    fn decodes_by_type_and_bytes() {
        let html = b"<!doctype html><title>Example</title>";
        assert_eq!(decode(Some("text/html; charset=utf-8"), html).as_deref(), Some("<!doctype html><title>Example</title>"));
        // No type, a wrong one: the bytes decide.
        assert_eq!(decode(None, b"hello\n").as_deref(), Some("hello\n"));
        assert_eq!(decode(Some("application/octet-stream"), b"hello").as_deref(), Some("hello"));
        assert_eq!(decode(None, &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]), None);
        assert_eq!(decode(None, b"a\0b"), None);
        assert_eq!(decode(None, &[0xff, 0xfe, 0x00]), None);
        // A binary type is binary even when its bytes are valid UTF-8.
        assert_eq!(decode(Some("image/png"), b"plain"), None);
        // Text is text even with a control character; invalid UTF-8 under a text type is not.
        assert_eq!(decode(Some("text/plain"), b"a\x1bb").as_deref(), Some("a\x1bb"));
        assert_eq!(decode(Some("text/plain"), &[0xff, 0xfd]), None);
    }

    #[test]
    fn honours_charset_and_bom() {
        assert_eq!(decode(Some("text/plain; charset=ISO-8859-1"), &[b'c', b'a', b'f', 0xe9]).as_deref(), Some("café"));
        assert_eq!(decode(Some("text/plain; charset=\"windows-1252\""), &[0xe9]).as_deref(), Some("é"));
        assert_eq!(decode(Some("text/plain"), &[0xEF, 0xBB, 0xBF, b'h', b'i']).as_deref(), Some("hi"));
    }

    fn utf16(s: &str, big: bool, bom: bool) -> Vec<u8> {
        let mut out = Vec::new();
        if bom {
            out.extend(if big { [0xFE, 0xFF] } else { [0xFF, 0xFE] });
        }
        for u in s.encode_utf16() {
            out.extend(if big { u.to_be_bytes() } else { u.to_le_bytes() });
        }
        out
    }

    #[test]
    fn decodes_utf16_with_and_without_a_bom() {
        let s = "héllo \u{1F600} {\"a\":1}";
        for big in [false, true] {
            // A mark decides, whatever the type says.
            assert_eq!(decode(Some("text/plain"), &utf16(s, big, true)).as_deref(), Some(s), "bom, big={big}");
            assert_eq!(decode(Some("text/plain; charset=utf-8"), &utf16(s, big, true)).as_deref(), Some(s));
            assert_eq!(decode(None, &utf16(s, big, true)).as_deref(), Some(s));
        }
        // No mark: the charset names the order.
        assert_eq!(decode(Some("text/plain; charset=utf-16le"), &utf16(s, false, false)).as_deref(), Some(s));
        assert_eq!(decode(Some("text/plain; charset=UTF-16BE"), &utf16(s, true, false)).as_deref(), Some(s));
        assert_eq!(decode(Some("text/plain; charset=\"utf-16\""), &utf16(s, false, false)).as_deref(), Some(s));
    }

    #[test]
    fn undecodable_utf16_is_binary() {
        // Odd length, and an unpaired high surrogate.
        assert_eq!(decode(Some("text/plain; charset=utf-16le"), &[b'a', 0, b'b']), None);
        assert_eq!(decode(Some("text/plain"), &[0xFF, 0xFE, 0x00, 0xD8, b'a', 0]), None);
        // A binary type stays binary under a mark.
        assert_eq!(decode(Some("image/png"), &utf16("hi", false, true)), None);
    }

    #[test]
    fn windows_1252_maps_the_c1_range() {
        assert_eq!(
            decode(Some("text/plain; charset=windows-1252"), &[0x93, b'h', b'i', 0x94, 0x80, 0x99]).as_deref(),
            Some("\u{201C}hi\u{201D}\u{20AC}\u{2122}")
        );
        assert_eq!(decode(Some("text/plain; charset=iso-8859-1"), &[0x85]).as_deref(), Some("\u{2026}"));
    }

    #[test]
    fn more_charset_labels_read_as_windows_1252() {
        for l in ["cp1252", "x-cp1252", "windows-1252", "iso8859-1", "iso_8859-1", "latin-1", "l1", "ISO-8859-1"] {
            assert_eq!(decode(Some(&format!("text/plain; charset={l}")), &[0x93, b'a']).as_deref(), Some("\u{201C}a"), "{l}");
        }
    }

    #[test]
    fn truncated_bodies_drop_the_partial_character() {
        let s = "aé\u{1F600}";
        let ct = Some("text/plain; charset=utf-8");
        // Every cut of a UTF-8 body decodes to a prefix; without the flag a mid-character cut is binary.
        for n in 0..=s.len() {
            let got = decode_body(ct, &s.as_bytes()[..n], true).expect("text");
            assert!(s.starts_with(&got), "{n}: {got:?}");
        }
        assert_eq!(decode(ct, &s.as_bytes()[..2]), None);
        assert_eq!(decode_body(ct, &s.as_bytes()[..2], true).as_deref(), Some("a"));
        for big in [false, true] {
            let all = utf16(s, big, true);
            for n in 0..=all.len() {
                // One byte is half a byte order mark, which no layout reads: binary, not text.
                if n == 1 {
                    assert_eq!(decode_body(None, &all[..n], true), None, "big={big}");
                    continue;
                }
                let got = decode_body(None, &all[..n], true).expect("text");
                assert!(s.starts_with(&got), "big={big} {n}: {got:?}");
            }
            // Cut inside the pair: the emoji is dropped, "aé" stays.
            assert_eq!(decode_body(None, &all[..all.len() - 2], true).as_deref(), Some("aé"));
            assert_eq!(decode_body(None, &all[..all.len() - 1], true).as_deref(), Some("aé"));
        }
        // Real corruption is still binary, cut or not.
        assert_eq!(decode_body(Some("text/plain"), &[b'a', 0xff, b'b'], true), None);
        assert_eq!(decode_body(Some("text/plain"), &[0xFF, 0xFE, 0x00, 0xD8, b'a', 0], true), None);
    }

    #[test]
    fn latin1_label_does_not_make_binary_text() {
        let blob: Vec<u8> = (0..64u8).map(|i| 0xa0 + i % 0x40).collect();
        assert_eq!(decode(Some("application/octet-stream; charset=latin1"), &blob), None);
        // Mostly-ASCII text with an accent is still text, and a text type is never second-guessed.
        assert_eq!(decode(Some("application/octet-stream; charset=latin1"), b"na\xefve text").as_deref(), Some("naïve text"));
        assert!(decode(Some("text/plain; charset=latin1"), &blob).is_some());
    }

    #[test]
    fn plain_utf8_is_unchanged() {
        let s = "café \u{1F600}\n{\"k\": \"v\"}";
        assert_eq!(decode(Some("text/plain; charset=utf-8"), s.as_bytes()).as_deref(), Some(s));
        assert_eq!(decode(Some("text/plain"), s.as_bytes()).as_deref(), Some(s));
        assert_eq!(decode(None, s.as_bytes()).as_deref(), Some(s));
    }

    #[test]
    fn cap_cuts_at_a_character_boundary() {
        assert_eq!(cap("hello", 5), ("hello", false));
        assert_eq!(cap("world", 3), ("wor", true));
        // "é" is two bytes: a cut inside it backs up.
        assert_eq!(cap("aé", 2), ("a", true));
        assert_eq!(cap("", 0), ("", false));
    }
}
