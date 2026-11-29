//! What the proxy keeps of one HTTP request while inspection is on: its method, URL, headers,
//! status, timing and bodies, built by the HTTP/1.1 ([`crate::h1`]) and HTTP/2 ([`crate::h2`])
//! watchers from the bytes they see relayed, then logged as a [`Flow`]. Bodies are cut at the
//! inspector's per-body limit and stay in memory only.

use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::proxy::Flow;

/// The body bytes kept per body by default: 1 MiB.
pub const DEFAULT_BODY_LIMIT: usize = 1 << 20;

/// A request or response body as kept: at most the inspector's limit of it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Body {
    /// Its `Content-Type`, when it had one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    /// Bytes it had on the wire (after chunking is undone, before any `Content-Encoding` is).
    #[serde(default)]
    pub size: u64,
    /// Whether `data` holds less than all of it (the limit cut it).
    #[serde(default)]
    pub truncated: bool,
    /// How `data` is written: `utf8` (it was text) or `base64`.
    #[serde(default)]
    pub encoding: String,
    #[serde(default)]
    pub data: String,
    /// The `Content-Encoding` undone to get `data` (`gzip`, `deflate`); absent when none was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decoded: Option<String>,
}

impl Body {
    /// The kept bytes, decoded from `encoding`.
    pub fn bytes(&self) -> Vec<u8> {
        if self.encoding == "base64" {
            use base64::Engine as _;
            base64::engine::general_purpose::STANDARD.decode(&self.data).unwrap_or_default()
        } else {
            self.data.as_bytes().to_vec()
        }
    }

    /// Bytes this body holds in memory, for the log's budget.
    pub fn held(&self) -> usize {
        self.data.len()
    }
}

/// A body being received: the first `limit` bytes and the count of all of them.
#[derive(Clone, Debug, Default)]
pub struct BodyBuf {
    kept: Vec<u8>,
    total: u64,
    limit: usize,
}

impl BodyBuf {
    pub fn new(limit: usize) -> Self {
        BodyBuf { kept: Vec::new(), total: 0, limit }
    }

    pub fn push(&mut self, data: &[u8]) {
        self.total += data.len() as u64;
        let room = self.limit.saturating_sub(self.kept.len());
        self.kept.extend_from_slice(&data[..data.len().min(room)]);
    }

    pub fn total(&self) -> u64 {
        self.total
    }

    /// The body as logged, its `Content-Encoding` (gzip, deflate) undone when it can be (to at
    /// most the limit), else left as received.
    pub fn finish(self, headers: &[(String, String)]) -> Option<Body> {
        if self.total == 0 {
            return None;
        }
        let content_type = header(headers, "content-type").map(str::to_owned);
        let encoding = header(headers, "content-encoding").map(|e| e.trim().to_ascii_lowercase());
        let mut truncated = self.total > self.kept.len() as u64;
        let (bytes, decoded) = match encoding.as_deref() {
            Some(e @ ("gzip" | "x-gzip" | "deflate")) => match inflate(&self.kept, e, self.limit) {
                Some((plain, cut)) => {
                    truncated |= cut;
                    (plain, Some(e.trim_start_matches("x-").to_owned()))
                }
                None => (self.kept, None),
            },
            _ => (self.kept, None),
        };
        let (encoding, data) = match String::from_utf8(bytes) {
            Ok(text) => ("utf8".to_owned(), text),
            Err(e) => {
                use base64::Engine as _;
                ("base64".to_owned(), base64::engine::general_purpose::STANDARD.encode(e.into_bytes()))
            }
        };
        Some(Body { content_type, size: self.total, truncated, encoding, data, decoded })
    }
}

/// Undoes gzip or deflate (zlib, or raw as some servers send it) on what was kept, to at most
/// `limit` bytes: the bytes and whether the limit (or a body cut short) stopped it. `None` when
/// nothing decodes.
fn inflate(data: &[u8], encoding: &str, limit: usize) -> Option<(Vec<u8>, bool)> {
    fn run(mut r: impl std::io::Read, limit: usize) -> Option<(Vec<u8>, bool)> {
        let mut out = Vec::new();
        let mut buf = [0u8; 16 * 1024];
        loop {
            match r.read(&mut buf) {
                Ok(0) => return Some((out, false)),
                Ok(n) => {
                    if out.len() + n > limit {
                        out.extend_from_slice(&buf[..limit - out.len()]);
                        return Some((out, true));
                    }
                    out.extend_from_slice(&buf[..n]);
                }
                // A body cut at the limit ends mid-stream: what decoded so far is kept.
                Err(_) if !out.is_empty() => return Some((out, true)),
                Err(_) => return None,
            }
        }
    }
    if encoding == "deflate" {
        run(flate2::read::ZlibDecoder::new(data), limit).or_else(|| run(flate2::read::DeflateDecoder::new(data), limit))
    } else {
        run(flate2::read::MultiGzDecoder::new(data), limit)
    }
}

/// A header's value by name (case-insensitive), the first if repeated.
pub fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
}

/// Unix milliseconds now.
pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// One request and its response, as seen so far.
#[derive(Debug)]
pub struct Exchange {
    pub started: Instant,
    pub started_ms: u64,
    pub method: String,
    pub scheme: String,
    /// The host it named (`:authority` or `Host`), without the port; empty when it named none.
    pub authority: String,
    pub path: String,
    pub protocol: &'static str,
    pub request_headers: Vec<(String, String)>,
    pub response_headers: Vec<(String, String)>,
    pub status: Option<u16>,
    pub request_body: BodyBuf,
    pub response_body: BodyBuf,
    pub bytes_up: u64,
    pub bytes_down: u64,
    /// When the response's head arrived.
    pub responded: Option<Instant>,
    /// Why it ended without a whole response.
    pub error: Option<String>,
}

