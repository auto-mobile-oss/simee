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
//!   is DNS.
//! - **Proxied connections** (`network_flows`, iOS with the shaping proxy on): each plain HTTP
//!   request or HTTPS tunnel through the proxy, with its method, bytes each way, duration and
//!   outcome. HTTPS isn't decrypted.
//!
//! Every column is on both platforms. A field simee can't fill yet shows "—", with a tooltip
//! saying why ([`Gap`]); the table, the detail's tabs and the controls never change by platform.
//! Listening sockets are left out: they aren't traffic.

use rune::tok::{self, Theme, radius, type_};
use rune::{Color, El, GrowthSpec, ScrollSpec, TextEdit, col, el, icon, row, text};
use serde_json::Value;
use sim_debug::net::Connection;
use sim_netshape::proxy::Flow;
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use crate::debug::{DebugAction, Queue, act, bytes};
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
}

impl Source {
    pub fn method(self) -> &'static str {
        match self {
            Source::Proxy => "network_flows",
            Source::Socket => "connections",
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
    /// The process that owns it; the proxy can't tell.
    pub app: Option<String>,
    pub pid: Option<i32>,
    /// GET, POST, CONNECT, SOCKS; a socket's transport (TCP, UDP).
    pub method: String,
    /// The transport under it.
    pub protocol: String,
    pub host: String,
    pub port: Option<u16>,
    /// The HTTP path and status, which no API returns yet.
    pub path: Option<String>,
    pub status: Option<u16>,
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
    last_seen_ms: u64,
}

impl Request {
    /// What the row's URL column shows: the scheme, host and port where simee knows them.
    pub fn url(&self) -> String {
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
    /// The tooltip for this gap on a row from `source`, on Android or iOS.
    pub fn why(self, source: Source, android: bool) -> &'static str {
        match (self, source, android) {
            (Gap::App, Source::Proxy, _) => "The shaping proxy sees connections, not the process that opened them",
            (Gap::App, Source::Socket, _) => "No process owns this socket that simee could read (another user's, without root)",
            (Gap::Path | Gap::Status, Source::Proxy, _) => {
                "The shaping proxy tunnels HTTPS without decrypting it and logs no HTTP response, so there's no path or status yet"
            }
            (Gap::Path | Gap::Status, Source::Socket, true) => {
                "Android: simee sees sockets, not HTTP requests, so there's no path or status yet"
            }
            (Gap::Path | Gap::Status, Source::Socket, false) => {
                "A socket, not a request: HTTP requests show with the shaping proxy on (Shape in the panel), without path or status yet"
            }
            (Gap::Size, Source::Socket, _) => {
                "No byte count for this socket (UDP sockets have none, and a TCP socket can close before it's read): the panel's Network section has bytes per app"
            }
            (Gap::Size, Source::Proxy, _) => "The proxy logged no byte counts for this connection",
            (Gap::Duration, _, _) => "Still open",
            (Gap::Protocol, _, _) => "The HTTP version isn't captured yet",
            (Gap::Headers, _, true) => "Android: simee doesn't capture HTTP requests yet, so there are no headers",
            (Gap::Headers, _, false) => "iOS: the shaping proxy doesn't read headers (HTTPS isn't decrypted), so there are none yet",
            (Gap::Body, _, true) => "Android: simee doesn't capture HTTP requests yet, so there are no bodies",
            (Gap::Body, _, false) => "iOS: the shaping proxy doesn't keep bodies (HTTPS isn't decrypted), so there are none yet",
            (Gap::Replay, _, _) => "Replay needs a captured request (method, URL, headers and body), which simee doesn't keep yet",
        }
    }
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
                continue;
            }
            self.flow_keys.insert(key);
            let category = match f.method.as_str() {
                m if m.eq_ignore_ascii_case("CONNECT") => Category::Https,
                "SOCKS" => Category::Socks,
                _ => Category::Http,
            };
            let (outcome, error) = match f.outcome.as_str() {
                "ok" => (Outcome::Ok, None),
                "refused" => (Outcome::Refused, Some("refused by the shaping profile".to_owned())),
                other => (Outcome::Failed, Some(other.strip_prefix("failed: ").unwrap_or(other).to_owned())),
            };
            let id = self.next();
            self.rows.push(Request {
                id,
                source: Source::Proxy,
                category,
                started_ms,
                opened_ms: None,
                whole_seconds: f.started_ms == 0,
                app: None,
                pid: None,
                method: f.method.clone(),
                protocol: "TCP".into(),
                host: f.host.clone(),
                port: Some(f.port),
                path: None,
                status: None,
                outcome,
                state: f.outcome.clone(),
                sent: Some(f.bytes_up),
                received: Some(f.bytes_down),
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
                // The same ends opened again are another socket, when the device times them apart.
                && r.opened_ms.zip(c.opened).is_none_or(|(a, b)| a == b)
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
                continue;
            }
            let (host, port) = split_addr(&c.remote);
            let udp = c.protocol.to_ascii_uppercase().starts_with("UDP");
            let category = match (port, udp) {
                (Some(53), _) => Category::Dns,
                (_, true) => Category::Udp,
                _ => Category::Tcp,
            };
            let id = self.next();
            self.rows.push(Request {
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

    /// A row's press: selects it, or clears the selection when it's the one selected.
    pub fn select(&mut self, id: u64) {
        self.selected = if self.selected == Some(id) { None } else { Some(id) };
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
const STATUS: usize = 2;
const ERROR: usize = 9;

const ROW_H: f32 = 22.0;
const DASH: &str = "—";

/// The request detail's height with room, and the least a short window squeezes it to (its tabs
/// and two lines; its body scrolls): the table above keeps its header and three rows
/// ([`TABLE_MIN_H`]) even at the 560-point minimum window.
const DETAIL_H: f32 = 230.0;
const DETAIL_MIN_H: f32 = 84.0;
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

/// The colour of a row's outcome: an HTTP status by its class (2xx green, 3xx yellow, 4xx and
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

fn cell(value: String, w: f32, color: Color, why: Option<&'static str>) -> El {
    let c = text(value).font(type_::MONO_CAPTION).color(color).truncate().w(w).min_w(w).pr(8.0);
    match why {
        Some(why) => c.help(why.to_owned()),
        None => c,
    }
}

fn header(t: Theme) -> El {
    let mut r = row().key("requests-header").h(ROW_H).center_y().fill(crate::panes::pane_fill(t)).sticky_top(0.0);
    for (name, w) in COLUMNS {
        r = r.child(text(name.to_owned()).font(type_::SECTION).color(t.text_secondary).w(w).min_w(w).pr(8.0).truncate());
    }
    r
}

fn table_row<S: Streams>(r: &Request, selected: bool, utc_offset: i64, android: bool, t: Theme) -> El {
    let color = outcome_color(r, t);
    let id = r.id;
    let mut line = row()
        .key(format!("request-{}", r.id))
        .role("row")
        .label(format!("{} {} {}", r.method, r.url(), r.outcome.label()))
        .checked(selected)
        .h(ROW_H)
        .center_y()
        .radius(radius::SM)
        .hover(t.hover)
        .on_press(move |s: &mut S| s.requests().select(id));
    if selected {
        line = line.fill(tok::accent(0, true).alpha(0.35));
    }
    for (col_i, ((value, why), (_, w))) in cells(r, utc_offset, android).into_iter().zip(COLUMNS).enumerate() {
        let tone = match col_i {
            0 => t.text_secondary,
            STATUS => color,
            ERROR => red(),
            _ if why.is_some() => t.text_secondary,
            _ => t.text,
        };
        line = line.child(cell(value, w, tone, why));
    }
    line
}

/// What the view says above the table: what this platform's rows are.
pub fn coverage(android: bool) -> &'static str {
    if android {
        "Sockets, by app. No HTTP capture on Android yet: no status, path, headers or bodies."
    } else {
        "Sockets, by process, and requests through the shaping proxy. HTTPS isn't decrypted: no status, path, headers or bodies yet."
    }
}

fn filter_tabs<S: Streams>(st: &Stream, t: Theme) -> El {
    let counts = st.counts();
    let mut bar = row().key("requests-filters").w_full().gap(4.0).flex_wrap();
    let tab = |key: String, label: String, on: bool, mark: bool| {
        let mut b = row()
            .key(key)
            .role("tab")
            .label(label.clone())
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
        tab("requests-filter-all".into(), format!("All {}", st.rows.len()), st.filter.is_none(), false)
            .on_press(|s: &mut S| s.requests().set_filter(None)),
    );
    for (c, n) in counts.into_iter().filter(|(_, n)| *n > 0) {
        bar = bar.child(
            tab(format!("requests-filter-{}", c.id()), format!("{} {n}", c.label()), st.filter == Some(c), st.unseen(c))
                .on_press(move |s: &mut S| s.requests().set_filter(Some(c))),
        );
    }
    bar
}

fn note(key: &str, line: &str, t: Theme) -> El {
    text(line.to_owned()).key(key.to_owned()).font(type_::BODY).color(t.text_secondary).wrap()
}

/// The Network requests view: the search, the category tabs, the table (scrolling both ways, its
/// header kept on top, following new rows at the bottom) and, under it, the selected row's
/// detail or the hint to select one. `android` picks the words for what that platform can't see.
pub fn view<S: Streams>(st: &Stream, android: bool, t: Theme) -> El {
    let search = rune::text_input(&st.search, type_::BODY)
        .key("requests-search")
        .label("Search requests")
        .single_line()
        .placeholder("Search host, app, method or status", t.text_secondary)
        .color(t.text)
        .w_full()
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
        .child(search)
        .child(filter_tabs::<S>(st, t));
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
    let mut table = col().key("requests-table").child(header(t));
    if count == 0 {
        table = table.child(note("requests-no-match", "No requests match", t).pt(6.0));
    } else {
        table = table.child(
            col()
                .key("requests-rows")
                .w(TABLE_W)
                .growth(GrowthSpec::default())
                .virtual_rows(
                    count,
                    ROW_H,
                    |s: &S, i| Cow::Owned(format!("request-{}", s.stream().row_at(i).id)),
                    move |s: &S, i| {
                        let r = s.stream().row_at(i);
                        table_row::<S>(r, selected == Some(r.id), utc_offset, android, t)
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
        Some(r) => detail::<S>(r, st.detail, st.utc_offset, android, t),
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

fn detail<S: Streams>(r: &Request, tab: Detail, utc_offset: i64, android: bool, t: Theme) -> El {
    // The tabs wrap onto a second line rather than run past the sidebar's edge at its narrowest
    // (#662: 280 points in a 1000-point window); Run and Close keep their place at the end.
    let mut list =
        row().key("detail-tablist").role("tablist").label("Request detail").focus_group().grow(1.0).min_w(0.0).gap(4.0).flex_wrap();
    for d in Detail::ALL {
        let on = d == tab;
        list = list.child(
            row()
                .key(format!("detail-tab-{}", d.id()))
                .role("tab")
                .label(d.label())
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
    let replay = Gap::Replay.why(r.source, android);
    let tabs = row()
        .key("detail-tabs")
        .w_full()
        .gap(4.0)
        .child(list)
        .child(crate::view::toggle_button("detail-run", &icons::PLAY, "Run (replay)", false, Some(replay), t))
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
                .child(field("protocol", "Protocol", Some(format!("{} · HTTP version not captured", r.protocol)), why(Gap::Protocol), t))
                .child(field("category", "Category", Some(r.category.label().to_owned()), "", t))
                .child(field("state", "State", Some(r.state.clone()), "No state", t))
                .child(field("local", "Local", r.local.clone(), "The proxy doesn't see the device's end", t))
                .child(field("remote", "Remote", r.remote.clone(), "", t))
                .child(field("source", "From", Some(format!("simee {}", r.source.method().replace('_', "-"))), "", t))
        }
        Detail::Headers => col()
            .w_full()
            .gap(4.0)
            .child(text("REQUEST HEADERS").font(type_::SECTION).color(t.text_secondary))
            .child(note("detail-request-headers", "No headers captured", t).help(why(Gap::Headers).to_owned()))
            .child(text("RESPONSE HEADERS").font(type_::SECTION).color(t.text_secondary).pt(4.0))
            .child(note("detail-response-headers", "No headers captured", t).help(why(Gap::Headers).to_owned()))
            .child(note("detail-headers-why", why(Gap::Headers), t).font(type_::LABEL)),
        Detail::Request | Detail::Response => {
            let (title, size) = if tab == Detail::Request { ("REQUEST BODY", r.sent) } else { ("RESPONSE BODY", r.received) };
            let moved = size.map_or_else(String::new, |n| format!(" ({} moved)", bytes(n)));
            col()
                .w_full()
                .gap(4.0)
                .child(text(title).font(type_::SECTION).color(t.text_secondary))
                .child(note("detail-body", &format!("No body captured{moved}"), t).help(why(Gap::Body).to_owned()))
                .child(note("detail-body-why", why(Gap::Body), t).font(type_::LABEL))
        }
    };
    col().key("request-detail").w_full().h(DETAIL_H).shrink().min_h(DETAIL_MIN_H).gap(6.0).child(tabs).child(
        col().key("detail-body-scroll").w_full().child(body).scroll(ScrollSpec { stick_bottom: false }).shrink().grow(1.0).min_h(0.0),
    )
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
    };
    if !android {
        st.merge_flows(&[
            flow(0, "CONNECT", "api.example.com", 443, "ok", 2_400, 48_200, 312),
            flow(1, "GET", "images.example.com", 80, "ok", 410, 182_000, 840),
            flow(3, "CONNECT", "telemetry.example.net", 443, "refused", 0, 0, 0),
            flow(4, "CONNECT", "cdn.example.org", 443, "failed: connection reset by peer", 512, 0, 1_204),
        ]);
    }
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

#[cfg(test)]
mod tests {
    use super::*;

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
        assert!(n(&st, Category::Https) == 3 && n(&st, Category::Http) == 1 && n(&st, Category::Dns) == 1, "{:?}", st.counts());
        assert!(st.unseen(Category::Dns), "never looked at");
        st.set_filter(Some(Category::Dns));
        assert_eq!(st.shown().len(), 1);
        st.set_filter(None);
        assert!(!st.unseen(Category::Dns), "looked at");
        st.search = TextEdit::new("example.com");
        assert_eq!(st.shown().iter().map(|r| r.host.as_str()).collect::<Vec<_>>(), ["api.example.com", "images.example.com"]);
        st.search = TextEdit::new("REFUSED");
        assert_eq!(st.shown().len(), 1, "the outcome and error are searched");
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
                // No status yet anywhere: the outcome stands in, with the reason.
                assert!(c[STATUS].1.is_some() && c[STATUS].0 == r.outcome.label());
                assert_eq!(COLUMNS.map(|(n, _)| n)[..7], ["Time", "Method", "Status", "Host", "Path", "Size", "Duration"]);
            }
        }
        let mut st = Stream::default();
        demo(&mut st, true);
        assert!(st.rows.iter().all(|r| r.source == Source::Socket), "Android has sockets only");
        assert!(Gap::Headers.why(Source::Socket, true).starts_with("Android"));
        assert!(Gap::Headers.why(Source::Proxy, false).starts_with("iOS"));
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
            let mut rt = runtime(crate::network_scene);
            assert_eq!(crate::sidebar::on_screen(&rt.state), Some(PaneId::Network));
            let n = rt.state.debug.requests.rows.len();
            let ids: Vec<u64> = rt.state.debug.requests.rows.iter().map(|r| r.id).collect();
            let id = move |i: usize| ids[i];
            for i in 0..n {
                assert!(rt.find(&format!("request-{}", id(i))).is_some(), "row {i}");
            }
            assert!(rt.find("requests-header").is_some() && rt.find("request-detail").is_some());
            assert!(help(&rt, "detail-run").is_some_and(|h| h.contains("Replay")), "Run says why it can't");
            assert!(help(&rt, "detail-status").is_some_and(|h| h.contains("HTTPS")), "Status says why it's empty");
            assert!(rt.find("detail-url").is_some() && rt.find("detail-request-size").is_some());
            press(&mut rt, "detail-tab-headers");
            assert!(rt.find("detail-request-headers").is_some() && rt.find("detail-response-headers").is_some());
            press(&mut rt, "detail-tab-response");
            assert!(rt.find("detail-body").is_some());
            press(&mut rt, "detail-close");
            assert!(rt.find("request-detail").is_none() && rt.find("requests-hint").is_some(), "select a request…");
            // The row is wider than the pane (it scrolls sideways): press its start, in view.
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

        /// A full stream builds a screenful of rows, not all 2000, and a selection still shows.
        #[test]
        fn a_full_stream_builds_only_the_rows_in_view() {
            fn full(s: &mut State) {
                crate::network_scene(s);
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

        /// Android: the same columns, tabs and controls, its gaps explained in Android's words.
        #[test]
        fn android_has_the_same_view() {
            let rt = runtime(crate::network_android_scene);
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
            assert!(help(&rt, "detail-path").is_some_and(|h| h.starts_with("Android")));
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
    }

    #[test]
    fn status_colours_by_outcome() {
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
