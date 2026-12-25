//! What the proxy keeps of one HTTP request while inspection is on: its method, URL, headers,
//! status, timing and bodies, built by the HTTP/1.1 ([`crate::h1`]) and HTTP/2 ([`crate::h2`])
//! watchers from the bytes they see relayed, then logged as a [`Flow`]. Bodies are cut at the
//! inspector's per-body limit and stay in memory only.
//!
//! Every byte a body keeps, while it is still arriving ([`BodyBuf`]) and once it is logged, is
//! counted against the proxy's one [`Budget`] (64 MiB), and so is every decoded header list
//! ([`HeaderHold`], counted as HTTP/2 counts `SETTINGS_MAX_HEADER_LIST_SIZE`): a body that can't
//! get room keeps counting its size but stops keeping bytes (`truncated`), a header list keeps
//! the fields that fit (and the flow says it was cut), and the log gives up its oldest bodies
//! first, then its oldest flows' header lists, to make room for new ones.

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
    /// The `Content-Encoding` undone to get `data` (`gzip`, `deflate`, `br`); absent when none was.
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

    /// Whether the budget, not the limit, cut what it kept.
    pub fn starved(&self) -> bool {
        self.starved
    }

    /// Bytes kept now (what it holds of the budget).
    pub fn kept(&self) -> usize {
        self.kept.len()
    }

    pub fn total(&self) -> u64 {
        self.total
    }

    /// The body as logged, its `Content-Encoding` (gzip, deflate, br) undone when it can be (to at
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
        // Brotli's window comes out of the budget while it decodes; a body with no room for it
        // stays as received. The other decoders' windows are 32 KiB.
        let (roomy, window) = match (encoding.as_deref(), &self.budget) {
            (Some("br"), Some(b)) => match brotli_window(&kept) {
                Some(n) if HeaderHold::take_all(b, n) => (true, n),
                _ => (false, 0),
            },
            _ => (true, 0),
        };
        let (bytes, decoded) = match encoding.as_deref().filter(|_| roomy) {
            Some(e @ ("gzip" | "x-gzip" | "deflate" | "br")) => match inflate(&kept, e, out_limit) {
                Some((plain, cut)) => {
                    truncated |= cut;
                    (plain, Some(e.trim_start_matches("x-").to_owned()))
                }
                None => (kept, None),
            },
            _ => (kept, None),
        };
        if let Some(b) = &self.budget {
            b.give(window);
        }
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

/// The header lists of one exchange while it is in flight: the bytes they hold, taken from its
/// proxy's [`Budget`] and given back when the exchange ends (the log then counts the flow's).
#[derive(Debug, Default)]
pub struct HeaderHold {
    budget: Option<Arc<Budget>>,
    held: usize,
    /// The budget, not the peer, cut a list short.
    starved: bool,
}

impl Drop for HeaderHold {
    fn drop(&mut self) {
        if let Some(b) = &self.budget {
            b.give(self.held);
        }
    }
}

impl HeaderHold {
    /// Takes room for `fields` and returns those that got it: all of them, or the first ones up to
    /// the first that found none (a list is a prefix, never a gap).
    fn keep(&mut self, mut fields: Vec<(String, String)>) -> Vec<(String, String)> {
        let Some(b) = &self.budget else { return fields };
        let total = crate::hpack::list_size(&fields);
        if Self::take_all(b, total) {
            self.held += total;
            return fields;
        }
        let mut kept = 0;
        for (n, v) in &fields {
            let size = n.len() + v.len() + 32;
            if !Self::take_all(b, size) {
                self.starved = true;
                break;
            }
            self.held += size;
            kept += 1;
        }
        fields.truncate(kept);
        fields
    }

    /// Takes `n` bytes or none.
    fn take_all(b: &Budget, n: usize) -> bool {
        let got = b.take(n);
        if got < n {
            b.give(got);
        }
        got == n
    }

    /// Gives back what `fields` held (a list that is replaced).
    fn release(&mut self, fields: &[(String, String)]) {
        if let Some(b) = &self.budget {
            let n = crate::hpack::list_size(fields).min(self.held);
            self.held -= n;
            b.give(n);
        }
    }
}

