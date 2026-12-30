//! HAR 1.2 export of a proxy's log (#710): the requests inspection recorded, in the HTTP Archive
//! format browsers' network panels import.
//!
//! The format is the HAR 1.2 draft (the Web Performance Working Group's, never published; the
//! format browsers write and read). Every field it requires is written, including those a
//! browser's importer refuses a file without: `startedDateTime` a parseable date, `time` and
//! `timings.send`/`wait`/`receive` numbers, and numeric `status`, `headersSize`, `bodySize` and
//! `content.size` (`-1` where the size isn't known, as the format allows).
//!
//! - **What becomes an entry.** Each flow with a URL: a request inspection decoded (decrypted
//!   HTTPS or plain HTTP). A tunnel (`CONNECT`, SOCKS) has no request to show, so it is left out
//!   and counted ([`Summary::tunnels_skipped`]).
//! - **Timings.** The proxy knows when the request started, when the response's head arrived
//!   (`ttfb_ms`) and when it ended (`millis`): `wait` is the first, `receive` the rest, `send` 0,
//!   so `time` (their sum, as the format defines it) is the flow's duration.
//! - **Secrets.** Like a `network_flows` listing, credential headers and secret query values read
//!   `[redacted]` unless [`Options::reveal`], and bodies are left out (their sizes stay) unless
//!   [`Options::bodies`].
//! - **What was dropped.** The log keeps [`crate::proxy::MAX_FLOWS`] flows and
//!   [`crate::proxy::MAX_HELD`] bytes of bodies and headers; the export's `log.comment` says when
//!   older flows, bodies or header lists were already gone, and `log._simee` counts them.
//!   simee's own fields start with `_`, as the format requires of custom fields.

use serde::Serialize;

use crate::capture::{Body, header, redact, redact_url};
use crate::proxy::{Flow, LogStats, MAX_FLOWS, MAX_HELD};

/// What to put in the file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Options {
    /// Write the bodies the log kept (they may hold secrets).
    pub bodies: bool,
    /// Write credential headers and secret query values as they were sent.
    pub reveal: bool,
}

/// A HAR file: `{"log": ...}`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Har {
    pub log: Log,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Log {
    pub version: &'static str,
    pub creator: Creator,
    pub entries: Vec<Entry>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub comment: String,
    #[serde(rename = "_simee")]
    pub simee: Summary,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Creator {
    pub name: &'static str,
    pub version: String,
}

/// What the export holds and what it is missing (`log._simee`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Summary {
    /// The device the flows came through.
    pub device: String,
    /// Entries written.
    pub entries: usize,
    /// Flows without a request (tunnels inspection didn't decode), left out.
    pub tunnels_skipped: usize,
    /// Older flows the log had dropped whole before this export.
    pub flows_dropped: u64,
    /// Flows whose bodies the log had freed for its byte budget.
    pub bodies_dropped: u64,
    /// Flows whose header lists it had freed.
    pub headers_dropped: u64,
    /// Entries with a body cut at the inspector's body limit (or the budget).
    pub bodies_truncated: usize,
    pub bodies: bool,
    pub reveal: bool,
    /// The log's bounds: flows, and bytes of bodies and header lists.
    pub max_flows: usize,
    pub max_bytes: usize,
}

