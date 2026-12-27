//! What a host does for a shown prototype (#2532): a `request` action and a channel with
//! `via: "host"` (the default) are sent to the connected host, which makes the connection and
//! answers. Here is the part that needs no network: the frames read and written, the checks made
//! before anything is dialed, URLs and redirects, bodies, and the event stream parser. Ported from
//! AutoMobile's `prototypeRequestProtocol.ts`, `PrototypeHttpExecutor.ts`,
//! `prototypeChannelProtocol.ts`, `PrototypeChannelExecutor.ts` and `prototypeSseParser.ts`.

use std::collections::BTreeMap;
use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::contract::contract;

pub mod http;

/// Why a request or a channel failed, as a spec sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    pub code: &'static str,
    pub message: String,
    /// The HTTP status of a refused channel handshake.
    pub status: Option<u16>,
}

impl Problem {
    pub fn new(code: &'static str, message: impl Into<String>) -> Problem {
        Problem { code, message: message.into(), status: None }
    }

    /// A destination the egress policy refuses.
    pub fn blocked() -> Problem {
        Problem::new("blocked_destination", "The destination is not permitted.")
    }

    fn to_json(&self) -> Value {
        let mut out = json!({"code": self.code, "message": self.message});
        if let Some(status) = self.status {
            out["status"] = json!(status);
        }
        out
    }
}

fn limit(name: &str) -> usize {
    contract().limits.count(name)
}

fn millis(name: &str) -> Duration {
    Duration::from_millis(limit(name) as u64)
}

/// How long a channel may take to open, its name's resolution and every redirect included.
pub fn open_timeout() -> Duration {
    millis("DEFAULT_PROTOTYPE_REQUEST_TIMEOUT_MS")
}

pub fn max_response_bytes() -> usize {
    limit("MAX_PROTOTYPE_RESPONSE_BYTES")
}

pub fn max_requests_in_flight() -> usize {
    limit("MAX_PROTOTYPE_REQUESTS_IN_FLIGHT")
}

pub fn max_channels_open() -> usize {
    limit("MAX_PROTOTYPE_CHANNELS_OPEN")
}

pub fn max_frame_bytes() -> usize {
    limit("MAX_PROTOTYPE_CHANNEL_FRAME_BYTES")
}

pub fn max_send_bytes() -> usize {
    limit("MAX_PROTOTYPE_CHANNEL_SEND_BYTES")
}

/// Whether `spec` asks a host for anything: a `request` action or a channel that isn't `via: "device"`.
pub fn uses_host(spec: &Value) -> bool {
    let on_device = |v: &Value| v.get("via").and_then(Value::as_str) == Some("device");
    let channels = spec.get("channels").and_then(Value::as_object);
    channels.is_some_and(|c| c.values().any(|v| !on_device(v))) || requests_host(spec, &on_device)
}

fn requests_host(v: &Value, on_device: &impl Fn(&Value) -> bool) -> bool {
    match v {
        Value::Object(o) => {
            (o.get("type").and_then(Value::as_str) == Some("request") && !on_device(v)) || o.values().any(|v| requests_host(v, on_device))
        }
        Value::Array(a) => a.iter().any(|v| requests_host(v, on_device)),
        _ => false,
    }
}

/// An HTTP call a prototype asked for, every binding resolved.
#[derive(Clone, Debug, PartialEq)]
pub struct Call {
    pub id: String,
    pub prototype: String,
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Value>,
    pub timeout: Duration,
}

/// A channel a prototype asked to open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Open {
    pub id: String,
    pub prototype: String,
    /// Server-sent events rather than a WebSocket.
    pub events: bool,
    pub url: String,
    pub protocols: Vec<String>,
    pub headers: Vec<(String, String)>,
    pub last_event_id: Option<String>,
}

/// A frame from a device for its host.
#[derive(Clone, Debug, PartialEq)]
pub enum FromDevice {
    Call(Call),
    /// The call is no longer wanted: it gets no answer.
    CancelCall(String),
    Open(Open),
    Send {
        id: String,
        data: String,
    },
    Close {
        id: String,
        code: Option<u16>,
        reason: Option<String>,
    },
    /// A frame that can't be carried out, with the answer it gets.
    Refused(String),
    /// A malformed frame nothing waits on.
    Ignored,
}

/// Whether frames of type `kind` are for the host to carry out, not events or replies.
pub fn is_for_host(kind: &str) -> bool {
    matches!(
        kind,
        "prototype_request" | "prototype_request_cancel" | "prototype_channel_open" | "prototype_channel_send" | "prototype_channel_close"
    )
}