/// The window a Brotli stream's first bytes ask for (RFC 7932, section 9.1), in bytes: what its
/// decoder may allocate whatever the body's size, up to 16 MiB. `None` for the large-window
/// extension, which `Content-Encoding: br` doesn't allow.
fn brotli_window(data: &[u8]) -> Option<usize> {
    let first = data.first().copied().unwrap_or(0);
    let bits = match (first & 1, first >> 1 & 7, first >> 4 & 7) {
        (0, ..) => 16,
        (_, 0, 0) => 17,
        (_, 0, 1) => return None,
        (_, 0, n) => 8 + n,
        (_, n, _) => 17 + n,
    };
    Some(1 << bits)
}

/// Undoes gzip, deflate (zlib, or raw as some servers send it) or Brotli on what was kept, to at most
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
    match encoding {
        "deflate" => run(flate2::read::ZlibDecoder::new(data), limit).or_else(|| run(flate2::read::DeflateDecoder::new(data), limit)),
        "br" => run(brotli_decompressor::Decompressor::new(data, 4096), limit),
        _ => run(flate2::read::MultiGzDecoder::new(data), limit),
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
/// `X-Firebase-AppCheck`) or an API key in it, except `authuser` (`X-Goog-AuthUser`, an account
/// index). A few false positives are fine for a redaction list. Pseudo-headers (`:path`, `:authority`) are never secrets; a value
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
    // `Access-Control-Allow-Credentials` is the CORS flag `true`, not a credential.
    const NEVER: &[&str] = &["www-authenticate", "proxy-authenticate", "access-control-allow-credentials"];
    let n = name.trim().to_ascii_lowercase();
    if n.starts_with(':') || NEVER.contains(&n.as_str()) {
        return false;
    }
    // `X-Goog-AuthUser` is the index of the account in use, not a credential; the rest of a name
    // that holds it still counts (`X-AuthUser-Token`).
    let rest = n.replace("authuser", "");
    EXACT.contains(&n.as_str()) || PARTS.iter().any(|p| rest.contains(p))
}

#[cfg(test)]
mod challenge_tests {
    #[test]
    fn auth_challenges_are_not_redacted() {
        assert!(!super::secret_header("WWW-Authenticate"));
        assert!(!super::secret_header("Proxy-Authenticate"));
        assert!(super::secret_header("X-Authorization"));
    }