impl Summary {
    /// Whether the log had dropped anything before this export.
    pub fn lossy(&self) -> bool {
        self.flows_dropped > 0 || self.bodies_dropped > 0 || self.headers_dropped > 0
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub started_date_time: String,
    pub time: f64,
    pub request: Request,
    pub response: Response,
    pub cache: Cache,
    pub timings: Timings,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub comment: String,
    #[serde(rename = "_simee")]
    pub simee: EntryNote,
}

/// simee's fields on an entry: which flow it was and how inspection saw it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct EntryNote {
    pub seq: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inspect: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inspect_note: Option<String>,
    pub outcome: String,
    /// The mock rule that answered or changed it (#708).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mocked: Option<String>,
    /// What a breakpoint did to it (#709).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub breakpoint: Option<String>,
    /// The device process that opened the connection, when it was named (#650).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub process: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<i32>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Request {
    pub method: String,
    pub url: String,
    pub http_version: String,
    pub cookies: Vec<Cookie>,
    pub headers: Vec<NameValue>,
    pub query_string: Vec<NameValue>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub post_data: Option<PostData>,
    pub headers_size: i64,
    pub body_size: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Response {
    pub status: u16,
    pub status_text: String,
    pub http_version: String,
    pub cookies: Vec<Cookie>,
    pub headers: Vec<NameValue>,
    pub content: Content,
    #[serde(rename = "redirectURL")]
    pub redirect_url: String,
    pub headers_size: i64,
    pub body_size: i64,
    /// Why the exchange failed (`failed: ...`, `refused`), as browsers write a failed request:
    /// status 0 and `_error`.
    #[serde(rename = "_error", skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct NameValue {
    pub name: String,
    pub value: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Cookie {
    pub name: String,
    pub value: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PostData {
    pub mime_type: String,
    pub params: Vec<NameValue>,
    pub text: String,
    /// `base64` when `text` is (a body that isn't UTF-8); the format has no field for it here.
    #[serde(rename = "_encoding", skip_serializing_if = "Option::is_none")]
    pub encoding: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Content {
    pub size: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compression: Option<i64>,
    pub mime_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub encoding: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Cache {}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Timings {
    pub blocked: f64,
    pub dns: f64,
    pub connect: f64,
    pub send: f64,
    pub wait: f64,
    pub receive: f64,
    pub ssl: f64,
}

/// The HAR of `flows` (a proxy's log, oldest first) from `device`, with what `stats` says the log
/// had dropped. `version` is the creator's (simee's) version.
pub fn build(flows: &[Flow], stats: &LogStats, device: &str, version: &str, opts: Options) -> Har {
    let mut summary = Summary {
        device: device.to_owned(),
        flows_dropped: stats.dropped_flows,
        bodies_dropped: stats.bodies_dropped,
        headers_dropped: stats.headers_dropped,
        bodies: opts.bodies,
        reveal: opts.reveal,
        max_flows: MAX_FLOWS,
        max_bytes: MAX_HELD,
        ..Summary::default()
    };
    let mut entries = Vec::new();
    for f in flows {
        let Some(url) = f.url.as_deref() else {
            summary.tunnels_skipped += 1;
            continue;
        };
        let e = entry(f, url, opts);
        if [&f.request_body, &f.response_body].into_iter().flatten().any(|b| b.truncated) && opts.bodies {
            summary.bodies_truncated += 1;
        }
        entries.push(e);
    }
    summary.entries = entries.len();
    let comment = comment(&summary);
    Har { log: Log { version: "1.2", creator: Creator { name: "simee", version: version.to_owned() }, entries, comment, simee: summary } }
}

/// `log.comment`: what the file is missing, in a sentence a person reads in a HAR viewer.
pub fn comment(s: &Summary) -> String {
    let mut parts = Vec::new();
    if s.flows_dropped > 0 {
        parts.push(format!(
            "{} older flow{} had already left the log (it keeps the newest {})",
            s.flows_dropped,
            plural(s.flows_dropped),
            s.max_flows
        ));
    }
    if s.bodies_dropped > 0 {
        parts.push(format!(
            "{} {} bodies had been freed to keep the log under {} MiB",
            s.bodies_dropped,
            flows_of(s.bodies_dropped),
            s.max_bytes >> 20
        ));
    }
    if s.headers_dropped > 0 {
        parts.push(format!("{} {} headers had been freed too", s.headers_dropped, flows_of(s.headers_dropped)));
    }
    if s.tunnels_skipped > 0 {
        parts.push(format!(
            "{} tunnel{} without a decoded request {} left out (network_inspect {{on: true}} decrypts them, except hosts that pin their certificate or pass through)",
            s.tunnels_skipped,
            plural(s.tunnels_skipped as u64),
            if s.tunnels_skipped == 1 { "is" } else { "are" }
        ));
    }
    if !s.bodies {
        parts.push("bodies are left out (export with bodies: true to include them)".into());
    }
    if !s.reveal {
        parts.push("credential headers and secret query values read [redacted]".into());
    }
    if parts.is_empty() {
        return String::new();
    }
    let mut text = parts.join("; ");
    text.push('.');
    text[..1].make_ascii_uppercase();
    text
}

/// `flow's` or `flows'`.
fn flows_of(n: u64) -> &'static str {
    if n == 1 { "flow's" } else { "flows'" }
}

fn plural(n: u64) -> &'static str {
    if n == 1 { "" } else { "s" }
}

fn entry(f: &Flow, url: &str, opts: Options) -> Entry {
    let (url, req_headers, resp_headers) = if opts.reveal {
        (url.to_owned(), f.request_headers.clone(), f.response_headers.clone())
    } else {
        (redact_url(url), redact(&f.request_headers), redact(&f.response_headers))
    };
    let http_version = http_version(f.protocol.as_deref());
    let started_ms = if f.started_ms > 0 { f.started_ms } else { f.started * 1000 };
    let wait = f.ttfb_ms.unwrap_or(f.millis).min(f.millis);
    let timings =
        Timings { blocked: -1.0, dns: -1.0, connect: -1.0, send: 0.0, wait: wait as f64, receive: (f.millis - wait) as f64, ssl: -1.0 };
    let mut notes = Vec::new();
    let post_data = match (&f.request_body, opts.bodies) {
        (Some(b), true) => {
            if b.truncated {
                notes.push(format!("request body cut to its first {} bytes", body_len(b)));
            }
            let (text, encoding) = body_text(b);
            Some(PostData {
                mime_type: b
                    .content_type
                    .clone()
                    .or_else(|| header(&f.request_headers, "content-type").map(str::to_owned))
                    .unwrap_or_default(),
                params: Vec::new(),
                text,
                encoding,
            })
        }
        _ => None,
    };
    let response_body = f.response_body.as_ref().filter(|_| opts.bodies);
    if let Some(b) = response_body
        && b.truncated
    {
        notes.push(format!("response body cut to its first {} bytes", body_len(b)));
    }
    if opts.bodies && f.response_body.is_none() && f.response_body_size.unwrap_or(0) > 0 {
        notes.push("response body not kept (inspection was off, or the log freed it)".into());
    }
    let error = (f.outcome != "ok").then(|| f.outcome.clone());
    let content = content(f, response_body);
    Entry {
        started_date_time: iso8601(started_ms),
        time: f.millis as f64,
        request: Request {
            method: f.method.clone(),
            query_string: query(&url),
            url,
            http_version: http_version.clone(),
            cookies: if opts.reveal { request_cookies(&req_headers) } else { Vec::new() },
            headers: pairs(&req_headers),
            post_data,
            headers_size: -1,
            body_size: size(f.request_body_size),
        },
        response: Response {
            status: f.status.unwrap_or(0),
            status_text: f.status.map(reason).unwrap_or_default().to_owned(),
            http_version,
            cookies: if opts.reveal { response_cookies(&resp_headers) } else { Vec::new() },
            redirect_url: header(&resp_headers, "location").unwrap_or_default().to_owned(),
            headers: pairs(&resp_headers),
            content,
            headers_size: -1,
            body_size: size(f.response_body_size),
            error,
        },
        cache: Cache {},
        timings,
        comment: notes.join("; "),
        simee: EntryNote {
            seq: f.seq,
            inspect: f.inspect.clone(),
            inspect_note: f.inspect_note.clone(),
            outcome: f.outcome.clone(),
            mocked: f.mocked.clone(),
            breakpoint: f.breakpoint.clone(),
            process: f.process.clone(),
            pid: f.pid,
        },
    }
}

/// `response.content`: the decoded body's size where it is known whole, its type, and its text
/// when the export has bodies. `compression` is what a `Content-Encoding` saved.
fn content(f: &Flow, body: Option<&Body>) -> Content {
    let wire = size(f.response_body_size);
    let mime_type = f.content_type.clone().or_else(|| body.and_then(|b| b.content_type.clone())).unwrap_or_default();
    let Some(b) = body else {
        return Content { size: wire, compression: None, mime_type, text: None, encoding: None };
    };
    let decoded_len = body_len(b) as i64;
    let size = if b.truncated {
        wire
    } else if b.decoded.is_some() {
        decoded_len
    } else {
        wire.max(decoded_len)
    };
    let compression = (b.decoded.is_some() && !b.truncated && wire >= 0 && size > wire).then(|| size - wire);
    let (text, encoding) = body_text(b);
    Content { size, compression, mime_type, text: Some(text), encoding }
}

/// A kept body's text and `encoding` as HAR writes it: UTF-8 as it is, anything else base64.
fn body_text(b: &Body) -> (String, Option<String>) {
    let encoding = (b.encoding == "base64").then(|| "base64".to_owned());
    (b.data.clone(), encoding)
}

/// Bytes a kept body holds, decoded.
fn body_len(b: &Body) -> usize {
    if b.encoding == "base64" { b.bytes().len() } else { b.data.len() }
}

fn size(n: Option<u64>) -> i64 {
    n.and_then(|n| i64::try_from(n).ok()).unwrap_or(-1)
}

fn pairs(headers: &[(String, String)]) -> Vec<NameValue> {
    headers.iter().map(|(n, v)| NameValue { name: n.clone(), value: v.clone() }).collect()
}

/// `HTTP/1.1` or `HTTP/2`, from the flow's `protocol`.
fn http_version(protocol: Option<&str>) -> String {
    match protocol {
        Some("h2") => "HTTP/2".into(),
        Some(p) if !p.is_empty() => p.to_ascii_uppercase(),
        _ => "HTTP/1.1".into(),
    }
}

/// The URL's query as name/value pairs, as written (not percent-decoded).
fn query(url: &str) -> Vec<NameValue> {
    let Some((_, q)) = url.split('#').next().unwrap_or_default().split_once('?') else { return Vec::new() };
    q.split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (n, v) = p.split_once('=').unwrap_or((p, ""));
            NameValue { name: n.to_owned(), value: v.to_owned() }
        })
        .collect()
}

/// The cookies `Cookie` headers sent (HTTP/2 may split them across several).
fn request_cookies(headers: &[(String, String)]) -> Vec<Cookie> {
    headers
        .iter()
        .filter(|(n, _)| n.eq_ignore_ascii_case("cookie"))
        .flat_map(|(_, v)| v.split(';'))
        .filter_map(|c| {
            let (n, v) = c.trim().split_once('=')?;
            Some(Cookie { name: n.trim().to_owned(), value: v.trim().to_owned() })
        })
        .collect()
}

/// The cookies `Set-Cookie` headers set: each one's name and value (its attributes aren't kept).
fn response_cookies(headers: &[(String, String)]) -> Vec<Cookie> {
    headers
        .iter()
        .filter(|(n, _)| n.eq_ignore_ascii_case("set-cookie"))
        .filter_map(|(_, v)| {
            let first = v.split(';').next()?;
            let (n, v) = first.trim().split_once('=')?;
            Some(Cookie { name: n.trim().to_owned(), value: v.trim().to_owned() })
        })
        .collect()
}

/// Unix milliseconds as ISO 8601 in UTC with milliseconds (`2026-11-29T12:00:00.123Z`).
pub fn iso8601(ms: u64) -> String {
    let secs = (ms / 1000) as i64;
    let (y, m, d) = civil(secs.div_euclid(86_400));
    let t = secs.rem_euclid(86_400);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z", t / 3600, t / 60 % 60, t % 60, ms % 1000)
}

/// The civil date of a day count since 1970-01-01 (Howard Hinnant's `civil_from_days`).
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// The standard reason phrase for a status (HTTP/2 sends none), or "" for one without.
pub fn reason(status: u16) -> &'static str {
    match status {
        100 => "Continue",
        101 => "Switching Protocols",
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        206 => "Partial Content",
        301 => "Moved Permanently",
        302 => "Found",
        303 => "See Other",
        304 => "Not Modified",
        307 => "Temporary Redirect",
        308 => "Permanent Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        409 => "Conflict",
        410 => "Gone",
        413 => "Content Too Large",
        415 => "Unsupported Media Type",
        422 => "Unprocessable Content",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn request() -> Flow {
        let mut f = Flow::connection("POST", "api.test", 443);
        f.started_ms = 1_795_430_467_123;
        f.started = f.started_ms / 1000;
        f.seq = 7;
        f.millis = 120;
        f.ttfb_ms = Some(80);
        f.status = Some(201);
        f.scheme = Some("https".into());
        f.url = Some("https://api.test/v1/items?q=a%20b&api_key=k3y&page=2".into());
        f.protocol = Some("h2".into());
        f.request_headers = vec![
            ("content-type".into(), "application/json".into()),
            ("authorization".into(), "Bearer s3cret".into()),
            ("cookie".into(), "sid=abc; theme=dark".into()),
        ];
        f.response_headers = vec![
            ("content-type".into(), "application/json".into()),
            ("set-cookie".into(), "sid=new; Path=/; HttpOnly".into()),
            ("location".into(), "/v1/items/9".into()),
        ];
        f.request_body_size = Some(11);
        f.response_body_size = Some(20);
        f.content_type = Some("application/json".into());
        f.request_body = Some(Body { size: 11, encoding: "utf8".into(), data: r#"{"name":1}"#.into(), ..Body::default() });
        f.response_body = Some(Body {
            size: 20,
            encoding: "utf8".into(),
            data: r#"{"id":9,"name":"a fairly long name"}"#.into(),
            decoded: Some("gzip".into()),
            ..Body::default()
        });
        f.inspect = Some("decrypted".into());
        f
    }

    fn to_json(h: &Har) -> Value {
        serde_json::to_value(h).expect("json")
    }

    /// Every field HAR 1.2 requires is there, with the types a browser's importer checks.
    #[test]
    fn entries_carry_every_required_field() {
        let har = to_json(&build(&[request()], &LogStats::default(), "dev", "0.9.0", Options { bodies: true, reveal: true }));
        let log = &har["log"];
        assert_eq!(log["version"], "1.2");
        assert_eq!(log["creator"], json!({"name": "simee", "version": "0.9.0"}));
        let e = &log["entries"][0];
        for k in ["startedDateTime", "time", "request", "response", "cache", "timings"] {
            assert!(e.get(k).is_some(), "entry.{k}");
        }
        for k in ["method", "url", "httpVersion", "cookies", "headers", "queryString", "headersSize", "bodySize"] {
            assert!(e["request"].get(k).is_some(), "request.{k}");
        }
        for k in ["status", "statusText", "httpVersion", "cookies", "headers", "content", "redirectURL", "headersSize", "bodySize"] {
            assert!(e["response"].get(k).is_some(), "response.{k}");
        }
        assert!(e["response"]["content"]["size"].is_i64() && e["response"]["content"]["mimeType"].is_string());
        assert_eq!(e["startedDateTime"], "2026-11-23T10:41:07.123Z");
        assert_eq!(e["time"], 120.0);
        let t = &e["timings"];
        assert_eq!((t["send"].as_f64(), t["wait"].as_f64(), t["receive"].as_f64()), (Some(0.0), Some(80.0), Some(40.0)));
        assert_eq!(t["dns"], -1.0);
        // time is the sum of the timings that apply.
        let sum: f64 = ["blocked", "dns", "connect", "send", "wait", "receive", "ssl"]
            .iter()
            .filter_map(|k| t[*k].as_f64())
            .filter(|v| *v >= 0.0)
            .sum();
        assert_eq!(e["time"].as_f64(), Some(sum));
        assert_eq!(e["request"]["httpVersion"], "HTTP/2");
        assert_eq!(e["response"]["status"], 201);
        assert_eq!(e["response"]["statusText"], "Created");
        assert_eq!(e["response"]["redirectURL"], "/v1/items/9");
        assert_eq!(e["request"]["queryString"][0], json!({"name": "q", "value": "a%20b"}));
        assert_eq!(e["request"]["cookies"], json!([{"name": "sid", "value": "abc"}, {"name": "theme", "value": "dark"}]));
        assert_eq!(e["response"]["cookies"], json!([{"name": "sid", "value": "new"}]));
        assert_eq!(e["request"]["postData"]["text"], r#"{"name":1}"#);
        assert_eq!(e["request"]["postData"]["mimeType"], "application/json");
        // A gzip body: content.size is what it decoded to, compression what gzip saved.
        let c = &e["response"]["content"];
        assert_eq!((c["size"].as_i64(), c["compression"].as_i64()), (Some(36), Some(16)));
        assert_eq!(e["response"]["bodySize"], 20);
        assert!(c.get("encoding").is_none());
        assert_eq!(e["_simee"]["seq"], 7);
        assert!(e["_simee"].get("mocked").is_none(), "only a mocked flow says so");
        assert_eq!(log["_simee"]["entries"], 1);
    }

    /// Without `bodies` no body text is written (sizes stay); without `reveal` credentials read
    /// `[redacted]` in headers and the URL, and no cookies are listed.
    #[test]
    fn bodies_and_secrets_are_left_out_unless_asked_for() {
        let har = to_json(&build(&[request()], &LogStats::default(), "dev", "0", Options::default()));
        let text = har.to_string();
        for secret in ["s3cret", "sid=abc", "k3y", "a fairly long name", r#"{\"name\":1}"#, "sid=new"] {
            assert!(!text.contains(secret), "{secret} in {text}");
        }
        let e = &har["log"]["entries"][0];
        assert!(e["request"].get("postData").is_none());
        assert!(e["response"]["content"].get("text").is_none());
        assert_eq!(e["response"]["content"]["size"], 20);
        assert_eq!(e["request"]["bodySize"], 11);
        assert_eq!(e["request"]["url"], "https://api.test/v1/items?q=a%20b&api_key=[redacted]&page=2");
        assert_eq!(e["request"]["cookies"], json!([]));
        assert!(har["log"]["comment"].as_str().is_some_and(|c| c.contains("Bodies are left out") && c.contains("[redacted]")));
        // Bodies without reveal: the bodies, but the credentials still redacted.
        let har = to_json(&build(&[request()], &LogStats::default(), "dev", "0", Options { bodies: true, reveal: false }));
        assert!(har.to_string().contains("a fairly long name") && !har.to_string().contains("s3cret"));
    }

    /// The export says what the log had already dropped, and leaves tunnels out, counted.
    #[test]
    fn the_export_says_what_the_log_had_dropped() {
        let tunnel = Flow::connection("CONNECT", "pinned.test", 443);
        let stats = LogStats { kept: 2, dropped_flows: 12, bodies_dropped: 3, headers_dropped: 1 };
        let har = build(&[tunnel, request()], &stats, "dev", "0", Options { bodies: true, reveal: true });
        let s = &har.log.simee;
        assert_eq!((s.entries, s.tunnels_skipped, s.flows_dropped, s.bodies_dropped, s.headers_dropped), (1, 1, 12, 3, 1));
        assert!(s.lossy());
        assert_eq!(
            har.log.comment,
            "12 older flows had already left the log (it keeps the newest 500); 3 flows' bodies had been freed to keep the log \
             under 64 MiB; 1 flow's headers had been freed too; 1 tunnel without a decoded request is left out (network_inspect {on: true} \
             decrypts them, except hosts that pin their certificate or pass through)."
        );
        // Nothing dropped, everything asked for: no comment.
        let clean = build(&[request()], &LogStats::default(), "dev", "0", Options { bodies: true, reveal: true });
        assert!(!clean.log.simee.lossy() && clean.log.comment.is_empty());
        assert!(to_json(&clean)["log"].get("comment").is_none());
    }

    /// A cut body, a binary one, a failed exchange and a flow from an older proxy.
    #[test]
    fn cut_binary_and_failed_flows() {
        let mut f = request();
        f.response_body = Some(Body { size: 5000, truncated: true, encoding: "base64".into(), data: "AAEC".into(), ..Body::default() });
        f.response_body_size = Some(5000);
        let har = build(&[f], &LogStats::default(), "dev", "0", Options { bodies: true, reveal: true });
        let e = to_json(&har)["log"]["entries"][0].clone();
        assert_eq!(e["response"]["content"]["size"], 5000);
        assert_eq!(e["response"]["content"]["encoding"], "base64");
        assert_eq!(e["response"]["content"]["text"], "AAEC");
        assert!(e["response"]["content"].get("compression").is_none());
        assert!(e["comment"].as_str().is_some_and(|c| c.contains("response body cut to its first 3 bytes")), "{e}");
        assert_eq!(har.log.simee.bodies_truncated, 1);
        let mut failed = Flow::connection("GET", "down.test", 80);
        failed.url = Some("http://down.test/".into());
        failed.outcome = "failed: connection refused".into();
        failed.started = 1_795_430_467;
        failed.started_ms = 0;
        failed.millis = 5;
        let e = to_json(&build(&[failed], &LogStats::default(), "dev", "0", Options::default()))["log"]["entries"][0].clone();
        assert_eq!((e["response"]["status"].as_u64(), e["response"]["statusText"].as_str()), (Some(0), Some("")));
        assert_eq!(e["response"]["_error"], "failed: connection refused");
        assert_eq!(e["response"]["bodySize"], -1);
        assert_eq!(e["request"]["httpVersion"], "HTTP/1.1");
        assert_eq!(e["startedDateTime"], "2026-11-23T10:41:07.000Z", "whole seconds from an older proxy");
        assert_eq!((e["timings"]["wait"].as_f64(), e["timings"]["receive"].as_f64()), (Some(5.0), Some(0.0)));
    }

    #[test]
    fn dates_and_reasons() {
        assert_eq!(iso8601(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso8601(951_782_400_001), "2000-02-29T00:00:00.001Z");
        assert_eq!(iso8601(4_102_444_799_999), "2099-12-31T23:59:59.999Z");
        assert_eq!((reason(404), reason(299)), ("Not Found", ""));
        assert_eq!(
            query("https://a/p?x=1&&y#z=2"),
            vec![NameValue { name: "x".into(), value: "1".into() }, NameValue { name: "y".into(), value: String::new() }]
        );
    }
}
