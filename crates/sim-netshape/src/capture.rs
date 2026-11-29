//! What the proxy keeps of one HTTP request while inspection is on: its method, URL, headers,
//! status, timing and bodies, built by the HTTP/1.1 ([`crate::h1`]) and HTTP/2 ([`crate::h2`])
//! watchers from the bytes they see relayed, then logged as a [`Flow`]. Bodies are cut at the
//! inspector's per-body limit and stay in memory only.
//!
//! Every byte a body keeps, while it is still arriving ([`BodyBuf`]) and once it is logged, is
//! counted against the proxy's one [`Budget`] (64 MiB): a body that can't get room keeps
//! counting its size but stops keeping bytes (`truncated`), and the log gives up its oldest
//! bodies first to make room for new ones.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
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

/// The body bytes one proxy holds at most, in flight and logged together.
pub struct Budget {
    max: usize,
    used: AtomicUsize,
    /// Asked to free at least this many bytes of logged bodies when an in-flight body finds no
    /// room (the proxy's log, oldest first).
    evict: OnceLock<Box<dyn Fn(usize) + Send + Sync>>,
}

impl std::fmt::Debug for Budget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Budget").field("max", &self.max).field("used", &self.used()).finish_non_exhaustive()
    }
}

impl Budget {
    pub fn new(max: usize) -> Arc<Budget> {
        Arc::new(Budget { max, used: AtomicUsize::new(0), evict: OnceLock::new() })
    }

    /// What frees logged bodies when in-flight ones need room; set once.
    pub fn on_full(&self, evict: Box<dyn Fn(usize) + Send + Sync>) {
        let _ = self.evict.set(evict);
    }

    pub fn max(&self) -> usize {
        self.max
    }

    /// Bytes held now.
    pub fn used(&self) -> usize {
        self.used.load(Ordering::Acquire)
    }

    /// Takes up to `want` bytes without asking anything to free room; how many it got.
    fn try_take(&self, want: usize) -> usize {
        let mut got = 0;
        let _ = self.used.try_update(Ordering::AcqRel, Ordering::Acquire, |u| {
            got = want.min(self.max.saturating_sub(u));
            Some(u + got)
        });
        got
    }

    /// Takes up to `want` bytes for an in-flight body, asking the log to give up old bodies
    /// when there isn't room; how many it got.
    pub fn take(&self, want: usize) -> usize {
        let got = self.try_take(want);
        if got == want {
            return got;
        }
        if let Some(evict) = self.evict.get() {
            evict(want - got);
        }
        got + self.try_take(want - got)
    }

    /// Counts `n` bytes the log now holds, even past the budget (the log then frees its oldest).
    pub fn add(&self, n: usize) {
        self.used.fetch_add(n, Ordering::AcqRel);
    }

    /// Gives back `n` bytes.
    pub fn give(&self, n: usize) {
        let _ = self.used.try_update(Ordering::AcqRel, Ordering::Acquire, |u| Some(u.saturating_sub(n)));
    }
}

/// A body being received: the first `limit` bytes and the count of all of them. The bytes it
/// keeps are taken from its proxy's [`Budget`] and given back when it ends.
#[derive(Debug, Default)]
pub struct BodyBuf {
    kept: Vec<u8>,
    total: u64,
    limit: usize,
    budget: Option<Arc<Budget>>,
    /// The budget, not the limit, stopped it keeping bytes.
    starved: bool,
}

/// A copy holds no budget: only the original gives its bytes back.
impl Clone for BodyBuf {
    fn clone(&self) -> Self {
        BodyBuf { kept: self.kept.clone(), total: self.total, limit: self.limit, budget: None, starved: self.starved }
    }
}

impl Drop for BodyBuf {
    fn drop(&mut self) {
        if let Some(b) = &self.budget {
            b.give(self.kept.len());
        }
    }
}

impl BodyBuf {
    /// A body keeping at most `limit` bytes, with no shared budget (a test's).
    pub fn new(limit: usize) -> Self {
        Self::budgeted(limit, None)
    }

    /// A body keeping at most `limit` bytes, each taken from `budget`.
    pub fn budgeted(limit: usize, budget: Option<Arc<Budget>>) -> Self {
        BodyBuf { kept: Vec::new(), total: 0, limit, budget, starved: false }
    }

