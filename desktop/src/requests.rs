//! The Network pane's requests stream (#641, #662): one row per request or connection simee can
//! see on the device, streaming while the pane is on screen in the right sidebar ([`crate::sidebar`]),
//! with a detail view for the row selected. Its rows and columns follow AutoMobile's desktop
//! network table.
//!
//! What fills the rows, the same way on iOS and Android:
//!
//! - **Sockets** (`connections`, both platforms): every socket with a remote end, as it opens.
//!   A row stays open while the listing still has it, and closes with the time it was seen open
//!   (from the open time the device reports, when its row has one). A TCP socket's row carries
//!   the bytes the device counted for it; a socket with none (UDP) shows "—". A socket to port 53
//!   is DNS. The Host column is the name the app resolved to the socket's address where the
//!   device saw the lookup (Android under simee's emu, #651), else the address.
//! - **DNS lookups** (`connections {dns}`, Android under simee's emu): each lookup the guest sent
//!   through the NAT's resolver, its name in the Host column, its type as the method and the
//!   addresses (after any CNAMEs) as the path.
//! - **Proxied requests** (`network_flows`): each plain HTTP request or HTTPS tunnel through the
//!   device's proxy (iOS's shaping proxy; on Android the proxy Inspect HTTPS points the guest at),
//!   with its method, bytes each way, duration and outcome. With Inspect HTTPS on (#182, the
//!   Network pane's top, beside shaping) HTTPS is decrypted, and each request is a row with its status, path,
//!   protocol, headers and bodies; the bodies load when the row is selected (`network_flows
//!   {seq}`), JSON pretty-printed and images drawn.
//!
//! Every column is on both platforms. A field simee can't fill yet shows "—", with a tooltip
//! saying why ([`Gap`]); the table, the detail's tabs and the controls never change by platform.
//! Listening sockets are left out: they aren't traffic.

use rune::tok::{self, Theme, radius, type_};
use rune::{Color, El, GrowthSpec, ImageCache, Pixels, ScrollSpec, SurfaceFit, TextEdit, Tx, col, el, icon, row, text};
use serde_json::Value;
use sim_debug::net::Connection;
use sim_netshape::capture::{self, Body};
use sim_netshape::proxy::Flow;
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

/// How far apart two readings of one socket's open time may be and still be that socket.
const OPENED_TOLERANCE_MS: u64 = 5;

/// How far apart two listings' starts of one DNS lookup (same id, name and type) may be: a query
/// the log has since lost moves the start to its answer, which a resolver gives up on well within this.
const DNS_SAME_LOOKUP_MS: u64 = 10_000;

use crate::debug::{DebugAction, Queue, act, bytes};
use crate::device_menu::row_menu::{self, Item, Open};
use crate::icons;

/// The most rows kept; the oldest go first.
pub const MAX_ROWS: usize = 2000;

/// Seconds between listings while the view is in front.
pub const INTERVAL: f64 = 2.0;

/// What kind of traffic a row is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Category {
    /// A plain HTTP request through the shaping proxy.
    Http,
    /// An HTTPS tunnel (`CONNECT`) through the shaping proxy.
    Https,
    /// A SOCKS tunnel through the shaping proxy.
    Socks,
    /// A socket to port 53.
    Dns,
    Tcp,
    Udp,
}

impl Category {
    pub const ALL: [Category; 6] = [Category::Http, Category::Https, Category::Socks, Category::Dns, Category::Tcp, Category::Udp];

    pub fn label(self) -> &'static str {
        match self {
            Category::Http => "HTTP",
            Category::Https => "HTTPS",
            Category::Socks => "SOCKS",
            Category::Dns => "DNS",
            Category::Tcp => "TCP",
            Category::Udp => "UDP",
        }
    }

    fn id(self) -> &'static str {
        match self {
            Category::Http => "http",
            Category::Https => "https",
            Category::Socks => "socks",
            Category::Dns => "dns",
            Category::Tcp => "tcp",
            Category::Udp => "udp",
        }
    }
}

/// Which API method a row came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// `network_flows`: the shaping proxy's log.
    Proxy,
    /// `connections`: the device's open sockets.
    Socket,
    /// `connections {dns}`: a DNS lookup the device's NAT saw (#651).
    Dns,
}

impl Source {
    pub fn method(self) -> &'static str {
        match self {
            Source::Proxy => "network_flows",
            Source::Socket | Source::Dns => "connections",
        }
    }
}

/// How a row ended, or that it hasn't.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Finished and answered (a proxied connection that moved its bytes).
    Ok,
    /// Still open (a socket the last listing had).
    Open,
    /// Gone from the listing.
    Closed,
    /// Refused by the shaping profile (offline or loss).
    Refused,
    Failed,
}

impl Outcome {
    pub fn label(self) -> &'static str {
        match self {
            Outcome::Ok => "ok",
            Outcome::Open => "open",
            Outcome::Closed => "closed",
            Outcome::Refused => "refused",
            Outcome::Failed => "failed",
        }
    }
}

/// One row: a request or a connection.
#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    pub id: u64,
    pub source: Source,
    pub category: Category,
    /// Unix milliseconds when it started (a proxied connection), when the device says the socket
    /// opened (`opened_ms`), or else when it was first seen (a socket).
    pub started_ms: u64,
    /// When the device says a socket opened, if its `connections` row had it.
    pub opened_ms: Option<u64>,
    /// The proxy logs whole seconds.
    pub whole_seconds: bool,
    /// The process that owns it: a socket's own, or a proxied flow's once the API matched it to the
    /// device socket that opened it (#650).
    pub app: Option<String>,
    pub pid: Option<i32>,
    /// GET, POST, CONNECT, SOCKS; a socket's transport (TCP, UDP).
    pub method: String,
    /// The HTTP version (`h2`, `http/1.1`) of a decrypted request, else the transport under it.
    pub protocol: String,
    pub host: String,
    pub port: Option<u16>,
    /// The HTTP path and status: a decrypted (or plain, with inspection on) request's.
    pub path: Option<String>,
    pub status: Option<u16>,
    /// The request's whole URL, as the proxy saw it.
    pub full_url: Option<String>,
    pub request_headers: Vec<(String, String)>,
    pub response_headers: Vec<(String, String)>,
    pub content_type: Option<String>,
    /// Milliseconds to the response's head.
    pub ttfb_ms: Option<u64>,
    /// How inspection saw it (`decrypted`, `plain`, `pinned`, `passthrough`), and why.
    pub inspect: Option<String>,
    pub inspect_note: Option<String>,
    /// The id of the mock rule that answered or changed it (`network_mock`, #708).
    pub mocked: Option<String>,
    /// The bodies, once the row's selection loaded them.
    pub request_body: Option<Body>,
    pub response_body: Option<Body>,
    pub bodies: Bodies,
    pub outcome: Outcome,
    /// A socket's TCP state, or the proxy's outcome as it logged it.
    pub state: String,
    /// Bytes sent and received.
    pub sent: Option<u64>,
    pub received: Option<u64>,
    pub duration_ms: Option<u64>,
    /// Whether the duration is only how long the socket was seen open, at the listings' rate.
    pub approximate: bool,
    pub error: Option<String>,
    pub local: Option<String>,
    pub remote: Option<String>,
    /// A proxied connection's identity (start in milliseconds, the proxy's sequence number).
    flow_key: Option<(u64, u64)>,
    /// A DNS lookup's message id (#651).
    dns_id: Option<u16>,
    last_seen_ms: u64,
}

/// Where a row's bodies are.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Bodies {
    /// It has none to load (no body bytes, or not decrypted).
    #[default]
    None,
    /// The proxy has them: selecting the row loads them.
    Unloaded,
    Loading,
    Loaded,
    /// The load failed, or the proxy no longer has them (its log moved on).
    Failed(String),
}

impl Request {
    /// The proxy's sequence number for a proxied row.
    pub fn seq(&self) -> Option<u64> {
        self.flow_key.map(|(_, seq)| seq).filter(|s| s & (1 << 63) == 0 && *s > 0)
    }

    /// What the row's URL column shows: the scheme, host and port where simee knows them.
    pub fn url(&self) -> String {
        if let Some(u) = &self.full_url {
            return u.clone();
        }
        let port = self.port.map(|p| format!(":{p}")).unwrap_or_default();
        match self.category {
            Category::Https if self.port == Some(443) => format!("https://{}", self.host),
            Category::Https => format!("https://{}{port}", self.host),
            Category::Http if self.port == Some(80) => format!("http://{}{}", self.host, self.path.as_deref().unwrap_or("/")),
            Category::Http => format!("http://{}{port}{}", self.host, self.path.as_deref().unwrap_or("/")),
            _ => self.remote.clone().unwrap_or_else(|| format!("{}{port}", self.host)),
        }
    }

    fn matches(&self, terms: &[String]) -> bool {
        let hay = format!(
            "{} {} {} {} {} {} {} {} {}",
            self.app.as_deref().unwrap_or_default(),
            self.method,
            self.host,
            self.url(),
            self.category.label(),
            self.state,
            self.outcome.label(),
            self.status.map(|s| s.to_string()).unwrap_or_default(),
            self.error.as_deref().unwrap_or_default()
        )
        .to_lowercase();
        terms.iter().all(|t| hay.contains(t.as_str()))
    }
}

/// Why a field shows "—". Each is the same on both platforms' layouts; the words say what that
/// platform lacks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gap {
    App,
    Path,
    Status,
    Size,
    Duration,
    Protocol,
    Headers,
    Body,
    Replay,
}

impl Gap {
    /// The tooltip for this gap on a row from `source`, on Android or iOS. The words are the same
    /// on both platforms: each fills these fields the same way (the proxy, with Inspect HTTPS).
    pub fn why(self, source: Source, _android: bool) -> &'static str {
        match (self, source) {
            (Gap::App, Source::Proxy) => "The connection closed before simee listed it, so its socket could not be matched to a process",
            (Gap::App, Source::Socket) => "No process owns this socket that simee could read (another user's, without root)",
            (Gap::App, Source::Dns) => "The device's resolver (netd) asks on the app's behalf, so a lookup has no app",
            (Gap::Path | Gap::Status, Source::Dns) => "No answer yet: the lookup's addresses show here once it is answered",
            (Gap::Size, Source::Dns) => "A DNS lookup: the sizes of its messages aren't kept",
            (Gap::Headers | Gap::Body | Gap::Replay, Source::Dns) => {
                "A DNS lookup, not a request: its name and answers are the whole of it"
            }
            (Gap::Path | Gap::Status, Source::Proxy) => {
                "Not decrypted: turn on Inspect HTTPS in the Network pane (a pinned host stays tunneled), so there's no path or status"
            }
            (Gap::Path | Gap::Status, Source::Socket) => "A socket, not a request: requests show with Inspect HTTPS on (the Network pane)",
            (Gap::Size, Source::Socket) => {
                "No byte count for this socket (UDP sockets have none, and a TCP socket can close before it's read): the panel's Network section has bytes per app"
            }
            (Gap::Size, Source::Proxy) => "The proxy logged no byte counts for this connection",
            (Gap::Duration, _) => "Still open",
            (Gap::Protocol, _) => "The HTTP version is known for decrypted requests (Inspect HTTPS in the Network pane)",
            (Gap::Headers, Source::Proxy) => "Not decrypted: Inspect HTTPS (the Network pane) captures each request's headers",
            (Gap::Headers, Source::Socket) => "A socket, not a request: Inspect HTTPS (the Network pane) captures requests' headers",
            (Gap::Body, Source::Proxy) => "Not decrypted: Inspect HTTPS (the Network pane) keeps each request's bodies",
            (Gap::Body, Source::Socket) => "A socket, not a request: Inspect HTTPS (the Network pane) keeps requests' bodies",
            (Gap::Replay, Source::Proxy) => {
                "Not decrypted: Run re-sends a captured request, and Inspect HTTPS (the Network pane) captures them"
            }
            (Gap::Replay, Source::Socket) => "A socket, not a request: Run re-sends requests Inspect HTTPS (the Network pane) captured",
        }
    }
}

/// Whether Run can send `r` again: a request inspection decoded (decrypted HTTPS or plain HTTP)
/// that the proxy logged, as its sequence number; else why not. Whether its body was kept whole
/// only the API knows: it says so in the result.
pub fn replayable(r: &Request) -> Result<u64, &'static str> {
    match (r.source, r.seq(), r.inspect.as_deref(), &r.full_url) {
        (Source::Proxy, Some(seq), Some("decrypted" | "plain"), Some(_)) => Ok(seq),
        (source, ..) => Err(Gap::Replay.why(source, false)),
    }
}

/// Whether sending `method` twice is the same as sending it once (RFC 9110 §9.2.2's safe methods):
/// Run sends these at once, and asks before any other.
pub fn safe_to_repeat(method: &str) -> bool {
    matches!(method.to_ascii_uppercase().as_str(), "GET" | "HEAD" | "OPTIONS" | "TRACE")
}

/// The question Run asks before sending `r` again when its method isn't safe to repeat: the
/// method and URL, and that the server may act on it twice. Its Run is [`DebugAction::Replay`].
pub fn replay_tool(r: &Request) -> crate::tools::Tool {
    let mut tool = crate::tools::Tool::new("network_replay", "detail-run", format!("{} {}", r.method, r.path.as_deref().unwrap_or("/")))
        .about(format!("Send {} {} again through the device's proxy, with its headers as captured", r.method, r.url()))
        .acts(DebugAction::Replay(r.id));
    (tool.destructive, tool.consequence) = (true, crate::tools::RESENDS);
    tool
}

/// The detail's tabs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Detail {
    #[default]
    Overview,
    Headers,
    Request,
    Response,
}

impl Detail {
    pub const ALL: [Detail; 4] = [Detail::Overview, Detail::Headers, Detail::Request, Detail::Response];

    fn label(self) -> &'static str {
        match self {
            Detail::Overview => "Overview",
            Detail::Headers => "Headers",
            Detail::Request => "Request",
            Detail::Response => "Response",
        }
    }

    fn id(self) -> &'static str {
        match self {
            Detail::Overview => "overview",
            Detail::Headers => "headers",
            Detail::Request => "request",
            Detail::Response => "response",
        }
    }
}

/// The stream: its rows, what's selected, the search and the filter.
#[derive(Default)]
pub struct Stream {
    pub rows: Vec<Request>,
    pub selected: Option<u64>,
    pub detail: Detail,
    pub search: TextEdit,
    /// One category, or all.
    pub filter: Option<Category>,
    /// Each category's newest row id when it was last looked at, for the new-rows mark on its tab
    /// (an id, not a count: at [`MAX_ROWS`] a category's count stops growing as the oldest go).
    seen: Vec<(Category, u64)>,
    /// Whether a listing has come in since the stream was cleared.
    primed: bool,
    /// The last listing's failure, with Retry; a listing that works clears it.
    pub error: Option<String>,
    /// The host's offset from UTC, in seconds, for the time column.
    pub utc_offset: i64,
    next_id: u64,
    /// The proxy flows the stream has taken in, so each comes once, even when it looks like the
    /// one before. Only those the last listing still holds are kept.
    flow_keys: HashSet<(u64, u64)>,
    /// Bumped whenever the rows change, so the shown list is worked out once per change.
    rev: u64,
    shown_cache: RefCell<Option<ShownCache>>,
    /// Decodes image bodies off the UI thread (none in headless scenes: no image is drawn).
    images: Option<ImageCache>,
    /// The decoded image bodies of the selected row: (row id, request side, pixels).
    pixels: Vec<(u64, bool, Pixels)>,
    /// The proxy sequence number whose bodies the next poll asks for.
    want_bodies: Option<u64>,
    /// The last Run (`network_replay`, #648): which row, and how it went.
    pub replay: Option<Replay>,
    /// The proxy sequence number the next poll sends again.
    want_replay: Option<u64>,
    /// The device's mock rules and their editor (#708).
    pub mocks: crate::mocks::Mocks,
    /// What the device's breakpoints hold now, and the form on one (#709).
    pub paused: crate::breakpoints::Paused,
    /// The device's breakpoints and their editor (#1866).
    pub breakpoint_rules: crate::breakpoint_rules::BreakpointRules,
    /// The row menu (#2021), opened on a request's row: the request's id.
    pub menu: Option<Open<u64>>,
    /// The open detail's laid-out height and its tabs' height, as last drawn (0 until then): the
    /// tabs stay pinned only while they leave the body room (#2055).
    detail_fit: (f32, f32),
}

/// A Run of a captured request, shown under the original in its detail.
#[derive(Clone, Debug, PartialEq)]
pub struct Replay {
    /// The row it was run from.
    pub id: u64,
    pub seq: u64,
    pub state: ReplayState,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ReplayState {
    Running,
    /// `network_replay`'s answer.
    Done(Value),
    /// Why it couldn't be sent (not captured whole, no proxy).
    Failed(String),
}

/// The rows the filter and search leave, as indexes, for one state of the stream.
struct ShownCache {
    rev: u64,
    filter: Option<Category>,
    search: String,
    rows: Rc<Vec<usize>>,
}

/// A window whose Network requests stream can be pressed: the main window and each pop-out.
pub trait Streams: Queue {
    fn requests(&mut self) -> &mut Stream;
    /// Asks before `tool` runs, with the window's confirmation sheet ([`crate::palette::sheet`]).
    fn ask_first(&mut self, tool: crate::tools::Tool);
    /// The same stream, read-only: what the table's rows are built from.
    fn stream(&self) -> &Stream;
}

/// Unix milliseconds now.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// The host's offset from UTC (`date +%z`), in seconds; 0 when it can't be read.
pub fn host_utc_offset() -> i64 {
    std::process::Command::new("/bin/date")
        .arg("+%z")
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|s| parse_offset(s.trim()))
        .unwrap_or(0)
}

/// `+0130` as seconds.
fn parse_offset(s: &str) -> Option<i64> {
    let (sign, digits) = match s.as_bytes().first()? {
        b'+' => (1, &s[1..]),
        b'-' => (-1, &s[1..]),
        _ => return None,
    };
    if digits.len() != 4 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (h, m): (i64, i64) = (digits[..2].parse().ok()?, digits[2..].parse().ok()?);
    Some(sign * (h * 3600 + m * 60))
}

/// `HH:MM:SS.mmm` in the host's time (`HH:MM:SS` for a time known to the second).
pub fn clock(ms: u64, utc_offset: i64, whole_seconds: bool) -> String {
    let local = ms as i64 + utc_offset * 1000;
    let day = local.rem_euclid(86_400_000);
    let (h, m, s, milli) = (day / 3_600_000, day / 60_000 % 60, day / 1000 % 60, day % 1000);
    if whole_seconds { format!("{h:02}:{m:02}:{s:02}") } else { format!("{h:02}:{m:02}:{s:02}.{milli:03}") }
}

/// `840 ms`, `4.2 s`.
pub fn duration(ms: u64) -> String {
    if ms < 10_000 { format!("{ms} ms") } else { format!("{:.1} s", ms as f64 / 1000.0) }
}

/// A socket address's host and port: `17.253.4.125:443`, `[fe80::1]:53`, `*:5353`.
fn split_addr(addr: &str) -> (String, Option<u16>) {
    match addr.rsplit_once(':') {
        Some((host, port)) => (host.trim_start_matches('[').trim_end_matches(']').to_owned(), port.parse().ok()),
        None => (addr.to_owned(), None),
    }
}

/// A `connections` or `traffic` listing as rows: Android's rows have a null pid for a socket no
/// process could be matched to, which the shared row type reads as 0.
pub fn lenient_rows<T: serde::de::DeserializeOwned>(v: Value) -> Vec<T> {
    let Value::Array(rows) = v else { return Vec::new() };
    rows.into_iter()
        .filter_map(|mut r| {
            if r.get("pid").is_some_and(Value::is_null) {
                r["pid"] = Value::from(0);
            }
            serde_json::from_value(r).ok()
        })
        .collect()
}

/// A DNS lookup row of `connections {dns}` (#651): the name and type asked for, the answer's code,
/// the CNAMEs and addresses returned, and when it was asked and answered (unix ms).
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
pub struct DnsLookup {
    /// The DNS message's id, which the query and its answer share.
    #[serde(default)]
    pub id: Option<u16>,
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub rcode: Option<String>,
    #[serde(default)]
    pub addresses: Vec<String>,
    #[serde(default)]
    pub cnames: Vec<String>,
    #[serde(default)]
    pub asked: Option<u64>,
    #[serde(default)]
    pub answered: Option<u64>,
}

/// The DNS lookup rows of a `connections` listing (those with `kind: "dns"`); its socket rows are
/// [`lenient_rows`]'.
pub fn dns_rows(v: &Value) -> Vec<DnsLookup> {
    let Value::Array(rows) = v else { return Vec::new() };
    rows.iter().filter(|r| r["kind"] == "dns").filter_map(|r| serde_json::from_value(r.clone()).ok()).collect()
}

impl Stream {
    /// Forgets every row (another device is on the stage).
    pub fn clear(&mut self) {
        self.rows.clear();
        self.selected = None;
        self.seen.clear();
        self.flow_keys.clear();
        self.rev += 1;
        self.primed = false;
        self.error = None;
        self.replay = None;
        self.want_replay = None;
        self.mocks = crate::mocks::Mocks::default();
        self.paused = crate::breakpoints::Paused::default();
        self.breakpoint_rules = crate::breakpoint_rules::BreakpointRules::default();
        self.menu = None;
    }