fn text(body: &Map<String, Value>, key: &str) -> Option<String> {
    body.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn named(body: &Map<String, Value>, key: &str) -> Result<String, String> {
    text(body, key).filter(|v| !v.is_empty()).ok_or_else(|| format!("`{key}` must be a non-empty string"))
}

fn headers(body: &Map<String, Value>) -> Result<Vec<(String, String)>, String> {
    let pairs = match body.get("headers") {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Object(pairs)) => pairs,
        Some(_) => return Err("`headers` must be an object".into()),
    };
    pairs
        .iter()
        .map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_owned())).ok_or_else(|| format!("header `{k}` must be a string")))
        .collect()
}

fn call(body: &Map<String, Value>) -> Result<Call, String> {
    let method = named(body, "method")?;
    if !matches!(method.as_str(), "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD") {
        return Err(format!("`{method}` is not a method a prototype may use"));
    }
    let timeout = match body.get("timeoutMs") {
        None | Some(Value::Null) => millis("DEFAULT_PROTOTYPE_REQUEST_TIMEOUT_MS"),
        Some(ms) => Duration::from_millis(ms.as_u64().filter(|ms| *ms > 0).ok_or("`timeoutMs` must be a positive whole number")?),
    };
    Ok(Call {
        id: named(body, "requestId")?,
        prototype: named(body, "prototypeId")?,
        method,
        url: text(body, "url").ok_or("`url` must be a string")?,
        headers: headers(body)?,
        body: body.get("body").cloned(),
        timeout: timeout.min(millis("MAX_PROTOTYPE_REQUEST_TIMEOUT_MS")),
    })
}

fn open(body: &Map<String, Value>) -> Result<Open, String> {
    named(body, "channel")?;
    let protocols = match body.get("protocols") {
        None | Some(Value::Null) => Vec::new(),
        Some(v) => v
            .as_array()
            .and_then(|all| all.iter().map(|p| p.as_str().map(str::to_owned)).collect::<Option<Vec<_>>>())
            .ok_or("`protocols` must be strings")?,
    };
    Ok(Open {
        id: named(body, "connectionId")?,
        prototype: named(body, "prototypeId")?,
        events: match named(body, "kind")?.as_str() {
            "sse" => true,
            "websocket" => false,
            other => return Err(format!("unknown channel kind `{other}`")),
        },
        url: text(body, "url").ok_or("`url` must be a string")?,
        protocols,
        headers: headers(body)?,
        last_event_id: text(body, "lastEventId"),
    })
}

/// Reads a frame whose type [`is_for_host`].
pub fn parse(kind: &str, body: &Map<String, Value>) -> FromDevice {
    let refused = |answer: fn(&str, Problem) -> String, key: &str, why: String| {
        FromDevice::Refused(answer(&text(body, key).unwrap_or_default(), Problem::new("invalid_request", why)))
    };
    match kind {
        "prototype_request" => {
            call(body).map_or_else(|why| refused(|id, p| response(id, Err(p), Duration::ZERO), "requestId", why), FromDevice::Call)
        }
        "prototype_channel_open" => {
            open(body).map_or_else(|why| refused(|id, p| closed(id, None, None, Some(&p)), "connectionId", why), FromDevice::Open)
        }
        "prototype_request_cancel" => named(body, "requestId").map_or(FromDevice::Ignored, FromDevice::CancelCall),
        "prototype_channel_send" => match (named(body, "connectionId"), text(body, "data")) {
            (Ok(id), Some(data)) => FromDevice::Send { id, data },
            _ => FromDevice::Ignored,
        },
        "prototype_channel_close" => named(body, "connectionId").map_or(FromDevice::Ignored, |id| FromDevice::Close {
            id,
            code: body.get("code").and_then(Value::as_u64).and_then(|c| u16::try_from(c).ok()),
            reason: text(body, "reason"),
        }),
        _ => FromDevice::Ignored,
    }
}

/// A frame for the device. `type` leads: CtrlProxy routes a frame by how its text begins.
fn frame(kind: &str, fields: Value) -> String {
    let rest = fields.to_string();
    let rest = rest.strip_prefix('{').unwrap_or(&rest);
    format!("{{\"type\":\"{kind}\"{}{rest}", if rest == "}" { "" } else { "," })
}

/// An answered call: its status, headers and body.
#[derive(Clone, Debug, PartialEq)]
pub struct Answered {
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub body: Value,
}