impl Exchange {
    pub fn new(protocol: &'static str, scheme: &str, limit: usize, now: Instant) -> Self {
        Exchange {
            started: now,
            started_ms: now_ms(),
            method: String::new(),
            scheme: scheme.to_owned(),
            authority: String::new(),
            path: String::new(),
            protocol,
            request_headers: Vec::new(),
            response_headers: Vec::new(),
            status: None,
            request_body: BodyBuf::new(limit),
            response_body: BodyBuf::new(limit),
            bytes_up: 0,
            bytes_down: 0,
            responded: None,
            error: None,
        }
    }

    /// The flow this exchange logs, on a connection to `host:port` (the `CONNECT` target, or the
    /// plain request's origin), decrypted (`inspect` is `decrypted`) or plain (`plain`).
    pub fn into_flow(self, host: &str, port: u16, inspect: &str, now: Instant) -> Flow {
        let authority = if self.authority.is_empty() { host.to_owned() } else { self.authority.clone() };
        let default_port = if self.scheme == "https" { 443 } else { 80 };
        let shown_port = if port == default_port { String::new() } else { format!(":{port}") };
        let path = if self.path.is_empty() { "/".to_owned() } else { self.path.clone() };
        let url = format!("{}://{authority}{shown_port}{path}", self.scheme);
        let outcome = match (&self.error, self.status) {
            (Some(e), _) => format!("failed: {e}"),
            (None, Some(_)) => "ok".to_owned(),
            (None, None) => "failed: closed before the response".to_owned(),
        };
        let content_type = header(&self.response_headers, "content-type").map(str::to_owned);
        let (req_size, resp_size) = (self.request_body.total(), self.response_body.total());
        let request_body = self.request_body.finish(&self.request_headers);
        let response_body = self.response_body.finish(&self.response_headers);
        Flow {
            started: self.started_ms / 1000,
            started_ms: self.started_ms,
            seq: 0,
            method: self.method,
            host: authority,
            port,
            outcome,
            bytes_up: self.bytes_up,
            bytes_down: self.bytes_down,
            millis: now.saturating_duration_since(self.started).as_millis() as u64,
            status: self.status,
            scheme: Some(self.scheme),
            path: Some(path),
            url: Some(url),
            protocol: Some(self.protocol.to_owned()),
            request_headers: self.request_headers,
            response_headers: self.response_headers,
            request_body_size: Some(req_size),
            response_body_size: self.status.map(|_| resp_size),
            content_type,
            ttfb_ms: self.responded.map(|t| t.saturating_duration_since(self.started).as_millis() as u64),
            request_body,
            response_body,
            inspect: Some(inspect.to_owned()),
            inspect_note: None,
        }
    }
}

/// Watches one connection's two directions and hands back each exchange as it completes.
pub trait Watcher: Send {
    /// Bytes the device sent.
    fn client(&mut self, data: &[u8], now: Instant) -> Vec<Exchange>;
    /// Bytes the origin sent back.
    fn server(&mut self, data: &[u8], now: Instant) -> Vec<Exchange>;
    /// The connection closed: every exchange still open, ended.
    fn close(&mut self, now: Instant) -> Vec<Exchange>;
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use super::*;

    #[test]
    fn bodies_are_cut_at_the_limit_and_text_stays_text() {
        let mut b = BodyBuf::new(4);
        b.push(b"hello");
        b.push(b" world");
        let body = b.finish(&[("Content-Type".into(), "text/plain".into())]).expect("body");
        assert_eq!((body.size, body.truncated, body.encoding.as_str(), body.data.as_str()), (11, true, "utf8", "hell"));
        assert_eq!(body.content_type.as_deref(), Some("text/plain"));
        let mut bin = BodyBuf::new(16);
        bin.push(&[0xff, 0x00, 0x89]);
        let body = bin.finish(&[]).expect("binary");
        assert_eq!((body.encoding.as_str(), body.bytes()), ("base64", vec![0xff, 0x00, 0x89]));
        assert!(BodyBuf::new(16).finish(&[]).is_none());
    }

    #[test]
    fn gzip_and_deflate_are_undone_within_the_limit() {
        let json = br#"{"ok":true,"items":[1,2,3]}"#;
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(json).expect("gzip");
        let gz = gz.finish().expect("gzip");
        let mut b = BodyBuf::new(1024);
        b.push(&gz);
        let body = b.finish(&[("content-encoding".into(), "gzip".into())]).expect("body");
        assert_eq!((body.data.as_bytes(), body.decoded.as_deref(), body.size), (&json[..], Some("gzip"), gz.len() as u64));
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        z.write_all(&[b'a'; 5000]).expect("zlib");
        let z = z.finish().expect("zlib");
        let mut b = BodyBuf::new(100);
        b.push(&z);
        let body = b.finish(&[("Content-Encoding".into(), "deflate".into())]).expect("body");
        assert_eq!((body.data.len(), body.truncated), (100, true));
        // Not really gzip: kept as received.
        let mut b = BodyBuf::new(100);
        b.push(b"plain");
        assert_eq!(b.finish(&[("content-encoding".into(), "gzip".into())]).expect("body").data, "plain");
    }
}