    #[test]
    fn the_cors_credentials_flag_is_not_redacted() {
        assert!(!super::secret_header("Access-Control-Allow-Credentials"));
        assert!(super::secret_header("X-Credentials"));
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
/// `access_token`, `token`, `code`, `signature`, `sig`, `secret`, `password`, `auth`, `sid`,
/// `session_id`, `ticket` and names holding `token`, `secret`, `password`, `signature`,
/// `credential`, `session`, `ticket`, `auth` or an API key, which covers presigned URLs
/// (`X-Amz-Signature`, `X-Amz-Credential`, `X-Amz-Security-Token`, `X-Goog-Signature`), and any
/// name ending in `_key` that isn't an ordinary key (`sort_key`, `page_key`, `cache_key`).
/// `author`, `authority` and `authuser` aren't `auth`. Case-insensitive. `code` is a secret here;
/// [`secret_query_param`] also weighs its value.
pub fn secret_param(name: &str) -> bool {
    let n = percent_decode(name).to_ascii_lowercase();
    const EXACT: &[&str] = &["key", "code", "sig", "pwd", "sas", "jwt", "sid", "sessid", "phpsessid"];
    const PARTS: &[&str] =
        &["token", "secret", "password", "passwd", "signature", "credential", "session", "ticket", "apikey", "api-key", "api_key"];
    // `*_key` names that are lookups and sort orders, not credentials.
    const PLAIN_KEYS: &[&str] = &[
        "sort",
        "order",
        "page",
        "next_page",
        "prev_page",
        "primary",
        "foreign",
        "cache",
        "partition",
        "group",
        "shard",
        "row",
        "lookup",
        "public",
    ];
    if EXACT.contains(&n.as_str()) || PARTS.iter().any(|p| n.contains(p)) || holds_auth(&n) {
        return true;
    }
    let Some(prefix) = n.strip_suffix("_key").or_else(|| n.strip_suffix("-key")) else { return false };
    let plain = |p: &&str| prefix == *p || prefix.ends_with(&format!("_{p}")) || prefix.ends_with(&format!("-{p}"));
    !PLAIN_KEYS.iter().any(plain)
}

/// Whether `n` (lowercase) holds `auth` as `auth`, `authorization`, `authentication` and the like,
/// not as `author`, `authority` or `authuser`.
fn holds_auth(n: &str) -> bool {
    n.match_indices("auth").any(|(i, _)| {
        let rest = &n[i..];
        let plain =
            rest.starts_with("authuser") || (rest.starts_with("author") && !rest.starts_with("authoriz") && !rest.starts_with("authoris"));
        !plain
    })
}

/// The parameters that mark a query as an OAuth exchange, whose `code` is an authorization code.
const OAUTH_PARAMS: &[&str] =
    &["state", "session_state", "scope", "client_id", "redirect_uri", "grant_type", "code_verifier", "code_challenge", "iss"];

/// Whether `v` reads as a country, locale, status or similar short code (`US`, `404`, `en-US`),
/// not as a code someone is given to keep.
fn plain_code(v: &str) -> bool {
    let alnum = |s: &str| s.bytes().all(|b| b.is_ascii_alphanumeric());
    let alpha = |s: &str, lo: usize, hi: usize| (lo..=hi).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphabetic());
    (!v.is_empty() && v.len() <= 3 && alnum(v)) || v.split_once(['-', '_']).is_some_and(|(l, r)| alpha(l, 2, 3) && alpha(r, 2, 4))
}

/// Whether the parameter `name=value`, among the query's parameter names `siblings`, is a secret:
/// [`secret_param`], except a `code` that reads as a country, locale or status (`US`, `404`,
/// `en-US`) in a query with no OAuth parameter (`state`, `scope`, `client_id`...).
pub fn secret_query_param(name: &str, value: &str, siblings: &[String]) -> bool {
    if !secret_param(name) {
        return false;
    }
    if !percent_decode(name).eq_ignore_ascii_case("code") {
        return true;
    }
    siblings.iter().any(|s| OAUTH_PARAMS.contains(&s.as_str())) || !plain_code(&percent_decode(value))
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

/// `a=b&c=d` with each secret parameter's value ([`secret_query_param`]), and any value that is a
/// JWT whatever its name, replaced by [`REDACTED`].
fn redact_params(params: &str) -> String {
    let names: Vec<String> =
        params.split('&').map(|p| percent_decode(p.split_once('=').map_or(p, |(k, _)| k)).to_ascii_lowercase()).collect();
    params
        .split('&')
        .map(|p| match p.split_once('=') {
            Some((k, v)) if secret_query_param(k, v, &names) || looks_like_jwt(&percent_decode(&v.replace('+', " "))) => {
                format!("{k}={REDACTED}")
            }
            _ => p.to_owned(),
        })
        .collect::<Vec<_>>()
        .join("&")
}

/// A URL or request target (`/path?query`) with the values of its secret query parameters, and of
/// a fragment's, replaced by [`REDACTED`] ([`secret_query_param`]): presigned signatures, API keys,
/// session ids and tickets, OAuth codes and tokens, and JWTs. The rest of it stays.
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
    /// The host's monotonic clock (`sim_hostclock::mono_ns`) when it started: what a recording
    /// places it with, where `started_ms` needs the wall-clock mapping.
    pub started_mono_ns: u64,
    pub method: String,
    pub scheme: String,
    /// The host it named (`:authority` or `Host`), without the port; empty when it named none.
    pub authority: String,
    pub path: String,
    pub protocol: &'static str,
    pub request_headers: Vec<(String, String)>,
    /// How many of `request_headers`' last fields are trailers.
    pub request_trailers: usize,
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
    /// The mock rule that answered or changed it (#708).
    pub mocked: Option<String>,
    /// What a breakpoint did to it (#709).
    pub breakpoint: Option<String>,
    /// A WebSocket upgrade whose frames follow through [`Watcher::ws`]: the flow is logged at the
    /// `101` and gets them as they end.
    pub ws_open: bool,
    /// What its header lists hold of the budget.
    headers_held: HeaderHold,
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
            started_mono_ns: sim_hostclock::mono_ns(),
            method: String::new(),
            scheme: scheme.to_owned(),
            authority: String::new(),
            path: String::new(),
            protocol,
            request_headers: Vec::new(),
            request_trailers: 0,
            response_headers: Vec::new(),
            status: None,
            request_body: BodyBuf::budgeted(limit, budget.cloned()),
            response_body: BodyBuf::budgeted(limit, budget.cloned()),
            bytes_up: 0,
            bytes_down: 0,
            responded: None,
            error: None,
            mocked: None,
            breakpoint: None,
            ws_open: false,
            headers_held: HeaderHold { budget: budget.cloned(), held: 0, starved: false },
        }
    }

    /// Sets the request's header list (replacing one), the fields the budget has room for.
    pub fn set_request_headers(&mut self, fields: Vec<(String, String)>) {
        self.headers_held.release(&self.request_headers);
        self.request_headers = self.headers_held.keep(fields);
        self.request_trailers = 0;
    }

    /// Sets the response's header list (replacing one), the fields the budget has room for.
    pub fn set_response_headers(&mut self, fields: Vec<(String, String)>) {
        self.headers_held.release(&self.response_headers);
        self.response_headers = self.headers_held.keep(fields);
    }

    /// Appends request trailers, those the budget has room for.
    pub fn add_request_headers(&mut self, fields: Vec<(String, String)>) {
        let kept = self.headers_held.keep(fields);
        self.request_trailers += kept.len();
        self.request_headers.extend(kept);
    }

    /// Appends response trailers, those the budget has room for.
    pub fn add_response_headers(&mut self, fields: Vec<(String, String)>) {
        let kept = self.headers_held.keep(fields);
        self.response_headers.extend(kept);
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
        let inspect_note = self.headers_held.starved.then(|| "headers cut: the proxy's memory budget was full".to_owned());
        let request_body = self.request_body.finish(&self.request_headers);
        let response_body = self.response_body.finish(&self.response_headers);
        Flow {
            started: self.started_ms / 1000,
            started_ms: self.started_ms,
            started_mono_ns: self.started_mono_ns,
            seq: 0,
            proxy_id: 0,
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
            request_trailers: self.request_trailers,
            response_headers: self.response_headers,
            request_body_size: Some(req_size),
            response_body_size: self.status.map(|_| resp_size),
            content_type,
            ttfb_ms: self.responded.map(|t| t.saturating_duration_since(self.started).as_millis() as u64),
            request_body,
            response_body,
            inspect: Some(inspect.to_owned()),
            inspect_note,
            mocked: self.mocked,
            breakpoint: self.breakpoint,
            ws_open: self.ws_open,
            ws_frames: Vec::new(),
            ws_dropped: 0,
            ws_next: 0,
            client_port: None,
            pid: None,
            process: None,
            conn: 0,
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
    /// Mock rule or breakpoint `mark` concerns exchange `key` (#708, #709): the request's number
    /// on the connection from 1 (HTTP/1.1) or its stream (HTTP/2). It may come before the
    /// watcher has seen the request.
    fn mark(&mut self, _key: u32, _mark: Mark) {}
    /// What an open WebSocket (an exchange with `ws_open`) learned since it was last asked, and
    /// whether the connection `closed`: nothing when it has nothing new.
    fn ws(&mut self, _now: Instant, _closed: bool) -> Option<crate::ws::Delta> {
        None
    }
}

/// What the relay learned of an exchange that its watcher can't see on the wire.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mark {
    /// The mock rule (or the breakpoint edit, `bp:<id>`) that decided it.
    Mocked(String),
    /// What a breakpoint did: how long it held the exchange and how it let go.
    Held(String),
}