    fn next(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    /// Adds the proxy's log: a connection the stream already has is left as it is.
    pub fn merge_flows(&mut self, flows: &[Flow]) {
        // A flow is its start (to the millisecond) and the proxy's sequence number. A proxy that
        // sends neither falls back to its whole second and the flow's place among that second's.
        let mut ordinals: Vec<(u64, u64)> = Vec::new();
        let mut listed = HashSet::new();
        for f in flows {
            let started_ms = if f.started_ms > 0 { f.started_ms } else { f.started * 1000 };
            let key = if f.seq > 0 {
                (started_ms, f.seq)
            } else {
                let n = match ordinals.iter_mut().find(|(s, _)| *s == started_ms) {
                    Some((_, n)) => {
                        *n += 1;
                        *n
                    }
                    None => {
                        ordinals.push((started_ms, 1));
                        1
                    }
                };
                (started_ms, (1 << 63) | n)
            };
            listed.insert(key);
            if self.flow_keys.contains(&key) {
                // The API names a flow's process at its first listing after it was logged (#650),
                // which can be after this stream first saw the flow.
                if let Some(r) = self.rows.iter_mut().find(|r| r.flow_key == Some(key) && r.app.is_none()) {
                    r.app = f.process.clone().filter(|p| !p.is_empty());
                    r.pid = f.pid.filter(|_| r.app.is_some());
                }
                continue;
            }
            self.flow_keys.insert(key);
            let category = match (f.method.as_str(), f.scheme.as_deref()) {
                (_, Some("https")) => Category::Https,
                (_, Some("http")) => Category::Http,
                (m, _) if m.eq_ignore_ascii_case("CONNECT") => Category::Https,
                ("SOCKS", _) => Category::Socks,
                _ => Category::Http,
            };
            let (outcome, mut error) = match f.outcome.as_str() {
                "ok" => (Outcome::Ok, None),
                "refused" => (Outcome::Refused, Some("refused by the shaping profile".to_owned())),
                other => (Outcome::Failed, Some(other.strip_prefix("failed: ").unwrap_or(other).to_owned())),
            };
            if f.inspect.as_deref() == Some("pinned") && error.is_none() {
                error = Some(format!("pinned: {}", f.inspect_note.as_deref().unwrap_or("tunneled undecrypted")));
            }
            // A decrypted request's sizes are its bodies' (as AutoMobile's), else the bytes moved.
            let (sent, received) = match (f.request_body_size, f.response_body_size) {
                (None, None) => (Some(f.bytes_up), Some(f.bytes_down)),
                (up, down) => (up.or(Some(0)), down),
            };
            let bodies =
                if f.request_body_size.unwrap_or(0) + f.response_body_size.unwrap_or(0) > 0 { Bodies::Unloaded } else { Bodies::None };
            let id = self.next();
            self.rows.push(Request {
                dns_id: None,
                id,
                source: Source::Proxy,
                category,
                started_ms,
                opened_ms: None,
                whole_seconds: f.started_ms == 0,
                app: f.process.clone().filter(|p| !p.is_empty()),
                pid: f.pid.filter(|_| f.process.as_deref().is_some_and(|p| !p.is_empty())),
                method: f.method.clone(),
                protocol: f.protocol.clone().unwrap_or_else(|| "TCP".into()),
                host: f.host.clone(),
                port: Some(f.port),
                path: f.path.clone(),
                status: f.status,
                full_url: f.url.clone(),
                request_headers: f.request_headers.clone(),
                response_headers: f.response_headers.clone(),
                content_type: f.content_type.clone(),
                ttfb_ms: f.ttfb_ms,
                inspect: f.inspect.clone(),
                inspect_note: f.inspect_note.clone(),
                mocked: f.mocked.clone(),
                request_body: None,
                response_body: None,
                bodies,
                outcome,
                state: f.outcome.clone(),
                sent,
                received,
                duration_ms: Some(f.millis),
                approximate: false,
                error,
                local: None,
                remote: Some(format!("{}:{}", f.host, f.port)),
                flow_key: Some(key),
                last_seen_ms: started_ms + f.millis,
            });
        }
        self.flow_keys.retain(|k| listed.contains(k));
        self.settle();
    }

    /// Adds the sockets `connections` lists at `now`: a new one opens a row, one the stream has
    /// open stays so, and an open row the listing no longer has closes, timed by when it was
    /// last seen. Sockets with no remote end (listening) aren't traffic.
    pub fn merge_sockets(&mut self, sockets: &[Connection], now: u64) {
        self.rev += 1;
        let live: Vec<&Connection> = sockets.iter().filter(|c| !c.remote.is_empty() && !c.remote.starts_with('*')).collect();
        let same = |r: &Request, c: &Connection| {
            r.source == Source::Socket
                && r.outcome == Outcome::Open
                && r.pid == Some(c.pid).filter(|p| *p > 0)
                && r.method == c.protocol
                && r.local.as_deref() == Some(c.local.as_str())
                && r.remote.as_deref() == Some(c.remote.as_str())
                // The same ends opened again are another socket, when the device times them apart
                // by more than the rounding of two readings of one open time.
                && r.opened_ms.zip(c.opened).is_none_or(|(a, b)| a.abs_diff(b) <= OPENED_TOLERANCE_MS)
        };
        for r in self.rows.iter_mut().filter(|r| r.source == Source::Socket && r.outcome == Outcome::Open) {
            if !live.iter().any(|c| same(r, c)) {
                r.outcome = Outcome::Closed;
                r.duration_ms = Some(r.last_seen_ms.saturating_sub(r.started_ms));
            }
        }
        for c in live {
            if let Some(r) = self.rows.iter_mut().find(|r| same(r, c)) {
                r.last_seen_ms = now;
                r.state = c.state.clone();
                // The counters only grow while it is open, so a row that closes keeps its last.
                r.sent = c.bytes_out.or(r.sent);
                r.received = c.bytes_in.or(r.received);
                if let Some(name) = &c.host {
                    r.host.clone_from(name);
                }
                continue;
            }
            let (addr, port) = split_addr(&c.remote);
            // The name the app resolved, where the device saw the lookup; else the address.
            let host = c.host.clone().unwrap_or(addr);
            let udp = c.protocol.to_ascii_uppercase().starts_with("UDP");
            let category = match (port, udp) {
                (Some(53), _) => Category::Dns,
                (_, true) => Category::Udp,
                _ => Category::Tcp,
            };
            let id = self.next();
            self.rows.push(Request {
                dns_id: None,
                id,
                source: Source::Socket,
                category,
                // A device-reported open time can't be after the listing that first has the socket.
                started_ms: c.opened.map_or(now, |o| o.min(now)),
                opened_ms: c.opened,
                whole_seconds: false,
                app: Some(c.process.clone()).filter(|p| !p.is_empty()),
                pid: Some(c.pid).filter(|p| *p > 0),
                method: c.protocol.clone(),
                protocol: c.protocol.clone(),
                host,
                port,
                path: None,
                status: None,
                full_url: None,
                request_headers: Vec::new(),
                response_headers: Vec::new(),
                content_type: None,
                ttfb_ms: None,
                inspect: None,
                inspect_note: None,
                mocked: None,
                request_body: None,
                response_body: None,
                bodies: Bodies::None,
                outcome: Outcome::Open,
                state: c.state.clone(),
                sent: c.bytes_out,
                received: c.bytes_in,
                duration_ms: None,
                approximate: c.opened.is_none(),
                error: None,
                local: Some(c.local.clone()),
                remote: Some(c.remote.clone()),
                flow_key: None,
                last_seen_ms: now,
            });
        }
        self.settle();
    }

    /// Adds the DNS lookups `connections {dns}` lists (#651): a lookup the stream has is updated
    /// (its answer came since), a new one is a row. A lookup is its message id, name and type, at
    /// a start within [`DNS_SAME_LOOKUP_MS`] of the row's (ids repeat over time; a lookup whose
    /// query the log lost starts at its answer instead), so two lookups in one millisecond stay two.
    pub fn merge_dns(&mut self, lookups: &[DnsLookup]) {
        if lookups.is_empty() {
            return;
        }
        self.rev += 1;
        let mut have: std::collections::HashMap<(Option<u16>, String, String), Vec<usize>> = std::collections::HashMap::new();
        for (i, r) in self.rows.iter().enumerate().filter(|(_, r)| r.source == Source::Dns) {
            have.entry((r.dns_id, r.host.clone(), r.method.clone())).or_default().push(i);
        }
        for l in lookups {
            let Some(started_ms) = l.asked.or(l.answered) else { continue };
            let mut answers: Vec<String> = l.cnames.iter().map(|c| format!("{c} →")).collect();
            answers.push(l.addresses.join(", "));
            let path = l.answered.map(|_| answers.join(" ").trim().to_owned()).filter(|p| !p.is_empty());
            let (outcome, error) = match (l.answered, l.rcode.as_deref()) {
                (None, _) => (Outcome::Open, None),
                (Some(_), Some("NOERROR") | None) => (Outcome::Ok, None),
                (Some(_), Some(code)) => (Outcome::Failed, Some(code.to_owned())),
            };
            let state = l.rcode.clone().unwrap_or_else(|| "waiting".to_owned());
            let duration_ms = l.asked.zip(l.answered).map(|(a, b)| b.saturating_sub(a));
            let key = (l.id, l.name.clone(), l.kind.clone());
            let same = have.get(&key).and_then(|rows| {
                rows.iter().copied().find(|&i| {
                    let r = &self.rows[i];
                    // Without an id (an older API), only the same start is the same lookup.
                    let window = if l.id.is_some() { DNS_SAME_LOOKUP_MS } else { 0 };
                    r.started_ms.abs_diff(started_ms) <= window
                })
            });
            if let Some(i) = same {
                let r = &mut self.rows[i];
                (r.path, r.outcome, r.error, r.state, r.duration_ms) = (path, outcome, error, state, duration_ms);
                continue;
            }
            let id = self.next();
            have.entry(key).or_default().push(self.rows.len());
            self.rows.push(Request {
                id,
                dns_id: l.id,
                source: Source::Dns,
                category: Category::Dns,
                started_ms,
                opened_ms: None,
                whole_seconds: false,
                app: None,
                pid: None,
                method: l.kind.clone(),
                protocol: "DNS".to_owned(),
                host: l.name.clone(),
                port: None,
                path,
                status: None,
                full_url: None,
                request_headers: Vec::new(),
                response_headers: Vec::new(),
                content_type: None,
                ttfb_ms: None,
                inspect: None,
                inspect_note: None,
                mocked: None,
                request_body: None,
                response_body: None,
                bodies: Bodies::None,
                outcome,
                state,
                sent: None,
                received: None,
                duration_ms,
                approximate: false,
                error,
                local: None,
                remote: None,
                flow_key: None,
                last_seen_ms: started_ms,
            });
        }
        self.settle();
    }

    /// Oldest first, at most [`MAX_ROWS`]. What the first listing brings isn't new.
    fn settle(&mut self) {
        self.rev += 1;
        if !self.primed {
            self.primed = true;
            for c in Category::ALL {
                self.mark_seen(c);
            }
        }
        self.rows.sort_by_key(|r| (r.started_ms, r.id));
        if self.rows.len() > MAX_ROWS {
            let drop = self.rows.len() - MAX_ROWS;
            self.rows.drain(..drop);
        }
        if self.selected.is_some_and(|id| !self.rows.iter().any(|r| r.id == id)) {
            self.selected = None;
        }
        if self.menu.as_ref().is_some_and(|m| !self.rows.iter().any(|r| r.id == m.target)) {
            self.menu = None;
        }
    }

    /// How many rows each category has.
    pub fn counts(&self) -> Vec<(Category, usize)> {
        Category::ALL.into_iter().map(|c| (c, self.rows.iter().filter(|r| r.category == c).count())).collect()
    }

    /// The rows the filter and the search leave, oldest first.
    pub fn shown(&self) -> Vec<&Request> {
        self.shown_rows().iter().map(|&i| &self.rows[i]).collect()
    }

    /// [`Stream::shown`] as indexes into `rows`, worked out once per change of the rows, the
    /// filter or the search rather than per row or per commit.
    pub fn shown_rows(&self) -> Rc<Vec<usize>> {
        let mut cache = self.shown_cache.borrow_mut();
        if let Some(c) = cache.as_ref()
            && c.rev == self.rev
            && c.filter == self.filter
            && c.search == self.search.text
        {
            return c.rows.clone();
        }
        let terms: Vec<String> = self.search.text.split_whitespace().map(str::to_lowercase).collect();
        let rows: Rc<Vec<usize>> = Rc::new(
            self.rows
                .iter()
                .enumerate()
                .filter(|(_, r)| self.filter.is_none_or(|c| r.category == c) && r.matches(&terms))
                .map(|(i, _)| i)
                .collect(),
        );
        *cache = Some(ShownCache { rev: self.rev, filter: self.filter, search: self.search.text.clone(), rows: rows.clone() });
        rows
    }

    /// The `i`th row [`Stream::shown_rows`] lists.
    fn row_at(&self, i: usize) -> &Request {
        &self.rows[self.shown_rows()[i]]
    }

    /// A value that changes whenever [`Stream::shown_rows`] might: the table's list version.
    fn shown_version(&self) -> (u64, Option<Category>, String) {
        (self.rev, self.filter, self.search.text.clone())
    }

    pub fn selection(&self) -> Option<&Request> {
        self.selected.and_then(|id| self.rows.iter().find(|r| r.id == id))
    }

    /// A row's press: selects it, or clears the selection when it's the one selected. A
    /// decrypted request's bodies load then ([`Stream::take_body_request`]).
    pub fn select(&mut self, id: u64) {
        self.selected = if self.selected == Some(id) { None } else { Some(id) };
        self.pixels.clear();
        let Some(r) = self.selected.and_then(|id| self.rows.iter_mut().find(|r| r.id == id)) else { return };
        if r.bodies == Bodies::Unloaded
            && let Some(seq) = r.seq()
        {
            r.bodies = Bodies::Loading;
            self.want_bodies = Some(seq);
        } else if r.bodies == Bodies::Loaded {
            let (id, req, resp) = (r.id, r.request_body.clone(), r.response_body.clone());
            self.decode_images(id, req.as_ref(), resp.as_ref());
        }
    }

    /// Wakes the window when an image body finishes decoding.
    pub fn connect_images(&mut self, waker: rune::Waker) {
        self.images = Some(ImageCache::new(waker));
    }

    /// Run on row `id`: asks the next poll to send its captured request again
    /// ([`Stream::take_replay_request`]); a row that can't be (a tunnel, a socket) is left alone.
    pub fn run(&mut self, id: u64) {
        let Some(seq) = self.rows.iter().find(|r| r.id == id).and_then(|r| replayable(r).ok()) else { return };
        if self.replay.as_ref().is_some_and(|r| r.id == id && r.state == ReplayState::Running) {
            return;
        }
        self.replay = Some(Replay { id, seq, state: ReplayState::Running });
        self.want_replay = Some(seq);
        self.rev += 1;
    }

    /// The flow the window should send again now (`network_replay {flow}`), once.
    pub fn take_replay_request(&mut self) -> Option<u64> {
        self.want_replay.take()
    }

    /// `network_replay`'s answer for flow `seq`, shown under the row it was run from.
    pub fn attach_replay(&mut self, seq: u64, result: Result<Value, String>) {
        let Some(r) = self.replay.as_mut().filter(|r| r.seq == seq) else { return };
        r.state = match result {
            Ok(v) => ReplayState::Done(v),
            Err(e) => ReplayState::Failed(e),
        };
        self.rev += 1;
    }

    /// The flow whose bodies the window should ask for now (`network_flows {seq}`), once.
    pub fn take_body_request(&mut self) -> Option<u64> {
        self.want_bodies.take()
    }

    /// The answer to a body request: the flow with its bodies, or why there is none.
    pub fn attach_bodies(&mut self, seq: u64, flow: Result<Option<&Flow>, String>) {
        let Some(r) = self.rows.iter_mut().find(|r| r.seq() == Some(seq)) else { return };
        match flow {
            Ok(Some(f)) => {
                r.request_body = f.request_body.clone();
                r.response_body = f.response_body.clone();
                r.bodies = Bodies::Loaded;
            }
            Ok(None) => r.bodies = Bodies::Failed("the proxy's log no longer has this request's bodies".into()),
            Err(e) => r.bodies = Bodies::Failed(e),
        }
        let (id, req, resp) = (r.id, r.request_body.clone(), r.response_body.clone());
        self.rev += 1;
        if self.selected == Some(id) {
            self.decode_images(id, req.as_ref(), resp.as_ref());
        }
    }

    /// Starts decoding the selected row's image bodies.
    fn decode_images(&mut self, id: u64, req: Option<&Body>, resp: Option<&Body>) {
        let Some(cache) = &self.images else { return };
        self.pixels.clear();
        for (side, body) in [(true, req), (false, resp)] {
            if let Some(b) = body.filter(|b| is_image(b)) {
                let px = cache.load_mime(b.bytes(), b.content_type.as_deref().unwrap_or("image/png"), 240.0, 2.0).pixels().clone();
                self.pixels.push((id, side, px));
            }
        }
    }

    /// The decoded image of row `id`'s request (`true`) or response body.
    fn image(&self, id: u64, request: bool) -> Option<&Pixels> {
        self.pixels.iter().find(|(i, side, _)| *i == id && *side == request).map(|(_, _, p)| p)
    }

    /// A category tab's press: shows only it (or everything), and marks its rows seen.
    pub fn set_filter(&mut self, filter: Option<Category>) {
        if let Some(c) = self.filter {
            self.mark_seen(c);
        }
        self.filter = filter;
        if let Some(c) = filter {
            self.mark_seen(c);
        }
    }

    fn mark_seen(&mut self, c: Category) {
        let n = self.newest(c);
        match self.seen.iter_mut().find(|(k, _)| *k == c) {
            Some((_, seen)) => *seen = n,
            None => self.seen.push((c, n)),
        }
    }

    /// Whether `c` has rows since its tab was last looked at (or since the first listing).
    pub fn unseen(&self, c: Category) -> bool {
        if self.filter == Some(c) {
            return false;
        }
        self.newest(c) > self.seen.iter().find(|(k, _)| *k == c).map_or(0, |(_, s)| *s)
    }

    /// The id of `c`'s newest row; ids only grow, so a row arriving as the oldest drain keeps it
    /// ahead of what was seen.
    fn newest(&self, c: Category) -> u64 {
        self.rows.iter().filter(|r| r.category == c).map(|r| r.id).max().unwrap_or(0)
    }
}

// ----- view -------------------------------------------------------------------------------------

/// The columns, with their widths in points: AutoMobile's (time, method, status, host, path,
/// size, duration), then the app and category each row also carries, and the error.
const COLUMNS: [(&str, f32); 10] = [
    ("Time", 92.0),
    ("Method", 76.0),
    ("Status", 62.0),
    ("Host", 160.0),
    ("Path", 110.0),
    ("Size", 120.0),
    ("Duration", 74.0),
    ("App", 130.0),
    ("Category", 70.0),
    ("Error", 180.0),
];
/// The table's width: its columns side by side.
const TABLE_W: f32 = 1074.0;
const TIME: usize = 0;
const METHOD: usize = 1;
const STATUS: usize = 2;
const HOST: usize = 3;
const PATH: usize = 4;
const SIZE: usize = 5;
const DURATION: usize = 6;
const APP: usize = 7;
const ERROR: usize = 9;

/// A narrow pane's table (#803): two lines a row, what a request is (status, method, host,
/// path) over what it took (time, size, duration, app), the last column of each line taking
/// what room is left. Category is the filter tabs' and Error the row's tooltip; the detail has
/// both. `0.0` is that growing column.
const NARROW: [[(usize, f32); 4]; 2] =
    [[(STATUS, 62.0), (METHOD, 76.0), (HOST, 160.0), (PATH, 0.0)], [(TIME, 92.0), (SIZE, 120.0), (DURATION, 74.0), (APP, 0.0)]];
/// The narrow table's least width: its fixed columns and some of each growing one. A pane
/// narrower than this scrolls it sideways.
const NARROW_MIN_W: f32 = 380.0;

/// How the table lays out at a pane's width: every column on one line ([`COLUMNS`]) where they
/// all fit, else two lines a row ([`NARROW`]), so Size, Duration and App stay in view.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Layout {
    Wide,
    Narrow,
}

impl Layout {
    /// The layout for a table `width` points wide.
    pub fn for_width(width: f32) -> Self {
        if width >= TABLE_W { Self::Wide } else { Self::Narrow }
    }

    fn row_h(self) -> f32 {
        match self {
            Self::Wide => ROW_H,
            Self::Narrow => 2.0 * ROW_H,
        }
    }
}

const ROW_H: f32 = 22.0;
const DASH: &str = "—";

/// The request detail's height with room, and the least a short window squeezes it to (a line of
/// its tabs and a line and a half of its body; it scrolls as one): the table above keeps its
/// header and three rows ([`TABLE_MIN_H`]) even at the 560-point minimum window under Windows'
/// 48-point title band.
const DETAIL_H: f32 = 230.0;
const DETAIL_MIN_H: f32 = 60.0;
const TABLE_MIN_H: f32 = 4.0 * ROW_H;

fn green() -> Color {
    tok::accent(4, true)
}

fn yellow() -> Color {
    tok::accent(3, true)
}

fn red() -> Color {
    tok::accent(2, true)
}

/// The color of a row's outcome: an HTTP status by its class (2xx green, 3xx yellow, 4xx and
/// 5xx red, 0 red), else by how it ended.
pub fn outcome_color(r: &Request, t: Theme) -> Color {
    match (r.status, r.outcome) {
        (Some(0), _) => red(),
        (Some(s), _) if (200..300).contains(&s) => green(),
        (Some(s), _) if (300..400).contains(&s) => yellow(),
        (Some(_), _) => red(),
        (None, Outcome::Ok) => green(),
        (None, Outcome::Refused | Outcome::Failed) => red(),
        (None, Outcome::Open | Outcome::Closed) => t.text_secondary,
    }
}

