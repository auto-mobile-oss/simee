//! A shaping HTTP proxy for one device. An iOS device is pointed at it through its own
//! `configd_sim` (see `crate::device_proxy`), so every proxy-aware client in the device uses it:
//! URLSession, WebKit (whose networking extension can't be injected) and system daemons; an
//! Android guest through its global HTTP proxy setting while HTTPS inspection is on. HTTPS goes
//! through `CONNECT` tunnels and is shaped without being decrypted; each tunnel is logged by host.
//!
//! With an inspector set (`Proxy::set_inspector`, the `inspect` feature), `CONNECT` tunnels are
//! decrypted with the host's simee CA and each HTTP/1.1 or HTTP/2 request in them is logged as its
//! own flow, with its status, URL, headers and (up to the inspector's limit) bodies; plain HTTP
//! requests are logged the same way. Without one, nothing is decrypted, and of plain HTTP only
//! each request's head is read, to send it to the origin it names (`crate::plain`, #1823).
//!
//! # Overhead budget (#208)
//!
//! With no limits set the proxy should cost a device next to nothing. `scripts/bench/proxy.sh`
//! (the `proxy_bench` example) measures it on loopback, direct against proxied in one process,
//! and these are the most the proxy may add, unshaped and with inspection off. The HTTPS
//! inspector (#182) is held to the same budget once it is measured the same way.
//!
//! | Measure | Budget | Linux VM, 2026-12-02 (direct → proxied, median of 5) |
//! | --- | --- | --- |
//! | New connection to the first byte (`CONNECT` and its `200` first), p50 | +0.25 ms | 0.067 → 0.192 ms |
//! | Small request on a new connection (absolute form), p50 | +0.25 ms | 0.093 → 0.227 ms |
//! | 64-byte round trip in an open tunnel, p50 | +50 µs | 31 → 62 µs |
//! | Throughput down one tunnel | at least 75% of direct | 2935 → 3231 MB/s |
//! | Host CPU per MB moved | +0.5 ms | 0.47 → 0.64 ms |
//! | Requests per second, 8 clients, a new connection each | at least 25% of direct | 10265 → 3064 |
//!
//! Those numbers are from a 4-core x86_64 Linux VM (`proxy.sh --rounds 5`), not a published row;
//! docs/benchmarks.md takes one from a quiet Mac. Before this budget the relay read 16 KiB at a
//! time, eight times the system calls of the direct path for a bulk transfer: 1140 MB/s and +0.94
//! ms of CPU per MB on the same VM. It now grows its reads to 256 KiB while they fill and no rate
//! applies (`RELAY_MAX`). The next cost is per connection: a thread for the connection and one
//! more for its second direction, which caps new connections at about a third of direct.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::Profile;
use crate::capture::{Body, Watcher};

/// One proxied connection, or (with inspection on) one request.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Flow {
    /// Unix seconds when it started.
    pub started: u64,
    /// Unix milliseconds when it started, at full precision (0 from a proxy that predates it).
    #[serde(default)]
    pub started_ms: u64,
    /// The host's monotonic clock (`sim_hostclock::mono_ns`) when it started: the stamp a
    /// recording places it with. Not serialized (the listings and HAR are unchanged), so 0 from
    /// another process's proxy.
    #[serde(skip)]
    pub started_mono_ns: u64,
    /// This proxy's running count of the flows it has logged, from 1: with `started_ms`, a flow's
    /// identity, so identical retries within a second stay distinct (0 from a proxy that
    /// predates it).
    #[serde(default)]
    pub seq: u64,
    /// Which proxy instance logged it: a number fixed when the proxy starts and different for
    /// every start, so a reader can tell a restart (numbers begin again) from a log that only
    /// aged (0 from a proxy that predates it).
    #[serde(default)]
    pub proxy_id: u64,
    pub method: String,
    pub host: String,
    pub port: u16,
    /// `ok`, `refused` (offline or loss), or `failed: <error>`.
    pub outcome: String,
    pub bytes_up: u64,
    pub bytes_down: u64,
    pub millis: u64,
    // What inspection adds (#182). Every field is optional: a proxy without inspection, or one
    // that predates it, sends none of them, and a reader takes their absence as unknown.
    /// The HTTP status of the response.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    /// `https` or `http`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scheme: Option<String>,
    /// The request's path and query.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// `http/1.1` or `h2`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<String>,
    /// Header fields as sent, in order, as `[name, value]` pairs (HTTP/2's pseudo-headers are the
    /// method, path and status instead).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub request_headers: Vec<(String, String)>,
    /// How many of `request_headers`' last fields came as trailers (after the body), not in the
    /// head: a replay leaves them out (0 from a proxy that predates it).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub request_trailers: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub response_headers: Vec<(String, String)>,
    /// Body bytes each way (after chunking is undone), whether or not the body is kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_body_size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_body_size: Option<u64>,
    /// The response's `Content-Type`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    /// Milliseconds from the start to the response's head.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttfb_ms: Option<u64>,
    /// The bodies, cut at the inspector's limit: only in a listing that asks for them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_body: Option<Body>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_body: Option<Body>,
    /// How inspection saw it: `decrypted` (a request read inside an HTTPS tunnel), `plain` (a
    /// plain HTTP request), `pinned` (the app refused simee's certificate, so this host's tunnels
    /// pass through undecrypted from then on) or `passthrough` (tunneled undecrypted;
    /// `inspect_note` says why). Absent while inspection is off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inspect: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inspect_note: Option<String>,
    /// The mock rule that answered the request instead of the origin, or changed it on its way
    /// (#708): its `id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mocked: Option<String>,
    /// What a breakpoint did to the request or its response (#709): how long it held it and how
    /// it let go (edited, released as it was, or timed out and released as it was).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub breakpoint: Option<String>,
    /// The WebSocket frames of an upgraded connection (messages, with their fragments joined), in
    /// order, the newest `MAX_FRAMES` at most. The flow is logged at the `101` and gains frames
    /// while the socket is open. Payloads only in a listing that asks for bodies.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ws_frames: Vec<crate::ws::WsFrame>,
    /// Older frames dropped to keep the newest.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub ws_dropped: u64,
    /// Whether the WebSocket this flow upgraded to is still open (more frames may come).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ws_open: bool,
    /// Only in a listing: the frame number to ask for next (`ws_dropped` plus the frames the log
    /// holds), the cursor of `network_flows`' `frames_after`.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub ws_next: u64,
    /// The client's own (device-side) port on its connection to this proxy (#650): what a
    /// `connections` socket's local port is joined on to name the process behind the flow.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_port: Option<u16>,
    /// The process that opened the connection, once the API joined it to the device's sockets
    /// (`network_flows`, #650). Absent when no live socket matched (the connection had closed
    /// before the first listing, or the proxy isn't the device's).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process: Option<String>,
    /// The app `process` belongs to, or loads web pages for (WebKit's networking process); absent
    /// for a system daemon and for a flow without a `process`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_id: Option<String>,
    /// The proxy's id for the connection this flow came over (0: none, or another process's
    /// proxy): where `Shared::record_at` copies the owner from. Not serialized.
    #[serde(skip)]
    pub conn: u64,
    /// The `seq` of the flow this one sent again (`network_replay`); `None` for an app's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replay_of: Option<u64>,
}

/// The replays going out through a proxy, by their own port on the connection to it: what marks
/// the flows it logs for them ([`Flow::replay_of`]) and tells the replay which they are.
#[derive(Clone, Default)]
pub struct Replays(Arc<Mutex<std::collections::HashMap<u16, Replaying>>>);

#[derive(Default)]
struct Replaying {
    of: u64,
    /// The flow logged for it, once it is.
    logged: Option<u64>,
}

impl Replays {
    /// A replay of flow `of` goes out from `port`: called before it sends anything.
    pub fn begin(&self, port: u16, of: u64) {
        if let Ok(mut m) = self.0.lock() {
            m.insert(port, Replaying { of, logged: None });
        }
    }

    fn of(&self, port: u16) -> Option<u64> {
        self.0.lock().ok()?.get(&port).map(|r| r.of)
    }

    fn logged(&self, port: u16, seq: u64) {
        if let Ok(mut m) = self.0.lock()
            && let Some(r) = m.get_mut(&port)
        {
            r.logged.get_or_insert(seq);
        }
    }

    /// Ends the replay from `port`: the `seq` of the flow logged for it, waiting up to `wait`, as
    /// the proxy logs a request just after the answer it passed on.
    pub fn end(&self, port: u16, wait: Duration) -> Option<u64> {
        let until = Instant::now() + wait;
        loop {
            {
                let mut m = self.0.lock().ok()?;
                let logged = m.get(&port)?.logged;
                if logged.is_some() || Instant::now() >= until {
                    m.remove(&port);
                    return logged;
                }
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

fn is_zero_u64(n: &u64) -> bool {
    *n == 0
}

impl Flow {
    /// A connection's flow before anything is known of it but its target.
    pub fn connection(method: &str, host: &str, port: u16) -> Flow {
        let ms = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
        Flow {
            started: ms / 1000,
            started_ms: ms,
            started_mono_ns: sim_hostclock::mono_ns(),
            seq: 0,
            proxy_id: 0,
            method: method.to_owned(),
            host: host.to_owned(),
            port,
            outcome: "ok".into(),
            bytes_up: 0,
            bytes_down: 0,
            millis: 0,
            status: None,
            scheme: None,
            path: None,
            url: None,
            protocol: None,
            request_headers: Vec::new(),
            request_trailers: 0,
            response_headers: Vec::new(),
            request_body_size: None,
            response_body_size: None,
            content_type: None,
            ttfb_ms: None,
            request_body: None,
            response_body: None,
            inspect: None,
            inspect_note: None,
            mocked: None,
            breakpoint: None,
            ws_frames: Vec::new(),
            ws_dropped: 0,
            ws_open: false,
            ws_next: 0,
            client_port: None,
            pid: None,
            process: None,
            bundle_id: None,
            conn: 0,
            replay_of: None,
        }
    }

    /// Bytes its kept bodies hold.
    fn body_held(&self) -> usize {
        self.request_body.as_ref().map_or(0, Body::held)
            + self.response_body.as_ref().map_or(0, Body::held)
            + self.ws_frames.iter().map(crate::ws::WsFrame::held).sum::<usize>()
    }

    /// Bytes its header lists hold, counted as HTTP/2 counts a header list's size.
    fn headers_held(&self) -> usize {
        crate::hpack::list_size(&self.request_headers) + crate::hpack::list_size(&self.response_headers)
    }

    /// Bytes it holds of the log's budget: its bodies and its header lists.
    fn held(&self) -> usize {
        self.body_held() + self.headers_held()
    }

    /// Sets `ws_next` and keeps only the frames numbered `after` or more (frame `ws_dropped` is
    /// the oldest the log holds, so `after` below it is a gap `ws_dropped` shows).
    pub fn ws_cursor(&mut self, after: Option<u64>) {
        self.ws_next = self.ws_dropped + self.ws_frames.len() as u64;
        if let Some(after) = after {
            let skip = after.saturating_sub(self.ws_dropped).min(self.ws_frames.len() as u64) as usize;
            self.ws_frames.drain(..skip);
        }
    }

    /// Leaves the frames' payloads out (their sizes stay).
    fn drop_ws_payloads(&mut self) {
        for f in &mut self.ws_frames {
            f.body = None;
        }
    }

    /// The flow without its bodies (their sizes stay).
    pub fn without_bodies(&self) -> Flow {
        let mut flow = Flow { request_body: None, response_body: None, ..self.clone() };
        flow.drop_ws_payloads();
        flow
    }

    /// The flow as a listing that doesn't reveal secrets shows it: no bodies, and every
    /// credential header's value ([`crate::capture::secret_header`]) replaced by
    /// [`crate::capture::REDACTED`], and the secret query values in its URL, path, `Location` and
    /// `Referer` ([`crate::capture::redact_url`]).
    pub fn redacted(&self) -> Flow {
        Flow {
            path: self.path.as_deref().map(crate::capture::redact_url),
            url: self.url.as_deref().map(crate::capture::redact_url),
            request_headers: crate::capture::redact(&self.request_headers),
            response_headers: crate::capture::redact(&self.response_headers),
            ..self.without_bodies()
        }
    }
}

/// Told of each flow the proxy logs, as it completes (the recorder's tap, #1044). `wanted` is asked
/// first, so a proxy nobody records pays no copy of the flow.
pub trait FlowObserver: Send + Sync {
    /// Whether anyone wants the next flow.
    fn wanted(&self) -> bool;
    /// A flow just logged, without its bodies.
    fn flow(&self, flow: &Flow);
    /// A WebSocket flow, logged at its upgrade, has closed: `flow` is its final state (same `seq`),
    /// whose duration and byte totals cover the socket's lifetime. Nothing by default.
    fn flow_closed(&self, _flow: &Flow) {}
}

/// The most flows a proxy keeps; the oldest go first.
pub const MAX_FLOWS: usize = 500;

/// The most body and header-list bytes a proxy holds, the log's and those still arriving together;
/// past it the oldest logged flows' bodies go (their sizes and headers stay), then their header
/// lists (a header list counts as HTTP/2 counts it: name and value lengths plus 32 per field), and
/// a body arriving when none are left to free stops being kept (`truncated`), a header list
/// keeping only the fields that fit.
pub const MAX_HELD: usize = 64 << 20;

#[derive(Default)]
struct Log {
    flows: VecDeque<Flow>,
    held: usize,
    /// What the log has let go of since the proxy started: see [`LogStats`].
    dropped_flows: u64,
    bodies_dropped: u64,
    headers_dropped: u64,
}

/// What a proxy's log holds and what it has already let go of, so an export can say what it
/// is missing: flows past [`MAX_FLOWS`] go whole, and past [`MAX_HELD`] the oldest flows lose
/// their bodies, then their header lists.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LogStats {
    /// Flows in the log now.
    pub kept: usize,
    /// Flows dropped whole, the oldest first, to keep [`MAX_FLOWS`].
    pub dropped_flows: u64,
    /// Flows still logged (or since dropped) whose kept bodies were freed for the byte budget.
    pub bodies_dropped: u64,
    /// The same for their header lists.
    pub headers_dropped: u64,
}

/// Who opened a connection: what [`Proxy::set_owners`] puts on its flows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FlowOwner {
    pub pid: i32,
    pub process: String,
    /// The app the process belongs to or loads web pages for; `None` for a system daemon.
    pub bundle_id: Option<String>,
}

impl FlowOwner {
    fn name(&self, f: &mut Flow) {
        (f.pid, f.process, f.bundle_id) = (Some(self.pid), Some(self.process.clone()), self.bundle_id.clone());
    }
}

/// One open connection's entry in the table of [`Shared::conns`].
#[derive(Default)]
struct ConnEntry {
    client_port: u16,
    owner: Option<FlowOwner>,
    /// How many listings tried to join it and found no socket: it is given up on after a few (a
    /// client that isn't the device's, such as a replay from the host, never matches).
    tries: u8,
}

/// How many listings try to join a connection before giving up.
const OWNER_TRIES: u8 = 3;

/// A connection's place in the table of open connections: removed when it ends.
pub(crate) struct OpenConn<'a> {
    shared: &'a Shared,
    pub id: u64,
}

impl Drop for OpenConn<'_> {
    fn drop(&mut self) {
        if let Ok(mut c) = self.shared.conns.lock() {
            c.remove(&self.id);
        }
    }
}