    pub fn push(&mut self, data: &[u8]) {
        self.total += data.len() as u64;
        if self.starved {
            return;
        }
        let want = self.limit.saturating_sub(self.kept.len()).min(data.len());
        let got = match &self.budget {
            Some(b) if want > 0 => b.take(want),
            _ => want,
        };
        self.starved = got < want;
        self.kept.extend_from_slice(&data[..got]);
    }

    /// Bytes kept now (what it holds of the budget).
    pub fn kept(&self) -> usize {
        self.kept.len()
    }

    pub fn total(&self) -> u64 {
        self.total
    }

    /// The body as logged, its `Content-Encoding` (gzip, deflate) undone when it can be (to at
    /// most the limit), else left as received.
    /// Its budget's bytes go back: the log counts the body it becomes.
    pub fn finish(mut self, headers: &[(String, String)]) -> Option<Body> {
        let kept = std::mem::take(&mut self.kept);
        if let Some(b) = &self.budget {
            b.give(kept.len());
        }
        if self.total == 0 {
            return None;
        }
        let content_type = header(headers, "content-type").map(str::to_owned);
        let encoding = header(headers, "content-encoding").map(|e| e.trim().to_ascii_lowercase());
        let mut truncated = self.total > kept.len() as u64;
        // A body the budget cut decodes to no more than it kept.
        let out_limit = if self.starved { kept.len().max(1) } else { self.limit };
        let (bytes, decoded) = match encoding.as_deref() {
            Some(e @ ("gzip" | "x-gzip" | "deflate")) => match inflate(&kept, e, out_limit) {
                Some((plain, cut)) => {
                    truncated |= cut;
                    (plain, Some(e.trim_start_matches("x-").to_owned()))
                }
                None => (kept, None),
            },
            _ => (kept, None),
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

/// What a credential header's value reads as in a listing that doesn't reveal secrets.
pub const REDACTED: &str = "[redacted]";

/// Whether a header carries a credential, so a listing redacts its value unless asked to reveal
/// it: `Authorization`, `Proxy-Authorization`, `Cookie`, `Set-Cookie`, the common API-key and
/// token headers, and any name with `auth` (`X-Authorization`, `X-Auth`), `token`, `secret`,
/// `password`, `session`, `credential`, `signature`, `jwt`, `appcheck` (Firebase's
/// `X-Firebase-AppCheck`) or an API key in it. A few false positives (`X-Goog-AuthUser`) are
/// fine for a redaction list. Pseudo-headers (`:path`, `:authority`) are never secrets; a value
/// that is a JWT is ([`looks_like_jwt`]), whatever its header's name.
pub fn secret_header(name: &str) -> bool {
    const EXACT: &[&str] = &[
        "authorization",
        "proxy-authorization",
        "cookie",
        "cookie2",
        "set-cookie",
        "set-cookie2",
        "authentication-info",
        "proxy-authentication-info",
        "x-amz-security-token",
        "x-goog-iap-jwt-assertion",
        "dpop",
    ];
    const PARTS: &[&str] = &[
        "auth",
        "token",
        "secret",
        "password",
        "passwd",
        "session",
        "credential",
        "signature",
        "jwt",
        "appcheck",
        "apikey",
        "api-key",
        "api_key",
    ];
    // Challenges carry no secret, and an agent debugging auth needs them.
    const NEVER: &[&str] = &["www-authenticate", "proxy-authenticate"];
    let n = name.trim().to_ascii_lowercase();
    if n.starts_with(':') || NEVER.contains(&n.as_str()) {
        return false;
    }
    EXACT.contains(&n.as_str()) || PARTS.iter().any(|p| n.contains(p))
}

#[cfg(test)]
mod challenge_tests {
    #[test]
    fn auth_challenges_are_not_redacted() {
        assert!(!super::secret_header("WWW-Authenticate"));
        assert!(!super::secret_header("Proxy-Authenticate"));
        assert!(super::secret_header("X-Authorization"));
    }
}

/// Whether `v` is a JSON Web Token, bare or after `Bearer `: three base64url parts, the first a
/// JSON object's (`eyJ`), the last (the signature) possibly empty.
pub fn looks_like_jwt(v: &str) -> bool {
    let v = v.trim();
    let v = v.strip_prefix("Bearer ").or_else(|| v.strip_prefix("bearer ")).unwrap_or(v).trim();
    let mut parts = v.split('.');
    let (Some(h), Some(p), Some(s), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else { return false };
    let b64 = |x: &str| x.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'=');
    h.starts_with("eyJ") && !p.is_empty() && b64(h) && b64(p) && b64(s)
}

/// Whether a query or fragment parameter's name marks its value as a secret: `key`, `api_key`,
/// `access_token`, `token`, `code`, `signature`, `sig`, `secret`, `password`, `auth` and names
/// holding `token`, `secret`, `password`, `signature`, `credential`, `auth` or an API key, which
/// covers presigned URLs (`X-Amz-Signature`, `X-Amz-Credential`, `X-Amz-Security-Token`,
/// `X-Goog-Signature`). Case-insensitive.
pub fn secret_param(name: &str) -> bool {
    let n = percent_decode(name).to_ascii_lowercase();
    const EXACT: &[&str] = &["key", "code", "sig", "pwd", "sas", "jwt"];
    const PARTS: &[&str] = &["token", "secret", "password", "passwd", "signature", "credential", "apikey", "api-key", "api_key", "auth"];
    EXACT.contains(&n.as_str()) || PARTS.iter().any(|p| n.contains(p)) || n.ends_with("_key") || n.ends_with("-key")
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let hex = |c: u8| (c as char).to_digit(16);
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2]))
        {
            out.push((h * 16 + l) as u8);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `a=b&c=d` with each secret parameter's value replaced by [`REDACTED`].
fn redact_params(params: &str) -> String {
    params
        .split('&')
        .map(|p| match p.split_once('=') {
            Some((k, _)) if secret_param(k) => format!("{k}={REDACTED}"),
            _ => p.to_owned(),
        })
        .collect::<Vec<_>>()
        .join("&")
}

/// A URL or request target (`/path?query`) with the values of its secret query parameters, and of
/// a fragment's, replaced by [`REDACTED`] ([`secret_param`]): presigned signatures, API keys and
/// OAuth codes and tokens. The rest of it stays.
pub fn redact_url(url: &str) -> String {
    let (head, fragment) = match url.split_once('#') {
        Some((h, f)) => (h, Some(f)),
        None => (url, None),
    };
    let mut out = match head.split_once('?') {
        Some((base, q)) => format!("{base}?{}", redact_params(q)),
        None => head.to_owned(),
    };
    if let Some(f) = fragment {
        out.push('#');
        out.push_str(&if f.contains('=') { redact_params(f) } else { f.to_owned() });
    }
    out
}

/// The headers with every credential's value replaced by [`REDACTED`], and the URLs in `Location`,
/// `Referer` and `Content-Location` (and `:path`) with their secret query values replaced; the
/// names stay. A value that is a JWT is replaced whatever its header.
pub fn redact(headers: &[(String, String)]) -> Vec<(String, String)> {
    headers
        .iter()
        .map(|(n, v)| {
            let lower = n.trim().to_ascii_lowercase();
            let v = if secret_header(n) || looks_like_jwt(v) {
                REDACTED.to_owned()
            } else if matches!(lower.as_str(), "location" | "referer" | "referrer" | "content-location" | ":path") {
                redact_url(v)
            } else {
                v.clone()
            };
            (n.clone(), v)
        })
        .collect()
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
        Self::budgeted(protocol, scheme, limit, None, now)
    }

    /// An exchange whose bodies take the bytes they keep from `budget`.
    pub fn budgeted(protocol: &'static str, scheme: &str, limit: usize, budget: Option<&Arc<Budget>>, now: Instant) -> Self {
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
            request_body: BodyBuf::budgeted(limit, budget.cloned()),
            response_body: BodyBuf::budgeted(limit, budget.cloned()),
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

    /// In-flight bodies take their bytes from the shared budget, stop keeping (but keep counting)
    /// when it is spent, and give them back when they end.
    #[test]
    fn in_flight_bodies_are_counted_against_the_budget() {
        let budget = Budget::new(10);
        let mut a = BodyBuf::budgeted(8, Some(budget.clone()));
        a.push(b"123456");
        let mut b = BodyBuf::budgeted(8, Some(budget.clone()));
        b.push(b"abcdef");
        assert_eq!((a.kept(), b.kept(), budget.used()), (6, 4, 10), "the second gets what is left");
        b.push(b"gh");
        assert_eq!((b.kept(), b.total()), (4, 8), "past the budget it counts but keeps nothing");
        let body = b.finish(&[]).expect("body");
        assert_eq!((body.size, body.truncated, body.data.as_str()), (8, true, "abcd"));
        assert_eq!(budget.used(), 6, "finishing gives its bytes back");
        drop(a);
        assert_eq!(budget.used(), 0, "and so does dropping");
        // A full budget asks the log to free room first.
        let freed = Arc::new(AtomicUsize::new(0));
        let budget = Budget::new(4);
        budget.add(4);
        let (b2, f2) = (budget.clone(), freed.clone());
        budget.on_full(Box::new(move |need| {
            f2.fetch_add(need, Ordering::Relaxed);
            b2.give(need);
        }));
        let mut c = BodyBuf::budgeted(8, Some(budget.clone()));
        c.push(b"xyz");
        assert_eq!((c.kept(), freed.load(Ordering::Relaxed)), (3, 3));
    }

    #[test]
    fn credential_headers_are_redacted() {
        for name in
            ["Authorization", "proxy-authorization", "Cookie", "Set-Cookie", "X-Api-Key", "X-Auth-Token", "x-csrf-token", "X-Session-Id"]
        {
            assert!(secret_header(name), "{name}");
        }
        for name in [":authority", ":path", "Content-Type", "Accept", "User-Agent", "Host"] {
            assert!(!secret_header(name), "{name}");
        }
        for name in ["X-Authorization", "X-Auth", "X-JWT-Assertion", "X-Firebase-AppCheck", "X-Firebase-Appcheck"] {
            assert!(secret_header(name), "{name}");
        }
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.c2ln";
        assert!(looks_like_jwt(jwt) && looks_like_jwt(&format!("Bearer {jwt}")));
        assert!(!looks_like_jwt("a.b.c") && !looks_like_jwt("1.2.3") && !looks_like_jwt("text/html"));
        let odd = vec![("X-Whatever".to_owned(), jwt.to_owned()), ("X-Version".to_owned(), "1.2.3".to_owned())];
        assert_eq!(redact(&odd)[0].1, REDACTED);
        assert_eq!(redact(&odd)[1].1, "1.2.3");
        let h = vec![("Authorization".to_owned(), "Bearer abc".to_owned()), ("Accept".to_owned(), "*/*".to_owned())];
        assert_eq!(redact(&h), vec![("Authorization".to_owned(), REDACTED.to_owned()), ("Accept".to_owned(), "*/*".to_owned())]);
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

    #[test]
    fn secret_query_values_are_redacted() {
        let presigned = "https://b.s3.amazonaws.com/o?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=AKIA%2F2026&X-Amz-Signature=abcd&X-Amz-Security-Token=tok&X-Amz-Expires=60";
        let r = redact_url(presigned);
        assert!(r.contains("X-Amz-Algorithm=AWS4-HMAC-SHA256") && r.contains("X-Amz-Expires=60"), "{r}");
        for leak in ["AKIA", "abcd", "=tok"] {
            assert!(!r.contains(leak), "{r}");
        }
        assert_eq!(
            redact_url("https://x.test/g?X-Goog-Signature=dead&X-Goog-Date=1"),
            "https://x.test/g?X-Goog-Signature=[redacted]&X-Goog-Date=1"
        );
        assert_eq!(
            redact_url("/v1?KEY=k&api_key=a&access_token=t&code=c&sig=s&secret=x&password=p&auth=z&page=2&token=q"),
            "/v1?KEY=[redacted]&api_key=[redacted]&access_token=[redacted]&code=[redacted]&sig=[redacted]&secret=[redacted]&password=[redacted]&auth=[redacted]&page=2&token=[redacted]"
        );
        assert_eq!(redact_url("https://app/cb#access_token=t&state=s"), "https://app/cb#access_token=[redacted]&state=s");
        assert_eq!(redact_url("/plain?q=1&limit=5"), "/plain?q=1&limit=5");
        assert_eq!(redact_url("/nothing"), "/nothing");
        let h = vec![
            ("Location".to_owned(), "https://app/cb?code=abc&state=1".to_owned()),
            ("referer".to_owned(), "https://x/?key=k".to_owned()),
            ("Content-Location".to_owned(), "/a?sig=1".to_owned()),
            ("Accept".to_owned(), "a?code=1".to_owned()),
        ];
        let r = redact(&h);
        assert_eq!(
            r.iter().map(|(_, v)| v.as_str()).collect::<Vec<_>>(),
            ["https://app/cb?code=[redacted]&state=1", "https://x/?key=[redacted]", "/a?sig=[redacted]", "a?code=1"]
        );
    }
}