impl Mark {
    /// Records it on `x`.
    pub fn apply(self, x: &mut Exchange) {
        match self {
            Mark::Mocked(r) => x.mocked = Some(r),
            Mark::Held(n) => x.breakpoint = Some(n),
        }
    }
}

/// Marks for exchanges a watcher hasn't seen yet.
#[derive(Debug, Default)]
pub struct Marks(Vec<Mark>);

impl Marks {
    pub fn add(&mut self, m: Mark) {
        self.0.push(m);
    }

    pub fn apply(self, x: &mut Exchange) {
        for m in self.0 {
            m.apply(x);
        }
    }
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

    /// `X-Goog-AuthUser` is an account index, not a credential; everything else with `auth` still is.
    #[test]
    fn the_account_index_header_is_not_a_secret() {
        assert!(!secret_header("X-Goog-AuthUser") && !secret_header("x-goog-authuser"));
        for name in ["X-Auth", "X-Authorization", "X-Auth-Token", "X-AuthUser-Token", "X-Goog-AuthUser-Secret", "WWW-Authenticate"] {
            assert_eq!(secret_header(name), name != "WWW-Authenticate", "{name}");
        }
    }

    /// `author`, `authority`, an ordinary `*_key` and a non-OAuth `code` are shown; keys that
    /// guard something, an OAuth `code`, and every neighbor of those stay redacted.
    #[test]
    fn query_parameters_that_are_not_secrets_are_shown() {
        assert_eq!(redact_url("/posts?author=ann&authority=x.test&authuser=1"), "/posts?author=ann&authority=x.test&authuser=1");
        assert_eq!(
            redact_url("/list?sort_key=name&page_key=3&next_page_key=abc&cache_key=v2&partition_key=p&primary_key=1&order_key=2"),
            "/list?sort_key=name&page_key=3&next_page_key=abc&cache_key=v2&partition_key=p&primary_key=1&order_key=2"
        );
        for leak in [
            "access_key",
            "secret_key",
            "private_key",
            "client_key",
            "app_key",
            "license_key",
            "subscription-key",
            "unheard_of_key",
            "sort_key_token",
            "AUTHORIZATION",
            "authorization_code",
            "auth_user",
            "Authorise",
        ] {
            assert_eq!(redact_url(&format!("/p?{leak}=v1")), format!("/p?{leak}={REDACTED}"), "{leak}");
        }
        // A `code` that is a country, a status or a locale reads as itself.
        for plain in ["US", "404", "en-US", "pt_BR"] {
            assert_eq!(redact_url(&format!("/geo?code={plain}")), format!("/geo?code={plain}"), "{plain}");
        }
        // Anything else, and any `code` beside an OAuth parameter, is redacted.
        assert_eq!(redact_url("/verify?code=123456"), format!("/verify?code={REDACTED}"));
        assert_eq!(redact_url("/cb?code=4%2F0AbCd&state=xyz"), format!("/cb?code={REDACTED}&state=xyz"));
        assert_eq!(redact_url("/cb?code=US&state=xyz"), format!("/cb?code={REDACTED}&state=xyz"));
        assert_eq!(redact_url("/cb?scope=a&code=US"), format!("/cb?scope=a&code={REDACTED}"));
        assert_eq!(redact_url("https://app/cb#code=US&state=s"), format!("https://app/cb#code={REDACTED}&state=s"));
    }