/// A profile file's mtime and length: what [`Shared::profile`] compares to see a rewrite.
type FileStamp = (SystemTime, u64);

/// How old an mtime must be when its file is read for a later write to be sure to have another one:
/// the coarsest tick a filesystem keeps (FAT's 2 s).
pub(crate) const MTIME_TICK: Duration = Duration::from_secs(2);

pub(crate) struct Shared {
    profile_path: std::path::PathBuf,
    profile: Mutex<(Arc<Profile>, Option<FileStamp>, Instant)>,
    /// How often [`Shared::profile`] looks at the file, in milliseconds. 0 re-reads on every call.
    recheck_ms: AtomicU64,
    up_free_at: Mutex<Instant>,
    down_free_at: Mutex<Instant>,
    log: Mutex<Log>,
    replays: Replays,
    stop: AtomicBool,
    connections: AtomicU64,
    /// This instance's [`Flow::proxy_id`].
    id: u64,
    flow_seq: AtomicU64,
    /// The connections open now (#650), by id: each one's client port and, once a listing joined
    /// it to a device socket, its owner. Entries leave when their connection ends ([`OpenConn`]).
    conns: Mutex<std::collections::HashMap<u64, ConnEntry>>,
    conn_seq: AtomicU64,
    /// Body and header bytes held: the log's and those in flight.
    pub(crate) budget: Arc<crate::capture::Budget>,
    /// The inspector, and how many times it has been set: a connection that started under an
    /// earlier one is closed (it was decrypting, or watching, with what is no longer on).
    #[cfg(feature = "inspect")]
    inspector: Mutex<(Option<Arc<crate::inspect::Inspector>>, u64)>,
    generation: AtomicU64,
    /// Sockets of the connections being decrypted or watched now, so turning inspection off
    /// ends them.
    live: Mutex<std::collections::HashMap<u64, TcpStream>>,
    live_seq: AtomicU64,
    /// Every connection being relayed now, so going offline ends it (#4102): `end_offline`.
    relays: Mutex<std::collections::HashMap<u64, Ends>>,
    relay_seq: AtomicU64,
    /// Signaled when `relays` stops being empty, and when the proxy stops.
    relaying: Condvar,
    /// Mock rules (#708), applied to connections inspection decrypts or watches.
    pub(crate) mocks: crate::mock::File,
    /// Breakpoints (#709) and the exchanges they hold now.
    pub(crate) breakpoints: Arc<crate::breakpoint::Registry>,
    observer: Mutex<Option<Arc<dyn FlowObserver>>>,
}

/// A relayed connection: the host its client named and its two sockets.
struct Ends {
    host: String,
    socks: Vec<TcpStream>,
}

/// A connection in [`Shared::relays`]; it leaves when this drops.
pub(crate) struct OpenRelay<'a> {
    s: &'a Shared,
    id: u64,
}

impl Drop for OpenRelay<'_> {
    fn drop(&mut self) {
        self.s.relays().remove(&self.id);
    }
}

/// Ends a connection from any thread: shuts the socket and wakes whoever is blocked reading or writing
/// it, through this clone or another. On unix `shutdown` does both. On Windows it leaves a blocked read
/// waiting until the peer closes, so a client that keeps its end open kept the relay's threads (#5010).
pub(crate) fn end(sock: &TcpStream) {
    let _ = sock.shutdown(Shutdown::Both);
    // Fails when nothing was waiting. After the shutdown, so a read that starts now ends at once.
    #[cfg(windows)]
    let _ = sim_winpipe::cancel_socket_io(std::os::windows::io::AsSocket::as_socket(sock));
}

/// How often the open relays are checked against the profile, while there are any.
const OFFLINE_CHECK: Duration = Duration::from_millis(250);

/// A connection in [`Shared::live`]; it leaves when this drops.
pub(crate) struct Live<'a> {
    s: &'a Shared,
    ids: Vec<u64>,
}

impl Drop for Live<'_> {
    fn drop(&mut self) {
        if let Ok(mut live) = self.s.live.lock() {
            for id in &self.ids {
                live.remove(id);
            }
        }
    }
}

impl Shared {
    /// The current profile, re-read at most every [`Shared::recheck_ms`] (250 ms) when the file
    /// changed (its mtime or length). A file written less than [`MTIME_TICK`] ago is read again at the
    /// next look: a second write of the same length can have the same mtime (#5010).
    /// Shared, not copied: flows ask for every chunk they move.
    pub(crate) fn profile(&self) -> Arc<Profile> {
        let Ok(mut guard) = self.profile.lock() else { return Arc::default() };
        let (profile, mtime, checked) = &mut *guard;
        let recheck = self.recheck_ms.load(Ordering::Relaxed);
        if checked.elapsed() >= Duration::from_millis(recheck) {
            *checked = Instant::now();
            let stamp = std::fs::metadata(&self.profile_path).and_then(|m| Ok((m.modified()?, m.len()))).ok();
            // With no throttle the file is read every time: a same-length rewrite in one mtime tick is seen.
            if recheck == 0 || stamp != *mtime {
                let now = SystemTime::now();
                *mtime = stamp.filter(|(at, _)| now.duration_since(*at).is_ok_and(|age| age >= MTIME_TICK));
                *profile = Arc::new(std::fs::read_to_string(&self.profile_path).map(|t| Profile::from_conf(&t)).unwrap_or_default());
                // One app's profile is the injected shaper's: a proxy can't tell apps apart.
                if profile.bundle_id.is_some() {
                    *profile = Arc::default();
                }
            }
        }
        profile.clone()
    }

    /// Sleeps so this direction's traffic stays under the profile's rate (shared by all flows).
    pub(crate) fn pace(&self, bytes: usize, up: bool, host: &str) {
        self.pace_at(bytes, up, self.profile().rate_kbps(host, up));
    }

    /// [`Shared::pace`] at a rate the caller already looked up (0: unlimited).
    pub(crate) fn pace_at(&self, bytes: usize, up: bool, kbps: u32) {
        if kbps == 0 || bytes == 0 {
            return;
        }
        let cost = Duration::from_secs_f64(bytes as f64 * 8.0 / (f64::from(kbps) * 1000.0));
        let wait = {
            let lock = if up { &self.up_free_at } else { &self.down_free_at };
            let Ok(mut free_at) = lock.lock() else { return };
            let now = Instant::now();
            let start = (*free_at).max(now);
            *free_at = start + cost;
            *free_at - now
        };
        std::thread::sleep(wait);
    }

    /// Enters a connection from `client_port` in the table of open ones: no scan, one lock.
    pub(crate) fn open_conn(&self, client_port: Option<u16>) -> OpenConn<'_> {
        let id = self.conn_seq.fetch_add(1, Ordering::Relaxed) + 1;
        if let (Some(port), Ok(mut c)) = (client_port, self.conns.lock()) {
            c.insert(id, ConnEntry { client_port: port, ..ConnEntry::default() });
        }
        OpenConn { shared: self, id }
    }

    pub(crate) fn record(&self, flow: Flow) {
        self.record_at(flow, None);
    }

    /// An open WebSocket's news: its frames join flow `seq` in the log (payloads were charged to
    /// the budget as they were kept, so the log only counts them), its totals so far replace the
    /// flow's, and a close marks it done. With the flow gone from the log, or inspection changed
    /// since, the frames' budget goes back.
    pub(crate) fn ws_append(&self, seq: u64, generation: u64, d: crate::ws::Delta) {
        // Asked before the log's lock, as in `record_at`: the observer may look up an owner.
        let observer = if d.closed { self.observer.lock().ok().and_then(|o| o.clone()).filter(|o| o.wanted()) } else { None };
        let Ok(mut log_guard) = self.log.lock() else { return };
        let log = &mut *log_guard;
        let flow = if generation == self.generation() { log.flows.iter_mut().rev().find(|f| f.seq == seq) } else { None };
        let Some(flow) = flow else {
            self.budget.give(d.held);
            return;
        };
        let before = flow.held();
        flow.ws_frames.extend(d.frames);
        let (dropped, _) = crate::ws::trim(&mut flow.ws_frames, d.keep);
        flow.ws_dropped += dropped;
        (flow.bytes_up, flow.bytes_down, flow.millis) = (d.bytes_up, d.bytes_down, d.millis);
        flow.ws_open = !d.closed;
        // What the trimmed frames held goes back to the budget; what the log counts follows the flow.
        let after = flow.held();
        self.budget.give((before + d.held).saturating_sub(after));
        log.held = (log.held + after).saturating_sub(before);
        let closed = observer.map(|o| {
            let mut light = flow.clone();
            light.request_body = None;
            light.response_body = None;
            light.drop_ws_payloads();
            (o, light)
        });
        drop(log_guard);
        // Outside the log's lock: the observer may write a file.
        if let Some((observer, flow)) = closed {
            observer.flow_closed(&flow);
        }
    }

    /// Logs `flow`, unless it was captured under inspector `generation` and that has changed:
    /// the check is under the log's lock, so a flow can't land after turning inspection off
    /// has purged the log. The flow's `seq`, when it was logged.
    pub(crate) fn record_at(&self, mut flow: Flow, generation: Option<u64>) -> Option<u64> {
        // The owner is copied from the connection before the observer and the log see the flow,
        // so a recording and an export carry it.
        if flow.pid.is_none()
            && flow.conn != 0
            && let Ok(c) = self.conns.lock()
            && let Some(owner) = c.get(&flow.conn).and_then(|e| e.owner.as_ref())
        {
            owner.name(&mut flow);
        }
        flow.proxy_id = self.id;
        let client_port = flow.client_port;
        flow.replay_of = client_port.and_then(|p| self.replays.of(p));
        // Asked and copied before the log's lock: the observer may look up an owner. The copy leaves the
        // bodies out (they would be copied under no lock either, and no observer reads them).
        let mut seen = self.observer.lock().ok().and_then(|o| o.clone()).filter(|o| o.wanted()).map(|o| {
            let bodies = (flow.request_body.take(), flow.response_body.take());
            let mut light = flow.clone();
            light.drop_ws_payloads();
            (flow.request_body, flow.response_body) = bodies;
            (o, light)
        });
        let mut flow_seq = 0;
        if let Ok(mut log) = self.log.lock() {
            if generation.is_some_and(|g| g != self.generation()) {
                return None;
            }
            // Taken under the log's lock and only for a flow that is logged, so a seq is never
            // skipped and `Proxy::window` and `read_flows` see the counter and the log agree.
            flow.seq = self.flow_seq.fetch_add(1, Ordering::Relaxed) + 1;
            flow_seq = flow.seq;
            if let Some((_, light)) = seen.as_mut() {
                light.seq = flow_seq;
            }
            if log.flows.len() >= MAX_FLOWS
                && let Some(old) = log.flows.pop_front()
            {
                let freed = old.held();
                log.held -= freed;
                log.dropped_flows += 1;
                self.budget.give(freed);
            }
            let held = flow.held();
            log.held += held;
            self.budget.add(held);
            log.flows.push_back(flow);
            // Over the budget (bodies in flight count too): the oldest bodies go first.
            Self::free(&mut log, &self.budget, 0);
        }
        if let Some(port) = client_port.filter(|_| flow_seq != 0) {
            self.replays.logged(port, flow_seq);
        }
        // Outside the log's lock: the observer may write a file.
        if let Some((observer, flow)) = seen {
            observer.flow(&flow);
        }
        (flow_seq != 0).then_some(flow_seq)
    }

    /// Frees logged bodies, oldest first, until the budget has `need` bytes of room, and then
    /// (bodies being worth less than knowing what was asked) the oldest flows' header lists; or
    /// until none are left to free.
    fn free(log: &mut Log, budget: &crate::capture::Budget, need: usize) {
        for bodies in [true, false] {
            let mut i = 0;
            while budget.used() + need > budget.max() && i < log.flows.len() {
                let f = &mut log.flows[i];
                let freed = if bodies { f.body_held() } else { f.headers_held() };
                if freed > 0 {
                    if bodies {
                        f.request_body = None;
                        f.response_body = None;
                        f.drop_ws_payloads();
                        log.bodies_dropped += 1;
                    } else {
                        f.request_headers = Vec::new();
                        f.response_headers = Vec::new();
                        log.headers_dropped += 1;
                    }
                    log.held -= freed;
                    budget.give(freed);
                }
                i += 1;
            }
        }
    }

    /// Frees logged bodies so an in-flight one can keep `need` more bytes.
    fn evict(&self, need: usize) {
        if let Ok(mut log) = self.log.lock() {
            Self::free(&mut log, &self.budget, need);
        }
    }

    /// Drops every logged body, and redacts what an inspected flow kept of credentials (headers,
    /// secret query values): sizes, status and the rest stay, so `reveal` can't read the secrets
    /// once inspection is off.
    #[cfg(feature = "inspect")]
    fn drop_bodies(&self) {
        if let Ok(mut log) = self.log.lock() {
            for f in &mut log.flows {
                if f.inspect.is_some() {
                    *f = f.redacted();
                }
                f.request_body = None;
                f.response_body = None;
                f.drop_ws_payloads();
            }
            // What the log still holds is its header lists, redacted.
            let held: usize = log.flows.iter().map(Flow::held).sum();
            if held < log.held {
                self.budget.give(log.held - held);
            } else {
                // A short value read longer once redacted.
                self.budget.add(held - log.held);
            }
            log.held = held;
        }
    }

    /// The body limit while inspection is on (what says to watch plain HTTP requests too), and
    /// the inspector's generation.
    pub(crate) fn capture_limit(&self) -> (Option<usize>, u64) {
        #[cfg(feature = "inspect")]
        {
            let (i, generation) = self.inspector_now();
            (i.map(|i| i.body_limit), generation)
        }
        #[cfg(not(feature = "inspect"))]
        {
            (None, self.generation())
        }
    }

    #[cfg(feature = "inspect")]
    pub(crate) fn inspector(&self) -> Option<Arc<crate::inspect::Inspector>> {
        self.inspector_now().0
    }

    /// The inspector and its generation, read together.
    #[cfg(feature = "inspect")]
    pub(crate) fn inspector_now(&self) -> (Option<Arc<crate::inspect::Inspector>>, u64) {
        self.inspector.lock().map(|i| i.clone()).unwrap_or((None, u64::MAX))
    }

    /// How many times the inspector has been set or cleared.
    pub(crate) fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// Registers sockets of a connection inspection started under `generation`, so a later
    /// change ends it; `None` (and nothing registered) when it changed already.
    pub(crate) fn live(&self, generation: u64, socks: &[&TcpStream]) -> Option<Live<'_>> {
        let mut ids = Vec::new();
        if let Ok(mut live) = self.live.lock() {
            for sock in socks {
                if let Ok(c) = sock.try_clone() {
                    let id = self.live_seq.fetch_add(1, Ordering::Relaxed);
                    live.insert(id, c);
                    ids.push(id);
                }
            }
        }
        let guard = Live { s: self, ids };
        // Checked after registering: a change since is either seen here or ends these sockets.
        (self.generation() == generation).then_some(guard)
    }

    fn relays(&self) -> MutexGuard<'_, std::collections::HashMap<u64, Ends>> {
        self.relays.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Enters a connection about to be relayed to `host`: it ends when `host` goes offline.
    pub(crate) fn open_relay(&self, host: &str, client: &TcpStream, upstream: &TcpStream) -> OpenRelay<'_> {
        let id = self.relay_seq.fetch_add(1, Ordering::Relaxed);
        let socks = [client, upstream].into_iter().filter_map(|s| s.try_clone().ok()).collect();
        self.relays().insert(id, Ends { host: host.to_owned(), socks });
        self.relaying.notify_one();
        OpenRelay { s: self, id }
    }

    /// Ends the open relays to hosts that are offline now: both sockets shut, which wakes the
    /// threads blocked reading them.
    fn end_offline(&self) {
        let profile = self.profile();
        self.relays().retain(|_, r| {
            let offline = profile.offline_for(&r.host);
            if offline {
                for sock in &r.socks {
                    end(sock);
                }
            }
            !offline
        });
    }

    /// Checks the open relays every [`OFFLINE_CHECK`], asleep while there are none, until the
    /// proxy has stopped and its last relay ended. Every check looks at all of them, so one opened
    /// as the profile changed is seen by the next.
    fn watch_offline(&self) {
        loop {
            let mut relays = self.relays();
            while relays.is_empty() {
                if self.stop.load(Ordering::Relaxed) {
                    return;
                }
                relays = self.relaying.wait(relays).unwrap_or_else(PoisonError::into_inner);
            }
            drop(relays);
            std::thread::sleep(OFFLINE_CHECK);
            self.end_offline();
        }
    }

    /// Ends every connection being decrypted or watched.
    fn end_live(&self) {
        let socks: Vec<TcpStream> = self.live.lock().map(|mut l| l.drain().map(|(_, s)| s).collect()).unwrap_or_default();
        for s in socks {
            end(&s);
        }
    }
}