/// One cell: its text, and the tooltip for a "—".
fn cells(r: &Request, utc_offset: i64, android: bool) -> [(String, Option<&'static str>); 10] {
    let gap = |g: Gap| (DASH.to_owned(), Some(g.why(r.source, android)));
    let status = match r.status {
        Some(code) if r.mocked.is_some() => (format!("{code} mock"), Some("Answered or changed by a mock rule")),
        Some(code) => (code.to_string(), None),
        // The proxy says how it ended; a socket says it's open or closed.
        None => (r.outcome.label().to_owned(), Some(Gap::Status.why(r.source, android))),
    };
    let size = match (r.sent, r.received) {
        (None, None) => gap(Gap::Size),
        (up, down) => (format!("↑{} ↓{}", up.map_or(DASH.into(), bytes), down.map_or(DASH.into(), bytes)), None),
    };
    let took = match r.duration_ms {
        Some(ms) if r.approximate => (format!("≈{}", duration(ms)), Some("How long the socket was seen open, to the listing's 2 seconds")),
        Some(ms) if r.opened_ms.is_some() => {
            (duration(ms), Some("From the open time the device reports to the last 2-second listing that had the socket"))
        }
        Some(ms) => (duration(ms), None),
        None => gap(Gap::Duration),
    };
    [
        (clock(r.started_ms, utc_offset, r.whole_seconds), None),
        (r.method.clone(), None),
        status,
        (r.host.clone(), None),
        r.path.clone().map_or_else(|| gap(Gap::Path), |p| (p, None)),
        size,
        took,
        r.app.clone().map_or_else(|| gap(Gap::App), |a| (a, None)),
        (r.category.label().to_owned(), None),
        (r.error.clone().unwrap_or_default(), None),
    ]
}

/// A cell's width: `w` points, or the rest of its line for `0.0` (a narrow table's last column).
fn sized(c: El, w: f32) -> El {
    if w > 0.0 { c.w(w).min_w(w) } else { c.min_w(0.0).grow(1.0).shrink() }
}

fn cell(value: String, w: f32, color: Color, why: Option<&'static str>) -> El {
    let c = sized(text(value).font(type_::MONO_CAPTION).color(color).truncate(), w).pr(8.0);
    match why {
        Some(why) => c.help(why.to_owned()),
        None => c,
    }
}

fn header(layout: Layout, t: Theme) -> El {
    let name = |name: &str, w: f32| sized(text(name.to_owned()).font(type_::SECTION).color(t.text_secondary).truncate(), w).pr(8.0);
    match layout {
        Layout::Wide => {
            let mut r = row().key("requests-header").h(ROW_H).center_y().fill(crate::panes::pane_fill(t)).sticky_top(0.0);
            for (n, w) in COLUMNS {
                r = r.child(name(n, w));
            }
            r
        }
        Layout::Narrow => {
            let mut c = col().key("requests-header").w_full().min_w(NARROW_MIN_W).fill(crate::panes::pane_fill(t)).sticky_top(0.0);
            for line in NARROW {
                let mut r = row().w_full().h(ROW_H).center_y();
                for (i, w) in line {
                    let n = COLUMNS[i].0;
                    r = r.child(name(n, w));
                }
                c = c.child(r);
            }
            c
        }
    }
}

fn table_row<S: Streams>(r: &Request, selected: bool, utc_offset: i64, android: bool, layout: Layout, t: Theme) -> El {
    let color = outcome_color(r, t);
    let id = r.id;
    let mut line = match layout {
        Layout::Wide => row().h(ROW_H).center_y(),
        Layout::Narrow => col().w_full().min_w(NARROW_MIN_W).h(2.0 * ROW_H),
    }
    .key(format!("request-{}", r.id))
    .role("row")
    .label(format!("{} {} {}", r.method, r.url(), r.outcome.label()))
    .checked(selected)
    .radius(radius::SM)
    .hover(t.hover)
    .on_press(move |s: &mut S| s.requests().select(id))
    // Right-click, and Shift+F10 or the Menu key on the focused row (#2021).
    .focusable(true)
    .on_secondary_press(move |s: &mut S, _, _: &mut Tx| open_menu(s.requests(), id));
    if selected {
        line = line.fill(tok::accent(0, true).alpha(0.35));
    }
    let tone = |col_i: usize, why: &Option<&'static str>| match col_i {
        TIME => t.text_secondary,
        STATUS => color,
        ERROR => red(),
        _ if why.is_some() => t.text_secondary,
        _ => t.text,
    };
    let cells = cells(r, utc_offset, android);
    match layout {
        Layout::Wide => {
            for (col_i, ((value, why), (_, w))) in cells.into_iter().zip(COLUMNS).enumerate() {
                line = line.child(cell(value, w, tone(col_i, &why), why));
            }
        }
        Layout::Narrow => {
            for spec in NARROW {
                let mut l = row().w_full().h(ROW_H).center_y();
                for (col_i, w) in spec {
                    let (value, why) = cells[col_i].clone();
                    l = l.child(cell(value, w, tone(col_i, &why), why));
                }
                line = line.child(l);
            }
            if let Some(e) = r.error.as_ref().filter(|e| !e.is_empty()) {
                line = line.help(e.clone());
            }
        }
    }
    line
}

// ----- the row menu -----------------------------------------------------------------------------

/// `r` as a `curl` command that sends it again, safe to paste anywhere: the values of credential
/// headers and of secret query parameters read `[redacted]` ([`sim_netshape::capture`]'s lists, the
/// ones the HAR export uses), and the body isn't included. Framing headers curl sets itself
/// (`:pseudo` headers, `Content-Length`) are left out.
pub fn curl(r: &Request) -> String {
    let quote = |s: &str| format!("'{}'", s.replace('\'', "'\\''"));
    let mut cmd = format!("curl -X {} {}", r.method.to_ascii_uppercase(), quote(&capture::redact_url(&r.url())));
    for (name, value) in capture::redact(&r.request_headers) {
        if name.starts_with(':') || name.eq_ignore_ascii_case("content-length") {
            continue;
        }
        cmd.push_str(&format!(" -H {}", quote(&format!("{name}: {value}"))));
    }
    cmd
}

/// What a request's menu offers: its URL always; the rest need the request captured whole, as Run,
/// Mock and Break in the detail do, and say why when it wasn't.
fn menu_items(r: &Request) -> Vec<Item> {
    let why = replayable(r).err().map(str::to_owned);
    vec![
        Item::new("copy-url", "Copy URL", 'u', &icons::LINK),
        Item::new("copy-curl", "Copy as curl", 'c', &icons::TERMINAL).unless(why.clone()),
        Item::new("break", "Break on this host", 'b', &icons::PAUSE).unless(why.clone()),
        Item::new("mock", "Mock this request", 'm', &icons::PEN).unless(why),
    ]
}

/// Opens the menu on row `id`, under it.
fn open_menu(st: &mut Stream, id: u64) {
    let Some(r) = st.rows.iter().find(|r| r.id == id) else { return };
    st.menu = Some(Open { target: id, anchor: format!("request-{id}"), items: menu_items(r) });
}

fn close<S: Streams>(s: &mut S) {
    s.requests().menu = None;
}

/// Does what item `id` says to the row the menu is on, and closes the menu. Break and Mock open
/// the section's form filled from the request: nothing is saved until its own Save and its
/// confirmation.
fn pick<S: Streams>(s: &mut S, id: &'static str, tx: &mut Tx) {
    let st = s.requests();
    let Some(menu) = st.menu.take() else { return };
    if menu.pickable(id).is_none() {
        return;
    }
    let Some(r) = st.rows.iter().find(|r| r.id == menu.target).cloned() else { return };
    match id {
        "copy-url" => tx.copy(capture::redact_url(&r.url())),
        "copy-curl" => tx.copy(curl(&r)),
        "break" => st.breakpoint_rules.create_for_host(&r),
        "mock" => st.mocks.create(Some(&r)),
        _ => {}
    }
}

/// What the view says above the table: what this platform's rows are.
pub fn coverage(android: bool) -> &'static str {
    if android {
        "Sockets, by app, and requests through the device's proxy. Inspect HTTPS (the Network pane) decrypts them: status, path, headers and bodies."
    } else {
        "Sockets, by process, and requests through the device's proxy. Inspect HTTPS (the Network pane) decrypts them: status, path, headers and bodies."
    }
}

/// Whether a body is an image the view can draw.
fn is_image(b: &Body) -> bool {
    b.content_type.as_deref().is_some_and(|t| t.trim_start().to_ascii_lowercase().starts_with("image/"))
}

/// A body's text as shown: JSON pretty-printed, other text as it is; `None` for binary
/// ([`sim_core::http_body::decode`] says which bodies are text).
pub fn body_text(b: &Body) -> Option<String> {
    let data = sim_core::http_body::decode_body(b.content_type.as_deref(), &b.bytes(), b.truncated)?;
    let json = b.content_type.as_deref().is_some_and(|t| t.to_ascii_lowercase().contains("json"))
        || matches!(data.trim_start().chars().next(), Some('{' | '['));
    if json && let Some(pretty) = pretty_json(&data) {
        return Some(pretty);
    }
    Some(data)
}

/// The most of a body's text laid out at once; the copy button still copies all of it.
const BODY_SHOWN_MAX: usize = 64 * 1024;

/// What a body's tab keeps between builds: its decoded text, or `None` for binary.
type Shown = Option<std::sync::Arc<str>>;

/// A body's identity for [`shown`]: a cheap hash of everything that decides its text.
fn body_key(b: &Body) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (&b.content_type, &b.encoding, b.truncated, b.data.len()).hash(&mut h);
    b.data.hash(&mut h);
    h.finish()
}

thread_local! {
    /// The last bodies decoded (a request's and its response's), newest first, with the number of
    /// decodes made (a test's evidence that a redraw reused one).
    static SHOWN: std::cell::RefCell<(Vec<(u64, Shown)>, usize)> = const { std::cell::RefCell::new((Vec::new(), 0)) };
}

/// [`body_text`] of `b`, kept across view builds: base64 decoding, the charset, the JSON layout
/// and the copy of a megabyte body are done once per body, not once per build (#940).
fn shown(b: &Body) -> Shown {
    let key = body_key(b);
    SHOWN.with(|c| {
        let mut c = c.borrow_mut();
        if let Some(i) = c.0.iter().position(|(k, _)| *k == key) {
            return c.0[i].1.clone();
        }
        let text: Shown = body_text(b).map(Into::into);
        c.1 += 1;
        c.0.insert(0, (key, text.clone()));
        c.0.truncate(4);
        text
    })
}

/// `text` re-indented two spaces a level, its keys in the order the server sent them (a parsed
/// `Value` would sort them); `None` when it isn't JSON.
fn pretty_json(text: &str) -> Option<String> {
    serde_json::from_str::<serde::de::IgnoredAny>(text).ok()?;
    let mut out = String::with_capacity(text.len() * 2);
    let (mut depth, mut in_string, mut escaped) = (0usize, false, false);
    let mut chars = text.trim().chars().peekable();
    let newline = |out: &mut String, depth: usize| {
        out.push('\n');
        out.extend(std::iter::repeat_n("  ", depth));
    };
    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            match (escaped, c) {
                (true, _) => escaped = false,
                (false, '\\') => escaped = true,
                (false, '"') => in_string = false,
                _ => {}
            }
            continue;
        }
        match c {
            '"' => {
                in_string = true;
                out.push(c);
            }
            '{' | '[' => {
                out.push(c);
                // An empty object or array stays on its line.
                while chars.peek().is_some_and(|n| n.is_whitespace()) {
                    chars.next();
                }
                if chars.peek().is_some_and(|&n| n == '}' || n == ']') {
                    out.extend(chars.next());
                } else {
                    depth += 1;
                    newline(&mut out, depth);
                }
            }
            '}' | ']' => {
                depth = depth.saturating_sub(1);
                newline(&mut out, depth);
                out.push(c);
            }
            ',' => {
                out.push(c);
                newline(&mut out, depth);
            }
            ':' => out.push_str(": "),
            c if c.is_whitespace() => {}
            c => out.push(c),
        }
    }
    Some(out)
}

/// What a body is, in one line: its type, size, and what simee did to it.
fn body_summary(b: &Body) -> String {
    let mut parts = vec![b.content_type.clone().unwrap_or_else(|| "no Content-Type".into()), bytes(b.size)];
    if let Some(d) = &b.decoded {
        parts.push(format!("{d} decoded"));
    }
    if b.truncated {
        parts.push(format!("first {} kept", bytes(b.bytes().len() as u64)));
    }
    parts.join(" · ")
}

/// A Headers tab list: each `name: value`, or that none were captured, with why.
fn header_list(key: &str, headers: &[(String, String)], why: &'static str, t: Theme) -> El {
    if headers.is_empty() {
        return note(key, "No headers captured", t).help(why.to_owned());
    }
    let mut c = col().key(key.to_owned()).w_full().gap(1.0);
    for (i, (n, v)) in headers.iter().enumerate() {
        c = c.child(
            row()
                .key(format!("{key}-{i}"))
                .w_full()
                .gap(6.0)
                .child(text(format!("{n}:")).font(type_::MONO_CAPTION).color(t.text_secondary).selectable(true))
                .child(text(v.clone()).font(type_::MONO_CAPTION).color(t.text).selectable(true).grow(1.0).min_w(0.0).wrap()),
        );
    }
    c
}

fn filter_tabs<S: Streams>(st: &Stream, t: Theme) -> El {
    let counts = st.counts();
    let mut bar = row().key("requests-filters").gap(4.0).flex_wrap();
    let counts: Vec<_> = counts.into_iter().filter(|(_, n)| *n > 0).collect();
    let of = counts.len() + 1;
    let tab = |key: String, label: String, on: bool, mark: bool, at: usize| {
        let mut b = row()
            .key(key)
            .role("tab")
            .label(label.clone())
            .position_in_set(at, of)
            .checked(on)
            .h(22.0)
            .px(7.0)
            .gap(4.0)
            .center_y()
            .radius(radius::SM)
            .fill(if on { tok::accent(0, true) } else { t.control_off })
            .child(text(label).font(type_::LABEL).color(t.text));
        if mark {
            b = b.child(el().key("requests-unseen").size(6.0, 6.0).radius(3.0).fill(tok::accent(0, true)));
        }
        b
    };
    bar = bar.child(
        tab("requests-filter-all".into(), format!("All {}", st.rows.len()), st.filter.is_none(), false, 1)
            .on_press(|s: &mut S| s.requests().set_filter(None)),
    );
    for (i, (c, n)) in counts.into_iter().enumerate() {
        bar = bar.child(
            tab(format!("requests-filter-{}", c.id()), format!("{} {n}", c.label()), st.filter == Some(c), st.unseen(c), i + 2)
                .on_press(move |s: &mut S| s.requests().set_filter(Some(c))),
        );
    }
    bar
}

/// Where Export saves a HAR file: `simee-network-<ms>.har` on the Desktop under `home`, or in the
/// temp directory without one.
pub fn har_path(home: Option<std::path::PathBuf>, ms: u64) -> std::path::PathBuf {
    let dir = home.map(|h| h.join("Desktop")).filter(|d| d.is_dir()).unwrap_or_else(std::env::temp_dir);
    dir.join(format!("simee-network-{ms}.har"))
}

/// The status line after an export: where the file went, how many requests it holds, and what it
/// is missing (`network_har`'s `note`: flows the log had already dropped, bodies left out).
pub fn har_saved(v: &Value) -> String {
    let n = v["entries"].as_u64().unwrap_or(0);
    let mut line = format!("HAR saved to {}: {n} request{}", v["path"].as_str().unwrap_or("?"), if n == 1 { "" } else { "s" });
    if let Some(note) = v["note"].as_str() {
        line.push_str(". ");
        line.push_str(note);
    }
    line
}

/// The Export button: the proxied requests as a HAR file (`network_har`, #710), without bodies or
/// credentials, which stay in memory unless asked for from the API.
/// The Mocks toggle beside the search: the section of mock rules under the toolbar, with how
/// many there are in its tooltip.
fn mocks_button<S: Streams>(st: &Stream, t: Theme) -> El {
    let n = st.mocks.rules.len();
    let help = match n {
        0 => "Mock rules: list, add, edit and remove the rules that answer the device's requests".to_owned(),
        n => format!("Mock rules ({n}): list, add, edit and remove the rules that answer the device's requests"),
    };
    crate::view::toggle_button("requests-mocks", &icons::PEN, "Mock rules", st.mocks.open, None, t)
        .help(help)
        .h(24.0)
        .on_press(|s: &mut S| s.requests().mocks.toggle())
}

fn export_button<S: Streams>(t: Theme) -> El {
    crate::debug::icon_button("requests-export", &icons::EXPORT, "Export HAR", false, t, act::<S>(DebugAction::ExportHar)).help(
        "Save the proxied requests to a HAR file on the Desktop, which a browser's network panel opens. Credential headers read \
         [redacted] and bodies are left out. The API's `network_har` with bodies: true or reveal: true writes them, but only the \
         process that holds the proxy (this window) can answer it: send it to the window's socket, `$TMPDIR/simee-desktop.sock` \
         (`/tmp/simee-desktop-<hash>.sock` when that path is too long; or `$SIMEE_SOCKET`)"
            .to_owned(),
    )
}

fn note(key: &str, line: &str, t: Theme) -> El {
    text(line.to_owned()).key(key.to_owned()).font(type_::BODY).color(t.text_secondary).wrap()
}

/// The Network requests view: the search, the category tabs, the table (scrolling both ways, its
/// header kept on top, following new rows at the bottom) and, under it, the selected row's
/// detail or the hint to select one. `android` picks the words for what that platform can't see;
/// `width`, the pane's, picks the table's [`Layout`].
pub fn view<S: Streams>(st: &Stream, android: bool, width: f32, t: Theme) -> El {
    let layout = Layout::for_width(width);
    let search = rune::text_input(&st.search, type_::BODY)
        .key("requests-search")
        .label("Search requests")
        .single_line()
        .placeholder("Search host, app, method or status", t.text_secondary)
        .color(t.text)
        .px(8.0)
        .py(4.0)
        .radius(radius::SM)
        .fill(t.control_off)
        .on_edit(|s: &mut S| &mut s.requests().search);
    let mut c = col()
        .key("requests")
        .w_full()
        .h_full()
        .gap(6.0)
        .child(note("requests-coverage", coverage(android), t).font(type_::LABEL))
        .child(
            row()
                .key("requests-search-row")
                .w_full()
                .gap(4.0)
                .center_y()
                .child(search.grow(1.0).min_w(0.0))
                .child(mocks_button::<S>(st, t))
                .child(crate::breakpoint_rules::toggle_button::<S>(&st.breakpoint_rules, t)),
        )
        .child(
            row()
                .key("requests-toolbar")
                .w_full()
                .gap(4.0)
                .child(filter_tabs::<S>(st, t).grow(1.0).min_w(0.0))
                .child(export_button::<S>(t)),
        );
    if st.mocks.open {
        c = c.child(crate::mocks::view::<S>(&st.mocks, t));
    }
    if st.breakpoint_rules.open {
        c = c.child(crate::breakpoint_rules::view::<S>(&st.breakpoint_rules, t));
    }
    if st.paused.shown() {
        c = c.child(crate::breakpoints::view::<S>(&st.paused, t));
    }
    c = c.children(st.menu.as_ref().map(|m| {
        row_menu::card_for::<S>("requests-row-menu", "Actions for this request".into(), &m.anchor, &m.items, t, pick::<S>, close::<S>)
    }));
    if let Some(e) = &st.error {
        return c.child(
            col()
                .key("requests-error")
                .w_full()
                .gap(8.0)
                .padding(8.0)
                .child(text(format!("Couldn't read the device's network: {e}")).font(type_::BODY).color(red()).wrap())
                .child(
                    crate::debug::icon_button("requests-retry", &icons::REFRESH, "Retry", true, t, act::<S>(DebugAction::Reload))
                        .self_start(),
                ),
        );
    }
    if st.rows.is_empty() {
        return c.child(col().key("requests-empty").w_full().padding(8.0).gap(6.0).child(note(
            "requests-empty-note",
            "No network activity captured on this device",
            t,
        )));
    }
    // Only the rows in (or near) the viewport are built, however many the stream holds.
    let count = st.shown_rows().len();
    let (selected, utc_offset) = (st.selected, st.utc_offset);
    let table = col().key("requests-table");
    let mut table = match layout {
        Layout::Wide => table,
        Layout::Narrow => table.w_full(),
    }
    .child(header(layout, t));
    if count == 0 {
        table = table.child(note("requests-no-match", "No requests match", t).pt(6.0));
    } else {
        let rows = match layout {
            Layout::Wide => col().w(TABLE_W),
            Layout::Narrow => col().w_full().min_w(NARROW_MIN_W),
        };
        table = table.child(
            rows.key("requests-rows")
                .growth(GrowthSpec::default())
                .virtual_rows(
                    count,
                    layout.row_h(),
                    |s: &S, i| Cow::Owned(format!("request-{}", s.stream().row_at(i).id)),
                    move |s: &S, i| {
                        let r = s.stream().row_at(i);
                        table_row::<S>(r, selected == Some(r.id), utc_offset, android, layout, t)
                    },
                )
                .virtual_rows_version(st.shown_version()),
        );
    }
    c = c.child(
        col()
            .key("requests-scroll")
            .w_full()
            .grow(1.0)
            .min_h(TABLE_MIN_H)
            .child(table)
            .scroll(ScrollSpec { stick_bottom: true })
            .scroll_xy(),
    );
    let below = match st.selection() {
        Some(r) => {
            let replay = st.replay.as_ref().filter(|x| x.id == r.id).map(|x| &x.state);
            detail::<S>(r, st.detail, st.utc_offset, android, [st.image(r.id, true), st.image(r.id, false)], replay, st.detail_fit, t)
        }
        None => note("requests-hint", "Select a request to inspect headers and timing", t).font(type_::LABEL),
    };
    c.child(el().w_full().h(1.0).fill(t.separator)).child(below)
}