    #[test]
    fn session_and_ticket_parameters_are_redacted() {
        for name in ["session_id", "sessionid", "SESSION", "sid", "SID", "sessid", "PHPSESSID", "ticket", "service_ticket", "jsessionid"] {
            assert_eq!(redact_url(&format!("/x?{name}=abc123&page=2")), format!("/x?{name}={REDACTED}&page=2"), "{name}");
        }
        assert_eq!(redact_url("/x?side=left&reside=1"), "/x?side=left&reside=1", "`sid` is a whole name, not a substring");
        assert_eq!(redact_url("https://app/cb#session_id=s1&view=2"), format!("https://app/cb#session_id={REDACTED}&view=2"));
    }

    #[test]
    fn jwt_looking_query_values_are_redacted_under_any_name() {
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.c2ln";
        assert_eq!(redact_url(&format!("/x?next={jwt}&page=2")), format!("/x?next={REDACTED}&page=2"));
        assert_eq!(redact_url(&format!("/x?next=Bearer%20{jwt}")), format!("/x?next={REDACTED}"));
        assert_eq!(redact_url(&format!("https://app/cb#id_hint={jwt}")), format!("https://app/cb#id_hint={REDACTED}"));
        assert_eq!(redact_url("/x?v=1.2.3&next=a.b.c&q=eyJ"), "/x?v=1.2.3&next=a.b.c&q=eyJ");
        let h = vec![("Location".to_owned(), format!("https://app/?return={jwt}"))];
        assert_eq!(redact(&h)[0].1, format!("https://app/?return={REDACTED}"));
    }