/// A number for one proxy start: the wall clock in nanoseconds, bumped past the last id this
/// process gave, so two starts never share one and it is never 0.
fn instance_id() -> u64 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64).max(1);
    let mut last = LAST.load(Ordering::Relaxed);
    loop {
        let next = now.max(last + 1);
        match LAST.compare_exchange_weak(last, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return next,
            Err(seen) => last = seen,
        }
    }
}

/// A running proxy. Dropping it stops accepting new connections.
pub struct Proxy {
    pub port: u16,
    shared: Arc<Shared>,
}

impl Proxy {
    /// Starts a proxy on 127.0.0.1 that shapes with the profile at `profile_path`.
    pub fn start(profile_path: std::path::PathBuf) -> io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        let now = Instant::now();
        let shared = Arc::new(Shared {
            profile_path,
            profile: Mutex::new((Arc::default(), None, now.checked_sub(Duration::from_secs(1)).unwrap_or(now))),
            recheck_ms: AtomicU64::new(250),
            up_free_at: Mutex::new(now),
            down_free_at: Mutex::new(now),
            log: Mutex::new(Log::default()),
            replays: Replays::default(),
            stop: AtomicBool::new(false),
            connections: AtomicU64::new(0),
            id: instance_id(),
            flow_seq: AtomicU64::new(0),
            conns: Mutex::default(),
            conn_seq: AtomicU64::new(0),
            budget: crate::capture::Budget::new(MAX_HELD),
            #[cfg(feature = "inspect")]
            inspector: Mutex::new((None, 0)),
            generation: AtomicU64::new(0),
            live: Mutex::default(),
            live_seq: AtomicU64::new(0),
            relays: Mutex::default(),
            relay_seq: AtomicU64::new(0),
            relaying: Condvar::new(),
            mocks: crate::mock::File::default(),
            breakpoints: Arc::default(),
            observer: Mutex::new(None),
        });
        // A body arriving with the budget spent makes the log give up its oldest bodies.
        let weak = Arc::downgrade(&shared);
        shared.budget.on_full(Box::new(move |need| {
            if let Some(s) = weak.upgrade() {
                s.evict(need);
            }
        }));
        let offline = shared.clone();
        std::thread::Builder::new().name("simee-proxy-offline".into()).spawn(move || offline.watch_offline())?;
        let accept = shared.clone();
        std::thread::Builder::new().name("simee-proxy".into()).spawn(move || {
            for stream in listener.incoming() {
                if accept.stop.load(Ordering::Relaxed) {
                    break;
                }
                let Ok(stream) = stream else { continue };
                let s = accept.clone();
                std::thread::spawn(move || handle(&s, stream));
            }
        })?;
        Ok(Self { port, shared })
    }

    /// Sets (`Some`) or clears (`None`) who is told of each flow as it is logged.
    pub fn set_observer(&self, observer: Option<Arc<dyn FlowObserver>>) {
        if let Ok(mut o) = self.shared.observer.lock() {
            *o = observer;
        }
    }

    /// The open connections not yet joined to a process (#650), as `(connection id, client port)`.
    /// A connection is offered a few times: its socket is open now, which is the moment it can
    /// match. Call [`Proxy::set_owners`] with what matched.
    pub fn pending_owners(&self) -> Vec<(u64, u16)> {
        let Ok(mut conns) = self.shared.conns.lock() else { return Vec::new() };
        let mut out = Vec::new();
        for (id, e) in conns.iter_mut().filter(|(_, e)| e.owner.is_none() && e.tries < OWNER_TRIES) {
            e.tries += 1;
            out.push((*id, e.client_port));
        }
        out.sort_unstable();
        out
    }

    /// Records the owner of each `(connection id, owner)` whose connection is still open, on the
    /// connection and on the flows it already logged. A connection that has ended is left alone: its
    /// port may belong to someone else by now.
    pub fn set_owners(&self, owners: &[(u64, FlowOwner)]) {
        let Ok(mut conns) = self.shared.conns.lock() else { return };
        let open: Vec<&(u64, FlowOwner)> = owners.iter().filter(|(id, ..)| conns.contains_key(id)).collect();
        for (id, owner) in &open {
            if let Some(e) = conns.get_mut(id) {
                e.owner = Some(owner.clone());
            }
        }
        // The lock order is the table's, then the log's (the log's holders never take the table's).
        let Ok(mut log) = self.shared.log.lock() else { return };
        for f in log.flows.iter_mut().filter(|f| f.pid.is_none() && f.conn != 0) {
            if let Some((_, owner)) = open.iter().find(|(id, _)| *id == f.conn) {
                owner.name(f);
            }
        }
    }

    /// The most recent flows, oldest first, without their bodies.
    pub fn flows(&self) -> Vec<Flow> {
        self.flows_since(0, false)
    }

    /// The seqs the log holds now: where it starts and the seq the next flow takes.
    pub fn window(&self) -> crate::flowpage::Window {
        let Ok(log) = self.shared.log.lock() else { return crate::flowpage::Window { first: 1, next: 1 } };
        self.window_of(&log)
    }

    fn window_of(&self, log: &Log) -> crate::flowpage::Window {
        let next = self.shared.flow_seq.load(Ordering::Relaxed) + 1;
        crate::flowpage::Window { first: log.flows.front().map_or(next, |f| f.seq), next }
    }

    /// The flows a `network_flows` read lists and the window they were read in, under one lock so
    /// no listed flow has a seq at or past the window's `next`: the one flow `seq` names (empty
    /// when the log doesn't hold it) or every flow after `since`, with bodies when `bodies`.
    pub fn read_flows(&self, seq: Option<u64>, since: u64, bodies: bool) -> (crate::flowpage::Window, Vec<Flow>) {
        let Ok(log) = self.shared.log.lock() else { return (crate::flowpage::Window { first: 1, next: 1 }, Vec::new()) };
        let keep = |f: &&Flow| seq.map_or(f.seq > since, |n| f.seq == n);
        let flows = log.flows.iter().filter(keep).map(|f| if bodies { f.clone() } else { f.without_bodies() }).collect();
        (self.window_of(&log), flows)
    }

    /// The flows logged after `seq` (all of them for 0), oldest first, with their bodies when
    /// `bodies`.
    pub fn flows_since(&self, seq: u64, bodies: bool) -> Vec<Flow> {
        let Ok(log) = self.shared.log.lock() else { return Vec::new() };
        log.flows.iter().filter(|f| f.seq > seq).map(|f| if bodies { f.clone() } else { f.without_bodies() }).collect()
    }

    /// Every flow in the log, oldest first (with its bodies when `bodies`), and what the log had
    /// already dropped, read together.
    pub fn export(&self, bodies: bool) -> (Vec<Flow>, LogStats) {
        let Ok(log) = self.shared.log.lock() else { return (Vec::new(), LogStats::default()) };
        let flows: Vec<Flow> = log.flows.iter().map(|f| if bodies { f.clone() } else { f.without_bodies() }).collect();
        let stats = LogStats {
            kept: flows.len(),
            dropped_flows: log.dropped_flows,
            bodies_dropped: log.bodies_dropped,
            headers_dropped: log.headers_dropped,
        };
        (flows, stats)
    }

    /// Logs `flow` as if the proxy had relayed it (its `seq` is given here): for a caller's
    /// tests of what it serves from the log.
    pub fn record_flow(&self, flow: Flow) {
        self.shared.record(flow);
    }

    /// Gives flow `seq` an open WebSocket's news as the relay does (`ws_append`), for a caller's
    /// tests of what it does when a socket closes. `delta`'s payload bytes are charged first.
    pub fn record_ws_news(&self, seq: u64, delta: crate::ws::Delta) {
        self.shared.budget.add(delta.held);
        self.shared.ws_append(seq, self.shared.generation(), delta);
    }

    /// The replays going out through this proxy.
    pub fn replays(&self) -> Replays {
        self.shared.replays.clone()
    }

    /// One flow by its sequence number, with its bodies.
    pub fn flow(&self, seq: u64) -> Option<Flow> {
        self.flow_view(seq, true)
    }

    /// One flow by its sequence number, with its bodies only when `bodies`: without them they are
    /// never copied.
    pub fn flow_view(&self, seq: u64, bodies: bool) -> Option<Flow> {
        let log = self.shared.log.lock().ok()?;
        log.flows.iter().find(|f| f.seq == seq).map(|f| if bodies { f.clone() } else { f.without_bodies() })
    }

    /// Starts (`Some`) or stops (`None`) inspection: from then on `CONNECT` tunnels are decrypted
    /// with the inspector's CA and requests are logged one by one. Every connection being
    /// decrypted or watched under the inspector before is closed (an h2 session too, however
    /// long-lived): the app reconnects, through a plain tunnel once inspection is off. Turning
    /// it off also drops every logged body.
    #[cfg(feature = "inspect")]
    pub fn set_inspector(&self, inspector: Option<Arc<crate::inspect::Inspector>>) {
        let off = inspector.is_none();
        if let Ok(mut i) = self.shared.inspector.lock() {
            i.0 = inspector;
            i.1 += 1;
            self.shared.generation.store(i.1, Ordering::Release);
        }
        self.shared.end_live();
        if off {
            self.shared.drop_bodies();
        }
    }

    /// Whether inspection is on.
    pub fn inspecting(&self) -> bool {
        self.shared.capture_limit().0.is_some()
    }

    /// Body bytes the proxy holds now, logged and in flight ([`MAX_HELD`] at most, give or take
    /// the newest flow's).
    pub fn held_bytes(&self) -> usize {
        self.shared.budget.used()
    }

    /// Connections being decrypted or watched now.
    pub fn live_connections(&self) -> usize {
        self.shared.live.lock().map_or(0, |l| l.len())
    }

    /// Hosts that refused simee's certificate while inspection was on (tunneled since).
    pub fn pinned(&self) -> Vec<String> {
        #[cfg(feature = "inspect")]
        if let Some(i) = self.shared.inspector() {
            return i.pinned();
        }
        Vec::new()
    }

    /// Follows the mock rules file at `path` (none: no rules) from now on (#708), re-reading it
    /// when it changes. Rules act on what inspection decrypts or watches; connections open now
    /// close when there are rules, so the app's next requests meet them. Returns the rules read.
    pub fn set_mocks(&self, path: Option<std::path::PathBuf>) -> Result<Arc<crate::mock::Rules>, String> {
        let rules = self.shared.mocks.set(path)?;
        if !rules.is_empty() {
            self.shared.end_live();
        }
        Ok(rules)
    }

    /// The mock rules now, the file they come from, and why the file's latest edit couldn't be
    /// read (the rules before it stay).
    pub fn mocks(&self) -> (Arc<crate::mock::Rules>, Option<std::path::PathBuf>, Option<String>) {
        self.shared.mocks.now()
    }

    /// Follows `rules` (#709) from now on: a request or response one matches is held until
    /// [`Proxy::release`] or its timeout. Rules act on what inspection decrypts or watches;
    /// connections open now close when there are rules, so the app's next requests meet them, and
    /// what was held goes on as it was.
    pub fn set_breakpoints(&self, rules: crate::breakpoint::Breakpoints) -> Arc<crate::breakpoint::Breakpoints> {
        let rules = self.shared.breakpoints.set(rules);
        // Connections read the rules afresh, so clearing or replacing them reaches the open ones;
        // one opened while there were none has no relay for breakpoints, so it closes.
        if !rules.is_empty() {
            self.shared.end_live();
        }
        rules
    }

    /// The breakpoints now.
    pub fn breakpoints(&self) -> Arc<crate::breakpoint::Breakpoints> {
        self.shared.breakpoints.rules()
    }

    /// What breakpoints hold now, oldest first.
    pub fn paused(&self) -> Vec<Arc<crate::breakpoint::Hold>> {
        self.shared.breakpoints.paused()
    }

    /// Releases the hold `id`, with `edit` or as it was.
    pub fn release(&self, id: &str, edit: Option<crate::breakpoint::Edit>) -> Result<Arc<crate::breakpoint::Hold>, String> {
        self.shared.breakpoints.release(id, edit)
    }

    /// Connections accepted so far.
    pub fn connections(&self) -> u64 {
        self.shared.connections.load(Ordering::Relaxed)
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        // Nothing reads this proxy's log any more: what it decrypts or watches ends with it, and
        // what a breakpoint holds goes on (to a connection that is closing).
        self.shared.generation.fetch_add(1, Ordering::AcqRel);
        self.shared.breakpoints.set(crate::breakpoint::Breakpoints::default());
        self.shared.end_live();
        // Wake the offline check and the accept loop so they see `stop`. (Taking the lock: the check
        // is then either waiting, or yet to read `stop`.)
        drop(self.shared.relays());
        self.shared.relaying.notify_all();
        let _ = TcpStream::connect(("127.0.0.1", self.port));
    }
}

/// Splits `host:port` (IPv6 in brackets), with a default port.
pub fn split_host(authority: &str, default_port: u16) -> (String, u16) {
    if let Some(rest) = authority.strip_prefix('[')
        && let Some((host, tail)) = rest.split_once(']')
    {
        let port = tail.strip_prefix(':').and_then(|p| p.parse().ok()).unwrap_or(default_port);
        return (host.to_owned(), port);
    }
    match authority.rsplit_once(':') {
        Some((h, p)) if p.parse::<u16>().is_ok() && !h.contains(':') => (h.to_owned(), p.parse().unwrap_or(default_port)),
        _ => (authority.to_owned(), default_port),
    }
}