/// One `label: value` line of the detail, the value "—" with its reason where simee has none.
fn field(key: &str, label: &str, value: Option<String>, why: &'static str, t: Theme) -> El {
    let (value, tone, help) = match value {
        Some(v) if !v.is_empty() => (v, t.text, None),
        _ => (DASH.to_owned(), t.text_secondary, Some(why)),
    };
    // A long URL or host has no spaces to break at: it breaks inside the word rather than run
    // past the sidebar's edge.
    let v = text(value)
        .key(format!("detail-{key}"))
        .font(type_::MONO_CAPTION)
        .color(tone)
        .selectable(true)
        .grow(1.0)
        .min_w(0.0)
        .shrink()
        .wrap_anywhere();
    row().w_full().gap(8.0).child(text(label.to_owned()).font(type_::LABEL).color(t.text_secondary).w(110.0).min_w(110.0)).child(match help
    {
        Some(h) => v.help(h.to_owned()),
        None => v,
    })
}

/// A body tab's contents under its title: the body (an image drawn, JSON pretty-printed, text,
/// or what binary it is), loading, none, or why none was captured.
fn body_view<S: Streams>(
    c: El,
    r: &Request,
    body: Option<&Body>,
    size: Option<u64>,
    image: Option<&Pixels>,
    why: &'static str,
    t: Theme,
) -> El {
    let Some(b) = body else {
        let line = match &r.bodies {
            Bodies::Loading | Bodies::Unloaded => "Loading the body…".to_owned(),
            Bodies::Failed(e) => format!("Couldn't load the body: {e}"),
            Bodies::Loaded | Bodies::None if r.inspect.as_deref().is_some_and(|i| i == "decrypted" || i == "plain") => "No body".to_owned(),
            _ => format!("No body captured{}", size.map_or_else(String::new, |n| format!(" ({} moved)", bytes(n)))),
        };
        let mut c = c.child(note("detail-body", &line, t).help(why.to_owned()));
        if r.inspect.as_deref().is_none_or(|i| i == "pinned" || i == "passthrough") {
            c = c.child(note("detail-body-why", why, t).font(type_::LABEL));
        }
        return c;
    };
    let c = c.child(note("detail-body-summary", &body_summary(b), t).font(type_::LABEL));
    if let Some(px) = image.filter(|_| is_image(b)) {
        return c.child(el().key("detail-body-image").w_full().h(160.0).pixels_fit(px, SurfaceFit::Fit));
    }
    match shown(b) {
        Some(all) => {
            let (head, cut) = sim_core::http_body::cap(&all, BODY_SHOWN_MAX);
            let copied = std::sync::Arc::clone(&all);
            let copy = row()
                .key("detail-body-copy")
                .role("button")
                .label("Copy the body")
                .help("Copy the body to the clipboard".to_owned())
                .size(24.0, 24.0)
                .center()
                .radius(radius::SM)
                .fill(t.control_off)
                .hover(t.hover)
                .on_press(move |_: &mut S, tx: &mut Tx| tx.copy(copied.to_string()))
                .child(icon(&icons::COPY, 14.0).color(t.text));
            let mut c = c.child(row().w_full().gap(8.0).child(copy));
            if cut {
                let note_ = format!("Showing the first {} of {}; copy takes all of it", bytes(head.len() as u64), bytes(all.len() as u64));
                c = c.child(note("detail-body-capped", &note_, t).font(type_::LABEL));
            }
            c.child(text(head.to_owned()).key("detail-body").font(type_::MONO_CAPTION).color(t.text).selectable(true).w_full().wrap())
        }
        None => c.child(note("detail-body", &format!("{} of binary data", bytes(b.bytes().len() as u64)), t)),
    }
}

#[allow(clippy::too_many_arguments)]
fn detail<S: Streams>(
    r: &Request,
    tab: Detail,
    utc_offset: i64,
    android: bool,
    images: [Option<&Pixels>; 2],
    replay: Option<&ReplayState>,
    fit: (f32, f32),
    t: Theme,
) -> El {
    // The tabs wrap onto a second line rather than run past the sidebar's edge at its narrowest
    // (#662: 280 points in a 1000-point window); Run and Close keep their place at the end.
    let mut list =
        row().key("detail-tablist").role("tablist").label("Request detail").focus_group().grow(1.0).min_w(0.0).gap(4.0).flex_wrap();
    for (i, d) in Detail::ALL.into_iter().enumerate() {
        let on = d == tab;
        list = list.child(
            row()
                .key(format!("detail-tab-{}", d.id()))
                .role("tab")
                .label(d.label())
                .position_in_set(i + 1, Detail::ALL.len())
                .focus_selected(on)
                .h(24.0)
                .px(8.0)
                .center_y()
                .radius(radius::SM)
                .fill(if on { tok::accent(0, true) } else { t.control_off })
                .on_press(move |s: &mut S| s.requests().detail = d)
                .child(text(d.label()).font(type_::LABEL).color(t.text)),
        );
    }
    let running = replay == Some(&ReplayState::Running);
    let run = match replayable(r) {
        Ok(_) => {
            let id = r.id;
            let safe = safe_to_repeat(&r.method);
            let help = match (running, safe) {
                (true, _) => "Sending it again…".to_owned(),
                (false, true) => "Send this request again through the device's proxy, shaped as it was".to_owned(),
                (false, false) => {
                    format!("Send this {} again through the device's proxy: asks first, as the server may act on it twice", r.method)
                }
            };
            let ask = (!safe).then(|| replay_tool(r));
            crate::view::toggle_button("detail-run", &icons::PLAY, "Run (replay)", running, None, t).help(help).on_press(
                move |s: &mut S| match &ask {
                    Some(tool) => s.ask_first(tool.clone()),
                    None => s.requests().run(id),
                },
            )
        }
        Err(why) => crate::view::toggle_button("detail-run", &icons::PLAY, "Run (replay)", false, Some(why), t),
    };
    let mock = match replayable(r) {
        Ok(_) => {
            let id = r.id;
            crate::view::toggle_button("detail-mock", &icons::PEN, "Mock", false, None, t)
                .help("Make a mock rule that answers requests like this one with this response: status, headers, body and delay".to_owned())
                .on_press(move |s: &mut S| {
                    let st = s.requests();
                    let row = st.rows.iter().find(|r| r.id == id).cloned();
                    st.mocks.create(row.as_ref());
                })
        }
        Err(why) => crate::view::toggle_button("detail-mock", &icons::PEN, "Mock", false, Some(why), t),
    };
    // A breakpoint matching this request (#1866), for what the proxy can hold: what it decrypts or watches.
    let brk = match replayable(r) {
        Ok(_) => {
            let id = r.id;
            crate::view::toggle_button("detail-break", &icons::PAUSE, "Break", false, None, t)
                .help(
                    "Make a breakpoint that holds requests like this one (its method, host and path) for you to edit or let go".to_owned(),
                )
                .on_press(move |s: &mut S| {
                    let st = s.requests();
                    let row = st.rows.iter().find(|r| r.id == id).cloned();
                    st.breakpoint_rules.create(row.as_ref());
                })
        }
        Err(why) => crate::view::toggle_button("detail-break", &icons::PAUSE, "Break", false, Some(why), t),
    };
    let tabs = row()
        .key("detail-tabs")
        .w_full()
        .gap(4.0)
        .on_layout(|s: &mut S, r: [f32; 4]| s.requests().detail_fit.1 = r[3])
        .child(list)
        .child(run)
        .child(mock)
        .child(brk)
        .child(
            row()
                .key("detail-close")
                .role("button")
                .label("Close the detail")
                .size(24.0, 24.0)
                .center()
                .radius(radius::SM)
                .hover(t.hover)
                .on_press(|s: &mut S| s.requests().selected = None)
                .child(icon(&icons::CLOSE, 12.0).color(t.text_secondary)),
        );
    let why = |g: Gap| g.why(r.source, android);
    let body = match tab {
        Detail::Overview => {
            let status = r.status.map(|s| s.to_string());
            let took = r.duration_ms.map(|ms| if r.approximate { format!("≈{} (seen open)", duration(ms)) } else { duration(ms) });
            col()
                .w_full()
                .gap(3.0)
                .child(field("method", "Method", Some(r.method.clone()), "", t))
                .child(field("status", "Status", status, why(Gap::Status), t))
                .child(field("outcome", "Outcome", Some(r.outcome.label().to_owned()), "", t))
                .child(field("mocked", "Mocked by", r.mocked.as_ref().map(|id| format!("rule {id}")), "No mock rule decided it", t))
                .child(field("url", "URL", Some(r.url()), "", t))
                .child(field("host", "Host", Some(r.host.clone()), "", t))
                .child(field("path", "Path", r.path.clone(), why(Gap::Path), t))
                .child(field("started", "Started", Some(clock(r.started_ms, utc_offset, r.whole_seconds)), "", t))
                .child(field("duration", "Duration", took, why(Gap::Duration), t))
                .child(field("error", "Error", r.error.clone(), "No error", t))
                .child(field("request-size", "Request size", r.sent.map(bytes), why(Gap::Size), t))
                .child(field("response-size", "Response size", r.received.map(bytes), why(Gap::Size), t))
                .child(field("app", "App", r.app.clone(), why(Gap::App), t))
                .child(field("pid", "Process id", r.pid.map(|p| p.to_string()), why(Gap::App), t))
                .child(match r.inspect.as_deref() {
                    Some("decrypted" | "plain") => field("protocol", "Protocol", Some(r.protocol.clone()), "", t),
                    _ => field("protocol", "Protocol", Some(format!("{} · HTTP version not captured", r.protocol)), why(Gap::Protocol), t),
                })
                .child(field("content-type", "Content type", r.content_type.clone(), why(Gap::Headers), t))
                .child(field("ttfb", "First byte", r.ttfb_ms.map(duration), why(Gap::Status), t))
                .child(field(
                    "inspect",
                    "Inspection",
                    r.inspect.clone().map(|i| match &r.inspect_note {
                        Some(n) => format!("{i} · {n}"),
                        None => i,
                    }),
                    "Off: Inspect HTTPS at the top of the Network pane decrypts the device's HTTPS",
                    t,
                ))
                .child(field("category", "Category", Some(r.category.label().to_owned()), "", t))
                .child(field("state", "State", Some(r.state.clone()), "No state", t))
                .child(field("local", "Local", r.local.clone(), "The proxy doesn't see the device's end", t))
                .child(field("remote", "Remote", r.remote.clone(), "", t))
                .child(field("source", "From", Some(format!("simee {}", r.source.method().replace('_', "-"))), "", t))
        }
        Detail::Headers => {
            let mut c = col()
                .w_full()
                .gap(4.0)
                .child(text("REQUEST HEADERS").font(type_::SECTION).color(t.text_secondary))
                .child(header_list("detail-request-headers", &r.request_headers, why(Gap::Headers), t))
                .child(text("RESPONSE HEADERS").font(type_::SECTION).color(t.text_secondary).pt(4.0))
                .child(header_list("detail-response-headers", &r.response_headers, why(Gap::Headers), t));
            if r.request_headers.is_empty() && r.response_headers.is_empty() {
                c = c.child(note("detail-headers-why", why(Gap::Headers), t).font(type_::LABEL));
            }
            c
        }
        Detail::Request | Detail::Response => {
            let request = tab == Detail::Request;
            let (title, size, kept) =
                if request { ("REQUEST BODY", r.sent, &r.request_body) } else { ("RESPONSE BODY", r.received, &r.response_body) };
            let c = col().w_full().gap(4.0).child(text(title).font(type_::SECTION).color(t.text_secondary));
            body_view::<S>(c, r, kept.as_ref(), size, images[usize::from(!request)], why(Gap::Body), t)
        }
    };
    let body = match replay {
        Some(state) => col().w_full().gap(6.0).child(replay_view(state, t)).child(body),
        None => body,
    };
    // Pinned tabs taller than half the detail would leave the body at most the other half, and at
    // the 60-point minimum a wrapped pair covers it at every offset (#2055): then they scroll away
    // with the body. Until a layout reports, pin.
    let pinned = fit.0 <= 0.0 || fit.1 * 2.0 <= fit.0;
    // One scroll, its tabs pinned at its top: at the narrowest sidebar the tabs wrap taller than
    // a short window leaves the detail, and a body scrolled on its own under them would get no
    // height at all.
    col()
        .key("request-detail")
        .w_full()
        .h(DETAIL_H)
        .shrink()
        .min_h(DETAIL_MIN_H)
        .gap(6.0)
        .child(if pinned { tabs.sticky_top(0.0) } else { tabs }.fill(crate::panes::pane_fill(t)))
        .child(body)
        .on_layout(|s: &mut S, r: [f32; 4]| s.requests().detail_fit.0 = r[3])
        .scroll(ScrollSpec { stick_bottom: false })
}

/// The Replay Result above the original's detail: the replay's status, duration, error, response
/// headers and body (`network_replay`'s answer), or that it is running or couldn't be sent.
fn replay_view(state: &ReplayState, t: Theme) -> El {
    let c = col()
        .key("detail-replay")
        .w_full()
        .gap(3.0)
        .padding(6.0)
        .radius(radius::SM)
        .fill(t.control_off)
        .child(text("REPLAY RESULT").font(type_::SECTION).color(t.text_secondary));
    let v = match state {
        ReplayState::Running => return c.child(note("detail-replay-running", "Sending it again through the device's proxy…", t)),
        ReplayState::Failed(e) => {
            return c.child(text(format!("Couldn't replay: {e}")).key("detail-replay-error").font(type_::BODY).color(red()).wrap());
        }
        ReplayState::Done(v) => v,
    };
    let status = v["status"].as_u64().map(|s| match v["status_text"].as_str().filter(|t| !t.is_empty()) {
        Some(text_) => format!("{s} {text_}"),
        None => s.to_string(),
    });
    let headers: Vec<(String, String)> = serde_json::from_value(v["response_headers"].clone()).unwrap_or_default();
    let body: Option<Body> = serde_json::from_value(v["response_body"].clone()).ok();
    let mut c = c
        .child(field("replay-status", "Status", status, "No response", t))
        .child(field("replay-duration", "Duration", v["millis"].as_u64().map(duration), "", t))
        .child(field("replay-ttfb", "First byte", v["ttfb_ms"].as_u64().map(duration), "No response", t))
        .child(field("replay-error", "Error", v["error"].as_str().map(str::to_owned), "No error", t))
        .child(text("RESPONSE HEADERS").font(type_::SECTION).color(t.text_secondary).pt(4.0))
        .child(header_list("detail-replay-headers", &headers, "The replay got no response", t))
        .child(text("RESPONSE BODY").font(type_::SECTION).color(t.text_secondary).pt(4.0));
    c = match body {
        Some(b) => {
            let c = c.child(note("detail-replay-body-summary", &body_summary(&b), t).font(type_::LABEL));
            match body_text(&b) {
                Some(text_) => {
                    c.child(text(text_).key("detail-replay-body").font(type_::MONO_CAPTION).color(t.text).selectable(true).w_full().wrap())
                }
                None => c.child(note("detail-replay-body", &format!("{} of binary data", bytes(b.bytes().len() as u64)), t)),
            }
        }
        None => c.child(note("detail-replay-body", "No body", t)),
    };
    c
}

// ----- scenes -----------------------------------------------------------------------------------

/// A made-up stream with every category: proxied HTTP and HTTPS (one refused, one failed),
/// sockets open and closed, a DNS lookup and a UDP socket, as of 2026-11-22 10:41:07 UTC.
pub fn demo(st: &mut Stream, android: bool) {
    const T0: u64 = 1_795_430_467_000;
    st.clear();
    st.utc_offset = 0;
    let flow = |s: u64, method: &str, host: &str, port: u16, outcome: &str, up: u64, down: u64, millis: u64| Flow {
        started: T0 / 1000 + s,
        started_ms: (T0 / 1000 + s) * 1000,
        seq: s + 1,
        method: method.into(),
        host: host.into(),
        port,
        outcome: outcome.into(),
        bytes_up: up,
        bytes_down: down,
        millis,
        ..Flow::default()
    };
    // Requests HTTPS inspection decrypted (#182): the same on both platforms.
    let decrypted = |f: Flow, path: &str, status: u16, protocol: &str, content_type: &str, req: u64, resp: u64| Flow {
        scheme: Some("https".into()),
        url: Some(format!("https://{}{path}", f.host)),
        path: Some(path.into()),
        status: Some(status),
        protocol: Some(protocol.into()),
        request_headers: vec![("accept".into(), "application/json".into()), ("user-agent".into(), "Playground/1.0".into())],
        response_headers: vec![("content-type".into(), content_type.into()), ("cache-control".into(), "no-store".into())],
        content_type: Some(content_type.into()),
        request_body_size: Some(req),
        response_body_size: Some(resp),
        ttfb_ms: Some(f.millis / 2),
        inspect: Some("decrypted".into()),
        ..f
    };
    let pinned = Flow {
        inspect: Some("pinned".into()),
        inspect_note: Some("the TLS handshake with the app failed: later tunnels to pinned.example.com pass through undecrypted".into()),
        ..flow(7, "CONNECT", "pinned.example.com", 443, "failed: the app refused simee's certificate", 517, 0, 41)
    };
    st.merge_flows(&[
        Flow { pid: Some(980), process: Some("Playground".into()), ..flow(0, "CONNECT", "api.example.com", 443, "ok", 2_400, 48_200, 312) },
        Flow { pid: Some(980), process: Some("Playground".into()), ..flow(1, "GET", "images.example.com", 80, "ok", 410, 182_000, 840) },
        flow(3, "CONNECT", "telemetry.example.net", 443, "refused", 0, 0, 0),
        flow(4, "CONNECT", "cdn.example.org", 443, "failed: connection reset by peer", 512, 0, 1_204),
        decrypted(
            flow(5, "GET", "api.example.com", 443, "ok", 620, 9_800, 188),
            "/v1/feed?page=2",
            200,
            "h2",
            "application/json",
            0,
            9_412,
        ),
        decrypted(
            flow(6, "POST", "api.example.com", 443, "ok", 1_310, 260, 96),
            "/v1/events",
            422,
            "http/1.1",
            "application/json",
            812,
            74,
        ),
        pinned,
    ]);
    let sock = |pid: i32, process: &str, protocol: &str, local: &str, remote: &str, state: &str| Connection {
        pid,
        process: process.into(),
        protocol: protocol.into(),
        local: local.into(),
        remote: remote.into(),
        state: state.into(),
        ..Default::default()
    };
    let app = if android { "com.example.playground" } else { "Playground" };
    let mut first = [
        sock(980, app, "TCP", "10.0.2.15:51000", "17.253.4.125:443", "ESTABLISHED"),
        sock(412, if android { "netd" } else { "mDNSResponder" }, "UDP", "10.0.2.15:61000", "10.0.2.3:53", ""),
        sock(980, app, "TCP", "10.0.2.15:51002", "142.250.72.14:443", "ESTABLISHED"),
        sock(1, "launchd", "TCP", "*:8080", "", "LISTEN"),
    ];
    // The TCP sockets carry the bytes the device counted; UDP has none.
    (first[0].bytes_in, first[0].bytes_out) = (Some(18_400), Some(2_100));
    (first[2].bytes_in, first[2].bytes_out) = (Some(412_000), Some(9_800));
    st.merge_sockets(&first, T0 + 500);
    st.merge_sockets(&first[..3], T0 + 2_500);
    // The DNS socket closes; a new UDP one opens, and the first TCP socket has moved more.
    let grown = Connection { bytes_in: Some(52_600), bytes_out: Some(3_300), ..first[0].clone() };
    st.merge_sockets(&[grown, first[2].clone(), sock(980, app, "UDP", "10.0.2.15:62000", "17.57.146.10:4500", "")], T0 + 4_600);
}

// ----- headless scenes ---------------------------------------------------------------------------

/// The Network pane's headless scenes (`--scene`, #1765), sorted by name.
pub static SCENES: &[crate::Scene] = &[
    ("network", network_scene),
    ("network-android", network_android_scene),
    ("network-inspected", network_inspected_scene),
    ("network-light", network_light_scene),
    ("network-mocks", network_mocks_scene),
    ("network-paused", network_paused_scene),
    ("network-paused-light", network_paused_light_scene),
    ("network-replay", network_replay_scene),
    ("network-replay-confirm", network_replay_confirm_scene),
    ("network-row-menu", network_row_menu_scene),
    ("windows-network-row-menu", windows_network_row_menu_scene),
];

/// `network-row-menu` (#2021): the menu of a decrypted request's row, everything on offer.
pub fn network_row_menu_scene(s: &mut crate::State) {
    network_scene(s);
    let st = &mut s.debug.requests;
    if let Some(id) = st.rows.iter().find(|r| r.path.as_deref() == Some("/v1/feed?page=2")).map(|r| r.id) {
        open_menu(st, id);
    }
}

/// `windows-network-row-menu`: the same under the Windows look and frame.
pub fn windows_network_row_menu_scene(s: &mut crate::State) {
    crate::host_look::as_windows(s, network_row_menu_scene);
}

/// `network` (#641, #662): the iPhone with its Network pane: shaping, and proxied requests and
/// sockets of every category, an HTTPS request selected with its detail open.
pub fn network_scene(s: &mut crate::State) {
    crate::sidebar::scene(s, crate::sidebar::PaneId::Network, false, true);
}

/// `network-light`: the same in the light theme.
pub fn network_light_scene(s: &mut crate::State) {
    crate::sidebar::scene(s, crate::sidebar::PaneId::Network, false, false);
}

