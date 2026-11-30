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

/// `bytes` as text, or `None` when they are binary: by the content type's kind, then by the
/// `charset` (UTF-8 and ASCII, ISO-8859-1 and Windows-1252 as Latin-1; another charset is read as
/// UTF-8), a leading byte order mark dropped.
pub fn decode(content_type: Option<&str>, bytes: &[u8]) -> Option<String> {
    let kind = kind(content_type);
    if kind == Kind::Binary {
        return None;
    }
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    let latin1 = content_type.and_then(charset).is_some_and(|c| matches!(c.as_str(), "iso-8859-1" | "latin1" | "windows-1252"));
    let text = if latin1 { bytes.iter().map(|&b| char::from(b)).collect() } else { String::from_utf8(bytes.to_vec()).ok()? };
    // A type that names text is text; one that doesn't must look like it.
    (kind == Kind::Text || !has_control(&text)).then_some(text)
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
        assert_eq!(decode(Some("text/plain"), &[0xff, 0xfe]), None);
    }

    #[test]
    fn honours_charset_and_bom() {
        assert_eq!(decode(Some("text/plain; charset=ISO-8859-1"), &[b'c', b'a', b'f', 0xe9]).as_deref(), Some("café"));
        assert_eq!(decode(Some("text/plain; charset=\"windows-1252\""), &[0xe9]).as_deref(), Some("é"));
        assert_eq!(decode(Some("text/plain"), &[0xEF, 0xBB, 0xBF, b'h', b'i']).as_deref(), Some("hi"));
    }
}