/// Parses an absolute-form URI (`http://host[:port]/path`) into host, port and origin-form path.
pub fn split_uri(uri: &str) -> Option<(String, u16, String)> {
    let rest = uri.strip_prefix("http://")?;
    let (authority, path) = rest.find('/').map_or((rest, "/"), |i| (&rest[..i], &rest[i..]));
    let (host, port) = split_host(authority, 80);
    Some((host, port, path.to_owned()))
}

/// SOCKS5 (no auth, CONNECT only): returns the target host and port, having sent no reply yet.
fn socks5_request(client: &mut TcpStream) -> io::Result<(String, u16)> {
    let mut hdr = [0u8; 2];
    client.read_exact(&mut hdr)?; // version 5 already peeked; this is [5, nmethods]
    let mut methods = vec![0u8; usize::from(hdr[1])];
    client.read_exact(&mut methods)?;
    client.write_all(&[5, 0])?;
    let mut req = [0u8; 4];
    client.read_exact(&mut req)?;
    if req[1] != 1 {
        client.write_all(&[5, 7, 0, 1, 0, 0, 0, 0, 0, 0])?; // command not supported (UDP ASSOCIATE, BIND)
        return Err(io::Error::new(io::ErrorKind::Unsupported, "only SOCKS CONNECT"));
    }
    let host = match req[3] {
        1 => {
            let mut a = [0u8; 4];
            client.read_exact(&mut a)?;
            std::net::Ipv4Addr::from(a).to_string()
        }
        3 => {
            let mut len = [0u8; 1];
            client.read_exact(&mut len)?;
            let mut name = vec![0u8; usize::from(len[0])];
            client.read_exact(&mut name)?;
            String::from_utf8_lossy(&name).into_owned()
        }
        4 => {
            let mut a = [0u8; 16];
            client.read_exact(&mut a)?;
            std::net::Ipv6Addr::from(a).to_string()
        }
        _ => return Err(io::Error::new(io::ErrorKind::InvalidData, "bad SOCKS address")),
    };
    let mut port = [0u8; 2];
    client.read_exact(&mut port)?;
    Ok((host, u16::from_be_bytes(port)))
}

fn handle(s: &Shared, mut client: TcpStream) {
    s.connections.fetch_add(1, Ordering::Relaxed);
    let started = Instant::now();
    let mut first = [0u8; 1];
    if client.peek(&mut first).map_or(true, |n| n == 0) {
        return;
    }
    if first[0] == 5 {
        let Ok((host, port)) = socks5_request(&mut client) else { return };
        return connect_and_tunnel(s, client, started, "SOCKS".into(), host, port, Vec::new());
    }
    // `CONNECT`, or plain requests routed one by one (#1823).
    crate::plain::serve(s, client, started);
}

/// The Android emulator's alias for the host's loopback, as a guest names it.
pub(crate) const EMULATOR_HOST_ALIAS: &str = "10.0.2.2";

/// Where the proxy dials for a host the device named. An Android guest reaches a dev server on
/// the host at `10.0.2.2`, the emulator's alias for the host's loopback; the proxy runs on the
/// host, where that address routes nowhere and the dial times out (#1873). So that alias is
/// dialed at `127.0.0.1`. Only the dial changes: callers keep the name the guest sent for the
/// Host header, SNI, profile rules and the logged flow.
pub(crate) fn dial_host(host: &str) -> &str {
    if host == EMULATOR_HOST_ALIAS { "127.0.0.1" } else { host }
}

/// The longest a dial takes in all, across every address.
const DIAL_TOTAL: Duration = Duration::from_secs(15);
/// The longest one address gets before the next is tried.
const DIAL_PER_ADDR: Duration = Duration::from_secs(3);

/// Orders resolved addresses as RFC 8305 asks: the families alternate, starting with the first
/// one resolved, so an unreachable family doesn't hold up every address behind it.
fn interleave(addrs: Vec<SocketAddr>) -> Vec<SocketAddr> {
    let first_is_v6 = addrs.first().is_some_and(SocketAddr::is_ipv6);
    let (mut a, mut b): (VecDeque<_>, VecDeque<_>) = addrs.into_iter().partition(|x| x.is_ipv6() == first_is_v6);
    let mut out = Vec::with_capacity(a.len() + b.len());
    while !a.is_empty() || !b.is_empty() {
        out.extend(a.pop_front());
        out.extend(b.pop_front());
    }
    out
}

/// What attempt `i` of `n` may take: `per_addr` so a dead address gives way to the next, but the
/// last address, with nothing behind it, gets all the time left (a slow upstream with one
/// address still has the full dial budget).
fn attempt_timeout(i: usize, n: usize, per_addr: Duration, left: Duration) -> Duration {
    if i + 1 == n { left } else { per_addr.min(left) }
}