    /// Header lists are held against the budget: in flight (an exchange) and logged (a flow).
    #[test]
    fn header_lists_count_against_the_budget() {
        let big = || vec![("x-big".to_owned(), "v".repeat(1000)), ("x-small".to_owned(), "1".to_owned())];
        let size = crate::hpack::list_size(&big());
        let budget = Budget::new(10 * size);
        let mut x = Exchange::budgeted("h2", "https", 16, Some(&budget), Instant::now());
        x.set_request_headers(big());
        x.set_response_headers(big());
        assert_eq!(budget.used(), 2 * size, "in flight, by HTTP/2's header list count");
        x.add_response_headers(big());
        assert_eq!((budget.used(), x.response_headers.len()), (3 * size, 4), "trailers add to it");
        x.set_response_headers(big());
        assert_eq!(budget.used(), 2 * size, "a head that replaces another holds only its own");
        let flow = x.into_flow("a.test", 443, "decrypted", Instant::now());
        assert_eq!(budget.used(), 0, "the exchange gives them back; the log counts the flow's");
        assert_eq!(flow.request_headers.len() + flow.response_headers.len(), 4);
        // With no room, the headers that fit are kept and the flow says it cut them.
        let tight = Budget::new(size + size / 2);
        let mut y = Exchange::budgeted("h2", "https", 16, Some(&tight), Instant::now());
        y.set_request_headers(big());
        y.set_response_headers(big());
        assert_eq!((y.request_headers.len(), y.response_headers.len()), (2, 0));
        assert_eq!(tight.used(), size);
        let flow = y.into_flow("a.test", 443, "decrypted", Instant::now());
        assert!(flow.inspect_note.as_deref().is_some_and(|n| n.contains("headers")), "{:?}", flow.inspect_note);
        assert_eq!(tight.used(), 0);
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

    /// Both bodies are what Node's `brotliCompressSync` writes for them.
    #[test]
    fn brotli_is_undone_within_the_limit() {
        let br = |data: &[u8], limit| {
            let mut b = BodyBuf::new(limit);
            b.push(data);
            b.finish(&[("content-encoding".into(), "br".into())]).expect("body")
        };
        let json = br#"{"ok":true,"items":[1,2,3]}"#;
        let packed = [&[0x0b, 0x0d, 0x80][..], json, &[0x03]].concat();
        let body = br(&packed, 1024);
        assert_eq!((body.data.as_bytes(), body.decoded.as_deref(), body.truncated), (&json[..], Some("br"), false));
        // 5000 times "a", cut at the limit.
        let body = br(&[0x1b, 0x87, 0x13, 0xf8, 0x25, 0xc2, 0xe2, 0xb1, 0x40, 0x20, 0x68, 0x01, 0x00], 100);
        assert_eq!((body.data.as_str(), body.truncated), ("a".repeat(100).as_str(), true));
        // Not really Brotli: kept as received.
        let body = br(b"plain", 100);
        assert_eq!((body.data.as_str(), body.decoded), ("plain", None));
    }

    /// A small body can ask for a 16 MiB window: it counts against the proxy's budget (#4973).
    #[test]
    fn a_brotli_window_comes_out_of_the_budget() {
        for (first, bits) in [(0x0b, 22), (0x00, 16), (0x01, 17), (0x03, 18), (0x0f, 24), (0x21, 10), (0x71, 15)] {
            assert_eq!(brotli_window(&[first]), Some(1 << bits), "{first:#x}");
        }
        assert_eq!(brotli_window(&[0x11]), None, "large window");
        let json = br#"{"ok":true,"items":[1,2,3]}"#;
        let packed = [&[0x0b, 0x0d, 0x80][..], json, &[0x03]].concat();
        let read = |budget: &Arc<Budget>| {
            let mut b = BodyBuf::budgeted(1024, Some(Arc::clone(budget)));
            b.push(&packed);
            b.finish(&[("content-encoding".into(), "br".into())]).expect("body")
        };
        let roomy = Budget::new(8 << 20);
        assert_eq!((read(&roomy).data.as_bytes(), roomy.used()), (&json[..], 0), "decoded, and all given back");
        let tight = Budget::new(1 << 20);
        let body = read(&tight);
        assert_eq!((body.decoded, body.size, tight.used()), (None, packed.len() as u64, 0), "kept as received");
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
            redact_url("/v1?KEY=k&api_key=a&access_token=t&code=4%2F0AbCd&sig=s&secret=x&password=p&auth=z&page=2&token=q"),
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