/// The one answer to a call.
pub fn response(id: &str, outcome: Result<Answered, Problem>, took: Duration) -> String {
    let ms = u64::try_from(took.as_millis()).unwrap_or(u64::MAX);
    frame(
        "prototype_response",
        match outcome {
            Ok(a) => json!({"requestId": id, "ok": true, "status": a.status, "headers": a.headers, "body": a.body, "durationMs": ms}),
            Err(p) => json!({"requestId": id, "ok": false, "error": {"code": p.code, "message": p.message}, "durationMs": ms}),
        },
    )
}

pub fn opened(id: &str, protocol: Option<&str>) -> String {
    let mut fields = json!({"connectionId": id});
    if let Some(protocol) = protocol {
        fields["protocol"] = json!(protocol);
    }
    frame("prototype_channel_opened", fields)
}

/// A message that came in on a channel; `event` and `event_id` are an event stream's.
pub fn message(id: &str, data: &str, event: Option<&str>, event_id: Option<&str>) -> String {
    let mut fields = json!({"connectionId": id, "data": data});
    if let Some(event) = event {
        fields["event"] = json!(event);
    }
    if let Some(event_id) = event_id {
        fields["id"] = json!(event_id);
    }
    frame("prototype_channel_frame", fields)
}

/// The end of a channel; `problem` when it broke or never opened.
pub fn closed(id: &str, code: Option<u16>, reason: Option<&str>, problem: Option<&Problem>) -> String {
    let mut fields = json!({"connectionId": id});
    if let Some(code) = code {
        fields["code"] = json!(code);
    }
    if let Some(reason) = reason.filter(|r| !r.is_empty()) {
        fields["reason"] = json!(reason);
    }
    if let Some(problem) = problem {
        fields["error"] = problem.to_json();
    }
    frame("prototype_channel_closed", fields)
}

/// Headers a spec may not set: they are the connection's own, or name who is asking.
const FORBIDDEN_HEADERS: [&str; 11] =
    ["host", "connection", "upgrade", "transfer-encoding", "content-length", "te", "trailer", "keep-alive", "cookie", "origin", "expect"];

/// Why `headers` can't be sent, when they can't.
pub fn header_problem(headers: &[(String, String)], channel: bool) -> Option<Problem> {
    let token = |c: char| c.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~".contains(c);
    let lower: Vec<String> = headers.iter().map(|(name, _)| name.to_ascii_lowercase()).collect();
    let forbidden = |n: &String| {
        FORBIDDEN_HEADERS.contains(&n.as_str())
            || n.starts_with("proxy-")
            || (channel && (n.starts_with("sec-websocket-") || n == "last-event-id"))
    };
    let why = if lower.iter().any(forbidden) {
        "A request header is not permitted."
    } else if headers.iter().any(|(name, _)| name.is_empty() || !name.chars().all(token)) {
        "Header name is not an HTTP token."
    } else if headers.iter().any(|(_, value)| value.contains(['\0', '\r', '\n'])) {
        "A header value contains a CR, LF or NUL character."
    } else {
        return None;
    };
    Some(Problem::new("invalid_request", why))
}

/// An absolute URL, cut into what a connection needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Url {
    /// `http`, `https`, `ws` or `wss`.
    pub scheme: String,
    /// Lowercase; an IPv6 address without its brackets.
    pub host: String,
    pub port: u16,
    /// The path and query, percent-encoded, `/` when there is none.
    pub target: String,
}

fn default_port(scheme: &str) -> u16 {
    if matches!(scheme, "https" | "wss") { 443 } else { 80 }
}

/// `target` with what may not stand in a request line percent-encoded; escapes already there stay.
fn encoded(target: &str) -> String {
    let mut out = String::with_capacity(target.len());
    for b in target.bytes() {
        if b <= b' ' || b >= 0x7f || matches!(b, b'"' | b'<' | b'>' | b'`') {
            out.push_str(&format!("%{b:02X}"));
        } else {
            out.push(char::from(b));
        }
    }
    out
}

/// A path without its `.` and `..` segments.
pub(crate) fn without_dots(path: &str) -> String {
    let mut kept: Vec<&str> = Vec::new();
    let last = path.rsplit('/').next().unwrap_or_default();
    for segment in path.split('/').skip(1) {
        match segment {
            "." => {}
            ".." => drop(kept.pop()),
            s => kept.push(s),
        }
    }
    let mut out = format!("/{}", kept.join("/"));
    if matches!(last, "." | "..") && !out.ends_with('/') {
        out.push('/');
    }
    out
}