/// Tries each address in turn, `per_addr` at most for one and `total` for all, and returns the
/// first connection. The error is the last attempt's.
fn connect_any(addrs: &[SocketAddr], per_addr: Duration, total: Duration) -> io::Result<TcpStream> {
    let deadline = Instant::now() + total;
    let mut last = io::Error::new(io::ErrorKind::NotFound, "no address");
    for (i, addr) in addrs.iter().enumerate() {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        match TcpStream::connect_timeout(addr, attempt_timeout(i, addrs.len(), per_addr, left)) {
            Ok(stream) => return Ok(stream),
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// Connects to `host:port`, with the emulator's host alias dialed on the host's loopback
/// (`dial_host`). Every resolved address is tried, so one dead address (an unreachable IPv6
/// route, a stale DNS record) costs `DIAL_PER_ADDR`, not the whole dial (#1863).
pub(crate) fn dial(host: &str, port: u16) -> io::Result<TcpStream> {
    let addrs = interleave((dial_host(host), port).to_socket_addrs()?.collect());
    connect_any(&addrs, DIAL_PER_ADDR, DIAL_TOTAL)
}

/// Applies the host's profile, connects upstream, answers the client and tunnels (or, with
/// inspection on, decrypts). `rest` is what the client sent past a `CONNECT` head. Plain HTTP
/// goes through `crate::plain` instead.
pub(crate) fn connect_and_tunnel(
    s: &Shared,
    mut client: TcpStream,
    started: Instant,
    method: String,
    host: String,
    port: u16,
    rest: Vec<u8>,
) {
    let socks = method == "SOCKS";
    let mut flow = Flow::connection(&method, &host, port);
    flow.client_port = client.peer_addr().ok().map(|a| a.port());
    // In the table of open connections until this function ends, which is after its flows are
    // logged (#650).
    let open = s.open_conn(flow.client_port);
    flow.conn = open.id;
    let profile = s.profile().for_host(&host);
    let refused = profile.offline || (profile.loss_pct > 0 && (fastrand_percent() < profile.loss_pct));
    if refused {
        // A lost connection stalls, then closes: clients see a timeout. (Offline is normally
        // applied by pointing the device at a closed port; this covers profile edits made directly.)
        flow.outcome = "refused".into();
        if !profile.offline {
            std::thread::sleep(Duration::from_secs(10));
        }
        end(&client);
        flow.millis = started.elapsed().as_millis() as u64;
        s.record(flow);
        return;
    }
    std::thread::sleep(Duration::from_millis(u64::from(profile.latency_ms)));
    let opened: &[u8] = if socks { &[5, 0, 0, 1, 0, 0, 0, 0, 0, 0] } else { b"HTTP/1.1 200 Connection Established\r\n\r\n" };
    #[cfg(feature = "inspect")]
    if let Some(ins) = s.inspector()
        && let Some(rule) = s.mocks.rules().take_tls(&host, !ins.untrusted)
    {
        flow.outcome = "failed: TLS failure (mock rule)".into();
        flow.mocked = Some(rule.id.clone());
        crate::mitm::fail_handshake(&ins, &mut client, &rest, &host, opened);
        flow.millis = started.elapsed().as_millis() as u64;
        s.record(flow);
        return;
    }
    let mut upstream = match dial(&host, port) {
        Ok(u) => u,
        Err(e) => {
            flow.outcome = format!("failed: {e}");
            let reply: &[u8] =
                if socks { &[5, 5, 0, 1, 0, 0, 0, 0, 0, 0] } else { b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n" };
            let _ = client.write_all(reply);
            flow.millis = started.elapsed().as_millis() as u64;
            s.record(flow);
            return;
        }
    };
    if client.write_all(opened).is_err() {
        return;
    }
    #[cfg(feature = "inspect")]
    if let (Some(inspector), generation) = s.inspector_now() {
        return crate::mitm::intercept(s, &inspector, generation, client, upstream, started, flow, rest);
    }
    if !rest.is_empty() && upstream.write_all(&rest).is_err() {
        return;
    }
    let (up, down) = tunnel(s, client, upstream, &host, None);
    flow.bytes_up = up + rest.len() as u64;
    flow.bytes_down = down;
    flow.millis = started.elapsed().as_millis() as u64;
    s.record(flow);
}

/// A watcher on one connection and what its flows are logged as.
pub(crate) struct Watch {
    pub watcher: Mutex<Box<dyn Watcher>>,
    pub host: String,
    pub port: u16,
    pub inspect: &'static str,
    /// Exchanges logged so far.
    pub logged: AtomicU64,
    /// The inspector's generation it watches under: after a change it logs nothing more.
    pub generation: u64,
    /// The client's port and the proxy's id for this connection (#650), put on every flow it logs.
    pub client_port: Option<u16>,
    pub conn: u64,
    /// The `seq` of the open WebSocket's flow (0 when none): its frames join that flow.
    ws_seq: AtomicU64,
}

impl Watch {
    pub fn new(watcher: Box<dyn Watcher>, host: &str, port: u16, inspect: &'static str, generation: u64) -> Self {
        Watch {
            watcher: Mutex::new(watcher),
            host: host.to_owned(),
            port,
            inspect,
            logged: AtomicU64::new(0),
            generation,
            client_port: None,
            conn: 0,
            ws_seq: AtomicU64::new(0),
        }
    }

    /// Logs the exchanges that finished and hands an open WebSocket's news (`ws`, from the watcher
    /// under its lock) to its flow. A decrypted request clears its host's strikes here, before its
    /// flow is logged, not when its connection ends: a kept-alive one stays open while the app's
    /// preconnects come and go, and they would pin the host.
    fn log(&self, s: &Shared, done: Vec<crate::capture::Exchange>, ws: Option<crate::ws::Delta>, now: Instant) {
        #[cfg(feature = "inspect")]
        if !done.is_empty()
            && self.inspect == "decrypted"
            && let Some(ins) = s.inspector()
        {
            ins.forgive(&self.host);
        }
        for x in done {
            let open = x.ws_open;
            let seq = s.record_at(self.flow_of(x, now), Some(self.generation));
            if open {
                self.ws_seq.store(seq.unwrap_or(0), Ordering::Release);
            }
        }
        if let Some(d) = ws {
            match self.ws_seq.load(Ordering::Acquire) {
                0 => s.budget.give(d.held),
                seq => s.ws_append(seq, self.generation, d),
            }
        }
    }

    pub fn with_origin(mut self, flow: &Flow) -> Self {
        (self.client_port, self.conn) = (flow.client_port, flow.conn);
        self
    }

    fn flow_of(&self, x: crate::capture::Exchange, now: Instant) -> Flow {
        Flow { client_port: self.client_port, conn: self.conn, ..x.into_flow(&self.host, self.port, self.inspect, now) }
    }

    /// Whether inspection changed since it started (off, or another inspector).
    pub(crate) fn stale(&self, s: &Shared) -> bool {
        s.generation() != self.generation
    }

    /// Feeds bytes one way and logs the exchanges that finished; returns how many did.
    pub fn feed(&self, s: &Shared, up: bool, data: &[u8], now: Instant) -> usize {
        if self.stale(s) {
            return 0;
        }
        let Ok(mut w) = self.watcher.lock() else { return 0 };
        let done = if up { w.client(data, now) } else { w.server(data, now) };
        let ws = w.ws(now, false);
        drop(w);
        let n = done.len();
        self.logged.fetch_add(n as u64, Ordering::Relaxed);
        self.log(s, done, ws, now);
        n
    }

    /// Mock rule or breakpoint `mark` concerns exchange `key` (a request number or a stream).
    pub fn mark(&self, key: u32, mark: crate::capture::Mark) {
        if let Ok(mut w) = self.watcher.lock() {
            w.mark(key, mark);
        }
    }

    /// The connection closed: logs what was still open; returns how many exchanges it logged in
    /// all.
    pub fn finish(&self, s: &Shared, now: Instant) -> usize {
        let Ok(mut w) = self.watcher.lock() else { return 0 };
        let done = w.close(now);
        let ws = w.ws(now, true);
        drop(w);
        if self.stale(s) {
            // Ended by turning inspection off: what it saw since isn't logged (nor is the
            // connection, which the caller checks with `stale`).
            if let Some(d) = ws {
                s.budget.give(d.held);
            }
            return self.logged.load(Ordering::Relaxed) as usize;
        }
        let n = done.len();
        self.log(s, done, ws, now);
        n + self.logged.load(Ordering::Relaxed) as usize
    }
}

/// A relay's first read size, and the one it keeps while its direction is rate-limited, so the
/// pacing sleeps stay short and even. Most connections move little and never grow past it.
pub(crate) const RELAY_MIN: usize = 16 * 1024;

/// The largest read an unlimited relay grows to. Each read and write is a system call: at 16 KiB
/// a bulk transfer made eight times the calls of the direct path, and was the proxy's top cost
/// (the module docs' budget, #208).
const RELAY_MAX: usize = 256 * 1024;

/// The relay's next read size after a read of `n` bytes into `len`: double while reads fill it
/// and the direction is unlimited (`kbps` 0), up to [`RELAY_MAX`]; back to [`RELAY_MIN`] once a
/// rate applies.
pub(crate) fn relay_size(len: usize, n: usize, kbps: u32) -> usize {
    if kbps != 0 {
        RELAY_MIN
    } else if n == len {
        (len * 2).min(RELAY_MAX)
    } else {
        len
    }
}

/// Pumps both directions until either side closes, shaping each chunk (and showing it to `watch`).
/// Returns (up, down) bytes.
pub(crate) fn tunnel(s: &Shared, client: TcpStream, upstream: TcpStream, host: &str, watch: Option<&Watch>) -> (u64, u64) {
    let _relay = s.open_relay(host, &client, &upstream);
    // A relay mustn't add Nagle's delay to the small writes it forwards; shaping adds its own.
    let _ = client.set_nodelay(true);
    let _ = upstream.set_nodelay(true);
    // The last direction data moved, for request/response turnaround latency.
    let last_up = Arc::new(AtomicBool::new(true));
    let pump = |mut from: TcpStream, mut to: TcpStream, up: bool, last_up: Arc<AtomicBool>, s: &Shared| -> u64 {
        let mut buf = vec![0u8; RELAY_MIN];
        let mut total = 0u64;
        loop {
            let n = match from.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            if let Some(w) = watch {
                w.feed(s, up, &buf[..n], Instant::now());
            }
            turnaround(s, host, up, &last_up);
            let kbps = s.profile().rate_kbps(host, up);
            s.pace_at(n, up, kbps);
            if to.write_all(&buf[..n]).is_err() {
                break;
            }
            total += n as u64;
            buf.resize(relay_size(buf.len(), n, kbps), 0);
        }
        let _ = to.shutdown(Shutdown::Write);
        total
    };
    let (Ok(c2), Ok(u2)) = (client.try_clone(), upstream.try_clone()) else { return (0, 0) };
    std::thread::scope(|scope| {
        let lu = last_up.clone();
        let up = scope.spawn(move || pump(c2, u2, true, lu, s));
        let down = pump(upstream, client, false, last_up, s);
        (up.join().unwrap_or(0), down)
    })
}

/// The most bytes for the device that wait behind a write in progress before the origin's
/// direction stops making more.
const OUTBOX_ROOM: usize = 1 << 20;

/// The longest a relay holds the device side open for answers a rule's delay holds back: the
/// longest delay a rule may have, and a margin to write the answer.
pub(crate) const HOLD_BOUND: Duration = Duration::from_millis(crate::mock::MAX_DELAY_MS + 5_000);

/// What the mocker made for the device and hasn't been written yet, in the order made.
#[derive(Default)]
struct Outbox {
    queue: std::collections::VecDeque<Vec<u8>>,
    bytes: usize,
    /// A thread is writing the queue out.
    flushing: bool,
    /// A write failed: the device is gone.
    failed: bool,
    /// Answers a rule's delay still holds back: the device side stays open for them.
    held: usize,
}

/// A connection's mocker (#708) and how its output reaches each side. Bytes for the device are
/// shown to the watcher and queued while the mocker's lock is held, so they reach the device in
/// the order the mocker made them, whichever direction's thread made them. They are written after
/// the lock is let go, by one thread at a time: a write that blocks (a device not reading until
/// its own upload is read) never keeps the other direction from the mocker, which is what reads
/// that upload.
pub(crate) struct Mocking {
    mocker: Mutex<Box<dyn crate::mock::Mocker>>,
    outbox: Mutex<Outbox>,
    drained: std::sync::Condvar,
}

/// Writes bytes to one side; false once it can't.
pub(crate) type Sink<'a> = &'a (dyn Fn(&[u8]) -> bool + Sync);

impl Mocking {
    pub fn new(mocker: Box<dyn crate::mock::Mocker>) -> Self {
        Mocking { mocker: Mutex::new(mocker), outbox: Mutex::default(), drained: std::sync::Condvar::new() }
    }

    /// Marks, shows and queues what `out` has for the device, under the mocker's lock (`_held`).
    fn to_device(&self, s: &Shared, watch: Option<&Watch>, out: &crate::mock::Out) {
        if let Some(w) = watch {
            for (key, rule) in &out.marks {
                w.mark(*key, crate::capture::Mark::Mocked(rule.clone()));
            }
        }
        if out.device.is_empty() {
            return;
        }
        if let Some(w) = watch {
            w.feed(s, false, &out.device, Instant::now());
        }
        let mut o = self.outbox();
        o.bytes += out.device.len();
        o.queue.push_back(out.device.clone());
    }

    /// The outbox. A thread that panicked holding it may have lost bytes: the device side is
    /// then failed, so the relay ends rather than going on with a gap in the stream.
    fn outbox(&self) -> std::sync::MutexGuard<'_, Outbox> {
        self.outbox.lock().unwrap_or_else(|poisoned| {
            let mut g = poisoned.into_inner();
            g.failed = true;
            g.queue.clear();
            g.bytes = 0;
            g.flushing = false;
            g.held = 0;
            g
        })
    }

    /// Writes the queue to the device unless another thread is already doing so (it takes what
    /// was just queued too). False once a write has failed. Holds no lock while it writes.
    fn flush(&self, device: Sink<'_>) -> bool {
        let mut o = self.outbox();
        if o.flushing {
            return !o.failed;
        }
        o.flushing = true;
        loop {
            let Some(b) = o.queue.pop_front() else {
                o.flushing = false;
                self.drained.notify_all();
                return !o.failed;
            };
            o.bytes -= b.len();
            drop(o);
            self.drained.notify_all();
            let ok = device(&b);
            let mut g = self.outbox();
            if !ok {
                g.failed = true;
                g.queue.clear();
                g.bytes = 0;
            }
            o = g;
        }
    }

    /// Waits while a lot is queued for the device and being written: the origin can't be read
    /// further than the device takes.
    fn wait_for_room(&self) {
        let mut o = self.outbox();
        while o.bytes > OUTBOX_ROOM && o.flushing && !o.failed {
            o = self.drained.wait(o).unwrap_or_else(|p| p.into_inner());
        }
    }

    /// Waits until everything queued for the device has been written (or a write failed), and
    /// until the answers a rule's delay holds back are written too, for at most [`HOLD_BOUND`].
    /// Called before the device side is closed: `flush` returns at once when another thread is
    /// writing (it takes what was queued too), so without this a close could overtake that
    /// thread's bytes, and an origin that closes an idle connection during a delay would reset
    /// the app instead of letting it have the answer. Takes no lock while it waits, so the other
    /// direction goes on reading the upload.
    pub fn settle(&self) -> bool {
        self.settle_within(HOLD_BOUND)
    }

    fn settle_within(&self, bound: Duration) -> bool {
        let deadline = Instant::now() + bound;
        let mut o = self.outbox();
        while (o.flushing || !o.queue.is_empty() || o.held > 0) && !o.failed {
            let Some(left) = deadline.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()) else { break };
            o = self.drained.wait_timeout(o, left).unwrap_or_else(|p| p.into_inner()).0;
        }
        !o.failed
    }

    /// An answer is held back by a rule's delay: [`Mocking::settle`] waits for it, until
    /// [`Mocking::unhold`] says it is queued.
    pub fn hold(&self) {
        self.outbox().held += 1;
    }

    /// A held answer is queued for the device (or won't come).
    pub fn unhold(&self) {
        let mut o = self.outbox();
        o.held = o.held.saturating_sub(1);
        drop(o);
        self.drained.notify_all();
    }

    /// Bytes the device sent (the watcher has seen them). `later` is told of answers due after a
    /// delay and of holds that resolve on their own. Returns whether the relay goes on.
    #[allow(clippy::too_many_arguments)]
    pub fn up(
        &self,
        s: &Shared,
        host: &str,
        watch: Option<&Watch>,
        data: &[u8],
        device: Sink<'_>,
        origin: Sink<'_>,
        later: &dyn Fn(Later),
    ) -> bool {
        let rules = s.mocks.rules();
        let Ok(mut m) = self.mocker.lock() else { return false };
        let out = m.client(data, &rules);
        self.drive(s, host, watch, m, out, device, origin, later)
    }

    /// Bytes the origin sent. Returns whether the relay goes on.
    #[allow(clippy::too_many_arguments)]
    pub fn down(
        &self,
        s: &Shared,
        host: &str,
        watch: Option<&Watch>,
        data: &[u8],
        device: Sink<'_>,
        origin: Sink<'_>,
        later: &dyn Fn(Later),
    ) -> bool {
        self.wait_for_room();
        let Ok(mut m) = self.mocker.lock() else { return false };
        let out = m.server(data);
        self.drive(s, host, watch, m, out, device, origin, later)
    }

    /// Sends what `out` (made under the mocker's lock, `m`) has: to the device and the origin, and
    /// then what it leaves to do: holds are held (a blocking one waits here, as a delay does),
    /// and the mocker goes on when each ends.
    #[allow(clippy::too_many_arguments)]
    fn drive<'a>(
        &'a self,
        s: &Shared,
        host: &str,
        watch: Option<&Watch>,
        mut m: std::sync::MutexGuard<'a, Box<dyn crate::mock::Mocker>>,
        mut out: crate::mock::Out,
        device: Sink<'_>,
        origin: Sink<'_>,
        later: &dyn Fn(Later),
    ) -> bool {
        let mut ended: std::collections::VecDeque<(crate::breakpoint::Pause, crate::breakpoint::Outcome)> = Default::default();
        // Held from the wait's start until the answer after it is queued, whichever way this ends.
        let mut waiting: Option<Hold<'_>> = None;
        loop {
            self.to_device(s, watch, &out);
            drop(waiting.take());
            drop(m);
            let ok = self.flush(device);
            s.pace(out.device.len(), false, host);
            for (d, stream) in out.later.drain(..) {
                later(Later::Answer(d, stream));
            }
            if !out.origin.is_empty() {
                s.pace(out.origin.len(), true, host);
                if !origin(&out.origin) {
                    return false;
                }
            }
            if !ok || out.fail.is_some() {
                return false;
            }
            for p in std::mem::take(&mut out.pauses) {
                if let Some(o) = self.open_hold(s, &p, later, &mut waiting) {
                    ended.push_back((p, o));
                }
            }
            if let Some((p, o)) = ended.pop_front() {
                mark_held(watch, p.key, &o.note);
                m = match self.mocker.lock() {
                    Ok(m) => m,
                    Err(_) => return false,
                };
                out = m.resume_hold(p.stage, p.key, o.edit, &s.mocks.rules());
                continue;
            }
            let Some(wait) = out.wait else { return true };
            waiting = Some(Hold::new(self));
            std::thread::sleep(wait);
            m = match self.mocker.lock() {
                Ok(m) => m,
                Err(_) => return false,
            };
            out = m.resume(&s.mocks.rules());
        }
    }

    /// Holds the exchange `p` describes. A relay that waits gets how the hold ended, once it did;
    /// otherwise `later` hands the hold to the connection's timer thread (none: the exchange
    /// wasn't held, so it goes on now).
    fn open_hold<'a>(
        &'a self,
        s: &Shared,
        p: &crate::breakpoint::Pause,
        later: &dyn Fn(Later),
        waiting: &mut Option<Hold<'a>>,
    ) -> Option<crate::breakpoint::Outcome> {
        let Some(h) = s.breakpoints.open(p) else { return Some(crate::breakpoint::Outcome::unheld(&p.breakpoint)) };
        if p.blocking {
            // The device side stays open meanwhile, as for a delay.
            *waiting = Some(Hold::new(self));
            let o = h.wait();
            s.breakpoints.close(&h);
            Some(o)
        } else {
            later(Later::Hold(h));
            None
        }
    }

    /// Goes on after hold `h` ended as `o` says, on the timer thread of a connection that didn't
    /// wait. Returns whether the relay goes on.
    #[cfg_attr(not(feature = "inspect"), allow(dead_code))]
    #[allow(clippy::too_many_arguments)]
    pub fn release_hold(
        &self,
        s: &Shared,
        host: &str,
        watch: Option<&Watch>,
        h: &crate::breakpoint::Hold,
        o: crate::breakpoint::Outcome,
        device: Sink<'_>,
        origin: Sink<'_>,
        later: &dyn Fn(Later),
    ) -> bool {
        s.breakpoints.close(h);
        mark_held(watch, h.key, &o.note);
        let Ok(mut m) = self.mocker.lock() else { return false };
        let out = m.resume_hold(h.stage, h.key, o.edit, &s.mocks.rules());
        let ok = self.drive(s, host, watch, m, out, device, origin, later);
        // Its output is queued (or won't come): the relay may close the device side now.
        self.unhold();
        ok
    }

    /// The origin closed its side: sends what the mocker says the device still needs first.
    #[cfg_attr(not(feature = "inspect"), allow(dead_code))]
    pub fn origin_closed(&self, s: &Shared, watch: Option<&Watch>, device: Sink<'_>) {
        let Ok(mut m) = self.mocker.lock() else { return };
        let out = crate::mock::Out { device: m.origin_closed(), ..Default::default() };
        self.to_device(s, watch, &out);
        drop(m);
        self.flush(device);
    }

    /// Sends `stream`'s answer, its delay over.
    #[cfg_attr(not(feature = "inspect"), allow(dead_code))]
    pub fn release(&self, s: &Shared, watch: Option<&Watch>, stream: u32, device: Sink<'_>) {
        let Ok(mut m) = self.mocker.lock() else { return };
        let out = crate::mock::Out { device: m.release(stream), ..Default::default() };
        self.to_device(s, watch, &out);
        drop(m);
        self.unhold();
        self.flush(device);
    }
}

/// One answer held back, let go on drop.
struct Hold<'a>(&'a Mocking);

impl<'a> Hold<'a> {
    fn new(m: &'a Mocking) -> Self {
        m.hold();
        Hold(m)
    }
}

impl Drop for Hold<'_> {
    fn drop(&mut self) {
        self.0.unhold();
    }
}

/// Says on exchange `key`'s flow what a breakpoint did to it.
fn mark_held(watch: Option<&Watch>, key: u32, note: &str) {
    if let Some(w) = watch {
        w.mark(key, crate::capture::Mark::Held(note.to_owned()));
    }
}

/// What a relay's timer thread is to do on its own (#708, #709).
#[cfg_attr(not(feature = "inspect"), allow(dead_code))]
pub(crate) enum Later {
    /// Send `stream`'s answer after the delay.
    Answer(Duration, u32),
    /// Resolve a hold when it is released or its timeout runs out.
    Hold(Arc<crate::breakpoint::Hold>),
}

/// The profile's latency, once per turn from request to response.
pub(crate) fn turnaround(s: &Shared, host: &str, up: bool, last_up: &AtomicBool) {
    if !up && last_up.swap(false, Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(u64::from(s.profile().for_host(host).latency_ms)));
    } else if up {
        last_up.store(true, Ordering::Relaxed);
    }
}