/// `network-android`: the Android phone's Network pane: its sockets, the same columns and detail
/// as iOS's, a DNS lookup selected.
pub fn network_android_scene(s: &mut crate::State) {
    crate::sidebar::scene(s, crate::sidebar::PaneId::Network, true, true);
}

/// `network-inspected` (#182): the Network pane with HTTPS inspection on, a decrypted HTTPS
/// request selected, its JSON response body loaded and pretty-printed in the Response tab.
pub fn network_inspected_scene(s: &mut crate::State) {
    network_scene(s);
    let st = &mut s.debug.requests;
    let feed = st.rows.iter().find(|r| r.path.as_deref() == Some("/v1/feed?page=2")).map(|r| (r.id, r.seq()));
    if let Some((id, Some(seq))) = feed {
        st.selected = None;
        st.select(id);
        let _ = st.take_body_request();
        let body = sim_netshape::capture::Body {
            content_type: Some("application/json".into()),
            size: 9_412,
            encoding: "utf8".into(),
            data: r#"{"page":2,"items":[{"id":41,"title":"Ferry times"},{"id":42,"title":"Tide tables"}],"next":3}"#.into(),
            ..Default::default()
        };
        let flow = sim_netshape::proxy::Flow { seq, response_body: Some(body), ..Default::default() };
        st.attach_bodies(seq, Ok(Some(&flow)));
        st.detail = Detail::Response;
    }
    s.debug.net_state = serde_json::json!({"inspecting": true, "pinned": ["pinned.example.com"]});
}