impl Url {
    /// Reads `raw`, whose scheme must be one of `schemes`.
    pub fn parse(raw: &str, schemes: &[&str]) -> Result<Url, Problem> {
        let not_absolute = || Problem::new("invalid_url", "Not an absolute URL.");
        let raw: String = raw.trim_matches(|c: char| c <= ' ').chars().filter(|c| !matches!(c, '\t' | '\r' | '\n')).collect();
        let (scheme, rest) = raw.split_once("://").ok_or_else(not_absolute)?;
        let scheme = scheme.to_ascii_lowercase();
        if !schemes.contains(&scheme.as_str()) {
            return Err(Problem::new("invalid_url", format!("Only {} URLs are supported, got {scheme}:", schemes.join(" and "))));
        }
        let rest = rest.split('#').next().unwrap_or_default();
        let (authority, target) = rest.split_at(rest.find(['/', '\\', '?']).unwrap_or(rest.len()));
        if authority.contains('@') {
            return Err(Problem::new("invalid_request", "URL credentials are not permitted."));
        }
        let (host, port) = match authority.strip_prefix('[') {
            Some(v6) => {
                let (host, after) = v6.split_once(']').ok_or_else(not_absolute)?;
                (host, after.strip_prefix(':').or(after.is_empty().then_some("")).ok_or_else(not_absolute)?)
            }
            None => authority.split_once(':').unwrap_or((authority, "")),
        };
        let v6 = authority.starts_with('[');
        let good = if v6 {
            host.parse::<std::net::Ipv6Addr>().is_ok()
        } else {
            host.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b))
        };
        if host.is_empty() || !good {
            return Err(Problem::new("invalid_url", "The URL's host is not an ASCII name or an address."));
        }
        let port = match port {
            "" => default_port(&scheme),
            digits if digits.bytes().all(|b| b.is_ascii_digit()) => digits.parse().ok().filter(|p| *p != 0).ok_or_else(not_absolute)?,
            _ => return Err(not_absolute()),
        };
        let mut url = Url { scheme, host: host.to_ascii_lowercase(), port, target: String::new() };
        url.set_target(target);
        Ok(url)
    }

    fn set_target(&mut self, target: &str) {
        let (path, query) = target.find('?').map_or((target, ""), |at| target.split_at(at));
        self.target = encoded(&format!("{}{query}", without_dots(&path.replace('\\', "/"))));
    }

    pub fn secure(&self) -> bool {
        matches!(self.scheme.as_str(), "https" | "wss")
    }

    /// The `Host` header: the port only when it isn't the scheme's own.
    pub fn authority(&self) -> String {
        let host = if self.host.contains(':') { format!("[{}]", self.host) } else { self.host.clone() };
        if self.port == default_port(&self.scheme) { host } else { format!("{host}:{}", self.port) }
    }

    pub fn same_origin(&self, other: &Url) -> bool {
        (&self.scheme, &self.host, self.port) == (&other.scheme, &other.host, other.port)
    }

    /// Where a `Location` header read at this URL leads.
    pub fn join(&self, location: &str) -> Result<Url, Problem> {
        let location = location.trim();
        let scheme = location.split_once(':').map(|(s, _)| s).filter(|s| {
            s.starts_with(|c: char| c.is_ascii_alphabetic()) && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        });
        if scheme.is_some() {
            return Url::parse(location, &["http", "https"]);
        }
        if location.starts_with("//") {
            return Url::parse(&format!("{}:{location}", self.scheme), &["http", "https"]);
        }
        let location = location.split('#').next().unwrap_or_default();
        let path = self.target.split('?').next().unwrap_or("/");
        let mut next = self.clone();
        match location.chars().next() {
            None => {}
            Some('/' | '\\') => next.set_target(location),
            Some('?') => next.set_target(&format!("{path}{location}")),
            Some(_) => next.set_target(&format!("{}{location}", &path[..=path.rfind('/').unwrap_or(0)])),
        }
        Ok(next)
    }
}

/// Whether a header describes a request's body, and so goes when a redirect drops it.
pub fn describes_body(name: &str) -> bool {
    ["content-type", "content-encoding", "content-language", "content-location"].iter().any(|n| name.eq_ignore_ascii_case(n))
}

/// The method and whether the body and its headers stay, after a redirect with `status`.
pub fn redirected(status: u16, method: &str) -> (&str, bool) {
    let rewrite = (matches!(status, 301 | 302) && method == "POST") || (status == 303 && !matches!(method, "GET" | "HEAD"));
    if rewrite { ("GET", false) } else { (method, true) }
}