/// A cheap percent roll (0..100) without a rand dependency.
pub(crate) fn fastrand_percent() -> u32 {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
    let mut x = u64::from(nanos) ^ 0x9e37_79b9_7f4a_7c15;
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
    x ^= x >> 33;
    (x % 100) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A mocker that answers the device with a fixed string on every `server` call, and sends
    /// the device's bytes on.
    struct Echo;

    impl crate::mock::Mocker for Echo {
        fn client(&mut self, data: &[u8], _: &crate::mock::Rules) -> crate::mock::Out {
            crate::mock::Out { origin: data.to_vec(), ..Default::default() }
        }
        fn resume(&mut self, _: &crate::mock::Rules) -> crate::mock::Out {
            Default::default()
        }
        fn server(&mut self, data: &[u8]) -> crate::mock::Out {
            crate::mock::Out { device: data.to_vec(), ..Default::default() }
        }
    }

    /// A write to the device that blocks (its app isn't reading until its upload is read) doesn't
    /// hold the mocker: the other direction still gets through it, which is what reads the upload.
    /// What was queued behind the blocked write goes out in the order it was made.
    #[test]
    fn a_blocked_device_write_does_not_hold_the_mocker() {
        use std::sync::mpsc;
        let dir = std::env::temp_dir().join(format!("sim-netshape-outbox-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let proxy = Proxy::start(dir.join("p.conf")).expect("proxy");
        let s = &*proxy.shared;
        let mocking = Mocking::new(Box::new(Echo));
        let (entered_tx, entered_rx) = mpsc::channel::<()>();
        let (go_tx, go_rx) = mpsc::channel::<()>();
        let go_rx = Mutex::new(go_rx);
        let wrote = Mutex::new(Vec::<u8>::new());
        let device = |b: &[u8]| {
            let first = wrote.lock().expect("wrote").is_empty();
            if first {
                entered_tx.send(()).ok();
                go_rx.lock().expect("go").recv().ok();
            }
            wrote.lock().expect("wrote").extend_from_slice(b);
            true
        };
        let origin = |_: &[u8]| true;
        std::thread::scope(|scope| {
            let down = scope.spawn(|| mocking.down(s, "a.test", None, b"one", &device, &origin, &|_| {}));
            entered_rx.recv_timeout(Duration::from_secs(10)).expect("the first write is blocked");
            // The mocker is free: the upload gets through it, and so does another answer.
            let (done_tx, done_rx) = mpsc::channel();
            let (mocking, device, origin) = (&mocking, &device, &origin);
            let up = scope.spawn(move || {
                let ok = mocking.up(s, "a.test", None, b"upload", device, origin, &|_| {});
                let more = mocking.down(s, "a.test", None, b"two", device, origin, &|_| {});
                done_tx.send((ok, more)).ok();
            });
            assert_eq!(done_rx.recv_timeout(Duration::from_secs(10)).expect("the mocker was held by a blocked write"), (true, true));
            go_tx.send(()).expect("go");
            assert!(down.join().expect("down"));
            up.join().expect("up");
        });
        assert_eq!(&*wrote.lock().expect("wrote"), b"onetwo", "in the order the mocker made them");
        std::fs::remove_dir_all(dir).ok();
    }

    /// A close doesn't overtake bytes another thread is still writing: `down` returns at once when
    /// a flusher is busy (it takes the queue too), so the relay settles the outbox before it ends
    /// the device side, or the tail of an answer is lost (the origin's last DATA and its EOF while
    /// a timer thread writes a large delayed answer).
    #[test]
    fn settling_waits_for_the_thread_that_is_writing() {
        use std::sync::mpsc;
        let dir = std::env::temp_dir().join(format!("sim-netshape-settle-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let proxy = Proxy::start(dir.join("p.conf")).expect("proxy");
        let s = &*proxy.shared;
        let mocking = Mocking::new(Box::new(Echo));
        let (entered_tx, entered_rx) = mpsc::channel::<()>();
        let (go_tx, go_rx) = mpsc::channel::<()>();
        let go_rx = Mutex::new(go_rx);
        let wrote = Mutex::new(Vec::<u8>::new());
        let device = |b: &[u8]| {
            let first = wrote.lock().expect("wrote").is_empty();
            if first {
                entered_tx.send(()).ok();
                go_rx.lock().expect("go").recv().ok();
            }
            wrote.lock().expect("wrote").extend_from_slice(b);
            true
        };
        let origin = |_: &[u8]| true;
        std::thread::scope(|scope| {
            let timer = scope.spawn(|| mocking.down(s, "a.test", None, b"delayed answer", &device, &origin, &|_| {}));
            entered_rx.recv_timeout(Duration::from_secs(10)).expect("the first write is blocked");
            let (done_tx, done_rx) = mpsc::channel();
            let (mocking, device, origin, wrote) = (&mocking, &device, &origin, &wrote);
            let last = scope.spawn(move || {
                // The origin's last bytes return at once, as the writer is busy; then it closes.
                let more = mocking.down(s, "a.test", None, b" last", device, origin, &|_| {});
                let settled = mocking.settle();
                done_tx.send((more, settled, wrote.lock().expect("wrote").clone())).ok();
            });
            assert!(done_rx.recv_timeout(Duration::from_millis(300)).is_err(), "settled while bytes were still queued");
            go_tx.send(()).expect("go");
            let (more, settled, at_close) = done_rx.recv_timeout(Duration::from_secs(10)).expect("settled");
            assert!(more && settled);
            assert_eq!(at_close, b"delayed answer last", "everything was written before the close");
            assert!(timer.join().expect("timer"));
            last.join().expect("last");
        });
        std::fs::remove_dir_all(dir).ok();
    }

    /// A held answer keeps `settle` waiting until it is queued and written, and no longer than
    /// its bound when it never comes.
    #[test]
    fn settling_waits_for_held_answers_within_a_bound() {
        let mocking = Mocking::new(Box::new(Echo));
        assert!(mocking.settle(), "nothing held, nothing to wait for");
        mocking.hold();
        let t = Instant::now();
        assert!(mocking.settle_within(Duration::from_millis(200)), "a bound that runs out isn't a failed write");
        assert!(t.elapsed() >= Duration::from_millis(200), "it waited for the held answer");
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(100));
                mocking.unhold();
            });
            let t = Instant::now();
            assert!(mocking.settle_within(Duration::from_secs(30)));
            assert!(t.elapsed() < Duration::from_secs(10), "released as soon as the answer was");
        });
    }

    /// A panic holding the outbox may have lost bytes: the device side then fails, loudly.
    #[test]
    fn a_poisoned_outbox_fails_the_device_side() {
        let proxy_dir = std::env::temp_dir().join(format!("sim-netshape-poison-{}", std::process::id()));
        std::fs::create_dir_all(&proxy_dir).expect("dir");
        let proxy = Proxy::start(proxy_dir.join("p.conf")).expect("proxy");
        let s = &*proxy.shared;
        let mocking = Mocking::new(Box::new(Echo));
        let _ = std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    let _held = mocking.outbox.lock().expect("outbox");
                    panic!("poison the outbox");
                })
                .join()
        });
        let device = |_: &[u8]| true;
        let origin = |_: &[u8]| true;
        assert!(!mocking.down(s, "a.test", None, b"x", &device, &origin, &|_| {}), "the relay ends");
        assert!(!mocking.settle());
        std::fs::remove_dir_all(proxy_dir).ok();
    }

    #[test]
    fn a_relay_grows_while_reads_fill_it_and_unlimited() {
        assert_eq!(relay_size(RELAY_MIN, 100, 0), RELAY_MIN, "a short read keeps the size");
        assert_eq!(relay_size(RELAY_MIN, RELAY_MIN, 0), 2 * RELAY_MIN);
        let mut len = RELAY_MIN;
        for _ in 0..10 {
            len = relay_size(len, len, 0);
        }
        assert_eq!(len, RELAY_MAX, "it stops at the most");
        assert_eq!(relay_size(RELAY_MAX, RELAY_MAX, 750), RELAY_MIN, "a rate brings it back");
        assert_eq!(relay_size(RELAY_MIN, RELAY_MIN, 750), RELAY_MIN, "and keeps it there");
    }

    #[test]
    fn parses_authorities_and_uris() {
        assert_eq!(split_host("example.com:8443", 443), ("example.com".into(), 8443));
        assert_eq!(split_host("example.com", 443), ("example.com".into(), 443));
        assert_eq!(split_host("[::1]:8080", 443), ("::1".into(), 8080));
        assert_eq!(split_host("[2001:db8::1]", 443), ("2001:db8::1".into(), 443));
        assert_eq!(split_uri("http://a.test:81/x?y=1"), Some(("a.test".into(), 81, "/x?y=1".into())));
        assert_eq!(split_uri("http://a.test"), Some(("a.test".into(), 80, "/".into())));
        assert_eq!(split_uri("https://a.test/"), None);
    }

    /// A flow from a proxy that predates inspection (or has it off) parses, with every new field
    /// empty, and one with them round-trips.
    #[test]
    fn flows_without_inspection_fields_still_parse() {
        let old = r#"{"started":1795430467,"method":"CONNECT","host":"api.test","port":443,"outcome":"ok","bytes_up":10,"bytes_down":20,"millis":30}"#;
        let f: Flow = serde_json::from_str(old).expect("old flow");
        assert_eq!((f.started_ms, f.seq, f.status, f.inspect.as_deref()), (0, 0, None, None));
        assert!(f.request_headers.is_empty() && f.response_body.is_none());
        // Writing a flow without inspection adds none of the new fields.
        let written = serde_json::to_value(Flow::connection("CONNECT", "api.test", 443)).expect("json");
        assert!(written.get("status").is_none() && written.get("request_headers").is_none() && written.get("inspect").is_none());
        let mut new = Flow::connection("GET", "api.test", 443);
        // The monotonic stamp is the process's own: it isn't written.
        new.started_mono_ns = 0;
        new.status = Some(200);
        new.request_headers = vec![("accept".into(), "*/*".into())];
        new.response_body = Some(Body { size: 2, encoding: "utf8".into(), data: "{}".into(), ..Body::default() });
        let text = serde_json::to_string(&new).expect("json");
        assert!(text.contains(r#""request_headers":[["accept","*/*"]]"#), "{text}");
        assert_eq!(serde_json::from_str::<Flow>(&text).expect("round trip"), new);
    }

    /// Every flow carries the id of the proxy that logged it: one per start, kept as the log
    /// ages, so a reader tells a restart (new id, numbers from 1) from a log that only aged.
    #[test]
    fn flows_carry_their_proxy_instance_id() {
        let dir = std::env::temp_dir().join(format!("sim-netshape-id-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let (a, b) = (Proxy::start(dir.join("a.conf")).expect("proxy"), Proxy::start(dir.join("b.conf")).expect("proxy"));
        for p in [&a, &b] {
            for _ in 0..(MAX_FLOWS + 5) {
                p.shared.record(Flow::connection("GET", "a.test", 443));
            }
        }
        let ids = |p: &Proxy| p.flows_since(0, false).iter().map(|f| f.proxy_id).collect::<std::collections::HashSet<_>>();
        let (ia, ib) = (ids(&a), ids(&b));
        assert!(ia.len() == 1 && ib.len() == 1 && ia != ib, "{ia:?} {ib:?}");
        assert!(!ia.contains(&0) && !ib.contains(&0));
        std::fs::remove_dir_all(dir).ok();
    }

    /// The log keeps 500 flows and at most its body budget, dropping the oldest bodies first.
    #[test]
    fn the_log_is_bounded_in_flows_and_body_bytes() {
        let dir = std::env::temp_dir().join(format!("sim-netshape-log-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let proxy = Proxy::start(dir.join("p.conf")).expect("proxy");
        let big = "x".repeat(MAX_HELD / 4 + 1);
        for i in 0..(MAX_FLOWS + 10) {
            let mut f = Flow::connection("GET", "a.test", 443);
            if i >= MAX_FLOWS {
                f.response_body = Some(Body { size: big.len() as u64, encoding: "utf8".into(), data: big.clone(), ..Body::default() });
            }
            proxy.shared.record(f);
        }
        let all = proxy.flows_since(0, true);
        assert_eq!(all.len(), MAX_FLOWS);
        assert_eq!(all[0].seq, 11);
        let with_bodies = all.iter().filter(|f| f.response_body.is_some()).count();
        assert_eq!(with_bodies, 3, "only three fit the budget");
        assert!(all.last().is_some_and(|f| f.response_body.is_some()), "the newest keep theirs");
        assert!(proxy.flows().iter().all(|f| f.response_body.is_none()), "a listing leaves them out");
        assert!(proxy.flow(all[MAX_FLOWS - 1].seq).is_some_and(|f| f.response_body.is_some()));
        assert_eq!(proxy.flows_since(all[MAX_FLOWS - 2].seq, false).len(), 1);
        // An export says what the log let go of: ten flows whole, seven flows' bodies.
        let (exported, stats) = proxy.export(true);
        assert_eq!(exported, all);
        assert_eq!(stats, LogStats { kept: MAX_FLOWS, dropped_flows: 10, bodies_dropped: 7, headers_dropped: 0 });
        assert!(proxy.export(false).0.iter().all(|f| f.response_body.is_none()));
        assert!(!proxy.inspecting() && proxy.pinned().is_empty());
        std::fs::remove_dir_all(dir).ok();
    }

    /// Header lists are held against the same budget as bodies: the log counts them, gives up the
    /// oldest flows' bodies and then their headers to stay within it, and keeps the count true
    /// when a flow leaves the log.
    fn ws_frame(n: u64, payload: &str) -> crate::ws::WsFrame {
        let body = Body { size: payload.len() as u64, encoding: "utf8".into(), data: payload.into(), ..Body::default() };
        crate::ws::WsFrame {
            at_ms: n,
            dir: "up".into(),
            opcode: "text".into(),
            size: payload.len() as u64,
            body: Some(body),
            ..Default::default()
        }
    }

    /// The frames' payloads are charged as the session keeps them; `ws_append` is what the log does.
    fn ws_news(proxy: &Proxy, seq: u64, frames: Vec<crate::ws::WsFrame>, keep: usize, closed: bool) {
        let held: usize = frames.iter().map(crate::ws::WsFrame::held).sum();
        proxy.shared.budget.add(held);
        let d = crate::ws::Delta { frames, held, keep, bytes_up: 7, bytes_down: 9, millis: 11, closed };
        proxy.shared.ws_append(seq, proxy.shared.generation(), d);
    }

    /// A wanted observer is told once, with the final state, when a logged WebSocket closes; not at
    /// each news, and not when nobody wants flows.
    #[test]
    fn an_observer_is_told_when_a_websocket_closes() {
        struct Closed(Mutex<Vec<Flow>>, AtomicBool);
        impl FlowObserver for Closed {
            fn wanted(&self) -> bool {
                self.1.load(Ordering::SeqCst)
            }
            fn flow(&self, _: &Flow) {}
            fn flow_closed(&self, flow: &Flow) {
                self.0.lock().expect("flows").push(flow.clone());
            }
        }
        let dir = sim_core::scratch::Scratch::new("sim-netshape-wsclose");
        let proxy = Proxy::start(dir.join("p.conf")).expect("proxy");
        let seen = Arc::new(Closed(Mutex::new(Vec::new()), AtomicBool::new(true)));
        proxy.set_observer(Some(seen.clone()));
        let mut flow = Flow::connection("GET", "chat.test", 443);
        flow.status = Some(101);
        flow.ws_open = true;
        let seq = proxy.shared.record_at(flow, None).expect("logged");
        ws_news(&proxy, seq, vec![ws_frame(1, "one")], 1000, false);
        assert!(seen.0.lock().expect("flows").is_empty(), "an open socket is not news to the observer");
        ws_news(&proxy, seq, vec![ws_frame(2, "two")], 1000, true);
        let got = seen.0.lock().expect("flows").clone();
        assert_eq!((got.len(), got[0].seq, got[0].millis, got[0].bytes_up, got[0].ws_open), (1, seq, 11, 7, false));
        assert!(got[0].ws_frames.iter().all(|f| f.body.is_none()), "payloads stay out of the copy");
        seen.1.store(false, Ordering::SeqCst);
        ws_news(&proxy, seq, vec![], 1000, true);
        assert_eq!(seen.0.lock().expect("flows").len(), 1, "unwanted: no copy");
    }

    /// An open WebSocket's flow is in the log with its first frames, a read after a cursor returns
    /// only the new ones, and the budget follows what the log keeps.
    #[test]
    fn an_open_websockets_frames_join_its_flow_while_it_is_open() {
        let dir = std::env::temp_dir().join(format!("sim-netshape-ws-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let proxy = Proxy::start(dir.join("p.conf")).expect("proxy");
        let mut flow = Flow::connection("GET", "chat.test", 443);
        flow.status = Some(101);
        flow.ws_open = true;
        let seq = proxy.shared.record_at(flow, None).expect("logged");
        let open = proxy.flows_since(0, true);
        assert_eq!((open.len(), open[0].ws_open, open[0].ws_frames.len()), (1, true, 0), "listed at the upgrade");
        ws_news(&proxy, seq, vec![ws_frame(1, "one"), ws_frame(2, "two")], 1000, false);
        let mut read = proxy.flow(seq).expect("flow");
        assert_eq!((read.ws_frames.len(), read.ws_open, read.bytes_up, read.bytes_down, read.millis), (2, true, 7, 9, 11));
        assert_eq!(proxy.held_bytes(), 6);
        read.ws_cursor(Some(0));
        assert_eq!(read.ws_next, 2);
        ws_news(&proxy, seq, vec![ws_frame(3, "three")], 1000, false);
        let mut next = proxy.flow(seq).expect("flow");
        next.ws_cursor(Some(read.ws_next));
        assert_eq!((next.ws_frames.iter().map(|f| f.at_ms).collect::<Vec<_>>(), next.ws_next), (vec![3], 3), "only the new frame");
        assert_eq!(next.ws_dropped, 0);
        // A cursor past the end gives none; one from before the log's oldest gives all it holds.
        let mut none = proxy.flow(seq).expect("flow");
        none.ws_cursor(Some(9));
        assert!(none.ws_frames.is_empty() && none.ws_next == 3);
        // Over its limit the oldest frames go, counted, and their budget goes back.
        ws_news(&proxy, seq, vec![ws_frame(4, "four")], 9, true);
        let end = proxy.flow(seq).expect("flow");
        assert_eq!((end.ws_frames.iter().map(|f| f.at_ms).collect::<Vec<_>>(), end.ws_dropped, end.ws_open), (vec![3, 4], 2, false));
        assert_eq!(proxy.held_bytes(), 9, "five and four");
        let mut gap = end.clone();
        gap.ws_cursor(Some(1));
        assert_eq!((gap.ws_frames.len(), gap.ws_dropped, gap.ws_next), (2, 2, 4), "after 1, from the oldest held: a gap ws_dropped shows");
        // Leaving the log (or a flow that never was) gives the budget back.
        ws_news(&proxy, seq + 99, vec![ws_frame(5, "lost")], 1000, false);
        assert_eq!(proxy.held_bytes(), 9);
        for _ in 0..MAX_FLOWS {
            proxy.shared.record(Flow::connection("GET", "a.test", 443));
        }
        assert_eq!(proxy.held_bytes(), 0);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn the_log_counts_header_lists_in_its_budget() {
        let dir = std::env::temp_dir().join(format!("sim-netshape-hdr-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let proxy = Proxy::start(dir.join("p.conf")).expect("proxy");
        let flow_with = |n: usize| {
            let mut f = Flow::connection("GET", "a.test", 443);
            // One header list of about `n` bytes, by HTTP/2's count.
            f.request_headers = vec![("x-pad".to_owned(), "h".repeat(n - 5 - 32))];
            f
        };
        let one = MAX_HELD / 4;
        proxy.shared.record(flow_with(one));
        assert_eq!(proxy.held_bytes(), one, "a header list is counted");
        for _ in 0..3 {
            proxy.shared.record(flow_with(one));
        }
        assert_eq!(proxy.held_bytes(), 4 * one);
        // The fifth would pass the budget: the oldest flow's headers go, its status and sizes stay.
        let mut f = flow_with(one);
        f.status = Some(200);
        proxy.shared.record(f);
        let all = proxy.flows_since(0, false);
        assert_eq!(all.len(), 5);
        assert!(all[0].request_headers.is_empty() && all[1].request_headers.len() == 1, "the oldest give theirs up first");
        assert!(proxy.held_bytes() <= MAX_HELD, "{}", proxy.held_bytes());
        // Leaving the log gives the count back.
        for _ in 0..MAX_FLOWS {
            proxy.shared.record(Flow::connection("GET", "a.test", 443));
        }
        assert_eq!(proxy.held_bytes(), 0, "{}", proxy.held_bytes());
        // Bodies go before headers do.
        let quarter = "b".repeat(one);
        let with_body = || {
            let mut f = flow_with(one - 1);
            f.response_body = Some(Body { size: quarter.len() as u64, encoding: "utf8".into(), data: quarter.clone(), ..Body::default() });
            f
        };
        let other = Proxy::start(dir.join("q.conf")).expect("proxy");
        other.shared.record(with_body());
        other.shared.record(flow_with(one));
        assert_eq!(other.held_bytes(), 3 * one - 1);
        other.shared.record(flow_with(one));
        other.shared.record(flow_with(one));
        let all = other.flows_since(0, true);
        assert!(all[0].response_body.is_none() && all[0].request_headers.len() == 1, "its body went, its headers stayed");
        assert!(all.iter().all(|f| f.request_headers.len() == 1));
        assert!(other.held_bytes() <= MAX_HELD);
        std::fs::remove_dir_all(dir).ok();
    }

    /// Turning inspection off leaves no credentials in what the log kept of decrypted flows, and
    /// a flow captured under the earlier inspector can't be logged after it.
    #[cfg(feature = "inspect")]
    #[test]
    fn off_redacts_what_the_log_kept_and_a_late_flow_is_dropped() {
        let dir = std::env::temp_dir().join(format!("sim-netshape-off-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let proxy = Proxy::start(dir.join("p.conf")).expect("proxy");
        let mut f = Flow::connection("GET", "a.test", 443);
        f.inspect = Some("decrypted".into());
        f.url = Some("https://a.test/x?api_key=SECRET&q=1".into());
        f.request_headers = vec![("Authorization".into(), "Bearer SECRET".into()), ("Accept".into(), "*/*".into())];
        proxy.record_flow(f);
        let before = proxy.shared.generation();
        let shown = proxy.flow(1).expect("flow");
        assert_eq!(shown.request_headers[0].1, "Bearer SECRET");
        proxy.set_inspector(None);
        let after = proxy.flow(1).expect("flow");
        assert_eq!(after.request_headers[0].1, crate::capture::REDACTED);
        assert_eq!(after.request_headers[1].1, "*/*");
        assert_eq!(after.url.as_deref(), Some("https://a.test/x?api_key=[redacted]&q=1"));
        // A flow from before the change: dropped under the log's lock.
        let mut late = Flow::connection("GET", "a.test", 443);
        late.inspect = Some("decrypted".into());
        proxy.shared.record_at(late, Some(before));
        assert_eq!(proxy.flows_since(0, false).len(), 1);
        // It took no seq: the next flow follows the last logged one, and none counts as dropped.
        assert_eq!(proxy.shared.record_at(Flow::connection("GET", "a.test", 443), None), Some(2));
        let (window, flows) = proxy.read_flows(None, 0, false);
        assert_eq!((window.first, window.next, window.dropped_since(0)), (1, 3, 0));
        assert_eq!(flows.iter().map(|f| f.seq).collect::<Vec<_>>(), [1, 2]);
        std::fs::remove_dir_all(dir).ok();
    }

    struct Seen {
        want: AtomicBool,
        flows: Mutex<Vec<Flow>>,
    }

    impl FlowObserver for Seen {
        fn wanted(&self) -> bool {
            self.want.load(Ordering::SeqCst)
        }
        fn flow(&self, flow: &Flow) {
            self.flows.lock().expect("flows").push(flow.clone());
        }
    }

    /// The observer is told of a completed flow with the host's monotonic stamp of its start (taken
    /// around the request, within 5 ms), only while it wants flows, and the stamp stays out of the
    /// serialized flow (`network_flows`, HAR).
    #[test]
    fn an_observer_sees_each_completed_flow_with_its_monotonic_start() {
        let origin = TcpListener::bind("127.0.0.1:0").expect("origin");
        let origin_port = origin.local_addr().expect("addr").port();
        std::thread::spawn(move || {
            for mut s in origin.incoming().flatten() {
                let mut b = [0u8; 4];
                if s.read_exact(&mut b).is_ok() {
                    let _ = s.write_all(b"pong");
                }
            }
        });
        let dir = std::env::temp_dir().join(format!("sim-netshape-observer-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let proxy = Proxy::start(dir.join("p.conf")).expect("proxy");
        let seen = Arc::new(Seen { want: AtomicBool::new(true), flows: Mutex::default() });
        proxy.set_observer(Some(seen.clone()));
        let tunnel = || {
            let mut c = TcpStream::connect(("127.0.0.1", proxy.port)).expect("connect");
            c.write_all(format!("CONNECT 127.0.0.1:{origin_port} HTTP/1.1\r\n\r\n").as_bytes()).expect("connect line");
            let mut head = [0u8; 39];
            c.read_exact(&mut head).expect("head");
            c.write_all(b"ping").expect("ping");
            let mut body = Vec::new();
            c.read_to_end(&mut body).expect("pong");
        };
        let wait = |n: usize| {
            let end = Instant::now() + Duration::from_secs(5);
            while seen.flows.lock().expect("flows").len() < n && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        let before = sim_hostclock::mono_ns();
        tunnel();
        let after = sim_hostclock::mono_ns();
        wait(1);
        let flows = seen.flows.lock().expect("flows").clone();
        assert_eq!(flows.len(), 1);
        let slack = 5_000_000;
        assert!(
            flows[0].started_mono_ns >= before.saturating_sub(slack) && flows[0].started_mono_ns <= after + slack,
            "{} outside {before}..{after}",
            flows[0].started_mono_ns
        );
        assert_eq!((flows[0].method.as_str(), flows[0].seq), ("CONNECT", 1));
        assert!(serde_json::to_value(&flows[0]).expect("json").get("started_mono_ns").is_none(), "the listing is unchanged");
        // Not wanted: not told, and the log still has the flow.
        seen.want.store(false, Ordering::SeqCst);
        tunnel();
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(seen.flows.lock().expect("flows").len(), 1);
        assert_eq!(proxy.flows().len(), 2);
        // Cleared: nobody is told.
        seen.want.store(true, Ordering::SeqCst);
        proxy.set_observer(None);
        tunnel();
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(seen.flows.lock().expect("flows").len(), 1);
        std::fs::remove_dir_all(dir).ok();
    }

    /// A local origin, the proxy, and a client: CONNECT tunnels data, offline refuses, latency delays.
    #[test]
    fn tunnels_shapes_and_refuses() {
        let origin = TcpListener::bind("127.0.0.1:0").expect("origin");
        let origin_port = origin.local_addr().expect("addr").port();
        std::thread::spawn(move || {
            for s in origin.incoming().flatten() {
                std::thread::spawn(move || {
                    let mut s = s;
                    let mut b = [0u8; 4];
                    if s.read_exact(&mut b).is_ok() {
                        let _ = s.write_all(&[7u8; 20_000]);
                    }
                });
            }
        });
        let dir = std::env::temp_dir().join(format!("sim-netshape-proxy-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let conf = dir.join("p.conf");
        std::fs::write(&conf, Profile::default().to_conf()).expect("conf");
        let proxy = Proxy::start(conf.clone()).expect("proxy");
        let fetch = || -> io::Result<(usize, Duration)> {
            let t = Instant::now();
            let mut c = TcpStream::connect(("127.0.0.1", proxy.port))?;
            c.write_all(format!("CONNECT 127.0.0.1:{origin_port} HTTP/1.1\r\n\r\n").as_bytes())?;
            let mut head = [0u8; 39];
            c.read_exact(&mut head)?;
            c.write_all(b"ping")?;
            let mut body = Vec::new();
            c.read_to_end(&mut body)?;
            Ok((body.len(), t.elapsed()))
        };
        // Reload on every profile read, so a write is seen by the next flow without waiting out the throttle.
        proxy.shared.recheck_ms.store(0, Ordering::Relaxed);
        assert_eq!(fetch().expect("plain").0, 20_000);
        std::fs::write(&conf, Profile { latency_ms: 300, ..Profile::default() }.to_conf()).expect("conf");
        let (n, took) = fetch().expect("slow");
        assert_eq!(n, 20_000);
        assert!(took >= Duration::from_millis(550), "{took:?}");
        std::fs::write(&conf, Profile { offline: true, ..Profile::default() }.to_conf()).expect("conf");
        assert!(fetch().is_err());
        // SOCKS5 CONNECT to the same origin, by address, with a per-host offline rule for another name.
        std::fs::write(
            &conf,
            Profile {
                rules: vec![crate::Rule { pattern: "blocked.test".into(), offline: Some(true), ..crate::Rule::default() }],
                ..Profile::default()
            }
            .to_conf(),
        )
        .expect("conf");
        let mut c = TcpStream::connect(("127.0.0.1", proxy.port)).expect("socks");
        c.write_all(&[5, 1, 0]).expect("greet");
        let mut g = [0u8; 2];
        c.read_exact(&mut g).expect("method");
        let mut req = vec![5, 1, 0, 1, 127, 0, 0, 1];
        req.extend_from_slice(&origin_port.to_be_bytes());
        c.write_all(&req).expect("req");
        let mut rep = [0u8; 10];
        c.read_exact(&mut rep).expect("reply");
        assert_eq!(rep[1], 0);
        c.write_all(b"ping").expect("ping");
        let mut body = Vec::new();
        c.read_to_end(&mut body).expect("body");
        assert_eq!(body.len(), 20_000);
        drop(c); // a flow is logged once both directions close
        // Wait for the log to hold what this test made, however long a loaded host takes to log it. Flows are
        // logged as they close, so on a loaded host a CONNECT can come after the SOCKS one: no order is assumed.
        let logged = |flows: &[Flow]| {
            flows.iter().filter(|f| f.outcome == "ok").count() == 3
                && flows.iter().any(|f| f.outcome == "refused")
                && flows.iter().any(|f| f.method == "SOCKS")
        };
        let t = Instant::now();
        while !logged(&proxy.flows()) && t.elapsed() < Duration::from_secs(20) {
            std::thread::sleep(Duration::from_millis(20));
        }
        let flows = proxy.flows();
        assert_eq!(flows.iter().filter(|f| f.outcome == "ok").count(), 3);
        assert!(flows.iter().any(|f| f.outcome == "refused"));
        assert_eq!(flows.iter().filter(|f| f.outcome == "ok" && f.method == "SOCKS").count(), 1);
        assert!(flows.iter().filter(|f| f.outcome == "ok").all(|f| f.bytes_down >= 20_000));
        assert!(flows.iter().all(|f| f.inspect.is_none() && f.status.is_none()), "nothing is read with inspection off");
        std::fs::remove_dir_all(dir).ok();
    }

    /// Two profiles of one length written in one mtime tick (offline, then back with a latency): the
    /// proxy kept the first and stayed offline (#5010).
    #[test]
    fn a_second_write_in_one_mtime_tick_is_read() {
        let dir = std::env::temp_dir().join(format!("sim-netshape-tick-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let conf = dir.join("p.conf");
        let tick = SystemTime::now();
        let write = |p: Profile| {
            let text = p.to_conf();
            std::fs::write(&conf, &text).expect("conf");
            std::fs::File::options().write(true).open(&conf).and_then(|f| f.set_modified(tick)).expect("mtime");
            text.len()
        };
        let offline = write(Profile { offline: true, ..Profile::default() });
        let proxy = Proxy::start(conf.clone()).expect("proxy");
        assert!(proxy.shared.profile().offline);
        assert_eq!(write(Profile { latency_ms: 1, ..Profile::default() }), offline, "the same length");
        std::thread::sleep(Duration::from_millis(proxy.shared.recheck_ms.load(Ordering::Relaxed) + 50));
        let now = proxy.shared.profile();
        assert_eq!((now.offline, now.latency_ms), (false, 1));
        std::fs::remove_dir_all(dir).ok();
    }

    /// Going offline ends the connections already open (#4102): an idle `CONNECT` tunnel and a kept
    /// HTTP/1.1 connection close within 2 s with no traffic of their own, first under a host's rule,
    /// then all; a tunnel to a host whose rule doesn't match goes on until then.
    #[test]
    fn going_offline_ends_open_connections() {
        let origin = TcpListener::bind("127.0.0.1:0").expect("origin");
        let port = origin.local_addr().expect("addr").port();
        // Answers every read, whatever it says, until the client closes.
        std::thread::spawn(move || {
            for mut s in origin.incoming().flatten() {
                std::thread::spawn(move || {
                    let mut b = [0u8; 1024];
                    while s.read(&mut b).is_ok_and(|n| n > 0) {
                        if s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok").is_err() {
                            break;
                        }
                    }
                });
            }
        });
        let dir = std::env::temp_dir().join(format!("sim-netshape-cut-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let conf = dir.join("p.conf");
        // As `write_profile` does: a rename, so no reader sees half a file.
        let set = |p: Profile| {
            std::fs::write(dir.join("tmp"), p.to_conf()).expect("conf");
            std::fs::rename(dir.join("tmp"), &conf).expect("rename");
        };
        set(Profile::default());
        let proxy = Proxy::start(conf.clone()).expect("proxy");
        let ask = |c: &mut TcpStream, req: &str| -> io::Result<()> {
            c.write_all(req.as_bytes())?;
            let mut answer = [0u8; 40];
            c.read_exact(&mut answer)
        };
        let connect = || {
            let c = TcpStream::connect(("127.0.0.1", proxy.port)).expect("connect");
            c.set_read_timeout(Some(Duration::from_secs(10))).expect("timeout");
            c
        };
        let tunnel_to = |host: &str| {
            let mut c = connect();
            c.write_all(format!("CONNECT {host}:{port} HTTP/1.1\r\n\r\n").as_bytes()).expect("head");
            c.read_exact(&mut [0u8; 39]).expect("established");
            ask(&mut c, "hello").expect("before");
            c
        };
        let get = format!("GET http://localhost:{port}/ HTTP/1.1\r\nHost: localhost:{port}\r\n\r\n");
        let (mut other, mut tunnel, mut plain) = (tunnel_to("127.0.0.1"), tunnel_to("localhost"), connect());
        ask(&mut plain, &get).expect("before");
        // An end or a reset, not the read timeout: what a client blocked on the connection sees.
        let ended = |c: &mut TcpStream| match c.read(&mut [0u8; 1]) {
            Ok(n) => n == 0,
            Err(e) => e.kind() == io::ErrorKind::ConnectionReset,
        };
        set(Profile {
            rules: vec![crate::Rule { pattern: "localhost".into(), offline: Some(true), ..crate::Rule::default() }],
            ..Profile::default()
        });
        assert!(ended(&mut tunnel), "the tunnel");
        assert!(ended(&mut plain), "the plain connection");
        std::thread::sleep(OFFLINE_CHECK * 2);
        ask(&mut other, "hello").expect("another host's tunnel goes on");
        set(Profile { offline: true, ..Profile::default() });
        assert!(ended(&mut other), "all offline");
        set(Profile { latency_ms: 1, ..Profile::default() });
        std::thread::sleep(OFFLINE_CHECK * 2);
        ask(&mut tunnel_to("localhost"), "hello").expect("back online");
        // Every relay left the table, and with the proxy gone its thread ends.
        let shared = Arc::downgrade(&proxy.shared);
        drop(proxy);
        let until = Instant::now() + Duration::from_secs(10);
        while shared.strong_count() > 0 {
            assert!(Instant::now() < until, "the proxy's threads are still there");
            std::thread::sleep(Duration::from_millis(20));
        }
        std::fs::remove_dir_all(dir).ok();
    }

    /// Ending a connection wakes the thread blocked reading a clone of it while the peer keeps its end
    /// open and says nothing (#5010: `shutdown` alone doesn't on Windows).
    #[test]
    fn ending_a_connection_wakes_its_reader() {
        let l = TcpListener::bind("127.0.0.1:0").expect("listener");
        let peer = TcpStream::connect(l.local_addr().expect("addr")).expect("connect");
        let (sock, _) = l.accept().expect("accept");
        let mut reader = sock.try_clone().expect("clone");
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(reader.read(&mut [0u8; 1]).unwrap_or(0)));
        assert!(rx.recv_timeout(Duration::from_millis(300)).is_err(), "the read blocks");
        end(&sock);
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)), Ok(0), "the read ended");
        drop(peer);
    }

    /// A dead address first, then a live one: the dial reaches the live one (#1863).
    #[test]
    fn connect_any_falls_back_to_the_next_address() {
        let dead = TcpListener::bind("127.0.0.1:0").expect("dead");
        let dead_addr = dead.local_addr().expect("addr");
        drop(dead);
        let live = TcpListener::bind("127.0.0.1:0").expect("live");
        let live_addr = live.local_addr().expect("addr");
        let s = connect_any(&[dead_addr, live_addr], Duration::from_secs(1), Duration::from_secs(5)).expect("connect");
        assert_eq!(s.peer_addr().expect("peer"), live_addr);
    }

    /// With every address dead the dial fails with the last error, and with none it says so.
    #[test]
    fn connect_any_fails_when_no_address_answers() {
        let dead = TcpListener::bind("127.0.0.1:0").expect("dead");
        let addr = dead.local_addr().expect("addr");
        drop(dead);
        assert!(connect_any(&[addr, addr], Duration::from_secs(1), Duration::from_secs(5)).is_err());
        let e = connect_any(&[], Duration::from_secs(1), Duration::from_secs(5)).expect_err("none");
        assert_eq!(e.kind(), io::ErrorKind::NotFound);
    }

    /// Only an address with another behind it is capped; the last one gets what is left.
    #[test]
    fn the_last_address_gets_the_remaining_budget() {
        let (per, left) = (Duration::from_secs(3), Duration::from_secs(14));
        assert_eq!(attempt_timeout(0, 1, per, left), left);
        assert_eq!(attempt_timeout(0, 2, per, left), per);
        assert_eq!(attempt_timeout(1, 2, per, left), left);
        assert_eq!(attempt_timeout(0, 2, per, Duration::from_secs(1)), Duration::from_secs(1));
    }

    /// Families alternate, the first resolved leading, each family's order kept.
    #[test]
    fn interleave_alternates_families() {
        let a = |s: &str| s.parse::<SocketAddr>().expect("addr");
        let got = interleave(vec![a("[::1]:1"), a("[::2]:1"), a("1.1.1.1:1"), a("2.2.2.2:1")]);
        assert_eq!(got, vec![a("[::1]:1"), a("1.1.1.1:1"), a("[::2]:1"), a("2.2.2.2:1")]);
        assert!(interleave(vec![]).is_empty());
    }

    /// The emulator's host alias is dialed on the host's loopback; other names are untouched.
    #[test]
    fn the_emulator_host_alias_dials_loopback() {
        assert_eq!(dial_host("10.0.2.2"), "127.0.0.1");
        assert_eq!(dial_host("10.0.2.3"), "10.0.2.3");
        assert_eq!(dial_host("example.com"), "example.com");
    }

    /// A guest's CONNECT to a dev server at `10.0.2.2` reaches a listener on the host's loopback,
    /// and the flow keeps the name the guest sent (#1873).
    #[test]
    fn a_connect_to_the_emulator_host_alias_reaches_a_local_listener() {
        let origin = TcpListener::bind("127.0.0.1:0").expect("origin");
        let origin_port = origin.local_addr().expect("addr").port();
        std::thread::spawn(move || {
            if let Some(mut s) = origin.incoming().flatten().next() {
                let mut b = [0u8; 4];
                if s.read_exact(&mut b).is_ok() {
                    let _ = s.write_all(b"pong");
                }
            }
        });
        let dir = std::env::temp_dir().join(format!("sim-netshape-alias-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let proxy = Proxy::start(dir.join("p.conf")).expect("proxy");
        let mut c = TcpStream::connect(("127.0.0.1", proxy.port)).expect("connect");
        c.set_read_timeout(Some(Duration::from_secs(5))).expect("timeout");
        c.write_all(format!("CONNECT 10.0.2.2:{origin_port} HTTP/1.1\r\n\r\n").as_bytes()).expect("connect line");
        let mut head = [0u8; 39];
        c.read_exact(&mut head).expect("an answer");
        assert_eq!(&head[..], b"HTTP/1.1 200 Connection Established\r\n\r\n", "{}", String::from_utf8_lossy(&head));
        c.write_all(b"ping").expect("ping");
        let mut body = Vec::new();
        c.read_to_end(&mut body).expect("body");
        assert_eq!(body, b"pong");
        drop(c);
        let t = Instant::now();
        while proxy.flows().is_empty() && t.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(20));
        }
        let flows = proxy.flows();
        assert_eq!(flows.len(), 1);
        assert_eq!(flows[0].host, "10.0.2.2");
        assert_eq!(flows[0].outcome, "ok");
        std::fs::remove_dir_all(dir).ok();
    }

    /// A local origin that holds each connection open until told, and a proxy to tunnel through.
    fn tunnel_rig(tag: &str) -> (Proxy, u16, std::path::PathBuf, Arc<AtomicBool>) {
        let origin = TcpListener::bind("127.0.0.1:0").expect("origin");
        let origin_port = origin.local_addr().expect("addr").port();
        let release = Arc::new(AtomicBool::new(false));
        let r = release.clone();
        std::thread::spawn(move || {
            for s in origin.incoming().flatten() {
                let r = r.clone();
                std::thread::spawn(move || {
                    while !r.load(Ordering::Relaxed) {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    drop(s);
                });
            }
        });
        let dir = std::env::temp_dir().join(format!("sim-netshape-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        (Proxy::start(dir.join("p.conf")).expect("proxy"), origin_port, dir, release)
    }

    fn open_tunnel(proxy: &Proxy, origin_port: u16) -> (TcpStream, u16) {
        let mut c = TcpStream::connect(("127.0.0.1", proxy.port)).expect("connect");
        let port = c.local_addr().expect("addr").port();
        c.write_all(format!("CONNECT 127.0.0.1:{origin_port} HTTP/1.1\r\n\r\n").as_bytes()).expect("connect line");
        let mut head = [0u8; 39];
        c.read_exact(&mut head).expect("established");
        (c, port)
    }

    fn owner(pid: i32, process: &str, app: Option<&str>) -> FlowOwner {
        FlowOwner { pid, process: process.into(), bundle_id: app.map(str::to_owned) }
    }

    /// A tunnel listed while it is open gets its owner, and its flow, logged when it closes,
    /// keeps it (#650). Nothing but the open connection's port is known to the proxy.
    #[test]
    fn an_open_tunnel_is_named_and_its_flow_keeps_the_owner() {
        let (proxy, origin_port, dir, release) = tunnel_rig("owner");
        let (c, port) = open_tunnel(&proxy, origin_port);
        assert_eq!(proxy.pending_owners().iter().map(|(_, p)| *p).collect::<Vec<_>>(), vec![port]);
        let (id, _) = proxy.pending_owners()[0];
        proxy.set_owners(&[(id, owner(41, "Playground", Some("com.example.playground")))]);
        assert!(proxy.pending_owners().is_empty(), "named: not offered again");
        release.store(true, Ordering::Relaxed);
        drop(c);
        std::thread::sleep(Duration::from_millis(300));
        let flows = proxy.flows();
        assert_eq!(flows.len(), 1);
        assert_eq!((flows[0].client_port, flows[0].pid, flows[0].process.as_deref()), (Some(port), Some(41), Some("Playground")));
        assert_eq!(flows[0].bundle_id.as_deref(), Some("com.example.playground"));
        assert!(proxy.shared.conns.lock().expect("conns").is_empty(), "the entry left with its connection");
        std::fs::remove_dir_all(dir).ok();
    }

    /// A flow logged before any listing named it stays unnamed, and an answer that arrives after
    /// its connection closed (the port may be someone else's by now) names nothing.
    #[test]
    fn a_reused_port_after_close_never_names_the_old_flow() {
        let (proxy, origin_port, dir, release) = tunnel_rig("reuse");
        release.store(true, Ordering::Relaxed);
        let (c, _) = open_tunnel(&proxy, origin_port);
        let (id, _) = proxy.pending_owners()[0];
        drop(c);
        std::thread::sleep(Duration::from_millis(300));
        proxy.set_owners(&[(id, owner(99, "Reused", None))]);
        let flows = proxy.flows();
        assert_eq!((flows.len(), flows[0].pid, flows[0].process.clone()), (1, None, None));
        std::fs::remove_dir_all(dir).ok();
    }

    /// Several connections at once are all offered, none skipped, each with its own port.
    #[test]
    fn concurrent_connections_are_all_offered() {
        let (proxy, origin_port, dir, release) = tunnel_rig("many");
        let tunnels: Vec<(TcpStream, u16)> = (0..8).map(|_| open_tunnel(&proxy, origin_port)).collect();
        let mut want: Vec<u16> = tunnels.iter().map(|(_, p)| *p).collect();
        let mut got: Vec<u16> = proxy.pending_owners().iter().map(|(_, p)| *p).collect();
        want.sort_unstable();
        got.sort_unstable();
        assert_eq!(got, want);
        let owners: Vec<(u64, FlowOwner)> = proxy
            .shared
            .conns
            .lock()
            .expect("conns")
            .iter()
            .map(|(id, e)| (*id, owner(i32::from(e.client_port % 1000), &format!("p{}", e.client_port), None)))
            .collect();
        proxy.set_owners(&owners);
        release.store(true, Ordering::Relaxed);
        drop(tunnels);
        std::thread::sleep(Duration::from_millis(400));
        let flows = proxy.flows();
        assert_eq!(flows.len(), 8);
        assert!(flows.iter().all(|f| f.process.as_deref() == Some(&format!("p{}", f.client_port.expect("port")))), "{flows:?}");
        std::fs::remove_dir_all(dir).ok();
    }

    /// The owner is on the flow before the observer sees it, so a recording and a HAR carry it.
    #[test]
    fn a_recorded_flow_carries_the_process() {
        let (proxy, origin_port, dir, release) = tunnel_rig("rec");
        let seen = Arc::new(Seen { want: AtomicBool::new(true), flows: Mutex::default() });
        proxy.set_observer(Some(seen.clone()));
        let (c, _) = open_tunnel(&proxy, origin_port);
        let (id, _) = proxy.pending_owners()[0];
        proxy.set_owners(&[(id, owner(41, "Safari", None))]);
        release.store(true, Ordering::Relaxed);
        drop(c);
        std::thread::sleep(Duration::from_millis(300));
        let got = seen.flows.lock().expect("flows");
        assert_eq!((got.len(), got[0].process.as_deref(), got[0].pid), (1, Some("Safari"), Some(41)));
        // A HAR holds requests, not tunnels: the same flow as a decrypted request.
        let (mut flows, stats) = proxy.export(false);
        flows[0].url = Some("https://api.test/".into());
        let har = crate::har::build(&flows, &stats, "dev", "t", crate::har::Options::default());
        assert_eq!(serde_json::to_value(&har).expect("json")["log"]["entries"][0]["_simee"]["process"], "Safari");
        std::fs::remove_dir_all(dir).ok();
    }
}