/// `network-replay`: the decrypted request of `network-inspected` run again (#648), its Replay
/// Result above the original's response.
pub fn network_replay_scene(s: &mut crate::State) {
    network_inspected_scene(s);
    let st = &mut s.debug.requests;
    let Some((id, Some(seq))) = st.selection().map(|r| (r.id, r.seq())) else { return };
    st.run(id);
    let _ = st.take_replay_request();
    st.attach_replay(
        seq,
        Ok(serde_json::json!({
            "status": 200, "status_text": "OK", "millis": 214, "ttfb_ms": 188, "error": null,
            "response_headers": [["content-type", "application/json"], ["cache-control", "no-store"]],
            "response_body": {"content_type": "application/json", "size": 96, "encoding": "utf8",
                "data": r#"{"page":2,"items":[{"id":41,"title":"Ferry times"},{"id":43,"title":"Harbor map"}],"next":3}"#},
        })),
    );
}

/// `network-replay-confirm`: Run on a POST asking first, as the server may act on it twice.
pub fn network_replay_confirm_scene(s: &mut crate::State) {
    network_scene(s);
    let Some(post) = s.debug.requests.rows.iter().find(|r| r.method == "POST").cloned() else { return };
    s.debug.requests.selected = None;
    s.debug.requests.select(post.id);
    let _ = s.debug.requests.take_body_request();
    crate::palette::confirm(s, &replay_tool(&post));
}

/// `network-mocks`: the mock editor (#708) open on a decrypted request, one rule listed and the
/// form filled from the request.
pub fn network_mocks_scene(s: &mut crate::State) {
    network_inspected_scene(s);
    let st = &mut s.debug.requests;
    st.mocks.listed(&serde_json::json!({
        "rules": [{"id": "slow-login", "match": {"method": "POST", "host": "api.example.com", "path": "/v1/login"},
                   "respond": {"status": 503, "headers": [["retry-after", "5"]], "body": "busy"}, "delay_ms": 800}],
    }));
    let row = st.selection().cloned();
    st.mocks.create(row.as_ref());
    let _ = st.mocks.take_list_request();
}

/// `network-paused`: two exchanges held by breakpoints (#709), a request and a response, with
/// the form open on the response: its status changed and a body typed.
pub fn network_paused_scene(s: &mut crate::State) {
    network_inspected_scene(s);
    let st = &mut s.debug.requests;
    st.paused.listed(&serde_json::json!({
        "paused": [
            {"id": "p1", "breakpoint": "pay", "stage": "request", "method": "POST", "host": "api.example.com", "path": "/v1/pay",
             "request_headers": [["content-type", "application/json"], ["authorization", "[redacted]"], ["content-length", "58"]],
             "held_ms": 6000, "timeout_ms": 30000, "remaining_ms": 24000},
            {"id": "p2", "breakpoint": "me", "stage": "response", "method": "GET", "host": "api.example.com", "path": "/v1/me",
             "request_headers": [["accept", "application/json"]], "status": 200,
             "response_headers": [["content-type", "application/json"], ["cache-control", "no-store"], ["content-length", "112"]],
             "held_ms": 1500, "timeout_ms": 30000, "remaining_ms": 28500},
        ],
        "breakpoints": [{"id": "pay", "match": {"method": "POST", "path": "/v1/pay"}}, {"id": "me", "on": "response"}],
        "inspecting": true,
    }));
    st.paused.edit("p2");
    if let Some(e) = st.paused.editor.as_mut() {
        e.status = rune::TextEdit::new("401");
        e.body = rune::TextEdit::new(r#"{"error":"session expired"}"#);
    }
}

/// `network-paused-light`: `network-paused` in the light theme.
pub fn network_paused_light_scene(s: &mut crate::State) {
    network_paused_scene(s);
    s.dark = false;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Export saves on the Desktop when there is one, and the status line says where, how many
    /// requests and what the file is missing.
    #[test]
    fn har_paths_and_the_saved_line() {
        let home = std::env::temp_dir().join(format!("simee-har-home-{}", std::process::id()));
        std::fs::create_dir_all(home.join("Desktop")).expect("desktop");
        assert_eq!(super::har_path(Some(home.clone()), 42), home.join("Desktop").join("simee-network-42.har"));
        assert_eq!(super::har_path(None, 42), std::env::temp_dir().join("simee-network-42.har"));
        std::fs::remove_dir_all(&home).ok();
        let line = super::har_saved(&serde_json::json!({"path": "/x/a.har", "entries": 1}));
        assert_eq!(line, "HAR saved to /x/a.har: 1 request");
        let line =
            super::har_saved(&serde_json::json!({"path": "/x/a.har", "entries": 3, "note": "3 older flows had already left the log."}));
        assert_eq!(line, "HAR saved to /x/a.har: 3 requests. 3 older flows had already left the log.");
    }

    fn sock(pid: i32, protocol: &str, remote: &str) -> Connection {
        Connection {
            pid,
            process: format!("p{pid}"),
            protocol: protocol.into(),
            local: format!("10.0.0.2:{pid}"),
            remote: remote.into(),
            state: "ESTABLISHED".into(),
            ..Default::default()
        }
    }

    /// #651: a socket the device named shows the name in the Host column (and keeps its address
    /// as Remote); one with no name keeps the address as its host. A name that comes later fills
    /// the row in.
    #[test]
    fn a_named_socket_shows_its_host_name_and_an_unnamed_one_its_address() {
        let mut st = Stream::default();
        let named = Connection { host: Some("www.google.com".into()), ..sock(7, "TCP", "142.250.72.14:443") };
        st.merge_sockets(&[named, sock(8, "TCP", "17.253.4.125:443")], 1_000);
        let host = |st: &Stream, pid: i32| st.rows.iter().find(|r| r.pid == Some(pid)).map(|r| (r.host.clone(), r.remote.clone()));
        assert_eq!(host(&st, 7), Some(("www.google.com".into(), Some("142.250.72.14:443".into()))));
        assert_eq!(host(&st, 8), Some(("17.253.4.125".into(), Some("17.253.4.125:443".into()))), "no lookup: the address");
        assert_eq!(cells(&st.rows[0], 0, true)[3].0, "www.google.com");
        assert_eq!(cells(&st.rows[1], 0, true)[3].0, "17.253.4.125");
        let later = Connection { host: Some("apple.com".into()), ..sock(8, "TCP", "17.253.4.125:443") };
        st.merge_sockets(&[later], 3_000);
        assert_eq!(host(&st, 8).map(|h| h.0), Some("apple.com".into()));
    }

    /// #651: `connections {dns}`'s lookups are rows of their own, in the DNS category: the name
    /// asked for as the host, the type as the method, the CNAMEs and addresses as the path. A
    /// lookup listed again (answered since) updates its row; a failed one says its code.
    #[test]
    fn dns_lookups_are_rows_with_their_question_and_answers() {
        let listing = serde_json::json!([
            {"pid": 1, "process": "p", "protocol": "TCP", "local": "10.0.2.15:1", "remote": "1.2.3.4:443", "state": "ESTABLISHED"},
            {"kind": "dns", "name": "www.google.com", "type": "A", "rcode": null, "addresses": [], "cnames": [], "asked": 1_000, "answered": null},
            {"kind": "dns", "name": "nope.test", "type": "AAAA", "rcode": "NXDOMAIN", "addresses": [], "cnames": [], "asked": 1_100, "answered": 1_140},
        ]);
        assert_eq!(lenient_rows::<Connection>(listing.clone()).len(), 1, "a lookup isn't a socket");
        let mut st = Stream::default();
        st.merge_dns(&dns_rows(&listing));
        assert_eq!(st.rows.len(), 2);
        let google = &st.rows[0];
        assert_eq!(
            (google.source, google.category, google.method.as_str(), google.host.as_str()),
            (Source::Dns, Category::Dns, "A", "www.google.com")
        );
        assert_eq!((google.outcome, google.path.as_deref()), (Outcome::Open, None), "not answered yet");
        let nx = &st.rows[1];
        assert_eq!((nx.outcome, nx.error.as_deref(), nx.duration_ms), (Outcome::Failed, Some("NXDOMAIN"), Some(40)));
        let answered = serde_json::json!([{"kind": "dns", "name": "www.google.com", "type": "A", "rcode": "NOERROR",
            "addresses": ["142.250.72.14", "142.250.72.15"], "cnames": ["www3.l.google.com"], "asked": 1_000, "answered": 1_030}]);
        st.merge_dns(&dns_rows(&answered));
        assert_eq!(st.rows.len(), 2, "the same lookup, answered");
        let google = &st.rows[0];
        assert_eq!((google.outcome, google.duration_ms), (Outcome::Ok, Some(30)));
        assert_eq!(google.path.as_deref(), Some("www3.l.google.com → 142.250.72.14, 142.250.72.15"));
        let row = cells(google, 0, true);
        assert_eq!(
            (row[1].0.as_str(), row[3].0.as_str(), row[4].0.as_str(), row[8].0.as_str()),
            ("A", "www.google.com", "www3.l.google.com → 142.250.72.14, 142.250.72.15", "DNS")
        );
        assert!(Gap::App.why(Source::Dns, true).contains("resolver"));
    }

    /// Two lookups of one name in one millisecond are two rows (their ids differ); one whose query
    /// the log lost since (its start moves to the answer) is still the same row.
    #[test]
    fn dns_rows_are_keyed_by_message_id() {
        let row = |id: u16, asked: Option<u64>, answered: Option<u64>| DnsLookup {
            id: Some(id),
            name: "a.test".into(),
            kind: "A".into(),
            rcode: answered.map(|_| "NOERROR".into()),
            addresses: answered.map(|_| vec!["10.0.0.1".into()]).unwrap_or_default(),
            asked,
            answered,
            ..Default::default()
        };
        let mut st = Stream::default();
        st.merge_dns(&[row(1, Some(1_000), None), row(2, Some(1_000), None)]);
        assert_eq!(st.rows.len(), 2, "same millisecond, different ids");
        st.merge_dns(&[row(1, None, Some(1_040))]);
        assert_eq!(st.rows.len(), 2, "the query left the log; its answer is the same lookup");
        assert_eq!(st.rows.iter().filter(|r| r.outcome == Outcome::Ok).count(), 1);
        st.merge_dns(&[row(1, Some(60_000), None)]);
        assert_eq!(st.rows.len(), 3, "the id again, a minute on: another lookup");
    }

    #[test]
    fn sockets_open_close_and_listeners_are_left_out() {
        let mut st = Stream::default();
        st.merge_sockets(&[sock(7, "TCP", "1.2.3.4:443"), sock(8, "UDP", "10.0.0.1:53"), sock(9, "TCP", "")], 1_000);
        assert_eq!(st.rows.len(), 2, "the listener isn't a row");
        assert_eq!(st.rows.iter().map(|r| r.category).collect::<Vec<_>>(), [Category::Tcp, Category::Dns]);
        assert!(st.rows.iter().all(|r| r.outcome == Outcome::Open && r.duration_ms.is_none()));
        // Still listed: still open, one row. Gone: closed, timed by when it was last seen.
        st.merge_sockets(&[sock(7, "TCP", "1.2.3.4:443"), sock(8, "UDP", "10.0.0.1:53")], 3_000);
        st.merge_sockets(&[sock(7, "TCP", "1.2.3.4:443")], 5_000);
        assert_eq!(st.rows.len(), 2);
        let dns = st.rows.iter().find(|r| r.category == Category::Dns).expect("dns");
        assert_eq!((dns.outcome, dns.duration_ms, dns.approximate), (Outcome::Closed, Some(2_000), true));
        assert_eq!(st.rows[0].app.as_deref(), Some("p7"));
        assert_eq!((st.rows[0].host.as_str(), st.rows[0].port), ("1.2.3.4", Some(443)));
        // The same socket opening again later is a new row.
        st.merge_sockets(&[sock(7, "TCP", "1.2.3.4:443"), sock(8, "UDP", "10.0.0.1:53")], 7_000);
        assert_eq!(st.rows.len(), 3);
    }

    #[test]
    fn a_sockets_bytes_follow_its_listings_and_a_closed_row_keeps_the_last() {
        let counted = |pid, i: Option<u64>, o: Option<u64>| Connection { bytes_in: i, bytes_out: o, ..sock(pid, "TCP", "1.2.3.4:443") };
        let mut st = Stream::default();
        st.merge_sockets(&[counted(7, Some(100), Some(10)), counted(8, None, None)], 1_000);
        let size = |st: &Stream, pid| st.rows.iter().find(|r| r.pid == Some(pid)).map(|r| (r.sent, r.received)).expect("row");
        assert_eq!((size(&st, 7), size(&st, 8)), ((Some(10), Some(100)), (None, None)));
        st.merge_sockets(&[counted(7, Some(900), Some(60)), counted(8, Some(5), Some(6))], 3_000);
        assert_eq!((size(&st, 7), size(&st, 8)), ((Some(60), Some(900)), (Some(6), Some(5))), "counters grow while open");
        // A listing that has no counters for an open socket keeps what the row had.
        st.merge_sockets(&[counted(7, None, None)], 5_000);
        assert_eq!((size(&st, 7), st.rows[1].outcome), ((Some(60), Some(900)), Outcome::Closed), "pid 8 closed with its last counters");
        assert_eq!(size(&st, 8), (Some(6), Some(5)));
        let rows: Vec<_> = st.rows.iter().map(|r| cells(r, 0, false)[5].0.clone()).collect();
        assert_eq!(rows, ["↑60 B ↓900 B", "↑6 B ↓5 B"]);
        // No counters at all is the dash with its reason.
        let mut udp = Stream::default();
        udp.merge_sockets(&[sock(9, "UDP", "10.0.0.1:53")], 1_000);
        let (text, why) = cells(&udp.rows[0], 0, false)[5].clone();
        assert_eq!(text, DASH);
        assert!(why.is_some_and(|w| w.contains("UDP")));
    }

    #[test]
    fn a_socket_whose_open_time_reads_a_millisecond_apart_stays_one_row() {
        let open = |opened| Connection { opened, ..sock(7, "TCP", "1.2.3.4:443") };
        let mut st = Stream::default();
        st.merge_sockets(&[open(Some(4_000))], 10_000);
        st.merge_sockets(&[open(Some(4_001))], 12_000);
        st.merge_sockets(&[open(Some(3_999))], 14_000);
        assert_eq!(st.rows.len(), 1);
        assert_eq!(st.rows[0].outcome, Outcome::Open);
    }

    #[test]
    fn a_device_reported_open_time_starts_the_row_and_times_it_exactly() {
        let open = |opened| Connection { opened, ..sock(7, "TCP", "1.2.3.4:443") };
        let mut st = Stream::default();
        st.merge_sockets(&[open(Some(4_000))], 10_000);
        assert_eq!((st.rows[0].started_ms, st.rows[0].opened_ms, st.rows[0].approximate), (4_000, Some(4_000), false));
        st.merge_sockets(&[open(Some(4_000))], 12_000);
        st.merge_sockets(&[], 14_000);
        assert_eq!(
            (st.rows[0].outcome, st.rows[0].duration_ms),
            (Outcome::Closed, Some(8_000)),
            "open time to the last listing that had it"
        );
        let (took, why) = cells(&st.rows[0], 0, false)[6].clone();
        assert_eq!(took, duration(8_000), "no ≈: the start isn't a guess");
        assert!(why.is_some());
        // The same ends opened again, at another time, are another socket; a clock ahead of the host's is capped.
        st.merge_sockets(&[open(Some(13_000))], 15_000);
        assert_eq!(st.rows.len(), 2);
        st.merge_sockets(&[open(Some(13_000)), Connection { opened: Some(99_000), ..sock(8, "TCP", "1.2.3.4:443") }], 16_000);
        assert_eq!(st.rows.iter().find(|r| r.pid == Some(8)).map(|r| r.started_ms), Some(16_000));
        // Without an open time the row is timed as before: when first seen, and approximately.
        let mut old = Stream::default();
        old.merge_sockets(&[open(None)], 10_000);
        old.merge_sockets(&[], 14_000);
        assert_eq!((old.rows[0].started_ms, old.rows[0].approximate, old.rows[0].duration_ms), (10_000, true, Some(0)));
        assert!(cells(&old.rows[0], 0, false)[6].0.starts_with('≈'));
    }

    #[test]
    fn proxied_connections_come_once_with_their_outcome() {
        let flow = |method: &str, outcome: &str| Flow {
            started: 100,
            started_ms: 100_000,
            seq: 0,
            method: method.into(),
            host: "h.example".into(),
            port: 443,
            outcome: outcome.into(),
            bytes_up: 1,
            bytes_down: 2,
            millis: 30,
            ..Flow::default()
        };
        let mut st = Stream::default();
        let log = [flow("CONNECT", "ok"), flow("GET", "refused"), flow("SOCKS", "failed: timed out")];
        st.merge_flows(&log);
        st.merge_flows(&log);
        assert_eq!(st.rows.len(), 3, "the log again adds nothing");
        let by = |m: &str| st.rows.iter().find(|r| r.method == m).expect(m);
        assert_eq!((by("CONNECT").category, by("CONNECT").outcome), (Category::Https, Outcome::Ok));
        assert_eq!(by("CONNECT").url(), "https://h.example");
        assert_eq!((by("GET").category, by("GET").outcome), (Category::Http, Outcome::Refused));
        assert_eq!(by("SOCKS").error.as_deref(), Some("timed out"));
        assert!(by("GET").started_ms == 100_000);
    }

    #[test]
    fn the_filter_search_and_selection() {
        let mut st = Stream::default();
        demo(&mut st, false);
        let all = st.rows.len();
        assert!(all >= 7, "{all}");
        let n = |st: &Stream, c| st.counts().into_iter().find(|(k, _)| *k == c).map_or(0, |(_, n)| n);
        assert!(n(&st, Category::Https) == 6 && n(&st, Category::Http) == 1 && n(&st, Category::Dns) == 1, "{:?}", st.counts());
        assert!(st.unseen(Category::Dns), "never looked at");
        st.set_filter(Some(Category::Dns));
        assert_eq!(st.shown().len(), 1);
        st.set_filter(None);
        assert!(!st.unseen(Category::Dns), "looked at");
        st.search = TextEdit::new("example.com");
        assert_eq!(
            st.shown().iter().map(|r| r.host.as_str()).collect::<Vec<_>>(),
            ["api.example.com", "images.example.com", "api.example.com", "api.example.com", "pinned.example.com"]
        );
        st.search = TextEdit::new("/v1/feed");
        assert_eq!(st.shown().len(), 1, "a decrypted request's URL is searched");
        st.search = TextEdit::new("REFUSED");
        assert_eq!(st.shown().len(), 2, "the outcome and error are searched (the refusal, and the app that refused simee)");
        let id = st.rows[2].id;
        st.select(id);
        assert_eq!(st.selection().map(|r| r.id), Some(id));
        st.select(id);
        assert!(st.selection().is_none(), "a second press clears it");
    }

    #[test]
    fn rows_are_capped_oldest_first() {
        let mut st = Stream::default();
        for i in 0..(MAX_ROWS as i32 + 10) {
            st.merge_sockets(&[sock(i + 1, "TCP", "1.1.1.1:443")], i as u64);
        }
        assert_eq!(st.rows.len(), MAX_ROWS);
        assert_eq!(st.rows[0].pid, Some(11), "the oldest went");
    }

    /// The same ten columns on both platforms; a field simee can't fill is "—" with a reason.
    #[test]
    fn both_platforms_have_every_column_and_say_why_a_field_is_empty() {
        for android in [false, true] {
            let mut st = Stream::default();
            demo(&mut st, android);
            for r in &st.rows {
                let c = cells(r, 0, android);
                assert_eq!(c.len(), COLUMNS.len());
                for (value, why) in &c {
                    if value == DASH {
                        assert!(why.is_some_and(|w| !w.is_empty()), "{r:?}");
                    }
                }
                // A request with no status (a tunnel, a socket): the outcome stands in, with the reason.
                match r.status {
                    Some(code) => assert!(c[STATUS].1.is_none() && c[STATUS].0 == code.to_string()),
                    None => assert!(c[STATUS].1.is_some() && c[STATUS].0 == r.outcome.label()),
                }
                assert_eq!(COLUMNS.map(|(n, _)| n)[..7], ["Time", "Method", "Status", "Host", "Path", "Size", "Duration"]);
            }
        }
        // The same rows, and the same words for what's missing, on both platforms.
        let (mut ios, mut android) = (Stream::default(), Stream::default());
        demo(&mut ios, false);
        demo(&mut android, true);
        let proxied =
            |st: &Stream| st.rows.iter().filter(|r| r.source == Source::Proxy).map(|r| (r.method.clone(), r.status)).collect::<Vec<_>>();
        assert_eq!(proxied(&ios), proxied(&android));
        for g in [Gap::Path, Gap::Status, Gap::Headers, Gap::Body, Gap::Protocol] {
            for source in [Source::Proxy, Source::Socket] {
                assert_eq!(g.why(source, true), g.why(source, false), "{g:?}");
            }
        }
        assert!(Gap::Headers.why(Source::Proxy, false).contains("Inspect HTTPS"));
    }

    /// Decrypted requests fill Status, Path, Size, protocol and the Headers tab from their flow;
    /// selecting one asks for its bodies once, and they come in pretty-printed (#182).
    #[test]
    fn decrypted_requests_fill_the_columns_and_load_their_bodies_on_selection() {
        let mut st = Stream::default();
        demo(&mut st, false);
        let feed = st.rows.iter().find(|r| r.path.as_deref() == Some("/v1/feed?page=2")).expect("feed").clone();
        let c = cells(&feed, 0, false);
        assert_eq!((c[STATUS].0.as_str(), c[4].0.as_str(), c[5].0.as_str()), ("200", "/v1/feed?page=2", "↑0 B ↓9 KB"));
        assert_eq!((feed.protocol.as_str(), feed.url()), ("h2", "https://api.example.com/v1/feed?page=2".to_owned()));
        assert_eq!(feed.response_headers[0], ("content-type".to_owned(), "application/json".to_owned()));
        assert_eq!(feed.bodies, Bodies::Unloaded);
        // A failed 422 is colored as one.
        let events = st.rows.iter().find(|r| r.method == "POST").expect("post");
        assert_eq!(outcome_color(events, tok::theme(true)), red());
        // Pinned: the error says so.
        let pinned = st.rows.iter().find(|r| r.host == "pinned.example.com").expect("pinned");
        assert!(pinned.error.as_deref().is_some_and(|e| e.contains("refused simee's certificate")), "{pinned:?}");
        st.select(feed.id);
        let seq = feed.seq().expect("seq");
        assert_eq!(st.take_body_request(), Some(seq));
        assert_eq!(st.take_body_request(), None, "asked once");
        assert_eq!(st.selection().map(|r| r.bodies.clone()), Some(Bodies::Loading));
        let body = Body {
            content_type: Some("application/json".into()),
            size: 26,
            encoding: "utf8".into(),
            data: r#"{"items":[1,2],"next":3}"#.into(),
            ..Body::default()
        };
        let flow = Flow { seq, response_body: Some(body.clone()), ..Flow::default() };
        st.attach_bodies(seq, Ok(Some(&flow)));
        let r = st.selection().expect("selected");
        assert_eq!((r.bodies.clone(), r.response_body.clone()), (Bodies::Loaded, Some(body.clone())));
        assert_eq!(body_text(&body).as_deref(), Some("{\n  \"items\": [\n    1,\n    2\n  ],\n  \"next\": 3\n}"));
        let png = Body {
            content_type: Some("image/png".into()),
            encoding: "base64".into(),
            data: "iVBORw0KGgo=".into(),
            size: 8,
            ..Body::default()
        };
        assert!(is_image(&png) && body_text(&png).is_none());
        // A body cut inside a character (#977) is text up to it; the same bytes whole are binary.
        let cut = Body { content_type: Some("text/plain".into()), encoding: "base64".into(), data: "YcOp".into(), ..Body::default() };
        let cut = Body { data: "YcM=".into(), ..cut };
        assert!(body_text(&cut).is_none());
        assert_eq!(body_text(&Body { truncated: true, ..cut }).as_deref(), Some("a"));
        assert_eq!(
            body_summary(&Body { truncated: true, decoded: Some("gzip".into()), ..body }),
            "application/json · 26 B · gzip decoded · first 24 B kept"
        );
        // Keys keep the server's order; strings with brackets, commas and escapes stay as they are.
        assert_eq!(
            pretty_json(r#"{"z":1,"a":{"s":"a,{b}: \"c\"","e":[],"o":{}},"l":[true,null]}"#).as_deref(),
            Some(
                "{\n  \"z\": 1,\n  \"a\": {\n    \"s\": \"a,{b}: \\\"c\\\"\",\n    \"e\": [],\n    \"o\": {}\n  },\n  \"l\": [\n    true,\n    null\n  ]\n}"
            )
        );
        assert_eq!(pretty_json("not json"), None);
        // A flow the log no longer has says so.
        st.attach_bodies(seq, Ok(None));
        assert!(matches!(st.selection().map(|r| r.bodies.clone()), Some(Bodies::Failed(_))));
    }

    #[test]
    fn times_durations_and_offsets() {
        assert_eq!(clock(1_795_430_467_123, 0, false), "10:41:07.123");
        assert_eq!(clock(1_795_430_467_123, 3600, true), "11:41:07");
        assert_eq!(clock(1_795_430_467_123, -11 * 3600, false), "23:41:07.123");
        assert_eq!((parse_offset("+0130"), parse_offset("-0800"), parse_offset("Z")), (Some(5400), Some(-28_800), None));
        assert_eq!((duration(840), duration(12_400)), ("840 ms".to_owned(), "12.4 s".to_owned()));
        assert_eq!(split_addr("[fe80::1]:53"), ("fe80::1".to_owned(), Some(53)));
    }

    /// A proxied flow shows the process the API matched it to (#650), also when the stream saw the
    /// flow before it was named; a flow nothing matched keeps the dash and says why.
    #[test]
    fn a_flow_shows_its_process() {
        let flow = |seq: u64, process: Option<&str>| Flow {
            started_ms: 1_000 * seq,
            seq,
            method: "CONNECT".into(),
            host: "api.test".into(),
            port: 443,
            outcome: "ok".into(),
            pid: process.map(|_| 41),
            process: process.map(str::to_owned),
            ..Flow::default()
        };
        let mut st = Stream::default();
        st.merge_flows(&[flow(1, Some("Playground")), flow(2, None)]);
        assert_eq!((st.rows[0].app.as_deref(), st.rows[0].pid), (Some("Playground"), Some(41)));
        assert_eq!((st.rows[1].app.as_deref(), st.rows[1].pid), (None, None));
        assert!(Gap::App.why(Source::Proxy, false).contains("closed"));
        st.merge_flows(&[flow(1, Some("Playground")), flow(2, Some("Mail"))]);
        assert_eq!(st.rows.len(), 2, "no duplicate row");
        assert_eq!((st.rows[1].app.as_deref(), st.rows[1].pid), (Some("Mail"), Some(41)), "named later");
    }

    /// Five identical refusals in one second (an app retrying under the Offline profile) are
    /// five rows, and the same log again adds none.
    #[test]
    fn identical_proxy_flows_in_one_second_stay_distinct() {
        let refused = |seq: u64| Flow {
            started: 100,
            started_ms: 100_000 + seq,
            seq,
            method: "CONNECT".into(),
            host: "api.example.com".into(),
            port: 443,
            outcome: "refused".into(),
            bytes_up: 0,
            bytes_down: 0,
            millis: 0,
            ..Flow::default()
        };
        let mut log: Vec<Flow> = (1..=5).map(refused).collect();
        let mut st = Stream::default();
        st.merge_flows(&log);
        st.merge_flows(&log);
        assert_eq!(st.rows.len(), 5);
        assert_eq!(st.counts().iter().find(|(c, _)| *c == Category::Https).map(|(_, n)| *n), Some(5));
        // Same millisecond too: the sequence tells them apart.
        let same_ms: Vec<Flow> = (6..=8).map(|n| Flow { started_ms: 100_900, ..refused(n) }).collect();
        log.extend(same_ms);
        st.merge_flows(&log);
        assert_eq!(st.rows.len(), 8);
        // A proxy with neither field (whole seconds only) still keeps each of a second's flows.
        let old: Vec<Flow> = (0..3).map(|_| Flow { started_ms: 0, seq: 0, started: 200, ..refused(1) }).collect();
        let mut st = Stream::default();
        st.merge_flows(&old);
        st.merge_flows(&old);
        assert_eq!(st.rows.len(), 3);
        // Once a flow has left the log, its key is forgotten, so the set stays small.
        st.merge_flows(&[]);
        assert!(st.flow_keys.is_empty());
    }

    #[test]
    fn search_matches_what_the_status_column_says() {
        let mut st = Stream::default();
        demo(&mut st, false);
        for (term, want) in
            [("open", Outcome::Open), ("closed", Outcome::Closed), ("refused", Outcome::Refused), ("failed", Outcome::Failed)]
        {
            st.search.text = term.to_owned();
            let shown = st.shown();
            assert!(!shown.is_empty(), "{term}");
            assert!(shown.iter().all(|r| r.outcome == want || r.state.to_lowercase().contains(term)), "{term}");
        }
        st.search.text = "no-such-word".to_owned();
        assert!(st.shown().is_empty());
    }

    /// The new-rows dot counts arrivals: a category at the cap still lights it.
    #[test]
    fn the_new_rows_mark_works_at_the_cap() {
        let mut st = Stream::default();
        let tcp = |i: i32| Connection {
            pid: i + 1,
            process: "p".into(),
            protocol: "TCP".into(),
            local: format!("10.0.0.2:{i}"),
            remote: "1.1.1.1:443".into(),
            state: "ESTABLISHED".into(),
            ..Default::default()
        };
        let first: Vec<Connection> = (0..MAX_ROWS as i32).map(tcp).collect();
        st.merge_sockets(&first, 1);
        assert_eq!(st.rows.len(), MAX_ROWS);
        assert!(!st.unseen(Category::Tcp), "the first listing isn't new");
        let mut more = first.clone();
        more.push(tcp(MAX_ROWS as i32));
        st.merge_sockets(&more, 2);
        assert_eq!(st.rows.len(), MAX_ROWS, "still at the cap");
        assert!(st.unseen(Category::Tcp), "an arrival lights the dot though the count held");
        st.set_filter(Some(Category::Tcp));
        st.set_filter(None);
        assert!(!st.unseen(Category::Tcp));
    }

    #[test]
    fn table_width_is_its_columns() {
        assert_eq!(COLUMNS.iter().map(|(_, w)| w).sum::<f32>(), TABLE_W);
    }

    /// #803: the full table where every column fits, two lines a row where it doesn't; each
    /// column but Category and Error is on one of the narrow table's lines, once, and its fixed
    /// columns fit its least width.
    #[test]
    fn a_narrow_pane_gets_the_two_line_table() {
        assert_eq!(Layout::for_width(TABLE_W), Layout::Wide);
        assert_eq!(Layout::for_width(TABLE_W - 1.0), Layout::Narrow);
        assert_eq!(Layout::for_width(416.0), Layout::Narrow);
        let mut shown: Vec<usize> = NARROW.iter().flatten().map(|&(i, _)| i).collect();
        shown.sort_unstable();
        assert_eq!(shown, [TIME, METHOD, STATUS, HOST, PATH, SIZE, DURATION, APP]);
        for line in NARROW {
            assert!(line.iter().map(|(_, w)| w).sum::<f32>() < NARROW_MIN_W);
            assert_eq!(line.iter().filter(|(_, w)| *w == 0.0).count(), 1, "one column takes the rest");
        }
        assert_eq!(Layout::Narrow.row_h(), 2.0 * Layout::Wide.row_h());
    }

    #[test]
    fn android_traffic_rows_with_no_process_still_list() {
        let v = serde_json::json!([
            {"pid": null, "process": "", "bytes_in": 5, "bytes_out": 6},
            {"pid": 9, "process": "app", "bytes_in": 1, "bytes_out": 2}
        ]);
        let rows: Vec<sim_debug::net::Traffic> = lenient_rows(v);
        assert_eq!(rows.iter().map(|t| (t.pid, t.bytes_in)).collect::<Vec<_>>(), [(0, 5), (9, 1)]);
    }

    #[test]
    fn android_rows_with_no_process_still_list() {
        let v = serde_json::json!([
            {"pid": null, "process": "", "protocol": "TCP", "local": "10.0.2.15:1", "remote": "1.1.1.1:443", "state": "ESTABLISHED", "uid": 0},
            {"pid": 9, "process": "app", "protocol": "TCP", "local": "10.0.2.15:2", "remote": "1.1.1.1:443", "state": "ESTABLISHED", "uid": 10086}
        ]);
        let rows: Vec<Connection> = lenient_rows(v);
        assert_eq!(rows.iter().map(|c| c.pid).collect::<Vec<_>>(), [0, 9]);
        let mut st = Stream::default();
        st.merge_sockets(&rows, 1);
        assert_eq!((st.rows[0].pid, st.rows[0].app.as_deref()), (None, None), "no process: the reason shows instead");
    }

    /// The view in the main window, as the app runs it, on made-up streams.
    mod window {
        use crate::State;
        use crate::requests::{Category, MAX_ROWS};
        use crate::sidebar::PaneId;
        use rune::{Env, Runtime};
        use sim_debug::net::Connection;

        fn runtime(scene: fn(&mut State)) -> Runtime<State> {
            let mut s = crate::init();
            scene(&mut s);
            let mut rt = Runtime::new(s, crate::view::view, (1240.0, 870.0), Env::new(true, 2.0));
            rt.poll = Some(crate::poll);
            settle(&mut rt);
            rt
        }

        fn settle(rt: &mut Runtime<State>) {
            for _ in 0..60 {
                rt.frame(1.0 / 60.0);
            }
        }

        fn press(rt: &mut Runtime<State>, key: &str) {
            let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} is on screen"));
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            settle(rt);
        }

        fn help(rt: &Runtime<State>, key: &str) -> Option<String> {
            rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).and_then(|e| e.help)
        }

        /// One row per request, in the sidebar's Network pane; a press opens its detail with
        /// the four tabs, "—" fields saying why, and Run dimmed with the reason.
        #[test]
        fn rows_select_into_a_detail_with_four_tabs() {
            let mut rt = runtime(crate::requests::network_scene);
            assert_eq!(crate::sidebar::on_screen(&rt.state), Some(PaneId::Network));
            let n = rt.state.debug.requests.rows.len();
            let ids: Vec<u64> = rt.state.debug.requests.rows.iter().map(|r| r.id).collect();
            let id = move |i: usize| ids[i];
            for i in 0..n {
                assert!(rt.find(&format!("request-{}", id(i))).is_some(), "row {i}");
            }
            assert!(rt.find("requests-header").is_some() && rt.find("request-detail").is_some());
            assert!(help(&rt, "detail-run").is_some_and(|h| h.contains("Run re-sends")), "Run says why it can't (a tunnel)");
            assert!(help(&rt, "detail-status").is_some_and(|h| h.contains("HTTPS")), "Status says why it's empty");
            assert!(rt.find("detail-url").is_some() && rt.find("detail-request-size").is_some());
            press(&mut rt, "detail-tab-headers");
            assert!(rt.find("detail-request-headers").is_some() && rt.find("detail-response-headers").is_some());
            press(&mut rt, "detail-tab-response");
            assert!(rt.find("detail-body").is_some());
            press(&mut rt, "detail-close");
            assert!(rt.find("request-detail").is_none() && rt.find("requests-hint").is_some(), "select a request…");
            // The oldest row, once the table (following the newest) scrolls back to it: a press
            // on its start selects it.
            rt.update(|_, tx| tx.scroll_to_instant("requests-scroll", 0.0, 0.0));
            settle(&mut rt);
            let first = format!("request-{}", id(0));
            let row = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(first.as_str())).expect("row").target;
            rt.pointer_down(row[0] + 12.0, row[1] + row[3] / 2.0);
            rt.pointer_up(row[0] + 12.0, row[1] + row[3] / 2.0);
            settle(&mut rt);
            assert_eq!(rt.state.debug.requests.selected, Some(rt.state.debug.requests.rows[0].id));
            // A category tab shows only its rows.
            press(&mut rt, "requests-filter-dns");
            let dns = rt.state.debug.requests.rows.iter().find(|r| r.category == Category::Dns).expect("a dns row").id;
            assert!(rt.find(&format!("request-{dns}")).is_some() && rt.find(&format!("request-{}", id(0))).is_none());
            press(&mut rt, "requests-filter-all");
            assert!(rt.find(&format!("request-{}", id(n - 1))).is_some());
        }

        /// The header cell named `name`'s rect, and the table viewport's.
        fn header_cell(rt: &Runtime<State>, name: &str) -> ([f32; 4], [f32; 4]) {
            let els = rt.elements();
            let rect = |key: &str| els.iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("{key}")).rect;
            let (head, port) = (rect("requests-header"), rect("requests-scroll"));
            let cell = els
                .iter()
                .find(|e| e.text.as_deref() == Some(name) && e.rect[1] >= head[1] && e.rect[1] + e.rect[3] <= head[1] + head[3] + 0.5)
                .unwrap_or_else(|| panic!("the {name} header"))
                .rect;
            (cell, port)
        }

        fn inside(cell: [f32; 4], port: [f32; 4]) -> bool {
            cell[0] >= port[0] - 0.5 && cell[0] + cell[2] <= port[0] + port[2] + 0.5
        }

        /// #803: in the sidebar the Size, Duration and App columns are in view at its default
        /// width, and at its narrowest a sideways scroll brings each into view; at its widest the
        /// table keeps every column on one line.
        #[test]
        fn columns_fit_or_scroll_at_the_sidebars_width() {
            use crate::panes::Side;
            const SHOWN: [&str; 7] = ["Time", "Status", "Method", "Host", "Size", "Duration", "App"];
            for (width, window) in [
                (crate::panes::INSPECTOR_DEFAULT, (1240.0, 870.0)),
                (Side::Inspector.range().min, (1240.0, 870.0)),
                (Side::Inspector.range().max, (2000.0, 870.0)),
            ] {
                let mut s = crate::init();
                crate::requests::network_scene(&mut s);
                s.prefs.current.inspector.width = width;
                let mut rt = Runtime::new(s, crate::view::view, window, Env::new(true, 2.0));
                rt.poll = Some(crate::poll);
                settle(&mut rt);
                assert_eq!(crate::sidebar::on_screen(&rt.state), Some(PaneId::Network));
                let pane = crate::sidebar::pane_width(&rt.state);
                let layout = super::super::Layout::for_width(pane);
                let (_, port) = header_cell(&rt, "Size");
                for name in SHOWN {
                    let (cell, port) = header_cell(&rt, name);
                    if inside(cell, port) {
                        continue;
                    }
                    assert!(
                        width < crate::panes::INSPECTOR_DEFAULT,
                        "{name} at {cell:?} is outside the {width}-point sidebar's table {port:?}"
                    );
                    // Narrower than the narrow table: it scrolls sideways to the column.
                    let x = cell[0] - port[0];
                    rt.update(|_, tx| tx.scroll_to_instant("requests-scroll", x, 0.0));
                    settle(&mut rt);
                    let (cell, port) = header_cell(&rt, name);
                    assert!(inside(cell, port), "{name} scrolls into the {width}-point sidebar's table: {cell:?} in {port:?}");
                    rt.update(|_, tx| tx.scroll_to_instant("requests-scroll", 0.0, 0.0));
                    settle(&mut rt);
                }
                if width == Side::Inspector.range().max {
                    assert_eq!(layout, super::super::Layout::Wide, "a {pane}-point pane has room for every column");
                    let (time, _) = header_cell(&rt, "Time");
                    let (error, _) = header_cell(&rt, "Error");
                    assert_eq!(time[1], error[1], "one line");
                    assert!(inside(error, port));
                } else {
                    assert_eq!(layout, super::super::Layout::Narrow, "a {pane}-point pane");
                }
            }
        }

        /// A full stream builds a screenful of rows, not all 2000, and a selection still shows.
        #[test]
        fn a_full_stream_builds_only_the_rows_in_view() {
            fn full(s: &mut State) {
                crate::requests::network_scene(s);
                let conns: Vec<_> = (0..MAX_ROWS as i32)
                    .map(|i| Connection {
                        pid: i + 1,
                        process: format!("p{i}"),
                        protocol: "TCP".into(),
                        local: format!("10.0.0.2:{}", 1000 + i),
                        remote: "1.1.1.1:443".into(),
                        state: "ESTABLISHED".into(),
                        ..Default::default()
                    })
                    .collect();
                s.debug.requests.clear();
                s.debug.requests.merge_sockets(&conns, 1_000);
            }
            let mut rt = runtime(full);
            assert_eq!(rt.state.debug.requests.rows.len(), MAX_ROWS);
            let built = |rt: &Runtime<State>| {
                rt.elements()
                    .into_iter()
                    .filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with("request-") && k != "request-detail"))
                    .count()
            };
            let n = built(&rt);
            assert!(n > 0 && n < 150, "a screenful of {MAX_ROWS} rows is built, got {n}");
            // The table follows the newest row at the bottom; a press on it selects it.
            let id = rt.state.debug.requests.rows.last().expect("rows").id;
            let key = format!("request-{id}");
            let (_, y) = rt.find(&key).expect("the newest row is in view");
            let left = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("requests-scroll")).expect("scroll").target[0];
            rt.pointer_down(left + 12.0, y);
            rt.pointer_up(left + 12.0, y);
            settle(&mut rt);
            assert_eq!(rt.state.debug.requests.selected, Some(id));
            assert!(built(&rt) < 150);
        }

        /// A decrypted request (#182): its Response tab shows the JSON body pretty-printed, with
        /// a line saying what it is, and its Headers tab lists both sides' headers.
        #[test]
        fn a_decrypted_requests_body_and_headers_show() {
            let mut rt = runtime(crate::requests::network_inspected_scene);
            let el = |rt: &Runtime<State>, key: &str| rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key));
            let body = el(&rt, "detail-body").expect("the body");
            assert!(body.text.as_deref().is_some_and(|t| t.contains("\"page\": 2,\n")), "{:?}", body.text);
            assert!(el(&rt, "detail-body-summary").and_then(|e| e.text).is_some_and(|t| t.starts_with("application/json · 9 KB")));
            press(&mut rt, "detail-tab-headers");
            let first = el(&rt, "detail-response-headers-0").expect("a response header");
            assert!(first.path.contains("detail-response-headers"), "{}", first.path);
            assert!(el(&rt, "detail-headers-why").is_none(), "nothing to explain");
        }

        /// A text body that isn't JSON (#879) shows as text, with a button that copies it; a
        /// body that is binary has neither.
        #[test]
        fn an_html_body_shows_as_text_and_copies() {
            use sim_netshape::capture::Body;
            let mut rt = runtime(crate::requests::network_inspected_scene);
            let html = "<!doctype html>\n<title>Example Domain</title>";
            let set = |rt: &mut Runtime<State>, body: Body| {
                rt.update(|s, _| {
                    let st = &mut s.debug.requests;
                    let id = st.selected.expect("a selection");
                    st.rows.iter_mut().find(|r| r.id == id).expect("row").response_body = Some(body);
                });
                settle(rt);
            };
            let page = Body {
                content_type: Some("text/html; charset=utf-8".into()),
                size: html.len() as u64,
                encoding: "utf8".into(),
                data: html.into(),
                ..Body::default()
            };
            set(&mut rt, page);
            let clipboard = rune::clipboard::memory();
            rt.use_clipboard(&clipboard);
            let el = |rt: &Runtime<State>, key: &str| rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key));
            assert_eq!(el(&rt, "detail-body").and_then(|e| e.text).as_deref(), Some(html));
            press(&mut rt, "detail-body-copy");
            assert_eq!(clipboard.content().map(|c| c.text().to_owned()).as_deref(), Some(html));
            // Base64 on the wire, text by its type: still text.
            let b64 = Body { encoding: "base64".into(), data: "aGk=".into(), content_type: Some("text/plain".into()), ..Body::default() };
            set(&mut rt, b64);
            assert_eq!(el(&rt, "detail-body").and_then(|e| e.text).as_deref(), Some("hi"));
            // A PNG stays binary: the note, no copy button.
            let png = Body {
                encoding: "base64".into(),
                data: "iVBORw0KGgo=".into(),
                content_type: Some("application/octet-stream".into()),
                size: 8,
                ..Body::default()
            };
            set(&mut rt, png);
            assert!(el(&rt, "detail-body").and_then(|e| e.text).is_some_and(|t| t.contains("binary data")));
            assert!(el(&rt, "detail-body-copy").is_none());
        }

        /// #940: a body over the cap lays out its head with a note and copies all of it; a
        /// redraw reuses the decoded text; UTF-16 decodes; a small UTF-8 body shows as it was.
        #[test]
        fn a_large_body_is_capped_and_cached_and_utf16_decodes() {
            use crate::requests::{BODY_SHOWN_MAX, SHOWN, shown};
            use sim_netshape::capture::Body;
            let mut rt = runtime(crate::requests::network_inspected_scene);
            let el = |rt: &Runtime<State>, key: &str| rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key));
            let set = |rt: &mut Runtime<State>, body: Body| {
                rt.update(|s, _| {
                    let st = &mut s.debug.requests;
                    let id = st.selected.expect("a selection");
                    st.rows.iter_mut().find(|r| r.id == id).expect("row").response_body = Some(body);
                });
                settle(rt);
            };
            let big = "0123456789abcdef\n".repeat(20_000);
            let body = Body {
                content_type: Some("text/plain".into()),
                size: big.len() as u64,
                encoding: "utf8".into(),
                data: big.clone(),
                ..Body::default()
            };
            let before = SHOWN.with(|c| c.borrow().1);
            set(&mut rt, body.clone());
            let shown_text = el(&rt, "detail-body").and_then(|e| e.text).expect("the body");
            assert_eq!(shown_text.len(), BODY_SHOWN_MAX);
            assert!(big.starts_with(&shown_text));
            assert!(el(&rt, "detail-body-capped").and_then(|e| e.text).is_some_and(|t| t.starts_with("Showing the first 64 KB")));
            let clipboard = rune::clipboard::memory();
            rt.use_clipboard(&clipboard);
            press(&mut rt, "detail-body-copy");
            assert_eq!(clipboard.content().map(|c| c.text().to_owned()).as_deref(), Some(big.as_str()));
            // More builds of the same body decode it no more.
            settle(&mut rt);
            settle(&mut rt);
            assert_eq!(SHOWN.with(|c| c.borrow().1) - before, 1);
            let (a, b) = (shown(&body).expect("text"), shown(&body).expect("text"));
            assert!(std::sync::Arc::ptr_eq(&a, &b));
            // A different body is a different entry.
            let other = Body { data: "other".into(), ..body.clone() };
            assert_eq!(shown(&other).as_deref(), Some("other"));
            // UTF-16, with a mark and by charset, shows without NULs.
            let units: Vec<u8> = "hi \u{e9}".encode_utf16().flat_map(u16::to_le_bytes).collect();
            let mut with_bom = vec![0xFF, 0xFE];
            with_bom.extend(&units);
            let b64 = |v: &[u8]| {
                const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
                v.chunks(3)
                    .flat_map(|c| {
                        let n = (u32::from(c[0]) << 16) | (u32::from(*c.get(1).unwrap_or(&0)) << 8) | u32::from(*c.get(2).unwrap_or(&0));
                        (0..4).map(move |i| if i <= c.len() { char::from(A[(n >> (18 - 6 * i) & 63) as usize]) } else { '=' })
                    })
                    .collect::<String>()
            };
            for (ct, raw) in [("text/plain", with_bom), ("text/plain; charset=utf-16le", units)] {
                let wide = Body { content_type: Some(ct.into()), encoding: "base64".into(), data: b64(&raw), ..Body::default() };
                set(&mut rt, wide);
                assert_eq!(el(&rt, "detail-body").and_then(|e| e.text).as_deref(), Some("hi \u{e9}"), "{ct}");
                assert!(el(&rt, "detail-body-capped").is_none());
            }
            // Undecodable under its charset: the binary note.
            let odd = Body {
                content_type: Some("text/plain; charset=utf-16le".into()),
                encoding: "base64".into(),
                data: b64(&[b'a', 0, b'b']),
                ..Body::default()
            };
            set(&mut rt, odd);
            assert!(el(&rt, "detail-body").and_then(|e| e.text).is_some_and(|t| t.contains("binary data")));
        }

        /// Android: the same columns, tabs and controls, its gaps explained in the same words.
        #[test]
        fn android_has_the_same_view() {
            let rt = runtime(crate::requests::network_android_scene);
            for key in [
                "requests-search",
                "requests-filters",
                "requests-header",
                "request-detail",
                "detail-tab-overview",
                "detail-tab-headers",
                "detail-tab-request",
                "detail-tab-response",
                "detail-run",
            ] {
                assert!(rt.find(key).is_some(), "{key}");
            }
            assert!(help(&rt, "detail-path").is_some_and(|h| h.contains("Inspect HTTPS")));
        }

        /// #651: on Android a socket shows the name the guest resolved, and a lookup is a row
        /// whose detail has its name and answers.
        #[test]
        fn android_rows_show_resolved_names_and_dns_lookups() {
            fn scene(s: &mut State) {
                crate::requests::network_android_scene(s);
                let named = Connection {
                    pid: 980,
                    process: "com.example.app".into(),
                    protocol: "TCP".into(),
                    local: "10.0.2.15:52000".into(),
                    remote: "142.250.72.99:443".into(),
                    state: "ESTABLISHED".into(),
                    host: Some("maps.google.com".into()),
                    ..Default::default()
                };
                let now = crate::requests::now_ms();
                let lookup = crate::requests::DnsLookup {
                    name: "maps.google.com".into(),
                    kind: "A".into(),
                    rcode: Some("NOERROR".into()),
                    addresses: vec!["142.250.72.99".into()],
                    asked: Some(now),
                    answered: Some(now + 12),
                    ..Default::default()
                };
                let st = &mut s.debug.requests;
                // Only these two, so both are in view.
                st.clear();
                st.merge_sockets(&[named], now);
                st.merge_dns(&[lookup]);
            }
            let mut rt = runtime(scene);
            let st = &rt.state.debug.requests;
            let socket = st.rows.iter().find(|r| r.remote.as_deref() == Some("142.250.72.99:443")).map(|r| (r.id, r.host.clone()));
            let dns = st.rows.iter().find(|r| r.category == Category::Dns && r.host == "maps.google.com").map(|r| r.id);
            let (Some((socket, host)), Some(dns)) = (socket, dns) else { panic!("both rows") };
            assert_eq!(host, "maps.google.com");
            assert!(rt.find(&format!("request-{socket}")).is_some() && rt.find(&format!("request-{dns}")).is_some());
            press(&mut rt, &format!("request-{dns}"));
            assert_eq!(rt.state.debug.requests.selected, Some(dns));
            assert!(rt.find("detail-host").is_some() && rt.find("detail-path").is_some());
            assert!(help(&rt, "detail-app").is_some_and(|h| h.contains("resolver")), "a lookup says why it has no app");
        }

        /// Export (#710) sits beside the category tabs on both platforms, says what the file
        /// leaves out, and queues `network_har`.
        #[test]
        fn export_queues_a_har_on_both_platforms() {
            for scene in [crate::requests::network_scene as fn(&mut State), crate::requests::network_android_scene] {
                let mut rt = runtime(scene);
                assert!(help(&rt, "requests-export").is_some_and(|h| h.contains("HAR") && h.contains("[redacted]")));
                rt.poll = None;
                press(&mut rt, "requests-export");
                assert_eq!(rt.state.actions, [crate::Action::Debug(crate::debug::DebugAction::ExportHar)]);
            }
        }

        /// Run (#648) on a decrypted request: no longer dimmed, it queues `network_replay` for the
        /// row's flow, and the answer shows under the original as the Replay Result.
        #[test]
        fn run_replays_a_captured_request_and_shows_the_result() {
            let mut rt = runtime(crate::requests::network_inspected_scene);
            let seq = rt.state.debug.requests.selection().and_then(|r| r.seq()).expect("a decrypted request");
            assert!(help(&rt, "detail-run").is_some_and(|h| h.starts_with("Send this request again")), "Run is live");
            press(&mut rt, "detail-run");
            assert_eq!(rt.state.debug.requests.take_replay_request(), Some(seq));
            assert!(rt.find("detail-replay-running").is_some());
            rt.update(|s, _| {
                s.debug.requests.attach_replay(
                    seq,
                    Ok(serde_json::json!({"status": 201, "status_text": "Created", "millis": 312, "ttfb_ms": 200, "error": null,
                        "response_headers": [["content-type", "application/json"]],
                        "response_body": {"size": 7, "encoding": "utf8", "data": "{\"a\":1}", "content_type": "application/json"}})),
                );
            });
            settle(&mut rt);
            let text_of =
                |rt: &Runtime<State>, key: &str| rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).and_then(|e| e.text);
            assert!(rt.find("detail-replay").is_some() && rt.find("detail-replay-headers-0").is_some());
            assert!(text_of(&rt, "detail-replay-body").is_some_and(|t| t.contains("\"a\": 1")), "{:?}", text_of(&rt, "detail-replay-body"));
            // A failure says why, in place of the result.
            rt.update(|s, _| {
                s.debug.requests.run(s.debug.requests.selected.expect("selected"));
                s.debug.requests.attach_replay(seq, Err("flow 4's request body was cut".into()));
            });
            settle(&mut rt);
            assert!(text_of(&rt, "detail-replay-error").is_some_and(|t| t.contains("Couldn't replay: flow 4")));
        }

        /// Run on a POST asks first (the server may act on it twice): Cancel sends nothing, Run
        /// queues the replay.
        #[test]
        fn run_asks_before_resending_a_request_that_isnt_safe_to_repeat() {
            let mut rt = runtime(crate::requests::network_scene);
            let post = rt.state.debug.requests.rows.iter().find(|r| r.method == "POST").expect("post").id;
            rt.update(|s, _| {
                s.debug.requests.selected = None;
                s.debug.requests.select(post);
            });
            settle(&mut rt);
            rt.poll = None;
            assert!(help(&rt, "detail-run").is_some_and(|h| h.contains("asks first")));
            press(&mut rt, "detail-run");
            assert!(rt.find("tool-confirm-sheet").is_some(), "asked");
            assert!(rt.state.actions.is_empty() && rt.state.debug.requests.take_replay_request().is_none(), "nothing sent yet");
            let title = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("tool-confirm-title")).and_then(|e| e.text);
            assert_eq!(title.as_deref(), Some("Run “POST /v1/events”?"));
            press(&mut rt, "tool-confirm-cancel");
            assert!(rt.find("tool-confirm-sheet").is_none() && rt.state.actions.is_empty(), "Cancel sends nothing");
            press(&mut rt, "detail-run");
            press(&mut rt, "tool-confirm-yes");
            assert_eq!(rt.state.actions, [crate::Action::Debug(crate::debug::DebugAction::Replay(post))]);
            assert!(!crate::requests::safe_to_repeat("DELETE") && !crate::requests::safe_to_repeat("patch"));
            assert!(crate::requests::safe_to_repeat("head"));
        }

        /// A tunnel or a socket can't be sent again: Run stays dimmed and saying so, and a press
        /// on it queues nothing.
        #[test]
        fn run_stays_dimmed_for_what_wasnt_captured() {
            let mut rt = runtime(crate::requests::network_scene);
            assert!(help(&rt, "detail-run").is_some_and(|h| h.contains("Not decrypted")));
            press(&mut rt, "detail-run");
            let id = rt.state.debug.requests.selected.expect("selected");
            rt.update(|s, _| s.debug.requests.run(id));
            assert_eq!(rt.state.debug.requests.take_replay_request(), None);
        }

        /// Mock (#708) on a decrypted request opens the editor filled from it: its method, host and
        /// path (without the query), the status and headers it got, and its body.
        #[test]
        fn mock_fills_the_form_from_the_selected_request() {
            let mut rt = runtime(crate::requests::network_inspected_scene);
            assert!(rt.find("mocks").is_none(), "closed until asked for");
            press(&mut rt, "detail-mock");
            let e = rt.state.debug.requests.mocks.editor.as_ref().expect("the form is open");
            let rule = e.rule().expect("a rule");
            assert_eq!(rule["match"]["path"], "/v1/feed", "the query is left out");
            assert_eq!(rule["match"]["method"], "GET");
            assert!(rule["match"]["host"].as_str().is_some_and(|h| !h.is_empty()));
            assert_eq!(rule["respond"]["status"], 200);
            assert!(rule["respond"]["body"].as_str().is_some_and(|b| b.contains("Ferry times")), "{rule}");
            assert!(rt.find("mock-form").is_some() && rt.find("mock-field-status").is_some());
            assert!(rt.state.debug.requests.mocks.take_list_request(), "opening lists the rules");
        }

        /// #709: what breakpoints hold shows above the table, each with Edit, Continue and Drop;
        /// Continue queues a release as it was, and the form on a held request says its body
        /// can't be edited.
        #[test]
        fn paused_requests_show_with_continue_drop_and_the_form() {
            let mut rt = runtime(crate::requests::network_paused_scene);
            rt.poll = None;
            assert!(rt.find("paused").is_some() && rt.find("paused-hold-0").is_some() && rt.find("paused-hold-1").is_some());
            assert!(rt.find("paused-form").is_some(), "the scene opens the form on the response");
            assert!(rt.find("paused-response-body-note").is_some());
            assert!(help(&rt, "paused-drop-0").is_some_and(|h| h.contains("502")), "Drop says what it does");
            press(&mut rt, "paused-edit-0");
            assert!(rt.find("paused-no-request-body").is_some(), "a request's body can't be edited, and it says so");
            assert!(rt.find("paused-field-path").is_some());
            press(&mut rt, "paused-mode-answer");
            assert!(rt.find("paused-field-body").is_some() && rt.find("paused-field-path").is_none());
            press(&mut rt, "paused-continue-0");
            assert_eq!(rt.state.debug.requests.paused.take_release_request(), Some(("p1".into(), None)));
            assert!(rt.find("paused-continue-0").is_none(), "a hold being let go has no buttons");
        }

        /// A tunnel can't be mocked from: Mock stays dimmed and says why.
        #[test]
        fn mock_stays_dimmed_for_what_wasnt_decrypted() {
            let mut rt = runtime(crate::requests::network_scene);
            assert!(help(&rt, "detail-mock").is_some_and(|h| h.contains("Not decrypted")));
            press(&mut rt, "detail-mock");
            assert!(rt.state.debug.requests.mocks.editor.is_none());
        }

        /// Save and Remove change what the device's apps are answered, so each asks first: Cancel
        /// sets nothing, Yes queues the list it makes for `network_mock`.
        #[test]
        fn saving_and_removing_a_rule_ask_first() {
            use crate::debug::DebugAction::MockSet;
            let mut rt = runtime(crate::requests::network_inspected_scene);
            let existing = serde_json::json!({"id": "old", "match": {"host": "x.com"}, "respond": {"status": 404}});
            rt.update(|s, _| s.debug.requests.mocks.listed(&serde_json::json!({"rules": [existing.clone()]})));
            press(&mut rt, "detail-mock");
            rt.poll = None;
            press(&mut rt, "mock-save");
            assert!(rt.find("tool-confirm-sheet").is_some(), "asked");
            assert!(rt.state.actions.is_empty() && rt.state.debug.requests.mocks.take_set_request().is_none());
            press(&mut rt, "tool-confirm-cancel");
            assert!(rt.state.actions.is_empty());
            press(&mut rt, "mock-save");
            press(&mut rt, "tool-confirm-yes");
            let [crate::Action::Debug(MockSet(rules, expect))] = rt.state.actions.as_slice() else { panic!("{:?}", rt.state.actions) };
            assert_eq!(expect, std::slice::from_ref(&existing), "the list is built from, and checked against, what was listed");
            assert_eq!((rules.len(), rules[0]["id"].as_str()), (2, Some("old")), "the new rule joins the list");
            assert_eq!(rules[1]["match"]["path"], "/v1/feed");
            // Remove asks the same way and sends the list without the rule.
            rt.state.actions.clear();
            rt.update(|s, _| s.debug.requests.mocks.editor = None);
            settle(&mut rt);
            press(&mut rt, "mock-remove-0");
            assert!(rt.find("tool-confirm-sheet").is_some() && rt.state.actions.is_empty());
            press(&mut rt, "tool-confirm-yes");
            assert_eq!(rt.state.actions, [crate::Action::Debug(MockSet(vec![], vec![existing.clone()]))]);
        }

        /// #1866: every multi-line field of the mock editor, the paused view's form and the
        /// breakpoint editor is an editable text area in the accessibility tree (role, label,
        /// value, SetValue), in a scroll area keyed for it, and a screen reader's or automation's
        /// SetValue lands in the form.
        #[test]
        fn multi_line_fields_are_editable_text_areas_for_accessibility() {
            use rune::accesskit::{Action, ActionData, Role};
            type Read = fn(&State) -> String;
            /// A scene, the field's key, its scroll area's key, its label, and how to read its text.
            type Case = (fn(&mut State), &'static str, &'static str, &'static str, Read);
            let cases: [Case; 6] = [
                (
                    crate::requests::network_mocks_scene,
                    "mock-field-headers",
                    "mock-scroll-headers",
                    "Response headers, Name: value a line",
                    |s| s.debug.requests.mocks.editor.as_ref().map(|e| e.headers.text.clone()).unwrap_or_default(),
                ),
                (crate::requests::network_mocks_scene, "mock-field-body", "mock-scroll-body", "Response body", |s| {
                    s.debug.requests.mocks.editor.as_ref().map(|e| e.body.text.clone()).unwrap_or_default()
                }),
                (
                    crate::requests::network_paused_scene,
                    "paused-field-response-headers",
                    "paused-scroll-response-headers",
                    "Response headers, Name: value a line",
                    |s| s.debug.requests.paused.editor.as_ref().map(|e| e.response_headers.text.clone()).unwrap_or_default(),
                ),
                (crate::requests::network_paused_scene, "paused-field-body", "paused-scroll-body", "Response body", |s| {
                    s.debug.requests.paused.editor.as_ref().map(|e| e.body.text.clone()).unwrap_or_default()
                }),
                (
                    crate::breakpoint_rules::network_breakpoints_edit_scene,
                    "bp-rule-field-headers",
                    "bp-rule-scroll-headers",
                    "Request headers, Name: pattern a line",
                    |s| s.debug.requests.breakpoint_rules.editor.as_ref().map(|e| e.headers.text.clone()).unwrap_or_default(),
                ),
                (
                    crate::breakpoint_rules::network_breakpoints_edit_scene,
                    "bp-rule-field-query",
                    "bp-rule-scroll-query",
                    "Query parameters, name=pattern a line",
                    |s| s.debug.requests.breakpoint_rules.editor.as_ref().map(|e| e.query.text.clone()).unwrap_or_default(),
                ),
            ];
            for (scene, key, scroll, label, read) in cases {
                let mut rt = runtime(scene);
                rt.poll = None;
                let tree = rt.accessibility_tree();
                let node = |id: &str| tree.nodes.iter().find(|(_, n)| n.author_id() == Some(id)).map(|(_, n)| n.clone());
                let field = node(key).unwrap_or_else(|| panic!("{key} is in the accessibility tree"));
                assert_eq!(field.role(), Role::MultilineTextInput, "{key}");
                assert_eq!(field.label(), Some(label), "{key}");
                assert!(field.supports_action(Action::SetValue) && field.supports_action(Action::Focus), "{key} is editable");
                assert_eq!(field.value().unwrap_or_default(), read(&rt.state), "{key} reads its text");
                let area = node(scroll).unwrap_or_else(|| panic!("{scroll} is in the accessibility tree"));
                assert_eq!(area.role(), Role::ScrollView, "{scroll}");
                let typed = "x-typed: by a screen reader\nx-two: lines";
                assert!(rt.accessibility_action(key, Action::SetValue, Some(ActionData::Value(typed.into()))), "{key} takes SetValue");
                settle(&mut rt);
                assert_eq!(read(&rt.state), typed, "{key}'s SetValue reaches the form");
            }
        }

        /// #1866: the breakpoint editor. Its toggle opens the section and lists; Break in a
        /// request's detail fills the form; Save asks first and Yes queues `network_breakpoints`
        /// with the list built from what was listed; Remove does the same without the rule.
        #[test]
        fn the_breakpoint_editor_builds_network_breakpoints_and_asks_first() {
            use crate::debug::DebugAction::BreakpointSet;
            let mut rt = runtime(crate::requests::network_inspected_scene);
            rt.poll = None;
            assert!(rt.find("bp-rules").is_none(), "closed until asked for");
            press(&mut rt, "requests-breakpoints");
            assert!(rt.find("bp-rules").is_some() && rt.find("bp-rules-empty").is_some());
            assert!(rt.state.debug.requests.breakpoint_rules.take_list_request(), "opening lists the rules");
            press(&mut rt, "detail-break");
            assert!(rt.find("bp-rule-form").is_some() && rt.find("bp-rule-field-path").is_some());
            assert!(help(&rt, "bp-rule-save").is_some_and(|h| h.contains("haven't been listed")), "Save waits for a listing");
            let pay = serde_json::json!({"id": "pay", "match": {"method": "POST", "path": "/v1/pay"}});
            rt.update(|s, _| {
                s.debug
                    .requests
                    .breakpoint_rules
                    .listed(&serde_json::json!({"paused": [], "breakpoints": [pay.clone()], "inspecting": true}))
            });
            settle(&mut rt);
            press(&mut rt, "bp-rule-on-response");
            press(&mut rt, "bp-rule-save");
            assert!(rt.find("tool-confirm-sheet").is_some() && rt.state.actions.is_empty(), "asked, nothing sent");
            press(&mut rt, "tool-confirm-cancel");
            assert!(rt.state.actions.is_empty());
            press(&mut rt, "bp-rule-save");
            press(&mut rt, "tool-confirm-yes");
            let [crate::Action::Debug(BreakpointSet(rules))] = rt.state.actions.as_slice() else { panic!("{:?}", rt.state.actions) };
            assert_eq!(rules.len(), 2, "{rules:?}");
            assert_eq!(rules[0], pay, "what was listed stays as it was");
            assert_eq!((rules[1]["id"].as_str(), rules[1]["on"].as_str()), (Some("bp-1"), Some("response")));
            assert_eq!(rules[1]["match"]["path"], "/v1/feed", "the query is left out");
            assert_eq!(rules[1]["match"]["method"], "GET");
            assert_eq!(crate::breakpoint_rules::params(rules)["rules"], serde_json::json!(rules));
            // Remove asks the same way and sends the list without the rule.
            rt.state.actions.clear();
            rt.update(|s, _| s.debug.requests.breakpoint_rules.editor = None);
            settle(&mut rt);
            press(&mut rt, "bp-rule-remove-0");
            assert!(rt.find("tool-confirm-sheet").is_some() && rt.state.actions.is_empty());
            press(&mut rt, "tool-confirm-yes");
            assert_eq!(rt.state.actions, [crate::Action::Debug(BreakpointSet(vec![]))]);
        }

        /// The breakpoint form says why Save can't go, and Edit opens an existing rule's form.
        #[test]
        fn the_breakpoint_form_refuses_and_edits_in_place() {
            let mut rt = runtime(crate::breakpoint_rules::network_breakpoints_scene);
            rt.poll = None;
            assert!(rt.find("bp-rule-0").is_some() && rt.find("bp-rule-1").is_some());
            rt.update(|s, _| {
                if let Some(e) = s.debug.requests.breakpoint_rules.editor.as_mut() {
                    e.timeout = rune::TextEdit::new("999999");
                }
            });
            settle(&mut rt);
            press(&mut rt, "bp-rule-save");
            assert!(rt.find("tool-confirm-sheet").is_none() && rt.find("bp-rule-form-error").is_some(), "it says why");
            press(&mut rt, "bp-rule-edit-1");
            let e = rt.state.debug.requests.breakpoint_rules.editor.as_ref().expect("the form");
            assert_eq!(e.replaces.as_deref(), Some("me"));
            assert!(rt.find("bp-rule-field-headers").is_some());
        }

        /// The editor's rows sit apart (#1204): the response body's box holds its text, the Save and
        /// Cancel row is under it and inside the section, and the request table starts below the
        /// section, however tall the body is.
        #[test]
        fn the_mock_form_and_the_table_do_not_overlap() {
            fn bottom(r: [f32; 4]) -> f32 {
                r[1] + r[3]
            }
            for long_body in [false, true] {
                let mut rt = runtime(crate::requests::network_mocks_scene);
                if long_body {
                    rt.update(|s, _| {
                        if let Some(e) = s.debug.requests.mocks.editor.as_mut() {
                            e.body = rune::TextEdit::new((0..40).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n"));
                        }
                    });
                    settle(&mut rt);
                }
                let els = rt.elements();
                let rect = |key: &str| els.iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("{key}")).rect;
                let (body, fields, actions, save, section, table) = (
                    rect("mock-box-body"),
                    rect("mock-fields"),
                    rect("mock-form-actions"),
                    rect("mock-save"),
                    rect("mocks"),
                    rect("requests-scroll"),
                );
                assert!(bottom(fields) <= actions[1] + 0.5, "the fields {fields:?} run into the Save row {actions:?}");
                assert!(bottom(save) <= bottom(section) + 0.5, "Save {save:?} sits inside the section {section:?}");
                assert!(bottom(section) <= table[1] + 0.5, "the section {section:?} ends above the table {table:?}");
                assert!(table[3] >= super::TABLE_MIN_H - 0.5, "the table keeps its rows: {table:?}");
                // The text is held by a viewport inside the box, which scrolls it rather than
                // letting it run past, and the box stops growing at a few lines.
                let held = els.iter().any(|e| {
                    e.key.as_deref() == Some("mock-scroll-body") && e.rect[1] >= body[1] - 0.5 && bottom(e.rect) <= bottom(body) + 0.5
                });
                assert!(held, "the body's text is clipped to its box {body:?}");
                assert!(body[3] <= 6.0 * 20.0 + 16.0, "the box is bounded: {body:?}");
                let (x, y) = rt.find("mock-save").expect("Save is on screen");
                assert!(y < 870.0 && x < 1240.0, "Save is inside the window");
            }
        }

        /// Save and Remove are dimmed, and say why, until a listing has answered and again after one
        /// failed: the rules shown then are no basis for a change (#1209).
        #[test]
        fn save_and_remove_wait_for_a_listing() {
            let mut rt = runtime(crate::requests::network_inspected_scene);
            press(&mut rt, "detail-mock");
            rt.poll = None;
            assert!(help(&rt, "mock-save").is_some_and(|h| h.contains("haven't been listed")));
            press(&mut rt, "mock-save");
            assert!(rt.find("tool-confirm-sheet").is_none() && rt.state.actions.is_empty(), "nothing to base a change on");
            let old = serde_json::json!({"id": "old", "respond": {"status": 404}});
            rt.update(|s, _| s.debug.requests.mocks.listed(&serde_json::json!({"rules": [old.clone()]})));
            settle(&mut rt);
            assert!(help(&rt, "mock-save").is_none() && help(&rt, "mock-remove-0").is_none());
            rt.update(|s, _| s.debug.requests.mocks.failed("proxy gone".into()));
            settle(&mut rt);
            assert!(help(&rt, "mock-save").is_some() && help(&rt, "mock-remove-0").is_some());
            press(&mut rt, "mock-save");
            press(&mut rt, "mock-remove-0");
            assert!(rt.find("tool-confirm-sheet").is_none() && rt.state.actions.is_empty());
        }

        /// A bad form says why and asks nothing.
        #[test]
        fn a_bad_form_says_why_and_asks_nothing() {
            let mut rt = runtime(crate::requests::network_inspected_scene);
            rt.update(|s, _| s.debug.requests.mocks.listed(&serde_json::json!({"rules": []})));
            press(&mut rt, "detail-mock");
            rt.update(|s, _| {
                if let Some(e) = s.debug.requests.mocks.editor.as_mut() {
                    e.status = rune::TextEdit::new("700");
                }
            });
            settle(&mut rt);
            press(&mut rt, "mock-save");
            assert!(rt.find("tool-confirm-sheet").is_none() && rt.find("mock-form-error").is_some());
        }

        /// A rule listed is shown with Edit and Remove, a flow a rule decided says which, and Edit
        /// opens the form on that rule.
        #[test]
        fn rules_and_mocked_responses_are_shown() {
            let mut rt = runtime(crate::requests::network_inspected_scene);
            rt.update(|s, _| {
                s.debug.requests.mocks.open = true;
                s.debug.requests.mocks.listed(&serde_json::json!({
                    "rules": [{"id": "slow", "match": {"host": "a.com"}, "respond": {"status": 503}, "delay_ms": 40}],
                }));
                let id = s.debug.requests.selected.expect("selected");
                if let Some(r) = s.debug.requests.rows.iter_mut().find(|r| r.id == id) {
                    r.mocked = Some("slow".into());
                }
            });
            settle(&mut rt);
            let text_of =
                |rt: &Runtime<State>, key: &str| rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).and_then(|e| e.text);
            assert!(rt.find("mock-rule-0").is_some() && rt.find("mock-edit-0").is_some() && rt.find("mock-remove-0").is_some());
            assert!(rt.find("requests-mocks").is_some());
            rt.update(|s, _| s.debug.requests.selected = None);
            rt.update(|s, _| {
                let id = s.debug.requests.rows.iter().find(|r| r.mocked.is_some()).expect("mocked").id;
                s.debug.requests.select(id);
                s.debug.requests.detail = crate::requests::Detail::Overview;
            });
            settle(&mut rt);
            assert_eq!(text_of(&rt, "detail-mocked").as_deref(), Some("rule slow"));
            press(&mut rt, "mock-edit-0");
            let e = rt.state.debug.requests.mocks.editor.as_ref().expect("form");
            assert_eq!((e.id.text.as_str(), e.status.text.as_str(), e.delay.text.as_str()), ("slow", "503", "40"));
        }

        /// Nothing captured yet, and a listing that failed: each says so, the failure with Retry.
        #[test]
        fn the_empty_and_error_states() {
            fn open(s: &mut State) {
                crate::demo(s);
                s.prefs.current.pane = Some(PaneId::Network);
            }
            let mut rt = runtime(open);
            assert!(rt.find("requests-empty").is_some() && rt.find("requests-header").is_none());
            rt.update(|s, _| s.debug.requests.error = Some("adb: device offline".into()));
            settle(&mut rt);
            assert!(rt.find("requests-error").is_some());
            rt.poll = None;
            press(&mut rt, "requests-retry");
            assert_eq!(rt.state.actions, [crate::Action::Debug(crate::debug::DebugAction::Reload)]);
        }

        // ----- the row menu (#2021) -------------------------------------------------------------

        use crate::registry::testing as t;
        use crate::requests::{Source, replayable};

        const MENU: &str = "requests-row-menu";

        /// The inspected scene's decrypted feed request: everything on the menu can be picked.
        fn feed(rt: &Runtime<State>) -> u64 {
            let rows = &rt.state.debug.requests.rows;
            rows.iter().find(|r| r.path.as_deref() == Some("/v1/feed?page=2")).expect("the feed request").id
        }

        /// Where the left end of row `key` is: the table is wider than the sidebar, so a row's middle
        /// may be scrolled out of view.
        fn row_start(rt: &Runtime<State>, key: &str) -> (f32, f32) {
            // Where it is drawn, which the scrolling moves from where it is laid out.
            let at = |k: &str| rt.presented(k).unwrap_or_else(|| panic!("{k} is built")).0;
            (at("requests-scroll")[0] + 12.0, at(key)[1] + at(key)[3] / 2.0)
        }

        fn click_row(rt: &mut Runtime<State>, key: &str) {
            let (x, y) = row_start(rt, key);
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            settle(rt);
        }

        fn right_click_row(rt: &mut Runtime<State>, key: &str) {
            let (x, y) = row_start(rt, key);
            rt.secondary_down(x, y);
            rt.secondary_up(x, y);
            settle(rt);
        }

        /// The inspected scene with its selection dropped: the detail is closed, so the whole table
        /// is in view and every row can be reached with the pointer.
        fn table_only() -> Runtime<State> {
            let mut rt = runtime(crate::requests::network_inspected_scene);
            rt.update(|s, _| s.debug.requests.selected = None);
            settle(&mut rt);
            rt
        }

        fn menu_target(rt: &Runtime<State>) -> Option<u64> {
            rt.state.debug.requests.menu.as_ref().map(|m| m.target)
        }

        #[test]
        fn a_right_click_opens_the_rows_menu() {
            let mut rt = table_only();
            assert!(rt.find(MENU).is_none());
            let id = feed(&rt);
            right_click_row(&mut rt, &format!("request-{id}"));
            assert_eq!(menu_target(&rt), Some(id));
            assert!(rt.find(MENU).is_some());
            for item in ["copy-url", "copy-curl", "break", "mock"] {
                assert!(rt.find(&format!("{MENU}-{item}")).is_some(), "{item}");
            }
            assert_eq!(rt.state.debug.requests.selected, None, "the menu doesn't select the row");
        }

        /// Shift+F10 and the Menu key open the focused row's menu, as a right click does.
        #[test]
        fn shift_f10_and_the_menu_key_open_a_focused_rows_menu() {
            let mut rt = table_only();
            let other = rt.state.debug.requests.rows.iter().find(|r| r.id != feed(&rt)).expect("another row").id;
            // Pressing a row focuses it (and selects it); neither opens a menu.
            click_row(&mut rt, &format!("request-{other}"));
            assert_eq!(menu_target(&rt), None);
            t::chord(&mut rt, rune::Key::Function(10), true, false);
            assert_eq!(menu_target(&rt), Some(other), "Shift+F10");
            t::key(&mut rt, rune::Key::Escape);
            assert_eq!(menu_target(&rt), None, "Escape closes it");
            t::key(&mut rt, rune::Key::ContextMenu);
            assert_eq!(menu_target(&rt), Some(other), "the Menu key");
        }

        #[test]
        fn escape_closes_the_menu_and_a_letter_picks() {
            let mut rt = table_only();
            let id = feed(&rt);
            right_click_row(&mut rt, &format!("request-{id}"));
            t::key(&mut rt, rune::Key::Escape);
            assert_eq!(menu_target(&rt), None);
            right_click_row(&mut rt, &format!("request-{id}"));
            let clipboard = rune::clipboard::memory();
            rt.use_clipboard(&clipboard);
            t::typed(&mut rt, "u");
            assert_eq!(menu_target(&rt), None, "a pick closes the menu");
            assert_eq!(clipboard.content().map(|c| c.text().to_owned()).as_deref(), Some("https://api.example.com/v1/feed?page=2"));
        }

        #[test]
        fn copy_url_and_copy_as_curl_copy_without_credentials() {
            let mut rt = table_only();
            let id = feed(&rt);
            rt.update(|s, _| {
                let r = s.debug.requests.rows.iter_mut().find(|r| r.id == id).expect("row");
                r.full_url = Some("https://api.example.com/v1/feed?page=2&api_key=hunter2".into());
                r.request_headers.push(("Authorization".into(), "Bearer s3cret".into()));
                r.request_headers.push(("Content-Length".into(), "0".into()));
            });
            let clipboard = rune::clipboard::memory();
            rt.use_clipboard(&clipboard);
            let copied = || clipboard.content().map(|c| c.text().to_owned()).unwrap_or_default();
            right_click_row(&mut rt, &format!("request-{id}"));
            t::press(&mut rt, &format!("{MENU}-copy-curl"));
            let curl = copied();
            assert_eq!(
                curl,
                "curl -X GET 'https://api.example.com/v1/feed?page=2&api_key=[redacted]' -H 'accept: application/json' \
                 -H 'user-agent: Playground/1.0' -H 'Authorization: [redacted]'"
            );
            assert!(!curl.contains("hunter2") && !curl.contains("s3cret"));
            right_click_row(&mut rt, &format!("request-{id}"));
            t::press(&mut rt, &format!("{MENU}-copy-url"));
            assert_eq!(copied(), "https://api.example.com/v1/feed?page=2&api_key=[redacted]", "secret query values redacted, as in curl");
        }

        /// Break on this host opens the breakpoint form for the host alone; its Save asks first and
        /// then queues `network_breakpoints` with that rule.
        #[test]
        fn break_on_this_host_fills_the_breakpoint_form_and_saves_through_the_existing_call() {
            use crate::debug::DebugAction::BreakpointSet;
            let mut rt = table_only();
            rt.poll = None;
            let id = feed(&rt);
            right_click_row(&mut rt, &format!("request-{id}"));
            t::press(&mut rt, &format!("{MENU}-break"));
            assert_eq!(menu_target(&rt), None);
            let bp = &mut rt.state.debug.requests.breakpoint_rules;
            assert!(bp.open && bp.take_list_request(), "the section opens and lists");
            let rule = bp.editor.as_ref().expect("the form").rule().expect("a rule");
            assert_eq!(rule["match"], serde_json::json!({"host": "api.example.com"}), "the host, not the method or path");
            rt.update(|s, _| {
                s.debug.requests.breakpoint_rules.listed(&serde_json::json!({"paused": [], "breakpoints": [], "inspecting": true}))
            });
            settle(&mut rt);
            press(&mut rt, "bp-rule-save");
            press(&mut rt, "tool-confirm-yes");
            let [crate::Action::Debug(BreakpointSet(rules))] = rt.state.actions.as_slice() else { panic!("{:?}", rt.state.actions) };
            assert_eq!(rules.len(), 1);
            assert_eq!(rules[0]["match"], serde_json::json!({"host": "api.example.com"}));
        }

        /// A menu whose row leaves the list (the stream keeps only so many) closes with it.
        #[test]
        fn the_menu_closes_when_its_row_is_dropped() {
            let mut rt = table_only();
            let id = feed(&rt);
            right_click_row(&mut rt, &format!("request-{id}"));
            assert_eq!(menu_target(&rt), Some(id));
            rt.update(|s, _| {
                s.debug.requests.rows.retain(|r| r.id != id);
                s.debug.requests.settle();
            });
            settle(&mut rt);
            assert_eq!(menu_target(&rt), None);
            assert!(rt.find(MENU).is_none());
        }

        /// Mock this request opens the mock form filled from the request, as the detail's Mock does.
        #[test]
        fn mock_this_request_opens_the_mock_form() {
            let mut rt = table_only();
            rt.poll = None;
            let id = feed(&rt);
            right_click_row(&mut rt, &format!("request-{id}"));
            t::press(&mut rt, &format!("{MENU}-mock"));
            assert_eq!(menu_target(&rt), None);
            let mocks = &rt.state.debug.requests.mocks;
            assert!(mocks.open);
            let rule = mocks.editor.as_ref().expect("the form").rule().expect("a rule");
            assert_eq!((rule["match"]["method"].as_str(), rule["match"]["path"].as_str()), (Some("GET"), Some("/v1/feed")));
        }

        /// A request the proxy only tunneled can't be copied as curl, broken on or mocked, and the
        /// menu says why; its URL can still be copied, and a press on a dimmed item does nothing.
        #[test]
        fn a_tunnel_offers_only_its_url() {
            let mut rt = table_only();
            let tunnel =
                rt.state.debug.requests.rows.iter().find(|r| r.source == Source::Proxy && replayable(r).is_err()).expect("a tunnel").id;
            right_click_row(&mut rt, &format!("request-{tunnel}"));
            let items = &rt.state.debug.requests.menu.as_ref().expect("open").items;
            let why = |id: &str| items.iter().find(|i| i.id == id).and_then(|i| i.why.clone());
            assert_eq!(why("copy-url"), None);
            for id in ["copy-curl", "break", "mock"] {
                assert!(why(id).is_some_and(|w| w.contains("Not decrypted")), "{id}: {:?}", why(id));
            }
            t::press(&mut rt, &format!("{MENU}-break"));
            assert!(!rt.state.debug.requests.breakpoint_rules.open, "nothing opened");
        }
    }

    #[test]
    fn curl_quotes_single_quotes_and_leaves_pseudo_headers_out() {
        let mut st = Stream::default();
        demo(&mut st, false);
        let mut r = st.rows.iter().find(|r| r.full_url.is_some()).expect("a decrypted row").clone();
        r.method = "post".into();
        r.full_url = Some("https://a.test/it's".into());
        r.request_headers = vec![(":authority".into(), "a.test".into()), ("x-note".into(), "it's".into())];
        assert_eq!(curl(&r), r"curl -X POST 'https://a.test/it'\''s' -H 'x-note: it'\''s'");
    }

    #[test]
    fn status_colors_by_outcome() {
        let t = tok::theme(true);
        let mut st = Stream::default();
        demo(&mut st, false);
        let mut r = st.rows[0].clone();
        for (status, want) in [(200, green()), (304, yellow()), (404, red()), (503, red()), (0, red())] {
            r.status = Some(status);
            assert_eq!(outcome_color(&r, t), want, "{status}");
        }
        r.status = None;
        r.outcome = Outcome::Refused;
        assert_eq!(outcome_color(&r, t), red());
    }
}