/// The bytes a call's body is sent as, and whether they are JSON (sent as `application/json` when
/// the spec's headers name no type). A string goes as it is.
pub fn encode_body(call: &Call) -> Option<(Vec<u8>, bool)> {
    let body = call.body.as_ref().filter(|_| !matches!(call.method.as_str(), "GET" | "HEAD"))?;
    Some(match body {
        Value::String(text) => (text.clone().into_bytes(), false),
        // Keys sort, so every runtime sends the same bytes whatever order a spec wrote them in.
        other => (other.to_string().into_bytes(), true),
    })
}

/// What a 2xx body gives the prototype: JSON, else the text itself; an empty one is null.
pub fn decode_body(bytes: &[u8]) -> Result<Value, Problem> {
    let text = String::from_utf8_lossy(bytes);
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    if text.is_empty() {
        return Ok(Value::Null);
    }
    match serde_json::from_str(text) {
        Ok(Value::Null) => Err(Problem::new("invalid_response", "A response body of JSON null cannot be stored in /data.")),
        Ok(value) => Ok(value),
        Err(_) => Ok(Value::String(text.to_owned())),
    }
}

/// One server-sent event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamEvent {
    /// Absent for the default `message` event.
    pub event: Option<String>,
    pub data: String,
    /// The stream's last event id when this event ended.
    pub id: Option<String>,
}

/// A `text/event-stream` body read as it comes: lines end in LF, CR or CRLF (also cut between two
/// reads), a leading byte order mark and comments are skipped, `data` lines join with LF and the
/// last event id carries over to later events.
#[derive(Debug, Default)]
pub struct EventStream {
    line: Vec<u8>,
    after_cr: bool,
    started: bool,
    event: String,
    data: Option<String>,
    last_id: String,
}

impl EventStream {
    /// A stream resumed after event `last_id`.
    pub fn resumed(last_id: Option<&str>) -> EventStream {
        EventStream { last_id: last_id.unwrap_or_default().to_owned(), ..EventStream::default() }
    }

    /// Reads `bytes` and gives the events they end. An event over [`max_frame_bytes`] is refused,
    /// as soon as what came of it is over.
    pub fn push(&mut self, bytes: &[u8]) -> Result<Vec<StreamEvent>, Problem> {
        let mut out = Vec::new();
        for &b in bytes {
            let after_cr = std::mem::replace(&mut self.after_cr, b == b'\r');
            match b {
                b'\n' if after_cr => {}
                b'\r' | b'\n' => {
                    let line = std::mem::take(&mut self.line);
                    out.extend(self.end_line(&line));
                }
                b => self.line.push(b),
            }
            // `data: ` is the longest a line may be over without its event being over.
            if self.line.len() + self.data.as_ref().map_or(0, String::len) + self.event.len() + self.last_id.len() > max_frame_bytes() + 6 {
                return Err(too_large());
            }
        }
        let size = |e: &StreamEvent| e.data.len() + e.event.as_ref().map_or(0, String::len) + e.id.as_ref().map_or(0, String::len);
        if out.iter().any(|e| size(e) > max_frame_bytes()) { Err(too_large()) } else { Ok(out) }
    }

    fn end_line(&mut self, line: &[u8]) -> Option<StreamEvent> {
        let line = if std::mem::replace(&mut self.started, true) { line } else { line.strip_prefix(b"\xef\xbb\xbf").unwrap_or(line) };
        if line.is_empty() {
            let event = std::mem::take(&mut self.event);
            return self.data.take().map(|data| StreamEvent {
                event: (!event.is_empty()).then_some(event),
                data,
                id: (!self.last_id.is_empty()).then(|| self.last_id.clone()),
            });
        }
        let line = String::from_utf8_lossy(line);
        let (field, value) = line.split_once(':').unwrap_or((&line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "event" => self.event = value.to_owned(),
            "data" => match &mut self.data {
                Some(data) => {
                    data.push('\n');
                    data.push_str(value);
                }
                None => self.data = Some(value.to_owned()),
            },
            "id" if !value.contains('\0') => self.last_id = value.to_owned(),
            _ => {}
        }
        None
    }
}

/// A channel message over the limit.
pub fn too_large() -> Problem {
    Problem::new("too_large", format!("A frame exceeded {} bytes.", max_frame_bytes()))
}

#[cfg(test)]
mod tests;
